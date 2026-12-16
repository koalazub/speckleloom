use gpui::prelude::*;
use gpui::{
    App, ClickEvent, Context, Div, ElementId, FontWeight, IntoElement, Render, Role, SharedString,
    Stateful, Window, div, rems, rgb,
};

use crate::ui_design::{
    BODY_LINE_HEIGHT_REM, BODY_TEXT_REM, ButtonTone, CAPTION_LINE_HEIGHT_REM, CAPTION_TEXT_REM,
    COMPACT_CONTROL_PADDING_REM, CONTROL_BORDER_REM, CONTROL_HORIZONTAL_PADDING_REM,
    CONTROL_MIN_HEIGHT_REM, HAIRLINE_REM, ICON_BUTTON_MIN_SIZE_REM, PRIMARY_CONTROL_MIN_HEIGHT_REM,
    Palette, SECTION_LINE_HEIGHT_REM, SECTION_TEXT_REM,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActionEmphasis {
    Secondary,
    Primary,
}

impl ActionEmphasis {
    pub(crate) fn min_height_rem(self) -> f32 {
        match self {
            Self::Secondary => CONTROL_MIN_HEIGHT_REM,
            Self::Primary => PRIMARY_CONTROL_MIN_HEIGHT_REM,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ControlButtonSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub description: Option<&'static str>,
    pub tone: ButtonTone,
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
        .border(rems(HAIRLINE_REM))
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

pub(crate) fn control_button<V: 'static>(
    spec: ControlButtonSpec,
    p: Palette,
    action: impl Fn(&mut V, &mut Context<'_, V>) + 'static,
    cx: &Context<'_, V>,
) -> Stateful<Div> {
    let ControlButtonSpec {
        id,
        label,
        description,
        tone,
    } = spec;
    let (background, foreground) = match tone {
        ButtonTone::Primary => (p.accent, p.on_accent),
        ButtonTone::Secondary => (p.surface, p.text),
        ButtonTone::Danger => (p.danger, p.on_danger),
    };
    let focus_color = match tone {
        ButtonTone::Primary => p.on_accent,
        ButtonTone::Secondary => p.accent,
        ButtonTone::Danger => p.on_danger,
    };
    let emphasized = matches!(tone, ButtonTone::Primary | ButtonTone::Danger);
    let click = cx.listener(move |this, _: &ClickEvent, _, cx| action(this, cx));
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .tab_index(0)
        .tab_stop(true)
        .role(Role::Button)
        .aria_label(label)
        .aria_description(description.unwrap_or(""))
        .aria_keyshortcuts("Enter Space")
        .focus_visible(|style| style.border_color(rgb(focus_color)))
        .min_h(rems(if emphasized {
            PRIMARY_CONTROL_MIN_HEIGHT_REM
        } else {
            CONTROL_MIN_HEIGHT_REM
        }))
        .px_3()
        .py_0()
        .flex()
        .flex_none()
        .items_center()
        .rounded_md()
        .border(rems(CONTROL_BORDER_REM))
        .border_color(rgb(if emphasized {
            match tone {
                ButtonTone::Primary => p.accent,
                ButtonTone::Danger => p.danger,
                ButtonTone::Secondary => p.control_border,
            }
        } else {
            p.control_border
        }))
        .bg(rgb(background))
        .text_color(rgb(foreground))
        .text_size(rems(BODY_TEXT_REM))
        .line_height(rems(BODY_LINE_HEIGHT_REM))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .hover(|style| style.border_color(rgb(p.accent)))
        .child(super::surface::single_line(label))
        .on_click(click)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ControlButtonElementSpec {
    pub id: SharedString,
    pub label: SharedString,
    pub description: Option<SharedString>,
    pub tone: ButtonTone,
    pub enabled: bool,
    pub compact: bool,
}

impl ControlButtonElementSpec {
    pub(crate) fn new(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        tone: ButtonTone,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            description: None,
            tone,
            enabled: true,
            compact: false,
        }
    }

    pub(crate) fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub(crate) fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub(crate) fn compact(mut self) -> Self {
        self.compact = true;
        self
    }
}

pub(crate) fn control_button_element(spec: ControlButtonElementSpec, p: Palette) -> Stateful<Div> {
    let ControlButtonElementSpec {
        id,
        label,
        description,
        tone,
        enabled,
        compact,
    } = spec;
    let (background, foreground, border, focus) = if !enabled {
        (p.disabled, p.disabled_text, p.border, p.accent)
    } else {
        match tone {
            ButtonTone::Primary => (p.accent, p.on_accent, p.accent, p.on_accent),
            ButtonTone::Secondary => (p.surface, p.text, p.control_border, p.accent),
            ButtonTone::Danger => (p.danger, p.on_danger, p.danger, p.on_danger),
        }
    };
    let emphasized = matches!(tone, ButtonTone::Primary | ButtonTone::Danger);
    let debug_id = id.to_string();
    let aria_label = label.clone();
    let mut button = div()
        .id(ElementId::Name(id))
        .debug_selector(move || debug_id.clone())
        .tab_index(0)
        .tab_stop(enabled)
        .role(if enabled { Role::Button } else { Role::Label })
        .aria_label(aria_label)
        .when(enabled, |button| button.aria_keyshortcuts("Enter Space"))
        .focus_visible(move |style| style.border_color(rgb(focus)))
        .min_h(rems(if emphasized && !compact {
            PRIMARY_CONTROL_MIN_HEIGHT_REM
        } else {
            CONTROL_MIN_HEIGHT_REM
        }))
        .px(rems(if compact {
            COMPACT_CONTROL_PADDING_REM
        } else {
            CONTROL_HORIZONTAL_PADDING_REM
        }))
        .py_0()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .whitespace_nowrap()
        .border(rems(CONTROL_BORDER_REM))
        .border_color(rgb(border))
        .rounded_md()
        .bg(rgb(background))
        .text_color(rgb(foreground))
        .text_size(rems(if compact {
            CAPTION_TEXT_REM
        } else {
            BODY_TEXT_REM
        }))
        .line_height(rems(if compact {
            CAPTION_LINE_HEIGHT_REM
        } else {
            BODY_LINE_HEIGHT_REM
        }))
        .font_weight(FontWeight::MEDIUM)
        .child(super::surface::single_line(label));
    if let Some(description) = description {
        button = button.aria_description(description);
    }
    if enabled {
        button = button.cursor_pointer().hover(|style| {
            style
                .border_color(rgb(p.accent))
                .bg(rgb(if matches!(tone, ButtonTone::Secondary) {
                    p.inset
                } else {
                    background
                }))
        });
    }
    button
}

pub(crate) fn choice_button_element(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    selected: bool,
    p: Palette,
) -> Stateful<Div> {
    let id = id.into();
    let label = label.into();
    let display = if selected {
        format!("✓ {label}")
    } else {
        label.to_string()
    };
    let debug_id = id.to_string();
    div()
        .id(ElementId::Name(id))
        .debug_selector(move || debug_id.clone())
        .tab_index(0)
        .tab_stop(true)
        .role(Role::Button)
        .aria_label(label)
        .aria_selected(selected)
        .aria_keyshortcuts("Enter Space")
        .focus_visible(|style| style.border_color(rgb(p.accent)))
        .min_h(rems(CONTROL_MIN_HEIGHT_REM))
        .px(rems(CONTROL_HORIZONTAL_PADDING_REM))
        .py_0()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .whitespace_nowrap()
        .border(rems(CONTROL_BORDER_REM))
        .border_color(rgb(p.control_border))
        .rounded_md()
        .bg(rgb(if selected { p.surface } else { p.inset }))
        .text_color(rgb(p.text))
        .text_size(rems(BODY_TEXT_REM))
        .line_height(rems(BODY_LINE_HEIGHT_REM))
        .font_weight(if selected {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::NORMAL
        })
        .cursor_pointer()
        .child(display)
}

pub(crate) fn bind_control_activation(
    control: Stateful<Div>,
    enabled: bool,
    activate: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    control.on_click(move |event, window, cx| {
        if enabled {
            activate(event, window, cx);
        }
    })
}

pub(crate) fn control_button_listener(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    palette: Palette,
    tone: ButtonTone,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    enabled: bool,
) -> Stateful<Div> {
    let spec = ControlButtonElementSpec::new(id, label, tone).enabled(enabled);
    bind_control_activation(
        control_button_element(spec, palette).justify_start(),
        enabled,
        click,
    )
}

struct TooltipText {
    label: &'static str,
    palette: Palette,
}

impl Render for TooltipText {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_sm()
            .border(rems(HAIRLINE_REM))
            .border_color(rgb(self.palette.border))
            .bg(rgb(self.palette.inset))
            .text_size(rems(CAPTION_TEXT_REM))
            .line_height(rems(CAPTION_LINE_HEIGHT_REM))
            .text_color(rgb(self.palette.text))
            .child(self.label)
    }
}

pub(crate) fn icon_button(
    id: &'static str,
    label: &'static str,
    glyph: &'static str,
    p: Palette,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    enabled: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_string())
        .tab_index(0)
        .tab_stop(enabled)
        .role(Role::Button)
        .aria_label(label)
        .tooltip(move |window, cx| {
            let palette = Palette::for_appearance(window.appearance());
            cx.new(|_| TooltipText { label, palette }).into()
        })
        .aria_keyshortcuts("Enter Space")
        .focus_visible(|style| style.border_color(rgb(p.accent)))
        .min_w(rems(ICON_BUTTON_MIN_SIZE_REM))
        .min_h(rems(ICON_BUTTON_MIN_SIZE_REM))
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .border(rems(HAIRLINE_REM))
        .border_color(rgb(p.control_border))
        .bg(rgb(p.surface))
        .text_color(rgb(p.text))
        .text_size(rems(SECTION_TEXT_REM))
        .line_height(rems(SECTION_LINE_HEIGHT_REM))
        .when(enabled, |button| {
            button
                .cursor_pointer()
                .hover(|style| style.border_color(rgb(p.accent)))
        })
        .child(glyph)
        .on_click(move |event, window, cx| {
            if enabled {
                click(event, window, cx);
            }
        })
}

pub(crate) fn control_button_with_reason<V: 'static>(
    spec: ControlButtonElementSpec,
    enabled: bool,
    disabled_reason: Option<String>,
    p: Palette,
    action: impl Fn(&mut V, &mut Window, &mut Context<'_, V>) + 'static,
    cx: &Context<'_, V>,
) -> Stateful<Div> {
    let description = match (spec.description.clone(), enabled) {
        (Some(description), _) => Some(description),
        (None, false) => Some(
            disabled_reason
                .unwrap_or_else(|| {
                    "Unavailable. See the control-group status for the reason.".to_owned()
                })
                .into(),
        ),
        (None, true) => None,
    };
    let spec = ControlButtonElementSpec {
        enabled,
        description,
        ..spec
    };
    let click = cx.listener(move |this, _: &ClickEvent, window, cx| {
        if enabled {
            action(this, window, cx);
        }
    });
    control_button_element(spec, p).on_click(click)
}

pub(crate) fn compact_button_element(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    p: Palette,
) -> Stateful<Div> {
    control_button_element(
        ControlButtonElementSpec::new(id, label, ButtonTone::Secondary).compact(),
        p,
    )
}

pub(crate) fn action_button_listener(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    palette: Palette,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    enabled: bool,
) -> Stateful<Div> {
    let mut spec = ControlButtonElementSpec::new(id, label, ButtonTone::Secondary).enabled(enabled);
    if !enabled {
        spec = spec.description("Unavailable. See the control-group status for the reason.");
    }
    bind_control_activation(control_button_element(spec, palette), enabled, click)
}

pub(crate) fn action_button_with_reason(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    aria_label: impl Into<SharedString>,
    palette: Palette,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    enabled: bool,
    disabled_reason: Option<String>,
) -> Stateful<Div> {
    let description = disabled_reason
        .unwrap_or_else(|| "Unavailable. See the control-group status for the reason.".into());
    let mut spec = ControlButtonElementSpec::new(id, label, ButtonTone::Secondary).enabled(enabled);
    if !enabled {
        spec = spec.description(description);
    }
    bind_control_activation(control_button_element(spec, palette), enabled, click)
        .aria_label(aria_label.into())
}

pub(crate) fn primary_action_button_with_reason(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    aria_label: impl Into<SharedString>,
    palette: Palette,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    enabled: bool,
    disabled_reason: Option<String>,
) -> Stateful<Div> {
    let description = disabled_reason
        .unwrap_or_else(|| "Unavailable. See the control-group status for the reason.".into());
    let mut spec = ControlButtonElementSpec::new(id, label, ButtonTone::Primary).enabled(enabled);
    if !enabled {
        spec = spec.description(description);
    }
    bind_control_activation(control_button_element(spec, palette), enabled, click)
        .aria_label(aria_label.into())
}
