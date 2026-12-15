use gpui::prelude::*;
use gpui::{
    AnyElement, ClickEvent, Context, Div, FocusHandle, FontWeight, IntoElement, Role, SharedString,
    Stateful, div, rems, rgb,
};

use crate::ui_design::Palette;

pub(crate) fn pane(id: &'static str, label: &'static str, p: Palette) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .role(Role::Group)
        .aria_label(label)
        .w_full()
        .min_w_0()
        .flex_none()
        .flex()
        .flex_col()
        .bg(rgb(p.surface))
        .border(rems(0.0625))
        .border_color(rgb(p.border))
        .rounded_lg()
        .overflow_hidden()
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
        .border(rems(0.125))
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
        .child(crate::ui_design::icon_tile(icon, tint))
        .child(
            div()
                .min_w_0()
                .text_size(rems(crate::ui_design::SECTION_TEXT_REM))
                .line_height(rems(crate::ui_design::SECTION_LINE_HEIGHT_REM))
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

pub(crate) fn helper_text(text: impl Into<gpui::SharedString>, p: Palette) -> Div {
    div()
        .text_size(rems(crate::ui_design::CAPTION_TEXT_REM))
        .line_height(rems(crate::ui_design::CAPTION_LINE_HEIGHT_REM))
        .text_color(rgb(p.secondary))
        .child(text.into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AlertTone {
    Warning,
    Danger,
}

impl AlertTone {
    pub(crate) fn color(self, p: Palette) -> u32 {
        match self {
            Self::Warning => p.warning,
            Self::Danger => p.danger,
        }
    }

    fn glyph(self) -> &'static str {
        match self {
            Self::Warning => "!",
            Self::Danger => "×",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AlertState {
    pub tone: AlertTone,
    pub title: SharedString,
    pub message: SharedString,
    pub detail: Option<SharedString>,
}

impl AlertState {
    pub(crate) fn new(
        tone: AlertTone,
        title: impl Into<SharedString>,
        message: impl Into<SharedString>,
    ) -> Self {
        Self {
            tone,
            title: title.into(),
            message: message.into(),
            detail: None,
        }
    }

    pub(crate) fn warning(
        title: impl Into<SharedString>,
        message: impl Into<SharedString>,
    ) -> Self {
        Self::new(AlertTone::Warning, title, message)
    }

    pub(crate) fn danger(title: impl Into<SharedString>, message: impl Into<SharedString>) -> Self {
        Self::new(AlertTone::Danger, title, message)
    }

    pub(crate) fn with_detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self
    }
}

pub(crate) fn alert(
    id: &'static str,
    state: AlertState,
    p: Palette,
    body: Vec<AnyElement>,
    actions: Vec<AnyElement>,
) -> Stateful<Div> {
    let AlertState {
        tone,
        title,
        message,
        detail,
    } = state;
    let color = tone.color(p);
    let spoken_description = match (message.is_empty(), detail.as_ref()) {
        (false, Some(detail)) if detail != &message => format!("{message} {detail}"),
        (false, _) => message.to_string(),
        (true, Some(detail)) => detail.to_string(),
        (true, None) => title.to_string(),
    };
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .role(Role::Alert)
        .aria_label(title.clone())
        .aria_description(spoken_description)
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .rounded_md()
        .border(rems(0.0625))
        .border_color(rgb(color))
        .bg(rgb(color).opacity(0.12))
        .text_color(rgb(p.text))
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap_2()
                .child(crate::ui_design::icon_tile(tone.glyph(), color))
                .child(
                    div()
                        .min_w_0()
                        .whitespace_normal()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.text))
                        .child(title),
                ),
        )
        .when(!message.is_empty(), |alert| {
            alert.child(
                div()
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .text_color(rgb(p.text))
                    .child(message),
            )
        })
        .when_some(detail, |alert, detail| {
            alert.child(
                div()
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(rems(crate::ui_design::CAPTION_TEXT_REM))
                    .line_height(rems(crate::ui_design::CAPTION_LINE_HEIGHT_REM))
                    .text_color(rgb(p.secondary))
                    .child(detail),
            )
        })
        .children(body)
        .when(!actions.is_empty(), |alert| {
            alert.child(crate::ui_design::action_row().children(actions))
        })
}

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
        .min_h(rems(crate::ui_design::SETTINGS_ROW_MIN_HEIGHT_REM))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap_3()
                .child(crate::ui_design::icon_tile(icon, tint))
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
                                    .text_size(rems(crate::ui_design::CAPTION_TEXT_REM))
                                    .line_height(rems(crate::ui_design::CAPTION_LINE_HEIGHT_REM))
                                    .text_color(rgb(p.secondary))
                                    .child(detail),
                            )
                        }),
                ),
        )
        .child(div().flex_none().ml_auto().child(control))
}

pub(crate) fn row_divider(p: Palette) -> Div {
    div().px_4().child(crate::ui_design::hairline(p))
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
        .min_h(rems(crate::ui_design::SEGMENTED_CONTROL_HEIGHT_REM))
        .px_3()
        .rounded_sm()
        .border(rems(0.0625))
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
        .border(rems(0.0625))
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
        .size(rems(crate::ui_design::SWITCH_TRACK_WIDTH_REM))
        .h(rems(crate::ui_design::SWITCH_TRACK_HEIGHT_REM))
        .flex()
        .items_center()
        .px(rems(0.125))
        .rounded_full()
        .border(rems(0.0625))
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
                .size(rems(crate::ui_design::SWITCH_KNOB_SIZE_REM))
                .rounded_full()
                .bg(rgb(p.switch_knob))
                .when(selected, |knob| {
                    knob.ml(rems(
                        crate::ui_design::SWITCH_TRACK_WIDTH_REM
                            - crate::ui_design::SWITCH_KNOB_SIZE_REM
                            - 0.375,
                    ))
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
        .min_w(rems(crate::ui_design::POPUP_MENU_MIN_WIDTH_REM))
        .min_h(rems(crate::ui_design::CONTROL_MIN_HEIGHT_REM))
        .px_3()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .rounded_md()
        .border(rems(0.0625))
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
        .min_h(rems(crate::ui_design::CONTROL_MIN_HEIGHT_REM))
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
                .child(crate::ui_design::single_line(label)),
        )
        .child(
            div()
                .flex_none()
                .text_size(rems(crate::ui_design::CAPTION_TEXT_REM))
                .line_height(rems(crate::ui_design::CAPTION_LINE_HEIGHT_REM))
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
        .border(rems(0.0625))
        .border_color(rgb(p.control_border))
        .bg(rgb(p.surface))
        .children(items)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActionEmphasis {
    Secondary,
    Primary,
}

impl ActionEmphasis {
    pub(crate) fn min_height_rem(self) -> f32 {
        match self {
            Self::Secondary => crate::ui_design::CONTROL_MIN_HEIGHT_REM,
            Self::Primary => crate::ui_design::PRIMARY_CONTROL_MIN_HEIGHT_REM,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ActionButtonSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub emphasis: ActionEmphasis,
}

pub(crate) fn action_button<V: 'static>(
    spec: ActionButtonSpec,
    p: Palette,
    action: impl Fn(&mut V, &mut Context<'_, V>) + 'static,
    cx: &Context<'_, V>,
) -> Stateful<Div> {
    action_button_enabled(spec, true, p, action, cx)
}

pub(crate) fn action_button_enabled<V: 'static>(
    spec: ActionButtonSpec,
    enabled: bool,
    p: Palette,
    action: impl Fn(&mut V, &mut Context<'_, V>) + 'static,
    cx: &Context<'_, V>,
) -> Stateful<Div> {
    let ActionButtonSpec {
        id,
        label,
        description,
        emphasis,
    } = spec;
    let click = cx.listener(move |this, _: &ClickEvent, _, cx| {
        if enabled {
            action(this, cx);
        }
    });
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .tab_index(0)
        .tab_stop(enabled)
        .role(Role::Button)
        .aria_label(label)
        .aria_description(description)
        .when(enabled, |button| button.aria_keyshortcuts("Enter Space"))
        .focus_visible(|style| style.border_color(rgb(p.accent)))
        .flex()
        .items_center()
        .min_h(rems(emphasis.min_height_rem()))
        .px_3()
        .rounded_md()
        .border(rems(0.0625))
        .border_color(rgb(if enabled { p.border } else { p.disabled }))
        .bg(rgb(if enabled { p.surface } else { p.disabled }))
        .text_color(rgb(if enabled { p.text } else { p.disabled_text }))
        .when(enabled, |button| {
            button
                .hover(|style| style.bg(rgb(p.inset)))
                .cursor_pointer()
        })
        .child(label)
        .on_click(click)
}
