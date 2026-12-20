use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;

use rune::{AppHandle, Chrome, Cx, El, MenuError, QuitReason, SharedWindowSpec, Tx, WindowHandle};

use crate::rune_app::{
    about, device_controls,
    dialogs::{DialogError, DialogPurpose},
    menus::{self, MAX_RECENT_RECORDINGS, MenuState, MenuSyncError, RecentRecording},
    platform, recording_context, settings,
    state::AppState,
};

pub const PRIMARY_TITLE: &str = "Prophesee Capture";
pub const PRIMARY_SIZE: (f32, f32) = (1100.0, 800.0);
pub const PRIMARY_MIN_SIZE: (f32, f32) = (640.0, 480.0);
pub const STANDARD_CHROME: Chrome = Chrome {
    full_size_content: false,
    traffic_lights: None,
    drag_regions: false,
};
pub const MAX_PENDING_COMMANDS: usize = 128;
pub const RECORDING_STOP_DEADLINE_SECS: f64 = 4.0;
pub const CLEANUP_DEADLINE_SECS: f64 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WindowKey(&'static str);

impl WindowKey {
    pub const CAPTURE: Self = Self("capture");
    pub const SETTINGS: Self = Self("settings");
    pub const CAMERA_CONTROLS: Self = Self("camera-controls");
    pub const RECORDING_CONTEXT: Self = Self("recording-context");
    pub const ABOUT: Self = Self("about");

    pub const fn as_str(self) -> &'static str {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum WindowSlot {
    Primary,
    Settings,
    CameraControls,
    RecordingContext,
    About,
}

impl WindowSlot {
    pub const ALL: [Self; 5] = [
        Self::Primary,
        Self::Settings,
        Self::CameraControls,
        Self::RecordingContext,
        Self::About,
    ];

    pub const fn key(self) -> WindowKey {
        match self {
            Self::Primary => WindowKey::CAPTURE,
            Self::Settings => WindowKey::SETTINGS,
            Self::CameraControls => WindowKey::CAMERA_CONTROLS,
            Self::RecordingContext => WindowKey::RECORDING_CONTEXT,
            Self::About => WindowKey::ABOUT,
        }
    }

    pub const fn is_secondary(self) -> bool {
        !matches!(self, Self::Primary)
    }

    pub const fn title(self) -> &'static str {
        match self {
            Self::Primary => PRIMARY_TITLE,
            Self::Settings => "Settings",
            Self::CameraControls => "Camera Controls",
            Self::RecordingContext => "Recording Context",
            Self::About => "About Prophesee Capture",
        }
    }

    pub const fn size(self) -> (f32, f32) {
        match self {
            Self::Primary => PRIMARY_SIZE,
            Self::Settings => (720.0, 620.0),
            Self::CameraControls => (620.0, 560.0),
            Self::RecordingContext => (760.0, 640.0),
            Self::About => (420.0, 460.0),
        }
    }

    pub const fn min_size(self) -> Option<(f32, f32)> {
        match self {
            Self::Primary => Some(PRIMARY_MIN_SIZE),
            Self::Settings => Some((520.0, 420.0)),
            Self::CameraControls => Some((460.0, 380.0)),
            Self::RecordingContext => Some((520.0, 420.0)),
            Self::About => Some((360.0, 360.0)),
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|slot| slot.key().as_str() == key)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SurfaceSpec {
    pub slot: WindowSlot,
    pub key: WindowKey,
    pub title: &'static str,
    pub size: (f32, f32),
    pub min_size: Option<(f32, f32)>,
}

pub fn surface_spec(slot: WindowSlot) -> SurfaceSpec {
    SurfaceSpec {
        slot,
        key: slot.key(),
        title: slot.title(),
        size: slot.size(),
        min_size: slot.min_size(),
    }
}

pub fn shared_window_spec(slot: WindowSlot) -> Option<SharedWindowSpec<AppState>> {
    let view: fn(&AppState, &mut Cx<AppState>) -> El = match slot {
        WindowSlot::Primary => return None,
        WindowSlot::Settings => settings::view,
        WindowSlot::CameraControls => device_controls::view,
        WindowSlot::RecordingContext => recording_context::view,
        WindowSlot::About => about::view,
    };
    let surface = surface_spec(slot);
    let mut spec = SharedWindowSpec::new(surface.key.as_str(), surface.title, surface.size, view)
        .keep_running()
        .chrome(STANDARD_CHROME)
        .poll(AppState::poll)
        .on_key(AppState::on_key)
        .on_close(on_secondary_closed);
    if let Some(min_size) = surface.min_size {
        spec = spec.min_size(min_size);
    }
    Some(spec)
}

fn on_secondary_closed(state: &mut AppState, tx: &mut Tx) {
    let key = tx.window_key().map(|key| key.to_owned());
    if let Some(key) = key {
        if let Some(slot) = WindowSlot::from_key(&key) {
            state.windows.mark_surface_closed(slot);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurfaceAction {
    Open,
    Show,
    Focus,
    Close,
    Toggle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurfaceOutcome {
    Opened,
    Shown,
    Focused,
    PrimaryFocused,
    Closed,
    Unavailable,
}

pub fn request_surface(
    state: &mut AppState,
    tx: &mut Tx,
    slot: WindowSlot,
    action: SurfaceAction,
) -> SurfaceOutcome {
    if slot == WindowSlot::Primary {
        return match action {
            SurfaceAction::Close => {
                tx.request_user_close();
                SurfaceOutcome::Closed
            }
            SurfaceAction::Open
            | SurfaceAction::Show
            | SurfaceAction::Focus
            | SurfaceAction::Toggle => {
                tx.focus_window(WindowKey::CAPTURE.as_str());
                SurfaceOutcome::PrimaryFocused
            }
        };
    }
    match action {
        SurfaceAction::Close => {
            let handle = state.windows.surfaces.get(&slot).cloned();
            match handle {
                Some(handle) => {
                    handle.close();
                    state.windows.mark_surface_closed(slot);
                    SurfaceOutcome::Closed
                }
                None => SurfaceOutcome::Unavailable,
            }
        }
        SurfaceAction::Toggle => {
            if state.windows.is_surface_open(slot) {
                request_surface(state, tx, slot, SurfaceAction::Close)
            } else {
                request_surface(state, tx, slot, SurfaceAction::Open)
            }
        }
        SurfaceAction::Open | SurfaceAction::Show | SurfaceAction::Focus => {
            let existing = state.windows.surfaces.get(&slot).cloned();
            let created = existing.is_none();
            let handle = match existing {
                Some(handle) => handle,
                None => match shared_window_spec(slot) {
                    Some(spec) => {
                        let handle = tx.open_shared_window(spec);
                        state.windows.attach_surface(slot, handle.clone());
                        handle
                    }
                    None => return SurfaceOutcome::Unavailable,
                },
            };
            if !created {
                match action {
                    SurfaceAction::Show => handle.show(),
                    SurfaceAction::Open | SurfaceAction::Focus => handle.open(),
                    SurfaceAction::Close | SurfaceAction::Toggle => {}
                }
            } else if action == SurfaceAction::Focus {
                handle.focus();
            }
            state.windows.mark_surface_open(slot);
            match action {
                SurfaceAction::Show => SurfaceOutcome::Shown,
                SurfaceAction::Focus => SurfaceOutcome::Focused,
                SurfaceAction::Open | SurfaceAction::Close | SurfaceAction::Toggle => {
                    SurfaceOutcome::Opened
                }
            }
        }
    }
}

pub fn open_surface(state: &mut AppState, tx: &mut Tx, slot: WindowSlot) -> SurfaceOutcome {
    request_surface(state, tx, slot, SurfaceAction::Open)
}

pub fn show_surface(state: &mut AppState, tx: &mut Tx, slot: WindowSlot) -> SurfaceOutcome {
    request_surface(state, tx, slot, SurfaceAction::Show)
}

pub fn focus_surface(state: &mut AppState, tx: &mut Tx, slot: WindowSlot) -> SurfaceOutcome {
    request_surface(state, tx, slot, SurfaceAction::Focus)
}

pub fn toggle_surface(state: &mut AppState, tx: &mut Tx, slot: WindowSlot) -> SurfaceOutcome {
    request_surface(state, tx, slot, SurfaceAction::Toggle)
}

pub fn close_surface(state: &mut AppState, tx: &mut Tx, slot: WindowSlot) -> SurfaceOutcome {
    request_surface(state, tx, slot, SurfaceAction::Close)
}

pub fn bring_all_to_front(state: &mut AppState, tx: &mut Tx) {
    tx.focus_window(WindowKey::CAPTURE.as_str());
    for slot in &state.windows.open_surfaces {
        if let Some(handle) = state.windows.surfaces.get(slot) {
            handle.open();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileOpenSource {
    Dialog,
    OpenedWithApp,
    Dropped,
    Recent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileOpenRequest {
    pub source: FileOpenSource,
    pub paths: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppCommand {
    OpenRecording,
    OpenRerun,
    OpenOutputFolder,
    CopyDiagnostics,
    ToggleCommandPalette,
    ToggleEventView,
    TogglePreview,
    FitPreview,
    ZoomInPreview,
    ZoomOutPreview,
    OpenFiles(FileOpenRequest),
    OpenProvenancePath(PathBuf),
    SaveRecordingTo(PathBuf),
    SelectOutputFolder(PathBuf),
    ClipboardText(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardFailure {
    Superseded,
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandQueueError {
    Full,
}

impl std::fmt::Display for CommandQueueError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Full => formatter.write_str("application command queue is full"),
        }
    }
}

impl std::error::Error for CommandQueueError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordingGatePhase {
    Idle,
    Starting,
    Recording,
    Stopping,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseGatePhase {
    Idle,
    Record,
    Starting,
    Stopping,
    CleaningUp,
    QuitReady,
    Rejected,
}

impl CloseGatePhase {
    pub const fn blocks_quit(self) -> bool {
        matches!(
            self,
            Self::Record | Self::Starting | Self::Stopping | Self::CleaningUp | Self::Rejected
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseIntent {
    CloseWindow,
    Quit,
}

impl CloseIntent {
    const fn merge(self, next: Self) -> Self {
        match (self, next) {
            (Self::Quit, _) | (_, Self::Quit) => Self::Quit,
            (Self::CloseWindow, Self::CloseWindow) => Self::CloseWindow,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateRejection {
    RecordingActive,
    RecordingStarting,
    RecordingStopping,
    CleanupPending,
    DeadlineExpired,
    CleanupFailed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseGateAction {
    BeginCleanup,
    CompleteCleanup,
    RejectCleanup,
    Retry,
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseGateError {
    StaleGeneration {
        expected: u64,
        received: u64,
    },
    InvalidTransition {
        phase: CloseGatePhase,
        action: CloseGateAction,
    },
}

impl std::fmt::Display for CloseGateError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::StaleGeneration { expected, received } => write!(
                formatter,
                "stale close gate generation {received}, expected {expected}"
            ),
            Self::InvalidTransition { phase, action } => {
                write!(formatter, "action {action:?} is invalid in phase {phase:?}")
            }
        }
    }
}

impl std::error::Error for CloseGateError {}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GateDecision {
    Allow,
    Defer {
        generation: u64,
        phase: CloseGatePhase,
        deadline: Option<f64>,
    },
}

impl GateDecision {
    pub const fn is_allowed(self) -> bool {
        matches!(self, Self::Allow)
    }

    pub const fn is_deferred(self) -> bool {
        matches!(self, Self::Defer { .. })
    }

    pub const fn generation(self) -> Option<u64> {
        match self {
            Self::Allow => None,
            Self::Defer { generation, .. } => Some(generation),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateTick {
    Unchanged,
    Expired {
        from: CloseGatePhase,
        generation: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CloseQuitGate {
    phase: CloseGatePhase,
    recording: RecordingGatePhase,
    generation: u64,
    deadline: Option<f64>,
    intent: Option<CloseIntent>,
    rejection: Option<GateRejection>,
}

impl Default for CloseQuitGate {
    fn default() -> Self {
        Self {
            phase: CloseGatePhase::Idle,
            recording: RecordingGatePhase::Idle,
            generation: 0,
            deadline: None,
            intent: None,
            rejection: None,
        }
    }
}

impl CloseQuitGate {
    pub const fn phase(&self) -> CloseGatePhase {
        self.phase
    }

    pub const fn recording_phase(&self) -> RecordingGatePhase {
        self.recording
    }

    pub const fn generation(&self) -> u64 {
        self.generation
    }

    pub const fn deadline(&self) -> Option<f64> {
        self.deadline
    }

    pub const fn intent(&self) -> Option<CloseIntent> {
        self.intent
    }

    pub const fn rejection(&self) -> Option<GateRejection> {
        self.rejection
    }

    fn bump_generation(&mut self) {
        self.generation = self.generation.saturating_add(1);
    }

    pub fn set_recording_phase(&mut self, phase: RecordingGatePhase) {
        self.recording = phase;
        if matches!(
            self.phase,
            CloseGatePhase::Record | CloseGatePhase::Starting
        ) && phase == RecordingGatePhase::Stopping
        {
            self.phase = CloseGatePhase::Stopping;
        }
    }

    pub fn request_close(&mut self, now: f64, intent: CloseIntent) -> GateDecision {
        match self.phase {
            CloseGatePhase::Idle => match self.recording {
                RecordingGatePhase::Idle => {
                    self.bump_generation();
                    self.phase = CloseGatePhase::QuitReady;
                    self.deadline = None;
                    self.intent = None;
                    self.rejection = None;
                    GateDecision::Allow
                }
                RecordingGatePhase::Recording => self.defer(now, CloseGatePhase::Record, intent),
                RecordingGatePhase::Starting => self.defer(now, CloseGatePhase::Starting, intent),
                RecordingGatePhase::Stopping => self.defer(now, CloseGatePhase::Stopping, intent),
            },
            CloseGatePhase::Record
            | CloseGatePhase::Starting
            | CloseGatePhase::Stopping
            | CloseGatePhase::CleaningUp => {
                self.intent = Some(match self.intent {
                    Some(previous) => previous.merge(intent),
                    None => intent,
                });
                GateDecision::Defer {
                    generation: self.generation,
                    phase: self.phase,
                    deadline: self.deadline,
                }
            }
            CloseGatePhase::QuitReady => GateDecision::Allow,
            CloseGatePhase::Rejected => GateDecision::Defer {
                generation: self.generation,
                phase: self.phase,
                deadline: None,
            },
        }
    }

    fn defer(&mut self, now: f64, phase: CloseGatePhase, intent: CloseIntent) -> GateDecision {
        self.bump_generation();
        self.phase = phase;
        self.intent = Some(intent);
        self.rejection = None;
        self.deadline = Some(now + RECORDING_STOP_DEADLINE_SECS);
        GateDecision::Defer {
            generation: self.generation,
            phase: self.phase,
            deadline: self.deadline,
        }
    }

    pub fn begin_cleanup(&mut self, now: f64) -> Result<u64, CloseGateError> {
        match self.phase {
            CloseGatePhase::Record | CloseGatePhase::Starting | CloseGatePhase::Stopping => {
                self.bump_generation();
                self.phase = CloseGatePhase::CleaningUp;
                self.deadline = Some(now + CLEANUP_DEADLINE_SECS);
                self.rejection = None;
                Ok(self.generation)
            }
            phase => Err(CloseGateError::InvalidTransition {
                phase,
                action: CloseGateAction::BeginCleanup,
            }),
        }
    }

    pub fn complete_cleanup(&mut self, generation: u64) -> Result<CloseGatePhase, CloseGateError> {
        if generation != self.generation {
            return Err(CloseGateError::StaleGeneration {
                expected: self.generation,
                received: generation,
            });
        }
        if self.phase != CloseGatePhase::CleaningUp {
            return Err(CloseGateError::InvalidTransition {
                phase: self.phase,
                action: CloseGateAction::CompleteCleanup,
            });
        }
        self.phase = CloseGatePhase::QuitReady;
        self.deadline = None;
        self.rejection = None;
        Ok(self.phase)
    }

    pub fn reject_cleanup(
        &mut self,
        generation: u64,
        reason: GateRejection,
    ) -> Result<(), CloseGateError> {
        if generation != self.generation {
            return Err(CloseGateError::StaleGeneration {
                expected: self.generation,
                received: generation,
            });
        }
        if !matches!(
            self.phase,
            CloseGatePhase::Record
                | CloseGatePhase::Starting
                | CloseGatePhase::Stopping
                | CloseGatePhase::CleaningUp
        ) {
            return Err(CloseGateError::InvalidTransition {
                phase: self.phase,
                action: CloseGateAction::RejectCleanup,
            });
        }
        self.phase = CloseGatePhase::Rejected;
        self.deadline = None;
        self.rejection = Some(reason);
        Ok(())
    }

    pub fn tick(&mut self, now: f64) -> GateTick {
        if !matches!(
            self.phase,
            CloseGatePhase::Record
                | CloseGatePhase::Starting
                | CloseGatePhase::Stopping
                | CloseGatePhase::CleaningUp
        ) {
            return GateTick::Unchanged;
        }
        let Some(deadline) = self.deadline else {
            return GateTick::Unchanged;
        };
        if now < deadline {
            return GateTick::Unchanged;
        }
        let from = self.phase;
        self.bump_generation();
        self.phase = CloseGatePhase::Rejected;
        self.deadline = None;
        self.rejection = Some(GateRejection::DeadlineExpired);
        GateTick::Expired {
            from,
            generation: self.generation,
        }
    }

    pub fn retry(&mut self) -> Result<(), CloseGateError> {
        if self.phase != CloseGatePhase::Rejected {
            return Err(CloseGateError::InvalidTransition {
                phase: self.phase,
                action: CloseGateAction::Retry,
            });
        }
        self.bump_generation();
        self.phase = CloseGatePhase::Idle;
        self.deadline = None;
        self.intent = None;
        self.rejection = None;
        Ok(())
    }

    pub fn cancel(&mut self) -> Result<(), CloseGateError> {
        if self.phase == CloseGatePhase::Idle {
            return Ok(());
        }
        self.bump_generation();
        self.phase = CloseGatePhase::Idle;
        self.deadline = None;
        self.intent = None;
        self.rejection = None;
        Ok(())
    }

    pub fn take_ready_intent(&mut self) -> Option<CloseIntent> {
        if self.phase == CloseGatePhase::QuitReady {
            self.intent.take()
        } else {
            None
        }
    }

    pub fn session_end(&mut self) {
        self.bump_generation();
        self.phase = CloseGatePhase::QuitReady;
        self.deadline = None;
        self.intent = None;
        self.rejection = None;
    }
}

#[derive(Default)]
pub struct WindowsState {
    pub primary_ready: bool,
    pub menu: MenuState,
    pub gate: CloseQuitGate,
    app_handle: Option<AppHandle<AppState>>,
    applied_menu: Option<MenuState>,
    last_jump_recent: Vec<RecentRecording>,
    menu_error: Option<MenuSyncError>,
    surfaces: BTreeMap<WindowSlot, WindowHandle>,
    open_surfaces: BTreeSet<WindowSlot>,
    dialog_purpose: Option<DialogPurpose>,
    dialog_error: Option<DialogError>,
    commands: VecDeque<AppCommand>,
    command_overflow: bool,
    clipboard_failure: Option<ClipboardFailure>,
    file_drag_active: bool,
    keep_awake_requested: bool,
}

impl WindowsState {
    pub fn attach_app_handle(&mut self, handle: AppHandle<AppState>) {
        self.app_handle = Some(handle);
    }

    pub fn app_handle_for_platform(&self) -> Option<AppHandle<AppState>> {
        self.app_handle.clone()
    }

    pub fn mark_primary_ready(&mut self, ready: bool) {
        self.primary_ready = ready;
    }

    pub fn on_setup(&mut self) {
        self.sync_menu();
        self.sync_jump_list();
    }

    pub fn poll(&mut self, clock: f64, tx: &mut Tx) -> bool {
        let mut changed = false;
        if self.gate.tick(clock) != GateTick::Unchanged {
            changed = true;
        }
        if let Some(intent) = self.gate.take_ready_intent() {
            match intent {
                CloseIntent::CloseWindow => tx.close_window(),
                CloseIntent::Quit => tx.quit(),
            }
            changed = true;
        }
        if self.sync_menu() {
            changed = true;
        }
        if self.sync_keep_awake(tx) {
            changed = true;
        }
        changed
    }

    pub fn desired_keep_awake(&self) -> bool {
        !matches!(self.gate.recording_phase(), RecordingGatePhase::Idle)
            || matches!(
                self.gate.phase(),
                CloseGatePhase::Starting | CloseGatePhase::Stopping | CloseGatePhase::CleaningUp
            )
    }

    fn sync_keep_awake(&mut self, tx: &mut Tx) -> bool {
        let desired = self.desired_keep_awake();
        if desired == self.keep_awake_requested {
            return false;
        }
        tx.set_keep_awake(desired);
        for handle in self.surfaces.values() {
            handle.set_keep_awake(desired);
        }
        self.keep_awake_requested = desired;
        true
    }

    pub fn release_keep_awake(&mut self, tx: &mut Tx) {
        if !self.keep_awake_requested {
            return;
        }
        tx.set_keep_awake(false);
        for handle in self.surfaces.values() {
            handle.set_keep_awake(false);
        }
        self.keep_awake_requested = false;
    }

    fn sync_menu(&mut self) -> bool {
        if self.applied_menu.as_ref() == Some(&self.menu) {
            return false;
        }
        let Some(handle) = self.app_handle.clone() else {
            return false;
        };
        let result = match menus::menu_items(&self.menu) {
            Ok(items) => handle.set_menu(items).map_err(MenuSyncError::Native),
            Err(error) => Err(error),
        };
        self.sync_jump_list();
        match result {
            Ok(()) => {
                self.menu_error = None;
                self.applied_menu = Some(self.menu.clone());
                true
            }
            Err(MenuSyncError::Native(MenuError::NotRunning)) => false,
            Err(error) => {
                self.menu_error = Some(error);
                self.applied_menu = Some(self.menu.clone());
                true
            }
        }
    }

    fn sync_jump_list(&mut self) {
        if self.last_jump_recent == self.menu.recent_recordings {
            return;
        }
        platform::install_jump_list(&self.menu.recent_recordings);
        self.last_jump_recent = self.menu.recent_recordings.clone();
    }

    pub fn menu_state(&self) -> &MenuState {
        &self.menu
    }

    pub fn menu_state_mut(&mut self) -> &mut MenuState {
        &mut self.menu
    }

    pub fn record_menu_error(&mut self, error: MenuSyncError) {
        self.menu_error = Some(error);
    }

    pub fn menu_error(&self) -> Option<&MenuSyncError> {
        self.menu_error.as_ref()
    }

    pub fn take_menu_error(&mut self) -> Option<MenuSyncError> {
        self.menu_error.take()
    }

    pub fn surface_handle(&self, slot: WindowSlot) -> Option<&WindowHandle> {
        self.surfaces.get(&slot)
    }

    pub fn is_surface_open(&self, slot: WindowSlot) -> bool {
        self.open_surfaces.contains(&slot)
    }

    pub fn open_surface_slots(&self) -> Vec<WindowSlot> {
        self.open_surfaces.iter().copied().collect()
    }

    fn attach_surface(&mut self, slot: WindowSlot, handle: WindowHandle) {
        self.surfaces.insert(slot, handle);
        self.mark_surface_open(slot);
    }

    pub fn mark_surface_open(&mut self, slot: WindowSlot) {
        if !slot.is_secondary() {
            return;
        }
        self.open_surfaces.insert(slot);
        self.set_surface_menu_flag(slot, true);
    }

    pub fn mark_surface_closed(&mut self, slot: WindowSlot) {
        if !slot.is_secondary() {
            return;
        }
        self.open_surfaces.remove(&slot);
        self.set_surface_menu_flag(slot, false);
    }

    fn set_surface_menu_flag(&mut self, slot: WindowSlot, open: bool) {
        match slot {
            WindowSlot::Primary => {}
            WindowSlot::Settings => self.menu.settings_open = open,
            WindowSlot::CameraControls => self.menu.camera_controls_open = open,
            WindowSlot::RecordingContext => self.menu.recording_context_open = open,
            WindowSlot::About => self.menu.about_open = open,
        }
    }

    pub fn set_recording_phase(&mut self, phase: RecordingGatePhase) {
        self.gate.set_recording_phase(phase);
    }

    pub fn handle_close_request(&mut self, now: f64) -> GateDecision {
        self.gate.request_close(now, CloseIntent::CloseWindow)
    }

    pub fn handle_quit_request(&mut self, now: f64, reason: QuitReason) -> GateDecision {
        if reason == QuitReason::SessionEnd {
            self.gate.session_end();
            return GateDecision::Allow;
        }
        self.gate.request_close(now, CloseIntent::Quit)
    }

    pub fn note_quit_accepted(&mut self, tx: &mut Tx) {
        self.release_keep_awake(tx);
    }

    pub fn queue_command(&mut self, command: AppCommand) {
        if let Err(error) = self.push_command(command) {
            self.note_command_overflow(error);
        }
    }

    pub fn push_command(&mut self, command: AppCommand) -> Result<(), CommandQueueError> {
        if self.commands.len() >= MAX_PENDING_COMMANDS {
            self.command_overflow = true;
            return Err(CommandQueueError::Full);
        }
        self.commands.push_back(command);
        Ok(())
    }

    pub fn note_command_overflow(&mut self, _error: CommandQueueError) {
        self.command_overflow = true;
    }

    pub fn take_commands(&mut self) -> Vec<AppCommand> {
        self.commands.drain(..).collect()
    }

    pub fn pending_command_count(&self) -> usize {
        self.commands.len()
    }

    pub fn command_overflowed(&self) -> bool {
        self.command_overflow
    }

    pub fn route_files(
        &mut self,
        source: FileOpenSource,
        paths: &[PathBuf],
    ) -> Result<(), CommandQueueError> {
        if paths.is_empty() {
            return Ok(());
        }
        if source == FileOpenSource::Dropped {
            self.file_drag_active = false;
        }
        let request = FileOpenRequest {
            source,
            paths: paths.to_vec(),
        };
        self.push_command(AppCommand::OpenFiles(request))
    }

    pub fn route_dropped_files(&mut self, paths: &[PathBuf]) -> Result<(), CommandQueueError> {
        self.route_files(FileOpenSource::Dropped, paths)
    }

    pub fn route_opened_files(&mut self, paths: &[PathBuf]) -> Result<(), CommandQueueError> {
        self.route_files(FileOpenSource::OpenedWithApp, paths)
    }

    pub fn route_recent_recording(&mut self, path: PathBuf) -> Result<(), CommandQueueError> {
        self.remember_recent_recording(path.clone());
        self.route_files(FileOpenSource::Recent, &[path])
    }

    pub fn route_dialog_selection(
        &mut self,
        purpose: DialogPurpose,
        path: PathBuf,
    ) -> Result<(), CommandQueueError> {
        match purpose {
            DialogPurpose::OpenRecording => {
                self.remember_recent_recording(path.clone());
                self.route_files(FileOpenSource::Dialog, &[path])
            }
            DialogPurpose::InspectProvenance => {
                self.push_command(AppCommand::OpenProvenancePath(path))
            }
            DialogPurpose::SaveRecording => self.push_command(AppCommand::SaveRecordingTo(path)),
            DialogPurpose::ChooseOutputFolder => {
                self.push_command(AppCommand::SelectOutputFolder(path))
            }
        }
    }

    pub fn remember_recent_recording(&mut self, path: PathBuf) {
        if path.as_os_str().is_empty() {
            return;
        }
        let entry = RecentRecording::from_path(path);
        self.menu
            .recent_recordings
            .retain(|existing| existing.path != entry.path);
        self.menu.recent_recordings.insert(0, entry);
        self.menu.recent_recordings.truncate(MAX_RECENT_RECORDINGS);
    }

    pub fn set_file_drag_active(&mut self, active: bool) {
        self.file_drag_active = active;
    }

    pub fn file_drag_active(&self) -> bool {
        self.file_drag_active
    }

    pub fn note_dialog_cancelled(&mut self, purpose: DialogPurpose) {
        self.dialog_purpose = Some(purpose);
        self.dialog_error = None;
    }

    pub fn note_dialog_failed(&mut self, purpose: DialogPurpose, error: DialogError) {
        self.dialog_purpose = Some(purpose);
        self.dialog_error = Some(error);
    }

    pub fn dialog_error(&self) -> Option<&DialogError> {
        self.dialog_error.as_ref()
    }

    pub fn take_dialog_error(&mut self) -> Option<DialogError> {
        self.dialog_error.take()
    }

    pub fn last_dialog_purpose(&self) -> Option<DialogPurpose> {
        self.dialog_purpose
    }

    pub fn note_clipboard_result(&mut self, result: Result<(), rune::CopyError>) {
        match result {
            Ok(()) => self.clipboard_failure = None,
            Err(rune::CopyError::Superseded) => {
                self.clipboard_failure = Some(ClipboardFailure::Superseded)
            }
            Err(rune::CopyError::Failed(message)) => {
                self.clipboard_failure = Some(ClipboardFailure::Failed(message))
            }
            Err(other) => {
                self.clipboard_failure = Some(ClipboardFailure::Failed(other.to_string()))
            }
        }
    }

    pub fn clipboard_failure(&self) -> Option<&ClipboardFailure> {
        self.clipboard_failure.as_ref()
    }
}

pub fn open_shared_window_from_handle(
    handle: &AppHandle<AppState>,
    slot: WindowSlot,
) -> Option<WindowHandle> {
    let spec = shared_window_spec(slot)?;
    Some(handle.open_shared_window(spec))
}

pub fn queue_app_command(state: &mut AppState, command: AppCommand) {
    state.windows.queue_command(command);
}

#[cfg(test)]
mod tests {
    use super::{
        AppCommand, CLEANUP_DEADLINE_SECS, CloseGateError, CloseGatePhase, CloseIntent,
        CloseQuitGate, CommandQueueError, FileOpenSource, GateDecision, GateRejection, GateTick,
        MAX_PENDING_COMMANDS, RECORDING_STOP_DEADLINE_SECS, RecordingGatePhase, STANDARD_CHROME,
        WindowSlot, WindowsState, shared_window_spec, surface_spec,
    };
    use crate::rune_app::menus::MAX_RECENT_RECORDINGS;
    use std::path::PathBuf;

    #[test]
    fn window_slots_have_unique_keys_and_surface_specs() {
        let mut keys = std::collections::BTreeSet::new();
        for slot in WindowSlot::ALL {
            let key = slot.key().as_str();
            assert!(keys.insert(key), "duplicate window key {key}");
            assert_eq!(WindowSlot::from_key(key), Some(slot));
            let spec = surface_spec(slot);
            assert_eq!(spec.key, slot.key());
            assert_eq!(spec.title, slot.title());
            assert!(spec.size.0 > 0.0 && spec.size.1 > 0.0);
        }
        assert!(WindowSlot::Primary.min_size().is_some());
    }

    #[test]
    fn shared_specs_only_build_for_secondary_slots() {
        assert!(shared_window_spec(WindowSlot::Primary).is_none());
        for slot in [
            WindowSlot::Settings,
            WindowSlot::CameraControls,
            WindowSlot::RecordingContext,
            WindowSlot::About,
        ] {
            let spec = shared_window_spec(slot);
            assert!(spec.is_some());
            if let Some(spec) = spec {
                assert_eq!(spec.key(), slot.key().as_str());
                assert_eq!(spec.title.as_str(), slot.title());
            }
        }
    }

    #[test]
    fn secondary_surfaces_use_standard_native_chrome_and_keep_geometry() {
        assert_eq!(
            STANDARD_CHROME,
            rune::Chrome {
                full_size_content: false,
                traffic_lights: None,
                drag_regions: false,
            }
        );
        assert_eq!(STANDARD_CHROME.titlebar_inset(), 0.0);
        assert!(STANDARD_CHROME.traffic_light_rects().is_none());
        for slot in WindowSlot::ALL {
            let Some(spec) = shared_window_spec(slot) else {
                assert_eq!(slot, WindowSlot::Primary);
                continue;
            };
            let surface = surface_spec(slot);
            assert_eq!(spec.key(), surface.key.as_str());
            assert_eq!(spec.title.as_str(), surface.title);
            assert_eq!(spec.size, surface.size);
            assert_eq!(spec.min_size, surface.min_size);
            assert!(spec.min_size.is_some());
            assert_eq!(spec.chrome, STANDARD_CHROME);
            assert!(!spec.chrome.full_size_content);
            assert!(spec.chrome.traffic_lights.is_none());
            assert!(!spec.chrome.drag_regions);
            assert_eq!(spec.chrome.titlebar_inset(), 0.0);
            assert!(spec.chrome.traffic_light_rects().is_none());
        }
    }

    #[test]
    fn idle_close_and_quit_are_allowed_and_reach_quit_ready() {
        let mut gate = CloseQuitGate::default();
        let close = gate.request_close(10.0, CloseIntent::CloseWindow);
        assert_eq!(close, GateDecision::Allow);
        assert_eq!(gate.phase(), CloseGatePhase::QuitReady);
        assert_eq!(gate.deadline(), None);
        assert_eq!(gate.take_ready_intent(), None);

        let mut gate = CloseQuitGate::default();
        let quit = gate.request_close(10.0, CloseIntent::Quit);
        assert_eq!(quit, GateDecision::Allow);
        assert_eq!(gate.phase(), CloseGatePhase::QuitReady);
    }

    #[test]
    fn active_recording_defers_and_coalesces_with_quit_intent() {
        let mut gate = CloseQuitGate::default();
        gate.set_recording_phase(RecordingGatePhase::Recording);
        let first = gate.request_close(10.0, CloseIntent::CloseWindow);
        assert_eq!(
            first,
            GateDecision::Defer {
                generation: 1,
                phase: CloseGatePhase::Record,
                deadline: Some(10.0 + RECORDING_STOP_DEADLINE_SECS),
            }
        );
        assert_eq!(gate.intent(), Some(CloseIntent::CloseWindow));
        let quit = gate.request_close(10.5, CloseIntent::Quit);
        assert_eq!(
            quit,
            GateDecision::Defer {
                generation: 1,
                phase: CloseGatePhase::Record,
                deadline: Some(10.0 + RECORDING_STOP_DEADLINE_SECS),
            }
        );
        assert_eq!(gate.intent(), Some(CloseIntent::Quit));
        gate.set_recording_phase(RecordingGatePhase::Stopping);
        assert_eq!(gate.phase(), CloseGatePhase::Stopping);
        let cleanup_generation = gate.begin_cleanup(11.0);
        assert_eq!(cleanup_generation, Ok(2));
        assert_eq!(gate.phase(), CloseGatePhase::CleaningUp);
        assert_eq!(gate.deadline(), Some(11.0 + CLEANUP_DEADLINE_SECS));
        assert_eq!(gate.complete_cleanup(2), Ok(CloseGatePhase::QuitReady));
        assert_eq!(
            gate.complete_cleanup(1),
            Err(CloseGateError::StaleGeneration {
                expected: 2,
                received: 1,
            })
        );
        assert_eq!(gate.take_ready_intent(), Some(CloseIntent::Quit));
    }

    #[test]
    fn starting_and_stopping_recordings_defer_with_matching_phase() {
        for (recording, expected_phase) in [
            (RecordingGatePhase::Starting, CloseGatePhase::Starting),
            (RecordingGatePhase::Stopping, CloseGatePhase::Stopping),
        ] {
            let mut gate = CloseQuitGate::default();
            gate.set_recording_phase(recording);
            let decision = gate.request_close(1.0, CloseIntent::Quit);
            assert!(decision.is_deferred());
            assert_eq!(gate.phase(), expected_phase);
            assert_eq!(
                decision,
                GateDecision::Defer {
                    generation: 1,
                    phase: expected_phase,
                    deadline: Some(1.0 + RECORDING_STOP_DEADLINE_SECS),
                }
            );
        }
    }

    #[test]
    fn deadline_expiry_fences_generation_and_requires_retry() {
        let mut gate = CloseQuitGate::default();
        gate.set_recording_phase(RecordingGatePhase::Recording);
        let deferred = gate.request_close(1.0, CloseIntent::Quit);
        let generation = deferred.generation();
        assert_eq!(generation, Some(1));
        let expiry = 1.0 + RECORDING_STOP_DEADLINE_SECS;
        assert_eq!(
            gate.tick(expiry),
            GateTick::Expired {
                from: CloseGatePhase::Record,
                generation: 2,
            }
        );
        assert_eq!(gate.phase(), CloseGatePhase::Rejected);
        assert_eq!(gate.rejection(), Some(GateRejection::DeadlineExpired));
        assert_eq!(gate.deadline(), None);
        assert_eq!(
            gate.complete_cleanup(1),
            Err(CloseGateError::StaleGeneration {
                expected: 2,
                received: 1,
            })
        );
        let rejected = gate.request_close(expiry + 1.0, CloseIntent::CloseWindow);
        assert_eq!(
            rejected,
            GateDecision::Defer {
                generation: 2,
                phase: CloseGatePhase::Rejected,
                deadline: None,
            }
        );
        assert_eq!(gate.retry(), Ok(()));
        assert_eq!(gate.phase(), CloseGatePhase::Idle);
        assert_eq!(gate.cancel(), Ok(()));
        assert_eq!(gate.phase(), CloseGatePhase::Idle);
    }

    #[test]
    fn cleanup_failure_rejects_until_retry_and_cancel_clears_intent() {
        let mut gate = CloseQuitGate::default();
        gate.set_recording_phase(RecordingGatePhase::Recording);
        assert!(
            gate.request_close(2.0, CloseIntent::CloseWindow)
                .is_deferred()
        );
        let generation = gate.begin_cleanup(2.5);
        assert_eq!(generation, Ok(2));
        assert_eq!(gate.reject_cleanup(2, GateRejection::CleanupFailed), Ok(()));
        assert_eq!(gate.phase(), CloseGatePhase::Rejected);
        assert_eq!(gate.rejection(), Some(GateRejection::CleanupFailed));
        assert_eq!(gate.retry(), Ok(()));
        gate.set_recording_phase(RecordingGatePhase::Recording);
        assert!(gate.request_close(3.0, CloseIntent::Quit).is_deferred());
        assert_eq!(gate.cancel(), Ok(()));
        assert_eq!(gate.phase(), CloseGatePhase::Idle);
        assert_eq!(gate.intent(), None);
    }

    #[test]
    fn session_end_is_allowed_without_deferral() {
        let mut state = WindowsState::default();
        state.set_recording_phase(RecordingGatePhase::Recording);
        let decision = state.handle_quit_request(5.0, rune::QuitReason::SessionEnd);
        assert_eq!(decision, GateDecision::Allow);
        assert_eq!(state.gate.phase(), CloseGatePhase::QuitReady);
        assert_eq!(state.gate.take_ready_intent(), None);
    }

    #[test]
    fn dropped_and_opened_files_route_into_bounded_commands()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut state = WindowsState::default();
        state.set_file_drag_active(true);
        state.route_dropped_files(&[PathBuf::from("/tmp/a.mcap")])?;
        assert!(!state.file_drag_active());
        state.route_opened_files(&[PathBuf::from("/tmp/b.mcap"), PathBuf::from("/tmp/c.mcap")])?;
        let commands = state.take_commands();
        assert_eq!(commands.len(), 2);
        let first = commands.first().ok_or("missing first command")?;
        match first {
            AppCommand::OpenFiles(request) => {
                assert_eq!(request.source, FileOpenSource::Dropped);
                assert_eq!(request.paths, vec![PathBuf::from("/tmp/a.mcap")]);
            }
            _ => return Err("expected file open command".into()),
        }
        let second = commands.get(1).ok_or("missing second command")?;
        match second {
            AppCommand::OpenFiles(request) => {
                assert_eq!(request.source, FileOpenSource::OpenedWithApp);
                assert_eq!(request.paths.len(), 2);
            }
            _ => return Err("expected second file open command".into()),
        }
        Ok(())
    }

    #[test]
    fn command_queue_is_bounded() -> Result<(), Box<dyn std::error::Error>> {
        let mut state = WindowsState::default();
        for _ in 0..MAX_PENDING_COMMANDS {
            state.push_command(AppCommand::OpenRerun)?;
        }
        assert_eq!(state.pending_command_count(), MAX_PENDING_COMMANDS);
        assert_eq!(
            state.push_command(AppCommand::OpenRerun),
            Err(CommandQueueError::Full)
        );
        assert!(state.command_overflowed());
        state.take_commands();
        assert_eq!(state.pending_command_count(), 0);
        Ok(())
    }

    #[test]
    fn recent_recordings_are_deduplicated_and_bounded() {
        let mut state = WindowsState::default();
        for index in 0..(MAX_RECENT_RECORDINGS + 3) {
            state.remember_recent_recording(PathBuf::from(format!("/tmp/trial-{index}.mcap")));
        }
        assert_eq!(state.menu.recent_recordings.len(), MAX_RECENT_RECORDINGS);
        assert_eq!(
            state
                .menu
                .recent_recordings
                .first()
                .map(|entry| entry.label.clone()),
            Some(format!("trial-{}.mcap", MAX_RECENT_RECORDINGS + 2))
        );
        let newest_path = PathBuf::from("/tmp/trial-6.mcap");
        state.remember_recent_recording(newest_path.clone());
        let first = state.menu.recent_recordings.first();
        assert_eq!(first.map(|entry| entry.path.clone()), Some(newest_path));
        let repeated = state
            .menu
            .recent_recordings
            .iter()
            .filter(|entry| entry.path == PathBuf::from("/tmp/trial-6.mcap"))
            .count();
        assert_eq!(repeated, 1);
    }

    #[test]
    fn menu_flags_track_open_surfaces() {
        let mut state = WindowsState::default();
        assert!(!state.menu.settings_open);
        state.mark_surface_open(WindowSlot::Settings);
        assert!(state.menu.settings_open);
        assert!(state.is_surface_open(WindowSlot::Settings));
        state.mark_surface_open(WindowSlot::About);
        assert!(state.menu.about_open);
        state.mark_surface_closed(WindowSlot::Settings);
        assert!(!state.menu.settings_open);
        assert!(!state.is_surface_open(WindowSlot::Settings));
        assert_eq!(state.open_surface_slots(), vec![WindowSlot::About]);
    }

    #[test]
    fn recording_and_cleanup_keep_awake() {
        let mut state = WindowsState::default();
        assert!(!state.desired_keep_awake());
        state.set_recording_phase(RecordingGatePhase::Recording);
        assert!(state.desired_keep_awake());
        state.set_recording_phase(RecordingGatePhase::Idle);
        assert!(!state.desired_keep_awake());
        state.set_recording_phase(RecordingGatePhase::Stopping);
        assert!(state.desired_keep_awake());
        assert!(state.handle_close_request(1.0).is_deferred());
        state.gate.set_recording_phase(RecordingGatePhase::Stopping);
        assert!(state.desired_keep_awake());
    }

    #[test]
    fn clipboard_failure_is_recorded_without_string_erasure() {
        let mut state = WindowsState::default();
        state.note_clipboard_result(Ok(()));
        assert!(state.clipboard_failure().is_none());
        state.note_clipboard_result(Err(rune::CopyError::Superseded));
        assert!(
            state
                .clipboard_failure()
                .is_some_and(|failure| matches!(failure, super::ClipboardFailure::Superseded))
        );
        state.note_clipboard_result(Err(rune::CopyError::Failed("denied".to_owned())));
        assert_eq!(
            state.clipboard_failure(),
            Some(&super::ClipboardFailure::Failed("denied".to_owned()))
        );
    }
}
