use super::device_profile::NATIVE_DRIVER_PROFILE;
use super::sensor_presets::{PresetDriver, PresetError, SensorPreset};
use crate::capture_protocol::{
    configuration::{
        self, AttributeCapabilityDescriptor, BiasBounds, BiasBoundsPolicy, BiasDescriptorBounds,
        BiasField, BiasWritability, CapabilityValue, DeviceSensorConfiguration,
        Evk4DeviceCapabilities,
    },
    wire,
};
use crate::process_supervisor::{HotPixelMaskApplication, Phase, Snapshot};

#[derive(Clone, Debug, PartialEq)]
pub(super) enum CameraControlError {
    Configuration {
        source: configuration::ConfigurationError,
    },
    PresetDriverRejected {
        source: PresetError,
    },
    PresetFileRejected {
        source: PresetError,
    },
    SupervisorRejected {
        detail: String,
    },
    UnrecognizedAttribute {
        id: wire::AttributeId,
    },
    PresetWritesUnavailable,
    PresetOperationPending,
    CurrentConfigurationUnavailable,
    CameraDraftUnavailable,
    PresetSessionChanged,
    CameraDescriptorsUnavailable,
    DeviceDescriptorsUnavailable,
    PresetDriverIdentityMismatch,
    PresetReadOnlyBias {
        field: BiasField,
    },
    PresetBiasOutOfRange {
        field: BiasField,
        minimum: i16,
        maximum: i16,
    },
    PresetUndocumentedBias {
        field: BiasField,
    },
    PresetUnavailableField {
        field: &'static str,
    },
    CameraConfigurationUnavailable,
    CameraConfigurationNotAvailable,
    CameraConfigurationNotAvailableForReconnect,
    BiasUnqualified {
        field: BiasField,
    },
    BiasSharedReference {
        field: BiasField,
    },
    RawBiasRegisterOutOfBounds,
    BiasBoundsUnavailable,
    BiasValueOutOfRange {
        minimum: i16,
        maximum: i16,
    },
    ExpertRawThresholdFieldOnly,
    RawThresholdParse {
        source: std::num::ParseIntError,
    },
    RawThresholdRegisterOutOfRange,
    ConfigurationGenerationStale,
    ConfigurationGenerationChanged,
    OutstandingConfigurationOperationEditing,
    OutstandingSubmissionBeforeDefaults,
    OutstandingConfigurationOperationBeforeApply,
    OutstandingConfigurationOperationBeforeReconnect,
    DriverCallReturnRequiredForEdit,
    RawThresholdDescriptorUnavailable,
    NotMaskField,
    MaskEditorTooLong,
    MaskWordParse {
        source: std::num::ParseIntError,
    },
    MaskWordCountMismatch {
        expected: usize,
        received: usize,
    },
    SensorWritesLocked,
    NoConfirmedConfigurationToRevert,
    DriverDefaultsRequireIdleCamera,
    CameraAttributeDescriptorsUnavailable,
    NoSupportedDescriptorDefaults,
    CameraSensorWritesUnavailable,
    DriverCallReturnRequiredBeforeSubmit,
    WaitingForOutstandingConfigurationSubmission,
    NoCameraControlChangesToApply,
    OpenTimeChangesRequireReconnect,
    CameraReopenUnavailable,
    DriverCallReturnRequiredBeforeReconnect,
    ApplyLiveSensorChangesFirst,
    NativeReopenDescriptorsUnavailable,
    DisplayRequiresActiveSource,
    DisplayDriverCallReturnRequired,
    DisplaySubmissionPending,
    NoDisplayChangesToApply,
    DisplayConfigurationUnavailable,
    DisplaySettingsUnavailable,
    NoConfirmedDisplaySettingsToRevert,
    CameraReopenRequestRequired,
    EditorOrPresetOperationActive,
    InvalidBiasValue {
        source: std::num::ParseIntError,
    },
    InvalidReferencePeriodText {
        source: std::num::ParseIntError,
    },
    ReferencePeriodOutOfRange,
    InvalidEventRateLimit {
        source: std::num::ParseIntError,
    },
    EventRateLimitOutOfRange,
    PresetSavePanelUnavailable {
        detail: String,
    },
    PresetSavePanelClosed {
        detail: String,
    },
    PresetLoadPanelUnavailable {
        detail: String,
    },
    PresetLoadPanelClosed {
        detail: String,
    },
    PresetSelectionRequiresOneFile,
    HotPixelMaskPreparation {
        detail: String,
    },
}

impl std::fmt::Display for CameraControlError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Configuration { source } => write!(formatter, "{source}"),
            Self::PresetDriverRejected { source } | Self::PresetFileRejected { source } => {
                write!(formatter, "{source}")
            }
            Self::SupervisorRejected { detail } => formatter.write_str(detail),
            Self::HotPixelMaskPreparation { detail } => formatter.write_str(detail),
            Self::UnrecognizedAttribute { id } => write!(
                formatter,
                "Attribute {} is not a recognized camera field.",
                id.raw_value()
            ),
            Self::PresetWritesUnavailable => formatter.write_str(
                "Preset save/load requires a ready camera with recording confirmed idle.",
            ),
            Self::PresetOperationPending => formatter.write_str(
                "Wait for the pending camera operation before saving or loading a preset.",
            ),
            Self::CurrentConfigurationUnavailable => {
                formatter.write_str("Wait for the current camera configuration.")
            }
            Self::CameraDraftUnavailable => formatter.write_str("Camera draft is unavailable."),
            Self::PresetSessionChanged => formatter.write_str(
                "The camera session or draft changed while loading. Load the preset again to review it against the current draft.",
            ),
            Self::CameraDescriptorsUnavailable => {
                formatter.write_str("Camera descriptors are unavailable.")
            }
            Self::DeviceDescriptorsUnavailable => {
                formatter.write_str("Device descriptors are unavailable.")
            }
            Self::CameraAttributeDescriptorsUnavailable => {
                formatter.write_str("Camera attribute descriptors are unavailable.")
            }
            Self::PresetDriverIdentityMismatch => {
                formatter.write_str("Preset driver identity does not match the current camera.")
            }
            Self::PresetReadOnlyBias { field } => {
                write!(formatter, "Preset changes read-only bias {}.", field.label())
            }
            Self::PresetBiasOutOfRange {
                field,
                minimum,
                maximum,
            } => write!(
                formatter,
                "Preset {} is outside the documented range {}–{}.",
                field.label(),
                minimum,
                maximum
            ),
            Self::PresetUndocumentedBias { field } => write!(
                formatter,
                "Preset changes {} without documented safe bounds. ON/OFF raw codes require explicit expert entry opt-in before loading.",
                field.label()
            ),
            Self::PresetUnavailableField { field } => write!(
                formatter,
                "Preset changes unavailable or read-only field {field}."
            ),
            Self::CameraConfigurationUnavailable => {
                formatter.write_str("Camera configuration is unavailable.")
            }
            Self::CameraConfigurationNotAvailable => {
                formatter.write_str("Camera configuration is not available.")
            }
            Self::CameraConfigurationNotAvailableForReconnect => {
                formatter.write_str("Camera configuration is not available for reconnect.")
            }
            Self::BiasUnqualified { field } => write!(
                formatter,
                "{} is omitted until its applicability to the detected sensor is verified.",
                field.label()
            ),
            Self::BiasSharedReference { field } => write!(
                formatter,
                "{} is a shared threshold reference and stays read-only in this control surface.",
                field.label()
            ),
            Self::RawBiasRegisterOutOfBounds => formatter.write_str(
                "Raw driver bias registers are unsigned 8-bit values. Enter 0–255.",
            ),
            Self::BiasBoundsUnavailable => formatter.write_str(
                "This bias is read-only until matching native-driver documentation supplies safe bounds.",
            ),
            Self::BiasValueOutOfRange { minimum, maximum } => write!(
                formatter,
                "Value must be within the reported range {minimum}–{maximum}."
            ),
            Self::ExpertRawThresholdFieldOnly => formatter.write_str(
                "Expert raw entry is limited to the ON and OFF threshold registers.",
            ),
            Self::RawThresholdParse { .. } | Self::RawThresholdRegisterOutOfRange => {
                formatter.write_str("Enter an unsigned 8-bit raw register code from 0 to 255.")
            }
            Self::ConfigurationGenerationStale => formatter.write_str(
                "Camera configuration generation is stale. Wait for the fresh session state.",
            ),
            Self::ConfigurationGenerationChanged => formatter.write_str(
                "Camera configuration generation changed. Wait for the fresh session state.",
            ),
            Self::OutstandingConfigurationOperationEditing => formatter.write_str(
                "Wait for the outstanding camera configuration operation before editing.",
            ),
            Self::OutstandingSubmissionBeforeDefaults => formatter.write_str(
                "Wait for the outstanding submission status before staging defaults.",
            ),
            Self::OutstandingConfigurationOperationBeforeApply => formatter.write_str(
                "Wait for the outstanding camera configuration operation before another apply.",
            ),
            Self::OutstandingConfigurationOperationBeforeReconnect => formatter.write_str(
                "Wait for the outstanding camera configuration operation before reconnecting.",
            ),
            Self::DriverCallReturnRequiredForEdit => formatter.write_str(
                "A matching camera driver-call return is required before editing another request.",
            ),
            Self::RawThresholdDescriptorUnavailable => formatter.write_str(
                "The native driver has not published a separate raw-register representation bound for this threshold.",
            ),
            Self::NotMaskField => formatter.write_str("Not a mask field."),
            Self::MaskEditorTooLong => {
                formatter.write_str("Mask editor is limited to 512 bytes.")
            }
            Self::MaskWordParse { .. } => {
                formatter.write_str("Enter comma-separated unsigned 64-bit mask words.")
            }
            Self::MaskWordCountMismatch { expected, received } => write!(
                formatter,
                "Mask requires exactly {expected} words. Received {received}."
            ),
            Self::SensorWritesLocked => formatter.write_str(
                "Sensor writes are locked by the active source or live recording state.",
            ),
            Self::NoConfirmedConfigurationToRevert => {
                formatter.write_str("No confirmed configuration is available to revert to.")
            }
            Self::DriverDefaultsRequireIdleCamera => formatter.write_str(
                "Driver defaults can only be staged for a ready camera while recording is confirmed idle.",
            ),
            Self::NoSupportedDescriptorDefaults => formatter.write_str(
                "No supported descriptor defaults are available. Unqualified biases and open-time settings are excluded.",
            ),
            Self::CameraSensorWritesUnavailable => formatter.write_str(
                "Camera sensor writes are unavailable for this source or while capture/recording is locked.",
            ),
            Self::DriverCallReturnRequiredBeforeSubmit => formatter.write_str(
                "A matching camera driver-call return is required before submitting another request.",
            ),
            Self::WaitingForOutstandingConfigurationSubmission => formatter.write_str(
                "Waiting for the outstanding configuration submission before another apply.",
            ),
            Self::NoCameraControlChangesToApply => {
                formatter.write_str("There are no camera-control changes to apply.")
            }
            Self::OpenTimeChangesRequireReconnect => formatter.write_str(
                "Open-time changes require Reconnect Camera. There are no live sensor changes to apply.",
            ),
            Self::CameraReopenUnavailable => formatter.write_str(
                "Camera reopen requires a live camera with reopen support and recording confirmed idle.",
            ),
            Self::DriverCallReturnRequiredBeforeReconnect => {
                formatter.write_str("A matching camera driver-call return is required before another request.")
            }
            Self::ApplyLiveSensorChangesFirst => formatter.write_str(
                "Apply live sensor changes first. The open-time draft remains staged for reconnect.",
            ),
            Self::NativeReopenDescriptorsUnavailable => write!(
                formatter,
                "Open-time controls require native EVK4 driver {} descriptors.",
                NATIVE_DRIVER_PROFILE.version
            ),
            Self::DisplayRequiresActiveSource => {
                formatter.write_str("Display settings require an active capture source.")
            }
            Self::DisplayDriverCallReturnRequired => formatter.write_str(
                "A matching display driver-call return is required before submitting another request.",
            ),
            Self::DisplaySubmissionPending => formatter.write_str(
                "Wait for the outstanding display submission status before another apply.",
            ),
            Self::NoDisplayChangesToApply => {
                formatter.write_str("There are no display changes to apply.")
            }
            Self::DisplayConfigurationUnavailable => formatter.write_str(
                "Display settings are not available until the worker publishes its configuration.",
            ),
            Self::DisplaySettingsUnavailable => {
                formatter.write_str("Display settings are unavailable.")
            }
            Self::NoConfirmedDisplaySettingsToRevert => formatter.write_str(
                "No confirmed display settings are available to revert to.",
            ),
            Self::CameraReopenRequestRequired => {
                formatter.write_str("Camera reopen requires a reopen request.")
            }
            Self::EditorOrPresetOperationActive => formatter.write_str(
                "Finish the active editor or file operation before saving or loading a preset.",
            ),
            Self::InvalidBiasValue { .. } => {
                formatter.write_str("Enter an integer bias value.")
            }
            Self::InvalidReferencePeriodText { .. } => {
                formatter.write_str("Enter a 1–200 microsecond reference period.")
            }
            Self::ReferencePeriodOutOfRange => {
                formatter.write_str("Reference period must be 1–200 microseconds.")
            }
            Self::InvalidEventRateLimit { .. } => {
                formatter.write_str("Enter an ERC event limit from 0 to 4,194,303.")
            }
            Self::EventRateLimitOutOfRange => formatter.write_str(
                "ERC event limit must fit the native 22-bit register (0–4,194,303).",
            ),
            Self::PresetSavePanelUnavailable { detail } => {
                write!(formatter, "Cannot open preset save panel: {detail}")
            }
            Self::PresetSavePanelClosed { detail } => {
                write!(formatter, "Preset save panel closed: {detail}")
            }
            Self::PresetLoadPanelUnavailable { detail } => {
                write!(formatter, "Cannot open preset file panel: {detail}")
            }
            Self::PresetLoadPanelClosed { detail } => {
                write!(formatter, "Preset file panel closed: {detail}")
            }
            Self::PresetSelectionRequiresOneFile => {
                formatter.write_str("Select exactly one preset file.")
            }
        }
    }
}

impl std::error::Error for CameraControlError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Configuration { source } => Some(source),
            Self::PresetDriverRejected { source } | Self::PresetFileRejected { source } => {
                Some(source)
            }
            Self::RawThresholdParse { source }
            | Self::MaskWordParse { source }
            | Self::InvalidBiasValue { source }
            | Self::InvalidReferencePeriodText { source }
            | Self::InvalidEventRateLimit { source } => Some(source),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct PresetDraftCheckpoint {
    pub(super) session_generation: u64,
    pub(super) request_id: u64,
    pub(super) draft: DeviceSensorConfiguration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MaskKind {
    X,
    Y,
    Pixel,
}

impl MaskKind {
    pub(super) const ALL: [Self; 3] = [Self::X, Self::Y, Self::Pixel];

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::X => "X mask",
            Self::Y => "Y mask",
            Self::Pixel => "Pixel mask",
        }
    }

    pub(super) const fn attribute_id(self) -> wire::AttributeId {
        match self {
            Self::X => wire::AttributeId::XMask,
            Self::Y => wire::AttributeId::YMask,
            Self::Pixel => wire::AttributeId::PixelMask,
        }
    }

    pub(super) const fn from_attribute_id(id: wire::AttributeId) -> Option<Self> {
        match id {
            wire::AttributeId::XMask => Some(Self::X),
            wire::AttributeId::YMask => Some(Self::Y),
            wire::AttributeId::PixelMask => Some(Self::Pixel),
            _ => None,
        }
    }

    pub(super) const fn edit_target(self) -> EditTarget {
        match self {
            Self::X => EditTarget::XMask,
            Self::Y => EditTarget::YMask,
            Self::Pixel => EditTarget::PixelMask,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AttributeKind {
    Bias(configuration::BiasField),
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
    pub(super) fn from_id(id: wire::AttributeId) -> Option<Self> {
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

    pub(super) fn attribute_id(self) -> wire::AttributeId {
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

    pub(super) fn label(self) -> &'static str {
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

pub(super) fn attribute_label(id: wire::AttributeId) -> Result<&'static str, CameraControlError> {
    if let Some(mask) = MaskKind::from_attribute_id(id) {
        return Ok(mask.label());
    }
    AttributeKind::from_id(id)
        .map(AttributeKind::label)
        .ok_or(CameraControlError::UnrecognizedAttribute { id })
}

pub(super) fn device_model_label(model: wire::DeviceModel) -> &'static str {
    match model {
        wire::DeviceModel::PropheseeEvk4 => "Prophesee EVK4",
        wire::DeviceModel::PropheseeEvk3Hd => "Prophesee EVK3 HD",
        wire::DeviceModel::Unknown => "Unknown",
    }
}

pub(super) fn readback_mode_label(mode: wire::ReadbackMode) -> &'static str {
    match mode {
        wire::ReadbackMode::Unknown => "Unknown",
        wire::ReadbackMode::DeviceReadback => "Device readback",
        wire::ReadbackMode::ApplicationShadow => "Application shadow",
        wire::ReadbackMode::Unavailable => "Unavailable",
    }
}

pub(super) const TRANSPORT_FIELDS: [wire::AttributeId; 8] = [
    wire::AttributeId::RingBufferLength,
    wire::AttributeId::RingLength,
    wire::AttributeId::ParallelSubmissions,
    wire::AttributeId::IteratorMaximumRawPackets,
    wire::AttributeId::IteratorTimeout,
    wire::AttributeId::RawPackets,
    wire::AttributeId::SerialSelector,
    wire::AttributeId::AddressSelector,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EditTarget {
    Bias(BiasField),
    XMask,
    YMask,
    PixelMask,
    RatePeriod,
    RateMaximum,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ConfigurationRequest {
    pub(super) session_generation: u64,
    pub(super) request_id: u64,
}

impl ConfigurationRequest {
    pub(super) fn new(session_generation: u64, request_id: u64) -> Self {
        Self {
            session_generation,
            request_id,
        }
    }

    fn from_snapshot(pending: (u64, u64)) -> Self {
        Self::new(pending.0, pending.1)
    }
}

#[derive(Clone, Debug)]
pub(super) enum AppliedConfiguration<C> {
    Unconfirmed(C),
    Confirmed(C),
}

impl<C> AppliedConfiguration<C> {
    fn configuration(&self) -> &C {
        match self {
            Self::Unconfirmed(configuration) | Self::Confirmed(configuration) => configuration,
        }
    }

    fn confirmed(&self) -> Option<&C> {
        match self {
            Self::Confirmed(configuration) => Some(configuration),
            Self::Unconfirmed(_) => None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) enum ConfigurationRequestPhase<C> {
    #[default]
    Idle,
    Pending {
        request: ConfigurationRequest,
        expected: C,
    },
    Submitted {
        request: ConfigurationRequest,
        expected: C,
    },
    Failed {
        request: ConfigurationRequest,
        error: String,
    },
}

impl<C: Clone> ConfigurationRequestPhase<C> {
    fn active(&self) -> Option<ConfigurationRequest> {
        match self {
            Self::Pending { request, .. } | Self::Submitted { request, .. } => Some(*request),
            Self::Idle | Self::Failed { .. } => None,
        }
    }

    fn pending(&self) -> Option<ConfigurationRequest> {
        match self {
            Self::Pending { request, .. } => Some(*request),
            Self::Idle | Self::Submitted { .. } | Self::Failed { .. } => None,
        }
    }

    fn submitted(&self) -> Option<ConfigurationRequest> {
        match self {
            Self::Submitted { request, .. } => Some(*request),
            Self::Idle | Self::Pending { .. } | Self::Failed { .. } => None,
        }
    }

    fn failed(&self) -> Option<ConfigurationRequest> {
        match self {
            Self::Failed { request, .. } => Some(*request),
            Self::Idle | Self::Pending { .. } | Self::Submitted { .. } => None,
        }
    }

    fn expected(&self) -> Option<&C> {
        match self {
            Self::Pending { expected, .. } | Self::Submitted { expected, .. } => Some(expected),
            Self::Idle | Self::Failed { .. } => None,
        }
    }

    fn error(&self) -> Option<&str> {
        match self {
            Self::Failed { error, .. } => Some(error),
            Self::Idle | Self::Pending { .. } | Self::Submitted { .. } => None,
        }
    }

    fn begin(&mut self, request: ConfigurationRequest, expected: C) -> Option<C> {
        let previous = self.expected().cloned();
        *self = Self::Pending { request, expected };
        previous
    }

    fn submit(&mut self, request: ConfigurationRequest, expected: C) {
        if self.active().is_some_and(|active| active != request) {
            return;
        }
        *self = Self::Submitted { request, expected };
    }

    fn acknowledge(&mut self) -> Option<C> {
        let expected = self.expected().cloned();
        *self = Self::Idle;
        expected
    }

    fn fail(&mut self, request: ConfigurationRequest, error: String) {
        if self.active().is_some_and(|active| active != request) {
            return;
        }
        *self = Self::Failed { request, error };
    }

    fn interrupt(&mut self, pending_error: String, submitted_error: String) -> bool {
        match self {
            Self::Pending { request, .. } => {
                let request = *request;
                *self = Self::Failed {
                    request,
                    error: pending_error,
                };
                true
            }
            Self::Submitted { request, .. } => {
                let request = *request;
                *self = Self::Failed {
                    request,
                    error: submitted_error,
                };
                true
            }
            Self::Idle | Self::Failed { .. } => false,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) enum ConfigurationSession<C> {
    #[default]
    Unavailable,
    Ready {
        generation: u64,
        applied: AppliedConfiguration<C>,
        draft: C,
        request: ConfigurationRequestPhase<C>,
        notice: Option<String>,
    },
}

impl<C: Clone + PartialEq> ConfigurationSession<C> {
    fn generation(&self) -> Option<u64> {
        match self {
            Self::Unavailable => None,
            Self::Ready { generation, .. } => Some(*generation),
        }
    }

    fn draft(&self) -> Option<&C> {
        match self {
            Self::Unavailable => None,
            Self::Ready { draft, .. } => Some(draft),
        }
    }

    fn applied(&self) -> Option<&C> {
        match self {
            Self::Unavailable => None,
            Self::Ready { applied, .. } => applied.confirmed(),
        }
    }

    fn baseline(&self) -> Option<&C> {
        match self {
            Self::Unavailable => None,
            Self::Ready {
                applied, request, ..
            } => Some(
                request
                    .expected()
                    .unwrap_or_else(|| applied.configuration()),
            ),
        }
    }

    pub(super) fn request(&self) -> Option<ConfigurationRequest> {
        match self {
            Self::Unavailable => None,
            Self::Ready { request, .. } => request.active(),
        }
    }

    fn pending(&self) -> Option<ConfigurationRequest> {
        match self {
            Self::Unavailable => None,
            Self::Ready { request, .. } => request.pending(),
        }
    }

    fn submitted(&self) -> Option<ConfigurationRequest> {
        match self {
            Self::Unavailable => None,
            Self::Ready { request, .. } => request.submitted(),
        }
    }

    fn failed(&self) -> Option<ConfigurationRequest> {
        match self {
            Self::Unavailable => None,
            Self::Ready { request, .. } => request.failed(),
        }
    }

    pub(super) fn expected(&self) -> Option<&C> {
        match self {
            Self::Unavailable => None,
            Self::Ready { request, .. } => request.expected(),
        }
    }

    fn error(&self) -> Option<&str> {
        match self {
            Self::Unavailable => None,
            Self::Ready {
                request, notice, ..
            } => request.error().or(notice.as_deref()),
        }
    }

    fn dirty(&self) -> bool {
        match self {
            Self::Unavailable => false,
            Self::Ready { draft, .. } => self.baseline().is_some_and(|baseline| draft != baseline),
        }
    }

    pub(super) fn set_draft(&mut self, draft: C) {
        if let Self::Ready { draft: current, .. } = self {
            *current = draft;
        }
    }

    pub(super) fn set_notice(&mut self, notice: Option<String>) {
        if let Self::Ready {
            notice: current, ..
        } = self
        {
            *current = notice;
        }
    }

    fn set_error(&mut self, error: String) {
        if let Self::Ready {
            request, notice, ..
        } = self
        {
            match request {
                ConfigurationRequestPhase::Failed { error: current, .. } => *current = error,
                _ => *notice = Some(error),
            }
        }
    }

    fn confirm_applied(&mut self, configuration: C) {
        if let Self::Ready { applied, .. } = self {
            *applied = AppliedConfiguration::Confirmed(configuration);
        }
    }

    fn begin(&mut self, request: ConfigurationRequest, expected: C) -> Option<C> {
        match self {
            Self::Unavailable => None,
            Self::Ready {
                request: current, ..
            } => current.begin(request, expected),
        }
    }

    fn submit(&mut self, request: ConfigurationRequest, expected: C) {
        if let Self::Ready {
            request: current, ..
        } = self
        {
            current.submit(request, expected);
        }
    }

    fn acknowledge(&mut self, acknowledged: C) -> Option<C> {
        match self {
            Self::Unavailable => None,
            Self::Ready {
                applied,
                request,
                notice,
                ..
            } => {
                let expected = request.acknowledge();
                *applied = AppliedConfiguration::Confirmed(acknowledged);
                *notice = None;
                expected
            }
        }
    }

    fn fail(&mut self, request: ConfigurationRequest, error: String) {
        if let Self::Ready {
            request: current,
            notice,
            ..
        } = self
        {
            current.fail(request, error);
            *notice = None;
        }
    }

    fn interrupt(&mut self, pending_error: String, submitted_error: String) -> bool {
        match self {
            Self::Unavailable => false,
            Self::Ready {
                request, notice, ..
            } => {
                let interrupted = request.interrupt(pending_error, submitted_error);
                if interrupted {
                    *notice = None;
                }
                interrupted
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CorrelationKind {
    Sensor,
    Display,
}

struct CorrelationSnapshot<'a, C> {
    kind: CorrelationKind,
    identity: ConfigurationRequest,
    requested: &'a C,
    pending_from_snapshot: Option<ConfigurationRequest>,
    acknowledged: Option<&'a C>,
    apply_status: wire::ApplyStatus,
    request_id: u64,
    acknowledged_request_id: u64,
    state_error: Option<&'a str>,
    configuration_error: Option<&'a str>,
    submission_returned: bool,
    accepted_terminal: bool,
    session_active: bool,
    superseded_message: &'static str,
    rejected_message: &'static str,
    pending_ended_message: &'static str,
}

fn correlate_configuration_snapshot<C: Clone + PartialEq>(
    session: &mut ConfigurationSession<C>,
    observation: CorrelationSnapshot<'_, C>,
) {
    let active_request = session.request();
    let incoming_request = observation.pending_from_snapshot.or_else(|| {
        active_request
            .filter(|previous| {
                previous.session_generation == observation.identity.session_generation
                    && previous.request_id < observation.request_id
            })
            .map(|_| observation.identity)
    });
    if let Some(request) = incoming_request
        && request == observation.identity
        && active_request != Some(request)
    {
        if active_request.is_some_and(|previous| previous != request) {
            let previous_configuration = session.expected().cloned();
            session.set_error(observation.superseded_message.to_owned());
            if session.draft() == previous_configuration.as_ref() {
                session.set_draft(observation.requested.clone());
            }
        }
        session.begin(request, observation.requested.clone());
    }
    let newer_local_request = session
        .request()
        .is_some_and(|request| request != observation.identity);
    let newer_snapshot_request = observation
        .pending_from_snapshot
        .is_some_and(|request| request != observation.identity);
    if !newer_local_request && !newer_snapshot_request {
        let submission_eligible = observation.submission_returned
            && observation.request_id != 0
            && observation.acknowledged_request_id <= observation.request_id
            && match observation.kind {
                CorrelationKind::Sensor => {
                    session.request() == Some(observation.identity) || session.request().is_none()
                }
                CorrelationKind::Display => session.pending() == Some(observation.identity),
            };
        if submission_eligible {
            let submitted = session
                .expected()
                .cloned()
                .unwrap_or_else(|| observation.requested.clone());
            session.submit(observation.identity, submitted);
            session.set_notice(None);
        } else if observation.accepted_terminal
            && observation.request_id != 0
            && observation.acknowledged_request_id == observation.request_id
            && observation.acknowledged.is_some()
        {
            let was_dirty = session.dirty();
            if let Some(acknowledged) = observation.acknowledged.cloned() {
                let requested = session
                    .acknowledge(acknowledged.clone())
                    .or_else(|| Some(observation.requested.clone()));
                if requested
                    .as_ref()
                    .is_some_and(|requested| session.draft() == Some(requested))
                    || !was_dirty
                {
                    session.set_draft(acknowledged);
                }
            }
        } else if matches!(
            observation.apply_status,
            wire::ApplyStatus::Failed | wire::ApplyStatus::Rejected
        ) && observation.acknowledged_request_id <= observation.request_id
            && (session.request() == Some(observation.identity) || session.request().is_none())
        {
            let error = observation
                .state_error
                .or(observation.configuration_error)
                .unwrap_or(observation.rejected_message)
                .to_owned();
            session.fail(observation.identity, error);
        } else if observation.apply_status == wire::ApplyStatus::Pending
            && session.pending() == Some(observation.identity)
            && observation.pending_from_snapshot != Some(observation.identity)
            && let Some(configuration_error) = observation.configuration_error
        {
            session.fail(observation.identity, configuration_error.to_owned());
        }
    }
    if session.pending().is_some()
        && !observation.session_active
        && let Some(pending) = session.pending()
    {
        session.fail(
            pending,
            observation
                .configuration_error
                .unwrap_or(observation.pending_ended_message)
                .to_owned(),
        );
    }
    if let Some(error) = observation.configuration_error {
        session.set_error(error.to_owned());
    }
    if !session.dirty()
        && session.request().is_none()
        && let Some(acknowledged) = observation.acknowledged
    {
        session.confirm_applied(acknowledged.clone());
        session.set_draft(acknowledged.clone());
    }
}

#[derive(Clone, Debug)]
pub(super) struct ConfigurationControls<C> {
    pub(super) session: ConfigurationSession<C>,
}

impl<C> Default for ConfigurationControls<C> {
    fn default() -> Self {
        Self {
            session: ConfigurationSession::Unavailable,
        }
    }
}

impl<C: Clone + PartialEq> ConfigurationControls<C> {
    pub(super) fn dirty(&self) -> bool {
        self.session.dirty()
    }

    pub(super) fn generation(&self) -> Option<u64> {
        self.session.generation()
    }

    pub(super) fn applied(&self) -> Option<&C> {
        self.session.applied()
    }

    pub(super) fn configuration(&self) -> Option<&C> {
        self.session.draft()
    }

    pub(super) fn error(&self) -> Option<&str> {
        self.session.error()
    }

    pub(super) fn set_error(&mut self, error: String) {
        self.session.set_error(error);
    }

    #[cfg(test)]
    pub(super) fn pending_request(&self) -> Option<ConfigurationRequest> {
        self.session.pending()
    }

    pub(super) fn failed_request(&self) -> Option<ConfigurationRequest> {
        self.session.failed()
    }

    pub(super) fn submitted_request(&self) -> Option<ConfigurationRequest> {
        self.session.submitted()
    }

    pub(super) fn pending_for_ui(&self, snapshot: &Snapshot) -> Option<ConfigurationRequest> {
        self.session.pending().or_else(|| {
            snapshot
                .pending_configuration_request
                .map(ConfigurationRequest::from_snapshot)
        })
    }

    pub(super) fn clear(&mut self) {
        self.session = ConfigurationSession::Unavailable;
    }

    pub(super) fn rebase(&mut self, generation: u64, configuration: C, acknowledged: Option<C>) {
        self.session = ConfigurationSession::Ready {
            generation,
            applied: acknowledged.map_or_else(
                || AppliedConfiguration::Unconfirmed(configuration.clone()),
                AppliedConfiguration::Confirmed,
            ),
            draft: configuration,
            request: ConfigurationRequestPhase::Idle,
            notice: None,
        };
    }

    pub(super) fn begin_request(&mut self, request: ConfigurationRequest, configuration: C) {
        self.session.begin(request, configuration);
        self.session.set_notice(None);
    }

    fn submitted_result_matches(
        &self,
        snapshot: &Snapshot,
        result_returned: impl Fn(&configuration::ConfigurationState) -> bool,
    ) -> bool {
        let Some(request) = self.session.submitted() else {
            return true;
        };
        snapshot.configuration_state.as_ref().is_some_and(|state| {
            state.session_generation == request.session_generation
                && state.request_id == request.request_id
                && state.request_id != 0
                && state.acknowledged_request_id <= state.request_id
                && result_returned(state)
        })
    }
}

pub(super) type DeviceControlsController = ConfigurationControls<DeviceSensorConfiguration>;
pub(super) type DisplayControlsController =
    ConfigurationControls<configuration::VisualizationSettings>;

#[cfg(test)]
impl<C: Clone + PartialEq> ConfigurationControls<C> {
    pub(super) fn set_draft_for_test(&mut self, draft: C) {
        self.session.set_draft(draft);
    }

    pub(super) fn stage_pending_for_test(
        &mut self,
        request: ConfigurationRequest,
        configuration: C,
    ) {
        self.session.begin(request, configuration);
    }

    pub(super) fn stage_submitted_for_test(
        &mut self,
        request: ConfigurationRequest,
        configuration: C,
    ) {
        self.session.submit(request, configuration);
    }
}

pub(super) struct PreparedConfigurationRequest {
    pub(super) state: configuration::ConfigurationState,
    pub(super) expected: ConfigurationRequest,
    pub(super) requested: DeviceSensorConfiguration,
}

#[allow(clippy::large_enum_variant)]
pub(super) enum PreparedConfigurationAction {
    Sensor(PreparedConfigurationRequest),
    HotPixelMask {
        request: PreparedConfigurationRequest,
        application: HotPixelMaskApplication,
    },
    Reopen(PreparedConfigurationRequest),
}

pub(super) struct PreparedDisplayRequest {
    pub(super) state: configuration::ConfigurationState,
    pub(super) expected: ConfigurationRequest,
    pub(super) requested: configuration::VisualizationSettings,
}

impl DeviceControlsController {
    pub(super) fn sync(&mut self, snapshot: &Snapshot) {
        let Some(state) = snapshot
            .configuration_state
            .as_ref()
            .filter(|_| snapshot.source == Some(crate::capture_protocol::Source::Camera))
        else {
            self.sync_without_camera_configuration(snapshot);
            return;
        };
        let generation = state.session_generation;
        if self.generation() != Some(generation) {
            self.rebase(
                generation,
                state.requested.clone(),
                snapshot.acknowledged_configuration.clone(),
            );
        }
        let observation = CorrelationSnapshot {
            kind: CorrelationKind::Sensor,
            identity: ConfigurationRequest::new(generation, state.request_id),
            requested: &state.requested,
            pending_from_snapshot: snapshot
                .pending_configuration_request
                .map(ConfigurationRequest::from_snapshot),
            acknowledged: snapshot.acknowledged_configuration.as_ref(),
            apply_status: state.apply_status,
            request_id: state.request_id,
            acknowledged_request_id: state.acknowledged_request_id,
            state_error: state.error.as_deref(),
            configuration_error: snapshot.configuration_error.as_deref(),
            submission_returned: sensor_submission_returned(state),
            accepted_terminal: matches!(
                state.apply_status,
                wire::ApplyStatus::AppliedUnverified | wire::ApplyStatus::VerifiedReadback
            ),
            session_active: snapshot.phase == Phase::Running && snapshot.camera_ready,
            superseded_message: "A newer configuration request replaced this one. Waiting for it to finish.",
            rejected_message: "The camera rejected the configuration request.",
            pending_ended_message: "Camera session ended before the configuration submission was confirmed. The last acknowledged configuration is retained.",
        };
        correlate_configuration_snapshot(&mut self.session, observation);
    }

    pub(super) fn sync_without_camera_configuration(&mut self, snapshot: &Snapshot) {
        if self.session.generation().is_none() {
            self.clear();
            return;
        }
        let interrupted = self.session.interrupt(
            snapshot.configuration_error.clone().unwrap_or_else(|| {
                "Camera disconnected before the configuration submission was confirmed. The last acknowledged configuration is retained.".into()
            }),
            "Camera session ended while a submitted configuration remained unverified. The last acknowledged configuration is retained.".into(),
        );
        if !interrupted && let Some(error) = snapshot.configuration_error.as_ref() {
            self.session.set_error(error.clone());
        }
    }

    pub(super) fn may_submit_after_result(&self, snapshot: &Snapshot) -> bool {
        self.submitted_result_matches(snapshot, sensor_submission_returned)
    }

    pub(super) fn requested_live_configuration(
        &self,
        snapshot: &Snapshot,
    ) -> Option<DeviceSensorConfiguration> {
        let current = &snapshot.configuration_state.as_ref()?.requested;
        let mut requested = self.session.draft().cloned()?;
        set_open_time_fields(&mut requested, current);
        Some(requested)
    }

    pub(super) fn requested_reopen_configuration(
        &self,
        snapshot: &Snapshot,
    ) -> Option<DeviceSensorConfiguration> {
        let current = &snapshot.configuration_state.as_ref()?.requested;
        let mut requested = current.clone();
        set_open_time_fields(&mut requested, self.session.draft()?);
        Some(requested)
    }

    pub(super) fn may_apply_live(&self, snapshot: &Snapshot) -> bool {
        if !writes_allowed(snapshot)
            || snapshot.pending_camera_reopen
            || self.pending_for_ui(snapshot).is_some()
            || !self.may_submit_after_result(snapshot)
        {
            return false;
        }
        let Some(state) = snapshot.configuration_state.as_ref() else {
            return false;
        };
        self.generation() == Some(state.session_generation)
            && self.dirty()
            && self
                .requested_live_configuration(snapshot)
                .is_some_and(|requested| requested != state.requested)
    }

    pub(super) fn may_apply_reopen(&self, snapshot: &Snapshot) -> bool {
        if !writes_allowed(snapshot)
            || snapshot.pending_camera_reopen
            || self.pending_for_ui(snapshot).is_some()
            || !self.may_submit_after_result(snapshot)
        {
            return false;
        }
        let (Some(state), Some(capabilities)) = (
            snapshot.configuration_state.as_ref(),
            snapshot.device_capabilities.as_ref(),
        ) else {
            return false;
        };
        if self.generation() != Some(state.session_generation)
            || !native_reopen_profile_available(capabilities)
        {
            return false;
        }
        let Some(live_requested) = self.requested_live_configuration(snapshot) else {
            return false;
        };
        if live_requested != state.requested {
            return false;
        }
        let Some(requested) = self.requested_reopen_configuration(snapshot) else {
            return false;
        };
        configuration::validate_reopen_sensor_configuration(
            &state.requested,
            &requested,
            capabilities,
        )
        .is_ok()
    }

    pub(super) fn preset_checkpoint_available(
        &self,
        snapshot: &Snapshot,
    ) -> Result<(), CameraControlError> {
        if !writes_allowed(snapshot) {
            return Err(CameraControlError::PresetWritesUnavailable);
        }
        if snapshot.pending_camera_reopen
            || self.pending_for_ui(snapshot).is_some()
            || !self.may_submit_after_result(snapshot)
        {
            return Err(CameraControlError::PresetOperationPending);
        }
        snapshot
            .configuration_state
            .as_ref()
            .filter(|state| self.generation() == Some(state.session_generation))
            .ok_or(CameraControlError::CurrentConfigurationUnavailable)?;
        self.session
            .draft()
            .ok_or(CameraControlError::CameraDraftUnavailable)?;
        Ok(())
    }

    pub(super) fn preset_checkpoint(
        &self,
        snapshot: &Snapshot,
    ) -> Result<PresetDraftCheckpoint, CameraControlError> {
        self.preset_checkpoint_available(snapshot)?;
        let state = snapshot
            .configuration_state
            .as_ref()
            .filter(|state| self.generation() == Some(state.session_generation))
            .ok_or(CameraControlError::CurrentConfigurationUnavailable)?;
        Ok(PresetDraftCheckpoint {
            session_generation: state.session_generation,
            request_id: state.request_id,
            draft: self
                .session
                .draft()
                .cloned()
                .ok_or(CameraControlError::CameraDraftUnavailable)?,
        })
    }

    pub(super) fn stage_preset(
        &mut self,
        preset: &SensorPreset,
        checkpoint: &PresetDraftCheckpoint,
        snapshot: &Snapshot,
        expert_raw_thresholds: bool,
    ) -> Result<(), CameraControlError> {
        let current = self.preset_checkpoint(snapshot)?;
        if current.session_generation != checkpoint.session_generation
            || current.request_id != checkpoint.request_id
            || current.draft != checkpoint.draft
        {
            return Err(CameraControlError::PresetSessionChanged);
        }
        let capabilities = snapshot
            .device_capabilities
            .as_ref()
            .ok_or(CameraControlError::CameraDescriptorsUnavailable)?;
        let driver = PresetDriver::from_capabilities(capabilities)
            .map_err(|source| CameraControlError::PresetDriverRejected { source })?;
        if preset.driver() != &driver {
            return Err(CameraControlError::PresetDriverIdentityMismatch);
        }
        let candidate = preset.configuration();
        let baseline = &snapshot
            .configuration_state
            .as_ref()
            .ok_or(CameraControlError::CameraConfigurationUnavailable)?
            .requested;
        for field in BiasField::ALL {
            if field.value(&candidate.biases) == field.value(&baseline.biases) {
                continue;
            }
            if !field.writability().is_writable() {
                return Err(CameraControlError::PresetReadOnlyBias { field });
            }
            let value = field.value(&candidate.biases);
            if let Some(bounds) = bias_bounds(capabilities, field) {
                if !bounds.contains(value) {
                    return Err(CameraControlError::PresetBiasOutOfRange {
                        field,
                        minimum: bounds.minimum(),
                        maximum: bounds.maximum(),
                    });
                }
            } else if !(expert_raw_thresholds
                && raw_threshold_descriptor(capabilities, field).is_some())
            {
                return Err(CameraControlError::PresetUndocumentedBias { field });
            }
        }
        for mask in MaskKind::ALL {
            let id = AttributeKind::Mask(mask).attribute_id();
            let changed = match mask {
                MaskKind::X => candidate.x_mask != baseline.x_mask,
                MaskKind::Y => candidate.y_mask != baseline.y_mask,
                MaskKind::Pixel => candidate.pixel_mask != baseline.pixel_mask,
            };
            if changed
                && !capabilities
                    .attributes
                    .iter()
                    .any(|attribute| attribute.id == id && descriptor_live_writable(attribute))
            {
                return Err(CameraControlError::PresetUnavailableField {
                    field: attribute_label(id)?,
                });
            }
        }
        for (id, changed) in [
            (
                AttributeKind::MaskIntersectionOnly.attribute_id(),
                candidate.mask_intersection_only != baseline.mask_intersection_only,
            ),
            (
                AttributeKind::EnableOutput.attribute_id(),
                candidate.enable_output != baseline.enable_output,
            ),
        ] {
            if changed
                && !capabilities
                    .attributes
                    .iter()
                    .any(|attribute| attribute.id == id && descriptor_live_writable(attribute))
            {
                return Err(CameraControlError::PresetUnavailableField {
                    field: attribute_label(id)?,
                });
            }
        }
        let mut reopen = baseline.clone();
        set_open_time_fields(&mut reopen, candidate);
        configuration::validate_reopen_sensor_configuration(baseline, &reopen, capabilities)
            .map_err(|source| CameraControlError::Configuration { source })?;
        SensorPreset::from_draft(
            preset.name().to_owned(),
            preset.driver().clone(),
            candidate.clone(),
        )
        .map_err(|source| CameraControlError::PresetDriverRejected { source })?;
        self.session.set_draft(candidate.clone());
        self.session.set_notice(None);
        Ok(())
    }

    pub(super) fn set_bias(
        &mut self,
        field: BiasField,
        value: i16,
        capabilities: &Evk4DeviceCapabilities,
    ) -> Result<(), CameraControlError> {
        match field.writability() {
            BiasWritability::Writable => {}
            BiasWritability::Unqualified => {
                return Err(CameraControlError::BiasUnqualified { field });
            }
            BiasWritability::SharedReference => {
                return Err(CameraControlError::BiasSharedReference { field });
            }
        }
        if !BiasBounds::unsigned_byte().contains(value) {
            return Err(CameraControlError::RawBiasRegisterOutOfBounds);
        }
        let bounds =
            bias_bounds(capabilities, field).ok_or(CameraControlError::BiasBoundsUnavailable)?;
        if !bounds.contains(value) {
            return Err(CameraControlError::BiasValueOutOfRange {
                minimum: bounds.minimum(),
                maximum: bounds.maximum(),
            });
        }
        let mut candidate = self
            .session
            .draft()
            .cloned()
            .ok_or(CameraControlError::CameraConfigurationNotAvailable)?;
        field.set(&mut candidate.biases, value);
        configuration::validate_sensor_configuration(&candidate, None)
            .map_err(|source| CameraControlError::Configuration { source })?;
        self.session.set_draft(candidate);
        self.session.set_notice(None);
        Ok(())
    }

    pub(super) fn set_expert_raw_threshold(
        &mut self,
        snapshot: &Snapshot,
        field: BiasField,
        value: i16,
    ) -> Result<(), CameraControlError> {
        if field.bounds_policy() != BiasBoundsPolicy::NativeThresholdRepresentation {
            return Err(CameraControlError::ExpertRawThresholdFieldOnly);
        }
        if !BiasBounds::unsigned_byte().contains(value) {
            return Err(CameraControlError::RawThresholdRegisterOutOfRange);
        }
        if !snapshot
            .configuration_state
            .as_ref()
            .is_some_and(|state| self.generation() == Some(state.session_generation))
        {
            return Err(CameraControlError::ConfigurationGenerationStale);
        }
        if snapshot.pending_camera_reopen || self.pending_for_ui(snapshot).is_some() {
            return Err(CameraControlError::OutstandingConfigurationOperationEditing);
        }
        if !self.may_submit_after_result(snapshot) {
            return Err(CameraControlError::DriverCallReturnRequiredForEdit);
        }
        let descriptor_available = snapshot
            .device_capabilities
            .as_ref()
            .is_some_and(|capabilities| raw_threshold_descriptor(capabilities, field).is_some());
        if !descriptor_available {
            return Err(CameraControlError::RawThresholdDescriptorUnavailable);
        }
        self.update_when_writable(snapshot, |configuration| {
            field.set(&mut configuration.biases, value)
        })
    }

    pub(super) fn set_mask(
        &mut self,
        target: EditTarget,
        text: &str,
    ) -> Result<(), CameraControlError> {
        let mask = target.mask_kind().ok_or(CameraControlError::NotMaskField)?;
        let mut candidate = self
            .session
            .draft()
            .cloned()
            .ok_or(CameraControlError::CameraConfigurationNotAvailable)?;
        let words = parse_mask_words(text, mask_length(mask.edit_target()))?;
        match mask {
            MaskKind::X => candidate.x_mask = words,
            MaskKind::Y => candidate.y_mask = words,
            MaskKind::Pixel => candidate.pixel_mask = words,
        }
        configuration::validate_sensor_configuration(&candidate, None)
            .map_err(|source| CameraControlError::Configuration { source })?;
        self.session.set_draft(candidate);
        self.session.set_notice(None);
        Ok(())
    }

    pub(super) fn update(
        &mut self,
        update: impl FnOnce(&mut DeviceSensorConfiguration),
    ) -> Result<(), CameraControlError> {
        let mut candidate = self
            .session
            .draft()
            .cloned()
            .ok_or(CameraControlError::CameraConfigurationNotAvailable)?;
        update(&mut candidate);
        configuration::validate_sensor_configuration(&candidate, None)
            .map_err(|source| CameraControlError::Configuration { source })?;
        self.session.set_draft(candidate);
        self.session.set_notice(None);
        Ok(())
    }

    pub(super) fn update_when_writable(
        &mut self,
        snapshot: &Snapshot,
        update: impl FnOnce(&mut DeviceSensorConfiguration),
    ) -> Result<(), CameraControlError> {
        if !writes_allowed(snapshot) {
            return Err(CameraControlError::SensorWritesLocked);
        }
        self.update(update)
    }

    pub(super) fn revert(&mut self) -> Result<(), CameraControlError> {
        let acknowledged = self
            .applied()
            .cloned()
            .ok_or(CameraControlError::NoConfirmedConfigurationToRevert)?;
        self.session.set_draft(acknowledged);
        self.session.set_notice(None);
        Ok(())
    }

    pub(super) fn stage_driver_defaults(
        &mut self,
        snapshot: &Snapshot,
    ) -> Result<(), CameraControlError> {
        if !writes_allowed(snapshot) {
            return Err(CameraControlError::DriverDefaultsRequireIdleCamera);
        }
        if self.pending_for_ui(snapshot).is_some() {
            return Err(CameraControlError::OutstandingSubmissionBeforeDefaults);
        }
        let capabilities = snapshot
            .device_capabilities
            .as_ref()
            .ok_or(CameraControlError::CameraAttributeDescriptorsUnavailable)?;
        let mut candidate = self
            .session
            .draft()
            .cloned()
            .ok_or(CameraControlError::CameraConfigurationNotAvailable)?;
        let previous = candidate.clone();
        let defaults = default_configuration_from_descriptors(capabilities);
        for field in BiasField::ALL {
            if !has_driver_default(capabilities, field.id()) {
                continue;
            }
            let Some(bounds) = bias_bounds(capabilities, field) else {
                continue;
            };
            let value = field.value(&defaults.biases);
            if bounds.contains(value) {
                field.set(&mut candidate.biases, value);
            }
        }
        for id in [
            wire::AttributeId::XMask,
            wire::AttributeId::YMask,
            wire::AttributeId::PixelMask,
        ] {
            if !has_driver_default(capabilities, id) {
                continue;
            }
            match id {
                wire::AttributeId::XMask => candidate.x_mask.clone_from(&defaults.x_mask),
                wire::AttributeId::YMask => candidate.y_mask.clone_from(&defaults.y_mask),
                wire::AttributeId::PixelMask => {
                    candidate.pixel_mask.clone_from(&defaults.pixel_mask)
                }
                _ => continue,
            }
        }
        for id in [
            wire::AttributeId::MaskIntersectionOnly,
            wire::AttributeId::EnableExternalTrigger,
            wire::AttributeId::EnableOutput,
        ] {
            if !has_driver_default(capabilities, id) {
                continue;
            }
            match id {
                wire::AttributeId::MaskIntersectionOnly => {
                    candidate.mask_intersection_only = defaults.mask_intersection_only
                }
                wire::AttributeId::EnableExternalTrigger => {
                    candidate.enable_external_trigger = defaults.enable_external_trigger
                }
                wire::AttributeId::EnableOutput => candidate.enable_output = defaults.enable_output,
                _ => continue,
            }
        }
        if has_driver_default(capabilities, wire::AttributeId::Clock) {
            candidate.clock = defaults.clock;
        }
        if let Some(rate_descriptor) = capabilities
            .attributes
            .iter()
            .find(|attribute| attribute.id == wire::AttributeId::RateLimiter)
            .filter(|attribute| {
                !requires_reopen(attribute.id)
                    && descriptor_live_writable(attribute)
                    && matches!(
                        attribute.default_provenance,
                        wire::DefaultProvenance::DriverFactory
                            | wire::DefaultProvenance::DriverCompiledConfiguration
                    )
            })
        {
            if rate_descriptor.default_is_absent {
                candidate.rate_limiter = None;
            } else if rate_descriptor.default_value.is_some() {
                candidate.rate_limiter = defaults.rate_limiter;
            }
        }
        configuration::validate_sensor_configuration(&candidate, None)
            .map_err(|source| CameraControlError::Configuration { source })?;
        if candidate == previous {
            return Err(CameraControlError::NoSupportedDescriptorDefaults);
        }
        self.session.set_draft(candidate);
        self.session.set_notice(None);
        Ok(())
    }

    pub(super) fn prepare_live_apply(
        &self,
        snapshot: &Snapshot,
    ) -> Result<PreparedConfigurationAction, CameraControlError> {
        self.prepare_apply(snapshot, None)
    }

    pub(super) fn prepare_hot_pixel_mask_apply(
        &self,
        snapshot: &Snapshot,
        application: HotPixelMaskApplication,
    ) -> Result<PreparedConfigurationAction, CameraControlError> {
        self.prepare_apply(snapshot, Some(application))
    }

    fn prepare_apply(
        &self,
        snapshot: &Snapshot,
        calibration: Option<HotPixelMaskApplication>,
    ) -> Result<PreparedConfigurationAction, CameraControlError> {
        if !writes_allowed(snapshot) {
            return Err(CameraControlError::CameraSensorWritesUnavailable);
        }
        if self.submitted_request().is_some() && !self.may_submit_after_result(snapshot) {
            return Err(CameraControlError::DriverCallReturnRequiredBeforeSubmit);
        }
        if self.pending_for_ui(snapshot).is_some() {
            return Err(CameraControlError::WaitingForOutstandingConfigurationSubmission);
        }
        if snapshot.pending_camera_reopen {
            return Err(CameraControlError::OutstandingConfigurationOperationBeforeApply);
        }
        if !self.dirty() {
            return Err(CameraControlError::NoCameraControlChangesToApply);
        }
        let mut state = snapshot
            .configuration_state
            .clone()
            .ok_or(CameraControlError::CameraConfigurationNotAvailable)?;
        if self.generation() != Some(state.session_generation) {
            return Err(CameraControlError::ConfigurationGenerationChanged);
        }
        let requested = self
            .requested_live_configuration(snapshot)
            .ok_or(CameraControlError::CameraConfigurationNotAvailable)?;
        let mut retry_baseline = if state.request_id > state.acknowledged_request_id
            && matches!(
                state.apply_status,
                wire::ApplyStatus::Failed | wire::ApplyStatus::Rejected
            ) {
            snapshot.acknowledged_configuration.clone()
        } else {
            None
        };
        if let Some(baseline) = retry_baseline.as_mut() {
            set_open_time_fields(baseline, &state.requested);
        }
        let comparison = match retry_baseline.as_ref() {
            Some(baseline) => baseline,
            None => &state.requested,
        };
        if requested == *comparison {
            return Err(CameraControlError::OpenTimeChangesRequireReconnect);
        }
        state.requested = requested;
        configuration::validate_configuration_state(
            &state,
            Some(state.session_generation),
            None,
            None,
        )
        .map_err(|source| CameraControlError::Configuration { source })?;
        let expected = ConfigurationRequest::new(
            state.session_generation,
            state.request_id.saturating_add(1).max(1),
        );
        let request = PreparedConfigurationRequest {
            requested: state.requested.clone(),
            state,
            expected,
        };
        Ok(match calibration {
            Some(application) => PreparedConfigurationAction::HotPixelMask {
                request,
                application,
            },
            None => PreparedConfigurationAction::Sensor(request),
        })
    }

    pub(super) fn prepare_reopen(
        &self,
        snapshot: &Snapshot,
    ) -> Result<PreparedConfigurationAction, CameraControlError> {
        if !writes_allowed(snapshot) {
            return Err(CameraControlError::CameraReopenUnavailable);
        }
        if snapshot.pending_camera_reopen || self.pending_for_ui(snapshot).is_some() {
            return Err(CameraControlError::OutstandingConfigurationOperationBeforeReconnect);
        }
        if self.submitted_request().is_some() && !self.may_submit_after_result(snapshot) {
            return Err(CameraControlError::DriverCallReturnRequiredBeforeReconnect);
        }
        let mut state = snapshot
            .configuration_state
            .clone()
            .ok_or(CameraControlError::CameraConfigurationNotAvailable)?;
        if self.generation() != Some(state.session_generation) {
            return Err(CameraControlError::ConfigurationGenerationStale);
        }
        let live_requested = self
            .requested_live_configuration(snapshot)
            .ok_or(CameraControlError::CameraConfigurationNotAvailable)?;
        if live_requested != state.requested {
            return Err(CameraControlError::ApplyLiveSensorChangesFirst);
        }
        let capabilities = snapshot
            .device_capabilities
            .as_ref()
            .filter(|capabilities| native_reopen_profile_available(capabilities))
            .ok_or(CameraControlError::NativeReopenDescriptorsUnavailable)?;
        let requested = self
            .requested_reopen_configuration(snapshot)
            .ok_or(CameraControlError::CameraConfigurationNotAvailableForReconnect)?;
        configuration::validate_reopen_sensor_configuration(
            &state.requested,
            &requested,
            capabilities,
        )
        .map_err(|source| CameraControlError::Configuration { source })?;
        state.requested = requested;
        configuration::validate_configuration_state(
            &state,
            Some(state.session_generation),
            None,
            None,
        )
        .map_err(|source| CameraControlError::Configuration { source })?;
        let expected = ConfigurationRequest::new(
            state.session_generation,
            state.request_id.saturating_add(1).max(1),
        );
        let request = PreparedConfigurationRequest {
            requested: state.requested.clone(),
            state,
            expected,
        };
        Ok(PreparedConfigurationAction::Reopen(request))
    }
}

pub(super) fn sensor_submission_returned(state: &configuration::ConfigurationState) -> bool {
    state.apply_status == wire::ApplyStatus::DriverCallReturned
        || (state.apply_status == wire::ApplyStatus::AppliedUnverified
            && state.acknowledged_request_id == state.request_id
            && state.applied.as_ref() != Some(&state.requested))
}

impl DisplayControlsController {
    pub(super) fn sync(&mut self, snapshot: &Snapshot) {
        let Some(state) = snapshot.configuration_state.as_ref() else {
            let interrupted = self.session.interrupt(
                snapshot.configuration_error.clone().unwrap_or_else(|| {
                    "Capture session ended before the display request status was confirmed.".into()
                }),
                "Capture session ended while a submitted display request remained unverified. The last acknowledged settings are retained.".into(),
            );
            if !interrupted && let Some(error) = snapshot.configuration_error.as_ref() {
                self.session.set_error(error.clone());
            }
            return;
        };
        let generation = state.session_generation;
        if self.generation() != Some(generation) {
            self.rebase(
                generation,
                state.visualization.clone(),
                Some(state.visualization.clone()),
            );
        }
        let observation = CorrelationSnapshot {
            kind: CorrelationKind::Display,
            identity: ConfigurationRequest::new(generation, state.request_id),
            requested: &state.visualization,
            pending_from_snapshot: snapshot
                .pending_configuration_request
                .map(ConfigurationRequest::from_snapshot),
            acknowledged: Some(&state.visualization),
            apply_status: state.apply_status,
            request_id: state.request_id,
            acknowledged_request_id: state.acknowledged_request_id,
            state_error: state.error.as_deref(),
            configuration_error: snapshot.configuration_error.as_deref(),
            submission_returned: state.apply_status == wire::ApplyStatus::DriverCallReturned,
            accepted_terminal: matches!(
                state.apply_status,
                wire::ApplyStatus::AppliedUnverified
                    | wire::ApplyStatus::VerifiedReadback
                    | wire::ApplyStatus::NotRequested
            ),
            session_active: snapshot.phase == Phase::Running && snapshot.source.is_some(),
            superseded_message: "A newer display request replaced this one. Waiting for it to finish.",
            rejected_message: "The camera rejected the display request.",
            pending_ended_message: "Capture session ended before the display request status was confirmed. The last acknowledged settings are retained.",
        };
        correlate_configuration_snapshot(&mut self.session, observation);
    }

    pub(super) fn may_submit_after_result(&self, snapshot: &Snapshot) -> bool {
        self.submitted_result_matches(snapshot, |state| {
            state.apply_status == wire::ApplyStatus::DriverCallReturned
        })
    }

    pub(super) fn stage(&mut self, update: impl FnOnce(&mut configuration::VisualizationSettings)) {
        if let Some(mut draft) = self.session.draft().cloned() {
            update(&mut draft);
            self.session.set_draft(draft);
            self.session.set_notice(None);
        }
    }

    pub(super) fn prepare_apply(
        &self,
        snapshot: &Snapshot,
    ) -> Result<PreparedDisplayRequest, CameraControlError> {
        if snapshot.phase != Phase::Running || snapshot.source.is_none() {
            return Err(CameraControlError::DisplayRequiresActiveSource);
        }
        if self.submitted_request().is_some() && !self.may_submit_after_result(snapshot) {
            return Err(CameraControlError::DisplayDriverCallReturnRequired);
        }
        if self.pending_for_ui(snapshot).is_some() {
            return Err(CameraControlError::DisplaySubmissionPending);
        }
        if !self.dirty() {
            return Err(CameraControlError::NoDisplayChangesToApply);
        }
        let mut state = snapshot
            .configuration_state
            .clone()
            .ok_or(CameraControlError::DisplayConfigurationUnavailable)?;
        state.visualization = self
            .session
            .draft()
            .cloned()
            .ok_or(CameraControlError::DisplaySettingsUnavailable)?;
        let expected = ConfigurationRequest::new(
            state.session_generation,
            state.request_id.saturating_add(1).max(1),
        );
        Ok(PreparedDisplayRequest {
            requested: state.visualization.clone(),
            state,
            expected,
        })
    }

    pub(super) fn revert(&mut self) -> Result<(), CameraControlError> {
        let acknowledged = self
            .applied()
            .cloned()
            .ok_or(CameraControlError::NoConfirmedDisplaySettingsToRevert)?;
        self.session.set_draft(acknowledged);
        self.session.set_notice(None);
        Ok(())
    }
}

pub(super) fn writes_allowed(snapshot: &Snapshot) -> bool {
    if snapshot.hot_pixel.is_running() {
        return false;
    }
    source_write_policy(
        snapshot.source,
        &snapshot.phase,
        snapshot.camera_ready,
        recording_phase_for_writes(snapshot),
    )
}

pub(super) fn recording_phase_for_writes(snapshot: &Snapshot) -> Option<wire::RecordingPhase> {
    snapshot
        .diagnostics
        .as_ref()
        .and_then(|diagnostics| diagnostics.recording.phase)
}

pub(super) fn source_write_policy(
    source: Option<crate::capture_protocol::Source>,
    phase: &Phase,
    camera_ready: bool,
    recording: Option<wire::RecordingPhase>,
) -> bool {
    source == Some(crate::capture_protocol::Source::Camera)
        && camera_ready
        && *phase == Phase::Running
        && recording == Some(wire::RecordingPhase::Idle)
}

pub(super) fn bias_bounds(
    capabilities: &Evk4DeviceCapabilities,
    field: BiasField,
) -> Option<BiasBounds> {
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

pub(super) fn raw_threshold_descriptor(
    capabilities: &Evk4DeviceCapabilities,
    field: BiasField,
) -> Option<&AttributeCapabilityDescriptor> {
    if field.bounds_policy() != BiasBoundsPolicy::NativeThresholdRepresentation {
        return None;
    }
    if capabilities.model != wire::DeviceModel::PropheseeEvk4
        || !NATIVE_DRIVER_PROFILE.matches(&capabilities.driver_name, &capabilities.driver_version)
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
        Ok(BiasDescriptorBounds::NativeThresholdWireRepresentation(_)) => Some(descriptor),
        Ok(BiasDescriptorBounds::Reported(_) | BiasDescriptorBounds::Unknown) | Err(_) => None,
    }
}

pub(super) fn parse_raw_threshold_code(text: &str) -> Result<i16, CameraControlError> {
    let value = text
        .trim()
        .parse::<i16>()
        .map_err(|source| CameraControlError::RawThresholdParse { source })?;
    if !BiasBounds::unsigned_byte().contains(value) {
        return Err(CameraControlError::RawThresholdRegisterOutOfRange);
    }
    Ok(value)
}

pub(super) fn descriptor_live_writable(descriptor: &AttributeCapabilityDescriptor) -> bool {
    descriptor.writable && descriptor.change_mode == wire::ChangeMode::LiveUpdate
}

pub(super) fn descriptor_control_status(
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

pub(super) fn bias_control_status(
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

pub(super) fn requires_reopen(id: wire::AttributeId) -> bool {
    matches!(
        id,
        wire::AttributeId::RateLimiter
            | wire::AttributeId::EnableExternalTrigger
            | wire::AttributeId::Clock
    )
}

pub(super) fn set_open_time_fields(
    target: &mut DeviceSensorConfiguration,
    source: &DeviceSensorConfiguration,
) {
    target.enable_external_trigger = source.enable_external_trigger;
    target.clock = source.clock;
    target.rate_limiter = source.rate_limiter.clone();
}

pub(super) fn native_reopen_descriptor(
    capabilities: &Evk4DeviceCapabilities,
    id: wire::AttributeId,
) -> Option<&AttributeCapabilityDescriptor> {
    if capabilities.model != wire::DeviceModel::PropheseeEvk4
        || !NATIVE_DRIVER_PROFILE.matches(&capabilities.driver_name, &capabilities.driver_version)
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

pub(super) fn native_reopen_profile_available(capabilities: &Evk4DeviceCapabilities) -> bool {
    [
        wire::AttributeId::EnableExternalTrigger,
        wire::AttributeId::Clock,
        wire::AttributeId::RateLimiter,
    ]
    .into_iter()
    .all(|id| native_reopen_descriptor(capabilities, id).is_some())
}

pub(super) fn has_driver_default(
    capabilities: &Evk4DeviceCapabilities,
    id: wire::AttributeId,
) -> bool {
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

pub(super) fn format_bias_draft(value: Option<i16>) -> String {
    match value {
        Some(value) if BiasBounds::unsigned_byte().contains(value) => {
            format!("{value} (raw 0x{value:02X})")
        }
        Some(value) => format!("{value} (not representable by the unsigned 8-bit driver field)"),
        None => "Unavailable".into(),
    }
}

pub(super) fn parse_mask_words(
    text: &str,
    expected_length: usize,
) -> Result<Vec<u64>, CameraControlError> {
    if text.len() > 512 {
        return Err(CameraControlError::MaskEditorTooLong);
    }
    let words = text
        .split(',')
        .map(|part| {
            part.trim()
                .parse::<u64>()
                .map_err(|source| CameraControlError::MaskWordParse { source })
        })
        .collect::<Result<Vec<_>, _>>()?;
    if words.len() != expected_length {
        return Err(CameraControlError::MaskWordCountMismatch {
            expected: expected_length,
            received: words.len(),
        });
    }
    Ok(words)
}

pub(super) fn default_configuration_from_descriptors(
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

pub(super) fn default_provenance_label(provenance: wire::DefaultProvenance) -> &'static str {
    match provenance {
        wire::DefaultProvenance::DriverCompiledConfiguration => "driver compiled default",
        wire::DefaultProvenance::DriverFactory => "driver factory default",
        wire::DefaultProvenance::HostTransport => "host transport default",
        wire::DefaultProvenance::NoDefault => "no default",
        wire::DefaultProvenance::Unknown => "unknown",
    }
}

pub(super) fn format_descriptor_default(descriptor: &AttributeCapabilityDescriptor) -> String {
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

pub(super) fn transport_value(
    transport: &configuration::TransportOptions,
    id: wire::AttributeId,
) -> Option<String> {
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

impl EditTarget {
    pub(super) const fn mask_kind(self) -> Option<MaskKind> {
        match self {
            Self::XMask => Some(MaskKind::X),
            Self::YMask => Some(MaskKind::Y),
            Self::PixelMask => Some(MaskKind::Pixel),
            Self::Bias(_) | Self::RatePeriod | Self::RateMaximum => None,
        }
    }
}

pub(super) fn mask_length(target: EditTarget) -> usize {
    let mask = match target.mask_kind() {
        Some(MaskKind::X) => configuration::SensorMaskField::X,
        Some(MaskKind::Y) => configuration::SensorMaskField::Y,
        Some(MaskKind::Pixel) => configuration::SensorMaskField::Pixel,
        None => return 0,
    };
    configuration::EVK4_SENSOR_CONFIGURATION_PROFILE.mask_word_count(mask)
}

pub(super) fn mask_label(target: EditTarget) -> &'static str {
    match target.mask_kind() {
        Some(mask) => mask.label(),
        None => "Mask",
    }
}

pub(super) fn mask_words(
    configuration: &DeviceSensorConfiguration,
    target: EditTarget,
) -> Option<&Vec<u64>> {
    match target.mask_kind()? {
        MaskKind::X => Some(&configuration.x_mask),
        MaskKind::Y => Some(&configuration.y_mask),
        MaskKind::Pixel => Some(&configuration.pixel_mask),
    }
}

pub(super) fn join_mask_words(words: &[u64]) -> String {
    words
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) fn hot_pixel_idle(snapshot: &Snapshot) -> bool {
    source_write_policy(
        snapshot.source,
        &snapshot.phase,
        snapshot.camera_ready,
        recording_phase_for_writes(snapshot),
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ControlAvailability {
    Ready,
    Blocked(String),
}

impl ControlAvailability {
    pub(super) fn ready() -> Self {
        Self::Ready
    }

    pub(super) fn blocked(reason: impl Into<String>) -> Self {
        Self::Blocked(reason.into())
    }

    pub(super) fn is_ready(&self) -> bool {
        matches!(self, Self::Ready)
    }

    pub(super) fn reason(&self) -> Option<&str> {
        match self {
            Self::Ready => None,
            Self::Blocked(reason) => Some(reason),
        }
    }
}

pub(super) fn sensor_write_lock_reason(snapshot: &Snapshot) -> Option<String> {
    if writes_allowed(snapshot) {
        return None;
    }
    if snapshot.hot_pixel.is_running() {
        return Some(
            "A hot-pixel baseline is measuring. Wait for its report before changing sensor settings."
                .into(),
        );
    }
    if snapshot.pending_camera_reopen {
        return Some("The camera is reconnecting. Wait for the new session.".into());
    }
    match snapshot.source {
        Some(crate::capture_protocol::Source::Replay) => {
            return Some("Sensor settings need a live camera, not a replay.".into());
        }
        Some(crate::capture_protocol::Source::Synthetic) => {
            return Some("Sensor settings need a live camera, not a synthetic preview.".into());
        }
        Some(crate::capture_protocol::Source::Camera) => {}
        None => return Some("Start a camera preview to change sensor settings.".into()),
    }
    if snapshot.phase == Phase::Error {
        return Some("The camera session failed. Start a new preview.".into());
    }
    if !snapshot.camera_ready || snapshot.phase == Phase::Starting {
        return Some("Waiting for the camera to finish connecting.".into());
    }
    if snapshot.phase != Phase::Running {
        return Some("Start a camera preview to change sensor settings.".into());
    }
    match recording_phase_for_writes(snapshot) {
        Some(wire::RecordingPhase::Starting) => Some("Wait for recording to stop.".into()),
        Some(wire::RecordingPhase::Recording) => {
            Some("Stop recording to change sensor settings.".into())
        }
        Some(wire::RecordingPhase::Flushing) => {
            Some("Wait for the recording to finish saving.".into())
        }
        Some(wire::RecordingPhase::Completed) => {
            Some("Start a new preview to change settings.".into())
        }
        Some(wire::RecordingPhase::Failed) => {
            Some("Start a new preview after the recording error.".into())
        }
        _ => Some("Wait for recording to be confirmed idle.".into()),
    }
}

pub(super) fn sensor_action_availability(
    snapshot: &Snapshot,
    controller: &DeviceControlsController,
) -> (ControlAvailability, ControlAvailability) {
    let lock_reason = sensor_write_lock_reason(snapshot);
    let pending = controller.pending_for_ui(snapshot).is_some();
    let awaiting_result =
        controller.submitted_request().is_some() && !controller.may_submit_after_result(snapshot);
    let apply = if controller.may_apply_live(snapshot) {
        ControlAvailability::ready()
    } else {
        let reason = if let Some(reason) = lock_reason.as_ref() {
            reason.clone()
        } else if snapshot.pending_camera_reopen {
            "The camera is reconnecting. Wait for the new session.".into()
        } else if pending {
            "Waiting for the camera to confirm the last change.".into()
        } else if awaiting_result {
            "A matching driver-call return is required before another submission.".into()
        } else if !controller.dirty() {
            "No draft changes to apply.".into()
        } else if controller.configuration().is_none() || snapshot.configuration_state.is_none() {
            "Camera configuration is unavailable.".into()
        } else if controller.generation()
            != snapshot
                .configuration_state
                .as_ref()
                .map(|state| state.session_generation)
        {
            "Wait for the current camera session.".into()
        } else if controller
            .requested_live_configuration(snapshot)
            .zip(snapshot.configuration_state.as_ref())
            .is_some_and(|(requested, state)| requested == state.requested)
        {
            "Only open-time settings changed. Use Reconnect Camera.".into()
        } else {
            "Live apply is unavailable for this draft.".into()
        };
        ControlAvailability::blocked(reason)
    };
    let revert_enabled = writes_allowed(snapshot)
        && controller.dirty()
        && controller.applied().is_some()
        && !pending;
    let revert = if revert_enabled {
        ControlAvailability::ready()
    } else {
        let reason = if let Some(reason) = lock_reason.as_ref() {
            reason.clone()
        } else if pending {
            "Waiting for the camera to confirm the last change.".into()
        } else if snapshot.pending_camera_reopen {
            "The camera is reconnecting. Wait for the new session.".into()
        } else if controller.applied().is_none() {
            "No confirmed settings to restore.".into()
        } else if !controller.dirty() {
            "The draft already matches the last confirmed settings.".into()
        } else {
            "Revert is unavailable for this draft.".into()
        };
        ControlAvailability::blocked(reason)
    };
    (apply, revert)
}

pub(super) fn reconnect_availability(
    snapshot: &Snapshot,
    controller: &DeviceControlsController,
) -> ControlAvailability {
    if controller.may_apply_reopen(snapshot) {
        return ControlAvailability::ready();
    }
    let pending = controller.pending_for_ui(snapshot).is_some();
    let reason = if let Some(reason) = sensor_write_lock_reason(snapshot) {
        reason
    } else if snapshot.pending_camera_reopen {
        "The camera is already reconnecting.".into()
    } else if pending {
        "Waiting for the camera to confirm the last change.".into()
    } else if controller.submitted_request().is_some()
        && !controller.may_submit_after_result(snapshot)
    {
        "A matching driver-call return is required before another request.".into()
    } else if !snapshot
        .device_capabilities
        .as_ref()
        .is_some_and(native_reopen_profile_available)
    {
        format!(
            "Reconnect requires the native EVK4 driver {} descriptor set.",
            NATIVE_DRIVER_PROFILE.version
        )
    } else if controller.generation()
        != snapshot
            .configuration_state
            .as_ref()
            .map(|state| state.session_generation)
    {
        "Wait for the current camera session.".into()
    } else if controller
        .requested_live_configuration(snapshot)
        .zip(snapshot.configuration_state.as_ref())
        .is_some_and(|(requested, state)| requested != state.requested)
    {
        "Apply live sensor changes before reconnecting.".into()
    } else if controller
        .requested_reopen_configuration(snapshot)
        .zip(snapshot.configuration_state.as_ref())
        .is_some_and(|(requested, state)| requested == state.requested)
    {
        "Open-time settings already match the camera request.".into()
    } else {
        "Reconnect is unavailable for this configuration.".into()
    };
    ControlAvailability::blocked(reason)
}

pub(super) fn controls_scope_copy() -> &'static str {
    "Sensor, display and hot-pixel controls."
}

pub(super) fn sensor_footer_state(
    snapshot: &Snapshot,
    controller: &DeviceControlsController,
) -> &'static str {
    if controller.pending_for_ui(snapshot).is_some() {
        "Waiting for camera confirmation."
    } else if controller.submitted_request().is_some() {
        "Submitted. Unverified."
    } else if controller.failed_request().is_some() {
        "Request failed. Draft retained."
    } else if controller.dirty() {
        "Draft changes. Not applied."
    } else if snapshot.configuration_state.is_some() {
        "Acknowledged. Readback unverified."
    } else {
        "No camera configuration."
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attribute_and_mask_field_identities_cover_every_wire_attribute() {
        let attributes = [
            (
                wire::AttributeId::BiasPr,
                AttributeKind::Bias(BiasField::Pr),
                "pr",
            ),
            (
                wire::AttributeId::BiasFo,
                AttributeKind::Bias(BiasField::Fo),
                "fo",
            ),
            (
                wire::AttributeId::BiasHpf,
                AttributeKind::Bias(BiasField::Hpf),
                "hpf",
            ),
            (
                wire::AttributeId::BiasDiffOn,
                AttributeKind::Bias(BiasField::DiffOn),
                "ON threshold bias (diff_on)",
            ),
            (
                wire::AttributeId::BiasDiff,
                AttributeKind::Bias(BiasField::Diff),
                "diff",
            ),
            (
                wire::AttributeId::BiasDiffOff,
                AttributeKind::Bias(BiasField::DiffOff),
                "OFF threshold bias (diff_off)",
            ),
            (
                wire::AttributeId::BiasInv,
                AttributeKind::Bias(BiasField::Inv),
                "inv",
            ),
            (
                wire::AttributeId::BiasRefr,
                AttributeKind::Bias(BiasField::Refr),
                "refr",
            ),
            (
                wire::AttributeId::BiasReqpuy,
                AttributeKind::Bias(BiasField::Reqpuy),
                "reqpuy",
            ),
            (
                wire::AttributeId::BiasReqpux,
                AttributeKind::Bias(BiasField::Reqpux),
                "reqpux",
            ),
            (
                wire::AttributeId::BiasSendreqpdy,
                AttributeKind::Bias(BiasField::Sendreqpdy),
                "sendreqpdy",
            ),
            (
                wire::AttributeId::BiasUnknown1,
                AttributeKind::Bias(BiasField::Unknown1),
                "unknown_1",
            ),
            (
                wire::AttributeId::BiasUnknown2,
                AttributeKind::Bias(BiasField::Unknown2),
                "unknown_2",
            ),
            (
                wire::AttributeId::XMask,
                AttributeKind::Mask(MaskKind::X),
                "X mask",
            ),
            (
                wire::AttributeId::YMask,
                AttributeKind::Mask(MaskKind::Y),
                "Y mask",
            ),
            (
                wire::AttributeId::PixelMask,
                AttributeKind::Mask(MaskKind::Pixel),
                "Pixel mask",
            ),
            (
                wire::AttributeId::MaskIntersectionOnly,
                AttributeKind::MaskIntersectionOnly,
                "mask intersection only",
            ),
            (
                wire::AttributeId::EnableExternalTrigger,
                AttributeKind::EnableExternalTrigger,
                "external trigger",
            ),
            (wire::AttributeId::Clock, AttributeKind::Clock, "clock"),
            (
                wire::AttributeId::RateLimiter,
                AttributeKind::RateLimiter,
                "rate limiter",
            ),
            (
                wire::AttributeId::EnableOutput,
                AttributeKind::EnableOutput,
                "event output",
            ),
            (
                wire::AttributeId::RingBufferLength,
                AttributeKind::RingBufferLength,
                "ring buffer length",
            ),
            (
                wire::AttributeId::RingLength,
                AttributeKind::RingLength,
                "ring length",
            ),
            (
                wire::AttributeId::ParallelSubmissions,
                AttributeKind::ParallelSubmissions,
                "parallel submissions",
            ),
            (
                wire::AttributeId::IteratorTimeout,
                AttributeKind::IteratorTimeout,
                "iterator timeout",
            ),
            (
                wire::AttributeId::RawPackets,
                AttributeKind::RawPackets,
                "raw packets",
            ),
            (
                wire::AttributeId::SerialSelector,
                AttributeKind::SerialSelector,
                "serial selector",
            ),
            (
                wire::AttributeId::AddressSelector,
                AttributeKind::AddressSelector,
                "address selector",
            ),
            (
                wire::AttributeId::IteratorMaximumRawPackets,
                AttributeKind::IteratorMaximumRawPackets,
                "iterator maximum raw packets",
            ),
            (
                wire::AttributeId::DeviceSerial,
                AttributeKind::DeviceSerial,
                "device serial",
            ),
            (
                wire::AttributeId::SensorWidth,
                AttributeKind::SensorWidth,
                "sensor width",
            ),
            (
                wire::AttributeId::SensorHeight,
                AttributeKind::SensorHeight,
                "sensor height",
            ),
            (
                wire::AttributeId::DeviceName,
                AttributeKind::DeviceName,
                "device name",
            ),
            (
                wire::AttributeId::Connection,
                AttributeKind::Connection,
                "connection",
            ),
            (
                wire::AttributeId::TemperatureCelsius,
                AttributeKind::TemperatureCelsius,
                "temperature",
            ),
            (
                wire::AttributeId::Illuminance,
                AttributeKind::Illuminance,
                "illuminance",
            ),
            (
                wire::AttributeId::Backlog,
                AttributeKind::Backlog,
                "backlog",
            ),
            (
                wire::AttributeId::Overflow,
                AttributeKind::Overflow,
                "overflow",
            ),
            (
                wire::AttributeId::SystemTime,
                AttributeKind::SystemTime,
                "system time",
            ),
            (
                wire::AttributeId::RawPacketsReceived,
                AttributeKind::RawPacketsReceived,
                "raw packets received",
            ),
            (
                wire::AttributeId::DroppedPackets,
                AttributeKind::DroppedPackets,
                "dropped packets",
            ),
            (
                wire::AttributeId::CurrentSensorTime,
                AttributeKind::CurrentSensorTime,
                "current sensor time",
            ),
            (
                wire::AttributeId::ClearBacklog,
                AttributeKind::ClearBacklog,
                "clear backlog",
            ),
        ];
        assert_eq!(attributes.len(), 43);
        for (id, kind, label) in attributes {
            assert_eq!(AttributeKind::from_id(id), Some(kind));
            assert_eq!(kind.attribute_id(), id);
            assert_eq!(kind.label(), label);
            assert_eq!(attribute_label(id), Ok(label));
        }
        assert_eq!(AttributeKind::from_id(wire::AttributeId::Unknown), None);
        assert_eq!(
            attribute_label(wire::AttributeId::Unknown),
            Err(CameraControlError::UnrecognizedAttribute {
                id: wire::AttributeId::Unknown
            })
        );
        assert_eq!(
            attribute_label(wire::AttributeId::Unknown)
                .expect_err("unknown attribute")
                .to_string(),
            "Attribute 0 is not a recognized camera field."
        );
        for id in wire::AttributeId::ENUM_VALUES {
            assert_eq!(
                AttributeKind::from_id(*id).is_some(),
                *id != wire::AttributeId::Unknown
            );
        }
        let masks = [
            (MaskKind::X, wire::AttributeId::XMask, "X mask"),
            (MaskKind::Y, wire::AttributeId::YMask, "Y mask"),
            (MaskKind::Pixel, wire::AttributeId::PixelMask, "Pixel mask"),
        ];
        assert_eq!(MaskKind::ALL.len(), masks.len());
        for (mask, id, label) in masks {
            assert_eq!(mask.attribute_id(), id);
            assert_eq!(MaskKind::from_attribute_id(id), Some(mask));
            assert_eq!(mask.edit_target().mask_kind(), Some(mask));
            assert_eq!(mask.label(), label);
            assert_eq!(attribute_label(id), Ok(label));
        }
        for field in BiasField::ALL {
            assert!(!field.label().is_empty());
            assert_eq!(BiasField::from_attribute_id(field.id()), Some(field));
            assert_eq!(
                AttributeKind::from_id(AttributeKind::Bias(field).attribute_id()),
                Some(AttributeKind::Bias(field))
            );
        }
    }

    #[test]
    fn preset_stage_reports_non_bias_fields_by_their_own_label() {
        let capabilities = configuration::evk4_device_capabilities("0.17.0", None)
            .expect("EVK4 capabilities fixture");
        for (id, expected) in [
            (wire::AttributeId::XMask, "X mask"),
            (wire::AttributeId::YMask, "Y mask"),
            (wire::AttributeId::PixelMask, "Pixel mask"),
            (
                wire::AttributeId::MaskIntersectionOnly,
                "mask intersection only",
            ),
            (wire::AttributeId::EnableOutput, "event output"),
        ] {
            assert_eq!(attribute_label(id), Ok(expected));
        }
        let mask = capabilities
            .attributes
            .iter()
            .find(|attribute| attribute.id == wire::AttributeId::MaskIntersectionOnly)
            .expect("mask intersection descriptor");
        assert!(descriptor_live_writable(mask));
    }

    #[test]
    fn typed_control_errors_preserve_parse_sources_and_display_copy() {
        let threshold_error = parse_raw_threshold_code("not-a-code")
            .expect_err("invalid raw threshold code");
        assert!(matches!(
            &threshold_error,
            CameraControlError::RawThresholdParse { .. }
        ));
        assert!(std::error::Error::source(&threshold_error).is_some());
        assert_eq!(
            threshold_error.to_string(),
            "Enter an unsigned 8-bit raw register code from 0 to 255."
        );
        let mask_error = parse_mask_words("bad", 20).expect_err("invalid mask word");
        assert!(matches!(
            &mask_error,
            CameraControlError::MaskWordParse { .. }
        ));
        assert!(std::error::Error::source(&mask_error).is_some());
        assert_eq!(
            mask_error.to_string(),
            "Enter comma-separated unsigned 64-bit mask words."
        );
    }

    #[test]
    fn preset_control_errors_preserve_the_preset_source() {
        let error = CameraControlError::PresetFileRejected {
            source: PresetError::InvalidName,
        };
        assert!(matches!(
            &error,
            CameraControlError::PresetFileRejected {
                source: PresetError::InvalidName
            }
        ));
        assert!(std::error::Error::source(&error).is_some());
        assert_eq!(error.to_string(), PresetError::InvalidName.to_string());
    }
}
