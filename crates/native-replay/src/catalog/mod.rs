mod builder;
mod probe;
mod scan;

use std::{
    collections::BTreeMap,
    mem::size_of,
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};

use mcap::read::footer;

use crate::{
    EVENT_TOPIC, FRAME_TOPIC, MAX_REPLAY_CHUNKS, MAX_REPLAY_MESSAGES, NativeReplayError,
    NativeReplayResult, PIEZO_TOPIC, RATE_TOPIC, ReplayOptions, SeekStrategy, SensorGeometry,
    TRIGGER_TOPIC,
    source::{
        ChannelSignature, SchemaSignature, SourceFile, expected_counts, read_device_attachment,
        read_metadata, sensor_geometry,
    },
};

use probe::probe_sensor_bounds;
pub(crate) use scan::read_chunk_payload;
pub(super) use scan::summary_chunk_indexes;
use scan::{
    build_indexed_chunks, chunk_times_monotonic, projected_entry_bytes, scan_data_section,
    signatures_from_summary,
};

const RECORD_HEADER_BYTES: u64 = 9;
const FOOTER_RECORD_BYTES: usize = 29;
pub(super) const DATA_END_RECORD_BYTES: u64 = 13;
pub(super) const ACTIVITY_BIN_COUNT: usize = 256;
pub(super) const ACTIVITY_BUCKET_US: u64 = 10_000;
pub(super) const MAX_ACTIVITY_BUCKETS: usize = 1_000_000;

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
    pub(crate) lvdt_channel_id: Option<u16>,
    pub(crate) clock_anchor_channel_id: Option<u16>,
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
    pub(crate) lvdt_channel_id: Option<u16>,
    pub(crate) clock_anchor_channel_id: Option<u16>,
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
        usize::try_from(footer.summary_start).map_err(|source| {
            NativeReplayError::IntegerConversion {
                context: "MCAP summary offset",
                source,
            }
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
        lvdt_channel_id: signatures.lvdt_channel_id,
        clock_anchor_channel_id: signatures.clock_anchor_channel_id,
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

pub(crate) fn build_full(input: FullBuildInput<'_>) -> NativeReplayResult<Catalog> {
    builder::build_full(input)
}

impl Signatures {
    pub(super) fn insert_schema(
        &mut self,
        id: u16,
        signature: SchemaSignature,
    ) -> NativeReplayResult<()> {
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

    pub(super) fn insert_channel(
        &mut self,
        id: u16,
        signature: ChannelSignature,
    ) -> NativeReplayResult<()> {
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
            crate::LVDT_TOPIC => set_once(&mut self.lvdt_channel_id, id, crate::LVDT_TOPIC)?,
            crate::CLOCK_ANCHOR_TOPIC => set_once(
                &mut self.clock_anchor_channel_id,
                id,
                crate::CLOCK_ANCHOR_TOPIC,
            )?,
            other => {
                return Err(NativeReplayError::InvalidSource(format!(
                    "MCAP channel topic {other} is not supported"
                )));
            }
        }
        Ok(())
    }

    pub(super) fn validate(&self, geometry: SensorGeometry) -> NativeReplayResult<()> {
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

pub(super) fn insert_metadata(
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

pub(super) fn set_once(slot: &mut Option<u16>, value: u16, topic: &str) -> NativeReplayResult<()> {
    if slot.replace(value).is_some() {
        return Err(NativeReplayError::InvalidSource(format!(
            "MCAP contains more than one {topic} channel"
        )));
    }
    Ok(())
}

pub(super) fn update_range(
    start: &mut Option<u64>,
    end: &mut Option<u64>,
    first_us: u64,
    last_us: u64,
) {
    *start = Some(start.map_or(first_us, |value| value.min(first_us)));
    *end = Some(end.map_or(last_us, |value| value.max(last_us)));
}
