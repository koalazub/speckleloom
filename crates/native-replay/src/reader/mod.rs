mod chunk;
mod piezo;
mod seek;

use std::{mem::size_of, path::Path, sync::Arc, thread::JoinHandle, time::Instant};

use native_stream_types::{NativeBatch, NativeEvent, NativeTrigger};

use crate::{
    NativeReplayError, NativeReplayInfo, NativeReplayResult, ReplayCounters, ReplayIndexMetrics,
    ReplayIndexState, ReplayOptions, ReplaySeek, ReplayStepTargets, SensorGeometry, SourceIdentity,
    catalog::{Catalog, ReplayEntry, open},
    index::{self, IndexJob, IndexShared},
    source::SourceFile,
};

pub use piezo::{read_piezo_samples, read_piezo_samples_with_options};

pub(super) struct ActiveChunk {
    pub(super) events: Vec<NativeEvent>,
    pub(super) triggers: Vec<NativeTrigger>,
    pub(super) spans: Vec<ReplayEntry>,
    pub(super) event_cursor: usize,
    pub(super) trigger_cursor: usize,
    pub(super) chunk_ordinal: usize,
}

enum ReaderCursor {
    Reading { next_chunk_ordinal: usize },
    Active(ActiveChunk),
    Exhausted,
}

enum IndexWorker {
    Background(JoinHandle<()>),
    Inline(Box<IndexJob>),
    Completed,
}

pub struct NativeReplayReader {
    source: SourceFile,
    options: ReplayOptions,
    catalog: Catalog,
    info: NativeReplayInfo,
    cursor: ReaderCursor,
    counters: ReplayCounters,
    peak_retained_bytes: usize,
    last_event_us: Option<u64>,
    last_trigger_us: Option<u64>,
    index: Arc<IndexShared>,
    index_worker: IndexWorker,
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
        let chunks_total = catalog.chunks.len();
        let index = Arc::new(IndexShared::new(chunks_total));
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
            index_state: ReplayIndexState::Pending(ReplayIndexMetrics::pending(chunks_total)),
            chunk_count: chunks_total,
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
        let index_worker = if options.background_index {
            IndexWorker::Background(index::spawn(Arc::clone(&index), job)?)
        } else {
            IndexWorker::Inline(Box::new(job))
        };
        let mut reader = Self {
            source,
            options,
            catalog,
            info,
            cursor: ReaderCursor::Reading {
                next_chunk_ordinal: 0,
            },
            counters: ReplayCounters::default(),
            peak_retained_bytes: 0,
            last_event_us: None,
            last_trigger_us: None,
            index,
            index_worker,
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
        let poll = match self.index.poll() {
            Ok(poll) => poll,
            Err(error) => {
                let metrics = self.info.index_state.metrics().clone();
                self.info.index_state = ReplayIndexState::Failed {
                    metrics,
                    failure: error.to_string(),
                };
                return true;
            }
        };
        let changed = poll.state != self.info.index_state;
        if let Some(mut catalog) = poll.catalog {
            let failure = if catalog.sensor_start_us != self.info.sensor_start_us
                || catalog.sensor_end_us != self.info.sensor_end_us
            {
                Some(format!(
                    "sensor bounds changed during indexing: {}..={} became {}..={}",
                    self.info.sensor_start_us,
                    self.info.sensor_end_us,
                    catalog.sensor_start_us,
                    catalog.sensor_end_us
                ))
            } else if catalog.chunks.len() != self.catalog.chunks.len() {
                Some("chunk count changed during indexing".to_owned())
            } else {
                None
            };
            if let Some(message) = failure {
                if let Err(error) = self.index.fail(message) {
                    let metrics = self.info.index_state.metrics().clone();
                    self.info.index_state = ReplayIndexState::Failed {
                        metrics,
                        failure: error.to_string(),
                    };
                    return true;
                }
            } else {
                self.info.indexed_event_count = match catalog.event_count {
                    Some(count) => count,
                    None => 0,
                };
                self.info.indexed_trigger_count = match catalog.trigger_count {
                    Some(count) => count,
                    None => 0,
                };
                self.info.indexed_message_count = match catalog.message_count {
                    Some(count) => count,
                    None => 0,
                };
                self.info.seek_strategy = catalog.seek_strategy;
                self.info.index_bytes = catalog.index_bytes;
                self.info.sensor_bounds_complete = catalog.sensor_bounds_complete;
                self.info.activity_on = std::mem::take(&mut catalog.activity_on);
                self.info.activity_off = std::mem::take(&mut catalog.activity_off);
                self.info.activity_complete = true;
                self.catalog = catalog;
            }
        }
        self.info.index_state = match self.index.state() {
            Ok(state) => state,
            Err(error) => {
                let metrics = self.info.index_state.metrics().clone();
                ReplayIndexState::Failed {
                    metrics,
                    failure: error.to_string(),
                }
            }
        };
        if self.info.index_state.is_complete() && self.info.activity_on.is_empty() {
            self.info.activity_complete = false;
        }
        changed
    }

    pub fn index_now(&mut self) -> NativeReplayResult<()> {
        match std::mem::replace(&mut self.index_worker, IndexWorker::Completed) {
            IndexWorker::Background(handle) => {
                if handle.join().is_err() {
                    self.index.fail("replay index worker panicked".to_owned())?;
                }
                self.index.wait()?;
            }
            IndexWorker::Inline(job) => {
                index::run_inline(&self.index, *job);
            }
            IndexWorker::Completed => {}
        }
        self.poll_index();
        if let Some(failure) = self.info.index_state.failure().map(str::to_owned) {
            return Err(NativeReplayError::InvalidSource(failure));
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
        let active = match &self.cursor {
            ReaderCursor::Active(chunk) => size_of::<ActiveChunk>()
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
                ),
            ReaderCursor::Reading { .. } | ReaderCursor::Exhausted => 0,
        };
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
                    .and_then(|index| self.catalog.sensor_end_by_order.get(index).copied()),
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
            if matches!(self.cursor, ReaderCursor::Exhausted) {
                break;
            }
            if matches!(self.cursor, ReaderCursor::Active(_)) {
                let (next_event, next_trigger) = match &self.cursor {
                    ReaderCursor::Active(active) => (
                        active
                            .events
                            .get(active.event_cursor)
                            .map(|event| event.t_us),
                        active
                            .triggers
                            .get(active.trigger_cursor)
                            .map(|trigger| trigger.t_us),
                    ),
                    ReaderCursor::Reading { .. } | ReaderCursor::Exhausted => (None, None),
                };
                let next_us = match (next_event, next_trigger) {
                    (Some(event), Some(trigger)) => event.min(trigger),
                    (Some(event), None) => event,
                    (None, Some(trigger)) => trigger,
                    (None, None) => {
                        let next = match &self.cursor {
                            ReaderCursor::Active(active) => active.chunk_ordinal + 1,
                            ReaderCursor::Reading { .. } | ReaderCursor::Exhausted => 0,
                        };
                        self.cursor = ReaderCursor::Reading {
                            next_chunk_ordinal: next,
                        };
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
                let take_event = next_event
                    .is_some_and(|event| next_trigger.is_none_or(|trigger| event <= trigger));
                let active = match &mut self.cursor {
                    ReaderCursor::Active(active) => active,
                    ReaderCursor::Reading { .. } | ReaderCursor::Exhausted => {
                        return Err(NativeReplayError::InvalidSource(
                            "replay chunk state disappeared during batch assembly".to_owned(),
                        ));
                    }
                };
                if take_event {
                    let Some(event) = active.events.get(active.event_cursor).copied() else {
                        return Err(NativeReplayError::InvalidSource(
                            "replay event cursor is out of range".to_owned(),
                        ));
                    };
                    active.event_cursor += 1;
                    batch.events.push(event);
                } else {
                    let Some(trigger) = active.triggers.get(active.trigger_cursor).copied() else {
                        return Err(NativeReplayError::InvalidSource(
                            "replay trigger cursor is out of range".to_owned(),
                        ));
                    };
                    active.trigger_cursor += 1;
                    batch.triggers.push(trigger);
                }
                batch_start_us.get_or_insert(next_us);
                last_sensor_us = Some(next_us);
            } else {
                let ordinal = match self.cursor {
                    ReaderCursor::Reading { next_chunk_ordinal } => next_chunk_ordinal,
                    ReaderCursor::Active(_) | ReaderCursor::Exhausted => {
                        return Err(NativeReplayError::InvalidSource(
                            "replay chunk cursor is inconsistent".to_owned(),
                        ));
                    }
                };
                let Some(chunk) = self.catalog.chunks.get(ordinal) else {
                    break;
                };
                let chunk_is_empty = chunk
                    .counts
                    .is_some_and(|counts| counts.event_count == 0 && counts.trigger_count == 0);
                self.cursor = ReaderCursor::Reading {
                    next_chunk_ordinal: ordinal + 1,
                };
                if chunk_is_empty {
                    continue;
                }
                let decoded = self.decode_chunk(ordinal)?;
                self.validate_chunk_timestamps(&decoded, ordinal)?;
                if decoded.spans.is_empty() {
                    continue;
                }
                self.activate(decoded, 0, 0, ordinal)?;
            }
        }
        if batch.events.is_empty() && batch.triggers.is_empty() {
            if !matches!(self.cursor, ReaderCursor::Exhausted) {
                self.source.verify_unchanged()?;
                if self.counters.seeks == 0 {
                    if let Some(expected) = self.info.declared_event_count
                        && self.counters.events != expected
                    {
                        return Err(NativeReplayError::InvalidSource(format!(
                            "decoded event count {} disagrees with run_stats {expected}",
                            self.counters.events
                        )));
                    }
                    if let Some(expected) = self.info.declared_trigger_count
                        && self.counters.triggers != expected
                    {
                        return Err(NativeReplayError::InvalidSource(format!(
                            "decoded trigger count {} disagrees with run_stats {expected}",
                            self.counters.triggers
                        )));
                    }
                }
                self.cursor = ReaderCursor::Exhausted;
            }
            self.observe_retained_bytes();
            return Ok(false);
        }
        let Some(sensor_clock_us) = last_sensor_us else {
            return Err(NativeReplayError::InvalidSource(
                "replay batch has no sensor timestamp".to_owned(),
            ));
        };
        batch.sensor_clock_us = sensor_clock_us;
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
        self.reset_timestamp_baseline(&decoded);
        let start_entry = selection.start_entry;
        let start_index = selection.start_index;
        let report_entry = selection.report_entry;
        self.activate(
            decoded,
            start_entry.event_offset as usize,
            start_entry.trigger_offset as usize,
            start_entry.chunk_ordinal,
        )?;
        self.counters.seeks = self.counters.seeks.saturating_add(1);
        self.observe_retained_bytes();
        Ok(ReplaySeek {
            requested_us,
            position_us,
            message_start_us: report_entry.sensor_start_us,
            message_end_us: report_entry.sensor_end_us,
            file_index: start_index,
            clamped: position_us != requested_us,
        })
    }

    fn observe_retained_bytes(&mut self) {
        self.peak_retained_bytes = self.peak_retained_bytes.max(self.retained_bytes());
    }

    fn validate_chunk_timestamps(
        &mut self,
        decoded: &chunk::DecodedChunk,
        ordinal: usize,
    ) -> NativeReplayResult<()> {
        if let (Some(previous), Some(first)) = (self.last_event_us, decoded.events.first())
            && first.t_us < previous
        {
            return Err(NativeReplayError::InvalidSource(format!(
                "replay chunk {ordinal} event sensor timestamps regress across chunks"
            )));
        }
        if let (Some(previous), Some(first)) = (self.last_trigger_us, decoded.triggers.first())
            && first.t_us < previous
        {
            return Err(NativeReplayError::InvalidSource(format!(
                "replay chunk {ordinal} trigger sensor timestamps regress across chunks"
            )));
        }
        if let Some(last) = decoded.events.last() {
            self.last_event_us = Some(last.t_us);
        }
        if let Some(last) = decoded.triggers.last() {
            self.last_trigger_us = Some(last.t_us);
        }
        Ok(())
    }

    fn reset_timestamp_baseline(&mut self, decoded: &chunk::DecodedChunk) {
        self.last_event_us = decoded.events.last().map(|event| event.t_us);
        self.last_trigger_us = decoded.triggers.last().map(|trigger| trigger.t_us);
    }
}

impl Drop for NativeReplayReader {
    fn drop(&mut self) {
        self.index.cancel();
        self.index_worker = IndexWorker::Completed;
    }
}
