//! Shared deterministic layout and semantic color tokens for the GPUI view.
use crate::capture_protocol::Source;
use crate::process_supervisor::{Phase, Snapshot};
use crate::session_diagnostics::{DiagnosticKind, SessionDiagnostic};
use gpui::WindowAppearance;

pub const DEFAULT_WIDTH: f32 = 1100.0;
pub const DEFAULT_HEIGHT: f32 = 800.0;
pub const MIN_WIDTH: f32 = 640.0;
pub const MIN_HEIGHT: f32 = 480.0;
pub const FONT_SIZE: f32 = 14.0;

pub const METRIC_FONT_SIZE: f32 = 13.0;
pub const METRIC_FONT_FAMILY: &str = "Menlo";
pub const SETUP_SIDEBAR_WIDTH: f32 = 260.0;
pub const MIN_PREVIEW_COLUMN_WIDTH: f32 = 440.0;
pub const VIEWPORT_INSET: f32 = 12.0;
pub const MAIN_COLUMN_GAP: f32 = 16.0;

pub const MIN_SINGLE_ROW_TOOLBAR_WIDTH: f32 = 960.0;
pub const COMPACT_TOOLBAR_HEIGHT: f32 = 166.0;
pub const SINGLE_ROW_TOOLBAR_HEIGHT: f32 = 108.0;
pub const PREVIEW_CARD_CHROME_HEIGHT: f32 = 170.0;
pub const COMPACT_PREVIEW_CARD_CHROME_HEIGHT: f32 = 137.0;
pub const MIN_PREVIEW_HEIGHT: f32 = 96.0;
pub const MIN_TELEMETRY_SUMMARY_HEIGHT: f32 = 47.0;
pub const MIN_SESSION_STATUS_HEIGHT: f32 = 21.0;
pub const SESSION_STATUS_GAP: f32 = 12.0;
pub const MAX_PREVIEW_HEIGHT: f32 = 420.0;
pub const MIN_SPLIT_VIEWPORT_WIDTH: f32 =
    SETUP_SIDEBAR_WIDTH + MIN_PREVIEW_COLUMN_WIDTH + MAIN_COLUMN_GAP + 2.0 * VIEWPORT_INSET;
pub const MIN_SPLIT_VIEWPORT_HEIGHT: f32 = COMPACT_TOOLBAR_HEIGHT
    + PREVIEW_CARD_CHROME_HEIGHT
    + MIN_PREVIEW_HEIGHT
    + MIN_TELEMETRY_SUMMARY_HEIGHT
    + MIN_SESSION_STATUS_HEIGHT
    + SESSION_STATUS_GAP
    + 2.0 * VIEWPORT_INSET;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CaptureLayout {
    pub side_panel: bool,
    pub preview_height: f32,
    pub compact_preview: bool,
}

pub fn capture_layout(viewport_width: f32, viewport_height: f32) -> CaptureLayout {
    let side_panel =
        viewport_width >= MIN_SPLIT_VIEWPORT_WIDTH && viewport_height >= MIN_SPLIT_VIEWPORT_HEIGHT;
    let compact_preview = viewport_height < MIN_SPLIT_VIEWPORT_HEIGHT;
    let toolbar_height = if viewport_width >= MIN_SINGLE_ROW_TOOLBAR_WIDTH {
        SINGLE_ROW_TOOLBAR_HEIGHT
    } else {
        COMPACT_TOOLBAR_HEIGHT
    };
    let preview_chrome = if compact_preview {
        COMPACT_PREVIEW_CARD_CHROME_HEIGHT
    } else {
        PREVIEW_CARD_CHROME_HEIGHT
    };
    let content_width = (viewport_width - 2.0 * VIEWPORT_INSET).max(0.0);
    let preview_column_width = if side_panel {
        (content_width - SETUP_SIDEBAR_WIDTH - MAIN_COLUMN_GAP).max(0.0)
    } else {
        content_width
    };
    let available_preview_height = (viewport_height
        - toolbar_height
        - preview_chrome
        - MIN_TELEMETRY_SUMMARY_HEIGHT
        - MIN_SESSION_STATUS_HEIGHT
        - SESSION_STATUS_GAP
        - 2.0 * VIEWPORT_INSET)
        .max(MIN_PREVIEW_HEIGHT);
    let preview_height = (viewport_height * 0.42)
        .min(available_preview_height)
        .min(preview_column_width * 0.75)
        .clamp(MIN_PREVIEW_HEIGHT, MAX_PREVIEW_HEIGHT);
    CaptureLayout {
        side_panel,
        preview_height,
        compact_preview,
    }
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
    pub warning: u32,
    pub success: u32,
    pub disabled: u32,
    pub disabled_text: u32,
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
                warning: 0xfcd34d,
                success: 0x86efac,
                disabled: 0x2b3038,
                disabled_text: 0x9aa3b1,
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
                warning: 0x92400e,
                success: 0x166534,
                disabled: 0xe5e8ed,
                disabled_text: 0x596476,
            },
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
            Self::Disconnected => "○ Camera disconnected",
            Self::Connecting => "◌ Connecting camera…",
            Self::Connected => "● Camera connected",
            Self::Disconnecting => "◌ Disconnecting camera…",
            Self::Failed => "! Camera connection failed",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Disconnected => "Connect the camera over USB, then choose Connect camera.",
            Self::Connecting => "Opening the camera. Connection is not confirmed yet.",
            Self::Connected => "The camera is open. Select to view camera controls.",
            Self::Disconnecting => "Finishing the session and releasing the camera.",
            Self::Failed => "Review connection details, check USB access, then retry.",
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

pub fn primary_action_label(source: Source, active: bool, stopping: bool) -> &'static str {
    if stopping {
        if source == Source::Replay {
            "Stopping replay…"
        } else {
            "Flushing…"
        }
    } else if active {
        if source == Source::Replay {
            "Stop replay"
        } else {
            "Stop preview"
        }
    } else if source == Source::Replay {
        "Open recording for replay…"
    } else if source == Source::Camera {
        "Connect camera"
    } else {
        "Start synthetic preview"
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

pub fn primary_action_enabled(
    camera_selected: bool,
    device_available: bool,
    active: bool,
    stopping: bool,
) -> bool {
    !stopping && (active || !camera_selected || device_available)
}

pub fn is_wide(width: f32) -> bool {
    width >= MIN_SPLIT_VIEWPORT_WIDTH
}

pub fn auto_preview_enabled(disable_override: Option<&str>) -> bool {
    disable_override != Some("1")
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
            "EVK4: device not found",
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
    fn preview_height_stays_bounded_by_available_width_and_height() {
        let minimum = capture_layout(MIN_WIDTH, MIN_HEIGHT);
        let laptop = capture_layout(DEFAULT_WIDTH, DEFAULT_HEIGHT);
        let tall = capture_layout(DEFAULT_WIDTH, 1200.0);
        assert!((MIN_PREVIEW_HEIGHT..=MAX_PREVIEW_HEIGHT).contains(&minimum.preview_height));
        assert!(minimum.compact_preview);
        assert!(!laptop.compact_preview);
        assert!((laptop.preview_height - 336.0).abs() < 0.01);
        assert_eq!(tall.preview_height, MAX_PREVIEW_HEIGHT);
        assert!(capture_layout(DEFAULT_WIDTH, 360.0).preview_height < laptop.preview_height);
        let wide_short = capture_layout(1280.0, MIN_HEIGHT);
        assert!(!wide_short.side_panel);
        assert!(wide_short.compact_preview);
        assert!(wide_short.preview_height >= MIN_PREVIEW_HEIGHT);
    }

    #[test]
    fn primary_action_tracks_source_and_capture_phase() {
        assert_eq!(
            primary_action_label(Source::Camera, false, false),
            "Connect camera"
        );
        assert_eq!(
            primary_action_label(Source::Synthetic, false, false),
            "Start synthetic preview"
        );
        assert_eq!(
            primary_action_label(Source::Synthetic, true, false),
            "Stop preview"
        );
        assert_eq!(
            primary_action_label(Source::Camera, false, true),
            "Flushing…"
        );
        assert_eq!(
            primary_action_label(Source::Replay, true, false),
            "Stop replay"
        );
        assert_eq!(
            primary_action_label(Source::Replay, false, true),
            "Stopping replay…"
        );
        assert_eq!(
            primary_action_label(Source::Replay, false, false),
            "Open recording for replay…"
        );
        assert!(!primary_action_enabled(true, false, false, false));
        assert!(primary_action_enabled(false, false, false, false));
        assert!(primary_action_enabled(true, false, true, false));
        assert!(!primary_action_enabled(false, true, true, true));
    }

    #[test]
    fn split_layout_requires_both_width_and_height_content_to_fit() {
        assert!(!capture_layout(MIN_WIDTH, DEFAULT_HEIGHT).side_panel);
        assert!(!capture_layout(DEFAULT_WIDTH, MIN_SPLIT_VIEWPORT_HEIGHT - 1.0).side_panel);
        assert!(capture_layout(MIN_SPLIT_VIEWPORT_WIDTH, MIN_SPLIT_VIEWPORT_HEIGHT).side_panel);
        assert!(capture_layout(DEFAULT_WIDTH, DEFAULT_HEIGHT).side_panel);
    }

    #[test]
    fn preview_autostart_is_default_on_and_has_a_test_opt_out() {
        assert!(auto_preview_enabled(None));
        assert!(auto_preview_enabled(Some("0")));
        assert!(!auto_preview_enabled(Some("1")));
    }

    #[test]
    fn replay_labels_never_claim_recording_or_saved_output() {
        assert_eq!(phase_label(Source::Replay, &Phase::Running), "Replaying");
        assert_eq!(
            phase_label(Source::Replay, &Phase::Completed),
            "Replay finished"
        );
        assert_eq!(
            phase_label(Source::Synthetic, &Phase::Completed),
            "Preview stopped"
        );
        assert_eq!(phase_label(Source::Camera, &Phase::Running), "Previewing");
    }
}
