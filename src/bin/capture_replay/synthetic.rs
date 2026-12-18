use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use native_preview::{
    MAX_PREVIEW_MEMORY_BYTES, NativePreview, PreviewAccumulator, PreviewConfig, PreviewResolution,
};
use native_recording::{NativeRecorder, NativeRecordingPhase, NativeRecordingReceipt};
use native_stream_types::{
    MAX_NATIVE_PREVIEW_EDGE, NativeBatch, NativeDeviceInfo, NativeEvent,
    NativeRecordingConfiguration,
};

use super::{
    arguments::{Arguments, ERROR_EXIT_CODE, frame_interval},
    output::OutputBus,
    preview::PreviewRuntime,
    protocol::{
        self, CommandKind, ControlMessage, DiagnosticCategory, DisplayConfigurationRequest,
        VisualizationSettings,
    },
    rate_window::{EventRateWindow, representative_window_report},
    session::{join_output, session_generation},
    transport::{ControlEvent, start_control_reader},
    waits::{WaitPlan, WaitWake, WakeCounters, frame_due, synthetic_wait_plan, wait_for_control},
};

const SYNTHETIC_WIDTH: u32 = 64;
const SYNTHETIC_HEIGHT: u32 = 48;
const SYNTHETIC_BATCHES: u64 = 128;
const SYNTHETIC_EVENTS_PER_BATCH: u64 = 1_024;
const SYNTHETIC_STATUS_POLL_INTERVAL: Duration = Duration::from_millis(100);

fn synthetic_batch(batch_no: u64) -> NativeBatch {
    let base_us = batch_no * 20_000;
    let events = (0..SYNTHETIC_EVENTS_PER_BATCH)
        .map(|index| NativeEvent {
            t_us: base_us + index * 10,
            x: ((index * 7 + batch_no) % u64::from(SYNTHETIC_WIDTH)) as u16,
            y: ((index * 13 + batch_no * 3) % u64::from(SYNTHETIC_HEIGHT)) as u16,
            on: (index + batch_no) % 2 == 1,
        })
        .collect::<Vec<_>>();
    NativeBatch {
        sensor_clock_us: base_us + (SYNTHETIC_EVENTS_PER_BATCH - 1) * 10,
        events,
        triggers: Vec::new(),
        received_at: Instant::now(),
        health: None,
    }
}

pub(super) fn run_synthetic(arguments: &Arguments) -> Result<u8, String> {
    let started = Instant::now();
    let (controls, wake) = start_control_reader()?;
    let (output, output_thread) = OutputBus::start(wake)?;
    let generation = session_generation();
    let device = protocol::DeviceInfo {
        name: "synthetic-labeled-fixture".into(),
        serial: String::new(),
        width: SYNTHETIC_WIDTH,
        height: SYNTHETIC_HEIGHT,
    };
    let preview = NativePreview::new_with_config(
        SYNTHETIC_WIDTH,
        SYNTHETIC_HEIGHT,
        arguments.accumulation_ms,
        PreviewConfig {
            resolution: PreviewResolution::LongestEdge(MAX_NATIVE_PREVIEW_EDGE),
            accumulator: PreviewAccumulator::Cpu,
            memory_limit_bytes: MAX_PREVIEW_MEMORY_BYTES,
        },
    )?;
    let session_output = output.clone();
    let mut worker = SyntheticWorker {
        output,
        preview,
        generation,
        device: NativeDeviceInfo {
            name: device.name.clone(),
            serial: device.serial.clone(),
            width: device.width,
            height: device.height,
        },
        visualization: VisualizationSettings {
            target_fps: arguments.preview_fps as u16,
            accumulation_ms: arguments.accumulation_ms,
            ..VisualizationSettings::default()
        },
        accumulation_ms: arguments.accumulation_ms,
        target_fps: arguments.preview_fps,
        frame_interval: frame_interval(arguments.preview_fps),
        next_frame_at: Instant::now(),
        preview_state: PreviewRuntime::default(),
        next_batch: 0,
        total_events: 0,
        positive_events: 0,
        negative_events: 0,
        trigger_count: 0,
        rate_window: EventRateWindow::default(),
        last_configuration_request_id: protocol::INITIAL_CONFIGURATION_REQUEST_ID,
        recording: SyntheticRecording::Idle,
        diagnostic_sequence: 0,
        next_status_at: Instant::now(),
        failed: None,
        wake_counters: WakeCounters::default(),
    };
    let initial_error = worker.send_initial(&device).err();
    let run_error = if initial_error.is_none() {
        worker.run(&controls).err()
    } else {
        None
    };
    let fatal_error = worker.failed.take();
    let mut failure_message = fatal_error
        .clone()
        .or_else(|| run_error.clone())
        .or(initial_error.clone());
    if fatal_error.is_none()
        && let Some(message) = failure_message.clone()
    {
        match protocol::session_error(DiagnosticCategory::Replay, &message) {
            Ok(packet) => {
                if let Err(error) = session_output.send_control(packet) {
                    failure_message = Some(format!(
                        "{message}; cannot publish synthetic replay error: {error}"
                    ));
                }
            }
            Err(error) => {
                failure_message = Some(format!(
                    "{message}; cannot encode synthetic replay error: {error}"
                ));
            }
        }
    }
    if std::env::var_os("CAPTURE_REPLAY_METRICS").is_some() {
        eprintln!(
            "CAPTURE_SYNTHETIC_METRICS {}",
            worker.wake_counters.render()
        );
    }
    let recording_error = worker.finish_recording();
    let error = failure_message.or(recording_error);
    let elapsed = started.elapsed().as_secs_f64();
    let total_events = worker.total_events;
    let finished = protocol::session_finished(total_events, elapsed, error.as_deref())?;
    let delivered = worker.output.send_control(finished);
    worker.output.close();
    let joined = join_output(&worker.output, output_thread);
    match (error, delivered, joined) {
        (None, Ok(()), Ok(())) => Ok(0),
        (Some(_), Ok(()), Ok(())) => Ok(ERROR_EXIT_CODE),
        (error, delivered, joined) => {
            let mut failures = Vec::new();
            if let Some(error) = error {
                failures.push(error);
            }
            if let Err(error) = delivered {
                failures.push(format!(
                    "cannot publish synthetic replay completion: {error}"
                ));
            }
            if let Err(error) = joined {
                failures.push(error);
            }
            Err(failures.join("; "))
        }
    }
}

#[derive(Default)]
pub(super) enum SyntheticRecording {
    #[default]
    Idle,
    Active {
        recorder: NativeRecorder,
        path: PathBuf,
    },
    Finalized {
        path: PathBuf,
        receipt: NativeRecordingReceipt,
    },
    Failed {
        path: Option<PathBuf>,
        outcome: protocol::wire::RecordingOutcome,
        error: String,
        events: u64,
        triggers: u64,
        bytes: u64,
    },
}

pub(super) struct SyntheticRecordingView {
    pub(super) phase: protocol::wire::RecordingPhase,
    pub(super) path: Option<String>,
    pub(super) bytes: u64,
    pub(super) events: u64,
    pub(super) triggers: u64,
    pub(super) queue_bytes: u64,
    pub(super) error: Option<String>,
    pub(super) outcome: protocol::wire::RecordingOutcome,
}

impl SyntheticRecording {
    pub(super) fn view(&self) -> SyntheticRecordingView {
        match self {
            Self::Idle => SyntheticRecordingView {
                phase: protocol::wire::RecordingPhase::Idle,
                path: None,
                bytes: 0,
                events: 0,
                triggers: 0,
                queue_bytes: 0,
                error: None,
                outcome: protocol::wire::RecordingOutcome::Unknown,
            },
            Self::Active { recorder, path } => {
                let stats = recorder.stats();
                SyntheticRecordingView {
                    phase: recording_phase(stats.phase),
                    path: Some(path.to_string_lossy().into_owned()),
                    bytes: stats.bytes_written,
                    events: stats.events_written,
                    triggers: stats.triggers_written,
                    queue_bytes: stats.queue_bytes as u64,
                    error: stats.error,
                    outcome: match stats.phase {
                        NativeRecordingPhase::Failed => {
                            protocol::wire::RecordingOutcome::FailedIncomplete
                        }
                        _ => protocol::wire::RecordingOutcome::Unknown,
                    },
                }
            }
            Self::Finalized { path, receipt } => SyntheticRecordingView {
                phase: protocol::wire::RecordingPhase::Completed,
                path: Some(path.to_string_lossy().into_owned()),
                bytes: receipt.bytes_written,
                events: receipt.events_written,
                triggers: receipt.triggers_written,
                queue_bytes: 0,
                error: None,
                outcome: protocol::wire::RecordingOutcome::Completed,
            },
            Self::Failed {
                path,
                outcome,
                error,
                events,
                triggers,
                bytes,
            } => SyntheticRecordingView {
                phase: protocol::wire::RecordingPhase::Failed,
                path: path
                    .as_ref()
                    .map(|path| path.to_string_lossy().into_owned()),
                bytes: *bytes,
                events: *events,
                triggers: *triggers,
                queue_bytes: 0,
                error: Some(error.clone()),
                outcome: *outcome,
            },
        }
    }
}

struct SyntheticWorker {
    output: OutputBus,
    preview: NativePreview,
    generation: u64,
    device: NativeDeviceInfo,
    visualization: VisualizationSettings,
    accumulation_ms: u32,
    target_fps: f64,
    frame_interval: Duration,
    next_frame_at: Instant,
    preview_state: PreviewRuntime,
    next_batch: u64,
    total_events: u64,
    positive_events: u64,
    negative_events: u64,
    trigger_count: u64,
    rate_window: EventRateWindow,
    last_configuration_request_id: u64,
    recording: SyntheticRecording,
    diagnostic_sequence: u64,
    next_status_at: Instant,
    failed: Option<String>,
    wake_counters: WakeCounters,
}

impl SyntheticWorker {
    fn send_initial(&mut self, device: &protocol::DeviceInfo) -> Result<(), String> {
        self.output.send_control(protocol::session_ready_for(
            protocol::Source::Synthetic,
            Some(device),
            0,
        )?)?;
        self.send_configuration(
            protocol::INITIAL_CONFIGURATION_REQUEST_ID,
            protocol::ConfigurationOutcome::Initial,
            None,
        )?;
        self.send_diagnostics()?;
        self.advance()?;
        Ok(())
    }

    fn run(&mut self, controls: &std::sync::mpsc::Receiver<ControlEvent>) -> Result<(), String> {
        loop {
            if let Some(error) = self.output.failed() {
                self.failed = Some(error);
                break;
            }
            let now = Instant::now();
            if frame_due(
                &self.preview_state,
                super::timeline::ImmediateFrame::NotRequested,
                self.next_frame_at,
                now,
            ) {
                self.emit_frame()?;
            }
            if self.recording_active() && now >= self.next_status_at {
                self.send_diagnostics()?;
                self.next_status_at = now + SYNTHETIC_STATUS_POLL_INTERVAL;
            }
            let mut plan = synthetic_wait_plan(&self.preview_state, self.next_frame_at, now);
            if self.recording_active() {
                plan = match plan {
                    WaitPlan::Immediate => WaitPlan::Immediate,
                    WaitPlan::Idle => WaitPlan::from_deadline(self.next_status_at, now),
                    WaitPlan::Until(deadline) => {
                        WaitPlan::from_deadline(deadline.min(self.next_status_at), now)
                    }
                };
            }
            if plan == WaitPlan::Immediate {
                self.wake_counters.immediate_rounds =
                    self.wake_counters.immediate_rounds.saturating_add(1);
                continue;
            }
            match wait_for_control(controls, plan, &mut self.wake_counters) {
                WaitWake::Control(event) => match *event {
                    ControlEvent::Eof => break,
                    ControlEvent::Error(error) => {
                        self.output.send_control(protocol::session_error(
                            error.category,
                            &error.message,
                        )?)?;
                        if error.fatal {
                            self.failed = Some(error.message);
                            break;
                        }
                        self.advance()?;
                    }
                    ControlEvent::OutputFailed(error) => {
                        self.failed = Some(error);
                        break;
                    }
                    ControlEvent::ExportFinished(_) => {}
                    ControlEvent::Message(ControlMessage::Command(command)) => {
                        if command.kind == CommandKind::Shutdown {
                            break;
                        }
                        self.handle_command(command)?;
                        self.advance()?;
                    }
                    ControlEvent::Message(ControlMessage::Configuration(request)) => {
                        self.handle_configuration(request)?;
                        self.advance()?;
                    }
                    ControlEvent::Message(ControlMessage::Replay(_)) => {
                        self.output.send_control(protocol::session_error(
                            DiagnosticCategory::ReplayAnalysis,
                            "replay requests are unavailable for the synthetic source",
                        )?)?;
                    }
                    ControlEvent::Message(ControlMessage::ExportCancel { .. }) => {}
                },
                WaitWake::Deadline => {}
                WaitWake::Disconnected => break,
            }
        }
        Ok(())
    }

    fn handle_command(&mut self, command: protocol::Command) -> Result<(), String> {
        match command.kind {
            CommandKind::PausePreview => {
                self.preview_state.pause();
            }
            CommandKind::ResumePreview => {
                self.preview_state.resume();
                self.preview_state.mark_dirty();
            }
            CommandKind::StartRecording => {
                if matches!(self.recording, SyntheticRecording::Active { .. }) {
                    self.send_error(
                        DiagnosticCategory::Recording,
                        "a recording is already active",
                    )?;
                    return Ok(());
                }
                let path = PathBuf::from(&command.path);
                let mut configuration = NativeRecordingConfiguration {
                    attachments: Vec::new(),
                    metadata: vec![("source_kind".into(), "synthetic".into())],
                };
                configuration
                    .set_recording_context(&command.recording_context)
                    .map_err(|error| format!("recording context: {error}"))?;
                match NativeRecorder::start(&path, &self.device, Some(&configuration)) {
                    Ok(recorder) => {
                        self.recording = SyntheticRecording::Active { recorder, path };
                        self.next_status_at = Instant::now() + SYNTHETIC_STATUS_POLL_INTERVAL;
                    }
                    Err(error) => {
                        self.recording = SyntheticRecording::Failed {
                            path: Some(path),
                            outcome: protocol::wire::RecordingOutcome::Rejected,
                            error: error.to_string(),
                            events: 0,
                            triggers: 0,
                            bytes: 0,
                        };
                        self.send_error(DiagnosticCategory::Recording, &error)?;
                    }
                }
            }
            CommandKind::StopRecording => {
                if let Some(error) = self.finish_recording() {
                    self.send_error(DiagnosticCategory::Recording, &error)?;
                }
            }
            CommandKind::EnableRerun | CommandKind::DisableRerun => {
                self.send_error(
                    DiagnosticCategory::Visualization,
                    "live Rerun streaming is unavailable for the native synthetic source",
                )?;
            }
            CommandKind::StartHotPixelBaseline | CommandKind::StopHotPixelBaseline => {
                self.send_error(
                    DiagnosticCategory::HotPixel,
                    "hot-pixel baselines require a live camera source",
                )?;
            }
            CommandKind::ReconnectPiezo => {
                self.send_error(
                    DiagnosticCategory::PiezoReconnect,
                    "piezo reconnect requires a live camera source",
                )?;
            }
            CommandKind::Shutdown => {}
        }
        Ok(())
    }

    fn handle_configuration(&mut self, request: DisplayConfigurationRequest) -> Result<(), String> {
        if request.session_generation != self.generation {
            self.send_error(
                DiagnosticCategory::Configuration,
                "configuration session generation is stale",
            )?;
            return Ok(());
        }
        if request.request_id <= self.last_configuration_request_id {
            self.send_error(
                DiagnosticCategory::Configuration,
                "configuration request id is stale",
            )?;
            return Ok(());
        }
        self.last_configuration_request_id = request.request_id;
        if !request.runtime_state_unchanged {
            self.send_configuration(
                request.request_id,
                protocol::ConfigurationOutcome::Rejected,
                Some("synthetic sources have no sensor configuration"),
            )?;
            return Ok(());
        }
        if request.visualization == self.visualization {
            self.send_configuration(
                request.request_id,
                protocol::ConfigurationOutcome::Rejected,
                Some("synthetic sources have no sensor configuration"),
            )?;
            return Ok(());
        }
        if self
            .preview
            .set_accumulation_ms(request.visualization.accumulation_ms)
            .is_err()
        {
            self.send_configuration(
                request.request_id,
                protocol::ConfigurationOutcome::Rejected,
                Some("display accumulation is outside preview bounds"),
            )?;
            return Ok(());
        }
        self.visualization = request.visualization;
        self.accumulation_ms = self.visualization.accumulation_ms;
        self.target_fps = f64::from(self.visualization.target_fps);
        self.frame_interval = frame_interval(self.target_fps);
        self.next_frame_at = Instant::now();
        self.preview_state.mark_dirty();
        self.send_configuration(
            request.request_id,
            protocol::ConfigurationOutcome::Applied,
            None,
        )?;
        self.send_diagnostics()
    }

    fn recording_active(&self) -> bool {
        matches!(self.recording, SyntheticRecording::Active { .. })
    }

    fn advance(&mut self) -> Result<(), String> {
        if self.next_batch >= SYNTHETIC_BATCHES {
            return Ok(());
        }
        let batch_no = self.next_batch;
        self.next_batch += 1;
        let batch = Arc::new(synthetic_batch(batch_no));
        let submission_error = match &mut self.recording {
            SyntheticRecording::Active { recorder, .. } => {
                match recorder.submit(Arc::clone(&batch)) {
                    Ok(()) => None,
                    Err(error) => {
                        let message = error.to_string();
                        recorder.mark_incomplete(message.clone());
                        Some(message)
                    }
                }
            }
            SyntheticRecording::Idle
            | SyntheticRecording::Finalized { .. }
            | SyntheticRecording::Failed { .. } => None,
        };
        if let Some(error) = submission_error {
            self.send_error(DiagnosticCategory::Recording, &error)?;
        }
        let event_count = batch.events.len() as u64;
        let mut positive = 0u64;
        let mut newest_event_us = None;
        for event in &batch.events {
            if event.on {
                positive = positive.saturating_add(1);
            }
            newest_event_us =
                Some(newest_event_us.map_or(event.t_us, |current: u64| current.max(event.t_us)));
            self.rate_window.observe_event(event.t_us, event.on);
        }
        let negative = event_count.saturating_sub(positive);
        self.total_events = self.total_events.saturating_add(event_count);
        self.positive_events = self.positive_events.saturating_add(positive);
        self.negative_events = self.negative_events.saturating_add(negative);
        self.trigger_count = self
            .trigger_count
            .saturating_add(batch.triggers.len() as u64);
        let latest_sensor_clock_us = newest_event_us.map_or(batch.sensor_clock_us, |newest| {
            batch.sensor_clock_us.max(newest)
        });
        self.rate_window.advance_to(latest_sensor_clock_us);
        if !self.preview_state.is_paused() {
            self.preview
                .update(&batch)
                .map_err(|error| format!("preview update failed: {error}"))?;
            self.preview_state.set_data(true);
            self.preview_state.mark_dirty();
        }
        self.send_diagnostics()?;
        if !self.preview_state.is_paused() {
            self.emit_frame()?;
        }
        Ok(())
    }

    fn emit_frame(&mut self) -> Result<(), String> {
        if !self.preview_state.is_dirty() {
            return Ok(());
        }
        let frame = self
            .preview
            .frame()
            .map_err(|error| format!("preview frame failed: {error}"))?;
        self.output.send_frame(protocol::frame_packet(&frame)?)?;
        self.preview_state.clear_dirty();
        self.next_frame_at = Instant::now() + self.frame_interval;
        self.wake_counters.frames_emitted = self.wake_counters.frames_emitted.saturating_add(1);
        Ok(())
    }

    fn send_configuration(
        &mut self,
        request_id: u64,
        outcome: protocol::ConfigurationOutcome,
        error: Option<&'static str>,
    ) -> Result<(), String> {
        self.output
            .send_control(protocol::configuration_state_packet(
                &protocol::ConfigurationStatePacket {
                    session_generation: self.generation,
                    request_id,
                    outcome,
                    visualization: self.visualization,
                    error,
                },
            )?)
    }

    fn send_diagnostics(&mut self) -> Result<(), String> {
        let rates = self.rate_window.rates();
        let recording = self.recording.view();
        let recording = protocol::RecordingDiagnosticsView {
            phase: recording.phase,
            path: recording.path.as_deref(),
            bytes_written: recording.bytes,
            events_written: recording.events,
            triggers_written: recording.triggers,
            queue_bytes: recording.queue_bytes,
            finalized: recording.phase == protocol::wire::RecordingPhase::Completed,
            error: recording.error.as_deref(),
            error_category: None,
            outcome: recording.outcome,
        };
        self.diagnostic_sequence = self.diagnostic_sequence.saturating_add(1);
        self.output
            .send_control(protocol::diagnostics_packet_with_recording(
                &protocol::ReplayDiagnostics {
                    session_generation: self.generation,
                    diagnostic_sequence: self.diagnostic_sequence,
                    sensor_clock_us: self.next_batch.saturating_sub(1) * 20_000,
                    total_events: self.total_events,
                    positive_events: self.positive_events,
                    negative_events: self.negative_events,
                    total_rate_hz: rates.total_hz,
                    positive_rate_hz: rates.positive_hz,
                    negative_rate_hz: rates.negative_hz,
                    preview_sequence: 0,
                    preview_fps: self.target_fps,
                    accumulation_ms: self.accumulation_ms,
                    preview_paused: self.preview_state.is_paused(),
                    skipped_batches: 0,
                    processing_ms: 0.0,
                    representative_window: representative_window_report(&self.rate_window),
                },
                recording,
            )?)
    }

    fn send_error(&mut self, category: DiagnosticCategory, message: &str) -> Result<(), String> {
        self.output
            .send_control(protocol::session_error(category, message)?)
    }

    fn finish_recording(&mut self) -> Option<String> {
        let current = std::mem::take(&mut self.recording);
        let SyntheticRecording::Active { recorder, path } = current else {
            self.recording = current;
            return None;
        };
        let stats = recorder.stats();
        match recorder.finish() {
            Ok(receipt) => {
                self.recording = SyntheticRecording::Finalized { path, receipt };
                None
            }
            Err(finish_error) => {
                let message = finish_error.to_string();
                self.recording = SyntheticRecording::Failed {
                    path: Some(path),
                    outcome: protocol::wire::RecordingOutcome::FailedIncomplete,
                    error: message.clone(),
                    events: stats.events_written,
                    triggers: stats.triggers_written,
                    bytes: stats.bytes_written,
                };
                Some(format!("recording finalization failed: {message}"))
            }
        }
    }
}

fn recording_phase(phase: NativeRecordingPhase) -> protocol::wire::RecordingPhase {
    match phase {
        NativeRecordingPhase::Starting => protocol::wire::RecordingPhase::Starting,
        NativeRecordingPhase::Recording => protocol::wire::RecordingPhase::Recording,
        NativeRecordingPhase::Flushing => protocol::wire::RecordingPhase::Flushing,
        NativeRecordingPhase::Completed => protocol::wire::RecordingPhase::Completed,
        NativeRecordingPhase::Failed => protocol::wire::RecordingPhase::Failed,
    }
}
