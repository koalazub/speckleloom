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

    fn lock(&self) -> NativeReplayResult<std::sync::MutexGuard<'_, IndexProgress>> {
        match self.progress.lock() {
            Ok(progress) => Ok(progress),
            Err(_) => Err(NativeReplayError::StatePoisoned {
                context: "replay index progress",
            }),
        }
    }

    pub(crate) fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    pub(crate) fn mark_indexing(&self) -> NativeReplayResult<()> {
        let mut progress = self.lock()?;
        if let ReplayIndexState::Pending(metrics) = &progress.state {
            progress.state = ReplayIndexState::Indexing(metrics.clone());
        }
        Ok(())
    }

    pub(crate) fn poll(&self) -> NativeReplayResult<IndexPoll> {
        let mut progress = self.lock()?;
        let catalog = progress.catalog.take();
        Ok(IndexPoll {
            state: progress.state.clone(),
            catalog,
        })
    }

    pub(crate) fn state(&self) -> NativeReplayResult<ReplayIndexState> {
        Ok(self.lock()?.state.clone())
    }

    fn record_starts(
        &self,
        event_starts: Vec<(u32, u64)>,
        trigger_starts: Vec<(u32, u64)>,
        trusted: bool,
    ) -> NativeReplayResult<()> {
        let mut progress = self.lock()?;
        set_sensor_index_complete(&mut progress.state);
        progress.sensor_hints = Some(SensorIndexHints {
            event_starts,
            trigger_starts,
            trusted,
        });
        self.ready.notify_all();
        Ok(())
    }

    pub(crate) fn seek_chunk_hints(
        &self,
        target_us: u64,
    ) -> NativeReplayResult<Option<(Option<usize>, Option<usize>)>> {
        let progress = self.lock()?;
        let Some(hints) = progress.sensor_hints.as_ref() else {
            return Ok(None);
        };
        if !hints.trusted {
            return Ok(None);
        }
        let event = last_start_at_or_before(&hints.event_starts, target_us);
        let trigger = last_start_at_or_before(&hints.trigger_starts, target_us);
        Ok(Some((event, trigger)))
    }

    pub(crate) fn wait(&self) -> NativeReplayResult<()> {
        let mut progress = self.lock()?;
        while matches!(
            progress.state.phase(),
            ReplayIndexPhase::Pending | ReplayIndexPhase::Indexing
        ) {
            progress = match self.ready.wait(progress) {
                Ok(progress) => progress,
                Err(_) => {
                    return Err(NativeReplayError::StatePoisoned {
                        context: "replay index wait",
                    });
                }
            };
        }
        Ok(())
    }

    fn complete(&self, catalog: Catalog) -> NativeReplayResult<()> {
        let mut progress = self.lock()?;
        let metrics = progress.state.metrics().clone();
        let completed = ReplayIndexMetrics {
            chunks_total: metrics.chunks_total,
            chunks_indexed: metrics.chunks_total,
            messages_indexed: match catalog.message_count {
                Some(count) => count,
                None => 0,
            },
            events_indexed: match catalog.event_count {
                Some(count) => count,
                None => 0,
            },
            triggers_indexed: match catalog.trigger_count {
                Some(count) => count,
                None => 0,
            },
            sensor_index: metrics.sensor_index,
        };
        progress.state = ReplayIndexState::Complete(completed);
        progress.catalog = Some(catalog);
        self.ready.notify_all();
        Ok(())
    }

    pub(crate) fn fail(&self, message: String) -> NativeReplayResult<()> {
        let mut progress = self.lock()?;
        if matches!(progress.state, ReplayIndexState::Cancelled { .. }) {
            return Ok(());
        }
        let metrics = progress.state.metrics().clone();
        progress.state = ReplayIndexState::Failed {
            metrics,
            failure: message,
        };
        self.ready.notify_all();
        Ok(())
    }

    fn cancelled(&self) -> NativeReplayResult<()> {
        let mut progress = self.lock()?;
        let metrics = progress.state.metrics().clone();
        progress.state = ReplayIndexState::Cancelled {
            metrics,
            failure: "replay index construction was cancelled".to_owned(),
        };
        self.ready.notify_all();
        Ok(())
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
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&shared, job))) {
                Ok(()) => {}
                Err(_) => fail_shared(&panic_shared, "replay index worker panicked".to_owned()),
            }
        })
        .map_err(NativeReplayError::Io)
}

pub(crate) fn run_inline(shared: &Arc<IndexShared>, job: IndexJob) {
    run(shared, job);
}

fn fail_shared(shared: &IndexShared, message: String) {
    if let Err(error) = shared.fail(message) {
        eprintln!("{error}");
    }
}

fn cancel_shared(shared: &IndexShared) {
    if let Err(error) = shared.cancelled() {
        eprintln!("{error}");
    }
}

fn source_matches(job: &IndexJob) -> NativeReplayResult<bool> {
    Ok(SourceIdentity::from_path(&job.path)? == job.identity)
}

fn run(shared: &Arc<IndexShared>, job: IndexJob) {
    if let Err(error) = shared.mark_indexing() {
        eprintln!("{error}");
        return;
    }
    if shared.is_cancelled() {
        cancel_shared(shared);
        return;
    }
    match source_matches(&job) {
        Ok(true) => {}
        Ok(false) => {
            fail_shared(
                shared,
                "replay source changed before indexing started".to_owned(),
            );
            return;
        }
        Err(error) => {
            fail_shared(shared, error.to_string());
            return;
        }
    }
    if let Err(error) = scan_chunk_starts_safely(shared, &job) {
        fail_shared(shared, error.to_string());
        return;
    }
    if shared.is_cancelled() {
        cancel_shared(shared);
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
    match source_matches(&job) {
        Ok(true) => {}
        Ok(false) => {
            fail_shared(shared, "replay source changed during indexing".to_owned());
            return;
        }
        Err(error) => {
            fail_shared(shared, error.to_string());
            return;
        }
    }
    match result {
        Ok(Ok(catalog)) => {
            if let Err(error) = shared.complete(catalog) {
                eprintln!("{error}");
            }
        }
        Ok(Err(NativeReplayError::Cancelled)) => cancel_shared(shared),
        Ok(Err(error)) => fail_shared(shared, error.to_string()),
        Err(_) => fail_shared(shared, "replay index worker panicked".to_owned()),
    }
}

fn catch_scan<T>(scan: impl FnOnce() -> NativeReplayResult<T>) -> NativeReplayResult<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(scan)) {
        Ok(result) => result,
        Err(_) => Err(NativeReplayError::IndexScanPanicked),
    }
}

fn scan_chunk_starts_safely(
    shared: &Arc<IndexShared>,
    job: &IndexJob,
) -> NativeReplayResult<()> {
    catch_scan(|| scan_chunk_starts(shared, job))
}

fn scan_chunk_starts(shared: &Arc<IndexShared>, job: &IndexJob) -> NativeReplayResult<()> {
    let mut event_starts = Vec::new();
    let mut trigger_starts = Vec::new();
    let mut last_event = None;
    let mut last_trigger = None;
    let mut trusted = true;
    let bytes = job.bytes.bytes();
    for (ordinal, chunk) in job.chunks.iter().enumerate() {
        if shared.is_cancelled() {
            return Ok(());
        }
        let Ok(ordinal) = u32::try_from(ordinal) else {
            return Ok(());
        };
        let Ok((header, data)) = read_chunk_payload(bytes, chunk, ordinal as usize) else {
            return Ok(());
        };
        let Ok(mut reader) = mcap::read::ChunkReader::new(header, data) else {
            return Ok(());
        };
        let mut event = None;
        let mut trigger = None;
        for record in &mut reader {
            let Ok(record) = record else {
                return Ok(());
            };
            if let mcap::records::Record::Message { header, data } = record {
                if header.channel_id == job.event_channel_id && event.is_none() {
                    match decode_event_payload(&data, job.geometry, |_| {}) {
                        Ok(Some(summary)) => event = Some(summary.first_us),
                        Ok(None) => {}
                        Err(_) => return Ok(()),
                    }
                } else if header.channel_id == job.trigger_channel_id && trigger.is_none() {
                    match decode_trigger_payload(&data, |_| {}) {
                        Ok(Some(summary)) => trigger = Some(summary.first_us),
                        Ok(None) => {}
                        Err(_) => return Ok(()),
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
    shared.record_starts(event_starts, trigger_starts, trusted)
}

fn last_start_at_or_before(starts: &[(u32, u64)], target_us: u64) -> Option<usize> {
    let position = starts.partition_point(|(_, start_us)| *start_us <= target_us);
    position
        .checked_sub(1)
        .and_then(|index| starts.get(index).map(|(ordinal, _)| *ordinal as usize))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guarded_chunk_scan_reports_panics_and_latches_failed_index_state(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let error = match catch_scan(|| -> NativeReplayResult<()> {
            std::panic::panic_any("synthetic chunk scan panic")
        }) {
            Ok(()) => {
                return Err(
                    std::io::Error::other("panic must become a typed index failure").into(),
                );
            }
            Err(error) => error,
        };
        assert!(matches!(&error, NativeReplayError::IndexScanPanicked));
        assert_eq!(error.to_string(), "replay chunk-start scan panicked");
        let shared = Arc::new(IndexShared::new(4));
        shared.fail(error.to_string())?;
        let state = shared.state()?;
        assert_eq!(state.phase(), ReplayIndexPhase::Failed);
        assert!(
            state
                .failure()
                .is_some_and(|failure| failure.contains("chunk-start scan panicked"))
        );
        shared.wait()?;
        assert!(shared.is_cancelled() || state.phase() == ReplayIndexPhase::Failed);
        Ok(())
    }
}
