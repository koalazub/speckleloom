use std::{
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

use crate::{
    NativeReplayError, NativeReplayResult, ReplayIndexMetrics, ReplayIndexPhase, ReplayIndexState,
    ReplayOptions, ReplaySensorIndexState, SensorGeometry,
    catalog::{Catalog, ReplayChunk, Signatures, build_full, read_chunk_payload},
    mapped::SharedMapping,
    payload::{decode_event_payload, decode_trigger_payload},
    source::SourceIdentity,
};

pub(crate) struct IndexJob {
    pub(crate) bytes: SharedMapping,
    pub(crate) path: PathBuf,
    pub(crate) identity: SourceIdentity,
    pub(crate) data_end: usize,
    pub(crate) summary: Option<Arc<mcap::Summary>>,
    pub(crate) signatures: Signatures,
    pub(crate) chunks: Vec<ReplayChunk>,
    pub(crate) geometry: SensorGeometry,
    pub(crate) event_channel_id: u16,
    pub(crate) trigger_channel_id: u16,
    pub(crate) options: ReplayOptions,
    pub(crate) expected_events: Option<u64>,
    pub(crate) expected_triggers: Option<u64>,
}

struct SensorIndexHints {
    event_starts: Vec<(u32, u64)>,
    trigger_starts: Vec<(u32, u64)>,
    trusted: bool,
}

struct IndexProgress {
    state: ReplayIndexState,
    sensor_hints: Option<SensorIndexHints>,
    catalog: Option<Catalog>,
}

pub(crate) struct IndexShared {
    progress: Mutex<IndexProgress>,
    ready: Condvar,
    cancel: AtomicBool,
}

pub(crate) struct IndexPoll {
    pub(crate) state: ReplayIndexState,
    pub(crate) catalog: Option<Catalog>,
}

impl IndexShared {
    pub(crate) fn new(chunks_total: usize) -> Self {
        Self {
            progress: Mutex::new(IndexProgress {
                state: ReplayIndexState::Pending(ReplayIndexMetrics::pending(chunks_total)),
                sensor_hints: None,
                catalog: None,
            }),
            ready: Condvar::new(),
            cancel: AtomicBool::new(false),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, IndexProgress> {
        self.progress
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    pub(crate) fn mark_indexing(&self) {
        let mut progress = self.lock();
        if let ReplayIndexState::Pending(metrics) = &progress.state {
            progress.state = ReplayIndexState::Indexing(metrics.clone());
        }
    }

    pub(crate) fn poll(&self) -> IndexPoll {
        let mut progress = self.lock();
        let catalog = progress.catalog.take();
        IndexPoll {
            state: progress.state.clone(),
            catalog,
        }
    }

    pub(crate) fn state(&self) -> ReplayIndexState {
        self.lock().state.clone()
    }

    fn record_starts(
        &self,
        event_starts: Vec<(u32, u64)>,
        trigger_starts: Vec<(u32, u64)>,
        trusted: bool,
    ) {
        let mut progress = self.lock();
        set_sensor_index_complete(&mut progress.state);
        progress.sensor_hints = Some(SensorIndexHints {
            event_starts,
            trigger_starts,
            trusted,
        });
        self.ready.notify_all();
    }

    pub(crate) fn seek_chunk_hints(
        &self,
        target_us: u64,
    ) -> Option<(Option<usize>, Option<usize>)> {
        let progress = self.lock();
        let hints = progress.sensor_hints.as_ref()?;
        if !hints.trusted {
            return None;
        }
        let event = last_start_at_or_before(&hints.event_starts, target_us);
        let trigger = last_start_at_or_before(&hints.trigger_starts, target_us);
        Some((event, trigger))
    }

    pub(crate) fn wait(&self) {
        let mut progress = self.lock();
        while matches!(
            progress.state.phase(),
            ReplayIndexPhase::Pending | ReplayIndexPhase::Indexing
        ) {
            progress = self
                .ready
                .wait(progress)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    fn complete(&self, catalog: Catalog) {
        let mut progress = self.lock();
        let metrics = progress.state.metrics().clone();
        let completed = ReplayIndexMetrics {
            chunks_total: metrics.chunks_total,
            chunks_indexed: metrics.chunks_total,
            messages_indexed: catalog.message_count.unwrap_or(0),
            events_indexed: catalog.event_count.unwrap_or(0),
            triggers_indexed: catalog.trigger_count.unwrap_or(0),
            sensor_index: metrics.sensor_index,
        };
        progress.state = ReplayIndexState::Complete(completed);
        progress.catalog = Some(catalog);
        self.ready.notify_all();
    }

    pub(crate) fn fail(&self, message: String) {
        let mut progress = self.lock();
        if matches!(progress.state, ReplayIndexState::Cancelled { .. }) {
            return;
        }
        let metrics = progress.state.metrics().clone();
        progress.state = ReplayIndexState::Failed {
            metrics,
            failure: message,
        };
        self.ready.notify_all();
    }

    fn cancelled(&self) {
        let mut progress = self.lock();
        let metrics = progress.state.metrics().clone();
        progress.state = ReplayIndexState::Cancelled {
            metrics,
            failure: "replay index construction was cancelled".to_owned(),
        };
        self.ready.notify_all();
    }
}

fn set_sensor_index_complete(state: &mut ReplayIndexState) {
    let metrics = match state {
        ReplayIndexState::Pending(metrics)
        | ReplayIndexState::Indexing(metrics)
        | ReplayIndexState::Complete(metrics)
        | ReplayIndexState::Failed { metrics, .. }
        | ReplayIndexState::Cancelled { metrics, .. } => metrics,
    };
    metrics.sensor_index = ReplaySensorIndexState::Complete;
}

impl Drop for IndexShared {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

pub(crate) fn spawn(
    shared: Arc<IndexShared>,
    job: IndexJob,
) -> NativeReplayResult<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name("replay-index".to_owned())
        .spawn(move || {
            let panic_shared = Arc::clone(&shared);
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&shared, job))).is_err()
            {
                panic_shared.fail("replay index worker panicked".to_owned());
            }
        })
        .map_err(NativeReplayError::Io)
}

pub(crate) fn run_inline(shared: &Arc<IndexShared>, job: IndexJob) {
    run(shared, job);
}

fn run(shared: &Arc<IndexShared>, job: IndexJob) {
    shared.mark_indexing();
    if shared.is_cancelled() {
        shared.cancelled();
        return;
    }
    if SourceIdentity::from_path(&job.path).ok() != Some(job.identity) {
        shared.fail("replay source changed before indexing started".to_owned());
        return;
    }
    if let Err(error) = scan_chunk_starts_safely(shared, &job) {
        shared.fail(error);
        return;
    }
    if shared.is_cancelled() {
        shared.cancelled();
        return;
    }
    let bytes = job.bytes.bytes();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        build_full(crate::catalog::FullBuildInput {
            bytes,
            data_end: job.data_end,
            summary: job.summary.as_deref(),
            signatures: &job.signatures,
            expected_chunks: &job.chunks,
            geometry: job.geometry,
            options: &job.options,
            expected_events: job.expected_events,
            expected_triggers: job.expected_triggers,
            cancelled: &shared.cancel,
        })
    }));
    if SourceIdentity::from_path(&job.path).ok() != Some(job.identity) {
        shared.fail("replay source changed during indexing".to_owned());
        return;
    }
    match result {
        Ok(Ok(catalog)) => shared.complete(catalog),
        Ok(Err(NativeReplayError::Cancelled)) => shared.cancelled(),
        Ok(Err(error)) => shared.fail(format!("{error}")),
        Err(_) => shared.fail("replay index worker panicked".to_owned()),
    }
}

fn catch_scan(scan: impl FnOnce()) -> Result<(), String> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(scan)) {
        Ok(()) => Ok(()),
        Err(_) => Err("replay chunk-start scan panicked".to_owned()),
    }
}

fn scan_chunk_starts_safely(shared: &Arc<IndexShared>, job: &IndexJob) -> Result<(), String> {
    catch_scan(|| scan_chunk_starts(shared, job))
}

fn scan_chunk_starts(shared: &Arc<IndexShared>, job: &IndexJob) {
    let mut event_starts = Vec::new();
    let mut trigger_starts = Vec::new();
    let mut last_event = None;
    let mut last_trigger = None;
    let mut trusted = true;
    let bytes = job.bytes.bytes();
    for (ordinal, chunk) in job.chunks.iter().enumerate() {
        if shared.is_cancelled() {
            return;
        }
        let Ok(ordinal) = u32::try_from(ordinal) else {
            return;
        };
        let Ok((header, data)) = read_chunk_payload(bytes, chunk, ordinal as usize) else {
            return;
        };
        let Ok(mut reader) = mcap::read::ChunkReader::new(header, data) else {
            return;
        };
        let mut event = None;
        let mut trigger = None;
        for record in &mut reader {
            let Ok(record) = record else {
                return;
            };
            if let mcap::records::Record::Message { header, data } = record {
                if header.channel_id == job.event_channel_id && event.is_none() {
                    match decode_event_payload(&data, job.geometry, |_| {}) {
                        Ok(Some(summary)) => event = Some(summary.first_us),
                        Ok(None) => {}
                        Err(_) => return,
                    }
                } else if header.channel_id == job.trigger_channel_id && trigger.is_none() {
                    match decode_trigger_payload(&data, |_| {}) {
                        Ok(Some(summary)) => trigger = Some(summary.first_us),
                        Ok(None) => {}
                        Err(_) => return,
                    }
                }
                if event.is_some() && trigger.is_some() {
                    break;
                }
            }
        }
        if let Some(value) = event {
            if last_event.is_some_and(|previous| value < previous) {
                trusted = false;
            }
            last_event = Some(value);
            event_starts.push((ordinal, value));
        }
        if let Some(value) = trigger {
            if last_trigger.is_some_and(|previous| value < previous) {
                trusted = false;
            }
            last_trigger = Some(value);
            trigger_starts.push((ordinal, value));
        }
    }
    shared.record_starts(event_starts, trigger_starts, trusted);
}

fn last_start_at_or_before(starts: &[(u32, u64)], target_us: u64) -> Option<usize> {
    let position = starts.partition_point(|(_, start_us)| *start_us <= target_us);
    position
        .checked_sub(1)
        .map(|index| starts[index].0 as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guarded_chunk_scan_reports_panics_and_latches_failed_index_state() {
        let error = catch_scan(|| panic!("synthetic chunk scan panic"))
            .expect_err("panic must become a typed index failure");
        assert_eq!(error, "replay chunk-start scan panicked");
        let shared = Arc::new(IndexShared::new(4));
        shared.fail(error);
        let state = shared.state();
        assert_eq!(state.phase(), ReplayIndexPhase::Failed);
        assert!(
            state
                .failure()
                .is_some_and(|failure| failure.contains("chunk-start scan panicked"))
        );
        shared.wait();
        assert!(shared.is_cancelled() || state.phase() == ReplayIndexPhase::Failed);
    }
}
