use crate::capture_protocol::{
    configuration::{self, Biases, DeviceSensorConfiguration, Evk4DeviceCapabilities, RateLimiter},
    wire,
};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

pub const MAX_PRESET_BYTES: usize = 16 * 1024;
pub const PRESET_EXTENSION: &str = "sensor-preset";
const SCHEMA_VERSION: &str = "1";
const FORMAT: &str = "prophesee-sensor-preset";
const VALUE_ORIGIN: &str = "operator-draft";
const VERIFICATION: &str = "not-asserted";
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresetDriver {
    name: String,
    version: String,
    model: String,
}

impl PresetDriver {
    pub fn from_capabilities(capabilities: &Evk4DeviceCapabilities) -> Result<Self, String> {
        if capabilities.model != wire::DeviceModel::PropheseeEvk4
            || capabilities.driver_name != "neuromorphic_drivers"
            || capabilities.driver_version != "0.17.0"
        {
            return Err(
                "Sensor presets require the native EVK4 neuromorphic_drivers 0.17.0 profile."
                    .into(),
            );
        }
        Ok(Self {
            name: capabilities.driver_name.clone(),
            version: capabilities.driver_version.clone(),
            model: "PropheseeEvk4".into(),
        })
    }

    pub fn label(&self) -> String {
        format!("{} {} / {}", self.name, self.version, self.model)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SensorPreset {
    pub name: String,
    pub driver: PresetDriver,
    pub configuration: DeviceSensorConfiguration,
}

impl SensorPreset {
    pub fn from_draft(
        name: String,
        driver: PresetDriver,
        configuration: DeviceSensorConfiguration,
    ) -> Result<Self, String> {
        validate_name(&name)?;
        validate_configuration(&configuration)?;
        Ok(Self {
            name,
            driver,
            configuration,
        })
    }

    fn encode(&self) -> Result<Vec<u8>, String> {
        validate_name(&self.name)?;
        validate_configuration(&self.configuration)?;
        let config = &self.configuration;
        let mut fields = vec![
            ("format", FORMAT.into()),
            ("schema_version", SCHEMA_VERSION.into()),
            ("name", self.name.clone()),
            ("driver.name", self.driver.name.clone()),
            ("driver.version", self.driver.version.clone()),
            ("driver.model", self.driver.model.clone()),
            ("value_origin", VALUE_ORIGIN.into()),
            ("hardware_verification", VERIFICATION.into()),
            ("biases.pr", config.biases.pr.to_string()),
            ("biases.fo", config.biases.fo.to_string()),
            ("biases.hpf", config.biases.hpf.to_string()),
            ("biases.diff_on", config.biases.diff_on.to_string()),
            ("biases.diff", config.biases.diff.to_string()),
            ("biases.diff_off", config.biases.diff_off.to_string()),
            ("biases.inv", config.biases.inv.to_string()),
            ("biases.refr", config.biases.refr.to_string()),
            ("biases.reqpuy", config.biases.reqpuy.to_string()),
            ("biases.reqpux", config.biases.reqpux.to_string()),
            ("biases.sendreqpdy", config.biases.sendreqpdy.to_string()),
            ("biases.unknown_1", config.biases.unknown_1.to_string()),
            ("biases.unknown_2", config.biases.unknown_2.to_string()),
            ("x_mask", encode_mask(&config.x_mask)),
            ("y_mask", encode_mask(&config.y_mask)),
            ("pixel_mask", encode_mask(&config.pixel_mask)),
            (
                "mask_intersection_only",
                config.mask_intersection_only.to_string(),
            ),
            (
                "enable_external_trigger",
                config.enable_external_trigger.to_string(),
            ),
            ("enable_output", config.enable_output.to_string()),
            (
                "clock",
                match config.clock {
                    wire::ClockValue::Internal => "internal",
                    wire::ClockValue::InternalWithOutputEnabled => "internal-with-output",
                    wire::ClockValue::External => "external",
                    _ => return Err("Invalid preset clock.".into()),
                }
                .into(),
            ),
            (
                "rate_limiter",
                if config.rate_limiter.is_some() {
                    "enabled"
                } else {
                    "disabled"
                }
                .into(),
            ),
        ];
        if let Some(rate) = &config.rate_limiter {
            fields.push((
                "rate_limiter.reference_period_us",
                rate.reference_period_us.to_string(),
            ));
            fields.push((
                "rate_limiter.maximum_events_per_period",
                rate.maximum_events_per_period.to_string(),
            ));
        }
        let text = fields
            .into_iter()
            .map(|(key, value)| format!("{key}={value}\n"))
            .collect::<String>();
        if text.len() > MAX_PRESET_BYTES {
            return Err("Sensor preset exceeds 16 KiB.".into());
        }
        Ok(text.into_bytes())
    }

    fn decode(bytes: &[u8], expected_driver: &PresetDriver) -> Result<Self, String> {
        if bytes.len() > MAX_PRESET_BYTES {
            return Err("Sensor preset exceeds 16 KiB.".into());
        }
        let text = std::str::from_utf8(bytes)
            .map_err(|_| "Sensor preset must be UTF-8 text.".to_string())?;
        let mut fields = BTreeMap::new();
        for line in text.lines() {
            let (key, value) = line
                .split_once('=')
                .ok_or_else(|| "Each preset line must be key=value.".to_string())?;
            if fields.len() >= 32 || fields.insert(key, value).is_some() {
                return Err("Sensor preset has duplicate fields or too many fields.".into());
            }
        }
        require(&mut fields, "format", FORMAT)?;
        require(&mut fields, "schema_version", SCHEMA_VERSION)?;
        require(&mut fields, "value_origin", VALUE_ORIGIN)?;
        require(&mut fields, "hardware_verification", VERIFICATION)?;
        let name = take(&mut fields, "name")?.to_string();
        let driver = PresetDriver {
            name: take(&mut fields, "driver.name")?.into(),
            version: take(&mut fields, "driver.version")?.into(),
            model: take(&mut fields, "driver.model")?.into(),
        };
        if driver != *expected_driver {
            return Err(
                "Preset driver name, version or sensor model does not match this camera session."
                    .into(),
            );
        }
        let configuration = DeviceSensorConfiguration {
            biases: Biases {
                pr: number(&mut fields, "biases.pr")?,
                fo: number(&mut fields, "biases.fo")?,
                hpf: number(&mut fields, "biases.hpf")?,
                diff_on: number(&mut fields, "biases.diff_on")?,
                diff: number(&mut fields, "biases.diff")?,
                diff_off: number(&mut fields, "biases.diff_off")?,
                inv: number(&mut fields, "biases.inv")?,
                refr: number(&mut fields, "biases.refr")?,
                reqpuy: number(&mut fields, "biases.reqpuy")?,
                reqpux: number(&mut fields, "biases.reqpux")?,
                sendreqpdy: number(&mut fields, "biases.sendreqpdy")?,
                unknown_1: number(&mut fields, "biases.unknown_1")?,
                unknown_2: number(&mut fields, "biases.unknown_2")?,
            },
            x_mask: decode_mask(take(&mut fields, "x_mask")?, 20)?,
            y_mask: decode_mask(take(&mut fields, "y_mask")?, 12)?,
            pixel_mask: decode_mask(take(&mut fields, "pixel_mask")?, 21)?,
            mask_intersection_only: boolean(&mut fields, "mask_intersection_only")?,
            enable_external_trigger: boolean(&mut fields, "enable_external_trigger")?,
            enable_output: boolean(&mut fields, "enable_output")?,
            clock: match take(&mut fields, "clock")? {
                "internal" => wire::ClockValue::Internal,
                "internal-with-output" => wire::ClockValue::InternalWithOutputEnabled,
                "external" => wire::ClockValue::External,
                _ => return Err("Invalid preset clock.".into()),
            },
            rate_limiter: match take(&mut fields, "rate_limiter")? {
                "disabled" => None,
                "enabled" => Some(RateLimiter {
                    reference_period_us: number(&mut fields, "rate_limiter.reference_period_us")?,
                    maximum_events_per_period: number(
                        &mut fields,
                        "rate_limiter.maximum_events_per_period",
                    )?,
                }),
                _ => return Err("Invalid preset rate_limiter state.".into()),
            },
        };
        if !fields.is_empty() {
            return Err("Sensor preset contains unknown or inapplicable fields.".into());
        }
        Self::from_draft(name, driver, configuration)
    }
}

fn validate_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.len() > 128
        || name.trim() != name
        || name.chars().any(char::is_control)
    {
        return Err("Preset name must be 1–128 UTF-8 bytes with no control characters or surrounding whitespace.".into());
    }
    Ok(())
}

fn validate_configuration(config: &DeviceSensorConfiguration) -> Result<(), String> {
    configuration::validate_sensor_configuration(config, None)
        .map_err(|error| format!("Invalid preset configuration: {error:?}"))?;
    for value in [
        config.biases.pr,
        config.biases.fo,
        config.biases.hpf,
        config.biases.diff_on,
        config.biases.diff,
        config.biases.diff_off,
        config.biases.inv,
        config.biases.refr,
        config.biases.reqpuy,
        config.biases.reqpux,
        config.biases.sendreqpdy,
        config.biases.unknown_1,
        config.biases.unknown_2,
    ] {
        if !(0..=255).contains(&value) {
            return Err("Preset bias registers must fit unsigned 8-bit codes. This is not a sensor-safe range.".into());
        }
    }
    if !matches!(
        config.clock,
        wire::ClockValue::Internal
            | wire::ClockValue::InternalWithOutputEnabled
            | wire::ClockValue::External
    ) {
        return Err("Invalid preset clock.".into());
    }
    if config
        .rate_limiter
        .as_ref()
        .is_some_and(|rate| rate.maximum_events_per_period > (1 << 22) - 1)
    {
        return Err("Preset rate limiter exceeds the 22-bit event-count register.".into());
    }
    Ok(())
}

fn take<'a>(fields: &mut BTreeMap<&'a str, &'a str>, key: &str) -> Result<&'a str, String> {
    fields
        .remove(key)
        .ok_or_else(|| format!("Missing preset field: {key}."))
}

fn require<'a>(
    fields: &mut BTreeMap<&'a str, &'a str>,
    key: &str,
    expected: &str,
) -> Result<(), String> {
    if take(fields, key)? != expected {
        return Err(format!("Unsupported preset {key}; expected {expected}."));
    }
    Ok(())
}

fn number<'a, T: std::str::FromStr>(
    fields: &mut BTreeMap<&'a str, &'a str>,
    key: &str,
) -> Result<T, String> {
    let value = take(fields, key)?;
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(format!("Preset {key} must be an unsigned decimal integer."));
    }
    value
        .parse()
        .map_err(|_| format!("Preset {key} is outside its integer range."))
}

fn boolean<'a>(fields: &mut BTreeMap<&'a str, &'a str>, key: &str) -> Result<bool, String> {
    match take(fields, key)? {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(format!("Preset {key} must be true or false.")),
    }
}

fn encode_mask(mask: &[u64]) -> String {
    mask.iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

fn decode_mask(text: &str, length: usize) -> Result<Vec<u64>, String> {
    let mut result = Vec::with_capacity(length);
    for word in text.split(',') {
        if result.len() == length
            || word.is_empty()
            || !word.bytes().all(|byte| byte.is_ascii_digit())
        {
            return Err(format!(
                "Preset mask requires {length} unsigned decimal words."
            ));
        }
        result.push(
            word.parse()
                .map_err(|_| "Preset mask word exceeds uint64.".to_string())?,
        );
    }
    if result.len() != length {
        return Err(format!(
            "Preset mask requires {length} unsigned decimal words."
        ));
    }
    Ok(result)
}

pub fn load(path: &Path, expected_driver: &PresetDriver) -> Result<SensorPreset, String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| format!("Cannot open sensor preset: {error}"))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("Cannot inspect sensor preset: {error}"))?;
    if !metadata.is_file() || metadata.len() > MAX_PRESET_BYTES as u64 {
        return Err("Sensor preset must be a regular file of at most 16 KiB.".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_PRESET_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("Cannot read sensor preset: {error}"))?;
    SensorPreset::decode(&bytes, expected_driver)
}

struct TemporaryPreset(PathBuf);

impl Drop for TemporaryPreset {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub fn save_new(
    path: &Path,
    driver: PresetDriver,
    configuration: DeviceSensorConfiguration,
) -> Result<SensorPreset, String> {
    if path.extension().and_then(|value| value.to_str()) != Some(PRESET_EXTENSION) {
        return Err(format!("Use a .{PRESET_EXTENSION} filename."));
    }
    let name = path
        .file_stem()
        .and_then(|value| value.to_str())
        .ok_or_else(|| "Preset filename must be UTF-8.".to_string())?
        .to_string();
    let preset = SensorPreset::from_draft(name, driver, configuration)?;
    let bytes = preset.encode()?;
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut temporary = None;
    for _ in 0..32 {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let candidate = directory.join(format!(
            ".sensor-preset-{}-{sequence}.tmp",
            std::process::id()
        ));
        match OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&candidate)
        {
            Ok(file) => {
                temporary = Some((TemporaryPreset(candidate), file));
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(format!("Cannot create sensor preset: {error}")),
        }
    }
    let (temporary, mut file) =
        temporary.ok_or_else(|| "Cannot allocate a temporary preset file.".to_string())?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("Cannot write sensor preset: {error}"))?;
    drop(file);
    fs::hard_link(&temporary.0, path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::AlreadyExists {
            "A file already has that name. Choose a new filename; existing presets are never replaced.".to_string()
        } else {
            format!("Cannot publish sensor preset: {error}")
        }
    })?;
    drop(temporary);
    File::open(directory)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| format!("Preset was created, but directory sync failed: {error}"))?;
    Ok(preset)
}

#[cfg(test)]
#[path = "sensor_presets_tests.rs"]
mod tests;
