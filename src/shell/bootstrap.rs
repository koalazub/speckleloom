use crate::*;

pub(crate) fn run() {
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if mcp_server::invocation_requests_server(&args) {
        std::process::exit(mcp_server::run());
    }
    if voice_commands::invocation_requests_voice_commands(&args) {
        std::process::exit(voice_commands::run());
    }
    if args.iter().any(|arg| arg.to_str() == Some("--bench-probe")) {
        for line in native_instruments::bench_probe::report() {
            println!("{line}");
        }
        std::process::exit(0);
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
                if let Err(error) =
                    handle.update(cx, |this, _, _| this.handle_window_closed(closed_id))
                {
                    report_detached_ui_update("window close notification", error);
                }
            }
            if !closed_capture.borrow_mut().mark_closed(closed_id) {
                return;
            }
            for remaining in cx.windows() {
                if let Err(error) =
                    remaining.update(cx, |_, window, _| window.remove_window())
                {
                    report_detached_ui_update("remaining window removal", error);
                }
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
                if let Err(error) =
                    handle.update(cx, |this, _, cx| this.show_settings(cx))
                {
                    report_detached_ui_update("open settings menu action", error);
                }
            }
        });
        let capture = action_capture.clone();
        let cleanup_holder = action_cleanup.clone();
        cx.on_action(move |_: &app_menu::QuitApp, cx| {
            let routed = capture.borrow_mut().request_quit().is_some_and(|handle| {
                match handle.update(cx, |this, window, cx| {
                    this.close_when_stopped(window, cx, ShutdownIntent::QuitApplication)
                }) {
                    Ok(()) => true,
                    Err(error) => {
                        report_detached_ui_update("quit menu action", error);
                        false
                    }
                }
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
                    if let Err(error) = handle.update(cx, |this, window, cx| {
                        this.close_when_stopped(window, cx, ShutdownIntent::CloseWindow)
                    }) {
                        report_detached_ui_update("close window menu action", error);
                    }
                    return;
                }
            }
            if let Some(other) = active
                && let Err(error) = other.update(cx, |_, window, _| window.remove_window())
            {
                report_detached_ui_update("close active window menu action", error);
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
                    if let Some(handle) = capture.borrow().open_handle()
                        && let Err(error) = handle.update(cx, $body)
                    {
                        report_detached_ui_update("capture menu action", error);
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
            if let Some(handle) = cx.active_window()
                && let Err(error) = handle.update(cx, |_, window, _| window.minimize_window())
            {
                report_detached_ui_update("minimize window action", error);
            }
        });
        cx.on_action(|_: &app_menu::ZoomWindow, cx| {
            if let Some(handle) = cx.active_window()
                && let Err(error) = handle.update(cx, |_, window, _| window.zoom_window())
            {
                report_detached_ui_update("zoom window action", error);
            }
        });
        cx.on_action(|_: &app_menu::BringAllToFront, cx| {
            cx.activate(true);
            if let Some(handle) = cx.active_window()
                && let Err(error) = handle.update(cx, |_, window, _| window.activate_window())
            {
                report_detached_ui_update("bring window to front action", error);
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
                            rems(ui_design::TEXT_DIAGNOSTIC_FONT_SIZE_REM)
                                .to_pixels(window.rem_size()),
                            &[TextRun {
                                len: text.len(),
                                font: font(ui_design::SYSTEM_FONT_FAMILY),
                                color: rgb(
                                    ui_design::Palette::for_appearance(window.appearance()).text,
                                )
                                .into(),
                                ..Default::default()
                            }],
                            None,
                        );
                        let glyphs: std::collections::HashSet<_> = line
                            .runs
                            .iter()
                            .flat_map(|run| run.glyphs.iter().map(|glyph| glyph.id))
                            .collect();
                        if glyphs.len() > 4 && line.width > px(0.) {
                            eprintln!("GPUI text backend: PASS, {} distinct glyphs", glyphs.len());
                        } else {
                            eprintln!(
                                "GPUI text backend: FAIL, no real font backend. Enable gpui_platform/font-kit."
                            );
                        }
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
                        if let Err(error) = closing_view
                            .update(cx, |this: &mut CaptureWindow, _| this.prepare_shutdown())
                        {
                            report_detached_ui_update("window close preparation", error);
                        }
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
                    let activation = cx.observe_window_activation(
                        window,
                        |this: &mut CaptureWindow, window, cx| {
                            voice_commands::set_voice_window_active(
                                &this.voice_window_gate,
                                window.is_window_active(),
                            );
                            match this.sync_voice_listener(VoiceListenerTrigger::Reconcile) {
                                Ok(_) => {}
                                Err(error) => {
                                    this.status = error.to_string();
                                    cx.notify();
                                }
                            }
                            cx.notify();
                        },
                    );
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
                            let session_source = this.source_mode.session_source();
                            let replay_session = session_source == Source::Replay;
                            let previous_generation = this.command_state.source_generation();
                            let source_changed =
                                snapshot.source.is_some_and(|source| source != session_source);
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
                                    if session_source == Source::Camera {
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
                            if replay_session && !snapshot.phase.is_active() {
                                this.preview_focus_mode = false;
                            }
                            this.handle_replay_completion(snapshot);
                            this.sync_replay_panel(snapshot, cx);
                            this.start_pending_launch(cx);
                            this.resume_camera_discovery(cx);
                            this.reconcile_camera_auto_connect_with_snapshot(snapshot, cx);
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
                        source_mode: CaptureSourceMode::selection(selected_source),
                        replay_analysis,
                        telemetry,
                        capture_view_model: CaptureViewCache::default(),
                        replay_selection_generation: 0,
                        command_state: command_state::CommandState::default(),
                        show_event_view: true,
                        preview_focus_mode: false,
                        centre_view: initial_centre_view,
                        centre_panes: Default::default(),
                        show_telemetry_details: false,
                        show_session_details: false,
                        show_error_details: false,
                        dismissed_notifications: NotificationDismissals::default(),
                        pending_bench_apply: None,
                        shaker_amplifier_power: ShakerAmplifierPower::Off,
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
                        _subscriptions: vec![appearance, bounds, activation, replay_subscription],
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
                    if !startup_capture.borrow_mut().mark_open_failed() {
                        return;
                    }
                    eprintln!("failed to open GPUI window: {error:#}");
                    cx.update(|cx| cx.quit());
                    return;
                }
            };
            if !startup_capture.borrow_mut().finish_opening(main_handle) {
                if let Err(error) =
                    main_handle.update(cx, |_, window, _| window.remove_window())
                {
                    report_detached_ui_update("stale main window removal", error);
                }
                return;
            }
            if let Err(error) = main_handle.update(cx, |view, _, cx| {
                if let Err(error) = native_usb::install(cx.to_async(), cx.entity().downgrade()) {
                    eprintln!("USB camera detection is unavailable: {error}");
                }
                view.start_camera_discovery(cx);
                view.sync_agent_bridge();
                if let Err(error) = view.sync_bench_setup() {
                    view.status = error.to_string();
                    cx.notify();
                }
                match view.sync_voice_listener(VoiceListenerTrigger::Explicit) {
                    Ok(_) => {}
                    Err(error) => {
                        view.status = error.to_string();
                        cx.notify();
                    }
                }
                view.spawn_bridge_pump(cx);
                let native_jobs = view.replay_analysis.read(cx).native_jobs();
                *startup_cleanup.borrow_mut() = Some(ShutdownCleanup::new(
                    view.supervisor.clone(),
                    native_jobs.clone(),
                    view.close_state.clone(),
                ));
                if let Err(error) = native_termination::install(
                    view.supervisor.clone(),
                    native_jobs,
                    view.close_state.clone(),
                    cx.background_executor().clone(),
                ) {
                    eprintln!("native termination cleanup is unavailable: {error}");
                    view.status = format!(
                        "Native termination cleanup is unavailable: {error}. Restart before recording."
                    );
                    cx.notify();
                }
            }) {
                eprintln!("failed to attach native termination cleanup: {error:?}");
            }
            if let Err(error) =
                main_handle.update(cx, |_, window, cx| runtime_probe::start(window, cx))
            {
                report_detached_ui_update("runtime probe startup", error);
            }
        })
        .detach();
    });
}
