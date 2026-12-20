use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use crc32fast::Hasher;
use mcap::{
    Summary, parse_record,
    records::{ChunkIndex, MessageIndexEntry, Record, op},
};
use native_replay::replay_index_codec::{
    REPLAY_INDEX_ACTIVITY_BUCKET_US as ACTIVITY_BUCKET_US, ReplayIndexCodecError,
    ReplayIndexEntry as IndexEntry, ReplayIndexHeaderFields, encode_replay_index_activity_bins,
    encode_replay_index_channel, validate_replay_index_bytes,
};
use rayon::{ThreadPool, ThreadPoolBuilder, prelude::*};

use crate::checked_mmap::{CheckedMmapError, map_file};

use native_stream_types::clock::{ClockAnchor, ClockAnchorError};
use native_stream_types::mcap_contract::{
    CLOCK_ANCHOR_CHANNEL, EVENT_CHANNEL, FRAME_CHANNEL, LVDT_CHANNEL, PIEZO_CHANNEL, RATE_CHANNEL,
    TRIGGER_CHANNEL,
};
use native_stream_types::{SensorGeometry, UINT16_SENSOR_BOUNDS};

pub use crate::rrd_output::{RrdOutput, RrdOutputError};
pub use native_replay::replay_index_codec::{
    REPLAY_INDEX_ACTIVITY_BINS, REPLAY_INDEX_ACTIVITY_BYTES, REPLAY_INDEX_CHANNEL_BYTES,
    REPLAY_INDEX_ENTRY_BYTES, REPLAY_INDEX_HEADER_BYTES, REPLAY_INDEX_MAGIC, REPLAY_INDEX_VERSION,
    ReplayIndexHeader, ReplayIndexSummary as ReplayIndexFileSummary,
};

const EVENT_TOPIC: &str = EVENT_CHANNEL.topic;
const TRIGGER_TOPIC: &str = TRIGGER_CHANNEL.topic;
const RATE_TOPIC: &str = RATE_CHANNEL.topic;
const FRAME_TOPIC: &str = FRAME_CHANNEL.topic;
const PIEZO_TOPIC: &str = PIEZO_CHANNEL.topic;
const LVDT_TOPIC: &str = LVDT_CHANNEL.topic;
const CLOCK_ANCHOR_TOPIC: &str = CLOCK_ANCHOR_CHANNEL.topic;
const MAX_BATCH_EVENTS: usize = 200_000;
const DATA_END_RECORD_LEN: u64 = 13;
const CRC_BUFFER_BYTES: usize = 4 * 1024 * 1024;
const CRC_SELF_CHECK_BYTES: usize = 64 * 1024 * 1024;
const RECORD_HEADER_BYTES: usize = 9;
const MAX_ACTIVITY_BUCKETS: usize = 1_000_000;
const MIN_MCAP_BYTES: usize = 8 + 20;

fn u16_at(data: &[u8], offset: usize, label: &'static str) -> Result<u16, ReplayIndexError> {
    let end = offset
        .checked_add(2)
        .ok_or(ReplayIndexError::TruncatedField { label })?;
    let bytes = data
        .get(offset..end)
        .ok_or(ReplayIndexError::TruncatedField { label })?;
    let array = *bytes
        .first_chunk::<2>()
        .ok_or(ReplayIndexError::TruncatedField { label })?;
    Ok(u16::from_le_bytes(array))
}

fn u32_at(data: &[u8], offset: usize, label: &'static str) -> Result<u32, ReplayIndexError> {
    let end = offset
        .checked_add(4)
        .ok_or(ReplayIndexError::TruncatedField { label })?;
    let bytes = data
        .get(offset..end)
        .ok_or(ReplayIndexError::TruncatedField { label })?;
    let array = *bytes
        .first_chunk::<4>()
        .ok_or(ReplayIndexError::TruncatedField { label })?;
    Ok(u32::from_le_bytes(array))
}

fn u64_at(data: &[u8], offset: usize, label: &'static str) -> Result<u64, ReplayIndexError> {
    let end = offset
        .checked_add(8)
        .ok_or(ReplayIndexError::TruncatedField { label })?;
    let bytes = data
        .get(offset..end)
        .ok_or(ReplayIndexError::TruncatedField { label })?;
    let array = *bytes
        .first_chunk::<8>()
        .ok_or(ReplayIndexError::TruncatedField { label })?;
    Ok(u64::from_le_bytes(array))
}

fn f32_at(data: &[u8], offset: usize, label: &'static str) -> Result<f32, ReplayIndexError> {
    let end = offset
        .checked_add(4)
        .ok_or(ReplayIndexError::TruncatedField { label })?;
    let bytes = data
        .get(offset..end)
        .ok_or(ReplayIndexError::TruncatedField { label })?;
    let array = *bytes
        .first_chunk::<4>()
        .ok_or(ReplayIndexError::TruncatedField { label })?;
    Ok(f32::from_le_bytes(array))
}

#[derive(Debug, thiserror::Error)]
pub enum ReplayIndexError {
    #[error("cannot inspect MCAP source: {source}")]
    InspectSource {
        #[source]
        source: std::io::Error,
    },
    #[error("cannot open MCAP source: {source}")]
    OpenSource {
        #[source]
        source: std::io::Error,
    },
    #[error("cannot memory-map MCAP source: {source}")]
    MapSource {
        #[source]
        source: std::io::Error,
    },
    #[error("MCAP source changed during replay index construction")]
    SourceChanged,
    #[error("memory-mapped length disagrees with file metadata")]
    LengthMismatch,
    #[error("MCAP source is truncated: {detail}")]
    TruncatedSource { detail: String },
    #[error("MCAP summary is missing")]
    MissingSummary,
    #[error("MCAP statistics are missing from the summary")]
    MissingStatistics,
    #[error("MCAP footer summary offset is invalid")]
    InvalidFooter,
    #[error("MCAP source is malformed: {source}")]
    Malformed {
        #[source]
        source: mcap::McapError,
    },
    #[error("MCAP channel {topic} schema does not declare {expected}")]
    SchemaMismatch {
        topic: String,
        expected: &'static str,
    },
    #[error("MCAP contains unsupported channel {topic}")]
    UnsupportedChannel { topic: String },
    #[error("MCAP contains no event or trigger sensor messages")]
    EmptySensorIndex,
    #[error("data section CRC mismatch: declared 0x{declared:08x}, calculated 0x{calculated:08x}")]
    CrcMismatch { declared: u32, calculated: u32 },
    #[error("buffered CRC thread panicked")]
    CrcWorkerPanicked,
    #[error("replay index integer conversion failed: {source}")]
    IntegerConversion {
        #[source]
        source: std::num::TryFromIntError,
    },
    #[error("replay index destination already exists; refusing to overwrite {destination}")]
    DestinationExists { destination: PathBuf },
    #[error("cannot create replay index output: {source}")]
    CreateOutput {
        #[source]
        source: std::io::Error,
    },
    #[error("cannot write replay index output: {source}")]
    WriteOutput {
        #[source]
        source: std::io::Error,
    },
    #[error("cannot sync replay index output: {source}")]
    SyncOutput {
        #[source]
        source: std::io::Error,
    },
    #[error("cannot sync replay index output directory: {source}")]
    SyncDirectory {
        #[source]
        source: std::io::Error,
    },
    #[error("cannot remove incomplete replay index {destination}: {source}")]
    CleanupOutput {
        destination: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot sync replay index directory after cleanup: {source}")]
    CleanupDirectory {
        #[source]
        source: std::io::Error,
    },
    #[error("{primary}; cleanup failed: {cleanup}")]
    CleanupFailed {
        #[source]
        primary: Box<ReplayIndexError>,
        cleanup: Box<ReplayIndexError>,
    },
    #[error("replay index is too short for its {minimum}-byte header ({bytes} bytes)")]
    TruncatedHeader { bytes: usize, minimum: usize },
    #[error("replay index magic does not match PCAPRIDX")]
    InvalidMagic,
    #[error("unsupported replay index version {actual}")]
    UnsupportedVersion { actual: u32 },
    #[error("replay index declares {actual} header bytes; expected {expected}")]
    InvalidHeaderLength { actual: u32, expected: usize },
    #[error("replay index section length overflows usize")]
    SectionLengthOverflow,
    #[error("replay index entries section has {actual} bytes; expected {expected}")]
    EntriesLengthMismatch { expected: usize, actual: usize },
    #[error("replay index channels section has {actual} bytes; expected {expected}")]
    ChannelsLengthMismatch { expected: usize, actual: usize },
    #[error("replay index activity section has {actual} bytes; expected {expected}")]
    ActivityLengthMismatch { expected: usize, actual: usize },
    #[error(
        "replay index entries section CRC mismatch: declared 0x{declared:08x}, calculated 0x{calculated:08x}"
    )]
    EntriesCrcMismatch { declared: u32, calculated: u32 },
    #[error(
        "replay index activity section CRC mismatch: declared 0x{declared:08x}, calculated 0x{calculated:08x}"
    )]
    ActivityCrcMismatch { declared: u32, calculated: u32 },
    #[error("cannot determine available parallelism: {source}")]
    ParallelismUnavailable {
        #[source]
        source: std::io::Error,
    },
    #[error("cannot create replay index thread pool: {source}")]
    ThreadPoolCreate {
        #[source]
        source: rayon::ThreadPoolBuildError,
    },
    #[error("truncated {label}")]
    TruncatedField { label: &'static str },
    #[error("MCAP summary does not follow a DataEnd record")]
    MissingDataEnd,
    #[error("MCAP DataEnd record has invalid length {length}")]
    InvalidDataEndLength { length: u64 },
    #[error("MCAP is missing run_stats metadata")]
    MissingRunStats,
    #[error("MCAP run_stats geometry {width}x{height} is outside EVB1 bounds: {source}")]
    RunStatsGeometryOutOfBounds {
        width: u32,
        height: u32,
        #[source]
        source: native_stream_types::SensorGeometryError,
    },
    #[error("{context}.{key} value {value:?} is not a valid integer: {source}")]
    InvalidMetadataInteger {
        context: String,
        key: &'static str,
        value: String,
        #[source]
        source: std::num::ParseIntError,
    },
    #[error("MCAP run_stats metadata is missing {key}")]
    MissingRunStatsField { key: &'static str },
    #[error("MCAP bench and run_stats disagree on {key}: {bench} versus {run_stats}")]
    BenchGeometryMismatch {
        key: &'static str,
        bench: u32,
        run_stats: u32,
    },
    #[error("MCAP channel {topic} {key} {declared} disagrees with run_stats {expected}")]
    ChannelGeometryMismatch {
        topic: String,
        key: &'static str,
        declared: u32,
        expected: u32,
    },
    #[error("MCAP channel ID {id} is duplicated")]
    DuplicateChannelId { id: u16 },
    #[error("MCAP contains duplicate {topic} channels")]
    DuplicateChannelTopic { topic: String },
    #[error("MCAP channel {topic} has no schema")]
    MissingChannelSchema { topic: String },
    #[error("MCAP is missing a required sensor or derived channel")]
    MissingRequiredChannel,
    #[error(
        "MCAP channel count {declared} disagrees with its summary statistics ({actual} channels)"
    )]
    ChannelCountMismatch { declared: usize, actual: usize },
    #[error(
        "MCAP schema count {declared} disagrees with its summary statistics ({actual} schemas)"
    )]
    SchemaCountMismatch { declared: usize, actual: usize },
    #[error(
        "MCAP chunk index count {declared} disagrees with its summary statistics ({actual} chunks)"
    )]
    ChunkCountMismatch { declared: usize, actual: usize },
    #[error("MCAP contains no indexed chunks")]
    NoChunks,
    #[error("MCAP chunk index {ordinal} overlaps or regresses")]
    OverlappingChunk { ordinal: usize },
    #[error("MCAP chunk index {ordinal} length overflows uint64")]
    ChunkLengthOverflow { ordinal: usize },
    #[error("MCAP chunk index {ordinal} points outside the data section")]
    ChunkOutsideDataSection { ordinal: usize },
    #[error("MCAP metadata index offset is invalid: {source}")]
    MetadataOffsetInvalid {
        #[source]
        source: std::num::TryFromIntError,
    },
    #[error("MCAP metadata record header offset overflows usize")]
    MetadataHeaderOverflow,
    #[error("MCAP metadata index points outside the file")]
    MetadataOutsideFile,
    #[error("MCAP metadata record length is invalid: {source}")]
    MetadataLengthInvalid {
        #[source]
        source: std::num::TryFromIntError,
    },
    #[error("MCAP metadata record end overflows usize")]
    MetadataRecordEndOverflow,
    #[error("MCAP metadata index length disagrees with its record")]
    MetadataLengthMismatch,
    #[error("invalid MCAP metadata record: {source}")]
    MalformedMetadataRecord {
        #[source]
        source: mcap::McapError,
    },
    #[error("MCAP metadata index points to a non-metadata record")]
    MetadataRecordNotMetadata,
    #[error("MCAP contains duplicate {name} metadata")]
    DuplicateMetadata { name: String },
    #[error("source {field} timestamp {value} is negative")]
    NegativeSourceTimestamp {
        field: &'static str,
        value: i64,
        #[source]
        source: std::num::TryFromIntError,
    },
    #[error("source {field} timestamp exceeds uint64 nanoseconds")]
    SourceTimestampOverflow { field: &'static str },
    #[error("chunk {ordinal} has unsupported channel {topic}")]
    ChunkUnsupportedChannel { ordinal: usize, topic: String },
    #[error("first chunk decode disagrees with the parallel decode")]
    FirstChunkDecodeDisagrees,
    #[error("chunk ordinal is outside uint32: {source}")]
    ChunkOrdinalOutOfRange {
        #[source]
        source: std::num::TryFromIntError,
    },
    #[error("cannot stream chunk {ordinal}: {source}")]
    ChunkStream {
        ordinal: usize,
        #[source]
        source: mcap::McapError,
    },
    #[error("chunk {ordinal} contains messages but no message index")]
    ChunkMissingMessageIndex { ordinal: usize },
    #[error("cannot decode chunk {ordinal}: {source}")]
    ChunkDecode {
        ordinal: usize,
        #[source]
        source: mcap::McapError,
    },
    #[error("cannot read message indexes for chunk {ordinal}: {source}")]
    ChunkMessageIndexes {
        ordinal: usize,
        #[source]
        source: mcap::McapError,
    },
    #[error("chunk {ordinal} message has no schema")]
    MessageWithoutSchema { ordinal: usize },
    #[error(
        "chunk {ordinal} message log time {log_time} is outside its index bounds {start}..={end}"
    )]
    MessageTimeOutOfBounds {
        ordinal: usize,
        log_time: u64,
        start: u64,
        end: u64,
    },
    #[error("chunk {ordinal} message ordinal exceeds uint32: {source}")]
    MessageOrdinalOverflow {
        ordinal: usize,
        #[source]
        source: std::num::TryFromIntError,
    },
    #[error("chunk {ordinal} message is missing from its message index")]
    MissingMessageIndex { ordinal: usize },
    #[error(
        "chunk {ordinal} message index log time {index_log_time} disagrees with message {message_log_time}"
    )]
    MessageLogTimeMismatch {
        ordinal: usize,
        index_log_time: u64,
        message_log_time: u64,
    },
    #[error("chunk {ordinal} message offset exceeds uint32: {source}")]
    MessageOffsetOverflow {
        ordinal: usize,
        #[source]
        source: std::num::TryFromIntError,
    },
    #[error("chunk {ordinal} event timestamps regress across messages")]
    ChunkEventTimestampsRegress { ordinal: usize },
    #[error("chunk {ordinal} trigger timestamps regress across messages")]
    ChunkTriggerTimestampsRegress { ordinal: usize },
    #[error("chunk {ordinal} event activity exceeds its bucket budget")]
    ChunkActivityBudgetExceeded { ordinal: usize },
    #[error("chunk {ordinal} piezo payload is invalid: {source}")]
    ChunkPiezoPayload {
        ordinal: usize,
        #[source]
        source: native_stream_types::PiezoCodecError,
    },
    #[error("chunk {ordinal} LVDT payload is invalid: {source}")]
    ChunkLvdtPayload {
        ordinal: usize,
        #[source]
        source: native_stream_types::LvdtCodecError,
    },
    #[error("chunk {ordinal} clock anchor payload is invalid: {source}")]
    ChunkClockAnchorPayload {
        ordinal: usize,
        #[source]
        source: ClockAnchorError,
    },
    #[error("chunk {ordinal} message log bounds are unavailable")]
    ChunkMessageBoundsUnavailable { ordinal: usize },
    #[error(
        "chunk {ordinal} log bounds {observed_start}..={observed_end} disagree with its index {index_start}..={index_end}"
    )]
    ChunkLogBoundsMismatch {
        ordinal: usize,
        observed_start: u64,
        observed_end: u64,
        index_start: u64,
        index_end: u64,
    },
    #[error("chunk {ordinal} record offset is invalid: {source}")]
    ChunkRecordOffsetInvalid {
        ordinal: usize,
        #[source]
        source: std::num::TryFromIntError,
    },
    #[error("chunk {ordinal} record end overflows uint64")]
    ChunkRecordEndOverflow { ordinal: usize },
    #[error("chunk {ordinal} record end is invalid: {source}")]
    ChunkRecordEndInvalid {
        ordinal: usize,
        #[source]
        source: std::num::TryFromIntError,
    },
    #[error("chunk {ordinal} record points outside the file")]
    ChunkRecordOutsideFile { ordinal: usize },
    #[error("chunk {ordinal} index does not point to a chunk record")]
    ChunkRecordNotChunk { ordinal: usize },
    #[error("chunk {ordinal} header length disagrees with the chunk record")]
    ChunkRecordLengthMismatch { ordinal: usize },
    #[error("invalid chunk {ordinal} record: {source}")]
    ChunkRecordMalformed {
        ordinal: usize,
        #[source]
        source: mcap::McapError,
    },
    #[error("chunk {ordinal} index points to a non-chunk record")]
    ChunkRecordWrongType { ordinal: usize },
    #[error("chunk {ordinal} header disagrees with its summary index")]
    ChunkHeaderMismatch { ordinal: usize },
    #[error("chunk {ordinal} event payload header is invalid")]
    EventInvalidHeader { ordinal: usize },
    #[error("chunk {ordinal} event count is invalid: {source}")]
    EventCountInvalid {
        ordinal: usize,
        #[source]
        source: std::num::TryFromIntError,
    },
    #[error("chunk {ordinal} event batch has {count} records; limit is {limit}")]
    EventBatchTooLarge {
        ordinal: usize,
        count: usize,
        limit: usize,
    },
    #[error("chunk {ordinal} event payload length overflows usize")]
    EventPayloadLengthOverflow { ordinal: usize },
    #[error(
        "chunk {ordinal} event count/length mismatch: {count} records require {expected} bytes, found {actual}"
    )]
    EventLengthMismatch {
        ordinal: usize,
        count: usize,
        expected: usize,
        actual: usize,
    },
    #[error("chunk {ordinal} empty EVB1 event batch has a nonzero timestamp base")]
    EventEmptyBatchBase { ordinal: usize },
    #[error("chunk {ordinal} event has invalid polarity or nonzero reserved byte")]
    EventInvalidPolarity { ordinal: usize },
    #[error("chunk {ordinal} event absolute sensor timestamp exceeds uint64 microseconds")]
    EventTimestampOverflow { ordinal: usize },
    #[error("chunk {ordinal} event coordinate ({x}, {y}) exceeds device geometry {width}x{height}")]
    EventCoordinateOutOfBounds {
        ordinal: usize,
        x: u16,
        y: u16,
        width: u32,
        height: u32,
    },
    #[error("chunk {ordinal} event timestamps regress within a message")]
    EventTimestampsRegress { ordinal: usize },
    #[error("chunk {ordinal} invalid TRG1 trigger payload header")]
    TriggerInvalidHeader { ordinal: usize },
    #[error("chunk {ordinal} trigger count is invalid: {source}")]
    TriggerCountInvalid {
        ordinal: usize,
        #[source]
        source: std::num::TryFromIntError,
    },
    #[error("chunk {ordinal} trigger batch has {count} records; limit is {limit}")]
    TriggerBatchTooLarge {
        ordinal: usize,
        count: usize,
        limit: usize,
    },
    #[error("chunk {ordinal} trigger payload length overflows usize")]
    TriggerPayloadLengthOverflow { ordinal: usize },
    #[error(
        "chunk {ordinal} trigger count/length mismatch: {count} records require {expected} bytes, found {actual}"
    )]
    TriggerLengthMismatch {
        ordinal: usize,
        count: usize,
        expected: usize,
        actual: usize,
    },
    #[error("chunk {ordinal} trigger has invalid rising edge value")]
    TriggerInvalidRising { ordinal: usize },
    #[error("chunk {ordinal} trigger timestamps regress within a message")]
    TriggerTimestampsRegress { ordinal: usize },
    #[error("chunk {ordinal} invalid RTE1 rate payload header")]
    RateInvalidHeader { ordinal: usize },
    #[error("chunk {ordinal} rate count is invalid: {source}")]
    RateCountInvalid {
        ordinal: usize,
        #[source]
        source: std::num::TryFromIntError,
    },
    #[error("chunk {ordinal} rate batch has {count} records; limit is {limit}")]
    RateBatchTooLarge {
        ordinal: usize,
        count: usize,
        limit: usize,
    },
    #[error("chunk {ordinal} rate payload length overflows usize")]
    RatePayloadLengthOverflow { ordinal: usize },
    #[error("chunk {ordinal} rate count/length mismatch")]
    RateLengthMismatch { ordinal: usize },
    #[error("chunk {ordinal} rate contains an invalid value")]
    RateInvalidValue { ordinal: usize },
    #[error("chunk {ordinal} invalid FRM1 frame payload header")]
    FrameInvalidHeader { ordinal: usize },
    #[error("chunk {ordinal} frame geometry is invalid: {source}")]
    FrameGeometryInvalid {
        ordinal: usize,
        #[source]
        source: native_stream_types::SensorGeometryError,
    },
    #[error("chunk {ordinal} frame geometry exceeds the device bounds")]
    FrameGeometryOutOfBounds { ordinal: usize },
    #[error("chunk {ordinal} frame payload length overflows usize")]
    FramePayloadLengthOverflow { ordinal: usize },
    #[error("chunk {ordinal} frame payload length is invalid")]
    FrameLengthMismatch { ordinal: usize },
    #[error("event sensor timestamps regress across chunks at chunk {chunk_ordinal}")]
    EventSensorTimestampsRegress { chunk_ordinal: usize },
    #[error("trigger sensor timestamps regress across chunks at chunk {chunk_ordinal}")]
    TriggerSensorTimestampsRegress { chunk_ordinal: usize },
    #[error("decoded message count {decoded} disagrees with summary {declared}")]
    MessageCountMismatch { decoded: u64, declared: u64 },
    #[error("event activity exceeds its {limit}-bucket budget")]
    ActivityBudgetExceeded { limit: usize },
    #[error("channel {channel_id} decoded {decoded} messages but summary declares {declared}")]
    ChannelMessageCountMismatch {
        channel_id: u16,
        decoded: u64,
        declared: u64,
    },
    #[error("decoded event count {decoded} disagrees with run_stats {expected}")]
    EventCountMismatch { decoded: u64, expected: u64 },
    #[error("decoded trigger count {decoded} disagrees with run_stats {expected}")]
    TriggerCountMismatch { decoded: u64, expected: u64 },
    #[error("MCAP contains no sensor messages")]
    NoSensorMessages,
    #[error("buffered CRC read {read} bytes but the data section is {expected}")]
    CrcReadLengthMismatch { read: u64, expected: u64 },
    #[error("buffered CRC self-check disagrees with a direct hash")]
    CrcSelfCheckMismatch,
    #[error("replay index CRC buffer size must be positive")]
    CrcBufferZero,
    #[error("cannot seek CRC source: {source}")]
    CrcSeek {
        #[source]
        source: std::io::Error,
    },
    #[error("CRC buffer capacity is outside uint64: {source}")]
    CrcBufferCapacityInvalid {
        #[source]
        source: std::num::TryFromIntError,
    },
    #[error("CRC read length is invalid: {source}")]
    CrcReadLengthInvalid {
        #[source]
        source: std::num::TryFromIntError,
    },
    #[error("cannot read CRC source: {source}")]
    CrcRead {
        #[source]
        source: std::io::Error,
    },
    #[error("CRC source ended before the data section was complete")]
    CrcSourceTruncated,
    #[error("CRC buffer range {requested} exceeds buffer length {len}")]
    CrcBufferRange { len: usize, requested: usize },
    #[error("replay index entries section length overflows usize")]
    EntrySectionLengthOverflow { entry_count: usize },
    #[error("replay index entries section has {actual} bytes; expected {expected}")]
    EntrySectionSizeMismatch { expected: usize, actual: usize },
}

impl From<std::num::TryFromIntError> for ReplayIndexError {
    fn from(source: std::num::TryFromIntError) -> Self {
        Self::IntegerConversion { source }
    }
}

impl From<ReplayIndexCodecError> for ReplayIndexError {
    fn from(error: ReplayIndexCodecError) -> Self {
        match error {
            ReplayIndexCodecError::TruncatedHeader { bytes, minimum } => {
                Self::TruncatedHeader { bytes, minimum }
            }
            ReplayIndexCodecError::InvalidMagic => Self::InvalidMagic,
            ReplayIndexCodecError::UnsupportedVersion { actual } => {
                Self::UnsupportedVersion { actual }
            }
            ReplayIndexCodecError::InvalidHeaderLength { actual, expected } => {
                Self::InvalidHeaderLength { actual, expected }
            }
            ReplayIndexCodecError::IntegerConversion { source } => {
                Self::IntegerConversion { source }
            }
            ReplayIndexCodecError::SectionLengthOverflow => Self::SectionLengthOverflow,
            ReplayIndexCodecError::EntriesLengthMismatch { expected, actual } => {
                Self::EntriesLengthMismatch { expected, actual }
            }
            ReplayIndexCodecError::ChannelsLengthMismatch { expected, actual } => {
                Self::ChannelsLengthMismatch { expected, actual }
            }
            ReplayIndexCodecError::ActivityLengthMismatch { expected, actual } => {
                Self::ActivityLengthMismatch { expected, actual }
            }
            ReplayIndexCodecError::EntriesCrcMismatch {
                declared,
                calculated,
            } => Self::EntriesCrcMismatch {
                declared,
                calculated,
            },
            ReplayIndexCodecError::ActivityCrcMismatch {
                declared,
                calculated,
            } => Self::ActivityCrcMismatch {
                declared,
                calculated,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Geometry(SensorGeometry);

impl Geometry {
    fn width(self) -> u32 {
        self.0.width()
    }

    fn height(self) -> u32 {
        self.0.height()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChannelSlot {
    Events,
    Triggers,
    Rates,
    Frames,
    Piezo,
    Lvdt,
    ClockAnchors,
}

impl ChannelSlot {
    const ALL: [Self; 7] = [
        Self::Events,
        Self::Triggers,
        Self::Rates,
        Self::Frames,
        Self::Piezo,
        Self::Lvdt,
        Self::ClockAnchors,
    ];
    const REQUIRED: [Self; 4] = [Self::Events, Self::Triggers, Self::Rates, Self::Frames];

    fn from_topic(topic: &str) -> Option<Self> {
        match topic {
            EVENT_TOPIC => Some(Self::Events),
            TRIGGER_TOPIC => Some(Self::Triggers),
            RATE_TOPIC => Some(Self::Rates),
            FRAME_TOPIC => Some(Self::Frames),
            PIEZO_TOPIC => Some(Self::Piezo),
            LVDT_TOPIC => Some(Self::Lvdt),
            CLOCK_ANCHOR_TOPIC => Some(Self::ClockAnchors),
            _ => None,
        }
    }

    fn expected_magic(self) -> (&'static [u8], &'static str) {
        match self {
            Self::Events => (&b"EVB1"[..], "EVB1"),
            Self::Triggers => (&b"TRG1"[..], "TRG1"),
            Self::Rates => (&b"RTE1"[..], "RTE1"),
            Self::Frames => (&b"FRM1"[..], "FRM1"),
            Self::Piezo => (&b"PZO1"[..], "PZO1"),
            Self::Lvdt => (&b"LVD1"[..], "LVD1"),
            Self::ClockAnchors => (&b"CLK1"[..], "CLK1"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ChannelMessageCounts {
    events: u64,
    triggers: u64,
    rates: u64,
    frames: u64,
    piezo: u64,
    lvdt: u64,
    clock_anchors: u64,
}

impl ChannelMessageCounts {
    fn get(&self, slot: ChannelSlot) -> u64 {
        match slot {
            ChannelSlot::Events => self.events,
            ChannelSlot::Triggers => self.triggers,
            ChannelSlot::Rates => self.rates,
            ChannelSlot::Frames => self.frames,
            ChannelSlot::Piezo => self.piezo,
            ChannelSlot::Lvdt => self.lvdt,
            ChannelSlot::ClockAnchors => self.clock_anchors,
        }
    }

    fn add(&mut self, slot: ChannelSlot, count: u64) {
        let target = match slot {
            ChannelSlot::Events => &mut self.events,
            ChannelSlot::Triggers => &mut self.triggers,
            ChannelSlot::Rates => &mut self.rates,
            ChannelSlot::Frames => &mut self.frames,
            ChannelSlot::Piezo => &mut self.piezo,
            ChannelSlot::Lvdt => &mut self.lvdt,
            ChannelSlot::ClockAnchors => &mut self.clock_anchors,
        };
        *target += count;
    }

    fn increment(&mut self, slot: ChannelSlot) {
        self.add(slot, 1);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct AssignedChannels {
    events: Option<u16>,
    triggers: Option<u16>,
    rates: Option<u16>,
    frames: Option<u16>,
    piezo: Option<u16>,
    lvdt: Option<u16>,
    clock_anchors: Option<u16>,
}

impl AssignedChannels {
    fn get(&self, slot: ChannelSlot) -> Option<u16> {
        match slot {
            ChannelSlot::Events => self.events,
            ChannelSlot::Triggers => self.triggers,
            ChannelSlot::Rates => self.rates,
            ChannelSlot::Frames => self.frames,
            ChannelSlot::Piezo => self.piezo,
            ChannelSlot::Lvdt => self.lvdt,
            ChannelSlot::ClockAnchors => self.clock_anchors,
        }
    }

    fn assign(&mut self, slot: ChannelSlot, channel_id: u16) -> bool {
        let target = match slot {
            ChannelSlot::Events => &mut self.events,
            ChannelSlot::Triggers => &mut self.triggers,
            ChannelSlot::Rates => &mut self.rates,
            ChannelSlot::Frames => &mut self.frames,
            ChannelSlot::Piezo => &mut self.piezo,
            ChannelSlot::Lvdt => &mut self.lvdt,
            ChannelSlot::ClockAnchors => &mut self.clock_anchors,
        };
        target.replace(channel_id).is_some()
    }

    fn has_all_required(&self) -> bool {
        ChannelSlot::REQUIRED
            .iter()
            .all(|slot| self.get(*slot).is_some())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ChunkSummary {
    ordinal: usize,
    message_count: u64,
    channel_messages: ChannelMessageCounts,
    event_count: u64,
    trigger_count: u64,
    first_event_us: Option<u64>,
    last_event_us: Option<u64>,
    first_trigger_us: Option<u64>,
    last_trigger_us: Option<u64>,
    entries: Vec<IndexEntry>,
    activity: BTreeMap<u64, (u64, u64)>,
}

#[derive(Clone, Debug)]
pub struct ReplayIndexReport {
    pub chunk_count: usize,
    pub entry_count: usize,
    pub message_count: u64,
    pub event_count: u64,
    pub trigger_count: u64,
    pub sensor_start_us: u64,
    pub sensor_end_us: u64,
    pub declared_crc: u32,
    pub calculated_crc: u32,
    pub crc_verified: bool,
    pub workers: usize,
    pub inspection: Duration,
    pub first_chunk: Duration,
    pub decode: Duration,
    pub crc: Duration,
    pub total: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct EventBatchSummary {
    count: u64,
    first_us: u64,
    last_us: u64,
    on_count: u32,
    off_count: u32,
    activity: Vec<(u64, u64, u64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TriggerBatchSummary {
    count: u64,
    first_us: u64,
    last_us: u64,
}

struct DecodeRun {
    chunks: Vec<ChunkSummary>,
    first_chunk_elapsed: Duration,
    elapsed: Duration,
}

pub fn build_replay_index(
    input: &Path,
    output: &Path,
) -> Result<ReplayIndexReport, ReplayIndexError> {
    let process_start = Instant::now();
    let identity = source_identity(input)?;
    let mapped = map_file(input).map_err(|error| match error {
        CheckedMmapError::Inspect(source) => ReplayIndexError::InspectSource { source },
        CheckedMmapError::Open(source) => ReplayIndexError::OpenSource { source },
        CheckedMmapError::Map(source) => ReplayIndexError::MapSource { source },
        CheckedMmapError::LengthMismatch => ReplayIndexError::LengthMismatch,
    })?;
    let mmap = &mapped.map;
    if mmap.len() as u64 != identity.size || mapped.file_bytes != identity.size {
        return Err(ReplayIndexError::LengthMismatch);
    }
    if mmap.len() < MIN_MCAP_BYTES {
        return Err(ReplayIndexError::TruncatedSource {
            detail: format!(
                "{} bytes is shorter than the minimum {MIN_MCAP_BYTES}-byte MCAP envelope",
                mmap.len()
            ),
        });
    }
    let inspection = inspect_source(mmap, identity.size)?;
    let workers = std::thread::available_parallelism()
        .map_err(|source| ReplayIndexError::ParallelismUnavailable { source })?
        .get();
    let pool = ThreadPoolBuilder::new()
        .num_threads(workers)
        .build()
        .map_err(|source| ReplayIndexError::ThreadPoolCreate { source })?;
    let decoded = decode_and_validate(input, mmap, &inspection, &pool)?;
    if source_identity(input)? != identity {
        return Err(ReplayIndexError::SourceChanged);
    }
    let entry_count = decoded
        .index
        .chunks
        .iter()
        .map(|chunk| chunk.entries.len())
        .sum::<usize>();
    if entry_count == 0 {
        return Err(ReplayIndexError::EmptySensorIndex);
    }
    write_index_file(
        output,
        IndexFile {
            source: identity,
            chunks: &decoded.index.chunks,
            channel_messages: &decoded.totals.channel_messages,
            data_end_offset: inspection.data_end_offset,
            declared_crc: inspection.declared_crc,
            calculated_crc: decoded.crc_value,
            declared_crc_present: inspection.declared_crc != 0,
            sensor_start_us: decoded.totals.sensor_start_us,
            sensor_end_us: decoded.totals.sensor_end_us,
            message_count: decoded.totals.message_count,
            event_count: decoded.totals.event_count,
            trigger_count: decoded.totals.trigger_count,
            activity: &decoded.totals.activity,
        },
        || {
            if source_identity(input)? != identity {
                Err(ReplayIndexError::SourceChanged)
            } else {
                Ok(())
            }
        },
    )?;
    Ok(ReplayIndexReport {
        chunk_count: decoded.index.chunks.len(),
        entry_count,
        message_count: decoded.totals.message_count,
        event_count: decoded.totals.event_count,
        trigger_count: decoded.totals.trigger_count,
        sensor_start_us: decoded.totals.sensor_start_us,
        sensor_end_us: decoded.totals.sensor_end_us,
        declared_crc: inspection.declared_crc,
        calculated_crc: decoded.crc_value,
        crc_verified: inspection.declared_crc == 0 || decoded.crc_value == inspection.declared_crc,
        workers,
        inspection: inspection.elapsed,
        first_chunk: decoded.index.first_chunk_elapsed,
        decode: decoded.index.elapsed,
        crc: decoded.crc_elapsed,
        total: process_start.elapsed(),
    })
}

struct SourceInspection {
    summary: Summary,
    statistics: mcap::records::Statistics,
    geometry: Geometry,
    expected_events: u64,
    expected_triggers: u64,
    chunks: Vec<ChunkIndex>,
    channel_slots: AssignedChannels,
    data_end_offset: u64,
    data_end_start: usize,
    declared_crc: u32,
    elapsed: Duration,
}

struct DecodedIndex {
    index: DecodeRun,
    totals: IndexTotals,
    crc_value: u32,
    crc_elapsed: Duration,
}

struct IndexTotals {
    message_count: u64,
    event_count: u64,
    trigger_count: u64,
    channel_messages: BTreeMap<u16, u64>,
    sensor_start_us: u64,
    sensor_end_us: u64,
    activity: BTreeMap<u64, (u64, u64)>,
}

fn inspect_source(mmap: &[u8], file_len: u64) -> Result<SourceInspection, ReplayIndexError> {
    let started = Instant::now();
    let summary = Summary::read(mmap)
        .map_err(|source| ReplayIndexError::Malformed { source })?
        .ok_or(ReplayIndexError::MissingSummary)?;
    let statistics = summary
        .stats
        .clone()
        .ok_or(ReplayIndexError::MissingStatistics)?;
    let footer =
        mcap::read::footer(mmap).map_err(|source| ReplayIndexError::Malformed { source })?;
    if footer.summary_start == 0 || footer.summary_start > file_len {
        return Err(ReplayIndexError::InvalidFooter);
    }
    if footer.summary_start < DATA_END_RECORD_LEN {
        return Err(ReplayIndexError::TruncatedSource {
            detail: "MCAP data section is too short for DataEnd".into(),
        });
    }
    let data_end_offset = footer.summary_start - DATA_END_RECORD_LEN;
    let data_end_start = usize::try_from(data_end_offset)?;
    let data_end_record_end = data_end_start
        .checked_add(DATA_END_RECORD_LEN as usize)
        .ok_or_else(|| ReplayIndexError::TruncatedSource {
            detail: "MCAP DataEnd offset overflows usize".into(),
        })?;
    if data_end_record_end > mmap.len() {
        return Err(ReplayIndexError::TruncatedSource {
            detail: "MCAP DataEnd offset is outside the file".into(),
        });
    }
    let data_end_opcode =
        mmap.get(data_end_start)
            .copied()
            .ok_or_else(|| ReplayIndexError::TruncatedSource {
                detail: "MCAP DataEnd offset is outside the file".into(),
            })?;
    if data_end_opcode != op::DATA_END {
        return Err(ReplayIndexError::MissingDataEnd);
    }
    let data_end_header =
        data_end_start
            .checked_add(1)
            .ok_or_else(|| ReplayIndexError::TruncatedSource {
                detail: "MCAP DataEnd header offset overflows usize".into(),
            })?;
    let data_end_length = u64_at(mmap, data_end_header, "MCAP DataEnd record header")?;
    if data_end_length != 4 {
        return Err(ReplayIndexError::InvalidDataEndLength {
            length: data_end_length,
        });
    }
    let crc_offset =
        data_end_start
            .checked_add(9)
            .ok_or_else(|| ReplayIndexError::TruncatedSource {
                detail: "MCAP data-section CRC offset overflows usize".into(),
            })?;
    let declared_crc = u32_at(mmap, crc_offset, "MCAP data-section CRC")?;
    let metadata = read_metadata(mmap, &summary)?;
    let run_stats = metadata
        .get("run_stats")
        .ok_or(ReplayIndexError::MissingRunStats)?;
    let width = metadata_u32(run_stats, "sensor_width")?;
    let height = metadata_u32(run_stats, "sensor_height")?;
    let geometry =
        SensorGeometry::new_bounded(width, height, UINT16_SENSOR_BOUNDS).map_err(|source| {
            ReplayIndexError::RunStatsGeometryOutOfBounds {
                width,
                height,
                source,
            }
        })?;
    let geometry = Geometry(geometry);
    if let Some(bench) = metadata.get("bench") {
        for (key, value) in [("sensor_width", width), ("sensor_height", height)] {
            if let Some(encoded) = bench.get(key) {
                let parsed = parse_metadata_u32("bench", key, encoded)?;
                if parsed != value {
                    return Err(ReplayIndexError::BenchGeometryMismatch {
                        key,
                        bench: parsed,
                        run_stats: value,
                    });
                }
            }
        }
    }
    let expected_events = metadata_u64(run_stats, "events_total")?;
    let expected_triggers = metadata_u64(run_stats, "triggers_total")?;
    let mut channel_ids = BTreeMap::new();
    let mut assigned = AssignedChannels::default();
    for channel in summary.channels.values() {
        let slot = ChannelSlot::from_topic(&channel.topic).ok_or_else(|| {
            ReplayIndexError::UnsupportedChannel {
                topic: channel.topic.clone(),
            }
        })?;
        if channel_ids.insert(channel.id, slot).is_some() {
            return Err(ReplayIndexError::DuplicateChannelId { id: channel.id });
        }
        if assigned.assign(slot, channel.id) {
            return Err(ReplayIndexError::DuplicateChannelTopic {
                topic: channel.topic.clone(),
            });
        }
        let schema =
            channel
                .schema
                .as_ref()
                .ok_or_else(|| ReplayIndexError::MissingChannelSchema {
                    topic: channel.topic.clone(),
                })?;
        let (expected_magic, expected) = slot.expected_magic();
        if !schema.data.starts_with(expected_magic) {
            return Err(ReplayIndexError::SchemaMismatch {
                topic: channel.topic.clone(),
                expected,
            });
        }
        for (key, expected) in [("sensor_width", width), ("sensor_height", height)] {
            if let Some(declared) = channel.metadata.get(key) {
                let context = format!("channel {}", channel.topic);
                let parsed = parse_metadata_u32(&context, key, declared)?;
                if parsed != expected {
                    return Err(ReplayIndexError::ChannelGeometryMismatch {
                        topic: channel.topic.clone(),
                        key,
                        declared: parsed,
                        expected,
                    });
                }
            }
        }
    }
    if !assigned.has_all_required() {
        return Err(ReplayIndexError::MissingRequiredChannel);
    }
    if channel_ids.len() != statistics.channel_count as usize {
        return Err(ReplayIndexError::ChannelCountMismatch {
            declared: statistics.channel_count as usize,
            actual: channel_ids.len(),
        });
    }
    if summary.schemas.len() != statistics.schema_count as usize {
        return Err(ReplayIndexError::SchemaCountMismatch {
            declared: statistics.schema_count as usize,
            actual: summary.schemas.len(),
        });
    }
    let mut chunks = summary.chunk_indexes.clone();
    chunks.sort_by_key(|index| index.chunk_start_offset);
    if chunks.len() != statistics.chunk_count as usize {
        return Err(ReplayIndexError::ChunkCountMismatch {
            declared: statistics.chunk_count as usize,
            actual: chunks.len(),
        });
    }
    if chunks.is_empty() {
        return Err(ReplayIndexError::NoChunks);
    }
    let mut previous_chunk_end = 8_u64;
    for (ordinal, index) in chunks.iter().enumerate() {
        if index.chunk_start_offset < previous_chunk_end {
            return Err(ReplayIndexError::OverlappingChunk { ordinal });
        }
        let chunk_end = index
            .chunk_start_offset
            .checked_add(index.chunk_length)
            .ok_or(ReplayIndexError::ChunkLengthOverflow { ordinal })?;
        if chunk_end > data_end_offset {
            return Err(ReplayIndexError::ChunkOutsideDataSection { ordinal });
        }
        previous_chunk_end = chunk_end;
    }
    Ok(SourceInspection {
        summary,
        statistics,
        geometry,
        expected_events,
        expected_triggers,
        chunks,
        channel_slots: assigned,
        data_end_offset,
        data_end_start,
        declared_crc,
        elapsed: started.elapsed(),
    })
}

fn decode_and_validate(
    path: &Path,
    mmap: &[u8],
    inspection: &SourceInspection,
    pool: &ThreadPool,
) -> Result<DecodedIndex, ReplayIndexError> {
    let crc_file = File::open(path).map_err(|source| ReplayIndexError::OpenSource { source })?;
    let data_end_offset = inspection.data_end_offset;
    let crc_handle = thread::spawn(move || {
        let start = Instant::now();
        let result = buffered_crc(crc_file, data_end_offset, CRC_BUFFER_BYTES);
        (result, start.elapsed())
    });
    let index = decode_all(
        mmap,
        &inspection.summary,
        &inspection.chunks,
        inspection.geometry,
        pool,
    )?;
    let Ok((crc_result, crc_elapsed)) = crc_handle.join() else {
        return Err(ReplayIndexError::CrcWorkerPanicked);
    };
    let (crc_value, crc_bytes_read, _) = crc_result?;
    if crc_bytes_read != inspection.data_end_offset {
        return Err(ReplayIndexError::CrcReadLengthMismatch {
            read: crc_bytes_read,
            expected: inspection.data_end_offset,
        });
    }
    let self_check_len = inspection.data_end_start.min(CRC_SELF_CHECK_BYTES);
    let (self_check_buffered, _, _) = buffered_crc(
        File::open(path).map_err(|source| ReplayIndexError::OpenSource { source })?,
        u64::try_from(self_check_len)?,
        CRC_BUFFER_BYTES,
    )?;
    let self_check_bytes =
        mmap.get(..self_check_len)
            .ok_or_else(|| ReplayIndexError::TruncatedSource {
                detail: "MCAP CRC self-check range is outside the file".into(),
            })?;
    let self_check_direct = crc32fast::hash(self_check_bytes);
    if self_check_buffered != self_check_direct {
        return Err(ReplayIndexError::CrcSelfCheckMismatch);
    }
    if inspection.declared_crc != 0 && crc_value != inspection.declared_crc {
        return Err(ReplayIndexError::CrcMismatch {
            declared: inspection.declared_crc,
            calculated: crc_value,
        });
    }
    let totals = aggregate_totals(&index.chunks, inspection)?;
    Ok(DecodedIndex {
        index,
        totals,
        crc_value,
        crc_elapsed,
    })
}

fn aggregate_totals(
    chunks: &[ChunkSummary],
    inspection: &SourceInspection,
) -> Result<IndexTotals, ReplayIndexError> {
    let mut message_count = 0_u64;
    let mut event_count = 0_u64;
    let mut trigger_count = 0_u64;
    let mut channel_messages = ChannelMessageCounts::default();
    let mut first_event_us: Option<u64> = None;
    let mut last_event_us: Option<u64> = None;
    let mut first_trigger_us: Option<u64> = None;
    let mut last_trigger_us: Option<u64> = None;
    let mut previous_event_us = None;
    let mut previous_trigger_us = None;
    for chunk in chunks {
        message_count += chunk.message_count;
        event_count += chunk.event_count;
        trigger_count += chunk.trigger_count;
        for slot in ChannelSlot::ALL {
            channel_messages.add(slot, chunk.channel_messages.get(slot));
        }
        if let (Some(first), Some(last)) = (chunk.first_event_us, chunk.last_event_us) {
            if previous_event_us.is_some_and(|previous| first < previous) {
                return Err(ReplayIndexError::EventSensorTimestampsRegress {
                    chunk_ordinal: chunk.ordinal,
                });
            }
            previous_event_us = Some(last);
            first_event_us = Some(first_event_us.map_or(first, |value| value.min(first)));
            last_event_us = Some(last_event_us.map_or(last, |value| value.max(last)));
        }
        if let (Some(first), Some(last)) = (chunk.first_trigger_us, chunk.last_trigger_us) {
            if previous_trigger_us.is_some_and(|previous| first < previous) {
                return Err(ReplayIndexError::TriggerSensorTimestampsRegress {
                    chunk_ordinal: chunk.ordinal,
                });
            }
            previous_trigger_us = Some(last);
            first_trigger_us = Some(first_trigger_us.map_or(first, |value| value.min(first)));
            last_trigger_us = Some(last_trigger_us.map_or(last, |value| value.max(last)));
        }
    }
    if message_count != inspection.statistics.message_count {
        return Err(ReplayIndexError::MessageCountMismatch {
            decoded: message_count,
            declared: inspection.statistics.message_count,
        });
    }
    let mut channel_message_counts = BTreeMap::new();
    let mut activity: BTreeMap<u64, (u64, u64)> = BTreeMap::new();
    for chunk in chunks {
        for (&bucket, &(on, off)) in &chunk.activity {
            if !activity.contains_key(&bucket) && activity.len() >= MAX_ACTIVITY_BUCKETS {
                return Err(ReplayIndexError::ActivityBudgetExceeded {
                    limit: MAX_ACTIVITY_BUCKETS,
                });
            }
            let entry = activity.entry(bucket).or_default();
            entry.0 = entry.0.saturating_add(on);
            entry.1 = entry.1.saturating_add(off);
        }
    }
    for slot in ChannelSlot::ALL {
        let Some(channel_id) = inspection.channel_slots.get(slot) else {
            continue;
        };
        let decoded = channel_messages.get(slot);
        let declared = inspection
            .statistics
            .channel_message_counts
            .get(&channel_id)
            .copied()
            .unwrap_or(0);
        if decoded != declared {
            return Err(ReplayIndexError::ChannelMessageCountMismatch {
                channel_id,
                decoded,
                declared,
            });
        }
        channel_message_counts.insert(channel_id, decoded);
    }
    if event_count != inspection.expected_events {
        return Err(ReplayIndexError::EventCountMismatch {
            decoded: event_count,
            expected: inspection.expected_events,
        });
    }
    if trigger_count != inspection.expected_triggers {
        return Err(ReplayIndexError::TriggerCountMismatch {
            decoded: trigger_count,
            expected: inspection.expected_triggers,
        });
    }
    let sensor_start_us = match (first_event_us, first_trigger_us) {
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => return Err(ReplayIndexError::NoSensorMessages),
    };
    let sensor_end_us = match (last_event_us, last_trigger_us) {
        (Some(a), Some(b)) => a.max(b),
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => return Err(ReplayIndexError::NoSensorMessages),
    };
    Ok(IndexTotals {
        message_count,
        event_count,
        trigger_count,
        channel_messages: channel_message_counts,
        sensor_start_us,
        sensor_end_us,
        activity,
    })
}

pub fn inspect_replay_index(bytes: &[u8]) -> Result<ReplayIndexFileSummary, ReplayIndexError> {
    validate_replay_index_bytes(bytes).map_err(ReplayIndexError::from)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SourceIdentity {
    dev: u64,
    ino: u64,
    size: u64,
    mtime_ns: u64,
    ctime_ns: u64,
}

fn source_identity(path: &Path) -> Result<SourceIdentity, ReplayIndexError> {
    let metadata =
        fs::metadata(path).map_err(|source| ReplayIndexError::InspectSource { source })?;
    Ok(SourceIdentity {
        dev: metadata.dev(),
        ino: metadata.ino(),
        size: metadata.size(),
        mtime_ns: unix_ns(metadata.mtime(), metadata.mtime_nsec(), "mtime")?,
        ctime_ns: unix_ns(metadata.ctime(), metadata.ctime_nsec(), "ctime")?,
    })
}

fn unix_ns(seconds: i64, nanos: i64, field: &'static str) -> Result<u64, ReplayIndexError> {
    let seconds =
        u64::try_from(seconds).map_err(|source| ReplayIndexError::NegativeSourceTimestamp {
            field,
            value: seconds,
            source,
        })?;
    let nanos =
        u64::try_from(nanos).map_err(|source| ReplayIndexError::NegativeSourceTimestamp {
            field,
            value: nanos,
            source,
        })?;
    seconds
        .checked_mul(1_000_000_000)
        .and_then(|base| base.checked_add(nanos))
        .ok_or(ReplayIndexError::SourceTimestampOverflow { field })
}

struct IndexFile<'a> {
    source: SourceIdentity,
    chunks: &'a [ChunkSummary],
    channel_messages: &'a BTreeMap<u16, u64>,
    data_end_offset: u64,
    declared_crc: u32,
    calculated_crc: u32,
    declared_crc_present: bool,
    sensor_start_us: u64,
    sensor_end_us: u64,
    message_count: u64,
    event_count: u64,
    trigger_count: u64,
    activity: &'a BTreeMap<u64, (u64, u64)>,
}

fn replay_index_parent(output: &Path) -> &Path {
    output
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn sync_replay_index_directory(output: &Path) -> Result<(), ReplayIndexError> {
    File::open(replay_index_parent(output))
        .and_then(|directory| directory.sync_all())
        .map_err(|source| ReplayIndexError::SyncDirectory { source })
}

fn cleanup_failed_output(output: &Path, primary: ReplayIndexError) -> ReplayIndexError {
    let mut cleanup_error = match fs::remove_file(output) {
        Ok(()) => None,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(source) => Some(ReplayIndexError::CleanupOutput {
            destination: output.to_path_buf(),
            source,
        }),
    };
    if cleanup_error.is_none()
        && let Err(source) =
            File::open(replay_index_parent(output)).and_then(|directory| directory.sync_all())
    {
        cleanup_error = Some(ReplayIndexError::CleanupDirectory { source });
    }
    match cleanup_error {
        Some(cleanup) => ReplayIndexError::CleanupFailed {
            primary: Box::new(primary),
            cleanup: Box::new(cleanup),
        },
        None => primary,
    }
}

fn write_index_file(
    output: &Path,
    index: IndexFile<'_>,
    validate_source: impl FnOnce() -> Result<(), ReplayIndexError>,
) -> Result<(), ReplayIndexError> {
    let entry_count = index
        .chunks
        .iter()
        .map(|chunk| chunk.entries.len())
        .sum::<usize>();
    let entries_len = entry_count
        .checked_mul(REPLAY_INDEX_ENTRY_BYTES)
        .ok_or(ReplayIndexError::EntrySectionLengthOverflow { entry_count })?;
    let mut entries = Vec::with_capacity(entries_len);
    for chunk in index.chunks {
        for entry in &chunk.entries {
            entry.encode_into(&mut entries);
        }
    }
    if entries.len() != entries_len {
        return Err(ReplayIndexError::EntrySectionSizeMismatch {
            expected: entries_len,
            actual: entries.len(),
        });
    }
    let activity = encode_replay_index_activity_bins(
        index.activity,
        index.sensor_start_us,
        index.sensor_end_us,
    );
    let header = ReplayIndexHeader::from_fields(
        ReplayIndexHeaderFields {
            source_size: index.source.size,
            source_mtime_ns: index.source.mtime_ns,
            source_ctime_ns: index.source.ctime_ns,
            source_device: index.source.dev,
            source_inode: index.source.ino,
            data_end_offset: index.data_end_offset,
            declared_crc: index.declared_crc,
            calculated_crc: index.calculated_crc,
            declared_crc_present: index.declared_crc_present,
            chunk_count: index.chunks.len() as u32,
            entry_count: entry_count as u64,
            message_count: index.message_count,
            event_count: index.event_count,
            trigger_count: index.trigger_count,
            sensor_start_us: index.sensor_start_us,
            sensor_end_us: index.sensor_end_us,
            channel_count: index.channel_messages.len() as u32,
        },
        &entries,
        &activity,
    )
    .encode();
    let mut channels =
        Vec::with_capacity(index.channel_messages.len() * REPLAY_INDEX_CHANNEL_BYTES);
    for (channel_id, count) in index.channel_messages {
        channels.extend_from_slice(&encode_replay_index_channel(*channel_id, *count));
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)
        .map_err(|source| {
            if source.kind() == std::io::ErrorKind::AlreadyExists {
                ReplayIndexError::DestinationExists {
                    destination: output.to_path_buf(),
                }
            } else {
                ReplayIndexError::CreateOutput { source }
            }
        })?;
    let write_result = file
        .write_all(&header)
        .and_then(|()| file.write_all(&entries))
        .and_then(|()| file.write_all(&channels))
        .and_then(|()| file.write_all(&activity))
        .map_err(|source| ReplayIndexError::WriteOutput { source });
    let sync_result = if write_result.is_ok() {
        file.sync_all()
            .map_err(|source| ReplayIndexError::SyncOutput { source })
    } else {
        Ok(())
    };
    drop(file);
    if let Err(error) = write_result {
        return Err(cleanup_failed_output(output, error));
    }
    if let Err(error) = sync_result {
        return Err(cleanup_failed_output(output, error));
    }
    if let Err(error) = validate_source() {
        return Err(cleanup_failed_output(output, error));
    }
    if let Err(error) = sync_replay_index_directory(output) {
        return Err(cleanup_failed_output(output, error));
    }
    Ok(())
}

fn read_metadata(
    mmap: &[u8],
    summary: &Summary,
) -> Result<BTreeMap<String, BTreeMap<String, String>>, ReplayIndexError> {
    let mut result = BTreeMap::new();
    for index in &summary.metadata_indexes {
        let header_start = usize::try_from(index.offset)
            .map_err(|source| ReplayIndexError::MetadataOffsetInvalid { source })?;
        let body_start = header_start
            .checked_add(RECORD_HEADER_BYTES)
            .ok_or(ReplayIndexError::MetadataHeaderOverflow)?;
        if body_start > mmap.len() {
            return Err(ReplayIndexError::MetadataOutsideFile);
        }
        let opcode = mmap
            .get(header_start)
            .copied()
            .ok_or(ReplayIndexError::MetadataOutsideFile)?;
        let header_length_start = header_start
            .checked_add(1)
            .ok_or(ReplayIndexError::MetadataHeaderOverflow)?;
        let length = u64_at(mmap, header_length_start, "MCAP metadata record header")?;
        let length_usize = usize::try_from(length)
            .map_err(|source| ReplayIndexError::MetadataLengthInvalid { source })?;
        let record_end = body_start
            .checked_add(length_usize)
            .ok_or(ReplayIndexError::MetadataRecordEndOverflow)?;
        let expected_length = length
            .checked_add(RECORD_HEADER_BYTES as u64)
            .ok_or(ReplayIndexError::MetadataRecordEndOverflow)?;
        if record_end > mmap.len() || index.length != expected_length {
            return Err(ReplayIndexError::MetadataLengthMismatch);
        }
        let record_bytes = mmap
            .get(body_start..record_end)
            .ok_or(ReplayIndexError::MetadataOutsideFile)?;
        let record = parse_record(opcode, record_bytes)
            .map_err(|source| ReplayIndexError::MalformedMetadataRecord { source })?;
        let Record::Metadata(metadata) = record else {
            return Err(ReplayIndexError::MetadataRecordNotMetadata);
        };
        if result
            .insert(metadata.name.clone(), metadata.metadata.clone())
            .is_some()
        {
            return Err(ReplayIndexError::DuplicateMetadata {
                name: metadata.name,
            });
        }
    }
    Ok(result)
}

fn parse_metadata_u32(
    context: &str,
    key: &'static str,
    encoded: &str,
) -> Result<u32, ReplayIndexError> {
    encoded
        .parse::<u32>()
        .map_err(|source| ReplayIndexError::InvalidMetadataInteger {
            context: context.to_owned(),
            key,
            value: encoded.to_owned(),
            source,
        })
}

fn metadata_u32(
    metadata: &BTreeMap<String, String>,
    key: &'static str,
) -> Result<u32, ReplayIndexError> {
    let encoded = metadata
        .get(key)
        .ok_or(ReplayIndexError::MissingRunStatsField { key })?;
    parse_metadata_u32("run_stats", key, encoded)
}

fn metadata_u64(
    metadata: &BTreeMap<String, String>,
    key: &'static str,
) -> Result<u64, ReplayIndexError> {
    let encoded = metadata
        .get(key)
        .ok_or(ReplayIndexError::MissingRunStatsField { key })?;
    encoded
        .parse::<u64>()
        .map_err(|source| ReplayIndexError::InvalidMetadataInteger {
            context: "run_stats".to_owned(),
            key,
            value: encoded.clone(),
            source,
        })
}

fn decode_all(
    mmap: &[u8],
    summary: &Summary,
    chunks: &[ChunkIndex],
    geometry: Geometry,
    pool: &ThreadPool,
) -> Result<DecodeRun, ReplayIndexError> {
    let first_chunk_start = Instant::now();
    let first_index = chunks.first().ok_or(ReplayIndexError::NoChunks)?;
    let first_chunk = decode_chunk(mmap, summary, first_index, geometry, 0)?;
    let first_chunk_elapsed = first_chunk_start.elapsed();
    let start = Instant::now();
    let decoded_chunks = pool.install(|| {
        chunks
            .par_iter()
            .enumerate()
            .map(|(ordinal, index)| decode_chunk(mmap, summary, index, geometry, ordinal))
            .collect::<Result<Vec<_>, ReplayIndexError>>()
    })?;
    let elapsed = start.elapsed();
    if decoded_chunks
        .first()
        .is_none_or(|chunk| chunk != &first_chunk)
    {
        return Err(ReplayIndexError::FirstChunkDecodeDisagrees);
    }
    Ok(DecodeRun {
        chunks: decoded_chunks,
        first_chunk_elapsed,
        elapsed,
    })
}

fn decode_chunk(
    mmap: &[u8],
    summary: &Summary,
    index: &ChunkIndex,
    geometry: Geometry,
    ordinal: usize,
) -> Result<ChunkSummary, ReplayIndexError> {
    validate_chunk_record(mmap, index, ordinal)?;
    let chunk_ordinal = u32::try_from(ordinal)
        .map_err(|source| ReplayIndexError::ChunkOrdinalOutOfRange { source })?;
    let mut result = ChunkSummary {
        ordinal,
        ..ChunkSummary::default()
    };
    let message_indexes: HashMap<u16, Vec<MessageIndexEntry>> =
        if index.message_index_offsets.is_empty() {
            let mut messages = summary
                .stream_chunk(mmap, index)
                .map_err(|source| ReplayIndexError::ChunkStream { ordinal, source })?;
            match messages.next() {
                None => HashMap::new(),
                Some(Ok(_)) => {
                    return Err(ReplayIndexError::ChunkMissingMessageIndex { ordinal });
                }
                Some(Err(source)) => {
                    return Err(ReplayIndexError::ChunkDecode { ordinal, source });
                }
            }
        } else {
            summary
                .read_message_indexes(mmap, index)
                .map_err(|source| ReplayIndexError::ChunkMessageIndexes { ordinal, source })?
                .into_iter()
                .map(|(channel, mut entries)| {
                    entries.sort_by_key(|entry| entry.offset);
                    (channel.id, entries)
                })
                .collect()
        };
    let mut message_positions: HashMap<u16, usize> = HashMap::new();
    let mut log_start = None;
    let mut log_end = None;
    let mut messages = summary
        .stream_chunk(mmap, index)
        .map_err(|source| ReplayIndexError::ChunkStream { ordinal, source })?;
    for message in &mut messages {
        let message =
            message.map_err(|source| ReplayIndexError::ChunkDecode { ordinal, source })?;
        if message.channel.schema.is_none() {
            return Err(ReplayIndexError::MessageWithoutSchema { ordinal });
        }
        if message.log_time < index.message_start_time || message.log_time > index.message_end_time
        {
            return Err(ReplayIndexError::MessageTimeOutOfBounds {
                ordinal,
                log_time: message.log_time,
                start: index.message_start_time,
                end: index.message_end_time,
            });
        }
        log_start =
            Some(log_start.map_or(message.log_time, |value: u64| value.min(message.log_time)));
        log_end = Some(log_end.map_or(message.log_time, |value: u64| value.max(message.log_time)));
        let slot = ChannelSlot::from_topic(&message.channel.topic).ok_or_else(|| {
            ReplayIndexError::ChunkUnsupportedChannel {
                ordinal,
                topic: message.channel.topic.clone(),
            }
        })?;
        let message_ordinal = u32::try_from(result.message_count)
            .map_err(|source| ReplayIndexError::MessageOrdinalOverflow { ordinal, source })?;
        let position = message_positions.entry(message.channel.id).or_insert(0);
        let index_entry = message_indexes
            .get(&message.channel.id)
            .and_then(|entries| entries.get(*position))
            .ok_or(ReplayIndexError::MissingMessageIndex { ordinal })?;
        *position += 1;
        if index_entry.log_time != message.log_time {
            return Err(ReplayIndexError::MessageLogTimeMismatch {
                ordinal,
                index_log_time: index_entry.log_time,
                message_log_time: message.log_time,
            });
        }
        let message_offset = u32::try_from(index_entry.offset)
            .map_err(|source| ReplayIndexError::MessageOffsetOverflow { ordinal, source })?;
        result.message_count += 1;
        result.channel_messages.increment(slot);
        match slot {
            ChannelSlot::Events => {
                if let Some(batch) = decode_event_batch(&message.data, geometry, ordinal)? {
                    if result
                        .last_event_us
                        .is_some_and(|previous| batch.first_us < previous)
                    {
                        return Err(ReplayIndexError::ChunkEventTimestampsRegress { ordinal });
                    }
                    result.event_count += batch.count;
                    result.first_event_us = Some(
                        result
                            .first_event_us
                            .map_or(batch.first_us, |value| value.min(batch.first_us)),
                    );
                    result.last_event_us = Some(
                        result
                            .last_event_us
                            .map_or(batch.last_us, |value| value.max(batch.last_us)),
                    );
                    result.entries.push(IndexEntry {
                        sensor_start_us: batch.first_us,
                        sensor_end_us: batch.last_us,
                        log_time_ns: message.log_time,
                        chunk_ordinal,
                        message_ordinal,
                        message_offset,
                        sequence: message.sequence,
                        channel_id: message.channel.id,
                        kind: 1,
                        on_count: batch.on_count,
                        off_count: batch.off_count,
                    });
                    for (bucket, on, off) in batch.activity {
                        if !result.activity.contains_key(&bucket)
                            && result.activity.len() >= MAX_ACTIVITY_BUCKETS
                        {
                            return Err(ReplayIndexError::ChunkActivityBudgetExceeded { ordinal });
                        }
                        let activity = result.activity.entry(bucket).or_default();
                        activity.0 = activity.0.saturating_add(on);
                        activity.1 = activity.1.saturating_add(off);
                    }
                }
            }
            ChannelSlot::Triggers => {
                if let Some(batch) = decode_trigger_batch(&message.data, ordinal)? {
                    if result
                        .last_trigger_us
                        .is_some_and(|previous| batch.first_us < previous)
                    {
                        return Err(ReplayIndexError::ChunkTriggerTimestampsRegress { ordinal });
                    }
                    result.trigger_count += batch.count;
                    result.first_trigger_us = Some(
                        result
                            .first_trigger_us
                            .map_or(batch.first_us, |value| value.min(batch.first_us)),
                    );
                    result.last_trigger_us = Some(
                        result
                            .last_trigger_us
                            .map_or(batch.last_us, |value| value.max(batch.last_us)),
                    );
                    result.entries.push(IndexEntry {
                        sensor_start_us: batch.first_us,
                        sensor_end_us: batch.last_us,
                        log_time_ns: message.log_time,
                        chunk_ordinal,
                        message_ordinal,
                        message_offset,
                        sequence: message.sequence,
                        channel_id: message.channel.id,
                        kind: 2,
                        on_count: 0,
                        off_count: 0,
                    });
                }
            }
            ChannelSlot::Rates => validate_rate_batch(&message.data, ordinal)?,
            ChannelSlot::Frames => validate_frame_batch(&message.data, geometry, ordinal)?,
            ChannelSlot::Piezo => {
                native_stream_types::decode_piezo_batch(&message.data)
                    .map_err(|source| ReplayIndexError::ChunkPiezoPayload { ordinal, source })?;
            }
            ChannelSlot::Lvdt => validate_lvdt_batch(&message.data, ordinal)?,
            ChannelSlot::ClockAnchors => {
                ClockAnchor::decode(&message.data).map_err(|source| {
                    ReplayIndexError::ChunkClockAnchorPayload { ordinal, source }
                })?;
            }
        }
    }
    let observed_bounds = if result.message_count == 0 {
        (0, 0)
    } else {
        match (log_start, log_end) {
            (Some(start), Some(end)) => (start, end),
            _ => {
                return Err(ReplayIndexError::ChunkMessageBoundsUnavailable { ordinal });
            }
        }
    };
    if observed_bounds != (index.message_start_time, index.message_end_time) {
        return Err(ReplayIndexError::ChunkLogBoundsMismatch {
            ordinal,
            observed_start: observed_bounds.0,
            observed_end: observed_bounds.1,
            index_start: index.message_start_time,
            index_end: index.message_end_time,
        });
    }
    Ok(result)
}

fn validate_chunk_record(
    mmap: &[u8],
    index: &ChunkIndex,
    ordinal: usize,
) -> Result<(), ReplayIndexError> {
    let start = usize::try_from(index.chunk_start_offset)
        .map_err(|source| ReplayIndexError::ChunkRecordOffsetInvalid { ordinal, source })?;
    let end_u64 = index
        .chunk_start_offset
        .checked_add(index.chunk_length)
        .ok_or(ReplayIndexError::ChunkRecordEndOverflow { ordinal })?;
    let end = usize::try_from(end_u64)
        .map_err(|source| ReplayIndexError::ChunkRecordEndInvalid { ordinal, source })?;
    if start < 8
        || end > mmap.len()
        || end
            .checked_sub(start)
            .is_none_or(|length| length < RECORD_HEADER_BYTES)
    {
        return Err(ReplayIndexError::ChunkRecordOutsideFile { ordinal });
    }
    let opcode = mmap
        .get(start)
        .copied()
        .ok_or(ReplayIndexError::ChunkRecordOutsideFile { ordinal })?;
    if opcode != op::CHUNK {
        return Err(ReplayIndexError::ChunkRecordNotChunk { ordinal });
    }
    let header_offset = start
        .checked_add(1)
        .ok_or(ReplayIndexError::ChunkRecordOutsideFile { ordinal })?;
    let length = u64_at(mmap, header_offset, "MCAP chunk record header")?;
    if length.checked_add(RECORD_HEADER_BYTES as u64) != Some(index.chunk_length) {
        return Err(ReplayIndexError::ChunkRecordLengthMismatch { ordinal });
    }
    let record_start = start
        .checked_add(RECORD_HEADER_BYTES)
        .ok_or(ReplayIndexError::ChunkRecordOutsideFile { ordinal })?;
    let record_bytes = mmap
        .get(record_start..end)
        .ok_or(ReplayIndexError::ChunkRecordOutsideFile { ordinal })?;
    let record = parse_record(op::CHUNK, record_bytes)
        .map_err(|source| ReplayIndexError::ChunkRecordMalformed { ordinal, source })?;
    let Record::Chunk { header, .. } = record else {
        return Err(ReplayIndexError::ChunkRecordWrongType { ordinal });
    };
    if header.compression != index.compression
        || header.compressed_size != index.compressed_size
        || header.uncompressed_size != index.uncompressed_size
        || header.message_start_time != index.message_start_time
        || header.message_end_time != index.message_end_time
    {
        return Err(ReplayIndexError::ChunkHeaderMismatch { ordinal });
    }
    Ok(())
}

fn decode_event_batch(
    data: &[u8],
    geometry: Geometry,
    ordinal: usize,
) -> Result<Option<EventBatchSummary>, ReplayIndexError> {
    if data.len() < 16 || data.get(..4).is_none_or(|magic| magic != b"EVB1") {
        return Err(ReplayIndexError::EventInvalidHeader { ordinal });
    }
    let count = u32_at(data, 4, "EVB1 event count")?;
    let count = usize::try_from(count)
        .map_err(|source| ReplayIndexError::EventCountInvalid { ordinal, source })?;
    if count > MAX_BATCH_EVENTS {
        return Err(ReplayIndexError::EventBatchTooLarge {
            ordinal,
            count,
            limit: MAX_BATCH_EVENTS,
        });
    }
    let expected_len = count
        .checked_mul(10)
        .and_then(|length| length.checked_add(16))
        .ok_or(ReplayIndexError::EventPayloadLengthOverflow { ordinal })?;
    if data.len() != expected_len {
        return Err(ReplayIndexError::EventLengthMismatch {
            ordinal,
            count,
            expected: expected_len,
            actual: data.len(),
        });
    }
    let base_us = u64_at(data, 8, "EVB1 event timestamp base")?;
    if count == 0 {
        if base_us != 0 {
            return Err(ReplayIndexError::EventEmptyBatchBase { ordinal });
        }
        return Ok(None);
    }
    let records = data
        .get(16..)
        .ok_or(ReplayIndexError::EventPayloadLengthOverflow { ordinal })?;
    let mut previous_delta = 0_u32;
    let mut first_delta = 0_u32;
    let mut last_delta = 0_u32;
    let mut on_count = 0_u32;
    let mut off_count = 0_u32;
    let mut activity: Vec<(u64, u64, u64)> = Vec::new();
    let mut activity_bucket = u64::MAX;
    let mut activity_on = 0_u64;
    let mut activity_off = 0_u64;
    for (record_ordinal, record) in records.as_chunks::<10>().0.iter().enumerate() {
        let [d0, d1, d2, d3, x0, x1, y0, y1, polarity, padding] = *record;
        let delta = u32::from_le_bytes([d0, d1, d2, d3]);
        let x = u16::from_le_bytes([x0, x1]);
        let y = u16::from_le_bytes([y0, y1]);
        if polarity > 1 || padding != 0 {
            return Err(ReplayIndexError::EventInvalidPolarity { ordinal });
        }
        if polarity == 1 {
            on_count += 1;
        } else {
            off_count += 1;
        }
        let absolute_us = base_us
            .checked_add(u64::from(delta))
            .ok_or(ReplayIndexError::EventTimestampOverflow { ordinal })?;
        let bucket = absolute_us / ACTIVITY_BUCKET_US;
        if bucket != activity_bucket {
            if activity_bucket != u64::MAX {
                activity.push((activity_bucket, activity_on, activity_off));
            }
            activity_bucket = bucket;
            activity_on = 0;
            activity_off = 0;
        }
        if polarity == 1 {
            activity_on += 1;
        } else {
            activity_off += 1;
        }
        if u32::from(x) >= geometry.width() || u32::from(y) >= geometry.height() {
            return Err(ReplayIndexError::EventCoordinateOutOfBounds {
                ordinal,
                x,
                y,
                width: geometry.width(),
                height: geometry.height(),
            });
        }
        if record_ordinal > 0 && delta < previous_delta {
            return Err(ReplayIndexError::EventTimestampsRegress { ordinal });
        }
        if record_ordinal == 0 {
            first_delta = delta;
        }
        previous_delta = delta;
        last_delta = delta;
    }
    if activity_bucket != u64::MAX {
        activity.push((activity_bucket, activity_on, activity_off));
    }
    let last_us = base_us
        .checked_add(u64::from(last_delta))
        .ok_or(ReplayIndexError::EventTimestampOverflow { ordinal })?;
    let first_us = base_us
        .checked_add(u64::from(first_delta))
        .ok_or(ReplayIndexError::EventTimestampOverflow { ordinal })?;
    Ok(Some(EventBatchSummary {
        count: count as u64,
        first_us,
        last_us,
        on_count,
        off_count,
        activity,
    }))
}

fn decode_trigger_batch(
    data: &[u8],
    ordinal: usize,
) -> Result<Option<TriggerBatchSummary>, ReplayIndexError> {
    if data.len() < 8 || data.get(..4).is_none_or(|magic| magic != b"TRG1") {
        return Err(ReplayIndexError::TriggerInvalidHeader { ordinal });
    }
    let count = u32_at(data, 4, "TRG1 trigger count")?;
    let count = usize::try_from(count)
        .map_err(|source| ReplayIndexError::TriggerCountInvalid { ordinal, source })?;
    if count > MAX_BATCH_EVENTS {
        return Err(ReplayIndexError::TriggerBatchTooLarge {
            ordinal,
            count,
            limit: MAX_BATCH_EVENTS,
        });
    }
    let expected_len = count
        .checked_mul(10)
        .and_then(|length| length.checked_add(8))
        .ok_or(ReplayIndexError::TriggerPayloadLengthOverflow { ordinal })?;
    if data.len() != expected_len {
        return Err(ReplayIndexError::TriggerLengthMismatch {
            ordinal,
            count,
            expected: expected_len,
            actual: data.len(),
        });
    }
    if count == 0 {
        return Ok(None);
    }
    let records = data
        .get(8..)
        .ok_or(ReplayIndexError::TriggerPayloadLengthOverflow { ordinal })?;
    let mut previous_us = None;
    let mut first_us = 0_u64;
    let mut last_us = 0_u64;
    for (record_ordinal, record) in records.as_chunks::<10>().0.iter().enumerate() {
        let [t0, t1, t2, t3, t4, t5, t6, t7, _, rising] = *record;
        let timestamp_us = u64::from_le_bytes([t0, t1, t2, t3, t4, t5, t6, t7]);
        if rising > 1 {
            return Err(ReplayIndexError::TriggerInvalidRising { ordinal });
        }
        if previous_us.is_some_and(|previous| timestamp_us < previous) {
            return Err(ReplayIndexError::TriggerTimestampsRegress { ordinal });
        }
        if record_ordinal == 0 {
            first_us = timestamp_us;
        }
        previous_us = Some(timestamp_us);
        last_us = timestamp_us;
    }
    Ok(Some(TriggerBatchSummary {
        count: count as u64,
        first_us,
        last_us,
    }))
}

fn validate_rate_batch(data: &[u8], ordinal: usize) -> Result<(), ReplayIndexError> {
    if data.len() < 8 || data.get(..4).is_none_or(|magic| magic != b"RTE1") {
        return Err(ReplayIndexError::RateInvalidHeader { ordinal });
    }
    let count = u32_at(data, 4, "RTE1 rate count")?;
    let count = usize::try_from(count)
        .map_err(|source| ReplayIndexError::RateCountInvalid { ordinal, source })?;
    if count > MAX_BATCH_EVENTS {
        return Err(ReplayIndexError::RateBatchTooLarge {
            ordinal,
            count,
            limit: MAX_BATCH_EVENTS,
        });
    }
    let expected_len = count
        .checked_mul(24)
        .and_then(|length| length.checked_add(8))
        .ok_or(ReplayIndexError::RatePayloadLengthOverflow { ordinal })?;
    if data.len() != expected_len {
        return Err(ReplayIndexError::RateLengthMismatch { ordinal });
    }
    let records = data
        .get(8..)
        .ok_or(ReplayIndexError::RateLengthMismatch { ordinal })?;
    for record in records.as_chunks::<24>().0 {
        for offset in [8, 12, 16, 20] {
            let value = f32_at(record, offset, "RTE1 rate value")?;
            if !value.is_finite() || value < 0.0 {
                return Err(ReplayIndexError::RateInvalidValue { ordinal });
            }
        }
    }
    Ok(())
}

fn validate_lvdt_batch(data: &[u8], ordinal: usize) -> Result<(), ReplayIndexError> {
    native_stream_types::decode_lvdt_batch(data)
        .map(|_| ())
        .map_err(|source| ReplayIndexError::ChunkLvdtPayload { ordinal, source })
}

fn validate_frame_batch(
    data: &[u8],
    geometry: Geometry,
    ordinal: usize,
) -> Result<(), ReplayIndexError> {
    if data.len() < 16 || data.get(..4).is_none_or(|magic| magic != b"FRM1") {
        return Err(ReplayIndexError::FrameInvalidHeader { ordinal });
    }
    let width = u16_at(data, 12, "FRM1 frame width")?;
    let height = u16_at(data, 14, "FRM1 frame height")?;
    let frame =
        SensorGeometry::new_bounded(u32::from(width), u32::from(height), UINT16_SENSOR_BOUNDS)
            .map_err(|source| ReplayIndexError::FrameGeometryInvalid { ordinal, source })?;
    if !frame.fits_within(geometry.0) {
        return Err(ReplayIndexError::FrameGeometryOutOfBounds { ordinal });
    }
    let expected_len = frame
        .pixel_count_usize()
        .map_err(|source| ReplayIndexError::FrameGeometryInvalid { ordinal, source })?
        .checked_mul(3)
        .and_then(|bytes| bytes.checked_add(16))
        .ok_or(ReplayIndexError::FramePayloadLengthOverflow { ordinal })?;
    if data.len() != expected_len {
        return Err(ReplayIndexError::FrameLengthMismatch { ordinal });
    }
    Ok(())
}

fn buffered_crc(
    mut file: File,
    length: u64,
    buffer_bytes: usize,
) -> Result<(u32, u64, Duration), ReplayIndexError> {
    if buffer_bytes == 0 {
        return Err(ReplayIndexError::CrcBufferZero);
    }
    file.seek(SeekFrom::Start(0))
        .map_err(|source| ReplayIndexError::CrcSeek { source })?;
    let mut buffer = vec![0_u8; buffer_bytes];
    let mut hasher = Hasher::new();
    let mut remaining = length;
    let mut bytes_read = 0_u64;
    let start = Instant::now();
    while remaining > 0 {
        let capacity = u64::try_from(buffer.len())
            .map_err(|source| ReplayIndexError::CrcBufferCapacityInvalid { source })?;
        let take = usize::try_from(remaining.min(capacity))
            .map_err(|source| ReplayIndexError::CrcReadLengthInvalid { source })?;
        let buffer_len = buffer.len();
        let input = buffer
            .get_mut(..take)
            .ok_or(ReplayIndexError::CrcBufferRange {
                len: buffer_len,
                requested: take,
            })?;
        let read = file
            .read(input)
            .map_err(|source| ReplayIndexError::CrcRead { source })?;
        if read == 0 {
            return Err(ReplayIndexError::CrcSourceTruncated);
        }
        let hashed = buffer.get(..read).ok_or(ReplayIndexError::CrcBufferRange {
            len: buffer.len(),
            requested: read,
        })?;
        hasher.update(hashed);
        bytes_read += read as u64;
        remaining -= read as u64;
    }
    Ok((hasher.finalize(), bytes_read, start.elapsed()))
}

#[cfg(test)]
mod tests {
    use super::{
        Geometry, IndexFile, ReplayIndexError, buffered_crc, build_replay_index,
        cleanup_failed_output, decode_event_batch, decode_trigger_batch, inspect_replay_index,
        source_identity, unix_ns, validate_frame_batch, validate_lvdt_batch, validate_rate_batch,
        write_index_file,
    };
    use anyhow::{Context, Result, anyhow};
    use native_replay::replay_index_codec::{
        REPLAY_INDEX_ACTIVITY_BINS as ACTIVITY_BIN_COUNT, activity_bins,
    };
    use native_stream_types::SensorGeometry;
    use std::collections::BTreeMap;
    use std::fs;
    use std::io::Write;
    use std::path::Path;

    fn empty_index<'a>(
        source: super::SourceIdentity,
        chunks: &'a [super::ChunkSummary],
        channel_messages: &'a BTreeMap<u16, u64>,
        activity: &'a BTreeMap<u64, (u64, u64)>,
    ) -> IndexFile<'a> {
        IndexFile {
            source,
            chunks,
            channel_messages,
            data_end_offset: 0,
            declared_crc: 0,
            calculated_crc: 0,
            declared_crc_present: false,
            sensor_start_us: 0,
            sensor_end_us: 0,
            message_count: 0,
            event_count: 0,
            trigger_count: 0,
            activity,
        }
    }

    fn write_metadata_mcap(
        path: &Path,
        records: &[(&str, BTreeMap<String, String>)],
    ) -> Result<()> {
        let mut writer = mcap::Writer::with_options(
            fs::File::create(path).context("create metadata fixture")?,
            mcap::WriteOptions::new(),
        )
        .context("create metadata writer")?;
        for (name, metadata) in records {
            writer
                .write_metadata(&mcap::records::Metadata {
                    name: (*name).to_owned(),
                    metadata: metadata.clone(),
                })
                .context("write metadata fixture")?;
        }
        writer.finish().context("finish metadata fixture")?;
        Ok(())
    }

    fn run_stats_metadata(
        sensor_width: Option<&str>,
        sensor_height: Option<&str>,
    ) -> BTreeMap<String, String> {
        let mut metadata = BTreeMap::new();
        if let Some(width) = sensor_width {
            metadata.insert("sensor_width".into(), width.into());
        }
        if let Some(height) = sensor_height {
            metadata.insert("sensor_height".into(), height.into());
        }
        metadata.insert("events_total".into(), "0".into());
        metadata.insert("triggers_total".into(), "0".into());
        metadata
    }

    #[test]
    fn activity_bins_preserve_exact_counts_and_time_edges() -> Result<()> {
        let mut activity = BTreeMap::new();
        activity.insert(0, (3, 4));
        activity.insert(255, (5, 6));
        let (on, off) = activity_bins(&activity, 0, 1_999_999);
        assert_eq!(on.iter().sum::<u64>(), 8);
        assert_eq!(off.iter().sum::<u64>(), 10);
        assert!(*on.first().context("first activity bin")? > 0);
        assert!(
            *on.get(ACTIVITY_BIN_COUNT - 1)
                .context("last activity bin")?
                > 0
        );
        Ok(())
    }

    #[test]
    fn post_write_source_mutation_removes_index_and_syncs_directory() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let source = scratch.path().join("source.mcap");
        fs::write(&source, b"source-prefix")?;
        let identity = source_identity(&source)?;
        let output = scratch.path().join("source.idx");
        let chunks = Vec::new();
        let channel_messages = BTreeMap::new();
        let activity = BTreeMap::new();
        let index = empty_index(identity, &chunks, &channel_messages, &activity);
        let error = write_index_file(&output, index, || {
            let mut file = fs::OpenOptions::new()
                .append(true)
                .open(&source)
                .map_err(|source| ReplayIndexError::OpenSource { source })?;
            file.write_all(b"-mutated")
                .map_err(|source| ReplayIndexError::WriteOutput { source })?;
            file.sync_all()
                .map_err(|source| ReplayIndexError::SyncOutput { source })?;
            if source_identity(&source)? != identity {
                Err(ReplayIndexError::SourceChanged)
            } else {
                Ok(())
            }
        })
        .expect_err("mutation must reject publication");
        assert!(matches!(error, ReplayIndexError::SourceChanged));
        assert!(!output.exists());
        let names = fs::read_dir(scratch.path())?
            .map(|entry| Ok(entry?.file_name()))
            .collect::<Result<Vec<_>>>()?;
        assert_eq!(names, vec![std::ffi::OsString::from("source.mcap")]);

        let valid_output = scratch.path().join("valid.idx");
        let index = empty_index(identity, &chunks, &channel_messages, &activity);
        write_index_file(&valid_output, index, || Ok(()))?;
        let bytes = fs::read(&valid_output)?;
        let summary = inspect_replay_index(&bytes)?;
        assert_eq!(summary.file_bytes, bytes.len() as u64);
        assert_eq!(bytes.get(..8), Some(&b"PCAPRIDX"[..]));
        Ok(())
    }

    #[test]
    fn replay_index_cleanup_failures_are_typed() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let directory_output = scratch.path().join("occupied");
        fs::create_dir(&directory_output)?;
        let primary = ReplayIndexError::WriteOutput {
            source: std::io::Error::other("injected write failure"),
        };
        let error = cleanup_failed_output(&directory_output, primary);
        let ReplayIndexError::CleanupFailed { primary, cleanup } = &error else {
            return Err(anyhow!("unexpected cleanup error: {error}"));
        };
        assert!(matches!(
            primary.as_ref(),
            ReplayIndexError::WriteOutput { .. }
        ));
        assert!(matches!(
            cleanup.as_ref(),
            ReplayIndexError::CleanupOutput { destination, .. }
                if destination == &directory_output
        ));
        assert!(std::error::Error::source(&error).is_some());

        let missing_parent = scratch.path().join("missing").join("source.idx");
        let primary = ReplayIndexError::SyncDirectory {
            source: std::io::Error::other("injected directory sync failure"),
        };
        let error = cleanup_failed_output(&missing_parent, primary);
        let ReplayIndexError::CleanupFailed { primary, cleanup } = &error else {
            return Err(anyhow!("unexpected cleanup error: {error}"));
        };
        assert!(matches!(
            primary.as_ref(),
            ReplayIndexError::SyncDirectory { .. }
        ));
        assert!(matches!(
            cleanup.as_ref(),
            ReplayIndexError::CleanupDirectory { .. }
        ));
        Ok(())
    }

    #[test]
    fn metadata_failures_preserve_typed_context_and_sources() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let source = scratch.path().join("source.mcap");
        let output = scratch.path().join("source.idx");

        write_metadata_mcap(
            &source,
            &[("run_stats", run_stats_metadata(Some("4"), None))],
        )?;
        let error =
            build_replay_index(&source, &output).expect_err("missing run_stats field must fail");
        let ReplayIndexError::MissingRunStatsField { key } = &error else {
            return Err(anyhow!("unexpected missing field error: {error}"));
        };
        assert_eq!(*key, "sensor_height");
        assert!(!output.exists());

        write_metadata_mcap(
            &source,
            &[("run_stats", run_stats_metadata(Some("wide"), Some("3")))],
        )?;
        let error =
            build_replay_index(&source, &output).expect_err("invalid run_stats integer must fail");
        let ReplayIndexError::InvalidMetadataInteger {
            context,
            key,
            value,
            source: parse_source,
        } = &error
        else {
            return Err(anyhow!("unexpected integer error: {error}"));
        };
        assert_eq!(context.as_str(), "run_stats");
        assert_eq!(*key, "sensor_width");
        assert_eq!(value.as_str(), "wide");
        assert!(!parse_source.to_string().is_empty());
        assert!(std::error::Error::source(&error).is_some());
        assert!(!output.exists());

        write_metadata_mcap(
            &source,
            &[("run_stats", run_stats_metadata(Some("65536"), Some("1")))],
        )?;
        let error =
            build_replay_index(&source, &output).expect_err("out-of-bounds geometry must fail");
        let ReplayIndexError::RunStatsGeometryOutOfBounds {
            width,
            height,
            source: geometry_source,
        } = &error
        else {
            return Err(anyhow!("unexpected geometry error: {error}"));
        };
        assert_eq!(*width, 65_536);
        assert_eq!(*height, 1);
        assert!(!geometry_source.to_string().is_empty());
        assert!(std::error::Error::source(&error).is_some());
        assert!(!output.exists());
        Ok(())
    }

    #[test]
    fn negative_source_timestamps_preserve_typed_source() -> Result<()> {
        let error = unix_ns(-1, 0, "mtime").expect_err("negative timestamp must fail");
        let ReplayIndexError::NegativeSourceTimestamp {
            field,
            value,
            source,
        } = &error
        else {
            return Err(anyhow!("unexpected timestamp error: {error}"));
        };
        assert_eq!(*field, "mtime");
        assert_eq!(*value, -1);
        assert!(!source.to_string().is_empty());
        assert!(std::error::Error::source(&error).is_some());
        Ok(())
    }

    #[test]
    fn truncated_fields_are_typed_without_indexing_panics() -> Result<()> {
        let error = super::u16_at(&[1], 0, "test field").expect_err("short field must fail");
        assert!(matches!(
            error,
            ReplayIndexError::TruncatedField {
                label: "test field"
            }
        ));
        let error = super::u32_at(&[1, 2], 0, "test field").expect_err("short field must fail");
        assert!(matches!(
            error,
            ReplayIndexError::TruncatedField {
                label: "test field"
            }
        ));
        Ok(())
    }

    #[test]
    fn event_batch_errors_are_typed_and_contextual() -> Result<()> {
        let geometry = Geometry(SensorGeometry::new(4, 3)?);
        let error = decode_event_batch(&[0; 16], geometry, 7).expect_err("bad magic must fail");
        assert!(matches!(
            error,
            ReplayIndexError::EventInvalidHeader { ordinal: 7 }
        ));

        let mut invalid_polarity = Vec::new();
        invalid_polarity.extend_from_slice(b"EVB1");
        invalid_polarity.extend_from_slice(&1_u32.to_le_bytes());
        invalid_polarity.extend_from_slice(&0_u64.to_le_bytes());
        invalid_polarity.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 2, 0]);
        let error = decode_event_batch(&invalid_polarity, geometry, 3)
            .expect_err("invalid polarity must fail");
        assert!(matches!(
            error,
            ReplayIndexError::EventInvalidPolarity { ordinal: 3 }
        ));

        let mut out_of_bounds = Vec::new();
        out_of_bounds.extend_from_slice(b"EVB1");
        out_of_bounds.extend_from_slice(&1_u32.to_le_bytes());
        out_of_bounds.extend_from_slice(&0_u64.to_le_bytes());
        out_of_bounds.extend_from_slice(&[0, 0, 0, 0, 10, 0, 0, 0, 1, 0]);
        let error = decode_event_batch(&out_of_bounds, geometry, 4)
            .expect_err("out-of-bounds coordinate must fail");
        let ReplayIndexError::EventCoordinateOutOfBounds {
            ordinal,
            x,
            y,
            width,
            height,
        } = &error
        else {
            return Err(anyhow!("unexpected coordinate error: {error}"));
        };
        assert_eq!((*ordinal, *x, *y, *width, *height), (4, 10, 0, 4, 3));

        let mut overflow = Vec::new();
        overflow.extend_from_slice(b"EVB1");
        overflow.extend_from_slice(&1_u32.to_le_bytes());
        overflow.extend_from_slice(&u64::MAX.to_le_bytes());
        overflow.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0, 1, 0]);
        let error =
            decode_event_batch(&overflow, geometry, 5).expect_err("timestamp overflow must fail");
        assert!(matches!(
            error,
            ReplayIndexError::EventTimestampOverflow { ordinal: 5 }
        ));
        Ok(())
    }

    #[test]
    fn trigger_rate_and_frame_errors_are_typed() -> Result<()> {
        let mut trigger = Vec::new();
        trigger.extend_from_slice(b"TRG1");
        trigger.extend_from_slice(&1_u32.to_le_bytes());
        trigger.extend_from_slice(&[0; 8]);
        trigger.extend_from_slice(&[0, 2]);
        let error = decode_trigger_batch(&trigger, 2).expect_err("invalid rising edge must fail");
        assert!(matches!(
            error,
            ReplayIndexError::TriggerInvalidRising { ordinal: 2 }
        ));

        let mut rate = Vec::new();
        rate.extend_from_slice(b"RTE1");
        rate.extend_from_slice(&1_u32.to_le_bytes());
        rate.extend_from_slice(&0_u64.to_le_bytes());
        for _ in 0..4 {
            rate.extend_from_slice(&f32::NAN.to_le_bytes());
        }
        let error = validate_rate_batch(&rate, 6).expect_err("invalid rate must fail");
        assert!(matches!(
            error,
            ReplayIndexError::RateInvalidValue { ordinal: 6 }
        ));

        let geometry = Geometry(SensorGeometry::new(4, 3)?);
        let error = validate_frame_batch(&[0; 16], geometry, 8).expect_err("bad magic must fail");
        assert!(matches!(
            error,
            ReplayIndexError::FrameInvalidHeader { ordinal: 8 }
        ));

        let mut zero_frame = Vec::new();
        zero_frame.extend_from_slice(b"FRM1");
        zero_frame.extend_from_slice(&[0; 8]);
        zero_frame.extend_from_slice(&0_u16.to_le_bytes());
        zero_frame.extend_from_slice(&0_u16.to_le_bytes());
        let error =
            validate_frame_batch(&zero_frame, geometry, 9).expect_err("zero geometry must fail");
        let ReplayIndexError::FrameGeometryInvalid { ordinal, source } = &error else {
            return Err(anyhow!("unexpected frame geometry error: {error}"));
        };
        assert_eq!(*ordinal, 9);
        assert!(!source.to_string().is_empty());
        assert!(std::error::Error::source(&error).is_some());

        let mut oversized_frame = Vec::new();
        oversized_frame.extend_from_slice(b"FRM1");
        oversized_frame.extend_from_slice(&[0; 8]);
        oversized_frame.extend_from_slice(&5_u16.to_le_bytes());
        oversized_frame.extend_from_slice(&3_u16.to_le_bytes());
        let error = validate_frame_batch(&oversized_frame, geometry, 10)
            .expect_err("out-of-bounds frame must fail");
        assert!(matches!(
            error,
            ReplayIndexError::FrameGeometryOutOfBounds { ordinal: 10 }
        ));

        let mut short_frame = Vec::new();
        short_frame.extend_from_slice(b"FRM1");
        short_frame.extend_from_slice(&[0; 8]);
        short_frame.extend_from_slice(&4_u16.to_le_bytes());
        short_frame.extend_from_slice(&3_u16.to_le_bytes());
        let error =
            validate_frame_batch(&short_frame, geometry, 11).expect_err("short frame must fail");
        assert!(matches!(
            error,
            ReplayIndexError::FrameLengthMismatch { ordinal: 11 }
        ));
        Ok(())
    }

    #[test]
    fn lvdt_payload_errors_are_typed_and_preserve_the_codec_source() -> Result<()> {
        use native_stream_types::{LvdtBatch, LvdtChannel, LvdtSample, encode_lvdt_batch};

        let error = validate_lvdt_batch(b"not-lvdt0000", 12)
            .expect_err("invalid LVDT payload magic must fail");
        let ReplayIndexError::ChunkLvdtPayload { ordinal, source } = &error else {
            return Err(anyhow!("unexpected LVDT payload error: {error}"));
        };
        assert_eq!(*ordinal, 12);
        assert!(matches!(
            source,
            native_stream_types::LvdtCodecError::InvalidMagic
        ));
        assert!(std::error::Error::source(&error).is_some());

        let valid = encode_lvdt_batch(&LvdtBatch {
            channel: LvdtChannel::Three,
            samples: vec![LvdtSample {
                host_mono_ns: 1_000,
                voltage_v: 0.25,
            }],
        })?;
        validate_lvdt_batch(&valid, 0)?;
        let mut nonfinite = valid;
        nonfinite[20..28].copy_from_slice(&f64::NAN.to_le_bytes());
        let error = validate_lvdt_batch(&nonfinite, 4)
            .expect_err("nonfinite LVDT voltage must fail");
        assert!(matches!(
            error,
            ReplayIndexError::ChunkLvdtPayload {
                ordinal: 4,
                source: native_stream_types::LvdtCodecError::NonFiniteVoltage { index: 0 }
            }
        ));
        Ok(())
    }

    #[test]
    fn buffered_crc_failures_are_typed() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let source = scratch.path().join("source.bin");
        fs::write(&source, b"short")?;
        let file = fs::File::open(&source)?;
        let error = buffered_crc(file, 16, 0).expect_err("zero buffer must fail");
        assert!(matches!(error, ReplayIndexError::CrcBufferZero));
        let file = fs::File::open(&source)?;
        let error = buffered_crc(file, 16, 8).expect_err("short source must fail");
        assert!(matches!(error, ReplayIndexError::CrcSourceTruncated));
        Ok(())
    }
}
