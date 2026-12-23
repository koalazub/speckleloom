pub mod bench;
mod catalog;
pub mod fixture;
mod index;
mod mapped;
mod payload;
mod reader;
pub mod replay_core;
pub mod replay_index_codec;
pub mod replay_protocol;
mod source;

use std::{
    io,
    path::{Path, PathBuf},
    time::Duration,
};

use native_stream_types::mcap_contract::{
    CLOCK_ANCHOR_CHANNEL, EVENT_CHANNEL, FRAME_CHANNEL, LVDT_CHANNEL, MESSAGE_ENCODING,
    PIEZO_CHANNEL, RATE_CHANNEL, TRIGGER_CHANNEL,
};
use native_stream_types::{MAX_NATIVE_BATCH_EVENTS, NativeBatch};

pub use native_stream_types::SensorGeometry;
pub use reader::{
    LvdtReplayTimeline, NativeReplayReader, PiezoReplayTimeline, read_lvdt_timeline,
    read_lvdt_timeline_with_options, read_piezo_samples, read_piezo_samples_with_options,
    read_piezo_timeline, read_piezo_timeline_with_options,
};
pub use source::SourceIdentity;

pub const EVENT_TOPIC: &str = EVENT_CHANNEL.topic;
pub const TRIGGER_TOPIC: &str = TRIGGER_CHANNEL.topic;
pub const RATE_TOPIC: &str = RATE_CHANNEL.topic;
pub const FRAME_TOPIC: &str = FRAME_CHANNEL.topic;
pub const PIEZO_TOPIC: &str = PIEZO_CHANNEL.topic;
pub const PIEZO_SCHEMA_NAME: &str = PIEZO_CHANNEL.schema_name;
pub const PIEZO_SCHEMA: &[u8] = PIEZO_CHANNEL.schema;
pub const LVDT_TOPIC: &str = LVDT_CHANNEL.topic;
pub const LVDT_SCHEMA_NAME: &str = LVDT_CHANNEL.schema_name;
pub const LVDT_SCHEMA: &[u8] = LVDT_CHANNEL.schema;
pub const CLOCK_ANCHOR_TOPIC: &str = CLOCK_ANCHOR_CHANNEL.topic;
pub const CLOCK_ANCHOR_SCHEMA_NAME: &str = CLOCK_ANCHOR_CHANNEL.schema_name;
pub const CLOCK_ANCHOR_SCHEMA: &[u8] = CLOCK_ANCHOR_CHANNEL.schema;
pub const MAX_PIEZO_REPLAY_SAMPLES: usize = 4_000_000;
pub const MAX_LVDT_REPLAY_SAMPLES: usize = 4_000_000;
pub const MAX_CLOCK_ANCHORS: usize =
    native_stream_types::clock::MAX_CLOCK_ALIGNMENT_ANCHORS_PER_DOMAIN * 2;
pub const EVENT_SCHEMA_NAME: &str = EVENT_CHANNEL.schema_name;
pub const TRIGGER_SCHEMA_NAME: &str = TRIGGER_CHANNEL.schema_name;
pub const RATE_SCHEMA_NAME: &str = RATE_CHANNEL.schema_name;
pub const FRAME_SCHEMA_NAME: &str = FRAME_CHANNEL.schema_name;
pub const EVENT_SCHEMA: &[u8] = EVENT_CHANNEL.schema;
pub const TRIGGER_SCHEMA: &[u8] = TRIGGER_CHANNEL.schema;
pub const RATE_SCHEMA: &[u8] = RATE_CHANNEL.schema;
pub const FRAME_SCHEMA: &[u8] = FRAME_CHANNEL.schema;
pub const DEFAULT_MAX_EVENTS_PER_BATCH: usize = 65_536;
pub const DEFAULT_MAX_TRIGGERS_PER_BATCH: usize = 4_096;
pub const DEFAULT_MAX_BATCH_SPAN_US: u64 = 2_000;
pub const DEFAULT_MAX_INDEX_BYTES: usize = 64 * 1024 * 1024;
pub const DEFAULT_MAX_CHUNK_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_REPLAY_MESSAGES: usize = 5_000_000;
pub const MAX_REPLAY_CHUNKS: usize = 250_000;
pub const MAX_DEVICE_ATTACHMENT_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const DEFAULT_MAX_PARTIAL_STEP_CHUNKS: usize = 64;
pub(crate) const DEFAULT_MAX_PARTIAL_STEP_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug)]
pub enum NativeReplayError {
    Io(io::Error),
    Mcap(mcap::McapError),
    InvalidSource(String),
    UnsupportedLayout(String),
    SourceChanged,
    LimitExceeded(String),
    InvalidOption(String),
    IntegerConversion {
        context: &'static str,
        source: std::num::TryFromIntError,
    },
    StatePoisoned {
        context: &'static str,
    },
    Geometry {
        context: &'static str,
        source: native_stream_types::SensorGeometryError,
    },
    PiezoPayload {
        location: &'static str,
        chunk_ordinal: Option<usize>,
        source: native_stream_types::PiezoCodecError,
    },
    LvdtPayload {
        location: &'static str,
        chunk_ordinal: Option<usize>,
        source: native_stream_types::LvdtCodecError,
    },
    LvdtChannelMismatch {
        first: native_stream_types::LvdtChannel,
        received: native_stream_types::LvdtChannel,
    },
    ClockAnchorPayload {
        location: &'static str,
        chunk_ordinal: Option<usize>,
        source: native_stream_types::clock::ClockAnchorError,
    },
    ClockAnchorSequence {
        location: &'static str,
        chunk_ordinal: Option<usize>,
        source: native_stream_types::clock::ClockAnchorSequenceError,
    },
    ClockAlignment {
        source: native_stream_types::clock::ClockAlignmentError,
    },
    IndexScanPanicked,
    Cancelled,
}

fn write_location(
    formatter: &mut std::fmt::Formatter<'_>,
    location: &str,
    chunk_ordinal: Option<usize>,
) -> std::fmt::Result {
    match chunk_ordinal {
        Some(ordinal) => write!(formatter, "{location} {ordinal}"),
        None => formatter.write_str(location),
    }
}

impl std::fmt::Display for NativeReplayError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "{error}"),
            Self::Mcap(error) => write!(formatter, "MCAP error: {error}"),
            Self::InvalidSource(error) => write!(formatter, "invalid replay source: {error}"),
            Self::UnsupportedLayout(error) => {
                write!(formatter, "unsupported replay layout: {error}")
            }
            Self::SourceChanged => write!(formatter, "replay source changed"),
            Self::LimitExceeded(error) => write!(formatter, "replay limit exceeded: {error}"),
            Self::InvalidOption(error) => write!(formatter, "invalid replay option: {error}"),
            Self::IntegerConversion { context, source } => {
                write!(
                    formatter,
                    "replay {context} exceeds its integer range: {source}"
                )
            }
            Self::StatePoisoned { context } => {
                write!(formatter, "replay state lock is poisoned: {context}")
            }
            Self::Geometry { context, source } => {
                write!(formatter, "replay {context} geometry failed: {source}")
            }
            Self::PiezoPayload {
                location,
                chunk_ordinal,
                source,
            } => {
                write_location(formatter, location, *chunk_ordinal)?;
                write!(formatter, " piezo payload is invalid: {source}")
            }
            Self::LvdtPayload {
                location,
                chunk_ordinal,
                source,
            } => {
                write_location(formatter, location, *chunk_ordinal)?;
                write!(formatter, " LVDT payload is invalid: {source}")
            }
            Self::LvdtChannelMismatch { first, received } => {
                write!(
                    formatter,
                    "replay LVDT channel {} does not match {} across batches",
                    received.label(),
                    first.label()
                )
            }
            Self::ClockAnchorPayload {
                location,
                chunk_ordinal,
                source,
            } => {
                write_location(formatter, location, *chunk_ordinal)?;
                write!(formatter, " clock anchor payload is invalid: {source}")
            }
            Self::ClockAnchorSequence {
                location,
                chunk_ordinal,
                source,
            } => {
                write_location(formatter, location, *chunk_ordinal)?;
                write!(formatter, " clock anchor sequence is invalid: {source}")
            }
            Self::ClockAlignment { source } => {
                write!(
                    formatter,
                    "replay clock anchor alignment is invalid: {source}"
                )
            }
            Self::IndexScanPanicked => formatter.write_str("replay chunk-start scan panicked"),
            Self::Cancelled => write!(formatter, "replay operation cancelled"),
        }
    }
}

impl std::error::Error for NativeReplayError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Mcap(error) => Some(error),
            Self::IntegerConversion { source, .. } => Some(source),
            Self::Geometry { source, .. } => Some(source),
            Self::PiezoPayload { source, .. } => Some(source),
            Self::LvdtPayload { source, .. } => Some(source),
            Self::ClockAnchorPayload { source, .. } => Some(source),
            Self::ClockAnchorSequence { source, .. } => Some(source),
            Self::ClockAlignment { source } => Some(source),
            Self::InvalidSource(_)
            | Self::UnsupportedLayout(_)
            | Self::SourceChanged
            | Self::LimitExceeded(_)
            | Self::InvalidOption(_)
            | Self::StatePoisoned { .. }
            | Self::LvdtChannelMismatch { .. }
            | Self::IndexScanPanicked
            | Self::Cancelled => None,
        }
    }
}

impl From<io::Error> for NativeReplayError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<mcap::McapError> for NativeReplayError {
    fn from(error: mcap::McapError) -> Self {
        Self::Mcap(error)
    }
}

pub type NativeReplayResult<T> = Result<T, NativeReplayError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeekStrategy {
    ChunkMessageIndex,
    ChunkIndex,
    SequentialScan,
}

impl SeekStrategy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ChunkMessageIndex => "chunk_message_index",
            Self::ChunkIndex => "chunk_index",
            Self::SequentialScan => "sequential_scan",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ReplayOptions {
    pub max_events_per_batch: usize,
    pub max_triggers_per_batch: usize,
    pub max_batch_span_us: u64,
    pub max_index_bytes: usize,
    pub max_chunk_bytes: usize,
    pub background_index: bool,
}

impl ReplayOptions {
    pub const DEFAULT: Self = Self {
        max_events_per_batch: DEFAULT_MAX_EVENTS_PER_BATCH,
        max_triggers_per_batch: DEFAULT_MAX_TRIGGERS_PER_BATCH,
        max_batch_span_us: DEFAULT_MAX_BATCH_SPAN_US,
        max_index_bytes: DEFAULT_MAX_INDEX_BYTES,
        max_chunk_bytes: DEFAULT_MAX_CHUNK_BYTES,
        background_index: true,
    };
}

impl Default for ReplayOptions {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl ReplayOptions {
    pub fn validate(&self) -> NativeReplayResult<()> {
        if self.max_events_per_batch == 0 || self.max_events_per_batch > MAX_NATIVE_BATCH_EVENTS {
            return Err(NativeReplayError::InvalidOption(format!(
                "max_events_per_batch must be between 1 and {MAX_NATIVE_BATCH_EVENTS}"
            )));
        }
        if self.max_triggers_per_batch == 0 || self.max_triggers_per_batch > MAX_NATIVE_BATCH_EVENTS
        {
            return Err(NativeReplayError::InvalidOption(format!(
                "max_triggers_per_batch must be between 1 and {MAX_NATIVE_BATCH_EVENTS}"
            )));
        }
        if self.max_batch_span_us == 0 {
            return Err(NativeReplayError::InvalidOption(
                "max_batch_span_us must be positive".to_owned(),
            ));
        }
        if self.max_index_bytes < 1024 {
            return Err(NativeReplayError::InvalidOption(
                "max_index_bytes must be at least 1024".to_owned(),
            ));
        }
        if self.max_chunk_bytes < 1024 || self.max_chunk_bytes > u32::MAX as usize {
            return Err(NativeReplayError::InvalidOption(format!(
                "max_chunk_bytes must be between 1024 and {}",
                u32::MAX
            )));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayIndexPhase {
    Pending,
    Indexing,
    Complete,
    Failed,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplaySensorIndexState {
    Pending,
    Complete,
}

impl ReplaySensorIndexState {
    pub fn is_complete(self) -> bool {
        matches!(self, Self::Complete)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayIndexMetrics {
    pub chunks_total: usize,
    pub chunks_indexed: usize,
    pub messages_indexed: u64,
    pub events_indexed: u64,
    pub triggers_indexed: u64,
    pub sensor_index: ReplaySensorIndexState,
}

impl ReplayIndexMetrics {
    pub fn pending(chunks_total: usize) -> Self {
        Self {
            chunks_total,
            chunks_indexed: 0,
            messages_indexed: 0,
            events_indexed: 0,
            triggers_indexed: 0,
            sensor_index: ReplaySensorIndexState::Pending,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayIndexState {
    Pending(ReplayIndexMetrics),
    Indexing(ReplayIndexMetrics),
    Complete(ReplayIndexMetrics),
    Failed {
        metrics: ReplayIndexMetrics,
        failure: String,
    },
    Cancelled {
        metrics: ReplayIndexMetrics,
        failure: String,
    },
}

impl ReplayIndexState {
    pub fn metrics(&self) -> &ReplayIndexMetrics {
        match self {
            Self::Pending(metrics)
            | Self::Indexing(metrics)
            | Self::Complete(metrics)
            | Self::Failed { metrics, .. }
            | Self::Cancelled { metrics, .. } => metrics,
        }
    }

    pub fn phase(&self) -> ReplayIndexPhase {
        match self {
            Self::Pending(_) => ReplayIndexPhase::Pending,
            Self::Indexing(_) => ReplayIndexPhase::Indexing,
            Self::Complete(_) => ReplayIndexPhase::Complete,
            Self::Failed { .. } => ReplayIndexPhase::Failed,
            Self::Cancelled { .. } => ReplayIndexPhase::Cancelled,
        }
    }

    pub fn chunks_total(&self) -> usize {
        self.metrics().chunks_total
    }

    pub fn chunks_indexed(&self) -> usize {
        self.metrics().chunks_indexed
    }

    pub fn messages_indexed(&self) -> u64 {
        self.metrics().messages_indexed
    }

    pub fn events_indexed(&self) -> u64 {
        self.metrics().events_indexed
    }

    pub fn triggers_indexed(&self) -> u64 {
        self.metrics().triggers_indexed
    }

    pub fn sensor_index_complete(&self) -> bool {
        self.metrics().sensor_index.is_complete()
    }

    pub fn activity_complete(&self) -> bool {
        self.is_complete()
    }

    pub fn failure(&self) -> Option<&str> {
        match self {
            Self::Failed { failure, .. } | Self::Cancelled { failure, .. } => Some(failure),
            Self::Pending(_) | Self::Indexing(_) | Self::Complete(_) => None,
        }
    }

    pub fn is_complete(&self) -> bool {
        matches!(self, Self::Complete(_))
    }

    pub fn is_failed(&self) -> bool {
        matches!(self, Self::Failed { .. })
    }

    pub fn counts_complete(&self) -> bool {
        self.is_complete()
    }
}

#[derive(Clone, Debug)]
pub struct NativeReplayInfo {
    pub path: PathBuf,
    pub source_bytes: u64,
    pub source_identity: SourceIdentity,
    pub geometry: SensorGeometry,
    pub sensor_start_us: u64,
    pub sensor_end_us: u64,
    pub sensor_bounds_complete: bool,
    pub first_sensor_log_time: u64,
    pub last_sensor_log_time: u64,
    pub declared_event_count: Option<u64>,
    pub declared_trigger_count: Option<u64>,
    pub declared_message_count: Option<u64>,
    pub indexed_event_count: u64,
    pub indexed_trigger_count: u64,
    pub indexed_message_count: u64,
    pub index_state: ReplayIndexState,
    pub chunk_count: usize,
    pub seek_strategy: SeekStrategy,
    pub index_bytes: usize,
    pub summary_load: Duration,
    pub catalog_build: Duration,
    pub open_chunks_decoded: usize,
    pub open_bytes_decompressed: u64,
    pub device_attachment: Option<Vec<u8>>,
    pub activity_on: Vec<u32>,
    pub activity_off: Vec<u32>,
    pub activity_complete: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReplayStepTargets {
    pub previous_us: Option<u64>,
    pub next_us: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplaySeek {
    pub requested_us: u64,
    pub position_us: u64,
    pub message_start_us: u64,
    pub message_end_us: u64,
    pub file_index: usize,
    pub clamped: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReplayCounters {
    pub batches: u64,
    pub events: u64,
    pub triggers: u64,
    pub seeks: u64,
    pub chunks_loaded: u64,
    pub bytes_decompressed: u64,
}

pub fn open(path: impl AsRef<Path>) -> NativeReplayResult<NativeReplayReader> {
    NativeReplayReader::open(path)
}

pub fn open_with_options(
    path: impl AsRef<Path>,
    options: ReplayOptions,
) -> NativeReplayResult<NativeReplayReader> {
    NativeReplayReader::open_with_options(path, options)
}

pub fn read_all_batches(
    reader: &mut NativeReplayReader,
    mut consume: impl FnMut(&NativeBatch) -> NativeReplayResult<()>,
) -> NativeReplayResult<ReplayCounters> {
    let mut batch = NativeBatch {
        events: Vec::new(),
        triggers: Vec::new(),
        sensor_clock_us: 0,
        received_at: std::time::Instant::now(),
        health: None,
    };
    while reader.read_batch_into(&mut batch)? {
        consume(&batch)?;
    }
    Ok(reader.counters())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcap_error_keeps_its_source() -> Result<(), Box<dyn std::error::Error>> {
        let mcap_error = match mcap::read::footer(&[]) {
            Ok(_) => return Err(std::io::Error::other("empty MCAP has no footer").into()),
            Err(error) => error,
        };
        let error = NativeReplayError::from(mcap_error);
        assert!(matches!(&error, NativeReplayError::Mcap(_)));
        assert!(std::error::Error::source(&error).is_some());
        Ok(())
    }
}
