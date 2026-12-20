use rune::TextStyle;

use crate::rune_ui::palette::Palette;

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
pub const SPACE_SM_REM: f32 = SPACE_SM / 16.0;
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
pub const RAIL_DEFAULT_WIDTH_REM: f32 = RAIL_DEFAULT_WIDTH / 16.0;
pub const COLUMN_GUTTER_WIDTH_REM: f32 = COLUMN_GUTTER_WIDTH / 16.0;
pub const COLLAPSED_RAIL_WIDTH_REM: f32 = COLLAPSED_RAIL_WIDTH / 16.0;
pub const RAIL_DIVIDER_WIDTH_REM: f32 = RAIL_DIVIDER_WIDTH / 16.0;
pub const ICON_BUTTON_MIN_SIZE_REM: f32 = ICON_BUTTON_MIN_SIZE / 16.0;
pub const MIN_PREVIEW_HEIGHT_REM: f32 = MIN_PREVIEW_HEIGHT / 16.0;
pub const PREVIEW_PANE_BORDER_REM: f32 = PREVIEW_PANE_BORDER / 16.0;
pub const PREVIEW_PLAYHEAD_HEIGHT_REM: f32 = 0.25;
pub const PREVIEW_PLAYHEAD_WIDTH_REM: f32 = 8.0;
pub const PREVIEW_PLAYHEAD_RADIUS_REM: f32 = 0.125;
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
pub const BENCH_INPUT_WIDTH_REM: f32 = 8.5;
pub const STATUS_DROPLET_MIN_HEIGHT_REM: f32 = 1.875;
pub const STATUS_DROPLET_DOT_SIZE_REM: f32 = 0.5;
pub const STATUS_DROPLET_POPOVER_WIDTH_REM: f32 = 22.0;
pub const STATUS_DROPLET_POPOVER_MAX_WIDTH_REM: f32 = 24.0;
pub const STATUS_DROPLET_POPOVER_GAP_REM: f32 = 0.5;
pub const STATUS_DROPLET_PADDING_X_REM: f32 = 0.625;
pub const STATUS_DROPLET_PADDING_Y_REM: f32 = 0.375;
pub const NOTIFICATION_TRAY_WIDTH_REM: f32 = 24.0;
pub const NOTIFICATION_TRAY_MAX_HEIGHT_REM: f32 = 26.0;
pub const SPARKLINE_HEIGHT_REM: f32 = 2.75;
pub const SPARKLINE_BAR_MIN_HEIGHT_REM: f32 = 0.125;
pub const SPARKLINE_GAP_REM: f32 = 0.125;
pub const SPARKLINE_LEGEND_DOT_SIZE_REM: f32 = 0.4375;
pub const SPARKLINE_PADDING_REM: f32 = 0.125;
pub const QUANTILE_MEDIAN_HEIGHT_REM: f32 = 0.09375;
pub const METRIC_STAT_MIN_WIDTH_REM: f32 = 4.25;
pub const METRIC_STAT_VALUE_TEXT_REM: f32 = 1.0;
pub const STATUS_DROPLET_GAP_REM: f32 = 0.375;
pub const STATUS_BADGE_PADDING_X_REM: f32 = 0.375;
pub const STATUS_BADGE_PADDING_Y_REM: f32 = 0.125;
pub const NEEDLE_CANVAS_HEIGHT_REM: f32 = 13.5;
pub const NEEDLE_WAVEFORM_HEIGHT_REM: f32 = 11.5;
pub const NEEDLE_CALIBRATION_GRAPH_HEIGHT_REM: f32 = 11.0;
pub const NEEDLE_PLOT_PAD_REM: f32 = 0.75;
pub const NEEDLE_INPUT_WIDTH_REM: f32 = 8.0;
pub const NEEDLE_METRIC_ROW_GAP_REM: f32 = 0.5;
pub const NEEDLE_GRID_LINE_WIDTH_REM: f32 = 0.04;
pub const NEEDLE_FINE_STROKE_WIDTH_REM: f32 = 0.09;
pub const NEEDLE_STROKE_WIDTH_REM: f32 = 0.125;
pub const NEEDLE_MEMBRANE_STROKE_WIDTH_REM: f32 = 0.25;
pub const NEEDLE_MEMBRANE_WOBBLE_REM: f32 = 0.14;
pub const NEEDLE_RAIL_DASH_REM: f32 = 0.5;
pub const NEEDLE_RAIL_DASH_GAP_REM: f32 = 0.25;
pub const NEEDLE_ZERO_LINE_DASH_REM: f32 = 0.25;
pub const NEEDLE_ZERO_LINE_DASH_GAP_REM: f32 = 0.2;
pub const NEEDLE_BODY_RADIUS_REM: f32 = 0.25;
pub const NEEDLE_BODY_CAP_RADIUS_REM: f32 = 0.05;
pub const NEEDLE_BAND_INSET_REM: f32 = 0.25;
pub const NEEDLE_BAND_VERTICAL_INSET_REM: f32 = 0.5;
pub const NEEDLE_BAND_RADIUS_REM: f32 = 0.1;
pub const NEEDLE_SHAFT_OVERLAP_REM: f32 = 0.25;
pub const NEEDLE_BALL_MIN_RADIUS_REM: f32 = 0.3;
pub const NEEDLE_HANDLE_WIDTH_REM: f32 = 0.28;
pub const NEEDLE_HANDLE_MIN_HEIGHT_REM: f32 = 0.45;
pub const NEEDLE_HANDLE_DOT_MIN_RADIUS_REM: f32 = 0.13;
pub const NEEDLE_MARKER_MIN_RADIUS_REM: f32 = 0.16;
pub const NEEDLE_PLAYHEAD_DASH_REM: f32 = 0.35;
pub const NEEDLE_PLAYHEAD_DASH_GAP_REM: f32 = 0.2;
pub const NEEDLE_DOT_RADIUS_REM: f32 = 0.18;
pub const NEEDLE_TRACE_END_RADIUS_REM: f32 = 0.2;
pub const NEEDLE_THRESHOLD_DASH_REM: f32 = 0.3;
pub const NEEDLE_THRESHOLD_DASH_GAP_REM: f32 = 0.25;
pub const NEEDLE_CURRENT_VALUE_DASH_REM: f32 = 0.2;
pub const NEEDLE_CURRENT_VALUE_DASH_GAP_REM: f32 = 0.2;
pub const NEEDLE_CALIBRATION_DASH_REM: f32 = 0.3;
pub const NEEDLE_CALIBRATION_DASH_GAP_REM: f32 = 0.2;
pub const NEEDLE_CALIBRATION_LIMIT_DASH_REM: f32 = 0.4;
pub const NEEDLE_CALIBRATION_LIMIT_DASH_GAP_REM: f32 = 0.2;
pub const NEEDLE_CALIBRATION_LIVE_DASH_REM: f32 = 0.25;
pub const NEEDLE_CALIBRATION_LIVE_DASH_GAP_REM: f32 = 0.2;
pub const NEEDLE_LIVE_MARKER_INSET_REM: f32 = 0.25;
pub const NEEDLE_LIVE_DOT_RADIUS_REM: f32 = 0.16;
pub const NEEDLE_CALIBRATION_POINT_RADIUS_REM: f32 = 0.22;
pub const NEEDLE_CALIBRATION_HANDLE_OFFSET_REM: f32 = 0.45;
pub const NEEDLE_CALIBRATION_HANDLE_SIZE_REM: f32 = 0.9;
pub const HAIRLINE_REM: f32 = 0.0625;
pub const CONTROL_BORDER_REM: f32 = 0.125;
pub const APP_INFO_WIDTH: f32 = 480.0;
pub const APP_INFO_HEIGHT: f32 = 520.0;
pub const APP_INFO_TITLE_TEXT_REM: f32 = 1.5;
pub const APP_INFO_TITLE_LINE_HEIGHT_REM: f32 = 1.9375;
pub const APP_INFO_BODY_TEXT_REM: f32 = 0.875;
pub const APP_INFO_BODY_LINE_HEIGHT_REM: f32 = 1.3125;
pub const APP_INFO_SMALL_TEXT_REM: f32 = 0.75;
pub const APP_INFO_FINE_TEXT_REM: f32 = 0.6875;
pub const PIEZO_PLOT_PAD_REM: f32 = 0.625;
pub const PIEZO_STROKE_WIDTH_REM: f32 = 0.125;
pub const PIEZO_SELECTION_HANDLE_WIDTH_REM: f32 = 0.0625;
pub const PIEZO_ONSET_TICK_WIDTH_REM: f32 = 0.125;
pub const PIEZO_ONSET_TICK_HEIGHT_REM: f32 = 1.125;
pub const REPLAY_COMPACT_VIEWPORT_HEIGHT: f32 = 820.0;
pub const REPLAY_COMPACT_PADDING_REM: f32 = 0.375;
pub const REPLAY_COMPACT_GAP_REM: f32 = 0.125;
pub const REPLAY_ROW_VERTICAL_PADDING_REM: f32 = 0.125;
pub const REPLAY_DETAILS_LINE_HEIGHT_REM: f32 = 1.125;
pub const REPLAY_TIME_LINE_HEIGHT_REM: f32 = 1.25;
pub const REPLAY_RANGE_CLEAR_TEXT_REM: f32 = 0.625;
pub const REPLAY_ACTIVITY_BAR_MAX_HEIGHT_REM: f32 = 0.9375;
pub const REPLAY_ACTIVITY_BAR_CENTER_REM: f32 = TIMELINE_TRACK_HEIGHT_REM / 2.0;
pub const TELEMETRY_GROUP_MIN_WIDTH_REM: f32 = 15.5;
pub const TELEMETRY_DETAIL_SECTION_MIN_WIDTH_REM: f32 = 14.375;
pub const TELEMETRY_DETAIL_TEXT_MAX_HEIGHT_REM: f32 = 6.0;
pub const KEYCAP_MIN_HEIGHT_REM: f32 = 1.5;
pub const SHORTCUT_ROW_BASIS_REM: f32 = 14.0;
pub const RECOVERY_DETAILS_MAX_HEIGHT_REM: f32 = CAPTION_LINE_HEIGHT_REM * 8.0;
pub const SESSION_GUIDANCE_MAX_HEIGHT_REM: f32 = 5.5;
pub const SESSION_DIAGNOSTICS_MAX_HEIGHT_REM: f32 = 7.5;
pub const CONTEXT_INPUT_LINE_HEIGHT_REM: f32 = 1.625;
pub const CONTEXT_INPUT_UNDERLINE_THICKNESS_REM: f32 = 0.0625;
pub const CONTEXT_INPUT_CARET_WIDTH_REM: f32 = 0.125;
pub const CONTEXT_INPUT_CARET_GUTTER_REM: f32 = 0.1875;
pub const TEXT_DIAGNOSTIC_FONT_SIZE_REM: f32 = 1.5;
pub const RAIL_COLLAPSE_CONTROL_OFFSET_REM: f32 = 0.4375;
pub const COMMAND_PALETTE_WIDTH_REM: f32 = 36.0;
pub const CONTEXT_WINDOW_WIDTH_FRACTION: f32 = 0.68;
pub const CONTEXT_WINDOW_HEIGHT_FRACTION: f32 = 0.82;
pub const DEVICE_CONTROLS_WIDTH: f32 = 940.0;
pub const DEVICE_CONTROLS_HEIGHT: f32 = 780.0;
pub const DEVICE_CONTROLS_MIN_WIDTH: f32 = 620.0;
pub const DEVICE_CONTROLS_MIN_HEIGHT: f32 = 520.0;
pub const CHECKBOX_CONTROL_MIN_HEIGHT_REM: f32 = 2.5;
pub const CONTROL_HORIZONTAL_PADDING_REM: f32 = 0.75;
pub const CONTROL_VERTICAL_PADDING_REM: f32 = 0.375;
pub const VALUE_BOX_PADDING_REM: f32 = 0.5;
pub const VALUE_BOX_VERTICAL_PADDING_REM: f32 = 0.25;
pub const COMPACT_CONTROL_PADDING_REM: f32 = 0.5;
pub const SWITCH_TRACK_PADDING_REM: f32 = 0.125;
pub const RESPONSIVE_LABEL_BASIS_REM: f32 = 10.0;
pub const RESPONSIVE_VALUE_BASIS_REM: f32 = 12.0;
pub const BIAS_LABEL_BASIS_REM: f32 = 10.5;
pub const BIAS_VALUE_MIN_WIDTH_REM: f32 = 7.5;
pub const BIAS_VALUE_BASIS_REM: f32 = 10.0;
pub const BIAS_STATUS_BASIS_REM: f32 = 14.0;
pub const MASK_LABEL_BASIS_REM: f32 = 11.0;
pub const MASK_STATUS_BASIS_REM: f32 = 16.0;
pub const DEVICE_CAPTION_MAX_WIDTH_REM: f32 = 41.0;
pub const DEVICE_CANDIDATE_LIST_MAX_HEIGHT_REM: f32 = 20.0;
pub const SPACE_XS_REM: f32 = 0.25;
pub const SPACE_TIGHT_REM: f32 = 0.125;
pub const DEVICE_PAGE_PADDING_REM: f32 = 1.0;
pub const DEVICE_FOOTER_PADDING_Y_REM: f32 = 0.625;
pub const CONTEXT_PAGE_SCROLL_FRACTION: f32 = 0.8;

pub const SPACE_1_REM: f32 = 0.25;
pub const SPACE_2_REM: f32 = 0.5;
pub const SPACE_3_REM: f32 = 0.75;
pub const SPACE_4_REM: f32 = 1.0;
pub const RADIUS_SM_REM: f32 = 0.25;
pub const RADIUS_MD_REM: f32 = 0.375;
pub const RADIUS_LG_REM: f32 = 0.5;
pub const RADIUS_FULL_REM: f32 = 99.0;
pub const FONT_WEIGHT_NORMAL: f32 = 400.0;
pub const FONT_WEIGHT_MEDIUM: f32 = 500.0;
pub const FONT_WEIGHT_SEMIBOLD: f32 = 600.0;
pub const SWITCH_KNOB_TRAVEL_INSET_REM: f32 = 0.375;
pub const PLACEHOLDER_PADDING_REM: f32 = 2.0;
pub const SPARKLINE_MAX_BUCKETS: usize = 512;
pub const PLOT_GRID_MAX_LINES: usize = 64;
pub const PLOT_MAX_POINTS: usize = 4096;
pub const DASH_MAX_SEGMENTS: usize = 512;

pub const MIN_REM: f32 = 14.0;
pub const MAX_REM: f32 = 16.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiThemeMode {
    Dark,
    Light,
    System,
}

impl UiThemeMode {
    pub const fn resolve_dark(self, system_dark: bool) -> bool {
        match self {
            Self::Dark => true,
            Self::Light => false,
            Self::System => system_dark,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UiStyle {
    pub viewport_width: f32,
    pub rem_size: f32,
    pub palette: Palette,
    pub dark: bool,
    pub theme_mode: UiThemeMode,
}

pub type Ui = UiStyle;

impl UiStyle {
    pub fn rem(self, units: f32) -> f32 {
        rem(units, self.rem_size)
    }

    pub fn scale(self, units: f32) -> f32 {
        rem(units, self.rem_size)
    }

    pub fn color(self, value: u32) -> rune::Color {
        Palette::color(value)
    }

    pub fn alpha(self, value: u32, opacity: f32) -> rune::Color {
        Palette::color_with_alpha(value, opacity)
    }

    pub fn font(self, size_rem: f32, weight: f32, line_height_rem: f32, mono: bool) -> TextStyle {
        let style = TextStyle::new(self.rem(size_rem), weight).lh(self.rem(line_height_rem));
        if mono { style.mono() } else { style }
    }
}

pub fn rem_size_for_width(viewport_width: f32) -> f32 {
    (viewport_width / 75.0).clamp(MIN_REM, MAX_REM)
}

pub fn rem(units: f32, rem_size: f32) -> f32 {
    units * rem_size
}

pub fn scale(units: f32, rem_size: f32) -> f32 {
    rem(units, rem_size)
}

pub fn ui_style(viewport_width: f32, system_dark: bool, theme_mode: UiThemeMode) -> UiStyle {
    let dark = theme_mode.resolve_dark(system_dark);
    UiStyle {
        viewport_width,
        rem_size: rem_size_for_width(viewport_width),
        palette: Palette::for_dark(dark),
        dark,
        theme_mode,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rem_size_for_width_clamps_between_14_and_16() {
        assert_eq!(rem_size_for_width(640.0), 14.0);
        assert_eq!(rem_size_for_width(1050.0), 14.0);
        assert_eq!(rem_size_for_width(1125.0), 15.0);
        assert_eq!(rem_size_for_width(1200.0), 16.0);
        assert_eq!(rem_size_for_width(2560.0), 16.0);
        assert_eq!(rem(2.0, 15.0), 30.0);
        assert_eq!(scale(2.0, 15.0), 30.0);
    }

    #[test]
    fn ui_style_maps_dark_light_and_system_at_supported_widths() {
        let dark_at_laptop = ui_style(900.0, false, UiThemeMode::Dark);
        assert!(dark_at_laptop.dark);
        assert_eq!(dark_at_laptop.palette, Palette::DARK);
        assert_eq!(dark_at_laptop.rem_size, 14.0);

        let light_at_laptop = ui_style(900.0, true, UiThemeMode::Light);
        assert!(!light_at_laptop.dark);
        assert_eq!(light_at_laptop.palette, Palette::LIGHT);
        assert_eq!(light_at_laptop.rem_size, 14.0);

        let system_dark = ui_style(1600.0, true, UiThemeMode::System);
        assert!(system_dark.dark);
        assert_eq!(system_dark.palette, Palette::DARK);
        assert_eq!(system_dark.rem_size, 16.0);

        let system_light = ui_style(640.0, false, UiThemeMode::System);
        assert!(!system_light.dark);
        assert_eq!(system_light.palette, Palette::LIGHT);
        assert_eq!(system_light.rem_size, 14.0);
    }

    #[test]
    fn style_helpers_resolve_tokens_from_viewport_rem() {
        let ui = ui_style(1125.0, true, UiThemeMode::System);
        assert_eq!(ui.rem(HAIRLINE_REM), 0.9375);
        assert_eq!(ui.scale(RAIL_DEFAULT_WIDTH_REM_TEST), 15.0);
        assert_eq!(
            ui.alpha(0xffffff, 0.5),
            Palette::color_with_alpha(0xffffff, 0.5)
        );
        let font = ui.font(
            BODY_TEXT_REM,
            FONT_WEIGHT_MEDIUM,
            BODY_LINE_HEIGHT_REM,
            true,
        );
        assert_eq!(font.size, 15.0 * BODY_TEXT_REM);
        assert_eq!(font.line_px(), 15.0 * BODY_LINE_HEIGHT_REM);
    }

    const RAIL_DEFAULT_WIDTH_REM_TEST: f32 = 1.0;
}
