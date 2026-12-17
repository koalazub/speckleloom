use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    mem,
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
use rayon::{ThreadPool, ThreadPoolBuilder, prelude::*};

use crate::checked_mmap::{CheckedMmapError, map_file};

use native_stream_types::mcap_contract::{
    EVENT_CHANNEL, FRAME_CHANNEL, PIEZO_CHANNEL, RATE_CHANNEL, TRIGGER_CHANNEL,
};
use native_stream_types::{SensorGeometry, UINT16_SENSOR_BOUNDS};

const EVENT_TOPIC: &str = EVENT_CHANNEL.topic;
const TRIGGER_TOPIC: &str = TRIGGER_CHANNEL.topic;
const RATE_TOPIC: &str = RATE_CHANNEL.topic;
const FRAME_TOPIC: &str = FRAME_CHANNEL.topic;
const PIEZO_TOPIC: &str = PIEZO_CHANNEL.topic;
const MAX_BATCH_EVENTS: usize = 200_000;
const DATA_END_RECORD_LEN: u64 = 13;
const CRC_BUFFER_BYTES: usize = 4 * 1024 * 1024;
const CRC_SELF_CHECK_BYTES: usize = 64 * 1024 * 1024;
const RECORD_HEADER_BYTES: usize = 9;
const INDEX_MAGIC: [u8; 8] = *b"PCAPRIDX";
const INDEX_VERSION: u32 = 3;
const INDEX_HEADER_BYTES: usize = 140;
const INDEX_ENTRY_BYTES: usize = 51;
const INDEX_CHANNEL_BYTES: usize = 10;
const ACTIVITY_BIN_COUNT: usize = 256;
const ACTIVITY_BUCKET_US: u64 = 10_000;
const MAX_ACTIVITY_BUCKETS: usize = 1_000_000;
const MIN_MCAP_BYTES: usize = 8 + 20;
pub const REPLAY_INDEX_MAGIC: [u8; 8] = INDEX_MAGIC;
pub const REPLAY_INDEX_VERSION: u32 = INDEX_VERSION;
pub const REPLAY_INDEX_HEADER_BYTES: usize = INDEX_HEADER_BYTES;
pub const REPLAY_INDEX_ENTRY_BYTES: usize = INDEX_ENTRY_BYTES;
pub const REPLAY_INDEX_CHANNEL_BYTES: usize = INDEX_CHANNEL_BYTES;
pub const REPLAY_INDEX_ACTIVITY_BINS: usize = ACTIVITY_BIN_COUNT;
pub const REPLAY_INDEX_ACTIVITY_BYTES: usize = ACTIVITY_BIN_COUNT * 2 * mem::size_of::<u64>();
pub use crate::rrd_output::{RrdOutput, RrdOutputError};

fn u16_at(data: &[u8], offset: usize, label: &str) -> Result<u16, String> {
    data.get(offset..offset + 2)
        .and_then(|bytes| bytes.try_into().ok())
        .map(u16::from_le_bytes)
        .ok_or_else(|| format!("truncated {label}"))
}

fn u32_at(data: &[u8], offset: usize, label: &str) -> Result<u32, String> {
    data.get(offset..offset + 4)
        .and_then(|bytes| bytes.try_into().ok())
        .map(u32::from_le_bytes)
        .ok_or_else(|| format!("truncated {label}"))
}

fn u64_at(data: &[u8], offset: usize, label: &str) -> Result<u64, String> {
    data.get(offset..offset + 8)
        .and_then(|bytes| bytes.try_into().ok())
        .map(u64::from_le_bytes)
        .ok_or_else(|| format!("truncated {label}"))
}

fn f32_at(data: &[u8], offset: usize, label: &str) -> Result<f32, String> {
    data.get(offset..offset + 4)
        .and_then(|bytes| bytes.try_into().ok())
        .map(f32::from_le_bytes)
        .ok_or_else(|| format!("truncated {label}"))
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
    #[error("{message}")]
    Detail { message: String },
}

impl From<String> for ReplayIndexError {
    fn from(message: String) -> Self {
        Self::Detail { message }
    }
}

impl From<&str> for ReplayIndexError {
    fn from(message: &str) -> Self {
        Self::Detail {
            message: message.to_owned(),
        }
    }
}

impl From<std::num::TryFromIntError> for ReplayIndexError {
    fn from(source: std::num::TryFromIntError) -> Self {
        Self::IntegerConversion { source }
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
struct IndexEntry {
    sensor_start_us: u64,
    sensor_end_us: u64,
    log_time_ns: u64,
    chunk_ordinal: u32,
    message_ordinal: u32,
    message_offset: u32,
    sequence: u32,
    channel_id: u16,
    kind: u8,
    on_count: u32,
    off_count: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ChunkSummary {
    ordinal: usize,
    message_count: u64,
    channel_messages: [u64; 5],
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
        .map_err(|source| ReplayIndexError::InspectSource { source })?
        .get();
    let pool = ThreadPoolBuilder::new()
        .num_threads(workers)
        .build()
        .map_err(|error| ReplayIndexError::Detail {
            message: format!("cannot create replay index thread pool: {error}"),
        })?;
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
    slot_channel_ids: [Option<u16>; 5],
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
    if data_end_start + DATA_END_RECORD_LEN as usize > mmap.len() {
        return Err(ReplayIndexError::TruncatedSource {
            detail: "MCAP DataEnd offset is outside the file".into(),
        });
    }
    if mmap[data_end_start] != op::DATA_END {
        return Err(ReplayIndexError::Detail {
            message: "MCAP summary does not follow a DataEnd record".into(),
        });
    }
    let data_end_length = u64_at(mmap, data_end_start + 1, "MCAP DataEnd record header")?;
    if data_end_length != 4 {
        return Err("MCAP DataEnd record has an invalid length".into());
    }
    let declared_crc = u32_at(mmap, data_end_start + 9, "MCAP data-section CRC")?;
    let metadata = read_metadata(mmap, &summary)?;
    let run_stats = metadata
        .get("run_stats")
        .ok_or("MCAP is missing run_stats metadata")?;
    let width = metadata_u32(run_stats, "sensor_width")?;
    let height = metadata_u32(run_stats, "sensor_height")?;
    let Ok(geometry) = SensorGeometry::new_bounded(width, height, UINT16_SENSOR_BOUNDS) else {
        return Err("MCAP run_stats geometry is outside EVB1 bounds".into());
    };
    let geometry = Geometry(geometry);
    if let Some(bench) = metadata.get("bench") {
        for (key, value) in [("sensor_width", width), ("sensor_height", height)] {
            if let Some(encoded) = bench.get(key) {
                let parsed = encoded
                    .parse::<u32>()
                    .map_err(|error| format!("bench {key} is invalid: {error}"))?;
                if parsed != value {
                    return Err(format!(
                        "MCAP bench and run_stats disagree on {key}: {parsed} versus {value}"
                    )
                    .into());
                }
            }
        }
    }
    let expected_events = metadata_u64(run_stats, "events_total")?;
    let expected_triggers = metadata_u64(run_stats, "triggers_total")?;
    let mut channel_slots = BTreeMap::new();
    let mut slot_channel_ids = [None; 5];
    for channel in summary.channels.values() {
        let slot =
            channel_slot(&channel.topic).ok_or_else(|| ReplayIndexError::UnsupportedChannel {
                topic: channel.topic.clone(),
            })?;
        if channel_slots.insert(channel.id, slot).is_some() {
            return Err("MCAP channel IDs are duplicated".into());
        }
        if slot_channel_ids[slot].replace(channel.id).is_some() {
            return Err(format!("MCAP contains duplicate {} channels", channel.topic).into());
        }
        let schema = channel
            .schema
            .as_ref()
            .ok_or_else(|| format!("MCAP channel {} has no schema", channel.topic))?;
        let (expected_magic, expected): (&[u8], &'static str) = match slot {
            0 => (b"EVB1", "EVB1"),
            1 => (b"TRG1", "TRG1"),
            2 => (b"RTE1", "RTE1"),
            3 => (b"FRM1", "FRM1"),
            _ => (b"PZO1", "PZO1"),
        };
        if !schema.data.starts_with(expected_magic) {
            return Err(ReplayIndexError::SchemaMismatch {
                topic: channel.topic.clone(),
                expected,
            });
        }
        for (key, expected) in [("sensor_width", width), ("sensor_height", height)] {
            if let Some(declared) = channel.metadata.get(key) {
                let parsed = declared
                    .parse::<u32>()
                    .map_err(|error| format!("channel {key} is invalid: {error}"))?;
                if parsed != expected {
                    return Err("MCAP channel geometry disagrees with run_stats".into());
                }
            }
        }
    }
    if slot_channel_ids[..4].iter().any(Option::is_none) {
        return Err("MCAP is missing a required sensor or derived channel".into());
    }
    if channel_slots.len() != statistics.channel_count as usize {
        return Err("MCAP channel count disagrees with its summary statistics".into());
    }
    if summary.schemas.len() != statistics.schema_count as usize {
        return Err("MCAP schema count disagrees with its summary statistics".into());
    }
    let mut chunks = summary.chunk_indexes.clone();
    chunks.sort_by_key(|index| index.chunk_start_offset);
    if chunks.len() != statistics.chunk_count as usize {
        return Err("MCAP chunk index count disagrees with its summary statistics".into());
    }
    if chunks.is_empty() {
        return Err("MCAP contains no indexed chunks".into());
    }
    let mut previous_chunk_end = 8_u64;
    for index in &chunks {
        if index.chunk_start_offset < previous_chunk_end {
            return Err("MCAP chunk indexes overlap or regress".into());
        }
        let chunk_end = index
            .chunk_start_offset
            .checked_add(index.chunk_length)
            .ok_or("MCAP chunk length overflows uint64")?;
        if chunk_end > data_end_offset {
            return Err("MCAP chunk index points outside the data section".into());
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
        slot_channel_ids,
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
    let (crc_result, crc_elapsed) = crc_handle
        .join()
        .map_err(|_| ReplayIndexError::CrcWorkerPanicked)?;
    let (crc_value, crc_bytes_read, _) = crc_result?;
    if crc_bytes_read != inspection.data_end_offset {
        return Err(ReplayIndexError::Detail {
            message: format!(
                "buffered CRC read {crc_bytes_read} bytes but the data section is {}",
                inspection.data_end_offset
            ),
        });
    }
    let self_check_len = inspection.data_end_start.min(CRC_SELF_CHECK_BYTES);
    let self_check_buffered = buffered_crc(
        File::open(path).map_err(|source| ReplayIndexError::OpenSource { source })?,
        u64::try_from(self_check_len)?,
        CRC_BUFFER_BYTES,
    )?
    .0;
    let self_check_direct = crc32fast::hash(&mmap[..self_check_len]);
    if self_check_buffered != self_check_direct {
        return Err("buffered CRC self-check disagrees with a direct hash".into());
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
    let mut channel_messages = [0_u64; 5];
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
        for slot in 0..5 {
            channel_messages[slot] += chunk.channel_messages[slot];
        }
        if let (Some(first), Some(last)) = (chunk.first_event_us, chunk.last_event_us) {
            if previous_event_us.is_some_and(|previous| first < previous) {
                return Err("event sensor timestamps regress across chunks".into());
            }
            previous_event_us = Some(last);
            first_event_us = Some(first_event_us.map_or(first, |value| value.min(first)));
            last_event_us = Some(last_event_us.map_or(last, |value| value.max(last)));
        }
        if let (Some(first), Some(last)) = (chunk.first_trigger_us, chunk.last_trigger_us) {
            if previous_trigger_us.is_some_and(|previous| first < previous) {
                return Err("trigger sensor timestamps regress across chunks".into());
            }
            previous_trigger_us = Some(last);
            first_trigger_us = Some(first_trigger_us.map_or(first, |value| value.min(first)));
            last_trigger_us = Some(last_trigger_us.map_or(last, |value| value.max(last)));
        }
    }
    if message_count != inspection.statistics.message_count {
        return Err(format!(
            "decoded message count {message_count} disagrees with summary {}",
            inspection.statistics.message_count
        )
        .into());
    }
    let mut channel_message_counts = BTreeMap::new();
    let mut activity: BTreeMap<u64, (u64, u64)> = BTreeMap::new();
    for chunk in chunks {
        for (&bucket, &(on, off)) in &chunk.activity {
            if !activity.contains_key(&bucket) && activity.len() >= MAX_ACTIVITY_BUCKETS {
                return Err("event activity exceeds its bucket budget".into());
            }
            let entry = activity.entry(bucket).or_default();
            entry.0 = entry.0.saturating_add(on);
            entry.1 = entry.1.saturating_add(off);
        }
    }
    for (slot, channel_id) in inspection.slot_channel_ids.iter().enumerate() {
        let Some(channel_id) = channel_id else {
            continue;
        };
        let decoded = channel_messages[slot];
        let declared = inspection
            .statistics
            .channel_message_counts
            .get(channel_id)
            .copied()
            .unwrap_or(0);
        if decoded != declared {
            return Err(format!(
                "channel {channel_id} decoded {decoded} messages but summary declares {declared}"
            )
            .into());
        }
        channel_message_counts.insert(*channel_id, decoded);
    }
    if event_count != inspection.expected_events {
        return Err(format!(
            "decoded event count {event_count} disagrees with run_stats {}",
            inspection.expected_events
        )
        .into());
    }
    if trigger_count != inspection.expected_triggers {
        return Err(format!(
            "decoded trigger count {trigger_count} disagrees with run_stats {}",
            inspection.expected_triggers
        )
        .into());
    }
    let sensor_start_us = match (first_event_us, first_trigger_us) {
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => return Err("MCAP contains no sensor messages".into()),
    };
    let sensor_end_us = match (last_event_us, last_trigger_us) {
        (Some(a), Some(b)) => a.max(b),
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => return Err("MCAP contains no sensor messages".into()),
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayIndexHeader {
    pub version: u32,
    pub header_bytes: u32,
    pub source_size: u64,
    pub source_mtime_ns: u64,
    pub source_ctime_ns: u64,
    pub source_device: u64,
    pub source_inode: u64,
    pub data_end_offset: u64,
    pub declared_crc: u32,
    pub calculated_crc: u32,
    pub declared_crc_present: bool,
    pub chunk_count: u32,
    pub entry_count: u64,
    pub message_count: u64,
    pub event_count: u64,
    pub trigger_count: u64,
    pub sensor_start_us: u64,
    pub sensor_end_us: u64,
    pub channel_count: u32,
    pub entries_crc: u32,
    pub activity_crc: u32,
}

fn header_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn header_u64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
        bytes[offset + 4],
        bytes[offset + 5],
        bytes[offset + 6],
        bytes[offset + 7],
    ])
}

impl ReplayIndexHeader {
    pub fn encode(&self) -> [u8; INDEX_HEADER_BYTES] {
        let mut bytes = Vec::with_capacity(INDEX_HEADER_BYTES);
        bytes.extend_from_slice(&INDEX_MAGIC);
        bytes.extend_from_slice(&self.version.to_le_bytes());
        bytes.extend_from_slice(&self.header_bytes.to_le_bytes());
        bytes.extend_from_slice(&self.source_size.to_le_bytes());
        bytes.extend_from_slice(&self.source_mtime_ns.to_le_bytes());
        bytes.extend_from_slice(&self.source_ctime_ns.to_le_bytes());
        bytes.extend_from_slice(&self.source_device.to_le_bytes());
        bytes.extend_from_slice(&self.source_inode.to_le_bytes());
        bytes.extend_from_slice(&self.data_end_offset.to_le_bytes());
        bytes.extend_from_slice(&self.declared_crc.to_le_bytes());
        bytes.extend_from_slice(&self.calculated_crc.to_le_bytes());
        bytes.extend_from_slice(&u32::from(self.declared_crc_present).to_le_bytes());
        bytes.extend_from_slice(&self.chunk_count.to_le_bytes());
        bytes.extend_from_slice(&self.entry_count.to_le_bytes());
        bytes.extend_from_slice(&self.message_count.to_le_bytes());
        bytes.extend_from_slice(&self.event_count.to_le_bytes());
        bytes.extend_from_slice(&self.trigger_count.to_le_bytes());
        bytes.extend_from_slice(&self.sensor_start_us.to_le_bytes());
        bytes.extend_from_slice(&self.sensor_end_us.to_le_bytes());
        bytes.extend_from_slice(&self.channel_count.to_le_bytes());
        bytes.extend_from_slice(&self.entries_crc.to_le_bytes());
        bytes.extend_from_slice(&self.activity_crc.to_le_bytes());
        let mut header = [0u8; INDEX_HEADER_BYTES];
        header.copy_from_slice(&bytes);
        header
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ReplayIndexError> {
        if bytes.len() < 8 {
            return Err(ReplayIndexError::TruncatedHeader {
                bytes: bytes.len(),
                minimum: INDEX_HEADER_BYTES,
            });
        }
        if bytes[..8] != INDEX_MAGIC[..] {
            return Err(ReplayIndexError::InvalidMagic);
        }
        if bytes.len() < INDEX_HEADER_BYTES {
            return Err(ReplayIndexError::TruncatedHeader {
                bytes: bytes.len(),
                minimum: INDEX_HEADER_BYTES,
            });
        }
        let version = header_u32(bytes, 8);
        if version != INDEX_VERSION {
            return Err(ReplayIndexError::UnsupportedVersion { actual: version });
        }
        let header_bytes = header_u32(bytes, 12);
        if header_bytes as usize != INDEX_HEADER_BYTES {
            return Err(ReplayIndexError::InvalidHeaderLength {
                actual: header_bytes,
                expected: INDEX_HEADER_BYTES,
            });
        }
        Ok(Self {
            version,
            header_bytes,
            source_size: header_u64(bytes, 16),
            source_mtime_ns: header_u64(bytes, 24),
            source_ctime_ns: header_u64(bytes, 32),
            source_device: header_u64(bytes, 40),
            source_inode: header_u64(bytes, 48),
            data_end_offset: header_u64(bytes, 56),
            declared_crc: header_u32(bytes, 64),
            calculated_crc: header_u32(bytes, 68),
            declared_crc_present: header_u32(bytes, 72) != 0,
            chunk_count: header_u32(bytes, 76),
            entry_count: header_u64(bytes, 80),
            message_count: header_u64(bytes, 88),
            event_count: header_u64(bytes, 96),
            trigger_count: header_u64(bytes, 104),
            sensor_start_us: header_u64(bytes, 112),
            sensor_end_us: header_u64(bytes, 120),
            channel_count: header_u32(bytes, 128),
            entries_crc: header_u32(bytes, 132),
            activity_crc: header_u32(bytes, 136),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayIndexFileSummary {
    pub header: ReplayIndexHeader,
    pub file_bytes: u64,
}

pub fn inspect_replay_index(bytes: &[u8]) -> Result<ReplayIndexFileSummary, ReplayIndexError> {
    let header = ReplayIndexHeader::decode(bytes)?;
    let entry_count = usize::try_from(header.entry_count)
        .map_err(|source| ReplayIndexError::IntegerConversion { source })?;
    let entries_len = entry_count
        .checked_mul(INDEX_ENTRY_BYTES)
        .ok_or(ReplayIndexError::SectionLengthOverflow)?;
    let channel_count = usize::try_from(header.channel_count)
        .map_err(|source| ReplayIndexError::IntegerConversion { source })?;
    let channels_len = channel_count
        .checked_mul(INDEX_CHANNEL_BYTES)
        .ok_or(ReplayIndexError::SectionLengthOverflow)?;
    let entries_start = INDEX_HEADER_BYTES;
    let entries_end = entries_start
        .checked_add(entries_len)
        .ok_or(ReplayIndexError::SectionLengthOverflow)?;
    let channels_end = entries_end
        .checked_add(channels_len)
        .ok_or(ReplayIndexError::SectionLengthOverflow)?;
    let activity_end = channels_end
        .checked_add(REPLAY_INDEX_ACTIVITY_BYTES)
        .ok_or(ReplayIndexError::SectionLengthOverflow)?;
    if bytes.len() < entries_end {
        return Err(ReplayIndexError::EntriesLengthMismatch {
            expected: entries_len,
            actual: bytes.len().saturating_sub(entries_start),
        });
    }
    if bytes.len() < channels_end {
        return Err(ReplayIndexError::ChannelsLengthMismatch {
            expected: channels_len,
            actual: bytes.len().saturating_sub(entries_end),
        });
    }
    if bytes.len() != activity_end {
        return Err(ReplayIndexError::ActivityLengthMismatch {
            expected: REPLAY_INDEX_ACTIVITY_BYTES,
            actual: bytes.len().saturating_sub(channels_end),
        });
    }
    let entries_crc = crc32fast::hash(&bytes[entries_start..entries_end]);
    if entries_crc != header.entries_crc {
        return Err(ReplayIndexError::EntriesCrcMismatch {
            declared: header.entries_crc,
            calculated: entries_crc,
        });
    }
    let activity_crc = crc32fast::hash(&bytes[channels_end..activity_end]);
    if activity_crc != header.activity_crc {
        return Err(ReplayIndexError::ActivityCrcMismatch {
            declared: header.activity_crc,
            calculated: activity_crc,
        });
    }
    Ok(ReplayIndexFileSummary {
        header,
        file_bytes: bytes.len() as u64,
    })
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
        mtime_ns: unix_ns(metadata.mtime(), metadata.mtime_nsec())?,
        ctime_ns: unix_ns(metadata.ctime(), metadata.ctime_nsec())?,
    })
}

fn unix_ns(seconds: i64, nanos: i64) -> Result<u64, String> {
    let seconds = u64::try_from(seconds).map_err(|_| "negative source timestamp".to_owned())?;
    let nanos = u64::try_from(nanos).map_err(|_| "negative source timestamp".to_owned())?;
    seconds
        .checked_mul(1_000_000_000)
        .and_then(|base| base.checked_add(nanos))
        .ok_or_else(|| "source timestamp exceeds uint64 nanoseconds".to_owned())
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
        && let Err(source) = File::open(replay_index_parent(output))
            .and_then(|directory| directory.sync_all())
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
    let mut entries = Vec::with_capacity(entry_count * INDEX_ENTRY_BYTES);
    for chunk in index.chunks {
        for entry in &chunk.entries {
            entries.extend_from_slice(&entry.sensor_start_us.to_le_bytes());
            entries.extend_from_slice(&entry.sensor_end_us.to_le_bytes());
            entries.extend_from_slice(&entry.log_time_ns.to_le_bytes());
            entries.extend_from_slice(&entry.chunk_ordinal.to_le_bytes());
            entries.extend_from_slice(&entry.message_ordinal.to_le_bytes());
            entries.extend_from_slice(&entry.message_offset.to_le_bytes());
            entries.extend_from_slice(&entry.sequence.to_le_bytes());
            entries.extend_from_slice(&entry.channel_id.to_le_bytes());
            entries.push(entry.kind);
            entries.extend_from_slice(&entry.on_count.to_le_bytes());
            entries.extend_from_slice(&entry.off_count.to_le_bytes());
        }
    }
    if entries.len() != entry_count * INDEX_ENTRY_BYTES {
        return Err("replay index entry size disagrees with its count".into());
    }
    let entries_crc = crc32fast::hash(&entries);
    let (activity_on, activity_off) =
        activity_bins(index.activity, index.sensor_start_us, index.sensor_end_us);
    let mut activity = Vec::with_capacity(ACTIVITY_BIN_COUNT * 2 * mem::size_of::<u64>());
    for value in activity_on {
        activity.extend_from_slice(&value.to_le_bytes());
    }
    for value in activity_off {
        activity.extend_from_slice(&value.to_le_bytes());
    }
    let activity_crc = crc32fast::hash(&activity);
    let header = ReplayIndexHeader {
        version: INDEX_VERSION,
        header_bytes: INDEX_HEADER_BYTES as u32,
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
        entries_crc,
        activity_crc,
    }
    .encode();
    let mut channels = Vec::with_capacity(index.channel_messages.len() * INDEX_CHANNEL_BYTES);
    for (channel_id, count) in index.channel_messages {
        channels.extend_from_slice(&channel_id.to_le_bytes());
        channels.extend_from_slice(&count.to_le_bytes());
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

fn activity_bins(
    activity: &BTreeMap<u64, (u64, u64)>,
    sensor_start_us: u64,
    sensor_end_us: u64,
) -> ([u64; ACTIVITY_BIN_COUNT], [u64; ACTIVITY_BIN_COUNT]) {
    let mut on = [0_u64; ACTIVITY_BIN_COUNT];
    let mut off = [0_u64; ACTIVITY_BIN_COUNT];
    let span = sensor_end_us
        .saturating_sub(sensor_start_us)
        .saturating_add(1)
        .max(1);
    for (&bucket, &(bucket_on, bucket_off)) in activity {
        let timestamp = bucket.saturating_mul(ACTIVITY_BUCKET_US);
        let offset = timestamp.saturating_sub(sensor_start_us) as u128;
        let index = ((offset * ACTIVITY_BIN_COUNT as u128) / span as u128) as usize;
        let index = index.min(ACTIVITY_BIN_COUNT - 1);
        on[index] = on[index].saturating_add(bucket_on);
        off[index] = off[index].saturating_add(bucket_off);
    }
    (on, off)
}

fn channel_slot(topic: &str) -> Option<usize> {
    match topic {
        EVENT_TOPIC => Some(0),
        TRIGGER_TOPIC => Some(1),
        RATE_TOPIC => Some(2),
        FRAME_TOPIC => Some(3),
        PIEZO_TOPIC => Some(4),
        _ => None,
    }
}

fn read_metadata(
    mmap: &[u8],
    summary: &Summary,
) -> Result<BTreeMap<String, BTreeMap<String, String>>, String> {
    let mut result = BTreeMap::new();
    for index in &summary.metadata_indexes {
        let header_start = usize::try_from(index.offset)
            .map_err(|error| format!("metadata offset is invalid: {error}"))?;
        let body_start = header_start
            .checked_add(RECORD_HEADER_BYTES)
            .ok_or("metadata header offset overflows usize")?;
        if body_start > mmap.len() {
            return Err("metadata index points outside the file".into());
        }
        let opcode = mmap[header_start];
        let length = u64_at(mmap, header_start + 1, "MCAP metadata record header")?;
        let record_end = body_start
            .checked_add(usize::try_from(length).map_err(|error| error.to_string())?)
            .ok_or("metadata record length overflows usize")?;
        if record_end > mmap.len() || index.length != length + RECORD_HEADER_BYTES as u64 {
            return Err("metadata index length disagrees with its record".into());
        }
        let record = parse_record(opcode, &mmap[body_start..record_end])
            .map_err(|error| format!("invalid metadata record: {error}"))?;
        let Record::Metadata(metadata) = record else {
            return Err("metadata index points to a non-metadata record".into());
        };
        if result
            .insert(metadata.name.clone(), metadata.metadata.clone())
            .is_some()
        {
            return Err(format!(
                "MCAP contains duplicate {} metadata",
                metadata.name
            ));
        }
    }
    Ok(result)
}

fn metadata_u32(metadata: &BTreeMap<String, String>, key: &str) -> Result<u32, String> {
    let encoded = metadata
        .get(key)
        .ok_or_else(|| format!("metadata is missing {key}"))?;
    encoded
        .parse()
        .map_err(|error| format!("metadata {key} is invalid: {error}"))
}

fn metadata_u64(metadata: &BTreeMap<String, String>, key: &str) -> Result<u64, String> {
    let encoded = metadata
        .get(key)
        .ok_or_else(|| format!("metadata is missing {key}"))?;
    encoded
        .parse()
        .map_err(|error| format!("metadata {key} is invalid: {error}"))
}

fn decode_all(
    mmap: &[u8],
    summary: &Summary,
    chunks: &[ChunkIndex],
    geometry: Geometry,
    pool: &ThreadPool,
) -> Result<DecodeRun, String> {
    let first_chunk_start = Instant::now();
    let first_chunk = decode_chunk(mmap, summary, &chunks[0], geometry, 0)?;
    let first_chunk_elapsed = first_chunk_start.elapsed();
    let start = Instant::now();
    let chunks = pool.install(|| {
        chunks
            .par_iter()
            .enumerate()
            .map(|(ordinal, index)| decode_chunk(mmap, summary, index, geometry, ordinal))
            .collect::<Result<Vec<_>, String>>()
    })?;
    let elapsed = start.elapsed();
    if chunks[0] != first_chunk {
        return Err("first chunk decode disagrees with the parallel decode".into());
    }
    Ok(DecodeRun {
        chunks,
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
) -> Result<ChunkSummary, String> {
    validate_chunk_record(mmap, index)?;
    let chunk_ordinal = u32::try_from(ordinal)
        .map_err(|error| format!("chunk ordinal is outside uint32: {error}"))?;
    let mut result = ChunkSummary {
        ordinal,
        ..ChunkSummary::default()
    };
    let message_indexes: HashMap<u16, Vec<MessageIndexEntry>> = if index
        .message_index_offsets
        .is_empty()
    {
        let mut messages = summary
            .stream_chunk(mmap, index)
            .map_err(|error| format!("cannot stream chunk {ordinal}: {error}"))?;
        match messages.next() {
            None => HashMap::new(),
            Some(Ok(_)) => {
                return Err(format!(
                    "chunk {ordinal} contains messages but no message index"
                ));
            }
            Some(Err(error)) => {
                return Err(format!("cannot decode chunk {ordinal}: {error}"));
            }
        }
    } else {
        summary
            .read_message_indexes(mmap, index)
            .map_err(|error| format!("cannot read message indexes for chunk {ordinal}: {error}"))?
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
        .map_err(|error| format!("cannot stream chunk {ordinal}: {error}"))?;
    for message in &mut messages {
        let message = message.map_err(|error| format!("cannot decode chunk {ordinal}: {error}"))?;
        if message.channel.schema.is_none() {
            return Err(format!("chunk {ordinal} message has no schema"));
        }
        if message.log_time < index.message_start_time || message.log_time > index.message_end_time
        {
            return Err(format!(
                "chunk {ordinal} message log time {} is outside its index bounds",
                message.log_time
            ));
        }
        log_start =
            Some(log_start.map_or(message.log_time, |value: u64| value.min(message.log_time)));
        log_end = Some(log_end.map_or(message.log_time, |value: u64| value.max(message.log_time)));
        let slot = channel_slot(&message.channel.topic)
            .ok_or_else(|| format!("chunk {ordinal} has an unsupported channel"))?;
        let message_ordinal = u32::try_from(result.message_count)
            .map_err(|error| format!("chunk {ordinal} message ordinal exceeds uint32: {error}"))?;
        let position = message_positions.entry(message.channel.id).or_insert(0);
        let index_entry = message_indexes
            .get(&message.channel.id)
            .and_then(|entries| entries.get(*position))
            .ok_or_else(|| format!("chunk {ordinal} message is missing from its message index"))?;
        *position += 1;
        if index_entry.log_time != message.log_time {
            return Err(format!(
                "chunk {ordinal} message index log time {} disagrees with message {}",
                index_entry.log_time, message.log_time
            ));
        }
        let message_offset = u32::try_from(index_entry.offset)
            .map_err(|error| format!("chunk {ordinal} message offset exceeds uint32: {error}"))?;
        result.message_count += 1;
        result.channel_messages[slot] += 1;
        match slot {
            0 => {
                if let Some(batch) = decode_event_batch(&message.data, geometry)? {
                    if result
                        .last_event_us
                        .is_some_and(|previous| batch.first_us < previous)
                    {
                        return Err(format!(
                            "chunk {ordinal} event timestamps regress across messages"
                        ));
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
                            return Err(format!(
                                "chunk {ordinal} event activity exceeds its bucket budget"
                            ));
                        }
                        let activity = result.activity.entry(bucket).or_default();
                        activity.0 = activity.0.saturating_add(on);
                        activity.1 = activity.1.saturating_add(off);
                    }
                }
            }
            1 => {
                if let Some(batch) = decode_trigger_batch(&message.data)? {
                    if result
                        .last_trigger_us
                        .is_some_and(|previous| batch.first_us < previous)
                    {
                        return Err(format!(
                            "chunk {ordinal} trigger timestamps regress across messages"
                        ));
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
            2 => validate_rate_batch(&message.data)?,
            3 => validate_frame_batch(&message.data, geometry)?,
            _ => {
                native_stream_types::decode_piezo_batch(&message.data).map_err(|error| {
                    format!("chunk {ordinal} piezo payload is invalid: {error}")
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
                return Err(format!(
                    "chunk {ordinal} message log bounds are unavailable"
                ));
            }
        }
    };
    if observed_bounds != (index.message_start_time, index.message_end_time) {
        return Err(format!(
            "chunk {ordinal} log bounds {observed_bounds:?} disagree with its index {:?}",
            (index.message_start_time, index.message_end_time)
        ));
    }
    Ok(result)
}

fn validate_chunk_record(mmap: &[u8], index: &ChunkIndex) -> Result<(), String> {
    let start = usize::try_from(index.chunk_start_offset)
        .map_err(|error| format!("chunk offset is invalid: {error}"))?;
    let end = usize::try_from(
        index
            .chunk_start_offset
            .checked_add(index.chunk_length)
            .ok_or("chunk end overflows uint64")?,
    )
    .map_err(|error| format!("chunk end is invalid: {error}"))?;
    if start < 8 || end > mmap.len() || end - start < RECORD_HEADER_BYTES {
        return Err("chunk index points outside the file".into());
    }
    if mmap[start] != op::CHUNK {
        return Err("chunk index does not point to a chunk record".into());
    }
    let length = u64_at(mmap, start + 1, "MCAP chunk record header")?;
    if length + RECORD_HEADER_BYTES as u64 != index.chunk_length {
        return Err("chunk index length disagrees with the chunk record".into());
    }
    let record = parse_record(op::CHUNK, &mmap[start + RECORD_HEADER_BYTES..end])
        .map_err(|error| format!("invalid chunk record: {error}"))?;
    let Record::Chunk { header, .. } = record else {
        return Err("chunk index points to a non-chunk record".into());
    };
    if header.compression != index.compression
        || header.compressed_size != index.compressed_size
        || header.uncompressed_size != index.uncompressed_size
        || header.message_start_time != index.message_start_time
        || header.message_end_time != index.message_end_time
    {
        return Err("chunk header disagrees with its summary index".into());
    }
    Ok(())
}

fn decode_event_batch(
    data: &[u8],
    geometry: Geometry,
) -> Result<Option<EventBatchSummary>, String> {
    if data.len() < 16 || &data[..4] != b"EVB1" {
        return Err("invalid EVB1 event payload header".into());
    }
    let count = u32_at(data, 4, "EVB1 event count")?;
    let count =
        usize::try_from(count).map_err(|error| format!("event count is invalid: {error}"))?;
    if count > MAX_BATCH_EVENTS {
        return Err(format!(
            "EVB1 event batch has {count} records; limit is {MAX_BATCH_EVENTS}"
        ));
    }
    let expected_len = count
        .checked_mul(10)
        .and_then(|length| length.checked_add(16))
        .ok_or("EVB1 event payload length overflows usize")?;
    if data.len() != expected_len {
        return Err(format!(
            "EVB1 event count/length mismatch: {count} records require {expected_len} bytes, found {}",
            data.len()
        ));
    }
    let base_us = u64_at(data, 8, "EVB1 event timestamp base")?;
    if count == 0 {
        if base_us != 0 {
            return Err("empty EVB1 event batch has a nonzero timestamp base".into());
        }
        return Ok(None);
    }
    let records = &data[16..];
    let mut previous_delta = 0_u32;
    let mut first_delta = 0_u32;
    let mut last_delta = 0_u32;
    let mut on_count = 0_u32;
    let mut off_count = 0_u32;
    let mut activity: Vec<(u64, u64, u64)> = Vec::new();
    let mut activity_bucket = u64::MAX;
    let mut activity_on = 0_u64;
    let mut activity_off = 0_u64;
    for (ordinal, record) in records.as_chunks::<10>().0.iter().enumerate() {
        let delta = u32_at(record, 0, "EVB1 event delta")?;
        let x = u16_at(record, 4, "EVB1 event x coordinate")?;
        let y = u16_at(record, 6, "EVB1 event y coordinate")?;
        let polarity = record[8];
        let padding = record[9];
        if polarity > 1 || padding != 0 {
            return Err("EVB1 event has invalid polarity or nonzero reserved byte".into());
        }
        if polarity == 1 {
            on_count += 1;
        } else {
            off_count += 1;
        }
        let absolute_us = base_us
            .checked_add(u64::from(delta))
            .ok_or("EVB1 absolute sensor timestamp exceeds uint64 microseconds")?;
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
            return Err(format!(
                "EVB1 event coordinate ({x}, {y}) exceeds device geometry {}x{}",
                geometry.width(),
                geometry.height()
            ));
        }
        if ordinal > 0 && delta < previous_delta {
            return Err("EVB1 event timestamps regress within a message".into());
        }
        if ordinal == 0 {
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
        .ok_or("EVB1 absolute sensor timestamp exceeds uint64 microseconds")?;
    let first_us = base_us
        .checked_add(u64::from(first_delta))
        .ok_or("EVB1 absolute sensor timestamp exceeds uint64 microseconds")?;
    Ok(Some(EventBatchSummary {
        count: count as u64,
        first_us,
        last_us,
        on_count,
        off_count,
        activity,
    }))
}

fn decode_trigger_batch(data: &[u8]) -> Result<Option<TriggerBatchSummary>, String> {
    if data.len() < 8 || &data[..4] != b"TRG1" {
        return Err("invalid TRG1 trigger payload header".into());
    }
    let count = u32_at(data, 4, "TRG1 trigger count")?;
    let count =
        usize::try_from(count).map_err(|error| format!("trigger count is invalid: {error}"))?;
    if count > MAX_BATCH_EVENTS {
        return Err(format!(
            "TRG1 trigger batch has {count} records; limit is {MAX_BATCH_EVENTS}"
        ));
    }
    let expected_len = count
        .checked_mul(10)
        .and_then(|length| length.checked_add(8))
        .ok_or("TRG1 trigger payload length overflows usize")?;
    if data.len() != expected_len {
        return Err(format!(
            "TRG1 trigger count/length mismatch: {count} records require {expected_len} bytes, found {}",
            data.len()
        ));
    }
    if count == 0 {
        return Ok(None);
    }
    let records = &data[8..];
    let mut previous_us = None;
    let mut first_us = 0_u64;
    let mut last_us = 0_u64;
    for (ordinal, record) in records.as_chunks::<10>().0.iter().enumerate() {
        let timestamp_us = u64_at(record, 0, "TRG1 trigger timestamp")?;
        let rising = record[9];
        if rising > 1 {
            return Err("TRG1 trigger has invalid rising edge value".into());
        }
        if previous_us.is_some_and(|previous| timestamp_us < previous) {
            return Err("TRG1 trigger timestamps regress within a message".into());
        }
        if ordinal == 0 {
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

fn validate_rate_batch(data: &[u8]) -> Result<(), String> {
    if data.len() < 8 || &data[..4] != b"RTE1" {
        return Err("invalid RTE1 rate payload header".into());
    }
    let count = u32_at(data, 4, "RTE1 rate count")?;
    let count =
        usize::try_from(count).map_err(|error| format!("rate count is invalid: {error}"))?;
    if count > MAX_BATCH_EVENTS {
        return Err(format!(
            "RTE1 rate batch has {count} records; limit is {MAX_BATCH_EVENTS}"
        ));
    }
    let expected_len = count
        .checked_mul(24)
        .and_then(|length| length.checked_add(8))
        .ok_or("RTE1 rate payload length overflows usize")?;
    if data.len() != expected_len {
        return Err("RTE1 rate count/length mismatch".into());
    }
    for record in data[8..].as_chunks::<24>().0 {
        for offset in [8, 12, 16, 20] {
            let value = f32_at(record, offset, "RTE1 rate value")?;
            if !value.is_finite() || value < 0.0 {
                return Err("RTE1 rate contains an invalid value".into());
            }
        }
    }
    Ok(())
}

fn validate_frame_batch(data: &[u8], geometry: Geometry) -> Result<(), String> {
    if data.len() < 16 || &data[..4] != b"FRM1" {
        return Err("invalid FRM1 frame payload header".into());
    }
    let width = u16_at(data, 12, "FRM1 frame width")?;
    let height = u16_at(data, 14, "FRM1 frame height")?;
    let Ok(frame) =
        SensorGeometry::new_bounded(u32::from(width), u32::from(height), UINT16_SENSOR_BOUNDS)
    else {
        return Err("FRM1 frame geometry exceeds the device bounds".into());
    };
    if !frame.fits_within(geometry.0) {
        return Err("FRM1 frame geometry exceeds the device bounds".into());
    }
    let expected_len = frame
        .pixel_count_usize()
        .ok()
        .and_then(|pixels| pixels.checked_mul(3))
        .and_then(|bytes| bytes.checked_add(16))
        .ok_or("FRM1 frame payload length overflows usize")?;
    if data.len() != expected_len {
        return Err("FRM1 frame payload length is invalid".into());
    }
    Ok(())
}

fn buffered_crc(
    mut file: File,
    length: u64,
    buffer_bytes: usize,
) -> Result<(u32, u64, Duration), String> {
    if buffer_bytes == 0 {
        return Err("CRC buffer size is zero".into());
    }
    file.seek(SeekFrom::Start(0))
        .map_err(|error| format!("cannot seek CRC source: {error}"))?;
    let mut buffer = vec![0_u8; buffer_bytes];
    let mut hasher = Hasher::new();
    let mut remaining = length;
    let mut bytes_read = 0_u64;
    let start = Instant::now();
    while remaining > 0 {
        let capacity = u64::try_from(buffer.len()).map_err(|error| error.to_string())?;
        let take = usize::try_from(remaining.min(capacity))
            .map_err(|error| format!("CRC read length is invalid: {error}"))?;
        let read = file
            .read(&mut buffer[..take])
            .map_err(|error| format!("cannot read CRC source: {error}"))?;
        if read == 0 {
            return Err("CRC source ended before the data section was complete".into());
        }
        hasher.update(&buffer[..read]);
        bytes_read += read as u64;
        remaining -= read as u64;
    }
    Ok((hasher.finalize(), bytes_read, start.elapsed()))
}

#[cfg(test)]
mod tests {
    use super::{
        ACTIVITY_BIN_COUNT, IndexFile, ReplayIndexError, activity_bins, cleanup_failed_output,
        inspect_replay_index, source_identity, write_index_file,
    };
    use std::collections::BTreeMap;
    use std::fs;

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

    #[test]
    fn activity_bins_preserve_exact_counts_and_time_edges() {
        let mut activity = BTreeMap::new();
        activity.insert(0, (3, 4));
        activity.insert(255, (5, 6));
        let (on, off) = activity_bins(&activity, 0, 1_999_999);
        assert_eq!(on.iter().sum::<u64>(), 8);
        assert_eq!(off.iter().sum::<u64>(), 10);
        assert!(on[0] > 0);
        assert!(on[ACTIVITY_BIN_COUNT - 1] > 0);
    }

    #[test]
    fn post_write_source_mutation_removes_index_and_syncs_directory() {
        let scratch = tempfile::tempdir().unwrap();
        let source = scratch.path().join("source.mcap");
        fs::write(&source, b"source-prefix").unwrap();
        let identity = source_identity(&source).unwrap();
        let output = scratch.path().join("source.idx");
        let chunks = Vec::new();
        let channel_messages = BTreeMap::new();
        let activity = BTreeMap::new();
        let index = empty_index(identity, &chunks, &channel_messages, &activity);
        let error = write_index_file(&output, index, || {
            let mut file = fs::OpenOptions::new().append(true).open(&source).unwrap();
            std::io::Write::write_all(&mut file, b"-mutated").unwrap();
            file.sync_all().unwrap();
            if source_identity(&source)? != identity {
                Err(ReplayIndexError::SourceChanged)
            } else {
                Ok(())
            }
        })
        .unwrap_err();
        assert!(matches!(error, ReplayIndexError::SourceChanged));
        assert!(!output.exists());
        let names = fs::read_dir(scratch.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        assert_eq!(names, vec![std::ffi::OsString::from("source.mcap")]);

        let valid_output = scratch.path().join("valid.idx");
        let index = empty_index(identity, &chunks, &channel_messages, &activity);
        write_index_file(&valid_output, index, || Ok(())).unwrap();
        let bytes = fs::read(&valid_output).unwrap();
        let summary = inspect_replay_index(&bytes).unwrap();
        assert_eq!(summary.file_bytes, bytes.len() as u64);
        assert_eq!(&bytes[..8], b"PCAPRIDX");
    }

    #[test]
    fn replay_index_cleanup_failures_are_typed() {
        let scratch = tempfile::tempdir().unwrap();
        let directory_output = scratch.path().join("occupied");
        fs::create_dir(&directory_output).unwrap();
        let primary = ReplayIndexError::WriteOutput {
            source: std::io::Error::other("injected write failure"),
        };
        let error = cleanup_failed_output(&directory_output, primary);
        match &error {
            ReplayIndexError::CleanupFailed { primary, cleanup } => {
                assert!(matches!(
                    primary.as_ref(),
                    ReplayIndexError::WriteOutput { .. }
                ));
                assert!(matches!(
                    cleanup.as_ref(),
                    ReplayIndexError::CleanupOutput { destination, .. }
                        if destination == &directory_output
                ));
            }
            other => panic!("unexpected cleanup error: {other}"),
        }

        let missing_parent = scratch.path().join("missing").join("source.idx");
        let primary = ReplayIndexError::SyncDirectory {
            source: std::io::Error::other("injected directory sync failure"),
        };
        let error = cleanup_failed_output(&missing_parent, primary);
        match &error {
            ReplayIndexError::CleanupFailed { primary, cleanup } => {
                assert!(matches!(
                    primary.as_ref(),
                    ReplayIndexError::SyncDirectory { .. }
                ));
                assert!(matches!(
                    cleanup.as_ref(),
                    ReplayIndexError::CleanupDirectory { .. }
                ));
            }
            other => panic!("unexpected cleanup error: {other}"),
        }
    }
}
