use super::{
    CaptureSourceMode, CaptureWindow, LayoutState, Phase, PiezoViewState, ProvenanceWindowState,
    ShutdownCoordinator, Snapshot, Source, Supervisor, agent_bridge, app_menu, command_state,
    inline_name_edit, replay_analysis_ui, replay_selection, settings, telemetry_ui,
};
use crate::capture_protocol::{self, UiCommand};
use crate::process_supervisor::Control;
use crate::shell::NotificationDismissals;
use gpui::{
    AppContext, Entity, KeyDownEvent, KeyUpEvent, Keystroke, TestAppContext, VisualTestContext, px,
    size,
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
                representative_window: None,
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
                error_category: None,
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
            source_mode: CaptureSourceMode::selection(Source::Synthetic),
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
            output_path: std::path::PathBuf::new(),
            replay_selection: replay_selection::ReplaySelection::Empty,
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
    let keystroke = Keystroke::parse(key).expect("valid keystroke fixture");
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
    let window_handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("capture window");
    window_cx.simulate_window_resize(window_handle, size(px(1100.), px(800.)));
    capture.update(window_cx, |view, _| view.command_state.reconcile(&active));
    draw(window_cx);
    let preview_focus = capture.read_with(window_cx, |view, _| view.preview_focus_handle.clone());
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
fn repeated_capture_renders_reuse_cached_snapshot_and_view_model(cx: &mut TestAppContext) {
    let supervisor = Supervisor::new();
    let active = preview_snapshot(false, 1);
    let _commands = supervisor.install_test_control_channel(active);
    let (capture, window_cx) = mount_capture(cx, supervisor.clone());
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("capture window");
    window_cx.simulate_window_resize(handle, size(px(1100.), px(800.)));
    draw(window_cx);
    let builds_after_first = crate::shell::capture_view_build_count_for_test();
    let telemetry_derives_after_first = crate::telemetry_ui::telemetry_view_derive_count_for_test();
    let clones_before = crate::process_supervisor::snapshot_clone_count_for_test();
    for _ in 0..8 {
        draw(window_cx);
    }
    assert_eq!(
        crate::shell::capture_view_build_count_for_test(),
        builds_after_first
    );
    assert_eq!(
        crate::telemetry_ui::telemetry_view_derive_count_for_test(),
        telemetry_derives_after_first
    );
    assert_eq!(
        crate::process_supervisor::snapshot_clone_count_for_test(),
        clones_before
    );
    let paused = preview_snapshot(true, 2);
    let _commands = supervisor.install_test_control_channel(paused);
    capture.update(window_cx, |_, cx| cx.notify());
    draw(window_cx);
    assert_eq!(
        crate::shell::capture_view_build_count_for_test(),
        builds_after_first + 1
    );
}

#[gpui::test]
fn replay_completion_notice_is_applied_once_per_completed_session(cx: &mut TestAppContext) {
    let (capture, window_cx) = mount_capture(cx, Supervisor::new());
    capture.update(window_cx, |view, _| {
        view.source_mode.begin_session(Source::Replay);
    });
    let completed = Snapshot {
        phase: Phase::Completed,
        source: Some(Source::Replay),
        completion_reason: Some(crate::process_supervisor::CompletionReason::NaturalEnd),
        ..Snapshot::default()
    };
    capture.update(window_cx, |view, _| {
        view.handle_replay_completion(&completed);
    });
    assert_eq!(
        capture.read_with(window_cx, |view, _| view.status.clone()),
        "Replay finished. Replay from Start to watch it again."
    );
    capture.update(window_cx, |view, _| {
        view.status = "operator status".into();
        view.handle_replay_completion(&completed);
    });
    assert_eq!(
        capture.read_with(window_cx, |view, _| view.status.clone()),
        "operator status"
    );
    let failed = Snapshot {
        phase: Phase::Error,
        source: Some(Source::Replay),
        completion_reason: Some(crate::process_supervisor::CompletionReason::Failed),
        ..Snapshot::default()
    };
    capture.update(window_cx, |view, _| {
        view.handle_replay_completion(&failed);
        view.handle_replay_completion(&completed);
    });
    assert_eq!(
        capture.read_with(window_cx, |view, _| view.status.clone()),
        "Replay finished. Replay from Start to watch it again."
    );
}

#[gpui::test]
async fn slash_opens_empty_command_palette_from_main_views_and_skips_inline_text_entry(
    cx: &mut TestAppContext,
) {
    cx.update(|app| app.bind_keys(app_menu::key_bindings()));
    let (capture, window_cx) = mount_capture(cx, Supervisor::new());
    let window_handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("capture window");
    window_cx.simulate_window_resize(window_handle, size(px(1100.), px(800.)));
    for source in [Source::Camera, Source::Synthetic, Source::Replay] {
        capture.update(window_cx, |view, cx| {
            view.source_mode = CaptureSourceMode::selection(source);
            view.command_palette = None;
            cx.notify();
        });
        draw(window_cx);
        press(window_cx, "/");
        assert!(
            capture.read_with(window_cx, |view, _| {
                view.command_palette
                    .as_ref()
                    .is_some_and(|state| state.query.is_empty())
            }),
            "slash must open an empty command palette from {source:?}"
        );
        assert!(window_cx.debug_bounds("command-palette").is_some());
        press(window_cx, "escape");
        assert!(capture.read_with(window_cx, |view, _| view.command_palette.is_none()));
    }
    let directory = tempfile::tempdir().expect("temporary directory");
    let output_dir = directory.path().to_path_buf();
    capture.update(window_cx, |view, _| {
        let mut preferences = view.preferences.lock().expect("lock preferences");
        let changed = preferences
            .changed(settings::SettingsChanges {
                output_dir: Some(output_dir),
                ..Default::default()
            })
            .expect("changed output directory fixture");
        *preferences = changed;
    });
    window_cx.update(|window, app| {
        capture.update(app, |view, cx| {
            view.begin_pending_recording_name(window, cx)
        });
    });
    draw(window_cx);
    press(window_cx, "/");
    assert!(
        capture.read_with(window_cx, |view, _| view.command_palette.is_none()),
        "slash must not open the command palette while inline text entry is active"
    );
    assert!(capture.read_with(window_cx, |view, _| {
        view.inline_name_edit.target().is_some()
    }));
    capture.update(window_cx, |view, cx| view.cancel_inline_name(cx));
}

#[gpui::test]
async fn pending_recording_name_opens_rejects_commits_and_cancels_inline(cx: &mut TestAppContext) {
    let (capture, window_cx) = mount_capture(cx, Supervisor::new());
    let directory = tempfile::tempdir().expect("temporary directory");
    let output_dir = directory.path().to_path_buf();
    capture.update(window_cx, |view, _| {
        let mut preferences = view.preferences.lock().expect("lock preferences");
        let changed = preferences
            .changed(settings::SettingsChanges {
                output_dir: Some(output_dir.clone()),
                ..Default::default()
            })
            .expect("changed output directory fixture");
        *preferences = changed;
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
        view.source_mode = CaptureSourceMode::selection(Source::Replay);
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
        let request = replay_selection::ReplayRequest::validate(recording.clone()).expect("valid");
        view.source_mode = CaptureSourceMode::selection(Source::Replay);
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
        super::AutoCalibrationTransitionError::AlreadyRequested.to_string(),
        "auto-calibration request is already active"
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
