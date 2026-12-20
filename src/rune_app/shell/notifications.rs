use std::collections::BTreeSet;

use crate::rune_ui::format::{CountUnit, format_count};
use crate::rune_ui::palette::Palette;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlertTone {
    Status,
    Warning,
    Danger,
}

impl AlertTone {
    pub fn color(self, palette: Palette) -> u32 {
        match self {
            Self::Status => palette.secondary,
            Self::Warning => palette.warning,
            Self::Danger => palette.danger,
        }
    }

    pub fn is_urgent(self) -> bool {
        matches!(self, Self::Warning | Self::Danger)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlertState {
    pub tone: AlertTone,
    pub title: String,
    pub message: String,
    pub lines: Vec<String>,
    pub detail: Option<String>,
}

impl AlertState {
    pub fn new(tone: AlertTone, title: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            tone,
            title: title.into(),
            message: message.into(),
            lines: Vec::new(),
            detail: None,
        }
    }

    pub fn status(title: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(AlertTone::Status, title, message)
    }

    pub fn warning(title: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(AlertTone::Warning, title, message)
    }

    pub fn danger(title: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(AlertTone::Danger, title, message)
    }

    pub fn with_lines(mut self, lines: Vec<String>) -> Self {
        self.lines = lines;
        self
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn complete_description(&self) -> String {
        let mut parts = vec![self.title.clone()];
        if !self.message.is_empty() {
            parts.push(self.message.clone());
        }
        parts.extend(self.lines.iter().cloned());
        if let Some(detail) = &self.detail {
            parts.push(detail.clone());
        }
        parts.join(" ")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NotificationKind {
    SessionError,
    PreviewFailure,
    CommandProblem,
    RecordingPreparation,
    Calibration,
    BenchInstruments,
    PiezoContact,
    Settings,
}

impl NotificationKind {
    pub const ALL: [Self; 8] = [
        Self::SessionError,
        Self::PreviewFailure,
        Self::CommandProblem,
        Self::RecordingPreparation,
        Self::Calibration,
        Self::BenchInstruments,
        Self::PiezoContact,
        Self::Settings,
    ];

    pub fn dismiss_selector(self) -> &'static str {
        match self {
            Self::SessionError => "diagnostics-session-error-dismiss",
            Self::PreviewFailure => "diagnostics-preview-alert-dismiss",
            Self::CommandProblem => "diagnostics-command-alert-dismiss",
            Self::RecordingPreparation => "diagnostics-preparation-alert-dismiss",
            Self::Calibration => "diagnostics-calibration-alert-dismiss",
            Self::BenchInstruments => "diagnostics-bench-alert-dismiss",
            Self::PiezoContact => "diagnostics-piezo-alert-dismiss",
            Self::Settings => "settings-warning-dismiss",
        }
    }

    pub fn alert_key(self) -> &'static str {
        match self {
            Self::SessionError => "alert-session-error",
            Self::PreviewFailure => "alert-preview-failure",
            Self::CommandProblem => "alert-command-problem",
            Self::RecordingPreparation => "alert-recording-preparation",
            Self::Calibration => "alert-calibration",
            Self::BenchInstruments => "alert-bench-instruments",
            Self::PiezoContact => "alert-piezo-contact",
            Self::Settings => "alert-settings",
        }
    }

    pub fn dismiss_label(self) -> &'static str {
        match self {
            Self::SessionError => "Dismiss session error",
            Self::PreviewFailure => "Dismiss preview failure",
            Self::CommandProblem => "Dismiss command problem",
            Self::RecordingPreparation => "Dismiss recording preparation alert",
            Self::Calibration => "Dismiss calibration alert",
            Self::BenchInstruments => "Dismiss bench instrument alert",
            Self::PiezoContact => "Dismiss piezo alert",
            Self::Settings => "Dismiss settings warning",
        }
    }
}

pub fn notification_is_visible(kind: NotificationKind, tone: AlertTone) -> bool {
    !matches!(
        (kind, tone),
        (
            NotificationKind::BenchInstruments | NotificationKind::PiezoContact,
            AlertTone::Warning
        )
    )
}

#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub struct NotificationDismissals {
    dismissed: BTreeSet<NotificationKind>,
}

impl NotificationDismissals {
    pub fn dismiss(&mut self, kind: NotificationKind) {
        self.dismissed.insert(kind);
    }

    pub fn is_dismissed(&self, kind: NotificationKind) -> bool {
        self.dismissed.contains(&kind)
    }

    pub fn clear(&mut self) {
        self.dismissed.clear();
    }

    pub fn clear_optional_hardware(&mut self) {
        self.dismissed.remove(&NotificationKind::BenchInstruments);
        self.dismissed.remove(&NotificationKind::PiezoContact);
    }

    pub fn dismissed_kinds(&self) -> Vec<NotificationKind> {
        self.dismissed.iter().copied().collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlertAction {
    ReconnectPiezo,
    RecheckBenchUsb,
    ApplyWavegen,
    ApplyScope,
    RetryCamera,
    OpenSettings,
}

impl AlertAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::ReconnectPiezo => "Reconnect Piezo",
            Self::RecheckBenchUsb => "Recheck USB",
            Self::ApplyWavegen => "Apply Wavegen Settings",
            Self::ApplyScope => "Apply Scope Settings",
            Self::RetryCamera => "Retry Camera",
            Self::OpenSettings => "Review Settings",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::ReconnectPiezo => "alert-action-reconnect-piezo",
            Self::RecheckBenchUsb => "alert-action-recheck-usb",
            Self::ApplyWavegen => "alert-action-apply-wavegen",
            Self::ApplyScope => "alert-action-apply-scope",
            Self::RetryCamera => "alert-action-retry-camera",
            Self::OpenSettings => "alert-action-open-settings",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlertEntry {
    pub kind: NotificationKind,
    pub state: AlertState,
    pub actions: Vec<AlertAction>,
    pub dismiss_label: &'static str,
}

impl AlertEntry {
    pub fn new(kind: NotificationKind, state: AlertState, actions: Vec<AlertAction>) -> Self {
        Self {
            kind,
            state,
            actions,
            dismiss_label: kind.dismiss_label(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeSeverity {
    Progress,
    Warning,
    Failure,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeTopic {
    Preview,
    Recording,
    Rerun,
    Session,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandProblem {
    pub severity: NoticeSeverity,
    pub topic: NoticeTopic,
    pub message: String,
}

pub fn ensure_sentence_period(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        String::new()
    } else if trimmed.ends_with(['.', '!', '?']) {
        trimmed.to_owned()
    } else {
        format!("{trimmed}.")
    }
}

pub fn normalize_sentence_joins(message: &str) -> String {
    let mut normalized = String::with_capacity(message.len());
    let mut characters = message.trim().chars().peekable();
    while let Some(character) = characters.next() {
        if character != '.' {
            normalized.push(character);
            continue;
        }
        let mut following = characters.clone();
        let mut following_is_space = false;
        while following
            .peek()
            .is_some_and(|next| *next == '.' || *next == ' ')
        {
            following_is_space = following.next() == Some(' ');
        }
        if following.peek().is_some() && !following_is_space {
            normalized.push('.');
            continue;
        }
        while normalized.ends_with(' ') {
            normalized.pop();
        }
        normalized.push('.');
        characters = following;
        if characters.peek().is_some() {
            normalized.push(' ');
        }
    }
    normalized
}

pub fn command_problem_alert(problem: &CommandProblem) -> AlertState {
    let tone = match problem.severity {
        NoticeSeverity::Warning => AlertTone::Warning,
        NoticeSeverity::Failure => AlertTone::Danger,
        NoticeSeverity::Progress => AlertTone::Status,
    };
    let title = match (problem.severity, problem.topic) {
        (NoticeSeverity::Failure, NoticeTopic::Preview) => "Preview command failed",
        (NoticeSeverity::Warning, NoticeTopic::Preview) => "Preview needs attention",
        (NoticeSeverity::Failure, NoticeTopic::Recording) => "Recording problem",
        (NoticeSeverity::Warning, NoticeTopic::Recording) => "Recording needs attention",
        (NoticeSeverity::Failure, NoticeTopic::Rerun) => "Rerun problem",
        (NoticeSeverity::Warning, NoticeTopic::Rerun) => "Rerun needs attention",
        (NoticeSeverity::Failure, NoticeTopic::Session) => "Command failed",
        (NoticeSeverity::Warning, NoticeTopic::Session) => "Session needs attention",
        (NoticeSeverity::Progress, _) => "Status",
    };
    let message = ensure_sentence_period(&normalize_sentence_joins(problem.message.trim()));
    AlertState::new(tone, title, message)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PiezoPhase {
    #[default]
    Absent,
    Connecting,
    Streaming,
    Failed,
}

impl PiezoPhase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Absent => "Absent",
            Self::Connecting => "Connecting",
            Self::Streaming => "Streaming",
            Self::Failed => "Failed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BenchTargets {
    pub wavegen: bool,
    pub scope: bool,
}

impl BenchTargets {
    pub const fn none() -> Self {
        Self {
            wavegen: false,
            scope: false,
        }
    }

    pub const fn wavegen_only() -> Self {
        Self {
            wavegen: true,
            scope: false,
        }
    }

    pub const fn scope_only() -> Self {
        Self {
            wavegen: false,
            scope: true,
        }
    }

    pub const fn both() -> Self {
        Self {
            wavegen: true,
            scope: true,
        }
    }

    pub const fn includes_wavegen(self) -> bool {
        self.wavegen
    }

    pub const fn includes_scope(self) -> bool {
        self.scope
    }

    pub const fn is_empty(self) -> bool {
        !self.wavegen && !self.scope
    }
}

impl Default for BenchTargets {
    fn default() -> Self {
        Self::none()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum InstrumentSetupState {
    #[default]
    Unknown,
    Idle,
    Staged {
        summary: String,
    },
    Armed {
        summary: String,
    },
    Unreachable,
    Failed {
        message: String,
        technical_detail: String,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum InstrumentDisplayState {
    #[default]
    Unknown,
    Unreachable,
    Failed {
        message: String,
    },
    DarkConfirmed,
    BlankedConfirmed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AmplifierOutputState {
    #[default]
    Unknown,
    Off,
    On,
}

impl AmplifierOutputState {
    pub fn from_readback(output_on: Option<bool>) -> Self {
        match output_on {
            Some(true) => Self::On,
            Some(false) => Self::Off,
            None => Self::Unknown,
        }
    }

    pub fn caption(self) -> &'static str {
        match self {
            Self::On => "Output ON — confirmed by wavegen OUTPut readback.",
            Self::Off => "Output OFF — confirmed by wavegen OUTPut readback.",
            Self::Unknown => "Output status unknown — no wavegen OUTPut readback.",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::On => "ON",
            Self::Off => "OFF",
            Self::Unknown => "Unknown",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HardwareSnapshot {
    pub camera_hardware: CameraHardwareState,
    pub camera_label: String,
    pub camera_detail: String,
    pub piezo_phase: Option<PiezoPhase>,
    pub piezo_port: Option<String>,
    pub piezo_message: Option<String>,
    pub piezo_samples_received: Option<u64>,
    pub wavegen_setup: InstrumentSetupState,
    pub scope_setup: InstrumentSetupState,
    pub wavegen_display: InstrumentDisplayState,
    pub scope_display: InstrumentDisplayState,
    pub targets: BenchTargets,
    pub darken_displays: bool,
    pub wavegen_summary: String,
    pub scope_summary: String,
    pub applying: Option<BenchTargets>,
    pub wavegen_output_on: Option<bool>,
}

impl Default for HardwareSnapshot {
    fn default() -> Self {
        Self {
            camera_hardware: CameraHardwareState::Unknown,
            camera_label: String::new(),
            camera_detail: String::new(),
            piezo_phase: None,
            piezo_port: None,
            piezo_message: None,
            piezo_samples_received: None,
            wavegen_setup: InstrumentSetupState::Unknown,
            scope_setup: InstrumentSetupState::Unknown,
            wavegen_display: InstrumentDisplayState::Unknown,
            scope_display: InstrumentDisplayState::Unknown,
            targets: BenchTargets::none(),
            darken_displays: false,
            wavegen_summary: String::new(),
            scope_summary: String::new(),
            applying: None,
            wavegen_output_on: None,
        }
    }
}

impl HardwareSnapshot {
    pub fn amplifier_output_state(&self) -> AmplifierOutputState {
        AmplifierOutputState::from_readback(self.wavegen_output_on)
    }

    pub fn is_searching_camera(&self) -> bool {
        matches!(self.camera_hardware, CameraHardwareState::Searching)
    }

    pub fn bench_diagnostics_lines(&self) -> Vec<String> {
        let mut lines = vec![
            format!(
                "Targets: wavegen {}, scope {}",
                self.targets.includes_wavegen(),
                self.targets.includes_scope()
            ),
            format!(
                "Wavegen setup: {}",
                instrument_setup_token(&self.wavegen_setup)
            ),
            format!("Scope setup: {}", scope_setup_token(&self.scope_setup)),
            format!(
                "Wavegen display: {}",
                bench_display_token(&self.wavegen_display)
            ),
            format!(
                "Scope display: {}",
                bench_display_token(&self.scope_display)
            ),
            format!(
                "Wavegen output: {}",
                match self.wavegen_output_on {
                    Some(true) => "on (readback confirmed)",
                    Some(false) => "off (readback confirmed)",
                    None => "unknown",
                }
            ),
        ];
        for (label, detail) in bench_failure_details(self) {
            lines.push(format!("{label} technical detail: {detail}"));
        }
        lines
    }
}

pub fn instrument_setup_token(state: &InstrumentSetupState) -> String {
    match state {
        InstrumentSetupState::Unknown => "unknown".to_owned(),
        InstrumentSetupState::Idle => "idle".to_owned(),
        InstrumentSetupState::Staged { .. } => "staged, output off".to_owned(),
        InstrumentSetupState::Armed { .. } => "armed, output on".to_owned(),
        InstrumentSetupState::Unreachable => "not connected on USB".to_owned(),
        InstrumentSetupState::Failed { .. } => "failed".to_owned(),
    }
}

pub fn scope_setup_token(state: &InstrumentSetupState) -> String {
    match state {
        InstrumentSetupState::Unknown => "unknown".to_owned(),
        InstrumentSetupState::Idle => "idle".to_owned(),
        InstrumentSetupState::Staged { .. } | InstrumentSetupState::Armed { .. } => {
            "verified".to_owned()
        }
        InstrumentSetupState::Unreachable => "not connected on USB".to_owned(),
        InstrumentSetupState::Failed { .. } => "failed".to_owned(),
    }
}

pub fn bench_display_token(state: &InstrumentDisplayState) -> String {
    match state {
        InstrumentDisplayState::Unknown => "unknown".to_owned(),
        InstrumentDisplayState::Unreachable => "not connected on USB".to_owned(),
        InstrumentDisplayState::Failed { .. } => "failed".to_owned(),
        InstrumentDisplayState::DarkConfirmed => "dark confirmed".to_owned(),
        InstrumentDisplayState::BlankedConfirmed => "blanked confirmed".to_owned(),
    }
}

pub fn bench_failure_details(hardware: &HardwareSnapshot) -> Vec<(&'static str, &str)> {
    let mut details = Vec::new();
    for (label, state) in [
        ("Waveform generator", &hardware.wavegen_setup),
        ("Oscilloscope", &hardware.scope_setup),
    ] {
        if let InstrumentSetupState::Failed {
            technical_detail, ..
        } = state
            && !technical_detail.trim().is_empty()
        {
            details.push((label, technical_detail.as_str()));
        }
    }
    details
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BenchInstrumentIssue {
    NotFound,
    Failed(String),
}

fn starting_message(message: &str) -> bool {
    message
        .trim()
        .eq_ignore_ascii_case("bench instruments are starting")
}

pub fn display_issue(state: &InstrumentDisplayState) -> Option<BenchInstrumentIssue> {
    match state {
        InstrumentDisplayState::Unreachable => Some(BenchInstrumentIssue::NotFound),
        InstrumentDisplayState::Failed { message } if !starting_message(message) => {
            Some(BenchInstrumentIssue::Failed(message.clone()))
        }
        InstrumentDisplayState::Failed { .. }
        | InstrumentDisplayState::Unknown
        | InstrumentDisplayState::DarkConfirmed
        | InstrumentDisplayState::BlankedConfirmed => None,
    }
}

pub fn setup_issue(state: &InstrumentSetupState) -> Option<BenchInstrumentIssue> {
    match state {
        InstrumentSetupState::Unreachable => Some(BenchInstrumentIssue::NotFound),
        InstrumentSetupState::Failed { message, .. } if !starting_message(message) => {
            Some(BenchInstrumentIssue::Failed(message.clone()))
        }
        InstrumentSetupState::Failed { .. }
        | InstrumentSetupState::Unknown
        | InstrumentSetupState::Idle
        | InstrumentSetupState::Staged { .. }
        | InstrumentSetupState::Armed { .. } => None,
    }
}

pub fn merge_bench_issue(
    current: &mut Option<BenchInstrumentIssue>,
    next: Option<BenchInstrumentIssue>,
) {
    match next {
        Some(BenchInstrumentIssue::Failed(message)) => {
            if !matches!(current, Some(BenchInstrumentIssue::Failed(_))) {
                *current = Some(BenchInstrumentIssue::Failed(message));
            }
        }
        Some(BenchInstrumentIssue::NotFound) => {
            if current.is_none() {
                *current = Some(BenchInstrumentIssue::NotFound);
            }
        }
        None => {}
    }
}

pub fn concise_instrument_message(instrument: &str, raw: &str) -> String {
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
    let technical = lower.contains("error queue")
        || lower.contains("-222")
        || lower.contains("data out of range")
        || lower.contains("scpi")
        || lower.contains("readback mismatch")
        || lower.contains("not found")
        || lower.contains("not connected")
        || lower.contains("unreachable")
        || lower.contains(';')
        || trimmed.matches('"').count() >= 2;
    if technical {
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
        let normalized = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut chars = normalized.chars();
        let mut capitalized = match chars.next() {
            Some(first) => {
                let mut out = first.to_uppercase().collect::<String>();
                out.push_str(chars.as_str());
                out
            }
            None => normalized,
        };
        if !capitalized.ends_with(['.', '!', '?']) {
            capitalized.push('.');
        }
        capitalized
    }
}

pub fn bench_instrument_alert(hardware: &HardwareSnapshot) -> Option<AlertState> {
    if !hardware.darken_displays && hardware.targets.is_empty() {
        return None;
    }
    let mut wavegen = None;
    let mut scope = None;
    if hardware.darken_displays {
        merge_bench_issue(&mut wavegen, display_issue(&hardware.wavegen_display));
        merge_bench_issue(&mut scope, display_issue(&hardware.scope_display));
    }
    if hardware.targets.includes_wavegen() {
        merge_bench_issue(&mut wavegen, setup_issue(&hardware.wavegen_setup));
    }
    if hardware.targets.includes_scope() {
        merge_bench_issue(&mut scope, setup_issue(&hardware.scope_setup));
    }
    if wavegen.is_none() && scope.is_none() {
        return None;
    }
    let mut body_lines = Vec::new();
    let mut failed_count = 0usize;
    let mut missing_count = 0usize;
    for (instrument, issue) in [("Waveform generator", &wavegen), ("Oscilloscope", &scope)] {
        match issue {
            Some(BenchInstrumentIssue::Failed(message)) => {
                failed_count += 1;
                body_lines.push(concise_instrument_message(instrument, message));
            }
            Some(BenchInstrumentIssue::NotFound) => {
                missing_count += 1;
                body_lines.push(format!("{instrument} is not connected on USB."));
            }
            None => {}
        }
    }
    let tone = if failed_count > 0 {
        AlertTone::Danger
    } else {
        AlertTone::Warning
    };
    let title = match (failed_count, missing_count) {
        (2, _) => "Bench instruments failed",
        (1, 1) => "Bench instruments need attention",
        (1, 0) => "Bench instrument failed",
        (0, 2) => "Bench instruments not connected",
        (0, 1) => "Bench instrument not connected",
        _ => "Bench instruments need attention",
    };
    let detail = if missing_count > 0 {
        Some("Reconnect the USB hub or instrument, then choose Recheck USB.")
    } else if failed_count > 0
        && !body_lines
            .iter()
            .all(|line| message_has_recovery_guidance(line))
    {
        Some("Check the bench settings, then choose Recheck USB.")
    } else {
        None
    };
    let alert = AlertState::new(tone, title, "").with_lines(body_lines);
    Some(match detail {
        Some(detail) => alert.with_detail(detail),
        None => alert,
    })
}

pub fn message_has_recovery_guidance(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("recheck usb")
        || lower.contains("reconnect")
        || lower.contains("check the")
        || lower.contains("check its")
        || lower.contains("retry")
        || lower.contains("apply the")
}

pub fn piezo_contact_alert(hardware: &HardwareSnapshot) -> Option<AlertState> {
    match hardware.piezo_phase {
        Some(PiezoPhase::Failed) => Some(AlertState::danger(
            "Piezo contact failed",
            ensure_sentence_period(
                hardware
                    .piezo_message
                    .as_deref()
                    .unwrap_or("The piezo device could not be opened."),
            ),
        )),
        Some(PiezoPhase::Absent) => Some(
            AlertState::warning(
                "Piezo contact not found",
                ensure_sentence_period(
                    hardware
                        .piezo_message
                        .as_deref()
                        .unwrap_or("No piezo serial device is available on USB."),
                ),
            )
            .with_detail("Check the USB cable and dock, then reconnect the piezo."),
        ),
        Some(PiezoPhase::Streaming) | Some(PiezoPhase::Connecting) | None => None,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CameraHardwareState {
    #[default]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ApparatusKind {
    Evk4Preview,
    PiezoContact,
    Wavegen,
    Scope,
}

impl ApparatusKind {
    pub const ALL: [Self; 4] = [
        Self::Evk4Preview,
        Self::PiezoContact,
        Self::Wavegen,
        Self::Scope,
    ];

    pub fn index(self) -> usize {
        match self {
            Self::Evk4Preview => 0,
            Self::PiezoContact => 1,
            Self::Wavegen => 2,
            Self::Scope => 3,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Evk4Preview => "apparatus-evk4-preview",
            Self::PiezoContact => "apparatus-piezo-contact",
            Self::Wavegen => "apparatus-wavegen",
            Self::Scope => "apparatus-scope",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Evk4Preview => "EVK4 preview",
            Self::PiezoContact => "Piezo contact",
            Self::Wavegen => "Keysight 33521A wavegen",
            Self::Scope => "Keysight DSO-X 2024A scope",
        }
    }

    pub fn compact_label(self) -> &'static str {
        match self {
            Self::Evk4Preview => "EVK4",
            Self::PiezoContact => "Piezo",
            Self::Wavegen => "Wavegen 33521A",
            Self::Scope => "Scope DSO-X 2024A",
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
    let mut bounded = String::new();
    for (index, character) in trimmed.chars().enumerate() {
        if index >= 280 {
            bounded.push('…');
            return bounded;
        }
        bounded.push(character);
    }
    bounded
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

pub struct ApparatusContext<'a> {
    pub connection: CameraConnectionState,
    pub camera_hardware: CameraHardwareState,
    pub camera_label: &'a str,
    pub camera_detail: &'a str,
    pub preview_paused: bool,
    pub session_error: Option<&'a str>,
    pub session_failed_camera: bool,
    pub hardware: &'a HardwareSnapshot,
}

fn evk4_preview_status(ctx: &ApparatusContext<'_>) -> ApparatusStatus {
    let connection = ctx.connection;
    let mut details = Vec::new();
    if !ctx.camera_label.trim().is_empty() {
        details.push(bounded_droplet_text(ctx.camera_label));
    }
    if !ctx.camera_detail.trim().is_empty() {
        details.push(bounded_droplet_text(ctx.camera_detail));
    }
    if !connection.description().is_empty() {
        details.push(connection.description().to_owned());
    }
    let (mut health, state_label, mut error) = match connection {
        CameraConnectionState::Connected if ctx.preview_paused => {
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
                ctx.session_error
                    .map(bounded_droplet_text)
                    .filter(|text| !text.is_empty())
                    .unwrap_or_else(|| connection.description().to_owned()),
            ),
        ),
        CameraConnectionState::Disconnected => match ctx.camera_hardware {
            CameraHardwareState::Failed => (
                ApparatusHealth::Error,
                "Camera check failed",
                Some(bounded_droplet_text(ctx.camera_detail)),
            ),
            CameraHardwareState::Unsupported => (
                ApparatusHealth::Warning,
                "Unsupported camera",
                Some(bounded_droplet_text(ctx.camera_detail)),
            ),
            CameraHardwareState::Searching => (ApparatusHealth::Pending, "Checking camera…", None),
            CameraHardwareState::Detected => (ApparatusHealth::Ready, "Camera detected", None),
            CameraHardwareState::NotFound | CameraHardwareState::Unknown => {
                (ApparatusHealth::Unknown, "Stopped", None)
            }
        },
    };
    if error.is_none() && ctx.session_failed_camera {
        let text = ctx
            .session_error
            .map(bounded_droplet_text)
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| "Camera preview failed.".to_owned());
        error = Some(text);
        health = ApparatusHealth::Error;
    }
    ApparatusStatus {
        kind: ApparatusKind::Evk4Preview,
        name: ApparatusKind::Evk4Preview.name(),
        compact_label: ApparatusKind::Evk4Preview.compact_label(),
        state_label: state_label.to_owned(),
        health,
        detail_lines: details,
        error,
    }
}

fn piezo_contact_status(hardware: &HardwareSnapshot) -> ApparatusStatus {
    let phase = hardware.piezo_phase;
    let mut details = Vec::new();
    if let Some(port) = hardware
        .piezo_port
        .as_deref()
        .filter(|port| !port.trim().is_empty())
    {
        details.push(format!("Port {port}"));
    }
    if let Some(samples) = hardware.piezo_samples_received {
        details.push(format!(
            "{} received",
            format_count(Some(samples), CountUnit::Samples)
        ));
    }
    let (health, state_label, error) = match phase {
        Some(PiezoPhase::Streaming) => {
            if details.is_empty() {
                details.push("Piezo serial samples are streaming on the device clock.".to_owned());
            }
            (ApparatusHealth::Active, "Streaming", None)
        }
        Some(PiezoPhase::Connecting) => {
            if details.is_empty() {
                details.push("Opening the piezo serial port.".to_owned());
            }
            (ApparatusHealth::Pending, "Connecting", None)
        }
        Some(PiezoPhase::Failed) => (
            ApparatusHealth::Error,
            "Failed",
            Some(bounded_droplet_text(
                hardware
                    .piezo_message
                    .as_deref()
                    .filter(|message| !message.trim().is_empty())
                    .unwrap_or("The piezo device could not be opened."),
            )),
        ),
        Some(PiezoPhase::Absent) => (
            ApparatusHealth::Warning,
            "Not found",
            Some(bounded_droplet_text(
                hardware
                    .piezo_message
                    .as_deref()
                    .filter(|message| !message.trim().is_empty())
                    .unwrap_or(
                        "No piezo serial device is available on USB. Check the cable and dock, then reconnect.",
                    ),
            )),
        ),
        None => {
            details.push("Piezo contact diagnostics are unavailable.".to_owned());
            (ApparatusHealth::Unknown, "Unknown", None)
        }
    };
    ApparatusStatus {
        kind: ApparatusKind::PiezoContact,
        name: ApparatusKind::PiezoContact.name(),
        compact_label: ApparatusKind::PiezoContact.compact_label(),
        state_label: state_label.to_owned(),
        health,
        detail_lines: details,
        error,
    }
}

fn bench_instrument_status(
    kind: ApparatusKind,
    target_name: &str,
    summary: &str,
    setup: &InstrumentSetupState,
    display: &InstrumentDisplayState,
    darken_displays: bool,
    applying: bool,
) -> ApparatusStatus {
    let name = kind.name();
    let mut details = Vec::new();
    if !summary.trim().is_empty() {
        details.push(summary.trim().to_owned());
    }
    let setup_error = setup_issue(setup).map(|issue| match issue {
        BenchInstrumentIssue::Failed(message) => concise_instrument_message(name, &message),
        BenchInstrumentIssue::NotFound => concise_instrument_message(name, "not found on USB"),
    });
    let display_error = if darken_displays {
        instrument_display_error(name, display)
    } else {
        None
    };
    if darken_displays
        && let Some(detail) = instrument_display_detail(name, display)
        && setup_error.as_deref() != Some(detail.as_str())
        && display_error.as_deref() != Some(detail.as_str())
    {
        details.push(detail);
    }
    let has_error = setup_error.is_some() || display_error.is_some();
    let setup_failed = matches!(setup, InstrumentSetupState::Failed { .. });
    let display_failed = matches!(display, InstrumentDisplayState::Failed { .. });
    let (health, state_label, error) = if applying {
        details.push(
            "Applying the saved preset over USB. The status updates when the instrument answers."
                .to_owned(),
        );
        (ApparatusHealth::Pending, "Applying…", None)
    } else if let Some(error) = setup_error.or(display_error) {
        let health = if setup_failed || display_failed {
            ApparatusHealth::Error
        } else {
            ApparatusHealth::Warning
        };
        (health, "Unavailable", Some(error))
    } else {
        match setup {
            InstrumentSetupState::Unknown => (ApparatusHealth::Unknown, "Unknown", None),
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
    if !has_error && !applying && matches!(setup, InstrumentSetupState::Idle) {
        details.push(format!("Waiting for {target_name}."));
    }
    ApparatusStatus {
        kind,
        name,
        compact_label: kind.compact_label(),
        state_label: state_label.to_owned(),
        health,
        detail_lines: details,
        error,
    }
}

pub fn apparatus_statuses(ctx: &ApparatusContext<'_>) -> [ApparatusStatus; 4] {
    let hardware = ctx.hardware;
    let applying_wavegen = hardware
        .applying
        .is_some_and(BenchTargets::includes_wavegen);
    let applying_scope = hardware.applying.is_some_and(BenchTargets::includes_scope);
    let wavegen = if hardware.targets.includes_wavegen() {
        bench_instrument_status(
            ApparatusKind::Wavegen,
            "wavegen",
            &hardware.wavegen_summary,
            &hardware.wavegen_setup,
            &hardware.wavegen_display,
            hardware.darken_displays,
            applying_wavegen,
        )
    } else {
        ApparatusStatus {
            kind: ApparatusKind::Wavegen,
            name: ApparatusKind::Wavegen.name(),
            compact_label: ApparatusKind::Wavegen.compact_label(),
            state_label: "Not active".to_owned(),
            health: ApparatusHealth::Unknown,
            detail_lines: vec![
                hardware.wavegen_summary.trim().to_owned(),
                "Click to connect the waveform generator and apply the saved preset.".to_owned(),
            ],
            error: None,
        }
    };
    let scope = if hardware.targets.includes_scope() {
        bench_instrument_status(
            ApparatusKind::Scope,
            "scope",
            &hardware.scope_summary,
            &hardware.scope_setup,
            &hardware.scope_display,
            hardware.darken_displays,
            applying_scope,
        )
    } else {
        ApparatusStatus {
            kind: ApparatusKind::Scope,
            name: ApparatusKind::Scope.name(),
            compact_label: ApparatusKind::Scope.compact_label(),
            state_label: "Not active".to_owned(),
            health: ApparatusHealth::Unknown,
            detail_lines: vec![
                hardware.scope_summary.trim().to_owned(),
                "Click to connect the oscilloscope and apply the saved preset.".to_owned(),
            ],
            error: None,
        }
    };
    [
        evk4_preview_status(ctx),
        piezo_contact_status(hardware),
        wavegen,
        scope,
    ]
}

#[derive(Clone, Debug, PartialEq)]
pub struct NotificationFeed {
    pub command_problem: Option<CommandProblem>,
    pub preview_failure: Option<String>,
    pub bench_alert: Option<AlertState>,
    pub piezo_alert: Option<AlertState>,
    pub settings_warning: Option<String>,
}

impl Default for NotificationFeed {
    fn default() -> Self {
        Self {
            command_problem: None,
            preview_failure: None,
            bench_alert: None,
            piezo_alert: None,
            settings_warning: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optional_hardware_warnings_are_status_not_notifications() {
        assert!(!notification_is_visible(
            NotificationKind::BenchInstruments,
            AlertTone::Warning
        ));
        assert!(!notification_is_visible(
            NotificationKind::PiezoContact,
            AlertTone::Warning
        ));
        assert!(notification_is_visible(
            NotificationKind::BenchInstruments,
            AlertTone::Danger
        ));
        assert!(notification_is_visible(
            NotificationKind::PiezoContact,
            AlertTone::Danger
        ));
        assert!(notification_is_visible(
            NotificationKind::SessionError,
            AlertTone::Warning
        ));
    }

    #[test]
    fn dismissals_persist_and_optional_hardware_refresh_rearms_them() {
        let mut dismissals = NotificationDismissals::default();
        dismissals.dismiss(NotificationKind::BenchInstruments);
        dismissals.dismiss(NotificationKind::CommandProblem);
        assert!(dismissals.is_dismissed(NotificationKind::BenchInstruments));
        dismissals.clear_optional_hardware();
        assert!(!dismissals.is_dismissed(NotificationKind::BenchInstruments));
        assert!(dismissals.is_dismissed(NotificationKind::CommandProblem));
        dismissals.clear();
        assert!(!dismissals.is_dismissed(NotificationKind::CommandProblem));
    }

    #[test]
    fn command_problem_severity_and_topic_map_to_typed_alerts() {
        let recording = command_problem_alert(&CommandProblem {
            severity: NoticeSeverity::Failure,
            topic: NoticeTopic::Recording,
            message: "Recording is blocked until the bench displays are darkened.".into(),
        });
        assert_eq!(recording.tone, AlertTone::Danger);
        assert_eq!(recording.title, "Recording problem");
        assert_eq!(
            recording.message,
            "Recording is blocked until the bench displays are darkened."
        );
        let warning = command_problem_alert(&CommandProblem {
            severity: NoticeSeverity::Warning,
            topic: NoticeTopic::Recording,
            message: "Raw EVT3 saved".into(),
        });
        assert_eq!(warning.tone, AlertTone::Warning);
        assert_eq!(warning.title, "Recording needs attention");
        assert_eq!(warning.message, "Raw EVT3 saved.");
    }

    #[test]
    fn bench_issues_map_to_honest_usb_warning_and_danger_alerts() -> Result<(), String> {
        let mut hardware = HardwareSnapshot {
            targets: BenchTargets::both(),
            wavegen_setup: InstrumentSetupState::Unreachable,
            scope_setup: InstrumentSetupState::Unreachable,
            ..HardwareSnapshot::default()
        };
        let Some(missing) = bench_instrument_alert(&hardware) else {
            return Err("missing bench error was not produced".into());
        };
        if missing.tone != AlertTone::Warning
            || missing.title != "Bench instruments not connected"
            || missing.lines
                != vec![
                    "Waveform generator is not connected on USB.".to_owned(),
                    "Oscilloscope is not connected on USB.".to_owned(),
                ]
            || missing.detail.as_deref()
                != Some("Reconnect the USB hub or instrument, then choose Recheck USB.")
        {
            return Err(format!("unexpected missing bench alert {missing:?}"));
        }
        hardware.scope_setup = InstrumentSetupState::Failed {
            message: "Readback mismatch".into(),
            technical_detail: "SCPI detail".into(),
        };
        let Some(failed) = bench_instrument_alert(&hardware) else {
            return Err("failed bench error was not produced".into());
        };
        if failed.tone != AlertTone::Danger || failed.title != "Bench instruments need attention" {
            return Err(format!("unexpected failed bench alert {failed:?}"));
        }
        Ok(())
    }

    #[test]
    fn unknown_hardware_stays_unknown_in_status_droplets() {
        let hardware = HardwareSnapshot::default();
        let ctx = ApparatusContext {
            connection: CameraConnectionState::Disconnected,
            camera_hardware: CameraHardwareState::Unknown,
            camera_label: "",
            camera_detail: "",
            preview_paused: false,
            session_error: None,
            session_failed_camera: false,
            hardware: &hardware,
        };
        let [evk4, piezo, wavegen, scope] = apparatus_statuses(&ctx);
        assert_eq!(evk4.kind, ApparatusKind::Evk4Preview);
        assert_eq!(evk4.health, ApparatusHealth::Unknown);
        assert_eq!(evk4.state_label, "Stopped");
        assert_eq!(piezo.kind, ApparatusKind::PiezoContact);
        assert_eq!(piezo.health, ApparatusHealth::Unknown);
        assert_eq!(piezo.state_label, "Unknown");
        assert_eq!(wavegen.health, ApparatusHealth::Unknown);
        assert_eq!(wavegen.state_label, "Not active");
        assert_eq!(scope.health, ApparatusHealth::Unknown);
    }
}
