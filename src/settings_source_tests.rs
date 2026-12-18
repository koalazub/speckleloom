use super::*;
use ::core::prelude::v1::test;
use gpui::{AppContext, Entity, IntoElement, Render, TestAppContext, px};

struct Host {
    settings: Entity<SettingsWindow>,
    focus: gpui::FocusHandle,
}
impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .id("settings-test-host")
            .track_focus(&self.focus)
            .size_full()
            .child(self.settings.clone())
    }
}

#[::core::prelude::v1::test]
fn older_preferences_without_default_source_use_camera() {
    let directory = tempfile::tempdir().expect("settings source test operation");
    let path = directory.path().join("older.conf");
    fs::write(
        &path,
        "output_dir=/captures\naccumulation_ms=80\nfit_to_window=false\n",
    )
    .expect("settings source test operation");
    let value = Settings::load_outcome_from(&path)
        .expect("settings source test operation")
        .expect("settings source test operation");
    assert_eq!(value.default_source, DefaultSource::Camera);
    assert_eq!(value.accumulation_ms, 80);
    assert!(!value.fit_to_window);
    assert_eq!(value.output_dir, PathBuf::from("/captures"));
}

#[::core::prelude::v1::test]
fn invalid_default_source_cannot_be_overwritten_without_explicit_recovery() {
    let directory = tempfile::tempdir().expect("settings source test operation");
    let path = directory.path().join("invalid.conf");
    let original =
        b"output_dir=/captures\naccumulation_ms=50\nfit_to_window=true\ndefault_source=synthetic\n";
    fs::write(&path, original).expect("settings source test operation");
    assert!(matches!(
        Settings::load_outcome_from(&path),
        Err(SettingsLoadError::Malformed { line: 4, .. })
    ));
    assert!(Settings::default().save_to(&path).is_err());
    assert_eq!(
        fs::read(&path).expect("settings source test operation"),
        original
    );
    let backup = Settings::default()
        .recover_to(&path)
        .expect("settings source test operation");
    assert_eq!(
        fs::read(backup).expect("settings source test operation"),
        original
    );
    assert_eq!(
        Settings::load_outcome_from(&path).expect("settings source test operation"),
        Some(Settings::default())
    );
}

fn press_and_release_keys(window_cx: &mut gpui::VisualTestContext, keys: &'static str) {
    for key in keys.split_whitespace() {
        let keystroke = gpui::Keystroke::parse(key).expect("settings source test operation");
        window_cx.simulate_event(gpui::KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        window_cx.simulate_event(gpui::KeyUpEvent { keystroke });
        window_cx.update(|window, app| window.draw(app).clear(app));
    }
}

#[gpui::test]
fn settings_choices_activate_from_the_keyboard_in_order(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().expect("settings source test operation");
    let path = directory.path().join("preferences.conf");
    let shared = Arc::new(Mutex::new(Settings::default()));
    let window_shared = shared.clone();
    let window_path = path.clone();
    let (_, window_cx) = cx.add_window_view(move |window, cx| {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let settings = cx
            .new(|cx| SettingsWindow::new_with_path(window_shared, None, window_path, window, cx));
        Host { settings, focus }
    });
    let handle = window_cx.windows()[0];
    window_cx.simulate_window_resize(handle, gpui::size(px(520.), px(580.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    press_and_release_keys(window_cx, "tab tab space");
    window_cx.run_until_parked();
    assert_eq!(
        shared
            .lock()
            .expect("settings source test operation")
            .default_source,
        DefaultSource::Replay
    );
    let loaded = Settings::load_outcome_from(&path)
        .expect("settings source test operation")
        .expect("settings source test operation");
    assert_eq!(loaded.default_source, DefaultSource::Replay);
}

#[gpui::test]
fn window_size_choices_persist_without_touching_other_preferences(cx: &mut TestAppContext) {
    let mounted = mount_settings(cx, Settings::default(), 640.0, 1400.0, 16.0);
    let shared = mounted.shared.clone();
    let path = mounted.path.clone();
    let initial = shared
        .lock()
        .expect("settings source test operation")
        .clone();
    let mut window_cx = gpui::VisualTestContext::from_window(mounted.window, cx);
    for (selector, expected) in [
        ("window-size-compact", WindowSize::Compact),
        ("window-size-medium", WindowSize::Medium),
        ("window-size-match-display", WindowSize::MatchDisplay),
    ] {
        let menu = window_cx
            .debug_bounds("window-size-menu")
            .expect("rendered window size pop-up button");
        window_cx.simulate_click(menu.center(), gpui::Modifiers::default());
        window_cx.run_until_parked();
        window_cx.update(|window, app| window.draw(app).clear(app));
        let bounds = window_cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("rendered window size control {selector}"));
        window_cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        window_cx.run_until_parked();
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let loaded = Settings::load_outcome_from(&path)
            .expect("settings source test operation")
            .expect("settings source test operation");
        assert_eq!(
            shared
                .lock()
                .expect("settings source test operation")
                .window_size,
            expected
        );
        assert_eq!(loaded.window_size, expected);
        assert_eq!(loaded.output_dir, initial.output_dir);
        assert_eq!(loaded.accumulation_ms, initial.accumulation_ms);
        assert_eq!(loaded.fit_to_window, initial.fit_to_window);
        assert_eq!(loaded.default_source, initial.default_source);
    }
}

#[gpui::test]
fn actual_default_source_controls_persist_without_writing_real_preferences(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().expect("settings source test operation");
    let path = directory.path().join("preferences.conf");
    let shared = Arc::new(Mutex::new(Settings::default()));
    let initial = shared
        .lock()
        .expect("settings source test operation")
        .clone();
    let window_shared = shared.clone();
    let window_path = path.clone();
    let (_, window_cx) = cx.add_window_view(move |window, cx| {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let settings = cx
            .new(|cx| SettingsWindow::new_with_path(window_shared, None, window_path, window, cx));
        Host { settings, focus }
    });
    let handle = window_cx.windows()[0];
    window_cx.simulate_window_resize(handle, gpui::size(px(1024.), px(768.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    for (selector, expected) in [
        ("default-source-camera", DefaultSource::Camera),
        ("default-source-replay", DefaultSource::Replay),
        ("default-source-camera", DefaultSource::Camera),
    ] {
        let bounds = window_cx
            .debug_bounds(selector)
            .expect("rendered default source control");
        window_cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        window_cx.run_until_parked();
        window_cx.update(|window, app| window.draw(app).clear(app));
        let loaded = Settings::load_outcome_from(&path)
            .expect("settings source test operation")
            .expect("settings source test operation");
        assert_eq!(
            shared
                .lock()
                .expect("settings source test operation")
                .default_source,
            expected
        );
        assert_eq!(loaded.default_source, expected);
        assert_eq!(loaded.output_dir, initial.output_dir);
        assert_eq!(loaded.accumulation_ms, initial.accumulation_ms);
        assert_eq!(loaded.fit_to_window, initial.fit_to_window);
    }
}

struct MountedSettings {
    shared: Arc<Mutex<Settings>>,
    settings: Entity<SettingsWindow>,
    path: PathBuf,
    window: gpui::AnyWindowHandle,
    _directory: tempfile::TempDir,
}

fn mount_settings(
    cx: &mut TestAppContext,
    value: Settings,
    width: f32,
    height: f32,
    rem: f32,
) -> MountedSettings {
    cx.executor().allow_parking();
    cx.update(crate::context_text_input::init);
    let directory = tempfile::tempdir().expect("settings source test operation");
    let path = directory.path().join("preferences.conf");
    let shared = Arc::new(Mutex::new(value));
    let window_shared = shared.clone();
    let window_path = path.clone();
    let (host, window_cx) = cx.add_window_view(move |window, cx| {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let settings = cx
            .new(|cx| SettingsWindow::new_with_path(window_shared, None, window_path, window, cx));
        Host { settings, focus }
    });
    let settings = host.read_with(window_cx, |host, _| host.settings.clone());
    let window = window_cx
        .windows()
        .last()
        .copied()
        .expect("settings test window");
    window_cx.simulate_window_resize(window, gpui::size(px(width), px(height)));
    window_cx.update(|window, app| {
        window.set_rem_size(px(rem));
        window.draw(app).clear(app);
    });
    MountedSettings {
        shared,
        settings,
        path,
        window,
        _directory: directory,
    }
}

#[gpui::test]
fn every_settings_control_is_a_distinct_tab_stop(cx: &mut TestAppContext) {
    let mounted = mount_settings(cx, Settings::default(), 640.0, 480.0, 16.0);
    let mut window_cx = gpui::VisualTestContext::from_window(mounted.window, cx);
    let tab_stop_count = DEFAULT_SOURCE_CHOICES.len()
        + 1
        + 2
        + THEME_CHOICES.len()
        + 1
        + 1
        + CENTRE_VIEW_CHOICES.len()
        + PLAYBACK_ACTIONS.len()
        + 1
        + 6
        + WAVEFORM_FUNCTION_CHOICES.len()
        + 1
        + BenchNumericField::ALL.len()
        + 2
        + 1;
    let mut seen = Vec::new();
    for index in 0..tab_stop_count {
        press_and_release_keys(&mut window_cx, "tab");
        let focused = window_cx
            .update(|window, cx| window.focused(cx))
            .unwrap_or_else(|| panic!("no focused control after tab {}", index + 1));
        assert!(
            !seen.contains(&focused),
            "tab order repeated a control before visiting all {tab_stop_count} controls"
        );
        seen.push(focused);
    }
    assert_eq!(seen.len(), tab_stop_count);
}

#[gpui::test]
fn settings_actions_activate_from_enter_in_visual_order(cx: &mut TestAppContext) {
    let mounted = mount_settings(cx, Settings::default(), 640.0, 480.0, 16.0);
    let mut window_cx = gpui::VisualTestContext::from_window(mounted.window, cx);
    let expected_path = mounted
        .shared
        .lock()
        .expect("settings source test operation")
        .output_dir
        .display()
        .to_string();
    for _ in 0..(DEFAULT_SOURCE_CHOICES.len() + 1 + 2) {
        press_and_release_keys(&mut window_cx, "tab");
    }
    press_and_release_keys(&mut window_cx, "enter");
    window_cx.run_until_parked();
    let copied = window_cx.update(|_, cx| cx.read_from_clipboard());
    assert_eq!(copied.and_then(|item| item.text()), Some(expected_path));
}

#[gpui::test]
fn settings_checkbox_activates_from_enter(cx: &mut TestAppContext) {
    let mounted = mount_settings(cx, Settings::default(), 640.0, 1200.0, 16.0);
    let mut window_cx = gpui::VisualTestContext::from_window(mounted.window, cx);
    let tab_stop_count = DEFAULT_SOURCE_CHOICES.len() + 1 + THEME_CHOICES.len() + 1 + 3;
    for _ in 0..tab_stop_count {
        press_and_release_keys(&mut window_cx, "tab");
    }
    press_and_release_keys(&mut window_cx, "enter");
    window_cx.run_until_parked();
    assert!(
        !mounted
            .shared
            .lock()
            .expect("settings source test operation")
            .fit_to_window
    );
    let loaded = Settings::load_outcome_from(&mounted.path)
        .expect("settings source test operation")
        .expect("settings source test operation");
    assert!(!loaded.fit_to_window);
    press_and_release_keys(&mut window_cx, "space");
    window_cx.run_until_parked();
    assert!(
        mounted
            .shared
            .lock()
            .expect("settings source test operation")
            .fit_to_window
    );
    let loaded = Settings::load_outcome_from(&mounted.path)
        .expect("settings source test operation")
        .expect("settings source test operation");
    assert!(loaded.fit_to_window);
}

#[gpui::test]
fn shortcut_editor_captures_a_key_and_persists_it(cx: &mut TestAppContext) {
    let mounted = mount_settings(cx, Settings::default(), 640.0, 2200.0, 16.0);
    let mut window_cx = gpui::VisualTestContext::from_window(mounted.window, cx);
    let bounds = window_cx
        .debug_bounds("settings-shortcut-toggle_playback")
        .expect("rendered shortcut editor");
    window_cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    window_cx.run_until_parked();
    window_cx.simulate_keystrokes("shift-space");
    window_cx.run_until_parked();
    assert_eq!(
        mounted
            .shared
            .lock()
            .expect("settings source test operation")
            .playback_shortcuts
            .bindings(PlaybackAction::TogglePlayback),
        ["shift-space".to_owned()]
    );
    let loaded = Settings::load_outcome_from(&mounted.path)
        .expect("settings source test operation")
        .expect("settings source test operation");
    assert_eq!(
        loaded
            .playback_shortcuts
            .bindings(PlaybackAction::TogglePlayback),
        ["shift-space".to_owned()]
    );
}

#[gpui::test]
fn theme_choices_persist_and_update_the_mounted_appearance(cx: &mut TestAppContext) {
    let mounted = mount_settings(cx, Settings::default(), 640.0, 1200.0, 16.0);
    let mut window_cx = gpui::VisualTestContext::from_window(mounted.window, cx);
    let bounds = window_cx
        .debug_bounds("theme-light")
        .expect("rendered theme control");
    window_cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    window_cx.run_until_parked();
    assert_eq!(
        mounted
            .shared
            .lock()
            .expect("settings source test operation")
            .theme,
        ThemeMode::Light
    );
    let loaded = Settings::load_outcome_from(&mounted.path)
        .expect("settings source test operation")
        .expect("settings source test operation");
    assert_eq!(loaded.theme, ThemeMode::Light);
}

#[gpui::test]
fn accumulation_pop_up_persists_the_selected_preset(cx: &mut TestAppContext) {
    let mounted = mount_settings(cx, Settings::default(), 640.0, 2200.0, 16.0);
    let mut window_cx = gpui::VisualTestContext::from_window(mounted.window, cx);
    let menu = window_cx
        .debug_bounds("accumulation-menu")
        .expect("rendered accumulation pop-up button");
    window_cx.simulate_click(menu.center(), gpui::Modifiers::default());
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));
    let item = window_cx
        .debug_bounds("accum-100")
        .expect("rendered accumulation pop-up item");
    window_cx.simulate_click(item.center(), gpui::Modifiers::default());
    window_cx.run_until_parked();
    assert_eq!(
        mounted
            .shared
            .lock()
            .expect("settings source test operation")
            .accumulation_ms,
        100
    );
    let loaded = Settings::load_outcome_from(&mounted.path)
        .expect("settings source test operation")
        .expect("settings source test operation");
    assert_eq!(loaded.accumulation_ms, 100);
}

#[gpui::test]
fn default_centre_view_choices_persist(cx: &mut TestAppContext) {
    let mounted = mount_settings(cx, Settings::default(), 640.0, 1200.0, 16.0);
    let mut window_cx = gpui::VisualTestContext::from_window(mounted.window, cx);
    for (selector, expected) in [
        ("default-centre-view-needle", CentreView::Needle),
        ("default-centre-view-piezo", CentreView::Piezo),
        ("default-centre-view-split", CentreView::Split),
        ("default-centre-view-events", CentreView::Events),
    ] {
        let bounds = window_cx
            .debug_bounds(selector)
            .expect("rendered default centre view control");
        window_cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        window_cx.run_until_parked();
        assert_eq!(
            mounted
                .shared
                .lock()
                .expect("settings source test operation")
                .default_centre_view,
            expected
        );
        let loaded = Settings::load_outcome_from(&mounted.path)
            .expect("settings source test operation")
            .expect("settings source test operation");
        assert_eq!(loaded.default_centre_view, expected);
    }
}

#[gpui::test]
fn settings_controls_stay_inside_the_minimum_window_width(cx: &mut TestAppContext) {
    let mounted = mount_settings(
        cx,
        Settings::default(),
        crate::ui_design::SETTINGS_MIN_WIDTH,
        4200.0,
        16.0,
    );
    let mut window_cx = gpui::VisualTestContext::from_window(mounted.window, cx);
    let mut selectors = vec![
        "settings-group-startup".to_owned(),
        "settings-group-recordings".to_owned(),
        "settings-group-preview".to_owned(),
        "settings-group-playback".to_owned(),
        "settings-group-bench".to_owned(),
        "settings-group-developer".to_owned(),
        "settings-shortcuts-grid".to_owned(),
        "settings-default-source-group".to_owned(),
        "settings-theme-group".to_owned(),
        "settings-centre-view-group".to_owned(),
        "window-size-menu".to_owned(),
        "accumulation-menu".to_owned(),
        "fit-toggle".to_owned(),
        "auto-setup-bench-toggle".to_owned(),
        "auto-setup-camera-toggle".to_owned(),
        "auto-setup-calibration-toggle".to_owned(),
        "auto-setup-wavegen-toggle".to_owned(),
        "auto-setup-scope-toggle".to_owned(),
        "darken-bench-displays-toggle".to_owned(),
        "bench-wavegen-function-group".to_owned(),
        "bench-wavegen-sync-toggle".to_owned(),
        "settings-apply-bench-preset".to_owned(),
        "settings-reset-bench-preset".to_owned(),
        "developer-mode-toggle".to_owned(),
        "settings-folder".to_owned(),
        "settings-copy-destination".to_owned(),
        "settings-reset-shortcuts".to_owned(),
    ];
    selectors.extend(
        WAVEFORM_FUNCTION_CHOICES
            .into_iter()
            .map(|(_, id)| id.to_owned()),
    );
    selectors.extend(
        BenchNumericField::ALL
            .into_iter()
            .map(|field| field.id().to_owned()),
    );
    selectors.extend(
        PLAYBACK_ACTIONS
            .iter()
            .map(|action| format!("settings-shortcut-row-{}", action.config_key())),
    );
    selectors.extend(
        PLAYBACK_ACTIONS
            .iter()
            .map(|action| format!("settings-shortcut-{}", action.config_key())),
    );
    for selector in selectors {
        let selector: &'static str = Box::leak(selector.into_boxed_str());
        let bounds = window_cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("rendered settings control {selector} at minimum width"));
        let right = f32::from(bounds.origin.x) + f32::from(bounds.size.width);
        assert!(
            f32::from(bounds.origin.x) >= 0.0 && right <= crate::ui_design::SETTINGS_MIN_WIDTH,
            "settings control {selector} escapes the minimum window width: {bounds:?}"
        );
    }
}

#[gpui::test]
fn off_preset_accumulation_shows_inline_validation_in_the_preview_group(cx: &mut TestAppContext) {
    let mounted = mount_settings(
        cx,
        Settings {
            accumulation_ms: 80,
            ..Default::default()
        },
        640.0,
        480.0,
        16.0,
    );
    let mut window_cx = gpui::VisualTestContext::from_window(mounted.window, cx);
    let _notice = window_cx
        .debug_bounds("settings-accumulation-notice")
        .expect("inline accumulation validation");
    let default_mounted = mount_settings(cx, Settings::default(), 640.0, 480.0, 16.0);
    let mut default_cx = gpui::VisualTestContext::from_window(default_mounted.window, cx);
    assert!(
        default_cx
            .debug_bounds("settings-accumulation-notice")
            .is_none()
    );
}

#[gpui::test]
fn bench_auto_setup_and_sync_toggles_persist(cx: &mut TestAppContext) {
    let mounted = mount_settings(cx, Settings::default(), 640.0, 4200.0, 16.0);
    let mut window_cx = gpui::VisualTestContext::from_window(mounted.window, cx);
    assert!(
        !mounted
            .shared
            .lock()
            .expect("settings source test operation")
            .auto_setup_bench()
    );
    assert!(
        mounted
            .shared
            .lock()
            .expect("settings source test operation")
            .auto_setup_camera_connect()
    );
    assert!(
        !mounted
            .shared
            .lock()
            .expect("settings source test operation")
            .auto_setup_hot_pixel_calibration()
    );
    assert!(
        mounted
            .shared
            .lock()
            .expect("settings source test operation")
            .auto_setup_wavegen()
    );
    assert!(
        mounted
            .shared
            .lock()
            .expect("settings source test operation")
            .auto_setup_scope()
    );
    assert!(
        mounted
            .shared
            .lock()
            .expect("settings source test operation")
            .bench_preset()
            .wavegen
            .sync
    );

    for selector in [
        "auto-setup-bench-toggle",
        "auto-setup-camera-toggle",
        "auto-setup-calibration-toggle",
        "auto-setup-wavegen-toggle",
        "auto-setup-scope-toggle",
        "bench-wavegen-sync-toggle",
    ] {
        let bounds = window_cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("rendered bench toggle {selector}"));
        window_cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        window_cx.run_until_parked();
        window_cx.update(|window, app| window.draw(app).clear(app));
    }

    let in_memory = mounted
        .shared
        .lock()
        .expect("settings source test operation")
        .clone();
    assert!(in_memory.auto_setup_bench());
    assert!(!in_memory.auto_setup_camera_connect());
    assert!(in_memory.auto_setup_hot_pixel_calibration());
    assert!(!in_memory.auto_setup_wavegen());
    assert!(!in_memory.auto_setup_scope());
    assert!(!in_memory.bench_preset().wavegen.sync);
    assert_eq!(
        in_memory.active_bench_targets(),
        BenchInstrumentTargets::None
    );

    let loaded = Settings::load_outcome_from(&mounted.path)
        .expect("settings source test operation")
        .expect("settings source test operation");
    assert_eq!(loaded, in_memory);

    let scope_bounds = window_cx
        .debug_bounds("auto-setup-scope-toggle")
        .expect("rendered scope toggle");
    window_cx.simulate_click(scope_bounds.center(), gpui::Modifiers::default());
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert_eq!(
        mounted
            .shared
            .lock()
            .expect("settings source test operation")
            .active_bench_targets(),
        BenchInstrumentTargets::ScopeOnly
    );
}

#[gpui::test]
fn bench_waveform_switches_persist_and_toggle_input_read_only(cx: &mut TestAppContext) {
    let mounted = mount_settings(cx, Settings::default(), 640.0, 4200.0, 16.0);
    let mut window_cx = gpui::VisualTestContext::from_window(mounted.window, cx);

    let noise_bounds = window_cx
        .debug_bounds("bench-wavegen-fn-noise")
        .expect("rendered noise waveform button");
    window_cx.simulate_click(noise_bounds.center(), gpui::Modifiers::default());
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert_eq!(
        mounted
            .shared
            .lock()
            .expect("settings source test operation")
            .bench_preset()
            .wavegen
            .waveform,
        WaveformFunction::Noise
    );
    let loaded = Settings::load_outcome_from(&mounted.path)
        .expect("settings source test operation")
        .expect("settings source test operation");
    assert_eq!(
        loaded.bench_preset().wavegen.waveform,
        WaveformFunction::Noise
    );

    let phase_bounds = window_cx
        .debug_bounds("bench-wavegen-phase-input")
        .expect("rendered phase input");
    window_cx.simulate_click(phase_bounds.center(), gpui::Modifiers::default());
    window_cx.simulate_keystrokes("backspace");
    window_cx.update(|window, app| window.draw(app).clear(app));
    let phase_after_noise_edit = mounted.settings.read_with(&window_cx, |view, app| {
        view.bench_input(BenchNumericField::PhaseDeg)
            .read(app)
            .text()
            .to_owned()
    });
    assert_eq!(phase_after_noise_edit, "0");

    let dc_bounds = window_cx
        .debug_bounds("bench-wavegen-fn-dc")
        .expect("rendered dc waveform button");
    window_cx.simulate_click(dc_bounds.center(), gpui::Modifiers::default());
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert_eq!(
        mounted
            .shared
            .lock()
            .expect("settings source test operation")
            .bench_preset()
            .wavegen
            .waveform,
        WaveformFunction::Dc
    );

    let freq_bounds = window_cx
        .debug_bounds("bench-wavegen-frequency-input")
        .expect("rendered frequency input");
    window_cx.simulate_click(freq_bounds.center(), gpui::Modifiers::default());
    window_cx.simulate_keystrokes("backspace");
    window_cx.update(|window, app| window.draw(app).clear(app));
    let freq_after_dc_edit = mounted.settings.read_with(&window_cx, |view, app| {
        view.bench_input(BenchNumericField::FrequencyHz)
            .read(app)
            .text()
            .to_owned()
    });
    assert_eq!(freq_after_dc_edit, "0.5");

    let square_bounds = window_cx
        .debug_bounds("bench-wavegen-fn-square")
        .expect("rendered square waveform button");
    window_cx.simulate_click(square_bounds.center(), gpui::Modifiers::default());
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert_eq!(
        mounted
            .shared
            .lock()
            .expect("settings source test operation")
            .bench_preset()
            .wavegen
            .waveform,
        WaveformFunction::Square
    );
    let loaded = Settings::load_outcome_from(&mounted.path)
        .expect("settings source test operation")
        .expect("settings source test operation");
    assert_eq!(
        loaded.bench_preset().wavegen.waveform,
        WaveformFunction::Square
    );
}

#[gpui::test]
fn bench_numeric_preset_edits_apply_reject_invalid_and_reset_to_default(cx: &mut TestAppContext) {
    let mounted = mount_settings(cx, Settings::default(), 640.0, 4200.0, 16.0);
    let mut window_cx = gpui::VisualTestContext::from_window(mounted.window, cx);

    mounted.settings.update(&mut window_cx, |view, cx| {
        view.bench_input(BenchNumericField::FrequencyHz)
            .update(cx, |input, cx| input.set_text("1.25", cx));
        view.bench_input(BenchNumericField::AmplitudeVpp)
            .update(cx, |input, cx| input.set_text("1.5", cx));
        view.bench_input(BenchNumericField::OffsetV)
            .update(cx, |input, cx| input.set_text("0.4", cx));
        view.bench_input(BenchNumericField::PhaseDeg)
            .update(cx, |input, cx| input.set_text("30", cx));
        view.bench_input(BenchNumericField::Ch4ScaleVPerDiv)
            .update(cx, |input, cx| input.set_text("0.5", cx));
        view.bench_input(BenchNumericField::TimebaseScaleSPerDiv)
            .update(cx, |input, cx| input.set_text("0.2", cx));
    });
    window_cx.update(|window, app| window.draw(app).clear(app));

    let apply_bounds = window_cx
        .debug_bounds("settings-apply-bench-preset")
        .expect("rendered apply bench preset button");
    window_cx.simulate_click(apply_bounds.center(), gpui::Modifiers::default());
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));

    let expected = BenchPreset {
        wavegen: WavegenPreset {
            waveform: WaveformFunction::Sine,
            frequency_hz: 1.25,
            amplitude_vpp: 1.5,
            offset_v: 0.4,
            phase_deg: 30.0,
            sync: true,
        },
        scope: ScopePreset {
            ch4_scale_v_per_div: 0.5,
            timebase_scale_s_per_div: 0.2,
        },
    };
    assert_eq!(
        mounted
            .shared
            .lock()
            .expect("settings source test operation")
            .bench_preset(),
        expected
    );
    let loaded = Settings::load_outcome_from(&mounted.path)
        .expect("settings source test operation")
        .expect("settings source test operation");
    assert_eq!(loaded.bench_preset(), expected);

    mounted.settings.update(&mut window_cx, |view, cx| {
        view.bench_input(BenchNumericField::FrequencyHz)
            .update(cx, |input, cx| input.set_text("bad", cx));
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    let apply_bounds = window_cx
        .debug_bounds("settings-apply-bench-preset")
        .expect("rendered apply bench preset button");
    window_cx.simulate_click(apply_bounds.center(), gpui::Modifiers::default());
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));

    assert!(mounted.settings.read_with(&window_cx, |view, app| {
        view.bench_input(BenchNumericField::FrequencyHz)
            .read(app)
            .has_error()
    }));
    assert!(
        window_cx
            .debug_bounds("settings-bench-preset-notice")
            .is_some()
    );
    assert_eq!(
        mounted
            .shared
            .lock()
            .expect("settings source test operation")
            .bench_preset(),
        expected
    );
    let loaded = Settings::load_outcome_from(&mounted.path)
        .expect("settings source test operation")
        .expect("settings source test operation");
    assert_eq!(loaded.bench_preset(), expected);

    mounted.settings.update(&mut window_cx, |view, cx| {
        view.bench_input(BenchNumericField::FrequencyHz)
            .update(cx, |input, cx| input.set_text("1.25", cx));
        view.bench_input(BenchNumericField::AmplitudeVpp)
            .update(cx, |input, cx| input.set_text("7", cx));
        view.bench_input(BenchNumericField::OffsetV)
            .update(cx, |input, cx| input.set_text("2", cx));
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    let apply_bounds = window_cx
        .debug_bounds("settings-apply-bench-preset")
        .expect("rendered apply bench preset button");
    window_cx.simulate_click(apply_bounds.center(), gpui::Modifiers::default());
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));

    let (amp_err, offset_err) = mounted.settings.read_with(&window_cx, |view, app| {
        (
            view.bench_input(BenchNumericField::AmplitudeVpp)
                .read(app)
                .has_error(),
            view.bench_input(BenchNumericField::OffsetV)
                .read(app)
                .has_error(),
        )
    });
    assert!(amp_err);
    assert!(offset_err);
    assert_eq!(
        mounted
            .shared
            .lock()
            .expect("settings source test operation")
            .bench_preset(),
        expected
    );

    let offset_bounds = window_cx
        .debug_bounds("bench-wavegen-offset-input")
        .expect("rendered offset input");
    window_cx.simulate_click(offset_bounds.center(), gpui::Modifiers::default());
    window_cx.simulate_keystrokes("escape");
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));
    let reverted_offset = mounted.settings.read_with(&window_cx, |view, app| {
        view.bench_input(BenchNumericField::OffsetV)
            .read(app)
            .text()
            .to_owned()
    });
    assert_eq!(reverted_offset, "0.4");

    let reset_bounds = window_cx
        .debug_bounds("settings-reset-bench-preset")
        .expect("rendered reset bench preset button");
    window_cx.simulate_click(reset_bounds.center(), gpui::Modifiers::default());
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));

    assert_eq!(
        mounted
            .shared
            .lock()
            .expect("settings source test operation")
            .bench_preset(),
        BenchPreset::default()
    );
    let loaded = Settings::load_outcome_from(&mounted.path)
        .expect("settings source test operation")
        .expect("settings source test operation");
    assert_eq!(loaded.bench_preset(), BenchPreset::default());
    let texts = mounted.settings.read_with(&window_cx, |view, app| {
        [
            view.bench_input(BenchNumericField::FrequencyHz)
                .read(app)
                .text()
                .to_owned(),
            view.bench_input(BenchNumericField::AmplitudeVpp)
                .read(app)
                .text()
                .to_owned(),
            view.bench_input(BenchNumericField::OffsetV)
                .read(app)
                .text()
                .to_owned(),
            view.bench_input(BenchNumericField::PhaseDeg)
                .read(app)
                .text()
                .to_owned(),
            view.bench_input(BenchNumericField::Ch4ScaleVPerDiv)
                .read(app)
                .text()
                .to_owned(),
            view.bench_input(BenchNumericField::TimebaseScaleSPerDiv)
                .read(app)
                .text()
                .to_owned(),
        ]
    });
    assert_eq!(texts, ["0.5", "0.36", "0.18", "0", "0.2", "0.5"]);
}

#[gpui::test]
fn bench_numeric_input_submit_applies_and_persists(cx: &mut TestAppContext) {
    let mounted = mount_settings(cx, Settings::default(), 640.0, 4200.0, 16.0);
    let mut window_cx = gpui::VisualTestContext::from_window(mounted.window, cx);
    let freq_bounds = window_cx
        .debug_bounds("bench-wavegen-frequency-input")
        .expect("rendered frequency input");
    window_cx.simulate_click(freq_bounds.center(), gpui::Modifiers::default());
    window_cx.update(|_, app| {
        app.write_to_clipboard(gpui::ClipboardItem::new_string("2.5".into()));
    });
    window_cx.simulate_keystrokes("cmd-a cmd-v enter");
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));

    assert_eq!(
        mounted
            .shared
            .lock()
            .expect("settings source test operation")
            .bench_preset()
            .wavegen
            .frequency_hz,
        2.5
    );
    let loaded = Settings::load_outcome_from(&mounted.path)
        .expect("settings source test operation")
        .expect("settings source test operation");
    assert_eq!(loaded.bench_preset().wavegen.frequency_hz, 2.5);
}

#[gpui::test]
fn switching_from_dc_to_sine_falls_back_invalid_frequency_and_rejects_headroom_overflow(
    cx: &mut TestAppContext,
) {
    let dc_zero_freq = Settings {
        bench_preset: BenchPreset {
            wavegen: WavegenPreset {
                waveform: WaveformFunction::Dc,
                frequency_hz: 0.0,
                amplitude_vpp: 0.0,
                offset_v: 0.18,
                phase_deg: 0.0,
                sync: true,
            },
            scope: ScopePreset::default(),
        },
        ..Default::default()
    };
    let mounted = mount_settings(cx, dc_zero_freq, 640.0, 4200.0, 16.0);
    let mut window_cx = gpui::VisualTestContext::from_window(mounted.window, cx);
    let sine_bounds = window_cx
        .debug_bounds("bench-wavegen-fn-sine")
        .expect("rendered sine waveform button");
    window_cx.simulate_click(sine_bounds.center(), gpui::Modifiers::default());
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));
    let switched = mounted
        .shared
        .lock()
        .expect("settings source test operation")
        .bench_preset();
    assert_eq!(switched.wavegen.waveform, WaveformFunction::Sine);
    assert_eq!(switched.wavegen.frequency_hz, DEFAULT_WAVEGEN_FREQUENCY_HZ);
    assert_eq!(
        switched.wavegen.amplitude_vpp,
        DEFAULT_WAVEGEN_AMPLITUDE_VPP
    );

    let dc_high_offset = Settings {
        bench_preset: BenchPreset {
            wavegen: WavegenPreset {
                waveform: WaveformFunction::Dc,
                offset_v: 4.9,
                ..WavegenPreset::default()
            },
            scope: ScopePreset::default(),
        },
        ..Default::default()
    };
    assert!(dc_high_offset.validate().is_ok());
    let mounted_overflow = mount_settings(cx, dc_high_offset, 640.0, 4200.0, 16.0);
    let mut overflow_cx = gpui::VisualTestContext::from_window(mounted_overflow.window, cx);
    let sine_bounds = overflow_cx
        .debug_bounds("bench-wavegen-fn-sine")
        .expect("rendered sine waveform button");
    overflow_cx.simulate_click(sine_bounds.center(), gpui::Modifiers::default());
    overflow_cx.run_until_parked();
    overflow_cx.update(|window, app| window.draw(app).clear(app));
    assert_eq!(
        mounted_overflow
            .shared
            .lock()
            .expect("settings source test operation")
            .bench_preset()
            .wavegen
            .waveform,
        WaveformFunction::Dc
    );
    assert!(
        overflow_cx
            .debug_bounds("settings-bench-preset-notice")
            .is_some()
    );
}
