use super::*;
use ::core::prelude::v1::test;
use gpui::AppContext;
use std::sync::{Arc, Mutex};

#[::core::prelude::v1::test]
fn persisted_defaults_select_idle_actions_and_active_sessions_reject_overrides() {
    for (preference, source, label) in [
        (
            settings::DefaultSource::Camera,
            Source::Camera,
            "Connect camera",
        ),
        (
            settings::DefaultSource::Replay,
            Source::Replay,
            "Open recording for replay…",
        ),
    ] {
        assert_eq!(source_from_default(preference), source);
        assert_eq!(ui_design::primary_action_label(source, false, false), label);
        assert_eq!(
            session_source_choice(Source::Synthetic, &Phase::Idle),
            Some(Source::Synthetic)
        );
        for phase in [Phase::Starting, Phase::Running, Phase::Stopping] {
            assert!(phase_is_active(&phase));
            assert_eq!(session_source_choice(Source::Camera, &phase), None);
        }
    }
}

#[gpui::test]
fn persisted_replay_renders_idle_and_session_choice_does_not_rewrite_preference(
    cx: &mut gpui::TestAppContext,
) {
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("preferences.conf");
    let mut stored = settings::Settings::default();
    stored.default_source = settings::DefaultSource::Replay;
    stored.save_to(&path).unwrap();
    let stored = settings::Settings::load_outcome_from(&path)
        .unwrap()
        .unwrap();
    let preferences = Arc::new(Mutex::new(stored));
    let window_preferences = preferences.clone();
    let supervisor = Supervisor::new();
    let window_supervisor = supervisor.clone();
    let observations = LayoutObservations::default();
    let window_observations = observations.clone();
    let (capture, window_cx) = cx.add_window_view(move |window, cx| {
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        let replay_analysis = cx.new(|cx| replay_analysis_ui::ReplayAnalysisPanel::new(cx));
        let telemetry = cx.new(|cx| telemetry_ui::TelemetryPanel::new(window, cx));
        let selected_source =
            source_from_default(window_preferences.lock().unwrap().default_source);
        CaptureWindow {
            status: "Default source fixture".into(),
            focus_handle,
            device: "Not checked".into(),
            device_available: false,
            preferences: window_preferences.clone(),
            settings_load_warning: None,
            settings_recovery_path: None,
            settings_handle: None,
            settings_subscription: None,
            camera_controls_handle: std::rc::Rc::new(std::cell::RefCell::new(None)),
            supervisor: window_supervisor.clone(),
            _snapshot_subscription: window_supervisor.subscribe(),
            _snapshot_task: cx.spawn(async move |_, _| {}),
            close_state: std::rc::Rc::new(std::cell::RefCell::new(CloseWaitState::default())),
            source: Source::Camera,
            replay_analysis,
            telemetry,
            selected_source,
            replay_selection_generation: 0,
            command_state: command_state::CommandState::default(),
            preview_paused: false,
            frozen_frame: None,
            show_event_view: true,
            show_telemetry_details: false,
            show_error_details: false,
            error_details_focus_handle: cx.focus_handle(),
            error_retry_focus_handle: cx.focus_handle(),
            connection_focus_handle: cx.focus_handle(),
            layout_observations: Some(window_observations),
            full_screen: false,
            output_path: PathBuf::new(),
            replay_path: None,
            paint_evidence: Default::default(),
            preview_textures: Default::default(),
            preview_errors: Default::default(),
            _subscriptions: vec![],
        }
    });
    let handle = window_cx.windows()[0];
    window_cx.simulate_window_resize(handle, gpui::size(px(1024.), px(768.)));
    observations.0.borrow_mut().clear();
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert_eq!(supervisor.snapshot().phase, Phase::Idle);
    assert_eq!(
        capture.read_with(window_cx, |view, _| view.selected_source),
        Source::Replay
    );
    assert_eq!(
        capture.read_with(window_cx, |view, _| view.replay_path.clone()),
        None
    );
    for (name, expected_source) in [
        ("refresh-devices", Source::Replay),
        ("source-synthetic", Source::Synthetic),
    ] {
        let bounds = observations
            .0
            .borrow()
            .iter()
            .rev()
            .find(|(label, _)| *label == name)
            .map(|(_, bounds)| *bounds)
            .expect("rendered control bounds");
        window_cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        window_cx.run_until_parked();
        window_cx.update(|window, app| window.draw(app).clear(app));
        assert_eq!(supervisor.snapshot().phase, Phase::Idle);
        assert_eq!(
            capture.read_with(window_cx, |view, _| view.selected_source),
            expected_source
        );
        if name == "refresh-devices" {
            assert_eq!(
                capture.read_with(window_cx, |view, _| view.status.clone()),
                "Camera availability is unknown until you choose Connect camera."
            );
        }
    }
    assert_eq!(
        preferences.lock().unwrap().default_source,
        settings::DefaultSource::Replay
    );
    assert_eq!(
        settings::Settings::load_outcome_from(&path)
            .unwrap()
            .unwrap()
            .default_source,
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
            .apply(None, None, Some(destination.clone()), None, cx)
            .unwrap()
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
        native_event_job::export_output_path(Path::new("source.mcap"), &export_directory).unwrap();
    assert_eq!(export_path.parent(), Some(destination.as_path()));
    capture.update(window_cx, |view, cx| {
        view.replay_selection_generation = 9;
        view.status = "newer selection".into();
        view.finish_replay_selection(8, Ok(replay_selection::PickerOutcome::Cancelled), cx);
        assert_eq!(view.status, "newer selection");
        assert_eq!(view.supervisor.snapshot().phase, Phase::Idle);
    });
}
