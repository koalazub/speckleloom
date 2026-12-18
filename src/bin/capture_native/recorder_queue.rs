use std::{
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard},
};

use native_acquisition::{
    QueueError, RecordingQueueCore, RecordingQueueItem, RecordingQueueLimits,
};
use native_camera::NativeRawRecordingEpoch;
use native_stream_types::{
    NativeBatch, NativeDeviceInfo, NativeRecordingConfiguration, PiezoBatch,
};

use super::{
    mutex_poison::{MutexPoison, MutexScope, lock_recovering, wait_recovering},
    output::QueueLifecycle,
};
pub(super) use native_acquisition::RECORDING_BATCH_HANDOFF_OVERHEAD;
#[cfg(test)]
pub(super) use native_acquisition::{
    RAW_PIEZO_PENDING_BYTES_LIMIT, RECORDER_ERROR_BYTES_LIMIT, RECORDER_QUEUE_CONTROL_LIMIT,
    RECORDER_START_CONFIGURATION_BYTES_LIMIT, RECORDING_PENDING_BYTES_LIMIT,
};

pub(super) enum RecorderInput {
    Start(PathBuf, NativeRecordingConfiguration),
    Batch(Arc<NativeBatch>),
    Piezo(Arc<PiezoBatch>),
    RawPiezo {
        epoch: NativeRawRecordingEpoch,
        batch: Arc<PiezoBatch>,
    },
    Stop,
    Abort(String),
    Shutdown,
}

pub(super) enum RecorderItem {
    Input(RecorderInput),
    WriterStatus,
}

impl RecordingQueueItem for RecorderInput {
    fn is_control(&self) -> bool {
        matches!(
            self,
            Self::Start(..) | Self::Stop | Self::Abort(_) | Self::Shutdown
        )
    }

    fn is_start(&self) -> bool {
        matches!(self, Self::Start(..))
    }

    fn is_terminal_control(&self) -> bool {
        matches!(self, Self::Stop | Self::Shutdown)
    }

    fn charges_payload_bytes(&self) -> bool {
        matches!(self, Self::Batch(_) | Self::Piezo(_))
    }

    fn charges_raw_piezo_bytes(&self) -> bool {
        matches!(self, Self::RawPiezo { .. })
    }

    fn configuration_bytes(&self) -> usize {
        match self {
            Self::Start(path, configuration) => recorder_start_retained_bytes(path, configuration),
            Self::Batch(_)
            | Self::Piezo(_)
            | Self::RawPiezo { .. }
            | Self::Stop
            | Self::Abort(_)
            | Self::Shutdown => 0,
        }
    }

    fn payload_bytes(&self) -> usize {
        match self {
            Self::Batch(batch) => batch
                .retained_bytes()
                .saturating_add(RECORDING_BATCH_HANDOFF_OVERHEAD),
            Self::Piezo(batch) | Self::RawPiezo { batch, .. } => batch
                .retained_bytes()
                .saturating_add(RECORDING_BATCH_HANDOFF_OVERHEAD),
            Self::Start(..) | Self::Stop | Self::Abort(_) | Self::Shutdown => 0,
        }
    }

    fn abort(error: String) -> Self {
        Self::Abort(error)
    }

    fn shutdown() -> Self {
        Self::Shutdown
    }

    fn normalize(self) -> Self {
        match self {
            Self::Abort(error) => Self::Abort(bounded_recording_error(error)),
            other => other,
        }
    }
}

pub(super) struct RecorderQueueState {
    pub(super) core: RecordingQueueCore<RecorderInput>,
    writer_status_pending: bool,
    poison: Option<MutexPoison>,
    pub(super) worker_cleanup_failure: Option<super::acquisition::CaptureWorkersError>,
}

pub(super) struct RecorderQueue {
    pub(super) state: Mutex<RecorderQueueState>,
    changed: Condvar,
}

impl RecorderQueue {
    pub(super) fn new() -> Self {
        Self {
            state: Mutex::new(RecorderQueueState {
                core: RecordingQueueCore::<RecorderInput>::with_limits_for_entry(
                    RecordingQueueLimits::default_limits(),
                ),
                writer_status_pending: false,
                poison: None,
                worker_cleanup_failure: None,
            }),
            changed: Condvar::new(),
        }
    }

    pub(super) fn record_worker_cleanup_failure(
        &self,
        error: super::acquisition::CaptureWorkersError,
    ) {
        let mut state = self.lock_state();
        if state.worker_cleanup_failure.is_none() {
            state.worker_cleanup_failure = Some(error.clone());
        }
        let (_, reported) = state.core.latch_failure(error.to_string());
        if reported {
            self.changed.notify_all();
        }
    }

    pub(super) fn worker_cleanup_failure(&self) -> Option<super::acquisition::CaptureWorkersError> {
        self.lock_state().worker_cleanup_failure.clone()
    }

    #[cfg(test)]
    pub(super) fn lock_poison(&self) -> Option<MutexPoison> {
        self.lock_state().poison.clone()
    }

    fn note_poison(&self, state: &mut RecorderQueueState, poison: MutexPoison) {
        if state.poison.is_none() {
            state.poison = Some(poison.clone());
        }
        let (_, reported) = state.core.latch_failure(poison.to_string());
        if reported {
            self.changed.notify_all();
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, RecorderQueueState> {
        let (mut state, poison) = lock_recovering(&self.state, MutexScope::RecorderQueue);
        if let Some(poison) = poison {
            self.note_poison(&mut state, poison);
        }
        state
    }

    fn finish_push(
        &self,
        state: &RecorderQueueState,
        before: usize,
        result: Result<(), QueueError>,
    ) -> Result<(), QueueError> {
        if state.core.len() > before {
            self.changed.notify_one();
        }
        result
    }

    fn poisoned_error(&self, state: &RecorderQueueState) -> Option<QueueError> {
        state
            .poison
            .as_ref()
            .map(|poison| QueueError::ReportedFailure {
                message: poison.to_string(),
            })
    }

    pub(super) fn request_raw_fatal_failure(&self, message: String) {
        let mut state = self.lock_state();
        state.core.request_raw_fatal_failure(message);
    }

    pub(super) fn take_raw_fatal_failure(&self) -> Option<String> {
        let mut state = self.lock_state();
        state.core.take_raw_fatal_failure()
    }

    pub(super) fn push_control(&self, input: RecorderInput) -> Result<(), QueueError> {
        let mut state = self.lock_state();
        if let Some(error) = self.poisoned_error(&state) {
            return Err(error);
        }
        let before = state.core.len();
        let result = state.core.push_control(input);
        self.finish_push(&state, before, result)
    }

    fn push_accounted(&self, input: RecorderInput) -> Result<(), QueueError> {
        let mut state = self.lock_state();
        if let Some(error) = self.poisoned_error(&state) {
            return Err(error);
        }
        let before = state.core.len();
        let result = state.core.push_accounted(input);
        self.finish_push(&state, before, result)
    }

    pub(super) fn push_batch(&self, batch: Arc<NativeBatch>) -> Result<(), QueueError> {
        self.push_accounted(RecorderInput::Batch(batch))
    }

    pub(super) fn push_piezo(&self, batch: Arc<PiezoBatch>) -> Result<(), QueueError> {
        self.push_accounted(RecorderInput::Piezo(batch))
    }

    fn push_raw(&self, input: RecorderInput) -> Result<(), QueueError> {
        let mut state = self.lock_state();
        if let Some(error) = self.poisoned_error(&state) {
            return Err(error);
        }
        let before = state.core.len();
        let result = state.core.push_raw(input);
        self.finish_push(&state, before, result)
    }

    pub(super) fn push_raw_piezo(
        &self,
        epoch: NativeRawRecordingEpoch,
        batch: Arc<PiezoBatch>,
    ) -> Result<(), QueueError> {
        self.push_raw(RecorderInput::RawPiezo { epoch, batch })
    }

    pub(super) fn pending_bytes(&self) -> usize {
        let state = self.lock_state();
        state.core.pending_bytes()
    }

    pub(super) fn external_reserve_bytes(&self, info: &NativeDeviceInfo) -> usize {
        let state = self.lock_state();
        state.core.external_reserve_bytes(info)
    }

    pub(super) fn complete_batch_operation(&self, bytes: usize) {
        let mut state = self.lock_state();
        state.core.complete_batch_operation(bytes);
    }

    pub(super) fn complete_raw_piezo_operation(&self, bytes: usize) {
        let mut state = self.lock_state();
        state.core.complete_raw_piezo_operation(bytes);
    }

    pub(super) fn complete_start_operation(&self, started: bool) {
        let mut state = self.lock_state();
        state.core.complete_start_operation(started);
        self.changed.notify_all();
    }

    pub(super) fn release_recording_start(&self) {
        let mut state = self.lock_state();
        state.core.release_recording_start();
    }

    pub(super) fn notify_writer_status(&self) {
        let mut state = self.lock_state();
        state.writer_status_pending = true;
        self.changed.notify_one();
    }

    pub(super) fn has_pending_control_operations(&self) -> bool {
        let state = self.lock_state();
        state.core.has_pending_control_operations()
    }

    pub(super) fn complete_control_operation(&self) {
        let mut state = self.lock_state();
        state.core.complete_control_operation();
        self.changed.notify_all();
    }

    pub(super) fn latch_failure(&self, error: String) -> (String, bool) {
        let mut state = self.lock_state();
        let result = state.core.latch_failure(error);
        self.changed.notify_all();
        result
    }

    pub(super) fn take_unreported_failure(&self) -> Option<QueueError> {
        let mut state = self.lock_state();
        state.core.take_unreported_failure()
    }

    pub(super) fn admission_failure(&self) -> Option<String> {
        let state = self.lock_state();
        state.core.admission_failure()
    }

    #[cfg(test)]
    pub(super) fn close(&self) {
        let mut state = self.lock_state();
        state.core.close();
        self.changed.notify_all();
    }

    pub(super) fn close_for_shutdown(&self, error: Option<String>) {
        let mut state = self.lock_state();
        if state.core.lifecycle() == QueueLifecycle::Closed {
            return;
        }
        state.core.close_for_shutdown(error);
        self.changed.notify_all();
    }

    pub(super) fn wait_pop(&self) -> Option<RecorderItem> {
        let mut state = self.lock_state();
        loop {
            if state.writer_status_pending {
                state.writer_status_pending = false;
                return Some(RecorderItem::WriterStatus);
            }
            if let Some(item) = state.core.pop() {
                return Some(RecorderItem::Input(item));
            }
            if state.core.lifecycle() == QueueLifecycle::Closed {
                return None;
            }
            let (next_state, poison) =
                wait_recovering(&self.state, &self.changed, state, MutexScope::RecorderQueue);
            state = next_state;
            if let Some(poison) = poison {
                self.note_poison(&mut state, poison);
            }
        }
    }
}

pub(super) fn bounded_recording_error(error: String) -> String {
    native_acquisition::bounded_recording_error(error)
}

pub(super) fn recorder_start_retained_bytes(
    path: &Path,
    configuration: &NativeRecordingConfiguration,
) -> usize {
    native_acquisition::recorder_start_retained_bytes(
        path.to_string_lossy().as_ref(),
        configuration,
    )
}
