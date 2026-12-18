use super::{
    CaptureSourceMode, CaptureWindow, Launch, LayoutState, Phase, PiezoViewState,
    ShutdownCoordinator, ShutdownIntent, Source, Supervisor, agent_bridge, settings,
    wait_for_supervisor_terminal,
};
use crate::shell::NotificationDismissals;
use gpui::{
    AppContext, ExternalPaths, FileDropEvent, InputEvent, TestAppContext, WindowOptions, point, px,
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
        fs::create_dir_all(&path).expect("replay drop test operation");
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
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("replay drop fixture cleanup failed: {error}");
        }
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
                            source_mode: CaptureSourceMode::selection(Source::Camera),
                            replay_analysis: view_cx
                                .new(crate::replay_analysis_ui::ReplayAnalysisPanel::new),
                            telemetry: view_cx
                                .new(|cx| crate::telemetry_ui::TelemetryPanel::new(window, cx)),
                            capture_view_model: crate::CaptureViewCache::default(),
                            replay_selection_generation: 0,
                            command_state: super::command_state::CommandState::default(),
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
                            error_details_focus_handle: view_cx.focus_handle(),
                            error_retry_focus_handle: view_cx.focus_handle(),
                            connection_focus_handle: view_cx.focus_handle(),
                            camera_discovery: crate::camera_discovery::CameraDiscovery::catalog(),
                            camera_discovery_task: None,
                            camera_usb_event_pending: false,
                            camera_usb_reconcile_pending: false,
                            camera_usb_reconcile_generation: 0,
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
                            voice_window_gate: crate::voice_commands::new_voice_window_gate(false),
                            _subscriptions: Vec::new(),
                        }
                    })
                }
            })
        })
        .await
        .expect("replay drop test operation");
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
    .expect("replay drop test operation");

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
        let diagnostics =
            match capture_protocol::decode_size_prefixed(builder.finished_data(), &mut 0) {
                Ok(capture_protocol::Message::Diagnostics(diagnostics)) => Ok(diagnostics),
                Ok(_) => Err("unexpected fixture message variant".to_owned()),
                Err(error) => Err(error.to_string()),
            }
            .expect("fixture diagnostics failed to decode");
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
        assert_eq!(
            view.start_recording(cx),
            Err("Capture is closing.".to_owned())
        );
        view.toggle_rerun(cx);
        assert!(matches!(
            command_receiver.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        assert!(!view.command_state.recording_pending());
        assert!(!view.command_state.rerun_pending());
        assert!(view.output_path.as_os_str().is_empty());
        *view.close_state.borrow_mut() = ShutdownCoordinator::default();
        assert!(
            !view
                .start_recording(cx)
                .expect("recording start accepted after close state clears")
                .is_empty()
        );
        view.toggle_rerun(cx);
        assert!(view.command_state.recording_pending());
        assert!(view.command_state.rerun_pending());
        assert!(matches!(
            command_receiver
                .try_recv()
                .expect("replay drop test operation"),
            crate::process_supervisor::Control::StartRecording(_)
        ));
        assert!(matches!(
            command_receiver
                .try_recv()
                .expect("replay drop test operation"),
            crate::process_supervisor::Control::Command(
                crate::capture_protocol::UiCommand::EnableRerun,
                _,
                _
            )
        ));
        view.command_state = Default::default();
        view.output_path = PathBuf::new();
    })
    .expect("replay drop test operation");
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
    .expect("replay drop test operation");
    cx.run_until_parked();
    root.update(cx, |view, _, cx| {
        assert!(!view.close_state.borrow().blocks_actions());
        assert!(view.replay_analysis.read(cx).native_jobs().can_start());
        assert_eq!(supervisor.snapshot().phase, Phase::Running);
    })
    .expect("replay drop test operation");
    drop(close_receiver);
    drop(supervisor.install_test_control_channel(super::Snapshot::default()));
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
        .expect("replay drop test operation");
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
    .expect("replay drop test operation");
    let status = root
        .read_with(cx, |view, _| view.status.clone())
        .expect("replay drop test operation");
    assert_eq!(status, "Opening the recording…");
    cx.run_until_parked();
    let pending_swap = root
        .read_with(cx, |view, _| view.pending_launch.is_some())
        .expect("replay drop test operation");
    assert!(
        pending_swap,
        "a drop while the preview is running must queue the replay swap"
    );
    root.update(cx, |view, _, _| view.pending_launch = None)
        .expect("replay drop test operation");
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
    .expect("replay drop test operation");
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
        root.read_with(cx, |view, _| view.source_mode.session_source())
            .expect("replay drop test operation"),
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
    .expect("replay drop test operation");
    loop {
        let snapshot = supervisor.snapshot();
        let pending_swap = root
            .read_with(cx, |view, _| view.pending_launch.is_some())
            .expect("replay drop test operation");
        if snapshot.phase == Phase::Completed && pending_swap {
            root.update(cx, |view, _, cx| {
                view.start_pending_launch(cx);
            })
            .expect("replay drop test operation");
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
        .expect("replay drop test operation"),
        Some(second_replay)
    );
    assert_eq!(
        root.read_with(cx, |view, _| view.source_mode.session_source())
            .expect("replay drop test operation"),
        Source::Replay
    );
    supervisor.stop();
    assert!(wait_for_supervisor_terminal(&supervisor, &replay_subscription).await);
    assert_eq!(supervisor.snapshot().phase, Phase::Completed);
    cx.update_window(root.into(), |_, window, _| window.remove_window())
        .expect("replay drop test operation");
}

#[gpui::test]
async fn open_recording_prompt_validates_the_selected_file_off_the_ui_thread(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().expect("replay drop test operation");
    let invalid = directory.path().join("source.mcap");
    fs::write(&invalid, b"not an MCAP").expect("replay drop test operation");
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
            close_state: std::rc::Rc::new(std::cell::RefCell::new(ShutdownCoordinator::default())),
            source_mode: CaptureSourceMode::selection(Source::Replay),
            replay_analysis: view_cx.new(crate::replay_analysis_ui::ReplayAnalysisPanel::new),
            telemetry: view_cx.new(|cx| crate::telemetry_ui::TelemetryPanel::new(window, cx)),
            capture_view_model: crate::CaptureViewCache::default(),
            replay_selection_generation: 0,
            command_state: super::command_state::CommandState::default(),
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
            error_details_focus_handle: view_cx.focus_handle(),
            error_retry_focus_handle: view_cx.focus_handle(),
            connection_focus_handle: view_cx.focus_handle(),
            camera_discovery: crate::camera_discovery::CameraDiscovery::catalog(),
            camera_discovery_task: None,
            camera_usb_event_pending: false,
            camera_usb_reconcile_pending: false,
            camera_usb_reconcile_generation: 0,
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
            close_state: std::rc::Rc::new(std::cell::RefCell::new(ShutdownCoordinator::default())),
            source_mode: CaptureSourceMode::selection(Source::Camera),
            replay_analysis: view_cx.new(crate::replay_analysis_ui::ReplayAnalysisPanel::new),
            telemetry: view_cx.new(|cx| crate::telemetry_ui::TelemetryPanel::new(window, cx)),
            capture_view_model: crate::CaptureViewCache::default(),
            replay_selection_generation: 0,
            command_state: super::command_state::CommandState::default(),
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
            error_details_focus_handle: view_cx.focus_handle(),
            error_retry_focus_handle: view_cx.focus_handle(),
            connection_focus_handle: view_cx.focus_handle(),
            camera_discovery: crate::camera_discovery::CameraDiscovery::catalog(),
            camera_discovery_task: None,
            camera_usb_event_pending: false,
            camera_usb_reconcile_pending: false,
            camera_usb_reconcile_generation: 0,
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
        assert_eq!(view.source_mode.session_source(), Source::Replay);
        assert_eq!(view.source_mode.selected_source(), Source::Replay);
        assert_eq!(view.replay_selection.path(), Some(recording.as_path()));
    });
    supervisor.stop();
    assert!(wait_for_supervisor_terminal(&supervisor, &subscription).await);
}
