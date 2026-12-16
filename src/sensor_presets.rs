use super::device_profile::{
    DRIVER_NAME, DRIVER_VERSION, MAX_BIAS_REGISTER, MAX_RATE_LIMITER_EVENTS, MIN_BIAS_REGISTER,
    PIXEL_MASK_WORDS, X_MASK_WORDS, Y_MASK_WORDS,
};
use crate::capture_protocol::{
    configuration::{self, Biases, DeviceSensorConfiguration, Evk4DeviceCapabilities, RateLimiter},
    wire,
};
use std::{
    collections::BTreeMap,
    fmt,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

pub const MAX_PRESET_BYTES: usize = 16 * 1024;
pub const PRESET_EXTENSION: &str = "sensor-preset";
const SCHEMA_VERSION: &str = "1";
const EVK4_MODEL_NAME: &str = "PropheseeEvk4";
const FORMAT: &str = "prophesee-sensor-preset";
const VALUE_ORIGIN: &str = "operator-draft";
const VERIFICATION: &str = "not-asserted";
const MAX_PRESET_FIELDS: usize = 32;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresetIoOperation {
    Open,
    Inspect,
    Read,
    Create,
    Write,
    Publish,
    SyncDirectory,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PresetError {
    InvalidName,
    Configuration(configuration::ConfigurationError),
    BiasRegisterOutOfRange,
    UnsupportedClock,
    RateLimiterOutOfRange,
    TooLarge,
    NotUtf8,
    MalformedLine,
    DuplicateOrTooManyFields,
    MissingField(&'static str),
    UnsupportedConstant {
        field: &'static str,
        expected: &'static str,
    },
    InvalidDecimal(&'static str),
    IntegerRange(&'static str),
    InvalidBoolean(&'static str),
    InvalidMask {
        expected: usize,
    },
    MaskWordRange,
    DriverProfileMismatch,
    UnknownOrInapplicableFields,
    InvalidRateLimiterState,
    InvalidExtension,
    MissingUtf8Filename,
    NotRegularFile,
    AlreadyExists,
    TemporaryFileUnavailable,
    Io {
        operation: PresetIoOperation,
        detail: String,
    },
}

impl fmt::Display for PresetError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName => formatter.write_str(
                "Preset name must be 1–128 UTF-8 bytes with no control characters or surrounding whitespace.",
            ),
            Self::Configuration(error) => write!(formatter, "{error}"),
            Self::BiasRegisterOutOfRange => formatter.write_str(
                "Preset bias registers must fit unsigned 8-bit codes. This is not a sensor-safe range.",
            ),
            Self::UnsupportedClock => formatter.write_str("Invalid preset clock."),
            Self::RateLimiterOutOfRange => formatter.write_str(
                "Preset rate limiter exceeds the 22-bit event-count register.",
            ),
            Self::TooLarge => formatter.write_str("Sensor preset exceeds 16 KiB."),
            Self::NotUtf8 => formatter.write_str("Sensor preset must be UTF-8 text."),
            Self::MalformedLine => formatter.write_str("Each preset line must be key=value."),
            Self::DuplicateOrTooManyFields => {
                formatter.write_str("Sensor preset has duplicate fields or too many fields.")
            }
            Self::MissingField(key) => write!(formatter, "Missing preset field: {key}."),
            Self::UnsupportedConstant { field, expected } => {
                write!(formatter, "Unsupported preset {field}; expected {expected}.")
            }
            Self::InvalidDecimal(key) => {
                write!(formatter, "Preset {key} must be an unsigned decimal integer.")
            }
            Self::IntegerRange(key) => {
                write!(formatter, "Preset {key} is outside its integer range.")
            }
            Self::InvalidBoolean(key) => {
                write!(formatter, "Preset {key} must be true or false.")
            }
            Self::InvalidMask { expected } => {
                write!(
                    formatter,
                    "Preset mask requires {expected} unsigned decimal words."
                )
            }
            Self::MaskWordRange => formatter.write_str("Preset mask word exceeds uint64."),
            Self::DriverProfileMismatch => formatter.write_str(
                "Preset driver name, version or sensor model does not match this camera session.",
            ),
            Self::UnknownOrInapplicableFields => {
                formatter.write_str("Sensor preset contains unknown or inapplicable fields.")
            }
            Self::InvalidRateLimiterState => {
                formatter.write_str("Invalid preset rate_limiter state.")
            }
            Self::InvalidExtension => {
                write!(formatter, "Use a .{PRESET_EXTENSION} filename.")
            }
            Self::MissingUtf8Filename => formatter.write_str("Preset filename must be UTF-8."),
            Self::NotRegularFile => {
                formatter.write_str("Sensor preset must be a regular file of at most 16 KiB.")
            }
            Self::AlreadyExists => formatter.write_str(
                "A file already has that name. Choose a new filename; existing presets are never replaced.",
            ),
            Self::TemporaryFileUnavailable => {
                formatter.write_str("Cannot allocate a temporary preset file.")
            }
            Self::Io { operation, detail } => match operation {
                PresetIoOperation::Open => {
                    write!(formatter, "Cannot open sensor preset: {detail}")
                }
                PresetIoOperation::Inspect => {
                    write!(formatter, "Cannot inspect sensor preset: {detail}")
                }
                PresetIoOperation::Read => {
                    write!(formatter, "Cannot read sensor preset: {detail}")
                }
                PresetIoOperation::Create => {
                    write!(formatter, "Cannot create sensor preset: {detail}")
                }
                PresetIoOperation::Write => {
                    write!(formatter, "Cannot write sensor preset: {detail}")
                }
                PresetIoOperation::Publish => {
                    write!(formatter, "Cannot publish sensor preset: {detail}")
                }
                PresetIoOperation::SyncDirectory => {
                    write!(
                        formatter,
                        "Preset was created, but directory sync failed: {detail}"
                    )
                }
            },
        }
    }
}

impl std::error::Error for PresetError {}

impl From<PresetError> for String {
    fn from(error: PresetError) -> Self {
        error.to_string()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BiasSlot {
    Pr,
    Fo,
    Hpf,
    DiffOn,
    Diff,
    DiffOff,
    Inv,
    Refr,
    Reqpuy,
    Reqpux,
    Sendreqpdy,
    Unknown1,
    Unknown2,
}

const BIAS_SLOTS: [BiasSlot; 13] = [
    BiasSlot::Pr,
    BiasSlot::Fo,
    BiasSlot::Hpf,
    BiasSlot::DiffOn,
    BiasSlot::Diff,
    BiasSlot::DiffOff,
    BiasSlot::Inv,
    BiasSlot::Refr,
    BiasSlot::Reqpuy,
    BiasSlot::Reqpux,
    BiasSlot::Sendreqpdy,
    BiasSlot::Unknown1,
    BiasSlot::Unknown2,
];

impl BiasSlot {
    const fn key(self) -> &'static str {
        match self {
            Self::Pr => "biases.pr",
            Self::Fo => "biases.fo",
            Self::Hpf => "biases.hpf",
            Self::DiffOn => "biases.diff_on",
            Self::Diff => "biases.diff",
            Self::DiffOff => "biases.diff_off",
            Self::Inv => "biases.inv",
            Self::Refr => "biases.refr",
            Self::Reqpuy => "biases.reqpuy",
            Self::Reqpux => "biases.reqpux",
            Self::Sendreqpdy => "biases.sendreqpdy",
            Self::Unknown1 => "biases.unknown_1",
            Self::Unknown2 => "biases.unknown_2",
        }
    }

    fn get(self, biases: &Biases) -> i16 {
        match self {
            Self::Pr => biases.pr,
            Self::Fo => biases.fo,
            Self::Hpf => biases.hpf,
            Self::DiffOn => biases.diff_on,
            Self::Diff => biases.diff,
            Self::DiffOff => biases.diff_off,
            Self::Inv => biases.inv,
            Self::Refr => biases.refr,
            Self::Reqpuy => biases.reqpuy,
            Self::Reqpux => biases.reqpux,
            Self::Sendreqpdy => biases.sendreqpdy,
            Self::Unknown1 => biases.unknown_1,
            Self::Unknown2 => biases.unknown_2,
        }
    }

    fn set(self, biases: &mut Biases, value: i16) {
        match self {
            Self::Pr => biases.pr = value,
            Self::Fo => biases.fo = value,
            Self::Hpf => biases.hpf = value,
            Self::DiffOn => biases.diff_on = value,
            Self::Diff => biases.diff = value,
            Self::DiffOff => biases.diff_off = value,
            Self::Inv => biases.inv = value,
            Self::Refr => biases.refr = value,
            Self::Reqpuy => biases.reqpuy = value,
            Self::Reqpux => biases.reqpux = value,
            Self::Sendreqpdy => biases.sendreqpdy = value,
            Self::Unknown1 => biases.unknown_1 = value,
            Self::Unknown2 => biases.unknown_2 = value,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PresetField {
    Format,
    SchemaVersion,
    Name,
    DriverName,
    DriverVersion,
    DriverModel,
    ValueOrigin,
    HardwareVerification,
    Bias(BiasSlot),
    XMask,
    YMask,
    PixelMask,
    MaskIntersectionOnly,
    EnableExternalTrigger,
    EnableOutput,
    Clock,
    RateLimiter,
    RateLimiterReferencePeriodUs,
    RateLimiterMaximumEventsPerPeriod,
}

const PRESET_SCHEMA: [PresetField; 31] = [
    PresetField::Format,
    PresetField::SchemaVersion,
    PresetField::Name,
    PresetField::DriverName,
    PresetField::DriverVersion,
    PresetField::DriverModel,
    PresetField::ValueOrigin,
    PresetField::HardwareVerification,
    PresetField::Bias(BiasSlot::Pr),
    PresetField::Bias(BiasSlot::Fo),
    PresetField::Bias(BiasSlot::Hpf),
    PresetField::Bias(BiasSlot::DiffOn),
    PresetField::Bias(BiasSlot::Diff),
    PresetField::Bias(BiasSlot::DiffOff),
    PresetField::Bias(BiasSlot::Inv),
    PresetField::Bias(BiasSlot::Refr),
    PresetField::Bias(BiasSlot::Reqpuy),
    PresetField::Bias(BiasSlot::Reqpux),
    PresetField::Bias(BiasSlot::Sendreqpdy),
    PresetField::Bias(BiasSlot::Unknown1),
    PresetField::Bias(BiasSlot::Unknown2),
    PresetField::XMask,
    PresetField::YMask,
    PresetField::PixelMask,
    PresetField::MaskIntersectionOnly,
    PresetField::EnableExternalTrigger,
    PresetField::EnableOutput,
    PresetField::Clock,
    PresetField::RateLimiter,
    PresetField::RateLimiterReferencePeriodUs,
    PresetField::RateLimiterMaximumEventsPerPeriod,
];

impl PresetField {
    const fn key(self) -> &'static str {
        match self {
            Self::Format => "format",
            Self::SchemaVersion => "schema_version",
            Self::Name => "name",
            Self::DriverName => "driver.name",
            Self::DriverVersion => "driver.version",
            Self::DriverModel => "driver.model",
            Self::ValueOrigin => "value_origin",
            Self::HardwareVerification => "hardware_verification",
            Self::Bias(slot) => slot.key(),
            Self::XMask => "x_mask",
            Self::YMask => "y_mask",
            Self::PixelMask => "pixel_mask",
            Self::MaskIntersectionOnly => "mask_intersection_only",
            Self::EnableExternalTrigger => "enable_external_trigger",
            Self::EnableOutput => "enable_output",
            Self::Clock => "clock",
            Self::RateLimiter => "rate_limiter",
            Self::RateLimiterReferencePeriodUs => "rate_limiter.reference_period_us",
            Self::RateLimiterMaximumEventsPerPeriod => "rate_limiter.maximum_events_per_period",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresetDriver {
    name: String,
    version: String,
    model: String,
}

impl PresetDriver {
    pub fn from_capabilities(capabilities: &Evk4DeviceCapabilities) -> Result<Self, PresetError> {
        if capabilities.model != wire::DeviceModel::PropheseeEvk4
            || capabilities.driver_name != DRIVER_NAME
            || capabilities.driver_version != DRIVER_VERSION
        {
            return Err(PresetError::DriverProfileMismatch);
        }
        Ok(Self {
            name: capabilities.driver_name.clone(),
            version: capabilities.driver_version.clone(),
            model: EVK4_MODEL_NAME.into(),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn label(&self) -> String {
        format!("{} {} / {}", self.name(), self.version(), self.model())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SensorPreset {
    name: String,
    driver: PresetDriver,
    configuration: DeviceSensorConfiguration,
}

impl SensorPreset {
    pub fn from_draft(
        name: String,
        driver: PresetDriver,
        configuration: DeviceSensorConfiguration,
    ) -> Result<Self, PresetError> {
        validate_name(&name)?;
        validate_configuration(&configuration)?;
        Ok(Self {
            name,
            driver,
            configuration,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn driver(&self) -> &PresetDriver {
        &self.driver
    }

    pub fn configuration(&self) -> &DeviceSensorConfiguration {
        &self.configuration
    }

    fn encode(&self) -> Result<Vec<u8>, PresetError> {
        validate_name(&self.name)?;
        validate_configuration(&self.configuration)?;
        let configuration = &self.configuration;
        let mut text = String::new();
        for field in PRESET_SCHEMA {
            let value = match field {
                PresetField::Format => FORMAT.to_owned(),
                PresetField::SchemaVersion => SCHEMA_VERSION.to_owned(),
                PresetField::Name => self.name.clone(),
                PresetField::DriverName => self.driver.name.clone(),
                PresetField::DriverVersion => self.driver.version.clone(),
                PresetField::DriverModel => self.driver.model.clone(),
                PresetField::ValueOrigin => VALUE_ORIGIN.to_owned(),
                PresetField::HardwareVerification => VERIFICATION.to_owned(),
                PresetField::Bias(slot) => slot.get(&configuration.biases).to_string(),
                PresetField::XMask => encode_mask(&configuration.x_mask),
                PresetField::YMask => encode_mask(&configuration.y_mask),
                PresetField::PixelMask => encode_mask(&configuration.pixel_mask),
                PresetField::MaskIntersectionOnly => {
                    configuration.mask_intersection_only.to_string()
                }
                PresetField::EnableExternalTrigger => {
                    configuration.enable_external_trigger.to_string()
                }
                PresetField::EnableOutput => configuration.enable_output.to_string(),
                PresetField::Clock => encode_clock(configuration.clock)?.to_owned(),
                PresetField::RateLimiter => if configuration.rate_limiter.is_some() {
                    "enabled"
                } else {
                    "disabled"
                }
                .to_owned(),
                PresetField::RateLimiterReferencePeriodUs => {
                    let Some(rate) = configuration.rate_limiter.as_ref() else {
                        continue;
                    };
                    rate.reference_period_us.to_string()
                }
                PresetField::RateLimiterMaximumEventsPerPeriod => {
                    let Some(rate) = configuration.rate_limiter.as_ref() else {
                        continue;
                    };
                    rate.maximum_events_per_period.to_string()
                }
            };
            text.push_str(field.key());
            text.push('=');
            text.push_str(&value);
            text.push('\n');
        }
        if text.len() > MAX_PRESET_BYTES {
            return Err(PresetError::TooLarge);
        }
        Ok(text.into_bytes())
    }

    fn decode(bytes: &[u8], expected_driver: &PresetDriver) -> Result<Self, PresetError> {
        if bytes.len() > MAX_PRESET_BYTES {
            return Err(PresetError::TooLarge);
        }
        let text = std::str::from_utf8(bytes).map_err(|_| PresetError::NotUtf8)?;
        let mut fields = BTreeMap::new();
        for line in text.lines() {
            let (key, value) = line.split_once('=').ok_or(PresetError::MalformedLine)?;
            if fields.len() >= MAX_PRESET_FIELDS || fields.insert(key, value).is_some() {
                return Err(PresetError::DuplicateOrTooManyFields);
            }
        }
        let mut builder = PresetBuilder::default();
        for field in PRESET_SCHEMA {
            match field {
                PresetField::Format => require(&mut fields, field, FORMAT)?,
                PresetField::SchemaVersion => require(&mut fields, field, SCHEMA_VERSION)?,
                PresetField::Name => {
                    builder.name = Some(take(&mut fields, field)?.to_owned());
                }
                PresetField::DriverName => {
                    builder.driver_name = Some(take(&mut fields, field)?.to_owned());
                }
                PresetField::DriverVersion => {
                    builder.driver_version = Some(take(&mut fields, field)?.to_owned());
                }
                PresetField::DriverModel => {
                    builder.driver_model = Some(take(&mut fields, field)?.to_owned());
                }
                PresetField::ValueOrigin => require(&mut fields, field, VALUE_ORIGIN)?,
                PresetField::HardwareVerification => {
                    require(&mut fields, field, VERIFICATION)?;
                }
                PresetField::Bias(slot) => {
                    let value = number::<i16>(&mut fields, field)?;
                    slot.set(&mut builder.configuration.biases, value);
                }
                PresetField::XMask => {
                    builder.configuration.x_mask =
                        decode_mask(take(&mut fields, field)?, X_MASK_WORDS)?;
                }
                PresetField::YMask => {
                    builder.configuration.y_mask =
                        decode_mask(take(&mut fields, field)?, Y_MASK_WORDS)?;
                }
                PresetField::PixelMask => {
                    builder.configuration.pixel_mask =
                        decode_mask(take(&mut fields, field)?, PIXEL_MASK_WORDS)?;
                }
                PresetField::MaskIntersectionOnly => {
                    builder.configuration.mask_intersection_only = boolean(&mut fields, field)?;
                }
                PresetField::EnableExternalTrigger => {
                    builder.configuration.enable_external_trigger = boolean(&mut fields, field)?;
                }
                PresetField::EnableOutput => {
                    builder.configuration.enable_output = boolean(&mut fields, field)?;
                }
                PresetField::Clock => {
                    builder.configuration.clock = parse_clock(take(&mut fields, field)?)?;
                }
                PresetField::RateLimiter => {
                    builder.rate_limiter = match take(&mut fields, field)? {
                        "disabled" => RateLimiterBuilder::Disabled,
                        "enabled" => RateLimiterBuilder::Enabled {
                            reference_period_us: None,
                            maximum_events_per_period: None,
                        },
                        _ => return Err(PresetError::InvalidRateLimiterState),
                    };
                }
                PresetField::RateLimiterReferencePeriodUs => match &mut builder.rate_limiter {
                    RateLimiterBuilder::Enabled {
                        reference_period_us,
                        ..
                    } => {
                        *reference_period_us = Some(number(&mut fields, field)?);
                    }
                    RateLimiterBuilder::Disabled => {}
                    RateLimiterBuilder::Unset => {
                        return Err(PresetError::MissingField(field.key()));
                    }
                },
                PresetField::RateLimiterMaximumEventsPerPeriod => match &mut builder.rate_limiter {
                    RateLimiterBuilder::Enabled {
                        maximum_events_per_period,
                        ..
                    } => {
                        *maximum_events_per_period = Some(number(&mut fields, field)?);
                    }
                    RateLimiterBuilder::Disabled => {}
                    RateLimiterBuilder::Unset => {
                        return Err(PresetError::MissingField(field.key()));
                    }
                },
            }
        }
        if !fields.is_empty() {
            return Err(PresetError::UnknownOrInapplicableFields);
        }
        let driver = PresetDriver {
            name: builder
                .driver_name
                .ok_or(PresetError::MissingField(PresetField::DriverName.key()))?,
            version: builder
                .driver_version
                .ok_or(PresetError::MissingField(PresetField::DriverVersion.key()))?,
            model: builder
                .driver_model
                .ok_or(PresetError::MissingField(PresetField::DriverModel.key()))?,
        };
        if driver != *expected_driver {
            return Err(PresetError::DriverProfileMismatch);
        }
        builder.configuration.rate_limiter = match builder.rate_limiter {
            RateLimiterBuilder::Disabled => None,
            RateLimiterBuilder::Enabled {
                reference_period_us,
                maximum_events_per_period,
            } => Some(RateLimiter {
                reference_period_us: reference_period_us.ok_or(PresetError::MissingField(
                    PresetField::RateLimiterReferencePeriodUs.key(),
                ))?,
                maximum_events_per_period: maximum_events_per_period.ok_or(
                    PresetError::MissingField(PresetField::RateLimiterMaximumEventsPerPeriod.key()),
                )?,
            }),
            RateLimiterBuilder::Unset => {
                return Err(PresetError::MissingField(PresetField::RateLimiter.key()));
            }
        };
        let name = builder
            .name
            .ok_or(PresetError::MissingField(PresetField::Name.key()))?;
        Self::from_draft(name, driver, builder.configuration)
    }
}

#[derive(Default)]
struct PresetBuilder {
    name: Option<String>,
    driver_name: Option<String>,
    driver_version: Option<String>,
    driver_model: Option<String>,
    configuration: DeviceSensorConfiguration,
    rate_limiter: RateLimiterBuilder,
}

#[derive(Default)]
enum RateLimiterBuilder {
    #[default]
    Unset,
    Disabled,
    Enabled {
        reference_period_us: Option<u16>,
        maximum_events_per_period: Option<u32>,
    },
}

const CLOCK_VALUES: [(wire::ClockValue, &str); 3] = [
    (wire::ClockValue::Internal, "internal"),
    (
        wire::ClockValue::InternalWithOutputEnabled,
        "internal-with-output",
    ),
    (wire::ClockValue::External, "external"),
];

fn encode_clock(clock: wire::ClockValue) -> Result<&'static str, PresetError> {
    CLOCK_VALUES
        .iter()
        .find(|(value, _)| *value == clock)
        .map(|(_, text)| *text)
        .ok_or(PresetError::UnsupportedClock)
}

fn parse_clock(text: &str) -> Result<wire::ClockValue, PresetError> {
    CLOCK_VALUES
        .iter()
        .find(|(_, value)| *value == text)
        .map(|(clock, _)| *clock)
        .ok_or(PresetError::UnsupportedClock)
}

fn validate_name(name: &str) -> Result<(), PresetError> {
    if name.is_empty()
        || name.len() > 128
        || name.trim() != name
        || name.chars().any(char::is_control)
    {
        return Err(PresetError::InvalidName);
    }
    Ok(())
}

fn validate_configuration(config: &DeviceSensorConfiguration) -> Result<(), PresetError> {
    configuration::validate_sensor_configuration(config, None)
        .map_err(PresetError::Configuration)?;
    for slot in BIAS_SLOTS {
        if !(MIN_BIAS_REGISTER..=MAX_BIAS_REGISTER).contains(&slot.get(&config.biases)) {
            return Err(PresetError::BiasRegisterOutOfRange);
        }
    }
    if !CLOCK_VALUES.iter().any(|(clock, _)| *clock == config.clock) {
        return Err(PresetError::UnsupportedClock);
    }
    if config
        .rate_limiter
        .as_ref()
        .is_some_and(|rate| rate.maximum_events_per_period > MAX_RATE_LIMITER_EVENTS)
    {
        return Err(PresetError::RateLimiterOutOfRange);
    }
    Ok(())
}

fn take<'a>(
    fields: &mut BTreeMap<&'a str, &'a str>,
    field: PresetField,
) -> Result<&'a str, PresetError> {
    let key = field.key();
    fields.remove(key).ok_or(PresetError::MissingField(key))
}

fn require<'a>(
    fields: &mut BTreeMap<&'a str, &'a str>,
    field: PresetField,
    expected: &'static str,
) -> Result<(), PresetError> {
    if take(fields, field)? != expected {
        return Err(PresetError::UnsupportedConstant {
            field: field.key(),
            expected,
        });
    }
    Ok(())
}

fn number<'a, T: std::str::FromStr>(
    fields: &mut BTreeMap<&'a str, &'a str>,
    field: PresetField,
) -> Result<T, PresetError> {
    let value = take(fields, field)?;
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(PresetError::InvalidDecimal(field.key()));
    }
    value
        .parse()
        .map_err(|_| PresetError::IntegerRange(field.key()))
}

fn boolean<'a>(
    fields: &mut BTreeMap<&'a str, &'a str>,
    field: PresetField,
) -> Result<bool, PresetError> {
    match take(fields, field)? {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(PresetError::InvalidBoolean(field.key())),
    }
}

fn encode_mask(mask: &[u64]) -> String {
    mask.iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

fn decode_mask(text: &str, length: usize) -> Result<Vec<u64>, PresetError> {
    let mut result = Vec::with_capacity(length);
    for word in text.split(',') {
        if result.len() == length
            || word.is_empty()
            || !word.bytes().all(|byte| byte.is_ascii_digit())
        {
            return Err(PresetError::InvalidMask { expected: length });
        }
        result.push(word.parse().map_err(|_| PresetError::MaskWordRange)?);
    }
    if result.len() != length {
        return Err(PresetError::InvalidMask { expected: length });
    }
    Ok(result)
}

pub fn load(path: &Path, expected_driver: &PresetDriver) -> Result<SensorPreset, PresetError> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| PresetError::Io {
            operation: PresetIoOperation::Open,
            detail: error.to_string(),
        })?;
    let metadata = file.metadata().map_err(|error| PresetError::Io {
        operation: PresetIoOperation::Inspect,
        detail: error.to_string(),
    })?;
    if !metadata.is_file() || metadata.len() > MAX_PRESET_BYTES as u64 {
        return Err(PresetError::NotRegularFile);
    }
    let mut bytes = Vec::new();
    file.take(MAX_PRESET_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| PresetError::Io {
            operation: PresetIoOperation::Read,
            detail: error.to_string(),
        })?;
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
) -> Result<SensorPreset, PresetError> {
    if path.extension().and_then(|value| value.to_str()) != Some(PRESET_EXTENSION) {
        return Err(PresetError::InvalidExtension);
    }
    let name = path
        .file_stem()
        .and_then(|value| value.to_str())
        .ok_or(PresetError::MissingUtf8Filename)?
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
            Err(error) => {
                return Err(PresetError::Io {
                    operation: PresetIoOperation::Create,
                    detail: error.to_string(),
                });
            }
        }
    }
    let (temporary, mut file) = temporary.ok_or(PresetError::TemporaryFileUnavailable)?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| PresetError::Io {
            operation: PresetIoOperation::Write,
            detail: error.to_string(),
        })?;
    drop(file);
    fs::hard_link(&temporary.0, path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::AlreadyExists {
            PresetError::AlreadyExists
        } else {
            PresetError::Io {
                operation: PresetIoOperation::Publish,
                detail: error.to_string(),
            }
        }
    })?;
    drop(temporary);
    File::open(directory)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| PresetError::Io {
            operation: PresetIoOperation::SyncDirectory,
            detail: error.to_string(),
        })?;
    Ok(preset)
}

#[cfg(test)]
#[path = "sensor_presets_tests.rs"]
mod tests;
