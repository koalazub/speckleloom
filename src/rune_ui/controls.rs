use rune::{Align, Color, Cursor, El, HasPopup, Orientation, Side, Tx, col, el, row};

use crate::rune_ui::palette::ButtonTone;
use crate::rune_ui::style::{
    body_medium, body_text, caption_medium, caption_text, focus_control, single_line_styled,
    text_styled,
};
use crate::rune_ui::surfaces::icon_tile;
use crate::rune_ui::tokens::{
    BODY_LINE_HEIGHT_REM, BODY_TEXT_REM, CAPTION_LINE_HEIGHT_REM, CAPTION_TEXT_REM,
    CHECKBOX_CONTROL_MIN_HEIGHT_REM, COMPACT_CONTROL_PADDING_REM, CONTROL_BORDER_REM,
    CONTROL_HORIZONTAL_PADDING_REM, CONTROL_MIN_HEIGHT_REM, CONTROL_VERTICAL_PADDING_REM,
    FONT_WEIGHT_MEDIUM, FONT_WEIGHT_NORMAL, FONT_WEIGHT_SEMIBOLD, HAIRLINE_REM,
    ICON_BUTTON_MIN_SIZE_REM, POPUP_MENU_MIN_WIDTH_REM, PRIMARY_CONTROL_MIN_HEIGHT_REM,
    RADIUS_FULL_REM, RADIUS_LG_REM, RADIUS_MD_REM, RADIUS_SM_REM, SECTION_LINE_HEIGHT_REM,
    SECTION_TEXT_REM, SEGMENTED_CONTROL_HEIGHT_REM, SETTINGS_ROW_MIN_HEIGHT_REM, SPACE_1_REM,
    SPACE_2_REM, SPACE_3_REM, SPACE_4_REM, SWITCH_KNOB_SIZE_REM, SWITCH_KNOB_TRAVEL_INSET_REM,
    SWITCH_TRACK_HEIGHT_REM, SWITCH_TRACK_PADDING_REM, SWITCH_TRACK_WIDTH_REM, UiStyle,
};

struct ButtonColors {
    background: Option<Color>,
    foreground: Color,
    border: Color,
    focus: Color,
}

fn button_colors(ui: &UiStyle, tone: ButtonTone, enabled: bool) -> ButtonColors {
    let palette = ui.palette;
    if !enabled {
        return ButtonColors {
            background: Some(ui.color(palette.disabled)),
            foreground: ui.color(palette.disabled_text),
            border: ui.color(palette.border),
            focus: ui.color(palette.accent),
        };
    }
    match tone {
        ButtonTone::Primary => ButtonColors {
            background: Some(ui.color(palette.accent)),
            foreground: ui.color(palette.on_accent),
            border: ui.color(palette.accent),
            focus: ui.color(palette.on_accent),
        },
        ButtonTone::Secondary => ButtonColors {
            background: Some(ui.color(palette.surface)),
            foreground: ui.color(palette.text),
            border: ui.color(palette.control_border),
            focus: ui.color(palette.accent),
        },
        ButtonTone::Danger => ButtonColors {
            background: Some(ui.color(palette.danger)),
            foreground: ui.color(palette.on_danger),
            border: ui.color(palette.danger),
            focus: ui.color(palette.on_danger),
        },
        ButtonTone::Ghost => ButtonColors {
            background: None,
            foreground: ui.color(palette.text),
            border: Color::TRANSPARENT,
            focus: ui.color(palette.accent),
        },
    }
}

fn emphasized(tone: ButtonTone) -> bool {
    matches!(tone, ButtonTone::Primary | ButtonTone::Danger)
}

fn build_button(
    ui: &UiStyle,
    key: impl Into<String>,
    label: impl Into<String>,
    tone: ButtonTone,
    enabled: bool,
    compact: bool,
    description: Option<String>,
) -> El {
    let palette = ui.palette;
    let key: String = key.into();
    let label: String = label.into();
    let colors = button_colors(ui, tone, enabled);
    let min_height = if emphasized(tone) && !compact {
        PRIMARY_CONTROL_MIN_HEIGHT_REM
    } else {
        CONTROL_MIN_HEIGHT_REM
    };
    let padding_x = if compact {
        COMPACT_CONTROL_PADDING_REM
    } else {
        CONTROL_HORIZONTAL_PADDING_REM
    };
    let size = if compact {
        CAPTION_TEXT_REM
    } else {
        BODY_TEXT_REM
    };
    let line_height = if compact {
        CAPTION_LINE_HEIGHT_REM
    } else {
        BODY_LINE_HEIGHT_REM
    };
    let background = colors.background;
    let mut button = row()
        .key(key)
        .role("button")
        .label(label.clone())
        .disabled(!enabled)
        .min_h(ui.rem(min_height))
        .px(ui.rem(padding_x))
        .items_center()
        .justify_center()
        .border(ui.rem(CONTROL_BORDER_REM), colors.border)
        .radius(ui.rem(RADIUS_MD_REM))
        .child(single_line_styled(
            ui,
            label,
            size,
            FONT_WEIGHT_MEDIUM,
            line_height,
            colors.foreground,
            false,
        ));
    if let Some(background) = background {
        button = button.fill(background);
    }
    if let Some(description) = description {
        button = button.description(description);
    }
    button = focus_control(ui, button, colors.focus, enabled);
    if enabled {
        button = button.cursor(Cursor::Pointer).hover_border(ui.color(palette.accent));
        if matches!(tone, ButtonTone::Secondary | ButtonTone::Ghost) {
            button = button.hover_fill(ui.color(palette.inset));
        }
    }
    button
}

pub fn button(
    ui: &UiStyle,
    key: impl Into<String>,
    label: impl Into<String>,
    tone: ButtonTone,
    enabled: bool,
) -> El {
    build_button(ui, key, label, tone, enabled, false, None)
}

pub fn button_compact(
    ui: &UiStyle,
    key: impl Into<String>,
    label: impl Into<String>,
    tone: ButtonTone,
    enabled: bool,
) -> El {
    build_button(ui, key, label, tone, enabled, true, None)
}

pub fn primary_button(
    ui: &UiStyle,
    key: impl Into<String>,
    label: impl Into<String>,
    enabled: bool,
) -> El {
    button(ui, key, label, ButtonTone::Primary, enabled)
}

pub fn secondary_button(
    ui: &UiStyle,
    key: impl Into<String>,
    label: impl Into<String>,
    enabled: bool,
) -> El {
    button(ui, key, label, ButtonTone::Secondary, enabled)
}

pub fn danger_button(
    ui: &UiStyle,
    key: impl Into<String>,
    label: impl Into<String>,
    enabled: bool,
) -> El {
    button(ui, key, label, ButtonTone::Danger, enabled)
}

pub fn ghost_button(
    ui: &UiStyle,
    key: impl Into<String>,
    label: impl Into<String>,
    enabled: bool,
) -> El {
    button(ui, key, label, ButtonTone::Ghost, enabled)
}

pub fn button_with_action<S: 'static>(
    ui: &UiStyle,
    key: impl Into<String>,
    label: impl Into<String>,
    tone: ButtonTone,
    enabled: bool,
    action: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let base = build_button(ui, key, label, tone, enabled, false, None);
    if enabled { base.on_press(action) } else { base }
}

pub fn button_with_reason<S: 'static>(
    ui: &UiStyle,
    key: impl Into<String>,
    label: impl Into<String>,
    tone: ButtonTone,
    enabled: bool,
    disabled_reason: Option<&str>,
    action: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let description = if enabled {
        None
    } else {
        Some(
            disabled_reason
                .unwrap_or("Unavailable. See the control-group status for the reason.")
                .to_owned(),
        )
    };
    let base = build_button(ui, key, label, tone, enabled, false, description);
    if enabled { base.on_press(action) } else { base }
}

pub fn icon_button(
    ui: &UiStyle,
    key: impl Into<String>,
    label: impl Into<String>,
    glyph: impl Into<String>,
    enabled: bool,
) -> El {
    let palette = ui.palette;
    let key: String = key.into();
    let label: String = label.into();
    let mut button = row()
        .key(key)
        .role("button")
        .label(label.clone())
        .description(label.clone())
        .help(label)
        .disabled(!enabled)
        .min_w(ui.rem(ICON_BUTTON_MIN_SIZE_REM))
        .min_h(ui.rem(ICON_BUTTON_MIN_SIZE_REM))
        .items_center()
        .justify_center()
        .radius(ui.rem(RADIUS_MD_REM))
        .border(ui.rem(HAIRLINE_REM), ui.color(palette.control_border))
        .fill(ui.color(if enabled {
            palette.surface
        } else {
            palette.disabled
        }))
        .child(text_styled(
            ui,
            glyph,
            SECTION_TEXT_REM,
            FONT_WEIGHT_NORMAL,
            SECTION_LINE_HEIGHT_REM,
            ui.color(if enabled {
                palette.text
            } else {
                palette.disabled_text
            }),
            false,
        ));
    button = focus_control(ui, button, ui.color(palette.accent), enabled);
    if enabled {
        button = button
            .cursor(Cursor::Pointer)
            .hover_border(ui.color(palette.accent));
    }
    button
}

pub fn icon_button_with_action<S: 'static>(
    ui: &UiStyle,
    key: impl Into<String>,
    label: impl Into<String>,
    glyph: impl Into<String>,
    enabled: bool,
    action: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let base = icon_button(ui, key, label, glyph, enabled);
    if enabled { base.on_press(action) } else { base }
}

pub fn choice_button_element(
    ui: &UiStyle,
    key: impl Into<String>,
    label: impl Into<String>,
    selected: bool,
) -> El {
    let palette = ui.palette;
    let key: String = key.into();
    let label: String = label.into();
    let display = if selected {
        format!("✓ {label}")
    } else {
        label.clone()
    };
    let button = row()
        .key(key)
        .role("button")
        .label(label)
        .a11y_selected(selected)
        .min_h(ui.rem(CONTROL_MIN_HEIGHT_REM))
        .px(ui.rem(CONTROL_HORIZONTAL_PADDING_REM))
        .items_center()
        .justify_center()
        .border(ui.rem(CONTROL_BORDER_REM), ui.color(palette.control_border))
        .radius(ui.rem(RADIUS_MD_REM))
        .fill(ui.color(if selected {
            palette.surface
        } else {
            palette.inset
        }))
        .cursor(Cursor::Pointer)
        .child(single_line_styled(
            ui,
            display,
            BODY_TEXT_REM,
            if selected {
                FONT_WEIGHT_SEMIBOLD
            } else {
                FONT_WEIGHT_NORMAL
            },
            BODY_LINE_HEIGHT_REM,
            ui.color(palette.text),
            false,
        ));
    focus_control(ui, button, ui.color(palette.accent), true)
}

pub fn choice_button<S: 'static>(
    ui: &UiStyle,
    key: impl Into<String>,
    label: impl Into<String>,
    selected: bool,
    action: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    choice_button_element(ui, key, label, selected).on_press(action)
}

pub fn segmented_choice<S: 'static>(
    ui: &UiStyle,
    id: &'static str,
    label: impl Into<String>,
    description: impl Into<String>,
    selected: bool,
    action: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let palette = ui.palette;
    let label: String = label.into();
    let choice = row()
        .key(id)
        .role("radio")
        .label(label.clone())
        .description(description)
        .checked(selected)
        .items_center()
        .justify_center()
        .min_h(ui.rem(SEGMENTED_CONTROL_HEIGHT_REM))
        .px(ui.rem(CONTROL_HORIZONTAL_PADDING_REM))
        .radius(ui.rem(RADIUS_SM_REM))
        .border(
            ui.rem(HAIRLINE_REM),
            ui.color(if selected {
                palette.border
            } else {
                palette.inset
            }),
        )
        .fill(ui.color(if selected {
            palette.surface
        } else {
            palette.inset
        }))
        .cursor(Cursor::Pointer)
        .child(single_line_styled(
            ui,
            label,
            BODY_TEXT_REM,
            if selected {
                FONT_WEIGHT_SEMIBOLD
            } else {
                FONT_WEIGHT_NORMAL
            },
            BODY_LINE_HEIGHT_REM,
            ui.color(if selected {
                palette.text
            } else {
                palette.secondary
            }),
            false,
        ));
    focus_control(ui, choice, ui.color(palette.accent), true).on_press(action)
}

pub fn segmented_control(
    ui: &UiStyle,
    id: &'static str,
    label: impl Into<String>,
    segments: Vec<El>,
) -> El {
    let palette = ui.palette;
    row()
        .key(id)
        .role("radiogroup")
        .label(label)
        .items_center()
        .gap(ui.rem(SPACE_1_REM))
        .padding(ui.rem(SPACE_1_REM))
        .radius(ui.rem(RADIUS_MD_REM))
        .border(ui.rem(HAIRLINE_REM), ui.color(palette.border))
        .fill(ui.color(palette.inset))
        .children(segments)
}

pub fn toggle_switch<S: 'static>(
    ui: &UiStyle,
    id: &'static str,
    label: impl Into<String>,
    description: impl Into<String>,
    selected: bool,
    action: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let palette = ui.palette;
    let mut knob = el()
        .size(
            ui.rem(SWITCH_KNOB_SIZE_REM),
            ui.rem(SWITCH_KNOB_SIZE_REM),
        )
        .radius(ui.rem(RADIUS_FULL_REM))
        .fill(ui.color(palette.switch_knob));
    if selected {
        knob = knob.ml(ui.rem(
            SWITCH_TRACK_WIDTH_REM - SWITCH_KNOB_SIZE_REM - SWITCH_KNOB_TRAVEL_INSET_REM,
        ));
    }
    let switch = row()
        .key(id)
        .role("switch")
        .label(label)
        .description(description)
        .checked(selected)
        .w(ui.rem(SWITCH_TRACK_WIDTH_REM))
        .h(ui.rem(SWITCH_TRACK_HEIGHT_REM))
        .items_center()
        .px(ui.rem(SWITCH_TRACK_PADDING_REM))
        .radius(ui.rem(RADIUS_FULL_REM))
        .border(
            ui.rem(HAIRLINE_REM),
            ui.color(if selected {
                palette.switch_on
            } else {
                palette.control_border
            }),
        )
        .fill(ui.color(if selected {
            palette.switch_on
        } else {
            palette.disabled
        }))
        .cursor(Cursor::Pointer)
        .child(knob);
    focus_control(ui, switch, ui.color(palette.accent), true).on_press(action)
}

pub fn checkbox_control(
    ui: &UiStyle,
    key: impl Into<String>,
    label: impl Into<String>,
    checked: bool,
    enabled: bool,
) -> El {
    let palette = ui.palette;
    let key: String = key.into();
    let label: String = label.into();
    let display = format!("{} {label}", if checked { "☑" } else { "□" });
    let mut control = row()
        .key(key)
        .role("checkbox")
        .label(label)
        .checked(checked)
        .disabled(!enabled)
        .min_h(ui.rem(CHECKBOX_CONTROL_MIN_HEIGHT_REM))
        .px(ui.rem(CONTROL_HORIZONTAL_PADDING_REM))
        .py(ui.rem(CONTROL_VERTICAL_PADDING_REM))
        .border(ui.rem(HAIRLINE_REM), ui.color(palette.border))
        .radius(ui.rem(RADIUS_MD_REM))
        .fill(ui.color(if enabled {
            palette.inset
        } else {
            palette.disabled
        }))
        .child(single_line_styled(
            ui,
            display,
            BODY_TEXT_REM,
            FONT_WEIGHT_NORMAL,
            BODY_LINE_HEIGHT_REM,
            ui.color(if enabled {
                palette.text
            } else {
                palette.disabled_text
            }),
            false,
        ));
    control = focus_control(ui, control, ui.color(palette.accent), enabled);
    if enabled {
        control = control.cursor(Cursor::Pointer);
    }
    control
}

pub fn boolean_control<S: 'static>(
    ui: &UiStyle,
    key: impl Into<String>,
    label: impl Into<String>,
    checked: bool,
    enabled: bool,
    action: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let base = checkbox_control(ui, key, label, checked, enabled);
    if enabled { base.on_press(action) } else { base }
}

pub fn radio_control(
    ui: &UiStyle,
    key: impl Into<String>,
    label: impl Into<String>,
    description: impl Into<String>,
    selected: bool,
    enabled: bool,
) -> El {
    let palette = ui.palette;
    let key: String = key.into();
    let label: String = label.into();
    let display = format!("{} {label}", if selected { "◉" } else { "○" });
    let mut control = row()
        .key(key)
        .role("radio")
        .label(label)
        .description(description)
        .checked(selected)
        .disabled(!enabled)
        .min_h(ui.rem(CONTROL_MIN_HEIGHT_REM))
        .px(ui.rem(CONTROL_HORIZONTAL_PADDING_REM))
        .py(ui.rem(CONTROL_VERTICAL_PADDING_REM))
        .items_center()
        .gap(ui.rem(SPACE_2_REM))
        .border(
            ui.rem(HAIRLINE_REM),
            ui.color(if selected {
                palette.accent
            } else {
                palette.border
            }),
        )
        .radius(ui.rem(RADIUS_MD_REM))
        .fill(ui.color(if enabled {
            palette.inset
        } else {
            palette.disabled
        }))
        .child(single_line_styled(
            ui,
            display,
            BODY_TEXT_REM,
            if selected {
                FONT_WEIGHT_SEMIBOLD
            } else {
                FONT_WEIGHT_NORMAL
            },
            BODY_LINE_HEIGHT_REM,
            ui.color(if enabled {
                palette.text
            } else {
                palette.disabled_text
            }),
            false,
        ));
    control = focus_control(ui, control, ui.color(palette.accent), enabled);
    if enabled {
        control = control.cursor(Cursor::Pointer);
    }
    control
}

pub fn radio_button<S: 'static>(
    ui: &UiStyle,
    key: impl Into<String>,
    label: impl Into<String>,
    description: impl Into<String>,
    selected: bool,
    enabled: bool,
    action: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let base = radio_control(ui, key, label, description, selected, enabled);
    if enabled { base.on_press(action) } else { base }
}

pub fn disclosure_control(
    ui: &UiStyle,
    key: impl Into<String>,
    label: impl Into<String>,
    expanded: bool,
) -> El {
    let palette = ui.palette;
    let key: String = key.into();
    let label: String = label.into();
    let display = format!("{} {label}", if expanded { "▾" } else { "▸" });
    let control = row()
        .key(key)
        .role("button")
        .label(label)
        .expanded(expanded)
        .w_full()
        .min_w(ui.rem(0.0))
        .min_h(ui.rem(CONTROL_MIN_HEIGHT_REM))
        .px(ui.rem(CONTROL_HORIZONTAL_PADDING_REM))
        .py(ui.rem(CONTROL_VERTICAL_PADDING_REM))
        .items_center()
        .border(ui.rem(HAIRLINE_REM), ui.color(palette.control_border))
        .radius(ui.rem(RADIUS_MD_REM))
        .fill(ui.color(palette.inset))
        .cursor(Cursor::Pointer)
        .child(single_line_styled(
            ui,
            display,
            BODY_TEXT_REM,
            FONT_WEIGHT_NORMAL,
            BODY_LINE_HEIGHT_REM,
            ui.color(palette.text),
            false,
        ));
    focus_control(ui, control, ui.color(palette.accent), true)
}

pub fn disclosure_button<S: 'static>(
    ui: &UiStyle,
    key: impl Into<String>,
    label: impl Into<String>,
    expanded: bool,
    toggle: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    disclosure_control(ui, key, label, expanded).on_press(toggle)
}

pub fn view_tab<S: 'static>(
    ui: &UiStyle,
    id: &'static str,
    label: impl Into<String>,
    description: impl Into<String>,
    selected: bool,
    action: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let palette = ui.palette;
    let label: String = label.into();
    let tab = row()
        .key(id)
        .role("tab")
        .label(label.clone())
        .description(description)
        .checked(selected)
        .min_h(ui.rem(SEGMENTED_CONTROL_HEIGHT_REM))
        .px(ui.rem(SPACE_2_REM))
        .items_center()
        .gap(ui.rem(SPACE_2_REM))
        .radius(ui.rem(RADIUS_SM_REM))
        .border(
            ui.rem(HAIRLINE_REM),
            ui.color(if selected {
                palette.border
            } else {
                palette.inset
            }),
        )
        .fill(ui.color(if selected {
            palette.surface
        } else {
            palette.inset
        }))
        .cursor(Cursor::Pointer)
        .hover_border(ui.color(palette.accent))
        .child(caption_text(ui, "⠿", ui.color(palette.secondary)).nowrap())
        .child(single_line_styled(
            ui,
            label,
            BODY_TEXT_REM,
            if selected {
                FONT_WEIGHT_SEMIBOLD
            } else {
                FONT_WEIGHT_NORMAL
            },
            BODY_LINE_HEIGHT_REM,
            ui.color(if selected {
                palette.text
            } else {
                palette.secondary
            }),
            false,
        ));
    focus_control(ui, tab, ui.color(palette.accent), true).on_press(action)
}

pub fn tab_strip(
    ui: &UiStyle,
    id: &'static str,
    label: impl Into<String>,
    tabs: Vec<El>,
) -> El {
    row()
        .key(id)
        .role("tablist")
        .label(label)
        .orientation(Orientation::Horizontal)
        .items_center()
        .gap(ui.rem(SPACE_1_REM))
        .children(tabs)
}

pub fn view_tab_remove_button<S: 'static>(
    ui: &UiStyle,
    id: &'static str,
    label: impl Into<String>,
    description: impl Into<String>,
    action: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let palette = ui.palette;
    let button = row()
        .key(id)
        .role("button")
        .label(label)
        .description(description)
        .size(
            ui.rem(ICON_BUTTON_MIN_SIZE_REM),
            ui.rem(ICON_BUTTON_MIN_SIZE_REM),
        )
        .items_center()
        .justify_center()
        .radius(ui.rem(RADIUS_SM_REM))
        .border(ui.rem(HAIRLINE_REM), ui.color(palette.border))
        .fill(ui.color(palette.inset))
        .cursor(Cursor::Pointer)
        .hover_border(ui.color(palette.accent))
        .child(
            text_styled(
                ui,
                "×",
                BODY_TEXT_REM,
                FONT_WEIGHT_NORMAL,
                BODY_LINE_HEIGHT_REM,
                ui.color(palette.secondary),
                false,
            )
            .nowrap(),
        );
    focus_control(ui, button, ui.color(palette.accent), true).on_press(action)
}

pub fn popup_menu_button<S: 'static>(
    ui: &UiStyle,
    id: &'static str,
    label: impl Into<String>,
    description: impl Into<String>,
    open: bool,
    action: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let palette = ui.palette;
    let label: String = label.into();
    let trigger = row()
        .key(id)
        .role("button")
        .label(format!("{label}, open choices"))
        .description(description)
        .expanded(open)
        .has_popup(HasPopup::Menu)
        .min_w(ui.rem(POPUP_MENU_MIN_WIDTH_REM))
        .min_h(ui.rem(CONTROL_MIN_HEIGHT_REM))
        .px(ui.rem(CONTROL_HORIZONTAL_PADDING_REM))
        .items_center()
        .justify_between()
        .gap(ui.rem(SPACE_2_REM))
        .radius(ui.rem(RADIUS_MD_REM))
        .border(ui.rem(HAIRLINE_REM), ui.color(palette.border))
        .fill(ui.color(palette.surface))
        .cursor(Cursor::Pointer)
        .hover_border(ui.color(palette.accent))
        .child(single_line_styled(
            ui,
            label,
            BODY_TEXT_REM,
            FONT_WEIGHT_NORMAL,
            BODY_LINE_HEIGHT_REM,
            ui.color(palette.text),
            false,
        ))
        .child(body_text(
            ui,
            if open { "▴" } else { "▾" },
            ui.color(palette.secondary),
        ));
    focus_control(ui, trigger, ui.color(palette.accent), true).on_press(action)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PopupMenuItemSpec {
    pub id: &'static str,
    pub label: String,
    pub detail: String,
    pub aria_description: String,
    pub selected: bool,
}

impl PopupMenuItemSpec {
    pub fn new(id: &'static str, label: impl Into<String>) -> Self {
        Self {
            id,
            label: label.into(),
            detail: String::new(),
            aria_description: String::new(),
            selected: false,
        }
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = detail.into();
        self
    }

    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.aria_description = description.into();
        self
    }

    pub fn with_selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }
}

pub fn popup_menu_item<S: 'static>(
    ui: &UiStyle,
    spec: PopupMenuItemSpec,
    action: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let palette = ui.palette;
    let PopupMenuItemSpec {
        id,
        label,
        detail,
        aria_description,
        selected,
    } = spec;
    let foreground = if selected {
        palette.on_accent
    } else {
        palette.text
    };
    let item = row()
        .key(id)
        .role("menuitemradio")
        .label(label.clone())
        .description(aria_description)
        .checked(selected)
        .w_full()
        .min_w(ui.rem(0.0))
        .min_h(ui.rem(CONTROL_MIN_HEIGHT_REM))
        .px(ui.rem(CONTROL_HORIZONTAL_PADDING_REM))
        .py(ui.rem(SPACE_1_REM))
        .items_center()
        .justify_between()
        .gap(ui.rem(SPACE_3_REM))
        .radius(ui.rem(RADIUS_SM_REM))
        .fill(ui.color(if selected {
            palette.accent
        } else {
            palette.surface
        }))
        .cursor(Cursor::Pointer)
        .child(
            row()
                .items_center()
                .gap(ui.rem(SPACE_2_REM))
                .min_w(ui.rem(0.0))
                .child(body_text(
                    ui,
                    if selected { "✓" } else { "" },
                    ui.color(foreground),
                ))
                .child(single_line_styled(
                    ui,
                    label,
                    BODY_TEXT_REM,
                    FONT_WEIGHT_MEDIUM,
                    BODY_LINE_HEIGHT_REM,
                    ui.color(foreground),
                    false,
                )),
        )
        .child(
            caption_text(
                ui,
                detail,
                ui.color(if selected {
                    palette.on_accent
                } else {
                    palette.secondary
                }),
            )
            .nowrap(),
        );
    focus_control(ui, item, ui.color(palette.accent), true).on_press(action)
}

pub fn popup_menu(
    ui: &UiStyle,
    id: &'static str,
    label: impl Into<String>,
    items: Vec<El>,
) -> El {
    let palette = ui.palette;
    row()
        .key(id)
        .role("group")
        .label(label)
        .min_w(ui.rem(0.0))
        .mx(ui.rem(SPACE_4_REM))
        .mb(ui.rem(SPACE_3_REM))
        .padding(ui.rem(SPACE_1_REM))
        .gap(ui.rem(SPACE_1_REM))
        .radius(ui.rem(RADIUS_MD_REM))
        .border(ui.rem(HAIRLINE_REM), ui.color(palette.control_border))
        .fill(ui.color(palette.surface))
        .children(items)
}

pub fn anchored_popup(
    ui: &UiStyle,
    key: impl Into<String>,
    anchor_key: impl Into<String>,
    side: Side,
    align: Align,
    gap_rem: f32,
    child: El,
) -> El {
    let key: String = key.into();
    col()
        .key(key)
        .role("group")
        .anchored(anchor_key, side, align, ui.rem(gap_rem))
        .child(child)
}

pub fn anchored_popup_fit(
    ui: &UiStyle,
    key: impl Into<String>,
    anchor_key: impl Into<String>,
    side: Side,
    align: Align,
    gap_rem: f32,
    child: El,
) -> El {
    let key: String = key.into();
    col()
        .key(key)
        .role("group")
        .anchored_fit(anchor_key, side, align, ui.rem(gap_rem))
        .child(child)
}

pub fn popup_panel(
    ui: &UiStyle,
    key: impl Into<String>,
    label: impl Into<String>,
    child: El,
) -> El {
    let palette = ui.palette;
    let key: String = key.into();
    col()
        .key(key)
        .role("group")
        .label(label)
        .fill(ui.color(palette.surface))
        .border(ui.rem(HAIRLINE_REM), ui.color(palette.control_border))
        .radius(ui.rem(RADIUS_LG_REM))
        .padding(ui.rem(SPACE_2_REM))
        .gap(ui.rem(SPACE_1_REM))
        .child(child)
}

fn label_selector(label: &str) -> String {
    format!("labelled-row-label-{}", label.replace(' ', "-"))
}

pub fn labelled_row(
    ui: &UiStyle,
    icon: impl Into<String>,
    tint: u32,
    label: impl Into<String>,
    detail: Option<String>,
    control: El,
) -> El {
    let palette = ui.palette;
    let label: String = label.into();
    let mut text_column = row()
        .grow(1.0)
        .min_w(ui.rem(0.0))
        .gap(ui.rem(SPACE_1_REM))
        .child(
            body_medium(ui, label.clone(), ui.color(palette.text))
                .key(label_selector(&label))
                .wrap()
                .min_w(ui.rem(0.0)),
        );
    if let Some(detail) = detail {
        text_column = text_column.child(caption_text(ui, detail, ui.color(palette.secondary)).wrap());
    }
    let left = row()
        .grow(1.0)
        .min_w(ui.rem(0.0))
        .items_center()
        .gap(ui.rem(SPACE_3_REM))
        .child(icon_tile(ui, icon, tint))
        .child(text_column);
    row()
        .w_full()
        .min_w(ui.rem(0.0))
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(ui.rem(SPACE_4_REM))
        .px(ui.rem(SPACE_4_REM))
        .py(ui.rem(SPACE_3_REM))
        .min_h(ui.rem(SETTINGS_ROW_MIN_HEIGHT_REM))
        .child(left)
        .child(control)
}

pub fn form_row(
    ui: &UiStyle,
    key: impl Into<String>,
    label: impl Into<String>,
    detail: Option<String>,
    control: El,
) -> El {
    let palette = ui.palette;
    let key: String = key.into();
    let label: String = label.into();
    let description = detail.clone().unwrap_or_default();
    let mut text_column = row()
        .grow(1.0)
        .min_w(ui.rem(0.0))
        .gap(ui.rem(SPACE_1_REM))
        .child(body_medium(ui, label.clone(), ui.color(palette.text)).wrap());
    if let Some(detail) = detail {
        text_column = text_column.child(caption_text(ui, detail, ui.color(palette.secondary)).wrap());
    }
    row()
        .key(key)
        .role("group")
        .label(label)
        .description(description)
        .w_full()
        .min_w(ui.rem(0.0))
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(ui.rem(SPACE_4_REM))
        .px(ui.rem(SPACE_4_REM))
        .py(ui.rem(SPACE_3_REM))
        .min_h(ui.rem(SETTINGS_ROW_MIN_HEIGHT_REM))
        .child(text_column)
        .child(control)
}

pub fn toggle_tile(
    ui: &UiStyle,
    icon: impl Into<String>,
    tint: u32,
    label: impl Into<String>,
    control: El,
) -> El {
    let palette = ui.palette;
    let label: String = label.into();
    col()
        .w_full()
        .min_w(ui.rem(0.0))
        .gap(ui.rem(SPACE_2_REM))
        .padding(ui.rem(SPACE_3_REM))
        .radius(ui.rem(RADIUS_MD_REM))
        .border(ui.rem(HAIRLINE_REM), ui.color(palette.border))
        .fill(ui.color(palette.surface))
        .child(
            row()
                .w_full()
                .min_w(ui.rem(0.0))
                .items_center()
                .justify_between()
                .gap(ui.rem(SPACE_2_REM))
                .child(icon_tile(ui, icon, tint))
                .child(control),
        )
        .child(
            caption_medium(ui, label.clone(), ui.color(palette.text))
                .key(label_selector(&label))
                .wrap()
                .min_w(ui.rem(0.0)),
        )
}
