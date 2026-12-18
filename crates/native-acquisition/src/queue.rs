use std::collections::VecDeque;
use std::mem::size_of;
use std::sync::Arc;

use native_stream_types::{NativeDeviceInfo, NativeRecordingConfiguration, PiezoBatch};

use crate::ports::{CapturedBatch, RecordingStorageHandle};
use crate::recording::RecordEpoch;

pub const MAX_NATIVE_RECORDING_BYTES: usize = native_stream_types::MAX_NATIVE_RECORDING_BYTES;
pub const RECORDING_PENDING_BYTES_LIMIT: usize = MAX_NATIVE_RECORDING_BYTES / 4;
pub const RAW_PIEZO_PENDING_BYTES_LIMIT: usize = RECORDING_PENDING_BYTES_LIMIT / 8;
pub const RECORDER_START_CONFIGURATION_BYTES_LIMIT: usize = MAX_NATIVE_RECORDING_BYTES / 4;
pub const RECORDER_QUEUE_CONTROL_LIMIT: usize = 64;
pub const RECORDER_QUEUE_FAILURE_RESERVE: usize = 3;
pub const RECORDING_BATCH_HANDOFF_OVERHEAD: usize =
    2 * size_of::<RecordingQueueEntry>() + 2 * size_of::<usize>();
pub const RECORDER_ERROR_BYTES_LIMIT: usize = 1024;
pub const RECORDER_QUEUE_CAPACITY: usize = RECORDING_PENDING_BYTES_LIMIT
    / (size_of::<CapturedBatch>() + RECORDING_BATCH_HANDOFF_OVERHEAD)
    + RECORDER_QUEUE_CONTROL_LIMIT
    + RECORDER_QUEUE_FAILURE_RESERVE
    + 1;
pub const RECORDER_QUEUE_FIXED_RESERVE_BYTES: usize = size_of::<RecordingQueueCore>()
    + (RECORDER_QUEUE_CONTROL_LIMIT + RECORDER_QUEUE_FAILURE_RESERVE + 4)
        * RECORDER_ERROR_BYTES_LIMIT;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueLifecycle {
    Open,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordingQueueEntryKind {
    Start,
    Batch,
    Piezo,
    RawPiezo,
    Stop,
    Abort,
    Shutdown,
}

impl RecordingQueueEntryKind {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Batch => "batch",
            Self::Piezo => "piezo",
            Self::RawPiezo => "raw_piezo",
            Self::Stop => "stop",
            Self::Abort => "abort",
            Self::Shutdown => "shutdown",
        }
    }
}

pub enum RecordingQueueEntry {
    Start {
        path: String,
        configuration_bytes: usize,
        storage: RecordingStorageHandle,
    },
    Batch(Arc<CapturedBatch>),
    Piezo(Arc<PiezoBatch>),
    RawPiezo {
        epoch: RecordEpoch,
        batch: Arc<PiezoBatch>,
    },
    Stop,
    Abort(String),
    Shutdown,
}

impl RecordingQueueEntry {
    pub fn start(
        path: impl Into<String>,
        configuration: &NativeRecordingConfiguration,
        storage: RecordingStorageHandle,
    ) -> Self {
        let path = path.into();
        let configuration_bytes = recorder_start_retained_bytes(&path, configuration);
        Self::Start {
            path,
            configuration_bytes,
            storage,
        }
    }

    pub const fn kind(&self) -> RecordingQueueEntryKind {
        match self {
            Self::Start { .. } => RecordingQueueEntryKind::Start,
            Self::Batch(_) => RecordingQueueEntryKind::Batch,
            Self::Piezo(_) => RecordingQueueEntryKind::Piezo,
            Self::RawPiezo { .. } => RecordingQueueEntryKind::RawPiezo,
            Self::Stop => RecordingQueueEntryKind::Stop,
            Self::Abort(_) => RecordingQueueEntryKind::Abort,
            Self::Shutdown => RecordingQueueEntryKind::Shutdown,
        }
    }

    pub const fn is_control(&self) -> bool {
        matches!(
            self,
            Self::Start { .. } | Self::Stop | Self::Abort(_) | Self::Shutdown
        )
    }

    pub const fn is_start(&self) -> bool {
        matches!(self, Self::Start { .. })
    }

    pub fn configuration_bytes(&self) -> usize {
        match self {
            Self::Start {
                configuration_bytes,
                ..
            } => *configuration_bytes,
            _ => 0,
        }
    }

    pub fn payload_bytes(&self) -> usize {
        match self {
            Self::Batch(batch) => batch
                .retained_bytes()
                .saturating_add(RECORDING_BATCH_HANDOFF_OVERHEAD),
            Self::Piezo(batch) | Self::RawPiezo { batch, .. } => batch
                .retained_bytes()
                .saturating_add(RECORDING_BATCH_HANDOFF_OVERHEAD),
            Self::Start { .. } | Self::Stop | Self::Abort(_) | Self::Shutdown => 0,
        }
    }

    pub fn epoch(&self) -> Option<RecordEpoch> {
        match self {
            Self::RawPiezo { epoch, .. } => Some(*epoch),
            _ => None,
        }
    }
}

pub trait RecordingQueueItem: Sized {
    fn is_control(&self) -> bool;
    fn is_start(&self) -> bool;
    fn is_terminal_control(&self) -> bool;
    fn charges_payload_bytes(&self) -> bool;
    fn charges_raw_piezo_bytes(&self) -> bool;
    fn configuration_bytes(&self) -> usize;
    fn payload_bytes(&self) -> usize;
    fn abort(error: String) -> Self;
    fn shutdown() -> Self;
    fn normalize(self) -> Self;
}

impl RecordingQueueItem for RecordingQueueEntry {
    fn is_control(&self) -> bool {
        RecordingQueueEntry::is_control(self)
    }

    fn is_start(&self) -> bool {
        RecordingQueueEntry::is_start(self)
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
        RecordingQueueEntry::configuration_bytes(self)
    }

    fn payload_bytes(&self) -> usize {
        RecordingQueueEntry::payload_bytes(self)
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdmissionFailure {
    None,
    Pending(String),
    Reported(String),
}

impl AdmissionFailure {
    pub fn message(&self) -> Option<&str> {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordingQueueLimits {
    pub pending_bytes: usize,
    pub raw_piezo_bytes: usize,
    pub start_configuration_bytes: usize,
    pub control_limit: usize,
    pub failure_reserve: usize,
    pub max_items: usize,
}

impl RecordingQueueLimits {
    pub const fn default_limits() -> Self {
        Self {
            pending_bytes: RECORDING_PENDING_BYTES_LIMIT,
            raw_piezo_bytes: RAW_PIEZO_PENDING_BYTES_LIMIT,
            start_configuration_bytes: RECORDER_START_CONFIGURATION_BYTES_LIMIT,
            control_limit: RECORDER_QUEUE_CONTROL_LIMIT,
            failure_reserve: RECORDER_QUEUE_FAILURE_RESERVE,
            max_items: RECORDER_QUEUE_CAPACITY,
        }
    }
}

impl Default for RecordingQueueLimits {
    fn default() -> Self {
        Self::default_limits()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueueError {
    pub message: String,
}

impl QueueError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for QueueError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for QueueError {}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RecordingQueueSnapshot {
    pub items: usize,
    pub queued_bytes: usize,
    pub raw_piezo_queued_bytes: usize,
    pub queued_configuration_bytes: usize,
    pub pending_control_operations: usize,
    pub recording_start_reserved: bool,
    pub lifecycle: Option<QueueLifecycle>,
    pub admission_failure: bool,
    pub raw_fatal_failure: bool,
    pub high_water_queued_bytes: usize,
    pub high_water_raw_piezo_bytes: usize,
}

pub struct RecordingQueueCore<Entry: RecordingQueueItem = RecordingQueueEntry> {
    items: VecDeque<Entry>,
    queued_bytes: usize,
    raw_piezo_queued_bytes: usize,
    queued_configuration_bytes: usize,
    recording_start_reserved: bool,
    pending_control_operations: usize,
    admission_failure: AdmissionFailure,
    raw_fatal_failure: Option<String>,
    lifecycle: QueueLifecycle,
    limits: RecordingQueueLimits,
    high_water_queued_bytes: usize,
    high_water_raw_piezo_bytes: usize,
    overflow_aborts: u64,
}

impl Default for RecordingQueueCore<RecordingQueueEntry> {
    fn default() -> Self {
        Self::new()
    }
}

impl<Entry: RecordingQueueItem> RecordingQueueCore<Entry> {
    pub fn with_limits_for_entry(limits: RecordingQueueLimits) -> Self {
        Self {
            items: VecDeque::with_capacity(limits.max_items.min(RECORDER_QUEUE_CAPACITY)),
            queued_bytes: 0,
            raw_piezo_queued_bytes: 0,
            queued_configuration_bytes: 0,
            recording_start_reserved: false,
            pending_control_operations: 0,
            admission_failure: AdmissionFailure::None,
            raw_fatal_failure: None,
            lifecycle: QueueLifecycle::Open,
            limits,
            high_water_queued_bytes: 0,
            high_water_raw_piezo_bytes: 0,
            overflow_aborts: 0,
        }
    }

    pub fn limits(&self) -> RecordingQueueLimits {
        self.limits
    }

    pub fn request_raw_fatal_failure(&mut self, message: String) {
        if self.raw_fatal_failure.is_none() {
            self.raw_fatal_failure = Some(bounded_recording_error(message));
        }
    }

    pub fn take_raw_fatal_failure(&mut self) -> Option<String> {
        self.raw_fatal_failure.take()
    }

    pub fn push_control(&mut self, entry: Entry) -> Result<(), QueueError> {
        if !entry.is_control() {
            return Err(QueueError::new(
                "recording batches require byte-accounted admission",
            ));
        }
        let entry = entry.normalize();
        if self.lifecycle == QueueLifecycle::Closed {
            return Err(QueueError::new("recording queue is closed"));
        }
        if entry.is_start()
            && let Some(error) = self.admission_failure.message()
        {
            return Err(QueueError::new(format!(
                "recording start rejected after queue failure: {error}"
            )));
        }
        if entry.is_start() && self.recording_start_reserved {
            return Err(QueueError::new(
                "a recording start is already pending or active",
            ));
        }
        let configuration_bytes = entry.configuration_bytes();
        if configuration_bytes
            > self
                .limits
                .start_configuration_bytes
                .saturating_sub(self.queued_configuration_bytes)
        {
            return Err(QueueError::new(
                "recording start snapshots exceed the bounded queue budget",
            ));
        }
        if self.items.len() >= self.limits.max_items {
            return Err(QueueError::new("recording queue item capacity is full"));
        }
        let terminal_after_failure = self.admission_failure.message().is_some()
            && entry.is_terminal_control()
            && self.pending_control_operations
                < self.limits.control_limit + self.limits.failure_reserve;
        if self.pending_control_operations >= self.limits.control_limit && !terminal_after_failure {
            return Err(QueueError::new("recording control queue is full"));
        }
        if entry.is_control() {
            self.pending_control_operations = self.pending_control_operations.saturating_add(1);
        }
        self.queued_configuration_bytes = self
            .queued_configuration_bytes
            .saturating_add(configuration_bytes);
        if entry.is_start() {
            self.recording_start_reserved = true;
        }
        self.items.push_back(entry);
        Ok(())
    }

    fn abort_admission(&mut self, error: String) -> Result<(), QueueError> {
        self.admission_failure = AdmissionFailure::Pending(error.clone());
        self.items.push_back(Entry::abort(error.clone()));
        self.pending_control_operations = self.pending_control_operations.saturating_add(1);
        self.overflow_aborts = self.overflow_aborts.saturating_add(1);
        Err(QueueError::new(error))
    }

    pub fn push_accounted(&mut self, entry: Entry) -> Result<(), QueueError> {
        let bytes = entry.payload_bytes();
        if self.lifecycle == QueueLifecycle::Closed {
            return Err(QueueError::new("recording queue is closed"));
        }
        if let Some(error) = self.admission_failure.message() {
            return Err(QueueError::new(error));
        }
        if bytes > self.limits.pending_bytes
            || self.queued_bytes.saturating_add(bytes) > self.limits.pending_bytes
        {
            let error = format!(
                "lossless recording pending data exceeded its {}-byte budget",
                self.limits.pending_bytes
            );
            return self.abort_admission(error);
        }
        if self.items.len() >= self.limits.max_items {
            let error = format!(
                "lossless recording pending data exceeded its {}-item count bound",
                self.limits.max_items
            );
            return self.abort_admission(error);
        }
        self.queued_bytes = self.queued_bytes.saturating_add(bytes);
        self.high_water_queued_bytes = self.high_water_queued_bytes.max(self.queued_bytes);
        self.items.push_back(entry);
        Ok(())
    }

    pub fn push_raw(&mut self, entry: Entry) -> Result<(), QueueError> {
        let bytes = entry.payload_bytes();
        if self.lifecycle == QueueLifecycle::Closed {
            return Err(QueueError::new("recording queue is closed"));
        }
        if bytes > self.limits.raw_piezo_bytes
            || self.raw_piezo_queued_bytes.saturating_add(bytes) > self.limits.raw_piezo_bytes
        {
            return Err(QueueError::new(format!(
                "raw piezo spool pending data exceeded its {}-byte budget",
                self.limits.raw_piezo_bytes
            )));
        }
        if self.items.len() >= self.limits.max_items {
            return Err(QueueError::new(format!(
                "raw piezo spool pending data exceeded its {}-item count bound",
                self.limits.max_items
            )));
        }
        self.raw_piezo_queued_bytes = self.raw_piezo_queued_bytes.saturating_add(bytes);
        self.high_water_raw_piezo_bytes = self
            .high_water_raw_piezo_bytes
            .max(self.raw_piezo_queued_bytes);
        self.items.push_back(entry);
        Ok(())
    }

    pub fn pop(&mut self) -> Option<Entry> {
        self.items.pop_front()
    }

    pub fn front(&self) -> Option<&Entry> {
        self.items.front()
    }

    pub fn back(&self) -> Option<&Entry> {
        self.items.back()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn capacity(&self) -> usize {
        self.items.capacity()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn pending_bytes(&self) -> usize {
        self.queued_bytes
            .saturating_add(self.raw_piezo_queued_bytes)
    }

    pub fn queued_bytes(&self) -> usize {
        self.queued_bytes
    }

    pub fn raw_piezo_queued_bytes(&self) -> usize {
        self.raw_piezo_queued_bytes
    }

    pub fn queued_configuration_bytes(&self) -> usize {
        self.queued_configuration_bytes
    }

    pub fn pending_control_operations(&self) -> usize {
        self.pending_control_operations
    }

    pub fn recording_start_reserved(&self) -> bool {
        self.recording_start_reserved
    }

    pub fn lifecycle(&self) -> QueueLifecycle {
        self.lifecycle
    }

    pub fn overflow_aborts(&self) -> u64 {
        self.overflow_aborts
    }

    pub fn external_reserve_bytes(&self, info: &NativeDeviceInfo) -> usize {
        self.limits
            .pending_bytes
            .saturating_add(self.limits.raw_piezo_bytes)
            .saturating_add(self.queued_configuration_bytes)
            .saturating_add(self.items.capacity().saturating_mul(size_of::<Entry>()))
            .saturating_add(RECORDER_QUEUE_FIXED_RESERVE_BYTES)
            .saturating_add(size_of::<NativeDeviceInfo>())
            .saturating_add(info.name.capacity())
            .saturating_add(info.serial.capacity())
    }

    pub fn complete_batch_operation(&mut self, bytes: usize) {
        self.queued_bytes = self.queued_bytes.saturating_sub(bytes);
    }

    pub fn complete_raw_piezo_operation(&mut self, bytes: usize) {
        self.raw_piezo_queued_bytes = self.raw_piezo_queued_bytes.saturating_sub(bytes);
    }

    pub fn complete_start_operation(&mut self, started: bool) {
        self.queued_configuration_bytes = 0;
        self.recording_start_reserved = started;
        self.pending_control_operations = self.pending_control_operations.saturating_sub(1);
    }

    pub fn release_recording_start(&mut self) {
        self.recording_start_reserved = false;
    }

    pub fn has_pending_control_operations(&self) -> bool {
        self.pending_control_operations != 0
    }

    pub fn complete_control_operation(&mut self) {
        self.pending_control_operations = self.pending_control_operations.saturating_sub(1);
    }

    pub fn latch_failure(&mut self, error: String) -> (String, bool) {
        self.admission_failure.report(error)
    }

    pub fn take_unreported_failure(&mut self) -> Option<String> {
        self.admission_failure.take_unreported()
    }

    pub fn admission_failure(&self) -> Option<String> {
        self.admission_failure.message().map(str::to_owned)
    }

    pub fn close_for_shutdown(&mut self, error: Option<String>) {
        if self.lifecycle == QueueLifecycle::Closed {
            return;
        }
        let terminal = match error {
            Some(error) => Entry::abort(self.admission_failure.ensure(error)),
            None => Entry::shutdown(),
        };
        self.items.push_back(terminal);
        self.pending_control_operations = self.pending_control_operations.saturating_add(1);
        self.lifecycle = QueueLifecycle::Closed;
    }

    pub fn close(&mut self) {
        self.lifecycle = QueueLifecycle::Closed;
    }

    pub fn snapshot(&self) -> RecordingQueueSnapshot {
        RecordingQueueSnapshot {
            items: self.items.len(),
            queued_bytes: self.queued_bytes,
            raw_piezo_queued_bytes: self.raw_piezo_queued_bytes,
            queued_configuration_bytes: self.queued_configuration_bytes,
            pending_control_operations: self.pending_control_operations,
            recording_start_reserved: self.recording_start_reserved,
            lifecycle: Some(self.lifecycle),
            admission_failure: self.admission_failure.message().is_some(),
            raw_fatal_failure: self.raw_fatal_failure.is_some(),
            high_water_queued_bytes: self.high_water_queued_bytes,
            high_water_raw_piezo_bytes: self.high_water_raw_piezo_bytes,
        }
    }

    pub fn verify_invariants(&self) -> Result<(), QueueError> {
        if self.queued_bytes > self.limits.pending_bytes {
            return Err(QueueError::new(format!(
                "queued bytes {} exceed limit {}",
                self.queued_bytes, self.limits.pending_bytes
            )));
        }
        if self.raw_piezo_queued_bytes > self.limits.raw_piezo_bytes {
            return Err(QueueError::new(format!(
                "raw piezo bytes {} exceed limit {}",
                self.raw_piezo_queued_bytes, self.limits.raw_piezo_bytes
            )));
        }
        if self.queued_configuration_bytes > self.limits.start_configuration_bytes {
            return Err(QueueError::new("queued configuration bytes exceed limit"));
        }
        if self.items.len() > self.limits.max_items {
            return Err(QueueError::new("queue item count exceeds limit"));
        }
        let batch_total = self
            .items
            .iter()
            .filter(|entry| entry.charges_payload_bytes())
            .map(|entry| entry.payload_bytes())
            .sum::<usize>();
        if batch_total != self.queued_bytes {
            return Err(QueueError::new(format!(
                "queued payload accounting mismatch: expected {batch_total}, recorded {}",
                self.queued_bytes
            )));
        }
        let raw_total = self
            .items
            .iter()
            .filter(|entry| entry.charges_raw_piezo_bytes())
            .map(|entry| entry.payload_bytes())
            .sum::<usize>();
        if raw_total != self.raw_piezo_queued_bytes {
            return Err(QueueError::new(format!(
                "raw piezo accounting mismatch: expected {raw_total}, recorded {}",
                self.raw_piezo_queued_bytes
            )));
        }
        Ok(())
    }
}

impl RecordingQueueCore<RecordingQueueEntry> {
    pub fn new() -> Self {
        Self::with_limits(RecordingQueueLimits::default())
    }

    pub fn with_limits(limits: RecordingQueueLimits) -> Self {
        Self::with_limits_for_entry(limits)
    }

    pub fn push_batch(&mut self, batch: Arc<CapturedBatch>) -> Result<(), QueueError> {
        self.push_accounted(RecordingQueueEntry::Batch(batch))
    }

    pub fn push_piezo(&mut self, batch: Arc<PiezoBatch>) -> Result<(), QueueError> {
        self.push_accounted(RecordingQueueEntry::Piezo(batch))
    }

    pub fn push_raw_piezo(
        &mut self,
        epoch: RecordEpoch,
        batch: Arc<PiezoBatch>,
    ) -> Result<(), QueueError> {
        self.push_raw(RecordingQueueEntry::RawPiezo { epoch, batch })
    }
}

pub fn bounded_recording_error(error: String) -> String {
    let mut length = error.len().min(RECORDER_ERROR_BYTES_LIMIT);
    while !error.is_char_boundary(length) {
        length -= 1;
    }
    error[..length].to_owned()
}

pub fn recorder_start_retained_bytes(
    path: &str,
    configuration: &NativeRecordingConfiguration,
) -> usize {
    size_of::<NativeRecordingConfiguration>()
        .saturating_add(path.len())
        .saturating_add(
            configuration
                .attachments
                .capacity()
                .saturating_mul(size_of::<(String, String, Vec<u8>)>()),
        )
        .saturating_add(
            configuration
                .metadata
                .capacity()
                .saturating_mul(size_of::<(String, String)>()),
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

#[cfg(test)]
mod tests {
    use super::{
        QueueLifecycle, RECORDER_QUEUE_FIXED_RESERVE_BYTES, RECORDING_BATCH_HANDOFF_OVERHEAD,
        RecordingQueueCore, RecordingQueueEntry, RecordingQueueItem, RecordingQueueLimits,
    };
    use native_stream_types::{
        NativeBatch, NativeDeviceInfo, NativeEvent, NativeRecordingConfiguration, PiezoBatch,
        PiezoSample,
    };
    use std::sync::Arc;
    use std::time::Instant;

    use crate::ports::CapturedBatch;
    use crate::recording::RecordEpoch;

    enum TestEntry {
        Start {
            path: String,
            configuration: NativeRecordingConfiguration,
        },
        Batch(Arc<NativeBatch>),
        Piezo(Arc<PiezoBatch>),
        RawPiezo {
            epoch: RecordEpoch,
            batch: Arc<PiezoBatch>,
        },
        Stop,
        Abort(String),
        Shutdown,
    }

    impl RecordingQueueItem for TestEntry {
        fn is_control(&self) -> bool {
            matches!(
                self,
                Self::Start { .. } | Self::Stop | Self::Abort(_) | Self::Shutdown
            )
        }

        fn is_start(&self) -> bool {
            matches!(self, Self::Start { .. })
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
                Self::Start {
                    path,
                    configuration,
                } => super::recorder_start_retained_bytes(path, configuration),
                _ => 0,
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
                Self::Start { .. } | Self::Stop | Self::Abort(_) | Self::Shutdown => 0,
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
                Self::Abort(error) => Self::Abort(super::bounded_recording_error(error)),
                other => other,
            }
        }
    }

    fn native_batch(events: usize) -> Arc<NativeBatch> {
        Arc::new(NativeBatch {
            events: (0..events)
                .map(|index| NativeEvent {
                    t_us: index as u64,
                    x: 1,
                    y: 2,
                    on: index % 2 == 0,
                })
                .collect(),
            triggers: Vec::new(),
            sensor_clock_us: events as u64,
            received_at: Instant::now(),
            health: None,
        })
    }

    fn batch(events: usize) -> Arc<CapturedBatch> {
        Arc::new(CapturedBatch {
            events: (0..events)
                .map(|index| NativeEvent {
                    t_us: index as u64,
                    x: 1,
                    y: 2,
                    on: index % 2 == 0,
                })
                .collect(),
            triggers: Vec::new(),
            sensor_clock_us: events as u64,
            received_monotonic_ns: events as u64,
            health: None,
        })
    }

    fn piezo(samples: usize) -> Arc<PiezoBatch> {
        Arc::new(PiezoBatch {
            samples: (0..samples)
                .map(|index| PiezoSample {
                    device_us: index as u64,
                    raw: index as u16,
                    host_mono_ns: index as u64 * 1_000,
                })
                .collect(),
        })
    }

    fn small_limits(pending_bytes: usize, raw_piezo_bytes: usize) -> RecordingQueueLimits {
        RecordingQueueLimits {
            pending_bytes,
            raw_piezo_bytes,
            start_configuration_bytes: 4096,
            control_limit: 4,
            failure_reserve: 2,
            max_items: 32,
        }
    }

    fn retained_bytes_for_batch(batch: &CapturedBatch) -> usize {
        batch.retained_bytes()
    }

    #[test]
    fn default_queue_charges_payload_bytes_and_accounting_holds() {
        let mut queue = RecordingQueueCore::new();
        assert_eq!(queue.lifecycle(), QueueLifecycle::Open);
        let item = batch(4);
        let expected = item.retained_bytes() + super::RECORDING_BATCH_HANDOFF_OVERHEAD;
        queue.push_batch(item).unwrap();
        assert_eq!(queue.queued_bytes(), expected);
        assert_eq!(
            retained_bytes_for_batch(&batch(4)),
            batch(4).retained_bytes()
        );
        queue.verify_invariants().unwrap();
        let entry = queue.pop().unwrap();
        assert_eq!(entry.payload_bytes(), expected);
        queue.complete_batch_operation(entry.payload_bytes());
        assert_eq!(queue.pending_bytes(), 0);
        queue.verify_invariants().unwrap();
    }

    #[test]
    fn overflow_latches_pending_failure_and_enqueues_abort() {
        let queued_bytes = batch(1)
            .retained_bytes()
            .saturating_add(super::RECORDING_BATCH_HANDOFF_OVERHEAD);
        let mut queue = RecordingQueueCore::with_limits(small_limits(queued_bytes, 64));
        let first = queue.push_batch(batch(1));
        assert!(first.is_ok());
        let overflow = queue.push_batch(batch(8));
        assert!(overflow.is_err());
        assert!(queue.admission_failure().is_some());
        assert_eq!(queue.overflow_aborts(), 1);
        assert!(queue.has_pending_control_operations());
        let mut saw_abort = false;
        while let Some(entry) = queue.pop() {
            if let RecordingQueueEntry::Abort(_) = entry {
                saw_abort = true;
            }
        }
        assert!(saw_abort);
    }

    #[test]
    fn raw_piezo_has_independent_budget_and_epoch_fencing_metadata() {
        let piezo_budget = piezo(4)
            .retained_bytes()
            .saturating_add(super::RECORDING_BATCH_HANDOFF_OVERHEAD);
        let mut queue = RecordingQueueCore::with_limits(small_limits(4096, piezo_budget));
        queue
            .push_raw_piezo(RecordEpoch::from_sequence(1), piezo(4))
            .unwrap();
        queue.verify_invariants().unwrap();
        assert!(queue.raw_piezo_queued_bytes() > 0);
        let overflow = queue.push_raw_piezo(RecordEpoch::from_sequence(1), piezo(128));
        assert!(overflow.is_err());
        assert!(queue.raw_piezo_queued_bytes() > 0);
        let entry = queue.pop().unwrap();
        assert_eq!(entry.epoch(), Some(RecordEpoch::from_sequence(1)));
        queue.complete_raw_piezo_operation(entry.payload_bytes());
        queue.verify_invariants().unwrap();
        assert_eq!(queue.raw_piezo_queued_bytes(), 0);
    }

    #[test]
    fn start_reservation_and_control_limits_follow_production_policy() {
        let mut queue = RecordingQueueCore::with_limits(small_limits(4096, 1024));
        let configuration = native_stream_types::NativeRecordingConfiguration {
            attachments: Vec::new(),
            metadata: vec![("key".into(), "value".into())],
        };
        let start = RecordingQueueEntry::start(
            "trial.mcap",
            &configuration,
            crate::ports::RecordingStorageHandle::new(1),
        );
        queue.push_control(start).unwrap();
        assert!(queue.recording_start_reserved());
        assert_eq!(queue.pending_control_operations(), 1);
        let duplicate = RecordingQueueEntry::start(
            "other.mcap",
            &configuration,
            crate::ports::RecordingStorageHandle::new(2),
        );
        assert!(queue.push_control(duplicate).is_err());
        let _ = queue.pop().unwrap();
        queue.complete_start_operation(true);
        assert!(queue.recording_start_reserved());
        queue.release_recording_start();
        assert!(!queue.recording_start_reserved());
        for _ in 0..4 {
            let entry = RecordingQueueEntry::Abort("failure".into());
            if queue.push_control(entry).is_err() {
                break;
            }
            let _ = queue.pop();
            queue.complete_control_operation();
        }
    }

    #[test]
    fn shutdown_pushes_terminal_controlled_item_once() {
        let mut queue = RecordingQueueCore::new();
        queue.close_for_shutdown(Some("boom".into()));
        queue.close_for_shutdown(None);
        assert_eq!(queue.lifecycle(), QueueLifecycle::Closed);
        let entry = queue.pop().unwrap();
        assert!(matches!(entry, RecordingQueueEntry::Abort(_)));
        assert!(queue.pop().is_none());
    }

    #[test]
    fn generic_core_accounts_production_shaped_entries_and_operations() {
        let configuration = NativeRecordingConfiguration {
            attachments: Vec::new(),
            metadata: vec![("key".into(), "value".into())],
        };
        let limits = small_limits(4096, 1024);
        let mut queue = RecordingQueueCore::<TestEntry>::with_limits_for_entry(limits);
        let start_path = "trial.mcap".to_owned();
        let start_bytes = super::recorder_start_retained_bytes(&start_path, &configuration);
        assert!(start_bytes > 0);
        queue
            .push_control(TestEntry::Start {
                path: start_path,
                configuration,
            })
            .unwrap();
        assert!(queue.recording_start_reserved());
        assert_eq!(queue.queued_configuration_bytes(), start_bytes);
        assert_eq!(queue.pending_control_operations(), 1);
        assert!(queue.verify_invariants().is_ok());
        assert!(matches!(queue.pop(), Some(TestEntry::Start { .. })));
        queue.complete_start_operation(true);
        assert!(queue.recording_start_reserved());
        assert_eq!(queue.queued_configuration_bytes(), 0);
        assert_eq!(queue.pending_control_operations(), 0);
        queue.release_recording_start();
        assert!(!queue.recording_start_reserved());

        let batch = native_batch(4);
        let batch_bytes = batch
            .retained_bytes()
            .saturating_add(RECORDING_BATCH_HANDOFF_OVERHEAD);
        queue
            .push_accounted(TestEntry::Batch(Arc::clone(&batch)))
            .unwrap();
        let piezo_batch = piezo(4);
        let piezo_bytes = piezo_batch
            .retained_bytes()
            .saturating_add(RECORDING_BATCH_HANDOFF_OVERHEAD);
        queue
            .push_accounted(TestEntry::Piezo(Arc::clone(&piezo_batch)))
            .unwrap();
        let raw_batch = piezo(2);
        let raw_bytes = raw_batch
            .retained_bytes()
            .saturating_add(RECORDING_BATCH_HANDOFF_OVERHEAD);
        queue
            .push_raw(TestEntry::RawPiezo {
                epoch: RecordEpoch::from_sequence(7),
                batch: Arc::clone(&raw_batch),
            })
            .unwrap();
        assert_eq!(queue.queued_bytes(), batch_bytes + piezo_bytes);
        assert_eq!(queue.raw_piezo_queued_bytes(), raw_bytes);
        assert_eq!(queue.pending_bytes(), batch_bytes + piezo_bytes + raw_bytes);
        let snapshot = queue.snapshot();
        assert_eq!(snapshot.items, 3);
        assert_eq!(snapshot.high_water_queued_bytes, batch_bytes + piezo_bytes);
        assert_eq!(snapshot.high_water_raw_piezo_bytes, raw_bytes);
        assert_eq!(snapshot.lifecycle, Some(QueueLifecycle::Open));
        assert!(queue.verify_invariants().is_ok());

        let info = NativeDeviceInfo {
            name: "synthetic".into(),
            serial: "serial".into(),
            width: 1,
            height: 1,
        };
        let expected_reserve = limits
            .pending_bytes
            .saturating_add(limits.raw_piezo_bytes)
            .saturating_add(queue.queued_configuration_bytes())
            .saturating_add(
                queue
                    .capacity()
                    .saturating_mul(std::mem::size_of::<TestEntry>()),
            )
            .saturating_add(RECORDER_QUEUE_FIXED_RESERVE_BYTES)
            .saturating_add(std::mem::size_of::<NativeDeviceInfo>())
            .saturating_add(info.name.capacity())
            .saturating_add(info.serial.capacity());
        assert_eq!(queue.external_reserve_bytes(&info), expected_reserve);

        assert!(matches!(queue.pop(), Some(TestEntry::Batch(_))));
        queue.complete_batch_operation(batch_bytes);
        assert!(matches!(queue.pop(), Some(TestEntry::Piezo(_))));
        queue.complete_batch_operation(piezo_bytes);
        assert!(matches!(
            queue.pop(),
            Some(TestEntry::RawPiezo {
                epoch,
                ..
            }) if epoch == RecordEpoch::from_sequence(7)
        ));
        queue.complete_raw_piezo_operation(raw_bytes);
        assert_eq!(queue.pending_bytes(), 0);
        assert!(queue.verify_invariants().is_ok());
        assert!(queue.is_empty());
    }

    #[test]
    fn generic_core_latches_failure_and_terminal_controls_for_custom_entries() {
        let first_batch = native_batch(1);
        let first_bytes = first_batch
            .retained_bytes()
            .saturating_add(RECORDING_BATCH_HANDOFF_OVERHEAD);
        let limits = small_limits(first_bytes, 64);
        let mut overflow = RecordingQueueCore::<TestEntry>::with_limits_for_entry(limits);
        overflow
            .push_accounted(TestEntry::Batch(first_batch))
            .unwrap();
        assert!(
            overflow
                .push_accounted(TestEntry::Batch(native_batch(8)))
                .is_err()
        );
        assert_eq!(overflow.overflow_aborts(), 1);
        assert!(overflow.admission_failure().is_some());
        assert!(overflow.verify_invariants().is_ok());
        let mut saw_abort = false;
        while let Some(entry) = overflow.pop() {
            if matches!(entry, TestEntry::Abort(_)) {
                saw_abort = true;
            }
        }
        assert!(saw_abort);

        let mut latched = RecordingQueueCore::<TestEntry>::with_limits_for_entry(limits);
        let long = format!("{}é", "x".repeat(super::RECORDER_ERROR_BYTES_LIMIT));
        let (bounded, reported) = latched.latch_failure(long.clone());
        assert_eq!(bounded, super::bounded_recording_error(long));
        assert!(reported);
        assert_eq!(latched.take_unreported_failure(), None);
        let (repeated, reported_again) = latched.latch_failure("later failure".into());
        assert_eq!(repeated, bounded);
        assert!(!reported_again);
        for _ in 0..limits.control_limit {
            latched.push_control(TestEntry::Stop).unwrap();
        }
        for _ in 0..limits.failure_reserve {
            latched.push_control(TestEntry::Stop).unwrap();
        }
        assert!(latched.push_control(TestEntry::Stop).is_err());
        assert!(latched.push_control(TestEntry::Shutdown).is_err());

        let mut pending = RecordingQueueCore::<TestEntry>::with_limits_for_entry(limits);
        assert!(
            pending
                .push_accounted(TestEntry::Batch(native_batch(8)))
                .is_err()
        );
        assert!(pending.take_unreported_failure().is_some());
        assert_eq!(pending.take_unreported_failure(), None);

        let mut abort = RecordingQueueCore::<TestEntry>::with_limits_for_entry(limits);
        let overlong = format!("{}é", "x".repeat(super::RECORDER_ERROR_BYTES_LIMIT));
        abort
            .push_control(TestEntry::Abort(overlong.clone()))
            .unwrap();
        assert!(matches!(
            abort.pop(),
            Some(TestEntry::Abort(message)) if message == super::bounded_recording_error(overlong)
        ));

        let mut closed = RecordingQueueCore::<TestEntry>::with_limits_for_entry(limits);
        closed.close_for_shutdown(Some("shutdown boom".into()));
        closed.close_for_shutdown(None);
        assert_eq!(closed.lifecycle(), QueueLifecycle::Closed);
        assert_eq!(closed.admission_failure().as_deref(), Some("shutdown boom"));
        assert!(matches!(
            closed.pop(),
            Some(TestEntry::Abort(message)) if message == "shutdown boom"
        ));
        assert!(closed.pop().is_none());

        let mut shutdown = RecordingQueueCore::<TestEntry>::with_limits_for_entry(limits);
        shutdown.close_for_shutdown(None);
        assert_eq!(shutdown.lifecycle(), QueueLifecycle::Closed);
        assert!(shutdown.admission_failure().is_none());
        assert!(matches!(shutdown.pop(), Some(TestEntry::Shutdown)));
    }
}
