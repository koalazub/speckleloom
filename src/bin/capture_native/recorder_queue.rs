use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{Condvar, Mutex},
};

use native_acquisition::AdmissionFailure as CoreAdmissionFailure;
use native_camera::NativeRawRecordingEpoch;
use native_stream_types::{
    NativeBatch, NativeDeviceInfo, NativeRecordingConfiguration, PiezoBatch,
};

use super::output::QueueLifecycle;
#[cfg(test)]
pub(super) use native_acquisition::{
    RAW_PIEZO_PENDING_BYTES_LIMIT, RECORDER_ERROR_BYTES_LIMIT, RECORDER_QUEUE_CONTROL_LIMIT,
    RECORDER_START_CONFIGURATION_BYTES_LIMIT, RECORDING_PENDING_BYTES_LIMIT,
};
pub(super) use native_acquisition::{
    RECORDER_QUEUE_CAPACITY, RECORDER_QUEUE_FIXED_RESERVE_BYTES, RECORDING_BATCH_HANDOFF_OVERHEAD,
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

use std::sync::Arc;

pub(super) enum RecorderItem {
    Input(RecorderInput),
    WriterStatus,
}

pub(super) type AdmissionFailure = CoreAdmissionFailure;

fn admission_message(failure: &AdmissionFailure) -> Option<&str> {
    match failure {
        AdmissionFailure::None => None,
        AdmissionFailure::Pending(message) | AdmissionFailure::Reported(message) => Some(message),
    }
}

fn admission_report(failure: &mut AdmissionFailure, error: String) -> (String, bool) {
    match failure {
        AdmissionFailure::None => {
            let message = bounded_recording_error(error);
            *failure = AdmissionFailure::Reported(message.clone());
            (message, true)
        }
        AdmissionFailure::Pending(message) => {
            let message = message.clone();
            *failure = AdmissionFailure::Reported(message.clone());
            (message, true)
        }
        AdmissionFailure::Reported(message) => (message.clone(), false),
    }
}

fn admission_take_unreported(failure: &mut AdmissionFailure) -> Option<String> {
    match failure {
        AdmissionFailure::Pending(message) => {
            let message = message.clone();
            *failure = AdmissionFailure::Reported(message.clone());
            Some(message)
        }
        AdmissionFailure::None | AdmissionFailure::Reported(_) => None,
    }
}

fn admission_ensure(failure: &mut AdmissionFailure, error: String) -> String {
    match failure {
        AdmissionFailure::None => {
            let message = bounded_recording_error(error);
            *failure = AdmissionFailure::Pending(message.clone());
            message
        }
        AdmissionFailure::Pending(message) | AdmissionFailure::Reported(message) => message.clone(),
    }
}

pub(super) struct RecorderQueueState {
    pub(super) core: native_acquisition::RecordingQueueCore,
    pub(super) items: VecDeque<RecorderInput>,
    pub(super) queued_bytes: usize,
    pub(super) raw_piezo_queued_bytes: usize,
    pub(super) queued_configuration_bytes: usize,
    pub(super) recording_start_reserved: bool,
    pub(super) pending_control_operations: usize,
    pub(super) admission_failure: AdmissionFailure,
    writer_status_pending: bool,
    pub(super) lifecycle: QueueLifecycle,
}

pub(super) struct RecorderQueue {
    pub(super) state: Mutex<RecorderQueueState>,
    changed: Condvar,
}

impl RecorderQueue {
    pub(super) fn new() -> Self {
        let limits = native_acquisition::RecordingQueueLimits {
            max_items: 0,
            ..native_acquisition::RecordingQueueLimits::default_limits()
        };
        Self {
            state: Mutex::new(RecorderQueueState {
                core: native_acquisition::RecordingQueueCore::with_limits(limits),
                items: VecDeque::with_capacity(RECORDER_QUEUE_CAPACITY),
                queued_bytes: 0,
                raw_piezo_queued_bytes: 0,
                queued_configuration_bytes: 0,
                recording_start_reserved: false,
                pending_control_operations: 0,
                admission_failure: AdmissionFailure::None,
                writer_status_pending: false,
                lifecycle: QueueLifecycle::Open,
            }),
            changed: Condvar::new(),
        }
    }

    pub(super) fn request_raw_fatal_failure(&self, message: String) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.core.request_raw_fatal_failure(message);
    }

    pub(super) fn take_raw_fatal_failure(&self) -> Option<String> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.core.take_raw_fatal_failure()
    }

    pub(super) fn push_control(&self, input: RecorderInput) -> Result<(), String> {
        let input = match input {
            RecorderInput::Abort(error) => RecorderInput::Abort(bounded_recording_error(error)),
            RecorderInput::Batch(_) | RecorderInput::Piezo(_) | RecorderInput::RawPiezo { .. } => {
                return Err("recording batches require byte-accounted admission".into());
            }
            other => other,
        };
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.lifecycle == QueueLifecycle::Closed {
            return Err("recording queue is closed".into());
        }
        if matches!(&input, RecorderInput::Start(..))
            && let Some(error) = admission_message(&state.admission_failure)
        {
            return Err(format!(
                "recording start rejected after queue failure: {error}"
            ));
        }
        if matches!(&input, RecorderInput::Start(..)) && state.recording_start_reserved {
            return Err("a recording start is already pending or active".into());
        }
        let configuration_bytes = match &input {
            RecorderInput::Start(path, configuration) => {
                recorder_start_retained_bytes(path, configuration)
            }
            _ => 0,
        };
        let limits = state.core.limits();
        if configuration_bytes
            > limits
                .start_configuration_bytes
                .saturating_sub(state.queued_configuration_bytes)
        {
            return Err("recording start snapshots exceed the bounded queue budget".into());
        }
        let terminal_after_failure = admission_message(&state.admission_failure).is_some()
            && matches!(&input, RecorderInput::Stop | RecorderInput::Shutdown)
            && state.pending_control_operations < limits.control_limit + limits.failure_reserve;
        if state.pending_control_operations >= limits.control_limit && !terminal_after_failure {
            return Err("recording control queue is full".into());
        }
        if matches!(
            &input,
            RecorderInput::Start(..)
                | RecorderInput::Stop
                | RecorderInput::Abort(_)
                | RecorderInput::Shutdown
        ) {
            state.pending_control_operations = state.pending_control_operations.saturating_add(1);
        }
        state.queued_configuration_bytes = state
            .queued_configuration_bytes
            .saturating_add(configuration_bytes);
        if matches!(&input, RecorderInput::Start(..)) {
            state.recording_start_reserved = true;
        }
        state.items.push_back(input);
        self.changed.notify_one();
        Ok(())
    }

    fn push_accounted(&self, bytes: usize, input: RecorderInput) -> Result<(), String> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.lifecycle == QueueLifecycle::Closed {
            return Err("recording queue is closed".into());
        }
        if let Some(error) = admission_message(&state.admission_failure) {
            return Err(error.to_owned());
        }
        let limits = state.core.limits();
        if bytes > limits.pending_bytes
            || state.queued_bytes.saturating_add(bytes) > limits.pending_bytes
        {
            let error = format!(
                "lossless recording pending data exceeded its {}-byte budget",
                limits.pending_bytes
            );
            state.admission_failure = AdmissionFailure::Pending(error.clone());
            state.items.push_back(RecorderInput::Abort(error.clone()));
            state.pending_control_operations = state.pending_control_operations.saturating_add(1);
            self.changed.notify_one();
            return Err(error);
        }
        state.queued_bytes = state.queued_bytes.saturating_add(bytes);
        state.items.push_back(input);
        self.changed.notify_one();
        Ok(())
    }

    pub(super) fn push_batch(&self, batch: Arc<NativeBatch>) -> Result<(), String> {
        let bytes = batch
            .retained_bytes()
            .saturating_add(RECORDING_BATCH_HANDOFF_OVERHEAD);
        self.push_accounted(bytes, RecorderInput::Batch(batch))
    }

    pub(super) fn push_piezo(&self, batch: Arc<PiezoBatch>) -> Result<(), String> {
        let bytes = batch
            .retained_bytes()
            .saturating_add(RECORDING_BATCH_HANDOFF_OVERHEAD);
        self.push_accounted(bytes, RecorderInput::Piezo(batch))
    }

    pub(super) fn push_raw_piezo(
        &self,
        epoch: NativeRawRecordingEpoch,
        batch: Arc<PiezoBatch>,
    ) -> Result<(), String> {
        let bytes = batch
            .retained_bytes()
            .saturating_add(RECORDING_BATCH_HANDOFF_OVERHEAD);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.lifecycle == QueueLifecycle::Closed {
            return Err("recording queue is closed".into());
        }
        let limits = state.core.limits();
        if bytes > limits.raw_piezo_bytes
            || state.raw_piezo_queued_bytes.saturating_add(bytes) > limits.raw_piezo_bytes
        {
            return Err(format!(
                "raw piezo spool pending data exceeded its {}-byte budget",
                limits.raw_piezo_bytes
            ));
        }
        state.raw_piezo_queued_bytes = state.raw_piezo_queued_bytes.saturating_add(bytes);
        state
            .items
            .push_back(RecorderInput::RawPiezo { epoch, batch });
        self.changed.notify_one();
        Ok(())
    }

    pub(super) fn pending_bytes(&self) -> usize {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state
            .queued_bytes
            .saturating_add(state.raw_piezo_queued_bytes)
    }

    pub(super) fn external_reserve_bytes(&self, info: &NativeDeviceInfo) -> usize {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let limits = state.core.limits();
        limits
            .pending_bytes
            .saturating_add(limits.raw_piezo_bytes)
            .saturating_add(state.queued_configuration_bytes)
            .saturating_add(
                state
                    .items
                    .capacity()
                    .saturating_mul(std::mem::size_of::<RecorderInput>()),
            )
            .saturating_add(RECORDER_QUEUE_FIXED_RESERVE_BYTES)
            .saturating_add(std::mem::size_of::<NativeDeviceInfo>())
            .saturating_add(info.name.capacity())
            .saturating_add(info.serial.capacity())
    }

    pub(super) fn complete_batch_operation(&self, bytes: usize) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.queued_bytes = state.queued_bytes.saturating_sub(bytes);
    }

    pub(super) fn complete_raw_piezo_operation(&self, bytes: usize) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.raw_piezo_queued_bytes = state.raw_piezo_queued_bytes.saturating_sub(bytes);
    }

    pub(super) fn complete_start_operation(&self, started: bool) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.queued_configuration_bytes = 0;
        state.recording_start_reserved = started;
        state.pending_control_operations = state.pending_control_operations.saturating_sub(1);
        self.changed.notify_all();
    }

    pub(super) fn release_recording_start(&self) {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .recording_start_reserved = false;
    }

    pub(super) fn notify_writer_status(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.writer_status_pending = true;
        self.changed.notify_one();
    }

    pub(super) fn has_pending_control_operations(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .pending_control_operations
            != 0
    }

    pub(super) fn complete_control_operation(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.pending_control_operations = state.pending_control_operations.saturating_sub(1);
        self.changed.notify_all();
    }

    pub(super) fn latch_failure(&self, error: String) -> (String, bool) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let result = admission_report(&mut state.admission_failure, error);
        self.changed.notify_all();
        result
    }

    pub(super) fn take_unreported_failure(&self) -> Option<String> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        admission_take_unreported(&mut state.admission_failure)
    }

    pub(super) fn admission_failure(&self) -> Option<String> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        admission_message(&state.admission_failure).map(str::to_owned)
    }

    #[cfg(test)]
    pub(super) fn close(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.lifecycle = QueueLifecycle::Closed;
        self.changed.notify_all();
    }

    pub(super) fn close_for_shutdown(&self, error: Option<String>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.lifecycle == QueueLifecycle::Closed {
            return;
        }
        let terminal = match error {
            Some(error) => {
                RecorderInput::Abort(admission_ensure(&mut state.admission_failure, error))
            }
            None => RecorderInput::Shutdown,
        };
        state.items.push_back(terminal);
        state.pending_control_operations = state.pending_control_operations.saturating_add(1);
        state.lifecycle = QueueLifecycle::Closed;
        self.changed.notify_all();
    }

    pub(super) fn wait_pop(&self) -> Option<RecorderItem> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if state.writer_status_pending {
                state.writer_status_pending = false;
                return Some(RecorderItem::WriterStatus);
            }
            if let Some(item) = state.items.pop_front() {
                return Some(RecorderItem::Input(item));
            }
            if state.lifecycle == QueueLifecycle::Closed {
                return None;
            }
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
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
