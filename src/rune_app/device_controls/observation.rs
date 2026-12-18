use std::fmt::{Display, Formatter};

use capture_protocol_core::{
    HotPixelBaselineReport, Source,
    configuration::{
        self, AttributeCapabilityDescriptor, BiasBounds, BiasBoundsPolicy, BiasField,
        BiasWritability, CapabilityValue, DeviceSensorConfiguration, Evk4DeviceCapabilities,
        TransportOptions,
    },
    wire,
};
use native_stream_types::{
    EVK4_HOT_PIXEL_DETECTION_PROFILE, HotPixelProfile, PixelMaskEncoding, PixelMaskProfile,
};

use super::error::DeviceControlsError;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RunPhase {
    #[default]
    Idle,
    Starting,
    Running,
    Stopping,
    Completed,
    Error,
}

impl RunPhase {
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Starting | Self::Running | Self::Stopping)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Starting => "Starting",
            Self::Running => "Running",
            Self::Stopping => "Stopping",
            Self::Completed => "Completed",
            Self::Error => "Error",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotPixelCancellationReason {
    CameraReopen,
    SessionGenerationChanged,
    SourceNotReady,
    CalibratedRecordingStopped,
    WorkerReported,
}

impl HotPixelCancellationReason {
    pub const fn copy(self) -> &'static str {
        match self {
            Self::CameraReopen => "the camera reopened",
            Self::SessionGenerationChanged => "the camera session generation changed",
            Self::SourceNotReady => "the camera source stopped being ready",
            Self::CalibratedRecordingStopped => "Calibrate and Record stopped",
            Self::WorkerReported => "the camera worker cancelled the baseline",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HotPixelCancellation {
    pub generation: u64,
    pub reason: HotPixelCancellationReason,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum HotPixelBaselineLifecycle {
    #[default]
    Idle,
    Running {
        generation: u64,
        stop_requested: bool,
    },
    Completed {
        report: HotPixelBaselineReport,
    },
    Cancelled {
        generation: u64,
        reason: HotPixelCancellationReason,
    },
    Rejected {
        generation: u64,
        message: String,
    },
}

impl HotPixelBaselineLifecycle {
    pub fn awaiting_generation(&self) -> Option<u64> {
        match self {
            Self::Running { generation, .. } => Some(*generation),
            Self::Idle
            | Self::Completed { .. }
            | Self::Cancelled { .. }
            | Self::Rejected { .. } => None,
        }
    }

    pub fn is_running(&self) -> bool {
        matches!(self, Self::Running { .. })
    }

    pub fn stop_requested(&self) -> bool {
        matches!(
            self,
            Self::Running {
                stop_requested: true,
                ..
            }
        )
    }

    pub fn cancellation(&self) -> Option<HotPixelCancellation> {
        match self {
            Self::Cancelled { generation, reason } => Some(HotPixelCancellation {
                generation: *generation,
                reason: *reason,
            }),
            Self::Idle | Self::Running { .. } | Self::Completed { .. } | Self::Rejected { .. } => {
                None
            }
        }
    }

    pub fn failure_message(&self) -> Option<&str> {
        match self {
            Self::Rejected { message, .. } => Some(message),
            Self::Idle | Self::Running { .. } | Self::Completed { .. } | Self::Cancelled { .. } => {
                None
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HotPixelObservation {
    pub lifecycle: HotPixelBaselineLifecycle,
    pub latest_report: Option<HotPixelBaselineReport>,
    pub requested_generation: u64,
}

impl HotPixelObservation {
    pub fn awaiting_generation(&self) -> Option<u64> {
        self.lifecycle.awaiting_generation()
    }

    pub fn is_running(&self) -> bool {
        self.lifecycle.is_running()
    }

    pub fn stop_requested(&self) -> bool {
        self.lifecycle.stop_requested()
    }

    pub fn cancellation(&self) -> Option<HotPixelCancellation> {
        self.lifecycle.cancellation()
    }

    pub fn failure_message(&self) -> Option<&str> {
        self.lifecycle.failure_message()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeviceObservation {
    pub source: Option<Source>,
    pub phase: RunPhase,
    pub camera_ready: bool,
    pub recording_phase: Option<wire::RecordingPhase>,
    pub pending_camera_reopen: bool,
    pub pending_configuration_request: Option<ConfigurationRequest>,
    pub configuration_state: Option<configuration::ConfigurationState>,
    pub acknowledged_configuration: Option<DeviceSensorConfiguration>,
    pub configuration_error: Option<String>,
    pub device_capabilities: Option<Evk4DeviceCapabilities>,
    pub hot_pixel: HotPixelObservation,
}

impl Default for DeviceObservation {
    fn default() -> Self {
        Self {
            source: None,
            phase: RunPhase::Idle,
            camera_ready: false,
            recording_phase: None,
            pending_camera_reopen: false,
            pending_configuration_request: None,
            configuration_state: None,
            acknowledged_configuration: None,
            configuration_error: None,
            device_capabilities: None,
            hot_pixel: HotPixelObservation::default(),
        }
    }
}

impl DeviceObservation {
    pub fn recording_phase_for_writes(&self) -> Option<wire::RecordingPhase> {
        self.recording_phase
    }

    pub fn sensor_write_lock_reason(&self) -> Option<WriteLockReason> {
        if writes_allowed(self) {
            return None;
        }
        if self.hot_pixel.is_running() {
            return Some(WriteLockReason::HotPixelMeasuring);
        }
        if self.pending_camera_reopen {
            return Some(WriteLockReason::CameraReconnecting);
        }
        match self.source {
            Some(Source::Replay) => return Some(WriteLockReason::ReplaySource),
            Some(Source::Synthetic) => return Some(WriteLockReason::SyntheticSource),
            Some(Source::Camera) => {}
            None => return Some(WriteLockReason::NoCameraPreview),
        }
        if self.phase == RunPhase::Error {
            return Some(WriteLockReason::CameraSessionFailed);
        }
        if !self.camera_ready || self.phase == RunPhase::Starting {
            return Some(WriteLockReason::CameraConnecting);
        }
        if self.phase != RunPhase::Running {
            return Some(WriteLockReason::CameraNotRunning);
        }
        match self.recording_phase {
            Some(wire::RecordingPhase::Starting) => Some(WriteLockReason::RecordingStarting),
            Some(wire::RecordingPhase::Recording) => Some(WriteLockReason::RecordingActive),
            Some(wire::RecordingPhase::Flushing) => Some(WriteLockReason::RecordingFlushing),
            Some(wire::RecordingPhase::Completed) => Some(WriteLockReason::RecordingCompleted),
            Some(wire::RecordingPhase::Failed) => Some(WriteLockReason::RecordingFailed),
            _ => Some(WriteLockReason::RecordingUnconfirmed),
        }
    }

    pub fn write_access(&self) -> WriteAccess {
        match self.sensor_write_lock_reason() {
            None => WriteAccess::Writable,
            Some(reason) => WriteAccess::Locked(reason),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteLockReason {
    HotPixelMeasuring,
    CameraReconnecting,
    ReplaySource,
    SyntheticSource,
    NoCameraPreview,
    CameraSessionFailed,
    CameraConnecting,
    CameraNotRunning,
    RecordingStarting,
    RecordingActive,
    RecordingFlushing,
    RecordingCompleted,
    RecordingFailed,
    RecordingUnconfirmed,
}

impl WriteLockReason {
    pub const fn message(self) -> &'static str {
        match self {
            Self::HotPixelMeasuring => {
                "A hot-pixel baseline is measuring. Wait for its report before changing sensor settings."
            }
            Self::CameraReconnecting => "The camera is reconnecting. Wait for the new session.",
            Self::ReplaySource => "Sensor settings need a live camera, not a replay.",
            Self::SyntheticSource => "Sensor settings need a live camera, not a synthetic preview.",
            Self::NoCameraPreview => "Start a camera preview to change sensor settings.",
            Self::CameraSessionFailed => "The camera session failed. Start a new preview.",
            Self::CameraConnecting => "Waiting for the camera to finish connecting.",
            Self::CameraNotRunning => "Start a camera preview to change sensor settings.",
            Self::RecordingStarting => "Wait for recording to stop.",
            Self::RecordingActive => "Stop recording to change sensor settings.",
            Self::RecordingFlushing => "Wait for the recording to finish saving.",
            Self::RecordingCompleted => "Start a new preview to change settings.",
            Self::RecordingFailed => "Start a new preview after the recording error.",
            Self::RecordingUnconfirmed => "Wait for recording to be confirmed idle.",
        }
    }
}

impl Display for WriteLockReason {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteAccess {
    Writable,
    Locked(WriteLockReason),
}

impl WriteAccess {
    pub const fn is_writable(self) -> bool {
        matches!(self, Self::Writable)
    }

    pub const fn reason(self) -> Option<WriteLockReason> {
        match self {
            Self::Writable => None,
            Self::Locked(reason) => Some(reason),
        }
    }
}

pub fn source_write_policy(
    source: Option<Source>,
    phase: RunPhase,
    camera_ready: bool,
    recording: Option<wire::RecordingPhase>,
) -> bool {
    source == Some(Source::Camera)
        && camera_ready
        && phase == RunPhase::Running
        && recording == Some(wire::RecordingPhase::Idle)
}

pub fn writes_allowed(observation: &DeviceObservation) -> bool {
    if observation.hot_pixel.is_running() || observation.pending_camera_reopen {
        return false;
    }
    source_write_policy(
        observation.source,
        observation.phase,
        observation.camera_ready,
        observation.recording_phase_for_writes(),
    )
}

pub fn hot_pixel_idle(observation: &DeviceObservation) -> bool {
    !observation.pending_camera_reopen
        && source_write_policy(
            observation.source,
            observation.phase,
            observation.camera_ready,
            observation.recording_phase_for_writes(),
        )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ConfigurationRequest {
    pub session_generation: u64,
    pub request_id: u64,
}

impl ConfigurationRequest {
    pub const fn new(session_generation: u64, request_id: u64) -> Self {
        Self {
            session_generation,
            request_id,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MaskKind {
    X,
    Y,
    Pixel,
}

impl MaskKind {
    pub const ALL: [Self; 3] = [Self::X, Self::Y, Self::Pixel];

    pub const fn label(self) -> &'static str {
        match self {
            Self::X => "X mask",
            Self::Y => "Y mask",
            Self::Pixel => "Pixel mask",
        }
    }

    pub const fn attribute_id(self) -> wire::AttributeId {
        match self {
            Self::X => wire::AttributeId::XMask,
            Self::Y => wire::AttributeId::YMask,
            Self::Pixel => wire::AttributeId::PixelMask,
        }
    }

    pub const fn from_attribute_id(id: wire::AttributeId) -> Option<Self> {
        match id {
            wire::AttributeId::XMask => Some(Self::X),
            wire::AttributeId::YMask => Some(Self::Y),
            wire::AttributeId::PixelMask => Some(Self::Pixel),
            _ => None,
        }
    }

    pub const fn edit_target(self) -> EditTarget {
        match self {
            Self::X => EditTarget::XMask,
            Self::Y => EditTarget::YMask,
            Self::Pixel => EditTarget::PixelMask,
        }
    }

    pub const fn mask_field(self) -> configuration::SensorMaskField {
        match self {
            Self::X => configuration::SensorMaskField::X,
            Self::Y => configuration::SensorMaskField::Y,
            Self::Pixel => configuration::SensorMaskField::Pixel,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditTarget {
    Bias(BiasField),
    XMask,
    YMask,
    PixelMask,
    RatePeriod,
    RateMaximum,
}

impl EditTarget {
    pub const fn mask_kind(self) -> Option<MaskKind> {
        match self {
            Self::XMask => Some(MaskKind::X),
            Self::YMask => Some(MaskKind::Y),
            Self::PixelMask => Some(MaskKind::Pixel),
            Self::Bias(_) | Self::RatePeriod | Self::RateMaximum => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Bias(field) => field.label(),
            Self::XMask => "X mask",
            Self::YMask => "Y mask",
            Self::PixelMask => "Pixel mask",
            Self::RatePeriod => "Reference period",
            Self::RateMaximum => "Event limit",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditMode {
    Standard,
    ExpertRawThreshold,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttributeKind {
    Bias(BiasField),
    Mask(MaskKind),
    MaskIntersectionOnly,
    EnableExternalTrigger,
    Clock,
    RateLimiter,
    EnableOutput,
    RingBufferLength,
    RingLength,
    ParallelSubmissions,
    IteratorTimeout,
    RawPackets,
    SerialSelector,
    AddressSelector,
    IteratorMaximumRawPackets,
    DeviceSerial,
    SensorWidth,
    SensorHeight,
    DeviceName,
    Connection,
    TemperatureCelsius,
    Illuminance,
    Backlog,
    Overflow,
    SystemTime,
    RawPacketsReceived,
    DroppedPackets,
    CurrentSensorTime,
    ClearBacklog,
}

impl AttributeKind {
    pub fn from_id(id: wire::AttributeId) -> Option<Self> {
        if let Some(field) = BiasField::from_attribute_id(id) {
            return Some(Self::Bias(field));
        }
        Some(match id {
            wire::AttributeId::Unknown => return None,
            wire::AttributeId::XMask => Self::Mask(MaskKind::X),
            wire::AttributeId::YMask => Self::Mask(MaskKind::Y),
            wire::AttributeId::PixelMask => Self::Mask(MaskKind::Pixel),
            wire::AttributeId::MaskIntersectionOnly => Self::MaskIntersectionOnly,
            wire::AttributeId::EnableExternalTrigger => Self::EnableExternalTrigger,
            wire::AttributeId::Clock => Self::Clock,
            wire::AttributeId::RateLimiter => Self::RateLimiter,
            wire::AttributeId::EnableOutput => Self::EnableOutput,
            wire::AttributeId::RingBufferLength => Self::RingBufferLength,
            wire::AttributeId::RingLength => Self::RingLength,
            wire::AttributeId::ParallelSubmissions => Self::ParallelSubmissions,
            wire::AttributeId::IteratorTimeout => Self::IteratorTimeout,
            wire::AttributeId::RawPackets => Self::RawPackets,
            wire::AttributeId::SerialSelector => Self::SerialSelector,
            wire::AttributeId::AddressSelector => Self::AddressSelector,
            wire::AttributeId::IteratorMaximumRawPackets => Self::IteratorMaximumRawPackets,
            wire::AttributeId::DeviceSerial => Self::DeviceSerial,
            wire::AttributeId::SensorWidth => Self::SensorWidth,
            wire::AttributeId::SensorHeight => Self::SensorHeight,
            wire::AttributeId::DeviceName => Self::DeviceName,
            wire::AttributeId::Connection => Self::Connection,
            wire::AttributeId::TemperatureCelsius => Self::TemperatureCelsius,
            wire::AttributeId::Illuminance => Self::Illuminance,
            wire::AttributeId::Backlog => Self::Backlog,
            wire::AttributeId::Overflow => Self::Overflow,
            wire::AttributeId::SystemTime => Self::SystemTime,
            wire::AttributeId::RawPacketsReceived => Self::RawPacketsReceived,
            wire::AttributeId::DroppedPackets => Self::DroppedPackets,
            wire::AttributeId::CurrentSensorTime => Self::CurrentSensorTime,
            wire::AttributeId::ClearBacklog => Self::ClearBacklog,
            _ => return None,
        })
    }

    pub fn attribute_id(self) -> wire::AttributeId {
        match self {
            Self::Bias(field) => field.id(),
            Self::Mask(mask) => mask.attribute_id(),
            Self::MaskIntersectionOnly => wire::AttributeId::MaskIntersectionOnly,
            Self::EnableExternalTrigger => wire::AttributeId::EnableExternalTrigger,
            Self::Clock => wire::AttributeId::Clock,
            Self::RateLimiter => wire::AttributeId::RateLimiter,
            Self::EnableOutput => wire::AttributeId::EnableOutput,
            Self::RingBufferLength => wire::AttributeId::RingBufferLength,
            Self::RingLength => wire::AttributeId::RingLength,
            Self::ParallelSubmissions => wire::AttributeId::ParallelSubmissions,
            Self::IteratorTimeout => wire::AttributeId::IteratorTimeout,
            Self::RawPackets => wire::AttributeId::RawPackets,
            Self::SerialSelector => wire::AttributeId::SerialSelector,
            Self::AddressSelector => wire::AttributeId::AddressSelector,
            Self::IteratorMaximumRawPackets => wire::AttributeId::IteratorMaximumRawPackets,
            Self::DeviceSerial => wire::AttributeId::DeviceSerial,
            Self::SensorWidth => wire::AttributeId::SensorWidth,
            Self::SensorHeight => wire::AttributeId::SensorHeight,
            Self::DeviceName => wire::AttributeId::DeviceName,
            Self::Connection => wire::AttributeId::Connection,
            Self::TemperatureCelsius => wire::AttributeId::TemperatureCelsius,
            Self::Illuminance => wire::AttributeId::Illuminance,
            Self::Backlog => wire::AttributeId::Backlog,
            Self::Overflow => wire::AttributeId::Overflow,
            Self::SystemTime => wire::AttributeId::SystemTime,
            Self::RawPacketsReceived => wire::AttributeId::RawPacketsReceived,
            Self::DroppedPackets => wire::AttributeId::DroppedPackets,
            Self::CurrentSensorTime => wire::AttributeId::CurrentSensorTime,
            Self::ClearBacklog => wire::AttributeId::ClearBacklog,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Bias(field) => field.label(),
            Self::Mask(mask) => mask.label(),
            Self::MaskIntersectionOnly => "mask intersection only",
            Self::EnableExternalTrigger => "external trigger",
            Self::Clock => "clock",
            Self::RateLimiter => "rate limiter",
            Self::EnableOutput => "event output",
            Self::RingBufferLength => "ring buffer length",
            Self::RingLength => "ring length",
            Self::ParallelSubmissions => "parallel submissions",
            Self::IteratorTimeout => "iterator timeout",
            Self::RawPackets => "raw packets",
            Self::SerialSelector => "serial selector",
            Self::AddressSelector => "address selector",
            Self::IteratorMaximumRawPackets => "iterator maximum raw packets",
            Self::DeviceSerial => "device serial",
            Self::SensorWidth => "sensor width",
            Self::SensorHeight => "sensor height",
            Self::DeviceName => "device name",
            Self::Connection => "connection",
            Self::TemperatureCelsius => "temperature",
            Self::Illuminance => "illuminance",
            Self::Backlog => "backlog",
            Self::Overflow => "overflow",
            Self::SystemTime => "system time",
            Self::RawPacketsReceived => "raw packets received",
            Self::DroppedPackets => "dropped packets",
            Self::CurrentSensorTime => "current sensor time",
            Self::ClearBacklog => "clear backlog",
        }
    }
}

pub fn attribute_label(id: wire::AttributeId) -> Option<&'static str> {
    if let Some(mask) = MaskKind::from_attribute_id(id) {
        return Some(mask.label());
    }
    AttributeKind::from_id(id).map(AttributeKind::label)
}

pub fn device_model_label(model: wire::DeviceModel) -> &'static str {
    match model {
        wire::DeviceModel::PropheseeEvk4 => "Prophesee EVK4",
        wire::DeviceModel::PropheseeEvk3Hd => "Prophesee EVK3 HD",
        wire::DeviceModel::Unknown => "Unknown",
    }
}

pub fn readback_mode_label(mode: wire::ReadbackMode) -> &'static str {
    match mode {
        wire::ReadbackMode::Unknown => "Unknown",
        wire::ReadbackMode::DeviceReadback => "Device readback",
        wire::ReadbackMode::ApplicationShadow => "Application shadow",
        wire::ReadbackMode::Unavailable => "Unavailable",
    }
}

pub const TRANSPORT_FIELDS: [wire::AttributeId; 8] = [
    wire::AttributeId::RingBufferLength,
    wire::AttributeId::RingLength,
    wire::AttributeId::ParallelSubmissions,
    wire::AttributeId::IteratorMaximumRawPackets,
    wire::AttributeId::IteratorTimeout,
    wire::AttributeId::RawPackets,
    wire::AttributeId::SerialSelector,
    wire::AttributeId::AddressSelector,
];

pub fn descriptor_live_writable(descriptor: &AttributeCapabilityDescriptor) -> bool {
    descriptor.writable && descriptor.change_mode == wire::ChangeMode::LiveUpdate
}

pub fn bias_bounds(capabilities: &Evk4DeviceCapabilities, field: BiasField) -> Option<BiasBounds> {
    if !field.writability().is_writable() {
        return None;
    }
    let descriptor = capabilities
        .attributes
        .iter()
        .find(|attribute| attribute.id == field.id())?;
    if !descriptor_live_writable(descriptor)
        || descriptor.bounds.knowledge != wire::ConstraintKnowledge::Known
        || descriptor.bounds.provenance != wire::ConstraintProvenance::DriverDocumentation
        || descriptor.bounds.minimum_provenance != wire::ConstraintProvenance::DriverDocumentation
        || descriptor.bounds.maximum_provenance != wire::ConstraintProvenance::DriverDocumentation
    {
        return None;
    }
    let (Some(CapabilityValue::Int16(minimum)), Some(CapabilityValue::Int16(maximum))) =
        (&descriptor.bounds.minimum, &descriptor.bounds.maximum)
    else {
        return None;
    };
    let bounds = match BiasBounds::new(*minimum, *maximum) {
        Ok(bounds) => bounds,
        Err(_) => return None,
    };
    bounds.is_within_unsigned_byte().then_some(bounds)
}

pub fn raw_threshold_descriptor<'a>(
    capabilities: &'a Evk4DeviceCapabilities,
    field: BiasField,
) -> Option<&'a AttributeCapabilityDescriptor> {
    if field.bounds_policy() != BiasBoundsPolicy::NativeThresholdRepresentation {
        return None;
    }
    if capabilities.model != wire::DeviceModel::PropheseeEvk4
        || !configuration::NATIVE_DRIVER_PROFILE
            .matches(&capabilities.driver_name, &capabilities.driver_version)
    {
        return None;
    }
    let descriptor = capabilities
        .attributes
        .iter()
        .find(|attribute| attribute.id == field.id())?;
    if descriptor.field_path != field.path()
        || descriptor.value_type() != wire::AttributeValueType::Int16
        || descriptor.unit != wire::AttributeUnit::Unspecified
        || descriptor.readback_mode != wire::ReadbackMode::ApplicationShadow
        || !descriptor_live_writable(descriptor)
    {
        return None;
    }
    let policy = field.bounds_policy_for(
        capabilities.model,
        &capabilities.driver_name,
        &capabilities.driver_version,
    );
    match policy.validate_capability_bounds(field, &descriptor.bounds) {
        Ok(configuration::BiasDescriptorBounds::NativeThresholdWireRepresentation(_)) => {
            Some(descriptor)
        }
        Ok(
            configuration::BiasDescriptorBounds::Reported(_)
            | configuration::BiasDescriptorBounds::Unknown,
        )
        | Err(_) => None,
    }
}

pub fn requires_reopen(id: wire::AttributeId) -> bool {
    matches!(
        id,
        wire::AttributeId::RateLimiter
            | wire::AttributeId::EnableExternalTrigger
            | wire::AttributeId::Clock
    )
}

pub fn set_open_time_fields(
    target: &mut DeviceSensorConfiguration,
    source: &DeviceSensorConfiguration,
) {
    target.enable_external_trigger = source.enable_external_trigger;
    target.clock = source.clock;
    target.rate_limiter = source.rate_limiter.clone();
}

pub fn native_reopen_descriptor(
    capabilities: &Evk4DeviceCapabilities,
    id: wire::AttributeId,
) -> Option<&AttributeCapabilityDescriptor> {
    if capabilities.model != wire::DeviceModel::PropheseeEvk4
        || !configuration::NATIVE_DRIVER_PROFILE
            .matches(&capabilities.driver_name, &capabilities.driver_version)
    {
        return None;
    }
    let (field_path, value_kind) = match id {
        wire::AttributeId::EnableExternalTrigger => (
            "enable_external_trigger",
            configuration::CapabilityValueKind::Boolean,
        ),
        wire::AttributeId::Clock => ("clock", configuration::CapabilityValueKind::Clock),
        wire::AttributeId::RateLimiter => (
            "rate_limiter",
            configuration::CapabilityValueKind::RateLimiter,
        ),
        _ => return None,
    };
    capabilities.attributes.iter().find(|attribute| {
        attribute.id == id
            && attribute.field_path == field_path
            && attribute.value_kind() == value_kind
            && attribute.writable
            && attribute.change_mode == wire::ChangeMode::ReopenRequired
            && attribute.readback_mode == wire::ReadbackMode::ApplicationShadow
    })
}

pub fn native_reopen_profile_available(capabilities: &Evk4DeviceCapabilities) -> bool {
    [
        wire::AttributeId::EnableExternalTrigger,
        wire::AttributeId::Clock,
        wire::AttributeId::RateLimiter,
    ]
    .into_iter()
    .all(|id| native_reopen_descriptor(capabilities, id).is_some())
}

pub fn has_driver_default(capabilities: &Evk4DeviceCapabilities, id: wire::AttributeId) -> bool {
    if BiasField::from_attribute_id(id).is_some() || requires_reopen(id) {
        return false;
    }
    capabilities.attributes.iter().any(|attribute| {
        attribute.id == id
            && descriptor_live_writable(attribute)
            && matches!(
                attribute.default_provenance,
                wire::DefaultProvenance::DriverFactory
                    | wire::DefaultProvenance::DriverCompiledConfiguration
            )
            && if attribute.default_is_absent {
                id == wire::AttributeId::RateLimiter
            } else {
                attribute.default_value.is_some()
            }
    })
}

pub fn default_configuration_from_descriptors(
    capabilities: &Evk4DeviceCapabilities,
) -> DeviceSensorConfiguration {
    let mut configuration = DeviceSensorConfiguration::default();
    for descriptor in &capabilities.attributes {
        if descriptor.id == wire::AttributeId::RateLimiter && descriptor.default_is_absent {
            configuration.rate_limiter = None;
            continue;
        }
        if descriptor.default_is_absent {
            continue;
        }
        let Some(value) = descriptor.default_value.as_ref() else {
            continue;
        };
        if let Some(field) = BiasField::from_attribute_id(descriptor.id) {
            if let CapabilityValue::Int16(value) = value {
                field.set(&mut configuration.biases, *value);
            }
            continue;
        }
        match (descriptor.id, value) {
            (wire::AttributeId::XMask, CapabilityValue::UInt64Vector(value)) => {
                configuration.x_mask = value.clone()
            }
            (wire::AttributeId::YMask, CapabilityValue::UInt64Vector(value)) => {
                configuration.y_mask = value.clone()
            }
            (wire::AttributeId::PixelMask, CapabilityValue::UInt64Vector(value)) => {
                configuration.pixel_mask = value.clone()
            }
            (wire::AttributeId::MaskIntersectionOnly, CapabilityValue::Boolean(value)) => {
                configuration.mask_intersection_only = *value
            }
            (wire::AttributeId::EnableExternalTrigger, CapabilityValue::Boolean(value)) => {
                configuration.enable_external_trigger = *value
            }
            (wire::AttributeId::EnableOutput, CapabilityValue::Boolean(value)) => {
                configuration.enable_output = *value
            }
            (wire::AttributeId::Clock, CapabilityValue::Clock(value)) => {
                configuration.clock = *value
            }
            (wire::AttributeId::RateLimiter, CapabilityValue::RateLimiter(value)) => {
                configuration.rate_limiter = Some(value.clone())
            }
            _ => {}
        }
    }
    configuration
}

pub fn descriptor_control_status(
    descriptor: Option<&AttributeCapabilityDescriptor>,
    sensor_writes_allowed: bool,
) -> String {
    let Some(descriptor) = descriptor else {
        return "Unsupported: the device did not publish this attribute".into();
    };
    if descriptor.change_mode == wire::ChangeMode::ReopenRequired {
        return "Requires reopening the camera. Read-only in this session.".into();
    }
    if !descriptor.writable || descriptor.change_mode == wire::ChangeMode::ReadOnly {
        return "Read-only per device capability descriptor".into();
    }
    if descriptor.change_mode == wire::ChangeMode::Unknown {
        return "Change mode unknown. Editing disabled.".into();
    }
    if !sensor_writes_allowed {
        return "Locked until a live camera is active and recording is confirmed idle".into();
    }
    "Live update advertised. Edits remain a draft until submitted.".into()
}

pub fn bias_control_status(
    field: BiasField,
    descriptor: Option<&AttributeCapabilityDescriptor>,
    bounds: Option<BiasBounds>,
    sensor_writes_allowed: bool,
) -> String {
    if field.writability() == BiasWritability::SharedReference {
        return "Shared threshold reference. Not editable in this control surface.".into();
    }
    let Some(descriptor) = descriptor else {
        return descriptor_control_status(None, sensor_writes_allowed);
    };
    let access = descriptor_control_status(Some(descriptor), sensor_writes_allowed);
    if access != "Live update advertised. Edits remain a draft until submitted." {
        return access;
    }
    if descriptor.bounds.knowledge != wire::ConstraintKnowledge::Known {
        return "Device-reported safe bounds unknown. Read-only.".into();
    }
    if descriptor.bounds.provenance != wire::ConstraintProvenance::DriverDocumentation
        || descriptor.bounds.minimum_provenance != wire::ConstraintProvenance::DriverDocumentation
        || descriptor.bounds.maximum_provenance != wire::ConstraintProvenance::DriverDocumentation
    {
        return "No verified native-driver safe bounds. Read-only.".into();
    }
    let Some(bounds) = bounds else {
        return "Reported bounds do not fit the raw unsigned 8-bit register. Read-only.".into();
    };
    format!(
        "Verified native-driver range {}–{} raw register codes. Not calibrated contrast.",
        bounds.minimum(),
        bounds.maximum()
    )
}

pub fn format_bias_draft(value: Option<i16>) -> String {
    match value {
        Some(value) if BiasBounds::unsigned_byte().contains(value) => {
            format!("{value} (raw 0x{value:02X})")
        }
        Some(value) => format!("{value} (not representable by the unsigned 8-bit driver field)"),
        None => "Unavailable".into(),
    }
}

pub fn mask_length(target: EditTarget) -> usize {
    let mask = match target.mask_kind() {
        Some(mask) => mask.mask_field(),
        None => return 0,
    };
    configuration::EVK4_SENSOR_CONFIGURATION_PROFILE.mask_word_count(mask)
}

pub fn mask_words(
    configuration: &DeviceSensorConfiguration,
    target: EditTarget,
) -> Option<&Vec<u64>> {
    match target.mask_kind()? {
        MaskKind::X => Some(&configuration.x_mask),
        MaskKind::Y => Some(&configuration.y_mask),
        MaskKind::Pixel => Some(&configuration.pixel_mask),
    }
}

pub fn join_mask_words(words: &[u64]) -> String {
    words
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn parse_mask_text(
    text: &str,
    expected_length: usize,
) -> Result<Vec<u64>, DeviceControlsError> {
    if text.len() > 512 {
        return Err(DeviceControlsError::MaskEditorTooLong);
    }
    let words = text
        .split(',')
        .map(|part| {
            part.trim()
                .parse::<u64>()
                .map_err(|source| DeviceControlsError::MaskWordParse { source })
        })
        .collect::<Result<Vec<_>, _>>()?;
    if words.len() != expected_length {
        return Err(DeviceControlsError::MaskWordCountMismatch {
            expected: expected_length,
            received: words.len(),
        });
    }
    Ok(words)
}

pub fn default_provenance_label(provenance: wire::DefaultProvenance) -> &'static str {
    match provenance {
        wire::DefaultProvenance::DriverCompiledConfiguration => "driver compiled default",
        wire::DefaultProvenance::DriverFactory => "driver factory default",
        wire::DefaultProvenance::HostTransport => "host transport default",
        wire::DefaultProvenance::NoDefault => "no default",
        wire::DefaultProvenance::Unknown => "unknown",
    }
}

pub fn format_descriptor_default(descriptor: &AttributeCapabilityDescriptor) -> String {
    if descriptor.default_is_absent {
        "None (descriptor says default is absent)".into()
    } else if let Some(value) = descriptor.default_value.as_ref() {
        format!(
            "{value:?}, {}",
            default_provenance_label(descriptor.default_provenance)
        )
    } else {
        format!(
            "No value supplied, {}",
            default_provenance_label(descriptor.default_provenance)
        )
    }
}

pub fn transport_value(transport: &TransportOptions, id: wire::AttributeId) -> Option<String> {
    Some(match id {
        wire::AttributeId::RingBufferLength => transport.ring.buffer_length.to_string(),
        wire::AttributeId::RingLength => transport.ring.ring_length.to_string(),
        wire::AttributeId::ParallelSubmissions => transport.ring.parallel_submissions.to_string(),
        wire::AttributeId::IteratorMaximumRawPackets => {
            transport.iterator_maximum_raw_packets.to_string()
        }
        wire::AttributeId::IteratorTimeout => transport
            .iterator_timeout_seconds
            .map(|seconds| format!("{seconds} s"))
            .unwrap_or_else(|| "None".into()),
        wire::AttributeId::RawPackets => transport.raw.to_string(),
        wire::AttributeId::SerialSelector => transport
            .serial_selector
            .clone()
            .unwrap_or_else(|| "None".into()),
        wire::AttributeId::AddressSelector => transport
            .address_selector
            .clone()
            .unwrap_or_else(|| "None".into()),
        _ => return None,
    })
}

pub fn display_mode_label(mode: wire::DisplayMode) -> &'static str {
    match mode {
        wire::DisplayMode::Manual => "Manual",
        wire::DisplayMode::Automatic => "Automatic",
    }
}

pub fn display_preset_label(preset: wire::DisplayPreset) -> &'static str {
    match preset {
        wire::DisplayPreset::Balanced => "Balanced",
        wire::DisplayPreset::Detail => "Detail",
        wire::DisplayPreset::Context => "Context",
    }
}

pub fn display_preset_accumulation_ms(preset: wire::DisplayPreset) -> u32 {
    match preset {
        wire::DisplayPreset::Balanced => 50,
        wire::DisplayPreset::Detail => 25,
        wire::DisplayPreset::Context => 100,
    }
}

pub fn display_preset_policy_copy(preset: wire::DisplayPreset) -> &'static str {
    match preset {
        wire::DisplayPreset::Balanced => "5–500 ms, 5k events",
        wire::DisplayPreset::Detail => "5–250 ms, 2.5k events",
        wire::DisplayPreset::Context => "10–1,000 ms, 7.5k events",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadbackProvenance {
    RequestedShadow,
    DriverReturned,
    DeviceReadback,
    Unavailable,
}

impl ReadbackProvenance {
    pub const fn label(self) -> &'static str {
        match self {
            Self::RequestedShadow => "Requested / shadow",
            Self::DriverReturned => "Driver returned",
            Self::DeviceReadback => "Device readback",
            Self::Unavailable => "Unavailable",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ConfigurationProvenanceView {
    pub configuration_available: bool,
    pub requested: Option<DeviceSensorConfiguration>,
    pub shadow: Option<DeviceSensorConfiguration>,
    pub driver_returned: Option<DeviceSensorConfiguration>,
    pub readback: Option<DeviceSensorConfiguration>,
    pub current_origin: wire::ValueOrigin,
    pub applied_origin: wire::ValueOrigin,
    pub readback_mode: wire::ReadbackMode,
    pub capabilities_readback_mode: wire::ReadbackMode,
    pub apply_status: wire::ApplyStatus,
    pub session_generation: Option<u64>,
    pub request_id: u64,
    pub acknowledged_request_id: u64,
    pub error: Option<String>,
}

impl Default for ConfigurationProvenanceView {
    fn default() -> Self {
        Self {
            configuration_available: false,
            requested: None,
            shadow: None,
            driver_returned: None,
            readback: None,
            current_origin: wire::ValueOrigin::Unknown,
            applied_origin: wire::ValueOrigin::Unknown,
            readback_mode: wire::ReadbackMode::Unavailable,
            capabilities_readback_mode: wire::ReadbackMode::Unavailable,
            apply_status: wire::ApplyStatus::NotRequested,
            session_generation: None,
            request_id: 0,
            acknowledged_request_id: 0,
            error: None,
        }
    }
}

impl ConfigurationProvenanceView {
    pub fn from_observation(observation: &DeviceObservation) -> Self {
        let capabilities_readback_mode = observation
            .device_capabilities
            .as_ref()
            .map_or(wire::ReadbackMode::Unavailable, |caps| caps.readback_mode);
        let Some(state) = observation.configuration_state.as_ref() else {
            return Self {
                capabilities_readback_mode,
                error: observation.configuration_error.clone(),
                ..Self::default()
            };
        };
        let requested = Some(state.requested.clone());
        let shadow_from_origins = match state.current_origin {
            wire::ValueOrigin::ApplicationShadow => state.current.clone(),
            _ => match state.applied_origin {
                wire::ValueOrigin::ApplicationShadow => state.applied.clone(),
                _ => None,
            },
        };
        let shadow = shadow_from_origins.or_else(|| {
            if state.readback_mode == wire::ReadbackMode::ApplicationShadow {
                observation.acknowledged_configuration.clone()
            } else {
                None
            }
        });
        let driver_returned = if state.apply_status == wire::ApplyStatus::DriverCallReturned
            || (state.apply_status == wire::ApplyStatus::AppliedUnverified
                && state.acknowledged_request_id == state.request_id
                && state.applied.as_ref() != Some(&state.requested))
        {
            Some(state.requested.clone())
        } else {
            None
        };
        let readback = if state.readback_mode == wire::ReadbackMode::DeviceReadback {
            if state.applied_origin == wire::ValueOrigin::DeviceReadback {
                state.applied.clone()
            } else if state.current_origin == wire::ValueOrigin::DeviceReadback {
                state.current.clone()
            } else {
                None
            }
        } else {
            None
        };
        Self {
            configuration_available: true,
            requested,
            shadow,
            driver_returned,
            readback,
            current_origin: state.current_origin,
            applied_origin: state.applied_origin,
            readback_mode: state.readback_mode,
            capabilities_readback_mode,
            apply_status: state.apply_status,
            session_generation: Some(state.session_generation),
            request_id: state.request_id,
            acknowledged_request_id: state.acknowledged_request_id,
            error: state
                .error
                .clone()
                .or_else(|| observation.configuration_error.clone()),
        }
    }

    pub fn provenance(&self) -> ReadbackProvenance {
        if self.readback.is_some() {
            ReadbackProvenance::DeviceReadback
        } else if self.driver_returned.is_some() {
            ReadbackProvenance::DriverReturned
        } else if self.shadow.is_some() || self.requested.is_some() {
            ReadbackProvenance::RequestedShadow
        } else {
            ReadbackProvenance::Unavailable
        }
    }

    pub fn readback_label(&self) -> &'static str {
        readback_mode_label(self.readback_mode)
    }
}

pub fn hot_pixel_profile_summary(profile: HotPixelProfile) -> String {
    format!(
        "{} × {} sensor. {}-entry {}-word mask. {} bits per code. {}. {} × median threshold. {} baseline window.",
        profile.mask.sensor_width,
        profile.mask.sensor_height,
        profile.mask.maximum_entries,
        profile.mask.word_count,
        profile.mask.code_bits,
        hot_pixel_encoding_copy(profile.mask),
        profile.detection.median_multiplier,
        crate::rune_ui::format_duration(Some(crate::rune_ui::DurationInput::Time(
            profile.detection.baseline_window
        )))
    )
}

pub fn hot_pixel_encoding_copy(profile: PixelMaskProfile) -> String {
    match profile.encoding {
        PixelMaskEncoding::RowMajorCode { index_offset } => format!(
            "row-major code (x + y × {} + {index_offset})",
            profile.sensor_width
        ),
        PixelMaskEncoding::PackedCoordinateList => "packed coordinate list".into(),
        PixelMaskEncoding::Bitmap => "bitmap".into(),
        PixelMaskEncoding::Unsupported => "unsupported".into(),
    }
}

pub fn default_evk4_hot_pixel_profile() -> HotPixelProfile {
    HotPixelProfile {
        mask: native_stream_types::EVK4_PIXEL_MASK_PROFILE,
        detection: EVK4_HOT_PIXEL_DETECTION_PROFILE,
    }
}
