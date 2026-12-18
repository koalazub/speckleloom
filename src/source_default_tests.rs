use super::*;
use ::core::prelude::v1::test;
use gpui::AppContext;
use std::sync::{Arc, Mutex};

#[test]
fn source_mode_tracks_selection_and_session_launch_transitions() {
    let mut mode = CaptureSourceMode::selection(Source::Replay);
    assert_eq!(mode.session_source(), Source::Replay);
    assert_eq!(mode.selected_source(), Source::Replay);

    mode.select(Source::Camera);
    assert_eq!(mode, CaptureSourceMode::Selection(Source::Camera));

    mode.begin_session(Source::Camera);
    assert_eq!(
        mode,
        CaptureSourceMode::Live {
            source: Source::Camera,
            selected: Source::Camera,
        }
    );

    mode.select(Source::Replay);
    assert_eq!(mode.session_source(), Source::Camera);
    assert_eq!(mode.selected_source(), Source::Replay);
    assert!(mode.is_replay_related());
    assert_eq!(mode.action_source(true), Source::Camera);
    assert_eq!(mode.action_source(false), Source::Replay);

    mode.begin_session(Source::Replay);
    assert_eq!(
        mode,
        CaptureSourceMode::Replay {
            selected: Source::Replay,
            completion: ReplayCompletionNotice::Pending,
        }
    );
    mode.select(Source::Camera);
    assert_eq!(mode.session_source(), Source::Replay);
    assert_eq!(mode.selected_source(), Source::Camera);

    if let CaptureSourceMode::Replay { completion, .. } = &mut mode {
        *completion = ReplayCompletionNotice::Announced;
    }
    mode.arm_replay_completion();
    assert_eq!(
        mode,
        CaptureSourceMode::Replay {
            selected: Source::Camera,
            completion: ReplayCompletionNotice::Pending,
        }
    );
}

#[::core::prelude::v1::test]
fn persisted_defaults_select_idle_actions_and_active_sessions_reject_overrides() {
    for (preference, source, label) in [
        (
            settings::DefaultSource::Camera,
            Source::Camera,
            "Start Camera Preview",
        ),
        (
            settings::DefaultSource::Replay,
            Source::Replay,
            "Open Recording…",
        ),
    ] {
        assert_eq!(source_from_default(preference), source);
        assert_eq!(ui_design::primary_action_label(source, false, false), label);
        for phase in [Phase::Starting, Phase::Running, Phase::Stopping] {
            assert!(phase.is_active());
        }
    }
}

#[gpui::test]
fn persisted_replay_renders_idle_and_session_choice_does_not_rewrite_preference(
    cx: &mut gpui::TestAppContext,
) {
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().expect("source default test operation");
    let path = directory.path().join("preferences.conf");
    let stored = settings::Settings::default()
        .changed(settings::SettingsChanges {
            default_source: Some(settings::DefaultSource::Replay),
            voice_commands: Some(false),
            ..Default::default()
        })
        .expect("source default test operation");
    stored
        .save_to(&path)
        .expect("source default test operation");
    let stored = settings::Settings::load_outcome_from(&path)
        .expect("source default test operation")
        .expect("source default test operation");
    let preferences = Arc::new(Mutex::new(stored));
    let window_preferences = preferences.clone();
    let supervisor = Supervisor::new();
    let window_supervisor = supervisor.clone();
    let (capture, window_cx) = cx.add_window_view(move |window, cx| {
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        let replay_analysis = cx.new(replay_analysis_ui::ReplayAnalysisPanel::new);
        let telemetry = cx.new(|cx| telemetry_ui::TelemetryPanel::new(window, cx));
        let selected_source = source_from_default(
            window_preferences
                .lock()
                .expect("source default test operation")
                .default_source(),
        );
        CaptureWindow {
            status: "Default source fixture".into(),
            focus_handle,
            preferences: window_preferences.clone(),
            preferences_path: std::env::temp_dir().join(format!(
                "prophesee-source-default-{}.conf",
                std::process::id()
            )),
            settings_load_warning: None,
            settings_recovery_path: None,
            settings_handle: crate::gpui_task::WindowSlot::default(),
            settings_subscription: None,
            camera_controls_handle: crate::gpui_task::WindowSlot::default(),
            recording_context_handle: crate::gpui_task::WindowSlot::default(),
            provenance: ProvenanceWindowState::default(),
            supervisor: window_supervisor.clone(),
            _snapshot_subscription: window_supervisor.subscribe(),
            _snapshot_task: cx.spawn(async move |_, _| {}),
            close_state: std::rc::Rc::new(std::cell::RefCell::new(CloseWaitState::default())),
            source_mode: CaptureSourceMode::selection(selected_source),
            replay_analysis,
            telemetry,
            capture_view_model: crate::CaptureViewCache::default(),
            replay_selection_generation: 0,
            command_state: command_state::CommandState::default(),
            show_event_view: true,
            preview_focus_mode: false,
            centre_view: super::CentreView::Events,
            centre_panes: Default::default(),
            show_telemetry_details: false,
            show_session_details: false,
            show_error_details: false,
            dismissed_notifications: NotificationDismissals::default(),
            pending_bench_apply: None,
            shaker_amplifier_power: crate::ShakerAmplifierPower::Off,
            error_details_focus_handle: cx.focus_handle(),
            error_retry_focus_handle: cx.focus_handle(),
            connection_focus_handle: cx.focus_handle(),
            camera_discovery: crate::camera_discovery::CameraDiscovery::catalog(),
            camera_discovery_task: None,
            camera_usb_event_pending: false,
            camera_usb_reconcile_pending: false,
            camera_usb_reconcile_generation: 0,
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
            pending_launch: None,
            paint_evidence: Default::default(),
            preview_textures: Default::default(),
            preview_errors: Default::default(),
            preview_view: Default::default(),
            preview_focus_handle: cx.focus_handle(),
            piezo_focus_handle: cx.focus_handle(),
            piezo_view: std::rc::Rc::new(std::cell::RefCell::new(PiezoViewState::default())),
            command_palette: None,
            command_palette_focus: cx.focus_handle(),
            pending_settings_highlight: None,
            agent_bridge: None,
            bridge_command_queue: agent_bridge::BridgeCommandQueue::new(),
            voice_listener: VoiceListenerLifecycle::Stopped { next_generation: 1 },
            voice_listener_status: std::sync::Arc::new(std::sync::Mutex::new(
                crate::voice_commands::VoiceListenerStatus::Stopped,
            )),
            voice_window_gate: crate::voice_commands::new_voice_window_gate(false),
            _subscriptions: vec![],
        }
    });
    let handle = window_cx.windows()[0];
    window_cx.simulate_window_resize(handle, gpui::size(px(1024.), px(768.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert_eq!(supervisor.snapshot().phase, Phase::Idle);
    assert_eq!(
        capture.read_with(window_cx, |view, _| view.source_mode.selected_source()),
        Source::Replay
    );
    assert_eq!(
        capture.read_with(window_cx, |view, _| view.replay_selection.clone()),
        crate::replay_selection::ReplaySelection::Empty
    );
    capture.update(window_cx, |view, cx| view.refresh(cx));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert_eq!(supervisor.snapshot().phase, Phase::Idle);
    assert_eq!(
        capture.read_with(window_cx, |view, _| view.source_mode.selected_source()),
        Source::Replay
    );
    assert_eq!(
        capture.read_with(window_cx, |view, _| view.status.clone()),
        "Check the camera's USB connection, then start the camera preview."
    );

    capture.update(window_cx, |view, cx| {
        view.select_source(Source::Synthetic, cx)
    });
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert_eq!(supervisor.snapshot().phase, Phase::Idle);
    assert_eq!(
        capture.read_with(window_cx, |view, _| view.source_mode.selected_source()),
        Source::Synthetic
    );
    assert_eq!(
        preferences
            .lock()
            .expect("source default test operation")
            .default_source(),
        settings::DefaultSource::Replay
    );
    assert_eq!(
        settings::Settings::load_outcome_from(&path)
            .expect("source default test operation")
            .expect("source default test operation")
            .default_source(),
        settings::DefaultSource::Replay
    );
    let editor_preferences = preferences.clone();
    let editor_path = path.clone();
    let editor = window_cx.update(|window, app| {
        app.new(|cx| {
            settings::SettingsWindow::new_with_path(
                editor_preferences,
                None,
                editor_path,
                window,
                cx,
            )
        })
    });
    capture.update(window_cx, |view, cx| view.observe_settings(&editor, cx));
    let destination = directory.path().join("new-output");
    editor.update(window_cx, |settings, cx| {
        settings
            .apply(
                crate::settings::SettingsChanges {
                    output_dir: Some(destination.clone()),
                    ..Default::default()
                },
                cx,
            )
            .expect("source default test operation")
    });
    window_cx.run_until_parked();
    let export_directory = capture.read_with(window_cx, |view, cx| {
        view.replay_analysis
            .read(cx)
            .controller()
            .host_context()
            .export_directory
    });
    assert_eq!(export_directory, destination);
    let export_path =
        native_event_job::export_output_path(Path::new("source.mcap"), &export_directory)
            .expect("source default test operation");
    assert_eq!(export_path.parent(), Some(destination.as_path()));
    capture.update(window_cx, |view, cx| {
        view.replay_selection_generation = 9;
        view.status = "newer selection".into();
        view.finish_replay_selection(8, Ok(replay_selection::PickerOutcome::Cancelled), cx);
        assert_eq!(view.status, "newer selection");
        assert_eq!(view.supervisor.snapshot().phase, Phase::Idle);
    });
}
