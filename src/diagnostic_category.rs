use std::fmt;

pub const MAX_DIAGNOSTIC_CATEGORY_BYTES: usize = 96;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum DiagnosticCategory {
    CameraUnavailable,
    CameraBusy,
    CameraPermission,
    CameraRead,
    CameraDecode,
    CameraConfiguration,
    CameraUnsupported,
    CameraOpen,
    CameraReopen,
    CameraWorker,
    Recording,
    RecordingFailure,
    RecordingStart,
    RecordingStartDelivery,
    RecordingStop,
    RecordingSubmit,
    RecordingFinish,
    RecordingOverflow,
    RecordingAbort,
    RecordingDerivedStop,
    RecordingRawFinalize,
    RecordingDerivedOutput,
    Preview,
    PreviewInit,
    PreviewSettings,
    PreviewUpdate,
    PreviewFrame,
    Visualization,
    RerunError,
    Replay,
    ReplayAnalysis,
    ReplayWorker,
    Acquisition,
    Control,
    Command,
    Protocol,
    Configuration,
    ConfigurationUnavailable,
    ConfigurationStale,
    ConfigurationSubmission,
    ConfigurationOrphanCompletion,
    ConfigurationStaleCompletion,
    ConfigurationState,
    UnsupportedControl,
    Piezo,
    PiezoReconnect,
    PiezoSpool,
    HotPixel,
    HotPixelProfile,
    NativeWorker,
    WorkerExit,
    Worker,
    Other(String),
}

impl DiagnosticCategory {
    pub fn from_wire(value: &str) -> Self {
        let trimmed = value.trim();
        match trimmed.to_ascii_lowercase().as_str() {
            "camera_unavailable" => Self::CameraUnavailable,
            "camera_busy" => Self::CameraBusy,
            "camera_permission" => Self::CameraPermission,
            "camera_read" => Self::CameraRead,
            "camera_decode" => Self::CameraDecode,
            "camera_configuration" => Self::CameraConfiguration,
            "camera_unsupported" => Self::CameraUnsupported,
            "camera_open" => Self::CameraOpen,
            "camera_reopen" => Self::CameraReopen,
            "camera_worker" => Self::CameraWorker,
            "recording" => Self::Recording,
            "recording_failure" => Self::RecordingFailure,
            "recording_start" => Self::RecordingStart,
            "recording_start_delivery" => Self::RecordingStartDelivery,
            "recording_stop" => Self::RecordingStop,
            "recording_submit" => Self::RecordingSubmit,
            "recording_finish" => Self::RecordingFinish,
            "recording_overflow" => Self::RecordingOverflow,
            "recording_abort" => Self::RecordingAbort,
            "recording_derived_stop" => Self::RecordingDerivedStop,
            "recording_raw_finalize" => Self::RecordingRawFinalize,
            "recording_derived_output" => Self::RecordingDerivedOutput,
            "preview" => Self::Preview,
            "preview_init" => Self::PreviewInit,
            "preview_settings" => Self::PreviewSettings,
            "preview_update" => Self::PreviewUpdate,
            "preview_frame" => Self::PreviewFrame,
            "visualization" => Self::Visualization,
            "rerun_error" => Self::RerunError,
            "replay" => Self::Replay,
            "replay_analysis" => Self::ReplayAnalysis,
            "replay_worker" => Self::ReplayWorker,
            "acquisition" => Self::Acquisition,
            "control" => Self::Control,
            "command" => Self::Command,
            "protocol" => Self::Protocol,
            "configuration" => Self::Configuration,
            "configuration_unavailable" => Self::ConfigurationUnavailable,
            "configuration_stale" => Self::ConfigurationStale,
            "configuration_submission" => Self::ConfigurationSubmission,
            "configuration_orphan_completion" => Self::ConfigurationOrphanCompletion,
            "configuration_stale_completion" => Self::ConfigurationStaleCompletion,
            "configuration_state" => Self::ConfigurationState,
            "unsupported_control" => Self::UnsupportedControl,
            "piezo" => Self::Piezo,
            "piezo_reconnect" => Self::PiezoReconnect,
            "piezo_spool" => Self::PiezoSpool,
            "hot_pixel" => Self::HotPixel,
            "hot_pixel_profile" => Self::HotPixelProfile,
            "native_worker" => Self::NativeWorker,
            "worker_exit" => Self::WorkerExit,
            "worker" => Self::Worker,
            _ => Self::Other(bounded_category(trimmed)),
        }
    }

    pub fn as_str(&self) -> &str {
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
            Self::CameraWorker => "camera_worker",
            Self::Recording => "recording",
            Self::RecordingFailure => "recording_failure",
            Self::RecordingStart => "recording_start",
            Self::RecordingStartDelivery => "recording_start_delivery",
            Self::RecordingStop => "recording_stop",
            Self::RecordingSubmit => "recording_submit",
            Self::RecordingFinish => "recording_finish",
            Self::RecordingOverflow => "recording_overflow",
            Self::RecordingAbort => "recording_abort",
            Self::RecordingDerivedStop => "recording_derived_stop",
            Self::RecordingRawFinalize => "recording_raw_finalize",
            Self::RecordingDerivedOutput => "recording_derived_output",
            Self::Preview => "preview",
            Self::PreviewInit => "preview_init",
            Self::PreviewSettings => "preview_settings",
            Self::PreviewUpdate => "preview_update",
            Self::PreviewFrame => "preview_frame",
            Self::Visualization => "visualization",
            Self::RerunError => "rerun_error",
            Self::Replay => "replay",
            Self::ReplayAnalysis => "replay_analysis",
            Self::ReplayWorker => "replay_worker",
            Self::Acquisition => "acquisition",
            Self::Control => "control",
            Self::Command => "command",
            Self::Protocol => "protocol",
            Self::Configuration => "configuration",
            Self::ConfigurationUnavailable => "configuration_unavailable",
            Self::ConfigurationStale => "configuration_stale",
            Self::ConfigurationSubmission => "configuration_submission",
            Self::ConfigurationOrphanCompletion => "configuration_orphan_completion",
            Self::ConfigurationStaleCompletion => "configuration_stale_completion",
            Self::ConfigurationState => "configuration_state",
            Self::UnsupportedControl => "unsupported_control",
            Self::Piezo => "piezo",
            Self::PiezoReconnect => "piezo_reconnect",
            Self::PiezoSpool => "piezo_spool",
            Self::HotPixel => "hot_pixel",
            Self::HotPixelProfile => "hot_pixel_profile",
            Self::NativeWorker => "native_worker",
            Self::WorkerExit => "worker_exit",
            Self::Worker => "worker",
            Self::Other(value) => value,
        }
    }
}

impl fmt::Display for DiagnosticCategory {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

fn bounded_category(value: &str) -> String {
    if value.len() <= MAX_DIAGNOSTIC_CATEGORY_BYTES {
        return value.to_owned();
    }
    let mut end = 0;
    for (index, character) in value.char_indices() {
        let next = index + character.len_utf8();
        if next > MAX_DIAGNOSTIC_CATEGORY_BYTES {
            break;
        }
        end = next;
    }
    match value.get(..end) {
        Some(prefix) => prefix.to_owned(),
        None => value.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::{DiagnosticCategory, MAX_DIAGNOSTIC_CATEGORY_BYTES};

    #[test]
    fn wire_categories_round_trip_and_unknown_categories_remain_bounded() {
        for category in [
            DiagnosticCategory::CameraUnavailable,
            DiagnosticCategory::CameraBusy,
            DiagnosticCategory::CameraPermission,
            DiagnosticCategory::CameraRead,
            DiagnosticCategory::CameraDecode,
            DiagnosticCategory::CameraConfiguration,
            DiagnosticCategory::CameraUnsupported,
            DiagnosticCategory::CameraOpen,
            DiagnosticCategory::CameraReopen,
            DiagnosticCategory::CameraWorker,
            DiagnosticCategory::Recording,
            DiagnosticCategory::RecordingFailure,
            DiagnosticCategory::RecordingStart,
            DiagnosticCategory::RecordingStartDelivery,
            DiagnosticCategory::RecordingStop,
            DiagnosticCategory::RecordingSubmit,
            DiagnosticCategory::RecordingFinish,
            DiagnosticCategory::RecordingOverflow,
            DiagnosticCategory::RecordingAbort,
            DiagnosticCategory::RecordingDerivedStop,
            DiagnosticCategory::RecordingRawFinalize,
            DiagnosticCategory::RecordingDerivedOutput,
            DiagnosticCategory::Preview,
            DiagnosticCategory::PreviewInit,
            DiagnosticCategory::PreviewSettings,
            DiagnosticCategory::PreviewUpdate,
            DiagnosticCategory::PreviewFrame,
            DiagnosticCategory::Visualization,
            DiagnosticCategory::RerunError,
            DiagnosticCategory::Replay,
            DiagnosticCategory::ReplayAnalysis,
            DiagnosticCategory::ReplayWorker,
            DiagnosticCategory::Acquisition,
            DiagnosticCategory::Control,
            DiagnosticCategory::Command,
            DiagnosticCategory::Protocol,
            DiagnosticCategory::Configuration,
            DiagnosticCategory::ConfigurationUnavailable,
            DiagnosticCategory::ConfigurationStale,
            DiagnosticCategory::ConfigurationSubmission,
            DiagnosticCategory::ConfigurationOrphanCompletion,
            DiagnosticCategory::ConfigurationStaleCompletion,
            DiagnosticCategory::ConfigurationState,
            DiagnosticCategory::UnsupportedControl,
            DiagnosticCategory::Piezo,
            DiagnosticCategory::PiezoReconnect,
            DiagnosticCategory::PiezoSpool,
            DiagnosticCategory::HotPixel,
            DiagnosticCategory::HotPixelProfile,
            DiagnosticCategory::NativeWorker,
            DiagnosticCategory::WorkerExit,
            DiagnosticCategory::Worker,
        ] {
            assert_eq!(DiagnosticCategory::from_wire(category.as_str()), category);
        }
        assert_eq!(
            DiagnosticCategory::from_wire("Camera_Unavailable"),
            DiagnosticCategory::CameraUnavailable
        );
        let long = format!(
            "future_category_{}",
            "x".repeat(MAX_DIAGNOSTIC_CATEGORY_BYTES)
        );
        let parsed = DiagnosticCategory::from_wire(&long);
        assert!(matches!(parsed, DiagnosticCategory::Other(_)));
        assert!(parsed.as_str().len() <= MAX_DIAGNOSTIC_CATEGORY_BYTES);
        assert_eq!(parsed.to_string(), parsed.as_str());
    }
}
