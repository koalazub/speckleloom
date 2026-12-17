mod format;
mod reader;
mod writer;

#[cfg(test)]
mod tests;

use std::{io, path::PathBuf};

pub use format::{
    AttachmentKind, CONTAINER_NAME, CONTAINER_NAME_LEGACY, CONTAINER_VERSION,
    CONTAINER_VERSION_LEGACY, CompletionMarker, ContainerHeader, ContainerVersion,
    EMPTY_MANIFEST_VALUE, EVT3_ENCODING, EvidenceManifest, Evt3Encoding, Evt3InitialState,
    Evt3TimestampStateError, FILE_MAGIC, MANIFEST_SENSOR_CLOCK_START, MAX_ATTACHMENT_BYTES,
    MAX_ATTACHMENTS, MAX_EVT3_SENSOR_TIME_US, ManifestEntry, RawEvt3Attachment, RawEvt3Spec,
    SensorClockStartMicros, SensorGeometry, SourceIdentity, SourceKind, SourceModel, WRITER_NAME,
    validate_evt3_timestamp_state,
};
pub use reader::{
    RawEvt3Stream, RawEvt3StreamItem, RawEvt3StreamSummary, RecoveredBlock, RecoveredRecording,
    RecoveryIssue, RecoveryOutcome,
};
pub use writer::{
    AdmissionError, EvidenceSink, HostReceipt, IncompleteReason, RawEvt3Outcome, RawEvt3PoolConfig,
    RawEvt3Receipt, RawEvt3Writer, RawEvt3WriterPhase, RawEvt3WriterStats,
    encode_evidence_block_record, encode_evidence_completion_record, encode_evidence_preamble,
};

#[derive(Debug, thiserror::Error)]
pub enum RawEvt3Error {
    #[error("raw EVT3 container I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("raw EVT3 container already exists and was not overwritten: {}", .0.display())]
    AlreadyExists(PathBuf),
    #[error("invalid raw EVT3 configuration: {0}")]
    InvalidConfiguration(String),
    #[error("invalid raw EVT3 container: {0}")]
    InvalidContainer(String),
    #[error("raw EVT3 container is incomplete: {0}")]
    Incomplete(#[source] RecoveryIssue),
    #[error("raw EVT3 container changed while it was being read")]
    ChangedDuringRead,
    #[error("raw EVT3 container cleanup failed: {source}; primary error: {primary}")]
    CleanupFailed {
        primary: Box<RawEvt3Error>,
        #[source]
        source: io::Error,
    },
}
