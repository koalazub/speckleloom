use std::{mem::size_of, path::Path, sync::Arc, thread::JoinHandle, time::Instant};

use mcap::{
    read::ChunkReader,
    records::{Record, op},
};
use native_stream_types::{NativeBatch, NativeEvent, NativeTrigger, PiezoSample};

use crate::{
    NativeReplayError, NativeReplayInfo, NativeReplayResult, ReplayCounters, ReplayIndexPhase,
    ReplayIndexState, ReplayOptions, ReplaySeek, ReplayStepTargets, SeekStrategy, SensorGeometry,
    SourceIdentity,
    catalog::{Catalog, ReplayChunk, ReplayEntry, open},
    index::{self, IndexJob, IndexShared},
    payload::{
        decode_event_payload, decode_trigger_payload, validate_frame_payload, validate_rate_payload,
    },
    source::SourceFile,
};

struct ActiveChunk {
    events: Vec<NativeEvent>,
    triggers: Vec<NativeTrigger>,
    spans: Vec<ReplayEntry>,
    event_cursor: usize,
    trigger_cursor: usize,
}

struct DecodedChunk {
    events: Vec<NativeEvent>,
    triggers: Vec<NativeTrigger>,
    spans: Vec<ReplayEntry>,
    uncompressed_size: u64,
}

#[derive(Clone, Copy)]
struct SeekSelection {
    start_index: usize,
    start_entry: ReplayEntry,
    report_entry: ReplayEntry,
}

pub fn read_piezo_samples(path: &Path) -> crate::NativeReplayResult<Vec<PiezoSample>> {
    let source = SourceFile::open(path)?;
    let bytes = source.shared_bytes();
    let stream = mcap::MessageStream::new(&bytes[..])
        .map_err(|error| NativeReplayError::Mcap(error.to_string()))?;
    let mut samples = Vec::new();
    for message in stream {
        let message = message.map_err(|error| NativeReplayError::Mcap(error.to_string()))?;
        if message.channel.topic != crate::PIEZO_TOPIC {
            continue;
        }
        let decoded = native_stream_types::decode_piezo_batch(&message.data).map_err(|error| {
            NativeReplayError::InvalidSource(format!("invalid piezo payload: {error}"))
        })?;
        for sample in decoded.samples {
            if samples.len() >= crate::MAX_PIEZO_REPLAY_SAMPLES {
                return Ok(samples);
            }
            samples.push(sample);
        }
    }
    Ok(samples)
}

pub struct NativeReplayReader {
    source: SourceFile,
    options: ReplayOptions,
    catalog: Catalog,
    info: NativeReplayInfo,
    active: Option<ActiveChunk>,
    next_chunk_ordinal: usize,
    finished: bool,
    counters: ReplayCounters,
    peak_retained_bytes: usize,
    index: Arc<IndexShared>,
    index_thread: Option<JoinHandle<()>>,
    pending_job: Option<IndexJob>,
}

impl NativeReplayReader {
    pub fn open(path: impl AsRef<Path>) -> NativeReplayResult<Self> {
        Self::open_with_options(path, ReplayOptions::default())
    }

    pub fn open_with_options(
        path: impl AsRef<Path>,
        options: ReplayOptions,
    ) -> NativeReplayResult<Self> {
        options.validate()?;
        let source = SourceFile::open(path.as_ref())?;
        let opened = open(&source, &options)?;
        let mut catalog = opened.catalog;
        let device_attachment = catalog.device_attachment.take();
        let index = Arc::new(IndexShared::new(catalog.chunks.len()));
        let info = NativeReplayInfo {
            path: source.path().to_path_buf(),
            source_bytes: source.len(),
            source_identity: source.identity(),
            geometry: catalog.geometry,
            sensor_start_us: catalog.sensor_start_us,
            sensor_end_us: catalog.sensor_end_us,
            sensor_bounds_complete: catalog.sensor_bounds_complete,
            first_sensor_log_time: catalog.first_sensor_log_time,
            last_sensor_log_time: catalog.last_sensor_log_time,
            declared_event_count: catalog.event_count,
            declared_trigger_count: catalog.trigger_count,
            declared_message_count: catalog.message_count,
            indexed_event_count: 0,
            indexed_trigger_count: 0,
            indexed_message_count: 0,
            index_state: ReplayIndexState {
                phase: ReplayIndexPhase::Pending,
                chunks_indexed: 0,
                chunks_total: catalog.chunks.len(),
                messages_indexed: 0,
                events_indexed: 0,
                triggers_indexed: 0,
                sensor_index_complete: false,
                activity_complete: false,
                failure: None,
            },
            chunk_count: catalog.chunks.len(),
            seek_strategy: catalog.seek_strategy,
            index_bytes: catalog.index_bytes,
            summary_load: opened.summary_load,
            catalog_build: opened.catalog_build,
            open_chunks_decoded: opened.open_chunks_decoded,
            open_bytes_decompressed: opened.open_bytes_decompressed,
            device_attachment,
            activity_on: Vec::new(),
            activity_off: Vec::new(),
            activity_complete: false,
        };
        let job = IndexJob {
            bytes: source.shared_bytes(),
            path: source.path().to_path_buf(),
            identity: source.identity(),
            data_end: opened.data_end,
            summary: opened.summary,
            signatures: opened.signatures,
            chunks: catalog.chunks.clone(),
            geometry: catalog.geometry,
            event_channel_id: catalog.event_channel_id,
            trigger_channel_id: catalog.trigger_channel_id,
            options,
            expected_events: opened.expected_events,
            expected_triggers: opened.expected_triggers,
        };
        let (index_thread, pending_job) = if options.background_index {
            (Some(index::spawn(Arc::clone(&index), job)?), None)
        } else {
            (None, Some(job))
        };
        let mut reader = Self {
            source,
            options,
            catalog,
            info,
            active: None,
            next_chunk_ordinal: 0,
            finished: false,
            counters: ReplayCounters::default(),
            peak_retained_bytes: 0,
            index,
            index_thread,
            pending_job,
        };
        reader.peak_retained_bytes = reader.retained_bytes();
        Ok(reader)
    }

    pub fn info(&self) -> &NativeReplayInfo {
        &self.info
    }

    pub fn index_state(&self) -> &ReplayIndexState {
        &self.info.index_state
    }

    pub fn poll_index(&mut self) -> bool {
        let poll = self.index.poll();
        let changed = poll.state != self.info.index_state;
        if let Some(mut catalog) = poll.catalog {
            if catalog.sensor_start_us != self.info.sensor_start_us
                || catalog.sensor_end_us != self.info.sensor_end_us
            {
                self.index.fail(format!(
                    "sensor bounds changed during indexing: {}..={} became {}..={}",
                    self.info.sensor_start_us,
                    self.info.sensor_end_us,
                    catalog.sensor_start_us,
                    catalog.sensor_end_us
                ));
            } else if catalog.chunks.len() != self.catalog.chunks.len() {
                self.index
                    .fail("chunk count changed during indexing".to_owned());
            } else {
                self.info.indexed_event_count = catalog.event_count.unwrap_or(0);
                self.info.indexed_trigger_count = catalog.trigger_count.unwrap_or(0);
                self.info.indexed_message_count = catalog.message_count.unwrap_or(0);
                self.info.seek_strategy = catalog.seek_strategy;
                self.info.index_bytes = catalog.index_bytes;
                self.info.sensor_bounds_complete = catalog.sensor_bounds_complete;
                self.info.activity_on = std::mem::take(&mut catalog.activity_on);
                self.info.activity_off = std::mem::take(&mut catalog.activity_off);
                self.info.activity_complete = true;
                self.catalog = catalog;
            }
        }
        self.info.index_state = self.index.state();
        if self.info.index_state.is_complete() && self.info.activity_on.is_empty() {
            self.info.activity_complete = false;
        }
        changed
    }

    pub fn index_now(&mut self) -> NativeReplayResult<()> {
        if let Some(handle) = self.index_thread.take() {
            self.index.wait();
            let _ = handle.join();
        } else if let Some(job) = self.pending_job.take() {
            index::run_inline(&self.index, job);
        }
        self.poll_index();
        if let Some(failure) = self.info.index_state.failure.as_deref() {
            return Err(NativeReplayError::InvalidSource(failure.to_owned()));
        }
        if !self.info.index_state.is_complete() {
            return Err(NativeReplayError::InvalidSource(
                "replay index did not complete".to_owned(),
            ));
        }
        Ok(())
    }

    pub fn geometry(&self) -> SensorGeometry {
        self.catalog.geometry
    }

    pub fn source_identity(&self) -> SourceIdentity {
        self.source.identity()
    }

    pub fn counters(&self) -> ReplayCounters {
        self.counters
    }

    pub fn peak_retained_bytes(&self) -> usize {
        self.peak_retained_bytes
    }

    pub fn retained_bytes(&self) -> usize {
        let active = self.active.as_ref().map_or(0, |chunk| {
            size_of::<ActiveChunk>()
                .saturating_add(
                    chunk
                        .events
                        .capacity()
                        .saturating_mul(size_of::<NativeEvent>()),
                )
                .saturating_add(
                    chunk
                        .triggers
                        .capacity()
                        .saturating_mul(size_of::<NativeTrigger>()),
                )
                .saturating_add(
                    chunk
                        .spans
                        .capacity()
                        .saturating_mul(size_of::<ReplayEntry>()),
                )
        });
        self.catalog
            .index_bytes
            .saturating_add(active)
            .saturating_add(size_of::<Self>())
    }

    pub fn verify_source_unchanged(&self) -> NativeReplayResult<()> {
        self.source.verify_unchanged()
    }

    pub fn step_targets(&self, cursor_us: u64) -> ReplayStepTargets {
        if self.catalog.complete && !self.catalog.sensor_end_by_order.is_empty() {
            let lower = self
                .catalog
                .sensor_end_by_order
                .partition_point(|end_us| *end_us < cursor_us);
            let upper = self
                .catalog
                .sensor_end_by_order
                .partition_point(|end_us| *end_us <= cursor_us);
            return ReplayStepTargets {
                previous_us: lower
                    .checked_sub(1)
                    .map(|index| self.catalog.sensor_end_by_order[index]),
                next_us: self.catalog.sensor_end_by_order.get(upper).copied(),
            };
        }
        if self.catalog.chunks.len() > crate::DEFAULT_MAX_PARTIAL_STEP_CHUNKS {
            return ReplayStepTargets::default();
        }
        let partial_bytes = self.catalog.chunks.iter().fold(0_u64, |total, chunk| {
            total.saturating_add(chunk.uncompressed_size)
        });
        if partial_bytes > crate::DEFAULT_MAX_PARTIAL_STEP_BYTES {
            return ReplayStepTargets::default();
        }
        let mut previous_us = None;
        let mut next_us = None;
        for (ordinal, chunk) in self.catalog.chunks.iter().enumerate() {
            if chunk
                .counts
                .is_some_and(|counts| counts.event_count == 0 && counts.trigger_count == 0)
            {
                continue;
            }
            let Ok(decoded) = self.decode_chunk(ordinal) else {
                return ReplayStepTargets::default();
            };
            for span in &decoded.spans {
                if span.sensor_end_us < cursor_us {
                    previous_us = Some(previous_us.map_or(span.sensor_end_us, |value: u64| {
                        value.max(span.sensor_end_us)
                    }));
                } else if span.sensor_end_us > cursor_us
                    && next_us.is_none_or(|value: u64| span.sensor_end_us < value)
                {
                    next_us = Some(span.sensor_end_us);
                }
            }
        }
        ReplayStepTargets {
            previous_us,
            next_us,
        }
    }

    pub fn read_batch_into(&mut self, batch: &mut NativeBatch) -> NativeReplayResult<bool> {
        batch.events.clear();
        batch.triggers.clear();
        let mut batch_start_us: Option<u64> = None;
        let mut last_sensor_us: Option<u64> = None;
        loop {
            if self.active.is_none() && !self.load_next_chunk()? {
                break;
            }
            let (next_event, next_trigger) = {
                let Some(active) = self.active.as_ref() else {
                    break;
                };
                (
                    active
                        .events
                        .get(active.event_cursor)
                        .map(|event| event.t_us),
                    active
                        .triggers
                        .get(active.trigger_cursor)
                        .map(|trigger| trigger.t_us),
                )
            };
            let next_us = match (next_event, next_trigger) {
                (Some(event), Some(trigger)) => event.min(trigger),
                (Some(event), None) => event,
                (None, Some(trigger)) => trigger,
                (None, None) => {
                    self.active = None;
                    continue;
                }
            };
            if let Some(start_us) = batch_start_us
                && (batch.events.len() >= self.options.max_events_per_batch
                    || batch.triggers.len() >= self.options.max_triggers_per_batch
                    || next_us > start_us.saturating_add(self.options.max_batch_span_us))
            {
                break;
            }
            let take_event =
                next_event.is_some_and(|event| next_trigger.is_none_or(|trigger| event <= trigger));
            let active = self.active.as_mut().ok_or_else(|| {
                NativeReplayError::InvalidSource(
                    "replay chunk state disappeared during batch assembly".to_owned(),
                )
            })?;
            if take_event {
                let event = active.events[active.event_cursor];
                active.event_cursor += 1;
                batch.events.push(event);
            } else {
                let trigger = active.triggers[active.trigger_cursor];
                active.trigger_cursor += 1;
                batch.triggers.push(trigger);
            }
            batch_start_us.get_or_insert(next_us);
            last_sensor_us = Some(next_us);
        }
        if batch.events.is_empty() && batch.triggers.is_empty() {
            if !self.finished {
                self.source.verify_unchanged()?;
                self.finished = true;
            }
            self.observe_retained_bytes();
            return Ok(false);
        }
        batch.sensor_clock_us = last_sensor_us.unwrap_or(0);
        batch.received_at = Instant::now();
        self.counters.batches = self.counters.batches.saturating_add(1);
        self.counters.events = self
            .counters
            .events
            .saturating_add(batch.events.len() as u64);
        self.counters.triggers = self
            .counters
            .triggers
            .saturating_add(batch.triggers.len() as u64);
        self.observe_retained_bytes();
        Ok(true)
    }

    pub fn seek(&mut self, sensor_time_us: u64) -> NativeReplayResult<ReplaySeek> {
        self.source.verify_unchanged()?;
        let requested_us = sensor_time_us;
        let position_us =
            sensor_time_us.clamp(self.catalog.sensor_start_us, self.catalog.sensor_end_us);
        let selection = if self.catalog.complete && !self.catalog.entries.is_empty() {
            self.seek_indexed(position_us)?
        } else {
            self.seek_partial(position_us)?
        };
        let decoded = self.decode_chunk(selection.start_entry.chunk_ordinal)?;
        self.activate(
            decoded,
            selection.start_entry.event_offset as usize,
            selection.start_entry.trigger_offset as usize,
        )?;
        self.next_chunk_ordinal = selection.start_entry.chunk_ordinal + 1;
        self.finished = false;
        self.counters.seeks = self.counters.seeks.saturating_add(1);
        self.observe_retained_bytes();
        Ok(ReplaySeek {
            requested_us,
            position_us,
            message_start_us: selection.report_entry.sensor_start_us,
            message_end_us: selection.report_entry.sensor_end_us,
            file_index: selection.start_index,
            clamped: position_us != requested_us,
        })
    }

    fn seek_indexed(&self, position_us: u64) -> NativeReplayResult<SeekSelection> {
        let event = self.entry_candidate(&self.catalog.event_start_order, position_us);
        let trigger = self.entry_candidate(&self.catalog.trigger_start_order, position_us);
        let selection = choose_selection(event, trigger, position_us).ok_or_else(|| {
            NativeReplayError::InvalidSource(
                "replay index contains no seekable sensor messages".to_owned(),
            )
        })?;
        if self.catalog.seek_strategy == SeekStrategy::ChunkMessageIndex
            && selection.start_entry.message_offset.is_none()
        {
            return Err(NativeReplayError::InvalidSource(
                "message index is missing for a seek target".to_owned(),
            ));
        }
        Ok(selection)
    }

    fn entry_candidate(&self, order: &[u32], position_us: u64) -> Option<(usize, ReplayEntry)> {
        let position = order.partition_point(|&index| {
            self.catalog.entries[index as usize].sensor_start_us <= position_us
        });
        let index = *order.get(position.checked_sub(1)?)? as usize;
        Some((index, self.catalog.entries[index]))
    }

    fn seek_partial(&self, position_us: u64) -> NativeReplayResult<SeekSelection> {
        let mut event_candidate: Option<(usize, ReplayEntry)> = None;
        let mut trigger_candidate: Option<(usize, ReplayEntry)> = None;
        if let Some((event_chunk, trigger_chunk)) = self.index.seek_chunk_hints(position_us) {
            for ordinal in [event_chunk, trigger_chunk].into_iter().flatten() {
                let decoded = self.decode_chunk(ordinal)?;
                for (span_ordinal, span) in decoded.spans.iter().enumerate() {
                    if span.sensor_start_us > position_us {
                        continue;
                    }
                    let index = ordinal
                        .saturating_mul(1_usize << 32)
                        .saturating_add(span_ordinal);
                    if span.channel_id == self.catalog.event_channel_id {
                        event_candidate = Some((index, *span));
                    } else if span.channel_id == self.catalog.trigger_channel_id {
                        trigger_candidate = Some((index, *span));
                    }
                }
            }
            if let Some(selection) =
                choose_selection(event_candidate, trigger_candidate, position_us)
            {
                return Ok(selection);
            }
        }
        let mut event_passed = self.info.declared_event_count == Some(0);
        let mut trigger_passed = self.info.declared_trigger_count == Some(0);
        let mut span_ordinal = 0_usize;
        for (ordinal, chunk) in self.catalog.chunks.iter().enumerate() {
            if chunk
                .counts
                .is_some_and(|counts| counts.event_count == 0 && counts.trigger_count == 0)
            {
                continue;
            }
            let decoded = self.decode_chunk(ordinal)?;
            for span in &decoded.spans {
                let is_event = span.channel_id == self.catalog.event_channel_id;
                let is_trigger = span.channel_id == self.catalog.trigger_channel_id;
                if is_event && span.sensor_start_us > position_us {
                    event_passed = true;
                }
                if is_trigger && span.sensor_start_us > position_us {
                    trigger_passed = true;
                }
                if span.sensor_start_us <= position_us {
                    let index = file_index_for(span_ordinal);
                    if is_event {
                        event_candidate = Some((index, *span));
                    } else if is_trigger {
                        trigger_candidate = Some((index, *span));
                    }
                }
                span_ordinal += 1;
            }
            if event_passed && trigger_passed {
                break;
            }
        }
        choose_selection(event_candidate, trigger_candidate, position_us).ok_or_else(|| {
            NativeReplayError::InvalidSource(
                "replay contains no seekable sensor messages".to_owned(),
            )
        })
    }

    fn load_next_chunk(&mut self) -> NativeReplayResult<bool> {
        loop {
            let ordinal = self.next_chunk_ordinal;
            let Some(chunk) = self.catalog.chunks.get(ordinal) else {
                return Ok(false);
            };
            self.next_chunk_ordinal += 1;
            if chunk
                .counts
                .is_some_and(|counts| counts.event_count == 0 && counts.trigger_count == 0)
            {
                continue;
            }
            let decoded = self.decode_chunk(ordinal)?;
            if decoded.spans.is_empty() {
                continue;
            }
            self.activate(decoded, 0, 0)?;
            return Ok(true);
        }
    }

    fn activate(
        &mut self,
        decoded: DecodedChunk,
        event_offset: usize,
        trigger_offset: usize,
    ) -> NativeReplayResult<()> {
        if event_offset > decoded.events.len() || trigger_offset > decoded.triggers.len() {
            return Err(NativeReplayError::InvalidSource(
                "replay seek offsets are out of range".to_owned(),
            ));
        }
        self.counters.chunks_loaded = self.counters.chunks_loaded.saturating_add(1);
        self.counters.bytes_decompressed = self
            .counters
            .bytes_decompressed
            .saturating_add(decoded.uncompressed_size);
        self.active = Some(ActiveChunk {
            events: decoded.events,
            triggers: decoded.triggers,
            spans: decoded.spans,
            event_cursor: event_offset,
            trigger_cursor: trigger_offset,
        });
        self.observe_retained_bytes();
        Ok(())
    }

    fn decode_chunk(&self, ordinal: usize) -> NativeReplayResult<DecodedChunk> {
        let chunk = self.catalog.chunks.get(ordinal).ok_or_else(|| {
            NativeReplayError::InvalidSource(format!(
                "replay chunk ordinal {ordinal} is out of range"
            ))
        })?;
        self.source.verify_unchanged()?;
        let (header, data) = read_chunk_payload(self.source.bytes(), chunk, ordinal)?;
        let mut events = Vec::new();
        let mut triggers = Vec::new();
        let mut spans = Vec::new();
        let mut message_count = 0_u64;
        let mut event_count = 0_u64;
        let mut trigger_count = 0_u64;
        let mut log_start = None;
        let mut log_end = None;
        let mut last_event_us = None;
        let mut last_trigger_us = None;
        let mut reader = ChunkReader::new(header, data)?;
        for record in &mut reader {
            match record? {
                Record::Schema { .. } | Record::Channel(_) => {}
                Record::Message { header, data } => {
                    message_count += 1;
                    log_start = Some(
                        log_start.map_or(header.log_time, |value: u64| value.min(header.log_time)),
                    );
                    log_end = Some(
                        log_end.map_or(header.log_time, |value: u64| value.max(header.log_time)),
                    );
                    if header.channel_id == self.catalog.event_channel_id {
                        let event_offset = events.len();
                        let trigger_offset = triggers.len();
                        let previous = last_event_us;
                        if let Some(summary) =
                            decode_event_payload(&data, self.catalog.geometry, |event| {
                                events.push(event);
                            })?
                        {
                            if previous.is_some_and(|value| summary.first_us < value) {
                                return Err(NativeReplayError::InvalidSource(format!(
                                    "replay chunk {ordinal} event sensor timestamps regress"
                                )));
                            }
                            last_event_us = Some(summary.last_us);
                            event_count += summary.count;
                            spans.push(ReplayEntry {
                                sensor_start_us: summary.first_us,
                                sensor_end_us: summary.last_us,
                                chunk_ordinal: ordinal,
                                message_offset: None,
                                event_offset: u32::try_from(event_offset).map_err(|_| {
                                    NativeReplayError::LimitExceeded(
                                        "chunk event offset exceeds uint32".to_owned(),
                                    )
                                })?,
                                trigger_offset: u32::try_from(trigger_offset).map_err(|_| {
                                    NativeReplayError::LimitExceeded(
                                        "chunk trigger offset exceeds uint32".to_owned(),
                                    )
                                })?,
                                channel_id: header.channel_id,
                            });
                        }
                    } else if header.channel_id == self.catalog.trigger_channel_id {
                        let event_offset = events.len();
                        let trigger_offset = triggers.len();
                        let previous = last_trigger_us;
                        if let Some(summary) = decode_trigger_payload(&data, |trigger| {
                            triggers.push(trigger);
                        })? {
                            if previous.is_some_and(|value| summary.first_us < value) {
                                return Err(NativeReplayError::InvalidSource(format!(
                                    "replay chunk {ordinal} trigger sensor timestamps regress"
                                )));
                            }
                            last_trigger_us = Some(summary.last_us);
                            trigger_count += summary.count;
                            spans.push(ReplayEntry {
                                sensor_start_us: summary.first_us,
                                sensor_end_us: summary.last_us,
                                chunk_ordinal: ordinal,
                                message_offset: None,
                                event_offset: u32::try_from(event_offset).map_err(|_| {
                                    NativeReplayError::LimitExceeded(
                                        "chunk event offset exceeds uint32".to_owned(),
                                    )
                                })?,
                                trigger_offset: u32::try_from(trigger_offset).map_err(|_| {
                                    NativeReplayError::LimitExceeded(
                                        "chunk trigger offset exceeds uint32".to_owned(),
                                    )
                                })?,
                                channel_id: header.channel_id,
                            });
                        }
                    } else {
                        let channel = self.catalog_channel(header.channel_id).ok_or_else(|| {
                            NativeReplayError::InvalidSource(format!(
                                "replay chunk {ordinal} references unknown channel {}",
                                header.channel_id
                            ))
                        })?;
                        match channel {
                            crate::RATE_TOPIC => validate_rate_payload(&data)?,
                            crate::FRAME_TOPIC => {
                                validate_frame_payload(&data, self.catalog.geometry)?
                            }
                            crate::PIEZO_TOPIC => {
                                native_stream_types::decode_piezo_batch(&data).map_err(|error| {
                                    NativeReplayError::InvalidSource(format!(
                                        "replay chunk {ordinal} piezo payload is invalid: {error}"
                                    ))
                                })?;
                            }
                            other => {
                                return Err(NativeReplayError::InvalidSource(format!(
                                    "replay chunk {ordinal} has unsupported channel {other}"
                                )));
                            }
                        }
                    }
                }
                _ => {
                    return Err(NativeReplayError::UnsupportedLayout(format!(
                        "replay chunk {ordinal} contains an unsupported record"
                    )));
                }
            }
        }
        let counts = crate::catalog::ChunkCounts {
            message_count,
            event_count,
            trigger_count,
        };
        if let Some(expected) = chunk.counts
            && expected != counts
        {
            return Err(NativeReplayError::InvalidSource(format!(
                "replay chunk {ordinal} decoded {counts:?} but the index declares {expected:?}"
            )));
        }
        let observed_bounds = if message_count == 0 {
            (0, 0)
        } else {
            (
                log_start.ok_or_else(|| {
                    NativeReplayError::InvalidSource(format!(
                        "replay chunk {ordinal} has messages without a log start"
                    ))
                })?,
                log_end.ok_or_else(|| {
                    NativeReplayError::InvalidSource(format!(
                        "replay chunk {ordinal} has messages without a log end"
                    ))
                })?,
            )
        };
        if observed_bounds != (chunk.message_start_time, chunk.message_end_time) {
            return Err(NativeReplayError::InvalidSource(format!(
                "replay chunk {ordinal} log bounds {observed_bounds:?} disagree with its header {:?}",
                (chunk.message_start_time, chunk.message_end_time)
            )));
        }
        Ok(DecodedChunk {
            events,
            triggers,
            spans,
            uncompressed_size: chunk.uncompressed_size,
        })
    }

    fn catalog_channel(&self, channel_id: u16) -> Option<&'static str> {
        if channel_id == self.catalog.event_channel_id {
            Some(crate::EVENT_TOPIC)
        } else if channel_id == self.catalog.trigger_channel_id {
            Some(crate::TRIGGER_TOPIC)
        } else if self.catalog.rate_channel_id == Some(channel_id) {
            Some(crate::RATE_TOPIC)
        } else if self.catalog.frame_channel_id == Some(channel_id) {
            Some(crate::FRAME_TOPIC)
        } else if self.catalog.piezo_channel_id == Some(channel_id) {
            Some(crate::PIEZO_TOPIC)
        } else {
            None
        }
    }

    fn observe_retained_bytes(&mut self) {
        self.peak_retained_bytes = self.peak_retained_bytes.max(self.retained_bytes());
    }
}

impl Drop for NativeReplayReader {
    fn drop(&mut self) {
        self.index.cancel();
        self.pending_job = None;
    }
}

fn read_chunk_payload<'a>(
    bytes: &'a [u8],
    chunk: &ReplayChunk,
    ordinal: usize,
) -> NativeReplayResult<(mcap::records::ChunkHeader, &'a [u8])> {
    let start = usize::try_from(chunk.file_offset)
        .map_err(|_| NativeReplayError::InvalidSource("chunk offset exceeds usize".to_owned()))?;
    let end = usize::try_from(chunk.length)
        .ok()
        .and_then(|length| start.checked_add(length))
        .ok_or_else(|| NativeReplayError::InvalidSource("chunk length overflows".to_owned()))?;
    let bytes_end = end;
    if bytes_end > bytes.len() || bytes_end.saturating_sub(start) < 9 {
        return Err(NativeReplayError::InvalidSource(format!(
            "replay chunk {ordinal} points outside the source"
        )));
    }
    if bytes[start] != op::CHUNK {
        return Err(NativeReplayError::InvalidSource(format!(
            "replay chunk {ordinal} is not an MCAP chunk"
        )));
    }
    let record = mcap::parse_record(op::CHUNK, &bytes[start + 9..bytes_end])?;
    let Record::Chunk { header, data } = record else {
        return Err(NativeReplayError::InvalidSource(format!(
            "replay chunk {ordinal} is not an MCAP chunk"
        )));
    };
    if header.compressed_size != data.len() as u64
        || chunk
            .compressed_size
            .is_some_and(|size| size != header.compressed_size)
    {
        return Err(NativeReplayError::InvalidSource(format!(
            "replay chunk {ordinal} compressed size changed"
        )));
    }
    if chunk
        .compression
        .as_deref()
        .is_some_and(|compression| compression != header.compression.as_str())
    {
        return Err(NativeReplayError::InvalidSource(format!(
            "replay chunk {ordinal} compression changed"
        )));
    }
    if header.uncompressed_size != chunk.uncompressed_size {
        return Err(NativeReplayError::InvalidSource(format!(
            "replay chunk {ordinal} uncompressed size changed"
        )));
    }
    if header.message_start_time != chunk.message_start_time
        || header.message_end_time != chunk.message_end_time
    {
        return Err(NativeReplayError::InvalidSource(format!(
            "replay chunk {ordinal} time bounds changed"
        )));
    }
    let data = match data {
        std::borrow::Cow::Borrowed(data) => data,
        std::borrow::Cow::Owned(_) => {
            return Err(NativeReplayError::InvalidSource(format!(
                "replay chunk {ordinal} payload is not borrowed from the source"
            )));
        }
    };
    Ok((header, data))
}

fn choose_selection(
    event: Option<(usize, ReplayEntry)>,
    trigger: Option<(usize, ReplayEntry)>,
    position_us: u64,
) -> Option<SeekSelection> {
    let first = event.or(trigger)?;
    let mut start = first;
    for candidate in [event, trigger].into_iter().flatten() {
        if candidate.0 < start.0 {
            start = candidate;
        }
    }
    if start.1.sensor_end_us < position_us
        && let Some(candidate) = [event, trigger]
            .into_iter()
            .flatten()
            .find(|candidate| candidate.0 != start.0)
    {
        start = candidate;
    }
    let mut report: Option<(usize, ReplayEntry)> = None;
    for candidate in [event, trigger].into_iter().flatten() {
        if candidate.1.sensor_start_us <= position_us && position_us <= candidate.1.sensor_end_us {
            report = Some(match report {
                None => candidate,
                Some(current) => {
                    if entry_key(candidate) > entry_key(current) {
                        candidate
                    } else {
                        current
                    }
                }
            });
        }
    }
    Some(SeekSelection {
        start_index: start.0,
        start_entry: start.1,
        report_entry: report.map_or(start.1, |candidate| candidate.1),
    })
}

fn entry_key(candidate: (usize, ReplayEntry)) -> (u64, u64, usize) {
    (
        candidate.1.sensor_start_us,
        candidate.1.sensor_end_us,
        candidate.0,
    )
}

fn file_index_for(ordinal: usize) -> usize {
    ordinal
}
