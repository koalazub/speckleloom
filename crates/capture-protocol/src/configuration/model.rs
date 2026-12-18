use std::{
    error::Error,
    fmt::{Display, Formatter},
};

use super::bias::BiasField;
use super::profile::{EVK4_SENSOR_CONFIGURATION_PROFILE, SensorMaskField};
use crate::pixel_profile::HotPixelProfileState;
use crate::wire;

pub const CONFIGURATION_SCHEMA_VERSION: u16 = 1;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Biases {
    pub pr: i16,
    pub fo: i16,
    pub hpf: i16,
    pub diff_on: i16,
    pub diff: i16,
    pub diff_off: i16,
    pub inv: i16,
    pub refr: i16,
    pub reqpuy: i16,
    pub reqpux: i16,
    pub sendreqpdy: i16,
    pub unknown_1: i16,
    pub unknown_2: i16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RateLimiter {
    pub reference_period_us: u16,
    pub maximum_events_per_period: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceSensorConfiguration {
    pub biases: Biases,
    pub x_mask: Vec<u64>,
    pub y_mask: Vec<u64>,
    pub pixel_mask: Vec<u64>,
    pub mask_intersection_only: bool,
    pub enable_external_trigger: bool,
    pub clock: wire::ClockValue,
    pub rate_limiter: Option<RateLimiter>,
    pub enable_output: bool,
}

impl Default for DeviceSensorConfiguration {
    fn default() -> Self {
        Self {
            biases: Biases::default(),
            x_mask: vec![0; EVK4_SENSOR_CONFIGURATION_PROFILE.mask_word_count(SensorMaskField::X)],
            y_mask: vec![0; EVK4_SENSOR_CONFIGURATION_PROFILE.mask_word_count(SensorMaskField::Y)],
            pixel_mask: vec![
                0;
                EVK4_SENSOR_CONFIGURATION_PROFILE
                    .mask_word_count(SensorMaskField::Pixel)
            ],
            mask_intersection_only: false,
            enable_external_trigger: true,
            clock: wire::ClockValue::Internal,
            rate_limiter: None,
            enable_output: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RingConfiguration {
    pub buffer_length: u64,
    pub ring_length: u64,
    pub parallel_submissions: u64,
}

impl RingConfiguration {
    pub const DEFAULT: Self = Self {
        buffer_length: 131072,
        ring_length: 4096,
        parallel_submissions: 32,
    };
}

impl Default for RingConfiguration {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TransportOptions {
    pub iterator_timeout_seconds: Option<f64>,
    pub raw: bool,
    pub serial_selector: Option<String>,
    pub address_selector: Option<String>,
    pub ring: RingConfiguration,
    pub iterator_maximum_raw_packets: u64,
}

impl TransportOptions {
    pub const DEFAULT: Self = Self {
        iterator_timeout_seconds: None,
        raw: false,
        serial_selector: None,
        address_selector: None,
        ring: RingConfiguration::DEFAULT,
        iterator_maximum_raw_packets: 64,
    };
}

impl Default for TransportOptions {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct VisualizationSettings {
    pub target_fps: u16,
    pub accumulation_ms: u32,
    pub sampling_policy: wire::VisualizationSamplingPolicy,
    pub display_mode: wire::DisplayMode,
    pub display_preset: wire::DisplayPreset,
}

impl VisualizationSettings {
    pub const DEFAULT: Self = Self {
        target_fps: 120,
        accumulation_ms: 50,
        sampling_policy: wire::VisualizationSamplingPolicy::ReplaceLatest,
        display_mode: wire::DisplayMode::Manual,
        display_preset: wire::DisplayPreset::Balanced,
    };
}

impl Default for VisualizationSettings {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecordingState {
    pub phase: wire::RecordingPhase,
    pub output_path: Option<String>,
    pub session_generation: u64,
    pub sensor_configuration_policy: wire::SensorConfigurationPolicy,
}

impl RecordingState {
    pub const DEFAULT: Self = Self {
        phase: wire::RecordingPhase::Idle,
        output_path: None,
        session_generation: 0,
        sensor_configuration_policy: wire::SensorConfigurationPolicy::FreezeDuringRecording,
    };
}

impl Default for RecordingState {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ConfigurationState {
    pub session_generation: u64,
    pub request_id: u64,
    pub requested: DeviceSensorConfiguration,
    pub current: Option<DeviceSensorConfiguration>,
    pub current_origin: wire::ValueOrigin,
    pub applied: Option<DeviceSensorConfiguration>,
    pub applied_origin: wire::ValueOrigin,
    pub apply_status: wire::ApplyStatus,
    pub readback_mode: wire::ReadbackMode,
    pub acknowledged_request_id: u64,
    pub transport: TransportOptions,
    pub visualization: VisualizationSettings,
    pub recording: RecordingState,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldIdentity {
    Model,
    SchemaVersion,
    SessionGeneration,
    RequestId,
    Requested,
    Current,
    Bias(BiasField),
    CurrentOrigin,
    Applied,
    AppliedOrigin,
    ApplyStatus,
    ReadbackMode,
    AcknowledgedRequestId,
    Transport,
    Ring,
    Visualization,
    Recording,
    Error,
    Biases,
    XMask,
    YMask,
    PixelMask,
    RateLimiter,
    DriverName,
    DriverVersion,
    Width,
    Height,
    Attributes,
    Features,
    HotPixelProfile,
    AttributeId,
    FieldPath,
    ValueType,
    Unit,
    DefaultValue,
    Bounds,
    BoundsMinimum,
    BoundsMaximum,
    ChangeMode,
    Dependency,
    DefaultProvenance,
    ConstraintKnowledge,
    ConstraintProvenance,
    ClockValue,
    SamplingPolicy,
    DisplayMode,
    DisplayPreset,
    ValueOrigin,
    RecordingPhase,
    SensorPolicy,
    FeatureId,
    FeatureSupport,
}

impl FieldIdentity {
    pub fn label(self) -> &'static str {
        match self {
            Self::Model => "device model",
            Self::SchemaVersion => "configuration schema version",
            Self::SessionGeneration => "session generation",
            Self::RequestId => "request identifier",
            Self::Requested => "requested configuration",
            Self::Current => "current configuration",
            Self::Bias(field) => field.label(),
            Self::CurrentOrigin => "current configuration origin",
            Self::Applied => "applied configuration",
            Self::AppliedOrigin => "applied configuration origin",
            Self::ApplyStatus => "apply status",
            Self::ReadbackMode => "readback mode",
            Self::AcknowledgedRequestId => "acknowledged request identifier",
            Self::Transport => "transport options",
            Self::Ring => "ring configuration",
            Self::Visualization => "visualization settings",
            Self::Recording => "recording state",
            Self::Error => "configuration error",
            Self::Biases => "bias configuration",
            Self::XMask => "x mask",
            Self::YMask => "y mask",
            Self::PixelMask => "pixel mask",
            Self::RateLimiter => "rate limiter",
            Self::DriverName => "driver name",
            Self::DriverVersion => "driver version",
            Self::Width => "sensor width",
            Self::Height => "sensor height",
            Self::Attributes => "capability attributes",
            Self::Features => "capability features",
            Self::HotPixelProfile => "hot-pixel profile",
            Self::AttributeId => "attribute identifier",
            Self::FieldPath => "attribute field path",
            Self::ValueType => "attribute value type",
            Self::Unit => "attribute unit",
            Self::DefaultValue => "attribute default value",
            Self::Bounds => "attribute bounds",
            Self::BoundsMinimum => "minimum bound",
            Self::BoundsMaximum => "maximum bound",
            Self::ChangeMode => "change mode",
            Self::Dependency => "attribute dependency",
            Self::DefaultProvenance => "default provenance",
            Self::ConstraintKnowledge => "constraint knowledge",
            Self::ConstraintProvenance => "constraint provenance",
            Self::ClockValue => "clock value",
            Self::SamplingPolicy => "visualization sampling policy",
            Self::DisplayMode => "display mode",
            Self::DisplayPreset => "display preset",
            Self::ValueOrigin => "value origin",
            Self::RecordingPhase => "recording phase",
            Self::SensorPolicy => "sensor configuration policy",
            Self::FeatureId => "feature identifier",
            Self::FeatureSupport => "feature support",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::SchemaVersion => "configuration_schema_version",
            Self::SessionGeneration => "session_generation",
            Self::RequestId => "request_id",
            Self::Requested => "requested",
            Self::Current => "current",
            Self::Bias(field) => field.path(),
            Self::CurrentOrigin => "current_origin",
            Self::Applied => "applied",
            Self::AppliedOrigin => "applied_origin",
            Self::ApplyStatus => "apply_status",
            Self::ReadbackMode => "readback_mode",
            Self::AcknowledgedRequestId => "acknowledged_request_id",
            Self::Transport => "transport",
            Self::Ring => "ring",
            Self::Visualization => "visualization",
            Self::Recording => "recording",
            Self::Error => "error",
            Self::Biases => "biases",
            Self::XMask => "x_mask",
            Self::YMask => "y_mask",
            Self::PixelMask => "pixel_mask",
            Self::RateLimiter => "rate_limiter",
            Self::DriverName => "driver_name",
            Self::DriverVersion => "driver_version",
            Self::Width => "width",
            Self::Height => "height",
            Self::Attributes => "attributes",
            Self::Features => "features",
            Self::HotPixelProfile => "hot_pixel_profile",
            Self::AttributeId => "id",
            Self::FieldPath => "field_path",
            Self::ValueType => "value_type",
            Self::Unit => "unit",
            Self::DefaultValue => "default_value",
            Self::Bounds => "bounds",
            Self::BoundsMinimum => "minimum",
            Self::BoundsMaximum => "maximum",
            Self::ChangeMode => "change_mode",
            Self::Dependency => "dependency",
            Self::DefaultProvenance => "default_provenance",
            Self::ConstraintKnowledge => "knowledge",
            Self::ConstraintProvenance => "provenance",
            Self::ClockValue => "clock",
            Self::SamplingPolicy => "sampling_policy",
            Self::DisplayMode => "display_mode",
            Self::DisplayPreset => "display_preset",
            Self::ValueOrigin => "origin",
            Self::RecordingPhase => "phase",
            Self::SensorPolicy => "sensor_configuration_policy",
            Self::FeatureId => "id",
            Self::FeatureSupport => "support",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldProblem {
    Missing,
    Invalid,
    Duplicate,
    OutOfBounds {
        minimum: i16,
        maximum: i16,
        actual: i16,
    },
    ValueTypeMismatch {
        expected: wire::AttributeValueType,
        actual: wire::AttributeValueType,
    },
    WrongUnionTag {
        expected: wire::AttributeValue,
        actual: wire::AttributeValue,
    },
    UnknownUnionTag(wire::AttributeValue),
    MissingUnionPayload(wire::AttributeValue),
    NonFiniteFloat64,
    StringTooLong {
        actual: usize,
        maximum: usize,
    },
    InvalidBounds,
    UnknownEnum(crate::closed::UnknownWireEnum),
    UnsupportedProtocolVersion(u16),
    UnsupportedSchemaVersion(u16),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldError {
    pub field: FieldIdentity,
    pub problem: FieldProblem,
}

impl FieldError {
    pub const fn new(field: FieldIdentity, problem: FieldProblem) -> Self {
        Self { field, problem }
    }
}

impl Display for FieldError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.field.label())?;
        match self.problem {
            FieldProblem::Missing => formatter.write_str(" is missing"),
            FieldProblem::Invalid => formatter.write_str(" is invalid"),
            FieldProblem::Duplicate => formatter.write_str(" occurs more than once"),
            FieldProblem::OutOfBounds {
                minimum,
                maximum,
                actual,
            } => {
                write!(
                    formatter,
                    " must be between {minimum} and {maximum} (received {actual})"
                )
            }
            FieldProblem::ValueTypeMismatch { expected, actual } => {
                write!(
                    formatter,
                    " expects type {expected:?} but received {actual:?}"
                )
            }
            FieldProblem::WrongUnionTag { expected, actual } => {
                write!(
                    formatter,
                    " expects union tag {expected:?} but received {actual:?}"
                )
            }
            FieldProblem::UnknownUnionTag(tag) => {
                write!(formatter, " has an unknown union tag {tag:?}")
            }
            FieldProblem::MissingUnionPayload(tag) => {
                write!(formatter, " is missing its {tag:?} payload")
            }
            FieldProblem::NonFiniteFloat64 => formatter.write_str(" must be a finite number"),
            FieldProblem::StringTooLong { actual, maximum } => {
                write!(formatter, " exceeds {maximum} bytes with {actual} bytes")
            }
            FieldProblem::InvalidBounds => formatter.write_str(" has invalid bounds"),
            FieldProblem::UnknownEnum(value) => {
                write!(
                    formatter,
                    " has unknown {} discriminant {}",
                    value.enum_name, value.raw
                )
            }
            FieldProblem::UnsupportedProtocolVersion(version) => {
                write!(formatter, " uses unsupported protocol version {version}")
            }
            FieldProblem::UnsupportedSchemaVersion(version) => {
                write!(formatter, " uses unsupported schema version {version}")
            }
        }
    }
}

pub const MAX_CAPABILITY_STRING_BYTES: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CapabilityValueKind {
    Int16,
    UInt16,
    UInt32,
    UInt64,
    Int64,
    Float64,
    Boolean,
    Clock,
    UInt64Vector,
    RateLimiter,
    String,
    Connection,
}

impl CapabilityValueKind {
    pub const ALL: [Self; 12] = [
        Self::Int16,
        Self::UInt16,
        Self::UInt32,
        Self::UInt64,
        Self::Int64,
        Self::Float64,
        Self::Boolean,
        Self::Clock,
        Self::UInt64Vector,
        Self::RateLimiter,
        Self::String,
        Self::Connection,
    ];

    pub const fn wire_type(self) -> wire::AttributeValueType {
        match self {
            Self::Int16 => wire::AttributeValueType::Int16,
            Self::UInt16 => wire::AttributeValueType::UInt16,
            Self::UInt32 => wire::AttributeValueType::UInt32,
            Self::UInt64 => wire::AttributeValueType::UInt64,
            Self::Int64 => wire::AttributeValueType::Int64,
            Self::Float64 => wire::AttributeValueType::Float64,
            Self::Boolean => wire::AttributeValueType::Boolean,
            Self::Clock => wire::AttributeValueType::Clock,
            Self::UInt64Vector => wire::AttributeValueType::UInt64Vector,
            Self::RateLimiter => wire::AttributeValueType::RateLimiter,
            Self::String => wire::AttributeValueType::String,
            Self::Connection => wire::AttributeValueType::Connection,
        }
    }

    pub const fn from_wire_type(value: wire::AttributeValueType) -> Option<Self> {
        let [
            int16,
            uint16,
            uint32,
            uint64,
            int64,
            float64,
            boolean,
            clock,
            uint64_vector,
            rate_limiter,
            string,
            connection,
        ] = Self::ALL;
        if int16.wire_type().raw_value() == value.raw_value() {
            Some(int16)
        } else if uint16.wire_type().raw_value() == value.raw_value() {
            Some(uint16)
        } else if uint32.wire_type().raw_value() == value.raw_value() {
            Some(uint32)
        } else if uint64.wire_type().raw_value() == value.raw_value() {
            Some(uint64)
        } else if int64.wire_type().raw_value() == value.raw_value() {
            Some(int64)
        } else if float64.wire_type().raw_value() == value.raw_value() {
            Some(float64)
        } else if boolean.wire_type().raw_value() == value.raw_value() {
            Some(boolean)
        } else if clock.wire_type().raw_value() == value.raw_value() {
            Some(clock)
        } else if uint64_vector.wire_type().raw_value() == value.raw_value() {
            Some(uint64_vector)
        } else if rate_limiter.wire_type().raw_value() == value.raw_value() {
            Some(rate_limiter)
        } else if string.wire_type().raw_value() == value.raw_value() {
            Some(string)
        } else if connection.wire_type().raw_value() == value.raw_value() {
            Some(connection)
        } else {
            None
        }
    }

    pub const fn union_tag(self) -> wire::AttributeValue {
        match self {
            Self::Int16 => wire::AttributeValue::Int16Value,
            Self::UInt16 => wire::AttributeValue::UInt16Value,
            Self::UInt32 => wire::AttributeValue::UInt32Value,
            Self::UInt64 => wire::AttributeValue::UInt64Value,
            Self::Int64 => wire::AttributeValue::Int64Value,
            Self::Float64 => wire::AttributeValue::Float64Value,
            Self::Boolean => wire::AttributeValue::BooleanValue,
            Self::Clock => wire::AttributeValue::ClockValueData,
            Self::UInt64Vector => wire::AttributeValue::UInt64VectorValue,
            Self::RateLimiter => wire::AttributeValue::RateLimiterValue,
            Self::String => wire::AttributeValue::StringValue,
            Self::Connection => wire::AttributeValue::ConnectionValue,
        }
    }

    pub const fn from_union_tag(value: wire::AttributeValue) -> Option<Self> {
        let [
            int16,
            uint16,
            uint32,
            uint64,
            int64,
            float64,
            boolean,
            clock,
            uint64_vector,
            rate_limiter,
            string,
            connection,
        ] = Self::ALL;
        if int16.union_tag().0 == value.0 {
            Some(int16)
        } else if uint16.union_tag().0 == value.0 {
            Some(uint16)
        } else if uint32.union_tag().0 == value.0 {
            Some(uint32)
        } else if uint64.union_tag().0 == value.0 {
            Some(uint64)
        } else if int64.union_tag().0 == value.0 {
            Some(int64)
        } else if float64.union_tag().0 == value.0 {
            Some(float64)
        } else if boolean.union_tag().0 == value.0 {
            Some(boolean)
        } else if clock.union_tag().0 == value.0 {
            Some(clock)
        } else if uint64_vector.union_tag().0 == value.0 {
            Some(uint64_vector)
        } else if rate_limiter.union_tag().0 == value.0 {
            Some(rate_limiter)
        } else if string.union_tag().0 == value.0 {
            Some(string)
        } else if connection.union_tag().0 == value.0 {
            Some(connection)
        } else {
            None
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigurationError {
    InvalidField(&'static str),
    BoundsViolation(&'static str),
    Field(FieldError),
    UnsupportedProtocolVersion(u16),
    UnsupportedSchemaVersion(u16),
    UnsupportedModel,
    InvalidGeneration,
    InvalidRequestId,
    InvalidAcknowledgement,
    InvalidMaskLength(&'static str),
    PixelMaskEntryUnreadable {
        offset: usize,
    },
    PixelMaskEntryInvalid {
        offset: usize,
    },
    WrongPayloadType,
    TooLarge,
    InvalidLength,
    InvalidFlatbuffer(flatbuffers::InvalidFlatbuffer),
    InvalidIdentifier,
    Protocol(Box<crate::ProtocolError>),
    PixelProfile(crate::pixel_profile::PixelProfileError),
    InvalidConversion {
        field: FieldIdentity,
        source: std::num::TryFromIntError,
    },
}

impl Display for ConfigurationError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            ConfigurationError::InvalidField(field) => write!(
                formatter,
                "The field {field} is invalid for this camera configuration. Review the camera settings, then apply again."
            ),
            ConfigurationError::BoundsViolation(field) => write!(
                formatter,
                "The value for {field} is outside the range supported by the camera. Choose a value within the reported bounds, then apply again."
            ),
            ConfigurationError::Field(error) => write!(
                formatter,
                "The camera configuration field {} is invalid. Review the camera settings, then apply again.",
                error
            ),
            ConfigurationError::UnsupportedProtocolVersion(version) => write!(
                formatter,
                "Camera configuration protocol version {version} is not supported by this app. Restart the camera connection with matching app and firmware."
            ),
            ConfigurationError::UnsupportedSchemaVersion(version) => write!(
                formatter,
                "Camera configuration schema version {version} is not supported by this app. Update or restart the app and camera firmware together."
            ),
            ConfigurationError::UnsupportedModel => formatter.write_str(
                "This camera model is not supported for configuration. Connect a supported EVK4 or EVK3 HD camera.",
            ),
            ConfigurationError::InvalidGeneration => formatter.write_str(
                "The camera session changed before this configuration could be applied. Reconnect the camera, then apply the settings again.",
            ),
            ConfigurationError::InvalidRequestId => formatter.write_str(
                "The configuration request identifier is invalid. Restart capture, then apply the settings again.",
            ),
            ConfigurationError::InvalidAcknowledgement => formatter.write_str(
                "The camera acknowledged a different configuration request. Reconnect the camera, then apply the settings again.",
            ),
            ConfigurationError::InvalidMaskLength(name) => write!(
                formatter,
                "The {name} mask has an unexpected length for this sensor. Resample the mask for the sensor geometry, then apply again."
            ),
            ConfigurationError::PixelMaskEntryUnreadable { offset } => write!(
                formatter,
                "The pixel mask entry at slot {offset} could not be read for this sensor. Resample the mask for the sensor geometry, then apply again."
            ),
            ConfigurationError::PixelMaskEntryInvalid { offset } => write!(
                formatter,
                "The pixel mask entry at slot {offset} is invalid for this sensor. Resample the mask for the sensor geometry, then apply again."
            ),
            ConfigurationError::WrongPayloadType => formatter.write_str(
                "The camera sent an unexpected configuration payload. Reconnect the camera, then retry.",
            ),
            ConfigurationError::TooLarge => formatter.write_str(
                "The configuration payload is too large to send. Restart capture, then retry the configuration.",
            ),
            ConfigurationError::InvalidLength => formatter.write_str(
                "The configuration payload is truncated or has an invalid length. Reconnect the camera, then retry.",
            ),
            ConfigurationError::InvalidFlatbuffer(_) | ConfigurationError::InvalidIdentifier => {
                formatter.write_str(
                    "The configuration payload could not be decoded. Reconnect the camera, then retry.",
                )
            }
            ConfigurationError::Protocol(detail) => write!(
                formatter,
                "The camera configuration transport failed: {detail}. Reconnect the camera, then retry."
            ),
            ConfigurationError::PixelProfile(detail) => write!(
                formatter,
                "The camera hot-pixel profile is invalid: {detail}. Restart capture, then retry."
            ),
            ConfigurationError::InvalidConversion { field, .. } => write!(
                formatter,
                "The camera configuration field {} exceeds its bounded wire representation. Review the camera settings, then apply again.",
                field.label()
            ),
        }
    }
}

impl Error for ConfigurationError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::InvalidFlatbuffer(error) => Some(error),
            Self::Protocol(error) => Some(error.as_ref()),
            Self::PixelProfile(error) => Some(error),
            Self::InvalidConversion { source, .. } => Some(source),
            Self::InvalidField(_)
            | Self::BoundsViolation(_)
            | Self::Field(_)
            | Self::UnsupportedProtocolVersion(_)
            | Self::UnsupportedSchemaVersion(_)
            | Self::UnsupportedModel
            | Self::InvalidGeneration
            | Self::InvalidRequestId
            | Self::InvalidAcknowledgement
            | Self::InvalidMaskLength(_)
            | Self::PixelMaskEntryUnreadable { .. }
            | Self::PixelMaskEntryInvalid { .. }
            | Self::WrongPayloadType
            | Self::TooLarge
            | Self::InvalidLength
            | Self::InvalidIdentifier => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum CapabilityValue {
    Int16(i16),
    UInt16(u16),
    UInt32(u32),
    UInt64(u64),
    Int64(i64),
    Float64(f64),
    Boolean(bool),
    Clock(wire::ClockValue),
    UInt64Vector(Vec<u64>),
    RateLimiter(RateLimiter),
    String(String),
    Connection(wire::ConnectionKind),
}

impl CapabilityValue {
    pub const fn kind(&self) -> CapabilityValueKind {
        match self {
            Self::Int16(_) => CapabilityValueKind::Int16,
            Self::UInt16(_) => CapabilityValueKind::UInt16,
            Self::UInt32(_) => CapabilityValueKind::UInt32,
            Self::UInt64(_) => CapabilityValueKind::UInt64,
            Self::Int64(_) => CapabilityValueKind::Int64,
            Self::Float64(_) => CapabilityValueKind::Float64,
            Self::Boolean(_) => CapabilityValueKind::Boolean,
            Self::Clock(_) => CapabilityValueKind::Clock,
            Self::UInt64Vector(_) => CapabilityValueKind::UInt64Vector,
            Self::RateLimiter(_) => CapabilityValueKind::RateLimiter,
            Self::String(_) => CapabilityValueKind::String,
            Self::Connection(_) => CapabilityValueKind::Connection,
        }
    }

    pub fn validate(&self, field: FieldIdentity) -> Result<(), ConfigurationError> {
        match self {
            Self::Float64(value) if !value.is_finite() => Err(ConfigurationError::Field(
                FieldError::new(field, FieldProblem::NonFiniteFloat64),
            )),
            Self::String(value) if value.len() > MAX_CAPABILITY_STRING_BYTES => {
                Err(ConfigurationError::Field(FieldError::new(
                    field,
                    FieldProblem::StringTooLong {
                        actual: value.len(),
                        maximum: MAX_CAPABILITY_STRING_BYTES,
                    },
                )))
            }
            _ => Ok(()),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CapabilityBounds {
    pub knowledge: wire::ConstraintKnowledge,
    pub provenance: wire::ConstraintProvenance,
    pub minimum: Option<CapabilityValue>,
    pub maximum: Option<CapabilityValue>,
    pub tuple_length: u16,
    pub minimum_provenance: wire::ConstraintProvenance,
    pub maximum_provenance: wire::ConstraintProvenance,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AttributeCapabilityDescriptor {
    pub id: wire::AttributeId,
    pub field_path: String,
    value_kind: CapabilityValueKind,
    pub unit: wire::AttributeUnit,
    pub readable: bool,
    pub writable: bool,
    pub default_provenance: wire::DefaultProvenance,
    pub default_value: Option<CapabilityValue>,
    pub default_is_absent: bool,
    pub bounds: CapabilityBounds,
    pub change_mode: wire::ChangeMode,
    pub readback_mode: wire::ReadbackMode,
    pub dependency: Option<String>,
}

impl AttributeCapabilityDescriptor {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: wire::AttributeId,
        field_path: impl Into<String>,
        value_kind: CapabilityValueKind,
        unit: wire::AttributeUnit,
        readable: bool,
        writable: bool,
        default_provenance: wire::DefaultProvenance,
        default_value: Option<CapabilityValue>,
        default_is_absent: bool,
        bounds: CapabilityBounds,
        change_mode: wire::ChangeMode,
        readback_mode: wire::ReadbackMode,
        dependency: Option<String>,
    ) -> Result<Self, ConfigurationError> {
        let descriptor = Self {
            id,
            field_path: field_path.into(),
            value_kind,
            unit,
            readable,
            writable,
            default_provenance,
            default_value,
            default_is_absent,
            bounds,
            change_mode,
            readback_mode,
            dependency,
        };
        descriptor.validate_values()?;
        Ok(descriptor)
    }

    pub const fn value_kind(&self) -> CapabilityValueKind {
        self.value_kind
    }

    pub const fn value_type(&self) -> wire::AttributeValueType {
        self.value_kind.wire_type()
    }

    pub fn validate_values(&self) -> Result<(), ConfigurationError> {
        if let Some(value) = self.default_value.as_ref() {
            if value.kind() != self.value_kind {
                return Err(ConfigurationError::Field(FieldError::new(
                    FieldIdentity::DefaultValue,
                    FieldProblem::ValueTypeMismatch {
                        expected: self.value_kind.wire_type(),
                        actual: value.kind().wire_type(),
                    },
                )));
            }
            value.validate(FieldIdentity::DefaultValue)?;
        }
        for (field, value) in [
            (FieldIdentity::BoundsMinimum, self.bounds.minimum.as_ref()),
            (FieldIdentity::BoundsMaximum, self.bounds.maximum.as_ref()),
        ] {
            if let Some(value) = value {
                if value.kind() != self.value_kind {
                    return Err(ConfigurationError::Field(FieldError::new(
                        field,
                        FieldProblem::ValueTypeMismatch {
                            expected: self.value_kind.wire_type(),
                            actual: value.kind().wire_type(),
                        },
                    )));
                }
                value.validate(field)?;
            }
        }
        if self.default_is_absent != self.default_value.is_none() {
            return Err(ConfigurationError::Field(FieldError::new(
                FieldIdentity::DefaultValue,
                FieldProblem::Invalid,
            )));
        }
        if self.default_provenance == wire::DefaultProvenance::NoDefault && !self.default_is_absent
        {
            return Err(ConfigurationError::Field(FieldError::new(
                FieldIdentity::DefaultProvenance,
                FieldProblem::Invalid,
            )));
        }
        match self.bounds.knowledge {
            wire::ConstraintKnowledge::Known => {
                if self.bounds.minimum.is_some() != self.bounds.maximum.is_some() {
                    return Err(ConfigurationError::Field(FieldError::new(
                        FieldIdentity::Bounds,
                        FieldProblem::Invalid,
                    )));
                }
            }
            wire::ConstraintKnowledge::Unknown | wire::ConstraintKnowledge::NotApplicable => {
                if self.bounds.minimum.is_some()
                    || self.bounds.maximum.is_some()
                    || self.bounds.tuple_length != 0
                {
                    return Err(ConfigurationError::Field(FieldError::new(
                        FieldIdentity::Bounds,
                        FieldProblem::Invalid,
                    )));
                }
            }
        }
        Ok(())
    }

    pub fn set_default(
        &mut self,
        default_provenance: wire::DefaultProvenance,
        default_value: Option<CapabilityValue>,
    ) -> Result<(), ConfigurationError> {
        let mut candidate = self.clone();
        candidate.default_provenance = default_provenance;
        candidate.default_is_absent = default_value.is_none();
        candidate.default_value = default_value;
        candidate.validate_values()?;
        *self = candidate;
        Ok(())
    }

    pub fn set_bounds(&mut self, bounds: CapabilityBounds) -> Result<(), ConfigurationError> {
        let mut candidate = self.clone();
        candidate.bounds = bounds;
        candidate.validate_values()?;
        *self = candidate;
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeviceCapabilities {
    pub model: wire::DeviceModel,
    pub configuration_schema_version: u16,
    pub driver_name: String,
    pub driver_version: String,
    pub width: u16,
    pub height: u16,
    pub readback_mode: wire::ReadbackMode,
    pub attributes: Vec<AttributeCapabilityDescriptor>,
    pub features: Vec<(wire::FeatureId, wire::FeatureSupport)>,
    pub hot_pixel_profile: HotPixelProfileState,
}

pub type Evk4DeviceCapabilities = DeviceCapabilities;
