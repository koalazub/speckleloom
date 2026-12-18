use std::{
    fmt::Display,
    path::{Path, PathBuf},
};

use thiserror::Error;

use crate::rune_ui::format::{format_binary_bytes, format_rate_hz};

use super::centre::{
    CentrePaneDragState, CentrePaneKind, CentrePaneLayout, CentrePaneList, CentreView,
};
use super::commands::{
    BenchSectionToggle, CaptureSource, CloseIntent, RecordingRenameTarget, ScopeChannel,
    SettingsGroup, SettingsUpdate, ShakerAmplifierPower, ShellCommand,
};
use super::layout::ShellLayoutState;
use super::notifications::{
    AlertAction, AlertEntry, AlertState, AlertTone, ApparatusContext, ApparatusStatus,
    CameraConnectionState, CommandProblem, HardwareSnapshot, NotificationDismissals,
    NotificationFeed, NotificationKind, PiezoPhase, bench_instrument_alert, command_problem_alert,
    ensure_sentence_period, notification_is_visible, piezo_contact_alert,
};
use super::palette::{
    CommandRecordingState, PaletteAction, PaletteContext, PaletteEntry, PaletteState,
    entries as palette_entries,
};
use super::rename::{
    InlineRecordingRename, RenameFileNameError, RenameResult, display_file_name,
    resolve_pending_destination, resolve_rename_destination,
};
use super::style::TAB_DRAG_STRIDE_REM;

#[derive(Debug, Error)]
pub enum ShellError {
    #[error("Capture is closing.")]
    Closing,
    #[error("Stop Recording before switching sources.")]
    RecordingActive,
    #[error("Stop Recording before connecting a camera.")]
    RecordingActiveConnect,
    #[error("Start the preview before recording.")]
    PreviewNotRunning,
    #[error("Recording is unavailable during replay.")]
    RecordingUnavailableInReplay,
    #[error("Recording preparation is already in progress.")]
    PreparationActive,
    #[error("Wait for hot-pixel calibration to finish or cancel it first.")]
    CalibrationActive,
    #[error("Stop recording or calibration before {operation}.")]
    RecordingBusy { operation: &'static str },
    #[error("Start the camera preview before calibrating.")]
    CameraPreviewNotRunning,
    #[error("Open a recording before renaming it.")]
    NoRecordingLoaded,
    #[error("Wait for replay to finish loading or stopping.")]
    ReplayBusy,
    #[error("Stop Recording before opening another file.")]
    RecordingActiveOpen,
    #[error("Stop preview before choosing a folder.")]
    SessionActiveChooseFolder,
    #[error("The session is closing.")]
    ClosingSession,
    #[error("No active recording.")]
    NoActiveRecording,
    #[error("A command is already pending.")]
    CommandPending,
    #[error("Preview status is unavailable until the preview starts.")]
    PreviewUnavailable,
    #[error("Rerun is unavailable.")]
    RerunUnavailable,
    #[error("No recording is loaded.")]
    NoLoadedRecording,
    #[error("{source}")]
    Rename {
        #[source]
        source: RenameFileNameError,
    },
}

impl From<RenameFileNameError> for ShellError {
    fn from(source: RenameFileNameError) -> Self {
        Self::Rename { source }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayCompletionNotice {
    Pending,
    Announced,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayRequest {
    pub path: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureSourceMode {
    Selection(CaptureSource),
    Live {
        source: CaptureSource,
        selected: CaptureSource,
    },
    Replay {
        selected: CaptureSource,
        completion: ReplayCompletionNotice,
    },
}

impl CaptureSourceMode {
    pub fn selection(selected: CaptureSource) -> Self {
        Self::Selection(selected)
    }

    pub fn session_source(self) -> CaptureSource {
        match self {
            Self::Selection(selected) => selected,
            Self::Live { source, .. } => source,
            Self::Replay { .. } => CaptureSource::Replay,
        }
    }

    pub fn selected_source(self) -> CaptureSource {
        match self {
            Self::Selection(selected)
            | Self::Live { selected, .. }
            | Self::Replay { selected, .. } => selected,
        }
    }

    pub fn select(&mut self, selected: CaptureSource) {
        *self = match *self {
            Self::Selection(_) => Self::Selection(selected),
            Self::Live { source, .. } => Self::Live { source, selected },
            Self::Replay { completion, .. } => Self::Replay {
                selected,
                completion,
            },
        };
    }

    pub fn begin_session(&mut self, source: CaptureSource) {
        *self = match source {
            CaptureSource::Camera | CaptureSource::Synthetic => Self::Live {
                source,
                selected: source,
            },
            CaptureSource::Replay => Self::Replay {
                selected: CaptureSource::Replay,
                completion: ReplayCompletionNotice::Pending,
            },
        };
    }

    pub fn arm_replay_completion(&mut self) {
        if let Self::Replay { completion, .. } = self {
            *completion = ReplayCompletionNotice::Pending;
        }
    }

    pub fn action_source(self, active: bool) -> CaptureSource {
        if active {
            self.session_source()
        } else {
            self.selected_source()
        }
    }

    pub fn is_replay_related(self) -> bool {
        self.session_source() == CaptureSource::Replay
            || self.selected_source() == CaptureSource::Replay
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PendingLaunch {
    Replay(ReplayRequest),
    Source(CaptureSource),
    ConnectCamera,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeftRailTab {
    Source,
    Setup,
    Bench,
}

impl LeftRailTab {
    pub const ALL: [Self; 3] = [Self::Source, Self::Setup, Self::Bench];

    pub fn label(self) -> &'static str {
        match self {
            Self::Source => "Source",
            Self::Setup => "Setup",
            Self::Bench => "Bench",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Source => "left-rail-tab-source",
            Self::Setup => "left-rail-tab-setup",
            Self::Bench => "left-rail-tab-bench",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PreviewState {
    #[default]
    Unavailable,
    Running,
    Paused,
}

impl PreviewState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unavailable => "Unavailable",
            Self::Running => "Running",
            Self::Paused => "Paused",
        }
    }

    pub fn is_paused(self) -> bool {
        matches!(self, Self::Paused)
    }

    pub fn is_running(self) -> bool {
        matches!(self, Self::Running)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordingPhase {
    Idle,
    Starting,
    Recording,
    Flushing,
    Completed,
    Failed,
}

impl RecordingPhase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Starting => "Starting",
            Self::Recording => "Recording",
            Self::Flushing => "Flushing",
            Self::Completed => "Completed",
            Self::Failed => "Failed",
        }
    }

    pub fn is_live(self) -> bool {
        matches!(self, Self::Starting | Self::Recording | Self::Flushing)
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingState {
    pub phase: Option<RecordingPhase>,
    pub path: Option<PathBuf>,
    pub pending: bool,
    pub retryable: bool,
    pub message: Option<String>,
}

impl Default for RecordingState {
    fn default() -> Self {
        Self {
            phase: None,
            path: None,
            pending: false,
            retryable: true,
            message: None,
        }
    }
}

impl RecordingState {
    pub fn is_live(&self) -> bool {
        self.phase.is_some_and(RecordingPhase::is_live)
    }

    pub fn is_recording(&self) -> bool {
        self.phase == Some(RecordingPhase::Recording)
    }

    pub fn phase_label(&self) -> &'static str {
        match self.phase {
            Some(phase) => phase.label(),
            None => "Unavailable",
        }
    }

    pub fn symbol(&self) -> &'static str {
        match self.phase {
            Some(RecordingPhase::Recording) => "●",
            Some(RecordingPhase::Starting | RecordingPhase::Flushing) => "◌",
            Some(RecordingPhase::Completed) => "✓",
            Some(RecordingPhase::Failed) => "!",
            Some(RecordingPhase::Idle) => "○",
            None => "○",
        }
    }

    pub fn summary(&self) -> &'static str {
        match self.phase {
            Some(RecordingPhase::Starting) => "Starting",
            Some(RecordingPhase::Recording) => "Recording",
            Some(RecordingPhase::Flushing) => "Saving",
            Some(RecordingPhase::Completed) => "Saved",
            Some(RecordingPhase::Failed) => "Failed",
            Some(RecordingPhase::Idle) => "Idle",
            None => "Unavailable",
        }
    }

    pub fn status_text(&self) -> String {
        format!("{} {}", self.symbol(), self.summary())
    }

    pub fn recording_label(&self, preparation_active: bool) -> &'static str {
        if preparation_active {
            return "Preparing…";
        }
        match self.phase {
            None => "Recording Unavailable",
            Some(RecordingPhase::Starting) => "Starting Recording…",
            Some(RecordingPhase::Recording) if self.pending => "Starting Recording…",
            Some(RecordingPhase::Recording) => "Stop Recording",
            Some(RecordingPhase::Flushing) => "Saving Recording…",
            Some(RecordingPhase::Failed) if !self.retryable => "Recording Failed",
            Some(RecordingPhase::Idle | RecordingPhase::Completed | RecordingPhase::Failed) => {
                "Start Recording"
            }
        }
    }

    pub fn note(&self, editable: bool) -> String {
        match self.phase {
            Some(RecordingPhase::Recording | RecordingPhase::Starting | RecordingPhase::Flushing) => {
                "Recording writes events, triggers and piezo samples to MCAP. Preview keeps running."
                    .to_owned()
            }
            Some(RecordingPhase::Completed) => {
                "Recording saved. Preview keeps running and replay can open the file.".to_owned()
            }
            Some(RecordingPhase::Failed) => self
                .message
                .clone()
                .unwrap_or_else(|| "Recording failed. Check Diagnostics, then try again.".to_owned()),
            Some(RecordingPhase::Idle) | None if editable => {
                "Preview does not write a file. Choose the file name before recording.".to_owned()
            }
            Some(RecordingPhase::Idle) | None => {
                "Start the preview, then record to MCAP in the output folder.".to_owned()
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RerunPhase {
    #[default]
    Unavailable,
    Disabled,
    Starting,
    Connected,
    Stopping,
    Failed,
}

impl RerunPhase {
    pub fn label(self, pending: bool) -> &'static str {
        if pending {
            return match self {
                Self::Connected => "Stopping Rerun…",
                Self::Disabled | Self::Starting => "Starting Rerun…",
                Self::Stopping => "Stopping Rerun…",
                Self::Unavailable | Self::Failed => "Rerun Unavailable",
            };
        }
        match self {
            Self::Unavailable | Self::Failed => "Rerun Unavailable",
            Self::Disabled => "Start Rerun Stream",
            Self::Starting => "Starting Rerun…",
            Self::Connected => "Stop Rerun Stream",
            Self::Stopping => "Stopping Rerun…",
        }
    }

    pub fn actionable(self) -> bool {
        matches!(self, Self::Disabled | Self::Connected)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreparationStage {
    CalibratingHotPixels,
    DarkeningDisplays,
    ArmingBench,
}

impl PreparationStage {
    pub fn label(self) -> &'static str {
        match self {
            Self::CalibratingHotPixels => "Calibrating hot pixels",
            Self::DarkeningDisplays => "Darkening displays",
            Self::ArmingBench => "Arming bench",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordingPreparationState {
    Idle,
    Active {
        stage: PreparationStage,
        destination: PathBuf,
        preset_summary: String,
    },
    Failed {
        stage: PreparationStage,
        message: String,
    },
    Cancelled {
        stage: PreparationStage,
        message: String,
    },
}

impl Default for RecordingPreparationState {
    fn default() -> Self {
        Self::Idle
    }
}

impl RecordingPreparationState {
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Active { .. })
    }

    pub fn stage(&self) -> Option<PreparationStage> {
        match self {
            Self::Idle => None,
            Self::Active { stage, .. }
            | Self::Failed { stage, .. }
            | Self::Cancelled { stage, .. } => Some(*stage),
        }
    }

    pub fn destination(&self) -> Option<&Path> {
        match self {
            Self::Active { destination, .. } => Some(destination.as_path()),
            Self::Idle | Self::Failed { .. } | Self::Cancelled { .. } => None,
        }
    }

    pub fn status_text(&self) -> Option<String> {
        match self {
            Self::Idle => None,
            Self::Active {
                stage,
                preset_summary,
                ..
            } => Some(match stage {
                PreparationStage::CalibratingHotPixels => {
                    "Preparing recording: calibrating hot pixels before arming bench instruments…"
                        .to_owned()
                }
                PreparationStage::DarkeningDisplays => {
                    "Preparing recording: darkening displays before arming wavegen…".to_owned()
                }
                PreparationStage::ArmingBench => {
                    format!("Preparing recording: arming bench ({preset_summary})…")
                }
            }),
            Self::Failed { message, .. } | Self::Cancelled { message, .. } => Some(message.clone()),
        }
    }

    pub fn alert(&self) -> Option<AlertState> {
        match self {
            Self::Failed { message, .. } => Some(AlertState::danger(
                "Recording preparation failed",
                ensure_sentence_period(message),
            )),
            Self::Cancelled { message, .. } => Some(AlertState::warning(
                "Recording preparation cancelled",
                ensure_sentence_period(message),
            )),
            Self::Idle | Self::Active { .. } => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CalibrationState {
    Idle,
    Baseline,
    Apply,
    Reopen,
    Verification,
    RecordingStart,
    Completed { start_recording: bool },
    Failed(String),
    Cancelled(String),
}

impl Default for CalibrationState {
    fn default() -> Self {
        Self::Idle
    }
}

impl CalibrationState {
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Baseline | Self::Apply | Self::Reopen | Self::Verification | Self::RecordingStart
        )
    }

    pub fn stage_label(&self) -> Option<&'static str> {
        match self {
            Self::Baseline => Some("Baseline"),
            Self::Apply => Some("Apply mask"),
            Self::Reopen => Some("Reopen camera"),
            Self::Verification => Some("Verification"),
            Self::RecordingStart => Some("Start recording"),
            Self::Idle | Self::Completed { .. } | Self::Failed(_) | Self::Cancelled(_) => None,
        }
    }

    pub fn status_text(&self) -> Option<String> {
        match self {
            Self::Idle => None,
            Self::Baseline
            | Self::Apply
            | Self::Reopen
            | Self::Verification
            | Self::RecordingStart => Some(format!(
                "Calibrating hot pixels: {} in progress. Recording stays off until it finishes or is cancelled.",
                self.stage_label().unwrap_or("stage")
            )),
            Self::Completed { start_recording } => Some(if *start_recording {
                "Hot-pixel mask applied and verified. Recording start submitted.".to_owned()
            } else {
                "Hot-pixel mask applied and verified. Recording is ready.".to_owned()
            }),
            Self::Failed(message) => Some(message.clone()),
            Self::Cancelled(message) => Some(message.clone()),
        }
    }

    pub fn alert(&self) -> Option<AlertState> {
        match self {
            Self::Failed(message) => Some(AlertState::danger(
                "Hot-pixel calibration failed",
                ensure_sentence_period(message),
            )),
            Self::Cancelled(message) => Some(AlertState::warning(
                "Hot-pixel calibration cancelled",
                ensure_sentence_period(message),
            )),
            Self::Idle
            | Self::Baseline
            | Self::Apply
            | Self::Reopen
            | Self::Verification
            | Self::RecordingStart
            | Self::Completed { .. } => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionPhase {
    Idle,
    Starting,
    Running,
    Stopping,
    Completed,
    Failed,
}

impl SessionPhase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Starting => "Starting",
            Self::Running => "Running",
            Self::Stopping => "Stopping",
            Self::Completed => "Completed",
            Self::Failed => "Failed",
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, Self::Starting | Self::Running | Self::Stopping)
    }

    pub fn is_running(self) -> bool {
        matches!(self, Self::Running)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSnapshot {
    pub generation: u64,
    pub phase: SessionPhase,
    pub source: Option<CaptureSource>,
    pub camera_ready: bool,
    pub message: String,
    pub retryable: bool,
}

impl Default for SessionSnapshot {
    fn default() -> Self {
        Self {
            generation: 0,
            phase: SessionPhase::Idle,
            source: None,
            camera_ready: false,
            message: String::new(),
            retryable: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureSessionState {
    Idle,
    Starting {
        source: CaptureSource,
        camera_ready: bool,
        generation: u64,
    },
    Running {
        source: CaptureSource,
        camera_ready: bool,
        generation: u64,
    },
    Stopping {
        source: CaptureSource,
        generation: u64,
    },
    Completed {
        source: CaptureSource,
        message: String,
        generation: u64,
    },
    Failed {
        source: CaptureSource,
        message: String,
        retryable: bool,
        generation: u64,
    },
}

impl Default for CaptureSessionState {
    fn default() -> Self {
        Self::Idle
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum SessionTransitionError {
    #[error("stale session generation {offered} is older than {current}")]
    StaleGeneration { current: u64, offered: u64 },
    #[error("illegal session transition from {from} to {to}")]
    IllegalTransition {
        from: &'static str,
        to: &'static str,
    },
}

impl CaptureSessionState {
    pub fn from_snapshot(snapshot: &SessionSnapshot, fallback_source: CaptureSource) -> Self {
        let source = snapshot.source.unwrap_or(fallback_source);
        match snapshot.phase {
            SessionPhase::Idle => Self::Idle,
            SessionPhase::Starting => Self::Starting {
                source,
                camera_ready: snapshot.camera_ready,
                generation: snapshot.generation,
            },
            SessionPhase::Running => Self::Running {
                source,
                camera_ready: snapshot.camera_ready,
                generation: snapshot.generation,
            },
            SessionPhase::Stopping => Self::Stopping {
                source,
                generation: snapshot.generation,
            },
            SessionPhase::Completed => Self::Completed {
                source,
                message: snapshot.message.clone(),
                generation: snapshot.generation,
            },
            SessionPhase::Failed => Self::Failed {
                source,
                message: snapshot.message.clone(),
                retryable: snapshot.retryable,
                generation: snapshot.generation,
            },
        }
    }

    pub fn phase(&self) -> SessionPhase {
        match self {
            Self::Idle => SessionPhase::Idle,
            Self::Starting { .. } => SessionPhase::Starting,
            Self::Running { .. } => SessionPhase::Running,
            Self::Stopping { .. } => SessionPhase::Stopping,
            Self::Completed { .. } => SessionPhase::Completed,
            Self::Failed { .. } => SessionPhase::Failed,
        }
    }

    pub fn source(&self) -> Option<CaptureSource> {
        match self {
            Self::Idle => None,
            Self::Starting { source, .. }
            | Self::Running { source, .. }
            | Self::Stopping { source, .. }
            | Self::Completed { source, .. }
            | Self::Failed { source, .. } => Some(*source),
        }
    }

    pub fn generation(&self) -> u64 {
        match self {
            Self::Idle => 0,
            Self::Starting { generation, .. }
            | Self::Running { generation, .. }
            | Self::Stopping { generation, .. }
            | Self::Completed { generation, .. }
            | Self::Failed { generation, .. } => *generation,
        }
    }

    pub fn camera_ready(&self) -> bool {
        match self {
            Self::Starting { camera_ready, .. } | Self::Running { camera_ready, .. } => {
                *camera_ready
            }
            Self::Idle | Self::Stopping { .. } | Self::Completed { .. } | Self::Failed { .. } => {
                false
            }
        }
    }

    pub fn is_active(&self) -> bool {
        self.phase().is_active()
    }

    pub fn is_running(&self) -> bool {
        self.phase().is_running()
    }

    pub fn message(&self) -> Option<&str> {
        match self {
            Self::Completed { message, .. } | Self::Failed { message, .. } => {
                Some(message.as_str())
            }
            Self::Idle | Self::Starting { .. } | Self::Running { .. } | Self::Stopping { .. } => {
                None
            }
        }
    }

    pub fn phase_label(&self, source: CaptureSource) -> &'static str {
        match (source == CaptureSource::Replay, self.phase()) {
            (_, SessionPhase::Idle) => "Ready",
            (true, SessionPhase::Starting) => "Loading replay",
            (true, SessionPhase::Running) => "Replaying",
            (true, SessionPhase::Stopping) => "Stopping replay",
            (true, SessionPhase::Completed) => "Replay finished",
            (true, SessionPhase::Failed) => "Replay failed",
            (false, SessionPhase::Starting) => "Starting preview",
            (false, SessionPhase::Running) => "Previewing",
            (false, SessionPhase::Stopping) => "Stopping preview",
            (false, SessionPhase::Completed) => "Preview stopped",
            (false, SessionPhase::Failed) => "Preview failed",
        }
    }
}

fn session_transition_allowed(from: SessionPhase, to: SessionPhase) -> bool {
    if from == to {
        return true;
    }
    match from {
        SessionPhase::Idle => matches!(to, SessionPhase::Starting | SessionPhase::Running),
        SessionPhase::Starting => matches!(
            to,
            SessionPhase::Running
                | SessionPhase::Stopping
                | SessionPhase::Completed
                | SessionPhase::Failed
                | SessionPhase::Idle
        ),
        SessionPhase::Running => matches!(
            to,
            SessionPhase::Stopping | SessionPhase::Completed | SessionPhase::Failed
        ),
        SessionPhase::Stopping => matches!(
            to,
            SessionPhase::Completed | SessionPhase::Failed | SessionPhase::Idle
        ),
        SessionPhase::Completed => matches!(to, SessionPhase::Starting | SessionPhase::Idle),
        SessionPhase::Failed => matches!(
            to,
            SessionPhase::Starting | SessionPhase::Idle | SessionPhase::Completed
        ),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionNotice {
    pub title: String,
    pub message: String,
    pub detail: String,
    pub recovery: String,
    pub can_retry: bool,
    pub camera_unavailable: bool,
}

impl SessionNotice {
    pub fn from_message(message: String) -> Self {
        Self {
            title: "Session failed".to_owned(),
            message,
            detail: String::new(),
            recovery: "Check Diagnostics, then try again.".to_owned(),
            can_retry: false,
            camera_unavailable: false,
        }
    }

    pub fn alert(&self) -> AlertState {
        let tone = if self.camera_unavailable {
            AlertTone::Warning
        } else {
            AlertTone::Danger
        };
        let mut alert = AlertState::new(tone, self.title.clone(), self.message.clone());
        if !self.recovery.trim().is_empty() {
            alert = alert.with_detail(self.recovery.clone());
        }
        alert
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaintedPreviewFrame {
    pub sequence: u64,
    pub sensor_width: u32,
    pub sensor_height: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CloseState {
    Open,
    Closing(CloseIntent),
    Closed,
    Failed {
        intent: CloseIntent,
        message: String,
    },
}

impl Default for CloseState {
    fn default() -> Self {
        Self::Open
    }
}

impl CloseState {
    pub fn blocks_actions(&self) -> bool {
        !matches!(self, Self::Open)
    }

    pub fn intent(&self) -> Option<CloseIntent> {
        match self {
            Self::Open | Self::Closed => None,
            Self::Closing(intent) | Self::Failed { intent, .. } => Some(*intent),
        }
    }

    pub fn is_closed(&self) -> bool {
        matches!(self, Self::Closed)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CloseResult {
    Closed(CloseIntent),
    Deferred { reason: String },
    Rejected { reason: String },
    Cancelled,
    Failed { message: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayCompletion {
    NaturalEnd,
    OperatorStop,
    Failure,
}

impl ReplayCompletion {
    pub fn status_text(self) -> &'static str {
        match self {
            Self::NaturalEnd => "Replay finished. Replay from Start to watch it again.",
            Self::OperatorStop => "Replay stopped. Replay from Start to watch it again.",
            Self::Failure => "Replay ended with an error. Check the details, then try again.",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplaySnapshot {
    pub loaded_path: Option<PathBuf>,
    pub looping: bool,
    pub completion: Option<ReplayCompletion>,
}

impl Default for ReplaySnapshot {
    fn default() -> Self {
        Self {
            loaded_path: None,
            looping: false,
            completion: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayUiState {
    pub loaded_path: Option<PathBuf>,
    pub looping: bool,
    pub completion: Option<ReplayCompletion>,
    pub completion_announced: bool,
    pub selection_generation: u64,
}

impl Default for ReplayUiState {
    fn default() -> Self {
        Self {
            loaded_path: None,
            looping: false,
            completion: None,
            completion_announced: false,
            selection_generation: 0,
        }
    }
}

impl ReplayUiState {
    pub fn is_loaded(&self) -> bool {
        self.loaded_path.is_some()
    }

    pub fn display_file_name(&self) -> Option<String> {
        self.loaded_path.as_deref().map(display_file_name)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DiagnosticsSnapshot {
    pub session_generation: Option<u64>,
    pub diagnostic_sequence: Option<u64>,
    pub total_events: Option<u64>,
    pub positive_events: Option<u64>,
    pub negative_events: Option<u64>,
    pub total_rate_hz: Option<f64>,
    pub backlog: Option<u64>,
    pub dropped_packets: Option<u64>,
    pub delivery_latency_ms: Option<f64>,
    pub recording_phase: Option<RecordingPhase>,
    pub recording_bytes_written: Option<u64>,
    pub recording_events_written: Option<u64>,
    pub recording_triggers_written: Option<u64>,
    pub recording_queue_bytes: Option<u64>,
    pub recording_finalized: bool,
    pub recording_error: Option<String>,
    pub preview_sequence: Option<u64>,
    pub preview_fps: Option<f64>,
    pub preview_accumulation_ms: Option<u32>,
    pub preview_paused: bool,
    pub preview_skipped_batches: Option<u64>,
    pub preview_processing_ms: Option<f64>,
    pub visualization_sampled_events: Option<u64>,
    pub visualization_skipped_batches: Option<u64>,
    pub visualization_queue_bytes: Option<u64>,
    pub visualization_error: Option<String>,
    pub piezo_phase: Option<PiezoPhase>,
    pub piezo_port: Option<String>,
    pub piezo_samples_received: Option<u64>,
    pub piezo_message: Option<String>,
}

fn display_optional<T: Display>(value: Option<T>) -> String {
    match value {
        Some(value) => value.to_string(),
        None => "Unavailable".to_owned(),
    }
}

impl DiagnosticsSnapshot {
    pub fn technical_text(
        &self,
        source: Option<CaptureSource>,
        session_phase: SessionPhase,
        hardware: &HardwareSnapshot,
    ) -> String {
        let mut lines = vec![
            format!(
                "Source: {}",
                source.map(CaptureSource::label).unwrap_or("Unavailable")
            ),
            format!("Phase: {}", session_phase.label()),
            format!(
                "Output bytes: {}",
                display_optional(self.recording_bytes_written)
            ),
        ];
        lines.push("Bench instruments".to_owned());
        lines.extend(hardware.bench_diagnostics_lines());
        lines.push(format!(
            "Session generation: {}",
            display_optional(self.session_generation)
        ));
        lines.push(format!(
            "Diagnostic sequence: {}",
            display_optional(self.diagnostic_sequence)
        ));
        lines.push("Acquisition".to_owned());
        lines.push(format!(
            "Total events: {}",
            display_optional(self.total_events)
        ));
        lines.push(format!(
            "Positive events: {}",
            display_optional(self.positive_events)
        ));
        lines.push(format!(
            "Negative events: {}",
            display_optional(self.negative_events)
        ));
        lines.push(format!(
            "Total rate Hz: {}",
            match self.total_rate_hz {
                Some(rate) => format_rate_hz(Some(rate)),
                None => "Unavailable".to_owned(),
            }
        ));
        lines.push(format!("Backlog: {}", display_optional(self.backlog)));
        lines.push(format!(
            "Dropped packets: {}",
            display_optional(self.dropped_packets)
        ));
        lines.push(format!(
            "Delivery latency ms: {}",
            display_optional(self.delivery_latency_ms)
        ));
        lines.push("Recording".to_owned());
        lines.push(format!(
            "Phase: {}",
            self.recording_phase
                .map_or("Unavailable", RecordingPhase::label)
        ));
        lines.push(format!(
            "Bytes written: {}",
            display_optional(self.recording_bytes_written)
        ));
        lines.push(format!(
            "Events written: {}",
            display_optional(self.recording_events_written)
        ));
        lines.push(format!(
            "Triggers written: {}",
            display_optional(self.recording_triggers_written)
        ));
        lines.push(format!(
            "Queue bytes: {}",
            display_optional(self.recording_queue_bytes)
        ));
        lines.push(format!("Finalized: {}", self.recording_finalized));
        lines.push(format!(
            "Error: {}",
            self.recording_error.as_deref().unwrap_or("None")
        ));
        lines.push("Preview".to_owned());
        lines.push(format!(
            "Frame sequence: {}",
            display_optional(self.preview_sequence)
        ));
        lines.push(format!("FPS: {}", display_optional(self.preview_fps)));
        lines.push(format!(
            "Accumulation ms: {}",
            display_optional(self.preview_accumulation_ms)
        ));
        lines.push(format!("Paused: {}", self.preview_paused));
        lines.push(format!(
            "Skipped batches: {}",
            display_optional(self.preview_skipped_batches)
        ));
        lines.push(format!(
            "Processing ms: {}",
            display_optional(self.preview_processing_ms)
        ));
        lines.push("Visualization".to_owned());
        lines.push(format!(
            "Sampled events: {}",
            display_optional(self.visualization_sampled_events)
        ));
        lines.push(format!(
            "Skipped batches: {}",
            display_optional(self.visualization_skipped_batches)
        ));
        lines.push(format!(
            "Queue bytes: {}",
            display_optional(self.visualization_queue_bytes)
        ));
        lines.push(format!(
            "Error: {}",
            self.visualization_error.as_deref().unwrap_or("None")
        ));
        lines.push("Piezo".to_owned());
        lines.push(format!(
            "Phase: {}",
            self.piezo_phase.map_or("Unavailable", PiezoPhase::label)
        ));
        lines.push(format!(
            "Port: {}",
            self.piezo_port.as_deref().unwrap_or("Unavailable")
        ));
        lines.push(format!(
            "Samples received: {}",
            display_optional(self.piezo_samples_received)
        ));
        lines.join("\n")
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShellSnapshot {
    pub revision: u64,
    pub session: SessionSnapshot,
    pub replay: ReplaySnapshot,
    pub diagnostics: Option<DiagnosticsSnapshot>,
    pub status_message: Option<String>,
    pub session_error: Option<SessionNotice>,
    pub recording_context_summary: Option<String>,
    pub suggested_recording_name: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CommandStateSnapshot {
    pub revision: u64,
    pub recording_phase: Option<RecordingPhase>,
    pub recording_path: Option<PathBuf>,
    pub recording_pending: bool,
    pub recording_retryable: bool,
    pub recording_message: Option<String>,
    pub preview_paused: Option<bool>,
    pub preview_pending: bool,
    pub rerun_phase: RerunPhase,
    pub rerun_pending: bool,
    pub preparation: RecordingPreparationState,
    pub calibration: CalibrationState,
    pub problem: Option<CommandProblem>,
    pub status_message: Option<String>,
}

impl Default for CommandStateSnapshot {
    fn default() -> Self {
        Self {
            revision: 0,
            recording_phase: None,
            recording_path: None,
            recording_pending: false,
            recording_retryable: true,
            recording_message: None,
            preview_paused: None,
            preview_pending: false,
            rerun_phase: RerunPhase::Unavailable,
            rerun_pending: false,
            preparation: RecordingPreparationState::Idle,
            calibration: CalibrationState::Idle,
            problem: None,
            status_message: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ShellPreferences {
    pub output_dir: PathBuf,
    pub fit_to_window: bool,
    pub developer_mode: bool,
    pub darken_bench_displays: bool,
    pub voice_commands: bool,
    pub auto_setup_bench: bool,
    pub auto_setup_camera_connect: bool,
    pub auto_setup_hot_pixel_calibration: bool,
    pub auto_setup_wavegen: bool,
    pub auto_setup_scope: bool,
    pub needle_scope_channel: ScopeChannel,
}

impl Default for ShellPreferences {
    fn default() -> Self {
        let home = match std::env::var_os("HOME") {
            Some(home) => PathBuf::from(home),
            None => PathBuf::from("."),
        };
        Self {
            output_dir: home.join("Movies/Prophesee Capture"),
            fit_to_window: true,
            developer_mode: false,
            darken_bench_displays: false,
            voice_commands: true,
            auto_setup_bench: false,
            auto_setup_camera_connect: true,
            auto_setup_hot_pixel_calibration: false,
            auto_setup_wavegen: true,
            auto_setup_scope: true,
            needle_scope_channel: ScopeChannel::Four,
        }
    }
}

impl ShellPreferences {
    pub fn output_folder_name(&self) -> String {
        self.output_dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.output_dir.display().to_string())
    }
}

pub struct ShellState {
    pub status_line: String,
    pub source_mode: CaptureSourceMode,
    pub pending_launch: Option<PendingLaunch>,
    pub session: CaptureSessionState,
    pub session_generation: u64,
    pub recording: RecordingState,
    pub preparation: RecordingPreparationState,
    pub calibration: CalibrationState,
    pub preview: PreviewState,
    pub preview_pending: bool,
    pub rerun_phase: RerunPhase,
    pub rerun_pending: bool,
    pub replay: ReplayUiState,
    pub palette: PaletteState,
    pub rename: InlineRecordingRename,
    pub preferences: ShellPreferences,
    pub hardware: HardwareSnapshot,
    pub notifications: NotificationFeed,
    pub dismissals: NotificationDismissals,
    pub centre_view: CentreView,
    pub centre_panes: CentrePaneLayout,
    pub centre_drag: CentrePaneDragState,
    pub focus_view: bool,
    pub layout: ShellLayoutState,
    pub left_tab: LeftRailTab,
    pub telemetry_details_expanded: bool,
    pub session_details_expanded: bool,
    pub error_details_expanded: bool,
    pub diagnostics: Option<DiagnosticsSnapshot>,
    pub session_error: Option<SessionNotice>,
    pub recording_context_summary: String,
    pub suggested_recording_name: String,
    pub pending_recording_path: Option<PathBuf>,
    pub shaker_amplifier_power: ShakerAmplifierPower,
    pub needle_calibration_saved: bool,
    pub painted_preview: Option<PaintedPreviewFrame>,
    pub close: CloseState,
    pub snapshot_revision: u64,
    pub command_revision: u64,
    snapshot_initialized: bool,
    command_initialized: bool,
    last_snapshot_status: Option<String>,
    commands: Vec<ShellCommand>,
}

impl Default for ShellState {
    fn default() -> Self {
        Self {
            status_line: String::new(),
            source_mode: CaptureSourceMode::Selection(CaptureSource::Camera),
            pending_launch: None,
            session: CaptureSessionState::Idle,
            session_generation: 0,
            recording: RecordingState::default(),
            preparation: RecordingPreparationState::Idle,
            calibration: CalibrationState::Idle,
            preview: PreviewState::Unavailable,
            preview_pending: false,
            rerun_phase: RerunPhase::Unavailable,
            rerun_pending: false,
            replay: ReplayUiState::default(),
            palette: PaletteState::default(),
            rename: InlineRecordingRename::default(),
            preferences: ShellPreferences::default(),
            hardware: HardwareSnapshot::default(),
            notifications: NotificationFeed::default(),
            dismissals: NotificationDismissals::default(),
            centre_view: CentreView::Events,
            centre_panes: CentrePaneLayout::default(),
            centre_drag: CentrePaneDragState::default(),
            focus_view: false,
            layout: ShellLayoutState::default(),
            left_tab: LeftRailTab::Source,
            telemetry_details_expanded: false,
            session_details_expanded: false,
            error_details_expanded: false,
            diagnostics: None,
            session_error: None,
            recording_context_summary: "Next recording: bench capture.".to_owned(),
            suggested_recording_name: "recording.mcap".to_owned(),
            pending_recording_path: None,
            shaker_amplifier_power: ShakerAmplifierPower::Off,
            needle_calibration_saved: false,
            painted_preview: None,
            close: CloseState::Open,
            snapshot_revision: 0,
            command_revision: 0,
            snapshot_initialized: false,
            command_initialized: false,
            last_snapshot_status: None,
            commands: Vec::new(),
        }
    }
}

impl ShellState {
    pub fn set_status(&mut self, message: impl Into<String>) {
        self.status_line = message.into();
    }

    pub fn push_command(&mut self, command: ShellCommand) {
        self.commands.push(command);
    }

    pub fn take_commands(&mut self) -> Vec<ShellCommand> {
        std::mem::take(&mut self.commands)
    }

    pub fn queued_command_count(&self) -> usize {
        self.commands.len()
    }

    pub fn take_pending_launch(&mut self) -> Option<PendingLaunch> {
        self.pending_launch.take()
    }

    pub fn selected_source(&self) -> CaptureSource {
        self.source_mode.selected_source()
    }

    pub fn session_source(&self) -> CaptureSource {
        self.source_mode.session_source()
    }

    pub fn action_source(&self) -> CaptureSource {
        self.source_mode.action_source(self.session.is_active())
    }

    pub fn phase_label(&self) -> &'static str {
        self.session.phase_label(self.source_mode.session_source())
    }

    pub fn is_replay_context(&self) -> bool {
        self.source_mode.is_replay_related()
    }

    pub fn is_replay_related(&self) -> bool {
        self.source_mode.is_replay_related()
    }

    pub fn is_replay_session(&self) -> bool {
        self.source_mode.session_source() == CaptureSource::Replay
    }

    pub fn recording_active(&self) -> bool {
        self.recording.is_live() || self.recording.is_recording()
    }

    pub fn preparation_active(&self) -> bool {
        self.preparation.is_active()
    }

    pub fn calibration_active(&self) -> bool {
        self.calibration.is_active()
    }

    pub fn recording_busy(&self) -> bool {
        self.recording_active() || self.preparation_active() || self.calibration_active()
    }

    pub fn camera_running(&self) -> bool {
        self.session.is_running() && self.session.source() == Some(CaptureSource::Camera)
    }

    pub fn recording_can_start(&self) -> bool {
        self.session.is_running()
            && self.session.source() != Some(CaptureSource::Replay)
            && !self.close.blocks_actions()
            && !self.recording.pending
            && !self.preparation_active()
            && !self.calibration_active()
            && match self.recording.phase {
                Some(RecordingPhase::Idle | RecordingPhase::Completed) => true,
                Some(RecordingPhase::Failed) => self.recording.retryable,
                Some(
                    RecordingPhase::Starting | RecordingPhase::Recording | RecordingPhase::Flushing,
                )
                | None => false,
            }
    }

    pub fn recording_can_stop(&self) -> bool {
        self.session.is_running()
            && !self.close.blocks_actions()
            && !self.recording.pending
            && self.recording.phase == Some(RecordingPhase::Recording)
    }

    pub fn preview_action_available(&self) -> bool {
        self.session.is_running()
            && !self.preview_pending
            && matches!(self.preview, PreviewState::Running | PreviewState::Paused)
    }

    pub fn preview_label(&self) -> &'static str {
        if self.preview_pending {
            return match self.preview {
                PreviewState::Running => "Pausing Preview…",
                PreviewState::Paused => "Resuming Preview…",
                PreviewState::Unavailable => "Updating Preview…",
            };
        }
        match self.preview {
            PreviewState::Running => "Pause Preview",
            PreviewState::Paused => "Resume Preview",
            PreviewState::Unavailable => "Preview Unavailable",
        }
    }

    pub fn rerun_label(&self) -> &'static str {
        self.rerun_phase.label(self.rerun_pending)
    }

    pub fn rerun_available(&self) -> bool {
        !self.close.blocks_actions()
            && !self.preparation_active()
            && !self.calibration_active()
            && self.camera_running()
            && !self.rerun_pending
            && self.rerun_phase.actionable()
    }

    pub fn primary_action(&self) -> PrimaryAction {
        let source = self.action_source();
        if source == CaptureSource::Replay {
            match self.session.phase() {
                SessionPhase::Starting | SessionPhase::Running => PrimaryAction::StopReplay,
                SessionPhase::Stopping => PrimaryAction::StoppingReplay,
                SessionPhase::Idle | SessionPhase::Completed if self.replay.is_loaded() => {
                    PrimaryAction::ReplayRecording
                }
                SessionPhase::Idle | SessionPhase::Completed | SessionPhase::Failed => {
                    PrimaryAction::OpenRecording
                }
            }
        } else {
            match self.session.phase() {
                SessionPhase::Starting | SessionPhase::Running => PrimaryAction::StopPreview,
                SessionPhase::Stopping => PrimaryAction::StoppingPreview,
                SessionPhase::Idle | SessionPhase::Completed | SessionPhase::Failed => {
                    if source == CaptureSource::Camera {
                        PrimaryAction::StartCamera
                    } else {
                        PrimaryAction::StartSynthetic
                    }
                }
            }
        }
    }

    pub fn primary_label(&self) -> &'static str {
        self.primary_action().label()
    }

    pub fn primary_enabled(&self) -> bool {
        if self.close.blocks_actions() {
            return false;
        }
        !matches!(
            self.primary_action(),
            PrimaryAction::StoppingPreview | PrimaryAction::StoppingReplay
        )
    }

    pub fn primary_blocked_reason(&self) -> Option<&'static str> {
        if self.close.blocks_actions() {
            return Some("Capture is closing.");
        }
        match self.primary_action() {
            PrimaryAction::StoppingPreview => Some("Wait for the preview to stop."),
            PrimaryAction::StoppingReplay => Some("Wait for the replay to stop."),
            _ => None,
        }
    }

    pub fn activate_primary(&mut self) {
        match self.primary_action() {
            PrimaryAction::StartCamera => {
                self.request_start_session(CaptureSource::Camera);
            }
            PrimaryAction::StartSynthetic => {
                self.request_start_session(CaptureSource::Synthetic);
            }
            PrimaryAction::StopPreview | PrimaryAction::StopReplay => {
                self.request_stop_session();
            }
            PrimaryAction::StoppingPreview | PrimaryAction::StoppingReplay => {}
            PrimaryAction::OpenRecording => self.request_open_recording(),
            PrimaryAction::ReplayRecording => self.request_replay_from_start(),
        }
    }

    pub fn camera_connection_state(&self) -> CameraConnectionState {
        if self.session.source() != Some(CaptureSource::Camera) {
            return CameraConnectionState::Disconnected;
        }
        match self.session.phase() {
            SessionPhase::Starting => CameraConnectionState::Connecting,
            SessionPhase::Running if self.session.camera_ready() => {
                CameraConnectionState::Connected
            }
            SessionPhase::Running => CameraConnectionState::Connecting,
            SessionPhase::Stopping => CameraConnectionState::Disconnecting,
            SessionPhase::Failed => {
                if self
                    .session_error
                    .as_ref()
                    .is_some_and(|notice| notice.camera_unavailable)
                {
                    CameraConnectionState::Disconnected
                } else {
                    CameraConnectionState::Failed
                }
            }
            SessionPhase::Idle | SessionPhase::Completed => CameraConnectionState::Disconnected,
        }
    }

    pub fn apparatus_statuses(&self) -> [ApparatusStatus; 4] {
        let connection = self.camera_connection_state();
        let session_error = self.session_error.as_ref().map(|notice| {
            if notice.message.trim().is_empty() {
                notice.title.clone()
            } else {
                notice.message.clone()
            }
        });
        let context = ApparatusContext {
            connection,
            camera_hardware: self.hardware.camera_hardware,
            camera_label: &self.hardware.camera_label,
            camera_detail: &self.hardware.camera_detail,
            preview_paused: self.preview.is_paused(),
            session_error: session_error.as_deref(),
            session_failed_camera: self.session.phase() == SessionPhase::Failed
                && self.session.source() == Some(CaptureSource::Camera),
            hardware: &self.hardware,
        };
        super::notifications::apparatus_statuses(&context)
    }

    pub fn palette_context(&self) -> PaletteContext {
        PaletteContext {
            bench_darkening: self.preferences.darken_bench_displays,
            auto_setup_bench: self.preferences.auto_setup_bench,
            recording: CommandRecordingState::resolve(
                self.preparation_active(),
                self.recording_active(),
            ),
        }
    }

    pub fn palette_entries(&self) -> Vec<PaletteEntry> {
        palette_entries(&self.palette.query, self.palette_context())
    }

    pub fn activate_palette_action(&mut self, action: PaletteAction) {
        match action {
            PaletteAction::OpenSettingsGroup(group) => {
                self.open_settings(Some(group));
            }
            PaletteAction::ToggleBenchDisplays => {
                self.toggle_bench_displays();
            }
            PaletteAction::ToggleAutoSetupBench => {
                self.toggle_bench_section(BenchSectionToggle::MasterAutoSetup);
            }
            PaletteAction::ToggleRecording => {
                if self.preparation_active() {
                    self.cancel_recording_preparation();
                } else if self.recording_can_stop() {
                    self.request_stop_recording();
                } else {
                    self.request_start_recording();
                }
            }
            PaletteAction::TogglePreview => {
                self.request_toggle_preview();
            }
            PaletteAction::SetCentreView(view) => {
                self.set_centre_view(view);
            }
            PaletteAction::OpenCameraControls => {
                self.request_open_camera_controls();
            }
            PaletteAction::FitPreview => {
                self.fit_preview();
            }
            PaletteAction::ToggleRerun => {
                self.request_toggle_rerun();
            }
        }
        self.palette.close();
    }

    pub fn active_centre_panes(&self) -> CentrePaneList {
        self.centre_panes.panes(self.centre_view)
    }

    pub fn set_centre_view(&mut self, view: CentreView) {
        if view == CentreView::Split {
            let fallback = CentrePaneKind::from_centre_view(self.centre_view)
                .unwrap_or(CentrePaneKind::Events);
            self.centre_panes.ensure_split_has_two(fallback);
        }
        self.centre_view = view;
    }

    pub fn cycle_centre_view(&mut self) {
        let next = self.centre_view.toggled();
        self.set_centre_view(next);
    }

    pub fn add_centre_pane(&mut self, kind: CentrePaneKind) {
        self.centre_drag.clear();
        if self.centre_view == CentreView::Split {
            self.centre_panes.add(kind);
            return;
        }
        match CentrePaneKind::from_centre_view(self.centre_view) {
            None => {
                self.centre_panes = CentrePaneLayout::default();
                self.centre_view = CentreView::Split;
            }
            Some(current) if current != kind => {
                self.centre_panes.set_split_pair(current, kind);
                self.centre_view = CentreView::Split;
            }
            Some(_) => {}
        }
    }

    pub fn remove_centre_pane(&mut self, kind: CentrePaneKind) {
        self.centre_drag.clear();
        if self.centre_view != CentreView::Split {
            return;
        }
        let remaining = self.centre_panes.remove(kind);
        if remaining == 1 {
            let only = self
                .centre_panes
                .split_slice()
                .first()
                .copied()
                .unwrap_or(CentrePaneKind::Events);
            self.centre_view = only.centre_view();
        } else if remaining == 0 {
            self.centre_panes = CentrePaneLayout::default();
            self.centre_view = CentreView::Events;
        }
    }

    pub fn place_centre_pane_on_slot(&mut self, kind: CentrePaneKind, slot_index: usize) {
        if self.centre_view == CentreView::Split {
            self.centre_panes.place_at(kind, slot_index);
        } else {
            self.add_centre_pane(kind);
        }
    }

    pub fn begin_centre_pane_drag(&mut self, kind: CentrePaneKind) {
        if self.centre_view != CentreView::Split {
            return;
        }
        let Some(index) = self
            .centre_panes
            .split_slice()
            .iter()
            .position(|item| *item == kind)
        else {
            return;
        };
        self.centre_drag.begin(kind, index);
    }

    pub fn drag_centre_pane_by(&mut self, delta_x: f32, rem_size: f32) {
        let count = self.centre_panes.split_slice().len();
        self.centre_drag
            .advance_by(delta_x, rem_size, TAB_DRAG_STRIDE_REM, count);
    }

    pub fn hover_centre_pane_slot(&mut self, kind: CentrePaneKind) {
        if !self.centre_drag.is_dragging() {
            return;
        }
        if let Some(index) = self
            .centre_panes
            .split_slice()
            .iter()
            .position(|item| *item == kind)
        {
            self.centre_drag.set_target(index);
        }
    }

    pub fn drop_centre_pane(&mut self) -> bool {
        let Some(kind) = self.centre_drag.pane() else {
            self.centre_drag.clear();
            return false;
        };
        let Some(target) = self.centre_drag.target_slot() else {
            self.centre_drag.clear();
            return false;
        };
        let changed = self
            .centre_panes
            .split_slice()
            .iter()
            .position(|item| *item == kind)
            .is_some_and(|current| current != target);
        if changed {
            self.centre_panes.move_to(kind, target);
        }
        self.centre_drag.clear();
        changed
    }

    pub fn cancel_centre_pane_drag(&mut self) {
        self.centre_drag.clear();
    }

    pub fn centre_drag_active(&self) -> bool {
        self.centre_drag.is_dragging()
    }

    pub fn enter_focus_view(&mut self) {
        self.focus_view = true;
    }

    pub fn exit_focus_view(&mut self) {
        self.focus_view = false;
    }

    pub fn toggle_focus_view(&mut self) {
        self.focus_view = !self.focus_view;
    }

    pub fn select_left_tab(&mut self, tab: LeftRailTab) {
        self.left_tab = tab;
    }

    pub fn dismiss_notification(&mut self, kind: NotificationKind) {
        self.dismissals.dismiss(kind);
        self.error_details_expanded = false;
    }

    pub fn toggle_telemetry_details(&mut self) {
        self.telemetry_details_expanded = !self.telemetry_details_expanded;
    }

    pub fn toggle_session_details(&mut self) {
        self.session_details_expanded = !self.session_details_expanded;
    }

    pub fn toggle_error_details(&mut self) {
        self.error_details_expanded = !self.error_details_expanded;
    }

    pub fn clear_optional_hardware_dismissals(&mut self) {
        self.dismissals.clear_optional_hardware();
    }

    pub fn visible_alerts(&self) -> Vec<AlertEntry> {
        let mut entries = Vec::new();
        let session_notice = self.session_error.clone().or_else(|| {
            (self.session.phase() == SessionPhase::Failed).then(|| {
                let message = self
                    .session
                    .message()
                    .unwrap_or("Session failed.")
                    .to_owned();
                SessionNotice::from_message(message)
            })
        });
        if let Some(notice) = session_notice.as_ref() {
            let mut actions = Vec::new();
            if notice.can_retry {
                actions.push(AlertAction::RetryCamera);
            }
            entries.push(AlertEntry::new(
                NotificationKind::SessionError,
                notice.alert(),
                actions,
            ));
        }
        if let Some(message) = self.notifications.preview_failure.as_ref() {
            entries.push(AlertEntry::new(
                NotificationKind::PreviewFailure,
                AlertState::danger("Preview failed", ensure_sentence_period(message)),
                Vec::new(),
            ));
        }
        let bench_alert = self
            .notifications
            .bench_alert
            .clone()
            .or_else(|| bench_instrument_alert(&self.hardware));
        let piezo_alert = self.notifications.piezo_alert.clone().or_else(|| {
            if self.camera_running() {
                piezo_contact_alert(&self.hardware)
            } else {
                None
            }
        });
        let piezo_visible = piezo_alert.as_ref().is_some_and(|alert| {
            notification_is_visible(NotificationKind::PiezoContact, alert.tone)
        });
        let bench_visible = bench_alert.as_ref().is_some_and(|alert| {
            notification_is_visible(NotificationKind::BenchInstruments, alert.tone)
        });
        if let Some(problem) = self.notifications.command_problem.as_ref() {
            let mut actions = Vec::new();
            let lower = problem.message.to_ascii_lowercase();
            if !piezo_visible && lower.contains("piezo") {
                actions.push(AlertAction::ReconnectPiezo);
            }
            if !bench_visible
                && ["bench", "wavegen", "scope", "display", "usb"]
                    .iter()
                    .any(|term| lower.contains(term))
            {
                actions.push(AlertAction::RecheckBenchUsb);
                if self.hardware.targets.includes_wavegen() {
                    actions.push(AlertAction::ApplyWavegen);
                }
                if self.hardware.targets.includes_scope() {
                    actions.push(AlertAction::ApplyScope);
                }
            }
            entries.push(AlertEntry::new(
                NotificationKind::CommandProblem,
                command_problem_alert(problem),
                actions,
            ));
        }
        if let Some(alert) = self.preparation.alert() {
            entries.push(AlertEntry::new(
                NotificationKind::RecordingPreparation,
                alert,
                Vec::new(),
            ));
        }
        if let Some(alert) = self.calibration.alert() {
            entries.push(AlertEntry::new(
                NotificationKind::Calibration,
                alert,
                Vec::new(),
            ));
        }
        if let Some(alert) = bench_alert {
            let mut actions = Vec::new();
            if !self.hardware.targets.is_empty() {
                actions.push(AlertAction::RecheckBenchUsb);
                if self.hardware.targets.includes_wavegen() {
                    actions.push(AlertAction::ApplyWavegen);
                }
                if self.hardware.targets.includes_scope() {
                    actions.push(AlertAction::ApplyScope);
                }
            }
            entries.push(AlertEntry::new(
                NotificationKind::BenchInstruments,
                alert,
                actions,
            ));
        }
        if let Some(alert) = piezo_alert {
            entries.push(AlertEntry::new(
                NotificationKind::PiezoContact,
                alert,
                vec![AlertAction::ReconnectPiezo],
            ));
        }
        if let Some(warning) = self.notifications.settings_warning.as_ref() {
            entries.push(AlertEntry::new(
                NotificationKind::Settings,
                AlertState::warning("Settings need attention", ensure_sentence_period(warning)),
                vec![AlertAction::OpenSettings],
            ));
        }
        entries
            .into_iter()
            .filter(|entry| {
                notification_is_visible(entry.kind, entry.state.tone)
                    && !self.dismissals.is_dismissed(entry.kind)
            })
            .collect()
    }

    pub fn execute_alert_action(&mut self, action: AlertAction) {
        match action {
            AlertAction::ReconnectPiezo => {
                self.request_reconnect_piezo();
            }
            AlertAction::RecheckBenchUsb => {
                self.request_recheck_bench_usb();
            }
            AlertAction::ApplyWavegen => {
                self.request_apply_wavegen();
            }
            AlertAction::ApplyScope => {
                self.request_apply_scope();
            }
            AlertAction::RetryCamera => {
                self.error_details_expanded = false;
                self.session_details_expanded = false;
                self.request_start_session(CaptureSource::Camera);
            }
            AlertAction::OpenSettings => {
                self.open_settings(None);
            }
        }
    }

    pub fn toggle_bench_section(&mut self, section: BenchSectionToggle) {
        if let Err(error) = self.try_toggle_bench_section(section) {
            self.fail_action(error);
        }
    }

    fn try_toggle_bench_section(&mut self, section: BenchSectionToggle) -> Result<(), ShellError> {
        if self.close.blocks_actions() {
            return Err(ShellError::Closing);
        }
        let change = match section {
            BenchSectionToggle::MasterAutoSetup => {
                self.preferences.auto_setup_bench = !self.preferences.auto_setup_bench;
                SettingsUpdate {
                    auto_setup_bench: Some(self.preferences.auto_setup_bench),
                    ..SettingsUpdate::default()
                }
            }
            BenchSectionToggle::CameraConnect => {
                self.preferences.auto_setup_camera_connect =
                    !self.preferences.auto_setup_camera_connect;
                SettingsUpdate {
                    auto_setup_camera_connect: Some(self.preferences.auto_setup_camera_connect),
                    ..SettingsUpdate::default()
                }
            }
            BenchSectionToggle::HotPixelCalibration => {
                self.preferences.auto_setup_hot_pixel_calibration =
                    !self.preferences.auto_setup_hot_pixel_calibration;
                SettingsUpdate {
                    auto_setup_hot_pixel_calibration: Some(
                        self.preferences.auto_setup_hot_pixel_calibration,
                    ),
                    ..SettingsUpdate::default()
                }
            }
            BenchSectionToggle::Wavegen => {
                self.preferences.auto_setup_wavegen = !self.preferences.auto_setup_wavegen;
                SettingsUpdate {
                    auto_setup_wavegen: Some(self.preferences.auto_setup_wavegen),
                    ..SettingsUpdate::default()
                }
            }
            BenchSectionToggle::Scope => {
                self.preferences.auto_setup_scope = !self.preferences.auto_setup_scope;
                SettingsUpdate {
                    auto_setup_scope: Some(self.preferences.auto_setup_scope),
                    ..SettingsUpdate::default()
                }
            }
        };
        self.push_command(ShellCommand::SaveSettings { change });
        Ok(())
    }

    pub fn toggle_bench_displays(&mut self) {
        if let Err(error) = self.try_toggle_bench_displays() {
            self.fail_action(error);
        }
    }

    fn try_toggle_bench_displays(&mut self) -> Result<(), ShellError> {
        if self.close.blocks_actions() {
            return Err(ShellError::Closing);
        }
        self.preferences.darken_bench_displays = !self.preferences.darken_bench_displays;
        self.push_command(ShellCommand::SaveSettings {
            change: SettingsUpdate {
                darken_bench_displays: Some(self.preferences.darken_bench_displays),
                ..SettingsUpdate::default()
            },
        });
        Ok(())
    }

    pub fn toggle_voice_commands(&mut self) {
        if let Err(error) = self.try_toggle_voice_commands() {
            self.fail_action(error);
        }
    }

    fn try_toggle_voice_commands(&mut self) -> Result<(), ShellError> {
        if self.close.blocks_actions() {
            return Err(ShellError::Closing);
        }
        self.preferences.voice_commands = !self.preferences.voice_commands;
        self.push_command(ShellCommand::ToggleVoiceCommands {
            enabled: self.preferences.voice_commands,
        });
        Ok(())
    }

    pub fn fit_preview(&mut self) {
        if let Err(error) = self.try_fit_preview() {
            self.fail_action(error);
        }
    }

    fn try_fit_preview(&mut self) -> Result<(), ShellError> {
        if self.close.blocks_actions() {
            return Err(ShellError::Closing);
        }
        self.preferences.fit_to_window = true;
        self.push_command(ShellCommand::SaveSettings {
            change: SettingsUpdate {
                fit_to_window: Some(true),
                ..SettingsUpdate::default()
            },
        });
        self.push_command(ShellCommand::FitPreview);
        Ok(())
    }

    pub fn toggle_shaker_amplifier_power(&mut self) {
        self.shaker_amplifier_power = self.shaker_amplifier_power.toggled();
        self.set_status(match self.shaker_amplifier_power {
            ShakerAmplifierPower::On => {
                "Power amplifier marked ON. Confirm live needle travel and smooth motion before recording."
            }
            ShakerAmplifierPower::Off => {
                "Power amplifier marked OFF. The shaker needle receives no drive power."
            }
        });
    }

    pub fn select_scope_channel(&mut self, channel: ScopeChannel) {
        if self.close.blocks_actions() {
            self.fail_action(ShellError::Closing);
            return;
        }
        self.preferences.needle_scope_channel = channel;
        self.push_command(ShellCommand::SetNeedleScopeChannel { channel });
        self.set_status(format!("Scope channel {} selected.", channel.label()));
    }

    pub fn save_needle_calibration(&mut self) {
        if self.close.blocks_actions() {
            self.fail_action(ShellError::Closing);
            return;
        }
        self.needle_calibration_saved = true;
        self.push_command(ShellCommand::SaveNeedleCalibration);
        self.set_status("Saving needle calibration…");
    }

    pub fn clear_needle_calibration(&mut self) {
        if self.close.blocks_actions() {
            self.fail_action(ShellError::Closing);
            return;
        }
        self.needle_calibration_saved = false;
        self.push_command(ShellCommand::ClearNeedleCalibration);
        self.set_status("Clearing needle calibration…");
    }

    pub fn open_settings(&mut self, group: Option<SettingsGroup>) {
        if self.close.blocks_actions() {
            self.fail_action(ShellError::Closing);
            return;
        }
        self.push_command(ShellCommand::OpenSettings { group });
    }

    pub fn request_open_camera_controls(&mut self) {
        if self.close.blocks_actions() {
            self.fail_action(ShellError::Closing);
            return;
        }
        self.push_command(ShellCommand::OpenCameraControls);
    }

    pub fn request_open_recording_context(&mut self) {
        if self.close.blocks_actions() {
            self.fail_action(ShellError::Closing);
            return;
        }
        self.push_command(ShellCommand::OpenRecordingContext);
    }

    pub fn request_inspect_recording(&mut self) {
        if self.close.blocks_actions() {
            self.fail_action(ShellError::Closing);
            return;
        }
        self.push_command(ShellCommand::InspectRecording);
    }

    pub fn request_open_about(&mut self) {
        if self.close.blocks_actions() {
            self.fail_action(ShellError::Closing);
            return;
        }
        self.push_command(ShellCommand::OpenAbout);
    }

    pub fn request_choose_output_folder(&mut self) {
        if let Err(error) = self.try_choose_output_folder() {
            self.fail_action(error);
        }
    }

    fn try_choose_output_folder(&mut self) -> Result<(), ShellError> {
        if self.close.blocks_actions() {
            return Err(ShellError::Closing);
        }
        if self.session.is_active() {
            return Err(ShellError::SessionActiveChooseFolder);
        }
        self.push_command(ShellCommand::ChooseOutputFolder);
        self.set_status("Choose a folder for new recordings…");
        Ok(())
    }

    pub fn request_open_output_folder(&mut self) {
        if self.close.blocks_actions() {
            self.fail_action(ShellError::Closing);
            return;
        }
        self.push_command(ShellCommand::OpenOutputFolder);
    }

    pub fn request_open_recording(&mut self) {
        if let Err(error) = self.try_open_recording() {
            self.fail_action(error);
        }
    }

    fn try_open_recording(&mut self) -> Result<(), ShellError> {
        if self.close.blocks_actions() {
            return Err(ShellError::Closing);
        }
        if self.recording_active() {
            return Err(ShellError::RecordingActiveOpen);
        }
        self.replay.selection_generation = self.replay.selection_generation.wrapping_add(1);
        self.push_command(ShellCommand::OpenRecording);
        self.set_status("Opening recording…");
        Ok(())
    }

    pub fn open_recording_file(&mut self, path: PathBuf) {
        if let Err(error) = self.try_open_recording_file(path) {
            self.fail_action(error);
        }
    }

    fn try_open_recording_file(&mut self, path: PathBuf) -> Result<(), ShellError> {
        if self.close.blocks_actions() {
            return Err(ShellError::Closing);
        }
        if self.recording_active() {
            return Err(ShellError::RecordingActiveOpen);
        }
        self.replay.loaded_path = Some(path.clone());
        self.replay.completion = None;
        self.replay.completion_announced = false;
        self.source_mode.select(CaptureSource::Replay);
        self.pending_launch = Some(PendingLaunch::Replay(ReplayRequest { path: path.clone() }));
        self.push_command(ShellCommand::OpenRecordingFile { path });
        self.set_status("Opening the recording…");
        Ok(())
    }

    pub fn request_replay_from_start(&mut self) {
        if let Err(error) = self.try_replay_from_start() {
            self.fail_action(error);
        }
    }

    fn try_replay_from_start(&mut self) -> Result<(), ShellError> {
        if self.close.blocks_actions() {
            return Err(ShellError::Closing);
        }
        if self.session.is_active() {
            return Err(ShellError::CommandPending);
        }
        if !self.replay.is_loaded() {
            return Err(ShellError::NoLoadedRecording);
        }
        self.push_command(ShellCommand::ReplayFromStart);
        self.set_status("Replaying from Start…");
        Ok(())
    }

    pub fn toggle_replay_loop(&mut self) {
        if self.close.blocks_actions() {
            self.fail_action(ShellError::Closing);
            return;
        }
        if !self.replay.is_loaded() {
            self.fail_action(ShellError::NoLoadedRecording);
            return;
        }
        if matches!(
            self.session.phase(),
            SessionPhase::Failed | SessionPhase::Stopping
        ) {
            return;
        }
        self.replay.looping = !self.replay.looping;
        self.push_command(ShellCommand::ToggleReplayLoop);
    }

    pub fn request_start_session(&mut self, source: CaptureSource) {
        if let Err(error) = self.try_start_session(source) {
            self.fail_action(error);
        }
    }

    fn try_start_session(&mut self, source: CaptureSource) -> Result<(), ShellError> {
        if self.close.blocks_actions() {
            return Err(ShellError::Closing);
        }
        if self.recording_active() {
            return Err(ShellError::RecordingBusy {
                operation: "starting another session",
            });
        }
        if source == CaptureSource::Replay {
            self.try_open_recording()?;
            return Ok(());
        }
        if self.session.is_active() {
            return Err(ShellError::CommandPending);
        }
        self.push_command(ShellCommand::StartSession { source });
        self.set_status(match source {
            CaptureSource::Camera => "Starting camera preview…",
            CaptureSource::Synthetic => "Starting synthetic preview…",
            CaptureSource::Replay => "Opening recording…",
        });
        Ok(())
    }

    pub fn request_stop_session(&mut self) -> bool {
        if self.close.blocks_actions() {
            self.fail_action(ShellError::Closing);
            return false;
        }
        if !self.session.is_active() {
            return false;
        }
        self.push_command(ShellCommand::StopSession);
        self.set_status(if self.session_source() == CaptureSource::Replay {
            "Stopping replay…"
        } else {
            "Stopping preview…"
        });
        true
    }

    pub fn request_connect_camera(&mut self) {
        if let Err(error) = self.try_connect_camera() {
            self.fail_action(error);
        }
    }

    fn try_connect_camera(&mut self) -> Result<(), ShellError> {
        if self.close.blocks_actions() {
            return Err(ShellError::Closing);
        }
        if self.recording_active() {
            return Err(ShellError::RecordingActiveConnect);
        }
        self.clear_optional_hardware_dismissals();
        if self.session.is_active() {
            self.pending_launch = Some(PendingLaunch::ConnectCamera);
            self.set_status("Stopping the active session to connect the camera…");
        } else {
            self.set_status("Checking for camera…");
        }
        self.push_command(ShellCommand::ConnectCamera);
        Ok(())
    }

    pub fn select_source(&mut self, source: CaptureSource) {
        if let Err(error) = self.try_select_source(source) {
            self.fail_action(error);
        }
    }

    pub fn try_select_source(&mut self, source: CaptureSource) -> Result<(), ShellError> {
        if self.close.blocks_actions() {
            return Err(ShellError::Closing);
        }
        if self.recording_active() {
            return Err(ShellError::RecordingActive);
        }
        if self.source_mode.selected_source() == source {
            return Ok(());
        }
        let previous_session_source = self.source_mode.session_source();
        self.source_mode.select(source);
        if source != CaptureSource::Replay
            && self
                .rename
                .is_editing(RecordingRenameTarget::LoadedRecording)
        {
            self.rename.cancel();
        }
        self.replay.selection_generation = self.replay.selection_generation.wrapping_add(1);
        if self.session.is_active() && source != previous_session_source {
            if source == CaptureSource::Replay {
                self.set_status("Stopping the active session to choose a recording…");
            } else {
                self.pending_launch = Some(PendingLaunch::Source(source));
                self.set_status("Stopping the active session to switch sources…");
            }
        }
        self.push_command(ShellCommand::SwitchSource { source });
        Ok(())
    }

    pub fn request_start_recording(&mut self) -> bool {
        match self.try_start_recording() {
            Ok(()) => true,
            Err(error) => {
                self.fail_action(error);
                false
            }
        }
    }

    fn try_start_recording(&mut self) -> Result<(), ShellError> {
        if self.close.blocks_actions() {
            return Err(ShellError::Closing);
        }
        if self.preparation_active() {
            return Err(ShellError::PreparationActive);
        }
        if self.calibration_active() {
            return Err(ShellError::CalibrationActive);
        }
        if self.recording.pending {
            return Err(ShellError::CommandPending);
        }
        if self.session_source() == CaptureSource::Replay {
            return Err(ShellError::RecordingUnavailableInReplay);
        }
        if !self.session.is_running() {
            return Err(ShellError::PreviewNotRunning);
        }
        if self.recording.is_live() {
            return Err(ShellError::RecordingBusy {
                operation: "starting another recording",
            });
        }
        if !self.recording_can_start() {
            return Err(ShellError::RecordingBusy {
                operation: "starting a recording",
            });
        }
        self.push_command(ShellCommand::StartRecording {
            destination: self.pending_recording_path.clone(),
        });
        self.set_status("Starting recording…");
        Ok(())
    }

    pub fn request_stop_recording(&mut self) -> bool {
        match self.try_stop_recording() {
            Ok(()) => true,
            Err(error) => {
                self.fail_action(error);
                false
            }
        }
    }

    fn try_stop_recording(&mut self) -> Result<(), ShellError> {
        if self.close.blocks_actions() {
            return Err(ShellError::Closing);
        }
        if self.recording.pending {
            return Err(ShellError::CommandPending);
        }
        if self.recording.phase != Some(RecordingPhase::Recording) || !self.session.is_running() {
            return Err(ShellError::NoActiveRecording);
        }
        self.push_command(ShellCommand::StopRecording);
        self.set_status("Saving recording…");
        Ok(())
    }

    pub fn request_calibrate_and_record(&mut self) {
        if let Err(error) = self.try_calibrate_and_record() {
            self.fail_action(error);
        }
    }

    fn try_calibrate_and_record(&mut self) -> Result<(), ShellError> {
        if self.close.blocks_actions() {
            return Err(ShellError::Closing);
        }
        if self.preparation_active() {
            return Err(ShellError::PreparationActive);
        }
        if self.calibration_active() {
            return Err(ShellError::CalibrationActive);
        }
        if !self.camera_running() {
            return Err(ShellError::CameraPreviewNotRunning);
        }
        if self.recording.is_live() || self.recording.pending {
            return Err(ShellError::RecordingBusy {
                operation: "calibrating hot pixels",
            });
        }
        self.push_command(ShellCommand::CalibrateAndRecord);
        self.set_status("Measuring hot pixels…");
        Ok(())
    }

    pub fn cancel_calibration(&mut self) -> bool {
        if self.close.blocks_actions() {
            self.fail_action(ShellError::Closing);
            return false;
        }
        if !self.calibration_active() {
            self.set_status("No hot-pixel calibration is active.");
            return false;
        }
        self.push_command(ShellCommand::CancelCalibration);
        self.set_status("Cancelling calibration…");
        true
    }

    pub fn cancel_recording_preparation(&mut self) -> bool {
        if self.close.blocks_actions() {
            self.fail_action(ShellError::Closing);
            return false;
        }
        if !self.preparation_active() {
            self.set_status("No recording preparation is active.");
            return false;
        }
        self.push_command(ShellCommand::CancelRecordingPreparation);
        self.set_status("Cancelling recording preparation…");
        true
    }

    pub fn request_toggle_preview(&mut self) {
        if let Err(error) = self.try_toggle_preview() {
            self.fail_action(error);
        }
    }

    fn try_toggle_preview(&mut self) -> Result<(), ShellError> {
        if self.close.blocks_actions() {
            return Err(ShellError::Closing);
        }
        if self.preview_pending {
            return Err(ShellError::CommandPending);
        }
        match self.preview {
            PreviewState::Unavailable => Err(ShellError::PreviewUnavailable),
            PreviewState::Running => {
                self.push_command(ShellCommand::TogglePreview);
                self.set_status("Pausing camera preview…");
                Ok(())
            }
            PreviewState::Paused => {
                self.push_command(ShellCommand::TogglePreview);
                self.set_status("Resuming camera preview…");
                Ok(())
            }
        }
    }

    pub fn set_preview_paused(&mut self, paused: bool) {
        if let Err(error) = self.try_set_preview_paused(paused) {
            self.fail_action(error);
        }
    }

    fn try_set_preview_paused(&mut self, paused: bool) -> Result<(), ShellError> {
        if self.close.blocks_actions() {
            return Err(ShellError::Closing);
        }
        if self.preview_pending {
            return Err(ShellError::CommandPending);
        }
        if self.preview == PreviewState::Unavailable {
            return Err(ShellError::PreviewUnavailable);
        }
        if self.preview.is_paused() == paused {
            return Ok(());
        }
        self.push_command(ShellCommand::SetPreviewPaused { paused });
        self.set_status(if paused {
            "Pausing camera preview…"
        } else {
            "Resuming camera preview…"
        });
        Ok(())
    }

    pub fn request_reconnect_all(&mut self) {
        if let Err(error) = self.try_reconnect_all() {
            self.fail_action(error);
        }
    }

    fn try_reconnect_all(&mut self) -> Result<(), ShellError> {
        if self.close.blocks_actions() {
            return Err(ShellError::Closing);
        }
        if self.recording_busy() {
            return Err(ShellError::RecordingBusy {
                operation: "reconnecting hardware",
            });
        }
        self.clear_optional_hardware_dismissals();
        self.push_command(ShellCommand::ReconnectAll);
        self.set_status("Reconnecting camera, piezo, wavegen and scope…");
        Ok(())
    }

    pub fn request_reconnect_piezo(&mut self) {
        if let Err(error) = self.try_reconnect_piezo() {
            self.fail_action(error);
        }
    }

    fn try_reconnect_piezo(&mut self) -> Result<(), ShellError> {
        if self.close.blocks_actions() {
            return Err(ShellError::Closing);
        }
        if self.recording_busy() {
            return Err(ShellError::RecordingBusy {
                operation: "reconnecting the piezo",
            });
        }
        self.clear_optional_hardware_dismissals();
        self.push_command(ShellCommand::ReconnectPiezo);
        self.set_status("Looking for the piezo device on USB…");
        Ok(())
    }

    pub fn request_recheck_bench_usb(&mut self) {
        if let Err(error) = self.try_recheck_bench_usb() {
            self.fail_action(error);
        }
    }

    fn try_recheck_bench_usb(&mut self) -> Result<(), ShellError> {
        if self.close.blocks_actions() {
            return Err(ShellError::Closing);
        }
        if self.recording_busy() {
            return Err(ShellError::RecordingBusy {
                operation: "changing bench settings",
            });
        }
        self.clear_optional_hardware_dismissals();
        self.push_command(ShellCommand::RecheckBenchUsb);
        Ok(())
    }

    pub fn request_apply_wavegen(&mut self) {
        if let Err(error) = self.try_apply_bench(BenchTarget::Wavegen) {
            self.fail_action(error);
        }
    }

    pub fn request_apply_scope(&mut self) {
        if let Err(error) = self.try_apply_bench(BenchTarget::Scope) {
            self.fail_action(error);
        }
    }

    fn try_apply_bench(&mut self, target: BenchTarget) -> Result<(), ShellError> {
        if self.close.blocks_actions() {
            return Err(ShellError::Closing);
        }
        if self.recording_busy() {
            return Err(ShellError::RecordingBusy {
                operation: "changing bench settings",
            });
        }
        match target {
            BenchTarget::Wavegen => {
                self.push_command(ShellCommand::ApplyWavegenSettings);
                self.set_status("Applying waveform generator settings with output off…");
            }
            BenchTarget::Scope => {
                self.push_command(ShellCommand::ApplyScopeSettings);
                self.set_status("Applying oscilloscope settings…");
            }
        }
        Ok(())
    }

    pub fn activate_apparatus_status(&mut self, kind: super::notifications::ApparatusKind) {
        use super::notifications::ApparatusKind;
        if self.close.blocks_actions() {
            self.fail_action(ShellError::Closing);
            return;
        }
        match kind {
            ApparatusKind::Evk4Preview => {
                let connection = self.camera_connection_state();
                match connection {
                    CameraConnectionState::Connected => {
                        if !self.preview_pending {
                            self.request_toggle_preview();
                        }
                    }
                    CameraConnectionState::Connecting | CameraConnectionState::Disconnecting => {}
                    CameraConnectionState::Disconnected | CameraConnectionState::Failed => {
                        if self.recording_busy() {
                            self.set_status(
                                "Stop recording or calibration before starting the camera preview.",
                            );
                        } else {
                            self.request_connect_camera();
                        }
                    }
                }
            }
            ApparatusKind::PiezoContact => {
                if self.recording_busy() {
                    self.set_status("Stop recording or calibration before reconnecting the piezo.");
                } else if self.camera_running() {
                    self.request_reconnect_piezo();
                } else if !matches!(
                    self.session.phase(),
                    SessionPhase::Starting | SessionPhase::Stopping
                ) {
                    self.request_connect_camera();
                    self.set_status("Reconnecting EVK4 preview and piezo contact…");
                }
            }
            ApparatusKind::Wavegen => self.request_apply_wavegen(),
            ApparatusKind::Scope => self.request_apply_scope(),
        }
    }

    pub fn request_toggle_rerun(&mut self) {
        if let Err(error) = self.try_toggle_rerun() {
            self.fail_action(error);
        }
    }

    fn try_toggle_rerun(&mut self) -> Result<(), ShellError> {
        if self.close.blocks_actions() {
            return Err(ShellError::Closing);
        }
        if !self.rerun_available() {
            return Err(ShellError::RerunUnavailable);
        }
        self.push_command(ShellCommand::ToggleRerun);
        Ok(())
    }

    pub fn begin_next_recording_name(&mut self) {
        if self.close.blocks_actions() {
            self.fail_action(ShellError::Closing);
            return;
        }
        if self.recording.is_live() || self.recording.is_recording() || self.recording.pending {
            self.set_status("Stop Recording before choosing another name.");
            return;
        }
        let initial = self
            .pending_recording_path
            .as_deref()
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.suggested_recording_name.clone());
        self.rename
            .begin(RecordingRenameTarget::NextRecording, &initial);
    }

    pub fn begin_loaded_recording_rename(&mut self) {
        if self.close.blocks_actions() {
            self.fail_action(ShellError::Closing);
            return;
        }
        let Some(path) = self.replay.loaded_path.clone() else {
            self.fail_action(ShellError::NoLoadedRecording);
            return;
        };
        if matches!(
            self.session.phase(),
            SessionPhase::Starting | SessionPhase::Stopping
        ) {
            self.fail_action(ShellError::ReplayBusy);
            return;
        }
        let initial = display_file_name(&path);
        self.rename
            .begin(RecordingRenameTarget::LoadedRecording, &initial);
    }

    pub fn cancel_rename(&mut self) {
        self.rename.cancel();
    }

    pub fn clear_rename_error(&mut self) {
        self.rename.clear_error();
    }

    pub fn commit_rename(&mut self) {
        if let Err(error) = self.try_commit_rename() {
            self.rename.error = Some(error.to_string());
            self.set_status(error.to_string());
        }
    }

    pub fn try_commit_rename(&mut self) -> Result<(), ShellError> {
        let Some(target) = self.rename.target() else {
            return Ok(());
        };
        let typed = self.rename.edit.text.clone();
        match target {
            RecordingRenameTarget::LoadedRecording => {
                let current = self
                    .replay
                    .loaded_path
                    .clone()
                    .ok_or(ShellError::NoRecordingLoaded)?;
                let destination = resolve_rename_destination(&current, &typed)?;
                if destination == current {
                    self.rename.finish();
                    return Ok(());
                }
                self.push_command(ShellCommand::RenameRecording {
                    target,
                    destination,
                });
                self.set_status("Renaming recording…");
                Ok(())
            }
            RecordingRenameTarget::NextRecording => {
                let destination =
                    resolve_pending_destination(&self.preferences.output_dir, &typed)?;
                let name = destination
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| destination.display().to_string());
                self.pending_recording_path = Some(destination);
                self.rename.finish();
                self.set_status(format!("Next recording will be saved as {name}."));
                Ok(())
            }
        }
    }

    pub fn apply_rename_result(&mut self, result: RenameResult) -> bool {
        match result {
            RenameResult::Applied { destination } => {
                if !self
                    .rename
                    .is_editing(RecordingRenameTarget::LoadedRecording)
                {
                    return false;
                }
                self.rename.finish();
                self.replay.loaded_path = Some(destination.clone());
                self.replay.completion = None;
                let name = destination
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| destination.display().to_string());
                self.set_status(format!("Renamed recording to {name}."));
                true
            }
            RenameResult::Rejected { message } => {
                if self
                    .rename
                    .is_editing(RecordingRenameTarget::LoadedRecording)
                {
                    self.rename.set_error(message.clone());
                }
                self.set_status(message);
                true
            }
        }
    }

    pub fn request_close(&mut self, intent: CloseIntent) -> bool {
        if let Err(error) = self.try_request_close(intent) {
            self.fail_action(error);
            return false;
        }
        true
    }

    fn try_request_close(&mut self, intent: CloseIntent) -> Result<(), ShellError> {
        let can_start = match &self.close {
            CloseState::Open => true,
            CloseState::Failed {
                intent: failed_intent,
                ..
            } => *failed_intent == intent,
            CloseState::Closing(_) | CloseState::Closed => false,
        };
        if !can_start {
            return Err(ShellError::ClosingSession);
        }
        self.close = CloseState::Closing(intent);
        self.set_status(match intent {
            CloseIntent::Window => "Preparing to close…",
            CloseIntent::Application => "Quitting…",
        });
        self.push_command(ShellCommand::RequestClose { intent });
        Ok(())
    }

    pub fn apply_close_result(&mut self, result: CloseResult) -> bool {
        let current = self.close.clone();
        match (current, result) {
            (CloseState::Closed, _) => false,
            (state, CloseResult::Closed(intent)) => {
                if state.intent() != Some(intent) {
                    return false;
                }
                self.close = CloseState::Closed;
                self.set_status("Capture closed.");
                true
            }
            (state, CloseResult::Deferred { reason }) => {
                if !state.blocks_actions() {
                    return false;
                }
                self.set_status(reason);
                if let Some(intent) = state.intent() {
                    self.close = CloseState::Closing(intent);
                }
                true
            }
            (state, CloseResult::Rejected { reason }) => {
                if !state.blocks_actions() {
                    return false;
                }
                self.close = CloseState::Open;
                self.set_status(reason);
                true
            }
            (state, CloseResult::Cancelled) => {
                if !state.blocks_actions() {
                    return false;
                }
                self.close = CloseState::Open;
                self.set_status("Close cancelled.");
                true
            }
            (state, CloseResult::Failed { message }) => {
                let Some(intent) = state.intent() else {
                    return false;
                };
                self.set_status(message.clone());
                self.close = CloseState::Failed { intent, message };
                true
            }
        }
    }

    pub fn mark_painted_preview_frame(&mut self, frame: PaintedPreviewFrame) -> bool {
        if frame.sensor_width == 0 || frame.sensor_height == 0 {
            return false;
        }
        if self
            .painted_preview
            .is_some_and(|last| frame.sequence <= last.sequence)
        {
            return false;
        }
        self.painted_preview = Some(frame);
        true
    }

    pub fn sync_hardware(&mut self, hardware: HardwareSnapshot) -> bool {
        if self.hardware == hardware {
            return false;
        }
        self.hardware = hardware;
        true
    }

    pub fn sync_notifications(&mut self, feed: NotificationFeed) -> bool {
        if self.notifications == feed {
            return false;
        }
        self.notifications = feed;
        true
    }

    pub fn sync_command(&mut self, snapshot: CommandStateSnapshot) -> bool {
        self.sync_command_state(snapshot)
    }

    pub fn sync_command_state(&mut self, snapshot: CommandStateSnapshot) -> bool {
        if self.command_initialized {
            if snapshot.revision < self.command_revision {
                return false;
            }
            if snapshot.revision == self.command_revision {
                return false;
            }
        }
        let old_revision = self.command_revision;
        let mut changed = false;
        if self.recording.phase != snapshot.recording_phase {
            self.recording.phase = snapshot.recording_phase;
            changed = true;
        }
        if let Some(path) = snapshot.recording_path {
            if self.recording.path.as_ref() != Some(&path) {
                self.recording.path = Some(path);
                changed = true;
            }
        }
        if self.recording.pending != snapshot.recording_pending {
            self.recording.pending = snapshot.recording_pending;
            changed = true;
        }
        if self.recording.retryable != snapshot.recording_retryable {
            self.recording.retryable = snapshot.recording_retryable;
            changed = true;
        }
        if self.recording.message != snapshot.recording_message {
            self.recording.message = snapshot.recording_message;
            changed = true;
        }
        let next_preview = match snapshot.preview_paused {
            Some(true) => PreviewState::Paused,
            Some(false) => PreviewState::Running,
            None => PreviewState::Unavailable,
        };
        if self.preview != next_preview {
            self.preview = next_preview;
            changed = true;
        }
        if self.preview_pending != snapshot.preview_pending {
            self.preview_pending = snapshot.preview_pending;
            changed = true;
        }
        if self.rerun_phase != snapshot.rerun_phase {
            self.rerun_phase = snapshot.rerun_phase;
            changed = true;
        }
        if self.rerun_pending != snapshot.rerun_pending {
            self.rerun_pending = snapshot.rerun_pending;
            changed = true;
        }
        if self.preparation != snapshot.preparation {
            self.preparation = snapshot.preparation;
            changed = true;
        }
        if self.calibration != snapshot.calibration {
            self.calibration = snapshot.calibration;
            changed = true;
        }
        if self.notifications.command_problem != snapshot.problem {
            self.notifications.command_problem = snapshot.problem;
            changed = true;
        }
        if let Some(message) = snapshot.status_message
            && !message.is_empty()
            && self.status_line != message
        {
            self.status_line = message;
            changed = true;
        }
        self.command_revision = snapshot.revision;
        self.command_initialized = true;
        changed || self.command_revision != old_revision
    }

    pub fn sync_snapshot(&mut self, snapshot: ShellSnapshot) -> bool {
        if self.snapshot_initialized {
            if snapshot.revision < self.snapshot_revision {
                return false;
            }
            if snapshot.revision == self.snapshot_revision {
                return false;
            }
        }
        let old_revision = self.snapshot_revision;
        let session_changed = match self.apply_session_snapshot(&snapshot.session) {
            Ok(changed) => changed,
            Err(error) => {
                self.status_line = error.to_string();
                return false;
            }
        };
        let mut changed = session_changed;
        if self.apply_replay_snapshot(&snapshot.replay) {
            changed = true;
        }
        if let Some(diagnostics) = snapshot.diagnostics {
            if self.diagnostics.as_ref() != Some(&diagnostics) {
                self.diagnostics = Some(diagnostics);
                changed = true;
            }
        }
        if let Some(message) = snapshot.status_message.clone()
            && self.last_snapshot_status.as_deref() != Some(message.as_str())
        {
            if !message.is_empty() {
                self.status_line = message.clone();
                changed = true;
            }
            self.last_snapshot_status = Some(message);
        }
        if self.session_error != snapshot.session_error {
            self.session_error = snapshot.session_error;
            changed = true;
        }
        if let Some(summary) = snapshot.recording_context_summary
            && self.recording_context_summary != summary
        {
            self.recording_context_summary = summary;
            changed = true;
        }
        if let Some(name) = snapshot.suggested_recording_name
            && !name.is_empty()
            && self.suggested_recording_name != name
        {
            self.suggested_recording_name = name;
            changed = true;
        }
        self.snapshot_revision = snapshot.revision;
        self.snapshot_initialized = true;
        changed || self.snapshot_revision != old_revision
    }

    pub fn apply_session_snapshot(
        &mut self,
        snapshot: &SessionSnapshot,
    ) -> Result<bool, SessionTransitionError> {
        if snapshot.generation < self.session_generation {
            return Err(SessionTransitionError::StaleGeneration {
                current: self.session_generation,
                offered: snapshot.generation,
            });
        }
        let next = CaptureSessionState::from_snapshot(snapshot, self.source_mode.selected_source());
        if snapshot.generation == self.session_generation
            && self.session != next
            && !session_transition_allowed(self.session.phase(), next.phase())
        {
            return Err(SessionTransitionError::IllegalTransition {
                from: self.session.phase().label(),
                to: next.phase().label(),
            });
        }
        if self.session == next && snapshot.generation <= self.session_generation {
            return Ok(false);
        }
        let old = self.session.clone();
        let old_mode = self.source_mode.clone();
        let old_generation = self.session_generation;
        let new_generation = snapshot.generation > old_generation;
        self.session = next;
        if new_generation {
            self.session_generation = snapshot.generation;
        }
        if let Some(source) = self.session.source() {
            match self.session.phase() {
                SessionPhase::Starting
                    if old.phase() != SessionPhase::Starting || new_generation =>
                {
                    self.source_mode.begin_session(source);
                }
                SessionPhase::Running
                    if new_generation
                        || old.source() != Some(source)
                        || matches!(
                            old.phase(),
                            SessionPhase::Idle | SessionPhase::Completed | SessionPhase::Failed
                        ) =>
                {
                    self.source_mode.begin_session(source);
                }
                _ => {}
            }
        }
        if self.session.is_active() && !old.is_active() {
            self.pending_launch = None;
        }
        Ok(self.session != old || self.source_mode != old_mode)
    }

    fn apply_replay_snapshot(&mut self, snapshot: &ReplaySnapshot) -> bool {
        let mut changed = false;
        if self.replay.loaded_path != snapshot.loaded_path {
            self.replay.loaded_path = snapshot.loaded_path.clone();
            changed = true;
        }
        if self.replay.looping != snapshot.looping {
            self.replay.looping = snapshot.looping;
            changed = true;
        }
        if self.replay.completion != snapshot.completion {
            self.replay.completion = snapshot.completion;
            self.replay.completion_announced = false;
            changed = true;
        }
        if let Some(completion) = snapshot.completion
            && !self.replay.completion_announced
        {
            let announced = match &mut self.source_mode {
                CaptureSourceMode::Replay {
                    completion: notice, ..
                } => {
                    *notice = ReplayCompletionNotice::Announced;
                    true
                }
                CaptureSourceMode::Selection(_) | CaptureSourceMode::Live { .. } => false,
            };
            if announced {
                self.replay.completion_announced = true;
                if !self.close.blocks_actions() {
                    self.set_status(completion.status_text());
                }
                changed = true;
            }
        }
        changed
    }

    pub fn technical_diagnostics_text(&self) -> String {
        let source = Some(self.session_source());
        let phase = self.session.phase();
        match self.diagnostics.as_ref() {
            Some(diagnostics) => diagnostics.technical_text(source, phase, &self.hardware),
            None => {
                let mut lines = vec![
                    format!(
                        "Source: {}",
                        source.map(CaptureSource::label).unwrap_or("Unavailable")
                    ),
                    format!("Phase: {}", phase.label()),
                    "Diagnostics: Unavailable".to_owned(),
                ];
                lines.push("Bench instruments".to_owned());
                lines.extend(self.hardware.bench_diagnostics_lines());
                lines.join("\n")
            }
        }
    }

    pub fn session_guidance_text(&self) -> String {
        let mut parts = Vec::new();
        if !self.status_line.is_empty() {
            parts.push(self.status_line.clone());
        }
        if let Some(message) = self.session.message()
            && !message.trim().is_empty()
            && !parts.iter().any(|part| part.contains(message))
        {
            parts.push(message.to_owned());
        }
        if let Some(notice) = self.session_error.as_ref()
            && !notice.recovery.trim().is_empty()
            && !parts.iter().any(|part| part.contains(&notice.recovery))
        {
            parts.push(notice.recovery.clone());
        }
        if let Some(summary) = self.calibration.status_text()
            && !parts.iter().any(|part| part.contains(&summary))
        {
            parts.push(summary);
        }
        if let Some(summary) = self.preparation.status_text()
            && !parts.iter().any(|part| part.contains(&summary))
        {
            parts.push(summary);
        }
        if parts.is_empty() {
            self.phase_label().to_owned()
        } else {
            parts.join("\n")
        }
    }

    pub fn recording_file_name(&self) -> String {
        if let Some(path) = self
            .recording
            .path
            .as_deref()
            .or(self.pending_recording_path.as_deref())
        {
            if let Some(name) = path.file_name() {
                return name.to_string_lossy().into_owned();
            }
        }
        self.suggested_recording_name.clone()
    }

    pub fn recording_status_text(&self) -> String {
        self.recording.status_text()
    }

    pub fn bench_setup_status(&self) -> Option<String> {
        if !self.preferences.auto_setup_bench && self.hardware.targets.is_empty() {
            return None;
        }
        if self.hardware.targets.is_empty() {
            return Some("Bench instruments: wavegen off, scope off.".to_owned());
        }
        Some(format!(
            "Bench setup: wavegen {}, scope {}.",
            if self.hardware.targets.includes_wavegen() {
                super::notifications::instrument_setup_token(&self.hardware.wavegen_setup)
            } else {
                "off".to_owned()
            },
            if self.hardware.targets.includes_scope() {
                super::notifications::scope_setup_token(&self.hardware.scope_setup)
            } else {
                "off".to_owned()
            },
        ))
    }

    pub fn bench_displays_status(&self) -> Option<String> {
        if !self.hardware.darken_displays {
            return None;
        }
        Some(format!(
            "Bench displays: wavegen {}, scope {}.",
            super::notifications::bench_display_token(&self.hardware.wavegen_display),
            super::notifications::bench_display_token(&self.hardware.scope_display),
        ))
    }

    pub fn voice_listener_caption(&self) -> Option<&'static str> {
        self.preferences
            .voice_commands
            .then_some("Voice commands active when Hex is running.")
    }

    pub fn recording_file_size_bytes(&self) -> Option<u64> {
        self.diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.recording_bytes_written)
    }

    pub fn recording_file_size_label(&self) -> Option<String> {
        let bytes = self.recording_file_size_bytes()?;
        Some(format_binary_bytes(Some(bytes)))
    }

    fn fail_action(&mut self, error: ShellError) {
        self.set_status(error.to_string());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrimaryAction {
    StartCamera,
    StartSynthetic,
    StopPreview,
    StoppingPreview,
    OpenRecording,
    ReplayRecording,
    StopReplay,
    StoppingReplay,
}

impl PrimaryAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::StartCamera => "Start Camera Preview",
            Self::StartSynthetic => "Start Synthetic Preview",
            Self::StopPreview => "Stop Preview",
            Self::StoppingPreview => "Stopping Preview…",
            Self::OpenRecording => "Open Recording…",
            Self::ReplayRecording => "↺ Replay from Start",
            Self::StopReplay => "Stop Replay",
            Self::StoppingReplay => "Stopping Replay…",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BenchTarget {
    Wavegen,
    Scope,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rune_app::shell::centre::CentrePaneKind;
    use crate::rune_app::shell::notifications::BenchTargets;

    fn running_camera(generation: u64) -> SessionSnapshot {
        SessionSnapshot {
            generation,
            phase: SessionPhase::Running,
            source: Some(CaptureSource::Camera),
            camera_ready: true,
            message: String::new(),
            retryable: false,
        }
    }

    fn running_command(revision: u64) -> CommandStateSnapshot {
        CommandStateSnapshot {
            revision,
            recording_phase: Some(RecordingPhase::Idle),
            preview_paused: Some(false),
            rerun_phase: RerunPhase::Disabled,
            ..CommandStateSnapshot::default()
        }
    }

    #[test]
    fn source_mode_tracks_selection_live_and_replay_modes() -> Result<(), String> {
        let mut mode = CaptureSourceMode::selection(CaptureSource::Camera);
        if mode.selected_source() != CaptureSource::Camera
            || mode.session_source() != CaptureSource::Camera
        {
            return Err("default selection should be camera".into());
        }
        mode.select(CaptureSource::Synthetic);
        if mode.action_source(false) != CaptureSource::Synthetic {
            return Err("inactive action source should follow selection".into());
        }
        mode.begin_session(CaptureSource::Synthetic);
        if mode.action_source(true) != CaptureSource::Synthetic || mode.is_replay_related() {
            return Err("live mode should track the active source".into());
        }
        mode.select(CaptureSource::Replay);
        if mode.session_source() != CaptureSource::Synthetic
            || mode.action_source(true) != CaptureSource::Synthetic
            || !mode.is_replay_related()
        {
            return Err("live mode selection must not change the session source".into());
        }
        mode.begin_session(CaptureSource::Replay);
        if mode.session_source() != CaptureSource::Replay
            || mode.action_source(true) != CaptureSource::Replay
        {
            return Err("replay session mode was not entered".into());
        }
        mode.arm_replay_completion();
        if !matches!(
            mode,
            CaptureSourceMode::Replay {
                completion: ReplayCompletionNotice::Pending,
                ..
            }
        ) {
            return Err("replay completion notice was not armed".into());
        }
        Ok(())
    }

    #[test]
    fn session_sync_is_transactional_and_rejects_stale_generations() -> Result<(), String> {
        let mut shell = ShellState::default();
        let mut first = ShellSnapshot {
            revision: 1,
            ..ShellSnapshot::default()
        };
        first.session = SessionSnapshot {
            generation: 1,
            phase: SessionPhase::Starting,
            source: Some(CaptureSource::Camera),
            camera_ready: false,
            message: String::new(),
            retryable: false,
        };
        if !shell.sync_snapshot(first.clone()) {
            return Err("first snapshot should apply".into());
        }
        if shell.session.phase() != SessionPhase::Starting
            || !matches!(shell.source_mode, CaptureSourceMode::Live { .. })
        {
            return Err("starting session should enter live mode".into());
        }
        let mut running = first;
        running.revision = 2;
        running.session = running_camera(1);
        if !shell.sync_snapshot(running.clone()) {
            return Err("running snapshot should apply".into());
        }
        if !shell.camera_running() || shell.session_error.is_some() {
            return Err("camera running predicate failed".into());
        }
        let mut stale = running.clone();
        stale.revision = 3;
        stale.session = SessionSnapshot {
            generation: 0,
            phase: SessionPhase::Failed,
            source: Some(CaptureSource::Camera),
            camera_ready: false,
            message: "late failure".into(),
            retryable: true,
        };
        let stale_snapshot = stale.clone();
        if shell.sync_snapshot(stale_snapshot) {
            return Err("stale generation snapshot must be rejected".into());
        }
        if !matches!(
            shell.apply_session_snapshot(&stale.session),
            Err(SessionTransitionError::StaleGeneration {
                current: 1,
                offered: 0
            })
        ) {
            return Err("stale generation did not return a typed transition error".into());
        }
        if shell.session.phase() != SessionPhase::Running {
            return Err("rejected snapshot mutated the session".into());
        }
        let mut illegal = running;
        illegal.revision = 4;
        illegal.session = SessionSnapshot {
            generation: 1,
            phase: SessionPhase::Idle,
            source: Some(CaptureSource::Camera),
            camera_ready: false,
            message: String::new(),
            retryable: false,
        };
        if !matches!(
            shell.apply_session_snapshot(&illegal.session),
            Err(SessionTransitionError::IllegalTransition { .. })
        ) {
            return Err("illegal same-generation transition must return a typed error".into());
        }
        if shell.sync_snapshot(illegal) {
            return Err("illegal same-generation snapshot must be rejected".into());
        }
        if shell.session.phase() != SessionPhase::Running {
            return Err("illegal transition mutated the session".into());
        }
        Ok(())
    }

    #[test]
    fn recording_commands_validate_lifecycle_and_stay_in_the_outbox() -> Result<(), String> {
        let mut shell = ShellState::default();
        if shell.try_start_recording().is_ok() {
            return Err("recording must fail before preview starts".into());
        }
        if !matches!(
            shell.try_start_recording(),
            Err(ShellError::PreviewNotRunning)
        ) {
            return Err("missing preview error was not typed".into());
        }
        let mut snapshot = ShellSnapshot {
            revision: 1,
            ..ShellSnapshot::default()
        };
        snapshot.session = running_camera(1);
        if !shell.sync_snapshot(snapshot) {
            return Err("running snapshot should apply".into());
        }
        if !shell.sync_command_state(running_command(1)) {
            return Err("command snapshot should apply".into());
        }
        if !shell.recording_can_start() {
            return Err("running idle command state should allow recording".into());
        }
        if !shell.request_start_recording() {
            return Err("start recording should queue".into());
        }
        if shell.recording.phase != Some(RecordingPhase::Idle) {
            return Err("command must not commit recording phase before worker confirms".into());
        }
        let commands = shell.take_commands();
        if !matches!(
            commands.as_slice(),
            [ShellCommand::StartRecording { destination: None }]
        ) {
            return Err(format!("unexpected command outbox {commands:?}"));
        }
        let mut recording_state = running_command(2);
        recording_state.recording_phase = Some(RecordingPhase::Recording);
        recording_state.recording_path = Some(PathBuf::from("/captures/trial.mcap"));
        if !shell.sync_command_state(recording_state) {
            return Err("recording state should apply".into());
        }
        if !shell.recording_can_stop() || shell.recording_can_start() {
            return Err("recording stop/start predicates disagree with phase".into());
        }
        if !shell.request_stop_recording() {
            return Err("stop recording should queue".into());
        }
        if !matches!(
            shell.take_commands().as_slice(),
            [ShellCommand::StopRecording]
        ) {
            return Err("stop recording command was not queued".into());
        }
        let mut replay_snapshot = ShellSnapshot {
            revision: 2,
            ..ShellSnapshot::default()
        };
        replay_snapshot.session = SessionSnapshot {
            generation: 2,
            phase: SessionPhase::Running,
            source: Some(CaptureSource::Replay),
            camera_ready: false,
            message: String::new(),
            retryable: false,
        };
        if !shell.sync_snapshot(replay_snapshot) {
            return Err("replay snapshot should apply".into());
        }
        if !matches!(
            shell.try_start_recording(),
            Err(ShellError::RecordingUnavailableInReplay)
        ) {
            return Err("replay must reject recording with a typed error".into());
        }
        Ok(())
    }

    #[test]
    fn preparation_busy_and_close_states_reject_actions() -> Result<(), String> {
        let mut shell = ShellState::default();
        let mut snapshot = ShellSnapshot {
            revision: 1,
            ..ShellSnapshot::default()
        };
        snapshot.session = running_camera(1);
        if !shell.sync_snapshot(snapshot) {
            return Err("running snapshot should apply".into());
        }
        let mut command = running_command(1);
        command.recording_phase = Some(RecordingPhase::Idle);
        command.calibration = CalibrationState::Baseline;
        if !shell.sync_command_state(command) {
            return Err("command snapshot should apply".into());
        }
        if shell.recording_can_start() {
            return Err("calibration should prevent recording start".into());
        }
        if !matches!(
            shell.try_calibrate_and_record(),
            Err(ShellError::CalibrationActive)
        ) {
            return Err("calibration active error was not typed".into());
        }
        if !shell.cancel_calibration() {
            return Err("active calibration should be cancellable".into());
        }
        if !matches!(
            shell.take_commands().as_slice(),
            [ShellCommand::CancelCalibration]
        ) {
            return Err("cancel calibration command missing".into());
        }
        let mut busy = running_command(2);
        busy.preparation = RecordingPreparationState::Active {
            stage: PreparationStage::DarkeningDisplays,
            destination: PathBuf::from("/captures/trial.mcap"),
            preset_summary: "wavegen 1 Vpp".into(),
        };
        if !shell.sync_command_state(busy) {
            return Err("preparation snapshot should apply".into());
        }
        if !matches!(
            shell.try_start_recording(),
            Err(ShellError::PreparationActive)
        ) {
            return Err("preparation active error was not typed".into());
        }
        if !shell.cancel_recording_preparation() {
            return Err("active preparation should be cancellable".into());
        }
        shell.take_commands();
        if !shell.request_close(CloseIntent::Window) {
            return Err("close should start".into());
        }
        if !shell.close.blocks_actions() || shell.request_close(CloseIntent::Window) {
            return Err("closing should block re-entry".into());
        }
        if !shell.apply_close_result(CloseResult::Rejected {
            reason: "Recording must finish first.".into(),
        }) {
            return Err("rejection should apply".into());
        }
        if shell.close.blocks_actions() {
            return Err("rejected close should restore actions".into());
        }
        if !shell.request_close(CloseIntent::Application) {
            return Err("quit should start".into());
        }
        if !shell.apply_close_result(CloseResult::Closed(CloseIntent::Application)) {
            return Err("closed result should apply".into());
        }
        if !shell.close_state_blocks_for_test() {
            return Err("closed state should block actions".into());
        }
        Ok(())
    }

    #[test]
    fn centre_pane_operations_and_drag_reorder_are_typed() {
        let mut shell = ShellState::default();
        shell.add_centre_pane(CentrePaneKind::Contact);
        assert_eq!(shell.centre_view, CentreView::Split);
        assert_eq!(
            shell.centre_panes.split_slice(),
            [CentrePaneKind::Events, CentrePaneKind::Contact]
        );
        shell.add_centre_pane(CentrePaneKind::Needle);
        shell.begin_centre_pane_drag(CentrePaneKind::Needle);
        shell.hover_centre_pane_slot(CentrePaneKind::Events);
        assert!(shell.drop_centre_pane());
        assert_eq!(
            shell.centre_panes.split_slice().first().copied(),
            Some(CentrePaneKind::Needle)
        );
        shell.remove_centre_pane(CentrePaneKind::Events);
        shell.remove_centre_pane(CentrePaneKind::Contact);
        assert_eq!(shell.centre_view, CentreView::Needle);
        shell.cycle_centre_view();
        assert_eq!(shell.centre_view, CentreView::Events);
        shell.enter_focus_view();
        assert!(shell.focus_view);
        shell.exit_focus_view();
        assert!(!shell.focus_view);
    }

    #[test]
    fn notifications_filter_optional_hardware_and_execute_actions() {
        let mut shell = ShellState::default();
        let mut hardware = HardwareSnapshot::default();
        hardware.targets = BenchTargets::both();
        hardware.wavegen_setup = super::super::notifications::InstrumentSetupState::Unreachable;
        hardware.scope_setup = super::super::notifications::InstrumentSetupState::Unreachable;
        assert!(shell.sync_hardware(hardware));
        let alerts = shell.visible_alerts();
        assert!(
            alerts
                .iter()
                .all(|entry| entry.kind != NotificationKind::BenchInstruments)
        );
        shell.notifications.settings_warning = Some("Settings could not be saved".into());
        let alerts = shell.visible_alerts();
        assert!(
            alerts
                .iter()
                .any(|entry| entry.kind == NotificationKind::Settings)
        );
        shell.dismiss_notification(NotificationKind::Settings);
        assert!(shell.active_alerts_are_empty_for_test());
        shell.execute_alert_action(AlertAction::OpenSettings);
        assert!(matches!(
            shell.take_commands().as_slice(),
            [ShellCommand::OpenSettings { group: None }]
        ));
    }

    #[test]
    fn rename_commit_pushes_loaded_command_and_applies_results() -> Result<(), String> {
        let mut shell = ShellState::default();
        shell.open_recording_file(PathBuf::from("/captures/current.mcap"));
        shell.take_commands();
        shell.begin_loaded_recording_rename();
        if !shell
            .rename
            .is_editing(RecordingRenameTarget::LoadedRecording)
        {
            return Err("loaded rename editor did not open".into());
        }
        shell.rename.edit.text = "next.mcap".into();
        shell.commit_rename();
        let commands = shell.take_commands();
        if !matches!(
            commands.as_slice(),
            [ShellCommand::RenameRecording {
                target: RecordingRenameTarget::LoadedRecording,
                destination,
            }] if destination == &PathBuf::from("/captures/next.mcap")
        ) {
            return Err(format!("unexpected rename command {commands:?}"));
        }
        if !shell
            .rename
            .is_editing(RecordingRenameTarget::LoadedRecording)
        {
            return Err("loaded rename should wait for bridge result".into());
        }
        if !shell.apply_rename_result(RenameResult::Rejected {
            message: "A file already exists.".into(),
        }) {
            return Err("rejected rename result should apply".into());
        }
        if shell.rename.error.is_none() {
            return Err("rejected rename should set validation error".into());
        }
        if !shell.apply_rename_result(RenameResult::Applied {
            destination: PathBuf::from("/captures/next.mcap"),
        }) {
            return Err("applied rename result should apply".into());
        }
        if shell.replay.loaded_path != Some(PathBuf::from("/captures/next.mcap")) {
            return Err("applied rename should update loaded path".into());
        }
        if shell.begin_next_recording_name_for_test() {
            shell.rename.edit.text = "bad/name".into();
            shell.commit_rename();
            if shell.rename.error.is_none() {
                return Err("invalid next recording name must report an error".into());
            }
            return Ok(());
        }
        Err("next recording rename did not open".into())
    }

    #[test]
    fn pending_launch_and_replay_completion_sync_are_typed() -> Result<(), String> {
        let mut shell = ShellState::default();
        let mut snapshot = ShellSnapshot {
            revision: 1,
            ..ShellSnapshot::default()
        };
        snapshot.session = running_camera(1);
        if !shell.sync_snapshot(snapshot) {
            return Err("running snapshot should apply".into());
        }
        if !matches!(shell.try_select_source(CaptureSource::Synthetic), Ok(())) {
            return Err("source switch should succeed".into());
        }
        if !matches!(
            shell.take_pending_launch(),
            Some(PendingLaunch::Source(CaptureSource::Synthetic))
        ) {
            return Err("active source switch should record a pending launch".into());
        }
        if !matches!(
            shell.take_commands().as_slice(),
            [ShellCommand::SwitchSource {
                source: CaptureSource::Synthetic
            }]
        ) {
            return Err("source switch command missing".into());
        }
        let mut replay = ShellState::default();
        let mut replay_snapshot = ShellSnapshot {
            revision: 1,
            replay: ReplaySnapshot {
                loaded_path: Some(PathBuf::from("/captures/trial.mcap")),
                looping: false,
                completion: None,
            },
            ..ShellSnapshot::default()
        };
        replay_snapshot.session = SessionSnapshot {
            generation: 1,
            phase: SessionPhase::Running,
            source: Some(CaptureSource::Replay),
            camera_ready: false,
            message: String::new(),
            retryable: false,
        };
        if !replay.sync_snapshot(replay_snapshot.clone()) {
            return Err("replay running snapshot should apply".into());
        }
        let mut completed = replay_snapshot;
        completed.revision = 2;
        completed.session = SessionSnapshot {
            generation: 1,
            phase: SessionPhase::Completed,
            source: Some(CaptureSource::Replay),
            camera_ready: false,
            message: "ended".into(),
            retryable: false,
        };
        completed.replay.completion = Some(ReplayCompletion::NaturalEnd);
        if !replay.sync_snapshot(completed) {
            return Err("replay completion snapshot should apply".into());
        }
        if !matches!(
            replay.source_mode,
            CaptureSourceMode::Replay {
                completion: ReplayCompletionNotice::Announced,
                ..
            }
        ) || !replay.replay.completion_announced
        {
            return Err("replay completion notice was not announced once".into());
        }
        if replay.status_line != ReplayCompletion::NaturalEnd.status_text() {
            return Err("replay completion status was not surfaced".into());
        }
        Ok(())
    }

    #[test]
    fn painted_preview_evidence_rejects_stale_and_empty_frames() {
        let mut shell = ShellState::default();
        assert!(!shell.mark_painted_preview_frame(PaintedPreviewFrame {
            sequence: 1,
            sensor_width: 0,
            sensor_height: 640,
        }));
        assert!(shell.mark_painted_preview_frame(PaintedPreviewFrame {
            sequence: 2,
            sensor_width: 1280,
            sensor_height: 720,
        }));
        assert!(!shell.mark_painted_preview_frame(PaintedPreviewFrame {
            sequence: 2,
            sensor_width: 1280,
            sensor_height: 720,
        }));
        assert!(shell.mark_painted_preview_frame(PaintedPreviewFrame {
            sequence: 3,
            sensor_width: 1280,
            sensor_height: 720,
        }));
    }

    impl ShellState {
        fn close_state_blocks_for_test(&self) -> bool {
            self.close.blocks_actions()
        }

        fn active_alerts_are_empty_for_test(&self) -> bool {
            self.visible_alerts().is_empty()
        }

        fn begin_next_recording_name_for_test(&mut self) -> bool {
            self.begin_next_recording_name();
            self.rename.is_editing(RecordingRenameTarget::NextRecording)
        }
    }
}
