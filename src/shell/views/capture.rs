use crate::*;
use gpui::prelude::FluentBuilder;
use std::path::Path;

const MAX_CACHED_MENUS: usize = 4;

struct MenuCacheEntry {
    view_id: EntityId,
    state: app_menu::MenuState,
}

thread_local! {
    static MENU_CACHE: std::cell::RefCell<Vec<MenuCacheEntry>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

fn install_menus_if_changed(
    cx: &mut Context<'_, CaptureWindow>,
    view_id: EntityId,
    state: &app_menu::MenuState,
) {
    let should_update = MENU_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(entry) = cache.iter_mut().find(|entry| entry.view_id == view_id) {
            if entry.state == *state {
                return false;
            }
            entry.state = state.clone();
            return true;
        }
        if cache.len() >= MAX_CACHED_MENUS {
            cache.remove(0);
        }
        cache.push(MenuCacheEntry {
            view_id,
            state: state.clone(),
        });
        true
    });
    if should_update {
        cx.set_menus(app_menu::menus(state));
    }
}

fn notification_entry(
    kind: NotificationKind,
    alert_id: &'static str,
    dismiss_label: &'static str,
    state: design_controls::AlertState,
    body: Vec<AnyElement>,
    actions: Vec<AnyElement>,
    dismissals: &NotificationDismissals,
) -> Option<design_controls::NotificationTrayEntry<NotificationKind>> {
    if !notification_is_visible(kind, state.tone) || dismissals.is_dismissed(kind) {
        return None;
    }
    Some(design_controls::NotificationTrayEntry {
        key: kind,
        alert_id,
        dismiss_selector: kind.dismiss_selector(),
        dismiss_label,
        state,
        body,
        actions,
    })
}

impl Render for CaptureWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let view_id = cx.entity_id();
        let view_model = self.capture_view_model(window);
        let CaptureViewModel {
            palette,
            layout,
            preferences,
            preferences_error,
            developer_mode,
            recording_phase,
            recording_live,
            recording_elapsed_label,
            recording_color,
            recording_status_text,
            active,
            fit_to_window,
            output_folder_name,
            phase_label,
            hardware_state,
            hardware_label,
            hardware_detail,
            ..
        } = &*view_model;
        let preferences_error = *preferences_error;
        let p = *palette;
        let layout = *layout;
        let active = *active;
        let recording_phase = *recording_phase;
        let recording_live = *recording_live;
        let recording_color = *recording_color;
        let fit_to_window = *fit_to_window;
        let developer_mode = *developer_mode;
        let s = self.applied_snapshot();
        if !self.show_event_view {
            self.preview_textures.borrow_mut().record_painted(None);
            schedule_preview_retirement(
                window,
                view_id,
                self.preview_textures.clone(),
                self.preview_errors.clone(),
            );
        }
        let local_frozen_frame = self.preview_view.borrow().frozen_frame.clone();
        let preview_frame = if !active || !self.show_event_view {
            None
        } else if self.command_state.preview_paused() == Some(true) {
            s.frame.clone()
        } else if local_frozen_frame.is_some() {
            local_frozen_frame
        } else {
            s.frame.clone()
        };
        let action_source = self.source_mode.action_source(active);
        let context = if action_source == Source::Replay {
            ui_design::ShellContext::Replay {
                stage: ui_design::ReplayStage::from_phase(&s.phase),
                loaded: self.replay_selection.is_loaded(),
                looping: self.replay_selection.looping(),
                closing: self.close_state.borrow().blocks_actions(),
                has_image: preview_frame.is_some(),
            }
        } else {
            ui_design::ShellContext::Live {
                source: action_source,
                phase: s.phase.clone(),
                has_image: preview_frame.is_some(),
                closing: self.close_state.borrow().blocks_actions(),
                recording_active: self.command_state.recording_active() == Some(true),
            }
        };
        let actions = ui_design::ShellActions::from_context(&context);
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
        install_menus_if_changed(cx, view_id, &menu_state);
        let phase = *phase_label;
        let hardware_state = *hardware_state;
        let hardware_label = hardware_label.clone();
        let hardware_detail = hardware_detail.clone();
        let bench_state = super::super::actions::cached_bench_state(&self.supervisor);
        let bench_requirements = self.effective_bench_requirements();
        let effective_bench_targets = bench_requirements.targets;
        let bench_preset = bench_requirements.preset;
        let active_centre_panes = self.active_centre_panes();
        let needle_state = self.piezo_view.borrow().needle.clone();
        let discovery_searching = self.camera_discovery.state().is_searching();
        let connect_camera_label = if discovery_searching {
            "Checking for Camera…"
        } else {
            "Connect Camera"
        };
        let connect_camera_enabled = self.command_state.recording_active() != Some(true)
            && !self.close_state.borrow().blocks_actions()
            && !discovery_searching;
        let attach_prompt = self.camera_discovery.auto_connect_prompt();
        let primary_label = actions.primary_label;
        let primary_enabled = actions.primary.is_enabled();
        let replay_file_name = self.replay_selection.display_path().and_then(|path| {
            let mut display = path.to_path_buf();
            display.set_extension("mcap");
            display
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        });
        let replay_mode = self.source_mode.is_replay_related();
        let focus_mode = self.preview_focus_mode && actions.focus.is_visible();
        let mode_detail = if self.source_mode.selected_source() == Source::Replay {
            match replay_file_name.as_deref() {
                Some(_) => format!("Replay: {phase}"),
                None => format!("Replay: {phase}, no recording open"),
            }
        } else {
            phase.to_owned()
        };
        let can_rename = self.source_mode.selected_source() == Source::Replay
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
        let title_text = if self.source_mode.selected_source() == Source::Replay {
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
            .min_w_0()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(title_block)
            .when(recording_live, |row| {
                row.child(observe_layout(
                    design_controls::status_chip(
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
                    design_controls::status_chip(
                        "recording-elapsed",
                        recording_elapsed_label.clone(),
                        "Elapsed recording time.",
                        recording_color,
                        p,
                    ),
                    "recording-elapsed",
                    self.layout_observations.clone(),
                ))
            });
        let open_another_replay_visible = self.source_mode.session_source() == Source::Replay
            && s.replay_analysis_ready.is_none()
            && matches!(s.phase, Phase::Starting | Phase::Running);
        status_row = status_row.when(open_another_replay_visible, |row| {
            row.child(observe_layout(
                design_controls::control_button_listener(
                    "replace-replay",
                    "Open Another…",
                    p,
                    ui_design::ButtonTone::Secondary,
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
                self.source_mode.selected_source() == Source::Camera,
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
                self.source_mode.selected_source() == Source::Synthetic,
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
                self.source_mode.selected_source() == Source::Replay,
                !self.close_state.borrow().blocks_actions(),
                cx.listener(|this, _, _, cx| this.select_source(Source::Replay, cx)),
            ),
            "source-replay",
            self.layout_observations.clone(),
        );
        let connect_camera = observe_layout(
            design_controls::control_button_listener(
                "connect-camera",
                connect_camera_label,
                p,
                ui_design::ButtonTone::Secondary,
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
                        .border(rems(ui_design::HAIRLINE_REM))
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
            design_controls::control_button_listener(
                "primary-capture",
                primary_label,
                p,
                ui_design::ButtonTone::Primary,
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
        let recording_preparation_enabled = preferences.recording_preparation_enabled();
        let calibrated_recording = self.supervisor.calibrated_recording();
        let calibrated_active = calibrated_recording.is_active();
        let preparation_active = self.supervisor.is_recording_preparation_active();
        let record_label = if preparation_active {
            "Preparing…"
        } else {
            self.command_state.recording_label()
        };
        let record_enabled = matches!(s.phase, Phase::Running)
            && self.source_mode.session_source() != Source::Replay
            && !calibrated_active
            && !preparation_active
            && (self.command_state.recording_can_start()
                || self.command_state.recording_can_stop());
        let mut record_toggle = observe_layout(
            design_controls::control_button_listener(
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
                    } else if this.command_state.recording_can_start()
                        && let Err(message) = this.start_recording(cx)
                    {
                        this.status = message;
                        cx.notify();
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
            design_controls::control_button_listener(
                "cancel-preparation-toggle",
                "Cancel Setup",
                p,
                ui_design::ButtonTone::Secondary,
                cx.listener(|this, _, _, cx| this.cancel_recording_preparation(cx)),
                true,
            )
            .w_full()
            .aria_description("Cancel bench preparation without recording.")
        });
        let calibrate_enabled = self.source_mode.session_source() == Source::Camera
            && matches!(s.phase, Phase::Running)
            && !self.close_state.borrow().blocks_actions()
            && !preparation_active
            && (calibrated_active || self.command_state.recording_can_start());
        let calibrate_toggle = observe_layout(
            design_controls::control_button_listener(
                "calibrate-toggle",
                if calibrated_active {
                    "Cancel Calibration"
                } else {
                    "Calibrate Hot Pixels + Record"
                },
                p,
                ui_design::ButtonTone::Secondary,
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
            design_controls::control_button_listener(
                "rerun-toggle",
                self.command_state.rerun_label(),
                p,
                ui_design::ButtonTone::Secondary,
                cx.listener(|this, _, _, cx| this.toggle_rerun(cx)),
                matches!(s.phase, Phase::Running)
                    && self.source_mode.session_source() == Source::Camera
                    && self.command_state.rerun_action_available(),
            )
            .aria_description("Open live events in Rerun."),
            "rerun-toggle",
            self.layout_observations.clone(),
        );
        let rail_open = observe_layout(
            observe_layout(
                design_controls::control_button_listener(
                    "open-recording-rail",
                    ui_design::OPEN_RECORDING_LABEL,
                    p,
                    ui_design::ButtonTone::Secondary,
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
            design_controls::control_button_listener(
                "replay-from-start",
                ui_design::REPLAY_FROM_START_LABEL,
                p,
                ui_design::ButtonTone::Secondary,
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
            design_controls::control_button_listener(
                "preview-focus-toggle",
                "Enter Focus View",
                p,
                ui_design::ButtonTone::Secondary,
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
            design_controls::control_button_listener(
                "preview-focus-exit",
                "Exit Focus View",
                p,
                ui_design::ButtonTone::Secondary,
                cx.listener(|this, _, _, cx| {
                    this.preview_focus_mode = false;
                    cx.notify();
                }),
                true,
            )
            .min_h(rems(ui_design::QUIET_CONTROL_MIN_HEIGHT_REM))
            .aria_description("Restore the rails and timeline. Press Esc to exit focus view."),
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
        let preview_paused = self.command_state.preview_paused() == Some(true);
        let preview_action_available = self.command_state.preview_action_available();
        let pending_bench_targets = self.pending_bench_apply.map(|(targets, _, _)| targets);
        let mut apparatus_statuses =
            ui_design::apparatus_statuses(&ui_design::ApparatusObservation {
                snapshot: &s,
                preview_paused,
                hardware_state,
                hardware_label: &hardware_label,
                hardware_detail: &hardware_detail,
                bench: &bench_state,
                targets: effective_bench_targets,
                wavegen_summary: &bench_preset.wavegen.summary(),
                scope_summary: &bench_preset.scope.summary(),
            });
        if let Some(targets) = pending_bench_targets {
            for status in &mut apparatus_statuses {
                let pending = match status.kind {
                    ui_design::ApparatusKind::Wavegen => targets.includes_wavegen(),
                    ui_design::ApparatusKind::Scope => targets.includes_scope(),
                    ui_design::ApparatusKind::Evk4Preview
                    | ui_design::ApparatusKind::PiezoContact => false,
                };
                if pending {
                    status.health = ui_design::ApparatusHealth::Pending;
                    status.state_label = "Applying…".to_owned();
                    status.detail_lines.push(
                        "Applying the saved preset over USB. The status updates when the instrument answers."
                            .to_owned(),
                    );
                }
            }
        }
        let (hovered_apparatus, droplet_anchors) = {
            let preview = self.preview_view.borrow();
            (preview.hovered_apparatus, preview.apparatus_droplet_bounds)
        };
        let actions_blocked = self.close_state.borrow().blocks_actions();
        let recording_busy = self.command_state.recording_active() == Some(true)
            || self.supervisor.is_recording_preparation_active()
            || self.supervisor.calibrated_recording().is_active();
        let camera_running = matches!(s.phase, Phase::Running) && s.source == Some(Source::Camera);
        let connection = ui_design::CameraConnectionState::from_snapshot(&s);
        let view_handle = cx.entity();
        let preview_view_for_bounds = self.preview_view.clone();
        let apparatus_droplets = apparatus_statuses
            .into_iter()
            .map(|status| {
                let hovered = hovered_apparatus == Some(status.kind);
                let kind = status.kind;
                let anchor_bounds = droplet_anchors
                    .get(kind.index())
                    .copied()
                    .flatten();
                let view_handle = view_handle.clone();
                let preview_view_for_bounds = preview_view_for_bounds.clone();
                let (enabled, action_hint) = match kind {
                    ui_design::ApparatusKind::Evk4Preview => {
                        if actions_blocked {
                            (false, "Capture is closing.")
                        } else {
                            match connection {
                                ui_design::CameraConnectionState::Connected
                                    if preview_action_available =>
                                {
                                    (
                                        true,
                                        if preview_paused {
                                            "Click to resume the camera preview."
                                        } else {
                                            "Click to pause the camera preview."
                                        },
                                    )
                                }
                                ui_design::CameraConnectionState::Connected => {
                                    (false, "Waiting for the preview command to finish.")
                                }
                                ui_design::CameraConnectionState::Connecting
                                | ui_design::CameraConnectionState::Disconnecting => {
                                    (false, "Waiting for the camera to finish changing state.")
                                }
                                ui_design::CameraConnectionState::Disconnected
                                | ui_design::CameraConnectionState::Failed => {
                                    if recording_busy {
                                        (
                                            false,
                                            "Stop recording or calibration before starting the camera preview.",
                                        )
                                    } else if discovery_searching {
                                        (false, "Checking USB for a camera…")
                                    } else {
                                        (true, "Click to start the camera preview.")
                                    }
                                }
                            }
                        }
                    }
                    ui_design::ApparatusKind::PiezoContact => {
                        if actions_blocked {
                            (false, "Capture is closing.")
                        } else if recording_busy {
                            (
                                false,
                                "Stop recording or calibration before reconnecting the piezo.",
                            )
                        } else if camera_running {
                            (true, "Click to reconnect the piezo device.")
                        } else if matches!(s.phase, Phase::Starting | Phase::Stopping) {
                            (
                                false,
                                "Wait for the session to settle before reconnecting the piezo.",
                            )
                        } else {
                            (
                                true,
                                "Click to start the camera preview and connect the piezo.",
                            )
                        }
                    }
                    ui_design::ApparatusKind::Wavegen => {
                        if actions_blocked {
                            (false, "Capture is closing.")
                        } else if recording_busy {
                            (
                                false,
                                "Stop recording or calibration before reconnecting the wavegen.",
                            )
                        } else if pending_bench_targets
                            .is_some_and(|targets| targets.includes_wavegen())
                        {
                            (false, "Applying the saved wavegen preset…")
                        } else if effective_bench_targets.includes_wavegen() {
                            (
                                true,
                                "Click to re-check and apply the saved wavegen preset.",
                            )
                        } else {
                            (
                                true,
                                "Click to connect the wavegen and apply the saved preset.",
                            )
                        }
                    }
                    ui_design::ApparatusKind::Scope => {
                        if actions_blocked {
                            (false, "Capture is closing.")
                        } else if recording_busy {
                            (
                                false,
                                "Stop recording or calibration before reconnecting the scope.",
                            )
                        } else if pending_bench_targets
                            .is_some_and(|targets| targets.includes_scope())
                        {
                            (false, "Applying the saved scope preset…")
                        } else if effective_bench_targets.includes_scope() {
                            (true, "Click to re-check and apply the saved scope preset.")
                        } else {
                            (
                                true,
                                "Click to connect the scope and apply the saved preset.",
                            )
                        }
                    }
                };
                design_controls::status_droplet(
                    &status,
                    hovered,
                    anchor_bounds,
                    p,
                    enabled,
                    action_hint,
                    move |this, cx| this.activate_apparatus_status(kind, cx),
                    move |is_hovered, _, app| {
                        let is_hovered = *is_hovered;
                        view_handle.update(app, |capture, cx| {
                            let changed = {
                                let mut preview = capture.preview_view.borrow_mut();
                                let next = if is_hovered {
                                    Some(kind)
                                } else if preview.hovered_apparatus == Some(kind) {
                                    None
                                } else {
                                    preview.hovered_apparatus
                                };
                                if preview.hovered_apparatus != next {
                                    preview.hovered_apparatus = next;
                                    true
                                } else {
                                    false
                                }
                            };
                            if changed {
                                cx.notify();
                            }
                        });
                    },
                    move |bounds| {
                        let mut preview = preview_view_for_bounds.borrow_mut();
                        if let Some(slot) =
                            preview.apparatus_droplet_bounds.get_mut(kind.index())
                        {
                            *slot = Some(bounds);
                        }
                    },
                    cx,
                )
            })
            .collect::<Vec<_>>();
        let mut cells = apparatus_droplets.into_iter();
        let first_row = cells.by_ref().take(2).collect::<Vec<_>>();
        let second_row = cells.collect::<Vec<_>>();
        let top_bar = design_controls::pane("capture-toolbar", "Session header", p)
            .role(Role::Toolbar)
            .flex_col()
            .items_stretch()
            .gap(rems(ui_design::RAIL_CONTROL_GAP_REM))
            .px_3()
            .py_2()
            .child(status_row)
            .child(
                div()
                    .id("apparatus-status-row")
                    .debug_selector(|| "apparatus-status-row".to_owned())
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(rems(ui_design::RAIL_CONTROL_GAP_REM))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .items_stretch()
                            .gap(rems(ui_design::RAIL_CONTROL_GAP_REM))
                            .children(
                                first_row
                                    .into_iter()
                                    .map(|cell| div().flex_1().min_w_0().child(cell)),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .items_stretch()
                            .gap(rems(ui_design::RAIL_CONTROL_GAP_REM))
                            .children(
                                second_row
                                    .into_iter()
                                    .map(|cell| div().flex_1().min_w_0().child(cell)),
                            ),
                    ),
            )
            .when_some(self.layout_observations.clone(), |bar, observations| {
                bar.child(layout_marker("capture-toolbar", observations))
            });

        let setup = setup_card(
            self,
            &s,
            p,
            SetupCardContext {
                output_folder_name: output_folder_name.clone(),
                hardware_state,
                hardware_label,
                hardware_detail,
            },
            cx,
        );
        let bench_piezo = bench_piezo_card(self, &s, p, preferences, cx);
        let paint_evidence = self.paint_evidence.clone();
        let agent_bridge_enabled = self.agent_bridge.is_some();
        let bridge_wake = self.bridge_command_queue.clone();
        let telemetry = self.telemetry.clone();
        let replay_analysis = self.replay_analysis.clone();
        let preview_source = self.source_mode.session_source();
        let preview_textures = self.preview_textures.clone();
        let preview_errors = self.preview_errors.clone();
        let preview_view = self.preview_view.clone();
        let canvas_frame = preview_frame.clone();
        let preview_accent = p.accent;
        let preview_overlay = p.overlay;
        let event_selection_frozen = preview_view.borrow().has_selection_freeze();
        let preview_caption = if !active_centre_panes.contains(CentrePaneKind::Events) {
            String::new()
        } else if let Some(frame) = canvas_frame.as_ref() {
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
        let centre_view_strip = self.render_centre_view_strip(p, cx);
        let preview_title = self.render_preview_header(
            preview_caption,
            active_centre_panes,
            centre_view_strip,
            p,
            cx,
        );
        let preview_footer = self.render_preview_footer(&s, p, cx);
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
                None => "Unavailable".to_owned(),
            };
            let band_buckets = piezo_frame
                .as_ref()
                .map(|frame| piezo_metric_band_buckets(&frame.buckets))
                .unwrap_or_default();
            let samples_caption = stats.map(|stats| {
                format!(
                    "{} over {}",
                    ui_design::format_count(
                        Some(u64::try_from(stats.samples).unwrap_or(u64::MAX)),
                        ui_design::CountUnit::Samples,
                    ),
                    ui_design::format_duration(Some(ui_design::DurationInput::Seconds(
                        stats.duration_s
                    )))
                )
            });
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
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_wrap()
                        .items_stretch()
                        .gap_2()
                        .child(design_controls::metric_tile(
                            "piezo-median",
                            "Median",
                            value(stats.map_or(0.0, |stats| stats.median_mv)),
                            p,
                        ))
                        .child(design_controls::metric_tile(
                            "piezo-min",
                            "Min",
                            value(stats.map_or(0.0, |stats| stats.min_mv)),
                            p,
                        ))
                        .child(design_controls::metric_tile(
                            "piezo-max",
                            "Max",
                            value(stats.map_or(0.0, |stats| stats.max_mv)),
                            p,
                        )),
                )
                .child(design_controls::quantile_band(
                    "piezo-quantile-band",
                    &band_buckets,
                    "No piezo samples in window",
                    p,
                ))
                .when_some(samples_caption, |pane, caption| {
                    pane.child(quiet_caption(caption, p))
                })
                .child(quiet_caption(
                    "Uncalibrated pin mV. Last 10 s on the device clock.",
                    p,
                ))
        };
        let event_metrics = {
            let diagnostics = s.diagnostics.as_ref();
            let acquisition = diagnostics.map(|diagnostics| &diagnostics.acquisition);
            let preview = diagnostics.map(|diagnostics| &diagnostics.preview);
            let window =
                acquisition.and_then(|acquisition| acquisition.representative_window.as_ref());
            let event_rate_hz = window
                .map(|window| window.total_rate_hz)
                .or_else(|| acquisition.and_then(|acquisition| acquisition.total_rate_hz))
                .or(s.event_rate);
            let total_events = window
                .map(|window| Some(window.total_events))
                .unwrap_or_else(|| acquisition.and_then(|acquisition| acquisition.total_events));
            let positive_events = window
                .map(|window| Some(window.positive_events))
                .unwrap_or_else(|| acquisition.and_then(|acquisition| acquisition.positive_events));
            let negative_events = window
                .map(|window| Some(window.negative_events))
                .unwrap_or_else(|| acquisition.and_then(|acquisition| acquisition.negative_events));
            let window_span = window.map(|window| window.window_duration_us);
            let frame_sequence = preview
                .and_then(|preview| preview.sequence)
                .or_else(|| s.frame.as_ref().map(|frame| frame.sequence));
            let sparkline_buckets = window
                .map(|window| {
                    window
                        .buckets
                        .iter()
                        .map(|bucket| design_controls::StackedSparklineBucket {
                            positive: bucket.positive_events,
                            negative: bucket.negative_events,
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let window_caption = window
                .map(|window| {
                    format!(
                        "Rolling sensor-time window. {} buckets of {} each.",
                        window.buckets.len(),
                        ui_design::format_duration(Some(ui_design::DurationInput::Microseconds(
                            u128::from(window.bucket_duration_us),
                        )))
                    )
                })
                .unwrap_or_else(|| "Representative event window unavailable.".to_owned());
            let association_caption = {
                let accumulation =
                    preview
                        .and_then(|preview| preview.accumulation_ms)
                        .map(|milliseconds| {
                            ui_design::format_duration(Some(
                                ui_design::DurationInput::Milliseconds(u64::from(milliseconds)),
                            ))
                        });
                let frame = frame_sequence.map(|sequence| {
                    ui_design::format_count(Some(sequence), ui_design::CountUnit::Frames)
                });
                match (frame, accumulation) {
                    (Some(frame), Some(accumulation)) => {
                        Some(format!("{frame}. {accumulation} accumulation."))
                    }
                    (Some(frame), None) => Some(frame),
                    (None, Some(accumulation)) => Some(format!("{accumulation} accumulation.")),
                    (None, None) => None,
                }
            };
            let event_tile_row = |first: Stateful<Div>, second: Stateful<Div>| {
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .items_stretch()
                    .gap_2()
                    .child(first.flex_1())
                    .child(second.flex_1())
            };
            let window_total_text =
                ui_design::format_count(total_events, ui_design::CountUnit::Events);
            design_controls::pane("event-details", "Event details", p)
                .pt_3()
                .px_3()
                .pb_3()
                .gap_2()
                .child(section_label("EVENT WINDOW", p))
                .child(event_tile_row(
                    design_controls::metric_tile(
                        "event-window-rate",
                        "Window rate",
                        ui_design::format_rate_hz(event_rate_hz),
                        p,
                    ),
                    design_controls::metric_tile(
                        "event-window-span",
                        "Actual span",
                        ui_design::format_duration(window_span.map(|micros| {
                            ui_design::DurationInput::Microseconds(u128::from(micros))
                        })),
                        p,
                    ),
                ))
                .child(event_tile_row(
                    design_controls::metric_tile(
                        "event-window-on",
                        "ON",
                        ui_design::format_count(positive_events, ui_design::CountUnit::Events),
                        p,
                    ),
                    design_controls::metric_tile(
                        "event-window-off",
                        "OFF",
                        ui_design::format_count(negative_events, ui_design::CountUnit::Events),
                        p,
                    ),
                ))
                .child(
                    div()
                        .id("event-window-total")
                        .debug_selector(|| "event-window-total".to_owned())
                        .role(Role::Group)
                        .aria_label("Window total")
                        .aria_description(window_total_text.clone())
                        .w_full()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px(rems(ui_design::SPACE_SM_REM))
                        .py(rems(ui_design::SPACE_SM_REM))
                        .rounded_md()
                        .border(rems(ui_design::HAIRLINE_REM))
                        .border_color(rgb(p.border).opacity(0.65))
                        .bg(rgb(p.inset))
                        .child(
                            div()
                                .flex_none()
                                .text_size(rems(ui_design::CAPTION_TEXT_REM))
                                .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                                .text_color(rgb(p.secondary))
                                .child("Window total"),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .whitespace_normal()
                                .text_align(gpui::TextAlign::Right)
                                .font_family(ui_design::METRIC_FONT_FAMILY)
                                .text_size(rems(ui_design::METRIC_STAT_VALUE_TEXT_REM))
                                .line_height(rems(ui_design::BODY_LINE_HEIGHT_REM))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.text))
                                .child(window_total_text),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(design_controls::stacked_sparkline(
                            "event-window-sparkline",
                            &sparkline_buckets,
                            "No events in window",
                            p,
                        ))
                        .child(design_controls::sparkline_legend(p)),
                )
                .child(quiet_caption(window_caption, p))
                .when_some(association_caption, |pane, caption| {
                    pane.child(quiet_caption(caption, p))
                })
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
                    let next_view = this.centre_view.toggled();
                    this.set_centre_view(next_view);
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
        .flex_1()
        .min_h(rems(0.0))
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
                        let rem = f32::from(window.rem_size());
                        let plot_pad_px = rem * ui_design::PIEZO_PLOT_PAD_REM;
                        let hairline_px = rem * ui_design::HAIRLINE_REM;
                        let stroke_px = rem * ui_design::PIEZO_STROKE_WIDTH_REM;
                        let selection_handle_px = rem * ui_design::PIEZO_SELECTION_HANDLE_WIDTH_REM;
                        let onset_tick_width_px = rem * ui_design::PIEZO_ONSET_TICK_WIDTH_REM;
                        let onset_tick_height_px = rem * ui_design::PIEZO_ONSET_TICK_HEIGHT_REM;
                        window.paint_quad(gpui::quad(
                            bounds,
                            gpui::Corners::all(px(0.)),
                            rgb(piezo_bg),
                            gpui::Edges::all(px(0.)),
                            gpui::transparent_black(),
                            gpui::BorderStyle::Solid,
                        ));
                        {
                            let mut view = piezo_view_state.borrow_mut();
                            view.bounds = Some(bounds);
                            view.plot_pad_px = plot_pad_px;
                        }
                        let Some(frame) = piezo_canvas_frame.as_ref() else {
                            return;
                        };
                        let width: f32 = bounds.size.width.into();
                        let height: f32 = bounds.size.height.into();
                        let plot_width = width - 2.0 * plot_pad_px;
                        let plot_height = height - 2.0 * plot_pad_px;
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
                                + plot_pad_px
                                + (1.0 - (mv - y_min) / (y_max - y_min)) * plot_height
                        };
                        let x_for = |start_us: u64| -> f32 {
                            f32::from(bounds.origin.x)
                                + plot_pad_px
                                + ((start_us.saturating_sub(visible_start) as f32) / visible_span)
                                    * plot_width
                        };
                        for fraction in [0.25f32, 0.5, 0.75] {
                            window.paint_quad(gpui::quad(
                                Bounds::new(
                                    point(
                                        bounds.origin.x + px(plot_pad_px),
                                        px(y_for(y_min + (y_max - y_min) * fraction)),
                                    ),
                                    size(px(plot_width), px(hairline_px)),
                                ),
                                gpui::Corners::all(px(0.)),
                                rgb(piezo_border).opacity(0.45),
                                gpui::Edges::all(px(0.)),
                                gpui::transparent_black(),
                                gpui::BorderStyle::Solid,
                            ));
                        }
                        if let Some((sel_start, sel_end)) = piezo_overlay_range {
                            let x0 = x_for(sel_start);
                            let x1 = x_for(sel_end);
                            window.paint_quad(gpui::quad(
                                Bounds::new(
                                    point(px(x0), px(f32::from(bounds.origin.y) + plot_pad_px)),
                                    size(px((x1 - x0).max(hairline_px)), px(plot_height)),
                                ),
                                gpui::Corners::all(px(0.)),
                                rgb(piezo_accent).opacity(0.12),
                                gpui::Edges::all(px(0.)),
                                gpui::transparent_black(),
                                gpui::BorderStyle::Solid,
                            ));
                        }
                        let bucket_width =
                            plot_width * piezo_graph::BUCKET_US as f32 / visible_span;
                        let stride = if bucket_width >= hairline_px {
                            1
                        } else {
                            (hairline_px / bucket_width).ceil() as usize
                        };
                        let quad_width = (bucket_width * stride as f32).max(hairline_px);
                        let mut median_line = PathBuilder::stroke(px(stroke_px));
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
                                gpui::transparent_black(),
                                gpui::BorderStyle::Solid,
                            ));
                            let center_x = x + quad_width / 2.0;
                            window.paint_quad(gpui::quad(
                                Bounds::new(
                                    point(
                                        px(center_x - selection_handle_px / 2.0),
                                        px(y_for(bucket.max_mv)),
                                    ),
                                    size(
                                        px(selection_handle_px),
                                        px(y_for(bucket.min_mv) - y_for(bucket.max_mv)),
                                    ),
                                ),
                                gpui::Corners::all(px(0.)),
                                rgb(piezo_accent).opacity(0.45),
                                gpui::Edges::all(px(0.)),
                                gpui::transparent_black(),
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
                                            px(f32::from(bounds.origin.y) + plot_pad_px),
                                        ),
                                        size(px(selection_handle_px), px(plot_height)),
                                    ),
                                    gpui::Corners::all(px(0.)),
                                    rgb(piezo_accent).opacity(0.8),
                                    gpui::Edges::all(px(0.)),
                                    gpui::transparent_black(),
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
                                    point(px(x), bounds.origin.y + px(plot_pad_px)),
                                    size(px(onset_tick_width_px), px(onset_tick_height_px)),
                                ),
                                gpui::Corners::all(px(0.)),
                                rgb(piezo_danger),
                                gpui::Edges::all(px(0.)),
                                gpui::transparent_black(),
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
                    .on_drop(cx.listener(|this, drag: &CentrePaneDrag, _, cx| {
                        this.add_centre_pane(drag.kind);
                        cx.notify();
                    }))
                    .children({
                        let mut rendered_panes = Vec::with_capacity(active_centre_panes.len());
                        let mut contact_pane = Some(piezo_contact_overlay);
                        let mut needle_pane = active_centre_panes
                            .contains(CentrePaneKind::Needle)
                            .then(|| {
                                needle_view::render_needle_pane(
                                    needle_state.clone(),
                                    &bench_state,
                                    preferences,
                                    self.shaker_amplifier_power,
                                    p,
                                    cx,
                                )
                            });
                        for (slot_index, kind) in
                            active_centre_panes.as_slice().iter().copied().enumerate()
                        {
                            let content: AnyElement = match kind {
                                CentrePaneKind::Events => {
                                    let preview_textures = preview_textures.clone();
                                    let canvas_frame = canvas_frame.clone();
                                    let preview_errors = preview_errors.clone();
                                    let preview_view = preview_view.clone();
                                    let replay_analysis = replay_analysis.clone();
                                    let telemetry = telemetry.clone();
                                    let paint_evidence = paint_evidence.clone();
                                    let bridge_wake = bridge_wake.clone();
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
                                    .on_scroll(cx.listener(
                                        |this, event: &gpui::ScrollEvent, _, cx| {
                                            let Some(bounds) = this.preview_view.borrow().bounds
                                            else {
                                                return;
                                            };
                                            let anchor = (
                                                f32::from(event.position.x - bounds.origin.x),
                                                f32::from(event.position.y - bounds.origin.y),
                                            );
                                            let amount = match event.delta {
                                                ScrollDelta::Pixels(delta) => {
                                                    f32::from(delta.y) * 0.01
                                                }
                                                ScrollDelta::Lines(delta) => delta.y * 0.12,
                                            };
                                            this.zoom_preview((-amount).exp2(), Some(anchor), cx);
                                            cx.stop_propagation();
                                        },
                                    ))
                                    .on_pinch(cx.listener(|this, event: &PinchEvent, _, cx| {
                                        let Some(bounds) = this.preview_view.borrow().bounds else {
                                            return;
                                        };
                                        let anchor = (
                                            f32::from(event.position.x - bounds.origin.x),
                                            f32::from(event.position.y - bounds.origin.y),
                                        );
                                        this.zoom_preview(
                                            (1.0 + event.delta).max(0.1),
                                            Some(anchor),
                                            cx,
                                        );
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                                            this.preview_focus_handle.focus(window, cx);
                                            let pos = (
                                                f32::from(event.position.x),
                                                f32::from(event.position.y),
                                            );
                                            let drafting =
                                                this.preview_view.borrow_mut().begin_pointer(
                                                    pos,
                                                    event.modifiers.shift,
                                                    this.source_mode.session_source()
                                                        == Source::Replay,
                                                );
                                            if drafting {
                                                cx.notify();
                                            }
                                        }),
                                    )
                                    .on_mouse_move(cx.listener(
                                        |this, event: &MouseMoveEvent, _, cx| {
                                            if !event.dragging() {
                                                return;
                                            }
                                            let pos = (
                                                f32::from(event.position.x),
                                                f32::from(event.position.y),
                                            );
                                            if this.preview_view.borrow_mut().drag_to(pos) {
                                                cx.notify();
                                            }
                                        },
                                    ))
                                    .on_mouse_up(
                                        MouseButton::Left,
                                        cx.listener(|this, event: &MouseUpEvent, _, cx| {
                                            let pos = (
                                                f32::from(event.position.x),
                                                f32::from(event.position.y),
                                            );
                                            let frame =
                                                this.supervisor.snapshot_shared().frame.clone();
                                            let release = this
                                                .preview_view
                                                .borrow_mut()
                                                .end_pointer(pos, frame);
                                            if let PreviewPointerRelease::RoiDraft(Some(roi)) =
                                                release
                                            {
                                                this.replay_analysis.update(cx, |panel, cx| {
                                                    panel.set_spatial_roi(roi, cx)
                                                });
                                            }
                                            cx.notify();
                                        }),
                                    )
                                    .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                                        if event.click_count() >= 2 {
                                            this.fit_preview(cx);
                                        }
                                    }))
                                    .on_key_down(cx.listener(
                                        |this, event: &KeyDownEvent, _, cx| {
                                            if this.source_mode.session_source() == Source::Replay
                                                && !event.is_held
                                            {
                                                match this.playback_shortcuts() {
                                                    Ok(shortcuts) => {
                                                        if let Some(action) =
                                                            shortcuts.action_for(&event.keystroke)
                                                        {
                                                            this.dispatch_playback_shortcut(
                                                                action, cx,
                                                            );
                                                            cx.stop_propagation();
                                                            return;
                                                        }
                                                    }
                                                    Err(error) => {
                                                        this.status = error.to_string();
                                                        cx.notify();
                                                        return;
                                                    }
                                                }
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
                                                PreviewKeyAction::TogglePreview => {
                                                    this.toggle_preview(cx)
                                                }
                                                PreviewKeyAction::ZoomIn => {
                                                    this.zoom_preview(1.25, None, cx)
                                                }
                                                PreviewKeyAction::ZoomOut => {
                                                    this.zoom_preview(0.8, None, cx)
                                                }
                                                PreviewKeyAction::FitView => this.fit_preview(cx),
                                                PreviewKeyAction::CycleCentreView => {
                                                    let next_view = this.centre_view.toggled();
                                                    this.set_centre_view(next_view);
                                                }
                                                PreviewKeyAction::PanLeft => {
                                                    this.pan_preview(step, 0.0, cx)
                                                }
                                                PreviewKeyAction::PanRight => {
                                                    this.pan_preview(-step, 0.0, cx)
                                                }
                                                PreviewKeyAction::PanUp => {
                                                    this.pan_preview(0.0, step, cx)
                                                }
                                                PreviewKeyAction::PanDown => {
                                                    this.pan_preview(0.0, -step, cx)
                                                }
                                            }
                                            cx.stop_propagation();
                                        },
                                    ))
                                    .child(
                                        canvas(
                                            move |_, _, _| {},
                                            move |bounds, _, window, cx| {
                                                let target = preview_textures
                                                    .borrow()
                                                    .target_for_paint(canvas_frame.as_ref());
                                                let Some(frame) = target else {
                                                    preview_textures
                                                        .borrow_mut()
                                                        .record_painted(None);
                                                    schedule_preview_retirement(
                                                        window,
                                                        view_id,
                                                        preview_textures.clone(),
                                                        preview_errors.clone(),
                                                    );
                                                    return;
                                                };
                                                let rem = f32::from(window.rem_size());
                                                let overlay_radius = rem * ui_design::HAIRLINE_REM;
                                                let overlay_border =
                                                    rem * ui_design::CONTROL_BORDER_REM;
                                                let rect = {
                                                    let mut view = preview_view.borrow_mut();
                                                    view.bounds = Some(bounds);
                                                    view.frame_size = Some((
                                                        frame.sensor_width,
                                                        frame.sensor_height,
                                                    ));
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
                                                        bounds.origin
                                                            + point(px(rect.x), px(rect.y)),
                                                        size(px(rect.width), px(rect.height)),
                                                    );
                                                    let Some(image) =
                                                        preview_texture::legacy_render_image(&frame)
                                                    else {
                                                        preview_errors.borrow_mut().set_paint(
                                                            "preview frame image conversion failed"
                                                                .to_owned(),
                                                        );
                                                        cx.notify(view_id);
                                                        return;
                                                    };
                                                    match window.paint_image(
                                                        bounds,
                                                        image_bounds,
                                                        Default::default(),
                                                        image,
                                                        0,
                                                        false,
                                                    ) {
                                                        Ok(()) => {
                                                            if preview_source == Source::Replay
                                                                && frame.sensor_width > 0
                                                                && frame.sensor_height > 0
                                                            {
                                                                let overlay_roi = {
                                                                    let view =
                                                                        preview_view.borrow();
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
                                                                        / frame.sensor_height
                                                                            as f32;
                                                                    let roi_bounds =
                                                                        Bounds::new(
                                                                            image_bounds.origin
                                                                                + point(
                                                                                    px(roi.x_min
                                                                                        as f32
                                                                                        * sx),
                                                                                    px(roi.y_min
                                                                                        as f32
                                                                                        * sy),
                                                                                ),
                                                                            size(
                                                                                px((roi
                                                                                    .x_max_exclusive
                                                                                    - roi.x_min)
                                                                                    as f32
                                                                                    * sx),
                                                                                px((roi
                                                                                    .y_max_exclusive
                                                                                    - roi.y_min)
                                                                                    as f32
                                                                                    * sy),
                                                                            ),
                                                                        );
                                                                    window.paint_quad(gpui::quad(
                                                                        roi_bounds,
                                                                        gpui::Corners::all(px(
                                                                            overlay_radius,
                                                                        )),
                                                                        rgb(preview_overlay)
                                                                            .opacity(0.10),
                                                                        gpui::Edges::all(px(
                                                                            overlay_border,
                                                                        )),
                                                                        rgb(preview_overlay),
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
                                                            if let Some((start, end)) =
                                                                magnify_draft
                                                            {
                                                                let bounds_left: f32 =
                                                                    bounds.origin.x.into();
                                                                let bounds_top: f32 =
                                                                    bounds.origin.y.into();
                                                                let bounds_right = bounds_left
                                                                    + f32::from(bounds.size.width);
                                                                let bounds_bottom = bounds_top
                                                                    + f32::from(bounds.size.height);
                                                                let x_min =
                                                                    start.0.min(end.0).clamp(
                                                                        bounds_left,
                                                                        bounds_right,
                                                                    );
                                                                let x_max =
                                                                    start.0.max(end.0).clamp(
                                                                        bounds_left,
                                                                        bounds_right,
                                                                    );
                                                                let y_min =
                                                                    start.1.min(end.1).clamp(
                                                                        bounds_top,
                                                                        bounds_bottom,
                                                                    );
                                                                let y_max =
                                                                    start.1.max(end.1).clamp(
                                                                        bounds_top,
                                                                        bounds_bottom,
                                                                    );
                                                                if x_max > x_min && y_max > y_min {
                                                                    window.paint_quad(gpui::quad(
                                                                        Bounds::new(
                                                                            point(
                                                                                px(x_min),
                                                                                px(y_min),
                                                                            ),
                                                                            size(
                                                                                px(x_max - x_min),
                                                                                px(y_max - y_min),
                                                                            ),
                                                                        ),
                                                                        gpui::Corners::all(px(
                                                                            overlay_radius,
                                                                        )),
                                                                        rgb(preview_accent)
                                                                            .opacity(0.15),
                                                                        gpui::Edges::all(px(
                                                                            overlay_border,
                                                                        )),
                                                                        rgb(preview_accent),
                                                                        gpui::BorderStyle::Solid,
                                                                    ));
                                                                }
                                                            }
                                                            preview_textures
                                                                .borrow_mut()
                                                                .record_painted(Some(
                                                                    frame.clone(),
                                                                ));
                                                            let changed = preview_errors
                                                                .borrow_mut()
                                                                .clear_paint();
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
                                                                telemetry.update(
                                                                    cx,
                                                                    |panel, cx| {
                                                                        panel.observe_painted_frame(
                                                                            preview_source,
                                                                            frame.sequence,
                                                                            cx,
                                                                        )
                                                                    },
                                                                );
                                                                let positive = frame.positive_count;
                                                                let negative = frame.negative_count;
                                                                paint_evidence.set((
                                                                    frame.sequence,
                                                                    positive,
                                                                    negative,
                                                                ));
                                                                if agent_bridge_enabled {
                                                                    bridge_wake.notify();
                                                                }
                                                                if preview_source == Source::Replay
                                                                {
                                                                    replay_analysis.update(
                                                                        cx,
                                                                        |panel, cx| {
                                                                            panel.preview_frame_painted(
                                                                                frame.sequence,
                                                                                frame.sensor_clock_us,
                                                                                cx,
                                                                            );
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
                                    .when(event_selection_frozen && !focus_mode, |pane| {
                                        pane.child(
                                            div()
                                                .id("preview-frozen-hint")
                                                .debug_selector(|| "preview-frozen-hint".to_owned())
                                                .absolute()
                                                .top_2()
                                                .left_2()
                                                .px_2()
                                                .py_1()
                                                .rounded_sm()
                                                .bg(rgb(p.surface))
                                                .border(rems(ui_design::HAIRLINE_REM))
                                                .border_color(rgb(p.accent))
                                                .text_size(rems(ui_design::CAPTION_TEXT_REM))
                                                .line_height(rems(
                                                    ui_design::CAPTION_LINE_HEIGHT_REM,
                                                ))
                                                .text_color(rgb(p.secondary))
                                                .child("Frozen. Esc to exit."),
                                        )
                                    })
                                    .when_some(
                                        self.layout_observations.clone(),
                                        |pane, observations| {
                                            pane.child(layout_marker("event-image", observations))
                                        },
                                    )
                                    .into_any_element()
                                }
                                CentrePaneKind::Contact => contact_pane.take().map_or_else(
                                    || div().into_any_element(),
                                    |pane| pane.into_any_element(),
                                ),
                                CentrePaneKind::Needle => needle_pane.take().map_or_else(
                                    || div().into_any_element(),
                                    |pane| pane.into_any_element(),
                                ),
                            };
                            let slot_id = kind.slot_debug_id();
                            let slot = design_controls::pane_slot(slot_id, kind.title()).on_drop(
                                cx.listener(move |this, drag: &CentrePaneDrag, _, cx| {
                                    this.place_centre_pane_on_slot(drag.kind, slot_index);
                                    cx.notify();
                                }),
                            );
                            rendered_panes.push(slot.child(content).into_any_element());
                        }
                        rendered_panes
                    })
                    .when(focus_mode, |panes| {
                        panes.child(
                            div()
                                .absolute()
                                .top_2()
                                .right_2()
                                .p_1()
                                .rounded_md()
                                .bg(rgb(p.surface))
                                .border(rems(ui_design::HAIRLINE_REM))
                                .border_color(rgb(p.border))
                                .child(focus_exit),
                        )
                    }),
            )
            .when(
                !focus_mode && self.source_mode.session_source() != Source::Replay,
                |preview| preview.child(preview_footer),
            )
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
            output_folder_name.as_ref(),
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
            .border(rems(ui_design::HAIRLINE_REM))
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
        let calibration_warning = (self.source_mode.session_source() == Source::Camera
            && !calibrated_active
            && !s.hot_pixel_calibration.is_current())
        .then_some("Hot pixels not calibrated.");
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
        ) = (
            preferences.darken_bench_displays(),
            preferences.auto_setup_bench(),
            preferences.auto_setup_camera_connect(),
            preferences.auto_setup_hot_pixel_calibration(),
            preferences.auto_setup_wavegen(),
            preferences.auto_setup_scope(),
        );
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
            effective_bench_targets,
            bench_requirements.darken_displays,
            &bench_state,
        );
        let piezo_recording_alert =
            s.diagnostics
                .as_ref()
                .and_then(|diagnostics| match diagnostics.piezo.phase {
                    Some(capture_protocol::wire::PiezoPhase::Failed) => {
                        Some(design_controls::AlertState::danger(
                            "Piezo contact failed",
                            ensure_sentence_period(
                                diagnostics
                                    .piezo
                                    .message
                                    .as_deref()
                                    .unwrap_or("The piezo device could not be opened."),
                            ),
                        ))
                    }
                    Some(capture_protocol::wire::PiezoPhase::Absent)
                        if matches!(s.phase, Phase::Running)
                            && s.source == Some(Source::Camera) =>
                    {
                        Some(design_controls::AlertState::warning(
                            "Piezo contact not found",
                            ensure_sentence_period(
                                diagnostics
                                    .piezo
                                    .message
                                    .as_deref()
                                    .unwrap_or("No piezo serial device is available on USB."),
                            ),
                        ))
                    }
                    _ => None,
                });
        let recording_blocked_alert = command_problem
            .as_ref()
            .filter(|problem| problem.topic == command_state::NoticeTopic::Recording)
            .map(command_problem_alert)
            .or_else(|| preparation_alert.clone())
            .or_else(|| calibration_alert.clone())
            .or_else(|| bench_alert.clone())
            .or(piezo_recording_alert)
            .filter(|alert| alert.tone == design_controls::AlertTone::Danger);
        if let Some(alert) = recording_blocked_alert.as_ref() {
            let color = alert.tone.color(p);
            record_toggle = record_toggle
                .border_color(rgb(color))
                .bg(rgb(color).opacity(0.2))
                .text_color(rgb(p.text))
                .aria_description(alert.complete_description());
        }
        let diagnostics_shows_preparation =
            preview_error.is_none() && command_problem.is_none() && preparation_alert.is_some();
        let diagnostics_shows_calibration = preview_error.is_none()
            && command_problem.is_none()
            && preparation_alert.is_none()
            && calibration_alert.is_some();
        let diagnostics_shows_bench = preview_error.is_none()
            && command_problem.is_none()
            && preparation_alert.is_none()
            && calibration_alert.is_none()
            && bench_alert.is_some();
        let bench_setup_status = match self.bench_setup_status() {
            Ok(status) => status,
            Err(error) => Some(error.to_string()),
        };
        let preparation_status = self.recording_preparation_status();
        let recording_auto_setup_toggle = design_controls::toggle_tile(
            "◈",
            p.secondary,
            "Auto-setup bench",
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
        let recording_auto_connect_toggle = design_controls::toggle_tile(
            "◉",
            p.secondary,
            "Auto-connect EVK4",
            p,
            design_controls::toggle_switch(
                "recording-auto-connect-toggle",
                "Auto-connect EVK4",
                "Start the camera preview at launch",
                p,
                auto_connect_selected,
                move |this, cx| this.toggle_bench_section(BenchSectionToggle::CameraConnect, cx),
                &*cx,
            ),
        );
        let recording_auto_calibrate_toggle = auto_setup_bench_selected.then(|| {
            design_controls::toggle_tile(
                "✦",
                p.secondary,
                "Pre-calibrate pixels",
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
            design_controls::toggle_tile(
                "∿",
                p.secondary,
                "Wavegen 33521A",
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
            design_controls::toggle_tile(
                "⌁",
                p.secondary,
                "Scope DSO-X 2024A",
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
            design_controls::control_button_listener(
                "recording-bench-settings",
                "Bench Preset Settings…",
                p,
                ui_design::ButtonTone::Secondary,
                cx.listener(|this, _, _, cx| {
                    this.open_settings_group(settings::SettingsGroup::BenchInstruments, cx)
                }),
                true,
            )
            .w_full()
            .aria_description("Edit bench presets in Settings")
        });
        let recording_bench_toggle = design_controls::toggle_tile(
            "◐",
            p.secondary,
            "Darken bench displays",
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
        let voice_commands_selected = preferences.voice_commands();
        let voice_status = voice_commands_selected.then(|| {
            match try_lock_voice_listener_status(&self.voice_listener_status) {
                Ok(status) => voice_listener_caption(&status),
                Err(error) => error.to_string(),
            }
        });
        let recording_voice_toggle = design_controls::toggle_tile(
            "♪",
            p.secondary,
            "Voice commands",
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
        let recording_toggle_tiles = div()
            .id("recording-toggle-grid")
            .debug_selector(|| "recording-toggle-grid".to_owned())
            .w_full()
            .min_w_0()
            .flex()
            .flex_wrap()
            .gap_2()
            .children(
                [
                    Some(recording_auto_setup_toggle),
                    Some(recording_auto_connect_toggle),
                    recording_auto_calibrate_toggle,
                    recording_auto_wavegen_toggle,
                    recording_auto_scope_toggle,
                    Some(recording_bench_toggle),
                    Some(recording_voice_toggle),
                ]
                .into_iter()
                .flatten()
                .map(|tile| {
                    div()
                        .flex_basis(rems(ui_design::RECORDING_TOGGLE_TILE_BASIS_REM))
                        .flex_grow(1.0)
                        .min_w_0()
                        .child(tile)
                }),
            );
        let actions_blocked = self.close_state.borrow().blocks_actions();
        let amplifier_on = self.shaker_amplifier_power.is_on();
        let amplifier_caption = if amplifier_on {
            "Power amplifier marked ON (operator check)."
        } else {
            "Power amplifier OFF: no drive reaches the shaker needle."
        };
        let recording_amplifier_row = div()
            .w_full()
            .min_w_0()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(p.text))
                            .child("Power amplifier"),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .whitespace_normal()
                            .text_size(rems(ui_design::CAPTION_TEXT_REM))
                            .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                            .text_color(rgb(if amplifier_on { p.success } else { p.warning }))
                            .child(amplifier_caption),
                    ),
            )
            .child(design_controls::toggle_switch(
                "recording-shaker-amplifier-toggle",
                "Shaker power amplifier",
                "Mark the external power amplifier ON after confirming it is switched on",
                p,
                amplifier_on,
                move |this, cx| this.toggle_shaker_amplifier_power(cx),
                &*cx,
            ));
        let reconnect_all_enabled = !actions_blocked
            && !preparation_active
            && !calibrated_active
            && self.command_state.recording_active() != Some(true);
        let calibration_caption = calibration_status
            .clone()
            .or_else(|| calibration_warning.map(str::to_owned));
        let recording_controls = design_controls::titled_pane(
            "recording-pane",
            "Recording",
            card_title("Recording"),
            p,
        )
        .child(recording_name_row)
        .child(record_toggle)
        .when_some(cancel_preparation_toggle, |card, control| {
            card.child(control)
        })
        .child(calibrate_toggle.w_full())
        .child(
            design_controls::control_button_listener(
                "reconnect-all",
                "Reconnect All",
                p,
                ui_design::ButtonTone::Secondary,
                cx.listener(|this, _, _, cx| this.reconnect_all_hardware(cx)),
                reconnect_all_enabled,
            )
            .w_full()
            .aria_description(
                "Reconnect EVK4, piezo, wavegen and scope, then reapply the saved bench presets.",
            ),
        )
        .child(recording_amplifier_row)
        .when_some(
            calibration_caption.filter(|_| !diagnostics_shows_calibration),
            |card, status| card.child(quiet_caption(status, p)),
        )
        .child(recording_toggle_tiles)
        .when_some(recording_bench_settings, |card, control| {
            card.child(control)
        })
        .when_some(
            preparation_status.filter(|_| !diagnostics_shows_preparation),
            |card, status| card.child(quiet_caption(status, p)),
        )
        .when_some(
            bench_setup_status.filter(|_| !diagnostics_shows_bench),
            |card, status| card.child(quiet_caption(status, p)),
        )
        .when_some(voice_status, |card, status| {
            card.child(quiet_caption(status, p))
        })
        .when_some(
            bench_status.filter(|_| !diagnostics_shows_bench),
            |card, status| card.child(quiet_caption(status, p)),
        )
        .child(
            ui_design::action_row()
                .child(
                    design_controls::control_button_listener(
                        "choose-folder",
                        "Change Folder",
                        p,
                        ui_design::ButtonTone::Secondary,
                        cx.listener(|this, _, _, cx| this.choose_output(cx)),
                        !active,
                    )
                    .flex_1(),
                )
                .child(
                    design_controls::control_button_listener(
                        "open-output-folder",
                        "Open Folder",
                        p,
                        ui_design::ButtonTone::Secondary,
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

        let telemetry_summary_pills = {
            let panel = self.telemetry.read(cx);
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .gap_1()
                .children(panel.compact_summary_parts().iter().cloned().map(|part| {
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
                }))
        };
        let telemetry_summary = div()
            .id("telemetry-summary")
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .items_stretch()
            .gap_2()
            .child(telemetry_summary_pills)
            .child(div().w_full().flex().justify_end().child(observe_layout(
                design_controls::control_button_listener(
                    "telemetry-details-toggle",
                    telemetry_details_label(self.show_telemetry_details),
                    p,
                    ui_design::ButtonTone::Secondary,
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
            .debug_selector(|| "telemetry-details".to_owned())
            .w_full()
            .min_w_0()
            .child(self.telemetry.clone())
            .when_some(self.layout_observations.clone(), |details, observations| {
                details.child(layout_marker("telemetry-details", observations))
            });
        let telemetry_details = design_controls::contain_scroll_propagation(telemetry_details);
        let session_details_available = true;
        let status_text = if (s.phase == Phase::Idle
            || (self.source_mode.session_source() == Source::Replay && s.phase == Phase::Completed))
            && !self.status.is_empty()
        {
            self.status.clone()
        } else {
            phase.to_owned()
        };
        let status_symbol = if active { "●" } else { "○" };
        let session_error_present = session_diagnostic.is_some();
        let session_error_entry = session_diagnostic.as_ref().and_then(|diagnostic| {
            let tone = if diagnostic.kind == session_diagnostics::DiagnosticKind::CameraUnavailable
            {
                design_controls::AlertTone::Warning
            } else {
                design_controls::AlertTone::Danger
            };
            let retry_enabled = diagnostic.can_retry_camera() && !active;
            let details_toggle = observe_layout(
                design_controls::control_button_listener(
                    "session-error-details-toggle",
                    if self.show_error_details {
                        "Hide Details"
                    } else {
                        "Show Details"
                    },
                    p,
                    ui_design::ButtonTone::Secondary,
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
                design_controls::control_button_listener(
                    "session-error-copy",
                    "Copy Details",
                    p,
                    ui_design::ButtonTone::Secondary,
                    cx.listener(|this, _, _, cx| this.copy_session_error_details(cx)),
                    true,
                ),
                "session-error-copy",
                self.layout_observations.clone(),
            );
            let retry_button = observe_layout(
                design_controls::control_button_listener(
                    "session-error-retry",
                    "Retry Camera",
                    p,
                    ui_design::ButtonTone::Secondary,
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
                    .max_h(rems(ui_design::SESSION_DIAGNOSTICS_MAX_HEIGHT_REM))
                    .font_family(ui_design::METRIC_FONT_FAMILY)
                    .text_size(rems(ui_design::CAPTION_TEXT_REM))
                    .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                    .text_color(rgb(p.secondary))
                    .child(diagnostic.display_detail());
                if let Some(observations) = self.layout_observations.clone() {
                    details =
                        details.child(layout_marker("session-error-detail-text", observations));
                }
                body.push(design_controls::nested_y_scroll(details).into_any_element());
            }
            if let Some(observations) = self.layout_observations.clone() {
                body.push(
                    layout_marker("session-error-panel-bounds", observations).into_any_element(),
                );
            }
            notification_entry(
                NotificationKind::SessionError,
                "session-error-panel",
                "Dismiss session error",
                design_controls::AlertState::new(tone, diagnostic.title(), ""),
                body,
                actions,
                &self.dismissed_notifications,
            )
        });
        let piezo_diagnostics = s.diagnostics.as_ref().map(|diagnostics| &diagnostics.piezo);
        let recording_busy = self.command_state.recording_active() == Some(true)
            || self.supervisor.is_recording_preparation_active()
            || self.supervisor.calibrated_recording().is_active();
        let bench_actions_enabled = !actions_blocked && !recording_busy;
        let camera_running = matches!(s.phase, Phase::Running) && s.source == Some(Source::Camera);
        let piezo_reconnect_available =
            piezo_reconnect_enabled(camera_running, recording_busy, actions_blocked);
        let details_toggle = session_details_available.then(|| {
            observe_layout(
                design_controls::control_button_listener(
                    "session-details-toggle",
                    session_details_label(self.show_session_details),
                    p,
                    ui_design::ButtonTone::Secondary,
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
                design_controls::control_button_listener(
                    "session-diagnostics-copy",
                    "Copy Diagnostics",
                    p,
                    ui_design::ButtonTone::Secondary,
                    cx.listener(|this, _, _, cx| this.copy_diagnostics(cx)),
                    true,
                ),
                "session-diagnostics-copy",
                self.layout_observations.clone(),
            )
        });
        let details_actions = details_toggle.zip(diagnostics_copy);
        let details_panel = (self.show_session_details && session_details_available).then(|| {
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
            let session_detail_text = if detail_parts.is_empty() {
                "No active session guidance.".to_owned()
            } else {
                detail_parts.join("\n")
            };
            let technical_detail_text = technical_diagnostics_text(
                &s,
                self.source_mode.session_source(),
                &bench_state,
                effective_bench_targets,
            );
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
                        .text_size(rems(ui_design::CAPTION_TEXT_REM))
                        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.secondary))
                        .child("Guidance"),
                )
                .child(design_controls::nested_y_scroll(
                    div()
                        .id("session-details-text")
                        .w_full()
                        .min_w_0()
                        .max_h(rems(ui_design::SESSION_GUIDANCE_MAX_HEIGHT_REM))
                        .whitespace_normal()
                        .text_size(rems(ui_design::CAPTION_TEXT_REM))
                        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                        .text_color(rgb(p.text))
                        .child(session_detail_text),
                ))
                .child(
                    div()
                        .text_size(rems(ui_design::CAPTION_TEXT_REM))
                        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.secondary))
                        .child("Technical details"),
                )
                .child(design_controls::nested_y_scroll(
                    div()
                        .id("session-technical-details")
                        .debug_selector(|| "session-technical-details".to_owned())
                        .w_full()
                        .min_w_0()
                        .max_h(rems(ui_design::SESSION_DIAGNOSTICS_MAX_HEIGHT_REM))
                        .font_family(ui_design::METRIC_FONT_FAMILY)
                        .text_size(rems(ui_design::CAPTION_TEXT_REM))
                        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                        .text_color(rgb(p.secondary))
                        .child(
                            div()
                                .id("session-technical-details-content")
                                .debug_selector(|| "session-technical-details-content".to_owned())
                                .child(technical_detail_text),
                        ),
                ))
                .child(div().flex().flex_wrap().gap_2().child(
                    design_controls::control_button_listener(
                        "session-details-copy",
                        "Copy Diagnostics",
                        p,
                        ui_design::ButtonTone::Secondary,
                        cx.listener(|this, _, _, cx| this.copy_diagnostics(cx)),
                        true,
                    ),
                ))
                .when_some(self.layout_observations.clone(), |details, observations| {
                    details.child(layout_marker("session-details-bounds", observations))
                })
        });
        let piezo_alert = if camera_running {
            match piezo_diagnostics.and_then(|diagnostics| diagnostics.phase) {
                Some(capture_protocol::wire::PiezoPhase::Failed) => {
                    Some(design_controls::AlertState::danger(
                        "Piezo contact failed",
                        ensure_sentence_period(
                            piezo_diagnostics
                                .and_then(|diagnostics| diagnostics.message.as_deref())
                                .unwrap_or("The piezo device could not be opened."),
                        ),
                    ))
                }
                Some(capture_protocol::wire::PiezoPhase::Absent) => Some(
                    design_controls::AlertState::warning(
                        "Piezo contact not found",
                        ensure_sentence_period(
                            piezo_diagnostics
                                .and_then(|diagnostics| diagnostics.message.as_deref())
                                .unwrap_or("No piezo serial device is available on USB."),
                        ),
                    )
                    .with_detail("Check the USB cable and dock, then reconnect the piezo."),
                ),
                _ => None,
            }
        } else {
            None
        };
        let mut notification_entries: Vec<
            design_controls::NotificationTrayEntry<NotificationKind>,
        > = Vec::new();
        if let Some(entry) = session_error_entry {
            notification_entries.push(entry);
        }
        let piezo_alert_visible = piezo_alert.as_ref().is_some_and(|alert| {
            notification_is_visible(NotificationKind::PiezoContact, alert.tone)
        });
        let bench_alert_visible = bench_alert.as_ref().is_some_and(|alert| {
            notification_is_visible(NotificationKind::BenchInstruments, alert.tone)
        });
        if let Some(error) = preview_error.as_ref()
            && let Some(entry) = notification_entry(
                NotificationKind::PreviewFailure,
                "diagnostics-preview-alert",
                "Dismiss preview failure",
                design_controls::AlertState::danger(
                    "Preview failed",
                    ensure_sentence_period(&normalize_sentence_joins(error)),
                ),
                Vec::new(),
                Vec::new(),
                &self.dismissed_notifications,
            )
        {
            notification_entries.push(entry);
        }
        if let Some(problem) = command_problem.as_ref() {
            let mut actions = Vec::new();
            let lower = problem.message.to_ascii_lowercase();
            if !piezo_alert_visible && lower.contains("piezo") {
                actions.push(
                    design_controls::control_button_listener(
                        "diagnostics-reconnect-piezo",
                        "Reconnect Piezo",
                        p,
                        ui_design::ButtonTone::Secondary,
                        cx.listener(|this, _, _, cx| this.reconnect_piezo(cx)),
                        piezo_reconnect_available,
                    )
                    .into_any_element(),
                );
            }
            if !bench_alert_visible
                && ["bench", "wavegen", "scope", "display", "usb"]
                    .iter()
                    .any(|term| lower.contains(term))
            {
                actions.push(
                    design_controls::control_button_listener(
                        "diagnostics-recheck-usb",
                        "Recheck USB",
                        p,
                        ui_design::ButtonTone::Secondary,
                        cx.listener(|this, _, _, cx| this.recheck_bench_usb(cx)),
                        bench_actions_enabled,
                    )
                    .into_any_element(),
                );
                if effective_bench_targets.includes_wavegen() {
                    actions.push(
                        design_controls::control_button_listener(
                            "diagnostics-apply-wavegen",
                            "Apply Wavegen Settings",
                            p,
                            ui_design::ButtonTone::Secondary,
                            cx.listener(|this, _, _, cx| {
                                this.apply_bench_instrument(
                                    native_instruments::BenchInstrumentTargets::WavegenOnly,
                                    cx,
                                )
                            }),
                            bench_actions_enabled,
                        )
                        .into_any_element(),
                    );
                }
                if effective_bench_targets.includes_scope() {
                    actions.push(
                        design_controls::control_button_listener(
                            "diagnostics-apply-scope",
                            "Apply Scope Settings",
                            p,
                            ui_design::ButtonTone::Secondary,
                            cx.listener(|this, _, _, cx| {
                                this.apply_bench_instrument(
                                    native_instruments::BenchInstrumentTargets::ScopeOnly,
                                    cx,
                                )
                            }),
                            bench_actions_enabled,
                        )
                        .into_any_element(),
                    );
                }
            }
            if let Some(entry) = notification_entry(
                NotificationKind::CommandProblem,
                "diagnostics-command-alert",
                "Dismiss command problem",
                command_problem_alert(problem),
                Vec::new(),
                actions,
                &self.dismissed_notifications,
            ) {
                notification_entries.push(entry);
            }
        }
        if let Some(alert) = preparation_alert.clone()
            && let Some(entry) = notification_entry(
                NotificationKind::RecordingPreparation,
                "diagnostics-preparation-alert",
                "Dismiss recording preparation alert",
                alert,
                Vec::new(),
                Vec::new(),
                &self.dismissed_notifications,
            )
        {
            notification_entries.push(entry);
        }
        if let Some(alert) = calibration_alert.clone()
            && let Some(entry) = notification_entry(
                NotificationKind::Calibration,
                "diagnostics-calibration-alert",
                "Dismiss calibration alert",
                alert,
                Vec::new(),
                Vec::new(),
                &self.dismissed_notifications,
            )
        {
            notification_entries.push(entry);
        }
        if let Some(alert) = bench_alert.clone() {
            let mut actions = Vec::new();
            if !effective_bench_targets.is_empty() {
                actions.push(
                    design_controls::control_button_listener(
                        "diagnostics-recheck-usb",
                        "Recheck USB",
                        p,
                        ui_design::ButtonTone::Secondary,
                        cx.listener(|this, _, _, cx| this.recheck_bench_usb(cx)),
                        bench_actions_enabled,
                    )
                    .into_any_element(),
                );
                if effective_bench_targets.includes_wavegen() {
                    actions.push(
                        design_controls::control_button_listener(
                            "diagnostics-apply-wavegen",
                            "Apply Wavegen Settings",
                            p,
                            ui_design::ButtonTone::Secondary,
                            cx.listener(|this, _, _, cx| {
                                this.apply_bench_instrument(
                                    native_instruments::BenchInstrumentTargets::WavegenOnly,
                                    cx,
                                )
                            }),
                            bench_actions_enabled,
                        )
                        .into_any_element(),
                    );
                }
                if effective_bench_targets.includes_scope() {
                    actions.push(
                        design_controls::control_button_listener(
                            "diagnostics-apply-scope",
                            "Apply Scope Settings",
                            p,
                            ui_design::ButtonTone::Secondary,
                            cx.listener(|this, _, _, cx| {
                                this.apply_bench_instrument(
                                    native_instruments::BenchInstrumentTargets::ScopeOnly,
                                    cx,
                                )
                            }),
                            bench_actions_enabled,
                        )
                        .into_any_element(),
                    );
                }
            }
            if let Some(entry) = notification_entry(
                NotificationKind::BenchInstruments,
                "diagnostics-bench-alert",
                "Dismiss bench instrument alert",
                alert,
                Vec::new(),
                actions,
                &self.dismissed_notifications,
            ) {
                notification_entries.push(entry);
            }
        }
        if let Some(alert) = piezo_alert
            && let Some(entry) = notification_entry(
                NotificationKind::PiezoContact,
                "diagnostics-piezo-alert",
                "Dismiss piezo alert",
                alert,
                Vec::new(),
                vec![
                    design_controls::control_button_listener(
                        "diagnostics-reconnect-piezo",
                        "Reconnect Piezo",
                        p,
                        ui_design::ButtonTone::Secondary,
                        cx.listener(|this, _, _, cx| this.reconnect_piezo(cx)),
                        piezo_reconnect_available,
                    )
                    .into_any_element(),
                ],
                &self.dismissed_notifications,
            )
        {
            notification_entries.push(entry);
        }
        if (self.settings_load_warning.is_some() || preferences_error.is_some())
            && let Some(entry) = notification_entry(
                NotificationKind::Settings,
                "settings-warning",
                "Dismiss settings warning",
                match preferences_error {
                    Some(error) => design_controls::AlertState::danger(
                        "Settings unavailable",
                        error.to_string(),
                    ),
                    None => design_controls::AlertState::warning(
                        "Settings need attention",
                        "Settings couldn't be loaded. Defaults are active.",
                    ),
                },
                Vec::new(),
                vec![
                    design_controls::control_button_listener(
                        "settings-warning-open",
                        "Review Settings",
                        p,
                        ui_design::ButtonTone::Secondary,
                        cx.listener(|this, _, _, cx| this.show_settings(cx)),
                        true,
                    )
                    .into_any_element(),
                ],
                &self.dismissed_notifications,
            )
        {
            notification_entries.push(entry);
        }
        let notification_tray = (!notification_entries.is_empty()).then(|| {
            design_controls::notification_tray(
                notification_entries,
                p,
                |this, kind, cx| this.dismiss_notification(kind, cx),
                cx,
            )
        });
        let bench_details = bench_failure_details(&bench_state);
        let bench_details_panel = (!bench_details.is_empty()).then(|| {
            div()
                .id("diagnostics-bench-details")
                .debug_selector(|| "diagnostics-bench-details".to_owned())
                .role(Role::Group)
                .aria_label("Bench instrument technical details")
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .p_2()
                .rounded_md()
                .border(rems(ui_design::HAIRLINE_REM))
                .border_color(rgb(p.border))
                .bg(rgb(p.inset))
                .child(
                    div()
                        .text_size(rems(ui_design::CAPTION_TEXT_REM))
                        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.secondary))
                        .child("BENCH INSTRUMENT DETAILS"),
                )
                .children(bench_details.into_iter().map(|(label, detail)| {
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_size(rems(ui_design::CAPTION_TEXT_REM))
                                .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(p.text))
                                .child(label),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .whitespace_normal()
                                .font_family(ui_design::METRIC_FONT_FAMILY)
                                .text_size(rems(ui_design::CAPTION_TEXT_REM))
                                .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                                .text_color(rgb(p.secondary))
                                .child(detail.to_owned()),
                        )
                }))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(rems(ui_design::CAPTION_TEXT_REM))
                        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                        .text_color(rgb(p.secondary))
                        .child("Full bench log: ~/Library/Logs/Prophesee Capture/bench.log"),
                )
        });
        let mut diagnostics_pane = div()
            .id("session-status")
            .role(Role::Status)
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2();
        if !session_error_present {
            diagnostics_pane = diagnostics_pane.child(
                div()
                    .w_full()
                    .min_w(rems(0.0))
                    .text_color(rgb(p.secondary))
                    .child(format!("{status_symbol} {status_text}")),
            );
        }
        diagnostics_pane =
            diagnostics_pane.when_some(bench_details_panel, |pane, panel| pane.child(panel));
        if !self.status.is_empty() && active {
            diagnostics_pane = diagnostics_pane.child(
                div()
                    .id("session-action-status")
                    .debug_selector(|| "session-action-status".to_owned())
                    .w_full()
                    .min_w(rems(0.0))
                    .whitespace_normal()
                    .text_size(rems(ui_design::CAPTION_TEXT_REM))
                    .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                    .text_color(rgb(p.accent))
                    .child(self.status.clone()),
            );
        }
        let diagnostics_pane = diagnostics_pane
            .when_some(
                details_actions,
                |pane, (details_toggle, diagnostics_copy)| {
                    pane.child(
                        ui_design::action_row()
                            .child(details_toggle)
                            .child(diagnostics_copy),
                    )
                },
            )
            .when_some(details_panel, |pane, details_panel| {
                pane.child(details_panel)
            })
            .when_some(self.layout_observations.clone(), |pane, observations| {
                pane.child(layout_marker("session-status", observations))
            });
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
            left_rail = design_controls::nested_y_scroll(
                left_rail
                    .w(px(self.layout_state.width(RailSide::Left)))
                    .min_w(rems(ui_design::RAIL_MIN_WIDTH_REM))
                    .flex_shrink(0.0)
                    .h_full()
                    .min_h_0(),
            );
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
            .when(
                self.source_mode.session_source() != Source::Replay,
                |rail| rail.child(setup).child(bench_piezo),
            )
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
        let show_event_details = active_centre_panes.contains(CentrePaneKind::Events);
        let show_contact_details = active_centre_panes.contains(CentrePaneKind::Contact);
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
            right_rail = design_controls::nested_y_scroll(
                right_rail
                    .w(px(self.layout_state.width(RailSide::Right)))
                    .min_w(rems(ui_design::RAIL_MIN_WIDTH_REM))
                    .flex_shrink(0.0)
                    .h_full()
                    .min_h_0(),
            );
        } else {
            right_rail = right_rail.w_full();
        }
        let right_rail = right_rail
            .when(
                self.source_mode.session_source() != Source::Replay,
                |rail| rail.child(recording_controls),
            )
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
                            .when(
                                self.source_mode.session_source() != Source::Replay,
                                |body| body.child(rerun_toggle.w_full()),
                            ),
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
                    .child(diagnostics_pane),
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
        let body = self.render_capture_body(
            super::layout::CaptureBodyArgs {
                focus_mode,
                layout,
                left_rail,
                right_rail,
                center,
                palette: p,
            },
            cx,
        );
        let body = div()
            .id("capture-workspace")
            .relative()
            .w_full()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(body)
            .when_some(notification_tray, |workspace, tray| workspace.child(tray));

        let command_palette_overlay = match self.command_palette.as_ref() {
            Some(state) => {
                let palette_entries = self.palette_entries_for(state).unwrap_or_default();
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
                    let Some(mut state) = this.command_palette.clone() else {
                        return;
                    };
                    match key {
                        "escape" => {
                            this.command_palette = None;
                            let focus_handle = this.focus_handle.clone();
                            window.focus(&focus_handle, cx);
                            cx.notify();
                        }
                        "enter" => {
                            match this.palette_entries_for(&state) {
                                Ok(palette_entries) => {
                                    if let Some(entry) = state.selected_entry(&palette_entries) {
                                        let action = entry.action;
                                        this.activate_palette_entry(action, cx);
                                    } else {
                                        this.command_palette = None;
                                        cx.notify();
                                    }
                                }
                                Err(error) => {
                                    this.status = error.to_string();
                                    this.command_palette = None;
                                    cx.notify();
                                }
                            }
                            let focus_handle = this.focus_handle.clone();
                            window.focus(&focus_handle, cx);
                        }
                        "up" => match this.palette_entries_for(&state) {
                            Ok(palette_entries) => {
                                state.move_selection(-1, palette_entries.len());
                                this.command_palette = Some(state);
                                cx.notify();
                            }
                            Err(error) => {
                                this.status = error.to_string();
                                cx.notify();
                            }
                        },
                        "down" => match this.palette_entries_for(&state) {
                            Ok(palette_entries) => {
                                state.move_selection(1, palette_entries.len());
                                this.command_palette = Some(state);
                                cx.notify();
                            }
                            Err(error) => {
                                this.status = error.to_string();
                                cx.notify();
                            }
                        },
                        "backspace" => {
                            let mut query = state.query.clone();
                            query.pop();
                            state.set_query(query);
                            this.command_palette = Some(state);
                            cx.notify();
                        }
                        "tab" => {}
                        _ => {
                            let Some(character) = typed.filter(|_| {
                                !modifiers.platform && !modifiers.control && !modifiers.alt
                            }) else {
                                return;
                            };
                            let mut query = state.query.clone();
                            query.push(character);
                            state.set_query(query);
                            this.command_palette = Some(state);
                            cx.notify();
                        }
                    }
                    cx.stop_propagation();
                    return;
                }
                let text_entry_active = this.inline_name_edit.target().is_some()
                    || this.replay_analysis.read(cx).text_entry_active()
                    || window.context_stack().iter().any(|context| {
                        context.contains("ContextTextInput") || context.contains("Editor")
                    });
                if text_entry_active {
                    return;
                }
                if Self::command_palette_slash_shortcut(event) && this.command_palette.is_none() {
                    let playback_collision = this.source_mode.session_source() == Source::Replay
                        && match this.playback_shortcuts() {
                            Ok(shortcuts) => shortcuts.action_for(&event.keystroke).is_some(),
                            Err(error) => {
                                this.status = error.to_string();
                                cx.notify();
                                return;
                            }
                        };
                    if !playback_collision {
                        this.open_command_palette(window, cx);
                        cx.stop_propagation();
                        return;
                    }
                }
                if this.source_mode.session_source() != Source::Replay || event.is_held {
                    return;
                }
                match this.playback_shortcuts() {
                    Ok(shortcuts) => {
                        if let Some(action) = shortcuts.action_for(&event.keystroke) {
                            this.dispatch_playback_shortcut(action, cx);
                            cx.stop_propagation();
                        }
                    }
                    Err(error) => {
                        this.status = error.to_string();
                        cx.notify();
                    }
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
                    div().w_full().flex_shrink_0().flex().flex_col().child(
                        div()
                            .w_full()
                            .p(rems(ui_design::VIEWPORT_INSET_REM))
                            .pb_0()
                            .child(top_bar),
                    ),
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
                            .border(rems(ui_design::CONTROL_BORDER_REM))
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
                this.wake_event_loop();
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
