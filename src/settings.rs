use std::{
    fs,
    io::{self, Write},
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

use gpui::{PathPromptOptions, WindowAppearance};

use crate::playback_shortcuts::{
    PLAYBACK_ACTIONS, PlaybackAction, PlaybackShortcuts, binding_label, is_modifier_key,
    keystroke_binding,
};

static SAVE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub const MIN_ACCUMULATION_MS: u32 = 1;
pub const MAX_ACCUMULATION_MS: u32 = 2_000;
pub const DEFAULT_ACCUMULATION_MS: u32 = 50;
const SETTINGS_GROUPS: [(&str, &str); 6] = [
    ("settings-group-startup", "Startup"),
    ("settings-group-recordings", "Recordings"),
    ("settings-group-preview", "Preview"),
    ("settings-group-playback", "Playback shortcuts"),
    ("settings-group-bench", "Bench instruments"),
    ("settings-group-developer", "Developer"),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowSize {
    #[default]
    MatchDisplay,
    Large,
    Medium,
    Compact,
}

impl WindowSize {
    fn config_value(self) -> &'static str {
        match self {
            Self::MatchDisplay => "match_display",
            Self::Large => "large",
            Self::Medium => "medium",
            Self::Compact => "compact",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "match_display" => Some(Self::MatchDisplay),
            "large" => Some(Self::Large),
            "medium" => Some(Self::Medium),
            "compact" => Some(Self::Compact),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::MatchDisplay => "Match display",
            Self::Large => "Large",
            Self::Medium => "Medium",
            Self::Compact => "Compact",
        }
    }

    fn preset_dimensions(self) -> Option<(f32, f32)> {
        match self {
            Self::MatchDisplay => None,
            Self::Large => Some((1_440.0, 900.0)),
            Self::Medium => Some((1_280.0, 800.0)),
            Self::Compact => Some((1_100.0, 800.0)),
        }
    }

    pub fn dimensions(
        self,
        display: crate::display_capabilities::DisplayCapabilities,
    ) -> (f32, f32) {
        let (width, height) = self
            .preset_dimensions()
            .unwrap_or((display.visible_width as f32, display.visible_height as f32));
        let max_width = display.visible_width as f32;
        let max_height = display.visible_height as f32;
        let width = if max_width >= crate::ui_design::MIN_WIDTH {
            width.min(max_width)
        } else {
            width
        };
        let height = if max_height >= crate::ui_design::MIN_HEIGHT {
            height.min(max_height)
        } else {
            height
        };
        (
            width.max(crate::ui_design::MIN_WIDTH),
            height.max(crate::ui_design::MIN_HEIGHT),
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DefaultSource {
    #[default]
    Camera,
    Replay,
}

impl DefaultSource {
    fn config_value(self) -> &'static str {
        match self {
            Self::Camera => "camera",
            Self::Replay => "replay",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Camera => "Camera",
            Self::Replay => "Replay",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
    System,
}

impl ThemeMode {
    fn config_value(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
            Self::System => "system",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "dark" => Some(Self::Dark),
            "light" => Some(Self::Light),
            "system" => Some(Self::System),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Dark => "Dark",
            Self::Light => "Light",
            Self::System => "System",
        }
    }

    pub fn appearance(self) -> Option<WindowAppearance> {
        match self {
            Self::Dark => Some(WindowAppearance::Dark),
            Self::Light => Some(WindowAppearance::Light),
            Self::System => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CentreView {
    #[default]
    Events,
    Split,
    Piezo,
}

impl CentreView {
    fn config_value(self) -> &'static str {
        match self {
            Self::Events => "events",
            Self::Split => "split",
            Self::Piezo => "piezo",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "events" => Some(Self::Events),
            "split" => Some(Self::Split),
            "piezo" => Some(Self::Piezo),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Events => "Events",
            Self::Split => "Split",
            Self::Piezo => "Contact",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Events => "Show the event preview full pane.",
            Self::Split => "Show events above the piezo contact graph.",
            Self::Piezo => "Show the piezo contact timing graph full pane.",
        }
    }

    pub fn toggled(self) -> Self {
        match self {
            Self::Events => Self::Split,
            Self::Split => Self::Piezo,
            Self::Piezo => Self::Events,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    output_dir: PathBuf,
    accumulation_ms: u32,
    fit_to_window: bool,
    default_source: DefaultSource,
    window_size: WindowSize,
    theme: ThemeMode,
    playback_shortcuts: PlaybackShortcuts,
    developer_mode: bool,
    default_centre_view: CentreView,
    darken_bench_displays: bool,
    voice_commands: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SettingsChanges {
    pub accumulation_ms: Option<u32>,
    pub fit_to_window: Option<bool>,
    pub output_dir: Option<PathBuf>,
    pub default_source: Option<DefaultSource>,
    pub window_size: Option<WindowSize>,
    pub theme: Option<ThemeMode>,
    pub playback_shortcuts: Option<PlaybackShortcuts>,
    pub developer_mode: Option<bool>,
    pub default_centre_view: Option<CentreView>,
    pub darken_bench_displays: Option<bool>,
    pub voice_commands: Option<bool>,
}

#[derive(Debug)]
pub enum SettingsLoadError {
    Read {
        path: PathBuf,
        source: io::Error,
    },
    Malformed {
        path: PathBuf,
        line: usize,
        reason: String,
    },
    Invalid {
        path: PathBuf,
        reason: String,
    },
}

impl std::fmt::Display for SettingsLoadError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Read { path, source } => {
                write!(formatter, "Could not read {}: {source}", path.display())
            }
            Self::Malformed { path, line, reason } => write!(
                formatter,
                "Invalid preferences in {} at line {line}: {reason}",
                path.display()
            ),
            Self::Invalid { path, reason } => write!(
                formatter,
                "Invalid preferences in {}: {reason}",
                path.display()
            ),
        }
    }
}

impl std::error::Error for SettingsLoadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Read { source, .. } => Some(source),
            Self::Malformed { .. } | Self::Invalid { .. } => None,
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        Self {
            output_dir: home.join("Movies/Prophesee Capture"),
            accumulation_ms: DEFAULT_ACCUMULATION_MS,
            fit_to_window: true,
            default_source: DefaultSource::Camera,
            window_size: WindowSize::MatchDisplay,
            theme: ThemeMode::Dark,
            playback_shortcuts: PlaybackShortcuts::default(),
            developer_mode: false,
            default_centre_view: CentreView::Events,
            darken_bench_displays: false,
            voice_commands: true,
        }
    }
}

impl Settings {
    pub fn validate(&self) -> Result<(), String> {
        if !(MIN_ACCUMULATION_MS..=MAX_ACCUMULATION_MS).contains(&self.accumulation_ms) {
            return Err(format!(
                "Preview accumulation must be {MIN_ACCUMULATION_MS}–{MAX_ACCUMULATION_MS} ms."
            ));
        }
        if self.output_dir.as_os_str().is_empty() {
            return Err("Output destination cannot be empty.".into());
        }
        self.playback_shortcuts.validate()?;
        Ok(())
    }

    pub fn output_dir(&self) -> &std::path::Path {
        &self.output_dir
    }

    pub fn accumulation_ms(&self) -> u32 {
        self.accumulation_ms
    }

    pub fn fit_to_window(&self) -> bool {
        self.fit_to_window
    }

    pub fn default_source(&self) -> DefaultSource {
        self.default_source
    }

    pub fn window_size(&self) -> WindowSize {
        self.window_size
    }

    pub fn theme(&self) -> ThemeMode {
        self.theme
    }

    pub fn playback_shortcuts(&self) -> &PlaybackShortcuts {
        &self.playback_shortcuts
    }

    pub fn developer_mode(&self) -> bool {
        self.developer_mode
    }

    pub fn default_centre_view(&self) -> CentreView {
        self.default_centre_view
    }

    pub fn darken_bench_displays(&self) -> bool {
        self.darken_bench_displays
    }

    pub fn voice_commands(&self) -> bool {
        self.voice_commands
    }

    pub fn changed(&self, changes: SettingsChanges) -> Result<Self, String> {
        let mut candidate = self.clone();
        if let Some(ms) = changes.accumulation_ms {
            candidate.accumulation_ms = ms;
        }
        if let Some(enabled) = changes.fit_to_window {
            candidate.fit_to_window = enabled;
        }
        if let Some(path) = changes.output_dir {
            candidate.output_dir = path;
        }
        if let Some(source) = changes.default_source {
            candidate.default_source = source;
        }
        if let Some(size) = changes.window_size {
            candidate.window_size = size;
        }
        if let Some(theme) = changes.theme {
            candidate.theme = theme;
        }
        if let Some(shortcuts) = changes.playback_shortcuts {
            candidate.playback_shortcuts = shortcuts;
        }
        if let Some(enabled) = changes.developer_mode {
            candidate.developer_mode = enabled;
        }
        if let Some(view) = changes.default_centre_view {
            candidate.default_centre_view = view;
        }
        if let Some(darken) = changes.darken_bench_displays {
            candidate.darken_bench_displays = darken;
        }
        if let Some(voice) = changes.voice_commands {
            candidate.voice_commands = voice;
        }
        candidate.validate()?;
        Ok(candidate)
    }

    pub fn file_path() -> PathBuf {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        home.join("Library/Application Support/Prophesee Capture/settings.conf")
    }

    #[cfg(test)]
    pub fn load_from(path: &std::path::Path) -> Option<Self> {
        Self::load_outcome_from(path).ok().flatten()
    }

    pub fn load_outcome_from(path: &std::path::Path) -> Result<Option<Self>, SettingsLoadError> {
        let contents = match fs::read_to_string(path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(source) => {
                return Err(SettingsLoadError::Read {
                    path: path.to_path_buf(),
                    source,
                });
            }
        };
        let mut settings = Self::default();
        for (index, line) in contents.lines().enumerate() {
            let line_number = index + 1;
            let (key, value) =
                line.split_once('=')
                    .ok_or_else(|| SettingsLoadError::Malformed {
                        path: path.to_path_buf(),
                        line: line_number,
                        reason: "expected key=value".into(),
                    })?;
            match key {
                "output_dir" => {
                    settings.output_dir = PathBuf::from(unescape(value).map_err(|reason| {
                        SettingsLoadError::Malformed {
                            path: path.to_path_buf(),
                            line: line_number,
                            reason,
                        }
                    })?)
                }
                "accumulation_ms" => {
                    settings.accumulation_ms =
                        value
                            .parse()
                            .map_err(|error| SettingsLoadError::Malformed {
                                path: path.to_path_buf(),
                                line: line_number,
                                reason: format!("invalid accumulation_ms: {error}"),
                            })?
                }
                "fit_to_window" => {
                    settings.fit_to_window =
                        value
                            .parse()
                            .map_err(|error| SettingsLoadError::Malformed {
                                path: path.to_path_buf(),
                                line: line_number,
                                reason: format!("invalid fit_to_window: {error}"),
                            })?
                }
                "default_source" => {
                    settings.default_source = match value {
                        "camera" => DefaultSource::Camera,
                        "replay" => DefaultSource::Replay,
                        _ => {
                            return Err(SettingsLoadError::Malformed {
                                path: path.to_path_buf(),
                                line: line_number,
                                reason: "default_source must be camera or replay".into(),
                            });
                        }
                    };
                }
                "window_size" => {
                    settings.window_size =
                        WindowSize::parse(value).ok_or_else(|| SettingsLoadError::Malformed {
                            path: path.to_path_buf(),
                            line: line_number,
                            reason: "window_size must be match_display, large, medium or compact"
                                .into(),
                        })?;
                }
                "theme" => {
                    settings.theme =
                        ThemeMode::parse(value).ok_or_else(|| SettingsLoadError::Malformed {
                            path: path.to_path_buf(),
                            line: line_number,
                            reason: "theme must be dark, light or system".into(),
                        })?;
                }
                "developer_mode" => {
                    settings.developer_mode =
                        value
                            .parse()
                            .map_err(|error| SettingsLoadError::Malformed {
                                path: path.to_path_buf(),
                                line: line_number,
                                reason: format!("invalid developer_mode: {error}"),
                            })?;
                }
                "darken_bench_displays" => {
                    settings.darken_bench_displays =
                        value
                            .parse()
                            .map_err(|error| SettingsLoadError::Malformed {
                                path: path.to_path_buf(),
                                line: line_number,
                                reason: format!("invalid darken_bench_displays: {error}"),
                            })?;
                }
                "voice_commands" => {
                    settings.voice_commands =
                        value
                            .parse()
                            .map_err(|error| SettingsLoadError::Malformed {
                                path: path.to_path_buf(),
                                line: line_number,
                                reason: format!("invalid voice_commands: {error}"),
                            })?;
                }
                "default_centre_view" => {
                    settings.default_centre_view =
                        CentreView::parse(value).ok_or_else(|| SettingsLoadError::Malformed {
                            path: path.to_path_buf(),
                            line: line_number,
                            reason: "default_centre_view must be events, split or piezo".into(),
                        })?;
                }
                key if key.starts_with("shortcut.") => {
                    let action = PlaybackAction::from_config_key(&key["shortcut.".len()..])
                        .ok_or_else(|| SettingsLoadError::Malformed {
                            path: path.to_path_buf(),
                            line: line_number,
                            reason: format!("unknown playback shortcut {key}"),
                        })?;
                    let bindings = value
                        .split(';')
                        .filter(|binding| !binding.trim().is_empty())
                        .map(str::to_owned)
                        .collect();
                    settings
                        .playback_shortcuts
                        .set_bindings_for_load(action, bindings)
                        .map_err(|reason| SettingsLoadError::Malformed {
                            path: path.to_path_buf(),
                            line: line_number,
                            reason,
                        })?;
                }
                _ => {}
            }
        }
        settings
            .validate()
            .map_err(|reason| SettingsLoadError::Invalid {
                path: path.to_path_buf(),
                reason,
            })?;
        Ok(Some(settings))
    }

    pub fn save_shared(shared: &Arc<Mutex<Self>>) -> Result<(), String> {
        Self::save_shared_to(shared, &Self::file_path())
    }

    fn save_shared_to(shared: &Arc<Mutex<Self>>, path: &std::path::Path) -> Result<(), String> {
        let _guard = SAVE_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .map_err(|_| "Settings save lock is poisoned.".to_string())?;
        let latest = shared
            .lock()
            .map_err(|_| "Another settings change is still saving. Try again.".to_string())?
            .clone();
        latest.save_to_unlocked(path)
    }

    pub fn recover_shared(
        shared: &Arc<Mutex<Self>>,
        path: &std::path::Path,
    ) -> Result<PathBuf, String> {
        let _guard = SAVE_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .map_err(|_| "Settings save lock is poisoned.".to_string())?;
        let latest = shared
            .lock()
            .map_err(|_| "Another settings change is still saving. Try again.".to_string())?
            .clone();
        latest.recover_to_unlocked(path)
    }

    #[cfg(test)]
    pub fn recover_to(&self, path: &std::path::Path) -> Result<PathBuf, String> {
        let _guard = SAVE_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .map_err(|_| "Settings save lock is poisoned.".to_string())?;
        self.recover_to_unlocked(path)
    }

    #[cfg(test)]
    pub fn save_to(&self, path: &std::path::Path) -> Result<(), String> {
        let _guard = SAVE_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .map_err(|_| "Settings save lock is poisoned.".to_string())?;
        self.save_to_unlocked(path)
    }

    fn save_to_unlocked(&self, path: &std::path::Path) -> Result<(), String> {
        self.validate()?;
        if let Err(error) = Self::load_outcome_from(path) {
            return Err(format!(
                "Preferences were not saved because the existing file needs explicit recovery: {error}"
            ));
        }
        self.write_to_unlocked(path)
    }

    fn recover_to_unlocked(&self, path: &std::path::Path) -> Result<PathBuf, String> {
        self.validate()?;
        match Self::load_outcome_from(path) {
            Err(_) => {}
            Ok(_) => {
                return Err(
                    "Explicit recovery is only available when the existing preferences are invalid."
                        .into(),
                );
            }
        }
        let backup = path.with_extension(format!(
            "{}.{}.corrupt",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let mut original = fs::File::open(path)
            .map_err(|error| format!("Could not preserve damaged preferences: {error}"))?;
        let mut preserved = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&backup)
            .map_err(|error| format!("Could not create damaged-preferences backup: {error}"))?;
        io::copy(&mut original, &mut preserved)
            .map_err(|error| format!("Could not preserve damaged preferences: {error}"))?;
        preserved
            .flush()
            .map_err(|error| format!("Could not flush damaged-preferences backup: {error}"))?;
        self.write_to_unlocked(path)?;
        Ok(backup)
    }

    fn write_to_unlocked(&self, path: &std::path::Path) -> Result<(), String> {
        self.validate()?;
        let parent = path
            .parent()
            .ok_or_else(|| "The settings file has no parent folder.".to_string())?;
        fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create settings directory: {e}"))?;
        let mut body = format!(
            "output_dir={}\naccumulation_ms={}\nfit_to_window={}\ndefault_source={}\nwindow_size={}\ntheme={}\ndeveloper_mode={}\ndefault_centre_view={}\ndarken_bench_displays={}\nvoice_commands={}\n",
            escape(&self.output_dir.to_string_lossy()),
            self.accumulation_ms,
            self.fit_to_window,
            self.default_source.config_value(),
            self.window_size.config_value(),
            self.theme.config_value(),
            self.developer_mode,
            self.default_centre_view.config_value(),
            self.darken_bench_displays,
            self.voice_commands
        );
        for (action, bindings) in self.playback_shortcuts.config_pairs() {
            body.push_str(&format!("shortcut.{action}={bindings}\n"));
        }
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let temp = path.with_extension(format!("{}.{}.tmp", std::process::id(), sequence));
        fs::write(&temp, body).map_err(|e| format!("Could not write settings: {e}"))?;
        fs::rename(&temp, path).map_err(|e| format!("Could not replace settings: {e}"))
    }
}

fn escape(value: &str) -> String {
    value
        .replace('%', "%25")
        .replace('\n', "%0A")
        .replace('\r', "%0D")
}

fn unescape(value: &str) -> Result<String, String> {
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch == '%' {
            let code = chars
                .next()
                .ok_or_else(|| "incomplete percent escape in output_dir".to_string())?
                .to_ascii_uppercase();
            match code {
                '2' if chars.next() == Some('5') => out.push('%'),
                '0' => match chars
                    .next()
                    .ok_or_else(|| "incomplete percent escape in output_dir".to_string())?
                {
                    'A' | 'a' => out.push('\n'),
                    'D' | 'd' => out.push('\r'),
                    _ => return Err("invalid percent escape in output_dir".into()),
                },
                _ => return Err("invalid percent escape in output_dir".into()),
            }
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

use gpui::{
    Context, Div, FontWeight, IntoElement, Render, Role, ScrollHandle, Stateful, Window, div,
    prelude::*, rems, rgb,
};

use crate::design_controls::{
    ActionButtonSpec, ActionEmphasis, PopupMenuItemSpec, action_button, group_card, helper_text,
    labelled_row, popup_menu, popup_menu_button, popup_menu_item, row_divider, segmented_choice,
    segmented_control, toggle_switch,
};

enum ShortcutCapture {
    Idle,
    Listening {
        action: PlaybackAction,
        message: String,
    },
    Notice(String),
}

impl ShortcutCapture {
    fn listening_action(&self) -> Option<PlaybackAction> {
        match self {
            Self::Listening { action, .. } => Some(*action),
            Self::Idle | Self::Notice(_) => None,
        }
    }

    fn is_listening_for(&self, action: PlaybackAction) -> bool {
        matches!(self, Self::Listening { action: current, .. } if *current == action)
    }

    fn message(&self) -> Option<&str> {
        match self {
            Self::Idle => None,
            Self::Listening { message, .. } | Self::Notice(message) => Some(message),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsPopup {
    None,
    WindowSize,
    Accumulation,
}

pub struct SettingsWindow {
    shared: Arc<Mutex<Settings>>,
    file_path: PathBuf,
    recovery_path: Option<PathBuf>,
    recovery_warning: Option<String>,
    show_recovery_details: bool,
    status: SettingsStatus,
    operation_generation: u64,
    focus_handle: gpui::FocusHandle,
    highlighted_group: Option<&'static str>,
    scroll_handle: ScrollHandle,
    shortcut_capture: ShortcutCapture,
    open_popup: SettingsPopup,
    _subscriptions: Vec<gpui::Subscription>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsTransitionError {
    Busy,
    NotSaving,
    NotRecovering,
    Stale,
}

impl std::fmt::Display for SettingsTransitionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy => formatter.write_str("Another settings operation is still running."),
            Self::NotSaving => formatter.write_str("No settings save is pending."),
            Self::NotRecovering => formatter.write_str("No settings recovery is pending."),
            Self::Stale => formatter.write_str("A newer settings change replaced this one."),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SettingsStatus {
    Info(String),
    Saving { generation: u64 },
    Saved,
    SaveFailed { message: String },
    Recovering { generation: u64 },
    Recovered { backup: PathBuf },
    RecoveryFailed { message: String },
}

impl SettingsStatus {
    fn text(&self) -> String {
        match self {
            Self::Info(message) => message.clone(),
            Self::Saving { .. } => "Saving…".into(),
            Self::Saved => "Saved.".into(),
            Self::SaveFailed { message } => {
                format!(
                    "Couldn't save settings: {message}. Check the settings folder, then try again."
                )
            }
            Self::Recovering { .. } => "Recovering settings…".into(),
            Self::Recovered { backup } => format!(
                "Settings recovered. The damaged file was saved as {}.",
                backup.display()
            ),
            Self::RecoveryFailed { message } => {
                format!(
                    "Couldn't recover settings: {message}. Check the settings folder, then try again."
                )
            }
        }
    }

    fn is_error(&self) -> bool {
        matches!(self, Self::SaveFailed { .. } | Self::RecoveryFailed { .. })
    }

    fn is_busy(&self) -> bool {
        matches!(self, Self::Saving { .. } | Self::Recovering { .. })
    }

    fn begin_save(&self, generation: u64) -> Result<Self, SettingsTransitionError> {
        if matches!(self, Self::Recovering { .. }) {
            return Err(SettingsTransitionError::Busy);
        }
        Ok(Self::Saving { generation })
    }

    fn finish_save(
        &self,
        generation: u64,
        result: Result<(), String>,
    ) -> Result<Self, SettingsTransitionError> {
        let Self::Saving {
            generation: current,
        } = self
        else {
            return Err(SettingsTransitionError::NotSaving);
        };
        if *current != generation {
            return Err(SettingsTransitionError::Stale);
        }
        Ok(match result {
            Ok(()) => Self::Saved,
            Err(message) => Self::SaveFailed { message },
        })
    }

    fn begin_recovery(&self, generation: u64) -> Result<Self, SettingsTransitionError> {
        if self.is_busy() {
            return Err(SettingsTransitionError::Busy);
        }
        Ok(Self::Recovering { generation })
    }

    fn finish_recovery(
        &self,
        generation: u64,
        result: Result<PathBuf, String>,
    ) -> Result<Self, SettingsTransitionError> {
        let Self::Recovering {
            generation: current,
        } = self
        else {
            return Err(SettingsTransitionError::NotRecovering);
        };
        if *current != generation {
            return Err(SettingsTransitionError::Stale);
        }
        Ok(match result {
            Ok(backup) => Self::Recovered { backup },
            Err(message) => Self::RecoveryFailed { message },
        })
    }
}

pub struct SettingsChanged;

impl gpui::EventEmitter<SettingsChanged> for SettingsWindow {}

impl SettingsWindow {
    pub fn new(
        shared: Arc<Mutex<Settings>>,
        recovery: Option<(PathBuf, String)>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        Self::new_with_path(shared, recovery, Settings::file_path(), window, cx)
    }

    pub(crate) fn new_with_path(
        shared: Arc<Mutex<Settings>>,
        recovery: Option<(PathBuf, String)>,
        file_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        window.set_rem_size(crate::ui_design::rem_size_for_width(f32::from(
            window.viewport_size().width,
        )));
        let appearance = cx.observe_window_appearance(window, |_, _, cx| cx.notify());
        let bounds = cx.observe_window_bounds(window, |_, window, cx| {
            window.set_rem_size(crate::ui_design::rem_size_for_width(f32::from(
                window.viewport_size().width,
            )));
            cx.notify();
        });
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        let (recovery_path, recovery_warning) = recovery
            .map(|(path, warning)| (Some(path), Some(warning)))
            .unwrap_or((None, None));
        Self {
            shared,
            file_path,
            recovery_path,
            recovery_warning,
            show_recovery_details: false,
            status: SettingsStatus::Info("Changes save automatically.".into()),
            operation_generation: 0,
            focus_handle,
            highlighted_group: None,
            scroll_handle: ScrollHandle::new(),
            shortcut_capture: ShortcutCapture::Idle,
            open_popup: SettingsPopup::None,
            _subscriptions: vec![appearance, bounds],
        }
    }

    fn complete_save(&mut self, generation: u64, result: Result<(), String>) {
        if let Ok(status) = self.status.finish_save(generation, result) {
            self.status = status;
        }
    }

    fn complete_recovery(&mut self, generation: u64, result: Result<PathBuf, String>) {
        let Ok(status) = self.status.finish_recovery(generation, result) else {
            return;
        };
        if matches!(status, SettingsStatus::Recovered { .. }) {
            self.recovery_path = None;
            self.recovery_warning = None;
        }
        self.status = status;
    }

    fn note(&mut self, message: String) {
        if !self.status.is_busy() {
            self.status = SettingsStatus::Info(message);
        }
    }

    pub fn highlight_group(
        &mut self,
        id: &'static str,
        title: &'static str,
        cx: &mut Context<'_, Self>,
    ) {
        self.highlighted_group = Some(id);
        self.note(format!("Showing {title} settings."));
        let group_index = SETTINGS_GROUPS
            .iter()
            .position(|(group_id, _)| *group_id == id)
            .unwrap_or(0);
        let mut index = group_index + 1;
        if self.recovery_warning.is_some() {
            index += 1;
        }
        self.scroll_handle.scroll_to_item(index);
        cx.notify();
    }

    fn recover_preferences(&mut self, cx: &mut Context<'_, Self>) {
        let Some(path) = self.recovery_path.clone() else {
            return;
        };
        let generation = self.operation_generation.wrapping_add(1);
        match self.status.begin_recovery(generation) {
            Ok(status) => {
                self.operation_generation = generation;
                self.status = status;
            }
            Err(error) => {
                self.note(error.to_string());
                cx.notify();
                return;
            }
        }
        let shared = self.shared.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { Settings::recover_shared(&shared, &path) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.complete_recovery(generation, result);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn apply(
        &mut self,
        changes: SettingsChanges,
        cx: &mut Context<'_, Self>,
    ) -> Result<(), String> {
        let candidate = {
            let locked = self
                .shared
                .lock()
                .map_err(|_| "Another settings change is still saving. Try again.".to_owned())?;
            locked.changed(changes)?
        };
        let generation = self.operation_generation.wrapping_add(1);
        let status = self
            .status
            .begin_save(generation)
            .map_err(|error| error.to_string())?;
        {
            let mut value = self
                .shared
                .lock()
                .map_err(|_| "Another settings change is still saving. Try again.".to_owned())?;
            *value = candidate.clone();
        }
        self.operation_generation = generation;
        self.status = status;
        cx.set_window_appearance(candidate.theme.appearance());
        cx.emit(SettingsChanged);
        let shared = self.shared.clone();
        let file_path = self.file_path.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { Settings::save_shared_to(&shared, &file_path) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.complete_save(generation, result);
                cx.notify();
            });
        })
        .detach();
        Ok(())
    }

    fn update_setting(
        &mut self,
        accumulation: Option<u32>,
        fit: Option<bool>,
        cx: &mut Context<'_, Self>,
    ) {
        if let Err(error) = self.apply(
            SettingsChanges {
                accumulation_ms: accumulation,
                fit_to_window: fit,
                ..Default::default()
            },
            cx,
        ) {
            self.note(error);
            cx.notify();
        }
    }

    fn toggle_popup(&mut self, popup: SettingsPopup, cx: &mut Context<'_, Self>) {
        self.open_popup = if self.open_popup == popup {
            SettingsPopup::None
        } else {
            popup
        };
        cx.notify();
    }

    fn update_default_centre_view(&mut self, view: CentreView, cx: &mut Context<'_, Self>) {
        if let Err(error) = self.apply(
            SettingsChanges {
                default_centre_view: Some(view),
                ..Default::default()
            },
            cx,
        ) {
            self.note(error);
            cx.notify();
        }
    }

    fn toggle_fit(&mut self, cx: &mut Context<'_, Self>) {
        let current = self
            .shared
            .lock()
            .map(|settings| settings.fit_to_window)
            .unwrap_or_else(|poisoned| poisoned.into_inner().fit_to_window);
        self.update_setting(None, Some(!current), cx);
    }

    fn update_default_source(&mut self, source: DefaultSource, cx: &mut Context<'_, Self>) {
        if let Err(error) = self.apply(
            SettingsChanges {
                default_source: Some(source),
                ..Default::default()
            },
            cx,
        ) {
            self.note(error);
            cx.notify();
        }
    }

    fn update_window_size(&mut self, size: WindowSize, cx: &mut Context<'_, Self>) {
        if let Err(error) = self.apply(
            SettingsChanges {
                window_size: Some(size),
                ..Default::default()
            },
            cx,
        ) {
            self.note(error);
            cx.notify();
        }
    }

    fn update_theme(&mut self, theme: ThemeMode, cx: &mut Context<'_, Self>) {
        if let Err(error) = self.apply(
            SettingsChanges {
                theme: Some(theme),
                ..Default::default()
            },
            cx,
        ) {
            self.note(error);
            cx.notify();
        }
    }

    fn update_darken_bench_displays(&mut self, enabled: bool, cx: &mut Context<'_, Self>) {
        if let Err(error) = self.apply(
            SettingsChanges {
                darken_bench_displays: Some(enabled),
                ..Default::default()
            },
            cx,
        ) {
            self.note(error);
            cx.notify();
        }
    }

    fn update_developer_mode(&mut self, enabled: bool, cx: &mut Context<'_, Self>) {
        if let Err(error) = self.apply(
            SettingsChanges {
                developer_mode: Some(enabled),
                ..Default::default()
            },
            cx,
        ) {
            self.note(error);
            cx.notify();
        }
    }

    fn update_playback_shortcuts(
        &mut self,
        shortcuts: PlaybackShortcuts,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        match self.apply(
            SettingsChanges {
                playback_shortcuts: Some(shortcuts),
                ..Default::default()
            },
            cx,
        ) {
            Ok(()) => true,
            Err(error) => {
                self.shortcut_capture = ShortcutCapture::Notice(error);
                cx.notify();
                false
            }
        }
    }

    fn begin_shortcut_capture(
        &mut self,
        action: PlaybackAction,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.shortcut_capture = ShortcutCapture::Listening {
            action,
            message: format!(
                "Press the new shortcut for {}. Escape cancels.",
                action.label()
            ),
        };
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn capture_shortcut(&mut self, event: &gpui::KeyDownEvent, cx: &mut Context<'_, Self>) -> bool {
        let Some(action) = self.shortcut_capture.listening_action() else {
            return false;
        };
        if event.is_held {
            return true;
        }
        if event.keystroke.key == "escape" {
            self.shortcut_capture = ShortcutCapture::Notice("Shortcut change cancelled.".into());
            cx.notify();
            return true;
        }
        if is_modifier_key(&event.keystroke.key) {
            return true;
        }
        let mut candidate = self
            .shared
            .lock()
            .map(|settings| settings.playback_shortcuts.clone())
            .unwrap_or_default();
        let binding = keystroke_binding(&event.keystroke);
        match candidate.replace(action, &binding) {
            Ok(()) => {
                self.shortcut_capture = ShortcutCapture::Idle;
                if self.update_playback_shortcuts(candidate, cx) {
                    self.shortcut_capture = ShortcutCapture::Notice(format!(
                        "{} is now {}.",
                        action.label(),
                        binding_label(&binding)
                    ));
                }
            }
            Err(error) => {
                self.shortcut_capture = ShortcutCapture::Notice(error);
            }
        }
        cx.notify();
        true
    }

    fn choose_folder(&mut self, cx: &mut Context<'_, Self>) {
        self.note("Choose a folder for new recordings…".into());
        let selected = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose recording destination".into()),
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let selection = selected.await;
            let _ = this.update(cx, |this, cx| match selection {
                Ok(Ok(Some(paths))) if paths.len() == 1 => {
                    if let Err(error) = this.apply(
                        SettingsChanges {
                            output_dir: Some(paths[0].clone()),
                            ..Default::default()
                        },
                        cx,
                    ) {
                        this.note(format!(
                            "Folder changed, but settings couldn't be saved: {error}. Check the settings folder, then try again."
                        ));
                    }
                }
                Ok(Ok(None)) => this.note("No folder chosen.".into()),
                Ok(Err(_)) => this.note("Couldn't open the folder picker. Try again.".into()),
                Err(_) => this.note("The folder picker closed. Try again.".into()),
                _ => this.note("Choose one folder.".into()),
            });
        })
        .detach();
    }
}

fn recovery_details_label(expanded: bool) -> &'static str {
    if expanded {
        "Hide Error Details"
    } else {
        "Show Error Details"
    }
}

const FOLDER_ACTION: ActionButtonSpec = ActionButtonSpec {
    id: "settings-folder",
    label: "Change…",
    description: "Choose a different folder for new recordings.",
    emphasis: ActionEmphasis::Secondary,
};
const COPY_PATH_ACTION: ActionButtonSpec = ActionButtonSpec {
    id: "settings-copy-destination",
    label: "Copy Path",
    description: "Copies the full recording folder path to the clipboard.",
    emphasis: ActionEmphasis::Secondary,
};
const RECOVER_ACTION: ActionButtonSpec = ActionButtonSpec {
    id: "settings-recover-preferences",
    label: "Back Up and Reset",
    description: "Copies the damaged settings file aside, then writes default settings.",
    emphasis: ActionEmphasis::Primary,
};
const RECOVERY_DETAILS_ACTION: ActionButtonSpec = ActionButtonSpec {
    id: "settings-recovery-details-toggle",
    label: "Show Error Details",
    description: "Shows or hides the unreadable settings file detail.",
    emphasis: ActionEmphasis::Secondary,
};
const RESET_SHORTCUTS_ACTION: ActionButtonSpec = ActionButtonSpec {
    id: "settings-reset-shortcuts",
    label: "Reset Shortcuts",
    description: "Restores the YouTube-style playback shortcuts.",
    emphasis: ActionEmphasis::Secondary,
};

const ACCUMULATION_CHOICES: [(u32, &str); 7] = [
    (1, "accum-1"),
    (2, "accum-2"),
    (5, "accum-5"),
    (10, "accum-10"),
    (20, "accum-20"),
    (50, "accum-50"),
    (100, "accum-100"),
];
const DEFAULT_SOURCE_CHOICES: [(DefaultSource, &str); 2] = [
    (DefaultSource::Camera, "default-source-camera"),
    (DefaultSource::Replay, "default-source-replay"),
];
const WINDOW_SIZE_CHOICES: [(WindowSize, &str); 4] = [
    (WindowSize::MatchDisplay, "window-size-match-display"),
    (WindowSize::Large, "window-size-large"),
    (WindowSize::Medium, "window-size-medium"),
    (WindowSize::Compact, "window-size-compact"),
];
const THEME_CHOICES: [(ThemeMode, &str); 3] = [
    (ThemeMode::Dark, "theme-dark"),
    (ThemeMode::Light, "theme-light"),
    (ThemeMode::System, "theme-system"),
];
const CENTRE_VIEW_CHOICES: [(CentreView, &str); 3] = [
    (CentreView::Events, "default-centre-view-events"),
    (CentreView::Split, "default-centre-view-split"),
    (CentreView::Piezo, "default-centre-view-piezo"),
];

fn accumulation_label(ms: u32) -> String {
    format!("{ms} ms")
}

fn accumulation_description(ms: u32) -> String {
    if ms == DEFAULT_ACCUMULATION_MS {
        format!("{ms} ms of events stay visible. Default event accumulation.")
    } else {
        format!("{ms} ms of events stay visible.")
    }
}

fn accumulation_preset_list() -> String {
    ACCUMULATION_CHOICES
        .iter()
        .map(|(ms, _)| format!("{ms} ms"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn accumulation_notice(accumulation_ms: u32) -> Option<String> {
    if ACCUMULATION_CHOICES
        .iter()
        .any(|(preset, _)| *preset == accumulation_ms)
    {
        return None;
    }
    Some(format!(
        "{accumulation_ms} ms is not a preset. Choose {}.",
        accumulation_preset_list()
    ))
}

fn default_source_description(source: DefaultSource) -> &'static str {
    match source {
        DefaultSource::Camera => "Starts in Camera.",
        DefaultSource::Replay => "Starts in Replay.",
    }
}

fn window_size_description(size: WindowSize) -> String {
    match size.preset_dimensions() {
        Some((width, height)) => {
            format!("Opens at {width:.0} × {height:.0} points, clamped to fit smaller displays.")
        }
        None => "Fills the visible screen.".to_owned(),
    }
}

fn window_size_helper_text() -> String {
    format!(
        "{} fills the visible screen. Smaller displays clamp to fit. {} is the default.",
        WindowSize::MatchDisplay.label(),
        WindowSize::default().label()
    )
}

fn theme_description(theme: ThemeMode) -> &'static str {
    match theme {
        ThemeMode::Dark => "Lowest screen light for capture.",
        ThemeMode::Light => "Bright interface.",
        ThemeMode::System => "Follows the macOS appearance.",
    }
}

fn output_path_accessibility_label(path: &std::path::Path) -> String {
    format!("Recording folder: {}", path.display())
}

fn output_path_description() -> &'static str {
    "New recordings go here. Long paths are shortened on screen; Copy Path keeps the full path."
}

fn shortcut_keycaps(
    action: PlaybackAction,
    capturing: bool,
    bindings: &[String],
    p: crate::ui_design::Palette,
    cx: &Context<'_, SettingsWindow>,
) -> Stateful<Div> {
    let id = format!("settings-shortcut-{}", action.config_key());
    let debug_id = id.clone();
    let accessible = format!("Change the {} shortcut", action.label());
    let description = action.description().to_owned();
    div()
        .id(gpui::ElementId::Name(id.into()))
        .debug_selector(move || debug_id.clone())
        .tab_index(0)
        .tab_stop(true)
        .role(Role::Button)
        .aria_label(accessible)
        .aria_description(description)
        .aria_keyshortcuts("Enter Space")
        .focus_visible(|style| style.border_color(rgb(p.accent)))
        .flex_none()
        .flex()
        .items_center()
        .flex_wrap()
        .gap_1()
        .cursor_pointer()
        .when(capturing, |zone| {
            zone.child(
                div()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .bg(rgb(p.accent))
                    .text_color(rgb(p.on_accent))
                    .font_family(crate::ui_design::METRIC_FONT_FAMILY)
                    .text_size(rems(crate::ui_design::CAPTION_TEXT_REM))
                    .line_height(rems(crate::ui_design::CAPTION_LINE_HEIGHT_REM))
                    .child("Press keys…"),
            )
        })
        .when(!capturing, |zone| {
            zone.children(
                bindings
                    .iter()
                    .map(|binding| shortcut_binding_chip(binding, p)),
            )
        })
        .on_click(
            cx.listener(move |this, _, window, cx| this.begin_shortcut_capture(action, window, cx)),
        )
}

fn shortcut_binding_chip(binding: &str, p: crate::ui_design::Palette) -> Div {
    div()
        .min_h(rems(1.5))
        .px_2()
        .py_1()
        .flex()
        .items_center()
        .rounded_sm()
        .border(rems(0.0625))
        .border_color(rgb(p.border))
        .bg(rgb(p.surface))
        .font_family(crate::ui_design::METRIC_FONT_FAMILY)
        .text_size(rems(crate::ui_design::CAPTION_TEXT_REM))
        .line_height(rems(crate::ui_design::CAPTION_LINE_HEIGHT_REM))
        .text_color(rgb(p.text))
        .child(binding_label(binding))
}

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let p = crate::ui_design::Palette::for_appearance(window.appearance());
        let value = self
            .shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let accumulation_validation = accumulation_notice(value.accumulation_ms);
        let [
            (startup_id, startup_title),
            (recordings_id, recordings_title),
            (preview_id, preview_title),
            (playback_id, playback_title),
            (bench_id, bench_title),
            (developer_id, developer_title),
        ] = SETTINGS_GROUPS;
        let message_is_error = self.status.is_error();
        let fit_selected = value.fit_to_window;
        let developer_selected = value.developer_mode;
        let bench_displays_selected = value.darken_bench_displays;
        let output_path = value.output_dir.display().to_string();
        let copy_path = output_path.clone();
        let output_path_label = output_path_accessibility_label(&value.output_dir);
        let window_size_helper = window_size_helper_text();
        div()
            .id("settings-root")
            .debug_selector(|| "settings-root".to_owned())
            .role(Role::Application)
            .aria_label("Settings")
            .track_focus(&self.focus_handle.clone())
            .tab_group()
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                if this.capture_shortcut(event, cx) {
                    cx.stop_propagation();
                    return;
                }
                if event.keystroke.key == "escape" && this.open_popup != SettingsPopup::None {
                    this.open_popup = SettingsPopup::None;
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                if event.keystroke.key == "tab" {
                    if event.keystroke.modifiers.shift {
                        window.focus_prev(cx);
                    } else {
                        window.focus_next(cx);
                    }
                    cx.stop_propagation();
                }
            }))
            .size_full()
            .p_5()
            .flex()
            .flex_col()
            .gap_4()
            .bg(rgb(p.background))
            .text_color(rgb(p.text))
            .font_family(crate::ui_design::SYSTEM_FONT_FAMILY)
            .text_size(rems(crate::ui_design::BODY_TEXT_REM))
            .line_height(rems(crate::ui_design::BODY_LINE_HEIGHT_REM))
            .overflow_y_scroll()
            .track_scroll(&self.scroll_handle)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .id("settings-title")
                            .role(Role::Heading)
                            .aria_level(1)
                            .aria_label("Settings")
                            .text_size(rems(crate::ui_design::TITLE_TEXT_REM))
                            .line_height(rems(crate::ui_design::TITLE_LINE_HEIGHT_REM))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Settings"),
                    ),
            )
            .when_some(self.recovery_warning.clone(), |root, warning| {
                root.child(
                    div()
                        .id("settings-recovery-banner")
                        .debug_selector(|| "settings-recovery-banner".to_owned())
                        .role(Role::Alert)
                        .aria_label("Settings need attention")
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .p_3()
                        .bg(rgb(p.surface))
                        .border(rems(0.0625))
                        .border_color(rgb(p.warning))
                        .rounded_md()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Settings need attention"),
                        )
                        .child(helper_text(
                            "The settings file couldn't be read. Back it up and reset to defaults to continue.",
                            p,
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .child(action_button(
                                    RECOVER_ACTION,
                                    p,
                                    |this, cx| this.recover_preferences(cx),
                                    cx,
                                ))
                                .child(
                                    action_button(
                                        ActionButtonSpec {
                                            label: recovery_details_label(
                                                self.show_recovery_details,
                                            ),
                                            ..RECOVERY_DETAILS_ACTION
                                        },
                                        p,
                                        |this, cx| {
                                            this.show_recovery_details =
                                                !this.show_recovery_details;
                                            cx.notify();
                                        },
                                        cx,
                                    )
                                    .aria_expanded(self.show_recovery_details),
                                ),
                        )
                        .when(self.show_recovery_details, |banner| {
                            banner.child(
                                div()
                                    .id("settings-recovery-details")
                                    .debug_selector(|| "settings-recovery-details".to_owned())
                                    .role(Role::Label)
                                    .w_full()
                                    .min_w_0()
                                    .max_h(rems(crate::ui_design::CAPTION_LINE_HEIGHT_REM * 8.0))
                                    .overflow_y_scroll()
                                    .font_family(crate::ui_design::METRIC_FONT_FAMILY)
                                    .text_size(rems(crate::ui_design::CAPTION_TEXT_REM))
                                    .line_height(rems(
                                        crate::ui_design::CAPTION_LINE_HEIGHT_REM,
                                    ))
                                    .text_color(rgb(p.secondary))
                                    .child(warning),
                            )
                        }),
                )
            })
            .child(
                group_card(startup_id, startup_title, "◎", p.accent, p)
                    .when(self.highlighted_group == Some(startup_id), |card| {
                        card.border_color(rgb(p.accent))
                    })
                    .child(labelled_row(
                        "▶",
                        p.accent,
                        "Startup source",
                        Some(default_source_description(value.default_source).to_owned()),
                        p,
                        segmented_control(
                            "settings-default-source-group",
                            "Startup source",
                            p,
                            DEFAULT_SOURCE_CHOICES
                                .into_iter()
                                .map(|(source, id)| {
                                    segmented_choice(
                                        id,
                                        source.label().to_owned(),
                                        default_source_description(source).to_owned(),
                                        p,
                                        value.default_source == source,
                                        move |this, cx| this.update_default_source(source, cx),
                                        &*cx,
                                    )
                                })
                                .collect(),
                        ),
                    ))
                    .child(row_divider(p))
                    .child(labelled_row(
                        "▢",
                        p.warning,
                        "Window size on launch",
                        Some(window_size_description(value.window_size)),
                        p,
                        popup_menu_button(
                            "window-size-menu",
                            value.window_size.label().to_owned(),
                            window_size_helper,
                            self.open_popup == SettingsPopup::WindowSize,
                            p,
                            |this, cx| this.toggle_popup(SettingsPopup::WindowSize, cx),
                            &*cx,
                        ),
                    ))
                    .when(self.open_popup == SettingsPopup::WindowSize, |card| {
                        card.child(popup_menu(
                            "settings-window-size-menu",
                            "Window size on launch",
                            p,
                            WINDOW_SIZE_CHOICES
                                .into_iter()
                                .map(|(size, id)| {
                                    popup_menu_item(
                                        PopupMenuItemSpec {
                                            id,
                                            label: size.label().to_owned(),
                                            detail: match size.preset_dimensions() {
                                                Some((width, height)) => {
                                                    format!("{width:.0} × {height:.0}")
                                                }
                                                None => "Full display".to_owned(),
                                            },
                                            aria_description: window_size_description(size),
                                            selected: value.window_size == size,
                                        },
                                        p,
                                        move |this, cx| {
                                            this.open_popup = SettingsPopup::None;
                                            this.update_window_size(size, cx);
                                        },
                                        &*cx,
                                    )
                                })
                                .collect(),
                        ))
                    }),
            )
            .child(
                group_card(recordings_id, recordings_title, "▭", p.success, p)
                    .when(self.highlighted_group == Some(recordings_id), |card| {
                        card.border_color(rgb(p.accent))
                    })
                    .child(
                    labelled_row(
                        "▭",
                        p.success,
                        "Save recordings to",
                        None,
                        p,
                        div()
                            .flex_none()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(action_button(
                                FOLDER_ACTION,
                                p,
                                |this, cx| this.choose_folder(cx),
                                &*cx,
                            ))
                            .child(action_button(
                                COPY_PATH_ACTION,
                                p,
                                move |this, cx| {
                                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                        copy_path.clone(),
                                    ));
                                    this.note("Path copied.".into());
                                    cx.notify();
                                },
                                &*cx,
                            )),
                    ),
                )
                .child(
                    div()
                        .px_4()
                        .pb_4()
                        .child(
                            div()
                                .id("settings-output-path")
                                .debug_selector(|| "settings-output-path".to_owned())
                                .role(Role::Label)
                                .aria_label(output_path_label)
                                .aria_description(output_path_description())
                                .w_full()
                                .min_w_0()
                                .truncate()
                                .font_family(crate::ui_design::METRIC_FONT_FAMILY)
                                .text_size(rems(crate::ui_design::CAPTION_TEXT_REM))
                                .line_height(rems(crate::ui_design::CAPTION_LINE_HEIGHT_REM))
                                .text_color(rgb(p.secondary))
                                .child(output_path),
                        ),
                ),
            )
            .child(
                group_card(preview_id, preview_title, "◐", p.warning, p)
                    .when(self.highlighted_group == Some(preview_id), |card| {
                        card.border_color(rgb(p.accent))
                    })
                    .child(labelled_row(
                        "◐",
                        p.warning,
                        "Appearance",
                        Some(theme_description(value.theme).to_owned()),
                        p,
                        segmented_control(
                            "settings-theme-group",
                            "Appearance",
                            p,
                            THEME_CHOICES
                                .into_iter()
                                .map(|(theme, id)| {
                                    segmented_choice(
                                        id,
                                        theme.label().to_owned(),
                                        theme_description(theme).to_owned(),
                                        p,
                                        value.theme == theme,
                                        move |this, cx| this.update_theme(theme, cx),
                                        &*cx,
                                    )
                                })
                                .collect(),
                        ),
                    ))
                    .child(row_divider(p))
                    .child(labelled_row(
                        "◷",
                        p.accent,
                        "Event accumulation",
                        Some(format!(
                            "{} ms of events stay visible{}",
                            value.accumulation_ms,
                            if value.accumulation_ms == DEFAULT_ACCUMULATION_MS {
                                " · Default"
                            } else {
                                ""
                            }
                        )),
                        p,
                        popup_menu_button(
                            "accumulation-menu",
                            accumulation_label(value.accumulation_ms),
                            "Longer windows keep more events visible.".to_owned(),
                            self.open_popup == SettingsPopup::Accumulation,
                            p,
                            |this, cx| this.toggle_popup(SettingsPopup::Accumulation, cx),
                            &*cx,
                        ),
                    ))
                    .when(self.open_popup == SettingsPopup::Accumulation, |card| {
                        card.child(popup_menu(
                            "settings-accumulation-menu",
                            "Event accumulation",
                            p,
                            ACCUMULATION_CHOICES
                                .into_iter()
                                .map(|(ms, id)| {
                                    popup_menu_item(
                                        PopupMenuItemSpec {
                                            id,
                                            label: accumulation_label(ms),
                                            detail: if ms == DEFAULT_ACCUMULATION_MS {
                                                "Default".to_owned()
                                            } else {
                                                String::new()
                                            },
                                            aria_description: accumulation_description(ms),
                                            selected: value.accumulation_ms == ms,
                                        },
                                        p,
                                        move |this, cx| {
                                            this.open_popup = SettingsPopup::None;
                                            this.update_setting(Some(ms), None, cx);
                                        },
                                        &*cx,
                                    )
                                })
                                .collect(),
                        ))
                    })
                    .when_some(accumulation_validation, |card, notice| {
                        card.child(
                            div()
                                .id("settings-accumulation-notice")
                                .debug_selector(|| "settings-accumulation-notice".to_owned())
                                .role(Role::Status)
                                .w_full()
                                .min_w_0()
                                .px_4()
                                .pb_3()
                                .text_size(rems(crate::ui_design::CAPTION_TEXT_REM))
                                .line_height(rems(crate::ui_design::CAPTION_LINE_HEIGHT_REM))
                                .text_color(rgb(p.warning))
                                .child(notice),
                        )
                    })
                    .child(row_divider(p))
                    .child(labelled_row(
                        "▣",
                        p.success,
                        "Fit preview to window",
                        Some(
                            "Scales the preview to the available area. The recording keeps its original size."
                                .to_owned(),
                        ),
                        p,
                        toggle_switch(
                            "fit-toggle",
                            "Fit preview to window",
                            "Scales the preview to the available area.",
                            p,
                            fit_selected,
                            |this, cx| this.toggle_fit(cx),
                            &*cx,
                        ),
                    ))
                    .child(row_divider(p))
                    .child(labelled_row(
                        "▦",
                        p.accent,
                        "Default centre view",
                        Some(value.default_centre_view.description().to_owned()),
                        p,
                        segmented_control(
                            "settings-centre-view-group",
                            "Default centre view",
                            p,
                            CENTRE_VIEW_CHOICES
                                .into_iter()
                                .map(|(view, id)| {
                                    segmented_choice(
                                        id,
                                        view.label().to_owned(),
                                        view.description().to_owned(),
                                        p,
                                        value.default_centre_view == view,
                                        move |this, cx| this.update_default_centre_view(view, cx),
                                        &*cx,
                                    )
                                })
                                .collect(),
                        ),
                    )),
            )
            .child(
                group_card(playback_id, playback_title, "⌘", p.accent, p)
                    .when(self.highlighted_group == Some(playback_id), |card| {
                        card.border_color(rgb(p.accent))
                    })
                    .child(
                        div()
                            .px_4()
                            .pb_2()
                            .child(helper_text(
                                "Click a shortcut, then press the new combination. Escape cancels.",
                                p,
                            )),
                    )
                    .child(
                        div()
                            .id("settings-shortcuts-grid")
                            .debug_selector(|| "settings-shortcuts-grid".to_owned())
                            .role(Role::Group)
                            .aria_label(playback_title)
                            .min_w_0()
                            .mx_4()
                            .mb_3()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .children(PLAYBACK_ACTIONS.map(|action| {
                                let capturing = self.shortcut_capture.is_listening_for(action);
                                let bindings = value
                                    .playback_shortcuts
                                    .bindings(action)
                                    .to_vec();
                                div()
                                    .id(gpui::ElementId::Name(
                                        format!("settings-shortcut-row-{}", action.config_key())
                                            .into(),
                                    ))
                                    .debug_selector(move || {
                                        format!("settings-shortcut-row-{}", action.config_key())
                                    })
                                    .flex()
                                    .items_center()
                                    .gap_3()
                                    .flex_basis(rems(14.))
                                    .flex_grow(1.0)
                                    .min_w_0()
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .border(rems(0.0625))
                                    .border_color(rgb(if capturing {
                                        p.accent
                                    } else {
                                        p.border
                                    }))
                                    .bg(rgb(p.inset))
                                    .child(
                                        crate::ui_design::single_line(action.label())
                                            .flex_1()
                                            .min_w_0()
                                            .font_weight(FontWeight::MEDIUM),
                                    )
                                    .child(shortcut_keycaps(action, capturing, &bindings, p, &*cx))
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .px_4()
                            .pb_3()
                            .child(action_button(
                                RESET_SHORTCUTS_ACTION,
                                p,
                                |this, cx| {
                                    this.shortcut_capture = ShortcutCapture::Idle;
                                    if this.update_playback_shortcuts(Default::default(), cx) {
                                        this.shortcut_capture =
                                            ShortcutCapture::Notice("Shortcuts reset.".into());
                                        cx.notify();
                                    }
                                },
                                &*cx,
                            )),
                    )
                    .when_some(self.shortcut_capture.message().map(str::to_owned), |card, message| {
                        card.child(
                            div()
                                .px_4()
                                .pb_4()
                                .child(
                                    div()
                                        .id("settings-shortcut-status")
                                        .debug_selector(|| {
                                            "settings-shortcut-status".to_owned()
                                        })
                                        .role(Role::Status)
                                        .w_full()
                                        .min_w_0()
                                        .text_size(rems(crate::ui_design::CAPTION_TEXT_REM))
                                        .line_height(rems(
                                            crate::ui_design::CAPTION_LINE_HEIGHT_REM,
                                        ))
                                        .text_color(rgb(p.secondary))
                                        .child(message),
                                ),
                        )
                    }),
            )
            .child(
                group_card(bench_id, bench_title, "◐", p.secondary, p)
                    .when(self.highlighted_group == Some(bench_id), |card| {
                        card.border_color(rgb(p.accent))
                    })
                    .child(labelled_row(
                    "◐",
                    p.secondary,
                    "Darken bench displays",
                    Some(
                        "Turns the waveform generator display off and blanks the oscilloscope channel 4 trace over USB. Recording waits until both instruments verify, and the captured display settings are restored when the recording finishes. LEDs and the scope graticule stay lit."
                            .to_owned(),
                    ),
                    p,
                    toggle_switch(
                        "darken-bench-displays-toggle",
                        "Darken bench displays",
                        "Darkens the waveform generator and blanks oscilloscope channel 4 over USB; recording waits for verification.",
                        p,
                        bench_displays_selected,
                        move |this, cx| this.update_darken_bench_displays(!bench_displays_selected, cx),
                        &*cx,
                    ),
                )),
            )
            .child(
                group_card(developer_id, developer_title, "⌥", p.danger, p)
                    .when(self.highlighted_group == Some(developer_id), |card| {
                        card.border_color(rgb(p.accent))
                    })
                    .child(
                    labelled_row(
                        "⌥",
                        p.danger,
                        "Development metrics",
                        Some(
                            "Telemetry, measurement and raw counters in the capture window."
                                .to_owned(),
                        ),
                        p,
                        toggle_switch(
                            "developer-mode-toggle",
                            "Development metrics",
                            "Reveals telemetry and diagnostic measurements.",
                            p,
                            developer_selected,
                            move |this, cx| this.update_developer_mode(!developer_selected, cx),
                            &*cx,
                        ),
                    ),
                ),
            )
            .child(
                div()
                    .id("settings-status")
                    .debug_selector(|| "settings-status".to_owned())
                    .role(Role::Status)
                    .w_full()
                    .min_w_0()
                    .text_size(rems(crate::ui_design::CAPTION_TEXT_REM))
                    .line_height(rems(crate::ui_design::CAPTION_LINE_HEIGHT_REM))
                    .text_color(rgb(if message_is_error { p.danger } else { p.secondary }))
                    .child(self.status.text()),
            )
    }
}

#[cfg(test)]
#[cfg(test)]
#[path = "settings_source_tests.rs"]
mod source_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use std::sync::atomic::AtomicU64;

    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let sequence = TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("gpui-settings-{}-{sequence}", std::process::id()));
            fs::create_dir(&path).expect("create isolated settings test directory");
            Self(path)
        }

        fn path(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[gpui::test]
    fn mounted_recovery_banner_has_one_error_details_disclosure(cx: &mut TestAppContext) {
        let directory = TestDirectory::new();
        let file_path = directory.path("preferences.conf");
        let shared = Arc::new(Mutex::new(Settings::default()));
        let warning_path = file_path.clone();
        let details = (0..24)
            .map(|line| format!("line {line}: invalid accumulation_ms"))
            .collect::<Vec<_>>()
            .join("\n");
        let (_, window_cx) = cx.add_window_view(move |window, cx| {
            SettingsWindow::new_with_path(
                shared,
                Some((warning_path, details)),
                file_path,
                window,
                cx,
            )
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        assert_eq!(recovery_details_label(false), "Show Error Details");
        assert_eq!(recovery_details_label(true), "Hide Error Details");
        assert!(
            window_cx
                .debug_bounds("settings-recovery-details-toggle")
                .is_some()
        );
        assert!(
            window_cx
                .debug_bounds("settings-recovery-details")
                .is_none()
        );
        let toggle = window_cx
            .debug_bounds("settings-recovery-details-toggle")
            .unwrap();
        window_cx.simulate_click(toggle.center(), gpui::Modifiers::default());
        window_cx.update(|window, app| window.draw(app).clear(app));
        assert!(
            window_cx
                .debug_bounds("settings-recovery-details")
                .is_some()
        );
    }

    #[test]
    fn validates_accumulation_and_destination() {
        let mut value = Settings::default();
        assert!(value.validate().is_ok());
        value.accumulation_ms = 0;
        assert!(value.validate().is_err());
        value.accumulation_ms = MAX_ACCUMULATION_MS + 1;
        assert!(value.validate().is_err());
        value.accumulation_ms = DEFAULT_ACCUMULATION_MS;
        value.output_dir = PathBuf::new();
        assert!(value.validate().is_err());
    }

    #[test]
    fn changed_returns_a_validated_candidate_without_mutating_the_original() {
        let original = Settings::default();
        let changed = original
            .changed(SettingsChanges {
                accumulation_ms: Some(120),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(changed.accumulation_ms, 120);
        assert_eq!(original.accumulation_ms, DEFAULT_ACCUMULATION_MS);
        assert!(
            original
                .changed(SettingsChanges {
                    accumulation_ms: Some(0),
                    ..Default::default()
                })
                .is_err()
        );
        assert_eq!(original.accumulation_ms, DEFAULT_ACCUMULATION_MS);
    }

    #[test]
    fn missing_preferences_are_normal_defaults() {
        let directory = TestDirectory::new();
        let path = directory.path("missing.conf");
        assert!(matches!(Settings::load_outcome_from(&path), Ok(None)));
        assert_eq!(Settings::load_from(&path), None);
    }

    #[test]
    fn malformed_preferences_are_reported_and_never_overwritten_implicitly() {
        let directory = TestDirectory::new();
        let path = directory.path("malformed.conf");
        let original = b"output_dir=%Q\naccumulation_ms=50\nfit_to_window=true\n";
        fs::write(&path, original).expect("write malformed fixture");
        assert!(matches!(
            Settings::load_outcome_from(&path),
            Err(SettingsLoadError::Malformed { .. })
        ));
        assert!(Settings::default().save_to(&path).is_err());
        assert_eq!(
            fs::read(&path).expect("read unchanged preferences"),
            original
        );
    }

    #[test]
    fn invalid_output_path_is_reported_and_preserved_until_explicit_recovery() {
        let directory = TestDirectory::new();
        let path = directory.path("invalid-path.conf");
        let original = b"output_dir=\naccumulation_ms=50\nfit_to_window=true\n";
        fs::write(&path, original).expect("write invalid-path fixture");
        assert!(matches!(
            Settings::load_outcome_from(&path),
            Err(SettingsLoadError::Invalid { .. })
        ));
        assert!(Settings::default().save_to(&path).is_err());
        assert_eq!(
            fs::read(&path).expect("read preserved preferences"),
            original
        );
        let backup = Settings::default()
            .recover_to(&path)
            .expect("explicitly recover preferences");
        assert_eq!(
            fs::read(&backup).expect("read preserved original bytes"),
            original
        );
        assert_eq!(
            Settings::load_outcome_from(&path).expect("load recovered settings"),
            Some(Settings::default())
        );
    }

    #[test]
    fn read_and_write_failures_are_returned_without_touching_unrelated_files() {
        let directory = TestDirectory::new();
        let directory_read = directory.path("settings-directory");
        fs::create_dir(&directory_read).expect("create directory read-error fixture");
        assert!(matches!(
            Settings::load_outcome_from(&directory_read),
            Err(SettingsLoadError::Read { .. })
        ));
        let blocker = directory.path("not-a-directory");
        fs::write(&blocker, b"preserve me").expect("create write-error fixture");
        let target = blocker.join("settings.conf");
        assert!(Settings::default().save_to(&target).is_err());
        assert_eq!(
            fs::read(&blocker).expect("read unchanged blocker"),
            b"preserve me"
        );
    }

    #[cfg(unix)]
    #[test]
    fn permission_denied_preferences_are_preserved_when_platform_enforces_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let directory = TestDirectory::new();
        let path = directory.path("unreadable.conf");
        let original = b"output_dir=/original/location\naccumulation_ms=50\nfit_to_window=true\n";
        fs::write(&path, original).expect("write unreadable-file fixture");
        let mut permissions = fs::metadata(&path)
            .expect("read fixture metadata")
            .permissions();
        permissions.set_mode(0o0);
        fs::set_permissions(&path, permissions).expect("remove fixture read permissions");
        let outcome = Settings::load_outcome_from(&path);
        let save_result = if matches!(&outcome, Err(SettingsLoadError::Read { source, .. }) if source.kind() == io::ErrorKind::PermissionDenied)
        {
            Some(Settings::default().save_to(&path))
        } else {
            None
        };
        let mut restored = fs::metadata(&path)
            .expect("read unreadable fixture metadata")
            .permissions();
        restored.set_mode(0o600);
        fs::set_permissions(&path, restored).expect("restore fixture permissions");
        if let Some(save_result) = save_result {
            eprintln!("Filesystem enforced unreadable settings permissions.");
            assert!(save_result.is_err());
            assert_eq!(
                fs::read(&path).expect("read preserved preferences"),
                original
            );
        } else {
            eprintln!(
                "Filesystem did not enforce unreadable settings permissions; permission-only assertions skipped."
            );
        }
    }

    #[test]
    fn persists_and_reloads_preferences() {
        let path = std::env::temp_dir().join(format!("gpui-settings-{}.conf", std::process::id()));
        let expected = Settings {
            output_dir: PathBuf::from("/tmp/events%\nfixture"),
            accumulation_ms: 120,
            fit_to_window: false,
            window_size: WindowSize::Compact,
            developer_mode: true,
            darken_bench_displays: true,
            ..Default::default()
        };
        expected.save_to(&path).unwrap();
        assert_eq!(Settings::load_from(&path), Some(expected));
        let _ = fs::remove_file(path);
    }

    #[test]
    fn older_preferences_default_to_matching_the_display() {
        let path = std::env::temp_dir().join(format!(
            "gpui-settings-window-size-{}.conf",
            std::process::id()
        ));
        fs::write(
            &path,
            "output_dir=/tmp/events\naccumulation_ms=50\nfit_to_window=true\ndefault_source=camera\n",
        )
        .unwrap();
        let loaded = Settings::load_from(&path).unwrap();
        assert_eq!(loaded.window_size, WindowSize::MatchDisplay);
        assert_eq!(loaded.theme, ThemeMode::Dark);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn playback_shortcuts_round_trip_and_duplicate_configuration_is_rejected() {
        let path = std::env::temp_dir().join(format!(
            "gpui-settings-shortcuts-{}.conf",
            std::process::id()
        ));
        let mut shortcuts = PlaybackShortcuts::default();
        shortcuts
            .replace(PlaybackAction::TogglePlayback, "shift-space")
            .unwrap();
        let stored = Settings {
            playback_shortcuts: shortcuts,
            ..Default::default()
        };
        stored.save_to(&path).unwrap();
        assert_eq!(Settings::load_from(&path), Some(stored));
        let mut reordered = PlaybackShortcuts::default();
        reordered
            .replace(PlaybackAction::JumpStart, "shift-home")
            .unwrap();
        reordered
            .replace(PlaybackAction::TogglePlayback, "home")
            .unwrap();
        let stored = Settings {
            playback_shortcuts: reordered,
            ..Default::default()
        };
        stored.save_to(&path).unwrap();
        assert_eq!(Settings::load_from(&path), Some(stored));
        fs::write(
            &path,
            "output_dir=/tmp/events\naccumulation_ms=50\nfit_to_window=true\nshortcut.jump_start=left\n",
        )
        .unwrap();
        assert!(matches!(
            Settings::load_outcome_from(&path),
            Err(SettingsLoadError::Invalid { .. })
        ));
        let _ = fs::remove_file(path);
    }

    #[test]
    fn theme_round_trips_and_invalid_values_are_rejected() {
        let path =
            std::env::temp_dir().join(format!("gpui-settings-theme-{}.conf", std::process::id()));
        for theme in [ThemeMode::Dark, ThemeMode::Light, ThemeMode::System] {
            let stored = Settings {
                theme,
                ..Default::default()
            };
            stored.save_to(&path).unwrap();
            assert_eq!(Settings::load_from(&path), Some(stored));
        }
        fs::write(
            &path,
            "output_dir=/tmp/events\naccumulation_ms=50\nfit_to_window=true\ntheme=sepia\n",
        )
        .unwrap();
        assert!(matches!(
            Settings::load_outcome_from(&path),
            Err(SettingsLoadError::Malformed { line: 4, .. })
        ));
        let _ = fs::remove_file(path);
    }

    #[test]
    fn invalid_window_size_is_rejected_without_rewriting_the_file() {
        let path = std::env::temp_dir().join(format!(
            "gpui-settings-invalid-window-size-{}.conf",
            std::process::id()
        ));
        let original =
            b"output_dir=/tmp/events\naccumulation_ms=50\nfit_to_window=true\nwindow_size=huge\n";
        fs::write(&path, original).unwrap();
        assert!(matches!(
            Settings::load_outcome_from(&path),
            Err(SettingsLoadError::Malformed { line: 4, .. })
        ));
        assert!(Settings::default().save_to(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn settings_operation_state_rejects_stale_and_busy_transitions() {
        let saving = SettingsStatus::Info("Changes save automatically.".into())
            .begin_save(4)
            .expect("start the first save");
        assert_eq!(saving.begin_recovery(5), Err(SettingsTransitionError::Busy));
        let newer = saving.begin_save(5).expect("supersede the save");
        assert_eq!(
            newer.finish_save(4, Ok(())),
            Err(SettingsTransitionError::Stale)
        );
        assert_eq!(
            SettingsStatus::Saved.finish_save(5, Ok(())),
            Err(SettingsTransitionError::NotSaving)
        );
        assert_eq!(
            newer.finish_save(5, Err("disk is full".into())),
            Ok(SettingsStatus::SaveFailed {
                message: "disk is full".into()
            })
        );

        let recovering = SettingsStatus::Info("Changes save automatically.".into())
            .begin_recovery(6)
            .expect("start recovery");
        assert_eq!(recovering.begin_save(7), Err(SettingsTransitionError::Busy));
        assert_eq!(
            recovering.begin_recovery(7),
            Err(SettingsTransitionError::Busy)
        );
        assert_eq!(
            recovering.finish_recovery(5, Ok(PathBuf::from("/backup"))),
            Err(SettingsTransitionError::Stale)
        );
        let recovered = recovering
            .finish_recovery(6, Ok(PathBuf::from("/backup")))
            .expect("complete recovery");
        assert!(!recovered.is_error());
        assert!(recovered.text().contains("/backup"));
        assert_eq!(
            SettingsStatus::Saved.finish_recovery(8, Err("missing".into())),
            Err(SettingsTransitionError::NotRecovering)
        );
    }

    #[test]
    fn settings_failures_are_typed_errors_with_their_cause() {
        let save = SettingsStatus::SaveFailed {
            message: "permission denied".into(),
        };
        assert!(save.is_error());
        assert!(save.text().contains("permission denied"));
        let recovery = SettingsStatus::RecoveryFailed {
            message: "invalid preferences".into(),
        };
        assert!(recovery.is_error());
        assert!(recovery.text().contains("invalid preferences"));
        assert!(!SettingsStatus::Saved.is_error());
        assert!(!SettingsStatus::Info("Path copied.".into()).is_error());
        assert!(SettingsStatus::Saving { generation: 3 }.is_busy());
        assert!(SettingsStatus::Recovering { generation: 4 }.is_busy());
        assert!(!SettingsStatus::Saved.is_busy());
    }

    fn display_capabilities(
        width: u32,
        height: u32,
    ) -> crate::display_capabilities::DisplayCapabilities {
        crate::display_capabilities::DisplayCapabilities {
            max_fps: 60,
            native_width: width,
            native_height: height,
            visible_width: width,
            visible_height: height,
        }
    }

    #[test]
    fn window_size_presets_clamp_to_the_visible_display() {
        let large_display = display_capabilities(3_456, 2_234);
        assert_eq!(
            WindowSize::MatchDisplay.dimensions(large_display),
            (3_456.0, 2_234.0)
        );
        assert_eq!(
            WindowSize::Large.dimensions(large_display),
            (1_440.0, 900.0)
        );
        let small_display = display_capabilities(1_024, 700);
        assert_eq!(
            WindowSize::Large.dimensions(small_display),
            (1_024.0, 700.0)
        );
        assert_eq!(
            WindowSize::Compact.dimensions(small_display),
            (1_024.0, 700.0)
        );
    }
}
