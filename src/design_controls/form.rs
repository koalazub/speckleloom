use gpui::prelude::*;
use gpui::{
    App, ClickEvent, Context, Div, ElementId, FontWeight, Role, SharedString, Stateful, Window,
    div, rems, rgb,
};

use crate::ui_design::{
    self, BODY_LINE_HEIGHT_REM, BODY_TEXT_REM, CAPTION_LINE_HEIGHT_REM, CAPTION_TEXT_REM,
    CHECKBOX_CONTROL_MIN_HEIGHT_REM, CONTROL_HORIZONTAL_PADDING_REM, CONTROL_MIN_HEIGHT_REM,
    CONTROL_VERTICAL_PADDING_REM, HAIRLINE_REM, Palette, SEGMENTED_CONTROL_HEIGHT_REM,
    SETTINGS_ROW_MIN_HEIGHT_REM, SWITCH_KNOB_SIZE_REM, SWITCH_TRACK_HEIGHT_REM,
    SWITCH_TRACK_PADDING_REM, SWITCH_TRACK_WIDTH_REM,
};

use super::surface::{icon_tile, single_line};

pub(crate) fn labelled_row(
    icon: &'static str,
    tint: u32,
    label: &'static str,
    detail: Option<String>,
    p: Palette,
    control: impl IntoElement,
) -> Div {
    let label_selector = format!("labelled-row-label-{}", label.replace(' ', "-"));
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_4()
        .px_4()
        .py_3()
        .min_h(rems(SETTINGS_ROW_MIN_HEIGHT_REM))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap_3()
                .child(icon_tile(icon, tint))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .id(gpui::ElementId::Name(label_selector.clone().into()))
                                .debug_selector(move || label_selector.clone())
                                .min_w_0()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(p.text))
                                .child(label),
                        )
                        .when_some(detail, |column, detail| {
                            column.child(
                                div()
                                    .min_w_0()
                                    .text_size(rems(CAPTION_TEXT_REM))
                                    .line_height(rems(CAPTION_LINE_HEIGHT_REM))
                                    .text_color(rgb(p.secondary))
                                    .child(detail),
                            )
                        }),
                ),
        )
        .child(div().flex_none().ml_auto().child(control))
}

pub(crate) fn toggle_tile(
    icon: &'static str,
    tint: u32,
    label: &'static str,
    p: Palette,
    control: impl IntoElement,
) -> Div {
    let label_selector = format!("labelled-row-label-{}", label.replace(' ', "-"));
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .rounded_md()
        .border(rems(HAIRLINE_REM))
        .border_color(rgb(p.border))
        .bg(rgb(p.surface))
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(icon_tile(icon, tint))
                .child(div().flex_none().child(control)),
        )
        .child(
            div()
                .id(gpui::ElementId::Name(label_selector.clone().into()))
                .debug_selector(move || label_selector.clone())
                .min_w_0()
                .whitespace_normal()
                .text_size(rems(CAPTION_TEXT_REM))
                .line_height(rems(CAPTION_LINE_HEIGHT_REM))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(p.text))
                .child(label),
        )
}

pub(crate) fn segmented_choice<V: 'static>(
    id: &'static str,
    label: String,
    description: String,
    p: Palette,
    selected: bool,
    action: impl Fn(&mut V, &mut Context<'_, V>) + 'static,
    cx: &Context<'_, V>,
) -> Stateful<Div> {
    let click = cx.listener(move |this, _: &ClickEvent, _, cx| action(this, cx));
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .tab_index(0)
        .tab_stop(true)
        .role(Role::RadioButton)
        .aria_label(label.clone())
        .aria_description(description)
        .aria_keyshortcuts("Enter Space")
        .aria_selected(selected)
        .focus_visible(|style| style.border_color(rgb(p.accent)))
        .flex()
        .items_center()
        .justify_center()
        .min_h(rems(SEGMENTED_CONTROL_HEIGHT_REM))
        .px_3()
        .rounded_sm()
        .border(rems(HAIRLINE_REM))
        .border_color(rgb(if selected { p.border } else { p.inset }))
        .bg(rgb(if selected { p.surface } else { p.inset }))
        .text_color(rgb(if selected { p.text } else { p.secondary }))
        .font_weight(if selected {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::NORMAL
        })
        .cursor_pointer()
        .child(label)
        .on_click(click)
}

pub(crate) fn segmented_control(
    id: &'static str,
    label: &'static str,
    p: Palette,
    segments: Vec<Stateful<Div>>,
) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .role(Role::RadioGroup)
        .aria_label(label.to_owned())
        .flex_none()
        .flex()
        .items_center()
        .gap_1()
        .p_1()
        .rounded_md()
        .border(rems(HAIRLINE_REM))
        .border_color(rgb(p.border))
        .bg(rgb(p.inset))
        .children(segments)
}

pub(crate) fn toggle_switch<V: 'static>(
    id: &'static str,
    label: &'static str,
    description: &'static str,
    p: Palette,
    selected: bool,
    action: impl Fn(&mut V, &mut Context<'_, V>) + 'static,
    cx: &Context<'_, V>,
) -> Stateful<Div> {
    let click = cx.listener(move |this, _: &ClickEvent, _, cx| action(this, cx));
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .tab_index(0)
        .tab_stop(true)
        .role(Role::CheckBox)
        .aria_label(label.to_owned())
        .aria_description(description.to_owned())
        .aria_keyshortcuts("Enter Space")
        .aria_toggled(if selected {
            gpui::Toggled::True
        } else {
            gpui::Toggled::False
        })
        .focus_visible(|style| style.border_color(rgb(p.accent)))
        .flex_none()
        .size(rems(SWITCH_TRACK_WIDTH_REM))
        .h(rems(SWITCH_TRACK_HEIGHT_REM))
        .flex()
        .items_center()
        .px(rems(SWITCH_TRACK_PADDING_REM))
        .rounded_full()
        .border(rems(HAIRLINE_REM))
        .border_color(rgb(if selected {
            p.switch_on
        } else {
            p.control_border
        }))
        .bg(rgb(if selected { p.switch_on } else { p.disabled }))
        .cursor_pointer()
        .child(
            div()
                .flex_none()
                .size(rems(SWITCH_KNOB_SIZE_REM))
                .rounded_full()
                .bg(rgb(p.switch_knob))
                .when(selected, |knob| {
                    knob.ml(rems(SWITCH_TRACK_WIDTH_REM - SWITCH_KNOB_SIZE_REM - 0.375))
                }),
        )
        .on_click(click)
}

pub(crate) fn popup_menu_button<V: 'static>(
    id: &'static str,
    label: String,
    description: String,
    open: bool,
    p: Palette,
    action: impl Fn(&mut V, &mut Context<'_, V>) + 'static,
    cx: &Context<'_, V>,
) -> Stateful<Div> {
    let click = cx.listener(move |this, _: &ClickEvent, _, cx| action(this, cx));
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .tab_index(0)
        .tab_stop(true)
        .role(Role::Button)
        .aria_label(format!("{label}, open choices"))
        .aria_description(description)
        .aria_keyshortcuts("Enter Space")
        .aria_expanded(open)
        .focus_visible(|style| style.border_color(rgb(p.accent)))
        .flex_none()
        .min_w(rems(ui_design::POPUP_MENU_MIN_WIDTH_REM))
        .min_h(rems(CONTROL_MIN_HEIGHT_REM))
        .px_3()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .rounded_md()
        .border(rems(HAIRLINE_REM))
        .border_color(rgb(p.border))
        .bg(rgb(p.surface))
        .text_color(rgb(p.text))
        .cursor_pointer()
        .child(label)
        .child(
            div()
                .flex_none()
                .text_color(rgb(p.secondary))
                .child(if open { "▴" } else { "▾" }),
        )
        .on_click(click)
}

pub(crate) struct PopupMenuItemSpec {
    pub id: &'static str,
    pub label: String,
    pub detail: String,
    pub aria_description: String,
    pub selected: bool,
}

pub(crate) fn popup_menu_item<V: 'static>(
    spec: PopupMenuItemSpec,
    p: Palette,
    action: impl Fn(&mut V, &mut Context<'_, V>) + 'static,
    cx: &Context<'_, V>,
) -> Stateful<Div> {
    let PopupMenuItemSpec {
        id,
        label,
        detail,
        aria_description,
        selected,
    } = spec;
    let click = cx.listener(move |this, _: &ClickEvent, _, cx| action(this, cx));
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .tab_index(0)
        .tab_stop(true)
        .role(Role::RadioButton)
        .aria_label(label.clone())
        .aria_description(aria_description)
        .aria_keyshortcuts("Enter Space")
        .aria_selected(selected)
        .focus_visible(|style| style.border_color(rgb(p.accent)))
        .w_full()
        .min_w_0()
        .min_h(rems(CONTROL_MIN_HEIGHT_REM))
        .px_3()
        .py_1()
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .rounded_sm()
        .bg(rgb(if selected { p.accent } else { p.surface }))
        .text_color(rgb(if selected { p.on_accent } else { p.text }))
        .cursor_pointer()
        .child(
            div()
                .min_w_0()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_none().child(if selected { "✓" } else { "" }))
                .child(single_line(label)),
        )
        .child(
            div()
                .flex_none()
                .text_size(rems(CAPTION_TEXT_REM))
                .line_height(rems(CAPTION_LINE_HEIGHT_REM))
                .text_color(rgb(if selected { p.on_accent } else { p.secondary }))
                .child(detail),
        )
        .on_click(click)
}

pub(crate) fn popup_menu(
    id: &'static str,
    label: &'static str,
    p: Palette,
    items: Vec<Stateful<Div>>,
) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .role(Role::Group)
        .aria_label(label.to_owned())
        .min_w_0()
        .mx_4()
        .mb_3()
        .p_1()
        .flex()
        .flex_col()
        .gap_1()
        .rounded_md()
        .border(rems(HAIRLINE_REM))
        .border_color(rgb(p.control_border))
        .bg(rgb(p.surface))
        .children(items)
}

pub(crate) fn view_tab<V: 'static>(
    id: &'static str,
    label: &'static str,
    description: &'static str,
    p: Palette,
    selected: bool,
    action: impl Fn(&mut V, &mut Context<'_, V>) + 'static,
    cx: &Context<'_, V>,
) -> Stateful<Div> {
    let click = cx.listener(move |this, _: &ClickEvent, _, cx| action(this, cx));
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .tab_index(0)
        .tab_stop(true)
        .role(Role::Tab)
        .aria_label(label)
        .aria_description(description)
        .aria_keyshortcuts("Enter Space")
        .aria_selected(selected)
        .focus_visible(|style| style.border_color(rgb(p.accent)))
        .flex_none()
        .min_h(rems(SEGMENTED_CONTROL_HEIGHT_REM))
        .px_2()
        .flex()
        .items_center()
        .gap_2()
        .rounded_sm()
        .border(rems(HAIRLINE_REM))
        .border_color(rgb(if selected { p.border } else { p.inset }))
        .bg(rgb(if selected { p.surface } else { p.inset }))
        .text_size(rems(ui_design::BODY_TEXT_REM))
        .line_height(rems(ui_design::BODY_LINE_HEIGHT_REM))
        .font_weight(if selected {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::NORMAL
        })
        .text_color(rgb(if selected { p.text } else { p.secondary }))
        .cursor_pointer()
        .hover(|style| style.border_color(rgb(p.accent)))
        .child(
            div()
                .flex_none()
                .text_size(rems(CAPTION_TEXT_REM))
                .line_height(rems(CAPTION_LINE_HEIGHT_REM))
                .text_color(rgb(p.secondary))
                .child("⠿"),
        )
        .child(div().min_w_0().whitespace_nowrap().child(label))
        .on_click(click)
}

pub(crate) fn view_tab_remove_button<V: 'static>(
    id: &'static str,
    label: &'static str,
    description: &'static str,
    p: Palette,
    action: impl Fn(&mut V, &mut Context<'_, V>) + 'static,
    cx: &Context<'_, V>,
) -> Stateful<Div> {
    let click = cx.listener(move |this, _: &ClickEvent, _, cx| action(this, cx));
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .tab_index(0)
        .tab_stop(true)
        .role(Role::Button)
        .aria_label(label)
        .aria_description(description)
        .aria_keyshortcuts("Enter Space")
        .focus_visible(|style| style.border_color(rgb(p.accent)))
        .flex_none()
        .size(rems(ui_design::ICON_BUTTON_MIN_SIZE_REM))
        .flex()
        .items_center()
        .justify_center()
        .rounded_sm()
        .border(rems(HAIRLINE_REM))
        .border_color(rgb(p.border))
        .bg(rgb(p.inset))
        .text_color(rgb(p.secondary))
        .cursor_pointer()
        .hover(|style| style.border_color(rgb(p.accent)).text_color(rgb(p.text)))
        .child("×")
        .on_click(click)
}

pub(crate) fn checkbox_control(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    checked: bool,
    enabled: bool,
    p: Palette,
) -> Stateful<Div> {
    let id = id.into();
    let label = label.into();
    let debug_id = id.to_string();
    div()
        .id(ElementId::Name(id))
        .debug_selector(move || debug_id.clone())
        .tab_index(0)
        .tab_stop(enabled)
        .role(if enabled { Role::CheckBox } else { Role::Label })
        .aria_label(format!(
            "{label}: {}, {}",
            if checked { "On" } else { "Off" },
            if enabled { "editable" } else { "unavailable" }
        ))
        .aria_toggled(checked.into())
        .when(enabled, |control| control.aria_keyshortcuts("Enter Space"))
        .focus_visible(|style| style.border_color(rgb(p.accent)))
        .min_h(rems(CHECKBOX_CONTROL_MIN_HEIGHT_REM))
        .px(rems(CONTROL_HORIZONTAL_PADDING_REM))
        .py(rems(CONTROL_VERTICAL_PADDING_REM))
        .border(rems(HAIRLINE_REM))
        .border_color(rgb(p.border))
        .rounded_md()
        .bg(rgb(if enabled { p.inset } else { p.disabled }))
        .text_color(rgb(if enabled { p.text } else { p.disabled_text }))
        .text_size(rems(BODY_TEXT_REM))
        .line_height(rems(BODY_LINE_HEIGHT_REM))
        .when(enabled, |control| control.cursor_pointer())
        .child(format!("{} {label}", if checked { "☑" } else { "□" }))
}

pub(crate) fn disclosure_control(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    expanded: bool,
    p: Palette,
) -> Stateful<Div> {
    let id = id.into();
    let label = label.into();
    let debug_id = id.to_string();
    div()
        .id(ElementId::Name(id))
        .debug_selector(move || debug_id.clone())
        .tab_index(0)
        .tab_stop(true)
        .role(Role::Button)
        .aria_label(label.clone())
        .aria_expanded(expanded)
        .aria_keyshortcuts("Enter Space")
        .focus_visible(|style| style.border_color(rgb(p.accent)))
        .min_h(rems(CONTROL_MIN_HEIGHT_REM))
        .w_full()
        .min_w_0()
        .px(rems(CONTROL_HORIZONTAL_PADDING_REM))
        .py(rems(CONTROL_VERTICAL_PADDING_REM))
        .border(rems(HAIRLINE_REM))
        .border_color(rgb(p.control_border))
        .rounded_md()
        .bg(rgb(p.inset))
        .text_color(rgb(p.text))
        .text_size(rems(BODY_TEXT_REM))
        .line_height(rems(BODY_LINE_HEIGHT_REM))
        .cursor_pointer()
        .child(format!("{} {label}", if expanded { "▾" } else { "▸" }))
}

pub(crate) fn boolean_control(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    checked: bool,
    palette: Palette,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    enabled: bool,
) -> Stateful<Div> {
    super::button::bind_control_activation(
        checkbox_control(id, label, checked, enabled, palette),
        enabled,
        click,
    )
}

pub(crate) fn disclosure_button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    expanded: bool,
    palette: Palette,
    toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    super::button::bind_control_activation(
        disclosure_control(id, label, expanded, palette),
        true,
        toggle,
    )
}
