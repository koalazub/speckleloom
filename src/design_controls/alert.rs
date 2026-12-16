use gpui::prelude::*;
use gpui::{AnyElement, Div, FontWeight, Role, SharedString, Stateful, div, rems, rgb};

use super::surface::{action_row, icon_tile};
use crate::ui_design::{CAPTION_LINE_HEIGHT_REM, CAPTION_TEXT_REM, HAIRLINE_REM, Palette};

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
    pub lines: Vec<SharedString>,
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
            lines: Vec::new(),
            detail: None,
        }
    }

    pub(crate) fn with_lines(mut self, lines: Vec<String>) -> Self {
        self.lines = lines.into_iter().map(Into::into).collect();
        self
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

    pub(crate) fn body_text(&self) -> String {
        if self.lines.is_empty() {
            self.message.to_string()
        } else {
            self.lines
                .iter()
                .map(|line| line.as_ref())
                .collect::<Vec<_>>()
                .join(" ")
        }
    }

    pub(crate) fn complete_description(&self) -> String {
        let body = self.body_text();
        match (body.is_empty(), self.detail.as_ref()) {
            (false, Some(detail)) if detail.as_ref() != body => format!("{body} {detail}"),
            (false, _) => body,
            (true, Some(detail)) => detail.to_string(),
            (true, None) => self.title.to_string(),
        }
    }
}

pub(crate) fn alert(
    id: &'static str,
    state: AlertState,
    p: Palette,
    body: Vec<AnyElement>,
    actions: Vec<AnyElement>,
) -> Stateful<Div> {
    let color = state.tone.color(p);
    let glyph = state.tone.glyph();
    let spoken_description = state.complete_description();
    let AlertState {
        title,
        message,
        lines,
        detail,
        ..
    } = state;
    let has_lines = !lines.is_empty();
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
        .border(rems(HAIRLINE_REM))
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
                .child(icon_tile(glyph, color))
                .child(
                    div()
                        .min_w_0()
                        .whitespace_normal()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.text))
                        .child(title),
                ),
        )
        .when(has_lines, |alert| {
            alert.children(lines.into_iter().map(|line| {
                div()
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .text_color(rgb(p.text))
                    .child(line)
            }))
        })
        .when(!has_lines && !message.is_empty(), |alert| {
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
                    .text_size(rems(CAPTION_TEXT_REM))
                    .line_height(rems(CAPTION_LINE_HEIGHT_REM))
                    .text_color(rgb(p.secondary))
                    .child(detail),
            )
        })
        .children(body)
        .when(!actions.is_empty(), |alert| {
            alert.child(action_row().children(actions))
        })
}
