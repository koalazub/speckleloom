use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

use native_instruments::{ScopeChannel, WaveformFunction};

use crate::needle_model::NeedleCalibration;
use crate::playback_shortcuts::PlaybackAction;

use super::model::{
    CentreView, DefaultSource, Settings, SettingsCommand, SettingsLoadError, ThemeMode, WindowSize,
    preferences_revision,
};

static SAVE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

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
        let settings = self
            .shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Ok((settings.clone(), preferences_revision()))
    }

    pub(crate) fn apply_commands(
        &self,
        commands: &[SettingsCommand],
    ) -> Result<(Settings, u64), String> {
        let mut value = self
            .shared
            .lock()
            .map_err(|_| "Another settings change is still saving. Try again.".to_owned())?;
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
    NeedleScopeChannel,
    NeedleSoftLimitMinMm,
    NeedleSoftLimitMaxMm,
    NeedleLvdtZeroVoltageV,
    NeedleLvdtVoltsPerMm,
    NeedleLvdtCalibratedUnixMs,
    NeedleLvdtProvenance,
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
            "needle_scope_channel" => Self::NeedleScopeChannel,
            "needle_soft_limit_min_mm" => Self::NeedleSoftLimitMinMm,
            "needle_soft_limit_max_mm" => Self::NeedleSoftLimitMaxMm,
            "needle_lvdt_zero_voltage_v" => Self::NeedleLvdtZeroVoltageV,
            "needle_lvdt_volts_per_mm" => Self::NeedleLvdtVoltsPerMm,
            "needle_lvdt_calibrated_unix_ms" => Self::NeedleLvdtCalibratedUnixMs,
            "needle_lvdt_provenance" => Self::NeedleLvdtProvenance,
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
    path: &Path,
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
    path: &Path,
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
        let mut settings = Self::default();
        let mut needle_zero_voltage_v: Option<f64> = None;
        let mut needle_volts_per_mm: Option<f64> = None;
        let mut needle_calibrated_unix_ms: Option<u64> = None;
        let mut needle_provenance: Option<String> = None;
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
                            reason: "default_centre_view must be events, split, piezo or needle"
                                .into(),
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
                SettingsConfigKey::NeedleScopeChannel => {
                    settings.needle_scope_channel =
                        ScopeChannel::parse(value).ok_or_else(|| SettingsLoadError::Malformed {
                            path: path.to_path_buf(),
                            line: line_number,
                            reason: "needle_scope_channel must be 1, 2, 3 or 4".into(),
                        })?;
                }
                SettingsConfigKey::NeedleSoftLimitMinMm => {
                    settings.needle_soft_limits.min_mm =
                        parse_config_f64(key, value, path, line_number)?;
                }
                SettingsConfigKey::NeedleSoftLimitMaxMm => {
                    settings.needle_soft_limits.max_mm =
                        parse_config_f64(key, value, path, line_number)?;
                }
                SettingsConfigKey::NeedleLvdtZeroVoltageV => {
                    needle_zero_voltage_v = Some(parse_config_f64(key, value, path, line_number)?);
                }
                SettingsConfigKey::NeedleLvdtVoltsPerMm => {
                    needle_volts_per_mm = Some(parse_config_f64(key, value, path, line_number)?);
                }
                SettingsConfigKey::NeedleLvdtCalibratedUnixMs => {
                    needle_calibrated_unix_ms =
                        Some(
                            value
                                .parse()
                                .map_err(|error| SettingsLoadError::Malformed {
                                    path: path.to_path_buf(),
                                    line: line_number,
                                    reason: format!(
                                        "invalid needle_lvdt_calibrated_unix_ms: {error}"
                                    ),
                                })?,
                        );
                }
                SettingsConfigKey::NeedleLvdtProvenance => {
                    needle_provenance =
                        Some(
                            unescape(value).map_err(|reason| SettingsLoadError::Malformed {
                                path: path.to_path_buf(),
                                line: line_number,
                                reason,
                            })?,
                        );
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
        if needle_zero_voltage_v.is_some()
            || needle_volts_per_mm.is_some()
            || needle_calibrated_unix_ms.is_some()
            || needle_provenance.is_some()
        {
            let Some(zero_voltage_v) = needle_zero_voltage_v else {
                return Err(SettingsLoadError::Invalid {
                    path: path.to_path_buf(),
                    reason: "Needle calibration is incomplete: zero voltage is missing.".into(),
                });
            };
            let Some(volts_per_mm) = needle_volts_per_mm else {
                return Err(SettingsLoadError::Invalid {
                    path: path.to_path_buf(),
                    reason: "Needle calibration is incomplete: slope is missing.".into(),
                });
            };
            let Some(calibrated_unix_ms) = needle_calibrated_unix_ms else {
                return Err(SettingsLoadError::Invalid {
                    path: path.to_path_buf(),
                    reason: "Needle calibration is incomplete: timestamp is missing.".into(),
                });
            };
            let Some(provenance) = needle_provenance else {
                return Err(SettingsLoadError::Invalid {
                    path: path.to_path_buf(),
                    reason: "Needle calibration is incomplete: provenance is missing.".into(),
                });
            };
            settings.needle_calibration = Some(NeedleCalibration {
                zero_voltage_v,
                volts_per_mm,
                calibrated_unix_ms,
                provenance,
            });
        }
        settings
            .validate()
            .map_err(|reason| SettingsLoadError::Invalid {
                path: path.to_path_buf(),
                reason: reason.to_string(),
            })?;
        Ok(Some(settings))
    }

    pub(crate) fn save_shared_to(shared: &Arc<Mutex<Self>>, path: &Path) -> Result<(), String> {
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

    pub(crate) fn recover_shared(
        shared: &Arc<Mutex<Self>>,
        path: &Path,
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
    pub(crate) fn recover_to(&self, path: &Path) -> Result<PathBuf, String> {
        let _guard = SAVE_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .map_err(|_| "Settings save lock is poisoned.".to_string())?;
        self.recover_to_unlocked(path)
    }

    #[cfg(test)]
    pub(crate) fn save_to(&self, path: &Path) -> Result<(), String> {
        let _guard = SAVE_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .map_err(|_| "Settings save lock is poisoned.".to_string())?;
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

    fn write_to_unlocked(&self, path: &Path) -> Result<(), String> {
        self.validate().map_err(|error| error.to_string())?;
        let parent = path
            .parent()
            .ok_or_else(|| "The settings file has no parent folder.".to_string())?;
        fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create settings directory: {e}"))?;
        let mut body = format!(
            "output_dir={}\naccumulation_ms={}\nfit_to_window={}\ndefault_source={}\nwindow_size={}\ntheme={}\ndeveloper_mode={}\ndefault_centre_view={}\ndarken_bench_displays={}\nvoice_commands={}\nauto_setup_bench={}\nauto_setup_camera_connect={}\nauto_setup_hot_pixel_calibration={}\nauto_setup_wavegen={}\nauto_setup_scope={}\nbench_wavegen_waveform={}\nbench_wavegen_frequency_hz={}\nbench_wavegen_amplitude_vpp={}\nbench_wavegen_offset_v={}\nbench_wavegen_phase_deg={}\nbench_wavegen_sync={}\nbench_scope_ch4_scale_v_per_div={}\nbench_scope_timebase_scale_s_per_div={}\nneedle_scope_channel={}\nneedle_soft_limit_min_mm={}\nneedle_soft_limit_max_mm={}\n",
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
            self.needle_scope_channel.number(),
            format_config_f64(self.needle_soft_limits.min_mm),
            format_config_f64(self.needle_soft_limits.max_mm),
        );
        if let Some(calibration) = self.needle_calibration.as_ref() {
            body.push_str(&format!(
                "needle_lvdt_zero_voltage_v={}\nneedle_lvdt_volts_per_mm={}\nneedle_lvdt_calibrated_unix_ms={}\nneedle_lvdt_provenance={}\n",
                format_config_f64(calibration.zero_voltage_v),
                format_config_f64(calibration.volts_per_mm),
                calibration.calibrated_unix_ms,
                escape(&calibration.provenance),
            ));
        }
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
