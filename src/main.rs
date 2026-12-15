#![recursion_limit = "256"]
use gpui::prelude::FluentBuilder;
use gpui::*;
mod agent_bridge;
mod app_info;
mod app_menu;
mod backend_paths;
mod camera_discovery;
mod capture_protocol;
mod command_palette;
mod command_state;
mod context_text_input;
mod design_controls;
mod device_controls_ui;
mod display_capabilities;
mod event_view;
mod gpui_task;
mod inline_name_edit;
mod mcp_server;
mod native_event_job;
mod native_termination;
mod native_usb;
mod output_folder;
mod piezo_graph;
mod playback_shortcuts;
mod preview_texture;
mod process_supervisor;
mod recording_context_ui;
mod recording_policy;
mod recording_presentation;
mod recording_provenance;
mod replay_analysis_ui;
pub(crate) mod replay_analysis_wire;
mod replay_selection;
mod rerun_link;
mod runtime_probe;
mod selection;
mod session_diagnostics;
mod settings;
mod shell_layout;
mod telemetry_ui;
mod ui_design;
mod unix_lifecycle;
mod voice_commands;
use capture_protocol::Source;
use context_text_input::{ContextTextInput, ContextTextInputEvent};
use inline_name_edit::{InlineNameEditState, InlineNameSession, InlineNameTarget};
use native_termination::{
    ShutdownAction, ShutdownCleanup, ShutdownCoordinator, ShutdownIntent, ShutdownSettlement,
    ShutdownStart,
};
use process_supervisor::{
    CalibratedRecordingAdvance, CalibratedRecordingCancellationReason, CalibratedRecordingStage,
    CompletionReason, HotPixelMaskSelection, Launch, Phase, RecordingPreparationContext,
    RecordingPreparationPlan, RecordingPreparationSnapshot, Snapshot, SnapshotSubscription,
    Supervisor,
};
use recording_presentation::RecordingPresentation;
use settings::CentreView;
use shell_layout::{LayoutState, RailSide};
use std::{
    future::{Future, poll_fn},
    path::{Path, PathBuf},
    task::Poll,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[cfg(test)]
pub(crate) fn test_child_binary() -> PathBuf {
    let current = std::env::current_exe().expect("current test executable");
    current
        .ancestors()
        .filter_map(|directory| {
            let candidate = directory.join("test_child");
            candidate.is_file().then_some(candidate)
        })
        .next()
        .unwrap_or_else(|| {
            panic!(
                "test_child binary missing above {}. Run through just rust-test.",
                current.display()
            )
        })
}

#[cfg(test)]
pub(crate) fn install_test_child(path: &Path) {
    use std::os::unix::fs::PermissionsExt;

    std::fs::copy(test_child_binary(), path).expect("copy test child");
    let mut permissions = std::fs::metadata(path)
        .expect("stat test child")
        .permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(path, permissions).expect("make test child executable");
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StartupWindowState {
    Opening,
    Open(WindowHandle<CaptureWindow>),
    Closed,
    Quitting,
}

impl StartupWindowState {
    fn open_handle(self) -> Option<WindowHandle<CaptureWindow>> {
        match self {
            Self::Open(handle) => Some(handle),
            Self::Opening | Self::Closed | Self::Quitting => None,
        }
    }

    fn finish_opening(&mut self, handle: WindowHandle<CaptureWindow>) -> bool {
        match self {
            Self::Opening => {
                *self = Self::Open(handle);
                true
            }
            Self::Open(_) | Self::Closed | Self::Quitting => false,
        }
    }

    fn mark_closed(&mut self, closed_id: gpui::WindowId) -> bool {
        match *self {
            Self::Open(handle) if handle.window_id() == closed_id => {
                *self = Self::Closed;
                true
            }
            Self::Opening | Self::Open(_) | Self::Closed | Self::Quitting => false,
        }
    }

    fn request_quit(&mut self) -> Option<WindowHandle<CaptureWindow>> {
        match *self {
            Self::Open(handle) => Some(handle),
            Self::Opening | Self::Closed | Self::Quitting => {
                *self = Self::Quitting;
                None
            }
        }
    }

    fn mark_quitting(&mut self) {
        *self = Self::Quitting;
    }

    fn is_quitting(self) -> bool {
        matches!(self, Self::Quitting)
    }
}

type LayoutRecord = (&'static str, Bounds<Pixels>);
type LayoutRecords = Vec<LayoutRecord>;

#[derive(Clone, Default)]
struct LayoutObservations(std::rc::Rc<std::cell::RefCell<LayoutRecords>>);

#[derive(Clone, Debug)]
enum PendingLaunch {
    Replay(replay_selection::ReplayRequest),
    Source(Source),
    ConnectCamera,
}

enum VoiceListenerLifecycle {
    Stopped {
        next_generation: u64,
    },
    Running {
        generation: u64,
        stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
        child_pid: std::sync::Arc<std::sync::Mutex<Option<u32>>>,
        handle: std::thread::JoinHandle<()>,
    },
    Stopping {
        generation: u64,
        stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
        child_pid: std::sync::Arc<std::sync::Mutex<Option<u32>>>,
        handle: std::thread::JoinHandle<()>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VoiceListenerTrigger {
    Explicit,
    Reconcile,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum AutoCalibrationLifecycle {
    #[default]
    Idle,
    Requested {
        started_session_generation: u64,
    },
    Settled {
        session_generation: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AutoCalibrationEvent {
    SessionReset,
    RequestStarted { session_generation: u64 },
    StartRejected { session_generation: u64 },
    AlreadyCurrent { session_generation: u64 },
    Settled { session_generation: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AutoCalibrationTransitionError {
    InvalidSessionGeneration,
    AlreadyRequested,
    AlreadySettled,
    NotRequested,
}

impl AutoCalibrationLifecycle {
    fn transition(
        &mut self,
        event: AutoCalibrationEvent,
    ) -> Result<(), AutoCalibrationTransitionError> {
        match event {
            AutoCalibrationEvent::SessionReset => {
                *self = Self::Idle;
                Ok(())
            }
            AutoCalibrationEvent::RequestStarted { session_generation } => {
                if session_generation == 0 {
                    return Err(AutoCalibrationTransitionError::InvalidSessionGeneration);
                }
                match *self {
                    Self::Idle => {
                        *self = Self::Requested {
                            started_session_generation: session_generation,
                        };
                        Ok(())
                    }
                    Self::Requested { .. } => Err(AutoCalibrationTransitionError::AlreadyRequested),
                    Self::Settled { .. } => Err(AutoCalibrationTransitionError::AlreadySettled),
                }
            }
            AutoCalibrationEvent::StartRejected { session_generation }
            | AutoCalibrationEvent::AlreadyCurrent { session_generation } => {
                if session_generation == 0 {
                    return Err(AutoCalibrationTransitionError::InvalidSessionGeneration);
                }
                match *self {
                    Self::Idle => {
                        *self = Self::Settled { session_generation };
                        Ok(())
                    }
                    Self::Requested { .. } => Err(AutoCalibrationTransitionError::AlreadyRequested),
                    Self::Settled { .. } => Err(AutoCalibrationTransitionError::AlreadySettled),
                }
            }
            AutoCalibrationEvent::Settled { session_generation } => {
                if session_generation == 0 {
                    return Err(AutoCalibrationTransitionError::InvalidSessionGeneration);
                }
                match *self {
                    Self::Requested {
                        started_session_generation,
                    } => {
                        *self = Self::Settled {
                            session_generation: session_generation.max(started_session_generation),
                        };
                        Ok(())
                    }
                    Self::Idle | Self::Settled { .. } => {
                        Err(AutoCalibrationTransitionError::NotRequested)
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BenchSectionToggle {
    MasterAutoSetup,
    CameraConnect,
    HotPixelCalibration,
    Wavegen,
    Scope,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecordingAlertSource {
    Command,
    Preparation,
    Calibration,
    Bench,
}

fn instrument_setup_token(state: &native_instruments::InstrumentSetupState) -> String {
    match state {
        native_instruments::InstrumentSetupState::Idle => "idle".to_owned(),
        native_instruments::InstrumentSetupState::Staged { .. } => "staged (output off)".to_owned(),
        native_instruments::InstrumentSetupState::Armed { .. } => "armed (output on)".to_owned(),
        native_instruments::InstrumentSetupState::Unreachable => "not found on USB".to_owned(),
        native_instruments::InstrumentSetupState::Failed { message } => {
            format!("failed: {message}")
        }
    }
}

fn scope_setup_token(state: &native_instruments::InstrumentSetupState) -> String {
    match state {
        native_instruments::InstrumentSetupState::Idle => "idle".to_owned(),
        native_instruments::InstrumentSetupState::Staged { .. }
        | native_instruments::InstrumentSetupState::Armed { .. } => "verified".to_owned(),
        native_instruments::InstrumentSetupState::Unreachable => "not found on USB".to_owned(),
        native_instruments::InstrumentSetupState::Failed { message } => {
            format!("failed: {message}")
        }
    }
}

fn bench_display_token(state: &native_instruments::InstrumentDisplayState) -> String {
    match state {
        native_instruments::InstrumentDisplayState::Unknown => "unknown".to_owned(),
        native_instruments::InstrumentDisplayState::Unreachable => "not found on USB".to_owned(),
        native_instruments::InstrumentDisplayState::Failed { message } => {
            format!("failed: {message}")
        }
        native_instruments::InstrumentDisplayState::DarkConfirmed => "dark confirmed".to_owned(),
        native_instruments::InstrumentDisplayState::BlankedConfirmed => {
            "blanked confirmed".to_owned()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum BenchInstrumentIssue {
    NotFound,
    Failed(String),
}

fn bench_starting_message(message: &str) -> bool {
    message
        .trim()
        .eq_ignore_ascii_case("bench instruments are starting")
}

fn display_issue(
    state: &native_instruments::InstrumentDisplayState,
) -> Option<BenchInstrumentIssue> {
    match state {
        native_instruments::InstrumentDisplayState::Unreachable => {
            Some(BenchInstrumentIssue::NotFound)
        }
        native_instruments::InstrumentDisplayState::Failed { message }
            if !bench_starting_message(message) =>
        {
            Some(BenchInstrumentIssue::Failed(message.clone()))
        }
        native_instruments::InstrumentDisplayState::Failed { .. }
        | native_instruments::InstrumentDisplayState::Unknown
        | native_instruments::InstrumentDisplayState::DarkConfirmed
        | native_instruments::InstrumentDisplayState::BlankedConfirmed => None,
    }
}

fn setup_issue(state: &native_instruments::InstrumentSetupState) -> Option<BenchInstrumentIssue> {
    match state {
        native_instruments::InstrumentSetupState::Unreachable => {
            Some(BenchInstrumentIssue::NotFound)
        }
        native_instruments::InstrumentSetupState::Failed { message }
            if !bench_starting_message(message) =>
        {
            Some(BenchInstrumentIssue::Failed(message.clone()))
        }
        native_instruments::InstrumentSetupState::Failed { .. }
        | native_instruments::InstrumentSetupState::Idle
        | native_instruments::InstrumentSetupState::Staged { .. }
        | native_instruments::InstrumentSetupState::Armed { .. } => None,
    }
}

fn merge_bench_issue(
    current: &mut Option<BenchInstrumentIssue>,
    next: Option<BenchInstrumentIssue>,
) {
    match next {
        Some(BenchInstrumentIssue::Failed(message)) => {
            if !matches!(current, Some(BenchInstrumentIssue::Failed(_))) {
                *current = Some(BenchInstrumentIssue::Failed(message));
            }
        }
        Some(BenchInstrumentIssue::NotFound) => {
            if current.is_none() {
                *current = Some(BenchInstrumentIssue::NotFound);
            }
        }
        None => {}
    }
}

fn ensure_sentence_period(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        String::new()
    } else if trimmed.ends_with(['.', '!', '?']) {
        trimmed.to_owned()
    } else {
        format!("{trimmed}.")
    }
}

fn command_problem_alert(problem: &command_state::CommandProblem) -> design_controls::AlertState {
    use command_state::{NoticeSeverity, NoticeTopic};
    let tone = match problem.severity {
        NoticeSeverity::Warning => design_controls::AlertTone::Warning,
        NoticeSeverity::Failure => design_controls::AlertTone::Danger,
        NoticeSeverity::Progress => design_controls::AlertTone::Warning,
    };
    let title = match (problem.severity, problem.topic) {
        (NoticeSeverity::Failure, NoticeTopic::Preview) => "Preview command failed",
        (NoticeSeverity::Warning, NoticeTopic::Preview) => "Preview needs attention",
        (NoticeSeverity::Failure, NoticeTopic::Recording) => "Recording problem",
        (NoticeSeverity::Warning, NoticeTopic::Recording) => "Recording needs attention",
        (NoticeSeverity::Failure, NoticeTopic::Rerun) => "Rerun problem",
        (NoticeSeverity::Warning, NoticeTopic::Rerun) => "Rerun needs attention",
        (NoticeSeverity::Failure, NoticeTopic::Session) => "Command failed",
        (NoticeSeverity::Warning, NoticeTopic::Session) => "Session needs attention",
        (NoticeSeverity::Progress, _) => "Status",
    };
    let message = ensure_sentence_period(&normalize_sentence_joins(problem.message.trim()));
    design_controls::AlertState::new(tone, title, message)
}

fn recording_preparation_alert(
    snapshot: &RecordingPreparationSnapshot,
) -> Option<design_controls::AlertState> {
    match snapshot {
        RecordingPreparationSnapshot::Failed { message, .. } => {
            Some(design_controls::AlertState::danger(
                "Recording preparation failed",
                ensure_sentence_period(message),
            ))
        }
        RecordingPreparationSnapshot::Cancelled { message, .. } => {
            Some(design_controls::AlertState::warning(
                "Recording preparation cancelled",
                ensure_sentence_period(message),
            ))
        }
        RecordingPreparationSnapshot::Idle
        | RecordingPreparationSnapshot::CalibratingHotPixels { .. }
        | RecordingPreparationSnapshot::DarkeningDisplays { .. }
        | RecordingPreparationSnapshot::ArmingBench { .. } => None,
    }
}

fn bench_instrument_alert(
    targets: native_instruments::BenchInstrumentTargets,
    darken_displays: bool,
    bench: &native_instruments::BenchInstrumentsUpdate,
) -> Option<design_controls::AlertState> {
    if !darken_displays && targets.is_empty() {
        return None;
    }
    let mut wavegen = None;
    let mut scope = None;
    if darken_displays {
        merge_bench_issue(&mut wavegen, display_issue(&bench.wavegen_display));
        merge_bench_issue(&mut scope, display_issue(&bench.scope_display));
    }
    if targets.includes_wavegen() {
        merge_bench_issue(&mut wavegen, setup_issue(&bench.wavegen_setup));
    }
    if targets.includes_scope() {
        merge_bench_issue(&mut scope, setup_issue(&bench.scope_setup));
    }
    if wavegen.is_none() && scope.is_none() {
        return None;
    }
    let mut failed_messages = Vec::new();
    let mut missing_names = Vec::new();
    for (name, issue) in [("Wavegen 33521A", &wavegen), ("Scope DSO-X 2024A", &scope)] {
        match issue {
            Some(BenchInstrumentIssue::Failed(message)) => {
                failed_messages.push(format!("{name}: {}", ensure_sentence_period(message)));
            }
            Some(BenchInstrumentIssue::NotFound) => missing_names.push(name),
            None => {}
        }
    }
    let failed_count = failed_messages.len();
    let missing_count = missing_names.len();
    let mut message_parts = failed_messages;
    if missing_count > 0 {
        let subject = match missing_names.as_slice() {
            [single] => (*single).to_owned(),
            [first, second] => format!("{first} and {second}"),
            _ => String::new(),
        };
        message_parts.push(format!("{subject} not found on USB."));
    }
    let tone = if failed_count > 0 {
        design_controls::AlertTone::Danger
    } else {
        design_controls::AlertTone::Warning
    };
    let title = match (failed_count, missing_count) {
        (2, _) => "Bench instruments failed",
        (1, 1) => "Bench instruments need attention",
        (1, 0) => "Bench instrument failed",
        (0, 2) => "Bench instruments not found",
        (0, 1) => "Bench instrument not found",
        _ => "Bench instruments need attention",
    };
    let detail = match (failed_count > 0, missing_count > 0) {
        (true, true) => "Check the USB hub connection and bench setup error, then recheck.",
        (true, false) => "Review the bench setup error, then recheck.",
        (false, true) => "Check the USB hub connection, then recheck.",
        (false, false) => "",
    };
    Some(design_controls::AlertState::new(tone, title, message_parts.join(" ")).with_detail(detail))
}

struct RecordingPreparationDeadline {
    target: Instant,
    _task: Task<()>,
}

struct CaptureWindow {
    status: String,
    focus_handle: FocusHandle,
    device: String,
    device_available: bool,
    preferences: std::sync::Arc<std::sync::Mutex<settings::Settings>>,
    preferences_path: PathBuf,
    settings_load_warning: Option<String>,
    settings_recovery_path: Option<PathBuf>,
    settings_handle: gpui_task::WindowSlot<SettingsShell>,
    settings_subscription: Option<Subscription>,
    camera_controls_handle: gpui_task::WindowSlot<device_controls_ui::DeviceControlsWindow>,
    recording_context_handle: gpui_task::WindowSlot<recording_context_ui::RecordingContextWindow>,
    provenance: ProvenanceWindowState,
    supervisor: Supervisor,
    _snapshot_subscription: SnapshotSubscription,
    _snapshot_task: Task<()>,
    close_state: std::rc::Rc<std::cell::RefCell<ShutdownCoordinator>>,
    source: Source,
    replay_analysis: Entity<replay_analysis_ui::ReplayAnalysisPanel>,
    telemetry: Entity<telemetry_ui::TelemetryPanel>,
    selected_source: Source,
    replay_selection_generation: u64,
    command_state: command_state::CommandState,
    frozen_frame: Option<std::sync::Arc<process_supervisor::PreviewFrame>>,
    show_event_view: bool,
    preview_focus_mode: bool,
    centre_view: CentreView,
    show_telemetry_details: bool,
    show_session_details: bool,
    show_error_details: bool,
    error_details_focus_handle: FocusHandle,
    error_retry_focus_handle: FocusHandle,
    connection_focus_handle: FocusHandle,
    camera_discovery: camera_discovery::CameraDiscovery,
    camera_discovery_task: Option<Task<()>>,
    camera_usb_event_pending: bool,
    calibrated_recording_deadline: Option<Task<()>>,
    calibrated_recording_deadline_generation: Option<u64>,
    recording_preparation_deadline: Option<RecordingPreparationDeadline>,
    auto_calibration: AutoCalibrationLifecycle,
    idle_sleep_guard: Option<ActivityGuard>,
    idle_sleep_task: Option<Task<()>>,
    layout_observations: Option<LayoutObservations>,
    layout_state: LayoutState,
    pending_recording_path: Option<PathBuf>,
    inline_name_edit: InlineNameEditState<InlineNameSession>,
    recording_clock: recording_presentation::RecordingClock,
    full_screen: bool,
    output_path: PathBuf,
    replay_selection: replay_selection::ReplaySelection,
    replay_completion_handled: bool,
    pending_launch: Option<PendingLaunch>,
    paint_evidence: std::rc::Rc<std::cell::Cell<(u64, u64, u64)>>,
    preview_textures: std::rc::Rc<std::cell::RefCell<preview_texture::PreviewTextureKeeper>>,
    preview_errors: std::rc::Rc<std::cell::RefCell<PreviewRendererErrors>>,
    preview_view: std::rc::Rc<std::cell::RefCell<PreviewView>>,
    preview_focus_handle: FocusHandle,
    piezo_focus_handle: FocusHandle,
    piezo_view: std::rc::Rc<std::cell::RefCell<PiezoViewState>>,
    command_palette: Option<command_palette::CommandPaletteState>,
    command_palette_focus: FocusHandle,
    pending_settings_highlight: Option<(&'static str, &'static str)>,
    agent_bridge: Option<agent_bridge::AgentBridge>,
    bridge_command_queue: agent_bridge::BridgeCommandQueue,
    voice_listener: VoiceListenerLifecycle,
    voice_listener_status: std::sync::Arc<std::sync::Mutex<voice_commands::VoiceListenerStatus>>,
    voice_window_gate: voice_commands::VoiceWindowGate,
    _subscriptions: Vec<Subscription>,
}

const PIEZO_PLOT_PAD_PX: f32 = 10.0;

#[derive(Clone, Copy, Debug, PartialEq)]
enum PiezoPointerState {
    Idle { hover_us: Option<u64> },
    Panning { origin_x_px: f32, last_x_px: f32 },
    Selecting { freeze_on_commit: bool },
}

impl PiezoPointerState {
    fn hover_us(&self) -> Option<u64> {
        match self {
            Self::Idle { hover_us } => *hover_us,
            Self::Panning { .. } | Self::Selecting { .. } => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PiezoKeyAction {
    CycleCentreView,
    ExitFocusMode,
    ZoomIn,
    ZoomOut,
    ResetView,
    PanLeft,
    PanRight,
}

impl PiezoKeyAction {
    fn from_keystroke(keystroke: &Keystroke) -> Option<Self> {
        match keystroke.key.as_str() {
            "c" | "C" => Some(Self::CycleCentreView),
            "escape" => Some(Self::ExitFocusMode),
            "+" | "=" => Some(Self::ZoomIn),
            "-" | "_" => Some(Self::ZoomOut),
            "0" => Some(Self::ResetView),
            "left" => Some(Self::PanLeft),
            "right" => Some(Self::PanRight),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreviewKeyAction {
    ExitFocusMode,
    TogglePreview,
    ZoomIn,
    ZoomOut,
    FitView,
    CycleCentreView,
    PanLeft,
    PanRight,
    PanUp,
    PanDown,
}

impl PreviewKeyAction {
    fn from_keystroke(keystroke: &Keystroke) -> Option<Self> {
        match keystroke.key.as_str() {
            "escape" => Some(Self::ExitFocusMode),
            "space" => Some(Self::TogglePreview),
            "+" | "=" => Some(Self::ZoomIn),
            "-" | "_" => Some(Self::ZoomOut),
            "0" => Some(Self::FitView),
            "c" | "C" => Some(Self::CycleCentreView),
            "left" => Some(Self::PanLeft),
            "right" => Some(Self::PanRight),
            "up" => Some(Self::PanUp),
            "down" => Some(Self::PanDown),
            _ => None,
        }
    }
}

struct PiezoViewState {
    viewport: piezo_graph::PiezoViewport,
    viewport_before_magnify: Option<piezo_graph::PiezoViewport>,
    bounds: Option<Bounds<Pixels>>,
    frame_start_us: u64,
    frame_end_us: u64,
    pointer: PiezoPointerState,
    selection: selection::SelectionState<u64, (u64, u64)>,
    frozen_frame: Option<std::sync::Arc<piezo_graph::PiezoSignalFrame>>,
    paused_frame: Option<std::sync::Arc<piezo_graph::PiezoSignalFrame>>,
    last_frame: Option<std::sync::Arc<piezo_graph::PiezoSignalFrame>>,
    cached_frame_sequence: u64,
    cached_visible_start_us: u64,
    cached_visible_end_us: u64,
    cached_buckets: Vec<piezo_graph::PiezoBucket>,
    cached_data_min_mv: f32,
    cached_data_max_mv: f32,
}

impl Default for PiezoViewState {
    fn default() -> Self {
        Self {
            viewport: piezo_graph::PiezoViewport::default(),
            viewport_before_magnify: None,
            bounds: None,
            frame_start_us: 0,
            frame_end_us: 0,
            pointer: PiezoPointerState::Idle { hover_us: None },
            selection: selection::SelectionState::Empty,
            frozen_frame: None,
            paused_frame: None,
            last_frame: None,
            cached_frame_sequence: 0,
            cached_visible_start_us: 0,
            cached_visible_end_us: 0,
            cached_buckets: Vec::new(),
            cached_data_min_mv: 0.0,
            cached_data_max_mv: 0.0,
        }
    }
}

impl PiezoViewState {
    fn visible_window(&self) -> (u64, u64) {
        self.viewport
            .visible_window(self.frame_start_us, self.frame_end_us)
    }

    fn time_at_x(&self, x: f32) -> Option<u64> {
        let bounds = self.bounds?;
        let width: f32 = bounds.size.width.into();
        let plot_width = width - 2.0 * PIEZO_PLOT_PAD_PX;
        if plot_width <= 0.0 {
            return None;
        }
        let fraction =
            ((x - f32::from(bounds.origin.x) - PIEZO_PLOT_PAD_PX) / plot_width).clamp(0.0, 1.0);
        let (start, end) = self.visible_window();
        Some(start + (fraction * (end - start) as f32) as u64)
    }

    fn zoom_at_fraction(&mut self, fraction: f32, factor: f32) {
        self.viewport
            .zoom_at(self.frame_start_us, self.frame_end_us, fraction, factor);
    }

    fn pan_pixels(&mut self, dx_px: f32) {
        let Some(bounds) = self.bounds else {
            return;
        };
        let plot_width = f32::from(bounds.size.width) - 2.0 * PIEZO_PLOT_PAD_PX;
        if plot_width <= 0.0 {
            return;
        }
        let (start, end) = self.visible_window();
        let delta_us = -(dx_px / plot_width) * (end - start) as f32;
        self.viewport.pan_by(
            self.frame_start_us,
            self.frame_end_us,
            delta_us.round() as i64,
        );
    }

    fn display_frame(&self) -> Option<std::sync::Arc<piezo_graph::PiezoSignalFrame>> {
        self.frozen_frame
            .clone()
            .or_else(|| self.paused_frame.clone())
            .or_else(|| self.last_frame.clone())
    }

    fn overlay_range(&self) -> Option<(u64, u64)> {
        match self.selection.draft() {
            Some((anchor, current)) => Some(selection::normalized_pair(anchor, current)),
            None => self.selection.committed(),
        }
    }

    fn has_selection_freeze(&self) -> bool {
        self.selection.committed().is_some() || self.frozen_frame.is_some()
    }

    fn begin_pointer(&mut self, x_px: f32, shift: bool) {
        if shift || self.viewport.zoom() <= 1.0 {
            if let Some(time_us) = self.time_at_x(x_px) {
                self.selection.begin(time_us);
                self.pointer = PiezoPointerState::Selecting {
                    freeze_on_commit: shift,
                };
            }
        } else {
            self.pointer = PiezoPointerState::Panning {
                origin_x_px: x_px,
                last_x_px: x_px,
            };
        }
    }

    fn drag_to(&mut self, x_px: f32) {
        match self.pointer {
            PiezoPointerState::Panning {
                origin_x_px,
                last_x_px,
            } => {
                self.pan_pixels(x_px - last_x_px);
                self.pointer = PiezoPointerState::Panning {
                    origin_x_px,
                    last_x_px: x_px,
                };
            }
            PiezoPointerState::Selecting { .. } => {
                if let Some(time_us) = self.time_at_x(x_px) {
                    self.selection.update(time_us);
                }
            }
            PiezoPointerState::Idle { .. } => {}
        }
    }

    fn end_pointer(&mut self, x_px: f32) {
        match self.pointer {
            PiezoPointerState::Selecting { freeze_on_commit } => {
                if let Some(time_us) = self.time_at_x(x_px) {
                    self.selection.update(time_us);
                }
                let was_frozen = self.frozen_frame.is_some()
                    || matches!(
                        self.selection,
                        selection::SelectionState::Draft {
                            previous: Some(_),
                            ..
                        }
                    );
                let committed = self.selection.draft().and_then(|(anchor, current)| {
                    let range = selection::normalized_pair(anchor, current);
                    (range.1.saturating_sub(range.0)
                        >= piezo_graph::PiezoViewport::MIN_SELECTION_US)
                        .then_some(range)
                });
                if let Some(range) = committed {
                    if self.viewport_before_magnify.is_none() {
                        self.viewport_before_magnify = Some(self.viewport);
                    }
                    if freeze_on_commit {
                        self.frozen_frame = self.display_frame();
                        self.viewport.show_range(range.0, range.1);
                    } else {
                        self.frozen_frame = None;
                        self.viewport.zoom_to_span(range.1 - range.0);
                    }
                    self.selection.commit(Some(range));
                } else if was_frozen {
                    self.clear_selection();
                } else {
                    self.selection.commit(None);
                }
                self.pointer = PiezoPointerState::Idle {
                    hover_us: self.time_at_x(x_px),
                };
            }
            PiezoPointerState::Panning { origin_x_px, .. } => {
                if (x_px - origin_x_px).abs() < 4.0 && self.has_selection_freeze() {
                    self.clear_selection();
                }
                self.pointer = PiezoPointerState::Idle {
                    hover_us: self.time_at_x(x_px),
                };
            }
            PiezoPointerState::Idle { .. } => {}
        }
    }

    fn clear_selection(&mut self) {
        self.selection.clear();
        self.frozen_frame = None;
        self.viewport = piezo_graph::PiezoViewport::Live {
            zoom: self.viewport.zoom(),
        };
    }

    fn reset_view(&mut self) {
        self.viewport.reset();
        self.viewport_before_magnify = None;
        self.selection.clear();
        self.frozen_frame = None;
        self.pointer = PiezoPointerState::Idle { hover_us: None };
    }

    fn restore_viewport_before_magnify(&mut self) -> bool {
        match self.viewport_before_magnify.take() {
            Some(viewport) => {
                self.viewport = viewport;
                true
            }
            None => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum PreviewPointerState {
    Idle,
    Panning {
        origin: (f32, f32),
    },
    RoiDraft {
        start: (f32, f32),
        end: (f32, f32),
    },
    MagnifyDraft {
        start: (f32, f32),
        end: (f32, f32),
        freeze_on_commit: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
enum PreviewPointerRelease {
    Idle,
    Panning,
    RoiDraft(Option<replay_analysis_ui::SpatialROIFilter>),
    MagnifyCommitted,
    MagnifyDraftCancelled,
}

#[derive(Clone, Debug)]
struct PreviewView {
    zoom: f32,
    pan: (f32, f32),
    viewport_before_magnify: Option<(f32, (f32, f32))>,
    pointer: PreviewPointerState,
    selection: selection::SelectionState<(f32, f32), replay_analysis_ui::SpatialROIFilter>,
    frozen_frame: Option<std::sync::Arc<process_supervisor::PreviewFrame>>,
    bounds: Option<Bounds<Pixels>>,
    frame_size: Option<(u32, u32)>,
    fit_to_window: bool,
}

impl Default for PreviewView {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            pan: (0.0, 0.0),
            viewport_before_magnify: None,
            pointer: PreviewPointerState::Idle,
            selection: selection::SelectionState::Empty,
            frozen_frame: None,
            bounds: None,
            frame_size: None,
            fit_to_window: true,
        }
    }
}

impl PreviewView {
    fn reset(&mut self) {
        self.zoom = 1.0;
        self.pan = (0.0, 0.0);
        self.viewport_before_magnify = None;
        self.pointer = PreviewPointerState::Idle;
        self.selection.clear();
        self.frozen_frame = None;
    }

    fn clamp(&mut self) {
        self.zoom = self.zoom.clamp(event_view::MIN_ZOOM, event_view::MAX_ZOOM);
        if let Some(bounds) = self.bounds
            && let Some(base) = self.base_rect(bounds)
        {
            self.pan = event_view::clamp_pan(
                base,
                bounds.size.width.into(),
                bounds.size.height.into(),
                self.zoom,
                self.pan.0,
                self.pan.1,
            );
        }
    }

    fn base_rect(&self, bounds: Bounds<Pixels>) -> Option<event_view::FitRect> {
        let frame = self.frame_size?;
        event_view::base_rect(
            frame.0,
            frame.1,
            bounds.size.width.into(),
            bounds.size.height.into(),
            self.fit_to_window,
        )
    }

    fn screen_box_to_roi(
        &self,
        start: (f32, f32),
        end: (f32, f32),
    ) -> Option<replay_analysis_ui::SpatialROIFilter> {
        let bounds = self.bounds?;
        let (sensor_w, sensor_h) = self.frame_size?;
        if sensor_w == 0 || sensor_h == 0 {
            return None;
        }
        let base = self.base_rect(bounds)?;
        let rect = event_view::navigated_rect(
            base,
            bounds.size.width.into(),
            bounds.size.height.into(),
            self.zoom,
            self.pan.0,
            self.pan.1,
        );
        if rect.width <= 0.0 || rect.height <= 0.0 {
            return None;
        }
        let origin_x: f32 = bounds.origin.x.into();
        let origin_y: f32 = bounds.origin.y.into();
        let img_x = origin_x + rect.x;
        let img_y = origin_y + rect.y;
        let to_sensor = |pos: (f32, f32)| -> (u32, u32) {
            let nx = ((pos.0 - img_x) / rect.width).clamp(0.0, 1.0);
            let ny = ((pos.1 - img_y) / rect.height).clamp(0.0, 1.0);
            (
                (nx * sensor_w as f32).round().clamp(0.0, sensor_w as f32) as u32,
                (ny * sensor_h as f32).round().clamp(0.0, sensor_h as f32) as u32,
            )
        };
        let drag_dx = (end.0 - start.0).abs();
        let drag_dy = (end.1 - start.1).abs();
        let (x_min, y_min, x_max, y_max) = if drag_dx < 4.0 && drag_dy < 4.0 {
            let (cx, cy) = to_sensor(end);
            let side = 64_u32.min(sensor_w).min(sensor_h).max(1);
            let half = side / 2;
            let x0 = cx.saturating_sub(half).min(sensor_w.saturating_sub(side));
            let y0 = cy.saturating_sub(half).min(sensor_h.saturating_sub(side));
            (x0, y0, x0 + side, y0 + side)
        } else {
            let (ax, ay) = to_sensor(start);
            let (bx, by) = to_sensor(end);
            let mut x0 = ax.min(bx);
            let mut y0 = ay.min(by);
            let mut x1 = ax.max(bx);
            let mut y1 = ay.max(by);
            let min_side = 8_u32.min(sensor_w).min(sensor_h).max(1);
            if x1.saturating_sub(x0) < min_side {
                x1 = (x0 + min_side).min(sensor_w);
                x0 = x1.saturating_sub(min_side);
            }
            if y1.saturating_sub(y0) < min_side {
                y1 = (y0 + min_side).min(sensor_h);
                y0 = y1.saturating_sub(min_side);
            }
            (x0, y0, x1, y1)
        };
        if x_min >= x_max || y_min >= y_max {
            return None;
        }
        Some(replay_analysis_ui::SpatialROIFilter {
            x_min,
            y_min,
            x_max_exclusive: x_max,
            y_max_exclusive: y_max,
        })
    }

    fn has_selection_freeze(&self) -> bool {
        self.selection.committed().is_some() || self.frozen_frame.is_some()
    }

    fn clear_selection(&mut self) {
        self.selection.clear();
        self.frozen_frame = None;
    }

    fn cancel_draft_or_clear_selection(&mut self) -> bool {
        if self.selection.is_drafting() {
            self.selection.cancel_draft();
            self.pointer = PreviewPointerState::Idle;
            true
        } else if self.has_selection_freeze() {
            self.clear_selection();
            self.restore_viewport_before_magnify();
            self.pointer = PreviewPointerState::Idle;
            true
        } else if self.restore_viewport_before_magnify() {
            self.pointer = PreviewPointerState::Idle;
            true
        } else {
            false
        }
    }

    fn restore_viewport_before_magnify(&mut self) -> bool {
        match self.viewport_before_magnify.take() {
            Some((zoom, pan)) => {
                self.zoom = zoom;
                self.pan = pan;
                self.clamp();
                true
            }
            None => false,
        }
    }

    fn begin_pointer(&mut self, pos: (f32, f32), shift: bool, is_replay: bool) -> bool {
        if is_replay && shift {
            self.selection.begin(pos);
            self.pointer = PreviewPointerState::RoiDraft {
                start: pos,
                end: pos,
            };
            true
        } else if shift || self.zoom <= event_view::MIN_ZOOM {
            self.selection.begin(pos);
            self.pointer = PreviewPointerState::MagnifyDraft {
                start: pos,
                end: pos,
                freeze_on_commit: shift,
            };
            true
        } else {
            self.pointer = PreviewPointerState::Panning { origin: pos };
            false
        }
    }

    fn drag_to(&mut self, pos: (f32, f32)) -> bool {
        match self.pointer {
            PreviewPointerState::Idle => false,
            PreviewPointerState::Panning { origin } => {
                self.pan.0 += pos.0 - origin.0;
                self.pan.1 += pos.1 - origin.1;
                self.clamp();
                self.pointer = PreviewPointerState::Panning { origin: pos };
                true
            }
            PreviewPointerState::RoiDraft { start, .. } => {
                self.pointer = PreviewPointerState::RoiDraft { start, end: pos };
                self.selection.update(pos);
                true
            }
            PreviewPointerState::MagnifyDraft {
                start,
                freeze_on_commit,
                ..
            } => {
                self.pointer = PreviewPointerState::MagnifyDraft {
                    start,
                    end: pos,
                    freeze_on_commit,
                };
                self.selection.update(pos);
                true
            }
        }
    }

    fn end_pointer(
        &mut self,
        pos: (f32, f32),
        frame: Option<std::sync::Arc<process_supervisor::PreviewFrame>>,
    ) -> PreviewPointerRelease {
        match self.pointer {
            PreviewPointerState::Idle => PreviewPointerRelease::Idle,
            PreviewPointerState::Panning { origin } => {
                self.pointer = PreviewPointerState::Idle;
                if (pos.0 - origin.0).abs() < 4.0
                    && (pos.1 - origin.1).abs() < 4.0
                    && self.has_selection_freeze()
                {
                    self.clear_selection();
                }
                PreviewPointerRelease::Panning
            }
            PreviewPointerState::RoiDraft { start, .. } => {
                self.selection.update(pos);
                let roi = self.screen_box_to_roi(start, pos);
                self.selection.cancel_draft();
                self.pointer = PreviewPointerState::Idle;
                PreviewPointerRelease::RoiDraft(roi)
            }
            PreviewPointerState::MagnifyDraft {
                start,
                freeze_on_commit,
                ..
            } => {
                self.selection.update(pos);
                self.pointer = PreviewPointerState::Idle;
                if (pos.0 - start.0).abs() < 4.0 && (pos.1 - start.1).abs() < 4.0 {
                    self.selection.cancel_draft();
                    return PreviewPointerRelease::MagnifyDraftCancelled;
                }
                let Some(rect) = self.screen_box_to_roi(start, pos) else {
                    self.selection.cancel_draft();
                    return PreviewPointerRelease::MagnifyDraftCancelled;
                };
                if !self.magnify_sensor_rect(rect) {
                    self.selection.cancel_draft();
                    return PreviewPointerRelease::MagnifyDraftCancelled;
                }
                self.frozen_frame = if freeze_on_commit { frame } else { None };
                self.selection.commit(Some(rect));
                PreviewPointerRelease::MagnifyCommitted
            }
        }
    }

    fn magnify_sensor_rect(&mut self, rect: replay_analysis_ui::SpatialROIFilter) -> bool {
        let Some(bounds) = self.bounds else {
            return false;
        };
        let Some((sensor_width, sensor_height)) = self.frame_size else {
            return false;
        };
        if sensor_width == 0 || sensor_height == 0 {
            return false;
        }
        let x_min = rect.x_min.min(sensor_width);
        let y_min = rect.y_min.min(sensor_height);
        let x_max = rect.x_max_exclusive.min(sensor_width);
        let y_max = rect.y_max_exclusive.min(sensor_height);
        if x_max <= x_min || y_max <= y_min {
            return false;
        }
        let Some(base) = self.base_rect(bounds) else {
            return false;
        };
        let bounds_width: f32 = bounds.size.width.into();
        let bounds_height: f32 = bounds.size.height.into();
        if bounds_width <= 0.0 || bounds_height <= 0.0 || base.width <= 0.0 || base.height <= 0.0 {
            return false;
        }
        let current = event_view::navigated_rect(
            base,
            bounds_width,
            bounds_height,
            self.zoom,
            self.pan.0,
            self.pan.1,
        );
        if current.width <= 0.0 || current.height <= 0.0 {
            return false;
        }
        let rect_width = (x_max - x_min) as f32;
        let rect_height = (y_max - y_min) as f32;
        let scale_factor = ((bounds_width / rect_width) / (current.width / sensor_width as f32))
            .min((bounds_height / rect_height) / (current.height / sensor_height as f32));
        if !scale_factor.is_finite() || scale_factor <= 0.0 {
            return false;
        }
        let zoom = (self.zoom * scale_factor).clamp(event_view::MIN_ZOOM, event_view::MAX_ZOOM);
        let u_center = ((x_min as f32 + x_max as f32) / 2.0) / sensor_width as f32;
        let v_center = ((y_min as f32 + y_max as f32) / 2.0) / sensor_height as f32;
        let pan = event_view::clamp_pan(
            base,
            bounds_width,
            bounds_height,
            zoom,
            base.width * zoom * (0.5 - u_center),
            base.height * zoom * (0.5 - v_center),
        );
        if self.viewport_before_magnify.is_none() {
            self.viewport_before_magnify = Some((self.zoom, self.pan));
        }
        self.zoom = zoom;
        self.pan = pan;
        true
    }
}

enum PreviewRenderFailure {
    Paint(String),
    Release(String),
    Both { paint: String, release: String },
}

#[derive(Default)]
struct PreviewRendererErrors {
    failure: Option<PreviewRenderFailure>,
}

impl PreviewRendererErrors {
    fn paint_message(&self) -> Option<&str> {
        match self.failure.as_ref()? {
            PreviewRenderFailure::Paint(paint) | PreviewRenderFailure::Both { paint, .. } => {
                Some(paint)
            }
            PreviewRenderFailure::Release(_) => None,
        }
    }

    fn release_message(&self) -> Option<&str> {
        match self.failure.as_ref()? {
            PreviewRenderFailure::Release(release) | PreviewRenderFailure::Both { release, .. } => {
                Some(release)
            }
            PreviewRenderFailure::Paint(_) => None,
        }
    }

    fn set_paint(&mut self, message: String) {
        self.failure = Some(match self.failure.take() {
            Some(PreviewRenderFailure::Release(release)) => PreviewRenderFailure::Both {
                paint: message,
                release,
            },
            Some(PreviewRenderFailure::Both { release, .. }) => PreviewRenderFailure::Both {
                paint: message,
                release,
            },
            Some(PreviewRenderFailure::Paint(_)) | None => PreviewRenderFailure::Paint(message),
        });
    }

    fn clear_paint(&mut self) -> bool {
        match self.failure.take() {
            Some(PreviewRenderFailure::Paint(_)) => {
                self.failure = None;
                true
            }
            Some(PreviewRenderFailure::Both { release, .. }) => {
                self.failure = Some(PreviewRenderFailure::Release(release));
                true
            }
            other => {
                self.failure = other;
                false
            }
        }
    }

    fn set_release(&mut self, message: String) {
        self.failure = Some(match self.failure.take() {
            Some(PreviewRenderFailure::Paint(paint)) => PreviewRenderFailure::Both {
                paint,
                release: message,
            },
            Some(PreviewRenderFailure::Both { paint, .. }) => PreviewRenderFailure::Both {
                paint,
                release: message,
            },
            Some(PreviewRenderFailure::Release(_)) | None => PreviewRenderFailure::Release(message),
        });
    }

    fn clear_release(&mut self) {
        self.failure = match self.failure.take() {
            Some(PreviewRenderFailure::Release(_)) => None,
            Some(PreviewRenderFailure::Both { paint, .. }) => {
                Some(PreviewRenderFailure::Paint(paint))
            }
            other => other,
        };
    }
}

#[derive(Default)]
enum ProvenanceWindowPhase {
    #[default]
    Closed,
    Inspecting {
        handle: Option<WindowHandle<recording_context_ui::RecordingContextWindow>>,
        task: Task<()>,
        cancellation: recording_provenance::InspectionCancellation,
    },
    Open {
        handle: WindowHandle<recording_context_ui::RecordingContextWindow>,
    },
}

#[derive(Default)]
struct ProvenanceWindowState {
    generation: u64,
    phase: ProvenanceWindowPhase,
}

impl ProvenanceWindowState {
    fn cancel(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.phase = match std::mem::take(&mut self.phase) {
            ProvenanceWindowPhase::Inspecting {
                handle: Some(handle),
                ..
            }
            | ProvenanceWindowPhase::Open { handle } => ProvenanceWindowPhase::Open { handle },
            ProvenanceWindowPhase::Inspecting { handle: None, .. }
            | ProvenanceWindowPhase::Closed => ProvenanceWindowPhase::Closed,
        };
    }

    fn begin_inspection(
        &mut self,
        task: Task<()>,
        cancellation: recording_provenance::InspectionCancellation,
    ) {
        let handle = match std::mem::take(&mut self.phase) {
            ProvenanceWindowPhase::Inspecting { handle, .. } => handle,
            ProvenanceWindowPhase::Open { handle } => Some(handle),
            ProvenanceWindowPhase::Closed => None,
        };
        self.phase = ProvenanceWindowPhase::Inspecting {
            handle,
            task,
            cancellation,
        };
    }

    fn finish_inspection(&mut self) {
        self.phase = match std::mem::take(&mut self.phase) {
            ProvenanceWindowPhase::Inspecting {
                handle: Some(handle),
                ..
            }
            | ProvenanceWindowPhase::Open { handle } => ProvenanceWindowPhase::Open { handle },
            ProvenanceWindowPhase::Inspecting { handle: None, .. }
            | ProvenanceWindowPhase::Closed => ProvenanceWindowPhase::Closed,
        };
    }

    fn open(
        &mut self,
        handle: WindowHandle<recording_context_ui::RecordingContextWindow>,
    ) -> Option<WindowHandle<recording_context_ui::RecordingContextWindow>> {
        let previous = match std::mem::take(&mut self.phase) {
            ProvenanceWindowPhase::Inspecting { handle, .. } => handle,
            ProvenanceWindowPhase::Open { handle } => Some(handle),
            ProvenanceWindowPhase::Closed => None,
        };
        self.phase = ProvenanceWindowPhase::Open { handle };
        previous
    }

    fn is_inspecting(&self) -> bool {
        matches!(self.phase, ProvenanceWindowPhase::Inspecting { .. })
    }

    fn active_handle(&self) -> Option<WindowHandle<recording_context_ui::RecordingContextWindow>> {
        match &self.phase {
            ProvenanceWindowPhase::Inspecting { handle, .. } => *handle,
            ProvenanceWindowPhase::Open { handle } => Some(*handle),
            ProvenanceWindowPhase::Closed => None,
        }
    }

    fn clear_handle(&mut self) {
        self.phase = match std::mem::take(&mut self.phase) {
            ProvenanceWindowPhase::Inspecting {
                task, cancellation, ..
            } => ProvenanceWindowPhase::Inspecting {
                handle: None,
                task,
                cancellation,
            },
            ProvenanceWindowPhase::Open { .. } | ProvenanceWindowPhase::Closed => {
                ProvenanceWindowPhase::Closed
            }
        };
    }
}

#[cfg(test)]
type CloseWaitState = ShutdownCoordinator;

fn supervisor_is_active(supervisor: &Supervisor) -> bool {
    supervisor.snapshot().phase.is_active()
}

fn source_from_default(default_source: settings::DefaultSource) -> Source {
    match default_source {
        settings::DefaultSource::Camera => Source::Camera,
        settings::DefaultSource::Replay => Source::Replay,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CameraDiscoveryOrigin {
    Startup,
    Manual,
    UsbEvent,
}

fn replay_analysis_failure(source: Source, snapshot: &Snapshot) -> Option<String> {
    if source != Source::Replay || snapshot.phase != Phase::Error {
        return None;
    }
    Some(
        session_diagnostics::SessionDiagnostic::primary(&snapshot.session_errors).map_or_else(
            || snapshot.message.clone(),
            |diagnostic| diagnostic.copy_text(),
        ),
    )
}

fn replay_completion(reason: Option<CompletionReason>) -> replay_selection::ReplayCompletion {
    match reason {
        Some(CompletionReason::NaturalEnd) => replay_selection::ReplayCompletion::NaturalEnd,
        Some(CompletionReason::OperatorStop) => replay_selection::ReplayCompletion::OperatorStop,
        Some(CompletionReason::Failed) | None => replay_selection::ReplayCompletion::Failure,
    }
}

fn replay_completion_status(completion: replay_selection::ReplayCompletion) -> &'static str {
    match completion {
        replay_selection::ReplayCompletion::NaturalEnd => {
            "Replay finished. Replay from Start to watch it again."
        }
        replay_selection::ReplayCompletion::OperatorStop => {
            "Replay stopped. Replay from Start to watch it again."
        }
        replay_selection::ReplayCompletion::Failure => {
            "Replay ended with an error. Check the details, then try again."
        }
    }
}

fn replay_worker_arguments(
    replay_path: &Path,
    accumulation_ms: u32,
    preview_fps: u16,
    playback: replay_selection::PlaybackSelection,
    playback_loop: bool,
) -> Vec<String> {
    let mut arguments = vec![
        "replay".into(),
        "--input".into(),
        replay_path.display().to_string(),
        "--accumulation-ms".into(),
        accumulation_ms.to_string(),
        "--preview-fps".into(),
        preview_fps.to_string(),
    ];
    if let Some(range) = playback.committed() {
        arguments.extend([
            "--playback-start-us".into(),
            range.start_us.to_string(),
            "--playback-end-us-exclusive".into(),
            u64::try_from(range.end_us_exclusive)
                .unwrap_or(u64::MAX)
                .to_string(),
        ]);
    }
    if playback_loop {
        arguments.push("--playback-loop".into());
    }
    arguments
}

#[cfg(test)]
mod replay_analysis_wiring_tests {
    use super::{
        replay_analysis_failure, replay_completion, replay_completion_status,
        replay_worker_arguments,
    };
    use crate::{
        capture_protocol::Source,
        process_supervisor::{Phase, Snapshot},
        session_diagnostics::SessionDiagnostic,
    };
    use gpui::TestAppContext;
    use std::path::Path;

    #[gpui::test]
    fn replay_launch_arguments_and_terminal_errors_follow_the_analysis_contract(
        _cx: &mut TestAppContext,
    ) {
        assert_eq!(
            replay_worker_arguments(
                Path::new("/captures/replay with spaces 事件.mcap"),
                25,
                120,
                crate::replay_selection::PlaybackSelection::Empty,
                false,
            ),
            vec![
                "replay".to_owned(),
                "--input".to_owned(),
                "/captures/replay with spaces 事件.mcap".to_owned(),
                "--accumulation-ms".to_owned(),
                "25".to_owned(),
                "--preview-fps".to_owned(),
                "120".to_owned(),
            ]
        );
        assert_eq!(
            replay_worker_arguments(
                Path::new("/captures/selection.mcap"),
                25,
                120,
                crate::replay_selection::PlaybackSelection::Committed(
                    crate::replay_selection::SensorTimeRange::new(1_000, 2_000).unwrap(),
                ),
                true,
            ),
            vec![
                "replay".to_owned(),
                "--input".to_owned(),
                "/captures/selection.mcap".to_owned(),
                "--accumulation-ms".to_owned(),
                "25".to_owned(),
                "--preview-fps".to_owned(),
                "120".to_owned(),
                "--playback-start-us".to_owned(),
                "1000".to_owned(),
                "--playback-end-us-exclusive".to_owned(),
                "2000".to_owned(),
                "--playback-loop".to_owned(),
            ]
        );

        let failed = Snapshot {
            phase: Phase::Error,
            message: "worker failure".into(),
            stderr: "  traceback details  ".into(),
            ..Snapshot::default()
        };
        assert_eq!(
            replay_analysis_failure(Source::Replay, &failed),
            Some("worker failure".into())
        );
        assert_eq!(replay_analysis_failure(Source::Camera, &failed), None);

        let diagnostic =
            SessionDiagnostic::from_worker("replay_worker", "MCAP decoder rejected the recording");
        let typed_failure = Snapshot {
            phase: Phase::Error,
            message: "MCAP decoder rejected the recording".into(),
            stderr: "MCAP decoder rejected the recording".into(),
            session_errors: vec![diagnostic.clone()],
            ..Snapshot::default()
        };
        let presentation = replay_analysis_failure(Source::Replay, &typed_failure).unwrap();
        assert_eq!(presentation, diagnostic.copy_text());
        assert_eq!(
            presentation
                .matches("MCAP decoder rejected the recording")
                .count(),
            1
        );

        let natural_exit = Snapshot {
            phase: Phase::Completed,
            completion_reason: Some(crate::process_supervisor::CompletionReason::NaturalEnd),
            message: "Completed".into(),
            ..Snapshot::default()
        };
        assert_eq!(replay_analysis_failure(Source::Replay, &natural_exit), None);
        let intentional_exit = Snapshot {
            phase: Phase::Completed,
            completion_reason: Some(crate::process_supervisor::CompletionReason::OperatorStop),
            message: "Completed. Output flushed and process reaped.".into(),
            stderr: "normal shutdown".into(),
            ..Snapshot::default()
        };
        assert_eq!(
            replay_analysis_failure(Source::Replay, &intentional_exit),
            None
        );
    }

    #[test]
    fn replay_completion_reasons_keep_natural_eof_out_of_the_failure_path() {
        use crate::process_supervisor::CompletionReason;
        use crate::replay_selection::ReplayCompletion;

        assert_eq!(
            replay_completion(Some(CompletionReason::NaturalEnd)),
            ReplayCompletion::NaturalEnd
        );
        assert_eq!(
            replay_completion(Some(CompletionReason::OperatorStop)),
            ReplayCompletion::OperatorStop
        );
        assert_eq!(
            replay_completion(Some(CompletionReason::Failed)),
            ReplayCompletion::Failure
        );
        assert_eq!(replay_completion(None), ReplayCompletion::Failure);
        assert_eq!(
            replay_completion_status(ReplayCompletion::NaturalEnd),
            "Replay finished. Replay from Start to watch it again."
        );
        assert_eq!(
            replay_completion_status(ReplayCompletion::OperatorStop),
            "Replay stopped. Replay from Start to watch it again."
        );
        assert_ne!(
            replay_completion_status(ReplayCompletion::NaturalEnd),
            replay_completion_status(ReplayCompletion::OperatorStop)
        );
    }
}

pub(crate) fn spawn_snapshot_updates<T>(
    cx: &mut Context<'_, T>,
    supervisor: Supervisor,
    subscription: SnapshotSubscription,
    mut update: impl FnMut(&mut T, &Snapshot, &mut Context<'_, T>) + 'static,
) -> Task<()>
where
    T: 'static,
{
    cx.spawn(async move |this, cx| {
        while subscription.changed().await {
            let snapshot = supervisor.snapshot();
            if this
                .update(cx, |view, cx| update(view, &snapshot, cx))
                .is_err()
            {
                break;
            }
            if runtime_probe::enabled() {
                runtime_probe::notify();
            }
        }
    })
}

#[cfg(test)]
pub(crate) async fn wait_for_supervisor_terminal(
    supervisor: &Supervisor,
    subscription: &SnapshotSubscription,
) -> bool {
    loop {
        if !supervisor_is_active(supervisor) {
            return true;
        }
        if !subscription.changed().await {
            return !supervisor_is_active(supervisor);
        }
    }
}

#[cfg(test)]
async fn wait_for_owned_jobs_with_deadline(
    supervisor: &Supervisor,
    subscription: &SnapshotSubscription,
    jobs: &native_event_job::NativeEventJobManager,
    executor: &BackgroundExecutor,
    timeout: Duration,
) -> bool {
    let mut job_subscription = jobs.subscribe();
    wait_for_owned_jobs_with_subscription(
        supervisor,
        subscription,
        jobs,
        &mut job_subscription,
        executor,
        timeout,
    )
    .await
}

async fn wait_for_owned_jobs_with_subscription(
    supervisor: &Supervisor,
    subscription: &SnapshotSubscription,
    jobs: &native_event_job::NativeEventJobManager,
    job_subscription: &mut native_event_job::NativeEventJobSubscription,
    executor: &BackgroundExecutor,
    timeout: Duration,
) -> bool {
    let mut timer = Box::pin(executor.timer(timeout));
    let mut capture_open = true;
    let mut job_open = true;
    loop {
        if !supervisor_is_active(supervisor) && !jobs.snapshot().status.is_active() {
            return true;
        }
        if !capture_open && !job_open {
            return false;
        }
        let mut capture_changed = capture_open.then(|| Box::pin(subscription.changed()));
        let mut job_changed = job_open.then(|| Box::pin(job_subscription.changed()));
        enum WaitOutcome {
            TimedOut,
            Capture(bool),
            Job(bool),
        }
        let outcome = poll_fn(|cx| {
            if timer.as_mut().poll(cx).is_ready() {
                return Poll::Ready(WaitOutcome::TimedOut);
            }
            if let Some(future) = capture_changed.as_mut()
                && let Poll::Ready(changed) = future.as_mut().poll(cx)
            {
                return Poll::Ready(WaitOutcome::Capture(changed));
            }
            if let Some(future) = job_changed.as_mut()
                && let Poll::Ready(changed) = future.as_mut().poll(cx)
            {
                return Poll::Ready(WaitOutcome::Job(changed));
            }
            Poll::Pending
        })
        .await;
        match outcome {
            WaitOutcome::TimedOut => {
                return !supervisor_is_active(supervisor) && !jobs.snapshot().status.is_active();
            }
            WaitOutcome::Capture(false) => capture_open = false,
            WaitOutcome::Job(false) => job_open = false,
            WaitOutcome::Capture(true) | WaitOutcome::Job(true) => {}
        }
    }
}

fn apply_shutdown_action(
    cleanup: &ShutdownCleanup,
    window: Option<gpui::AnyWindowHandle>,
    app: &mut App,
) {
    let action = cleanup.coordinator().borrow().action();
    match action {
        ShutdownAction::RemoveWindow => {
            if let Some(window) = window {
                let _ = window.update(app, |_, window, _| window.remove_window());
            }
        }
        ShutdownAction::QuitApplication => app.quit(),
        ShutdownAction::ReplyToAppKit(_) => native_termination::wake_termination_hook(),
        ShutdownAction::None | ShutdownAction::Wait => {}
    }
}

fn apply_shutdown_settlement(
    cleanup: &ShutdownCleanup,
    settlement: ShutdownSettlement,
    window: Option<gpui::AnyWindowHandle>,
    app: &mut App,
) {
    let action = cleanup.coordinator().borrow().action();
    match action {
        ShutdownAction::RemoveWindow
        | ShutdownAction::QuitApplication
        | ShutdownAction::ReplyToAppKit(_) => {
            apply_shutdown_action(cleanup, window, app);
        }
        ShutdownAction::None | ShutdownAction::Wait => {
            if settlement.outcome.rejected()
                && !cleanup.coordinator().borrow().appkit_reply_pending()
                && let Some(window) = window
            {
                let _ = window.update(app, |_, window, _| window.refresh());
            }
        }
    }
}

fn begin_close_when_stopped(
    supervisor: Supervisor,
    native_jobs: native_event_job::NativeEventJobManager,
    close_state: &std::rc::Rc<std::cell::RefCell<ShutdownCoordinator>>,
    window: &mut Window,
    cx: &mut App,
    intent: ShutdownIntent,
    timeout: Duration,
) {
    let cleanup = ShutdownCleanup::new(supervisor, native_jobs, close_state.clone());
    let window_handle = window.window_handle();
    match cleanup.begin(intent, timeout, std::time::Instant::now()) {
        ShutdownStart::Wait(wait) => {
            let generation = wait.generation();
            let executor = cx.background_executor().clone();
            let task = cx.spawn(async move |cx| {
                wait.wait(&executor).await;
                cx.update(|app| {
                    if let Some(settlement) = cleanup.settle(generation, std::time::Instant::now())
                    {
                        apply_shutdown_settlement(&cleanup, settlement, Some(window_handle), app);
                    }
                });
            });
            close_state.borrow_mut().store_task(task);
        }
        ShutdownStart::Immediate { generation } => {
            if let Some(settlement) = cleanup.settle(generation, std::time::Instant::now()) {
                apply_shutdown_settlement(&cleanup, settlement, Some(window_handle), cx);
            }
        }
        ShutdownStart::AlreadySettled => {
            apply_shutdown_action(&cleanup, Some(window_handle), cx);
        }
        ShutdownStart::Deferred { .. } => {}
    }
}

fn begin_app_quit_without_window(cleanup: ShutdownCleanup, cx: &mut App) {
    match cleanup.begin(
        ShutdownIntent::QuitApplication,
        native_termination::WINDOW_CLOSE_TIMEOUT,
        std::time::Instant::now(),
    ) {
        ShutdownStart::Wait(wait) => {
            let generation = wait.generation();
            let executor = cx.background_executor().clone();
            let coordinator = cleanup.coordinator().clone();
            let task = cx.spawn(async move |cx| {
                wait.wait(&executor).await;
                cx.update(|app| {
                    if let Some(settlement) = cleanup.settle(generation, std::time::Instant::now())
                    {
                        apply_shutdown_settlement(&cleanup, settlement, None, app);
                    }
                });
            });
            coordinator.borrow_mut().store_task(task);
        }
        ShutdownStart::Immediate { generation } => {
            if let Some(settlement) = cleanup.settle(generation, std::time::Instant::now()) {
                apply_shutdown_settlement(&cleanup, settlement, None, cx);
            }
        }
        ShutdownStart::AlreadySettled => {
            apply_shutdown_action(&cleanup, None, cx);
        }
        ShutdownStart::Deferred { .. } => {}
    }
}

struct SettingsShell {
    settings: Entity<settings::SettingsWindow>,
    _bounds_subscription: Option<Subscription>,
}

fn settings_window_size(visible_width: f32, visible_height: f32) -> (f32, f32) {
    let axis = |visible: f32, ratio: f32, minimum: f32, maximum: f32| {
        if visible.is_finite() && visible > 0.0 {
            (visible * ratio).clamp(minimum.min(visible), maximum.min(visible))
        } else {
            minimum
        }
    };
    (
        axis(
            visible_width,
            ui_design::SETTINGS_PREFERRED_WIDTH_RATIO,
            ui_design::SETTINGS_MIN_WIDTH,
            ui_design::SETTINGS_MAX_WIDTH,
        ),
        axis(
            visible_height,
            ui_design::SETTINGS_PREFERRED_HEIGHT_RATIO,
            ui_design::SETTINGS_MIN_HEIGHT,
            ui_design::SETTINGS_MAX_HEIGHT,
        ),
    )
}

impl SettingsShell {
    fn apply(
        &mut self,
        accumulation: Option<u32>,
        fit: Option<bool>,
        output: Option<PathBuf>,
        window_size: Option<settings::WindowSize>,
        cx: &mut Context<'_, Self>,
    ) -> Result<(), String> {
        self.settings
            .update(cx, |settings, cx| {
                settings.apply(
                    settings::SettingsChanges {
                        accumulation_ms: accumulation,
                        fit_to_window: fit,
                        output_dir: output,
                        window_size,
                        ..Default::default()
                    },
                    cx,
                )
            })
            .map_err(|error| error.to_string())
    }
}

impl Render for SettingsShell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        if self._bounds_subscription.is_none() && runtime_probe::enabled() {
            self._bounds_subscription = Some(cx.observe_window_bounds(_window, |_, _, cx| {
                runtime_probe::notify();
                cx.notify();
            }));
        }
        let p = ui_design::Palette::for_appearance(_window.appearance());
        div()
            .id("settings-shell")
            .debug_selector(|| "settings-shell".to_owned())
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .bg(rgb(p.background))
            .text_color(rgb(p.text))
            .font_family(ui_design::SYSTEM_FONT_FAMILY)
            .child(self.settings.clone())
            .on_action(cx.listener(|_, _: &app_menu::CloseWindow, window, _| {
                window.remove_window();
            }))
    }
}

impl PreviewRendererErrors {
    fn message(&self) -> Option<String> {
        match (&self.paint_message(), &self.release_message()) {
            (Some(_), Some(_)) => {
                Some("Preview couldn't draw or clean up. Restart the preview to recover.".into())
            }
            (Some(_), None) => {
                Some("Preview couldn't draw. Restart the preview to recover.".into())
            }
            (None, Some(_)) => {
                Some("Preview cleanup failed. Restart the preview to recover.".into())
            }
            (None, None) => None,
        }
    }

    fn detail(&self) -> Option<String> {
        match (self.paint_message(), self.release_message()) {
            (Some(paint), Some(release)) => Some(format!(
                "Preview paint: {paint}\nPreview cleanup: {release}"
            )),
            (Some(paint), None) => Some(format!("Preview paint: {paint}")),
            (None, Some(release)) => Some(format!("Preview cleanup: {release}")),
            (None, None) => None,
        }
    }
}

fn schedule_preview_retirement(
    window: &mut Window,
    _view_id: EntityId,
    textures: std::rc::Rc<std::cell::RefCell<preview_texture::PreviewTextureKeeper>>,
    errors: std::rc::Rc<std::cell::RefCell<PreviewRendererErrors>>,
) {
    let Some(retired) = textures.borrow_mut().schedule_retirement() else {
        return;
    };
    window.on_next_frame(move |window, _cx| {
        let result = window.drop_image(retired.image.clone());
        textures
            .borrow_mut()
            .complete_retirement(&retired, result.is_ok());
        match result {
            Ok(()) => errors.borrow_mut().clear_release(),
            Err(error) => errors.borrow_mut().set_release(error.to_string()),
        }
    });
}

impl CaptureWindow {
    fn choose_recording_provenance(&mut self, cx: &mut Context<'_, Self>) {
        if self.reject_during_close(cx) {
            return;
        }
        self.provenance.cancel();
        let generation = self.provenance.generation;
        let selected = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Inspect recording file".into()),
        });
        self.status = "Choose a recording to inspect…".into();
        cx.spawn(async move |this, cx| {
            let selection = selected.await;
            let _ = this.update(cx, |this, cx| {
                if this.provenance.generation != generation
                    || this.close_state.borrow().blocks_actions()
                {
                    return;
                }
                match selection {
                    Ok(Ok(Some(paths))) if paths.len() == 1 => {
                        this.inspect_recording_provenance(paths[0].clone(), cx);
                    }
                    Ok(Ok(None)) => this.status = "No recording inspected.".into(),
                    Ok(Ok(Some(_))) => this.status = "Choose one recording to inspect.".into(),
                    Ok(Err(_)) => this.status = "Couldn't open the file picker. Try again.".into(),
                    Err(_) => this.status = "The file picker closed. Try again.".into(),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn inspect_recording_provenance(&mut self, path: PathBuf, cx: &mut Context<'_, Self>) {
        if self.reject_during_close(cx) {
            return;
        }
        self.provenance.cancel();
        let generation = self.provenance.generation;
        let cancellation = recording_provenance::InspectionCancellation::default();
        let token = cancellation.token();
        self.status = format!("Reading recording details from {}…", path.display());
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { recording_provenance::load(&path, &token) })
                .await;
            let open_task = this
                .update(cx, |this, cx| {
                    if this.provenance.generation != generation
                        || this.close_state.borrow().blocks_actions()
                    {
                        return None;
                    }
                    match result {
                        Ok(provenance) => {
                            Some(recording_context_ui::open_inspector_task(provenance, cx))
                        }
                        Err(_) => {
                            this.provenance.finish_inspection();
                            this.status =
                                "Couldn't read that recording. Choose another MCAP file.".into();
                            cx.notify();
                            None
                        }
                    }
                })
                .ok()
                .flatten();
            let Some(open_task) = open_task else {
                return;
            };
            let weak = this.clone();
            cx.spawn(async move |cx| {
                let opened = open_task.await;
                let handled = weak.update(cx, |this, cx| {
                    if this.provenance.generation != generation
                        || this.close_state.borrow().blocks_actions()
                    {
                        if let Ok(handle) = &opened {
                            let _ = handle.update(cx, |_, window, _| window.remove_window());
                        }
                        return;
                    }
                    this.provenance.finish_inspection();
                    match &opened {
                        Ok(handle) => {
                            if let Some(previous) = this.provenance.open(*handle) {
                                let _ = previous.update(cx, |_, window, _| window.remove_window());
                            }
                            this.status = "Recording details loaded.".into();
                        }
                        Err(_) => {
                            this.status = "Couldn't open the recording details. Try again.".into();
                        }
                    }
                    cx.notify();
                });
                if handled.is_err()
                    && let Ok(handle) = opened
                {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                }
            })
            .detach();
        });
        self.provenance.begin_inspection(task, cancellation);
        cx.notify();
    }

    fn cancel_provenance_inspection(&mut self, cx: &mut Context<'_, Self>) {
        self.provenance.cancel();
        self.status = "Inspection cancelled.".into();
        cx.notify();
    }

    fn open_recording_context(&mut self, cx: &mut Context<'_, Self>) {
        if self.reject_during_close(cx) {
            return;
        }
        if let Some(handle) = self.recording_context_handle.live_handle(cx) {
            let _ = handle.update(cx, |_, window, _| window.activate_window());
            return;
        }
        let Some(ticket) = self.recording_context_handle.begin_opening() else {
            return;
        };
        let supervisor = self.supervisor.clone();
        cx.spawn(async move |this, cx| {
            let open_task = this
                .update(cx, |this, cx| {
                    (!this.close_state.borrow().blocks_actions()
                        && this.recording_context_handle.is_ticket_active(ticket))
                    .then(|| recording_context_ui::open_editor_task(supervisor, cx))
                })
                .ok()
                .flatten();
            let Some(open_task) = open_task else {
                let _ = this.update(cx, |this, _| {
                    let _ = this.recording_context_handle.fail_opening(ticket);
                });
                return;
            };
            let result = open_task.await;
            let handled = this.update(cx, |this, cx| {
                match &result {
                    Ok(handle) => {
                        if this.close_state.borrow().blocks_actions()
                            || !this
                                .recording_context_handle
                                .finish_opening(ticket, *handle)
                        {
                            let _ = this.recording_context_handle.fail_opening(ticket);
                            let _ = handle.update(cx, |_, window, _| window.remove_window());
                        }
                    }
                    Err(_) => {
                        if this.recording_context_handle.fail_opening(ticket) {
                            this.status = "Couldn't open recording context. Try again.".into();
                        }
                    }
                }
                cx.notify();
            });
            if handled.is_err()
                && let Ok(handle) = result
            {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
        })
        .detach();
        cx.notify();
    }

    fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        if supervisor_is_active(&self.supervisor) {
            return;
        }
        self.status = if self.device_available {
            "Camera was connected before. Start the camera preview to use it again.".into()
        } else {
            "Check the camera's USB connection, then start the camera preview.".into()
        };
        cx.notify();
    }

    fn camera_activity(&self) -> camera_discovery::CameraAvailability {
        let snapshot = self.supervisor.snapshot();
        let session_active = snapshot.phase.is_active();
        let recording_active = self.command_state.recording_active() == Some(true);
        let replay_active = session_active
            && (self.source == Source::Replay || snapshot.source == Some(Source::Replay));
        camera_discovery::CameraAvailability::resolve(
            self.close_state.borrow().blocks_actions(),
            recording_active,
            replay_active,
            session_active,
            self.replay_selection.is_loaded(),
        )
    }

    fn camera_worker_active(&self) -> bool {
        let snapshot = self.supervisor.snapshot();
        snapshot.phase.is_active() && snapshot.source == Some(Source::Camera)
    }

    fn shell_action_source(&self) -> Source {
        if supervisor_is_active(&self.supervisor) {
            self.source
        } else {
            self.selected_source
        }
    }

    fn start_camera_discovery(&mut self, cx: &mut Context<'_, Self>) {
        if matches!(
            self.camera_discovery.state(),
            camera_discovery::CameraDiscoveryState::Unknown
        ) {
            self.request_camera_discovery(CameraDiscoveryOrigin::Startup, cx);
        }
    }

    fn request_camera_discovery(
        &mut self,
        origin: CameraDiscoveryOrigin,
        cx: &mut Context<'_, Self>,
    ) {
        if self.close_state.borrow().blocks_actions() {
            return;
        }
        let generation = self.camera_discovery.begin_search();
        let source = self.camera_discovery.source();
        self.camera_discovery_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { source.discover() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.finish_camera_discovery(generation, origin, result, cx)
            });
        }));
        cx.notify();
    }

    fn finish_camera_discovery(
        &mut self,
        generation: u64,
        origin: CameraDiscoveryOrigin,
        result: Result<Vec<native_camera::DiscoveredCamera>, native_camera::CameraDiscoveryError>,
        cx: &mut Context<'_, Self>,
    ) {
        if self.close_state.borrow().blocks_actions()
            || !self.camera_discovery.finish(generation, result)
        {
            return;
        }
        match origin {
            CameraDiscoveryOrigin::Manual => self.finish_manual_camera_connect(cx),
            CameraDiscoveryOrigin::Startup | CameraDiscoveryOrigin::UsbEvent => {
                self.reconcile_camera_auto_connect(cx)
            }
        }
        cx.notify();
    }

    fn finish_manual_camera_connect(&mut self, cx: &mut Context<'_, Self>) {
        let decision = camera_discovery::manual_connect_decision(
            self.camera_discovery.state(),
            self.camera_activity(),
        );
        match decision {
            camera_discovery::ManualConnectDecision::Connect(camera) => {
                self.selected_source = Source::Camera;
                self.start_camera(cx);
                self.status = format!(
                    "{} detected. Starting the camera preview…",
                    camera.display_name
                );
            }
            decision => {
                if let Some(message) = decision.status_message() {
                    self.status = message;
                }
            }
        }
    }

    fn reconcile_camera_auto_connect(&mut self, cx: &mut Context<'_, Self>) {
        if self.close_state.borrow().blocks_actions() {
            return;
        }
        let allow_auto_connect = self
            .preferences
            .lock()
            .map(|preferences| preferences.should_auto_connect_camera())
            .unwrap_or_else(|poisoned| poisoned.into_inner().should_auto_connect_camera());
        if !allow_auto_connect {
            return;
        }
        match self
            .camera_discovery
            .update_auto_connect(self.camera_activity())
        {
            camera_discovery::AutoConnectDecision::Connect(camera) => {
                self.selected_source = Source::Camera;
                self.start_camera(cx);
                self.status = format!(
                    "{} detected. Starting the camera preview…",
                    camera.display_name
                );
            }
            camera_discovery::AutoConnectDecision::Prompt(notice) => {
                self.status = format!("{}: {}", notice.label(), notice.description());
            }
            camera_discovery::AutoConnectDecision::Multiple { supported_count } => {
                self.status = format!(
                    "{supported_count} supported cameras are connected. Disconnect all but one, then choose Connect Camera."
                );
            }
            camera_discovery::AutoConnectDecision::Idle => {}
        }
    }

    fn connect_camera(&mut self, cx: &mut Context<'_, Self>) {
        if self.reject_during_close(cx) {
            return;
        }
        if self.command_state.recording_active() == Some(true) {
            self.status = "Stop Recording before connecting a camera.".into();
            cx.notify();
            return;
        }
        if supervisor_is_active(&self.supervisor) {
            self.pending_launch = Some(PendingLaunch::ConnectCamera);
            self.supervisor.stop();
            self.status = "Stopping the active session to connect the camera…".into();
            cx.notify();
            return;
        }
        self.status = "Checking for camera…".into();
        self.request_camera_discovery(CameraDiscoveryOrigin::Manual, cx);
    }

    fn handle_usb_event(&mut self, event: native_usb::UsbEvent, cx: &mut Context<'_, Self>) {
        if self.close_state.borrow().blocks_actions() {
            return;
        }
        self.refresh_bench_for_usb();
        if self.camera_worker_active() {
            self.camera_usb_event_pending = true;
            return;
        }
        self.camera_usb_event_pending = false;
        let origin = match event {
            native_usb::UsbEvent::Attached | native_usb::UsbEvent::Detached => {
                CameraDiscoveryOrigin::UsbEvent
            }
        };
        self.request_camera_discovery(origin, cx);
    }

    fn refresh_bench_for_usb(&self) {
        let (targets, darken_displays) = self
            .preferences
            .lock()
            .map(|preferences| {
                (
                    preferences.active_bench_targets(),
                    preferences.darken_bench_displays(),
                )
            })
            .unwrap_or_else(|poisoned| {
                let preferences = poisoned.into_inner();
                (
                    preferences.active_bench_targets(),
                    preferences.darken_bench_displays(),
                )
            });
        if !targets.is_empty() {
            self.supervisor.retry_bench_setup();
        } else if darken_displays {
            self.sync_bench_displays();
        }
    }

    fn recheck_bench_usb(&mut self, cx: &mut Context<'_, Self>) {
        if self.close_state.borrow().blocks_actions() {
            return;
        }
        self.refresh_bench_for_usb();
        cx.notify();
    }

    fn resume_camera_discovery(&mut self, cx: &mut Context<'_, Self>) {
        if self.camera_usb_event_pending
            && !self.camera_worker_active()
            && !self.close_state.borrow().blocks_actions()
        {
            self.camera_usb_event_pending = false;
            self.request_camera_discovery(CameraDiscoveryOrigin::UsbEvent, cx);
        }
    }

    fn choose_output(&mut self, cx: &mut Context<'_, Self>) {
        if matches!(
            self.supervisor.snapshot().phase,
            Phase::Starting | Phase::Running | Phase::Stopping
        ) {
            return;
        }
        self.status = "Choose a folder for new recordings…".into();
        let selected = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose recording destination".into()),
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let selection = selected.await;
            let _ = this.update(cx, |this, cx| {
                match selection {
                    Ok(Ok(Some(paths))) if paths.len() == 1 => {
                        {
                            let mut prefs = this
                                .preferences
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            if let Ok(changed) = prefs.changed(settings::SettingsChanges {
                                output_dir: Some(paths[0].clone()),
                                ..Default::default()
                            }) {
                                *prefs = changed;
                            }
                        }
                        this.status = "Saving the new folder…".into();
                        let shared = this.preferences.clone();
                        let preferences_path = this.preferences_path.clone();
                        cx.spawn(async move |this, cx| {
                            let result = cx.background_executor().spawn(async move { settings::Settings::save_shared_to(&shared, &preferences_path) }).await;
                            let _ = this.update(cx, |this, cx| { this.status = match result { Ok(()) => "Recordings will be saved in the new folder.".into(), Err(_) => "Folder changed, but the setting couldn't be saved. Open Settings to review it.".into() }; cx.notify(); });
                        }).detach();
                    }
                    Ok(Ok(None)) => this.status = "No folder chosen.".into(),
                    Ok(Err(_)) => {
                        this.status = "Couldn't open the folder picker. Try again.".into()
                    }
                    Err(_) => this.status = "The folder picker closed. Try again.".into(),
                    _ => this.status = "Choose one folder.".into(),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn observe_settings(
        &mut self,
        settings: &Entity<settings::SettingsWindow>,
        cx: &mut Context<'_, Self>,
    ) {
        self.settings_subscription = Some(cx.subscribe(
            settings,
            |this, _, _: &settings::SettingsChanged, cx| {
                let (theme, centre_view) = this
                    .preferences
                    .lock()
                    .map(|settings| (settings.theme(), settings.default_centre_view()))
                    .unwrap_or_default();
                cx.set_window_appearance(theme.appearance());
                this.centre_view = centre_view;
                this.sync_agent_bridge();
                this.sync_bench_displays();
                this.sync_bench_setup();
                this.sync_voice_listener(VoiceListenerTrigger::Explicit);
                let snapshot = this.supervisor.snapshot();
                this.sync_replay_panel(&snapshot, cx);
                this.reconcile_camera_auto_connect(cx);
                this.reconcile_auto_calibration(&snapshot, cx);
                cx.notify();
            },
        ));
    }

    fn build_settings_window_task(
        &self,
        cx: &mut App,
    ) -> Task<gpui::Result<WindowHandle<SettingsShell>>> {
        let shared = self.preferences.clone();
        let recovery = self
            .settings_recovery_path
            .clone()
            .zip(self.settings_load_warning.clone());
        let display = display_capabilities::main_display();
        let (settings_width, settings_height) =
            settings_window_size(display.visible_width as f32, display.visible_height as f32);
        let settings_bounds =
            Bounds::centered(None, size(px(settings_width), px(settings_height)), cx);
        gpui_task::open_window_task(
            cx,
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(settings_bounds)),
                window_min_size: Some(size(
                    px(ui_design::SETTINGS_MIN_WIDTH),
                    px(ui_design::SETTINGS_MIN_HEIGHT),
                )),
                titlebar: Some(TitlebarOptions {
                    title: Some("Settings".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                let settings =
                    cx.new(|cx| settings::SettingsWindow::new(shared, recovery, window, cx));
                cx.new(|_| SettingsShell {
                    settings,
                    _bounds_subscription: None,
                })
            },
        )
    }

    fn attach_settings_observer(
        &mut self,
        handle: WindowHandle<SettingsShell>,
        cx: &mut Context<'_, Self>,
    ) {
        if let Ok(shell) = handle.read(cx) {
            let settings = shell.settings.clone();
            self.observe_settings(&settings, cx);
        }
        if let Some((id, title)) = self.pending_settings_highlight.take() {
            let _ = handle.update(cx, |shell, _, cx| {
                shell
                    .settings
                    .update(cx, |settings, cx| settings.highlight_group(id, title, cx));
            });
        }
        if runtime_probe::enabled() {
            runtime_probe::notify();
        }
    }

    fn show_settings(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(handle) = self.settings_handle.live_handle(cx) {
            let _ = handle.update(cx, |_, window, _| window.activate_window());
            if runtime_probe::enabled() {
                runtime_probe::notify();
            }
            return;
        }
        let Some(ticket) = self.settings_handle.begin_opening() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let open_task = this
                .update(cx, |this, cx| {
                    this.settings_handle
                        .is_ticket_active(ticket)
                        .then(|| this.build_settings_window_task(cx))
                })
                .ok()
                .flatten();
            let Some(open_task) = open_task else {
                return;
            };
            let result = open_task.await;
            let handled = this.update(cx, |this, cx| match &result {
                Ok(handle) => {
                    if this.settings_handle.finish_opening(ticket, *handle) {
                        this.attach_settings_observer(*handle, cx);
                    } else {
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                    }
                }
                Err(_) => {
                    let _ = this.settings_handle.fail_opening(ticket);
                }
            });
            if handled.is_err()
                && let Ok(handle) = result
            {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
        })
        .detach();
    }

    fn show_camera_controls(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(handle) = self.camera_controls_handle.live_handle(cx) {
            let _ = handle.update(cx, |_, window, _| window.activate_window());
            return;
        }
        let Some(ticket) = self.camera_controls_handle.begin_opening() else {
            return;
        };
        let supervisor = self.supervisor.clone();
        cx.spawn(async move |this, cx| {
            let open_task = this
                .update(cx, |this, cx| {
                    this.camera_controls_handle
                        .is_ticket_active(ticket)
                        .then(|| device_controls_ui::open_window_task(supervisor, cx))
                })
                .ok()
                .flatten();
            let Some(open_task) = open_task else {
                return;
            };
            let result = open_task.await;
            let handled = this.update(cx, |this, cx| match &result {
                Ok(handle) => {
                    if !this.camera_controls_handle.finish_opening(ticket, *handle) {
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                    }
                }
                Err(error) => {
                    let _ = this.camera_controls_handle.fail_opening(ticket);
                    eprintln!("Could not open camera controls: {error}");
                }
            });
            if handled.is_err()
                && let Ok(handle) = result
            {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
        })
        .detach();
    }

    fn palette_bench_darkening(&self) -> bool {
        self.preferences
            .lock()
            .map(|preferences| preferences.darken_bench_displays())
            .unwrap_or_else(|poisoned| poisoned.into_inner().darken_bench_displays())
    }

    fn palette_auto_setup_bench(&self) -> bool {
        self.preferences
            .lock()
            .map(|preferences| preferences.auto_setup_bench())
            .unwrap_or_else(|poisoned| poisoned.into_inner().auto_setup_bench())
    }

    fn palette_entries_for(
        &self,
        state: &command_palette::CommandPaletteState,
    ) -> Vec<command_palette::PaletteEntry> {
        command_palette::entries(
            &state.query,
            self.palette_bench_darkening(),
            self.palette_auto_setup_bench(),
            self.command_state.recording_active() == Some(true),
            self.supervisor.is_recording_preparation_active(),
        )
    }

    fn open_settings_group(
        &mut self,
        id: &'static str,
        title: &'static str,
        cx: &mut Context<'_, Self>,
    ) {
        self.pending_settings_highlight = Some((id, title));
        self.show_settings(cx);
        if let Some(handle) = self.settings_handle.live_handle(cx) {
            let _ = handle.update(cx, |shell, _, cx| {
                shell.settings.update(cx, |settings, cx| {
                    settings.highlight_group(id, title, cx);
                });
            });
            self.pending_settings_highlight = None;
        }
    }

    fn toggle_command_palette(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.command_palette.is_some() {
            self.command_palette = None;
            let focus_handle = self.focus_handle.clone();
            window.focus(&focus_handle, cx);
        } else {
            self.command_palette = Some(command_palette::CommandPaletteState::new());
            let focus_handle = self.command_palette_focus.clone();
            window.focus(&focus_handle, cx);
        }
        cx.notify();
    }

    fn activate_palette_entry(
        &mut self,
        action: command_palette::PaletteAction,
        cx: &mut Context<'_, Self>,
    ) {
        use command_palette::PaletteAction;
        match action {
            PaletteAction::OpenSettingsGroup(id, title) => {
                self.open_settings_group(id, title, cx);
            }
            PaletteAction::ToggleBenchDisplays => self.toggle_bench_displays(cx),
            PaletteAction::ToggleAutoSetupBench => {
                self.toggle_bench_section(BenchSectionToggle::MasterAutoSetup, cx)
            }
            PaletteAction::ToggleRecording => {
                if self.supervisor.is_recording_preparation_active() {
                    self.cancel_recording_preparation(cx);
                } else if self.command_state.recording_active() == Some(true) {
                    self.stop_recording(cx);
                } else {
                    let _ = self.start_recording(cx);
                }
            }
            PaletteAction::TogglePreview => self.toggle_preview(cx),
            PaletteAction::SetCentreView(view) => {
                self.centre_view = view;
            }
            PaletteAction::OpenCameraControls => self.show_camera_controls(cx),
            PaletteAction::FitPreview => self.fit_preview(cx),
            PaletteAction::ToggleRerun => self.toggle_rerun(cx),
        }
        self.command_palette = None;
        cx.notify();
    }

    fn activate_palette_entry_at(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        let Some(state) = self.command_palette.clone() else {
            return;
        };
        let palette_entries = self.palette_entries_for(&state);
        if let Some(entry) = palette_entries.get(index) {
            let action = entry.action;
            self.activate_palette_entry(action, cx);
        }
    }

    fn render_command_palette(
        &self,
        state: &command_palette::CommandPaletteState,
        palette_entries: &[command_palette::PaletteEntry],
        p: ui_design::Palette,
        cx: &Context<'_, Self>,
    ) -> Stateful<Div> {
        let rows: Vec<Stateful<Div>> = palette_entries
            .iter()
            .take(9)
            .enumerate()
            .map(|(index, entry)| {
                let selected = index == state.selected;
                let entry_title = entry.title;
                div()
                    .id(gpui::ElementId::Name(
                        format!("palette-entry-{index}").into(),
                    ))
                    .debug_selector(move || format!("palette-entry-{index}"))
                    .role(Role::Button)
                    .aria_label(entry_title.to_owned())
                    .aria_selected(selected)
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .cursor_pointer()
                    .when(selected, |row| {
                        row.bg(rgb(p.accent)).text_color(rgb(p.on_accent))
                    })
                    .when(!selected, |row| row.text_color(rgb(p.text)))
                    .child(
                        ui_design::single_line(entry_title.to_owned())
                            .font_weight(FontWeight::MEDIUM),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(rems(ui_design::CAPTION_TEXT_REM))
                            .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                            .text_color(rgb(if selected { p.on_accent } else { p.secondary }))
                            .child(entry.detail.clone()),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.activate_palette_entry_at(index, cx);
                        let focus_handle = this.focus_handle.clone();
                        window.focus(&focus_handle, cx);
                    }))
            })
            .collect();
        let query_text = state.query.clone();
        let query_empty = query_text.is_empty();
        let pane = design_controls::pane("command-palette", "Command palette", p)
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .id("command-palette-query")
                    .debug_selector(|| "command-palette-query".to_owned())
                    .role(Role::Label)
                    .aria_label("Command palette search")
                    .w_full()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_4()
                    .pt_3()
                    .pb_2()
                    .child(div().flex_none().text_color(rgb(p.secondary)).child("⌘K"))
                    .when(query_empty, |row| {
                        row.child(
                            div()
                                .min_w_0()
                                .text_color(rgb(p.secondary))
                                .child("Search settings and actions"),
                        )
                        .child(div().flex_none().text_color(rgb(p.accent)).child("▌"))
                    })
                    .when(!query_empty, |row| {
                        row.child(ui_design::single_line(query_text.clone()))
                            .child(div().flex_none().text_color(rgb(p.accent)).child("▌"))
                    }),
            )
            .child(div().px_4().child(ui_design::hairline(p)))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_2()
                    .children(rows)
                    .when(palette_entries.is_empty(), |list| {
                        list.child(
                            div()
                                .px_3()
                                .py_2()
                                .text_size(rems(ui_design::CAPTION_TEXT_REM))
                                .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                                .text_color(rgb(p.secondary))
                                .child("No matching commands."),
                        )
                    }),
            )
            .child(div().px_4().pb_3().child(design_controls::helper_text(
                "Use arrow keys, Enter and Esc.",
                p,
            )));
        div()
            .id("command-palette-backdrop")
            .debug_selector(|| "command-palette-backdrop".to_owned())
            .role(Role::Group)
            .aria_label("Command palette")
            .track_focus(&self.command_palette_focus)
            .absolute()
            .top_0()
            .right_0()
            .bottom_0()
            .left_0()
            .flex()
            .flex_col()
            .items_center()
            .p(rems(ui_design::VIEWPORT_INSET_REM))
            .bg(rgb(p.background).opacity(0.72))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.command_palette = None;
                let focus_handle = this.focus_handle.clone();
                window.focus(&focus_handle, cx);
                cx.notify();
            }))
            .child(div().w(rems(36.0)).flex_none().child(pane))
    }

    fn playback_shortcuts(&self) -> playback_shortcuts::PlaybackShortcuts {
        self.preferences
            .lock()
            .map(|settings| settings.playback_shortcuts().clone())
            .unwrap_or_default()
    }

    fn dispatch_playback_shortcut(
        &mut self,
        action: playback_shortcuts::PlaybackAction,
        cx: &mut Context<'_, Self>,
    ) {
        use playback_shortcuts::PlaybackAction;
        match action {
            PlaybackAction::ToggleLoop => self.toggle_replay_loop(cx),
            PlaybackAction::SetInPoint => self
                .replay_analysis
                .update(cx, |panel, cx| panel.request_set_in_point(cx)),
            PlaybackAction::SetOutPoint => self
                .replay_analysis
                .update(cx, |panel, cx| panel.request_set_out_point(cx)),
            PlaybackAction::ClearRange => self
                .replay_analysis
                .update(cx, |panel, cx| panel.request_clear_range(cx)),
            action => self
                .replay_analysis
                .update(cx, |panel, cx| panel.activate_playback_shortcut(action, cx)),
        }
    }

    fn fit_preview(&mut self, cx: &mut Context<'_, Self>) {
        self.preview_view.borrow_mut().reset();
        {
            let mut preferences = self
                .preferences
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Ok(changed) = preferences.changed(settings::SettingsChanges {
                fit_to_window: Some(true),
                ..Default::default()
            }) {
                *preferences = changed;
            }
        }
        let shared = self.preferences.clone();
        let preferences_path = self.preferences_path.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(
                    async move { settings::Settings::save_shared_to(&shared, &preferences_path) },
                )
                .await;
            if result.is_err() {
                let _ = this.update(cx, |this, cx| {
                    this.status =
                        "Couldn't save the preview setting. Open Settings to review it.".into();
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }

    fn zoom_preview(
        &mut self,
        factor: f32,
        anchor: Option<(f32, f32)>,
        cx: &mut Context<'_, Self>,
    ) {
        let mut view = self.preview_view.borrow_mut();
        let Some(bounds) = view.bounds else {
            return;
        };
        let Some(base) = view.base_rect(bounds) else {
            return;
        };
        let next_zoom = (view.zoom * factor).clamp(event_view::MIN_ZOOM, event_view::MAX_ZOOM);
        view.pan = anchor.map_or_else(
            || view.pan,
            |(x, y)| {
                event_view::pan_for_cursor(
                    base,
                    event_view::Viewport {
                        width: bounds.size.width.into(),
                        height: bounds.size.height.into(),
                    },
                    view.zoom,
                    view.pan,
                    next_zoom,
                    (x, y),
                )
            },
        );
        view.zoom = next_zoom;
        view.clamp();
        drop(view);
        cx.notify();
    }

    fn pan_preview(&mut self, dx: f32, dy: f32, cx: &mut Context<'_, Self>) {
        let mut view = self.preview_view.borrow_mut();
        view.pan.0 += dx;
        view.pan.1 += dy;
        view.clamp();
        drop(view);
        cx.notify();
    }

    fn reset_preview_view(&mut self) {
        self.preview_view.borrow_mut().reset();
        self.preview_focus_mode = false;
    }

    fn output_folder(&mut self, cx: &mut Context<'_, Self>) {
        let folder = match self.preferences.lock() {
            Ok(preferences) => preferences.output_dir().to_path_buf(),
            Err(_) => {
                self.status = "Settings are unavailable. Open Settings to review them.".into();
                cx.notify();
                return;
            }
        };
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { output_folder::open(folder) })
                .await;
            if let Err(error) = result {
                let _ = this.update(cx, |this, cx| {
                    this.status = format!(
                        "Couldn't open the recordings folder. {error} Check the destination in Settings."
                    );
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn copy_diagnostics(&self, cx: &mut App) {
        let s = self.supervisor.snapshot();
        let clusters = s.diagnostics.as_ref().map(|d| format!(
            "Acquisition: {} events, positive {}, negative {}, rate {} Hz, backlog {}, dropped {}, delivery {} ms.\nRecording: {:?}, {} bytes, {} events, {} triggers, finalized {}, error {}.\nPreview: frame {}, {} fps, {} ms accumulation, paused {}, skipped {}, processing {} ms.\nVisualization: {:?}, sampled {}, skipped {}, queue {} bytes, error {}.\n",
            display(d.acquisition.total_events), display(d.acquisition.positive_events), display(d.acquisition.negative_events), display(d.acquisition.total_rate_hz), display(d.acquisition.backlog), display(d.acquisition.dropped_packets), display(d.acquisition.delivery_latency_ms),
            d.recording.phase, display(d.recording.bytes_written), display(d.recording.events_written), display(d.recording.triggers_written), d.recording.finalized, d.recording.error.as_deref().unwrap_or("Unavailable"),
            display(d.preview.sequence), display(d.preview.fps), display(d.preview.accumulation_ms), d.preview.paused, display(d.preview.skipped_batches), display(d.preview.processing_ms),
            d.visualization.phase, display(d.visualization.sampled_events), display(d.visualization.skipped_batches), display(d.visualization.queue_bytes), d.visualization.error.as_deref().unwrap_or("Unavailable")
        )).unwrap_or_else(|| "Acquisition diagnostics: Unavailable.\nRecording diagnostics: Unavailable.\nPreview diagnostics: Unavailable.\nVisualization diagnostics: Unavailable.\n".into());
        let text = format!(
            "Source: {}\nPhase: {:?}\nOutput: {} bytes\nStatus: {}\n{}",
            self.source.label(),
            s.phase,
            s.output_bytes,
            s.message,
            clusters
        );
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    fn prepare_shutdown(&mut self) {
        self.pending_launch = None;
        self.provenance.cancel();
        self.camera_discovery.cancel();
        self.camera_discovery_task = None;
        self.idle_sleep_guard = None;
        self.idle_sleep_task = None;
    }

    fn close_when_stopped(&mut self, window: &mut Window, cx: &mut App, intent: ShutdownIntent) {
        self.prepare_shutdown();
        begin_close_when_stopped(
            self.supervisor.clone(),
            self.replay_analysis.read(cx).native_jobs(),
            &self.close_state,
            window,
            cx,
            intent,
            native_termination::WINDOW_CLOSE_TIMEOUT,
        );
    }

    fn handle_window_closed(&mut self, closed_id: gpui::WindowId) {
        if self
            .settings_handle
            .active_handle()
            .is_some_and(|handle| handle.window_id() == closed_id)
        {
            let _ = self.settings_handle.close();
        }
        if self
            .camera_controls_handle
            .active_handle()
            .is_some_and(|handle| handle.window_id() == closed_id)
        {
            let _ = self.camera_controls_handle.close();
        }
        if self
            .recording_context_handle
            .active_handle()
            .is_some_and(|handle| handle.window_id() == closed_id)
        {
            let _ = self.recording_context_handle.close();
        }
        if self
            .provenance
            .active_handle()
            .is_some_and(|handle| handle.window_id() == closed_id)
        {
            self.provenance.clear_handle();
        }
    }

    fn preview_is_paused(&self) -> bool {
        self.command_state.preview_paused() == Some(true)
    }

    fn sync_bench_displays(&self) {
        let required = self
            .preferences
            .lock()
            .map(|preferences| preferences.darken_bench_displays())
            .unwrap_or_else(|poisoned| poisoned.into_inner().darken_bench_displays());
        self.supervisor.set_bench_displays_required(required);
    }

    fn sync_bench_setup(&self) {
        let (targets, preset) = self
            .preferences
            .lock()
            .map(|preferences| {
                (
                    preferences.active_bench_targets(),
                    preferences.bench_preset(),
                )
            })
            .unwrap_or_else(|poisoned| {
                let preferences = poisoned.into_inner();
                (
                    preferences.active_bench_targets(),
                    preferences.bench_preset(),
                )
            });
        self.supervisor.set_bench_auto_setup(targets, preset);
    }

    fn toggle_bench_section(&mut self, section: BenchSectionToggle, cx: &mut Context<'_, Self>) {
        let updated = {
            let mut preferences = self
                .preferences
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let changes = match section {
                BenchSectionToggle::MasterAutoSetup => settings::SettingsChanges {
                    auto_setup_bench: Some(!preferences.auto_setup_bench()),
                    ..Default::default()
                },
                BenchSectionToggle::CameraConnect => settings::SettingsChanges {
                    auto_setup_camera_connect: Some(!preferences.auto_setup_camera_connect()),
                    ..Default::default()
                },
                BenchSectionToggle::HotPixelCalibration => settings::SettingsChanges {
                    auto_setup_hot_pixel_calibration: Some(
                        !preferences.auto_setup_hot_pixel_calibration(),
                    ),
                    ..Default::default()
                },
                BenchSectionToggle::Wavegen => settings::SettingsChanges {
                    auto_setup_wavegen: Some(!preferences.auto_setup_wavegen()),
                    ..Default::default()
                },
                BenchSectionToggle::Scope => settings::SettingsChanges {
                    auto_setup_scope: Some(!preferences.auto_setup_scope()),
                    ..Default::default()
                },
            };
            match preferences.changed(changes) {
                Ok(changed) => {
                    *preferences = changed;
                    true
                }
                Err(error) => {
                    self.status = format!("Couldn't update bench setup setting: {error}");
                    false
                }
            }
        };
        if !updated {
            cx.notify();
            return;
        }
        self.sync_bench_setup();
        match section {
            BenchSectionToggle::CameraConnect => self.reconcile_camera_auto_connect(cx),
            BenchSectionToggle::MasterAutoSetup | BenchSectionToggle::HotPixelCalibration => {
                let snapshot = self.supervisor.snapshot();
                self.reconcile_auto_calibration(&snapshot, cx);
            }
            BenchSectionToggle::Wavegen | BenchSectionToggle::Scope => {}
        }
        let shared = self.preferences.clone();
        let preferences_path = self.preferences_path.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(
                    async move { settings::Settings::save_shared_to(&shared, &preferences_path) },
                )
                .await;
            if result.is_err() {
                let _ = this.update(cx, |this, cx| {
                    this.status =
                        "Couldn't save the bench setup setting. Open Settings to review it.".into();
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }

    fn reconcile_auto_calibration(
        &mut self,
        snapshot: &Snapshot,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        let should_calibrate = self
            .preferences
            .lock()
            .map(|preferences| preferences.should_auto_calibrate_hot_pixels())
            .unwrap_or_else(|poisoned| poisoned.into_inner().should_auto_calibrate_hot_pixels());
        let current_session_generation = snapshot
            .configuration_state
            .as_ref()
            .map_or(0, |state| state.session_generation);
        let camera_running = self.source == Source::Camera
            && snapshot.source == Some(Source::Camera)
            && snapshot.phase == Phase::Running;
        if !should_calibrate || !camera_running {
            let _ = self
                .auto_calibration
                .transition(AutoCalibrationEvent::SessionReset);
            return false;
        }
        match self.auto_calibration {
            AutoCalibrationLifecycle::Requested {
                started_session_generation,
            } => {
                if !self.supervisor.calibrated_recording().is_active() {
                    let settled_generation =
                        current_session_generation.max(started_session_generation);
                    let _ = self
                        .auto_calibration
                        .transition(AutoCalibrationEvent::Settled {
                            session_generation: settled_generation,
                        });
                }
                false
            }
            AutoCalibrationLifecycle::Settled { .. } => false,
            AutoCalibrationLifecycle::Idle => {
                if self.close_state.borrow().blocks_actions()
                    || !snapshot.camera_ready
                    || current_session_generation == 0
                    || snapshot.device_capabilities.is_none()
                    || self.command_state.recording_active() == Some(true)
                    || !self.command_state.recording_can_start()
                    || self.supervisor.is_recording_preparation_active()
                    || self.supervisor.calibrated_recording().is_active()
                    || snapshot.hot_pixel.is_running()
                    || snapshot.pending_configuration_request.is_some()
                    || snapshot.pending_camera_reopen
                {
                    return false;
                }
                if snapshot.hot_pixel_calibration.is_current() {
                    let _ =
                        self.auto_calibration
                            .transition(AutoCalibrationEvent::AlreadyCurrent {
                                session_generation: current_session_generation,
                            });
                    return false;
                }
                let accumulation_ms = self
                    .preferences
                    .lock()
                    .map(|preferences| preferences.accumulation_ms())
                    .unwrap_or_else(|poisoned| poisoned.into_inner().accumulation_ms());
                match self.supervisor.start_calibrated_recording(
                    "auto-calibration-preview".into(),
                    accumulation_ms,
                    HotPixelMaskSelection::Detected,
                    true,
                    false,
                ) {
                    Ok(()) => {
                        let _ = self.auto_calibration.transition(
                            AutoCalibrationEvent::RequestStarted {
                                session_generation: current_session_generation,
                            },
                        );
                        self.status = "Auto-calibrating hot pixels for connected camera…".into();
                        self.arm_calibrated_recording_deadline(cx);
                        true
                    }
                    Err(error) => {
                        let _ =
                            self.auto_calibration
                                .transition(AutoCalibrationEvent::StartRejected {
                                    session_generation: current_session_generation,
                                });
                        self.status = format!("Auto hot-pixel calibration skipped: {error}");
                        true
                    }
                }
            }
        }
    }

    fn toggle_bench_displays(&mut self, cx: &mut Context<'_, Self>) {
        let darkened = {
            let mut preferences = self
                .preferences
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let next = !preferences.darken_bench_displays();
            match preferences.changed(settings::SettingsChanges {
                darken_bench_displays: Some(next),
                ..Default::default()
            }) {
                Ok(changed) => {
                    *preferences = changed;
                    next
                }
                Err(_) => preferences.darken_bench_displays(),
            }
        };
        self.supervisor.set_bench_displays_required(darkened);
        let shared = self.preferences.clone();
        let preferences_path = self.preferences_path.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(
                    async move { settings::Settings::save_shared_to(&shared, &preferences_path) },
                )
                .await;
            if result.is_err() {
                let _ = this.update(cx, |this, cx| {
                    this.status =
                        "Couldn't save the bench display setting. Open Settings to review it."
                            .into();
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }

    fn toggle_voice_commands(&mut self, cx: &mut Context<'_, Self>) {
        {
            let mut preferences = self
                .preferences
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let next = !preferences.voice_commands();
            if let Ok(changed) = preferences.changed(settings::SettingsChanges {
                voice_commands: Some(next),
                ..Default::default()
            }) {
                *preferences = changed;
            }
        }
        let shared = self.preferences.clone();
        let preferences_path = self.preferences_path.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(
                    async move { settings::Settings::save_shared_to(&shared, &preferences_path) },
                )
                .await;
            if result.is_err() {
                let _ = this.update(cx, |this, cx| {
                    this.status =
                        "Couldn't save the voice commands setting. Open Settings to review it."
                            .into();
                    cx.notify();
                });
            }
        })
        .detach();
        self.sync_voice_listener(VoiceListenerTrigger::Explicit);
        cx.notify();
    }

    fn sync_voice_listener(&mut self, trigger: VoiceListenerTrigger) {
        let enabled = self
            .preferences
            .lock()
            .map(|preferences| preferences.voice_commands())
            .unwrap_or_else(|poisoned| poisoned.into_inner().voice_commands());
        let lifecycle = std::mem::replace(
            &mut self.voice_listener,
            VoiceListenerLifecycle::Stopped { next_generation: 1 },
        );
        self.voice_listener = match lifecycle {
            VoiceListenerLifecycle::Stopped { next_generation } => {
                if enabled && trigger == VoiceListenerTrigger::Explicit {
                    self.spawn_voice_listener(next_generation)
                } else {
                    VoiceListenerLifecycle::Stopped { next_generation }
                }
            }
            VoiceListenerLifecycle::Running {
                generation,
                stop,
                child_pid,
                handle,
            } => {
                if handle.is_finished() {
                    match trigger {
                        VoiceListenerTrigger::Explicit if enabled => {
                            self.spawn_voice_listener(generation + 1)
                        }
                        _ => VoiceListenerLifecycle::Stopped {
                            next_generation: generation + 1,
                        },
                    }
                } else if enabled {
                    VoiceListenerLifecycle::Running {
                        generation,
                        stop,
                        child_pid,
                        handle,
                    }
                } else {
                    stop.store(true, std::sync::atomic::Ordering::SeqCst);
                    voice_commands::wake_voice_listener(&self.voice_window_gate);
                    voice_commands::kill_child_in_slot(&child_pid);
                    VoiceListenerLifecycle::Stopping {
                        generation,
                        stop,
                        child_pid,
                        handle,
                    }
                }
            }
            VoiceListenerLifecycle::Stopping {
                generation,
                stop,
                child_pid,
                handle,
            } => {
                if handle.is_finished() {
                    if enabled {
                        self.spawn_voice_listener(generation + 1)
                    } else {
                        VoiceListenerLifecycle::Stopped {
                            next_generation: generation + 1,
                        }
                    }
                } else {
                    VoiceListenerLifecycle::Stopping {
                        generation,
                        stop,
                        child_pid,
                        handle,
                    }
                }
            }
        };
    }

    fn spawn_voice_listener(&mut self, generation: u64) -> VoiceListenerLifecycle {
        {
            let mut status = self
                .voice_listener_status
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *status = voice_commands::VoiceListenerStatus::Listening;
        }
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let child_pid = std::sync::Arc::new(std::sync::Mutex::new(None));
        let thread_stop = stop.clone();
        let thread_child_pid = child_pid.clone();
        let thread_gate = self.voice_window_gate.clone();
        let status = self.voice_listener_status.clone();
        let queue = self.bridge_command_queue.clone();
        let hex_binary = voice_commands::hex_binary();
        let spawned = std::thread::Builder::new()
            .name("voice-listener".into())
            .spawn(move || {
                let _ = voice_commands::listen_loop(
                    &hex_binary,
                    &thread_stop,
                    &status,
                    &thread_gate,
                    &thread_child_pid,
                    move |intent| {
                        drop(queue.enqueue(intent.bridge_command()));
                        Ok("queued".to_owned())
                    },
                    |_transcript| {},
                );
            });
        match spawned {
            Ok(handle) => VoiceListenerLifecycle::Running {
                generation,
                stop,
                child_pid,
                handle,
            },
            Err(error) => {
                let mut status = self
                    .voice_listener_status
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                *status = voice_commands::VoiceListenerStatus::Failed(format!(
                    "failed to start voice listener: {error}"
                ));
                VoiceListenerLifecycle::Stopped {
                    next_generation: generation + 1,
                }
            }
        }
    }

    fn sync_agent_bridge(&mut self) {
        let socket_path = agent_bridge::socket_path_from_env().or_else(|| {
            let developer = self
                .preferences
                .lock()
                .map(|preferences| preferences.developer_mode())
                .unwrap_or_else(|poisoned| poisoned.into_inner().developer_mode());
            developer.then(|| {
                std::env::temp_dir()
                    .join("prophesee-capture-agent")
                    .join("bridge.sock")
            })
        });
        match socket_path {
            Some(path) if self.agent_bridge.is_none() => {
                match agent_bridge::AgentBridge::start(
                    self.supervisor.clone(),
                    path,
                    self.bridge_command_queue.clone(),
                ) {
                    Ok(bridge) => {
                        let socket_path = bridge.socket_path().to_path_buf();
                        self.agent_bridge = Some(bridge);
                        self.status =
                            format!("Agent bridge listening on {}", socket_path.display());
                    }
                    Err(error) => {
                        self.status = format!("Agent bridge unavailable: {error}");
                    }
                }
            }
            None if self.agent_bridge.is_some() => {
                self.agent_bridge = None;
            }
            _ => {}
        }
    }

    fn execute_bridge_command(
        &mut self,
        command: agent_bridge::BridgeCommand,
        cx: &mut Context<'_, Self>,
    ) -> (bool, String) {
        use agent_bridge::BridgeCommand;
        match command {
            BridgeCommand::PausePreview => match self.command_state.preview_paused() {
                Some(true) => (false, "preview is already paused".into()),
                Some(false) => {
                    if self.command_state.preview_pending() {
                        (false, "preview command already pending".into())
                    } else {
                        self.toggle_preview(cx);
                        (true, "preview pause requested".into())
                    }
                }
                None => (false, "preview status isn't available yet".into()),
            },
            BridgeCommand::ResumePreview => match self.command_state.preview_paused() {
                Some(false) => (false, "preview is already running".into()),
                Some(true) => {
                    if self.command_state.preview_pending() {
                        (false, "preview command already pending".into())
                    } else {
                        self.toggle_preview(cx);
                        (true, "preview resume requested".into())
                    }
                }
                None => (false, "preview status isn't available yet".into()),
            },
            BridgeCommand::StartRerunStream => match self.command_state.rerun_command_target() {
                Some((_, true)) => {
                    self.toggle_rerun(cx);
                    (true, "rerun stream requested".into())
                }
                Some(_) => (false, "rerun stream is already enabled".into()),
                None => (false, "rerun stream is unavailable".into()),
            },
            BridgeCommand::StopRerunStream => match self.command_state.rerun_command_target() {
                Some((_, false)) => {
                    self.toggle_rerun(cx);
                    (true, "rerun stream stop requested".into())
                }
                Some(_) => (false, "rerun stream is not enabled".into()),
                None => (false, "rerun stream is unavailable".into()),
            },
            BridgeCommand::StartRecording => {
                if self.source == Source::Replay
                    || !matches!(self.supervisor.snapshot().phase, Phase::Running)
                    || !self.command_state.recording_can_start()
                    || self.supervisor.is_recording_preparation_active()
                    || self.supervisor.calibrated_recording().is_active()
                {
                    (false, "recording cannot start in the current state".into())
                } else {
                    match self.start_recording(cx) {
                        Ok(message) => (true, message),
                        Err(message) => (false, message),
                    }
                }
            }
            BridgeCommand::StopRecording => {
                if self.command_state.recording_phase()
                    == Some(capture_protocol::wire::RecordingPhase::Recording)
                    && !self.command_state.recording_pending()
                {
                    self.stop_recording(cx);
                    (true, "recording stop requested".into())
                } else {
                    (false, "no active recording".into())
                }
            }
        }
    }

    fn spawn_bridge_pump(&mut self, cx: &mut Context<'_, Self>) {
        let queue = self.bridge_command_queue.clone();
        cx.spawn(async move |this, cx| {
            let mut tick = 0u32;
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(100))
                    .await;
                tick = tick.wrapping_add(1);
                let harvest_due = tick % 3 == 0;
                let pending: Vec<_> = std::iter::from_fn(|| queue.take_next()).collect();
                if pending.is_empty() && !harvest_due {
                    continue;
                }
                let updated = this.update(cx, |this, cx| {
                    for queued in pending {
                        let (accepted, message) = this.execute_bridge_command(queued.command, cx);
                        if !accepted {
                            this.status = message.clone();
                        }
                        queued.complete(accepted, message);
                    }
                    if harvest_due {
                        this.harvest_agent_bridge();
                    }
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn harvest_agent_bridge(&self) {
        let Some(bridge) = &self.agent_bridge else {
            return;
        };
        let discovery = match self.camera_discovery.state() {
            camera_discovery::CameraDiscoveryState::Unknown => {
                Some(agent_bridge::CachedDiscovery::new(
                    agent_bridge::BridgeDiscoveryState::Unknown,
                    None,
                    Vec::new(),
                ))
            }
            camera_discovery::CameraDiscoveryState::Searching => {
                Some(agent_bridge::CachedDiscovery::new(
                    agent_bridge::BridgeDiscoveryState::Searching,
                    None,
                    Vec::new(),
                ))
            }
            camera_discovery::CameraDiscoveryState::Detected(cameras) => {
                Some(agent_bridge::CachedDiscovery::new(
                    agent_bridge::BridgeDiscoveryState::Detected,
                    None,
                    cameras
                        .iter()
                        .map(|camera| agent_bridge::CachedCamera {
                            display_name: camera.display_name.clone(),
                            serial: camera.serial.known().map(str::to_owned),
                            usb_speed: match camera.speed {
                                native_camera::CameraUsbSpeed::Unknown => {
                                    agent_bridge::BridgeUsbSpeed::Unknown
                                }
                                native_camera::CameraUsbSpeed::Low => {
                                    agent_bridge::BridgeUsbSpeed::Low
                                }
                                native_camera::CameraUsbSpeed::Full => {
                                    agent_bridge::BridgeUsbSpeed::Full
                                }
                                native_camera::CameraUsbSpeed::High => {
                                    agent_bridge::BridgeUsbSpeed::High
                                }
                                native_camera::CameraUsbSpeed::Super => {
                                    agent_bridge::BridgeUsbSpeed::Super
                                }
                                native_camera::CameraUsbSpeed::SuperPlus => {
                                    agent_bridge::BridgeUsbSpeed::SuperPlus
                                }
                            },
                            supported: matches!(
                                camera.support,
                                native_camera::CameraSupport::Supported
                            ),
                        })
                        .collect(),
                ))
            }
            camera_discovery::CameraDiscoveryState::NotFound => {
                Some(agent_bridge::CachedDiscovery::new(
                    agent_bridge::BridgeDiscoveryState::NotFound,
                    None,
                    Vec::new(),
                ))
            }
            camera_discovery::CameraDiscoveryState::Failed(message) => {
                Some(agent_bridge::CachedDiscovery::new(
                    agent_bridge::BridgeDiscoveryState::Failed,
                    Some(message.clone()),
                    Vec::new(),
                ))
            }
        };
        let (sequence, positive, negative) = self.paint_evidence.get();
        let paint = (sequence > 0).then(|| {
            let frame = self
                .supervisor
                .snapshot()
                .frame
                .filter(|frame| frame.sequence == sequence);
            match &frame {
                Some(frame) => agent_bridge::PaintEvidence::from_preview_frame(frame),
                None => agent_bridge::PaintEvidence::new(sequence, 0, positive, negative),
            }
        });
        bridge.set_harvest(discovery, paint);
    }

    fn toggle_preview(&mut self, cx: &mut Context<'_, Self>) {
        let Some(paused) = self.command_state.preview_paused() else {
            self.status = "Preview status isn't available yet. Wait for the preview to start, then try again.".into();
            cx.notify();
            return;
        };
        if self.command_state.preview_pending() {
            return;
        }
        let target = !paused;
        let command = if target {
            capture_protocol::UiCommand::PausePreview
        } else {
            capture_protocol::UiCommand::ResumePreview
        };
        match self.supervisor.command(command, String::new(), 0) {
            Ok(()) => {
                if let Err(error) = self.command_state.request_preview(target) {
                    self.status = format!("Preview command was not queued: {error}. Try again.");
                }
            }
            Err(error) => self.command_state.reject_preview(&error),
        }
        cx.notify();
    }

    fn toggle_telemetry_details(&mut self, cx: &mut Context<'_, Self>) {
        self.show_telemetry_details = !self.show_telemetry_details;
        cx.notify();
    }

    fn toggle_error_details(&mut self, cx: &mut Context<'_, Self>) {
        self.show_error_details = !self.show_error_details;
        cx.notify();
    }

    fn retry_camera(&mut self, cx: &mut Context<'_, Self>) {
        self.show_error_details = false;
        self.show_session_details = false;
        self.begin(Source::Camera, None, cx);
    }

    fn copy_session_error_details(&self, cx: &mut App) {
        let snapshot = self.supervisor.snapshot();
        if let Some(diagnostic) =
            session_diagnostics::SessionDiagnostic::primary(&snapshot.session_errors)
        {
            cx.write_to_clipboard(ClipboardItem::new_string(diagnostic.copy_text()));
        }
    }

    fn sync_idle_sleep_guard(&mut self, cx: &mut Context<'_, Self>) {
        if self.command_state.recording_active() != Some(true) {
            self.idle_sleep_guard = None;
            self.idle_sleep_task = None;
            return;
        }
        if self.idle_sleep_guard.is_some() || self.idle_sleep_task.is_some() {
            return;
        }
        self.idle_sleep_task = Some(cx.spawn(async move |this, cx| {
            let task = cx.update(|cx| cx.prevent_idle_sleep("Recording in progress"));
            let guard = task.await;
            let _ = this.update(cx, |this, _| {
                if let Ok(guard) = guard
                    && this.command_state.recording_active() == Some(true)
                {
                    this.idle_sleep_guard = Some(guard);
                }
                this.idle_sleep_task = None;
            });
        }));
    }

    fn start_recording(&mut self, cx: &mut Context<'_, Self>) -> Result<String, String> {
        if self.reject_during_close(cx) {
            return Err("Capture is closing.".into());
        }
        if self.supervisor.is_recording_preparation_active() {
            let message = "Recording preparation is already in progress.".to_owned();
            self.command_state.reject_recording(&message);
            self.status = message.clone();
            cx.notify();
            return Err(message);
        }
        if self.supervisor.calibrated_recording().is_active() {
            let message = "Wait for hot-pixel calibration to finish or cancel it first.".to_owned();
            self.command_state.reject_recording(&message);
            self.status = message.clone();
            cx.notify();
            return Err(message);
        }
        let snapshot = self.supervisor.snapshot();
        if !matches!(snapshot.phase, Phase::Running) || !self.command_state.recording_can_start() {
            let message = "Start the preview before recording.".to_owned();
            self.command_state.reject_recording(&message);
            self.status = message.clone();
            cx.notify();
            return Err(message);
        }
        let prefs = self
            .preferences
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let started_at = match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(started_at) => started_at,
            Err(error) => {
                let message = format!(
                    "Recording was not started: the system clock is invalid ({error}). Set the clock, then try again."
                );
                self.command_state.reject_recording(&message);
                self.status = message.clone();
                cx.notify();
                return Err(message);
            }
        };
        let output = self.pending_recording_path.clone().unwrap_or_else(|| {
            recording_policy::session_stem(prefs.output_dir(), started_at).with_extension("mcap")
        });
        if output.exists() {
            let message = format!(
                "A file already exists at {}. Choose another recording name.",
                output.display()
            );
            self.command_state.reject_recording(&message);
            self.status = message.clone();
            cx.notify();
            return Err(message);
        }
        let output_path = output.display().to_string();
        let outcome = match self.source {
            Source::Camera | Source::Synthetic => {
                let plan = RecordingPreparationPlan {
                    calibrate_hot_pixels: self.source == Source::Camera
                        && prefs.should_auto_calibrate_hot_pixels(),
                    darken_displays: prefs.darken_bench_displays(),
                    instrument_targets: prefs.active_bench_targets(),
                    preset: prefs.bench_preset(),
                };
                if plan.requires_async_preparation() {
                    let context = RecordingPreparationContext {
                        destination: output_path.clone(),
                        accumulation_ms: prefs.accumulation_ms(),
                        recording_context: snapshot.recording_context.clone(),
                    };
                    match self.supervisor.start_prepared_recording(context, plan) {
                        Ok(()) => {
                            self.pending_recording_path = None;
                            self.inline_name_edit.cancel();
                            self.output_path = output;
                            if self.supervisor.is_recording_preparation_active() {
                                self.status = self
                                    .recording_preparation_status()
                                    .unwrap_or_else(|| "Preparing bench instruments…".into());
                                self.arm_recording_preparation_deadline(cx);
                                self.arm_calibrated_recording_deadline(cx);
                                Ok("recording preparation started".into())
                            } else if let Err(error) =
                                self.command_state.request_recording_start(output_path)
                            {
                                let message = format!(
                                    "Recording command was not queued: {error}. Try again."
                                );
                                self.command_state.reject_recording(&message);
                                self.status = message.clone();
                                Err(message)
                            } else {
                                Ok("recording start requested".into())
                            }
                        }
                        Err(error) => {
                            self.command_state.reject_recording(&error);
                            self.status = error.clone();
                            Err(error)
                        }
                    }
                } else {
                    match self
                        .supervisor
                        .start_recording(output_path.clone(), prefs.accumulation_ms())
                    {
                        Ok(()) => {
                            self.pending_recording_path = None;
                            self.inline_name_edit.cancel();
                            self.output_path = output;
                            if let Err(error) =
                                self.command_state.request_recording_start(output_path)
                            {
                                let message = format!(
                                    "Recording command was not queued: {error}. Try again."
                                );
                                self.command_state.reject_recording(&message);
                                self.status = message.clone();
                                Err(message)
                            } else {
                                Ok("recording start requested".into())
                            }
                        }
                        Err(error) => {
                            self.command_state.reject_recording(&error);
                            Err(error)
                        }
                    }
                }
            }
            Source::Replay => {
                let message = "Recording is unavailable during replay.".to_owned();
                self.command_state.reject_recording(&message);
                self.status = message.clone();
                Err(message)
            }
        };
        cx.notify();
        outcome
    }

    fn begin_pending_recording_name(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.close_state.borrow().blocks_actions() {
            return;
        }
        if matches!(
            self.command_state.recording_phase(),
            Some(
                capture_protocol::wire::RecordingPhase::Starting
                    | capture_protocol::wire::RecordingPhase::Recording
                    | capture_protocol::wire::RecordingPhase::Flushing
            )
        ) {
            self.status = "Stop Recording before choosing another name.".into();
            cx.notify();
            return;
        }
        let prefs = self
            .preferences
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let suggested = self
            .pending_recording_path
            .as_ref()
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| {
                let started_at = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default();
                recording_policy::session_stem(prefs.output_dir(), started_at)
                    .with_extension("mcap")
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "recording.mcap".into())
            });
        self.open_inline_name_edit(InlineNameTarget::NextRecording, suggested, window, cx);
    }

    fn begin_loaded_recording_rename(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.source != Source::Replay {
            self.status = "Open a recording before renaming it.".into();
            cx.notify();
            return;
        }
        if matches!(
            self.supervisor.snapshot().phase,
            Phase::Starting | Phase::Stopping
        ) {
            self.status = "Wait for replay to finish loading or stopping.".into();
            cx.notify();
            return;
        }
        let Some(current) = self.replay_selection.display_path().map(Path::to_path_buf) else {
            return;
        };
        let initial = inline_name_edit::display_file_name(&current);
        self.open_inline_name_edit(InlineNameTarget::LoadedRecording, initial, window, cx);
    }

    fn open_inline_name_edit(
        &mut self,
        target: InlineNameTarget,
        initial: String,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let input = cx.new(|cx| ContextTextInput::new(target.input_label(), initial.clone(), cx));
        input.update(cx, |input, cx| {
            input.select_range(inline_name_edit::stem_byte_range(&initial), cx)
        });
        let subscriptions = vec![
            cx.subscribe(
                &input,
                |this, _, event: &ContextTextInputEvent, cx| match event {
                    ContextTextInputEvent::Submit(text) => {
                        this.commit_inline_name(text.clone(), cx)
                    }
                    ContextTextInputEvent::Cancel => this.cancel_inline_name(cx),
                },
            ),
            cx.observe(&input, |this, input, cx| {
                if !input.read(cx).has_error() && this.inline_name_edit.error().is_some() {
                    this.inline_name_edit.clear_error();
                    cx.notify();
                }
            }),
        ];
        self.inline_name_edit = InlineNameEditState::begin(
            target,
            InlineNameSession {
                input: input.clone(),
                _subscriptions: subscriptions,
            },
        );
        window.focus(&input.focus_handle(cx), cx);
        cx.notify();
    }

    fn commit_inline_name(&mut self, typed: String, cx: &mut Context<'_, Self>) {
        let Some(target) = self.inline_name_edit.target() else {
            return;
        };
        let Some(input) = self
            .inline_name_edit
            .payload()
            .map(|session| session.input.clone())
        else {
            return;
        };
        match target {
            InlineNameTarget::LoadedRecording => {
                let Some(current) = self.replay_selection.display_path().map(Path::to_path_buf)
                else {
                    self.reject_inline_name(
                        &input,
                        "Open a recording before renaming it.".into(),
                        cx,
                    );
                    return;
                };
                let destination =
                    match inline_name_edit::resolve_rename_destination(&current, &typed) {
                        Ok(destination) => destination,
                        Err(error) => {
                            self.reject_inline_name(&input, error.message(), cx);
                            return;
                        }
                    };
                if inline_name_edit::same_file(&destination, &current) {
                    self.inline_name_edit.finish();
                    cx.notify();
                    return;
                }
                match self.apply_recording_rename(current, destination, cx) {
                    RecordingRenameOutcome::Applied => {
                        self.inline_name_edit.finish();
                    }
                    RecordingRenameOutcome::Rejected => {
                        let message = self.status.clone();
                        self.reject_inline_name(&input, message, cx);
                        return;
                    }
                }
            }
            InlineNameTarget::NextRecording => {
                let prefs = self
                    .preferences
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                let destination = match inline_name_edit::resolve_pending_destination(
                    prefs.output_dir(),
                    &typed,
                    self.pending_recording_path.as_deref(),
                ) {
                    Ok(destination) => destination,
                    Err(error) => {
                        self.reject_inline_name(&input, error.message(), cx);
                        return;
                    }
                };
                let name = destination
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| destination.display().to_string());
                self.pending_recording_path = Some(destination);
                self.inline_name_edit.finish();
                self.status = format!("Next recording will be saved as {name}.");
            }
        }
        cx.notify();
    }

    fn reject_inline_name(
        &mut self,
        input: &Entity<ContextTextInput>,
        message: String,
        cx: &mut Context<'_, Self>,
    ) {
        input.update(cx, |input, cx| input.set_error(Some(message.clone()), cx));
        self.inline_name_edit.set_error(message.clone());
        self.status = message;
        cx.notify();
    }

    fn cancel_inline_name(&mut self, cx: &mut Context<'_, Self>) {
        if self.inline_name_edit.cancel().is_some() {
            cx.notify();
        }
    }

    fn apply_recording_rename(
        &mut self,
        current: PathBuf,
        destination: PathBuf,
        cx: &mut Context<'_, Self>,
    ) -> RecordingRenameOutcome {
        if self.replay_analysis.read(cx).export_active() {
            self.status =
                "Wait for the clip export to finish before renaming the recording.".into();
            return RecordingRenameOutcome::Rejected;
        }
        let destination = normalize_mcap_destination(destination);
        if self.replay_selection.source_kind() == Some(replay_selection::ReplaySourceKind::RawEvt3)
        {
            let Some(current) = self.replay_selection.evidence_path().map(Path::to_path_buf) else {
                self.status = "The raw recording is no longer loaded. Reopen it.".into();
                return RecordingRenameOutcome::Rejected;
            };
            let raw_destination = destination.with_extension("evt3");
            if inline_name_edit::same_file(&raw_destination, &current) {
                return RecordingRenameOutcome::Applied;
            }
            if raw_destination.exists() {
                self.status = format!(
                    "Raw evidence already exists at {}. Choose another name.",
                    raw_destination.display()
                );
                return RecordingRenameOutcome::Rejected;
            }
            let sidecar = prophesee_events::raw_evt3::checkpoint_sidecar_path(&current);
            let sidecar_destination =
                prophesee_events::raw_evt3::checkpoint_sidecar_path(&raw_destination);
            if sidecar.is_file() && sidecar_destination.exists() {
                self.status = format!(
                    "Checkpoint evidence already exists at {}. Choose another name.",
                    sidecar_destination.display()
                );
                return RecordingRenameOutcome::Rejected;
            }
            let mut errors = Vec::new();
            if let Err(error) = std::fs::rename(&current, &raw_destination) {
                errors.push(format!("raw EVT3: {error}"));
            }
            if sidecar.is_file()
                && let Err(error) = std::fs::rename(&sidecar, &sidecar_destination)
            {
                errors.push(format!("checkpoint sidecar: {error}"));
            }
            if !errors.is_empty() {
                self.status = format!(
                    "The recording was partly renamed: {}. Check both names before continuing.",
                    errors.join(". ")
                );
                return RecordingRenameOutcome::Rejected;
            }
            if let Err(error) = self
                .replay_selection
                .relocate_source(raw_destination.clone())
            {
                self.status = error.to_string();
                return RecordingRenameOutcome::Rejected;
            }
            self.output_path = raw_destination;
            if let Some(cache) = self.replay_selection.path().map(Path::to_path_buf) {
                self.replay_analysis.update(cx, |panel, cx| {
                    panel.set_native_source_path(Some(cache), cx);
                });
            }
            self.status = format!(
                "Renamed recording to {}.",
                destination
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| destination.display().to_string())
            );
            return RecordingRenameOutcome::Applied;
        }

        if inline_name_edit::same_file(&destination, &current) {
            return RecordingRenameOutcome::Applied;
        }
        if destination.exists() {
            self.status = format!(
                "A file already exists at {}. Choose another name.",
                destination.display()
            );
            return RecordingRenameOutcome::Rejected;
        }
        let raw = current.with_extension("evt3");
        let raw_destination = destination.with_extension("evt3");
        let sidecar = prophesee_events::raw_evt3::checkpoint_sidecar_path(&current);
        let sidecar_destination = prophesee_events::raw_evt3::checkpoint_sidecar_path(&destination);
        if raw.is_file() && raw_destination.exists() {
            self.status = format!(
                "Raw evidence already exists at {}. Choose another name.",
                raw_destination.display()
            );
            return RecordingRenameOutcome::Rejected;
        }
        if sidecar.is_file() && sidecar_destination.exists() {
            self.status = format!(
                "Checkpoint evidence already exists at {}. Choose another name.",
                sidecar_destination.display()
            );
            return RecordingRenameOutcome::Rejected;
        }
        let mut errors = Vec::new();
        if raw.is_file()
            && let Err(error) = std::fs::rename(&raw, &raw_destination)
        {
            errors.push(format!("raw evidence: {error}"));
        }
        if let Err(error) = std::fs::rename(&current, &destination) {
            errors.push(format!("MCAP: {error}"));
        }
        if sidecar.is_file()
            && let Err(error) = std::fs::rename(&sidecar, &sidecar_destination)
        {
            errors.push(format!("checkpoint sidecar: {error}"));
        }
        if !errors.is_empty() {
            self.status = format!(
                "The recording was partly renamed: {}. Check both names before continuing.",
                errors.join(". ")
            );
            return RecordingRenameOutcome::Rejected;
        }
        match replay_selection::ReplayRequest::validate(destination.clone()) {
            Ok(request) => {
                self.replay_selection.load(request);
                self.output_path = destination.clone();
                self.replay_analysis.update(cx, |panel, cx| {
                    panel.relocate_source(destination.clone(), cx);
                });
                self.status = format!(
                    "Renamed recording to {}.",
                    destination
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| destination.display().to_string())
                );
                RecordingRenameOutcome::Applied
            }
            Err(error) => {
                self.status = format!("The recording was renamed but is not a valid MCAP: {error}");
                RecordingRenameOutcome::Rejected
            }
        }
    }

    fn start_calibration(&mut self, cx: &mut Context<'_, Self>) {
        if self.reject_during_close(cx) {
            return;
        }
        if !matches!(self.supervisor.snapshot().phase, Phase::Running)
            || !self.command_state.recording_can_start()
        {
            self.status = "Start the camera preview before calibrating.".into();
            cx.notify();
            return;
        }
        let prefs = self
            .preferences
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let started_at = match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(started_at) => started_at,
            Err(error) => {
                self.status = format!(
                    "Calibration was not started: the system clock is invalid ({error}). Set the clock, then try again."
                );
                cx.notify();
                return;
            }
        };
        let destination = self.pending_recording_path.clone().unwrap_or_else(|| {
            recording_policy::session_stem(prefs.output_dir(), started_at).with_extension("mcap")
        });
        if destination.exists() {
            self.status = format!(
                "A file already exists at {}. Choose another recording name.",
                destination.display()
            );
            cx.notify();
            return;
        }
        match self.supervisor.start_calibrated_recording(
            destination.display().to_string(),
            prefs.accumulation_ms(),
            HotPixelMaskSelection::Detected,
            true,
            false,
        ) {
            Ok(()) => {
                self.pending_recording_path = None;
                self.inline_name_edit.cancel();
                self.status = "Measuring hot pixels…".into();
                self.arm_calibrated_recording_deadline(cx);
            }
            Err(error) => {
                self.status = format!("Calibration was not started: {error}");
            }
        }
        cx.notify();
    }

    fn calibrated_recording_status(&self) -> Option<String> {
        let state = self.supervisor.calibrated_recording();
        match state.stage() {
            CalibratedRecordingStage::Idle => None,
            CalibratedRecordingStage::Baseline
            | CalibratedRecordingStage::Apply
            | CalibratedRecordingStage::Reopen
            | CalibratedRecordingStage::Verification
            | CalibratedRecordingStage::RecordingStart => Some(format!(
                "Calibrating hot pixels: {} in progress. Recording stays off until it finishes or is cancelled.",
                state.stage().label()
            )),
            CalibratedRecordingStage::Completed => {
                Some(if state.plan().is_some_and(|plan| plan.start_recording) {
                    "Hot-pixel mask applied and verified. Recording start submitted.".into()
                } else {
                    "Hot-pixel mask applied and verified. Recording is ready.".into()
                })
            }
            CalibratedRecordingStage::Failed => state
                .failure()
                .map(process_supervisor::CalibratedRecordingFailure::copy)
                .or_else(|| Some("Hot-pixel calibration failed.".into())),
            CalibratedRecordingStage::Cancelled => state
                .cancellation()
                .map(process_supervisor::CalibratedRecordingCancellation::copy)
                .or_else(|| Some("Hot-pixel calibration was cancelled.".into())),
        }
    }

    fn advance_calibrated_recording(&mut self, cx: &mut Context<'_, Self>) {
        let before = self.supervisor.calibrated_recording();
        if before.is_active() {
            let advance = self.supervisor.advance_calibrated_recording();
            let after = self.supervisor.calibrated_recording();
            self.arm_calibrated_recording_deadline(cx);
            if before.stage() != after.stage() {
                self.status = self
                    .calibrated_recording_status()
                    .unwrap_or_else(|| "Calibrating hot pixels…".into());
                cx.notify();
            }
            if let CalibratedRecordingAdvance::Failed(failure) = &advance {
                self.status = failure.copy();
                cx.notify();
            }
            if matches!(advance, CalibratedRecordingAdvance::Completed) {
                self.status = self
                    .calibrated_recording_status()
                    .unwrap_or_else(|| "Hot-pixel calibration completed.".into());
                cx.notify();
            }
        } else {
            self.arm_calibrated_recording_deadline(cx);
        }
    }

    fn arm_calibrated_recording_deadline(&mut self, cx: &mut Context<'_, Self>) {
        let state = self.supervisor.calibrated_recording();
        let Some((generation, remaining)) = state.baseline_deadline() else {
            self.calibrated_recording_deadline = None;
            self.calibrated_recording_deadline_generation = None;
            return;
        };
        if self.calibrated_recording_deadline_generation == Some(generation) {
            return;
        }
        self.calibrated_recording_deadline_generation = Some(generation);
        self.calibrated_recording_deadline = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(remaining.max(Duration::from_millis(10)))
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.supervisor.is_recording_preparation_active() {
                    let _ = view.advance_recording_preparation(cx);
                } else {
                    view.advance_calibrated_recording(cx);
                }
            });
        }));
    }

    fn recording_preparation_status(&self) -> Option<String> {
        let state = self.supervisor.recording_preparation();
        match &state {
            RecordingPreparationSnapshot::Idle => None,
            RecordingPreparationSnapshot::CalibratingHotPixels { .. } => Some(format!(
                "Preparing recording: {} before arming bench instruments…",
                state.stage().label().to_lowercase()
            )),
            RecordingPreparationSnapshot::DarkeningDisplays { .. } => Some(format!(
                "Preparing recording: {} before arming wavegen…",
                state.stage().label().to_lowercase()
            )),
            RecordingPreparationSnapshot::ArmingBench { preset_summary, .. } => Some(format!(
                "Preparing recording: {} ({preset_summary})…",
                state.stage().label().to_lowercase()
            )),
            RecordingPreparationSnapshot::Failed { .. }
            | RecordingPreparationSnapshot::Cancelled { .. } => state.message().map(str::to_owned),
        }
    }

    fn bench_setup_status(&self) -> Option<String> {
        let (enabled, targets, preset) = self
            .preferences
            .lock()
            .map(|preferences| {
                (
                    preferences.auto_setup_bench(),
                    preferences.active_bench_targets(),
                    preferences.bench_preset(),
                )
            })
            .unwrap_or_else(|poisoned| {
                let preferences = poisoned.into_inner();
                (
                    preferences.auto_setup_bench(),
                    preferences.active_bench_targets(),
                    preferences.bench_preset(),
                )
            });
        if !enabled {
            return None;
        }
        if targets.is_empty() {
            return Some("Bench instruments: wavegen off, scope off.".into());
        }
        let bench = self.supervisor.bench_state();
        let wavegen_text = if targets.includes_wavegen() {
            instrument_setup_token(&bench.wavegen_setup)
        } else {
            "off".to_owned()
        };
        let scope_text = if targets.includes_scope() {
            scope_setup_token(&bench.scope_setup)
        } else {
            "off".to_owned()
        };
        Some(format!(
            "Bench setup: wavegen {wavegen_text}, scope {scope_text}. Wavegen {}. Scope {}.",
            ensure_sentence_period(&preset.wavegen.summary()),
            ensure_sentence_period(&preset.scope.summary())
        ))
    }

    fn advance_recording_preparation(&mut self, cx: &mut Context<'_, Self>) -> bool {
        let before = self.supervisor.recording_preparation();
        let prepared_destination = match &before {
            RecordingPreparationSnapshot::CalibratingHotPixels { destination }
            | RecordingPreparationSnapshot::DarkeningDisplays { destination }
            | RecordingPreparationSnapshot::ArmingBench { destination, .. } => {
                Some(destination.clone())
            }
            RecordingPreparationSnapshot::Idle
            | RecordingPreparationSnapshot::Failed { .. }
            | RecordingPreparationSnapshot::Cancelled { .. } => None,
        };
        if before.is_active() {
            let after = self.supervisor.advance_recording_preparation();
            self.arm_recording_preparation_deadline(cx);
            self.arm_calibrated_recording_deadline(cx);
            if before != after {
                match &after {
                    RecordingPreparationSnapshot::Idle => {
                        if let Some(destination) = prepared_destination {
                            if let Err(error) =
                                self.command_state.request_recording_start(destination)
                            {
                                self.status = format!(
                                    "Recording command was not queued: {error}. Try again."
                                );
                            } else {
                                self.status =
                                    "Bench setup verified. Recording start submitted.".into();
                            }
                        } else {
                            self.status = "Bench setup verified. Recording start submitted.".into();
                        }
                    }
                    RecordingPreparationSnapshot::Failed { message, .. } => {
                        self.command_state.reject_recording(message);
                        self.status = message.clone();
                    }
                    RecordingPreparationSnapshot::Cancelled { message, .. } => {
                        self.status = message.clone();
                    }
                    RecordingPreparationSnapshot::CalibratingHotPixels { .. }
                    | RecordingPreparationSnapshot::DarkeningDisplays { .. }
                    | RecordingPreparationSnapshot::ArmingBench { .. } => {
                        if let Some(status) = self.recording_preparation_status() {
                            self.status = status;
                        }
                    }
                }
                cx.notify();
                return true;
            }
            false
        } else {
            self.arm_recording_preparation_deadline(cx);
            false
        }
    }

    fn arm_recording_preparation_deadline(&mut self, cx: &mut Context<'_, Self>) {
        let Some(deadline) = self.supervisor.recording_preparation_deadline() else {
            self.recording_preparation_deadline = None;
            return;
        };
        if self
            .recording_preparation_deadline
            .as_ref()
            .is_some_and(|active| active.target == deadline)
        {
            return;
        }
        let remaining = deadline
            .saturating_duration_since(Instant::now())
            .max(Duration::from_millis(10));
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(remaining).await;
            let _ = this.update(cx, |view, cx| {
                let _ = view.advance_recording_preparation(cx);
            });
        });
        self.recording_preparation_deadline = Some(RecordingPreparationDeadline {
            target: deadline,
            _task: task,
        });
    }

    fn cancel_recording_preparation(&mut self, cx: &mut Context<'_, Self>) {
        match self.supervisor.cancel_recording_preparation() {
            Ok(()) => {
                self.recording_preparation_deadline = None;
                self.calibrated_recording_deadline = None;
                self.calibrated_recording_deadline_generation = None;
                self.status = "Recording preparation cancelled.".into();
            }
            Err(error) => {
                self.status = format!("No recording preparation is active: {error}");
            }
        }
        cx.notify();
    }

    fn cancel_calibrated_recording(&mut self, cx: &mut Context<'_, Self>) {
        match self
            .supervisor
            .cancel_calibrated_recording(CalibratedRecordingCancellationReason::OperatorRequested)
        {
            Some(cancellation) => {
                self.status = cancellation.copy();
                self.calibrated_recording_deadline = None;
                self.calibrated_recording_deadline_generation = None;
            }
            None => self.status = "No hot-pixel calibration is active.".into(),
        }
        cx.notify();
    }

    fn stop_recording(&mut self, cx: &mut Context<'_, Self>) {
        if self.command_state.recording_phase()
            != Some(capture_protocol::wire::RecordingPhase::Recording)
            || self.command_state.recording_pending()
        {
            return;
        }
        let Some(path) = self.command_state.recording_path().map(str::to_owned) else {
            self.command_state
                .reject_recording("current recording path is unavailable");
            cx.notify();
            return;
        };
        match self
            .supervisor
            .command(capture_protocol::UiCommand::StopRecording, String::new(), 0)
        {
            Ok(()) => {
                if let Err(error) = self.command_state.request_recording_stop(path) {
                    self.status = format!("Recording command was not queued: {error}. Try again.");
                }
            }
            Err(error) => self.command_state.reject_recording(&error),
        }
        cx.notify();
    }

    fn toggle_rerun(&mut self, cx: &mut Context<'_, Self>) {
        if self.reject_during_close(cx) {
            return;
        }
        let Some((command, target)) = self.command_state.rerun_command_target() else {
            return;
        };
        match self.supervisor.command(command, String::new(), 0) {
            Ok(()) => {
                if let Err(error) = self.command_state.request_rerun(target) {
                    self.status = format!("Rerun command was not queued: {error}. Try again.");
                }
            }
            Err(error) => self.command_state.reject_rerun(&error),
        }
        cx.notify();
    }

    fn select_source(&mut self, source: Source, cx: &mut Context<'_, Self>) {
        if self.reject_during_close(cx) {
            return;
        }
        if self.command_state.recording_active() == Some(true) {
            self.status = "Stop Recording before switching sources.".into();
            cx.notify();
            return;
        }
        self.selected_source = source;
        if source != Source::Replay
            && self
                .inline_name_edit
                .is_editing(InlineNameTarget::LoadedRecording)
        {
            self.inline_name_edit.cancel();
        }
        self.replay_selection_generation = self.replay_selection_generation.wrapping_add(1);
        self.reset_preview_view();
        if supervisor_is_active(&self.supervisor) && source != self.source {
            self.status = if source == Source::Replay {
                "Stopping the active session to choose a recording…".into()
            } else {
                self.pending_launch = Some(PendingLaunch::Source(source));
                "Stopping the active session to switch sources…".into()
            };
            self.supervisor.stop();
        }
        cx.notify();
    }

    fn activate_primary(&mut self, cx: &mut Context<'_, Self>) {
        let snapshot = self.supervisor.snapshot();
        let actions = ui_design::ShellActions::new_with_recording(
            self.shell_action_source(),
            &snapshot.phase,
            false,
            self.close_state.borrow().blocks_actions(),
            self.replay_selection.is_loaded(),
            self.replay_selection.looping(),
            self.command_state.recording_active() == Some(true),
        );
        match actions.primary_action {
            ui_design::PrimaryAction::StopReplay | ui_design::PrimaryAction::StopPreview => {
                self.stop(cx)
            }
            ui_design::PrimaryAction::StoppingReplay
            | ui_design::PrimaryAction::StoppingPreview => {}
            ui_design::PrimaryAction::ReplayRecording => self.replay_from_start(cx),
            ui_design::PrimaryAction::OpenRecording => self.open_recording(cx),
            ui_design::PrimaryAction::StartCamera => self.start_camera(cx),
            ui_design::PrimaryAction::StartSynthetic => self.start_demo(cx),
        }
    }

    fn replay_from_start(&mut self, cx: &mut Context<'_, Self>) {
        if self.reject_during_close(cx) {
            return;
        }
        if supervisor_is_active(&self.supervisor) {
            return;
        }
        let Some(request) = self.replay_selection.restart_request() else {
            self.status = "Open a recording.".into();
            cx.notify();
            return;
        };
        let (in_point, out_point) = self.replay_analysis.read(cx).playback_draft();
        if let Ok(selection) =
            replay_selection::PlaybackSelection::from_endpoints(in_point, out_point)
        {
            self.replay_selection.set_playback_selection(selection);
        }
        self.begin_validated(Source::Replay, Some(request), cx);
    }

    fn toggle_replay_loop(&mut self, cx: &mut Context<'_, Self>) {
        if !self.replay_selection.is_loaded() || self.close_state.borrow().blocks_actions() {
            return;
        }
        let phase = self.supervisor.snapshot().phase;
        if matches!(phase, Phase::Error | Phase::Stopping) {
            cx.notify();
            return;
        }
        let (in_point, out_point) = self.replay_analysis.read(cx).playback_draft();
        if let Ok(selection) =
            replay_selection::PlaybackSelection::from_endpoints(in_point, out_point)
        {
            self.replay_selection.set_playback_selection(selection);
        }
        self.replay_selection.toggle_looping();
        let looping = self.replay_selection.looping();
        if matches!(phase, Phase::Running) {
            self.replay_analysis.update(cx, |panel, cx| {
                panel.request_playback_loop(looping, cx);
            });
        }
        cx.notify();
    }

    fn start_demo(&mut self, cx: &mut Context<'_, Self>) {
        self.begin(Source::Synthetic, None, cx);
    }

    fn start_camera(&mut self, cx: &mut Context<'_, Self>) {
        if supervisor_is_active(&self.supervisor) {
            return;
        }
        let detected_identity = {
            let supported = self.camera_discovery.state().supported_cameras();
            match supported.as_slice() {
                [camera] => Some(camera.identity()),
                _ => None,
            }
        };
        if let Some(identity) = detected_identity {
            self.camera_discovery.mark_active_identity(identity);
        }
        self.begin(Source::Camera, None, cx);
    }

    fn receive_replay_drop(&mut self, paths: &ExternalPaths, cx: &mut Context<'_, Self>) {
        if self.reject_during_close(cx) {
            return;
        }
        if self.command_state.recording_active() == Some(true) {
            self.status = "Stop Recording before replaying another file.".into();
            cx.notify();
            return;
        }
        let paths = paths.paths().to_vec();
        self.status = if paths.len() == 1 && replay_selection::is_raw_evt3(&paths[0]) {
            "Opening raw EVT3 recording…".into()
        } else {
            "Opening the recording…".into()
        };
        self.select_replay(cx, move || {
            Ok(
                match replay_selection::ReplayRequest::from_external_paths(&paths) {
                    Ok(request) => replay_selection::PickerOutcome::Selected(request),
                    Err(error) => replay_selection::PickerOutcome::Rejected(error),
                },
            )
        });
    }

    fn finish_replay_selection(
        &mut self,
        generation: u64,
        result: Result<replay_selection::PickerOutcome, String>,
        cx: &mut Context<'_, Self>,
    ) {
        if generation != self.replay_selection_generation
            || self.close_state.borrow().blocks_actions()
        {
            return;
        }
        match result {
            Ok(replay_selection::PickerOutcome::Selected(request)) => {
                self.begin_validated(Source::Replay, Some(request), cx)
            }
            Ok(replay_selection::PickerOutcome::Cancelled) => {
                self.status = if supervisor_is_active(&self.supervisor) {
                    "No recording opened. The current replay continues.".into()
                } else {
                    "No recording opened.".into()
                };
            }
            Ok(replay_selection::PickerOutcome::Rejected(error)) => self.status = error.to_string(),
            Err(error) => {
                self.status = format!("Couldn't open that recording. {error} Choose another file.");
            }
        }
        cx.notify();
    }

    fn select_replay(
        &mut self,
        cx: &mut Context<'_, Self>,
        operation: impl FnOnce() -> Result<replay_selection::PickerOutcome, String> + Send + 'static,
    ) {
        self.replay_selection_generation = self.replay_selection_generation.wrapping_add(1);
        let generation = self.replay_selection_generation;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { operation() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.finish_replay_selection(generation, result, cx)
            });
        })
        .detach();
    }

    fn open_recording(&mut self, cx: &mut Context<'_, Self>) {
        if self.reject_during_close(cx) {
            return;
        }
        if self.command_state.recording_active() == Some(true) {
            self.status = "Stop Recording before opening another file.".into();
            cx.notify();
            return;
        }
        self.replay_selection_generation = self.replay_selection_generation.wrapping_add(1);
        let generation = self.replay_selection_generation;
        self.status = "Opening recording…".into();
        let selected = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open Recording".into()),
        });
        cx.spawn(async move |this, cx| {
            let selection = selected.await;
            if let Ok(Ok(Some(paths))) = &selection
                && paths.len() == 1
                && replay_selection::is_raw_evt3(&paths[0])
            {
                let _ = this.update(cx, |this, cx| {
                    this.status = "Opening raw EVT3 recording…".into();
                    cx.notify();
                });
            }
            let result = cx
                .background_executor()
                .spawn(async move {
                    match selection {
                        Ok(Ok(paths)) => Ok(replay_selection::classify_prompt_selection(paths)),
                        Ok(Err(error)) => Err(error.to_string()),
                        Err(_) => Err("The file picker closed.".to_owned()),
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.finish_replay_selection(generation, result, cx)
            });
        })
        .detach();
        cx.notify();
    }

    fn sync_replay_panel(&mut self, snapshot: &Snapshot, cx: &mut Context<'_, Self>) {
        let (export_directory, playback_shortcuts, developer_mode) = match self.preferences.lock() {
            Ok(settings) => (
                settings.output_dir().to_path_buf(),
                settings.playback_shortcuts().clone(),
                settings.developer_mode(),
            ),
            Err(_) => {
                self.status =
                    "Settings are unavailable. Replay export destination cannot be updated.".into();
                cx.notify();
                return;
            }
        };
        let host = replay_analysis_ui::ReplayHostContext {
            source: self.source,
            live_session_active: self.source != Source::Replay
                && matches!(
                    snapshot.phase,
                    Phase::Starting | Phase::Running | Phase::Stopping
                ),
            live_recording_active: self.command_state.recording_active() == Some(true),
            recording_active: self.command_state.recording_active() != Some(false),
            replay_session_active: self.source == Source::Replay
                && matches!(snapshot.phase, Phase::Starting | Phase::Running),
            replay_completed: self.source == Source::Replay && snapshot.phase == Phase::Completed,
            source_generation: snapshot
                .replay_analysis_ready
                .as_ref()
                .map(|ready| ready.generation.0),
            replay_analysis_error: replay_analysis_failure(self.source, snapshot),
            export_directory,
        };
        let panel = self.replay_analysis.clone();
        let supervisor = self.supervisor.clone();
        let replay_path = self.replay_selection.path().map(Path::to_path_buf);
        let desired_looping = self.replay_selection.looping();
        let authoritative_looping = panel.update(cx, |panel, cx| {
            panel.set_supervisor(supervisor.clone());
            panel.set_developer_mode(developer_mode, cx);
            panel.set_playback_shortcuts(playback_shortcuts, cx);
            panel.set_native_source_path(replay_path.clone(), cx);
            panel.set_host_context(host, cx);
            if let Some(ready) = snapshot.replay_analysis_ready.as_ref()
                && panel.connected_generation() != Some(ready.generation)
            {
                let accepted = panel.accept_timeline_for_source(
                    ready.generation.0,
                    ready.generation,
                    ready.snapshot.clone(),
                    cx,
                );
                if accepted.is_ok_and(|accepted| accepted)
                    && ready.snapshot.timeline.playback_loop != desired_looping
                {
                    panel.request_playback_loop(desired_looping, cx);
                }
            }
            for event in supervisor.take_replay_analysis_events() {
                match event {
                    process_supervisor::ReplayAnalysisEvent::Progress(progress) => {
                        panel.receive_progress(progress, cx);
                    }
                    process_supervisor::ReplayAnalysisEvent::Result(result) => {
                        panel.receive_result_with_preview(
                            *result,
                            snapshot.frame.as_ref().map(|frame| frame.sequence),
                            cx,
                        );
                    }
                }
            }
            panel.dispatch_requests(&supervisor, cx);
            panel.effective_playback_loop()
        });
        if let Some(looping) = authoritative_looping {
            self.replay_selection.set_looping(looping);
        }
    }

    fn reject_during_close(&mut self, cx: &mut Context<'_, Self>) -> bool {
        if !self.close_state.borrow().blocks_actions() {
            return false;
        }
        self.status = "Closing the session. Wait for cleanup to finish.".into();
        cx.notify();
        true
    }

    fn start_pending_launch(&mut self, cx: &mut Context<'_, Self>) {
        if supervisor_is_active(&self.supervisor) || self.close_state.borrow().blocks_actions() {
            return;
        }
        match self.pending_launch.take() {
            Some(PendingLaunch::Replay(request)) => {
                self.begin_validated(Source::Replay, Some(request), cx);
            }
            Some(PendingLaunch::Source(source)) => {
                self.begin_validated(source, None, cx);
            }
            Some(PendingLaunch::ConnectCamera) => {
                self.request_camera_discovery(CameraDiscoveryOrigin::Manual, cx);
            }
            None => {}
        }
    }

    fn handle_replay_completion(&mut self, snapshot: &Snapshot) {
        if self.source != Source::Replay {
            return;
        }
        if snapshot.phase == Phase::Error {
            self.replay_completion_handled = false;
            return;
        }
        if snapshot.phase != Phase::Completed || self.replay_completion_handled {
            return;
        }
        self.replay_completion_handled = true;
        if self.close_state.borrow().blocks_actions() {
            return;
        }
        self.status =
            replay_completion_status(replay_completion(snapshot.completion_reason)).into();
    }

    fn begin(&mut self, source: Source, input: Option<PathBuf>, cx: &mut Context<'_, Self>) {
        let replay = match (source, input) {
            (Source::Replay, Some(path)) => {
                self.receive_replay_drop(&ExternalPaths(vec![path].into()), cx);
                return;
            }
            (Source::Replay, None) => {
                self.status =
                    "Replay requires a validated MCAP recording or raw EVT3 evidence.".into();
                cx.notify();
                return;
            }
            (_, Some(_)) => {
                self.status = "A replay file cannot be used for a live capture source.".into();
                cx.notify();
                return;
            }
            (_, None) => None,
        };
        self.begin_validated(source, replay, cx);
    }

    fn begin_validated(
        &mut self,
        source: Source,
        replay: Option<replay_selection::ReplayRequest>,
        cx: &mut Context<'_, Self>,
    ) {
        if self.reject_during_close(cx) {
            return;
        }
        self.reset_preview_view();
        if self.command_state.recording_active() == Some(true) {
            self.status =
                "An active capture or recording must stop before changing sources.".into();
            cx.notify();
            return;
        }
        if supervisor_is_active(&self.supervisor) {
            let pending = match replay {
                Some(request) => PendingLaunch::Replay(request),
                None if source == Source::Camera => PendingLaunch::ConnectCamera,
                None => {
                    self.status =
                        "An active capture or recording must stop before changing sources.".into();
                    cx.notify();
                    return;
                }
            };
            self.pending_launch = Some(pending);
            self.supervisor.stop();
            self.status = "Stopping the active session to switch sources…".into();
            cx.notify();
            return;
        }
        self.replay_selection_generation = self.replay_selection_generation.wrapping_add(1);
        self.replay_completion_handled = false;
        let replay_path = match (source, replay) {
            (Source::Replay, Some(request)) => {
                let path = request.path().to_path_buf();
                self.replay_selection.load(request);
                self.source = Source::Replay;
                self.selected_source = Source::Replay;
                Some(path)
            }
            (Source::Replay, None) => {
                self.status =
                    "Replay requires a validated MCAP recording or raw EVT3 evidence.".into();
                cx.notify();
                return;
            }
            (_, Some(_)) => {
                self.status = "A replay file cannot be used for a live capture source.".into();
                cx.notify();
                return;
            }
            (_, None) => None,
        };
        let looping = self.replay_selection.looping();
        let playback = if looping {
            self.replay_selection.playback_selection()
        } else {
            replay_selection::PlaybackSelection::Empty
        };
        let stamp = match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(stamp) => stamp,
            Err(error) => {
                self.status = format!(
                    "Capture was not started: the system clock is invalid ({error}). Set the clock, then try again."
                );
                cx.notify();
                return;
            }
        };
        let prefs = self
            .preferences
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let output = if source != Source::Replay {
            recording_policy::session_stem(prefs.output_dir(), stamp).with_extension("mcap")
        } else {
            PathBuf::new()
        };
        let mut args = Vec::new();
        let display = display_capabilities::main_display();
        match source {
            Source::Camera => args.extend([
                "camera".into(),
                "--accumulation-ms".into(),
                prefs.accumulation_ms().to_string(),
                "--preview-fps".into(),
                display.max_fps.to_string(),
            ]),
            Source::Synthetic => args.extend([
                "synthetic".into(),
                "--accumulation-ms".into(),
                prefs.accumulation_ms().to_string(),
                "--preview-fps".into(),
                display.max_fps.to_string(),
            ]),
            Source::Replay => {
                let Some(path) = replay_path.as_ref() else {
                    self.status =
                        "Replay requires a validated MCAP recording or raw EVT3 evidence.".into();
                    cx.notify();
                    return;
                };
                args.extend(replay_worker_arguments(
                    path,
                    prefs.accumulation_ms(),
                    display.max_fps,
                    playback,
                    looping,
                ));
            }
        }
        let launch = Launch {
            program: backend_paths::program_for(source),
            args,
            output: PathBuf::new(),
            telemetry: true,
        };
        match self.supervisor.start_source(launch, Some(source)) {
            Ok(()) => {
                if source == Source::Replay
                    && let Some(path) = replay_path.as_ref()
                {
                    cx.add_recent_document(path);
                }
                self.command_state.begin_source(source);
                self.output_path = output;
                self.source = source;
                self.selected_source = source;
                self.frozen_frame = None;
                self.status = if source == Source::Replay {
                    format!(
                        "Replaying {}",
                        replay_path.as_ref().map_or_else(
                            || "unavailable".to_owned(),
                            |path| path.display().to_string(),
                        )
                    )
                } else {
                    format!("Starting {} preview. No recording file.", source.label())
                };
            }
            Err(error) => {
                self.status = format!("Could not start {}: {error}. Try again.", source.label())
            }
        }
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<'_, Self>) {
        if matches!(
            self.supervisor.snapshot().phase,
            Phase::Starting | Phase::Running
        ) {
            self.supervisor.stop();
            self.status = if self.source == Source::Replay {
                "Stopping replay…".into()
            } else {
                "Stopping and flushing output…".into()
            };
            cx.notify();
        }
    }
}

fn setup_card(
    capture: &CaptureWindow,
    s: &Snapshot,
    p: ui_design::Palette,
    output_folder_name: String,
    cx: &mut Context<'_, CaptureWindow>,
) -> Stateful<Div> {
    let active = matches!(s.phase, Phase::Starting | Phase::Running | Phase::Stopping);
    let connection = ui_design::CameraConnectionState::from_snapshot(s);
    let connection_color = connection.color(p);
    let discovery = capture.camera_discovery.state();
    let hardware_state = discovery.hardware_state();
    let hardware_label = discovery.hardware_label();
    let hardware_detail = discovery.hardware_detail();
    let hardware_color = hardware_state.color(p);
    let camera_controls = observe_layout(
        button(
            "camera-controls",
            "Camera Controls",
            p,
            false,
            cx.listener(|this, _, _, cx| this.show_camera_controls(cx)),
            true,
        )
        .w_full()
        .min_h(rems(ui_design::QUIET_CONTROL_MIN_HEIGHT_REM))
        .track_focus(&capture.connection_focus_handle.clone())
        .aria_description("Open camera, hot-pixel and display controls."),
        "camera-controls",
        capture.layout_observations.clone(),
    );
    design_controls::titled_pane("setup-pane", "Setup", card_title("Setup"), p)
        .child(section_label("CAMERA HARDWARE", p))
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(hardware_color))
                        .child(hardware_label),
                )
                .child(
                    div()
                        .text_size(rems(ui_design::CAPTION_TEXT_REM))
                        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                        .text_color(rgb(p.secondary))
                        .child(hardware_detail),
                ),
        )
        .child(section_label("PREVIEW", p))
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(connection_color))
                        .child(connection.label()),
                )
                .child(
                    div()
                        .text_size(rems(ui_design::CAPTION_TEXT_REM))
                        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                        .text_color(rgb(p.secondary))
                        .child(
                            if connection == ui_design::CameraConnectionState::Connected {
                                capture.device.clone()
                            } else {
                                connection.description().to_owned()
                            },
                        ),
                ),
        )
        .child(observe_layout(
            button(
                "refresh-devices",
                "Recheck Camera",
                p,
                false,
                cx.listener(|this, _, _, cx| this.refresh(cx)),
                !active,
            )
            .w_full()
            .aria_description(if active {
                "Stop the preview to check the camera again."
            } else {
                "Check USB for a supported camera."
            }),
            "refresh-devices",
            capture.layout_observations.clone(),
        ))
        .child(camera_controls)
        .child(section_label("DESTINATION", p))
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .overflow_hidden()
                        .child(output_folder_name.clone()),
                )
                .child(
                    div()
                        .text_size(rems(ui_design::CAPTION_TEXT_REM))
                        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                        .text_color(rgb(p.secondary))
                        .child("New recordings save here."),
                ),
        )
        .child(section_label("RECORDING DETAILS", p))
        .child(quiet_caption(recording_context_summary(s), p))
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .child("Next recording"),
                        )
                        .child(quiet_caption("Attached to next MCAP", p)),
                )
                .child(observe_layout(
                    button(
                        "recording-context",
                        "Edit Recording Context",
                        p,
                        false,
                        cx.listener(|this, _, _, cx| this.open_recording_context(cx)),
                        !capture.close_state.borrow().blocks_actions(),
                    )
                    .w_full(),
                    "recording-context",
                    capture.layout_observations.clone(),
                )),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .child("Existing recording"),
                        )
                        .child(quiet_caption("Read-only MCAP replay", p)),
                )
                .child(observe_layout(
                    button(
                        "recording-provenance",
                        "Inspect Recording File",
                        p,
                        false,
                        cx.listener(|this, _, _, cx| this.choose_recording_provenance(cx)),
                        !capture.close_state.borrow().blocks_actions(),
                    )
                    .w_full(),
                    "recording-provenance",
                    capture.layout_observations.clone(),
                )),
        )
        .when(capture.provenance.is_inspecting(), |setup| {
            setup.child(
                button(
                    "cancel-provenance-inspection",
                    "Cancel Inspection",
                    p,
                    false,
                    cx.listener(|this, _, _, cx| this.cancel_provenance_inspection(cx)),
                    true,
                )
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        cx.stop_propagation();
                        this.cancel_provenance_inspection(cx);
                    }
                })),
            )
        })
        .child(
            div()
                .text_size(rems(ui_design::CAPTION_TEXT_REM))
                .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                .text_color(rgb(p.secondary))
                .child("Replay never writes a capture file."),
        )
}
impl Drop for CaptureWindow {
    fn drop(&mut self) {
        let lifecycle = std::mem::replace(
            &mut self.voice_listener,
            VoiceListenerLifecycle::Stopped { next_generation: 1 },
        );
        match lifecycle {
            VoiceListenerLifecycle::Running {
                stop,
                child_pid,
                handle,
                ..
            }
            | VoiceListenerLifecycle::Stopping {
                stop,
                child_pid,
                handle,
                ..
            } => {
                stop.store(true, std::sync::atomic::Ordering::SeqCst);
                voice_commands::wake_voice_listener(&self.voice_window_gate);
                voice_commands::kill_child_in_slot(&child_pid);
                let _ = handle.join();
            }
            VoiceListenerLifecycle::Stopped { .. } => {}
        }
        native_usb::remove();
        self.prepare_shutdown();
        let supervisor = self.supervisor.clone();
        if matches!(
            supervisor.snapshot().phase,
            Phase::Starting | Phase::Running | Phase::Stopping
        ) {
            supervisor.stop();
        }
    }
}

impl Render for CaptureWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        voice_commands::set_voice_window_active(&self.voice_window_gate, window.is_window_active());
        self.sync_voice_listener(VoiceListenerTrigger::Reconcile);
        let view_id = cx.entity_id();
        let developer_mode = self
            .preferences
            .lock()
            .map(|settings| settings.developer_mode())
            .unwrap_or(false);
        if !self.show_event_view {
            self.preview_textures.borrow_mut().record_painted(None);
            schedule_preview_retirement(
                window,
                view_id,
                self.preview_textures.clone(),
                self.preview_errors.clone(),
            );
        }
        let p = ui_design::Palette::for_appearance(window.appearance());
        let viewport = window.viewport_size();
        let viewport_width: f32 = viewport.width.into();
        let viewport_height: f32 = viewport.height.into();
        let layout = ui_design::shell_layout(viewport_width, viewport_height);
        let s = self.supervisor.snapshot();
        let sensor_clock_us = s
            .diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.acquisition.sensor_clock_us);
        let recording_phase = self.command_state.recording_phase();
        let recording_live = matches!(
            recording_phase,
            Some(
                capture_protocol::wire::RecordingPhase::Starting
                    | capture_protocol::wire::RecordingPhase::Recording
                    | capture_protocol::wire::RecordingPhase::Flushing
            )
        );
        let recording_elapsed = self
            .recording_clock
            .elapsed(std::time::Instant::now(), sensor_clock_us)
            .map(recording_presentation::format_elapsed)
            .unwrap_or_else(|| "00:00".to_owned());
        let recording_elapsed_label = recording_elapsed.clone();
        let recording_color = match recording_phase {
            Some(capture_protocol::wire::RecordingPhase::Starting)
            | Some(capture_protocol::wire::RecordingPhase::Flushing) => p.warning,
            Some(capture_protocol::wire::RecordingPhase::Recording) => p.danger,
            _ => p.secondary,
        };
        let recording_status_text = format!(
            "{} {}",
            recording_presentation::recording_symbol(recording_phase),
            recording_presentation::recording_summary(recording_phase)
        );
        let active = matches!(s.phase, Phase::Starting | Phase::Running | Phase::Stopping);
        let preferences = self
            .preferences
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let fit_to_window = preferences.fit_to_window();
        let output_folder_name = preferences
            .output_dir()
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| preferences.output_dir().display().to_string());
        let local_frozen_frame = self.preview_view.borrow().frozen_frame.clone();
        let preview_frame = if !active || !self.show_event_view {
            None
        } else if self.command_state.preview_paused() == Some(true) {
            self.frozen_frame.clone()
        } else if local_frozen_frame.is_some() {
            local_frozen_frame
        } else {
            s.frame.clone()
        };
        if active && self.command_state.preview_paused() != Some(true) && s.frame.is_some() {
            self.frozen_frame = s.frame.clone();
        }
        let actions = ui_design::ShellActions::new_with_recording(
            self.shell_action_source(),
            &s.phase,
            preview_frame.is_some(),
            self.close_state.borrow().blocks_actions(),
            self.replay_selection.is_loaded(),
            self.replay_selection.looping(),
            self.command_state.recording_active() == Some(true),
        );
        let preview_toggle =
            if matches!(s.phase, Phase::Running) && self.command_state.preview_action_available() {
                if self.command_state.preview_paused() == Some(true) {
                    app_menu::PreviewToggle::Resume
                } else {
                    app_menu::PreviewToggle::Pause
                }
            } else {
                app_menu::PreviewToggle::Unavailable
            };
        let menu_state = app_menu::MenuState::new(
            &s,
            actions,
            app_menu::MenuViewState {
                rerun: if self.command_state.rerun_action_available() {
                    app_menu::RerunAvailability::Available
                } else {
                    app_menu::RerunAvailability::Unavailable
                },
                preview_visibility: if self.show_event_view {
                    app_menu::PreviewVisibility::Visible
                } else {
                    app_menu::PreviewVisibility::Hidden
                },
                preview_toggle,
                window_mode: if self.full_screen {
                    app_menu::WindowMode::FullScreen
                } else {
                    app_menu::WindowMode::Windowed
                },
            },
        );
        cx.set_menus(app_menu::menus(&menu_state));
        let phase = ui_design::phase_label(self.source, &s.phase);
        let connection = ui_design::CameraConnectionState::from_snapshot(&s);
        let connection_color = connection.color(p);
        let discovery = self.camera_discovery.state();
        let hardware_state = discovery.hardware_state();
        let hardware_label = discovery.hardware_label();
        let hardware_detail = discovery.hardware_detail();
        let hardware_color = hardware_state.color(p);
        let discovery_searching = discovery.is_searching();
        let connect_camera_label = if discovery_searching {
            "Checking for Camera…"
        } else {
            "Connect Camera"
        };
        let connect_camera_enabled = self.command_state.recording_active() != Some(true)
            && !self.close_state.borrow().blocks_actions()
            && !discovery_searching;
        let attach_prompt = self.camera_discovery.auto_connect_prompt().cloned();
        let primary_label = actions.primary_label;
        let primary_enabled = actions.primary.is_enabled();
        let replay_file_name = self.replay_selection.display_path().and_then(|path| {
            let mut display = path.to_path_buf();
            display.set_extension("mcap");
            display
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        });
        let replay_mode = self.source == Source::Replay || self.selected_source == Source::Replay;
        let focus_mode = self.preview_focus_mode && actions.focus.is_visible();
        let mode_detail = if self.selected_source == Source::Replay {
            match replay_file_name.as_deref() {
                Some(_) => format!("Replay: {phase}"),
                None => format!("Replay: {phase}, no recording open"),
            }
        } else {
            phase.to_owned()
        };
        let can_rename = self.selected_source == Source::Replay
            && self.replay_selection.display_path().is_some();
        let replay_name_editing = self
            .inline_name_edit
            .is_editing(InlineNameTarget::LoadedRecording);
        let replay_name_input = if replay_name_editing {
            self.inline_name_edit
                .payload()
                .map(|session| session.input.clone())
        } else {
            None
        };
        let replay_name_error = if replay_name_editing {
            self.inline_name_edit.error().map(str::to_owned)
        } else {
            None
        };
        let title_text = if self.selected_source == Source::Replay {
            replay_file_name.unwrap_or_else(|| "Prophesee Capture".into())
        } else {
            "Prophesee Capture".into()
        };
        let title_text = if can_rename && !replay_name_editing {
            format!("{title_text}  ✎")
        } else {
            title_text
        };
        let mode_line = mode_detail;
        let title_line = if let Some(input) = replay_name_input {
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(input)
                .when_some(replay_name_error, |column, error| {
                    column.child(
                        div()
                            .text_size(rems(ui_design::CAPTION_TEXT_REM))
                            .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                            .text_color(rgb(p.danger))
                            .child(error),
                    )
                })
                .child(
                    div()
                        .text_size(rems(ui_design::CAPTION_TEXT_REM))
                        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                        .text_color(rgb(p.secondary))
                        .child(InlineNameTarget::LoadedRecording.cancel_hint()),
                )
                .into_any_element()
        } else {
            div()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(rems(ui_design::TITLE_TEXT_REM))
                .line_height(rems(ui_design::TITLE_LINE_HEIGHT_REM))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title_text)
                .into_any_element()
        };
        let title_block = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .child(title_line)
            .child(
                div()
                    .text_size(rems(ui_design::CAPTION_TEXT_REM))
                    .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                    .text_color(rgb(p.secondary))
                    .child(mode_line),
            );
        let title_block =
            if can_rename && !replay_name_editing {
                title_block
                    .id("replay-title-rename")
                    .tab_index(0)
                    .tab_stop(true)
                    .role(Role::Button)
                    .aria_label("Rename loaded recording")
                    .aria_keyshortcuts("Enter Space")
                    .focus_visible(|style| style.border_color(rgb(p.accent)))
                    .cursor_pointer()
                    .aria_description("Rename the loaded recording")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.begin_loaded_recording_rename(window, cx)
                    }))
            } else if replay_name_editing {
                title_block.id("replay-title-editing")
            } else {
                title_block.id("replay-title")
            };
        let mut status_row = div()
            .w_full()
            .flex()
            .items_center()
            .gap_2()
            .child(title_block)
            .when(recording_live, |row| {
                row.child(observe_layout(
                    status_chip(
                        "recording-state",
                        recording_status_text.clone(),
                        "A recording is active.",
                        recording_color,
                        p,
                    ),
                    "recording-state",
                    self.layout_observations.clone(),
                ))
                .child(observe_layout(
                    status_chip(
                        "recording-elapsed",
                        recording_elapsed_label.clone(),
                        "Elapsed recording time.",
                        recording_color,
                        p,
                    ),
                    "recording-elapsed",
                    self.layout_observations.clone(),
                ))
            })
            .when(
                self.selected_source == Source::Camera && !recording_live,
                |row| {
                    row.child(observe_layout(
                        status_chip(
                            "camera-hardware",
                            hardware_label.clone(),
                            hardware_detail.clone(),
                            hardware_color,
                            p,
                        ),
                        "camera-hardware",
                        self.layout_observations.clone(),
                    ))
                    .child(observe_layout(
                        status_chip(
                            "camera-connection",
                            connection.label(),
                            connection.description(),
                            connection_color,
                            p,
                        ),
                        "camera-connection",
                        self.layout_observations.clone(),
                    ))
                },
            );
        let open_another_replay_visible = self.source == Source::Replay
            && s.replay_analysis_ready.is_none()
            && matches!(s.phase, Phase::Starting | Phase::Running);
        status_row = status_row.when(open_another_replay_visible, |row| {
            row.child(observe_layout(
                button(
                    "replace-replay",
                    "Open Another…",
                    p,
                    false,
                    cx.listener(|this, _, _, cx| this.open_recording(cx)),
                    !self.close_state.borrow().blocks_actions(),
                )
                .min_h(rems(ui_design::QUIET_CONTROL_MIN_HEIGHT_REM))
                .px_3()
                .aria_description("Choose a different recording while this one loads."),
                "replace-replay",
                self.layout_observations.clone(),
            ))
        });
        let camera_choice = observe_layout(
            source_choice(
                "source-camera",
                "Camera",
                ui_design::source_description(Source::Camera),
                p,
                self.selected_source == Source::Camera,
                !self.close_state.borrow().blocks_actions(),
                cx.listener(|this, _, _, cx| this.select_source(Source::Camera, cx)),
            ),
            "source-camera",
            self.layout_observations.clone(),
        );
        let synthetic_choice = observe_layout(
            source_choice(
                "source-synthetic",
                "Synthetic",
                ui_design::source_description(Source::Synthetic),
                p,
                self.selected_source == Source::Synthetic,
                !self.close_state.borrow().blocks_actions(),
                cx.listener(|this, _, _, cx| this.select_source(Source::Synthetic, cx)),
            ),
            "source-synthetic",
            self.layout_observations.clone(),
        );
        let replay_choice = observe_layout(
            source_choice(
                "source-replay",
                "Replay recording",
                ui_design::source_description(Source::Replay),
                p,
                self.selected_source == Source::Replay,
                !self.close_state.borrow().blocks_actions(),
                cx.listener(|this, _, _, cx| this.select_source(Source::Replay, cx)),
            ),
            "source-replay",
            self.layout_observations.clone(),
        );
        let connect_camera = observe_layout(
            button(
                "connect-camera",
                connect_camera_label,
                p,
                false,
                cx.listener(|this, _, _, cx| this.connect_camera(cx)),
                connect_camera_enabled,
            )
            .w_full()
            .min_h(rems(ui_design::CONTROL_MIN_HEIGHT_REM))
            .aria_description("Check USB and start the preview when one camera is found."),
            "connect-camera",
            self.layout_observations.clone(),
        );
        let source_group = div()
            .id("source-group")
            .role(Role::RadioGroup)
            .aria_label("Source")
            .w_full()
            .flex()
            .flex_col()
            .gap(rems(ui_design::RAIL_CONTROL_GAP_REM))
            .child(camera_choice)
            .child(synthetic_choice)
            .child(replay_choice);
        let camera_connect_group = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(rems(ui_design::RAIL_CONTROL_GAP_REM))
            .child(connect_camera)
            .when_some(attach_prompt, |group, notice| {
                group.child(observe_layout(
                    div()
                        .id("camera-detection-prompt")
                        .role(Role::Status)
                        .aria_label(notice.label())
                        .aria_description(notice.description())
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .p_2()
                        .rounded_md()
                        .border(rems(0.0625))
                        .border_color(rgb(p.accent))
                        .bg(rgb(p.inset))
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(p.accent))
                                .child(notice.label()),
                        )
                        .child(
                            div()
                                .text_size(rems(ui_design::CAPTION_TEXT_REM))
                                .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                                .text_color(rgb(p.secondary))
                                .child(notice.description()),
                        ),
                    "camera-detection-prompt",
                    self.layout_observations.clone(),
                ))
            });
        let mut primary_capture = observe_layout(
            button(
                "primary-capture",
                primary_label,
                p,
                true,
                cx.listener(|this, _, _, cx| this.activate_primary(cx)),
                primary_enabled,
            )
            .min_h(rems(ui_design::PRIMARY_CONTROL_MIN_HEIGHT_REM))
            .w_full()
            .px_4()
            .font_weight(FontWeight::SEMIBOLD)
            .when_some(actions.primary.blocked_reason(), |element, reason| {
                element.aria_description(reason)
            }),
            "primary-capture",
            self.layout_observations.clone(),
        );
        if actions.primary_action == ui_design::PrimaryAction::OpenRecording {
            primary_capture = observe_layout(
                primary_capture,
                "open-recording-action",
                self.layout_observations.clone(),
            );
        }
        let recording_preparation_enabled = self
            .preferences
            .lock()
            .map(|preferences| preferences.recording_preparation_enabled())
            .unwrap_or_else(|poisoned| poisoned.into_inner().recording_preparation_enabled());
        let calibrated_recording = self.supervisor.calibrated_recording();
        let calibrated_active = calibrated_recording.is_active();
        let preparation_active = self.supervisor.is_recording_preparation_active();
        let record_label = if preparation_active {
            "Preparing…"
        } else {
            self.command_state.recording_label()
        };
        let record_enabled = matches!(s.phase, Phase::Running)
            && self.source != Source::Replay
            && !calibrated_active
            && !preparation_active
            && (self.command_state.recording_can_start()
                || self.command_state.recording_can_stop());
        let record_toggle = observe_layout(
            button_toned(
                "record-toggle",
                record_label,
                p,
                if matches!(
                    recording_phase,
                    Some(capture_protocol::wire::RecordingPhase::Recording)
                ) {
                    ui_design::ButtonTone::Danger
                } else {
                    ui_design::ButtonTone::Primary
                },
                cx.listener(|this, _, _, cx| {
                    if this.command_state.recording_can_stop() {
                        this.stop_recording(cx)
                    } else if this.command_state.recording_can_start() {
                        let _ = this.start_recording(cx);
                    }
                }),
                record_enabled,
            )
            .w_full()
            .min_h(rems(ui_design::PRIMARY_CONTROL_MIN_HEIGHT_REM))
            .font_weight(FontWeight::SEMIBOLD)
            .aria_description(if recording_live {
                "Stop and save recording, keeping preview running."
            } else if preparation_active {
                "Preparing bench instruments for recording."
            } else if recording_preparation_enabled {
                "Start recording after bench setup, separate from calibration."
            } else {
                "Start MCAP recording, separate from calibration."
            }),
            "record-toggle",
            self.layout_observations.clone(),
        );
        let cancel_preparation_toggle = preparation_active.then(|| {
            button(
                "cancel-preparation-toggle",
                "Cancel Setup",
                p,
                false,
                cx.listener(|this, _, _, cx| this.cancel_recording_preparation(cx)),
                true,
            )
            .w_full()
            .aria_description("Cancel bench preparation without recording.")
        });
        let calibrate_enabled = self.source == Source::Camera
            && matches!(s.phase, Phase::Running)
            && !self.close_state.borrow().blocks_actions()
            && !preparation_active
            && (calibrated_active || self.command_state.recording_can_start());
        let calibrate_toggle = observe_layout(
            button(
                "calibrate-toggle",
                if calibrated_active {
                    "Cancel Calibration"
                } else {
                    "Calibrate and Record"
                },
                p,
                false,
                cx.listener(|this, _, _, cx| {
                    if this.supervisor.calibrated_recording().is_active() {
                        this.cancel_calibrated_recording(cx)
                    } else {
                        this.start_calibration(cx)
                    }
                }),
                calibrate_enabled,
            )
            .aria_description(
                "Measure hot pixels, apply the mask, reopen and verify the camera, then record.",
            ),
            "calibrate-toggle",
            self.layout_observations.clone(),
        );
        let rerun_toggle = observe_layout(
            button(
                "rerun-toggle",
                self.command_state.rerun_label(),
                p,
                false,
                cx.listener(|this, _, _, cx| this.toggle_rerun(cx)),
                matches!(s.phase, Phase::Running)
                    && self.source == Source::Camera
                    && self.command_state.rerun_action_available(),
            )
            .aria_description("Open live events in Rerun."),
            "rerun-toggle",
            self.layout_observations.clone(),
        );
        let rail_open = observe_layout(
            observe_layout(
                button(
                    "open-recording-rail",
                    ui_design::OPEN_RECORDING_LABEL,
                    p,
                    false,
                    cx.listener(|this, _, _, cx| this.open_recording(cx)),
                    actions.open_recording.is_enabled(),
                )
                .w_full()
                .min_h(rems(ui_design::QUIET_CONTROL_MIN_HEIGHT_REM))
                .aria_description("Open an MCAP or EVT3 recording")
                .when_some(
                    actions.open_recording.blocked_reason(),
                    |element, reason| element.aria_description(reason),
                ),
                "open-recording-rail",
                self.layout_observations.clone(),
            ),
            "open-recording-action",
            self.layout_observations.clone(),
        );
        let replay_restart = observe_layout(
            button(
                "replay-from-start",
                ui_design::REPLAY_FROM_START_LABEL,
                p,
                false,
                cx.listener(|this, _, _, cx| this.replay_from_start(cx)),
                actions.replay_restart.is_enabled(),
            )
            .min_h(rems(ui_design::QUIET_CONTROL_MIN_HEIGHT_REM))
            .aria_description("Replay the loaded recording from the start."),
            "replay-from-start",
            self.layout_observations.clone(),
        );
        let replay_loop = observe_layout(
            replay_loop_toggle(
                actions.replay_loop_checked,
                actions.replay_loop.is_enabled(),
                p,
                cx.listener(|this, _, _, cx| this.toggle_replay_loop(cx)),
            )
            .aria_description(
                actions
                    .replay_loop
                    .blocked_reason()
                    .unwrap_or("Loop selection or full recording"),
            ),
            "replay-loop-toggle",
            self.layout_observations.clone(),
        );
        let focus_toggle = observe_layout(
            button(
                "preview-focus-toggle",
                "Enter Focus View",
                p,
                false,
                cx.listener(|this, _, window, cx| {
                    this.preview_focus_mode = true;
                    this.preview_focus_handle.focus(window, cx);
                    cx.notify();
                }),
                actions.focus.is_enabled(),
            )
            .w_full()
            .min_h(rems(ui_design::QUIET_CONTROL_MIN_HEIGHT_REM))
            .aria_description("Hide the rails and timeline to expand the preview."),
            "preview-focus-toggle",
            self.layout_observations.clone(),
        );
        let focus_exit = observe_layout(
            button(
                "preview-focus-exit",
                "Exit Focus View",
                p,
                false,
                cx.listener(|this, _, _, cx| {
                    this.preview_focus_mode = false;
                    cx.notify();
                }),
                true,
            )
            .min_h(rems(ui_design::QUIET_CONTROL_MIN_HEIGHT_REM))
            .aria_description("Restore the rails and timeline."),
            "preview-focus-exit",
            self.layout_observations.clone(),
        );
        let replay_actions = replay_mode.then(|| {
            div()
                .id("replay-playback-actions")
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .when(actions.replay_restart.is_visible(), |row| {
                    row.child(replay_restart)
                })
                .when(actions.replay_loop.is_visible(), |row| {
                    row.child(replay_loop)
                })
                .into_any_element()
        });
        let top_bar = design_controls::pane("capture-toolbar", "Session header", p)
            .role(Role::Toolbar)
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .child(status_row)
            .when_some(self.layout_observations.clone(), |bar, observations| {
                bar.child(layout_marker("capture-toolbar", observations))
            });

        let setup = setup_card(self, &s, p, output_folder_name.clone(), cx);
        let paint_evidence = self.paint_evidence.clone();
        let telemetry = self.telemetry.clone();
        let replay_analysis = self.replay_analysis.clone();
        let preview_source = self.source;
        let preview_textures = self.preview_textures.clone();
        let preview_errors = self.preview_errors.clone();
        let preview_view = self.preview_view.clone();
        let canvas_frame = preview_frame.clone();
        let preview_accent = p.accent;
        let event_selection_frozen = preview_view.borrow().has_selection_freeze();
        let preview_caption = if let Some(frame) = canvas_frame.as_ref() {
            if event_selection_frozen {
                format!("{}×{} sensor", frame.sensor_width, frame.sensor_height)
            } else if preview_view.borrow().zoom <= event_view::MIN_ZOOM {
                format!(
                    "{}×{} sensor. Drag to magnify, Shift-drag to freeze.",
                    frame.sensor_width, frame.sensor_height
                )
            } else {
                format!(
                    "{}×{} sensor. Shift-drag to freeze.",
                    frame.sensor_width, frame.sensor_height
                )
            }
        } else {
            String::new()
        };
        let preview_title = div()
            .w_full()
            .min_w(rems(0.0))
            .flex()
            .items_start()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(card_title(match self.centre_view {
                        CentreView::Events => "Event preview",
                        CentreView::Split => "Events + piezo contact",
                        CentreView::Piezo => "Piezo contact",
                    }))
                    .when(!preview_caption.is_empty(), |column| {
                        column.child(
                            ui_design::single_line(preview_caption)
                                .text_size(rems(ui_design::CAPTION_TEXT_REM))
                                .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                                .text_color(rgb(p.secondary)),
                        )
                    }),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        button(
                            "centre-view-events",
                            "Events",
                            p,
                            self.centre_view == CentreView::Events,
                            cx.listener(|this, _, _, cx| {
                                this.centre_view = CentreView::Events;
                                cx.notify();
                            }),
                            true,
                        )
                        .aria_label("Show event preview")
                        .min_h(rems(ui_design::QUIET_CONTROL_MIN_HEIGHT_REM)),
                    )
                    .child(
                        button(
                            "centre-view-split",
                            "Split",
                            p,
                            self.centre_view == CentreView::Split,
                            cx.listener(|this, _, _, cx| {
                                this.centre_view = CentreView::Split;
                                cx.notify();
                            }),
                            true,
                        )
                        .aria_label("Show event preview above piezo contact graph")
                        .min_h(rems(ui_design::QUIET_CONTROL_MIN_HEIGHT_REM)),
                    )
                    .child(
                        button(
                            "centre-view-piezo",
                            "Contact",
                            p,
                            self.centre_view == CentreView::Piezo,
                            cx.listener(|this, _, _, cx| {
                                this.centre_view = CentreView::Piezo;
                                cx.notify();
                            }),
                            true,
                        )
                        .aria_label("Show piezo contact timing graph full pane")
                        .min_h(rems(ui_design::QUIET_CONTROL_MIN_HEIGHT_REM)),
                    ),
            );
        let preview_footer = design_controls::pane("preview-footer", "Preview actions", p)
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .px_3()
            .py_2()
            .when(self.source != Source::Replay, |footer| {
                footer.child(button(
                    "toggle-preview",
                    self.command_state.preview_label(),
                    p,
                    false,
                    cx.listener(|this, _, _, cx| this.toggle_preview(cx)),
                    matches!(s.phase, Phase::Running)
                        && self.command_state.preview_action_available(),
                ))
            });
        let live_piezo_frame = s.piezo_frame.clone();
        let piezo_view_state = self.piezo_view.clone();
        let piezo_frame = {
            let mut view = piezo_view_state.borrow_mut();
            if let Some(frame) = &live_piezo_frame {
                view.last_frame = Some(frame.clone());
            }
            let display = view.display_frame();
            if let Some(frame) = &display {
                view.frame_start_us = frame.window_start_us;
                view.frame_end_us = frame.window_end_us;
            }
            display
        };
        let piezo_stats = piezo_frame.as_ref().map(|frame| frame.stats);
        let piezo_viewport = piezo_view_state.borrow().viewport;
        let piezo_overlay_range = piezo_view_state.borrow().overlay_range();
        let piezo_hover_text = {
            let hover_us = {
                let view = piezo_view_state.borrow();
                view.pointer
                    .hover_us()
                    .or_else(|| view.selection.draft().map(|(_, current)| current))
            };
            hover_us.and_then(|hover_us| {
                let frame = piezo_frame.as_ref()?;
                let bucket = frame.buckets.iter().find(|bucket| {
                    hover_us >= bucket.start_us
                        && hover_us < bucket.start_us + piezo_graph::BUCKET_US
                })?;
                Some(format!(
                    "{:.1} mV, {:.1}–{:.1} mV, {:.2} s",
                    bucket.median_mv,
                    bucket.q1_mv,
                    bucket.q3_mv,
                    (bucket.start_us - frame.window_start_us) as f32 / 1_000_000.0
                ))
            })
        };
        let piezo_phase_text = match s
            .diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.piezo.phase)
        {
            Some(capture_protocol::wire::PiezoPhase::Streaming) => "Streaming".to_owned(),
            Some(capture_protocol::wire::PiezoPhase::Connecting) => "Connecting".to_owned(),
            Some(capture_protocol::wire::PiezoPhase::Failed) => "Failed".to_owned(),
            Some(capture_protocol::wire::PiezoPhase::Absent) | None => {
                if piezo_frame.is_none() {
                    "No piezo device".to_owned()
                } else {
                    "Receiving samples".to_owned()
                }
            }
            _ => "Unknown".to_owned(),
        };
        let piezo_header_text = piezo_hover_text.unwrap_or_else(|| {
            let view = piezo_view_state.borrow();
            if view.has_selection_freeze() {
                "Frozen. Click outside to exit.".to_owned()
            } else if piezo_frame.is_some() && view.viewport.zoom() <= 1.0 {
                "Drag to select. Shift-drag to freeze.".to_owned()
            } else if piezo_frame.is_some() {
                "Shift-drag to freeze. Drag to pan.".to_owned()
            } else {
                piezo_phase_text.clone()
            }
        });
        let piezo_metrics = {
            let stats = piezo_stats;
            let value = |mv: f32| match stats {
                Some(_) => format!("{mv:.1} mV"),
                None => "—".to_owned(),
            };
            design_controls::pane("piezo-metrics", "Piezo contact metrics", p)
                .pt_3()
                .px_3()
                .pb_3()
                .gap_2()
                .child(section_label("PIEZO CONTACT", p))
                .child(ui_design::label_value_row(
                    "Status",
                    piezo_phase_text.clone(),
                    p,
                ))
                .child(ui_design::label_value_row(
                    "Median",
                    value(stats.map_or(0.0, |stats| stats.median_mv)),
                    p,
                ))
                .child(ui_design::label_value_row(
                    "Minimum",
                    value(stats.map_or(0.0, |stats| stats.min_mv)),
                    p,
                ))
                .child(ui_design::label_value_row(
                    "Maximum",
                    value(stats.map_or(0.0, |stats| stats.max_mv)),
                    p,
                ))
                .child(ui_design::label_value_row(
                    "Samples",
                    match stats {
                        Some(stats) => format!("{}", stats.samples),
                        None => "0".to_owned(),
                    },
                    p,
                ))
                .child(ui_design::label_value_row(
                    "Span",
                    match stats {
                        Some(stats) => format!("{:.2} s", stats.duration_s),
                        None => "—".to_owned(),
                    },
                    p,
                ))
                .child(quiet_caption("Last 10 s pin voltage (device clock)", p))
        };
        let event_metrics = {
            let diagnostics = s.diagnostics.as_ref();
            let acquisition = diagnostics.map(|diagnostics| &diagnostics.acquisition);
            let preview = diagnostics.map(|diagnostics| &diagnostics.preview);
            let event_rate_hz = acquisition
                .and_then(|acquisition| acquisition.total_rate_hz)
                .or(s.event_rate)
                .filter(|rate_hz| rate_hz.is_finite() && *rate_hz >= 0.0);
            let frame_sequence = preview
                .and_then(|preview| preview.sequence)
                .or_else(|| s.frame.as_ref().map(|frame| frame.sequence));
            let frame_sensor_clock_us =
                sensor_clock_us.or_else(|| s.frame.as_ref().map(|frame| frame.sensor_clock_us));
            design_controls::pane("event-details", "Event details", p)
                .pt_3()
                .px_3()
                .pb_3()
                .gap_2()
                .child(section_label("EVENT DETAILS", p))
                .child(ui_design::label_value_row(
                    "Rate",
                    match event_rate_hz {
                        Some(rate_hz) => format!("{rate_hz:.1} Hz"),
                        None => "Unavailable".to_owned(),
                    },
                    p,
                ))
                .child(ui_design::label_value_row(
                    "Total events",
                    display(acquisition.and_then(|acquisition| acquisition.total_events)),
                    p,
                ))
                .child(ui_design::label_value_row(
                    "Positive events",
                    display(acquisition.and_then(|acquisition| acquisition.positive_events)),
                    p,
                ))
                .child(ui_design::label_value_row(
                    "Negative events",
                    display(acquisition.and_then(|acquisition| acquisition.negative_events)),
                    p,
                ))
                .child(ui_design::label_value_row(
                    "Accumulation",
                    match preview.and_then(|preview| preview.accumulation_ms) {
                        Some(accumulation_ms) => format!("{accumulation_ms} ms"),
                        None => "Unavailable".to_owned(),
                    },
                    p,
                ))
                .child(ui_design::label_value_row(
                    "Frame",
                    display(frame_sequence),
                    p,
                ))
                .child(ui_design::label_value_row(
                    "Sensor clock",
                    match frame_sensor_clock_us {
                        Some(sensor_clock_us_value) => format!("{sensor_clock_us_value} µs"),
                        None => "Unavailable".to_owned(),
                    },
                    p,
                ))
        };
        let piezo_canvas_frame = piezo_frame.clone();
        let piezo_bg = p.inset;
        let piezo_border = p.border;
        let piezo_accent = p.accent;
        let piezo_danger = p.danger;
        let piezo_contact_overlay = design_controls::focusable_pane(
            "piezo-contact-view",
            "Piezo contact graph",
            p,
            &self.piezo_focus_handle,
            cx,
        )
        .bg(rgb(p.inset))
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
            let Some(action) = PiezoKeyAction::from_keystroke(&event.keystroke) else {
                return;
            };
            match action {
                PiezoKeyAction::CycleCentreView => {
                    this.centre_view = this.centre_view.toggled();
                }
                PiezoKeyAction::ExitFocusMode => {
                    let mut view = this.piezo_view.borrow_mut();
                    if view.selection.is_drafting() {
                        view.selection.cancel_draft();
                        view.pointer = PiezoPointerState::Idle { hover_us: None };
                    } else if view.has_selection_freeze() {
                        view.clear_selection();
                        view.restore_viewport_before_magnify();
                        view.pointer = PiezoPointerState::Idle { hover_us: None };
                    } else if view.restore_viewport_before_magnify() {
                        view.pointer = PiezoPointerState::Idle { hover_us: None };
                    } else if this.preview_focus_mode {
                        drop(view);
                        this.preview_focus_mode = false;
                    } else {
                        return;
                    }
                }
                PiezoKeyAction::ZoomIn => {
                    this.piezo_view.borrow_mut().zoom_at_fraction(0.5, 1.25);
                }
                PiezoKeyAction::ZoomOut => {
                    this.piezo_view.borrow_mut().zoom_at_fraction(0.5, 0.8);
                }
                PiezoKeyAction::ResetView => {
                    this.piezo_view.borrow_mut().reset_view();
                }
                PiezoKeyAction::PanLeft | PiezoKeyAction::PanRight => {
                    let mut view = this.piezo_view.borrow_mut();
                    let (start, end) = view.visible_window();
                    let delta = ((end - start) / 10) as i64;
                    let frame = (view.frame_start_us, view.frame_end_us);
                    let signed = if action == PiezoKeyAction::PanLeft {
                        -delta
                    } else {
                        delta
                    };
                    view.viewport.pan_by(frame.0, frame.1, signed);
                }
            }
            cx.notify();
            cx.stop_propagation();
        }))
        .on_scroll(cx.listener(|this, event: &gpui::ScrollEvent, _, cx| {
            let mut view = this.piezo_view.borrow_mut();
            let (visible_start, visible_end) = view.visible_window();
            let span = (visible_end - visible_start) as f32;
            if span <= 0.0 {
                return;
            }
            let fraction = match view.time_at_x(f32::from(event.position.x)) {
                Some(time_us) => ((time_us - visible_start) as f32 / span).clamp(0.0, 1.0),
                None => 0.5,
            };
            let amount = match event.delta {
                ScrollDelta::Pixels(delta) => f32::from(delta.y) * 0.01,
                ScrollDelta::Lines(delta) => delta.y * 0.12,
            };
            view.zoom_at_fraction(fraction, (-amount).exp2());
            cx.notify();
            cx.stop_propagation();
        }))
        .on_pinch(cx.listener(|this, event: &PinchEvent, _, cx| {
            this.piezo_view
                .borrow_mut()
                .zoom_at_fraction(0.5, (1.0 + event.delta).max(0.1));
            cx.notify();
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, event: &MouseDownEvent, window, cx| {
                this.piezo_focus_handle.focus(window, cx);
                this.piezo_view
                    .borrow_mut()
                    .begin_pointer(f32::from(event.position.x), event.modifiers.shift);
            }),
        )
        .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
            let pos_x = f32::from(event.position.x);
            let changed = {
                let mut view = this.piezo_view.borrow_mut();
                match view.pointer {
                    PiezoPointerState::Panning { .. } | PiezoPointerState::Selecting { .. } => {
                        view.drag_to(pos_x);
                        true
                    }
                    PiezoPointerState::Idle { hover_us } => {
                        let hover = view.time_at_x(pos_x);
                        let changed = hover_us != hover;
                        view.pointer = PiezoPointerState::Idle { hover_us: hover };
                        changed
                    }
                }
            };
            if changed {
                cx.notify();
            }
        }))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, event: &MouseUpEvent, _, cx| {
                this.piezo_view
                    .borrow_mut()
                    .end_pointer(f32::from(event.position.x));
                cx.notify();
            }),
        )
        .on_mouse_exit(cx.listener(|this, _, _, cx| {
            let mut view = this.piezo_view.borrow_mut();
            if matches!(view.pointer, PiezoPointerState::Idle { .. })
                && view.pointer.hover_us().is_some()
            {
                view.pointer = PiezoPointerState::Idle { hover_us: None };
                drop(view);
                cx.notify();
            }
        }))
        .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
            if event.click_count() >= 2 {
                this.piezo_view.borrow_mut().reset_view();
                cx.notify();
            }
        }))
        .when(self.centre_view == CentreView::Piezo, |overlay| {
            overlay.flex_1().min_h(rems(0.0))
        })
        .when(self.centre_view == CentreView::Split, |overlay| {
            overlay.flex_none().h(relative(0.45))
        })
        .child(
            div()
                .px_3()
                .py_2()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .text_size(rems(ui_design::BODY_TEXT_REM))
                        .line_height(rems(ui_design::BODY_LINE_HEIGHT_REM))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(p.text))
                        .child("Piezo contact"),
                )
                .child(
                    div()
                        .text_size(rems(ui_design::CAPTION_TEXT_REM))
                        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                        .text_color(rgb(p.secondary))
                        .child(piezo_header_text),
                ),
        )
        .child(
            div().relative().flex_1().min_h(rems(0.0)).child(
                canvas(
                    move |_, _, _| {},
                    move |bounds, _, window, _cx| {
                        window.paint_quad(gpui::quad(
                            bounds,
                            gpui::Corners::all(px(0.)),
                            rgb(piezo_bg),
                            gpui::Edges::all(px(0.)),
                            gpui::rgba(0x0000_0000),
                            gpui::BorderStyle::Solid,
                        ));
                        piezo_view_state.borrow_mut().bounds = Some(bounds);
                        let Some(frame) = piezo_canvas_frame.as_ref() else {
                            return;
                        };
                        let width: f32 = bounds.size.width.into();
                        let height: f32 = bounds.size.height.into();
                        let plot_width = width - 2.0 * PIEZO_PLOT_PAD_PX;
                        let plot_height = height - 2.0 * PIEZO_PLOT_PAD_PX;
                        if plot_width <= 0.0 || plot_height <= 0.0 {
                            return;
                        }
                        let (visible_start, visible_end) = piezo_viewport
                            .visible_window(frame.window_start_us, frame.window_end_us);
                        let visible_span = (visible_end - visible_start) as f32;
                        if visible_span <= 0.0 {
                            return;
                        }
                        let cache_hit = {
                            let view = piezo_view_state.borrow();
                            view.cached_frame_sequence == frame.sequence
                                && view.cached_visible_start_us == visible_start
                                && view.cached_visible_end_us == visible_end
                                && !view.cached_buckets.is_empty()
                        };
                        if !cache_hit {
                            let mut view = piezo_view_state.borrow_mut();
                            view.cached_buckets = frame
                                .buckets
                                .iter()
                                .copied()
                                .filter(|bucket| {
                                    bucket.start_us + piezo_graph::BUCKET_US > visible_start
                                        && bucket.start_us < visible_end
                                })
                                .collect();
                            view.cached_data_min_mv = view
                                .cached_buckets
                                .iter()
                                .map(|bucket| bucket.min_mv)
                                .fold(f32::MAX, f32::min);
                            view.cached_data_max_mv = view
                                .cached_buckets
                                .iter()
                                .map(|bucket| bucket.max_mv)
                                .fold(f32::MIN, f32::max);
                            view.cached_frame_sequence = frame.sequence;
                            view.cached_visible_start_us = visible_start;
                            view.cached_visible_end_us = visible_end;
                        }
                        let cached_view = piezo_view_state.borrow();
                        if cached_view.cached_buckets.is_empty() {
                            return;
                        }
                        let data_min = cached_view.cached_data_min_mv;
                        let data_max = cached_view.cached_data_max_mv;
                        let range_pad = (data_max - data_min).max(1.0) * 0.12;
                        let y_min = data_min - range_pad;
                        let y_max = data_max + range_pad;
                        let y_for = |mv: f32| -> f32 {
                            f32::from(bounds.origin.y)
                                + PIEZO_PLOT_PAD_PX
                                + (1.0 - (mv - y_min) / (y_max - y_min)) * plot_height
                        };
                        let x_for = |start_us: u64| -> f32 {
                            f32::from(bounds.origin.x)
                                + PIEZO_PLOT_PAD_PX
                                + ((start_us.saturating_sub(visible_start) as f32) / visible_span)
                                    * plot_width
                        };
                        for fraction in [0.25f32, 0.5, 0.75] {
                            window.paint_quad(gpui::quad(
                                Bounds::new(
                                    point(
                                        bounds.origin.x + px(PIEZO_PLOT_PAD_PX),
                                        px(y_for(y_min + (y_max - y_min) * fraction)),
                                    ),
                                    size(px(plot_width), px(1.)),
                                ),
                                gpui::Corners::all(px(0.)),
                                rgb(piezo_border).opacity(0.45),
                                gpui::Edges::all(px(0.)),
                                gpui::rgba(0x0000_0000),
                                gpui::BorderStyle::Solid,
                            ));
                        }
                        if let Some((sel_start, sel_end)) = piezo_overlay_range {
                            let x0 = x_for(sel_start);
                            let x1 = x_for(sel_end);
                            window.paint_quad(gpui::quad(
                                Bounds::new(
                                    point(
                                        px(x0),
                                        px(f32::from(bounds.origin.y) + PIEZO_PLOT_PAD_PX),
                                    ),
                                    size(px((x1 - x0).max(1.0)), px(plot_height)),
                                ),
                                gpui::Corners::all(px(0.)),
                                rgb(piezo_accent).opacity(0.12),
                                gpui::Edges::all(px(0.)),
                                gpui::rgba(0x0000_0000),
                                gpui::BorderStyle::Solid,
                            ));
                        }
                        let bucket_width =
                            plot_width * piezo_graph::BUCKET_US as f32 / visible_span;
                        let stride = if bucket_width >= 1.0 {
                            1
                        } else {
                            (1.0 / bucket_width).ceil() as usize
                        };
                        let quad_width = (bucket_width * stride as f32).max(1.0);
                        let mut median_line = PathBuilder::stroke(px(2.));
                        let mut first_point = true;
                        for bucket in cached_view.cached_buckets.iter().step_by(stride) {
                            let x = x_for(bucket.start_us);
                            window.paint_quad(gpui::quad(
                                Bounds::new(
                                    point(px(x), px(y_for(bucket.q3_mv))),
                                    size(
                                        px(quad_width),
                                        px(y_for(bucket.q1_mv) - y_for(bucket.q3_mv)),
                                    ),
                                ),
                                gpui::Corners::all(px(0.)),
                                rgb(piezo_accent).opacity(0.3),
                                gpui::Edges::all(px(0.)),
                                gpui::rgba(0x0000_0000),
                                gpui::BorderStyle::Solid,
                            ));
                            let center_x = x + quad_width / 2.0;
                            window.paint_quad(gpui::quad(
                                Bounds::new(
                                    point(px(center_x - 0.5), px(y_for(bucket.max_mv))),
                                    size(px(1.), px(y_for(bucket.min_mv) - y_for(bucket.max_mv))),
                                ),
                                gpui::Corners::all(px(0.)),
                                rgb(piezo_accent).opacity(0.45),
                                gpui::Edges::all(px(0.)),
                                gpui::rgba(0x0000_0000),
                                gpui::BorderStyle::Solid,
                            ));
                            if first_point {
                                median_line
                                    .move_to(point(px(center_x), px(y_for(bucket.median_mv))));
                                first_point = false;
                            }
                            median_line.line_to(point(px(center_x), px(y_for(bucket.median_mv))));
                        }
                        if let Ok(path) = median_line.build() {
                            window.paint_path(path, rgb(piezo_accent));
                        }
                        if let Some((sel_start, sel_end)) = piezo_overlay_range {
                            for edge_us in [sel_start, sel_end] {
                                window.paint_quad(gpui::quad(
                                    Bounds::new(
                                        point(
                                            px(x_for(edge_us)),
                                            px(f32::from(bounds.origin.y) + PIEZO_PLOT_PAD_PX),
                                        ),
                                        size(px(1.), px(plot_height)),
                                    ),
                                    gpui::Corners::all(px(0.)),
                                    rgb(piezo_accent).opacity(0.8),
                                    gpui::Edges::all(px(0.)),
                                    gpui::rgba(0x0000_0000),
                                    gpui::BorderStyle::Solid,
                                ));
                            }
                        }
                        for &index in &frame.onsets {
                            let Some(bucket) = frame.buckets.get(index) else {
                                continue;
                            };
                            if bucket.start_us + piezo_graph::BUCKET_US <= visible_start
                                || bucket.start_us >= visible_end
                            {
                                continue;
                            }
                            let x = x_for(bucket.start_us);
                            window.paint_quad(gpui::quad(
                                Bounds::new(
                                    point(px(x), bounds.origin.y + px(PIEZO_PLOT_PAD_PX)),
                                    size(px(2.), px(18.)),
                                ),
                                gpui::Corners::all(px(0.)),
                                rgb(piezo_danger),
                                gpui::Edges::all(px(0.)),
                                gpui::rgba(0x0000_0000),
                                gpui::BorderStyle::Solid,
                            ));
                        }
                    },
                )
                .absolute()
                .size_full(),
            ),
        );
        let preview = div()
            .id("preview-card")
            .debug_selector(|| "preview-card".to_owned())
            .relative()
            .flex()
            .flex_col()
            .gap_2()
            .flex_1()
            .min_h(rems(ui_design::MIN_PREVIEW_HEIGHT_REM))
            .when(!layout.rails, |preview| {
                preview
                    .gap_2()
                    .min_h(rems(ui_design::MIN_PREVIEW_HEIGHT_REM))
                    .flex_shrink_0()
            })
            .when(focus_mode, |preview| preview.p_2().gap_2())
            .child(
                design_controls::pane("preview-title-pane", "Preview", p)
                    .flex_row()
                    .items_center()
                    .px_3()
                    .py_2()
                    .child(preview_title),
            )
            .child(
                div()
                    .id("preview-panes")
                    .debug_selector(|| "preview-panes".to_owned())
                    .relative()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .flex_1()
                    .min_h(rems(if layout.rails && !focus_mode {
                        0.0
                    } else {
                        ui_design::MIN_PREVIEW_HEIGHT_REM + 2.0 * ui_design::PREVIEW_PANE_BORDER_REM
                    }))
                    .when(!layout.rails, |image| image.flex_shrink_0())
                    .w_full()
                    .when(self.centre_view != CentreView::Piezo, |panes| {
                        panes.child(
                            design_controls::focusable_pane(
                                "event-image",
                                "Event preview",
                                p,
                                &self.preview_focus_handle,
                                cx,
                            )
                            .relative()
                            .flex_1()
                            .min_h(rems(0.0))
                            .w_full()
                            .bg(rgb(p.inset))
                            .aria_description(
                                "Scroll or pinch to zoom, drag to pan, press C for views.",
                            )
                            .cursor_pointer()
                            .on_scroll(cx.listener(|this, event: &gpui::ScrollEvent, _, cx| {
                                let Some(bounds) = this.preview_view.borrow().bounds else {
                                    return;
                                };
                                let anchor = (
                                    f32::from(event.position.x - bounds.origin.x),
                                    f32::from(event.position.y - bounds.origin.y),
                                );
                                let amount = match event.delta {
                                    ScrollDelta::Pixels(delta) => f32::from(delta.y) * 0.01,
                                    ScrollDelta::Lines(delta) => delta.y * 0.12,
                                };
                                this.zoom_preview((-amount).exp2(), Some(anchor), cx);
                                cx.stop_propagation();
                            }))
                            .on_pinch(cx.listener(|this, event: &PinchEvent, _, cx| {
                                let Some(bounds) = this.preview_view.borrow().bounds else {
                                    return;
                                };
                                let anchor = (
                                    f32::from(event.position.x - bounds.origin.x),
                                    f32::from(event.position.y - bounds.origin.y),
                                );
                                this.zoom_preview((1.0 + event.delta).max(0.1), Some(anchor), cx);
                            }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                                    this.preview_focus_handle.focus(window, cx);
                                    let pos =
                                        (f32::from(event.position.x), f32::from(event.position.y));
                                    let drafting = this.preview_view.borrow_mut().begin_pointer(
                                        pos,
                                        event.modifiers.shift,
                                        this.source == Source::Replay,
                                    );
                                    if drafting {
                                        cx.notify();
                                    }
                                }),
                            )
                            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                                if !event.dragging() {
                                    return;
                                }
                                let pos =
                                    (f32::from(event.position.x), f32::from(event.position.y));
                                if this.preview_view.borrow_mut().drag_to(pos) {
                                    cx.notify();
                                }
                            }))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, event: &MouseUpEvent, _, cx| {
                                    let pos =
                                        (f32::from(event.position.x), f32::from(event.position.y));
                                    let frame = this.supervisor.snapshot().frame;
                                    let release =
                                        this.preview_view.borrow_mut().end_pointer(pos, frame);
                                    if let PreviewPointerRelease::RoiDraft(Some(roi)) = release {
                                        this.replay_analysis
                                            .update(cx, |panel, cx| panel.set_spatial_roi(roi, cx));
                                    }
                                    cx.notify();
                                }),
                            )
                            .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                                if event.click_count() >= 2 {
                                    this.fit_preview(cx);
                                }
                            }))
                            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                                if this.source == Source::Replay
                                    && !event.is_held
                                    && let Some(action) =
                                        this.playback_shortcuts().action_for(&event.keystroke)
                                {
                                    this.dispatch_playback_shortcut(action, cx);
                                    cx.stop_propagation();
                                    return;
                                }
                                let step = if event.keystroke.modifiers.shift {
                                    120.0
                                } else {
                                    40.0
                                };
                                let Some(action) =
                                    PreviewKeyAction::from_keystroke(&event.keystroke)
                                else {
                                    return;
                                };
                                match action {
                                    PreviewKeyAction::ExitFocusMode => {
                                        let handled = this
                                            .preview_view
                                            .borrow_mut()
                                            .cancel_draft_or_clear_selection();
                                        if handled {
                                            cx.notify();
                                        } else if !this.preview_focus_mode {
                                            return;
                                        } else {
                                            this.preview_focus_mode = false;
                                            cx.notify();
                                        }
                                    }
                                    PreviewKeyAction::TogglePreview => this.toggle_preview(cx),
                                    PreviewKeyAction::ZoomIn => this.zoom_preview(1.25, None, cx),
                                    PreviewKeyAction::ZoomOut => this.zoom_preview(0.8, None, cx),
                                    PreviewKeyAction::FitView => this.fit_preview(cx),
                                    PreviewKeyAction::CycleCentreView => {
                                        this.centre_view = this.centre_view.toggled();
                                    }
                                    PreviewKeyAction::PanLeft => this.pan_preview(step, 0.0, cx),
                                    PreviewKeyAction::PanRight => this.pan_preview(-step, 0.0, cx),
                                    PreviewKeyAction::PanUp => this.pan_preview(0.0, step, cx),
                                    PreviewKeyAction::PanDown => this.pan_preview(0.0, -step, cx),
                                }
                                cx.stop_propagation();
                            }))
                            .child(
                                canvas(
                                    move |_, _, _| {},
                                    move |bounds, _, window, cx| {
                                        let target = preview_textures
                                            .borrow()
                                            .target_for_paint(canvas_frame.as_ref());
                                        let Some(frame) = target else {
                                            preview_textures.borrow_mut().record_painted(None);
                                            schedule_preview_retirement(
                                                window,
                                                view_id,
                                                preview_textures.clone(),
                                                preview_errors.clone(),
                                            );
                                            return;
                                        };
                                        let rect = {
                                            let mut view = preview_view.borrow_mut();
                                            view.bounds = Some(bounds);
                                            view.frame_size =
                                                Some((frame.sensor_width, frame.sensor_height));
                                            view.fit_to_window = fit_to_window;
                                            view.clamp();
                                            let Some(base) = view.base_rect(bounds) else {
                                                return;
                                            };
                                            event_view::navigated_rect(
                                                base,
                                                bounds.size.width.into(),
                                                bounds.size.height.into(),
                                                view.zoom,
                                                view.pan.0,
                                                view.pan.1,
                                            )
                                        };
                                        {
                                            let image_bounds = Bounds::new(
                                                bounds.origin + point(px(rect.x), px(rect.y)),
                                                size(px(rect.width), px(rect.height)),
                                            );
                                            match window.paint_image(
                                                bounds,
                                                image_bounds,
                                                Default::default(),
                                                frame.image.clone(),
                                                0,
                                                false,
                                            ) {
                                                Ok(()) => {
                                                    if preview_source == Source::Replay
                                                        && frame.sensor_width > 0
                                                        && frame.sensor_height > 0
                                                    {
                                                        let overlay_roi = {
                                                            let view = preview_view.borrow();
                                                            match view.pointer {
                                                                PreviewPointerState::RoiDraft {
                                                                    start,
                                                                    end,
                                                                } => view
                                                                    .screen_box_to_roi(start, end),
                                                                _ => None,
                                                            }
                                                        }
                                                        .or_else(|| {
                                                            replay_analysis
                                                                .read(cx)
                                                                .active_spatial_roi_filter()
                                                        });
                                                        if let Some(roi) = overlay_roi
                                                            && !(roi.x_min == 0
                                                                && roi.y_min == 0
                                                                && roi.x_max_exclusive
                                                                    >= frame.sensor_width
                                                                && roi.y_max_exclusive
                                                                    >= frame.sensor_height)
                                                        {
                                                            let sx = rect.width
                                                                / frame.sensor_width as f32;
                                                            let sy = rect.height
                                                                / frame.sensor_height as f32;
                                                            let roi_bounds = Bounds::new(
                                                                image_bounds.origin
                                                                    + point(
                                                                        px(roi.x_min as f32 * sx),
                                                                        px(roi.y_min as f32 * sy),
                                                                    ),
                                                                size(
                                                                    px((roi.x_max_exclusive
                                                                        - roi.x_min)
                                                                        as f32
                                                                        * sx),
                                                                    px((roi.y_max_exclusive
                                                                        - roi.y_min)
                                                                        as f32
                                                                        * sy),
                                                                ),
                                                            );
                                                            window.paint_quad(gpui::quad(
                                                                roi_bounds,
                                                                gpui::Corners::all(px(1.0)),
                                                                gpui::rgba(0xffd23c1a),
                                                                gpui::Edges::all(px(2.0)),
                                                                gpui::rgb(0xffd23c),
                                                                gpui::BorderStyle::Solid,
                                                            ));
                                                        }
                                                    }
                                                    let magnify_draft = {
                                                        let view = preview_view.borrow();
                                                        match view.pointer {
                                                            PreviewPointerState::MagnifyDraft {
                                                                start,
                                                                end,
                                                                ..
                                                            } => Some((start, end)),
                                                            _ => None,
                                                        }
                                                    };
                                                    if let Some((start, end)) = magnify_draft {
                                                        let bounds_left: f32 =
                                                            bounds.origin.x.into();
                                                        let bounds_top: f32 =
                                                            bounds.origin.y.into();
                                                        let bounds_right = bounds_left
                                                            + f32::from(bounds.size.width);
                                                        let bounds_bottom = bounds_top
                                                            + f32::from(bounds.size.height);
                                                        let x_min = start
                                                            .0
                                                            .min(end.0)
                                                            .clamp(bounds_left, bounds_right);
                                                        let x_max = start
                                                            .0
                                                            .max(end.0)
                                                            .clamp(bounds_left, bounds_right);
                                                        let y_min = start
                                                            .1
                                                            .min(end.1)
                                                            .clamp(bounds_top, bounds_bottom);
                                                        let y_max = start
                                                            .1
                                                            .max(end.1)
                                                            .clamp(bounds_top, bounds_bottom);
                                                        if x_max > x_min && y_max > y_min {
                                                            window.paint_quad(gpui::quad(
                                                                Bounds::new(
                                                                    point(px(x_min), px(y_min)),
                                                                    size(
                                                                        px(x_max - x_min),
                                                                        px(y_max - y_min),
                                                                    ),
                                                                ),
                                                                gpui::Corners::all(px(1.0)),
                                                                rgb(preview_accent).opacity(0.15),
                                                                gpui::Edges::all(px(2.0)),
                                                                rgb(preview_accent),
                                                                gpui::BorderStyle::Solid,
                                                            ));
                                                        }
                                                    }
                                                    preview_textures
                                                        .borrow_mut()
                                                        .record_painted(Some(frame.clone()));
                                                    let changed =
                                                        preview_errors.borrow_mut().clear_paint();
                                                    if changed {
                                                        cx.notify(view_id);
                                                    }
                                                    schedule_preview_retirement(
                                                        window,
                                                        view_id,
                                                        preview_textures.clone(),
                                                        preview_errors.clone(),
                                                    );
                                                    let is_requested = canvas_frame
                                                        .as_ref()
                                                        .is_some_and(|requested| {
                                                            std::sync::Arc::ptr_eq(
                                                                requested, &frame,
                                                            )
                                                        });
                                                    if is_requested {
                                                        telemetry.update(cx, |panel, cx| {
                                                            panel.observe_painted_frame(
                                                                preview_source,
                                                                frame.sequence,
                                                                cx,
                                                            )
                                                        });
                                                        let positive = frame.positive_count;
                                                        let negative = frame.negative_count;
                                                        paint_evidence.set((
                                                            frame.sequence,
                                                            positive,
                                                            negative,
                                                        ));
                                                        if preview_source == Source::Replay {
                                                            let _ = replay_analysis.update(
                                                                cx,
                                                                |panel, cx| {
                                                                    panel.preview_frame_painted(
                                                                        frame.sequence,
                                                                        frame.sensor_clock_us,
                                                                        cx,
                                                                    )
                                                                },
                                                            );
                                                        }
                                                        if runtime_probe::enabled() {
                                                            runtime_probe::notify();
                                                        }
                                                    }
                                                }
                                                Err(error) => {
                                                    let message = error.to_string();
                                                    let changed = {
                                                        let mut errors =
                                                            preview_errors.borrow_mut();
                                                        if errors.paint_message()
                                                            == Some(message.as_str())
                                                        {
                                                            false
                                                        } else {
                                                            errors.set_paint(message);
                                                            true
                                                        }
                                                    };
                                                    if changed {
                                                        cx.notify(view_id);
                                                    }
                                                }
                                            }
                                        }
                                    },
                                )
                                .size_full(),
                            )
                            .when(event_selection_frozen, |pane| {
                                pane.child(
                                    div()
                                        .absolute()
                                        .top_2()
                                        .left_2()
                                        .px_2()
                                        .py_1()
                                        .rounded_sm()
                                        .bg(rgb(p.surface))
                                        .border(rems(0.0625))
                                        .border_color(rgb(p.accent))
                                        .text_size(rems(ui_design::CAPTION_TEXT_REM))
                                        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                                        .text_color(rgb(p.secondary))
                                        .child("Frozen. Esc to exit."),
                                )
                            })
                            .when(focus_mode, |pane| {
                                pane.child(
                                    div()
                                        .absolute()
                                        .top_2()
                                        .right_2()
                                        .p_1()
                                        .rounded_md()
                                        .bg(rgb(p.surface))
                                        .border(rems(0.0625))
                                        .border_color(rgb(p.border))
                                        .child(focus_exit),
                                )
                            })
                            .when_some(
                                self.layout_observations.clone(),
                                |pane, observations| {
                                    pane.child(layout_marker("event-image", observations))
                                },
                            ),
                        )
                    })
                    .when(self.centre_view != CentreView::Events, |image| {
                        image.child(piezo_contact_overlay)
                    }),
            )
            .when(!focus_mode && self.source != Source::Replay, |preview| {
                preview.child(preview_footer)
            })
            .when_some(self.layout_observations.clone(), |preview, observations| {
                preview.child(layout_marker("preview-card", observations))
            });

        let recording_phase = self.command_state.recording_phase();
        let recording_file = self
            .command_state
            .recording_path()
            .and_then(|path| Path::new(path).file_name())
            .map(|name| name.to_string_lossy().into_owned());
        let recording = RecordingPresentation::from_state(
            recording_phase,
            active,
            recording_file.as_deref(),
            self.pending_recording_path.as_deref(),
            &output_folder_name,
        );
        let recording_note = recording.note;
        let can_name_recording = recording.editable;
        let recording_name = recording.name.clone();
        let recording_file_context = recording.context.clone();
        let pending_name_editing = self
            .inline_name_edit
            .is_editing(InlineNameTarget::NextRecording);
        let pending_name_input = if pending_name_editing {
            self.inline_name_edit
                .payload()
                .map(|session| session.input.clone())
        } else {
            None
        };
        let pending_name_error = if pending_name_editing {
            self.inline_name_edit.error().map(str::to_owned)
        } else {
            None
        };
        let recording_name_body = if let Some(input) = pending_name_input {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(rems(ui_design::CAPTION_TEXT_REM))
                        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                        .text_color(rgb(p.secondary))
                        .child("FILE NAME"),
                )
                .child(input)
                .when_some(pending_name_error, |column, error| {
                    column.child(
                        div()
                            .text_size(rems(ui_design::CAPTION_TEXT_REM))
                            .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                            .text_color(rgb(p.danger))
                            .child(error),
                    )
                })
                .child(
                    div()
                        .text_size(rems(ui_design::CAPTION_TEXT_REM))
                        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                        .text_color(rgb(p.secondary))
                        .child(InlineNameTarget::NextRecording.cancel_hint()),
                )
        } else {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(rems(ui_design::CAPTION_TEXT_REM))
                        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                        .text_color(rgb(p.secondary))
                        .child("FILE NAME"),
                )
                .child(
                    div()
                        .w_full()
                        .min_w(rems(0.0))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .font_weight(FontWeight::MEDIUM)
                        .child(recording_name),
                )
                .child(
                    div()
                        .w_full()
                        .min_w(rems(0.0))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(rems(ui_design::CAPTION_TEXT_REM))
                        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                        .text_color(rgb(p.secondary))
                        .child(recording_file_context),
                )
        };
        let recording_name_row = div()
            .id("recording-name-action")
            .tab_index(0)
            .tab_stop(can_name_recording && !pending_name_editing)
            .role(if pending_name_editing {
                Role::Group
            } else {
                Role::Button
            })
            .aria_label(if pending_name_editing {
                "Recording file name editor"
            } else {
                "Recording file name"
            })
            .aria_keyshortcuts("Enter Space")
            .focus_visible(|style| style.border_color(rgb(p.accent)))
            .w_full()
            .min_w_0()
            .flex()
            .items_center()
            .gap_2()
            .p_2()
            .rounded_md()
            .border(rems(0.0625))
            .border_color(rgb(p.control_border))
            .bg(rgb(p.inset))
            .when(can_name_recording && !pending_name_editing, |row| {
                row.cursor_pointer()
                    .hover(|style| style.border_color(rgb(p.accent)).bg(rgb(p.surface)))
            })
            .child(recording_name_body)
            .when(!pending_name_editing, |row| {
                row.child(
                    div()
                        .flex_none()
                        .text_size(rems(ui_design::SECTION_TEXT_REM))
                        .text_color(rgb(if can_name_recording {
                            p.accent
                        } else {
                            p.disabled_text
                        }))
                        .child("✎"),
                )
            })
            .when(can_name_recording && !pending_name_editing, |row| {
                row.aria_description("Choose the file name for the next recording")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.begin_pending_recording_name(window, cx)
                    }))
            });
        let calibration_status = self.calibrated_recording_status();
        let calibration_warning = (self.source == Source::Camera
            && !calibrated_active
            && !s.hot_pixel_calibration.is_current())
        .then_some("Hot pixels not calibrated");
        let bench_state = self.supervisor.bench_state();
        let bench_status = self.supervisor.bench_displays_required().then(|| {
            format!(
                "Bench displays: wavegen {}, scope {}.",
                bench_display_token(&bench_state.wavegen_display),
                bench_display_token(&bench_state.scope_display)
            )
        });
        let (
            bench_displays_selected,
            auto_setup_bench_selected,
            auto_connect_selected,
            auto_calibrate_selected,
            auto_wavegen_selected,
            auto_scope_selected,
        ) = self
            .preferences
            .lock()
            .map(|preferences| {
                (
                    preferences.darken_bench_displays(),
                    preferences.auto_setup_bench(),
                    preferences.auto_setup_camera_connect(),
                    preferences.auto_setup_hot_pixel_calibration(),
                    preferences.auto_setup_wavegen(),
                    preferences.auto_setup_scope(),
                )
            })
            .unwrap_or_else(|poisoned| {
                let preferences = poisoned.into_inner();
                (
                    preferences.darken_bench_displays(),
                    preferences.auto_setup_bench(),
                    preferences.auto_setup_camera_connect(),
                    preferences.auto_setup_hot_pixel_calibration(),
                    preferences.auto_setup_wavegen(),
                    preferences.auto_setup_scope(),
                )
            });
        let preview_error = self.preview_errors.borrow().message();
        let preview_error_detail = self.preview_errors.borrow().detail();
        let command_problem = self.command_state.problem();
        let command_message = self.command_state.message().map(str::to_owned);
        let session_diagnostic = session_diagnostics::SessionDiagnostic::primary(&s.session_errors)
            .cloned()
            .or_else(|| {
                (s.phase == Phase::Error).then(|| {
                    session_diagnostics::SessionDiagnostic::from_terminal(s.source, &s.message)
                })
            });
        let preparation_snapshot = self.supervisor.recording_preparation();
        let preparation_alert = recording_preparation_alert(&preparation_snapshot);
        let calibration_alert = match calibrated_recording.stage() {
            CalibratedRecordingStage::Failed => Some(design_controls::AlertState::danger(
                "Hot-pixel calibration failed",
                ensure_sentence_period(
                    &calibrated_recording
                        .failure()
                        .map(process_supervisor::CalibratedRecordingFailure::copy)
                        .unwrap_or_else(|| "Hot-pixel calibration failed.".into()),
                ),
            )),
            CalibratedRecordingStage::Cancelled => Some(design_controls::AlertState::warning(
                "Hot-pixel calibration cancelled",
                ensure_sentence_period(
                    &calibrated_recording
                        .cancellation()
                        .map(process_supervisor::CalibratedRecordingCancellation::copy)
                        .unwrap_or_else(|| "Hot-pixel calibration was cancelled.".into()),
                ),
            )),
            CalibratedRecordingStage::Idle
            | CalibratedRecordingStage::Baseline
            | CalibratedRecordingStage::Apply
            | CalibratedRecordingStage::Reopen
            | CalibratedRecordingStage::Verification
            | CalibratedRecordingStage::RecordingStart
            | CalibratedRecordingStage::Completed => None,
        };
        let bench_alert = bench_instrument_alert(
            preferences.active_bench_targets(),
            preferences.darken_bench_displays(),
            &bench_state,
        );
        let (recording_alert, recording_alert_source) = if let Some(problem) = command_problem
            .as_ref()
            .filter(|problem| problem.topic == command_state::NoticeTopic::Recording)
        {
            (
                Some(command_problem_alert(problem)),
                Some(RecordingAlertSource::Command),
            )
        } else if let Some(alert) = preparation_alert.clone() {
            (Some(alert), Some(RecordingAlertSource::Preparation))
        } else if let Some(alert) = calibration_alert.clone() {
            (Some(alert), Some(RecordingAlertSource::Calibration))
        } else if let Some(alert) = bench_alert.clone() {
            (Some(alert), Some(RecordingAlertSource::Bench))
        } else {
            (None, None)
        };
        let bench_alert_shown_in_recording =
            recording_alert_source == Some(RecordingAlertSource::Bench);
        let preparation_alert_shown = matches!(
            recording_alert_source,
            Some(RecordingAlertSource::Preparation)
        ) || (recording_alert_source
            == Some(RecordingAlertSource::Command)
            && preparation_alert.is_some());
        let calibration_alert_shown =
            recording_alert_source == Some(RecordingAlertSource::Calibration);
        let bench_setup_status = self.bench_setup_status();
        let preparation_status = self.recording_preparation_status();
        let recording_auto_setup_toggle = design_controls::labelled_row(
            "⚙",
            p.secondary,
            "Auto-setup bench",
            Some("Stage on launch, arm on record".to_owned()),
            p,
            design_controls::toggle_switch(
                "recording-auto-setup-toggle",
                "Auto-setup bench",
                "Stage on launch, arm on record",
                p,
                auto_setup_bench_selected,
                move |this, cx| this.toggle_bench_section(BenchSectionToggle::MasterAutoSetup, cx),
                &*cx,
            ),
        );
        let recording_auto_connect_toggle = auto_setup_bench_selected.then(|| {
            design_controls::labelled_row(
                "◉",
                p.secondary,
                "Auto-connect EVK4",
                Some("Start preview at launch".to_owned()),
                p,
                design_controls::toggle_switch(
                    "recording-auto-connect-toggle",
                    "Auto-connect EVK4",
                    "Start the camera preview at launch",
                    p,
                    auto_connect_selected,
                    move |this, cx| {
                        this.toggle_bench_section(BenchSectionToggle::CameraConnect, cx)
                    },
                    &*cx,
                ),
            )
        });
        let recording_auto_calibrate_toggle = auto_setup_bench_selected.then(|| {
            design_controls::labelled_row(
                "✦",
                p.secondary,
                "Pre-calibrate pixels",
                Some("On connect and before recording".to_owned()),
                p,
                design_controls::toggle_switch(
                    "recording-auto-calibrate-toggle",
                    "Pre-calibrate pixels",
                    "Calibrate hot pixels on connect and before recording",
                    p,
                    auto_calibrate_selected,
                    move |this, cx| {
                        this.toggle_bench_section(BenchSectionToggle::HotPixelCalibration, cx)
                    },
                    &*cx,
                ),
            )
        });
        let recording_auto_wavegen_toggle = auto_setup_bench_selected.then(|| {
            design_controls::labelled_row(
                "∿",
                p.secondary,
                "Wavegen 33521A",
                Some("Stage output off, arm on record".to_owned()),
                p,
                design_controls::toggle_switch(
                    "recording-auto-wavegen-toggle",
                    "Wavegen 33521A",
                    "Configure 33521A wavegen",
                    p,
                    auto_wavegen_selected,
                    move |this, cx| this.toggle_bench_section(BenchSectionToggle::Wavegen, cx),
                    &*cx,
                ),
            )
        });
        let recording_auto_scope_toggle = auto_setup_bench_selected.then(|| {
            design_controls::labelled_row(
                "⌁",
                p.secondary,
                "Scope DSO-X 2024A",
                Some("Apply CH4 scale and timebase".to_owned()),
                p,
                design_controls::toggle_switch(
                    "recording-auto-scope-toggle",
                    "Scope DSO-X 2024A",
                    "Configure DSO-X 2024A scope",
                    p,
                    auto_scope_selected,
                    move |this, cx| this.toggle_bench_section(BenchSectionToggle::Scope, cx),
                    &*cx,
                ),
            )
        });
        let recording_bench_settings = auto_setup_bench_selected.then(|| {
            button(
                "recording-bench-settings",
                "Bench Preset Settings…",
                p,
                false,
                cx.listener(|this, _, _, cx| {
                    this.open_settings_group("settings-group-bench", "Bench instruments", cx)
                }),
                true,
            )
            .w_full()
            .aria_description("Edit bench presets in Settings")
        });
        let recording_bench_toggle = design_controls::labelled_row(
            "◐",
            p.secondary,
            "Darken bench displays",
            Some("Blank bench screens while recording".to_owned()),
            p,
            design_controls::toggle_switch(
                "recording-bench-toggle",
                "Darken bench displays",
                "Blank bench screens while recording",
                p,
                bench_displays_selected,
                move |this, cx| this.toggle_bench_displays(cx),
                &*cx,
            ),
        );
        let voice_commands_selected = self
            .preferences
            .lock()
            .map(|preferences| preferences.voice_commands())
            .unwrap_or_else(|poisoned| poisoned.into_inner().voice_commands());
        let voice_listener_status = self
            .voice_listener_status
            .lock()
            .map(|status| status.clone())
            .unwrap_or_else(|poisoned| poisoned.into_inner().clone());
        let voice_status =
            voice_commands_selected.then(|| voice_listener_caption(&voice_listener_status));
        let recording_voice_toggle = design_controls::labelled_row(
            "♪",
            p.secondary,
            "Voice commands",
            Some("Hex dictation when active".to_owned()),
            p,
            design_controls::toggle_switch(
                "recording-voice-toggle",
                "Voice commands",
                "Use Hex voice commands when active",
                p,
                voice_commands_selected,
                move |this, cx| this.toggle_voice_commands(cx),
                &*cx,
            ),
        );
        let actions_blocked = self.close_state.borrow().blocks_actions();
        let recording_recheck_usb =
            (auto_setup_bench_selected || bench_displays_selected).then(|| {
                design_controls::action_button_enabled(
                    design_controls::ActionButtonSpec {
                        id: "recheck-usb-bench",
                        label: "Recheck USB",
                        description: "Search USB hubs again for bench instruments.",
                        emphasis: design_controls::ActionEmphasis::Secondary,
                    },
                    !actions_blocked,
                    p,
                    |this, cx| this.recheck_bench_usb(cx),
                    &*cx,
                )
                .w_full()
            });
        let recording_controls =
            design_controls::titled_pane("recording-pane", "Recording", card_title("Recording"), p)
                .child(recording_name_row)
                .child(record_toggle)
                .when_some(cancel_preparation_toggle, |card, control| {
                    card.child(control)
                })
                .child(calibrate_toggle.w_full())
                .child(recording_auto_setup_toggle)
                .when_some(recording_auto_connect_toggle, |card, row| card.child(row))
                .when_some(recording_auto_calibrate_toggle, |card, row| card.child(row))
                .when_some(recording_auto_wavegen_toggle, |card, row| card.child(row))
                .when_some(recording_auto_scope_toggle, |card, row| card.child(row))
                .when_some(recording_bench_settings, |card, control| {
                    card.child(control)
                })
                .child(recording_bench_toggle)
                .child(recording_voice_toggle)
                .when_some(recording_alert, |card, alert_state| {
                    card.child(design_controls::alert(
                        "recording-warning-alert",
                        alert_state,
                        p,
                        Vec::new(),
                        Vec::new(),
                    ))
                })
                .when_some(
                    preparation_status.filter(|_| !preparation_alert_shown),
                    |card, status| card.child(quiet_caption(status, p)),
                )
                .when_some(
                    bench_setup_status.filter(|_| !bench_alert_shown_in_recording),
                    |card, status| card.child(quiet_caption(status, p)),
                )
                .when_some(voice_status, |card, status| {
                    card.child(quiet_caption(status, p))
                })
                .when_some(
                    calibration_status.filter(|_| !calibration_alert_shown),
                    |card, status| card.child(quiet_caption(status, p)),
                )
                .when_some(calibration_warning, |card, warning| {
                    card.child(quiet_caption(warning, p))
                })
                .when_some(
                    bench_status.filter(|_| !bench_alert_shown_in_recording),
                    |card, status| card.child(quiet_caption(status, p)),
                )
                .when_some(recording_recheck_usb, |card, control| card.child(control))
                .child(
                    ui_design::action_row()
                        .child(
                            button(
                                "choose-folder",
                                "Change Folder",
                                p,
                                false,
                                cx.listener(|this, _, _, cx| this.choose_output(cx)),
                                !active,
                            )
                            .flex_1(),
                        )
                        .child(
                            button(
                                "open-output-folder",
                                "Open Folder",
                                p,
                                false,
                                cx.listener(|this, _, _, cx| this.output_folder(cx)),
                                true,
                            )
                            .flex_1(),
                        ),
                )
                .child(
                    div()
                        .text_size(rems(ui_design::CAPTION_TEXT_REM))
                        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                        .text_color(rgb(p.secondary))
                        .child(recording_note),
                )
                .when_some(
                    self.layout_observations.clone(),
                    |controls, observations| {
                        controls.child(layout_marker("session-controls", observations))
                    },
                );

        let telemetry_summary_text = self.telemetry.read(cx).compact_summary();
        let telemetry_parts = telemetry_summary_text
            .split(" · ")
            .filter(|part| !part.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let telemetry_summary = div()
            .id("telemetry-summary")
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .items_stretch()
            .gap_2()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .children(telemetry_parts.into_iter().map(|part| {
                        div()
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .bg(rgb(p.inset))
                            .font_family(ui_design::METRIC_FONT_FAMILY)
                            .text_size(rems(ui_design::CAPTION_TEXT_REM))
                            .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                            .text_color(rgb(p.secondary))
                            .child(part)
                    })),
            )
            .child(div().w_full().flex().justify_end().child(observe_layout(
                button(
                    "telemetry-details-toggle",
                    telemetry_details_label(self.show_telemetry_details),
                    p,
                    false,
                    cx.listener(|this, _, _, cx| this.toggle_telemetry_details(cx)),
                    true,
                ),
                "telemetry-details-toggle",
                self.layout_observations.clone(),
            )))
            .when_some(self.layout_observations.clone(), |summary, observations| {
                summary.child(layout_marker("telemetry-summary", observations))
            });
        let telemetry_details = div()
            .id("telemetry-details")
            .w_full()
            .min_w_0()
            .child(self.telemetry.clone())
            .when_some(self.layout_observations.clone(), |details, observations| {
                details.child(layout_marker("telemetry-details", observations))
            });
        let mut detail_parts = Vec::new();
        if !self.status.is_empty() {
            detail_parts.push(self.status.clone());
        }
        if !s.message.is_empty()
            && !detail_parts
                .iter()
                .any(|part| part.contains(s.message.as_str()))
        {
            detail_parts.push(s.message.clone());
        }
        if let Some(message) = command_message.as_ref() {
            let normalized_message = normalize_sentence_joins(message);
            if !detail_parts.iter().any(|part| {
                part.contains(message.as_str()) || part.contains(normalized_message.as_str())
            }) {
                detail_parts.push(normalized_message);
            }
        }
        if let Some(detail) = preview_error_detail.as_ref()
            && !detail_parts
                .iter()
                .any(|part| part.contains(detail.as_str()))
        {
            detail_parts.push(detail.clone());
        }
        if let Some(warning) = self.settings_load_warning.as_ref()
            && !detail_parts
                .iter()
                .any(|part| part.contains(warning.as_str()))
        {
            detail_parts.push(format!("Settings: {warning}"));
        }
        let recording_file_bytes = recording_file_size_bytes(
            &s,
            recording_phase,
            self.command_state.recording_path().is_some(),
        );
        let recording_file_size_visible = matches!(
            recording_phase,
            Some(
                capture_protocol::wire::RecordingPhase::Starting
                    | capture_protocol::wire::RecordingPhase::Recording
                    | capture_protocol::wire::RecordingPhase::Flushing
                    | capture_protocol::wire::RecordingPhase::Completed
                    | capture_protocol::wire::RecordingPhase::Failed
            )
        ) || recording_file_bytes.is_some();
        if recording_file_size_visible {
            detail_parts.push(format!(
                "Recording file size: {}",
                ui_design::format_binary_bytes(recording_file_bytes)
            ));
        }
        let session_detail_text = detail_parts.join("\n");
        let session_details_available = !session_detail_text.is_empty() || s.diagnostics.is_some();
        let status_text = if (s.phase == Phase::Idle
            || (self.source == Source::Replay && s.phase == Phase::Completed))
            && !self.status.is_empty()
        {
            self.status.clone()
        } else {
            phase.to_owned()
        };
        let status_symbol = if active { "●" } else { "○" };
        let session_message = if let Some(diagnostic) = session_diagnostic {
            let tone = if diagnostic.kind == session_diagnostics::DiagnosticKind::CameraUnavailable
            {
                design_controls::AlertTone::Warning
            } else {
                design_controls::AlertTone::Danger
            };
            let retry_enabled = diagnostic.can_retry_camera() && !active;
            let details_toggle = observe_layout(
                button(
                    "session-error-details-toggle",
                    if self.show_error_details {
                        "Hide Details"
                    } else {
                        "Show Details"
                    },
                    p,
                    false,
                    cx.listener(|this, _, _, cx| this.toggle_error_details(cx)),
                    true,
                )
                .role(Role::Button)
                .aria_expanded(self.show_error_details)
                .track_focus(&self.error_details_focus_handle.clone().tab_stop(true)),
                "session-error-details-toggle",
                self.layout_observations.clone(),
            );
            let copy_button = observe_layout(
                button(
                    "session-error-copy",
                    "Copy Details",
                    p,
                    false,
                    cx.listener(|this, _, _, cx| this.copy_session_error_details(cx)),
                    true,
                ),
                "session-error-copy",
                self.layout_observations.clone(),
            );
            let retry_button = observe_layout(
                button(
                    "session-error-retry",
                    "Retry Camera",
                    p,
                    false,
                    cx.listener(|this, _, _, cx| this.retry_camera(cx)),
                    retry_enabled,
                )
                .track_focus(
                    &self
                        .error_retry_focus_handle
                        .clone()
                        .tab_stop(retry_enabled),
                ),
                "session-error-retry",
                self.layout_observations.clone(),
            );
            let mut actions = Vec::new();
            if retry_enabled {
                actions.push(retry_button.into_any_element());
            }
            actions.push(details_toggle.into_any_element());
            actions.push(copy_button.into_any_element());
            let mut body = Vec::new();
            if diagnostic.kind != session_diagnostics::DiagnosticKind::CameraUnavailable {
                body.push(
                    div()
                        .id("session-error-cause")
                        .whitespace_normal()
                        .child(diagnostic.cause())
                        .into_any_element(),
                );
            }
            body.push(
                div()
                    .id("session-error-recovery")
                    .whitespace_normal()
                    .text_color(rgb(p.secondary))
                    .child(diagnostic.recovery())
                    .into_any_element(),
            );
            if self.show_error_details {
                let mut details = div()
                    .id("session-error-details")
                    .w_full()
                    .min_w_0()
                    .max_h(rems(7.5))
                    .overflow_y_scroll()
                    .font_family(ui_design::METRIC_FONT_FAMILY)
                    .text_size(rems(ui_design::CAPTION_TEXT_REM))
                    .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                    .text_color(rgb(p.secondary))
                    .child(diagnostic.display_detail());
                if let Some(observations) = self.layout_observations.clone() {
                    details =
                        details.child(layout_marker("session-error-detail-text", observations));
                }
                body.push(details.into_any_element());
            }
            if let Some(observations) = self.layout_observations.clone() {
                body.push(
                    layout_marker("session-error-panel-bounds", observations).into_any_element(),
                );
            }
            let panel = design_controls::alert(
                "session-error-panel",
                design_controls::AlertState::new(tone, diagnostic.title(), ""),
                p,
                body,
                actions,
            );
            div()
                .id("session-status")
                .role(Role::Status)
                .w_full()
                .min_w_0()
                .child(panel)
                .when_some(self.layout_observations.clone(), |status, observations| {
                    status.child(layout_marker("session-status", observations))
                })
        } else {
            let details_toggle = session_details_available.then(|| {
                observe_layout(
                    button(
                        "session-details-toggle",
                        session_details_label(self.show_session_details),
                        p,
                        false,
                        cx.listener(|this, _, _, cx| {
                            this.show_session_details = !this.show_session_details;
                            cx.notify();
                        }),
                        true,
                    )
                    .role(Role::Button)
                    .aria_expanded(self.show_session_details),
                    "session-details-toggle",
                    self.layout_observations.clone(),
                )
            });
            let diagnostics_copy = session_details_available.then(|| {
                observe_layout(
                    button(
                        "session-diagnostics-copy",
                        "Copy Diagnostics",
                        p,
                        false,
                        cx.listener(|this, _, _, cx| this.copy_diagnostics(cx)),
                        true,
                    ),
                    "session-diagnostics-copy",
                    self.layout_observations.clone(),
                )
            });
            let details_actions = details_toggle.zip(diagnostics_copy);
            let details_panel =
                (self.show_session_details && session_details_available).then(|| {
                    div()
                        .id("session-details")
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .child("Session details"),
                        )
                        .child(
                            div()
                                .id("session-details-text")
                                .w_full()
                                .min_w_0()
                                .max_h(rems(7.5))
                                .overflow_y_scroll()
                                .font_family(ui_design::METRIC_FONT_FAMILY)
                                .text_size(rems(ui_design::CAPTION_TEXT_REM))
                                .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                                .text_color(rgb(p.secondary))
                                .child(session_detail_text.clone()),
                        )
                        .child(div().flex().flex_wrap().gap_2().child(button(
                            "session-details-copy",
                            "Copy Diagnostics",
                            p,
                            false,
                            cx.listener(|this, _, _, cx| this.copy_diagnostics(cx)),
                            true,
                        )))
                        .when_some(self.layout_observations.clone(), |details, observations| {
                            details.child(layout_marker("session-details-bounds", observations))
                        })
                });
            let diagnostics_alert: Option<(
                &'static str,
                design_controls::AlertState,
                Vec<AnyElement>,
            )> = if let Some(error) = preview_error.as_ref() {
                Some((
                    "diagnostics-preview-alert",
                    design_controls::AlertState::danger(
                        "Preview failed",
                        ensure_sentence_period(&normalize_sentence_joins(error)),
                    ),
                    Vec::new(),
                ))
            } else if let Some(problem) = command_problem.as_ref() {
                Some((
                    "diagnostics-command-alert",
                    command_problem_alert(problem),
                    Vec::new(),
                ))
            } else if let Some(alert) = preparation_alert.clone() {
                Some(("diagnostics-preparation-alert", alert, Vec::new()))
            } else if let Some(alert) = calibration_alert.clone() {
                Some(("diagnostics-calibration-alert", alert, Vec::new()))
            } else if let Some(alert) = bench_alert.clone() {
                Some((
                    "diagnostics-bench-alert",
                    alert,
                    vec![
                        button(
                            "diagnostics-recheck-usb",
                            "Recheck USB",
                            p,
                            false,
                            cx.listener(|this, _, _, cx| this.recheck_bench_usb(cx)),
                            !actions_blocked,
                        )
                        .into_any_element(),
                    ],
                ))
            } else if self.settings_load_warning.is_some() {
                Some((
                    "settings-warning",
                    design_controls::AlertState::warning(
                        "Settings need attention",
                        "Settings couldn't be loaded. Defaults are active.",
                    ),
                    vec![
                        button(
                            "settings-warning-open",
                            "Review Settings",
                            p,
                            false,
                            cx.listener(|this, _, _, cx| this.show_settings(cx)),
                            true,
                        )
                        .into_any_element(),
                    ],
                ))
            } else {
                None
            };
            let mut status = div()
                .id("session-status")
                .role(Role::Status)
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_2();
            if let Some((alert_id, alert_state, alert_actions)) = diagnostics_alert {
                status = status.child(
                    div()
                        .id("diagnostics-alert-wrapper")
                        .debug_selector(|| "diagnostics-alert".to_owned())
                        .w_full()
                        .min_w_0()
                        .child(design_controls::alert(
                            alert_id,
                            alert_state,
                            p,
                            Vec::new(),
                            alert_actions,
                        )),
                );
            } else {
                status = status.child(
                    div()
                        .w_full()
                        .min_w(rems(0.0))
                        .text_color(rgb(p.secondary))
                        .child(format!("{status_symbol} {status_text}")),
                );
            }
            status = status
                .when_some(
                    details_actions,
                    |status, (details_toggle, diagnostics_copy)| {
                        status.child(
                            ui_design::action_row()
                                .child(details_toggle)
                                .child(diagnostics_copy),
                        )
                    },
                )
                .when_some(details_panel, |status, details_panel| {
                    status.child(details_panel)
                })
                .when_some(self.layout_observations.clone(), |status, observations| {
                    status.child(layout_marker("session-status", observations))
                });
            status
        };
        let replay_sections = if replay_mode && !focus_mode {
            let panel = self.replay_analysis.clone();
            Some(panel.update(cx, |panel, panel_cx| {
                panel.render_sections(
                    window,
                    panel_cx,
                    replay_analysis_ui::ReplaySectionLayout::Preview,
                )
            }))
        } else {
            None
        };
        let (
            replay_transport,
            replay_time_display,
            replay_selection_controls,
            replay_timeline,
            replay_filters,
            replay_export,
            replay_rerun,
        ) = match replay_sections {
            Some(sections) => (
                Some(sections.transport),
                sections.time_display,
                sections.selection,
                Some(sections.timeline),
                Some(sections.filters),
                Some(sections.export),
                Some(sections.rerun),
            ),
            None => (None, None, None, None, None, None, None),
        };
        let mut left_rail = div()
            .id("shell-left-rail")
            .debug_selector(|| "shell-left-rail".to_owned())
            .role(Role::Group)
            .aria_label("Source and session controls")
            .flex()
            .flex_col()
            .gap(rems(ui_design::RAIL_SECTION_GAP_REM))
            .min_w_0()
            .text_color(rgb(p.text));
        if layout.rails {
            left_rail = left_rail
                .w(px(self.layout_state.width(RailSide::Left)))
                .min_w(rems(ui_design::RAIL_MIN_WIDTH_REM))
                .flex_shrink(0.0)
                .h_full()
                .min_h_0()
                .overflow_y_scroll();
        } else {
            left_rail = left_rail.w_full();
        }
        let left_rail = left_rail
            .child(
                design_controls::pane("shell-source-pane", "Source", p)
                    .child(rail_section_header("SOURCE", p))
                    .child(
                        design_controls::pane_body()
                            .gap(rems(ui_design::RAIL_SECTION_GAP_REM))
                            .child(source_group)
                            .child(camera_connect_group)
                            .child(primary_capture)
                            .when(
                                actions.open_recording.is_visible()
                                    && actions.primary_action
                                        != ui_design::PrimaryAction::OpenRecording
                                    && !open_another_replay_visible,
                                |body| body.child(rail_open),
                            )
                            .when_some(
                                actions
                                    .open_recording
                                    .blocked_reason()
                                    .filter(|_| actions.open_recording.is_visible()),
                                |body, reason| body.child(quiet_caption(reason, p)),
                            ),
                    ),
            )
            .when(actions.focus.is_visible(), |rail| {
                rail.child(
                    design_controls::pane("shell-view-pane", "View", p).child(
                        design_controls::pane_body()
                            .pt_3()
                            .gap_2()
                            .child(section_label("VIEW", p))
                            .child(focus_toggle),
                    ),
                )
            })
            .when(self.source != Source::Replay, |rail| rail.child(setup))
            .when(replay_mode, |rail| {
                rail.child(section_label("CLIP & FILTERS", p))
                    .when_some(replay_selection_controls, |rail, section| {
                        rail.child(
                            design_controls::pane("replay-selection-pane", "Clip selection", p)
                                .child(design_controls::pane_body().pt_3().child(
                                    replay_section_slot(
                                        "replay-selection-slot",
                                        "replay-selection-mount",
                                        section,
                                        self.layout_observations.clone(),
                                    ),
                                )),
                        )
                    })
                    .when_some(replay_filters, |rail, section| {
                        rail.child(
                            design_controls::pane("replay-filter-pane", "Filters", p).child(
                                design_controls::pane_body()
                                    .pt_3()
                                    .child(replay_section_slot(
                                        "replay-filter-slot",
                                        "replay-filter-mount",
                                        section,
                                        self.layout_observations.clone(),
                                    )),
                            ),
                        )
                    })
                    .when_some(replay_export, |rail, section| {
                        rail.child(
                            design_controls::pane("replay-export-pane", "Export", p).child(
                                design_controls::pane_body()
                                    .pt_3()
                                    .child(replay_section_slot(
                                        "replay-export-slot",
                                        "replay-export-mount",
                                        section,
                                        self.layout_observations.clone(),
                                    )),
                            ),
                        )
                    })
            });
        let left_rail = observe_layout(
            left_rail,
            "shell-left-rail",
            self.layout_observations.clone(),
        );
        let (show_event_details, show_contact_details) = match self.centre_view {
            CentreView::Events => (true, false),
            CentreView::Split => (true, true),
            CentreView::Piezo => (false, true),
        };
        let mut right_rail = div()
            .id("shell-right-rail")
            .debug_selector(|| "shell-right-rail".to_owned())
            .role(Role::Group)
            .aria_label("Inspection, telemetry and diagnostics")
            .flex()
            .flex_col()
            .gap(rems(ui_design::RAIL_SECTION_GAP_REM))
            .min_w_0()
            .text_color(rgb(p.text));
        if layout.rails {
            right_rail = right_rail
                .w(px(self.layout_state.width(RailSide::Right)))
                .min_w(rems(ui_design::RAIL_MIN_WIDTH_REM))
                .flex_shrink(0.0)
                .h_full()
                .min_h_0()
                .overflow_y_scroll();
        } else {
            right_rail = right_rail.w_full();
        }
        let right_rail = right_rail
            .when(self.source != Source::Replay, |rail| {
                rail.child(recording_controls)
            })
            .child(
                design_controls::pane("shell-rerun-pane", "Rerun", p)
                    .child(rail_section_header("RERUN", p))
                    .child(
                        design_controls::pane_body()
                            .gap_2()
                            .when_some(replay_rerun, |body, section| {
                                body.child(replay_section_slot(
                                    "replay-rerun-slot",
                                    "replay-rerun-mount",
                                    section,
                                    self.layout_observations.clone(),
                                ))
                            })
                            .when(self.source != Source::Replay, |body| {
                                body.child(rerun_toggle.w_full())
                            }),
                    ),
            )
            .when(show_event_details, |rail| rail.child(event_metrics))
            .when(show_contact_details, |rail| rail.child(piezo_metrics))
            .when(developer_mode, |rail| {
                rail.child(
                    design_controls::pane("telemetry-section", "Telemetry", p)
                        .pt_3()
                        .px_3()
                        .pb_3()
                        .gap(rems(ui_design::RAIL_SECTION_GAP_REM))
                        .child(section_label("TELEMETRY", p))
                        .child(telemetry_summary)
                        .when(self.show_telemetry_details, |pane| {
                            pane.child(telemetry_details)
                        }),
                )
            })
            .child(
                design_controls::pane("shell-diagnostics-pane", "Diagnostics", p)
                    .pt_3()
                    .px_3()
                    .pb_3()
                    .gap_2()
                    .child(section_label("DIAGNOSTICS", p))
                    .child(session_message),
            );
        let right_rail = observe_layout(
            right_rail,
            "shell-right-rail",
            self.layout_observations.clone(),
        );
        let mut center = div()
            .id("shell-center")
            .debug_selector(|| "shell-center".to_owned())
            .role(Role::Group)
            .aria_label("Event preview and replay timeline")
            .flex()
            .flex_col()
            .gap(rems(0.0))
            .min_w_0()
            .min_h_0();
        if layout.rails {
            center = center
                .flex_basis(rems(0.0))
                .flex_grow(ui_design::PREVIEW_FLEX_WEIGHT)
                .flex_shrink(1.0)
                .h_full()
                .min_w(rems(0.0));
        } else {
            center = center.w_full().flex_shrink_0();
        }
        let preview_visible = self.show_event_view;
        let center = center
            .when(preview_visible, |center| center.child(preview))
            .when_some(replay_transport, |center, transport| {
                let mut transport_pane =
                    design_controls::pane("replay-controls-pane", "Replay transport", p)
                        .flex_shrink_0()
                        .gap_2()
                        .px_3()
                        .py_3();
                if replay_time_display.is_some() || replay_actions.is_some() {
                    transport_pane = transport_pane.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_3()
                            .when_some(replay_time_display, |row, time| row.child(time))
                            .child(div().flex_1())
                            .when_some(replay_actions, |row, actions| row.child(actions)),
                    );
                }
                transport_pane = transport_pane.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .justify_center()
                        .child(transport),
                );
                let center = center.child(transport_pane);
                if let Some(section) = replay_timeline {
                    center.child(
                        design_controls::pane("replay-timeline-pane", "Replay timeline", p)
                            .flex_shrink_0()
                            .px_3()
                            .py_3()
                            .child(replay_section_slot(
                                "replay-timeline-slot",
                                "replay-timeline-mount",
                                section,
                                self.layout_observations.clone(),
                            )),
                    )
                } else {
                    center
                }
            });
        let center = observe_layout(center, "shell-center", self.layout_observations.clone());
        let body = if focus_mode {
            div()
                .id("capture-body")
                .role(Role::Main)
                .aria_label("Event preview")
                .w_full()
                .flex_1()
                .min_h_0()
                .p_2()
                .child(center)
                .when_some(self.layout_observations.clone(), |body, observations| {
                    body.child(layout_marker("capture-body", observations))
                })
        } else if layout.rails {
            let mut row = div()
                .id("capture-body")
                .role(Role::Main)
                .aria_label("Capture workspace")
                .w_full()
                .flex_1()
                .min_h_0()
                .flex()
                .items_stretch()
                .overflow_hidden()
                .overflow_x_scroll()
                .gap(rems(0.0))
                .p(rems(ui_design::VIEWPORT_INSET_REM));
            if self.layout_state.is_collapsed(RailSide::Left) {
                row = row.child(collapsed_rail(
                    RailSide::Left,
                    p,
                    cx.listener(|this, _, _, cx| {
                        this.layout_state.toggle_collapsed(RailSide::Left, false);
                        cx.notify();
                    }),
                ));
            } else {
                row = row
                    .child(left_rail)
                    .child(split_handle(RailSide::Left, p, cx));
            }
            row = row.child(center);
            if self.layout_state.is_collapsed(RailSide::Right) {
                row = row.child(collapsed_rail(
                    RailSide::Right,
                    p,
                    cx.listener(|this, _, _, cx| {
                        this.layout_state.toggle_collapsed(RailSide::Right, false);
                        cx.notify();
                    }),
                ));
            } else {
                row = row
                    .child(split_handle(RailSide::Right, p, cx))
                    .child(right_rail);
            }
            row.when_some(self.layout_observations.clone(), |body, observations| {
                body.child(layout_marker("capture-body", observations))
            })
        } else {
            div()
                .id("capture-body")
                .role(Role::Main)
                .aria_label("Capture workspace")
                .w_full()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p(rems(ui_design::VIEWPORT_INSET_REM))
                .child(
                    div()
                        .id("capture-scroll")
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(rems(ui_design::RAIL_SECTION_GAP_REM))
                        .child(center)
                        .child(left_rail)
                        .child(right_rail)
                        .when_some(self.layout_observations.clone(), |scroll, observations| {
                            scroll.child(layout_marker("capture-scroll", observations))
                        }),
                )
                .when_some(self.layout_observations.clone(), |body, observations| {
                    body.child(layout_marker("capture-body", observations))
                })
        };

        let command_palette_overlay = match self.command_palette.as_ref() {
            Some(state) => {
                let palette_entries = self.palette_entries_for(state);
                Some(self.render_command_palette(state, &palette_entries, p, cx))
            }
            None => None,
        };

        div()
            .id("capture-root")
            .role(Role::Application)
            .aria_label("Prophesee Capture")
            .track_focus(&self.focus_handle)
            .tab_group()
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.command_palette.is_some() {
                    let key = event.keystroke.key.as_str();
                    let modifiers = event.keystroke.modifiers;
                    let typed = match event.keystroke.key_char.as_deref() {
                        Some(text) if text.chars().count() == 1 => text.chars().next(),
                        _ if key.chars().count() == 1 => key.chars().next(),
                        _ if key == "space" => Some(' '),
                        _ => None,
                    };
                    let mut state = this.command_palette.clone().unwrap();
                    match key {
                        "escape" => {
                            this.command_palette = None;
                            let focus_handle = this.focus_handle.clone();
                            window.focus(&focus_handle, cx);
                            cx.notify();
                        }
                        "enter" => {
                            let palette_entries = this.palette_entries_for(&state);
                            if let Some(entry) = state.selected_entry(&palette_entries) {
                                let action = entry.action;
                                this.activate_palette_entry(action, cx);
                            } else {
                                this.command_palette = None;
                                cx.notify();
                            }
                            let focus_handle = this.focus_handle.clone();
                            window.focus(&focus_handle, cx);
                        }
                        "up" => {
                            let count = this.palette_entries_for(&state).len();
                            state.move_selection(-1, count);
                            this.command_palette = Some(state);
                            cx.notify();
                        }
                        "down" => {
                            let count = this.palette_entries_for(&state).len();
                            state.move_selection(1, count);
                            this.command_palette = Some(state);
                            cx.notify();
                        }
                        "backspace" => {
                            let mut query = state.query.clone();
                            query.pop();
                            state.set_query(query);
                            this.command_palette = Some(state);
                            cx.notify();
                        }
                        "tab" => {}
                        _ if typed.is_some()
                            && !modifiers.platform
                            && !modifiers.control
                            && !modifiers.alt =>
                        {
                            let character = typed.unwrap();
                            let mut query = state.query.clone();
                            query.push(character);
                            state.set_query(query);
                            this.command_palette = Some(state);
                            cx.notify();
                        }
                        _ => return,
                    }
                    cx.stop_propagation();
                    return;
                }
                if this.source != Source::Replay || event.is_held {
                    return;
                }
                if this.inline_name_edit.target().is_some()
                    || this.replay_analysis.read(cx).text_entry_active()
                {
                    return;
                }
                if let Some(action) = this.playback_shortcuts().action_for(&event.keystroke) {
                    this.dispatch_playback_shortcut(action, cx);
                    cx.stop_propagation();
                }
            }))
            .on_key_down(cx.listener(|_, event: &gpui::KeyDownEvent, window, cx| {
                if event.keystroke.key == "tab" {
                    if event.keystroke.modifiers.shift {
                        window.focus_prev(cx);
                    } else {
                        window.focus_next(cx);
                    }
                    cx.stop_propagation();
                }
            }))
            .relative()
            .w(window.viewport_size().width)
            .h(window.viewport_size().height)
            .bg(rgb(p.background))
            .text_color(rgb(p.text))
            .font_family(ui_design::SYSTEM_FONT_FAMILY)
            .text_size(rems(ui_design::BODY_TEXT_REM))
            .line_height(rems(ui_design::BODY_LINE_HEIGHT_REM))
            .flex()
            .flex_col()
            .overflow_hidden()
            .when(!focus_mode, |root| {
                root.child(
                    div()
                        .w_full()
                        .p(rems(ui_design::VIEWPORT_INSET_REM))
                        .pb_0()
                        .flex_shrink_0()
                        .child(top_bar),
                )
            })
            .child(body)
            .child(
                div()
                    .id("replay-drop-feedback")
                    .absolute()
                    .top_0()
                    .right_0()
                    .bottom_0()
                    .left_0()
                    .invisible()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(rgb(p.background))
                    .text_color(rgb(p.text))
                    .child(
                        div()
                            .p_6()
                            .border(rems(0.125))
                            .border_color(rgb(p.accent))
                            .rounded_lg()
                            .bg(rgb(p.surface))
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_2()
                            .child("Drop one MCAP or raw EVT3 recording to replay")
                            .child(div().text_color(rgb(p.secondary)).child(
                                "Folders, multiple files and other formats are not supported.",
                            )),
                    )
                    .drag_over::<ExternalPaths>(|style, _, _, _| style.visible()),
            )
            .on_drop(
                cx.listener(|this, paths: &ExternalPaths, _, cx| {
                    this.receive_replay_drop(paths, cx)
                }),
            )
            .when_some(command_palette_overlay, |root, overlay| root.child(overlay))
            .on_action(
                cx.listener(|this, _: &app_menu::ToggleCommandPalette, window, cx| {
                    this.toggle_command_palette(window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &app_menu::OpenSettings, _, cx| this.show_settings(cx)),
            )
            .on_action(
                cx.listener(|this, _: &app_menu::OpenRecording, _, cx| this.open_recording(cx)),
            )
            .on_action(
                cx.listener(|this, _: &app_menu::OpenRecordingContext, _, cx| {
                    this.open_recording_context(cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &app_menu::InspectRecordingProvenance, _, cx| {
                    this.choose_recording_provenance(cx)
                }),
            )
            .on_action(cx.listener(|this, _: &app_menu::OpenRerun, _, cx| this.toggle_rerun(cx)))
            .on_action(
                cx.listener(|this, _: &app_menu::OpenOutputFolder, _, cx| this.output_folder(cx)),
            )
            .on_action(
                cx.listener(|this, _: &app_menu::TogglePreview, _, cx| this.toggle_preview(cx)),
            )
            .on_action(cx.listener(|this, _: &app_menu::ToggleEventView, _, cx| {
                this.show_event_view = !this.show_event_view;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &app_menu::FitPreview, _, cx| this.fit_preview(cx)))
            .on_action(
                cx.listener(|this, _: &app_menu::ToggleFullScreen, window, cx| {
                    window.toggle_fullscreen();
                    this.full_screen = !this.full_screen;
                    cx.notify();
                }),
            )
            .on_action(
                cx.listener(|this, _: &app_menu::CopyDiagnostics, _, cx| this.copy_diagnostics(cx)),
            )
            .on_action(cx.listener(|this, _: &app_menu::CloseWindow, window, cx| {
                this.close_when_stopped(window, cx, ShutdownIntent::CloseWindow)
            }))
            .on_action(cx.listener(|this, _: &app_menu::QuitApp, window, cx| {
                this.close_when_stopped(window, cx, ShutdownIntent::QuitApplication)
            }))
            .on_action(cx.listener(|_, _: &app_menu::HideApp, _, cx| cx.hide()))
            .on_action(cx.listener(|_, _: &app_menu::HideOthers, _, cx| cx.hide_other_apps()))
            .on_action(cx.listener(|_, _: &app_menu::ShowAll, _, cx| cx.unhide_other_apps()))
            .on_action(cx.listener(|_, _: &app_menu::About, _, cx| {
                app_info::open_about(cx);
            }))
            .when_some(self.layout_observations.clone(), |root, observations| {
                root.child(layout_marker("capture-root", observations))
            })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecordingRenameOutcome {
    Applied,
    Rejected,
}

fn normalize_mcap_destination(mut path: PathBuf) -> PathBuf {
    if !path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("mcap"))
    {
        path.set_extension("mcap");
    }
    path
}

fn display<T: std::fmt::Display>(value: Option<T>) -> String {
    value
        .map(|value| value.to_string())
        .unwrap_or_else(|| "Unavailable".into())
}

fn recording_file_size_bytes(
    snapshot: &Snapshot,
    recording_phase: Option<capture_protocol::wire::RecordingPhase>,
    has_recording_path: bool,
) -> Option<u64> {
    snapshot
        .diagnostics
        .as_ref()
        .and_then(|diagnostics| diagnostics.recording.bytes_written)
        .or_else(|| {
            (matches!(
                recording_phase,
                Some(
                    capture_protocol::wire::RecordingPhase::Completed
                        | capture_protocol::wire::RecordingPhase::Failed
                )
            ) && has_recording_path)
                .then_some(snapshot.output_bytes)
        })
}

fn telemetry_details_label(showing: bool) -> &'static str {
    if showing {
        "Hide Metrics"
    } else {
        "Show All Metrics"
    }
}

fn session_details_label(showing: bool) -> &'static str {
    if showing {
        "Hide Details"
    } else {
        "Show Details"
    }
}

fn section_label(text: &'static str, p: ui_design::Palette) -> Div {
    div()
        .text_size(rems(ui_design::CAPTION_TEXT_REM))
        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(p.secondary))
        .child(text)
}

fn quiet_caption(text: impl IntoElement, p: ui_design::Palette) -> Div {
    div()
        .min_w_0()
        .overflow_hidden()
        .text_size(rems(ui_design::CAPTION_TEXT_REM))
        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
        .text_color(rgb(p.secondary))
        .child(text)
}

fn status_chip(
    id: &'static str,
    label: impl Into<SharedString>,
    description: impl Into<SharedString>,
    color: u32,
    p: ui_design::Palette,
) -> Stateful<Div> {
    let label = label.into();
    div()
        .id(id)
        .debug_selector(move || id.to_string())
        .role(Role::Status)
        .aria_label(label.clone())
        .aria_description(description)
        .min_h(rems(ui_design::QUIET_CONTROL_MIN_HEIGHT_REM))
        .px_2()
        .py_1()
        .flex()
        .items_center()
        .border(rems(0.0625))
        .border_color(rgb(color))
        .rounded_md()
        .bg(rgb(p.inset))
        .text_color(rgb(color))
        .child(label)
}

fn recording_context_summary(snapshot: &Snapshot) -> String {
    if snapshot.recording_context_locked {
        "Context frozen for this recording.".into()
    } else if snapshot.recording_context.intent
        == native_stream_types::recording_context::RecordingIntent::ResearchDeclared
    {
        "Next recording: research (operator-declared).".into()
    } else {
        "Next recording: bench capture.".into()
    }
}

fn normalize_sentence_joins(message: &str) -> String {
    let mut normalized = String::with_capacity(message.len());
    let mut characters = message.trim().chars().peekable();
    while let Some(character) = characters.next() {
        if character != '.' {
            normalized.push(character);
            continue;
        }
        let mut following = characters.clone();
        let mut following_is_space = false;
        while following
            .peek()
            .is_some_and(|next| *next == '.' || *next == ' ')
        {
            following_is_space = following.next() == Some(' ');
        }
        if following.peek().is_some() && !following_is_space {
            normalized.push('.');
            continue;
        }
        while normalized.ends_with(' ') {
            normalized.pop();
        }
        normalized.push('.');
        characters = following;
        if characters.peek().is_some() {
            normalized.push(' ');
        }
    }
    normalized
}

fn voice_listener_caption(status: &voice_commands::VoiceListenerStatus) -> String {
    let text = match status {
        voice_commands::VoiceListenerStatus::Stopped => "Voice stopped.".to_owned(),
        voice_commands::VoiceListenerStatus::Listening => "Voice listening.".to_owned(),
        voice_commands::VoiceListenerStatus::Paused => {
            "Voice paused while Capture is inactive.".to_owned()
        }
        voice_commands::VoiceListenerStatus::HexUnavailable => {
            "Voice needs Hex running.".to_owned()
        }
        voice_commands::VoiceListenerStatus::Failed(reason) => {
            format!("Voice failed: {reason}")
        }
    };
    let normalized = normalize_sentence_joins(&text);
    let trimmed = normalized.trim_end().trim_end_matches('.').trim_end();
    format!("{trimmed}.")
}

fn layout_marker(name: &'static str, observations: LayoutObservations) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, _, _| observations.0.borrow_mut().push((name, bounds)),
    )
    .absolute()
    .top_0()
    .left_0()
    .w_full()
    .h_full()
}

fn replay_section_slot(
    id: &'static str,
    marker: &'static str,
    section: AnyElement,
    observations: Option<LayoutObservations>,
) -> Stateful<Div> {
    observe_layout(
        div().id(id).w_full().min_w_0().child(section),
        marker,
        observations,
    )
}

fn observe_layout(
    element: Stateful<Div>,
    name: &'static str,
    observations: Option<LayoutObservations>,
) -> Stateful<Div> {
    element.when_some(observations, |element, observations| {
        element.relative().child(layout_marker(name, observations))
    })
}

fn card_title(title: &'static str) -> Div {
    div()
        .flex_none()
        .whitespace_nowrap()
        .text_size(rems(ui_design::SECTION_TEXT_REM))
        .line_height(rems(ui_design::SECTION_LINE_HEIGHT_REM))
        .font_weight(FontWeight::SEMIBOLD)
        .child(title)
}

fn source_choice(
    id: &'static str,
    label: &'static str,
    description: &'static str,
    p: ui_design::Palette,
    selected: bool,
    enabled: bool,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    button(id, label, p, selected, click, enabled)
        .role(Role::RadioButton)
        .aria_description(description)
        .aria_keyshortcuts("Enter Space")
        .w_full()
        .min_w_0()
        .min_h(rems(ui_design::CONTROL_MIN_HEIGHT_REM))
        .aria_toggled(if selected {
            gpui::Toggled::True
        } else {
            gpui::Toggled::False
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ReplayLoopPresentation {
    label: &'static str,
    accessible_label: &'static str,
    toggled: gpui::Toggled,
}

fn replay_loop_presentation(checked: bool) -> ReplayLoopPresentation {
    ReplayLoopPresentation {
        label: ui_design::LOOP_REPLAY_LABEL,
        accessible_label: "Loop playback over the selected In and Out points",
        toggled: checked.into(),
    }
}

fn replay_loop_toggle(
    checked: bool,
    enabled: bool,
    p: ui_design::Palette,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let presentation = replay_loop_presentation(checked);
    div()
        .id("replay-loop-toggle")
        .debug_selector(|| "replay-loop-toggle".to_string())
        .tab_index(0)
        .tab_stop(enabled)
        .role(Role::CheckBox)
        .aria_label(presentation.accessible_label)
        .aria_keyshortcuts("Enter Space")
        .aria_toggled(presentation.toggled)
        .focus_visible(|style| style.border_color(rgb(p.accent)))
        .min_h(rems(ui_design::QUIET_CONTROL_MIN_HEIGHT_REM))
        .px_3()
        .py_0()
        .flex()
        .flex_none()
        .items_center()
        .rounded_md()
        .border(rems(0.125))
        .border_color(rgb(if !enabled {
            p.disabled
        } else if checked {
            p.accent
        } else {
            p.control_border
        }))
        .bg(rgb(if !enabled {
            p.disabled
        } else if checked {
            p.accent
        } else {
            p.surface
        }))
        .text_color(rgb(if !enabled {
            p.disabled_text
        } else if checked {
            p.on_accent
        } else {
            p.text
        }))
        .text_size(rems(ui_design::BODY_TEXT_REM))
        .line_height(rems(ui_design::BODY_LINE_HEIGHT_REM))
        .font_weight(FontWeight::MEDIUM)
        .when(enabled, |element| {
            element
                .cursor_pointer()
                .hover(|style| style.border_color(rgb(p.accent)))
        })
        .child(presentation.label)
        .on_click(move |event, window, cx| {
            if enabled {
                click(event, window, cx);
            }
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RailResizeDrag {
    side: RailSide,
}

fn split_handle(
    side: RailSide,
    p: ui_design::Palette,
    cx: &mut Context<'_, CaptureWindow>,
) -> Stateful<Div> {
    let id = match side {
        RailSide::Left => "left-rail-resize",
        RailSide::Right => "right-rail-resize",
    };
    let collapse_id = match side {
        RailSide::Left => "left-rail-collapse",
        RailSide::Right => "right-rail-collapse",
    };
    div()
        .id(id)
        .debug_selector(move || id.to_string())
        .relative()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .w(rems(ui_design::COLUMN_GUTTER_WIDTH_REM))
        .h_full()
        .cursor(CursorStyle::ResizeLeftRight)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                this.layout_state
                    .begin_drag(side, f32::from(event.position.x));
                cx.notify();
            }),
        )
        .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
            if !event.dragging() {
                return;
            }
            this.layout_state.resize(
                f32::from(window.viewport_size().width),
                f32::from(event.position.x),
            );
            cx.notify();
        }))
        .on_drag(RailResizeDrag { side }, |_, _, _, cx| {
            cx.new(|_| gpui::Empty)
        })
        .on_drag_move(cx.listener(
            move |this, event: &DragMoveEvent<RailResizeDrag>, window, cx| {
                if event.drag(cx).side != side {
                    return;
                }
                this.layout_state.resize(
                    f32::from(window.viewport_size().width),
                    f32::from(event.event.position.x),
                );
                cx.notify();
            },
        ))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                this.layout_state.finish_drag();
                cx.notify();
            }),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                this.layout_state.finish_drag();
                cx.notify();
            }),
        )
        .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
            if event.click_count() < 2 {
                return;
            }
            this.layout_state.reset_width(side);
            cx.notify();
        }))
        .child(
            div()
                .w(rems(ui_design::RAIL_DIVIDER_WIDTH_REM))
                .h_full()
                .bg(rgb(p.border)),
        )
        .child(
            div()
                .absolute()
                .top_3()
                .left(rems(-0.4375))
                .child(icon_button(
                    collapse_id,
                    side.collapse_label(),
                    side.collapse_glyph(),
                    p,
                    cx.listener(move |this, _, _, cx| {
                        this.layout_state.toggle_collapsed(side, true);
                        cx.notify();
                    }),
                    true,
                )),
        )
        .hover(|style| style.bg(rgb(p.inset)))
}

fn rail_section_header(label: &'static str, p: ui_design::Palette) -> Div {
    div()
        .w_full()
        .min_w(rems(0.0))
        .flex()
        .items_center()
        .gap_2()
        .px_3()
        .pt_3()
        .child(section_label(label, p))
}

fn collapsed_rail(
    side: RailSide,
    p: ui_design::Palette,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let container_id = match side {
        RailSide::Left => "left-rail-collapsed",
        RailSide::Right => "right-rail-collapsed",
    };
    let button_id = match side {
        RailSide::Left => "left-rail-expand",
        RailSide::Right => "right-rail-expand",
    };
    div()
        .id(container_id)
        .debug_selector(move || container_id.to_string())
        .w(rems(ui_design::COLLAPSED_RAIL_WIDTH_REM))
        .h_full()
        .flex_none()
        .flex()
        .flex_col()
        .items_center()
        .pt_3()
        .bg(rgb(p.surface))
        .border(rems(0.0625))
        .border_color(rgb(p.border))
        .rounded_md()
        .child(icon_button(
            button_id,
            side.expand_label(),
            side.expand_glyph(),
            p,
            click,
            true,
        ))
}

struct TooltipText {
    label: &'static str,
    palette: ui_design::Palette,
}

impl Render for TooltipText {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_sm()
            .border(rems(0.0625))
            .border_color(rgb(self.palette.border))
            .bg(rgb(self.palette.inset))
            .text_size(rems(ui_design::CAPTION_TEXT_REM))
            .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
            .text_color(rgb(self.palette.text))
            .child(self.label)
    }
}

fn icon_button(
    id: &'static str,
    label: &'static str,
    glyph: &'static str,
    p: ui_design::Palette,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    enabled: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_string())
        .tab_index(0)
        .tab_stop(enabled)
        .role(Role::Button)
        .aria_label(label)
        .tooltip(move |window, cx| {
            let palette = ui_design::Palette::for_appearance(window.appearance());
            cx.new(|_| TooltipText { label, palette }).into()
        })
        .aria_keyshortcuts("Enter Space")
        .focus_visible(|style| style.border_color(rgb(p.accent)))
        .min_w(rems(ui_design::ICON_BUTTON_MIN_SIZE_REM))
        .min_h(rems(ui_design::ICON_BUTTON_MIN_SIZE_REM))
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .border(rems(0.0625))
        .border_color(rgb(p.control_border))
        .bg(rgb(p.surface))
        .text_color(rgb(p.text))
        .text_size(rems(ui_design::SECTION_TEXT_REM))
        .line_height(rems(ui_design::SECTION_LINE_HEIGHT_REM))
        .when(enabled, |button| {
            button
                .cursor_pointer()
                .hover(|style| style.border_color(rgb(p.accent)))
        })
        .child(glyph)
        .on_click(move |event, window, cx| {
            if enabled {
                click(event, window, cx);
            }
        })
}

fn button(
    id: &'static str,
    label: &'static str,
    p: ui_design::Palette,
    primary: bool,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    enabled: bool,
) -> Stateful<Div> {
    button_toned(
        id,
        label,
        p,
        if primary {
            ui_design::ButtonTone::Primary
        } else {
            ui_design::ButtonTone::Secondary
        },
        click,
        enabled,
    )
}

fn button_toned(
    id: &'static str,
    label: &'static str,
    p: ui_design::Palette,
    tone: ui_design::ButtonTone,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    enabled: bool,
) -> Stateful<Div> {
    let (background, foreground) = if !enabled {
        (p.disabled, p.disabled_text)
    } else {
        match tone {
            ui_design::ButtonTone::Primary => (p.accent, p.on_accent),
            ui_design::ButtonTone::Secondary => (p.surface, p.text),
            ui_design::ButtonTone::Danger => (p.danger, p.on_danger),
        }
    };
    let focus_color = match tone {
        ui_design::ButtonTone::Primary => p.on_accent,
        ui_design::ButtonTone::Secondary => p.accent,
        ui_design::ButtonTone::Danger => p.on_danger,
    };
    let emphasized = matches!(
        tone,
        ui_design::ButtonTone::Primary | ui_design::ButtonTone::Danger
    );
    div()
        .id(id)
        .debug_selector(move || id.to_string())
        .tab_index(0)
        .tab_stop(enabled)
        .role(Role::Button)
        .aria_label(label)
        .aria_keyshortcuts("Enter Space")
        .focus_visible(|style| style.border_color(rgb(focus_color)))
        .min_h(rems(if emphasized {
            ui_design::PRIMARY_CONTROL_MIN_HEIGHT_REM
        } else {
            ui_design::CONTROL_MIN_HEIGHT_REM
        }))
        .px_3()
        .py_0()
        .flex()
        .flex_none()
        .items_center()
        .rounded_md()
        .border(rems(0.125))
        .border_color(rgb(if emphasized && enabled {
            match tone {
                ui_design::ButtonTone::Primary => p.accent,
                ui_design::ButtonTone::Danger => p.danger,
                ui_design::ButtonTone::Secondary => p.control_border,
            }
        } else {
            p.control_border
        }))
        .bg(rgb(background))
        .text_color(rgb(foreground))
        .text_size(rems(ui_design::BODY_TEXT_REM))
        .line_height(rems(ui_design::BODY_LINE_HEIGHT_REM))
        .font_weight(FontWeight::MEDIUM)
        .when(enabled, |button| {
            button
                .cursor_pointer()
                .hover(|style| style.border_color(rgb(p.accent)))
        })
        .child(
            div()
                .min_w(rems(0.0))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(label),
        )
        .on_click(move |event, window, cx| {
            if enabled {
                click(event, window, cx);
            }
        })
}

#[cfg(test)]
mod copy_tests {
    use super::{
        Snapshot, recording_context_summary, recording_file_size_bytes, session_details_label,
    };
    use crate::capture_protocol::wire::RecordingPhase;
    use crate::recording_presentation::recording_summary;
    use native_stream_types::recording_context::RecordingIntent;

    #[test]
    fn recording_and_details_copy_stay_short_and_actionable() {
        assert_eq!(
            recording_summary(Some(RecordingPhase::Idle)),
            "Not recording"
        );
        assert_eq!(
            recording_summary(Some(RecordingPhase::Recording)),
            "Recording"
        );
        assert_eq!(
            recording_summary(Some(RecordingPhase::Flushing)),
            "Saving recording…"
        );
        assert_eq!(
            recording_summary(Some(RecordingPhase::Completed)),
            "Recording saved"
        );
        assert_eq!(
            recording_summary(Some(RecordingPhase::Failed)),
            "Recording failed"
        );
        assert_eq!(session_details_label(false), "Show Details");
        assert_eq!(session_details_label(true), "Hide Details");
    }

    #[test]
    fn recording_details_summary_names_the_next_context_once() {
        let mut snapshot = Snapshot::default();
        assert_eq!(
            recording_context_summary(&snapshot),
            "Next recording: bench capture."
        );
        snapshot.recording_context.intent = RecordingIntent::ResearchDeclared;
        assert_eq!(
            recording_context_summary(&snapshot),
            "Next recording: research (operator-declared)."
        );
        snapshot.recording_context_locked = true;
        assert_eq!(
            recording_context_summary(&snapshot),
            "Context frozen for this recording."
        );
    }

    #[test]
    fn recording_file_size_stays_unknown_until_bytes_are_reported() {
        fn snapshot_with_bytes(bytes: Option<u64>, output_bytes: u64) -> Snapshot {
            Snapshot {
                output_bytes,
                diagnostics: Some(crate::capture_protocol::Diagnostics {
                    acquisition: crate::capture_protocol::AcquisitionDiagnostics {
                        sensor_clock_us: None,
                        total_events: None,
                        positive_events: None,
                        negative_events: None,
                        total_rate_hz: None,
                        positive_rate_hz: None,
                        negative_rate_hz: None,
                        backlog: None,
                        dropped_packets: None,
                        dropped_packets_available: false,
                        delivery_latency_ms: None,
                        driver_status_available: false,
                    },
                    recording: crate::capture_protocol::RecordingDiagnostics {
                        phase: Some(RecordingPhase::Recording),
                        path: None,
                        bytes_written: bytes,
                        events_written: None,
                        triggers_written: None,
                        queue_bytes: None,
                        finalized: false,
                        error: None,
                        outcome: crate::capture_protocol::wire::RecordingOutcome::Unknown,
                        raw_evidence: Default::default(),
                        derived_mcap: Default::default(),
                    },
                    preview: crate::capture_protocol::PreviewDiagnostics {
                        sequence: None,
                        fps: None,
                        accumulation_ms: None,
                        paused: false,
                        skipped_batches: None,
                        processing_ms: None,
                        display_adjustment: None,
                    },
                    visualization: crate::capture_protocol::VisualizationDiagnostics {
                        phase: None,
                        sampled_events: None,
                        skipped_batches: None,
                        queue_bytes: None,
                        error: None,
                    },
                    session_generation: 1,
                    diagnostic_sequence: 1,
                    piezo: Default::default(),
                }),
                ..Snapshot::default()
            }
        }

        let unknown = Snapshot {
            output_bytes: 999,
            ..Snapshot::default()
        };
        assert_eq!(
            recording_file_size_bytes(&unknown, Some(RecordingPhase::Recording), true),
            None
        );
        assert_eq!(
            recording_file_size_bytes(&unknown, Some(RecordingPhase::Completed), false),
            None
        );
        assert_eq!(
            recording_file_size_bytes(&unknown, Some(RecordingPhase::Completed), true),
            Some(999)
        );
        assert_eq!(
            recording_file_size_bytes(
                &snapshot_with_bytes(Some(0), 999),
                Some(RecordingPhase::Recording),
                true
            ),
            Some(0)
        );
        assert_eq!(
            recording_file_size_bytes(
                &snapshot_with_bytes(Some(1_536), 999),
                Some(RecordingPhase::Recording),
                true
            ),
            Some(1_536)
        );
    }
}

#[cfg(test)]
mod warning_state_tests {
    use super::{
        bench_display_token, bench_instrument_alert, command_problem_alert, ensure_sentence_period,
        instrument_setup_token, recording_preparation_alert, scope_setup_token,
    };
    use crate::command_state::{CommandProblem, NoticeSeverity, NoticeTopic};
    use crate::design_controls::AlertTone;
    use crate::process_supervisor::RecordingPreparationSnapshot;
    use native_instruments::{
        BenchInstrumentTargets, BenchInstrumentsUpdate, InstrumentDisplayState,
        InstrumentSetupState,
    };

    #[test]
    fn command_problem_severity_and_topic_map_to_typed_alerts() {
        let recording = command_problem_alert(&CommandProblem {
            severity: NoticeSeverity::Failure,
            topic: NoticeTopic::Recording,
            message: "Recording is blocked until the bench displays are darkened.".into(),
        });
        assert_eq!(recording.tone, AlertTone::Danger);
        assert_eq!(recording.title.as_ref(), "Recording problem");
        assert_eq!(
            recording.message.as_ref(),
            "Recording is blocked until the bench displays are darkened."
        );
        let warning = command_problem_alert(&CommandProblem {
            severity: NoticeSeverity::Warning,
            topic: NoticeTopic::Recording,
            message: "Raw EVT3 saved".into(),
        });
        assert_eq!(warning.tone, AlertTone::Warning);
        assert_eq!(warning.title.as_ref(), "Recording needs attention");
        assert_eq!(warning.message.as_ref(), "Raw EVT3 saved.");
    }

    #[test]
    fn recording_preparation_states_map_to_warning_and_danger_alerts() {
        assert!(recording_preparation_alert(&RecordingPreparationSnapshot::Idle).is_none());
        let failed = recording_preparation_alert(&RecordingPreparationSnapshot::Failed {
            stage: crate::process_supervisor::RecordingPreparationStage::ArmingBench,
            message: "Bench setup failed".into(),
        })
        .expect("failed preparation alert");
        assert_eq!(failed.tone, AlertTone::Danger);
        assert_eq!(failed.title.as_ref(), "Recording preparation failed");
        assert_eq!(failed.message.as_ref(), "Bench setup failed.");
        let cancelled = recording_preparation_alert(&RecordingPreparationSnapshot::Cancelled {
            stage: crate::process_supervisor::RecordingPreparationStage::DarkeningDisplays,
            message: "Cancelled by operator".into(),
        })
        .expect("cancelled preparation alert");
        assert_eq!(cancelled.tone, AlertTone::Warning);
        assert_eq!(cancelled.title.as_ref(), "Recording preparation cancelled");
    }

    #[test]
    fn bench_instrument_states_map_to_honest_usb_warning_and_danger_alerts() {
        let missing = BenchInstrumentsUpdate {
            wavegen_setup: InstrumentSetupState::Unreachable,
            scope_setup: InstrumentSetupState::Unreachable,
            ..BenchInstrumentsUpdate::default()
        };
        let alert = bench_instrument_alert(BenchInstrumentTargets::Both, false, &missing)
            .expect("missing bench alert");
        assert_eq!(alert.tone, AlertTone::Warning);
        assert_eq!(alert.title.as_ref(), "Bench instruments not found");
        assert_eq!(
            alert.message.as_ref(),
            "Wavegen 33521A and Scope DSO-X 2024A not found on USB."
        );
        assert!(
            bench_instrument_alert(
                BenchInstrumentTargets::None,
                false,
                &BenchInstrumentsUpdate::default()
            )
            .is_none()
        );
        let failed = BenchInstrumentsUpdate {
            wavegen_setup: InstrumentSetupState::Failed {
                message: "identity check failed".into(),
            },
            ..BenchInstrumentsUpdate::default()
        };
        let alert = bench_instrument_alert(BenchInstrumentTargets::WavegenOnly, false, &failed)
            .expect("failed bench alert");
        assert_eq!(alert.tone, AlertTone::Danger);
        assert_eq!(alert.title.as_ref(), "Bench instrument failed");
        assert_eq!(
            alert.message.as_ref(),
            "Wavegen 33521A: identity check failed."
        );
        let starting = BenchInstrumentsUpdate {
            wavegen_display: InstrumentDisplayState::Failed {
                message: "bench instruments are starting".into(),
            },
            scope_display: InstrumentDisplayState::Failed {
                message: "bench instruments are starting".into(),
            },
            wavegen_setup: InstrumentSetupState::Failed {
                message: "bench instruments are starting".into(),
            },
            ..BenchInstrumentsUpdate::default()
        };
        assert!(
            bench_instrument_alert(BenchInstrumentTargets::Both, true, &starting).is_none(),
            "starting bench instruments are not a danger alert"
        );
        let mixed = BenchInstrumentsUpdate {
            wavegen_setup: InstrumentSetupState::Failed {
                message: "identity check failed".into(),
            },
            scope_setup: InstrumentSetupState::Unreachable,
            ..BenchInstrumentsUpdate::default()
        };
        let alert = bench_instrument_alert(BenchInstrumentTargets::Both, false, &mixed)
            .expect("mixed bench alert");
        assert_eq!(alert.tone, AlertTone::Danger);
        assert_eq!(alert.title.as_ref(), "Bench instruments need attention");
        assert_eq!(
            alert.message.as_ref(),
            "Wavegen 33521A: identity check failed. Scope DSO-X 2024A not found on USB."
        );
        assert_eq!(
            alert.detail.as_ref().map(|detail| detail.as_ref()),
            Some("Check the USB hub connection and bench setup error, then recheck.")
        );
        let both_failed = BenchInstrumentsUpdate {
            wavegen_setup: InstrumentSetupState::Failed {
                message: "wavegen failed".into(),
            },
            scope_setup: InstrumentSetupState::Failed {
                message: "scope failed".into(),
            },
            ..BenchInstrumentsUpdate::default()
        };
        let alert = bench_instrument_alert(BenchInstrumentTargets::Both, false, &both_failed)
            .expect("both failed alert");
        assert_eq!(alert.title.as_ref(), "Bench instruments failed");
        assert_eq!(
            instrument_setup_token(&InstrumentSetupState::Unreachable),
            "not found on USB"
        );
        assert_eq!(
            scope_setup_token(&InstrumentSetupState::Unreachable),
            "not found on USB"
        );
        assert_eq!(
            bench_display_token(&InstrumentDisplayState::Unreachable),
            "not found on USB"
        );
        assert_eq!(ensure_sentence_period("done"), "done.");
        assert_eq!(ensure_sentence_period("done."), "done.");
    }
}

#[cfg(test)]
mod settings_shell_tests {
    use super::{SettingsShell, settings, settings_window_size, ui_design};
    use ::core::prelude::v1::test;
    use gpui::{AppContext, TestAppContext, px, size};
    use std::sync::{Arc, Mutex};

    #[test]
    fn settings_window_size_follows_the_visible_frame_and_stays_bounded() {
        let (small_width, small_height) = settings_window_size(640.0, 480.0);
        assert_eq!(small_width, ui_design::SETTINGS_MIN_WIDTH);
        assert_eq!(
            small_height,
            480.0 * ui_design::SETTINGS_PREFERRED_HEIGHT_RATIO
        );
        assert!(small_width <= 640.0);
        assert!(small_height <= 480.0);
        assert_eq!(
            settings_window_size(0.0, f32::NAN),
            (
                ui_design::SETTINGS_MIN_WIDTH,
                ui_design::SETTINGS_MIN_HEIGHT
            )
        );

        let (large_width, large_height) = settings_window_size(3000.0, 2000.0);
        assert_eq!(large_width, ui_design::SETTINGS_MAX_WIDTH);
        assert_eq!(large_height, ui_design::SETTINGS_MAX_HEIGHT);
        assert!(large_width < 3000.0 * 0.3);
        assert!(large_height < 2000.0 * 0.5);
    }

    #[gpui::test]
    async fn settings_shell_closes_itself_on_close_window_action(cx: &mut TestAppContext) {
        cx.update(|app| app.bind_keys(crate::app_menu::key_bindings()));
        let shared = Arc::new(Mutex::new(settings::Settings::default()));
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.conf");
        let (_shell, window_cx) = cx.add_window_view(move |window, view_cx| {
            let settings = view_cx
                .new(|cx| settings::SettingsWindow::new_with_path(shared, None, path, window, cx));
            SettingsShell {
                settings,
                _bounds_subscription: None,
            }
        });
        let handle = window_cx.windows()[0];
        window_cx.simulate_window_resize(handle, size(px(520.), px(580.)));
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.dispatch_action(crate::app_menu::CloseWindow);
        cx.run_until_parked();
        assert!(
            cx.windows().is_empty(),
            "Command-W must close the focused settings window"
        );
    }

    #[gpui::test]
    async fn mounted_settings_shell_leaves_the_root_as_the_only_padded_surface(
        cx: &mut TestAppContext,
    ) {
        let shared = Arc::new(Mutex::new(settings::Settings::default()));
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.conf");
        let (_shell, window_cx) = cx.add_window_view(move |window, view_cx| {
            let settings = view_cx
                .new(|cx| settings::SettingsWindow::new_with_path(shared, None, path, window, cx));
            SettingsShell {
                settings,
                _bounds_subscription: None,
            }
        });
        let handle = window_cx.windows()[0];
        window_cx.simulate_window_resize(handle, size(px(520.), px(580.)));
        window_cx.update(|window, app| window.draw(app).clear(app));
        let shell = window_cx.debug_bounds("settings-shell").unwrap();
        let root = window_cx.debug_bounds("settings-root").unwrap();
        assert!((f32::from(shell.origin.x) - f32::from(root.origin.x)).abs() < 1.0);
        assert!((f32::from(shell.origin.y) - f32::from(root.origin.y)).abs() < 1.0);
        assert!((f32::from(shell.size.width) - f32::from(root.size.width)).abs() < 1.0);
        assert!((f32::from(shell.size.height) - f32::from(root.size.height)).abs() < 1.0);
    }
}

#[cfg(test)]
#[path = "source_default_tests.rs"]
mod source_default_tests;

#[cfg(test)]
#[path = "shell_layout_tests.rs"]
mod shell_layout_tests;

fn main() {
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if mcp_server::invocation_requests_server(&args) {
        std::process::exit(mcp_server::run());
    }
    if voice_commands::invocation_requests_voice_commands(&args) {
        std::process::exit(voice_commands::run());
    }
    let settings_path = settings::Settings::file_path();
    let (settings_value, settings_load_warning, settings_recovery_path) =
        match settings::Settings::load_outcome_from(&settings_path) {
            Ok(Some(settings)) => (settings, None, None),
            Ok(None) => (settings::Settings::default(), None, None),
            Err(error) => (
                settings::Settings::default(),
                Some(error.to_string()),
                Some(settings_path),
            ),
        };
    let selected_source = source_from_default(settings_value.default_source());
    let initial_window_size = settings_value.window_size();
    let initial_theme = settings_value.theme();
    let initial_centre_view = settings_value.default_centre_view();
    let settings = std::sync::Arc::new(std::sync::Mutex::new(settings_value));
    let global_capture = std::rc::Rc::new(std::cell::RefCell::new(StartupWindowState::Opening));
    let global_cleanup = std::rc::Rc::new(std::cell::RefCell::new(Option::<ShutdownCleanup>::None));
    let action_capture = global_capture.clone();
    let action_cleanup = global_cleanup.clone();
    gpui_platform::application().run(move |cx| {
        cx.set_menus(app_menu::menus(&app_menu::MenuState::default()));
        cx.set_dock_menu(vec![gpui::MenuItem::action(
            "Open Recording…",
            app_menu::OpenRecording,
        )]);
        cx.on_app_quit(|_| {
            native_usb::remove();
            async {}
        })
        .detach();
        let closed_capture = global_capture.clone();
        let closed_cleanup = global_cleanup.clone();
        cx.on_window_closed(move |cx, closed_id| {
            if let Some(handle) = closed_capture.borrow().open_handle() {
                let _ = handle.update(cx, |this, _, _| this.handle_window_closed(closed_id));
            }
            if !closed_capture.borrow_mut().mark_closed(closed_id) {
                return;
            }
            for remaining in cx.windows() {
                let _ = remaining.update(cx, |_, window, _| window.remove_window());
            }
            native_usb::remove();
            if let Some(cleanup) = closed_cleanup.borrow().clone() {
                begin_app_quit_without_window(cleanup, cx);
            } else {
                cx.quit();
            }
        })
        .detach();
        let capture = action_capture.clone();
        cx.on_action(move |_: &app_menu::OpenSettings, cx| {
            if let Some(handle) = capture.borrow().open_handle() {
                let _ = handle.update(cx, |this, _, cx| this.show_settings(cx));
            }
        });
        let capture = action_capture.clone();
        let cleanup_holder = action_cleanup.clone();
        cx.on_action(move |_: &app_menu::QuitApp, cx| {
            let routed = capture.borrow_mut().request_quit().is_some_and(|handle| {
                handle
                    .update(cx, |this, window, cx| {
                        this.close_when_stopped(window, cx, ShutdownIntent::QuitApplication)
                    })
                    .is_ok()
            });
            if !routed {
                capture.borrow_mut().mark_quitting();
                if let Some(cleanup) = cleanup_holder.borrow().clone() {
                    begin_app_quit_without_window(cleanup, cx);
                } else {
                    cx.quit();
                }
            }
        });
        let capture = action_capture.clone();
        cx.on_action(move |_: &app_menu::CloseWindow, cx| {
            let active = cx.active_window();
            if let Some(handle) = capture.borrow().open_handle() {
                let main_handle: AnyWindowHandle = handle.into();
                if active == Some(main_handle) {
                    let _ = handle.update(cx, |this, window, cx| {
                        this.close_when_stopped(window, cx, ShutdownIntent::CloseWindow)
                    });
                    return;
                }
            }
            if let Some(other) = active {
                let _ = other.update(cx, |_, window, _| window.remove_window());
            }
        });
        cx.on_action(move |_: &app_menu::About, cx| {
            app_info::open_about(cx);
        });
        cx.on_action(|_: &app_menu::HideApp, cx| cx.hide());
        cx.on_action(|_: &app_menu::HideOthers, cx| cx.hide_other_apps());
        cx.on_action(|_: &app_menu::ShowAll, cx| cx.unhide_other_apps());
        macro_rules! capture_action {
            ($action:ty, $body:expr) => {{
                let capture = action_capture.clone();
                cx.on_action(move |_: &$action, cx| {
                    if let Some(handle) = capture.borrow().open_handle() {
                        let _ = handle.update(cx, $body);
                    }
                });
            }};
        }
        capture_action!(app_menu::OpenRecording, |this,
                                                  _: &mut Window,
                                                  cx: &mut Context<
            '_,
            CaptureWindow,
        >| this.open_recording(cx));
        capture_action!(app_menu::OpenRecordingContext, |this,
                                                         _: &mut Window,
                                                         cx: &mut Context<
            '_,
            CaptureWindow,
        >| this
            .open_recording_context(cx));
        capture_action!(app_menu::InspectRecordingProvenance, |this,
                                                               _: &mut Window,
                                                               cx: &mut Context<
            '_,
            CaptureWindow,
        >| this
            .choose_recording_provenance(cx));
        capture_action!(app_menu::OpenRerun, |this,
                                              _: &mut Window,
                                              cx: &mut Context<
            '_,
            CaptureWindow,
        >| this.toggle_rerun(cx));
        capture_action!(app_menu::OpenOutputFolder, |this,
                                                     _: &mut Window,
                                                     cx: &mut Context<
            '_,
            CaptureWindow,
        >| this
            .output_folder(cx));
        capture_action!(app_menu::TogglePreview, |this,
                                                  _: &mut Window,
                                                  cx: &mut Context<
            '_,
            CaptureWindow,
        >| this.toggle_preview(cx));
        capture_action!(app_menu::ToggleEventView, |this: &mut CaptureWindow,
                                                    _: &mut Window,
                                                    cx: &mut Context<
            '_,
            CaptureWindow,
        >| {
            this.show_event_view = !this.show_event_view;
            cx.notify();
        });
        capture_action!(app_menu::FitPreview, |this,
                                               _: &mut Window,
                                               cx: &mut Context<
            '_,
            CaptureWindow,
        >| this.fit_preview(cx));
        capture_action!(app_menu::ZoomInPreview, |this,
                                                  _: &mut Window,
                                                  cx: &mut Context<
            '_,
            CaptureWindow,
        >| this
            .zoom_preview(1.25, None, cx));
        capture_action!(app_menu::ZoomOutPreview, |this,
                                                   _: &mut Window,
                                                   cx: &mut Context<
            '_,
            CaptureWindow,
        >| this
            .zoom_preview(0.8, None, cx));
        capture_action!(app_menu::CopyDiagnostics, |this,
                                                    _: &mut Window,
                                                    cx: &mut Context<
            '_,
            CaptureWindow,
        >| this
            .copy_diagnostics(cx));
        capture_action!(app_menu::ToggleFullScreen, |this: &mut CaptureWindow,
                                                     window: &mut Window,
                                                     cx: &mut Context<
            '_,
            CaptureWindow,
        >| {
            window.toggle_fullscreen();
            this.full_screen = !this.full_screen;
            cx.notify();
        });
        cx.on_action(|_: &app_menu::MinimizeWindow, cx| {
            if let Some(handle) = cx.active_window() {
                let _ = handle.update(cx, |_, window, _| window.minimize_window());
            }
        });
        cx.on_action(|_: &app_menu::ZoomWindow, cx| {
            if let Some(handle) = cx.active_window() {
                let _ = handle.update(cx, |_, window, _| window.zoom_window());
            }
        });
        cx.on_action(|_: &app_menu::BringAllToFront, cx| {
            cx.activate(true);
            if let Some(handle) = cx.active_window() {
                let _ = handle.update(cx, |_, window, _| window.activate_window());
            }
        });
        context_text_input::init(cx);
        cx.bind_keys(app_menu::key_bindings());
        cx.set_window_appearance(initial_theme.appearance());
        cx.activate(true);
        let display = display_capabilities::main_display();
        let (window_width, window_height) = if display.visible_width as f32 >= ui_design::MIN_WIDTH
            && display.visible_height as f32 >= ui_design::MIN_HEIGHT
        {
            initial_window_size.dimensions(display)
        } else {
            (ui_design::DEFAULT_WIDTH, ui_design::DEFAULT_HEIGHT)
        };
        let open_main = gpui_task::open_window_task(
            cx,
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(window_width), px(window_height)),
                    cx,
                ))),
                window_min_size: Some(size(px(ui_design::MIN_WIDTH), px(ui_design::MIN_HEIGHT))),
                titlebar: Some(TitlebarOptions {
                    title: Some("Prophesee Capture".into()),
                    appears_transparent: false,
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                cx.new(|cx| {
                    window.set_rem_size(ui_design::rem_size_for_width(f32::from(
                        window.viewport_size().width,
                    )));
                    if std::env::var_os("PROPHESEE_TEXT_DIAGNOSTIC").is_some() {
                        let text: SharedString = "Prophesee Capture".into();
                        let line = window.text_system().shape_line(
                            text.clone(),
                            px(24.),
                            &[TextRun {
                                len: text.len(),
                                font: font(ui_design::SYSTEM_FONT_FAMILY),
                                color: white(),
                                ..Default::default()
                            }],
                            None,
                        );
                        let glyphs: std::collections::HashSet<_> = line
                            .runs
                            .iter()
                            .flat_map(|run| run.glyphs.iter().map(|glyph| glyph.id))
                            .collect();
                        assert!(
                            glyphs.len() > 4 && line.width > px(0.),
                            "GPUI has no real font backend. Enable gpui_platform/font-kit."
                        );
                        eprintln!("GPUI text backend: PASS, {} distinct glyphs", glyphs.len());
                    }
                    let supervisor = Supervisor::new();
                    let replay_analysis = cx.new(replay_analysis_ui::ReplayAnalysisPanel::new);
                    let closing_native_jobs = replay_analysis.read(cx).native_jobs();
                    let closing_supervisor = supervisor.clone();
                    let close_state =
                        std::rc::Rc::new(std::cell::RefCell::new(ShutdownCoordinator::default()));
                    let close_state_weak = std::rc::Rc::downgrade(&close_state);
                    let closing_view: gpui::WeakEntity<CaptureWindow> = cx.entity().downgrade();
                    window.on_window_should_close(cx, move |window, cx| {
                        let _ = closing_view
                            .update(cx, |this: &mut CaptureWindow, _| this.prepare_shutdown());
                        if !supervisor_is_active(&closing_supervisor)
                            && !closing_native_jobs.snapshot().status.is_active()
                        {
                            return true;
                        }
                        let Some(close_state) = close_state_weak.upgrade() else {
                            return true;
                        };
                        begin_close_when_stopped(
                            closing_supervisor.clone(),
                            closing_native_jobs.clone(),
                            &close_state,
                            window,
                            cx,
                            ShutdownIntent::CloseWindow,
                            native_termination::WINDOW_SHOULD_CLOSE_TIMEOUT,
                        );
                        false
                    });
                    let appearance = cx
                        .observe_window_appearance(window, |_: &mut CaptureWindow, _, cx| {
                            cx.notify()
                        });
                    let bounds = cx.observe_window_bounds(window, |_, window, cx| {
                        window.set_rem_size(ui_design::rem_size_for_width(f32::from(
                            window.viewport_size().width,
                        )));
                        if runtime_probe::enabled() {
                            runtime_probe::notify();
                        }
                        cx.notify();
                    });
                    let focus_handle = cx.focus_handle();
                    focus_handle.focus(window, cx);
                    let telemetry = cx.new(|cx| telemetry_ui::TelemetryPanel::new(window, cx));
                    let replay_subscription =
                        cx.observe(&replay_analysis, |this: &mut CaptureWindow, panel, cx| {
                            let supervisor = this.supervisor.clone();
                            panel.update(cx, |panel, cx| panel.dispatch_requests(&supervisor, cx));
                        });
                    let snapshot_subscription = supervisor.subscribe();
                    let snapshot_task = spawn_snapshot_updates(
                        cx,
                        supervisor.clone(),
                        snapshot_subscription.clone(),
                        |this, snapshot, cx| {
                            if this.source == Source::Camera {
                                this.device_available = snapshot.camera_ready;
                                this.device = if snapshot.camera_ready {
                                    "Native camera connected".into()
                                } else {
                                    "Camera is not open".into()
                                };
                            }
                            let previous_generation = this.command_state.source_generation();
                            let source_changed =
                                snapshot.source.is_some_and(|source| source != this.source);
                            let previous_paused = this.command_state.preview_paused();
                            let delivery_failure = snapshot.control_delivery_failure.as_ref();
                            this.command_state
                                .reconcile_with_delivery(snapshot, delivery_failure);
                            this.sync_idle_sleep_guard(cx);
                            this.recording_clock.observe(
                                this.command_state.recording_phase(),
                                snapshot.diagnostics.as_ref().and_then(|diagnostics| {
                                    diagnostics.acquisition.sensor_clock_us
                                }),
                                std::time::Instant::now(),
                            );
                            let preparation_updated =
                                if this.supervisor.is_recording_preparation_active() {
                                    this.advance_recording_preparation(cx)
                                } else {
                                    if this.source == Source::Camera {
                                        this.advance_calibrated_recording(cx);
                                    }
                                    false
                                };
                            let auto_calibration_updated =
                                this.reconcile_auto_calibration(snapshot, cx);
                            if snapshot.phase == Phase::Starting
                                || source_changed
                                || previous_generation != this.command_state.source_generation()
                            {
                                this.show_error_details = false;
                                this.show_session_details = false;
                            }
                            if previous_paused != this.command_state.preview_paused() {
                                this.frozen_frame =
                                    if this.command_state.preview_paused() == Some(true) {
                                        snapshot.frame.clone()
                                    } else {
                                        None
                                    };
                                this.piezo_view.borrow_mut().paused_frame =
                                    if this.command_state.preview_paused() == Some(true) {
                                        snapshot.piezo_frame.clone()
                                    } else {
                                        None
                                    };
                            }
                            if this.command_state.message().is_none()
                                && snapshot.phase != Phase::Idle
                                && !preparation_updated
                                && !auto_calibration_updated
                                && !this.supervisor.is_recording_preparation_active()
                                && !this.supervisor.calibrated_recording().is_active()
                            {
                                this.status = snapshot.message.clone();
                            }
                            if this.source == Source::Replay && !snapshot.phase.is_active() {
                                this.preview_focus_mode = false;
                            }
                            this.handle_replay_completion(snapshot);
                            this.sync_replay_panel(snapshot, cx);
                            this.start_pending_launch(cx);
                            this.resume_camera_discovery(cx);
                            this.reconcile_camera_auto_connect(cx);
                            let telemetry = this.telemetry.clone();
                            telemetry.update(cx, |panel, cx| panel.update_snapshot(snapshot, cx));
                            cx.notify();
                        },
                    );
                    CaptureWindow {
                        focus_handle,
                        status: settings_load_warning.as_ref().map_or_else(
                            || "Ready. Choose a source.".into(),
                            |_| "Settings need attention. Defaults are active.".into(),
                        ),
                        device: "Not checked".into(),
                        device_available: false,
                        preferences: settings.clone(),
                        preferences_path: settings::Settings::file_path(),
                        settings_load_warning,
                        settings_recovery_path,
                        settings_handle: gpui_task::WindowSlot::default(),
                        settings_subscription: None,
                        camera_controls_handle: gpui_task::WindowSlot::default(),
                        recording_context_handle: gpui_task::WindowSlot::default(),
                        provenance: ProvenanceWindowState::default(),
                        supervisor,
                        _snapshot_subscription: snapshot_subscription,
                        _snapshot_task: snapshot_task,
                        close_state,
                        source: Source::Camera,
                        replay_analysis,
                        telemetry,
                        selected_source,
                        replay_selection_generation: 0,
                        command_state: command_state::CommandState::default(),
                        frozen_frame: None,
                        show_event_view: true,
                        preview_focus_mode: false,
                        centre_view: initial_centre_view,
                        show_telemetry_details: false,
                        show_session_details: false,
                        show_error_details: false,
                        error_details_focus_handle: cx.focus_handle(),
                        error_retry_focus_handle: cx.focus_handle(),
                        connection_focus_handle: cx.focus_handle(),
                        camera_discovery: crate::camera_discovery::CameraDiscovery::catalog(),
                        camera_discovery_task: None,
                        camera_usb_event_pending: false,
                        calibrated_recording_deadline: None,
                        calibrated_recording_deadline_generation: None,
                        recording_preparation_deadline: None,
                        auto_calibration: AutoCalibrationLifecycle::default(),
                        idle_sleep_guard: None,
                        idle_sleep_task: None,
                        layout_observations: None,
                        layout_state: LayoutState::default(),
                        pending_recording_path: None,
                        inline_name_edit: Default::default(),
                        recording_clock: Default::default(),
                        full_screen: false,
                        output_path: PathBuf::new(),
                        replay_selection: crate::replay_selection::ReplaySelection::Empty,
                        replay_completion_handled: false,
                        pending_launch: None,
                        paint_evidence: Default::default(),
                        preview_textures: Default::default(),
                        preview_errors: Default::default(),
                        preview_view: Default::default(),
                        preview_focus_handle: cx.focus_handle(),
                        piezo_focus_handle: cx.focus_handle(),
                        piezo_view: std::rc::Rc::new(std::cell::RefCell::new(
                            PiezoViewState::default(),
                        )),
                        command_palette: None,
                        command_palette_focus: cx.focus_handle(),
                        pending_settings_highlight: None,
                        agent_bridge: None,
                        bridge_command_queue: agent_bridge::BridgeCommandQueue::new(),
                        voice_listener: VoiceListenerLifecycle::Stopped { next_generation: 1 },
                        voice_listener_status: std::sync::Arc::new(std::sync::Mutex::new(
                            crate::voice_commands::VoiceListenerStatus::Stopped,
                        )),
                        voice_window_gate: voice_commands::new_voice_window_gate(false),
                        _subscriptions: vec![appearance, bounds, replay_subscription],
                    }
                })
            },
        );
        let startup_capture = global_capture.clone();
        let startup_cleanup = global_cleanup.clone();
        cx.spawn(async move |cx| {
            let main_handle = match open_main.await {
                Ok(handle) => handle,
                Err(error) => {
                    if startup_capture.borrow().is_quitting() {
                        return;
                    }
                    panic!("failed to open GPUI window: {error:#}");
                }
            };
            if !startup_capture.borrow_mut().finish_opening(main_handle) {
                let _ = main_handle.update(cx, |_, window, _| window.remove_window());
                return;
            }
            main_handle
                .update(cx, |view, _, cx| {
                    if let Err(error) = native_usb::install(cx.to_async(), cx.entity().downgrade())
                    {
                        eprintln!("USB camera detection is unavailable: {error}");
                    }
                    view.start_camera_discovery(cx);
                    view.sync_agent_bridge();
                    view.sync_bench_displays();
                    view.sync_bench_setup();
                    view.sync_voice_listener(VoiceListenerTrigger::Explicit);
                    view.spawn_bridge_pump(cx);
                    let native_jobs = view.replay_analysis.read(cx).native_jobs();
                    *startup_cleanup.borrow_mut() = Some(ShutdownCleanup::new(
                        view.supervisor.clone(),
                        native_jobs.clone(),
                        view.close_state.clone(),
                    ));
                    native_termination::install(
                        view.supervisor.clone(),
                        native_jobs,
                        view.close_state.clone(),
                        cx.background_executor().clone(),
                    )
                    .expect("failed to install native termination cleanup");
                })
                .expect("failed to attach native termination cleanup");
            let _ = main_handle.update(cx, |_, window, cx| runtime_probe::start(window, cx));
        })
        .detach();
    });
}

#[cfg(test)]
mod replay_drop_tests {
    use super::{
        CaptureWindow, Launch, LayoutState, Phase, PiezoViewState, ShutdownCoordinator,
        ShutdownIntent, Source, Supervisor, agent_bridge, settings, wait_for_supervisor_terminal,
    };
    use gpui::{
        AppContext, ExternalPaths, FileDropEvent, InputEvent, TestAppContext, WindowOptions, point,
        px,
    };
    use std::{
        fs,
        path::PathBuf,
        sync::{Arc, Mutex},
    };

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "native-replay-drop-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn mcap(&self, name: &str) -> PathBuf {
            use native_stream_types::{NativeBatch, NativeDeviceInfo, NativeEvent};
            use std::time::Instant;

            let path = self.0.join(name);
            let mut recorder = native_recording::NativeRecorder::start(
                &path,
                &NativeDeviceInfo {
                    name: "Native replay fixture".into(),
                    serial: "native-replay-fixture".into(),
                    width: 4,
                    height: 3,
                },
                None,
            )
            .expect("start native MCAP fixture writer");
            let base = 8_000_000_u64;
            recorder
                .submit(Arc::new(NativeBatch {
                    events: vec![
                        NativeEvent {
                            t_us: base + 10,
                            x: 1,
                            y: 0,
                            on: true,
                        },
                        NativeEvent {
                            t_us: base + 20,
                            x: 2,
                            y: 1,
                            on: false,
                        },
                        NativeEvent {
                            t_us: base + 30,
                            x: 3,
                            y: 2,
                            on: true,
                        },
                    ],
                    triggers: Vec::new(),
                    sensor_clock_us: base + 30,
                    received_at: Instant::now(),
                    health: None,
                }))
                .expect("submit native MCAP fixture batch");
            recorder.finish().expect("finalize native MCAP fixture");
            path
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn external_paths(paths: impl IntoIterator<Item = PathBuf>) -> ExternalPaths {
        ExternalPaths(paths.into_iter().collect())
    }

    #[gpui::test]
    async fn root_dispatches_external_path_drop_and_swaps_active_replay(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let supervisor = Supervisor::new();
        let preferences = Arc::new(Mutex::new(settings::Settings::default()));
        let root = cx
            .update(|app| {
                crate::gpui_task::open_window_task(app, WindowOptions::default(), {
                    let supervisor = supervisor.clone();
                    let preferences = preferences.clone();
                    move |window, app| {
                        app.new(|view_cx| {
                            let focus_handle = view_cx.focus_handle();
                            focus_handle.focus(window, view_cx);
                            let subscription = supervisor.subscribe();
                            let task = view_cx.spawn(async move |_, _| {});
                            CaptureWindow {
                                status: "Ready".into(),
                                focus_handle,
                                device: "Not checked".into(),
                                device_available: false,
                                preferences,
                                preferences_path: settings::Settings::file_path(),
                                settings_load_warning: None,
                                settings_recovery_path: None,
                                settings_handle: crate::gpui_task::WindowSlot::default(),
                                settings_subscription: None,
                                camera_controls_handle: crate::gpui_task::WindowSlot::default(),
                                recording_context_handle: crate::gpui_task::WindowSlot::default(),
                                provenance: super::ProvenanceWindowState::default(),
                                supervisor: supervisor.clone(),
                                _snapshot_subscription: subscription,
                                _snapshot_task: task,
                                close_state: std::rc::Rc::new(std::cell::RefCell::new(
                                    ShutdownCoordinator::default(),
                                )),
                                source: Source::Camera,
                                replay_analysis: view_cx
                                    .new(crate::replay_analysis_ui::ReplayAnalysisPanel::new),
                                telemetry: view_cx
                                    .new(|cx| crate::telemetry_ui::TelemetryPanel::new(window, cx)),
                                selected_source: Source::Camera,
                                replay_selection_generation: 0,
                                command_state: super::command_state::CommandState::default(),
                                frozen_frame: None,
                                show_event_view: true,
                                preview_focus_mode: false,
                                centre_view: super::CentreView::Events,
                                show_telemetry_details: false,
                                show_session_details: false,
                                show_error_details: false,
                                error_details_focus_handle: view_cx.focus_handle(),
                                error_retry_focus_handle: view_cx.focus_handle(),
                                connection_focus_handle: view_cx.focus_handle(),
                                camera_discovery: crate::camera_discovery::CameraDiscovery::catalog(
                                ),
                                camera_discovery_task: None,
                                camera_usb_event_pending: false,
                                calibrated_recording_deadline: None,
                                calibrated_recording_deadline_generation: None,
                                recording_preparation_deadline: None,
                                auto_calibration: super::AutoCalibrationLifecycle::default(),
                                idle_sleep_guard: None,
                                idle_sleep_task: None,
                                layout_observations: None,
                                layout_state: LayoutState::default(),
                                pending_recording_path: None,
                                inline_name_edit: Default::default(),
                                recording_clock: Default::default(),
                                full_screen: false,
                                output_path: PathBuf::new(),
                                replay_selection: crate::replay_selection::ReplaySelection::Empty,
                                replay_completion_handled: false,
                                pending_launch: None,
                                paint_evidence: Default::default(),
                                preview_textures: Default::default(),
                                preview_errors: Default::default(),
                                preview_view: Default::default(),
                                preview_focus_handle: view_cx.focus_handle(),
                                piezo_focus_handle: view_cx.focus_handle(),
                                piezo_view: std::rc::Rc::new(std::cell::RefCell::new(
                                    PiezoViewState::default(),
                                )),
                                command_palette: None,
                                command_palette_focus: view_cx.focus_handle(),
                                pending_settings_highlight: None,
                                agent_bridge: None,
                                bridge_command_queue: agent_bridge::BridgeCommandQueue::new(),
                                voice_listener: super::VoiceListenerLifecycle::Stopped {
                                    next_generation: 1,
                                },
                                voice_listener_status: std::sync::Arc::new(std::sync::Mutex::new(
                                    crate::voice_commands::VoiceListenerStatus::Stopped,
                                )),
                                voice_window_gate: crate::voice_commands::new_voice_window_gate(
                                    false,
                                ),
                                _subscriptions: Vec::new(),
                            }
                        })
                    }
                })
            })
            .await
            .unwrap();
        let fixture = Fixture::new();
        root.update(cx, |view, _, cx| {
            view.close_state
                .borrow_mut()
                .force_requested_for_test(ShutdownIntent::CloseWindow);
            let original_phase = supervisor.snapshot().phase;
            let original_selection = view.replay_selection_generation;
            view.begin_validated(Source::Synthetic, None, cx);
            assert_eq!(supervisor.snapshot().phase, original_phase);
            assert_eq!(view.replay_selection_generation, original_selection);
            assert!(view.status.contains("cleanup"));
            *view.close_state.borrow_mut() = ShutdownCoordinator::default();
        })
        .unwrap();

        let active_snapshot = {
            use crate::capture_protocol::{self, wire};
            let mut builder = flatbuffers::FlatBufferBuilder::new();
            let recording = wire::RecordingDiagnostics::create(
                &mut builder,
                &wire::RecordingDiagnosticsArgs::default(),
            );
            let visualization = wire::VisualizationDiagnostics::create(
                &mut builder,
                &wire::VisualizationDiagnosticsArgs::default(),
            );
            let diagnostics = wire::Diagnostics::create(
                &mut builder,
                &wire::DiagnosticsArgs {
                    recording: Some(recording),
                    visualization: Some(visualization),
                    session_generation: 1,
                    diagnostic_sequence: 1,
                    ..Default::default()
                },
            );
            let envelope = wire::Envelope::create(
                &mut builder,
                &wire::EnvelopeArgs {
                    version: 1,
                    payload_type: wire::Payload::Diagnostics,
                    payload: Some(diagnostics.as_union_value()),
                },
            );
            builder.finish_size_prefixed(envelope, Some("PCAP"));
            let capture_protocol::Message::Diagnostics(diagnostics) =
                capture_protocol::decode_size_prefixed(builder.finished_data(), &mut 0).unwrap()
            else {
                panic!("fixture diagnostics failed to decode");
            };
            super::Snapshot {
                phase: Phase::Running,
                source: Some(Source::Synthetic),
                diagnostics: Some(*diagnostics),
                ..super::Snapshot::default()
            }
        };
        let command_receiver = supervisor.install_test_control_channel(active_snapshot.clone());
        root.update(cx, |view, _, cx| {
            view.command_state.reconcile(&active_snapshot);
            assert!(view.command_state.recording_can_start());
            assert!(view.command_state.rerun_command_target().is_some());
            view.close_state
                .borrow_mut()
                .force_requested_for_test(ShutdownIntent::CloseWindow);
            assert!(view.start_recording(cx).is_err());
            view.toggle_rerun(cx);
            assert!(command_receiver.try_recv().is_err());
            assert!(!view.command_state.recording_pending());
            assert!(!view.command_state.rerun_pending());
            assert!(view.output_path.as_os_str().is_empty());
            *view.close_state.borrow_mut() = ShutdownCoordinator::default();
            assert!(view.start_recording(cx).is_ok());
            view.toggle_rerun(cx);
            assert!(view.command_state.recording_pending());
            assert!(view.command_state.rerun_pending());
            assert!(matches!(
                command_receiver.try_recv().unwrap(),
                crate::process_supervisor::Control::StartRecording(_)
            ));
            assert!(matches!(
                command_receiver.try_recv().unwrap(),
                crate::process_supervisor::Control::Command(
                    crate::capture_protocol::UiCommand::EnableRerun,
                    _,
                    _
                )
            ));
            view.command_state = Default::default();
            view.output_path = PathBuf::new();
        })
        .unwrap();
        drop(command_receiver);

        let close_receiver = supervisor.install_test_control_channel(super::Snapshot {
            phase: Phase::Running,
            ..super::Snapshot::default()
        });
        root.update(cx, |view, window, cx| {
            let jobs = view.replay_analysis.read(cx).native_jobs();
            super::begin_close_when_stopped(
                supervisor.clone(),
                jobs.clone(),
                &view.close_state,
                window,
                cx,
                ShutdownIntent::CloseWindow,
                std::time::Duration::ZERO,
            );
            assert!(view.close_state.borrow().blocks_actions());
            assert!(!jobs.can_start());
        })
        .unwrap();
        cx.run_until_parked();
        root.update(cx, |view, _, cx| {
            assert!(!view.close_state.borrow().blocks_actions());
            assert!(view.replay_analysis.read(cx).native_jobs().can_start());
            assert_eq!(supervisor.snapshot().phase, Phase::Running);
        })
        .unwrap();
        drop(close_receiver);
        let _ = supervisor.install_test_control_channel(super::Snapshot::default());
        let recording = fixture.mcap("Replay with spaces 事件.mcap");
        let ready_subscription = supervisor.subscribe();
        supervisor
            .start(Launch {
                program: super::backend_paths::native_replay_worker(),
                args: vec![
                    "replay".into(),
                    "--input".into(),
                    recording.display().to_string(),
                ],
                output: PathBuf::new(),
                telemetry: false,
            })
            .unwrap();
        loop {
            let snapshot = supervisor.snapshot();
            if snapshot.phase == Phase::Running {
                break;
            }
            assert!(
                ready_subscription.changed().await,
                "supervisor subscription closed"
            );
        }
        cx.update_window(root.into(), |_, window, cx| {
            window.dispatch_event(
                FileDropEvent::Entered {
                    position: point(px(20.), px(20.)),
                    paths: external_paths([recording.clone()]),
                }
                .to_platform_input(),
                cx,
            );
            window.dispatch_event(
                FileDropEvent::Submit {
                    position: point(px(20.), px(20.)),
                }
                .to_platform_input(),
                cx,
            );
        })
        .unwrap();
        let status = root.read_with(cx, |view, _| view.status.clone()).unwrap();
        assert_eq!(status, "Opening the recording…");
        cx.run_until_parked();
        let pending_swap = root
            .read_with(cx, |view, _| view.pending_launch.is_some())
            .unwrap();
        assert!(
            pending_swap,
            "a drop while the preview is running must queue the replay swap"
        );
        root.update(cx, |view, _, _| view.pending_launch = None)
            .unwrap();
        supervisor.stop();
        assert!(wait_for_supervisor_terminal(&supervisor, &ready_subscription).await);
        let replay_subscription = supervisor.subscribe();
        cx.update_window(root.into(), |_, window, cx| {
            window.dispatch_event(
                FileDropEvent::Entered {
                    position: point(px(20.), px(20.)),
                    paths: external_paths([fixture.0.join("Replay with spaces 事件.mcap")]),
                }
                .to_platform_input(),
                cx,
            );
            window.dispatch_event(
                FileDropEvent::Submit {
                    position: point(px(20.), px(20.)),
                }
                .to_platform_input(),
                cx,
            );
        })
        .unwrap();
        loop {
            let snapshot = supervisor.snapshot();
            if snapshot.source == Some(Source::Replay) {
                assert!(
                    !matches!(snapshot.phase, Phase::Completed | Phase::Error),
                    "Replay analysis ended before readiness: {} {}",
                    snapshot.message,
                    snapshot.stderr
                );
                if snapshot.replay_analysis_ready.is_some() {
                    assert_eq!(snapshot.phase, Phase::Running);
                    break;
                }
            }
            assert!(
                replay_subscription.changed().await,
                "supervisor subscription closed before replay analysis readiness"
            );
        }
        assert_eq!(
            root.read_with(cx, |view, _| view.source).unwrap(),
            Source::Replay
        );
        let first_generation = supervisor
            .snapshot()
            .replay_analysis_ready
            .as_ref()
            .expect("first replay analysis ready")
            .generation
            .0;
        let second_replay = fixture.mcap("Replay swap 事件.mcap");
        cx.update_window(root.into(), |_, window, cx| {
            window.dispatch_event(
                FileDropEvent::Entered {
                    position: point(px(20.), px(20.)),
                    paths: external_paths([second_replay.clone()]),
                }
                .to_platform_input(),
                cx,
            );
            window.dispatch_event(
                FileDropEvent::Submit {
                    position: point(px(20.), px(20.)),
                }
                .to_platform_input(),
                cx,
            );
        })
        .unwrap();
        loop {
            let snapshot = supervisor.snapshot();
            let pending_swap = root
                .read_with(cx, |view, _| view.pending_launch.is_some())
                .unwrap();
            if snapshot.phase == Phase::Completed && pending_swap {
                root.update(cx, |view, _, cx| {
                    view.start_pending_launch(cx);
                })
                .unwrap();
                continue;
            }
            if snapshot.phase == Phase::Running
                && snapshot
                    .replay_analysis_ready
                    .as_ref()
                    .is_some_and(|ready| ready.generation.0 != first_generation)
            {
                break;
            }
            assert!(
                replay_subscription.changed().await,
                "supervisor subscription closed during replay swap"
            );
        }
        assert_eq!(
            root.read_with(cx, |view, _| {
                view.replay_selection
                    .path()
                    .map(std::path::Path::to_path_buf)
            })
            .unwrap(),
            Some(second_replay)
        );
        assert_eq!(
            root.read_with(cx, |view, _| view.source).unwrap(),
            Source::Replay
        );
        supervisor.stop();
        assert!(wait_for_supervisor_terminal(&supervisor, &replay_subscription).await);
        assert_eq!(supervisor.snapshot().phase, Phase::Completed);
        cx.update_window(root.into(), |_, window, _| window.remove_window())
            .unwrap();
    }

    #[gpui::test]
    async fn open_recording_prompt_validates_the_selected_file_off_the_ui_thread(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().unwrap();
        let invalid = directory.path().join("source.mcap");
        fs::write(&invalid, b"not an MCAP").unwrap();
        let supervisor = Supervisor::new();
        let preferences = Arc::new(Mutex::new(settings::Settings::default()));
        let window_supervisor = supervisor.clone();
        let (view, _) = cx.add_window_view(move |window, view_cx| {
            let focus_handle = view_cx.focus_handle();
            focus_handle.focus(window, view_cx);
            let subscription = window_supervisor.subscribe();
            let task = view_cx.spawn(async move |_, _| {});
            CaptureWindow {
                status: "Ready".into(),
                focus_handle,
                device: "Not checked".into(),
                device_available: false,
                preferences,
                preferences_path: settings::Settings::file_path(),
                settings_load_warning: None,
                settings_recovery_path: None,
                settings_handle: crate::gpui_task::WindowSlot::default(),
                settings_subscription: None,
                camera_controls_handle: crate::gpui_task::WindowSlot::default(),
                recording_context_handle: crate::gpui_task::WindowSlot::default(),
                provenance: super::ProvenanceWindowState::default(),
                supervisor: window_supervisor.clone(),
                _snapshot_subscription: subscription,
                _snapshot_task: task,
                close_state: std::rc::Rc::new(std::cell::RefCell::new(
                    ShutdownCoordinator::default(),
                )),
                source: Source::Replay,
                replay_analysis: view_cx.new(crate::replay_analysis_ui::ReplayAnalysisPanel::new),
                telemetry: view_cx.new(|cx| crate::telemetry_ui::TelemetryPanel::new(window, cx)),
                selected_source: Source::Replay,
                replay_selection_generation: 0,
                command_state: super::command_state::CommandState::default(),
                frozen_frame: None,
                show_event_view: true,
                preview_focus_mode: false,
                centre_view: super::CentreView::Events,
                show_telemetry_details: false,
                show_session_details: false,
                show_error_details: false,
                error_details_focus_handle: view_cx.focus_handle(),
                error_retry_focus_handle: view_cx.focus_handle(),
                connection_focus_handle: view_cx.focus_handle(),
                camera_discovery: crate::camera_discovery::CameraDiscovery::catalog(),
                camera_discovery_task: None,
                camera_usb_event_pending: false,
                calibrated_recording_deadline: None,
                calibrated_recording_deadline_generation: None,
                recording_preparation_deadline: None,
                auto_calibration: super::AutoCalibrationLifecycle::default(),
                idle_sleep_guard: None,
                idle_sleep_task: None,
                layout_observations: None,
                layout_state: LayoutState::default(),
                pending_recording_path: None,
                inline_name_edit: Default::default(),
                recording_clock: Default::default(),
                full_screen: false,
                output_path: PathBuf::new(),
                replay_selection: crate::replay_selection::ReplaySelection::Empty,
                replay_completion_handled: false,
                pending_launch: None,
                paint_evidence: Default::default(),
                preview_textures: Default::default(),
                preview_errors: Default::default(),
                preview_view: Default::default(),
                preview_focus_handle: view_cx.focus_handle(),
                piezo_focus_handle: view_cx.focus_handle(),
                piezo_view: std::rc::Rc::new(std::cell::RefCell::new(PiezoViewState::default())),
                command_palette: None,
                command_palette_focus: view_cx.focus_handle(),
                pending_settings_highlight: None,
                agent_bridge: None,
                bridge_command_queue: agent_bridge::BridgeCommandQueue::new(),
                voice_listener: super::VoiceListenerLifecycle::Stopped { next_generation: 1 },
                voice_listener_status: std::sync::Arc::new(std::sync::Mutex::new(
                    crate::voice_commands::VoiceListenerStatus::Stopped,
                )),
                voice_window_gate: crate::voice_commands::new_voice_window_gate(false),
                _subscriptions: Vec::new(),
            }
        });
        let selected = invalid.clone();
        view.update(cx, |view, cx| view.open_recording(cx));
        assert!(cx.did_prompt_for_paths());
        cx.simulate_path_prompt_response(move |options| {
            assert!(options.files);
            assert!(!options.directories);
            assert!(!options.multiple);
            Some(vec![selected.clone()])
        });
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert!(
                view.status.contains("valid MCAP"),
                "unexpected status: {}",
                view.status
            );
            assert_eq!(view.supervisor.snapshot().phase, Phase::Idle);
        });
    }

    #[gpui::test]
    async fn opening_a_recording_from_the_camera_tab_selects_and_starts_replay(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let fixture = Fixture::new();
        let recording = fixture.mcap("camera opens replay.mcap");
        let supervisor = Supervisor::new();
        let preferences = Arc::new(Mutex::new(settings::Settings::default()));
        let window_supervisor = supervisor.clone();
        let (view, _) = cx.add_window_view(move |window, view_cx| {
            let focus_handle = view_cx.focus_handle();
            focus_handle.focus(window, view_cx);
            let subscription = window_supervisor.subscribe();
            let task = view_cx.spawn(async move |_, _| {});
            CaptureWindow {
                status: "Ready".into(),
                focus_handle,
                device: "Not checked".into(),
                device_available: false,
                preferences,
                preferences_path: settings::Settings::file_path(),
                settings_load_warning: None,
                settings_recovery_path: None,
                settings_handle: crate::gpui_task::WindowSlot::default(),
                settings_subscription: None,
                camera_controls_handle: crate::gpui_task::WindowSlot::default(),
                recording_context_handle: crate::gpui_task::WindowSlot::default(),
                provenance: super::ProvenanceWindowState::default(),
                supervisor: window_supervisor.clone(),
                _snapshot_subscription: subscription,
                _snapshot_task: task,
                close_state: std::rc::Rc::new(std::cell::RefCell::new(
                    ShutdownCoordinator::default(),
                )),
                source: Source::Camera,
                replay_analysis: view_cx.new(crate::replay_analysis_ui::ReplayAnalysisPanel::new),
                telemetry: view_cx.new(|cx| crate::telemetry_ui::TelemetryPanel::new(window, cx)),
                selected_source: Source::Camera,
                replay_selection_generation: 0,
                command_state: super::command_state::CommandState::default(),
                frozen_frame: None,
                show_event_view: true,
                preview_focus_mode: false,
                centre_view: super::CentreView::Events,
                show_telemetry_details: false,
                show_session_details: false,
                show_error_details: false,
                error_details_focus_handle: view_cx.focus_handle(),
                error_retry_focus_handle: view_cx.focus_handle(),
                connection_focus_handle: view_cx.focus_handle(),
                camera_discovery: crate::camera_discovery::CameraDiscovery::catalog(),
                camera_discovery_task: None,
                camera_usb_event_pending: false,
                calibrated_recording_deadline: None,
                calibrated_recording_deadline_generation: None,
                recording_preparation_deadline: None,
                auto_calibration: super::AutoCalibrationLifecycle::default(),
                idle_sleep_guard: None,
                idle_sleep_task: None,
                layout_observations: None,
                layout_state: LayoutState::default(),
                pending_recording_path: None,
                inline_name_edit: Default::default(),
                recording_clock: Default::default(),
                full_screen: false,
                output_path: PathBuf::new(),
                replay_selection: crate::replay_selection::ReplaySelection::Empty,
                replay_completion_handled: false,
                pending_launch: None,
                paint_evidence: Default::default(),
                preview_textures: Default::default(),
                preview_errors: Default::default(),
                preview_view: Default::default(),
                preview_focus_handle: view_cx.focus_handle(),
                piezo_focus_handle: view_cx.focus_handle(),
                piezo_view: std::rc::Rc::new(std::cell::RefCell::new(PiezoViewState::default())),
                command_palette: None,
                command_palette_focus: view_cx.focus_handle(),
                pending_settings_highlight: None,
                agent_bridge: None,
                bridge_command_queue: agent_bridge::BridgeCommandQueue::new(),
                voice_listener: super::VoiceListenerLifecycle::Stopped { next_generation: 1 },
                voice_listener_status: std::sync::Arc::new(std::sync::Mutex::new(
                    crate::voice_commands::VoiceListenerStatus::Stopped,
                )),
                voice_window_gate: crate::voice_commands::new_voice_window_gate(false),
                _subscriptions: Vec::new(),
            }
        });
        let subscription = supervisor.subscribe();
        let selected = recording.clone();
        view.update(cx, |view, cx| view.open_recording(cx));
        assert!(cx.did_prompt_for_paths());
        cx.simulate_path_prompt_response(move |_| Some(vec![selected.clone()]));
        cx.run_until_parked();
        loop {
            let snapshot = supervisor.snapshot();
            if snapshot.source == Some(Source::Replay) {
                assert_ne!(snapshot.phase, Phase::Error, "{}", snapshot.message);
                if snapshot.phase == Phase::Running {
                    break;
                }
            }
            assert!(subscription.changed().await);
        }
        view.read_with(cx, |view, _| {
            assert_eq!(view.source, Source::Replay);
            assert_eq!(view.selected_source, Source::Replay);
            assert_eq!(view.replay_selection.path(), Some(recording.as_path()));
        });
        supervisor.stop();
        assert!(wait_for_supervisor_terminal(&supervisor, &subscription).await);
    }
}

#[cfg(test)]
mod notification_tests {
    use super::{
        Launch, Phase, Snapshot, SnapshotSubscription, Supervisor, spawn_snapshot_updates,
        wait_for_owned_jobs_with_deadline, wait_for_supervisor_terminal,
    };
    use gpui::{AppContext, Context, Render, Styled, Task, TestAppContext, Window, div};
    use std::{
        future::Future,
        path::PathBuf,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        task::Poll,
    };

    #[gpui::test]
    async fn close_wait_includes_native_cli_escalation_and_reaping(cx: &mut TestAppContext) {
        use std::{fs, time::Duration};
        cx.executor().allow_parking();
        let scratch = tempfile::tempdir().unwrap();
        let executable = scratch.path().join("owned-cli");
        let source = scratch.path().join("source.mcap");
        fs::write(&source, b"unchanged fixture source").unwrap();
        crate::install_test_child(&executable);
        let jobs = crate::native_event_job::NativeEventJobManager::default();
        let mut changes = jobs.subscribe();
        jobs.start(
            executable,
            crate::native_event_job::NativeEventJobKind::ExportArrays,
            source.clone(),
            Some(scratch.path().join("export")),
        )
        .unwrap();
        let process_id = loop {
            let snapshot = jobs.snapshot();
            if let Some(process_id) = snapshot
                .diagnostics
                .lines()
                .find_map(|line| line.strip_prefix("CLOSE_JOB_PID="))
            {
                break process_id.parse::<i32>().unwrap();
            }
            assert!(snapshot.status.is_active());
            assert!(changes.changed().await);
        };
        let supervisor = Supervisor::new();
        let subscription = supervisor.subscribe();
        let mut close_wait = Box::pin(wait_for_owned_jobs_with_deadline(
            &supervisor,
            &subscription,
            &jobs,
            &cx.background_executor,
            Duration::from_secs(8),
        ));
        std::future::poll_fn(|cx| {
            assert!(close_wait.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        let capture_receiver = supervisor.install_test_control_channel(Snapshot {
            phase: Phase::Running,
            ..Snapshot::default()
        });
        jobs.cancel().unwrap();
        while jobs.snapshot().status.is_active() {
            assert!(changes.changed().await);
        }
        std::future::poll_fn(|cx| {
            assert!(close_wait.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        drop(capture_receiver);
        let _ = supervisor.install_test_control_channel(Snapshot::default());
        assert!(close_wait.await);
        assert!(!jobs.snapshot().status.is_active());
        assert_eq!(unsafe { libc::kill(process_id, 0) }, -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ESRCH)
        );
        assert_eq!(fs::read(source).unwrap(), b"unchanged fixture source");
    }

    #[gpui::test]
    async fn startup_window_state_tracks_closure_and_rejects_invalid_transitions(
        cx: &mut TestAppContext,
    ) {
        let first = cx
            .update(|app| {
                crate::gpui_task::open_window_task(app, gpui::WindowOptions::default(), |_, app| {
                    app.new(|_| gpui::EmptyView)
                })
            })
            .await
            .unwrap();
        let other = cx
            .update(|app| {
                crate::gpui_task::open_window_task(app, gpui::WindowOptions::default(), |_, app| {
                    app.new(|_| gpui::EmptyView)
                })
            })
            .await
            .unwrap();
        let main_handle = gpui::WindowHandle::<super::CaptureWindow>::new(first.window_id());
        let mut state = super::StartupWindowState::Opening;
        assert!(state.open_handle().is_none());
        assert!(!state.mark_closed(first.window_id()));
        assert!(state.finish_opening(main_handle));
        assert!(!state.finish_opening(main_handle));
        assert_eq!(state.open_handle(), Some(main_handle));
        assert!(!state.mark_closed(other.window_id()));
        assert_eq!(state.open_handle(), Some(main_handle));
        assert!(state.mark_closed(first.window_id()));
        assert_eq!(state, super::StartupWindowState::Closed);
        assert!(state.open_handle().is_none());
        assert!(!state.finish_opening(main_handle));
        assert!(!state.mark_closed(first.window_id()));
        assert!(state.request_quit().is_none());
        assert!(state.is_quitting());
        assert!(!state.finish_opening(main_handle));
        assert!(!state.mark_closed(first.window_id()));
    }

    #[gpui::test]
    async fn app_quit_without_window_settles_after_window_close_and_active_cleanup(
        cx: &mut TestAppContext,
    ) {
        let supervisor = Supervisor::new();
        let controls = supervisor.install_test_control_channel(Snapshot {
            phase: Phase::Running,
            ..Snapshot::default()
        });
        let jobs = crate::native_event_job::NativeEventJobManager::default();
        let coordinator = std::rc::Rc::new(std::cell::RefCell::new(
            super::ShutdownCoordinator::default(),
        ));
        let cleanup =
            super::ShutdownCleanup::new(supervisor.clone(), jobs.clone(), coordinator.clone());
        cx.update(|app| super::begin_app_quit_without_window(cleanup.clone(), app));
        assert!(coordinator.borrow().blocks_actions());
        assert!(!jobs.can_start());
        drop(controls);
        let _ = supervisor.install_test_control_channel(Snapshot::default());
        cx.run_until_parked();
        assert_eq!(
            coordinator.borrow().action(),
            super::ShutdownAction::QuitApplication
        );
    }

    struct DeferredRetirementProbe {
        textures: std::rc::Rc<std::cell::RefCell<crate::preview_texture::PreviewTextureKeeper>>,
        errors: std::rc::Rc<std::cell::RefCell<super::PreviewRendererErrors>>,
    }

    impl Render for DeferredRetirementProbe {
        fn render(
            &mut self,
            window: &mut Window,
            cx: &mut Context<'_, Self>,
        ) -> impl gpui::IntoElement {
            super::schedule_preview_retirement(
                window,
                cx.entity_id(),
                self.textures.clone(),
                self.errors.clone(),
            );
            div().size_full()
        }
    }

    #[gpui::test]
    async fn deferred_image_retirement_notifies_captured_entity_after_next_frame(
        cx: &mut TestAppContext,
    ) {
        use crate::process_supervisor::PreviewFrame;
        use std::sync::Arc;

        let first = Arc::new(PreviewFrame {
            sequence: 1,
            sensor_clock_us: 1,
            positive_count: 0,
            negative_count: 0,
            image: Arc::new(gpui::RenderImage::new(vec![image::Frame::new(
                image::RgbaImage::new(1, 1),
            )])),
            sensor_width: 1,
            sensor_height: 1,
        });
        let second = Arc::new(PreviewFrame {
            sequence: 2,
            sensor_clock_us: 2,
            positive_count: 0,
            negative_count: 0,
            image: Arc::new(gpui::RenderImage::new(vec![image::Frame::new(
                image::RgbaImage::new(1, 1),
            )])),
            sensor_width: 1,
            sensor_height: 1,
        });
        let textures = std::rc::Rc::new(std::cell::RefCell::new(
            crate::preview_texture::PreviewTextureKeeper::default(),
        ));
        textures.borrow_mut().record_painted(Some(first));
        textures.borrow_mut().record_painted(Some(second));
        let errors = std::rc::Rc::new(std::cell::RefCell::new(
            super::PreviewRendererErrors::default(),
        ));
        let (_, cx) = cx.add_window_view(|_, _| DeferredRetirementProbe {
            textures: textures.clone(),
            errors: errors.clone(),
        });

        cx.update(|window, app| window.draw(app).clear(app));
        cx.run_until_parked();

        assert_eq!(textures.borrow().retained_texture_count(), 2);
        assert!(errors.borrow().release_message().is_none());
    }

    struct SnapshotConsumerProbe {
        latest: Snapshot,
        updates: Arc<AtomicUsize>,
        _subscription: SnapshotSubscription,
        _task: Task<()>,
    }

    impl SnapshotConsumerProbe {
        fn new(cx: &mut Context<'_, Self>, supervisor: Supervisor) -> Self {
            let subscription = supervisor.subscribe();
            let updates = Arc::new(AtomicUsize::new(0));
            let updates_in_task = updates.clone();
            let task = spawn_snapshot_updates(
                cx,
                supervisor.clone(),
                subscription.clone(),
                move |this, snapshot, cx| {
                    this.latest = snapshot.clone();
                    updates_in_task.fetch_add(1, Ordering::Relaxed);
                    cx.notify();
                },
            );
            Self {
                latest: Snapshot::default(),
                updates,
                _subscription: subscription,
                _task: task,
            }
        }
    }

    async fn wait_for_snapshot(
        supervisor: &Supervisor,
        subscription: &SnapshotSubscription,
        predicate: impl Fn(&Snapshot) -> bool,
    ) -> Snapshot {
        loop {
            let snapshot = supervisor.snapshot();
            if predicate(&snapshot) {
                return snapshot;
            }
            assert!(
                subscription.changed().await,
                "supervisor subscription closed"
            );
        }
    }

    #[gpui::test]
    async fn independent_snapshot_consumers_and_terminal_wait_follow_real_child_events(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let supervisor = Supervisor::new();
        let first = cx.new(|cx| SnapshotConsumerProbe::new(cx, supervisor.clone()));
        let second = cx.new(|cx| SnapshotConsumerProbe::new(cx, supervisor.clone()));
        let ready_subscription = supervisor.subscribe();
        cx.run_until_parked();
        supervisor
            .start(Launch {
                program: super::backend_paths::native_replay_worker(),
                args: vec!["synthetic".into()],
                output: PathBuf::new(),
                telemetry: false,
            })
            .unwrap();
        let ready = wait_for_snapshot(&supervisor, &ready_subscription, |snapshot| {
            snapshot.phase == Phase::Running && snapshot.diagnostics.is_some()
        })
        .await;
        assert_eq!(ready.phase, Phase::Running);
        cx.run_until_parked();
        assert!(first.read_with(cx, |view, _| matches!(view.latest.phase, Phase::Running)));
        let updates_before_release =
            second.read_with(cx, |view, _| view.updates.load(Ordering::Relaxed));
        assert!(updates_before_release > 0);
        drop(first);
        let close_subscription = supervisor.subscribe();
        let mut close_wait = Box::pin(wait_for_supervisor_terminal(
            &supervisor,
            &close_subscription,
        ));
        std::future::poll_fn(|cx| match close_wait.as_mut().poll(cx) {
            Poll::Pending => Poll::Ready(()),
            Poll::Ready(_) => panic!("child was terminal before the stop release"),
        })
        .await;
        supervisor.stop();
        assert!(close_wait.await);
        let terminal = wait_for_snapshot(&supervisor, &ready_subscription, |snapshot| {
            matches!(snapshot.phase, Phase::Completed | Phase::Error)
        })
        .await;
        assert_eq!(terminal.phase, Phase::Completed);
        cx.run_until_parked();
        let updates_after_release =
            second.read_with(cx, |view, _| view.updates.load(Ordering::Relaxed));
        assert!(updates_after_release > updates_before_release);
        assert_eq!(
            second.read_with(cx, |view, _| view.latest.phase.clone()),
            Phase::Completed
        );
    }
}

#[cfg(test)]
mod shell_activation_tests {
    use super::{
        app_menu, button, replay_loop_presentation, replay_loop_toggle, source_choice, ui_design,
    };
    use gpui::{
        Context, Entity, FocusHandle, Focusable, InteractiveElement, KeyDownEvent, KeyUpEvent,
        Keystroke, Modifiers, ParentElement, Render, Styled, TestAppContext, VisualTestContext,
        Window, WindowAppearance, div, px, size,
    };
    use std::cell::Cell;
    use std::rc::Rc;

    #[derive(Clone)]
    struct ActivationCounts {
        primary: Rc<Cell<usize>>,
        source: Rc<Cell<usize>>,
        replay_loop: Rc<Cell<usize>>,
        disabled: Rc<Cell<usize>>,
        preview_toggles: Rc<Cell<usize>>,
    }

    impl ActivationCounts {
        fn new() -> Self {
            Self {
                primary: Rc::new(Cell::new(0)),
                source: Rc::new(Cell::new(0)),
                replay_loop: Rc::new(Cell::new(0)),
                disabled: Rc::new(Cell::new(0)),
                preview_toggles: Rc::new(Cell::new(0)),
            }
        }
    }

    struct ActivationFixture {
        focus_handle: FocusHandle,
        counts: ActivationCounts,
    }

    impl Focusable for ActivationFixture {
        fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
            self.focus_handle.clone()
        }
    }

    impl Render for ActivationFixture {
        fn render(
            &mut self,
            _window: &mut Window,
            cx: &mut Context<'_, Self>,
        ) -> impl gpui::IntoElement {
            let palette = ui_design::Palette::for_appearance(WindowAppearance::Dark);
            let primary = self.counts.primary.clone();
            let source = self.counts.source.clone();
            let replay_loop = self.counts.replay_loop.clone();
            let disabled = self.counts.disabled.clone();
            div()
                .id("activation-fixture")
                .track_focus(&self.focus_handle)
                .size_full()
                .p_4()
                .flex()
                .flex_col()
                .gap_2()
                .child(button(
                    "primary-capture",
                    "Start Camera Preview",
                    palette,
                    true,
                    move |_, _, _| primary.set(primary.get() + 1),
                    true,
                ))
                .child(source_choice(
                    "source-camera",
                    "Camera",
                    "Preview a connected event camera. Recording stays separate.",
                    palette,
                    true,
                    true,
                    move |_, _, _| source.set(source.get() + 1),
                ))
                .child(replay_loop_toggle(false, true, palette, move |_, _, _| {
                    replay_loop.set(replay_loop.get() + 1);
                }))
                .child(button(
                    "disabled-capture",
                    "Stop Preview",
                    palette,
                    false,
                    move |_, _, _| disabled.set(disabled.get() + 1),
                    false,
                ))
                .on_action(cx.listener(|this, _: &app_menu::TogglePreview, _, cx| {
                    this.counts
                        .preview_toggles
                        .set(this.counts.preview_toggles.get() + 1);
                    cx.notify();
                }))
        }
    }

    fn draw(window_cx: &mut VisualTestContext) {
        window_cx.update(|window, app| {
            window.draw(app).clear(app);
        });
    }

    fn mount(
        cx: &mut TestAppContext,
        counts: ActivationCounts,
    ) -> (Entity<ActivationFixture>, &mut VisualTestContext) {
        let (fixture, window_cx) = cx.add_window_view(move |window, cx| {
            let focus_handle = cx.focus_handle();
            focus_handle.focus(window, cx);
            ActivationFixture {
                focus_handle,
                counts,
            }
        });
        let window_handle = window_cx.windows()[0];
        window_cx.simulate_window_resize(window_handle, size(px(720.), px(560.)));
        draw(window_cx);
        (fixture, window_cx)
    }

    fn click(window_cx: &mut VisualTestContext, selector: &'static str) {
        let bounds = window_cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("missing laid-out control {selector}"));
        window_cx.simulate_click(bounds.center(), Modifiers::default());
        draw(window_cx);
    }

    fn press(window_cx: &mut VisualTestContext, key: &'static str) {
        let keystroke = Keystroke::parse(key).unwrap();
        window_cx.simulate_event(KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        window_cx.simulate_event(KeyUpEvent { keystroke });
        draw(window_cx);
    }

    #[gpui::test]
    fn focused_shell_controls_activate_from_enter_and_space_like_clicks(cx: &mut TestAppContext) {
        let counts = ActivationCounts::new();
        let (fixture, window_cx) = mount(cx, counts.clone());

        click(window_cx, "primary-capture");
        assert_eq!(counts.primary.get(), 1);
        press(window_cx, "enter");
        assert_eq!(counts.primary.get(), 2);
        press(window_cx, "space");
        assert_eq!(counts.primary.get(), 3);

        click(window_cx, "source-camera");
        assert_eq!(counts.source.get(), 1);
        press(window_cx, "enter");
        assert_eq!(counts.source.get(), 2);
        press(window_cx, "space");
        assert_eq!(counts.source.get(), 3);

        click(window_cx, "replay-loop-toggle");
        assert_eq!(counts.replay_loop.get(), 1);
        press(window_cx, "enter");
        assert_eq!(counts.replay_loop.get(), 2);
        press(window_cx, "space");
        assert_eq!(counts.replay_loop.get(), 3);
        assert_eq!(counts.disabled.get(), 0);

        assert_eq!(
            fixture.read_with(window_cx, |fixture, _| fixture.counts.primary.get()),
            3
        );
    }

    #[gpui::test]
    fn disabled_shell_control_ignores_click_and_keyboard_activation(cx: &mut TestAppContext) {
        let counts = ActivationCounts::new();
        let (_fixture, window_cx) = mount(cx, counts.clone());

        click(window_cx, "disabled-capture");
        assert_eq!(counts.disabled.get(), 0);
        press(window_cx, "enter");
        assert_eq!(counts.disabled.get(), 0);
        press(window_cx, "space");
        assert_eq!(counts.disabled.get(), 0);
    }

    #[gpui::test]
    fn app_bindings_leave_space_to_focused_shell_controls(cx: &mut TestAppContext) {
        cx.update(|app| app.bind_keys(app_menu::key_bindings()));
        let counts = ActivationCounts::new();
        let (_fixture, window_cx) = mount(cx, counts.clone());

        click(window_cx, "primary-capture");
        counts.primary.set(0);
        press(window_cx, "space");
        assert_eq!(counts.primary.get(), 1);
        assert_eq!(counts.preview_toggles.get(), 0);

        click(window_cx, "source-camera");
        counts.source.set(0);
        press(window_cx, "space");
        assert_eq!(counts.source.get(), 1);
        assert_eq!(counts.preview_toggles.get(), 0);

        click(window_cx, "replay-loop-toggle");
        counts.replay_loop.set(0);
        press(window_cx, "space");
        assert_eq!(counts.replay_loop.get(), 1);
        assert_eq!(counts.preview_toggles.get(), 0);
    }

    #[test]
    fn loop_toggle_uses_an_icon_with_text_and_keeps_checked_state_accessible() {
        let idle = replay_loop_presentation(false);
        let checked = replay_loop_presentation(true);
        assert_eq!(ui_design::LOOP_REPLAY_LABEL, "↻ Loop");
        assert!(idle.label.starts_with('↻'));
        assert_eq!(idle.label, checked.label);
        assert_ne!(idle.label, "Loop Replay");
        assert!(!idle.accessible_label.contains("Loop Replay"));
        assert_eq!(idle.toggled, gpui::Toggled::False);
        assert_eq!(checked.toggled, gpui::Toggled::True);
    }
}

#[cfg(test)]
mod preview_key_tests {
    use super::{
        CaptureWindow, LayoutState, Phase, PiezoViewState, ProvenanceWindowState,
        ShutdownCoordinator, Snapshot, Source, Supervisor, agent_bridge, app_menu, command_state,
        inline_name_edit, replay_analysis_ui, replay_selection, settings, telemetry_ui,
    };
    use crate::capture_protocol::{self, UiCommand};
    use crate::process_supervisor::Control;
    use gpui::{
        AppContext, Entity, KeyDownEvent, KeyUpEvent, Keystroke, TestAppContext, VisualTestContext,
        px, size,
    };
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};

    fn preview_snapshot(paused: bool, diagnostic_sequence: u64) -> Snapshot {
        Snapshot {
            phase: Phase::Running,
            source: Some(Source::Synthetic),
            diagnostics: Some(capture_protocol::Diagnostics {
                acquisition: capture_protocol::AcquisitionDiagnostics {
                    sensor_clock_us: None,
                    total_events: None,
                    positive_events: None,
                    negative_events: None,
                    total_rate_hz: None,
                    positive_rate_hz: None,
                    negative_rate_hz: None,
                    backlog: None,
                    dropped_packets: None,
                    dropped_packets_available: false,
                    delivery_latency_ms: None,
                    driver_status_available: false,
                },
                recording: capture_protocol::RecordingDiagnostics {
                    phase: Some(capture_protocol::wire::RecordingPhase::Idle),
                    path: None,
                    bytes_written: None,
                    events_written: None,
                    triggers_written: None,
                    queue_bytes: None,
                    finalized: false,
                    error: None,
                    outcome: capture_protocol::wire::RecordingOutcome::Unknown,
                    raw_evidence: Default::default(),
                    derived_mcap: Default::default(),
                },
                preview: capture_protocol::PreviewDiagnostics {
                    sequence: Some(diagnostic_sequence),
                    fps: None,
                    accumulation_ms: None,
                    paused,
                    skipped_batches: None,
                    processing_ms: None,
                    display_adjustment: None,
                },
                visualization: capture_protocol::VisualizationDiagnostics {
                    phase: Some(capture_protocol::wire::VisualizationPhase::Disabled),
                    sampled_events: None,
                    skipped_batches: None,
                    queue_bytes: None,
                    error: None,
                },
                session_generation: 1,
                diagnostic_sequence,
                piezo: Default::default(),
            }),
            ..Snapshot::default()
        }
    }

    fn mount_capture(
        cx: &mut TestAppContext,
        supervisor: Supervisor,
    ) -> (Entity<CaptureWindow>, &mut VisualTestContext) {
        let preferences = Arc::new(Mutex::new(settings::Settings::default()));
        cx.add_window_view(move |window, view_cx| {
            let focus_handle = view_cx.focus_handle();
            focus_handle.focus(window, view_cx);
            let subscription = supervisor.subscribe();
            let task = view_cx.spawn(async move |_, _| {});
            let replay_analysis = view_cx.new(replay_analysis_ui::ReplayAnalysisPanel::new);
            let telemetry = view_cx.new(|cx| telemetry_ui::TelemetryPanel::new(window, cx));
            CaptureWindow {
                status: "Preview key fixture".into(),
                focus_handle,
                device: "Not checked".into(),
                device_available: false,
                preferences,
                preferences_path: settings::Settings::file_path(),
                settings_load_warning: None,
                settings_recovery_path: None,
                settings_handle: crate::gpui_task::WindowSlot::default(),
                settings_subscription: None,
                camera_controls_handle: crate::gpui_task::WindowSlot::default(),
                recording_context_handle: crate::gpui_task::WindowSlot::default(),
                provenance: ProvenanceWindowState::default(),
                supervisor,
                _snapshot_subscription: subscription,
                _snapshot_task: task,
                close_state: Rc::new(RefCell::new(ShutdownCoordinator::default())),
                source: Source::Synthetic,
                replay_analysis,
                telemetry,
                selected_source: Source::Synthetic,
                replay_selection_generation: 0,
                command_state: command_state::CommandState::default(),
                frozen_frame: None,
                show_event_view: true,
                preview_focus_mode: false,
                centre_view: super::CentreView::Events,
                show_telemetry_details: false,
                show_session_details: false,
                show_error_details: false,
                error_details_focus_handle: view_cx.focus_handle(),
                error_retry_focus_handle: view_cx.focus_handle(),
                connection_focus_handle: view_cx.focus_handle(),
                camera_discovery: crate::camera_discovery::CameraDiscovery::catalog(),
                camera_discovery_task: None,
                camera_usb_event_pending: false,
                calibrated_recording_deadline: None,
                calibrated_recording_deadline_generation: None,
                recording_preparation_deadline: None,
                auto_calibration: super::AutoCalibrationLifecycle::default(),
                idle_sleep_guard: None,
                idle_sleep_task: None,
                layout_observations: None,
                layout_state: LayoutState::default(),
                pending_recording_path: None,
                inline_name_edit: Default::default(),
                recording_clock: Default::default(),
                full_screen: false,
                output_path: std::path::PathBuf::new(),
                replay_selection: replay_selection::ReplaySelection::Empty,
                replay_completion_handled: false,
                pending_launch: None,
                paint_evidence: Default::default(),
                preview_textures: Default::default(),
                preview_errors: Default::default(),
                preview_view: Default::default(),
                preview_focus_handle: view_cx.focus_handle(),
                piezo_focus_handle: view_cx.focus_handle(),
                piezo_view: std::rc::Rc::new(std::cell::RefCell::new(PiezoViewState::default())),
                command_palette: None,
                command_palette_focus: view_cx.focus_handle(),
                pending_settings_highlight: None,
                agent_bridge: None,
                bridge_command_queue: agent_bridge::BridgeCommandQueue::new(),
                voice_listener: super::VoiceListenerLifecycle::Stopped { next_generation: 1 },
                voice_listener_status: std::sync::Arc::new(std::sync::Mutex::new(
                    crate::voice_commands::VoiceListenerStatus::Stopped,
                )),
                voice_window_gate: crate::voice_commands::new_voice_window_gate(false),
                _subscriptions: Vec::new(),
            }
        })
    }

    fn draw(window_cx: &mut VisualTestContext) {
        window_cx.update(|window, app| {
            window.draw(app).clear(app);
        });
    }

    fn press(window_cx: &mut VisualTestContext, key: &'static str) {
        let keystroke = Keystroke::parse(key).unwrap();
        window_cx.simulate_event(KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        window_cx.simulate_event(KeyUpEvent { keystroke });
        draw(window_cx);
    }

    #[gpui::test]
    fn space_on_focused_preview_toggles_pause_and_resume(cx: &mut TestAppContext) {
        cx.update(|app| app.bind_keys(app_menu::key_bindings()));
        let supervisor = Supervisor::new();
        let active = preview_snapshot(false, 1);
        let commands = supervisor.install_test_control_channel(active.clone());
        let (capture, window_cx) = mount_capture(cx, supervisor.clone());
        let window_handle = window_cx.windows()[0];
        window_cx.simulate_window_resize(window_handle, size(px(1100.), px(800.)));
        capture.update(window_cx, |view, _| view.command_state.reconcile(&active));
        draw(window_cx);
        let preview_focus =
            capture.read_with(window_cx, |view, _| view.preview_focus_handle.clone());
        window_cx.update(|window, app| preview_focus.focus(window, app));
        draw(window_cx);

        press(window_cx, "space");
        assert!(matches!(
            commands.try_recv(),
            Ok(Control::Command(UiCommand::PausePreview, _, _))
        ));
        assert!(capture.read_with(window_cx, |view, _| view.command_state.preview_pending()));

        let paused = preview_snapshot(true, 2);
        capture.update(window_cx, |view, _| view.command_state.reconcile(&paused));
        draw(window_cx);
        assert!(!capture.read_with(window_cx, |view, _| view.command_state.preview_pending()));
        assert_eq!(
            capture.read_with(window_cx, |view, _| view.command_state.preview_paused()),
            Some(true)
        );

        press(window_cx, "space");
        assert!(matches!(
            commands.try_recv(),
            Ok(Control::Command(UiCommand::ResumePreview, _, _))
        ));
        assert!(capture.read_with(window_cx, |view, _| view.command_state.preview_pending()));
    }

    #[gpui::test]
    async fn pending_recording_name_opens_rejects_commits_and_cancels_inline(
        cx: &mut TestAppContext,
    ) {
        let (capture, window_cx) = mount_capture(cx, Supervisor::new());
        let directory = tempfile::tempdir().expect("temporary directory");
        let output_dir = directory.path().to_path_buf();
        capture.update(window_cx, |view, _| {
            let mut preferences = view
                .preferences
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Ok(changed) = preferences.changed(settings::SettingsChanges {
                output_dir: Some(output_dir.clone()),
                ..Default::default()
            }) {
                *preferences = changed;
            }
        });

        window_cx.update(|window, app| {
            capture.update(app, |view, cx| {
                view.begin_pending_recording_name(window, cx)
            });
        });
        assert!(capture.read_with(window_cx, |view, _| {
            view.inline_name_edit
                .is_editing(inline_name_edit::InlineNameTarget::NextRecording)
        }));
        let initial = capture
            .read_with(window_cx, |view, cx| {
                view.inline_name_edit
                    .payload()
                    .map(|session| session.input.read(cx).text().to_owned())
            })
            .expect("inline editor input");
        assert!(initial.ends_with(".mcap"));

        capture.update(window_cx, |view, cx| view.cancel_inline_name(cx));
        assert!(capture.read_with(window_cx, |view, _| {
            view.inline_name_edit.target().is_none()
        }));
        assert!(capture.read_with(window_cx, |view, _| view.pending_recording_path.is_none()));

        window_cx.update(|window, app| {
            capture.update(app, |view, cx| {
                view.begin_pending_recording_name(window, cx)
            });
        });
        capture.update(window_cx, |view, cx| {
            view.commit_inline_name("..bad".into(), cx)
        });
        assert!(capture.read_with(window_cx, |view, _| view.inline_name_edit.error().is_some()));
        assert!(capture.read_with(window_cx, |view, _| view.pending_recording_path.is_none()));

        capture.update(window_cx, |view, cx| {
            view.commit_inline_name("trial".into(), cx)
        });
        assert!(capture.read_with(window_cx, |view, _| {
            view.inline_name_edit.target().is_none()
        }));
        assert_eq!(
            capture.read_with(window_cx, |view, _| view.pending_recording_path.clone()),
            Some(output_dir.join("trial.mcap"))
        );

        let taken = output_dir.join("taken.mcap");
        std::fs::write(&taken, b"taken").expect("taken file");
        window_cx.update(|window, app| {
            capture.update(app, |view, cx| {
                view.begin_pending_recording_name(window, cx)
            });
        });
        capture.update(window_cx, |view, cx| {
            view.commit_inline_name("taken".into(), cx)
        });
        assert!(capture.read_with(window_cx, |view, _| view.inline_name_edit.error().is_some()));
        assert_eq!(
            capture.read_with(window_cx, |view, _| view.pending_recording_path.clone()),
            Some(output_dir.join("trial.mcap"))
        );
        capture.update(window_cx, |view, cx| view.cancel_inline_name(cx));
    }

    #[gpui::test]
    async fn loaded_recording_name_renames_inline_and_rejects_collisions(cx: &mut TestAppContext) {
        let (capture, window_cx) = mount_capture(cx, Supervisor::new());
        let directory = tempfile::tempdir().expect("temporary directory");
        let current = directory.path().join("trial.mcap");
        std::fs::write(&current, b"\x89MCAP0\r\n").expect("recording fixture");
        let request =
            replay_selection::ReplayRequest::validate(current.clone()).expect("valid recording");
        capture.update(window_cx, |view, _| {
            view.source = Source::Replay;
            view.selected_source = Source::Replay;
            view.replay_selection.load(request);
        });

        window_cx.update(|window, app| {
            capture.update(app, |view, cx| {
                view.begin_loaded_recording_rename(window, cx)
            });
        });
        assert!(capture.read_with(window_cx, |view, _| {
            view.inline_name_edit
                .is_editing(inline_name_edit::InlineNameTarget::LoadedRecording)
        }));
        capture.update(window_cx, |view, cx| {
            view.commit_inline_name("renamed".into(), cx)
        });
        assert!(capture.read_with(window_cx, |view, _| {
            view.inline_name_edit.target().is_none()
        }));
        let renamed = directory.path().join("renamed.mcap");
        assert!(renamed.exists());
        assert!(!current.exists());
        assert_eq!(
            capture.read_with(window_cx, |view, _| view.output_path.clone()),
            renamed
        );
        assert_eq!(
            capture.read_with(window_cx, |view, _| {
                view.replay_selection
                    .display_path()
                    .map(|path| path.to_path_buf())
            }),
            Some(renamed.clone())
        );

        let taken = directory.path().join("taken.mcap");
        std::fs::write(&taken, b"\x89MCAP0\r\n").expect("taken fixture");
        window_cx.update(|window, app| {
            capture.update(app, |view, cx| {
                view.begin_loaded_recording_rename(window, cx)
            });
        });
        capture.update(window_cx, |view, cx| {
            view.commit_inline_name("taken".into(), cx)
        });
        assert!(capture.read_with(window_cx, |view, _| view.inline_name_edit.error().is_some()));
        assert!(capture.read_with(window_cx, |view, _| {
            view.inline_name_edit
                .is_editing(inline_name_edit::InlineNameTarget::LoadedRecording)
        }));
        assert_eq!(
            capture.read_with(window_cx, |view, _| {
                view.replay_selection
                    .display_path()
                    .map(|path| path.to_path_buf())
            }),
            Some(renamed)
        );
        capture.update(window_cx, |view, cx| view.cancel_inline_name(cx));
    }

    #[gpui::test]
    fn loop_toggle_switches_selection_without_flashing_transport_errors_when_idle(
        cx: &mut TestAppContext,
    ) {
        let directory = tempfile::tempdir().expect("tempdir");
        let recording = directory.path().join("loop.mcap");
        std::fs::write(&recording, b"\x89MCAP0\r\n").expect("mcap header");
        let (capture, window_cx) = mount_capture(cx, Supervisor::new());
        capture.update(window_cx, |view, cx| {
            let request =
                replay_selection::ReplayRequest::validate(recording.clone()).expect("valid");
            view.selected_source = Source::Replay;
            view.source = Source::Replay;
            view.replay_selection.load(request);
            cx.notify();
        });
        assert!(!capture.read_with(window_cx, |view, _| view.replay_selection.looping()));
        capture.update(window_cx, |view, cx| view.toggle_replay_loop(cx));
        assert!(capture.read_with(window_cx, |view, _| view.replay_selection.looping()));
        assert!(capture.read_with(window_cx, |view, cx| {
            view.replay_analysis
                .read(cx)
                .controller()
                .last_message()
                .is_none()
        }));
        capture.update(window_cx, |view, cx| view.toggle_replay_loop(cx));
        assert!(!capture.read_with(window_cx, |view, _| view.replay_selection.looping()));
    }

    #[test]
    fn auto_calibration_lifecycle_enforces_valid_and_invalid_transitions() {
        let mut lifecycle = super::AutoCalibrationLifecycle::default();
        assert_eq!(lifecycle, super::AutoCalibrationLifecycle::Idle);

        assert_eq!(
            lifecycle.transition(super::AutoCalibrationEvent::RequestStarted {
                session_generation: 0,
            }),
            Err(super::AutoCalibrationTransitionError::InvalidSessionGeneration)
        );
        assert_eq!(
            lifecycle.transition(super::AutoCalibrationEvent::Settled {
                session_generation: 1,
            }),
            Err(super::AutoCalibrationTransitionError::NotRequested)
        );

        assert_eq!(
            lifecycle.transition(super::AutoCalibrationEvent::RequestStarted {
                session_generation: 4,
            }),
            Ok(())
        );
        assert_eq!(
            lifecycle,
            super::AutoCalibrationLifecycle::Requested {
                started_session_generation: 4,
            }
        );
        assert_eq!(
            lifecycle.transition(super::AutoCalibrationEvent::RequestStarted {
                session_generation: 4,
            }),
            Err(super::AutoCalibrationTransitionError::AlreadyRequested)
        );
        assert_eq!(
            lifecycle.transition(super::AutoCalibrationEvent::StartRejected {
                session_generation: 4,
            }),
            Err(super::AutoCalibrationTransitionError::AlreadyRequested)
        );

        assert_eq!(
            lifecycle.transition(super::AutoCalibrationEvent::Settled {
                session_generation: 5,
            }),
            Ok(())
        );
        assert_eq!(
            lifecycle,
            super::AutoCalibrationLifecycle::Settled {
                session_generation: 5,
            }
        );
        assert_eq!(
            lifecycle.transition(super::AutoCalibrationEvent::RequestStarted {
                session_generation: 5,
            }),
            Err(super::AutoCalibrationTransitionError::AlreadySettled)
        );
        assert_eq!(
            lifecycle.transition(super::AutoCalibrationEvent::Settled {
                session_generation: 5,
            }),
            Err(super::AutoCalibrationTransitionError::NotRequested)
        );

        assert_eq!(
            lifecycle.transition(super::AutoCalibrationEvent::SessionReset),
            Ok(())
        );
        assert_eq!(lifecycle, super::AutoCalibrationLifecycle::Idle);
        assert_eq!(
            lifecycle.transition(super::AutoCalibrationEvent::AlreadyCurrent {
                session_generation: 6,
            }),
            Ok(())
        );
        assert_eq!(
            lifecycle,
            super::AutoCalibrationLifecycle::Settled {
                session_generation: 6,
            }
        );
    }
}
