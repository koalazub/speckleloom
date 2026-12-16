use std::collections::BTreeMap;

use native_stream_types::recording_provenance::{
    ProvenanceDeclaration, ProvenanceSnapshotKind, ProvenanceStatus, RecordingProvenanceKey,
    RecordingProvenanceMetadata, RecordingProvenanceMetadataError, SnapshotMetadata,
    SnapshotMissingReason,
};
use sha2::{Digest, Sha256};

use crate::hex_digest;
use crate::wire;

use super::attachment::attachment_envelope;
use super::completion::completion_attachment_media_valid;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SnapshotEvidence {
    pub(crate) status: ProvenanceStatus,
    pub(crate) sha256: Option<String>,
    pub(crate) missing_reason: Option<SnapshotMissingReason>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProvenanceAttachment {
    pub(crate) sha256: String,
    pub(crate) media_type: String,
    pub(crate) size: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RecordingProvenance {
    pub(crate) configuration_state: SnapshotEvidence,
    pub(crate) device_capabilities: SnapshotEvidence,
    pub(crate) configuration_acknowledged_application_status: ProvenanceStatus,
    pub(crate) declaration: ProvenanceDeclaration,
}

impl RecordingProvenance {
    fn legacy_unknown() -> Self {
        let unknown = SnapshotEvidence {
            status: ProvenanceStatus::LegacyUnknown,
            sha256: None,
            missing_reason: None,
        };
        Self {
            configuration_state: unknown.clone(),
            device_capabilities: unknown,
            configuration_acknowledged_application_status: ProvenanceStatus::LegacyUnknown,
            declaration: ProvenanceDeclaration::LegacyUnknown,
        }
    }
}

impl Default for RecordingProvenance {
    fn default() -> Self {
        Self::legacy_unknown()
    }
}

pub(crate) fn provenance_attachment(
    name: &str,
    media_type: &str,
    data: &[u8],
) -> Result<ProvenanceAttachment, String> {
    if media_type != "application/x-flatbuffers" {
        return Err(format!(
            "MCAP {name} attachment has an unsupported media type"
        ));
    }
    let envelope = attachment_envelope(data, name)?;
    let payload_valid = if name == "configuration-state.pcapmsg" {
        envelope.payload_type() == wire::Payload::ConfigurationState
            && envelope.payload_as_configuration_state().is_some()
    } else {
        envelope.payload_type() == wire::Payload::DeviceCapabilities
            && envelope.payload_as_device_capabilities().is_some()
    };
    if !payload_valid {
        return Err(format!(
            "MCAP {name} has an incompatible FlatBuffer payload"
        ));
    }
    let digest: [u8; 32] = Sha256::digest(data).into();
    Ok(ProvenanceAttachment {
        sha256: hex_digest(&digest),
        media_type: media_type.to_owned(),
        size: data.len(),
    })
}

fn snapshot(
    kind: ProvenanceSnapshotKind,
    snapshot: &SnapshotMetadata,
    complete: bool,
    attachment: Option<&ProvenanceAttachment>,
) -> Result<SnapshotEvidence, String> {
    let label = kind.label();
    let status = snapshot.status();
    let expected_reason = match status {
        ProvenanceStatus::Available => SnapshotMissingReason::NotApplicable,
        ProvenanceStatus::Unavailable => SnapshotMissingReason::NotAvailableAtRecordingStart,
        ProvenanceStatus::LegacyUnknown => {
            return Err(format!("MCAP {label} provenance has an invalid status"));
        }
    };
    let missing_reason = snapshot.missing_reason();
    if complete && missing_reason != expected_reason {
        return Err(format!(
            "MCAP {label} provenance has an invalid missing reason"
        ));
    }
    if !complete
        && missing_reason != expected_reason
        && missing_reason != SnapshotMissingReason::NotDeclared
    {
        return Err(format!(
            "MCAP {label} provenance has an invalid missing reason"
        ));
    }
    match status {
        ProvenanceStatus::Available => {
            let Some(sha256) = snapshot.sha256() else {
                return Err(format!("MCAP {label} provenance has a malformed SHA-256"));
            };
            if sha256.len() != 64
                || !sha256
                    .bytes()
                    .all(|value| value.is_ascii_digit() || (b'a'..=b'f').contains(&value))
            {
                return Err(format!("MCAP {label} provenance has a malformed SHA-256"));
            }
            let attachment = attachment
                .ok_or_else(|| format!("MCAP {label} provenance is missing its attachment"))?;
            if !completion_attachment_media_valid(attachment.media_type.as_str(), attachment.size) {
                return Err(format!("MCAP {label} provenance attachment is invalid"));
            }
            if attachment.sha256 != sha256 {
                return Err(format!(
                    "MCAP {label} provenance SHA-256 does not match its attachment"
                ));
            }
            Ok(SnapshotEvidence {
                status,
                sha256: Some(sha256.to_owned()),
                missing_reason: Some(missing_reason),
            })
        }
        ProvenanceStatus::Unavailable => {
            if snapshot.sha256().is_some() {
                return Err(format!(
                    "MCAP {label} unavailable provenance is inconsistent"
                ));
            }
            if attachment.is_some() {
                return Err(format!(
                    "MCAP {label} unavailable provenance has an attachment"
                ));
            }
            Ok(SnapshotEvidence {
                status,
                sha256: None,
                missing_reason: Some(missing_reason),
            })
        }
        ProvenanceStatus::LegacyUnknown => {
            Err(format!("MCAP {label} provenance has an invalid status"))
        }
    }
}

pub(crate) fn validate_recording_provenance(
    metadata: Option<&BTreeMap<String, String>>,
    configuration_attachment: Option<&ProvenanceAttachment>,
    capabilities_attachment: Option<&ProvenanceAttachment>,
) -> Result<RecordingProvenance, String> {
    let Some(metadata) = metadata else {
        if configuration_attachment.is_some() || capabilities_attachment.is_some() {
            return Err("MCAP provenance attachments have no metadata declaration".into());
        }
        return Ok(RecordingProvenance::legacy_unknown());
    };
    let declared = RecordingProvenanceKey::ALL
        .iter()
        .any(|key| metadata.contains_key(key.key()));
    if !declared {
        if configuration_attachment.is_some() || capabilities_attachment.is_some() {
            return Err("MCAP provenance attachments have no metadata declaration".into());
        }
        return Ok(RecordingProvenance::legacy_unknown());
    }
    let complete = RecordingProvenanceKey::COMPLETE
        .iter()
        .all(|key| metadata.contains_key(key.key()));
    if !complete
        && RecordingProvenanceKey::LEGACY_BASE
            .iter()
            .any(|key| !metadata.contains_key(key.key()))
    {
        return Err("MCAP recording provenance metadata is incomplete".into());
    }
    let declaration = if complete {
        ProvenanceDeclaration::Complete
    } else {
        ProvenanceDeclaration::LegacyPartial
    };
    let decoded =
        RecordingProvenanceMetadata::from_metadata(metadata).map_err(|error| match error {
            RecordingProvenanceMetadataError::MissingField { key } => {
                format!("MCAP recording provenance is missing {key}")
            }
            RecordingProvenanceMetadataError::InvalidStatus { snapshot, .. } => {
                format!("MCAP {} provenance has an invalid status", snapshot.label())
            }
            RecordingProvenanceMetadataError::InvalidMissingReason { snapshot, .. } => {
                format!(
                    "MCAP {} provenance has an invalid missing reason",
                    snapshot.label()
                )
            }
            RecordingProvenanceMetadataError::InvalidAcknowledgedApplicationStatus { .. } => {
                "MCAP acknowledged-application provenance has an invalid status".into()
            }
        })?;
    let configuration_state = snapshot(
        ProvenanceSnapshotKind::ConfigurationState,
        decoded.configuration_state(),
        complete,
        configuration_attachment,
    )?;
    let device_capabilities = snapshot(
        ProvenanceSnapshotKind::DeviceCapabilities,
        decoded.device_capabilities(),
        complete,
        capabilities_attachment,
    )?;
    let acknowledged = decoded.configuration_acknowledged_application_status();
    if acknowledged == ProvenanceStatus::LegacyUnknown {
        return Err("MCAP acknowledged-application provenance has an invalid status".into());
    }
    if configuration_state.status == ProvenanceStatus::Unavailable
        && acknowledged != ProvenanceStatus::Unavailable
    {
        return Err("MCAP acknowledged-application provenance lacks configuration state".into());
    }
    Ok(RecordingProvenance {
        configuration_state,
        device_capabilities,
        configuration_acknowledged_application_status: acknowledged,
        declaration,
    })
}

pub(crate) fn optional_json_string(value: Option<&str>) -> String {
    value.map_or_else(|| "null".into(), |value| format!("\"{value}\""))
}

pub(crate) fn recording_provenance_json(provenance: &RecordingProvenance) -> String {
    let configuration = &provenance.configuration_state;
    let capabilities = &provenance.device_capabilities;
    format!(
        concat!(
            "{{\"declaration\":\"{}\",",
            "\"configuration_state\":{{\"status\":\"{}\",\"sha256\":{},\"missing_reason\":{}}},",
            "\"configuration_acknowledged_application_status\":\"{}\",",
            "\"device_capabilities\":{{\"status\":\"{}\",\"sha256\":{},\"missing_reason\":{}}}}}"
        ),
        provenance.declaration.as_str(),
        configuration.status.as_str(),
        optional_json_string(configuration.sha256.as_deref()),
        optional_json_string(
            configuration
                .missing_reason
                .map(SnapshotMissingReason::as_str)
        ),
        provenance
            .configuration_acknowledged_application_status
            .as_str(),
        capabilities.status.as_str(),
        optional_json_string(capabilities.sha256.as_deref()),
        optional_json_string(
            capabilities
                .missing_reason
                .map(SnapshotMissingReason::as_str)
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attachment(sha256: &str) -> ProvenanceAttachment {
        ProvenanceAttachment {
            sha256: sha256.to_owned(),
            media_type: "application/x-flatbuffers".into(),
            size: 16,
        }
    }

    #[test]
    fn provenance_validation_enforces_typed_status_reason_and_attachment_contract() {
        let hash = "a".repeat(64);
        let base =
            RecordingProvenanceMetadata::from_snapshot_hashes(Some(hash.clone()), None, true)
                .to_metadata();
        assert_eq!(
            validate_recording_provenance(Some(&base), None, None).unwrap_err(),
            "MCAP configuration state provenance is missing its attachment"
        );
        let valid =
            validate_recording_provenance(Some(&base), Some(&attachment(&hash)), None).unwrap();
        assert_eq!(valid.declaration, ProvenanceDeclaration::Complete);
        assert_eq!(
            valid.configuration_state.status,
            ProvenanceStatus::Available
        );
        assert_eq!(
            valid.configuration_state.missing_reason,
            Some(SnapshotMissingReason::NotApplicable)
        );

        let mut invalid_status = base.clone();
        invalid_status.insert("configuration_state_status".into(), "Available".into());
        assert_eq!(
            validate_recording_provenance(Some(&invalid_status), None, None).unwrap_err(),
            "MCAP configuration state provenance has an invalid status"
        );

        let mut invalid_reason = base.clone();
        invalid_reason.insert(
            "configuration_state_missing_reason".into(),
            "missing".into(),
        );
        assert_eq!(
            validate_recording_provenance(Some(&invalid_reason), None, None).unwrap_err(),
            "MCAP configuration state provenance has an invalid missing reason"
        );

        let mut unavailable_sha =
            RecordingProvenanceMetadata::from_snapshot_hashes(None, None, false).to_metadata();
        unavailable_sha.insert("device_capabilities_sha256".into(), hash.clone());
        assert_eq!(
            validate_recording_provenance(Some(&unavailable_sha), None, None).unwrap_err(),
            "MCAP device capabilities unavailable provenance is inconsistent"
        );

        let mut legacy_partial = base.clone();
        legacy_partial.remove("configuration_state_missing_reason");
        legacy_partial.remove("device_capabilities_missing_reason");
        legacy_partial.insert(
            "configuration_acknowledged_application_sha256".into(),
            "unavailable".into(),
        );
        legacy_partial.insert(
            "configuration_acknowledged_application_request_id".into(),
            "unavailable".into(),
        );
        let decoded =
            validate_recording_provenance(Some(&legacy_partial), Some(&attachment(&hash)), None)
                .unwrap();
        assert_eq!(decoded.declaration, ProvenanceDeclaration::LegacyPartial);
        assert_eq!(
            decoded.configuration_state.missing_reason,
            Some(SnapshotMissingReason::NotDeclared)
        );
        assert_eq!(
            decoded.device_capabilities.missing_reason,
            Some(SnapshotMissingReason::NotDeclared)
        );

        let missing = validate_recording_provenance(None, None, None).unwrap();
        assert_eq!(missing.declaration, ProvenanceDeclaration::LegacyUnknown);
        assert_eq!(
            missing.configuration_state.status,
            ProvenanceStatus::LegacyUnknown
        );

        let acknowledged_without_state =
            RecordingProvenanceMetadata::from_snapshot_hashes(None, None, true).to_metadata();
        assert_eq!(
            validate_recording_provenance(Some(&acknowledged_without_state), None, None)
                .unwrap_err(),
            "MCAP acknowledged-application provenance lacks configuration state"
        );
    }
}
