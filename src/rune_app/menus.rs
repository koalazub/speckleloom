use std::fmt;
use std::path::PathBuf;

use rune::{MenuError, MenuItem, Shortcut, ShortcutError, Tx};

use crate::rune_app::dialogs;
use crate::rune_app::platform;
use crate::rune_app::state::AppState;
use crate::rune_app::windows::{self, AppCommand, WindowSlot};

pub const MAX_RECENT_RECORDINGS: usize = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PreviewToggle {
    #[default]
    Unavailable,
    Pause,
    Resume,
}

impl PreviewToggle {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Resume => "Resume Preview",
            Self::Unavailable | Self::Pause => "Pause Preview",
        }
    }

    pub const fn available(self) -> bool {
        !matches!(self, Self::Unavailable)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowMode {
    #[default]
    Windowed,
    FullScreen,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RerunAvailability {
    Available,
    #[default]
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecentRecording {
    pub label: String,
    pub path: PathBuf,
}

impl RecentRecording {
    pub fn from_path(path: PathBuf) -> Self {
        let label = match path.file_name().and_then(|name| name.to_str()) {
            Some(name) if !name.is_empty() => name.to_owned(),
            _ => path.display().to_string(),
        };
        Self { label, path }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuState {
    pub open_recording_enabled: bool,
    pub open_rerun: RerunAvailability,
    pub open_output_folder_enabled: bool,
    pub open_provenance_enabled: bool,
    pub copy_diagnostics_enabled: bool,
    pub command_palette_visible: bool,
    pub preview_visible: bool,
    pub preview_toggle: PreviewToggle,
    pub preview_focus_visible: bool,
    pub window_mode: WindowMode,
    pub settings_open: bool,
    pub camera_controls_open: bool,
    pub recording_context_open: bool,
    pub about_open: bool,
    pub recent_recordings: Vec<RecentRecording>,
}

impl Default for MenuState {
    fn default() -> Self {
        Self {
            open_recording_enabled: true,
            open_rerun: RerunAvailability::Unavailable,
            open_output_folder_enabled: true,
            open_provenance_enabled: true,
            copy_diagnostics_enabled: true,
            command_palette_visible: false,
            preview_visible: true,
            preview_toggle: PreviewToggle::Unavailable,
            preview_focus_visible: false,
            window_mode: WindowMode::Windowed,
            settings_open: false,
            camera_controls_open: false,
            recording_context_open: false,
            about_open: false,
            recent_recordings: Vec::new(),
        }
    }
}

impl MenuState {
    pub fn open_recording_enabled(&self) -> bool {
        self.open_recording_enabled
    }

    pub fn rerun_enabled(&self) -> bool {
        self.open_rerun == RerunAvailability::Available
    }

    pub fn preview_visible(&self) -> bool {
        self.preview_visible
    }

    pub fn preview_toggle_label(&self) -> &'static str {
        self.preview_toggle.label()
    }

    pub fn preview_toggle_enabled(&self) -> bool {
        self.preview_toggle.available()
    }

    pub fn preview_transform_enabled(&self) -> bool {
        self.preview_visible && self.preview_focus_visible
    }

    pub fn full_screen_label(&self) -> &'static str {
        match self.window_mode {
            WindowMode::FullScreen => "Exit Full Screen",
            WindowMode::Windowed => "Enter Full Screen",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MenuCommand {
    About,
    OpenSettings,
    OpenCameraControls,
    OpenRecording,
    OpenRerun,
    OpenOutputFolder,
    OpenRecordingContext,
    InspectRecordingProvenance,
    CloseWindow,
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

impl MenuCommand {
    pub const ALL: [Self; 20] = [
        Self::About,
        Self::OpenSettings,
        Self::OpenCameraControls,
        Self::OpenRecording,
        Self::OpenRerun,
        Self::OpenOutputFolder,
        Self::OpenRecordingContext,
        Self::InspectRecordingProvenance,
        Self::CloseWindow,
        Self::CopyDiagnostics,
        Self::ToggleCommandPalette,
        Self::ToggleEventView,
        Self::TogglePreview,
        Self::FitPreview,
        Self::ZoomInPreview,
        Self::ZoomOutPreview,
        Self::ToggleFullScreen,
        Self::MinimizeWindow,
        Self::ZoomWindow,
        Self::BringAllToFront,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::About => "app.about",
            Self::OpenSettings => "app.settings",
            Self::OpenCameraControls => "window.camera-controls",
            Self::OpenRecording => "file.open-recording",
            Self::OpenRerun => "file.open-rerun",
            Self::OpenOutputFolder => "file.open-output-folder",
            Self::OpenRecordingContext => "file.recording-context",
            Self::InspectRecordingProvenance => "file.inspect-provenance",
            Self::CloseWindow => "file.close-window",
            Self::CopyDiagnostics => "edit.copy-diagnostics",
            Self::ToggleCommandPalette => "view.command-palette",
            Self::ToggleEventView => "view.show-preview",
            Self::TogglePreview => "view.toggle-preview",
            Self::FitPreview => "view.fit-preview",
            Self::ZoomInPreview => "view.zoom-in-preview",
            Self::ZoomOutPreview => "view.zoom-out-preview",
            Self::ToggleFullScreen => "view.toggle-full-screen",
            Self::MinimizeWindow => "window.minimize",
            Self::ZoomWindow => "window.zoom",
            Self::BringAllToFront => "window.bring-all-to-front",
        }
    }

    pub const fn section(self) -> MenuSection {
        match self {
            Self::About | Self::OpenSettings => MenuSection::App,
            Self::OpenRecording
            | Self::OpenRerun
            | Self::OpenOutputFolder
            | Self::OpenRecordingContext
            | Self::InspectRecordingProvenance
            | Self::CloseWindow => MenuSection::File,
            Self::CopyDiagnostics => MenuSection::Edit,
            Self::ToggleCommandPalette
            | Self::ToggleEventView
            | Self::TogglePreview
            | Self::FitPreview
            | Self::ZoomInPreview
            | Self::ZoomOutPreview
            | Self::ToggleFullScreen => MenuSection::View,
            Self::OpenCameraControls
            | Self::MinimizeWindow
            | Self::ZoomWindow
            | Self::BringAllToFront => MenuSection::Window,
        }
    }

    pub fn title(self, state: &MenuState) -> &'static str {
        match self {
            Self::About => "About Prophesee Capture",
            Self::OpenSettings => "Settings…",
            Self::OpenCameraControls => "Camera Controls",
            Self::OpenRecording => "Open Recording…",
            Self::OpenRerun => "Open Live Preview in Rerun",
            Self::OpenOutputFolder => "Open Recordings Folder",
            Self::OpenRecordingContext => "Recording Context…",
            Self::InspectRecordingProvenance => "Inspect Recording File…",
            Self::CloseWindow => "Close Window",
            Self::CopyDiagnostics => "Copy Diagnostics",
            Self::ToggleCommandPalette => "Command Palette",
            Self::ToggleEventView => "Show Preview",
            Self::TogglePreview => state.preview_toggle_label(),
            Self::FitPreview => "Fit to Window",
            Self::ZoomInPreview => "Zoom In",
            Self::ZoomOutPreview => "Zoom Out",
            Self::ToggleFullScreen => state.full_screen_label(),
            Self::MinimizeWindow => "Minimize",
            Self::ZoomWindow => "Zoom",
            Self::BringAllToFront => "Bring All to Front",
        }
    }

    pub const fn accelerator(self) -> Option<Accelerator> {
        match self {
            Self::OpenSettings => Some(Accelerator::new("mod+comma")),
            Self::OpenRecording => Some(Accelerator::new("mod+o")),
            Self::OpenRecordingContext => Some(Accelerator::new("mod+shift+c")),
            Self::InspectRecordingProvenance => Some(Accelerator::new("mod+shift+i")),
            Self::CloseWindow => Some(Accelerator::new("mod+w")),
            Self::ToggleCommandPalette => Some(Accelerator::new("mod+k")),
            Self::FitPreview => Some(Accelerator::new("mod+0")),
            Self::ZoomInPreview => Some(Accelerator::new("mod+equal")),
            Self::ZoomOutPreview => Some(Accelerator::new("mod+minus")),
            Self::ToggleFullScreen => Some(Accelerator::new("ctrl+cmd+f")),
            Self::MinimizeWindow => Some(Accelerator::new("mod+m")),
            Self::About
            | Self::OpenCameraControls
            | Self::OpenRerun
            | Self::OpenOutputFolder
            | Self::CopyDiagnostics
            | Self::ToggleEventView
            | Self::TogglePreview
            | Self::ZoomWindow
            | Self::BringAllToFront => None,
        }
    }

    pub fn is_enabled(self, state: &MenuState) -> bool {
        match self {
            Self::OpenRecording => state.open_recording_enabled(),
            Self::OpenRerun => state.rerun_enabled(),
            Self::OpenOutputFolder => state.open_output_folder_enabled,
            Self::InspectRecordingProvenance => state.open_provenance_enabled,
            Self::CopyDiagnostics => state.copy_diagnostics_enabled,
            Self::TogglePreview => state.preview_toggle_enabled(),
            Self::FitPreview | Self::ZoomInPreview | Self::ZoomOutPreview => {
                state.preview_transform_enabled()
            }
            Self::About
            | Self::OpenSettings
            | Self::OpenCameraControls
            | Self::OpenRecordingContext
            | Self::CloseWindow
            | Self::ToggleCommandPalette
            | Self::ToggleEventView
            | Self::ToggleFullScreen
            | Self::MinimizeWindow
            | Self::ZoomWindow
            | Self::BringAllToFront => true,
        }
    }

    pub const fn is_checkable(self) -> bool {
        matches!(
            self,
            Self::About
                | Self::OpenSettings
                | Self::OpenCameraControls
                | Self::OpenRecordingContext
                | Self::ToggleCommandPalette
                | Self::ToggleEventView
        )
    }

    pub fn is_checked(self, state: &MenuState) -> bool {
        match self {
            Self::About => state.about_open,
            Self::OpenSettings => state.settings_open,
            Self::OpenCameraControls => state.camera_controls_open,
            Self::OpenRecordingContext => state.recording_context_open,
            Self::ToggleCommandPalette => state.command_palette_visible,
            Self::ToggleEventView => state.preview_visible(),
            _ => false,
        }
    }

    pub fn dispatch(self, state: &mut AppState, tx: &mut Tx) {
        match self {
            Self::About => {
                windows::open_surface(state, tx, WindowSlot::About);
            }
            Self::OpenSettings => {
                windows::open_surface(state, tx, WindowSlot::Settings);
            }
            Self::OpenCameraControls => {
                windows::open_surface(state, tx, WindowSlot::CameraControls);
            }
            Self::OpenRecording => dialogs::open_recording_dialog(state, tx),
            Self::OpenRerun => windows::queue_app_command(state, AppCommand::OpenRerun),
            Self::OpenOutputFolder => {
                windows::queue_app_command(state, AppCommand::OpenOutputFolder);
            }
            Self::OpenRecordingContext => {
                windows::open_surface(state, tx, WindowSlot::RecordingContext);
            }
            Self::InspectRecordingProvenance => dialogs::inspect_provenance_dialog(state, tx),
            Self::CloseWindow => tx.request_user_close(),
            Self::CopyDiagnostics => windows::queue_app_command(state, AppCommand::CopyDiagnostics),
            Self::ToggleCommandPalette => {
                windows::queue_app_command(state, AppCommand::ToggleCommandPalette);
            }
            Self::ToggleEventView => {
                windows::queue_app_command(state, AppCommand::ToggleEventView);
            }
            Self::TogglePreview => windows::queue_app_command(state, AppCommand::TogglePreview),
            Self::FitPreview => windows::queue_app_command(state, AppCommand::FitPreview),
            Self::ZoomInPreview => windows::queue_app_command(state, AppCommand::ZoomInPreview),
            Self::ZoomOutPreview => windows::queue_app_command(state, AppCommand::ZoomOutPreview),
            Self::ToggleFullScreen => platform::toggle_full_screen(tx),
            Self::MinimizeWindow => platform::minimize_window(tx),
            Self::ZoomWindow => platform::zoom_window(tx),
            Self::BringAllToFront => windows::bring_all_to_front(state, tx),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuSection {
    App,
    File,
    Edit,
    View,
    Window,
}

impl MenuSection {
    pub const fn title(self) -> Option<&'static str> {
        match self {
            Self::App => None,
            Self::File => Some("File"),
            Self::Edit => Some("Edit"),
            Self::View => Some("View"),
            Self::Window => Some("Window"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Accelerator(&'static str);

impl Accelerator {
    pub const fn new(text: &'static str) -> Self {
        Self(text)
    }

    pub const fn text(self) -> &'static str {
        self.0
    }

    pub fn parse(self) -> Result<Shortcut, ShortcutError> {
        self.0.parse::<Shortcut>()
    }
}

pub enum MenuSyncError {
    InvalidShortcut {
        accelerator: &'static str,
        source: ShortcutError,
    },
    Native(MenuError),
}

impl fmt::Debug for MenuSyncError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidShortcut {
                accelerator,
                source,
            } => formatter
                .debug_struct("InvalidShortcut")
                .field("accelerator", accelerator)
                .field("source", source)
                .finish(),
            Self::Native(error) => formatter.debug_tuple("Native").field(error).finish(),
        }
    }
}

impl fmt::Display for MenuSyncError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidShortcut {
                accelerator,
                source,
            } => {
                write!(formatter, "invalid menu shortcut {accelerator}: {source}")
            }
            Self::Native(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for MenuSyncError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidShortcut { source, .. } => Some(source),
            Self::Native(error) => Some(error),
        }
    }
}

impl From<MenuError> for MenuSyncError {
    fn from(error: MenuError) -> Self {
        Self::Native(error)
    }
}

fn about_action(state: &mut AppState, tx: &mut Tx) {
    MenuCommand::About.dispatch(state, tx);
}

fn open_settings_dock(state: &mut AppState, tx: &mut Tx) {
    windows::open_surface(state, tx, WindowSlot::Settings);
}

fn open_output_folder_dock(state: &mut AppState, tx: &mut Tx) {
    windows::queue_app_command(state, AppCommand::OpenOutputFolder);
}

fn separator(section: MenuSection) -> MenuItem<AppState> {
    match section.title() {
        Some(title) => MenuItem::separator().menu(title),
        None => MenuItem::separator(),
    }
}

fn build_action(
    state: &MenuState,
    command: MenuCommand,
) -> Result<MenuItem<AppState>, MenuSyncError> {
    let title = command.title(state);
    let mut item = match command {
        MenuCommand::About => MenuItem::about(title, about_action),
        _ => MenuItem::with_action(title, move |state: &mut AppState, tx: &mut Tx| {
            command.dispatch(state, tx)
        }),
    };
    item = item.id(command.id()).enabled(command.is_enabled(state));
    if command.is_checkable() {
        item = item.checked(command.is_checked(state));
    }
    if let Some(accelerator) = command.accelerator() {
        match accelerator.parse() {
            Ok(shortcut) => {
                item = item.key_equivalent(shortcut);
            }
            Err(source) => {
                return Err(MenuSyncError::InvalidShortcut {
                    accelerator: accelerator.text(),
                    source,
                });
            }
        }
    }
    if let Some(section) = command.section().title() {
        item = item.menu(section);
    }
    Ok(item)
}

fn dock_items(state: &MenuState) -> Vec<MenuItem<AppState>> {
    let mut items = vec![
        MenuItem::new("Open Settings", open_settings_dock)
            .id("dock.open-settings")
            .dock(),
        MenuItem::new("Open Recordings Folder", open_output_folder_dock)
            .id("dock.open-output-folder")
            .dock(),
    ];
    if !state.recent_recordings.is_empty() {
        items.push(MenuItem::separator().dock());
        let mut recent = Vec::with_capacity(state.recent_recordings.len());
        for (index, entry) in state.recent_recordings.iter().enumerate() {
            let path = entry.path.clone();
            let title = entry.label.clone();
            let item = MenuItem::with_action(title, move |state: &mut AppState, tx: &mut Tx| {
                if let Err(error) = state.windows.route_recent_recording(path.clone()) {
                    state.windows.note_command_overflow(error);
                }
            })
            .id(format!("dock.recent-{index}"));
            recent.push(item);
        }
        items.push(
            MenuItem::submenu("Recent Recordings", recent)
                .id("dock.recent")
                .dock(),
        );
    }
    items
}

pub fn menu_items(state: &MenuState) -> Result<Vec<MenuItem<AppState>>, MenuSyncError> {
    let mut items = Vec::new();
    items.push(build_action(state, MenuCommand::About)?);
    items.push(separator(MenuSection::App));
    items.push(build_action(state, MenuCommand::OpenSettings)?);
    items.push(build_action(state, MenuCommand::OpenRecording)?);
    items.push(build_action(state, MenuCommand::OpenRerun)?);
    items.push(build_action(state, MenuCommand::OpenOutputFolder)?);
    items.push(separator(MenuSection::File));
    items.push(build_action(state, MenuCommand::OpenRecordingContext)?);
    items.push(build_action(
        state,
        MenuCommand::InspectRecordingProvenance,
    )?);
    items.push(separator(MenuSection::File));
    items.push(build_action(state, MenuCommand::CloseWindow)?);
    items.push(build_action(state, MenuCommand::CopyDiagnostics)?);
    items.push(build_action(state, MenuCommand::ToggleCommandPalette)?);
    items.push(build_action(state, MenuCommand::ToggleEventView)?);
    items.push(build_action(state, MenuCommand::TogglePreview)?);
    items.push(separator(MenuSection::View));
    items.push(build_action(state, MenuCommand::FitPreview)?);
    items.push(build_action(state, MenuCommand::ZoomInPreview)?);
    items.push(build_action(state, MenuCommand::ZoomOutPreview)?);
    items.push(separator(MenuSection::View));
    items.push(build_action(state, MenuCommand::ToggleFullScreen)?);
    items.push(build_action(state, MenuCommand::OpenCameraControls)?);
    items.push(separator(MenuSection::Window));
    items.push(build_action(state, MenuCommand::MinimizeWindow)?);
    items.push(build_action(state, MenuCommand::ZoomWindow)?);
    items.push(separator(MenuSection::Window));
    items.push(build_action(state, MenuCommand::BringAllToFront)?);
    items.extend(dock_items(state));
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::{MenuCommand, MenuState, PreviewToggle, RerunAvailability, WindowMode, menu_items};
    use crate::rune_app::menus::RecentRecording;
    use crate::rune_app::state::AppState;
    use rune::{MenuItem, Shortcut};
    use std::collections::HashSet;
    use std::path::PathBuf;

    fn item<'a>(
        items: &'a [MenuItem<AppState>],
        id: &str,
    ) -> Result<&'a MenuItem<AppState>, String> {
        items
            .iter()
            .find(|item| item.item_id() == id)
            .ok_or_else(|| format!("missing menu item {id}"))
    }

    #[test]
    fn menu_items_have_unique_ids_and_stable_sections() -> Result<(), Box<dyn std::error::Error>> {
        let items = menu_items(&MenuState::default())?;
        let mut ids = HashSet::new();
        for menu_item in &items {
            if menu_item.is_separator() {
                continue;
            }
            assert!(
                ids.insert(menu_item.item_id().to_owned()),
                "duplicate menu id {}",
                menu_item.item_id()
            );
        }
        let about = item(&items, MenuCommand::About.id())?;
        assert!(about.is_about());
        assert_eq!(about.title(), "About Prophesee Capture");
        let settings = item(&items, MenuCommand::OpenSettings.id())?;
        assert_eq!(settings.title(), "Settings…");
        assert_eq!(settings.location(), &rune::MenuLocation::App);
        let open = item(&items, MenuCommand::OpenRecording.id())?;
        assert_eq!(
            open.location(),
            &rune::MenuLocation::Named("File".to_owned())
        );
        assert_eq!(
            item(&items, MenuCommand::CopyDiagnostics.id())?.location(),
            &rune::MenuLocation::Named("Edit".to_owned())
        );
        assert_eq!(
            item(&items, MenuCommand::TogglePreview.id())?.location(),
            &rune::MenuLocation::Named("View".to_owned())
        );
        assert_eq!(
            item(&items, MenuCommand::MinimizeWindow.id())?.location(),
            &rune::MenuLocation::Named("Window".to_owned())
        );
        Ok(())
    }

    #[test]
    fn menu_state_drives_labels_enablement_and_checks() -> Result<(), Box<dyn std::error::Error>> {
        let mut state = MenuState::default();
        assert!(state.open_recording_enabled());
        assert!(!state.rerun_enabled());
        assert!(state.preview_visible());
        assert!(!state.preview_transform_enabled());
        assert_eq!(state.full_screen_label(), "Enter Full Screen");

        let default_items = menu_items(&state)?;
        assert!(!item(&default_items, MenuCommand::OpenRerun.id())?.is_enabled());
        assert!(item(&default_items, MenuCommand::OpenRecording.id())?.is_enabled());
        assert_eq!(
            item(&default_items, MenuCommand::ToggleEventView.id())?.checked_state(),
            Some(true)
        );
        assert!(!item(&default_items, MenuCommand::TogglePreview.id())?.is_enabled());
        assert!(!item(&default_items, MenuCommand::FitPreview.id())?.is_enabled());
        assert_eq!(
            item(&default_items, MenuCommand::ToggleFullScreen.id())?.title(),
            "Enter Full Screen"
        );

        state.open_recording_enabled = false;
        state.open_rerun = RerunAvailability::Available;
        state.preview_visible = false;
        state.preview_toggle = PreviewToggle::Resume;
        state.preview_focus_visible = true;
        state.window_mode = WindowMode::FullScreen;
        state.settings_open = true;
        let changed = menu_items(&state)?;
        assert!(!item(&changed, MenuCommand::OpenRecording.id())?.is_enabled());
        assert!(item(&changed, MenuCommand::OpenRerun.id())?.is_enabled());
        assert_eq!(
            item(&changed, MenuCommand::ToggleEventView.id())?.checked_state(),
            Some(false)
        );
        assert!(item(&changed, MenuCommand::TogglePreview.id())?.is_enabled());
        assert_eq!(
            item(&changed, MenuCommand::TogglePreview.id())?.title(),
            "Resume Preview"
        );
        assert_eq!(
            item(&changed, MenuCommand::ToggleFullScreen.id())?.title(),
            "Exit Full Screen"
        );
        assert!(!item(&changed, MenuCommand::FitPreview.id())?.is_enabled());
        assert_eq!(
            item(&changed, MenuCommand::OpenSettings.id())?.checked_state(),
            Some(true)
        );
        Ok(())
    }

    #[test]
    fn menu_shortcuts_parse_and_match_command_items() -> Result<(), Box<dyn std::error::Error>> {
        let items = menu_items(&MenuState::default())?;
        for command in MenuCommand::ALL {
            let Some(accelerator) = command.accelerator() else {
                let item = item(&items, command.id())?;
                assert!(item.key_equivalent_shortcut().is_none());
                continue;
            };
            let expected: Shortcut = accelerator.text().parse()?;
            let built = item(&items, command.id())?;
            let actual = built
                .key_equivalent_shortcut()
                .ok_or_else(|| format!("missing shortcut on {}", command.id()))?;
            assert_eq!(actual, &expected);
        }
        assert!("mod+comma".parse::<Shortcut>().is_ok());
        assert!("mod+".parse::<Shortcut>().is_err());
        Ok(())
    }

    #[test]
    fn dock_menu_exposes_actions_and_recent_recordings() -> Result<(), Box<dyn std::error::Error>> {
        let mut state = MenuState::default();
        let empty = menu_items(&state)?;
        let settings = item(&empty, "dock.open-settings")?;
        assert_eq!(settings.location(), &rune::MenuLocation::Dock);
        assert!(item(&empty, "dock.recent").is_err());

        state.recent_recordings.push(RecentRecording {
            label: "trial.mcap".to_owned(),
            path: PathBuf::from("/tmp/trial.mcap"),
        });
        let items = menu_items(&state)?;
        let recent = item(&items, "dock.recent")?;
        assert_eq!(recent.location(), &rune::MenuLocation::Dock);
        let children = recent
            .children()
            .ok_or("recent dock entry is not a submenu")?;
        assert_eq!(children.len(), 1);
        let first = children.first().ok_or("missing recent dock child")?;
        assert_eq!(first.title(), "trial.mcap");
        Ok(())
    }
}
