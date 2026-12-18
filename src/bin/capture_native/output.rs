use std::{
    io,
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
};
use native_stream_types::NativeDeviceInfo;
use sha2::{Digest, Sha256};

use super::{
    mutex_poison::{MutexPoison, MutexScope, lock_recovering, wait_recovering, wait_timeout_recovering},
    rate_window::representative_window_report,
    recorder_queue::RecorderQueue,
    state::{StreamStats, recording_report},
    unix_lifecycle,
};

fn failure_category(category: &DiagnosticCategory) -> Option<FailureCategory> {
    Some(match category {
        DiagnosticCategory::CameraUnavailable => FailureCategory::CameraUnavailable,
        DiagnosticCategory::CameraBusy => FailureCategory::CameraBusy,
        DiagnosticCategory::CameraPermission => FailureCategory::CameraPermission,
        DiagnosticCategory::CameraRead => FailureCategory::CameraRead,
        DiagnosticCategory::CameraDecode => FailureCategory::CameraDecode,
        DiagnosticCategory::CameraConfiguration => FailureCategory::CameraConfiguration,
        DiagnosticCategory::CameraUnsupported => FailureCategory::CameraUnsupported,
        DiagnosticCategory::CameraOpen => FailureCategory::CameraOpen,
        DiagnosticCategory::CameraReopen => FailureCategory::CameraReopen,
        DiagnosticCategory::RecordingStart => FailureCategory::RecordingStart,
        DiagnosticCategory::RecordingStop => FailureCategory::RecordingStop,
        DiagnosticCategory::RecordingSubmit => FailureCategory::RecordingSubmit,
        DiagnosticCategory::RecordingFinish => FailureCategory::RecordingFinish,
        DiagnosticCategory::RecordingOverflow => FailureCategory::RecordingOverflow,
        DiagnosticCategory::RecordingAbort => FailureCategory::RecordingAbort,
        DiagnosticCategory::RecordingRawFinalize => FailureCategory::RecordingRawFinalize,
        DiagnosticCategory::RecordingDerivedOutput => FailureCategory::RecordingDerivedOutput,
        DiagnosticCategory::RecordingDerivedStop => FailureCategory::RecordingDerivedStop,
        DiagnosticCategory::Piezo => FailureCategory::Piezo,
        DiagnosticCategory::PiezoReconnect => FailureCategory::PiezoReconnect,
        DiagnosticCategory::PiezoSpool => FailureCategory::PiezoSpool,
        DiagnosticCategory::PreviewInit => FailureCategory::PreviewInit,
        DiagnosticCategory::PreviewSettings => FailureCategory::PreviewSettings,
        DiagnosticCategory::PreviewUpdate => FailureCategory::PreviewUpdate,
        DiagnosticCategory::PreviewFrame => FailureCategory::PreviewFrame,
        DiagnosticCategory::Visualization => FailureCategory::Visualization,
        DiagnosticCategory::HotPixel => FailureCategory::HotPixel,
        DiagnosticCategory::HotPixelProfile => FailureCategory::HotPixelProfile,
        DiagnosticCategory::ConfigurationUnavailable => FailureCategory::ConfigurationUnavailable,
        DiagnosticCategory::ConfigurationStale => FailureCategory::ConfigurationStale,
        DiagnosticCategory::ConfigurationSubmission => FailureCategory::ConfigurationSubmission,
        DiagnosticCategory::ConfigurationOrphanCompletion => {
            FailureCategory::ConfigurationOrphanCompletion
        }
        DiagnosticCategory::ConfigurationStaleCompletion => {
            FailureCategory::ConfigurationStaleCompletion
        }
        DiagnosticCategory::ConfigurationState => FailureCategory::ConfigurationState,
        DiagnosticCategory::UnsupportedControl => FailureCategory::UnsupportedControl,
        DiagnosticCategory::Control => FailureCategory::Control,
        DiagnosticCategory::Acquisition => FailureCategory::Acquisition,
        DiagnosticCategory::NativeWorker => FailureCategory::NativeWorker,
        DiagnosticCategory::Other(value) => FailureCategory::parse_wire(value)?,
        _ => return None,
    })
}

fn failure_category_or_native_worker(category: &DiagnosticCategory) -> FailureCategory {
    failure_category(category).unwrap_or(FailureCategory::NativeWorker)
}

fn diagnostic_category(category: FailureCategory) -> DiagnosticCategory {
    DiagnosticCategory::from_wire(category.as_str())
}

impl From<OutputFailure> for CoreOutputFailure {
    fn from(failure: OutputFailure) -> Self {
        match failure {
            OutputFailure::Write { detail } => Self::Write { detail },
            OutputFailure::Report {
                category,
                message,
                reason,
            } => Self::Report {
                category: failure_category_or_native_worker(&category),
                message,
                reason,
            },
        }
    }
}

impl From<CoreOutputFailure> for OutputFailure {
    fn from(failure: CoreOutputFailure) -> Self {
        match failure {
            CoreOutputFailure::Write { detail } => Self::Write { detail },
            CoreOutputFailure::Report {
                category,
                message,
                reason,
            } => Self::Report {
                category: diagnostic_category(category),
                message,
                reason,
            },
        }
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
    fn monotonic_at(&self, now: Instant) -> MonoTime {
        let nanos = now
            .checked_duration_since(self.origin)
            .map(|duration| u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX))
            .unwrap_or(0);
        MonoTime::from_nanoseconds(nanos)
    }

    pub(super) fn request(&mut self, now: Instant, priority: DiagnosticsPriority) {
        self.core.request(self.monotonic_at(now), priority);
    }

    pub(super) fn take(&mut self, now: Instant) -> Option<DiagnosticsTicket> {
        self.core.take(self.monotonic_at(now))
    }

    pub(super) fn complete(&mut self, now: Instant, ticket: DiagnosticsTicket) {
        self.core.complete(self.monotonic_at(now), ticket);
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
    Report {
        category: DiagnosticCategory,
        message: String,
        reason: String,
    },
}

impl OutputFailure {
    pub(super) fn message(&self) -> String {
        match self {
            Self::Write { detail } => format!("native protocol output failed: {detail}"),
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
        state.core.fail_output(CoreOutputFailure::Write {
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

    fn monotonic_at(&self, now: Instant) -> MonoTime {
        let nanos = now
            .checked_duration_since(self.origin)
            .map(|duration| u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX))
            .unwrap_or(0);
        MonoTime::from_nanoseconds(nanos)
    }

    fn monotonic_now(&self) -> MonoTime {
        self.monotonic_at(Instant::now())
    }

    fn instant_at(&self, time: MonoTime) -> Instant {
        self.origin
            .checked_add(Duration::from_nanos(time.nanoseconds()))
            .unwrap_or(self.origin)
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
            state.core.fail_output(failure.into());
        }
        self.changed.notify_all();
        self.wake_session();
    }

    pub(super) fn output_failure(&self) -> Option<OutputFailure> {
        self.lock_state()
            .core
            .output_failure()
            .cloned()
            .map(OutputFailure::from)
    }

    pub(super) fn output_error(&self) -> Option<String> {
        self.output_failure().map(|failure| failure.message())
    }

    fn write_deadline(&self, initial: Instant) -> Instant {
        let state = self.lock_state();
        let initial_mono = self.monotonic_at(initial);
        let deadline = state.core.write_deadline(initial_mono);
        if deadline == initial_mono {
            initial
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
    ) -> Result<(), String> {
        let now = self.monotonic_now();
        let (result, changed) = {
            let mut state = self.lock_state();
            let requested_before = state.core.diagnostics_counters().requested;
            let result = state.core.publish_recording_failure(
                failure_category_or_native_worker(&category),
                message,
                now,
            );
            let changed = state.core.diagnostics_counters().requested != requested_before;
            (result, changed)
        };
        if result.is_ok() && changed {
            self.changed.notify_one();
        }
        result.map_err(|error| error.to_string())
    }

    pub(super) fn publish_critical(&self, packet: Vec<u8>) -> Result<(), String> {
        let result = { self.lock_state().core.publish_critical(packet) };
        match result {
            Ok(()) => {
                self.changed.notify_one();
                Ok(())
            }
            Err(error) => Err(error.to_string()),
        }
    }

    pub(super) fn publish_terminal(&self, packet: Vec<u8>) -> Result<(), String> {
        let now = self.monotonic_now();
        let result = { self.lock_state().core.publish_terminal(packet, now) };
        match result {
            Ok(()) => {
                self.changed.notify_all();
                Ok(())
            }
            Err(error) => Err(error.to_string()),
        }
    }

    pub(super) fn request_diagnostics(&self) {
        self.request_diagnostics_with(DiagnosticsPriority::Coalesced);
    }

    pub(super) fn force_diagnostics(&self) {
        self.request_diagnostics_with(DiagnosticsPriority::Forced);
    }

    fn request_diagnostics_with(&self, priority: DiagnosticsPriority) {
        let now = self.monotonic_now();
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
        let now = self.monotonic_now();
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
        let now = self.monotonic_now();
        {
            let mut state = self.lock_state();
            state.core.close(now);
        }
        self.changed.notify_all();
    }

    pub(super) fn wait_next(&self) -> Option<OutputItem> {
        let mut state = self.lock_state();
        loop {
            let now = self.monotonic_now();
            if let Some(item) = state.core.next_item(now) {
                return Some(item);
            }
            if state.core.lifecycle() == QueueLifecycle::Closed {
                return None;
            }
            let deadline = state.core.next_deadline(now);
            match deadline {
                Some(deadline) => {
                    let timeout = self
                        .instant_at(deadline)
                        .saturating_duration_since(Instant::now());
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
                    let (next_state, poison) = wait_recovering(
                        &self.state,
                        &self.changed,
                        state,
                        MutexScope::OutputBus,
                    );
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
            let now = self.monotonic_at(now_instant);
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
                let diagnostic_deadline = self.instant_at(deadline);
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
        let Some(core_category) = failure_category(&category) else {
            match error_packet(category.clone(), &bounded)
                .and_then(|packet| self.publish_critical(packet))
            {
                Ok(()) => self.force_diagnostics(),
                Err(reason) => latch_report_failure(self, category, &bounded, reason),
            }
            return;
        };
        let now = self.monotonic_now();
        let (failed, diagnostics_changed) = {
            let mut state = self.lock_state();
            let requested_before = state.core.diagnostics_counters().requested;
            state.core.publish_error(core_category, &bounded, now);
            let failed = state.core.output_failure().is_some();
            let diagnostics_changed =
                state.core.diagnostics_counters().requested != requested_before;
            (failed, diagnostics_changed)
        };
        if failed {
            self.changed.notify_all();
            self.wake_session();
        } else if diagnostics_changed {
            self.changed.notify_one();
        }
    }
}

pub(super) fn error_packet(category: DiagnosticCategory, message: &str) -> Result<Vec<u8>, String> {
    capture_protocol_core::encode_session_error(category.as_str(), message)
        .map_err(|error| error.to_string())
}

pub(super) fn finished_packet(
    total_events: u64,
    elapsed_seconds: f64,
    error: Option<&str>,
) -> Result<Vec<u8>, String> {
    capture_protocol_core::encode_session_finished(total_events, elapsed_seconds, error)
        .map_err(|error| error.to_string())
}

pub(super) fn ready_packet(
    info: &NativeDeviceInfo,
    sensor_clock_us: u64,
) -> Result<Vec<u8>, String> {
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
    .map_err(|error| error.to_string())
}

pub(super) fn configuration_state_packet(
    state: &configuration::ConfigurationState,
) -> Result<Vec<u8>, String> {
    configuration::encode_configuration_state(state).map_err(|error| error.to_string())
}

pub(super) fn device_capabilities_packet(
    capabilities: &configuration::Evk4DeviceCapabilities,
) -> Result<Vec<u8>, String> {
    configuration::encode_device_capabilities(capabilities).map_err(|error| error.to_string())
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
    reason: String,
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

pub(super) fn publish_configuration_state(
    bus: &OutputBus,
    state: &configuration::ConfigurationState,
) -> Result<(), String> {
    bus.publish_critical(configuration_state_packet(state)?)
}

pub(super) fn publish_configuration_state_or_report(
    bus: &OutputBus,
    state: &configuration::ConfigurationState,
) {
    let message = state
        .error
        .as_deref()
        .unwrap_or("configuration state could not be published");
    if let Err(reason) =
        configuration_state_packet(state).and_then(|packet| bus.publish_critical(packet))
    {
        latch_report_failure(bus, DiagnosticCategory::ConfigurationState, message, reason);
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
    let initial_deadline = Instant::now() + timeout;
    let mut offset = 0;
    while offset < packet.len() {
        let remaining = bus
            .write_deadline(initial_deadline)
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
                let remaining = bus
                    .write_deadline(initial_deadline)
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
) -> Result<Vec<u8>, String> {
    let display_adjustment = stats
        .preview
        .display_policy
        .zip(stats.preview.applied_settings.as_ref())
        .map(|(applied, settings)| applied.diagnostic_report(settings));
    let representative_window = representative_window_report(&stats.acquisition.rate_window);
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
            queue_bytes: u64::try_from(stats.visualization.queue_bytes).unwrap_or(u64::MAX),
            error: stats.visualization.error.clone(),
        },
        piezo: capture_protocol_core::PiezoReport {
            phase: stats.piezo.phase,
            port: stats.piezo.port.clone(),
            message: stats.piezo.message.clone(),
            samples_received: stats.piezo.samples_received,
        },
    })
    .map_err(|error| error.to_string())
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
                assert!(reason.contains("closed"), "{reason}");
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
        assert!(error.contains("closed"), "{error}");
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
                assert!(reason.contains("queue is full"), "{reason}");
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
}
