use rune::{Color, Cursor, El, TextEdit, TextStyle, Tx, col, el, row, text, text_input};

use crate::rune_app::state::AppState;
use crate::rune_ui::palette::{ButtonTone, Palette};
use crate::rune_ui::tokens::rem_size_for_width;

use super::notifications::{ApparatusHealth, ApparatusStatus};

pub const TITLE_TEXT_REM: f32 = 1.0625;
pub const SECTION_TEXT_REM: f32 = 0.9375;
pub const BODY_TEXT_REM: f32 = 0.8125;
pub const CAPTION_TEXT_REM: f32 = 0.6875;
pub const TITLE_LINE_HEIGHT_REM: f32 = 1.375;
pub const SECTION_LINE_HEIGHT_REM: f32 = 1.25;
pub const BODY_LINE_HEIGHT_REM: f32 = 1.125;
pub const CAPTION_LINE_HEIGHT_REM: f32 = 1.0;
pub const CONTROL_MIN_HEIGHT_REM: f32 = 1.75;
pub const PRIMARY_CONTROL_MIN_HEIGHT_REM: f32 = 2.0;
pub const VIEWPORT_INSET_REM: f32 = 0.75;
pub const RAIL_MIN_WIDTH_REM: f32 = 8.75;
pub const RAIL_DEFAULT_WIDTH_REM: f32 = 17.5;
pub const COLUMN_GUTTER_WIDTH_REM: f32 = 0.625;
pub const COLLAPSED_RAIL_WIDTH_REM: f32 = 1.875;
pub const RAIL_DIVIDER_WIDTH_REM: f32 = 0.0625;
pub const RAIL_CONTROL_GAP_REM: f32 = 0.5;
pub const RAIL_SECTION_GAP_REM: f32 = 0.75;
pub const HAIRLINE_REM: f32 = 0.0625;
pub const CONTROL_BORDER_REM: f32 = 0.125;
pub const MIN_PREVIEW_HEIGHT_REM: f32 = 15.0;
pub const COMMAND_PALETTE_WIDTH_REM: f32 = 36.0;
pub const COMMAND_PALETTE_MAX_HEIGHT_REM: f32 = 16.0;
pub const NOTIFICATION_TRAY_WIDTH_REM: f32 = 24.0;
pub const NOTIFICATION_TRAY_MAX_HEIGHT_REM: f32 = 26.0;
pub const STATUS_DROPLET_MIN_HEIGHT_REM: f32 = 1.875;
pub const STATUS_DROPLET_DOT_SIZE_REM: f32 = 0.5;
pub const STATUS_DROPLET_GAP_REM: f32 = 0.375;
pub const STATUS_DROPLET_PADDING_X_REM: f32 = 0.625;
pub const STATUS_DROPLET_PADDING_Y_REM: f32 = 0.375;
pub const RECORDING_TOGGLE_TILE_BASIS_REM: f32 = 7.25;
pub const SESSION_DIAGNOSTICS_MAX_HEIGHT_REM: f32 = 7.5;
pub const SESSION_GUIDANCE_MAX_HEIGHT_REM: f32 = 5.5;
pub const SPACE_XS_REM: f32 = 0.25;
pub const SPACE_SM_REM: f32 = 0.5;
pub const CONTROL_HORIZONTAL_PADDING_REM: f32 = 0.75;
pub const CONTROL_VERTICAL_PADDING_REM: f32 = 0.375;
pub const CONTROL_PADDING_REM: f32 = 0.5;
pub const RADIUS_REM: f32 = 0.5;
pub const SMALL_RADIUS_REM: f32 = 0.25;
pub const SWITCH_TRACK_WIDTH_REM: f32 = 2.75;
pub const SWITCH_TRACK_HEIGHT_REM: f32 = 1.625;
pub const SWITCH_KNOB_SIZE_REM: f32 = 1.25;
pub const SWITCH_TRACK_PADDING_REM: f32 = 0.125;
pub const ICON_BUTTON_MIN_SIZE_REM: f32 = 1.5;
pub const TAB_DRAG_STRIDE_REM: f32 = 6.5;
pub const ALERT_CARD_PADDING_REM: f32 = 0.5;
pub const OVERLAY_BACKDROP_ALPHA: f32 = 0.72;

#[derive(Clone, Copy, Debug)]
pub struct Ui {
    pub rem: f32,
    pub p: Palette,
    pub width: f32,
    pub height: f32,
    pub dark: bool,
}

impl Ui {
    pub fn new(cx: &rune::Cx<AppState>) -> Self {
        let width = cx.window_width();
        let height = cx.window_height();
        let dark = cx.system_dark();
        Self {
            rem: rem_size_for_width(width),
            p: Palette::for_dark(dark),
            width,
            height,
            dark,
        }
    }

    pub fn px(&self, rem_units: f32) -> f32 {
        rem_units * self.rem
    }

    pub fn color(&self, rgb: u32) -> Color {
        Palette::color(rgb)
    }

    pub fn text_color(&self) -> Color {
        self.color(self.p.text)
    }

    pub fn secondary_color(&self) -> Color {
        self.color(self.p.secondary)
    }

    pub fn accent_color(&self) -> Color {
        self.color(self.p.accent)
    }

    pub fn on_accent_color(&self) -> Color {
        self.color(self.p.on_accent)
    }

    pub fn danger_color(&self) -> Color {
        self.color(self.p.danger)
    }

    pub fn on_danger_color(&self) -> Color {
        self.color(self.p.on_danger)
    }

    pub fn warning_color(&self) -> Color {
        self.color(self.p.warning)
    }

    pub fn success_color(&self) -> Color {
        self.color(self.p.success)
    }

    pub fn border_color(&self) -> Color {
        self.color(self.p.border)
    }

    pub fn control_border_color(&self) -> Color {
        self.color(self.p.control_border)
    }

    pub fn surface_color(&self) -> Color {
        self.color(self.p.surface)
    }

    pub fn inset_color(&self) -> Color {
        self.color(self.p.inset)
    }

    pub fn background_color(&self) -> Color {
        self.color(self.p.background)
    }

    pub fn disabled_color(&self) -> Color {
        self.color(self.p.disabled)
    }

    pub fn disabled_text_color(&self) -> Color {
        self.color(self.p.disabled_text)
    }

    pub fn title_style(&self) -> TextStyle {
        TextStyle::new(self.px(TITLE_TEXT_REM), 600.0).lh(self.px(TITLE_LINE_HEIGHT_REM))
    }

    pub fn section_style(&self) -> TextStyle {
        TextStyle::new(self.px(SECTION_TEXT_REM), 600.0).lh(self.px(SECTION_LINE_HEIGHT_REM))
    }

    pub fn body_style(&self) -> TextStyle {
        TextStyle::new(self.px(BODY_TEXT_REM), 450.0).lh(self.px(BODY_LINE_HEIGHT_REM))
    }

    pub fn medium_style(&self) -> TextStyle {
        TextStyle::new(self.px(BODY_TEXT_REM), 600.0).lh(self.px(BODY_LINE_HEIGHT_REM))
    }

    pub fn caption_style(&self) -> TextStyle {
        TextStyle::new(self.px(CAPTION_TEXT_REM), 450.0).lh(self.px(CAPTION_LINE_HEIGHT_REM))
    }

    pub fn caption_strong_style(&self) -> TextStyle {
        TextStyle::new(self.px(CAPTION_TEXT_REM), 650.0).lh(self.px(CAPTION_LINE_HEIGHT_REM))
    }

    pub fn mono_style(&self) -> TextStyle {
        TextStyle::new(self.px(CAPTION_TEXT_REM), 450.0)
            .mono()
            .lh(self.px(CAPTION_LINE_HEIGHT_REM))
    }
}

pub fn pane(ui: Ui, key: &'static str, label: &'static str) -> El {
    col()
        .key(key)
        .role("group")
        .label(label)
        .w_full()
        .min_w(0.0)
        .gap(ui.px(SPACE_SM_REM))
        .padding(ui.px(CONTROL_PADDING_REM))
        .fill(ui.surface_color())
        .border(ui.px(HAIRLINE_REM), ui.border_color())
        .radius(ui.px(RADIUS_REM))
}

pub fn heading(ui: Ui, content: impl Into<String>) -> El {
    text(content.into())
        .font(ui.title_style())
        .color(ui.text_color())
}

pub fn card_title(ui: Ui, content: impl Into<String>) -> El {
    text(content.into())
        .font(ui.section_style())
        .color(ui.text_color())
}

pub fn section_label(ui: Ui, content: &'static str) -> El {
    text(content)
        .font(ui.caption_strong_style())
        .color(ui.secondary_color())
}

pub fn medium(ui: Ui, content: impl Into<String>) -> El {
    text(content.into())
        .font(ui.medium_style())
        .color(ui.text_color())
}

pub fn caption(ui: Ui, content: impl Into<String>) -> El {
    text(content.into())
        .wrap()
        .font(ui.caption_style())
        .color(ui.secondary_color())
}

pub fn caption_colored(ui: Ui, content: impl Into<String>, color: Color) -> El {
    text(content.into())
        .wrap()
        .font(ui.caption_style())
        .color(color)
}

pub fn single_line(ui: Ui, content: impl Into<String>, color: Color) -> El {
    text(content.into())
        .truncate()
        .shrink()
        .font(ui.body_style())
        .color(color)
}

pub fn mono_text(ui: Ui, content: impl Into<String>, color: Color) -> El {
    text(content.into())
        .wrap()
        .selectable(true)
        .font(ui.mono_style())
        .color(color)
}

pub fn divider(ui: Ui) -> El {
    el()
        .w_full()
        .h(ui.px(HAIRLINE_REM))
        .fill(ui.border_color())
        .shrink()
}

pub fn action_row(ui: Ui) -> El {
    row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .flex_wrap()
        .gap(ui.px(SPACE_SM_REM))
}

pub fn tone_colors(ui: Ui, tone: ButtonTone, enabled: bool) -> (Color, Color, Color) {
    if !enabled {
        return (
            ui.disabled_color(),
            ui.disabled_text_color(),
            ui.disabled_color(),
        );
    }
    match tone {
        ButtonTone::Primary => (ui.accent_color(), ui.on_accent_color(), ui.accent_color()),
        ButtonTone::Secondary => (
            ui.inset_color(),
            ui.text_color(),
            ui.control_border_color(),
        ),
        ButtonTone::Danger => (ui.danger_color(), ui.on_danger_color(), ui.danger_color()),
    }
}

fn styled_control(
    ui: Ui,
    key: impl Into<String>,
    label: String,
    role: &'static str,
    tone: ButtonTone,
    enabled: bool,
    checked: Option<bool>,
) -> El {
    let (fill, foreground, border) = tone_colors(ui, tone, enabled);
    let mut element = el()
        .key(key.into())
        .role(role)
        .label(label.clone())
        .description(label.clone())
        .disabled(!enabled)
        .focusable(enabled)
        .min_h(ui.px(CONTROL_MIN_HEIGHT_REM))
        .px(ui.px(CONTROL_HORIZONTAL_PADDING_REM))
        .py(ui.px(CONTROL_VERTICAL_PADDING_REM))
        .items_center()
        .justify_center()
        .gap(ui.px(SPACE_XS_REM))
        .radius(ui.px(SMALL_RADIUS_REM))
        .fill(fill)
        .border(ui.px(CONTROL_BORDER_REM), border)
        .focus_border(ui.accent_color())
        .child(
            text(label)
                .font(ui.medium_style())
                .color(foreground)
                .truncate()
                .shrink(),
        );
    if let Some(selected) = checked {
        element = element.checked(selected).a11y_selected(selected);
    }
    if enabled {
        element = element.cursor(Cursor::Pointer).hover(ui.accent_color().alpha(0.12));
    }
    element
}

pub fn button(
    ui: Ui,
    key: impl Into<String>,
    label: impl Into<String>,
    tone: ButtonTone,
    enabled: bool,
    on_press: impl Fn(&mut AppState, &mut Tx) + 'static,
) -> El {
    let element = styled_control(
        ui,
        key,
        label.into(),
        "button",
        tone,
        enabled,
        None,
    );
    if enabled {
        element.on_press(move |state: &mut AppState, tx: &mut Tx| on_press(state, tx))
    } else {
        element
    }
}

pub fn tab_button(
    ui: Ui,
    key: impl Into<String>,
    label: impl Into<String>,
    selected: bool,
    enabled: bool,
    on_press: impl Fn(&mut AppState, &mut Tx) + 'static,
) -> El {
    let tone = if selected {
        ButtonTone::Primary
    } else {
        ButtonTone::Secondary
    };
    let element = styled_control(ui, key, label.into(), "tab", tone, enabled, Some(selected));
    if enabled {
        element.on_press(move |state: &mut AppState, tx: &mut Tx| on_press(state, tx))
    } else {
        element
    }
}

pub fn radio_button(
    ui: Ui,
    key: impl Into<String>,
    label: impl Into<String>,
    description: String,
    selected: bool,
    enabled: bool,
    on_press: impl Fn(&mut AppState, &mut Tx) + 'static,
) -> El {
    let tone = if selected {
        ButtonTone::Primary
    } else {
        ButtonTone::Secondary
    };
    let element = styled_control(ui, key, label.into(), "radio", tone, enabled, Some(selected))
        .description(description);
    if enabled {
        element.on_press(move |state: &mut AppState, tx: &mut Tx| on_press(state, tx))
    } else {
        element
    }
}

pub fn icon_button(
    ui: Ui,
    key: impl Into<String>,
    label: impl Into<String>,
    glyph: &'static str,
    enabled: bool,
    on_press: impl Fn(&mut AppState, &mut Tx) + 'static,
) -> El {
    let label = label.into();
    let (fill, foreground, border) = tone_colors(ui, ButtonTone::Secondary, enabled);
    let mut element = el()
        .key(key.into())
        .role("button")
        .label(label.clone())
        .description(label)
        .disabled(!enabled)
        .focusable(enabled)
        .min_w(ui.px(ICON_BUTTON_MIN_SIZE_REM))
        .min_h(ui.px(ICON_BUTTON_MIN_SIZE_REM))
        .items_center()
        .justify_center()
        .radius(ui.px(SMALL_RADIUS_REM))
        .fill(fill)
        .border(ui.px(CONTROL_BORDER_REM), border)
        .focus_border(ui.accent_color())
        .child(text(glyph).font(ui.body_style()).color(foreground));
    if enabled {
        element = element
            .cursor(Cursor::Pointer)
            .hover(ui.accent_color().alpha(0.12))
            .on_press(move |state: &mut AppState, tx: &mut Tx| on_press(state, tx));
    }
    element
}

pub fn toggle_switch(
    ui: Ui,
    key: impl Into<String>,
    label: impl Into<String>,
    checked: bool,
    enabled: bool,
    on_press: impl Fn(&mut AppState, &mut Tx) + 'static,
) -> El {
    let label = label.into();
    let fill = if !enabled {
        ui.disabled_color()
    } else if checked {
        ui.color(ui.p.switch_on)
    } else {
        ui.inset_color()
    };
    let border = if !enabled {
        ui.disabled_color()
    } else if checked {
        ui.color(ui.p.switch_on)
    } else {
        ui.control_border_color()
    };
    let mut track = row()
        .key(key.into())
        .role("switch")
        .label(label.clone())
        .description(label)
        .checked(checked)
        .disabled(!enabled)
        .focusable(enabled)
        .w(ui.px(SWITCH_TRACK_WIDTH_REM))
        .h(ui.px(SWITCH_TRACK_HEIGHT_REM))
        .padding(ui.px(SWITCH_TRACK_PADDING_REM))
        .items_center()
        .radius(ui.px(SWITCH_TRACK_HEIGHT_REM * 0.5))
        .fill(fill)
        .border(ui.px(HAIRLINE_REM), border)
        .focus_border(ui.accent_color());
    track = if checked {
        track.justify_end()
    } else {
        track.justify_start()
    };
    track = track.child(
        el()
            .w(ui.px(SWITCH_KNOB_SIZE_REM))
            .h(ui.px(SWITCH_KNOB_SIZE_REM))
            .radius(ui.px(SWITCH_KNOB_SIZE_REM * 0.5))
            .fill(ui.color(ui.p.switch_knob)),
    );
    if enabled {
        track = track
            .cursor(Cursor::Pointer)
            .on_press(move |state: &mut AppState, tx: &mut Tx| on_press(state, tx));
    }
    track
}

pub fn rename_field(
    ui: Ui,
    key: &'static str,
    label: &'static str,
    edit: &TextEdit,
    placeholder: &'static str,
) -> El {
    text_input(edit, ui.body_style())
        .key(key)
        .label(label)
        .placeholder(placeholder, ui.secondary_color())
        .color(ui.text_color())
        .caret(ui.accent_color(), ui.accent_color().alpha(0.25))
        .single_line()
        .max_len(255)
        .w_full()
        .min_w(0.0)
        .min_h(ui.px(CONTROL_MIN_HEIGHT_REM))
        .px(ui.px(SPACE_SM_REM))
        .py(ui.px(SPACE_XS_REM))
        .radius(ui.px(SMALL_RADIUS_REM))
        .fill(ui.inset_color())
        .border(ui.px(HAIRLINE_REM), ui.control_border_color())
        .focus_border(ui.accent_color())
        .on_mount(move |_state: &mut AppState, tx: &mut Tx| {
            tx.focus(key, false);
        })
}

pub fn contained_scroll(key: impl Into<String>) -> El {
    col()
        .key(key.into())
        .w_full()
        .min_w(0.0)
        .min_h(0.0)
        .scroll(rune::ScrollSpec::default())
        .overscroll_behavior(rune::OverscrollBehavior::Contain)
}

pub fn chip(ui: Ui, key: &'static str, label: impl Into<String>, color: Color) -> El {
    let label = label.into();
    el()
        .key(key)
        .role("status")
        .label(label.clone())
        .px(ui.px(SPACE_SM_REM))
        .py(ui.px(SPACE_XS_REM))
        .items_center()
        .radius(ui.px(SMALL_RADIUS_REM))
        .fill(ui.inset_color())
        .border(ui.px(HAIRLINE_REM), ui.border_color())
        .child(
            text(label)
                .font(ui.caption_style())
                .color(color)
                .truncate()
                .shrink(),
        )
}

pub fn apparatus_health_color(ui: Ui, health: ApparatusHealth) -> Color {
    ui.color(health.color(ui.p))
}

pub fn status_droplet(
    ui: Ui,
    status: &ApparatusStatus,
    enabled: bool,
    on_press: impl Fn(&mut AppState, &mut Tx) + 'static,
) -> El {
    let health = apparatus_health_color(ui, status.health);
    let dot = el()
        .w(ui.px(STATUS_DROPLET_DOT_SIZE_REM))
        .h(ui.px(STATUS_DROPLET_DOT_SIZE_REM))
        .radius(ui.px(STATUS_DROPLET_DOT_SIZE_REM * 0.5))
        .fill(health)
        .shrink();
    let mut element = el()
        .key(status.kind.key())
        .role("button")
        .label(status.aria_label())
        .description(status.description())
        .aria_disabled(!enabled)
        .focusable(enabled)
        .w_full()
        .min_w(0.0)
        .min_h(ui.px(STATUS_DROPLET_MIN_HEIGHT_REM))
        .px(ui.px(STATUS_DROPLET_PADDING_X_REM))
        .py(ui.px(STATUS_DROPLET_PADDING_Y_REM))
        .gap(ui.px(STATUS_DROPLET_GAP_REM))
        .items_center()
        .radius(ui.px(SMALL_RADIUS_REM))
        .fill(ui.inset_color())
        .border(ui.px(HAIRLINE_REM), ui.border_color())
        .child(dot)
        .child(
            text(status.compact_label)
                .font(ui.caption_strong_style())
                .color(ui.text_color())
                .truncate()
                .shrink(),
        )
        .child(
            text(status.state_label.clone())
                .font(ui.caption_style())
                .color(health)
                .truncate()
                .shrink(),
        );
    if enabled {
        element = element
            .cursor(Cursor::Pointer)
            .hover(ui.accent_color().alpha(0.10))
            .on_press(move |state: &mut AppState, tx: &mut Tx| on_press(state, tx));
    }
    element
}


