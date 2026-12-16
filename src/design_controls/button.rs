use gpui::prelude::*;
use gpui::{ClickEvent, Context, Div, FontWeight, Role, Stateful, div, rems, rgb};

use crate::ui_design::{
    BODY_LINE_HEIGHT_REM, BODY_TEXT_REM, ButtonTone, CONTROL_MIN_HEIGHT_REM, HAIRLINE_REM,
    PRIMARY_CONTROL_MIN_HEIGHT_REM, Palette,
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
        .border(rems(0.125))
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
