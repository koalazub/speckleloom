use std::{
    fs,
    io::{self, Write},
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

use gpui::{Entity, PathPromptOptions, WindowAppearance};
use native_instruments::{
    BenchInstrumentTargets, BenchPreset, DEFAULT_WAVEGEN_AMPLITUDE_VPP,
    DEFAULT_WAVEGEN_FREQUENCY_HZ, MAX_SCOPE_CH4_SCALE_V_PER_DIV, MAX_SCOPE_TIMEBASE_S_PER_DIV,
    MAX_WAVEGEN_DC_OFFSET_V, MAX_WAVEGEN_FREQUENCY_HZ, MAX_WAVEGEN_VPP_INTO_50OHM,
    MIN_SCOPE_CH4_SCALE_V_PER_DIV, MIN_SCOPE_TIMEBASE_S_PER_DIV, MIN_WAVEGEN_FREQUENCY_HZ,
    MIN_WAVEGEN_VPP_INTO_50OHM, ScopePreset, WaveformFunction, WavegenPreset, format_scpi_number,
};

use crate::context_text_input::{ContextTextInput, ContextTextInputEvent};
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

    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "camera" => Some(Self::Camera),
            "replay" => Some(Self::Replay),
            _ => None,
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
            Self::Events => "Show events only.",
            Self::Split => "Show events above the piezo contact graph.",
            Self::Piezo => "Show the piezo contact graph only.",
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

#[derive(Clone, Debug, PartialEq)]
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
    auto_setup_bench: bool,
    auto_setup_camera_connect: bool,
    auto_setup_hot_pixel_calibration: bool,
    auto_setup_wavegen: bool,
    auto_setup_scope: bool,
    bench_preset: BenchPreset,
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
    pub auto_setup_bench: Option<bool>,
    pub auto_setup_camera_connect: Option<bool>,
    pub auto_setup_hot_pixel_calibration: Option<bool>,
    pub auto_setup_wavegen: Option<bool>,
    pub auto_setup_scope: Option<bool>,
    pub bench_preset: Option<BenchPreset>,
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
            auto_setup_bench: false,
            auto_setup_camera_connect: true,
            auto_setup_hot_pixel_calibration: true,
            auto_setup_wavegen: true,
            auto_setup_scope: true,
            bench_preset: BenchPreset::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsConfigKey<'a> {
    OutputDir,
    AccumulationMs,
    FitToWindow,
    DefaultSource,
    WindowSize,
    Theme,
    DeveloperMode,
    DarkenBenchDisplays,
    VoiceCommands,
    DefaultCentreView,
    AutoSetupBench,
    AutoSetupCameraConnect,
    AutoSetupHotPixelCalibration,
    AutoSetupWavegen,
    AutoSetupScope,
    BenchWavegenWaveform,
    BenchWavegenFrequencyHz,
    BenchWavegenAmplitudeVpp,
    BenchWavegenOffsetV,
    BenchWavegenPhaseDeg,
    BenchWavegenSync,
    BenchScopeCh4ScaleVPerDiv,
    BenchScopeTimebaseScaleSPerDiv,
    Shortcut(&'a str),
    Unknown,
}

impl<'a> SettingsConfigKey<'a> {
    fn parse(raw: &'a str) -> Self {
        match raw {
            "output_dir" => Self::OutputDir,
            "accumulation_ms" => Self::AccumulationMs,
            "fit_to_window" => Self::FitToWindow,
            "default_source" => Self::DefaultSource,
            "window_size" => Self::WindowSize,
            "theme" => Self::Theme,
            "developer_mode" => Self::DeveloperMode,
            "darken_bench_displays" => Self::DarkenBenchDisplays,
            "voice_commands" => Self::VoiceCommands,
            "default_centre_view" => Self::DefaultCentreView,
            "auto_setup_bench" => Self::AutoSetupBench,
            "auto_setup_camera_connect" => Self::AutoSetupCameraConnect,
            "auto_setup_hot_pixel_calibration" => Self::AutoSetupHotPixelCalibration,
            "auto_setup_wavegen" => Self::AutoSetupWavegen,
            "auto_setup_scope" => Self::AutoSetupScope,
            "bench_wavegen_waveform" => Self::BenchWavegenWaveform,
            "bench_wavegen_frequency_hz" => Self::BenchWavegenFrequencyHz,
            "bench_wavegen_amplitude_vpp" => Self::BenchWavegenAmplitudeVpp,
            "bench_wavegen_offset_v" => Self::BenchWavegenOffsetV,
            "bench_wavegen_phase_deg" => Self::BenchWavegenPhaseDeg,
            "bench_wavegen_sync" => Self::BenchWavegenSync,
            "bench_scope_ch4_scale_v_per_div" => Self::BenchScopeCh4ScaleVPerDiv,
            "bench_scope_timebase_scale_s_per_div" => Self::BenchScopeTimebaseScaleSPerDiv,
            _ => match raw.strip_prefix("shortcut.") {
                Some(action) => Self::Shortcut(action),
                None => Self::Unknown,
            },
        }
    }
}

fn parse_config_bool(
    key: &str,
    value: &str,
    path: &std::path::Path,
    line: usize,
) -> Result<bool, SettingsLoadError> {
    value.parse().map_err(|error| SettingsLoadError::Malformed {
        path: path.to_path_buf(),
        line,
        reason: format!("invalid {key}: {error}"),
    })
}

fn parse_config_f64(
    key: &str,
    value: &str,
    path: &std::path::Path,
    line: usize,
) -> Result<f64, SettingsLoadError> {
    let parsed: f64 = value
        .parse()
        .map_err(|error| SettingsLoadError::Malformed {
            path: path.to_path_buf(),
            line,
            reason: format!("invalid {key}: {error}"),
        })?;
    if !parsed.is_finite() {
        return Err(SettingsLoadError::Malformed {
            path: path.to_path_buf(),
            line,
            reason: format!("invalid {key}: must be a finite number"),
        });
    }
    Ok(parsed)
}

fn format_config_f64(value: f64) -> String {
    if value == 0.0 {
        "0".to_owned()
    } else {
        format!("{value}")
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
        self.bench_preset.validate()?;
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

    pub fn auto_setup_bench(&self) -> bool {
        self.auto_setup_bench
    }

    pub fn auto_setup_camera_connect(&self) -> bool {
        self.auto_setup_camera_connect
    }

    pub fn auto_setup_hot_pixel_calibration(&self) -> bool {
        self.auto_setup_hot_pixel_calibration
    }

    pub fn auto_setup_wavegen(&self) -> bool {
        self.auto_setup_wavegen
    }

    pub fn auto_setup_scope(&self) -> bool {
        self.auto_setup_scope
    }

    pub fn bench_preset(&self) -> BenchPreset {
        self.bench_preset
    }

    pub fn active_bench_targets(&self) -> BenchInstrumentTargets {
        if !self.auto_setup_bench {
            BenchInstrumentTargets::None
        } else {
            BenchInstrumentTargets::from_sections(self.auto_setup_wavegen, self.auto_setup_scope)
        }
    }

    pub fn should_auto_connect_camera(&self) -> bool {
        self.auto_setup_camera_connect
    }

    pub fn should_auto_calibrate_hot_pixels(&self) -> bool {
        self.auto_setup_bench && self.auto_setup_hot_pixel_calibration
    }

    pub fn recording_preparation_enabled(&self) -> bool {
        self.should_auto_calibrate_hot_pixels()
            || self.darken_bench_displays
            || !self.active_bench_targets().is_empty()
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
        if let Some(auto_setup) = changes.auto_setup_bench {
            candidate.auto_setup_bench = auto_setup;
        }
        if let Some(camera_connect) = changes.auto_setup_camera_connect {
            candidate.auto_setup_camera_connect = camera_connect;
        }
        if let Some(calibration) = changes.auto_setup_hot_pixel_calibration {
            candidate.auto_setup_hot_pixel_calibration = calibration;
        }
        if let Some(wavegen) = changes.auto_setup_wavegen {
            candidate.auto_setup_wavegen = wavegen;
        }
        if let Some(scope) = changes.auto_setup_scope {
            candidate.auto_setup_scope = scope;
        }
        if let Some(preset) = changes.bench_preset {
            candidate.bench_preset = preset;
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
            match SettingsConfigKey::parse(key) {
                SettingsConfigKey::OutputDir => {
                    settings.output_dir = PathBuf::from(unescape(value).map_err(|reason| {
                        SettingsLoadError::Malformed {
                            path: path.to_path_buf(),
                            line: line_number,
                            reason,
                        }
                    })?)
                }
                SettingsConfigKey::AccumulationMs => {
                    settings.accumulation_ms =
                        value
                            .parse()
                            .map_err(|error| SettingsLoadError::Malformed {
                                path: path.to_path_buf(),
                                line: line_number,
                                reason: format!("invalid accumulation_ms: {error}"),
                            })?
                }
                SettingsConfigKey::FitToWindow => {
                    settings.fit_to_window = parse_config_bool(key, value, path, line_number)?;
                }
                SettingsConfigKey::DefaultSource => {
                    settings.default_source = DefaultSource::parse(value).ok_or_else(|| {
                        SettingsLoadError::Malformed {
                            path: path.to_path_buf(),
                            line: line_number,
                            reason: "default_source must be camera or replay".into(),
                        }
                    })?;
                }
                SettingsConfigKey::WindowSize => {
                    settings.window_size =
                        WindowSize::parse(value).ok_or_else(|| SettingsLoadError::Malformed {
                            path: path.to_path_buf(),
                            line: line_number,
                            reason: "window_size must be match_display, large, medium or compact"
                                .into(),
                        })?;
                }
                SettingsConfigKey::Theme => {
                    settings.theme =
                        ThemeMode::parse(value).ok_or_else(|| SettingsLoadError::Malformed {
                            path: path.to_path_buf(),
                            line: line_number,
                            reason: "theme must be dark, light or system".into(),
                        })?;
                }
                SettingsConfigKey::DeveloperMode => {
                    settings.developer_mode = parse_config_bool(key, value, path, line_number)?;
                }
                SettingsConfigKey::DarkenBenchDisplays => {
                    settings.darken_bench_displays =
                        parse_config_bool(key, value, path, line_number)?;
                }
                SettingsConfigKey::VoiceCommands => {
                    settings.voice_commands = parse_config_bool(key, value, path, line_number)?;
                }
                SettingsConfigKey::DefaultCentreView => {
                    settings.default_centre_view =
                        CentreView::parse(value).ok_or_else(|| SettingsLoadError::Malformed {
                            path: path.to_path_buf(),
                            line: line_number,
                            reason: "default_centre_view must be events, split or piezo".into(),
                        })?;
                }
                SettingsConfigKey::AutoSetupBench => {
                    settings.auto_setup_bench = parse_config_bool(key, value, path, line_number)?;
                }
                SettingsConfigKey::AutoSetupCameraConnect => {
                    settings.auto_setup_camera_connect =
                        parse_config_bool(key, value, path, line_number)?;
                }
                SettingsConfigKey::AutoSetupHotPixelCalibration => {
                    settings.auto_setup_hot_pixel_calibration =
                        parse_config_bool(key, value, path, line_number)?;
                }
                SettingsConfigKey::AutoSetupWavegen => {
                    settings.auto_setup_wavegen = parse_config_bool(key, value, path, line_number)?;
                }
                SettingsConfigKey::AutoSetupScope => {
                    settings.auto_setup_scope = parse_config_bool(key, value, path, line_number)?;
                }
                SettingsConfigKey::BenchWavegenWaveform => {
                    settings.bench_preset.wavegen.waveform = WaveformFunction::parse(value)
                        .ok_or_else(|| SettingsLoadError::Malformed {
                            path: path.to_path_buf(),
                            line: line_number,
                            reason:
                                "bench_wavegen_waveform must be sine, square, ramp, pulse, noise or dc"
                                    .into(),
                        })?;
                }
                SettingsConfigKey::BenchWavegenFrequencyHz => {
                    settings.bench_preset.wavegen.frequency_hz =
                        parse_config_f64(key, value, path, line_number)?;
                }
                SettingsConfigKey::BenchWavegenAmplitudeVpp => {
                    settings.bench_preset.wavegen.amplitude_vpp =
                        parse_config_f64(key, value, path, line_number)?;
                }
                SettingsConfigKey::BenchWavegenOffsetV => {
                    settings.bench_preset.wavegen.offset_v =
                        parse_config_f64(key, value, path, line_number)?;
                }
                SettingsConfigKey::BenchWavegenPhaseDeg => {
                    settings.bench_preset.wavegen.phase_deg =
                        parse_config_f64(key, value, path, line_number)?;
                }
                SettingsConfigKey::BenchWavegenSync => {
                    settings.bench_preset.wavegen.sync =
                        parse_config_bool(key, value, path, line_number)?;
                }
                SettingsConfigKey::BenchScopeCh4ScaleVPerDiv => {
                    settings.bench_preset.scope.ch4_scale_v_per_div =
                        parse_config_f64(key, value, path, line_number)?;
                }
                SettingsConfigKey::BenchScopeTimebaseScaleSPerDiv => {
                    settings.bench_preset.scope.timebase_scale_s_per_div =
                        parse_config_f64(key, value, path, line_number)?;
                }
                SettingsConfigKey::Shortcut(action_key) => {
                    let action = PlaybackAction::from_config_key(action_key).ok_or_else(|| {
                        SettingsLoadError::Malformed {
                            path: path.to_path_buf(),
                            line: line_number,
                            reason: format!("unknown playback shortcut {key}"),
                        }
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
                SettingsConfigKey::Unknown => {}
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

    pub(crate) fn save_shared_to(
        shared: &Arc<Mutex<Self>>,
        path: &std::path::Path,
    ) -> Result<(), String> {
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
            "output_dir={}\naccumulation_ms={}\nfit_to_window={}\ndefault_source={}\nwindow_size={}\ntheme={}\ndeveloper_mode={}\ndefault_centre_view={}\ndarken_bench_displays={}\nvoice_commands={}\nauto_setup_bench={}\nauto_setup_camera_connect={}\nauto_setup_hot_pixel_calibration={}\nauto_setup_wavegen={}\nauto_setup_scope={}\nbench_wavegen_waveform={}\nbench_wavegen_frequency_hz={}\nbench_wavegen_amplitude_vpp={}\nbench_wavegen_offset_v={}\nbench_wavegen_phase_deg={}\nbench_wavegen_sync={}\nbench_scope_ch4_scale_v_per_div={}\nbench_scope_timebase_scale_s_per_div={}\n",
            escape(&self.output_dir.to_string_lossy()),
            self.accumulation_ms,
            self.fit_to_window,
            self.default_source.config_value(),
            self.window_size.config_value(),
            self.theme.config_value(),
            self.developer_mode,
            self.default_centre_view.config_value(),
            self.darken_bench_displays,
            self.voice_commands,
            self.auto_setup_bench,
            self.auto_setup_camera_connect,
            self.auto_setup_hot_pixel_calibration,
            self.auto_setup_wavegen,
            self.auto_setup_scope,
            self.bench_preset.wavegen.waveform.config_value(),
            format_config_f64(self.bench_preset.wavegen.frequency_hz),
            format_config_f64(self.bench_preset.wavegen.amplitude_vpp),
            format_config_f64(self.bench_preset.wavegen.offset_v),
            format_config_f64(self.bench_preset.wavegen.phase_deg),
            self.bench_preset.wavegen.sync,
            format_config_f64(self.bench_preset.scope.ch4_scale_v_per_div),
            format_config_f64(self.bench_preset.scope.timebase_scale_s_per_div),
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsKey {
    Escape,
    Tab { shift: bool },
    Other,
}

impl SettingsKey {
    fn from_keystroke(keystroke: &gpui::Keystroke) -> Self {
        match keystroke.key.as_str() {
            "escape" => Self::Escape,
            "tab" => Self::Tab {
                shift: keystroke.modifiers.shift,
            },
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BenchToggle {
    AutoSetupBench,
    AutoConnectCamera,
    AutoCalibrateHotPixels,
    AutoSetupWavegen,
    AutoSetupScope,
    DarkenBenchDisplays,
}

impl BenchToggle {
    fn changes(self, enabled: bool) -> SettingsChanges {
        match self {
            Self::AutoSetupBench => SettingsChanges {
                auto_setup_bench: Some(enabled),
                ..Default::default()
            },
            Self::AutoConnectCamera => SettingsChanges {
                auto_setup_camera_connect: Some(enabled),
                ..Default::default()
            },
            Self::AutoCalibrateHotPixels => SettingsChanges {
                auto_setup_hot_pixel_calibration: Some(enabled),
                ..Default::default()
            },
            Self::AutoSetupWavegen => SettingsChanges {
                auto_setup_wavegen: Some(enabled),
                ..Default::default()
            },
            Self::AutoSetupScope => SettingsChanges {
                auto_setup_scope: Some(enabled),
                ..Default::default()
            },
            Self::DarkenBenchDisplays => SettingsChanges {
                darken_bench_displays: Some(enabled),
                ..Default::default()
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BenchNumericField {
    FrequencyHz,
    AmplitudeVpp,
    OffsetV,
    PhaseDeg,
    Ch4ScaleVPerDiv,
    TimebaseScaleSPerDiv,
}

impl BenchNumericField {
    const ALL: [Self; 6] = [
        Self::FrequencyHz,
        Self::AmplitudeVpp,
        Self::OffsetV,
        Self::PhaseDeg,
        Self::Ch4ScaleVPerDiv,
        Self::TimebaseScaleSPerDiv,
    ];

    fn index(self) -> usize {
        match self {
            Self::FrequencyHz => 0,
            Self::AmplitudeVpp => 1,
            Self::OffsetV => 2,
            Self::PhaseDeg => 3,
            Self::Ch4ScaleVPerDiv => 4,
            Self::TimebaseScaleSPerDiv => 5,
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::FrequencyHz => "bench-wavegen-frequency-input",
            Self::AmplitudeVpp => "bench-wavegen-amplitude-input",
            Self::OffsetV => "bench-wavegen-offset-input",
            Self::PhaseDeg => "bench-wavegen-phase-input",
            Self::Ch4ScaleVPerDiv => "bench-scope-ch4-scale-input",
            Self::TimebaseScaleSPerDiv => "bench-scope-timebase-input",
        }
    }

    fn input_label(self) -> &'static str {
        match self {
            Self::FrequencyHz => "Wavegen frequency Hz",
            Self::AmplitudeVpp => "Wavegen amplitude Vpp",
            Self::OffsetV => "Wavegen offset V",
            Self::PhaseDeg => "Wavegen phase deg",
            Self::Ch4ScaleVPerDiv => "Oscilloscope CH4 scale V/div",
            Self::TimebaseScaleSPerDiv => "Oscilloscope timebase s/div",
        }
    }

    fn row_label(self) -> &'static str {
        match self {
            Self::FrequencyHz => "Wavegen frequency (Hz)",
            Self::AmplitudeVpp => "Wavegen amplitude (Vpp)",
            Self::OffsetV => "Wavegen offset (V)",
            Self::PhaseDeg => "Wavegen phase (deg)",
            Self::Ch4ScaleVPerDiv => "Oscilloscope CH4 scale (V/div)",
            Self::TimebaseScaleSPerDiv => "Oscilloscope timebase (s/div)",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::FrequencyHz => "∿",
            Self::AmplitudeVpp => "↕",
            Self::OffsetV => "±",
            Self::PhaseDeg => "∠",
            Self::Ch4ScaleVPerDiv => "▥",
            Self::TimebaseScaleSPerDiv => "◷",
        }
    }

    fn tint(self, p: crate::ui_design::Palette) -> u32 {
        match self {
            Self::FrequencyHz => p.accent,
            Self::AmplitudeVpp | Self::OffsetV => p.warning,
            Self::PhaseDeg => p.secondary,
            Self::Ch4ScaleVPerDiv | Self::TimebaseScaleSPerDiv => p.success,
        }
    }

    fn detail(self, waveform: WaveformFunction) -> String {
        match self {
            Self::FrequencyHz => {
                if self.is_read_only(waveform) {
                    "Unused in DC mode".to_owned()
                } else {
                    "Hz (default 0.5)".to_owned()
                }
            }
            Self::AmplitudeVpp => {
                if self.is_read_only(waveform) {
                    "Unused in DC mode".to_owned()
                } else {
                    "0.001–10 Vpp into 50 Ω (default 0.36)".to_owned()
                }
            }
            Self::OffsetV => "±5 V into 50 Ω (default 0.18)".to_owned(),
            Self::PhaseDeg => {
                if self.is_read_only(waveform) {
                    "Unused in this mode".to_owned()
                } else {
                    "-360° to 360° (default 0)".to_owned()
                }
            }
            Self::Ch4ScaleVPerDiv => "V/div (default 0.2)".to_owned(),
            Self::TimebaseScaleSPerDiv => "s/div (default 0.5)".to_owned(),
        }
    }

    fn is_read_only(self, waveform: WaveformFunction) -> bool {
        match self {
            Self::FrequencyHz | Self::AmplitudeVpp => !waveform.uses_frequency_and_amplitude(),
            Self::PhaseDeg => !waveform.supports_phase(),
            Self::OffsetV | Self::Ch4ScaleVPerDiv | Self::TimebaseScaleSPerDiv => false,
        }
    }

    fn value_from(self, preset: &BenchPreset) -> f64 {
        match self {
            Self::FrequencyHz => preset.wavegen.frequency_hz,
            Self::AmplitudeVpp => preset.wavegen.amplitude_vpp,
            Self::OffsetV => preset.wavegen.offset_v,
            Self::PhaseDeg => preset.wavegen.phase_deg,
            Self::Ch4ScaleVPerDiv => preset.scope.ch4_scale_v_per_div,
            Self::TimebaseScaleSPerDiv => preset.scope.timebase_scale_s_per_div,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum BenchPresetNotice {
    None,
    Info(String),
    Error(String),
}

impl BenchPresetNotice {
    fn text(&self) -> Option<&str> {
        match self {
            Self::None => None,
            Self::Info(message) | Self::Error(message) => Some(message),
        }
    }

    fn is_error(&self) -> bool {
        matches!(self, Self::Error(_))
    }
}

fn parse_bench_input_f64(field: BenchNumericField, raw: &str) -> Result<f64, String> {
    let trimmed = raw.trim();
    let parsed = trimmed
        .parse::<f64>()
        .map_err(|_| format!("{} must be a finite number.", field.input_label()))?;
    if !parsed.is_finite() {
        return Err(format!("{} must be a finite number.", field.input_label()));
    }
    Ok(parsed)
}

fn invalid_bench_fields(preset: &BenchPreset) -> Vec<BenchNumericField> {
    let mut fields = Vec::new();
    let wavegen = preset.wavegen;
    if !wavegen.phase_deg.is_finite() || !(-360.0..=360.0).contains(&wavegen.phase_deg) {
        fields.push(BenchNumericField::PhaseDeg);
    }
    if wavegen.waveform == WaveformFunction::Dc {
        if !wavegen.offset_v.is_finite() || wavegen.offset_v.abs() > MAX_WAVEGEN_DC_OFFSET_V + 1e-9
        {
            fields.push(BenchNumericField::OffsetV);
        }
    } else {
        if !wavegen.frequency_hz.is_finite()
            || wavegen.frequency_hz < MIN_WAVEGEN_FREQUENCY_HZ
            || wavegen.frequency_hz > MAX_WAVEGEN_FREQUENCY_HZ
        {
            fields.push(BenchNumericField::FrequencyHz);
        }
        if !wavegen.amplitude_vpp.is_finite() || wavegen.amplitude_vpp < MIN_WAVEGEN_VPP_INTO_50OHM
        {
            fields.push(BenchNumericField::AmplitudeVpp);
        }
        let limit = MAX_WAVEGEN_VPP_INTO_50OHM - 2.0 * wavegen.offset_v.abs();
        if !wavegen.offset_v.is_finite() || wavegen.amplitude_vpp > limit + 1e-9 {
            if !fields.contains(&BenchNumericField::AmplitudeVpp) {
                fields.push(BenchNumericField::AmplitudeVpp);
            }
            fields.push(BenchNumericField::OffsetV);
        }
    }
    if !preset.scope.ch4_scale_v_per_div.is_finite()
        || preset.scope.ch4_scale_v_per_div < MIN_SCOPE_CH4_SCALE_V_PER_DIV
        || preset.scope.ch4_scale_v_per_div > MAX_SCOPE_CH4_SCALE_V_PER_DIV
    {
        fields.push(BenchNumericField::Ch4ScaleVPerDiv);
    }
    if !preset.scope.timebase_scale_s_per_div.is_finite()
        || preset.scope.timebase_scale_s_per_div < MIN_SCOPE_TIMEBASE_S_PER_DIV
        || preset.scope.timebase_scale_s_per_div > MAX_SCOPE_TIMEBASE_S_PER_DIV
    {
        fields.push(BenchNumericField::TimebaseScaleSPerDiv);
    }
    fields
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
    bench_frequency_input: Entity<ContextTextInput>,
    bench_amplitude_input: Entity<ContextTextInput>,
    bench_offset_input: Entity<ContextTextInput>,
    bench_phase_input: Entity<ContextTextInput>,
    bench_ch4_scale_input: Entity<ContextTextInput>,
    bench_timebase_input: Entity<ContextTextInput>,
    bench_preset_notice: BenchPresetNotice,
    bench_input_subscriptions: [gpui::Subscription; 6],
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
        let initial_preset = shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .bench_preset();
        let waveform = initial_preset.wavegen.waveform;
        let (bench_frequency_input, frequency_sub) = Self::build_bench_input(
            BenchNumericField::FrequencyHz,
            initial_preset.wavegen.frequency_hz,
            waveform,
            cx,
        );
        let (bench_amplitude_input, amplitude_sub) = Self::build_bench_input(
            BenchNumericField::AmplitudeVpp,
            initial_preset.wavegen.amplitude_vpp,
            waveform,
            cx,
        );
        let (bench_offset_input, offset_sub) = Self::build_bench_input(
            BenchNumericField::OffsetV,
            initial_preset.wavegen.offset_v,
            waveform,
            cx,
        );
        let (bench_phase_input, phase_sub) = Self::build_bench_input(
            BenchNumericField::PhaseDeg,
            initial_preset.wavegen.phase_deg,
            waveform,
            cx,
        );
        let (bench_ch4_scale_input, ch4_scale_sub) = Self::build_bench_input(
            BenchNumericField::Ch4ScaleVPerDiv,
            initial_preset.scope.ch4_scale_v_per_div,
            waveform,
            cx,
        );
        let (bench_timebase_input, timebase_sub) = Self::build_bench_input(
            BenchNumericField::TimebaseScaleSPerDiv,
            initial_preset.scope.timebase_scale_s_per_div,
            waveform,
            cx,
        );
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
            bench_frequency_input,
            bench_amplitude_input,
            bench_offset_input,
            bench_phase_input,
            bench_ch4_scale_input,
            bench_timebase_input,
            bench_preset_notice: BenchPresetNotice::None,
            bench_input_subscriptions: [
                frequency_sub,
                amplitude_sub,
                offset_sub,
                phase_sub,
                ch4_scale_sub,
                timebase_sub,
            ],
            _subscriptions: vec![appearance, bounds],
        }
    }

    fn build_bench_input(
        field: BenchNumericField,
        value: f64,
        waveform: WaveformFunction,
        cx: &mut Context<'_, Self>,
    ) -> (Entity<ContextTextInput>, gpui::Subscription) {
        let read_only = field.is_read_only(waveform);
        let input = cx.new(|cx| {
            let mut field_input =
                ContextTextInput::new(field.input_label(), format_scpi_number(value), cx);
            field_input.set_read_only(read_only, cx);
            field_input
        });
        let subscription =
            cx.subscribe(
                &input,
                |this, _, event: &ContextTextInputEvent, cx| match event {
                    ContextTextInputEvent::Submit(_) => this.apply_bench_preset_inputs(cx),
                    ContextTextInputEvent::Cancel => this.revert_bench_preset_inputs(cx),
                },
            );
        (input, subscription)
    }

    fn current_bench_preset(&self) -> BenchPreset {
        self.shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .bench_preset()
    }

    fn bench_input(&self, field: BenchNumericField) -> &Entity<ContextTextInput> {
        match field {
            BenchNumericField::FrequencyHz => &self.bench_frequency_input,
            BenchNumericField::AmplitudeVpp => &self.bench_amplitude_input,
            BenchNumericField::OffsetV => &self.bench_offset_input,
            BenchNumericField::PhaseDeg => &self.bench_phase_input,
            BenchNumericField::Ch4ScaleVPerDiv => &self.bench_ch4_scale_input,
            BenchNumericField::TimebaseScaleSPerDiv => &self.bench_timebase_input,
        }
    }

    fn set_bench_input(
        &mut self,
        field: BenchNumericField,
        input: Entity<ContextTextInput>,
        subscription: gpui::Subscription,
    ) {
        match field {
            BenchNumericField::FrequencyHz => self.bench_frequency_input = input,
            BenchNumericField::AmplitudeVpp => self.bench_amplitude_input = input,
            BenchNumericField::OffsetV => self.bench_offset_input = input,
            BenchNumericField::PhaseDeg => self.bench_phase_input = input,
            BenchNumericField::Ch4ScaleVPerDiv => self.bench_ch4_scale_input = input,
            BenchNumericField::TimebaseScaleSPerDiv => self.bench_timebase_input = input,
        }
        self.bench_input_subscriptions[field.index()] = subscription;
    }

    fn update_bench_input_read_only(&self, waveform: WaveformFunction, cx: &mut Context<'_, Self>) {
        for field in BenchNumericField::ALL {
            let read_only = field.is_read_only(waveform);
            self.bench_input(field).update(cx, |input, cx| {
                input.set_read_only(read_only, cx);
                if read_only {
                    input.set_error(None, cx);
                }
            });
        }
    }

    fn sync_bench_inputs_from_preset(&mut self, preset: BenchPreset, cx: &mut Context<'_, Self>) {
        let waveform = preset.wavegen.waveform;
        let mut changed = false;
        for field in BenchNumericField::ALL {
            let value = field.value_from(&preset);
            let expected = format_scpi_number(value);
            let read_only = field.is_read_only(waveform);
            let needs_rebuild = self.bench_input(field).read(cx).text() != expected;
            if needs_rebuild {
                changed = true;
                let (replacement, subscription) =
                    Self::build_bench_input(field, value, waveform, cx);
                self.set_bench_input(field, replacement, subscription);
            } else {
                self.bench_input(field).update(cx, |input, cx| {
                    input.set_read_only(read_only, cx);
                    input.set_error(None, cx);
                });
            }
        }
        if changed {
            cx.notify();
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

    fn update_bench_toggle(
        &mut self,
        toggle: BenchToggle,
        enabled: bool,
        cx: &mut Context<'_, Self>,
    ) {
        if let Err(error) = self.apply(toggle.changes(enabled), cx) {
            self.note(error);
            cx.notify();
        }
    }

    fn update_bench_waveform(&mut self, waveform: WaveformFunction, cx: &mut Context<'_, Self>) {
        let mut candidate = self.current_bench_preset();
        let mut adjusted_values = false;
        candidate.wavegen.waveform = waveform;
        if waveform.uses_frequency_and_amplitude() {
            if !candidate.wavegen.frequency_hz.is_finite()
                || candidate.wavegen.frequency_hz < MIN_WAVEGEN_FREQUENCY_HZ
                || candidate.wavegen.frequency_hz > MAX_WAVEGEN_FREQUENCY_HZ
            {
                candidate.wavegen.frequency_hz = DEFAULT_WAVEGEN_FREQUENCY_HZ;
                adjusted_values = true;
            }
            if !candidate.wavegen.amplitude_vpp.is_finite()
                || candidate.wavegen.amplitude_vpp < MIN_WAVEGEN_VPP_INTO_50OHM
            {
                candidate.wavegen.amplitude_vpp = DEFAULT_WAVEGEN_AMPLITUDE_VPP;
                adjusted_values = true;
            }
        }
        if let Err(error) = candidate.validate() {
            self.bench_preset_notice = BenchPresetNotice::Error(error.clone());
            self.note(error);
            cx.notify();
            return;
        }
        match self.apply(
            SettingsChanges {
                bench_preset: Some(candidate),
                ..Default::default()
            },
            cx,
        ) {
            Ok(()) => {
                if adjusted_values {
                    self.sync_bench_inputs_from_preset(candidate, cx);
                } else {
                    self.update_bench_input_read_only(waveform, cx);
                }
                self.bench_preset_notice = BenchPresetNotice::None;
                cx.notify();
            }
            Err(error) => {
                self.bench_preset_notice = BenchPresetNotice::Error(error.clone());
                self.note(error);
                cx.notify();
            }
        }
    }

    fn update_bench_wavegen_sync(&mut self, enabled: bool, cx: &mut Context<'_, Self>) {
        let mut candidate = self.current_bench_preset();
        candidate.wavegen.sync = enabled;
        match self.apply(
            SettingsChanges {
                bench_preset: Some(candidate),
                ..Default::default()
            },
            cx,
        ) {
            Ok(()) => {
                self.bench_preset_notice = BenchPresetNotice::None;
                cx.notify();
            }
            Err(error) => {
                self.bench_preset_notice = BenchPresetNotice::Error(error.clone());
                self.note(error);
                cx.notify();
            }
        }
    }

    fn apply_bench_preset_inputs(&mut self, cx: &mut Context<'_, Self>) {
        let saved = self.current_bench_preset();
        let waveform = saved.wavegen.waveform;
        for field in BenchNumericField::ALL {
            self.bench_input(field).update(cx, |input, cx| {
                input.set_error(None, cx);
            });
        }
        let mut parsed = [0.0; 6];
        let mut first_error: Option<String> = None;
        for field in BenchNumericField::ALL {
            if field.is_read_only(waveform) {
                parsed[field.index()] = field.value_from(&saved);
                continue;
            }
            let text = self.bench_input(field).read(cx).text().to_owned();
            match parse_bench_input_f64(field, &text) {
                Ok(value) => parsed[field.index()] = value,
                Err(error) => {
                    self.bench_input(field).update(cx, |input, cx| {
                        input.set_error(Some(error.clone()), cx);
                    });
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
            }
        }
        if let Some(error) = first_error {
            self.bench_preset_notice = BenchPresetNotice::Error(error.clone());
            self.note(error);
            cx.notify();
            return;
        }
        let candidate = BenchPreset {
            wavegen: WavegenPreset {
                waveform,
                frequency_hz: parsed[BenchNumericField::FrequencyHz.index()],
                amplitude_vpp: parsed[BenchNumericField::AmplitudeVpp.index()],
                offset_v: parsed[BenchNumericField::OffsetV.index()],
                phase_deg: parsed[BenchNumericField::PhaseDeg.index()],
                sync: saved.wavegen.sync,
            },
            scope: ScopePreset {
                ch4_scale_v_per_div: parsed[BenchNumericField::Ch4ScaleVPerDiv.index()],
                timebase_scale_s_per_div: parsed[BenchNumericField::TimebaseScaleSPerDiv.index()],
            },
        };
        if let Err(error) = candidate.validate() {
            for field in invalid_bench_fields(&candidate) {
                if !field.is_read_only(waveform) {
                    self.bench_input(field).update(cx, |input, cx| {
                        input.set_error(Some(error.clone()), cx);
                    });
                }
            }
            self.bench_preset_notice = BenchPresetNotice::Error(error.clone());
            self.note(error);
            cx.notify();
            return;
        }
        match self.apply(
            SettingsChanges {
                bench_preset: Some(candidate),
                ..Default::default()
            },
            cx,
        ) {
            Ok(()) => {
                self.sync_bench_inputs_from_preset(candidate, cx);
                self.bench_preset_notice = BenchPresetNotice::Info(format!(
                    "Bench preset applied. Wavegen {}. Scope {}.",
                    candidate.wavegen.summary(),
                    candidate.scope.summary()
                ));
                cx.notify();
            }
            Err(error) => {
                self.bench_preset_notice = BenchPresetNotice::Error(error.clone());
                self.note(error);
                cx.notify();
            }
        }
    }

    fn revert_bench_preset_inputs(&mut self, cx: &mut Context<'_, Self>) {
        let saved = self.current_bench_preset();
        self.sync_bench_inputs_from_preset(saved, cx);
        self.bench_preset_notice = BenchPresetNotice::Info("Bench preset edits cancelled.".into());
        cx.notify();
    }

    fn reset_bench_preset(&mut self, cx: &mut Context<'_, Self>) {
        let default_preset = BenchPreset::default();
        match self.apply(
            SettingsChanges {
                bench_preset: Some(default_preset),
                ..Default::default()
            },
            cx,
        ) {
            Ok(()) => {
                self.sync_bench_inputs_from_preset(default_preset, cx);
                self.bench_preset_notice =
                    BenchPresetNotice::Info("Bench preset reset to defaults.".into());
                cx.notify();
            }
            Err(error) => {
                self.bench_preset_notice = BenchPresetNotice::Error(error.clone());
                self.note(error);
                cx.notify();
            }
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
            message: format!("Press keys for {}. Esc cancels.", action.label()),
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
    description: "Choose the folder for new recordings.",
    emphasis: ActionEmphasis::Secondary,
};
const COPY_PATH_ACTION: ActionButtonSpec = ActionButtonSpec {
    id: "settings-copy-destination",
    label: "Copy Path",
    description: "Copy the recording folder path.",
    emphasis: ActionEmphasis::Secondary,
};
const RECOVER_ACTION: ActionButtonSpec = ActionButtonSpec {
    id: "settings-recover-preferences",
    label: "Back Up and Reset",
    description: "Back up the damaged file and reset.",
    emphasis: ActionEmphasis::Primary,
};
const RECOVERY_DETAILS_ACTION: ActionButtonSpec = ActionButtonSpec {
    id: "settings-recovery-details-toggle",
    label: "Show Error Details",
    description: "Show the settings file error.",
    emphasis: ActionEmphasis::Secondary,
};
const RESET_SHORTCUTS_ACTION: ActionButtonSpec = ActionButtonSpec {
    id: "settings-reset-shortcuts",
    label: "Reset Shortcuts",
    description: "Restore the default playback shortcuts.",
    emphasis: ActionEmphasis::Secondary,
};
const APPLY_BENCH_PRESET_ACTION: ActionButtonSpec = ActionButtonSpec {
    id: "settings-apply-bench-preset",
    label: "Apply Bench Preset",
    description: "Save the bench preset.",
    emphasis: ActionEmphasis::Primary,
};
const RESET_BENCH_PRESET_ACTION: ActionButtonSpec = ActionButtonSpec {
    id: "settings-reset-bench-preset",
    label: "Reset to Bench Default",
    description: "Restore the bench default preset.",
    emphasis: ActionEmphasis::Secondary,
};

const WAVEFORM_FUNCTION_CHOICES: [(WaveformFunction, &str); 6] = [
    (WaveformFunction::Sine, "bench-wavegen-fn-sine"),
    (WaveformFunction::Square, "bench-wavegen-fn-square"),
    (WaveformFunction::Ramp, "bench-wavegen-fn-ramp"),
    (WaveformFunction::Pulse, "bench-wavegen-fn-pulse"),
    (WaveformFunction::Noise, "bench-wavegen-fn-noise"),
    (WaveformFunction::Dc, "bench-wavegen-fn-dc"),
];

fn waveform_function_description(waveform: WaveformFunction) -> &'static str {
    match waveform {
        WaveformFunction::Sine => "Smooth periodic waveform.",
        WaveformFunction::Square => "Two-level rectangular waveform.",
        WaveformFunction::Ramp => "Linearly rising waveform.",
        WaveformFunction::Pulse => "Narrow pulse waveform.",
        WaveformFunction::Noise => "Gaussian random noise.",
        WaveformFunction::Dc => "Constant DC offset.",
    }
}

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
        format!("{ms} ms of events stay visible (default).")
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
        Some((width, height)) => format!("Opens at {width:.0} × {height:.0} points."),
        None => "Fills the visible screen.".to_owned(),
    }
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
    "Folder for new recordings"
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
        let auto_setup_bench_selected = value.auto_setup_bench;
        let auto_setup_camera_selected = value.auto_setup_camera_connect;
        let auto_setup_calibration_selected = value.auto_setup_hot_pixel_calibration;
        let auto_setup_wavegen_selected = value.auto_setup_wavegen;
        let auto_setup_scope_selected = value.auto_setup_scope;
        let bench_displays_selected = value.darken_bench_displays;
        let bench_preset = value.bench_preset;
        let bench_wavegen_sync_selected = bench_preset.wavegen.sync;
        let bench_notice = self.bench_preset_notice.text().map(str::to_owned);
        let bench_notice_is_error = self.bench_preset_notice.is_error();
        let output_path = value.output_dir.display().to_string();
        let copy_path = output_path.clone();
        let output_path_label = output_path_accessibility_label(&value.output_dir);
        let window_size_helper = window_size_description(value.window_size);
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
                match SettingsKey::from_keystroke(&event.keystroke) {
                    SettingsKey::Escape if this.open_popup != SettingsPopup::None => {
                        this.open_popup = SettingsPopup::None;
                        cx.notify();
                        cx.stop_propagation();
                    }
                    SettingsKey::Tab { shift } => {
                        if shift {
                            window.focus_prev(cx);
                        } else {
                            window.focus_next(cx);
                        }
                        cx.stop_propagation();
                    }
                    SettingsKey::Escape | SettingsKey::Other => {}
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
                div().flex().flex_col().gap_1().child(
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
                            "Back up and reset to replace the damaged file.",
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
                                            description: if self.show_recovery_details {
                                                "Hide the settings file error."
                                            } else {
                                                "Show the settings file error."
                                            },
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
                                    .line_height(rems(crate::ui_design::CAPTION_LINE_HEIGHT_REM))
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
                    .child(labelled_row(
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
                    ))
                    .child(
                        div().px_4().pb_4().child(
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
                        Some(accumulation_description(value.accumulation_ms)),
                        p,
                        popup_menu_button(
                            "accumulation-menu",
                            accumulation_label(value.accumulation_ms),
                            "Show events over a longer window.".to_owned(),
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
                        Some("Keep the whole preview visible".to_owned()),
                        p,
                        toggle_switch(
                            "fit-toggle",
                            "Fit preview to window",
                            "Keep the whole preview visible",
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
                    .child(div().px_4().pb_2().child(helper_text(
                        "Click a shortcut, then press keys. Esc cancels.",
                        p,
                    )))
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
                                let bindings = value.playback_shortcuts.bindings(action).to_vec();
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
                                    .border_color(rgb(if capturing { p.accent } else { p.border }))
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
                    .child(div().flex().px_4().pb_3().child(action_button(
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
                    )))
                    .when_some(
                        self.shortcut_capture.message().map(str::to_owned),
                        |card, message| {
                            card.child(
                                div().px_4().pb_4().child(
                                    div()
                                        .id("settings-shortcut-status")
                                        .debug_selector(|| "settings-shortcut-status".to_owned())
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
                        },
                    ),
            )
            .child({
                let mut bench_card = group_card(bench_id, bench_title, "◐", p.secondary, p)
                    .when(self.highlighted_group == Some(bench_id), |card| {
                        card.border_color(rgb(p.accent))
                    })
                    .child(labelled_row(
                        "◈",
                        p.accent,
                        "Auto-setup bench",
                        Some("Stage on launch, arm on record".to_owned()),
                        p,
                        toggle_switch(
                            "auto-setup-bench-toggle",
                            "Auto-setup bench",
                            "Stage bench on launch and arm on record",
                            p,
                            auto_setup_bench_selected,
                            move |this, cx| {
                                this.update_bench_toggle(
                                    BenchToggle::AutoSetupBench,
                                    !auto_setup_bench_selected,
                                    cx,
                                )
                            },
                            &*cx,
                        ),
                    ))
                    .child(row_divider(p))
                    .child(labelled_row(
                        "◎",
                        p.accent,
                        "Auto-connect EVK4 on launch",
                        None,
                        p,
                        toggle_switch(
                            "auto-setup-camera-toggle",
                            "Auto-connect EVK4 on launch",
                            "Start preview at launch",
                            p,
                            auto_setup_camera_selected,
                            move |this, cx| {
                                this.update_bench_toggle(
                                    BenchToggle::AutoConnectCamera,
                                    !auto_setup_camera_selected,
                                    cx,
                                )
                            },
                            &*cx,
                        ),
                    ))
                    .child(row_divider(p))
                    .child(labelled_row(
                        "✦",
                        p.warning,
                        "Pre-calibrate hot pixels",
                        Some("On connect and before recording".to_owned()),
                        p,
                        toggle_switch(
                            "auto-setup-calibration-toggle",
                            "Pre-calibrate hot pixels",
                            "Calibrate hot pixels on connect and before recording",
                            p,
                            auto_setup_calibration_selected,
                            move |this, cx| {
                                this.update_bench_toggle(
                                    BenchToggle::AutoCalibrateHotPixels,
                                    !auto_setup_calibration_selected,
                                    cx,
                                )
                            },
                            &*cx,
                        ),
                    ))
                    .child(row_divider(p))
                    .child(labelled_row(
                        "∿",
                        p.accent,
                        "Configure 33521A wavegen",
                        Some("Stage output off, arm on record".to_owned()),
                        p,
                        toggle_switch(
                            "auto-setup-wavegen-toggle",
                            "Configure 33521A wavegen",
                            "Stage output off and arm on record",
                            p,
                            auto_setup_wavegen_selected,
                            move |this, cx| {
                                this.update_bench_toggle(
                                    BenchToggle::AutoSetupWavegen,
                                    !auto_setup_wavegen_selected,
                                    cx,
                                )
                            },
                            &*cx,
                        ),
                    ))
                    .child(row_divider(p))
                    .child(labelled_row(
                        "▥",
                        p.success,
                        "Configure DSO-X 2024A scope",
                        Some("Apply CH4 scale and timebase".to_owned()),
                        p,
                        toggle_switch(
                            "auto-setup-scope-toggle",
                            "Configure DSO-X 2024A scope",
                            "Apply CH4 scale and timebase",
                            p,
                            auto_setup_scope_selected,
                            move |this, cx| {
                                this.update_bench_toggle(
                                    BenchToggle::AutoSetupScope,
                                    !auto_setup_scope_selected,
                                    cx,
                                )
                            },
                            &*cx,
                        ),
                    ))
                    .child(row_divider(p))
                    .child(labelled_row(
                        "◐",
                        p.secondary,
                        "Darken bench displays",
                        Some("Blank bench screens while recording".to_owned()),
                        p,
                        toggle_switch(
                            "darken-bench-displays-toggle",
                            "Darken bench displays",
                            "Blank bench screens while recording",
                            p,
                            bench_displays_selected,
                            move |this, cx| {
                                this.update_bench_toggle(
                                    BenchToggle::DarkenBenchDisplays,
                                    !bench_displays_selected,
                                    cx,
                                )
                            },
                            &*cx,
                        ),
                    ))
                    .child(row_divider(p))
                    .child(labelled_row(
                        "∿",
                        p.accent,
                        "Waveform function",
                        Some(
                            waveform_function_description(bench_preset.wavegen.waveform).to_owned(),
                        ),
                        p,
                        segmented_control(
                            "bench-wavegen-function-group",
                            "Waveform function",
                            p,
                            WAVEFORM_FUNCTION_CHOICES
                                .into_iter()
                                .map(|(waveform, id)| {
                                    segmented_choice(
                                        id,
                                        waveform.label().to_owned(),
                                        waveform_function_description(waveform).to_owned(),
                                        p,
                                        bench_preset.wavegen.waveform == waveform,
                                        move |this, cx| this.update_bench_waveform(waveform, cx),
                                        &*cx,
                                    )
                                    .px_2()
                                })
                                .collect(),
                        )
                        .flex_wrap(),
                    ))
                    .child(row_divider(p))
                    .child(labelled_row(
                        "⇄",
                        p.success,
                        "Wavegen sync output",
                        Some("Enable sync when output arms".to_owned()),
                        p,
                        toggle_switch(
                            "bench-wavegen-sync-toggle",
                            "Wavegen sync output",
                            "Enable sync when output arms",
                            p,
                            bench_wavegen_sync_selected,
                            move |this, cx| {
                                this.update_bench_wavegen_sync(!bench_wavegen_sync_selected, cx)
                            },
                            &*cx,
                        ),
                    ));
                for field in BenchNumericField::ALL {
                    let input = self.bench_input(field).clone();
                    let field_id = field.id();
                    bench_card = bench_card.child(row_divider(p)).child(labelled_row(
                        field.icon(),
                        field.tint(p),
                        field.row_label(),
                        Some(field.detail(bench_preset.wavegen.waveform)),
                        p,
                        div()
                            .id(field_id)
                            .debug_selector(move || field_id.to_owned())
                            .w(rems(crate::ui_design::BENCH_INPUT_WIDTH_REM))
                            .flex_none()
                            .child(input),
                    ));
                }
                bench_card
                    .when_some(bench_notice, |card, notice| {
                        card.child(
                            div()
                                .id("settings-bench-preset-notice")
                                .debug_selector(|| "settings-bench-preset-notice".to_owned())
                                .role(Role::Status)
                                .w_full()
                                .min_w_0()
                                .px_4()
                                .pb_2()
                                .text_size(rems(crate::ui_design::CAPTION_TEXT_REM))
                                .line_height(rems(crate::ui_design::CAPTION_LINE_HEIGHT_REM))
                                .text_color(rgb(if bench_notice_is_error {
                                    p.danger
                                } else {
                                    p.secondary
                                }))
                                .child(notice),
                        )
                    })
                    .child(
                        div()
                            .px_4()
                            .pb_4()
                            .pt_2()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(action_button(
                                APPLY_BENCH_PRESET_ACTION,
                                p,
                                |this, cx| this.apply_bench_preset_inputs(cx),
                                &*cx,
                            ))
                            .child(action_button(
                                RESET_BENCH_PRESET_ACTION,
                                p,
                                |this, cx| this.reset_bench_preset(cx),
                                &*cx,
                            )),
                    )
            })
            .child(
                group_card(developer_id, developer_title, "⌥", p.danger, p)
                    .when(self.highlighted_group == Some(developer_id), |card| {
                        card.border_color(rgb(p.accent))
                    })
                    .child(labelled_row(
                        "⌥",
                        p.danger,
                        "Development metrics",
                        Some("Show telemetry and raw counters".to_owned()),
                        p,
                        toggle_switch(
                            "developer-mode-toggle",
                            "Development metrics",
                            "Show telemetry and raw counters",
                            p,
                            developer_selected,
                            move |this, cx| this.update_developer_mode(!developer_selected, cx),
                            &*cx,
                        ),
                    )),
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
                    .text_color(rgb(if message_is_error {
                        p.danger
                    } else {
                        p.secondary
                    }))
                    .child(self.status.text()),
            )
    }
}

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
                "Filesystem did not enforce unreadable settings permissions, skipping permission-only assertions."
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

    #[test]
    fn older_preferences_default_to_auto_setup_off_and_verified_bench_preset() {
        let directory = TestDirectory::new();
        let path = directory.path("older-bench.conf");
        fs::write(
            &path,
            "output_dir=/tmp/events\naccumulation_ms=50\nfit_to_window=true\ndarken_bench_displays=true\n",
        )
        .unwrap();
        let loaded = Settings::load_outcome_from(&path).unwrap().unwrap();
        assert!(!loaded.auto_setup_bench());
        assert!(loaded.auto_setup_camera_connect());
        assert!(loaded.auto_setup_hot_pixel_calibration());
        assert!(loaded.auto_setup_wavegen());
        assert!(loaded.auto_setup_scope());
        assert_eq!(loaded.bench_preset(), BenchPreset::default());
        assert!(loaded.darken_bench_displays());
        assert_eq!(loaded.active_bench_targets(), BenchInstrumentTargets::None);
        assert!(loaded.should_auto_connect_camera());
        assert!(!loaded.should_auto_calibrate_hot_pixels());
        assert!(loaded.recording_preparation_enabled());
    }

    #[test]
    fn bench_preset_and_auto_setup_round_trip_through_settings_file() {
        let directory = TestDirectory::new();
        let path = directory.path("bench-roundtrip.conf");
        let custom = Settings {
            auto_setup_bench: true,
            auto_setup_camera_connect: false,
            auto_setup_hot_pixel_calibration: false,
            auto_setup_wavegen: true,
            auto_setup_scope: false,
            bench_preset: BenchPreset {
                wavegen: WavegenPreset {
                    waveform: WaveformFunction::Square,
                    frequency_hz: 1.25,
                    amplitude_vpp: 1.5,
                    offset_v: -0.25,
                    phase_deg: 45.0,
                    sync: false,
                },
                scope: ScopePreset {
                    ch4_scale_v_per_div: 0.5,
                    timebase_scale_s_per_div: 0.1,
                },
            },
            ..Default::default()
        };
        custom.save_to(&path).unwrap();
        let reloaded = Settings::load_outcome_from(&path).unwrap().unwrap();
        assert_eq!(reloaded, custom);
        assert!(reloaded.auto_setup_bench());
        assert!(!reloaded.auto_setup_camera_connect());
        assert!(!reloaded.auto_setup_hot_pixel_calibration());
        assert!(reloaded.auto_setup_wavegen());
        assert!(!reloaded.auto_setup_scope());
        assert_eq!(reloaded.bench_preset(), custom.bench_preset());
        assert_eq!(
            reloaded.active_bench_targets(),
            BenchInstrumentTargets::WavegenOnly
        );

        let dc_settings = custom
            .changed(SettingsChanges {
                bench_preset: Some(BenchPreset {
                    wavegen: WavegenPreset {
                        waveform: WaveformFunction::Dc,
                        offset_v: 4.5,
                        ..custom.bench_preset().wavegen
                    },
                    scope: custom.bench_preset().scope,
                }),
                ..Default::default()
            })
            .unwrap();
        dc_settings.save_to(&path).unwrap();
        assert_eq!(
            Settings::load_outcome_from(&path).unwrap(),
            Some(dc_settings)
        );
        assert!(
            custom
                .changed(SettingsChanges {
                    bench_preset: Some(BenchPreset {
                        wavegen: WavegenPreset {
                            waveform: WaveformFunction::Dc,
                            offset_v: 5.5,
                            ..custom.bench_preset().wavegen
                        },
                        scope: custom.bench_preset().scope,
                    }),
                    ..Default::default()
                })
                .is_err()
        );
    }

    #[test]
    fn active_bench_targets_and_preparation_helpers_respect_master_and_sections() {
        let defaults = Settings::default();
        assert_eq!(
            defaults.active_bench_targets(),
            BenchInstrumentTargets::None
        );
        assert!(defaults.should_auto_connect_camera());
        assert!(!defaults.should_auto_calibrate_hot_pixels());
        assert!(!defaults.recording_preparation_enabled());

        let master_on_all = defaults
            .changed(SettingsChanges {
                auto_setup_bench: Some(true),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(
            master_on_all.active_bench_targets(),
            BenchInstrumentTargets::Both
        );
        assert!(master_on_all.should_auto_calibrate_hot_pixels());
        assert!(master_on_all.recording_preparation_enabled());

        let wavegen_only = master_on_all
            .changed(SettingsChanges {
                auto_setup_scope: Some(false),
                auto_setup_hot_pixel_calibration: Some(false),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(
            wavegen_only.active_bench_targets(),
            BenchInstrumentTargets::WavegenOnly
        );
        assert!(!wavegen_only.should_auto_calibrate_hot_pixels());
        assert!(wavegen_only.recording_preparation_enabled());

        let scope_only = master_on_all
            .changed(SettingsChanges {
                auto_setup_wavegen: Some(false),
                auto_setup_scope: Some(true),
                auto_setup_hot_pixel_calibration: Some(false),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(
            scope_only.active_bench_targets(),
            BenchInstrumentTargets::ScopeOnly
        );
        assert!(scope_only.recording_preparation_enabled());

        let neither_instrument = master_on_all
            .changed(SettingsChanges {
                auto_setup_wavegen: Some(false),
                auto_setup_scope: Some(false),
                auto_setup_hot_pixel_calibration: Some(false),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(
            neither_instrument.active_bench_targets(),
            BenchInstrumentTargets::None
        );
        assert!(!neither_instrument.recording_preparation_enabled());

        let calibration_only = neither_instrument
            .changed(SettingsChanges {
                auto_setup_hot_pixel_calibration: Some(true),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(
            calibration_only.active_bench_targets(),
            BenchInstrumentTargets::None
        );
        assert!(calibration_only.should_auto_calibrate_hot_pixels());
        assert!(calibration_only.recording_preparation_enabled());

        let master_off_with_sections_on = defaults
            .changed(SettingsChanges {
                auto_setup_bench: Some(false),
                auto_setup_wavegen: Some(true),
                auto_setup_scope: Some(true),
                auto_setup_hot_pixel_calibration: Some(true),
                auto_setup_camera_connect: Some(false),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(
            master_off_with_sections_on.active_bench_targets(),
            BenchInstrumentTargets::None
        );
        assert!(!master_off_with_sections_on.should_auto_connect_camera());
        assert!(!master_off_with_sections_on.should_auto_calibrate_hot_pixels());
        assert!(!master_off_with_sections_on.recording_preparation_enabled());

        let darken_only = defaults
            .changed(SettingsChanges {
                darken_bench_displays: Some(true),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(
            darken_only.active_bench_targets(),
            BenchInstrumentTargets::None
        );
        assert!(darken_only.recording_preparation_enabled());
    }

    #[test]
    fn malformed_bench_keys_return_malformed_without_overwriting() {
        let directory = TestDirectory::new();
        let cases = [
            "auto_setup_bench=maybe",
            "auto_setup_camera_connect=yes",
            "auto_setup_hot_pixel_calibration=on",
            "auto_setup_wavegen=2",
            "auto_setup_scope=off",
            "bench_wavegen_waveform=triangle",
            "bench_wavegen_frequency_hz=abc",
            "bench_wavegen_amplitude_vpp=NaN",
            "bench_wavegen_offset_v=inf",
            "bench_wavegen_phase_deg=none",
            "bench_wavegen_sync=1",
            "bench_scope_ch4_scale_v_per_div=fast",
            "bench_scope_timebase_scale_s_per_div=",
        ];
        for (index, bad_line) in cases.into_iter().enumerate() {
            let path = directory.path(&format!("malformed-bench-{index}.conf"));
            let original = format!(
                "output_dir=/tmp/events\naccumulation_ms=50\nfit_to_window=true\n{bad_line}\n"
            );
            fs::write(&path, &original).unwrap();
            assert!(
                matches!(
                    Settings::load_outcome_from(&path),
                    Err(SettingsLoadError::Malformed { line: 4, .. })
                ),
                "expected Malformed for {bad_line}"
            );
            assert!(Settings::default().save_to(&path).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), original);
        }
    }

    #[test]
    fn invalid_bench_preset_combinations_return_invalid() {
        let directory = TestDirectory::new();
        let cases = [
            "bench_wavegen_waveform=sine\nbench_wavegen_amplitude_vpp=6.5\nbench_wavegen_offset_v=2.0\n",
            "bench_wavegen_waveform=dc\nbench_wavegen_offset_v=5.5\n",
            "bench_wavegen_frequency_hz=0\n",
            "bench_wavegen_frequency_hz=1e-9\n",
            "bench_wavegen_frequency_hz=35000000\n",
            "bench_wavegen_phase_deg=400\n",
            "bench_scope_ch4_scale_v_per_div=0\n",
            "bench_scope_ch4_scale_v_per_div=0.0005\n",
            "bench_scope_ch4_scale_v_per_div=15\n",
            "bench_scope_timebase_scale_s_per_div=-0.5\n",
            "bench_scope_timebase_scale_s_per_div=1e-10\n",
            "bench_scope_timebase_scale_s_per_div=100\n",
        ];
        for (index, invalid_lines) in cases.into_iter().enumerate() {
            let path = directory.path(&format!("invalid-bench-{index}.conf"));
            let original = format!(
                "output_dir=/tmp/events\naccumulation_ms=50\nfit_to_window=true\n{invalid_lines}"
            );
            fs::write(&path, &original).unwrap();
            assert!(
                matches!(
                    Settings::load_outcome_from(&path),
                    Err(SettingsLoadError::Invalid { .. })
                ),
                "expected Invalid for {invalid_lines:?}"
            );
            assert!(Settings::default().save_to(&path).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), original);
        }
        let baseline = Settings::default();
        let overflow = BenchPreset {
            wavegen: WavegenPreset {
                amplitude_vpp: 7.0,
                offset_v: 2.0,
                ..WavegenPreset::default()
            },
            scope: ScopePreset::default(),
        };
        assert!(
            baseline
                .changed(SettingsChanges {
                    bench_preset: Some(overflow),
                    ..Default::default()
                })
                .is_err()
        );
        assert_eq!(
            invalid_bench_fields(&BenchPreset {
                wavegen: WavegenPreset {
                    waveform: WaveformFunction::Dc,
                    offset_v: 5.5,
                    ..WavegenPreset::default()
                },
                scope: ScopePreset::default(),
            }),
            vec![BenchNumericField::OffsetV]
        );
        assert_eq!(
            invalid_bench_fields(&BenchPreset {
                wavegen: WavegenPreset {
                    frequency_hz: 35_000_000.0,
                    ..WavegenPreset::default()
                },
                scope: ScopePreset {
                    ch4_scale_v_per_div: 15.0,
                    timebase_scale_s_per_div: 100.0,
                },
            }),
            vec![
                BenchNumericField::FrequencyHz,
                BenchNumericField::Ch4ScaleVPerDiv,
                BenchNumericField::TimebaseScaleSPerDiv,
            ]
        );
    }
}
