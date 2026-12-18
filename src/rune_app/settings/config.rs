use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use app_service_core::{PlaybackAction, SettingsStorage, SettingsStorageError};
use native_instruments::{ScopeChannel, WaveformFunction};

use super::model::{
    CentreView, DefaultSource, Preferences, SettingsValidationError, ThemeMode, WindowSize,
};
use super::needle::NeedleCalibration;

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

const CONFIG_SHORTCUT_PREFIX: &str = "shortcut.";

#[derive(Debug)]
pub struct SettingsStorageFailure {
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

pub struct FileSettingsStorage {
    path: PathBuf,
}

impl FileSettingsStorage {
    pub fn new(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
        }
    }
}

impl SettingsStorage for FileSettingsStorage {
    fn read(&self) -> Result<Option<String>, SettingsStorageError> {
        match fs::read_to_string(&self.path) {
            Ok(contents) => Ok(Some(contents)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(SettingsStorageError::read(error)),
        }
    }

    fn write_atomic(&self, content: &str) -> Result<(), SettingsStorageError> {
        SettingsStorageFailure::write_atomic(&self.path, content.as_bytes())
            .map_err(SettingsStorageError::write)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SettingsLoadError {
    #[error("Could not read {}: {source}", .path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: SettingsStorageError,
    },
    #[error("Invalid preferences in {} at line {line}: {reason}", .path.display())]
    Malformed {
        path: PathBuf,
        line: usize,
        reason: String,
    },
    #[error("Invalid preferences in {}: {reason}", .path.display())]
    Invalid { path: PathBuf, reason: String },
}

#[derive(Debug, thiserror::Error)]
pub enum SettingsSaveError {
    #[error("{0}")]
    Validation(#[source] SettingsValidationError),
    #[error("Preferences were not saved because the existing file needs explicit recovery: {source}")]
    ExistingFileNeedsRecovery {
        path: PathBuf,
        #[source]
        source: SettingsLoadError,
    },
    #[error("The settings file has no parent folder.")]
    MissingParent { path: PathBuf },
    #[error("Could not create settings directory: {source}")]
    CreateDirectory {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("Could not inspect settings destination: {source}")]
    InspectDestination {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("Could not replace settings: destination is a symbolic link.")]
    SymbolicLinkDestination { path: PathBuf },
    #[error("Could not replace settings: destination is a directory.")]
    DirectoryDestination { path: PathBuf },
    #[error("{source}")]
    Write {
        path: PathBuf,
        #[source]
        source: SettingsStorageFailure,
    },
    #[error("{source}")]
    Storage {
        path: PathBuf,
        #[source]
        source: SettingsStorageError,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum SettingsRecoveryError {
    #[error("{0}")]
    Validation(#[source] SettingsValidationError),
    #[error("Explicit recovery is only available when the existing preferences are invalid.")]
    NotInvalid { path: PathBuf },
    #[error("{0}")]
    Backup(#[source] SettingsStorageFailure),
    #[error("{0}")]
    Save(#[source] SettingsSaveError),
}

pub fn escape_config_value(value: &str) -> String {
    value
        .replace('%', "%25")
        .replace('\n', "%0A")
        .replace('\r', "%0D")
}

pub fn unescape_config_value(value: &str) -> Result<String, String> {
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch == '%' {
            let code = chars
                .next()
                .ok_or_else(|| "incomplete percent escape in output_dir".to_owned())?
                .to_ascii_uppercase();
            match code {
                '2' if chars.next() == Some('5') => out.push('%'),
                '0' => match chars
                    .next()
                    .ok_or_else(|| "incomplete percent escape in output_dir".to_owned())?
                {
                    'A' | 'a' => out.push('\n'),
                    'D' | 'd' => out.push('\r'),
                    _ => return Err("invalid percent escape in output_dir".to_owned()),
                },
                _ => return Err("invalid percent escape in output_dir".to_owned()),
            }
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

pub fn format_config_f64(value: f64) -> String {
    if value == 0.0 {
        "0".to_owned()
    } else {
        format!("{value}")
    }
}

pub fn render_preferences(settings: &Preferences) -> String {
    let core = &settings.core;
    let mut body = String::new();
    body.push_str("output_dir=");
    body.push_str(&escape_config_value(&core.output_dir));
    body.push('\n');
    body.push_str(&format!("accumulation_ms={}\n", core.accumulation_ms));
    body.push_str(&format!("fit_to_window={}\n", settings.fit_to_window));
    body.push_str(&format!(
        "default_source={}\n",
        DefaultSource::from_core(core.default_source).config_value()
    ));
    body.push_str(&format!(
        "window_size={}\n",
        WindowSize::from_core(core.window_size).config_value()
    ));
    body.push_str(&format!(
        "theme={}\n",
        ThemeMode::from_core(core.theme).config_value()
    ));
    body.push_str(&format!("developer_mode={}\n", core.developer_mode));
    body.push_str(&format!(
        "default_centre_view={}\n",
        settings.default_centre_view.config_value()
    ));
    body.push_str(&format!(
        "darken_bench_displays={}\n",
        core.darken_bench_displays
    ));
    body.push_str(&format!("voice_commands={}\n", core.voice_commands));
    body.push_str(&format!("auto_setup_bench={}\n", core.auto_setup_bench));
    body.push_str(&format!(
        "auto_setup_camera_connect={}\n",
        core.auto_setup_camera_connect
    ));
    body.push_str(&format!(
        "auto_setup_hot_pixel_calibration={}\n",
        core.auto_setup_hot_pixel_calibration
    ));
    body.push_str(&format!(
        "auto_setup_wavegen={}\n",
        core.auto_setup_wavegen
    ));
    body.push_str(&format!("auto_setup_scope={}\n", core.auto_setup_scope));
    let preset = settings.bench_preset;
    body.push_str(&format!(
        "bench_wavegen_waveform={}\n",
        preset.wavegen.waveform.config_value()
    ));
    body.push_str(&format!(
        "bench_wavegen_frequency_hz={}\n",
        format_config_f64(preset.wavegen.frequency_hz)
    ));
    body.push_str(&format!(
        "bench_wavegen_amplitude_vpp={}\n",
        format_config_f64(preset.wavegen.amplitude_vpp)
    ));
    body.push_str(&format!(
        "bench_wavegen_offset_v={}\n",
        format_config_f64(preset.wavegen.offset_v)
    ));
    body.push_str(&format!(
        "bench_wavegen_phase_deg={}\n",
        format_config_f64(preset.wavegen.phase_deg)
    ));
    body.push_str(&format!(
        "bench_wavegen_sync={}\n",
        preset.wavegen.sync
    ));
    body.push_str(&format!(
        "bench_scope_ch4_scale_v_per_div={}\n",
        format_config_f64(preset.scope.ch4_scale_v_per_div)
    ));
    body.push_str(&format!(
        "bench_scope_timebase_scale_s_per_div={}\n",
        format_config_f64(preset.scope.timebase_scale_s_per_div)
    ));
    body.push_str(&format!(
        "needle_scope_channel={}\n",
        settings.needle_scope_channel.number()
    ));
    body.push_str(&format!(
        "needle_soft_limit_min_mm={}\n",
        format_config_f64(settings.needle_soft_limits.min_mm)
    ));
    body.push_str(&format!(
        "needle_soft_limit_max_mm={}\n",
        format_config_f64(settings.needle_soft_limits.max_mm)
    ));
    if let Some(calibration) = settings.needle_calibration.as_ref() {
        body.push_str(&format!(
            "needle_lvdt_zero_voltage_v={}\n",
            format_config_f64(calibration.zero_voltage_v)
        ));
        body.push_str(&format!(
            "needle_lvdt_volts_per_mm={}\n",
            format_config_f64(calibration.volts_per_mm)
        ));
        body.push_str(&format!(
            "needle_lvdt_calibrated_unix_ms={}\n",
            calibration.calibrated_unix_ms
        ));
        body.push_str(&format!(
            "needle_lvdt_provenance={}\n",
            escape_config_value(&calibration.provenance)
        ));
    }
    for (action, bindings) in core.playback_shortcuts.config_pairs() {
        body.push_str(&format!("{action}={bindings}\n"));
    }
    body
}

struct SettingsConfigLoader {
    settings: Preferences,
    path: PathBuf,
    line: usize,
    needle_zero_voltage_v: Option<f64>,
    needle_volts_per_mm: Option<f64>,
    needle_calibrated_unix_ms: Option<u64>,
    needle_provenance: Option<String>,
}

impl SettingsConfigLoader {
    fn new(path: &Path) -> Self {
        Self {
            settings: Preferences::default(),
            path: path.to_path_buf(),
            line: 1,
            needle_zero_voltage_v: None,
            needle_volts_per_mm: None,
            needle_calibrated_unix_ms: None,
            needle_provenance: None,
        }
    }

    fn malformed(&self, reason: impl Into<String>) -> SettingsLoadError {
        SettingsLoadError::Malformed {
            path: self.path.clone(),
            line: self.line,
            reason: reason.into(),
        }
    }

    fn parse_bool(&self, key: &str, value: &str) -> Result<bool, SettingsLoadError> {
        match value.parse() {
            Ok(parsed) => Ok(parsed),
            Err(error) => Err(self.malformed(format!("invalid {key}: {error}"))),
        }
    }

    fn parse_f64(&self, key: &str, value: &str) -> Result<f64, SettingsLoadError> {
        let parsed: f64 = match value.parse() {
            Ok(parsed) => parsed,
            Err(error) => return Err(self.malformed(format!("invalid {key}: {error}"))),
        };
        if !parsed.is_finite() {
            return Err(self.malformed(format!("invalid {key}: must be a finite number")));
        }
        Ok(parsed)
    }

    fn unescape(&self, value: &str) -> Result<String, SettingsLoadError> {
        match unescape_config_value(value) {
            Ok(unescaped) => Ok(unescaped),
            Err(reason) => Err(self.malformed(reason)),
        }
    }

    fn apply_key(&mut self, key: &str, value: &str) -> Result<(), SettingsLoadError> {
        match key {
            "output_dir" => {
                let parsed = self.unescape(value)?;
                self.settings.core.output_dir = parsed;
            }
            "accumulation_ms" => {
                let parsed = match value.parse::<u32>() {
                    Ok(parsed) => parsed,
                    Err(error) => return Err(self.malformed(format!("invalid {key}: {error}"))),
                };
                self.settings.core.accumulation_ms = parsed;
            }
            "fit_to_window" => {
                self.settings.fit_to_window = self.parse_bool(key, value)?;
            }
            "default_source" => {
                let parsed = DefaultSource::parse(value).ok_or_else(|| {
                    self.malformed(format!("{key} must be camera or replay"))
                })?;
                self.settings.core.default_source = parsed.to_core();
            }
            "window_size" => {
                let parsed = WindowSize::parse(value).ok_or_else(|| {
                    self.malformed(format!(
                        "{key} must be match_display, large, medium or compact"
                    ))
                })?;
                self.settings.core.window_size = parsed.to_core();
            }
            "theme" => {
                let parsed = ThemeMode::parse(value).ok_or_else(|| {
                    self.malformed(format!("{key} must be dark, light or system"))
                })?;
                self.settings.core.theme = parsed.to_core();
            }
            "developer_mode" => {
                self.settings.core.developer_mode = self.parse_bool(key, value)?;
            }
            "default_centre_view" => {
                let parsed = CentreView::parse(value).ok_or_else(|| {
                    self.malformed(format!("{key} must be events, split, piezo or needle"))
                })?;
                self.settings.default_centre_view = parsed;
            }
            "darken_bench_displays" => {
                self.settings.core.darken_bench_displays = self.parse_bool(key, value)?;
            }
            "voice_commands" => {
                self.settings.core.voice_commands = self.parse_bool(key, value)?;
            }
            "auto_setup_bench" => {
                self.settings.core.auto_setup_bench = self.parse_bool(key, value)?;
            }
            "auto_setup_camera_connect" => {
                self.settings.core.auto_setup_camera_connect = self.parse_bool(key, value)?;
            }
            "auto_setup_hot_pixel_calibration" => {
                self.settings.core.auto_setup_hot_pixel_calibration =
                    self.parse_bool(key, value)?;
            }
            "auto_setup_wavegen" => {
                self.settings.core.auto_setup_wavegen = self.parse_bool(key, value)?;
            }
            "auto_setup_scope" => {
                self.settings.core.auto_setup_scope = self.parse_bool(key, value)?;
            }
            "bench_wavegen_waveform" => {
                let parsed = WaveformFunction::parse(value).ok_or_else(|| {
                    self.malformed(format!(
                        "{key} must be sine, square, ramp, pulse, noise or dc"
                    ))
                })?;
                self.settings.bench_preset.wavegen.waveform = parsed;
            }
            "bench_wavegen_frequency_hz" => {
                self.settings.bench_preset.wavegen.frequency_hz = self.parse_f64(key, value)?;
            }
            "bench_wavegen_amplitude_vpp" => {
                self.settings.bench_preset.wavegen.amplitude_vpp = self.parse_f64(key, value)?;
            }
            "bench_wavegen_offset_v" => {
                self.settings.bench_preset.wavegen.offset_v = self.parse_f64(key, value)?;
            }
            "bench_wavegen_phase_deg" => {
                self.settings.bench_preset.wavegen.phase_deg = self.parse_f64(key, value)?;
            }
            "bench_wavegen_sync" => {
                self.settings.bench_preset.wavegen.sync = self.parse_bool(key, value)?;
            }
            "bench_scope_ch4_scale_v_per_div" => {
                self.settings.bench_preset.scope.ch4_scale_v_per_div =
                    self.parse_f64(key, value)?;
            }
            "bench_scope_timebase_scale_s_per_div" => {
                self.settings.bench_preset.scope.timebase_scale_s_per_div =
                    self.parse_f64(key, value)?;
            }
            "needle_scope_channel" => {
                let parsed = ScopeChannel::parse(value).ok_or_else(|| {
                    self.malformed(format!("{key} must be 1, 2, 3 or 4"))
                })?;
                self.settings.needle_scope_channel = parsed;
            }
            "needle_soft_limit_min_mm" => {
                self.settings.needle_soft_limits.min_mm = self.parse_f64(key, value)?;
            }
            "needle_soft_limit_max_mm" => {
                self.settings.needle_soft_limits.max_mm = self.parse_f64(key, value)?;
            }
            "needle_lvdt_zero_voltage_v" => {
                self.needle_zero_voltage_v = Some(self.parse_f64(key, value)?);
            }
            "needle_lvdt_volts_per_mm" => {
                self.needle_volts_per_mm = Some(self.parse_f64(key, value)?);
            }
            "needle_lvdt_calibrated_unix_ms" => {
                let parsed = match value.parse::<u64>() {
                    Ok(parsed) => parsed,
                    Err(error) => return Err(self.malformed(format!("invalid {key}: {error}"))),
                };
                self.needle_calibrated_unix_ms = Some(parsed);
            }
            "needle_lvdt_provenance" => {
                self.needle_provenance = Some(self.unescape(value)?);
            }
            _ => {
                return Err(self.malformed(format!("unknown settings key {key}")));
            }
        }
        Ok(())
    }

    fn finish(self) -> Result<Preferences, SettingsLoadError> {
        let SettingsConfigLoader {
            mut settings,
            path,
            needle_zero_voltage_v,
            needle_volts_per_mm,
            needle_calibrated_unix_ms,
            needle_provenance,
            ..
        } = self;
        if needle_zero_voltage_v.is_some()
            || needle_volts_per_mm.is_some()
            || needle_calibrated_unix_ms.is_some()
            || needle_provenance.is_some()
        {
            let Some(zero_voltage_v) = needle_zero_voltage_v else {
                return Err(SettingsLoadError::Invalid {
                    path,
                    reason: "Needle calibration is incomplete: zero voltage is missing.".to_owned(),
                });
            };
            let Some(volts_per_mm) = needle_volts_per_mm else {
                return Err(SettingsLoadError::Invalid {
                    path,
                    reason: "Needle calibration is incomplete: slope is missing.".to_owned(),
                });
            };
            let Some(calibrated_unix_ms) = needle_calibrated_unix_ms else {
                return Err(SettingsLoadError::Invalid {
                    path,
                    reason: "Needle calibration is incomplete: timestamp is missing.".to_owned(),
                });
            };
            let Some(provenance) = needle_provenance else {
                return Err(SettingsLoadError::Invalid {
                    path,
                    reason: "Needle calibration is incomplete: provenance is missing.".to_owned(),
                });
            };
            settings.needle_calibration = Some(NeedleCalibration {
                zero_voltage_v,
                volts_per_mm,
                calibrated_unix_ms,
                provenance,
            });
        }
        match settings.validate() {
            Ok(()) => Ok(settings),
            Err(reason) => Err(SettingsLoadError::Invalid {
                path,
                reason: reason.to_string(),
            }),
        }
    }
}

pub fn parse_preferences(text: &str, path: &Path) -> Result<Preferences, SettingsLoadError> {
    let mut loader = SettingsConfigLoader::new(path);
    for (index, line) in text.lines().enumerate() {
        let line_number = index + 1;
        let (key, value) = line.split_once('=').ok_or_else(|| SettingsLoadError::Malformed {
            path: path.to_path_buf(),
            line: line_number,
            reason: "expected key=value".to_owned(),
        })?;
        loader.line = line_number;
        if let Some(action_key) = key.strip_prefix(CONFIG_SHORTCUT_PREFIX) {
            let Some(action) = PlaybackAction::from_config_key(action_key) else {
                return Err(loader.malformed(format!("unknown playback shortcut {key}")));
            };
            let bindings = value
                .split(';')
                .filter(|binding| !binding.trim().is_empty())
                .map(str::to_owned)
                .collect();
            if let Err(error) = loader
                .settings
                .core
                .playback_shortcuts
                .set_bindings_for_load(action, bindings)
            {
                return Err(loader.malformed(error.to_string()));
            }
            continue;
        }
        loader.apply_key(key, value)?;
    }
    loader.finish()
}

pub fn load_preferences_with_storage<S: SettingsStorage>(
    storage: &S,
    path: &Path,
) -> Result<Option<Preferences>, SettingsLoadError> {
    match storage.read() {
        Ok(Some(text)) => parse_preferences(&text, path).map(Some),
        Ok(None) => Ok(None),
        Err(source) => Err(SettingsLoadError::Read {
            path: path.to_path_buf(),
            source,
        }),
    }
}

pub fn load_preferences_outcome_from(
    path: &Path,
) -> Result<Option<Preferences>, SettingsLoadError> {
    load_preferences_with_storage(&FileSettingsStorage::new(path), path)
}

pub fn save_preferences_with_storage<S: SettingsStorage>(
    storage: &S,
    settings: &Preferences,
) -> Result<(), SettingsSaveError> {
    settings
        .validate()
        .map_err(SettingsSaveError::Validation)?;
    let rendered = render_preferences(settings);
    match storage.write_atomic(&rendered) {
        Ok(()) => Ok(()),
        Err(source) => Err(SettingsSaveError::Storage {
            path: PathBuf::new(),
            source,
        }),
    }
}

fn write_preferences_to_path(
    settings: &Preferences,
    path: &Path,
) -> Result<(), SettingsSaveError> {
    settings
        .validate()
        .map_err(SettingsSaveError::Validation)?;
    let Some(parent) = path.parent() else {
        return Err(SettingsSaveError::MissingParent {
            path: path.to_path_buf(),
        });
    };
    fs::create_dir_all(parent).map_err(|source| SettingsSaveError::CreateDirectory {
        path: parent.to_path_buf(),
        source,
    })?;
    let body = render_preferences(settings);
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(SettingsSaveError::SymbolicLinkDestination {
                path: path.to_path_buf(),
            });
        }
        Ok(metadata) if metadata.is_dir() => {
            return Err(SettingsSaveError::DirectoryDestination {
                path: path.to_path_buf(),
            });
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(source) => {
            return Err(SettingsSaveError::InspectDestination {
                path: path.to_path_buf(),
                source,
            });
        }
    }
    SettingsStorageFailure::write_atomic(path, body.as_bytes()).map_err(|source| {
        SettingsSaveError::Write {
            path: path.to_path_buf(),
            source,
        }
    })
}

pub fn save_preferences_to(settings: &Preferences, path: &Path) -> Result<(), SettingsSaveError> {
    settings
        .validate()
        .map_err(SettingsSaveError::Validation)?;
    if let Err(source) = load_preferences_outcome_from(path) {
        return Err(SettingsSaveError::ExistingFileNeedsRecovery {
            path: path.to_path_buf(),
            source,
        });
    }
    write_preferences_to_path(settings, path)
}

fn preserve_damaged_file(source_path: &Path, backup_path: &Path) -> Result<(), SettingsStorageFailure> {
    let mut original = fs::File::open(source_path)
        .map_err(|error| SettingsStorageFailure::new("preserve damaged preferences", error))?;
    let mut created = false;
    let result = (|| -> Result<(), SettingsStorageFailure> {
        let mut preserved = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(backup_path)
            .map_err(|error| {
                SettingsStorageFailure::new("create damaged-preferences backup", error)
            })?;
        created = true;
        io::copy(&mut original, &mut preserved)
            .map_err(|error| SettingsStorageFailure::new("preserve damaged preferences", error))?;
        preserved
            .flush()
            .map_err(|error| SettingsStorageFailure::new("flush damaged-preferences backup", error))?;
        preserved.sync_all().map_err(|error| {
            SettingsStorageFailure::new("sync damaged-preferences backup", error)
        })?;
        drop(preserved);
        SettingsStorageFailure::directory(backup_path)
            .map_err(|error| SettingsStorageFailure::new("sync damaged-preferences backup", error))?;
        Ok(())
    })();
    if let Err(failure) = result {
        let failure = if created {
            failure
                .with_cleanup(SettingsStorageFailure::remove_temporary(backup_path))
                .with_cleanup(SettingsStorageFailure::directory(backup_path))
        } else {
            failure
        };
        return Err(failure);
    }
    Ok(())
}

pub fn recover_preferences_to(
    settings: &Preferences,
    path: &Path,
) -> Result<PathBuf, SettingsRecoveryError> {
    settings
        .validate()
        .map_err(SettingsRecoveryError::Validation)?;
    if load_preferences_outcome_from(path).is_ok() {
        return Err(SettingsRecoveryError::NotInvalid {
            path: path.to_path_buf(),
        });
    }
    let backup = path.with_extension(format!(
        "{}.{}.corrupt",
        std::process::id(),
        TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    preserve_damaged_file(path, &backup).map_err(SettingsRecoveryError::Backup)?;
    write_preferences_to_path(settings, path).map_err(SettingsRecoveryError::Save)?;
    Ok(backup)
}

impl Preferences {
    pub fn load_outcome_from(path: &Path) -> Result<Option<Self>, SettingsLoadError> {
        load_preferences_outcome_from(path)
    }

    pub fn save_to(&self, path: &Path) -> Result<(), SettingsSaveError> {
        save_preferences_to(self, path)
    }

    pub fn recover_to(&self, path: &Path) -> Result<PathBuf, SettingsRecoveryError> {
        recover_preferences_to(self, path)
    }
}
