#[allow(dead_code)]
#[path = "../replay_worker_protocol.rs"]
mod protocol;
#[path = "../replay_clip.rs"]
mod replay_clip;

use std::{
    collections::VecDeque,
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use event_filters::{EventFilterPipeline, FilterCounts, FilterSpec};
use native_preview::{
    MAX_PREVIEW_MEMORY_BYTES, NativePreview, PreviewAccumulator, PreviewConfig, PreviewResolution,
};
use native_recording::{NativeRecorder, NativeRecordingPhase};
use native_replay::{NativeReplayInfo, NativeReplayReader};
use native_stream_types::{
    MAX_NATIVE_PREVIEW_EDGE, NativeBatch, NativeDeviceInfo, NativeEvent,
    NativeRecordingConfiguration, PiezoBatch, PiezoSample,
};
use protocol::{
    CommandKind, ConfigurationOutcome, ConfigurationStatePacket, ControlMessage, DecodeError,
    DisplayConfigurationRequest, PlaybackSelection, ReplayCommand, ReplayDiagnostics,
    ReplayOperation, ReplaySnapshot, VisualizationSettings,
};

const OUTPUT_QUEUE_LIMIT: usize = 64;
const ERROR_EXIT_CODE: u8 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkerMode {
    Replay,
    Synthetic,
}

struct Arguments {
    mode: WorkerMode,
    input: Option<PathBuf>,
    accumulation_ms: u32,
    preview_fps: f64,
    playback: PlaybackSelection,
    playback_loop: bool,
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(2)
        }
    }
}

fn run() -> Result<u8, String> {
    let arguments = parse_arguments()?;
    if arguments.mode == WorkerMode::Synthetic {
        return run_synthetic(&arguments);
    }
    let input = arguments
        .input
        .as_deref()
        .ok_or_else(|| "replay requires --input".to_owned())?;
    let started = Instant::now();
    let (controls, wake) = start_control_reader()?;
    let (output, output_thread) = OutputBus::start(wake)?;
    let reader = match NativeReplayReader::open(input) {
        Ok(reader) => reader,
        Err(error) => {
            let message = format!("{error}");
            let _ = output.send_control(&protocol::session_error("acquisition", &message)?);
            let _ = output.send_control(&protocol::session_finished(
                0,
                started.elapsed().as_secs_f64(),
                Some(&message),
            )?);
            output.close();
            let _ = output_thread.join();
            eprintln!("{message}");
            return Ok(2);
        }
    };
    let info = reader.info().clone();
    let requested_playback = arguments.playback;
    let playback_start_us = requested_playback
        .in_point_us()
        .unwrap_or(info.sensor_start_us)
        .clamp(info.sensor_start_us, info.sensor_end_us);
    let playback_end_us_exclusive = requested_playback
        .out_point_us_exclusive()
        .unwrap_or(info.sensor_end_us.saturating_add(1))
        .clamp(
            playback_start_us.saturating_add(1),
            info.sensor_end_us.saturating_add(1),
        );
    let playback = match requested_playback {
        PlaybackSelection::Empty => PlaybackSelection::Empty,
        PlaybackSelection::InPoint { .. } => PlaybackSelection::InPoint {
            in_point_us: playback_start_us,
        },
        PlaybackSelection::OutPointExclusive { .. } => PlaybackSelection::OutPointExclusive {
            out_point_us_exclusive: playback_end_us_exclusive,
        },
        PlaybackSelection::Committed(_) => PlaybackSelection::Committed(
            protocol::SensorTimeRange::new(playback_start_us, playback_end_us_exclusive)
                .map_err(|error| format!("invalid playback range: {error}"))?,
        ),
    };
    let playback_end_us = playback_end_us_exclusive.saturating_sub(1);
    let generation = session_generation();
    let device = decode_device(&info)?;
    let canonical_source = std::fs::canonicalize(&info.path).unwrap_or_else(|_| info.path.clone());
    let source_label = canonical_source.to_string_lossy().into_owned();
    let visualization = VisualizationSettings {
        target_fps: arguments.preview_fps as u16,
        accumulation_ms: arguments.accumulation_ms,
        ..VisualizationSettings::default()
    };
    let piezo_samples = match native_replay::read_piezo_samples(input) {
        Ok(samples) => samples,
        Err(error) => {
            if let Ok(packet) =
                protocol::session_error("piezo", &format!("piezo replay scan failed: {error}"))
            {
                let _ = output.send_control(&packet);
            }
            Vec::new()
        }
    };
    let preview = new_preview(&info, arguments.accumulation_ms)?;
    let filter_pipeline =
        EventFilterPipeline::new(info.geometry.width, info.geometry.height, Vec::new())
            .map_err(|error| format!("replay filter pipeline: {error}"))?;
    let mut worker = Worker {
        reader,
        preview,
        filter_pipeline,
        filters: Vec::new(),
        filters_bypassed: false,
        filter_counts: None,
        active_export: None,
        output,
        generation,
        source_path: canonical_source,
        source_label,
        start_us: info.sensor_start_us,
        end_us: info.sensor_end_us,
        playback_start_us,
        playback_end_us,
        width: info.geometry.width,
        height: info.geometry.height,
        cursor_us: playback_start_us,
        delivered_endpoint_us: None,
        playback: Playback::Playing,
        playback_loop: arguments.playback_loop,
        preview_state: PreviewRuntime::default(),
        rate: 1.0,
        pacing_anchor_us: playback_start_us,
        pacing_anchor_at: Instant::now(),
        next_frame_at: Instant::now(),
        frame_interval: frame_interval(arguments.preview_fps),
        visualization,
        target_fps: arguments.preview_fps,
        accumulation_ms: arguments.accumulation_ms,
        immediate: ImmediateFrame::NotRequested,
        source: SourceState::Active,
        navigation_generation: 0,
        total_events: 0,
        positive_events: 0,
        negative_events: 0,
        total_triggers: 0,
        selection: playback,
        rate_window_start_us: None,
        rate_window_events: 0,
        rate_window_positive: 0,
        rate_window_negative: 0,
        skipped_batches: 0,
        processing_ms: 0.0,
        batch: empty_batch(),
        last_configuration_request_id: protocol::INITIAL_CONFIGURATION_REQUEST_ID,
        last_error: None,
        diagnostic_sequence: 0,
        wake_counters: WakeCounters::default(),
        piezo_samples,
        piezo_index: 0,
        piezo_first_sensor_us: None,
        piezo_last_frame_us: None,
    };
    if playback_start_us > info.sensor_start_us {
        worker
            .reader
            .seek(playback_start_us)
            .map_err(|error| format!("replay seek to playback start failed: {error}"))?;
    }
    worker.send_initial_messages(device.as_ref(), generation)?;
    worker.run(&controls)?;
    worker.close_export();
    let total_events = worker.total_events;
    let error = worker.last_error.clone();
    let elapsed = started.elapsed().as_secs_f64();
    if std::env::var_os("CAPTURE_REPLAY_METRICS").is_some() {
        eprintln!(
            "CAPTURE_REPLAY_METRICS dropped_frames={} reader_peak_retained_bytes={} preview_retained_bytes={} {}",
            worker.output.dropped_frames(),
            worker.reader.peak_retained_bytes(),
            worker.preview.retained_bytes(),
            worker.wake_counters.render()
        );
    }
    let finished = protocol::session_finished(total_events, elapsed, error.as_deref())?;
    let delivered = worker.output.send_control(&finished).is_ok();
    worker.output.close();
    let _ = output_thread.join();
    if error.is_some() || !delivered {
        Ok(ERROR_EXIT_CODE)
    } else {
        Ok(0)
    }
}

const SYNTHETIC_WIDTH: u32 = 64;
const SYNTHETIC_HEIGHT: u32 = 48;
const SYNTHETIC_BATCHES: u64 = 128;
const SYNTHETIC_EVENTS_PER_BATCH: u64 = 1_024;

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

fn run_synthetic(arguments: &Arguments) -> Result<u8, String> {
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
        started,
        last_configuration_request_id: protocol::INITIAL_CONFIGURATION_REQUEST_ID,
        recording: SyntheticRecording::Idle,
        diagnostic_sequence: 0,
        failed: None,
        wake_counters: WakeCounters::default(),
    };
    worker.send_initial(&device)?;
    worker.run(&controls)?;
    if std::env::var_os("CAPTURE_REPLAY_METRICS").is_some() {
        eprintln!(
            "CAPTURE_SYNTHETIC_METRICS {}",
            worker.wake_counters.render()
        );
    }
    let error = worker.finish_recording();
    let elapsed = started.elapsed().as_secs_f64();
    let total_events = worker.total_events;
    let finished = protocol::session_finished(total_events, elapsed, error.as_deref())?;
    let delivered = worker.output.send_control(&finished).is_ok();
    worker.output.close();
    let _ = output_thread.join();
    if error.is_some() || !delivered {
        Ok(ERROR_EXIT_CODE)
    } else {
        Ok(0)
    }
}

#[derive(Default)]
enum SyntheticRecording {
    #[default]
    Idle,
    Active {
        recorder: NativeRecorder,
        path: PathBuf,
        outcome: protocol::wire::RecordingOutcome,
        error: Option<String>,
    },
    Finalized {
        path: PathBuf,
        events: u64,
        triggers: u64,
        bytes: u64,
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

struct SyntheticRecordingView {
    phase: protocol::wire::RecordingPhase,
    path: Option<String>,
    bytes: u64,
    events: u64,
    triggers: u64,
    queue_bytes: u64,
    finalized: bool,
    error: Option<String>,
    outcome: protocol::wire::RecordingOutcome,
}

impl SyntheticRecording {
    fn view(&self) -> SyntheticRecordingView {
        match self {
            Self::Idle => SyntheticRecordingView {
                phase: protocol::wire::RecordingPhase::Idle,
                path: None,
                bytes: 0,
                events: 0,
                triggers: 0,
                queue_bytes: 0,
                finalized: false,
                error: None,
                outcome: protocol::wire::RecordingOutcome::Unknown,
            },
            Self::Active {
                recorder,
                path,
                outcome,
                error,
            } => {
                let stats = recorder.stats();
                SyntheticRecordingView {
                    phase: recording_phase(stats.phase),
                    path: Some(path.to_string_lossy().into_owned()),
                    bytes: stats.bytes_written,
                    events: stats.events_written,
                    triggers: stats.triggers_written,
                    queue_bytes: stats.queue_bytes as u64,
                    finalized: stats.phase == NativeRecordingPhase::Completed,
                    error: error.clone().or(stats.error),
                    outcome: *outcome,
                }
            }
            Self::Finalized {
                path,
                events,
                triggers,
                bytes,
            } => SyntheticRecordingView {
                phase: protocol::wire::RecordingPhase::Completed,
                path: Some(path.to_string_lossy().into_owned()),
                bytes: *bytes,
                events: *events,
                triggers: *triggers,
                queue_bytes: 0,
                finalized: true,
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
                finalized: false,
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
    started: Instant,
    last_configuration_request_id: u64,
    recording: SyntheticRecording,
    diagnostic_sequence: u64,
    failed: Option<String>,
    wake_counters: WakeCounters,
}

impl SyntheticWorker {
    fn send_initial(&mut self, device: &protocol::DeviceInfo) -> Result<(), String> {
        self.output.send_control(&protocol::session_ready_for(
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

    fn run(&mut self, controls: &Receiver<ControlEvent>) -> Result<(), String> {
        loop {
            if let Some(error) = self.output.failed() {
                self.failed = Some(error);
                break;
            }
            let now = Instant::now();
            if frame_due(
                &self.preview_state,
                ImmediateFrame::NotRequested,
                self.next_frame_at,
                now,
            ) {
                self.emit_frame()?;
            }
            let plan = synthetic_wait_plan(&self.preview_state, self.next_frame_at, Instant::now());
            if plan == WaitPlan::Immediate {
                self.wake_counters.immediate_rounds =
                    self.wake_counters.immediate_rounds.saturating_add(1);
                continue;
            }
            match wait_for_control(controls, plan, &mut self.wake_counters) {
                WaitWake::Control(event) => match *event {
                    ControlEvent::Eof => break,
                    ControlEvent::Error(error) => {
                        self.output.send_control(&protocol::session_error(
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
                        self.output.send_control(&protocol::session_error(
                            "replay_analysis",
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
                    self.send_error("recording", "a recording is already active")?;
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
                        self.recording = SyntheticRecording::Active {
                            recorder,
                            path,
                            outcome: protocol::wire::RecordingOutcome::Unknown,
                            error: None,
                        };
                    }
                    Err(error) => {
                        self.recording = SyntheticRecording::Failed {
                            path: Some(path),
                            outcome: protocol::wire::RecordingOutcome::Rejected,
                            error: error.clone(),
                            events: 0,
                            triggers: 0,
                            bytes: 0,
                        };
                        self.send_error("recording", &error)?;
                    }
                }
            }
            CommandKind::StopRecording => {
                if let Some(error) = self.finish_recording() {
                    self.send_error("recording", &error)?;
                }
            }
            CommandKind::EnableRerun | CommandKind::DisableRerun => {
                self.send_error(
                    "visualization",
                    "live Rerun streaming is unavailable for the native synthetic source",
                )?;
            }
            CommandKind::StartHotPixelBaseline | CommandKind::StopHotPixelBaseline => {
                self.send_error(
                    "hot_pixel",
                    "hot-pixel baselines require a live camera source",
                )?;
            }
            CommandKind::Shutdown => {}
        }
        Ok(())
    }

    fn handle_configuration(
        &mut self,
        request: protocol::DisplayConfigurationRequest,
    ) -> Result<(), String> {
        if request.session_generation != self.generation {
            self.send_error("configuration", "configuration session generation is stale")?;
            return Ok(());
        }
        if request.request_id <= self.last_configuration_request_id {
            self.send_error("configuration", "configuration request id is stale")?;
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

    fn advance(&mut self) -> Result<(), String> {
        if self.next_batch >= SYNTHETIC_BATCHES {
            return Ok(());
        }
        let batch_no = self.next_batch;
        self.next_batch += 1;
        let batch = Arc::new(synthetic_batch(batch_no));
        let submission_error = match &mut self.recording {
            SyntheticRecording::Active {
                recorder,
                outcome,
                error,
                ..
            } => {
                let submission_error = recorder.submit(Arc::clone(&batch)).err();
                if let Some(message) = &submission_error {
                    *outcome = protocol::wire::RecordingOutcome::FailedIncomplete;
                    *error = Some(message.clone());
                }
                let stats = recorder.stats();
                if stats.phase == NativeRecordingPhase::Failed
                    && *outcome == protocol::wire::RecordingOutcome::Unknown
                {
                    *outcome = protocol::wire::RecordingOutcome::FailedIncomplete;
                }
                if stats.error.is_some() {
                    *error = stats.error;
                }
                submission_error
            }
            SyntheticRecording::Idle
            | SyntheticRecording::Finalized { .. }
            | SyntheticRecording::Failed { .. } => None,
        };
        if let Some(error) = submission_error {
            self.send_error("recording", &error)?;
        }
        let positive = batch.events.iter().filter(|event| event.on).count() as u64;
        self.total_events = self.total_events.saturating_add(batch.events.len() as u64);
        self.positive_events = self.positive_events.saturating_add(positive);
        self.negative_events = self
            .negative_events
            .saturating_add(batch.events.len() as u64 - positive);
        self.trigger_count = self
            .trigger_count
            .saturating_add(batch.triggers.len() as u64);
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
            .send_control(&protocol::configuration_state_packet(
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
        let elapsed = self.started.elapsed().as_secs_f64().max(0.001);
        let total_rate = self.total_events as f64 / elapsed;
        let positive_rate = self.positive_events as f64 / elapsed;
        let negative_rate = self.negative_events as f64 / elapsed;
        let recording = self.recording.view();
        let recording = protocol::RecordingDiagnosticsView {
            phase: recording.phase,
            path: recording.path.as_deref(),
            bytes_written: recording.bytes,
            events_written: recording.events,
            triggers_written: recording.triggers,
            queue_bytes: recording.queue_bytes,
            finalized: recording.finalized,
            error: recording.error.as_deref(),
            outcome: recording.outcome,
        };
        self.diagnostic_sequence = self.diagnostic_sequence.saturating_add(1);
        self.output
            .send_control(&protocol::diagnostics_packet_with_recording(
                &protocol::ReplayDiagnostics {
                    session_generation: self.generation,
                    diagnostic_sequence: self.diagnostic_sequence,
                    sensor_clock_us: self.next_batch.saturating_sub(1) * 20_000,
                    total_events: self.total_events,
                    positive_events: self.positive_events,
                    negative_events: self.negative_events,
                    total_rate_hz: total_rate,
                    positive_rate_hz: positive_rate,
                    negative_rate_hz: negative_rate,
                    preview_sequence: 0,
                    preview_fps: self.target_fps,
                    accumulation_ms: self.accumulation_ms,
                    preview_paused: self.preview_state.is_paused(),
                    skipped_batches: 0,
                    processing_ms: 0.0,
                },
                recording,
            )?)
    }

    fn send_error(&mut self, category: &str, message: &str) -> Result<(), String> {
        self.output
            .send_control(&protocol::session_error(category, message)?)
    }

    fn finish_recording(&mut self) -> Option<String> {
        let current = std::mem::take(&mut self.recording);
        let SyntheticRecording::Active { recorder, path, .. } = current else {
            self.recording = current;
            return None;
        };
        let stats = recorder.stats();
        match recorder.finish() {
            Ok(receipt) => {
                self.recording = SyntheticRecording::Finalized {
                    path,
                    events: receipt.events_written,
                    triggers: receipt.triggers_written,
                    bytes: receipt.bytes_written,
                };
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

fn export_receipt(receipt: replay_clip::ClipReceipt) -> protocol::ExportReceipt {
    protocol::ExportReceipt {
        clip_type: match receipt.clip_type {
            replay_clip::ClipMode::OriginalEvents => protocol::wire::ClipExportMode::OriginalEvents,
            replay_clip::ClipMode::FilteredDerived => {
                protocol::wire::ClipExportMode::FilteredDerived
            }
        },
        input_path: receipt.input_identity.path,
        input_device: receipt.input_identity.device,
        input_inode: receipt.input_identity.inode,
        input_size_bytes: receipt.input_identity.size_bytes,
        input_modified_ns: receipt.input_identity.modified_ns,
        input_capture_id: receipt.input_identity.capture_id,
        output_path: receipt.output_path.to_string_lossy().into_owned(),
        start_sensor_time_us: receipt.start_sensor_time_us,
        end_sensor_time_us_exclusive: receipt.end_sensor_time_us_exclusive,
        events_written: receipt.events_written,
        triggers_written: receipt.triggers_written,
        decoded_sensor_bytes: receipt.decoded_sensor_bytes,
        output_payload_bytes: receipt.output_payload_bytes,
        output_file_bytes: receipt.output_file_bytes,
        applied_filters_json: receipt.applied_filters_json,
    }
}

fn decode_device(info: &NativeReplayInfo) -> Result<Option<protocol::DeviceInfo>, String> {
    let Some(bytes) = info.device_attachment.as_deref() else {
        return Ok(None);
    };
    let device = protocol::decode_device_attachment(bytes)?;
    if device.width != info.geometry.width || device.height != info.geometry.height {
        return Err("MCAP device attachment geometry disagrees with run_stats".to_owned());
    }
    Ok(Some(device))
}

fn new_preview(info: &NativeReplayInfo, accumulation_ms: u32) -> Result<NativePreview, String> {
    NativePreview::new_with_config(
        info.geometry.width,
        info.geometry.height,
        accumulation_ms,
        PreviewConfig {
            resolution: PreviewResolution::LongestEdge(MAX_NATIVE_PREVIEW_EDGE),
            accumulator: PreviewAccumulator::Cpu,
            memory_limit_bytes: MAX_PREVIEW_MEMORY_BYTES,
        },
    )
}

fn empty_batch() -> NativeBatch {
    NativeBatch {
        events: Vec::new(),
        triggers: Vec::new(),
        sensor_clock_us: 0,
        received_at: Instant::now(),
        health: None,
    }
}

fn session_generation() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos().min(u64::MAX as u128) as u64)
        .unwrap_or(1)
        .max(1)
}

fn frame_interval(fps: f64) -> Duration {
    Duration::from_secs_f64(1.0 / fps.max(1.0))
}

struct ActiveExport {
    request_id: u64,
    cancel: Arc<AtomicBool>,
    finished: Receiver<u64>,
    handle: Option<thread::JoinHandle<()>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Playback {
    #[default]
    Paused,
    Playing,
}

impl Playback {
    fn from_playing(playing: bool) -> Self {
        if playing { Self::Playing } else { Self::Paused }
    }

    fn is_playing(self) -> bool {
        matches!(self, Self::Playing)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PreviewMode {
    #[default]
    Running,
    Paused,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PreviewData {
    #[default]
    Empty,
    Clean,
    Dirty,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ImmediateFrame {
    #[default]
    NotRequested,
    Requested,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SourceState {
    #[default]
    Active,
    Exhausted,
}

#[derive(Default)]
struct PreviewRuntime {
    mode: PreviewMode,
    data: PreviewData,
}

impl PreviewRuntime {
    fn is_paused(&self) -> bool {
        matches!(self.mode, PreviewMode::Paused)
    }

    fn pause(&mut self) {
        self.mode = PreviewMode::Paused;
    }

    fn resume(&mut self) {
        self.mode = PreviewMode::Running;
    }

    fn has_data(&self) -> bool {
        !matches!(self.data, PreviewData::Empty)
    }

    fn set_data(&mut self, ready: bool) {
        self.data = if ready {
            PreviewData::Clean
        } else {
            PreviewData::Empty
        };
    }

    fn is_dirty(&self) -> bool {
        matches!(self.data, PreviewData::Dirty)
    }

    fn mark_dirty(&mut self) {
        if self.has_data() {
            self.data = PreviewData::Dirty;
        }
    }

    fn clear_dirty(&mut self) {
        if self.is_dirty() {
            self.data = PreviewData::Clean;
        }
    }
}

struct Worker {
    reader: NativeReplayReader,
    preview: NativePreview,
    filter_pipeline: EventFilterPipeline,
    filters: Vec<FilterSpec>,
    filters_bypassed: bool,
    filter_counts: Option<FilterCounts>,
    active_export: Option<ActiveExport>,
    output: OutputBus,
    generation: u64,
    source_path: PathBuf,
    source_label: String,
    start_us: u64,
    end_us: u64,
    playback_start_us: u64,
    playback_end_us: u64,
    playback_loop: bool,
    width: u32,
    height: u32,
    cursor_us: u64,
    delivered_endpoint_us: Option<u64>,
    playback: Playback,
    preview_state: PreviewRuntime,
    rate: f64,
    pacing_anchor_us: u64,
    pacing_anchor_at: Instant,
    next_frame_at: Instant,
    frame_interval: Duration,
    visualization: VisualizationSettings,
    target_fps: f64,
    accumulation_ms: u32,
    immediate: ImmediateFrame,
    source: SourceState,
    navigation_generation: u64,
    total_events: u64,
    positive_events: u64,
    negative_events: u64,
    total_triggers: u64,
    selection: PlaybackSelection,
    rate_window_start_us: Option<u64>,
    rate_window_events: u64,
    rate_window_positive: u64,
    rate_window_negative: u64,
    skipped_batches: u64,
    processing_ms: f64,
    batch: NativeBatch,
    last_configuration_request_id: u64,
    last_error: Option<String>,
    diagnostic_sequence: u64,
    wake_counters: WakeCounters,
    piezo_samples: Vec<PiezoSample>,
    piezo_index: usize,
    piezo_first_sensor_us: Option<u64>,
    piezo_last_frame_us: Option<u64>,
}

impl Worker {
    fn send_initial_messages(
        &mut self,
        device: Option<&protocol::DeviceInfo>,
        generation: u64,
    ) -> Result<(), String> {
        self.output
            .send_control(&protocol::session_ready(device, 0)?)?;
        let snapshot = self.snapshot();
        self.output
            .send_control(&protocol::replay_ready(generation, &snapshot)?)?;
        self.output
            .send_control(&protocol::configuration_state_packet(
                &ConfigurationStatePacket {
                    session_generation: generation,
                    request_id: protocol::INITIAL_CONFIGURATION_REQUEST_ID,
                    outcome: ConfigurationOutcome::Initial,
                    visualization: self.visualization,
                    error: None,
                },
            )?)?;
        self.send_diagnostics()
    }

    fn run(&mut self, controls: &Receiver<ControlEvent>) -> Result<(), String> {
        loop {
            if self.should_loop_now() {
                if preview_frame_pending(&self.preview_state) {
                    self.emit_frame()?;
                }
                let (start_us, _) = self.playback_range();
                self.loop_to(start_us)?;
            }
            self.poll_export();
            self.reader.poll_index();
            if let Some(error) = self.output.failed() {
                self.last_error = Some(error);
                break;
            }
            let mut stop = false;
            loop {
                match controls.try_recv() {
                    Ok(event) => match self.handle_event(event)? {
                        EventAction::Continue => {}
                        EventAction::Stop => {
                            stop = true;
                            break;
                        }
                    },
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        stop = true;
                        break;
                    }
                }
            }
            if stop {
                break;
            }
            if self.should_emit_frame() {
                self.emit_frame()?;
            }
            let should_read = self.source != SourceState::Exhausted
                && (self.playback.is_playing() || self.immediate == ImmediateFrame::Requested);
            if should_read {
                match self.reader.read_batch_into(&mut self.batch) {
                    Ok(true) => {
                        let (playback_start_us, playback_end_us) = self.active_playback_bounds();
                        if self.playback_loop && self.batch.sensor_clock_us < playback_start_us {
                            continue;
                        }
                        let endpoint_us = self.batch.sensor_clock_us.min(playback_end_us);
                        let navigation_before = self.navigation_generation;
                        let mut outcome = self.wait_for_pacing(endpoint_us, controls)?;
                        while outcome == WaitOutcome::FrameDue {
                            self.emit_frame()?;
                            outcome = self.wait_for_pacing(endpoint_us, controls)?;
                        }
                        match outcome {
                            WaitOutcome::Ready => {
                                if navigation_before == self.navigation_generation {
                                    self.accept_batch()?;
                                }
                            }
                            WaitOutcome::Interrupted => {}
                            WaitOutcome::Stop => break,
                            WaitOutcome::FrameDue => unreachable!(),
                        }
                    }
                    Ok(false) => {
                        self.source = SourceState::Exhausted;
                    }
                    Err(error) => {
                        let message = format!("replay read failed: {error}");
                        self.fail("acquisition", &message)?;
                        break;
                    }
                }
            }
            if self.immediate == ImmediateFrame::Requested
                && !self.preview_state.has_data()
                && (self.preview_state.is_paused() || self.source == SourceState::Exhausted)
            {
                self.immediate = ImmediateFrame::NotRequested;
            }
            if self.playback_loop
                && self.playback.is_playing()
                && self.cursor_us >= self.playback_range().1
            {
                self.source = SourceState::Exhausted;
            }
            let plan = self.wait_plan(Instant::now());
            if plan == WaitPlan::Immediate {
                self.wake_counters.immediate_rounds =
                    self.wake_counters.immediate_rounds.saturating_add(1);
                continue;
            }
            match wait_for_control(controls, plan, &mut self.wake_counters) {
                WaitWake::Control(event) => match self.handle_event(*event)? {
                    EventAction::Continue => {}
                    EventAction::Stop => break,
                },
                WaitWake::Deadline => {}
                WaitWake::Disconnected => break,
            }
        }
        Ok(())
    }

    fn wait_for_pacing(
        &mut self,
        endpoint_us: u64,
        controls: &Receiver<ControlEvent>,
    ) -> Result<WaitOutcome, String> {
        if !self.playback.is_playing() {
            return Ok(WaitOutcome::Ready);
        }
        let navigation_before = self.navigation_generation;
        loop {
            let now = Instant::now();
            let pacing_deadline = self.pacing_deadline(endpoint_us);
            if now >= pacing_deadline || !self.playback.is_playing() {
                return Ok(WaitOutcome::Ready);
            }
            if self.should_emit_frame_at(now) {
                return Ok(WaitOutcome::FrameDue);
            }
            let deadline = self.pacing_wait_deadline(pacing_deadline);
            let plan = WaitPlan::from_deadline(deadline, now);
            match wait_for_control(controls, plan, &mut self.wake_counters) {
                WaitWake::Control(event) => {
                    if self.handle_event(*event)? == EventAction::Stop {
                        return Ok(WaitOutcome::Stop);
                    }
                    if navigation_before != self.navigation_generation {
                        return Ok(WaitOutcome::Interrupted);
                    }
                }
                WaitWake::Deadline => {}
                WaitWake::Disconnected => return Ok(WaitOutcome::Stop),
            }
        }
    }

    fn pacing_deadline(&self, endpoint_us: u64) -> Instant {
        pacing_deadline(
            self.pacing_anchor_at,
            self.pacing_anchor_us,
            endpoint_us,
            self.rate,
        )
    }

    fn pacing_wait_deadline(&self, pacing_deadline: Instant) -> Instant {
        if preview_frame_pending(&self.preview_state) {
            self.next_frame_at.min(pacing_deadline)
        } else {
            pacing_deadline
        }
    }

    fn wait_plan(&self, now: Instant) -> WaitPlan {
        replay_wait_plan(
            self.immediate,
            self.playback,
            self.playback_loop,
            self.source,
            &self.preview_state,
            self.next_frame_at,
            now,
        )
    }

    fn should_emit_frame(&self) -> bool {
        self.should_emit_frame_at(Instant::now())
    }

    fn should_emit_frame_at(&self, now: Instant) -> bool {
        frame_due(&self.preview_state, self.immediate, self.next_frame_at, now)
    }

    fn accept_batch(&mut self) -> Result<(), String> {
        let (playback_start_us, playback_end_us) = self.active_playback_bounds();
        if self.playback_loop {
            self.batch
                .events
                .retain(|event| event.t_us >= playback_start_us && event.t_us <= playback_end_us);
            self.batch.triggers.retain(|trigger| {
                trigger.t_us >= playback_start_us && trigger.t_us <= playback_end_us
            });
            self.batch.sensor_clock_us = self
                .batch
                .sensor_clock_us
                .clamp(playback_start_us, playback_end_us);
        } else if self.batch.sensor_clock_us > playback_end_us {
            self.batch
                .events
                .retain(|event| event.t_us <= playback_end_us);
            self.batch
                .triggers
                .retain(|trigger| trigger.t_us <= playback_end_us);
            self.batch.sensor_clock_us = playback_end_us;
        }
        self.apply_current_filters()?;
        let clock_us = self.batch.sensor_clock_us;
        if let Some(first) = self
            .batch
            .events
            .first()
            .map(|event| event.t_us)
            .or_else(|| self.batch.triggers.first().map(|trigger| trigger.t_us))
        {
            self.rate_window_start_us.get_or_insert(first);
        }
        self.total_events = self
            .total_events
            .saturating_add(self.batch.events.len() as u64);
        self.total_triggers = self
            .total_triggers
            .saturating_add(self.batch.triggers.len() as u64);
        let positive = self.batch.events.iter().filter(|event| event.on).count() as u64;
        self.positive_events = self.positive_events.saturating_add(positive);
        self.negative_events = self
            .negative_events
            .saturating_add(self.batch.events.len() as u64 - positive);
        self.rate_window_events = self
            .rate_window_events
            .saturating_add(self.batch.events.len() as u64);
        self.rate_window_positive = self.rate_window_positive.saturating_add(positive);
        self.rate_window_negative = self
            .rate_window_negative
            .saturating_add(self.batch.events.len() as u64 - positive);
        if self.preview_state.is_paused() {
            self.skipped_batches = self.skipped_batches.saturating_add(1);
        } else {
            self.preview
                .update(&self.batch)
                .map_err(|error| format!("preview update failed: {error}"))?;
            self.preview_state.set_data(true);
            self.preview_state.mark_dirty();
        }
        self.delivered_endpoint_us = Some(clock_us);
        if self.playback.is_playing() {
            self.cursor_us = clock_us;
        }
        Ok(())
    }

    fn emit_frame(&mut self) -> Result<(), String> {
        if !self.preview_state.has_data() {
            self.immediate = ImmediateFrame::NotRequested;
            return Ok(());
        }
        let started = Instant::now();
        let mut frame = self
            .preview
            .frame()
            .map_err(|error| format!("preview frame failed: {error}"))?;
        if self.immediate == ImmediateFrame::Requested
            || frame.sensor_clock_us < self.start_us
            || frame.sensor_clock_us > self.end_us
        {
            frame.sensor_clock_us = self.cursor_us;
        }
        if self.playback_loop {
            let (start_us, end_us) = self.playback_range();
            frame.sensor_clock_us = frame.sensor_clock_us.clamp(start_us, end_us);
        }
        let packet = protocol::frame_packet(&frame)?;
        self.output.send_frame(packet)?;
        self.emit_piezo(frame.sensor_clock_us)?;
        self.processing_ms = started.elapsed().as_secs_f64() * 1_000.0;
        self.preview_state.clear_dirty();
        self.immediate = ImmediateFrame::NotRequested;
        self.next_frame_at = started + self.frame_interval;
        self.wake_counters.frames_emitted = self.wake_counters.frames_emitted.saturating_add(1);
        self.send_diagnostics()
    }

    fn emit_piezo(&mut self, sensor_clock_us: u64) -> Result<(), String> {
        if self.piezo_samples.is_empty() {
            return Ok(());
        }
        if self
            .piezo_last_frame_us
            .is_some_and(|last| sensor_clock_us < last.saturating_sub(1_000_000))
        {
            self.piezo_index = 0;
            self.piezo_first_sensor_us = None;
        }
        self.piezo_last_frame_us = Some(sensor_clock_us);
        let first_sensor_us = *self.piezo_first_sensor_us.get_or_insert(sensor_clock_us);
        let first_host_ns = self
            .piezo_samples
            .first()
            .map_or(0, |sample| sample.host_mono_ns);
        let due_host_ns = first_host_ns.saturating_add(
            sensor_clock_us
                .saturating_sub(first_sensor_us)
                .saturating_mul(1_000),
        );
        let mut batch: Vec<PiezoSample> = Vec::new();
        while self.piezo_index < self.piezo_samples.len()
            && self.piezo_samples[self.piezo_index].host_mono_ns <= due_host_ns
            && batch.len() < 1024
        {
            batch.push(self.piezo_samples[self.piezo_index]);
            self.piezo_index += 1;
        }
        if batch.is_empty() {
            return Ok(());
        }
        let packet = capture_protocol_core::encode_piezo_batch(&PiezoBatch { samples: batch })
            .map_err(|error| format!("piezo packet failed: {error}"))?;
        self.output.send_piezo(packet)
    }

    fn handle_event(&mut self, event: ControlEvent) -> Result<EventAction, String> {
        match event {
            ControlEvent::Eof => Ok(EventAction::Stop),
            ControlEvent::OutputFailed(message) => {
                self.last_error = Some(message);
                Ok(EventAction::Stop)
            }
            ControlEvent::ExportFinished(_) => Ok(EventAction::Continue),
            ControlEvent::Error(error) => {
                self.send_error(error.category, &error.message)?;
                if error.fatal {
                    Ok(EventAction::Stop)
                } else {
                    Ok(EventAction::Continue)
                }
            }
            ControlEvent::Message(ControlMessage::Command(command)) => match command.kind {
                CommandKind::StartRecording => {
                    self.send_error("recording", "recording is unavailable during replay")?;
                    Ok(EventAction::Continue)
                }
                CommandKind::StopRecording => Ok(EventAction::Continue),
                CommandKind::PausePreview => {
                    self.preview_state.pause();
                    self.immediate = ImmediateFrame::NotRequested;
                    self.send_diagnostics()?;
                    Ok(EventAction::Continue)
                }
                CommandKind::ResumePreview => {
                    self.preview_state.resume();
                    self.immediate = ImmediateFrame::Requested;
                    self.send_diagnostics()?;
                    Ok(EventAction::Continue)
                }
                CommandKind::Shutdown => Ok(EventAction::Stop),
                CommandKind::EnableRerun | CommandKind::DisableRerun => {
                    self.send_error(
                        "visualization",
                        "Rerun controls are not implemented in the native replay worker",
                    )?;
                    Ok(EventAction::Continue)
                }
                CommandKind::StartHotPixelBaseline | CommandKind::StopHotPixelBaseline => {
                    self.send_error(
                        "hot_pixel",
                        "hot-pixel baselines require a live camera source",
                    )?;
                    Ok(EventAction::Continue)
                }
            },
            ControlEvent::Message(ControlMessage::Configuration(request)) => {
                self.handle_configuration(request)?;
                Ok(EventAction::Continue)
            }
            ControlEvent::Message(ControlMessage::Replay(command)) => {
                self.handle_replay(command)?;
                Ok(EventAction::Continue)
            }
            ControlEvent::Message(ControlMessage::ExportCancel {
                generation,
                request_id,
            }) => {
                if generation == self.generation
                    && let Some(active) = self.active_export.as_ref()
                    && active.request_id == request_id
                {
                    active.cancel.store(true, Ordering::Release);
                }
                Ok(EventAction::Continue)
            }
        }
    }

    fn handle_configuration(&mut self, request: DisplayConfigurationRequest) -> Result<(), String> {
        if request.session_generation != self.generation {
            self.send_error("configuration", "configuration session generation is stale")?;
            return Ok(());
        }
        if request.request_id <= self.last_configuration_request_id {
            self.send_error("configuration", "configuration request id is stale")?;
            return Ok(());
        }
        self.last_configuration_request_id = request.request_id;
        if !request.runtime_state_unchanged {
            self.send_configuration(
                request.request_id,
                ConfigurationOutcome::Rejected,
                self.visualization,
                Some("display-only request cannot change sensor, transport, or recording state"),
            )?;
            return Ok(());
        }
        if request.visualization == self.visualization {
            self.send_configuration(
                request.request_id,
                ConfigurationOutcome::Rejected,
                self.visualization,
                Some("sensor configuration is unavailable for replay"),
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
                ConfigurationOutcome::Rejected,
                self.visualization,
                Some("display accumulation is outside preview bounds"),
            )?;
            return Ok(());
        }
        self.visualization = request.visualization;
        self.accumulation_ms = request.visualization.accumulation_ms;
        self.target_fps = f64::from(request.visualization.target_fps);
        self.frame_interval = frame_interval(self.target_fps);
        self.next_frame_at = Instant::now();
        self.immediate = ImmediateFrame::Requested;
        self.send_configuration(
            request.request_id,
            ConfigurationOutcome::Applied,
            self.visualization,
            None,
        )?;
        self.send_diagnostics()
    }

    fn handle_replay(&mut self, command: ReplayCommand) -> Result<(), String> {
        let ReplayCommand {
            generation,
            request_id,
            source_generation,
            input_path,
            operation,
        } = command;
        if generation != self.generation {
            return self.send_rejected(
                generation,
                request_id,
                "replay session generation is stale",
            );
        }
        if source_generation != 0 && source_generation != self.generation {
            return self.send_rejected(generation, request_id, "replay source generation is stale");
        }
        let Some(input_path) = input_path.as_deref() else {
            return self.send_rejected(
                generation,
                request_id,
                "replay request source path is missing",
            );
        };
        let requested_path = Path::new(input_path);
        let canonical = requested_path
            .canonicalize()
            .unwrap_or_else(|_| requested_path.to_path_buf());
        if !matches!(operation, ReplayOperation::RelocateSource) && canonical != self.source_path {
            return self.send_rejected(
                generation,
                request_id,
                "replay request source path does not match the active recording",
            );
        }
        match operation {
            ReplayOperation::SetPlaybackLoop { enabled } => {
                self.playback_loop = enabled;
                if enabled {
                    let (start_us, end_us) = self.playback_range();
                    if self.playback.is_playing()
                        && (self.cursor_us < start_us
                            || self.cursor_us >= end_us
                            || self.source == SourceState::Exhausted)
                    {
                        return self.apply_seek(request_id, start_us, start_us);
                    }
                } else if self.source == SourceState::Exhausted
                    && self.cursor_us < self.playback_end_us
                {
                    return self.apply_seek(request_id, self.cursor_us, self.cursor_us);
                }
                self.send_applied(request_id, false)
            }
            ReplayOperation::SetPlayback { playing } => {
                let (playback_start_us, playback_end_us) = self.active_playback_bounds();
                if playing
                    && (self.source == SourceState::Exhausted
                        || self.cursor_us >= playback_end_us
                        || (self.playback_loop && self.cursor_us < playback_start_us))
                {
                    self.playback = Playback::Playing;
                    return self.apply_seek(request_id, playback_start_us, playback_start_us);
                }
                self.playback = Playback::from_playing(playing);
                if self.playback.is_playing() {
                    self.reset_pacing();
                    self.immediate = ImmediateFrame::Requested;
                }
                self.send_applied(request_id, false)
            }
            ReplayOperation::SetRate { rate } => {
                if !rate.is_finite()
                    || !(protocol::MIN_PLAYBACK_RATE..=protocol::MAX_PLAYBACK_RATE).contains(&rate)
                {
                    return self.send_rejected(
                        generation,
                        request_id,
                        "playback rate is outside the supported range",
                    );
                }
                self.rate = rate;
                self.reset_pacing();
                self.send_applied(request_id, false)
            }
            ReplayOperation::Seek { sensor_time_us } => {
                self.apply_seek(request_id, sensor_time_us, sensor_time_us)
            }
            ReplayOperation::StepBackward {
                from_sensor_time_us,
                to_sensor_time_us,
            } => self.apply_step(request_id, false, from_sensor_time_us, to_sensor_time_us),
            ReplayOperation::StepForward {
                from_sensor_time_us,
                to_sensor_time_us,
            } => self.apply_step(request_id, true, from_sensor_time_us, to_sensor_time_us),
            ReplayOperation::SetInPoint { sensor_time_us } => {
                if !(self.start_us..=self.end_us).contains(&sensor_time_us) {
                    return self.send_rejected(
                        generation,
                        request_id,
                        "sensor time is outside the indexed recording bounds",
                    );
                }
                let selection = match self.selection.with_in_point(sensor_time_us) {
                    Ok(selection) => selection,
                    Err(_) => {
                        return self.send_rejected(
                            generation,
                            request_id,
                            "in point must precede the exclusive out point",
                        );
                    }
                };
                self.selection = selection;
                if self.playback_loop && self.playback.is_playing() {
                    let (start_us, end_us) = self.playback_range();
                    if self.cursor_us < start_us
                        || self.cursor_us >= end_us
                        || self.source == SourceState::Exhausted
                    {
                        return self.apply_seek(request_id, start_us, start_us);
                    }
                }
                self.send_applied(request_id, false)
            }
            ReplayOperation::SetOutPoint { end_us_exclusive } => {
                if !(self.start_us < end_us_exclusive
                    && end_us_exclusive <= self.end_us.saturating_add(1))
                {
                    return self.send_rejected(
                        generation,
                        request_id,
                        "exclusive out point is outside the sensor-time range",
                    );
                }
                let selection = match self.selection.with_out_point_exclusive(end_us_exclusive) {
                    Ok(selection) => selection,
                    Err(_) => {
                        return self.send_rejected(
                            generation,
                            request_id,
                            "exclusive out point must follow the in point",
                        );
                    }
                };
                self.selection = selection;
                if self.playback_loop && self.playback.is_playing() {
                    let (start_us, end_us) = self.playback_range();
                    if self.cursor_us < start_us
                        || self.cursor_us >= end_us
                        || self.source == SourceState::Exhausted
                    {
                        return self.apply_seek(request_id, start_us, start_us);
                    }
                }
                self.send_applied(request_id, false)
            }
            ReplayOperation::SetRange {
                start_us,
                end_us_exclusive,
            } => {
                if !(self.start_us <= start_us
                    && start_us < end_us_exclusive
                    && end_us_exclusive <= self.end_us.saturating_add(1))
                {
                    return self.send_rejected(
                        generation,
                        request_id,
                        "half-open range must be nonempty and inside the indexed recording",
                    );
                }
                self.selection = PlaybackSelection::Committed(
                    protocol::SensorTimeRange::new(start_us, end_us_exclusive)
                        .map_err(|error| format!("invalid replay range: {error}"))?,
                );
                self.send_applied(request_id, false)
            }
            ReplayOperation::SelectRange {
                start_us,
                end_us_exclusive,
            } => {
                if !(self.start_us <= start_us
                    && start_us < end_us_exclusive
                    && end_us_exclusive <= self.end_us.saturating_add(1))
                {
                    return self.send_rejected(
                        generation,
                        request_id,
                        "half-open range must be nonempty and inside the indexed recording",
                    );
                }
                self.selection = PlaybackSelection::Committed(
                    protocol::SensorTimeRange::new(start_us, end_us_exclusive)
                        .map_err(|error| format!("invalid replay range: {error}"))?,
                );
                self.apply_seek(request_id, start_us, start_us)
            }
            ReplayOperation::SetFilters {
                filters,
                preserve_original_events,
            } => {
                if !preserve_original_events {
                    return self.send_rejected(
                        generation,
                        request_id,
                        "replay filters cannot replace original source events",
                    );
                }
                if let Err(error) = self.filter_pipeline.configure(filters.clone()) {
                    return self.send_rejected(generation, request_id, &error);
                }
                self.filters = filters;
                self.filter_counts = None;
                self.refresh_after_filter_change(request_id)
            }
            ReplayOperation::SetBypass {
                bypassed,
                preserve_original_events,
            } => {
                if !preserve_original_events {
                    return self.send_rejected(
                        generation,
                        request_id,
                        "filter bypass cannot replace original source events",
                    );
                }
                let configured = if bypassed {
                    Vec::new()
                } else {
                    self.filters.clone()
                };
                if let Err(error) = self.filter_pipeline.configure(configured) {
                    return self.send_rejected(generation, request_id, &error);
                }
                self.filters_bypassed = bypassed;
                self.filter_counts = None;
                self.refresh_after_filter_change(request_id)
            }
            ReplayOperation::ResetFilters {
                preserve_original_events,
            } => {
                if !preserve_original_events {
                    return self.send_rejected(
                        generation,
                        request_id,
                        "filter reset cannot replace original source events",
                    );
                }
                if let Err(error) = self.filter_pipeline.configure(Vec::new()) {
                    return self.send_rejected(generation, request_id, &error);
                }
                self.filters.clear();
                self.filters_bypassed = false;
                self.filter_counts = None;
                self.refresh_after_filter_change(request_id)
            }
            ReplayOperation::ExportClip {
                start_us,
                end_us_exclusive,
                clip_mode,
                output_path,
                filters,
            } => self.start_export(
                request_id,
                source_generation,
                start_us,
                end_us_exclusive,
                clip_mode,
                output_path.as_deref(),
                &filters,
            ),
            ReplayOperation::RelocateSource => self.relocate_source(request_id, requested_path),
        }
    }

    fn apply_step(
        &mut self,
        request_id: u64,
        forward: bool,
        from_sensor_time_us: u64,
        to_sensor_time_us: u64,
    ) -> Result<(), String> {
        let targets = self.reader.step_targets(self.cursor_us);
        let target = if forward {
            targets.next_us
        } else {
            targets.previous_us
        };
        if from_sensor_time_us != self.cursor_us || target != Some(to_sensor_time_us) {
            return self.send_rejected(
                self.generation,
                request_id,
                "step source or target does not match the acknowledged timeline",
            );
        }
        let target = target.expect("validated step target");
        self.apply_seek(request_id, target, target)
    }

    fn relocate_source(&mut self, request_id: u64, requested_path: &Path) -> Result<(), String> {
        if self.active_export.is_some() {
            return self.send_rejected(
                self.generation,
                request_id,
                "cannot relocate the replay source while a clip export is active",
            );
        }
        let mut reader = match NativeReplayReader::open(requested_path) {
            Ok(reader) => reader,
            Err(error) => {
                return self.send_rejected(
                    self.generation,
                    request_id,
                    &format!("replay source relocation failed: {error}"),
                );
            }
        };
        let info = reader.info();
        if info.geometry.width != self.width
            || info.geometry.height != self.height
            || info.sensor_start_us != self.start_us
            || info.sensor_end_us != self.end_us
        {
            return self.send_rejected(
                self.generation,
                request_id,
                "relocated recording does not match the active replay source",
            );
        }
        let source_path = std::fs::canonicalize(&info.path).unwrap_or_else(|_| info.path.clone());
        let source_label = source_path.to_string_lossy().into_owned();
        let cursor_us = self.cursor_us.clamp(self.start_us, self.end_us);
        if let Err(error) = reader.seek(cursor_us) {
            return self.send_rejected(
                self.generation,
                request_id,
                &format!("replay seek failed: {error}"),
            );
        }
        self.reader = reader;
        self.source_path = source_path;
        self.source_label = source_label;
        self.filter_pipeline.reset();
        self.preview.reset();
        self.preview_state.set_data(false);
        self.cursor_us = cursor_us;
        self.delivered_endpoint_us = Some(cursor_us);
        self.source = SourceState::Active;
        self.immediate = ImmediateFrame::Requested;
        self.navigation_generation = self.navigation_generation.saturating_add(1);
        self.reset_rate_window();
        self.reset_pacing();
        self.send_applied(request_id, false)
    }

    fn active_playback_bounds(&self) -> (u64, u64) {
        if self.playback_loop {
            self.playback_range()
        } else {
            (self.playback_start_us, self.playback_end_us)
        }
    }

    fn should_loop_now(&self) -> bool {
        self.playback_loop && self.playback.is_playing() && self.source == SourceState::Exhausted
    }

    fn playback_range(&self) -> (u64, u64) {
        let start_us = self
            .selection
            .in_point_us()
            .unwrap_or(self.playback_start_us)
            .clamp(self.start_us, self.end_us);
        let end_us = self
            .selection
            .out_point_us_exclusive()
            .map(|end| end.saturating_sub(1))
            .unwrap_or(self.playback_end_us)
            .clamp(start_us, self.end_us);
        (start_us, end_us)
    }

    fn loop_to(&mut self, start_us: u64) -> Result<(), String> {
        if let Err(error) = self.reader.seek(start_us) {
            return Err(format!("replay loop seek failed: {error}"));
        }
        self.filter_pipeline.reset();
        self.preview.reset();
        self.preview_state.set_data(false);
        self.output.discard_frame();
        self.cursor_us = start_us;
        self.delivered_endpoint_us = Some(start_us);
        self.source = SourceState::Active;
        self.immediate = ImmediateFrame::NotRequested;
        self.navigation_generation = self.navigation_generation.saturating_add(1);
        self.reset_rate_window();
        self.reset_pacing();
        Ok(())
    }

    fn apply_seek(
        &mut self,
        request_id: u64,
        target_us: u64,
        acknowledged_us: u64,
    ) -> Result<(), String> {
        if !(self.start_us..=self.end_us).contains(&target_us) {
            return self.send_rejected(
                self.generation,
                request_id,
                "sensor time is outside the indexed recording bounds",
            );
        }
        if let Err(error) = self.reader.seek(target_us) {
            return self.send_rejected(
                self.generation,
                request_id,
                &format!("replay seek failed: {error}"),
            );
        }
        self.filter_pipeline.reset();
        self.preview.reset();
        self.preview_state.set_data(false);
        self.output.discard_frame();
        self.cursor_us = acknowledged_us;
        self.delivered_endpoint_us = Some(acknowledged_us);
        self.source = SourceState::Active;
        self.immediate = ImmediateFrame::Requested;
        self.navigation_generation = self.navigation_generation.saturating_add(1);
        self.reset_rate_window();
        self.reset_pacing();
        self.send_applied(request_id, true)
    }

    fn refresh_after_filter_change(&mut self, request_id: u64) -> Result<(), String> {
        if let Err(error) = self.reader.seek(self.cursor_us) {
            return self.send_rejected(
                self.generation,
                request_id,
                &format!("replay seek failed: {error}"),
            );
        }
        self.filter_pipeline.reset();
        self.preview.reset();
        self.preview_state.set_data(false);
        self.output.discard_frame();
        self.source = SourceState::Active;
        self.delivered_endpoint_us = Some(self.cursor_us);
        match self.reader.read_batch_into(&mut self.batch) {
            Ok(true) => {
                self.apply_current_filters()?;
                if !self.preview_state.is_paused() {
                    self.preview
                        .update(&self.batch)
                        .map_err(|error| format!("preview update failed: {error}"))?;
                    self.preview_state.set_data(true);
                    self.preview_state.mark_dirty();
                }
                self.delivered_endpoint_us = Some(self.batch.sensor_clock_us);
            }
            Ok(false) => {}
            Err(error) => {
                return self.send_rejected(
                    self.generation,
                    request_id,
                    &format!("replay read failed: {error}"),
                );
            }
        }
        self.immediate = ImmediateFrame::Requested;
        self.navigation_generation = self.navigation_generation.saturating_add(1);
        self.reset_rate_window();
        self.reset_pacing();
        self.send_applied(request_id, true)
    }

    fn apply_current_filters(&mut self) -> Result<(), String> {
        let counts = self
            .filter_pipeline
            .apply(&mut self.batch.events, self.generation, false)?;
        self.filter_counts = if self.filters_bypassed {
            None
        } else {
            Some(counts)
        };
        Ok(())
    }

    fn send_applied(&mut self, request_id: u64, temporal_state_reset: bool) -> Result<(), String> {
        let snapshot = self.snapshot();
        let packet = protocol::replay_result(
            self.generation,
            request_id,
            true,
            temporal_state_reset,
            None,
            Some(&snapshot),
        )?;
        self.output.send_control(&packet)
    }

    #[allow(clippy::too_many_arguments)]
    fn start_export(
        &mut self,
        request_id: u64,
        source_generation: u64,
        start: u64,
        end: u64,
        clip_mode: protocol::wire::ClipExportMode,
        output: Option<&str>,
        requested_filters: &[FilterSpec],
    ) -> Result<(), String> {
        if self.active_export.is_some() {
            return self.send_rejected(
                self.generation,
                request_id,
                "another clip export is already in progress",
            );
        }
        let Some(output) = output.filter(|path| !path.is_empty()) else {
            return self.send_rejected(
                self.generation,
                request_id,
                "clip export requires an output path",
            );
        };
        if source_generation != 0 && source_generation != self.generation {
            return self.send_rejected(
                self.generation,
                request_id,
                "clip export source generation is stale",
            );
        }
        let mode = match clip_mode {
            protocol::wire::ClipExportMode::OriginalEvents => replay_clip::ClipMode::OriginalEvents,
            protocol::wire::ClipExportMode::FilteredDerived => {
                replay_clip::ClipMode::FilteredDerived
            }
            _ => {
                return self.send_rejected(
                    self.generation,
                    request_id,
                    "clip export mode is unknown",
                );
            }
        };
        if start < self.start_us || end <= start || end > self.end_us.saturating_add(1) {
            return self.send_rejected(
                self.generation,
                request_id,
                "clip range must be nonempty and inside the indexed recording",
            );
        }
        if mode == replay_clip::ClipMode::FilteredDerived && requested_filters.is_empty() {
            return self.send_rejected(
                self.generation,
                request_id,
                "filtered exports require at least one explicit filter",
            );
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let (finished_sender, finished) = mpsc::channel();
        let output_bus = self.output.clone();
        let wake = self.output.wake();
        let input = self.source_path.clone();
        let output_path = PathBuf::from(output);
        let filters = requested_filters.to_vec();
        let generation = self.generation;
        let cancel_thread = Arc::clone(&cancel);
        let handle = thread::Builder::new()
            .name("replay-clip-export".into())
            .spawn(move || {
                let mut last_progress = Instant::now() - Duration::from_secs(1);
                let result = replay_clip::export_clip(
                    &input,
                    &output_path,
                    start,
                    end,
                    mode,
                    &filters,
                    generation,
                    &cancel_thread,
                    |progress| {
                        if last_progress.elapsed() < Duration::from_millis(100) {
                            return;
                        }
                        last_progress = Instant::now();
                        let progress = protocol::ExportProgress {
                            input_events: progress.input_events,
                            input_triggers: progress.input_triggers,
                            selected_events: progress.selected_events,
                            selected_triggers: progress.selected_triggers,
                            decoded_sensor_bytes: progress.decoded_sensor_bytes,
                            output_payload_bytes: progress.output_payload_bytes,
                        };
                        if let Ok(packet) =
                            protocol::export_progress_packet(generation, request_id, &progress)
                        {
                            let _ = output_bus.send_control(&packet);
                        }
                    },
                );
                let packet = match result {
                    Ok(receipt) => {
                        let receipt = export_receipt(receipt);
                        protocol::replay_export_result(
                            generation,
                            request_id,
                            protocol::wire::ReplayAnalysisOutcomeKind::Exported,
                            None,
                            Some(&receipt),
                        )
                    }
                    Err(replay_clip::ClipError::Cancelled) => protocol::replay_export_result(
                        generation,
                        request_id,
                        protocol::wire::ReplayAnalysisOutcomeKind::ExportCancelled,
                        Some("clip export was cancelled"),
                        None,
                    ),
                    Err(replay_clip::ClipError::Rejected(message)) => {
                        protocol::replay_export_result(
                            generation,
                            request_id,
                            protocol::wire::ReplayAnalysisOutcomeKind::ExportFailed,
                            Some(&message),
                            None,
                        )
                    }
                };
                if let Ok(packet) = packet {
                    let _ = output_bus.send_control(&packet);
                }
                let _ = finished_sender.send(request_id);
                let _ = wake.send(ControlEvent::ExportFinished(request_id));
            })
            .map_err(|error| format!("cannot start clip export: {error}"))?;
        self.active_export = Some(ActiveExport {
            request_id,
            cancel,
            finished,
            handle: Some(handle),
        });
        Ok(())
    }

    fn poll_export(&mut self) {
        let Some(active) = self.active_export.as_mut() else {
            return;
        };
        let mut finished = false;
        while let Ok(request_id) = active.finished.try_recv() {
            if request_id == active.request_id {
                finished = true;
            }
        }
        if finished
            && let Some(mut active) = self.active_export.take()
            && let Some(handle) = active.handle.take()
        {
            let _ = handle.join();
        }
    }

    fn close_export(&mut self) {
        if let Some(mut active) = self.active_export.take() {
            active.cancel.store(true, Ordering::Release);
            if let Some(handle) = active.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn send_rejected(
        &mut self,
        generation: u64,
        request_id: u64,
        message: &str,
    ) -> Result<(), String> {
        self.output.send_control(&protocol::replay_result(
            generation,
            request_id,
            false,
            false,
            Some(message),
            None,
        )?)
    }

    fn snapshot(&self) -> ReplaySnapshot<'_> {
        let targets = self.reader.step_targets(self.cursor_us);
        ReplaySnapshot {
            source_path: &self.source_label,
            start_us: self.start_us,
            end_us_inclusive: self.end_us,
            cursor_us: self.cursor_us,
            playing: self.playback.is_playing(),
            playback_loop: self.playback_loop,
            previous_step_target_us: targets.previous_us,
            next_step_target_us: targets.next_us,
            width: self.width,
            height: self.height,
            rate: self.rate,
            playback: self.selection,
            filters: &self.filters,
            filters_bypassed: self.filters_bypassed,
            filter_counts: self.filter_counts.as_ref(),
            activity_on: &self.reader.info().activity_on,
            activity_off: &self.reader.info().activity_off,
        }
    }

    fn send_configuration(
        &self,
        request_id: u64,
        outcome: ConfigurationOutcome,
        visualization: VisualizationSettings,
        error: Option<&'static str>,
    ) -> Result<(), String> {
        self.output
            .send_control(&protocol::configuration_state_packet(
                &ConfigurationStatePacket {
                    session_generation: self.generation,
                    request_id,
                    outcome,
                    visualization,
                    error,
                },
            )?)
    }

    fn send_diagnostics(&mut self) -> Result<(), String> {
        let stats = self.preview.stats();
        self.diagnostic_sequence = self.diagnostic_sequence.saturating_add(1);
        let packets = protocol::diagnostics_packet(&ReplayDiagnostics {
            session_generation: self.generation,
            diagnostic_sequence: self.diagnostic_sequence,
            sensor_clock_us: stats.sensor_clock_us.unwrap_or(self.cursor_us),
            total_events: self.total_events,
            positive_events: self.positive_events,
            negative_events: self.negative_events,
            total_rate_hz: self.rate(self.rate_window_events),
            positive_rate_hz: self.rate(self.rate_window_positive),
            negative_rate_hz: self.rate(self.rate_window_negative),
            preview_sequence: stats.frames_built,
            preview_fps: self.target_fps,
            accumulation_ms: self.accumulation_ms,
            preview_paused: self.preview_state.is_paused(),
            skipped_batches: self.skipped_batches,
            processing_ms: self.processing_ms,
        })?;
        self.output.send_control(&packets)
    }

    fn rate(&self, events: u64) -> f64 {
        let Some(start) = self.rate_window_start_us else {
            return 0.0;
        };
        let span_us = self.cursor_us.saturating_sub(start);
        if span_us == 0 {
            return 0.0;
        }
        events as f64 * 1_000_000.0 / span_us as f64
    }

    fn reset_rate_window(&mut self) {
        self.rate_window_start_us = None;
        self.rate_window_events = 0;
        self.rate_window_positive = 0;
        self.rate_window_negative = 0;
    }

    fn reset_pacing(&mut self) {
        self.pacing_anchor_us = self.delivered_endpoint_us.unwrap_or(self.cursor_us);
        self.pacing_anchor_at = Instant::now();
    }

    fn send_error(&mut self, category: &str, message: &str) -> Result<(), String> {
        self.output
            .send_control(&protocol::session_error(category, message)?)
    }

    fn fail(&mut self, category: &str, message: &str) -> Result<(), String> {
        self.last_error = Some(message.to_owned());
        self.send_error(category, message)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EventAction {
    Continue,
    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaitOutcome {
    Ready,
    FrameDue,
    Interrupted,
    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaitPlan {
    Immediate,
    Until(Instant),
    Idle,
}

impl WaitPlan {
    fn from_deadline(deadline: Instant, now: Instant) -> Self {
        if deadline <= now {
            Self::Immediate
        } else {
            Self::Until(deadline)
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum WaitWake {
    Control(Box<ControlEvent>),
    Deadline,
    Disconnected,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct WakeCounters {
    immediate_rounds: u64,
    timed_waits: u64,
    idle_waits: u64,
    control_events: u64,
    deadline_wakes: u64,
    frames_emitted: u64,
}

impl WakeCounters {
    fn render(&self) -> String {
        format!(
            "immediate_rounds={} timed_waits={} idle_waits={} control_events={} deadline_wakes={} frames_emitted={}",
            self.immediate_rounds,
            self.timed_waits,
            self.idle_waits,
            self.control_events,
            self.deadline_wakes,
            self.frames_emitted
        )
    }
}

fn wait_for_control(
    controls: &Receiver<ControlEvent>,
    plan: WaitPlan,
    counters: &mut WakeCounters,
) -> WaitWake {
    match plan {
        WaitPlan::Immediate => {
            counters.immediate_rounds = counters.immediate_rounds.saturating_add(1);
            match controls.try_recv() {
                Ok(event) => {
                    counters.control_events = counters.control_events.saturating_add(1);
                    WaitWake::Control(Box::new(event))
                }
                Err(TryRecvError::Empty) => WaitWake::Deadline,
                Err(TryRecvError::Disconnected) => WaitWake::Disconnected,
            }
        }
        WaitPlan::Until(deadline) => {
            counters.timed_waits = counters.timed_waits.saturating_add(1);
            let remaining = deadline.saturating_duration_since(Instant::now());
            match controls.recv_timeout(remaining) {
                Ok(event) => {
                    counters.control_events = counters.control_events.saturating_add(1);
                    WaitWake::Control(Box::new(event))
                }
                Err(RecvTimeoutError::Timeout) => {
                    counters.deadline_wakes = counters.deadline_wakes.saturating_add(1);
                    WaitWake::Deadline
                }
                Err(RecvTimeoutError::Disconnected) => WaitWake::Disconnected,
            }
        }
        WaitPlan::Idle => {
            counters.idle_waits = counters.idle_waits.saturating_add(1);
            match controls.recv() {
                Ok(event) => {
                    counters.control_events = counters.control_events.saturating_add(1);
                    WaitWake::Control(Box::new(event))
                }
                Err(_) => WaitWake::Disconnected,
            }
        }
    }
}

fn preview_frame_pending(preview_state: &PreviewRuntime) -> bool {
    preview_state.has_data() && !preview_state.is_paused() && preview_state.is_dirty()
}

fn frame_due(
    preview_state: &PreviewRuntime,
    immediate: ImmediateFrame,
    next_frame_at: Instant,
    now: Instant,
) -> bool {
    if !preview_state.has_data() {
        return false;
    }
    if preview_state.is_paused() && immediate != ImmediateFrame::Requested {
        return false;
    }
    immediate == ImmediateFrame::Requested || (preview_state.is_dirty() && now >= next_frame_at)
}

fn replay_wait_plan(
    immediate: ImmediateFrame,
    playback: Playback,
    playback_loop: bool,
    source: SourceState,
    preview_state: &PreviewRuntime,
    next_frame_at: Instant,
    now: Instant,
) -> WaitPlan {
    if immediate == ImmediateFrame::Requested {
        return WaitPlan::Immediate;
    }
    if playback.is_playing() && source == SourceState::Active {
        return WaitPlan::Immediate;
    }
    if preview_frame_pending(preview_state) {
        return WaitPlan::from_deadline(next_frame_at, now);
    }
    if playback_loop && playback.is_playing() && source == SourceState::Exhausted {
        return WaitPlan::from_deadline(next_frame_at, now);
    }
    WaitPlan::Idle
}

fn synthetic_wait_plan(
    preview_state: &PreviewRuntime,
    next_frame_at: Instant,
    now: Instant,
) -> WaitPlan {
    if preview_frame_pending(preview_state) {
        WaitPlan::from_deadline(next_frame_at, now)
    } else {
        WaitPlan::Idle
    }
}

fn pacing_deadline(anchor_at: Instant, anchor_us: u64, endpoint_us: u64, rate: f64) -> Instant {
    let elapsed_us = endpoint_us.saturating_sub(anchor_us);
    anchor_at + Duration::from_secs_f64(elapsed_us as f64 / (1_000_000.0 * rate))
}

#[derive(Clone, Debug, PartialEq)]
enum ControlEvent {
    Message(ControlMessage),
    Error(DecodeError),
    Eof,
    OutputFailed(String),
    ExportFinished(u64),
}

fn start_control_reader() -> Result<(Receiver<ControlEvent>, SyncSender<ControlEvent>), String> {
    let (sender, receiver) = mpsc::sync_channel(protocol::MAX_CONTROL_QUEUE);
    let wake = sender.clone();
    thread::Builder::new()
        .name("replay-control-reader".to_owned())
        .spawn(move || control_reader(sender))
        .map_err(|error| format!("cannot start replay control reader: {error}"))?;
    Ok((receiver, wake))
}

fn control_reader(sender: SyncSender<ControlEvent>) {
    unsafe {
        let flags = libc::fcntl(libc::STDIN_FILENO, libc::F_GETFL);
        if flags >= 0 {
            let _ = libc::fcntl(libc::STDIN_FILENO, libc::F_SETFL, flags & !libc::O_NONBLOCK);
        }
    }
    let stdin = io::stdin();
    let mut input = stdin.lock();
    loop {
        match protocol::read_packet(&mut input) {
            Ok(Some(bytes)) => match protocol::decode_control(&bytes) {
                Ok(message) => {
                    if sender.send(ControlEvent::Message(message)).is_err() {
                        return;
                    }
                }
                Err(error) => {
                    let fatal = error.fatal;
                    if sender.send(ControlEvent::Error(error)).is_err() {
                        return;
                    }
                    if fatal {
                        return;
                    }
                }
            },
            Ok(None) => {
                let _ = sender.send(ControlEvent::Eof);
                return;
            }
            Err(error) => {
                let _ = sender.send(ControlEvent::Error(DecodeError {
                    category: "control",
                    message: format!("control input failed: {error}"),
                    fatal: true,
                }));
                return;
            }
        }
    }
}

#[derive(Clone)]
struct OutputBus {
    shared: Arc<OutputShared>,
    wake: SyncSender<ControlEvent>,
}

struct OutputShared {
    state: Mutex<OutputState>,
    changed: Condvar,
}

struct OutputState {
    control: VecDeque<Vec<u8>>,
    frame: Option<Vec<u8>>,
    piezo: Option<Vec<u8>>,
    closed: bool,
    failed: Option<String>,
    dropped_frames: u64,
}

impl OutputBus {
    fn start(wake: SyncSender<ControlEvent>) -> Result<(Self, thread::JoinHandle<()>), String> {
        Self::start_with(wake, io::stdout())
    }

    fn start_with<W: Write + Send + 'static>(
        wake: SyncSender<ControlEvent>,
        writer: W,
    ) -> Result<(Self, thread::JoinHandle<()>), String> {
        let shared = Arc::new(OutputShared {
            state: Mutex::new(OutputState {
                control: VecDeque::new(),
                frame: None,
                piezo: None,
                closed: false,
                failed: None,
                dropped_frames: 0,
            }),
            changed: Condvar::new(),
        });
        let bus = Self {
            shared: Arc::clone(&shared),
            wake: wake.clone(),
        };
        let thread = thread::Builder::new()
            .name("replay-output-writer".to_owned())
            .spawn(move || output_writer(shared, writer, wake))
            .map_err(|error| format!("cannot start replay output writer: {error}"))?;
        Ok((bus, thread))
    }

    fn wake(&self) -> SyncSender<ControlEvent> {
        self.wake.clone()
    }

    fn send_control(&self, packet: &[u8]) -> Result<(), String> {
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(error) = &state.failed {
            return Err(error.clone());
        }
        if state.closed {
            return Err("protocol output is closed".to_owned());
        }
        if state.control.len() >= OUTPUT_QUEUE_LIMIT {
            return Err("protocol control output queue is full".to_owned());
        }
        state.control.push_back(packet.to_vec());
        self.shared.changed.notify_one();
        Ok(())
    }

    fn send_frame(&self, packet: Vec<u8>) -> Result<(), String> {
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(error) = &state.failed {
            return Err(error.clone());
        }
        if state.closed {
            return Err("protocol output is closed".to_owned());
        }
        if state.frame.is_some() {
            state.dropped_frames = state.dropped_frames.saturating_add(1);
        }
        state.frame = Some(packet);
        self.shared.changed.notify_one();
        Ok(())
    }

    fn send_piezo(&self, packet: Vec<u8>) -> Result<(), String> {
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(error) = &state.failed {
            return Err(error.clone());
        }
        if state.closed {
            return Err("protocol output is closed".to_owned());
        }
        state.piezo = Some(packet);
        self.shared.changed.notify_one();
        Ok(())
    }

    fn discard_frame(&self) {
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.frame.take().is_some() {
            state.dropped_frames = state.dropped_frames.saturating_add(1);
        }
    }

    fn close(&self) {
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.closed = true;
        self.shared.changed.notify_one();
    }

    fn failed(&self) -> Option<String> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .failed
            .clone()
    }

    fn dropped_frames(&self) -> u64 {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .dropped_frames
    }
}

impl Drop for OutputBus {
    fn drop(&mut self) {
        if Arc::strong_count(&self.shared) == 1 {
            self.close();
        }
    }
}

fn output_writer<W: Write>(
    shared: Arc<OutputShared>,
    mut output: W,
    wake: SyncSender<ControlEvent>,
) {
    loop {
        let packet = {
            let mut state = shared
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            loop {
                if let Some(packet) = state.control.pop_front() {
                    break Some(packet);
                }
                if let Some(packet) = state.frame.take() {
                    break Some(packet);
                }
                if let Some(packet) = state.piezo.take() {
                    break Some(packet);
                }
                if state.closed {
                    break None;
                }
                state = shared
                    .changed
                    .wait(state)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
        };
        let Some(packet) = packet else {
            return;
        };
        if let Err(error) = output.write_all(&packet).and_then(|_| output.flush()) {
            let failure = format!("protocol output failed: {error}");
            {
                let mut state = shared
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.failed = Some(failure.clone());
                state.closed = true;
                shared.changed.notify_all();
            }
            let _ = wake.send(ControlEvent::OutputFailed(failure));
            return;
        }
    }
}

fn parse_arguments() -> Result<Arguments, String> {
    parse_argument_list(std::env::args().skip(1))
}

fn parse_argument_list(arguments: impl Iterator<Item = String>) -> Result<Arguments, String> {
    let mut arguments = arguments.peekable();
    let mode = match arguments.peek().map(String::as_str) {
        Some("replay") => {
            arguments.next();
            WorkerMode::Replay
        }
        Some("synthetic") => {
            arguments.next();
            WorkerMode::Synthetic
        }
        _ => WorkerMode::Replay,
    };
    let mut input = None;
    let mut accumulation_ms = 50_u32;
    let mut preview_fps = 120.0_f64;
    let mut playback_start_us = None;
    let mut playback_end_us_exclusive = None;
    let mut playback_loop = false;
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--playback-loop" => {
                playback_loop = true;
            }
            "--input" => {
                input = Some(PathBuf::from(
                    arguments
                        .next()
                        .ok_or_else(|| "--input requires a path".to_owned())?,
                ));
            }
            "--playback-start-us" => {
                playback_start_us = Some(
                    arguments
                        .next()
                        .ok_or_else(|| "--playback-start-us requires a value".to_owned())?
                        .parse()
                        .map_err(|error| format!("invalid --playback-start-us: {error}"))?,
                );
            }
            "--playback-end-us-exclusive" => {
                playback_end_us_exclusive = Some(
                    arguments
                        .next()
                        .ok_or_else(|| "--playback-end-us-exclusive requires a value".to_owned())?
                        .parse()
                        .map_err(|error| format!("invalid --playback-end-us-exclusive: {error}"))?,
                );
            }
            "--accumulation-ms" => {
                accumulation_ms = arguments
                    .next()
                    .ok_or_else(|| "--accumulation-ms requires a value".to_owned())?
                    .parse()
                    .map_err(|error| format!("invalid --accumulation-ms: {error}"))?;
            }
            "--preview-fps" => {
                preview_fps = arguments
                    .next()
                    .ok_or_else(|| "--preview-fps requires a value".to_owned())?
                    .parse()
                    .map_err(|error| format!("invalid --preview-fps: {error}"))?;
            }
            "--output" => {
                return Err("replay does not support --output".to_owned());
            }
            "--help" | "-h" => {
                return Err(
                    "usage: capture_replay replay --input <recording.mcap> [--accumulation-ms N] [--preview-fps N] [--playback-start-us N] [--playback-end-us-exclusive N] [--playback-loop] | capture_replay synthetic [--accumulation-ms N] [--preview-fps N]"
                        .to_owned(),
                );
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if !(1..=10_000).contains(&accumulation_ms) {
        return Err("--accumulation-ms must be between 1 and 10000".to_owned());
    }
    if !(1.0..=240.0).contains(&preview_fps) || !preview_fps.is_finite() {
        return Err("--preview-fps must be between 1 and 240".to_owned());
    }
    if mode == WorkerMode::Replay && input.is_none() {
        return Err("replay requires --input".to_owned());
    }
    if mode == WorkerMode::Synthetic && input.is_some() {
        return Err("synthetic does not accept --input".to_owned());
    }
    if mode == WorkerMode::Synthetic
        && (playback_start_us.is_some() || playback_end_us_exclusive.is_some() || playback_loop)
    {
        return Err("synthetic does not accept playback bounds".to_owned());
    }
    if let Some(start) = playback_start_us
        && start > i64::MAX as u64
    {
        return Err("--playback-start-us is out of range".to_owned());
    }
    if let Some(end) = playback_end_us_exclusive
        && end > i64::MAX as u64
    {
        return Err("--playback-end-us-exclusive is out of range".to_owned());
    }
    if let (Some(start), Some(end)) = (playback_start_us, playback_end_us_exclusive)
        && end <= start
    {
        return Err("--playback-end-us-exclusive must be after --playback-start-us".to_owned());
    }
    let playback = PlaybackSelection::from_endpoints(playback_start_us, playback_end_us_exclusive)
        .map_err(|error| format!("invalid playback bounds: {error}"))?;
    Ok(Arguments {
        mode,
        input,
        accumulation_ms,
        preview_fps,
        playback,
        playback_loop,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_recording_projects_idle_finalized_and_failed_states() {
        let idle = SyntheticRecording::Idle.view();
        assert_eq!(idle.phase, protocol::wire::RecordingPhase::Idle);
        assert!(idle.path.is_none());
        assert_eq!(idle.outcome, protocol::wire::RecordingOutcome::Unknown);
        assert!(!idle.finalized);
        assert!(idle.error.is_none());

        let finalized = SyntheticRecording::Finalized {
            path: PathBuf::from("/recordings/trial.mcap"),
            events: 6,
            triggers: 4,
            bytes: 1_024,
        }
        .view();
        assert_eq!(finalized.phase, protocol::wire::RecordingPhase::Completed);
        assert_eq!(finalized.path.as_deref(), Some("/recordings/trial.mcap"));
        assert_eq!(
            finalized.outcome,
            protocol::wire::RecordingOutcome::Completed
        );
        assert!(finalized.finalized);
        assert_eq!((finalized.events, finalized.triggers), (6, 4));
        assert!(finalized.error.is_none());

        let failed = SyntheticRecording::Failed {
            path: Some(PathBuf::from("/recordings/trial.mcap")),
            outcome: protocol::wire::RecordingOutcome::FailedIncomplete,
            error: "disk full".into(),
            events: 5,
            triggers: 3,
            bytes: 900,
        }
        .view();
        assert_eq!(failed.phase, protocol::wire::RecordingPhase::Failed);
        assert_eq!(
            failed.outcome,
            protocol::wire::RecordingOutcome::FailedIncomplete
        );
        assert!(!failed.finalized);
        assert_eq!(failed.error.as_deref(), Some("disk full"));
    }

    #[test]
    fn frame_interval_is_bounded_for_supported_fps() {
        assert!(frame_interval(240.0) < frame_interval(1.0));
        assert!(frame_interval(0.0) <= Duration::from_secs(1));
    }

    #[test]
    fn replay_arguments_default_to_120_and_accept_240() {
        let arguments = |values: &[&str]| {
            values
                .iter()
                .map(|value| (*value).to_owned())
                .collect::<Vec<_>>()
                .into_iter()
        };
        let defaults = parse_argument_list(arguments(&["replay", "--input", "fixture.mcap"]))
            .expect("default arguments");
        assert_eq!(defaults.preview_fps, 120.0);
        assert_eq!(defaults.accumulation_ms, 50);
        let maximum = parse_argument_list(arguments(&[
            "replay",
            "--input",
            "fixture.mcap",
            "--preview-fps",
            "240",
        ]))
        .expect("maximum display rate");
        assert_eq!(maximum.preview_fps, 240.0);
        assert!(
            parse_argument_list(arguments(&[
                "replay",
                "--input",
                "fixture.mcap",
                "--preview-fps",
                "241",
            ]))
            .is_err()
        );
        assert!(
            parse_argument_list(arguments(&[
                "replay",
                "--input",
                "fixture.mcap",
                "--preview-fps",
                "0",
            ]))
            .is_err()
        );
    }

    #[test]
    fn replay_arguments_accept_playback_bounds() {
        let arguments = |values: &[&str]| {
            values
                .iter()
                .map(|value| (*value).to_owned())
                .collect::<Vec<_>>()
                .into_iter()
        };
        let bounded = parse_argument_list(arguments(&[
            "replay",
            "--input",
            "fixture.mcap",
            "--playback-start-us",
            "1000",
            "--playback-end-us-exclusive",
            "2000",
            "--playback-loop",
        ]))
        .expect("bounded playback");
        assert_eq!(
            bounded.playback,
            PlaybackSelection::Committed(protocol::SensorTimeRange::new(1_000, 2_000).unwrap())
        );
        assert!(bounded.playback_loop);
        assert!(
            parse_argument_list(arguments(&[
                "replay",
                "--input",
                "fixture.mcap",
                "--playback-start-us",
                "2000",
                "--playback-end-us-exclusive",
                "1000",
            ]))
            .is_err()
        );
        assert!(
            parse_argument_list(arguments(&[
                "synthetic",
                "--playback-start-us",
                "1000",
                "--playback-end-us-exclusive",
                "2000",
            ]))
            .is_err()
        );
        assert!(parse_argument_list(arguments(&["synthetic", "--playback-loop"])).is_err());
    }

    #[test]
    fn replay_wait_plan_idles_when_paused_exhausted_or_clean() {
        let now = Instant::now();
        let clean = PreviewRuntime::default();
        assert_eq!(
            replay_wait_plan(
                ImmediateFrame::NotRequested,
                Playback::Paused,
                false,
                SourceState::Active,
                &clean,
                now,
                now,
            ),
            WaitPlan::Idle
        );
        assert_eq!(
            replay_wait_plan(
                ImmediateFrame::NotRequested,
                Playback::Playing,
                false,
                SourceState::Exhausted,
                &clean,
                now,
                now,
            ),
            WaitPlan::Idle
        );
        assert_eq!(
            replay_wait_plan(
                ImmediateFrame::NotRequested,
                Playback::Paused,
                true,
                SourceState::Exhausted,
                &clean,
                now,
                now,
            ),
            WaitPlan::Idle
        );
        assert_eq!(
            replay_wait_plan(
                ImmediateFrame::Requested,
                Playback::Paused,
                false,
                SourceState::Exhausted,
                &clean,
                now,
                now,
            ),
            WaitPlan::Immediate
        );

        let mut paused = PreviewRuntime::default();
        paused.pause();
        paused.set_data(true);
        paused.mark_dirty();
        assert_eq!(
            replay_wait_plan(
                ImmediateFrame::NotRequested,
                Playback::Paused,
                false,
                SourceState::Active,
                &paused,
                now,
                now,
            ),
            WaitPlan::Idle
        );
    }

    #[test]
    fn replay_wait_plan_schedules_reads_frame_deadlines_and_loop_wraps() {
        let now = Instant::now();
        let clean = PreviewRuntime::default();
        assert_eq!(
            replay_wait_plan(
                ImmediateFrame::NotRequested,
                Playback::Playing,
                false,
                SourceState::Active,
                &clean,
                now,
                now,
            ),
            WaitPlan::Immediate
        );

        let deadline = now + Duration::from_millis(8);
        assert_eq!(
            replay_wait_plan(
                ImmediateFrame::NotRequested,
                Playback::Playing,
                true,
                SourceState::Exhausted,
                &clean,
                deadline,
                now,
            ),
            WaitPlan::Until(deadline)
        );
        assert_eq!(
            replay_wait_plan(
                ImmediateFrame::NotRequested,
                Playback::Playing,
                true,
                SourceState::Exhausted,
                &clean,
                deadline,
                deadline,
            ),
            WaitPlan::Immediate
        );

        let mut pending = PreviewRuntime::default();
        pending.set_data(true);
        pending.mark_dirty();
        assert_eq!(
            replay_wait_plan(
                ImmediateFrame::NotRequested,
                Playback::Paused,
                false,
                SourceState::Exhausted,
                &pending,
                deadline,
                now,
            ),
            WaitPlan::Until(deadline)
        );
        assert_eq!(
            replay_wait_plan(
                ImmediateFrame::NotRequested,
                Playback::Paused,
                false,
                SourceState::Exhausted,
                &pending,
                deadline,
                deadline,
            ),
            WaitPlan::Immediate
        );
    }

    #[test]
    fn frame_due_requires_a_running_pending_preview() {
        let now = Instant::now();
        let mut preview = PreviewRuntime::default();
        assert!(!frame_due(&preview, ImmediateFrame::Requested, now, now));
        preview.set_data(true);
        preview.mark_dirty();
        preview.pause();
        assert!(!frame_due(&preview, ImmediateFrame::NotRequested, now, now));
        assert!(frame_due(&preview, ImmediateFrame::Requested, now, now));
        preview.resume();
        assert!(!frame_due(
            &preview,
            ImmediateFrame::NotRequested,
            now + Duration::from_millis(1),
            now,
        ));
        assert!(frame_due(&preview, ImmediateFrame::NotRequested, now, now));
        preview.clear_dirty();
        assert!(!frame_due(&preview, ImmediateFrame::NotRequested, now, now));
    }

    #[test]
    fn synthetic_wait_plan_idles_without_pending_frames() {
        let now = Instant::now();
        let clean = PreviewRuntime::default();
        assert_eq!(synthetic_wait_plan(&clean, now, now), WaitPlan::Idle);

        let mut pending = PreviewRuntime::default();
        pending.set_data(true);
        pending.mark_dirty();
        let deadline = now + Duration::from_millis(4);
        assert_eq!(
            synthetic_wait_plan(&pending, deadline, now),
            WaitPlan::Until(deadline)
        );
        assert_eq!(
            synthetic_wait_plan(&pending, deadline, deadline),
            WaitPlan::Immediate
        );
        pending.pause();
        assert_eq!(
            synthetic_wait_plan(&pending, deadline, deadline),
            WaitPlan::Idle
        );
    }

    #[test]
    fn pacing_deadline_tracks_rate_and_sensor_span() {
        let anchor = Instant::now();
        let nominal =
            pacing_deadline(anchor, 1_000, 1_001_000, 1.0).saturating_duration_since(anchor);
        assert!(nominal.abs_diff(Duration::from_secs(1)) < Duration::from_millis(1));
        let fast = pacing_deadline(anchor, 1_000, 1_001_000, 2.0).saturating_duration_since(anchor);
        assert!(fast.abs_diff(Duration::from_millis(500)) < Duration::from_millis(1));
        let slow = pacing_deadline(anchor, 1_000, 1_001_000, 0.5).saturating_duration_since(anchor);
        assert!(slow.abs_diff(Duration::from_secs(2)) < Duration::from_millis(1));
    }

    #[test]
    fn idle_wait_blocks_until_a_control_event() {
        let (sender, receiver) = mpsc::sync_channel(4);
        let (result_sender, results) = mpsc::channel();
        let handle = thread::spawn(move || {
            let mut counters = WakeCounters::default();
            let wake = wait_for_control(&receiver, WaitPlan::Idle, &mut counters);
            result_sender
                .send((wake, counters))
                .expect("idle wait result");
        });
        thread::sleep(Duration::from_millis(50));
        assert!(matches!(results.try_recv(), Err(mpsc::TryRecvError::Empty)));
        sender.send(ControlEvent::Eof).expect("wake idle wait");
        let (wake, counters) = results
            .recv_timeout(Duration::from_secs(5))
            .expect("idle wait completion");
        assert!(matches!(
            wake,
            WaitWake::Control(event) if *event == ControlEvent::Eof
        ));
        assert_eq!(counters.idle_waits, 1);
        assert_eq!(counters.control_events, 1);
        assert_eq!(counters.immediate_rounds, 0);
        assert_eq!(counters.timed_waits, 0);
        assert_eq!(counters.deadline_wakes, 0);
        handle.join().expect("idle wait thread");
    }

    #[test]
    fn timed_wait_sleeps_until_the_deadline() {
        let (_sender, receiver) = mpsc::sync_channel(1);
        let mut counters = WakeCounters::default();
        let started = Instant::now();
        let deadline = started + Duration::from_millis(10);
        let wake = wait_for_control(&receiver, WaitPlan::Until(deadline), &mut counters);
        assert!(matches!(wake, WaitWake::Deadline));
        assert!(started.elapsed() >= Duration::from_millis(5));
        assert_eq!(counters.timed_waits, 1);
        assert_eq!(counters.deadline_wakes, 1);
        assert_eq!(counters.idle_waits, 0);
        assert_eq!(counters.control_events, 0);
    }

    #[test]
    fn immediate_wait_drains_without_blocking() {
        let (sender, receiver) = mpsc::sync_channel(1);
        let mut counters = WakeCounters::default();
        let mut wake = wait_for_control(&receiver, WaitPlan::Immediate, &mut counters);
        assert!(matches!(wake, WaitWake::Deadline));
        assert_eq!(counters.immediate_rounds, 1);
        assert_eq!(counters.timed_waits, 0);
        assert_eq!(counters.idle_waits, 0);
        sender
            .send(ControlEvent::Eof)
            .expect("queued control event");
        wake = wait_for_control(&receiver, WaitPlan::Immediate, &mut counters);
        assert!(matches!(
            wake,
            WaitWake::Control(event) if *event == ControlEvent::Eof
        ));
        assert_eq!(counters.immediate_rounds, 2);
        assert_eq!(counters.control_events, 1);
    }

    struct FailingWriter;

    impl Write for FailingWriter {
        fn write(&mut self, _buffer: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("sink failure"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn output_failure_wakes_an_idle_wait() {
        let (wake_sender, receiver) = mpsc::sync_channel(4);
        let (bus, writer) = OutputBus::start_with(wake_sender, FailingWriter).expect("output bus");
        let (result_sender, results) = mpsc::channel();
        let handle = thread::spawn(move || {
            let mut counters = WakeCounters::default();
            let wake = wait_for_control(&receiver, WaitPlan::Idle, &mut counters);
            result_sender
                .send((wake, counters))
                .expect("failure wake result");
        });
        thread::sleep(Duration::from_millis(30));
        assert!(matches!(results.try_recv(), Err(mpsc::TryRecvError::Empty)));
        bus.send_control(b"packet").expect("queued control packet");
        let (wake, counters) = results
            .recv_timeout(Duration::from_secs(5))
            .expect("output failure wake");
        let WaitWake::Control(event) = wake else {
            panic!("expected output failure wake, got {wake:?}");
        };
        let failure = match *event {
            ControlEvent::OutputFailed(message) => message,
            other => panic!("expected output failure wake, got {other:?}"),
        };
        assert!(failure.contains("sink failure"));
        assert_eq!(counters.idle_waits, 1);
        assert_eq!(counters.control_events, 1);
        assert!(bus.failed().is_some());
        bus.close();
        writer.join().expect("output writer");
        handle.join().expect("idle wait thread");
    }
}
