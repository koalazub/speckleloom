use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FailureCategory {
    CameraUnavailable,
    CameraBusy,
    CameraPermission,
    CameraRead,
    CameraDecode,
    CameraConfiguration,
    CameraUnsupported,
    CameraOpen,
    CameraReopen,
    RecordingStart,
    RecordingStop,
    RecordingSubmit,
    RecordingFinish,
    RecordingOverflow,
    RecordingAbort,
    RecordingRawFinalize,
    RecordingDerivedOutput,
    RecordingDerivedStop,
    Piezo,
    PiezoReconnect,
    PiezoSpool,
    PreviewInit,
    PreviewSettings,
    PreviewUpdate,
    PreviewFrame,
    Visualization,
    HotPixel,
    HotPixelProfile,
    ConfigurationUnavailable,
    ConfigurationStale,
    ConfigurationSubmission,
    ConfigurationOrphanCompletion,
    ConfigurationStaleCompletion,
    ConfigurationState,
    UnsupportedControl,
    Control,
    Acquisition,
    NativeWorker,
}

impl FailureCategory {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CameraUnavailable => "camera_unavailable",
            Self::CameraBusy => "camera_busy",
            Self::CameraPermission => "camera_permission",
            Self::CameraRead => "camera_read",
            Self::CameraDecode => "camera_decode",
            Self::CameraConfiguration => "camera_configuration",
            Self::CameraUnsupported => "camera_unsupported",
            Self::CameraOpen => "camera_open",
            Self::CameraReopen => "camera_reopen",
            Self::RecordingStart => "recording_start",
            Self::RecordingStop => "recording_stop",
            Self::RecordingSubmit => "recording_submit",
            Self::RecordingFinish => "recording_finish",
            Self::RecordingOverflow => "recording_overflow",
            Self::RecordingAbort => "recording_abort",
            Self::RecordingRawFinalize => "recording_raw_finalize",
            Self::RecordingDerivedOutput => "recording_derived_output",
            Self::RecordingDerivedStop => "recording_derived_stop",
            Self::Piezo => "piezo",
            Self::PiezoReconnect => "piezo_reconnect",
            Self::PiezoSpool => "piezo_spool",
            Self::PreviewInit => "preview_init",
            Self::PreviewSettings => "preview_settings",
            Self::PreviewUpdate => "preview_update",
            Self::PreviewFrame => "preview_frame",
            Self::Visualization => "visualization",
            Self::HotPixel => "hot_pixel",
            Self::HotPixelProfile => "hot_pixel_profile",
            Self::ConfigurationUnavailable => "configuration_unavailable",
            Self::ConfigurationStale => "configuration_stale",
            Self::ConfigurationSubmission => "configuration_submission",
            Self::ConfigurationOrphanCompletion => "configuration_orphan_completion",
            Self::ConfigurationStaleCompletion => "configuration_stale_completion",
            Self::ConfigurationState => "configuration_state",
            Self::UnsupportedControl => "unsupported_control",
            Self::Control => "control",
            Self::Acquisition => "acquisition",
            Self::NativeWorker => "native_worker",
        }
    }

    pub fn parse_wire(value: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|category| category.as_str() == value)
    }

    pub const ALL: [Self; 38] = [
        Self::CameraUnavailable,
        Self::CameraBusy,
        Self::CameraPermission,
        Self::CameraRead,
        Self::CameraDecode,
        Self::CameraConfiguration,
        Self::CameraUnsupported,
        Self::CameraOpen,
        Self::CameraReopen,
        Self::RecordingStart,
        Self::RecordingStop,
        Self::RecordingSubmit,
        Self::RecordingFinish,
        Self::RecordingOverflow,
        Self::RecordingAbort,
        Self::RecordingRawFinalize,
        Self::RecordingDerivedOutput,
        Self::RecordingDerivedStop,
        Self::Piezo,
        Self::PiezoReconnect,
        Self::PiezoSpool,
        Self::PreviewInit,
        Self::PreviewSettings,
        Self::PreviewUpdate,
        Self::PreviewFrame,
        Self::Visualization,
        Self::HotPixel,
        Self::HotPixelProfile,
        Self::ConfigurationUnavailable,
        Self::ConfigurationStale,
        Self::ConfigurationSubmission,
        Self::ConfigurationOrphanCompletion,
        Self::ConfigurationStaleCompletion,
        Self::ConfigurationState,
        Self::UnsupportedControl,
        Self::Control,
        Self::Acquisition,
        Self::NativeWorker,
    ];
}

impl fmt::Display for FailureCategory {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}
