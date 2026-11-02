use crate::capture_protocol::Source;
use crate::process_supervisor::{Phase, Snapshot};
use crate::ui_design::ShellActions;
use gpui::{KeyBinding, Menu, MenuItem, OsAction, SystemMenuType, actions};

actions!(
    app_menu,
    [
        About,
        OpenSettings,
        OpenRecording,
        OpenRecordingContext,
        InspectRecordingProvenance,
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
        ZoomInPreview,
        ZoomOutPreview,
        ToggleFullScreen,
        MinimizeWindow,
        ZoomWindow,
        BringAllToFront,
        EditUndo,
        EditRedo,
        EditCut,
        EditCopy,
        EditPaste,
        EditSelectAll,
        QuitApp,
        HideApp,
        HideOthers,
        ShowAll,
    ]
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewVisibility {
    Visible,
    Hidden,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewToggle {
    Unavailable,
    Pause,
    Resume,
}

impl PreviewToggle {
    fn label(self) -> &'static str {
        match self {
            Self::Resume => "Resume Preview",
            Self::Unavailable | Self::Pause => "Pause Preview",
        }
    }

    fn available(self) -> bool {
        !matches!(self, Self::Unavailable)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowMode {
    Windowed,
    FullScreen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RerunAvailability {
    Available,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MenuViewState {
    pub rerun: RerunAvailability,
    pub preview_visibility: PreviewVisibility,
    pub preview_toggle: PreviewToggle,
    pub window_mode: WindowMode,
}

impl Default for MenuViewState {
    fn default() -> Self {
        Self {
            rerun: RerunAvailability::Unavailable,
            preview_visibility: PreviewVisibility::Visible,
            preview_toggle: PreviewToggle::Unavailable,
            window_mode: WindowMode::Windowed,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuState {
    shell: ShellActions,
    rerun: RerunAvailability,
    preview_visibility: PreviewVisibility,
    preview_toggle: PreviewToggle,
    window_mode: WindowMode,
}

impl Default for MenuState {
    fn default() -> Self {
        let phase = Phase::Idle;
        Self {
            shell: ShellActions::new(Source::Camera, &phase, false, false, false, false),
            rerun: RerunAvailability::Unavailable,
            preview_visibility: PreviewVisibility::Visible,
            preview_toggle: PreviewToggle::Unavailable,
            window_mode: WindowMode::Windowed,
        }
    }
}

impl MenuState {
    pub fn new(snapshot: &Snapshot, shell: ShellActions, view: MenuViewState) -> Self {
        let rerun = if matches!(snapshot.phase, Phase::Running)
            && snapshot.source == Some(Source::Camera)
            && view.rerun == RerunAvailability::Available
        {
            RerunAvailability::Available
        } else {
            RerunAvailability::Unavailable
        };
        Self {
            shell,
            rerun,
            preview_visibility: view.preview_visibility,
            preview_toggle: view.preview_toggle,
            window_mode: view.window_mode,
        }
    }

    fn open_recording_enabled(&self) -> bool {
        self.shell.open_recording.is_enabled()
    }

    fn rerun_enabled(&self) -> bool {
        self.rerun == RerunAvailability::Available
    }

    fn preview_visible(&self) -> bool {
        self.preview_visibility == PreviewVisibility::Visible
    }

    fn preview_toggle_label(&self) -> &'static str {
        self.preview_toggle.label()
    }

    fn preview_toggle_enabled(&self) -> bool {
        self.preview_toggle.available()
    }

    fn preview_transform_enabled(&self) -> bool {
        self.preview_visible() && self.shell.focus.is_visible()
    }

    fn full_screen_label(&self) -> &'static str {
        match self.window_mode {
            WindowMode::FullScreen => "Exit Full Screen",
            WindowMode::Windowed => "Enter Full Screen",
        }
    }
}

pub fn menus(state: &MenuState) -> Vec<Menu> {
    vec![
        Menu::new("Prophesee Capture").items([
            MenuItem::action("About Prophesee Capture", About),
            MenuItem::separator(),
            MenuItem::action("Settings…", OpenSettings),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Hide Prophesee Capture", HideApp),
            MenuItem::action("Hide Others", HideOthers),
            MenuItem::action("Show All", ShowAll),
            MenuItem::separator(),
            MenuItem::action("Quit Prophesee Capture", QuitApp),
        ]),
        Menu::new("File").items([
            MenuItem::action("Open Recording…", OpenRecording)
                .disabled(!state.open_recording_enabled()),
            MenuItem::action("Open Live Preview in Rerun", OpenRerun)
                .disabled(!state.rerun_enabled()),
            MenuItem::action("Open Recordings Folder", OpenOutputFolder),
            MenuItem::action("Recording Context…", OpenRecordingContext),
            MenuItem::action("Inspect Recording File…", InspectRecordingProvenance),
            MenuItem::separator(),
            MenuItem::action("Close", CloseWindow),
        ]),
        Menu::new("Edit").items([
            MenuItem::os_action("Undo", EditUndo, OsAction::Undo).disabled(true),
            MenuItem::os_action("Redo", EditRedo, OsAction::Redo).disabled(true),
            MenuItem::separator(),
            MenuItem::os_action("Cut", EditCut, OsAction::Cut),
            MenuItem::os_action("Copy", EditCopy, OsAction::Copy),
            MenuItem::os_action("Paste", EditPaste, OsAction::Paste),
            MenuItem::os_action("Select All", EditSelectAll, OsAction::SelectAll),
            MenuItem::separator(),
            MenuItem::action("Copy Diagnostics", CopyDiagnostics),
        ]),
        Menu::new("View").items([
            MenuItem::action("Show Preview", ToggleEventView).checked(state.preview_visible()),
            MenuItem::action(state.preview_toggle_label(), TogglePreview)
                .disabled(!state.preview_toggle_enabled()),
            MenuItem::separator(),
            MenuItem::action("Fit to Window", FitPreview)
                .disabled(!state.preview_transform_enabled()),
            MenuItem::action("Zoom In", ZoomInPreview).disabled(!state.preview_transform_enabled()),
            MenuItem::action("Zoom Out", ZoomOutPreview)
                .disabled(!state.preview_transform_enabled()),
            MenuItem::separator(),
            MenuItem::action(state.full_screen_label(), ToggleFullScreen),
        ]),
        Menu::new("Window").items([
            MenuItem::action("Minimize", MinimizeWindow),
            MenuItem::action("Zoom", ZoomWindow),
            MenuItem::separator(),
            MenuItem::action("Bring All to Front", BringAllToFront),
        ]),
        Menu::new("Help").items([MenuItem::action("Copy Diagnostics", CopyDiagnostics)]),
    ]
}

pub fn key_bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("cmd-,", OpenSettings, None),
        KeyBinding::new("cmd-o", OpenRecording, None),
        KeyBinding::new("cmd-shift-c", OpenRecordingContext, None),
        KeyBinding::new("cmd-shift-i", InspectRecordingProvenance, None),
        KeyBinding::new("cmd-w", CloseWindow, None),
        KeyBinding::new("cmd-0", FitPreview, None),
        KeyBinding::new("cmd-+", ZoomInPreview, None),
        KeyBinding::new("cmd--", ZoomOutPreview, None),
        KeyBinding::new("ctrl-cmd-f", ToggleFullScreen, None),
        KeyBinding::new("cmd-m", MinimizeWindow, None),
        KeyBinding::new("cmd-q", QuitApp, None),
        KeyBinding::new("cmd-h", HideApp, None),
        KeyBinding::new("cmd-alt-h", HideOthers, None),
        KeyBinding::new("cmd-z", EditUndo, Some("Editor")),
        KeyBinding::new("shift-cmd-z", EditRedo, Some("Editor")),
        KeyBinding::new("cmd-x", EditCut, Some("Editor")),
        KeyBinding::new("cmd-c", EditCopy, Some("Editor")),
        KeyBinding::new("cmd-v", EditPaste, Some("Editor")),
        KeyBinding::new("cmd-a", EditSelectAll, Some("Editor")),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Action, KeyContext, Keymap, Keystroke, OperatingSystem};
    use std::collections::HashSet;

    fn menu_state(
        source: Source,
        phase: Phase,
        has_image: bool,
        closing: bool,
        replay_loaded: bool,
        replay_looping: bool,
        view: MenuViewState,
    ) -> MenuState {
        let shell = ShellActions::new(
            source,
            &phase,
            has_image,
            closing,
            replay_loaded,
            replay_looping,
        );
        let snapshot = Snapshot {
            phase,
            source: Some(source),
            ..Snapshot::default()
        };
        MenuState::new(&snapshot, shell, view)
    }

    fn menu<'a>(menus: &'a [Menu], name: &str) -> &'a Menu {
        menus
            .iter()
            .find(|menu| menu.name == name)
            .unwrap_or_else(|| panic!("missing menu {name}"))
    }

    fn item<'a>(menu: &'a Menu, action: &dyn Action) -> &'a MenuItem {
        menu.items
            .iter()
            .find(|item| {
                matches!(item, MenuItem::Action { action: candidate, .. } if candidate.name() == action.name())
            })
            .unwrap_or_else(|| panic!("missing menu item {}", action.name()))
    }

    fn disabled(menu: &Menu, action: &dyn Action) -> bool {
        item(menu, action).is_disabled()
    }

    fn checked(menu: &Menu, action: &dyn Action) -> bool {
        item(menu, action).is_checked()
    }

    fn os_action(menu: &Menu, action: &dyn Action) -> Option<OsAction> {
        match item(menu, action) {
            MenuItem::Action {
                os_action: binding, ..
            } => *binding,
            _ => unreachable!(),
        }
    }

    fn label<'a>(menu: &'a Menu, action: &dyn Action) -> &'a str {
        match item(menu, action) {
            MenuItem::Action { name, .. } => name.as_ref(),
            _ => unreachable!(),
        }
    }

    fn action_names(menu: &Menu) -> Vec<&'static str> {
        menu.items
            .iter()
            .filter_map(|item| match item {
                MenuItem::Action { action, .. } => Some(action.name()),
                _ => None,
            })
            .collect()
    }

    fn assert_binding<A: Action>(keymap: &Keymap, action: A, expected: &'static str) {
        let bindings: Vec<_> = keymap.bindings_for_action(&action).collect();
        assert_eq!(bindings.len(), 1, "{}", action.name());
        let keystrokes = bindings[0].keystrokes();
        assert_eq!(keystrokes.len(), 1, "{}", action.name());
        assert_eq!(
            keystrokes[0].inner(),
            &Keystroke::parse(expected).unwrap(),
            "{}",
            action.name()
        );
    }

    fn menu_display_context() -> Vec<KeyContext> {
        let mut workspace = KeyContext::new_with_defaults(OperatingSystem::Mac);
        workspace.add("Workspace");
        let mut pane = KeyContext::new_with_defaults(OperatingSystem::Mac);
        pane.add("Pane");
        let mut editor = KeyContext::new_with_defaults(OperatingSystem::Mac);
        editor.add("Editor");
        pane.extend(&editor);
        workspace.extend(&pane);
        vec![workspace]
    }

    #[test]
    fn menu_bar_matches_standard_macos_order() {
        let menus = menus(&MenuState::default());
        let names: Vec<_> = menus.iter().map(|menu| menu.name.as_ref()).collect();
        assert_eq!(
            names,
            [
                "Prophesee Capture",
                "File",
                "Edit",
                "View",
                "Window",
                "Help"
            ]
        );
    }

    #[test]
    fn application_menu_exposes_standard_items_and_services() {
        let menus = menus(&MenuState::default());
        let app = menu(&menus, "Prophesee Capture");
        assert_eq!(
            action_names(app),
            [
                "app_menu::About",
                "app_menu::OpenSettings",
                "app_menu::HideApp",
                "app_menu::HideOthers",
                "app_menu::ShowAll",
                "app_menu::QuitApp"
            ]
        );
        assert!(app.items.iter().any(|item| matches!(
            item,
            MenuItem::SystemMenu(menu) if menu.menu_type == SystemMenuType::Services
        )));
    }

    #[test]
    fn file_menu_tracks_open_recording_and_camera_only_rerun() {
        let idle = menus(&menu_state(
            Source::Camera,
            Phase::Idle,
            false,
            false,
            false,
            false,
            MenuViewState::default(),
        ));
        let file = menu(&idle, "File");
        assert!(!disabled(file, &OpenRecording));
        assert!(disabled(file, &OpenRerun));
        assert_eq!(label(file, &OpenRerun), "Open Live Preview in Rerun");
        assert_eq!(
            action_names(file),
            [
                "app_menu::OpenRecording",
                "app_menu::OpenRerun",
                "app_menu::OpenOutputFolder",
                "app_menu::OpenRecordingContext",
                "app_menu::InspectRecordingProvenance",
                "app_menu::CloseWindow"
            ]
        );

        let camera_running = menus(&menu_state(
            Source::Camera,
            Phase::Running,
            true,
            false,
            false,
            false,
            MenuViewState {
                rerun: RerunAvailability::Available,
                ..MenuViewState::default()
            },
        ));
        let file = menu(&camera_running, "File");
        assert!(!disabled(file, &OpenRecording));
        assert!(!disabled(file, &OpenRerun));

        let replay_running = menus(&menu_state(
            Source::Replay,
            Phase::Running,
            true,
            false,
            true,
            false,
            MenuViewState {
                rerun: RerunAvailability::Available,
                ..MenuViewState::default()
            },
        ));
        let file = menu(&replay_running, "File");
        assert!(!disabled(file, &OpenRecording));
        assert!(disabled(file, &OpenRerun));

        let closing = menus(&menu_state(
            Source::Camera,
            Phase::Idle,
            false,
            true,
            false,
            false,
            MenuViewState::default(),
        ));
        let file = menu(&closing, "File");
        assert!(disabled(file, &OpenRecording));
    }

    #[test]
    fn edit_menu_uses_native_os_actions_and_copy_diagnostics() {
        let menus = menus(&MenuState::default());
        let edit = menu(&menus, "Edit");
        assert!(os_action(edit, &EditUndo) == Some(OsAction::Undo));
        assert!(os_action(edit, &EditRedo) == Some(OsAction::Redo));
        assert!(os_action(edit, &EditCut) == Some(OsAction::Cut));
        assert!(os_action(edit, &EditCopy) == Some(OsAction::Copy));
        assert!(os_action(edit, &EditPaste) == Some(OsAction::Paste));
        assert!(os_action(edit, &EditSelectAll) == Some(OsAction::SelectAll));
        assert!(os_action(edit, &CopyDiagnostics).is_none());
        assert!(action_names(edit).contains(&CopyDiagnostics.name()));
    }

    #[test]
    fn edit_undo_and_redo_are_disabled_without_handlers() {
        let menus = menus(&MenuState::default());
        let edit = menu(&menus, "Edit");
        assert!(disabled(edit, &EditUndo));
        assert!(disabled(edit, &EditRedo));
        assert!(!disabled(edit, &EditCut));
        assert!(!disabled(edit, &EditCopy));
        assert!(!disabled(edit, &EditPaste));
        assert!(!disabled(edit, &EditSelectAll));
    }

    #[test]
    fn view_menu_tracks_preview_visibility_pause_and_full_screen() {
        let idle = menus(&MenuState::default());
        let view = menu(&idle, "View");
        assert!(checked(view, &ToggleEventView));
        assert!(disabled(view, &TogglePreview));
        assert!(disabled(view, &FitPreview));
        assert!(disabled(view, &ZoomInPreview));
        assert!(disabled(view, &ZoomOutPreview));
        assert_eq!(
            match item(view, &ToggleFullScreen) {
                MenuItem::Action { name, .. } => name.as_ref(),
                _ => unreachable!(),
            },
            "Enter Full Screen"
        );

        let running = menus(&menu_state(
            Source::Camera,
            Phase::Running,
            true,
            false,
            false,
            false,
            MenuViewState {
                preview_visibility: PreviewVisibility::Visible,
                preview_toggle: PreviewToggle::Resume,
                window_mode: WindowMode::FullScreen,
                ..MenuViewState::default()
            },
        ));
        let view = menu(&running, "View");
        assert!(checked(view, &ToggleEventView));
        assert!(!disabled(view, &TogglePreview));
        assert!(!disabled(view, &FitPreview));
        assert!(!disabled(view, &ZoomInPreview));
        assert!(!disabled(view, &ZoomOutPreview));
        assert_eq!(
            match item(view, &TogglePreview) {
                MenuItem::Action { name, .. } => name.as_ref(),
                _ => unreachable!(),
            },
            "Resume Preview"
        );
        assert_eq!(
            match item(view, &ToggleFullScreen) {
                MenuItem::Action { name, .. } => name.as_ref(),
                _ => unreachable!(),
            },
            "Exit Full Screen"
        );

        let hidden = menus(&menu_state(
            Source::Camera,
            Phase::Running,
            true,
            false,
            false,
            false,
            MenuViewState {
                preview_visibility: PreviewVisibility::Hidden,
                preview_toggle: PreviewToggle::Pause,
                ..MenuViewState::default()
            },
        ));
        let view = menu(&hidden, "View");
        assert!(!checked(view, &ToggleEventView));
        assert!(disabled(view, &FitPreview));
        assert!(disabled(view, &ZoomInPreview));
        assert!(disabled(view, &ZoomOutPreview));
    }

    #[test]
    fn window_and_help_menus_expose_expected_actions() {
        let menus = menus(&MenuState::default());
        let window = menu(&menus, "Window");
        assert_eq!(
            action_names(window),
            [
                "app_menu::MinimizeWindow",
                "app_menu::ZoomWindow",
                "app_menu::BringAllToFront"
            ]
        );
        let help = menu(&menus, "Help");
        assert_eq!(action_names(help), ["app_menu::CopyDiagnostics"]);
    }

    #[test]
    fn every_shortcut_action_has_exactly_one_visible_binding() {
        let bindings = key_bindings();
        let keymap = Keymap::new(bindings);
        assert_binding(&keymap, OpenSettings, "cmd-,");
        assert_binding(&keymap, OpenRecording, "cmd-o");
        assert_binding(&keymap, CloseWindow, "cmd-w");
        assert_binding(&keymap, FitPreview, "cmd-0");
        assert_binding(&keymap, ZoomInPreview, "cmd-+");
        assert_binding(&keymap, ZoomOutPreview, "cmd--");
        assert_binding(&keymap, ToggleFullScreen, "ctrl-cmd-f");
        assert_binding(&keymap, MinimizeWindow, "cmd-m");
        assert_binding(&keymap, QuitApp, "cmd-q");
        assert_binding(&keymap, HideApp, "cmd-h");
        assert_binding(&keymap, HideOthers, "cmd-alt-h");
        assert_binding(&keymap, EditUndo, "cmd-z");
        assert_binding(&keymap, EditRedo, "shift-cmd-z");
        assert_binding(&keymap, EditCut, "cmd-x");
        assert_binding(&keymap, EditCopy, "cmd-c");
        assert_binding(&keymap, EditPaste, "cmd-v");
        assert_binding(&keymap, EditSelectAll, "cmd-a");
        assert!(
            keymap.bindings_for_action(&TogglePreview).next().is_none(),
            "Space belongs to focused control activation and the preview pane"
        );

        let mut actions = HashSet::new();
        let mut keystrokes = HashSet::new();
        for binding in keymap.bindings() {
            assert!(
                actions.insert(binding.action().name()),
                "duplicate binding for {}",
                binding.action().name()
            );
            let stroke = binding
                .keystrokes()
                .iter()
                .map(|keystroke| keystroke.display(OperatingSystem::Mac).to_string())
                .collect::<Vec<_>>()
                .join(" ");
            assert!(
                keystrokes.insert(stroke.clone()),
                "duplicate keystroke {stroke}"
            );
        }
    }

    #[test]
    fn every_bound_non_edit_action_appears_in_a_menu() {
        let menus = menus(&MenuState::default());
        let menu_actions: HashSet<_> = menus
            .iter()
            .flat_map(|menu| menu.items.iter())
            .filter_map(|item| match item {
                MenuItem::Action { action, .. } => Some(action.name()),
                _ => None,
            })
            .collect();
        let edit_actions = [
            EditUndo.name(),
            EditRedo.name(),
            EditCut.name(),
            EditCopy.name(),
            EditPaste.name(),
            EditSelectAll.name(),
        ];
        for binding in key_bindings() {
            let name = binding.action().name();
            if edit_actions.contains(&name) {
                continue;
            }
            assert!(
                menu_actions.contains(name),
                "{name} is bound but absent from every menu"
            );
        }
    }

    #[test]
    fn menu_shortcut_bindings_survive_the_macos_menu_context() {
        let keymap = Keymap::new(key_bindings());
        let context = menu_display_context();
        let menus = menus(&MenuState::default());
        for menu in &menus {
            for item in &menu.items {
                let MenuItem::Action { action, .. } = item else {
                    continue;
                };
                let Some(binding) = keymap.bindings_for_action(action.as_ref()).next() else {
                    continue;
                };
                let visible = binding
                    .predicate()
                    .is_none_or(|predicate| predicate.eval(&context));
                assert!(
                    visible,
                    "{} has no visible shortcut in the macOS menu context",
                    action.name()
                );
            }
        }
    }
}
