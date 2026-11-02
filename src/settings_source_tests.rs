use super::*;
use ::core::prelude::v1::test;
use gpui::{AppContext, Entity, IntoElement, Render, TestAppContext};

struct Host {
    settings: Entity<SettingsWindow>,
    focus: gpui::FocusHandle,
}
impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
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
