use capture_protocol_core::configuration::{BiasField, ConfigurationError};
use native_stream_types::{HotPixelDetectionProfileError, PixelMaskProfileError};

use super::hot_pixel::{HotPixelApplyBlocker, HotPixelStartBlocker};
use super::observation::WriteLockReason;
use super::presets::PresetError;

#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum HotPixelProfileBlocker {
    #[error("camera descriptors with a hot-pixel profile are unavailable. Geometry cannot be inferred")]
    CapabilitiesUnavailable,
    #[error("the camera did not report a hot-pixel mask profile. Legacy descriptors cannot be used to infer a sensor.")]
    Legacy,
    #[error("this camera reports that pixel masks are unsupported ({width} × {height} geometry reported)")]
    Unsupported {
        width: u32,
        height: u32,
    },
    #[error("hot-pixel mask profile is invalid: {source}")]
    InvalidMaskProfile {
        #[source]
        source: PixelMaskProfileError,
    },
    #[error("hot-pixel detection profile is invalid: {source}")]
    InvalidDetectionProfile {
        #[source]
        source: HotPixelDetectionProfileError,
    },
    #[error("the report geometry {report_width} × {report_height} does not match its mask profile {profile_width} × {profile_height}")]
    GeometryMismatch {
        report_width: u32,
        report_height: u32,
        profile_width: u32,
        profile_height: u32,
    },
    #[error("the report carries {report_words} mask words. The active profile requires {profile_words}")]
    WordCountMismatch {
        report_words: usize,
        profile_words: usize,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum DeviceControlsError {
    #[error("{source}")]
    Configuration {
        #[source]
        source: ConfigurationError,
    },
    #[error("{source}")]
    Preset {
        #[from]
        source: PresetError,
    },
    #[error("Enter an integer bias value.")]
    InvalidBiasValue {
        field: BiasField,
        #[source]
        source: std::num::ParseIntError,
    },
    #[error("Enter an unsigned 8-bit raw register code from 0 to 255.")]
    RawThresholdParse {
        #[source]
        source: std::num::ParseIntError,
    },
    #[error("Enter a 1–200 microsecond reference period.")]
    InvalidReferencePeriodText {
        #[source]
        source: std::num::ParseIntError,
    },
    #[error("Enter an ERC event limit from 0 to 4,194,303.")]
    InvalidEventRateLimit {
        #[source]
        source: std::num::ParseIntError,
    },
    #[error("Enter comma-separated unsigned 64-bit mask words.")]
    MaskWordParse {
        #[source]
        source: std::num::ParseIntError,
    },
    #[error("Mask requires exactly {expected} words. Received {received}.")]
    MaskWordCountMismatch {
        expected: usize,
        received: usize,
    },
    #[error("Mask editor is limited to 512 bytes.")]
    MaskEditorTooLong,
    #[error("Not a mask field.")]
    NotMaskField,
    #[error("The camera attribute is not recognized.")]
    UnrecognizedAttribute {
        id: capture_protocol_core::wire::AttributeId,
    },
    #[error("Camera descriptors are unavailable.")]
    CameraDescriptorsUnavailable,
    #[error("Device descriptors are unavailable.")]
    DeviceDescriptorsUnavailable,
    #[error("Camera configuration is unavailable.")]
    CameraConfigurationUnavailable,
    #[error("Camera configuration is not available.")]
    CameraConfigurationNotAvailable,
    #[error("Camera draft is unavailable.")]
    CameraDraftUnavailable,
    #[error("{field} is omitted until its applicability to the detected sensor is verified.")]
    BiasUnqualified {
        field: BiasField,
    },
    #[error("{field} is a shared threshold reference and stays read-only in this control surface.")]
    BiasSharedReference {
        field: BiasField,
    },
    #[error("Raw driver bias registers are unsigned 8-bit values. Enter 0–255.")]
    RawBiasRegisterOutOfBounds,
    #[error("This bias is read-only until matching native-driver documentation supplies safe bounds.")]
    BiasBoundsUnavailable {
        field: BiasField,
    },
    #[error("Value must be within the reported range {minimum}–{maximum} (received {actual}).")]
    BiasValueOutOfRange {
        field: BiasField,
        minimum: i16,
        maximum: i16,
        actual: i16,
    },
    #[error("This attribute is not live-writable for the current camera.")]
    NotLiveWritable {
        attribute: capture_protocol_core::wire::AttributeId,
    },
    #[error("There is no active draft editor.")]
    NoActiveEditor,
    #[error("Enter a preset file path first.")]
    PresetPathEmpty,
    #[error("Expert raw entry is limited to the ON and OFF threshold registers.")]
    ExpertRawThresholdFieldOnly,
    #[error("Enable Expert Raw Entry before editing raw threshold codes.")]
    ExpertRawEntryRequired,
    #[error("The native driver has not published a separate raw-register representation bound for this threshold.")]
    RawThresholdDescriptorUnavailable {
        field: BiasField,
    },
    #[error("Enter an unsigned 8-bit raw register code from 0 to 255.")]
    RawThresholdRegisterOutOfRange,
    #[error("Camera configuration generation is stale. Wait for the fresh session state.")]
    ConfigurationGenerationStale {
        controller_generation: Option<u64>,
        observed_generation: Option<u64>,
    },
    #[error("Camera configuration generation changed. Wait for the fresh session state.")]
    ConfigurationGenerationChanged {
        controller_generation: u64,
        observed_generation: u64,
    },
    #[error("There is no outstanding configuration request.")]
    NoActiveConfigurationRequest,
    #[error("Configuration response for request {received_request_id} does not match active request {active_request_id}.")]
    StaleConfigurationRequest {
        active_request_id: u64,
        received_request_id: u64,
    },
    #[error("Wait for the outstanding camera configuration operation before editing.")]
    OutstandingConfigurationOperationEditing,
    #[error("Wait for the outstanding camera configuration operation before another apply.")]
    OutstandingConfigurationOperationBeforeApply,
    #[error("Wait for the outstanding camera configuration operation before reconnecting.")]
    OutstandingConfigurationOperationBeforeReconnect,
    #[error("Wait for the outstanding submission status before staging defaults.")]
    OutstandingSubmissionBeforeDefaults,
    #[error("A matching camera driver-call return is required before editing another request.")]
    DriverCallReturnRequiredForEdit,
    #[error("A matching camera driver-call return is required before submitting another request.")]
    DriverCallReturnRequiredBeforeSubmit,
    #[error("A matching camera driver-call return is required before another request.")]
    DriverCallReturnRequiredBeforeReconnect,
    #[error("Waiting for the outstanding configuration submission before another apply.")]
    WaitingForOutstandingConfigurationSubmission,
    #[error("There are no camera-control changes to apply.")]
    NoCameraControlChangesToApply,
    #[error("Open-time changes require Reconnect Camera. There are no live sensor changes to apply.")]
    OpenTimeChangesRequireReconnect,
    #[error("Sensor writes are locked: {reason}")]
    SensorWritesLocked {
        reason: WriteLockReason,
    },
    #[error("Camera sensor writes are unavailable: {reason}")]
    CameraSensorWritesUnavailable {
        reason: WriteLockReason,
    },
    #[error("Camera reopen is unavailable: {reason}")]
    CameraReopenUnavailable {
        reason: WriteLockReason,
    },
    #[error("No confirmed configuration is available to revert to.")]
    NoConfirmedConfigurationToRevert,
    #[error("Driver defaults can only be staged for a ready camera while recording is confirmed idle: {reason}")]
    DriverDefaultsRequireIdleCamera {
        reason: WriteLockReason,
    },
    #[error("No supported descriptor defaults are available. Unqualified biases and open-time settings are excluded.")]
    NoSupportedDescriptorDefaults,
    #[error("Open-time controls require native EVK4 driver {driver_version} descriptors.")]
    NativeReopenDescriptorsUnavailable {
        driver_version: &'static str,
    },
    #[error("Apply live sensor changes first. The open-time draft remains staged for reconnect.")]
    ApplyLiveSensorChangesFirst,
    #[error("Camera reopen requires a reopen request.")]
    CameraReopenRequestRequired,
    #[error("Preset save/load requires a ready camera with recording confirmed idle: {reason}")]
    PresetWritesUnavailable {
        reason: WriteLockReason,
    },
    #[error("Wait for the pending camera operation before saving or loading a preset.")]
    PresetOperationPending,
    #[error("The camera session or draft changed while loading. Load the preset again to review it against the current draft.")]
    PresetSessionChanged,
    #[error("Preset driver identity does not match the current camera.")]
    PresetDriverIdentityMismatch,
    #[error("Preset changes read-only bias {field}.")]
    PresetReadOnlyBias {
        field: BiasField,
    },
    #[error("Preset {field} is outside the documented range {minimum}–{maximum}.")]
    PresetBiasOutOfRange {
        field: BiasField,
        minimum: i16,
        maximum: i16,
    },
    #[error("Preset changes {field} without documented safe bounds. ON/OFF raw codes require explicit expert entry opt-in before loading.")]
    PresetUndocumentedBias {
        field: BiasField,
    },
    #[error("Preset changes unavailable or read-only field {field}.")]
    PresetUnavailableField {
        field: &'static str,
    },
    #[error("Finish the active editor or file operation before saving or loading a preset.")]
    EditorOrPresetOperationActive,
    #[error("Reference period must be 1–200 microseconds.")]
    ReferencePeriodOutOfRange,
    #[error("ERC event limit must fit the native 22-bit register (0–4,194,303).")]
    EventRateLimitOutOfRange,
    #[error("Display settings require an active capture source.")]
    DisplayRequiresActiveSource,
    #[error("A matching display driver-call return is required before submitting another request.")]
    DisplayDriverCallReturnRequired,
    #[error("Wait for the outstanding display submission status before another apply.")]
    DisplaySubmissionPending,
    #[error("There are no display changes to apply.")]
    NoDisplayChangesToApply,
    #[error("Display settings are not available until the worker publishes its configuration.")]
    DisplayConfigurationUnavailable,
    #[error("Display settings are unavailable.")]
    DisplaySettingsUnavailable,
    #[error("No confirmed display settings are available to revert to.")]
    NoConfirmedDisplaySettingsToRevert,
    #[error("{source}")]
    HotPixelProfile {
        #[from]
        source: HotPixelProfileBlocker,
    },
    #[error("{blocker}")]
    HotPixelStartBlocked {
        #[source]
        blocker: HotPixelStartBlocker,
    },
    #[error("{blocker}")]
    HotPixelApplyBlocked {
        #[source]
        blocker: HotPixelApplyBlocker,
    },
    #[error("a hot-pixel baseline is already awaiting a report; stop it first")]
    HotPixelAlreadyRunning,
    #[error("the hot-pixel baseline is already finishing")]
    HotPixelAlreadyStopping,
    #[error("no hot-pixel baseline is awaiting a report")]
    HotPixelNotRunning,
    #[error("hot-pixel baseline generation is exhausted")]
    HotPixelGenerationExhausted,
    #[error("selected pixel ({x}, {y}) is not present in the completed baseline report")]
    HotPixelCandidateUnknown {
        x: u16,
        y: u16,
    },
    #[error("The {limit}-slot mask cannot hold another selected pixel.")]
    HotPixelSelectionLimit {
        limit: usize,
    },
    #[error("The {limit}-slot mask cannot hold {selected} selected pixels.")]
    HotPixelSelectionOverflow {
        limit: usize,
        selected: usize,
    },
    #[error("Candidate ({x}, {y}) is selected more than once.")]
    HotPixelDuplicateCandidate {
        x: u16,
        y: u16,
    },
    #[error("Candidate ({x}, {y}) cannot be packed into the mask profile: {source}")]
    HotPixelMaskPacking {
        x: u16,
        y: u16,
        #[source]
        source: PixelMaskProfileError,
    },
    #[error("The hot-pixel mask must contain exactly {expected} words. Packed {actual}.")]
    HotPixelMaskWordCount {
        expected: usize,
        actual: usize,
    },
    #[error("Run Check Hot Pixels before copying a detection summary.")]
    HotPixelSummaryUnavailable,
    #[error("Calibrate and Record is already running.")]
    CalibratedRecordingAlreadyActive,
    #[error("Calibrate and Record is not running.")]
    CalibratedRecordingNotRunning,
    #[error("Calibrate and Record requires a destination filename.")]
    CalibratedDestinationEmpty,
    #[error("The camera source is not ready for Calibrate and Record: {reason}")]
    CalibratedSourceUnavailable {
        reason: WriteLockReason,
    },
    #[error("Mask copy is unavailable because no configuration is loaded.")]
    MaskUnavailable,
}
