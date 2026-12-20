use rune::{
    Cursor, Cx, Drag, El, Key, KeyEvent, Phase, PointerEvent, ScrollSpec, Tx, col, el, row, text,
};

use crate::rune_app::state::AppState;
use crate::rune_app::{plots, preview, replay};
use crate::rune_ui::format::{CountUnit, format_count, format_rate_hz};
use crate::rune_ui::palette::ButtonTone;

use super::centre::{CentrePaneKind, CentrePaneList, CentreView, centre_preview_title};
use super::commands::{CaptureSource, CloseIntent, RecordingRenameTarget, ScopeChannel};
use super::keys;
use super::layout::{RailPresentation, RailSide};
use super::model::{LeftRailTab, PrimaryAction, RecordingPhase, SessionPhase};
use super::notifications::{AlertAction, AlertEntry, ApparatusStatus, bench_failure_details};
use super::palette::PaletteEntry;
use super::style::*;

pub fn view(app: &AppState, cx: &mut Cx<AppState>) -> El {
    let ui = Ui::new(cx);
    let width = cx.window_width();
    let height = cx.window_height();
    let shell_layout = app.shell.layout.plan(width, height);
    let focus_mode = app.shell.focus_view;
    let mut root = col()
        .key("capture-shell-root")
        .role("application")
        .label("Prophesee Capture")
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .fill(ui.background_color())
        .focusable(true)
        .on_key_preview(|state: &mut AppState, event: &KeyEvent, tx: &mut Tx| {
            keys::on_key(state, event, tx)
        })
        .on_mount(|_state: &mut AppState, tx: &mut Tx| {
            tx.focus_when_shown("capture-shell-root", false);
        });
    if !focus_mode {
        root = root.child(toolbar(ui, app));
    }
    let body = if focus_mode {
        col()
            .key("capture-body")
            .role("main")
            .label("Event preview")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .padding(ui.px(VIEWPORT_INSET_REM))
            .child(centre_pane(ui, app, cx, true, false))
    } else if shell_layout.docks_rails() {
        capture_body_wide(ui, app, cx, width, shell_layout)
    } else {
        capture_body_narrow(ui, app, cx)
    };
    root = root.child(body);
    let alerts = app.shell.visible_alerts();
    if !alerts.is_empty() {
        root = root.child(alerts_overlay(ui, &alerts));
    }
    if app.shell.palette.open {
        root = root.child(palette_overlay(ui, app));
    }
    root
}

fn capture_body_wide(
    ui: Ui,
    app: &AppState,
    cx: &mut Cx<AppState>,
    viewport_width: f32,
    layout: crate::rune_ui::ShellLayoutDecision,
) -> El {
    let shell = &app.shell;
    let mut body = row()
        .key("capture-body")
        .role("main")
        .label("Capture workspace")
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .items_stretch()
        .padding(ui.px(VIEWPORT_INSET_REM))
        .gap(0.0);
    if shell.layout.is_collapsed(RailSide::Left) {
        body = body.child(collapsed_rail(ui, RailSide::Left));
    } else {
        body = body
            .child(left_rail(
                ui,
                app,
                RailPresentation::Docked {
                    width_pts: layout.left_width_pts,
                },
            ))
            .child(splitter(ui, RailSide::Left, app, viewport_width));
    }
    body = body.child(centre_pane(ui, app, cx, false, true));
    if shell.layout.is_collapsed(RailSide::Right) {
        body = body.child(collapsed_rail(ui, RailSide::Right));
    } else {
        body = body
            .child(splitter(ui, RailSide::Right, app, viewport_width))
            .child(right_rail(
                ui,
                app,
                cx,
                RailPresentation::Docked {
                    width_pts: layout.right_width_pts,
                },
            ));
    }
    body
}

fn capture_body_narrow(ui: Ui, app: &AppState, cx: &mut Cx<AppState>) -> El {
    contained_scroll("capture-body")
        .role("main")
        .label("Capture workspace")
        .grow(1.0)
        .padding(ui.px(VIEWPORT_INSET_REM))
        .gap(ui.px(RAIL_SECTION_GAP_REM))
        .child(centre_pane(ui, app, cx, false, false))
        .child(left_rail(ui, app, RailPresentation::Stacked))
        .child(right_rail(ui, app, cx, RailPresentation::Stacked))
}

fn toolbar(ui: Ui, app: &AppState) -> El {
    let shell = &app.shell;
    let editing_loaded = shell
        .rename
        .is_editing(RecordingRenameTarget::LoadedRecording);
    let loaded_name = shell.replay.display_file_name();
    let can_rename_loaded = shell.selected_source() == CaptureSource::Replay
        && loaded_name.is_some()
        && !shell.close.blocks_actions();
    let title_text = if shell.selected_source() == CaptureSource::Replay {
        loaded_name
            .clone()
            .unwrap_or_else(|| "Prophesee Capture".to_owned())
    } else {
        "Prophesee Capture".to_owned()
    };
    let phase = shell.phase_label();
    let mode_line = if shell.selected_source() == CaptureSource::Replay {
        match loaded_name.as_deref() {
            Some(_) => format!("Replay: {phase}"),
            None => format!("Replay: {phase}, no recording open"),
        }
    } else {
        phase.to_owned()
    };
    let title_column = if editing_loaded {
        loaded_rename_editor(ui, app)
    } else {
        let mut title_row = row()
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(ui.px(SPACE_SM_REM));
        title_row = title_row.child(heading(ui, title_text));
        if can_rename_loaded {
            title_row = title_row.child(button(
                ui,
                "loaded-recording-rename-button",
                "✎ Rename",
                ButtonTone::Secondary,
                true,
                |state: &mut AppState, _tx: &mut Tx| {
                    state.shell.begin_loaded_recording_rename();
                },
            ));
        }
        col()
            .min_w(0.0)
            .grow(1.0)
            .gap(ui.px(SPACE_XS_REM))
            .child(title_row)
            .child(caption(ui, mode_line.clone()))
    };
    let session_phase_text = format!("{}: {}", shell.action_source().label(), phase);
    let recording_color = match shell.recording.phase {
        Some(RecordingPhase::Recording) => ui.danger_color(),
        Some(RecordingPhase::Starting | RecordingPhase::Flushing) => ui.warning_color(),
        _ => ui.secondary_color(),
    };
    let preview_color = if shell.preview.is_paused() {
        ui.warning_color()
    } else if shell.preview.is_running() {
        ui.success_color()
    } else {
        ui.secondary_color()
    };
    let chips = row()
        .flex_wrap()
        .items_center()
        .gap(ui.px(SPACE_XS_REM))
        .child(chip(
            ui,
            "session-phase-chip",
            session_phase_text,
            ui.secondary_color(),
        ))
        .child(chip(
            ui,
            "recording-status-chip",
            shell.recording_status_text(),
            recording_color,
        ))
        .child(chip(
            ui,
            "preview-status-chip",
            format!("Preview: {}", shell.preview.label()),
            preview_color,
        ));
    let actions = row()
        .shrink_by(0.0)
        .items_center()
        .gap(ui.px(SPACE_XS_REM))
        .child(chips)
        .child(button(
            ui,
            "close-window-button",
            "Close",
            ButtonTone::Secondary,
            !shell.close.is_closed(),
            |state: &mut AppState, _tx: &mut Tx| {
                state.shell.request_close(CloseIntent::Window);
            },
        ))
        .child(button(
            ui,
            "quit-button",
            "Quit",
            ButtonTone::Secondary,
            !shell.close.is_closed(),
            |state: &mut AppState, _tx: &mut Tx| {
                state.shell.request_close(CloseIntent::Application);
            },
        ))
        .child(button(
            ui,
            "about-button",
            "About",
            ButtonTone::Secondary,
            !shell.close.is_closed(),
            |state: &mut AppState, _tx: &mut Tx| {
                state.shell.request_open_about();
            },
        ));
    let header_row = row()
        .w_full()
        .min_w(0.0)
        .items_start()
        .justify_between()
        .flex_wrap()
        .gap(ui.px(SPACE_SM_REM))
        .child(title_column)
        .child(actions);
    let [evk4, piezo, wavegen, scope] = shell.apparatus_statuses();
    let closing = shell.close.blocks_actions();
    let recording_busy = shell.recording_busy();
    let connection = shell.camera_connection_state();
    let evk4_enabled = !closing
        && match connection {
            super::notifications::CameraConnectionState::Connected => !shell.preview_pending,
            super::notifications::CameraConnectionState::Disconnected
            | super::notifications::CameraConnectionState::Failed => !recording_busy,
            super::notifications::CameraConnectionState::Connecting
            | super::notifications::CameraConnectionState::Disconnecting => false,
        };
    let piezo_enabled = !closing
        && !recording_busy
        && (shell.camera_running()
            || !matches!(
                shell.session.phase(),
                SessionPhase::Starting | SessionPhase::Stopping
            ));
    let bench_enabled = !closing && !recording_busy;
    let first_row = row()
        .w_full()
        .min_w(0.0)
        .items_stretch()
        .gap(ui.px(SPACE_SM_REM))
        .child(droplet_cell(ui, evk4, evk4_enabled))
        .child(droplet_cell(ui, piezo, piezo_enabled));
    let second_row = row()
        .w_full()
        .min_w(0.0)
        .items_stretch()
        .gap(ui.px(SPACE_SM_REM))
        .child(droplet_cell(ui, wavegen, bench_enabled))
        .child(droplet_cell(ui, scope, bench_enabled));
    let status_row = col()
        .key("apparatus-status-row")
        .w_full()
        .min_w(0.0)
        .gap(ui.px(RAIL_CONTROL_GAP_REM))
        .child(first_row)
        .child(second_row);
    pane(ui, "capture-toolbar", "Capture session")
        .role("toolbar")
        .px(ui.px(VIEWPORT_INSET_REM))
        .pt(ui.px(VIEWPORT_INSET_REM))
        .pb(ui.px(VIEWPORT_INSET_REM))
        .gap(ui.px(RAIL_CONTROL_GAP_REM))
        .child(header_row)
        .child(status_row)
}

fn loaded_rename_editor(ui: Ui, app: &AppState) -> El {
    let field = rename_field(
        ui,
        "loaded-recording-rename-input",
        "Loaded recording file name",
        &app.shell.rename.edit,
        "recording.mcap",
    )
    .on_edit(|state: &mut AppState| &mut state.shell.rename.edit)
    .on_input_change(|state: &mut AppState, _tx: &mut Tx| {
        state.shell.clear_rename_error();
    })
    .on_input_key(
        |state: &mut AppState, event: &KeyEvent, _tx: &mut Tx| match &event.key {
            Key::Escape => {
                state.shell.cancel_rename();
                true
            }
            _ => false,
        },
    )
    .on_submit(|state: &mut AppState, _tx: &mut Tx| {
        state.shell.commit_rename();
    });
    let mut editor = col()
        .min_w(0.0)
        .grow(1.0)
        .gap(ui.px(SPACE_XS_REM))
        .child(section_label(ui, "LOADED RECORDING"))
        .child(field);
    if let Some(error) = app.shell.rename.error.as_ref() {
        editor = editor.child(
            caption_colored(ui, error.clone(), ui.danger_color())
                .key("loaded-recording-name-error"),
        );
    }
    editor = editor
        .child(caption(
            ui,
            "Enter renames the recording · Escape keeps the current name",
        ))
        .child(button(
            ui,
            "loaded-recording-rename-cancel",
            "Cancel",
            ButtonTone::Secondary,
            true,
            |state: &mut AppState, _tx: &mut Tx| {
                state.shell.cancel_rename();
            },
        ));
    editor
}

fn droplet_cell(ui: Ui, status: ApparatusStatus, enabled: bool) -> El {
    let kind = status.kind;
    el().grow(1.0).min_w(0.0).child(status_droplet(
        ui,
        &status,
        enabled,
        move |state: &mut AppState, _tx: &mut Tx| {
            state.shell.activate_apparatus_status(kind);
        },
    ))
}

fn collapsed_rail(ui: Ui, side: RailSide) -> El {
    col()
        .key(side.collapsed_key())
        .w(ui.px(COLLAPSED_RAIL_WIDTH_REM))
        .h_full()
        .min_h(0.0)
        .shrink_by(0.0)
        .items_center()
        .pt(ui.px(SPACE_SM_REM))
        .gap(ui.px(SPACE_SM_REM))
        .fill(ui.surface_color())
        .border(ui.px(HAIRLINE_REM), ui.border_color())
        .radius(ui.px(RADIUS_REM))
        .child(icon_button(
            ui,
            side.expand_key(),
            side.expand_label(),
            side.expand_glyph(),
            true,
            move |state: &mut AppState, _tx: &mut Tx| {
                state.shell.layout.toggle_collapsed(side, false);
            },
        ))
}

fn splitter(ui: Ui, side: RailSide, app: &AppState, viewport_width: f32) -> El {
    let active = app.shell.layout.drag.is_some_and(|drag| drag.side == side);
    let rem = ui.rem;
    let divider_color = if active {
        ui.accent_color()
    } else {
        ui.border_color()
    };
    let label = match side {
        RailSide::Left => "Resize left rail",
        RailSide::Right => "Resize right rail",
    };
    el().key(side.resize_key())
        .role("separator")
        .label(label)
        .description("Drag to resize. Double-click to reset width.")
        .w(ui.px(COLUMN_GUTTER_WIDTH_REM))
        .h_full()
        .min_h(0.0)
        .shrink_by(0.0)
        .items_center()
        .justify_center()
        .cursor(Cursor::ResizeEw)
        .on_drag(move |state: &mut AppState, drag: &mut Drag, tx: &mut Tx| {
            let [window_x, _window_y] = drag.window;
            match drag.phase {
                Phase::Down => {
                    if drag.clicks >= 2 {
                        state.shell.layout.reset_width(side);
                    } else {
                        state.shell.layout.begin_drag(side, window_x);
                    }
                }
                Phase::Move => {
                    state.shell.layout.resize(viewport_width, rem, window_x);
                }
                Phase::Up => {
                    state.shell.layout.finish_drag();
                }
            }
            tx.instant();
        })
        .child(
            el().w(ui.px(RAIL_DIVIDER_WIDTH_REM))
                .h_full()
                .fill(divider_color),
        )
}

fn rail_heading(ui: Ui, title: &'static str, side: RailSide, presentation: RailPresentation) -> El {
    let mut heading_row = row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(ui.px(SPACE_SM_REM))
        .child(card_title(ui, title));
    if presentation.is_docked() {
        heading_row = heading_row.child(icon_button(
            ui,
            side.collapse_key(),
            side.collapse_label(),
            side.collapse_glyph(),
            true,
            move |state: &mut AppState, _tx: &mut Tx| {
                state.shell.layout.toggle_collapsed(side, true);
            },
        ));
    }
    heading_row
}

fn left_rail(ui: Ui, app: &AppState, presentation: RailPresentation) -> El {
    let shell = &app.shell;
    let mut content = col()
        .key("shell-left-rail-content")
        .w_full()
        .min_w(0.0)
        .gap(ui.px(RAIL_SECTION_GAP_REM))
        .child(rail_heading(ui, "Capture", RailSide::Left, presentation))
        .child(left_rail_tabs(ui, app));
    content = match shell.left_tab {
        LeftRailTab::Source => content
            .child(source_pane(ui, app))
            .child(view_pane(ui, app)),
        LeftRailTab::Setup => content.child(setup_pane(ui, app)),
        LeftRailTab::Bench => content.child(bench_pane(ui, app)),
    };
    match presentation {
        RailPresentation::Docked { width_pts } => col()
            .key("shell-left-rail")
            .role("group")
            .label("Source and session controls")
            .w(width_pts)
            .h_full()
            .min_h(0.0)
            .shrink_by(0.0)
            .child(
                contained_scroll("shell-left-rail-scroll")
                    .grow(1.0)
                    .min_h(0.0)
                    .child(content),
            ),
        RailPresentation::Stacked => col()
            .key("shell-left-rail")
            .role("group")
            .label("Source and session controls")
            .w_full()
            .min_w(0.0)
            .child(content),
    }
}

fn right_rail(ui: Ui, app: &AppState, cx: &mut Cx<AppState>, presentation: RailPresentation) -> El {
    let shell = &app.shell;
    let mut content = col()
        .key("shell-right-rail-content")
        .w_full()
        .min_w(0.0)
        .gap(ui.px(RAIL_SECTION_GAP_REM))
        .child(rail_heading(
            ui,
            "Inspection",
            RailSide::Right,
            presentation,
        ))
        .child(recording_pane(ui, app))
        .child(replay_pane(ui, app, cx))
        .child(rerun_pane(ui, app));
    if shell.preferences.developer_mode {
        content = content.child(telemetry_pane(ui, app));
    }
    content = content
        .child(diagnostics_pane(ui, app))
        .child(session_pane(ui, app));
    match presentation {
        RailPresentation::Docked { width_pts } => col()
            .key("shell-right-rail")
            .role("group")
            .label("Inspection, telemetry and diagnostics")
            .w(width_pts)
            .h_full()
            .min_h(0.0)
            .shrink_by(0.0)
            .child(
                contained_scroll("shell-right-rail-scroll")
                    .grow(1.0)
                    .min_h(0.0)
                    .child(content),
            ),
        RailPresentation::Stacked => col()
            .key("shell-right-rail")
            .role("group")
            .label("Inspection, telemetry and diagnostics")
            .w_full()
            .min_w(0.0)
            .child(content),
    }
}

fn left_rail_tabs(ui: Ui, app: &AppState) -> El {
    let mut tabs = row()
        .key("left-rail-tabs")
        .role("tablist")
        .label("Capture navigation")
        .w_full()
        .flex_wrap()
        .items_center()
        .gap(ui.px(SPACE_XS_REM));
    for tab in LeftRailTab::ALL {
        let selected = app.shell.left_tab == tab;
        tabs = tabs.child(tab_button(
            ui,
            tab.key(),
            tab.label(),
            selected,
            true,
            move |state: &mut AppState, _tx: &mut Tx| {
                state.shell.select_left_tab(tab);
            },
        ));
    }
    tabs
}

fn source_key(source: CaptureSource) -> &'static str {
    match source {
        CaptureSource::Camera => "source-camera",
        CaptureSource::Synthetic => "source-synthetic",
        CaptureSource::Replay => "source-replay",
    }
}

fn source_pane(ui: Ui, app: &AppState) -> El {
    let shell = &app.shell;
    let closing = shell.close.blocks_actions();
    let recording_active = shell.recording_active();
    let mut choices = col()
        .key("source-group")
        .role("radiogroup")
        .label("Source")
        .w_full()
        .gap(ui.px(SPACE_XS_REM));
    for source in CaptureSource::ALL {
        let selected = shell.selected_source() == source;
        let enabled = !closing && !recording_active;
        choices = choices.child(radio_button(
            ui,
            source_key(source),
            source.label(),
            source.description().to_owned(),
            selected,
            enabled,
            move |state: &mut AppState, _tx: &mut Tx| {
                state.shell.select_source(source);
            },
        ));
    }
    let searching = shell.hardware.is_searching_camera();
    let connect_label = if searching {
        "Checking for Camera…"
    } else {
        "Connect Camera"
    };
    let connect_enabled = !closing && !recording_active && !searching;
    let primary_action = shell.primary_action();
    let primary_label = shell.primary_label();
    let primary_enabled = shell.primary_enabled();
    let blocked_reason = shell.primary_blocked_reason();
    let mut primary_button = button(
        ui,
        "primary-capture",
        primary_label,
        ButtonTone::Primary,
        primary_enabled,
        |state: &mut AppState, _tx: &mut Tx| {
            state.shell.activate_primary();
        },
    )
    .w_full()
    .min_h(ui.px(PRIMARY_CONTROL_MIN_HEIGHT_REM));
    if let Some(reason) = blocked_reason {
        primary_button = primary_button.description(reason);
    }
    let show_open_recording = primary_action != PrimaryAction::OpenRecording;
    let open_recording_enabled = !closing && !recording_active;
    let mut pane_el = pane(ui, "shell-source-pane", "Source")
        .child(section_label(ui, "SOURCE"))
        .child(choices)
        .child(
            button(
                ui,
                "connect-camera",
                connect_label,
                ButtonTone::Secondary,
                connect_enabled,
                |state: &mut AppState, _tx: &mut Tx| {
                    state.shell.request_connect_camera();
                },
            )
            .w_full()
            .description("Check USB and start the preview when one camera is found."),
        )
        .child(primary_button);
    if show_open_recording {
        pane_el = pane_el.child(
            button(
                ui,
                "open-recording-rail",
                "Open Recording…",
                ButtonTone::Secondary,
                open_recording_enabled,
                |state: &mut AppState, _tx: &mut Tx| {
                    state.shell.request_open_recording();
                },
            )
            .w_full()
            .description("Open an MCAP or EVT3 recording"),
        );
        if recording_active {
            pane_el = pane_el.child(caption(
                ui,
                "Stop Recording before opening another recording.",
            ));
        }
    }
    pane_el
}

fn view_pane(ui: Ui, app: &AppState) -> El {
    let focus_mode = app.shell.focus_view;
    let label = if focus_mode {
        "Exit Focus View"
    } else {
        "Enter Focus View"
    };
    let focus_button = if focus_mode {
        button(
            ui,
            "preview-focus-exit-rail",
            label,
            ButtonTone::Secondary,
            true,
            |state: &mut AppState, _tx: &mut Tx| {
                state.shell.exit_focus_view();
            },
        )
    } else {
        button(
            ui,
            "preview-focus-toggle",
            label,
            ButtonTone::Secondary,
            true,
            |state: &mut AppState, _tx: &mut Tx| {
                state.shell.enter_focus_view();
            },
        )
    };
    pane(ui, "shell-view-pane", "View")
        .child(section_label(ui, "VIEW"))
        .child(focus_button.w_full().description(
            "Hide the rails and toolbar to expand the preview. Press Esc to exit focus view.",
        ))
}

fn setup_pane(ui: Ui, app: &AppState) -> El {
    let shell = &app.shell;
    let closing = shell.close.blocks_actions();
    let active = shell.session.is_active();
    let connection = shell.camera_connection_state();
    let hardware = &shell.hardware;
    let hardware_color = ui.color(hardware.camera_hardware.color(ui.p));
    let hardware_detail = if hardware.camera_detail.trim().is_empty() {
        hardware.camera_label.clone()
    } else {
        hardware.camera_detail.clone()
    };
    let hardware_detail = if hardware_detail.trim().is_empty() {
        "Camera hardware status has not been reported.".to_owned()
    } else {
        hardware_detail
    };
    let pane_el = pane(ui, "setup-pane", "Setup")
        .child(section_label(ui, "CAMERA HARDWARE"))
        .child(caption_colored(
            ui,
            hardware.camera_hardware.label(),
            hardware_color,
        ))
        .child(caption(ui, hardware_detail))
        .child(section_label(ui, "PREVIEW"))
        .child(caption_colored(
            ui,
            connection.label(),
            ui.color(connection.color(ui.p)),
        ))
        .child(caption(ui, connection.description()))
        .child(
            button(
                ui,
                "refresh-devices",
                "Recheck Camera",
                ButtonTone::Secondary,
                !active && !closing,
                |state: &mut AppState, _tx: &mut Tx| {
                    state.shell.request_connect_camera();
                },
            )
            .w_full()
            .description(if active {
                "Stop the preview to check the camera again."
            } else {
                "Check USB for a supported camera."
            }),
        )
        .child(
            button(
                ui,
                "camera-controls",
                "Camera Controls",
                ButtonTone::Secondary,
                !closing,
                |state: &mut AppState, _tx: &mut Tx| {
                    state.shell.request_open_camera_controls();
                },
            )
            .w_full()
            .description("Open camera, hot-pixel and display controls."),
        )
        .child(section_label(ui, "DESTINATION"))
        .child(medium(ui, shell.preferences.output_folder_name()))
        .child(caption(ui, "New recordings save here."))
        .child(section_label(ui, "RECORDING DETAILS"))
        .child(caption(ui, shell.recording_context_summary.clone()))
        .child(
            button(
                ui,
                "recording-context",
                "Edit Recording Context",
                ButtonTone::Secondary,
                !closing,
                |state: &mut AppState, _tx: &mut Tx| {
                    state.shell.request_open_recording_context();
                },
            )
            .w_full(),
        )
        .child(
            button(
                ui,
                "recording-provenance",
                "Inspect Recording File",
                ButtonTone::Secondary,
                !closing,
                |state: &mut AppState, _tx: &mut Tx| {
                    state.shell.request_inspect_recording();
                },
            )
            .w_full(),
        )
        .child(caption(ui, "Replay never writes a capture file."));
    pane_el
}

fn bench_pane(ui: Ui, app: &AppState) -> El {
    let shell = &app.shell;
    let closing = shell.close.blocks_actions();
    let recording_busy = shell.recording_busy();
    let hardware = &shell.hardware;
    let [_evk4, piezo, wavegen, scope] = shell.apparatus_statuses();
    let camera_running = shell.camera_running();
    let piezo_enabled = camera_running && !recording_busy && !closing;
    let bench_enabled = !closing && !recording_busy;
    let piezo_detail = if let Some(error) = piezo.error.as_ref() {
        error.clone()
    } else {
        piezo.detail_lines.join(" ")
    };
    let wavegen_detail = if let Some(error) = wavegen.error.as_ref() {
        error.clone()
    } else {
        hardware.wavegen_summary.clone()
    };
    let scope_detail = if let Some(error) = scope.error.as_ref() {
        error.clone()
    } else {
        hardware.scope_summary.clone()
    };
    let mut channels = row()
        .key("scope-channel-group")
        .role("radiogroup")
        .label("Oscilloscope channel")
        .w_full()
        .flex_wrap()
        .items_center()
        .gap(ui.px(SPACE_XS_REM));
    for channel in ScopeChannel::ALL {
        let selected = shell.preferences.needle_scope_channel == channel;
        channels = channels.child(radio_button(
            ui,
            channel.key(),
            channel.label(),
            format!(
                "Show needle measurements from oscilloscope channel {}.",
                channel.number()
            ),
            selected,
            !closing,
            move |state: &mut AppState, _tx: &mut Tx| {
                state.shell.select_scope_channel(channel);
            },
        ));
    }
    let calibration_caption = if shell.needle_calibration_saved {
        "Needle calibration saved."
    } else {
        "No needle calibration saved."
    };
    let mut calibration_actions = action_row(ui);
    calibration_actions = calibration_actions
        .child(button(
            ui,
            "save-needle-calibration",
            "Save Calibration",
            ButtonTone::Secondary,
            !closing,
            |state: &mut AppState, _tx: &mut Tx| {
                state.shell.save_needle_calibration();
            },
        ))
        .child(button(
            ui,
            "clear-needle-calibration",
            "Clear Calibration",
            ButtonTone::Secondary,
            !closing && shell.needle_calibration_saved,
            |state: &mut AppState, _tx: &mut Tx| {
                state.shell.clear_needle_calibration();
            },
        ));
    pane(ui, "bench-piezo-pane", "Bench and piezo")
        .child(section_label(ui, "PIEZO CONTACT"))
        .child(caption_colored(
            ui,
            piezo.state_label.clone(),
            apparatus_health_color(ui, piezo.health),
        ))
        .child(caption(ui, piezo_detail))
        .child(
            button(
                ui,
                "reconnect-piezo",
                "Reconnect Piezo",
                ButtonTone::Secondary,
                piezo_enabled,
                |state: &mut AppState, _tx: &mut Tx| {
                    state.shell.request_reconnect_piezo();
                },
            )
            .w_full(),
        )
        .child(section_label(ui, "WAVEFORM GENERATOR"))
        .child(caption_colored(
            ui,
            wavegen.state_label.clone(),
            apparatus_health_color(ui, wavegen.health),
        ))
        .child(caption(ui, wavegen_detail))
        .child(
            button(
                ui,
                "bench-apply-wavegen",
                "Apply Wavegen Settings",
                ButtonTone::Secondary,
                bench_enabled,
                |state: &mut AppState, _tx: &mut Tx| {
                    state.shell.request_apply_wavegen();
                },
            )
            .w_full(),
        )
        .child(section_label(ui, "OSCILLOSCOPE"))
        .child(caption_colored(
            ui,
            scope.state_label.clone(),
            apparatus_health_color(ui, scope.health),
        ))
        .child(caption(ui, scope_detail))
        .child(
            button(
                ui,
                "bench-apply-scope",
                "Apply Scope Settings",
                ButtonTone::Secondary,
                bench_enabled,
                |state: &mut AppState, _tx: &mut Tx| {
                    state.shell.request_apply_scope();
                },
            )
            .w_full(),
        )
        .child(
            button(
                ui,
                "recheck-usb-bench",
                "Recheck USB",
                ButtonTone::Secondary,
                bench_enabled,
                |state: &mut AppState, _tx: &mut Tx| {
                    state.shell.request_recheck_bench_usb();
                },
            )
            .w_full()
            .description("Search USB hubs again for bench instruments and retry the active setup."),
        )
        .child(section_label(ui, "SCOPE CHANNEL"))
        .child(channels)
        .child(section_label(ui, "NEEDLE CALIBRATION"))
        .child(caption(ui, calibration_caption))
        .child(calibration_actions)
}

fn preview_header(ui: Ui, app: &AppState, panes: CentrePaneList, focus_mode: bool) -> El {
    let shell = &app.shell;
    let title = centre_preview_title(panes.as_slice());
    let caption_text = if panes.contains(CentrePaneKind::Events) {
        match shell.painted_preview {
            Some(frame) => format!(
                "{}×{} sensor{}",
                frame.sensor_width,
                frame.sensor_height,
                if shell.preview.is_paused() {
                    " · paused"
                } else {
                    ""
                }
            ),
            None => "Waiting for the first painted preview frame.".to_owned(),
        }
    } else {
        String::new()
    };
    let mut title_column = col()
        .min_w(0.0)
        .gap(ui.px(SPACE_XS_REM))
        .child(card_title(ui, title));
    if !caption_text.is_empty() {
        title_column = title_column.child(caption(ui, caption_text));
    }
    let mut view_controls = row().flex_wrap().items_center().gap(ui.px(SPACE_XS_REM));
    for view in [
        CentreView::Events,
        CentreView::Split,
        CentreView::Piezo,
        CentreView::Needle,
    ] {
        let selected = shell.centre_view == view;
        view_controls = view_controls.child(tab_button(
            ui,
            view.key(),
            view.label(),
            selected,
            true,
            move |state: &mut AppState, _tx: &mut Tx| {
                state.shell.set_centre_view(view);
            },
        ));
    }
    if focus_mode {
        view_controls = view_controls.child(
            button(
                ui,
                "preview-focus-exit",
                "Exit Focus View",
                ButtonTone::Secondary,
                true,
                |state: &mut AppState, _tx: &mut Tx| {
                    state.shell.exit_focus_view();
                },
            )
            .description("Restore the rails and toolbar. Press Esc to exit focus view."),
        );
    }
    pane(ui, "preview-title-pane", "Preview").child(
        row()
            .w_full()
            .min_w(0.0)
            .items_start()
            .justify_between()
            .flex_wrap()
            .gap(ui.px(SPACE_SM_REM))
            .child(title_column)
            .child(view_controls),
    )
}

fn split_strip(ui: Ui, app: &AppState) -> El {
    let shell = &app.shell;
    let panes = CentrePaneList::from_split(&shell.centre_panes);
    let split_slice = panes.as_slice();
    let rem = ui.rem;
    let mut strip = row()
        .key("centre-pane-view-strip")
        .role("tablist")
        .label("Split views")
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .items_center()
        .gap(ui.px(SPACE_XS_REM));
    for kind in split_slice.iter().copied() {
        let tab = tab_button(
            ui,
            kind.tab_key(),
            kind.label(),
            true,
            true,
            move |state: &mut AppState, _tx: &mut Tx| {
                state.shell.set_centre_view(kind.centre_view());
            },
        )
        .description(kind.description())
        .on_drag(move |state: &mut AppState, drag: &mut Drag, tx: &mut Tx| {
            match drag.phase {
                Phase::Down => state.shell.begin_centre_pane_drag(kind),
                Phase::Move => state.shell.drag_centre_pane_by(drag.dx, rem),
                Phase::Up => {
                    if drag.escaped() {
                        state.shell.cancel_centre_pane_drag();
                    } else {
                        state.shell.drop_centre_pane();
                    }
                }
            }
            tx.instant();
        });
        strip = strip.child(tab).child(
            icon_button(
                ui,
                kind.remove_key(),
                kind.remove_label(),
                "×",
                true,
                move |state: &mut AppState, _tx: &mut Tx| {
                    state.shell.remove_centre_pane(kind);
                },
            )
            .description(kind.remove_description()),
        );
    }
    for kind in CentrePaneKind::ALL {
        if split_slice.contains(&kind) {
            continue;
        }
        strip = strip.child(
            button(
                ui,
                kind.add_key(),
                kind.add_label(),
                ButtonTone::Secondary,
                true,
                move |state: &mut AppState, _tx: &mut Tx| {
                    state.shell.add_centre_pane(kind);
                },
            )
            .description(kind.add_description()),
        );
    }
    strip
}

fn centre_pane_slot(ui: Ui, app: &AppState, cx: &mut Cx<AppState>, kind: CentrePaneKind) -> El {
    let content = match kind {
        CentrePaneKind::Events => col()
            .key("centre-events-view")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .child(preview::view(app, cx).grow(1.0).min_h(0.0)),
        CentrePaneKind::Contact => col()
            .key("centre-contact-view")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .child(plots::piezo_view(app, cx).grow(1.0).min_h(0.0).w_full()),
        CentrePaneKind::Needle => col()
            .key("centre-needle-view")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .child(plots::needle_view(app, cx).grow(1.0).min_h(0.0).w_full()),
    };
    col()
        .key(kind.slot_key())
        .role("group")
        .label(kind.title())
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(ui.px(SPACE_XS_REM))
        .on_pointer_move_local(
            move |state: &mut AppState, pointer: PointerEvent, _tx: &mut Tx| {
                if pointer.pressing && state.shell.centre_drag_active() {
                    state.shell.hover_centre_pane_slot(kind);
                }
            },
        )
        .child(content)
}

fn preview_footer(ui: Ui, app: &AppState) -> El {
    let shell = &app.shell;
    let enabled = shell.preview_action_available();
    let label = shell.preview_label();
    pane(ui, "preview-footer", "Preview actions").child(
        row()
            .w_full()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(ui.px(SPACE_SM_REM))
            .child(caption(
                ui,
                "Preview runs independently from recording and replay.",
            ))
            .child(button(
                ui,
                "toggle-preview",
                label,
                ButtonTone::Secondary,
                enabled,
                |state: &mut AppState, _tx: &mut Tx| {
                    state
                        .shell
                        .set_preview_paused(!state.shell.preview.is_paused());
                },
            )),
    )
}

fn centre_pane(ui: Ui, app: &AppState, cx: &mut Cx<AppState>, compact: bool, in_row: bool) -> El {
    let shell = &app.shell;
    let panes = shell.active_centre_panes();
    let mut preview_card = col()
        .key("preview-card")
        .role("group")
        .label("Preview")
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(ui.px(MIN_PREVIEW_HEIGHT_REM))
        .gap(ui.px(SPACE_SM_REM))
        .child(preview_header(ui, app, panes, compact));
    if shell.centre_view == CentreView::Split {
        preview_card = preview_card.child(split_strip(ui, app));
    }
    let mut preview_panes = col()
        .key("preview-panes")
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .gap(ui.px(SPACE_SM_REM));
    for kind in panes.as_slice().iter().copied() {
        preview_panes = preview_panes.child(centre_pane_slot(ui, app, cx, kind));
    }
    preview_card = preview_card.child(preview_panes);
    if shell.session_source() != CaptureSource::Replay {
        preview_card = preview_card.child(preview_footer(ui, app));
    }
    let mut center = col()
        .key("shell-center")
        .role("group")
        .label("Event preview and replay timeline")
        .min_w(0.0)
        .min_h(0.0)
        .gap(ui.px(SPACE_SM_REM))
        .child(preview_card);
    if in_row {
        center = center.grow(1.0);
    } else {
        center = center.w_full();
    }
    if shell.is_replay_related() {
        let mut timeline_pane = col()
            .key("replay-timeline-pane")
            .role("group")
            .label("Replay timeline")
            .w_full()
            .min_w(0.0)
            .shrink_by(0.0)
            .child(
                plots::timeline_view(app, cx)
                    .w_full()
                    .min_h(ui.px(MIN_PREVIEW_HEIGHT_REM)),
            );
        if compact {
            timeline_pane = timeline_pane.min_h(ui.px(MIN_PREVIEW_HEIGHT_REM));
        }
        center = center.child(timeline_pane);
    }
    center
}

fn recording_pane(ui: Ui, app: &AppState) -> El {
    let shell = &app.shell;
    let closing = shell.close.blocks_actions();
    let recording_live =
        shell.recording.is_live() || shell.recording.is_recording() || shell.recording.pending;
    let editable_name =
        !closing && !recording_live && shell.session_source() != CaptureSource::Replay;
    let name_row = recording_name_row(ui, app, editable_name);
    let preparation_active = shell.preparation_active();
    let calibrated_active = shell.calibration_active();
    let record_label = shell.recording.recording_label(preparation_active);
    let record_enabled = shell.session.is_running()
        && shell.session_source() != CaptureSource::Replay
        && !closing
        && !calibrated_active
        && !preparation_active
        && (shell.recording_can_start() || shell.recording_can_stop());
    let record_tone = if shell.recording.is_recording() {
        ButtonTone::Danger
    } else {
        ButtonTone::Primary
    };
    let record_button = button(
        ui,
        "record-toggle",
        record_label,
        record_tone,
        record_enabled,
        |state: &mut AppState, _tx: &mut Tx| {
            if state.shell.recording_can_stop() {
                state.shell.request_stop_recording();
            } else {
                state.shell.request_start_recording();
            }
        },
    )
    .w_full()
    .min_h(ui.px(PRIMARY_CONTROL_MIN_HEIGHT_REM))
    .description(if shell.recording.is_recording() {
        "Stop and save recording, keeping preview running."
    } else if preparation_active {
        "Preparing bench instruments for recording."
    } else {
        "Start MCAP recording, separate from calibration."
    });
    let calibrate_label = if calibrated_active {
        "Cancel Calibration"
    } else {
        "Calibrate Hot Pixels + Record"
    };
    let calibrate_enabled = shell.session_source() == CaptureSource::Camera
        && shell.session.is_running()
        && !closing
        && !preparation_active
        && (calibrated_active || shell.recording_can_start());
    let calibrate_button = button(
        ui,
        "calibrate-toggle",
        calibrate_label,
        ButtonTone::Secondary,
        calibrate_enabled,
        |state: &mut AppState, _tx: &mut Tx| {
            if state.shell.calibration_active() {
                state.shell.cancel_calibration();
            } else {
                state.shell.request_calibrate_and_record();
            }
        },
    )
    .w_full()
    .description("Measure hot pixels, apply the mask, reopen and verify the camera, then record.");
    let reconnect_enabled = !closing && !shell.recording_busy();
    let amplifier_state = shell.hardware.amplifier_output_state();
    let amplifier_caption = amplifier_state.caption();
    let amplifier_color = match amplifier_state {
        super::notifications::AmplifierOutputState::On => ui.success_color(),
        super::notifications::AmplifierOutputState::Off => ui.secondary_color(),
        super::notifications::AmplifierOutputState::Unknown => ui.warning_color(),
    };
    let amplifier_row = row()
        .key("recording-amplifier-status")
        .w_full()
        .min_w(0.0)
        .items_center()
        .justify_between()
        .gap(ui.px(SPACE_SM_REM))
        .child(
            col()
                .min_w(0.0)
                .grow(1.0)
                .gap(ui.px(SPACE_XS_REM))
                .child(medium(ui, "Power amplifier"))
                .child(caption_colored(ui, amplifier_caption, amplifier_color)),
        )
        .child(caption_colored(
            ui,
            amplifier_state.short_label(),
            amplifier_color,
        ));
    let mut tiles = col()
        .key("recording-toggle-grid")
        .w_full()
        .min_w(0.0)
        .gap(ui.px(SPACE_SM_REM));
    let tile_enabled = !closing;
    tiles = tiles
        .child(toggle_tile(
            ui,
            "recording-auto-setup-toggle",
            "Auto-setup bench",
            "Stage on launch, arm on record",
            shell.preferences.auto_setup_bench,
            tile_enabled,
            move |state: &mut AppState, _tx: &mut Tx| {
                state
                    .shell
                    .toggle_bench_section(super::commands::BenchSectionToggle::MasterAutoSetup);
            },
        ))
        .child(toggle_tile(
            ui,
            "recording-auto-connect-toggle",
            "Auto-connect EVK4",
            "Start the camera preview at launch",
            shell.preferences.auto_setup_camera_connect,
            tile_enabled,
            move |state: &mut AppState, _tx: &mut Tx| {
                state
                    .shell
                    .toggle_bench_section(super::commands::BenchSectionToggle::CameraConnect);
            },
        ));
    if shell.preferences.auto_setup_bench {
        tiles = tiles
            .child(toggle_tile(
                ui,
                "recording-auto-calibrate-toggle",
                "Pre-calibrate pixels",
                "Calibrate hot pixels before recording",
                shell.preferences.auto_setup_hot_pixel_calibration,
                tile_enabled,
                move |state: &mut AppState, _tx: &mut Tx| {
                    state.shell.toggle_bench_section(
                        super::commands::BenchSectionToggle::HotPixelCalibration,
                    );
                },
            ))
            .child(toggle_tile(
                ui,
                "recording-auto-wavegen-toggle",
                "Wavegen 33521A",
                "Configure 33521A wavegen",
                shell.preferences.auto_setup_wavegen,
                tile_enabled,
                move |state: &mut AppState, _tx: &mut Tx| {
                    state
                        .shell
                        .toggle_bench_section(super::commands::BenchSectionToggle::Wavegen);
                },
            ))
            .child(toggle_tile(
                ui,
                "recording-auto-scope-toggle",
                "Scope DSO-X 2024A",
                "Configure DSO-X 2024A scope",
                shell.preferences.auto_setup_scope,
                tile_enabled,
                move |state: &mut AppState, _tx: &mut Tx| {
                    state
                        .shell
                        .toggle_bench_section(super::commands::BenchSectionToggle::Scope);
                },
            ));
    }
    tiles = tiles
        .child(toggle_tile(
            ui,
            "recording-bench-toggle",
            "Darken bench displays",
            "Blank bench screens while recording",
            shell.preferences.darken_bench_displays,
            tile_enabled,
            |state: &mut AppState, _tx: &mut Tx| {
                state.shell.toggle_bench_displays();
            },
        ))
        .child(toggle_tile(
            ui,
            "recording-voice-toggle",
            "Voice commands",
            "Use Hex voice commands when active",
            shell.preferences.voice_commands,
            tile_enabled,
            |state: &mut AppState, _tx: &mut Tx| {
                state.shell.toggle_voice_commands();
            },
        ));
    let mut pane_el = pane(ui, "recording-pane", "Recording")
        .child(card_title(ui, "Recording"))
        .child(name_row)
        .child(record_button);
    if preparation_active {
        pane_el = pane_el.child(
            button(
                ui,
                "cancel-preparation-toggle",
                "Cancel Setup",
                ButtonTone::Secondary,
                true,
                |state: &mut AppState, _tx: &mut Tx| {
                    state.shell.cancel_recording_preparation();
                },
            )
            .w_full()
            .description("Cancel bench preparation without recording.")
            .key("cancel-preparation-toggle"),
        );
    }
    pane_el = pane_el
        .child(calibrate_button)
        .child(
            button(
                ui,
                "reconnect-all",
                "Reconnect All",
                ButtonTone::Secondary,
                reconnect_enabled,
                |state: &mut AppState, _tx: &mut Tx| {
                    state.shell.request_reconnect_all();
                },
            )
            .w_full()
            .description(
                "Reconnect EVK4, piezo, wavegen and scope, then reapply the saved bench presets.",
            ),
        )
        .child(amplifier_row)
        .child(tiles);
    if shell.preferences.auto_setup_bench {
        pane_el = pane_el.child(
            button(
                ui,
                "recording-bench-settings",
                "Bench Preset Settings…",
                ButtonTone::Secondary,
                !closing,
                |state: &mut AppState, _tx: &mut Tx| {
                    state
                        .shell
                        .open_settings(Some(super::commands::SettingsGroup::BenchInstruments));
                },
            )
            .w_full()
            .description("Edit bench presets in Settings")
            .key("recording-bench-settings"),
        );
    }
    if let Some(status) = shell.calibration.status_text() {
        pane_el = pane_el.child(caption(ui, status).key("recording-calibration-caption"));
    }
    if let Some(status) = shell.preparation.status_text() {
        pane_el = pane_el.child(caption(ui, status).key("recording-preparation-caption"));
    }
    if let Some(status) = shell.bench_displays_status() {
        pane_el = pane_el.child(caption(ui, status).key("recording-bench-displays-caption"));
    }
    if let Some(status) = shell.bench_setup_status() {
        pane_el = pane_el.child(caption(ui, status).key("recording-bench-setup-caption"));
    }
    if let Some(status) = shell.voice_listener_caption() {
        pane_el = pane_el.child(caption(ui, status).key("recording-voice-caption"));
    }
    let folder_actions = action_row(ui)
        .child(
            button(
                ui,
                "choose-folder",
                "Change Folder",
                ButtonTone::Secondary,
                !shell.session.is_active() && !closing,
                |state: &mut AppState, _tx: &mut Tx| {
                    state.shell.request_choose_output_folder();
                },
            )
            .grow(1.0),
        )
        .child(
            button(
                ui,
                "open-output-folder",
                "Open Folder",
                ButtonTone::Secondary,
                !closing,
                |state: &mut AppState, _tx: &mut Tx| {
                    state.shell.request_open_output_folder();
                },
            )
            .grow(1.0),
        );
    pane_el
        .child(folder_actions)
        .child(caption(ui, shell.recording.note(editable_name)))
}

fn recording_name_row(ui: Ui, app: &AppState, editable: bool) -> El {
    let shell = &app.shell;
    let editing = shell
        .rename
        .is_editing(RecordingRenameTarget::NextRecording);
    if editing {
        let field = rename_field(
            ui,
            "recording-name-input",
            "Next recording file name",
            &shell.rename.edit,
            "recording.mcap",
        )
        .on_edit(|state: &mut AppState| &mut state.shell.rename.edit)
        .on_input_change(|state: &mut AppState, _tx: &mut Tx| {
            state.shell.clear_rename_error();
        })
        .on_input_key(
            |state: &mut AppState, event: &KeyEvent, _tx: &mut Tx| match &event.key {
                Key::Escape => {
                    state.shell.cancel_rename();
                    true
                }
                _ => false,
            },
        )
        .on_submit(|state: &mut AppState, _tx: &mut Tx| {
            state.shell.commit_rename();
        });
        let mut editor = col()
            .key("recording-name-action")
            .role("group")
            .label("Recording file name editor")
            .w_full()
            .min_w(0.0)
            .gap(ui.px(SPACE_XS_REM))
            .child(section_label(ui, "FILE NAME"))
            .child(field);
        if let Some(error) = shell.rename.error.as_ref() {
            editor = editor.child(
                caption_colored(ui, error.clone(), ui.danger_color()).key("recording-name-error"),
            );
        }
        editor = editor
            .child(caption(
                ui,
                "Enter sets the next recording name · Escape keeps the suggestion",
            ))
            .child(button(
                ui,
                "recording-name-cancel",
                "Cancel",
                ButtonTone::Secondary,
                true,
                |state: &mut AppState, _tx: &mut Tx| {
                    state.shell.cancel_rename();
                },
            ));
        editor
    } else {
        let name = shell.recording_file_name();
        let mut row_el = el()
            .key("recording-name-action")
            .role("button")
            .label("Recording file name")
            .description(if editable {
                "Choose the file name for the next recording"
            } else {
                "Recording file name is fixed while recording is active"
            })
            .focusable(editable)
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(ui.px(SPACE_SM_REM))
            .child(
                col()
                    .min_w(0.0)
                    .grow(1.0)
                    .gap(ui.px(SPACE_XS_REM))
                    .child(section_label(ui, "FILE NAME"))
                    .child(medium(ui, name))
                    .child(caption(
                        ui,
                        format!("Saves to {}", shell.preferences.output_folder_name()),
                    )),
            );
        if editable {
            row_el = row_el
                .cursor(Cursor::Pointer)
                .child(text("✎").font(ui.section_style()).color(ui.accent_color()))
                .on_press(|state: &mut AppState, _tx: &mut Tx| {
                    state.shell.begin_next_recording_name();
                });
        } else {
            row_el = row_el.child(
                text("✎")
                    .font(ui.section_style())
                    .color(ui.disabled_text_color()),
            );
        }
        row_el
    }
}

fn toggle_tile(
    ui: Ui,
    key: &'static str,
    label: &'static str,
    caption_text: &'static str,
    checked: bool,
    enabled: bool,
    on_press: impl Fn(&mut AppState, &mut Tx) + 'static,
) -> El {
    row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .justify_between()
        .gap(ui.px(SPACE_SM_REM))
        .child(
            col()
                .min_w(0.0)
                .grow(1.0)
                .gap(ui.px(SPACE_XS_REM))
                .child(single_line(ui, label, ui.text_color()))
                .child(caption(ui, caption_text)),
        )
        .child(toggle_switch(ui, key, label, checked, enabled, on_press))
}

fn replay_pane(ui: Ui, app: &AppState, cx: &mut Cx<AppState>) -> El {
    let shell = &app.shell;
    let closing = shell.close.blocks_actions();
    let loaded_name = shell.replay.display_file_name();
    let mut pane_el = pane(ui, "replay-pane", "Replay")
        .child(section_label(ui, "REPLAY"))
        .child(card_title(ui, "Replay"));
    if let Some(name) = loaded_name {
        pane_el = pane_el.child(medium(ui, name));
    } else {
        pane_el = pane_el.child(caption(ui, "No recording loaded."));
    }
    if let Some(completion) = shell.replay.completion {
        pane_el = pane_el.child(caption(ui, completion.status_text()));
    }
    let can_restart = shell.replay.is_loaded() && !shell.session.is_active() && !closing;
    let can_loop = shell.replay.is_loaded()
        && !closing
        && !matches!(
            shell.session.phase(),
            SessionPhase::Failed | SessionPhase::Stopping
        );
    pane_el = pane_el
        .child(
            button(
                ui,
                "replay-open-recording",
                "Open Recording…",
                ButtonTone::Secondary,
                !closing && !shell.recording_active(),
                |state: &mut AppState, _tx: &mut Tx| {
                    state.shell.request_open_recording();
                },
            )
            .w_full(),
        )
        .child(
            button(
                ui,
                "replay-from-start",
                "↺ Replay from Start",
                ButtonTone::Secondary,
                can_restart,
                |state: &mut AppState, _tx: &mut Tx| {
                    state.shell.request_replay_from_start();
                },
            )
            .w_full()
            .description("Replay the loaded recording from the start."),
        )
        .child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .gap(ui.px(SPACE_SM_REM))
                .child(medium(ui, "Loop"))
                .child(toggle_switch(
                    ui,
                    "replay-loop-toggle",
                    "Loop replay",
                    shell.replay.looping,
                    can_loop,
                    |state: &mut AppState, _tx: &mut Tx| {
                        state.shell.toggle_replay_loop();
                    },
                )),
        )
        .child(
            col()
                .key("replay-analysis-host")
                .w_full()
                .min_w(0.0)
                .child(replay::view(app, cx)),
        );
    pane_el
}

fn rerun_pane(ui: Ui, app: &AppState) -> El {
    let shell = &app.shell;
    pane(ui, "rerun-pane", "Rerun")
        .child(section_label(ui, "RERUN"))
        .child(card_title(ui, "Rerun"))
        .child(
            button(
                ui,
                "rerun-toggle",
                shell.rerun_label(),
                ButtonTone::Secondary,
                shell.rerun_available(),
                |state: &mut AppState, _tx: &mut Tx| {
                    state.shell.request_toggle_rerun();
                },
            )
            .w_full()
            .description("Stream live events to Rerun."),
        )
        .child(caption(ui, "Connect the live Rerun stream."))
}

fn telemetry_pane(ui: Ui, app: &AppState) -> El {
    let shell = &app.shell;
    let diagnostics = shell.diagnostics.as_ref();
    let rate = diagnostics.and_then(|diagnostics| diagnostics.total_rate_hz);
    let events = diagnostics.and_then(|diagnostics| diagnostics.total_events);
    let fps = diagnostics.and_then(|diagnostics| diagnostics.preview_fps);
    let backlog = diagnostics.and_then(|diagnostics| diagnostics.backlog);
    let dropped = diagnostics.and_then(|diagnostics| diagnostics.dropped_packets);
    let pills = row()
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .gap(ui.px(SPACE_XS_REM))
        .child(chip(
            ui,
            "telemetry-rate-chip",
            format_rate_hz(rate),
            ui.secondary_color(),
        ))
        .child(chip(
            ui,
            "telemetry-events-chip",
            format_count(events, CountUnit::Events),
            ui.secondary_color(),
        ))
        .child(chip(
            ui,
            "telemetry-fps-chip",
            format!(
                "{} fps",
                format_count(fps.map(|value| value as u64), CountUnit::None).trim()
            ),
            ui.secondary_color(),
        ))
        .child(chip(
            ui,
            "telemetry-backlog-chip",
            format!("Backlog {}", format_count(backlog, CountUnit::None)),
            ui.secondary_color(),
        ))
        .child(chip(
            ui,
            "telemetry-dropped-chip",
            format!("Dropped {}", format_count(dropped, CountUnit::Packets)),
            ui.secondary_color(),
        ));
    let toggle_label = if shell.telemetry_details_expanded {
        "Hide Metrics"
    } else {
        "Show All Metrics"
    };
    let mut pane_el = pane(ui, "telemetry-pane", "Telemetry")
        .child(section_label(ui, "TELEMETRY"))
        .child(pills)
        .child(
            button(
                ui,
                "telemetry-details-toggle",
                toggle_label,
                ButtonTone::Secondary,
                true,
                |state: &mut AppState, _tx: &mut Tx| {
                    state.shell.toggle_telemetry_details();
                },
            )
            .description("Show developer telemetry details"),
        );
    if shell.telemetry_details_expanded {
        pane_el = pane_el.child(
            col().key("telemetry-details").w_full().min_w(0.0).child(
                contained_scroll("telemetry-details-scroll")
                    .max_h(ui.px(SESSION_DIAGNOSTICS_MAX_HEIGHT_REM))
                    .child(mono_text(
                        ui,
                        shell.technical_diagnostics_text(),
                        ui.secondary_color(),
                    )),
            ),
        );
    }
    pane_el
}

fn diagnostics_pane(ui: Ui, app: &AppState) -> El {
    let shell = &app.shell;
    let active = shell.session.is_active();
    let status_symbol = if active { "●" } else { "○" };
    let status_text = if (shell.session.phase() == SessionPhase::Idle
        || (shell.is_replay_session() && shell.session.phase() == SessionPhase::Completed))
        && !shell.status_line.is_empty()
    {
        shell.status_line.clone()
    } else {
        shell.phase_label().to_owned()
    };
    let mut pane_el = pane(ui, "diagnostics-pane", "Diagnostics")
        .child(section_label(ui, "DIAGNOSTICS"))
        .child(
            text(format!("{status_symbol} {status_text}"))
                .key("session-status")
                .role("status")
                .wrap()
                .font(ui.body_style())
                .color(ui.secondary_color()),
        );
    if !shell.status_line.is_empty() && active {
        pane_el = pane_el.child(
            text(shell.status_line.clone())
                .key("session-action-status")
                .wrap()
                .font(ui.caption_style())
                .color(ui.accent_color()),
        );
    }
    let failure_details = bench_failure_details(&shell.hardware);
    if !failure_details.is_empty() {
        let mut details = col()
            .key("diagnostics-bench-details")
            .role("group")
            .label("Bench instrument technical details")
            .w_full()
            .min_w(0.0)
            .gap(ui.px(SPACE_XS_REM))
            .child(section_label(ui, "BENCH INSTRUMENT DETAILS"));
        for (index, (label, detail)) in failure_details.into_iter().enumerate() {
            details = details.child(medium(ui, label)).child(
                mono_text(ui, detail.to_owned(), ui.secondary_color())
                    .key(format!("diagnostics-bench-detail-{index}")),
            );
        }
        pane_el = pane_el.child(details);
    }
    if let Some(notice) = shell.session_error.as_ref() {
        let toggle_label = if shell.error_details_expanded {
            "Hide Details"
        } else {
            "Show Details"
        };
        let mut actions = action_row(ui).child(button(
            ui,
            "session-error-details-toggle",
            toggle_label,
            ButtonTone::Secondary,
            true,
            |state: &mut AppState, _tx: &mut Tx| {
                state.shell.toggle_error_details();
            },
        ));
        if notice.can_retry {
            actions = actions.child(button(
                ui,
                "session-error-retry",
                "Retry Camera",
                ButtonTone::Secondary,
                !active,
                |state: &mut AppState, _tx: &mut Tx| {
                    state.shell.execute_alert_action(AlertAction::RetryCamera);
                },
            ));
        }
        pane_el = pane_el.child(actions);
        if shell.error_details_expanded {
            let mut detail_text = notice.message.clone();
            if !notice.detail.trim().is_empty() {
                if !detail_text.is_empty() {
                    detail_text.push('\n');
                }
                detail_text.push_str(&notice.detail);
            }
            if !notice.recovery.trim().is_empty() {
                if !detail_text.is_empty() {
                    detail_text.push('\n');
                }
                detail_text.push_str(&notice.recovery);
            }
            pane_el = pane_el.child(
                contained_scroll("session-error-details")
                    .max_h(ui.px(SESSION_DIAGNOSTICS_MAX_HEIGHT_REM))
                    .child(mono_text(ui, detail_text, ui.secondary_color())),
            );
        }
    }
    pane_el
}

fn session_pane(ui: Ui, app: &AppState) -> El {
    let shell = &app.shell;
    let toggle_label = if shell.session_details_expanded {
        "Hide Details"
    } else {
        "Show Details"
    };
    let mut pane_el = pane(ui, "session-pane", "Session")
        .child(section_label(ui, "SESSION"))
        .child(
            col()
                .w_full()
                .min_w(0.0)
                .gap(ui.px(SPACE_XS_REM))
                .child(medium(ui, shell.phase_label()))
                .child(caption(ui, shell.recording_context_summary.clone())),
        )
        .child(button(
            ui,
            "session-details-toggle",
            toggle_label,
            ButtonTone::Secondary,
            true,
            |state: &mut AppState, _tx: &mut Tx| {
                state.shell.toggle_session_details();
            },
        ));
    if shell.session_details_expanded {
        let mut details = col()
            .key("session-details")
            .w_full()
            .min_w(0.0)
            .gap(ui.px(SPACE_XS_REM))
            .child(section_label(ui, "GUIDANCE"))
            .child(
                contained_scroll("session-guidance-scroll")
                    .max_h(ui.px(SESSION_GUIDANCE_MAX_HEIGHT_REM))
                    .child(caption(ui, shell.session_guidance_text())),
            )
            .child(section_label(ui, "TECHNICAL DETAILS"))
            .child(
                contained_scroll("session-technical-details")
                    .max_h(ui.px(SESSION_DIAGNOSTICS_MAX_HEIGHT_REM))
                    .child(mono_text(
                        ui,
                        shell.technical_diagnostics_text(),
                        ui.secondary_color(),
                    )),
            );
        if let Some(size) = shell.recording_file_size_label() {
            details = details.child(caption(ui, format!("Recording file size: {size}")));
        }
        pane_el = pane_el.child(details);
    }
    pane_el
}

fn alerts_overlay(ui: Ui, alerts: &[AlertEntry]) -> El {
    let inset = ui.px(VIEWPORT_INSET_REM);
    let available = (ui.width - 2.0 * inset).max(0.0);
    let width = ui.px(NOTIFICATION_TRAY_WIDTH_REM).min(available);
    let left = (ui.width - width - inset).max(0.0);
    let max_height = (ui.height - 2.0 * inset).max(0.0);
    let tray_height = ui.px(NOTIFICATION_TRAY_MAX_HEIGHT_REM).min(max_height);
    let mut tray = col()
        .key("alerts-tray")
        .role("group")
        .label("Alerts")
        .absolute(left, inset)
        .w(width)
        .max_h(tray_height)
        .gap(ui.px(SPACE_SM_REM))
        .scroll(ScrollSpec::default())
        .overscroll_behavior(rune::OverscrollBehavior::Contain);
    for alert in alerts {
        tray = tray.child(alert_card(ui, alert));
    }
    tray
}

fn alert_card(ui: Ui, alert: &AlertEntry) -> El {
    let kind = alert.kind;
    let tone_color = ui.color(alert.state.tone.color(ui.p));
    let mut card = col()
        .key(kind.alert_key())
        .role("alert")
        .label(alert.state.title.clone())
        .w_full()
        .min_w(0.0)
        .gap(ui.px(SPACE_XS_REM))
        .padding(ui.px(ALERT_CARD_PADDING_REM))
        .fill(ui.surface_color())
        .border(ui.px(CONTROL_BORDER_REM), tone_color)
        .radius(ui.px(RADIUS_REM))
        .child(
            text(alert.state.title.clone())
                .font(ui.medium_style())
                .color(tone_color),
        );
    if !alert.state.message.is_empty() {
        card = card.child(caption_colored(
            ui,
            alert.state.message.clone(),
            ui.text_color(),
        ));
    }
    for line in &alert.state.lines {
        card = card.child(caption(ui, line.clone()));
    }
    if let Some(detail) = alert.state.detail.as_ref() {
        card = card.child(caption(ui, detail.clone()));
    }
    let mut actions = action_row(ui);
    for action in &alert.actions {
        let action = *action;
        actions = actions.child(button(
            ui,
            action.key(),
            action.label(),
            ButtonTone::Secondary,
            true,
            move |state: &mut AppState, _tx: &mut Tx| {
                state.shell.execute_alert_action(action);
            },
        ));
    }
    actions = actions.child(button(
        ui,
        kind.dismiss_selector(),
        "Dismiss",
        ButtonTone::Secondary,
        true,
        move |state: &mut AppState, _tx: &mut Tx| {
            state.shell.dismiss_notification(kind);
        },
    ));
    card.child(actions)
}

fn palette_overlay(ui: Ui, app: &AppState) -> El {
    let shell = &app.shell;
    let palette_entries = shell.palette_entries();
    let max_pane_width = (ui.width - 2.0 * ui.px(VIEWPORT_INSET_REM)).max(0.0);
    let pane_width = ui.px(COMMAND_PALETTE_WIDTH_REM).min(max_pane_width);
    let query = &shell.palette.query;
    let mut input_row = row()
        .key("command-palette-input")
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(ui.px(SPACE_SM_REM));
    if query.is_empty() {
        input_row = input_row
            .child(
                text("Search settings and actions")
                    .key("command-palette-placeholder")
                    .font(ui.body_style())
                    .color(ui.secondary_color())
                    .grow(1.0)
                    .min_w(0.0),
            )
            .child(
                text("▌")
                    .key("command-palette-caret")
                    .font(ui.body_style())
                    .color(ui.accent_color()),
            );
    } else {
        input_row = input_row
            .child(
                text(query.clone())
                    .key("command-palette-text")
                    .font(ui.body_style())
                    .color(ui.text_color())
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate(),
            )
            .child(
                text("▌")
                    .key("command-palette-caret")
                    .font(ui.body_style())
                    .color(ui.accent_color()),
            );
    }
    let query_row = row()
        .key("command-palette-query")
        .role("textbox")
        .label("Command palette search")
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(ui.px(SPACE_SM_REM))
        .px(ui.px(SPACE_SM_REM))
        .py(ui.px(SPACE_SM_REM))
        .child(caption(ui, "⌘K"))
        .child(input_row)
        .child(icon_button(
            ui,
            "command-palette-close",
            "Close command palette",
            "×",
            true,
            |state: &mut AppState, _tx: &mut Tx| {
                state.shell.palette.close();
            },
        ));
    let mut pane_el = pane(ui, "command-palette", "Command palette")
        .role("dialog")
        .w(pane_width)
        .gap(ui.px(SPACE_XS_REM))
        .child(query_row)
        .child(divider(ui));
    let mut list = col()
        .key("palette-entry-list")
        .role("listbox")
        .label("Commands")
        .w_full()
        .min_w(0.0)
        .gap(ui.px(SPACE_XS_REM));
    if palette_entries.is_empty() {
        list = list.child(
            text("No matching commands.")
                .key("command-palette-empty")
                .font(ui.body_style())
                .color(ui.secondary_color()),
        );
    }
    for (index, entry) in palette_entries.iter().take(9).enumerate() {
        list = list.child(palette_entry_row(
            ui,
            index,
            entry,
            index == shell.palette.selected,
        ));
    }
    pane_el = pane_el
        .child(
            contained_scroll("command-palette-results-scroll")
                .max_h(ui.px(COMMAND_PALETTE_MAX_HEIGHT_REM))
                .child(list),
        )
        .child(
            text("Open with / or ⌘K. Use arrow keys, Enter and Esc.")
                .key("command-palette-help")
                .font(ui.caption_style())
                .color(ui.secondary_color()),
        );
    col()
        .key("command-palette-backdrop")
        .role("group")
        .label("Command palette")
        .absolute(0.0, 0.0)
        .size(ui.width, ui.height)
        .items_center()
        .padding(ui.px(VIEWPORT_INSET_REM))
        .fill(ui.background_color().alpha(OVERLAY_BACKDROP_ALPHA))
        .child(pane_el)
}

fn palette_entry_row(ui: Ui, index: usize, entry: &PaletteEntry, selected: bool) -> El {
    let action = entry.action;
    let label_color = if selected {
        ui.on_accent_color()
    } else {
        ui.text_color()
    };
    let detail_color = if selected {
        ui.on_accent_color()
    } else {
        ui.secondary_color()
    };
    let fill = if selected {
        ui.accent_color()
    } else {
        ui.inset_color()
    };
    let border = if selected {
        ui.accent_color()
    } else {
        ui.border_color()
    };
    col()
        .key(format!("palette-entry-{index}"))
        .role("option")
        .label(entry.title)
        .description(entry.detail.clone())
        .checked(selected)
        .a11y_selected(selected)
        .focusable(true)
        .w_full()
        .min_w(0.0)
        .gap(ui.px(SPACE_XS_REM))
        .px(ui.px(CONTROL_HORIZONTAL_PADDING_REM))
        .py(ui.px(CONTROL_VERTICAL_PADDING_REM))
        .radius(ui.px(SMALL_RADIUS_REM))
        .fill(fill)
        .border(ui.px(HAIRLINE_REM), border)
        .cursor(Cursor::Pointer)
        .on_press(move |state: &mut AppState, _tx: &mut Tx| {
            state.shell.activate_palette_action(action);
        })
        .child(text(entry.title).font(ui.medium_style()).color(label_color))
        .child(
            text(entry.detail.clone())
                .font(ui.caption_style())
                .color(detail_color)
                .wrap(),
        )
}
