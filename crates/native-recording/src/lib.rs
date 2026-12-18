mod completion_marker;
mod configuration;
mod rates;

use configuration::{ValidatedRecordingConfiguration, configuration_retained_bytes};

use std::{
    borrow::Cow,
    collections::{BTreeMap, VecDeque},
    fs::{self, File, OpenOptions},
    io::{self, Write},
    mem::size_of,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc::SyncSender,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use flatbuffers::FlatBufferBuilder;
use mcap::records::{MessageHeader, Metadata};
use mcap::{Attachment, Compression, WriteOptions, Writer as McapWriter};
use native_stream_types::mcap_contract::{
    ChannelSpec, EVENT_CHANNEL, EVENT_HEADER_BYTES, EVENT_RECORD_BYTES, FRAME_CHANNEL,
    MESSAGE_ENCODING, PIEZO_CHANNEL, PIEZO_HEADER_BYTES, PIEZO_RECORD_BYTES, RATE_CHANNEL,
    RATE_RECORD_BYTES, TRIGGER_CHANNEL, TRIGGER_RECORD_BYTES,
};
use native_stream_types::recording_context::{
    CONTEXT_METADATA_NAME, ContextQuantity, ContextValue, RecordingContext, RecordingIntent,
};
use native_stream_types::recording_provenance::{
    BENCH_METADATA_NAME, RECORDING_CONFIGURATION_METADATA_NAME,
};
use native_stream_types::{
    MAX_NATIVE_BATCH_EVENTS, MAX_NATIVE_RECORDING_BYTES, NativeBatch, NativeEvent, NativeTrigger,
    PiezoBatch, SensorGeometry, encode_piezo_batch,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use capture_protocol_core::wire;

pub use completion_marker::{
    CompletionMarkerError, INCOMPLETE_MARKER_CONTENT, MarkerIoError,
    marker_path as recording_marker_path, recovery_marker_path,
};
pub use configuration::NativeRecordingConfigurationError;
pub use rates::RateError;
pub use native_stream_types::{
    NativeDeviceInfo, NativeRecordingConfiguration, NativeRecordingReceipt,
};

pub const NATIVE_WRITER_MEMORY_RESERVE_BYTES: usize = MAX_EVENT_PAYLOAD_BYTES
    + ZSTD_LEVEL_ONE_WORKSPACE_RESERVE_BYTES
    + ZSTD_OUTPUT_BUFFER_BYTES
    + MCAP_MESSAGE_INDEX_WORKSPACE_BYTES
    + rates::STATE_RESERVE_BYTES
    + 6 * MAX_METADATA_TOTAL_BYTES
    + MCAP_FIXED_BOOKKEEPING_RESERVE_BYTES;
pub const SOURCE_KIND_METADATA_KEY: &str = "source_kind";

const MAX_METADATA_FIELDS: usize = 32;
const MAX_METADATA_TEXT_BYTES: usize = 4096;
const MAX_METADATA_TOTAL_BYTES: usize = 256 * 1024;
const BUILTIN_METADATA_RESERVE_BYTES: usize = 4096;
const MAX_ATTACHMENT_COUNT: usize = 8;
const MAX_ATTACHMENT_BYTES: usize = 4 * 1024 * 1024;
const MAX_TOTAL_ATTACHMENT_BYTES: usize = 8 * 1024 * 1024;
const BUILTIN_ATTACHMENT_RESERVE_BYTES: usize = 16 * 1024;
const MAX_TEXT_BYTES: usize = 1024;
const MAX_EVENT_PAYLOAD_BYTES: usize =
    EVENT_HEADER_BYTES + MAX_NATIVE_BATCH_EVENTS * EVENT_RECORD_BYTES;
const CHUNK_SIZE_BYTES: u64 = 1024 * 1024;
const WRITER_STATUS_INTERVAL: Duration = Duration::from_millis(250);
const MCAP_MESSAGE_HEADER_BYTES: usize = 31;
const TRIGGER_HEADER_BYTES: usize = 8;
const RATE_HEADER_BYTES: usize = 8;
const MIN_SERIALIZED_MESSAGE_BYTES: usize =
    MCAP_MESSAGE_HEADER_BYTES + RATE_HEADER_BYTES + EVENT_RECORD_BYTES;
const ZSTD_LEVEL_ONE_WORKSPACE_RESERVE_BYTES: usize = 2 * 1024 * 1024;
const ZSTD_OUTPUT_BUFFER_BYTES: usize = 32 * 1024;
const MCAP_MESSAGE_INDEX_WORKSPACE_BYTES: usize = 9
    * size_of::<mcap::records::MessageIndexEntry>()
    * (CHUNK_SIZE_BYTES as usize / MIN_SERIALIZED_MESSAGE_BYTES + 1 + 8);
const MCAP_FIXED_BOOKKEEPING_RESERVE_BYTES: usize = 256 * 1024;
const MCAP_CHUNK_INDEX_RESERVE_BYTES: usize = 2048;
const MCAP_THREE_CHANNEL_MAP_NODE_RESERVE_BYTES: usize = 384;
const _: () = assert!(
    3 * size_of::<mcap::records::ChunkIndex>()
        + 2 * MCAP_THREE_CHANNEL_MAP_NODE_RESERVE_BYTES
        + 3 * 4
        <= MCAP_CHUNK_INDEX_RESERVE_BYTES
);
const MIN_ADMITTED_BATCH_BYTES: usize =
    size_of::<NativeBatch>() + 2 * size_of::<usize>() + size_of::<NativeEvent>();
const _: () = assert!(rates::MAX_PAYLOAD_BYTES <= MAX_EVENT_PAYLOAD_BYTES);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeRecordingPhase {
    Starting,
    Recording,
    Flushing,
    Completed,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeRecordingFailureKind {
    Admission,
    Configuration,
    DeviceGeometry,
    Marker,
    Io,
    State,
    Writer,
    Startup,
}

#[derive(Debug, thiserror::Error)]
pub enum IncompleteOutputCleanupError {
    #[error(transparent)]
    Marker(#[from] completion_marker::CompletionMarkerError),
    #[error("cannot remove {}: {source}", path.display())]
    RemoveOutput {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("cannot sync recording directory {}: {source}", parent.display())]
    SyncDirectory {
        parent: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("incomplete output cleanup failed: {first}")]
    Multiple {
        #[source]
        first: Box<IncompleteOutputCleanupError>,
        additional: Vec<IncompleteOutputCleanupError>,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum NativeRecordingError {
    #[error("{message}")]
    Admission { message: String },
    #[error("{message}")]
    State { message: String },
    #[error("{message}")]
    Writer { message: String },
    #[error("{message}")]
    Startup { message: String },
    #[error("native MCAP writer failed during startup: {ready_message}: {source}")]
    StartupWorker {
        ready_message: String,
        #[source]
        source: Box<NativeRecordingFinalizeError>,
    },
    #[error("native MCAP writer panicked during startup")]
    StartupPanicked,
    #[error(transparent)]
    Configuration(#[from] configuration::NativeRecordingConfigurationError),
    #[error("device name cannot be empty")]
    DeviceNameEmpty,
    #[error("device identity exceeds the 1024-byte FlatBuffers text limit")]
    DeviceIdentityTooLong,
    #[error("device geometry must fit the speckle-bin-v1 uint16 range: {0}")]
    DeviceGeometry(#[source] native_stream_types::SensorGeometryError),
    #[error("native MCAP chunk size exceeds its writer reservation")]
    ChunkSize,
    #[error("recording metadata and writer/index/external reserves exceed the 32 MiB admission budget")]
    AdmissionBudgetExceeded,
    #[error("recording configuration exceeds the 32 MiB budget")]
    ConfigurationBudgetExceeded,
    #[error("recording configuration leaves no room for a native batch")]
    NoBatchRoom,
    #[error("recording queue storage leaves no room for a native batch")]
    NoQueueRoom,
    #[error("cannot create {}: {source}", path.display())]
    CreateFile {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("cannot inspect {} while recording: {source}", path.display())]
    InspectFile {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("cannot start native MCAP writer: {source}")]
    SpawnWriter {
        #[source]
        source: io::Error,
    },
    #[error(transparent)]
    Marker(#[from] completion_marker::CompletionMarkerError),
    #[error("{primary}; cannot clean failed recording {}: {cleanup}", path.display())]
    StartCleanup {
        path: PathBuf,
        #[source]
        primary: Box<NativeRecordingError>,
        cleanup: IncompleteOutputCleanupError,
    },
    #[error("native recording state lock was poisoned")]
    StatePoisoned,
}

impl NativeRecordingError {
    fn admission(message: String) -> Self {
        Self::Admission { message }
    }

    fn state(message: impl Into<String>) -> Self {
        Self::State {
            message: message.into(),
        }
    }

    fn writer(message: impl Into<String>) -> Self {
        Self::Writer {
            message: message.into(),
        }
    }

    fn startup(message: impl Into<String>) -> Self {
        Self::Startup {
            message: message.into(),
        }
    }

    fn stored(kind: NativeRecordingFailureKind, message: String) -> Self {
        match kind {
            NativeRecordingFailureKind::Admission => Self::Admission { message },
            NativeRecordingFailureKind::State => Self::State { message },
            _ => Self::Writer { message },
        }
    }

    pub fn kind(&self) -> NativeRecordingFailureKind {
        match self {
            Self::Admission { .. } => NativeRecordingFailureKind::Admission,
            Self::State { .. } | Self::StatePoisoned => NativeRecordingFailureKind::State,
            Self::Writer { .. } => NativeRecordingFailureKind::Writer,
            Self::Startup { .. }
            | Self::StartupWorker { .. }
            | Self::StartupPanicked
            | Self::SpawnWriter { .. } => NativeRecordingFailureKind::Startup,
            Self::Configuration(_) => NativeRecordingFailureKind::Configuration,
            Self::DeviceNameEmpty
            | Self::DeviceIdentityTooLong
            | Self::DeviceGeometry(_)
            | Self::ChunkSize => NativeRecordingFailureKind::DeviceGeometry,
            Self::Marker(_) | Self::StartCleanup { .. } => NativeRecordingFailureKind::Marker,
            Self::AdmissionBudgetExceeded
            | Self::ConfigurationBudgetExceeded
            | Self::NoBatchRoom
            | Self::NoQueueRoom => NativeRecordingFailureKind::Admission,
            Self::CreateFile { .. } | Self::InspectFile { .. } => NativeRecordingFailureKind::Io,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Admission { message }
            | Self::State { message }
            | Self::Writer { message }
            | Self::Startup { message } => message,
            Self::StartupWorker { ready_message, .. } => ready_message,
            _ => "native recording operation failed",
        }
    }

    pub fn as_str(&self) -> &str {
        self.message()
    }
}

impl std::ops::Deref for NativeRecordingError {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        self.message()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NativeRecordingFinalizationCleanup {
    pub flush_error: Option<String>,
    pub sync_error: Option<String>,
    pub stats_error: Option<String>,
}

impl NativeRecordingFinalizationCleanup {
    fn is_empty(&self) -> bool {
        self.flush_error.is_none() && self.sync_error.is_none() && self.stats_error.is_none()
    }

    fn primary_message(&self) -> String {
        if let Some(error) = &self.flush_error {
            format!("cannot flush native MCAP output: {error}")
        } else if let Some(error) = &self.sync_error {
            format!("cannot sync native MCAP output: {error}")
        } else if let Some(error) = &self.stats_error {
            format!("cannot inspect native MCAP output: {error}")
        } else {
            "native MCAP finalization failed".into()
        }
    }
}

impl std::fmt::Display for NativeRecordingFinalizationCleanup {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut parts = Vec::new();
        if let Some(error) = &self.flush_error {
            parts.push(format!("flush failed: {error}"));
        }
        if let Some(error) = &self.sync_error {
            parts.push(format!("sync failed: {error}"));
        }
        if let Some(error) = &self.stats_error {
            parts.push(format!("stats inspection failed: {error}"));
        }
        formatter.write_str(&parts.join("; "))
    }
}

impl std::error::Error for NativeRecordingFinalizationCleanup {}

#[derive(Debug, thiserror::Error)]
pub enum NativeRecordingWriterError {
    #[error("native {topic} channel was not registered")]
    UnregisteredChannel { topic: &'static str },
    #[error("cannot add MCAP schema for {topic}: {source}")]
    AddSchema {
        topic: &'static str,
        #[source]
        source: mcap::McapError,
    },
    #[error("cannot add MCAP channel for {topic}: {source}")]
    AddChannel {
        topic: &'static str,
        #[source]
        source: mcap::McapError,
    },
    #[error("cannot write MCAP metadata {name}: {source}")]
    WriteMetadata {
        name: &'static str,
        #[source]
        source: mcap::McapError,
    },
    #[error("cannot attach {name}: {source}")]
    WriteAttachment {
        name: String,
        #[source]
        source: mcap::McapError,
    },
    #[error("cannot write MCAP message: {source}")]
    WriteMessage {
        #[source]
        source: mcap::McapError,
    },
    #[error("cannot initialize MCAP writer: {source}")]
    McapInit {
        #[source]
        source: mcap::McapError,
    },
    #[error("cannot finalize MCAP summary: {source}")]
    FinishSummary {
        #[source]
        source: mcap::McapError,
    },
    #[error("cannot format recording start time: {source}")]
    StartTimeFormat {
        #[source]
        source: time::error::Format,
    },
    #[error("system clock predates Unix epoch: {source}")]
    SystemClock {
        #[source]
        source: std::time::SystemTimeError,
    },
    #[error("wall clock exceeds uint64: {source}")]
    WallClockRange {
        #[source]
        source: std::num::TryFromIntError,
    },
    #[error("event coordinate ({x}, {y}) exceeds device geometry {width}x{height}")]
    EventCoordinate {
        x: u16,
        y: u16,
        width: u32,
        height: u32,
    },
    #[error("event timestamps regress within or across native batches")]
    EventTimestampsRegress,
    #[error("trigger timestamps regress within or across native batches")]
    TriggerTimestampsRegress,
    #[error("piezo device timestamps regress within or across native batches")]
    PiezoDeviceTimestampsRegress,
    #[error("piezo host timestamps regress within or across native batches")]
    PiezoHostTimestampsRegress,
    #[error("event fragment boundary is unavailable")]
    EventFragmentUnavailable,
    #[error("event fragment range is invalid")]
    EventFragmentRange,
    #[error("{context} conversion failed: {source}")]
    CountConversion {
        context: &'static str,
        #[source]
        source: std::num::TryFromIntError,
    },
    #[error("event timestamp delta exceeds EVB1 u32")]
    EventDeltaRange,
    #[error("event timestamp precedes its fragment base")]
    EventDeltaOrder,
    #[error("written {counter} exceeds uint64")]
    PublishedCounterOverflow { counter: &'static str },
    #[error("MCAP message sequence exceeds uint32")]
    MessageSequenceOverflow,
    #[error("piezo batch encoding failed: {source}")]
    PiezoEncode {
        #[source]
        source: native_stream_types::PiezoCodecError,
    },
    #[error("rate derivation failed: {source}")]
    Rates {
        #[source]
        source: rates::RateError,
    },
    #[error("cannot inspect native MCAP output: {source}")]
    InspectOutput {
        #[source]
        source: io::Error,
    },
    #[error("cannot read finalized MCAP size: {source}")]
    FinalizedSize {
        #[source]
        source: io::Error,
    },
    #[error("cannot open recording directory {}: {source}", path.display())]
    OpenDirectory {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("cannot sync recording directory {}: {source}", path.display())]
    SyncDirectory {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("cannot finalize completion marker: {source}")]
    CompletionMarker {
        #[source]
        source: completion_marker::CompletionMarkerError,
    },
    #[error("native MCAP start acknowledgement was abandoned")]
    ReadyAbandoned,
    #[error("native MCAP writer panicked: {panic}")]
    WriterPanicked { panic: String },
}

impl From<rates::RateError> for NativeRecordingWriterError {
    fn from(source: rates::RateError) -> Self {
        Self::Rates { source }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum NativeRecordingFinalizeError {
    #[error("{reason}")]
    Incomplete { reason: String },
    #[error("{message}")]
    Failed { message: String },
    #[error("{message}")]
    WriterFailed {
        message: String,
        #[source]
        source: Box<NativeRecordingWriterError>,
    },
    #[error("{message}")]
    FinalizationFailed {
        message: String,
        cleanup: NativeRecordingFinalizationCleanup,
        #[source]
        source: Option<Box<NativeRecordingWriterError>>,
    },
    #[error("native MCAP writer thread panicked")]
    WriterPanicked,
    #[error("native MCAP writer handle is missing")]
    WriterHandleMissing,
}

#[derive(Debug)]
struct WriterFailure {
    message: String,
    cleanup: Option<NativeRecordingFinalizationCleanup>,
    source: Option<Box<NativeRecordingWriterError>>,
}

impl WriterFailure {
    fn new(message: String) -> Self {
        Self {
            message,
            cleanup: None,
            source: None,
        }
    }

    fn from_error(error: NativeRecordingWriterError) -> Self {
        Self {
            message: error.to_string(),
            cleanup: None,
            source: Some(Box::new(error)),
        }
    }

    fn finalization(message: String, cleanup: NativeRecordingFinalizationCleanup) -> Self {
        Self {
            message,
            cleanup: (!cleanup.is_empty()).then_some(cleanup),
            source: None,
        }
    }

    fn with_source(mut self, source: NativeRecordingWriterError) -> Self {
        self.source = Some(Box::new(source));
        self
    }

    fn into_finalize_error(self, fallback_message: String) -> NativeRecordingFinalizeError {
        match (self.cleanup, self.source) {
            (Some(cleanup), source) => NativeRecordingFinalizeError::FinalizationFailed {
                message: self.message,
                cleanup,
                source,
            },
            (None, Some(source)) => NativeRecordingFinalizeError::WriterFailed {
                message: self.message,
                source,
            },
            (None, None) => NativeRecordingFinalizeError::Failed {
                message: fallback_message,
            },
        }
    }
}

impl From<String> for WriterFailure {
    fn from(message: String) -> Self {
        Self::new(message)
    }
}

impl From<NativeRecordingWriterError> for WriterFailure {
    fn from(error: NativeRecordingWriterError) -> Self {
        Self::from_error(error)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FailureOrigin {
    Writer,
    MarkedIncomplete,
}

#[derive(Debug)]
enum RecordingLifecycle {
    Starting,
    Recording,
    Flushing,
    Completed,
    Failed {
        origin: FailureOrigin,
        kind: NativeRecordingFailureKind,
        message: String,
    },
}

impl RecordingLifecycle {
    fn phase(&self) -> NativeRecordingPhase {
        match self {
            Self::Starting => NativeRecordingPhase::Starting,
            Self::Recording => NativeRecordingPhase::Recording,
            Self::Flushing => NativeRecordingPhase::Flushing,
            Self::Completed => NativeRecordingPhase::Completed,
            Self::Failed { .. } => NativeRecordingPhase::Failed,
        }
    }

    fn error(&self) -> Option<&str> {
        match self {
            Self::Failed { message, .. } => Some(message),
            Self::Starting | Self::Recording | Self::Flushing | Self::Completed => None,
        }
    }

    fn failure_kind(&self) -> Option<NativeRecordingFailureKind> {
        match self {
            Self::Failed { kind, .. } => Some(*kind),
            Self::Starting | Self::Recording | Self::Flushing | Self::Completed => None,
        }
    }

    fn is_recording(&self) -> bool {
        matches!(self, Self::Recording)
    }

    fn begin_recording(&mut self) {
        if matches!(self, Self::Starting) {
            *self = Self::Recording;
        }
    }

    fn begin_flushing(&mut self) {
        if matches!(self, Self::Starting | Self::Recording) {
            *self = Self::Flushing;
        }
    }

    fn complete(&mut self) {
        if !matches!(self, Self::Failed { .. }) {
            *self = Self::Completed;
        }
    }

    fn fail(&mut self, origin: FailureOrigin, kind: NativeRecordingFailureKind, message: String) {
        if !matches!(self, Self::Failed { .. }) {
            *self = Self::Failed {
                origin,
                kind,
                message,
            };
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeRecordingStats {
    pub phase: NativeRecordingPhase,
    pub queue_bytes: usize,
    pub queue_batches: usize,
    pub queue_capacity_bytes: usize,
    pub queue_storage_bytes: usize,
    pub queue_high_water_bytes: usize,
    pub queue_high_water_batches: usize,
    pub configuration_bytes: usize,
    pub writer_reserve_bytes: usize,
    pub writer_index_reserve_bytes: usize,
    pub external_reserve_bytes: usize,
    pub writer_indexes_accounted: bool,
    pub retained_bytes: usize,
    pub retained_limit_bytes: usize,
    pub events_written: u64,
    pub triggers_written: u64,
    pub piezo_samples_written: u64,
    pub bytes_written: u64,
    pub error: Option<String>,
    pub failure_kind: Option<NativeRecordingFailureKind>,
}

enum WriterItem {
    Camera(Arc<NativeBatch>),
    Piezo(Arc<PiezoBatch>),
}

struct QueuedWriterItem {
    item: WriterItem,
    owned_bytes: usize,
}

struct SharedState {
    pending: VecDeque<QueuedWriterItem>,
    lifecycle: RecordingLifecycle,
    queue_bytes: usize,
    queue_batches: usize,
    queue_capacity_bytes: usize,
    queue_storage_bytes: usize,
    queue_high_water_bytes: usize,
    queue_high_water_batches: usize,
    configuration_bytes: usize,
    external_reserve_bytes: usize,
    index_budget: WriterIndexBudget,
    events_written: u64,
    triggers_written: u64,
    piezo_samples_written: u64,
    events_on_written: u64,
    events_off_written: u64,
    rising_triggers_written: u64,
    bytes_written: u64,
}

impl SharedState {
    #[cfg(test)]
    fn phase(&self) -> NativeRecordingPhase {
        self.lifecycle.phase()
    }

    fn error(&self) -> Option<&str> {
        self.lifecycle.error()
    }

    fn failure(&self) -> Option<(NativeRecordingFailureKind, &str)> {
        match &self.lifecycle {
            RecordingLifecycle::Failed { kind, message, .. } => Some((*kind, message.as_str())),
            RecordingLifecycle::Starting
            | RecordingLifecycle::Recording
            | RecordingLifecycle::Flushing
            | RecordingLifecycle::Completed => None,
        }
    }

    fn admit_batch(&mut self, batch: Arc<NativeBatch>) -> Result<(), NativeRecordingError> {
        if let Some((kind, error)) = self.failure() {
            return Err(NativeRecordingError::stored(kind, error.to_owned()));
        }
        if !self.lifecycle.is_recording() {
            return Err(NativeRecordingError::state(format!(
                "recording is not accepting batches: {:?}",
                self.lifecycle.phase()
            )));
        }
        if batch.events.is_empty() && batch.triggers.is_empty() {
            return Ok(());
        }
        let batch_bytes = batch_retained_bytes(&batch);
        let index_budget = self.index_budget.with_batch(&batch);
        let index_increase = index_budget
            .reserve_bytes()
            .saturating_sub(self.index_budget.reserve_bytes());
        if batch_bytes.saturating_add(index_increase)
            > self.queue_capacity_bytes.saturating_sub(self.queue_bytes)
        {
            let error = format!(
                "native MCAP recording overflow: batch owns {batch_bytes} bytes and needs {index_increase} additional index/finalization bytes with {} of {} queue bytes retained; admission rejected before the 32 MiB reservation budget",
                self.queue_bytes, self.queue_capacity_bytes,
            );
            self.lifecycle.fail(
                FailureOrigin::Writer,
                NativeRecordingFailureKind::Admission,
                error.clone(),
            );
            return Err(NativeRecordingError::admission(error));
        }
        self.queue_bytes += batch_bytes;
        self.queue_capacity_bytes -= index_increase;
        self.index_budget = index_budget;
        self.queue_batches += 1;
        self.queue_high_water_bytes = self.queue_high_water_bytes.max(self.queue_bytes);
        self.queue_high_water_batches = self.queue_high_water_batches.max(self.queue_batches);
        self.pending.push_back(QueuedWriterItem {
            item: WriterItem::Camera(batch),
            owned_bytes: batch_bytes,
        });
        Ok(())
    }

    fn admit_piezo(&mut self, batch: Arc<PiezoBatch>) -> Result<(), NativeRecordingError> {
        if let Some((kind, error)) = self.failure() {
            return Err(NativeRecordingError::stored(kind, error.to_owned()));
        }
        if !self.lifecycle.is_recording() {
            return Err(NativeRecordingError::state(format!(
                "recording is not accepting batches: {:?}",
                self.lifecycle.phase()
            )));
        }
        if batch.samples.is_empty() {
            return Ok(());
        }
        let batch_bytes = piezo_retained_bytes(&batch);
        let index_budget = self.index_budget.with_piezo(&batch);
        let index_increase = index_budget
            .reserve_bytes()
            .saturating_sub(self.index_budget.reserve_bytes());
        if batch_bytes.saturating_add(index_increase)
            > self.queue_capacity_bytes.saturating_sub(self.queue_bytes)
        {
            let error = format!(
                "native MCAP recording overflow: piezo batch owns {batch_bytes} bytes and needs {index_increase} additional index/finalization bytes with {} of {} queue bytes retained; admission rejected before the 32 MiB reservation budget",
                self.queue_bytes, self.queue_capacity_bytes,
            );
            self.lifecycle.fail(
                FailureOrigin::Writer,
                NativeRecordingFailureKind::Admission,
                error.clone(),
            );
            return Err(NativeRecordingError::admission(error));
        }
        self.queue_bytes += batch_bytes;
        self.queue_capacity_bytes -= index_increase;
        self.index_budget = index_budget;
        self.queue_batches += 1;
        self.queue_high_water_bytes = self.queue_high_water_bytes.max(self.queue_bytes);
        self.queue_high_water_batches = self.queue_high_water_batches.max(self.queue_batches);
        self.pending.push_back(QueuedWriterItem {
            item: WriterItem::Piezo(batch),
            owned_bytes: batch_bytes,
        });
        Ok(())
    }

    fn snapshot(&self) -> NativeRecordingStats {
        NativeRecordingStats {
            phase: self.lifecycle.phase(),
            queue_bytes: self.queue_bytes,
            queue_batches: self.queue_batches,
            queue_capacity_bytes: self.queue_capacity_bytes,
            queue_storage_bytes: self.queue_storage_bytes,
            queue_high_water_bytes: self.queue_high_water_bytes,
            queue_high_water_batches: self.queue_high_water_batches,
            configuration_bytes: self.configuration_bytes,
            writer_reserve_bytes: NATIVE_WRITER_MEMORY_RESERVE_BYTES
                .saturating_add(self.index_budget.reserve_bytes()),
            writer_index_reserve_bytes: self.index_budget.reserve_bytes(),
            external_reserve_bytes: self.external_reserve_bytes,
            writer_indexes_accounted: true,
            retained_bytes: self
                .queue_bytes
                .saturating_add(self.queue_storage_bytes)
                .saturating_add(self.configuration_bytes)
                .saturating_add(self.external_reserve_bytes)
                .saturating_add(NATIVE_WRITER_MEMORY_RESERVE_BYTES)
                .saturating_add(self.index_budget.reserve_bytes()),
            retained_limit_bytes: MAX_NATIVE_RECORDING_BYTES,
            events_written: self.events_written,
            triggers_written: self.triggers_written,
            piezo_samples_written: self.piezo_samples_written,
            bytes_written: self.bytes_written,
            error: self.error().map(str::to_owned),
            failure_kind: self.lifecycle.failure_kind(),
        }
    }
}

struct SharedRecording {
    state: Mutex<SharedState>,
    changed: Condvar,
    status_changed: Arc<dyn Fn() + Send + Sync>,
    poisoned: AtomicBool,
}

#[derive(Clone, Copy)]
struct WriterIndexBudget {
    chunk_size_bytes: usize,
    message_count: usize,
    serialized_message_bytes: usize,
}

impl WriterIndexBudget {
    fn new(chunk_size_bytes: u64) -> Self {
        Self {
            chunk_size_bytes: chunk_size_bytes as usize,
            message_count: 1,
            serialized_message_bytes: MCAP_MESSAGE_HEADER_BYTES
                + RATE_HEADER_BYTES
                + RATE_RECORD_BYTES,
        }
    }

    fn with_batch(mut self, batch: &NativeBatch) -> Self {
        let mut event_messages = 0usize;
        let mut start = 0;
        while start < batch.events.len() {
            match event_fragment_end(&batch.events, start) {
                Some(end) => start = end,
                None => break,
            }
            event_messages = event_messages.saturating_add(1);
        }
        let trigger_messages = batch.triggers.len().div_ceil(MAX_NATIVE_BATCH_EVENTS);
        let event_bins = rate_bin_upper_bound(
            batch.events.len(),
            batch.events.first().map(|event| event.t_us),
            batch.events.last().map(|event| event.t_us),
        );
        let trigger_bins = rate_bin_upper_bound(
            batch.triggers.len(),
            batch.triggers.first().map(|trigger| trigger.t_us),
            batch.triggers.last().map(|trigger| trigger.t_us),
        );
        let rate_rows = event_bins.saturating_add(trigger_bins).saturating_add(1);
        let rate_messages = rate_rows.div_ceil(rates::MAX_ROWS);
        self.message_count = self
            .message_count
            .saturating_add(event_messages)
            .saturating_add(trigger_messages)
            .saturating_add(rate_messages);
        self.serialized_message_bytes = self
            .serialized_message_bytes
            .saturating_add(batch.events.len().saturating_mul(EVENT_RECORD_BYTES))
            .saturating_add(
                event_messages.saturating_mul(EVENT_HEADER_BYTES + MCAP_MESSAGE_HEADER_BYTES),
            )
            .saturating_add(batch.triggers.len().saturating_mul(TRIGGER_RECORD_BYTES))
            .saturating_add(
                trigger_messages.saturating_mul(TRIGGER_HEADER_BYTES + MCAP_MESSAGE_HEADER_BYTES),
            )
            .saturating_add(rate_rows.saturating_mul(RATE_RECORD_BYTES))
            .saturating_add(
                rate_messages.saturating_mul(RATE_HEADER_BYTES + MCAP_MESSAGE_HEADER_BYTES),
            );
        self
    }

    fn with_piezo(mut self, batch: &PiezoBatch) -> Self {
        self.message_count = self.message_count.saturating_add(1);
        self.serialized_message_bytes = self
            .serialized_message_bytes
            .saturating_add(PIEZO_HEADER_BYTES)
            .saturating_add(batch.samples.len().saturating_mul(PIEZO_RECORD_BYTES))
            .saturating_add(MCAP_MESSAGE_HEADER_BYTES + 8);
        self
    }

    fn reserve_bytes(self) -> usize {
        let data_chunks = self.message_count.min(
            self.serialized_message_bytes
                .div_ceil(self.chunk_size_bytes + 1),
        );
        data_chunks
            .saturating_add(1)
            .saturating_mul(MCAP_CHUNK_INDEX_RESERVE_BYTES)
    }
}

#[derive(Debug)]
pub struct NativeRecordingFinalization {
    pub stats: NativeRecordingStats,
    pub result: Result<NativeRecordingReceipt, NativeRecordingFinalizeError>,
}

fn rate_bin_upper_bound(count: usize, first_us: Option<u64>, last_us: Option<u64>) -> usize {
    match first_us.zip(last_us) {
        Some((first, last)) => {
            let span = (last / rates::WINDOW_US).saturating_sub(first / rates::WINDOW_US) + 1;
            match usize::try_from(span) {
                Ok(windows) => count.min(windows),
                Err(_) => count,
            }
        }
        None => 0,
    }
}

fn combine_cleanup_failures(
    failures: Vec<IncompleteOutputCleanupError>,
) -> Result<(), IncompleteOutputCleanupError> {
    let mut failures = failures.into_iter();
    let Some(first) = failures.next() else {
        return Ok(());
    };
    let additional = failures.collect::<Vec<_>>();
    if additional.is_empty() {
        Err(first)
    } else {
        Err(IncompleteOutputCleanupError::Multiple {
            first: Box::new(first),
            additional,
        })
    }
}

fn failed_start_error(path: &Path, primary: NativeRecordingError) -> NativeRecordingError {
    match remove_failed_start(path) {
        Ok(()) => primary,
        Err(cleanup) => NativeRecordingError::StartCleanup {
            path: path.to_path_buf(),
            primary: Box::new(primary),
            cleanup,
        },
    }
}

pub fn discard_incomplete_output(path: &Path) -> Result<(), IncompleteOutputCleanupError> {
    remove_failed_start(path)
}

fn remove_failed_start(path: &Path) -> Result<(), IncompleteOutputCleanupError> {
    let mut failures = Vec::new();
    if let Err(error) = completion_marker::abort_failed_start(path) {
        failures.push(IncompleteOutputCleanupError::Marker(error));
    }
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(source) => failures.push(IncompleteOutputCleanupError::RemoveOutput {
            path: path.to_path_buf(),
            source,
        }),
    }
    if let Err(source) =
        File::open(output_parent(path)).and_then(|directory| directory.sync_all())
    {
        failures.push(IncompleteOutputCleanupError::SyncDirectory {
            parent: output_parent(path).to_path_buf(),
            source,
        });
    }
    combine_cleanup_failures(failures)
}

pub struct NativeRecorder {
    worker: Option<JoinHandle<Result<NativeRecordingReceipt, NativeRecordingFinalizeError>>>,
    shared: Arc<SharedRecording>,
}

impl NativeRecorder {
    pub fn start(
        path: &Path,
        device: &NativeDeviceInfo,
        configuration: Option<&NativeRecordingConfiguration>,
    ) -> Result<Self, NativeRecordingError> {
        Self::start_with_notifications(path, device, configuration, 0, Arc::new(|| {}))
    }

    pub fn start_classified(
        path: &Path,
        device: &NativeDeviceInfo,
        configuration: Option<&NativeRecordingConfiguration>,
    ) -> Result<Self, NativeRecordingError> {
        Self::start_with_notifications_classified(path, device, configuration, 0, Arc::new(|| {}))
    }

    pub fn start_with_notifications(
        path: &Path,
        device: &NativeDeviceInfo,
        configuration: Option<&NativeRecordingConfiguration>,
        external_reserve_bytes: usize,
        status_changed: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self, NativeRecordingError> {
        Self::start_with_chunk_size_classified(
            path,
            device,
            configuration,
            external_reserve_bytes,
            status_changed,
            CHUNK_SIZE_BYTES,
        )
    }

    pub fn start_with_notifications_classified(
        path: &Path,
        device: &NativeDeviceInfo,
        configuration: Option<&NativeRecordingConfiguration>,
        external_reserve_bytes: usize,
        status_changed: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self, NativeRecordingError> {
        Self::start_with_chunk_size_classified(
            path,
            device,
            configuration,
            external_reserve_bytes,
            status_changed,
            CHUNK_SIZE_BYTES,
        )
    }

    #[cfg(test)]
    fn start_with_chunk_size(
        path: &Path,
        device: &NativeDeviceInfo,
        configuration: Option<&NativeRecordingConfiguration>,
        external_reserve_bytes: usize,
        status_changed: Arc<dyn Fn() + Send + Sync>,
        chunk_size_bytes: u64,
    ) -> Result<Self, NativeRecordingError> {
        Self::start_with_chunk_size_classified(
            path,
            device,
            configuration,
            external_reserve_bytes,
            status_changed,
            chunk_size_bytes,
        )
    }

    fn start_with_chunk_size_classified(
        path: &Path,
        device: &NativeDeviceInfo,
        configuration: Option<&NativeRecordingConfiguration>,
        external_reserve_bytes: usize,
        status_changed: Arc<dyn Fn() + Send + Sync>,
        chunk_size_bytes: u64,
    ) -> Result<Self, NativeRecordingError> {
        if chunk_size_bytes == 0 || chunk_size_bytes > CHUNK_SIZE_BYTES {
            return Err(NativeRecordingError::ChunkSize);
        }
        let index_budget = WriterIndexBudget::new(chunk_size_bytes);
        let geometry = validate_device(device)?;
        let validated_configuration = ValidatedRecordingConfiguration::from_public(configuration)?;
        let empty_configuration = NativeRecordingConfiguration::default();
        let requested_configuration = match configuration {
            Some(configuration) => configuration,
            None => &empty_configuration,
        };
        let input_configuration_bytes =
            configuration_retained_bytes(device, requested_configuration, path);
        if input_configuration_bytes
            .saturating_add(NATIVE_WRITER_MEMORY_RESERVE_BYTES)
            .saturating_add(index_budget.reserve_bytes())
            .saturating_add(external_reserve_bytes)
            .saturating_add(MIN_ADMITTED_BATCH_BYTES)
            > MAX_NATIVE_RECORDING_BYTES
        {
            return Err(NativeRecordingError::AdmissionBudgetExceeded);
        }
        let owned_device = device.clone();
        let owned_configuration = requested_configuration.clone();
        let owned_path = path.to_path_buf();
        let configuration_bytes =
            configuration_retained_bytes(&owned_device, &owned_configuration, &owned_path);
        let queue_capacity_bytes = MAX_NATIVE_RECORDING_BYTES
            .checked_sub(NATIVE_WRITER_MEMORY_RESERVE_BYTES)
            .and_then(|value| value.checked_sub(index_budget.reserve_bytes()))
            .and_then(|value| value.checked_sub(external_reserve_bytes))
            .and_then(|value| value.checked_sub(configuration_bytes))
            .ok_or(NativeRecordingError::ConfigurationBudgetExceeded)?;
        if queue_capacity_bytes < MIN_ADMITTED_BATCH_BYTES {
            return Err(NativeRecordingError::NoBatchRoom);
        }
        let pending = VecDeque::with_capacity(queue_capacity_bytes / MIN_ADMITTED_BATCH_BYTES);
        let queue_storage_bytes = pending
            .capacity()
            .saturating_mul(size_of::<QueuedWriterItem>());
        let queue_capacity_bytes = queue_capacity_bytes
            .checked_sub(queue_storage_bytes)
            .filter(|capacity| *capacity >= MIN_ADMITTED_BATCH_BYTES)
            .ok_or(NativeRecordingError::NoQueueRoom)?;
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|source| NativeRecordingError::CreateFile {
                path: path.to_path_buf(),
                source,
            })?;
        if let Err(error) = completion_marker::begin_after_exclusive_create(path) {
            drop(file);
            return Err(failed_start_error(path, NativeRecordingError::Marker(error)));
        }
        let stats_file = match file.try_clone() {
            Ok(stats_file) => stats_file,
            Err(source) => {
                drop(file);
                return Err(failed_start_error(
                    path,
                    NativeRecordingError::InspectFile {
                        path: path.to_path_buf(),
                        source,
                    },
                ));
            }
        };
        let shared = Arc::new(SharedRecording {
            state: Mutex::new(SharedState {
                pending,
                lifecycle: RecordingLifecycle::Starting,
                queue_bytes: 0,
                queue_batches: 0,
                queue_capacity_bytes,
                queue_storage_bytes,
                queue_high_water_bytes: 0,
                queue_high_water_batches: 0,
                configuration_bytes,
                external_reserve_bytes,
                index_budget,
                events_written: 0,
                triggers_written: 0,
                piezo_samples_written: 0,
                events_on_written: 0,
                events_off_written: 0,
                rising_triggers_written: 0,
                bytes_written: 0,
            }),
            changed: Condvar::new(),
            status_changed,
            poisoned: AtomicBool::new(false),
        });
        let (ready_sender, ready_receiver) = std::sync::mpsc::sync_channel(1);
        let worker_shared = Arc::clone(&shared);
        let worker = match thread::Builder::new()
            .name("native-mcap-writer".into())
            .spawn(move || {
                worker_entry(WriterTask {
                    file,
                    stats_file,
                    shared: worker_shared,
                    path: owned_path,
                    device: owned_device,
                    geometry,
                    configuration: validated_configuration,
                    ready: ready_sender,
                })
            }) {
            Ok(worker) => worker,
            Err(source) => {
                return Err(failed_start_error(
                    path,
                    NativeRecordingError::SpawnWriter { source },
                ));
            }
        };
        match ready_receiver.recv() {
            Ok(Ok(())) => Ok(Self {
                worker: Some(worker),
                shared,
            }),
            Ok(Err(error)) => {
                let startup = match worker.join() {
                    Ok(Err(worker_error)) => {
                        if worker_error.to_string() == error {
                            NativeRecordingError::startup(error)
                        } else {
                            NativeRecordingError::StartupWorker {
                                ready_message: error,
                                source: Box::new(worker_error),
                            }
                        }
                    }
                    Ok(Ok(_)) => NativeRecordingError::startup(error),
                    Err(_) => NativeRecordingError::StartupPanicked,
                };
                Err(failed_start_error(path, startup))
            }
            Err(_) => {
                let startup = match worker.join() {
                    Ok(Err(source)) => NativeRecordingError::StartupWorker {
                        ready_message: "native MCAP writer stopped during startup".to_owned(),
                        source: Box::new(source),
                    },
                    Ok(Ok(_)) => {
                        NativeRecordingError::startup("native MCAP writer stopped during startup")
                    }
                    Err(_) => NativeRecordingError::StartupPanicked,
                };
                Err(failed_start_error(path, startup))
            }
        }
    }

    pub fn submit(&mut self, batch: Arc<NativeBatch>) -> Result<(), NativeRecordingError> {
        self.submit_classified(batch)
    }

    pub fn submit_classified(
        &mut self,
        batch: Arc<NativeBatch>,
    ) -> Result<(), NativeRecordingError> {
        if self.shared.poisoned.load(Ordering::SeqCst) {
            return Err(NativeRecordingError::StatePoisoned);
        }
        let result = lock_shared(&self.shared).admit_batch(batch);
        self.shared.changed.notify_one();
        if result.is_err() {
            (self.shared.status_changed)();
        }
        result
    }

    pub fn submit_piezo(&mut self, batch: Arc<PiezoBatch>) -> Result<(), NativeRecordingError> {
        self.submit_piezo_classified(batch)
    }

    pub fn submit_piezo_classified(
        &mut self,
        batch: Arc<PiezoBatch>,
    ) -> Result<(), NativeRecordingError> {
        if self.shared.poisoned.load(Ordering::SeqCst) {
            return Err(NativeRecordingError::StatePoisoned);
        }
        let result = lock_shared(&self.shared).admit_piezo(batch);
        self.shared.changed.notify_one();
        if result.is_err() {
            (self.shared.status_changed)();
        }
        result
    }

    pub fn stats(&self) -> NativeRecordingStats {
        lock_shared(&self.shared).snapshot()
    }

    pub fn mark_incomplete(&mut self, reason: String) {
        set_incomplete(&self.shared, reason);
    }

    pub fn finish(self) -> Result<NativeRecordingReceipt, NativeRecordingFinalizeError> {
        self.finalize().result
    }

    pub fn finalize(mut self) -> NativeRecordingFinalization {
        {
            let mut state = lock_shared(&self.shared);
            if state.error().is_none() {
                state.lifecycle.begin_flushing();
            }
        }
        self.shared.changed.notify_one();
        (self.shared.status_changed)();
        let worker_result = match self.worker.take() {
            Some(worker) => match worker.join() {
                Ok(result) => result,
                Err(_) => Err(NativeRecordingFinalizeError::WriterPanicked),
            },
            None => Err(NativeRecordingFinalizeError::WriterHandleMissing),
        };
        if let Err(error) = &worker_result {
            set_failure(&self.shared, error.to_string());
        }
        let state = lock_shared(&self.shared);
        let result = match &state.lifecycle {
            RecordingLifecycle::Failed {
                origin: FailureOrigin::MarkedIncomplete,
                message,
                ..
            } => match worker_result {
                Err(error @ NativeRecordingFinalizeError::FinalizationFailed { .. }) => Err(error),
                Err(error @ NativeRecordingFinalizeError::WriterFailed { .. }) => Err(error),
                _ => Err(NativeRecordingFinalizeError::Incomplete {
                    reason: message.clone(),
                }),
            },
            RecordingLifecycle::Failed { message, .. } => match worker_result {
                Err(error @ NativeRecordingFinalizeError::WriterPanicked) => Err(error),
                Err(error @ NativeRecordingFinalizeError::WriterHandleMissing) => Err(error),
                Err(error @ NativeRecordingFinalizeError::FinalizationFailed { .. }) => Err(error),
                Err(error @ NativeRecordingFinalizeError::WriterFailed { .. }) => Err(error),
                _ => Err(NativeRecordingFinalizeError::Failed {
                    message: message.clone(),
                }),
            },
            RecordingLifecycle::Starting
            | RecordingLifecycle::Recording
            | RecordingLifecycle::Flushing
            | RecordingLifecycle::Completed => worker_result,
        };
        NativeRecordingFinalization {
            stats: state.snapshot(),
            result,
        }
    }
}

impl Drop for NativeRecorder {
    fn drop(&mut self) {
        if self.worker.is_none() {
            return;
        }
        set_failure(
            &self.shared,
            "native MCAP recorder dropped without explicit finalization".into(),
        );
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            set_failure(
                &self.shared,
                "native MCAP writer thread panicked during drop cleanup".into(),
            );
        }
    }
}

#[derive(Clone, Copy)]
enum RecordingSource {
    Camera,
    Synthetic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RecordingTopic {
    Events,
    Triggers,
    Rates,
    Frames,
    Piezo,
}

impl RecordingTopic {
    pub const ALL: [Self; 5] = [
        Self::Events,
        Self::Triggers,
        Self::Rates,
        Self::Frames,
        Self::Piezo,
    ];

    pub fn topic(&self) -> &'static str {
        self.spec().topic
    }

    pub fn schema_name(&self) -> &'static str {
        self.spec().schema_name
    }

    pub fn schema(&self) -> &'static [u8] {
        self.spec().schema
    }

    pub fn from_topic(topic: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|candidate| candidate.topic() == topic)
    }

    fn spec(&self) -> ChannelSpec {
        match self {
            Self::Events => EVENT_CHANNEL,
            Self::Triggers => TRIGGER_CHANNEL,
            Self::Rates => RATE_CHANNEL,
            Self::Frames => FRAME_CHANNEL,
            Self::Piezo => PIEZO_CHANNEL,
        }
    }
}

#[derive(Default)]
struct ChannelIds {
    ids: BTreeMap<RecordingTopic, u16>,
}

impl ChannelIds {
    fn register(&mut self, topic: RecordingTopic, channel_id: u16) {
        self.ids.insert(topic, channel_id);
    }

    fn ensure_registered(&self) -> Result<(), NativeRecordingWriterError> {
        for topic in RecordingTopic::ALL {
            if !self.ids.contains_key(&topic) {
                return Err(NativeRecordingWriterError::UnregisteredChannel {
                    topic: topic.topic(),
                });
            }
        }
        Ok(())
    }

    fn id(&self, topic: RecordingTopic) -> Result<u16, NativeRecordingWriterError> {
        self.ids
            .get(&topic)
            .copied()
            .ok_or(NativeRecordingWriterError::UnregisteredChannel {
                topic: topic.topic(),
            })
    }
}

struct WriterTask {
    file: File,
    stats_file: File,
    shared: Arc<SharedRecording>,
    path: PathBuf,
    device: NativeDeviceInfo,
    geometry: SensorGeometry,
    configuration: ValidatedRecordingConfiguration,
    ready: SyncSender<Result<(), String>>,
}

fn worker_entry(task: WriterTask) -> Result<NativeRecordingReceipt, NativeRecordingFinalizeError> {
    let panic_ready = task.ready.clone();
    let panic_shared = Arc::clone(&task.shared);
    match catch_unwind(AssertUnwindSafe(|| writer_thread(task))) {
        Ok(Ok(receipt)) => Ok(receipt),
        Ok(Err(failure)) => {
            let latched = set_failure(&panic_shared, failure.message.clone());
            drop(panic_ready.send(Err(latched.clone())));
            Err(failure.into_finalize_error(latched))
        }
        Err(payload) => {
            let panic = panic_message(payload.as_ref());
            let error = set_failure(
                &panic_shared,
                format!("native MCAP writer panicked: {panic}"),
            );
            drop(panic_ready.send(Err(error.clone())));
            Err(NativeRecordingFinalizeError::Failed { message: error })
        }
    }
}

fn writer_thread(task: WriterTask) -> Result<NativeRecordingReceipt, WriterFailure> {
    let WriterTask {
        file,
        stats_file,
        shared,
        path,
        device,
        geometry,
        configuration,
        ready,
    } = task;
    let started = Instant::now();
    let started_at_ns = wallclock_ns()?;
    let started_at_utc = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .map_err(|source| NativeRecordingWriterError::StartTimeFormat { source })?;
    let chunk_size_bytes = lock_shared(&shared).index_budget.chunk_size_bytes as u64;
    let mut writer = match McapWriter::with_options(file, writer_options(chunk_size_bytes)) {
        Ok(writer) => writer,
        Err(source) => {
            let error = NativeRecordingWriterError::McapInit { source };
            let message = error.to_string();
            set_failure(&shared, message.clone());
            drop(ready.send(Err(message)));
            return Err(WriterFailure::from_error(error));
        }
    };
    let setup = write_initial_records(
        &mut writer,
        &device,
        geometry,
        &configuration,
        started_at_ns,
        &started_at_utc,
    );
    let channels = match setup {
        Ok(channels) => channels,
        Err(error) => {
            let message = format!("cannot initialize native MCAP recording: {error}");
            set_failure(&shared, message.clone());
            drop(writer.into_inner());
            drop(ready.send(Err(message)));
            return Err(WriterFailure::from_error(error));
        }
    };
    if let Err(source) = update_bytes_written(&shared, &stats_file) {
        let error = NativeRecordingWriterError::InspectOutput { source };
        let message = error.to_string();
        set_failure(&shared, message.clone());
        drop(writer.into_inner());
        drop(ready.send(Err(message)));
        return Err(WriterFailure::from_error(error));
    }
    lock_shared(&shared).lifecycle.begin_recording();
    (shared.status_changed)();
    if ready.send(Ok(())).is_err() {
        let error = NativeRecordingWriterError::ReadyAbandoned;
        let message = error.to_string();
        set_failure(&shared, message);
        drop(writer.into_inner());
        return Err(WriterFailure::from_error(error));
    }

    let mut scratch = Vec::with_capacity(MAX_EVENT_PAYLOAD_BYTES);
    let mut rates = rates::DerivedRates::default();
    let mut sequence = 0u32;
    let mut last_event_timestamp = None;
    let mut last_trigger_timestamp = None;
    let mut last_piezo_device_us = None;
    let mut last_piezo_host_mono_ns = None;
    let mut worker_data_error = None;
    let mut last_progress = Instant::now();
    while let Some(queued) = next_item(&shared) {
        let QueuedWriterItem {
            item,
            owned_bytes: retained_bytes,
        } = queued;
        let mut validation_error = None;
        let mut result = Ok(());
        match item {
            WriterItem::Camera(batch) => {
                match validate_batch(
                    &batch,
                    geometry,
                    last_event_timestamp,
                    last_trigger_timestamp,
                ) {
                    Err(error) => validation_error = Some(error),
                    Ok(()) => {
                        result = write_batch(
                            &mut writer,
                            &channels,
                            &batch,
                            &mut scratch,
                            &mut sequence,
                            &shared,
                        )
                        .and_then(|()| {
                            rates.add(&batch.events, &batch.triggers, &mut scratch, |payload| {
                                write_message(
                                    &mut writer,
                                    channels.id(RecordingTopic::Rates)?,
                                    payload,
                                    &mut sequence,
                                )
                            })
                        });
                        if result.is_ok() {
                            if let Some(event) = batch.events.last() {
                                last_event_timestamp = Some(event.t_us);
                            }
                            if let Some(trigger) = batch.triggers.last() {
                                last_trigger_timestamp = Some(trigger.t_us);
                            }
                        }
                    }
                }
            }
            WriterItem::Piezo(batch) => {
                match validate_piezo_batch(&batch, last_piezo_device_us, last_piezo_host_mono_ns) {
                    Err(error) => validation_error = Some(error),
                    Ok(()) => {
                        result = channels.id(RecordingTopic::Piezo).and_then(|channel_id| {
                            write_piezo(
                                &mut writer,
                                channel_id,
                                &batch,
                                &mut scratch,
                                &mut sequence,
                                &shared,
                            )
                        });
                        if result.is_ok()
                            && let Some(sample) = batch.samples.last()
                        {
                            last_piezo_device_us = Some(sample.device_us);
                            last_piezo_host_mono_ns = Some(sample.host_mono_ns);
                        }
                    }
                }
            }
        }
        release_batch(&shared, retained_bytes);
        if let Some(error) = validation_error {
            worker_data_error = Some(error.to_string());
            break;
        }
        if let Err(error) = result {
            let primary = format!("native MCAP message write failed: {error}");
            discard_queued_batches(&shared);
            let mut file = writer.into_inner();
            let cleanup = flush_sync_stats(&mut file, &stats_file, &shared);
            let failure = finalization_failure(&shared, primary, cleanup).with_source(error);
            drop(file);
            drop(stats_file);
            return Err(failure);
        }
        if last_progress.elapsed() >= WRITER_STATUS_INTERVAL {
            if let Err(source) = update_bytes_written(&shared, &stats_file) {
                let error = NativeRecordingWriterError::InspectOutput { source };
                let primary = error.to_string();
                discard_queued_batches(&shared);
                let mut file = writer.into_inner();
                let cleanup = flush_sync_stats(&mut file, &stats_file, &shared);
                let failure = finalization_failure(&shared, primary, cleanup).with_source(error);
                drop(file);
                drop(stats_file);
                return Err(failure);
            }
            last_progress = Instant::now();
            (shared.status_changed)();
        }
    }
    if let Some(error) = worker_data_error {
        set_failure(&shared, error);
        discard_queued_batches(&shared);
    }
    let requested_finish = matches!(lock_shared(&shared).lifecycle, RecordingLifecycle::Flushing);
    if !requested_finish {
        set_failure(
            &shared,
            "native MCAP channel closed without an explicit finish request".into(),
        );
    }
    let output_error = lock_shared(&shared).error().map(str::to_owned);
    if let Err(error) = rates
        .finish(&mut scratch, |payload| {
            write_message(
                &mut writer,
                channels.id(RecordingTopic::Rates)?,
                payload,
                &mut sequence,
            )
        })
        .and_then(|()| {
            write_final_records(
                &mut writer,
                &shared,
                &rates,
                started,
                geometry.width(),
                geometry.height(),
                output_error.as_deref(),
            )
        })
    {
        let primary = format!("cannot finalize native MCAP records: {error}");
        let mut file = writer.into_inner();
        let cleanup = flush_sync_stats(&mut file, &stats_file, &shared);
        let failure = finalization_failure(&shared, primary, cleanup).with_source(error);
        drop(file);
        drop(stats_file);
        return Err(failure);
    }
    if let Err(source) = writer.finish() {
        let error = NativeRecordingWriterError::FinishSummary { source };
        let primary = format!("cannot finalize MCAP summary: {error}");
        let mut file = writer.into_inner();
        let cleanup = flush_sync_stats(&mut file, &stats_file, &shared);
        let failure = finalization_failure(&shared, primary, cleanup).with_source(error);
        drop(file);
        drop(stats_file);
        return Err(failure);
    }
    let mut file = writer.into_inner();
    let cleanup = flush_sync_stats(&mut file, &stats_file, &shared);
    if !cleanup.is_empty() {
        let failure = finalization_failure(&shared, cleanup.primary_message(), cleanup);
        drop(file);
        drop(stats_file);
        return Err(failure);
    }
    let bytes_written = match file.metadata() {
        Ok(metadata) => metadata.len(),
        Err(source) => {
            let error = NativeRecordingWriterError::FinalizedSize { source };
            let message = set_failure(&shared, error.to_string());
            drop(file);
            drop(stats_file);
            return Err(WriterFailure {
                message,
                cleanup: None,
                source: Some(Box::new(error)),
            });
        }
    };
    let receipt = {
        let mut state = lock_shared(&shared);
        state.bytes_written = bytes_written;
        NativeRecordingReceipt {
            events_written: state.events_written,
            triggers_written: state.triggers_written,
            piezo_samples_written: state.piezo_samples_written,
            bytes_written,
        }
    };
    drop(file);
    drop(stats_file);
    let parent = output_parent(&path);
    let directory = match File::open(parent) {
        Ok(directory) => directory,
        Err(source) => {
            let error = NativeRecordingWriterError::OpenDirectory {
                path: parent.to_path_buf(),
                source,
            };
            let message = set_failure(&shared, error.to_string());
            return Err(WriterFailure {
                message,
                cleanup: None,
                source: Some(Box::new(error)),
            });
        }
    };
    if let Err(source) = directory.sync_all() {
        let error = NativeRecordingWriterError::SyncDirectory {
            path: parent.to_path_buf(),
            source,
        };
        let message = set_failure(&shared, error.to_string());
        return Err(WriterFailure {
            message,
            cleanup: None,
            source: Some(Box::new(error)),
        });
    }
    drop(directory);
    let completion_failed = lock_shared(&shared).error().is_some();
    if !completion_failed
        && let Err(source) = completion_marker::finish_after_file_and_directory_sync(&path)
    {
        let error = NativeRecordingWriterError::CompletionMarker { source };
        let message = set_failure(&shared, error.to_string());
        return Err(WriterFailure {
            message,
            cleanup: None,
            source: Some(Box::new(error)),
        });
    }
    lock_shared(&shared).lifecycle.complete();
    (shared.status_changed)();
    Ok(receipt)
}

fn writer_options(chunk_size_bytes: u64) -> WriteOptions {
    WriteOptions::new()
        .profile("")
        .library("Prophesee Capture")
        .compression(Some(Compression::Zstd))
        .chunk_size(Some(chunk_size_bytes))
        .disable_seeking(false)
        .compression_level(1)
        .compression_threads(4)
        .use_chunks(true)
        .emit_summary_records(true)
        .emit_summary_offsets(true)
        .emit_statistics(true)
        .emit_message_indexes(true)
        .emit_chunk_indexes(true)
        .emit_attachment_indexes(true)
        .emit_metadata_indexes(true)
        .repeat_channels(true)
        .repeat_schemas(true)
        .calculate_chunk_crcs(true)
        .calculate_data_section_crc(true)
        .calculate_summary_section_crc(true)
        .calculate_attachment_crcs(true)
}

fn write_initial_records(
    writer: &mut McapWriter<File>,
    device: &NativeDeviceInfo,
    geometry: SensorGeometry,
    configuration: &ValidatedRecordingConfiguration,
    started_at_ns: u64,
    started_at_utc: &str,
) -> Result<ChannelIds, NativeRecordingWriterError> {
    let mut channels = ChannelIds::default();
    for topic in RecordingTopic::ALL {
        let schema_id = writer
            .add_schema(topic.schema_name(), MESSAGE_ENCODING, topic.schema())
            .map_err(|source| NativeRecordingWriterError::AddSchema {
                topic: topic.topic(),
                source,
            })?;
        let channel_id = writer
            .add_channel(schema_id, topic.topic(), MESSAGE_ENCODING, &BTreeMap::new())
            .map_err(|source| NativeRecordingWriterError::AddChannel {
                topic: topic.topic(),
                source,
            })?;
        channels.register(topic, channel_id);
    }
    let context = &configuration.context;
    let bench = bench_metadata(
        geometry,
        configuration.source,
        started_at_ns,
        started_at_utc,
        context,
    );
    writer
        .write_metadata(&Metadata {
            name: BENCH_METADATA_NAME.into(),
            metadata: bench,
        })
        .map_err(|source| NativeRecordingWriterError::WriteMetadata {
            name: BENCH_METADATA_NAME,
            source,
        })?;
    writer
        .write_metadata(&Metadata {
            name: CONTEXT_METADATA_NAME.into(),
            metadata: configuration.context_metadata.clone(),
        })
        .map_err(|source| NativeRecordingWriterError::WriteMetadata {
            name: CONTEXT_METADATA_NAME,
            source,
        })?;
    writer
        .write_metadata(&Metadata {
            name: RECORDING_CONFIGURATION_METADATA_NAME.into(),
            metadata: configuration.metadata.clone(),
        })
        .map_err(|source| NativeRecordingWriterError::WriteMetadata {
            name: RECORDING_CONFIGURATION_METADATA_NAME,
            source,
        })?;
    let ready = encode_session_ready(device, geometry, configuration.source);
    writer
        .attach(&Attachment {
            log_time: started_at_ns,
            create_time: started_at_ns,
            name: "device.pcapmsg".into(),
            media_type: "application/x-flatbuffers".into(),
            data: Cow::Owned(ready),
        })
        .map_err(|source| NativeRecordingWriterError::WriteAttachment {
            name: "device.pcapmsg".to_owned(),
            source,
        })?;
    for attachment in &configuration.attachments {
        writer
            .attach(&Attachment {
                log_time: started_at_ns,
                create_time: started_at_ns,
                name: attachment.name.clone(),
                media_type: attachment.media_type.clone(),
                data: Cow::Borrowed(attachment.payload.as_slice()),
            })
            .map_err(|source| NativeRecordingWriterError::WriteAttachment {
                name: attachment.name.clone(),
                source,
            })?;
    }
    channels.ensure_registered()?;
    Ok(channels)
}

fn validate_batch(
    batch: &NativeBatch,
    geometry: SensorGeometry,
    previous_event: Option<u64>,
    previous_trigger: Option<u64>,
) -> Result<(), NativeRecordingWriterError> {
    let mut last_event = previous_event;
    for event in &batch.events {
        if !geometry.contains(event.x, event.y) {
            return Err(NativeRecordingWriterError::EventCoordinate {
                x: event.x,
                y: event.y,
                width: geometry.width(),
                height: geometry.height(),
            });
        }
        if last_event.is_some_and(|timestamp| event.t_us < timestamp) {
            return Err(NativeRecordingWriterError::EventTimestampsRegress);
        }
        last_event = Some(event.t_us);
    }
    let mut last_trigger = previous_trigger;
    for trigger in &batch.triggers {
        if last_trigger.is_some_and(|timestamp| trigger.t_us < timestamp) {
            return Err(NativeRecordingWriterError::TriggerTimestampsRegress);
        }
        last_trigger = Some(trigger.t_us);
    }
    Ok(())
}

fn write_batch(
    writer: &mut McapWriter<File>,
    channels: &ChannelIds,
    batch: &NativeBatch,
    scratch: &mut Vec<u8>,
    sequence: &mut u32,
    shared: &Arc<SharedRecording>,
) -> Result<(), NativeRecordingWriterError> {
    write_events(
        writer,
        channels.id(RecordingTopic::Events)?,
        &batch.events,
        scratch,
        sequence,
        shared,
    )?;
    write_triggers(
        writer,
        channels.id(RecordingTopic::Triggers)?,
        &batch.triggers,
        scratch,
        sequence,
        shared,
    )
}

fn write_events(
    writer: &mut McapWriter<File>,
    channel_id: u16,
    events: &[NativeEvent],
    scratch: &mut Vec<u8>,
    sequence: &mut u32,
    shared: &Arc<SharedRecording>,
) -> Result<(), NativeRecordingWriterError> {
    let mut start = 0;
    while start < events.len() {
        let Some(base_event) = events.get(start) else {
            break;
        };
        let base_timestamp = base_event.t_us;
        let Some(end) = event_fragment_end(events, start) else {
            return Err(NativeRecordingWriterError::EventFragmentUnavailable);
        };
        let Some(fragment) = events.get(start..end) else {
            return Err(NativeRecordingWriterError::EventFragmentRange);
        };
        let count = u32::try_from(fragment.len()).map_err(|source| {
            NativeRecordingWriterError::CountConversion {
                context: "event fragment count",
                source,
            }
        })?;
        scratch.clear();
        scratch.extend_from_slice(b"EVB1");
        scratch.extend_from_slice(&count.to_le_bytes());
        scratch.extend_from_slice(&base_timestamp.to_le_bytes());
        let mut on_count = 0u64;
        for event in fragment {
            let delta = match event.t_us.checked_sub(base_timestamp) {
                Some(value) => match u32::try_from(value) {
                    Ok(delta) => delta,
                    Err(_) => return Err(NativeRecordingWriterError::EventDeltaRange),
                },
                None => return Err(NativeRecordingWriterError::EventDeltaOrder),
            };
            scratch.extend_from_slice(&delta.to_le_bytes());
            scratch.extend_from_slice(&event.x.to_le_bytes());
            scratch.extend_from_slice(&event.y.to_le_bytes());
            scratch.push(u8::from(event.on));
            scratch.push(0);
            on_count += u64::from(event.on);
        }
        write_message(writer, channel_id, scratch, sequence)?;
        let event_count = u64::from(count);
        let mut state = lock_shared(shared);
        state.events_written = state.events_written.checked_add(event_count).ok_or(
            NativeRecordingWriterError::PublishedCounterOverflow {
                counter: "written event count",
            },
        )?;
        state.events_on_written = state.events_on_written.checked_add(on_count).ok_or(
            NativeRecordingWriterError::PublishedCounterOverflow {
                counter: "written positive event count",
            },
        )?;
        state.events_off_written = state
            .events_off_written
            .checked_add(event_count - on_count)
            .ok_or(NativeRecordingWriterError::PublishedCounterOverflow {
                counter: "written negative event count",
            })?;
        start = end;
    }
    Ok(())
}

fn write_triggers(
    writer: &mut McapWriter<File>,
    channel_id: u16,
    triggers: &[NativeTrigger],
    scratch: &mut Vec<u8>,
    sequence: &mut u32,
    shared: &Arc<SharedRecording>,
) -> Result<(), NativeRecordingWriterError> {
    for fragment in triggers.chunks(MAX_NATIVE_BATCH_EVENTS) {
        let count = u32::try_from(fragment.len()).map_err(|source| {
            NativeRecordingWriterError::CountConversion {
                context: "trigger fragment count",
                source,
            }
        })?;
        scratch.clear();
        scratch.extend_from_slice(b"TRG1");
        scratch.extend_from_slice(&count.to_le_bytes());
        let mut rising_count = 0u64;
        for trigger in fragment {
            scratch.extend_from_slice(&trigger.t_us.to_le_bytes());
            scratch.push(trigger.id);
            scratch.push(u8::from(trigger.rising));
            rising_count += u64::from(trigger.rising);
        }
        write_message(writer, channel_id, scratch, sequence)?;
        let mut state = lock_shared(shared);
        state.triggers_written = state
            .triggers_written
            .checked_add(u64::from(count))
            .ok_or(NativeRecordingWriterError::PublishedCounterOverflow {
                counter: "written trigger count",
            })?;
        state.rising_triggers_written = state
            .rising_triggers_written
            .checked_add(rising_count)
            .ok_or(NativeRecordingWriterError::PublishedCounterOverflow {
                counter: "written rising trigger count",
            })?;
    }
    Ok(())
}

fn event_fragment_end(events: &[NativeEvent], start: usize) -> Option<usize> {
    let base_timestamp = events.get(start)?.t_us;
    let max_end = start
        .saturating_add(MAX_NATIVE_BATCH_EVENTS)
        .min(events.len());
    let mut end = start.saturating_add(1);
    while end < max_end {
        let event = events.get(end)?;
        if event.t_us.saturating_sub(base_timestamp) > u64::from(u32::MAX) {
            break;
        }
        end += 1;
    }
    Some(end)
}

fn write_message(
    writer: &mut McapWriter<File>,
    channel_id: u16,
    data: &[u8],
    sequence: &mut u32,
) -> Result<(), NativeRecordingWriterError> {
    let next_sequence = sequence
        .checked_add(1)
        .ok_or(NativeRecordingWriterError::MessageSequenceOverflow)?;
    let log_time = wallclock_ns()?;
    writer
        .write_to_known_channel(
            &MessageHeader {
                channel_id,
                sequence: *sequence,
                log_time,
                publish_time: log_time,
            },
            data,
        )
        .map_err(|source| NativeRecordingWriterError::WriteMessage { source })?;
    *sequence = next_sequence;
    Ok(())
}

fn write_final_records(
    writer: &mut McapWriter<File>,
    shared: &Arc<SharedRecording>,
    rates: &rates::DerivedRates,
    started: Instant,
    sensor_width: u32,
    sensor_height: u32,
    completion_error: Option<&str>,
) -> Result<(), NativeRecordingWriterError> {
    let stats = run_statistics(shared, rates, sensor_width, sensor_height);
    writer
        .write_metadata(&Metadata {
            name: "run_stats".into(),
            metadata: stats,
        })
        .map_err(|source| NativeRecordingWriterError::WriteMetadata {
            name: "run_stats",
            source,
        })?;
    let completed_at = wallclock_ns()?;
    writer
        .attach(&Attachment {
            log_time: completed_at,
            create_time: completed_at,
            name: "completion.pcapmsg".into(),
            media_type: "application/x-flatbuffers".into(),
            data: Cow::Owned(encode_session_finished(
                lock_shared(shared).events_written,
                started.elapsed().as_secs_f64(),
                completion_error,
            )),
        })
        .map_err(|source| NativeRecordingWriterError::WriteAttachment {
            name: "completion.pcapmsg".to_owned(),
            source,
        })?;
    Ok(())
}

fn run_statistics(
    shared: &Arc<SharedRecording>,
    rates: &rates::DerivedRates,
    sensor_width: u32,
    sensor_height: u32,
) -> BTreeMap<String, String> {
    let state = lock_shared(shared);
    let events_total = state.events_written;
    let triggers_total = state.triggers_written;
    let mut metadata = BTreeMap::new();
    metadata.insert("events_total".into(), events_total.to_string());
    metadata.insert("triggers_total".into(), triggers_total.to_string());
    metadata.insert("sensor_width".into(), sensor_width.to_string());
    metadata.insert("sensor_height".into(), sensor_height.to_string());
    rates.append_metadata(&mut metadata);
    metadata
}

fn bench_metadata(
    geometry: SensorGeometry,
    source: RecordingSource,
    started_at_ns: u64,
    started_at_utc: &str,
    context: &RecordingContext,
) -> BTreeMap<String, String> {
    let source_kind = match source {
        RecordingSource::Camera => "camera",
        RecordingSource::Synthetic => "synthetic",
    };
    let mut metadata = BTreeMap::new();
    metadata.insert("schema_version".into(), "1".into());
    metadata.insert("capture_id".into(), format!("bench-{started_at_ns}"));
    metadata.insert("started_at_utc".into(), started_at_utc.into());
    metadata.insert("source_kind".into(), source_kind.into());
    metadata.insert("sensor_width".into(), geometry.width().to_string());
    metadata.insert("sensor_height".into(), geometry.height().to_string());
    metadata.insert("sensor_time_unit".into(), "microseconds".into());
    metadata.insert("sensor_time_domain".into(), "sensor_clock".into());
    metadata.insert(
        "research_trial".into(),
        if context.intent == RecordingIntent::ResearchDeclared {
            "True"
        } else {
            "False"
        }
        .into(),
    );
    metadata.insert(
        "calibration".into(),
        context.calibration_status.as_str().into(),
    );
    metadata.insert(
        "skin_sample".into(),
        match &context.skin_sample {
            ContextValue::Known(value) => value.clone(),
            value => value.state_name().into(),
        },
    );
    metadata.insert("loading_mode".into(), context.loading_mode.as_str().into());
    metadata.insert(
        "drift_rate_setting".into(),
        declared_quantity_setting(&context.drift_rate),
    );
    metadata.insert(
        "contact_force_setting".into(),
        declared_quantity_setting(&context.contact_force),
    );
    metadata.insert(
        "contact_timing_setting".into(),
        declared_quantity_setting(&context.contact_timing),
    );
    metadata.insert("contrast_threshold_setting".into(), "unknown".into());
    metadata.insert("biases".into(), "unknown".into());
    metadata
}

fn declared_quantity_setting(quantity: &ContextValue<ContextQuantity>) -> String {
    let ContextValue::Known(quantity) = quantity else {
        return quantity.state_name().into();
    };
    let value = format!("{:?}", quantity.value);
    let value = match value.split_once('e') {
        Some((mantissa, exponent)) => match exponent.parse::<i32>() {
            Ok(exponent) => format!("{mantissa}e{exponent:+03}"),
            Err(_) => value,
        },
        None => value,
    };
    format!("{value} {}", quantity.unit.as_str())
}

fn encode_session_ready(
    device: &NativeDeviceInfo,
    geometry: SensorGeometry,
    source: RecordingSource,
) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let name = builder.create_string(&device.name);
    let serial = builder.create_string(&device.serial);
    let device = wire::Device::create(
        &mut builder,
        &wire::DeviceArgs {
            name: Some(name),
            serial: Some(serial),
            width: geometry.width(),
            height: geometry.height(),
            error: None,
        },
    );
    let source = match source {
        RecordingSource::Camera => wire::Source::Camera,
        RecordingSource::Synthetic => wire::Source::Synthetic,
    };
    let ready = wire::SessionReady::create(
        &mut builder,
        &wire::SessionReadyArgs {
            source: source.into(),
            device: Some(device),
            sensor_clock_us: 0,
        },
    );
    let envelope = wire::Envelope::create(
        &mut builder,
        &wire::EnvelopeArgs {
            version: 1,
            payload_type: wire::Payload::SessionReady,
            payload: Some(ready.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    builder.finished_data().to_vec()
}

fn encode_session_finished(
    total_events: u64,
    elapsed_seconds: f64,
    error: Option<&str>,
) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let error = error.map(|message| builder.create_string(&bounded_text(message, MAX_TEXT_BYTES)));
    let finished = wire::SessionFinished::create(
        &mut builder,
        &wire::SessionFinishedArgs {
            total_events,
            elapsed_seconds,
            error,
        },
    );
    let envelope = wire::Envelope::create(
        &mut builder,
        &wire::EnvelopeArgs {
            version: 1,
            payload_type: wire::Payload::SessionFinished,
            payload: Some(finished.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    builder.finished_data().to_vec()
}

fn validate_device(device: &NativeDeviceInfo) -> Result<SensorGeometry, NativeRecordingError> {
    if device.name.is_empty() {
        return Err(NativeRecordingError::DeviceNameEmpty);
    }
    if device.name.len() > MAX_TEXT_BYTES || device.serial.len() > MAX_TEXT_BYTES {
        return Err(NativeRecordingError::DeviceIdentityTooLong);
    }
    device
        .sensor_geometry()
        .map_err(NativeRecordingError::DeviceGeometry)
}

fn batch_retained_bytes(batch: &NativeBatch) -> usize {
    batch
        .retained_bytes()
        .saturating_add(2 * size_of::<usize>())
}

fn update_bytes_written(shared: &Arc<SharedRecording>, file: &File) -> io::Result<()> {
    let bytes = file.metadata()?.len();
    lock_shared(shared).bytes_written = bytes;
    Ok(())
}

fn collect_cleanup_results(
    flush: io::Result<()>,
    sync: io::Result<()>,
    stats: io::Result<()>,
) -> NativeRecordingFinalizationCleanup {
    NativeRecordingFinalizationCleanup {
        flush_error: flush.err().map(|error| error.to_string()),
        sync_error: sync.err().map(|error| error.to_string()),
        stats_error: stats.err().map(|error| error.to_string()),
    }
}

fn flush_sync_stats(
    file: &mut File,
    stats_file: &File,
    shared: &Arc<SharedRecording>,
) -> NativeRecordingFinalizationCleanup {
    let flush = file.flush();
    let sync = file.sync_all();
    let stats = update_bytes_written(shared, stats_file);
    collect_cleanup_results(flush, sync, stats)
}

fn finalization_failure(
    shared: &Arc<SharedRecording>,
    primary: String,
    cleanup: NativeRecordingFinalizationCleanup,
) -> WriterFailure {
    let existing = lock_shared(shared).error().map(str::to_owned);
    let primary = match existing {
        Some(existing) if !primary.contains(&existing) => format!("{existing}; {primary}"),
        _ => primary,
    };
    let detail = cleanup.to_string();
    if detail.is_empty() {
        let latched = set_failure(shared, primary);
        return WriterFailure::new(latched);
    }
    let combined = format!("{primary}; {detail}");
    let latched = set_failure(shared, combined.clone());
    let message = if latched.contains(&detail) {
        latched
    } else {
        combined
    };
    WriterFailure::finalization(message, cleanup)
}

fn release_batch(shared: &Arc<SharedRecording>, retained_bytes: usize) {
    let mut state = lock_shared(shared);
    state.queue_bytes = state.queue_bytes.saturating_sub(retained_bytes);
    state.queue_batches = state.queue_batches.saturating_sub(1);
}

fn next_item(shared: &Arc<SharedRecording>) -> Option<QueuedWriterItem> {
    let mut state = lock_shared(shared);
    loop {
        if let Some(item) = state.pending.pop_front() {
            return Some(item);
        }
        if !state.lifecycle.is_recording() || state.error().is_some() {
            return None;
        }
        state = match shared.changed.wait(state) {
            Ok(state) => state,
            Err(poisoned) => {
                shared.poisoned.store(true, Ordering::SeqCst);
                let mut state = poisoned.into_inner();
                state.lifecycle.fail(
                    FailureOrigin::Writer,
                    NativeRecordingFailureKind::Writer,
                    "native recording state lock was poisoned".to_owned(),
                );
                return None;
            }
        };
    }
}

fn discard_queued_batches(shared: &Arc<SharedRecording>) {
    let mut state = lock_shared(shared);
    while let Some(queued) = state.pending.pop_front() {
        state.queue_bytes = state.queue_bytes.saturating_sub(queued.owned_bytes);
        state.queue_batches = state.queue_batches.saturating_sub(1);
    }
}

fn piezo_retained_bytes(batch: &PiezoBatch) -> usize {
    batch
        .retained_bytes()
        .saturating_add(2 * size_of::<usize>())
}

fn validate_piezo_batch(
    batch: &PiezoBatch,
    previous_device_us: Option<u64>,
    previous_host_mono_ns: Option<u64>,
) -> Result<(), NativeRecordingWriterError> {
    let mut last_device_us = previous_device_us;
    let mut last_host_mono_ns = previous_host_mono_ns;
    for sample in &batch.samples {
        if last_device_us.is_some_and(|previous| sample.device_us < previous) {
            return Err(NativeRecordingWriterError::PiezoDeviceTimestampsRegress);
        }
        if last_host_mono_ns.is_some_and(|previous| sample.host_mono_ns < previous) {
            return Err(NativeRecordingWriterError::PiezoHostTimestampsRegress);
        }
        last_device_us = Some(sample.device_us);
        last_host_mono_ns = Some(sample.host_mono_ns);
    }
    Ok(())
}

fn write_piezo(
    writer: &mut McapWriter<File>,
    channel_id: u16,
    batch: &PiezoBatch,
    scratch: &mut Vec<u8>,
    sequence: &mut u32,
    shared: &Arc<SharedRecording>,
) -> Result<(), NativeRecordingWriterError> {
    let payload = encode_piezo_batch(batch)
        .map_err(|source| NativeRecordingWriterError::PiezoEncode { source })?;
    scratch.clear();
    scratch.extend_from_slice(&payload);
    write_message(writer, channel_id, scratch, sequence)?;
    let count = u64::try_from(batch.samples.len()).map_err(|source| {
        NativeRecordingWriterError::CountConversion {
            context: "piezo sample count",
            source,
        }
    })?;
    let mut state = lock_shared(shared);
    state.piezo_samples_written = state.piezo_samples_written.checked_add(count).ok_or(
        NativeRecordingWriterError::PublishedCounterOverflow {
            counter: "written piezo sample count",
        },
    )?;
    Ok(())
}

fn set_failure(shared: &Arc<SharedRecording>, error: String) -> String {
    set_failure_from(
        shared,
        error,
        FailureOrigin::Writer,
        NativeRecordingFailureKind::Writer,
    )
}

fn set_incomplete(shared: &Arc<SharedRecording>, error: String) -> String {
    set_failure_from(
        shared,
        error,
        FailureOrigin::MarkedIncomplete,
        NativeRecordingFailureKind::State,
    )
}

fn set_failure_from(
    shared: &Arc<SharedRecording>,
    error: String,
    origin: FailureOrigin,
    kind: NativeRecordingFailureKind,
) -> String {
    let mut state = lock_shared(shared);
    state
        .lifecycle
        .fail(origin, kind, bounded_text(&error, MAX_TEXT_BYTES));
    shared.changed.notify_all();
    let error = match state.error() {
        Some(error) => error.to_owned(),
        None => "native recorder failed".to_owned(),
    };
    drop(state);
    (shared.status_changed)();
    error
}

fn lock_shared(shared: &Arc<SharedRecording>) -> MutexGuard<'_, SharedState> {
    match shared.state.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            shared.poisoned.store(true, Ordering::SeqCst);
            poisoned.into_inner()
        }
    }
}

fn wallclock_ns() -> Result<u64, NativeRecordingWriterError> {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|source| NativeRecordingWriterError::SystemClock { source })?;
    u64::try_from(elapsed.as_nanos())
        .map_err(|source| NativeRecordingWriterError::WallClockRange { source })
}

fn output_parent(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

fn bounded_text(value: &str, limit: usize) -> String {
    if value.len() <= limit {
        return value.to_string();
    }
    let mut end = limit;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    match value.get(..end) {
        Some(prefix) => prefix.to_string(),
        None => value.to_string(),
    }
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else {
        "unknown panic payload".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);

    fn test_error(message: impl Into<String>) -> Box<dyn std::error::Error> {
        let message: String = message.into();
        message.into()
    }

    fn required<T>(
        value: Option<T>,
        context: &str,
    ) -> Result<T, Box<dyn std::error::Error>> {
        match value {
            Some(value) => Ok(value),
            None => Err(test_error(format!("missing {context}"))),
        }
    }

    fn byte_slice(
        bytes: &[u8],
        range: std::ops::Range<usize>,
        context: &str,
    ) -> Result<&[u8], Box<dyn std::error::Error>> {
        bytes
            .get(range)
            .ok_or_else(|| test_error(format!("missing {context} bytes")))
    }

    fn byte_at(
        bytes: &[u8],
        offset: usize,
        context: &str,
    ) -> Result<u8, Box<dyn std::error::Error>> {
        bytes
            .get(offset)
            .copied()
            .ok_or_else(|| test_error(format!("missing {context} byte at offset {offset}")))
    }

    fn le_u16(
        bytes: &[u8],
        offset: usize,
        context: &str,
    ) -> Result<u16, Box<dyn std::error::Error>> {
        let end = offset
            .checked_add(2)
            .ok_or_else(|| test_error(format!("{context} offset overflow")))?;
        let raw: [u8; 2] = byte_slice(bytes, offset..end, context)?.try_into()?;
        Ok(u16::from_le_bytes(raw))
    }

    fn le_u32(
        bytes: &[u8],
        offset: usize,
        context: &str,
    ) -> Result<u32, Box<dyn std::error::Error>> {
        let end = offset
            .checked_add(4)
            .ok_or_else(|| test_error(format!("{context} offset overflow")))?;
        let raw: [u8; 4] = byte_slice(bytes, offset..end, context)?.try_into()?;
        Ok(u32::from_le_bytes(raw))
    }

    fn le_u64(
        bytes: &[u8],
        offset: usize,
        context: &str,
    ) -> Result<u64, Box<dyn std::error::Error>> {
        let end = offset
            .checked_add(8)
            .ok_or_else(|| test_error(format!("{context} offset overflow")))?;
        let raw: [u8; 8] = byte_slice(bytes, offset..end, context)?.try_into()?;
        Ok(u64::from_le_bytes(raw))
    }

    fn first_trigger(batch: &NativeBatch) -> Result<NativeTrigger, Box<dyn std::error::Error>> {
        match batch.triggers.first() {
            Some(trigger) => Ok(*trigger),
            None => Err(test_error("burst batch is missing its trigger")),
        }
    }

    #[test]
    fn device_geometry_policy_preserves_uint16_speckle_bounds()
        -> Result<(), Box<dyn std::error::Error>>
    {
        let valid = NativeDeviceInfo {
            name: "device".into(),
            serial: "serial".into(),
            width: 65_535,
            height: 1,
        };
        assert_eq!(
            validate_device(&valid)?,
            SensorGeometry::new_bounded(65_535, 1, native_stream_types::UINT16_SENSOR_BOUNDS)?
        );
        for (width, height) in [(0, 1), (1, 0), (65_536, 1), (1, 65_536)] {
            let invalid = NativeDeviceInfo {
                width,
                height,
                ..valid.clone()
            };
            let error = match validate_device(&invalid) {
                Ok(geometry) => {
                    return Err(test_error(format!(
                        "{width}x{height} unexpectedly produced {geometry:?}"
                    )));
                }
                Err(error) => error,
            };
            assert!(
                matches!(&error, NativeRecordingError::DeviceGeometry(_)),
                "unexpected device error for {width}x{height}: {error:?}"
            );
        }
        Ok(())
    }

    struct RecordingFixture(PathBuf);

    impl RecordingFixture {
        fn new() -> Result<Self, Box<dyn std::error::Error>> {
            let path = std::env::temp_dir().join(format!(
                "native-recorder-byte-queue-{}-{}-{}",
                std::process::id(),
                wallclock_ns()?,
                NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed),
            ));
            fs::create_dir(&path)?;
            Ok(Self(path))
        }

        fn start(&self) -> Result<NativeRecorder, Box<dyn std::error::Error>> {
            let recorder = NativeRecorder::start(
                &self.0.join("synthetic-burst.mcap"),
                &NativeDeviceInfo {
                    name: "synthetic-byte-queue-fixture".into(),
                    serial: "native-recorder-regression".into(),
                    width: 640,
                    height: 480,
                },
                Some(&NativeRecordingConfiguration {
                    attachments: Vec::new(),
                    metadata: vec![(SOURCE_KIND_METADATA_KEY.into(), "synthetic".into())],
                }),
            )?;
            Ok(recorder)
        }
    }

    impl Drop for RecordingFixture {
        fn drop(&mut self) {
            if let Err(error) = fs::remove_dir_all(&self.0) {
                eprintln!(
                    "cannot remove native recording fixture {}: {error}",
                    self.0.display()
                );
            }
        }
    }

    fn event(index: u64) -> NativeEvent {
        NativeEvent {
            t_us: 1_000_000 + index * 2,
            x: (index % 640) as u16,
            y: (index / 640 % 480) as u16,
            on: index % 2 == 0,
        }
    }

    fn burst_batch(start: u64, count: usize, trigger_id: u8) -> Arc<NativeBatch> {
        let end = start + count as u64;
        let trigger = NativeTrigger {
            t_us: event(end - 1).t_us + 1,
            id: trigger_id,
            rising: trigger_id % 2 == 0,
        };
        Arc::new(NativeBatch {
            events: (start..end).map(event).collect(),
            triggers: vec![trigger],
            sensor_clock_us: trigger.t_us,
            received_at: Instant::now(),
            health: None,
        })
    }

    fn assert_readback(
        path: &Path,
        expected_events: u64,
        expected_triggers: &[NativeTrigger],
    ) -> Result<(), Box<dyn std::error::Error>> {
        let data = fs::read(path)?;
        required(mcap::read::Summary::read(&data)?, "real MCAP summary")?;
        let mut event_count = 0u64;
        let mut trigger_count = 0usize;
        for message in mcap::MessageStream::new(&data)? {
            let message = message?;
            let payload = message.data.as_ref();
            match RecordingTopic::from_topic(&message.channel.topic) {
                Some(RecordingTopic::Events) => {
                    assert_eq!(byte_slice(payload, 0..4, "EVB1 magic")?, b"EVB1");
                    let count = le_u32(payload, 4, "EVB1 count")? as usize;
                    let base = le_u64(payload, 8, "EVB1 base timestamp")?;
                    assert_eq!(payload.len(), 16 + count * 10);
                    let records = byte_slice(payload, 16..payload.len(), "EVB1 records")?;
                    for record in records.as_chunks::<10>().0 {
                        let actual = NativeEvent {
                            t_us: base + u64::from(le_u32(record, 0, "EVB1 event delta")?),
                            x: le_u16(record, 4, "EVB1 event x")?,
                            y: le_u16(record, 6, "EVB1 event y")?,
                            on: byte_at(record, 8, "EVB1 event polarity")? == 1,
                        };
                        assert_eq!(byte_at(record, 9, "EVB1 event reserved")?, 0);
                        assert_eq!(actual, event(event_count));
                        event_count += 1;
                    }
                }
                Some(RecordingTopic::Triggers) => {
                    assert_eq!(byte_slice(payload, 0..4, "TRG1 magic")?, b"TRG1");
                    let count = le_u32(payload, 4, "TRG1 count")? as usize;
                    assert_eq!(payload.len(), 8 + count * 10);
                    let records = byte_slice(payload, 8..payload.len(), "TRG1 records")?;
                    for record in records.as_chunks::<10>().0 {
                        let actual = NativeTrigger {
                            t_us: le_u64(record, 0, "TRG1 trigger timestamp")?,
                            id: byte_at(record, 8, "TRG1 trigger id")?,
                            rising: byte_at(record, 9, "TRG1 trigger rising")? == 1,
                        };
                        assert_eq!(Some(actual), expected_triggers.get(trigger_count).copied());
                        trigger_count += 1;
                    }
                }
                Some(RecordingTopic::Rates) => {
                    assert_eq!(byte_slice(payload, 0..4, "RTE1 magic")?, b"RTE1");
                    let count = le_u32(payload, 4, "RTE1 count")? as usize;
                    assert!((1..=rates::MAX_ROWS).contains(&count));
                    assert_eq!(payload.len(), 8 + count * rates::ROW_BYTES);
                }
                Some(other) => {
                    return Err(test_error(format!(
                        "unexpected native recording channel {}",
                        other.topic()
                    )));
                }
                None => {
                    return Err(test_error(format!(
                        "unexpected native recording channel {}",
                        message.channel.topic
                    )));
                }
            }
        }
        assert_eq!(event_count, expected_events);
        assert_eq!(trigger_count, expected_triggers.len());
        Ok(())
    }

    #[test]
    fn recording_topic_registry_matches_the_mcap_contract_in_order()
        -> Result<(), Box<dyn std::error::Error>>
    {
        use native_stream_types::mcap_contract::CHANNELS;
        assert_eq!(RecordingTopic::ALL.len(), CHANNELS.len());
        for (topic, spec) in RecordingTopic::ALL.iter().zip(CHANNELS.iter()) {
            assert_eq!(topic.topic(), spec.topic);
            assert_eq!(topic.schema_name(), spec.schema_name);
            assert_eq!(topic.schema(), spec.schema);
            assert_eq!(RecordingTopic::from_topic(spec.topic), Some(*topic));
        }
        assert_eq!(
            RecordingTopic::from_topic(RecordingTopic::Piezo.topic()),
            Some(RecordingTopic::Piezo)
        );
        assert_eq!(RecordingTopic::from_topic("/piezo/unknown"), None);
        assert_eq!(RecordingTopic::from_topic(""), None);
        let distinct_topics: std::collections::BTreeSet<_> = RecordingTopic::ALL
            .iter()
            .map(|topic| topic.topic())
            .collect();
        assert_eq!(distinct_topics.len(), RecordingTopic::ALL.len());
        Ok(())
    }

    #[test]
    fn directory_sync_failure_preserves_final_file_bytes_and_written_counts()
        -> Result<(), Box<dyn std::error::Error>>
    {
        let fixture = RecordingFixture::new()?;
        let original_directory = fixture.0.join("active");
        let relocated_directory = fixture.0.join("relocated");
        fs::create_dir(&original_directory)?;
        let path = original_directory.join("synthetic.mcap");
        let mut recorder = NativeRecorder::start(
            &path,
            &NativeDeviceInfo {
                name: "synthetic-directory-sync-fixture".into(),
                serial: "directory-sync-regression".into(),
                width: 640,
                height: 480,
            },
            Some(&NativeRecordingConfiguration {
                attachments: Vec::new(),
                metadata: vec![(SOURCE_KIND_METADATA_KEY.into(), "synthetic".into())],
            }),
        )?;
        let batch = burst_batch(0, 1000, 5);
        let triggers = batch.triggers.clone();
        recorder.submit(batch)?;
        fs::rename(&original_directory, &relocated_directory)?;

        let finalization = recorder.finalize();
        let error = match finalization.result {
            Ok(receipt) => {
                return Err(test_error(format!(
                    "directory sync failure unexpectedly finalized: {receipt:?}"
                )));
            }
            Err(error) => error,
        };
        let NativeRecordingFinalizeError::WriterFailed { message, source } = &error else {
            return Err(test_error(format!(
                "expected writer failure for directory sync, got {error:?}"
            )));
        };
        assert!(message.contains("cannot open recording directory"));
        assert!(
            matches!(
                source.as_ref(),
                NativeRecordingWriterError::OpenDirectory { .. }
            ),
            "unexpected writer error {source:?}"
        );
        let failure = error.to_string();
        assert!(failure.contains("cannot open recording directory"));
        let relocated_path = relocated_directory.join("synthetic.mcap");
        let actual_bytes = fs::metadata(&relocated_path)?.len();
        assert!(actual_bytes > 0);
        assert_eq!(finalization.stats.phase, NativeRecordingPhase::Failed);
        assert_eq!(finalization.stats.bytes_written, actual_bytes);
        assert_eq!(finalization.stats.events_written, 1000);
        assert_eq!(finalization.stats.triggers_written, 1);
        assert_eq!(finalization.stats.queue_bytes, 0);
        assert_eq!(finalization.stats.error.as_deref(), Some(failure.as_str()));
        assert_readback(&relocated_path, 1000, &triggers)?;
        Ok(())
    }

    #[test]
    fn failed_start_cleanup_removes_markers_and_allows_retry_at_same_path()
        -> Result<(), Box<dyn std::error::Error>>
    {
        let fixture = RecordingFixture::new()?;
        let path = fixture.0.join("failed-start-retry.mcap");
        fs::write(&path, b"partial failed start")?;
        completion_marker::begin_after_exclusive_create(&path)?;
        let marker = completion_marker::marker_path(&path);
        let mut recovery_name = marker.as_os_str().to_owned();
        recovery_name.push(".recovery");
        let recovery = PathBuf::from(recovery_name);
        fs::hard_link(&marker, &recovery)?;

        remove_failed_start(&path)?;

        assert!(!path.exists());
        assert!(!marker.exists());
        assert!(!recovery.exists());

        let recorder = NativeRecorder::start(
            &path,
            &NativeDeviceInfo {
                name: "synthetic-retry-fixture".into(),
                serial: "native-recorder-retry".into(),
                width: 8,
                height: 8,
            },
            Some(&NativeRecordingConfiguration {
                attachments: Vec::new(),
                metadata: vec![(SOURCE_KIND_METADATA_KEY.into(), "synthetic".into())],
            }),
        )?;
        let receipt = recorder.finish()?;
        assert_eq!(receipt.events_written, 0);
        assert!(path.is_file());
        assert!(!marker.exists());
        assert!(!recovery.exists());
        Ok(())
    }

    #[test]
    fn byte_bounded_queue_accepts_a_256_batch_burst_and_writes_every_field()
        -> Result<(), Box<dyn std::error::Error>>
    {
        let fixture = RecordingFixture::new()?;
        let recorder = fixture.start()?;
        let shared = Arc::clone(&recorder.shared);
        let mut state = lock_shared(&shared);
        let mut triggers = Vec::new();
        let capacity = state.pending.capacity();
        for index in 0..256 {
            let batch = burst_batch(index, 1, (index % 128) as u8);
            let trigger = first_trigger(&batch)?;
            triggers.push(trigger);
            state.admit_batch(batch)?;
        }
        let peak = state.snapshot();
        assert_eq!(peak.queue_high_water_batches, 256);
        assert_eq!(state.pending.capacity(), capacity);
        assert!(peak.retained_bytes <= peak.retained_limit_bytes);
        drop(state);
        let receipt = recorder.finish()?;
        assert_eq!(receipt.events_written, 256);
        assert_eq!(receipt.triggers_written, 256);
        assert_eq!(lock_shared(&shared).queue_bytes, 0);
        assert_readback(&fixture.0.join("synthetic-burst.mcap"), 256, &triggers)?;
        println!(
            "NATIVE_TINY_BURST batches=256 high_water_bytes={} retained_bytes={} limit_bytes={} output_bytes={}",
            peak.queue_high_water_bytes,
            peak.retained_bytes,
            peak.retained_limit_bytes,
            receipt.bytes_written
        );
        Ok(())
    }

    #[test]
    fn mixed_tiny_and_large_batches_round_trip_a_million_events_with_bounded_memory()
        -> Result<(), Box<dyn std::error::Error>>
    {
        let fixture = RecordingFixture::new()?;
        let mut recorder = fixture.start()?;
        let shared = Arc::clone(&recorder.shared);
        let started = Instant::now();
        let mut event_count = 0u64;
        let mut triggers = Vec::new();
        for (index, count) in std::iter::repeat_n(1, 256)
            .chain(std::iter::repeat_n(MAX_NATIVE_BATCH_EVENTS, 5))
            .enumerate()
        {
            let batch = burst_batch(event_count, count, (index % 128) as u8);
            let trigger = first_trigger(&batch)?;
            triggers.push(trigger);
            event_count += count as u64;
            recorder.submit(batch)?;
            let state = recorder.stats();
            assert!(state.retained_bytes <= state.retained_limit_bytes);
        }
        let admission_ms = started.elapsed().as_secs_f64() * 1000.0;
        let receipt = recorder.finish()?;
        let elapsed = started.elapsed();
        let stats = lock_shared(&shared).snapshot();
        assert_eq!(receipt.events_written, event_count);
        assert_eq!(receipt.triggers_written, triggers.len() as u64);
        assert_eq!(stats.phase, NativeRecordingPhase::Completed);
        assert_eq!(stats.queue_bytes, 0);
        assert!(stats.error.is_none());
        assert_readback(
            &fixture.0.join("synthetic-burst.mcap"),
            event_count,
            &triggers,
        )?;
        println!(
            "NATIVE_MIXED_BURST events={event_count} triggers={} admission_ms={admission_ms:.3} finalize_elapsed_ms={:.3} events_per_second={:.0} high_water_bytes={} high_water_batches={} queue_storage_bytes={} output_bytes={}",
            triggers.len(),
            elapsed.as_secs_f64() * 1000.0,
            event_count as f64 / elapsed.as_secs_f64(),
            stats.queue_high_water_bytes,
            stats.queue_high_water_batches,
            stats.queue_storage_bytes,
            receipt.bytes_written
        );
        Ok(())
    }

    #[test]
    fn exhausted_byte_budget_is_sticky_drains_admitted_data_and_never_completes_successfully()
        -> Result<(), Box<dyn std::error::Error>>
    {
        let fixture = RecordingFixture::new()?;
        let recorder = fixture.start()?;
        let shared = Arc::clone(&recorder.shared);
        let mut state = lock_shared(&shared);
        let capacity = state.pending.capacity();
        let mut event_count = 0u64;
        let mut triggers = Vec::new();
        let failure = loop {
            let batch = burst_batch(event_count, 4096, (triggers.len() % 128) as u8);
            let trigger = first_trigger(&batch)?;
            match state.admit_batch(batch) {
                Ok(()) => {
                    event_count += 4096;
                    triggers.push(trigger);
                }
                Err(error) => break error,
            }
        };
        assert!(
            matches!(&failure, NativeRecordingError::Admission { .. }),
            "unexpected admission error {failure:?}"
        );
        let failure_message = failure.to_string();
        assert!(failure_message.contains("overflow"));
        assert!(state.queue_batches > 64);
        assert_eq!(state.pending.capacity(), capacity);
        assert_eq!(state.phase(), NativeRecordingPhase::Failed);
        assert!(state.snapshot().retained_bytes <= MAX_NATIVE_RECORDING_BYTES);
        let repeated = match state.admit_batch(burst_batch(event_count, 1, 0)) {
            Ok(()) => return Err(test_error("sticky admission failure was not preserved")),
            Err(error) => error,
        };
        assert!(
            matches!(&repeated, NativeRecordingError::Admission { .. }),
            "unexpected repeated admission error {repeated:?}"
        );
        assert_eq!(repeated.to_string(), failure_message);
        drop(state);
        let finish_error = match recorder.finish() {
            Ok(receipt) => {
                return Err(test_error(format!(
                    "failed recording unexpectedly finished: {receipt:?}"
                )));
            }
            Err(error) => error,
        };
        assert!(
            matches!(&finish_error, NativeRecordingFinalizeError::Failed { .. }),
            "unexpected finalize error {finish_error:?}"
        );
        assert_eq!(finish_error.to_string(), failure_message);
        let state = lock_shared(&shared);
        assert_eq!(state.phase(), NativeRecordingPhase::Failed);
        assert_eq!(state.events_written, event_count);
        assert_eq!(state.queue_batches, 0);
        assert_eq!(state.queue_bytes, 0);
        assert_eq!(state.error(), Some(failure_message.as_str()));
        assert_readback(
            &fixture.0.join("synthetic-burst.mcap"),
            event_count,
            &triggers,
        )?;
        Ok(())
    }

    #[test]
    fn large_payload_batches_charge_owned_buffer_bytes_and_enforce_queue_budget()
        -> Result<(), Box<dyn std::error::Error>>
    {
        let fixture = RecordingFixture::new()?;
        let recorder = fixture.start()?;
        let shared = Arc::clone(&recorder.shared);
        let mut state = lock_shared(&shared);
        assert_eq!(
            state.queue_storage_bytes,
            state.pending.capacity() * size_of::<QueuedWriterItem>()
        );
        let batch = burst_batch(0, MAX_NATIVE_BATCH_EVENTS, 1);
        let expected_batch_bytes = batch.retained_bytes() + 2 * size_of::<usize>();
        let trigger = first_trigger(&batch)?;
        assert!(expected_batch_bytes > 2 * 1024 * 1024);
        state.admit_batch(batch)?;
        assert_eq!(state.queue_bytes, expected_batch_bytes);
        assert_eq!(state.queue_high_water_bytes, expected_batch_bytes);
        assert_eq!(state.pending.len(), 1);
        let peak = state.snapshot();
        assert!(peak.retained_bytes <= peak.retained_limit_bytes);
        let remaining = state.queue_capacity_bytes - state.queue_bytes;
        let next_event = event(MAX_NATIVE_BATCH_EVENTS as u64);
        let mut events = Vec::with_capacity(remaining / size_of::<NativeEvent>() + 1);
        events.push(next_event);
        let oversized = Arc::new(NativeBatch {
            events,
            triggers: Vec::new(),
            sensor_clock_us: next_event.t_us,
            received_at: Instant::now(),
            health: None,
        });
        let failure = match state.admit_batch(oversized) {
            Ok(()) => return Err(test_error("oversized batch was unexpectedly admitted")),
            Err(error) => error,
        };
        assert!(
            matches!(&failure, NativeRecordingError::Admission { .. }),
            "unexpected oversized admission error {failure:?}"
        );
        let failure_message = failure.to_string();
        assert!(failure_message.contains("overflow"), "{failure_message}");
        assert!(failure_message.contains("bytes"), "{failure_message}");
        assert_eq!(failure.kind(), NativeRecordingFailureKind::Admission);
        assert_eq!(state.phase(), NativeRecordingPhase::Failed);
        assert!(state.snapshot().retained_bytes <= MAX_NATIVE_RECORDING_BYTES);
        drop(state);
        let finalization = recorder.finalize();
        let finalize_error = match finalization.result {
            Ok(receipt) => {
                return Err(test_error(format!(
                    "oversized admission unexpectedly finalized: {receipt:?}"
                )));
            }
            Err(error) => error,
        };
        assert!(
            matches!(&finalize_error, NativeRecordingFinalizeError::Failed { .. }),
            "unexpected finalize error {finalize_error:?}"
        );
        assert_eq!(finalize_error.to_string(), failure_message);
        assert_eq!(
            finalization.stats.events_written,
            MAX_NATIVE_BATCH_EVENTS as u64
        );
        assert_eq!(finalization.stats.queue_bytes, 0);
        assert_readback(
            &fixture.0.join("synthetic-burst.mcap"),
            MAX_NATIVE_BATCH_EVENTS as u64,
            &[trigger],
        )?;
        Ok(())
    }

    #[test]
    fn marked_incomplete_finalization_preserves_the_lifecycle_condition()
        -> Result<(), Box<dyn std::error::Error>>
    {
        let fixture = RecordingFixture::new()?;
        let mut recorder = fixture.start()?;
        recorder.mark_incomplete("operator cancelled acquisition".into());
        let finalization = recorder.finalize();
        let error = match finalization.result {
            Ok(receipt) => {
                return Err(test_error(format!(
                    "incomplete finalization unexpectedly succeeded: {receipt:?}"
                )));
            }
            Err(error) => error,
        };
        let NativeRecordingFinalizeError::Incomplete { reason } = &error else {
            return Err(test_error(format!(
                "expected incomplete finalization, got {error}"
            )));
        };
        assert_eq!(reason, "operator cancelled acquisition");
        assert_eq!(error.to_string(), "operator cancelled acquisition");
        assert_eq!(finalization.stats.phase, NativeRecordingPhase::Failed);
        assert_eq!(
            finalization.stats.error.as_deref(),
            Some("operator cancelled acquisition")
        );
        Ok(())
    }

    #[test]
    fn asynchronous_failure_notifies_without_a_later_submission_or_finish()
        -> Result<(), Box<dyn std::error::Error>>
    {
        let fixture = RecordingFixture::new()?;
        let (sender, receiver) = std::sync::mpsc::sync_channel(8);
        let mut recorder = NativeRecorder::start_with_notifications(
            &fixture.0.join("invalid-synthetic.mcap"),
            &NativeDeviceInfo {
                name: "synthetic-notification-fixture".into(),
                serial: "no-camera".into(),
                width: 8,
                height: 8,
            },
            Some(&NativeRecordingConfiguration {
                metadata: vec![(SOURCE_KIND_METADATA_KEY.into(), "synthetic".into())],
                attachments: Vec::new(),
            }),
            8 * 1024 * 1024,
            Arc::new(move || {
                let send_result = sender.try_send(());
                if let Err(error) = send_result {
                    eprintln!("test notification channel unavailable: {error}");
                }
            }),
        )?;
        let initial = recorder.stats();
        assert_eq!(initial.external_reserve_bytes, 8 * 1024 * 1024);
        assert!(initial.writer_indexes_accounted);
        assert!(initial.retained_bytes <= initial.retained_limit_bytes);
        while receiver.try_recv().is_ok() {}
        recorder.submit(Arc::new(NativeBatch {
            events: vec![NativeEvent {
                t_us: 1,
                x: 8,
                y: 0,
                on: true,
            }],
            triggers: Vec::new(),
            sensor_clock_us: 1,
            received_at: Instant::now(),
            health: None,
        }))?;
        match receiver.recv_timeout(Duration::from_secs(5)) {
            Ok(()) => {}
            Err(error) => {
                return Err(test_error(format!(
                    "writer failure notification without a later command: {error}"
                )));
            }
        }
        let failed = recorder.stats();
        assert_eq!(failed.phase, NativeRecordingPhase::Failed);
        let Some(error) = failed.error.as_deref() else {
            return Err(test_error(format!(
                "writer failure was not recorded: {failed:?}"
            )));
        };
        assert!(error.contains("exceeds device geometry"));
        let finalization = recorder.finalize();
        assert!(
            matches!(
                &finalization.result,
                Err(NativeRecordingFinalizeError::Failed { .. })
            ),
            "unexpected finalize result {:?}",
            finalization.result
        );
        Ok(())
    }

    #[test]
    fn writer_status_notifications_follow_progress_cadence_not_each_batch()
        -> Result<(), Box<dyn std::error::Error>>
    {
        let fixture = RecordingFixture::new()?;
        let notifications = Arc::new(AtomicU64::new(0));
        let counter = Arc::clone(&notifications);
        let mut recorder = NativeRecorder::start_with_notifications(
            &fixture.0.join("status-cadence.mcap"),
            &NativeDeviceInfo {
                name: "synthetic-status-cadence".into(),
                serial: "no-camera".into(),
                width: 640,
                height: 480,
            },
            Some(&NativeRecordingConfiguration {
                metadata: vec![(SOURCE_KIND_METADATA_KEY.into(), "synthetic".into())],
                attachments: Vec::new(),
            }),
            0,
            Arc::new(move || {
                counter.fetch_add(1, Ordering::Relaxed);
            }),
        )?;
        let before = notifications.load(Ordering::Relaxed);
        let started = Instant::now();
        let batches = 256u64;
        for index in 0..batches {
            recorder.submit(burst_batch(index, 1, (index % 128) as u8))?;
        }
        let finalization = recorder.finalize();
        let elapsed_ms = match u64::try_from(started.elapsed().as_millis()) {
            Ok(elapsed_ms) => elapsed_ms,
            Err(_) => u64::MAX,
        };
        assert!(finalization.result.is_ok());
        let observed = notifications.load(Ordering::Relaxed) - before;
        let budget = elapsed_ms / WRITER_STATUS_INTERVAL.as_millis() as u64 + 4;
        assert!(
            observed <= budget,
            "writer status notified {observed} times in {elapsed_ms} ms for {batches} batches (budget {budget})"
        );
        Ok(())
    }

    #[test]
    fn tiny_chunks_exhaust_index_reservations_and_drain_every_admitted_batch()
        -> Result<(), Box<dyn std::error::Error>>
    {
        let fixture = RecordingFixture::new()?;
        let path = fixture.0.join("tiny-chunks.mcap");
        let recorder = NativeRecorder::start_with_chunk_size(
            &path,
            &NativeDeviceInfo {
                name: "synthetic-index-budget".into(),
                serial: "no-camera".into(),
                width: 640,
                height: 480,
            },
            Some(&NativeRecordingConfiguration {
                metadata: vec![(SOURCE_KIND_METADATA_KEY.into(), "synthetic".into())],
                attachments: Vec::new(),
            }),
            8 * 1024 * 1024,
            Arc::new(|| {}),
            1,
        )?;
        let shared = Arc::clone(&recorder.shared);
        let mut state = lock_shared(&shared);
        let pending_capacity = state.pending.capacity();
        let mut triggers = Vec::new();
        let failure = loop {
            let batch = burst_batch(triggers.len() as u64, 1, (triggers.len() % 128) as u8);
            let trigger = first_trigger(&batch)?;
            match state.admit_batch(batch) {
                Ok(()) => triggers.push(trigger),
                Err(error) => break error,
            }
        };
        let before_drain = state.snapshot();
        assert!(triggers.len() > 1000);
        assert!(
            matches!(&failure, NativeRecordingError::Admission { .. }),
            "unexpected admission error {failure:?}"
        );
        let failure_message = failure.to_string();
        assert!(failure_message.contains("index/finalization"));
        assert!(before_drain.writer_indexes_accounted);
        assert!(before_drain.writer_index_reserve_bytes > before_drain.queue_bytes);
        assert!(before_drain.retained_bytes <= before_drain.retained_limit_bytes);
        assert_eq!(state.pending.capacity(), pending_capacity);
        let repeated = match state.admit_batch(burst_batch(0, 1, 0)) {
            Ok(()) => {
                return Err(test_error(
                    "admission unexpectedly succeeded after index exhaustion",
                ));
            }
            Err(error) => error,
        };
        let NativeRecordingError::Admission {
            message: repeated_message,
        } = &repeated
        else {
            return Err(test_error(format!(
                "unexpected repeated admission error {repeated:?}"
            )));
        };
        assert_eq!(repeated_message, &failure_message);
        assert_eq!(state.snapshot(), before_drain);
        drop(state);
        let finalization = recorder.finalize();
        let finalize_error = match finalization.result {
            Ok(receipt) => {
                return Err(test_error(format!(
                    "index exhaustion unexpectedly finalized: {receipt:?}"
                )));
            }
            Err(error) => error,
        };
        assert!(
            matches!(&finalize_error, NativeRecordingFinalizeError::Failed { .. }),
            "unexpected finalize error {finalize_error:?}"
        );
        assert_eq!(finalize_error.to_string(), failure_message);
        assert_eq!(finalization.stats.events_written, triggers.len() as u64);
        assert_eq!(finalization.stats.triggers_written, triggers.len() as u64);
        assert_eq!(finalization.stats.queue_bytes, 0);
        assert_eq!(
            finalization.stats.writer_index_reserve_bytes,
            before_drain.writer_index_reserve_bytes,
        );
        assert_readback(&path, triggers.len() as u64, &triggers)?;
        let data = fs::read(&path)?;
        let summary = required(mcap::Summary::read(&data)?, "tiny chunk MCAP summary")?;
        let mut rate_messages = 0usize;
        for message in mcap::MessageStream::new(&data)? {
            let message = message?;
            if RecordingTopic::from_topic(&message.channel.topic)
                == Some(RecordingTopic::Rates)
            {
                rate_messages += 1;
            }
        }
        assert!(rate_messages > 0);
        assert_eq!(
            summary.chunk_indexes.len(),
            1 + 2 * triggers.len() + rate_messages
        );
        assert!(
            summary.chunk_indexes.len() * MCAP_CHUNK_INDEX_RESERVE_BYTES
                <= before_drain.writer_index_reserve_bytes
        );
        let data_chunks = required(summary.chunk_indexes.get(1..), "data chunk indexes")?;
        assert!(data_chunks.iter().all(|index| {
            !index.message_index_offsets.is_empty() && index.compression == "zstd"
        }));
        println!(
            "NATIVE_INDEX_EXHAUSTION admitted={} chunks={} reservation={} retained={} limit={}",
            triggers.len(),
            summary.chunk_indexes.len(),
            before_drain.writer_index_reserve_bytes,
            before_drain.retained_bytes,
            before_drain.retained_limit_bytes,
        );
        Ok(())
    }

    #[test]
    fn index_reservation_survives_queue_drain_and_accounts_timestamp_fragments()
        -> Result<(), Box<dyn std::error::Error>>
    {
        let fixture = RecordingFixture::new()?;
        let path = fixture.0.join("timestamp-fragments.mcap");
        let mut recorder = NativeRecorder::start_with_chunk_size(
            &path,
            &NativeDeviceInfo {
                name: "synthetic-fragments".into(),
                serial: "no-camera".into(),
                width: 640,
                height: 480,
            },
            Some(&NativeRecordingConfiguration {
                metadata: vec![(SOURCE_KIND_METADATA_KEY.into(), "synthetic".into())],
                attachments: Vec::new(),
            }),
            0,
            Arc::new(|| {}),
            1,
        )?;
        let events: Vec<_> = (0..100)
            .map(|index| NativeEvent {
                t_us: index * (u64::from(u32::MAX) + 1),
                ..event(index)
            })
            .collect();
        let expected: Vec<NativeEvent> = events.clone();
        let last_expected = required(expected.last(), "expected timestamp fragment events")?;
        recorder.submit(Arc::new(NativeBatch {
            events,
            triggers: Vec::new(),
            sensor_clock_us: last_expected.t_us,
            received_at: Instant::now(),
            health: None,
        }))?;
        let reserved = recorder.stats().writer_index_reserve_bytes;
        let finalization = recorder.finalize();
        assert!(finalization.result.is_ok());
        assert_eq!(finalization.stats.queue_bytes, 0);
        assert_eq!(finalization.stats.writer_index_reserve_bytes, reserved);
        let data = fs::read(path)?;
        let summary = required(
            mcap::Summary::read(&data)?,
            "timestamp fragment MCAP summary",
        )?;
        assert_eq!(summary.chunk_indexes.len(), 103);
        assert!(summary.chunk_indexes.len() * MCAP_CHUNK_INDEX_RESERVE_BYTES <= reserved);
        for (message, expected_event) in mcap::MessageStream::new(&data)?.zip(&expected) {
            let message = message?;
            let payload = message.data.as_ref();
            assert_eq!(payload.len(), 26);
            assert_eq!(le_u32(payload, 4, "EVB1 count")?, 1);
            assert_eq!(le_u64(payload, 8, "EVB1 base timestamp")?, expected_event.t_us);
            assert_eq!(le_u32(payload, 16, "EVB1 event delta")?, 0);
            assert_eq!(le_u16(payload, 20, "EVB1 event x")?, expected_event.x);
            assert_eq!(le_u16(payload, 22, "EVB1 event y")?, expected_event.y);
            assert_eq!(
                byte_at(payload, 24, "EVB1 event polarity")?,
                u8::from(expected_event.on)
            );
        }
        let stats = required(
            summary.stats.as_ref(),
            "timestamp fragment MCAP statistics",
        )?;
        assert_eq!(stats.message_count, expected.len() as u64 + 2);
        Ok(())
    }

    #[test]
    fn maximum_configuration_and_bridge_reservations_are_checked_before_file_creation()
        -> Result<(), Box<dyn std::error::Error>>
    {
        let fixture = RecordingFixture::new()?;
        let path = fixture.0.join("maximum-configuration.mcap");
        let device = NativeDeviceInfo {
            name: "n".repeat(MAX_TEXT_BYTES),
            serial: "s".repeat(MAX_TEXT_BYTES),
            width: 640,
            height: 480,
        };
        let configuration = NativeRecordingConfiguration {
            metadata: (0..31)
                .map(|index| (format!("{index:04}{}", "k".repeat(4092)), "v".repeat(4096)))
                .chain(std::iter::once((
                    SOURCE_KIND_METADATA_KEY.into(),
                    "synthetic".into(),
                )))
                .collect(),
            attachments: vec![
                (
                    "a".into(),
                    "application/octet-stream".into(),
                    vec![1; MAX_ATTACHMENT_BYTES],
                ),
                (
                    "b".into(),
                    "application/octet-stream".into(),
                    vec![2; MAX_ATTACHMENT_BYTES - BUILTIN_ATTACHMENT_RESERVE_BYTES],
                ),
            ],
        };
        ValidatedRecordingConfiguration::from_public(Some(&configuration))?;
        let external_reserve =
            8 * 1024 * 1024 + configuration_retained_bytes(&device, &configuration, &path);
        let result = NativeRecorder::start_with_notifications(
            &path,
            &device,
            Some(&configuration),
            external_reserve,
            Arc::new(|| {}),
        );
        let error = match result {
            Ok(recorder) => {
                drop(recorder);
                return Err(test_error(
                    "combined reserves unexpectedly allowed startup",
                ));
            }
            Err(error) => error,
        };
        assert!(
            matches!(&error, NativeRecordingError::AdmissionBudgetExceeded),
            "unexpected startup error {error:?}"
        );
        assert!(error.to_string().contains("32 MiB"));
        assert!(!path.exists());
        let recorder = NativeRecorder::start_with_notifications(
            &path,
            &device,
            Some(&configuration),
            8 * 1024 * 1024,
            Arc::new(|| {}),
        )?;
        let stats = recorder.stats();
        assert!(stats.configuration_bytes > MAX_TOTAL_ATTACHMENT_BYTES);
        assert!(stats.writer_indexes_accounted);
        assert!(stats.retained_bytes <= stats.retained_limit_bytes);
        recorder.finish()?;
        let data = fs::read(path)?;
        let summary = required(
            mcap::Summary::read(&data)?,
            "maximum configuration MCAP summary",
        )?;
        assert_eq!(summary.attachment_indexes.len(), 4);
        assert_eq!(summary.metadata_indexes.len(), 4);
        assert!(
            summary
                .metadata_indexes
                .iter()
                .any(|index| index.name == CONTEXT_METADATA_NAME)
        );
        Ok(())
    }

    #[test]
    fn finalization_cleanup_collects_flush_sync_and_stats_failures()
        -> Result<(), Box<dyn std::error::Error>>
    {
        let cleanup = collect_cleanup_results(
            Err(io::Error::other("flush failure")),
            Err(io::Error::other("sync failure")),
            Err("stats failure".into()),
        );
        assert_eq!(cleanup.flush_error.as_deref(), Some("flush failure"));
        assert_eq!(cleanup.sync_error.as_deref(), Some("sync failure"));
        assert_eq!(cleanup.stats_error.as_deref(), Some("stats failure"));
        assert_eq!(
            cleanup.primary_message(),
            "cannot flush native MCAP output: flush failure"
        );
        let detail = cleanup.to_string();
        assert!(detail.contains("flush failed: flush failure"));
        assert!(detail.contains("sync failed: sync failure"));
        assert!(detail.contains("stats inspection failed: stats failure"));
        let error = WriterFailure::finalization(format!("finalize primary; {detail}"), cleanup)
            .into_finalize_error("fallback".into());
        match error {
            NativeRecordingFinalizeError::FinalizationFailed {
                message,
                cleanup,
                source,
            } => {
                assert!(message.contains("finalize primary"));
                assert_eq!(cleanup.flush_error.as_deref(), Some("flush failure"));
                assert_eq!(cleanup.sync_error.as_deref(), Some("sync failure"));
                assert_eq!(cleanup.stats_error.as_deref(), Some("stats failure"));
                assert!(source.is_none());
            }
            other => {
                return Err(test_error(format!("unexpected finalize error {other:?}")));
            }
        }
        Ok(())
    }

    #[test]
    fn finalization_failure_preserves_existing_cause_and_adds_cleanup_detail()
        -> Result<(), Box<dyn std::error::Error>>
    {
        let fixture = RecordingFixture::new()?;
        let recorder = fixture.start()?;
        let shared = Arc::clone(&recorder.shared);
        let latched = set_failure(&shared, "initial writer failure".into());
        assert_eq!(latched, "initial writer failure");
        let cleanup =
            collect_cleanup_results(Err(io::Error::other("flush failure")), Ok(()), Ok(()));
        let failure = finalization_failure(&shared, cleanup.primary_message(), cleanup);
        let message = failure.message.clone();
        assert!(message.contains("initial writer failure"), "{message}");
        assert!(message.contains("flush failure"), "{message}");
        let error = failure.into_finalize_error("fallback".into());
        match error {
            NativeRecordingFinalizeError::FinalizationFailed {
                cleanup, source, ..
            } => {
                assert_eq!(cleanup.flush_error.as_deref(), Some("flush failure"));
                assert!(cleanup.sync_error.is_none());
                assert!(cleanup.stats_error.is_none());
                assert!(source.is_none());
            }
            other => {
                return Err(test_error(format!("unexpected finalize error {other:?}")));
            }
        }
        Ok(())
    }
}
