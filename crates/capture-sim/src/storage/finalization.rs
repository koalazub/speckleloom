use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use native_raw_evt3::RawEvt3Error;
use native_stream_types::{PiezoCodecError, SensorGeometryError};

use crate::digest::OutputHash;

use super::faults::VfsOperation;
use super::vfs::{
    AppendOpen, HandleId, StorageAccounting, StorageError, StorageInvariantViolation,
    StorageOperationResult, TruncateOpen, Vfs, VfsPath,
};

pub const RECORDING_INCOMPLETE_SUFFIX: &str = ".incomplete";
pub const RECORDING_MARKER_CONTENT: &[u8] = b"speckle-native-completion-v1\nstate=incomplete-or-unconfirmed\nreason=successful-file-finalization-sync-and-close-not-acknowledged\n";
pub const RECORDING_RECOVERY_SUFFIX: &str = ".incomplete.recovery";
pub const DERIVED_MCAP_MARKER_SUFFIX: &str = ".incomplete";
pub const DERIVED_MCAP_MARKER_CONTENT: &[u8] =
    b"This derived MCAP is incomplete. Do not consume it.\n";
pub const RRD_INCOMPLETE_SUFFIX: &str = ".INCOMPLETE.txt";
pub const RRD_RECOVERY_SUFFIX: &str = ".INCOMPLETE.txt.recovery";
pub const NATIVE_RRD_MARKER_CONTENT: &[u8] = b"This derived Rerun recording is not finalized.\n";
pub const STAGED_RRD_OUTPUT_NAME: &str = "recording.rrd";
pub const STAGED_RRD_RECOVERY_NAME: &str = "publication.INCOMPLETE.txt";
pub const EXPORT_INCOMPLETE_MARKER_NAME: &str = "INCOMPLETE.txt";
pub const EXPORT_INCOMPLETE_MARKER_CONTENT: &[u8] =
    b"This export is incomplete. Do not consume its arrays.\n";
pub const RRD_FINALIZATION_FAILURE_PREFIX: &str = "Native RRD finalization failed: ";

#[derive(Clone, Debug)]
pub struct RawEvt3SourceError {
    source: Arc<RawEvt3Error>,
}

impl RawEvt3SourceError {
    pub fn new(source: RawEvt3Error) -> Self {
        Self {
            source: Arc::new(source),
        }
    }
}

impl fmt::Display for RawEvt3SourceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&*self.source, formatter)
    }
}

impl PartialEq for RawEvt3SourceError {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.source, &other.source)
    }
}

impl Eq for RawEvt3SourceError {}

impl std::error::Error for RawEvt3SourceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArtifactViolation {
    RawHeaderTooShort {
        bytes: u64,
        minimum: u64,
    },
    RawHeaderMagicMismatch,
    RawHeaderSourceIdentity {
        source: RawEvt3SourceError,
    },
    RawHeaderGeometry {
        source: SensorGeometryError,
    },
    RawHeaderEncoding {
        source: RawEvt3SourceError,
    },
    RawCompletionMissing,
    RawCompletionCrcMismatch {
        declared: u32,
        calculated: u32,
    },
    RawCompletionMarkerMismatch,
    RawCompletionTrailerMismatch,
    RawBlockEmpty,
    RawBlockUnaligned {
        length_bytes: usize,
    },
    RawBlockTooLarge {
        length_bytes: usize,
        limit: usize,
    },
    RawReceiptTimestampInvalid,
    RawReceiptMonotonicRegression {
        previous: u64,
        current: u64,
    },
    McapHeaderMagicMismatch,
    McapHeaderTagMismatch,
    McapRecordTruncated {
        offset: usize,
    },
    McapRecordChannelInvalid {
        channel: u8,
    },
    McapRecordTooLarge {
        length_bytes: u64,
        limit: u64,
    },
    McapRecordLengthConversion {
        source: std::num::TryFromIntError,
    },
    McapFooterMissing,
    McapFooterPayloadMismatch,
    McapTrailingBytes {
        remaining: usize,
    },
    RrdTooShort {
        bytes: u64,
        minimum: u64,
    },
    RrdHeaderMismatch,
    RrdFooterMissing,
    RrdFooterCrcMismatch {
        declared: u32,
        calculated: u32,
    },
    RrdValidationLimitExceeded {
        bytes: u64,
        limit: u64,
    },
    RrdBudgetExceeded {
        bytes: u64,
        limit_bytes: u64,
    },
    PiezoSpoolTruncatedHeader {
        offset: usize,
    },
    PiezoSpoolTruncatedPayload {
        offset: usize,
        declared: u32,
        remaining: usize,
    },
    PiezoSpoolRecordTooLarge {
        length_bytes: u32,
        limit: usize,
    },
    PiezoSpoolLengthConversion {
        source: std::num::TryFromIntError,
    },
    PiezoSpoolEncode {
        source: PiezoCodecError,
    },
    PiezoSpoolPayloadInvalid {
        source: PiezoCodecError,
    },
    SettingsNotUtf8,
    SettingsEmpty,
    SettingsMalformedLine {
        line: u64,
    },
    SettingsNotRegularFile,
    ReplaySourceTooShort {
        bytes: u64,
        minimum: u64,
    },
    ReplaySourceNotRegularFile,
    ReplayIndexMagicMismatch,
    ReplayIndexVersionMismatch {
        expected: u32,
        actual: u32,
    },
    ReplayIndexTruncated,
    ReplayIndexIntegerConversion {
        source: std::num::TryFromIntError,
    },
    ReplayIndexHeaderLengthMismatch {
        expected: usize,
        actual: u32,
    },
    ReplayIndexSectionLengthOverflow,
    ReplayIndexEntriesLengthMismatch {
        expected: usize,
        actual: usize,
    },
    ReplayIndexChannelsLengthMismatch {
        expected: usize,
        actual: usize,
    },
    ReplayIndexActivityLengthMismatch {
        expected: usize,
        actual: usize,
    },
    ReplayIndexEntriesCrcMismatch {
        declared: u32,
        calculated: u32,
    },
    ReplayIndexActivityCrcMismatch {
        declared: u32,
        calculated: u32,
    },
    ReplayIndexCrcMismatch {
        declared: u32,
        calculated: u32,
    },
    ReplayIndexSourceLengthMismatch {
        expected: u64,
        actual: u64,
    },
    ClipInputNotCompleteMcap,
    ClipFilteredWithoutFilters,
    ClipWindowInvalid,
    ClipDecodedBudgetExceeded {
        bytes: u64,
        limit: u64,
    },
    ClipOutputBudgetExceeded {
        bytes: u64,
        limit: u64,
    },
    ClipPayloadEmpty,
}

impl fmt::Display for ArtifactViolation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RawHeaderTooShort { bytes, minimum } => write!(
                formatter,
                "raw EVT3 file has {bytes} bytes, below the {minimum}-byte header"
            ),
            Self::RawHeaderMagicMismatch => {
                formatter.write_str("raw EVT3 file magic does not match PCAPEV3E")
            }
            Self::RawHeaderSourceIdentity { source } => {
                write!(
                    formatter,
                    "raw EVT3 header source identity is invalid: {source}"
                )
            }
            Self::RawHeaderGeometry { source } => {
                write!(formatter, "raw EVT3 header geometry is invalid: {source}")
            }
            Self::RawHeaderEncoding { source } => {
                write!(formatter, "raw EVT3 header encoding failed: {source}")
            }
            Self::RawCompletionMissing => {
                formatter.write_str("raw EVT3 completion record is missing")
            }
            Self::RawCompletionCrcMismatch {
                declared,
                calculated,
            } => write!(
                formatter,
                "raw EVT3 completion CRC is 0x{declared:08x}, expected 0x{calculated:08x}"
            ),
            Self::RawCompletionMarkerMismatch => {
                formatter.write_str("raw EVT3 completion marker PCAPDONE is absent")
            }
            Self::RawCompletionTrailerMismatch => {
                formatter.write_str("raw EVT3 completion trailer ENDR is absent")
            }
            Self::RawBlockEmpty => formatter.write_str("raw EVT3 block is empty"),
            Self::RawBlockUnaligned { length_bytes } => write!(
                formatter,
                "raw EVT3 block length {length_bytes} is not aligned to 16-bit words"
            ),
            Self::RawBlockTooLarge {
                length_bytes,
                limit,
            } => write!(
                formatter,
                "raw EVT3 block length {length_bytes} exceeds limit {limit}"
            ),
            Self::RawReceiptTimestampInvalid => {
                formatter.write_str("raw EVT3 host receipt UNIX timestamp is zero")
            }
            Self::RawReceiptMonotonicRegression { previous, current } => write!(
                formatter,
                "raw EVT3 host receipt monotonic time regressed from {previous} to {current}"
            ),
            Self::McapHeaderMagicMismatch => {
                formatter.write_str("MCAP header magic does not match")
            }
            Self::McapHeaderTagMismatch => {
                formatter.write_str("MCAP simulated header tag does not match")
            }
            Self::McapRecordTruncated { offset } => {
                write!(formatter, "MCAP record at offset {offset} is truncated")
            }
            Self::McapRecordChannelInvalid { channel } => {
                write!(formatter, "MCAP record channel {channel} is invalid")
            }
            Self::McapRecordTooLarge {
                length_bytes,
                limit,
            } => write!(
                formatter,
                "MCAP record length {length_bytes} exceeds limit {limit}"
            ),
            Self::McapRecordLengthConversion { source } => {
                write!(formatter, "MCAP record length conversion failed: {source}")
            }
            Self::McapFooterMissing => formatter.write_str("MCAP completion footer is missing"),
            Self::McapFooterPayloadMismatch => {
                formatter.write_str("MCAP completion footer payload does not match")
            }
            Self::McapTrailingBytes { remaining } => {
                write!(formatter, "MCAP artifact has {remaining} trailing bytes")
            }
            Self::RrdTooShort { bytes, minimum } => write!(
                formatter,
                "RRD artifact has {bytes} bytes, below the {minimum}-byte envelope"
            ),
            Self::RrdHeaderMismatch => formatter.write_str("RRD header does not match"),
            Self::RrdFooterMissing => formatter.write_str("RRD footer is missing"),
            Self::RrdFooterCrcMismatch {
                declared,
                calculated,
            } => write!(
                formatter,
                "RRD footer CRC is 0x{declared:08x}, expected 0x{calculated:08x}"
            ),
            Self::RrdValidationLimitExceeded { bytes, limit } => write!(
                formatter,
                "RRD validation length {bytes} exceeds limit {limit}"
            ),
            Self::RrdBudgetExceeded { bytes, limit_bytes } => {
                write!(
                    formatter,
                    "RRD artifact {bytes} bytes exceed budget {limit_bytes}"
                )
            }
            Self::PiezoSpoolTruncatedHeader { offset } => {
                write!(
                    formatter,
                    "piezo spool ends inside a length header at byte {offset}"
                )
            }
            Self::PiezoSpoolTruncatedPayload {
                offset,
                declared,
                remaining,
            } => write!(
                formatter,
                "piezo spool record at byte {offset} declares {declared} bytes with {remaining} remaining"
            ),
            Self::PiezoSpoolRecordTooLarge {
                length_bytes,
                limit,
            } => write!(
                formatter,
                "piezo spool record length {length_bytes} exceeds limit {limit}"
            ),
            Self::PiezoSpoolLengthConversion { source } => {
                write!(
                    formatter,
                    "piezo spool record length conversion failed: {source}"
                )
            }
            Self::PiezoSpoolEncode { source } => {
                write!(formatter, "piezo spool batch encoding failed: {source}")
            }
            Self::PiezoSpoolPayloadInvalid { source } => {
                write!(formatter, "piezo spool payload is invalid: {source}")
            }
            Self::SettingsNotUtf8 => formatter.write_str("settings file is not valid UTF-8"),
            Self::SettingsEmpty => formatter.write_str("settings document is empty"),
            Self::SettingsMalformedLine { line } => {
                write!(formatter, "settings line {line} is malformed")
            }
            Self::SettingsNotRegularFile => {
                formatter.write_str("settings destination is not a regular file")
            }
            Self::ReplaySourceNotRegularFile => {
                formatter.write_str("replay source is not a regular file")
            }
            Self::ReplaySourceTooShort { bytes, minimum } => write!(
                formatter,
                "replay source has {bytes} bytes, below the {minimum}-byte MCAP minimum"
            ),
            Self::ReplayIndexMagicMismatch => {
                formatter.write_str("replay index magic does not match PCAPRIDX")
            }
            Self::ReplayIndexVersionMismatch { expected, actual } => write!(
                formatter,
                "replay index version {actual} does not match expected {expected}"
            ),
            Self::ReplayIndexTruncated => formatter.write_str("replay index is truncated"),
            Self::ReplayIndexIntegerConversion { source } => {
                write!(
                    formatter,
                    "replay index integer conversion failed: {source}"
                )
            }
            Self::ReplayIndexHeaderLengthMismatch { expected, actual } => write!(
                formatter,
                "replay index declares {actual} header bytes; expected {expected}"
            ),
            Self::ReplayIndexSectionLengthOverflow => {
                formatter.write_str("replay index section length overflows usize")
            }
            Self::ReplayIndexEntriesLengthMismatch { expected, actual } => write!(
                formatter,
                "replay index entries section has {actual} bytes; expected {expected}"
            ),
            Self::ReplayIndexChannelsLengthMismatch { expected, actual } => write!(
                formatter,
                "replay index channels section has {actual} bytes; expected {expected}"
            ),
            Self::ReplayIndexActivityLengthMismatch { expected, actual } => write!(
                formatter,
                "replay index activity section has {actual} bytes; expected {expected}"
            ),
            Self::ReplayIndexEntriesCrcMismatch {
                declared,
                calculated,
            } => write!(
                formatter,
                "replay index entries CRC is 0x{declared:08x}, expected 0x{calculated:08x}"
            ),
            Self::ReplayIndexActivityCrcMismatch {
                declared,
                calculated,
            } => write!(
                formatter,
                "replay index activity CRC is 0x{declared:08x}, expected 0x{calculated:08x}"
            ),
            Self::ReplayIndexCrcMismatch {
                declared,
                calculated,
            } => write!(
                formatter,
                "replay index CRC is 0x{declared:08x}, expected 0x{calculated:08x}"
            ),
            Self::ReplayIndexSourceLengthMismatch { expected, actual } => write!(
                formatter,
                "replay index source length {actual} does not match expected {expected}"
            ),
            Self::ClipInputNotCompleteMcap => {
                formatter.write_str("clip input is not a complete MCAP artifact")
            }
            Self::ClipFilteredWithoutFilters => {
                formatter.write_str("filtered clip export requires at least one filter")
            }
            Self::ClipWindowInvalid => {
                formatter.write_str("clip end must be greater than clip start")
            }
            Self::ClipDecodedBudgetExceeded { bytes, limit } => write!(
                formatter,
                "clip decoded sensor bytes {bytes} exceed limit {limit}"
            ),
            Self::ClipOutputBudgetExceeded { bytes, limit } => write!(
                formatter,
                "clip output payload bytes {bytes} exceed limit {limit}"
            ),
            Self::ClipPayloadEmpty => formatter.write_str("clip payload is empty"),
        }
    }
}

impl std::error::Error for ArtifactViolation {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::RawHeaderSourceIdentity { source } => Some(source),
            Self::RawHeaderGeometry { source } => Some(source),
            Self::RawHeaderEncoding { source } => Some(source),
            Self::McapRecordLengthConversion { source } => Some(source),
            Self::PiezoSpoolLengthConversion { source } => Some(source),
            Self::PiezoSpoolEncode { source } => Some(source),
            Self::PiezoSpoolPayloadInvalid { source } => Some(source),
            Self::ReplayIndexIntegerConversion { source } => Some(source),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FinalizationStage {
    InspectDestination,
    OpenFile,
    ReserveDestination,
    ReserveOutput,
    CreateDestination,
    CreateTemporary,
    ReserveMarker,
    WriteMarker,
    FlushMarker,
    SyncMarker,
    SyncDirectory,
    CreateRecovery,
    WriteRecovery,
    FlushRecovery,
    SyncRecovery,
    CommitMarker,
    ValidatePublication,
    CheckBudget,
    Publish,
    SyncArtifact,
    FlushArtifact,
    CloseArtifact,
    WriteArtifact,
    ValidateArtifact,
    RemoveMarker,
    SyncMarkerRemoval,
    RemoveRecovery,
    RestoreMarker,
    RemoveTemporary,
    Cleanup,
    PersistError,
    Release,
}

impl FinalizationStage {
    pub const fn name(self) -> &'static str {
        match self {
            Self::InspectDestination => "inspect_destination",
            Self::OpenFile => "open_file",
            Self::ReserveDestination => "reserve_destination",
            Self::ReserveOutput => "reserve_output",
            Self::CreateDestination => "create_destination",
            Self::CreateTemporary => "create_temporary",
            Self::ReserveMarker => "reserve_marker",
            Self::WriteMarker => "write_marker",
            Self::FlushMarker => "flush_marker",
            Self::SyncMarker => "sync_marker",
            Self::SyncDirectory => "sync_directory",
            Self::CreateRecovery => "create_recovery",
            Self::WriteRecovery => "write_recovery",
            Self::FlushRecovery => "flush_recovery",
            Self::SyncRecovery => "sync_recovery",
            Self::CommitMarker => "commit_marker",
            Self::ValidatePublication => "validate_publication",
            Self::CheckBudget => "check_budget",
            Self::Publish => "publish",
            Self::SyncArtifact => "sync_artifact",
            Self::FlushArtifact => "flush_artifact",
            Self::CloseArtifact => "close_artifact",
            Self::WriteArtifact => "write_artifact",
            Self::ValidateArtifact => "validate_artifact",
            Self::RemoveMarker => "remove_marker",
            Self::SyncMarkerRemoval => "sync_marker_removal",
            Self::RemoveRecovery => "remove_recovery",
            Self::RestoreMarker => "restore_marker",
            Self::RemoveTemporary => "remove_temporary",
            Self::Cleanup => "cleanup",
            Self::PersistError => "persist_error",
            Self::Release => "release",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FinalizationErrorKind {
    StorageFailure,
    MarkerCollision,
    RecoveryCollision,
    MarkerReplaced,
    DestinationExists,
    PublicationChanged,
    BudgetExceeded {
        limit_bytes: u64,
        bytes: u64,
    },
    SourceChanged {
        path: VfsPath,
        expected: OutputHash,
        actual: OutputHash,
    },
    RecoveryRequired,
    RecoveryNotRequired,
    Validation(ArtifactViolation),
    InvalidState,
    PreconditionFailed,
}

impl fmt::Display for FinalizationErrorKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StorageFailure => formatter.write_str("storage failure"),
            Self::MarkerCollision => formatter.write_str("marker collision"),
            Self::RecoveryCollision => formatter.write_str("recovery marker collision"),
            Self::MarkerReplaced => formatter.write_str("marker was replaced"),
            Self::DestinationExists => formatter.write_str("destination already exists"),
            Self::PublicationChanged => formatter.write_str("publication changed"),
            Self::BudgetExceeded { limit_bytes, bytes } => {
                write!(formatter, "{bytes} bytes exceed budget {limit_bytes}")
            }
            Self::SourceChanged { path, .. } => {
                write!(formatter, "source '{}' changed", path.as_str())
            }
            Self::RecoveryRequired => formatter.write_str("explicit recovery is required"),
            Self::RecoveryNotRequired => formatter.write_str("explicit recovery is not required"),
            Self::Validation(violation) => {
                write!(formatter, "artifact validation failed: {violation}")
            }
            Self::InvalidState => formatter.write_str("invalid lifecycle state"),
            Self::PreconditionFailed => formatter.write_str("precondition failed"),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FinalizationErrorDetails {
    pub destination: Option<VfsPath>,
    pub marker: Option<VfsPath>,
    pub recovery: Option<VfsPath>,
    pub retained: Option<VfsPath>,
    pub cause: Option<StorageError>,
    pub cleanup_error: Option<StorageError>,
    pub persist_error: Option<StorageError>,
    pub recovery_retained: bool,
    pub marker_restored: bool,
    pub publication_incomplete: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FinalizationError {
    pub stage: FinalizationStage,
    pub kind: FinalizationErrorKind,
    details: Box<FinalizationErrorDetails>,
}

impl Deref for FinalizationError {
    type Target = FinalizationErrorDetails;

    fn deref(&self) -> &Self::Target {
        &self.details
    }
}

impl DerefMut for FinalizationError {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.details
    }
}

impl FinalizationError {
    pub fn storage(stage: FinalizationStage, source: StorageError) -> Self {
        Self {
            stage,
            kind: FinalizationErrorKind::StorageFailure,
            details: Box::new(FinalizationErrorDetails {
                cause: Some(source),
                ..FinalizationErrorDetails::default()
            }),
        }
    }

    pub fn failure(stage: FinalizationStage, kind: FinalizationErrorKind) -> Self {
        Self {
            stage,
            kind,
            details: Box::default(),
        }
    }

    pub fn validation(stage: FinalizationStage, violation: ArtifactViolation) -> Self {
        Self::failure(stage, FinalizationErrorKind::Validation(violation))
    }

    pub fn with_destination(mut self, destination: &VfsPath) -> Self {
        self.destination = Some(destination.clone());
        self
    }

    pub fn with_marker(mut self, marker: &VfsPath) -> Self {
        self.marker = Some(marker.clone());
        self
    }

    pub fn with_recovery(mut self, recovery: &VfsPath) -> Self {
        self.recovery = Some(recovery.clone());
        self
    }

    pub fn with_retained(mut self, retained: &VfsPath) -> Self {
        self.retained = Some(retained.clone());
        self
    }

    pub(crate) fn record_cleanup(&mut self, source: StorageError) {
        if self.cleanup_error.is_none() {
            self.cleanup_error = Some(source);
        } else if self.persist_error.is_none() {
            self.persist_error = Some(source);
        }
    }

    pub(crate) fn record_persist(&mut self, source: StorageError) {
        if self.persist_error.is_none() {
            self.persist_error = Some(source);
        } else if self.cause.is_none() {
            self.cause = Some(source);
        }
    }
}

impl fmt::Display for FinalizationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "finalization failed at {}: {}",
            self.stage.name(),
            self.kind
        )?;
        if let Some(cause) = &self.cause {
            write!(formatter, ": {cause}")?;
        }
        if let Some(destination) = &self.destination {
            write!(formatter, "; destination={}", destination.as_str())?;
        }
        if let Some(marker) = &self.marker {
            write!(formatter, "; marker={}", marker.as_str())?;
        }
        if let Some(recovery) = &self.recovery {
            write!(formatter, "; recovery={}", recovery.as_str())?;
        }
        if self.recovery_retained {
            formatter.write_str("; recovery retained")?;
        }
        if self.marker_restored {
            formatter.write_str("; marker restored")?;
        }
        if self.publication_incomplete {
            formatter.write_str("; publication incomplete")?;
        }
        if let Some(cleanup) = &self.cleanup_error {
            write!(formatter, "; cleanup failed: {cleanup}")?;
        }
        if let Some(persist) = &self.persist_error {
            write!(formatter, "; marker persistence failed: {persist}")?;
        }
        Ok(())
    }
}

impl std::error::Error for FinalizationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.cause
            .as_ref()
            .map(|source| source as &(dyn std::error::Error + 'static))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingMarkerPaths {
    pub marker: VfsPath,
    pub recovery: VfsPath,
}

pub fn recording_marker_paths(path: &VfsPath) -> Result<RecordingMarkerPaths, FinalizationError> {
    let marker = path
        .with_suffix(RECORDING_INCOMPLETE_SUFFIX)
        .map_err(|reason| {
            FinalizationError::storage(
                FinalizationStage::ReserveMarker,
                StorageError::InvalidPath {
                    path: format!("{}{}", path.as_str(), RECORDING_INCOMPLETE_SUFFIX),
                    reason,
                },
            )
        })?;
    let recovery = marker.with_suffix(".recovery").map_err(|reason| {
        FinalizationError::storage(
            FinalizationStage::ReserveMarker,
            StorageError::InvalidPath {
                path: format!("{}{}", marker.as_str(), ".recovery"),
                reason,
            },
        )
    })?;
    Ok(RecordingMarkerPaths { marker, recovery })
}

pub fn recording_marker_path(path: &VfsPath) -> Result<VfsPath, FinalizationError> {
    recording_marker_paths(path).map(|paths| paths.marker)
}

pub fn derived_mcap_marker_path(path: &VfsPath) -> Result<VfsPath, FinalizationError> {
    path.with_suffix(DERIVED_MCAP_MARKER_SUFFIX)
        .map_err(|reason| {
            FinalizationError::storage(
                FinalizationStage::ReserveMarker,
                StorageError::InvalidPath {
                    path: format!("{}{}", path.as_str(), DERIVED_MCAP_MARKER_SUFFIX),
                    reason,
                },
            )
        })
}

pub fn rrd_marker_path(path: &VfsPath) -> Result<VfsPath, FinalizationError> {
    path.with_suffix(RRD_INCOMPLETE_SUFFIX).map_err(|reason| {
        FinalizationError::storage(
            FinalizationStage::ReserveMarker,
            StorageError::InvalidPath {
                path: format!("{}{}", path.as_str(), RRD_INCOMPLETE_SUFFIX),
                reason,
            },
        )
    })
}

pub fn rrd_marker_paths(path: &VfsPath) -> Result<(VfsPath, VfsPath), FinalizationError> {
    let marker = rrd_marker_path(path)?;
    let recovery = marker.with_suffix(".recovery").map_err(|reason| {
        FinalizationError::storage(
            FinalizationStage::ReserveMarker,
            StorageError::InvalidPath {
                path: format!("{}{}", marker.as_str(), ".recovery"),
                reason,
            },
        )
    })?;
    Ok((marker, recovery))
}

pub fn export_marker_path(directory: &VfsPath) -> Result<VfsPath, FinalizationError> {
    directory
        .join(EXPORT_INCOMPLETE_MARKER_NAME)
        .map_err(|reason| {
            FinalizationError::storage(
                FinalizationStage::ReserveMarker,
                StorageError::InvalidPath {
                    path: format!("{}/{}", directory.as_str(), EXPORT_INCOMPLETE_MARKER_NAME),
                    reason,
                },
            )
        })
}

fn parent_directory(path: &VfsPath) -> VfsPath {
    path.parent().unwrap_or_else(VfsPath::root)
}

fn is_not_found(error: &StorageError) -> bool {
    matches!(error, StorageError::NotFound { .. })
}

fn path_exists(vfs: &Vfs, path: &VfsPath) -> bool {
    match vfs.symlink_metadata(path) {
        Ok(_) => true,
        Err(StorageError::NotFound { .. }) => false,
        Err(_) => true,
    }
}

fn remove_file_ignoring_missing(vfs: &mut Vfs, path: &VfsPath) -> Result<(), StorageError> {
    match vfs.remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if is_not_found(&error) => Ok(()),
        Err(error) => Err(error),
    }
}

fn remove_dir_ignoring_missing(vfs: &mut Vfs, path: &VfsPath) -> Result<(), StorageError> {
    match vfs.remove_dir(path) {
        Ok(()) => Ok(()),
        Err(error) if is_not_found(&error) => Ok(()),
        Err(error) => Err(error),
    }
}

fn remove_dir_all_ignoring_missing(vfs: &mut Vfs, path: &VfsPath) -> Result<(), StorageError> {
    match vfs.remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if is_not_found(&error) => Ok(()),
        Err(error) => Err(error),
    }
}

fn create_marker_copy(vfs: &mut Vfs, path: &VfsPath) -> Result<(), StorageError> {
    let handle = vfs.create_new_file(path)?;
    let write_result = vfs.write_all(handle, RECORDING_MARKER_CONTENT);
    let flush_result = if write_result.is_ok() {
        vfs.flush(handle)
    } else {
        Ok(())
    };
    let sync_result = if write_result.is_ok() && flush_result.is_ok() {
        vfs.sync_file(handle)
    } else {
        Ok(())
    };
    let close_result = vfs.close(handle);
    write_result?;
    flush_result?;
    sync_result?;
    close_result
}

fn cleanup_marker_paths(vfs: &mut Vfs, paths: &RecordingMarkerPaths) -> Result<(), StorageError> {
    let mut first_error = None;
    if let Err(error) = remove_file_ignoring_missing(vfs, &paths.marker) {
        first_error = Some(error);
    }
    if let Err(error) = remove_file_ignoring_missing(vfs, &paths.recovery)
        && first_error.is_none()
    {
        first_error = Some(error);
    }
    let parent = parent_directory(&paths.marker);
    if let Err(error) = vfs.sync_dir(&parent)
        && first_error.is_none()
    {
        first_error = Some(error);
    }
    match first_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

fn cleanup_single_marker_and_parent(vfs: &mut Vfs, marker: &VfsPath) -> Result<(), StorageError> {
    let mut first_error = None;
    if let Err(error) = remove_file_ignoring_missing(vfs, marker) {
        first_error = Some(error);
    }
    let parent = parent_directory(marker);
    if let Err(error) = vfs.sync_dir(&parent)
        && first_error.is_none()
    {
        first_error = Some(error);
    }
    match first_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

fn sync_existing_file(
    vfs: &mut Vfs,
    path: &VfsPath,
    stage: FinalizationStage,
) -> Result<(), FinalizationError> {
    let handle = vfs
        .open_append_file(path, AppendOpen::Existing)
        .map_err(|error| FinalizationError::storage(stage, error).with_destination(path))?;
    let sync_result = vfs.sync_file(handle);
    let close_error = vfs.close(handle).err();
    if let Err(error) = sync_result {
        let mut final_error = FinalizationError::storage(stage, error).with_destination(path);
        if let Some(close_error) = close_error {
            final_error.record_cleanup(close_error);
        }
        return Err(final_error);
    }
    if let Some(error) = close_error {
        return Err(
            FinalizationError::storage(FinalizationStage::CloseArtifact, error)
                .with_destination(path),
        );
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordingMarkerState {
    Incomplete,
    RecoveryRetained { marker_present: bool },
    Committed,
    Aborted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingMarker {
    pub recording: VfsPath,
    pub paths: RecordingMarkerPaths,
    state: RecordingMarkerState,
}

impl RecordingMarker {
    pub fn begin(vfs: &mut Vfs, recording: &VfsPath) -> Result<Self, FinalizationError> {
        let paths = recording_marker_paths(recording)?;
        match vfs.symlink_metadata(&paths.recovery) {
            Ok(_) => {
                return Err(FinalizationError::failure(
                    FinalizationStage::ReserveMarker,
                    FinalizationErrorKind::MarkerCollision,
                )
                .with_destination(recording)
                .with_marker(&paths.marker)
                .with_recovery(&paths.recovery));
            }
            Err(error) if is_not_found(&error) => {}
            Err(error) => {
                return Err(
                    FinalizationError::storage(FinalizationStage::ReserveMarker, error)
                        .with_destination(recording)
                        .with_marker(&paths.marker)
                        .with_recovery(&paths.recovery),
                );
            }
        }
        let handle = vfs.create_new_file(&paths.marker).map_err(|error| {
            FinalizationError::storage(FinalizationStage::ReserveMarker, error)
                .with_destination(recording)
                .with_marker(&paths.marker)
                .with_recovery(&paths.recovery)
        })?;
        let write_result = vfs.write_all(handle, RECORDING_MARKER_CONTENT);
        let flush_result = vfs.flush(handle);
        let sync_result = vfs.sync_file(handle);
        let close_result = vfs.close(handle);
        let marker_result = if let Err(error) = write_result {
            Err(
                FinalizationError::storage(FinalizationStage::WriteMarker, error)
                    .with_destination(recording)
                    .with_marker(&paths.marker)
                    .with_recovery(&paths.recovery),
            )
        } else if let Err(error) = flush_result {
            Err(
                FinalizationError::storage(FinalizationStage::FlushMarker, error)
                    .with_destination(recording)
                    .with_marker(&paths.marker)
                    .with_recovery(&paths.recovery),
            )
        } else if let Err(error) = sync_result {
            Err(
                FinalizationError::storage(FinalizationStage::SyncMarker, error)
                    .with_destination(recording)
                    .with_marker(&paths.marker)
                    .with_recovery(&paths.recovery),
            )
        } else if let Err(error) = close_result {
            Err(
                FinalizationError::storage(FinalizationStage::CloseArtifact, error)
                    .with_destination(recording)
                    .with_marker(&paths.marker)
                    .with_recovery(&paths.recovery),
            )
        } else {
            Ok(())
        };
        if let Err(mut error) = marker_result {
            if let Err(cleanup_error) = cleanup_marker_paths(vfs, &paths) {
                error.record_cleanup(cleanup_error);
            }
            return Err(error);
        }
        let parent = parent_directory(&paths.marker);
        if let Err(error) = vfs.sync_dir(&parent) {
            let mut final_error =
                FinalizationError::storage(FinalizationStage::SyncDirectory, error)
                    .with_destination(recording)
                    .with_marker(&paths.marker)
                    .with_recovery(&paths.recovery);
            if let Err(cleanup_error) = cleanup_marker_paths(vfs, &paths) {
                final_error.record_cleanup(cleanup_error);
            }
            return Err(final_error);
        }
        Ok(Self {
            recording: recording.clone(),
            paths,
            state: RecordingMarkerState::Incomplete,
        })
    }

    pub const fn state(&self) -> RecordingMarkerState {
        self.state
    }

    pub fn finish(&mut self, vfs: &mut Vfs) -> Result<(), FinalizationError> {
        if !matches!(
            self.state,
            RecordingMarkerState::Incomplete | RecordingMarkerState::RecoveryRetained { .. }
        ) {
            return Err(FinalizationError::failure(
                FinalizationStage::CommitMarker,
                FinalizationErrorKind::InvalidState,
            )
            .with_destination(&self.recording)
            .with_marker(&self.paths.marker)
            .with_recovery(&self.paths.recovery));
        }
        let marker = self.paths.marker.clone();
        let recovery = self.paths.recovery.clone();
        let parent = parent_directory(&marker);
        let mut recovery_owned = false;
        let result = (|| -> Result<(), FinalizationError> {
            match vfs.hard_link(&marker, &recovery) {
                Ok(()) => recovery_owned = true,
                Err(StorageError::AlreadyExists { .. }) => {
                    match vfs.same_file(&marker, &recovery) {
                        Ok(true) => recovery_owned = true,
                        Ok(false) => {
                            return Err(FinalizationError::failure(
                                FinalizationStage::CommitMarker,
                                FinalizationErrorKind::MarkerCollision,
                            )
                            .with_destination(&self.recording)
                            .with_marker(&marker)
                            .with_recovery(&recovery));
                        }
                        Err(error) => {
                            return Err(FinalizationError::storage(
                                FinalizationStage::CommitMarker,
                                error,
                            )
                            .with_destination(&self.recording)
                            .with_marker(&marker)
                            .with_recovery(&recovery));
                        }
                    }
                }
                Err(error) => {
                    return Err(
                        FinalizationError::storage(FinalizationStage::CommitMarker, error)
                            .with_destination(&self.recording)
                            .with_marker(&marker)
                            .with_recovery(&recovery),
                    );
                }
            }
            vfs.sync_dir(&parent).map_err(|error| {
                FinalizationError::storage(FinalizationStage::SyncDirectory, error)
                    .with_destination(&self.recording)
                    .with_marker(&marker)
                    .with_recovery(&recovery)
            })?;
            vfs.remove_file(&marker).map_err(|error| {
                FinalizationError::storage(FinalizationStage::RemoveMarker, error)
                    .with_destination(&self.recording)
                    .with_marker(&marker)
                    .with_recovery(&recovery)
            })?;
            vfs.sync_dir(&parent).map_err(|error| {
                FinalizationError::storage(FinalizationStage::SyncMarkerRemoval, error)
                    .with_destination(&self.recording)
                    .with_marker(&marker)
                    .with_recovery(&recovery)
            })?;
            vfs.remove_file(&recovery).map_err(|error| {
                FinalizationError::storage(FinalizationStage::RemoveRecovery, error)
                    .with_destination(&self.recording)
                    .with_marker(&marker)
                    .with_recovery(&recovery)
            })?;
            vfs.sync_dir(&parent).map_err(|error| {
                FinalizationError::storage(FinalizationStage::SyncDirectory, error)
                    .with_destination(&self.recording)
                    .with_marker(&marker)
                    .with_recovery(&recovery)
            })?;
            Ok(())
        })();
        if let Err(mut error) = result {
            error = error
                .with_destination(&self.recording)
                .with_marker(&marker)
                .with_recovery(&recovery);
            if recovery_owned {
                error.recovery_retained = true;
                if !path_exists(vfs, &recovery) {
                    if path_exists(vfs, &marker) {
                        if let Err(restore_error) = vfs.hard_link(&marker, &recovery) {
                            error.record_cleanup(restore_error);
                        }
                    } else if let Err(restore_error) = create_marker_copy(vfs, &recovery) {
                        error.record_cleanup(restore_error);
                    }
                }
                if !path_exists(vfs, &marker) {
                    match vfs.hard_link(&recovery, &marker) {
                        Ok(()) => {
                            error.marker_restored = true;
                            if let Err(sync_error) = vfs.sync_dir(&parent) {
                                error.record_cleanup(sync_error);
                            }
                        }
                        Err(StorageError::AlreadyExists { .. }) => {}
                        Err(restore_error) => error.record_cleanup(restore_error),
                    }
                }
                if path_exists(vfs, &marker)
                    && path_exists(vfs, &recovery)
                    && let Err(sync_error) = vfs.sync_dir(&parent)
                {
                    error.record_cleanup(sync_error);
                }
                self.state = RecordingMarkerState::RecoveryRetained {
                    marker_present: path_exists(vfs, &marker),
                };
            }
            return Err(error);
        }
        self.state = RecordingMarkerState::Committed;
        Ok(())
    }

    pub fn abort_failed_start(vfs: &mut Vfs, recording: &VfsPath) -> Result<(), FinalizationError> {
        let paths = recording_marker_paths(recording)?;
        cleanup_marker_paths(vfs, &paths).map_err(|error| {
            FinalizationError::storage(FinalizationStage::Cleanup, error)
                .with_destination(recording)
                .with_marker(&paths.marker)
                .with_recovery(&paths.recovery)
        })
    }

    pub fn discard_incomplete_output(
        vfs: &mut Vfs,
        recording: &VfsPath,
    ) -> Result<(), FinalizationError> {
        let paths = recording_marker_paths(recording)?;
        let mut first_error = None;
        for candidate in [&paths.marker, &paths.recovery, recording] {
            if let Err(error) = remove_file_ignoring_missing(vfs, candidate)
                && first_error.is_none()
            {
                first_error = Some(error);
            }
        }
        let parent = parent_directory(recording);
        if let Err(error) = vfs.sync_dir(&parent)
            && first_error.is_none()
        {
            first_error = Some(error);
        }
        match first_error {
            Some(error) => Err(
                FinalizationError::storage(FinalizationStage::Cleanup, error)
                    .with_destination(recording)
                    .with_marker(&paths.marker)
                    .with_recovery(&paths.recovery),
            ),
            None => Ok(()),
        }
    }

    pub fn discard(mut self, vfs: &mut Vfs) -> Result<(), FinalizationError> {
        let recording = self.recording.clone();
        let paths = self.paths.clone();
        let mut first_error = None;
        for candidate in [&paths.marker, &paths.recovery, &recording] {
            if let Err(error) = remove_file_ignoring_missing(vfs, candidate)
                && first_error.is_none()
            {
                first_error = Some(error);
            }
        }
        let parent = parent_directory(&recording);
        if let Err(error) = vfs.sync_dir(&parent)
            && first_error.is_none()
        {
            first_error = Some(error);
        }
        self.state = RecordingMarkerState::Aborted;
        match first_error {
            Some(error) => Err(
                FinalizationError::storage(FinalizationStage::Cleanup, error)
                    .with_destination(&recording)
                    .with_marker(&paths.marker)
                    .with_recovery(&paths.recovery),
            ),
            None => Ok(()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DerivedMcapState {
    Incomplete,
    MarkerRemoved,
    Committed,
    Released,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DerivedMcapReservation {
    destination: VfsPath,
    marker: VfsPath,
    state: DerivedMcapState,
}

impl DerivedMcapReservation {
    pub fn reserve(
        vfs: &mut Vfs,
        destination: &VfsPath,
    ) -> Result<(Self, HandleId), FinalizationError> {
        if destination.is_root() {
            return Err(FinalizationError::failure(
                FinalizationStage::ReserveDestination,
                FinalizationErrorKind::PreconditionFailed,
            )
            .with_destination(destination));
        }
        match vfs.symlink_metadata(destination) {
            Ok(_) => {
                return Err(FinalizationError::failure(
                    FinalizationStage::InspectDestination,
                    FinalizationErrorKind::DestinationExists,
                )
                .with_destination(destination));
            }
            Err(error) if is_not_found(&error) => {}
            Err(error) => {
                return Err(FinalizationError::storage(
                    FinalizationStage::InspectDestination,
                    error,
                )
                .with_destination(destination));
            }
        }
        let marker = derived_mcap_marker_path(destination)?;
        let marker_handle = match vfs.create_new_file(&marker) {
            Ok(handle) => handle,
            Err(StorageError::AlreadyExists { .. }) => {
                return Err(FinalizationError::failure(
                    FinalizationStage::ReserveMarker,
                    FinalizationErrorKind::MarkerCollision,
                )
                .with_destination(destination)
                .with_marker(&marker));
            }
            Err(error) => {
                return Err(
                    FinalizationError::storage(FinalizationStage::ReserveMarker, error)
                        .with_destination(destination)
                        .with_marker(&marker),
                );
            }
        };
        let write_result = vfs.write_all(marker_handle, DERIVED_MCAP_MARKER_CONTENT);
        let flush_result = vfs.flush(marker_handle);
        let sync_result = vfs.sync_file(marker_handle);
        let close_result = vfs.close(marker_handle);
        let marker_result = if let Err(error) = write_result {
            Err(FinalizationError::storage(
                FinalizationStage::WriteMarker,
                error,
            ))
        } else if let Err(error) = flush_result {
            Err(FinalizationError::storage(
                FinalizationStage::FlushMarker,
                error,
            ))
        } else if let Err(error) = sync_result {
            Err(FinalizationError::storage(
                FinalizationStage::SyncMarker,
                error,
            ))
        } else if let Err(error) = close_result {
            Err(FinalizationError::storage(
                FinalizationStage::CloseArtifact,
                error,
            ))
        } else {
            let parent = parent_directory(&marker);
            vfs.sync_dir(&parent).map_err(|error| {
                FinalizationError::storage(FinalizationStage::SyncDirectory, error)
            })
        };
        if let Err(mut error) = marker_result {
            if let Err(cleanup_error) = cleanup_single_marker_and_parent(vfs, &marker) {
                error.record_cleanup(cleanup_error);
            }
            return Err(error.with_destination(destination).with_marker(&marker));
        }
        let output_handle = match vfs.create_new_file(destination) {
            Ok(handle) => handle,
            Err(error) => {
                let mut final_error =
                    FinalizationError::storage(FinalizationStage::CreateDestination, error)
                        .with_destination(destination)
                        .with_marker(&marker);
                if let Err(cleanup_error) = cleanup_single_marker_and_parent(vfs, &marker) {
                    final_error.record_cleanup(cleanup_error);
                }
                return Err(final_error);
            }
        };
        Ok((
            Self {
                destination: destination.clone(),
                marker,
                state: DerivedMcapState::Incomplete,
            },
            output_handle,
        ))
    }

    pub const fn state(&self) -> DerivedMcapState {
        self.state
    }

    pub fn path(&self) -> &VfsPath {
        &self.destination
    }

    pub fn marker(&self) -> &VfsPath {
        &self.marker
    }

    pub fn commit(&mut self, vfs: &mut Vfs) -> Result<(), FinalizationError> {
        match self.state {
            DerivedMcapState::Committed => return Ok(()),
            DerivedMcapState::Incomplete | DerivedMcapState::MarkerRemoved => {}
            DerivedMcapState::Released => {
                return Err(FinalizationError::failure(
                    FinalizationStage::CommitMarker,
                    FinalizationErrorKind::InvalidState,
                )
                .with_destination(&self.destination)
                .with_marker(&self.marker));
            }
        }
        if matches!(self.state, DerivedMcapState::Incomplete) {
            vfs.remove_file(&self.marker).map_err(|error| {
                FinalizationError::storage(FinalizationStage::RemoveMarker, error)
                    .with_destination(&self.destination)
                    .with_marker(&self.marker)
            })?;
            self.state = DerivedMcapState::MarkerRemoved;
        }
        let parent = parent_directory(&self.marker);
        vfs.sync_dir(&parent).map_err(|error| {
            FinalizationError::storage(FinalizationStage::SyncMarkerRemoval, error)
                .with_destination(&self.destination)
                .with_marker(&self.marker)
        })?;
        self.state = DerivedMcapState::Committed;
        Ok(())
    }

    pub fn release(mut self, vfs: &mut Vfs) -> Result<(), FinalizationError> {
        let result = (|| -> Result<(), FinalizationError> {
            if !matches!(
                self.state,
                DerivedMcapState::Committed | DerivedMcapState::Released
            ) {
                let mut first_error = None;
                if let Err(error) = remove_file_ignoring_missing(vfs, &self.destination) {
                    first_error = Some(error);
                }
                if let Err(error) = remove_file_ignoring_missing(vfs, &self.marker)
                    && first_error.is_none()
                {
                    first_error = Some(error);
                }
                let parent = parent_directory(&self.marker);
                if let Err(error) = vfs.sync_dir(&parent)
                    && first_error.is_none()
                {
                    first_error = Some(error);
                }
                if let Some(error) = first_error {
                    return Err(
                        FinalizationError::storage(FinalizationStage::Cleanup, error)
                            .with_destination(&self.destination)
                            .with_marker(&self.marker),
                    );
                }
            }
            Ok(())
        })();
        self.state = DerivedMcapState::Released;
        result
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RrdReservationState {
    Reserved,
    RecoveryRetained { marker_present: bool },
    Committed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RrdReservation {
    destination: VfsPath,
    marker: VfsPath,
    recovery: VfsPath,
    state: RrdReservationState,
}

fn append_failure_notice(
    vfs: &mut Vfs,
    marker: &VfsPath,
    notice: &[u8],
) -> Result<(), StorageError> {
    let handle = vfs.open_append_file(marker, AppendOpen::Existing)?;
    let write_result = vfs.write_all(handle, notice);
    let flush_result = vfs.flush(handle);
    let sync_result = vfs.sync_file(handle);
    let close_result = vfs.close(handle);
    let mut first_error = None;
    for result in [write_result, flush_result, sync_result, close_result] {
        if let Err(error) = result
            && first_error.is_none()
        {
            first_error = Some(error);
        }
    }
    let parent = parent_directory(marker);
    if let Err(error) = vfs.sync_dir(&parent)
        && first_error.is_none()
    {
        first_error = Some(error);
    }
    match first_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

impl RrdReservation {
    pub fn reserve(vfs: &mut Vfs, destination: &VfsPath) -> Result<Self, FinalizationError> {
        if destination.is_root() {
            return Err(FinalizationError::failure(
                FinalizationStage::ReserveDestination,
                FinalizationErrorKind::PreconditionFailed,
            )
            .with_destination(destination));
        }
        let parent = parent_directory(destination);
        if !parent.is_root() {
            vfs.create_dir_all(&parent).map_err(|error| {
                FinalizationError::storage(FinalizationStage::ReserveDestination, error)
                    .with_destination(destination)
            })?;
        }
        let (marker, recovery) = rrd_marker_paths(destination)?;
        let output_handle = match vfs.create_new_file(destination) {
            Ok(handle) => handle,
            Err(StorageError::AlreadyExists { .. }) => {
                return Err(FinalizationError::failure(
                    FinalizationStage::ReserveDestination,
                    FinalizationErrorKind::DestinationExists,
                )
                .with_destination(destination)
                .with_marker(&marker)
                .with_recovery(&recovery));
            }
            Err(error) => {
                return Err(FinalizationError::storage(
                    FinalizationStage::ReserveDestination,
                    error,
                )
                .with_destination(destination)
                .with_marker(&marker)
                .with_recovery(&recovery));
            }
        };
        let marker_handle = match vfs.create_new_file(&marker) {
            Ok(handle) => handle,
            Err(error) => {
                let kind = if matches!(&error, StorageError::AlreadyExists { .. }) {
                    FinalizationErrorKind::MarkerCollision
                } else {
                    FinalizationErrorKind::StorageFailure
                };
                let mut final_error =
                    FinalizationError::failure(FinalizationStage::ReserveMarker, kind)
                        .with_destination(destination)
                        .with_marker(&marker)
                        .with_recovery(&recovery);
                final_error.cause = Some(error);
                if let Err(close_error) = vfs.close(output_handle) {
                    final_error.record_cleanup(close_error);
                }
                if let Err(cleanup_error) = remove_file_ignoring_missing(vfs, destination) {
                    final_error.record_cleanup(cleanup_error);
                }
                return Err(final_error);
            }
        };
        let sync_output = vfs.sync_file(output_handle);
        let write_marker = if sync_output.is_ok() {
            vfs.write_all(marker_handle, NATIVE_RRD_MARKER_CONTENT)
        } else {
            Ok(())
        };
        let flush_marker = if sync_output.is_ok() && write_marker.is_ok() {
            vfs.flush(marker_handle)
        } else {
            Ok(())
        };
        let sync_marker = if sync_output.is_ok() && write_marker.is_ok() && flush_marker.is_ok() {
            vfs.sync_file(marker_handle)
        } else {
            Ok(())
        };
        let parent_sync = if sync_output.is_ok()
            && write_marker.is_ok()
            && flush_marker.is_ok()
            && sync_marker.is_ok()
        {
            vfs.sync_dir(&parent)
        } else {
            Ok(())
        };
        let close_marker = vfs.close(marker_handle).err();
        let close_output = vfs.close(output_handle).err();
        let failure = if let Err(error) = sync_output {
            Some(FinalizationError::storage(
                FinalizationStage::SyncArtifact,
                error,
            ))
        } else if let Err(error) = write_marker {
            Some(FinalizationError::storage(
                FinalizationStage::WriteMarker,
                error,
            ))
        } else if let Err(error) = flush_marker {
            Some(FinalizationError::storage(
                FinalizationStage::FlushMarker,
                error,
            ))
        } else if let Err(error) = sync_marker {
            Some(FinalizationError::storage(
                FinalizationStage::SyncMarker,
                error,
            ))
        } else if let Err(error) = parent_sync {
            Some(FinalizationError::storage(
                FinalizationStage::SyncDirectory,
                error,
            ))
        } else {
            None
        };
        if let Some(mut error) = failure {
            error = error
                .with_destination(destination)
                .with_marker(&marker)
                .with_recovery(&recovery);
            if let Some(cleanup_error) = close_marker {
                error.record_cleanup(cleanup_error);
            }
            if let Some(cleanup_error) = close_output {
                error.record_cleanup(cleanup_error);
            }
            return Err(error);
        }
        if let Some(error) = close_marker {
            return Err(
                FinalizationError::storage(FinalizationStage::CloseArtifact, error)
                    .with_destination(destination)
                    .with_marker(&marker)
                    .with_recovery(&recovery),
            );
        }
        if let Some(error) = close_output {
            return Err(
                FinalizationError::storage(FinalizationStage::CloseArtifact, error)
                    .with_destination(destination)
                    .with_marker(&marker)
                    .with_recovery(&recovery),
            );
        }
        Ok(Self {
            destination: destination.clone(),
            marker,
            recovery,
            state: RrdReservationState::Reserved,
        })
    }

    pub const fn state(&self) -> RrdReservationState {
        self.state
    }

    pub fn destination(&self) -> &VfsPath {
        &self.destination
    }

    pub fn marker(&self) -> &VfsPath {
        &self.marker
    }

    pub fn recovery(&self) -> &VfsPath {
        &self.recovery
    }

    pub fn commit(
        &mut self,
        vfs: &mut Vfs,
        finish_and_validate: impl FnOnce(&mut Vfs) -> Result<(), FinalizationError>,
    ) -> Result<(), FinalizationError> {
        match self.state {
            RrdReservationState::Committed => return Ok(()),
            RrdReservationState::Reserved | RrdReservationState::RecoveryRetained { .. } => {}
        }
        let destination = self.destination.clone();
        let marker = self.marker.clone();
        let recovery = self.recovery.clone();
        let parent = parent_directory(&marker);
        let mut recovery_owned = false;
        let result = (|| -> Result<(), FinalizationError> {
            finish_and_validate(vfs)?;
            let handle = vfs
                .open_append_file(&destination, AppendOpen::Existing)
                .map_err(|error| {
                    FinalizationError::storage(FinalizationStage::SyncArtifact, error)
                        .with_destination(&destination)
                        .with_marker(&marker)
                        .with_recovery(&recovery)
                })?;
            let sync_result = vfs.sync_file(handle);
            let close_error = vfs.close(handle).err();
            if let Err(error) = sync_result {
                let mut final_error =
                    FinalizationError::storage(FinalizationStage::SyncArtifact, error)
                        .with_destination(&destination)
                        .with_marker(&marker)
                        .with_recovery(&recovery);
                if let Some(close_error) = close_error {
                    final_error.record_cleanup(close_error);
                }
                return Err(final_error);
            }
            if let Some(error) = close_error {
                return Err(
                    FinalizationError::storage(FinalizationStage::CloseArtifact, error)
                        .with_destination(&destination)
                        .with_marker(&marker)
                        .with_recovery(&recovery),
                );
            }
            match vfs.hard_link(&marker, &recovery) {
                Ok(()) => recovery_owned = true,
                Err(StorageError::AlreadyExists { .. }) => {
                    match vfs.same_file(&marker, &recovery) {
                        Ok(true) => recovery_owned = true,
                        Ok(false) => {
                            return Err(FinalizationError::failure(
                                FinalizationStage::CommitMarker,
                                FinalizationErrorKind::RecoveryCollision,
                            )
                            .with_destination(&destination)
                            .with_marker(&marker)
                            .with_recovery(&recovery));
                        }
                        Err(error) => {
                            return Err(FinalizationError::storage(
                                FinalizationStage::CommitMarker,
                                error,
                            )
                            .with_destination(&destination)
                            .with_marker(&marker)
                            .with_recovery(&recovery));
                        }
                    }
                }
                Err(error) => {
                    return Err(
                        FinalizationError::storage(FinalizationStage::CommitMarker, error)
                            .with_destination(&destination)
                            .with_marker(&marker)
                            .with_recovery(&recovery),
                    );
                }
            }
            vfs.sync_dir(&parent).map_err(|error| {
                FinalizationError::storage(FinalizationStage::SyncDirectory, error)
                    .with_destination(&destination)
                    .with_marker(&marker)
                    .with_recovery(&recovery)
            })?;
            vfs.remove_file(&marker).map_err(|error| {
                FinalizationError::storage(FinalizationStage::RemoveMarker, error)
                    .with_destination(&destination)
                    .with_marker(&marker)
                    .with_recovery(&recovery)
            })?;
            vfs.sync_dir(&parent).map_err(|error| {
                FinalizationError::storage(FinalizationStage::SyncMarkerRemoval, error)
                    .with_destination(&destination)
                    .with_marker(&marker)
                    .with_recovery(&recovery)
            })?;
            vfs.remove_file(&recovery).map_err(|error| {
                FinalizationError::storage(FinalizationStage::RemoveRecovery, error)
                    .with_destination(&destination)
                    .with_marker(&marker)
                    .with_recovery(&recovery)
            })?;
            vfs.sync_dir(&parent).map_err(|error| {
                FinalizationError::storage(FinalizationStage::SyncDirectory, error)
                    .with_destination(&destination)
                    .with_marker(&marker)
                    .with_recovery(&recovery)
            })?;
            Ok(())
        })();
        if let Err(mut error) = result {
            error = error
                .with_destination(&destination)
                .with_marker(&marker)
                .with_recovery(&recovery);
            let retained_marker = if recovery_owned {
                error.recovery_retained = true;
                if !path_exists(vfs, &marker) {
                    match vfs.hard_link(&recovery, &marker) {
                        Ok(()) => {
                            error.marker_restored = true;
                            if let Err(sync_error) = vfs.sync_dir(&parent) {
                                error.record_cleanup(sync_error);
                            }
                        }
                        Err(StorageError::AlreadyExists { .. }) => {}
                        Err(restore_error) => error.record_cleanup(restore_error),
                    }
                }
                self.state = RrdReservationState::RecoveryRetained {
                    marker_present: path_exists(vfs, &marker),
                };
                recovery.clone()
            } else {
                marker.clone()
            };
            let notice = format!("{RRD_FINALIZATION_FAILURE_PREFIX}{error}\n");
            if let Err(persist_error) =
                append_failure_notice(vfs, &retained_marker, notice.as_bytes())
            {
                error.record_persist(persist_error);
            }
            return Err(error);
        }
        self.state = RrdReservationState::Committed;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StagedRrdState {
    Staged { marker_owned: bool },
    Linked { bytes: u64, marker_owned: bool },
    Committed { bytes: u64 },
    Released,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedRrdPublication {
    destination: VfsPath,
    staging_directory: VfsPath,
    staged_path: VfsPath,
    marker: VfsPath,
    recovery: VfsPath,
    limit_bytes: u64,
    state: StagedRrdState,
}

impl StagedRrdPublication {
    pub fn create(
        vfs: &mut Vfs,
        destination: &VfsPath,
        staging_directory: &VfsPath,
        limit_bytes: u64,
    ) -> Result<Self, FinalizationError> {
        if destination.is_root() || staging_directory.is_root() || staging_directory == destination
        {
            return Err(FinalizationError::failure(
                FinalizationStage::ReserveDestination,
                FinalizationErrorKind::PreconditionFailed,
            )
            .with_destination(destination));
        }
        let destination_parent = parent_directory(destination);
        let staging_parent = parent_directory(staging_directory);
        if destination_parent != staging_parent {
            return Err(FinalizationError::failure(
                FinalizationStage::ReserveDestination,
                FinalizationErrorKind::PreconditionFailed,
            )
            .with_destination(destination));
        }
        match vfs.symlink_metadata(destination) {
            Ok(_) => {
                return Err(FinalizationError::failure(
                    FinalizationStage::InspectDestination,
                    FinalizationErrorKind::DestinationExists,
                )
                .with_destination(destination));
            }
            Err(error) if is_not_found(&error) => {}
            Err(error) => {
                return Err(FinalizationError::storage(
                    FinalizationStage::InspectDestination,
                    error,
                )
                .with_destination(destination));
            }
        }
        let staged_path = staging_directory
            .join(STAGED_RRD_OUTPUT_NAME)
            .map_err(|reason| {
                FinalizationError::storage(
                    FinalizationStage::ReserveDestination,
                    StorageError::InvalidPath {
                        path: format!("{}/{}", staging_directory.as_str(), STAGED_RRD_OUTPUT_NAME),
                        reason,
                    },
                )
                .with_destination(destination)
            })?;
        let recovery = staging_directory
            .join(STAGED_RRD_RECOVERY_NAME)
            .map_err(|reason| {
                FinalizationError::storage(
                    FinalizationStage::ReserveDestination,
                    StorageError::InvalidPath {
                        path: format!(
                            "{}/{}",
                            staging_directory.as_str(),
                            STAGED_RRD_RECOVERY_NAME
                        ),
                        reason,
                    },
                )
                .with_destination(destination)
            })?;
        let marker = rrd_marker_path(destination)?;
        vfs.create_dir(staging_directory).map_err(|error| {
            FinalizationError::storage(FinalizationStage::ReserveDestination, error)
                .with_destination(destination)
                .with_marker(&marker)
                .with_recovery(&recovery)
        })?;
        Ok(Self {
            destination: destination.clone(),
            staging_directory: staging_directory.clone(),
            staged_path,
            marker,
            recovery,
            limit_bytes,
            state: StagedRrdState::Staged {
                marker_owned: false,
            },
        })
    }

    pub const fn state(&self) -> StagedRrdState {
        self.state
    }

    pub fn destination(&self) -> &VfsPath {
        &self.destination
    }

    pub fn staging_directory(&self) -> &VfsPath {
        &self.staging_directory
    }

    pub fn staged_path(&self) -> &VfsPath {
        &self.staged_path
    }

    pub fn marker(&self) -> &VfsPath {
        &self.marker
    }

    pub fn recovery(&self) -> &VfsPath {
        &self.recovery
    }

    fn check_budget(&self, vfs: &Vfs) -> Result<u64, FinalizationError> {
        let metadata = vfs.symlink_metadata(&self.staged_path).map_err(|error| {
            FinalizationError::storage(FinalizationStage::ValidatePublication, error)
                .with_destination(&self.destination)
                .with_marker(&self.marker)
                .with_recovery(&self.recovery)
                .with_retained(&self.staged_path)
        })?;
        if metadata.kind != super::vfs::NodeKind::File {
            return Err(FinalizationError::storage(
                FinalizationStage::ValidatePublication,
                StorageError::NotRegularFile {
                    operation: VfsOperation::Inspect,
                    path: self.staged_path.clone(),
                },
            )
            .with_destination(&self.destination)
            .with_retained(&self.staged_path));
        }
        if metadata.size_bytes > self.limit_bytes {
            return Err(FinalizationError::failure(
                FinalizationStage::CheckBudget,
                FinalizationErrorKind::BudgetExceeded {
                    limit_bytes: self.limit_bytes,
                    bytes: metadata.size_bytes,
                },
            )
            .with_destination(&self.destination)
            .with_retained(&self.staged_path));
        }
        Ok(metadata.size_bytes)
    }

    fn require_owned_marker(&self, vfs: &Vfs) -> Result<(), FinalizationError> {
        match vfs.same_file(&self.recovery, &self.marker) {
            Ok(true) => Ok(()),
            Ok(false) => Err(FinalizationError::failure(
                FinalizationStage::CommitMarker,
                FinalizationErrorKind::MarkerReplaced,
            )
            .with_destination(&self.destination)
            .with_marker(&self.marker)
            .with_recovery(&self.recovery)),
            Err(error) => Err(
                FinalizationError::storage(FinalizationStage::CommitMarker, error)
                    .with_destination(&self.destination)
                    .with_marker(&self.marker)
                    .with_recovery(&self.recovery),
            ),
        }
    }

    fn require_owned_publication(
        &self,
        vfs: &Vfs,
        recorded_bytes: u64,
    ) -> Result<(), FinalizationError> {
        match vfs.same_file(&self.staged_path, &self.destination) {
            Ok(true) => {}
            Ok(false) => {
                return Err(FinalizationError::failure(
                    FinalizationStage::ValidatePublication,
                    FinalizationErrorKind::PublicationChanged,
                )
                .with_destination(&self.destination)
                .with_marker(&self.marker)
                .with_recovery(&self.recovery)
                .with_retained(&self.staged_path));
            }
            Err(error) => {
                return Err(FinalizationError::storage(
                    FinalizationStage::ValidatePublication,
                    error,
                )
                .with_destination(&self.destination)
                .with_marker(&self.marker)
                .with_recovery(&self.recovery)
                .with_retained(&self.staged_path));
            }
        }
        if self.check_budget(vfs)? != recorded_bytes {
            return Err(FinalizationError::failure(
                FinalizationStage::ValidatePublication,
                FinalizationErrorKind::PublicationChanged,
            )
            .with_destination(&self.destination)
            .with_marker(&self.marker)
            .with_recovery(&self.recovery)
            .with_retained(&self.staged_path));
        }
        Ok(())
    }

    fn prepare_marker(&mut self, vfs: &mut Vfs) -> Result<(), FinalizationError> {
        let recovery_content = format!(
            "Rerun publication is incomplete.\nDestination: {}\nRetained recording: {}\nDo not treat the destination as committed while this marker exists.\n",
            self.destination.as_str(),
            self.staged_path.as_str()
        );
        let handle = vfs
            .open_truncate_file(&self.recovery, TruncateOpen::CreateIfMissing)
            .map_err(|error| self.marker_error(FinalizationStage::CreateRecovery, error))?;
        let write_result = vfs.write_all(handle, recovery_content.as_bytes());
        let flush_result = vfs.flush(handle);
        let sync_result = vfs.sync_file(handle);
        let close_error = vfs.close(handle).err();
        let failure = if let Err(error) = write_result {
            Some(FinalizationError::storage(
                FinalizationStage::WriteRecovery,
                error,
            ))
        } else if let Err(error) = flush_result {
            Some(FinalizationError::storage(
                FinalizationStage::FlushRecovery,
                error,
            ))
        } else if let Err(error) = sync_result {
            Some(FinalizationError::storage(
                FinalizationStage::SyncRecovery,
                error,
            ))
        } else {
            None
        };
        if let Some(mut error) = failure {
            if let Some(close_error) = close_error {
                error.record_cleanup(close_error);
            }
            return Err(self.attach_marker_paths(error));
        }
        if let Some(close_error) = close_error {
            return Err(self.marker_error(FinalizationStage::CloseArtifact, close_error));
        }
        vfs.sync_dir(&self.staging_directory)
            .map_err(|error| self.marker_error(FinalizationStage::SyncRecovery, error))?;
        let marker_owned = match self.state {
            StagedRrdState::Staged { marker_owned }
            | StagedRrdState::Linked { marker_owned, .. } => marker_owned,
            StagedRrdState::Committed { .. } | StagedRrdState::Released => false,
        };
        if marker_owned {
            self.require_owned_marker(vfs)?;
        } else {
            vfs.hard_link(&self.recovery, &self.marker)
                .map_err(|error| self.marker_error(FinalizationStage::ReserveMarker, error))?;
            match &mut self.state {
                StagedRrdState::Staged { marker_owned } => *marker_owned = true,
                StagedRrdState::Linked { marker_owned, .. } => *marker_owned = true,
                StagedRrdState::Committed { .. } | StagedRrdState::Released => {}
            }
        }
        Ok(())
    }

    fn attach_marker_paths(&self, error: FinalizationError) -> FinalizationError {
        error
            .with_destination(&self.destination)
            .with_marker(&self.marker)
            .with_recovery(&self.recovery)
            .with_retained(&self.staged_path)
    }

    fn marker_error(&self, stage: FinalizationStage, source: StorageError) -> FinalizationError {
        self.attach_marker_paths(FinalizationError::storage(stage, source))
    }

    pub fn commit(&mut self, vfs: &mut Vfs) -> Result<u64, FinalizationError> {
        if let StagedRrdState::Committed { bytes } = self.state {
            self.require_owned_publication(vfs, bytes)?;
            return Ok(bytes);
        }
        if matches!(self.state, StagedRrdState::Released) {
            return Err(self.attach_marker_paths(FinalizationError::failure(
                FinalizationStage::CommitMarker,
                FinalizationErrorKind::InvalidState,
            )));
        }
        let parent = parent_directory(&self.destination);
        let result = (|| -> Result<u64, FinalizationError> {
            let bytes = self.check_budget(vfs)?;
            sync_existing_file(vfs, &self.staged_path, FinalizationStage::SyncArtifact)
                .map_err(|error| self.attach_marker_paths(error))?;
            self.prepare_marker(vfs)?;
            vfs.sync_dir(&parent)
                .map_err(|error| self.marker_error(FinalizationStage::SyncMarker, error))?;
            match self.state {
                StagedRrdState::Staged { marker_owned } => {
                    vfs.hard_link(&self.staged_path, &self.destination)
                        .map_err(|error| self.marker_error(FinalizationStage::Publish, error))?;
                    self.state = StagedRrdState::Linked {
                        bytes,
                        marker_owned,
                    };
                }
                StagedRrdState::Linked {
                    bytes: recorded_bytes,
                    ..
                } => {
                    self.require_owned_publication(vfs, recorded_bytes)?;
                }
                StagedRrdState::Committed { .. } | StagedRrdState::Released => {
                    return Err(self.attach_marker_paths(FinalizationError::failure(
                        FinalizationStage::CommitMarker,
                        FinalizationErrorKind::InvalidState,
                    )));
                }
            }
            vfs.sync_dir(&parent)
                .map_err(|error| self.marker_error(FinalizationStage::SyncDirectory, error))?;
            self.require_owned_marker(vfs)?;
            vfs.remove_file(&self.marker)
                .map_err(|error| self.marker_error(FinalizationStage::RemoveMarker, error))?;
            if let StagedRrdState::Linked {
                bytes: linked_bytes,
                ..
            } = self.state
            {
                self.state = StagedRrdState::Linked {
                    bytes: linked_bytes,
                    marker_owned: false,
                };
            }
            if let Err(sync_error) = vfs.sync_dir(&parent) {
                let restore = vfs.hard_link(&self.recovery, &self.marker);
                let restored = restore.is_ok();
                if let StagedRrdState::Linked {
                    bytes: linked_bytes,
                    ..
                } = self.state
                {
                    self.state = StagedRrdState::Linked {
                        bytes: linked_bytes,
                        marker_owned: restored,
                    };
                }
                let mut error = self.marker_error(FinalizationStage::SyncMarkerRemoval, sync_error);
                error.recovery_retained = true;
                error.marker_restored = restored;
                match restore {
                    Ok(()) => {
                        if let Err(restore_sync) = vfs.sync_dir(&parent) {
                            error.record_cleanup(restore_sync);
                        }
                    }
                    Err(restore_error) => error.record_cleanup(restore_error),
                }
                return Err(error);
            }
            self.state = StagedRrdState::Committed { bytes };
            Ok(bytes)
        })();
        match result {
            Ok(bytes) => Ok(bytes),
            Err(mut error) => {
                if matches!(self.state, StagedRrdState::Linked { .. }) {
                    error.publication_incomplete = true;
                }
                error = self.attach_marker_paths(error);
                Err(error)
            }
        }
    }

    pub fn release(mut self, vfs: &mut Vfs) -> Result<(), FinalizationError> {
        let parent = parent_directory(&self.staging_directory);
        let result = (|| -> Result<(), FinalizationError> {
            match self.state {
                StagedRrdState::Staged { marker_owned } => {
                    let mut first_error = None;
                    if marker_owned {
                        match vfs.same_file(&self.recovery, &self.marker) {
                            Ok(true) => {
                                if let Err(error) = remove_file_ignoring_missing(vfs, &self.marker)
                                {
                                    first_error = Some(error);
                                }
                            }
                            Ok(false) => {}
                            Err(StorageError::NotFound { .. }) => {}
                            Err(error) => first_error = Some(error),
                        }
                    }
                    if let Err(error) = remove_file_ignoring_missing(vfs, &self.recovery)
                        && first_error.is_none()
                    {
                        first_error = Some(error);
                    }
                    if let Err(error) = remove_file_ignoring_missing(vfs, &self.staged_path)
                        && first_error.is_none()
                    {
                        first_error = Some(error);
                    }
                    if let Err(error) = remove_dir_ignoring_missing(vfs, &self.staging_directory)
                        && first_error.is_none()
                    {
                        first_error = Some(error);
                    }
                    if let Err(error) = vfs.sync_dir(&parent)
                        && first_error.is_none()
                    {
                        first_error = Some(error);
                    }
                    if let Some(error) = first_error {
                        return Err(self.marker_error(FinalizationStage::Release, error));
                    }
                }
                StagedRrdState::Linked { .. } => {}
                StagedRrdState::Committed { .. } => {
                    let mut first_error = None;
                    if let Err(error) = remove_file_ignoring_missing(vfs, &self.recovery) {
                        first_error = Some(error);
                    }
                    if let Err(error) = remove_file_ignoring_missing(vfs, &self.staged_path)
                        && first_error.is_none()
                    {
                        first_error = Some(error);
                    }
                    if let Err(error) = remove_dir_ignoring_missing(vfs, &self.staging_directory)
                        && first_error.is_none()
                    {
                        first_error = Some(error);
                    }
                    if let Err(error) = vfs.sync_dir(&parent)
                        && first_error.is_none()
                    {
                        first_error = Some(error);
                    }
                    if let Some(error) = first_error {
                        return Err(self.marker_error(FinalizationStage::Release, error));
                    }
                }
                StagedRrdState::Released => {}
            }
            Ok(())
        })();
        let publication_incomplete = matches!(self.state, StagedRrdState::Linked { .. });
        self.state = StagedRrdState::Released;
        match result {
            Ok(()) => Ok(()),
            Err(mut error) => {
                error.publication_incomplete = publication_incomplete;
                Err(error)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportDirectoryState {
    Incomplete,
    MarkerRemoved,
    Committed,
    Released,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportDirectory {
    directory: VfsPath,
    marker: VfsPath,
    state: ExportDirectoryState,
}

impl ExportDirectory {
    pub fn reserve(vfs: &mut Vfs, directory: &VfsPath) -> Result<Self, FinalizationError> {
        if directory.is_root() {
            return Err(FinalizationError::failure(
                FinalizationStage::ReserveDestination,
                FinalizationErrorKind::PreconditionFailed,
            )
            .with_destination(directory));
        }
        let marker = export_marker_path(directory)?;
        match vfs.create_dir(directory) {
            Ok(()) => {}
            Err(StorageError::AlreadyExists { .. }) => {
                return Err(FinalizationError::failure(
                    FinalizationStage::ReserveDestination,
                    FinalizationErrorKind::DestinationExists,
                )
                .with_destination(directory)
                .with_marker(&marker));
            }
            Err(error) => {
                return Err(FinalizationError::storage(
                    FinalizationStage::ReserveDestination,
                    error,
                )
                .with_destination(directory)
                .with_marker(&marker));
            }
        }
        let marker_handle = match vfs.create_new_file(&marker) {
            Ok(handle) => handle,
            Err(error) => {
                let mut final_error =
                    FinalizationError::storage(FinalizationStage::ReserveMarker, error)
                        .with_destination(directory)
                        .with_marker(&marker);
                if let Err(cleanup_error) = remove_dir_all_ignoring_missing(vfs, directory) {
                    final_error.record_cleanup(cleanup_error);
                }
                return Err(final_error);
            }
        };
        let write_result = vfs.write_all(marker_handle, EXPORT_INCOMPLETE_MARKER_CONTENT);
        let flush_result = vfs.flush(marker_handle);
        let sync_result = vfs.sync_file(marker_handle);
        let close_error = vfs.close(marker_handle).err();
        let marker_result = if let Err(error) = write_result {
            Err(FinalizationError::storage(
                FinalizationStage::WriteMarker,
                error,
            ))
        } else if let Err(error) = flush_result {
            Err(FinalizationError::storage(
                FinalizationStage::FlushMarker,
                error,
            ))
        } else if let Err(error) = sync_result {
            Err(FinalizationError::storage(
                FinalizationStage::SyncMarker,
                error,
            ))
        } else if let Some(error) = close_error.clone() {
            Err(FinalizationError::storage(
                FinalizationStage::CloseArtifact,
                error,
            ))
        } else {
            vfs.sync_dir(directory)
                .map_err(|error| {
                    FinalizationError::storage(FinalizationStage::SyncDirectory, error)
                })
                .and_then(|()| {
                    let parent = parent_directory(directory);
                    vfs.sync_dir(&parent).map_err(|error| {
                        FinalizationError::storage(FinalizationStage::SyncDirectory, error)
                    })
                })
        };
        if let Err(mut error) = marker_result {
            error = error.with_destination(directory).with_marker(&marker);
            if let Some(close_error) = close_error {
                error.record_cleanup(close_error);
            }
            if let Err(cleanup_error) = remove_dir_all_ignoring_missing(vfs, directory) {
                error.record_cleanup(cleanup_error);
            }
            return Err(error);
        }
        Ok(Self {
            directory: directory.clone(),
            marker,
            state: ExportDirectoryState::Incomplete,
        })
    }

    pub const fn state(&self) -> ExportDirectoryState {
        self.state
    }

    pub fn directory(&self) -> &VfsPath {
        &self.directory
    }

    pub fn marker(&self) -> &VfsPath {
        &self.marker
    }

    pub fn commit(&mut self, vfs: &mut Vfs) -> Result<(), FinalizationError> {
        match self.state {
            ExportDirectoryState::Committed => return Ok(()),
            ExportDirectoryState::Released => {
                return Err(FinalizationError::failure(
                    FinalizationStage::CommitMarker,
                    FinalizationErrorKind::InvalidState,
                )
                .with_destination(&self.directory)
                .with_marker(&self.marker));
            }
            ExportDirectoryState::Incomplete | ExportDirectoryState::MarkerRemoved => {}
        }
        if matches!(self.state, ExportDirectoryState::Incomplete) {
            vfs.sync_dir(&self.directory).map_err(|error| {
                FinalizationError::storage(FinalizationStage::SyncDirectory, error)
                    .with_destination(&self.directory)
                    .with_marker(&self.marker)
            })?;
            vfs.remove_file(&self.marker).map_err(|error| {
                FinalizationError::storage(FinalizationStage::RemoveMarker, error)
                    .with_destination(&self.directory)
                    .with_marker(&self.marker)
            })?;
            self.state = ExportDirectoryState::MarkerRemoved;
        }
        vfs.sync_dir(&self.directory).map_err(|error| {
            FinalizationError::storage(FinalizationStage::SyncMarkerRemoval, error)
                .with_destination(&self.directory)
                .with_marker(&self.marker)
        })?;
        self.state = ExportDirectoryState::Committed;
        Ok(())
    }

    pub fn release(mut self, vfs: &mut Vfs) -> Result<(), FinalizationError> {
        let result = if matches!(
            self.state,
            ExportDirectoryState::Committed | ExportDirectoryState::Released
        ) {
            Ok(())
        } else {
            remove_dir_all_ignoring_missing(vfs, &self.directory)
                .and_then(|()| {
                    let parent = parent_directory(&self.directory);
                    vfs.sync_dir(&parent)
                })
                .map_err(|error| {
                    FinalizationError::storage(FinalizationStage::Release, error)
                        .with_destination(&self.directory)
                        .with_marker(&self.marker)
                })
        };
        self.state = ExportDirectoryState::Released;
        result
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FinalizationProtocol {
    RawEvt3Evidence,
    NativeRecordingMcap,
    DerivedMcap,
    NativeRrd,
    StagedRrd,
    ExportDirectory,
    PiezoSpool,
    Settings,
    ReplayIndex,
    ClipExport,
}

impl FinalizationProtocol {
    pub const fn name(self) -> &'static str {
        match self {
            Self::RawEvt3Evidence => "raw_evt3_evidence",
            Self::NativeRecordingMcap => "native_recording_mcap",
            Self::DerivedMcap => "derived_mcap",
            Self::NativeRrd => "native_rrd",
            Self::StagedRrd => "staged_rrd",
            Self::ExportDirectory => "export_directory",
            Self::PiezoSpool => "piezo_spool",
            Self::Settings => "settings",
            Self::ReplayIndex => "replay_index",
            Self::ClipExport => "clip_export",
        }
    }

    pub const fn requires_flush(self) -> bool {
        !matches!(self, Self::RawEvt3Evidence | Self::ExportDirectory)
    }

    const fn has_recovery_link(self) -> bool {
        matches!(self, Self::NativeRecordingMcap | Self::NativeRrd)
    }

    const fn has_marker_remove(self) -> bool {
        matches!(
            self,
            Self::NativeRecordingMcap
                | Self::DerivedMcap
                | Self::NativeRrd
                | Self::StagedRrd
                | Self::ExportDirectory
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FinalizationExpectation {
    pub protocol: FinalizationProtocol,
    pub artifact: VfsPath,
    pub staging: Option<VfsPath>,
    pub marker: Option<VfsPath>,
    pub recovery: Option<VfsPath>,
}

impl FinalizationExpectation {
    pub fn new(protocol: FinalizationProtocol, artifact: &VfsPath) -> Self {
        Self {
            protocol,
            artifact: artifact.clone(),
            staging: None,
            marker: None,
            recovery: None,
        }
    }

    pub fn with_staging(mut self, staging: &VfsPath) -> Self {
        self.staging = Some(staging.clone());
        self
    }

    pub fn with_marker(mut self, marker: &VfsPath) -> Self {
        self.marker = Some(marker.clone());
        self
    }

    pub fn with_recovery(mut self, recovery: &VfsPath) -> Self {
        self.recovery = Some(recovery.clone());
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FinalizationOrderingStep {
    ContentWrite,
    Flush,
    SyncFile,
    CloseFile,
    MarkerWrite,
    MarkerSync,
    MarkerRemoval,
    MarkerRemovalSync,
    RecoveryLink,
    PublishHardLink,
    PublishRename,
    PublishDirectorySync,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FinalizationViolation {
    StorageInvariant(StorageInvariantViolation),
    Storage(StorageError),
    CommittedArtifactMissing {
        path: VfsPath,
    },
    CommittedArtifactNotRegular {
        path: VfsPath,
    },
    CommittedArtifactNotDurable {
        path: VfsPath,
        size_bytes: u64,
        durable_bytes: u64,
    },
    CommittedArtifactNotDurablyReachable {
        path: VfsPath,
    },
    MarkerStillPresent {
        path: VfsPath,
    },
    RecoveryStillPresent {
        path: VfsPath,
    },
    StagingStillPresent {
        path: VfsPath,
    },
    DanglingSymlink {
        path: VfsPath,
    },
    OpenHandleOnArtifact {
        path: VfsPath,
    },
    OperationHistoryTruncated {
        dropped: u64,
    },
    MissingOrderingStep {
        artifact: VfsPath,
        step: FinalizationOrderingStep,
    },
    OutOfOrderStep {
        artifact: VfsPath,
        step: FinalizationOrderingStep,
    },
    MissingMarkerOwnership {
        marker: VfsPath,
        recovery: VfsPath,
    },
}

impl fmt::Display for FinalizationViolation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StorageInvariant(violation) => {
                write!(formatter, "storage invariant: {violation}")
            }
            Self::Storage(error) => write!(formatter, "storage error: {error}"),
            Self::CommittedArtifactMissing { path } => {
                write!(
                    formatter,
                    "committed artifact '{}' is missing",
                    path.as_str()
                )
            }
            Self::CommittedArtifactNotRegular { path } => {
                write!(
                    formatter,
                    "committed artifact '{}' is not a regular file",
                    path.as_str()
                )
            }
            Self::CommittedArtifactNotDurable {
                path,
                size_bytes,
                durable_bytes,
            } => write!(
                formatter,
                "artifact '{}' has {size_bytes} bytes but {durable_bytes} durable bytes",
                path.as_str()
            ),
            Self::CommittedArtifactNotDurablyReachable { path } => write!(
                formatter,
                "committed artifact '{}' is not durably reachable from the root directory",
                path.as_str()
            ),
            Self::MarkerStillPresent { path } => {
                write!(
                    formatter,
                    "incomplete marker '{}' is still present",
                    path.as_str()
                )
            }
            Self::RecoveryStillPresent { path } => {
                write!(
                    formatter,
                    "recovery marker '{}' is still present",
                    path.as_str()
                )
            }
            Self::StagingStillPresent { path } => {
                write!(
                    formatter,
                    "staging path '{}' is still present",
                    path.as_str()
                )
            }
            Self::DanglingSymlink { path } => {
                write!(formatter, "dangling symlink at '{}'", path.as_str())
            }
            Self::OpenHandleOnArtifact { path } => {
                write!(
                    formatter,
                    "artifact '{}' still has an open handle",
                    path.as_str()
                )
            }
            Self::OperationHistoryTruncated { dropped } => {
                write!(formatter, "operation history dropped {dropped} records")
            }
            Self::MissingOrderingStep { artifact, step } => write!(
                formatter,
                "artifact '{}' is missing ordering step {step:?}",
                artifact.as_str()
            ),
            Self::OutOfOrderStep { artifact, step } => write!(
                formatter,
                "artifact '{}' has ordering step {step:?} before its prerequisite",
                artifact.as_str()
            ),
            Self::MissingMarkerOwnership { marker, recovery } => write!(
                formatter,
                "marker '{}' is not a hard link of '{}'",
                marker.as_str(),
                recovery.as_str()
            ),
        }
    }
}

impl std::error::Error for FinalizationViolation {}

pub struct FinalizationOracle;

impl FinalizationOracle {
    pub fn verify(
        vfs: &Vfs,
        expectation: &FinalizationExpectation,
    ) -> Result<StorageAccounting, FinalizationViolation> {
        let accounting = vfs
            .verify_invariants()
            .map_err(FinalizationViolation::StorageInvariant)?;
        if vfs.history_dropped() > 0 {
            return Err(FinalizationViolation::OperationHistoryTruncated {
                dropped: vfs.history_dropped(),
            });
        }
        let artifact = &expectation.artifact;
        if matches!(expectation.protocol, FinalizationProtocol::ExportDirectory) {
            let metadata = vfs
                .symlink_metadata(artifact)
                .map_err(map_storage_violation)?;
            if metadata.kind == super::vfs::NodeKind::Symlink {
                return Err(FinalizationViolation::DanglingSymlink {
                    path: artifact.clone(),
                });
            }
            if metadata.kind != super::vfs::NodeKind::Directory {
                return Err(FinalizationViolation::CommittedArtifactNotRegular {
                    path: artifact.clone(),
                });
            }
            if !vfs.durable_path_reachable(artifact) {
                return Err(
                    FinalizationViolation::CommittedArtifactNotDurablyReachable {
                        path: artifact.clone(),
                    },
                );
            }
        } else {
            let metadata = match vfs.symlink_metadata(artifact) {
                Ok(metadata) => metadata,
                Err(error) if is_not_found(&error) => {
                    return Err(FinalizationViolation::CommittedArtifactMissing {
                        path: artifact.clone(),
                    });
                }
                Err(error) => return Err(map_storage_violation(error)),
            };
            if metadata.kind == super::vfs::NodeKind::Symlink {
                return match vfs.metadata(artifact) {
                    Ok(_) => Err(FinalizationViolation::CommittedArtifactNotRegular {
                        path: artifact.clone(),
                    }),
                    Err(_) => Err(FinalizationViolation::DanglingSymlink {
                        path: artifact.clone(),
                    }),
                };
            }
            if metadata.kind != super::vfs::NodeKind::File {
                return Err(FinalizationViolation::CommittedArtifactNotRegular {
                    path: artifact.clone(),
                });
            }
            let followed = vfs.metadata(artifact).map_err(map_storage_violation)?;
            if followed.durable_bytes != followed.size_bytes {
                return Err(FinalizationViolation::CommittedArtifactNotDurable {
                    path: artifact.clone(),
                    size_bytes: followed.size_bytes,
                    durable_bytes: followed.durable_bytes,
                });
            }
            if !vfs.durable_path_reachable(artifact) {
                return Err(
                    FinalizationViolation::CommittedArtifactNotDurablyReachable {
                        path: artifact.clone(),
                    },
                );
            }
            if vfs.path_has_open_handle(artifact) {
                return Err(FinalizationViolation::OpenHandleOnArtifact {
                    path: artifact.clone(),
                });
            }
        }
        if let Some(marker) = &expectation.marker {
            match vfs.symlink_metadata(marker) {
                Ok(metadata) if metadata.kind == super::vfs::NodeKind::Symlink => {
                    return Err(FinalizationViolation::DanglingSymlink {
                        path: marker.clone(),
                    });
                }
                Ok(_) => {
                    return Err(FinalizationViolation::MarkerStillPresent {
                        path: marker.clone(),
                    });
                }
                Err(error) if is_not_found(&error) => {}
                Err(error) => return Err(map_storage_violation(error)),
            }
        }
        if let Some(recovery) = &expectation.recovery {
            match vfs.symlink_metadata(recovery) {
                Ok(metadata) if metadata.kind == super::vfs::NodeKind::Symlink => {
                    return Err(FinalizationViolation::DanglingSymlink {
                        path: recovery.clone(),
                    });
                }
                Ok(_) => {
                    return Err(FinalizationViolation::RecoveryStillPresent {
                        path: recovery.clone(),
                    });
                }
                Err(error) if is_not_found(&error) => {}
                Err(error) => return Err(map_storage_violation(error)),
            }
        }
        if let Some(staging) = &expectation.staging {
            match vfs.symlink_metadata(staging) {
                Ok(metadata) if metadata.kind == super::vfs::NodeKind::Symlink => {
                    return Err(FinalizationViolation::DanglingSymlink {
                        path: staging.clone(),
                    });
                }
                Ok(_) => {
                    return Err(FinalizationViolation::StagingStillPresent {
                        path: staging.clone(),
                    });
                }
                Err(error) if is_not_found(&error) => {}
                Err(error) => return Err(map_storage_violation(error)),
            }
        }
        verify_crash_survival(vfs, expectation)?;
        verify_ordering(vfs, expectation)?;
        Ok(accounting)
    }
}

fn verify_crash_survival(
    vfs: &Vfs,
    expectation: &FinalizationExpectation,
) -> Result<(), FinalizationViolation> {
    let mut crashed = vfs.clone();
    crashed.crash();
    let artifact = &expectation.artifact;
    if matches!(expectation.protocol, FinalizationProtocol::ExportDirectory) {
        match crashed.symlink_metadata(artifact) {
            Ok(metadata) if metadata.kind == super::vfs::NodeKind::Directory => {}
            Ok(metadata) if metadata.kind == super::vfs::NodeKind::Symlink => {
                return Err(FinalizationViolation::DanglingSymlink {
                    path: artifact.clone(),
                });
            }
            Ok(_) => {
                return Err(FinalizationViolation::CommittedArtifactNotRegular {
                    path: artifact.clone(),
                });
            }
            Err(error) if is_not_found(&error) => {
                return Err(
                    FinalizationViolation::CommittedArtifactNotDurablyReachable {
                        path: artifact.clone(),
                    },
                );
            }
            Err(error) => return Err(map_storage_violation(error)),
        }
    } else {
        let metadata = match crashed.symlink_metadata(artifact) {
            Ok(metadata) => metadata,
            Err(error) if is_not_found(&error) => {
                return Err(
                    FinalizationViolation::CommittedArtifactNotDurablyReachable {
                        path: artifact.clone(),
                    },
                );
            }
            Err(error) => return Err(map_storage_violation(error)),
        };
        if metadata.kind == super::vfs::NodeKind::Symlink {
            return Err(FinalizationViolation::DanglingSymlink {
                path: artifact.clone(),
            });
        }
        if metadata.kind != super::vfs::NodeKind::File {
            return Err(FinalizationViolation::CommittedArtifactNotRegular {
                path: artifact.clone(),
            });
        }
        let followed = crashed.metadata(artifact).map_err(map_storage_violation)?;
        if followed.durable_bytes != followed.size_bytes {
            return Err(FinalizationViolation::CommittedArtifactNotDurable {
                path: artifact.clone(),
                size_bytes: followed.size_bytes,
                durable_bytes: followed.durable_bytes,
            });
        }
        let live_bytes = vfs.file_bytes(artifact).map_err(map_storage_violation)?;
        let crashed_bytes = crashed
            .file_bytes(artifact)
            .map_err(map_storage_violation)?;
        if live_bytes != crashed_bytes {
            return Err(
                FinalizationViolation::CommittedArtifactNotDurablyReachable {
                    path: artifact.clone(),
                },
            );
        }
    }
    if let Some(marker) = &expectation.marker {
        match crashed.symlink_metadata(marker) {
            Ok(metadata) if metadata.kind == super::vfs::NodeKind::Symlink => {
                return Err(FinalizationViolation::DanglingSymlink {
                    path: marker.clone(),
                });
            }
            Ok(_) => {
                return Err(FinalizationViolation::MarkerStillPresent {
                    path: marker.clone(),
                });
            }
            Err(error) if is_not_found(&error) => {}
            Err(error) => return Err(map_storage_violation(error)),
        }
    }
    if let Some(recovery) = &expectation.recovery {
        match crashed.symlink_metadata(recovery) {
            Ok(metadata) if metadata.kind == super::vfs::NodeKind::Symlink => {
                return Err(FinalizationViolation::DanglingSymlink {
                    path: recovery.clone(),
                });
            }
            Ok(_) => {
                return Err(FinalizationViolation::RecoveryStillPresent {
                    path: recovery.clone(),
                });
            }
            Err(error) if is_not_found(&error) => {}
            Err(error) => return Err(map_storage_violation(error)),
        }
    }
    if let Some(staging) = &expectation.staging {
        match crashed.symlink_metadata(staging) {
            Ok(metadata) if metadata.kind == super::vfs::NodeKind::Symlink => {
                return Err(FinalizationViolation::DanglingSymlink {
                    path: staging.clone(),
                });
            }
            Ok(_) => {
                return Err(FinalizationViolation::StagingStillPresent {
                    path: staging.clone(),
                });
            }
            Err(error) if is_not_found(&error) => {}
            Err(error) => return Err(map_storage_violation(error)),
        }
    }
    Ok(())
}

fn map_storage_violation(error: StorageError) -> FinalizationViolation {
    FinalizationViolation::Storage(error)
}

fn history_records(vfs: &Vfs) -> Vec<&super::vfs::StorageOperationRecord> {
    vfs.operation_history().iter().collect()
}

fn last_sequence(
    records: &[&super::vfs::StorageOperationRecord],
    operation: VfsOperation,
    path: &VfsPath,
    result: Option<StorageOperationResult>,
) -> Option<u64> {
    records
        .iter()
        .rev()
        .find(|record| {
            record.operation == operation
                && record.path == *path
                && result.is_none_or(|expected| record.result == expected)
        })
        .map(|record| record.sequence)
}

fn last_sequence_before(
    records: &[&super::vfs::StorageOperationRecord],
    operation: VfsOperation,
    path: &VfsPath,
    result: Option<StorageOperationResult>,
    before: u64,
) -> Option<u64> {
    records
        .iter()
        .rev()
        .find(|record| {
            record.operation == operation
                && record.path == *path
                && record.sequence < before
                && result.is_none_or(|expected| record.result == expected)
        })
        .map(|record| record.sequence)
}

fn last_content_write<'a>(
    records: &'a [&'a super::vfs::StorageOperationRecord],
    path: &VfsPath,
) -> Option<&'a super::vfs::StorageOperationRecord> {
    records
        .iter()
        .rev()
        .find(|record| record.operation == VfsOperation::Write && record.path == *path)
        .copied()
}

fn require_sequence(
    artifact: &VfsPath,
    sequence: Option<u64>,
    step: FinalizationOrderingStep,
) -> Result<u64, FinalizationViolation> {
    sequence.ok_or_else(|| FinalizationViolation::MissingOrderingStep {
        artifact: artifact.clone(),
        step,
    })
}

fn verify_ordering(
    vfs: &Vfs,
    expectation: &FinalizationExpectation,
) -> Result<(), FinalizationViolation> {
    let records = history_records(vfs);
    let artifact = &expectation.artifact;
    let content_path = expectation.staging.as_ref().unwrap_or(artifact);
    if expectation.protocol == FinalizationProtocol::ExportDirectory {
        let marker = expectation.marker.as_ref().ok_or_else(|| {
            FinalizationViolation::MissingOrderingStep {
                artifact: artifact.clone(),
                step: FinalizationOrderingStep::MarkerRemoval,
            }
        })?;
        let marker_removal = require_sequence(
            artifact,
            last_sequence(
                &records,
                VfsOperation::RemoveFile,
                marker,
                Some(StorageOperationResult::Succeeded),
            ),
            FinalizationOrderingStep::MarkerRemoval,
        )?;
        let directory_sync = require_sequence(
            artifact,
            records
                .iter()
                .rev()
                .find(|record| {
                    record.operation == VfsOperation::SyncDir
                        && record.path == *artifact
                        && record.result == StorageOperationResult::Succeeded
                })
                .map(|record| record.sequence),
            FinalizationOrderingStep::MarkerRemovalSync,
        )?;
        if directory_sync <= marker_removal {
            return Err(FinalizationViolation::OutOfOrderStep {
                artifact: artifact.clone(),
                step: FinalizationOrderingStep::MarkerRemovalSync,
            });
        }
        return Ok(());
    }
    let last_write = last_content_write(&records, content_path);
    let last_write_sequence = match last_write {
        Some(record) => {
            if record.result != StorageOperationResult::Succeeded {
                return Err(FinalizationViolation::OutOfOrderStep {
                    artifact: artifact.clone(),
                    step: FinalizationOrderingStep::ContentWrite,
                });
            }
            record.sequence
        }
        None => 0,
    };
    if expectation.protocol.requires_flush() {
        let flush = require_sequence(
            artifact,
            last_sequence(
                &records,
                VfsOperation::Flush,
                content_path,
                Some(StorageOperationResult::Succeeded),
            ),
            FinalizationOrderingStep::Flush,
        )?;
        if last_write_sequence != 0 && flush < last_write_sequence {
            return Err(FinalizationViolation::OutOfOrderStep {
                artifact: artifact.clone(),
                step: FinalizationOrderingStep::Flush,
            });
        }
    }
    let sync = require_sequence(
        artifact,
        last_sequence(
            &records,
            VfsOperation::SyncFile,
            content_path,
            Some(StorageOperationResult::Succeeded),
        ),
        FinalizationOrderingStep::SyncFile,
    )?;
    if last_write_sequence != 0 && sync < last_write_sequence {
        return Err(FinalizationViolation::OutOfOrderStep {
            artifact: artifact.clone(),
            step: FinalizationOrderingStep::SyncFile,
        });
    }
    let close = require_sequence(
        artifact,
        last_sequence(
            &records,
            VfsOperation::Close,
            content_path,
            Some(StorageOperationResult::Succeeded),
        ),
        FinalizationOrderingStep::CloseFile,
    )?;
    if close < sync {
        return Err(FinalizationViolation::OutOfOrderStep {
            artifact: artifact.clone(),
            step: FinalizationOrderingStep::CloseFile,
        });
    }
    if expectation.protocol.has_marker_remove() {
        let marker = expectation.marker.as_ref().ok_or_else(|| {
            FinalizationViolation::MissingOrderingStep {
                artifact: artifact.clone(),
                step: FinalizationOrderingStep::MarkerRemoval,
            }
        })?;
        let marker_removal = require_sequence(
            artifact,
            last_sequence(
                &records,
                VfsOperation::RemoveFile,
                marker,
                Some(StorageOperationResult::Succeeded),
            ),
            FinalizationOrderingStep::MarkerRemoval,
        )?;
        if last_write_sequence != 0 && marker_removal <= last_write_sequence {
            return Err(FinalizationViolation::OutOfOrderStep {
                artifact: artifact.clone(),
                step: FinalizationOrderingStep::MarkerRemoval,
            });
        }
        let marker_parent = parent_directory(marker);
        let removal_sync = require_sequence(
            artifact,
            records
                .iter()
                .rev()
                .find(|record| {
                    record.operation == VfsOperation::SyncDir
                        && record.path == marker_parent
                        && record.sequence > marker_removal
                        && record.result == StorageOperationResult::Succeeded
                })
                .map(|record| record.sequence),
            FinalizationOrderingStep::MarkerRemovalSync,
        )?;
        if removal_sync <= marker_removal {
            return Err(FinalizationViolation::OutOfOrderStep {
                artifact: artifact.clone(),
                step: FinalizationOrderingStep::MarkerRemovalSync,
            });
        }
        if matches!(
            expectation.protocol,
            FinalizationProtocol::NativeRecordingMcap
                | FinalizationProtocol::DerivedMcap
                | FinalizationProtocol::NativeRrd
        ) {
            let marker_write = require_sequence(
                artifact,
                last_sequence(
                    &records,
                    VfsOperation::SyncFile,
                    marker,
                    Some(StorageOperationResult::Succeeded),
                ),
                FinalizationOrderingStep::MarkerSync,
            )?;
            if marker_write >= marker_removal {
                return Err(FinalizationViolation::OutOfOrderStep {
                    artifact: artifact.clone(),
                    step: FinalizationOrderingStep::MarkerSync,
                });
            }
        }
        if expectation.protocol.has_recovery_link() {
            let recovery = expectation.recovery.as_ref().ok_or_else(|| {
                FinalizationViolation::MissingOrderingStep {
                    artifact: artifact.clone(),
                    step: FinalizationOrderingStep::RecoveryLink,
                }
            })?;
            let recovery_link = require_sequence(
                artifact,
                last_sequence(
                    &records,
                    VfsOperation::HardLink,
                    recovery,
                    Some(StorageOperationResult::Succeeded),
                ),
                FinalizationOrderingStep::RecoveryLink,
            )?;
            if recovery_link >= marker_removal {
                return Err(FinalizationViolation::OutOfOrderStep {
                    artifact: artifact.clone(),
                    step: FinalizationOrderingStep::RecoveryLink,
                });
            }
        }
        if matches!(expectation.protocol, FinalizationProtocol::StagedRrd) {
            let recovery_link = require_sequence(
                artifact,
                last_sequence(
                    &records,
                    VfsOperation::HardLink,
                    marker,
                    Some(StorageOperationResult::Succeeded),
                ),
                FinalizationOrderingStep::RecoveryLink,
            )?;
            if recovery_link >= marker_removal {
                return Err(FinalizationViolation::OutOfOrderStep {
                    artifact: artifact.clone(),
                    step: FinalizationOrderingStep::RecoveryLink,
                });
            }
        }
    }
    if expectation.staging.is_some() {
        let publish = match expectation.protocol {
            FinalizationProtocol::Settings => require_sequence(
                artifact,
                last_sequence(
                    &records,
                    VfsOperation::Rename,
                    artifact,
                    Some(StorageOperationResult::Succeeded),
                ),
                FinalizationOrderingStep::PublishRename,
            )?,
            FinalizationProtocol::StagedRrd | FinalizationProtocol::ClipExport => require_sequence(
                artifact,
                last_sequence(
                    &records,
                    VfsOperation::HardLink,
                    artifact,
                    Some(StorageOperationResult::Succeeded),
                ),
                FinalizationOrderingStep::PublishHardLink,
            )?,
            _ => {
                let close = last_sequence(
                    &records,
                    VfsOperation::Close,
                    content_path,
                    Some(StorageOperationResult::Succeeded),
                );
                if close.is_some_and(|close| close < sync) {
                    return Err(FinalizationViolation::OutOfOrderStep {
                        artifact: artifact.clone(),
                        step: FinalizationOrderingStep::CloseFile,
                    });
                }
                0
            }
        };
        if publish != 0 {
            let close_before = require_sequence(
                artifact,
                last_sequence_before(
                    &records,
                    VfsOperation::Close,
                    content_path,
                    Some(StorageOperationResult::Succeeded),
                    publish,
                ),
                FinalizationOrderingStep::CloseFile,
            )?;
            let sync_before = require_sequence(
                artifact,
                last_sequence_before(
                    &records,
                    VfsOperation::SyncFile,
                    content_path,
                    Some(StorageOperationResult::Succeeded),
                    close_before,
                ),
                FinalizationOrderingStep::SyncFile,
            )?;
            let flush_before = require_sequence(
                artifact,
                last_sequence_before(
                    &records,
                    VfsOperation::Flush,
                    content_path,
                    Some(StorageOperationResult::Succeeded),
                    sync_before,
                ),
                FinalizationOrderingStep::Flush,
            )?;
            if close_before <= last_write_sequence
                || sync_before <= last_write_sequence
                || flush_before <= last_write_sequence
                || flush_before >= sync_before
                || sync_before >= close_before
            {
                return Err(FinalizationViolation::OutOfOrderStep {
                    artifact: artifact.clone(),
                    step: match expectation.protocol {
                        FinalizationProtocol::Settings => FinalizationOrderingStep::PublishRename,
                        _ => FinalizationOrderingStep::PublishHardLink,
                    },
                });
            }
        }
    }
    if matches!(expectation.protocol, FinalizationProtocol::ClipExport) {
        let publish_sync = require_sequence(
            artifact,
            records
                .iter()
                .rev()
                .find(|record| {
                    record.operation == VfsOperation::SyncDir
                        && record.path == parent_directory(artifact)
                        && record.result == StorageOperationResult::Succeeded
                })
                .map(|record| record.sequence),
            FinalizationOrderingStep::PublishDirectorySync,
        )?;
        let publish = require_sequence(
            artifact,
            last_sequence(
                &records,
                VfsOperation::HardLink,
                artifact,
                Some(StorageOperationResult::Succeeded),
            ),
            FinalizationOrderingStep::PublishHardLink,
        )?;
        if publish_sync <= publish {
            return Err(FinalizationViolation::OutOfOrderStep {
                artifact: artifact.clone(),
                step: FinalizationOrderingStep::PublishDirectorySync,
            });
        }
    }
    Ok(())
}
