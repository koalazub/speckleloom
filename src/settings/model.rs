use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use native_instruments::{BenchInstrumentTargets, BenchPreset, ScopeChannel};

use crate::needle_model::{CalibrationChange, NeedleCalibration, NeedleSoftLimits};
use crate::playback_shortcuts::PlaybackShortcuts;

use super::bench::BenchToggle;

static PREFERENCES_REVISION: AtomicU64 = AtomicU64::new(0);

pub(crate) fn preferences_revision() -> u64 {
    PREFERENCES_REVISION.load(Ordering::Relaxed)
}

fn bump_preferences_revision() {
    PREFERENCES_REVISION.fetch_add(1, Ordering::Relaxed);
}

pub(crate) const MIN_ACCUMULATION_MS: u32 = 1;
pub(crate) const MAX_ACCUMULATION_MS: u32 = 2_000;
pub(crate) const DEFAULT_ACCUMULATION_MS: u32 = 50;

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

    pub(crate) fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|group| group.id() == id)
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

    pub(crate) fn palette_target(self) -> (&'static str, &'static str) {
        (self.id(), self.title())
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
    pub(super) fn config_value(self) -> &'static str {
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
pub(crate) enum DefaultSource {
    #[default]
    Camera,
    Replay,
}

impl DefaultSource {
    pub(super) fn config_value(self) -> &'static str {
        match self {
            Self::Camera => "camera",
            Self::Replay => "replay",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "camera" => Some(Self::Camera),
            "replay" => Some(Self::Replay),
            _ => None,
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
    pub(super) fn config_value(self) -> &'static str {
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

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SettingsChanges {
    pub(crate) accumulation_ms: Option<u32>,
    pub(crate) fit_to_window: Option<bool>,
    pub(crate) output_dir: Option<PathBuf>,
    pub(crate) default_source: Option<DefaultSource>,
    pub(crate) window_size: Option<WindowSize>,
    pub(crate) theme: Option<ThemeMode>,
    pub(crate) playback_shortcuts: Option<PlaybackShortcuts>,
    pub(crate) developer_mode: Option<bool>,
    pub(crate) default_centre_view: Option<CentreView>,
    pub(crate) darken_bench_displays: Option<bool>,
    pub(crate) voice_commands: Option<bool>,
    pub(crate) auto_setup_bench: Option<bool>,
    pub(crate) auto_setup_camera_connect: Option<bool>,
    pub(crate) auto_setup_hot_pixel_calibration: Option<bool>,
    pub(crate) auto_setup_wavegen: Option<bool>,
    pub(crate) auto_setup_scope: Option<bool>,
    pub(crate) bench_preset: Option<BenchPreset>,
    pub(crate) needle_scope_channel: Option<ScopeChannel>,
    pub(crate) needle_calibration: Option<CalibrationChange>,
    pub(crate) needle_soft_limits: Option<NeedleSoftLimits>,
}

impl SettingsChanges {
    pub(crate) fn into_commands(self) -> Vec<SettingsCommand> {
        let mut commands = Vec::new();
        if let Some(value) = self.accumulation_ms {
            commands.push(SettingsCommand::SetAccumulationMs(value));
        }
        if let Some(value) = self.fit_to_window {
            commands.push(SettingsCommand::SetFitToWindow(value));
        }
        if let Some(value) = self.output_dir {
            commands.push(SettingsCommand::SetOutputDir(value));
        }
        if let Some(value) = self.default_source {
            commands.push(SettingsCommand::SetDefaultSource(value));
        }
        if let Some(value) = self.window_size {
            commands.push(SettingsCommand::SetWindowSize(value));
        }
        if let Some(value) = self.theme {
            commands.push(SettingsCommand::SetTheme(value));
        }
        if let Some(value) = self.playback_shortcuts {
            commands.push(SettingsCommand::SetPlaybackShortcuts(value));
        }
        if let Some(value) = self.developer_mode {
            commands.push(SettingsCommand::SetDeveloperMode(value));
        }
        if let Some(value) = self.default_centre_view {
            commands.push(SettingsCommand::SetDefaultCentreView(value));
        }
        if let Some(value) = self.darken_bench_displays {
            commands.push(SettingsCommand::SetDarkenBenchDisplays(value));
        }
        if let Some(value) = self.voice_commands {
            commands.push(SettingsCommand::SetVoiceCommands(value));
        }
        if let Some(value) = self.auto_setup_bench {
            commands.push(SettingsCommand::SetAutoSetupBench(value));
        }
        if let Some(value) = self.auto_setup_camera_connect {
            commands.push(SettingsCommand::SetAutoSetupCameraConnect(value));
        }
        if let Some(value) = self.auto_setup_hot_pixel_calibration {
            commands.push(SettingsCommand::SetAutoSetupHotPixelCalibration(value));
        }
        if let Some(value) = self.auto_setup_wavegen {
            commands.push(SettingsCommand::SetAutoSetupWavegen(value));
        }
        if let Some(value) = self.auto_setup_scope {
            commands.push(SettingsCommand::SetAutoSetupScope(value));
        }
        if let Some(value) = self.bench_preset {
            commands.push(SettingsCommand::SetBenchPreset(value));
        }
        if let Some(value) = self.needle_scope_channel {
            commands.push(SettingsCommand::SetNeedleScopeChannel(value));
        }
        if let Some(value) = self.needle_calibration {
            commands.push(SettingsCommand::SetNeedleCalibration(value));
        }
        if let Some(value) = self.needle_soft_limits {
            commands.push(SettingsCommand::SetNeedleSoftLimits(value));
        }
        commands
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SettingsValidationError {
    AccumulationMs(u32),
    EmptyOutputDirectory,
    PlaybackShortcuts(String),
    BenchPreset(String),
    NeedleSoftLimits(String),
    NeedleCalibration(String),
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
            Self::PlaybackShortcuts(message)
            | Self::BenchPreset(message)
            | Self::NeedleSoftLimits(message)
            | Self::NeedleCalibration(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for SettingsValidationError {}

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
        self.playback_shortcuts
            .validate()
            .map_err(SettingsValidationError::PlaybackShortcuts)?;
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

    pub(crate) fn hardware_requirements(
        &self,
    ) -> crate::hardware_requirements::HardwareRequirements {
        let targets = if !self.auto_setup_bench {
            BenchInstrumentTargets::None
        } else {
            BenchInstrumentTargets::from_sections(self.auto_setup_wavegen, self.auto_setup_scope)
        };
        crate::hardware_requirements::HardwareRequirements::new(
            self.auto_setup_camera_connect,
            self.auto_setup_bench && self.auto_setup_hot_pixel_calibration,
            crate::hardware_requirements::BenchRequirements::new(
                targets,
                self.bench_preset,
                self.darken_bench_displays,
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
        self.hardware_requirements().calibrate_hot_pixels
    }

    pub(crate) fn recording_preparation_enabled(&self) -> bool {
        self.hardware_requirements().recording_preparation_enabled()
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

    pub(crate) fn changed(&self, changes: SettingsChanges) -> Result<Self, String> {
        self.apply_commands(&changes.into_commands())
            .map_err(|error| error.to_string())
    }

    pub(crate) fn file_path() -> PathBuf {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        home.join("Library/Application Support/Prophesee Capture/settings.conf")
    }

    #[cfg(test)]
    pub(crate) fn load_from(path: &Path) -> Option<Self> {
        Self::load_outcome_from(path).ok().flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CentreView, DefaultSource, Settings, SettingsCommand, SettingsGroup,
        SettingsValidationError, ThemeMode, WindowSize,
    };
    use crate::settings::bench::BenchToggle;

    #[test]
    fn commands_apply_validated_changes_without_mutating_the_original() {
        let original = Settings::default();
        let changed = original
            .apply_commands(&[SettingsCommand::SetDefaultSource(DefaultSource::Replay)])
            .unwrap();
        assert_eq!(changed.default_source(), DefaultSource::Replay);
        assert_eq!(original.default_source(), DefaultSource::Camera);
        let themed = original
            .apply_commands(&[
                SettingsCommand::SetTheme(ThemeMode::Light),
                SettingsCommand::SetDefaultCentreView(CentreView::Needle),
            ])
            .unwrap();
        assert_eq!(themed.theme(), ThemeMode::Light);
        assert_eq!(themed.default_centre_view(), CentreView::Needle);
        let toggled = original
            .apply_commands(&[SettingsCommand::SetBenchToggle(
                BenchToggle::DarkenBenchDisplays,
                true,
            )])
            .unwrap();
        assert!(toggled.darken_bench_displays());
        let error = original
            .apply_commands(&[SettingsCommand::SetAccumulationMs(0)])
            .unwrap_err();
        assert_eq!(error, SettingsValidationError::AccumulationMs(0));
        assert!(error.to_string().contains("Preview accumulation"));
        let empty_output = original
            .apply_commands(&[SettingsCommand::SetOutputDir(std::path::PathBuf::new())])
            .unwrap_err();
        assert_eq!(empty_output, SettingsValidationError::EmptyOutputDirectory);
    }

    #[test]
    fn settings_groups_have_stable_ids_titles_and_parsing() {
        let ids: Vec<(&str, &str)> = SettingsGroup::ALL
            .into_iter()
            .map(SettingsGroup::palette_target)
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
        for group in SettingsGroup::ALL {
            assert_eq!(SettingsGroup::from_id(group.id()), Some(group));
        }
        assert_eq!(SettingsGroup::from_id("missing"), None);
    }

    #[test]
    fn size_and_view_enums_keep_config_parsing() {
        assert_eq!(WindowSize::parse("compact"), Some(WindowSize::Compact));
        assert_eq!(DefaultSource::parse("replay"), Some(DefaultSource::Replay));
        assert_eq!(ThemeMode::parse("system"), Some(ThemeMode::System));
        assert_eq!(CentreView::parse("needle"), Some(CentreView::Needle));
        assert_eq!(CentreView::Piezo.toggled(), CentreView::Needle);
        assert_eq!(CentreView::Needle.toggled(), CentreView::Events);
    }
}
