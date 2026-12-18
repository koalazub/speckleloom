use std::rc::Rc;

use rune::{Align, Cursor, El, Side, Tx, col, el, row};

use crate::rune_ui::controls::button_with_action;
use crate::rune_ui::palette::{ButtonTone, Palette};
use crate::rune_ui::scroll::contained_scroll_auto;
use crate::rune_ui::style::{
    body_semibold, body_text, caption_medium, caption_semibold, caption_text, focus_control,
    single_line_styled,
};
use crate::rune_ui::surfaces::{action_row, icon_tile};
use crate::rune_ui::tokens::{
    BODY_LINE_HEIGHT_REM, BODY_TEXT_REM, CONTROL_BORDER_REM, FONT_WEIGHT_SEMIBOLD, HAIRLINE_REM,
    NOTIFICATION_TRAY_MAX_HEIGHT_REM, NOTIFICATION_TRAY_WIDTH_REM, RADIUS_FULL_REM, RADIUS_LG_REM,
    RADIUS_MD_REM, RAIL_CONTROL_GAP_REM, SPACE_2_REM, SPACE_3_REM, SPACE_SM_REM,
    STATUS_DROPLET_DOT_SIZE_REM, STATUS_DROPLET_GAP_REM, STATUS_DROPLET_MIN_HEIGHT_REM,
    STATUS_DROPLET_PADDING_X_REM, STATUS_DROPLET_PADDING_Y_REM, STATUS_DROPLET_POPOVER_GAP_REM,
    STATUS_DROPLET_POPOVER_MAX_WIDTH_REM, STATUS_DROPLET_POPOVER_WIDTH_REM, UiStyle,
    VIEWPORT_INSET_REM,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlertTone {
    Warning,
    Danger,
}

impl AlertTone {
    pub fn color(self, palette: Palette) -> u32 {
        match self {
            Self::Warning => palette.warning,
            Self::Danger => palette.danger,
        }
    }

    pub fn glyph(self) -> &'static str {
        match self {
            Self::Warning => "!",
            Self::Danger => "×",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlertState {
    pub tone: AlertTone,
    pub title: String,
    pub message: String,
    pub lines: Vec<String>,
    pub detail: Option<String>,
}

impl AlertState {
    pub fn new(tone: AlertTone, title: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            tone,
            title: title.into(),
            message: message.into(),
            lines: Vec::new(),
            detail: None,
        }
    }

    pub fn warning(title: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(AlertTone::Warning, title, message)
    }

    pub fn danger(title: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(AlertTone::Danger, title, message)
    }

    pub fn with_lines(mut self, lines: Vec<String>) -> Self {
        self.lines = lines;
        self
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn body_text(&self) -> String {
        if self.lines.is_empty() {
            self.message.clone()
        } else {
            self.lines.join(" ")
        }
    }

    pub fn complete_description(&self) -> String {
        let body = self.body_text();
        match (body.is_empty(), self.detail.as_ref()) {
            (false, Some(detail)) if detail.as_str() != body => format!("{body} {detail}"),
            (false, _) => body,
            (true, Some(detail)) => detail.clone(),
            (true, None) => self.title.clone(),
        }
    }
}

pub fn alert(
    ui: &UiStyle,
    id: impl Into<String>,
    state: AlertState,
    body: Vec<El>,
    actions: Vec<El>,
) -> El {
    let palette = ui.palette;
    let id: String = id.into();
    let tone = state.tone;
    let tone_value = tone.color(palette);
    let color = ui.color(tone_value);
    let glyph = tone.glyph();
    let spoken_description = state.complete_description();
    let AlertState {
        title,
        message,
        lines,
        detail,
        ..
    } = state;
    let has_lines = !lines.is_empty();
    let mut alert_el = col()
        .key(id)
        .role("alert")
        .label(title.clone())
        .description(spoken_description)
        .w_full()
        .min_w(ui.rem(0.0))
        .gap(ui.rem(SPACE_2_REM))
        .padding(ui.rem(SPACE_3_REM))
        .radius(ui.rem(RADIUS_MD_REM))
        .border(ui.rem(HAIRLINE_REM), color)
        .fill(ui.alpha(tone_value, 0.12))
        .child(
            row()
                .w_full()
                .min_w(ui.rem(0.0))
                .items_center()
                .gap(ui.rem(SPACE_2_REM))
                .child(icon_tile(ui, glyph, tone_value))
                .child(
                    body_semibold(ui, title, ui.color(palette.text))
                        .wrap()
                        .min_w(ui.rem(0.0)),
                ),
        );
    if has_lines {
        for line in lines {
            alert_el = alert_el.child(
                body_text(ui, line, ui.color(palette.text))
                    .wrap()
                    .min_w(ui.rem(0.0)),
            );
        }
    } else if !message.is_empty() {
        alert_el = alert_el.child(
            body_text(ui, message, ui.color(palette.text))
                .wrap()
                .min_w(ui.rem(0.0)),
        );
    }
    if let Some(detail) = detail {
        alert_el = alert_el.child(
            caption_text(ui, detail, ui.color(palette.secondary))
                .wrap()
                .min_w(ui.rem(0.0)),
        );
    }
    alert_el = alert_el.children(body);
    if !actions.is_empty() {
        alert_el = alert_el.child(action_row(ui).children(actions));
    }
    alert_el
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusTone {
    Unknown,
    Pending,
    Ready,
    Active,
    Warning,
    Error,
}

impl StatusTone {
    pub fn color(self, palette: Palette) -> u32 {
        match self {
            Self::Unknown => palette.secondary,
            Self::Pending => palette.accent,
            Self::Ready | Self::Active => palette.success,
            Self::Warning => palette.warning,
            Self::Error => palette.danger,
        }
    }

    pub fn is_urgent(self) -> bool {
        matches!(self, Self::Warning | Self::Error)
    }

    pub fn pulses(self) -> bool {
        matches!(self, Self::Pending | Self::Warning | Self::Error)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusDroplet {
    pub key: String,
    pub name: String,
    pub compact_label: String,
    pub state_label: String,
    pub tone: StatusTone,
    pub detail_lines: Vec<String>,
    pub error: Option<String>,
    pub action_hint: Option<String>,
    pub hovered: bool,
    pub open_left: bool,
}

impl StatusDroplet {
    pub fn new(
        key: impl Into<String>,
        name: impl Into<String>,
        compact_label: impl Into<String>,
        state_label: impl Into<String>,
        tone: StatusTone,
    ) -> Self {
        Self {
            key: key.into(),
            name: name.into(),
            compact_label: compact_label.into(),
            state_label: state_label.into(),
            tone,
            detail_lines: Vec::new(),
            error: None,
            action_hint: None,
            hovered: false,
            open_left: false,
        }
    }

    pub fn with_detail_lines(mut self, lines: Vec<String>) -> Self {
        self.detail_lines = lines;
        self
    }

    pub fn with_error(mut self, error: impl Into<String>) -> Self {
        self.error = Some(error.into());
        self
    }

    pub fn with_action_hint(mut self, hint: impl Into<String>) -> Self {
        self.action_hint = Some(hint.into());
        self
    }

    pub fn with_hovered(mut self, hovered: bool) -> Self {
        self.hovered = hovered;
        self
    }

    pub fn with_open_left(mut self, open_left: bool) -> Self {
        self.open_left = open_left;
        self
    }

    pub fn aria_label(&self) -> String {
        format!("{}: {}", self.name, self.state_label)
    }

    pub fn description(&self) -> String {
        let mut description = String::new();
        for detail in &self.detail_lines {
            if !description.is_empty() {
                description.push(' ');
            }
            description.push_str(detail);
        }
        if let Some(error) = &self.error {
            if !description.is_empty() {
                description.push(' ');
            }
            description.push_str(error);
        }
        if description.is_empty() {
            self.name.clone()
        } else {
            description
        }
    }

    pub fn complete_description(&self) -> String {
        match self.action_hint.as_deref().filter(|hint| !hint.is_empty()) {
            Some(hint) => format!("{} {hint}", self.description()),
            None => self.description(),
        }
    }
}

pub fn status_droplet(ui: &UiStyle, status: &StatusDroplet, enabled: bool) -> El {
    let palette = ui.palette;
    let urgent = status.tone.is_urgent() || status.error.is_some();
    let tone = status.tone.color(palette);
    let color = ui.color(tone);
    let border_opacity = if status.hovered {
        0.85
    } else if urgent {
        0.65
    } else {
        0.4
    };
    let fill_opacity = if status.hovered { 0.96 } else { 0.82 };
    let border_width = if status.tone == StatusTone::Error {
        CONTROL_BORDER_REM
    } else {
        HAIRLINE_REM
    };
    let dot = el()
        .size(
            ui.rem(STATUS_DROPLET_DOT_SIZE_REM),
            ui.rem(STATUS_DROPLET_DOT_SIZE_REM),
        )
        .radius(ui.rem(RADIUS_FULL_REM))
        .fill(color);
    let header = row()
        .w_full()
        .min_w(ui.rem(0.0))
        .items_center()
        .justify_between()
        .gap(ui.rem(STATUS_DROPLET_GAP_REM))
        .child(
            row()
                .min_w(ui.rem(0.0))
                .items_center()
                .gap(ui.rem(STATUS_DROPLET_GAP_REM))
                .child(dot)
                .child(single_line_styled(
                    ui,
                    status.compact_label.clone(),
                    BODY_TEXT_REM,
                    FONT_WEIGHT_SEMIBOLD,
                    BODY_LINE_HEIGHT_REM,
                    ui.color(palette.text),
                    false,
                )),
        )
        .child(caption_medium(ui, status.state_label.clone(), color).nowrap());
    let mut droplet = row()
        .key(status.key.clone())
        .role(if enabled { "button" } else { "status" })
        .label(status.aria_label())
        .description(status.complete_description())
        .w_full()
        .min_w(ui.rem(0.0))
        .min_h(ui.rem(STATUS_DROPLET_MIN_HEIGHT_REM))
        .px(ui.rem(STATUS_DROPLET_PADDING_X_REM))
        .py(ui.rem(STATUS_DROPLET_PADDING_Y_REM))
        .items_center()
        .gap(ui.rem(STATUS_DROPLET_GAP_REM))
        .radius(ui.rem(RADIUS_LG_REM))
        .border(ui.rem(border_width), ui.alpha(tone, border_opacity))
        .fill(ui.alpha(palette.surface, fill_opacity))
        .child(header);
    droplet = focus_control(ui, droplet, ui.color(palette.accent), enabled);
    if enabled {
        droplet = droplet
            .cursor(Cursor::Pointer)
            .hover_border(color)
            .hover_fill(ui.alpha(palette.surface, 0.96));
    }
    droplet
}

pub fn status_droplet_action<S: 'static>(
    ui: &UiStyle,
    status: &StatusDroplet,
    enabled: bool,
    action: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let base = status_droplet(ui, status, enabled);
    if enabled { base.on_press(action) } else { base }
}

pub fn status_droplet_popover(
    ui: &UiStyle,
    status: &StatusDroplet,
    action_hint: Option<&str>,
) -> El {
    let palette = ui.palette;
    let tone = status.tone.color(palette);
    let color = ui.color(tone);
    let hint = action_hint.filter(|hint| !hint.is_empty());
    let description = match hint {
        Some(hint) => format!("{} {hint}", status.description()),
        None => status.description(),
    };
    let mut popover = col()
        .key(format!("{}-popover", status.key))
        .role("tooltip")
        .label(format!("{} details", status.name))
        .description(description)
        .w(ui.rem(STATUS_DROPLET_POPOVER_WIDTH_REM))
        .max_w(ui.rem(STATUS_DROPLET_POPOVER_MAX_WIDTH_REM))
        .min_w(ui.rem(0.0))
        .gap(ui.rem(STATUS_DROPLET_GAP_REM))
        .padding(ui.rem(SPACE_3_REM))
        .radius(ui.rem(RADIUS_LG_REM))
        .border(ui.rem(HAIRLINE_REM), ui.alpha(tone, 0.65))
        .fill(ui.color(palette.surface))
        .child(
            caption_semibold(ui, status.name.clone(), color)
                .wrap()
                .min_w(ui.rem(0.0)),
        );
    for detail in &status.detail_lines {
        popover = popover.child(
            caption_text(ui, detail.clone(), ui.color(palette.secondary))
                .wrap()
                .min_w(ui.rem(0.0)),
        );
    }
    if let Some(error) = &status.error {
        popover = popover.child(
            caption_medium(ui, error.clone(), color)
                .wrap()
                .min_w(ui.rem(0.0)),
        );
    }
    if let Some(hint) = hint {
        popover = popover.child(
            caption_medium(ui, hint, ui.color(palette.accent))
                .wrap()
                .min_w(ui.rem(0.0)),
        );
    }
    popover
}

pub fn status_droplet_expanded<S: 'static>(
    ui: &UiStyle,
    status: &StatusDroplet,
    enabled: bool,
    action_hint: Option<&str>,
    action: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let base = status_droplet_action(ui, status, enabled, action);
    if !status.hovered {
        return base;
    }
    let hint = action_hint.or(status.action_hint.as_deref());
    let side = if status.open_left {
        Side::Left
    } else {
        Side::Right
    };
    let popover = status_droplet_popover(ui, status, hint).anchored(
        status.key.clone(),
        side,
        Align::Start,
        ui.rem(STATUS_DROPLET_POPOVER_GAP_REM),
    );
    base.child(popover)
}

#[derive(Clone)]
pub struct NotificationEntry {
    pub key: String,
    pub alert_id: String,
    pub dismiss_selector: String,
    pub dismiss_label: String,
    pub state: AlertState,
    pub body: Vec<El>,
    pub actions: Vec<El>,
}

impl NotificationEntry {
    pub fn new(
        key: impl Into<String>,
        alert_id: impl Into<String>,
        dismiss_selector: impl Into<String>,
        dismiss_label: impl Into<String>,
        state: AlertState,
    ) -> Self {
        Self {
            key: key.into(),
            alert_id: alert_id.into(),
            dismiss_selector: dismiss_selector.into(),
            dismiss_label: dismiss_label.into(),
            state,
            body: Vec::new(),
            actions: Vec::new(),
        }
    }
}

pub fn notification_tray<S: 'static>(
    ui: &UiStyle,
    entries: Vec<NotificationEntry>,
    dismiss: impl Fn(&mut S, &str, &mut Tx) + 'static,
) -> El {
    let palette = ui.palette;
    let dismiss = Rc::new(dismiss);
    let items: Vec<El> = entries
        .into_iter()
        .map(|entry| {
            let NotificationEntry {
                key,
                alert_id,
                dismiss_selector,
                dismiss_label,
                state,
                body,
                mut actions,
            } = entry;
            let dismiss = Rc::clone(&dismiss);
            let dismiss_button = button_with_action(
                ui,
                dismiss_selector,
                dismiss_label,
                ButtonTone::Secondary,
                true,
                move |state: &mut S, tx: &mut Tx| dismiss(state, key.as_str(), tx),
            );
            actions.push(dismiss_button);
            alert(ui, alert_id, state, body, actions)
        })
        .collect();
    let list = col()
        .key("notification-tray-list-content")
        .w_full()
        .min_w(ui.rem(0.0))
        .min_h(ui.rem(0.0))
        .gap(ui.rem(RAIL_CONTROL_GAP_REM))
        .children(items);
    let list_scroll = contained_scroll_auto(ui, "notification-tray-list", list)
        .max_h(ui.rem(NOTIFICATION_TRAY_MAX_HEIGHT_REM));
    col()
        .key("notification-tray")
        .role("complementary")
        .label("Notifications")
        .pin(
            None,
            Some(ui.rem(VIEWPORT_INSET_REM)),
            Some(ui.rem(VIEWPORT_INSET_REM)),
            None,
        )
        .w(ui.rem(NOTIFICATION_TRAY_WIDTH_REM))
        .max_w(ui.rem(NOTIFICATION_TRAY_WIDTH_REM))
        .max_h(ui.rem(NOTIFICATION_TRAY_MAX_HEIGHT_REM))
        .gap(ui.rem(SPACE_2_REM))
        .padding(ui.rem(SPACE_SM_REM))
        .radius(ui.rem(RADIUS_LG_REM))
        .border(ui.rem(HAIRLINE_REM), ui.color(palette.border))
        .fill(ui.color(palette.surface))
        .child(list_scroll)
}
