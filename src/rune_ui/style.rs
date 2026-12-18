use rune::{Color, El, text};

use crate::rune_ui::tokens::{
    BODY_LINE_HEIGHT_REM, BODY_TEXT_REM, CAPTION_LINE_HEIGHT_REM, CAPTION_TEXT_REM,
    CONTROL_BORDER_REM, FONT_WEIGHT_MEDIUM, FONT_WEIGHT_NORMAL, FONT_WEIGHT_SEMIBOLD, HAIRLINE_REM,
    METRIC_STAT_VALUE_TEXT_REM, SECTION_LINE_HEIGHT_REM, SECTION_TEXT_REM, UiStyle,
};

pub(crate) fn text_styled(
    ui: &UiStyle,
    content: impl Into<String>,
    size_rem: f32,
    weight: f32,
    line_height_rem: f32,
    color: Color,
    mono: bool,
) -> El {
    text(content.into())
        .font(ui.font(size_rem, weight, line_height_rem, mono))
        .color(color)
}

pub(crate) fn single_line_styled(
    ui: &UiStyle,
    content: impl Into<String>,
    size_rem: f32,
    weight: f32,
    line_height_rem: f32,
    color: Color,
    mono: bool,
) -> El {
    text_styled(ui, content, size_rem, weight, line_height_rem, color, mono)
        .truncate()
        .min_w(ui.rem(0.0))
}

pub(crate) fn body_text(ui: &UiStyle, content: impl Into<String>, color: Color) -> El {
    text_styled(
        ui,
        content,
        BODY_TEXT_REM,
        FONT_WEIGHT_NORMAL,
        BODY_LINE_HEIGHT_REM,
        color,
        false,
    )
}

pub(crate) fn body_medium(ui: &UiStyle, content: impl Into<String>, color: Color) -> El {
    text_styled(
        ui,
        content,
        BODY_TEXT_REM,
        FONT_WEIGHT_MEDIUM,
        BODY_LINE_HEIGHT_REM,
        color,
        false,
    )
}

pub(crate) fn body_semibold(ui: &UiStyle, content: impl Into<String>, color: Color) -> El {
    text_styled(
        ui,
        content,
        BODY_TEXT_REM,
        FONT_WEIGHT_SEMIBOLD,
        BODY_LINE_HEIGHT_REM,
        color,
        false,
    )
}

pub(crate) fn caption_text(ui: &UiStyle, content: impl Into<String>, color: Color) -> El {
    text_styled(
        ui,
        content,
        CAPTION_TEXT_REM,
        FONT_WEIGHT_NORMAL,
        CAPTION_LINE_HEIGHT_REM,
        color,
        false,
    )
}

pub(crate) fn caption_medium(ui: &UiStyle, content: impl Into<String>, color: Color) -> El {
    text_styled(
        ui,
        content,
        CAPTION_TEXT_REM,
        FONT_WEIGHT_MEDIUM,
        CAPTION_LINE_HEIGHT_REM,
        color,
        false,
    )
}

pub(crate) fn caption_semibold(ui: &UiStyle, content: impl Into<String>, color: Color) -> El {
    text_styled(
        ui,
        content,
        CAPTION_TEXT_REM,
        FONT_WEIGHT_SEMIBOLD,
        CAPTION_LINE_HEIGHT_REM,
        color,
        false,
    )
}

pub(crate) fn mono_caption(ui: &UiStyle, content: impl Into<String>, color: Color) -> El {
    text_styled(
        ui,
        content,
        CAPTION_TEXT_REM,
        FONT_WEIGHT_NORMAL,
        CAPTION_LINE_HEIGHT_REM,
        color,
        true,
    )
}

pub(crate) fn section_semibold(ui: &UiStyle, content: impl Into<String>, color: Color) -> El {
    text_styled(
        ui,
        content,
        SECTION_TEXT_REM,
        FONT_WEIGHT_SEMIBOLD,
        SECTION_LINE_HEIGHT_REM,
        color,
        false,
    )
}

pub(crate) fn metric_value_text(ui: &UiStyle, content: impl Into<String>, color: Color) -> El {
    text_styled(
        ui,
        content,
        METRIC_STAT_VALUE_TEXT_REM,
        FONT_WEIGHT_SEMIBOLD,
        BODY_LINE_HEIGHT_REM,
        color,
        true,
    )
}

pub(crate) fn focus_control(ui: &UiStyle, element: El, focus_color: Color, enabled: bool) -> El {
    if enabled {
        element
            .focusable(true)
            .focus_border(focus_color)
            .focus_ring(
                ui.rem(CONTROL_BORDER_REM),
                ui.rem(HAIRLINE_REM),
                focus_color,
            )
    } else {
        element.focusable(false)
    }
}
