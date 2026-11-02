pub const MAX_SESSION_DIAGNOSTICS: usize = 32;
pub const MAX_DIAGNOSTIC_DETAIL_BYTES: usize = 4096;
pub const MAX_DIAGNOSTIC_CATEGORY_BYTES: usize = 96;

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
    PreviewFailure,
    VisualizationFailure,
    ReplayFailure,
    WorkerFailure,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticSeverity {
    Recoverable,
    DataIntegrity,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionDiagnostic {
    pub category: String,
    pub kind: DiagnosticKind,
    pub detail: String,
}

impl SessionDiagnostic {
    pub fn from_worker(category: &str, detail: &str) -> Self {
        let category = bounded_text(category.trim(), MAX_DIAGNOSTIC_CATEGORY_BYTES);
        let category_key = category.to_ascii_lowercase();
        let kind = match category_key.as_str() {
            "camera_unavailable" => DiagnosticKind::CameraUnavailable,
            "camera_busy" => DiagnosticKind::CameraBusy,
            "camera_permission" => DiagnosticKind::CameraPermissionDenied,
            "camera_read" => DiagnosticKind::CameraCommunicationFailure,
            "camera_decode" => DiagnosticKind::CameraDecodeFailure,
            "camera_configuration" => DiagnosticKind::CameraConfigurationFailure,
            "camera_unsupported" => DiagnosticKind::CameraUnsupported,
            "camera_open" | "camera_reopen" | "camera_worker" => DiagnosticKind::CameraOpenFailure,
            value
                if value.starts_with("recording_")
                    || matches!(value, "recording" | "recording_failure") =>
            {
                DiagnosticKind::RecordingFailure
            }
            value if value.starts_with("preview_") => DiagnosticKind::PreviewFailure,
            value if value.starts_with("rerun_") || value.starts_with("visualization_") => {
                DiagnosticKind::VisualizationFailure
            }
            value if value.starts_with("replay_") => DiagnosticKind::ReplayFailure,
            _ => DiagnosticKind::WorkerFailure,
        };
        Self {
            category,
            kind,
            detail: bounded_text(
                plain_diagnostic_text(detail).trim(),
                MAX_DIAGNOSTIC_DETAIL_BYTES,
            ),
        }
    }

    pub fn from_terminal(source: Option<crate::capture_protocol::Source>, detail: &str) -> Self {
        let category = match source {
            Some(crate::capture_protocol::Source::Camera) => "camera_worker",
            Some(crate::capture_protocol::Source::Replay) => "replay_worker",
            Some(crate::capture_protocol::Source::Synthetic) | None => "worker_exit",
        };
        Self::from_worker(category, detail)
    }

    pub fn title(&self) -> &'static str {
        match self.kind {
            DiagnosticKind::CameraUnavailable => "No camera connected",
            DiagnosticKind::CameraBusy => "Camera is in use",
            DiagnosticKind::CameraPermissionDenied => "Camera access was denied",
            DiagnosticKind::CameraCommunicationFailure => "Camera communication failed",
            DiagnosticKind::CameraDecodeFailure => "Camera decode failed",
            DiagnosticKind::CameraConfigurationFailure => "Camera configuration failed",
            DiagnosticKind::CameraUnsupported => "Unsupported camera",
            DiagnosticKind::CameraOpenFailure => "Unable to open the camera",
            DiagnosticKind::RecordingFailure => "Recording failed",
            DiagnosticKind::PreviewFailure => "Preview failed",
            DiagnosticKind::VisualizationFailure => "Rerun connection failed",
            DiagnosticKind::ReplayFailure => "Replay failed",
            DiagnosticKind::WorkerFailure => "Capture session failed",
        }
    }

    pub fn cause(&self) -> &'static str {
        match self.kind {
            DiagnosticKind::CameraUnavailable => "Neither an EVK4 nor an EVK3 HD camera was found.",
            DiagnosticKind::CameraBusy => "Another application is using the camera.",
            DiagnosticKind::CameraPermissionDenied => {
                "The operating system denied access to the camera's USB device."
            }
            DiagnosticKind::CameraCommunicationFailure => {
                "The camera returned a USB or register-communication error."
            }
            DiagnosticKind::CameraDecodeFailure => {
                "The camera stream could not be decoded into event data."
            }
            DiagnosticKind::CameraConfigurationFailure => {
                "The camera rejected or failed a sensor-configuration request."
            }
            DiagnosticKind::CameraUnsupported => {
                "The connected USB device is not a supported Prophesee camera."
            }
            DiagnosticKind::CameraOpenFailure => "The camera could not be opened.",
            DiagnosticKind::RecordingFailure => {
                "The recording could not be completed; the output may be incomplete."
            }
            DiagnosticKind::PreviewFailure => "The preview reported an error.",
            DiagnosticKind::VisualizationFailure => "Rerun reported an error.",
            DiagnosticKind::ReplayFailure => "Replay reported an error.",
            DiagnosticKind::WorkerFailure => "The capture session stopped with an error.",
        }
    }

    pub fn recovery(&self) -> &'static str {
        match self.kind {
            DiagnosticKind::CameraUnavailable => {
                "Connect an EVK4 or EVK3 HD over USB, then retry. Synthetic preview remains available without a camera."
            }
            DiagnosticKind::CameraBusy => "Close other applications using the camera, then retry.",
            DiagnosticKind::CameraPermissionDenied => {
                "Check USB access permissions for Prophesee Capture, then retry."
            }
            DiagnosticKind::CameraCommunicationFailure => {
                "Check the USB connection and power, then retry. Copy the details if it persists."
            }
            DiagnosticKind::CameraDecodeFailure => {
                "Restart capture and retry the camera connection. Copy the details if it persists."
            }
            DiagnosticKind::CameraConfigurationFailure => {
                "Reconnect the camera, then apply the settings again."
            }
            DiagnosticKind::CameraUnsupported => {
                "Connect a supported EVK4 or EVK3 HD camera, then retry."
            }
            DiagnosticKind::CameraOpenFailure => {
                "Check the camera connection, then retry. Copy the details if it persists."
            }
            DiagnosticKind::RecordingFailure => {
                "Stop capture and inspect the output before starting another recording."
            }
            DiagnosticKind::PreviewFailure => {
                "Restart preview after checking the technical details."
            }
            DiagnosticKind::VisualizationFailure => {
                "Check the Rerun connection and retry it from the capture controls."
            }
            DiagnosticKind::ReplayFailure => {
                "Check the recording and replay details before retrying."
            }
            DiagnosticKind::WorkerFailure => {
                "Review the technical details before retrying the session."
            }
        }
    }

    pub fn severity(&self) -> DiagnosticSeverity {
        if self.kind == DiagnosticKind::RecordingFailure {
            DiagnosticSeverity::DataIntegrity
        } else {
            DiagnosticSeverity::Recoverable
        }
    }

    pub fn primary(diagnostics: &[Self]) -> Option<&Self> {
        diagnostics
            .iter()
            .find(|diagnostic| diagnostic.severity() == DiagnosticSeverity::DataIntegrity)
            .or_else(|| diagnostics.first())
    }

    pub fn can_retry_camera(&self) -> bool {
        matches!(
            self.kind,
            DiagnosticKind::CameraUnavailable
                | DiagnosticKind::CameraBusy
                | DiagnosticKind::CameraPermissionDenied
                | DiagnosticKind::CameraCommunicationFailure
                | DiagnosticKind::CameraDecodeFailure
                | DiagnosticKind::CameraConfigurationFailure
                | DiagnosticKind::CameraUnsupported
                | DiagnosticKind::CameraOpenFailure
        )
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
    value[..end].to_owned()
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
        DiagnosticKind, DiagnosticSeverity, MAX_DIAGNOSTIC_DETAIL_BYTES, SessionDiagnostic,
    };

    #[test]
    fn disclosed_connection_detail_lists_each_cause_once_without_changing_the_copy() {
        let raw = "could not open camera; EVK4: device not found; EVK3 HD: device not found; EVK4: device not found; EVK3 HD: device not found";
        let diagnostic = SessionDiagnostic::from_worker("camera_unavailable", raw);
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
        let error =
            SessionDiagnostic::from_worker("rerun_error", "\u{1b}[31mViewer unavailable\u{1b}[0m");
        assert_eq!(error.detail, "Viewer unavailable");
        assert_eq!(error.kind, DiagnosticKind::VisualizationFailure);
    }

    #[test]
    fn camera_absence_requires_the_explicit_unavailable_category() {
        let absent = SessionDiagnostic::from_worker(
            "camera_unavailable",
            "EVK4: device not found; EVK3 HD: device not found",
        );
        assert_eq!(absent.kind, DiagnosticKind::CameraUnavailable);
        assert_eq!(absent.title(), "No camera connected");
        assert!(absent.recovery().contains("then retry"));

        let unrelated = SessionDiagnostic::from_worker("native_worker", "device not found");
        assert_ne!(unrelated.title(), "No camera connected");
        assert_eq!(unrelated.kind, DiagnosticKind::WorkerFailure);
    }

    #[test]
    fn camera_permission_busy_and_read_errors_keep_distinct_presentations() {
        let busy = SessionDiagnostic::from_worker("camera_busy", "device is in use");
        let permission = SessionDiagnostic::from_worker("camera_permission", "USB access denied");
        let read = SessionDiagnostic::from_worker("camera_read", "register read failed");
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
        let decode = SessionDiagnostic::from_worker(
            "camera_decode",
            "camera read failed: event packet length 3 is not aligned to 16-bit words",
        );
        assert_eq!(decode.kind, DiagnosticKind::CameraDecodeFailure);
        assert_eq!(decode.title(), "Camera decode failed");
        assert!(!decode.cause().contains("USB"));
        assert!(!decode.cause().contains("register"));
        assert!(decode.can_retry_camera());

        let configuration = SessionDiagnostic::from_worker(
            "camera_configuration",
            "the camera configuration queue is full",
        );
        assert_eq!(
            configuration.kind,
            DiagnosticKind::CameraConfigurationFailure
        );
        assert_eq!(configuration.title(), "Camera configuration failed");
        assert!(!configuration.cause().contains("USB"));
        assert!(configuration.can_retry_camera());

        let communication =
            SessionDiagnostic::from_worker("camera_read", "USB read failed: transfer stalled");
        assert_eq!(
            communication.kind,
            DiagnosticKind::CameraCommunicationFailure
        );
        assert!(communication.cause().contains("USB"));
        assert_ne!(decode.title(), communication.title());
    }

    #[test]
    fn recording_failure_retains_data_integrity_severity_and_does_not_offer_retry() {
        let recording = SessionDiagnostic::from_worker("recording_finish", "disk write failed");
        assert_eq!(recording.title(), "Recording failed");
        assert_eq!(recording.severity(), DiagnosticSeverity::DataIntegrity);
        assert!(!recording.can_retry_camera());
        assert!(recording.recovery().contains("output"));

        let camera = SessionDiagnostic::from_worker("camera_unavailable", "no supported device");
        let diagnostics = [camera, recording];
        assert_eq!(
            SessionDiagnostic::primary(&diagnostics).map(|diagnostic| diagnostic.kind),
            Some(DiagnosticKind::RecordingFailure)
        );
    }

    #[test]
    fn technical_detail_and_copy_payload_are_bounded() {
        let detail = format!(
            "USB read failed: {}",
            "x".repeat(MAX_DIAGNOSTIC_DETAIL_BYTES * 2)
        );
        let diagnostic = SessionDiagnostic::from_worker("camera_read", &detail);
        assert!(diagnostic.detail.len() <= MAX_DIAGNOSTIC_DETAIL_BYTES);
        assert!(diagnostic.copy_text().len() <= MAX_DIAGNOSTIC_DETAIL_BYTES);
        assert_eq!(diagnostic.copy_text().matches("USB read failed").count(), 1);
    }
}
