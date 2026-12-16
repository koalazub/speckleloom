use std::{
    error::Error,
    fmt::{Display, Formatter},
};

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
            x_mask: vec![0; 20],
            y_mask: vec![0; 12],
            pixel_mask: vec![0; native_stream_types::EVK4_PIXEL_MASK_PROFILE.word_count],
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigurationError {
    InvalidField(&'static str),
    BoundsViolation(&'static str),
    UnsupportedProtocolVersion(u16),
    UnsupportedSchemaVersion(u16),
    UnsupportedModel,
    InvalidGeneration,
    InvalidRequestId,
    InvalidAcknowledgement,
    InvalidMaskLength(&'static str),
    WrongPayloadType,
    TooLarge,
    InvalidLength,
    InvalidFlatbuffer(String),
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
            ConfigurationError::WrongPayloadType => formatter.write_str(
                "The camera sent an unexpected configuration payload. Reconnect the camera, then retry.",
            ),
            ConfigurationError::TooLarge => formatter.write_str(
                "The configuration payload is too large to send. Restart capture, then retry the configuration.",
            ),
            ConfigurationError::InvalidLength => formatter.write_str(
                "The configuration payload is truncated or has an invalid length. Reconnect the camera, then retry.",
            ),
            ConfigurationError::InvalidFlatbuffer(_) => formatter.write_str(
                "The configuration payload could not be decoded. Reconnect the camera, then retry.",
            ),
        }
    }
}

impl Error for ConfigurationError {}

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
    pub value_type: wire::AttributeValueType,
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
