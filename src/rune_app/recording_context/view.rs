use native_stream_types::recording_context::{
    CalibrationStatus, ContextField, ContextUnit, LoadingMode, RecordingIntent,
};
use rune::{
    Cx, El, Key, KeyEvent, ScrollSpec, TextEdit, TextStyle, Tx, col, edit_access_opt, row, text,
    text_input,
};

use crate::rune_app::recording_context::evidence::{
    BiasEvidence, EvidenceRow, EvidenceSection, SectionId,
};
use crate::rune_app::recording_context::model::{
    CALIBRATION_CHOICES, ChoiceGroup, EDITOR_BLOCKS, EditorBlock, FieldPresentation,
    INTENT_CHOICES, LOADING_CHOICES, ValueState, calibration_label, field_state_line, intent_label,
    loading_label, unit_label,
};
use crate::rune_app::recording_context::scan::ProvenanceLoadState;
use crate::rune_app::recording_context::state::{
    ClosePrompt, FocusTarget, RecordingContextMode, RecordingContextState,
};
use crate::rune_app::state::AppState;
use crate::rune_ui::palette::{ButtonTone, Palette};
use crate::rune_ui::primitives::{action_button, pane};
use crate::rune_ui::tokens::{rem, rem_size_for_width};

struct ViewContext {
    palette: Palette,
    dark: bool,
    rem_size: f32,
}

impl ViewContext {
    fn size(&self, units: f32) -> f32 {
        rem(units, self.rem_size)
    }

    fn color(&self, value: u32) -> rune::Color {
        Palette::color(value)
    }

    fn text_style(&self, em: f32, weight: f32) -> TextStyle {
        TextStyle::new(self.size(em), weight).lh(self.size(em * 1.35))
    }

    fn mono_style(&self, em: f32) -> TextStyle {
        TextStyle::new(self.size(em), 400.0)
            .lh(self.size(em * 1.35))
            .mono()
    }
}

#[derive(Clone, Copy)]
enum ChoiceSelection {
    Intent(RecordingIntent),
    Loading(LoadingMode),
    Calibration(CalibrationStatus),
}

pub fn view(app: &AppState, cx: &mut Cx<AppState>) -> El {
    let dark = cx.system_dark();
    let palette = Palette::for_dark(dark);
    let rem_size = rem_size_for_width(cx.window_width());
    cx.foreground(Palette::color(palette.text));
    let view_context = ViewContext {
        palette,
        dark,
        rem_size,
    };
    let state = &app.recording_context;
    match state.mode() {
        RecordingContextMode::Closed => closed_view(&view_context),
        mode => open_view(state, &view_context, mode),
    }
}

fn closed_view(view_context: &ViewContext) -> El {
    col()
        .key("recording-context-root")
        .role("group")
        .label("Recording Context")
        .w_full()
        .h_full()
        .padding(view_context.size(1.0))
        .fill(view_context.color(view_context.palette.background))
        .child(
            text("Recording Context")
                .font(view_context.text_style(1.1, 600.0))
                .color(view_context.color(view_context.palette.text)),
        )
}

fn open_view(
    state: &RecordingContextState,
    view_context: &ViewContext,
    mode: RecordingContextMode,
) -> El {
    let editing = mode == RecordingContextMode::Editor;
    let locked = state.locked();
    let title = if editing {
        "Recording context"
    } else {
        "Recording provenance"
    };
    let scope = if editing && !locked {
        "Declarations apply to the next recording. This window never edits a saved MCAP."
    } else if editing {
        "Immutable context captured when recording started. Unsaved edits stay local until recording stops."
    } else {
        "Read-only summary of a saved MCAP. Nothing here changes the file."
    };
    let hint = if editing && !locked {
        "Tab moves focus. Enter or Space activates the focused control. Page Up/Down scroll. Command-Enter saves. Escape closes."
    } else {
        "Tab moves focus. Enter or Space activates the focused control. Page Up/Down scroll. Copy actions include the full text. Escape closes."
    };
    let scroll_label = if editing && !locked {
        "Recording context sections"
    } else {
        "Recording evidence sections"
    };
    let status = footer_status(state, editing);
    let scroll_focusable = !editing || locked;
    let content = if editing && !locked {
        editor_content(state, view_context)
    } else {
        evidence_content(state, view_context)
    };
    let scroll_content = col()
        .key("context-scroll-content")
        .w_full()
        .min_w(0.0)
        .gap(view_context.size(0.75))
        .children(content);
    let scroll_pane = col()
        .key("context-scroll")
        .role("group")
        .label(scroll_label)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(view_context.size(0.75))
        .px(view_context.size(0.75))
        .pb(view_context.size(0.75))
        .focusable(scroll_focusable)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(scroll_content);
    let header_pane = col()
        .key("context-header")
        .role("group")
        .label("Recording context header")
        .w_full()
        .gap(view_context.size(0.3))
        .padding(view_context.size(0.75))
        .child(
            text(title)
                .key("context-title")
                .role("heading")
                .label(title)
                .font(view_context.text_style(1.4, 600.0))
                .color(view_context.color(view_context.palette.text)),
        )
        .child(caption(view_context, scope))
        .child(caption(view_context, hint));
    let footer_pane = footer(state, view_context, editing, locked, status);
    let window_pane = col()
        .key("recording-context-window")
        .role("group")
        .label(title)
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .child(header_pane)
        .child(scroll_pane)
        .child(footer_pane);
    col()
        .key("recording-context-root")
        .role("application")
        .label(title)
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .fill(view_context.color(view_context.palette.background))
        .color(view_context.color(view_context.palette.text))
        .on_key(|app_state: &mut AppState, event: &KeyEvent, tx: &mut Tx| {
            handle_key(app_state, event, tx)
        })
        .child(window_pane)
}

fn handle_key(state: &mut AppState, event: &KeyEvent, _tx: &mut Tx) -> bool {
    match &event.key {
        Key::Escape => {
            state.recording_context.request_close();
            true
        }
        Key::Enter if event.mods.cmd => {
            state.recording_context.request_save();
            true
        }
        Key::Command('w') | Key::Command('W') if event.mods.cmd => {
            state.recording_context.request_close();
            true
        }
        _ => false,
    }
}

fn footer_status(state: &RecordingContextState, editing: bool) -> String {
    let message = state.display_message();
    if !message.is_empty() {
        return message;
    }
    if editing {
        return message;
    }
    match state.provenance_load_state() {
        ProvenanceLoadState::Idle => "No recording provenance is loaded.".into(),
        ProvenanceLoadState::Loading { path, .. } => {
            format!("Inspecting {}.", path.display())
        }
        ProvenanceLoadState::Loaded { .. } => String::new(),
        ProvenanceLoadState::Failed { .. } => match state.provenance_error() {
            Some(error) => format!("Provenance inspection failed: {error}"),
            None => "Provenance inspection failed.".into(),
        },
        ProvenanceLoadState::Cancelled { .. } => "Provenance inspection cancelled.".into(),
    }
}

fn caption(view_context: &ViewContext, content: impl Into<String>) -> El {
    text(content.into())
        .font(view_context.text_style(0.82, 400.0))
        .color(view_context.color(view_context.palette.secondary))
        .w_full()
        .min_w(0.0)
}

fn bold_label(view_context: &ViewContext, content: impl Into<String>) -> El {
    text(content.into())
        .font(view_context.text_style(0.92, 600.0))
        .color(view_context.color(view_context.palette.text))
        .w_full()
        .min_w(0.0)
}

fn heading(view_context: &ViewContext, heading_text: &'static str) -> El {
    let heading_key = format!("context-section-{heading_text}");
    text(heading_text)
        .key(heading_key)
        .role("heading")
        .label(heading_text)
        .font(view_context.text_style(1.05, 600.0))
        .color(view_context.color(view_context.palette.text))
        .w_full()
        .min_w(0.0)
        .pt(view_context.size(0.5))
}

fn style_button(
    base_button: El,
    view_context: &ViewContext,
    tone: ButtonTone,
    selected: Option<bool>,
) -> El {
    let border_width = view_context.size(0.07);
    let radius = view_context.size(0.4);
    let (fill_color, text_color, border_color) = match (selected, tone) {
        (Some(true), _) => (
            view_context.palette.accent,
            view_context.palette.on_accent,
            view_context.palette.accent,
        ),
        (Some(false), _) => (
            view_context.palette.inset,
            view_context.palette.text,
            view_context.palette.control_border,
        ),
        (None, ButtonTone::Primary) => (
            view_context.palette.accent,
            view_context.palette.on_accent,
            view_context.palette.accent,
        ),
        (None, ButtonTone::Danger) => (
            view_context.palette.danger,
            view_context.palette.on_danger,
            view_context.palette.danger,
        ),
        (None, ButtonTone::Secondary) | (None, ButtonTone::Ghost) => (
            view_context.palette.inset,
            view_context.palette.text,
            view_context.palette.control_border,
        ),
    };
    base_button
        .px(view_context.size(0.6))
        .py(view_context.size(0.32))
        .radius(radius)
        .fill(view_context.color(fill_color))
        .border(border_width, view_context.color(border_color))
        .color(view_context.color(text_color))
}

fn button(
    view_context: &ViewContext,
    key: impl Into<String>,
    label: impl Into<String>,
    tone: ButtonTone,
    selected: Option<bool>,
    on_press: impl Fn(&mut AppState, &mut Tx) + 'static,
) -> El {
    let base = action_button::<AppState>(key, label, true, on_press);
    style_button(base, view_context, tone, selected)
}

fn with_autofocus(base_button: El, focused: bool) -> El {
    if focused {
        base_button.autofocus()
    } else {
        base_button
    }
}

fn editor_content(state: &RecordingContextState, view_context: &ViewContext) -> Vec<El> {
    EDITOR_BLOCKS
        .into_iter()
        .map(|block| match block {
            EditorBlock::Summary => editor_summary(state, view_context),
            EditorBlock::Heading(heading_text) => heading(view_context, heading_text),
            EditorBlock::Choice(ChoiceGroup::Intent) => {
                let options = INTENT_CHOICES
                    .into_iter()
                    .enumerate()
                    .map(|(index, value)| {
                        (
                            format!("context-intent-{index}"),
                            intent_label(value),
                            state.draft().intent == value,
                            ChoiceSelection::Intent(value),
                        )
                    })
                    .collect::<Vec<_>>();
                choice_card(
                    view_context,
                    "context-intent-group",
                    "Recording intent",
                    "Research intent is an operator declaration. It does not qualify the trial.",
                    options,
                )
            }
            EditorBlock::Choice(ChoiceGroup::Loading) => {
                let options = LOADING_CHOICES
                    .into_iter()
                    .enumerate()
                    .map(|(index, value)| {
                        (
                            format!("context-loading-{index}"),
                            loading_label(value),
                            state.draft().loading == value,
                            ChoiceSelection::Loading(value),
                        )
                    })
                    .collect::<Vec<_>>();
                choice_card(
                    view_context,
                    "context-loading-group",
                    "Loading mode",
                    "Declare how the sample is loaded, or mark it Unknown or Not applicable.",
                    options,
                )
            }
            EditorBlock::Choice(ChoiceGroup::Calibration) => {
                let options = CALIBRATION_CHOICES
                    .into_iter()
                    .enumerate()
                    .map(|(index, value)| {
                        (
                            format!("context-calibration-{index}"),
                            calibration_label(value),
                            state.draft().calibration == value,
                            ChoiceSelection::Calibration(value),
                        )
                    })
                    .collect::<Vec<_>>();
                choice_card(
                    view_context,
                    "context-calibration-group",
                    "Calibration status",
                    "Operator-declared calibration requires a calibration reference below.",
                    options,
                )
            }
            EditorBlock::Field(field) => field_card(state, view_context, field),
            EditorBlock::Note => caption(
                view_context,
                "Biases and threshold registers are fixed when recording starts. Inspect a saved MCAP for requested, applied and readback evidence.",
            ),
        })
        .collect()
}

fn editor_summary(state: &RecordingContextState, view_context: &ViewContext) -> El {
    let summary = state.summary();
    let items = row()
        .key("context-summary-items")
        .w_full()
        .min_w(0.0)
        .gap(view_context.size(0.75))
        .flex_wrap()
        .children(summary.items.iter().enumerate().map(|(index, item)| {
            col()
                .key(format!("context-summary-item-{index}"))
                .gap(view_context.size(0.15))
                .child(caption(view_context, item.label))
                .child(
                    text(item.value.clone())
                        .font(view_context.text_style(0.92, 600.0))
                        .color(view_context.color(view_context.palette.text)),
                )
        }));
    pane("context-summary", summary.aria.clone(), view_context.dark)
        .padding(view_context.size(0.75))
        .gap(view_context.size(0.35))
        .w_full()
        .min_w(0.0)
        .fill(view_context.color(view_context.palette.inset))
        .border(
            view_context.size(0.07),
            view_context.color(view_context.palette.accent),
        )
        .child(caption(
            view_context,
            "Values are saved as declared: known, unknown or not applicable.",
        ))
        .child(items)
        .child(caption(view_context, summary.detail))
}

fn choice_card(
    view_context: &ViewContext,
    card_key: &'static str,
    title: &'static str,
    help: &'static str,
    options: Vec<(String, &'static str, bool, ChoiceSelection)>,
) -> El {
    let choices = row()
        .key(format!("{card_key}-options"))
        .w_full()
        .min_w(0.0)
        .gap(view_context.size(0.5))
        .flex_wrap()
        .children(
            options
                .into_iter()
                .map(|(option_id, option_text, selected, selection)| {
                    let aria_label = format!("{title}: {option_text}");
                    let base_button = button(
                        view_context,
                        option_id,
                        option_text,
                        ButtonTone::Secondary,
                        Some(selected),
                        move |app_state: &mut AppState, _tx: &mut Tx| match selection {
                            ChoiceSelection::Intent(value) => {
                                app_state.recording_context.set_intent(value);
                            }
                            ChoiceSelection::Loading(value) => {
                                app_state.recording_context.set_loading(value);
                            }
                            ChoiceSelection::Calibration(value) => {
                                app_state.recording_context.set_calibration(value);
                            }
                        },
                    )
                    .label(aria_label)
                    .description(help)
                    .checked(selected);
                    base_button
                }),
        );
    pane(card_key, title, view_context.dark)
        .padding(view_context.size(0.75))
        .gap(view_context.size(0.35))
        .w_full()
        .min_w(0.0)
        .description(help)
        .child(bold_label(view_context, title))
        .child(caption(view_context, help))
        .child(choices)
}

fn field_card(
    state: &RecordingContextState,
    view_context: &ViewContext,
    field: ContextField,
) -> El {
    let pane_key = format!("context-field-{}", field.key());
    let Some(draft_value) = state.draft().value(field) else {
        return pane(pane_key, field.label(), view_context.dark)
            .padding(view_context.size(0.75))
            .gap(view_context.size(0.3))
            .w_full()
            .min_w(0.0)
            .child(bold_label(view_context, field.label()))
            .child(caption(view_context, "This context field is unavailable."));
    };
    let expanded = state.expanded() == Some(field);
    let state_line = field_state_line(field, draft_value);
    let card_label = format!("{}. {}", field.label(), state_line);
    let toggle_text = if expanded { "Done" } else { "Change" };
    let toggle_label = if expanded {
        format!("Close {} controls", field.label())
    } else {
        format!("Change {}", field.label())
    };
    let toggle_focused = state.focus_target() == Some(FocusTarget::FieldToggle(field));
    let toggle = with_autofocus(
        button(
            view_context,
            format!("context-field-{}-toggle", field.key()),
            toggle_text,
            ButtonTone::Secondary,
            Some(expanded),
            move |app_state: &mut AppState, _tx: &mut Tx| {
                app_state.recording_context.toggle_field(field);
            },
        )
        .label(toggle_label)
        .description(field.help())
        .checked(expanded),
        toggle_focused,
    );
    let header_row = row()
        .key(format!("context-field-{}-header", field.key()))
        .w_full()
        .min_w(0.0)
        .gap(view_context.size(0.5))
        .items_start()
        .justify_between()
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(view_context.size(0.15))
                .child(bold_label(view_context, field.label()))
                .child(caption(view_context, state_line)),
        )
        .child(toggle);
    let mut card = pane(pane_key, card_label, view_context.dark)
        .padding(view_context.size(0.75))
        .gap(view_context.size(0.35))
        .w_full()
        .min_w(0.0)
        .description(field.help())
        .child(header_row);
    if expanded {
        card = card.child(caption(view_context, field.help()));
        let state_buttons =
            row()
                .key(format!("context-field-{}-states", field.key()))
                .w_full()
                .min_w(0.0)
                .gap(view_context.size(0.4))
                .flex_wrap()
                .children(ValueState::ALL.into_iter().enumerate().map(
                    |(state_index, value_state)| {
                        let selected = draft_value.state == value_state;
                        let state_key = format!("context-{}-state-{state_index}", field.key());
                        let state_aria = format!("{}: {}", field.label(), value_state.label());
                        let state_focused = state.focus_target()
                            == Some(FocusTarget::FieldState(field, value_state));
                        with_autofocus(
                            button(
                                view_context,
                                state_key,
                                value_state.label(),
                                ButtonTone::Secondary,
                                Some(selected),
                                move |app_state: &mut AppState, _tx: &mut Tx| {
                                    app_state
                                        .recording_context
                                        .set_field_state(field, value_state);
                                },
                            )
                            .label(state_aria)
                            .description(field.help())
                            .checked(selected),
                            state_focused,
                        )
                    },
                ));
        card = card.child(state_buttons);
        if draft_value.state == ValueState::Supplied {
            if let Some(edit) = state.field_edit(field) {
                card = card.child(field_input(state, view_context, field, edit));
            } else {
                card = card.child(caption(view_context, "This context field is unavailable."));
            }
            if !field.units().is_empty() {
                let unit_prompt = if draft_value.unit == ContextUnit::Unspecified {
                    "Choose a unit:"
                } else {
                    "Unit:"
                };
                let unit_buttons = row()
                    .key(format!("context-field-{}-unit-options", field.key()))
                    .w_full()
                    .min_w(0.0)
                    .gap(view_context.size(0.4))
                    .flex_wrap()
                    .children(field.units().iter().copied().enumerate().map(
                        |(unit_index, unit)| {
                            let selected = draft_value.unit == unit;
                            let unit_key = format!("context-{}-unit-{unit_index}", field.key());
                            let unit_aria = format!("{} unit: {}", field.label(), unit_label(unit));
                            button(
                                view_context,
                                unit_key,
                                unit_label(unit),
                                ButtonTone::Secondary,
                                Some(selected),
                                move |app_state: &mut AppState, _tx: &mut Tx| {
                                    app_state.recording_context.set_field_unit(field, unit);
                                },
                            )
                            .label(unit_aria)
                            .description(format!(
                                "Selects {} as the unit for {}.",
                                unit_label(unit),
                                field.label()
                            ))
                            .checked(selected)
                        },
                    ));
                card = card
                    .child(caption(view_context, unit_prompt))
                    .child(unit_buttons);
            }
        }
    }
    for (issue_index, issue) in state
        .issues()
        .iter()
        .filter(|issue| issue.field == field)
        .enumerate()
    {
        let issue_message = issue.message();
        let error_key = if issue_index == 0 {
            format!("context-field-{}-error", field.key())
        } else {
            format!("context-field-{}-error-{issue_index}", field.key())
        };
        card = card.child(
            text(issue_message.clone())
                .key(error_key)
                .role("alert")
                .label(format!("{}: {}", field.label(), issue_message))
                .font(view_context.text_style(0.85, 600.0))
                .color(view_context.color(view_context.palette.danger))
                .w_full()
                .min_w(0.0),
        );
    }
    card
}

fn field_input(
    state: &RecordingContextState,
    view_context: &ViewContext,
    field: ContextField,
    edit: &TextEdit,
) -> El {
    let input = text_input(edit, view_context.text_style(0.92, 400.0))
        .key(format!("context-field-{}-input", field.key()))
        .label(field.label())
        .description(field.help())
        .single_line()
        .w_full()
        .min_w(0.0)
        .px(view_context.size(0.5))
        .py(view_context.size(0.35))
        .fill(view_context.color(view_context.palette.inset))
        .border(
            view_context.size(0.07),
            view_context.color(view_context.palette.control_border),
        )
        .radius(view_context.size(0.35))
        .color(view_context.color(view_context.palette.text))
        .placeholder(
            "Enter a value",
            view_context.color(view_context.palette.secondary),
        )
        .reveal_caret_on_focus(true)
        .scroll_margin(view_context.size(0.5))
        .invalid(state.issue_for(field).is_some())
        .on_edit_opt(edit_access_opt(move |app_state: &mut AppState| {
            app_state.recording_context.edit_mut(field)
        }))
        .on_input_change(move |app_state: &mut AppState, _tx: &mut Tx| {
            app_state.recording_context.sync_field_text_from_edit(field);
        })
        .on_submit(move |app_state: &mut AppState, _tx: &mut Tx| {
            app_state.recording_context.request_save();
        });
    if state.focus_target() == Some(FocusTarget::FieldInput(field)) {
        input.autofocus()
    } else {
        input
    }
}

fn evidence_content(state: &RecordingContextState, view_context: &ViewContext) -> Vec<El> {
    let mut items = Vec::new();
    if state.is_inspector() {
        match state.provenance_load_state() {
            ProvenanceLoadState::Loading { path, .. } => {
                items.push(status_card(
                    view_context,
                    "provenance-status",
                    "Recording provenance status",
                    format!("Inspecting {}.", path.display()),
                    false,
                ));
            }
            ProvenanceLoadState::Failed { .. } => {
                let error_text = match state.provenance_error() {
                    Some(error) => format!("Provenance inspection failed: {error}"),
                    None => "Provenance inspection failed.".into(),
                };
                items.push(status_card(
                    view_context,
                    "provenance-error",
                    "Provenance inspection failed",
                    error_text,
                    true,
                ));
            }
            ProvenanceLoadState::Cancelled { .. } => {
                items.push(status_card(
                    view_context,
                    "provenance-cancelled",
                    "Provenance inspection cancelled",
                    "Provenance inspection cancelled.".into(),
                    false,
                ));
            }
            ProvenanceLoadState::Idle => {
                items.push(status_card(
                    view_context,
                    "provenance-idle",
                    "No recording provenance loaded",
                    "No recording provenance is loaded.".into(),
                    false,
                ));
            }
            ProvenanceLoadState::Loaded { .. } => {}
        }
    }
    for (index, section) in state.evidence_sections(true).into_iter().enumerate() {
        items.push(evidence_section_card(view_context, &section, index));
    }
    items
}

fn status_card(
    view_context: &ViewContext,
    card_key: &'static str,
    label: &'static str,
    message: String,
    is_alert: bool,
) -> El {
    let role = if is_alert { "alert" } else { "status" };
    let text_color = if is_alert {
        view_context.palette.danger
    } else {
        view_context.palette.secondary
    };
    pane(card_key, label, view_context.dark)
        .padding(view_context.size(0.75))
        .w_full()
        .min_w(0.0)
        .role(role)
        .label(message.clone())
        .busy(matches!(card_key, "provenance-status"))
        .child(
            text(message)
                .font(view_context.text_style(0.92, 500.0))
                .color(view_context.color(text_color))
                .w_full()
                .min_w(0.0),
        )
}

fn evidence_section_card(
    view_context: &ViewContext,
    section: &EvidenceSection,
    index: usize,
) -> El {
    let section_key = section.id.key();
    let card_key = format!("provenance-section-{section_key}");
    let card_label = format!("{} section", section.title);
    let is_file = section.id == SectionId::File;
    let fill_color = if is_file {
        view_context.palette.inset
    } else {
        view_context.palette.surface
    };
    let border_color = if is_file {
        view_context.palette.accent
    } else {
        view_context.palette.border
    };
    let heading_key = format!("evidence-heading-{section_key}-{index}");
    let mut card = pane(card_key, card_label, view_context.dark)
        .padding(view_context.size(0.75))
        .gap(view_context.size(0.35))
        .w_full()
        .min_w(0.0)
        .fill(view_context.color(fill_color))
        .border(view_context.size(0.07), view_context.color(border_color))
        .child(
            text(section.title)
                .key(heading_key)
                .role("heading")
                .label(section.title)
                .font(view_context.text_style(1.0, 600.0))
                .color(view_context.color(view_context.palette.text))
                .w_full()
                .min_w(0.0),
        );
    if let Some(summary) = &section.summary {
        card = card.child(caption(view_context, summary.clone()));
    }
    for (row_index, evidence_row) in section.rows.iter().enumerate() {
        card = card.child(evidence_row_element(
            view_context,
            evidence_row,
            section_key,
            row_index,
        ));
    }
    if let Some(bias) = &section.bias {
        card = card.child(bias_table(view_context, bias));
    }
    card
}

fn evidence_row_element(
    view_context: &ViewContext,
    evidence_row: &EvidenceRow,
    section_key: &'static str,
    row_index: usize,
) -> El {
    let row_key = format!("evidence-row-{section_key}-{row_index}");
    let row_label = match &evidence_row.detail {
        Some(detail) => format!("{}: {}. {detail}", evidence_row.label, evidence_row.value),
        None => format!("{}: {}", evidence_row.label, evidence_row.value),
    };
    let value_style = if evidence_row.monospace {
        view_context.mono_style(0.88)
    } else {
        view_context.text_style(0.92, 400.0)
    };
    let mut row = col()
        .key(row_key)
        .role("group")
        .label(row_label)
        .w_full()
        .min_w(0.0)
        .gap(view_context.size(0.12))
        .py(view_context.size(0.15))
        .child(caption(view_context, evidence_row.label.clone()))
        .child(
            text(evidence_row.value.clone())
                .font(value_style)
                .color(view_context.color(view_context.palette.text))
                .w_full()
                .min_w(0.0)
                .selectable(true),
        );
    if let Some(detail) = &evidence_row.detail {
        row = row.child(caption(view_context, detail.clone()));
    }
    row
}

fn bias_table(view_context: &ViewContext, bias: &BiasEvidence) -> El {
    let header_cell = |header_text: String| {
        text(header_text)
            .font(view_context.text_style(0.82, 600.0))
            .color(view_context.color(view_context.palette.secondary))
            .grow(1.0)
            .min_w(0.0)
    };
    let headers = row()
        .key("provenance-bias-header")
        .w_full()
        .min_w(0.0)
        .gap(view_context.size(0.5))
        .child(header_cell("Requested".into()))
        .child(header_cell(bias.applied_header.clone()))
        .child(header_cell(bias.current_header.clone()));
    let rows = bias.rows.iter().map(|bias_row| {
        let row_aria = format!(
            "{} ({}): requested {}, applied {}, current {}",
            bias_row.name,
            bias_row.register,
            bias_row.requested,
            crate::rune_app::recording_context::evidence::bias_cell(bias_row.applied),
            crate::rune_app::recording_context::evidence::bias_cell(bias_row.current)
        );
        let applied_color = if bias_row.applied.is_some() {
            view_context.palette.text
        } else {
            view_context.palette.secondary
        };
        let current_color = if bias_row.current.is_some() {
            view_context.palette.text
        } else {
            view_context.palette.secondary
        };
        col()
            .key(format!("bias-row-{}", bias_row.register))
            .role("group")
            .label(row_aria)
            .w_full()
            .min_w(0.0)
            .gap(view_context.size(0.2))
            .padding(view_context.size(0.5))
            .fill(view_context.color(view_context.palette.inset))
            .radius(view_context.size(0.35))
            .child(
                text(format!("{} ({})", bias_row.name, bias_row.register))
                    .font(view_context.text_style(0.88, 600.0))
                    .color(view_context.color(view_context.palette.text)),
            )
            .child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .gap(view_context.size(0.5))
                    .child(
                        text(bias_row.requested.to_string())
                            .font(view_context.mono_style(0.86))
                            .color(view_context.color(view_context.palette.text))
                            .grow(1.0)
                            .min_w(0.0),
                    )
                    .child(
                        text(crate::rune_app::recording_context::evidence::bias_cell(
                            bias_row.applied,
                        ))
                        .font(view_context.mono_style(0.86))
                        .color(view_context.color(applied_color))
                        .grow(1.0)
                        .min_w(0.0),
                    )
                    .child(
                        text(crate::rune_app::recording_context::evidence::bias_cell(
                            bias_row.current,
                        ))
                        .font(view_context.mono_style(0.86))
                        .color(view_context.color(current_color))
                        .grow(1.0)
                        .min_w(0.0),
                    ),
            )
    });
    col()
        .key("provenance-bias-table")
        .role("group")
        .label("Bias register comparison: requested, applied and current evidence")
        .w_full()
        .min_w(0.0)
        .gap(view_context.size(0.35))
        .child(caption(view_context, bias.note.clone()))
        .child(headers)
        .children(rows)
}

fn footer(
    state: &RecordingContextState,
    view_context: &ViewContext,
    editing: bool,
    locked: bool,
    status: String,
) -> El {
    let mut footer = pane(
        "context-footer",
        "Recording context actions",
        view_context.dark,
    )
    .padding(view_context.size(0.75))
    .gap(view_context.size(0.4))
    .w_full()
    .min_w(0.0)
    .radius(0.0)
    .child(
        text(status.clone())
            .key("context-message")
            .role("status")
            .label(status)
            .font(view_context.text_style(0.86, 500.0))
            .color(view_context.color(view_context.palette.text))
            .w_full()
            .min_w(0.0),
    );
    if state.close_prompt() == ClosePrompt::ConfirmDiscard {
        let keep_editing_focused = state.focus_target() == Some(FocusTarget::KeepEditing);
        let discard_focused = state.focus_target() == Some(FocusTarget::Discard);
        let confirmation = pane(
            "context-discard-confirmation",
            "Discard unsaved edits and close this window? Saved context is unchanged.",
            view_context.dark,
        )
        .role("alert")
        .padding(view_context.size(0.5))
        .gap(view_context.size(0.35))
        .w_full()
        .min_w(0.0)
        .fill(view_context.color(view_context.palette.inset))
        .border(view_context.size(0.07), view_context.color(view_context.palette.danger))
        .child(caption(
            view_context,
            "Unsaved edits will be discarded. Saved context is unchanged.",
        ))
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(view_context.size(0.5))
                .flex_wrap()
                .items_center()
                .child(with_autofocus(
                    button(
                        view_context,
                        "context-keep-editing",
                        "Keep Editing",
                        ButtonTone::Secondary,
                        None,
                        |app_state: &mut AppState, _tx: &mut Tx| {
                            app_state.recording_context.keep_editing();
                        },
                    )
                    .description("Keeps this window open. Unsaved edits stay in the editor."),
                    keep_editing_focused,
                ))
                .child(with_autofocus(
                    button(
                        view_context,
                        "context-discard",
                        "Discard and Close",
                        ButtonTone::Danger,
                        None,
                        |app_state: &mut AppState, _tx: &mut Tx| {
                            app_state.recording_context.confirm_discard_and_close();
                        },
                    )
                    .description(
                        "Closes this window and discards unsaved edits. Saved context is unchanged.",
                    ),
                    discard_focused,
                )),
        );
        return footer.child(confirmation);
    }
    let dirty = state.is_dirty();
    let close_label = if dirty { "Discard and Close" } else { "Close" };
    let close_tone = if dirty {
        ButtonTone::Danger
    } else {
        ButtonTone::Secondary
    };
    let close_description = if dirty {
        "Closes this window. You will be asked before unsaved edits are discarded."
    } else {
        "Closes this window. Saved context is unchanged."
    };
    let close_focused = state.focus_target() == Some(FocusTarget::Close);
    let close_button = with_autofocus(
        button(
            view_context,
            "context-close",
            close_label,
            close_tone,
            None,
            |app_state: &mut AppState, _tx: &mut Tx| {
                app_state.recording_context.request_close();
            },
        )
        .description(close_description),
        close_focused,
    );
    let destructive_actions = row()
        .key("context-destructive-actions")
        .role("group")
        .label("Close window")
        .gap(view_context.size(0.4))
        .items_center()
        .child(close_button);
    let path_available = state.recording_path().is_some();
    let copy_focused = state.focus_target() == Some(FocusTarget::CopyPath);
    let copy_provenance_focused = state.focus_target() == Some(FocusTarget::CopyProvenance);
    let mut secondary_actions = row()
        .key("context-secondary-actions")
        .role("group")
        .label("Copy actions")
        .gap(view_context.size(0.4))
        .items_center()
        .flex_wrap();
    if path_available {
        secondary_actions = secondary_actions.child(with_autofocus(
            button(
                view_context,
                "context-copy-path",
                "Copy Path",
                ButtonTone::Secondary,
                None,
                |app_state: &mut AppState, tx: &mut Tx| {
                    if let Some(path_text) = app_state.recording_context.copy_path() {
                        tx.copy(path_text);
                    }
                },
            )
            .description("Copies the full recording file path to the clipboard."),
            copy_focused,
        ));
    }
    let copy_provenance_visible = if editing {
        locked
    } else {
        state.provenance().is_some()
    };
    if copy_provenance_visible {
        secondary_actions = secondary_actions.child(with_autofocus(
            button(
                view_context,
                "context-copy",
                "Copy Provenance",
                ButtonTone::Secondary,
                None,
                |app_state: &mut AppState, tx: &mut Tx| {
                    if let Some(evidence) = app_state.recording_context.copy_provenance() {
                        tx.copy(evidence);
                    }
                },
            )
            .description(
                "Copies the full recording provenance evidence to the clipboard, including entries not shown in the window.",
            ),
            copy_provenance_focused,
        ));
    }
    let actions_row = row()
        .key("context-footer-actions")
        .role("group")
        .label("Context actions")
        .w_full()
        .min_w(0.0)
        .gap(view_context.size(0.5))
        .flex_wrap()
        .items_center()
        .justify_between()
        .child(destructive_actions)
        .child(secondary_actions);
    let save_focused = state.focus_target() == Some(FocusTarget::Save);
    let mut actions_row = actions_row;
    if editing && !locked {
        let save_button = with_autofocus(
            button(
                view_context,
                "context-save",
                "Save Context",
                ButtonTone::Primary,
                None,
                |app_state: &mut AppState, _tx: &mut Tx| {
                    app_state.recording_context.request_save();
                },
            )
            .description(
                "Saves the recording context for the next recording. This does not edit a saved MCAP.",
            ),
            save_focused,
        );
        actions_row = actions_row.child(
            row()
                .key("context-primary-actions")
                .role("group")
                .label("Primary action")
                .items_center()
                .child(save_button),
        );
    }
    footer.child(actions_row)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rune_app::recording_context::evidence::{
        CompletionEvidence, ProvenanceNotice, RecordingProvenance, ValidationEvidence,
    };
    use crate::rune_app::recording_context::scan::ProvenanceScanOutcome;
    use crate::rune_app::recording_context::state::{CopyKind, RecordingContextSnapshot};
    use capture_protocol_core::configuration::{ConfigurationState, DeviceSensorConfiguration};
    use capture_protocol_core::wire;
    use native_stream_types::recording_context::{ContextValue, RecordingContext, TextField};
    use rune::{Env, Runtime};
    use std::path::PathBuf;

    fn app_state() -> AppState {
        AppState::default()
    }

    fn provenance_fixture() -> RecordingProvenance {
        let mut requested = DeviceSensorConfiguration::default();
        requested.biases.diff_on = 77;
        let configuration = ConfigurationState {
            session_generation: 4,
            request_id: 5,
            acknowledged_request_id: 3,
            requested,
            current: None,
            current_origin: wire::ValueOrigin::Unknown,
            applied: None,
            applied_origin: wire::ValueOrigin::Unknown,
            apply_status: wire::ApplyStatus::AppliedUnverified,
            readback_mode: wire::ReadbackMode::ApplicationShadow,
            transport: Default::default(),
            visualization: Default::default(),
            recording: Default::default(),
            error: None,
        };
        RecordingProvenance {
            path: PathBuf::from("/records/run-試料.mcap"),
            context: Some(RecordingContext {
                intent: RecordingIntent::ResearchDeclared,
                loading_mode: LoadingMode::Pressure,
                skin_sample: ContextValue::Known("recorded sample".into()),
                contact_force: ContextValue::NotApplicable,
                ..Default::default()
            }),
            configuration: Some(configuration),
            validation: ValidationEvidence {
                completion: Some(CompletionEvidence::LegacyUnknown),
                completion_detail: Some("legacy_unknown".into()),
                event_count: Some(128),
                trigger_count: Some(16),
                source_sha256: Some("c".repeat(64)),
                capabilities: None,
            },
            notices: vec![
                ProvenanceNotice::configuration("Apply status", "Applied, not verified"),
                ProvenanceNotice::legacy("Loading mode", "Pressure"),
                ProvenanceNotice::inspection("Configuration packet unavailable"),
            ],
        }
    }

    #[test]
    fn closed_mode_renders_placeholder_root_without_editor_controls()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut runtime = Runtime::new(app_state(), view, (1100.0, 800.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let elements = runtime.elements();
        let root = elements
            .iter()
            .find(|element| element.key.as_deref() == Some("recording-context-root"))
            .ok_or("root element")?;
        assert_eq!(root.role, "group");
        assert_eq!(root.label.as_deref(), Some("Recording Context"));
        assert!(
            !elements
                .iter()
                .any(|element| element.key.as_deref() == Some("context-save"))
        );
        Ok(())
    }

    #[test]
    fn editor_view_exposes_stable_keys_roles_labels_and_text_input()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = app_state();
        app.recording_context
            .open_editor(RecordingContext::default());
        assert!(app.recording_context.set_field_state(
            ContextField::Text(TextField::SkinSample),
            ValueState::Supplied
        ));
        assert!(
            app.recording_context
                .set_field_text(ContextField::Text(TextField::SkinSample), "seed")
        );
        let mut runtime = Runtime::new(app, view, (1100.0, 2600.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let elements = runtime.elements();
        let root = elements
            .iter()
            .find(|element| element.key.as_deref() == Some("recording-context-root"))
            .ok_or("root element")?;
        assert_eq!(root.role, "application");
        assert_eq!(root.label.as_deref(), Some("Recording context"));
        let title = elements
            .iter()
            .find(|element| element.key.as_deref() == Some("context-title"))
            .ok_or("title element")?;
        assert_eq!(title.role, "heading");
        assert_eq!(title.label.as_deref(), Some("Recording context"));
        let scroll = elements
            .iter()
            .find(|element| element.key.as_deref() == Some("context-scroll"))
            .ok_or("scroll element")?;
        assert_eq!(scroll.scroll_axes, [false, true]);
        for expected_key in [
            "context-summary",
            "context-intent-group",
            "context-loading-group",
            "context-field-skin_sample",
            "context-field-skin_sample-input",
            "context-save",
            "context-close",
        ] {
            assert!(
                elements
                    .iter()
                    .any(|element| element.key.as_deref() == Some(expected_key)),
                "missing key {expected_key}"
            );
        }
        let input = elements
            .iter()
            .find(|element| element.key.as_deref() == Some("context-field-skin_sample-input"))
            .ok_or("skin sample input")?;
        assert_eq!(input.role, "textbox");
        assert_eq!(input.label.as_deref(), Some("Skin sample"));
        let save_button = elements
            .iter()
            .find(|element| element.key.as_deref() == Some("context-save"))
            .ok_or("save button")?;
        assert_eq!(save_button.role, "button");
        assert_eq!(save_button.label.as_deref(), Some("Save Context"));
        Ok(())
    }

    #[test]
    fn editor_view_activation_updates_draft_and_queues_transactional_save()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = app_state();
        app.recording_context
            .open_editor(RecordingContext::default());
        let mut runtime = Runtime::new(app, view, (1100.0, 3200.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        runtime.try_click("context-intent-1")?;
        runtime.frame(0.0);
        assert_eq!(
            runtime.state.recording_context.draft().intent,
            RecordingIntent::ResearchDeclared
        );
        runtime.try_click("context-field-skin_sample-toggle")?;
        runtime.frame(0.0);
        assert_eq!(
            runtime.state.recording_context.expanded(),
            Some(ContextField::Text(TextField::SkinSample))
        );
        runtime.try_click("context-skin_sample-state-2")?;
        runtime.frame(0.0);
        assert_eq!(
            runtime
                .state
                .recording_context
                .draft()
                .value(ContextField::Text(TextField::SkinSample))
                .map(|value| value.state),
            Some(ValueState::Supplied)
        );
        runtime.try_focus_by_role("textbox", "Skin sample")?;
        runtime.frame(0.0);
        runtime.paste("sample typed");
        runtime.frame(0.0);
        assert_eq!(
            runtime
                .state
                .recording_context
                .draft()
                .value(ContextField::Text(TextField::SkinSample))
                .map(|value| value.text.as_str()),
            Some("sample typed")
        );
        runtime.try_click("context-save")?;
        runtime.frame(0.0);
        let requests = runtime.state.recording_context.pending_save_requests();
        assert_eq!(requests.len(), 1);
        let queued = requests.first().ok_or("queued save")?;
        assert_eq!(
            queued.skin_sample,
            ContextValue::Known("sample typed".into())
        );
        assert_eq!(
            runtime.state.recording_context.baseline(),
            &RecordingContext::default()
        );
        Ok(())
    }

    #[test]
    fn dirty_editor_view_click_close_shows_keep_editing_and_discard()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = app_state();
        app.recording_context
            .open_editor(RecordingContext::default());
        let mut runtime = Runtime::new(app, view, (1100.0, 1000.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        runtime.try_click("context-loading-3")?;
        runtime.frame(0.0);
        assert_eq!(
            runtime.state.recording_context.draft().loading,
            LoadingMode::Pressure
        );
        runtime.try_click("context-close")?;
        runtime.frame(0.0);
        runtime.frame(0.0);
        let elements = runtime.elements();
        assert!(
            elements
                .iter()
                .any(|element| element.key.as_deref() == Some("context-discard-confirmation"))
        );
        assert!(
            elements
                .iter()
                .any(|element| element.key.as_deref() == Some("context-keep-editing"))
        );
        assert!(
            elements
                .iter()
                .any(|element| element.key.as_deref() == Some("context-discard"))
        );
        assert!(
            !elements
                .iter()
                .any(|element| !element.exiting && element.key.as_deref() == Some("context-save"))
        );
        runtime.try_click("context-keep-editing")?;
        runtime.frame(0.0);
        assert_eq!(
            runtime.state.recording_context.close_prompt(),
            ClosePrompt::None
        );
        assert!(
            runtime
                .elements()
                .iter()
                .any(|element| !element.exiting && element.key.as_deref() == Some("context-save"))
        );
        runtime.try_click("context-close")?;
        runtime.frame(0.0);
        runtime.try_click("context-discard")?;
        runtime.frame(0.0);
        assert_eq!(
            runtime.state.recording_context.mode(),
            RecordingContextMode::Closed
        );
        Ok(())
    }

    #[test]
    fn inspector_view_renders_complete_and_legacy_sections_and_copy_actions()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = app_state();
        app.recording_context.open_inspector(provenance_fixture());
        let mut runtime = Runtime::new(app, view, (1100.0, 2200.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let elements = runtime.elements();
        for expected_section in [
            "provenance-section-file",
            "provenance-section-declaration",
            "provenance-section-configuration",
            "provenance-section-validation",
            "provenance-section-legacy-declarations",
            "provenance-section-configuration-provenance",
            "provenance-section-inspection-notes",
        ] {
            assert!(
                elements
                    .iter()
                    .any(|element| element.key.as_deref() == Some(expected_section)),
                "missing section {expected_section}"
            );
        }
        assert!(
            elements
                .iter()
                .any(|element| element.key.as_deref() == Some("provenance-bias-table"))
        );
        assert!(
            elements
                .iter()
                .any(|element| element.key.as_deref() == Some("bias-row-diff_on"))
        );
        runtime.try_click("context-copy-path")?;
        runtime.frame(0.0);
        let path_outbox = runtime.state.recording_context.take_copy_outbox();
        assert_eq!(path_outbox.len(), 1);
        assert_eq!(
            path_outbox.first().map(|item| item.kind),
            Some(CopyKind::Path)
        );
        assert_eq!(
            path_outbox.first().map(|item| item.text.as_str()),
            Some("/records/run-試料.mcap")
        );
        runtime.try_click("context-copy")?;
        runtime.frame(0.0);
        let evidence_outbox = runtime.state.recording_context.take_copy_outbox();
        assert_eq!(evidence_outbox.len(), 1);
        let copied = evidence_outbox.first().ok_or("copied provenance")?;
        assert_eq!(copied.kind, CopyKind::Provenance);
        assert!(copied.text.contains("ON threshold (diff_on): Requested 77"));
        assert!(copied.text.contains("Legacy declarations"));
        assert!(copied.text.contains("recorded sample"));
        assert!(!copied.text.contains("ApplicationShadow"));
        Ok(())
    }

    #[test]
    fn frozen_editor_view_renders_admitted_evidence_without_save()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = app_state();
        app.recording_context
            .open_editor(RecordingContext::default());
        app.recording_context
            .sync_snapshot(RecordingContextSnapshot {
                context: RecordingContext::default(),
                locked: true,
                recorded_context: Some(RecordingContext {
                    skin_sample: ContextValue::Known("frozen sample".into()),
                    ..Default::default()
                }),
                recorded_context_path: Some("/records/recording.mcap".into()),
            });
        let mut runtime = Runtime::new(app, view, (1100.0, 1400.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let elements = runtime.elements();
        assert!(
            elements
                .iter()
                .any(|element| element.key.as_deref() == Some("provenance-section-file"))
        );
        assert!(
            elements
                .iter()
                .any(|element| element.key.as_deref() == Some("provenance-section-declaration"))
        );
        assert!(
            !elements
                .iter()
                .any(|element| element.key.as_deref() == Some("context-save"))
        );
        assert!(
            elements
                .iter()
                .any(|element| element.key.as_deref() == Some("context-copy"))
        );
        let message = elements
            .iter()
            .find(|element| element.key.as_deref() == Some("context-message"))
            .ok_or("context message")?;
        assert_eq!(
            message.label.as_deref(),
            Some(
                "Recording context is frozen. Stop recording to edit. Unsaved edits are retained."
            )
        );
        Ok(())
    }

    #[test]
    fn inspector_scan_loading_and_cancelled_states_are_visible_without_stale_completion()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = app_state();
        let ticket = app
            .recording_context
            .open_inspector_for_path(PathBuf::from("cancelled.mcap"));
        assert_eq!(ticket.generation(), 1);
        let mut runtime = Runtime::new(app, view, (1100.0, 800.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        assert!(
            runtime
                .elements()
                .iter()
                .any(|element| element.key.as_deref() == Some("provenance-status"))
        );
        runtime.state.recording_context.cancel_provenance_scan();
        runtime.invalidate();
        runtime.frame(0.0);
        let cancelled_elements = runtime.elements();
        assert!(
            cancelled_elements
                .iter()
                .any(|element| element.key.as_deref() == Some("provenance-cancelled"))
        );
        assert!(
            !cancelled_elements
                .iter()
                .any(|element| element.key.as_deref() == Some("context-copy"))
        );
        let stale = runtime
            .state
            .recording_context
            .finish_provenance_scan(ticket.generation(), Ok(provenance_fixture()));
        assert_eq!(stale, ProvenanceScanOutcome::Cancelled);
        runtime.invalidate();
        runtime.frame(0.0);
        assert!(
            runtime
                .elements()
                .iter()
                .any(|element| element.key.as_deref() == Some("provenance-cancelled"))
        );
        Ok(())
    }
}
