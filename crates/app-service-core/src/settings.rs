use std::collections::BTreeSet;

use crate::hardware::HardwareRequirements;

pub const MIN_ACCUMULATION_MS: u32 = 1;
pub const MAX_ACCUMULATION_MS: u32 = 2_000;
pub const DEFAULT_ACCUMULATION_MS: u32 = 50;

const KEYSTROKE_PARSE_EXPECTED_MESSAGE: &str = "Expected a sequence of modifiers (`ctrl`, `alt`, `shift`, `fn`, `cmd`, `super`, or `win`) followed by a key, separated by `-`.";
const CONFIG_SHORTCUT_PREFIX: &str = "shortcut.";
const DEFAULT_OUTPUT_DIR: &str = "recordings";

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ShortcutError {
    #[error("Invalid keystroke \"{keystroke}\". {KEYSTROKE_PARSE_EXPECTED_MESSAGE}")]
    InvalidKeystroke { keystroke: String },
    #[error("Enter a shortcut.")]
    EmptyBinding,
    #[error("Add a non-modifier key to the shortcut.")]
    ModifierOnly,
    #[error("{key} is not a supported shortcut key.")]
    UnsupportedKey { key: String },
    #[error("{} needs a shortcut.", .action.label())]
    ActionMissingBinding { action: PlaybackAction },
    #[error("{binding} is assigned more than once.")]
    DuplicateBinding { binding: String },
    #[error("invalid escape \\{character}")]
    InvalidEscape { character: char },
    #[error("trailing escape")]
    TrailingEscape,
    #[error("shortcut slot is unavailable for {action:?}")]
    ActionSlotUnavailable { action: PlaybackAction },
}

impl ShortcutError {
    pub const fn is_retryable(&self) -> bool {
        false
    }

    pub fn contains(&self, needle: &str) -> bool {
        self.to_string().contains(needle)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct KeyModifiers {
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
    pub platform: bool,
    pub function: bool,
}

impl KeyModifiers {
    pub const NONE: Self = Self {
        control: false,
        alt: false,
        shift: false,
        platform: false,
        function: false,
    };
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShortcutKey {
    key: String,
    modifiers: KeyModifiers,
}

impl ShortcutKey {
    pub fn new(key: &str, modifiers: KeyModifiers) -> Self {
        Self {
            key: key.to_owned(),
            modifiers,
        }
    }

    pub fn parse(source: &str) -> Result<Self, ShortcutError> {
        let invalid = || ShortcutError::InvalidKeystroke {
            keystroke: source.to_owned(),
        };
        let mut modifiers = KeyModifiers::NONE;
        let mut key = None;
        let mut components = source.split('-').peekable();
        while let Some(component) = components.next() {
            if component.eq_ignore_ascii_case("ctrl") {
                modifiers.control = true;
                continue;
            }
            if component.eq_ignore_ascii_case("alt") {
                modifiers.alt = true;
                continue;
            }
            if component.eq_ignore_ascii_case("shift") {
                modifiers.shift = true;
                continue;
            }
            if component.eq_ignore_ascii_case("fn") {
                modifiers.function = true;
                continue;
            }
            if component.eq_ignore_ascii_case("secondary") {
                modifiers.platform = true;
                continue;
            }
            if component.eq_ignore_ascii_case("cmd")
                || component.eq_ignore_ascii_case("super")
                || component.eq_ignore_ascii_case("win")
            {
                modifiers.platform = true;
                continue;
            }
            let mut key_str = component.to_owned();
            if let Some(next) = components.peek() {
                if next.is_empty() && source.ends_with('-') {
                    key = Some(String::from("-"));
                    break;
                } else if next.len() > 1 && next.starts_with('>') {
                    key = Some(key_str);
                    components.next();
                } else {
                    return Err(invalid());
                }
                continue;
            }
            if component.len() == 1
                && component
                    .as_bytes()
                    .first()
                    .is_some_and(|byte| byte.is_ascii_uppercase())
            {
                modifiers.shift = true;
                key_str.make_ascii_lowercase();
            } else {
                key_str.make_ascii_lowercase();
            }
            key = Some(key_str);
        }
        let key = key.or_else(|| {
            if modifiers.shift {
                modifiers.shift = false;
                Some("shift".to_owned())
            } else if modifiers.control {
                modifiers.control = false;
                Some("control".to_owned())
            } else if modifiers.alt {
                modifiers.alt = false;
                Some("alt".to_owned())
            } else if modifiers.platform {
                modifiers.platform = false;
                Some("platform".to_owned())
            } else if modifiers.function {
                modifiers.function = false;
                Some("function".to_owned())
            } else {
                None
            }
        });
        let key = key.ok_or_else(invalid)?;
        Ok(Self { key, modifiers })
    }

    pub fn matches(&self, typed: &ShortcutKey) -> bool {
        normalized_key(&self.key) == normalized_key(&typed.key) && self.modifiers == typed.modifiers
    }

    pub fn config_binding(&self) -> String {
        let mut parts = Vec::new();
        if self.modifiers.control {
            parts.push("ctrl".to_owned());
        }
        if self.modifiers.alt {
            parts.push("alt".to_owned());
        }
        if self.modifiers.shift {
            parts.push("shift".to_owned());
        }
        if self.modifiers.platform {
            parts.push("cmd".to_owned());
        }
        if self.modifiers.function {
            parts.push("fn".to_owned());
        }
        parts.push(normalized_key(&self.key));
        parts.join("-")
    }

    pub fn display_label(&self) -> String {
        let mut display = String::new();
        if self.modifiers.control {
            display.push('^');
        }
        if self.modifiers.alt {
            display.push('⌥');
        }
        if self.modifiers.platform {
            display.push('⌘');
        }
        if self.modifiers.shift {
            display.push('⇧');
        }
        display.push_str(&display_key(&self.key));
        if self.key == "space"
            && let Some(prefix) = display.strip_suffix("space")
        {
            return format!("{prefix}Space");
        }
        display
    }
}

fn display_key(key: &str) -> String {
    match key {
        "backspace" => "⌫".to_owned(),
        "up" => "↑".to_owned(),
        "down" => "↓".to_owned(),
        "left" => "←".to_owned(),
        "right" => "→".to_owned(),
        "tab" => "⇥".to_owned(),
        "escape" => "⎋".to_owned(),
        "shift" => "⇧".to_owned(),
        "control" => "⌃".to_owned(),
        "alt" => "⌥".to_owned(),
        "platform" => "⌘".to_owned(),
        key if key.len() == 1 => key
            .chars()
            .next()
            .map(|character| character.to_ascii_uppercase())
            .unwrap_or_default()
            .to_string(),
        key => key.to_owned(),
    }
}

pub fn normalize_binding(value: &str) -> Result<String, ShortcutError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(ShortcutError::EmptyBinding);
    }
    let keystroke = ShortcutKey::parse(trimmed)?;
    if is_modifier_key(&keystroke.key) {
        return Err(ShortcutError::ModifierOnly);
    }
    if !valid_key(&keystroke.key) {
        return Err(ShortcutError::UnsupportedKey { key: keystroke.key });
    }
    Ok(keystroke.config_binding())
}

pub fn binding_label(value: &str) -> String {
    match ShortcutKey::parse(value) {
        Ok(keystroke) => keystroke.display_label(),
        Err(_) => value.to_owned(),
    }
}

pub fn is_modifier_key(key: &str) -> bool {
    matches!(
        key,
        "shift" | "control" | "alt" | "cmd" | "super" | "win" | "fn"
    )
}

fn valid_key(key: &str) -> bool {
    key.chars().count() == 1
        || matches!(
            key,
            "space"
                | "tab"
                | "enter"
                | "escape"
                | "backspace"
                | "delete"
                | "insert"
                | "home"
                | "end"
                | "pageup"
                | "pagedown"
                | "up"
                | "down"
                | "left"
                | "right"
        )
        || key
            .strip_prefix('f')
            .and_then(|number| number.parse::<u8>().ok())
            .is_some_and(|number| (1..=35).contains(&number))
}

fn normalized_key(key: &str) -> String {
    if key == " " {
        "space".to_owned()
    } else {
        key.to_ascii_lowercase()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PlaybackAction {
    TogglePlayback,
    SeekBackward,
    SeekForward,
    SeekBackwardLong,
    SeekForwardLong,
    StepBackward,
    StepForward,
    JumpStart,
    JumpEnd,
    SpeedDown,
    SpeedUp,
    ToggleLoop,
    SetInPoint,
    SetOutPoint,
    ClearRange,
}

pub const PLAYBACK_ACTIONS: [PlaybackAction; 15] = [
    PlaybackAction::TogglePlayback,
    PlaybackAction::SeekBackward,
    PlaybackAction::SeekForward,
    PlaybackAction::SeekBackwardLong,
    PlaybackAction::SeekForwardLong,
    PlaybackAction::StepBackward,
    PlaybackAction::StepForward,
    PlaybackAction::JumpStart,
    PlaybackAction::JumpEnd,
    PlaybackAction::SpeedDown,
    PlaybackAction::SpeedUp,
    PlaybackAction::ToggleLoop,
    PlaybackAction::SetInPoint,
    PlaybackAction::SetOutPoint,
    PlaybackAction::ClearRange,
];

impl PlaybackAction {
    pub const fn label(self) -> &'static str {
        match self {
            Self::TogglePlayback => "Play / pause",
            Self::SeekBackward => "Seek back 5 s",
            Self::SeekForward => "Seek forward 5 s",
            Self::SeekBackwardLong => "Seek back 10 s",
            Self::SeekForwardLong => "Seek forward 10 s",
            Self::StepBackward => "Step back one event",
            Self::StepForward => "Step forward one event",
            Self::JumpStart => "Jump to start",
            Self::JumpEnd => "Jump to end",
            Self::SpeedDown => "Slower playback",
            Self::SpeedUp => "Faster playback",
            Self::ToggleLoop => "Toggle loop playback",
            Self::SetInPoint => "Set loop In point",
            Self::SetOutPoint => "Set loop Out point",
            Self::ClearRange => "Clear loop range",
        }
    }

    pub const fn config_key(self) -> &'static str {
        match self {
            Self::TogglePlayback => "toggle_playback",
            Self::SeekBackward => "seek_backward",
            Self::SeekForward => "seek_forward",
            Self::SeekBackwardLong => "seek_backward_long",
            Self::SeekForwardLong => "seek_forward_long",
            Self::StepBackward => "step_backward",
            Self::StepForward => "step_forward",
            Self::JumpStart => "jump_start",
            Self::JumpEnd => "jump_end",
            Self::SpeedDown => "speed_down",
            Self::SpeedUp => "speed_up",
            Self::ToggleLoop => "toggle_loop",
            Self::SetInPoint => "set_in_point",
            Self::SetOutPoint => "set_out_point",
            Self::ClearRange => "clear_range",
        }
    }

    pub fn from_config_key(value: &str) -> Option<Self> {
        PLAYBACK_ACTIONS
            .into_iter()
            .find(|action| action.config_key() == value)
    }

    pub const fn index(self) -> usize {
        match self {
            Self::TogglePlayback => 0,
            Self::SeekBackward => 1,
            Self::SeekForward => 2,
            Self::SeekBackwardLong => 3,
            Self::SeekForwardLong => 4,
            Self::StepBackward => 5,
            Self::StepForward => 6,
            Self::JumpStart => 7,
            Self::JumpEnd => 8,
            Self::SpeedDown => 9,
            Self::SpeedUp => 10,
            Self::ToggleLoop => 11,
            Self::SetInPoint => 12,
            Self::SetOutPoint => 13,
            Self::ClearRange => 14,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaybackShortcuts {
    bindings: [Vec<String>; PLAYBACK_ACTIONS.len()],
}

const fn default_bindings(action: PlaybackAction) -> &'static [&'static str] {
    match action {
        PlaybackAction::TogglePlayback => &["space", "k"],
        PlaybackAction::SeekBackward => &["left"],
        PlaybackAction::SeekForward => &["right"],
        PlaybackAction::SeekBackwardLong => &["j"],
        PlaybackAction::SeekForwardLong => &["l"],
        PlaybackAction::StepBackward => &[","],
        PlaybackAction::StepForward => &["."],
        PlaybackAction::JumpStart => &["home"],
        PlaybackAction::JumpEnd => &["end"],
        PlaybackAction::SpeedDown => &["<"],
        PlaybackAction::SpeedUp => &[">"],
        PlaybackAction::ToggleLoop => &["shift-l"],
        PlaybackAction::SetInPoint => &["i"],
        PlaybackAction::SetOutPoint => &["o"],
        PlaybackAction::ClearRange => &["shift-o"],
    }
}

impl Default for PlaybackShortcuts {
    fn default() -> Self {
        let bindings = std::array::from_fn(|index| match PLAYBACK_ACTIONS.get(index).copied() {
            Some(action) => default_bindings(action)
                .iter()
                .map(|binding| (*binding).to_owned())
                .collect(),
            None => Vec::new(),
        });
        Self { bindings }
    }
}

impl PlaybackShortcuts {
    pub fn bindings(&self, action: PlaybackAction) -> &[String] {
        self.bindings
            .get(action.index())
            .map_or(&[], Vec::as_slice)
    }

    pub fn set_bindings(
        &mut self,
        action: PlaybackAction,
        bindings: Vec<String>,
    ) -> Result<(), ShortcutError> {
        let mut candidate = self.clone();
        candidate.set_bindings_for_load(action, bindings)?;
        candidate.validate()?;
        *self = candidate;
        Ok(())
    }

    pub fn set_bindings_for_load(
        &mut self,
        action: PlaybackAction,
        bindings: Vec<String>,
    ) -> Result<(), ShortcutError> {
        let normalized = bindings
            .into_iter()
            .map(|binding| normalize_binding(&binding))
            .collect::<Result<Vec<_>, _>>()?;
        let Some(slot) = self.bindings.get_mut(action.index()) else {
            return Err(ShortcutError::ActionSlotUnavailable { action });
        };
        *slot = normalized;
        Ok(())
    }

    pub fn replace(&mut self, action: PlaybackAction, binding: &str) -> Result<(), ShortcutError> {
        self.set_bindings(action, vec![binding.to_owned()])
    }

    pub fn validate(&self) -> Result<(), ShortcutError> {
        let mut seen: Vec<(String, PlaybackAction)> = Vec::new();
        for action in PLAYBACK_ACTIONS {
            let bindings = self.bindings(action);
            if bindings.is_empty() {
                return Err(ShortcutError::ActionMissingBinding { action });
            }
            for binding in bindings {
                let normalized = normalize_binding(binding)?;
                if seen.iter().any(|(existing, _)| existing == &normalized) {
                    return Err(ShortcutError::DuplicateBinding {
                        binding: binding_label(&normalized),
                    });
                }
                seen.push((normalized, action));
            }
        }
        Ok(())
    }

    pub fn action_for_key(&self, typed: &ShortcutKey) -> Option<PlaybackAction> {
        PLAYBACK_ACTIONS.into_iter().find(|action| {
            self.bindings(*action).iter().any(|binding| {
                ShortcutKey::parse(binding).is_ok_and(|parsed| parsed.matches(typed))
            })
        })
    }

    pub fn display_bindings(&self, action: PlaybackAction) -> String {
        self.bindings(action)
            .iter()
            .map(|binding| binding_label(binding))
            .collect::<Vec<_>>()
            .join(" or ")
    }

    pub fn config_pairs(&self) -> Vec<(String, String)> {
        PLAYBACK_ACTIONS
            .into_iter()
            .map(|action| {
                (
                    format!("{CONFIG_SHORTCUT_PREFIX}{}", action.config_key()),
                    self.bindings(action).join(";"),
                )
            })
            .collect()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeMode {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "system" => Some(Self::System),
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }

    pub const fn config_value(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DefaultSource {
    #[default]
    Camera,
    Synthetic,
    Replay,
}

impl DefaultSource {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "camera" => Some(Self::Camera),
            "synthetic" => Some(Self::Synthetic),
            "replay" => Some(Self::Replay),
            _ => None,
        }
    }

    pub const fn config_value(self) -> &'static str {
        match self {
            Self::Camera => "camera",
            Self::Synthetic => "synthetic",
            Self::Replay => "replay",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WindowSize {
    #[default]
    MatchDisplay,
    Large,
    Medium,
    Compact,
}

impl WindowSize {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "match_display" => Some(Self::MatchDisplay),
            "large" => Some(Self::Large),
            "medium" => Some(Self::Medium),
            "compact" => Some(Self::Compact),
            _ => None,
        }
    }

    pub const fn config_value(self) -> &'static str {
        match self {
            Self::MatchDisplay => "match_display",
            Self::Large => "large",
            Self::Medium => "medium",
            Self::Compact => "compact",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub output_dir: String,
    pub accumulation_ms: u32,
    pub theme: ThemeMode,
    pub default_source: DefaultSource,
    pub window_size: WindowSize,
    pub voice_commands: bool,
    pub developer_mode: bool,
    pub darken_bench_displays: bool,
    pub auto_setup_bench: bool,
    pub auto_setup_camera_connect: bool,
    pub auto_setup_hot_pixel_calibration: bool,
    pub auto_setup_wavegen: bool,
    pub auto_setup_scope: bool,
    pub playback_shortcuts: PlaybackShortcuts,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            output_dir: DEFAULT_OUTPUT_DIR.to_owned(),
            accumulation_ms: DEFAULT_ACCUMULATION_MS,
            theme: ThemeMode::Dark,
            default_source: DefaultSource::Camera,
            window_size: WindowSize::MatchDisplay,
            voice_commands: true,
            developer_mode: false,
            darken_bench_displays: false,
            auto_setup_bench: false,
            auto_setup_camera_connect: true,
            auto_setup_hot_pixel_calibration: false,
            auto_setup_wavegen: true,
            auto_setup_scope: true,
            playback_shortcuts: PlaybackShortcuts::default(),
        }
    }
}

impl Settings {
    pub fn validate(&self) -> Result<(), SettingsError> {
        if !(MIN_ACCUMULATION_MS..=MAX_ACCUMULATION_MS).contains(&self.accumulation_ms) {
            return Err(SettingsError::AccumulationOutOfRange(self.accumulation_ms));
        }
        let output = self.output_dir.trim();
        if output.is_empty() {
            return Err(SettingsError::EmptyOutputDirectory);
        }
        if output.contains('\n') || output.contains('\r') || output.contains('\0') {
            return Err(SettingsError::InvalidOutputDirectory);
        }
        self.playback_shortcuts
            .validate()
            .map_err(|source| SettingsError::PlaybackShortcuts { source })?;
        Ok(())
    }

    pub const fn hardware_requirements(&self) -> HardwareRequirements {
        HardwareRequirements::new(
            self.auto_setup_camera_connect,
            self.auto_setup_bench && self.auto_setup_hot_pixel_calibration,
            self.darken_bench_displays,
            self.auto_setup_bench,
            self.auto_setup_wavegen,
            self.auto_setup_scope,
        )
    }

    pub fn recording_preparation_enabled(&self) -> bool {
        self.hardware_requirements().recording_preparation_enabled()
    }

    pub fn apply_commands(&self, commands: &[SettingsCommand]) -> Result<Self, SettingsError> {
        let mut candidate = self.clone();
        for command in commands {
            candidate.apply_in_place(command)?;
        }
        candidate.validate()?;
        Ok(candidate)
    }

    fn apply_in_place(&mut self, command: &SettingsCommand) -> Result<(), SettingsError> {
        match command {
            SettingsCommand::SetOutputDir(value) => self.output_dir = value.clone(),
            SettingsCommand::SetAccumulationMs(value) => self.accumulation_ms = *value,
            SettingsCommand::SetTheme(value) => self.theme = *value,
            SettingsCommand::SetDefaultSource(value) => self.default_source = *value,
            SettingsCommand::SetWindowSize(value) => self.window_size = *value,
            SettingsCommand::SetVoiceCommands(value) => self.voice_commands = *value,
            SettingsCommand::SetDeveloperMode(value) => self.developer_mode = *value,
            SettingsCommand::SetDarkenBenchDisplays(value) => self.darken_bench_displays = *value,
            SettingsCommand::SetAutoSetupBench(value) => self.auto_setup_bench = *value,
            SettingsCommand::SetAutoSetupCameraConnect(value) => {
                self.auto_setup_camera_connect = *value
            }
            SettingsCommand::SetAutoSetupHotPixelCalibration(value) => {
                self.auto_setup_hot_pixel_calibration = *value
            }
            SettingsCommand::SetAutoSetupWavegen(value) => self.auto_setup_wavegen = *value,
            SettingsCommand::SetAutoSetupScope(value) => self.auto_setup_scope = *value,
            SettingsCommand::SetPlaybackShortcuts(value) => {
                value
                    .validate()
                    .map_err(|source| SettingsError::PlaybackShortcuts { source })?;
                self.playback_shortcuts = (**value).clone();
            }
            SettingsCommand::ReplaceShortcut { action, binding } => {
                self.playback_shortcuts
                    .replace(*action, binding)
                    .map_err(|source| SettingsError::PlaybackShortcuts { source })?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsCommand {
    SetOutputDir(String),
    SetAccumulationMs(u32),
    SetTheme(ThemeMode),
    SetDefaultSource(DefaultSource),
    SetWindowSize(WindowSize),
    SetVoiceCommands(bool),
    SetDeveloperMode(bool),
    SetDarkenBenchDisplays(bool),
    SetAutoSetupBench(bool),
    SetAutoSetupCameraConnect(bool),
    SetAutoSetupHotPixelCalibration(bool),
    SetAutoSetupWavegen(bool),
    SetAutoSetupScope(bool),
    SetPlaybackShortcuts(Box<PlaybackShortcuts>),
    ReplaceShortcut {
        action: PlaybackAction,
        binding: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SettingsError {
    #[error("output destination cannot be empty")]
    EmptyOutputDirectory,
    #[error("output destination contains an invalid character")]
    InvalidOutputDirectory,
    #[error("preview accumulation {0} ms is outside {MIN_ACCUMULATION_MS}..={MAX_ACCUMULATION_MS}")]
    AccumulationOutOfRange(u32),
    #[error("{source}")]
    PlaybackShortcuts {
        #[source]
        source: ShortcutError,
    },
}

impl SettingsError {
    pub const fn is_retryable(&self) -> bool {
        false
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsIssue {
    UnknownKey {
        line: usize,
        key: String,
    },
    LegacyKey {
        line: usize,
        from: String,
        to: String,
    },
    InvalidValue {
        line: usize,
        key: String,
        value: String,
    },
    InvalidShortcut {
        key: String,
        reason: String,
    },
    MalformedLine {
        line: usize,
    },
    DuplicateKey {
        line: usize,
        key: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsLoadOutcome {
    pub settings: Settings,
    pub issues: Vec<SettingsIssue>,
    pub recovered_corrupt: bool,
}

impl SettingsLoadOutcome {
    pub fn clean(&self) -> bool {
        self.issues.is_empty() && !self.recovered_corrupt
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SettingsStorageError {
    #[error("could not read settings: {source}")]
    Read {
        #[source]
        source: Box<dyn std::error::Error + Send + Sync + 'static>,
    },
    #[error("could not write settings: {source}")]
    Write {
        #[source]
        source: Box<dyn std::error::Error + Send + Sync + 'static>,
    },
}

impl SettingsStorageError {
    pub fn read(source: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::Read {
            source: Box::new(source),
        }
    }

    pub fn write(source: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::Write {
            source: Box::new(source),
        }
    }

    pub const fn is_retryable(&self) -> bool {
        match self {
            Self::Read { .. } | Self::Write { .. } => true,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SettingsSaveError {
    #[error("{0}")]
    Invalid(#[source] SettingsError),
    #[error("{0}")]
    Storage(#[source] SettingsStorageError),
}

impl SettingsSaveError {
    pub const fn is_retryable(&self) -> bool {
        match self {
            Self::Invalid(error) => error.is_retryable(),
            Self::Storage(error) => error.is_retryable(),
        }
    }
}

pub trait SettingsStorage {
    fn read(&self) -> Result<Option<String>, SettingsStorageError>;

    fn write_atomic(&self, content: &str) -> Result<(), SettingsStorageError>;
}

pub fn escape_setting_value(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\0' => escaped.push_str("\\0"),
            _ => escaped.push(character),
        }
    }
    escaped
}

pub fn unescape_setting_value(value: &str) -> Result<String, ShortcutError> {
    let mut unescaped = String::with_capacity(value.len());
    let mut characters = value.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            unescaped.push(character);
            continue;
        }
        match characters.next() {
            Some('\\') => unescaped.push('\\'),
            Some('n') => unescaped.push('\n'),
            Some('r') => unescaped.push('\r'),
            Some('0') => unescaped.push('\0'),
            Some(other) => return Err(ShortcutError::InvalidEscape { character: other }),
            None => return Err(ShortcutError::TrailingEscape),
        }
    }
    Ok(unescaped)
}

pub fn render_settings(settings: &Settings) -> String {
    let mut output = String::new();
    output.push_str("output_dir=");
    output.push_str(&escape_setting_value(&settings.output_dir));
    output.push('\n');
    output.push_str(&format!("accumulation_ms={}\n", settings.accumulation_ms));
    output.push_str(&format!("theme={}\n", settings.theme.config_value()));
    output.push_str(&format!(
        "default_source={}\n",
        settings.default_source.config_value()
    ));
    output.push_str(&format!(
        "window_size={}\n",
        settings.window_size.config_value()
    ));
    output.push_str(&format!("voice_commands={}\n", settings.voice_commands));
    output.push_str(&format!("developer_mode={}\n", settings.developer_mode));
    output.push_str(&format!(
        "darken_bench_displays={}\n",
        settings.darken_bench_displays
    ));
    output.push_str(&format!("auto_setup_bench={}\n", settings.auto_setup_bench));
    output.push_str(&format!(
        "auto_setup_camera_connect={}\n",
        settings.auto_setup_camera_connect
    ));
    output.push_str(&format!(
        "auto_setup_hot_pixel_calibration={}\n",
        settings.auto_setup_hot_pixel_calibration
    ));
    output.push_str(&format!(
        "auto_setup_wavegen={}\n",
        settings.auto_setup_wavegen
    ));
    output.push_str(&format!("auto_setup_scope={}\n", settings.auto_setup_scope));
    for (key, value) in settings.playback_shortcuts.config_pairs() {
        output.push_str(&format!("{key}={value}\n"));
    }
    output
}

fn legacy_key(key: &str) -> Option<&'static str> {
    match key {
        "auto_connect_camera" => Some("auto_setup_camera_connect"),
        "calibrate_hot_pixels" => Some("auto_setup_hot_pixel_calibration"),
        "darken_displays" => Some("darken_bench_displays"),
        _ => None,
    }
}

fn parse_bool(value: &str) -> Option<bool> {
    match value {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

pub fn parse_settings(text: &str) -> SettingsLoadOutcome {
    let mut settings = Settings::default();
    let mut issues = Vec::new();
    let mut recovered_corrupt = false;
    let mut seen_keys = BTreeSet::new();
    let mut shortcuts_touched = false;
    let mut shortcuts_valid = true;
    for (index, raw_line) in text.lines().enumerate() {
        let line = index + 1;
        if raw_line.contains('\0') {
            recovered_corrupt = true;
            issues.push(SettingsIssue::MalformedLine { line });
            continue;
        }
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((raw_key, raw_value)) = trimmed.split_once('=') else {
            recovered_corrupt = true;
            issues.push(SettingsIssue::MalformedLine { line });
            continue;
        };
        let key = raw_key.trim();
        let value = raw_value.trim();
        if key.is_empty() {
            recovered_corrupt = true;
            issues.push(SettingsIssue::MalformedLine { line });
            continue;
        }
        let key = match legacy_key(key) {
            Some(mapped) => {
                issues.push(SettingsIssue::LegacyKey {
                    line,
                    from: key.to_owned(),
                    to: mapped.to_owned(),
                });
                mapped
            }
            None => key,
        };
        if !seen_keys.insert(key.to_owned()) {
            issues.push(SettingsIssue::DuplicateKey {
                line,
                key: key.to_owned(),
            });
        }
        if let Some(action_key) = key.strip_prefix(CONFIG_SHORTCUT_PREFIX) {
            shortcuts_touched = true;
            let Some(action) = PlaybackAction::from_config_key(action_key) else {
                issues.push(SettingsIssue::UnknownKey {
                    line,
                    key: key.to_owned(),
                });
                continue;
            };
            if value.is_empty() {
                shortcuts_valid = false;
                issues.push(SettingsIssue::InvalidShortcut {
                    key: key.to_owned(),
                    reason: "shortcut needs at least one binding".to_owned(),
                });
                continue;
            }
            let bindings = value.split(';').map(str::to_owned).collect::<Vec<_>>();
            if let Err(reason) = settings
                .playback_shortcuts
                .set_bindings_for_load(action, bindings)
            {
                shortcuts_valid = false;
                issues.push(SettingsIssue::InvalidShortcut {
                    key: key.to_owned(),
                    reason: reason.to_string(),
                });
            }
            continue;
        }
        match key {
            "output_dir" => match unescape_setting_value(value) {
                Ok(decoded) => settings.output_dir = decoded,
                Err(reason) => issues.push(SettingsIssue::InvalidValue {
                    line,
                    key: key.to_owned(),
                    value: reason.to_string(),
                }),
            },
            "accumulation_ms" => match value.parse::<u32>() {
                Ok(parsed) if (MIN_ACCUMULATION_MS..=MAX_ACCUMULATION_MS).contains(&parsed) => {
                    settings.accumulation_ms = parsed;
                }
                _ => issues.push(SettingsIssue::InvalidValue {
                    line,
                    key: key.to_owned(),
                    value: value.to_owned(),
                }),
            },
            "theme" => match ThemeMode::parse(value) {
                Some(parsed) => settings.theme = parsed,
                None => issues.push(SettingsIssue::InvalidValue {
                    line,
                    key: key.to_owned(),
                    value: value.to_owned(),
                }),
            },
            "default_source" => match DefaultSource::parse(value) {
                Some(parsed) => settings.default_source = parsed,
                None => issues.push(SettingsIssue::InvalidValue {
                    line,
                    key: key.to_owned(),
                    value: value.to_owned(),
                }),
            },
            "window_size" => match WindowSize::parse(value) {
                Some(parsed) => settings.window_size = parsed,
                None => issues.push(SettingsIssue::InvalidValue {
                    line,
                    key: key.to_owned(),
                    value: value.to_owned(),
                }),
            },
            "voice_commands"
            | "developer_mode"
            | "darken_bench_displays"
            | "auto_setup_bench"
            | "auto_setup_camera_connect"
            | "auto_setup_hot_pixel_calibration"
            | "auto_setup_wavegen"
            | "auto_setup_scope" => match parse_bool(value) {
                Some(parsed) => match key {
                    "voice_commands" => settings.voice_commands = parsed,
                    "developer_mode" => settings.developer_mode = parsed,
                    "darken_bench_displays" => settings.darken_bench_displays = parsed,
                    "auto_setup_bench" => settings.auto_setup_bench = parsed,
                    "auto_setup_camera_connect" => settings.auto_setup_camera_connect = parsed,
                    "auto_setup_hot_pixel_calibration" => {
                        settings.auto_setup_hot_pixel_calibration = parsed
                    }
                    "auto_setup_wavegen" => settings.auto_setup_wavegen = parsed,
                    "auto_setup_scope" => settings.auto_setup_scope = parsed,
                    _ => {}
                },
                None => issues.push(SettingsIssue::InvalidValue {
                    line,
                    key: key.to_owned(),
                    value: value.to_owned(),
                }),
            },
            _ => issues.push(SettingsIssue::UnknownKey {
                line,
                key: key.to_owned(),
            }),
        }
    }
    if shortcuts_touched && (!shortcuts_valid || settings.playback_shortcuts.validate().is_err()) {
        settings.playback_shortcuts = PlaybackShortcuts::default();
        issues.push(SettingsIssue::InvalidShortcut {
            key: "playback_shortcuts".to_owned(),
            reason: "shortcut configuration was invalid and reset to defaults".to_owned(),
        });
    }
    if settings.validate().is_err() {
        if settings.output_dir.trim().is_empty()
            || settings.output_dir.contains('\n')
            || settings.output_dir.contains('\r')
            || settings.output_dir.contains('\0')
        {
            settings.output_dir = DEFAULT_OUTPUT_DIR.to_owned();
            issues.push(SettingsIssue::InvalidValue {
                line: 0,
                key: "output_dir".to_owned(),
                value: "invalid value was reset to defaults".to_owned(),
            });
        }
        if settings.validate().is_err() {
            settings.playback_shortcuts = PlaybackShortcuts::default();
            issues.push(SettingsIssue::InvalidShortcut {
                key: "playback_shortcuts".to_owned(),
                reason: "shortcut configuration was invalid and reset to defaults".to_owned(),
            });
        }
    }
    SettingsLoadOutcome {
        settings,
        issues,
        recovered_corrupt,
    }
}

pub fn load_settings<S: SettingsStorage>(
    storage: &S,
) -> Result<SettingsLoadOutcome, SettingsStorageError> {
    match storage.read()? {
        Some(text) => Ok(parse_settings(&text)),
        None => Ok(SettingsLoadOutcome {
            settings: Settings::default(),
            issues: Vec::new(),
            recovered_corrupt: false,
        }),
    }
}

pub fn save_settings<S: SettingsStorage>(
    storage: &S,
    settings: &Settings,
) -> Result<(), SettingsSaveError> {
    settings.validate().map_err(SettingsSaveError::Invalid)?;
    let rendered = render_settings(settings);
    storage
        .write_atomic(&rendered)
        .map_err(SettingsSaveError::Storage)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsPolicy {
    settings: Settings,
    revision: u64,
}

impl SettingsPolicy {
    pub fn new(settings: Settings) -> Self {
        Self {
            settings,
            revision: 1,
        }
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub const fn revision(&self) -> u64 {
        self.revision
    }

    pub fn apply(&mut self, commands: &[SettingsCommand]) -> Result<u64, SettingsError> {
        let next = self.settings.apply_commands(commands)?;
        self.settings = next;
        self.revision = self.revision.wrapping_add(1).max(1);
        Ok(self.revision)
    }

    pub fn replace(&mut self, settings: Settings) -> u64 {
        self.settings = settings;
        self.revision = self.revision.wrapping_add(1).max(1);
        self.revision
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DefaultSource, KeyModifiers, PlaybackAction, PlaybackShortcuts, Settings, SettingsCommand,
        SettingsError, SettingsIssue, SettingsPolicy, SettingsSaveError, SettingsStorage,
        SettingsStorageError, ShortcutKey, ThemeMode, WindowSize, binding_label, load_settings,
        normalize_binding, parse_settings, render_settings, save_settings,
    };
    use std::cell::RefCell;

    struct MemoryStorage {
        value: RefCell<Option<String>>,
        fail_read: bool,
        fail_write: bool,
        writes: RefCell<Vec<String>>,
    }

    impl MemoryStorage {
        fn new(value: Option<&str>) -> Self {
            Self {
                value: RefCell::new(value.map(str::to_owned)),
                fail_read: false,
                fail_write: false,
                writes: RefCell::new(Vec::new()),
            }
        }
    }

    #[derive(Debug, thiserror::Error)]
    #[error("{message}")]
    struct MemoryStorageError {
        message: &'static str,
    }

    impl SettingsStorage for MemoryStorage {
        fn read(&self) -> Result<Option<String>, SettingsStorageError> {
            if self.fail_read {
                return Err(SettingsStorageError::read(MemoryStorageError {
                    message: "unreadable",
                }));
            }
            Ok(self.value.borrow().clone())
        }

        fn write_atomic(&self, content: &str) -> Result<(), SettingsStorageError> {
            if self.fail_write {
                return Err(SettingsStorageError::write(MemoryStorageError {
                    message: "disk full",
                }));
            }
            self.writes.borrow_mut().push(content.to_owned());
            *self.value.borrow_mut() = Some(content.to_owned());
            Ok(())
        }
    }

    #[test]
    fn shortcut_binding_parsing_and_defaults_match_playback_policy() {
        let mut shortcuts = PlaybackShortcuts::default();
        assert_eq!(
            shortcuts.bindings(PlaybackAction::TogglePlayback).to_vec(),
            vec!["space".to_owned(), "k".to_owned()]
        );
        assert_eq!(
            shortcuts.bindings(PlaybackAction::SeekBackward).to_vec(),
            vec!["left".to_owned()]
        );
        assert_eq!(super::PLAYBACK_ACTIONS.len(), 15);
        assert_eq!(
            shortcuts.action_for_key(&ShortcutKey::new("space", KeyModifiers::NONE)),
            Some(PlaybackAction::TogglePlayback)
        );
        assert_eq!(
            shortcuts.action_for_key(&ShortcutKey::new(
                "space",
                KeyModifiers {
                    shift: true,
                    ..KeyModifiers::NONE
                }
            )),
            None
        );
        shortcuts
            .replace(PlaybackAction::TogglePlayback, "shift-space")
            .unwrap();
        assert_eq!(
            shortcuts.action_for_key(&ShortcutKey::new(
                "space",
                KeyModifiers {
                    shift: true,
                    ..KeyModifiers::NONE
                }
            )),
            Some(PlaybackAction::TogglePlayback)
        );
        assert!(
            shortcuts
                .replace(PlaybackAction::TogglePlayback, "left")
                .is_err()
        );
        assert!(
            shortcuts
                .replace(PlaybackAction::TogglePlayback, "not a shortcut")
                .is_err()
        );
        assert_eq!(normalize_binding(" CMD-Shift-A ").unwrap(), "shift-cmd-a");
        assert_eq!(binding_label("shift-space"), "⇧Space");
        assert!(shortcuts.validate().is_ok());
        for (index, action) in super::PLAYBACK_ACTIONS.into_iter().enumerate() {
            assert_eq!(action.index(), index);
            assert_eq!(
                PlaybackAction::from_config_key(action.config_key()),
                Some(action)
            );
        }
    }

    #[test]
    fn settings_commands_apply_transactionally_and_validate() {
        let settings = Settings::default();
        assert_eq!(settings.theme, ThemeMode::Dark);
        assert_eq!(settings.default_source, DefaultSource::Camera);
        assert_eq!(settings.window_size, WindowSize::MatchDisplay);
        assert!(settings.voice_commands);
        assert!(settings.validate().is_ok());
        let updated = settings
            .apply_commands(&[
                SettingsCommand::SetTheme(ThemeMode::Light),
                SettingsCommand::SetDefaultSource(DefaultSource::Replay),
                SettingsCommand::SetWindowSize(WindowSize::Compact),
                SettingsCommand::SetVoiceCommands(false),
                SettingsCommand::SetAccumulationMs(250),
                SettingsCommand::SetOutputDir("clips\\dir".into()),
            ])
            .unwrap();
        assert_eq!(updated.theme, ThemeMode::Light);
        assert_eq!(updated.default_source, DefaultSource::Replay);
        assert_eq!(updated.window_size, WindowSize::Compact);
        assert!(!updated.voice_commands);
        assert_eq!(updated.accumulation_ms, 250);
        assert!(settings.validate().is_ok());
        assert_eq!(settings.theme, ThemeMode::Dark);
        let invalid = settings.apply_commands(&[
            SettingsCommand::SetTheme(ThemeMode::Light),
            SettingsCommand::SetAccumulationMs(0),
        ]);
        assert_eq!(invalid, Err(SettingsError::AccumulationOutOfRange(0)));
        let conflict = settings.apply_commands(&[SettingsCommand::ReplaceShortcut {
            action: PlaybackAction::TogglePlayback,
            binding: "left".into(),
        }]);
        assert!(matches!(
            conflict,
            Err(SettingsError::PlaybackShortcuts { .. })
        ));
        let empty = settings.apply_commands(&[SettingsCommand::SetOutputDir("  ".into())]);
        assert_eq!(empty, Err(SettingsError::EmptyOutputDirectory));
        let mut shortcuts = PlaybackShortcuts::default();
        shortcuts
            .set_bindings(PlaybackAction::SeekBackward, Vec::new())
            .unwrap_err();
        let requirements = updated.hardware_requirements();
        assert!(requirements.auto_connect_camera);
        let bench = settings
            .apply_commands(&[
                SettingsCommand::SetAutoSetupBench(true),
                SettingsCommand::SetAutoSetupHotPixelCalibration(true),
                SettingsCommand::SetDarkenBenchDisplays(true),
            ])
            .unwrap();
        assert!(bench.recording_preparation_enabled());
        assert!(
            bench
                .hardware_requirements()
                .recording_preparation_enabled()
        );
        let mut policy = SettingsPolicy::new(settings);
        let revision = policy.revision();
        let next = policy
            .apply(&[SettingsCommand::SetTheme(ThemeMode::System)])
            .unwrap();
        assert_eq!(next, revision + 1);
        assert_eq!(policy.revision(), next);
        let rejected = policy.apply(&[SettingsCommand::SetAccumulationMs(0)]);
        assert!(rejected.is_err());
        assert_eq!(policy.revision(), next);
    }

    #[test]
    fn settings_round_trip_is_exact_and_clean() {
        let mut settings = Settings {
            output_dir: "Recordings\\tactile trial".to_owned(),
            theme: ThemeMode::Light,
            default_source: DefaultSource::Synthetic,
            window_size: WindowSize::Medium,
            voice_commands: false,
            developer_mode: true,
            darken_bench_displays: true,
            auto_setup_bench: true,
            auto_setup_hot_pixel_calibration: true,
            ..Settings::default()
        };
        settings
            .playback_shortcuts
            .replace(PlaybackAction::TogglePlayback, "k")
            .unwrap();
        let rendered = render_settings(&settings);
        let outcome = parse_settings(&rendered);
        assert!(outcome.clean(), "{:?}", outcome.issues);
        assert!(!outcome.recovered_corrupt);
        assert_eq!(outcome.settings, settings);
        assert!(!rendered.contains("shortcut.toggle_playback=space"));
    }

    #[test]
    fn poisoned_unknown_legacy_and_invalid_settings_are_typed_and_recoverable() {
        let text = "theme=neon\n\
                    unknown_key=1\n\
                    auto_connect_camera=false\n\
                    accumulation_ms=5000\n\
                    voice_commands=false\n\
                    voice_commands=maybe\n\
                    output_dir=\n\
                    shortcut.toggle_playback=not a shortcut\n\
                    no_equals_line\n\
                    \0binary\n";
        let outcome = parse_settings(text);
        assert!(outcome.recovered_corrupt);
        assert!(!outcome.clean());
        assert!(outcome.issues.iter().any(
            |issue| matches!(issue, SettingsIssue::UnknownKey { key, .. } if key == "unknown_key")
        ));
        assert!(outcome.issues.iter().any(|issue| matches!(issue, SettingsIssue::LegacyKey { from, to, .. } if from == "auto_connect_camera" && to == "auto_setup_camera_connect")));
        assert!(outcome.issues.iter().any(
            |issue| matches!(issue, SettingsIssue::InvalidValue { key, .. } if key == "theme")
        ));
        assert!(outcome.issues.iter().any(|issue| matches!(issue, SettingsIssue::InvalidValue { key, .. } if key == "accumulation_ms")));
        assert!(outcome.issues.iter().any(|issue| matches!(issue, SettingsIssue::DuplicateKey { key, .. } if key == "voice_commands")));
        assert!(
            outcome
                .issues
                .iter()
                .any(|issue| matches!(issue, SettingsIssue::MalformedLine { .. }))
        );
        assert!(
            outcome
                .issues
                .iter()
                .any(|issue| matches!(issue, SettingsIssue::InvalidShortcut { .. }))
        );
        assert_eq!(outcome.settings.theme, ThemeMode::Dark);
        assert_eq!(
            outcome.settings.accumulation_ms,
            super::DEFAULT_ACCUMULATION_MS
        );
        assert!(!outcome.settings.auto_setup_camera_connect);
        assert!(!outcome.settings.voice_commands);
        assert_eq!(outcome.settings.output_dir, "recordings");
        assert_eq!(
            outcome.settings.playback_shortcuts,
            PlaybackShortcuts::default()
        );
        assert!(outcome.settings.validate().is_ok());
    }

    #[test]
    fn storage_seam_round_trip_errors_and_revision_are_deterministic()
    -> Result<(), Box<dyn std::error::Error>> {
        let storage = MemoryStorage::new(None);
        let outcome = load_settings(&storage)?;
        assert!(outcome.clean());
        assert_eq!(outcome.settings, Settings::default());
        let settings = Settings {
            voice_commands: false,
            ..Settings::default()
        };
        save_settings(&storage, &settings)?;
        assert_eq!(storage.writes.borrow().len(), 1);
        let loaded = load_settings(&storage)?;
        assert_eq!(loaded.settings, settings);
        assert!(loaded.clean());
        let invalid_save = save_settings(
            &storage,
            &Settings {
                accumulation_ms: 0,
                ..Settings::default()
            },
        );
        assert!(matches!(
            invalid_save,
            Err(SettingsSaveError::Invalid(
                SettingsError::AccumulationOutOfRange(0)
            ))
        ));
        let broken = MemoryStorage {
            value: RefCell::new(Some("theme=dark\n".into())),
            fail_read: true,
            fail_write: true,
            writes: RefCell::new(Vec::new()),
        };
        let read_error = match load_settings(&broken) {
            Err(error) => error,
            Ok(_) => return Err("expected storage read error".to_owned().into()),
        };
        assert!(matches!(&read_error, SettingsStorageError::Read { .. }));
        assert!(read_error.is_retryable());
        assert!(std::error::Error::source(&read_error).is_some());
        assert_eq!(
            read_error.to_string(),
            "could not read settings: unreadable"
        );
        let failing = MemoryStorage {
            value: RefCell::new(None),
            fail_read: false,
            fail_write: true,
            writes: RefCell::new(Vec::new()),
        };
        let save_error = match save_settings(&failing, &settings) {
            Err(error) => error,
            Ok(()) => return Err("expected storage write error".to_owned().into()),
        };
        assert!(matches!(
            &save_error,
            SettingsSaveError::Storage(SettingsStorageError::Write { .. })
        ));
        assert!(save_error.is_retryable());
        assert!(std::error::Error::source(&save_error).is_some());
        assert_eq!(settings.theme, ThemeMode::Dark);
        Ok(())
    }
}
