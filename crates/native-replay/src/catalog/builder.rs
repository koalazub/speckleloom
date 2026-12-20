use std::{collections::BTreeMap, mem::size_of, sync::atomic::Ordering};

use mcap::{
    read::ChunkReader,
    records::{ChunkHeader, ChunkIndex, MessageHeader, MessageIndexEntry, Record},
};

use native_stream_types::clock::{ClockAnchor, ClockAnchorTracker};

use crate::{
    CLOCK_ANCHOR_TOPIC, EVENT_TOPIC, FRAME_TOPIC, LVDT_TOPIC, MAX_DEVICE_ATTACHMENT_BYTES,
    MAX_REPLAY_MESSAGES, NativeReplayError, NativeReplayResult, PIEZO_TOPIC, RATE_TOPIC,
    ReplayOptions, SeekStrategy, SensorGeometry, TRIGGER_TOPIC,
    payload::{
        decode_event_payload, decode_trigger_payload, validate_frame_payload, validate_rate_payload,
    },
    source::{
        ChannelSignature, SchemaSignature, channel_signature, schema_signature, visit_records,
    },
};

use super::{
    ACTIVITY_BIN_COUNT, ACTIVITY_BUCKET_US, Catalog, ChunkCounts, FullBuildInput,
    MAX_ACTIVITY_BUCKETS, ReplayChunk, ReplayEntry, Signatures, summary_chunk_indexes,
    update_range,
};

struct Builder<'a> {
    bytes: &'a [u8],
    geometry: SensorGeometry,
    options: &'a ReplayOptions,
    expected_chunks: &'a [ReplayChunk],
    cancel: &'a std::sync::atomic::AtomicBool,
    activity: BTreeMap<u64, (u64, u64)>,
    entries: Vec<ReplayEntry>,
    chunks: Vec<ReplayChunk>,
    signatures: Signatures,
    channel_message_counts: BTreeMap<u16, u64>,
    last_event_us: Option<u64>,
    last_trigger_us: Option<u64>,
    clock_anchors: ClockAnchorTracker,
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

pub(super) fn build_full(input: FullBuildInput<'_>) -> NativeReplayResult<Catalog> {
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
    crate::source::validate_file_crcs(bytes)?;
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
        clock_anchors: ClockAnchorTracker::default(),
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
    let data = bytes.get(8..data_end).ok_or_else(|| {
        NativeReplayError::InvalidSource("MCAP data section is out of bounds".to_owned())
    })?;
    visit_records(data, |record| {
        builder.handle_record(record, summary, &summary_chunks)
    })?;
    builder.finish(summary, expected_events, expected_triggers)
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
            Record::Statistics(_) => {}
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
                let consumed = positions.get(channel_id).copied().unwrap_or_default();
                if consumed != entries.len() {
                    return Err(NativeReplayError::InvalidSource(format!(
                        "chunk {ordinal} message index for channel {channel_id} has {} entries but {consumed} were consumed",
                        entries.len()
                    )));
                }
            }
        }
        let observed_bounds = if chunk.counts.is_some_and(|counts| counts.message_count == 0) {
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
        let counts = chunk.counts.as_mut().ok_or_else(|| {
            NativeReplayError::InvalidSource("chunk message counts are unavailable".to_owned())
        })?;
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
                let entries_len = self.entries.len();
                let chunks_len = self.chunks.len();
                let max_index_bytes = self.options.max_index_bytes;
                let mut activity_failure: Option<NativeReplayError> = None;
                let activity = &mut self.activity;
                let decoded = decode_event_payload(data, self.geometry, |event| {
                    if activity_failure.is_some() {
                        return;
                    }
                    let bucket = event.t_us / ACTIVITY_BUCKET_US;
                    if !activity.contains_key(&bucket) {
                        if activity.len() >= MAX_ACTIVITY_BUCKETS {
                            activity_failure = Some(NativeReplayError::LimitExceeded(format!(
                                "event activity exceeds {MAX_ACTIVITY_BUCKETS} buckets"
                            )));
                            return;
                        }
                        let projected = projected_index_bytes(
                            entries_len.saturating_add(1),
                            chunks_len.saturating_add(1),
                            activity.len() + 1,
                        );
                        if projected > max_index_bytes {
                            activity_failure = Some(NativeReplayError::LimitExceeded(format!(
                                "replay index exceeds {max_index_bytes} bytes"
                            )));
                            return;
                        }
                    }
                    let counts = activity.entry(bucket).or_insert((0, 0));
                    if event.on {
                        counts.0 = counts.0.saturating_add(1);
                    } else {
                        counts.1 = counts.1.saturating_add(1);
                    }
                });
                if let Some(error) = activity_failure {
                    return Err(error);
                }
                if let Some(summary) = decoded? {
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
                        event_offset: u32::try_from(counts.event_count).map_err(|source| {
                            NativeReplayError::IntegerConversion {
                                context: "chunk event offset",
                                source,
                            }
                        })?,
                        trigger_offset: u32::try_from(counts.trigger_count).map_err(|source| {
                            NativeReplayError::IntegerConversion {
                                context: "chunk trigger offset",
                                source,
                            }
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
                        event_offset: u32::try_from(counts.event_count).map_err(|source| {
                            NativeReplayError::IntegerConversion {
                                context: "chunk event offset",
                                source,
                            }
                        })?,
                        trigger_offset: u32::try_from(counts.trigger_count).map_err(|source| {
                            NativeReplayError::IntegerConversion {
                                context: "chunk trigger offset",
                                source,
                            }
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
                native_stream_types::decode_piezo_batch(data).map_err(|source| {
                    NativeReplayError::PiezoPayload {
                        location: "chunk",
                        chunk_ordinal: Some(ordinal),
                        source,
                    }
                })?;
            }
            LVDT_TOPIC => {
                native_stream_types::decode_lvdt_batch(data).map_err(|source| {
                    NativeReplayError::LvdtPayload {
                        location: "chunk",
                        chunk_ordinal: Some(ordinal),
                        source,
                    }
                })?;
            }
            CLOCK_ANCHOR_TOPIC => {
                let anchor = ClockAnchor::decode(data).map_err(|source| {
                    NativeReplayError::ClockAnchorPayload {
                        location: "chunk",
                        chunk_ordinal: Some(ordinal),
                        source,
                    }
                })?;
                self.clock_anchors.observe(anchor).map_err(|source| {
                    NativeReplayError::ClockAnchorSequence {
                        location: "chunk",
                        chunk_ordinal: Some(ordinal),
                        source,
                    }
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
        let bytes = projected_index_bytes(
            self.entries.len().saturating_add(extra_entries),
            self.chunks.len().saturating_add(extra_chunks),
            self.activity.len(),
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
                    .unwrap_or_default();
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
        let projected_index_bytes =
            projected_index_bytes(self.entries.len(), self.chunks.len(), self.activity.len());
        if projected_index_bytes > self.options.max_index_bytes {
            return Err(NativeReplayError::LimitExceeded(format!(
                "replay index exceeds {} bytes",
                self.options.max_index_bytes
            )));
        }
        let entry_count = u32::try_from(self.entries.len()).map_err(|source| {
            NativeReplayError::IntegerConversion {
                context: "replay entry count",
                source,
            }
        })?;
        let mut end_order = (0..entry_count).collect::<Vec<_>>();
        end_order.sort_by_key(|&index| match self.entries.get(index as usize) {
            Some(entry) => (entry.sensor_end_us, entry.sensor_start_us, index),
            None => (u64::MAX, u64::MAX, index),
        });
        let sensor_end_by_order = end_order
            .iter()
            .filter_map(|&index| {
                self.entries
                    .get(index as usize)
                    .map(|entry| entry.sensor_end_us)
            })
            .collect::<Vec<_>>();
        let mut event_start_order = (0..entry_count)
            .filter(|&index| {
                self.entries
                    .get(index as usize)
                    .is_some_and(|entry| entry.channel_id == event_channel_id)
            })
            .collect::<Vec<_>>();
        event_start_order.sort_by_key(|&index| match self.entries.get(index as usize) {
            Some(entry) => (entry.sensor_start_us, entry.sensor_end_us, index),
            None => (u64::MAX, u64::MAX, index),
        });
        let mut trigger_start_order = (0..entry_count)
            .filter(|&index| {
                self.entries
                    .get(index as usize)
                    .is_some_and(|entry| entry.channel_id == trigger_channel_id)
            })
            .collect::<Vec<_>>();
        trigger_start_order.sort_by_key(|&index| match self.entries.get(index as usize) {
            Some(entry) => (entry.sensor_start_us, entry.sensor_end_us, index),
            None => (u64::MAX, u64::MAX, index),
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
        let (activity_on, activity_off) =
            activity_bins(&self.activity, sensor_start_us, sensor_end_us)?;
        let index_bytes = self.entries.capacity() * size_of::<ReplayEntry>()
            + self.chunks.capacity() * size_of::<ReplayChunk>()
            + self.chunks.len() * 2 * size_of::<(u32, u64)>()
            + sensor_end_by_order.capacity() * size_of::<u64>()
            + event_start_order.capacity() * size_of::<u32>()
            + trigger_start_order.capacity() * size_of::<u32>()
            + activity_index_bytes(self.activity.len())
            + activity_on.capacity() * size_of::<u32>()
            + activity_off.capacity() * size_of::<u32>()
            + size_of::<Catalog>();
        if index_bytes > self.options.max_index_bytes {
            return Err(NativeReplayError::LimitExceeded(format!(
                "replay index uses {index_bytes} bytes; limit is {}",
                self.options.max_index_bytes
            )));
        }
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
            lvdt_channel_id: self.signatures.lvdt_channel_id,
            clock_anchor_channel_id: self.signatures.clock_anchor_channel_id,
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

fn activity_index_bytes(buckets: usize) -> usize {
    buckets.saturating_mul(size_of::<(u64, (u64, u64))>().saturating_add(3 * size_of::<usize>()))
}

fn projected_index_bytes(entries: usize, chunks: usize, activity_buckets: usize) -> usize {
    entries
        .saturating_mul(size_of::<ReplayEntry>() + 2 * size_of::<u32>() + size_of::<u64>())
        .saturating_add(chunks.saturating_mul(size_of::<ReplayChunk>()))
        .saturating_add(chunks.saturating_mul(2 * size_of::<(u32, u64)>()))
        .saturating_add(activity_index_bytes(activity_buckets))
        .saturating_add(
            ACTIVITY_BIN_COUNT
                .saturating_mul(2)
                .saturating_mul(size_of::<u32>()),
        )
        .saturating_add(size_of::<Catalog>())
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
        if let Some(slot) = on.get_mut(index) {
            *slot = slot.saturating_add(bucket_on);
        }
        if let Some(slot) = off.get_mut(index) {
            *slot = slot.saturating_add(bucket_off);
        }
    }
    let on = on
        .into_iter()
        .map(|value| {
            u32::try_from(value).map_err(|source| NativeReplayError::IntegerConversion {
                context: "ON activity",
                source,
            })
        })
        .collect::<NativeReplayResult<Vec<_>>>()?;
    let off = off
        .into_iter()
        .map(|value| {
            u32::try_from(value).map_err(|source| NativeReplayError::IntegerConversion {
                context: "OFF activity",
                source,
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
        .map_err(|source| NativeReplayError::IntegerConversion {
            context: "message offset",
            source,
        })
}
