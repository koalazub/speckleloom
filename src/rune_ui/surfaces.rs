use rune::{Cursor, El, col, el, row};

use crate::rune_ui::style::{
    body_text, caption_semibold, caption_text, metric_value_text, mono_caption, section_semibold,
    single_line_styled, text_styled,
};
use crate::rune_ui::tokens::{
    BODY_LINE_HEIGHT_REM, BODY_TEXT_REM, CAPTION_LINE_HEIGHT_REM, CAPTION_TEXT_REM,
    CONTROL_BORDER_REM, FONT_WEIGHT_NORMAL, FONT_WEIGHT_SEMIBOLD, HAIRLINE_REM,
    KEYCAP_MIN_HEIGHT_REM, METRIC_STAT_MIN_WIDTH_REM, QUIET_CONTROL_MIN_HEIGHT_REM,
    RADIUS_FULL_REM, RADIUS_LG_REM, RADIUS_MD_REM, RADIUS_SM_REM, RAIL_CONTROL_GAP_REM,
    SETTINGS_ICON_TILE_SIZE_REM, SPACE_1_REM, SPACE_2_REM, SPACE_3_REM, SPACE_4_REM, SPACE_SM_REM,
    SPARKLINE_LEGEND_DOT_SIZE_REM, STATUS_BADGE_PADDING_X_REM, STATUS_BADGE_PADDING_Y_REM,
    UiStyle, VALUE_BOX_PADDING_REM, VALUE_BOX_VERTICAL_PADDING_REM,
};

pub fn pane_styled(
    ui: &UiStyle,
    key: impl Into<String>,
    role: &'static str,
    label: impl Into<String>,
) -> El {
    let palette = ui.palette;
    let key: String = key.into();
    col()
        .key(key)
        .role(role)
        .label(label)
        .w_full()
        .min_w(ui.rem(0.0))
        .fill(ui.color(palette.surface))
        .border(ui.rem(HAIRLINE_REM), ui.color(palette.border))
        .radius(ui.rem(RADIUS_LG_REM))
}

pub fn named_pane(
    ui: &UiStyle,
    id: impl Into<String>,
    _selector: impl Into<String>,
    label: impl Into<String>,
) -> El {
    pane_styled(ui, id, "group", label)
}

pub fn focusable_pane(ui: &UiStyle, key: impl Into<String>, label: impl Into<String>) -> El {
    let palette = ui.palette;
    pane_styled(ui, key, "group", label)
        .border(ui.rem(CONTROL_BORDER_REM), ui.color(palette.inset))
        .focusable(true)
        .focus_border(ui.color(palette.accent))
        .focus_ring(
            ui.rem(CONTROL_BORDER_REM),
            ui.rem(HAIRLINE_REM),
            ui.color(palette.accent),
        )
        .cursor(Cursor::Pointer)
}

pub fn icon_tile(ui: &UiStyle, glyph: impl Into<String>, tint: u32) -> El {
    el()
        .size(
            ui.rem(SETTINGS_ICON_TILE_SIZE_REM),
            ui.rem(SETTINGS_ICON_TILE_SIZE_REM),
        )
        .items_center()
        .justify_center()
        .radius(ui.rem(RADIUS_MD_REM))
        .fill(ui.alpha(tint, 0.16))
        .child(text_styled(
            ui,
            glyph,
            BODY_TEXT_REM,
            FONT_WEIGHT_SEMIBOLD,
            BODY_LINE_HEIGHT_REM,
            ui.color(tint),
            false,
        ))
}

pub fn action_row(ui: &UiStyle) -> El {
    row()
        .w_full()
        .min_w(ui.rem(0.0))
        .flex_wrap()
        .items_center()
        .gap(ui.rem(SPACE_2_REM))
}

pub fn hairline(ui: &UiStyle) -> El {
    let palette = ui.palette;
    el()
        .w_full()
        .h(ui.rem(HAIRLINE_REM))
        .fill(ui.alpha(palette.border, 0.55))
}

pub fn row_divider(ui: &UiStyle) -> El {
    el().px(ui.rem(SPACE_4_REM)).child(hairline(ui))
}

pub fn label_value_row(
    ui: &UiStyle,
    label: impl Into<String>,
    value: impl Into<String>,
) -> El {
    let palette = ui.palette;
    row()
        .w_full()
        .min_w(ui.rem(0.0))
        .items_center()
        .justify_between()
        .gap(ui.rem(SPACE_3_REM))
        .child(body_text(ui, label, ui.color(palette.secondary)))
        .child(single_line_styled(
            ui,
            value,
            BODY_TEXT_REM,
            crate::rune_ui::tokens::FONT_WEIGHT_MEDIUM,
            BODY_LINE_HEIGHT_REM,
            ui.color(palette.text),
            true,
        ))
}

pub fn pane_header(
    ui: &UiStyle,
    id: &'static str,
    title: impl Into<String>,
    icon: impl Into<String>,
    tint: u32,
) -> El {
    let palette = ui.palette;
    let title: String = title.into();
    row()
        .key(format!("{id}-title"))
        .role("heading")
        .level(2)
        .label(title.clone())
        .w_full()
        .min_w(ui.rem(0.0))
        .items_center()
        .gap(ui.rem(SPACE_3_REM))
        .px(ui.rem(SPACE_4_REM))
        .pt(ui.rem(SPACE_4_REM))
        .pb(ui.rem(SPACE_3_REM))
        .child(icon_tile(ui, icon, tint))
        .child(
            section_semibold(ui, title, ui.color(palette.text))
                .wrap()
                .min_w(ui.rem(0.0)),
        )
}

pub fn header(
    ui: &UiStyle,
    id: &'static str,
    title: impl Into<String>,
    icon: impl Into<String>,
    tint: u32,
) -> El {
    pane_header(ui, id, title, icon, tint)
}

pub fn titled_pane(
    ui: &UiStyle,
    id: &'static str,
    label: impl Into<String>,
    title: El,
) -> El {
    pane_styled(ui, id, "group", label)
        .gap(ui.rem(SPACE_2_REM))
        .padding(ui.rem(SPACE_3_REM))
        .child(el().px(ui.rem(SPACE_1_REM)).child(title))
}

pub fn pane_body(ui: &UiStyle) -> El {
    col()
        .w_full()
        .min_w(ui.rem(0.0))
        .px(ui.rem(SPACE_3_REM))
        .pb(ui.rem(SPACE_3_REM))
}

pub fn pane_slot(ui: &UiStyle, id: &'static str, label: impl Into<String>) -> El {
    col()
        .key(id)
        .role("group")
        .label(label)
        .w_full()
        .min_w(ui.rem(0.0))
        .min_h(ui.rem(0.0))
        .grow(1.0)
}

pub fn card(ui: &UiStyle, id: &'static str, label: impl Into<String>) -> El {
    pane_styled(ui, id, "group", label)
}

pub fn group_card(
    ui: &UiStyle,
    id: &'static str,
    title: impl Into<String>,
    icon: impl Into<String>,
    tint: u32,
) -> El {
    let title: String = title.into();
    pane_styled(ui, id, "group", title.clone()).child(pane_header(ui, id, title, icon, tint))
}

pub fn card_title(ui: &UiStyle, title: impl Into<String>) -> El {
    let palette = ui.palette;
    section_semibold(ui, title, ui.color(palette.text))
        .wrap()
        .min_w(ui.rem(0.0))
}

pub fn helper_text(ui: &UiStyle, content: impl Into<String>) -> El {
    let palette = ui.palette;
    caption_text(ui, content, ui.color(palette.secondary))
        .wrap()
        .min_w(ui.rem(0.0))
}

pub fn single_line(ui: &UiStyle, content: impl Into<String>) -> El {
    let palette = ui.palette;
    single_line_styled(
        ui,
        content,
        BODY_TEXT_REM,
        FONT_WEIGHT_NORMAL,
        BODY_LINE_HEIGHT_REM,
        ui.color(palette.text),
        false,
    )
}

pub fn value_box(
    ui: &UiStyle,
    id: &'static str,
    content: impl Into<String>,
    accented: bool,
) -> El {
    let palette = ui.palette;
    let content: String = content.into();
    let border = if accented {
        palette.accent
    } else {
        palette.border
    };
    el()
        .key(id)
        .role("label")
        .label(content.clone())
        .a11y_value(content.clone())
        .w_full()
        .min_w(ui.rem(0.0))
        .px(ui.rem(VALUE_BOX_PADDING_REM))
        .py(ui.rem(VALUE_BOX_VERTICAL_PADDING_REM))
        .border(ui.rem(HAIRLINE_REM), ui.color(border))
        .radius(ui.rem(RADIUS_MD_REM))
        .fill(ui.color(palette.inset))
        .clip_x()
        .child(single_line_styled(
            ui,
            content,
            CAPTION_TEXT_REM,
            FONT_WEIGHT_NORMAL,
            CAPTION_LINE_HEIGHT_REM,
            ui.color(palette.text),
            true,
        ))
}

pub fn keycap(ui: &UiStyle, label: impl Into<String>, highlighted: bool) -> El {
    let palette = ui.palette;
    let label: String = label.into();
    let border = if highlighted {
        palette.accent
    } else {
        palette.border
    };
    let fill = if highlighted {
        palette.accent
    } else {
        palette.surface
    };
    let text_color = if highlighted {
        palette.on_accent
    } else {
        palette.text
    };
    row()
        .label(label.clone())
        .items_center()
        .min_h(ui.rem(KEYCAP_MIN_HEIGHT_REM))
        .px(ui.rem(VALUE_BOX_PADDING_REM))
        .py(ui.rem(VALUE_BOX_VERTICAL_PADDING_REM))
        .radius(ui.rem(RADIUS_SM_REM))
        .border(ui.rem(HAIRLINE_REM), ui.color(border))
        .fill(ui.color(fill))
        .child(mono_caption(ui, label, ui.color(text_color)))
}

pub fn legend_entry(ui: &UiStyle, label: impl Into<String>, color: u32) -> El {
    let palette = ui.palette;
    row()
        .items_center()
        .gap(ui.rem(RAIL_CONTROL_GAP_REM / 2.0))
        .min_w(ui.rem(0.0))
        .child(
            el()
                .size(
                    ui.rem(SPARKLINE_LEGEND_DOT_SIZE_REM),
                    ui.rem(SPARKLINE_LEGEND_DOT_SIZE_REM),
                )
                .radius(ui.rem(RADIUS_FULL_REM))
                .fill(ui.color(color)),
        )
        .child(
            caption_text(ui, label, ui.color(palette.secondary))
                .wrap()
                .min_w(ui.rem(0.0)),
        )
}

pub fn status_badge(
    ui: &UiStyle,
    id: &'static str,
    label: impl Into<String>,
    color: u32,
) -> El {
    let label: String = label.into();
    el()
        .key(id)
        .role("status")
        .label(label.clone())
        .items_center()
        .px(ui.rem(STATUS_BADGE_PADDING_X_REM))
        .py(ui.rem(STATUS_BADGE_PADDING_Y_REM))
        .radius(ui.rem(RADIUS_FULL_REM))
        .fill(ui.alpha(color, 0.14))
        .border(ui.rem(HAIRLINE_REM), ui.alpha(color, 0.6))
        .child(caption_semibold(ui, label, ui.color(color)).nowrap())
}

pub fn status_chip(
    ui: &UiStyle,
    id: &'static str,
    label: impl Into<String>,
    description: impl Into<String>,
    color: u32,
) -> El {
    let palette = ui.palette;
    let label: String = label.into();
    row()
        .key(id)
        .role("status")
        .label(label.clone())
        .description(description)
        .min_h(ui.rem(QUIET_CONTROL_MIN_HEIGHT_REM))
        .px(ui.rem(SPACE_2_REM))
        .py(ui.rem(SPACE_1_REM))
        .items_center()
        .border(ui.rem(HAIRLINE_REM), ui.color(color))
        .radius(ui.rem(RADIUS_MD_REM))
        .fill(ui.color(palette.inset))
        .child(body_text(ui, label, ui.color(color)).nowrap())
}

pub fn metric_tile(
    ui: &UiStyle,
    id: &'static str,
    label: impl Into<String>,
    value: impl Into<String>,
) -> El {
    let palette = ui.palette;
    let label: String = label.into();
    let value: String = value.into();
    col()
        .key(id)
        .role("group")
        .label(label.clone())
        .description(value.clone())
        .grow(1.0)
        .min_w(ui.rem(METRIC_STAT_MIN_WIDTH_REM))
        .min_h(ui.rem(0.0))
        .gap(ui.rem(RAIL_CONTROL_GAP_REM))
        .px(ui.rem(SPACE_SM_REM))
        .py(ui.rem(SPACE_SM_REM))
        .radius(ui.rem(RADIUS_MD_REM))
        .border(ui.rem(HAIRLINE_REM), ui.alpha(palette.border, 0.65))
        .fill(ui.color(palette.inset))
        .child(caption_text(ui, label, ui.color(palette.secondary)).nowrap())
        .child(
            metric_value_text(ui, value, ui.color(palette.text))
                .wrap()
                .min_w(ui.rem(0.0)),
        )
}

pub fn toolbar(ui: &UiStyle, key: impl Into<String>, label: impl Into<String>) -> El {
    let palette = ui.palette;
    let key: String = key.into();
    row()
        .key(key)
        .role("toolbar")
        .label(label)
        .w_full()
        .min_w(ui.rem(0.0))
        .items_center()
        .gap(ui.rem(SPACE_2_REM))
        .px(ui.rem(SPACE_4_REM))
        .py(ui.rem(SPACE_2_REM))
        .fill(ui.color(palette.surface))
        .border(ui.rem(HAIRLINE_REM), ui.color(palette.border))
        .radius(ui.rem(RADIUS_LG_REM))
}
