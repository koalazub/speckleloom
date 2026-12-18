use super::{SettingsShell, settings, settings_window_size, ui_design};
use ::core::prelude::v1::test;
use gpui::{AppContext, TestAppContext, px, size};
use std::sync::{Arc, Mutex};

#[test]
fn settings_window_size_follows_the_visible_frame_and_stays_bounded() {
    let (small_width, small_height) = settings_window_size(640.0, 480.0);
    assert_eq!(small_width, ui_design::SETTINGS_MIN_WIDTH);
    assert_eq!(
        small_height,
        480.0 * ui_design::SETTINGS_PREFERRED_HEIGHT_RATIO
    );
    assert!(small_width <= 640.0);
    assert!(small_height <= 480.0);
    assert_eq!(
        settings_window_size(0.0, f32::NAN),
        (
            ui_design::SETTINGS_MIN_WIDTH,
            ui_design::SETTINGS_MIN_HEIGHT
        )
    );

    let (large_width, large_height) = settings_window_size(3000.0, 2000.0);
    assert_eq!(large_width, ui_design::SETTINGS_MAX_WIDTH);
    assert_eq!(large_height, ui_design::SETTINGS_MAX_HEIGHT);
    assert!(large_width < 3000.0 * 0.3);
    assert!(large_height < 2000.0 * 0.5);
}

#[gpui::test]
async fn settings_shell_closes_itself_on_close_window_action(cx: &mut TestAppContext) {
    cx.update(|app| app.bind_keys(crate::app_menu::key_bindings()));
    let shared = Arc::new(Mutex::new(settings::Settings::default()));
    let directory = tempfile::tempdir().expect("temporary directory");
    let path = directory.path().join("settings.conf");
    let (_shell, window_cx) = cx.add_window_view(move |window, view_cx| {
        let settings = view_cx
            .new(|cx| settings::SettingsWindow::new_with_path(shared, None, path, window, cx));
        SettingsShell {
            settings,
            _bounds_subscription: None,
        }
    });
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("settings window");
    window_cx.simulate_window_resize(handle, size(px(520.), px(580.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.dispatch_action(crate::app_menu::CloseWindow);
    cx.run_until_parked();
    assert!(
        cx.windows().is_empty(),
        "Command-W must close the focused settings window"
    );
}

#[gpui::test]
async fn mounted_settings_shell_leaves_the_root_as_the_only_padded_surface(
    cx: &mut TestAppContext,
) {
    let shared = Arc::new(Mutex::new(settings::Settings::default()));
    let directory = tempfile::tempdir().expect("temporary directory");
    let path = directory.path().join("settings.conf");
    let (_shell, window_cx) = cx.add_window_view(move |window, view_cx| {
        let settings = view_cx
            .new(|cx| settings::SettingsWindow::new_with_path(shared, None, path, window, cx));
        SettingsShell {
            settings,
            _bounds_subscription: None,
        }
    });
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("settings window");
    window_cx.simulate_window_resize(handle, size(px(520.), px(580.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    let shell = window_cx
        .debug_bounds("settings-shell")
        .expect("settings shell bounds");
    let root = window_cx
        .debug_bounds("settings-root")
        .expect("settings root bounds");
    assert!((f32::from(shell.origin.x) - f32::from(root.origin.x)).abs() < 1.0);
    assert!((f32::from(shell.origin.y) - f32::from(root.origin.y)).abs() < 1.0);
    assert!((f32::from(shell.size.width) - f32::from(root.size.width)).abs() < 1.0);
    assert!((f32::from(shell.size.height) - f32::from(root.size.height)).abs() < 1.0);
}
