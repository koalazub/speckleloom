use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    Anchor, Animation, AnimationExt, AnyElement, App, Bounds, ClickEvent, Context, Div,
    FocusHandle, FontWeight, Pixels, Role, SharedString, Stateful, Window, anchored, canvas,
    deferred, div, relative, rems, rgb,
};

use crate::ui_design::{
    self, ApparatusHealth, ApparatusStatus, BODY_LINE_HEIGHT_REM, BODY_TEXT_REM,
    CAPTION_LINE_HEIGHT_REM, CAPTION_TEXT_REM, CONTROL_BORDER_REM, HAIRLINE_REM,
    KEYCAP_MIN_HEIGHT_REM, METRIC_FONT_FAMILY, METRIC_STAT_MIN_WIDTH_REM,
    METRIC_STAT_VALUE_TEXT_REM, Palette, QUIET_CONTROL_MIN_HEIGHT_REM, RAIL_CONTROL_GAP_REM,
    SECTION_LINE_HEIGHT_REM, SECTION_TEXT_REM, SETTINGS_ICON_TILE_SIZE_REM, SPACE_SM_REM,
    STATUS_BADGE_PADDING_X_REM, STATUS_BADGE_PADDING_Y_REM, STATUS_DROPLET_DOT_SIZE_REM,
    STATUS_DROPLET_GAP_REM, STATUS_DROPLET_MIN_HEIGHT_REM, STATUS_DROPLET_PADDING_X_REM,
    STATUS_DROPLET_PADDING_Y_REM, STATUS_DROPLET_POPOVER_GAP_REM,
    STATUS_DROPLET_POPOVER_MAX_WIDTH_REM, STATUS_DROPLET_POPOVER_WIDTH_REM, VALUE_BOX_PADDING_REM,
    VALUE_BOX_VERTICAL_PADDING_REM,
};

pub(crate) fn single_line(text: impl Into<SharedString>) -> Div {
    div()
        .min_w(rems(0.0))
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .child(text.into())
}

pub(crate) fn action_row() -> Div {
    div()
        .w_full()
        .min_w(rems(0.0))
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2()
}

pub(crate) fn icon_tile(glyph: &'static str, tint: u32) -> Div {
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

pub(crate) fn hairline(p: Palette) -> Div {
    div()
        .w_full()
        .h(rems(HAIRLINE_REM))
        .bg(rgb(p.border).opacity(0.55))
}

pub(crate) fn label_value_row(label: &'static str, value: String, p: Palette) -> Div {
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

fn pane_element(
    id: gpui::ElementId,
    selector: String,
    label: gpui::SharedString,
    p: Palette,
) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || selector)
        .role(Role::Group)
        .aria_label(label)
        .w_full()
        .min_w_0()
        .flex_none()
        .flex()
        .flex_col()
        .bg(rgb(p.surface))
        .border(rems(HAIRLINE_REM))
        .border_color(rgb(p.border))
        .rounded_lg()
        .overflow_hidden()
}

pub(crate) fn pane(id: &'static str, label: &'static str, p: Palette) -> Stateful<Div> {
    pane_element(id.into(), id.to_owned(), label.into(), p)
}

pub(crate) fn named_pane(
    id: impl Into<gpui::ElementId>,
    selector: impl Into<gpui::SharedString>,
    label: impl Into<gpui::SharedString>,
    p: Palette,
) -> Stateful<Div> {
    let selector = selector.into();
    pane_element(id.into(), selector.to_string(), label.into(), p)
}

pub(crate) fn focusable_pane<V: 'static>(
    id: &'static str,
    label: &'static str,
    p: Palette,
    handle: &FocusHandle,
    cx: &Context<'_, V>,
) -> Stateful<Div> {
    let focus_handle = handle.clone();
    pane(id, label, p)
        .border(rems(CONTROL_BORDER_REM))
        .border_color(rgb(p.inset))
        .track_focus(handle)
        .focus(|style| style.border_color(rgb(p.accent)))
        .cursor_pointer()
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(move |_, _, window, cx| {
                window.focus(&focus_handle, cx);
            }),
        )
}

pub(crate) fn pane_header(
    id: &'static str,
    title: &'static str,
    icon: &'static str,
    tint: u32,
) -> Stateful<Div> {
    div()
        .id(gpui::ElementId::Name(format!("{id}-title").into()))
        .role(Role::Heading)
        .aria_level(2)
        .aria_label(title)
        .w_full()
        .min_w_0()
        .flex()
        .items_center()
        .gap_3()
        .px_4()
        .pt_4()
        .pb_3()
        .child(icon_tile(icon, tint))
        .child(
            div()
                .min_w_0()
                .text_size(rems(SECTION_TEXT_REM))
                .line_height(rems(SECTION_LINE_HEIGHT_REM))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
}

pub(crate) fn titled_pane(
    id: &'static str,
    label: &'static str,
    title: impl IntoElement,
    p: Palette,
) -> Stateful<Div> {
    pane(id, label, p)
        .gap_2()
        .p_3()
        .child(div().px_1().child(title))
}

pub(crate) fn pane_body() -> Div {
    div().w_full().min_w_0().flex().flex_col().px_3().pb_3()
}

pub(crate) fn group_card(
    id: &'static str,
    title: &'static str,
    icon: &'static str,
    tint: u32,
    p: Palette,
) -> Stateful<Div> {
    pane(id, title, p)
        .flex_none()
        .child(pane_header(id, title, icon, tint))
}

pub(crate) fn helper_text(text: impl Into<SharedString>, p: Palette) -> Div {
    div()
        .text_size(rems(CAPTION_TEXT_REM))
        .line_height(rems(CAPTION_LINE_HEIGHT_REM))
        .text_color(rgb(p.secondary))
        .child(text.into())
}

pub(crate) fn card_title(title: impl Into<SharedString>) -> Div {
    div()
        .flex_none()
        .whitespace_normal()
        .min_w_0()
        .text_size(rems(SECTION_TEXT_REM))
        .line_height(rems(SECTION_LINE_HEIGHT_REM))
        .font_weight(FontWeight::SEMIBOLD)
        .child(title.into())
}

pub(crate) fn value_box(
    id: impl Into<SharedString>,
    text: impl Into<SharedString>,
    accented: bool,
    p: Palette,
) -> Stateful<Div> {
    let id = id.into();
    let text = text.into();
    let debug_id = id.to_string();
    let aria_value = text.clone();
    super::scroll::contain_scroll_propagation(
        div()
            .id(gpui::ElementId::Name(id))
            .debug_selector(move || format!("{debug_id}-value"))
            .role(Role::Label)
            .aria_label(aria_value.clone())
            .aria_value(aria_value)
            .w_full()
            .min_w_0()
            .px(rems(VALUE_BOX_PADDING_REM))
            .py(rems(VALUE_BOX_VERTICAL_PADDING_REM))
            .border(rems(HAIRLINE_REM))
            .border_color(rgb(if accented { p.accent } else { p.border }))
            .rounded_md()
            .bg(rgb(p.inset))
            .overflow_x_scroll()
            .child(
                div()
                    .whitespace_nowrap()
                    .font_family(METRIC_FONT_FAMILY)
                    .text_size(rems(CAPTION_TEXT_REM))
                    .line_height(rems(CAPTION_LINE_HEIGHT_REM))
                    .child(text),
            ),
    )
}

pub(crate) fn keycap(label: impl Into<SharedString>, highlighted: bool, p: Palette) -> Div {
    div()
        .min_h(rems(KEYCAP_MIN_HEIGHT_REM))
        .px(rems(VALUE_BOX_PADDING_REM))
        .py(rems(VALUE_BOX_VERTICAL_PADDING_REM))
        .flex()
        .items_center()
        .rounded_sm()
        .border(rems(HAIRLINE_REM))
        .border_color(rgb(if highlighted { p.accent } else { p.border }))
        .bg(rgb(if highlighted { p.accent } else { p.surface }))
        .font_family(METRIC_FONT_FAMILY)
        .text_size(rems(CAPTION_TEXT_REM))
        .line_height(rems(CAPTION_LINE_HEIGHT_REM))
        .text_color(rgb(if highlighted { p.on_accent } else { p.text }))
        .child(label.into())
}

pub(crate) fn legend_entry(label: impl Into<SharedString>, color: u32, p: Palette) -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(rems(RAIL_CONTROL_GAP_REM / 2.0))
        .min_w_0()
        .child(
            div()
                .flex_none()
                .size(rems(ui_design::SPARKLINE_LEGEND_DOT_SIZE_REM))
                .rounded_full()
                .bg(rgb(color)),
        )
        .child(
            div()
                .min_w_0()
                .whitespace_normal()
                .text_size(rems(CAPTION_TEXT_REM))
                .line_height(rems(CAPTION_LINE_HEIGHT_REM))
                .text_color(rgb(p.secondary))
                .child(label.into()),
        )
}

pub(crate) fn status_badge(
    id: &'static str,
    label: impl Into<SharedString>,
    color: u32,
) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .role(Role::Status)
        .flex_none()
        .px(rems(STATUS_BADGE_PADDING_X_REM))
        .py(rems(STATUS_BADGE_PADDING_Y_REM))
        .rounded_full()
        .bg(rgb(color).opacity(0.14))
        .border(rems(HAIRLINE_REM))
        .border_color(rgb(color).opacity(0.6))
        .text_size(rems(CAPTION_TEXT_REM))
        .line_height(rems(CAPTION_LINE_HEIGHT_REM))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(color))
        .child(label.into())
}

pub(crate) fn status_chip(
    id: &'static str,
    label: impl Into<SharedString>,
    description: impl Into<SharedString>,
    color: u32,
    p: Palette,
) -> Stateful<Div> {
    let label = label.into();
    div()
        .id(id)
        .debug_selector(move || id.to_string())
        .role(Role::Status)
        .aria_label(label.clone())
        .aria_description(description)
        .min_h(rems(QUIET_CONTROL_MIN_HEIGHT_REM))
        .px_2()
        .py_1()
        .flex()
        .items_center()
        .border(rems(HAIRLINE_REM))
        .border_color(rgb(color))
        .rounded_md()
        .bg(rgb(p.inset))
        .text_color(rgb(color))
        .child(label)
}

pub(crate) fn row_divider(p: Palette) -> Div {
    div().px_4().child(hairline(p))
}

pub(crate) fn pane_slot(id: &'static str, label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .role(Role::Group)
        .aria_label(label)
        .relative()
        .w_full()
        .min_w_0()
        .min_h(rems(0.0))
        .flex()
        .flex_col()
        .flex_1()
}

pub(crate) fn metric_tile(
    id: &'static str,
    label: &'static str,
    value: impl Into<SharedString>,
    p: Palette,
) -> Stateful<Div> {
    let value = value.into();
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .role(Role::Group)
        .aria_label(label)
        .aria_description(value.clone())
        .flex_1()
        .min_w(rems(METRIC_STAT_MIN_WIDTH_REM))
        .min_h_0()
        .flex()
        .flex_col()
        .gap(rems(RAIL_CONTROL_GAP_REM))
        .px(rems(SPACE_SM_REM))
        .py(rems(SPACE_SM_REM))
        .rounded_md()
        .border(rems(HAIRLINE_REM))
        .border_color(rgb(p.border).opacity(0.65))
        .bg(rgb(p.inset))
        .child(
            div()
                .text_size(rems(CAPTION_TEXT_REM))
                .line_height(rems(CAPTION_LINE_HEIGHT_REM))
                .text_color(rgb(p.secondary))
                .child(label),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .whitespace_normal()
                .font_family(METRIC_FONT_FAMILY)
                .text_size(rems(METRIC_STAT_VALUE_TEXT_REM))
                .line_height(rems(BODY_LINE_HEIGHT_REM))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(p.text))
                .child(value),
        )
}

fn status_droplet_popover_content(
    status: &ApparatusStatus,
    action_hint: &'static str,
    color: u32,
    p: Palette,
) -> Stateful<Div> {
    let popover_id = format!("{}-popover", status.kind.debug_id());
    let popover_selector = popover_id.clone();
    div()
        .id(gpui::ElementId::Name(popover_id.into()))
        .debug_selector(move || popover_selector.clone())
        .role(Role::Tooltip)
        .aria_label(format!("{} details", status.name))
        .aria_description(status.description())
        .w(rems(STATUS_DROPLET_POPOVER_WIDTH_REM))
        .max_w(rems(STATUS_DROPLET_POPOVER_MAX_WIDTH_REM))
        .min_w_0()
        .flex()
        .flex_col()
        .gap(rems(STATUS_DROPLET_GAP_REM))
        .p_3()
        .rounded_lg()
        .border(rems(HAIRLINE_REM))
        .border_color(rgb(color).opacity(0.65))
        .bg(rgb(p.surface))
        .text_color(rgb(p.text))
        .child(
            div()
                .w_full()
                .min_w_0()
                .whitespace_normal()
                .text_size(rems(CAPTION_TEXT_REM))
                .line_height(rems(CAPTION_LINE_HEIGHT_REM))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(color))
                .child(status.name),
        )
        .children(status.detail_lines.iter().cloned().map(|detail| {
            div()
                .w_full()
                .min_w_0()
                .whitespace_normal()
                .text_size(rems(CAPTION_TEXT_REM))
                .line_height(rems(CAPTION_LINE_HEIGHT_REM))
                .text_color(rgb(p.secondary))
                .child(detail)
        }))
        .when_some(status.error.clone(), |column, error| {
            let error_selector = format!("{}-error", status.kind.debug_id());
            let error_debug_selector = error_selector.clone();
            column.child(
                div()
                    .id(gpui::ElementId::Name(error_selector.into()))
                    .debug_selector(move || error_debug_selector.clone())
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(rems(CAPTION_TEXT_REM))
                    .line_height(rems(CAPTION_LINE_HEIGHT_REM))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(color))
                    .child(error),
            )
        })
        .when(!action_hint.is_empty(), |column| {
            column.child(
                div()
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(rems(CAPTION_TEXT_REM))
                    .line_height(rems(CAPTION_LINE_HEIGHT_REM))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(p.accent))
                    .child(action_hint),
            )
        })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn status_droplet<V: 'static>(
    status: &ApparatusStatus,
    hovered: bool,
    anchor_bounds: Option<Bounds<Pixels>>,
    p: Palette,
    enabled: bool,
    action_hint: &'static str,
    action: impl Fn(&mut V, &mut Context<'_, V>) + 'static,
    on_hover: impl Fn(&bool, &mut Window, &mut App) + 'static,
    on_bounds: impl Fn(Bounds<Pixels>) + 'static,
    cx: &Context<'_, V>,
) -> AnyElement {
    let urgent = status.health.is_urgent() || status.error.is_some();
    let color = status.health.color(p);
    let dot = div()
        .flex_none()
        .size(rems(STATUS_DROPLET_DOT_SIZE_REM))
        .rounded_full()
        .bg(rgb(color));
    let dot = if matches!(
        status.health,
        ApparatusHealth::Pending | ApparatusHealth::Warning | ApparatusHealth::Error
    ) {
        dot.with_animation(
            ("status-droplet-pulse", status.kind.index()),
            Animation::new(Duration::from_millis(1_100))
                .repeat_synced()
                .with_max_fps(12.0),
            |dot, delta| {
                let pulse = 0.35 + 0.65 * (delta * std::f32::consts::PI).sin().max(0.0);
                dot.opacity(pulse)
            },
        )
        .into_any_element()
    } else {
        dot.into_any_element()
    };
    let header = div()
        .w_full()
        .min_w_0()
        .flex()
        .items_center()
        .justify_between()
        .gap(rems(STATUS_DROPLET_GAP_REM))
        .child(
            div()
                .min_w_0()
                .flex()
                .items_center()
                .gap(rems(STATUS_DROPLET_GAP_REM))
                .child(dot)
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(rems(BODY_TEXT_REM))
                        .line_height(rems(BODY_LINE_HEIGHT_REM))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.text))
                        .child(status.compact_label),
                ),
        )
        .child(
            div()
                .flex_none()
                .whitespace_nowrap()
                .text_size(rems(CAPTION_TEXT_REM))
                .line_height(rems(CAPTION_LINE_HEIGHT_REM))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(color))
                .child(status.state_label.clone()),
        );
    let description = if action_hint.is_empty() {
        status.description()
    } else {
        format!("{} {}", status.description(), action_hint)
    };
    let click = cx.listener(move |this, _: &ClickEvent, _, cx| {
        if enabled {
            action(this, cx);
        }
    });
    let mut droplet = div()
        .id(status.kind.debug_id())
        .debug_selector(move || status.kind.debug_id().to_owned())
        .role(if enabled { Role::Button } else { Role::Status })
        .aria_label(status.aria_label())
        .aria_description(description)
        .when(enabled, |droplet| {
            droplet
                .tab_index(0)
                .tab_stop(true)
                .aria_keyshortcuts("Enter Space")
                .focus_visible(|style| style.border_color(rgb(p.accent)))
        })
        .relative()
        .w_full()
        .min_w_0()
        .min_h(rems(STATUS_DROPLET_MIN_HEIGHT_REM))
        .px(rems(STATUS_DROPLET_PADDING_X_REM))
        .py(rems(STATUS_DROPLET_PADDING_Y_REM))
        .flex()
        .flex_row()
        .items_center()
        .justify_start()
        .gap(rems(STATUS_DROPLET_GAP_REM))
        .rounded_lg()
        .border(rems(if status.health == ApparatusHealth::Error {
            CONTROL_BORDER_REM
        } else {
            HAIRLINE_REM
        }))
        .border_color(rgb(color).opacity(if hovered {
            0.85
        } else if urgent {
            0.65
        } else {
            0.4
        }))
        .bg(rgb(p.surface).opacity(if hovered { 0.96 } else { 0.82 }))
        .text_color(rgb(p.text))
        .when(enabled, |droplet| {
            droplet
                .cursor_pointer()
                .hover(|style| {
                    style
                        .border_color(rgb(color))
                        .bg(rgb(p.surface).opacity(0.96))
                })
                .on_click(click)
        })
        .child(header)
        .child(
            canvas(|_, _, _| {}, move |bounds, _, _, _| on_bounds(bounds))
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
        )
        .on_hover(on_hover);
    if hovered {
        let popover = status_droplet_popover_content(status, action_hint, color, p);
        let gap = rems(STATUS_DROPLET_POPOVER_GAP_REM);
        let open_left = status.kind.index() % 2 == 1;
        let positioned = match anchor_bounds {
            Some(anchor) if open_left => deferred(
                anchored()
                    .anchor(Anchor::TopRight)
                    .attach(anchor, Anchor::TopLeft)
                    .child(div().pr(gap).child(popover)),
            )
            .with_priority(100)
            .into_any_element(),
            Some(anchor) => deferred(
                anchored()
                    .anchor(Anchor::TopLeft)
                    .attach(anchor, Anchor::TopRight)
                    .child(div().pl(gap).child(popover)),
            )
            .with_priority(100)
            .into_any_element(),
            None if open_left => deferred(
                div()
                    .absolute()
                    .top_0()
                    .right(relative(1.0))
                    .pr(gap)
                    .child(popover),
            )
            .with_priority(100)
            .into_any_element(),
            None => deferred(
                div()
                    .absolute()
                    .top_0()
                    .left(relative(1.0))
                    .pl(gap)
                    .child(popover),
            )
            .with_priority(100)
            .into_any_element(),
        };
        droplet = droplet.child(positioned);
    }
    droplet.into_any_element()
}
