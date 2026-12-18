use std::path::PathBuf;

use app_service_core::{PLAYBACK_ACTIONS, binding_label};
use native_instruments::ScopeChannel;
use rune::{
    Align, Cx, El, FileDialogOptions, FileDialogResult, HasPopup, Key, KeyEvent, LiveRegion,
    ScrollSpec, Side, TextEdit, TextStyle, Tx, col, edit_access, el, row, text, text_input,
};

use crate::rune_app::state::AppState;
use crate::rune_ui::palette::Palette;
use crate::rune_ui::primitives::{action_button, pane};
use crate::rune_ui::tokens::rem_size_for_width;

use super::bench::{
    BenchNumericField, BenchToggle, WAVEFORM_FUNCTION_CHOICES, waveform_function_description,
};
use super::model::{
    ACCUMULATION_CHOICES, CENTRE_VIEW_CHOICES, DEFAULT_SOURCE_CHOICES, Preferences,
    SettingsCommand, SettingsGroup, THEME_CHOICES, WINDOW_SIZE_CHOICES, accumulation_description,
    accumulation_label, accumulation_notice, default_source_description,
    output_path_accessibility_label, output_path_description, playback_action_description,
    theme_description, window_size_description,
};
use super::needle::format_unix_ms_utc;
use super::state::{RecoveryNotice, SettingsPopup, SettingsState};

const TITLE_TEXT_REM: f32 = 1.0625;
const SECTION_TEXT_REM: f32 = 0.9375;
const BODY_TEXT_REM: f32 = 0.8125;
const CAPTION_TEXT_REM: f32 = 0.6875;
const TITLE_LINE_HEIGHT_REM: f32 = 1.375;
const SECTION_LINE_HEIGHT_REM: f32 = 1.25;
const BODY_LINE_HEIGHT_REM: f32 = 1.125;
const CAPTION_LINE_HEIGHT_REM: f32 = 1.0;
const SPACE_TINY_REM: f32 = 0.25;
const SPACE_SMALL_REM: f32 = 0.5;
const SPACE_MEDIUM_REM: f32 = 0.75;
const VIEWPORT_INSET_REM: f32 = 0.75;
const HAIRLINE_REM: f32 = 0.0625;
const CONTROL_BORDER_REM: f32 = 0.125;
const CARD_RADIUS_REM: f32 = 0.5;
const CONTROL_RADIUS_REM: f32 = 0.375;
const PILL_RADIUS_REM: f32 = 0.8125;
const CONTROL_MIN_HEIGHT_REM: f32 = 1.75;
const SEGMENTED_CONTROL_HEIGHT_REM: f32 = 1.75;
const SETTINGS_ROW_MIN_HEIGHT_REM: f32 = 3.25;
const SWITCH_TRACK_WIDTH_REM: f32 = 2.75;
const SWITCH_TRACK_HEIGHT_REM: f32 = 1.625;
const SWITCH_KNOB_SIZE_REM: f32 = 1.25;
const SWITCH_PADDING_REM: f32 = 0.1875;
const POPUP_MENU_MIN_WIDTH_REM: f32 = 11.0;
const POPUP_GAP_REM: f32 = 0.25;
const BENCH_INPUT_WIDTH_REM: f32 = 8.5;
const KEYCAP_MIN_HEIGHT_REM: f32 = 1.5;
const LABEL_MIN_WIDTH_REM: f32 = 10.0;
const RECOVERY_DETAILS_MAX_HEIGHT_REM: f32 = 8.0;
const SHORTCUT_ROW_BASIS_REM: f32 = 14.0;
const REGULAR_WEIGHT: f32 = 400.0;
const MEDIUM_WEIGHT: f32 = 500.0;
const SEMIBOLD_WEIGHT: f32 = 600.0;

fn r(units: f32, rem_size: f32) -> f32 {
    units * rem_size
}

fn title_style(rem_size: f32) -> TextStyle {
    TextStyle::new(r(TITLE_TEXT_REM, rem_size), SEMIBOLD_WEIGHT)
        .lh(r(TITLE_LINE_HEIGHT_REM, rem_size))
}

fn section_style(rem_size: f32) -> TextStyle {
    TextStyle::new(r(SECTION_TEXT_REM, rem_size), SEMIBOLD_WEIGHT)
        .lh(r(SECTION_LINE_HEIGHT_REM, rem_size))
}

fn body_style(rem_size: f32) -> TextStyle {
    TextStyle::new(r(BODY_TEXT_REM, rem_size), REGULAR_WEIGHT)
        .lh(r(BODY_LINE_HEIGHT_REM, rem_size))
}

fn medium_style(rem_size: f32) -> TextStyle {
    TextStyle::new(r(BODY_TEXT_REM, rem_size), MEDIUM_WEIGHT)
        .lh(r(BODY_LINE_HEIGHT_REM, rem_size))
}

fn caption_style(rem_size: f32) -> TextStyle {
    TextStyle::new(r(CAPTION_TEXT_REM, rem_size), REGULAR_WEIGHT)
        .lh(r(CAPTION_LINE_HEIGHT_REM, rem_size))
}

fn metric_style(rem_size: f32) -> TextStyle {
    TextStyle::new(r(CAPTION_TEXT_REM, rem_size), REGULAR_WEIGHT)
        .mono()
        .lh(r(CAPTION_LINE_HEIGHT_REM, rem_size))
}

fn button(
    key: &'static str,
    label: &'static str,
    description: &'static str,
    enabled: bool,
    p: Palette,
    rem_size: f32,
    on_press: impl Fn(&mut AppState, &mut Tx) + 'static,
) -> El {
    action_button(
        key,
        label,
        enabled,
        move |app: &mut AppState, tx: &mut Tx| on_press(app, tx),
    )
    .description(description)
    .min_h(r(CONTROL_MIN_HEIGHT_REM, rem_size))
    .px(r(SPACE_MEDIUM_REM, rem_size))
    .py(r(SPACE_TINY_REM, rem_size))
    .fill(Palette::color(if enabled { p.surface } else { p.disabled }))
    .border(
        r(CONTROL_BORDER_REM, rem_size),
        Palette::color(if enabled {
            p.control_border
        } else {
            p.disabled
        }),
    )
    .radius(r(CONTROL_RADIUS_REM, rem_size))
}

fn toggle_switch(
    key: &'static str,
    label: &'static str,
    description: &'static str,
    checked: bool,
    enabled: bool,
    p: Palette,
    rem_size: f32,
    on_press: impl Fn(&mut AppState, &mut Tx) + 'static,
) -> El {
    let track_fill = if checked { p.switch_on } else { p.disabled };
    let border_color = if enabled {
        p.control_border
    } else {
        p.disabled
    };
    let knob = el()
        .key("knob")
        .w(r(SWITCH_KNOB_SIZE_REM, rem_size))
        .h(r(SWITCH_KNOB_SIZE_REM, rem_size))
        .radius(r(PILL_RADIUS_REM, rem_size))
        .fill(Palette::color(p.switch_knob));
    let mut switch = el()
        .key(key)
        .role("switch")
        .label(label)
        .description(description)
        .checked(checked)
        .disabled(!enabled)
        .focusable(enabled)
        .w(r(SWITCH_TRACK_WIDTH_REM, rem_size))
        .h(r(SWITCH_TRACK_HEIGHT_REM, rem_size))
        .padding(r(SWITCH_PADDING_REM, rem_size))
        .items_center()
        .fill(Palette::color(track_fill))
        .border(
            r(CONTROL_BORDER_REM, rem_size),
            Palette::color(border_color),
        )
        .radius(r(PILL_RADIUS_REM, rem_size))
        .child(knob);
    if enabled {
        switch = switch.on_press(move |app: &mut AppState, tx: &mut Tx| on_press(app, tx));
    }
    switch
}

fn segmented_choice(
    key: &'static str,
    label: &'static str,
    description: impl Into<String>,
    selected: bool,
    p: Palette,
    rem_size: f32,
    on_press: impl Fn(&mut AppState, &mut Tx) + 'static,
) -> El {
    let fill = if selected { p.accent } else { p.inset };
    let text_color = if selected { p.on_accent } else { p.text };
    let border_color = if selected { p.accent } else { p.border };
    el()
        .key(key)
        .role("radio")
        .label(label)
        .description(description)
        .checked(selected)
        .focusable(true)
        .min_h(r(SEGMENTED_CONTROL_HEIGHT_REM, rem_size))
        .px(r(SPACE_SMALL_REM, rem_size))
        .py(r(SPACE_TINY_REM, rem_size))
        .fill(Palette::color(fill))
        .border(
            r(CONTROL_BORDER_REM, rem_size),
            Palette::color(border_color),
        )
        .radius(r(CONTROL_RADIUS_REM, rem_size))
        .on_press(move |app: &mut AppState, tx: &mut Tx| on_press(app, tx))
        .child(
            text(label)
                .font(body_style(rem_size))
                .color(Palette::color(text_color)),
        )
}

fn segmented_control(
    key: &'static str,
    label: &'static str,
    choices: Vec<El>,
    p: Palette,
    rem_size: f32,
) -> El {
    row()
        .key(key)
        .role("radiogroup")
        .label(label)
        .flex_wrap()
        .items_center()
        .gap(r(SPACE_TINY_REM, rem_size))
        .fill(Palette::color(p.surface))
        .children(choices)
}

fn labelled_row(
    p: Palette,
    rem_size: f32,
    icon: &'static str,
    title: &'static str,
    detail: Option<String>,
    control: El,
) -> El {
    let mut label_column = col()
        .grow(1.0)
        .min_w(r(LABEL_MIN_WIDTH_REM, rem_size))
        .gap(r(SPACE_TINY_REM, rem_size))
        .child(
            row()
                .items_center()
                .gap(r(SPACE_SMALL_REM, rem_size))
                .child(
                    text(icon)
                        .font(body_style(rem_size))
                        .color(Palette::color(p.secondary)),
                )
                .child(
                    text(title)
                        .font(medium_style(rem_size))
                        .color(Palette::color(p.text)),
                ),
        );
    if let Some(detail) = detail {
        label_column = label_column.child(
            text(detail)
                .font(caption_style(rem_size))
                .color(Palette::color(p.secondary)),
        );
    }
    row()
        .w_full()
        .min_h(r(SETTINGS_ROW_MIN_HEIGHT_REM, rem_size))
        .items_center()
        .flex_wrap()
        .justify_between()
        .gap(r(SPACE_MEDIUM_REM, rem_size))
        .child(label_column)
        .child(control)
}

fn divider(p: Palette, rem_size: f32) -> El {
    el()
        .w_full()
        .h(r(HAIRLINE_REM, rem_size))
        .fill(Palette::color(p.border))
}

fn group_card(
    group: SettingsGroup,
    dark: bool,
    highlighted: bool,
    p: Palette,
    rem_size: f32,
) -> El {
    pane(group.id(), group.title(), dark)
        .padding(r(SPACE_MEDIUM_REM, rem_size))
        .gap(r(SPACE_SMALL_REM, rem_size))
        .border(
            r(CONTROL_BORDER_REM, rem_size),
            Palette::color(if highlighted { p.accent } else { p.border }),
        )
        .radius(r(CARD_RADIUS_REM, rem_size))
        .child(
            text(group.title())
                .font(section_style(rem_size))
                .color(Palette::color(p.text))
                .role("heading")
                .level(2),
        )
}

fn popup_button(
    key: &'static str,
    menu_key: &'static str,
    label: &'static str,
    value_label: String,
    description: String,
    open: bool,
    p: Palette,
    rem_size: f32,
    on_press: impl Fn(&mut AppState, &mut Tx) + 'static,
) -> El {
    let accessible_label = format!("{label}: {value_label}");
    let child_label = format!("{value_label} ▾");
    el()
        .key(key)
        .role("button")
        .label(accessible_label)
        .description(description)
        .expanded(open)
        .has_popup(HasPopup::Menu)
        .controls(menu_key)
        .focusable(true)
        .min_h(r(CONTROL_MIN_HEIGHT_REM, rem_size))
        .px(r(SPACE_MEDIUM_REM, rem_size))
        .py(r(SPACE_TINY_REM, rem_size))
        .fill(Palette::color(if open { p.inset } else { p.surface }))
        .border(
            r(CONTROL_BORDER_REM, rem_size),
            Palette::color(if open { p.accent } else { p.control_border }),
        )
        .radius(r(CONTROL_RADIUS_REM, rem_size))
        .on_press(move |app: &mut AppState, tx: &mut Tx| on_press(app, tx))
        .child(
            text(child_label)
                .font(body_style(rem_size))
                .color(Palette::color(p.text)),
        )
}

fn popup_menu(
    key: &'static str,
    label: &'static str,
    items: Vec<El>,
    p: Palette,
    rem_size: f32,
) -> El {
    col()
        .key(key)
        .role("menu")
        .label(label)
        .min_w(r(POPUP_MENU_MIN_WIDTH_REM, rem_size))
        .gap(r(SPACE_TINY_REM, rem_size))
        .padding(r(SPACE_TINY_REM, rem_size))
        .fill(Palette::color(p.surface))
        .border(
            r(CONTROL_BORDER_REM, rem_size),
            Palette::color(p.border),
        )
        .radius(r(CONTROL_RADIUS_REM, rem_size))
        .children(items)
}

fn popup_item(
    key: &'static str,
    label: String,
    detail: String,
    description: String,
    selected: bool,
    p: Palette,
    rem_size: f32,
    on_press: impl Fn(&mut AppState, &mut Tx) + 'static,
) -> El {
    let mut item = row()
        .key(key)
        .role("menuitemradio")
        .label(label.clone())
        .description(description)
        .checked(selected)
        .focusable(true)
        .w_full()
        .items_center()
        .justify_between()
        .gap(r(SPACE_MEDIUM_REM, rem_size))
        .px(r(SPACE_SMALL_REM, rem_size))
        .py(r(SPACE_TINY_REM, rem_size))
        .radius(r(CONTROL_RADIUS_REM, rem_size))
        .fill(Palette::color(if selected { p.inset } else { p.surface }))
        .on_press(move |app: &mut AppState, tx: &mut Tx| on_press(app, tx))
        .child(
            text(label)
                .font(body_style(rem_size))
                .color(Palette::color(p.text)),
        );
    if !detail.is_empty() {
        item = item.child(
            text(detail)
                .font(caption_style(rem_size))
                .color(Palette::color(p.secondary)),
        );
    }
    item
}

fn keycap(label: String, capturing: bool, p: Palette, rem_size: f32) -> El {
    let fill = if capturing { p.accent } else { p.inset };
    let color = if capturing { p.on_accent } else { p.text };
    el()
        .min_h(r(KEYCAP_MIN_HEIGHT_REM, rem_size))
        .items_center()
        .px(r(SPACE_SMALL_REM, rem_size))
        .py(r(SPACE_TINY_REM, rem_size))
        .fill(Palette::color(fill))
        .border(
            r(CONTROL_BORDER_REM, rem_size),
            Palette::color(p.border),
        )
        .radius(r(CONTROL_RADIUS_REM, rem_size))
        .child(
            text(label)
                .font(caption_style(rem_size))
                .color(Palette::color(color)),
        )
}

fn recovery_banner(state: &SettingsState, p: Palette, rem_size: f32) -> Option<El> {
    let RecoveryNotice::Present {
        warning,
        details_expanded,
        ..
    } = state.recovery()
    else {
        return None;
    };
    let expanded = *details_expanded;
    let details_label = if expanded {
        "Hide Error Details"
    } else {
        "Show Error Details"
    };
    let details_description = if expanded {
        "Hide the settings file error."
    } else {
        "Show the settings file error."
    };
    let mut banner = col()
        .key("settings-recovery-banner")
        .role("alert")
        .label("Settings need attention")
        .description("Back up and reset to replace the damaged file.")
        .w_full()
        .gap(r(SPACE_SMALL_REM, rem_size))
        .padding(r(SPACE_MEDIUM_REM, rem_size))
        .fill(Palette::color(p.surface))
        .border(
            r(CONTROL_BORDER_REM, rem_size),
            Palette::color(p.warning),
        )
        .radius(r(CARD_RADIUS_REM, rem_size))
        .child(
            text("Settings need attention")
                .font(section_style(rem_size))
                .color(Palette::color(p.text)),
        )
        .child(
            text("Back up and reset to replace the damaged file.")
                .font(body_style(rem_size))
                .color(Palette::color(p.text)),
        );
    if expanded {
        banner = banner.child(
            text(warning.clone())
                .key("settings-recovery-details")
                .role("note")
                .max_h(r(RECOVERY_DETAILS_MAX_HEIGHT_REM, rem_size))
                .font(metric_style(rem_size))
                .color(Palette::color(p.secondary)),
        );
    }
    let actions = row()
        .items_center()
        .flex_wrap()
        .gap(r(SPACE_SMALL_REM, rem_size))
        .child(button(
            "settings-recover-preferences",
            "Back Up and Reset",
            "Back up the damaged file and reset.",
            true,
            p,
            rem_size,
            |app: &mut AppState, tx: &mut Tx| {
                let message = app.settings.recover_preferences_for_ui();
                tx.announce(message, LiveRegion::Polite);
            },
        ))
        .child(
            button(
                "settings-recovery-details-toggle",
                details_label,
                details_description,
                true,
                p,
                rem_size,
                |app: &mut AppState, _tx: &mut Tx| {
                    app.settings.toggle_recovery_details();
                },
            )
            .expanded(expanded)
            .controls("settings-recovery-details"),
        );
    Some(banner.child(actions))
}

fn status_line(state: &SettingsState, p: Palette, rem_size: f32) -> El {
    let status = state.status();
    let color = if status.is_error() {
        p.danger
    } else {
        p.secondary
    };
    text(status.text())
        .key("settings-status")
        .role("status")
        .w_full()
        .font(caption_style(rem_size))
        .color(Palette::color(color))
}

pub fn view(app: &AppState, cx: &mut Cx<AppState>) -> El {
    let state = &app.settings;
    let preferences = state.preferences();
    let rem_size = rem_size_for_width(cx.window_width());
    let dark = preferences.theme().is_dark(cx.system_dark());
    let p = Palette::for_dark(dark);
    cx.foreground(Palette::color(p.text));
    cx.focus_ring(
        r(HAIRLINE_REM, rem_size),
        r(HAIRLINE_REM, rem_size),
        Palette::color(p.accent),
    );
    let mut surface = col()
        .key("settings-content")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .gap(r(SPACE_MEDIUM_REM, rem_size))
        .padding(r(VIEWPORT_INSET_REM, rem_size))
        .child(
            text("Settings")
                .key("settings-title")
                .role("heading")
                .level(1)
                .label("Settings")
                .font(title_style(rem_size))
                .color(Palette::color(p.text)),
        );
    if let Some(banner) = recovery_banner(state, p, rem_size) {
        surface = surface.child(banner);
    }
    surface = surface
        .child(startup_group(state, dark, p, rem_size))
        .child(recordings_group(state, dark, p, rem_size))
        .child(preview_group(state, dark, p, rem_size))
        .child(playback_group(state, dark, p, rem_size))
        .child(bench_group(state, dark, p, rem_size))
        .child(developer_group(state, dark, p, rem_size))
        .child(status_line(state, p, rem_size));
    let mut root = col()
        .key("settings-root")
        .role("group")
        .label("Settings")
        .w_full()
        .h_full()
        .focusable(true)
        .fill(Palette::color(p.background))
        .color(Palette::color(p.text))
        .on_key(|app: &mut AppState, event: &KeyEvent, tx: &mut Tx| {
            app.settings.handle_key(event, tx)
        })
        .child(surface);
    if state.open_popup() == SettingsPopup::WindowSize {
        root = root.child(window_size_menu(preferences, p, rem_size));
    }
    if state.open_popup() == SettingsPopup::Accumulation {
        root = root.child(accumulation_menu(preferences, p, rem_size));
    }
    root
}

fn startup_group(state: &SettingsState, dark: bool, p: Palette, rem_size: f32) -> El {
    let preferences = state.preferences();
    let source_choices = DEFAULT_SOURCE_CHOICES
        .into_iter()
        .map(|(source, id)| {
            segmented_choice(
                id,
                source.label(),
                default_source_description(source),
                preferences.default_source() == source,
                p,
                rem_size,
                move |app: &mut AppState, _tx: &mut Tx| {
                    app.settings.update_default_source(source);
                },
            )
        })
        .collect();
    let source_row = labelled_row(
        p,
        rem_size,
        "▶",
        "Startup source",
        Some(default_source_description(preferences.default_source()).to_owned()),
        segmented_control(
            "settings-default-source-group",
            "Startup source",
            source_choices,
            p,
            rem_size,
        ),
    );
    let size_button = popup_button(
        "window-size-menu",
        "settings-window-size-menu",
        "Window size on launch",
        preferences.window_size().label().to_owned(),
        window_size_description(preferences.window_size()),
        state.open_popup() == SettingsPopup::WindowSize,
        p,
        rem_size,
        |app: &mut AppState, _tx: &mut Tx| {
            app.settings.toggle_popup(SettingsPopup::WindowSize);
        },
    );
    let size_row = labelled_row(
        p,
        rem_size,
        "▢",
        "Window size on launch",
        Some(window_size_description(preferences.window_size())),
        size_button,
    );
    group_card(
        SettingsGroup::Startup,
        dark,
        state.highlighted_group() == Some(SettingsGroup::Startup),
        p,
        rem_size,
    )
    .child(source_row)
    .child(divider(p, rem_size))
    .child(size_row)
}

fn recordings_group(state: &SettingsState, dark: bool, p: Palette, rem_size: f32) -> El {
    let preferences = state.preferences();
    let output_path = preferences.output_dir().to_owned();
    let copy_path = output_path.clone();
    let folder_button = button(
        "settings-folder",
        "Change…",
        "Choose the folder for new recordings.",
        true,
        p,
        rem_size,
        |app: &mut AppState, tx: &mut Tx| {
            app.settings.note_folder_picker_requested();
            let directory = PathBuf::from(app.settings.preferences().output_dir());
            let options = FileDialogOptions {
                title: "Choose recording destination".to_owned(),
                directory: Some(directory),
                confirm_label: Some("Choose".to_owned()),
                ..FileDialogOptions::default()
            };
            tx.open_folder(
                options,
                |state: &mut AppState, result: FileDialogResult, _tx: &mut Tx| {
                    state.settings.complete_folder_picker(result);
                },
            );
        },
    );
    let copy_button = button(
        "settings-copy-destination",
        "Copy Path",
        "Copy the recording folder path.",
        true,
        p,
        rem_size,
        move |app: &mut AppState, tx: &mut Tx| {
            tx.copy(copy_path.clone());
            app.settings.note("Path copied.");
        },
    );
    let output_actions = row()
        .items_center()
        .flex_wrap()
        .gap(r(SPACE_SMALL_REM, rem_size))
        .child(folder_button)
        .child(copy_button);
    let output_row = labelled_row(
        p,
        rem_size,
        "▭",
        "Save recordings to",
        None,
        output_actions,
    );
    let path_label = output_path_accessibility_label(&output_path);
    let path_text = text(output_path)
        .key("settings-output-path")
        .role("text")
        .label(path_label)
        .description(output_path_description())
        .w_full()
        .font(metric_style(rem_size))
        .color(Palette::color(p.secondary));
    let voice_enabled = preferences.voice_commands();
    let voice_control = toggle_switch(
        "settings-voice-commands-toggle",
        "Voice commands",
        "Use Hex voice commands when active",
        voice_enabled,
        true,
        p,
        rem_size,
        move |app: &mut AppState, _tx: &mut Tx| {
            app.settings.update_voice_commands(!voice_enabled);
        },
    );
    let voice_row = labelled_row(
        p,
        rem_size,
        "♪",
        "Voice commands",
        Some("Use Hex voice commands when active".to_owned()),
        voice_control,
    );
    group_card(
        SettingsGroup::Recordings,
        dark,
        state.highlighted_group() == Some(SettingsGroup::Recordings),
        p,
        rem_size,
    )
    .child(output_row)
    .child(path_text.padding(r(SPACE_TINY_REM, rem_size)))
    .child(divider(p, rem_size))
    .child(voice_row)
}

fn preview_group(state: &SettingsState, dark: bool, p: Palette, rem_size: f32) -> El {
    let preferences = state.preferences();
    let theme_choices = THEME_CHOICES
        .into_iter()
        .map(|(theme, id)| {
            segmented_choice(
                id,
                theme.label(),
                theme_description(theme),
                preferences.theme() == theme,
                p,
                rem_size,
                move |app: &mut AppState, tx: &mut Tx| {
                    if app.settings.apply_theme(theme) {
                        tx.set_color_scheme(theme.color_scheme());
                    }
                },
            )
        })
        .collect();
    let theme_row = labelled_row(
        p,
        rem_size,
        "◐",
        "Appearance",
        Some(theme_description(preferences.theme()).to_owned()),
        segmented_control("settings-theme-group", "Appearance", theme_choices, p, rem_size),
    );
    let accumulation_button = popup_button(
        "accumulation-menu",
        "settings-accumulation-menu",
        "Event accumulation",
        accumulation_label(preferences.accumulation_ms()),
        "Show events over a longer window.".to_owned(),
        state.open_popup() == SettingsPopup::Accumulation,
        p,
        rem_size,
        |app: &mut AppState, _tx: &mut Tx| {
            app.settings.toggle_popup(SettingsPopup::Accumulation);
        },
    );
    let accumulation_row = labelled_row(
        p,
        rem_size,
        "◷",
        "Event accumulation",
        Some(accumulation_description(preferences.accumulation_ms())),
        accumulation_button,
    );
    let mut card = group_card(
        SettingsGroup::Preview,
        dark,
        state.highlighted_group() == Some(SettingsGroup::Preview),
        p,
        rem_size,
    )
    .child(theme_row)
    .child(divider(p, rem_size))
    .child(accumulation_row);
    if let Some(notice) = accumulation_notice(preferences.accumulation_ms()) {
        card = card.child(
            text(notice)
                .key("settings-accumulation-notice")
                .role("status")
                .w_full()
                .font(caption_style(rem_size))
                .color(Palette::color(p.warning)),
        );
    }
    let fit_selected = preferences.fit_to_window();
    let fit_control = toggle_switch(
        "fit-toggle",
        "Fit preview to window",
        "Keep the whole preview visible",
        fit_selected,
        true,
        p,
        rem_size,
        |app: &mut AppState, _tx: &mut Tx| {
            app.settings.toggle_fit();
        },
    );
    let fit_row = labelled_row(
        p,
        rem_size,
        "▣",
        "Fit preview to window",
        Some("Keep the whole preview visible".to_owned()),
        fit_control,
    );
    let centre_choices = CENTRE_VIEW_CHOICES
        .into_iter()
        .map(|(view, id)| {
            segmented_choice(
                id,
                view.label(),
                view.description(),
                preferences.default_centre_view() == view,
                p,
                rem_size,
                move |app: &mut AppState, _tx: &mut Tx| {
                    app.settings.update_default_centre_view(view);
                },
            )
        })
        .collect();
    let centre_row = labelled_row(
        p,
        rem_size,
        "▦",
        "Default centre view",
        Some(preferences.default_centre_view().description().to_owned()),
        segmented_control(
            "settings-centre-view-group",
            "Default centre view",
            centre_choices,
            p,
            rem_size,
        ),
    );
    let scope_choices = ScopeChannel::ALL
        .into_iter()
        .map(|channel| {
            let key = match channel {
                ScopeChannel::One => "needle-scope-channel-1",
                ScopeChannel::Two => "needle-scope-channel-2",
                ScopeChannel::Three => "needle-scope-channel-3",
                ScopeChannel::Four => "needle-scope-channel-4",
            };
            segmented_choice(
                key,
                channel.label(),
                format!("Select {} for the LVDT reading.", channel.label()),
                preferences.needle_scope_channel() == channel,
                p,
                rem_size,
                move |app: &mut AppState, _tx: &mut Tx| {
                    app.settings
                        .apply_or_note(SettingsCommand::SetNeedleScopeChannel(channel));
                },
            )
        })
        .collect();
    let scope_row = labelled_row(
        p,
        rem_size,
        "⌁",
        "LVDT oscilloscope channel",
        Some("Channel used for needle LVDT readings.".to_owned()),
        segmented_control(
            "settings-needle-scope-channel-group",
            "LVDT oscilloscope channel",
            scope_choices,
            p,
            rem_size,
        ),
    );
    card = card
        .child(divider(p, rem_size))
        .child(fit_row)
        .child(divider(p, rem_size))
        .child(centre_row)
        .child(divider(p, rem_size))
        .child(scope_row);
    let min_error = state.needle_min_error().map(str::to_owned);
    let min_input = needle_limit_input(
        state.needle_min_input(),
        "needle-soft-limit-min-input",
        "Needle soft limit min (mm)",
        "Lower needle soft limit in millimetres.",
        min_error.is_some(),
        p,
        rem_size,
        true,
    );
    let min_control = needle_limit_control(min_input, min_error, "needle-soft-limit-min-error", p, rem_size);
    card = card
        .child(divider(p, rem_size))
        .child(labelled_row(
            p,
            rem_size,
            "↕",
            "Needle soft limit minimum (mm)",
            Some("Negative lower limit (default -2).".to_owned()),
            min_control,
        ));
    let max_error = state.needle_max_error().map(str::to_owned);
    let max_input = needle_limit_input(
        state.needle_max_input(),
        "needle-soft-limit-max-input",
        "Needle soft limit max (mm)",
        "Upper needle soft limit in millimetres.",
        max_error.is_some(),
        p,
        rem_size,
        false,
    );
    let max_control = needle_limit_control(max_input, max_error, "needle-soft-limit-max-error", p, rem_size);
    card = card
        .child(divider(p, rem_size))
        .child(labelled_row(
            p,
            rem_size,
            "↕",
            "Needle soft limit maximum (mm)",
            Some("Positive upper limit (default 2).".to_owned()),
            max_control,
        ));
    let apply_limits = button(
        "settings-apply-needle-soft-limits",
        "Apply Needle Limits",
        "Save the needle soft limits.",
        true,
        p,
        rem_size,
        |app: &mut AppState, _tx: &mut Tx| {
            app.settings.apply_needle_soft_limit_inputs();
        },
    );
    let calibration_summary = match preferences.needle_calibration() {
        Some(calibration) => format!(
            "{} calibrated {}. Zero {:.6} V. Slope {:.6} V/mm.",
            preferences.needle_scope_channel().label(),
            format_unix_ms_utc(calibration.calibrated_unix_ms),
            calibration.zero_voltage_v,
            calibration.volts_per_mm
        ),
        None => format!(
            "{} uncalibrated. Travel and mm locked.",
            preferences.needle_scope_channel().label()
        ),
    };
    let clear_calibration = button(
        "settings-clear-needle-calibration",
        "Clear Calibration",
        "Remove the saved needle calibration.",
        preferences.needle_calibration().is_some(),
        p,
        rem_size,
        |app: &mut AppState, _tx: &mut Tx| {
            app.settings.clear_needle_calibration();
        },
    );
    card = card
        .child(divider(p, rem_size))
        .child(labelled_row(
            p,
            rem_size,
            "◎",
            "Needle calibration",
            Some(calibration_summary.clone()),
            col()
                .items_end()
                .gap(r(SPACE_TINY_REM, rem_size))
                .child(
                    text(calibration_summary)
                        .key("settings-needle-calibration-status")
                        .role("status")
                        .font(caption_style(rem_size))
                        .color(Palette::color(p.secondary)),
                )
                .child(clear_calibration),
        ))
        .child(apply_limits);
    if let Some(notice) = state.needle_notice().text().map(str::to_owned) {
        let color = if state.needle_notice().is_error() {
            p.danger
        } else {
            p.secondary
        };
        card = card.child(
            text(notice)
                .key("settings-needle-notice")
                .role("status")
                .w_full()
                .font(caption_style(rem_size))
                .color(Palette::color(color)),
        );
    }
    card
}

fn needle_limit_input(
    edit: &TextEdit,
    key: &'static str,
    label: &'static str,
    description: &'static str,
    invalid: bool,
    p: Palette,
    rem_size: f32,
    is_min: bool,
) -> El {
    let mut input = text_input(edit, body_style(rem_size))
        .single_line()
        .key(key)
        .label(label)
        .description(description)
        .invalid(invalid);
    input = if is_min {
        input.on_edit(edit_access(|app: &mut AppState| {
            app.settings.needle_min_input_mut()
        }))
    } else {
        input.on_edit(edit_access(|app: &mut AppState| {
            app.settings.needle_max_input_mut()
        }))
    };
    input
        .on_submit(|app: &mut AppState, _tx: &mut Tx| {
            app.settings.apply_needle_soft_limit_inputs();
        })
        .on_input_key(|app: &mut AppState, event: &KeyEvent, _tx: &mut Tx| {
            if matches!(&event.key, Key::Escape) {
                app.settings.revert_needle_soft_limit_inputs();
                true
            } else {
                false
            }
        })
        .w(r(BENCH_INPUT_WIDTH_REM, rem_size))
        .min_h(r(CONTROL_MIN_HEIGHT_REM, rem_size))
        .px(r(SPACE_SMALL_REM, rem_size))
        .py(r(SPACE_TINY_REM, rem_size))
        .fill(Palette::color(p.inset))
        .border(
            r(CONTROL_BORDER_REM, rem_size),
            Palette::color(if invalid { p.danger } else { p.control_border }),
        )
        .radius(r(CONTROL_RADIUS_REM, rem_size))
        .color(Palette::color(p.text))
}

fn needle_limit_control(
    input: El,
    error: Option<String>,
    error_key: &'static str,
    p: Palette,
    rem_size: f32,
) -> El {
    let mut control = col()
        .items_end()
        .gap(r(SPACE_TINY_REM, rem_size))
        .child(input);
    if let Some(error) = error {
        control = control.child(
            text(error)
                .key(error_key)
                .role("status")
                .font(caption_style(rem_size))
                .color(Palette::color(p.danger)),
        );
    }
    control
}

fn playback_group(state: &SettingsState, dark: bool, p: Palette, rem_size: f32) -> El {
    let preferences = state.preferences();
    let rows = PLAYBACK_ACTIONS
        .into_iter()
        .map(|action| {
            let capturing = state.shortcut_capture().is_listening_for(action);
            let bindings = preferences.playback_shortcuts().bindings(action).to_vec();
            let button_key = format!("settings-shortcut-{}", action.config_key());
            let accessible = format!("Change the {} shortcut", action.label());
            let focus_key = button_key.clone();
            let keycaps: Vec<El> = if capturing {
                vec![keycap("Press keys…".to_owned(), true, p, rem_size)]
            } else {
                bindings
                    .iter()
                    .map(|binding| keycap(binding_label(binding), false, p, rem_size))
                    .collect()
            };
            let shortcut_button = row()
                .key(button_key)
                .role("button")
                .label(accessible)
                .description(playback_action_description(action))
                .checked(capturing)
                .focusable(true)
                .items_center()
                .flex_wrap()
                .gap(r(SPACE_TINY_REM, rem_size))
                .px(r(SPACE_SMALL_REM, rem_size))
                .py(r(SPACE_TINY_REM, rem_size))
                .fill(Palette::color(p.inset))
                .border(
                    r(CONTROL_BORDER_REM, rem_size),
                    Palette::color(if capturing { p.accent } else { p.border }),
                )
                .radius(r(CONTROL_RADIUS_REM, rem_size))
                .on_press(move |app: &mut AppState, tx: &mut Tx| {
                    app.settings.begin_shortcut_capture(action);
                    tx.focus(focus_key.clone(), true);
                })
                .children(keycaps);
            row()
                .key(format!(
                    "settings-shortcut-row-{}",
                    action.config_key()
                ))
                .items_center()
                .gap(r(SPACE_MEDIUM_REM, rem_size))
                .flex_basis(r(SHORTCUT_ROW_BASIS_REM, rem_size))
                .grow(1.0)
                .min_w(r(LABEL_MIN_WIDTH_REM, rem_size))
                .px(r(SPACE_SMALL_REM, rem_size))
                .py(r(SPACE_TINY_REM, rem_size))
                .child(
                    text(action.label())
                        .grow(1.0)
                        .font(medium_style(rem_size))
                        .color(Palette::color(p.text)),
                )
                .child(shortcut_button)
        })
        .collect::<Vec<_>>();
    let reset_button = button(
        "settings-reset-shortcuts",
        "Reset Shortcuts",
        "Restore the default playback shortcuts.",
        true,
        p,
        rem_size,
        |app: &mut AppState, _tx: &mut Tx| {
            app.settings.reset_shortcuts();
        },
    );
    let mut card = group_card(
        SettingsGroup::PlaybackShortcuts,
        dark,
        state.highlighted_group() == Some(SettingsGroup::PlaybackShortcuts),
        p,
        rem_size,
    )
    .child(
        text("Click a shortcut, then press keys. Esc cancels.")
            .font(caption_style(rem_size))
            .color(Palette::color(p.secondary)),
    )
    .child(
        row()
            .key("settings-shortcuts-grid")
            .role("group")
            .label(SettingsGroup::PlaybackShortcuts.title())
            .flex_wrap()
            .gap(r(SPACE_SMALL_REM, rem_size))
            .children(rows),
    )
    .child(row().child(reset_button));
    if let Some(message) = state.shortcut_capture().message() {
        card = card.child(
            text(message)
                .key("settings-shortcut-status")
                .role("status")
                .w_full()
                .font(caption_style(rem_size))
                .color(Palette::color(p.secondary)),
        );
    }
    card
}

fn bench_group(state: &SettingsState, dark: bool, p: Palette, rem_size: f32) -> El {
    let preferences = state.preferences();
    let preset = preferences.bench_preset();
    let mut card = group_card(
        SettingsGroup::BenchInstruments,
        dark,
        state.highlighted_group() == Some(SettingsGroup::BenchInstruments),
        p,
        rem_size,
    );
    let toggles: [(BenchToggle, bool); 6] = [
        (
            BenchToggle::AutoSetupBench,
            preferences.auto_setup_bench(),
        ),
        (
            BenchToggle::AutoConnectCamera,
            preferences.auto_setup_camera_connect(),
        ),
        (
            BenchToggle::AutoCalibrateHotPixels,
            preferences.auto_setup_hot_pixel_calibration(),
        ),
        (
            BenchToggle::AutoSetupWavegen,
            preferences.auto_setup_wavegen(),
        ),
        (BenchToggle::AutoSetupScope, preferences.auto_setup_scope()),
        (
            BenchToggle::DarkenBenchDisplays,
            preferences.darken_bench_displays(),
        ),
    ];
    for (index, (toggle, current)) in toggles.into_iter().enumerate() {
        if index > 0 {
            card = card.child(divider(p, rem_size));
        }
        let (key, title, detail, toggle_description) = match toggle {
            BenchToggle::AutoSetupBench => (
                "auto-setup-bench-toggle",
                "Auto-setup bench",
                "Stage on launch, arm on record",
                "Stage bench on launch and arm on record",
            ),
            BenchToggle::AutoConnectCamera => (
                "auto-setup-camera-toggle",
                "Auto-connect EVK4 on launch",
                "Start preview when EVK4 is detected on USB",
                "Start preview at launch",
            ),
            BenchToggle::AutoCalibrateHotPixels => (
                "auto-setup-calibration-toggle",
                "Pre-calibrate hot pixels",
                "Off by default. Runs when enabled for connect and recording",
                "Calibrate hot pixels on connect and before recording",
            ),
            BenchToggle::AutoSetupWavegen => (
                "auto-setup-wavegen-toggle",
                "Configure 33521A wavegen",
                "Stage output off, arm on record",
                "Stage output off and arm on record",
            ),
            BenchToggle::AutoSetupScope => (
                "auto-setup-scope-toggle",
                "Configure DSO-X 2024A scope",
                "Apply CH4 scale and timebase",
                "Apply CH4 scale and timebase",
            ),
            BenchToggle::DarkenBenchDisplays => (
                "darken-bench-displays-toggle",
                "Darken bench displays",
                "Blank bench screens while recording",
                "Blank bench screens while recording",
            ),
        };
        let control = toggle_switch(
            key,
            title,
            toggle_description,
            current,
            true,
            p,
            rem_size,
            move |app: &mut AppState, _tx: &mut Tx| {
                app.settings.apply_or_note(toggle.command(!current));
            },
        );
        card = card.child(labelled_row(
            p,
            rem_size,
            "◈",
            title,
            Some(detail.to_owned()),
            control,
        ));
    }
    card = card.child(divider(p, rem_size));
    let waveform = preset.wavegen.waveform;
    let waveform_choices = WAVEFORM_FUNCTION_CHOICES
        .into_iter()
        .map(|(choice, id)| {
            segmented_choice(
                id,
                choice.label(),
                waveform_function_description(choice),
                waveform == choice,
                p,
                rem_size,
                move |app: &mut AppState, _tx: &mut Tx| {
                    app.settings.update_bench_waveform(choice);
                },
            )
        })
        .collect();
    card = card.child(labelled_row(
        p,
        rem_size,
        "∿",
        "Waveform function",
        Some(waveform_function_description(waveform).to_owned()),
        segmented_control(
            "bench-wavegen-function-group",
            "Waveform function",
            waveform_choices,
            p,
            rem_size,
        ),
    ));
    card = card.child(divider(p, rem_size));
    let sync_selected = preset.wavegen.sync;
    let sync_control = toggle_switch(
        "bench-wavegen-sync-toggle",
        "Wavegen sync output",
        "Enable sync when output arms",
        sync_selected,
        true,
        p,
        rem_size,
        move |app: &mut AppState, _tx: &mut Tx| {
            app.settings.set_bench_wavegen_sync(!sync_selected);
        },
    );
    card = card.child(labelled_row(
        p,
        rem_size,
        "⇄",
        "Wavegen sync output",
        Some("Enable sync when output arms".to_owned()),
        sync_control,
    ));
    for field in BenchNumericField::ALL {
        card = card.child(divider(p, rem_size));
        let read_only = field.is_read_only(waveform);
        let detail = field.detail(waveform);
        let error = state.bench_input_error(field).map(str::to_owned);
        let field_input = bench_numeric_input(
            state.bench_input(field),
            field,
            &detail,
            read_only,
            error.is_some(),
            p,
            rem_size,
        );
        let mut control = col()
            .items_end()
            .gap(r(SPACE_TINY_REM, rem_size))
            .child(field_input);
        if let Some(error) = error {
            control = control.child(
                text(error)
                    .key(format!("{}-error", field.id()))
                    .role("status")
                    .font(caption_style(rem_size))
                    .color(Palette::color(p.danger)),
            );
        }
        card = card.child(labelled_row(
            p,
            rem_size,
            field.icon(),
            field.row_label(),
            Some(detail),
            control,
        ));
    }
    if let Some(notice) = state.bench_preset_notice().text().map(str::to_owned) {
        let color = if state.bench_preset_notice().is_error() {
            p.danger
        } else {
            p.secondary
        };
        card = card.child(
            text(notice)
                .key("settings-bench-preset-notice")
                .role("status")
                .w_full()
                .font(caption_style(rem_size))
                .color(Palette::color(color)),
        );
    }
    let apply_button = button(
        "settings-apply-bench-preset",
        "Apply Bench Preset",
        "Save the bench preset.",
        true,
        p,
        rem_size,
        |app: &mut AppState, _tx: &mut Tx| {
            app.settings.apply_bench_preset_inputs();
        },
    );
    let reset_button = button(
        "settings-reset-bench-preset",
        "Reset to Bench Default",
        "Restore the bench default preset.",
        true,
        p,
        rem_size,
        |app: &mut AppState, _tx: &mut Tx| {
            app.settings.reset_bench_preset();
        },
    );
    card.child(
        row()
            .items_center()
            .flex_wrap()
            .gap(r(SPACE_SMALL_REM, rem_size))
            .child(apply_button)
            .child(reset_button),
    )
}

fn bench_numeric_input(
    edit: &TextEdit,
    field: BenchNumericField,
    detail: &str,
    read_only: bool,
    invalid: bool,
    p: Palette,
    rem_size: f32,
) -> El {
    let border_color = if invalid {
        p.danger
    } else if read_only {
        p.border
    } else {
        p.control_border
    };
    let text_color = if read_only { p.secondary } else { p.text };
    text_input(edit, body_style(rem_size))
        .single_line()
        .key(field.id())
        .label(field.input_label())
        .description(detail.to_owned())
        .read_only(read_only)
        .invalid(invalid)
        .on_edit(edit_access(move |app: &mut AppState| {
            app.settings.bench_input_mut(field)
        }))
        .on_submit(|app: &mut AppState, _tx: &mut Tx| {
            app.settings.apply_bench_preset_inputs();
        })
        .on_input_key(|app: &mut AppState, event: &KeyEvent, _tx: &mut Tx| {
            if matches!(&event.key, Key::Escape) {
                app.settings.revert_bench_preset_inputs();
                true
            } else {
                false
            }
        })
        .w(r(BENCH_INPUT_WIDTH_REM, rem_size))
        .min_h(r(CONTROL_MIN_HEIGHT_REM, rem_size))
        .px(r(SPACE_SMALL_REM, rem_size))
        .py(r(SPACE_TINY_REM, rem_size))
        .fill(Palette::color(p.inset))
        .border(
            r(CONTROL_BORDER_REM, rem_size),
            Palette::color(border_color),
        )
        .radius(r(CONTROL_RADIUS_REM, rem_size))
        .color(Palette::color(text_color))
}

fn developer_group(state: &SettingsState, dark: bool, p: Palette, rem_size: f32) -> El {
    let preferences = state.preferences();
    let selected = preferences.developer_mode();
    let control = toggle_switch(
        "developer-mode-toggle",
        "Development metrics",
        "Show telemetry and raw counters",
        selected,
        true,
        p,
        rem_size,
        move |app: &mut AppState, _tx: &mut Tx| {
            app.settings.update_developer_mode(!selected);
        },
    );
    group_card(
        SettingsGroup::Developer,
        dark,
        state.highlighted_group() == Some(SettingsGroup::Developer),
        p,
        rem_size,
    )
    .child(labelled_row(
        p,
        rem_size,
        "⌥",
        "Development metrics",
        Some("Show telemetry and raw counters".to_owned()),
        control,
    ))
}

fn window_size_menu(preferences: &Preferences, p: Palette, rem_size: f32) -> El {
    let items = WINDOW_SIZE_CHOICES
        .into_iter()
        .map(|(size, id)| {
            let detail = match size.preset_dimensions() {
                Some((width, height)) => format!("{width:.0} × {height:.0}"),
                None => "Full display".to_owned(),
            };
            popup_item(
                id,
                size.label().to_owned(),
                detail,
                window_size_description(size),
                preferences.window_size() == size,
                p,
                rem_size,
                move |app: &mut AppState, _tx: &mut Tx| {
                    app.settings.close_popup();
                    app.settings.update_window_size(size);
                },
            )
        })
        .collect();
    popup_menu(
        "settings-window-size-menu",
        "Window size on launch",
        items,
        p,
        rem_size,
    )
    .anchored_fit(
        "window-size-menu",
        Side::Bottom,
        Align::Start,
        r(POPUP_GAP_REM, rem_size),
    )
}

fn accumulation_menu(preferences: &Preferences, p: Palette, rem_size: f32) -> El {
    let items = ACCUMULATION_CHOICES
        .into_iter()
        .map(|(ms, id)| {
            let detail = if ms == app_service_core::DEFAULT_ACCUMULATION_MS {
                "Default".to_owned()
            } else {
                String::new()
            };
            popup_item(
                id,
                accumulation_label(ms),
                detail,
                accumulation_description(ms),
                preferences.accumulation_ms() == ms,
                p,
                rem_size,
                move |app: &mut AppState, _tx: &mut Tx| {
                    app.settings.close_popup();
                    app.settings.apply_or_note(SettingsCommand::SetAccumulationMs(ms));
                },
            )
        })
        .collect();
    popup_menu(
        "settings-accumulation-menu",
        "Event accumulation",
        items,
        p,
        rem_size,
    )
    .anchored_fit(
        "accumulation-menu",
        Side::Bottom,
        Align::Start,
        r(POPUP_GAP_REM, rem_size),
    )
}
