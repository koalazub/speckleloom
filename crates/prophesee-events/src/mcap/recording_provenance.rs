use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

use crate::hex_digest;
use crate::wire;

use super::attachment::attachment_envelope;
use super::completion::completion_attachment_media_valid;
use super::{
    LEGACY_RECORDING_PROVENANCE_BASE_KEYS, LEGACY_RECORDING_PROVENANCE_KEYS,
    RECORDING_PROVENANCE_KEYS,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SnapshotEvidence {
    pub(crate) status: String,
    pub(crate) sha256: Option<String>,
    pub(crate) missing_reason: Option<String>,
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
    pub(crate) configuration_acknowledged_application_status: String,
    pub(crate) declaration: String,
}

impl RecordingProvenance {
    fn legacy_unknown() -> Self {
        let unknown = SnapshotEvidence {
            status: "legacy_unknown".into(),
            sha256: None,
            missing_reason: None,
        };
        Self {
            configuration_state: unknown.clone(),
            device_capabilities: unknown,
            configuration_acknowledged_application_status: "legacy_unknown".into(),
            declaration: "legacy_unknown".into(),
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
    let declared = RECORDING_PROVENANCE_KEYS
        .iter()
        .chain(LEGACY_RECORDING_PROVENANCE_KEYS.iter())
        .any(|key| metadata.contains_key(*key));
    if !declared {
        if configuration_attachment.is_some() || capabilities_attachment.is_some() {
            return Err("MCAP provenance attachments have no metadata declaration".into());
        }
        return Ok(RecordingProvenance::legacy_unknown());
    }
    let complete = RECORDING_PROVENANCE_KEYS
        .iter()
        .all(|key| metadata.contains_key(*key));
    if !complete
        && LEGACY_RECORDING_PROVENANCE_BASE_KEYS
            .iter()
            .any(|key| !metadata.contains_key(*key))
    {
        return Err("MCAP recording provenance metadata is incomplete".into());
    }
    let declaration = if complete {
        "complete"
    } else {
        "legacy_partial"
    };

    fn snapshot(
        label: &str,
        status: &str,
        sha256: &str,
        missing_reason: Option<&str>,
        complete: bool,
        attachment: Option<&ProvenanceAttachment>,
    ) -> Result<SnapshotEvidence, String> {
        if status != "available" && status != "unavailable" {
            return Err(format!("MCAP {label} provenance has an invalid status"));
        }
        let expected_reason = if status == "available" {
            "not_applicable"
        } else {
            "not_available_at_recording_start"
        };
        let missing_reason = missing_reason.unwrap_or("not_declared");
        if complete && missing_reason != expected_reason {
            return Err(format!(
                "MCAP {label} provenance has an invalid missing reason"
            ));
        }
        if !complete && missing_reason != expected_reason && missing_reason != "not_declared" {
            return Err(format!(
                "MCAP {label} provenance has an invalid missing reason"
            ));
        }
        if status == "available" {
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
            return Ok(SnapshotEvidence {
                status: status.into(),
                sha256: Some(sha256.into()),
                missing_reason: Some(missing_reason.into()),
            });
        }
        if sha256 != "unavailable" {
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
            status: status.into(),
            sha256: None,
            missing_reason: Some(missing_reason.into()),
        })
    }

    let value = |key: &str| {
        metadata
            .get(key)
            .map(String::as_str)
            .ok_or_else(|| format!("MCAP recording provenance is missing {key}"))
    };
    let reason = |key: &str| metadata.get(key).map(String::as_str);
    let configuration_state = snapshot(
        "configuration state",
        value("configuration_state_status")?,
        value("configuration_state_sha256")?,
        reason("configuration_state_missing_reason"),
        complete,
        configuration_attachment,
    )?;
    let device_capabilities = snapshot(
        "device capabilities",
        value("device_capabilities_status")?,
        value("device_capabilities_sha256")?,
        reason("device_capabilities_missing_reason"),
        complete,
        capabilities_attachment,
    )?;
    let acknowledged_status = value("configuration_acknowledged_application_status")?;
    if acknowledged_status != "available" && acknowledged_status != "unavailable" {
        return Err("MCAP acknowledged-application provenance has an invalid status".into());
    }
    if configuration_state.status == "unavailable" && acknowledged_status != "unavailable" {
        return Err("MCAP acknowledged-application provenance lacks configuration state".into());
    }
    Ok(RecordingProvenance {
        configuration_state,
        device_capabilities,
        configuration_acknowledged_application_status: acknowledged_status.into(),
        declaration: declaration.into(),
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
        provenance.declaration,
        configuration.status,
        optional_json_string(configuration.sha256.as_deref()),
        optional_json_string(configuration.missing_reason.as_deref()),
        provenance.configuration_acknowledged_application_status,
        capabilities.status,
        optional_json_string(capabilities.sha256.as_deref()),
        optional_json_string(capabilities.missing_reason.as_deref()),
    )
}
