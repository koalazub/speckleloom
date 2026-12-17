use std::{
    collections::VecDeque,
    io,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use crate::diagnostic_category::DiagnosticCategory;
use capture_protocol_core::configuration;
use native_stream_types::{NativeDeviceInfo, NativePreviewFrame};
use sha2::{Digest, Sha256};

use super::{
    rate_window::representative_window_report,
    recorder_queue::RecorderQueue,
    state::{StreamStats, recording_report},
    unix_lifecycle,
};

pub(super) enum OutputItem {
    Packet(Vec<u8>),
    Diagnostics(DiagnosticsTicket),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DiagnosticsPriority {
    Coalesced,
    Forced,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct DiagnosticsCounters {
    pub(super) requested: u64,
    pub(super) published: u64,
    pub(super) coalesced: u64,
    pub(super) forced: u64,
}

impl DiagnosticsCounters {
    pub(super) fn render(&self) -> String {
        format!(
            "diagnostics_requested={} diagnostics_published={} diagnostics_coalesced={} diagnostics_forced={}",
            self.requested, self.published, self.coalesced, self.forced
        )
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct DiagnosticsTicket {
    pub(super) generation: u64,
    pub(super) forced: bool,
}

struct PendingDiagnostics {
    forced: bool,
    due_at: Instant,
}

#[derive(Default)]
enum DiagnosticsSchedule {
    #[default]
    Idle,
    Pending(PendingDiagnostics),
    InFlight {
        generation: u64,
        pending: Option<PendingDiagnostics>,
    },
}

#[derive(Default)]
pub(super) struct DiagnosticsCoalescer {
    schedule: DiagnosticsSchedule,
    requested_generation: u64,
    last_published: Option<Instant>,
    counters: DiagnosticsCounters,
}

impl DiagnosticsCoalescer {
    pub(super) fn request(&mut self, now: Instant, priority: DiagnosticsPriority) {
        self.requested_generation = self.requested_generation.saturating_add(1);
        self.counters.requested = self.counters.requested.saturating_add(1);
        let forced = priority == DiagnosticsPriority::Forced;
        match &mut self.schedule {
            DiagnosticsSchedule::Idle => {
                self.schedule = DiagnosticsSchedule::Pending(PendingDiagnostics {
                    forced,
                    due_at: if forced { now } else { self.open_at(now) },
                });
            }
            DiagnosticsSchedule::Pending(pending) => {
                self.counters.coalesced = self.counters.coalesced.saturating_add(1);
                if forced {
                    pending.forced = true;
                    pending.due_at = now;
                }
            }
            DiagnosticsSchedule::InFlight {
                generation,
                pending,
            } => {
                let generation = *generation;
                match pending {
                    Some(pending) => {
                        self.counters.coalesced = self.counters.coalesced.saturating_add(1);
                        if forced {
                            pending.forced = true;
                            pending.due_at = now;
                        }
                    }
                    None => {
                        self.schedule = DiagnosticsSchedule::InFlight {
                            generation,
                            pending: Some(PendingDiagnostics {
                                forced,
                                due_at: now,
                            }),
                        };
                    }
                }
            }
        }
    }

    fn open_at(&self, now: Instant) -> Instant {
        self.last_published.map_or(now, |previous| {
            previous
                .checked_add(super::DIAGNOSTICS_MIN_INTERVAL)
                .unwrap_or(now)
                .max(now)
        })
    }

    pub(super) fn take(&mut self, now: Instant) -> Option<DiagnosticsTicket> {
        let DiagnosticsSchedule::Pending(pending) = &self.schedule else {
            return None;
        };
        if now < pending.due_at {
            return None;
        }
        let ticket = DiagnosticsTicket {
            generation: self.requested_generation,
            forced: pending.forced,
        };
        self.schedule = DiagnosticsSchedule::InFlight {
            generation: ticket.generation,
            pending: None,
        };
        Some(ticket)
    }

    pub(super) fn complete(&mut self, now: Instant, ticket: DiagnosticsTicket) {
        let DiagnosticsSchedule::InFlight {
            generation,
            pending,
        } = std::mem::take(&mut self.schedule)
        else {
            return;
        };
        if generation != ticket.generation {
            return;
        }
        self.counters.published = self.counters.published.saturating_add(1);
        if ticket.forced {
            self.counters.forced = self.counters.forced.saturating_add(1);
        }
        self.last_published = Some(now);
        self.schedule = match pending {
            Some(mut pending) => {
                if !pending.forced {
                    pending.due_at = self.open_at(now);
                }
                DiagnosticsSchedule::Pending(pending)
            }
            None => DiagnosticsSchedule::Idle,
        };
    }

    fn next_deadline(&self, now: Instant) -> Option<Instant> {
        let due_at = match &self.schedule {
            DiagnosticsSchedule::Idle => None,
            DiagnosticsSchedule::Pending(pending) => Some(pending.due_at),
            DiagnosticsSchedule::InFlight { pending, .. } => {
                pending.as_ref().map(|pending| pending.due_at)
            }
        }?;
        (due_at > now).then_some(due_at)
    }

    pub(super) fn flush(&mut self, now: Instant) {
        match &mut self.schedule {
            DiagnosticsSchedule::Pending(pending) => pending.due_at = now,
            DiagnosticsSchedule::InFlight {
                pending: Some(pending),
                ..
            } => pending.due_at = now,
            DiagnosticsSchedule::Idle | DiagnosticsSchedule::InFlight { pending: None, .. } => {}
        }
    }

    pub(super) fn clear(&mut self) {
        self.schedule = DiagnosticsSchedule::Idle;
    }

    pub(super) fn counters(&self) -> DiagnosticsCounters {
        self.counters
    }

    #[cfg(test)]
    pub(super) fn pending_forced(&self) -> bool {
        match &self.schedule {
            DiagnosticsSchedule::Pending(pending) => pending.forced,
            DiagnosticsSchedule::InFlight {
                pending: Some(pending),
                ..
            } => pending.forced,
            DiagnosticsSchedule::Idle | DiagnosticsSchedule::InFlight { pending: None, .. } => {
                false
            }
        }
    }
}

#[derive(Default)]
pub(super) enum FailurePublication {
    #[default]
    None,
    Pending(Vec<u8>),
    Reported,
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

#[derive(Default)]
pub(super) struct OutputState {
    pub(super) critical: VecDeque<Vec<u8>>,
    pub(super) recording_failure: FailurePublication,
    diagnostics: DiagnosticsCoalescer,
    pub(super) frame: Option<Vec<u8>>,
    piezo: Option<Vec<u8>>,
    terminal: Option<Vec<u8>>,
    output_failure: Option<OutputFailure>,
    drain_deadline: Option<Instant>,
    lifecycle: QueueLifecycle,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum QueueLifecycle {
    #[default]
    Open,
    Closed,
}

#[derive(Default)]
pub(super) struct OutputBus {
    pub(super) state: Mutex<OutputState>,
    pub(super) changed: Condvar,
    wake: Mutex<Option<super::SessionWake>>,
    session_generation: AtomicU64,
    diagnostic_sequence: AtomicU64,
}

impl OutputBus {
    pub(super) fn set_wake(&self, wake: super::SessionWake) {
        *self
            .wake
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(wake);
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
        let wake = self
            .wake
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(wake) = wake {
            wake();
        }
    }

    pub(super) fn fail_output(&self, failure: OutputFailure) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.output_failure.get_or_insert(failure);
        state.lifecycle = QueueLifecycle::Closed;
        self.changed.notify_all();
        drop(state);
        self.wake_session();
    }

    pub(super) fn output_failure(&self) -> Option<OutputFailure> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .output_failure
            .clone()
    }

    pub(super) fn output_error(&self) -> Option<String> {
        self.output_failure().map(|failure| failure.message())
    }

    fn write_deadline(&self, initial: Instant) -> Instant {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .drain_deadline
            .map_or(initial, |deadline| initial.min(deadline))
    }

    pub(super) fn clear_frame(&self) {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .frame = None;
    }

    pub(super) fn publish_recording_failure(
        &self,
        category: DiagnosticCategory,
        message: &str,
    ) -> Result<(), String> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.lifecycle == QueueLifecycle::Closed {
            return Err("worker output is closed".into());
        }
        if matches!(state.recording_failure, FailurePublication::None) {
            let bounded = message.chars().take(512).collect::<String>();
            let packet = error_packet(category, &bounded)?;
            state.recording_failure = FailurePublication::Pending(packet);
            state
                .diagnostics
                .request(Instant::now(), DiagnosticsPriority::Forced);
            self.changed.notify_one();
        }
        Ok(())
    }

    pub(super) fn publish_critical(&self, packet: Vec<u8>) -> Result<(), String> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.lifecycle == QueueLifecycle::Closed {
            return Err("worker output is closed".into());
        }
        if state.critical.len() >= super::OUTPUT_CONTROL_LIMIT {
            return Err("worker output control queue is full".into());
        }
        state.critical.push_back(packet);
        self.changed.notify_one();
        Ok(())
    }

    pub(super) fn publish_terminal(&self, packet: Vec<u8>) -> Result<(), String> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.lifecycle == QueueLifecycle::Closed {
            return Err("worker output is closed".into());
        }
        state.frame = None;
        state.piezo = None;
        state.diagnostics.clear();
        state.terminal = Some(packet);
        state.lifecycle = QueueLifecycle::Closed;
        state.drain_deadline = Some(Instant::now() + super::native_cleanup_owner::CLEANUP_BUDGET);
        self.changed.notify_all();
        Ok(())
    }

    pub(super) fn request_diagnostics(&self) {
        self.request_diagnostics_with(DiagnosticsPriority::Coalesced);
    }

    pub(super) fn force_diagnostics(&self) {
        self.request_diagnostics_with(DiagnosticsPriority::Forced);
    }

    fn request_diagnostics_with(&self, priority: DiagnosticsPriority) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.lifecycle == QueueLifecycle::Closed {
            return;
        }
        state.diagnostics.request(Instant::now(), priority);
        self.changed.notify_one();
    }

    pub(super) fn complete_diagnostics(&self, ticket: DiagnosticsTicket) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.diagnostics.complete(Instant::now(), ticket);
    }

    pub(super) fn diagnostics_counters(&self) -> DiagnosticsCounters {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .diagnostics
            .counters()
    }

    #[cfg(test)]
    pub(super) fn diagnostics_pending_forced(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .diagnostics
            .pending_forced()
    }

    pub(super) fn publish_frame(&self, packet: Vec<u8>) -> bool {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.lifecycle == QueueLifecycle::Closed {
            return false;
        }
        let replaced = state.frame.replace(packet).is_some();
        self.changed.notify_one();
        replaced
    }

    pub(super) fn publish_piezo(&self, packet: Vec<u8>) -> bool {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.lifecycle == QueueLifecycle::Closed {
            return false;
        }
        let replaced = state.piezo.replace(packet).is_some();
        self.changed.notify_one();
        replaced
    }

    pub(super) fn close(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.lifecycle = QueueLifecycle::Closed;
        state
            .drain_deadline
            .get_or_insert_with(|| Instant::now() + super::native_cleanup_owner::CLEANUP_BUDGET);
        self.changed.notify_all();
    }

    pub(super) fn wait_next(&self) -> Option<OutputItem> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if let FailurePublication::Pending(packet) = &state.recording_failure {
                let packet = packet.clone();
                state.recording_failure = FailurePublication::Reported;
                return Some(OutputItem::Packet(packet));
            }
            if let Some(packet) = state.critical.pop_front() {
                return Some(OutputItem::Packet(packet));
            }
            if let Some(packet) = state.terminal.take() {
                return Some(OutputItem::Packet(packet));
            }
            if let Some(packet) = state.frame.take() {
                return Some(OutputItem::Packet(packet));
            }
            if let Some(packet) = state.piezo.take() {
                return Some(OutputItem::Packet(packet));
            }
            let now = Instant::now();
            if state.lifecycle == QueueLifecycle::Closed {
                state.diagnostics.flush(now);
            }
            if let Some(ticket) = state.diagnostics.take(now) {
                return Some(OutputItem::Diagnostics(ticket));
            }
            if state.lifecycle == QueueLifecycle::Closed {
                return None;
            }
            let deadline = state.diagnostics.next_deadline(now);
            state = match deadline {
                Some(deadline) => {
                    let timeout = deadline.saturating_duration_since(now);
                    self.changed
                        .wait_timeout(state, timeout)
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .0
                }
                None => self
                    .changed
                    .wait(state)
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
            };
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

pub(super) fn frame_packet(frame: &NativePreviewFrame, sequence: u64) -> Result<Vec<u8>, String> {
    capture_protocol_core::encode_frame_packet(&capture_protocol_core::FramePacket {
        sequence,
        width: frame.width,
        height: frame.height,
        sensor_width: frame.sensor_width,
        sensor_height: frame.sensor_height,
        sensor_clock_us: frame.sensor_clock_us,
        pixels: &frame.pixels,
    })
    .map_err(|error| {
        format!("preview produced a frame outside the capture protocol bounds: {error}")
    })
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

fn latch_report_failure(bus: &OutputBus, category: DiagnosticCategory, message: &str, reason: String) {
    bus.fail_output(OutputFailure::Report {
        category,
        message: message.chars().take(512).collect(),
        reason,
    });
}

pub(super) fn publish_error(bus: &OutputBus, category: DiagnosticCategory, message: &str) {
    let bounded = message.chars().take(512).collect::<String>();
    match error_packet(category.clone(), &bounded).and_then(|packet| bus.publish_critical(packet)) {
        Ok(()) => bus.force_diagnostics(),
        Err(reason) => latch_report_failure(bus, category, &bounded, reason),
    }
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
        latch_report_failure(
            bus,
            DiagnosticCategory::ConfigurationState,
            message,
            reason,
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
        let written = match unix_lifecycle::write_descriptor(fd, &packet[offset..]) {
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
                        let packet = {
                            let snapshot = stats
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            let (generation, sequence) = bus.next_diagnostic_tag();
                            diagnostics_packet(
                                &snapshot,
                                recorder_queue.pending_bytes(),
                                generation,
                                sequence,
                            )
                            .map_err(io::Error::other)?
                        };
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
        assert_eq!(
            bus.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .lifecycle,
            QueueLifecycle::Closed
        );
        assert!(bus.publish_critical(vec![1, 2, 3, 4, 5, 6, 7, 8]).is_err());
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
        assert_eq!(
            bus.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .lifecycle,
            QueueLifecycle::Closed
        );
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
        assert_eq!(
            bus.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .lifecycle,
            QueueLifecycle::Closed
        );
    }
}
