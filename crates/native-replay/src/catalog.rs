use std::{
    borrow::Cow,
    collections::BTreeMap,
    mem::size_of,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use mcap::{
    read::{ChunkReader, footer},
    records::{ChunkHeader, ChunkIndex, MessageHeader, MessageIndexEntry, Record, op},
};

use crate::{
    EVENT_TOPIC, FRAME_TOPIC, MAX_DEVICE_ATTACHMENT_BYTES, MAX_REPLAY_CHUNKS, MAX_REPLAY_MESSAGES,
    NativeReplayError, NativeReplayResult, PIEZO_TOPIC, RATE_TOPIC, ReplayOptions, SeekStrategy,
    SensorGeometry, TRIGGER_TOPIC,
    payload::{
        decode_event_payload, decode_trigger_payload, validate_frame_payload, validate_rate_payload,
    },
    source::{
        ChannelSignature, SchemaSignature, SourceFile, channel_signature, expected_counts,
        read_device_attachment, read_metadata, schema_signature, sensor_geometry, visit_records,
    },
};

const RECORD_HEADER_BYTES: u64 = 9;
const FOOTER_RECORD_BYTES: usize = 29;
const DATA_END_RECORD_BYTES: u64 = 13;

#[derive(Clone, Copy, Debug)]
pub(crate) struct ReplayEntry {
    pub(crate) sensor_start_us: u64,
    pub(crate) sensor_end_us: u64,
    pub(crate) chunk_ordinal: usize,
    pub(crate) message_offset: Option<u32>,
    pub(crate) event_offset: u32,
    pub(crate) trigger_offset: u32,
    pub(crate) channel_id: u16,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ChunkCounts {
    pub(crate) message_count: u64,
    pub(crate) event_count: u64,
    pub(crate) trigger_count: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct ReplayChunk {
    pub(crate) file_offset: u64,
    pub(crate) length: u64,
    pub(crate) compressed_size: Option<u64>,
    pub(crate) compression: Option<String>,
    pub(crate) uncompressed_size: u64,
    pub(crate) has_message_indexes: bool,
    pub(crate) message_start_time: u64,
    pub(crate) message_end_time: u64,
    pub(crate) counts: Option<ChunkCounts>,
}

#[derive(Clone, Debug)]
pub(crate) struct Catalog {
    pub(crate) geometry: SensorGeometry,
    pub(crate) entries: Vec<ReplayEntry>,
    pub(crate) chunks: Vec<ReplayChunk>,
    pub(crate) sensor_end_by_order: Vec<u64>,
    pub(crate) event_start_order: Vec<u32>,
    pub(crate) trigger_start_order: Vec<u32>,
    pub(crate) event_channel_id: u16,
    pub(crate) trigger_channel_id: u16,
    pub(crate) rate_channel_id: Option<u16>,
    pub(crate) frame_channel_id: Option<u16>,
    pub(crate) piezo_channel_id: Option<u16>,
    pub(crate) event_count: Option<u64>,
    pub(crate) trigger_count: Option<u64>,
    pub(crate) message_count: Option<u64>,
    pub(crate) sensor_start_us: u64,
    pub(crate) sensor_end_us: u64,
    pub(crate) sensor_bounds_complete: bool,
    pub(crate) first_sensor_log_time: u64,
    pub(crate) last_sensor_log_time: u64,
    pub(crate) seek_strategy: SeekStrategy,
    pub(crate) index_bytes: usize,
    pub(crate) device_attachment: Option<Vec<u8>>,
    pub(crate) activity_on: Vec<u32>,
    pub(crate) activity_off: Vec<u32>,
    pub(crate) complete: bool,
}

pub(crate) struct OpenBuild {
    pub(crate) catalog: Catalog,
    pub(crate) summary: Option<Arc<mcap::Summary>>,
    pub(crate) signatures: Signatures,
    pub(crate) expected_events: Option<u64>,
    pub(crate) expected_triggers: Option<u64>,
    pub(crate) summary_load: Duration,
    pub(crate) catalog_build: Duration,
    pub(crate) open_chunks_decoded: usize,
    pub(crate) open_bytes_decompressed: u64,
    pub(crate) data_end: usize,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Signatures {
    pub(crate) schemas: BTreeMap<u16, SchemaSignature>,
    pub(crate) channels: BTreeMap<u16, ChannelSignature>,
    pub(crate) event_channel_id: Option<u16>,
    pub(crate) trigger_channel_id: Option<u16>,
    pub(crate) rate_channel_id: Option<u16>,
    pub(crate) frame_channel_id: Option<u16>,
    pub(crate) piezo_channel_id: Option<u16>,
}

#[derive(Clone, Copy, Debug)]
struct RawChunk {
    offset: u64,
    length: u64,
}

#[derive(Clone, Copy, Debug)]
struct ChunkSensor {
    first_us: u64,
    last_us: u64,
    first_log_time: u64,
    last_log_time: u64,
}

const ACTIVITY_BIN_COUNT: usize = 256;
const ACTIVITY_BUCKET_US: u64 = 10_000;
const MAX_ACTIVITY_BUCKETS: usize = 1_000_000;

struct Builder<'a> {
    bytes: &'a [u8],
    geometry: SensorGeometry,
    options: &'a ReplayOptions,
    expected_chunks: &'a [ReplayChunk],
    cancel: &'a AtomicBool,
    activity: BTreeMap<u64, (u64, u64)>,
    entries: Vec<ReplayEntry>,
    chunks: Vec<ReplayChunk>,
    signatures: Signatures,
    channel_message_counts: BTreeMap<u16, u64>,
    last_event_us: Option<u64>,
    last_trigger_us: Option<u64>,
    message_count: u64,
    event_count: u64,
    trigger_count: u64,
    sensor_start_us: Option<u64>,
    sensor_end_us: Option<u64>,
    chunk_indexes_available: bool,
    device_attachment: Option<Vec<u8>>,
    header_seen: bool,
    data_end_seen: bool,
}

pub(crate) fn open(source: &SourceFile, options: &ReplayOptions) -> NativeReplayResult<OpenBuild> {
    let started = Instant::now();
    let bytes = source.bytes();
    let footer = footer(bytes)?;
    let footer_start = bytes
        .len()
        .checked_sub(8 + FOOTER_RECORD_BYTES)
        .ok_or_else(|| NativeReplayError::InvalidSource("MCAP is too short".to_owned()))?;
    let summary_started = Instant::now();
    let summary = mcap::Summary::read(bytes)?;
    let summary_load = summary_started.elapsed();
    let has_summary = footer.summary_start != 0;
    if has_summary != summary.is_some() {
        return Err(NativeReplayError::InvalidSource(
            "MCAP footer and summary disagree".to_owned(),
        ));
    }
    let data_end = if has_summary {
        usize::try_from(footer.summary_start).map_err(|_| {
            NativeReplayError::InvalidSource("MCAP summary offset exceeds usize".to_owned())
        })?
    } else {
        footer_start
    };
    if data_end > footer_start || data_end < 8 + RECORD_HEADER_BYTES as usize {
        return Err(NativeReplayError::InvalidSource(
            "MCAP data section bounds are invalid".to_owned(),
        ));
    }
    let summary = summary.map(Arc::new);
    let (geometry, signatures, chunks, expected_events, expected_triggers, attachment) =
        if let Some(summary) = summary.as_deref() {
            let chunk_indexes = summary_chunk_indexes(Some(summary), data_end)?;
            let stats = summary.stats.as_ref();
            if let Some(stats) = stats {
                if stats.chunk_count as usize != chunk_indexes.len() {
                    return Err(NativeReplayError::InvalidSource(
                        "MCAP summary chunk index count disagrees with its statistics".to_owned(),
                    ));
                }
                if stats.message_count > MAX_REPLAY_MESSAGES as u64 {
                    return Err(NativeReplayError::LimitExceeded(format!(
                        "replay message count exceeds {MAX_REPLAY_MESSAGES}"
                    )));
                }
                if stats.channel_count as usize != summary.channels.len()
                    || stats.schema_count as usize != summary.schemas.len()
                {
                    return Err(NativeReplayError::InvalidSource(
                        "MCAP channel or schema count disagrees with its statistics".to_owned(),
                    ));
                }
            }
            let metadata = read_metadata(source, Some(summary))?;
            let geometry = sensor_geometry(&metadata)?;
            let signatures = signatures_from_summary(summary, geometry)?;
            let chunks = build_indexed_chunks(&chunk_indexes, options)?;
            let (expected_events, expected_triggers) = expected_counts(&metadata)?;
            let attachment = read_device_attachment(source, Some(summary))?;
            (
                geometry,
                signatures,
                chunks,
                expected_events,
                expected_triggers,
                attachment,
            )
        } else {
            let scanned = scan_data_section(bytes, data_end, options)?;
            let geometry = sensor_geometry(&scanned.metadata)?;
            scanned.signatures.validate(geometry)?;
            let (expected_events, expected_triggers) = expected_counts(&scanned.metadata)?;
            (
                geometry,
                scanned.signatures,
                scanned.chunks,
                expected_events,
                expected_triggers,
                scanned.attachment,
            )
        };
    if chunks.is_empty() {
        return Err(NativeReplayError::InvalidSource(
            "MCAP contains no chunks".to_owned(),
        ));
    }
    if chunks.len() > MAX_REPLAY_CHUNKS {
        return Err(NativeReplayError::LimitExceeded(format!(
            "replay chunk count exceeds {MAX_REPLAY_CHUNKS}"
        )));
    }
    let (event_channel_id, trigger_channel_id) = signatures.require_sensor_channels()?;
    let chunk_indexes_available = summary
        .as_deref()
        .is_some_and(|summary| !summary.chunk_indexes.is_empty());
    let seek_strategy = if chunk_indexes_available {
        if chunks.iter().all(|chunk| {
            chunk.has_message_indexes
                || (chunk.message_start_time == 0 && chunk.message_end_time == 0)
        }) {
            SeekStrategy::ChunkMessageIndex
        } else {
            SeekStrategy::ChunkIndex
        }
    } else {
        SeekStrategy::SequentialScan
    };
    let projected_index_bytes = projected_entry_bytes(&summary, &signatures, &chunks);
    if projected_index_bytes > options.max_index_bytes {
        return Err(NativeReplayError::LimitExceeded(format!(
            "replay index exceeds {} bytes",
            options.max_index_bytes
        )));
    }
    let sensor_bounds_complete = chunk_times_monotonic(&chunks);
    let probe = probe_sensor_bounds(
        bytes,
        &chunks,
        geometry,
        event_channel_id,
        trigger_channel_id,
        &signatures,
    )?;
    let index_bytes = chunks
        .capacity()
        .saturating_mul(size_of::<ReplayChunk>())
        .saturating_add(
            chunks
                .len()
                .saturating_mul(size_of::<Option<ChunkCounts>>()),
        )
        .saturating_add(chunks.len().saturating_mul(2 * size_of::<(u32, u64)>()))
        .saturating_add(size_of::<Catalog>());
    if index_bytes > options.max_index_bytes {
        return Err(NativeReplayError::LimitExceeded(format!(
            "replay index uses {index_bytes} bytes; limit is {}",
            options.max_index_bytes
        )));
    }
    let message_count = summary
        .as_deref()
        .and_then(|summary| summary.stats.as_ref())
        .map(|stats| stats.message_count);
    let catalog = Catalog {
        geometry,
        entries: Vec::new(),
        chunks,
        sensor_end_by_order: Vec::new(),
        event_start_order: Vec::new(),
        trigger_start_order: Vec::new(),
        event_channel_id,
        trigger_channel_id,
        rate_channel_id: signatures.rate_channel_id,
        frame_channel_id: signatures.frame_channel_id,
        piezo_channel_id: signatures.piezo_channel_id,
        event_count: expected_events,
        trigger_count: expected_triggers,
        message_count,
        sensor_start_us: probe.start_us,
        sensor_end_us: probe.end_us,
        sensor_bounds_complete,
        first_sensor_log_time: probe.first_log_time,
        last_sensor_log_time: probe.last_log_time,
        seek_strategy,
        index_bytes,
        device_attachment: attachment,
        activity_on: Vec::new(),
        activity_off: Vec::new(),
        complete: false,
    };
    Ok(OpenBuild {
        catalog,
        summary,
        signatures,
        expected_events,
        expected_triggers,
        summary_load,
        catalog_build: started.elapsed(),
        open_chunks_decoded: probe.chunks_decoded,
        open_bytes_decompressed: probe.bytes_decompressed,
        data_end,
    })
}

pub(crate) struct FullBuildInput<'a> {
    pub(crate) bytes: &'a [u8],
    pub(crate) data_end: usize,
    pub(crate) summary: Option<&'a mcap::Summary>,
    pub(crate) signatures: &'a Signatures,
    pub(crate) expected_chunks: &'a [ReplayChunk],
    pub(crate) geometry: SensorGeometry,
    pub(crate) options: &'a ReplayOptions,
    pub(crate) expected_events: Option<u64>,
    pub(crate) expected_triggers: Option<u64>,
    pub(crate) cancelled: &'a AtomicBool,
}

pub(crate) fn build_full(input: FullBuildInput<'_>) -> NativeReplayResult<Catalog> {
    let FullBuildInput {
        bytes,
        data_end,
        summary,
        signatures,
        expected_chunks,
        geometry,
        options,
        expected_events,
        expected_triggers,
        cancelled,
    } = input;
    let summary_chunks = summary_chunk_indexes(summary, data_end)?;
    let chunk_indexes_available = !summary_chunks.is_empty();
    let mut builder = Builder {
        bytes,
        geometry,
        options,
        expected_chunks,
        cancel: cancelled,
        activity: BTreeMap::new(),
        entries: Vec::new(),
        chunks: Vec::with_capacity(expected_chunks.len()),
        signatures: signatures.clone(),
        channel_message_counts: BTreeMap::new(),
        last_event_us: None,
        last_trigger_us: None,
        message_count: 0,
        event_count: 0,
        trigger_count: 0,
        sensor_start_us: None,
        sensor_end_us: None,
        chunk_indexes_available,
        device_attachment: None,
        header_seen: false,
        data_end_seen: false,
    };
    if let Some(summary) = summary {
        builder.seed_summary(summary)?;
    }
    let data = &bytes[8..data_end];
    visit_records(data, |record| {
        builder.handle_record(record, summary, &summary_chunks)
    })?;
    builder.finish(summary, expected_events, expected_triggers)
}

struct ScannedSource {
    chunks: Vec<ReplayChunk>,
    signatures: Signatures,
    metadata: BTreeMap<String, BTreeMap<String, String>>,
    attachment: Option<Vec<u8>>,
}

fn scan_data_section(
    bytes: &[u8],
    data_end: usize,
    options: &ReplayOptions,
) -> NativeReplayResult<ScannedSource> {
    let raw_chunks = scan_raw_chunks(bytes, data_end)?;
    let mut chunks = Vec::with_capacity(raw_chunks.len());
    for (ordinal, raw) in raw_chunks.iter().enumerate() {
        let chunk = chunk_from_raw(bytes, *raw, ordinal, options, false)?;
        chunks.push(chunk);
    }
    let mut signatures = Signatures::default();
    let mut metadata = BTreeMap::new();
    let mut attachment = None;
    visit_records(&bytes[8..data_end], |record| {
        match record {
            Record::Header(_) | Record::Chunk { .. } | Record::DataEnd(_) => {}
            Record::Schema { header, data } => {
                signatures.insert_schema(
                    header.id,
                    schema_signature(&header.name, &header.encoding, &data),
                )?;
            }
            Record::Channel(channel) => {
                signatures.insert_channel(
                    channel.id,
                    channel_signature(
                        &channel.topic,
                        &channel.message_encoding,
                        channel.schema_id,
                        &channel.metadata,
                    ),
                )?;
            }
            Record::Metadata(record) => {
                insert_metadata(&mut metadata, record)?;
            }
            Record::Attachment { header, data, .. } => {
                if header.name == "device.pcapmsg" {
                    if data.len() > MAX_DEVICE_ATTACHMENT_BYTES {
                        return Err(NativeReplayError::LimitExceeded(format!(
                            "device attachment exceeds {MAX_DEVICE_ATTACHMENT_BYTES} bytes"
                        )));
                    }
                    if attachment.replace(data.into_owned()).is_some() {
                        return Err(NativeReplayError::InvalidSource(
                            "MCAP contains more than one device attachment".to_owned(),
                        ));
                    }
                }
            }
            Record::Message { .. } => {
                return Err(NativeReplayError::UnsupportedLayout(
                    "messages outside MCAP chunks are not supported".to_owned(),
                ));
            }
            _ => {}
        }
        Ok(())
    })?;
    for (ordinal, chunk) in chunks.iter().enumerate() {
        if signatures.event_channel_id.is_some() && signatures.trigger_channel_id.is_some() {
            break;
        }
        let (header, data) = read_chunk_payload(bytes, chunk, ordinal)?;
        let mut reader = ChunkReader::new(header, data)?;
        for record in &mut reader {
            match record? {
                Record::Schema { header, data } => {
                    signatures.insert_schema(
                        header.id,
                        schema_signature(&header.name, &header.encoding, &data),
                    )?;
                }
                Record::Channel(channel) => {
                    signatures.insert_channel(
                        channel.id,
                        channel_signature(
                            &channel.topic,
                            &channel.message_encoding,
                            channel.schema_id,
                            &channel.metadata,
                        ),
                    )?;
                }
                Record::Message { .. } => {}
                _ => {}
            }
        }
    }
    Ok(ScannedSource {
        chunks,
        signatures,
        metadata,
        attachment,
    })
}

fn signatures_from_summary(
    summary: &mcap::Summary,
    geometry: SensorGeometry,
) -> NativeReplayResult<Signatures> {
    let mut signatures = Signatures::default();
    for (schema_id, schema) in &summary.schemas {
        signatures.insert_schema(
            *schema_id,
            schema_signature(&schema.name, &schema.encoding, schema.data.as_ref()),
        )?;
    }
    for (channel_id, channel) in &summary.channels {
        let schema = channel.schema.as_ref().ok_or_else(|| {
            NativeReplayError::InvalidSource(format!("channel {} has no schema", channel.topic))
        })?;
        signatures.insert_channel(
            *channel_id,
            channel_signature(
                &channel.topic,
                &channel.message_encoding,
                schema.id,
                &channel.metadata,
            ),
        )?;
    }
    signatures.validate(geometry)?;
    Ok(signatures)
}

impl Signatures {
    fn insert_schema(&mut self, id: u16, signature: SchemaSignature) -> NativeReplayResult<()> {
        crate::source::validate_schema(&signature)?;
        if let Some(existing) = self.schemas.get(&id) {
            if existing != &signature {
                return Err(NativeReplayError::InvalidSource(
                    "MCAP repeats a schema with different contents".to_owned(),
                ));
            }
            return Ok(());
        }
        self.schemas.insert(id, signature);
        Ok(())
    }

    fn insert_channel(&mut self, id: u16, signature: ChannelSignature) -> NativeReplayResult<()> {
        if !self.schemas.contains_key(&signature.schema_id) {
            return Err(NativeReplayError::InvalidSource(format!(
                "channel {} references unknown schema {}",
                signature.topic, signature.schema_id
            )));
        }
        if let Some(existing) = self.channels.get(&id) {
            if existing != &signature {
                return Err(NativeReplayError::InvalidSource(
                    "MCAP repeats a channel with different contents".to_owned(),
                ));
            }
            return Ok(());
        }
        self.channels.insert(id, signature.clone());
        match signature.topic.as_str() {
            EVENT_TOPIC => set_once(&mut self.event_channel_id, id, EVENT_TOPIC)?,
            TRIGGER_TOPIC => set_once(&mut self.trigger_channel_id, id, TRIGGER_TOPIC)?,
            RATE_TOPIC => set_once(&mut self.rate_channel_id, id, RATE_TOPIC)?,
            FRAME_TOPIC => set_once(&mut self.frame_channel_id, id, FRAME_TOPIC)?,
            PIEZO_TOPIC => set_once(&mut self.piezo_channel_id, id, PIEZO_TOPIC)?,
            other => {
                return Err(NativeReplayError::InvalidSource(format!(
                    "MCAP channel topic {other} is not supported"
                )));
            }
        }
        Ok(())
    }

    fn validate(&self, geometry: SensorGeometry) -> NativeReplayResult<()> {
        for channel in self.channels.values() {
            let schema = self.schemas.get(&channel.schema_id).ok_or_else(|| {
                NativeReplayError::InvalidSource(format!(
                    "channel {} references unknown schema {}",
                    channel.topic, channel.schema_id
                ))
            })?;
            crate::source::validate_channel(channel, schema, geometry)?;
        }
        Ok(())
    }

    pub(crate) fn require_sensor_channels(&self) -> NativeReplayResult<(u16, u16)> {
        let event_channel_id = self.event_channel_id.ok_or_else(|| {
            NativeReplayError::InvalidSource("MCAP is missing the /events channel".to_owned())
        })?;
        let trigger_channel_id = self.trigger_channel_id.ok_or_else(|| {
            NativeReplayError::InvalidSource("MCAP is missing the /triggers channel".to_owned())
        })?;
        Ok((event_channel_id, trigger_channel_id))
    }
}

fn build_indexed_chunks(
    indexes: &[ChunkIndex],
    options: &ReplayOptions,
) -> NativeReplayResult<Vec<ReplayChunk>> {
    let mut chunks = Vec::with_capacity(indexes.len());
    for (ordinal, index) in indexes.iter().enumerate() {
        if index.uncompressed_size > options.max_chunk_bytes as u64 {
            return Err(NativeReplayError::LimitExceeded(format!(
                "chunk {ordinal} is {} bytes; limit is {}",
                index.uncompressed_size, options.max_chunk_bytes
            )));
        }
        chunks.push(ReplayChunk {
            file_offset: index.chunk_start_offset,
            length: index.chunk_length,
            compressed_size: Some(index.compressed_size),
            compression: Some(index.compression.clone()),
            uncompressed_size: index.uncompressed_size,
            has_message_indexes: !index.message_index_offsets.is_empty(),
            message_start_time: index.message_start_time,
            message_end_time: index.message_end_time,
            counts: None,
        });
    }
    Ok(chunks)
}

fn chunk_from_raw(
    bytes: &[u8],
    raw: RawChunk,
    ordinal: usize,
    options: &ReplayOptions,
    has_message_indexes: bool,
) -> NativeReplayResult<ReplayChunk> {
    chunk_from_record(bytes, raw, ordinal, options, has_message_indexes)
}

fn chunk_from_record(
    bytes: &[u8],
    raw: RawChunk,
    ordinal: usize,
    options: &ReplayOptions,
    has_message_indexes: bool,
) -> NativeReplayResult<ReplayChunk> {
    let start = usize::try_from(raw.offset)
        .map_err(|_| NativeReplayError::InvalidSource("chunk offset exceeds usize".to_owned()))?;
    let end = usize::try_from(raw.length)
        .ok()
        .and_then(|length| start.checked_add(length))
        .ok_or_else(|| NativeReplayError::InvalidSource("chunk length overflows".to_owned()))?;
    if end > bytes.len() || end.saturating_sub(start) < RECORD_HEADER_BYTES as usize {
        return Err(NativeReplayError::InvalidSource(format!(
            "chunk {ordinal} points outside the source"
        )));
    }
    if bytes[start] != op::CHUNK {
        return Err(NativeReplayError::InvalidSource(format!(
            "chunk {ordinal} is not an MCAP chunk"
        )));
    }
    let record = mcap::parse_record(op::CHUNK, &bytes[start + 9..end])?;
    let Record::Chunk { header, data } = record else {
        return Err(NativeReplayError::InvalidSource(format!(
            "chunk {ordinal} is not an MCAP chunk"
        )));
    };
    if header.compressed_size != data.len() as u64 {
        return Err(NativeReplayError::InvalidSource(format!(
            "chunk {ordinal} compressed size disagrees with its record"
        )));
    }
    if header.uncompressed_size > options.max_chunk_bytes as u64 {
        return Err(NativeReplayError::LimitExceeded(format!(
            "chunk {ordinal} is {} bytes; limit is {}",
            header.uncompressed_size, options.max_chunk_bytes
        )));
    }
    Ok(ReplayChunk {
        file_offset: raw.offset,
        length: raw.length,
        compressed_size: Some(header.compressed_size),
        compression: Some(header.compression),
        uncompressed_size: header.uncompressed_size,
        has_message_indexes,
        message_start_time: header.message_start_time,
        message_end_time: header.message_end_time,
        counts: None,
    })
}

fn chunk_times_monotonic(chunks: &[ReplayChunk]) -> bool {
    chunks.windows(2).all(|pair| {
        pair[0].message_start_time <= pair[1].message_start_time
            && pair[0].message_end_time <= pair[1].message_end_time
    })
}

fn projected_entry_bytes(
    summary: &Option<Arc<mcap::Summary>>,
    signatures: &Signatures,
    chunks: &[ReplayChunk],
) -> usize {
    let entry_bytes = size_of::<ReplayEntry>() + 2 * size_of::<u32>() + size_of::<u64>();
    let entries = summary
        .as_deref()
        .and_then(|summary| summary.stats.as_ref())
        .map(|stats| {
            signatures
                .event_channel_id
                .and_then(|id| stats.channel_message_counts.get(&id).copied())
                .unwrap_or(0)
                .saturating_add(
                    signatures
                        .trigger_channel_id
                        .and_then(|id| stats.channel_message_counts.get(&id).copied())
                        .unwrap_or(0),
                )
        })
        .unwrap_or(0);
    usize::try_from(entries)
        .unwrap_or(usize::MAX)
        .saturating_mul(entry_bytes)
        .saturating_add(chunks.len().saturating_mul(size_of::<ReplayChunk>()))
        .saturating_add(chunks.len().saturating_mul(2 * size_of::<(u32, u64)>()))
}

struct BoundsProbe {
    start_us: u64,
    end_us: u64,
    first_log_time: u64,
    last_log_time: u64,
    chunks_decoded: usize,
    bytes_decompressed: u64,
}

fn probe_sensor_bounds(
    bytes: &[u8],
    chunks: &[ReplayChunk],
    geometry: SensorGeometry,
    event_channel_id: u16,
    trigger_channel_id: u16,
    signatures: &Signatures,
) -> NativeReplayResult<BoundsProbe> {
    let mut first = None;
    let mut chunks_decoded = 0_usize;
    let mut bytes_decompressed = 0_u64;
    for (ordinal, chunk) in chunks.iter().enumerate() {
        let probed = probe_chunk(
            bytes,
            chunk,
            ordinal,
            geometry,
            event_channel_id,
            trigger_channel_id,
            signatures,
        )?;
        chunks_decoded += 1;
        bytes_decompressed = bytes_decompressed.saturating_add(chunk.uncompressed_size);
        if let Some(sensor) = probed {
            first = Some((ordinal, sensor));
            break;
        }
    }
    let (first_ordinal, first_sensor) = first.ok_or_else(|| {
        NativeReplayError::InvalidSource(
            "MCAP contains no event or trigger sensor messages".to_owned(),
        )
    })?;
    let last = if first_ordinal + 1 == chunks.len() {
        first_sensor
    } else {
        let mut last = None;
        for ordinal in (first_ordinal + 1..chunks.len()).rev() {
            let probed = probe_chunk(
                bytes,
                &chunks[ordinal],
                ordinal,
                geometry,
                event_channel_id,
                trigger_channel_id,
                signatures,
            )?;
            chunks_decoded += 1;
            bytes_decompressed =
                bytes_decompressed.saturating_add(chunks[ordinal].uncompressed_size);
            if let Some(sensor) = probed {
                last = Some(sensor);
                break;
            }
        }
        last.ok_or_else(|| {
            NativeReplayError::InvalidSource(
                "MCAP contains no event or trigger sensor messages".to_owned(),
            )
        })?
    };
    Ok(BoundsProbe {
        start_us: first_sensor.first_us.min(last.first_us),
        end_us: first_sensor.last_us.max(last.last_us),
        first_log_time: first_sensor.first_log_time,
        last_log_time: last.last_log_time,
        chunks_decoded,
        bytes_decompressed,
    })
}

fn probe_chunk(
    bytes: &[u8],
    chunk: &ReplayChunk,
    ordinal: usize,
    geometry: SensorGeometry,
    event_channel_id: u16,
    trigger_channel_id: u16,
    signatures: &Signatures,
) -> NativeReplayResult<Option<ChunkSensor>> {
    let (header, data) = read_chunk_payload(bytes, chunk, ordinal)?;
    let mut first: Option<(u64, u64)> = None;
    let mut last: Option<(u64, u64)> = None;
    let mut log_start = None;
    let mut log_end = None;
    let mut message_count = 0_u64;
    let mut reader = ChunkReader::new(header, data)?;
    for record in &mut reader {
        match record? {
            Record::Schema { .. } | Record::Channel(_) => {}
            Record::Message { header, data } => {
                message_count += 1;
                log_start = Some(
                    log_start.map_or(header.log_time, |value: u64| value.min(header.log_time)),
                );
                log_end =
                    Some(log_end.map_or(header.log_time, |value: u64| value.max(header.log_time)));
                if header.channel_id == event_channel_id {
                    if let Some(summary) = decode_event_payload(&data, geometry, |_| {})? {
                        let entry = (summary.first_us, header.log_time);
                        first =
                            Some(first.map_or(entry, |value| {
                                if entry.0 < value.0 { entry } else { value }
                            }));
                        let entry = (summary.last_us, header.log_time);
                        last =
                            Some(last.map_or(
                                entry,
                                |value| {
                                    if entry.0 > value.0 { entry } else { value }
                                },
                            ));
                    }
                } else if header.channel_id == trigger_channel_id {
                    if let Some(summary) = decode_trigger_payload(&data, |_| {})? {
                        let entry = (summary.first_us, header.log_time);
                        first =
                            Some(first.map_or(entry, |value| {
                                if entry.0 < value.0 { entry } else { value }
                            }));
                        let entry = (summary.last_us, header.log_time);
                        last =
                            Some(last.map_or(
                                entry,
                                |value| {
                                    if entry.0 > value.0 { entry } else { value }
                                },
                            ));
                    }
                } else {
                    let channel = signatures.channels.get(&header.channel_id).ok_or_else(|| {
                        NativeReplayError::InvalidSource(format!(
                            "chunk {ordinal} references unknown channel {}",
                            header.channel_id
                        ))
                    })?;
                    match channel.topic.as_str() {
                        RATE_TOPIC => validate_rate_payload(&data)?,
                        FRAME_TOPIC => validate_frame_payload(&data, geometry)?,
                        PIEZO_TOPIC => {
                            native_stream_types::decode_piezo_batch(&data).map_err(|error| {
                                NativeReplayError::InvalidSource(format!(
                                    "chunk {ordinal} piezo payload is invalid: {error}"
                                ))
                            })?;
                        }
                        other => {
                            return Err(NativeReplayError::InvalidSource(format!(
                                "chunk {ordinal} has unsupported channel {other}"
                            )));
                        }
                    }
                }
            }
            _ => {
                return Err(NativeReplayError::UnsupportedLayout(format!(
                    "MCAP chunk {ordinal} contains an unsupported record"
                )));
            }
        }
    }
    let observed_bounds = if message_count == 0 {
        (0, 0)
    } else {
        (
            log_start.ok_or_else(|| {
                NativeReplayError::InvalidSource(format!(
                    "chunk {ordinal} has messages without a log start"
                ))
            })?,
            log_end.ok_or_else(|| {
                NativeReplayError::InvalidSource(format!(
                    "chunk {ordinal} has messages without a log end"
                ))
            })?,
        )
    };
    if observed_bounds != (chunk.message_start_time, chunk.message_end_time) {
        return Err(NativeReplayError::InvalidSource(format!(
            "chunk {ordinal} log bounds {observed_bounds:?} disagree with its header {:?}",
            (chunk.message_start_time, chunk.message_end_time)
        )));
    }
    match (first, last) {
        (Some(first), Some(last)) => Ok(Some(ChunkSensor {
            first_us: first.0,
            last_us: last.0,
            first_log_time: first.1,
            last_log_time: last.1,
        })),
        (None, None) => Ok(None),
        _ => Err(NativeReplayError::InvalidSource(format!(
            "chunk {ordinal} has an incomplete sensor range"
        ))),
    }
}

pub(crate) fn read_chunk_payload<'a>(
    bytes: &'a [u8],
    chunk: &ReplayChunk,
    ordinal: usize,
) -> NativeReplayResult<(ChunkHeader, &'a [u8])> {
    let start = usize::try_from(chunk.file_offset)
        .map_err(|_| NativeReplayError::InvalidSource("chunk offset exceeds usize".to_owned()))?;
    let end = usize::try_from(chunk.length)
        .ok()
        .and_then(|length| start.checked_add(length))
        .ok_or_else(|| NativeReplayError::InvalidSource("chunk length overflows".to_owned()))?;
    if end > bytes.len() || end.saturating_sub(start) < RECORD_HEADER_BYTES as usize {
        return Err(NativeReplayError::InvalidSource(format!(
            "chunk {ordinal} points outside the source"
        )));
    }
    if bytes[start] != op::CHUNK {
        return Err(NativeReplayError::InvalidSource(format!(
            "chunk {ordinal} is not an MCAP chunk"
        )));
    }
    let record = mcap::parse_record(op::CHUNK, &bytes[start + 9..end])?;
    let Record::Chunk { header, data } = record else {
        return Err(NativeReplayError::InvalidSource(format!(
            "chunk {ordinal} is not an MCAP chunk"
        )));
    };
    if header.compressed_size != data.len() as u64 {
        return Err(NativeReplayError::InvalidSource(format!(
            "chunk {ordinal} compressed size disagrees with its record"
        )));
    }
    if chunk
        .compressed_size
        .is_some_and(|size| size != header.compressed_size)
    {
        return Err(NativeReplayError::InvalidSource(format!(
            "chunk {ordinal} compressed size changed"
        )));
    }
    if chunk
        .compression
        .as_deref()
        .is_some_and(|compression| compression != header.compression.as_str())
    {
        return Err(NativeReplayError::InvalidSource(format!(
            "chunk {ordinal} compression changed"
        )));
    }
    if header.uncompressed_size != chunk.uncompressed_size {
        return Err(NativeReplayError::InvalidSource(format!(
            "chunk {ordinal} uncompressed size changed"
        )));
    }
    if header.message_start_time != chunk.message_start_time
        || header.message_end_time != chunk.message_end_time
    {
        return Err(NativeReplayError::InvalidSource(format!(
            "chunk {ordinal} time bounds changed"
        )));
    }
    let data = match data {
        Cow::Borrowed(data) => data,
        Cow::Owned(_) => {
            return Err(NativeReplayError::InvalidSource(format!(
                "chunk {ordinal} payload is not borrowed from the source"
            )));
        }
    };
    Ok((header, data))
}

fn scan_raw_chunks(bytes: &[u8], data_end: usize) -> NativeReplayResult<Vec<RawChunk>> {
    let mut chunks = Vec::new();
    let mut offset = 8_usize;
    let mut header_seen = false;
    let mut data_end_seen = false;
    while offset < data_end {
        let header_end = offset
            .checked_add(RECORD_HEADER_BYTES as usize)
            .ok_or_else(|| {
                NativeReplayError::InvalidSource("record header overflows".to_owned())
            })?;
        if header_end > data_end {
            return Err(NativeReplayError::InvalidSource(
                "MCAP record header is truncated".to_owned(),
            ));
        }
        let opcode = bytes[offset];
        let length = u64::from_le_bytes(
            bytes[offset + 1..header_end]
                .try_into()
                .expect("nine-byte MCAP record header"),
        );
        let record_end = header_end
            .checked_add(usize::try_from(length).map_err(|_| {
                NativeReplayError::InvalidSource("MCAP record length exceeds usize".to_owned())
            })?)
            .ok_or_else(|| {
                NativeReplayError::InvalidSource("MCAP record length overflows".to_owned())
            })?;
        if record_end > data_end {
            return Err(NativeReplayError::InvalidSource(
                "MCAP record extends past the data section".to_owned(),
            ));
        }
        match opcode {
            op::HEADER => {
                if offset != 8 || header_seen {
                    return Err(NativeReplayError::InvalidSource(
                        "MCAP header record is not the first record".to_owned(),
                    ));
                }
                header_seen = true;
            }
            op::CHUNK => {
                if !header_seen || data_end_seen {
                    return Err(NativeReplayError::InvalidSource(
                        "MCAP chunk record is outside the data section".to_owned(),
                    ));
                }
                if chunks.len() >= MAX_REPLAY_CHUNKS {
                    return Err(NativeReplayError::LimitExceeded(format!(
                        "replay chunk count exceeds {MAX_REPLAY_CHUNKS}"
                    )));
                }
                chunks.push(RawChunk {
                    offset: offset as u64,
                    length: (record_end - offset) as u64,
                });
            }
            op::DATA_END => {
                if data_end_seen {
                    return Err(NativeReplayError::InvalidSource(
                        "MCAP has more than one DataEnd record".to_owned(),
                    ));
                }
                if length != DATA_END_RECORD_BYTES - RECORD_HEADER_BYTES {
                    return Err(NativeReplayError::InvalidSource(
                        "MCAP DataEnd record has an invalid length".to_owned(),
                    ));
                }
                data_end_seen = true;
                if record_end != data_end {
                    return Err(NativeReplayError::InvalidSource(
                        "MCAP records follow the DataEnd record".to_owned(),
                    ));
                }
            }
            _ => {}
        }
        offset = record_end;
    }
    if offset != data_end || !header_seen || !data_end_seen {
        return Err(NativeReplayError::InvalidSource(
            "MCAP data section is incomplete".to_owned(),
        ));
    }
    Ok(chunks)
}

fn summary_chunk_indexes(
    summary: Option<&mcap::Summary>,
    data_end: usize,
) -> NativeReplayResult<Vec<ChunkIndex>> {
    let Some(summary) = summary else {
        return Ok(Vec::new());
    };
    let mut indexes = summary.chunk_indexes.clone();
    indexes.sort_by_key(|index| index.chunk_start_offset);
    let data_end = data_end as u64;
    let mut previous_end = 8_u64;
    for index in &indexes {
        if index.chunk_start_offset < previous_end || index.chunk_start_offset < 8 {
            return Err(NativeReplayError::InvalidSource(
                "MCAP chunk indexes overlap or regress".to_owned(),
            ));
        }
        let end = index
            .chunk_start_offset
            .checked_add(index.chunk_length)
            .ok_or_else(|| {
                NativeReplayError::InvalidSource("MCAP chunk length overflows".to_owned())
            })?;
        if end > data_end {
            return Err(NativeReplayError::InvalidSource(
                "MCAP chunk index points outside the data section".to_owned(),
            ));
        }
        previous_end = end;
    }
    Ok(indexes)
}

impl Builder<'_> {
    fn seed_summary(&mut self, summary: &mcap::Summary) -> NativeReplayResult<()> {
        for (schema_id, schema) in &summary.schemas {
            self.signatures.insert_schema(
                *schema_id,
                schema_signature(&schema.name, &schema.encoding, schema.data.as_ref()),
            )?;
        }
        for (channel_id, channel) in &summary.channels {
            let schema = channel.schema.as_ref().ok_or_else(|| {
                NativeReplayError::InvalidSource(format!("channel {} has no schema", channel.topic))
            })?;
            self.signatures.insert_channel(
                *channel_id,
                channel_signature(
                    &channel.topic,
                    &channel.message_encoding,
                    schema.id,
                    &channel.metadata,
                ),
            )?;
        }
        if let Some(stats) = &summary.stats {
            if stats.channel_count as usize != self.signatures.channels.len() {
                return Err(NativeReplayError::InvalidSource(
                    "MCAP channel count disagrees with its statistics".to_owned(),
                ));
            }
            if stats.schema_count as usize != self.signatures.schemas.len() {
                return Err(NativeReplayError::InvalidSource(
                    "MCAP schema count disagrees with its statistics".to_owned(),
                ));
            }
        }
        Ok(())
    }

    fn handle_record(
        &mut self,
        record: Record<'_>,
        summary: Option<&mcap::Summary>,
        summary_chunks: &[ChunkIndex],
    ) -> NativeReplayResult<()> {
        match record {
            Record::Header(_) => {
                self.header_seen = true;
            }
            Record::Schema { header, data } => {
                self.signatures.insert_schema(
                    header.id,
                    schema_signature(&header.name, &header.encoding, &data),
                )?;
            }
            Record::Channel(channel) => {
                self.signatures.insert_channel(
                    channel.id,
                    channel_signature(
                        &channel.topic,
                        &channel.message_encoding,
                        channel.schema_id,
                        &channel.metadata,
                    ),
                )?;
            }
            Record::Chunk { header, data } => {
                let ordinal = self.chunks.len();
                let summary_chunk = summary_chunks.get(ordinal);
                self.handle_chunk(header, &data, ordinal, summary, summary_chunk)?;
            }
            Record::Message { .. } => {
                return Err(NativeReplayError::UnsupportedLayout(
                    "messages outside MCAP chunks are not supported".to_owned(),
                ));
            }
            Record::Attachment { header, data, .. } => {
                if header.name == "device.pcapmsg" {
                    if data.len() > MAX_DEVICE_ATTACHMENT_BYTES {
                        return Err(NativeReplayError::LimitExceeded(format!(
                            "device attachment exceeds {MAX_DEVICE_ATTACHMENT_BYTES} bytes"
                        )));
                    }
                    if self.device_attachment.replace(data.into_owned()).is_some() {
                        return Err(NativeReplayError::InvalidSource(
                            "MCAP contains more than one device attachment".to_owned(),
                        ));
                    }
                }
            }
            Record::DataEnd(_) => {
                self.data_end_seen = true;
            }
            Record::Statistics(stats) => {
                let _ = stats;
            }
            Record::Footer(_) => {}
            _ => {}
        }
        Ok(())
    }

    fn insert_schema(&mut self, id: u16, signature: SchemaSignature) -> NativeReplayResult<()> {
        self.signatures.insert_schema(id, signature)
    }

    fn insert_channel(
        &mut self,
        id: u16,
        signature: ChannelSignature,
        schema: &SchemaSignature,
    ) -> NativeReplayResult<()> {
        crate::source::validate_channel(&signature, schema, self.geometry)?;
        self.signatures.insert_channel(id, signature)
    }

    fn handle_chunk(
        &mut self,
        header: ChunkHeader,
        data: &[u8],
        ordinal: usize,
        summary: Option<&mcap::Summary>,
        summary_chunk: Option<&ChunkIndex>,
    ) -> NativeReplayResult<()> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(NativeReplayError::Cancelled);
        }
        let expected = self.expected_chunks.get(ordinal).ok_or_else(|| {
            NativeReplayError::InvalidSource("MCAP chunk order is inconsistent".to_owned())
        })?;
        if header.compressed_size != data.len() as u64 {
            return Err(NativeReplayError::InvalidSource(
                "MCAP chunk compressed size disagrees with its record".to_owned(),
            ));
        }
        if header.uncompressed_size > self.options.max_chunk_bytes as u64 {
            return Err(NativeReplayError::LimitExceeded(format!(
                "chunk {ordinal} is {} bytes; limit is {}",
                header.uncompressed_size, self.options.max_chunk_bytes
            )));
        }
        let header_start_time = header.message_start_time;
        let header_end_time = header.message_end_time;
        let header_uncompressed_size = header.uncompressed_size;
        if header_start_time != expected.message_start_time
            || header_end_time != expected.message_end_time
            || header_uncompressed_size != expected.uncompressed_size
            || expected
                .compressed_size
                .is_some_and(|size| size != header.compressed_size)
            || expected
                .compression
                .as_deref()
                .is_some_and(|compression| compression != header.compression.as_str())
        {
            return Err(NativeReplayError::InvalidSource(format!(
                "chunk {ordinal} changed after open"
            )));
        }
        if let Some(index) = summary_chunk
            && (index.chunk_start_offset != expected.file_offset
                || index.chunk_length != expected.length
                || index.message_start_time != header_start_time
                || index.message_end_time != header_end_time
                || index.compression != header.compression
                || index.compressed_size != header.compressed_size
                || index.uncompressed_size != header_uncompressed_size)
        {
            return Err(NativeReplayError::InvalidSource(format!(
                "chunk {ordinal} disagrees with its summary index"
            )));
        }
        let message_indexes = self.read_message_indexes(ordinal, summary, summary_chunk)?;
        self.ensure_index_capacity(1, 1)?;
        let mut chunk = ReplayChunk {
            file_offset: expected.file_offset,
            length: expected.length,
            compressed_size: expected.compressed_size,
            compression: expected.compression.clone(),
            uncompressed_size: header_uncompressed_size,
            has_message_indexes: message_indexes.is_some(),
            message_start_time: header_start_time,
            message_end_time: header_end_time,
            counts: Some(ChunkCounts::default()),
        };
        let mut log_start = None;
        let mut log_end = None;
        let mut positions = BTreeMap::<u16, usize>::new();
        let mut reader = ChunkReader::new(header, data)?;
        for record in &mut reader {
            match record? {
                Record::Schema { header, data } => {
                    self.insert_schema(
                        header.id,
                        schema_signature(&header.name, &header.encoding, &data),
                    )?;
                }
                Record::Channel(channel) => {
                    let schema_signature = self
                        .signatures
                        .schemas
                        .get(&channel.schema_id)
                        .cloned()
                        .ok_or_else(|| {
                            NativeReplayError::InvalidSource(format!(
                                "channel {} references unknown schema {}",
                                channel.topic, channel.schema_id
                            ))
                        })?;
                    self.insert_channel(
                        channel.id,
                        channel_signature(
                            &channel.topic,
                            &channel.message_encoding,
                            channel.schema_id,
                            &channel.metadata,
                        ),
                        &schema_signature,
                    )?;
                }
                Record::Message { header, data } => {
                    log_start = Some(
                        log_start.map_or(header.log_time, |value: u64| value.min(header.log_time)),
                    );
                    log_end = Some(
                        log_end.map_or(header.log_time, |value: u64| value.max(header.log_time)),
                    );
                    self.handle_message(
                        header,
                        &data,
                        ordinal,
                        &mut chunk,
                        message_indexes.as_ref(),
                        &mut positions,
                    )?;
                }
                _ => {
                    return Err(NativeReplayError::UnsupportedLayout(
                        "MCAP chunk contains an unsupported record".to_owned(),
                    ));
                }
            }
        }
        if let Some(indexes) = &message_indexes {
            for (channel_id, entries) in indexes {
                let consumed = positions.get(channel_id).copied().unwrap_or(0);
                if consumed != entries.len() {
                    return Err(NativeReplayError::InvalidSource(format!(
                        "chunk {ordinal} message index for channel {channel_id} has {} entries but {consumed} were consumed",
                        entries.len()
                    )));
                }
            }
        }
        let observed_bounds = if chunk.counts.expect("chunk counts").message_count == 0 {
            (0, 0)
        } else {
            (
                log_start.ok_or_else(|| {
                    NativeReplayError::InvalidSource(format!(
                        "chunk {ordinal} has messages without a log start"
                    ))
                })?,
                log_end.ok_or_else(|| {
                    NativeReplayError::InvalidSource(format!(
                        "chunk {ordinal} has messages without a log end"
                    ))
                })?,
            )
        };
        if observed_bounds != (header_start_time, header_end_time) {
            return Err(NativeReplayError::InvalidSource(format!(
                "chunk {ordinal} log bounds {observed_bounds:?} disagree with its header {:?}",
                (header_start_time, header_end_time)
            )));
        }
        self.chunks.push(chunk);
        Ok(())
    }

    fn read_message_indexes(
        &self,
        ordinal: usize,
        summary: Option<&mcap::Summary>,
        summary_chunk: Option<&ChunkIndex>,
    ) -> NativeReplayResult<Option<BTreeMap<u16, Vec<MessageIndexEntry>>>> {
        let Some(index) = summary_chunk else {
            return Ok(None);
        };
        if index.message_index_offsets.is_empty() {
            if index.message_index_length != 0 {
                return Err(NativeReplayError::InvalidSource(format!(
                    "chunk {ordinal} declares a message index length without offsets"
                )));
            }
            return Ok(None);
        }
        let summary = summary.ok_or_else(|| {
            NativeReplayError::InvalidSource("MCAP chunk indexes require a summary".to_owned())
        })?;
        let indexes = summary.read_message_indexes(self.bytes, index)?;
        let mut result = BTreeMap::new();
        for (channel, mut entries) in indexes {
            entries.sort_by_key(|entry| entry.offset);
            result.insert(channel.id, entries);
        }
        Ok(Some(result))
    }

    fn handle_message(
        &mut self,
        header: MessageHeader,
        data: &[u8],
        ordinal: usize,
        chunk: &mut ReplayChunk,
        message_indexes: Option<&BTreeMap<u16, Vec<MessageIndexEntry>>>,
        positions: &mut BTreeMap<u16, usize>,
    ) -> NativeReplayResult<()> {
        if self.message_count >= MAX_REPLAY_MESSAGES as u64 {
            return Err(NativeReplayError::LimitExceeded(format!(
                "replay message count exceeds {MAX_REPLAY_MESSAGES}"
            )));
        }
        self.message_count += 1;
        let counts = chunk.counts.as_mut().expect("chunk counts");
        counts.message_count += 1;
        *self
            .channel_message_counts
            .entry(header.channel_id)
            .or_insert(0) += 1;
        if counts.message_count > u64::from(u32::MAX) {
            return Err(NativeReplayError::LimitExceeded(
                "chunk message ordinal exceeds uint32".to_owned(),
            ));
        }
        let channel = self
            .signatures
            .channels
            .get(&header.channel_id)
            .ok_or_else(|| {
                NativeReplayError::InvalidSource(format!(
                    "chunk {ordinal} references unknown channel {}",
                    header.channel_id
                ))
            })?;
        let message_offset = message_offset_for(message_indexes, positions, &header)?;
        match channel.topic.as_str() {
            EVENT_TOPIC => {
                let activity = &mut self.activity;
                if let Some(summary) = decode_event_payload(data, self.geometry, |event| {
                    let bucket = event.t_us / ACTIVITY_BUCKET_US;
                    let counts = activity.entry(bucket).or_insert((0, 0));
                    if event.on {
                        counts.0 = counts.0.saturating_add(1);
                    } else {
                        counts.1 = counts.1.saturating_add(1);
                    }
                })? {
                    if self.activity.len() > MAX_ACTIVITY_BUCKETS {
                        return Err(NativeReplayError::LimitExceeded(format!(
                            "event activity exceeds {MAX_ACTIVITY_BUCKETS} buckets"
                        )));
                    }
                    if self
                        .last_event_us
                        .is_some_and(|previous| summary.first_us < previous)
                    {
                        return Err(NativeReplayError::InvalidSource(
                            "event sensor timestamps regress".to_owned(),
                        ));
                    }
                    self.last_event_us = Some(summary.last_us);
                    self.event_count += summary.count;
                    self.ensure_index_capacity(1, 0)?;
                    self.entries.push(ReplayEntry {
                        sensor_start_us: summary.first_us,
                        sensor_end_us: summary.last_us,
                        chunk_ordinal: ordinal,
                        message_offset,
                        event_offset: u32::try_from(counts.event_count).map_err(|_| {
                            NativeReplayError::LimitExceeded(
                                "chunk event offset exceeds uint32".to_owned(),
                            )
                        })?,
                        trigger_offset: u32::try_from(counts.trigger_count).map_err(|_| {
                            NativeReplayError::LimitExceeded(
                                "chunk trigger offset exceeds uint32".to_owned(),
                            )
                        })?,
                        channel_id: header.channel_id,
                    });
                    counts.event_count += summary.count;
                    update_range(
                        &mut self.sensor_start_us,
                        &mut self.sensor_end_us,
                        summary.first_us,
                        summary.last_us,
                    );
                }
            }
            TRIGGER_TOPIC => {
                if let Some(summary) = decode_trigger_payload(data, |_| {})? {
                    if self
                        .last_trigger_us
                        .is_some_and(|previous| summary.first_us < previous)
                    {
                        return Err(NativeReplayError::InvalidSource(
                            "trigger sensor timestamps regress".to_owned(),
                        ));
                    }
                    self.last_trigger_us = Some(summary.last_us);
                    self.trigger_count += summary.count;
                    self.ensure_index_capacity(1, 0)?;
                    self.entries.push(ReplayEntry {
                        sensor_start_us: summary.first_us,
                        sensor_end_us: summary.last_us,
                        chunk_ordinal: ordinal,
                        message_offset,
                        event_offset: u32::try_from(counts.event_count).map_err(|_| {
                            NativeReplayError::LimitExceeded(
                                "chunk event offset exceeds uint32".to_owned(),
                            )
                        })?,
                        trigger_offset: u32::try_from(counts.trigger_count).map_err(|_| {
                            NativeReplayError::LimitExceeded(
                                "chunk trigger offset exceeds uint32".to_owned(),
                            )
                        })?,
                        channel_id: header.channel_id,
                    });
                    counts.trigger_count += summary.count;
                    update_range(
                        &mut self.sensor_start_us,
                        &mut self.sensor_end_us,
                        summary.first_us,
                        summary.last_us,
                    );
                }
            }
            RATE_TOPIC => validate_rate_payload(data)?,
            FRAME_TOPIC => validate_frame_payload(data, self.geometry)?,
            PIEZO_TOPIC => {
                native_stream_types::decode_piezo_batch(data).map_err(|error| {
                    NativeReplayError::InvalidSource(format!(
                        "chunk {ordinal} piezo payload is invalid: {error}"
                    ))
                })?;
            }
            _ => {
                return Err(NativeReplayError::InvalidSource(format!(
                    "chunk {ordinal} has unsupported channel {}",
                    channel.topic
                )));
            }
        }
        Ok(())
    }

    fn ensure_index_capacity(
        &self,
        extra_entries: usize,
        extra_chunks: usize,
    ) -> NativeReplayResult<()> {
        let bytes = (self.entries.len() + extra_entries)
            .saturating_mul(size_of::<ReplayEntry>() + 2 * size_of::<u32>() + size_of::<u64>())
            .saturating_add(
                (self.chunks.len() + extra_chunks).saturating_mul(size_of::<ReplayChunk>()),
            );
        if bytes > self.options.max_index_bytes {
            return Err(NativeReplayError::LimitExceeded(format!(
                "replay index exceeds {} bytes",
                self.options.max_index_bytes
            )));
        }
        Ok(())
    }

    fn finish(
        self,
        summary: Option<&mcap::Summary>,
        expected_events: Option<u64>,
        expected_triggers: Option<u64>,
    ) -> NativeReplayResult<Catalog> {
        if !self.header_seen || !self.data_end_seen {
            return Err(NativeReplayError::InvalidSource(
                "MCAP data section is incomplete".to_owned(),
            ));
        }
        let (event_channel_id, trigger_channel_id) = self.signatures.require_sensor_channels()?;
        if let Some(expected) = expected_events
            && expected != self.event_count
        {
            return Err(NativeReplayError::InvalidSource(format!(
                "decoded event count {} disagrees with run_stats {expected}",
                self.event_count
            )));
        }
        if let Some(expected) = expected_triggers
            && expected != self.trigger_count
        {
            return Err(NativeReplayError::InvalidSource(format!(
                "decoded trigger count {} disagrees with run_stats {expected}",
                self.trigger_count
            )));
        }
        if let Some(stats) = summary.and_then(|summary| summary.stats.as_ref()) {
            if stats.message_count != self.message_count {
                return Err(NativeReplayError::InvalidSource(format!(
                    "decoded message count {} disagrees with summary {}",
                    self.message_count, stats.message_count
                )));
            }
            if stats.chunk_count as usize != self.chunks.len() {
                return Err(NativeReplayError::InvalidSource(
                    "decoded chunk count disagrees with summary statistics".to_owned(),
                ));
            }
            if stats.channel_count as usize != self.signatures.channels.len()
                || stats.schema_count as usize != self.signatures.schemas.len()
            {
                return Err(NativeReplayError::InvalidSource(
                    "decoded channel or schema count disagrees with summary statistics".to_owned(),
                ));
            }
            for (channel_id, expected) in &stats.channel_message_counts {
                let decoded = self
                    .channel_message_counts
                    .get(channel_id)
                    .copied()
                    .unwrap_or(0);
                if decoded != *expected {
                    return Err(NativeReplayError::InvalidSource(format!(
                        "channel {channel_id} decoded {decoded} messages but summary declares {expected}"
                    )));
                }
            }
        }
        let sensor_start_us = self.sensor_start_us.ok_or_else(|| {
            NativeReplayError::InvalidSource(
                "MCAP contains no event or trigger sensor messages".to_owned(),
            )
        })?;
        let sensor_end_us = self.sensor_end_us.ok_or_else(|| {
            NativeReplayError::InvalidSource(
                "MCAP contains no event or trigger sensor messages".to_owned(),
            )
        })?;
        let projected_index_bytes = self
            .entries
            .len()
            .saturating_mul(size_of::<ReplayEntry>() + 2 * size_of::<u32>() + size_of::<u64>())
            + self.chunks.len().saturating_mul(size_of::<ReplayChunk>());
        if projected_index_bytes > self.options.max_index_bytes {
            return Err(NativeReplayError::LimitExceeded(format!(
                "replay index exceeds {} bytes",
                self.options.max_index_bytes
            )));
        }
        let mut end_order = (0..self.entries.len() as u32).collect::<Vec<_>>();
        end_order.sort_by_key(|&index| {
            let entry = &self.entries[index as usize];
            (entry.sensor_end_us, entry.sensor_start_us, index)
        });
        let sensor_end_by_order = end_order
            .iter()
            .map(|&index| self.entries[index as usize].sensor_end_us)
            .collect::<Vec<_>>();
        let mut event_start_order = (0..self.entries.len() as u32)
            .filter(|&index| self.entries[index as usize].channel_id == event_channel_id)
            .collect::<Vec<_>>();
        event_start_order.sort_by_key(|&index| {
            let entry = &self.entries[index as usize];
            (entry.sensor_start_us, entry.sensor_end_us, index)
        });
        let mut trigger_start_order = (0..self.entries.len() as u32)
            .filter(|&index| self.entries[index as usize].channel_id == trigger_channel_id)
            .collect::<Vec<_>>();
        trigger_start_order.sort_by_key(|&index| {
            let entry = &self.entries[index as usize];
            (entry.sensor_start_us, entry.sensor_end_us, index)
        });
        let message_chunks = self
            .chunks
            .iter()
            .filter(|chunk| chunk.counts.is_some_and(|counts| counts.message_count > 0))
            .count();
        let indexed_message_chunks = self
            .chunks
            .iter()
            .filter(|chunk| {
                chunk.counts.is_some_and(|counts| counts.message_count > 0)
                    && chunk.has_message_indexes
            })
            .count();
        let seek_strategy = if self.chunk_indexes_available && message_chunks > 0 {
            if message_chunks == indexed_message_chunks {
                SeekStrategy::ChunkMessageIndex
            } else {
                SeekStrategy::ChunkIndex
            }
        } else {
            SeekStrategy::SequentialScan
        };
        let index_bytes = self.entries.capacity() * size_of::<ReplayEntry>()
            + self.chunks.capacity() * size_of::<ReplayChunk>()
            + self.chunks.len() * 2 * size_of::<(u32, u64)>()
            + sensor_end_by_order.capacity() * size_of::<u64>()
            + event_start_order.capacity() * size_of::<u32>()
            + trigger_start_order.capacity() * size_of::<u32>();
        if index_bytes > self.options.max_index_bytes {
            return Err(NativeReplayError::LimitExceeded(format!(
                "replay index uses {index_bytes} bytes; limit is {}",
                self.options.max_index_bytes
            )));
        }
        let (activity_on, activity_off) =
            activity_bins(&self.activity, sensor_start_us, sensor_end_us)?;
        Ok(Catalog {
            geometry: self.geometry,
            entries: self.entries,
            chunks: self.chunks,
            sensor_end_by_order,
            event_start_order,
            trigger_start_order,
            event_channel_id,
            trigger_channel_id,
            rate_channel_id: self.signatures.rate_channel_id,
            frame_channel_id: self.signatures.frame_channel_id,
            piezo_channel_id: self.signatures.piezo_channel_id,
            event_count: Some(self.event_count),
            trigger_count: Some(self.trigger_count),
            message_count: Some(self.message_count),
            sensor_start_us,
            sensor_end_us,
            sensor_bounds_complete: true,
            first_sensor_log_time: 0,
            last_sensor_log_time: 0,
            seek_strategy,
            index_bytes,
            device_attachment: self.device_attachment,
            activity_on,
            activity_off,
            complete: true,
        })
    }
}

fn activity_bins(
    activity: &BTreeMap<u64, (u64, u64)>,
    sensor_start_us: u64,
    sensor_end_us: u64,
) -> NativeReplayResult<(Vec<u32>, Vec<u32>)> {
    let mut on = vec![0_u64; ACTIVITY_BIN_COUNT];
    let mut off = vec![0_u64; ACTIVITY_BIN_COUNT];
    let span = u128::from(sensor_end_us)
        .saturating_sub(u128::from(sensor_start_us))
        .saturating_add(1)
        .max(1);
    for (&bucket, &(bucket_on, bucket_off)) in activity {
        let timestamp = u128::from(bucket).saturating_mul(u128::from(ACTIVITY_BUCKET_US));
        let offset = timestamp.saturating_sub(u128::from(sensor_start_us));
        let index = ((offset * ACTIVITY_BIN_COUNT as u128) / span) as usize;
        let index = index.min(ACTIVITY_BIN_COUNT - 1);
        on[index] = on[index].saturating_add(bucket_on);
        off[index] = off[index].saturating_add(bucket_off);
    }
    let on = on
        .into_iter()
        .map(|value| {
            u32::try_from(value).map_err(|_| {
                NativeReplayError::LimitExceeded(
                    "ON activity exceeds the uint32 timeline range".to_owned(),
                )
            })
        })
        .collect::<NativeReplayResult<Vec<_>>>()?;
    let off = off
        .into_iter()
        .map(|value| {
            u32::try_from(value).map_err(|_| {
                NativeReplayError::LimitExceeded(
                    "OFF activity exceeds the uint32 timeline range".to_owned(),
                )
            })
        })
        .collect::<NativeReplayResult<Vec<_>>>()?;
    Ok((on, off))
}

fn message_offset_for(
    indexes: Option<&BTreeMap<u16, Vec<MessageIndexEntry>>>,
    positions: &mut BTreeMap<u16, usize>,
    header: &MessageHeader,
) -> NativeReplayResult<Option<u32>> {
    let Some(indexes) = indexes else {
        return Ok(None);
    };
    let entries = indexes.get(&header.channel_id).ok_or_else(|| {
        NativeReplayError::InvalidSource(format!(
            "MCAP message index is missing channel {}",
            header.channel_id
        ))
    })?;
    let position = positions.entry(header.channel_id).or_insert(0);
    let entry = entries.get(*position).ok_or_else(|| {
        NativeReplayError::InvalidSource(format!(
            "MCAP message index for channel {} is truncated",
            header.channel_id
        ))
    })?;
    if entry.log_time != header.log_time {
        return Err(NativeReplayError::InvalidSource(format!(
            "MCAP message index log time {} disagrees with message {}",
            entry.log_time, header.log_time
        )));
    }
    *position += 1;
    u32::try_from(entry.offset)
        .map(Some)
        .map_err(|_| NativeReplayError::LimitExceeded("message offset exceeds uint32".to_owned()))
}

fn insert_metadata(
    metadata: &mut BTreeMap<String, BTreeMap<String, String>>,
    record: mcap::records::Metadata,
) -> NativeReplayResult<()> {
    if metadata.len() >= crate::source::MAX_METADATA_RECORDS {
        return Err(NativeReplayError::LimitExceeded(
            "metadata record count".to_owned(),
        ));
    }
    if metadata
        .insert(record.name.clone(), record.metadata)
        .is_some()
    {
        return Err(NativeReplayError::InvalidSource(format!(
            "MCAP contains duplicate {} metadata",
            record.name
        )));
    }
    Ok(())
}

fn update_range(start: &mut Option<u64>, end: &mut Option<u64>, first_us: u64, last_us: u64) {
    *start = Some(start.map_or(first_us, |value| value.min(first_us)));
    *end = Some(end.map_or(last_us, |value| value.max(last_us)));
}

fn set_once(slot: &mut Option<u16>, value: u16, topic: &str) -> NativeReplayResult<()> {
    if slot.replace(value).is_some() {
        return Err(NativeReplayError::InvalidSource(format!(
            "MCAP contains more than one {topic} channel"
        )));
    }
    Ok(())
}
