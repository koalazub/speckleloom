use crate::capture_protocol::{
    configuration::{
        self, BiasField, DeviceSensorConfiguration, Evk4DeviceCapabilities, RateLimiter,
    },
    wire,
};
use std::{
    fmt,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

pub const MAX_PRESET_BYTES: usize = 16 * 1024;
pub const PRESET_EXTENSION: &str = "sensor-preset";
const FORMAT: &str = "prophesee-sensor-preset";
const VALUE_ORIGIN: &str = "operator-draft";
const VERIFICATION: &str = "not-asserted";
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

#[derive(Debug)]
pub enum PresetError {
    InvalidName,
    Configuration(configuration::ConfigurationError),
    BiasRegisterOutOfRange,
    UnsupportedClock,
    RateLimiterOutOfRange,
    TooLarge,
    NotUtf8(std::str::Utf8Error),
    MalformedLine,
    DuplicateOrTooManyFields,
    MissingField(PresetField),
    UnsupportedConstant {
        field: PresetField,
        expected: String,
    },
    InvalidDecimal(PresetField),
    IntegerRange {
        field: PresetField,
        source: std::num::ParseIntError,
    },
    InvalidBoolean(PresetField),
    InvalidMask {
        expected: usize,
    },
    MaskWordRange(std::num::ParseIntError),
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
        source: std::io::Error,
    },
}

impl PartialEq for PresetError {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::InvalidName, Self::InvalidName)
            | (Self::BiasRegisterOutOfRange, Self::BiasRegisterOutOfRange)
            | (Self::UnsupportedClock, Self::UnsupportedClock)
            | (Self::RateLimiterOutOfRange, Self::RateLimiterOutOfRange)
            | (Self::TooLarge, Self::TooLarge)
            | (Self::MalformedLine, Self::MalformedLine)
            | (Self::DuplicateOrTooManyFields, Self::DuplicateOrTooManyFields)
            | (Self::DriverProfileMismatch, Self::DriverProfileMismatch)
            | (Self::UnknownOrInapplicableFields, Self::UnknownOrInapplicableFields)
            | (Self::InvalidRateLimiterState, Self::InvalidRateLimiterState)
            | (Self::InvalidExtension, Self::InvalidExtension)
            | (Self::MissingUtf8Filename, Self::MissingUtf8Filename)
            | (Self::NotRegularFile, Self::NotRegularFile)
            | (Self::AlreadyExists, Self::AlreadyExists)
            | (Self::TemporaryFileUnavailable, Self::TemporaryFileUnavailable) => true,
            (Self::Configuration(left), Self::Configuration(right)) => left == right,
            (Self::NotUtf8(left), Self::NotUtf8(right)) => left == right,
            (Self::MissingField(left), Self::MissingField(right)) => left == right,
            (
                Self::UnsupportedConstant {
                    field: left_field,
                    expected: left_expected,
                },
                Self::UnsupportedConstant {
                    field: right_field,
                    expected: right_expected,
                },
            ) => left_field == right_field && left_expected == right_expected,
            (Self::InvalidDecimal(left), Self::InvalidDecimal(right)) => left == right,
            (
                Self::IntegerRange {
                    field: left_field,
                    source: left_source,
                },
                Self::IntegerRange {
                    field: right_field,
                    source: right_source,
                },
            ) => left_field == right_field && left_source.to_string() == right_source.to_string(),
            (Self::InvalidBoolean(left), Self::InvalidBoolean(right)) => left == right,
            (Self::InvalidMask { expected: left }, Self::InvalidMask { expected: right }) => {
                left == right
            }
            (Self::MaskWordRange(left), Self::MaskWordRange(right)) => {
                left.to_string() == right.to_string()
            }
            (
                Self::Io {
                    operation: left_operation,
                    source: left_source,
                },
                Self::Io {
                    operation: right_operation,
                    source: right_source,
                },
            ) => {
                left_operation == right_operation
                    && left_source.kind() == right_source.kind()
                    && left_source.raw_os_error() == right_source.raw_os_error()
            }
            _ => false,
        }
    }
}

impl Eq for PresetError {}

impl fmt::Display for PresetError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName => formatter.write_str(
                "Preset name must be 1–128 UTF-8 bytes with no control characters or surrounding whitespace.",
            ),
            Self::Configuration(error) => write!(formatter, "{error}"),
            Self::NotUtf8(error) => write!(formatter, "Sensor preset must be UTF-8 text: {error}"),
            Self::BiasRegisterOutOfRange => formatter.write_str(
                "Preset bias registers must fit unsigned 8-bit codes. This is not a sensor-safe range.",
            ),
            Self::UnsupportedClock => formatter.write_str("Invalid preset clock."),
            Self::RateLimiterOutOfRange => formatter.write_str(
                "Preset rate limiter exceeds the 22-bit event-count register.",
            ),
            Self::TooLarge => formatter.write_str("Sensor preset exceeds 16 KiB."),
            Self::MalformedLine => formatter.write_str("Each preset line must be key=value."),
            Self::DuplicateOrTooManyFields => {
                formatter.write_str("Sensor preset has duplicate fields or too many fields.")
            }
            Self::MissingField(field) => write!(formatter, "Missing preset field: {field}."),
            Self::UnsupportedConstant { field, expected } => {
                write!(formatter, "Unsupported preset {field}; expected {expected}.")
            }
            Self::InvalidDecimal(field) => {
                write!(
                    formatter,
                    "Preset {field} must be an unsigned decimal integer."
                )
            }
            Self::IntegerRange { field, source } => {
                write!(
                    formatter,
                    "Preset {field} is outside its integer range: {source}"
                )
            }
            Self::InvalidBoolean(field) => {
                write!(formatter, "Preset {field} must be true or false.")
            }
            Self::InvalidMask { expected } => {
                write!(
                    formatter,
                    "Preset mask requires {expected} unsigned decimal words."
                )
            }
            Self::MaskWordRange(source) => {
                write!(formatter, "Preset mask word exceeds uint64: {source}")
            }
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
            Self::Io { operation, source } => match operation {
                PresetIoOperation::Open => {
                    write!(formatter, "Cannot open sensor preset: {source}")
                }
                PresetIoOperation::Inspect => {
                    write!(formatter, "Cannot inspect sensor preset: {source}")
                }
                PresetIoOperation::Read => {
                    write!(formatter, "Cannot read sensor preset: {source}")
                }
                PresetIoOperation::Create => {
                    write!(formatter, "Cannot create sensor preset: {source}")
                }
                PresetIoOperation::Write => {
                    write!(formatter, "Cannot write sensor preset: {source}")
                }
                PresetIoOperation::Publish => {
                    write!(formatter, "Cannot publish sensor preset: {source}")
                }
                PresetIoOperation::SyncDirectory => {
                    write!(
                        formatter,
                        "Preset was created, but directory sync failed: {source}"
                    )
                }
            },
        }
    }
}

impl std::error::Error for PresetError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Configuration(error) => Some(error),
            Self::NotUtf8(error) => Some(error),
            Self::IntegerRange { source, .. } => Some(source),
            Self::MaskWordRange(source) => Some(source),
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<PresetError> for String {
    fn from(error: PresetError) -> Self {
        error.to_string()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresetField {
    Format,
    SchemaVersion,
    Name,
    DriverName,
    DriverVersion,
    DriverModel,
    ValueOrigin,
    HardwareVerification,
    Bias(BiasField),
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PresetFieldKey {
    Static(&'static str),
    Bias(BiasField),
}

impl PresetFieldKey {
    fn matches(self, key: &str) -> bool {
        match self {
            Self::Static(expected) => key == expected,
            Self::Bias(field) => key == field.path(),
        }
    }

    fn write(self, text: &mut String) {
        match self {
            Self::Static(key) => text.push_str(key),
            Self::Bias(field) => text.push_str(field.path()),
        }
    }
}

impl fmt::Display for PresetFieldKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Static(key) => formatter.write_str(key),
            Self::Bias(field) => formatter.write_str(field.path()),
        }
    }
}

impl PresetField {
    const fn key(self) -> PresetFieldKey {
        match self {
            Self::Format => PresetFieldKey::Static("format"),
            Self::SchemaVersion => PresetFieldKey::Static("schema_version"),
            Self::Name => PresetFieldKey::Static("name"),
            Self::DriverName => PresetFieldKey::Static("driver.name"),
            Self::DriverVersion => PresetFieldKey::Static("driver.version"),
            Self::DriverModel => PresetFieldKey::Static("driver.model"),
            Self::ValueOrigin => PresetFieldKey::Static("value_origin"),
            Self::HardwareVerification => PresetFieldKey::Static("hardware_verification"),
            Self::Bias(field) => PresetFieldKey::Bias(field),
            Self::XMask => PresetFieldKey::Static("x_mask"),
            Self::YMask => PresetFieldKey::Static("y_mask"),
            Self::PixelMask => PresetFieldKey::Static("pixel_mask"),
            Self::MaskIntersectionOnly => PresetFieldKey::Static("mask_intersection_only"),
            Self::EnableExternalTrigger => PresetFieldKey::Static("enable_external_trigger"),
            Self::EnableOutput => PresetFieldKey::Static("enable_output"),
            Self::Clock => PresetFieldKey::Static("clock"),
            Self::RateLimiter => PresetFieldKey::Static("rate_limiter"),
            Self::RateLimiterReferencePeriodUs => {
                PresetFieldKey::Static("rate_limiter.reference_period_us")
            }
            Self::RateLimiterMaximumEventsPerPeriod => {
                PresetFieldKey::Static("rate_limiter.maximum_events_per_period")
            }
        }
    }

    const fn index(self) -> usize {
        match self {
            Self::Format => 0,
            Self::SchemaVersion => 1,
            Self::Name => 2,
            Self::DriverName => 3,
            Self::DriverVersion => 4,
            Self::DriverModel => 5,
            Self::ValueOrigin => 6,
            Self::HardwareVerification => 7,
            Self::Bias(field) => 8 + field.index(),
            Self::XMask => 21,
            Self::YMask => 22,
            Self::PixelMask => 23,
            Self::MaskIntersectionOnly => 24,
            Self::EnableExternalTrigger => 25,
            Self::EnableOutput => 26,
            Self::Clock => 27,
            Self::RateLimiter => 28,
            Self::RateLimiterReferencePeriodUs => 29,
            Self::RateLimiterMaximumEventsPerPeriod => 30,
        }
    }

    fn parse_key(key: &str) -> Option<Self> {
        PRESET_SCHEMA
            .fields
            .into_iter()
            .find(|field| field.key().matches(key))
    }
}

impl fmt::Display for PresetField {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.key())
    }
}

#[derive(Clone, Copy, Debug)]
struct PresetSchema {
    version: u16,
    fields: [PresetField; 31],
}

const fn preset_schema_fields() -> [PresetField; 31] {
    [
        PresetField::Format,
        PresetField::SchemaVersion,
        PresetField::Name,
        PresetField::DriverName,
        PresetField::DriverVersion,
        PresetField::DriverModel,
        PresetField::ValueOrigin,
        PresetField::HardwareVerification,
        PresetField::Bias(BiasField::Pr),
        PresetField::Bias(BiasField::Fo),
        PresetField::Bias(BiasField::Hpf),
        PresetField::Bias(BiasField::DiffOn),
        PresetField::Bias(BiasField::Diff),
        PresetField::Bias(BiasField::DiffOff),
        PresetField::Bias(BiasField::Inv),
        PresetField::Bias(BiasField::Refr),
        PresetField::Bias(BiasField::Reqpuy),
        PresetField::Bias(BiasField::Reqpux),
        PresetField::Bias(BiasField::Sendreqpdy),
        PresetField::Bias(BiasField::Unknown1),
        PresetField::Bias(BiasField::Unknown2),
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
    ]
}

const PRESET_SCHEMA: PresetSchema = PresetSchema {
    version: 1,
    fields: preset_schema_fields(),
};

const MAX_PRESET_FIELDS: usize = PRESET_SCHEMA.fields.len();

struct DecodedFields<'a> {
    values: [Option<&'a str>; MAX_PRESET_FIELDS],
    unknown: bool,
}

impl<'a> DecodedFields<'a> {
    fn new() -> Self {
        Self {
            values: [None; MAX_PRESET_FIELDS],
            unknown: false,
        }
    }

    fn insert(&mut self, field: PresetField, value: &'a str) -> bool {
        let Some(slot) = self.values.get_mut(field.index()) else {
            return false;
        };
        if slot.is_some() {
            return false;
        }
        *slot = Some(value);
        true
    }

    fn take(&mut self, field: PresetField) -> Result<&'a str, PresetError> {
        self.values
            .get_mut(field.index())
            .ok_or(PresetError::MissingField(field))?
            .take()
            .ok_or(PresetError::MissingField(field))
    }

    fn has_remaining(&self) -> bool {
        self.unknown || self.values.iter().any(Option::is_some)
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
            || !configuration::NATIVE_DRIVER_PROFILE
                .matches(&capabilities.driver_name, &capabilities.driver_version)
        {
            return Err(PresetError::DriverProfileMismatch);
        }
        Ok(Self {
            name: capabilities.driver_name.clone(),
            version: capabilities.driver_version.clone(),
            model: capabilities.model.name().into(),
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
        for field in PRESET_SCHEMA.fields {
            let value = match field {
                PresetField::Format => FORMAT.to_owned(),
                PresetField::SchemaVersion => PRESET_SCHEMA.version.to_string(),
                PresetField::Name => self.name.clone(),
                PresetField::DriverName => self.driver.name.clone(),
                PresetField::DriverVersion => self.driver.version.clone(),
                PresetField::DriverModel => self.driver.model.clone(),
                PresetField::ValueOrigin => VALUE_ORIGIN.to_owned(),
                PresetField::HardwareVerification => VERIFICATION.to_owned(),
                PresetField::Bias(bias) => bias.value(&configuration.biases).to_string(),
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
            field.key().write(&mut text);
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
        let text = std::str::from_utf8(bytes).map_err(PresetError::NotUtf8)?;
        let mut fields = DecodedFields::new();
        for (line_index, line) in text.lines().enumerate() {
            if line_index >= MAX_PRESET_FIELDS {
                return Err(PresetError::DuplicateOrTooManyFields);
            }
            let (key, value) = line.split_once('=').ok_or(PresetError::MalformedLine)?;
            match PresetField::parse_key(key) {
                Some(field) => {
                    if !fields.insert(field, value) {
                        return Err(PresetError::DuplicateOrTooManyFields);
                    }
                }
                None => fields.unknown = true,
            }
        }
        let mut builder = PresetBuilder::default();
        for field in PRESET_SCHEMA.fields {
            match field {
                PresetField::Format => require(&mut fields, field, FORMAT)?,
                PresetField::SchemaVersion => {
                    let expected = PRESET_SCHEMA.version.to_string();
                    if take(&mut fields, field)? != expected.as_str() {
                        return Err(PresetError::UnsupportedConstant { field, expected });
                    }
                }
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
                PresetField::Bias(bias) => {
                    let value = number::<i16>(&mut fields, field)?;
                    bias.set(&mut builder.configuration.biases, value);
                }
                PresetField::XMask => {
                    builder.configuration.x_mask = decode_mask(
                        take(&mut fields, field)?,
                        configuration::EVK4_SENSOR_CONFIGURATION_PROFILE
                            .mask_word_count(configuration::SensorMaskField::X),
                    )?;
                }
                PresetField::YMask => {
                    builder.configuration.y_mask = decode_mask(
                        take(&mut fields, field)?,
                        configuration::EVK4_SENSOR_CONFIGURATION_PROFILE
                            .mask_word_count(configuration::SensorMaskField::Y),
                    )?;
                }
                PresetField::PixelMask => {
                    builder.configuration.pixel_mask = decode_mask(
                        take(&mut fields, field)?,
                        configuration::EVK4_SENSOR_CONFIGURATION_PROFILE
                            .mask_word_count(configuration::SensorMaskField::Pixel),
                    )?;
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
                        return Err(PresetError::MissingField(field));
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
                        return Err(PresetError::MissingField(field));
                    }
                },
            }
        }
        if fields.has_remaining() {
            return Err(PresetError::UnknownOrInapplicableFields);
        }
        let driver = PresetDriver {
            name: builder
                .driver_name
                .ok_or(PresetError::MissingField(PresetField::DriverName))?,
            version: builder
                .driver_version
                .ok_or(PresetError::MissingField(PresetField::DriverVersion))?,
            model: builder
                .driver_model
                .ok_or(PresetError::MissingField(PresetField::DriverModel))?,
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
                    PresetField::RateLimiterReferencePeriodUs,
                ))?,
                maximum_events_per_period: maximum_events_per_period.ok_or(
                    PresetError::MissingField(PresetField::RateLimiterMaximumEventsPerPeriod),
                )?,
            }),
            RateLimiterBuilder::Unset => {
                return Err(PresetError::MissingField(PresetField::RateLimiter));
            }
        };
        let name = builder
            .name
            .ok_or(PresetError::MissingField(PresetField::Name))?;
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
    match configuration::validate_sensor_configuration_detailed(config, None) {
        Ok(()) => {}
        Err(
            configuration::SensorConfigurationValidationError::RateLimiterEventCountOutOfBounds {
                ..
            },
        ) => return Err(PresetError::RateLimiterOutOfRange),
        Err(error) => return Err(PresetError::Configuration(error.into())),
    }
    for field in BiasField::ALL {
        if field.register_code(field.value(&config.biases)).is_err() {
            return Err(PresetError::BiasRegisterOutOfRange);
        }
    }
    Ok(())
}

fn take<'a>(fields: &mut DecodedFields<'a>, field: PresetField) -> Result<&'a str, PresetError> {
    fields.take(field)
}

fn require<'a>(
    fields: &mut DecodedFields<'a>,
    field: PresetField,
    expected: &str,
) -> Result<(), PresetError> {
    if take(fields, field)? != expected {
        return Err(PresetError::UnsupportedConstant {
            field,
            expected: expected.to_owned(),
        });
    }
    Ok(())
}

fn number<'a, T: std::str::FromStr<Err = std::num::ParseIntError>>(
    fields: &mut DecodedFields<'a>,
    field: PresetField,
) -> Result<T, PresetError> {
    let value = take(fields, field)?;
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(PresetError::InvalidDecimal(field));
    }
    value
        .parse()
        .map_err(|source| PresetError::IntegerRange { field, source })
}

fn boolean<'a>(fields: &mut DecodedFields<'a>, field: PresetField) -> Result<bool, PresetError> {
    match take(fields, field)? {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(PresetError::InvalidBoolean(field)),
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
        result.push(word.parse().map_err(PresetError::MaskWordRange)?);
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
        .map_err(|source| PresetError::Io {
            operation: PresetIoOperation::Open,
            source,
        })?;
    let metadata = file.metadata().map_err(|source| PresetError::Io {
        operation: PresetIoOperation::Inspect,
        source,
    })?;
    if !metadata.is_file() || metadata.len() > MAX_PRESET_BYTES as u64 {
        return Err(PresetError::NotRegularFile);
    }
    let mut bytes = Vec::new();
    file.take(MAX_PRESET_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|source| PresetError::Io {
            operation: PresetIoOperation::Read,
            source,
        })?;
    SensorPreset::decode(&bytes, expected_driver)
}

struct TemporaryPreset(PathBuf);

impl Drop for TemporaryPreset {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_file(&self.0)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!(
                "could not remove temporary sensor preset {}: {error}",
                self.0.display()
            );
        }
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
    let directory = match path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        Some(parent) => parent,
        None => Path::new("."),
    };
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
            Err(source) => {
                return Err(PresetError::Io {
                    operation: PresetIoOperation::Create,
                    source,
                });
            }
        }
    }
    let (temporary, mut file) = temporary.ok_or(PresetError::TemporaryFileUnavailable)?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|source| PresetError::Io {
            operation: PresetIoOperation::Write,
            source,
        })?;
    drop(file);
    fs::hard_link(&temporary.0, path).map_err(|source| {
        if source.kind() == std::io::ErrorKind::AlreadyExists {
            PresetError::AlreadyExists
        } else {
            PresetError::Io {
                operation: PresetIoOperation::Publish,
                source,
            }
        }
    })?;
    drop(temporary);
    File::open(directory)
        .and_then(|directory| directory.sync_all())
        .map_err(|source| PresetError::Io {
            operation: PresetIoOperation::SyncDirectory,
            source,
        })?;
    Ok(preset)
}

#[cfg(test)]
#[path = "sensor_presets_tests.rs"]
mod tests;
