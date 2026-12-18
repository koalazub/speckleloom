use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use native_instruments::{BenchInstrumentTargets, BenchPreset, ScopeChannel};

use crate::needle_model::{
    CalibrationChange, NeedleCalibration, NeedleCalibrationError, NeedleSoftLimits,
};
use crate::playback_shortcuts::PlaybackShortcuts;

use super::bench::BenchToggle;

static PREFERENCES_REVISION: AtomicU64 = AtomicU64::new(0);

pub(crate) fn preferences_revision() -> u64 {
    PREFERENCES_REVISION.load(Ordering::Relaxed)
}

fn bump_preferences_revision() {
    PREFERENCES_REVISION.fetch_add(1, Ordering::Relaxed);
}

pub(crate) use app_service_core::{
    DEFAULT_ACCUMULATION_MS, MAX_ACCUMULATION_MS, MIN_ACCUMULATION_MS,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SettingsGroup {
    Startup,
    Recordings,
    Preview,
    PlaybackShortcuts,
    BenchInstruments,
    Developer,
}

impl SettingsGroup {
    pub(crate) const ALL: [Self; 6] = [
        Self::Startup,
        Self::Recordings,
        Self::Preview,
        Self::PlaybackShortcuts,
        Self::BenchInstruments,
        Self::Developer,
    ];

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Startup => "settings-group-startup",
            Self::Recordings => "settings-group-recordings",
            Self::Preview => "settings-group-preview",
            Self::PlaybackShortcuts => "settings-group-playback",
            Self::BenchInstruments => "settings-group-bench",
            Self::Developer => "settings-group-developer",
        }
    }

    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Startup => "Startup",
            Self::Recordings => "Recordings",
            Self::Preview => "Preview",
            Self::PlaybackShortcuts => "Playback shortcuts",
            Self::BenchInstruments => "Bench instruments",
            Self::Developer => "Developer",
        }
    }

    pub(crate) fn index(self) -> usize {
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
pub(crate) enum WindowSize {
    #[default]
    MatchDisplay,
    Large,
    Medium,
    Compact,
}

impl WindowSize {
    fn to_core(self) -> app_service_core::WindowSize {
        match self {
            Self::MatchDisplay => app_service_core::WindowSize::MatchDisplay,
            Self::Large => app_service_core::WindowSize::Large,
            Self::Medium => app_service_core::WindowSize::Medium,
            Self::Compact => app_service_core::WindowSize::Compact,
        }
    }

    fn from_core(value: app_service_core::WindowSize) -> Self {
        match value {
            app_service_core::WindowSize::MatchDisplay => Self::MatchDisplay,
            app_service_core::WindowSize::Large => Self::Large,
            app_service_core::WindowSize::Medium => Self::Medium,
            app_service_core::WindowSize::Compact => Self::Compact,
        }
    }

    pub(super) fn config_value(self) -> &'static str {
        self.to_core().config_value()
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        app_service_core::WindowSize::parse(value).map(Self::from_core)
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::MatchDisplay => "Match display",
            Self::Large => "Large",
            Self::Medium => "Medium",
            Self::Compact => "Compact",
        }
    }

    pub(crate) fn preset_dimensions(self) -> Option<(f32, f32)> {
        match self {
            Self::MatchDisplay => None,
            Self::Large => Some((1_440.0, 900.0)),
            Self::Medium => Some((1_280.0, 800.0)),
            Self::Compact => Some((1_100.0, 800.0)),
        }
    }

    pub(crate) fn dimensions(
        self,
        display: crate::display_capabilities::DisplayCapabilities,
    ) -> (f32, f32) {
        let (width, height) = match self.preset_dimensions() {
            Some(dimensions) => dimensions,
            None => (display.visible_width as f32, display.visible_height as f32),
        };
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
pub(crate) enum DefaultSource {
    #[default]
    Camera,
    Replay,
}

impl DefaultSource {
    fn to_core(self) -> app_service_core::DefaultSource {
        match self {
            Self::Camera => app_service_core::DefaultSource::Camera,
            Self::Replay => app_service_core::DefaultSource::Replay,
        }
    }

    pub(super) fn config_value(self) -> &'static str {
        self.to_core().config_value()
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        match app_service_core::DefaultSource::parse(value)? {
            app_service_core::DefaultSource::Camera => Some(Self::Camera),
            app_service_core::DefaultSource::Replay => Some(Self::Replay),
            app_service_core::DefaultSource::Synthetic => None,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Camera => "Camera",
            Self::Replay => "Replay",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ThemeMode {
    #[default]
    Dark,
    Light,
    System,
}

impl ThemeMode {
    fn to_core(self) -> app_service_core::ThemeMode {
        match self {
            Self::Dark => app_service_core::ThemeMode::Dark,
            Self::Light => app_service_core::ThemeMode::Light,
            Self::System => app_service_core::ThemeMode::System,
        }
    }

    fn from_core(value: app_service_core::ThemeMode) -> Self {
        match value {
            app_service_core::ThemeMode::Dark => Self::Dark,
            app_service_core::ThemeMode::Light => Self::Light,
            app_service_core::ThemeMode::System => Self::System,
        }
    }

    pub(super) fn config_value(self) -> &'static str {
        self.to_core().config_value()
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        app_service_core::ThemeMode::parse(value).map(Self::from_core)
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Dark => "Dark",
            Self::Light => "Light",
            Self::System => "System",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CentreView {
    #[default]
    Events,
    Split,
    Piezo,
    Needle,
}

impl CentreView {
    pub(super) fn config_value(self) -> &'static str {
        match self {
            Self::Events => "events",
            Self::Split => "split",
            Self::Piezo => "piezo",
            Self::Needle => "needle",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "events" => Some(Self::Events),
            "split" => Some(Self::Split),
            "piezo" => Some(Self::Piezo),
            "needle" => Some(Self::Needle),
            _ => None,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Events => "Events",
            Self::Split => "Split",
            Self::Piezo => "Contact",
            Self::Needle => "Needle",
        }
    }

    pub(crate) fn description(self) -> &'static str {
        match self {
            Self::Events => "Show events only.",
            Self::Split => "Show events above the piezo contact graph.",
            Self::Piezo => "Show the piezo contact graph only.",
            Self::Needle => "Show the animated shaker and LVDT bench view.",
        }
    }

    pub(crate) fn toggled(self) -> Self {
        match self {
            Self::Events => Self::Split,
            Self::Split => Self::Piezo,
            Self::Piezo => Self::Needle,
            Self::Needle => Self::Events,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Settings {
    pub(super) output_dir: PathBuf,
    pub(super) accumulation_ms: u32,
    pub(super) fit_to_window: bool,
    pub(super) default_source: DefaultSource,
    pub(super) window_size: WindowSize,
    pub(super) theme: ThemeMode,
    pub(super) playback_shortcuts: PlaybackShortcuts,
    pub(super) developer_mode: bool,
    pub(super) default_centre_view: CentreView,
    pub(super) darken_bench_displays: bool,
    pub(super) voice_commands: bool,
    pub(super) auto_setup_bench: bool,
    pub(super) auto_setup_camera_connect: bool,
    pub(super) auto_setup_hot_pixel_calibration: bool,
    pub(super) auto_setup_wavegen: bool,
    pub(super) auto_setup_scope: bool,
    pub(super) bench_preset: BenchPreset,
    pub(super) needle_scope_channel: ScopeChannel,
    pub(super) needle_calibration: Option<NeedleCalibration>,
    pub(super) needle_soft_limits: NeedleSoftLimits,
}

#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::enum_variant_names, clippy::large_enum_variant)]
pub(crate) enum SettingsCommand {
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
        pub(crate) struct SettingsChanges {
            $( pub(crate) $field: Option<$value>, )+
        }

        impl SettingsChanges {
            pub(crate) fn into_commands(self) -> Vec<SettingsCommand> {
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

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SettingsValidationError {
    AccumulationMs(u32),
    EmptyOutputDirectory,
    PlaybackShortcuts(String),
    BenchPreset(String),
    NeedleSoftLimits(NeedleCalibrationError),
    NeedleCalibration(NeedleCalibrationError),
}

impl std::fmt::Display for SettingsValidationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AccumulationMs(_) => write!(
                formatter,
                "Preview accumulation must be {MIN_ACCUMULATION_MS}–{MAX_ACCUMULATION_MS} ms."
            ),
            Self::EmptyOutputDirectory => {
                formatter.write_str("Output destination cannot be empty.")
            }
            Self::PlaybackShortcuts(message) | Self::BenchPreset(message) => {
                formatter.write_str(message)
            }
            Self::NeedleSoftLimits(error) | Self::NeedleCalibration(error) => {
                write!(formatter, "{error}")
            }
        }
    }
}

impl std::error::Error for SettingsValidationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NeedleSoftLimits(source) | Self::NeedleCalibration(source) => Some(source),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub(crate) enum SettingsLoadError {
    Read {
        path: PathBuf,
        source: std::io::Error,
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
        let home = match std::env::var_os("HOME") {
            Some(home) => PathBuf::from(home),
            None => PathBuf::from("."),
        };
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
            auto_setup_bench: false,
            auto_setup_camera_connect: true,
            auto_setup_hot_pixel_calibration: false,
            auto_setup_wavegen: true,
            auto_setup_scope: true,
            bench_preset: BenchPreset::default(),
            needle_scope_channel: ScopeChannel::default(),
            needle_calibration: None,
            needle_soft_limits: NeedleSoftLimits::default(),
        }
    }
}

impl Settings {
    pub(crate) fn validate(&self) -> Result<(), SettingsValidationError> {
        if !(MIN_ACCUMULATION_MS..=MAX_ACCUMULATION_MS).contains(&self.accumulation_ms) {
            return Err(SettingsValidationError::AccumulationMs(
                self.accumulation_ms,
            ));
        }
        if self.output_dir.as_os_str().is_empty() {
            return Err(SettingsValidationError::EmptyOutputDirectory);
        }
        let mut core = self.core_settings();
        core.output_dir = "recordings".to_owned();
        if let Err(error) = core.validate() {
            return Err(match error {
                app_service_core::SettingsError::AccumulationOutOfRange(value) => {
                    SettingsValidationError::AccumulationMs(value)
                }
                app_service_core::SettingsError::PlaybackShortcuts { source } => {
                    SettingsValidationError::PlaybackShortcuts(source.to_string())
                }
                app_service_core::SettingsError::EmptyOutputDirectory
                | app_service_core::SettingsError::InvalidOutputDirectory => {
                    SettingsValidationError::EmptyOutputDirectory
                }
            });
        }
        self.bench_preset
            .validate()
            .map_err(SettingsValidationError::BenchPreset)?;
        self.needle_soft_limits
            .validate()
            .map_err(SettingsValidationError::NeedleSoftLimits)?;
        if let Some(calibration) = self.needle_calibration.as_ref() {
            calibration
                .validate()
                .map_err(SettingsValidationError::NeedleCalibration)?;
        }
        Ok(())
    }

    pub(crate) fn output_dir(&self) -> &Path {
        &self.output_dir
    }

    pub(crate) fn accumulation_ms(&self) -> u32 {
        self.accumulation_ms
    }

    pub(crate) fn fit_to_window(&self) -> bool {
        self.fit_to_window
    }

    pub(crate) fn default_source(&self) -> DefaultSource {
        self.default_source
    }

    pub(crate) fn window_size(&self) -> WindowSize {
        self.window_size
    }

    pub(crate) fn theme(&self) -> ThemeMode {
        self.theme
    }

    pub(crate) fn playback_shortcuts(&self) -> &PlaybackShortcuts {
        &self.playback_shortcuts
    }

    pub(crate) fn developer_mode(&self) -> bool {
        self.developer_mode
    }

    pub(crate) fn default_centre_view(&self) -> CentreView {
        self.default_centre_view
    }

    pub(crate) fn darken_bench_displays(&self) -> bool {
        self.darken_bench_displays
    }

    pub(crate) fn voice_commands(&self) -> bool {
        self.voice_commands
    }

    pub(crate) fn auto_setup_bench(&self) -> bool {
        self.auto_setup_bench
    }

    pub(crate) fn auto_setup_camera_connect(&self) -> bool {
        self.auto_setup_camera_connect
    }

    pub(crate) fn auto_setup_hot_pixel_calibration(&self) -> bool {
        self.auto_setup_hot_pixel_calibration
    }

    pub(crate) fn auto_setup_wavegen(&self) -> bool {
        self.auto_setup_wavegen
    }

    pub(crate) fn auto_setup_scope(&self) -> bool {
        self.auto_setup_scope
    }

    pub(crate) fn bench_preset(&self) -> BenchPreset {
        self.bench_preset
    }

    pub(crate) fn needle_scope_channel(&self) -> ScopeChannel {
        self.needle_scope_channel
    }

    pub(crate) fn needle_calibration(&self) -> Option<&NeedleCalibration> {
        self.needle_calibration.as_ref()
    }

    pub(crate) fn needle_soft_limits(&self) -> NeedleSoftLimits {
        self.needle_soft_limits
    }

    pub(crate) fn core_settings(&self) -> app_service_core::Settings {
        app_service_core::Settings {
            output_dir: self.output_dir.to_string_lossy().into_owned(),
            accumulation_ms: self.accumulation_ms,
            theme: self.theme.to_core(),
            default_source: self.default_source.to_core(),
            window_size: self.window_size.to_core(),
            voice_commands: self.voice_commands,
            developer_mode: self.developer_mode,
            darken_bench_displays: self.darken_bench_displays,
            auto_setup_bench: self.auto_setup_bench,
            auto_setup_camera_connect: self.auto_setup_camera_connect,
            auto_setup_hot_pixel_calibration: self.auto_setup_hot_pixel_calibration,
            auto_setup_wavegen: self.auto_setup_wavegen,
            auto_setup_scope: self.auto_setup_scope,
            playback_shortcuts: self.playback_shortcuts.to_core(),
        }
    }

    pub(crate) fn core_hardware_requirements(&self) -> app_service_core::HardwareRequirements {
        self.core_settings().hardware_requirements()
    }

    pub(crate) fn hardware_requirements(
        &self,
    ) -> crate::hardware_requirements::HardwareRequirements {
        let core = self.core_hardware_requirements();
        let targets = if core.bench_enabled {
            BenchInstrumentTargets::from_sections(core.wavegen, core.scope)
        } else {
            BenchInstrumentTargets::None
        };
        crate::hardware_requirements::HardwareRequirements::new(
            core.auto_connect_camera,
            core.calibrate_hot_pixels,
            crate::hardware_requirements::BenchRequirements::new(
                targets,
                self.bench_preset,
                core.darken_displays,
            ),
        )
    }

    #[cfg(test)]
    pub(crate) fn active_bench_targets(&self) -> BenchInstrumentTargets {
        self.hardware_requirements().bench.targets
    }

    #[cfg(test)]
    pub(crate) fn should_auto_connect_camera(&self) -> bool {
        self.hardware_requirements().auto_connect_camera
    }

    pub(crate) fn should_auto_calibrate_hot_pixels(&self) -> bool {
        self.core_hardware_requirements().calibrate_hot_pixels
    }

    pub(crate) fn recording_preparation_enabled(&self) -> bool {
        self.core_hardware_requirements()
            .recording_preparation_enabled()
    }

    fn apply_in_place(&mut self, command: &SettingsCommand) {
        match command {
            SettingsCommand::SetAccumulationMs(value) => self.accumulation_ms = *value,
            SettingsCommand::SetFitToWindow(value) => self.fit_to_window = *value,
            SettingsCommand::SetOutputDir(value) => self.output_dir = value.clone(),
            SettingsCommand::SetDefaultSource(value) => self.default_source = *value,
            SettingsCommand::SetWindowSize(value) => self.window_size = *value,
            SettingsCommand::SetTheme(value) => self.theme = *value,
            SettingsCommand::SetPlaybackShortcuts(value) => {
                self.playback_shortcuts = value.clone();
            }
            SettingsCommand::SetDeveloperMode(value) => self.developer_mode = *value,
            SettingsCommand::SetDefaultCentreView(value) => self.default_centre_view = *value,
            SettingsCommand::SetDarkenBenchDisplays(value) => self.darken_bench_displays = *value,
            SettingsCommand::SetVoiceCommands(value) => self.voice_commands = *value,
            SettingsCommand::SetAutoSetupBench(value) => self.auto_setup_bench = *value,
            SettingsCommand::SetAutoSetupCameraConnect(value) => {
                self.auto_setup_camera_connect = *value;
            }
            SettingsCommand::SetAutoSetupHotPixelCalibration(value) => {
                self.auto_setup_hot_pixel_calibration = *value;
            }
            SettingsCommand::SetAutoSetupWavegen(value) => self.auto_setup_wavegen = *value,
            SettingsCommand::SetAutoSetupScope(value) => self.auto_setup_scope = *value,
            SettingsCommand::SetBenchPreset(value) => self.bench_preset = *value,
            SettingsCommand::SetNeedleScopeChannel(value) => self.needle_scope_channel = *value,
            SettingsCommand::SetNeedleCalibration(value) => {
                self.needle_calibration = match value {
                    CalibrationChange::Set(calibration) => Some(calibration.clone()),
                    CalibrationChange::Clear => None,
                };
            }
            SettingsCommand::SetNeedleSoftLimits(value) => self.needle_soft_limits = *value,
            SettingsCommand::SetBenchToggle(toggle, enabled) => match toggle {
                BenchToggle::AutoSetupBench => self.auto_setup_bench = *enabled,
                BenchToggle::AutoConnectCamera => self.auto_setup_camera_connect = *enabled,
                BenchToggle::AutoCalibrateHotPixels => {
                    self.auto_setup_hot_pixel_calibration = *enabled;
                }
                BenchToggle::AutoSetupWavegen => self.auto_setup_wavegen = *enabled,
                BenchToggle::AutoSetupScope => self.auto_setup_scope = *enabled,
                BenchToggle::DarkenBenchDisplays => self.darken_bench_displays = *enabled,
            },
        }
    }

    pub(crate) fn apply_commands(
        &self,
        commands: &[SettingsCommand],
    ) -> Result<Self, SettingsValidationError> {
        let mut candidate = self.clone();
        for command in commands {
            candidate.apply_in_place(command);
        }
        candidate.validate()?;
        bump_preferences_revision();
        Ok(candidate)
    }

    pub(crate) fn changed(
        &self,
        changes: SettingsChanges,
    ) -> Result<Self, SettingsValidationError> {
        self.apply_commands(&changes.into_commands())
    }

    pub(crate) fn file_path() -> PathBuf {
        let home = match std::env::var_os("HOME") {
            Some(home) => PathBuf::from(home),
            None => PathBuf::from("."),
        };
        home.join("Library/Application Support/Prophesee Capture/settings.conf")
    }

    #[cfg(test)]
    pub(crate) fn load_from(path: &Path) -> Option<Self> {
        match Self::load_outcome_from(path) {
            Ok(settings) => settings,
            Err(error) => {
                eprintln!(
                    "Settings file {} could not be loaded for test: {error}",
                    path.display()
                );
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CentreView, DEFAULT_ACCUMULATION_MS, DefaultSource, MAX_ACCUMULATION_MS,
        MIN_ACCUMULATION_MS, Settings, SettingsChanges, SettingsCommand, SettingsGroup,
        SettingsValidationError, ThemeMode, WindowSize,
    };
    use crate::playback_shortcuts::PlaybackAction;
    use crate::settings::bench::BenchToggle;
    use std::path::PathBuf;

    #[test]
    fn commands_apply_validated_changes_without_mutating_the_original() {
        let original = Settings::default();
        let changed = original
            .apply_commands(&[SettingsCommand::SetDefaultSource(DefaultSource::Replay)])
            .expect("settings model test operation");
        assert_eq!(changed.default_source(), DefaultSource::Replay);
        assert_eq!(original.default_source(), DefaultSource::Camera);
        let themed = original
            .apply_commands(&[
                SettingsCommand::SetTheme(ThemeMode::Light),
                SettingsCommand::SetDefaultCentreView(CentreView::Needle),
            ])
            .expect("settings model test operation");
        assert_eq!(themed.theme(), ThemeMode::Light);
        assert_eq!(themed.default_centre_view(), CentreView::Needle);
        let toggled = original
            .apply_commands(&[SettingsCommand::SetBenchToggle(
                BenchToggle::DarkenBenchDisplays,
                true,
            )])
            .expect("settings model test operation");
        assert!(toggled.darken_bench_displays());
        let error = original
            .apply_commands(&[SettingsCommand::SetAccumulationMs(0)])
            .unwrap_err();
        assert_eq!(error, SettingsValidationError::AccumulationMs(0));
        let empty_output = original
            .apply_commands(&[SettingsCommand::SetOutputDir(std::path::PathBuf::new())])
            .unwrap_err();
        assert_eq!(empty_output, SettingsValidationError::EmptyOutputDirectory);
    }

    #[test]
    fn settings_groups_have_stable_ids_and_titles_in_catalogue_order() {
        let ids: Vec<(&str, &str)> = SettingsGroup::ALL
            .into_iter()
            .map(|group| (group.id(), group.title()))
            .collect();
        assert_eq!(
            ids,
            [
                ("settings-group-startup", "Startup"),
                ("settings-group-recordings", "Recordings"),
                ("settings-group-preview", "Preview"),
                ("settings-group-playback", "Playback shortcuts"),
                ("settings-group-bench", "Bench instruments"),
                ("settings-group-developer", "Developer"),
            ]
        );
        let indices: Vec<usize> = SettingsGroup::ALL
            .into_iter()
            .map(SettingsGroup::index)
            .collect();
        assert_eq!(indices, [0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn size_and_view_enums_keep_config_parsing() {
        assert_eq!(WindowSize::parse("compact"), Some(WindowSize::Compact));
        assert_eq!(DefaultSource::parse("replay"), Some(DefaultSource::Replay));
        assert_eq!(DefaultSource::parse("synthetic"), None);
        assert_eq!(ThemeMode::parse("system"), Some(ThemeMode::System));
        assert_eq!(CentreView::parse("needle"), Some(CentreView::Needle));
        assert_eq!(CentreView::Piezo.toggled(), CentreView::Needle);
        assert_eq!(CentreView::Needle.toggled(), CentreView::Events);
        for size in [
            WindowSize::MatchDisplay,
            WindowSize::Large,
            WindowSize::Medium,
            WindowSize::Compact,
        ] {
            let core = size.to_core();
            assert_eq!(size.config_value(), core.config_value());
            assert_eq!(WindowSize::parse(core.config_value()), Some(size));
        }
        for theme in [ThemeMode::Dark, ThemeMode::Light, ThemeMode::System] {
            let core = theme.to_core();
            assert_eq!(theme.config_value(), core.config_value());
            assert_eq!(ThemeMode::parse(core.config_value()), Some(theme));
        }
        for source in [DefaultSource::Camera, DefaultSource::Replay] {
            let core = source.to_core();
            assert_eq!(source.config_value(), core.config_value());
            assert_eq!(DefaultSource::parse(core.config_value()), Some(source));
        }
        assert_eq!(MIN_ACCUMULATION_MS, app_service_core::MIN_ACCUMULATION_MS);
        assert_eq!(MAX_ACCUMULATION_MS, app_service_core::MAX_ACCUMULATION_MS);
        assert_eq!(
            DEFAULT_ACCUMULATION_MS,
            app_service_core::DEFAULT_ACCUMULATION_MS
        );
    }

    #[test]
    fn core_settings_projection_delegates_hardware_requirements_and_reconciliation() {
        use app_service_core::{
            DomainDisposition, HardwareBlockReason, HardwareDomain, HardwareObservation,
            HardwarePresence, HardwareReconcileCommand, HardwareRequirements, reconcile,
        };
        use native_instruments::BenchInstrumentTargets;
        let mut settings = Settings {
            output_dir: PathBuf::from("/tmp/events"),
            accumulation_ms: 120,
            default_source: DefaultSource::Replay,
            window_size: WindowSize::Compact,
            theme: ThemeMode::Light,
            developer_mode: true,
            voice_commands: false,
            darken_bench_displays: true,
            auto_setup_bench: true,
            auto_setup_camera_connect: false,
            auto_setup_hot_pixel_calibration: true,
            auto_setup_wavegen: true,
            auto_setup_scope: false,
            ..Default::default()
        };
        settings
            .playback_shortcuts
            .replace(PlaybackAction::TogglePlayback, "shift-space")
            .expect("settings model test operation");
        let core = settings.core_settings();
        assert_eq!(core.output_dir, "/tmp/events");
        assert_eq!(core.accumulation_ms, 120);
        assert_eq!(core.theme, app_service_core::ThemeMode::Light);
        assert_eq!(core.default_source, app_service_core::DefaultSource::Replay);
        assert_eq!(core.window_size, app_service_core::WindowSize::Compact);
        assert!(core.developer_mode);
        assert!(!core.voice_commands);
        assert!(core.darken_bench_displays);
        assert!(core.auto_setup_bench);
        assert!(!core.auto_setup_camera_connect);
        assert!(core.auto_setup_hot_pixel_calibration);
        assert!(core.auto_setup_wavegen);
        assert!(!core.auto_setup_scope);
        assert_eq!(
            core.playback_shortcuts,
            settings.playback_shortcuts.to_core()
        );
        assert_eq!(
            core.hardware_requirements(),
            settings.core_hardware_requirements()
        );
        let requirements = settings.core_hardware_requirements();
        assert_eq!(
            requirements,
            HardwareRequirements::new(false, true, true, true, true, false)
        );
        let root = settings.hardware_requirements();
        assert_eq!(root.auto_connect_camera, requirements.auto_connect_camera);
        assert_eq!(root.calibrate_hot_pixels, requirements.calibrate_hot_pixels);
        assert_eq!(root.bench.darken_displays, requirements.darken_displays);
        assert_eq!(root.bench.targets, BenchInstrumentTargets::WavegenOnly);
        assert_eq!(root.bench.preset, settings.bench_preset);
        assert_eq!(
            settings.recording_preparation_enabled(),
            requirements.recording_preparation_enabled()
        );
        assert_eq!(
            settings.should_auto_calibrate_hot_pixels(),
            requirements.calibrate_hot_pixels
        );
        let observation = HardwareObservation {
            camera: HardwarePresence::Available,
            piezo: HardwarePresence::Absent,
            oscilloscope: HardwarePresence::Available,
            waveform_generator: HardwarePresence::Available,
            display: HardwarePresence::Available,
        };
        let plan = reconcile(requirements, observation, 1);
        assert!(plan.recording_ready());
        assert!(plan.has_command(HardwareReconcileCommand::StartHotPixelCalibration));
        assert!(plan.has_command(HardwareReconcileCommand::DarkenDisplays));
        assert!(plan.has_command(HardwareReconcileCommand::ConfigureWavegen));
        assert!(!plan.has_command(HardwareReconcileCommand::ConfigureScope));
        assert!(
            plan.has_command(HardwareReconcileCommand::MarkOptionalUnavailable(
                HardwareDomain::Piezo
            ))
        );
        let darken_only = Settings::default()
            .changed(SettingsChanges {
                darken_bench_displays: Some(true),
                ..Default::default()
            })
            .expect("settings model test operation");
        assert!(darken_only.recording_preparation_enabled());
        assert_eq!(
            darken_only.core_hardware_requirements().required_domains(),
            vec![HardwareDomain::Camera, HardwareDomain::Display]
        );
        let absent_display = reconcile(
            darken_only.core_hardware_requirements(),
            HardwareObservation {
                camera: HardwarePresence::Available,
                display: HardwarePresence::Absent,
                piezo: HardwarePresence::Available,
                oscilloscope: HardwarePresence::Available,
                waveform_generator: HardwarePresence::Available,
            },
            2,
        );
        assert!(!absent_display.recording_ready());
        assert_eq!(
            absent_display.blocking,
            Some(HardwareBlockReason::Missing(HardwareDomain::Display))
        );
        assert_eq!(
            absent_display
                .status(HardwareDomain::Display)
                .expect("display status")
                .disposition,
            DomainDisposition::Blocked(HardwareBlockReason::Missing(HardwareDomain::Display))
        );
        assert!(!absent_display.has_command(HardwareReconcileCommand::ConnectCamera));
    }
}
