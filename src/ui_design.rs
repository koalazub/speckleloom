use crate::capture_protocol::Source;
use crate::process_supervisor::{Phase, Snapshot};
use crate::session_diagnostics::{DiagnosticKind, SessionDiagnostic};
use gpui::{
    Div, FontWeight, ParentElement, Pixels, SharedString, Styled, WindowAppearance, div, px, rems,
    rgb,
};

pub const DEFAULT_WIDTH: f32 = 1100.0;
pub const DEFAULT_HEIGHT: f32 = 800.0;
pub const MIN_WIDTH: f32 = 640.0;
pub const MIN_HEIGHT: f32 = 480.0;
pub const FONT_SIZE: f32 = 13.0;

pub const TITLE_TEXT_REM: f32 = 1.0625;
pub const SECTION_TEXT_REM: f32 = 0.9375;
pub const BODY_TEXT_REM: f32 = 0.8125;
pub const CAPTION_TEXT_REM: f32 = 0.6875;
pub const TITLE_LINE_HEIGHT_REM: f32 = 1.375;
pub const SECTION_LINE_HEIGHT_REM: f32 = 1.25;
pub const BODY_LINE_HEIGHT_REM: f32 = 1.125;
pub const CAPTION_LINE_HEIGHT_REM: f32 = 1.0;
pub const CONTROL_MIN_HEIGHT: f32 = 28.0;
pub const PRIMARY_CONTROL_MIN_HEIGHT: f32 = 32.0;
pub const QUIET_CONTROL_MIN_HEIGHT: f32 = 28.0;
pub const SETTINGS_ICON_TILE_SIZE: f32 = 28.0;
pub const SETTINGS_ROW_MIN_HEIGHT: f32 = 52.0;
pub const SEGMENTED_CONTROL_HEIGHT: f32 = 28.0;
pub const SWITCH_TRACK_WIDTH: f32 = 44.0;
pub const SWITCH_TRACK_HEIGHT: f32 = 26.0;
pub const SWITCH_KNOB_SIZE: f32 = 20.0;
pub const POPUP_MENU_MIN_WIDTH: f32 = 176.0;

pub const SYSTEM_FONT_FAMILY: &str = ".SystemUIFont";
pub const METRIC_FONT_SIZE: f32 = 13.0;
pub const METRIC_FONT_FAMILY: &str = "SF Mono";
pub const SPACE_SM: f32 = 8.0;
pub const SPACE_MD: f32 = 12.0;
pub const VIEWPORT_INSET: f32 = SPACE_MD;
pub const RAIL_MIN_WIDTH: f32 = 140.0;
pub const RAIL_DEFAULT_WIDTH: f32 = 280.0;
pub const COLUMN_GUTTER_WIDTH: f32 = 10.0;
pub const COLLAPSED_RAIL_WIDTH: f32 = 30.0;
pub const RAIL_DIVIDER_WIDTH: f32 = 1.0;
pub const ICON_BUTTON_MIN_SIZE: f32 = 24.0;
pub const PREVIEW_FLEX_WEIGHT: f32 = 5.0;
pub const MIN_PREVIEW_HEIGHT: f32 = 240.0;
pub const PREVIEW_PANE_BORDER: f32 = 2.0;
pub const RAIL_CONTROL_GAP: f32 = SPACE_SM;
pub const RAIL_SECTION_GAP: f32 = SPACE_MD;
pub const TIMELINE_TRACK_HEIGHT: f32 = 36.0;
pub const REPLAY_PLAY_CONTROL_WIDTH: f32 = 150.0;
pub const REPLAY_STEP_BACK_WIDTH: f32 = 104.0;
pub const REPLAY_STEP_FORWARD_WIDTH: f32 = 122.0;
pub const REPLAY_SPEED_MENU_WIDTH: f32 = 64.0;
pub const REPLAY_TIME_UNIT_MENU_WIDTH: f32 = 84.0;
pub const REPLAY_TIME_UNIT_CLOCK_WIDTH: f32 = 68.0;
pub const REPLAY_TIME_UNIT_WIDTH: f32 = 44.0;
pub const REPLAY_RATE_WIDTH: f32 = 48.0;
pub const FILTER_CHAIN_MAX_HEIGHT: f32 = 200.0;
pub const SETTINGS_PREFERRED_WIDTH_RATIO: f32 = 0.45;
pub const SETTINGS_PREFERRED_HEIGHT_RATIO: f32 = 0.8;
pub const SETTINGS_MIN_WIDTH: f32 = 420.0;
pub const SETTINGS_MIN_HEIGHT: f32 = 360.0;
pub const SETTINGS_MAX_WIDTH: f32 = 720.0;
pub const SETTINGS_MAX_HEIGHT: f32 = 820.0;
pub const MIN_SPLIT_VIEWPORT_WIDTH: f32 = 740.0;
pub const MIN_SHELL_VIEWPORT_WIDTH: f32 = MIN_SPLIT_VIEWPORT_WIDTH;
pub const MIN_SHELL_VIEWPORT_HEIGHT: f32 = MIN_PREVIEW_HEIGHT + 220.0;

pub const FONT_SIZE_REM: f32 = FONT_SIZE / 16.0;
pub const CONTROL_MIN_HEIGHT_REM: f32 = CONTROL_MIN_HEIGHT / 16.0;
pub const PRIMARY_CONTROL_MIN_HEIGHT_REM: f32 = PRIMARY_CONTROL_MIN_HEIGHT / 16.0;
pub const QUIET_CONTROL_MIN_HEIGHT_REM: f32 = QUIET_CONTROL_MIN_HEIGHT / 16.0;
pub const SETTINGS_ICON_TILE_SIZE_REM: f32 = SETTINGS_ICON_TILE_SIZE / 16.0;
pub const SETTINGS_ROW_MIN_HEIGHT_REM: f32 = SETTINGS_ROW_MIN_HEIGHT / 16.0;
pub const SEGMENTED_CONTROL_HEIGHT_REM: f32 = SEGMENTED_CONTROL_HEIGHT / 16.0;
pub const SWITCH_TRACK_WIDTH_REM: f32 = SWITCH_TRACK_WIDTH / 16.0;
pub const SWITCH_TRACK_HEIGHT_REM: f32 = SWITCH_TRACK_HEIGHT / 16.0;
pub const SWITCH_KNOB_SIZE_REM: f32 = SWITCH_KNOB_SIZE / 16.0;
pub const POPUP_MENU_MIN_WIDTH_REM: f32 = POPUP_MENU_MIN_WIDTH / 16.0;
pub const METRIC_FONT_SIZE_REM: f32 = METRIC_FONT_SIZE / 16.0;
pub const VIEWPORT_INSET_REM: f32 = VIEWPORT_INSET / 16.0;
pub const RAIL_MIN_WIDTH_REM: f32 = RAIL_MIN_WIDTH / 16.0;
pub const COLUMN_GUTTER_WIDTH_REM: f32 = COLUMN_GUTTER_WIDTH / 16.0;
pub const COLLAPSED_RAIL_WIDTH_REM: f32 = COLLAPSED_RAIL_WIDTH / 16.0;
pub const RAIL_DIVIDER_WIDTH_REM: f32 = RAIL_DIVIDER_WIDTH / 16.0;
pub const ICON_BUTTON_MIN_SIZE_REM: f32 = ICON_BUTTON_MIN_SIZE / 16.0;
pub const MIN_PREVIEW_HEIGHT_REM: f32 = MIN_PREVIEW_HEIGHT / 16.0;
pub const PREVIEW_PANE_BORDER_REM: f32 = PREVIEW_PANE_BORDER / 16.0;
pub const REPLAY_STEP_BACK_WIDTH_REM: f32 = REPLAY_STEP_BACK_WIDTH / 16.0;
pub const REPLAY_STEP_FORWARD_WIDTH_REM: f32 = REPLAY_STEP_FORWARD_WIDTH / 16.0;
pub const REPLAY_SPEED_MENU_WIDTH_REM: f32 = REPLAY_SPEED_MENU_WIDTH / 16.0;
pub const REPLAY_TIME_UNIT_MENU_WIDTH_REM: f32 = REPLAY_TIME_UNIT_MENU_WIDTH / 16.0;
pub const REPLAY_TIME_UNIT_CLOCK_WIDTH_REM: f32 = REPLAY_TIME_UNIT_CLOCK_WIDTH / 16.0;
pub const REPLAY_TIME_UNIT_WIDTH_REM: f32 = REPLAY_TIME_UNIT_WIDTH / 16.0;
pub const REPLAY_RATE_WIDTH_REM: f32 = REPLAY_RATE_WIDTH / 16.0;
pub const RAIL_CONTROL_GAP_REM: f32 = RAIL_CONTROL_GAP / 16.0;
pub const RAIL_SECTION_GAP_REM: f32 = RAIL_SECTION_GAP / 16.0;
pub const TIMELINE_TRACK_HEIGHT_REM: f32 = TIMELINE_TRACK_HEIGHT / 16.0;
pub const REPLAY_PLAY_CONTROL_WIDTH_REM: f32 = REPLAY_PLAY_CONTROL_WIDTH / 16.0;
pub const FILTER_CHAIN_MAX_HEIGHT_REM: f32 = FILTER_CHAIN_MAX_HEIGHT / 16.0;

pub fn rem_size_for_width(viewport_width: f32) -> Pixels {
    px((viewport_width / 75.0).clamp(14.0, 16.0))
}

pub fn format_binary_bytes(value: Option<u64>) -> String {
    let Some(value) = value else {
        return "Unavailable".into();
    };
    if value < 1_024 {
        return format!("{value} B");
    }
    const UNITS: [(u64, &str); 4] = [
        (1 << 10, "KiB"),
        (1 << 20, "MiB"),
        (1 << 30, "GiB"),
        (1 << 40, "TiB"),
    ];
    let mut unit_index = UNITS
        .iter()
        .rposition(|(threshold, _)| value >= *threshold)
        .unwrap_or(0);
    let mut scaled = value as f64 / UNITS[unit_index].0 as f64;
    if scaled >= 1_023.5 && unit_index + 1 < UNITS.len() {
        unit_index += 1;
        scaled = value as f64 / UNITS[unit_index].0 as f64;
    }
    if scaled >= 100.0 {
        format!("{scaled:.0} {}", UNITS[unit_index].1)
    } else {
        let text = format!("{scaled:.1}");
        let text = text.strip_suffix(".0").unwrap_or(&text);
        format!("{text} {}", UNITS[unit_index].1)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShellLayout {
    pub rails: bool,
}

pub fn shell_layout(viewport_width: f32, viewport_height: f32) -> ShellLayout {
    ShellLayout {
        rails: viewport_width >= MIN_SHELL_VIEWPORT_WIDTH
            && viewport_height > MIN_SHELL_VIEWPORT_HEIGHT,
    }
}

pub fn single_line(text: impl Into<SharedString>) -> Div {
    div()
        .min_w(rems(0.0))
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .child(text.into())
}

pub fn action_row() -> Div {
    div()
        .w_full()
        .min_w(rems(0.0))
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2()
}

pub fn icon_tile(glyph: &'static str, tint: u32) -> Div {
    div()
        .flex_none()
        .size(rems(SETTINGS_ICON_TILE_SIZE_REM))
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .bg(rgb(tint).opacity(0.16))
        .text_color(rgb(tint))
        .text_size(rems(BODY_TEXT_REM))
        .line_height(rems(BODY_LINE_HEIGHT_REM))
        .font_weight(FontWeight::SEMIBOLD)
        .child(glyph)
}

pub fn hairline(p: Palette) -> Div {
    div()
        .w_full()
        .h(rems(0.0625))
        .bg(rgb(p.border).opacity(0.55))
}

pub fn label_value_row(label: &'static str, value: String, p: Palette) -> Div {
    div()
        .w_full()
        .min_w(rems(0.0))
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            div()
                .flex_none()
                .text_size(rems(BODY_TEXT_REM))
                .line_height(rems(BODY_LINE_HEIGHT_REM))
                .text_color(rgb(p.secondary))
                .child(label),
        )
        .child(
            div()
                .min_w(rems(0.0))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .font_family(METRIC_FONT_FAMILY)
                .text_size(rems(BODY_TEXT_REM))
                .line_height(rems(BODY_LINE_HEIGHT_REM))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(p.text))
                .child(value),
        )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonTone {
    Primary,
    Secondary,
    Danger,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    pub background: u32,
    pub surface: u32,
    pub inset: u32,
    pub text: u32,
    pub secondary: u32,
    pub border: u32,
    pub control_border: u32,
    pub accent: u32,
    pub on_accent: u32,
    pub danger: u32,
    pub on_danger: u32,
    pub warning: u32,
    pub success: u32,
    pub disabled: u32,
    pub disabled_text: u32,
    pub switch_knob: u32,
    pub switch_on: u32,
}

impl Palette {
    pub fn for_appearance(appearance: WindowAppearance) -> Self {
        match appearance {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Self {
                background: 0x15171b,
                surface: 0x202329,
                inset: 0x191c21,
                text: 0xf3f4f6,
                secondary: 0xb6bdc9,
                border: 0x414750,
                control_border: 0x7c8799,
                accent: 0x9bc3ff,
                on_accent: 0x10233e,
                danger: 0xffb5b5,
                on_danger: 0x2b0b0e,
                warning: 0xfcd34d,
                success: 0x86efac,
                disabled: 0x2b3038,
                disabled_text: 0x9aa3b1,
                switch_knob: 0xffffff,
                switch_on: 0x30d158,
            },
            WindowAppearance::Light | WindowAppearance::VibrantLight => Self {
                background: 0xf1f3f6,
                surface: 0xffffff,
                inset: 0xf5f6f8,
                text: 0x19202b,
                secondary: 0x505b6c,
                border: 0xc9ced6,
                control_border: 0x7b8492,
                accent: 0x1755ac,
                on_accent: 0xffffff,
                danger: 0xa72732,
                on_danger: 0xffffff,
                warning: 0x92400e,
                success: 0x166534,
                disabled: 0xe5e8ed,
                disabled_text: 0x596476,
                switch_knob: 0xffffff,
                switch_on: 0x34c759,
            },
        }
    }
}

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
            Self::Connecting => "Opening the camera. Wait for the preview to start.",
            Self::Connected => "Preview frames update as events arrive.",
            Self::Disconnecting => "Releasing the camera. This takes a moment.",
            Self::Failed => "Check the details, then try the camera again.",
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

pub const OPEN_RECORDING_LABEL: &str = "Open Recording…";
pub const REPLAY_FROM_START_LABEL: &str = "↺ Replay from Start";
pub const LOOP_REPLAY_LABEL: &str = "↻ Loop";
pub const STOP_REPLAY_LABEL: &str = "Stop Replay";
pub const STOPPING_REPLAY_LABEL: &str = "Stopping Replay…";
pub const OPEN_RECORDING_STOPPING_REASON: &str = "Wait for the replay to stop.";
pub const OPEN_RECORDING_RECORDING_REASON: &str =
    "Stop Recording before opening another recording.";
pub const LOOP_REPLAY_FAILED_REASON: &str = "Loop is unavailable after a replay failure.";
pub const SESSION_CLOSING_REASON: &str = "The session is closing.";
pub const STOPPING_PREVIEW_REASON: &str = "Wait for the preview to stop.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionAvailability {
    Hidden,
    Enabled,
    Disabled(&'static str),
}

impl ActionAvailability {
    pub fn is_visible(self) -> bool {
        !matches!(self, Self::Hidden)
    }

    pub fn is_enabled(self) -> bool {
        matches!(self, Self::Enabled)
    }

    pub fn blocked_reason(self) -> Option<&'static str> {
        match self {
            Self::Disabled(reason) => Some(reason),
            Self::Hidden | Self::Enabled => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayStage {
    Idle,
    Loading,
    Running,
    Stopping,
    Failed,
    Completed,
}

impl ReplayStage {
    pub fn from_phase(phase: &Phase) -> Self {
        match phase {
            Phase::Idle => Self::Idle,
            Phase::Starting => Self::Loading,
            Phase::Running => Self::Running,
            Phase::Stopping => Self::Stopping,
            Phase::Error => Self::Failed,
            Phase::Completed => Self::Completed,
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, Self::Loading | Self::Running | Self::Stopping)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrimaryAction {
    StartCamera,
    StartSynthetic,
    StopPreview,
    StoppingPreview,
    OpenRecording,
    ReplayRecording,
    StopReplay,
    StoppingReplay,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShellActions {
    pub primary_action: PrimaryAction,
    pub primary_label: &'static str,
    pub primary: ActionAvailability,
    pub replay_stage: Option<ReplayStage>,
    pub open_recording: ActionAvailability,
    pub replay_restart: ActionAvailability,
    pub replay_loop: ActionAvailability,
    pub replay_loop_checked: bool,
    pub focus: ActionAvailability,
}

impl ShellActions {
    pub fn new(
        selected_source: Source,
        phase: &Phase,
        has_image: bool,
        closing: bool,
        replay_loaded: bool,
        replay_looping: bool,
    ) -> Self {
        Self::new_with_recording(
            selected_source,
            phase,
            has_image,
            closing,
            replay_loaded,
            replay_looping,
            false,
        )
    }

    pub fn new_with_recording(
        selected_source: Source,
        phase: &Phase,
        has_image: bool,
        closing: bool,
        replay_loaded: bool,
        replay_looping: bool,
        recording_active: bool,
    ) -> Self {
        let focus = if has_image && !closing {
            ActionAvailability::Enabled
        } else {
            ActionAvailability::Hidden
        };
        if selected_source == Source::Replay {
            let stage = ReplayStage::from_phase(phase);
            let (primary_action, primary_label) = match stage {
                ReplayStage::Loading | ReplayStage::Running => {
                    (PrimaryAction::StopReplay, STOP_REPLAY_LABEL)
                }
                ReplayStage::Stopping => (PrimaryAction::StoppingReplay, STOPPING_REPLAY_LABEL),
                ReplayStage::Idle | ReplayStage::Completed if replay_loaded => {
                    (PrimaryAction::ReplayRecording, REPLAY_FROM_START_LABEL)
                }
                ReplayStage::Idle | ReplayStage::Completed | ReplayStage::Failed => {
                    (PrimaryAction::OpenRecording, OPEN_RECORDING_LABEL)
                }
            };
            let open_recording = if !closing
                && (stage.is_active() || primary_action == PrimaryAction::ReplayRecording)
            {
                ActionAvailability::Enabled
            } else {
                ActionAvailability::Hidden
            };
            let replay_restart = if !closing
                && replay_loaded
                && !stage.is_active()
                && primary_action != PrimaryAction::ReplayRecording
            {
                ActionAvailability::Enabled
            } else {
                ActionAvailability::Hidden
            };
            let replay_loop = if !replay_loaded {
                ActionAvailability::Hidden
            } else if closing {
                ActionAvailability::Disabled(SESSION_CLOSING_REASON)
            } else if stage == ReplayStage::Failed {
                ActionAvailability::Disabled(LOOP_REPLAY_FAILED_REASON)
            } else if stage == ReplayStage::Stopping {
                ActionAvailability::Disabled(OPEN_RECORDING_STOPPING_REASON)
            } else {
                ActionAvailability::Enabled
            };
            let primary = if closing {
                ActionAvailability::Disabled(SESSION_CLOSING_REASON)
            } else if primary_action == PrimaryAction::StoppingReplay {
                ActionAvailability::Disabled(OPEN_RECORDING_STOPPING_REASON)
            } else {
                ActionAvailability::Enabled
            };
            Self {
                primary_action,
                primary_label,
                primary,
                replay_stage: Some(stage),
                open_recording,
                replay_restart,
                replay_loop,
                replay_loop_checked: replay_loaded && replay_looping,
                focus,
            }
        } else {
            let (primary_action, primary_label) = match phase {
                Phase::Starting | Phase::Running => (PrimaryAction::StopPreview, "Stop Preview"),
                Phase::Stopping => (PrimaryAction::StoppingPreview, "Stopping Preview…"),
                _ if selected_source == Source::Camera => {
                    (PrimaryAction::StartCamera, "Start Camera Preview")
                }
                _ => (PrimaryAction::StartSynthetic, "Start Synthetic Preview"),
            };
            let open_recording = if closing {
                ActionAvailability::Hidden
            } else if recording_active {
                ActionAvailability::Disabled(OPEN_RECORDING_RECORDING_REASON)
            } else {
                ActionAvailability::Enabled
            };
            let primary = if closing {
                ActionAvailability::Disabled(SESSION_CLOSING_REASON)
            } else if primary_action == PrimaryAction::StoppingPreview {
                ActionAvailability::Disabled(STOPPING_PREVIEW_REASON)
            } else {
                ActionAvailability::Enabled
            };
            Self {
                primary_action,
                primary_label,
                primary,
                replay_stage: None,
                open_recording,
                replay_restart: ActionAvailability::Hidden,
                replay_loop: ActionAvailability::Hidden,
                replay_loop_checked: false,
                focus,
            }
        }
    }
}

pub fn primary_action_label(source: Source, active: bool, stopping: bool) -> &'static str {
    let phase = if stopping {
        Phase::Stopping
    } else if active {
        Phase::Running
    } else {
        Phase::Idle
    };
    ShellActions::new(source, &phase, false, false, false, false).primary_label
}

pub fn source_description(source: Source) -> &'static str {
    match source {
        Source::Camera => "Preview a connected event camera. Recording stays separate.",
        Source::Synthetic => "Preview generated test events without a camera.",
        Source::Replay => "Open an MCAP or raw EVT3 recording.",
    }
}

pub fn phase_label(source: Source, phase: &Phase) -> &'static str {
    match (source == Source::Replay, phase) {
        (_, Phase::Idle) => "Ready",
        (true, Phase::Starting) => "Loading replay",
        (true, Phase::Running) => "Replaying",
        (true, Phase::Stopping) => "Stopping replay",
        (true, Phase::Completed) => "Replay finished",
        (true, Phase::Error) => "Replay failed",
        (false, Phase::Starting) => "Starting preview",
        (false, Phase::Running) => "Previewing",
        (false, Phase::Stopping) => "Stopping preview",
        (false, Phase::Completed) => "Preview stopped",
        (false, Phase::Error) => "Preview failed",
    }
}

pub fn is_wide(width: f32) -> bool {
    width >= MIN_SPLIT_VIEWPORT_WIDTH
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(color: u32) -> f64 {
        let channel = |shift: u32| {
            let value = ((color >> shift) & 255u32) as f64 / 255.0;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
    }

    fn contrast(a: u32, b: u32) -> f64 {
        let a = luminance(a);
        let b = luminance(b);
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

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
        snapshot.session_errors.push(SessionDiagnostic::from_worker(
            "camera_unavailable",
            "event camera: device not found",
        ));
        assert_eq!(
            CameraConnectionState::from_snapshot(&snapshot),
            CameraConnectionState::Disconnected
        );
        snapshot.session_errors = vec![SessionDiagnostic::from_worker(
            "camera_permission",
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
    fn appearances_map_to_the_correct_palette() {
        let light = Palette::for_appearance(WindowAppearance::Light);
        let dark = Palette::for_appearance(WindowAppearance::Dark);
        assert_ne!(light, dark);
        assert_eq!(
            light,
            Palette::for_appearance(WindowAppearance::VibrantLight)
        );
        assert_eq!(dark, Palette::for_appearance(WindowAppearance::VibrantDark));
        assert!(luminance(light.background) > luminance(dark.background));
    }

    #[test]
    fn all_text_roles_have_readable_contrast_in_both_themes() {
        for appearance in [WindowAppearance::Light, WindowAppearance::Dark] {
            let p = Palette::for_appearance(appearance);
            for background in [p.background, p.surface, p.inset] {
                for foreground in [
                    p.text,
                    p.secondary,
                    p.accent,
                    p.danger,
                    p.warning,
                    p.success,
                ] {
                    assert!(contrast(foreground, background) >= 4.5);
                }
            }
            assert!(contrast(p.on_accent, p.accent) >= 4.5);
            assert!(contrast(p.on_danger, p.danger) >= 4.5);
            assert!(contrast(p.disabled_text, p.disabled) >= 4.5);
        }
    }

    #[test]
    fn enabled_control_boundaries_have_non_text_contrast_in_both_themes() {
        for appearance in [WindowAppearance::Light, WindowAppearance::Dark] {
            let palette = Palette::for_appearance(appearance);
            for background in [palette.background, palette.surface, palette.inset] {
                let ratio = contrast(palette.control_border, background);
                assert!(ratio >= 3.0, "control-boundary contrast is {ratio:.3}:1");
            }
            assert!(contrast(palette.on_accent, palette.accent) >= 3.0);
        }
    }

    #[test]
    fn primary_action_tracks_source_and_capture_phase() {
        assert_eq!(
            primary_action_label(Source::Camera, false, false),
            "Start Camera Preview"
        );
        assert_eq!(
            primary_action_label(Source::Synthetic, false, false),
            "Start Synthetic Preview"
        );
        assert_eq!(
            primary_action_label(Source::Synthetic, true, false),
            "Stop Preview"
        );
        assert_eq!(
            primary_action_label(Source::Camera, false, true),
            "Stopping Preview…"
        );
        assert_eq!(
            primary_action_label(Source::Replay, true, false),
            "Stop Replay"
        );
        assert_eq!(
            primary_action_label(Source::Replay, false, true),
            "Stopping Replay…"
        );
        assert_eq!(
            primary_action_label(Source::Replay, false, false),
            OPEN_RECORDING_LABEL
        );
    }

    #[test]
    fn replay_without_a_recording_offers_open_from_idle_failed_and_completed() {
        for phase in [Phase::Idle, Phase::Error, Phase::Completed] {
            let actions = ShellActions::new(Source::Replay, &phase, false, false, false, false);
            assert_eq!(actions.primary_action, PrimaryAction::OpenRecording);
            assert_eq!(actions.primary_label, OPEN_RECORDING_LABEL);
            assert!(actions.primary.is_enabled());
            assert!(!actions.open_recording.is_visible());
            assert!(!actions.replay_restart.is_visible());
            assert!(!actions.replay_loop.is_visible());
            assert!(!actions.focus.is_visible());
        }
    }

    #[test]
    fn completed_replay_keeps_the_recording_and_offers_replay_from_start() {
        let actions =
            ShellActions::new(Source::Replay, &Phase::Completed, false, false, true, false);
        assert_eq!(actions.primary_action, PrimaryAction::ReplayRecording);
        assert_eq!(actions.primary_label, REPLAY_FROM_START_LABEL);
        assert!(actions.primary.is_enabled());
        assert!(actions.open_recording.is_visible());
        assert!(actions.open_recording.is_enabled());
        assert!(!actions.replay_restart.is_visible());
        assert!(actions.replay_loop.is_visible());
        assert!(actions.replay_loop.is_enabled());
        assert!(!actions.replay_loop_checked);
        assert!(!actions.focus.is_visible());
    }

    #[test]
    fn failed_replay_opens_another_recording_and_disables_loop() {
        let actions = ShellActions::new(Source::Replay, &Phase::Error, false, false, true, false);
        assert_eq!(actions.primary_action, PrimaryAction::OpenRecording);
        assert_eq!(actions.primary_label, OPEN_RECORDING_LABEL);
        assert!(actions.primary.is_enabled());
        assert!(!actions.open_recording.is_visible());
        assert!(actions.replay_restart.is_visible());
        assert!(actions.replay_restart.is_enabled());
        assert!(actions.replay_loop.is_visible());
        assert!(!actions.replay_loop.is_enabled());
        assert_eq!(
            actions.replay_loop.blocked_reason(),
            Some(LOOP_REPLAY_FAILED_REASON)
        );
    }

    #[test]
    fn replay_running_keeps_stop_primary_and_loops_until_the_worker_ends() {
        for phase in [Phase::Starting, Phase::Running] {
            let actions = ShellActions::new(Source::Replay, &phase, true, false, true, true);
            assert_eq!(actions.replay_stage, Some(ReplayStage::from_phase(&phase)));
            assert_eq!(actions.primary_action, PrimaryAction::StopReplay);
            assert_eq!(actions.primary_label, STOP_REPLAY_LABEL);
            assert!(actions.primary.is_enabled());
            assert!(actions.open_recording.is_visible());
            assert!(actions.open_recording.is_enabled());
            assert_eq!(actions.open_recording.blocked_reason(), None);
            assert!(!actions.replay_restart.is_visible());
            assert!(actions.replay_loop.is_visible());
            assert!(actions.replay_loop.is_enabled());
            assert!(actions.replay_loop_checked);
            assert!(actions.focus.is_visible());
        }
    }

    #[test]
    fn replay_stopping_disables_every_secondary_action_until_the_worker_exits() {
        let actions = ShellActions::new(Source::Replay, &Phase::Stopping, true, false, true, false);
        assert_eq!(actions.primary_action, PrimaryAction::StoppingReplay);
        assert_eq!(actions.primary_label, STOPPING_REPLAY_LABEL);
        assert!(!actions.primary.is_enabled());
        assert!(actions.open_recording.is_visible());
        assert!(actions.open_recording.is_enabled());
        assert_eq!(actions.open_recording.blocked_reason(), None);
        assert!(!actions.replay_restart.is_visible());
        assert!(actions.replay_loop.is_visible());
        assert!(!actions.replay_loop.is_enabled());
        assert_eq!(
            actions.replay_loop.blocked_reason(),
            Some(OPEN_RECORDING_STOPPING_REASON)
        );
    }

    #[test]
    fn closing_disables_the_primary_but_keeps_loop_visible_and_disabled() {
        let actions = ShellActions::new(Source::Replay, &Phase::Running, true, true, true, false);
        assert!(!actions.primary.is_enabled());
        assert_eq!(
            actions.primary.blocked_reason(),
            Some(SESSION_CLOSING_REASON)
        );
        assert!(!actions.open_recording.is_visible());
        assert!(!actions.replay_restart.is_visible());
        assert!(actions.replay_loop.is_visible());
        assert!(!actions.replay_loop.is_enabled());
        assert_eq!(
            actions.replay_loop.blocked_reason(),
            Some(SESSION_CLOSING_REASON)
        );
        assert!(!actions.focus.is_visible());
        let completed =
            ShellActions::new(Source::Replay, &Phase::Completed, false, true, true, true);
        assert_eq!(completed.primary_action, PrimaryAction::ReplayRecording);
        assert!(!completed.primary.is_enabled());
        assert!(!completed.open_recording.is_visible());
        assert!(completed.replay_loop.is_visible());
        assert!(!completed.replay_loop.is_enabled());
        let camera = ShellActions::new(Source::Camera, &Phase::Idle, false, true, false, false);
        assert!(!camera.primary.is_enabled());
        assert_eq!(camera.primary_label, "Start Camera Preview");
        assert!(!camera.open_recording.is_visible());
        assert!(!camera.focus.is_visible());
    }

    #[test]
    fn open_recording_is_available_from_every_source_without_an_active_session() {
        for source in [Source::Camera, Source::Synthetic] {
            for phase in [Phase::Idle, Phase::Completed, Phase::Error] {
                let actions = ShellActions::new(source, &phase, false, false, false, false);
                assert!(actions.open_recording.is_visible(), "{source:?} {phase:?}");
                assert!(actions.open_recording.is_enabled(), "{source:?} {phase:?}");
                assert_eq!(actions.replay_stage, None);
                assert!(!actions.replay_restart.is_visible());
                assert!(!actions.replay_loop.is_visible());
                assert!(!actions.focus.is_visible());
            }
            for phase in [Phase::Starting, Phase::Running, Phase::Stopping] {
                let actions = ShellActions::new(source, &phase, true, false, false, false);
                assert!(actions.open_recording.is_visible(), "{source:?} {phase:?}");
                assert!(actions.open_recording.is_enabled(), "{source:?} {phase:?}");
            }
            let recording = ShellActions::new_with_recording(
                source,
                &Phase::Running,
                true,
                false,
                false,
                false,
                true,
            );
            assert!(recording.open_recording.is_visible());
            assert!(!recording.open_recording.is_enabled());
            assert_eq!(
                recording.open_recording.blocked_reason(),
                Some(OPEN_RECORDING_RECORDING_REASON)
            );
        }
        for phase in [Phase::Idle, Phase::Completed, Phase::Error] {
            let actions = ShellActions::new(Source::Replay, &phase, false, false, false, false);
            assert_eq!(actions.primary_action, PrimaryAction::OpenRecording);
            assert!(actions.primary.is_enabled());
        }
    }

    #[test]
    fn binary_byte_size_scales_by_1024_with_bounded_precision() {
        assert_eq!(format_binary_bytes(None), "Unavailable");
        assert_eq!(format_binary_bytes(Some(0)), "0 B");
        assert_eq!(format_binary_bytes(Some(1)), "1 B");
        assert_eq!(format_binary_bytes(Some(1_023)), "1023 B");
        assert_eq!(format_binary_bytes(Some(1_024)), "1 KiB");
        assert_eq!(format_binary_bytes(Some(1_536)), "1.5 KiB");
        assert_eq!(format_binary_bytes(Some(10_240)), "10 KiB");
        assert_eq!(format_binary_bytes(Some(10_752)), "10.5 KiB");
        assert_eq!(format_binary_bytes(Some(102_400)), "100 KiB");
        assert_eq!(format_binary_bytes(Some(1_048_576)), "1 MiB");
        assert_eq!(format_binary_bytes(Some(1_572_864)), "1.5 MiB");
        assert_eq!(format_binary_bytes(Some((1_024 * 1_024) - 1)), "1 MiB");
        assert_eq!(format_binary_bytes(Some(1_073_741_824)), "1 GiB");
        assert_eq!(format_binary_bytes(Some(1_610_612_736)), "1.5 GiB");
        assert_eq!(format_binary_bytes(Some(1_073_741_823)), "1 GiB");
        assert_eq!(format_binary_bytes(Some(5_368_709_120)), "5 GiB");
        assert_eq!(format_binary_bytes(Some(549_755_813_888)), "512 GiB");
        assert_eq!(format_binary_bytes(Some(1_099_511_627_776)), "1 TiB");
    }

    #[test]
    fn rem_size_for_width_clamps_between_14_and_16_pixels() {
        assert_eq!(f32::from(rem_size_for_width(640.0)), 14.0);
        assert_eq!(f32::from(rem_size_for_width(1050.0)), 14.0);
        assert_eq!(f32::from(rem_size_for_width(1200.0)), 16.0);
        assert_eq!(f32::from(rem_size_for_width(2560.0)), 16.0);
    }

    #[test]
    fn shell_layout_stacks_below_the_supported_rail_width() {
        assert!(!shell_layout(640.0, 480.0).rails);
        assert!(!shell_layout(739.0, 900.0).rails);
        assert!(shell_layout(740.0, 900.0).rails);
        assert!(shell_layout(1200.0, 600.0).rails);
    }
}
