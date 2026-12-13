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
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("older.conf");
    fs::write(
        &path,
        "output_dir=/captures\naccumulation_ms=80\nfit_to_window=false\n",
    )
    .unwrap();
    let value = Settings::load_outcome_from(&path).unwrap().unwrap();
    assert_eq!(value.default_source, DefaultSource::Camera);
    assert_eq!(value.accumulation_ms, 80);
    assert!(!value.fit_to_window);
    assert_eq!(value.output_dir, PathBuf::from("/captures"));
}

#[::core::prelude::v1::test]
fn invalid_default_source_cannot_be_overwritten_without_explicit_recovery() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("invalid.conf");
    let original =
        b"output_dir=/captures\naccumulation_ms=50\nfit_to_window=true\ndefault_source=synthetic\n";
    fs::write(&path, original).unwrap();
    assert!(matches!(
        Settings::load_outcome_from(&path),
        Err(SettingsLoadError::Malformed { line: 4, .. })
    ));
    assert!(Settings::default().save_to(&path).is_err());
    assert_eq!(fs::read(&path).unwrap(), original);
    let backup = Settings::default().recover_to(&path).unwrap();
    assert_eq!(fs::read(backup).unwrap(), original);
    assert_eq!(
        Settings::load_outcome_from(&path).unwrap(),
        Some(Settings::default())
    );
}

fn press_and_release_keys(window_cx: &mut gpui::VisualTestContext, keys: &'static str) {
    for key in keys.split_whitespace() {
        let keystroke = gpui::Keystroke::parse(key).unwrap();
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
    let directory = tempfile::tempdir().unwrap();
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
    assert_eq!(shared.lock().unwrap().default_source, DefaultSource::Replay);
    let loaded = Settings::load_outcome_from(&path).unwrap().unwrap();
    assert_eq!(loaded.default_source, DefaultSource::Replay);
}

#[gpui::test]
fn window_size_choices_persist_without_touching_other_preferences(cx: &mut TestAppContext) {
    let mounted = mount_settings(cx, Settings::default(), 640.0, 1400.0, 16.0);
    let shared = mounted.shared.clone();
    let path = mounted.path.clone();
    let initial = shared.lock().unwrap().clone();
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
        let loaded = Settings::load_outcome_from(&path).unwrap().unwrap();
        assert_eq!(shared.lock().unwrap().window_size, expected);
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
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("preferences.conf");
    let shared = Arc::new(Mutex::new(Settings::default()));
    let initial = shared.lock().unwrap().clone();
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
        let loaded = Settings::load_outcome_from(&path).unwrap().unwrap();
        assert_eq!(shared.lock().unwrap().default_source, expected);
        assert_eq!(loaded.default_source, expected);
        assert_eq!(loaded.output_dir, initial.output_dir);
        assert_eq!(loaded.accumulation_ms, initial.accumulation_ms);
        assert_eq!(loaded.fit_to_window, initial.fit_to_window);
    }
}

struct MountedSettings {
    shared: Arc<Mutex<Settings>>,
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
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("preferences.conf");
    let shared = Arc::new(Mutex::new(value));
    let window_shared = shared.clone();
    let window_path = path.clone();
    let (_, window_cx) = cx.add_window_view(move |window, cx| {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let settings = cx
            .new(|cx| SettingsWindow::new_with_path(window_shared, None, window_path, window, cx));
        Host { settings, focus }
    });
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
        + THEME_CHOICES.len()
        + 1
        + CENTRE_VIEW_CHOICES.len()
        + PLAYBACK_ACTIONS.len()
        + 4;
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
        .unwrap()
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
    assert!(!mounted.shared.lock().unwrap().fit_to_window);
    let loaded = Settings::load_outcome_from(&mounted.path).unwrap().unwrap();
    assert!(!loaded.fit_to_window);
    press_and_release_keys(&mut window_cx, "space");
    window_cx.run_until_parked();
    assert!(mounted.shared.lock().unwrap().fit_to_window);
    let loaded = Settings::load_outcome_from(&mounted.path).unwrap().unwrap();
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
            .unwrap()
            .playback_shortcuts
            .bindings(PlaybackAction::TogglePlayback),
        ["shift-space".to_owned()]
    );
    let loaded = Settings::load_outcome_from(&mounted.path).unwrap().unwrap();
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
    assert_eq!(mounted.shared.lock().unwrap().theme, ThemeMode::Light);
    let loaded = Settings::load_outcome_from(&mounted.path).unwrap().unwrap();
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
    assert_eq!(mounted.shared.lock().unwrap().accumulation_ms, 100);
    let loaded = Settings::load_outcome_from(&mounted.path).unwrap().unwrap();
    assert_eq!(loaded.accumulation_ms, 100);
}

#[gpui::test]
fn default_centre_view_choices_persist(cx: &mut TestAppContext) {
    let mounted = mount_settings(cx, Settings::default(), 640.0, 1200.0, 16.0);
    let mut window_cx = gpui::VisualTestContext::from_window(mounted.window, cx);
    for (selector, expected) in [
        ("default-centre-view-piezo", CentreView::Piezo),
        ("default-centre-view-split", CentreView::Split),
        ("default-centre-view-events", CentreView::Events),
    ] {
        let bounds = window_cx
            .debug_bounds(selector)
            .expect("rendered default centre view control");
        window_cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        window_cx.run_until_parked();
        assert_eq!(mounted.shared.lock().unwrap().default_centre_view, expected);
        let loaded = Settings::load_outcome_from(&mounted.path).unwrap().unwrap();
        assert_eq!(loaded.default_centre_view, expected);
    }
}

#[gpui::test]
fn settings_controls_stay_inside_the_minimum_window_width(cx: &mut TestAppContext) {
    let mounted = mount_settings(
        cx,
        Settings::default(),
        crate::ui_design::SETTINGS_MIN_WIDTH,
        2200.0,
        16.0,
    );
    let mut window_cx = gpui::VisualTestContext::from_window(mounted.window, cx);
    let mut selectors = vec![
        "settings-group-startup".to_owned(),
        "settings-group-recordings".to_owned(),
        "settings-group-preview".to_owned(),
        "settings-group-playback".to_owned(),
        "settings-group-developer".to_owned(),
        "settings-shortcuts-grid".to_owned(),
        "settings-default-source-group".to_owned(),
        "settings-theme-group".to_owned(),
        "settings-centre-view-group".to_owned(),
        "window-size-menu".to_owned(),
        "accumulation-menu".to_owned(),
        "fit-toggle".to_owned(),
        "developer-mode-toggle".to_owned(),
        "settings-folder".to_owned(),
        "settings-copy-destination".to_owned(),
        "settings-reset-shortcuts".to_owned(),
    ];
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
