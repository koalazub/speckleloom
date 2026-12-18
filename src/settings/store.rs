use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

use app_service_core::{SettingsStorage, SettingsStorageError};
use native_instruments::{ScopeChannel, WaveformFunction};

use crate::needle_model::NeedleCalibration;
use crate::playback_shortcuts::PlaybackAction;

use super::model::{
    CentreView, DefaultSource, Settings, SettingsCommand, SettingsLoadError, ThemeMode, WindowSize,
    preferences_revision,
};

static SAVE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
struct SettingsStorageFailure {
    operation: &'static str,
    source: io::Error,
    cleanup: Option<io::Error>,
}

impl SettingsStorageFailure {
    fn new(operation: &'static str, source: io::Error) -> Self {
        Self {
            operation,
            source,
            cleanup: None,
        }
    }

    fn with_cleanup(mut self, cleanup: io::Result<()>) -> Self {
        if let Err(error) = cleanup
            && self.cleanup.is_none()
        {
            self.cleanup = Some(error);
        }
        self
    }

    fn directory(path: &Path) -> io::Result<()> {
        let parent = match path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            Some(parent) => parent,
            None => Path::new("."),
        };
        fs::File::open(parent)?.sync_all()
    }

    fn remove_temporary(path: &Path) -> io::Result<()> {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn create_temporary(path: &Path) -> Result<(PathBuf, fs::File), Self> {
        for _ in 0..64 {
            let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let temp = path.with_extension(format!("{}.{}.tmp", std::process::id(), sequence));
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)
            {
                Ok(file) => return Ok((temp, file)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(source) => return Err(Self::new("create temporary settings", source)),
            }
        }
        Err(Self::new(
            "create temporary settings",
            io::Error::new(
                io::ErrorKind::AlreadyExists,
                "all temporary settings names are already in use",
            ),
        ))
    }

    fn write_atomic(path: &Path, body: &[u8]) -> Result<(), Self> {
        let (temp, mut file) = Self::create_temporary(path)?;
        let write_result = file
            .write_all(body)
            .and_then(|()| file.flush())
            .and_then(|()| file.sync_all());
        drop(file);
        if let Err(source) = write_result {
            let failure = Self::new("write settings", source)
                .with_cleanup(Self::remove_temporary(&temp))
                .with_cleanup(Self::directory(path));
            return Err(failure);
        }
        if let Err(source) = fs::rename(&temp, path) {
            let failure = Self::new("replace settings", source)
                .with_cleanup(Self::remove_temporary(&temp))
                .with_cleanup(Self::directory(path));
            return Err(failure);
        }
        if let Err(source) = Self::directory(path) {
            return Err(Self::new("sync settings directory", source));
        }
        Ok(())
    }
}

impl std::fmt::Display for SettingsStorageFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Could not {}: {}", self.operation, self.source)?;
        if let Some(cleanup) = &self.cleanup {
            write!(formatter, "; cleanup failed: {cleanup}")?;
        }
        Ok(())
    }
}

impl std::error::Error for SettingsStorageFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

struct SettingsFileStorage<'a> {
    path: &'a Path,
}

impl SettingsStorage for SettingsFileStorage<'_> {
    fn read(&self) -> Result<Option<String>, SettingsStorageError> {
        match fs::read_to_string(self.path) {
            Ok(contents) => Ok(Some(contents)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(SettingsStorageError::read(error)),
        }
    }

    fn write_atomic(&self, content: &str) -> Result<(), SettingsStorageError> {
        SettingsStorageFailure::write_atomic(self.path, content.as_bytes())
            .map_err(SettingsStorageError::write)
    }
}

fn write_rendered_settings<S: SettingsStorage>(storage: &S, body: &str) -> Result<(), String> {
    match storage.write_atomic(body) {
        Ok(()) => Ok(()),
        Err(SettingsStorageError::Read { source } | SettingsStorageError::Write { source }) => {
            Err(source.to_string())
        }
    }
}

#[derive(Clone)]
pub(crate) struct SettingsStore {
    shared: Arc<Mutex<Settings>>,
    path: PathBuf,
}

impl SettingsStore {
    pub(crate) fn new(shared: Arc<Mutex<Settings>>, path: PathBuf) -> Self {
        Self { shared, path }
    }

    pub(crate) fn snapshot(&self) -> Result<(Settings, u64), String> {
        let settings = match self.shared.lock() {
            Ok(settings) => settings,
            Err(poisoned) => {
                return Err(format!(
                    "Settings state lock was poisoned. Restart Prophesee Capture, then try again: {poisoned}"
                ));
            }
        };
        Ok((settings.clone(), preferences_revision()))
    }

    pub(crate) fn apply_commands(
        &self,
        commands: &[SettingsCommand],
    ) -> Result<(Settings, u64), String> {
        let mut value = match self.shared.lock() {
            Ok(value) => value,
            Err(poisoned) => {
                return Err(format!(
                    "Settings state lock was poisoned. Restart Prophesee Capture, then try again: {poisoned}"
                ));
            }
        };
        let candidate = value
            .apply_commands(commands)
            .map_err(|error| error.to_string())?;
        *value = candidate.clone();
        Ok((candidate, preferences_revision()))
    }

    pub(crate) fn apply(&self, command: SettingsCommand) -> Result<(Settings, u64), String> {
        self.apply_commands(std::slice::from_ref(&command))
    }

    pub(crate) fn save(&self) -> Result<(), String> {
        Settings::save_shared_to(&self.shared, &self.path)
    }

    pub(crate) fn recover(&self, path: &Path) -> Result<PathBuf, String> {
        Settings::recover_shared(&self.shared, path)
    }
}

const CONFIG_SHORTCUT_PREFIX: &str = "shortcut.";

#[derive(Clone, Copy)]
struct SettingsConfigKeyDescriptor {
    name: &'static str,
    load: SettingsConfigLoadFn,
    write: SettingsConfigWriteFn,
}

type SettingsConfigLoadFn =
    fn(&mut SettingsConfigLoader<'_>, &str, &str) -> Result<(), SettingsLoadError>;
type SettingsConfigWriteFn = fn(&Settings) -> Option<String>;

struct SettingsConfigLoader<'a> {
    settings: Settings,
    path: &'a Path,
    line: usize,
    needle_zero_voltage_v: Option<f64>,
    needle_volts_per_mm: Option<f64>,
    needle_calibrated_unix_ms: Option<u64>,
    needle_provenance: Option<String>,
}

impl<'a> SettingsConfigLoader<'a> {
    fn new(path: &'a Path) -> Self {
        Self {
            settings: Settings::default(),
            path,
            line: 1,
            needle_zero_voltage_v: None,
            needle_volts_per_mm: None,
            needle_calibrated_unix_ms: None,
            needle_provenance: None,
        }
    }

    fn malformed(&self, reason: impl Into<String>) -> SettingsLoadError {
        SettingsLoadError::Malformed {
            path: self.path.to_path_buf(),
            line: self.line,
            reason: reason.into(),
        }
    }

    fn parse_bool(&self, key: &str, value: &str) -> Result<bool, SettingsLoadError> {
        value
            .parse()
            .map_err(|error| self.malformed(format!("invalid {key}: {error}")))
    }

    fn parse_f64(&self, key: &str, value: &str) -> Result<f64, SettingsLoadError> {
        let parsed: f64 = value
            .parse()
            .map_err(|error| self.malformed(format!("invalid {key}: {error}")))?;
        if !parsed.is_finite() {
            return Err(self.malformed(format!("invalid {key}: must be a finite number")));
        }
        Ok(parsed)
    }

    fn unescape(&self, value: &str) -> Result<String, SettingsLoadError> {
        unescape(value).map_err(|reason| self.malformed(reason))
    }

    fn finish(mut self) -> Result<Settings, SettingsLoadError> {
        if self.needle_zero_voltage_v.is_some()
            || self.needle_volts_per_mm.is_some()
            || self.needle_calibrated_unix_ms.is_some()
            || self.needle_provenance.is_some()
        {
            let Some(zero_voltage_v) = self.needle_zero_voltage_v else {
                return Err(SettingsLoadError::Invalid {
                    path: self.path.to_path_buf(),
                    reason: "Needle calibration is incomplete: zero voltage is missing.".into(),
                });
            };
            let Some(volts_per_mm) = self.needle_volts_per_mm else {
                return Err(SettingsLoadError::Invalid {
                    path: self.path.to_path_buf(),
                    reason: "Needle calibration is incomplete: slope is missing.".into(),
                });
            };
            let Some(calibrated_unix_ms) = self.needle_calibrated_unix_ms else {
                return Err(SettingsLoadError::Invalid {
                    path: self.path.to_path_buf(),
                    reason: "Needle calibration is incomplete: timestamp is missing.".into(),
                });
            };
            let Some(provenance) = self.needle_provenance.take() else {
                return Err(SettingsLoadError::Invalid {
                    path: self.path.to_path_buf(),
                    reason: "Needle calibration is incomplete: provenance is missing.".into(),
                });
            };
            self.settings.needle_calibration = Some(NeedleCalibration {
                zero_voltage_v,
                volts_per_mm,
                calibrated_unix_ms,
                provenance,
            });
        }
        self.settings
            .validate()
            .map_err(|reason| SettingsLoadError::Invalid {
                path: self.path.to_path_buf(),
                reason: reason.to_string(),
            })?;
        Ok(self.settings)
    }
}

enum ParsedSettingsConfigKey {
    Descriptor(SettingsConfigKeyDescriptor),
    Shortcut(PlaybackAction),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsConfigKeyParseError {
    UnknownKey,
    UnknownShortcut,
}

fn parse_settings_config_key(
    raw: &str,
) -> Result<ParsedSettingsConfigKey, SettingsConfigKeyParseError> {
    if let Some(descriptor) = SETTINGS_CONFIG_KEYS
        .iter()
        .find(|descriptor| descriptor.name == raw)
    {
        return Ok(ParsedSettingsConfigKey::Descriptor(*descriptor));
    }
    if let Some(action_key) = raw.strip_prefix(CONFIG_SHORTCUT_PREFIX) {
        return PlaybackAction::from_config_key(action_key)
            .map(ParsedSettingsConfigKey::Shortcut)
            .ok_or(SettingsConfigKeyParseError::UnknownShortcut);
    }
    Err(SettingsConfigKeyParseError::UnknownKey)
}

fn load_output_dir(
    loader: &mut SettingsConfigLoader<'_>,
    _key: &str,
    value: &str,
) -> Result<(), SettingsLoadError> {
    let parsed = loader.unescape(value)?;
    loader.settings.output_dir = PathBuf::from(parsed);
    Ok(())
}

fn load_accumulation_ms(
    loader: &mut SettingsConfigLoader<'_>,
    key: &str,
    value: &str,
) -> Result<(), SettingsLoadError> {
    let parsed = value
        .parse()
        .map_err(|error| loader.malformed(format!("invalid {key}: {error}")))?;
    loader.settings.accumulation_ms = parsed;
    Ok(())
}

fn load_fit_to_window(
    loader: &mut SettingsConfigLoader<'_>,
    key: &str,
    value: &str,
) -> Result<(), SettingsLoadError> {
    let parsed = loader.parse_bool(key, value)?;
    loader.settings.fit_to_window = parsed;
    Ok(())
}

fn load_default_source(
    loader: &mut SettingsConfigLoader<'_>,
    key: &str,
    value: &str,
) -> Result<(), SettingsLoadError> {
    let parsed = DefaultSource::parse(value)
        .ok_or_else(|| loader.malformed(format!("{key} must be camera or replay")))?;
    loader.settings.default_source = parsed;
    Ok(())
}

fn load_window_size(
    loader: &mut SettingsConfigLoader<'_>,
    key: &str,
    value: &str,
) -> Result<(), SettingsLoadError> {
    let parsed = WindowSize::parse(value).ok_or_else(|| {
        loader.malformed(format!(
            "{key} must be match_display, large, medium or compact"
        ))
    })?;
    loader.settings.window_size = parsed;
    Ok(())
}

fn load_theme(
    loader: &mut SettingsConfigLoader<'_>,
    key: &str,
    value: &str,
) -> Result<(), SettingsLoadError> {
    let parsed = ThemeMode::parse(value)
        .ok_or_else(|| loader.malformed(format!("{key} must be dark, light or system")))?;
    loader.settings.theme = parsed;
    Ok(())
}

fn load_developer_mode(
    loader: &mut SettingsConfigLoader<'_>,
    key: &str,
    value: &str,
) -> Result<(), SettingsLoadError> {
    let parsed = loader.parse_bool(key, value)?;
    loader.settings.developer_mode = parsed;
    Ok(())
}

fn load_default_centre_view(
    loader: &mut SettingsConfigLoader<'_>,
    key: &str,
    value: &str,
) -> Result<(), SettingsLoadError> {
    let parsed = CentreView::parse(value)
        .ok_or_else(|| loader.malformed(format!("{key} must be events, split, piezo or needle")))?;
    loader.settings.default_centre_view = parsed;
    Ok(())
}

fn load_darken_bench_displays(
    loader: &mut SettingsConfigLoader<'_>,
    key: &str,
    value: &str,
) -> Result<(), SettingsLoadError> {
    let parsed = loader.parse_bool(key, value)?;
    loader.settings.darken_bench_displays = parsed;
    Ok(())
}

fn load_voice_commands(
    loader: &mut SettingsConfigLoader<'_>,
    key: &str,
    value: &str,
) -> Result<(), SettingsLoadError> {
    let parsed = loader.parse_bool(key, value)?;
    loader.settings.voice_commands = parsed;
    Ok(())
}

fn load_auto_setup_bench(
    loader: &mut SettingsConfigLoader<'_>,
    key: &str,
    value: &str,
) -> Result<(), SettingsLoadError> {
    let parsed = loader.parse_bool(key, value)?;
    loader.settings.auto_setup_bench = parsed;
    Ok(())
}

fn load_auto_setup_camera_connect(
    loader: &mut SettingsConfigLoader<'_>,
    key: &str,
    value: &str,
) -> Result<(), SettingsLoadError> {
    let parsed = loader.parse_bool(key, value)?;
    loader.settings.auto_setup_camera_connect = parsed;
    Ok(())
}

fn load_auto_setup_hot_pixel_calibration(
    loader: &mut SettingsConfigLoader<'_>,
    key: &str,
    value: &str,
) -> Result<(), SettingsLoadError> {
    let parsed = loader.parse_bool(key, value)?;
    loader.settings.auto_setup_hot_pixel_calibration = parsed;
    Ok(())
}

fn load_auto_setup_wavegen(
    loader: &mut SettingsConfigLoader<'_>,
    key: &str,
    value: &str,
) -> Result<(), SettingsLoadError> {
    let parsed = loader.parse_bool(key, value)?;
    loader.settings.auto_setup_wavegen = parsed;
    Ok(())
}

fn load_auto_setup_scope(
    loader: &mut SettingsConfigLoader<'_>,
    key: &str,
    value: &str,
) -> Result<(), SettingsLoadError> {
    let parsed = loader.parse_bool(key, value)?;
    loader.settings.auto_setup_scope = parsed;
    Ok(())
}

fn load_bench_wavegen_waveform(
    loader: &mut SettingsConfigLoader<'_>,
    key: &str,
    value: &str,
) -> Result<(), SettingsLoadError> {
    let parsed = WaveformFunction::parse(value).ok_or_else(|| {
        loader.malformed(format!(
            "{key} must be sine, square, ramp, pulse, noise or dc"
        ))
    })?;
    loader.settings.bench_preset.wavegen.waveform = parsed;
    Ok(())
}

fn load_bench_wavegen_frequency_hz(
    loader: &mut SettingsConfigLoader<'_>,
    key: &str,
    value: &str,
) -> Result<(), SettingsLoadError> {
    let parsed = loader.parse_f64(key, value)?;
    loader.settings.bench_preset.wavegen.frequency_hz = parsed;
    Ok(())
}

fn load_bench_wavegen_amplitude_vpp(
    loader: &mut SettingsConfigLoader<'_>,
    key: &str,
    value: &str,
) -> Result<(), SettingsLoadError> {
    let parsed = loader.parse_f64(key, value)?;
    loader.settings.bench_preset.wavegen.amplitude_vpp = parsed;
    Ok(())
}

fn load_bench_wavegen_offset_v(
    loader: &mut SettingsConfigLoader<'_>,
    key: &str,
    value: &str,
) -> Result<(), SettingsLoadError> {
    let parsed = loader.parse_f64(key, value)?;
    loader.settings.bench_preset.wavegen.offset_v = parsed;
    Ok(())
}

fn load_bench_wavegen_phase_deg(
    loader: &mut SettingsConfigLoader<'_>,
    key: &str,
    value: &str,
) -> Result<(), SettingsLoadError> {
    let parsed = loader.parse_f64(key, value)?;
    loader.settings.bench_preset.wavegen.phase_deg = parsed;
    Ok(())
}

fn load_bench_wavegen_sync(
    loader: &mut SettingsConfigLoader<'_>,
    key: &str,
    value: &str,
) -> Result<(), SettingsLoadError> {
    let parsed = loader.parse_bool(key, value)?;
    loader.settings.bench_preset.wavegen.sync = parsed;
    Ok(())
}

fn load_bench_scope_ch4_scale_v_per_div(
    loader: &mut SettingsConfigLoader<'_>,
    key: &str,
    value: &str,
) -> Result<(), SettingsLoadError> {
    let parsed = loader.parse_f64(key, value)?;
    loader.settings.bench_preset.scope.ch4_scale_v_per_div = parsed;
    Ok(())
}

fn load_bench_scope_timebase_scale_s_per_div(
    loader: &mut SettingsConfigLoader<'_>,
    key: &str,
    value: &str,
) -> Result<(), SettingsLoadError> {
    let parsed = loader.parse_f64(key, value)?;
    loader.settings.bench_preset.scope.timebase_scale_s_per_div = parsed;
    Ok(())
}

fn load_needle_scope_channel(
    loader: &mut SettingsConfigLoader<'_>,
    key: &str,
    value: &str,
) -> Result<(), SettingsLoadError> {
    let parsed = ScopeChannel::parse(value)
        .ok_or_else(|| loader.malformed(format!("{key} must be 1, 2, 3 or 4")))?;
    loader.settings.needle_scope_channel = parsed;
    Ok(())
}

fn load_needle_soft_limit_min_mm(
    loader: &mut SettingsConfigLoader<'_>,
    key: &str,
    value: &str,
) -> Result<(), SettingsLoadError> {
    let parsed = loader.parse_f64(key, value)?;
    loader.settings.needle_soft_limits.min_mm = parsed;
    Ok(())
}

fn load_needle_soft_limit_max_mm(
    loader: &mut SettingsConfigLoader<'_>,
    key: &str,
    value: &str,
) -> Result<(), SettingsLoadError> {
    let parsed = loader.parse_f64(key, value)?;
    loader.settings.needle_soft_limits.max_mm = parsed;
    Ok(())
}

fn load_needle_lvdt_zero_voltage_v(
    loader: &mut SettingsConfigLoader<'_>,
    key: &str,
    value: &str,
) -> Result<(), SettingsLoadError> {
    let parsed = loader.parse_f64(key, value)?;
    loader.needle_zero_voltage_v = Some(parsed);
    Ok(())
}

fn load_needle_lvdt_volts_per_mm(
    loader: &mut SettingsConfigLoader<'_>,
    key: &str,
    value: &str,
) -> Result<(), SettingsLoadError> {
    let parsed = loader.parse_f64(key, value)?;
    loader.needle_volts_per_mm = Some(parsed);
    Ok(())
}

fn load_needle_lvdt_calibrated_unix_ms(
    loader: &mut SettingsConfigLoader<'_>,
    key: &str,
    value: &str,
) -> Result<(), SettingsLoadError> {
    let parsed = value
        .parse()
        .map_err(|error| loader.malformed(format!("invalid {key}: {error}")))?;
    loader.needle_calibrated_unix_ms = Some(parsed);
    Ok(())
}

fn load_needle_lvdt_provenance(
    loader: &mut SettingsConfigLoader<'_>,
    _key: &str,
    value: &str,
) -> Result<(), SettingsLoadError> {
    let parsed = loader.unescape(value)?;
    loader.needle_provenance = Some(parsed);
    Ok(())
}

fn write_output_dir(settings: &Settings) -> Option<String> {
    Some(escape(&settings.output_dir.to_string_lossy()))
}

fn write_accumulation_ms(settings: &Settings) -> Option<String> {
    Some(settings.accumulation_ms.to_string())
}

fn write_fit_to_window(settings: &Settings) -> Option<String> {
    Some(settings.fit_to_window.to_string())
}

fn write_default_source(settings: &Settings) -> Option<String> {
    Some(settings.default_source.config_value().to_owned())
}

fn write_window_size(settings: &Settings) -> Option<String> {
    Some(settings.window_size.config_value().to_owned())
}

fn write_theme(settings: &Settings) -> Option<String> {
    Some(settings.theme.config_value().to_owned())
}

fn write_developer_mode(settings: &Settings) -> Option<String> {
    Some(settings.developer_mode.to_string())
}

fn write_default_centre_view(settings: &Settings) -> Option<String> {
    Some(settings.default_centre_view.config_value().to_owned())
}

fn write_darken_bench_displays(settings: &Settings) -> Option<String> {
    Some(settings.darken_bench_displays.to_string())
}

fn write_voice_commands(settings: &Settings) -> Option<String> {
    Some(settings.voice_commands.to_string())
}

fn write_auto_setup_bench(settings: &Settings) -> Option<String> {
    Some(settings.auto_setup_bench.to_string())
}

fn write_auto_setup_camera_connect(settings: &Settings) -> Option<String> {
    Some(settings.auto_setup_camera_connect.to_string())
}

fn write_auto_setup_hot_pixel_calibration(settings: &Settings) -> Option<String> {
    Some(settings.auto_setup_hot_pixel_calibration.to_string())
}

fn write_auto_setup_wavegen(settings: &Settings) -> Option<String> {
    Some(settings.auto_setup_wavegen.to_string())
}

fn write_auto_setup_scope(settings: &Settings) -> Option<String> {
    Some(settings.auto_setup_scope.to_string())
}

fn write_bench_wavegen_waveform(settings: &Settings) -> Option<String> {
    Some(
        settings
            .bench_preset
            .wavegen
            .waveform
            .config_value()
            .to_owned(),
    )
}

fn write_bench_wavegen_frequency_hz(settings: &Settings) -> Option<String> {
    Some(format_config_f64(
        settings.bench_preset.wavegen.frequency_hz,
    ))
}

fn write_bench_wavegen_amplitude_vpp(settings: &Settings) -> Option<String> {
    Some(format_config_f64(
        settings.bench_preset.wavegen.amplitude_vpp,
    ))
}

fn write_bench_wavegen_offset_v(settings: &Settings) -> Option<String> {
    Some(format_config_f64(settings.bench_preset.wavegen.offset_v))
}

fn write_bench_wavegen_phase_deg(settings: &Settings) -> Option<String> {
    Some(format_config_f64(settings.bench_preset.wavegen.phase_deg))
}

fn write_bench_wavegen_sync(settings: &Settings) -> Option<String> {
    Some(settings.bench_preset.wavegen.sync.to_string())
}

fn write_bench_scope_ch4_scale_v_per_div(settings: &Settings) -> Option<String> {
    Some(format_config_f64(
        settings.bench_preset.scope.ch4_scale_v_per_div,
    ))
}

fn write_bench_scope_timebase_scale_s_per_div(settings: &Settings) -> Option<String> {
    Some(format_config_f64(
        settings.bench_preset.scope.timebase_scale_s_per_div,
    ))
}

fn write_needle_scope_channel(settings: &Settings) -> Option<String> {
    Some(settings.needle_scope_channel.number().to_string())
}

fn write_needle_soft_limit_min_mm(settings: &Settings) -> Option<String> {
    Some(format_config_f64(settings.needle_soft_limits.min_mm))
}

fn write_needle_soft_limit_max_mm(settings: &Settings) -> Option<String> {
    Some(format_config_f64(settings.needle_soft_limits.max_mm))
}

fn write_needle_lvdt_zero_voltage_v(settings: &Settings) -> Option<String> {
    settings
        .needle_calibration
        .as_ref()
        .map(|calibration| format_config_f64(calibration.zero_voltage_v))
}

fn write_needle_lvdt_volts_per_mm(settings: &Settings) -> Option<String> {
    settings
        .needle_calibration
        .as_ref()
        .map(|calibration| format_config_f64(calibration.volts_per_mm))
}

fn write_needle_lvdt_calibrated_unix_ms(settings: &Settings) -> Option<String> {
    settings
        .needle_calibration
        .as_ref()
        .map(|calibration| calibration.calibrated_unix_ms.to_string())
}

fn write_needle_lvdt_provenance(settings: &Settings) -> Option<String> {
    settings
        .needle_calibration
        .as_ref()
        .map(|calibration| escape(&calibration.provenance))
}

const SETTINGS_CONFIG_KEYS: &[SettingsConfigKeyDescriptor] = &[
    SettingsConfigKeyDescriptor {
        name: "output_dir",
        load: load_output_dir,
        write: write_output_dir,
    },
    SettingsConfigKeyDescriptor {
        name: "accumulation_ms",
        load: load_accumulation_ms,
        write: write_accumulation_ms,
    },
    SettingsConfigKeyDescriptor {
        name: "fit_to_window",
        load: load_fit_to_window,
        write: write_fit_to_window,
    },
    SettingsConfigKeyDescriptor {
        name: "default_source",
        load: load_default_source,
        write: write_default_source,
    },
    SettingsConfigKeyDescriptor {
        name: "window_size",
        load: load_window_size,
        write: write_window_size,
    },
    SettingsConfigKeyDescriptor {
        name: "theme",
        load: load_theme,
        write: write_theme,
    },
    SettingsConfigKeyDescriptor {
        name: "developer_mode",
        load: load_developer_mode,
        write: write_developer_mode,
    },
    SettingsConfigKeyDescriptor {
        name: "default_centre_view",
        load: load_default_centre_view,
        write: write_default_centre_view,
    },
    SettingsConfigKeyDescriptor {
        name: "darken_bench_displays",
        load: load_darken_bench_displays,
        write: write_darken_bench_displays,
    },
    SettingsConfigKeyDescriptor {
        name: "voice_commands",
        load: load_voice_commands,
        write: write_voice_commands,
    },
    SettingsConfigKeyDescriptor {
        name: "auto_setup_bench",
        load: load_auto_setup_bench,
        write: write_auto_setup_bench,
    },
    SettingsConfigKeyDescriptor {
        name: "auto_setup_camera_connect",
        load: load_auto_setup_camera_connect,
        write: write_auto_setup_camera_connect,
    },
    SettingsConfigKeyDescriptor {
        name: "auto_setup_hot_pixel_calibration",
        load: load_auto_setup_hot_pixel_calibration,
        write: write_auto_setup_hot_pixel_calibration,
    },
    SettingsConfigKeyDescriptor {
        name: "auto_setup_wavegen",
        load: load_auto_setup_wavegen,
        write: write_auto_setup_wavegen,
    },
    SettingsConfigKeyDescriptor {
        name: "auto_setup_scope",
        load: load_auto_setup_scope,
        write: write_auto_setup_scope,
    },
    SettingsConfigKeyDescriptor {
        name: "bench_wavegen_waveform",
        load: load_bench_wavegen_waveform,
        write: write_bench_wavegen_waveform,
    },
    SettingsConfigKeyDescriptor {
        name: "bench_wavegen_frequency_hz",
        load: load_bench_wavegen_frequency_hz,
        write: write_bench_wavegen_frequency_hz,
    },
    SettingsConfigKeyDescriptor {
        name: "bench_wavegen_amplitude_vpp",
        load: load_bench_wavegen_amplitude_vpp,
        write: write_bench_wavegen_amplitude_vpp,
    },
    SettingsConfigKeyDescriptor {
        name: "bench_wavegen_offset_v",
        load: load_bench_wavegen_offset_v,
        write: write_bench_wavegen_offset_v,
    },
    SettingsConfigKeyDescriptor {
        name: "bench_wavegen_phase_deg",
        load: load_bench_wavegen_phase_deg,
        write: write_bench_wavegen_phase_deg,
    },
    SettingsConfigKeyDescriptor {
        name: "bench_wavegen_sync",
        load: load_bench_wavegen_sync,
        write: write_bench_wavegen_sync,
    },
    SettingsConfigKeyDescriptor {
        name: "bench_scope_ch4_scale_v_per_div",
        load: load_bench_scope_ch4_scale_v_per_div,
        write: write_bench_scope_ch4_scale_v_per_div,
    },
    SettingsConfigKeyDescriptor {
        name: "bench_scope_timebase_scale_s_per_div",
        load: load_bench_scope_timebase_scale_s_per_div,
        write: write_bench_scope_timebase_scale_s_per_div,
    },
    SettingsConfigKeyDescriptor {
        name: "needle_scope_channel",
        load: load_needle_scope_channel,
        write: write_needle_scope_channel,
    },
    SettingsConfigKeyDescriptor {
        name: "needle_soft_limit_min_mm",
        load: load_needle_soft_limit_min_mm,
        write: write_needle_soft_limit_min_mm,
    },
    SettingsConfigKeyDescriptor {
        name: "needle_soft_limit_max_mm",
        load: load_needle_soft_limit_max_mm,
        write: write_needle_soft_limit_max_mm,
    },
    SettingsConfigKeyDescriptor {
        name: "needle_lvdt_zero_voltage_v",
        load: load_needle_lvdt_zero_voltage_v,
        write: write_needle_lvdt_zero_voltage_v,
    },
    SettingsConfigKeyDescriptor {
        name: "needle_lvdt_volts_per_mm",
        load: load_needle_lvdt_volts_per_mm,
        write: write_needle_lvdt_volts_per_mm,
    },
    SettingsConfigKeyDescriptor {
        name: "needle_lvdt_calibrated_unix_ms",
        load: load_needle_lvdt_calibrated_unix_ms,
        write: write_needle_lvdt_calibrated_unix_ms,
    },
    SettingsConfigKeyDescriptor {
        name: "needle_lvdt_provenance",
        load: load_needle_lvdt_provenance,
        write: write_needle_lvdt_provenance,
    },
];

fn format_config_f64(value: f64) -> String {
    if value == 0.0 {
        "0".to_owned()
    } else {
        format!("{value}")
    }
}

impl Settings {
    pub(crate) fn load_outcome_from(path: &Path) -> Result<Option<Self>, SettingsLoadError> {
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
        let mut loader = SettingsConfigLoader::new(path);
        for (index, line) in contents.lines().enumerate() {
            let line_number = index + 1;
            let (key, value) =
                line.split_once('=')
                    .ok_or_else(|| SettingsLoadError::Malformed {
                        path: path.to_path_buf(),
                        line: line_number,
                        reason: "expected key=value".into(),
                    })?;
            let parsed_key = match parse_settings_config_key(key) {
                Ok(parsed_key) => parsed_key,
                Err(SettingsConfigKeyParseError::UnknownKey) => {
                    return Err(SettingsLoadError::Malformed {
                        path: path.to_path_buf(),
                        line: line_number,
                        reason: format!("unknown settings key {key}"),
                    });
                }
                Err(SettingsConfigKeyParseError::UnknownShortcut) => {
                    return Err(SettingsLoadError::Malformed {
                        path: path.to_path_buf(),
                        line: line_number,
                        reason: format!("unknown playback shortcut {key}"),
                    });
                }
            };
            loader.line = line_number;
            match parsed_key {
                ParsedSettingsConfigKey::Descriptor(descriptor) => {
                    (descriptor.load)(&mut loader, key, value)?;
                }
                ParsedSettingsConfigKey::Shortcut(action) => {
                    let bindings = value
                        .split(';')
                        .filter(|binding| !binding.trim().is_empty())
                        .map(str::to_owned)
                        .collect();
                    if let Err(error) = loader
                        .settings
                        .playback_shortcuts
                        .set_bindings_for_load(action, bindings)
                    {
                        return Err(loader.malformed(error.to_string()));
                    }
                }
            }
        }
        let settings = loader.finish()?;
        Ok(Some(settings))
    }

    fn lock_save() -> Result<std::sync::MutexGuard<'static, ()>, String> {
        match SAVE_LOCK.get_or_init(|| Mutex::new(())).lock() {
            Ok(guard) => Ok(guard),
            Err(error) => Err(format!(
                "Settings save lock is poisoned. Restart Prophesee Capture, then try again: {error}"
            )),
        }
    }

    fn lock_shared(shared: &Arc<Mutex<Self>>) -> Result<std::sync::MutexGuard<'_, Self>, String> {
        match shared.lock() {
            Ok(guard) => Ok(guard),
            Err(error) => Err(format!(
                "Settings state lock is poisoned. Restart Prophesee Capture, then try again: {error}"
            )),
        }
    }

    pub(crate) fn save_shared_to(shared: &Arc<Mutex<Self>>, path: &Path) -> Result<(), String> {
        let _guard = Self::lock_save()?;
        let latest = Self::lock_shared(shared)?.clone();
        latest.save_to_unlocked(path)
    }

    pub(crate) fn recover_shared(
        shared: &Arc<Mutex<Self>>,
        path: &Path,
    ) -> Result<PathBuf, String> {
        let _guard = Self::lock_save()?;
        let latest = Self::lock_shared(shared)?.clone();
        latest.recover_to_unlocked(path)
    }

    #[cfg(test)]
    pub(crate) fn recover_to(&self, path: &Path) -> Result<PathBuf, String> {
        let _guard = Self::lock_save()?;
        self.recover_to_unlocked(path)
    }

    #[cfg(test)]
    pub(crate) fn save_to(&self, path: &Path) -> Result<(), String> {
        let _guard = Self::lock_save()?;
        self.save_to_unlocked(path)
    }

    fn save_to_unlocked(&self, path: &Path) -> Result<(), String> {
        self.validate().map_err(|error| error.to_string())?;
        if let Err(error) = Self::load_outcome_from(path) {
            return Err(format!(
                "Preferences were not saved because the existing file needs explicit recovery: {error}"
            ));
        }
        self.write_to_unlocked(path)
    }

    fn recover_to_unlocked(&self, path: &Path) -> Result<PathBuf, String> {
        self.validate().map_err(|error| error.to_string())?;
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
        let mut created = false;
        let backup_result = (|| -> Result<(), SettingsStorageFailure> {
            let mut original = fs::File::open(path).map_err(|error| {
                SettingsStorageFailure::new("preserve damaged preferences", error)
            })?;
            let mut preserved = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&backup)
                .map_err(|error| {
                    SettingsStorageFailure::new("create damaged-preferences backup", error)
                })?;
            created = true;
            io::copy(&mut original, &mut preserved).map_err(|error| {
                SettingsStorageFailure::new("preserve damaged preferences", error)
            })?;
            preserved.flush().map_err(|error| {
                SettingsStorageFailure::new("flush damaged-preferences backup", error)
            })?;
            preserved.sync_all().map_err(|error| {
                SettingsStorageFailure::new("sync damaged-preferences backup", error)
            })?;
            drop(preserved);
            SettingsStorageFailure::directory(&backup).map_err(|error| {
                SettingsStorageFailure::new("sync damaged-preferences backup", error)
            })?;
            Ok(())
        })();
        if let Err(failure) = backup_result {
            let failure = if created {
                failure
                    .with_cleanup(SettingsStorageFailure::remove_temporary(&backup))
                    .with_cleanup(SettingsStorageFailure::directory(&backup))
            } else {
                failure
            };
            return Err(failure.to_string());
        }
        self.write_to_unlocked(path)?;
        Ok(backup)
    }

    fn render_config(&self) -> String {
        let mut body = String::new();
        for descriptor in SETTINGS_CONFIG_KEYS {
            if let Some(value) = (descriptor.write)(self) {
                body.push_str(descriptor.name);
                body.push('=');
                body.push_str(&value);
                body.push('\n');
            }
        }
        for (action, bindings) in self.playback_shortcuts.config_pairs() {
            body.push_str(&format!("{CONFIG_SHORTCUT_PREFIX}{action}={bindings}\n"));
        }
        body
    }

    fn write_to_unlocked(&self, path: &Path) -> Result<(), String> {
        self.validate().map_err(|error| error.to_string())?;
        let parent = path
            .parent()
            .ok_or_else(|| "The settings file has no parent folder.".to_string())?;
        fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create settings directory: {e}"))?;
        let body = self.render_config();
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(
                    "Could not replace settings: destination is a symbolic link.".to_string(),
                );
            }
            Ok(metadata) if metadata.is_dir() => {
                return Err("Could not replace settings: destination is a directory.".to_string());
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("Could not inspect settings destination: {error}")),
        }
        write_rendered_settings(&SettingsFileStorage { path }, &body)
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    #[test]
    fn poisoned_settings_state_reports_a_lock_failure() {
        let shared = Arc::new(Mutex::new(Settings::default()));
        let poison_target = Arc::clone(&shared);
        std::thread::spawn(move || {
            let _guard = poison_target
                .lock()
                .expect("lock settings state for poison");
            std::panic::panic_any("poison settings state");
        })
        .join()
        .expect_err("poisoning thread must panic");
        let store = SettingsStore::new(shared, PathBuf::from("unused-settings.conf"));
        let snapshot_error = store.snapshot().expect_err("poisoned snapshot must fail");
        assert!(snapshot_error.contains("poisoned"));
        let apply_error = store
            .apply(SettingsCommand::SetDeveloperMode(true))
            .expect_err("poisoned apply must fail");
        assert!(apply_error.contains("poisoned"));
    }

    use super::*;
    use crate::needle_model::NeedleSoftLimits;
    use crate::playback_shortcuts::{PLAYBACK_ACTIONS, PlaybackShortcuts};
    use native_instruments::{BenchPreset, ScopePreset, WavegenPreset};

    #[test]
    fn unknown_settings_keys_are_rejected_without_rewriting() {
        let directory = tempfile::tempdir().expect("settings store test operation");
        let path = directory.path().join("unknown.conf");
        let original =
            b"output_dir=/tmp/events\naccumulation_ms=50\nfit_to_window=true\nunknown_key=value\n";
        fs::write(&path, original).expect("settings store test operation");
        let outcome = Settings::load_outcome_from(&path);
        assert!(
            matches!(
                outcome,
                Err(SettingsLoadError::Malformed { line: 4, ref reason, .. })
                    if reason.contains("unknown settings key unknown_key")
            ),
            "{outcome:?}"
        );
        assert!(Settings::default().save_to(&path).is_err());
        assert_eq!(
            fs::read(&path).expect("settings store test operation"),
            original
        );

        let shortcut_path = directory.path().join("unknown-shortcut.conf");
        let original = b"output_dir=/tmp/events\naccumulation_ms=50\nfit_to_window=true\nshortcut.unknown_action=space\n";
        fs::write(&shortcut_path, original).expect("settings store test operation");
        let outcome = Settings::load_outcome_from(&shortcut_path);
        assert!(
            matches!(
                outcome,
                Err(SettingsLoadError::Malformed { line: 4, ref reason, .. })
                    if reason.contains("unknown playback shortcut shortcut.unknown_action")
            ),
            "{outcome:?}"
        );
        assert!(Settings::default().save_to(&shortcut_path).is_err());
        assert_eq!(
            fs::read(&shortcut_path).expect("settings store test operation"),
            original
        );
    }

    #[test]
    fn every_settings_key_round_trips_through_parse_and_write() {
        let directory = tempfile::tempdir().expect("settings store test operation");
        let path = directory.path().join("all-keys.conf");
        let mut shortcuts = PlaybackShortcuts::default();
        shortcuts
            .replace(PlaybackAction::TogglePlayback, "shift-space")
            .expect("settings store test operation");
        let calibration = NeedleCalibration {
            zero_voltage_v: 0.125,
            volts_per_mm: 0.85,
            calibrated_unix_ms: 1_765_000_000_000,
            provenance: "Two-point % fixture\nline".into(),
        };
        let custom = Settings {
            output_dir: PathBuf::from("/tmp/events%\nfixture"),
            accumulation_ms: 120,
            fit_to_window: false,
            default_source: DefaultSource::Replay,
            window_size: WindowSize::Compact,
            theme: ThemeMode::Light,
            playback_shortcuts: shortcuts,
            developer_mode: true,
            default_centre_view: CentreView::Needle,
            darken_bench_displays: true,
            voice_commands: false,
            auto_setup_bench: true,
            auto_setup_camera_connect: false,
            auto_setup_hot_pixel_calibration: true,
            auto_setup_wavegen: false,
            auto_setup_scope: false,
            bench_preset: BenchPreset {
                wavegen: WavegenPreset {
                    waveform: WaveformFunction::Square,
                    frequency_hz: 1.25,
                    amplitude_vpp: 1.5,
                    offset_v: 0.4,
                    phase_deg: 30.0,
                    sync: false,
                },
                scope: ScopePreset {
                    ch4_scale_v_per_div: 0.5,
                    timebase_scale_s_per_div: 0.2,
                },
            },
            needle_scope_channel: ScopeChannel::Two,
            needle_calibration: Some(calibration),
            needle_soft_limits: NeedleSoftLimits {
                min_mm: -1.5,
                max_mm: 1.5,
            },
        };
        custom
            .save_to(&path)
            .expect("settings store test operation");
        let body = fs::read_to_string(&path).expect("settings store test operation");
        let written: Vec<&str> = body
            .lines()
            .map(|line| {
                line.split_once('=')
                    .expect("settings store test operation")
                    .0
            })
            .collect();
        assert_eq!(
            written.len(),
            SETTINGS_CONFIG_KEYS.len() + PLAYBACK_ACTIONS.len()
        );
        for descriptor in SETTINGS_CONFIG_KEYS {
            assert_eq!(
                written
                    .iter()
                    .filter(|key| **key == descriptor.name)
                    .count(),
                1,
                "descriptor {} must be written once",
                descriptor.name
            );
            match parse_settings_config_key(descriptor.name).expect("settings store test operation")
            {
                ParsedSettingsConfigKey::Descriptor(parsed) => {
                    assert_eq!(parsed.name, descriptor.name);
                }
                ParsedSettingsConfigKey::Shortcut(_) => {
                    panic!("{} parsed as a shortcut", descriptor.name);
                }
            }
        }
        for action in PLAYBACK_ACTIONS {
            let key = format!("{CONFIG_SHORTCUT_PREFIX}{}", action.config_key());
            assert_eq!(
                written.iter().filter(|written| **written == key).count(),
                1,
                "shortcut {key} must be written once"
            );
            match parse_settings_config_key(&key).expect("settings store test operation") {
                ParsedSettingsConfigKey::Shortcut(parsed) => assert_eq!(parsed, action),
                ParsedSettingsConfigKey::Descriptor(_) => {
                    panic!("{key} parsed as a fixed key");
                }
            }
        }
        let loaded = Settings::load_outcome_from(&path)
            .expect("settings store test operation")
            .expect("settings store test operation");
        assert_eq!(loaded, custom);
        let mut reversed: Vec<&str> = body.lines().collect();
        reversed.reverse();
        fs::write(&path, reversed.join("\n")).expect("settings store test operation");
        let loaded = Settings::load_outcome_from(&path)
            .expect("settings store test operation")
            .expect("settings store test operation");
        assert_eq!(loaded, custom);
    }

    #[test]
    fn atomic_settings_save_preserves_prior_file_without_temporary_leftovers() {
        let directory = tempfile::tempdir().expect("settings store test operation");
        let path = directory.path().join("preferences.conf");
        Settings::default()
            .save_to(&path)
            .expect("settings store test operation");
        let updated = Settings::default()
            .apply_commands(&[SettingsCommand::SetAccumulationMs(80)])
            .expect("settings store test operation");
        updated
            .save_to(&path)
            .expect("settings store test operation");
        let loaded = Settings::load_outcome_from(&path)
            .expect("settings store test operation")
            .expect("settings store test operation");
        assert_eq!(loaded.accumulation_ms, 80);
        let names = fs::read_dir(directory.path())
            .expect("settings store test operation")
            .map(|entry| entry.expect("settings store test operation").file_name())
            .collect::<Vec<_>>();
        assert_eq!(names, vec![std::ffi::OsString::from("preferences.conf")]);
    }

    #[test]
    fn corrupt_lossy_preferences_require_explicit_durable_recovery() {
        let directory = tempfile::tempdir().expect("settings store test operation");
        let path = directory.path().join("corrupt.conf");
        let original = b"output_dir=/captures\naccumulation_ms=50\nfit_to_window=true\n\xff\xfe\n";
        fs::write(&path, original).expect("settings store test operation");
        assert!(matches!(
            Settings::load_outcome_from(&path),
            Err(SettingsLoadError::Read { .. })
        ));
        assert!(Settings::default().save_to(&path).is_err());
        assert_eq!(
            fs::read(&path).expect("settings store test operation"),
            original
        );
        let backup = Settings::default()
            .recover_to(&path)
            .expect("settings store test operation");
        assert_eq!(
            fs::read(&backup).expect("settings store test operation"),
            original
        );
        assert_eq!(
            Settings::load_outcome_from(&path).expect("settings store test operation"),
            Some(Settings::default())
        );
        assert!(Settings::default().recover_to(&path).is_err());
        let leftovers = fs::read_dir(directory.path())
            .expect("settings store test operation")
            .map(|entry| entry.expect("settings store test operation").file_name())
            .filter(|name| name.to_string_lossy().ends_with(".tmp"))
            .collect::<Vec<_>>();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn settings_save_rejects_symlink_and_directory_destinations_without_touching_them() {
        let directory = tempfile::tempdir().expect("settings store test operation");
        let target = directory.path().join("target.conf");
        Settings::default()
            .save_to(&target)
            .expect("settings store test operation");
        let known_good = fs::read(&target).expect("settings store test operation");
        let link = directory.path().join("link.conf");
        std::os::unix::fs::symlink(&target, &link).expect("settings store test operation");
        assert!(Settings::default().save_to(&link).is_err());
        assert!(
            fs::symlink_metadata(&link)
                .expect("settings store test operation")
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            fs::read(&target).expect("settings store test operation"),
            known_good
        );
        let destination = directory.path().join("destination.conf");
        fs::create_dir(&destination).expect("settings store test operation");
        assert!(Settings::default().save_to(&destination).is_err());
        assert!(destination.is_dir());
        let dangling = directory.path().join("dangling.conf");
        std::os::unix::fs::symlink(directory.path().join("missing"), &dangling)
            .expect("settings store test operation");
        assert!(Settings::default().save_to(&dangling).is_err());
        assert_eq!(
            fs::read_link(&dangling).expect("settings store test operation"),
            directory.path().join("missing")
        );
        assert!(!directory.path().join("missing").exists());
    }

    #[test]
    fn settings_recovery_backups_are_exclusive_and_refuse_valid_sources() {
        let directory = tempfile::tempdir().expect("settings store test operation");
        let path = directory.path().join("recovery.conf");
        let first_corrupt = b"output_dir=/captures\naccumulation_ms=50\nfit_to_window=true\n\xff\n";
        fs::write(&path, first_corrupt).expect("settings store test operation");
        let first_backup = Settings::default()
            .recover_to(&path)
            .expect("settings store test operation");
        assert_eq!(
            fs::read(&first_backup).expect("settings store test operation"),
            first_corrupt
        );
        let valid_bytes = fs::read(&path).expect("settings store test operation");
        assert!(Settings::default().recover_to(&path).is_err());
        assert_eq!(
            fs::read(&path).expect("settings store test operation"),
            valid_bytes
        );
        let second_corrupt = b"malformed-preferences-without-separator\n";
        fs::write(&path, second_corrupt).expect("settings store test operation");
        let second_backup = Settings::default()
            .recover_to(&path)
            .expect("settings store test operation");
        assert_ne!(first_backup, second_backup);
        assert_eq!(
            fs::read(&first_backup).expect("settings store test operation"),
            first_corrupt
        );
        assert_eq!(
            fs::read(&second_backup).expect("settings store test operation"),
            second_corrupt
        );
        assert_eq!(
            Settings::load_outcome_from(&path).expect("settings store test operation"),
            Some(Settings::default())
        );
        let mut names = fs::read_dir(directory.path())
            .expect("settings store test operation")
            .map(|entry| {
                entry
                    .expect("settings store test operation")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect::<Vec<_>>();
        names.sort();
        assert!(
            names
                .iter()
                .all(|name| !name.ends_with(".tmp") && !name.ends_with(".partial")),
            "{names:?}"
        );
        assert_eq!(names.len(), 3);
    }

    #[test]
    fn settings_atomic_write_rename_failure_removes_temporary_and_preserves_destination() {
        let directory = tempfile::tempdir().expect("settings store test operation");
        let path = directory.path().join("destination.conf");
        fs::create_dir(&path).expect("settings store test operation");
        fs::write(path.join("keep"), b"known-good").expect("settings store test operation");
        let error =
            SettingsStorageFailure::write_atomic(&path, b"output_dir=/tmp/events\n").unwrap_err();
        assert!(error.to_string().contains("Could not replace settings"));
        assert!(path.is_dir());
        assert_eq!(
            fs::read(path.join("keep")).expect("settings store test operation"),
            b"known-good"
        );
        let names = fs::read_dir(directory.path())
            .expect("settings store test operation")
            .map(|entry| {
                entry
                    .expect("settings store test operation")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect::<Vec<_>>();
        assert_eq!(names, vec!["destination.conf".to_owned()]);
    }

    #[test]
    fn settings_save_failure_before_rename_leaves_existing_preferences_untouched() {
        let directory = tempfile::tempdir().expect("settings store test operation");
        let file_parent = directory.path().join("not-a-directory");
        fs::write(&file_parent, b"keep").expect("settings store test operation");
        let path = file_parent.join("settings.conf");
        assert!(Settings::default().save_to(&path).is_err());
        assert_eq!(
            fs::read(&file_parent).expect("settings store test operation"),
            b"keep"
        );
        let names = fs::read_dir(directory.path())
            .expect("settings store test operation")
            .map(|entry| entry.expect("settings store test operation").file_name())
            .collect::<Vec<_>>();
        assert_eq!(names, vec![std::ffi::OsString::from("not-a-directory")]);
    }

    struct MemorySettingsStorage {
        contents: std::cell::RefCell<Option<String>>,
        fail_read: bool,
        fail_write: bool,
    }

    impl app_service_core::SettingsStorage for MemorySettingsStorage {
        fn read(&self) -> Result<Option<String>, app_service_core::SettingsStorageError> {
            if self.fail_read {
                return Err(app_service_core::SettingsStorageError::read(io::Error::other(
                    "unreadable",
                )));
            }
            Ok(self.contents.borrow().clone())
        }

        fn write_atomic(
            &self,
            content: &str,
        ) -> Result<(), app_service_core::SettingsStorageError> {
            if self.fail_write {
                return Err(app_service_core::SettingsStorageError::write(
                    io::Error::other("disk full"),
                ));
            }
            *self.contents.borrow_mut() = Some(content.to_owned());
            Ok(())
        }
    }

    #[test]
    fn core_storage_seam_round_trip_and_failures_are_injectable() {
        let settings = Settings {
            accumulation_ms: 80,
            output_dir: PathBuf::from("/tmp/events%\nfixture"),
            ..Default::default()
        };
        let storage = MemorySettingsStorage {
            contents: std::cell::RefCell::new(None),
            fail_read: false,
            fail_write: false,
        };
        write_rendered_settings(&storage, &settings.render_config())
            .expect("settings store test operation");
        let written = storage
            .contents
            .borrow()
            .clone()
            .expect("rendered settings body");
        assert!(written.contains("output_dir=/tmp/events%25%0Afixture\n"));
        assert!(written.contains("shortcut.toggle_playback=space;k\n"));
        let directory = tempfile::tempdir().expect("settings store test operation");
        let path = directory.path().join("seam.conf");
        fs::write(&path, &written).expect("settings store test operation");
        let loaded = Settings::load_outcome_from(&path)
            .expect("settings store test operation")
            .expect("settings store test operation");
        assert_eq!(loaded.accumulation_ms, 80);
        assert_eq!(loaded.output_dir, settings.output_dir);
        assert_eq!(loaded.playback_shortcuts, settings.playback_shortcuts);
        assert_eq!(
            storage.read().expect("settings store test operation"),
            Some(written)
        );

        let failing = MemorySettingsStorage {
            contents: std::cell::RefCell::new(Some("theme=dark\n".into())),
            fail_read: true,
            fail_write: true,
        };
        let read_error = failing.read().expect_err("injected read failure");
        assert!(matches!(
            read_error,
            app_service_core::SettingsStorageError::Read { .. }
        ));
        assert!(read_error.to_string().contains("unreadable"));
        assert_eq!(
            write_rendered_settings(&failing, &settings.render_config()),
            Err("disk full".to_owned())
        );
        let contents = failing.contents.borrow().clone();
        assert_eq!(contents.as_deref(), Some("theme=dark\n"));
    }

    #[test]
    fn file_storage_seam_distinguishes_missing_unreadable_and_invalid_utf8() {
        let directory = tempfile::tempdir().expect("settings store test operation");
        let missing = directory.path().join("missing.conf");
        let missing_storage = SettingsFileStorage {
            path: missing.as_path(),
        };
        assert_eq!(
            missing_storage
                .read()
                .expect("settings store test operation"),
            None
        );
        write_rendered_settings(&missing_storage, &Settings::default().render_config())
            .expect("settings store test operation");
        assert!(
            missing_storage
                .read()
                .expect("settings store test operation")
                .expect("settings store test operation")
                .contains("accumulation_ms=50\n")
        );
        let invalid = directory.path().join("invalid-utf8.conf");
        fs::write(&invalid, [0xff, 0xfe]).expect("settings store test operation");
        let invalid_storage = SettingsFileStorage {
            path: invalid.as_path(),
        };
        assert!(matches!(
            invalid_storage.read(),
            Err(app_service_core::SettingsStorageError::Read { .. })
        ));
        assert!(matches!(
            Settings::load_outcome_from(&invalid),
            Err(SettingsLoadError::Read { .. })
        ));
        assert_eq!(
            fs::read(&invalid).expect("settings store test operation"),
            vec![0xff, 0xfe]
        );
    }

    #[test]
    fn legacy_preferences_without_newer_keys_load_without_rewriting() {
        let directory = tempfile::tempdir().expect("settings store test operation");
        let path = directory.path().join("legacy.conf");
        let original = b"output_dir=/captures\naccumulation_ms=80\nfit_to_window=false\n";
        fs::write(&path, original).expect("settings store test operation");
        let loaded = Settings::load_outcome_from(&path)
            .expect("settings store test operation")
            .expect("settings store test operation");
        assert_eq!(loaded.default_source, DefaultSource::Camera);
        assert_eq!(loaded.accumulation_ms, 80);
        assert_eq!(loaded.playback_shortcuts, PlaybackShortcuts::default());
        assert!(loaded.needle_calibration().is_none());
        assert_eq!(
            fs::read(&path).expect("settings store test operation"),
            original
        );
        let legacy_core = app_service_core::parse_settings(
            "auto_connect_camera=false\ncalibrate_hot_pixels=true\ndarken_displays=true\n",
        );
        assert!(legacy_core.issues.iter().any(|issue| matches!(
            issue,
            app_service_core::SettingsIssue::LegacyKey { from, to, .. }
                if from == "auto_connect_camera" && to == "auto_setup_camera_connect"
        )));
        assert!(!legacy_core.settings.auto_setup_camera_connect);
        assert!(legacy_core.settings.auto_setup_hot_pixel_calibration);
        assert!(legacy_core.settings.darken_bench_displays);
    }
}
