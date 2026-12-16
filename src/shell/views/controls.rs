use crate::*;
use gpui::prelude::FluentBuilder;

pub(crate) fn section_label(text: &'static str, p: ui_design::Palette) -> Div {
    div()
        .text_size(rems(ui_design::CAPTION_TEXT_REM))
        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(p.secondary))
        .child(text)
}

pub(crate) fn quiet_caption(text: impl IntoElement, p: ui_design::Palette) -> Div {
    div()
        .min_w_0()
        .overflow_hidden()
        .text_size(rems(ui_design::CAPTION_TEXT_REM))
        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
        .text_color(rgb(p.secondary))
        .child(text)
}

pub(crate) fn status_chip(
    id: &'static str,
    label: impl Into<SharedString>,
    description: impl Into<SharedString>,
    color: u32,
    p: ui_design::Palette,
) -> Stateful<Div> {
    let label = label.into();
    div()
        .id(id)
        .debug_selector(move || id.to_string())
        .role(Role::Status)
        .aria_label(label.clone())
        .aria_description(description)
        .min_h(rems(ui_design::QUIET_CONTROL_MIN_HEIGHT_REM))
        .px_2()
        .py_1()
        .flex()
        .items_center()
        .border(rems(0.0625))
        .border_color(rgb(color))
        .rounded_md()
        .bg(rgb(p.inset))
        .text_color(rgb(color))
        .child(label)
}

pub(crate) fn layout_marker(
    name: &'static str,
    observations: LayoutObservations,
) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, _, _| observations.0.borrow_mut().push((name, bounds)),
    )
    .absolute()
    .top_0()
    .left_0()
    .w_full()
    .h_full()
}

pub(crate) fn replay_section_slot(
    id: &'static str,
    marker: &'static str,
    section: AnyElement,
    observations: Option<LayoutObservations>,
) -> Stateful<Div> {
    observe_layout(
        div().id(id).w_full().min_w_0().child(section),
        marker,
        observations,
    )
}

pub(crate) fn observe_layout(
    element: Stateful<Div>,
    name: &'static str,
    observations: Option<LayoutObservations>,
) -> Stateful<Div> {
    element.when_some(observations, |element, observations| {
        element.relative().child(layout_marker(name, observations))
    })
}

pub(crate) fn card_title(title: &'static str) -> Div {
    div()
        .flex_none()
        .whitespace_nowrap()
        .text_size(rems(ui_design::SECTION_TEXT_REM))
        .line_height(rems(ui_design::SECTION_LINE_HEIGHT_REM))
        .font_weight(FontWeight::SEMIBOLD)
        .child(title)
}

pub(crate) fn source_choice(
    id: &'static str,
    label: &'static str,
    description: &'static str,
    p: ui_design::Palette,
    selected: bool,
    enabled: bool,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    button(id, label, p, selected, click, enabled)
        .role(Role::RadioButton)
        .aria_description(description)
        .aria_keyshortcuts("Enter Space")
        .w_full()
        .min_w_0()
        .min_h(rems(ui_design::CONTROL_MIN_HEIGHT_REM))
        .aria_toggled(if selected {
            gpui::Toggled::True
        } else {
            gpui::Toggled::False
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ReplayLoopPresentation {
    pub(crate) label: &'static str,
    pub(crate) accessible_label: &'static str,
    pub(crate) toggled: gpui::Toggled,
}

pub(crate) fn replay_loop_presentation(checked: bool) -> ReplayLoopPresentation {
    ReplayLoopPresentation {
        label: ui_design::LOOP_REPLAY_LABEL,
        accessible_label: "Loop playback over the selected In and Out points",
        toggled: checked.into(),
    }
}

pub(crate) fn replay_loop_toggle(
    checked: bool,
    enabled: bool,
    p: ui_design::Palette,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let presentation = replay_loop_presentation(checked);
    div()
        .id("replay-loop-toggle")
        .debug_selector(|| "replay-loop-toggle".to_string())
        .tab_index(0)
        .tab_stop(enabled)
        .role(Role::CheckBox)
        .aria_label(presentation.accessible_label)
        .aria_keyshortcuts("Enter Space")
        .aria_toggled(presentation.toggled)
        .focus_visible(|style| style.border_color(rgb(p.accent)))
        .min_h(rems(ui_design::QUIET_CONTROL_MIN_HEIGHT_REM))
        .px_3()
        .py_0()
        .flex()
        .flex_none()
        .items_center()
        .rounded_md()
        .border(rems(0.125))
        .border_color(rgb(if !enabled {
            p.disabled
        } else if checked {
            p.accent
        } else {
            p.control_border
        }))
        .bg(rgb(if !enabled {
            p.disabled
        } else if checked {
            p.accent
        } else {
            p.surface
        }))
        .text_color(rgb(if !enabled {
            p.disabled_text
        } else if checked {
            p.on_accent
        } else {
            p.text
        }))
        .text_size(rems(ui_design::BODY_TEXT_REM))
        .line_height(rems(ui_design::BODY_LINE_HEIGHT_REM))
        .font_weight(FontWeight::MEDIUM)
        .when(enabled, |element| {
            element
                .cursor_pointer()
                .hover(|style| style.border_color(rgb(p.accent)))
        })
        .child(presentation.label)
        .on_click(move |event, window, cx| {
            if enabled {
                click(event, window, cx);
            }
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RailResizeDrag {
    side: RailSide,
}

pub(crate) fn split_handle(
    side: RailSide,
    p: ui_design::Palette,
    cx: &mut Context<'_, CaptureWindow>,
) -> Stateful<Div> {
    let id = match side {
        RailSide::Left => "left-rail-resize",
        RailSide::Right => "right-rail-resize",
    };
    let collapse_id = match side {
        RailSide::Left => "left-rail-collapse",
        RailSide::Right => "right-rail-collapse",
    };
    div()
        .id(id)
        .debug_selector(move || id.to_string())
        .relative()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .w(rems(ui_design::COLUMN_GUTTER_WIDTH_REM))
        .h_full()
        .cursor(CursorStyle::ResizeLeftRight)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                this.layout_state
                    .begin_drag(side, f32::from(event.position.x));
                cx.notify();
            }),
        )
        .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
            if !event.dragging() {
                return;
            }
            this.layout_state.resize(
                f32::from(window.viewport_size().width),
                f32::from(event.position.x),
            );
            cx.notify();
        }))
        .on_drag(RailResizeDrag { side }, |_, _, _, cx| {
            cx.new(|_| gpui::Empty)
        })
        .on_drag_move(cx.listener(
            move |this, event: &DragMoveEvent<RailResizeDrag>, window, cx| {
                if event.drag(cx).side != side {
                    return;
                }
                this.layout_state.resize(
                    f32::from(window.viewport_size().width),
                    f32::from(event.event.position.x),
                );
                cx.notify();
            },
        ))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                this.layout_state.finish_drag();
                cx.notify();
            }),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                this.layout_state.finish_drag();
                cx.notify();
            }),
        )
        .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
            if event.click_count() < 2 {
                return;
            }
            this.layout_state.reset_width(side);
            cx.notify();
        }))
        .child(
            div()
                .w(rems(ui_design::RAIL_DIVIDER_WIDTH_REM))
                .h_full()
                .bg(rgb(p.border)),
        )
        .child(
            div()
                .absolute()
                .top_3()
                .left(rems(-0.4375))
                .child(icon_button(
                    collapse_id,
                    side.collapse_label(),
                    side.collapse_glyph(),
                    p,
                    cx.listener(move |this, _, _, cx| {
                        this.layout_state.toggle_collapsed(side, true);
                        cx.notify();
                    }),
                    true,
                )),
        )
        .hover(|style| style.bg(rgb(p.inset)))
}

pub(crate) fn rail_section_header(label: &'static str, p: ui_design::Palette) -> Div {
    div()
        .w_full()
        .min_w(rems(0.0))
        .flex()
        .items_center()
        .gap_2()
        .px_3()
        .pt_3()
        .child(section_label(label, p))
}

pub(crate) fn collapsed_rail(
    side: RailSide,
    p: ui_design::Palette,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let container_id = match side {
        RailSide::Left => "left-rail-collapsed",
        RailSide::Right => "right-rail-collapsed",
    };
    let button_id = match side {
        RailSide::Left => "left-rail-expand",
        RailSide::Right => "right-rail-expand",
    };
    div()
        .id(container_id)
        .debug_selector(move || container_id.to_string())
        .w(rems(ui_design::COLLAPSED_RAIL_WIDTH_REM))
        .h_full()
        .flex_none()
        .flex()
        .flex_col()
        .items_center()
        .pt_3()
        .bg(rgb(p.surface))
        .border(rems(0.0625))
        .border_color(rgb(p.border))
        .rounded_md()
        .child(icon_button(
            button_id,
            side.expand_label(),
            side.expand_glyph(),
            p,
            click,
            true,
        ))
}

pub(crate) struct TooltipText {
    label: &'static str,
    palette: ui_design::Palette,
}

impl Render for TooltipText {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_sm()
            .border(rems(0.0625))
            .border_color(rgb(self.palette.border))
            .bg(rgb(self.palette.inset))
            .text_size(rems(ui_design::CAPTION_TEXT_REM))
            .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
            .text_color(rgb(self.palette.text))
            .child(self.label)
    }
}

pub(crate) fn icon_button(
    id: &'static str,
    label: &'static str,
    glyph: &'static str,
    p: ui_design::Palette,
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
            let palette = ui_design::Palette::for_appearance(window.appearance());
            cx.new(|_| TooltipText { label, palette }).into()
        })
        .aria_keyshortcuts("Enter Space")
        .focus_visible(|style| style.border_color(rgb(p.accent)))
        .min_w(rems(ui_design::ICON_BUTTON_MIN_SIZE_REM))
        .min_h(rems(ui_design::ICON_BUTTON_MIN_SIZE_REM))
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .border(rems(0.0625))
        .border_color(rgb(p.control_border))
        .bg(rgb(p.surface))
        .text_color(rgb(p.text))
        .text_size(rems(ui_design::SECTION_TEXT_REM))
        .line_height(rems(ui_design::SECTION_LINE_HEIGHT_REM))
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

pub(crate) fn button(
    id: &'static str,
    label: &'static str,
    p: ui_design::Palette,
    primary: bool,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    enabled: bool,
) -> Stateful<Div> {
    button_toned(
        id,
        label,
        p,
        if primary {
            ui_design::ButtonTone::Primary
        } else {
            ui_design::ButtonTone::Secondary
        },
        click,
        enabled,
    )
}

pub(crate) fn button_toned(
    id: &'static str,
    label: &'static str,
    p: ui_design::Palette,
    tone: ui_design::ButtonTone,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    enabled: bool,
) -> Stateful<Div> {
    let (background, foreground) = if !enabled {
        (p.disabled, p.disabled_text)
    } else {
        match tone {
            ui_design::ButtonTone::Primary => (p.accent, p.on_accent),
            ui_design::ButtonTone::Secondary => (p.surface, p.text),
            ui_design::ButtonTone::Danger => (p.danger, p.on_danger),
        }
    };
    let focus_color = match tone {
        ui_design::ButtonTone::Primary => p.on_accent,
        ui_design::ButtonTone::Secondary => p.accent,
        ui_design::ButtonTone::Danger => p.on_danger,
    };
    let emphasized = matches!(
        tone,
        ui_design::ButtonTone::Primary | ui_design::ButtonTone::Danger
    );
    div()
        .id(id)
        .debug_selector(move || id.to_string())
        .tab_index(0)
        .tab_stop(enabled)
        .role(Role::Button)
        .aria_label(label)
        .aria_keyshortcuts("Enter Space")
        .focus_visible(|style| style.border_color(rgb(focus_color)))
        .min_h(rems(if emphasized {
            ui_design::PRIMARY_CONTROL_MIN_HEIGHT_REM
        } else {
            ui_design::CONTROL_MIN_HEIGHT_REM
        }))
        .px_3()
        .py_0()
        .flex()
        .flex_none()
        .items_center()
        .rounded_md()
        .border(rems(0.125))
        .border_color(rgb(if emphasized && enabled {
            match tone {
                ui_design::ButtonTone::Primary => p.accent,
                ui_design::ButtonTone::Danger => p.danger,
                ui_design::ButtonTone::Secondary => p.control_border,
            }
        } else {
            p.control_border
        }))
        .bg(rgb(background))
        .text_color(rgb(foreground))
        .text_size(rems(ui_design::BODY_TEXT_REM))
        .line_height(rems(ui_design::BODY_LINE_HEIGHT_REM))
        .font_weight(FontWeight::MEDIUM)
        .when(enabled, |button| {
            button
                .cursor_pointer()
                .hover(|style| style.border_color(rgb(p.accent)))
        })
        .child(
            div()
                .min_w(rems(0.0))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(label),
        )
        .on_click(move |event, window, cx| {
            if enabled {
                click(event, window, cx);
            }
        })
}
