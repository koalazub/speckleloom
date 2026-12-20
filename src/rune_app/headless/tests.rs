use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use capture_protocol_core::configuration::{
    BiasField, ConfigurationState, DeviceSensorConfiguration,
};
use capture_protocol_core::wire;
use capture_protocol_core::{
    CommandKind, CommonMessage, HotPixelBaselineReport, HotPixelCandidateReport,
    HotPixelProfileState, Source,
};
use native_stream_types::recording_context::{LoadingMode, RecordingIntent};
use rune::{App, Env, Key, KeyEvent, Mods, Runtime, Shell, Tx};
use tempfile::TempDir;

use crate::rune_app::bridge::{
    AgentBridgeError, BridgeError, FileSettingsStorage, PreviewFrameHandle, ServiceBridge,
    ShutdownAction, ShutdownIntent, ShutdownOutcome, ShutdownRejection, SupervisorPhase,
    SupervisorSnapshot, VoiceError,
};
use crate::rune_app::entry;
use crate::rune_app::headless::{HeadlessScene, SCENES};
use crate::rune_app::preview::{
    DEFAULT_PREVIEW_QUEUE_FRAMES, MAX_PREVIEW_MEMORY_BYTES, PREVIEW_EFFECT_MARK, PreviewError,
    PreviewEvent, PreviewFrame, PreviewMode, PreviewState,
};
use crate::rune_app::recording_context::{ClosePrompt, RecordingContextMode};
use crate::rune_app::settings::{
    SettingsCommand, SettingsGroup as PreferencesGroup, SettingsLoadError, SettingsPopup,
    SettingsState,
};
use crate::rune_app::shell::{
    self, AlertState, CaptureSource, CentrePaneKind, CentreView, HardwareSnapshot, LeftRailTab,
    NotificationFeed, RecordingPhase, RecordingRenameTarget, RerunPhase, SessionPhase,
    ShellCommand,
};
use crate::rune_app::state::{AppState, BaseState};
use crate::rune_app::windows::{self, WindowSlot};
use crate::rune_ui::{StatusDroplet, StatusTone, UiThemeMode, status_droplet_expanded, ui_style};

type TestResult<T> = Result<T, Box<dyn Error>>;

const DT: f64 = 1.0 / 60.0;
const JOURNEY_SIZE: (f32, f32) = (1500.0, 3200.0);

fn mount_spec(size: (f32, f32)) -> TestResult<Runtime<AppState>> {
    let mut rt = App::new(entry::spec()).headless_runtime(size, Env::new(true, 1.0));
    rt.frame(0.0);
    Ok(rt)
}

fn mount_app_state(size: (f32, f32), state: AppState) -> Runtime<AppState> {
    let mut rt =
        entry::headless_app(state).headless_runtime_with_on_ready(size, Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn mount_app(size: (f32, f32)) -> Runtime<AppState> {
    mount_app_state(size, AppState::default())
}

fn isolated_state(directory: &TempDir) -> TestResult<AppState> {
    let path = directory.path().join("settings.conf");
    let storage: Arc<dyn app_service_core::SettingsStorage + Send + Sync> =
        Arc::new(FileSettingsStorage::new(path.clone()));
    let mut state = AppState {
        base: BaseState {
            revision: 0,
            bridge: ServiceBridge::with_storage(storage),
        },
        ..AppState::default()
    };
    state.settings = SettingsState::with_file_path(path);
    Ok(state)
}

fn mount_isolated(size: (f32, f32), directory: &TempDir) -> TestResult<Runtime<AppState>> {
    Ok(mount_app_state(size, isolated_state(directory)?))
}

fn available_hardware() -> app_service_core::HardwareObservation {
    app_service_core::HardwareObservation {
        camera: app_service_core::HardwarePresence::Available,
        piezo: app_service_core::HardwarePresence::Available,
        oscilloscope: app_service_core::HardwarePresence::Available,
        waveform_generator: app_service_core::HardwarePresence::Available,
        display: app_service_core::HardwarePresence::Available,
    }
}

fn install_test_supervisor(rt: &mut Runtime<AppState>) -> TestResult<()> {
    rt.state.bridge_mut().test_install_supervisor();
    rt.state
        .bridge_mut()
        .set_hardware_observation(available_hardware())
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    rt.frame(DT);
    Ok(())
}

fn push_snapshot(rt: &mut Runtime<AppState>, snapshot: SupervisorSnapshot) {
    rt.state.bridge_mut().test_push_snapshot(snapshot);
    rt.frame(DT);
}

fn push_running_snapshot(
    rt: &mut Runtime<AppState>,
    source: Source,
    generation: u64,
    sequence: u64,
    paused: bool,
    recording_phase: wire::RecordingPhase,
    finalized: bool,
    recording_path: Option<&str>,
    camera_ready: bool,
) {
    rt.state.bridge_mut().test_push_snapshot_with_diagnostics(
        source,
        generation,
        sequence,
        paused,
        recording_phase,
        finalized,
        recording_path,
    );
    let mut snapshot = rt.state.bridge().supervisor_snapshot().as_ref().clone();
    snapshot.camera_ready = camera_ready;
    rt.state.bridge_mut().test_push_snapshot(snapshot);
    rt.frame(DT);
}

fn push_configured_camera_snapshot(
    rt: &mut Runtime<AppState>,
    hot_pixel_report: Option<HotPixelBaselineReport>,
) -> TestResult<()> {
    rt.state.bridge_mut().test_install_supervisor();
    rt.state
        .bridge_mut()
        .set_hardware_observation(available_hardware())
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    rt.state.bridge_mut().test_push_snapshot_with_diagnostics(
        Source::Camera,
        1,
        1,
        false,
        wire::RecordingPhase::Idle,
        false,
        None,
    );
    let mut snapshot = rt.state.bridge().supervisor_snapshot().as_ref().clone();
    snapshot.camera_ready = true;
    let capabilities =
        capture_protocol_core::configuration::evk4_device_capabilities("0.17.0", None)
            .map_err(|error| std::io::Error::other(error.to_string()))?;
    let original = DeviceSensorConfiguration::default();
    let configuration = ConfigurationState {
        session_generation: 1,
        request_id: 1,
        acknowledged_request_id: 1,
        requested: original.clone(),
        current: Some(original.clone()),
        current_origin: wire::ValueOrigin::ApplicationShadow,
        applied: Some(original.clone()),
        applied_origin: wire::ValueOrigin::ApplicationShadow,
        apply_status: wire::ApplyStatus::AppliedUnverified,
        readback_mode: wire::ReadbackMode::ApplicationShadow,
        transport: Default::default(),
        visualization: Default::default(),
        recording: Default::default(),
        error: None,
    };
    snapshot.device_capabilities = Some(Box::new(capabilities));
    snapshot.configuration_state = Some(Box::new(configuration));
    snapshot.hot_pixel_report = hot_pixel_report;
    rt.state.bridge_mut().test_push_snapshot(snapshot);
    rt.frame(DT);
    Ok(())
}

fn sent_command_kinds(rt: &mut Runtime<AppState>) -> TestResult<Vec<CommandKind>> {
    let mut kinds = Vec::new();
    for packet in rt.state.bridge_mut().test_take_sent() {
        let mut sequence = 0_u64;
        match capture_protocol_core::decode_size_prefixed(&packet, &mut sequence) {
            Ok(CommonMessage::Command(command)) => kinds.push(command.kind),
            Ok(_) => return Err(std::io::Error::other("packet was not a command").into()),
            Err(error) => return Err(std::io::Error::other(error.to_string()).into()),
        }
    }
    Ok(kinds)
}

fn element(rt: &Runtime<AppState>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements()
        .into_iter()
        .find(|element| !element.exiting && element.key.as_deref() == Some(key))
}

fn has_key(rt: &Runtime<AppState>, key: &str) -> bool {
    element(rt, key).is_some()
}

fn label(rt: &Runtime<AppState>, key: &str) -> Option<String> {
    element(rt, key).and_then(|element| element.label)
}

fn click(rt: &mut Runtime<AppState>, key: &str) -> TestResult<()> {
    rt.try_click(key)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    rt.frame(DT);
    rt.frame(0.0);
    Ok(())
}

fn press_key(rt: &mut Runtime<AppState>, event: KeyEvent) {
    rt.key(event);
    rt.frame(DT);
}

fn type_text(rt: &mut Runtime<AppState>, text: &str) {
    for character in text.chars() {
        rt.key(KeyEvent {
            key: Key::Text(character.to_string()),
            mods: Mods::NONE,
        });
        rt.frame(0.0);
    }
}

fn focus_root(rt: &mut Runtime<AppState>) -> TestResult<()> {
    rt.try_focus_by_role("application", "Prophesee Capture")
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    rt.frame(0.0);
    Ok(())
}

fn open_settings_from_palette(rt: &mut Runtime<AppState>, query: &str) -> TestResult<()> {
    focus_root(rt)?;
    press_key(
        rt,
        KeyEvent {
            key: Key::Text("/".to_owned()),
            mods: Mods::NONE,
        },
    );
    if !has_key(rt, "command-palette") {
        return Err("command palette did not open".into());
    }
    type_text(rt, query);
    press_key(
        rt,
        KeyEvent {
            key: Key::Enter,
            mods: Mods::NONE,
        },
    );
    rt.frame(0.0);
    if !rt.shared_window_keys().iter().any(|key| *key == "settings") {
        return Err("settings window was not hosted".into());
    }
    Ok(())
}

fn prepare_window(window: &mut Runtime<AppState>, size: (f32, f32)) {
    window.set_viewport(size, 1.0);
    window.frame(0.0);
}

fn hot_pixel_report_fixture() -> HotPixelBaselineReport {
    HotPixelBaselineReport {
        status: wire::HotPixelBaselineStatus::Completed,
        generation: 7,
        sensor_width: 1280,
        sensor_height: 720,
        start_sensor_time_us: 10,
        end_sensor_time_us: 10_000_010,
        window_duration_us: 10_000_000,
        sampled_event_count: 1_000_000,
        median_rate_hz: 2.5,
        threshold_rate_hz: 250.0,
        candidate_count: 1,
        overflow_count: 0,
        candidates: vec![HotPixelCandidateReport {
            x: 1167,
            y: 601,
            event_count: 900_000,
            rate_hz: 90_000.0,
        }],
        profile: HotPixelProfileState::Active(native_stream_types::EVK4_HOT_PIXEL_PROFILE),
        pixel_mask: vec![0; native_stream_types::EVK4_PIXEL_MASK_PROFILE.word_count],
    }
}

#[test]
fn scenes_cover_every_window_and_preview_motion_state() -> TestResult<()> {
    let spec_names: Vec<&str> = SCENES.iter().map(|(name, _)| *name).collect();
    let enum_names: Vec<&str> = HeadlessScene::ALL
        .into_iter()
        .map(HeadlessScene::name)
        .collect();
    assert_eq!(spec_names, enum_names);
    assert_eq!(entry::spec().scenes.len(), SCENES.len());

    for (name, apply) in SCENES {
        let mut state = AppState::default();
        apply(&mut state);
        match *name {
            "capture" => {
                assert!(matches!(state.shell.session.phase(), SessionPhase::Running));
                assert_eq!(state.shell.session_source(), CaptureSource::Synthetic);
                assert_eq!(state.preview.current_sequence(), Some(1));
                assert!(state.shell.painted_preview.is_some());
            }
            "settings" => {
                assert!(state.windows.is_surface_open(WindowSlot::Settings));
                assert_eq!(
                    state.settings.highlighted_group(),
                    Some(PreferencesGroup::Startup)
                );
            }
            "camera-controls" => {
                assert!(state.windows.is_surface_open(WindowSlot::CameraControls));
                assert!(state.device_controls.open);
                assert!(state.device_controls.expert_raw_thresholds);
            }
            "recording-context" => {
                assert!(state.windows.is_surface_open(WindowSlot::RecordingContext));
                assert_eq!(state.recording_context.mode(), RecordingContextMode::Editor);
                assert!(state.recording_context.is_dirty());
            }
            "provenance" => {
                assert!(state.windows.is_surface_open(WindowSlot::RecordingContext));
                assert_eq!(
                    state.recording_context.mode(),
                    RecordingContextMode::Inspector
                );
                assert!(state.recording_context.provenance().is_some());
            }
            "about" => {
                assert!(state.windows.is_surface_open(WindowSlot::About));
            }
            "preview-motion" => {
                assert!(matches!(state.shell.session.phase(), SessionPhase::Running));
                assert_eq!(state.preview.current_sequence(), Some(1));
                assert!(!super::poll_scene_motion(
                    &mut state,
                    0.0,
                    &mut Tx::default()
                ));
                assert!(super::poll_scene_motion(
                    &mut state,
                    0.2,
                    &mut Tx::default()
                ));
                assert!(
                    state
                        .preview
                        .current_sequence()
                        .is_some_and(|sequence| sequence > 1)
                );
            }
            other => {
                return Err(std::io::Error::other(format!("unexpected scene {other}")).into());
            }
        }
    }
    HeadlessScene::Capture.apply(&mut AppState::default());
    Ok(())
}

#[test]
fn primary_capture_window_mounts_at_min_laptop_and_wide_sizes() -> TestResult<()> {
    for (width, height) in [(640.0, 480.0), (1100.0, 800.0), (1440.0, 900.0)] {
        let rt = mount_spec((width, height))?;
        let root = element(&rt, "capture-shell-root").ok_or("missing capture root")?;
        assert_eq!(root.role, "application");
        assert_eq!(root.label.as_deref(), Some("Prophesee Capture"));
        for key in [
            "capture-toolbar",
            "capture-body",
            "shell-center",
            "shell-left-rail",
            "shell-right-rail",
            "preview-root",
            "preview-effect",
            "apparatus-status-row",
            "apparatus-evk4-preview",
            "apparatus-piezo-contact",
            "apparatus-wavegen",
            "apparatus-scope",
            "source-camera",
            "source-synthetic",
            "source-replay",
            "primary-capture",
            "connect-camera",
            "preview-focus-toggle",
            "left-rail-tab-source",
            "left-rail-tab-setup",
            "left-rail-tab-bench",
        ] {
            assert!(has_key(&rt, key), "missing {key} at {width}x{height}");
        }
        let toolbar = element(&rt, "capture-toolbar").ok_or("missing toolbar")?;
        assert_eq!(toolbar.role, "toolbar");
        let body = element(&rt, "capture-body").ok_or("missing body")?;
        assert_eq!(body.role, "main");
        let effect = rt
            .effect_slot(PREVIEW_EFFECT_MARK)
            .ok_or("missing preview effect slot")?;
        let [_, _, effect_width, effect_height] = effect.rect;
        assert!(effect_width.is_finite() && effect_width > 0.0);
        assert!(effect_height.is_finite() && effect_height > 0.0);
        assert!(rt.presented("preview-effect").is_some());
        assert!(!has_key(&rt, "alerts-tray"));
        assert!(!has_key(&rt, "command-palette"));
    }
    Ok(())
}

#[test]
fn source_switching_and_capture_session_controls_use_real_spec_hooks() -> TestResult<()> {
    let mut rt = mount_spec(JOURNEY_SIZE)?;
    install_test_supervisor(&mut rt)?;

    click(&mut rt, "source-synthetic")?;
    assert_eq!(rt.state.shell.selected_source(), CaptureSource::Synthetic);
    assert_eq!(
        element(&rt, "source-synthetic").map(|element| element.role),
        Some("radio")
    );
    click(&mut rt, "source-replay")?;
    assert_eq!(rt.state.shell.selected_source(), CaptureSource::Replay);
    assert_eq!(
        label(&rt, "primary-capture").as_deref(),
        Some("Open Recording…")
    );
    click(&mut rt, "source-camera")?;
    assert_eq!(rt.state.shell.selected_source(), CaptureSource::Camera);

    click(&mut rt, "primary-capture")?;
    assert!(matches!(
        rt.state.shell.session.phase(),
        SessionPhase::Starting
    ));
    assert_eq!(rt.state.shell.session_source(), CaptureSource::Camera);
    push_running_snapshot(
        &mut rt,
        Source::Camera,
        1,
        1,
        false,
        wire::RecordingPhase::Idle,
        false,
        None,
        true,
    );
    assert!(matches!(
        rt.state.shell.session.phase(),
        SessionPhase::Running
    ));
    assert_eq!(
        rt.state.shell.camera_connection_state(),
        shell::CameraConnectionState::Connected
    );
    assert_eq!(
        label(&rt, "primary-capture").as_deref(),
        Some("Stop Preview")
    );
    assert_eq!(
        label(&rt, "apparatus-evk4-preview").as_deref(),
        Some("EVK4 preview: Previewing")
    );

    click(&mut rt, "primary-capture")?;
    assert!(matches!(
        rt.state.shell.session.phase(),
        SessionPhase::Stopping
    ));
    let mut completed = rt.state.bridge().supervisor_snapshot().as_ref().clone();
    completed.phase = SupervisorPhase::Completed;
    completed.message = "Stopped.".to_owned();
    push_snapshot(&mut rt, completed);
    assert!(matches!(
        rt.state.shell.session.phase(),
        SessionPhase::Completed
    ));

    click(&mut rt, "connect-camera")?;
    assert!(matches!(
        rt.state.shell.session.phase(),
        SessionPhase::Starting
    ));
    assert_eq!(rt.state.shell.session_source(), CaptureSource::Camera);

    let mut stopped = rt.state.bridge().supervisor_snapshot().as_ref().clone();
    stopped.phase = SupervisorPhase::Completed;
    push_snapshot(&mut rt, stopped);
    click(&mut rt, "source-synthetic")?;
    click(&mut rt, "primary-capture")?;
    assert!(matches!(
        rt.state.shell.session.phase(),
        SessionPhase::Starting
    ));
    assert_eq!(rt.state.shell.session_source(), CaptureSource::Synthetic);
    Ok(())
}

#[test]
fn replay_open_dialog_routes_loaded_recording_and_timeline() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("trial.mcap");
    std::fs::write(&path, b"")?;
    let mut rt = mount_spec(JOURNEY_SIZE)?;
    install_test_supervisor(&mut rt)?;

    click(&mut rt, "open-recording-rail")?;
    assert!(matches!(
        rt.file_dialog(),
        Some((rune::FileDialogKind::Open, _))
    ));
    rt.resolve_file_dialog(Some(path.clone()))
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    rt.frame(DT);
    rt.frame(0.0);
    assert_eq!(
        rt.state.shell.replay.loaded_path.as_deref(),
        Some(path.as_path())
    );
    assert_eq!(rt.state.shell.selected_source(), CaptureSource::Replay);
    push_running_snapshot(
        &mut rt,
        Source::Replay,
        1,
        1,
        false,
        wire::RecordingPhase::Idle,
        false,
        None,
        false,
    );
    assert_eq!(rt.state.shell.session_source(), CaptureSource::Replay);
    assert!(matches!(
        rt.state.shell.session.phase(),
        SessionPhase::Running
    ));
    assert!(has_key(&rt, "replay-timeline-pane"));
    assert!(has_key(&rt, "replay-from-start"));
    let record = element(&rt, "record-toggle").ok_or("missing record toggle")?;
    assert!(record.disabled);
    Ok(())
}

#[test]
fn recording_preview_and_rerun_controls_remain_independent() -> TestResult<()> {
    let mut rt = mount_spec(JOURNEY_SIZE)?;
    install_test_supervisor(&mut rt)?;
    click(&mut rt, "source-synthetic")?;
    click(&mut rt, "primary-capture")?;
    push_running_snapshot(
        &mut rt,
        Source::Synthetic,
        1,
        1,
        false,
        wire::RecordingPhase::Idle,
        false,
        None,
        false,
    );
    assert!(matches!(
        rt.state.shell.session.phase(),
        SessionPhase::Running
    ));

    click(&mut rt, "record-toggle")?;
    assert_eq!(
        sent_command_kinds(&mut rt)?,
        vec![CommandKind::StartRecording]
    );
    assert!(rt.state.shell.recording.pending);
    push_running_snapshot(
        &mut rt,
        Source::Synthetic,
        1,
        2,
        false,
        wire::RecordingPhase::Recording,
        false,
        Some("/tmp/trial.mcap"),
        false,
    );
    assert_eq!(
        rt.state.shell.recording.phase,
        Some(RecordingPhase::Recording)
    );
    assert_eq!(
        label(&rt, "record-toggle").as_deref(),
        Some("Stop Recording")
    );

    click(&mut rt, "toggle-preview")?;
    assert_eq!(
        sent_command_kinds(&mut rt)?,
        vec![CommandKind::PausePreview]
    );
    push_running_snapshot(
        &mut rt,
        Source::Synthetic,
        1,
        3,
        true,
        wire::RecordingPhase::Recording,
        false,
        Some("/tmp/trial.mcap"),
        false,
    );
    assert_eq!(rt.state.preview.mode(), PreviewMode::Paused);
    assert_eq!(
        rt.state.shell.recording.phase,
        Some(RecordingPhase::Recording)
    );
    assert_eq!(
        label(&rt, "toggle-preview").as_deref(),
        Some("Resume Preview")
    );

    click(&mut rt, "toggle-preview")?;
    assert_eq!(
        sent_command_kinds(&mut rt)?,
        vec![CommandKind::ResumePreview]
    );
    push_running_snapshot(
        &mut rt,
        Source::Synthetic,
        1,
        4,
        false,
        wire::RecordingPhase::Recording,
        false,
        Some("/tmp/trial.mcap"),
        false,
    );
    assert_eq!(rt.state.preview.mode(), PreviewMode::Live);
    assert_eq!(
        rt.state.shell.recording.phase,
        Some(RecordingPhase::Recording)
    );

    click(&mut rt, "record-toggle")?;
    assert_eq!(
        sent_command_kinds(&mut rt)?,
        vec![CommandKind::StopRecording]
    );
    push_running_snapshot(
        &mut rt,
        Source::Synthetic,
        1,
        5,
        false,
        wire::RecordingPhase::Completed,
        true,
        Some("/tmp/trial.mcap"),
        false,
    );
    assert!(!rt.state.shell.recording_active());
    assert_eq!(
        label(&rt, "record-toggle").as_deref(),
        Some("Start Recording")
    );
    assert_eq!(rt.state.preview.mode(), PreviewMode::Live);

    let mut rerun = mount_spec(JOURNEY_SIZE)?;
    install_test_supervisor(&mut rerun)?;
    click(&mut rerun, "connect-camera")?;
    push_running_snapshot(
        &mut rerun,
        Source::Camera,
        1,
        1,
        false,
        wire::RecordingPhase::Idle,
        false,
        None,
        true,
    );
    assert!(rerun.state.shell.camera_running());
    assert_eq!(rerun.state.shell.rerun_phase, RerunPhase::Disabled);
    click(&mut rerun, "rerun-toggle")?;
    assert_eq!(
        sent_command_kinds(&mut rerun)?,
        vec![CommandKind::EnableRerun]
    );
    let mut connected = rerun.state.bridge().supervisor_snapshot().as_ref().clone();
    if let Some(diagnostics) = connected.diagnostics.as_mut() {
        diagnostics.visualization.phase = Some(wire::VisualizationPhase::Connected);
        diagnostics.diagnostic_sequence = diagnostics.diagnostic_sequence.saturating_add(1);
    }
    rerun.state.bridge_mut().test_push_snapshot(connected);
    rerun.frame(DT);
    assert_eq!(rerun.state.shell.rerun_phase, RerunPhase::Connected);
    assert_eq!(
        label(&rerun, "rerun-toggle").as_deref(),
        Some("Stop Rerun Stream")
    );
    click(&mut rerun, "rerun-toggle")?;
    assert_eq!(
        sent_command_kinds(&mut rerun)?,
        vec![CommandKind::DisableRerun]
    );
    Ok(())
}

#[test]
fn preview_compositor_slot_tracks_frames_counters_and_queue_bounds() -> TestResult<()> {
    let mut rt = mount_spec((1100.0, 800.0))?;
    rt.state.bridge_mut().test_install_supervisor();
    let initial_rect = rt
        .effect_slot(PREVIEW_EFFECT_MARK)
        .ok_or("initial preview effect slot")?
        .rect;
    let [_, _, initial_width, initial_height] = initial_rect;
    let initial_ratio = initial_width / initial_height;
    let shared = rt.state.preview.shared_handle();

    let first = PreviewFrame::from_compact(
        1,
        33_333,
        vec![1, 0, 0, 0, 2, 0, 0, 0, 1, 1, 0, 0, 0, 2, 0, 0],
        4,
        4,
        4,
        4,
    )?;
    let first_sequence = rt.state.preview.submit_frame(first)?;
    assert_eq!(first_sequence, 1);
    assert_eq!(shared.counters().backlog_frames, 1);
    shared.begin_render_frame();
    let first_candidate = rt
        .state
        .preview
        .frame_for_render(None)
        .ok_or("first render candidate")?;
    assert_eq!(first_candidate.sequence, 1);
    shared.record_uploaded(&first_candidate, 128);
    rt.state
        .preview
        .record_displayed_frame(Arc::clone(&first_candidate));
    shared.record_paint(&first_candidate);
    assert!(shared.confirm_frame_drawn());
    assert_eq!(rt.state.preview.current_sequence(), Some(1));
    let counters = rt.state.preview.counters();
    assert_eq!(counters.uploaded_sequence, 1);
    assert_eq!(counters.painted_sequence, 1);
    assert_eq!(counters.presented_sequence, 1);
    assert_eq!(counters.presented_frames, 1);
    assert_eq!(counters.paint_generation, 1);
    assert_eq!(
        counters.paint_evidence.map(|evidence| evidence.sequence),
        Some(1)
    );
    assert_eq!(
        counters
            .presented_evidence
            .map(|evidence| evidence.sequence),
        Some(1)
    );
    assert_eq!(counters.backlog_frames, 0);
    rt.invalidate();
    rt.frame(DT);
    let first_rect = rt
        .effect_slot(PREVIEW_EFFECT_MARK)
        .ok_or("first frame effect slot")?
        .rect;
    let [_, _, first_width, first_height] = first_rect;
    let first_ratio = first_width / first_height;
    assert!((first_ratio - 1.0).abs() < 0.05);
    assert!((first_ratio - initial_ratio).abs() > 0.1);

    let second = PreviewFrame::from_compact(2, 66_666, vec![0; 32], 8, 4, 8, 4)?;
    rt.state.preview.submit_frame(second)?;
    shared.begin_render_frame();
    let second_candidate = rt
        .state
        .preview
        .frame_for_render(Some(1))
        .ok_or("second render candidate")?;
    assert_eq!(second_candidate.sequence, 2);
    shared.record_uploaded(&second_candidate, 256);
    rt.state
        .preview
        .record_displayed_frame(Arc::clone(&second_candidate));
    shared.record_paint(&second_candidate);
    assert!(shared.confirm_frame_drawn());
    let counters = rt.state.preview.counters();
    assert_eq!(counters.uploaded_sequence, 2);
    assert_eq!(counters.painted_sequence, 2);
    assert_eq!(counters.presented_sequence, 2);
    assert_eq!(counters.presented_frames, 2);
    assert_eq!(counters.paint_generation, 2);
    assert_eq!(
        counters
            .presented_evidence
            .map(|evidence| evidence.sequence),
        Some(2)
    );
    rt.invalidate();
    rt.frame(DT);
    let second_rect = rt
        .effect_slot(PREVIEW_EFFECT_MARK)
        .ok_or("second frame effect slot")?
        .rect;
    let [_, _, second_width, second_height] = second_rect;
    let second_ratio = second_width / second_height;
    assert!((second_ratio - 2.0).abs() < 0.05);
    assert!((second_ratio - first_ratio).abs() > 0.1);
    assert!(rt.presented("preview-effect").is_some());

    rt.state.preview.transition(PreviewEvent::Pause)?;
    rt.state.preview.submit_frame(PreviewFrame::from_compact(
        3,
        99_999,
        vec![0; 16],
        4,
        4,
        4,
        4,
    )?)?;
    assert!(rt.state.preview.frame_for_render(Some(2)).is_none());
    assert_eq!(
        rt.state
            .preview
            .frame_for_render(None)
            .map(|frame| frame.sequence),
        Some(2)
    );
    rt.state.preview.transition(PreviewEvent::Resume)?;
    let resumed = rt
        .state
        .preview
        .frame_for_render(Some(2))
        .ok_or("resumed latest frame")?;
    assert_eq!(resumed.sequence, 3);
    rt.state.preview.transition(PreviewEvent::Hide)?;
    rt.invalidate();
    rt.frame(DT);
    assert!(rt.effect_slot(PREVIEW_EFFECT_MARK).is_none());
    assert!(has_key(&rt, "preview-hidden"));
    rt.state.preview.transition(PreviewEvent::Show)?;
    rt.invalidate();
    rt.frame(DT);
    assert!(rt.effect_slot(PREVIEW_EFFECT_MARK).is_some());

    let mut snapshot = rt.state.bridge().supervisor_snapshot().as_ref().clone();
    let supervisor_frame = super::build_scene_frame(7, 4, 4)?;
    snapshot.phase = SupervisorPhase::Running;
    snapshot.source = Some(Source::Synthetic);
    snapshot.session_generation = 1;
    snapshot.latest_frame = Some(Arc::new(PreviewFrameHandle {
        sequence: 7,
        sensor_clock_us: 233_331,
        width: supervisor_frame.width,
        height: supervisor_frame.height,
        positive_count: supervisor_frame.positive_count,
        negative_count: supervisor_frame.negative_count,
        pixels: Arc::clone(&supervisor_frame.pixels),
    }));
    rt.state.bridge_mut().test_push_snapshot(snapshot);
    rt.frame(DT);
    assert_eq!(rt.state.last_submitted_frame_sequence, Some(7));
    assert!(rt.state.preview.counters().received_frames >= 4);

    let mut queue_state = AppState::default();
    queue_state.preview = PreviewState::with_queue_budget(2, 64);
    let mut queue_rt = Runtime::new(
        queue_state,
        shell::view,
        (1100.0, 800.0),
        Env::new(true, 1.0),
    );
    queue_rt.frame(0.0);
    let sender = queue_rt.state.preview.frame_sender();
    for sequence in 1..=3_u64 {
        sender.submit(PreviewFrame::from_compact(
            sequence,
            sequence * 10,
            vec![0; 16],
            4,
            4,
            4,
            4,
        )?)?;
    }
    let queue_counters = sender.counters();
    assert_eq!(queue_counters.received_frames, 3);
    assert_eq!(queue_counters.backlog_frames, DEFAULT_PREVIEW_QUEUE_FRAMES);
    assert_eq!(
        queue_counters.max_backlog_frames,
        DEFAULT_PREVIEW_QUEUE_FRAMES
    );
    assert_eq!(queue_counters.dropped_frames, 1);
    assert_eq!(queue_counters.dropped_bytes, 16);
    assert_eq!(queue_counters.backlog_bytes, 32);
    assert!(queue_counters.backlog_bytes <= 64);
    assert_eq!(
        queue_counters.received_frames,
        queue_counters.rejected_frames
            + queue_counters.dropped_frames
            + queue_counters.taken_frames
            + queue_counters.backlog_frames as u64
    );
    let oversized = PreviewFrame::from_compact(4, 40, vec![0; 80], 4, 20, 4, 20)?;
    assert!(matches!(
        sender.submit(oversized),
        Err(PreviewError::QueueBudgetExceeded {
            requested_bytes: 80,
            limit_bytes: 64
        })
    ));
    let queue_counters = sender.counters();
    assert_eq!(queue_counters.rejected_frames, 1);
    assert_eq!(queue_counters.error_events, 1);
    assert_eq!(queue_counters.backlog_bytes, 32);
    assert!(queue_counters.backlog_bytes <= MAX_PREVIEW_MEMORY_BYTES);
    Ok(())
}

#[test]
fn settings_window_handles_preferences_popup_shortcuts_recovery_and_dialogs() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let state = isolated_state(&directory)?;
    let mut rt = mount_app_state((1100.0, 800.0), state);

    open_settings_from_palette(&mut rt, "settings: playback")?;
    assert!(rt.state.windows.menu_state().settings_open);
    rt.with_window("settings", |window| -> TestResult<()> {
        prepare_window(window, (760.0, 6000.0));
        assert_eq!(label(window, "settings-root").as_deref(), Some("Settings"));
        for group in PreferencesGroup::ALL {
            assert!(has_key(window, group.id()), "missing group {}", group.id());
        }
        for key in [
            "settings-content",
            "window-size-menu",
            "accumulation-menu",
            "fit-toggle",
            "developer-mode-toggle",
            "auto-setup-bench-toggle",
            "auto-setup-camera-toggle",
            "auto-setup-calibration-toggle",
            "auto-setup-wavegen-toggle",
            "auto-setup-scope-toggle",
            "darken-bench-displays-toggle",
            "bench-wavegen-sync-toggle",
            "settings-voice-commands-toggle",
            "settings-folder",
            "settings-copy-destination",
            "settings-reset-shortcuts",
            "settings-shortcut-toggle_playback",
            "settings-apply-bench-preset",
            "settings-reset-bench-preset",
            "settings-apply-needle-soft-limits",
            "settings-clear-needle-calibration",
            "settings-status",
        ] {
            assert!(has_key(window, key), "missing settings key {key}");
        }
        assert_eq!(
            element(window, "settings-group-playback")
                .and_then(|element| element.label)
                .as_deref(),
            Some("Playback shortcuts")
        );
        assert_eq!(
            window.state.settings.status().text(),
            "Showing Playback shortcuts settings."
        );

        let theme_before = window.state.settings.preferences().theme();
        click(window, "theme-light")?;
        assert_ne!(window.state.settings.preferences().theme(), theme_before);
        assert_eq!(
            window.state.settings.preferences().theme(),
            crate::rune_app::settings::ThemeMode::Light
        );
        click(window, "default-source-replay")?;
        assert_eq!(
            window.state.settings.preferences().default_source(),
            crate::rune_app::settings::DefaultSource::Replay
        );
        click(window, "window-size-menu")?;
        assert_eq!(
            window.state.settings.open_popup(),
            SettingsPopup::WindowSize
        );
        assert!(has_key(window, "settings-window-size-menu"));
        click(window, "window-size-compact")?;
        assert_eq!(window.state.settings.open_popup(), SettingsPopup::None);
        assert_eq!(
            window.state.settings.preferences().window_size(),
            crate::rune_app::settings::WindowSize::Compact
        );
        click(window, "accumulation-menu")?;
        assert!(has_key(window, "settings-accumulation-menu"));
        click(window, "accum-10")?;
        assert_eq!(window.state.settings.open_popup(), SettingsPopup::None);
        assert_eq!(window.state.settings.preferences().accumulation_ms(), 10);
        let fit_before = window.state.settings.preferences().fit_to_window();
        click(window, "fit-toggle")?;
        assert_eq!(
            window.state.settings.preferences().fit_to_window(),
            !fit_before
        );
        let developer_before = window.state.settings.preferences().developer_mode();
        click(window, "developer-mode-toggle")?;
        assert_eq!(
            window.state.settings.preferences().developer_mode(),
            !developer_before
        );
        let bench_before = window.state.settings.preferences().auto_setup_bench();
        click(window, "auto-setup-bench-toggle")?;
        assert_eq!(
            window.state.settings.preferences().auto_setup_bench(),
            !bench_before
        );
        let voice_before = window.state.settings.preferences().voice_commands();
        click(window, "settings-voice-commands-toggle")?;
        assert_eq!(
            window.state.settings.preferences().voice_commands(),
            !voice_before
        );
        click(window, "settings-shortcut-toggle_playback")?;
        assert!(
            window
                .state
                .settings
                .shortcut_capture()
                .is_listening_for(app_service_core::PlaybackAction::TogglePlayback)
        );
        press_key(
            window,
            KeyEvent {
                key: Key::Text(" ".to_owned()),
                mods: Mods::SHIFT,
            },
        );
        assert_eq!(
            window
                .state
                .settings
                .preferences()
                .playback_shortcuts()
                .bindings(app_service_core::PlaybackAction::TogglePlayback),
            ["shift-space"]
        );
        click(window, "settings-reset-shortcuts")?;
        assert_eq!(
            window.state.settings.preferences().playback_shortcuts(),
            &app_service_core::PlaybackShortcuts::default()
        );
        assert_eq!(
            window
                .state
                .settings
                .shortcut_capture()
                .message()
                .as_deref(),
            Some("Shortcuts reset.")
        );
        click(window, "settings-folder")?;
        assert!(matches!(
            window.file_dialog(),
            Some((rune::FileDialogKind::Folder, _))
        ));
        let chosen = directory.path().join("recordings");
        window
            .resolve_file_dialog(Some(chosen.clone()))
            .map_err(|error| std::io::Error::other(error.to_string()))?;
        window.frame(DT);
        assert_eq!(
            window.state.settings.preferences().output_dir(),
            chosen.to_string_lossy().as_ref()
        );
        Ok(())
    })
    .ok_or("settings window missing")??;

    let closed = rt.request_close_window("settings");
    assert!(closed);
    rt.frame(0.0);
    assert!(!rt.state.windows.is_surface_open(WindowSlot::Settings));
    assert!(!rt.state.windows.menu_state().settings_open);

    let recovery_dir = tempfile::tempdir()?;
    let recovery_path = recovery_dir.path().join("settings.conf");
    let original = b"output_dir=/capture\nbroken line\n";
    std::fs::write(&recovery_path, original)?;
    let mut recovery_state = isolated_state(&recovery_dir)?;
    recovery_state.settings = SettingsState::with_file_path(recovery_path.clone());
    let load_error = recovery_state
        .settings
        .load_from_path(recovery_path.clone());
    assert!(matches!(
        load_error,
        Err(SettingsLoadError::Malformed { line: 2, .. })
    ));
    let mut recovery_rt = mount_app_state((1100.0, 800.0), recovery_state);
    assert!(has_key(&recovery_rt, "alerts-tray"));
    open_settings_from_palette(&mut recovery_rt, "settings: startup")?;
    recovery_rt
        .with_window("settings", |window| -> TestResult<()> {
            prepare_window(window, (760.0, 6000.0));
            let banner =
                element(window, "settings-recovery-banner").ok_or("missing recovery banner")?;
            assert_eq!(banner.role, "alert");
            assert_eq!(banner.label.as_deref(), Some("Settings need attention"));
            assert!(!has_key(window, "settings-recovery-details"));
            click(window, "settings-recovery-details-toggle")?;
            let details =
                element(window, "settings-recovery-details").ok_or("missing recovery details")?;
            assert!(
                details
                    .text
                    .as_deref()
                    .is_some_and(|text| text.contains("expected key=value"))
            );
            click(window, "settings-recover-preferences")?;
            window.frame(DT);
            assert!(!has_key(window, "settings-recovery-banner"));
            assert!(
                window
                    .state
                    .settings
                    .status()
                    .text()
                    .contains("Settings recovered.")
            );
            assert!(!window.state.settings.recovery().is_present());
            Ok(())
        })
        .ok_or("recovery settings window missing")??;
    let backup = std::fs::read_dir(recovery_dir.path())?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .find(|path| path.extension().and_then(|extension| extension.to_str()) == Some("corrupt"))
        .ok_or("recovery backup missing")?;
    assert_eq!(std::fs::read(backup)?, original);
    Ok(())
}

#[test]
fn camera_controls_window_covers_configuration_hot_pixel_and_bench_setup() -> TestResult<()> {
    let mut rt = mount_spec((1100.0, 800.0))?;
    rt.state.hot_pixel_requested_generation = 7;
    push_configured_camera_snapshot(&mut rt, Some(hot_pixel_report_fixture()))?;
    click(&mut rt, "left-rail-tab-setup")?;
    assert!(has_key(&rt, "setup-pane"));
    assert!(has_key(&rt, "recording-context"));
    assert!(has_key(&rt, "recording-provenance"));
    click(&mut rt, "camera-controls")?;
    rt.with_window("camera-controls", |window| -> TestResult<()> {
        prepare_window(window, (1200.0, 5000.0));
        let root = element(window, "device-controls-root").ok_or("missing camera controls root")?;
        assert_eq!(root.role, "group");
        for key in [
            "dc-status",
            "dc-write-state",
            "dc-bias-rows",
            "dc-group-live",
            "dc-group-masks",
            "dc-group-open-time",
            "dc-group-presets",
            "dc-group-display",
            "dc-group-diagnostics",
            "dc-expert-raw-thresholds",
            "dc-x-mask-edit",
            "dc-y-mask-edit",
            "dc-pixel-mask-edit",
            "dc-apply-and-reconnect",
            "dc-stage-driver-defaults",
            "dc-preset-path",
            "dc-preset-save",
            "dc-preset-load",
            "display-mode-manual",
            "display-mode-automatic",
            "display-preset-balanced",
            "display-apply",
            "display-revert",
            "dc-hot-pixel-start",
            "dc-hot-pixel-stop",
            "dc-hot-pixel-clear",
            "dc-hot-pixel-copy",
            "dc-hot-pixel-status",
            "dc-hot-pixel-profile",
            "dc-calibration-destination",
            "dc-hot-pixel-calibrate-record",
            "dc-hot-pixel-calibrate-cancel",
            "dc-apply",
            "dc-revert",
            "dc-footer-state",
        ] {
            assert!(has_key(window, key), "missing camera controls key {key}");
        }
        assert_eq!(
            element(window, "dc-hot-pixel-candidate-0").map(|element| element.role),
            Some("switch")
        );
        assert!(!window.state.device_controls.expert_raw_thresholds);
        click(window, "dc-expert-raw-thresholds")?;
        assert!(window.state.device_controls.expert_raw_thresholds);

        let bias_id = BiasField::DiffOn.id().raw_value();
        let edit_key = format!("dc-bias-edit-{bias_id}");
        click(window, &edit_key)?;
        assert!(has_key(window, "dc-editor"));
        window.update(|_, tx| tx.focus("dc-editor", false));
        window.frame(0.0);
        press_key(
            window,
            KeyEvent {
                key: Key::Backspace,
                mods: Mods::NONE,
            },
        );
        press_key(
            window,
            KeyEvent {
                key: Key::Delete,
                mods: Mods::NONE,
            },
        );
        window.paste("77");
        window.frame(0.0);
        click(window, "dc-editor-submit")?;
        assert!(!has_key(window, "dc-editor"));
        assert_eq!(
            window
                .state
                .device_controls
                .configuration
                .configuration()
                .map(|configuration| configuration.biases.diff_on),
            Some(77)
        );
        click(window, "dc-revert")?;
        assert_eq!(
            window
                .state
                .device_controls
                .configuration
                .configuration()
                .map(|configuration| configuration.biases.diff_on),
            Some(DeviceSensorConfiguration::default().biases.diff_on)
        );

        click(window, "dc-hot-pixel-candidate-0")?;
        assert_eq!(window.state.device_controls.hot_pixel.selection.len(), 1);
        click(window, "dc-hot-pixel-clear")?;
        assert!(window.state.device_controls.hot_pixel.selection.is_empty());
        click(window, "dc-hot-pixel-copy")?;
        assert!(window.state.device_controls.last_copied.is_some());
        Ok(())
    })
    .ok_or("camera controls window missing")??;
    let closed = rt.request_close_window("camera-controls");
    assert!(closed);
    assert!(!rt.state.windows.is_surface_open(WindowSlot::CameraControls));
    Ok(())
}

#[test]
fn recording_context_provenance_and_about_windows_route_and_close() -> TestResult<()> {
    let mut rt = mount_spec(JOURNEY_SIZE)?;
    click(&mut rt, "left-rail-tab-setup")?;
    click(&mut rt, "recording-context")?;
    rt.with_window("recording-context", |window| -> TestResult<()> {
        prepare_window(window, (900.0, 3000.0));
        let root = element(window, "recording-context-root").ok_or("missing context root")?;
        assert_eq!(root.role, "application");
        assert_eq!(root.label.as_deref(), Some("Recording context"));
        for key in [
            "context-title",
            "context-scroll",
            "context-summary",
            "context-intent-1",
            "context-loading-group",
            "context-field-skin_sample",
            "context-save",
            "context-close",
        ] {
            assert!(has_key(window, key), "missing context key {key}");
        }
        click(window, "context-intent-1")?;
        assert_eq!(
            window.state.recording_context.draft().intent,
            RecordingIntent::ResearchDeclared
        );
        click(window, "context-loading-3")?;
        assert_eq!(
            window.state.recording_context.draft().loading,
            LoadingMode::Pressure
        );
        click(window, "context-close")?;
        assert_eq!(
            window.state.recording_context.close_prompt(),
            ClosePrompt::ConfirmDiscard
        );
        assert!(has_key(window, "context-discard-confirmation"));
        assert!(!has_key(window, "context-save"));
        click(window, "context-keep-editing")?;
        assert_eq!(
            window.state.recording_context.close_prompt(),
            ClosePrompt::None
        );
        assert!(has_key(window, "context-save"));
        click(window, "context-close")?;
        click(window, "context-discard")?;
        assert_eq!(
            window.state.recording_context.mode(),
            RecordingContextMode::Closed
        );
        Ok(())
    })
    .ok_or("recording context window missing")??;
    let closed = rt.request_close_window("recording-context");
    assert!(closed);
    rt.frame(0.0);
    assert!(
        !rt.state
            .windows
            .is_surface_open(WindowSlot::RecordingContext)
    );

    let mut inspector = AppState::default();
    inspector
        .recording_context
        .open_inspector(super::provenance_fixture());
    let mut inspector_rt = mount_app_state((1100.0, 800.0), inspector);
    inspector_rt.update(|state, tx| {
        windows::open_surface(state, tx, WindowSlot::RecordingContext);
    });
    inspector_rt.frame(0.0);
    assert!(
        inspector_rt
            .shared_window_keys()
            .iter()
            .any(|key| *key == "recording-context")
    );
    inspector_rt
        .with_window("recording-context", |window| -> TestResult<()> {
            prepare_window(window, (900.0, 3000.0));
            let root =
                element(window, "recording-context-root").ok_or("missing provenance root")?;
            assert_eq!(root.role, "application");
            assert_eq!(root.label.as_deref(), Some("Recording provenance"));
            for key in [
                "provenance-section-file",
                "provenance-section-declaration",
                "provenance-section-configuration",
                "provenance-section-validation",
                "provenance-section-legacy-declarations",
                "provenance-section-configuration-provenance",
                "provenance-section-inspection-notes",
                "provenance-bias-table",
                "context-copy-path",
                "context-copy",
                "context-close",
            ] {
                assert!(has_key(window, key), "missing provenance key {key}");
            }
            click(window, "context-copy-path")?;
            assert!(window.take_copy_request().is_some());
            click(window, "context-copy")?;
            assert!(window.take_copy_request().is_some());
            click(window, "context-close")?;
            assert_eq!(
                window.state.recording_context.mode(),
                RecordingContextMode::Closed
            );
            Ok(())
        })
        .ok_or("provenance window missing")??;
    let closed = inspector_rt.request_close_window("recording-context");
    assert!(closed);
    inspector_rt.frame(0.0);
    assert!(
        !inspector_rt
            .state
            .windows
            .is_surface_open(WindowSlot::RecordingContext)
    );

    click(&mut rt, "about-button")?;
    assert!(rt.shared_window_keys().iter().any(|key| *key == "about"));
    rt.with_window("about", |window| -> TestResult<()> {
        prepare_window(window, (600.0, 1200.0));
        let root = element(window, "about-root").ok_or("missing about root")?;
        assert_eq!(root.role, "group");
        assert_eq!(root.label.as_deref(), Some("About Prophesee Capture"));
        assert!(has_key(window, "about-metadata"));
        assert!(has_key(window, "about-credits"));
        assert!(window.elements().iter().any(|element| {
            element
                .text
                .as_deref()
                .is_some_and(|text| text.contains(env!("CARGO_PKG_VERSION")))
        }));
        assert!(window.elements().iter().any(|element| {
            element
                .text
                .as_deref()
                .is_some_and(|text| text.contains("Rune"))
        }));
        Ok(())
    })
    .ok_or("about window missing")??;
    let closed = rt.request_close_window("about");
    assert!(closed);
    rt.frame(0.0);
    assert!(!rt.state.windows.is_surface_open(WindowSlot::About));

    let mut dialog_rt = mount_spec(JOURNEY_SIZE)?;
    click(&mut dialog_rt, "open-recording-rail")?;
    assert!(matches!(
        dialog_rt.file_dialog(),
        Some((rune::FileDialogKind::Open, _))
    ));
    dialog_rt
        .resolve_file_dialog(None)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    dialog_rt.frame(DT);
    assert_eq!(
        dialog_rt.state.windows.last_dialog_purpose(),
        Some(crate::rune_app::dialogs::DialogPurpose::OpenRecording)
    );
    click(&mut dialog_rt, "left-rail-tab-setup")?;
    click(&mut dialog_rt, "recording-provenance")?;
    assert!(matches!(
        dialog_rt.file_dialog(),
        Some((rune::FileDialogKind::Open, _))
    ));
    dialog_rt
        .resolve_file_dialog(None)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    dialog_rt.frame(DT);
    assert_eq!(
        dialog_rt.state.windows.last_dialog_purpose(),
        Some(crate::rune_app::dialogs::DialogPurpose::InspectProvenance)
    );
    Ok(())
}

#[test]
fn shell_rails_focus_view_palette_and_inline_rename_cover_primary_window() -> TestResult<()> {
    let mut rt = mount_spec(JOURNEY_SIZE)?;
    assert!(has_key(&rt, "shell-left-rail"));
    assert!(has_key(&rt, "shell-right-rail"));

    click(&mut rt, "left-rail-collapse")?;
    assert!(has_key(&rt, "left-rail-collapsed"));
    assert!(!has_key(&rt, "shell-left-rail"));
    click(&mut rt, "left-rail-expand")?;
    assert!(has_key(&rt, "shell-left-rail"));
    click(&mut rt, "right-rail-collapse")?;
    assert!(has_key(&rt, "right-rail-collapsed"));
    assert!(!has_key(&rt, "shell-right-rail"));
    click(&mut rt, "right-rail-expand")?;
    assert!(has_key(&rt, "shell-right-rail"));

    let width_before = rt.state.shell.layout.left.width_rem;
    let (separator_x, separator_y) = rt
        .find("left-rail-resize")
        .ok_or("missing left separator")?;
    rt.pointer_move(separator_x, separator_y);
    rt.pointer_down(separator_x, separator_y);
    rt.pointer_move(separator_x + 48.0, separator_y);
    rt.pointer_up(separator_x + 48.0, separator_y);
    rt.frame(DT);
    assert!(rt.state.shell.layout.left.width_rem > width_before);

    focus_root(&mut rt)?;
    press_key(
        &mut rt,
        KeyEvent {
            key: Key::Text("/".to_owned()),
            mods: Mods::NONE,
        },
    );
    assert!(has_key(&rt, "command-palette"));
    for key in [
        "command-palette-backdrop",
        "command-palette-query",
        "command-palette-results-scroll",
        "command-palette-help",
        "palette-entry-0",
    ] {
        assert!(has_key(&rt, key), "missing palette key {key}");
    }
    type_text(&mut rt, "no-such-command");
    assert!(has_key(&rt, "command-palette-empty"));
    press_key(
        &mut rt,
        KeyEvent {
            key: Key::Escape,
            mods: Mods::NONE,
        },
    );
    assert!(!has_key(&rt, "command-palette"));

    click(&mut rt, "preview-focus-toggle")?;
    assert!(rt.state.shell.focus_view);
    assert!(!has_key(&rt, "capture-toolbar"));
    assert!(!has_key(&rt, "shell-left-rail"));
    assert!(!has_key(&rt, "shell-right-rail"));
    assert!(has_key(&rt, "preview-focus-exit"));
    assert!(has_key(&rt, "preview-root"));
    click(&mut rt, "preview-focus-exit")?;
    assert!(!rt.state.shell.focus_view);
    assert!(has_key(&rt, "capture-toolbar"));
    click(&mut rt, "preview-focus-toggle")?;
    focus_root(&mut rt)?;
    press_key(
        &mut rt,
        KeyEvent {
            key: Key::Escape,
            mods: Mods::NONE,
        },
    );
    assert!(!rt.state.shell.focus_view);
    assert!(has_key(&rt, "capture-toolbar"));

    assert_eq!(
        element(&rt, "recording-name-action").map(|element| element.role),
        Some("button")
    );
    click(&mut rt, "recording-name-action")?;
    assert!(has_key(&rt, "recording-name-input"));
    assert_eq!(
        element(&rt, "recording-name-input").map(|element| element.role),
        Some("textbox")
    );
    assert!(has_key(&rt, "recording-name-cancel"));
    assert!(
        rt.state
            .shell
            .rename
            .is_editing(RecordingRenameTarget::NextRecording)
    );
    click(&mut rt, "recording-name-cancel")?;
    assert!(!has_key(&rt, "recording-name-input"));
    assert!(
        !rt.state
            .shell
            .rename
            .is_editing(RecordingRenameTarget::NextRecording)
    );
    Ok(())
}

#[test]
fn centre_panes_support_split_add_remove_reorder_and_drag() -> TestResult<()> {
    let mut rt = mount_spec(JOURNEY_SIZE)?;
    focus_root(&mut rt)?;
    press_key(
        &mut rt,
        KeyEvent {
            key: Key::Text("/".to_owned()),
            mods: Mods::NONE,
        },
    );
    type_text(&mut rt, "split");
    press_key(
        &mut rt,
        KeyEvent {
            key: Key::Enter,
            mods: Mods::NONE,
        },
    );
    rt.frame(0.0);
    assert_eq!(rt.state.shell.centre_view, CentreView::Split);
    assert!(has_key(&rt, "centre-pane-view-strip"));
    assert!(has_key(&rt, "centre-pane-slot-events"));
    assert!(has_key(&rt, "centre-pane-slot-contact"));

    click(&mut rt, "centre-pane-add-needle")?;
    assert!(has_key(&rt, "centre-pane-slot-needle"));
    assert_eq!(
        rt.state.shell.centre_panes.split_slice(),
        &[
            CentrePaneKind::Events,
            CentrePaneKind::Contact,
            CentrePaneKind::Needle,
        ]
    );
    click(&mut rt, "centre-pane-remove-contact")?;
    assert!(!has_key(&rt, "centre-pane-slot-contact"));
    assert_eq!(
        rt.state.shell.centre_panes.split_slice(),
        &[CentrePaneKind::Events, CentrePaneKind::Needle]
    );
    click(&mut rt, "centre-pane-add-contact")?;
    assert_eq!(
        rt.state.shell.centre_panes.split_slice(),
        &[
            CentrePaneKind::Events,
            CentrePaneKind::Needle,
            CentrePaneKind::Contact,
        ]
    );

    rt.update(|state, _tx| {
        state.shell.begin_centre_pane_drag(CentrePaneKind::Contact);
        state.shell.drag_centre_pane_by(-480.0, 16.0);
        state.shell.hover_centre_pane_slot(CentrePaneKind::Events);
        assert!(state.shell.drop_centre_pane());
    });
    rt.frame(DT);
    assert_eq!(
        rt.state.shell.centre_panes.split_slice(),
        &[
            CentrePaneKind::Contact,
            CentrePaneKind::Events,
            CentrePaneKind::Needle,
        ]
    );
    click(&mut rt, "centre-pane-remove-needle")?;
    click(&mut rt, "centre-pane-remove-events")?;
    assert_eq!(rt.state.shell.centre_view, CentreView::Piezo);
    assert!(has_key(&rt, "centre-pane-slot-contact"));
    assert!(!has_key(&rt, "centre-pane-slot-events"));
    Ok(())
}

#[test]
fn alerts_droplets_and_danger_bench_alert_remain_non_layout_shifting() -> TestResult<()> {
    let mut baseline = Runtime::new(
        AppState::default(),
        shell::view,
        (1280.0, 900.0),
        Env::new(true, 1.0),
    );
    baseline.frame(0.0);
    assert!(!has_key(&baseline, "alerts-tray"));
    let (toolbar_before, _) = baseline
        .presented("capture-toolbar")
        .ok_or("toolbar not presented")?;
    assert_eq!(
        label(&baseline, "apparatus-evk4-preview").as_deref(),
        Some("EVK4 preview: Stopped")
    );
    assert_eq!(
        label(&baseline, "apparatus-piezo-contact").as_deref(),
        Some("Piezo contact: Unknown")
    );
    click(&mut baseline, "apparatus-evk4-preview")?;
    assert!(matches!(
        baseline.state.shell.take_commands().as_slice(),
        [ShellCommand::ConnectCamera]
    ));

    let mut alert_state = AppState::default();
    alert_state.shell.notifications = NotificationFeed {
        settings_warning: Some("Settings could not be saved".to_owned()),
        ..NotificationFeed::default()
    };
    let mut alert_rt = Runtime::new(
        alert_state,
        shell::view,
        (1280.0, 900.0),
        Env::new(true, 1.0),
    );
    alert_rt.frame(0.0);
    let (toolbar_after, _) = alert_rt
        .presented("capture-toolbar")
        .ok_or("alert toolbar not presented")?;
    let [before_x, before_y, before_width, before_height] = toolbar_before;
    let [after_x, after_y, after_width, after_height] = toolbar_after;
    assert!((before_x - after_x).abs() < 0.01);
    assert!((before_y - after_y).abs() < 0.01);
    assert!((before_width - after_width).abs() < 0.01);
    assert!((before_height - after_height).abs() < 0.01);
    assert!(has_key(&alert_rt, "alerts-tray"));
    assert!(has_key(&alert_rt, "alert-settings"));
    let settings_alert = element(&alert_rt, "alert-settings").ok_or("missing settings alert")?;
    assert_eq!(settings_alert.role, "alert");
    assert_eq!(
        settings_alert.label.as_deref(),
        Some("Settings need attention")
    );
    click(&mut alert_rt, "settings-warning-dismiss")?;
    assert!(!has_key(&alert_rt, "alert-settings"));

    let mut bench_state = AppState::default();
    bench_state.shell.notifications = NotificationFeed {
        bench_alert: Some(AlertState::danger(
            "Bench instruments need attention",
            "Waveform generator failed.",
        )),
        ..NotificationFeed::default()
    };
    let mut bench_rt = Runtime::new(
        bench_state,
        shell::view,
        (1280.0, 900.0),
        Env::new(true, 1.0),
    );
    bench_rt.frame(0.0);
    assert!(has_key(&bench_rt, "alerts-tray"));
    let bench_alert = element(&bench_rt, "alert-bench-instruments").ok_or("missing bench alert")?;
    assert_eq!(bench_alert.role, "alert");
    assert_eq!(
        bench_alert.label.as_deref(),
        Some("Bench instruments need attention")
    );
    click(&mut bench_rt, "diagnostics-bench-alert-dismiss")?;
    assert!(!has_key(&bench_rt, "alert-bench-instruments"));

    let mut warning_state = AppState::default();
    warning_state.shell.notifications = NotificationFeed {
        bench_alert: Some(AlertState::warning(
            "Bench instruments not connected",
            "Waveform generator is not connected on USB.",
        )),
        ..NotificationFeed::default()
    };
    let mut warning_rt = Runtime::new(
        warning_state,
        shell::view,
        (1280.0, 900.0),
        Env::new(true, 1.0),
    );
    warning_rt.frame(0.0);
    assert!(!has_key(&warning_rt, "alert-bench-instruments"));

    let mut piezo_state = AppState::default();
    piezo_state.shell.notifications = NotificationFeed {
        piezo_alert: Some(AlertState::danger(
            "Piezo contact failed",
            "Check the serial connection.",
        )),
        ..NotificationFeed::default()
    };
    let mut piezo_rt = Runtime::new(
        piezo_state,
        shell::view,
        (1280.0, 900.0),
        Env::new(true, 1.0),
    );
    piezo_rt.frame(0.0);
    let piezo_alert = element(&piezo_rt, "alert-piezo-contact").ok_or("missing piezo alert")?;
    assert_eq!(piezo_alert.role, "alert");
    click(&mut piezo_rt, "diagnostics-piezo-alert-dismiss")?;
    assert!(!has_key(&piezo_rt, "alert-piezo-contact"));
    Ok(())
}

fn droplet_popover_view(_: &(), cx: &mut rune::Cx<()>) -> rune::El {
    let ui = ui_style(cx.window_width(), true, UiThemeMode::System);
    let droplet = StatusDroplet::new(
        "evk4-droplet",
        "EVK4 preview",
        "EVK4",
        "Previewing",
        StatusTone::Active,
    )
    .with_detail_lines(vec!["EVK4 serial 42".to_owned()])
    .with_error("USB stalled")
    .with_action_hint("Click to pause")
    .with_hovered(true)
    .with_open_left(true);
    rune::col()
        .key("droplet-root")
        .w_full()
        .h_full()
        .child(status_droplet_expanded(
            &ui,
            &droplet,
            true,
            Some("Click to pause"),
            |_: &mut (), _: &mut Tx| {},
        ))
}

#[test]
fn droplet_popover_exposes_details_when_hovered() -> TestResult<()> {
    let mut rt = Runtime::new(
        (),
        droplet_popover_view,
        (1100.0, 900.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let droplet = rt
        .elements()
        .into_iter()
        .find(|element| element.key.as_deref() == Some("evk4-droplet"))
        .ok_or("missing droplet")?;
    assert_eq!(droplet.role, "button");
    assert_eq!(droplet.label.as_deref(), Some("EVK4 preview: Previewing"));
    let popover = rt
        .elements()
        .into_iter()
        .find(|element| element.key.as_deref() == Some("evk4-droplet-popover"))
        .ok_or("missing droplet popover")?;
    assert_eq!(popover.role, "tooltip");
    assert_eq!(popover.label.as_deref(), Some("EVK4 preview details"));
    let description = popover.description.as_deref().unwrap_or("");
    assert!(description.contains("EVK4 serial 42"));
    assert!(description.contains("USB stalled"));
    assert!(description.contains("Click to pause"));
    Ok(())
}

#[test]
fn camera_discovery_prompts_and_setup_pane_cover_hardware_states() -> TestResult<()> {
    let states = [
        (
            shell::CameraHardwareState::Searching,
            "Checking for Camera…",
            "EVK4 preview: Checking camera…",
            true,
        ),
        (
            shell::CameraHardwareState::Detected,
            "Connect Camera",
            "EVK4 preview: Camera detected",
            false,
        ),
        (
            shell::CameraHardwareState::Unsupported,
            "Connect Camera",
            "EVK4 preview: Unsupported camera",
            false,
        ),
        (
            shell::CameraHardwareState::NotFound,
            "Connect Camera",
            "EVK4 preview: Stopped",
            false,
        ),
        (
            shell::CameraHardwareState::Failed,
            "Connect Camera",
            "EVK4 preview: Camera check failed",
            false,
        ),
    ];
    for (camera_hardware, connect_label, droplet_label, searching) in states {
        let detail = format!("{} detail", camera_hardware.label());
        let hardware = HardwareSnapshot {
            camera_hardware,
            camera_label: "EVK4".to_owned(),
            camera_detail: detail.clone(),
            ..HardwareSnapshot::default()
        };
        let mut source_state = AppState::default();
        source_state.shell.hardware = hardware.clone();
        let mut source_rt = Runtime::new(
            source_state,
            shell::view,
            (1280.0, 900.0),
            Env::new(true, 1.0),
        );
        source_rt.frame(0.0);
        assert_eq!(
            label(&source_rt, "connect-camera").as_deref(),
            Some(connect_label)
        );
        assert_eq!(
            label(&source_rt, "apparatus-evk4-preview").as_deref(),
            Some(droplet_label)
        );
        let connect = element(&source_rt, "connect-camera").ok_or("missing connect button")?;
        assert_eq!(connect.disabled, searching);
        if !searching {
            click(&mut source_rt, "connect-camera")?;
            assert!(matches!(
                source_rt.state.shell.take_commands().as_slice(),
                [ShellCommand::ConnectCamera]
            ));
        }

        let mut setup_state = AppState::default();
        setup_state.shell.left_tab = LeftRailTab::Setup;
        setup_state.shell.hardware = hardware;
        let mut rt = Runtime::new(
            setup_state,
            shell::view,
            (1280.0, 900.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert!(has_key(&rt, "setup-pane"));
        assert!(
            rt.elements()
                .iter()
                .any(|element| element.text.as_deref() == Some(camera_hardware.label()))
        );
        assert!(
            rt.elements()
                .iter()
                .any(|element| element.text.as_deref() == Some(detail.as_str()))
        );
        assert!(has_key(&rt, "refresh-devices"));
    }
    let mut detected_state = AppState::default();
    detected_state.shell.left_tab = LeftRailTab::Setup;
    detected_state.shell.hardware = HardwareSnapshot {
        camera_hardware: shell::CameraHardwareState::Detected,
        camera_label: "EVK4".to_owned(),
        camera_detail: "SN-1".to_owned(),
        ..HardwareSnapshot::default()
    };
    let mut detected_rt = Runtime::new(
        detected_state,
        shell::view,
        (1280.0, 900.0),
        Env::new(true, 1.0),
    );
    detected_rt.frame(0.0);
    click(&mut detected_rt, "refresh-devices")?;
    assert!(matches!(
        detected_rt.state.shell.take_commands().as_slice(),
        [ShellCommand::ConnectCamera]
    ));
    Ok(())
}

#[test]
fn bench_recording_tiles_and_bench_setup_cards_toggle_and_open_settings() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let mut rt = mount_isolated(JOURNEY_SIZE, &directory)?;
    click(&mut rt, "left-rail-tab-bench")?;
    assert!(has_key(&rt, "bench-piezo-pane"));
    for key in [
        "reconnect-piezo",
        "bench-apply-wavegen",
        "bench-apply-scope",
        "recheck-usb-bench",
        "scope-channel-1",
        "scope-channel-2",
        "scope-channel-3",
        "scope-channel-4",
        "save-needle-calibration",
        "clear-needle-calibration",
    ] {
        assert!(has_key(&rt, key), "missing bench key {key}");
    }
    click(&mut rt, "scope-channel-2")?;
    assert_eq!(
        rt.state.settings.preferences().needle_scope_channel(),
        native_instruments::ScopeChannel::Two
    );

    open_settings_from_palette(&mut rt, "settings: bench")?;
    rt.with_window("settings", |window| -> TestResult<()> {
        prepare_window(window, (760.0, 6000.0));
        assert_eq!(
            window.state.settings.highlighted_group(),
            Some(PreferencesGroup::BenchInstruments)
        );
        for key in [
            "settings-group-bench",
            "auto-setup-bench-toggle",
            "auto-setup-camera-toggle",
            "auto-setup-calibration-toggle",
            "auto-setup-wavegen-toggle",
            "auto-setup-scope-toggle",
            "darken-bench-displays-toggle",
            "bench-wavegen-function-group",
            "bench-wavegen-sync-toggle",
            "settings-apply-bench-preset",
            "settings-reset-bench-preset",
        ] {
            assert!(has_key(window, key), "missing bench settings key {key}");
        }
        let bench_before = window.state.settings.preferences().auto_setup_bench();
        click(window, "auto-setup-bench-toggle")?;
        assert_eq!(
            window.state.settings.preferences().auto_setup_bench(),
            !bench_before
        );
        click(window, "auto-setup-bench-toggle")?;
        assert_eq!(
            window.state.settings.preferences().auto_setup_bench(),
            bench_before
        );
        Ok(())
    })
    .ok_or("bench settings window missing")??;
    assert!(rt.request_close_window("settings"));
    rt.frame(0.0);

    assert!(has_key(&rt, "recording-auto-setup-toggle"));
    assert!(has_key(&rt, "recording-auto-connect-toggle"));
    assert!(has_key(&rt, "recording-bench-toggle"));
    assert!(has_key(&rt, "recording-voice-toggle"));
    assert!(!has_key(&rt, "recording-auto-calibrate-toggle"));
    assert!(!has_key(&rt, "recording-auto-wavegen-toggle"));
    assert!(!has_key(&rt, "recording-auto-scope-toggle"));
    assert!(!has_key(&rt, "recording-bench-settings"));
    assert!(!rt.state.settings.preferences().auto_setup_bench());

    click(&mut rt, "recording-auto-setup-toggle")?;
    assert!(rt.state.settings.preferences().auto_setup_bench());
    assert!(has_key(&rt, "recording-auto-calibrate-toggle"));
    assert!(has_key(&rt, "recording-auto-wavegen-toggle"));
    assert!(has_key(&rt, "recording-auto-scope-toggle"));
    assert!(has_key(&rt, "recording-bench-settings"));
    assert!(rt.elements().iter().any(|element| {
        element
            .text
            .as_deref()
            .is_some_and(|text| text.contains("Bench setup:"))
    }));
    let scope_before = rt.state.settings.preferences().auto_setup_scope();
    click(&mut rt, "recording-auto-scope-toggle")?;
    assert_eq!(
        rt.state.settings.preferences().auto_setup_scope(),
        !scope_before
    );
    click(&mut rt, "recording-bench-settings")?;
    assert!(rt.shared_window_keys().iter().any(|key| *key == "settings"));
    rt.with_window("settings", |window| -> TestResult<()> {
        prepare_window(window, (760.0, 6000.0));
        assert_eq!(
            window.state.settings.highlighted_group(),
            Some(PreferencesGroup::BenchInstruments)
        );
        Ok(())
    })
    .ok_or("bench preset settings window missing")??;
    assert!(rt.request_close_window("settings"));
    rt.frame(0.0);

    assert!(has_key(&rt, "recording-amplifier-status"));
    assert!(!has_key(&rt, "recording-shaker-amplifier-toggle"));
    assert!(rt.elements().iter().any(|element| {
        element
            .text
            .as_deref()
            .is_some_and(|text| text.contains("Output status unknown"))
    }));
    let hardware = &rt.state.shell.hardware;
    assert_eq!(
        hardware.amplifier_output_state().caption(),
        "Output status unknown — no wavegen OUTPut readback."
    );
    let mut observed = hardware.clone();
    observed.wavegen_output_on = Some(true);
    assert_eq!(
        observed.amplifier_output_state().caption(),
        "Output ON — confirmed by wavegen OUTPut readback."
    );
    observed.wavegen_output_on = Some(false);
    assert_eq!(
        observed.amplifier_output_state().caption(),
        "Output OFF — confirmed by wavegen OUTPut readback."
    );
    Ok(())
}

#[test]
fn rerun_voice_mcp_and_agent_state_integration_use_bridge_hooks() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let mut rt = mount_isolated(JOURNEY_SIZE, &directory)?;
    install_test_supervisor(&mut rt)?;
    click(&mut rt, "connect-camera")?;
    push_running_snapshot(
        &mut rt,
        Source::Camera,
        1,
        1,
        false,
        wire::RecordingPhase::Idle,
        false,
        None,
        true,
    );
    let snapshot = rt.state.agent_snapshot().ok_or("missing agent snapshot")?;
    assert_eq!(snapshot.diagnostic_sequence, Some(1));
    assert_eq!(snapshot.session_generation, Some(1));
    assert!(!snapshot.stale);
    assert!(snapshot.snapshot.preview.sequence.is_some());

    rt.state
        .submit_agent_command(app_service_core::ServiceCommand::PausePreview, None)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    rt.frame(DT);
    assert_eq!(
        sent_command_kinds(&mut rt)?,
        vec![CommandKind::PausePreview]
    );
    push_running_snapshot(
        &mut rt,
        Source::Camera,
        1,
        2,
        true,
        wire::RecordingPhase::Idle,
        false,
        None,
        true,
    );
    rt.state
        .submit_bridge_tool_call("resume_preview", None)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    rt.frame(DT);
    assert_eq!(
        sent_command_kinds(&mut rt)?,
        vec![CommandKind::ResumePreview]
    );
    let empty_socket = std::path::PathBuf::new();
    let agent_error = rt.state.start_agent_bridge(empty_socket);
    assert!(matches!(
        agent_error,
        Err(BridgeError::Agent(AgentBridgeError::EmptySocketPath))
    ));
    assert!(!rt.state.bridge().agent_bridge_active());

    assert!(rt.state.settings.preferences().voice_commands());
    assert!(rt.state.bridge().settings().voice_commands);
    rt.state
        .submit_voice_transcript("please start recording")
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    rt.frame(DT);
    assert!(
        rt.state
            .bridge()
            .status_line()
            .contains("Voice input ignored")
    );
    click(&mut rt, "recording-voice-toggle")?;
    assert!(!rt.state.settings.preferences().voice_commands());
    assert!(!rt.state.bridge().settings().voice_commands);
    click(&mut rt, "recording-voice-toggle")?;
    assert!(rt.state.settings.preferences().voice_commands());
    assert!(rt.state.bridge().settings().voice_commands);
    assert!(rt.state.voice_listener_snapshot().window_active);
    rt.window_focus(false);
    assert!(!rt.state.voice_listener_snapshot().window_active);
    rt.window_focus(true);
    assert!(rt.state.voice_listener_snapshot().window_active);
    let queued = rt
        .state
        .bridge_mut()
        .queue_voice_transcript("start recording".to_owned());
    assert!(matches!(
        queued,
        Err(BridgeError::Voice(VoiceError::NotRunning))
    ));
    Ok(())
}

#[test]
fn clean_close_and_quit_shutdown_gate_journeys() -> TestResult<()> {
    let mut close_rt = mount_app((1100.0, 800.0));
    let response = close_rt.request_close();
    assert_eq!(response, rune::CloseResponse::Defer);
    close_rt.frame(0.0);
    assert_eq!(
        close_rt.state.shutdown_outcome(),
        Some(ShutdownOutcome::Approved)
    );
    assert!(matches!(
        close_rt.take_shell_request(),
        Some(Shell::Close | Shell::Quit)
    ));

    let mut quit_rt = mount_app((1100.0, 800.0));
    assert!(quit_rt.state.windows.primary_ready);
    let response = quit_rt.request_quit(rune::QuitReason::User);
    assert_eq!(response, rune::QuitResponse::Defer);
    quit_rt.frame(0.0);
    assert_eq!(
        quit_rt.state.shutdown_outcome(),
        Some(ShutdownOutcome::Approved)
    );
    assert!(matches!(
        quit_rt.take_shell_request(),
        Some(Shell::Close | Shell::Quit)
    ));

    let mut recording_rt = mount_spec(JOURNEY_SIZE)?;
    install_test_supervisor(&mut recording_rt)?;
    click(&mut recording_rt, "source-synthetic")?;
    click(&mut recording_rt, "primary-capture")?;
    push_running_snapshot(
        &mut recording_rt,
        Source::Synthetic,
        1,
        1,
        false,
        wire::RecordingPhase::Idle,
        false,
        None,
        false,
    );
    click(&mut recording_rt, "record-toggle")?;
    push_running_snapshot(
        &mut recording_rt,
        Source::Synthetic,
        1,
        2,
        false,
        wire::RecordingPhase::Recording,
        false,
        Some("/tmp/trial.mcap"),
        false,
    );
    assert_eq!(
        recording_rt.state.shell.recording.phase,
        Some(RecordingPhase::Recording)
    );
    click(&mut recording_rt, "close-window-button")?;
    assert!(recording_rt.state.shell.close.blocks_actions());
    assert!(recording_rt.state.bridge().admission_closed());
    assert!(recording_rt.take_shell_request().is_none());
    let mut completed = recording_rt
        .state
        .bridge()
        .supervisor_snapshot()
        .as_ref()
        .clone();
    completed.phase = SupervisorPhase::Completed;
    completed.message = "Stopped.".to_owned();
    push_snapshot(&mut recording_rt, completed);
    assert_eq!(
        recording_rt.state.shutdown_outcome(),
        Some(ShutdownOutcome::Approved)
    );
    assert!(recording_rt.state.shell.close.is_closed());
    assert_eq!(recording_rt.take_shell_request(), Some(Shell::Close));

    let mut quit_gate = mount_spec(JOURNEY_SIZE)?;
    install_test_supervisor(&mut quit_gate)?;
    click(&mut quit_gate, "source-synthetic")?;
    click(&mut quit_gate, "primary-capture")?;
    push_running_snapshot(
        &mut quit_gate,
        Source::Synthetic,
        1,
        1,
        false,
        wire::RecordingPhase::Idle,
        false,
        None,
        false,
    );
    click(&mut quit_gate, "record-toggle")?;
    push_running_snapshot(
        &mut quit_gate,
        Source::Synthetic,
        1,
        2,
        false,
        wire::RecordingPhase::Recording,
        false,
        Some("/tmp/trial.mcap"),
        false,
    );
    click(&mut quit_gate, "quit-button")?;
    assert!(quit_gate.state.shell.close.blocks_actions());
    assert!(quit_gate.state.bridge().admission_closed());
    assert!(quit_gate.take_shell_request().is_none());
    let mut quit_completed = quit_gate
        .state
        .bridge()
        .supervisor_snapshot()
        .as_ref()
        .clone();
    quit_completed.phase = SupervisorPhase::Completed;
    quit_completed.message = "Stopped.".to_owned();
    push_snapshot(&mut quit_gate, quit_completed);
    assert_eq!(
        quit_gate.state.shutdown_outcome(),
        Some(ShutdownOutcome::Approved)
    );
    assert_eq!(quit_gate.take_shell_request(), Some(Shell::Quit));

    let mut expired_gate = mount_spec(JOURNEY_SIZE)?;
    install_test_supervisor(&mut expired_gate)?;
    click(&mut expired_gate, "source-synthetic")?;
    click(&mut expired_gate, "primary-capture")?;
    push_running_snapshot(
        &mut expired_gate,
        Source::Synthetic,
        1,
        1,
        false,
        wire::RecordingPhase::Idle,
        false,
        None,
        false,
    );
    let action = expired_gate
        .state
        .request_shutdown(ShutdownIntent::CloseWindow, 0.0);
    assert_eq!(action, ShutdownAction::Wait);
    assert!(expired_gate.state.bridge().admission_closed());
    assert!(expired_gate.take_shell_request().is_none());
    let rejected = expired_gate.state.bridge_mut().poll_shutdown(8.0);
    assert_eq!(
        rejected,
        ShutdownAction::Rejected(ShutdownRejection::DeadlineExpired)
    );
    assert_eq!(expired_gate.state.shutdown_outcome(), None);
    assert!(!expired_gate.state.bridge().admission_closed());
    assert!(
        expired_gate
            .state
            .bridge()
            .status_line()
            .contains("Close cancelled")
    );
    assert_eq!(
        expired_gate.state.bridge().supervisor_snapshot().phase,
        SupervisorPhase::Stopping
    );
    Ok(())
}

#[test]
fn opening_recording_during_active_session_stops_first_then_replays() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("switch.mcap");
    std::fs::write(&path, b"")?;
    let mut rt = mount_spec(JOURNEY_SIZE)?;
    install_test_supervisor(&mut rt)?;
    click(&mut rt, "primary-capture")?;
    push_running_snapshot(
        &mut rt,
        Source::Camera,
        1,
        1,
        false,
        wire::RecordingPhase::Idle,
        false,
        None,
        true,
    );
    assert!(rt.state.shell.camera_running());

    click(&mut rt, "open-recording-rail")?;
    rt.resolve_file_dialog(Some(path.clone()))
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    rt.frame(DT);
    rt.frame(0.0);
    assert_eq!(
        rt.state.bridge().supervisor_snapshot().phase,
        SupervisorPhase::Stopping
    );
    assert!(matches!(
        rt.state.shell.pending_launch,
        Some(shell::PendingLaunch::Replay(_))
    ));
    assert_eq!(rt.state.shell.selected_source(), CaptureSource::Replay);
    assert_eq!(rt.state.shell.session_source(), CaptureSource::Camera);
    assert_eq!(
        rt.state.bridge().replay_source_path().as_deref(),
        None,
        "replay must not bind before the active session is terminal"
    );

    let status_before = rt.state.bridge().status_line().to_owned();
    rt.frame(DT);
    assert_eq!(
        rt.state.bridge().supervisor_snapshot().phase,
        SupervisorPhase::Stopping
    );
    assert!(rt.state.shell.pending_launch.is_some());
    assert_eq!(rt.state.bridge().status_line(), status_before);

    let mut completed = rt.state.bridge().supervisor_snapshot().as_ref().clone();
    completed.phase = SupervisorPhase::Completed;
    completed.message = "Stopped.".to_owned();
    completed.completion_reason = Some(crate::rune_app::bridge::CompletionReason::OperatorStop);
    push_snapshot(&mut rt, completed);
    rt.frame(0.0);
    let snapshot = rt.state.bridge().supervisor_snapshot();
    assert_eq!(snapshot.phase, SupervisorPhase::Starting);
    assert_eq!(snapshot.source, Some(Source::Replay));
    assert_eq!(
        rt.state.bridge().replay_source_path().as_deref(),
        Some(path.as_path())
    );
    assert!(rt.state.shell.pending_launch.is_none());
    assert_eq!(rt.state.shell.selected_source(), CaptureSource::Replay);
    assert_eq!(
        rt.state.shell.replay.loaded_path.as_deref(),
        Some(path.as_path())
    );
    push_running_snapshot(
        &mut rt,
        Source::Replay,
        2,
        1,
        false,
        wire::RecordingPhase::Idle,
        false,
        None,
        false,
    );
    assert!(matches!(
        rt.state.shell.session.phase(),
        SessionPhase::Running
    ));
    assert_eq!(rt.state.shell.session_source(), CaptureSource::Replay);
    Ok(())
}

#[test]
fn pending_open_supersedes_older_request_and_recording_blocks_open() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let first = directory.path().join("first.mcap");
    let second = directory.path().join("second.mcap");
    std::fs::write(&first, b"")?;
    std::fs::write(&second, b"")?;
    let mut rt = mount_spec(JOURNEY_SIZE)?;
    install_test_supervisor(&mut rt)?;
    click(&mut rt, "primary-capture")?;
    push_running_snapshot(
        &mut rt,
        Source::Camera,
        1,
        1,
        false,
        wire::RecordingPhase::Idle,
        false,
        None,
        true,
    );
    click(&mut rt, "open-recording-rail")?;
    rt.resolve_file_dialog(Some(first.clone()))
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    rt.frame(DT);
    rt.frame(0.0);
    assert!(matches!(
        rt.state.shell.pending_launch,
        Some(shell::PendingLaunch::Replay(ref request)) if request.path == first
    ));
    click(&mut rt, "open-recording-rail")?;
    rt.resolve_file_dialog(Some(second.clone()))
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    rt.frame(DT);
    rt.frame(0.0);
    assert!(matches!(
        rt.state.shell.pending_launch,
        Some(shell::PendingLaunch::Replay(ref request)) if request.path == second
    ));
    let mut completed = rt.state.bridge().supervisor_snapshot().as_ref().clone();
    completed.phase = SupervisorPhase::Completed;
    completed.message = "Stopped.".to_owned();
    completed.completion_reason = Some(crate::rune_app::bridge::CompletionReason::NaturalEnd);
    push_snapshot(&mut rt, completed);
    rt.frame(0.0);
    assert_eq!(
        rt.state.bridge().replay_source_path().as_deref(),
        Some(second.as_path())
    );
    assert_eq!(
        rt.state.shell.replay.loaded_path.as_deref(),
        Some(second.as_path())
    );

    let mut recording = mount_spec(JOURNEY_SIZE)?;
    install_test_supervisor(&mut recording)?;
    click(&mut recording, "primary-capture")?;
    push_running_snapshot(
        &mut recording,
        Source::Camera,
        1,
        1,
        false,
        wire::RecordingPhase::Recording,
        false,
        Some("/tmp/active.mcap"),
        true,
    );
    assert_eq!(
        recording.state.shell.recording.phase,
        Some(RecordingPhase::Recording)
    );
    click(&mut recording, "open-recording-rail")?;
    assert!(
        recording.file_dialog().is_none(),
        "recording-active open must be rejected before opening a file dialog"
    );
    assert!(recording.state.shell.pending_launch.is_none());

    let mut completed = recording
        .state
        .bridge()
        .supervisor_snapshot()
        .as_ref()
        .clone();
    completed.phase = SupervisorPhase::Completed;
    completed.message = "Stopped.".to_owned();
    push_snapshot(&mut recording, completed);
    let status_before = recording.state.bridge().status_line().to_owned();
    let stopped = recording.state.bridge_mut().stop_source()?;
    assert!(!stopped);
    assert_eq!(recording.state.bridge().status_line(), status_before);
    Ok(())
}

struct TestWavegenLink {
    writes: Arc<Mutex<Vec<String>>>,
    function: String,
    frequency: String,
    voltage: String,
    offset: String,
    phase: String,
    output_on: bool,
    sync_on: bool,
    display_on: bool,
}

impl TestWavegenLink {
    fn new(writes: Arc<Mutex<Vec<String>>>) -> Self {
        Self {
            writes,
            function: "SINusoid".to_owned(),
            frequency: "0.5".to_owned(),
            voltage: "0.36".to_owned(),
            offset: "0.18".to_owned(),
            phase: "0".to_owned(),
            output_on: false,
            sync_on: false,
            display_on: true,
        }
    }
}

impl native_instruments::InstrumentLink for TestWavegenLink {
    fn query(&mut self, command: &str) -> Result<String, native_instruments::InstrumentError> {
        match command {
            "*IDN?" => Ok("Keysight Technologies,33521A,MY50002254,1.0".to_owned()),
            "FUNCtion?" => Ok(self.function.clone()),
            "FREQuency?" => Ok(self.frequency.clone()),
            "VOLTage?" => Ok(self.voltage.clone()),
            "VOLTage:OFFSet?" => Ok(self.offset.clone()),
            "PHASe?" => Ok(self.phase.clone()),
            "OUTPut?" => Ok(if self.output_on { "1" } else { "0" }.to_owned()),
            "OUTPut:SYNC?" => Ok(if self.sync_on { "1" } else { "0" }.to_owned()),
            "DISPlay?" => Ok(if self.display_on { "1" } else { "0" }.to_owned()),
            "SYSTem:ERRor?" => Ok("+0,No error".to_owned()),
            other => Err(native_instruments::InstrumentError::BulkIn {
                context: "unexpected wavegen query".to_owned(),
                source: other.to_owned(),
            }),
        }
    }

    fn write(&mut self, command: &str) -> Result<(), native_instruments::InstrumentError> {
        self.writes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(command.to_owned());
        if command == "*CLS" {
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("DISPlay ") {
            self.display_on = value.eq_ignore_ascii_case("ON") || value == "1";
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("FUNCtion ") {
            self.function = value.to_owned();
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("FREQuency ") {
            self.frequency = value.to_owned();
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("VOLTage:OFFSet ") {
            self.offset = value.to_owned();
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("VOLTage ") {
            self.voltage = value.to_owned();
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("PHASe ") {
            self.phase = value.to_owned();
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("OUTPut:SYNC ") {
            self.sync_on = value.eq_ignore_ascii_case("ON") || value == "1";
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("OUTPut ") {
            self.output_on = value.eq_ignore_ascii_case("ON") || value == "1";
            return Ok(());
        }
        Ok(())
    }
}

struct TestScopeLink {
    writes: Arc<Mutex<Vec<String>>>,
    ch4_display_on: bool,
    ch4_scale: String,
    ch4_coupling: String,
    timebase_scale: String,
    waveform_intensity: u64,
    labels_on: bool,
    fail_display_off: bool,
    mean_voltage_v: f64,
    peak_to_peak_voltage_v: f64,
}

impl TestScopeLink {
    fn new(writes: Arc<Mutex<Vec<String>>>) -> Self {
        Self {
            writes,
            ch4_display_on: true,
            ch4_scale: "0.2".to_owned(),
            ch4_coupling: "DC".to_owned(),
            timebase_scale: "0.5".to_owned(),
            waveform_intensity: 75,
            labels_on: true,
            fail_display_off: false,
            mean_voltage_v: 0.17,
            peak_to_peak_voltage_v: 0.35,
        }
    }
}

impl native_instruments::InstrumentLink for TestScopeLink {
    fn query(&mut self, command: &str) -> Result<String, native_instruments::InstrumentError> {
        match command {
            "*IDN?" => Ok("Keysight Technologies,DSO-X 2024A,MY51290250,1.0".to_owned()),
            ":CHANnel4:DISPlay?" => Ok(if self.ch4_display_on { "1" } else { "0" }.to_owned()),
            ":CHANnel4:SCALe?" => Ok(self.ch4_scale.clone()),
            ":CHANnel4:COUPling?" => Ok(self.ch4_coupling.clone()),
            ":TIMebase:SCALe?" => Ok(self.timebase_scale.clone()),
            ":DISPlay:INTensity:WAVeform?" => Ok(self.waveform_intensity.to_string()),
            ":DISPlay:LABel?" => Ok(if self.labels_on { "1" } else { "0" }.to_owned()),
            ":MEASure:VAVerage? CHANnel4" => Ok(self.mean_voltage_v.to_string()),
            ":MEASure:VPP? CHANnel4" => Ok(self.peak_to_peak_voltage_v.to_string()),
            other => Err(native_instruments::InstrumentError::BulkIn {
                context: "unexpected scope query".to_owned(),
                source: other.to_owned(),
            }),
        }
    }

    fn write(&mut self, command: &str) -> Result<(), native_instruments::InstrumentError> {
        self.writes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(command.to_owned());
        if let Some(value) = command.strip_prefix(":DISPlay:INTensity:WAVeform ") {
            if value == "0" && self.fail_display_off {
                return Err(native_instruments::InstrumentError::BulkOut {
                    context: "injected scope display failure".to_owned(),
                    source: "intensity command rejected".to_owned(),
                });
            }
            self.waveform_intensity = value.parse().unwrap_or(self.waveform_intensity);
            return Ok(());
        }
        if let Some(value) = command.strip_prefix(":DISPlay:LABel ") {
            self.labels_on = value.eq_ignore_ascii_case("ON") || value == "1";
            return Ok(());
        }
        if let Some(value) = command.strip_prefix(":CHANnel4:DISPlay ") {
            self.ch4_display_on = value.eq_ignore_ascii_case("ON") || value == "1";
            return Ok(());
        }
        if let Some(value) = command.strip_prefix(":CHANnel4:SCALe ") {
            self.ch4_scale = value.to_owned();
            return Ok(());
        }
        if let Some(value) = command.strip_prefix(":TIMebase:SCALe ") {
            self.timebase_scale = value.to_owned();
            return Ok(());
        }
        Ok(())
    }
}

fn wait_for_bench(
    rt: &mut Runtime<AppState>,
    label: &str,
    predicate: impl Fn(&ServiceBridge) -> bool,
) -> TestResult<()> {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let seen = rt.state.bridge().test_bench_published_sequence();
        rt.frame(DT);
        if predicate(rt.state.bridge()) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(std::io::Error::other(format!(
                "timed out waiting for bench update {label}: update={:?} preparation={:?} status={}",
                rt.state.bridge().bench_update(),
                rt.state.bridge().bench_preparation(),
                rt.state.bridge().status_line()
            ))
            .into());
        }
        rt.state
            .bridge()
            .test_wait_bench_published_after(seen, Duration::from_millis(800))
            .map_err(std::io::Error::other)?;
    }
}

fn mount_bench_app(
    directory: &TempDir,
    darken: bool,
    wavegen: Option<Box<dyn native_instruments::InstrumentLink>>,
    scope: Option<Box<dyn native_instruments::InstrumentLink>>,
) -> TestResult<Runtime<AppState>> {
    let mut state = isolated_state(directory)?;
    state
        .settings
        .apply_command_in_memory(SettingsCommand::SetAutoSetupBench(true))
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    if darken {
        state
            .settings
            .apply_command_in_memory(SettingsCommand::SetDarkenBenchDisplays(true))
            .map_err(|error| std::io::Error::other(error.to_string()))?;
    }
    let mut rt = mount_app_state((1200.0, 900.0), state);
    rt.state
        .bridge_mut()
        .test_install_bench_links(wavegen, scope)
        .map_err(std::io::Error::other)?;
    install_test_supervisor(&mut rt)?;
    Ok(rt)
}

#[test]
fn bench_auto_setup_stages_persisted_preset_with_output_off() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let mut rt = mount_bench_app(
        &directory,
        false,
        Some(Box::new(TestWavegenLink::new(Arc::clone(&wavegen_writes)))),
        Some(Box::new(TestScopeLink::new(Arc::clone(&scope_writes)))),
    )?;
    wait_for_bench(&mut rt, "staged setup", |bridge| {
        let update = bridge.bench_update();
        update.applied_targets == native_instruments::BenchInstrumentTargets::Both
            && matches!(
                update.wavegen_setup,
                native_instruments::InstrumentSetupState::Staged { .. }
            )
            && matches!(
                update.scope_setup,
                native_instruments::InstrumentSetupState::Staged { .. }
            )
    })?;
    let update = rt.state.bridge().bench_update().clone();
    assert_eq!(
        update.applied_targets,
        native_instruments::BenchInstrumentTargets::Both
    );
    assert_eq!(
        update.applied_preset,
        Some(native_instruments::BenchPreset::default())
    );
    assert_eq!(
        update
            .wavegen_snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.get(
                &native_instruments::AttributeId::WaveformGenerator(
                    native_instruments::WavegenAttribute::OutputOn
                )
            )),
        Some(&native_instruments::InstrumentValue::Bool(false))
    );
    let hardware = rt.state.shell.hardware.clone();
    assert_eq!(hardware.targets, shell::BenchTargets::both());
    assert!(matches!(
        hardware.wavegen_setup,
        shell::InstrumentSetupState::Staged { .. }
    ));
    assert!(matches!(
        hardware.scope_setup,
        shell::InstrumentSetupState::Staged { .. }
    ));
    assert_eq!(hardware.wavegen_output_on, Some(false));
    assert_eq!(
        hardware.wavegen_summary,
        native_instruments::BenchPreset::default().wavegen.summary()
    );
    assert_eq!(
        hardware.scope_summary,
        native_instruments::BenchPreset::default().scope.summary()
    );
    assert!(rt.elements().iter().any(|element| {
        element
            .text
            .as_deref()
            .is_some_and(|text| text.contains("Output OFF — confirmed by wavegen OUTPut readback"))
    }));
    let wavegen = wavegen_writes.lock().expect("wavegen write log").clone();
    for expected in [
        "OUTPut:SYNC OFF",
        "OUTPut OFF",
        "FUNCtion SINusoid",
        "FREQuency 0.5",
        "VOLTage 0.36",
        "VOLTage:OFFSet 0.18",
    ] {
        assert!(
            wavegen.iter().any(|command| command == expected),
            "missing wavegen command {expected}: {wavegen:?}"
        );
    }
    assert!(
        !wavegen.iter().any(|command| command == "OUTPut ON"),
        "staging must keep wavegen output off: {wavegen:?}"
    );
    let scope = scope_writes.lock().expect("scope write log").clone();
    assert!(scope.iter().any(|command| command == ":CHANnel4:SCALe 0.2"));
    assert!(scope.iter().any(|command| command == ":TIMebase:SCALe 0.5"));
    Ok(())
}

#[test]
fn prepared_recording_darkens_arms_starts_and_stop_keeps_output_on() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let mut rt = mount_bench_app(
        &directory,
        true,
        Some(Box::new(TestWavegenLink::new(Arc::clone(&wavegen_writes)))),
        Some(Box::new(TestScopeLink::new(Arc::clone(&scope_writes)))),
    )?;
    wait_for_bench(&mut rt, "staged setup", |bridge| {
        let update = bridge.bench_update();
        matches!(
            update.wavegen_setup,
            native_instruments::InstrumentSetupState::Staged { .. }
        ) && matches!(
            update.scope_setup,
            native_instruments::InstrumentSetupState::Staged { .. }
        )
    })?;

    click(&mut rt, "primary-capture")?;
    push_running_snapshot(
        &mut rt,
        Source::Camera,
        1,
        1,
        false,
        wire::RecordingPhase::Idle,
        false,
        None,
        true,
    );
    assert!(rt.state.shell.camera_running());

    click(&mut rt, "record-toggle")?;
    wait_for_bench(&mut rt, "prepared recording start", |bridge| {
        matches!(
            bridge.service_state().recording_phase,
            app_service_core::RecordingPhase::Starting { .. }
        )
    })?;
    assert_eq!(
        sent_command_kinds(&mut rt)?,
        vec![CommandKind::StartRecording]
    );
    let update = rt.state.bridge().bench_update().clone();
    assert!(matches!(
        update.wavegen_setup,
        native_instruments::InstrumentSetupState::Armed { .. }
    ));
    assert_eq!(
        update.wavegen_display,
        native_instruments::InstrumentDisplayState::DarkConfirmed
    );
    assert_eq!(
        update.scope_display,
        native_instruments::InstrumentDisplayState::BlankedConfirmed
    );
    assert_eq!(rt.state.bridge().bench_output_on(), Some(true));
    assert_eq!(rt.state.shell.hardware.wavegen_output_on, Some(true));
    assert!(rt.elements().iter().any(|element| {
        element
            .text
            .as_deref()
            .is_some_and(|text| text.contains("Output ON — confirmed by wavegen OUTPut readback"))
    }));

    let writes_before_restore = wavegen_writes.lock().expect("wavegen write log").clone();
    let display_off_pos = writes_before_restore
        .iter()
        .position(|command| command == "DISPlay OFF")
        .expect("wavegen display must darken");
    let output_on_pos = writes_before_restore
        .iter()
        .position(|command| command == "OUTPut ON")
        .expect("wavegen must arm");
    assert!(
        display_off_pos < output_on_pos,
        "displays must darken strictly before output turns on: {writes_before_restore:?}"
    );
    assert!(
        writes_before_restore
            .iter()
            .any(|command| command == "OUTPut:SYNC ON"),
        "default sync must be enabled after arming: {writes_before_restore:?}"
    );

    push_running_snapshot(
        &mut rt,
        Source::Camera,
        1,
        2,
        false,
        wire::RecordingPhase::Recording,
        false,
        Some("/tmp/bench-recording.mcap"),
        true,
    );
    assert_eq!(
        rt.state.shell.recording.phase,
        Some(RecordingPhase::Recording)
    );

    let writes_at_start = writes_before_restore.len();
    click(&mut rt, "record-toggle")?;
    assert_eq!(
        sent_command_kinds(&mut rt)?,
        vec![CommandKind::StopRecording]
    );
    push_running_snapshot(
        &mut rt,
        Source::Camera,
        1,
        3,
        false,
        wire::RecordingPhase::Completed,
        true,
        Some("/tmp/bench-recording.mcap"),
        true,
    );
    wait_for_bench(&mut rt, "display restore", |bridge| {
        let update = bridge.bench_update();
        update.display_generation >= 2
            && matches!(
                update.wavegen_display,
                native_instruments::InstrumentDisplayState::Unknown
            )
            && matches!(
                update.scope_display,
                native_instruments::InstrumentDisplayState::Unknown
            )
    })?;
    let post_stop = wavegen_writes.lock().expect("wavegen write log")[writes_at_start..].to_vec();
    assert!(
        post_stop.iter().any(|command| command == "DISPlay ON"),
        "recording stop must restore displays: {post_stop:?}"
    );
    assert!(
        !post_stop
            .iter()
            .any(|command| command == "OUTPut OFF" || command == "OUTPut:SYNC OFF"),
        "stop recording must keep wavegen output on: {post_stop:?}"
    );
    let stopped = rt.state.bridge().bench_update().clone();
    assert!(matches!(
        stopped.wavegen_setup,
        native_instruments::InstrumentSetupState::Armed { .. }
    ));
    assert_eq!(rt.state.bridge().bench_output_on(), Some(true));
    assert_eq!(rt.state.shell.hardware.wavegen_output_on, Some(true));

    let writes_before_recheck = wavegen_writes.lock().expect("wavegen write log").len();
    let seen = rt.state.bridge().test_bench_published_sequence();
    rt.state.bridge_mut().recheck_bench_usb()?;
    rt.state
        .bridge()
        .test_wait_bench_published_after(seen, Duration::from_secs(2))
        .map_err(std::io::Error::other)?;
    rt.frame(DT);
    let recheck_writes =
        wavegen_writes.lock().expect("wavegen write log")[writes_before_recheck..].to_vec();
    assert!(
        !recheck_writes
            .iter()
            .any(|command| command.starts_with("OUTPut")
                || command.starts_with("FUNCtion")
                || command.starts_with("VOLTage")
                || command.starts_with("FREQuency")),
        "USB recheck after stop must not disarm the armed wavegen: {recheck_writes:?}"
    );
    assert!(matches!(
        rt.state.bridge().bench_update().wavegen_setup,
        native_instruments::InstrumentSetupState::Armed { .. }
    ));
    Ok(())
}

#[test]
fn failed_display_darkening_blocks_recording_and_restores_displays() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let mut scope = TestScopeLink::new(Arc::clone(&scope_writes));
    scope.fail_display_off = true;
    let mut rt = mount_bench_app(
        &directory,
        true,
        Some(Box::new(TestWavegenLink::new(Arc::clone(&wavegen_writes)))),
        Some(Box::new(scope)),
    )?;
    wait_for_bench(&mut rt, "staged setup", |bridge| {
        matches!(
            bridge.bench_update().wavegen_setup,
            native_instruments::InstrumentSetupState::Staged { .. }
        )
    })?;
    click(&mut rt, "primary-capture")?;
    push_running_snapshot(
        &mut rt,
        Source::Camera,
        1,
        1,
        false,
        wire::RecordingPhase::Idle,
        false,
        None,
        true,
    );
    click(&mut rt, "record-toggle")?;
    wait_for_bench(&mut rt, "preparation failure", |bridge| {
        matches!(
            bridge.bench_preparation(),
            crate::rune_app::bridge::BridgeRecordingPreparation::Failed { .. }
        ) && bridge.bench_update().display_generation >= 2
    })?;
    rt.frame(DT);
    assert!(matches!(
        rt.state.shell.preparation,
        shell::RecordingPreparationState::Failed { .. }
    ));
    assert!(rt.state.shell.preparation.alert().is_some());
    assert!(sent_command_kinds(&mut rt)?.is_empty());
    let wavegen = wavegen_writes.lock().expect("wavegen write log").clone();
    assert!(
        !wavegen.iter().any(|command| command == "OUTPut ON"),
        "failed darkening must never arm output: {wavegen:?}"
    );
    assert!(
        wavegen.iter().any(|command| command == "DISPlay ON"),
        "display restoration must be attempted after failed preparation: {wavegen:?}"
    );
    assert_ne!(rt.state.bridge().bench_output_on(), Some(true));
    Ok(())
}

#[test]
fn live_bench_lvdt_measurement_drives_needle_from_scope_readback() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let mut state = isolated_state(&directory)?;
    state
        .settings
        .apply_command_in_memory(SettingsCommand::SetAutoSetupBench(true))
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    state
        .settings
        .apply_command_in_memory(SettingsCommand::SetNeedleCalibration(
            crate::rune_app::settings::CalibrationChange::Set(
                crate::rune_app::settings::NeedleCalibration {
                    zero_voltage_v: 0.0,
                    volts_per_mm: 1.0,
                    calibrated_unix_ms: 1_000,
                    provenance: "fixture".to_owned(),
                },
            ),
        ))
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    state.shell.set_centre_view(CentreView::Needle);
    let mut rt = mount_app_state((1200.0, 900.0), state);
    rt.state
        .bridge_mut()
        .test_install_bench_links(
            Some(Box::new(TestWavegenLink::new(Arc::clone(&wavegen_writes)))),
            Some(Box::new(TestScopeLink::new(Arc::clone(&scope_writes)))),
        )
        .map_err(std::io::Error::other)?;
    install_test_supervisor(&mut rt)?;
    wait_for_bench(&mut rt, "staged scope", |bridge| {
        matches!(
            bridge.bench_update().scope_setup,
            native_instruments::InstrumentSetupState::Staged { .. }
        )
    })?;
    rt.state.shell.set_centre_view(CentreView::Needle);
    click(&mut rt, "primary-capture")?;
    push_running_snapshot(
        &mut rt,
        Source::Camera,
        1,
        1,
        false,
        wire::RecordingPhase::Idle,
        false,
        None,
        true,
    );
    wait_for_bench(&mut rt, "measured LVDT", |bridge| {
        matches!(
            bridge.bench_update().lvdt,
            native_instruments::LvdtReading::Measured { .. }
        )
    })?;
    rt.frame(DT);
    let needle = &rt.state.plots.needle;
    assert!(matches!(
        needle.motion,
        crate::rune_app::plots::NeedleMotion::MeasuredLvdt {
            center_mm,
            ..
        } if (center_mm - 0.17).abs() < 1e-6
    ));
    assert_eq!(
        needle.live_status,
        crate::rune_app::plots::LvdtLiveStatus::Measured
    );
    assert!((needle.live_voltage_v.expect("measured voltage") - 0.17).abs() < 1e-6);
    assert!((needle.scope_half_travel_mm.expect("scope half travel") - 0.8).abs() < 1e-9);
    assert!(!needle.trace.is_empty());
    assert!(needle.range.calibrated);
    Ok(())
}
