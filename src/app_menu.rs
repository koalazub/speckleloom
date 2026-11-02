//! Native GPUI menu definitions and action identifiers.
use gpui::{Menu, MenuItem, actions};

actions!(
    app_menu,
    [
        About,
        OpenSettings,
        OpenRecording,
        OpenRerun,
        OpenOutputFolder,
        StartCamera,
        StartSynthetic,
        StopAndSave,
        CloseWindow,
        CopyDiagnostics,
        ToggleEventView,
        TogglePreview,
        FitPreview,
        ToggleFullScreen,
        QuitApp,
        HideApp,
        HideOthers,
        ShowAll,
    ]
);

pub fn menus(
    capture_active: bool,
    _camera_available: bool,
    preview_paused: bool,
    full_screen: bool,
) -> Vec<Menu> {
    vec![
        Menu::new("Prophesee Capture").items([
            MenuItem::action("About Prophesee Capture", About),
            MenuItem::action("Settings…", OpenSettings),
            MenuItem::separator(),
            MenuItem::action("Hide Prophesee Capture", HideApp),
            MenuItem::action("Hide Others", HideOthers),
            MenuItem::action("Show All", ShowAll),
            MenuItem::separator(),
            MenuItem::action("Quit Prophesee Capture", QuitApp),
        ]),
        Menu::new("File").items([
            MenuItem::action("Open Event Recording…", OpenRecording).disabled(capture_active),
            MenuItem::action("Open in Rerun", OpenRerun).disabled(!capture_active),
            MenuItem::action("Open Output Folder", OpenOutputFolder),
            MenuItem::separator(),
            MenuItem::action("Start Camera Preview", StartCamera).disabled(capture_active),
            MenuItem::action("Start Synthetic Fixture", StartSynthetic).disabled(capture_active),
            MenuItem::action("Stop Preview", StopAndSave).disabled(!capture_active),
            MenuItem::separator(),
            MenuItem::action("Close Window", CloseWindow),
        ]),
        Menu::new("Edit").items([MenuItem::action(
            "Copy Session Diagnostics",
            CopyDiagnostics,
        )]),
        Menu::new("View").items([
            MenuItem::action("Event View", ToggleEventView),
            MenuItem::action(
                if preview_paused {
                    "Resume Preview"
                } else {
                    "Pause Preview"
                },
                TogglePreview,
            ),
            MenuItem::action("Fit Preview", FitPreview),
            MenuItem::action(
                if full_screen {
                    "Exit Full Screen"
                } else {
                    "Enter Full Screen"
                },
                ToggleFullScreen,
            ),
        ]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menus_track_capture_camera_preview_and_full_screen_state() {
        let unavailable = menus(false, false, false, false);
        assert_eq!(unavailable.len(), 4);
        assert!(unavailable[1].items.iter().any(|item| matches!(item, MenuItem::Action { name, disabled, .. } if name.as_ref() == "Start Camera Preview" && !*disabled)));
        let active = menus(true, true, true, true);
        assert!(active[1].items.iter().any(|item| matches!(item, MenuItem::Action { name, disabled, .. } if name.as_ref() == "Stop Preview" && !*disabled)));
        assert!(active[3].items.iter().any(|item| matches!(item, MenuItem::Action { name, .. } if name.as_ref() == "Resume Preview")));
        assert!(active[3].items.iter().any(|item| matches!(item, MenuItem::Action { name, .. } if name.as_ref() == "Exit Full Screen")));
    }
}
