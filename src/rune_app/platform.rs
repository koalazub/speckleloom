use std::path::Path;

use rune::{
    ClipboardContent, CopyError, Display, JumpItem, JumpList, Taskbar, TaskbarProgress, Tx,
    WindowHandle,
};

use crate::rune_app::{menus::RecentRecording, state::AppState, windows::AppCommand};

pub const DEFAULT_LOGICAL_DISPLAY_SIZE: (f32, f32) = (1280.0, 800.0);

#[derive(Clone, Debug, PartialEq)]
pub struct DisplayMetrics {
    pub name: Option<String>,
    pub position: (i32, i32),
    pub pixel_size: (u32, u32),
    pub scale: f64,
    pub primary: bool,
}

impl DisplayMetrics {
    pub fn from_display(display: &Display) -> Self {
        let scale = if display.scale.is_finite() && display.scale > 0.0 {
            display.scale
        } else {
            1.0
        };
        Self {
            name: display.name.clone(),
            position: display.position,
            pixel_size: display.size,
            scale,
            primary: display.primary,
        }
    }

    pub fn logical_size(&self) -> (f32, f32) {
        let scale = if self.scale.is_finite() && self.scale > 0.0 {
            self.scale
        } else {
            1.0
        };
        (
            (f64::from(self.pixel_size.0) / scale) as f32,
            (f64::from(self.pixel_size.1) / scale) as f32,
        )
    }

    pub fn logical_origin(&self) -> (f32, f32) {
        let scale = if self.scale.is_finite() && self.scale > 0.0 {
            self.scale
        } else {
            1.0
        };
        (
            (f64::from(self.position.0) / scale) as f32,
            (f64::from(self.position.1) / scale) as f32,
        )
    }
}

pub fn displays() -> Vec<DisplayMetrics> {
    rune::displays()
        .iter()
        .map(DisplayMetrics::from_display)
        .collect()
}

pub fn primary_from(displays: &[DisplayMetrics]) -> Option<DisplayMetrics> {
    displays
        .iter()
        .find(|display| display.primary)
        .or_else(|| displays.first())
        .cloned()
}

pub fn primary_display() -> Option<DisplayMetrics> {
    let displays = displays();
    primary_from(&displays)
}

pub fn main_display_size() -> (f32, f32) {
    let capabilities = crate::display_capabilities::main_display();
    if capabilities.visible_width > 0 && capabilities.visible_height > 0 {
        return (
            capabilities.visible_width as f32,
            capabilities.visible_height as f32,
        );
    }
    match primary_display() {
        Some(display) => display.logical_size(),
        None => DEFAULT_LOGICAL_DISPLAY_SIZE,
    }
}

pub fn max_display_fps() -> u16 {
    crate::display_capabilities::main_display().max_fps
}

pub fn recording_taskbar(recording: bool, failed: bool) -> Taskbar {
    if failed {
        Taskbar::new().progress(TaskbarProgress::Error)
    } else if recording {
        Taskbar::new().progress(TaskbarProgress::Busy)
    } else {
        Taskbar::new()
    }
}

pub fn apply_taskbar(handle: &WindowHandle, taskbar: Taskbar) {
    handle.set_taskbar(taskbar);
}

pub fn set_dock_badge(count: Option<u32>) -> Result<(), PlatformError> {
    rune::taskbar::set_app_badge(count)?;
    Ok(())
}

pub fn set_keep_awake(tx: &mut Tx, keep_awake: bool) {
    tx.set_keep_awake(keep_awake);
}

pub fn set_window_keep_awake(handle: &WindowHandle, keep_awake: bool) {
    handle.set_keep_awake(keep_awake);
}

pub fn hide_application(tx: &mut Tx) {
    tx.hide_app();
}

pub fn minimize_window(tx: &mut Tx) {
    tx.minimize();
}

pub fn zoom_window(tx: &mut Tx) {
    tx.toggle_maximized();
}

pub fn toggle_full_screen(tx: &mut Tx) {
    tx.toggle_full_screen();
}

pub fn copy_text(tx: &mut Tx, text: impl Into<String>) {
    tx.copy(text);
}

pub fn copy_text_checked(tx: &mut Tx, text: impl Into<String>) {
    tx.copy_then(
        text,
        |state: &mut AppState, result: Result<(), CopyError>, _tx: &mut Tx| {
            state.windows.note_clipboard_result(result);
        },
    );
}

pub fn request_clipboard_text(tx: &mut Tx) {
    tx.read_clipboard(
        |state: &mut AppState, content: &ClipboardContent, _tx: &mut Tx| {
            let command = AppCommand::ClipboardText(content.text().to_owned());
            if let Err(error) = state.windows.push_command(command) {
                state.windows.note_command_overflow(error);
            }
        },
    );
}

pub fn recent_jump_list(recent: &[RecentRecording]) -> JumpList {
    let list = JumpList::new()
        .task(JumpItem::new("Open Settings", "--settings"))
        .task(JumpItem::new(
            "Open Recordings Folder",
            "--open-recordings-folder",
        ));
    if recent.is_empty() {
        return list;
    }
    let items: Vec<JumpItem> = recent
        .iter()
        .map(|entry| {
            JumpItem::new(
                entry.label.clone(),
                format!("--open-recording={}", entry.path.display()),
            )
            .description(entry.path.display().to_string())
        })
        .collect();
    list.category("Recent Recordings", items)
}

pub fn install_jump_list(recent: &[RecentRecording]) {
    rune::set_jump_list(recent_jump_list(recent));
}

pub fn open_path(tx: &mut Tx, path: &Path) -> Result<(), PlatformError> {
    tx.open_path(path)?;
    Ok(())
}

pub fn reveal_path(tx: &mut Tx, path: &Path) -> Result<(), PlatformError> {
    tx.reveal_path(path)?;
    Ok(())
}

#[derive(Debug)]
pub enum PlatformError {
    OpenPath(rune::OpenPathError),
    DockBadge(rune::taskbar::AppBadgeError),
}

impl std::fmt::Display for PlatformError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OpenPath(error) => write!(formatter, "could not open local path: {error}"),
            Self::DockBadge(error) => write!(formatter, "could not update dock badge: {error}"),
        }
    }
}

impl std::error::Error for PlatformError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::OpenPath(error) => Some(error),
            Self::DockBadge(error) => Some(error),
        }
    }
}

impl From<rune::OpenPathError> for PlatformError {
    fn from(error: rune::OpenPathError) -> Self {
        Self::OpenPath(error)
    }
}

impl From<rune::taskbar::AppBadgeError> for PlatformError {
    fn from(error: rune::taskbar::AppBadgeError) -> Self {
        Self::DockBadge(error)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DEFAULT_LOGICAL_DISPLAY_SIZE, DisplayMetrics, PlatformError, primary_from,
        recent_jump_list, recording_taskbar,
    };
    use crate::rune_app::menus::RecentRecording;
    use rune::{Display, Taskbar, TaskbarProgress};
    use std::path::PathBuf;

    #[test]
    fn display_metrics_convert_physical_pixels_to_logical_points() {
        let display = Display {
            id: None,
            name: Some("Built-in".to_owned()),
            position: (0, 0),
            size: (2560, 1600),
            scale: 2.0,
            primary: true,
        };
        let metrics = DisplayMetrics::from_display(&display);
        assert_eq!(metrics.name.as_deref(), Some("Built-in"));
        assert_eq!(metrics.logical_size(), (1280.0, 800.0));
        assert_eq!(metrics.logical_origin(), (0.0, 0.0));
        assert_eq!(metrics.pixel_size, (2560, 1600));
    }

    #[test]
    fn display_metrics_sanitize_invalid_scale_and_select_primary() {
        let display = Display {
            id: None,
            name: None,
            position: (-100, 20),
            size: (1000, 500),
            scale: 0.0,
            primary: false,
        };
        let secondary = DisplayMetrics::from_display(&display);
        assert_eq!(secondary.scale, 1.0);
        assert_eq!(secondary.logical_size(), (1000.0, 500.0));
        let primary = DisplayMetrics {
            scale: 2.0,
            primary: true,
            ..secondary.clone()
        };
        let selected = primary_from(&[secondary.clone(), primary.clone()]);
        assert_eq!(selected, Some(primary));
        assert_eq!(primary_from(&[secondary.clone()]), Some(secondary));
        assert_eq!(primary_from(&[]), None);
        assert_eq!(DEFAULT_LOGICAL_DISPLAY_SIZE, (1280.0, 800.0));
    }

    #[test]
    fn taskbar_progress_reflects_recording_and_failure() {
        assert_eq!(
            recording_taskbar(true, false),
            Taskbar::new().progress(TaskbarProgress::Busy)
        );
        assert_eq!(
            recording_taskbar(false, true),
            Taskbar::new().progress(TaskbarProgress::Error)
        );
        assert_eq!(recording_taskbar(false, false), Taskbar::new());
    }

    #[test]
    fn jump_lists_include_tasks_and_recent_recordings() -> Result<(), Box<dyn std::error::Error>> {
        let empty = recent_jump_list(&[]);
        assert_eq!(empty.tasks.len(), 2);
        assert!(empty.categories.is_empty());
        let recent = [RecentRecording {
            label: "trial.mcap".to_owned(),
            path: PathBuf::from("/tmp/trial.mcap"),
        }];
        let list = recent_jump_list(&recent);
        assert_eq!(list.categories.len(), 1);
        let category = list.categories.first().ok_or("missing jump category")?;
        assert_eq!(category.0, "Recent Recordings");
        let item = category.1.first().ok_or("missing recent jump item")?;
        assert_eq!(item.title, "trial.mcap");
        assert!(item.argument.contains("/tmp/trial.mcap"));
        Ok(())
    }

    #[test]
    fn platform_error_preserves_typed_source() {
        let error = PlatformError::from(rune::OpenPathError::Empty);
        assert!(error.to_string().contains("empty path"));
        assert!(std::error::Error::source(&error).is_some());
    }
}
