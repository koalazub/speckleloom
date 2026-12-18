use std::{
    error::Error,
    fmt, io,
    num::TryFromIntError,
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use crate::diagnostic_category::DiagnosticCategory;
use capture_protocol_core::configuration;
pub(super) use native_acquisition::{
    DiagnosticsCounters, DiagnosticsPriority, DiagnosticsTicket, OutputItem, QueueLifecycle,
};
use native_acquisition::{
    FailureCategory, MonoTime, OutputBusCore, OutputFailure as CoreOutputFailure, OutputLimits,
    OutputPublishError as CoreOutputPublishError,
};
use native_stream_types::NativeDeviceInfo;
use sha2::{Digest, Sha256};

use super::{
    mutex_poison::{
        MutexPoison, MutexScope, lock_recovering, wait_recovering, wait_timeout_recovering,
    },
    rate_window::representative_window_report,
    recorder_queue::RecorderQueue,
    state::{StreamStats, recording_report},
    unix_lifecycle,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OutputPacketKind {
    SessionError,
    SessionFinished,
    SessionReady,
    ConfigurationState,
    DeviceCapabilities,
    Diagnostics,
}

impl OutputPacketKind {
    const fn label(self) -> &'static str {
        match self {
            Self::SessionError => "session error",
            Self::SessionFinished => "session finished",
            Self::SessionReady => "session ready",
            Self::ConfigurationState => "configuration state",
            Self::DeviceCapabilities => "device capabilities",
            Self::Diagnostics => "diagnostics",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OutputOperation {
    PublishRecordingFailure,
    PublishCritical,
    PublishTerminal,
    PublishError,
    PublishConfigurationState,
    RequestDiagnostics,
    CompleteDiagnostics,
    Close,
    WaitNext,
    WriteDeadline,
}

impl OutputOperation {
    const fn label(self) -> &'static str {
        match self {
            Self::PublishRecordingFailure => "publish recording failure",
            Self::PublishCritical => "publish critical packet",
            Self::PublishTerminal => "publish terminal packet",
            Self::PublishError => "publish error packet",
            Self::PublishConfigurationState => "publish configuration state",
            Self::RequestDiagnostics => "request diagnostics",
            Self::CompleteDiagnostics => "complete diagnostics",
            Self::Close => "close output bus",
            Self::WaitNext => "wait for next output item",
            Self::WriteDeadline => "resolve output write deadline",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum OutputClockError {
    BeforeOrigin,
    NanosecondsOverflow { source: TryFromIntError },
    InstantOverflow,
}

impl fmt::Display for OutputClockError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BeforeOrigin => {
                formatter.write_str("output monotonic clock moved before its origin")
            }
            Self::NanosecondsOverflow { .. } => {
                formatter.write_str("output monotonic duration exceeds the u64 nanosecond range")
            }
            Self::InstantOverflow => {
                formatter.write_str("output monotonic deadline exceeds the Instant range")
            }
        }
    }
}

impl Error for OutputClockError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::NanosecondsOverflow { source } => Some(source),
            Self::BeforeOrigin | Self::InstantOverflow => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct UnsupportedOutputCategory {
    category: DiagnosticCategory,
}

impl UnsupportedOutputCategory {
    fn new(category: DiagnosticCategory) -> Self {
        Self { category }
    }

    pub(super) fn category(&self) -> &DiagnosticCategory {
        &self.category
    }
}

impl fmt::Display for UnsupportedOutputCategory {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "diagnostic category {} has no core failure category",
            self.category()
        )
    }
}

impl Error for UnsupportedOutputCategory {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum OutputError {
    ProtocolEncode {
        packet: OutputPacketKind,
        source: capture_protocol_core::ProtocolError,
    },
    ConfigurationEncode {
        packet: OutputPacketKind,
        source: configuration::ConfigurationError,
    },
    Publish {
        operation: OutputOperation,
        source: CoreOutputPublishError,
    },
    Clock {
        operation: OutputOperation,
        source: OutputClockError,
    },
    UnsupportedCategory {
        operation: OutputOperation,
        source: UnsupportedOutputCategory,
    },
    DiagnosticsQueueBytesOverflow {
        source: TryFromIntError,
    },
}

impl fmt::Display for OutputError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ProtocolEncode { packet, source } => write!(
                formatter,
                "could not encode {} output packet: {source}",
                packet.label()
            ),
            Self::ConfigurationEncode { packet, source } => write!(
                formatter,
                "could not encode {} output packet: {source}",
                packet.label()
            ),
            Self::Publish { operation, source } => write!(
                formatter,
                "could not publish output during {}: {source}",
                operation.label()
            ),
            Self::Clock { operation, source } => write!(
                formatter,
                "output clock failed during {}: {source}",
                operation.label()
            ),
            Self::UnsupportedCategory { operation, source } => write!(
                formatter,
                "could not publish output during {}: {source}",
                operation.label()
            ),
            Self::DiagnosticsQueueBytesOverflow { source } => write!(
                formatter,
                "diagnostics queue byte count exceeds the u64 range: {source}"
            ),
        }
    }
}

impl Error for OutputError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::ProtocolEncode { source, .. } => Some(source),
            Self::ConfigurationEncode { source, .. } => Some(source),
            Self::Publish { source, .. } => Some(source),
            Self::Clock { source, .. } => Some(source),
            Self::UnsupportedCategory { source, .. } => Some(source),
            Self::DiagnosticsQueueBytesOverflow { source } => Some(source),
        }
    }
}

fn try_failure_category(
    category: &DiagnosticCategory,
) -> Result<FailureCategory, UnsupportedOutputCategory> {
    match category {
        DiagnosticCategory::CameraUnavailable => Ok(FailureCategory::CameraUnavailable),
        DiagnosticCategory::CameraBusy => Ok(FailureCategory::CameraBusy),
        DiagnosticCategory::CameraPermission => Ok(FailureCategory::CameraPermission),
        DiagnosticCategory::CameraRead => Ok(FailureCategory::CameraRead),
        DiagnosticCategory::CameraDecode => Ok(FailureCategory::CameraDecode),
        DiagnosticCategory::CameraConfiguration => Ok(FailureCategory::CameraConfiguration),
        DiagnosticCategory::CameraUnsupported => Ok(FailureCategory::CameraUnsupported),
        DiagnosticCategory::CameraOpen => Ok(FailureCategory::CameraOpen),
        DiagnosticCategory::CameraReopen => Ok(FailureCategory::CameraReopen),
        DiagnosticCategory::RecordingStart => Ok(FailureCategory::RecordingStart),
        DiagnosticCategory::RecordingStop => Ok(FailureCategory::RecordingStop),
        DiagnosticCategory::RecordingSubmit => Ok(FailureCategory::RecordingSubmit),
        DiagnosticCategory::RecordingFinish => Ok(FailureCategory::RecordingFinish),
        DiagnosticCategory::RecordingOverflow => Ok(FailureCategory::RecordingOverflow),
        DiagnosticCategory::RecordingAbort => Ok(FailureCategory::RecordingAbort),
        DiagnosticCategory::RecordingRawFinalize => Ok(FailureCategory::RecordingRawFinalize),
        DiagnosticCategory::RecordingDerivedOutput => Ok(FailureCategory::RecordingDerivedOutput),
        DiagnosticCategory::RecordingDerivedStop => Ok(FailureCategory::RecordingDerivedStop),
        DiagnosticCategory::Piezo => Ok(FailureCategory::Piezo),
        DiagnosticCategory::PiezoReconnect => Ok(FailureCategory::PiezoReconnect),
        DiagnosticCategory::PiezoSpool => Ok(FailureCategory::PiezoSpool),
        DiagnosticCategory::PreviewInit => Ok(FailureCategory::PreviewInit),
        DiagnosticCategory::PreviewSettings => Ok(FailureCategory::PreviewSettings),
        DiagnosticCategory::PreviewUpdate => Ok(FailureCategory::PreviewUpdate),
        DiagnosticCategory::PreviewFrame => Ok(FailureCategory::PreviewFrame),
        DiagnosticCategory::Visualization => Ok(FailureCategory::Visualization),
        DiagnosticCategory::HotPixel => Ok(FailureCategory::HotPixel),
        DiagnosticCategory::HotPixelProfile => Ok(FailureCategory::HotPixelProfile),
        DiagnosticCategory::ConfigurationUnavailable => {
            Ok(FailureCategory::ConfigurationUnavailable)
        }
        DiagnosticCategory::ConfigurationStale => Ok(FailureCategory::ConfigurationStale),
        DiagnosticCategory::ConfigurationSubmission => Ok(FailureCategory::ConfigurationSubmission),
        DiagnosticCategory::ConfigurationOrphanCompletion => {
            Ok(FailureCategory::ConfigurationOrphanCompletion)
        }
        DiagnosticCategory::ConfigurationStaleCompletion => {
            Ok(FailureCategory::ConfigurationStaleCompletion)
        }
        DiagnosticCategory::ConfigurationState => Ok(FailureCategory::ConfigurationState),
        DiagnosticCategory::UnsupportedControl => Ok(FailureCategory::UnsupportedControl),
        DiagnosticCategory::Control => Ok(FailureCategory::Control),
        DiagnosticCategory::Acquisition => Ok(FailureCategory::Acquisition),
        DiagnosticCategory::NativeWorker => Ok(FailureCategory::NativeWorker),
        DiagnosticCategory::Other(value) => match FailureCategory::parse_wire(value) {
            Some(category) => Ok(category),
            None => Err(UnsupportedOutputCategory::new((*category).clone())),
        },
        DiagnosticCategory::CameraWorker
        | DiagnosticCategory::Recording
        | DiagnosticCategory::RecordingFailure
        | DiagnosticCategory::RecordingStartDelivery
        | DiagnosticCategory::Preview
        | DiagnosticCategory::RerunError
        | DiagnosticCategory::Replay
        | DiagnosticCategory::ReplayAnalysis
        | DiagnosticCategory::ReplayWorker
        | DiagnosticCategory::Command
        | DiagnosticCategory::Protocol
        | DiagnosticCategory::Configuration
        | DiagnosticCategory::WorkerExit
        | DiagnosticCategory::Worker => Err(UnsupportedOutputCategory::new((*category).clone())),
    }
}

fn duration_nanoseconds(duration: Duration) -> Result<u64, OutputClockError> {
    match u64::try_from(duration.as_nanos()) {
        Ok(nanoseconds) => Ok(nanoseconds),
        Err(source) => Err(OutputClockError::NanosecondsOverflow { source }),
    }
}

fn monotonic_nanoseconds(origin: Instant, now: Instant) -> Result<u64, OutputClockError> {
    let duration = now
        .checked_duration_since(origin)
        .ok_or(OutputClockError::BeforeOrigin)?;
    duration_nanoseconds(duration)
}

fn instant_after_mono(origin: Instant, time: MonoTime) -> Result<Instant, OutputClockError> {
    origin
        .checked_add(Duration::from_nanos(time.nanoseconds()))
        .ok_or(OutputClockError::InstantOverflow)
}

fn core_failure(failure: &OutputFailure) -> CoreOutputFailure {
    match failure {
        OutputFailure::Write { detail } => CoreOutputFailure::Write {
            detail: detail.clone(),
        },
        OutputFailure::Operation { source } => CoreOutputFailure::Write {
            detail: source.to_string(),
        },
        OutputFailure::Report {
            category,
            message,
            reason,
        } => match try_failure_category(category) {
            Ok(category) => CoreOutputFailure::Report {
                category,
                message: message.clone(),
                reason: reason.to_string(),
            },
            Err(error) => CoreOutputFailure::Write {
                detail: format!(
                    "could not publish {category} error because {error}: {reason}; undelivered error: {message}"
                ),
            },
        },
    }
}

#[cfg(test)]
pub(super) struct DiagnosticsCoalescer {
    core: native_acquisition::DiagnosticsCoalescerCore,
    origin: Instant,
}

#[cfg(test)]
impl Default for DiagnosticsCoalescer {
    fn default() -> Self {
        Self {
            core: native_acquisition::DiagnosticsCoalescerCore::new(),
            origin: Instant::now(),
        }
    }
}

#[cfg(test)]
impl DiagnosticsCoalescer {
    fn monotonic_at(&self, now: Instant) -> Result<MonoTime, OutputClockError> {
        monotonic_nanoseconds(self.origin, now).map(MonoTime::from_nanoseconds)
    }

    pub(super) fn request(
        &mut self,
        now: Instant,
        priority: DiagnosticsPriority,
    ) -> Result<(), OutputClockError> {
        let now = self.monotonic_at(now)?;
        self.core.request(now, priority);
        Ok(())
    }

    pub(super) fn take(
        &mut self,
        now: Instant,
    ) -> Result<Option<DiagnosticsTicket>, OutputClockError> {
        let now = self.monotonic_at(now)?;
        Ok(self.core.take(now))
    }

    pub(super) fn complete(
        &mut self,
        now: Instant,
        ticket: DiagnosticsTicket,
    ) -> Result<(), OutputClockError> {
        let now = self.monotonic_at(now)?;
        self.core.complete(now, ticket);
        Ok(())
    }

    pub(super) fn counters(&self) -> DiagnosticsCounters {
        self.core.counters()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum OutputFailure {
    Write {
        detail: String,
    },
    Operation {
        source: OutputError,
    },
    Report {
        category: DiagnosticCategory,
        message: String,
        reason: OutputError,
    },
}

impl OutputFailure {
    pub(super) fn message(&self) -> String {
        match self {
            Self::Write { detail } => format!("native protocol output failed: {detail}"),
            Self::Operation { source } => format!("native protocol output failed: {source}"),
            Self::Report {
                category,
                message,
                reason,
            } => format!(
                "native protocol output failed: could not publish {category} error because {reason}; undelivered error: {message}"
            ),
        }
    }
}

pub(super) struct OutputBusState {
    core: OutputBusCore,
    failure: Option<OutputFailure>,
}

impl OutputBusState {
    fn latch_failure(&mut self, failure: OutputFailure) {
        if self.failure.is_some() {
            return;
        }
        let converted = core_failure(&failure);
        self.failure = Some(failure);
        self.core.fail_output(converted);
    }
}

pub(super) struct OutputBus {
    pub(super) state: Mutex<OutputBusState>,
    pub(super) changed: Condvar,
    wake: Mutex<Option<super::SessionWake>>,
    session_generation: AtomicU64,
    diagnostic_sequence: AtomicU64,
    origin: Instant,
}

impl Default for OutputBus {
    fn default() -> Self {
        let limits = OutputLimits {
            control_limit: super::OUTPUT_CONTROL_LIMIT,
            diagnostics_min_interval: super::DIAGNOSTICS_MIN_INTERVAL,
            cleanup_budget: super::native_cleanup_owner::CLEANUP_BUDGET,
        };
        Self {
            state: Mutex::new(OutputBusState {
                core: OutputBusCore::new(limits),
                failure: None,
            }),
            changed: Condvar::new(),
            wake: Mutex::new(None),
            session_generation: AtomicU64::new(0),
            diagnostic_sequence: AtomicU64::new(0),
            origin: Instant::now(),
        }
    }
}

impl OutputBus {
    fn latch_state_poison(&self, state: &mut OutputBusState, poison: MutexPoison) {
        state.latch_failure(OutputFailure::Write {
            detail: poison.to_string(),
        });
        self.changed.notify_all();
    }

    fn lock_state(&self) -> MutexGuard<'_, OutputBusState> {
        let (mut state, poison) = lock_recovering(&self.state, MutexScope::OutputBus);
        if let Some(poison) = poison {
            self.latch_state_poison(&mut state, poison);
        }
        state
    }

    fn monotonic_at(&self, now: Instant) -> Result<MonoTime, OutputClockError> {
        monotonic_nanoseconds(self.origin, now).map(MonoTime::from_nanoseconds)
    }

    fn monotonic_now(&self) -> Result<MonoTime, OutputClockError> {
        self.monotonic_at(Instant::now())
    }

    fn instant_at(&self, time: MonoTime) -> Result<Instant, OutputClockError> {
        instant_after_mono(self.origin, time)
    }

    fn latch_clock_failure(&self, operation: OutputOperation, source: OutputClockError) {
        let error = OutputError::Clock { operation, source };
        self.fail_output(OutputFailure::Operation { source: error });
    }

    pub(super) fn set_wake(&self, wake: super::SessionWake) {
        let (mut slot, poison) = lock_recovering(&self.wake, MutexScope::OutputWake);
        *slot = Some(wake);
        drop(slot);
        if let Some(poison) = poison {
            self.fail_output(OutputFailure::Write {
                detail: poison.to_string(),
            });
        }
    }

    pub(super) fn set_session_generation(&self, generation: u64) {
        self.session_generation.store(generation, Ordering::Relaxed);
    }

    pub(super) fn next_diagnostic_tag(&self) -> (u64, u64) {
        (
            self.session_generation.load(Ordering::Relaxed),
            self.diagnostic_sequence.fetch_add(1, Ordering::Relaxed) + 1,
        )
    }

    pub(super) fn wake_session(&self) {
        let (wake_guard, poison) = lock_recovering(&self.wake, MutexScope::OutputWake);
        let wake = wake_guard.clone();
        drop(wake_guard);
        if let Some(poison) = poison {
            self.fail_output(OutputFailure::Write {
                detail: poison.to_string(),
            });
        }
        if let Some(wake) = wake {
            wake();
        }
    }

    pub(super) fn fail_output(&self, failure: OutputFailure) {
        {
            let mut state = self.lock_state();
            state.latch_failure(failure);
        }
        self.changed.notify_all();
        self.wake_session();
    }

    pub(super) fn output_failure(&self) -> Option<OutputFailure> {
        self.lock_state().failure.clone()
    }

    pub(super) fn output_error(&self) -> Option<String> {
        self.output_failure().map(|failure| failure.message())
    }

    fn write_deadline(&self, initial: Instant) -> Result<Instant, OutputClockError> {
        let state = self.lock_state();
        let initial_mono = self.monotonic_at(initial)?;
        let deadline = state.core.write_deadline(initial_mono);
        if deadline == initial_mono {
            Ok(initial)
        } else {
            self.instant_at(deadline)
        }
    }

    pub(super) fn clear_frame(&self) {
        self.lock_state().core.clear_frame();
    }

    pub(super) fn publish_recording_failure(
        &self,
        category: DiagnosticCategory,
        message: &str,
    ) -> Result<(), OutputError> {
        let core_category = match try_failure_category(&category) {
            Ok(category) => category,
            Err(source) => {
                let error = OutputError::UnsupportedCategory {
                    operation: OutputOperation::PublishRecordingFailure,
                    source,
                };
                latch_report_failure(self, category, message, error.clone());
                return Err(error);
            }
        };
        let now = match self.monotonic_now() {
            Ok(now) => now,
            Err(source) => {
                let error = OutputError::Clock {
                    operation: OutputOperation::PublishRecordingFailure,
                    source,
                };
                latch_report_failure(self, category, message, error.clone());
                return Err(error);
            }
        };
        let (result, changed) = {
            let mut state = self.lock_state();
            let requested_before = state.core.diagnostics_counters().requested;
            let result = state
                .core
                .publish_recording_failure(core_category, message, now);
            let changed = state.core.diagnostics_counters().requested != requested_before;
            (result, changed)
        };
        match result {
            Ok(()) => {
                if changed {
                    self.changed.notify_one();
                }
                Ok(())
            }
            Err(source) => {
                let error = OutputError::Publish {
                    operation: OutputOperation::PublishRecordingFailure,
                    source,
                };
                latch_report_failure(self, category, message, error.clone());
                Err(error)
            }
        }
    }

    fn publish_critical_with_operation(
        &self,
        packet: Vec<u8>,
        operation: OutputOperation,
    ) -> Result<(), OutputError> {
        let result = { self.lock_state().core.publish_critical(packet) };
        match result {
            Ok(()) => {
                self.changed.notify_one();
                Ok(())
            }
            Err(source) => Err(OutputError::Publish { operation, source }),
        }
    }

    pub(super) fn publish_critical(&self, packet: Vec<u8>) -> Result<(), OutputError> {
        match self.publish_critical_with_operation(packet, OutputOperation::PublishCritical) {
            Ok(()) => Ok(()),
            Err(error) => {
                self.fail_output(OutputFailure::Operation {
                    source: error.clone(),
                });
                Err(error)
            }
        }
    }

    pub(super) fn publish_terminal(&self, packet: Vec<u8>) -> Result<(), OutputError> {
        let now = match self.monotonic_now() {
            Ok(now) => now,
            Err(source) => {
                let error = OutputError::Clock {
                    operation: OutputOperation::PublishTerminal,
                    source,
                };
                self.fail_output(OutputFailure::Operation {
                    source: error.clone(),
                });
                return Err(error);
            }
        };
        let result = { self.lock_state().core.publish_terminal(packet, now) };
        match result {
            Ok(()) => {
                self.changed.notify_all();
                Ok(())
            }
            Err(source) => {
                let error = OutputError::Publish {
                    operation: OutputOperation::PublishTerminal,
                    source,
                };
                self.fail_output(OutputFailure::Operation {
                    source: error.clone(),
                });
                Err(error)
            }
        }
    }

    pub(super) fn request_diagnostics(&self) {
        self.request_diagnostics_with(DiagnosticsPriority::Coalesced);
    }

    pub(super) fn force_diagnostics(&self) {
        self.request_diagnostics_with(DiagnosticsPriority::Forced);
    }

    fn request_diagnostics_with(&self, priority: DiagnosticsPriority) {
        let now = match self.monotonic_now() {
            Ok(now) => now,
            Err(source) => {
                self.latch_clock_failure(OutputOperation::RequestDiagnostics, source);
                return;
            }
        };
        {
            let mut state = self.lock_state();
            if state.core.lifecycle() == QueueLifecycle::Closed {
                return;
            }
            match priority {
                DiagnosticsPriority::Coalesced => state.core.request_diagnostics(now),
                DiagnosticsPriority::Forced => state.core.force_diagnostics(now),
            }
        }
        self.changed.notify_one();
    }

    pub(super) fn complete_diagnostics(&self, ticket: DiagnosticsTicket) {
        let now = match self.monotonic_now() {
            Ok(now) => now,
            Err(source) => {
                self.latch_clock_failure(OutputOperation::CompleteDiagnostics, source);
                return;
            }
        };
        self.lock_state().core.complete_diagnostics(now, ticket);
    }

    pub(super) fn diagnostics_counters(&self) -> DiagnosticsCounters {
        self.lock_state().core.diagnostics_counters()
    }

    pub(super) fn publish_frame(&self, packet: Vec<u8>) -> bool {
        let replaced = {
            let mut state = self.lock_state();
            if state.core.lifecycle() == QueueLifecycle::Closed {
                return false;
            }
            state.core.publish_frame(packet)
        };
        self.changed.notify_one();
        replaced
    }

    pub(super) fn publish_piezo(&self, packet: Vec<u8>) -> bool {
        let replaced = {
            let mut state = self.lock_state();
            if state.core.lifecycle() == QueueLifecycle::Closed {
                return false;
            }
            state.core.publish_piezo(packet)
        };
        self.changed.notify_one();
        replaced
    }

    pub(super) fn close(&self) {
        match self.monotonic_now() {
            Ok(now) => {
                let mut state = self.lock_state();
                state.core.close(now);
            }
            Err(source) => {
                self.latch_clock_failure(OutputOperation::Close, source);
            }
        }
        self.changed.notify_all();
    }

    pub(super) fn wait_next(&self) -> Option<OutputItem> {
        let mut state = self.lock_state();
        loop {
            let now = match self.monotonic_at(Instant::now()) {
                Ok(now) => now,
                Err(source) => {
                    drop(state);
                    self.latch_clock_failure(OutputOperation::WaitNext, source);
                    return None;
                }
            };
            if let Some(item) = state.core.next_item(now) {
                return Some(item);
            }
            if state.core.lifecycle() == QueueLifecycle::Closed {
                return None;
            }
            let deadline = state.core.next_deadline(now);
            match deadline {
                Some(deadline) => {
                    let deadline = match self.instant_at(deadline) {
                        Ok(deadline) => deadline,
                        Err(source) => {
                            drop(state);
                            self.latch_clock_failure(OutputOperation::WaitNext, source);
                            return None;
                        }
                    };
                    let timeout = deadline.saturating_duration_since(Instant::now());
                    let (next_state, _, poison) = wait_timeout_recovering(
                        &self.state,
                        &self.changed,
                        state,
                        timeout,
                        MutexScope::OutputBus,
                    );
                    state = next_state;
                    if let Some(poison) = poison {
                        self.latch_state_poison(&mut state, poison);
                    }
                }
                None => {
                    let (next_state, poison) =
                        wait_recovering(&self.state, &self.changed, state, MutexScope::OutputBus);
                    state = next_state;
                    if let Some(poison) = poison {
                        self.latch_state_poison(&mut state, poison);
                    }
                }
            }
        }
    }

    #[cfg(test)]
    pub(super) fn wait_next_timeout(&self, timeout: Duration) -> Option<OutputItem> {
        let deadline = Instant::now() + timeout;
        let mut state = self.lock_state();
        loop {
            let now_instant = Instant::now();
            let now = match self.monotonic_at(now_instant) {
                Ok(now) => now,
                Err(source) => {
                    drop(state);
                    self.latch_clock_failure(OutputOperation::WaitNext, source);
                    return None;
                }
            };
            if let Some(item) = state.core.next_item(now) {
                return Some(item);
            }
            if state.core.lifecycle() == QueueLifecycle::Closed {
                return None;
            }
            if now_instant >= deadline {
                return None;
            }
            let mut wake_at = deadline;
            if let Some(deadline) = state.core.next_deadline(now) {
                let diagnostic_deadline = match self.instant_at(deadline) {
                    Ok(deadline) => deadline,
                    Err(source) => {
                        drop(state);
                        self.latch_clock_failure(OutputOperation::WaitNext, source);
                        return None;
                    }
                };
                if diagnostic_deadline < wake_at {
                    wake_at = diagnostic_deadline;
                }
            }
            let remaining = wake_at.saturating_duration_since(now_instant);
            let (next_state, _, poison) = wait_timeout_recovering(
                &self.state,
                &self.changed,
                state,
                remaining,
                MutexScope::OutputBus,
            );
            state = next_state;
            if let Some(poison) = poison {
                self.latch_state_poison(&mut state, poison);
            }
        }
    }

    #[cfg(test)]
    pub(super) fn lifecycle(&self) -> QueueLifecycle {
        self.lock_state().core.lifecycle()
    }

    pub(super) fn publish_error(&self, category: DiagnosticCategory, message: &str) {
        let bounded = message.chars().take(512).collect::<String>();
        match try_failure_category(&category) {
            Ok(_) => {}
            Err(_unsupported) => {
                match error_packet(category.clone(), &bounded).and_then(|packet| {
                    self.publish_critical_with_operation(packet, OutputOperation::PublishError)
                }) {
                    Ok(()) => self.force_diagnostics(),
                    Err(error) => latch_report_failure(self, category, &bounded, error),
                }
                return;
            }
        }
        let now = match self.monotonic_now() {
            Ok(now) => now,
            Err(source) => {
                let error = OutputError::Clock {
                    operation: OutputOperation::PublishError,
                    source,
                };
                latch_report_failure(self, category, &bounded, error);
                return;
            }
        };
        let packet = match error_packet(category.clone(), &bounded) {
            Ok(packet) => packet,
            Err(error) => {
                latch_report_failure(self, category, &bounded, error);
                return;
            }
        };
        let (failed, diagnostics_changed) = {
            let mut state = self.lock_state();
            let requested_before = state.core.diagnostics_counters().requested;
            match state.core.publish_critical(packet) {
                Ok(()) => {
                    state.core.force_diagnostics(now);
                    let changed = state.core.diagnostics_counters().requested != requested_before;
                    (false, changed)
                }
                Err(source) => {
                    let error = OutputError::Publish {
                        operation: OutputOperation::PublishError,
                        source,
                    };
                    state.latch_failure(OutputFailure::Report {
                        category,
                        message: bounded,
                        reason: error,
                    });
                    (true, false)
                }
            }
        };
        if failed {
            self.changed.notify_all();
            self.wake_session();
        } else if diagnostics_changed {
            self.changed.notify_one();
        }
    }
}

pub(super) fn error_packet(
    category: DiagnosticCategory,
    message: &str,
) -> Result<Vec<u8>, OutputError> {
    capture_protocol_core::encode_session_error(category.as_str(), message).map_err(|source| {
        OutputError::ProtocolEncode {
            packet: OutputPacketKind::SessionError,
            source,
        }
    })
}

pub(super) fn finished_packet(
    total_events: u64,
    elapsed_seconds: f64,
    error: Option<&str>,
) -> Result<Vec<u8>, OutputError> {
    capture_protocol_core::encode_session_finished(total_events, elapsed_seconds, error).map_err(
        |source| OutputError::ProtocolEncode {
            packet: OutputPacketKind::SessionFinished,
            source,
        },
    )
}

pub(super) fn ready_packet(
    info: &NativeDeviceInfo,
    sensor_clock_us: u64,
) -> Result<Vec<u8>, OutputError> {
    capture_protocol_core::encode_session_ready(
        capture_protocol_core::Source::Camera,
        Some(&capture_protocol_core::DeviceDescriptor {
            name: info.name.clone(),
            serial: info.serial.clone(),
            width: info.width,
            height: info.height,
            error: None,
        }),
        sensor_clock_us,
    )
    .map_err(|source| OutputError::ProtocolEncode {
        packet: OutputPacketKind::SessionReady,
        source,
    })
}

pub(super) fn configuration_state_packet(
    state: &configuration::ConfigurationState,
) -> Result<Vec<u8>, OutputError> {
    configuration::encode_configuration_state(state).map_err(|source| {
        OutputError::ConfigurationEncode {
            packet: OutputPacketKind::ConfigurationState,
            source,
        }
    })
}

pub(super) fn device_capabilities_packet(
    capabilities: &configuration::Evk4DeviceCapabilities,
) -> Result<Vec<u8>, OutputError> {
    configuration::encode_device_capabilities(capabilities).map_err(|source| {
        OutputError::ConfigurationEncode {
            packet: OutputPacketKind::DeviceCapabilities,
            source,
        }
    })
}

pub(super) fn sha256_hex(packet: &[u8]) -> String {
    let mut value = String::with_capacity(64);
    for byte in Sha256::digest(packet) {
        value.push_str(&format!("{byte:02x}"));
    }
    value
}

fn latch_report_failure(
    bus: &OutputBus,
    category: DiagnosticCategory,
    message: &str,
    reason: OutputError,
) {
    bus.fail_output(OutputFailure::Report {
        category,
        message: message.chars().take(512).collect(),
        reason,
    });
}

pub(super) fn publish_error(bus: &OutputBus, category: DiagnosticCategory, message: &str) {
    bus.publish_error(category, message);
}

pub(super) fn publish_error_packet(
    bus: &OutputBus,
    category: DiagnosticCategory,
    message: &str,
) -> Result<(), OutputError> {
    let result = error_packet(category.clone(), message).and_then(|packet| {
        bus.publish_critical_with_operation(packet, OutputOperation::PublishError)
    });
    if let Err(error) = &result {
        latch_report_failure(bus, category, message, error.clone());
    }
    result
}

fn configuration_state_error_message(state: &configuration::ConfigurationState) -> &str {
    state
        .error
        .as_deref()
        .unwrap_or("configuration state could not be published")
}

fn publish_configuration_state_encoded(
    bus: &OutputBus,
    state: &configuration::ConfigurationState,
) -> Result<(), OutputError> {
    let packet = configuration_state_packet(state)?;
    bus.publish_critical_with_operation(packet, OutputOperation::PublishConfigurationState)
}

pub(super) fn publish_configuration_state(
    bus: &OutputBus,
    state: &configuration::ConfigurationState,
) -> Result<(), OutputError> {
    let result = publish_configuration_state_encoded(bus, state);
    if let Err(error) = &result {
        latch_report_failure(
            bus,
            DiagnosticCategory::ConfigurationState,
            configuration_state_error_message(state),
            error.clone(),
        );
    }
    result
}

pub(super) fn publish_configuration_state_or_report(
    bus: &OutputBus,
    state: &configuration::ConfigurationState,
) {
    if let Err(error) = publish_configuration_state_encoded(bus, state) {
        latch_report_failure(
            bus,
            DiagnosticCategory::ConfigurationState,
            configuration_state_error_message(state),
            error,
        );
    }
}

pub(super) fn transport_summary_text(
    telemetry: &native_camera::NativeTransportTelemetry,
    budget: native_camera::NativeTransportBudget,
) -> String {
    format!(
        "raw_bytes_received={} raw_bytes_admitted={} raw_bytes_written={} raw_blocks_received={} raw_blocks_admitted={} raw_blocks_written={} transport_overflow_count={} backlog_high_water_blocks={} oldest_queued_block_age_high_water_us={} decoded_batch_wait_total_us={} decoded_batch_wait_high_water_us={} decoded_batches_dropped={} decoded_events_dropped={} decoded_triggers_dropped={} decoded_batch_high_water_batches={} transport_budget_bytes={} ring_slots={} transfer_queue_depth={}",
        telemetry.raw_bytes_received,
        telemetry.raw_bytes_admitted,
        telemetry.raw_bytes_written,
        telemetry.raw_blocks_received,
        telemetry.raw_blocks_admitted,
        telemetry.raw_blocks_written,
        telemetry.transport_overflow_count,
        telemetry.backlog_high_water_blocks,
        telemetry.oldest_queued_block_age_high_water_us,
        telemetry.decoded_batch_wait_total_us,
        telemetry.decoded_batch_wait_high_water_us,
        telemetry.decoded_batches_dropped,
        telemetry.decoded_events_dropped,
        telemetry.decoded_triggers_dropped,
        telemetry.decoded_batch_high_water_batches,
        budget.transport_bytes(),
        budget.ring_slots,
        budget.transfer_queue_depth,
    )
}

pub(super) fn write_output_packet(
    fd: libc::c_int,
    packet: &[u8],
    bus: &OutputBus,
    timeout: Duration,
) -> io::Result<()> {
    fn write_deadline_or_io(bus: &OutputBus, initial: Instant) -> io::Result<Instant> {
        match bus.write_deadline(initial) {
            Ok(deadline) => Ok(deadline),
            Err(source) => Err(io::Error::other(OutputError::Clock {
                operation: OutputOperation::WriteDeadline,
                source,
            })),
        }
    }
    let initial_deadline = Instant::now() + timeout;
    let mut offset = 0;
    while offset < packet.len() {
        let remaining = write_deadline_or_io(bus, initial_deadline)?
            .saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "native protocol output stalled",
            ));
        }
        let remaining_packet = packet.get(offset..).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "native protocol output offset exceeded packet length",
            )
        })?;
        let written = match unix_lifecycle::write_descriptor(fd, remaining_packet) {
            Ok(written) => written,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                let remaining = write_deadline_or_io(bus, initial_deadline)?
                    .saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "native protocol output stalled",
                    ));
                }
                unix_lifecycle::wait_writable(fd, remaining)?;
                continue;
            }
            Err(error) => return Err(error),
        };
        if written == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "native protocol output wrote no bytes",
            ));
        }
        offset = offset.checked_add(written).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "native protocol output offset overflow",
            )
        })?;
    }
    Ok(())
}

pub(super) fn output_writer(
    bus: Arc<OutputBus>,
    stats: Arc<Mutex<StreamStats>>,
    recorder_queue: Arc<RecorderQueue>,
) -> thread::JoinHandle<io::Result<()>> {
    thread::spawn(move || {
        let result: io::Result<()> = (|| {
            unix_lifecycle::set_nonblocking(
                libc::STDOUT_FILENO,
                unix_lifecycle::NonBlocking::Enabled,
            )?;
            while let Some(item) = bus.wait_next() {
                let packet = match item {
                    OutputItem::Packet(packet) => packet,
                    OutputItem::Diagnostics(ticket) => {
                        let (packet, poison) = {
                            let (snapshot, poison) = super::state::lock_stream_stats_observable(
                                &stats,
                                MutexScope::EntryStats,
                            );
                            let (generation, sequence) = bus.next_diagnostic_tag();
                            let packet = diagnostics_packet(
                                &snapshot,
                                recorder_queue.pending_bytes(),
                                generation,
                                sequence,
                            )
                            .map_err(io::Error::other)?;
                            (packet, poison)
                        };
                        if let Some(poison) = poison {
                            super::state::publish_lock_poison(&bus, &poison);
                        }
                        bus.complete_diagnostics(ticket);
                        packet
                    }
                };
                capture_protocol_core::validate_packet_size(&packet).map_err(|error| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("worker attempted to write an invalid protocol packet: {error}"),
                    )
                })?;
                write_output_packet(
                    libc::STDOUT_FILENO,
                    &packet,
                    &bus,
                    super::OUTPUT_STALL_TIMEOUT,
                )?;
            }
            Ok(())
        })();
        if let Err(error) = &result {
            bus.fail_output(OutputFailure::Write {
                detail: error.to_string(),
            });
        }
        result
    })
}

pub(super) fn diagnostics_packet(
    stats: &StreamStats,
    recording_queue_bytes: usize,
    session_generation: u64,
    diagnostic_sequence: u64,
) -> Result<Vec<u8>, OutputError> {
    let display_adjustment = stats
        .preview
        .display_policy
        .zip(stats.preview.applied_settings.as_ref())
        .map(|(applied, settings)| applied.diagnostic_report(settings));
    let representative_window = representative_window_report(&stats.acquisition.rate_window);
    let queue_bytes =
        u64::try_from(stats.visualization.queue_bytes).map_err(|source| {
            OutputError::DiagnosticsQueueBytesOverflow { source }
        })?;
    capture_protocol_core::encode_diagnostics(&capture_protocol_core::DiagnosticsReport {
        session_generation,
        diagnostic_sequence,
        acquisition: capture_protocol_core::AcquisitionReport {
            sensor_clock_us: stats.acquisition.sensor_clock_us,
            total_events: stats.acquisition.total_events,
            positive_events: stats.acquisition.positive_events,
            negative_events: stats.acquisition.negative_events,
            total_rate_hz: stats.acquisition.total_rate_hz,
            positive_rate_hz: stats.acquisition.positive_rate_hz,
            negative_rate_hz: stats.acquisition.negative_rate_hz,
            backlog: stats.acquisition.backlog,
            dropped_packets: stats.acquisition.dropped_packets,
            dropped_packets_available: stats.acquisition.dropped_packets_available,
            delivery_latency_ms: stats.acquisition.delivery_latency_ms,
            driver_status_available: stats.acquisition.driver_status_available,
            representative_window,
        },
        recording: recording_report(stats, recording_queue_bytes),
        preview: capture_protocol_core::PreviewReport {
            sequence: stats.preview.sequence,
            fps: stats.preview.fps,
            accumulation_ms: stats.preview.accumulation_ms,
            paused: stats.preview.paused,
            skipped_batches: stats.preview.skipped_batches,
            processing_ms: stats.preview.processing_ms,
            display_adjustment,
        },
        visualization: capture_protocol_core::VisualizationReport {
            phase: stats.visualization.phase,
            sampled_events: stats.visualization.sampled_events,
            skipped_batches: stats.visualization.skipped_batches,
            queue_bytes,
            error: stats.visualization.error.clone(),
        },
        piezo: capture_protocol_core::PiezoReport {
            phase: stats.piezo.phase,
            port: stats.piezo.port.clone(),
            message: stats.piezo.message.clone(),
            samples_received: stats.piezo.samples_received,
        },
    })
    .map_err(|source| OutputError::ProtocolEncode {
        packet: OutputPacketKind::Diagnostics,
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publish_error_on_closed_output_latches_fail_closed_report() {
        let bus = OutputBus::default();
        bus.close();
        publish_error(&bus, DiagnosticCategory::RecordingStop, "stop failed");
        let failure = bus.output_failure().expect("typed output failure");
        match &failure {
            OutputFailure::Report {
                category,
                message,
                reason,
            } => {
                assert_eq!(category, &DiagnosticCategory::RecordingStop);
                assert_eq!(category.as_str(), "recording_stop");
                assert_eq!(message, "stop failed");
                assert!(reason.to_string().contains("closed"), "{reason}");
            }
            other => panic!("unexpected output failure {other:?}"),
        }
        let error = bus.output_error().expect("operator-visible output error");
        assert!(error.contains("recording_stop"), "{error}");
        assert!(error.contains("stop failed"), "{error}");
        assert_eq!(bus.lifecycle(), QueueLifecycle::Closed);
        let error = bus
            .publish_critical(vec![1, 2, 3, 4, 5, 6, 7, 8])
            .expect_err("closed output rejected packet");
        assert!(error.to_string().contains("closed"), "{error}");
    }

    #[test]
    fn publish_error_on_saturated_output_fails_closed_and_preserves_first_cause() {
        let bus = OutputBus::default();
        for _ in 0..crate::OUTPUT_CONTROL_LIMIT {
            bus.publish_critical(vec![1]).unwrap();
        }
        publish_error(&bus, DiagnosticCategory::Visualization, "rerun stopped");
        let failure = bus.output_failure().expect("typed output failure");
        match &failure {
            OutputFailure::Report {
                category,
                message,
                reason,
            } => {
                assert_eq!(category, &DiagnosticCategory::Visualization);
                assert_eq!(message, "rerun stopped");
                assert!(reason.to_string().contains("queue is full"), "{reason}");
            }
            other => panic!("unexpected output failure {other:?}"),
        }
        assert_eq!(bus.lifecycle(), QueueLifecycle::Closed);
        publish_error(&bus, DiagnosticCategory::RecordingStop, "later failure");
        assert_eq!(bus.output_failure(), Some(failure));
    }

    #[test]
    fn broken_output_write_failure_stays_latched_when_reporting_fails() {
        let bus = OutputBus::default();
        bus.fail_output(OutputFailure::Write {
            detail: "broken pipe".into(),
        });
        publish_error(&bus, DiagnosticCategory::RecordingStop, "stop failed");
        let failure = bus.output_failure().expect("typed output failure");
        assert_eq!(
            failure,
            OutputFailure::Write {
                detail: "broken pipe".into()
            }
        );
        let error = bus.output_error().expect("operator-visible output error");
        assert!(error.contains("broken pipe"), "{error}");
        assert_eq!(bus.lifecycle(), QueueLifecycle::Closed);
    }

    #[test]
    fn output_bus_adapter_wakes_waiters_and_preserves_ordering() {
        let bus = OutputBus::default();
        bus.publish_critical(vec![1]).unwrap();
        bus.publish_frame(vec![2]);
        bus.publish_piezo(vec![3]);
        assert!(matches!(
            bus.wait_next_timeout(Duration::ZERO),
            Some(OutputItem::Packet(packet)) if packet == vec![1]
        ));
        assert!(matches!(
            bus.wait_next_timeout(Duration::ZERO),
            Some(OutputItem::Packet(packet)) if packet == vec![2]
        ));
        assert!(matches!(
            bus.wait_next_timeout(Duration::ZERO),
            Some(OutputItem::Packet(packet)) if packet == vec![3]
        ));
    }

    fn invalid_configuration_state() -> configuration::ConfigurationState {
        let sensor = configuration::DeviceSensorConfiguration {
            x_mask: vec![0],
            ..Default::default()
        };
        configuration::ConfigurationState {
            session_generation: 1,
            request_id: 1,
            requested: sensor.clone(),
            current: Some(sensor.clone()),
            current_origin: crate::wire::ValueOrigin::ApplicationShadow,
            applied: Some(sensor),
            applied_origin: crate::wire::ValueOrigin::ApplicationShadow,
            apply_status: crate::wire::ApplyStatus::AppliedUnverified,
            readback_mode: crate::wire::ReadbackMode::Unavailable,
            acknowledged_request_id: 1,
            transport: crate::native_configuration::native_transport_options(),
            visualization: configuration::VisualizationSettings::default(),
            recording: configuration::RecordingState {
                phase: crate::wire::RecordingPhase::Idle,
                output_path: None,
                session_generation: 1,
                sensor_configuration_policy:
                    crate::wire::SensorConfigurationPolicy::FreezeDuringRecording,
            },
            error: None,
        }
    }

    fn protocol_encoding_source(
        error: &OutputError,
    ) -> Option<&capture_protocol_core::ProtocolError> {
        match std::error::Error::source(error) {
            Some(source) => source.downcast_ref::<capture_protocol_core::ProtocolError>(),
            None => None,
        }
    }

    fn configuration_encoding_source(
        error: &OutputError,
    ) -> Option<&configuration::ConfigurationError> {
        match std::error::Error::source(error) {
            Some(source) => source.downcast_ref::<configuration::ConfigurationError>(),
            None => None,
        }
    }

    #[test]
    fn protocol_packet_encode_errors_preserve_packet_context_and_protocol_source(
    ) -> Result<(), Box<dyn Error>> {
        let oversized = "x".repeat(capture_protocol_core::MAX_ENVELOPE_BYTES + 1024);
        let error = match error_packet(DiagnosticCategory::RecordingStop, &oversized) {
            Ok(_) => {
                return Err(
                    io::Error::other("oversized error packet unexpectedly encoded").into(),
                );
            }
            Err(error) => error,
        };
        match &error {
            OutputError::ProtocolEncode {
                packet: OutputPacketKind::SessionError,
                source: capture_protocol_core::ProtocolError::TooLarge,
            } => {}
            other => {
                return Err(io::Error::other(format!("unexpected error {other:?}")).into());
            }
        }
        assert_eq!(
            protocol_encoding_source(&error),
            Some(&capture_protocol_core::ProtocolError::TooLarge)
        );
        let message = error.to_string();
        assert!(message.contains("session error"), "{message}");
        assert!(message.contains("4 MiB"), "{message}");
        let finished = match finished_packet(0, 0.0, Some(oversized.as_str())) {
            Ok(_) => {
                return Err(
                    io::Error::other("oversized finished packet unexpectedly encoded").into(),
                );
            }
            Err(error) => error,
        };
        assert!(matches!(
            finished,
            OutputError::ProtocolEncode {
                packet: OutputPacketKind::SessionFinished,
                source: capture_protocol_core::ProtocolError::TooLarge,
            }
        ));
        Ok(())
    }

    #[test]
    fn configuration_encode_errors_preserve_configuration_source_and_context(
    ) -> Result<(), Box<dyn Error>> {
        let state = invalid_configuration_state();
        let error = match configuration_state_packet(&state) {
            Ok(_) => {
                return Err(
                    io::Error::other("invalid configuration state unexpectedly encoded").into(),
                );
            }
            Err(error) => error,
        };
        match &error {
            OutputError::ConfigurationEncode {
                packet: OutputPacketKind::ConfigurationState,
                source: configuration::ConfigurationError::InvalidMaskLength("x_mask"),
            } => {}
            other => {
                return Err(io::Error::other(format!("unexpected error {other:?}")).into());
            }
        }
        assert_eq!(
            configuration_encoding_source(&error),
            Some(&configuration::ConfigurationError::InvalidMaskLength("x_mask"))
        );
        assert!(error.to_string().contains("configuration state output packet"));

        let mut capabilities = match crate::native_configuration::evk4_capabilities() {
            Ok(capabilities) => capabilities,
            Err(error) => {
                return Err(
                    io::Error::other(format!("EVK4 capabilities unavailable: {error}")).into(),
                );
            }
        };
        capabilities.driver_name = "unexpected-driver".into();
        let capabilities_error = match device_capabilities_packet(&capabilities) {
            Ok(_) => {
                return Err(io::Error::other("invalid capabilities unexpectedly encoded").into());
            }
            Err(error) => error,
        };
        match &capabilities_error {
            OutputError::ConfigurationEncode {
                packet: OutputPacketKind::DeviceCapabilities,
                source: configuration::ConfigurationError::InvalidField(_),
            } => {}
            other => {
                return Err(io::Error::other(format!("unexpected error {other:?}")).into());
            }
        }
        assert!(std::error::Error::source(&capabilities_error).is_some());
        Ok(())
    }

    #[test]
    fn publish_configuration_state_encode_failure_latches_typed_report(
    ) -> Result<(), Box<dyn Error>> {
        let bus = OutputBus::default();
        let state = invalid_configuration_state();
        let error = match publish_configuration_state(&bus, &state) {
            Ok(()) => {
                return Err(
                    io::Error::other("invalid configuration state was published").into(),
                );
            }
            Err(error) => error,
        };
        assert!(matches!(
            &error,
            OutputError::ConfigurationEncode {
                packet: OutputPacketKind::ConfigurationState,
                source: configuration::ConfigurationError::InvalidMaskLength("x_mask"),
            }
        ));
        match bus.output_failure() {
            Some(OutputFailure::Report {
                category,
                message,
                reason,
            }) => {
                assert_eq!(category, DiagnosticCategory::ConfigurationState);
                assert_eq!(message, "configuration state could not be published");
                assert_eq!(reason, error);
                assert_eq!(
                    configuration_encoding_source(&reason),
                    Some(&configuration::ConfigurationError::InvalidMaskLength("x_mask"))
                );
            }
            other => {
                return Err(
                    io::Error::other(format!("unexpected output failure {other:?}")).into(),
                );
            }
        }
        assert_eq!(bus.lifecycle(), QueueLifecycle::Closed);
        let output_error = match bus.output_error() {
            Some(error) => error,
            None => {
                return Err(
                    io::Error::other("latched output failure was not visible").into(),
                );
            }
        };
        assert!(
            output_error.contains("configuration_state"),
            "{output_error}"
        );
        assert!(
            output_error.contains("configuration state output packet"),
            "{output_error}"
        );
        Ok(())
    }

    #[test]
    fn unsupported_failure_category_returns_typed_error_and_latches_original_category(
    ) -> Result<(), Box<dyn Error>> {
        let bus = OutputBus::default();
        let category = DiagnosticCategory::Other("future_failure".into());
        let error = match bus.publish_recording_failure(category.clone(), "future failure") {
            Ok(()) => {
                return Err(io::Error::other("unsupported category was accepted").into());
            }
            Err(error) => error,
        };
        match &error {
            OutputError::UnsupportedCategory { operation, source } => {
                assert_eq!(*operation, OutputOperation::PublishRecordingFailure);
                assert_eq!(source.category(), &category);
            }
            other => {
                return Err(io::Error::other(format!("unexpected error {other:?}")).into());
            }
        }
        match std::error::Error::source(&error) {
            Some(source) => match source.downcast_ref::<UnsupportedOutputCategory>() {
                Some(source) => assert_eq!(source.category(), &category),
                None => {
                    return Err(io::Error::other(
                        "unsupported category source had an unexpected type",
                    )
                    .into());
                }
            },
            None => {
                return Err(
                    io::Error::other("unsupported category error lost its source").into(),
                );
            }
        }
        match bus.output_failure() {
            Some(OutputFailure::Report {
                category: reported,
                message,
                reason,
            }) => {
                assert_eq!(reported, category);
                assert_eq!(message, "future failure");
                assert_eq!(reason, error);
            }
            other => {
                return Err(
                    io::Error::other(format!("unexpected output failure {other:?}")).into(),
                );
            }
        }
        assert_eq!(bus.lifecycle(), QueueLifecycle::Closed);
        match bus.lock_state().core.output_failure().cloned() {
            Some(native_acquisition::OutputFailure::Write { detail }) => {
                assert!(detail.contains("future_failure"), "{detail}");
                assert!(
                    detail.contains("has no core failure category"),
                    "{detail}"
                );
            }
            other => {
                return Err(io::Error::other(format!(
                    "unexpected core output failure {other:?}"
                ))
                .into());
            }
        }
        let known_other = DiagnosticCategory::Other("recording_stop".into());
        assert_eq!(
            try_failure_category(&known_other),
            Ok(native_acquisition::FailureCategory::RecordingStop)
        );
        assert!(try_failure_category(&DiagnosticCategory::CameraWorker).is_err());

        let routed_bus = OutputBus::default();
        routed_bus.publish_error(
            DiagnosticCategory::Other("future_failure".into()),
            "routed",
        );
        let packet = match routed_bus.wait_next_timeout(Duration::ZERO) {
            Some(OutputItem::Packet(packet)) => packet,
            _ => {
                return Err(io::Error::other(
                    "unknown category error packet was not published",
                )
                .into());
            }
        };
        let envelope = crate::wire::size_prefixed_root_as_envelope(&packet)?;
        let routed = match envelope.payload_as_session_error() {
            Some(error) => error,
            None => {
                return Err(io::Error::other("published packet was not a session error").into());
            }
        };
        assert_eq!(routed.category(), Some("future_failure"));
        assert_eq!(routed.message(), Some("routed"));
        assert_eq!(routed_bus.output_failure(), None);
        Ok(())
    }

    #[test]
    fn recording_failure_publish_closed_latches_typed_report(
    ) -> Result<(), Box<dyn Error>> {
        let bus = OutputBus::default();
        bus.close();
        let error = match bus.publish_recording_failure(DiagnosticCategory::RecordingStop, "stop")
        {
            Ok(()) => {
                return Err(io::Error::other("closed output accepted recording failure").into());
            }
            Err(error) => error,
        };
        match &error {
            OutputError::Publish { operation, source } => {
                assert_eq!(*operation, OutputOperation::PublishRecordingFailure);
                assert_eq!(source, &native_acquisition::OutputPublishError::Closed);
            }
            other => {
                return Err(io::Error::other(format!("unexpected error {other:?}")).into());
            }
        }
        match bus.output_failure() {
            Some(OutputFailure::Report {
                category,
                message,
                reason,
            }) => {
                assert_eq!(category, DiagnosticCategory::RecordingStop);
                assert_eq!(message, "stop");
                assert_eq!(reason, error);
            }
            other => {
                return Err(
                    io::Error::other(format!("unexpected output failure {other:?}")).into(),
                );
            }
        }
        assert_eq!(bus.lifecycle(), QueueLifecycle::Closed);
        Ok(())
    }

    #[test]
    fn clock_boundary_failures_are_typed_and_latch_without_silent_fallback(
    ) -> Result<(), Box<dyn Error>> {
        let earlier = Instant::now();
        let later = earlier + Duration::from_secs(60);
        assert!(matches!(
            monotonic_nanoseconds(later, earlier),
            Err(OutputClockError::BeforeOrigin)
        ));
        let overflow = match duration_nanoseconds(Duration::from_secs(u64::MAX)) {
            Ok(_) => {
                return Err(
                    io::Error::other("oversized duration fit in u64 nanoseconds").into(),
                );
            }
            Err(error) => error,
        };
        assert!(matches!(
            &overflow,
            OutputClockError::NanosecondsOverflow { .. }
        ));
        assert!(std::error::Error::source(&overflow).is_some());
        let instant_marker = OutputClockError::InstantOverflow;
        assert!(instant_marker.to_string().contains("Instant"));
        assert!(std::error::Error::source(&instant_marker).is_none());
        assert_eq!(
            duration_nanoseconds(Duration::from_nanos(u64::MAX)),
            Ok(u64::MAX)
        );
        assert_eq!(instant_after_mono(earlier, MonoTime::ZERO), Ok(earlier));

        let bus = OutputBus {
            origin: later,
            ..OutputBus::default()
        };
        bus.request_diagnostics();
        match bus.output_failure() {
            Some(OutputFailure::Operation { source }) => match source {
                OutputError::Clock { operation, source } => {
                    assert_eq!(operation, OutputOperation::RequestDiagnostics);
                    assert_eq!(source, OutputClockError::BeforeOrigin);
                }
                other => {
                    return Err(io::Error::other(format!(
                        "unexpected clock operation error {other:?}"
                    ))
                    .into());
                }
            },
            other => {
                return Err(
                    io::Error::other(format!("unexpected output failure {other:?}")).into(),
                );
            }
        }
        assert_eq!(bus.lifecycle(), QueueLifecycle::Closed);
        assert!(bus.wait_next().is_none());

        let terminal_bus = OutputBus {
            origin: later,
            ..OutputBus::default()
        };
        let terminal_error = match terminal_bus.publish_terminal(vec![1]) {
            Ok(()) => {
                return Err(io::Error::other("terminal packet bypassed clock failure").into());
            }
            Err(error) => error,
        };
        match &terminal_error {
            OutputError::Clock { operation, source } => {
                assert_eq!(*operation, OutputOperation::PublishTerminal);
                assert_eq!(source, &OutputClockError::BeforeOrigin);
            }
            other => {
                return Err(io::Error::other(format!("unexpected error {other:?}")).into());
            }
        }
        assert_eq!(
            terminal_bus.output_failure(),
            Some(OutputFailure::Operation {
                source: terminal_error,
            })
        );
        let mut coalescer = DiagnosticsCoalescer {
            core: native_acquisition::DiagnosticsCoalescerCore::new(),
            origin: later,
        };
        match coalescer.request(earlier, DiagnosticsPriority::Coalesced) {
            Err(OutputClockError::BeforeOrigin) => {}
            other => {
                return Err(io::Error::other(format!(
                    "unexpected coalescer clock result {other:?}"
                ))
                .into());
            }
        }
        Ok(())
    }

    #[test]
    fn publish_critical_failure_latches_typed_operation_and_preserves_first_cause(
    ) -> Result<(), Box<dyn Error>> {
        let bus = OutputBus::default();
        for _ in 0..crate::OUTPUT_CONTROL_LIMIT {
            bus.publish_critical(vec![1])?;
        }
        let error = match bus.publish_critical(vec![2]) {
            Ok(()) => {
                return Err(
                    io::Error::other("saturated output accepted critical packet").into(),
                );
            }
            Err(error) => error,
        };
        match &error {
            OutputError::Publish { operation, source } => {
                assert_eq!(*operation, OutputOperation::PublishCritical);
                assert_eq!(
                    source,
                    &native_acquisition::OutputPublishError::ControlQueueFull
                );
            }
            other => {
                return Err(io::Error::other(format!("unexpected error {other:?}")).into());
            }
        }
        assert!(std::error::Error::source(&error).is_some());
        assert_eq!(
            bus.output_failure(),
            Some(OutputFailure::Operation {
                source: error.clone(),
            })
        );
        assert_eq!(bus.lifecycle(), QueueLifecycle::Closed);
        let terminal_error = match bus.publish_terminal(vec![3]) {
            Ok(()) => {
                return Err(io::Error::other("latched output accepted terminal packet").into());
            }
            Err(error) => error,
        };
        assert!(matches!(
            &terminal_error,
            OutputError::Publish {
                operation: OutputOperation::PublishTerminal,
                source: native_acquisition::OutputPublishError::Closed,
            }
        ));
        assert_eq!(
            bus.output_failure(),
            Some(OutputFailure::Operation {
                source: error.clone(),
            })
        );
        let visible = match bus.output_error() {
            Some(error) => error,
            None => {
                return Err(
                    io::Error::other("latched output failure was not visible").into(),
                );
            }
        };
        assert!(visible.contains("queue is full"), "{visible}");
        assert!(visible.contains("publish critical packet"), "{visible}");
        Ok(())
    }
}
