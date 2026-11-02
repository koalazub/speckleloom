use std::{
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

use memmap2::Mmap;

use crate::{
    NativeReplayError, NativeReplayResult, ReplayIndexPhase, ReplayIndexState, ReplayOptions,
    SensorGeometry,
    catalog::{Catalog, ReplayChunk, Signatures, build_full, read_chunk_payload},
    source::SourceIdentity,
};

pub(crate) struct IndexJob {
    pub(crate) bytes: Arc<Mmap>,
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

struct IndexProgress {
    phase: ReplayIndexPhase,
    chunks_total: usize,
    chunks_indexed: usize,
    messages_indexed: u64,
    event_count: u64,
    trigger_count: u64,
    failure: Option<String>,
    catalog: Option<Catalog>,
    starts_complete: bool,
    starts_trusted: bool,
    event_starts: Vec<(u32, u64)>,
    trigger_starts: Vec<(u32, u64)>,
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
                phase: ReplayIndexPhase::Pending,
                chunks_total,
                chunks_indexed: 0,
                messages_indexed: 0,
                event_count: 0,
                trigger_count: 0,
                failure: None,
                catalog: None,
                starts_complete: false,
                starts_trusted: true,
                event_starts: Vec::new(),
                trigger_starts: Vec::new(),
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
        if progress.phase == ReplayIndexPhase::Pending {
            progress.phase = ReplayIndexPhase::Indexing;
        }
    }

    pub(crate) fn poll(&self) -> IndexPoll {
        let mut progress = self.lock();
        let catalog = progress.catalog.take();
        IndexPoll {
            state: Self::state_locked(&progress),
            catalog,
        }
    }

    pub(crate) fn state(&self) -> ReplayIndexState {
        Self::state_locked(&self.lock())
    }

    fn state_locked(progress: &IndexProgress) -> ReplayIndexState {
        ReplayIndexState {
            phase: progress.phase,
            chunks_indexed: progress.chunks_indexed,
            chunks_total: progress.chunks_total,
            messages_indexed: progress.messages_indexed,
            events_indexed: progress.event_count,
            triggers_indexed: progress.trigger_count,
            sensor_index_complete: progress.starts_complete,
            activity_complete: progress.phase == ReplayIndexPhase::Complete,
            failure: progress.failure.clone(),
        }
    }

    fn record_starts(
        &self,
        event_starts: Vec<(u32, u64)>,
        trigger_starts: Vec<(u32, u64)>,
        trusted: bool,
    ) {
        let mut progress = self.lock();
        progress.event_starts = event_starts;
        progress.trigger_starts = trigger_starts;
        progress.starts_trusted = trusted;
        progress.starts_complete = true;
        self.ready.notify_all();
    }

    pub(crate) fn seek_chunk_hints(
        &self,
        target_us: u64,
    ) -> Option<(Option<usize>, Option<usize>)> {
        let progress = self.lock();
        if !progress.starts_complete || !progress.starts_trusted {
            return None;
        }
        let event = last_start_at_or_before(&progress.event_starts, target_us);
        let trigger = last_start_at_or_before(&progress.trigger_starts, target_us);
        Some((event, trigger))
    }

    pub(crate) fn wait(&self) {
        let mut progress = self.lock();
        while matches!(
            progress.phase,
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
        progress.chunks_indexed = progress.chunks_total;
        progress.messages_indexed = catalog.message_count.unwrap_or(0);
        progress.event_count = catalog.event_count.unwrap_or(0);
        progress.trigger_count = catalog.trigger_count.unwrap_or(0);
        progress.phase = ReplayIndexPhase::Complete;
        progress.catalog = Some(catalog);
        self.ready.notify_all();
    }

    pub(crate) fn fail(&self, message: String) {
        let mut progress = self.lock();
        if progress.phase == ReplayIndexPhase::Cancelled {
            return;
        }
        progress.phase = ReplayIndexPhase::Failed;
        progress.failure = Some(message);
        self.ready.notify_all();
    }

    fn cancelled(&self) {
        let mut progress = self.lock();
        progress.phase = ReplayIndexPhase::Cancelled;
        progress.failure = Some("replay index construction was cancelled".to_owned());
        self.ready.notify_all();
    }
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
        .spawn(move || run(&shared, job))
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
    scan_chunk_starts_safely(shared, &job);
    if shared.is_cancelled() {
        shared.cancelled();
        return;
    }
    let bytes = &job.bytes[..];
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

fn scan_chunk_starts_safely(shared: &Arc<IndexShared>, job: &IndexJob) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        scan_chunk_starts(shared, job);
    }));
}

fn scan_chunk_starts(shared: &Arc<IndexShared>, job: &IndexJob) {
    let mut event_starts = Vec::new();
    let mut trigger_starts = Vec::new();
    let mut last_event = None;
    let mut last_trigger = None;
    let mut trusted = true;
    for (ordinal, chunk) in job.chunks.iter().enumerate() {
        if shared.is_cancelled() {
            return;
        }
        let Ok(ordinal) = u32::try_from(ordinal) else {
            return;
        };
        let Ok((header, data)) = read_chunk_payload(&job.bytes[..], chunk, ordinal as usize) else {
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
                    match first_event_us(&data) {
                        Ok(Some(value)) => event = Some(value),
                        Ok(None) => {}
                        Err(_) => return,
                    }
                } else if header.channel_id == job.trigger_channel_id && trigger.is_none() {
                    match first_trigger_us(&data) {
                        Ok(Some(value)) => trigger = Some(value),
                        Ok(None) => {}
                        Err(_) => return,
                    }
                }
                if event.is_some() {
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

fn first_event_us(data: &[u8]) -> NativeReplayResult<Option<u64>> {
    if data.len() < 16 || &data[..4] != b"EVB1" {
        return Err(NativeReplayError::InvalidSource(
            "invalid EVB1 event payload header".to_owned(),
        ));
    }
    let count = u32::from_le_bytes(data[4..8].try_into().expect("event count"));
    if count == 0 {
        return Ok(None);
    }
    let expected = 16_usize.saturating_add(count as usize * 10);
    if data.len() != expected || data.len() < 26 {
        return Err(NativeReplayError::InvalidSource(
            "EVB1 payload length is invalid".to_owned(),
        ));
    }
    let base = u64::from_le_bytes(data[8..16].try_into().expect("event base"));
    let delta = u32::from_le_bytes(data[16..20].try_into().expect("event delta"));
    base.checked_add(u64::from(delta)).map(Some).ok_or_else(|| {
        NativeReplayError::InvalidSource("EVB1 absolute sensor timestamp exceeds uint64".to_owned())
    })
}

fn first_trigger_us(data: &[u8]) -> NativeReplayResult<Option<u64>> {
    if data.len() < 8 || &data[..4] != b"TRG1" {
        return Err(NativeReplayError::InvalidSource(
            "invalid TRG1 trigger payload header".to_owned(),
        ));
    }
    let count = u32::from_le_bytes(data[4..8].try_into().expect("trigger count"));
    if count == 0 {
        return Ok(None);
    }
    let expected = 8_usize.saturating_add(count as usize * 10);
    if data.len() != expected {
        return Err(NativeReplayError::InvalidSource(
            "TRG1 payload length is invalid".to_owned(),
        ));
    }
    Ok(Some(u64::from_le_bytes(
        data[8..16].try_into().expect("trigger timestamp"),
    )))
}

fn last_start_at_or_before(starts: &[(u32, u64)], target_us: u64) -> Option<usize> {
    let position = starts.partition_point(|(_, start_us)| *start_us <= target_us);
    position
        .checked_sub(1)
        .map(|index| starts[index].0 as usize)
}
