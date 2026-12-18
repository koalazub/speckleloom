#![recursion_limit = "256"]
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
mod hardware_requirements;
mod inline_name_edit;
mod mcp_server;
mod native_event_job;
mod native_termination;
mod native_usb;
mod needle_model;
mod needle_view;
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
mod shell;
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
use shell::*;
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
enum ReplayCompletionNotice {
    Pending,
    Announced,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaptureSourceMode {
    Selection(Source),
    Live {
        source: Source,
        selected: Source,
    },
    Replay {
        selected: Source,
        completion: ReplayCompletionNotice,
    },
}

impl CaptureSourceMode {
    fn selection(selected: Source) -> Self {
        Self::Selection(selected)
    }

    fn session_source(self) -> Source {
        match self {
            Self::Selection(selected) => selected,
            Self::Live { source, .. } => source,
            Self::Replay { .. } => Source::Replay,
        }
    }

    fn selected_source(self) -> Source {
        match self {
            Self::Selection(selected)
            | Self::Live { selected, .. }
            | Self::Replay { selected, .. } => selected,
        }
    }

    fn select(&mut self, selected: Source) {
        *self = match *self {
            Self::Selection(_) => Self::Selection(selected),
            Self::Live { source, .. } => Self::Live { source, selected },
            Self::Replay { completion, .. } => Self::Replay {
                selected,
                completion,
            },
        };
    }

    fn begin_session(&mut self, source: Source) {
        *self = match source {
            Source::Camera | Source::Synthetic => Self::Live {
                source,
                selected: source,
            },
            Source::Replay => Self::Replay {
                selected: Source::Replay,
                completion: ReplayCompletionNotice::Pending,
            },
        };
    }

    fn arm_replay_completion(&mut self) {
        if let Self::Replay { completion, .. } = self {
            *completion = ReplayCompletionNotice::Pending;
        }
    }

    fn action_source(self, active: bool) -> Source {
        if active {
            self.session_source()
        } else {
            self.selected_source()
        }
    }

    fn is_replay_related(self) -> bool {
        self.session_source() == Source::Replay || self.selected_source() == Source::Replay
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VoiceListenerTrigger {
    Explicit,
    Reconcile,
}

struct RecordingPreparationDeadline {
    target: Instant,
    _task: Task<()>,
}

struct CaptureWindow {
    status: String,
    focus_handle: FocusHandle,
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
    source_mode: CaptureSourceMode,
    replay_analysis: Entity<replay_analysis_ui::ReplayAnalysisPanel>,
    telemetry: Entity<telemetry_ui::TelemetryPanel>,
    capture_view_model: CaptureViewCache,
    replay_selection_generation: u64,
    command_state: command_state::CommandState,
    show_event_view: bool,
    preview_focus_mode: bool,
    centre_view: CentreView,
    centre_panes: CentrePaneLayout,
    show_telemetry_details: bool,
    show_session_details: bool,
    show_error_details: bool,
    dismissed_notifications: NotificationDismissals,
    pending_bench_apply: Option<(native_instruments::BenchInstrumentTargets, u64, Instant)>,
    shaker_amplifier_power: ShakerAmplifierPower,
    error_details_focus_handle: FocusHandle,
    error_retry_focus_handle: FocusHandle,
    connection_focus_handle: FocusHandle,
    camera_discovery: camera_discovery::CameraDiscovery,
    camera_discovery_task: Option<Task<()>>,
    camera_usb_event_pending: bool,
    camera_usb_reconcile_pending: bool,
    camera_usb_reconcile_generation: u64,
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
    pending_settings_highlight: Option<settings::SettingsGroup>,
    agent_bridge: Option<agent_bridge::AgentBridge>,
    bridge_command_queue: agent_bridge::BridgeCommandQueue,
    voice_listener: VoiceListenerLifecycle,
    voice_listener_status: std::sync::Arc<std::sync::Mutex<voice_commands::VoiceListenerStatus>>,
    voice_window_gate: voice_commands::VoiceWindowGate,
    _subscriptions: Vec<Subscription>,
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
                if handle.join().is_err() {
                    eprintln!("voice listener thread panicked during shutdown");
                }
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

#[cfg(test)]
type CloseWaitState = ShutdownCoordinator;

#[cfg(test)]
#[path = "shell/tests/replay_analysis_wiring_tests.rs"]
mod replay_analysis_wiring_tests;

#[cfg(test)]
#[path = "shell/tests/copy_tests.rs"]
mod copy_tests;

#[cfg(test)]
#[path = "shell/tests/warning_state_tests.rs"]
mod warning_state_tests;

#[cfg(test)]
#[path = "shell/tests/settings_shell_tests.rs"]
mod settings_shell_tests;

#[cfg(test)]
#[path = "source_default_tests.rs"]
mod source_default_tests;

#[cfg(test)]
#[path = "shell_layout_tests.rs"]
mod shell_layout_tests;

fn main() {
    run();
}
#[cfg(test)]
#[path = "shell/tests/replay_drop_tests.rs"]
mod replay_drop_tests;

#[cfg(test)]
#[path = "shell/tests/notification_tests.rs"]
mod notification_tests;

#[cfg(test)]
#[path = "shell/tests/shell_activation_tests.rs"]
mod shell_activation_tests;

#[cfg(test)]
#[path = "shell/tests/command_palette_input_tests.rs"]
mod command_palette_input_tests;

#[cfg(test)]
#[path = "shell/tests/preview_key_tests.rs"]
mod preview_key_tests;
