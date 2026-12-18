use std::path::PathBuf;

use app_service_core::{
    PlaybackAction, PlaybackShortcuts, Settings as CoreSettings,
    SettingsCommand as CoreSettingsCommand, SettingsError, ShortcutError,
};
use native_instruments::{BenchPreset, ScopeChannel};
use rune::ColorScheme;

use crate::rune_ui::tokens::{MIN_HEIGHT, MIN_WIDTH};

use super::bench::BenchToggle;
use super::needle::{
    CalibrationChange, NeedleCalibration, NeedleCalibrationError, NeedleSoftLimits,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SettingsGroup {
    Startup,
    Recordings,
    Preview,
    PlaybackShortcuts,
    BenchInstruments,
    Developer,
}

impl SettingsGroup {
    pub const ALL: [Self; 6] = [
        Self::Startup,
        Self::Recordings,
        Self::Preview,
        Self::PlaybackShortcuts,
        Self::BenchInstruments,
        Self::Developer,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Startup => "settings-group-startup",
            Self::Recordings => "settings-group-recordings",
            Self::Preview => "settings-group-preview",
            Self::PlaybackShortcuts => "settings-group-playback",
            Self::BenchInstruments => "settings-group-bench",
            Self::Developer => "settings-group-developer",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Startup => "Startup",
            Self::Recordings => "Recordings",
            Self::Preview => "Preview",
            Self::PlaybackShortcuts => "Playback shortcuts",
            Self::BenchInstruments => "Bench instruments",
            Self::Developer => "Developer",
        }
    }

    pub fn index(self) -> usize {
        match self {
            Self::Startup => 0,
            Self::Recordings => 1,
            Self::Preview => 2,
            Self::PlaybackShortcuts => 3,
            Self::BenchInstruments => 4,
            Self::Developer => 5,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowSize {
    #[default]
    MatchDisplay,
    Large,
    Medium,
    Compact,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplaySize {
    pub visible_width: u32,
    pub visible_height: u32,
}

impl WindowSize {
    pub(crate) fn to_core(self) -> app_service_core::WindowSize {
        match self {
            Self::MatchDisplay => app_service_core::WindowSize::MatchDisplay,
            Self::Large => app_service_core::WindowSize::Large,
            Self::Medium => app_service_core::WindowSize::Medium,
            Self::Compact => app_service_core::WindowSize::Compact,
        }
    }

    pub(crate) fn from_core(value: app_service_core::WindowSize) -> Self {
        match value {
            app_service_core::WindowSize::MatchDisplay => Self::MatchDisplay,
            app_service_core::WindowSize::Large => Self::Large,
            app_service_core::WindowSize::Medium => Self::Medium,
            app_service_core::WindowSize::Compact => Self::Compact,
        }
    }

    pub fn config_value(self) -> &'static str {
        self.to_core().config_value()
    }

    pub fn parse(value: &str) -> Option<Self> {
        app_service_core::WindowSize::parse(value).map(Self::from_core)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::MatchDisplay => "Match display",
            Self::Large => "Large",
            Self::Medium => "Medium",
            Self::Compact => "Compact",
        }
    }

    pub fn preset_dimensions(self) -> Option<(f32, f32)> {
        match self {
            Self::MatchDisplay => None,
            Self::Large => Some((1_440.0, 900.0)),
            Self::Medium => Some((1_280.0, 800.0)),
            Self::Compact => Some((1_100.0, 800.0)),
        }
    }

    pub fn dimensions(self, display: DisplaySize) -> (f32, f32) {
        let (mut width, mut height) = match self.preset_dimensions() {
            Some(dimensions) => dimensions,
            None => (display.visible_width as f32, display.visible_height as f32),
        };
        let max_width = display.visible_width as f32;
        let max_height = display.visible_height as f32;
        if max_width >= MIN_WIDTH {
            width = width.min(max_width);
        }
        if max_height >= MIN_HEIGHT {
            height = height.min(max_height);
        }
        (width.max(MIN_WIDTH), height.max(MIN_HEIGHT))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DefaultSource {
    #[default]
    Camera,
    Replay,
}

impl DefaultSource {
    pub(crate) fn to_core(self) -> app_service_core::DefaultSource {
        match self {
            Self::Camera => app_service_core::DefaultSource::Camera,
            Self::Replay => app_service_core::DefaultSource::Replay,
        }
    }

    pub(crate) fn from_core(value: app_service_core::DefaultSource) -> Self {
        match value {
            app_service_core::DefaultSource::Replay => Self::Replay,
            app_service_core::DefaultSource::Camera
            | app_service_core::DefaultSource::Synthetic => Self::Camera,
        }
    }

    pub fn config_value(self) -> &'static str {
        self.to_core().config_value()
    }

    pub fn parse(value: &str) -> Option<Self> {
        match app_service_core::DefaultSource::parse(value)? {
            app_service_core::DefaultSource::Camera => Some(Self::Camera),
            app_service_core::DefaultSource::Replay => Some(Self::Replay),
            app_service_core::DefaultSource::Synthetic => None,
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
    pub(crate) fn to_core(self) -> app_service_core::ThemeMode {
        match self {
            Self::Dark => app_service_core::ThemeMode::Dark,
            Self::Light => app_service_core::ThemeMode::Light,
            Self::System => app_service_core::ThemeMode::System,
        }
    }

    pub(crate) fn from_core(value: app_service_core::ThemeMode) -> Self {
        match value {
            app_service_core::ThemeMode::Dark => Self::Dark,
            app_service_core::ThemeMode::Light => Self::Light,
            app_service_core::ThemeMode::System => Self::System,
        }
    }

    pub fn config_value(self) -> &'static str {
        self.to_core().config_value()
    }

    pub fn parse(value: &str) -> Option<Self> {
        app_service_core::ThemeMode::parse(value).map(Self::from_core)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Dark => "Dark",
            Self::Light => "Light",
            Self::System => "System",
        }
    }

    pub fn color_scheme(self) -> ColorScheme {
        match self {
            Self::Dark => ColorScheme::Dark,
            Self::Light => ColorScheme::Light,
            Self::System => ColorScheme::System,
        }
    }

    pub fn is_dark(self, system_dark: bool) -> bool {
        match self {
            Self::Dark => true,
            Self::Light => false,
            Self::System => system_dark,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CentreView {
    #[default]
    Events,
    Split,
    Piezo,
    Needle,
}

impl CentreView {
    pub fn config_value(self) -> &'static str {
        match self {
            Self::Events => "events",
            Self::Split => "split",
            Self::Piezo => "piezo",
            Self::Needle => "needle",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "events" => Some(Self::Events),
            "split" => Some(Self::Split),
            "piezo" => Some(Self::Piezo),
            "needle" => Some(Self::Needle),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Events => "Events",
            Self::Split => "Split",
            Self::Piezo => "Contact",
            Self::Needle => "Needle",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Events => "Show events only.",
            Self::Split => "Show events above the piezo contact graph.",
            Self::Piezo => "Show the piezo contact graph only.",
            Self::Needle => "Show the animated shaker and LVDT bench view.",
        }
    }

    pub fn toggled(self) -> Self {
        match self {
            Self::Events => Self::Split,
            Self::Split => Self::Piezo,
            Self::Piezo => Self::Needle,
            Self::Needle => Self::Events,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Preferences {
    pub core: CoreSettings,
    pub fit_to_window: bool,
    pub default_centre_view: CentreView,
    pub bench_preset: BenchPreset,
    pub needle_scope_channel: ScopeChannel,
    pub needle_calibration: Option<NeedleCalibration>,
    pub needle_soft_limits: NeedleSoftLimits,
}

pub fn home_directory() -> PathBuf {
    match std::env::var_os("HOME") {
        Some(home) => PathBuf::from(home),
        None => PathBuf::from("."),
    }
}

pub fn default_output_directory() -> PathBuf {
    home_directory().join("Movies/Prophesee Capture")
}

pub fn preferences_file_path() -> PathBuf {
    home_directory().join("Library/Application Support/Prophesee Capture/settings.conf")
}

impl Default for Preferences {
    fn default() -> Self {
        let mut core = CoreSettings::default();
        core.output_dir = default_output_directory().to_string_lossy().into_owned();
        Self {
            core,
            fit_to_window: true,
            default_centre_view: CentreView::Events,
            bench_preset: BenchPreset::default(),
            needle_scope_channel: ScopeChannel::default(),
            needle_calibration: None,
            needle_soft_limits: NeedleSoftLimits::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::enum_variant_names, clippy::large_enum_variant)]
pub enum SettingsCommand {
    SetAccumulationMs(u32),
    SetFitToWindow(bool),
    SetOutputDir(PathBuf),
    SetDefaultSource(DefaultSource),
    SetWindowSize(WindowSize),
    SetTheme(ThemeMode),
    SetPlaybackShortcuts(PlaybackShortcuts),
    SetDeveloperMode(bool),
    SetDefaultCentreView(CentreView),
    SetDarkenBenchDisplays(bool),
    SetVoiceCommands(bool),
    SetAutoSetupBench(bool),
    SetAutoSetupCameraConnect(bool),
    SetAutoSetupHotPixelCalibration(bool),
    SetAutoSetupWavegen(bool),
    SetAutoSetupScope(bool),
    SetBenchPreset(BenchPreset),
    SetNeedleScopeChannel(ScopeChannel),
    SetNeedleCalibration(CalibrationChange),
    SetNeedleSoftLimits(NeedleSoftLimits),
    SetBenchToggle(BenchToggle, bool),
}

macro_rules! settings_changes {
    ($( $field:ident: $value:ty => $command:ident ),+ $(,)?) => {
        #[derive(Clone, Debug, Default, PartialEq)]
        pub struct SettingsChanges {
            $( pub $field: Option<$value>, )+
        }

        impl SettingsChanges {
            pub fn into_commands(self) -> Vec<SettingsCommand> {
                let mut commands = Vec::new();
                $(
                    if let Some(value) = self.$field {
                        commands.push(SettingsCommand::$command(value));
                    }
                )+
                commands
            }
        }
    };
}

settings_changes! {
    accumulation_ms: u32 => SetAccumulationMs,
    fit_to_window: bool => SetFitToWindow,
    output_dir: PathBuf => SetOutputDir,
    default_source: DefaultSource => SetDefaultSource,
    window_size: WindowSize => SetWindowSize,
    theme: ThemeMode => SetTheme,
    playback_shortcuts: PlaybackShortcuts => SetPlaybackShortcuts,
    developer_mode: bool => SetDeveloperMode,
    default_centre_view: CentreView => SetDefaultCentreView,
    darken_bench_displays: bool => SetDarkenBenchDisplays,
    voice_commands: bool => SetVoiceCommands,
    auto_setup_bench: bool => SetAutoSetupBench,
    auto_setup_camera_connect: bool => SetAutoSetupCameraConnect,
    auto_setup_hot_pixel_calibration: bool => SetAutoSetupHotPixelCalibration,
    auto_setup_wavegen: bool => SetAutoSetupWavegen,
    auto_setup_scope: bool => SetAutoSetupScope,
    bench_preset: BenchPreset => SetBenchPreset,
    needle_scope_channel: ScopeChannel => SetNeedleScopeChannel,
    needle_calibration: CalibrationChange => SetNeedleCalibration,
    needle_soft_limits: NeedleSoftLimits => SetNeedleSoftLimits,
}

#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum SettingsValidationError {
    #[error("Preview accumulation must be 1–2000 ms.")]
    AccumulationMs(u32),
    #[error("Output destination cannot be empty.")]
    EmptyOutputDirectory,
    #[error("{source}")]
    PlaybackShortcuts {
        #[source]
        source: ShortcutError,
    },
    #[error("{0}")]
    BenchPreset(String),
    #[error("{source}")]
    NeedleSoftLimits {
        #[source]
        source: NeedleCalibrationError,
    },
    #[error("{source}")]
    NeedleCalibration {
        #[source]
        source: NeedleCalibrationError,
    },
}

fn map_core_error(error: SettingsError) -> SettingsValidationError {
    match error {
        SettingsError::AccumulationOutOfRange(value) => {
            SettingsValidationError::AccumulationMs(value)
        }
        SettingsError::EmptyOutputDirectory | SettingsError::InvalidOutputDirectory => {
            SettingsValidationError::EmptyOutputDirectory
        }
        SettingsError::PlaybackShortcuts { source } => {
            SettingsValidationError::PlaybackShortcuts { source }
        }
    }
}

fn core_command(command: &SettingsCommand) -> Option<CoreSettingsCommand> {
    match command {
        SettingsCommand::SetAccumulationMs(value) => {
            Some(CoreSettingsCommand::SetAccumulationMs(*value))
        }
        SettingsCommand::SetFitToWindow(_) => None,
        SettingsCommand::SetOutputDir(path) => Some(CoreSettingsCommand::SetOutputDir(
            path.to_string_lossy().into_owned(),
        )),
        SettingsCommand::SetDefaultSource(value) => {
            Some(CoreSettingsCommand::SetDefaultSource(value.to_core()))
        }
        SettingsCommand::SetWindowSize(value) => {
            Some(CoreSettingsCommand::SetWindowSize(value.to_core()))
        }
        SettingsCommand::SetTheme(value) => Some(CoreSettingsCommand::SetTheme(value.to_core())),
        SettingsCommand::SetPlaybackShortcuts(value) => Some(
            CoreSettingsCommand::SetPlaybackShortcuts(Box::new(value.clone())),
        ),
        SettingsCommand::SetDeveloperMode(value) => {
            Some(CoreSettingsCommand::SetDeveloperMode(*value))
        }
        SettingsCommand::SetDefaultCentreView(_) => None,
        SettingsCommand::SetDarkenBenchDisplays(value) => {
            Some(CoreSettingsCommand::SetDarkenBenchDisplays(*value))
        }
        SettingsCommand::SetVoiceCommands(value) => {
            Some(CoreSettingsCommand::SetVoiceCommands(*value))
        }
        SettingsCommand::SetAutoSetupBench(value) => {
            Some(CoreSettingsCommand::SetAutoSetupBench(*value))
        }
        SettingsCommand::SetAutoSetupCameraConnect(value) => {
            Some(CoreSettingsCommand::SetAutoSetupCameraConnect(*value))
        }
        SettingsCommand::SetAutoSetupHotPixelCalibration(value) => {
            Some(CoreSettingsCommand::SetAutoSetupHotPixelCalibration(*value))
        }
        SettingsCommand::SetAutoSetupWavegen(value) => {
            Some(CoreSettingsCommand::SetAutoSetupWavegen(*value))
        }
        SettingsCommand::SetAutoSetupScope(value) => {
            Some(CoreSettingsCommand::SetAutoSetupScope(*value))
        }
        SettingsCommand::SetBenchPreset(_) => None,
        SettingsCommand::SetNeedleScopeChannel(_) => None,
        SettingsCommand::SetNeedleCalibration(_) => None,
        SettingsCommand::SetNeedleSoftLimits(_) => None,
        SettingsCommand::SetBenchToggle(toggle, enabled) => Some(match toggle {
            BenchToggle::AutoSetupBench => CoreSettingsCommand::SetAutoSetupBench(*enabled),
            BenchToggle::AutoConnectCamera => {
                CoreSettingsCommand::SetAutoSetupCameraConnect(*enabled)
            }
            BenchToggle::AutoCalibrateHotPixels => {
                CoreSettingsCommand::SetAutoSetupHotPixelCalibration(*enabled)
            }
            BenchToggle::AutoSetupWavegen => CoreSettingsCommand::SetAutoSetupWavegen(*enabled),
            BenchToggle::AutoSetupScope => CoreSettingsCommand::SetAutoSetupScope(*enabled),
            BenchToggle::DarkenBenchDisplays => {
                CoreSettingsCommand::SetDarkenBenchDisplays(*enabled)
            }
        }),
    }
}

impl Preferences {
    pub fn validate(&self) -> Result<(), SettingsValidationError> {
        if self.core.output_dir.is_empty() {
            return Err(SettingsValidationError::EmptyOutputDirectory);
        }
        let mut core = self.core.clone();
        core.output_dir = "recordings".to_owned();
        core.validate().map_err(map_core_error)?;
        self.bench_preset
            .validate()
            .map_err(SettingsValidationError::BenchPreset)?;
        self.needle_soft_limits
            .validate()
            .map_err(|source| SettingsValidationError::NeedleSoftLimits { source })?;
        if let Some(calibration) = self.needle_calibration.as_ref() {
            calibration
                .validate()
                .map_err(|source| SettingsValidationError::NeedleCalibration { source })?;
        }
        Ok(())
    }

    pub fn output_dir(&self) -> &str {
        &self.core.output_dir
    }

    pub fn accumulation_ms(&self) -> u32 {
        self.core.accumulation_ms
    }

    pub fn fit_to_window(&self) -> bool {
        self.fit_to_window
    }

    pub fn default_source(&self) -> DefaultSource {
        DefaultSource::from_core(self.core.default_source)
    }

    pub fn window_size(&self) -> WindowSize {
        WindowSize::from_core(self.core.window_size)
    }

    pub fn theme(&self) -> ThemeMode {
        ThemeMode::from_core(self.core.theme)
    }

    pub fn playback_shortcuts(&self) -> &PlaybackShortcuts {
        &self.core.playback_shortcuts
    }

    pub fn developer_mode(&self) -> bool {
        self.core.developer_mode
    }

    pub fn default_centre_view(&self) -> CentreView {
        self.default_centre_view
    }

    pub fn darken_bench_displays(&self) -> bool {
        self.core.darken_bench_displays
    }

    pub fn voice_commands(&self) -> bool {
        self.core.voice_commands
    }

    pub fn auto_setup_bench(&self) -> bool {
        self.core.auto_setup_bench
    }

    pub fn auto_setup_camera_connect(&self) -> bool {
        self.core.auto_setup_camera_connect
    }

    pub fn auto_setup_hot_pixel_calibration(&self) -> bool {
        self.core.auto_setup_hot_pixel_calibration
    }

    pub fn auto_setup_wavegen(&self) -> bool {
        self.core.auto_setup_wavegen
    }

    pub fn auto_setup_scope(&self) -> bool {
        self.core.auto_setup_scope
    }

    pub fn bench_preset(&self) -> BenchPreset {
        self.bench_preset
    }

    pub fn needle_scope_channel(&self) -> ScopeChannel {
        self.needle_scope_channel
    }

    pub fn needle_calibration(&self) -> Option<&NeedleCalibration> {
        self.needle_calibration.as_ref()
    }

    pub fn needle_soft_limits(&self) -> NeedleSoftLimits {
        self.needle_soft_limits
    }

    pub fn core_settings(&self) -> &CoreSettings {
        &self.core
    }

    pub fn hardware_requirements(&self) -> app_service_core::HardwareRequirements {
        self.core.hardware_requirements()
    }

    pub fn recording_preparation_enabled(&self) -> bool {
        self.core.recording_preparation_enabled()
    }

    pub fn should_auto_calibrate_hot_pixels(&self) -> bool {
        self.hardware_requirements().calibrate_hot_pixels
    }

    pub fn file_path() -> PathBuf {
        preferences_file_path()
    }

    pub fn apply_commands(
        &self,
        commands: &[SettingsCommand],
    ) -> Result<Self, SettingsValidationError> {
        let mut candidate = self.clone();
        let mut core_commands = Vec::new();
        for command in commands {
            match command {
                SettingsCommand::SetFitToWindow(value) => candidate.fit_to_window = *value,
                SettingsCommand::SetDefaultCentreView(value) => {
                    candidate.default_centre_view = *value;
                }
                SettingsCommand::SetBenchPreset(value) => candidate.bench_preset = *value,
                SettingsCommand::SetNeedleScopeChannel(value) => {
                    candidate.needle_scope_channel = *value;
                }
                SettingsCommand::SetNeedleCalibration(value) => {
                    candidate.needle_calibration = match value {
                        CalibrationChange::Set(calibration) => Some(calibration.clone()),
                        CalibrationChange::Clear => None,
                    };
                }
                SettingsCommand::SetNeedleSoftLimits(value) => {
                    candidate.needle_soft_limits = *value;
                }
                other => {
                    if let Some(command) = core_command(other) {
                        core_commands.push(command);
                    }
                }
            }
        }
        if !core_commands.is_empty() {
            candidate.core = self
                .core
                .apply_commands(&core_commands)
                .map_err(map_core_error)?;
        }
        candidate.validate()?;
        Ok(candidate)
    }

    pub fn changed(&self, changes: SettingsChanges) -> Result<Self, SettingsValidationError> {
        self.apply_commands(&changes.into_commands())
    }
}

pub const ACCUMULATION_CHOICES: [(u32, &str); 7] = [
    (1, "accum-1"),
    (2, "accum-2"),
    (5, "accum-5"),
    (10, "accum-10"),
    (20, "accum-20"),
    (50, "accum-50"),
    (100, "accum-100"),
];

pub const DEFAULT_SOURCE_CHOICES: [(DefaultSource, &str); 2] = [
    (DefaultSource::Camera, "default-source-camera"),
    (DefaultSource::Replay, "default-source-replay"),
];

pub const WINDOW_SIZE_CHOICES: [(WindowSize, &str); 4] = [
    (WindowSize::MatchDisplay, "window-size-match-display"),
    (WindowSize::Large, "window-size-large"),
    (WindowSize::Medium, "window-size-medium"),
    (WindowSize::Compact, "window-size-compact"),
];

pub const THEME_CHOICES: [(ThemeMode, &str); 3] = [
    (ThemeMode::Dark, "theme-dark"),
    (ThemeMode::Light, "theme-light"),
    (ThemeMode::System, "theme-system"),
];

pub const CENTRE_VIEW_CHOICES: [(CentreView, &str); 4] = [
    (CentreView::Events, "default-centre-view-events"),
    (CentreView::Split, "default-centre-view-split"),
    (CentreView::Piezo, "default-centre-view-piezo"),
    (CentreView::Needle, "default-centre-view-needle"),
];

pub fn accumulation_label(ms: u32) -> String {
    format!("{ms} ms")
}

pub fn accumulation_description(ms: u32) -> String {
    if ms == app_service_core::DEFAULT_ACCUMULATION_MS {
        format!("{ms} ms of events stay visible (default).")
    } else {
        format!("{ms} ms of events stay visible.")
    }
}

pub fn accumulation_preset_list() -> String {
    ACCUMULATION_CHOICES
        .iter()
        .map(|(ms, _)| format!("{ms} ms"))
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn accumulation_notice(accumulation_ms: u32) -> Option<String> {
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

pub fn default_source_description(source: DefaultSource) -> &'static str {
    match source {
        DefaultSource::Camera => "Starts in Camera.",
        DefaultSource::Replay => "Starts in Replay.",
    }
}

pub fn window_size_description(size: WindowSize) -> String {
    match size.preset_dimensions() {
        Some((width, height)) => format!("Opens at {width:.0} × {height:.0} points."),
        None => "Fills the visible screen.".to_owned(),
    }
}

pub fn theme_description(theme: ThemeMode) -> &'static str {
    match theme {
        ThemeMode::Dark => "Lowest screen light for capture.",
        ThemeMode::Light => "Bright interface.",
        ThemeMode::System => "Follows the macOS appearance.",
    }
}

pub fn output_path_accessibility_label(path: &str) -> String {
    format!("Recording folder: {path}")
}

pub fn output_path_description() -> &'static str {
    "Folder for new recordings"
}

pub fn playback_action_description(action: PlaybackAction) -> &'static str {
    match action {
        PlaybackAction::TogglePlayback => "Starts or pauses replay at the current position.",
        PlaybackAction::SeekBackward | PlaybackAction::SeekBackwardLong => {
            "Moves the replay cursor backward inside the recording."
        }
        PlaybackAction::SeekForward | PlaybackAction::SeekForwardLong => {
            "Moves the replay cursor forward inside the recording."
        }
        PlaybackAction::StepBackward => "Moves to the previous decoded event.",
        PlaybackAction::StepForward => "Moves to the next decoded event.",
        PlaybackAction::JumpStart => "Seeks to the first recorded sensor time.",
        PlaybackAction::JumpEnd => "Seeks to the last recorded sensor time.",
        PlaybackAction::SpeedDown | PlaybackAction::SpeedUp => "Changes the replay rate.",
        PlaybackAction::ToggleLoop => {
            "Repeats the In/Out selection, or the whole recording when no selection is set."
        }
        PlaybackAction::SetInPoint => "Sets the loop start at the current replay cursor.",
        PlaybackAction::SetOutPoint => "Sets the loop end at the current replay cursor.",
        PlaybackAction::ClearRange => "Removes the loop In and Out points.",
    }
}
