use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use capture_protocol_core::configuration::{ConfigurationState, Evk4DeviceCapabilities};
use capture_protocol_core::wire;
use capture_protocol_core::{
    CommandKind, CommonMessage, DeviceStatus, Diagnostics, FrameData, HotPixelBaselineReport,
    ProtocolError, ReplayLvdtBatch, Source, decode_size_prefixed_ext,
};
use supervisor_core::FrameDecoder;

use super::command::encode_simple_command;
use super::error::SupervisorError;
use super::replay::{
    ReplayClipProgress, ReplayOutcome, ReplaySupervisorEvent, ReplaySupervisorEventKind,
};
use super::wake::{WakeNotify, lock_unpoisoned, wait_timeout_unpoisoned, wait_unpoisoned};
use crate::replay_analysis::{
    ReplayAnalysisOutcome, ReplayAnalysisProgressEvent, ReplayAnalysisReady, ReplayAnalysisResult,
};

pub const MAX_STDERR_BYTES: usize = 4096;
pub const MAX_SESSION_ERRORS: usize = 64;
pub const MAX_REPLAY_EVENTS: usize = 128;
pub const MAX_DEVICE_RECORDS: usize = 16;
pub const CONTROL_QUEUE_CAPACITY: usize = 32;
pub const MAX_REPLAY_LVDT_BATCHES: usize = 256;
pub const MAX_REPLAY_LVDT_QUEUED_SAMPLES: usize = 131_072;
const STOP_GRACE: Duration = Duration::from_secs(5);
const STOP_KILL_GRACE: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SupervisorPhase {
    Idle,
    Starting,
    Running,
    Stopping,
    Completed,
    Error,
}

impl SupervisorPhase {
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Starting | Self::Running | Self::Stopping)
    }

    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Error)
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Stopping => "stopping",
            Self::Completed => "completed",
            Self::Error => "error",
        }
    }

    pub const fn lifecycle(self) -> app_service_core::SessionLifecycle {
        match self {
            Self::Idle => app_service_core::SessionLifecycle::Detached,
            Self::Starting => app_service_core::SessionLifecycle::Starting,
            Self::Running => app_service_core::SessionLifecycle::Running,
            Self::Stopping => app_service_core::SessionLifecycle::Stopping,
            Self::Completed => app_service_core::SessionLifecycle::Completed,
            Self::Error => app_service_core::SessionLifecycle::Failed,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompletionReason {
    NaturalEnd,
    OperatorStop,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionErrorRecord {
    pub category: String,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewFrameHandle {
    pub sequence: u64,
    pub sensor_clock_us: u64,
    pub width: u32,
    pub height: u32,
    pub positive_count: u64,
    pub negative_count: u64,
    pub pixels: Arc<[u8]>,
}

#[derive(Clone, Debug)]
pub struct SupervisorSnapshot {
    pub phase: SupervisorPhase,
    pub completion_reason: Option<CompletionReason>,
    pub message: String,
    pub source: Option<Source>,
    pub session_generation: u64,
    pub diagnostics: Option<Diagnostics>,
    pub session_errors: Vec<SessionErrorRecord>,
    pub stderr: String,
    pub total_events: u64,
    pub elapsed_seconds: f64,
    pub devices: Vec<DeviceStatus>,
    pub camera_ready: bool,
    pub device_capabilities_present: bool,
    pub configuration_revision: u64,
    pub latest_frame: Option<Arc<PreviewFrameHandle>>,
    pub replay_ready_generation: Option<u64>,
    pub replay_ready: Option<ReplayAnalysisReady>,
    pub replay_events_dropped: u64,
    pub replay_lvdt_dropped_batches: u64,
    pub piezo_available: bool,
    pub configuration_state: Option<Box<ConfigurationState>>,
    pub device_capabilities: Option<Box<Evk4DeviceCapabilities>>,
    pub hot_pixel_report: Option<HotPixelBaselineReport>,
}

impl Default for SupervisorSnapshot {
    fn default() -> Self {
        Self {
            phase: SupervisorPhase::Idle,
            completion_reason: None,
            message: "Idle".to_owned(),
            source: None,
            session_generation: 0,
            diagnostics: None,
            session_errors: Vec::new(),
            stderr: String::new(),
            total_events: 0,
            elapsed_seconds: 0.0,
            devices: Vec::new(),
            camera_ready: false,
            device_capabilities_present: false,
            configuration_revision: 0,
            latest_frame: None,
            replay_ready_generation: None,
            replay_ready: None,
            replay_events_dropped: 0,
            replay_lvdt_dropped_batches: 0,
            piezo_available: false,
            configuration_state: None,
            device_capabilities: None,
            hot_pixel_report: None,
        }
    }
}

impl SupervisorSnapshot {
    pub fn diagnostic_sequence(&self) -> Option<u64> {
        self.diagnostics
            .as_ref()
            .map(|diagnostics| diagnostics.diagnostic_sequence)
    }

    pub fn preview_paused(&self) -> Option<bool> {
        self.diagnostics
            .as_ref()
            .map(|diagnostics| diagnostics.preview.paused)
    }

    pub fn recording_phase(&self) -> Option<wire::RecordingPhase> {
        self.diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.recording.phase)
    }

    pub fn visualization_phase(&self) -> Option<wire::VisualizationPhase> {
        self.diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.visualization.phase)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SupervisorLaunch {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub source: Source,
}

pub fn default_worker_program(source: Source) -> PathBuf {
    let name = match source {
        Source::Camera => "capture_native",
        Source::Replay | Source::Synthetic => "capture_replay",
    };
    match std::env::current_exe() {
        Ok(executable) => match executable.parent() {
            Some(directory) => directory.join(name),
            None => PathBuf::from(name),
        },
        Err(_) => PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("debug")
            .join(name),
    }
}

pub fn capture_worker_arguments(
    source: Source,
    accumulation_ms: u32,
    preview_fps: u16,
) -> Result<Vec<String>, SupervisorError> {
    let mode = match source {
        Source::Camera => "camera",
        Source::Synthetic => "synthetic",
        Source::Replay => {
            return Err(SupervisorError::InvalidLaunch {
                reason: "replay requires an input path",
            });
        }
    };
    Ok(vec![
        mode.to_owned(),
        "--accumulation-ms".to_owned(),
        accumulation_ms.to_string(),
        "--preview-fps".to_owned(),
        preview_fps.to_string(),
    ])
}

pub fn replay_worker_arguments(
    path: &Path,
    accumulation_ms: u32,
    preview_fps: u16,
    playback_start_us: Option<u64>,
    playback_end_us_exclusive: Option<u128>,
    playback_loop: bool,
) -> Result<Vec<String>, SupervisorError> {
    if path.as_os_str().is_empty() {
        return Err(SupervisorError::InvalidLaunch {
            reason: "replay input path is empty",
        });
    }
    let mut arguments = vec![
        "replay".to_owned(),
        "--input".to_owned(),
        path.display().to_string(),
        "--accumulation-ms".to_owned(),
        accumulation_ms.to_string(),
        "--preview-fps".to_owned(),
        preview_fps.to_string(),
    ];
    if let Some(start_us) = playback_start_us {
        arguments.push("--playback-start-us".to_owned());
        arguments.push(start_us.to_string());
    }
    if let Some(end_us_exclusive) = playback_end_us_exclusive {
        arguments.push("--playback-end-us-exclusive".to_owned());
        arguments.push(end_us_exclusive.to_string());
    }
    if playback_loop {
        arguments.push("--playback-loop".to_owned());
    }
    Ok(arguments)
}

pub enum SupervisorMessage {
    Devices(Vec<DeviceStatus>),
    Ready {
        source: Source,
        device_present: bool,
        sensor_clock_us: u64,
    },
    Diagnostics(Box<Diagnostics>),
    Frame(FrameData),
    Error {
        category: String,
        message: String,
    },
    Finished {
        total_events: u64,
        elapsed_seconds: f64,
        error: Option<String>,
    },
    DeviceCapabilities(Box<Evk4DeviceCapabilities>),
    ConfigurationState(Box<ConfigurationState>),
    Command,
    Piezo,
    LiveLvdt,
    ReplayLvdt(ReplayLvdtBatch),
    HotPixelReport(HotPixelBaselineReport),
    ReplayReady {
        generation: u64,
    },
    ReplayProgress {
        generation: u64,
        request_id: u64,
        progress: ReplayClipProgress,
    },
    ReplayResult {
        generation: u64,
        request_id: u64,
        outcome: ReplayOutcome,
        message: String,
    },
    ReplayReadySnapshot {
        ready: ReplayAnalysisReady,
    },
    ReplayProgressSnapshot {
        event: ReplayAnalysisProgressEvent,
    },
    ReplayResultSnapshot {
        result: ReplayAnalysisResult,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum ReplayFrontendEvent {
    Ready(ReplayAnalysisReady),
    Progress(ReplayAnalysisProgressEvent),
    Result(ReplayAnalysisResult),
}

impl From<CommonMessage> for SupervisorMessage {
    fn from(message: CommonMessage) -> Self {
        match message {
            CommonMessage::Devices(devices) => Self::Devices(devices),
            CommonMessage::Ready {
                source,
                device,
                sensor_clock_us,
            } => Self::Ready {
                source,
                device_present: device.is_some(),
                sensor_clock_us,
            },
            CommonMessage::Diagnostics(diagnostics) => Self::Diagnostics(diagnostics),
            CommonMessage::Frame(frame) => Self::Frame(frame),
            CommonMessage::Error { category, message } => Self::Error { category, message },
            CommonMessage::Finished {
                total_events,
                elapsed_seconds,
                error,
            } => Self::Finished {
                total_events,
                elapsed_seconds,
                error,
            },
            CommonMessage::DeviceCapabilities(capabilities) => {
                Self::DeviceCapabilities(Box::new(capabilities))
            }
            CommonMessage::ConfigurationState(state) => Self::ConfigurationState(state),
            CommonMessage::Command(_) => Self::Command,
            CommonMessage::Piezo(_) => Self::Piezo,
            CommonMessage::Lvdt(_) => Self::LiveLvdt,
        }
    }
}

fn decode_supervisor_packet(
    packet: &[u8],
    last_sequence: &mut u64,
) -> Result<SupervisorMessage, ProtocolError> {
    decode_size_prefixed_ext(
        packet,
        last_sequence,
        |payload_type, envelope| match payload_type {
            wire::Payload::HotPixelBaselineReport => {
                let report = capture_protocol_core::decode_hot_pixel_baseline_report(packet)?;
                Ok(SupervisorMessage::HotPixelReport(report))
            }
            wire::Payload::ReplayAnalysisReady => {
                let ready = crate::replay_analysis_wire::decode_ready_envelope(envelope).map_err(
                    |message| ProtocolError::Extension {
                        payload_type,
                        message,
                    },
                )?;
                Ok(SupervisorMessage::ReplayReadySnapshot { ready })
            }
            wire::Payload::ReplayAnalysisProgressEvent => {
                let event = crate::replay_analysis_wire::decode_progress_envelope(envelope)
                    .map_err(|message| ProtocolError::Extension {
                        payload_type,
                        message,
                    })?;
                Ok(SupervisorMessage::ReplayProgressSnapshot { event })
            }
            wire::Payload::ReplayAnalysisResult => {
                let result = crate::replay_analysis_wire::decode_result_envelope(envelope)
                    .map_err(|message| ProtocolError::Extension {
                        payload_type,
                        message,
                    })?;
                Ok(SupervisorMessage::ReplayResultSnapshot { result })
            }
            wire::Payload::ReplayLvdtBatch => {
                let batch = envelope
                    .payload_as_replay_lvdt_batch()
                    .ok_or(ProtocolError::UnknownUnion)?;
                let batch = capture_protocol_core::decode_replay_lvdt_batch(batch)?;
                Ok(SupervisorMessage::ReplayLvdt(batch))
            }
            other => Err(ProtocolError::UnsupportedPayload(other)),
        },
    )
}

#[cfg(test)]
pub(super) fn diagnostics_for_test(
    generation: u64,
    sequence: u64,
    phase: wire::RecordingPhase,
) -> Diagnostics {
    Diagnostics {
        acquisition: capture_protocol_core::AcquisitionDiagnostics::default(),
        recording: capture_protocol_core::RecordingDiagnostics {
            phase: Some(phase),
            path: None,
            bytes_written: None,
            events_written: None,
            triggers_written: None,
            queue_bytes: None,
            finalized: phase == wire::RecordingPhase::Completed,
            error: None,
            error_category: None,
            outcome: wire::RecordingOutcome::Unknown,
            raw_evidence: capture_protocol_core::RawEvidenceDiagnostics::default(),
            derived_mcap: capture_protocol_core::DerivedMcapDiagnostics::default(),
        },
        preview: capture_protocol_core::PreviewDiagnostics {
            sequence: Some(sequence),
            fps: None,
            accumulation_ms: None,
            paused: false,
            skipped_batches: None,
            processing_ms: None,
            display_adjustment: None,
        },
        visualization: capture_protocol_core::VisualizationDiagnostics {
            phase: Some(wire::VisualizationPhase::Disabled),
            sampled_events: None,
            skipped_batches: None,
            queue_bytes: None,
            error: None,
        },
        piezo: capture_protocol_core::PiezoDiagnostics::default(),
        session_generation: generation,
        diagnostic_sequence: sequence,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ChildExitOutcome {
    success: bool,
    code: Option<i32>,
    signal: Option<i32>,
}

struct SupervisorState {
    snapshot: Arc<SupervisorSnapshot>,
    revision: u64,
    accepted_diagnostics: Option<(u64, u64)>,
    terminal_failure_generation: Option<u64>,
    replay_events: VecDeque<ReplaySupervisorEvent>,
    replay_events_dropped: u64,
    replay_frontend_events: VecDeque<ReplayFrontendEvent>,
    replay_lvdt_events: VecDeque<ReplayLvdtBatch>,
    replay_lvdt_queued_samples: usize,
    stop_requested: bool,
    stop_message: Option<String>,
    fault: Option<Arc<SupervisorError>>,
    stdout_eof: bool,
    stderr_eof: bool,
    child_exit: Option<ChildExitOutcome>,
    worker_done: bool,
    worker_pid: Option<u32>,
    wake_epoch: u64,
}

struct SupervisorShared {
    state: Mutex<SupervisorState>,
    condvar: Condvar,
    wake: Arc<WakeNotify>,
}

impl SupervisorShared {
    fn new_idle(wake: Arc<WakeNotify>) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(SupervisorState {
                snapshot: Arc::new(SupervisorSnapshot::default()),
                revision: 0,
                accepted_diagnostics: None,
                terminal_failure_generation: None,
                replay_events: VecDeque::new(),
                replay_events_dropped: 0,
                replay_frontend_events: VecDeque::new(),
                replay_lvdt_events: VecDeque::new(),
                replay_lvdt_queued_samples: 0,
                stop_requested: false,
                stop_message: None,
                fault: None,
                stdout_eof: false,
                stderr_eof: false,
                child_exit: None,
                worker_done: false,
                worker_pid: None,
                wake_epoch: 0,
            }),
            condvar: Condvar::new(),
            wake,
        })
    }

    fn new_starting(wake: Arc<WakeNotify>, source: Source) -> Arc<Self> {
        let shared = Self::new_idle(wake);
        {
            let mut state = lock_unpoisoned(&shared.state);
            let snapshot = Arc::make_mut(&mut state.snapshot);
            snapshot.phase = SupervisorPhase::Starting;
            snapshot.message = "Starting…".to_owned();
            snapshot.source = Some(source);
            state.revision = 1;
        }
        shared
    }

    fn snapshot(&self) -> Arc<SupervisorSnapshot> {
        lock_unpoisoned(&self.state).snapshot.clone()
    }

    fn snapshot_with_revision(&self) -> (Arc<SupervisorSnapshot>, u64) {
        let state = lock_unpoisoned(&self.state);
        (state.snapshot.clone(), state.revision)
    }

    fn revision(&self) -> u64 {
        lock_unpoisoned(&self.state).revision
    }

    fn worker_pid(&self) -> Option<u32> {
        lock_unpoisoned(&self.state).worker_pid
    }

    fn request_stop(&self, message: &str) -> bool {
        let mut changed = false;
        let active = {
            let mut state = lock_unpoisoned(&self.state);
            let active = matches!(
                state.snapshot.phase,
                SupervisorPhase::Starting | SupervisorPhase::Running | SupervisorPhase::Stopping
            );
            if state.snapshot.phase.is_terminal() || state.worker_done {
                return false;
            }
            state.stop_requested = true;
            state.stop_message = Some(message.to_owned());
            state.wake_epoch = state.wake_epoch.wrapping_add(1);
            if matches!(
                state.snapshot.phase,
                SupervisorPhase::Starting | SupervisorPhase::Running
            ) {
                let snapshot = Arc::make_mut(&mut state.snapshot);
                snapshot.phase = SupervisorPhase::Stopping;
                snapshot.message = message.to_owned();
                state.revision = state.revision.wrapping_add(1).max(1);
                changed = true;
            }
            active
        };
        self.condvar.notify_all();
        if changed {
            self.wake.wake();
        }
        active
    }

    fn record_fault(&self, fault: SupervisorError) {
        let changed = {
            let mut state = lock_unpoisoned(&self.state);
            if state.fault.is_some() {
                false
            } else {
                let message = fault.to_string();
                state.fault = Some(Arc::new(fault));
                let snapshot = Arc::make_mut(&mut state.snapshot);
                if snapshot.message != message {
                    snapshot.message = message;
                }
                state.revision = state.revision.wrapping_add(1).max(1);
                state.wake_epoch = state.wake_epoch.wrapping_add(1);
                true
            }
        };
        self.condvar.notify_all();
        if changed {
            self.wake.wake();
        }
    }

    fn fail_start(&self, fault: SupervisorError) {
        let message = fault.to_string();
        self.fail_start_text(Some(Arc::new(fault)), message);
    }

    fn fail_start_text(&self, fault: Option<Arc<SupervisorError>>, message: String) {
        {
            let mut state = lock_unpoisoned(&self.state);
            if state.fault.is_none() {
                state.fault = fault;
            }
            state.stop_requested = true;
            state.worker_done = true;
            let snapshot = Arc::make_mut(&mut state.snapshot);
            snapshot.phase = SupervisorPhase::Error;
            snapshot.completion_reason = Some(CompletionReason::Failed);
            snapshot.message = message.clone();
            push_session_error(snapshot, "supervisor", &message);
            state.revision = state.revision.wrapping_add(1).max(1);
            state.wake_epoch = state.wake_epoch.wrapping_add(1);
        }
        self.condvar.notify_all();
        self.wake.wake();
    }

    fn mark_spawned(&self, pid: u32) {
        {
            let mut state = lock_unpoisoned(&self.state);
            state.worker_pid = Some(pid);
            let stopped = state.stop_requested;
            let stop_message = state.stop_message.clone();
            let snapshot = Arc::make_mut(&mut state.snapshot);
            if stopped {
                snapshot.phase = SupervisorPhase::Stopping;
                snapshot.message = stop_message.unwrap_or_else(|| "Stopping…".to_owned());
            } else {
                snapshot.phase = SupervisorPhase::Running;
                snapshot.message = "Running".to_owned();
            }
            state.revision = state.revision.wrapping_add(1).max(1);
            state.wake_epoch = state.wake_epoch.wrapping_add(1);
        }
        self.condvar.notify_all();
        self.wake.wake();
    }

    fn mark_stdout_eof(&self) {
        let mut state = lock_unpoisoned(&self.state);
        state.stdout_eof = true;
        state.wake_epoch = state.wake_epoch.wrapping_add(1);
        self.condvar.notify_all();
    }

    fn mark_stderr_eof(&self) {
        let mut state = lock_unpoisoned(&self.state);
        state.stderr_eof = true;
        state.wake_epoch = state.wake_epoch.wrapping_add(1);
        self.condvar.notify_all();
    }

    fn record_child_exit(&self, outcome: ChildExitOutcome) {
        let mut state = lock_unpoisoned(&self.state);
        state.child_exit = Some(outcome);
        state.wake_epoch = state.wake_epoch.wrapping_add(1);
        self.condvar.notify_all();
    }

    fn append_stderr(&self, line: &str) {
        let changed = {
            let mut state = lock_unpoisoned(&self.state);
            let snapshot = Arc::make_mut(&mut state.snapshot);
            let changed = push_bounded(&mut snapshot.stderr, line, MAX_STDERR_BYTES);
            if changed && snapshot.stderr.len() < MAX_STDERR_BYTES {
                push_bounded(&mut snapshot.stderr, "\n", MAX_STDERR_BYTES);
            }
            if changed {
                state.revision = state.revision.wrapping_add(1).max(1);
            }
            changed
        };
        if changed {
            self.wake.wake();
        }
    }

    fn accept_message(&self, message: SupervisorMessage) -> bool {
        let mut snapshot_changed = false;
        let mut replay_pushed = false;
        {
            let mut state = lock_unpoisoned(&self.state);
            match message {
                SupervisorMessage::Devices(devices) => {
                    let next: Vec<DeviceStatus> =
                        devices.into_iter().take(MAX_DEVICE_RECORDS).collect();
                    if state.snapshot.devices != next {
                        let snapshot = Arc::make_mut(&mut state.snapshot);
                        snapshot.devices = next;
                        state.revision = state.revision.wrapping_add(1).max(1);
                        snapshot_changed = true;
                    }
                }
                SupervisorMessage::Ready {
                    source,
                    device_present,
                    sensor_clock_us: _,
                } => {
                    let snapshot = Arc::make_mut(&mut state.snapshot);
                    snapshot.source = Some(source);
                    snapshot.camera_ready = device_present;
                    if snapshot.phase == SupervisorPhase::Starting {
                        snapshot.phase = SupervisorPhase::Running;
                        snapshot.message = "Running".to_owned();
                    }
                    state.revision = state.revision.wrapping_add(1).max(1);
                    snapshot_changed = true;
                }
                SupervisorMessage::Diagnostics(diagnostics) => {
                    if accept_diagnostics_locked(&mut state, *diagnostics) {
                        snapshot_changed = true;
                    }
                }
                SupervisorMessage::Frame(frame) => {
                    let positive_count = frame.pixels.iter().fold(0_u64, |count, pixel| {
                        count + if *pixel == 1 { 1_u64 } else { 0_u64 }
                    });
                    let negative_count = frame.pixels.iter().fold(0_u64, |count, pixel| {
                        count + if *pixel == 2 { 1_u64 } else { 0_u64 }
                    });
                    let handle = PreviewFrameHandle {
                        sequence: frame.sequence,
                        sensor_clock_us: frame.sensor_clock_us,
                        width: frame.width,
                        height: frame.height,
                        positive_count,
                        negative_count,
                        pixels: Arc::from(frame.pixels),
                    };
                    let snapshot = Arc::make_mut(&mut state.snapshot);
                    snapshot.latest_frame = Some(Arc::new(handle));
                    if snapshot.phase == SupervisorPhase::Starting {
                        snapshot.phase = SupervisorPhase::Running;
                        snapshot.message = "Running".to_owned();
                    }
                    state.revision = state.revision.wrapping_add(1).max(1);
                    snapshot_changed = true;
                }
                SupervisorMessage::Error { category, message } => {
                    let text = if category.is_empty() {
                        message.clone()
                    } else {
                        format!("{category}: {message}")
                    };
                    let snapshot = Arc::make_mut(&mut state.snapshot);
                    let before_errors = snapshot.session_errors.len();
                    push_session_error(
                        snapshot,
                        if category.is_empty() {
                            "worker"
                        } else {
                            &category
                        },
                        &message,
                    );
                    let changed_message = snapshot.message != text;
                    if changed_message {
                        snapshot.message = text;
                    }
                    if snapshot.session_errors.len() != before_errors || changed_message {
                        state.revision = state.revision.wrapping_add(1).max(1);
                        snapshot_changed = true;
                    }
                }
                SupervisorMessage::Finished {
                    total_events,
                    elapsed_seconds,
                    error,
                } => {
                    let stopped = state.stop_requested;
                    let snapshot = Arc::make_mut(&mut state.snapshot);
                    snapshot.total_events = snapshot.total_events.max(total_events);
                    snapshot.elapsed_seconds = snapshot.elapsed_seconds.max(elapsed_seconds);
                    if let Some(error) = error {
                        snapshot.phase = SupervisorPhase::Error;
                        snapshot.completion_reason = Some(CompletionReason::Failed);
                        snapshot.message = error.clone();
                        push_session_error(snapshot, "session", &error);
                    } else if stopped {
                        snapshot.phase = SupervisorPhase::Completed;
                        snapshot.completion_reason = Some(CompletionReason::OperatorStop);
                        snapshot.message = "Stopped.".to_owned();
                    } else {
                        snapshot.phase = SupervisorPhase::Completed;
                        snapshot.completion_reason = Some(CompletionReason::NaturalEnd);
                        snapshot.message = "Completed.".to_owned();
                    }
                    state.revision = state.revision.wrapping_add(1).max(1);
                    snapshot_changed = true;
                }
                SupervisorMessage::DeviceCapabilities(capabilities) => {
                    let snapshot = Arc::make_mut(&mut state.snapshot);
                    snapshot.device_capabilities_present = true;
                    snapshot.device_capabilities = Some(capabilities);
                    state.revision = state.revision.wrapping_add(1).max(1);
                    snapshot_changed = true;
                }
                SupervisorMessage::ConfigurationState(configuration) => {
                    let snapshot = Arc::make_mut(&mut state.snapshot);
                    snapshot.configuration_revision =
                        snapshot.configuration_revision.wrapping_add(1).max(1);
                    snapshot.configuration_state = Some(configuration);
                    state.revision = state.revision.wrapping_add(1).max(1);
                    snapshot_changed = true;
                }
                SupervisorMessage::Command => {}
                SupervisorMessage::Piezo => {
                    if !state.snapshot.piezo_available {
                        let snapshot = Arc::make_mut(&mut state.snapshot);
                        snapshot.piezo_available = true;
                        state.revision = state.revision.wrapping_add(1).max(1);
                        snapshot_changed = true;
                    }
                }
                SupervisorMessage::LiveLvdt => {
                    let snapshot = Arc::make_mut(&mut state.snapshot);
                    let before = snapshot.session_errors.len();
                    push_session_error(
                        snapshot,
                        "lvdt",
                        "Live LVDT streaming is not connected to the Rune needle view; use replay LVDT.",
                    );
                    if snapshot.session_errors.len() != before {
                        state.revision = state.revision.wrapping_add(1).max(1);
                        snapshot_changed = true;
                    }
                }
                SupervisorMessage::ReplayLvdt(batch) => {
                    let samples = batch.samples.len();
                    let mut dropped = 0_u64;
                    while !state.replay_lvdt_events.is_empty()
                        && (state.replay_lvdt_events.len() >= MAX_REPLAY_LVDT_BATCHES
                            || state.replay_lvdt_queued_samples.saturating_add(samples)
                                > MAX_REPLAY_LVDT_QUEUED_SAMPLES)
                    {
                        if let Some(old) = state.replay_lvdt_events.pop_front() {
                            state.replay_lvdt_queued_samples = state
                                .replay_lvdt_queued_samples
                                .saturating_sub(old.samples.len());
                        }
                        dropped = dropped.saturating_add(1);
                    }
                    if samples <= MAX_REPLAY_LVDT_QUEUED_SAMPLES {
                        state.replay_lvdt_queued_samples =
                            state.replay_lvdt_queued_samples.saturating_add(samples);
                        state.replay_lvdt_events.push_back(batch);
                    } else {
                        dropped = dropped.saturating_add(1);
                    }
                    if dropped > 0 {
                        let snapshot = Arc::make_mut(&mut state.snapshot);
                        snapshot.replay_lvdt_dropped_batches =
                            snapshot.replay_lvdt_dropped_batches.saturating_add(dropped);
                        state.revision = state.revision.wrapping_add(1).max(1);
                        snapshot_changed = true;
                    }
                    replay_pushed = true;
                }
                SupervisorMessage::HotPixelReport(report) => {
                    let snapshot = Arc::make_mut(&mut state.snapshot);
                    snapshot.hot_pixel_report = Some(report);
                    state.revision = state.revision.wrapping_add(1).max(1);
                    snapshot_changed = true;
                }
                SupervisorMessage::ReplayReady { generation } => {
                    if generation != 0 && state.snapshot.replay_ready_generation != Some(generation)
                    {
                        let snapshot = Arc::make_mut(&mut state.snapshot);
                        snapshot.replay_ready_generation = Some(generation);
                        state.revision = state.revision.wrapping_add(1).max(1);
                        snapshot_changed = true;
                    }
                }
                SupervisorMessage::ReplayReadySnapshot { ready } => {
                    let generation = ready.generation.0;
                    let snapshot = Arc::make_mut(&mut state.snapshot);
                    snapshot.replay_ready_generation = Some(generation);
                    snapshot.replay_ready = Some(ready.clone());
                    state.revision = state.revision.wrapping_add(1).max(1);
                    snapshot_changed = true;
                    push_frontend_event_locked(&mut state, ReplayFrontendEvent::Ready(ready));
                    replay_pushed = true;
                }
                SupervisorMessage::ReplayProgressSnapshot { event } => {
                    let generation = event.generation.0;
                    let request_id = event.request_id.0;
                    let progress = ReplayClipProgress {
                        input_events: event.progress.input_events,
                        input_triggers: event.progress.input_triggers,
                        selected_events: event.progress.selected_events,
                        selected_triggers: event.progress.selected_triggers,
                        decoded_sensor_bytes: event.progress.decoded_sensor_bytes,
                        output_payload_bytes: event.progress.output_payload_bytes,
                    };
                    let partial = ReplaySupervisorEvent {
                        generation,
                        request_id,
                        kind: ReplaySupervisorEventKind::Progress(progress),
                    };
                    push_replay_event_locked(&mut state, partial);
                    push_frontend_event_locked(&mut state, ReplayFrontendEvent::Progress(event));
                    replay_pushed = true;
                }
                SupervisorMessage::ReplayResultSnapshot { result } => {
                    let generation = result.generation.0;
                    let request_id = result.request_id.0;
                    let (outcome, message) = partial_result(&result.outcome);
                    let partial = ReplaySupervisorEvent {
                        generation,
                        request_id,
                        kind: ReplaySupervisorEventKind::Result { outcome, message },
                    };
                    push_replay_event_locked(&mut state, partial);
                    push_frontend_event_locked(&mut state, ReplayFrontendEvent::Result(result));
                    replay_pushed = true;
                }
                SupervisorMessage::ReplayProgress {
                    generation,
                    request_id,
                    progress,
                } => {
                    let event = ReplaySupervisorEvent {
                        generation,
                        request_id,
                        kind: ReplaySupervisorEventKind::Progress(progress),
                    };
                    push_replay_event_locked(&mut state, event);
                    replay_pushed = true;
                }
                SupervisorMessage::ReplayResult {
                    generation,
                    request_id,
                    outcome,
                    message,
                } => {
                    let event = ReplaySupervisorEvent {
                        generation,
                        request_id,
                        kind: ReplaySupervisorEventKind::Result { outcome, message },
                    };
                    push_replay_event_locked(&mut state, event);
                    replay_pushed = true;
                }
            }
        }
        if snapshot_changed || replay_pushed {
            self.wake.wake();
        }
        snapshot_changed || replay_pushed
    }

    fn take_replay_events(&self) -> Vec<ReplaySupervisorEvent> {
        let mut state = lock_unpoisoned(&self.state);
        state.replay_events.drain(..).collect()
    }

    fn take_replay_frontend_events(&self) -> Vec<ReplayFrontendEvent> {
        let mut state = lock_unpoisoned(&self.state);
        state.replay_frontend_events.drain(..).collect()
    }

    fn take_replay_lvdt_events(&self) -> Vec<ReplayLvdtBatch> {
        let mut state = lock_unpoisoned(&self.state);
        state.replay_lvdt_queued_samples = 0;
        state.replay_lvdt_events.drain(..).collect()
    }
}

fn partial_result(outcome: &ReplayAnalysisOutcome) -> (ReplayOutcome, String) {
    match outcome {
        ReplayAnalysisOutcome::Applied { .. } => (ReplayOutcome::Applied, String::new()),
        ReplayAnalysisOutcome::Rejected(message) => (ReplayOutcome::Rejected, message.clone()),
        ReplayAnalysisOutcome::Exported(_) => (ReplayOutcome::Exported, String::new()),
        ReplayAnalysisOutcome::ExportFailed(message) => {
            (ReplayOutcome::ExportFailed, message.clone())
        }
        ReplayAnalysisOutcome::ExportCancelled(message) => {
            (ReplayOutcome::ExportCancelled, message.clone())
        }
    }
}

fn push_frontend_event_locked(state: &mut SupervisorState, event: ReplayFrontendEvent) {
    if state.replay_frontend_events.len() >= MAX_REPLAY_EVENTS {
        state.replay_frontend_events.pop_front();
        state.replay_events_dropped = state.replay_events_dropped.saturating_add(1);
        let dropped = state.replay_events_dropped;
        let snapshot = Arc::make_mut(&mut state.snapshot);
        snapshot.replay_events_dropped = dropped;
    }
    state.replay_frontend_events.push_back(event);
}

fn push_bounded(target: &mut String, value: &str, limit: usize) -> bool {
    let mut changed = false;
    for character in value.chars() {
        if target.len().saturating_add(character.len_utf8()) > limit {
            break;
        }
        target.push(character);
        changed = true;
    }
    changed
}

fn push_session_error(snapshot: &mut SupervisorSnapshot, category: &str, message: &str) {
    let trimmed = message.trim();
    if trimmed.is_empty() {
        return;
    }
    if snapshot
        .session_errors
        .iter()
        .any(|existing| existing.category == category && existing.message == trimmed)
    {
        return;
    }
    if snapshot.session_errors.len() >= MAX_SESSION_ERRORS && !snapshot.session_errors.is_empty() {
        snapshot.session_errors.remove(0);
    }
    snapshot.session_errors.push(SessionErrorRecord {
        category: category.to_owned(),
        message: trimmed.to_owned(),
    });
}

fn push_replay_event_locked(state: &mut SupervisorState, event: ReplaySupervisorEvent) {
    if state.replay_events.len() >= MAX_REPLAY_EVENTS {
        state.replay_events.pop_front();
        state.replay_events_dropped = state.replay_events_dropped.saturating_add(1);
        let dropped = state.replay_events_dropped;
        let snapshot = Arc::make_mut(&mut state.snapshot);
        snapshot.replay_events_dropped = dropped;
    }
    state.replay_events.push_back(event);
}

fn accept_diagnostics_locked(state: &mut SupervisorState, diagnostics: Diagnostics) -> bool {
    let generation = diagnostics.session_generation;
    let sequence = diagnostics.diagnostic_sequence;
    if generation == 0 || sequence == 0 {
        if state.accepted_diagnostics.is_some() {
            return false;
        }
    } else if let Some((accepted_generation, accepted_sequence)) = state.accepted_diagnostics {
        if generation < accepted_generation
            || (generation == accepted_generation && sequence <= accepted_sequence)
        {
            return false;
        }
    }
    if generation != 0 && generation < state.snapshot.session_generation {
        return false;
    }
    let reports_failure = diagnostics.recording.phase == Some(wire::RecordingPhase::Failed);
    let terminal_failure = reports_failure && !diagnostics.recording.retry_allowed();
    if let Some(failure_generation) = state.terminal_failure_generation
        && generation <= failure_generation
        && !reports_failure
    {
        return false;
    }
    if terminal_failure {
        state.terminal_failure_generation = Some(generation);
    } else if state
        .terminal_failure_generation
        .is_some_and(|failure_generation| generation > failure_generation)
    {
        state.terminal_failure_generation = None;
    }
    if generation != 0 && sequence != 0 {
        state.accepted_diagnostics = Some((generation, sequence));
    }
    let snapshot = Arc::make_mut(&mut state.snapshot);
    snapshot.diagnostics = Some(diagnostics);
    if generation > snapshot.session_generation {
        snapshot.session_generation = generation;
    }
    if matches!(
        snapshot.phase,
        SupervisorPhase::Idle | SupervisorPhase::Starting
    ) {
        snapshot.phase = SupervisorPhase::Running;
        snapshot.message = "Running".to_owned();
    }
    state.revision = state.revision.wrapping_add(1).max(1);
    true
}

struct ControlQueueState {
    queue: VecDeque<Vec<u8>>,
    stop: bool,
    closed: bool,
}

struct ControlQueue {
    state: Mutex<ControlQueueState>,
    condvar: Condvar,
    capacity: usize,
    shutdown_packet: Vec<u8>,
}

impl ControlQueue {
    fn new() -> Result<Self, SupervisorError> {
        let shutdown_packet = encode_simple_command(CommandKind::Shutdown)
            .map_err(|source| SupervisorError::CommandEncoding { source })?;
        Ok(Self {
            state: Mutex::new(ControlQueueState {
                queue: VecDeque::with_capacity(CONTROL_QUEUE_CAPACITY),
                stop: false,
                closed: false,
            }),
            condvar: Condvar::new(),
            capacity: CONTROL_QUEUE_CAPACITY,
            shutdown_packet,
        })
    }

    fn send(&self, packet: Vec<u8>) -> Result<(), SupervisorError> {
        let mut state = lock_unpoisoned(&self.state);
        if state.stop || state.closed {
            return Err(SupervisorError::ControlClosed);
        }
        if state.queue.len() >= self.capacity {
            return Err(SupervisorError::ControlQueueFull);
        }
        state.queue.push_back(packet);
        self.condvar.notify_one();
        Ok(())
    }

    fn request_stop(&self) {
        let mut state = lock_unpoisoned(&self.state);
        state.stop = true;
        self.condvar.notify_all();
    }

    fn close(&self) {
        let mut state = lock_unpoisoned(&self.state);
        state.closed = true;
        state.queue.clear();
        self.condvar.notify_all();
    }
}

fn run_control_writer(
    mut stdin: ChildStdin,
    control: Arc<ControlQueue>,
    shared: Arc<SupervisorShared>,
) {
    loop {
        let (packet, close_after) = {
            let mut state = lock_unpoisoned(&control.state);
            while !state.stop && !state.closed && state.queue.is_empty() {
                state = wait_unpoisoned(&control.condvar, state);
            }
            if state.stop {
                state.closed = true;
                (Some(control.shutdown_packet.clone()), true)
            } else if state.closed {
                (None, true)
            } else {
                (state.queue.pop_front(), false)
            }
        };
        if let Some(packet) = packet {
            if let Err(source) = stdin.write_all(&packet).and_then(|()| stdin.flush()) {
                shared.record_fault(SupervisorError::Write { source });
                break;
            }
        }
        if close_after {
            break;
        }
    }
}

fn run_stdout_reader(stdout: ChildStdout, shared: Arc<SupervisorShared>) {
    let mut reader = BufReader::new(stdout);
    let mut decoder = FrameDecoder::new(capture_protocol_core::MAX_ENVELOPE_PACKET_BYTES, 65536);
    let mut buffer = [0_u8; 8192];
    let mut messages: Vec<SupervisorMessage> = Vec::new();
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => {
                if let Err(source) = decoder.finish() {
                    shared.record_fault(SupervisorError::Framing { source });
                }
                shared.mark_stdout_eof();
                return;
            }
            Ok(read) => {
                let Some(chunk) = buffer.get(..read) else {
                    shared.record_fault(SupervisorError::Protocol {
                        source: ProtocolError::InvalidLength,
                    });
                    break;
                };
                messages.clear();
                match decoder.feed_with(chunk, &mut messages, decode_supervisor_packet) {
                    Ok(()) => {
                        for message in messages.drain(..) {
                            shared.accept_message(message);
                        }
                    }
                    Err(source) => {
                        shared.record_fault(SupervisorError::Framing { source });
                        break;
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(source) => {
                shared.record_fault(SupervisorError::Read { source });
                break;
            }
        }
    }
    shared.mark_stdout_eof();
}

fn run_stderr_reader(stderr: ChildStderr, shared: Arc<SupervisorShared>) {
    let mut reader = BufReader::new(stderr);
    let mut line = Vec::with_capacity(513);
    loop {
        line.clear();
        match (&mut reader).take(513).read_until(b'\n', &mut line) {
            Ok(0) => break,
            Ok(_) => {
                let text = String::from_utf8_lossy(&line);
                shared.append_stderr(text.trim_end());
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(source) => {
                shared.record_fault(SupervisorError::Read { source });
                break;
            }
        }
    }
    shared.mark_stderr_eof();
}

fn exit_outcome(status: &std::process::ExitStatus) -> ChildExitOutcome {
    let code = status.code();
    let signal = {
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            status.signal()
        }
        #[cfg(not(unix))]
        {
            None
        }
    };
    ChildExitOutcome {
        success: status.success(),
        code,
        signal,
    }
}

enum RunnerAction {
    Wait {
        deadline: Option<Instant>,
        epoch: u64,
    },
    RequestStop(bool),
    Signal(&'static str),
    Finalize,
    CleanupTimeout,
}

fn run_supervisor(
    shared: Arc<SupervisorShared>,
    control: Arc<ControlQueue>,
    wake: Arc<WakeNotify>,
    launch: SupervisorLaunch,
) {
    let mut command = Command::new(&launch.program);
    command
        .args(&launch.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(source) => {
            shared.fail_start(SupervisorError::Spawn { source });
            control.close();
            return;
        }
    };
    let pid = child.id();
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    shared.mark_spawned(pid);
    if let Some(stdin) = stdin {
        let writer_control = Arc::clone(&control);
        let writer_shared = Arc::clone(&shared);
        match thread::Builder::new()
            .name("rune-capture-control".to_owned())
            .spawn(move || run_control_writer(stdin, writer_control, writer_shared))
        {
            Ok(_handle) => {}
            Err(source) => {
                shared.record_fault(SupervisorError::Thread { source });
            }
        }
    } else {
        shared.record_fault(SupervisorError::ControlClosed);
    }
    if let Some(stdout) = stdout {
        let reader_shared = Arc::clone(&shared);
        match thread::Builder::new()
            .name("rune-capture-stdout".to_owned())
            .spawn(move || run_stdout_reader(stdout, reader_shared))
        {
            Ok(_handle) => {}
            Err(source) => {
                shared.record_fault(SupervisorError::Thread { source });
                shared.mark_stdout_eof();
            }
        }
    } else {
        shared.mark_stdout_eof();
    }
    if let Some(stderr) = stderr {
        let reader_shared = Arc::clone(&shared);
        match thread::Builder::new()
            .name("rune-capture-stderr".to_owned())
            .spawn(move || run_stderr_reader(stderr, reader_shared))
        {
            Ok(_handle) => {}
            Err(source) => {
                shared.record_fault(SupervisorError::Thread { source });
                shared.mark_stderr_eof();
            }
        }
    } else {
        shared.mark_stderr_eof();
    }
    let waiter_shared = Arc::clone(&shared);
    match thread::Builder::new()
        .name("rune-capture-waiter".to_owned())
        .spawn(move || {
            let outcome = match child.wait() {
                Ok(status) => exit_outcome(&status),
                Err(source) => {
                    waiter_shared.record_fault(SupervisorError::Wait { source });
                    ChildExitOutcome {
                        success: false,
                        code: None,
                        signal: None,
                    }
                }
            };
            waiter_shared.record_child_exit(outcome);
        }) {
        Ok(_handle) => {}
        Err(source) => {
            shared.record_fault(SupervisorError::Thread { source });
            shared.record_child_exit(ChildExitOutcome {
                success: false,
                code: None,
                signal: None,
            });
        }
    }

    let mut escalation = 0_u8;
    let mut signal_stage = 0_u8;
    let mut stop_deadline: Option<Instant> = None;
    let mut eof_deadline: Option<Instant> = None;
    loop {
        let mut needs_wake = false;
        let action = {
            let mut state = lock_unpoisoned(&shared.state);
            let now = Instant::now();
            let epoch = state.wake_epoch;
            if state.worker_done {
                RunnerAction::Finalize
            } else if state.fault.is_some() && !state.stop_requested {
                let fault_message = state.fault.as_ref().map(|fault| fault.to_string());
                state.stop_requested = true;
                state.stop_message = fault_message;
                escalation = 1;
                stop_deadline = Some(now + STOP_GRACE);
                if matches!(
                    state.snapshot.phase,
                    SupervisorPhase::Starting | SupervisorPhase::Running
                ) {
                    let stop_message = state
                        .stop_message
                        .clone()
                        .unwrap_or_else(|| "Stopping…".to_owned());
                    let snapshot = Arc::make_mut(&mut state.snapshot);
                    snapshot.phase = SupervisorPhase::Stopping;
                    snapshot.message = stop_message;
                    state.revision = state.revision.wrapping_add(1).max(1);
                    needs_wake = true;
                }
                RunnerAction::RequestStop(needs_wake)
            } else if state.stop_requested && escalation == 0 {
                escalation = 1;
                stop_deadline = Some(now + STOP_GRACE);
                if matches!(
                    state.snapshot.phase,
                    SupervisorPhase::Starting | SupervisorPhase::Running
                ) {
                    let stop_message = state
                        .stop_message
                        .clone()
                        .unwrap_or_else(|| "Stopping…".to_owned());
                    let snapshot = Arc::make_mut(&mut state.snapshot);
                    snapshot.phase = SupervisorPhase::Stopping;
                    snapshot.message = stop_message;
                    state.revision = state.revision.wrapping_add(1).max(1);
                    needs_wake = true;
                }
                RunnerAction::RequestStop(needs_wake)
            } else if state.child_exit.is_some() {
                if state.stdout_eof && state.stderr_eof {
                    RunnerAction::Finalize
                } else if eof_deadline.is_none() {
                    eof_deadline = Some(now + STOP_KILL_GRACE);
                    RunnerAction::Wait {
                        deadline: eof_deadline,
                        epoch,
                    }
                } else if now >= eof_deadline.unwrap_or(now) {
                    RunnerAction::Finalize
                } else {
                    RunnerAction::Wait {
                        deadline: eof_deadline,
                        epoch,
                    }
                }
            } else if state.stop_requested {
                let deadline = stop_deadline.unwrap_or(now);
                if now >= deadline {
                    if signal_stage == 0 {
                        signal_stage = 1;
                        stop_deadline = Some(now + STOP_KILL_GRACE);
                        RunnerAction::Signal("TERM")
                    } else if signal_stage == 1 {
                        signal_stage = 2;
                        stop_deadline = Some(now + STOP_KILL_GRACE);
                        RunnerAction::Signal("KILL")
                    } else {
                        RunnerAction::CleanupTimeout
                    }
                } else {
                    RunnerAction::Wait {
                        deadline: Some(deadline),
                        epoch,
                    }
                }
            } else {
                RunnerAction::Wait {
                    deadline: None,
                    epoch,
                }
            }
        };
        match action {
            RunnerAction::RequestStop(wake_now) => {
                control.request_stop();
                if wake_now {
                    wake.wake();
                }
            }
            RunnerAction::Signal(signal) => {
                signal_process_group(pid, signal, &shared, &wake);
            }
            RunnerAction::Wait { deadline, epoch } => {
                let mut state = lock_unpoisoned(&shared.state);
                loop {
                    if state.wake_epoch != epoch {
                        break;
                    }
                    match deadline {
                        Some(deadline) => {
                            let now = Instant::now();
                            if now >= deadline {
                                break;
                            }
                            state = wait_timeout_unpoisoned(
                                &shared.condvar,
                                state,
                                deadline.saturating_duration_since(now),
                            );
                        }
                        None => {
                            state = wait_unpoisoned(&shared.condvar, state);
                        }
                    }
                }
            }
            RunnerAction::Finalize => {
                finalize_supervisor(&shared, &control, &wake, None);
                return;
            }
            RunnerAction::CleanupTimeout => {
                finalize_supervisor(&shared, &control, &wake, Some(pid));
                return;
            }
        }
    }
}

fn signal_process_group(
    pid: u32,
    signal: &str,
    shared: &Arc<SupervisorShared>,
    wake: &Arc<WakeNotify>,
) {
    let group = format!("-{pid}");
    match Command::new("/bin/kill")
        .args(["-s", signal, group.as_str()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        Ok(status) if status.success() => {}
        Ok(status) => {
            shared.append_stderr(&format!("cleanup signal {signal} exited with {status}"));
            wake.wake();
        }
        Err(source) => {
            shared.record_fault(SupervisorError::Signal { source });
        }
    }
}

fn finalize_supervisor(
    shared: &Arc<SupervisorShared>,
    control: &Arc<ControlQueue>,
    wake: &Arc<WakeNotify>,
    cleanup_timeout_pid: Option<u32>,
) {
    {
        let mut state = lock_unpoisoned(&shared.state);
        if state.worker_done {
            return;
        }
        state.worker_done = true;
        state.worker_pid = None;
        state.wake_epoch = state.wake_epoch.wrapping_add(1);
        if cleanup_timeout_pid.is_some() && state.fault.is_none() {
            state.fault = Some(Arc::new(SupervisorError::CleanupTimeout {
                pid: cleanup_timeout_pid.unwrap_or(0),
            }));
        }
        let fault = state.fault.clone();
        let stopped = state.stop_requested;
        let child_exit = state.child_exit;
        let snapshot = Arc::make_mut(&mut state.snapshot);
        if let Some(fault) = fault {
            snapshot.phase = SupervisorPhase::Error;
            snapshot.completion_reason = Some(CompletionReason::Failed);
            let message = fault.to_string();
            snapshot.message = message.clone();
            push_session_error(snapshot, "supervisor", &message);
        } else if stopped {
            if snapshot.phase != SupervisorPhase::Error {
                snapshot.phase = SupervisorPhase::Completed;
                snapshot.completion_reason = Some(CompletionReason::OperatorStop);
                snapshot.message = "Stopped.".to_owned();
            }
        } else if snapshot.phase != SupervisorPhase::Error {
            match child_exit {
                Some(outcome) if outcome.success => {
                    snapshot.phase = SupervisorPhase::Completed;
                    snapshot.completion_reason = snapshot
                        .completion_reason
                        .or(Some(CompletionReason::NaturalEnd));
                    if snapshot.message.is_empty() || snapshot.message == "Running" {
                        snapshot.message = "Completed.".to_owned();
                    }
                }
                Some(outcome) => {
                    let message = match (outcome.code, outcome.signal) {
                        (Some(code), _) => {
                            format!("Capture worker exited with code {code}.")
                        }
                        (None, Some(signal)) => {
                            format!("Capture worker exited from signal {signal}.")
                        }
                        (None, None) => "Capture worker exited unsuccessfully.".to_owned(),
                    };
                    snapshot.phase = SupervisorPhase::Error;
                    snapshot.completion_reason = Some(CompletionReason::Failed);
                    snapshot.message = message.clone();
                    push_session_error(snapshot, "worker", &message);
                }
                None => {
                    snapshot.phase = SupervisorPhase::Error;
                    snapshot.completion_reason = Some(CompletionReason::Failed);
                    let message = "Capture worker ended without an exit status.".to_owned();
                    snapshot.message = message.clone();
                    push_session_error(snapshot, "worker", &message);
                }
            }
        }
        state.revision = state.revision.wrapping_add(1).max(1);
    }
    control.close();
    shared.condvar.notify_all();
    wake.wake();
}

struct SupervisorRuntime {
    shared: Arc<SupervisorShared>,
    control: Arc<ControlQueue>,
}

impl Drop for SupervisorRuntime {
    fn drop(&mut self) {
        self.shared.request_stop("Stopping…");
    }
}

pub struct SupervisorController {
    wake: Arc<WakeNotify>,
    active: Option<SupervisorRuntime>,
    last_snapshot: Arc<SupervisorSnapshot>,
    last_revision: u64,
    #[cfg(test)]
    test: Option<TestSupervisor>,
}

#[cfg(test)]
pub(super) struct TestSupervisor {
    shared: Arc<SupervisorShared>,
    sent: Vec<Vec<u8>>,
}

impl SupervisorController {
    pub fn new(wake: Arc<WakeNotify>) -> Self {
        let idle = Arc::new(SupervisorSnapshot::default());
        Self {
            wake,
            active: None,
            last_snapshot: idle,
            last_revision: 0,
            #[cfg(test)]
            test: None,
        }
    }

    fn shared(&self) -> Option<Arc<SupervisorShared>> {
        #[cfg(test)]
        if let Some(test) = &self.test {
            return Some(Arc::clone(&test.shared));
        }
        self.active
            .as_ref()
            .map(|runtime| Arc::clone(&runtime.shared))
    }

    pub fn snapshot(&self) -> Arc<SupervisorSnapshot> {
        match self.shared() {
            Some(shared) => shared.snapshot(),
            None => self.last_snapshot.clone(),
        }
    }

    pub fn revision(&self) -> u64 {
        match self.shared() {
            Some(shared) => shared.revision(),
            None => self.last_revision,
        }
    }

    pub fn refresh(&mut self) -> Option<(Arc<SupervisorSnapshot>, u64)> {
        let shared = self.shared()?;
        let (snapshot, revision) = shared.snapshot_with_revision();
        if revision == self.last_revision {
            return None;
        }
        self.last_revision = revision;
        self.last_snapshot = Arc::clone(&snapshot);
        Some((snapshot, revision))
    }

    pub fn is_active(&self) -> bool {
        self.snapshot().phase.is_active()
    }

    pub fn worker_pid(&self) -> Option<u32> {
        match self.shared() {
            Some(shared) => shared.worker_pid(),
            None => None,
        }
    }

    pub fn start_session(&mut self, launch: SupervisorLaunch) -> Result<(), SupervisorError> {
        if self.snapshot().phase.is_active() {
            return Err(SupervisorError::AlreadyActive);
        }
        if launch.program.as_os_str().is_empty() {
            return Err(SupervisorError::EmptyProgram);
        }
        #[cfg(test)]
        if let Some(test) = &mut self.test {
            let mut state = lock_unpoisoned(&test.shared.state);
            let snapshot = Arc::make_mut(&mut state.snapshot);
            snapshot.phase = SupervisorPhase::Starting;
            snapshot.message = "Starting…".to_owned();
            snapshot.source = Some(launch.source);
            state.revision = state.revision.wrapping_add(1).max(1);
            return Ok(());
        }
        let control = Arc::new(ControlQueue::new()?);
        let shared = SupervisorShared::new_starting(Arc::clone(&self.wake), launch.source);
        let initial_snapshot = shared.snapshot();
        let initial_revision = shared.revision();
        let runner_shared = Arc::clone(&shared);
        let runner_control = Arc::clone(&control);
        let runner_wake = Arc::clone(&self.wake);
        let thread_result = thread::Builder::new()
            .name("rune-capture-supervisor".to_owned())
            .spawn(move || run_supervisor(runner_shared, runner_control, runner_wake, launch));
        if let Err(source_error) = thread_result {
            let fault = SupervisorError::Thread {
                source: source_error,
            };
            let message = fault.to_string();
            shared.fail_start_text(None, message);
            return Err(fault);
        }
        self.last_snapshot = initial_snapshot;
        self.last_revision = initial_revision;
        self.active = Some(SupervisorRuntime { shared, control });
        Ok(())
    }

    pub fn send_command(&mut self, packet: Vec<u8>) -> Result<(), SupervisorError> {
        #[cfg(test)]
        if let Some(test) = &mut self.test {
            test.sent.push(packet);
            return Ok(());
        }
        let Some(runtime) = self.active.as_ref() else {
            return Err(SupervisorError::NotActive);
        };
        let phase = runtime.shared.snapshot().phase;
        if !matches!(phase, SupervisorPhase::Starting | SupervisorPhase::Running) {
            return Err(SupervisorError::NotRunning { phase });
        }
        runtime.control.send(packet)
    }

    pub fn stop_session(&mut self) -> Result<bool, SupervisorError> {
        #[cfg(test)]
        if let Some(test) = &mut self.test {
            return Ok(test.shared.request_stop("Stopping…"));
        }
        let Some(runtime) = self.active.as_ref() else {
            return Ok(false);
        };
        Ok(runtime.shared.request_stop("Stopping…"))
    }

    pub fn take_replay_events(&mut self) -> Vec<ReplaySupervisorEvent> {
        match self.shared() {
            Some(shared) => shared.take_replay_events(),
            None => Vec::new(),
        }
    }

    pub fn take_replay_frontend_events(&mut self) -> Vec<ReplayFrontendEvent> {
        match self.shared() {
            Some(shared) => shared.take_replay_frontend_events(),
            None => Vec::new(),
        }
    }

    pub fn take_replay_lvdt_events(&mut self) -> Vec<ReplayLvdtBatch> {
        match self.shared() {
            Some(shared) => shared.take_replay_lvdt_events(),
            None => Vec::new(),
        }
    }

    #[cfg(test)]
    pub(super) fn test_push_replay_lvdt_batch(&mut self, batch: ReplayLvdtBatch) {
        if let Some(shared) = self.shared() {
            shared.accept_message(SupervisorMessage::ReplayLvdt(batch));
        }
    }

    #[cfg(test)]
    pub(super) fn test_handle(wake: Arc<WakeNotify>) -> Self {
        let shared = SupervisorShared::new_idle(Arc::clone(&wake));
        let idle = shared.snapshot();
        let revision = shared.revision();
        Self {
            wake,
            active: None,
            last_snapshot: idle,
            last_revision: revision,
            test: Some(TestSupervisor {
                shared,
                sent: Vec::new(),
            }),
        }
    }

    #[cfg(test)]
    pub(super) fn test_push_snapshot(&mut self, snapshot: SupervisorSnapshot) {
        if let Some(test) = &mut self.test {
            let mut state = lock_unpoisoned(&test.shared.state);
            state.snapshot = Arc::new(snapshot);
            state.revision = state.revision.wrapping_add(1).max(1);
        }
    }

    #[cfg(test)]
    pub(super) fn test_push_replay_event(&mut self, event: ReplaySupervisorEvent) {
        if let Some(test) = &self.test {
            let mut state = lock_unpoisoned(&test.shared.state);
            push_replay_event_locked(&mut state, event);
        }
    }

    #[cfg(test)]
    pub(super) fn test_take_sent(&mut self) -> Vec<Vec<u8>> {
        match &mut self.test {
            Some(test) => std::mem::take(&mut test.sent),
            None => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ReplayClipProgress, ReplayOutcome, ReplaySupervisorEventKind, SupervisorLaunch,
        SupervisorMessage, SupervisorPhase, SupervisorShared, capture_worker_arguments,
        decode_supervisor_packet, default_worker_program, replay_worker_arguments,
    };
    use app_service_core::SessionLifecycle;
    use capture_protocol_core::wire;
    use capture_protocol_core::{
        AcquisitionDiagnostics, DerivedMcapDiagnostics, Diagnostics, PiezoDiagnostics,
        PreviewDiagnostics, RawEvidenceDiagnostics, RecordingDiagnostics, ReplayLvdtBatch,
        ReplayLvdtStatus, VisualizationDiagnostics,
    };
    use native_stream_types::{LvdtChannel, LvdtReplaySample};
    use std::path::Path;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use crate::rune_app::bridge::wake::{WakeNotify, lock_unpoisoned, wait_timeout_unpoisoned};

    fn diagnostics(generation: u64, sequence: u64, phase: wire::RecordingPhase) -> Diagnostics {
        Diagnostics {
            acquisition: AcquisitionDiagnostics::default(),
            recording: RecordingDiagnostics {
                phase: Some(phase),
                path: None,
                bytes_written: None,
                events_written: None,
                triggers_written: None,
                queue_bytes: None,
                finalized: phase == wire::RecordingPhase::Completed,
                error: None,
                error_category: None,
                outcome: wire::RecordingOutcome::Unknown,
                raw_evidence: RawEvidenceDiagnostics::default(),
                derived_mcap: DerivedMcapDiagnostics::default(),
            },
            preview: PreviewDiagnostics {
                sequence: Some(sequence),
                fps: None,
                accumulation_ms: None,
                paused: false,
                skipped_batches: None,
                processing_ms: None,
                display_adjustment: None,
            },
            visualization: VisualizationDiagnostics {
                phase: Some(wire::VisualizationPhase::Disabled),
                sampled_events: None,
                skipped_batches: None,
                queue_bytes: None,
                error: None,
            },
            piezo: PiezoDiagnostics::default(),
            session_generation: generation,
            diagnostic_sequence: sequence,
        }
    }

    fn wait_terminal(shared: &SupervisorShared, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = lock_unpoisoned(&shared.state);
        while !state.snapshot.phase.is_terminal() && !state.worker_done {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            state = wait_timeout_unpoisoned(
                &shared.condvar,
                state,
                deadline.saturating_duration_since(now),
            );
        }
        true
    }

    #[test]
    fn phase_lifecycle_mapping_is_exhaustive_and_terminal_for_errors() {
        assert_eq!(
            SupervisorPhase::Idle.lifecycle(),
            SessionLifecycle::Detached
        );
        assert_eq!(
            SupervisorPhase::Starting.lifecycle(),
            SessionLifecycle::Starting
        );
        assert_eq!(
            SupervisorPhase::Running.lifecycle(),
            SessionLifecycle::Running
        );
        assert_eq!(
            SupervisorPhase::Stopping.lifecycle(),
            SessionLifecycle::Stopping
        );
        assert_eq!(
            SupervisorPhase::Completed.lifecycle(),
            SessionLifecycle::Completed
        );
        assert_eq!(SupervisorPhase::Error.lifecycle(), SessionLifecycle::Failed);
        assert!(SupervisorPhase::Error.is_terminal());
        assert!(SupervisorPhase::Running.is_active());
        assert!(!SupervisorPhase::Completed.is_active());
    }

    #[test]
    fn diagnostics_acceptance_is_generation_and_sequence_fenced() {
        let shared = SupervisorShared::new_idle(Arc::new(WakeNotify::new()));
        assert!(
            shared.accept_message(SupervisorMessage::Diagnostics(Box::new(diagnostics(
                7,
                1,
                wire::RecordingPhase::Idle
            ))))
        );
        let snapshot = shared.snapshot();
        assert_eq!(snapshot.session_generation, 7);
        assert_eq!(snapshot.phase, SupervisorPhase::Running);
        assert_eq!(snapshot.diagnostic_sequence(), Some(1));
        assert!(
            !shared.accept_message(SupervisorMessage::Diagnostics(Box::new(diagnostics(
                7,
                1,
                wire::RecordingPhase::Idle
            ))))
        );
        assert!(
            !shared.accept_message(SupervisorMessage::Diagnostics(Box::new(diagnostics(
                6,
                9,
                wire::RecordingPhase::Idle
            ))))
        );
        assert!(
            shared.accept_message(SupervisorMessage::Diagnostics(Box::new(diagnostics(
                7,
                2,
                wire::RecordingPhase::Recording
            ))))
        );
        assert_eq!(shared.snapshot().diagnostic_sequence(), Some(2));
        assert_eq!(
            shared.snapshot().recording_phase(),
            Some(wire::RecordingPhase::Recording)
        );
    }

    #[test]
    fn terminal_recording_failure_cannot_be_replaced_by_stale_success() {
        let shared = SupervisorShared::new_idle(Arc::new(WakeNotify::new()));
        let mut failed = diagnostics(4, 3, wire::RecordingPhase::Failed);
        failed.recording.outcome = wire::RecordingOutcome::FailedIncomplete;
        assert!(shared.accept_message(SupervisorMessage::Diagnostics(Box::new(failed))));
        assert!(
            !shared.accept_message(SupervisorMessage::Diagnostics(Box::new(diagnostics(
                4,
                4,
                wire::RecordingPhase::Recording
            ))))
        );
        assert!(
            shared.accept_message(SupervisorMessage::Diagnostics(Box::new(diagnostics(
                5,
                1,
                wire::RecordingPhase::Idle
            ))))
        );
    }

    #[test]
    fn replay_events_are_bounded_and_ordered() {
        let shared = SupervisorShared::new_idle(Arc::new(WakeNotify::new()));
        for request_id in 1..=(super::MAX_REPLAY_EVENTS as u64 + 2) {
            assert!(shared.accept_message(SupervisorMessage::ReplayProgress {
                generation: 1,
                request_id,
                progress: ReplayClipProgress {
                    input_events: 10,
                    input_triggers: 0,
                    selected_events: 1,
                    selected_triggers: 0,
                    decoded_sensor_bytes: 1,
                    output_payload_bytes: 1,
                },
            }));
        }
        assert!(shared.accept_message(SupervisorMessage::ReplayResult {
            generation: 1,
            request_id: 200,
            outcome: ReplayOutcome::Exported,
            message: String::new(),
        }));
        let events = shared.take_replay_events();
        assert_eq!(events.len(), super::MAX_REPLAY_EVENTS);
        assert!(matches!(
            events.last(),
            Some(event)
                if event.request_id == 200
                    && matches!(
                        &event.kind,
                        ReplaySupervisorEventKind::Result {
                            outcome: ReplayOutcome::Exported,
                            ..
                        }
                    )
        ));
        assert_eq!(shared.snapshot().replay_events_dropped, 3);
        assert!(shared.take_replay_events().is_empty());
    }

    fn replay_lvdt_batch(
        generation: u64,
        sequence: u64,
        reset: bool,
        samples: usize,
    ) -> ReplayLvdtBatch {
        ReplayLvdtBatch {
            generation,
            sequence,
            reset,
            status: ReplayLvdtStatus::Aligned,
            channel: Some(LvdtChannel::Three),
            samples: (0..samples)
                .map(|index| LvdtReplaySample {
                    sensor_time_us: index as u64,
                    voltage_v: 0.1,
                })
                .collect(),
        }
    }

    #[test]
    fn replay_lvdt_packets_decode_and_queues_are_bounded() -> Result<(), String> {
        let batch = replay_lvdt_batch(4, 9, true, 2);
        let packet = capture_protocol_core::encode_replay_lvdt_batch(&batch)
            .map_err(|error| error.to_string())?;
        let mut sequence = 0;
        let message =
            decode_supervisor_packet(&packet, &mut sequence).map_err(|error| error.to_string())?;
        assert!(matches!(message, SupervisorMessage::ReplayLvdt(ref decoded) if decoded == &batch));
        let shared = SupervisorShared::new_idle(Arc::new(WakeNotify::new()));
        for index in 0..=(super::MAX_REPLAY_LVDT_BATCHES as u64 + 1) {
            assert!(
                shared.accept_message(SupervisorMessage::ReplayLvdt(replay_lvdt_batch(
                    4,
                    10 + index,
                    false,
                    1
                )))
            );
        }
        let events = shared.take_replay_lvdt_events();
        assert_eq!(events.len(), super::MAX_REPLAY_LVDT_BATCHES);
        assert_eq!(shared.snapshot().replay_lvdt_dropped_batches, 2);
        assert!(shared.take_replay_lvdt_events().is_empty());
        let large = replay_lvdt_batch(4, 100, true, 1);
        assert!(shared.accept_message(SupervisorMessage::ReplayLvdt(large)));
        let remaining = shared.take_replay_lvdt_events();
        assert_eq!(remaining.len(), 1);

        let sample_shared = SupervisorShared::new_idle(Arc::new(WakeNotify::new()));
        let samples_per_batch = super::MAX_REPLAY_LVDT_QUEUED_SAMPLES / 3;
        for index in 0..4_u64 {
            assert!(sample_shared.accept_message(SupervisorMessage::ReplayLvdt(
                replay_lvdt_batch(5, index, false, samples_per_batch)
            )));
        }
        let queued = sample_shared.take_replay_lvdt_events();
        assert_eq!(queued.len(), 3);
        assert_eq!(sample_shared.snapshot().replay_lvdt_dropped_batches, 1);
        Ok(())
    }

    #[test]
    fn finished_and_stop_produce_terminal_completion_reasons() {
        let shared = SupervisorShared::new_starting(
            Arc::new(WakeNotify::new()),
            capture_protocol_core::Source::Camera,
        );
        shared.mark_spawned(123);
        assert_eq!(shared.snapshot().phase, SupervisorPhase::Running);
        assert!(shared.request_stop("Stopping…"));
        assert_eq!(shared.snapshot().phase, SupervisorPhase::Stopping);
        assert!(shared.accept_message(SupervisorMessage::Finished {
            total_events: 42,
            elapsed_seconds: 1.5,
            error: None,
        }));
        let snapshot = shared.snapshot();
        assert_eq!(snapshot.phase, SupervisorPhase::Completed);
        assert_eq!(
            snapshot.completion_reason,
            Some(super::CompletionReason::OperatorStop)
        );
        assert_eq!(snapshot.total_events, 42);
    }

    #[test]
    fn spawn_failure_is_latched_as_typed_error_snapshot() -> Result<(), String> {
        let wake = Arc::new(WakeNotify::new());
        let mut controller = super::SupervisorController::new(wake);
        assert!(matches!(
            controller.start_session(SupervisorLaunch {
                program: std::path::PathBuf::new(),
                args: Vec::new(),
                source: capture_protocol_core::Source::Camera,
            }),
            Err(super::SupervisorError::EmptyProgram)
        ));
        controller
            .start_session(SupervisorLaunch {
                program: std::path::PathBuf::from("/definitely/missing/capture_native_probe"),
                args: Vec::new(),
                source: capture_protocol_core::Source::Camera,
            })
            .map_err(|error| error.to_string())?;
        let shared = controller.shared().ok_or("missing active supervisor")?;
        assert!(wait_terminal(&shared, Duration::from_secs(2)));
        let snapshot = shared.snapshot();
        assert_eq!(snapshot.phase, SupervisorPhase::Error);
        assert_eq!(
            snapshot.completion_reason,
            Some(super::CompletionReason::Failed)
        );
        assert!(snapshot.message.contains("capture worker"));
        assert!(!snapshot.session_errors.is_empty());
        assert!(matches!(
            controller.send_command(vec![1, 2, 3]),
            Err(super::SupervisorError::NotRunning { .. })
        ));
        Ok(())
    }

    #[test]
    fn launch_argument_builders_match_worker_cli_shapes() -> Result<(), String> {
        let camera = capture_worker_arguments(capture_protocol_core::Source::Camera, 50, 120)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            camera,
            vec!["camera", "--accumulation-ms", "50", "--preview-fps", "120"]
        );
        let synthetic = capture_worker_arguments(capture_protocol_core::Source::Synthetic, 25, 60)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            synthetic,
            vec![
                "synthetic",
                "--accumulation-ms",
                "25",
                "--preview-fps",
                "60"
            ]
        );
        let replay = replay_worker_arguments(
            Path::new("/tmp/source.mcap"),
            50,
            120,
            Some(10),
            Some(20),
            true,
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(
            replay,
            vec![
                "replay",
                "--input",
                "/tmp/source.mcap",
                "--accumulation-ms",
                "50",
                "--preview-fps",
                "120",
                "--playback-start-us",
                "10",
                "--playback-end-us-exclusive",
                "20",
                "--playback-loop",
            ]
        );
        assert!(capture_worker_arguments(capture_protocol_core::Source::Replay, 50, 120).is_err());
        assert!(
            default_worker_program(capture_protocol_core::Source::Camera)
                .to_string_lossy()
                .ends_with("capture_native")
        );
        assert!(
            default_worker_program(capture_protocol_core::Source::Replay)
                .to_string_lossy()
                .ends_with("capture_replay")
        );
        Ok(())
    }
}
