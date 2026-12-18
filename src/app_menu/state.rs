#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PreviewVisibility {
    #[default]
    Visible,
    Hidden,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PreviewToggle {
    #[default]
    Unavailable,
    Pause,
    Resume,
}

impl PreviewToggle {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Resume => "Resume Preview",
            Self::Unavailable | Self::Pause => "Pause Preview",
        }
    }

    pub(crate) fn available(self) -> bool {
        !matches!(self, Self::Unavailable)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WindowMode {
    #[default]
    Windowed,
    FullScreen,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum RerunAvailability {
    Available,
    #[default]
    Unavailable,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct MenuViewState {
    pub(crate) rerun: RerunAvailability,
    pub(crate) preview_visibility: PreviewVisibility,
    pub(crate) preview_toggle: PreviewToggle,
    pub(crate) window_mode: WindowMode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MenuState {
    open_recording_enabled: bool,
    focus_visible: bool,
    rerun: RerunAvailability,
    preview_visibility: PreviewVisibility,
    preview_toggle: PreviewToggle,
    window_mode: WindowMode,
}

impl Default for MenuState {
    fn default() -> Self {
        Self::from_capabilities(
            true,
            false,
            RerunAvailability::Unavailable,
            PreviewVisibility::Visible,
            PreviewToggle::Unavailable,
            WindowMode::Windowed,
        )
    }
}

impl MenuState {
    pub(crate) fn from_capabilities(
        open_recording_enabled: bool,
        focus_visible: bool,
        rerun: RerunAvailability,
        preview_visibility: PreviewVisibility,
        preview_toggle: PreviewToggle,
        window_mode: WindowMode,
    ) -> Self {
        Self {
            open_recording_enabled,
            focus_visible,
            rerun,
            preview_visibility,
            preview_toggle,
            window_mode,
        }
    }

    pub(crate) fn open_recording_enabled(&self) -> bool {
        self.open_recording_enabled
    }

    pub(crate) fn rerun_enabled(&self) -> bool {
        self.rerun == RerunAvailability::Available
    }

    pub(crate) fn preview_visible(&self) -> bool {
        self.preview_visibility == PreviewVisibility::Visible
    }

    pub(crate) fn preview_toggle_label(&self) -> &'static str {
        self.preview_toggle.label()
    }

    pub(crate) fn preview_toggle_enabled(&self) -> bool {
        self.preview_toggle.available()
    }

    pub(crate) fn preview_transform_enabled(&self) -> bool {
        self.preview_visible() && self.focus_visible
    }

    pub(crate) fn full_screen_label(&self) -> &'static str {
        match self.window_mode {
            WindowMode::FullScreen => "Exit Full Screen",
            WindowMode::Windowed => "Enter Full Screen",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MenuCommand {
    About,
    OpenSettings,
    HideApp,
    HideOthers,
    ShowAll,
    QuitApp,
    OpenRecording,
    OpenRerun,
    OpenOutputFolder,
    OpenRecordingContext,
    InspectRecordingProvenance,
    CloseWindow,
    EditUndo,
    EditRedo,
    EditCut,
    EditCopy,
    EditPaste,
    EditSelectAll,
    CopyDiagnostics,
    ToggleCommandPalette,
    ToggleEventView,
    TogglePreview,
    FitPreview,
    ZoomInPreview,
    ZoomOutPreview,
    ToggleFullScreen,
    MinimizeWindow,
    ZoomWindow,
    BringAllToFront,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MenuItemModel {
    Action {
        label: &'static str,
        command: MenuCommand,
        enabled: bool,
        checked: bool,
    },
    Separator,
    ServicesSubmenu,
}

impl MenuItemModel {
    fn action(label: &'static str, command: MenuCommand) -> Self {
        Self::Action {
            label,
            command,
            enabled: true,
            checked: false,
        }
    }

    fn checked_action(label: &'static str, command: MenuCommand, checked: bool) -> Self {
        Self::Action {
            label,
            command,
            enabled: true,
            checked,
        }
    }

    fn disabled_action(label: &'static str, command: MenuCommand, enabled: bool) -> Self {
        Self::Action {
            label,
            command,
            enabled,
            checked: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MenuModel {
    pub(crate) title: &'static str,
    pub(crate) items: Vec<MenuItemModel>,
}

pub(crate) fn menus(state: &MenuState) -> Vec<MenuModel> {
    use MenuCommand as Command;
    use MenuItemModel as Item;
    vec![
        MenuModel {
            title: "Prophesee Capture",
            items: vec![
                Item::action("About Prophesee Capture", Command::About),
                Item::Separator,
                Item::action("Settings…", Command::OpenSettings),
                Item::Separator,
                Item::ServicesSubmenu,
                Item::Separator,
                Item::action("Hide Prophesee Capture", Command::HideApp),
                Item::action("Hide Others", Command::HideOthers),
                Item::action("Show All", Command::ShowAll),
                Item::Separator,
                Item::action("Quit Prophesee Capture", Command::QuitApp),
            ],
        },
        MenuModel {
            title: "File",
            items: vec![
                Item::disabled_action(
                    "Open Recording…",
                    Command::OpenRecording,
                    state.open_recording_enabled(),
                ),
                Item::disabled_action(
                    "Open Live Preview in Rerun",
                    Command::OpenRerun,
                    state.rerun_enabled(),
                ),
                Item::action("Open Recordings Folder", Command::OpenOutputFolder),
                Item::action("Recording Context…", Command::OpenRecordingContext),
                Item::action(
                    "Inspect Recording File…",
                    Command::InspectRecordingProvenance,
                ),
                Item::Separator,
                Item::action("Close", Command::CloseWindow),
            ],
        },
        MenuModel {
            title: "Edit",
            items: vec![
                Item::disabled_action("Undo", Command::EditUndo, false),
                Item::disabled_action("Redo", Command::EditRedo, false),
                Item::Separator,
                Item::action("Cut", Command::EditCut),
                Item::action("Copy", Command::EditCopy),
                Item::action("Paste", Command::EditPaste),
                Item::action("Select All", Command::EditSelectAll),
                Item::Separator,
                Item::action("Copy Diagnostics", Command::CopyDiagnostics),
            ],
        },
        MenuModel {
            title: "View",
            items: vec![
                Item::action("Command Palette", Command::ToggleCommandPalette),
                Item::checked_action(
                    "Show Preview",
                    Command::ToggleEventView,
                    state.preview_visible(),
                ),
                Item::disabled_action(
                    state.preview_toggle_label(),
                    Command::TogglePreview,
                    state.preview_toggle_enabled(),
                ),
                Item::Separator,
                Item::disabled_action(
                    "Fit to Window",
                    Command::FitPreview,
                    state.preview_transform_enabled(),
                ),
                Item::disabled_action(
                    "Zoom In",
                    Command::ZoomInPreview,
                    state.preview_transform_enabled(),
                ),
                Item::disabled_action(
                    "Zoom Out",
                    Command::ZoomOutPreview,
                    state.preview_transform_enabled(),
                ),
                Item::Separator,
                Item::action(state.full_screen_label(), Command::ToggleFullScreen),
            ],
        },
        MenuModel {
            title: "Window",
            items: vec![
                Item::action("Minimize", Command::MinimizeWindow),
                Item::action("Zoom", Command::ZoomWindow),
                Item::Separator,
                Item::action("Bring All to Front", Command::BringAllToFront),
            ],
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::{
        MenuCommand, MenuItemModel, MenuState, MenuViewState, PreviewToggle, PreviewVisibility,
        RerunAvailability, WindowMode, menus,
    };

    fn item_enabled(items: &[MenuItemModel], command: MenuCommand) -> bool {
        items
            .iter()
            .find_map(|item| match item {
                MenuItemModel::Action {
                    command: candidate,
                    enabled,
                    ..
                } if *candidate == command => Some(*enabled),
                _ => None,
            })
            .expect("menu command")
    }

    #[test]
    fn menu_enablement_is_computed_without_gpui() {
        let default = MenuState::default();
        assert!(default.open_recording_enabled());
        assert!(!default.rerun_enabled());
        assert!(default.preview_visible());
        assert!(!default.preview_transform_enabled());
        assert_eq!(default.full_screen_label(), "Enter Full Screen");

        let view = MenuViewState {
            rerun: RerunAvailability::Available,
            preview_visibility: PreviewVisibility::Hidden,
            preview_toggle: PreviewToggle::Resume,
            window_mode: WindowMode::FullScreen,
        };
        let state = MenuState::from_capabilities(
            false,
            true,
            view.rerun,
            view.preview_visibility,
            view.preview_toggle,
            view.window_mode,
        );
        assert!(!state.open_recording_enabled());
        assert!(state.rerun_enabled());
        assert!(!state.preview_visible());
        assert_eq!(state.preview_toggle_label(), "Resume Preview");
        assert!(state.preview_toggle_enabled());
        assert!(!state.preview_transform_enabled());
        assert_eq!(state.full_screen_label(), "Exit Full Screen");
    }

    #[test]
    fn menu_catalog_exposes_expected_commands_and_labels() {
        let models = menus(&MenuState::default());
        assert_eq!(
            models.iter().map(|menu| menu.title).collect::<Vec<_>>(),
            ["Prophesee Capture", "File", "Edit", "View", "Window"]
        );
        let file = &models.get(1).expect("file menu").items;
        assert!(item_enabled(file, MenuCommand::OpenRecording));
        assert!(!item_enabled(file, MenuCommand::OpenRerun));
        let view = &models.get(3).expect("view menu").items;
        assert!(!item_enabled(view, MenuCommand::TogglePreview));
        let undo = models
            .get(2)
            .expect("edit menu")
            .items
            .first()
            .expect("undo item");
        assert!(matches!(
            undo,
            MenuItemModel::Action {
                label: "Undo",
                enabled: false,
                ..
            }
        ));
    }
}
