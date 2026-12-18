use crate::capture_protocol::Source;
use app_service_core::NoticeSeverity;

#[path = "diagnostic_category.rs"]
mod category;

pub use category::DiagnosticCategory;
pub const MAX_SESSION_DIAGNOSTICS: usize = 32;
pub const MAX_DIAGNOSTIC_DETAIL_BYTES: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticSeverity {
    Recoverable,
    DataIntegrity,
}

impl DiagnosticSeverity {
    pub(crate) const fn from_notice_severity(severity: NoticeSeverity) -> Self {
        match severity {
            NoticeSeverity::Failure => Self::DataIntegrity,
            NoticeSeverity::Progress | NoticeSeverity::Warning => Self::Recoverable,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticKind {
    CameraUnavailable,
    CameraBusy,
    CameraPermissionDenied,
    CameraCommunicationFailure,
    CameraDecodeFailure,
    CameraConfigurationFailure,
    CameraUnsupported,
    CameraOpenFailure,
    RecordingFailure,
    RecordingDerivedOutputFailure,
    PreviewFailure,
    VisualizationFailure,
    ReplayFailure,
    WorkerFailure,
}

impl DiagnosticKind {
    fn from_category(category: &DiagnosticCategory) -> Self {
        use DiagnosticCategory as Category;
        match category {
            Category::CameraUnavailable => Self::CameraUnavailable,
            Category::CameraBusy => Self::CameraBusy,
            Category::CameraPermission => Self::CameraPermissionDenied,
            Category::CameraRead => Self::CameraCommunicationFailure,
            Category::CameraDecode => Self::CameraDecodeFailure,
            Category::CameraConfiguration => Self::CameraConfigurationFailure,
            Category::CameraUnsupported => Self::CameraUnsupported,
            Category::CameraOpen | Category::CameraReopen => Self::CameraOpenFailure,
            Category::CameraWorker => Self::WorkerFailure,
            Category::Recording
            | Category::RecordingFailure
            | Category::RecordingStart
            | Category::RecordingStartDelivery
            | Category::RecordingStop
            | Category::RecordingFinish
            | Category::RecordingAbort
            | Category::RecordingDerivedStop
            | Category::RecordingRawFinalize => Self::RecordingFailure,
            Category::RecordingSubmit
            | Category::RecordingOverflow
            | Category::RecordingDerivedOutput => Self::RecordingDerivedOutputFailure,
            Category::Preview
            | Category::PreviewInit
            | Category::PreviewSettings
            | Category::PreviewUpdate
            | Category::PreviewFrame => Self::PreviewFailure,
            Category::Visualization | Category::RerunError => Self::VisualizationFailure,
            Category::Replay | Category::ReplayAnalysis | Category::ReplayWorker => {
                Self::ReplayFailure
            }
            Category::Acquisition
            | Category::Control
            | Category::Command
            | Category::Protocol
            | Category::Configuration
            | Category::ConfigurationUnavailable
            | Category::ConfigurationStale
            | Category::ConfigurationSubmission
            | Category::ConfigurationOrphanCompletion
            | Category::ConfigurationStaleCompletion
            | Category::ConfigurationState
            | Category::UnsupportedControl
            | Category::Piezo
            | Category::PiezoReconnect
            | Category::PiezoSpool
            | Category::HotPixel
            | Category::HotPixelProfile
            | Category::NativeWorker
            | Category::WorkerExit
            | Category::Worker
            | Category::Other(_) => Self::WorkerFailure,
        }
    }

    #[cfg(test)]
    fn canonical_category(self) -> DiagnosticCategory {
        match self {
            Self::CameraUnavailable => DiagnosticCategory::CameraUnavailable,
            Self::CameraBusy => DiagnosticCategory::CameraBusy,
            Self::CameraPermissionDenied => DiagnosticCategory::CameraPermission,
            Self::CameraCommunicationFailure => DiagnosticCategory::CameraRead,
            Self::CameraDecodeFailure => DiagnosticCategory::CameraDecode,
            Self::CameraConfigurationFailure => DiagnosticCategory::CameraConfiguration,
            Self::CameraUnsupported => DiagnosticCategory::CameraUnsupported,
            Self::CameraOpenFailure => DiagnosticCategory::CameraOpen,
            Self::RecordingFailure => DiagnosticCategory::Recording,
            Self::RecordingDerivedOutputFailure => DiagnosticCategory::RecordingDerivedOutput,
            Self::PreviewFailure => DiagnosticCategory::Preview,
            Self::VisualizationFailure => DiagnosticCategory::Visualization,
            Self::ReplayFailure => DiagnosticCategory::Replay,
            Self::WorkerFailure => DiagnosticCategory::Worker,
        }
    }

    pub fn severity(self) -> DiagnosticSeverity {
        let severity = if matches!(self, Self::RecordingFailure) {
            NoticeSeverity::Failure
        } else {
            NoticeSeverity::Warning
        };
        DiagnosticSeverity::from_notice_severity(severity)
    }

    pub fn can_retry_camera(self) -> bool {
        matches!(
            self,
            Self::CameraUnavailable
                | Self::CameraBusy
                | Self::CameraPermissionDenied
                | Self::CameraCommunicationFailure
                | Self::CameraDecodeFailure
                | Self::CameraConfigurationFailure
                | Self::CameraUnsupported
                | Self::CameraOpenFailure
        )
    }

    fn title(self) -> &'static str {
        match self {
            Self::CameraUnavailable => "No camera connected",
            Self::CameraBusy => "Camera is in use",
            Self::CameraPermissionDenied => "Camera access was denied",
            Self::CameraCommunicationFailure => "Camera communication failed",
            Self::CameraDecodeFailure => "Camera decode failed",
            Self::CameraConfigurationFailure => "Camera configuration failed",
            Self::CameraUnsupported => "Unsupported camera",
            Self::CameraOpenFailure => "Unable to open the camera",
            Self::RecordingFailure => "Recording failed",
            Self::RecordingDerivedOutputFailure => "Derived MCAP unavailable",
            Self::PreviewFailure => "Preview failed",
            Self::VisualizationFailure => "Rerun connection failed",
            Self::ReplayFailure => "Replay failed",
            Self::WorkerFailure => "Capture session failed",
        }
    }

    fn cause(self) -> &'static str {
        match self {
            Self::CameraUnavailable => "Neither an EVK4 nor an EVK3 HD camera was found.",
            Self::CameraBusy => "Another application is using the camera.",
            Self::CameraPermissionDenied => {
                "The operating system denied access to the camera's USB device."
            }
            Self::CameraCommunicationFailure => {
                "The camera returned a USB or register-communication error."
            }
            Self::CameraDecodeFailure => "The camera stream could not be decoded into event data.",
            Self::CameraConfigurationFailure => {
                "The camera rejected or failed a sensor-configuration request."
            }
            Self::CameraUnsupported => {
                "The connected USB device is not a supported Prophesee camera."
            }
            Self::CameraOpenFailure => "The camera could not be opened.",
            Self::RecordingFailure => {
                "The recording could not be completed; the output may be incomplete."
            }
            Self::RecordingDerivedOutputFailure => {
                "Raw EVT3 evidence continued while the derived event MCAP output failed."
            }
            Self::PreviewFailure => "The preview reported an error.",
            Self::VisualizationFailure => "Rerun reported an error.",
            Self::ReplayFailure => "Replay reported an error.",
            Self::WorkerFailure => "The capture session stopped with an error.",
        }
    }

    fn recovery(self) -> &'static str {
        match self {
            Self::CameraUnavailable => {
                "Connect an EVK4 or EVK3 HD over USB, then retry. Synthetic preview remains available without a camera."
            }
            Self::CameraBusy => "Close other applications using the camera, then retry.",
            Self::CameraPermissionDenied => {
                "Check USB access permissions for Prophesee Capture, then retry."
            }
            Self::CameraCommunicationFailure => {
                "Check the USB connection and power, then retry. Copy the details if it persists."
            }
            Self::CameraDecodeFailure => {
                "Restart capture and retry the camera connection. Copy the details if it persists."
            }
            Self::CameraConfigurationFailure => {
                "Reconnect the camera, then apply the settings again."
            }
            Self::CameraUnsupported => "Connect a supported EVK4 or EVK3 HD camera, then retry.",
            Self::CameraOpenFailure => {
                "Check the camera connection, then retry. Copy the details if it persists."
            }
            Self::RecordingFailure => {
                "Stop capture and inspect the output before starting another recording."
            }
            Self::RecordingDerivedOutputFailure => {
                "Raw EVT3 evidence remains available; inspect or recover the derived MCAP from the raw file."
            }
            Self::PreviewFailure => "Restart preview after checking the technical details.",
            Self::VisualizationFailure => {
                "Check the Rerun connection and retry it from the capture controls."
            }
            Self::ReplayFailure => "Check the recording and replay details before retrying.",
            Self::WorkerFailure => "Review the technical details before retrying the session.",
        }
    }
}

enum TerminalOrigin {
    Camera,
    Replay,
    SyntheticOrNone,
}

impl TerminalOrigin {
    fn from_source(source: Option<Source>) -> Self {
        match source {
            Some(Source::Camera) => Self::Camera,
            Some(Source::Replay) => Self::Replay,
            Some(Source::Synthetic) | None => Self::SyntheticOrNone,
        }
    }

    fn category(self) -> DiagnosticCategory {
        match self {
            Self::Camera => DiagnosticCategory::CameraWorker,
            Self::Replay => DiagnosticCategory::ReplayWorker,
            Self::SyntheticOrNone => DiagnosticCategory::WorkerExit,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionDiagnostic {
    pub category: DiagnosticCategory,
    pub kind: DiagnosticKind,
    pub detail: String,
}

impl SessionDiagnostic {
    #[cfg(test)]
    pub fn from_kind(kind: DiagnosticKind, detail: &str) -> Self {
        Self::from_category(kind.canonical_category(), detail)
    }

    pub fn from_category(category: DiagnosticCategory, detail: &str) -> Self {
        let kind = DiagnosticKind::from_category(&category);
        Self {
            category,
            kind,
            detail: bounded_text(
                plain_diagnostic_text(detail).trim(),
                MAX_DIAGNOSTIC_DETAIL_BYTES,
            ),
        }
    }

    pub fn from_terminal(source: Option<Source>, detail: &str) -> Self {
        let origin = TerminalOrigin::from_source(source);
        Self::from_category(origin.category(), detail)
    }

    pub fn is_duplicate_of(&self, other: &Self) -> bool {
        self.category == other.category && self.detail == other.detail
    }

    pub fn title(&self) -> &'static str {
        self.kind.title()
    }

    pub fn cause(&self) -> &'static str {
        self.kind.cause()
    }

    pub fn recovery(&self) -> &'static str {
        self.kind.recovery()
    }

    pub fn severity(&self) -> DiagnosticSeverity {
        self.kind.severity()
    }

    pub fn primary(diagnostics: &[Self]) -> Option<&Self> {
        diagnostics
            .iter()
            .find(|diagnostic| diagnostic.severity() == DiagnosticSeverity::DataIntegrity)
            .or_else(|| diagnostics.first())
    }

    pub fn can_retry_camera(&self) -> bool {
        self.kind.can_retry_camera()
    }

    pub fn copy_text(&self) -> String {
        let text = format!(
            "{}\n{}\n{}\n\nTechnical details:\n{}",
            self.title(),
            self.cause(),
            self.recovery(),
            self.detail
        );
        bounded_text(&text, MAX_DIAGNOSTIC_DETAIL_BYTES)
    }

    pub fn display_detail(&self) -> String {
        let mut seen = std::collections::HashSet::new();
        self.detail
            .split(['\n', ';'])
            .map(str::trim)
            .filter(|part| !part.is_empty() && seen.insert(*part))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

pub fn bounded_text(value: &str, maximum_bytes: usize) -> String {
    if value.len() <= maximum_bytes {
        return value.to_owned();
    }
    let mut end = 0;
    for (index, character) in value.char_indices() {
        let next = index + character.len_utf8();
        if next > maximum_bytes {
            break;
        }
        end = next;
    }
    match value.get(..end) {
        Some(prefix) => prefix.to_owned(),
        None => value.to_owned(),
    }
}

pub fn plain_diagnostic_text(value: &str) -> String {
    enum TerminalState {
        Text,
        Escape,
        EscapeIntermediate,
        ControlSequence,
        StringControl,
        StringEscape,
    }
    let mut state = TerminalState::Text;
    let mut plain = String::with_capacity(value.len());
    for character in value.chars() {
        state = match state {
            TerminalState::Text => match character {
                '\u{1b}' => TerminalState::Escape,
                '\u{9b}' => TerminalState::ControlSequence,
                '\u{90}' | '\u{9d}' | '\u{9e}' | '\u{9f}' => TerminalState::StringControl,
                _ => {
                    if !character.is_control() || matches!(character, '\n' | '\t') {
                        plain.push(character);
                    }
                    TerminalState::Text
                }
            },
            TerminalState::Escape => match character {
                '[' => TerminalState::ControlSequence,
                ']' | 'P' | '^' | '_' => TerminalState::StringControl,
                '\u{20}'..='\u{2f}' => TerminalState::EscapeIntermediate,
                '\u{1b}' => TerminalState::Escape,
                _ => TerminalState::Text,
            },
            TerminalState::EscapeIntermediate => {
                if ('\u{30}'..='\u{7e}').contains(&character) {
                    TerminalState::Text
                } else {
                    TerminalState::EscapeIntermediate
                }
            }
            TerminalState::ControlSequence => {
                if ('@'..='~').contains(&character) {
                    TerminalState::Text
                } else {
                    TerminalState::ControlSequence
                }
            }
            TerminalState::StringControl => match character {
                '\u{7}' | '\u{9c}' => TerminalState::Text,
                '\u{1b}' => TerminalState::StringEscape,
                _ => TerminalState::StringControl,
            },
            TerminalState::StringEscape => match character {
                '\\' | '\u{7}' | '\u{9c}' => TerminalState::Text,
                '\u{1b}' => TerminalState::StringEscape,
                _ => TerminalState::StringControl,
            },
        };
    }
    plain
}

#[cfg(test)]
mod tests {
    use super::{
        DiagnosticCategory, DiagnosticKind, DiagnosticSeverity, MAX_DIAGNOSTIC_DETAIL_BYTES,
        SessionDiagnostic,
    };
    use crate::capture_protocol::Source;

    #[test]
    fn disclosed_connection_detail_lists_each_cause_once_without_changing_the_copy() {
        let raw = "could not open camera; EVK4: device not found; EVK3 HD: device not found; EVK4: device not found; EVK3 HD: device not found";
        let diagnostic =
            SessionDiagnostic::from_category(DiagnosticCategory::CameraUnavailable, raw);
        assert_eq!(
            diagnostic.display_detail(),
            "could not open camera\nEVK4: device not found\nEVK3 HD: device not found"
        );
        assert_eq!(diagnostic.detail, raw);
        assert!(diagnostic.copy_text().contains(raw));
        assert_eq!(diagnostic.title(), "No camera connected");
    }

    #[test]
    fn diagnostic_text_removes_terminal_formatting_and_preserves_readable_content() {
        for (raw, expected) in [
            (
                "\u{1b}[2mtelemetry\u{1b}[0m \u{1b}[32mINFO\u{1b}[0m: disabled",
                "telemetry INFO: disabled",
            ),
            (
                "\u{1b}]8;;https://example.invalid\u{7}details\u{1b}]8;;\u{1b}\\",
                "details",
            ),
            ("\u{1b}Pprivate control\u{1b}\\visible", "visible"),
            ("µs [1, 2]\nON\tOFF\u{0}\u{8}\r", "µs [1, 2]\nON\tOFF"),
            ("\u{9b}31mred\u{9b}0m", "red"),
            ("message\u{1b}[", "message"),
        ] {
            assert_eq!(super::plain_diagnostic_text(raw), expected);
        }
        let error = SessionDiagnostic::from_category(
            DiagnosticCategory::RerunError,
            "\u{1b}[31mViewer unavailable\u{1b}[0m",
        );
        assert_eq!(error.detail, "Viewer unavailable");
        assert_eq!(error.kind, DiagnosticKind::VisualizationFailure);
    }

    #[test]
    fn camera_absence_requires_the_explicit_unavailable_category() {
        let absent = SessionDiagnostic::from_category(
            DiagnosticCategory::CameraUnavailable,
            "EVK4: device not found; EVK3 HD: device not found",
        );
        assert_eq!(absent.kind, DiagnosticKind::CameraUnavailable);
        assert_eq!(absent.title(), "No camera connected");
        assert!(absent.recovery().contains("then retry"));

        let unrelated =
            SessionDiagnostic::from_category(DiagnosticCategory::NativeWorker, "device not found");
        assert_ne!(unrelated.title(), "No camera connected");
        assert_eq!(unrelated.kind, DiagnosticKind::WorkerFailure);
    }

    #[test]
    fn camera_permission_busy_and_read_errors_keep_distinct_presentations() {
        let busy =
            SessionDiagnostic::from_category(DiagnosticCategory::CameraBusy, "device is in use");
        let permission = SessionDiagnostic::from_category(
            DiagnosticCategory::CameraPermission,
            "USB access denied",
        );
        let read = SessionDiagnostic::from_category(
            DiagnosticCategory::CameraRead,
            "register read failed",
        );
        assert_eq!(busy.kind, DiagnosticKind::CameraBusy);
        assert_eq!(permission.kind, DiagnosticKind::CameraPermissionDenied);
        assert_eq!(read.kind, DiagnosticKind::CameraCommunicationFailure);
        assert_ne!(busy.title(), permission.title());
        assert_ne!(permission.title(), read.title());
        assert!(busy.can_retry_camera());
        assert!(permission.can_retry_camera());
        assert!(read.can_retry_camera());
    }

    #[test]
    fn decode_and_configuration_failures_are_not_presented_as_usb_communication() {
        let decode = SessionDiagnostic::from_category(
            DiagnosticCategory::CameraDecode,
            "camera read failed: event packet length 3 is not aligned to 16-bit words",
        );
        assert_eq!(decode.kind, DiagnosticKind::CameraDecodeFailure);
        assert_eq!(decode.title(), "Camera decode failed");
        assert!(!decode.cause().contains("USB"));
        assert!(!decode.cause().contains("register"));
        assert!(decode.can_retry_camera());

        let configuration = SessionDiagnostic::from_category(
            DiagnosticCategory::CameraConfiguration,
            "the camera configuration queue is full",
        );
        assert_eq!(
            configuration.kind,
            DiagnosticKind::CameraConfigurationFailure
        );
        assert_eq!(configuration.title(), "Camera configuration failed");
        assert!(!configuration.cause().contains("USB"));
        assert!(configuration.can_retry_camera());

        let communication = SessionDiagnostic::from_category(
            DiagnosticCategory::CameraRead,
            "USB read failed: transfer stalled",
        );
        assert_eq!(
            communication.kind,
            DiagnosticKind::CameraCommunicationFailure
        );
        assert!(communication.cause().contains("USB"));
        assert_ne!(decode.title(), communication.title());
    }

    #[test]
    fn recording_failure_retains_data_integrity_severity_and_does_not_offer_retry() {
        let recording = SessionDiagnostic::from_category(
            DiagnosticCategory::RecordingFinish,
            "disk write failed",
        );
        assert_eq!(recording.title(), "Recording failed");
        assert_eq!(recording.severity(), DiagnosticSeverity::DataIntegrity);
        assert_eq!(
            DiagnosticKind::RecordingFailure.severity(),
            DiagnosticSeverity::DataIntegrity
        );
        assert!(!recording.can_retry_camera());
        assert!(recording.recovery().contains("output"));

        let camera = SessionDiagnostic::from_category(
            DiagnosticCategory::CameraUnavailable,
            "no supported device",
        );
        let diagnostics = [camera, recording];
        assert_eq!(
            SessionDiagnostic::primary(&diagnostics).map(|diagnostic| diagnostic.kind),
            Some(DiagnosticKind::RecordingFailure)
        );
    }

    #[test]
    fn terminal_and_kind_constructors_avoid_string_round_trips() {
        let camera = SessionDiagnostic::from_terminal(Some(Source::Camera), "camera exited");
        assert_eq!(camera.kind, DiagnosticKind::WorkerFailure);
        assert_eq!(camera.category, DiagnosticCategory::CameraWorker);
        assert_eq!(camera.category.as_str(), "camera_worker");
        assert_eq!(camera.title(), "Capture session failed");
        let replay = SessionDiagnostic::from_terminal(Some(Source::Replay), "replay exited");
        assert_eq!(replay.kind, DiagnosticKind::ReplayFailure);
        assert_eq!(replay.category, DiagnosticCategory::ReplayWorker);
        assert_eq!(replay.category.as_str(), "replay_worker");
        let synthetic = SessionDiagnostic::from_terminal(Some(Source::Synthetic), "synthetic exit");
        assert_eq!(synthetic.kind, DiagnosticKind::WorkerFailure);
        assert_eq!(synthetic.category, DiagnosticCategory::WorkerExit);
        assert_eq!(synthetic.category.as_str(), "worker_exit");
        let direct = SessionDiagnostic::from_kind(DiagnosticKind::RecordingFailure, "disk full");
        assert_eq!(direct.category, DiagnosticCategory::Recording);
        assert_eq!(direct.category.as_str(), "recording");
        assert_eq!(direct.severity(), DiagnosticSeverity::DataIntegrity);
        let unavailable = SessionDiagnostic::from_kind(DiagnosticKind::CameraUnavailable, "absent");
        assert_eq!(unavailable.category, DiagnosticCategory::CameraUnavailable);
        assert_eq!(unavailable.category.as_str(), "camera_unavailable");
    }

    #[test]
    fn wire_category_parsing_preserves_domain_kinds_and_fallback() {
        let preview = SessionDiagnostic::from_category(
            DiagnosticCategory::from_wire("preview"),
            "preview failed",
        );
        assert_eq!(preview.kind, DiagnosticKind::PreviewFailure);
        let visualization = SessionDiagnostic::from_category(
            DiagnosticCategory::from_wire("visualization"),
            "viewer failed",
        );
        assert_eq!(visualization.kind, DiagnosticKind::VisualizationFailure);
        let replay = SessionDiagnostic::from_category(
            DiagnosticCategory::from_wire("replay"),
            "replay failed",
        );
        assert_eq!(replay.kind, DiagnosticKind::ReplayFailure);
        let camera_worker = SessionDiagnostic::from_category(
            DiagnosticCategory::from_wire("camera_worker"),
            "camera exited",
        );
        assert_eq!(camera_worker.kind, DiagnosticKind::WorkerFailure);
        let unknown = SessionDiagnostic::from_category(
            DiagnosticCategory::from_wire("future_category"),
            "future failure",
        );
        assert_eq!(unknown.kind, DiagnosticKind::WorkerFailure);
        assert_eq!(unknown.category.as_str(), "future_category");
    }

    #[test]
    fn piezo_spool_failure_remains_a_recoverable_worker_failure() {
        let spool = SessionDiagnostic::from_category(
            DiagnosticCategory::PiezoSpool,
            "piezo spool write failed",
        );
        assert_eq!(spool.kind, DiagnosticKind::WorkerFailure);
        assert_eq!(spool.severity(), DiagnosticSeverity::Recoverable);
        assert_eq!(spool.category.as_str(), "piezo_spool");
    }

    #[test]
    fn derived_output_failure_remains_recoverable_while_raw_recording_failure_is_data_integrity() {
        let derived = SessionDiagnostic::from_category(
            DiagnosticCategory::RecordingDerivedOutput,
            "raw EVT3 evidence remained complete",
        );
        assert_eq!(derived.kind, DiagnosticKind::RecordingDerivedOutputFailure);
        assert_eq!(derived.severity(), DiagnosticSeverity::Recoverable);
        assert_eq!(derived.title(), "Derived MCAP unavailable");
        assert_eq!(derived.category.as_str(), "recording_derived_output");
        for category in [
            DiagnosticCategory::RecordingOverflow,
            DiagnosticCategory::RecordingSubmit,
        ] {
            let live = SessionDiagnostic::from_category(category.clone(), "live MCAP failure");
            assert_eq!(live.kind, DiagnosticKind::RecordingDerivedOutputFailure);
            assert_eq!(live.severity(), DiagnosticSeverity::Recoverable);
            assert_eq!(live.category, category);
        }

        let raw = SessionDiagnostic::from_category(
            DiagnosticCategory::RecordingRawFinalize,
            "raw EVT3 completion marker is unconfirmed",
        );
        assert_eq!(raw.kind, DiagnosticKind::RecordingFailure);
        assert_eq!(raw.severity(), DiagnosticSeverity::DataIntegrity);
        assert_ne!(derived.kind, raw.kind);
        assert_ne!(derived.severity(), raw.severity());
    }

    #[test]
    fn duplicate_diagnostics_compare_typed_category_and_detail() {
        let first = SessionDiagnostic::from_category(
            DiagnosticCategory::RecordingFinish,
            "disk write failed",
        );
        let same = SessionDiagnostic::from_category(
            DiagnosticCategory::RecordingFinish,
            "disk write failed",
        );
        let other_category = SessionDiagnostic::from_category(
            DiagnosticCategory::RecordingSubmit,
            "disk write failed",
        );
        assert!(first.is_duplicate_of(&same));
        assert!(!first.is_duplicate_of(&other_category));
    }

    #[test]
    fn data_integrity_severity_uses_shared_failure_placement_without_layout_shift() {
        let recording = SessionDiagnostic::from_category(
            DiagnosticCategory::RecordingFinish,
            "disk write failed",
        );
        let failure = app_service_core::NoticeSeverity::Failure;
        assert_eq!(
            recording.severity(),
            DiagnosticSeverity::from_notice_severity(failure)
        );
        assert_eq!(
            failure.placement(),
            app_service_core::NoticePlacement::SideTray
        );
        assert!(!failure.placement().layout_shift());
        let camera = SessionDiagnostic::from_category(
            DiagnosticCategory::CameraUnavailable,
            "no supported device",
        );
        assert_eq!(
            camera.severity(),
            DiagnosticSeverity::from_notice_severity(app_service_core::NoticeSeverity::Warning)
        );
        assert!(
            !app_service_core::NoticeSeverity::Warning
                .placement()
                .layout_shift()
        );
    }

    #[test]
    fn technical_detail_and_copy_payload_are_bounded() {
        let detail = format!(
            "USB read failed: {}",
            "x".repeat(MAX_DIAGNOSTIC_DETAIL_BYTES * 2)
        );
        let diagnostic = SessionDiagnostic::from_category(DiagnosticCategory::CameraRead, &detail);
        assert!(diagnostic.detail.len() <= MAX_DIAGNOSTIC_DETAIL_BYTES);
        assert!(diagnostic.copy_text().len() <= MAX_DIAGNOSTIC_DETAIL_BYTES);
        assert_eq!(diagnostic.copy_text().matches("USB read failed").count(), 1);
    }
}
