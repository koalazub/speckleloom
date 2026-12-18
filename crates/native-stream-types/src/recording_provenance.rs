use std::{
    collections::BTreeMap,
    error::Error,
    fmt::{Display, Formatter},
};

pub const RECORDING_CONFIGURATION_METADATA_NAME: &str = "recording_configuration";
pub const RECORDING_CONFIGURATION_METADATA_PREFIX: &str = "recording_configuration.";
pub const BENCH_METADATA_NAME: &str = "bench";
pub const BENCH_METADATA_PREFIX: &str = "bench.";

const UNAVAILABLE_SHA256_VALUE: &str = "unavailable";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidProvenanceValue {
    pub enum_name: &'static str,
    pub value: String,
}

impl Display for InvalidProvenanceValue {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "invalid {} value {:?}",
            self.enum_name, self.value
        )
    }
}

impl Error for InvalidProvenanceValue {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordingProvenanceMetadataError {
    MissingField {
        key: &'static str,
    },
    InvalidStatus {
        snapshot: ProvenanceSnapshotKind,
        source: InvalidProvenanceValue,
    },
    InvalidMissingReason {
        snapshot: ProvenanceSnapshotKind,
        source: InvalidProvenanceValue,
    },
    InvalidAcknowledgedApplicationStatus {
        source: InvalidProvenanceValue,
    },
}

impl Display for RecordingProvenanceMetadataError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingField { key } => {
                write!(formatter, "recording provenance is missing {key}")
            }
            Self::InvalidStatus { snapshot, source } => write!(
                formatter,
                "{} provenance has an invalid status {:?}",
                snapshot.label(),
                source.value
            ),
            Self::InvalidMissingReason { snapshot, source } => write!(
                formatter,
                "{} provenance has an invalid missing reason {:?}",
                snapshot.label(),
                source.value
            ),
            Self::InvalidAcknowledgedApplicationStatus { source } => write!(
                formatter,
                "acknowledged-application provenance has an invalid status {:?}",
                source.value
            ),
        }
    }
}

impl Error for RecordingProvenanceMetadataError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::MissingField { .. } => None,
            Self::InvalidStatus { source, .. }
            | Self::InvalidMissingReason { source, .. }
            | Self::InvalidAcknowledgedApplicationStatus { source } => Some(source),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum RecordingProvenanceKey {
    ConfigurationStateStatus = 0,
    ConfigurationStateSha256 = 1,
    ConfigurationStateMissingReason = 2,
    ConfigurationAcknowledgedApplicationStatus = 3,
    DeviceCapabilitiesStatus = 4,
    DeviceCapabilitiesSha256 = 5,
    DeviceCapabilitiesMissingReason = 6,
    ConfigurationAcknowledgedApplicationSha256 = 7,
    ConfigurationAcknowledgedApplicationRequestId = 8,
}

impl RecordingProvenanceKey {
    pub const ALL: [Self; 9] = [
        Self::ConfigurationStateStatus,
        Self::ConfigurationStateSha256,
        Self::ConfigurationStateMissingReason,
        Self::ConfigurationAcknowledgedApplicationStatus,
        Self::DeviceCapabilitiesStatus,
        Self::DeviceCapabilitiesSha256,
        Self::DeviceCapabilitiesMissingReason,
        Self::ConfigurationAcknowledgedApplicationSha256,
        Self::ConfigurationAcknowledgedApplicationRequestId,
    ];
    pub const COMPLETE: [Self; 7] = [
        Self::ConfigurationStateStatus,
        Self::ConfigurationStateSha256,
        Self::ConfigurationStateMissingReason,
        Self::ConfigurationAcknowledgedApplicationStatus,
        Self::DeviceCapabilitiesStatus,
        Self::DeviceCapabilitiesSha256,
        Self::DeviceCapabilitiesMissingReason,
    ];
    pub const LEGACY: [Self; 7] = [
        Self::ConfigurationStateStatus,
        Self::ConfigurationStateSha256,
        Self::ConfigurationAcknowledgedApplicationStatus,
        Self::ConfigurationAcknowledgedApplicationSha256,
        Self::ConfigurationAcknowledgedApplicationRequestId,
        Self::DeviceCapabilitiesStatus,
        Self::DeviceCapabilitiesSha256,
    ];
    pub const LEGACY_BASE: [Self; 5] = [
        Self::ConfigurationStateStatus,
        Self::ConfigurationStateSha256,
        Self::ConfigurationAcknowledgedApplicationStatus,
        Self::DeviceCapabilitiesStatus,
        Self::DeviceCapabilitiesSha256,
    ];

    pub const fn key(self) -> &'static str {
        match self {
            Self::ConfigurationStateStatus => "configuration_state_status",
            Self::ConfigurationStateSha256 => "configuration_state_sha256",
            Self::ConfigurationStateMissingReason => "configuration_state_missing_reason",
            Self::ConfigurationAcknowledgedApplicationStatus => {
                "configuration_acknowledged_application_status"
            }
            Self::DeviceCapabilitiesStatus => "device_capabilities_status",
            Self::DeviceCapabilitiesSha256 => "device_capabilities_sha256",
            Self::DeviceCapabilitiesMissingReason => "device_capabilities_missing_reason",
            Self::ConfigurationAcknowledgedApplicationSha256 => {
                "configuration_acknowledged_application_sha256"
            }
            Self::ConfigurationAcknowledgedApplicationRequestId => {
                "configuration_acknowledged_application_request_id"
            }
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|candidate| candidate.key() == key)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ConfigurationStateMetadataKey {
    SessionGeneration = 0,
    RequestId = 1,
    ApplyStatus = 2,
    AcknowledgedRequestId = 3,
    ReadbackMode = 4,
    CurrentOrigin = 5,
    AppliedOrigin = 6,
    RecordingPhase = 7,
    SensorConfigurationPolicy = 8,
}

impl ConfigurationStateMetadataKey {
    pub const ALL: [Self; 9] = [
        Self::SessionGeneration,
        Self::RequestId,
        Self::ApplyStatus,
        Self::AcknowledgedRequestId,
        Self::ReadbackMode,
        Self::CurrentOrigin,
        Self::AppliedOrigin,
        Self::RecordingPhase,
        Self::SensorConfigurationPolicy,
    ];

    pub const fn key(self) -> &'static str {
        match self {
            Self::SessionGeneration => "configuration_session_generation",
            Self::RequestId => "configuration_request_id",
            Self::ApplyStatus => "configuration_apply_status",
            Self::AcknowledgedRequestId => "configuration_acknowledged_request_id",
            Self::ReadbackMode => "configuration_readback_mode",
            Self::CurrentOrigin => "configuration_current_origin",
            Self::AppliedOrigin => "configuration_applied_origin",
            Self::RecordingPhase => "configuration_recording_phase",
            Self::SensorConfigurationPolicy => "configuration_sensor_policy",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|candidate| candidate.key() == key)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ProvenanceSnapshotKind {
    ConfigurationState = 0,
    DeviceCapabilities = 1,
}

impl ProvenanceSnapshotKind {
    pub const ALL: [Self; 2] = [Self::ConfigurationState, Self::DeviceCapabilities];

    pub const fn label(self) -> &'static str {
        match self {
            Self::ConfigurationState => "configuration state",
            Self::DeviceCapabilities => "device capabilities",
        }
    }

    pub const fn status_key(self) -> RecordingProvenanceKey {
        match self {
            Self::ConfigurationState => RecordingProvenanceKey::ConfigurationStateStatus,
            Self::DeviceCapabilities => RecordingProvenanceKey::DeviceCapabilitiesStatus,
        }
    }

    pub const fn sha256_key(self) -> RecordingProvenanceKey {
        match self {
            Self::ConfigurationState => RecordingProvenanceKey::ConfigurationStateSha256,
            Self::DeviceCapabilities => RecordingProvenanceKey::DeviceCapabilitiesSha256,
        }
    }

    pub const fn missing_reason_key(self) -> RecordingProvenanceKey {
        match self {
            Self::ConfigurationState => RecordingProvenanceKey::ConfigurationStateMissingReason,
            Self::DeviceCapabilities => RecordingProvenanceKey::DeviceCapabilitiesMissingReason,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ProvenanceStatus {
    Available = 0,
    Unavailable = 1,
    #[default]
    LegacyUnknown = 2,
}

impl ProvenanceStatus {
    pub const ALL: [Self; 3] = [Self::Available, Self::Unavailable, Self::LegacyUnknown];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Unavailable => "unavailable",
            Self::LegacyUnknown => "legacy_unknown",
        }
    }

    pub fn parse(value: &str) -> Result<Self, InvalidProvenanceValue> {
        match value {
            "available" => Ok(Self::Available),
            "unavailable" => Ok(Self::Unavailable),
            "legacy_unknown" => Ok(Self::LegacyUnknown),
            _ => Err(InvalidProvenanceValue {
                enum_name: "ProvenanceStatus",
                value: value.to_owned(),
            }),
        }
    }

    pub fn parse_declared(value: &str) -> Result<Self, InvalidProvenanceValue> {
        match Self::parse(value)? {
            Self::LegacyUnknown => Err(InvalidProvenanceValue {
                enum_name: "ProvenanceStatus",
                value: value.to_owned(),
            }),
            status => Ok(status),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum SnapshotMissingReason {
    NotApplicable = 0,
    NotAvailableAtRecordingStart = 1,
    #[default]
    NotDeclared = 2,
}

impl SnapshotMissingReason {
    pub const ALL: [Self; 3] = [
        Self::NotApplicable,
        Self::NotAvailableAtRecordingStart,
        Self::NotDeclared,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotApplicable => "not_applicable",
            Self::NotAvailableAtRecordingStart => "not_available_at_recording_start",
            Self::NotDeclared => "not_declared",
        }
    }

    pub fn parse(value: &str) -> Result<Self, InvalidProvenanceValue> {
        match value {
            "not_applicable" => Ok(Self::NotApplicable),
            "not_available_at_recording_start" => Ok(Self::NotAvailableAtRecordingStart),
            "not_declared" => Ok(Self::NotDeclared),
            _ => Err(InvalidProvenanceValue {
                enum_name: "SnapshotMissingReason",
                value: value.to_owned(),
            }),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ProvenanceDeclaration {
    Complete = 0,
    LegacyPartial = 1,
    LegacyUnknown = 2,
}

impl ProvenanceDeclaration {
    pub const ALL: [Self; 3] = [Self::Complete, Self::LegacyPartial, Self::LegacyUnknown];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::LegacyPartial => "legacy_partial",
            Self::LegacyUnknown => "legacy_unknown",
        }
    }

    pub fn parse(value: &str) -> Result<Self, InvalidProvenanceValue> {
        match value {
            "complete" => Ok(Self::Complete),
            "legacy_partial" => Ok(Self::LegacyPartial),
            "legacy_unknown" => Ok(Self::LegacyUnknown),
            _ => Err(InvalidProvenanceValue {
                enum_name: "ProvenanceDeclaration",
                value: value.to_owned(),
            }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotMetadata {
    status: ProvenanceStatus,
    sha256: Option<String>,
    missing_reason: SnapshotMissingReason,
}

impl SnapshotMetadata {
    pub fn from_sha256(sha256: Option<String>) -> Self {
        match sha256 {
            Some(sha256) => Self {
                status: ProvenanceStatus::Available,
                sha256: Some(sha256),
                missing_reason: SnapshotMissingReason::NotApplicable,
            },
            None => Self {
                status: ProvenanceStatus::Unavailable,
                sha256: None,
                missing_reason: SnapshotMissingReason::NotAvailableAtRecordingStart,
            },
        }
    }

    pub fn status(&self) -> ProvenanceStatus {
        self.status
    }

    pub fn sha256(&self) -> Option<&str> {
        self.sha256.as_deref()
    }

    pub fn missing_reason(&self) -> SnapshotMissingReason {
        self.missing_reason
    }

    pub fn entries(&self, kind: ProvenanceSnapshotKind) -> [(RecordingProvenanceKey, String); 3] {
        let sha256 = match &self.sha256 {
            Some(sha256) => sha256.clone(),
            None => UNAVAILABLE_SHA256_VALUE.to_owned(),
        };
        [
            (kind.status_key(), self.status.as_str().to_owned()),
            (kind.sha256_key(), sha256),
            (
                kind.missing_reason_key(),
                self.missing_reason.as_str().to_owned(),
            ),
        ]
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingProvenanceMetadata {
    configuration_state: SnapshotMetadata,
    device_capabilities: SnapshotMetadata,
    configuration_acknowledged_application_status: ProvenanceStatus,
}

impl RecordingProvenanceMetadata {
    pub fn from_snapshot_hashes(
        configuration_state_sha256: Option<String>,
        device_capabilities_sha256: Option<String>,
        acknowledged_application: bool,
    ) -> Self {
        Self {
            configuration_state: SnapshotMetadata::from_sha256(configuration_state_sha256),
            device_capabilities: SnapshotMetadata::from_sha256(device_capabilities_sha256),
            configuration_acknowledged_application_status: if acknowledged_application {
                ProvenanceStatus::Available
            } else {
                ProvenanceStatus::Unavailable
            },
        }
    }

    pub fn configuration_state(&self) -> &SnapshotMetadata {
        &self.configuration_state
    }

    pub fn device_capabilities(&self) -> &SnapshotMetadata {
        &self.device_capabilities
    }

    pub fn configuration_acknowledged_application_status(&self) -> ProvenanceStatus {
        self.configuration_acknowledged_application_status
    }

    pub fn write_into(&self, metadata: &mut BTreeMap<String, String>) {
        for (key, value) in self
            .configuration_state
            .entries(ProvenanceSnapshotKind::ConfigurationState)
        {
            metadata.insert(key.key().to_owned(), value);
        }
        for (key, value) in self
            .device_capabilities
            .entries(ProvenanceSnapshotKind::DeviceCapabilities)
        {
            metadata.insert(key.key().to_owned(), value);
        }
        metadata.insert(
            RecordingProvenanceKey::ConfigurationAcknowledgedApplicationStatus
                .key()
                .to_owned(),
            self.configuration_acknowledged_application_status
                .as_str()
                .to_owned(),
        );
    }

    pub fn to_metadata(&self) -> BTreeMap<String, String> {
        let mut metadata = BTreeMap::new();
        self.write_into(&mut metadata);
        metadata
    }

    pub fn from_metadata(
        metadata: &BTreeMap<String, String>,
    ) -> Result<Self, RecordingProvenanceMetadataError> {
        let configuration_state =
            decode_snapshot(metadata, ProvenanceSnapshotKind::ConfigurationState)?;
        let device_capabilities =
            decode_snapshot(metadata, ProvenanceSnapshotKind::DeviceCapabilities)?;
        let acknowledged_key =
            RecordingProvenanceKey::ConfigurationAcknowledgedApplicationStatus.key();
        let acknowledged_raw = metadata.get(acknowledged_key).ok_or(
            RecordingProvenanceMetadataError::MissingField {
                key: acknowledged_key,
            },
        )?;
        let acknowledged =
            ProvenanceStatus::parse_declared(acknowledged_raw).map_err(|source| {
                RecordingProvenanceMetadataError::InvalidAcknowledgedApplicationStatus { source }
            })?;
        Ok(Self {
            configuration_state,
            device_capabilities,
            configuration_acknowledged_application_status: acknowledged,
        })
    }
}

fn decode_snapshot(
    metadata: &BTreeMap<String, String>,
    kind: ProvenanceSnapshotKind,
) -> Result<SnapshotMetadata, RecordingProvenanceMetadataError> {
    let status_key = kind.status_key();
    let status_raw =
        metadata
            .get(status_key.key())
            .ok_or(RecordingProvenanceMetadataError::MissingField {
                key: status_key.key(),
            })?;
    let status = ProvenanceStatus::parse_declared(status_raw).map_err(|source| {
        RecordingProvenanceMetadataError::InvalidStatus {
            snapshot: kind,
            source,
        }
    })?;
    let sha256_key = kind.sha256_key();
    let sha256_raw =
        metadata
            .get(sha256_key.key())
            .ok_or(RecordingProvenanceMetadataError::MissingField {
                key: sha256_key.key(),
            })?;
    let missing_reason_key = kind.missing_reason_key();
    let missing_reason = match metadata.get(missing_reason_key.key()) {
        Some(value) => SnapshotMissingReason::parse(value).map_err(|source| {
            RecordingProvenanceMetadataError::InvalidMissingReason {
                snapshot: kind,
                source,
            }
        })?,
        None => SnapshotMissingReason::NotDeclared,
    };
    let sha256 = if sha256_raw == UNAVAILABLE_SHA256_VALUE {
        None
    } else {
        Some(sha256_raw.clone())
    };
    Ok(SnapshotMetadata {
        status,
        sha256,
        missing_reason,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key_names<const N: usize>(keys: [RecordingProvenanceKey; N]) -> [&'static str; N] {
        keys.map(RecordingProvenanceKey::key)
    }

    fn invalid_value(enum_name: &'static str, value: &str) -> InvalidProvenanceValue {
        InvalidProvenanceValue {
            enum_name,
            value: value.to_owned(),
        }
    }

    fn test_error(message: &'static str) -> Box<dyn std::error::Error> {
        Box::new(std::io::Error::other(message))
    }

    #[test]
    fn provenance_metadata_wire_contract_round_trips() -> Result<(), Box<dyn std::error::Error>> {
        let hash = "a".repeat(64);
        let metadata =
            RecordingProvenanceMetadata::from_snapshot_hashes(Some(hash.clone()), None, true);
        let encoded = metadata.to_metadata();
        assert_eq!(
            encoded,
            BTreeMap::from([
                ("configuration_state_status".into(), "available".into()),
                ("configuration_state_sha256".into(), hash.clone()),
                (
                    "configuration_state_missing_reason".into(),
                    "not_applicable".into()
                ),
                (
                    "configuration_acknowledged_application_status".into(),
                    "available".into()
                ),
                ("device_capabilities_status".into(), "unavailable".into()),
                ("device_capabilities_sha256".into(), "unavailable".into()),
                (
                    "device_capabilities_missing_reason".into(),
                    "not_available_at_recording_start".into()
                ),
            ])
        );
        let decoded = RecordingProvenanceMetadata::from_metadata(&encoded)?;
        assert_eq!(decoded, metadata);
        assert_eq!(
            decoded.configuration_state().status(),
            ProvenanceStatus::Available
        );
        assert_eq!(decoded.configuration_state().sha256(), Some(hash.as_str()));
        assert_eq!(
            decoded.configuration_state().missing_reason(),
            SnapshotMissingReason::NotApplicable
        );
        assert_eq!(
            decoded.device_capabilities().status(),
            ProvenanceStatus::Unavailable
        );
        assert_eq!(decoded.device_capabilities().sha256(), None);
        assert_eq!(
            decoded.device_capabilities().missing_reason(),
            SnapshotMissingReason::NotAvailableAtRecordingStart
        );
        assert_eq!(
            decoded.configuration_acknowledged_application_status(),
            ProvenanceStatus::Available
        );
        Ok(())
    }

    #[test]
    fn provenance_metadata_decodes_legacy_partial_declarations()
    -> Result<(), Box<dyn std::error::Error>> {
        let hash = "b".repeat(64);
        let fields = BTreeMap::from([
            ("configuration_state_status".into(), "available".into()),
            ("configuration_state_sha256".into(), hash.clone()),
            (
                "configuration_acknowledged_application_status".into(),
                "available".into(),
            ),
            (
                "configuration_acknowledged_application_sha256".into(),
                "unavailable".into(),
            ),
            (
                "configuration_acknowledged_application_request_id".into(),
                "unavailable".into(),
            ),
            ("device_capabilities_status".into(), "unavailable".into()),
            ("device_capabilities_sha256".into(), "unavailable".into()),
        ]);
        let decoded = RecordingProvenanceMetadata::from_metadata(&fields)?;
        assert_eq!(
            decoded.configuration_state().missing_reason(),
            SnapshotMissingReason::NotDeclared
        );
        assert_eq!(
            decoded.device_capabilities().missing_reason(),
            SnapshotMissingReason::NotDeclared
        );
        assert_eq!(decoded.configuration_state().sha256(), Some(hash.as_str()));
        assert_eq!(decoded.device_capabilities().sha256(), None);
        Ok(())
    }

    #[test]
    fn provenance_metadata_rejects_invalid_wire_values_and_missing_fields()
    -> Result<(), Box<dyn std::error::Error>> {
        let base =
            RecordingProvenanceMetadata::from_snapshot_hashes(None, None, false).to_metadata();
        for (key, value, expected) in [
            (
                "configuration_state_status",
                "Available",
                RecordingProvenanceMetadataError::InvalidStatus {
                    snapshot: ProvenanceSnapshotKind::ConfigurationState,
                    source: invalid_value("ProvenanceStatus", "Available"),
                },
            ),
            (
                "configuration_state_status",
                "legacy_unknown",
                RecordingProvenanceMetadataError::InvalidStatus {
                    snapshot: ProvenanceSnapshotKind::ConfigurationState,
                    source: invalid_value("ProvenanceStatus", "legacy_unknown"),
                },
            ),
            (
                "configuration_state_missing_reason",
                "missing",
                RecordingProvenanceMetadataError::InvalidMissingReason {
                    snapshot: ProvenanceSnapshotKind::ConfigurationState,
                    source: invalid_value("SnapshotMissingReason", "missing"),
                },
            ),
            (
                "configuration_acknowledged_application_status",
                "legacy_unknown",
                RecordingProvenanceMetadataError::InvalidAcknowledgedApplicationStatus {
                    source: invalid_value("ProvenanceStatus", "legacy_unknown"),
                },
            ),
        ] {
            let mut fields = base.clone();
            assert!(fields.insert(key.into(), value.into()).is_some());
            let Err(error) = RecordingProvenanceMetadata::from_metadata(&fields) else {
                return Err(test_error("expected provenance metadata rejection"));
            };
            assert_eq!(error, expected);
            assert!(std::error::Error::source(&error).is_some());
        }
        let mut missing = base;
        assert_eq!(
            missing.remove("device_capabilities_sha256"),
            Some("unavailable".to_owned())
        );
        let Err(missing_error) = RecordingProvenanceMetadata::from_metadata(&missing) else {
            return Err(test_error("expected provenance missing-field rejection"));
        };
        assert_eq!(
            missing_error,
            RecordingProvenanceMetadataError::MissingField {
                key: "device_capabilities_sha256"
            }
        );
        assert!(std::error::Error::source(&missing_error).is_none());
        Ok(())
    }

    #[test]
    fn provenance_enum_wire_names_are_explicit_and_stable() -> Result<(), Box<dyn std::error::Error>>
    {
        assert_eq!(
            ProvenanceStatus::ALL.map(ProvenanceStatus::as_str),
            ["available", "unavailable", "legacy_unknown"]
        );
        assert_eq!(
            SnapshotMissingReason::ALL.map(SnapshotMissingReason::as_str),
            [
                "not_applicable",
                "not_available_at_recording_start",
                "not_declared"
            ]
        );
        assert_eq!(
            ProvenanceDeclaration::ALL.map(ProvenanceDeclaration::as_str),
            ["complete", "legacy_partial", "legacy_unknown"]
        );
        for status in ProvenanceStatus::ALL {
            assert_eq!(ProvenanceStatus::parse(status.as_str())?, status);
        }
        for reason in SnapshotMissingReason::ALL {
            assert_eq!(SnapshotMissingReason::parse(reason.as_str())?, reason);
        }
        for declaration in ProvenanceDeclaration::ALL {
            assert_eq!(
                ProvenanceDeclaration::parse(declaration.as_str())?,
                declaration
            );
        }
        assert_eq!(
            ProvenanceStatus::parse_declared("legacy_unknown"),
            Err(invalid_value("ProvenanceStatus", "legacy_unknown"))
        );
        assert_eq!(
            ProvenanceStatus::parse("Available"),
            Err(invalid_value("ProvenanceStatus", "Available"))
        );
        assert_eq!(
            SnapshotMissingReason::parse("missing"),
            Err(invalid_value("SnapshotMissingReason", "missing"))
        );
        assert_eq!(
            ProvenanceDeclaration::parse("Partial"),
            Err(invalid_value("ProvenanceDeclaration", "Partial"))
        );
        Ok(())
    }

    #[test]
    fn provenance_key_contract_pins_complete_and_legacy_field_sets() {
        assert_eq!(
            key_names(RecordingProvenanceKey::ALL),
            [
                "configuration_state_status",
                "configuration_state_sha256",
                "configuration_state_missing_reason",
                "configuration_acknowledged_application_status",
                "device_capabilities_status",
                "device_capabilities_sha256",
                "device_capabilities_missing_reason",
                "configuration_acknowledged_application_sha256",
                "configuration_acknowledged_application_request_id",
            ]
        );
        assert_eq!(
            key_names(RecordingProvenanceKey::COMPLETE),
            [
                "configuration_state_status",
                "configuration_state_sha256",
                "configuration_state_missing_reason",
                "configuration_acknowledged_application_status",
                "device_capabilities_status",
                "device_capabilities_sha256",
                "device_capabilities_missing_reason",
            ]
        );
        assert_eq!(
            key_names(RecordingProvenanceKey::LEGACY),
            [
                "configuration_state_status",
                "configuration_state_sha256",
                "configuration_acknowledged_application_status",
                "configuration_acknowledged_application_sha256",
                "configuration_acknowledged_application_request_id",
                "device_capabilities_status",
                "device_capabilities_sha256",
            ]
        );
        assert_eq!(
            key_names(RecordingProvenanceKey::LEGACY_BASE),
            [
                "configuration_state_status",
                "configuration_state_sha256",
                "configuration_acknowledged_application_status",
                "device_capabilities_status",
                "device_capabilities_sha256",
            ]
        );
        for key in RecordingProvenanceKey::ALL {
            assert_eq!(RecordingProvenanceKey::from_key(key.key()), Some(key));
        }
        assert_eq!(
            ConfigurationStateMetadataKey::ALL.map(ConfigurationStateMetadataKey::key),
            [
                "configuration_session_generation",
                "configuration_request_id",
                "configuration_apply_status",
                "configuration_acknowledged_request_id",
                "configuration_readback_mode",
                "configuration_current_origin",
                "configuration_applied_origin",
                "configuration_recording_phase",
                "configuration_sensor_policy",
            ]
        );
        for key in ConfigurationStateMetadataKey::ALL {
            assert_eq!(
                ConfigurationStateMetadataKey::from_key(key.key()),
                Some(key)
            );
        }
    }
}
