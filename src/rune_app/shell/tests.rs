use std::path::PathBuf;

use rune::{Env, Key, KeyEvent, Mods, Runtime};

use crate::rune_app::shell::{
    CaptureSource, CaptureSourceMode, CentrePaneKind, CentreView, CommandStateSnapshot,
    NotificationFeed, PreviewState, RecordingPhase, RerunPhase, SessionPhase, SessionSnapshot,
    ShellSnapshot, ShellState, view,
};
use crate::rune_app::state::AppState;

fn mount(app: AppState, width: f32, height: f32) -> Runtime<AppState> {
    let mut rt = Runtime::new(app, view, (width, height), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt
}

fn has_key(rt: &Runtime<AppState>, key: &str) -> bool {
    rt.elements()
        .iter()
        .any(|element| !element.exiting && element.key.as_deref() == Some(key))
}

fn element_label(rt: &Runtime<AppState>, key: &str) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|element| !element.exiting && element.key.as_deref() == Some(key))
        .and_then(|element| element.label)
}

fn palette_entry_count(rt: &Runtime<AppState>) -> usize {
    rt.elements()
        .iter()
        .filter(|element| {
            !element.exiting
                && element.key.as_deref().is_some_and(|key| {
                    key.strip_prefix("palette-entry-").is_some_and(|suffix| {
                        !suffix.is_empty()
                            && suffix.chars().all(|character| character.is_ascii_digit())
                    })
                })
        })
        .count()
}

fn running_shell_app() -> Result<AppState, String> {
    let mut app = AppState::default();
    let snapshot = ShellSnapshot {
        revision: 1,
        session: SessionSnapshot {
            generation: 1,
            phase: SessionPhase::Running,
            source: Some(CaptureSource::Camera),
            camera_ready: true,
            message: String::new(),
            retryable: false,
        },
        ..ShellSnapshot::default()
    };
    if !app.shell.sync_snapshot(snapshot) {
        return Err("running snapshot did not apply".into());
    }
    let commands = CommandStateSnapshot {
        revision: 1,
        recording_phase: Some(RecordingPhase::Idle),
        preview_paused: Some(false),
        rerun_phase: RerunPhase::Disabled,
        ..CommandStateSnapshot::default()
    };
    if !app.shell.sync_command_state(commands) {
        return Err("command snapshot did not apply".into());
    }
    Ok(app)
}

#[test]
fn shell_regions_mount_at_min_laptop_and_wide_viewports() -> Result<(), String> {
    let sizes = [(640.0, 480.0), (1100.0, 800.0), (1600.0, 1000.0)];
    for (width, height) in sizes {
        let rt = mount(AppState::default(), width, height);
        for key in [
            "capture-shell-root",
            "capture-toolbar",
            "capture-body",
            "shell-center",
            "shell-left-rail",
            "shell-right-rail",
            "recording-pane",
            "replay-pane",
            "rerun-pane",
            "diagnostics-pane",
            "session-pane",
            "preview-root",
            "preview-focus-toggle",
            "primary-capture",
            "connect-camera",
            "source-camera",
            "source-synthetic",
            "source-replay",
            "apparatus-status-row",
            "apparatus-evk4-preview",
            "apparatus-piezo-contact",
            "apparatus-wavegen",
            "apparatus-scope",
        ] {
            if !has_key(&rt, key) {
                return Err(format!("missing {key} at {width}x{height}"));
            }
        }
        if has_key(&rt, "telemetry-pane") {
            return Err(format!("telemetry pane leaked at {width}x{height}"));
        }
        if element_label(&rt, "capture-shell-root").as_deref() != Some("Prophesee Capture") {
            return Err("root application label is wrong".into());
        }
        let root = rt
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("capture-shell-root"))
            .ok_or_else(|| "root element missing".to_owned())?;
        if root.role != "application" {
            return Err(format!("unexpected root role {}", root.role));
        }
        let toolbar = rt
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("capture-toolbar"))
            .ok_or_else(|| "toolbar element missing".to_owned())?;
        if toolbar.role != "toolbar" {
            return Err(format!("unexpected toolbar role {}", toolbar.role));
        }
    }
    Ok(())
}

#[test]
fn developer_mode_reveals_telemetry_and_details_disclosure() -> Result<(), String> {
    let mut app = AppState::default();
    app.shell.preferences.developer_mode = true;
    let rt = mount(app, 1280.0, 900.0);
    if !has_key(&rt, "telemetry-pane")
        || !has_key(&rt, "telemetry-details-toggle")
        || has_key(&rt, "telemetry-details")
    {
        return Err("telemetry pane initial state is wrong".into());
    }
    let mut expanded = AppState::default();
    expanded.shell.preferences.developer_mode = true;
    expanded.shell.telemetry_details_expanded = true;
    let rt = mount(expanded, 1280.0, 900.0);
    if !has_key(&rt, "telemetry-details") {
        return Err("expanded telemetry details did not render".into());
    }
    if element_label(&rt, "telemetry-details-toggle").as_deref() != Some("Hide Metrics") {
        return Err("expanded telemetry disclosure label is wrong".into());
    }
    Ok(())
}

#[test]
fn focus_mode_hides_toolbar_and_rails_and_shows_exit() -> Result<(), String> {
    let mut app = AppState::default();
    app.shell.enter_focus_view();
    let rt = mount(app, 1100.0, 800.0);
    if has_key(&rt, "capture-toolbar")
        || has_key(&rt, "shell-left-rail")
        || has_key(&rt, "shell-right-rail")
    {
        return Err("focus view did not hide chrome".into());
    }
    if !has_key(&rt, "preview-focus-exit") || !has_key(&rt, "preview-root") {
        return Err("focus view should keep preview and exit affordance".into());
    }
    Ok(())
}

#[test]
fn palette_overlay_renders_filtered_entries() -> Result<(), String> {
    let mut app = AppState::default();
    app.shell.palette.open();
    let rt = mount(app, 1100.0, 800.0);
    for key in [
        "command-palette-backdrop",
        "command-palette",
        "command-palette-query",
        "command-palette-input",
        "command-palette-placeholder",
        "command-palette-caret",
        "command-palette-help",
        "command-palette-close",
        "palette-entry-0",
        "palette-entry-8",
    ] {
        if !has_key(&rt, key) {
            return Err(format!("palette missing {key}"));
        }
    }
    if has_key(&rt, "palette-entry-9") || palette_entry_count(&rt) != 9 {
        return Err("palette should render at most nine rows".into());
    }
    let mut filtered = AppState::default();
    filtered.shell.palette.open();
    filtered.shell.palette.set_query("split".into());
    let rt = mount(filtered, 1100.0, 800.0);
    if palette_entry_count(&rt) != 1 || !has_key(&rt, "command-palette-text") {
        return Err("filtered palette did not render one row and typed text".into());
    }
    Ok(())
}

#[test]
fn centre_panes_embed_preview_piezo_needle_timeline_and_replay_views() -> Result<(), String> {
    let mut app = AppState::default();
    app.shell.set_centre_view(CentreView::Split);
    app.shell.add_centre_pane(CentrePaneKind::Needle);
    let rt = mount(app, 1280.0, 900.0);
    for key in [
        "centre-pane-tab-events",
        "centre-pane-tab-contact",
        "centre-pane-tab-needle",
        "centre-pane-remove-events",
        "centre-pane-slot-events",
        "centre-pane-slot-contact",
        "centre-pane-slot-needle",
        "preview-root",
        "piezo-contact-pane",
        "needle-pane",
    ] {
        if !has_key(&rt, key) {
            return Err(format!("split centre missing {key}"));
        }
    }
    let mut app = AppState::default();
    app.shell.set_centre_view(CentreView::Needle);
    let rt = mount(app, 1100.0, 800.0);
    if !has_key(&rt, "needle-pane") || has_key(&rt, "preview-root") {
        return Err("single needle view mounted the wrong panes".into());
    }
    let mut app = AppState::default();
    app.shell
        .open_recording_file(PathBuf::from("/captures/trial.mcap"));
    let rt = mount(app, 1280.0, 900.0);
    for key in [
        "replay-analysis-root",
        "replay-timeline-pane",
        "timeline-pane",
        "replay-from-start",
        "replay-loop-toggle",
    ] {
        if !has_key(&rt, key) {
            return Err(format!("replay wiring missing {key}"));
        }
    }
    Ok(())
}

#[test]
fn alerts_overlay_does_not_shift_toolbar_layout() -> Result<(), String> {
    let rt = mount(AppState::default(), 1280.0, 900.0);
    let Some((before, _)) = rt.presented("capture-toolbar") else {
        return Err("toolbar was not presented".into());
    };
    if has_key(&rt, "alerts-tray") {
        return Err("empty alerts tray should not mount".into());
    }
    let mut alert_app = AppState::default();
    alert_app.shell.notifications = NotificationFeed {
        settings_warning: Some("Settings could not be saved".into()),
        ..NotificationFeed::default()
    };
    let mut alert_rt = mount(alert_app, 1280.0, 900.0);
    let Some((after, _)) = alert_rt.presented("capture-toolbar") else {
        return Err("toolbar disappeared after alert".into());
    };
    let [before_x, before_y, before_w, before_h] = before;
    let [after_x, after_y, after_w, after_h] = after;
    if (before_x - after_x).abs() > 0.01
        || (before_y - after_y).abs() > 0.01
        || (before_w - after_w).abs() > 0.01
        || (before_h - after_h).abs() > 0.01
    {
        return Err(format!(
            "alert shifted toolbar from {before:?} to {after:?}"
        ));
    }
    if !has_key(&alert_rt, "alerts-tray") || !has_key(&alert_rt, "alert-settings") {
        return Err("alert overlay did not render".into());
    }
    if !alert_rt.try_click("settings-warning-dismiss").is_ok() {
        return Err("alert dismiss button was not clickable".into());
    }
    alert_rt.frame(1.0 / 60.0);
    if has_key(&alert_rt, "alert-settings") {
        return Err("dismissed alert remained mounted".into());
    }
    Ok(())
}

#[test]
fn inline_recording_rename_renders_validation_and_cancels() -> Result<(), String> {
    let app = running_shell_app()?;
    let mut rt = mount(app, 1280.0, 900.0);
    if !has_key(&rt, "recording-name-action") {
        return Err("recording name action missing".into());
    }
    if let Err(error) = rt.try_click("recording-name-action") {
        return Err(format!("recording name action was not clickable: {error}"));
    }
    rt.frame(1.0 / 60.0);
    if !has_key(&rt, "recording-name-input") {
        return Err("rename input did not mount".into());
    }
    let input = rt
        .elements()
        .into_iter()
        .find(|element| element.key.as_deref() == Some("recording-name-input"))
        .ok_or_else(|| "rename input missing".to_owned())?;
    if input.role != "textbox" {
        return Err(format!("rename input role is {}", input.role));
    }
    let mut invalid = running_shell_app()?;
    invalid.shell.begin_next_recording_name();
    invalid.shell.rename.edit.text = "bad/name".into();
    invalid.shell.commit_rename();
    let mut error_rt = mount(invalid, 1280.0, 900.0);
    if !has_key(&error_rt, "recording-name-error") {
        return Err("invalid rename did not render validation error".into());
    }
    if !error_rt.try_click("recording-name-cancel").is_ok() {
        return Err("rename cancel was not clickable".into());
    }
    error_rt.frame(1.0 / 60.0);
    if has_key(&error_rt, "recording-name-input") || has_key(&error_rt, "recording-name-error") {
        return Err("rename editor did not close on cancel".into());
    }
    Ok(())
}

#[test]
fn left_rail_tabs_switch_source_setup_and_bench_panes() -> Result<(), String> {
    let rt = mount(AppState::default(), 1280.0, 900.0);
    if !has_key(&rt, "shell-source-pane")
        || has_key(&rt, "setup-pane")
        || has_key(&rt, "bench-piezo-pane")
    {
        return Err("default source tab mounted the wrong panes".into());
    }
    let mut setup = AppState::default();
    setup
        .shell
        .select_left_tab(crate::rune_app::shell::LeftRailTab::Setup);
    let rt = mount(setup, 1280.0, 900.0);
    if !has_key(&rt, "setup-pane") || !has_key(&rt, "camera-controls") {
        return Err("setup tab did not mount setup pane".into());
    }
    let mut bench = AppState::default();
    bench
        .shell
        .select_left_tab(crate::rune_app::shell::LeftRailTab::Bench);
    let rt = mount(bench, 1280.0, 900.0);
    if !has_key(&rt, "bench-piezo-pane")
        || !has_key(&rt, "reconnect-piezo")
        || !has_key(&rt, "scope-channel-4")
    {
        return Err("bench tab did not mount bench pane".into());
    }
    Ok(())
}

#[test]
fn root_key_routing_opens_and_closes_palette_in_headless_runtime() -> Result<(), String> {
    let mut rt = mount(AppState::default(), 1100.0, 800.0);
    if rt
        .try_focus_by_role("application", "Prophesee Capture")
        .is_err()
    {
        return Err("root application element could not be focused".into());
    }
    rt.key(KeyEvent {
        key: Key::Text("/".into()),
        mods: Mods::NONE,
    });
    rt.frame(1.0 / 60.0);
    if !rt.state.shell.palette.open || !has_key(&rt, "command-palette") {
        return Err("slash did not open the palette from the root".into());
    }
    rt.key(KeyEvent {
        key: Key::Text("s".into()),
        mods: Mods::NONE,
    });
    rt.frame(1.0 / 60.0);
    if rt.state.shell.palette.query != "s" {
        return Err("palette did not receive typed text".into());
    }
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::NONE,
    });
    rt.frame(1.0 / 60.0);
    if rt.state.shell.palette.open || has_key(&rt, "command-palette") {
        return Err("escape did not close the palette".into());
    }
    Ok(())
}

#[test]
fn toolbar_droplets_report_unknown_hardware_honestly() -> Result<(), String> {
    let rt = mount(AppState::default(), 1100.0, 800.0);
    let Some(label) = element_label(&rt, "apparatus-piezo-contact") else {
        return Err("piezo droplet missing label".into());
    };
    if label != "Piezo contact: Unknown" {
        return Err(format!("unexpected piezo droplet label {label}"));
    }
    let Some(label) = element_label(&rt, "apparatus-evk4-preview") else {
        return Err("evk4 droplet missing label".into());
    };
    if label != "EVK4 preview: Stopped" {
        return Err(format!("unexpected evk4 droplet label {label}"));
    }
    Ok(())
}

#[test]
fn shell_state_bridge_helpers_cover_pending_launch_and_preview() -> Result<(), String> {
    let mut shell = ShellState::default();
    shell.open_recording_file(PathBuf::from("/captures/trial.mcap"));
    if shell.palette_context().bench_darkening {
        return Err("default palette context should have bench darkening off".into());
    }
    match shell.take_pending_launch() {
        Some(crate::rune_app::shell::PendingLaunch::Replay(request)) => {
            if request.path != PathBuf::from("/captures/trial.mcap") {
                return Err("pending replay path was not preserved".into());
            }
        }
        _ => return Err("pending replay launch missing".into()),
    }
    let mut app = running_shell_app()?;
    app.shell.preview = PreviewState::Running;
    app.shell.request_toggle_preview();
    if !matches!(
        app.shell.take_commands().as_slice(),
        [crate::rune_app::shell::ShellCommand::TogglePreview]
    ) {
        return Err("preview toggle did not push TogglePreview".into());
    }
    app.shell.set_preview_paused(true);
    if !matches!(
        app.shell.take_commands().as_slice(),
        [crate::rune_app::shell::ShellCommand::SetPreviewPaused { paused: true }]
    ) {
        return Err("pause did not push SetPreviewPaused".into());
    }
    if !matches!(app.shell.source_mode, CaptureSourceMode::Live { .. }) {
        return Err("running camera session should be in live mode".into());
    }
    Ok(())
}
