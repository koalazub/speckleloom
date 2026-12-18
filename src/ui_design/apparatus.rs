use crate::capture_protocol::{Source, wire};
use crate::process_supervisor::{Phase, Snapshot};
use crate::session_diagnostics::{DiagnosticKind, SessionDiagnostic};
use native_instruments::{
    BenchInstrumentTargets, BenchInstrumentsUpdate, InstrumentDisplayState, InstrumentSetupState,
};

use super::format::{CountUnit, format_count};
use super::palette::Palette;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraHardwareState {
    Unknown,
    Searching,
    Detected,
    Unsupported,
    NotFound,
    Failed,
}

impl CameraHardwareState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "○ Camera hardware not checked",
            Self::Searching => "◌ Checking for camera…",
            Self::Detected => "● Camera detected",
            Self::Unsupported => "○ Unsupported camera",
            Self::NotFound => "○ No camera detected",
            Self::Failed => "! Camera check failed",
        }
    }

    pub fn color(self, palette: Palette) -> u32 {
        match self {
            Self::Unknown | Self::NotFound => palette.secondary,
            Self::Searching => palette.accent,
            Self::Detected => palette.success,
            Self::Unsupported => palette.warning,
            Self::Failed => palette.danger,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraConnectionState {
    Disconnected,
    Connecting,
    Connected,
    Disconnecting,
    Failed,
}

impl CameraConnectionState {
    pub fn from_snapshot(snapshot: &Snapshot) -> Self {
        if snapshot.source != Some(Source::Camera) {
            return Self::Disconnected;
        }
        match snapshot.phase {
            Phase::Starting => Self::Connecting,
            Phase::Running if snapshot.camera_ready => Self::Connected,
            Phase::Running => Self::Connecting,
            Phase::Stopping => Self::Disconnecting,
            Phase::Error => {
                if SessionDiagnostic::primary(&snapshot.session_errors)
                    .is_some_and(|diagnostic| diagnostic.kind == DiagnosticKind::CameraUnavailable)
                {
                    Self::Disconnected
                } else {
                    Self::Failed
                }
            }
            Phase::Idle | Phase::Completed => Self::Disconnected,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Disconnected => "○ Preview stopped",
            Self::Connecting => "◌ Opening camera…",
            Self::Connected => "● Camera preview running",
            Self::Disconnecting => "◌ Stopping camera…",
            Self::Failed => "! Camera preview failed",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Disconnected => "Start the preview to see live events.",
            Self::Connecting => "Camera startup can take a few seconds.",
            Self::Connected => "Live events update in the preview.",
            Self::Disconnecting => "Releasing the camera.",
            Self::Failed => "Check Diagnostics, then retry.",
        }
    }

    pub fn color(self, palette: Palette) -> u32 {
        match self {
            Self::Disconnected | Self::Disconnecting => palette.warning,
            Self::Connecting => palette.accent,
            Self::Connected => palette.success,
            Self::Failed => palette.danger,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApparatusKind {
    Evk4Preview,
    PiezoContact,
    Wavegen,
    Scope,
}

impl ApparatusKind {
    pub fn index(self) -> usize {
        match self {
            Self::Evk4Preview => 0,
            Self::PiezoContact => 1,
            Self::Wavegen => 2,
            Self::Scope => 3,
        }
    }

    pub fn debug_id(self) -> &'static str {
        match self {
            Self::Evk4Preview => "apparatus-evk4-preview",
            Self::PiezoContact => "apparatus-piezo-contact",
            Self::Wavegen => "apparatus-wavegen",
            Self::Scope => "apparatus-scope",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApparatusHealth {
    Unknown,
    Ready,
    Active,
    Pending,
    Warning,
    Error,
}

impl ApparatusHealth {
    pub fn color(self, palette: Palette) -> u32 {
        match self {
            Self::Unknown => palette.secondary,
            Self::Ready | Self::Active => palette.success,
            Self::Pending => palette.accent,
            Self::Warning => palette.warning,
            Self::Error => palette.danger,
        }
    }

    pub fn is_urgent(self) -> bool {
        matches!(self, Self::Warning | Self::Error)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApparatusStatus {
    pub kind: ApparatusKind,
    pub name: &'static str,
    pub compact_label: &'static str,
    pub state_label: String,
    pub health: ApparatusHealth,
    pub detail_lines: Vec<String>,
    pub error: Option<String>,
}

impl ApparatusStatus {
    pub fn aria_label(&self) -> String {
        format!("{}: {}", self.name, self.state_label)
    }

    pub fn description(&self) -> String {
        let mut description = String::new();
        for detail in &self.detail_lines {
            if !description.is_empty() {
                description.push(' ');
            }
            description.push_str(detail);
        }
        if let Some(error) = &self.error {
            if !description.is_empty() {
                description.push(' ');
            }
            description.push_str(error);
        }
        if description.is_empty() {
            self.name.to_owned()
        } else {
            description
        }
    }
}

fn bounded_droplet_text(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let bounded = crate::session_diagnostics::bounded_text(trimmed, 280);
    if bounded.len() < trimmed.len() {
        format!("{bounded}…")
    } else {
        bounded.to_owned()
    }
}

fn session_error_text(diagnostic: &SessionDiagnostic) -> String {
    let detail = diagnostic.display_detail();
    if detail.trim().is_empty() {
        format!("{} {}", diagnostic.title(), diagnostic.cause())
    } else {
        detail
    }
}

fn starting_message(message: &str) -> bool {
    message
        .trim()
        .eq_ignore_ascii_case("bench instruments are starting")
}

fn instrument_display_detail(name: &str, state: &InstrumentDisplayState) -> Option<String> {
    match state {
        InstrumentDisplayState::Unknown => None,
        InstrumentDisplayState::Unreachable => {
            Some(concise_instrument_message(name, "not found on USB"))
        }
        InstrumentDisplayState::Failed { message } if !starting_message(message) => {
            Some(concise_instrument_message(name, message))
        }
        InstrumentDisplayState::Failed { .. } => None,
        InstrumentDisplayState::DarkConfirmed => Some("Display is dark.".to_owned()),
        InstrumentDisplayState::BlankedConfirmed => Some("Display is blanked.".to_owned()),
    }
}

fn instrument_display_error(name: &str, state: &InstrumentDisplayState) -> Option<String> {
    match state {
        InstrumentDisplayState::Failed { message } if !starting_message(message) => {
            Some(concise_instrument_message(name, message))
        }
        InstrumentDisplayState::Unreachable => {
            Some(concise_instrument_message(name, "not found on USB"))
        }
        InstrumentDisplayState::Unknown
        | InstrumentDisplayState::Failed { .. }
        | InstrumentDisplayState::DarkConfirmed
        | InstrumentDisplayState::BlankedConfirmed => None,
    }
}

fn evk4_state_label(connection: CameraConnectionState) -> &'static str {
    match connection {
        CameraConnectionState::Disconnected => "Stopped",
        CameraConnectionState::Connecting => "Opening camera…",
        CameraConnectionState::Connected => "Previewing",
        CameraConnectionState::Disconnecting => "Stopping…",
        CameraConnectionState::Failed => "Preview failed",
    }
}

pub fn evk4_preview_status(
    snapshot: &Snapshot,
    hardware_state: CameraHardwareState,
    hardware_label: &str,
    hardware_detail: &str,
    preview_paused: bool,
) -> ApparatusStatus {
    let connection = CameraConnectionState::from_snapshot(snapshot);
    let primary = SessionDiagnostic::primary(&snapshot.session_errors);
    let mut details = Vec::new();
    if !hardware_label.trim().is_empty() {
        details.push(bounded_droplet_text(hardware_label));
    }
    if !hardware_detail.trim().is_empty() {
        details.push(bounded_droplet_text(hardware_detail));
    }
    if !connection.description().is_empty() {
        details.push(connection.description().to_owned());
    }
    let (mut health, state_label, mut error) = match connection {
        CameraConnectionState::Connected if preview_paused => {
            details.push("Preview paused. Click to resume live events.".to_owned());
            (ApparatusHealth::Ready, "Paused", None)
        }
        CameraConnectionState::Connected => {
            (ApparatusHealth::Active, evk4_state_label(connection), None)
        }
        CameraConnectionState::Connecting | CameraConnectionState::Disconnecting => {
            (ApparatusHealth::Pending, evk4_state_label(connection), None)
        }
        CameraConnectionState::Failed => (
            ApparatusHealth::Error,
            evk4_state_label(connection),
            Some(
                primary
                    .map(session_error_text)
                    .or_else(|| {
                        (!snapshot.message.trim().is_empty()).then(|| snapshot.message.clone())
                    })
                    .unwrap_or_else(|| connection.description().to_owned()),
            )
            .map(|text| bounded_droplet_text(&text)),
        ),
        CameraConnectionState::Disconnected => match hardware_state {
            CameraHardwareState::Failed => (
                ApparatusHealth::Error,
                "Camera check failed",
                Some(bounded_droplet_text(hardware_detail)),
            ),
            CameraHardwareState::Unsupported => (
                ApparatusHealth::Warning,
                "Unsupported camera",
                Some(bounded_droplet_text(hardware_detail)),
            ),
            CameraHardwareState::Searching => (ApparatusHealth::Pending, "Checking camera…", None),
            CameraHardwareState::Detected => (ApparatusHealth::Ready, "Camera detected", None),
            CameraHardwareState::NotFound | CameraHardwareState::Unknown => {
                (ApparatusHealth::Unknown, "Stopped", None)
            }
        },
    };
    if error.is_none() && snapshot.phase == Phase::Error && snapshot.source == Some(Source::Camera)
    {
        let text = primary
            .map(session_error_text)
            .or_else(|| (!snapshot.message.trim().is_empty()).then(|| snapshot.message.clone()))
            .unwrap_or_else(|| "Camera preview failed.".to_owned());
        error = Some(bounded_droplet_text(&text));
        health = ApparatusHealth::Error;
    }
    ApparatusStatus {
        kind: ApparatusKind::Evk4Preview,
        name: "EVK4 preview",
        compact_label: "EVK4",
        state_label: state_label.to_owned(),
        health,
        detail_lines: details,
        error,
    }
}

pub fn piezo_contact_status(snapshot: &Snapshot) -> ApparatusStatus {
    let piezo = snapshot.diagnostics.as_ref().map(|value| &value.piezo);
    let phase = piezo.and_then(|value| value.phase);
    let port = piezo.and_then(|value| value.port.as_deref());
    let message = piezo.and_then(|value| value.message.as_deref());
    let samples = piezo.and_then(|value| value.samples_received);
    let mut details = Vec::new();
    if let Some(port) = port.filter(|port| !port.trim().is_empty()) {
        details.push(format!("Port {port}"));
    }
    if let Some(samples) = samples {
        details.push(format!(
            "{} received",
            format_count(Some(samples), CountUnit::Samples)
        ));
    }
    let (health, state_label, error) = match phase {
        Some(wire::PiezoPhase::Streaming) => {
            if details.is_empty() {
                details.push("Piezo serial samples are streaming on the device clock.".to_owned());
            }
            (ApparatusHealth::Active, "Streaming", None)
        }
        Some(wire::PiezoPhase::Connecting) => {
            if details.is_empty() {
                details.push("Opening the piezo serial port.".to_owned());
            }
            (ApparatusHealth::Pending, "Connecting", None)
        }
        Some(wire::PiezoPhase::Failed) => (
            ApparatusHealth::Error,
            "Failed",
            Some(bounded_droplet_text(
                message
                    .filter(|message| !message.trim().is_empty())
                    .unwrap_or("The piezo device could not be opened."),
            )),
        ),
        Some(wire::PiezoPhase::Absent) => (
            ApparatusHealth::Warning,
            "Not found",
            Some(bounded_droplet_text(
                message
                    .filter(|message| !message.trim().is_empty())
                    .unwrap_or(
                        "No piezo serial device is available on USB. Check the cable and dock, then reconnect.",
                    ),
            )),
        ),
        _ => {
            details.push("Piezo contact diagnostics are unavailable.".to_owned());
            (ApparatusHealth::Unknown, "Unknown", None)
        }
    };
    ApparatusStatus {
        kind: ApparatusKind::PiezoContact,
        name: "Piezo contact",
        compact_label: "Piezo",
        state_label: state_label.to_owned(),
        health,
        detail_lines: details,
        error,
    }
}

fn bench_instrument_status(
    kind: ApparatusKind,
    name: &'static str,
    compact_label: &'static str,
    target_name: &str,
    summary: &str,
    setup: &InstrumentSetupState,
    display: &InstrumentDisplayState,
) -> ApparatusStatus {
    let mut details = vec![summary.trim().to_owned()];
    let display_detail = instrument_display_detail(name, display);
    let setup_error = match setup {
        InstrumentSetupState::Failed { message, .. } if !starting_message(message) => {
            Some(concise_instrument_message(name, message))
        }
        InstrumentSetupState::Unreachable => {
            Some(concise_instrument_message(name, "not found on USB"))
        }
        InstrumentSetupState::Idle
        | InstrumentSetupState::Staged { .. }
        | InstrumentSetupState::Armed { .. }
        | InstrumentSetupState::Failed { .. } => None,
    };
    let display_error = instrument_display_error(name, display);
    if let Some(detail) = display_detail.as_ref()
        && setup_error.as_deref() != Some(detail.as_str())
        && display_error.as_deref() != Some(detail.as_str())
    {
        details.push(detail.clone());
    }
    let has_error = setup_error.is_some() || display_error.is_some();
    let setup_failed = matches!(setup, InstrumentSetupState::Failed { .. });
    let display_failed = matches!(display, InstrumentDisplayState::Failed { .. });
    let (health, state_label, error) = if let Some(error) = setup_error.or(display_error) {
        let health = if setup_failed || display_failed {
            ApparatusHealth::Error
        } else {
            ApparatusHealth::Warning
        };
        (health, "Unavailable", Some(error))
    } else {
        match setup {
            InstrumentSetupState::Idle => (ApparatusHealth::Pending, "Waiting for setup", None),
            InstrumentSetupState::Staged { .. } => {
                if kind == ApparatusKind::Wavegen {
                    (ApparatusHealth::Ready, "Staged, output off", None)
                } else {
                    (ApparatusHealth::Ready, "Settings verified", None)
                }
            }
            InstrumentSetupState::Armed { .. } => {
                if kind == ApparatusKind::Wavegen {
                    (ApparatusHealth::Active, "Armed, output on", None)
                } else {
                    (ApparatusHealth::Ready, "Settings verified", None)
                }
            }
            InstrumentSetupState::Unreachable | InstrumentSetupState::Failed { .. } => {
                (ApparatusHealth::Error, "Unavailable", None)
            }
        }
    };
    if !has_error && !target_name.is_empty() && matches!(setup, InstrumentSetupState::Idle) {
        details.push(format!("Waiting for {target_name}."));
    }
    ApparatusStatus {
        kind,
        name,
        compact_label,
        state_label: state_label.to_owned(),
        health,
        detail_lines: details,
        error,
    }
}

pub struct ApparatusObservation<'a> {
    pub snapshot: &'a Snapshot,
    pub preview_paused: bool,
    pub hardware_state: CameraHardwareState,
    pub hardware_label: &'a str,
    pub hardware_detail: &'a str,
    pub bench: &'a BenchInstrumentsUpdate,
    pub targets: BenchInstrumentTargets,
    pub wavegen_summary: &'a str,
    pub scope_summary: &'a str,
}

fn normalize_message_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn concise_instrument_message(instrument: &str, raw: &str) -> String {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    let lower_name = instrument.to_ascii_lowercase();
    let subject =
        if lower_name.contains("wave") || lower.contains("wavegen") || lower.contains("waveform") {
            "Waveform generator"
        } else if lower_name.contains("scope") || lower.contains("oscilloscope") {
            "Oscilloscope"
        } else {
            instrument
        };
    let technical_dump = lower.contains("error queue")
        || lower.contains("-222")
        || lower.contains("data out of range")
        || lower.contains("scpi")
        || lower.contains("readback mismatch")
        || lower.contains("not found")
        || lower.contains("not connected")
        || lower.contains("unreachable")
        || lower.contains(";")
        || lower.contains("{:?}")
        || trimmed.matches('"').count() >= 2;
    if technical_dump {
        if lower.contains("error queue")
            || lower.contains("data out of range")
            || lower.contains("clipped")
            || lower.contains("readback mismatch")
            || lower.contains("rejected")
            || lower.contains("setting")
            || lower.contains("preset")
        {
            format!(
                "{subject} rejected the preset settings. A setting was outside the instrument range. Check the bench settings, then choose Recheck USB."
            )
        } else if lower.contains("not found")
            || lower.contains("not connected")
            || lower.contains("usb")
            || lower.contains("unreachable")
        {
            format!(
                "{subject} is not connected on USB. Reconnect the USB hub or instrument, then choose Recheck USB."
            )
        } else {
            format!(
                "{subject} setup failed. Check the instrument connection, then choose Recheck USB."
            )
        }
    } else if trimmed.is_empty() {
        format!("{subject} setup failed. Check the instrument connection, then choose Recheck USB.")
    } else {
        let normalized = normalize_message_whitespace(trimmed);
        let mut chars = normalized.chars();
        let capitalized = match chars.next() {
            Some(first) => {
                let mut out = first.to_uppercase().collect::<String>();
                out.push_str(chars.as_str());
                out
            }
            None => normalized,
        };
        if capitalized.ends_with(['.', '!', '?']) {
            capitalized
        } else {
            format!("{capitalized}.")
        }
    }
}

pub(crate) fn message_has_recovery_guidance(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("recheck usb")
        || lower.contains("reconnect")
        || lower.contains("check the")
        || lower.contains("check its")
        || lower.contains("retry")
        || lower.contains("apply the")
}

pub fn apparatus_statuses(observation: &ApparatusObservation<'_>) -> [ApparatusStatus; 4] {
    let wavegen = if observation.targets.includes_wavegen() {
        bench_instrument_status(
            ApparatusKind::Wavegen,
            "Keysight 33521A wavegen",
            "Wavegen 33521A",
            "wavegen",
            observation.wavegen_summary,
            &observation.bench.wavegen_setup,
            &observation.bench.wavegen_display,
        )
    } else {
        ApparatusStatus {
            kind: ApparatusKind::Wavegen,
            name: "Keysight 33521A wavegen",
            compact_label: "Wavegen 33521A",
            state_label: "Not active".to_owned(),
            health: ApparatusHealth::Unknown,
            detail_lines: vec![
                format!("Keysight 33521A. {}", observation.wavegen_summary.trim()),
                "Click to connect the waveform generator and apply the saved preset.".to_owned(),
            ],
            error: None,
        }
    };
    let scope = if observation.targets.includes_scope() {
        bench_instrument_status(
            ApparatusKind::Scope,
            "Keysight DSO-X 2024A scope",
            "Scope DSO-X 2024A",
            "scope",
            observation.scope_summary,
            &observation.bench.scope_setup,
            &observation.bench.scope_display,
        )
    } else {
        ApparatusStatus {
            kind: ApparatusKind::Scope,
            name: "Keysight DSO-X 2024A scope",
            compact_label: "Scope DSO-X 2024A",
            state_label: "Not active".to_owned(),
            health: ApparatusHealth::Unknown,
            detail_lines: vec![
                format!("Keysight DSO-X 2024A. {}", observation.scope_summary.trim()),
                "Click to connect the oscilloscope and apply the saved preset.".to_owned(),
            ],
            error: None,
        }
    };
    [
        evk4_preview_status(
            observation.snapshot,
            observation.hardware_state,
            observation.hardware_label,
            observation.hardware_detail,
            observation.preview_paused,
        ),
        piezo_contact_status(observation.snapshot),
        wavegen,
        scope,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture_protocol::{
        Diagnostics, PiezoDiagnostics, PreviewDiagnostics, RecordingDiagnostics,
        VisualizationDiagnostics,
    };
    use crate::session_diagnostics::SessionDiagnostic;
    use crate::ui_design::Palette;
    use gpui::WindowAppearance;

    #[test]
    fn camera_connection_is_green_only_after_a_camera_ready_acknowledgement() {
        let mut snapshot = Snapshot::default();
        assert_eq!(
            CameraConnectionState::from_snapshot(&snapshot),
            CameraConnectionState::Disconnected
        );
        snapshot.source = Some(Source::Camera);
        snapshot.phase = Phase::Running;
        assert_eq!(
            CameraConnectionState::from_snapshot(&snapshot),
            CameraConnectionState::Connecting
        );
        snapshot.camera_ready = true;
        assert_eq!(
            CameraConnectionState::from_snapshot(&snapshot),
            CameraConnectionState::Connected
        );
        snapshot.phase = Phase::Error;
        snapshot
            .session_errors
            .push(SessionDiagnostic::from_category(
                crate::session_diagnostics::DiagnosticCategory::CameraUnavailable,
                "event camera: device not found",
            ));
        assert_eq!(
            CameraConnectionState::from_snapshot(&snapshot),
            CameraConnectionState::Disconnected
        );
        snapshot.session_errors = vec![SessionDiagnostic::from_category(
            crate::session_diagnostics::DiagnosticCategory::CameraPermission,
            "USB access denied",
        )];
        assert_eq!(
            CameraConnectionState::from_snapshot(&snapshot),
            CameraConnectionState::Failed
        );
        snapshot.source = Some(Source::Synthetic);
        snapshot.phase = Phase::Running;
        assert_eq!(
            CameraConnectionState::from_snapshot(&snapshot),
            CameraConnectionState::Disconnected
        );
    }

    #[test]
    fn camera_hardware_state_stays_separate_from_preview_state() {
        let palette = Palette::for_appearance(WindowAppearance::Dark);
        for hardware in [
            CameraHardwareState::Unknown,
            CameraHardwareState::Searching,
            CameraHardwareState::Detected,
            CameraHardwareState::Unsupported,
            CameraHardwareState::NotFound,
            CameraHardwareState::Failed,
        ] {
            assert!(!hardware.label().is_empty());
            assert_ne!(
                hardware.label(),
                CameraConnectionState::Disconnected.label()
            );
        }
        assert_eq!(
            CameraHardwareState::Detected.color(palette),
            palette.success
        );
        assert_eq!(
            CameraHardwareState::Unsupported.color(palette),
            palette.warning
        );
        assert_eq!(CameraHardwareState::Failed.color(palette), palette.danger);
        assert!(
            !CameraConnectionState::Disconnected
                .label()
                .contains("disconnected")
        );
        assert!(
            !CameraConnectionState::Disconnected
                .description()
                .contains("USB")
        );
    }

    #[test]
    fn apparatus_statuses_surface_errors_and_unreached_devices() {
        let bench = BenchInstrumentsUpdate {
            wavegen_setup: InstrumentSetupState::Failed {
                message: "wavegen handshake timed out".into(),
                technical_detail: "USBTMC timeout".into(),
            },
            scope_setup: InstrumentSetupState::Unreachable,
            ..Default::default()
        };
        let statuses = apparatus_statuses(&ApparatusObservation {
            snapshot: &Snapshot::default(),
            preview_paused: false,
            hardware_state: CameraHardwareState::NotFound,
            hardware_label: "○ No camera detected",
            hardware_detail: "Connect a supported event camera over USB.",
            bench: &bench,
            targets: BenchInstrumentTargets::Both,
            wavegen_summary: "1 kHz sine",
            scope_summary: "CH4 500 mV/div",
        });
        let wavegen = statuses.get(2).expect("wavegen apparatus status");
        assert_eq!(wavegen.kind, ApparatusKind::Wavegen);
        assert_eq!(wavegen.health, ApparatusHealth::Error);
        assert!(wavegen.health.is_urgent());
        assert_eq!(
            wavegen.error.as_deref(),
            Some("Wavegen handshake timed out.")
        );
        let scope = statuses.get(3).expect("scope apparatus status");
        assert_eq!(scope.kind, ApparatusKind::Scope);
        assert_eq!(scope.health, ApparatusHealth::Warning);
        assert!(scope.health.is_urgent());
        assert!(
            scope
                .error
                .as_deref()
                .is_some_and(|error| error.contains("not connected on USB"))
        );
        assert_eq!(
            statuses.first().expect("camera status").health,
            ApparatusHealth::Unknown
        );
        assert_eq!(
            statuses.get(1).expect("piezo status").health,
            ApparatusHealth::Unknown
        );
    }

    #[test]
    fn apparatus_statuses_foreground_actual_preview_and_piezo_errors() {
        let mut snapshot = Snapshot {
            phase: Phase::Error,
            source: Some(Source::Camera),
            session_errors: vec![SessionDiagnostic::from_category(
                crate::session_diagnostics::DiagnosticCategory::CameraPermission,
                "USB access denied",
            )],
            ..Default::default()
        };
        let preview = evk4_preview_status(
            &snapshot,
            CameraHardwareState::Detected,
            "● EVK4 detected",
            "EVK4 serial 42",
            false,
        );
        assert_eq!(preview.health, ApparatusHealth::Error);
        assert_eq!(preview.error.as_deref(), Some("USB access denied"));
        assert_eq!(preview.kind.debug_id(), "apparatus-evk4-preview");

        let mut piezo = piezo_contact_status(&snapshot);
        assert_eq!(piezo.health, ApparatusHealth::Unknown);
        assert!(!piezo.health.is_urgent());
        assert_eq!(piezo.kind.debug_id(), "apparatus-piezo-contact");

        snapshot.phase = Phase::Running;
        snapshot.session_errors.clear();
        snapshot.diagnostics = Some(Diagnostics {
            acquisition: Default::default(),
            recording: RecordingDiagnostics {
                phase: None,
                path: None,
                bytes_written: None,
                events_written: None,
                triggers_written: None,
                queue_bytes: None,
                finalized: false,
                error: None,
                error_category: None,
                outcome: wire::RecordingOutcome::Unknown,
                raw_evidence: Default::default(),
                derived_mcap: Default::default(),
            },
            preview: PreviewDiagnostics {
                sequence: None,
                fps: None,
                accumulation_ms: None,
                paused: false,
                skipped_batches: None,
                processing_ms: None,
                display_adjustment: None,
            },
            visualization: VisualizationDiagnostics {
                phase: None,
                sampled_events: None,
                skipped_batches: None,
                queue_bytes: None,
                error: None,
            },
            piezo: PiezoDiagnostics {
                phase: Some(wire::PiezoPhase::Failed),
                port: None,
                message: Some("piezo port permission denied".into()),
                samples_received: None,
            },
            session_generation: 1,
            diagnostic_sequence: 1,
        });
        piezo = piezo_contact_status(&snapshot);
        assert_eq!(piezo.health, ApparatusHealth::Error);
        assert!(piezo.health.is_urgent());
        assert_eq!(piezo.error.as_deref(), Some("piezo port permission denied"));
    }
}
