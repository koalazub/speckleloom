use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Condvar, Mutex},
};

use native_camera::NativeRawRecordingEpoch;
use native_stream_types::{
    MAX_NATIVE_RECORDING_BYTES, NativeBatch, NativeDeviceInfo, NativeRecordingConfiguration,
    PiezoBatch,
};

use super::output::QueueLifecycle;

pub(super) const RECORDING_PENDING_BYTES_LIMIT: usize = MAX_NATIVE_RECORDING_BYTES / 4;
pub(super) const RAW_PIEZO_PENDING_BYTES_LIMIT: usize = RECORDING_PENDING_BYTES_LIMIT / 8;
pub(super) const RECORDER_START_CONFIGURATION_BYTES_LIMIT: usize = MAX_NATIVE_RECORDING_BYTES / 4;
pub(super) const RECORDER_QUEUE_CONTROL_LIMIT: usize = 64;
pub(super) const RECORDER_QUEUE_FAILURE_RESERVE: usize = 3;
pub(super) const RECORDING_BATCH_HANDOFF_OVERHEAD: usize =
    2 * std::mem::size_of::<RecorderInput>() + 2 * std::mem::size_of::<usize>();
pub(super) const RECORDER_ERROR_BYTES_LIMIT: usize = 1024;
pub(super) const RECORDER_QUEUE_CAPACITY: usize = RECORDING_PENDING_BYTES_LIMIT
    / (std::mem::size_of::<NativeBatch>() + RECORDING_BATCH_HANDOFF_OVERHEAD)
    + RECORDER_QUEUE_CONTROL_LIMIT
    + RECORDER_QUEUE_FAILURE_RESERVE
    + 1;
pub(super) const RECORDER_QUEUE_FIXED_RESERVE_BYTES: usize = std::mem::size_of::<RecorderQueue>()
    + (RECORDER_QUEUE_CONTROL_LIMIT + RECORDER_QUEUE_FAILURE_RESERVE + 4)
        * RECORDER_ERROR_BYTES_LIMIT;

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

#[derive(Clone, Debug)]
pub(super) enum AdmissionFailure {
    None,
    Pending(String),
    Reported(String),
}

impl AdmissionFailure {
    fn message(&self) -> Option<&str> {
        match self {
            Self::None => None,
            Self::Pending(message) | Self::Reported(message) => Some(message),
        }
    }

    fn report(&mut self, error: String) -> (String, bool) {
        match self {
            Self::None => {
                let message = bounded_recording_error(error);
                *self = Self::Reported(message.clone());
                (message, true)
            }
            Self::Pending(message) => {
                let message = message.clone();
                *self = Self::Reported(message.clone());
                (message, true)
            }
            Self::Reported(message) => (message.clone(), false),
        }
    }

    fn take_unreported(&mut self) -> Option<String> {
        match self {
            Self::Pending(message) => {
                let message = message.clone();
                *self = Self::Reported(message.clone());
                Some(message)
            }
            Self::None | Self::Reported(_) => None,
        }
    }

    fn ensure(&mut self, error: String) -> String {
        match self {
            Self::None => {
                let message = bounded_recording_error(error);
                *self = Self::Pending(message.clone());
                message
            }
            Self::Pending(message) | Self::Reported(message) => message.clone(),
        }
    }
}

pub(super) struct RecorderQueueState {
    pub(super) items: VecDeque<RecorderInput>,
    pub(super) queued_bytes: usize,
    pub(super) raw_piezo_queued_bytes: usize,
    pub(super) queued_configuration_bytes: usize,
    pub(super) recording_start_reserved: bool,
    pub(super) pending_control_operations: usize,
    pub(super) admission_failure: AdmissionFailure,
    pub(super) raw_fatal_failure: Option<String>,
    writer_status_pending: bool,
    pub(super) lifecycle: QueueLifecycle,
}

pub(super) struct RecorderQueue {
    pub(super) state: Mutex<RecorderQueueState>,
    changed: Condvar,
}

impl RecorderQueue {
    pub(super) fn new() -> Self {
        Self {
            state: Mutex::new(RecorderQueueState {
                items: VecDeque::with_capacity(RECORDER_QUEUE_CAPACITY),
                queued_bytes: 0,
                raw_piezo_queued_bytes: 0,
                queued_configuration_bytes: 0,
                recording_start_reserved: false,
                pending_control_operations: 0,
                admission_failure: AdmissionFailure::None,
                raw_fatal_failure: None,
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
        if state.raw_fatal_failure.is_none() {
            state.raw_fatal_failure = Some(bounded_recording_error(message));
        }
    }

    pub(super) fn take_raw_fatal_failure(&self) -> Option<String> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .raw_fatal_failure
            .take()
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
            && let Some(error) = state.admission_failure.message()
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
        if configuration_bytes
            > RECORDER_START_CONFIGURATION_BYTES_LIMIT
                .saturating_sub(state.queued_configuration_bytes)
        {
            return Err("recording start snapshots exceed the bounded queue budget".into());
        }
        let terminal_after_failure = state.admission_failure.message().is_some()
            && matches!(&input, RecorderInput::Stop | RecorderInput::Shutdown)
            && state.pending_control_operations
                < RECORDER_QUEUE_CONTROL_LIMIT + RECORDER_QUEUE_FAILURE_RESERVE;
        if state.pending_control_operations >= RECORDER_QUEUE_CONTROL_LIMIT
            && !terminal_after_failure
        {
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
        if let Some(error) = state.admission_failure.message() {
            return Err(error.to_owned());
        }
        if bytes > RECORDING_PENDING_BYTES_LIMIT
            || state.queued_bytes.saturating_add(bytes) > RECORDING_PENDING_BYTES_LIMIT
        {
            let error = format!(
                "lossless recording pending data exceeded its {}-byte budget",
                RECORDING_PENDING_BYTES_LIMIT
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
        if bytes > RAW_PIEZO_PENDING_BYTES_LIMIT
            || state.raw_piezo_queued_bytes.saturating_add(bytes) > RAW_PIEZO_PENDING_BYTES_LIMIT
        {
            return Err(format!(
                "raw piezo spool pending data exceeded its {RAW_PIEZO_PENDING_BYTES_LIMIT}-byte budget"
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
        RECORDING_PENDING_BYTES_LIMIT
            .saturating_add(RAW_PIEZO_PENDING_BYTES_LIMIT)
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
        let result = state.admission_failure.report(error);
        self.changed.notify_all();
        result
    }

    pub(super) fn take_unreported_failure(&self) -> Option<String> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .admission_failure
            .take_unreported()
    }

    pub(super) fn admission_failure(&self) -> Option<String> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .admission_failure
            .message()
            .map(str::to_owned)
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
            Some(error) => RecorderInput::Abort(state.admission_failure.ensure(error)),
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
    let mut length = error.len().min(RECORDER_ERROR_BYTES_LIMIT);
    while !error.is_char_boundary(length) {
        length -= 1;
    }
    error[..length].to_owned()
}

pub(super) fn recorder_start_retained_bytes(
    path: &PathBuf,
    configuration: &NativeRecordingConfiguration,
) -> usize {
    std::mem::size_of::<NativeRecordingConfiguration>()
        .saturating_add(path.capacity())
        .saturating_add(
            configuration
                .attachments
                .capacity()
                .saturating_mul(std::mem::size_of::<(String, String, Vec<u8>)>()),
        )
        .saturating_add(
            configuration
                .metadata
                .capacity()
                .saturating_mul(std::mem::size_of::<(String, String)>()),
        )
        .saturating_add(
            configuration
                .attachments
                .iter()
                .fold(0usize, |bytes, item| {
                    bytes
                        .saturating_add(item.0.capacity())
                        .saturating_add(item.1.capacity())
                        .saturating_add(item.2.capacity())
                }),
        )
        .saturating_add(configuration.metadata.iter().fold(0usize, |bytes, item| {
            bytes
                .saturating_add(item.0.capacity())
                .saturating_add(item.1.capacity())
        }))
}
