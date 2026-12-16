use crate::display_capabilities::DisplayCapabilities;
use crate::process_supervisor::{SnapshotSubscription, Supervisor};
use crate::ui_design::{
    BODY_LINE_HEIGHT_REM, BODY_TEXT_REM, CAPTION_LINE_HEIGHT_REM, CAPTION_TEXT_REM,
    CONTROL_MIN_HEIGHT_REM, MIN_HEIGHT, MIN_WIDTH, PRIMARY_CONTROL_MIN_HEIGHT_REM, Palette,
    SECTION_LINE_HEIGHT_REM, SECTION_TEXT_REM, TITLE_LINE_HEIGHT_REM, TITLE_TEXT_REM,
};
use gpui::{
    App, ClickEvent, ClipboardItem, Context, Div, Entity, FocusHandle, Focusable, FontWeight,
    IntoElement, Render, ScrollHandle, SharedString, Stateful, Subscription, Task, Window,
    WindowBounds, WindowHandle, WindowOptions, div, prelude::*, px, rems, rgb, size,
};
use native_stream_types::recording_context::{ContextUnit, RecordingContext, RecordingIntent};

use crate::context_text_input::ContextTextInput;

mod recording_context_model;

#[cfg(test)]
pub use recording_context_model::NoticeCategory;
use recording_context_model::{
    Anchor, BiasEvidence, CALIBRATION_CHOICES, ChoiceAction, ChoiceGroup, ContextDraft,
    EDITOR_BLOCKS, EditorBlock, EvidenceRow, EvidenceSection, Field, FieldIssue, INTENT_CHOICES,
    LOADING_CHOICES, SectionId, ValueState, admitted_sections, anchor_index, bias_cell,
    calibration_label, completeness, draft_value_display, evidence_text, inspection_sections,
    intent_label, loading_label, unit_label,
};
pub use recording_context_model::{
    CompletionEvidence, ProvenanceNotice, RecordingProvenance, ValidationEvidence,
};

const CONTEXT_WINDOW_WIDTH_FRACTION: f32 = 0.68;
const CONTEXT_WINDOW_HEIGHT_FRACTION: f32 = 0.82;

fn content_minimum_size() -> (f32, f32) {
    (MIN_WIDTH, MIN_HEIGHT)
}

fn context_window_size_for_display(display: DisplayCapabilities) -> (f32, f32) {
    let (minimum_width, minimum_height) = content_minimum_size();
    let visible_width = display.visible_width as f32;
    let visible_height = display.visible_height as f32;
    let width = (visible_width * CONTEXT_WINDOW_WIDTH_FRACTION)
        .max(minimum_width)
        .min(visible_width.max(minimum_width))
        .round();
    let height = (visible_height * CONTEXT_WINDOW_HEIGHT_FRACTION)
        .max(minimum_height)
        .min(visible_height.max(minimum_height))
        .round();
    (width, height)
}

fn scroll_to_anchor(scroll: &ScrollHandle, anchor: Anchor) {
    if let Some(index) = anchor_index(anchor) {
        scroll.scroll_to_item(index);
    }
}

fn scroll_to_anchor_bottom(scroll: &ScrollHandle, anchor: Anchor) {
    let Some(index) = anchor_index(anchor) else {
        return;
    };
    let Some(bounds) = scroll.bounds_for_item(index) else {
        scroll.scroll_to_item(index);
        return;
    };
    let viewport = scroll.bounds();
    if bounds.size.height <= viewport.size.height {
        scroll.scroll_to_item(index);
        return;
    }
    let offset = scroll.offset();
    let target = viewport.bottom() - bounds.bottom();
    scroll.set_offset(gpui::point(
        offset.x,
        target.max(-scroll.max_offset().y).min(px(0.)),
    ));
}

struct StateFocus {
    unknown: FocusHandle,
    not_applicable: FocusHandle,
    supplied: FocusHandle,
}

impl StateFocus {
    fn handle(&self, state: ValueState) -> FocusHandle {
        match state {
            ValueState::Unknown => self.unknown.clone(),
            ValueState::NotApplicable => self.not_applicable.clone(),
            ValueState::Supplied => self.supplied.clone(),
        }
    }

    fn any_focused(&self, window: &Window) -> bool {
        self.unknown.is_focused(window)
            || self.not_applicable.is_focused(window)
            || self.supplied.is_focused(window)
    }
}

struct FieldInputs {
    skin_sample: FieldInput,
    drift_rate: FieldInput,
    contact_force: FieldInput,
    contact_timing: FieldInput,
    calibration_reference: FieldInput,
    reference_channel: FieldInput,
    rig_identity: FieldInput,
    profile_identity: FieldInput,
    profile_sha256: FieldInput,
}

impl FieldInputs {
    fn get(&self, field: Field) -> &FieldInput {
        match field {
            Field::Skin => &self.skin_sample,
            Field::Drift => &self.drift_rate,
            Field::Force => &self.contact_force,
            Field::Timing => &self.contact_timing,
            Field::Calibration => &self.calibration_reference,
            Field::Reference => &self.reference_channel,
            Field::Rig => &self.rig_identity,
            Field::Profile => &self.profile_identity,
            Field::Hash => &self.profile_sha256,
        }
    }
}

struct ChoiceFocus {
    intent: [FocusHandle; 2],
    loading: [FocusHandle; 6],
    calibration: [FocusHandle; 4],
}

struct FieldInput {
    input: Entity<ContextTextInput>,
    state_focus: StateFocus,
    unit_focus: Vec<FocusHandle>,
    toggle_focus: FocusHandle,
}

enum WindowMode {
    Editor(Box<Supervisor>),
    Inspector(Box<RecordingProvenance>),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ClosePrompt {
    #[default]
    None,
    ConfirmDiscard,
}

pub struct RecordingContextWindow {
    mode: WindowMode,
    baseline: RecordingContext,
    draft: ContextDraft,
    fields: FieldInputs,
    issues: Vec<FieldIssue>,
    message: String,
    focus: FocusHandle,
    choice_focus: ChoiceFocus,
    save_focus: FocusHandle,
    copy_path_focus: FocusHandle,
    copy_focus: FocusHandle,
    close_focus: FocusHandle,
    keep_editing_focus: FocusHandle,
    discard_focus: FocusHandle,
    expanded: Option<Field>,
    scroll: ScrollHandle,
    close_prompt: ClosePrompt,
    _subscription: Option<SnapshotSubscription>,
    _task: Option<gpui::Task<()>>,
    _observers: Vec<Subscription>,
}

impl RecordingContextWindow {
    pub fn new(supervisor: Supervisor, window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let snapshot = supervisor.snapshot_shared();
        let context = snapshot.recording_context.clone();
        let initial_locked = snapshot.recording_context_locked;
        let subscription = supervisor.subscribe();
        let update_supervisor = supervisor.clone();
        let update_subscription = subscription.clone();
        let mut view = Self::construct(
            WindowMode::Editor(Box::new(supervisor)),
            context,
            window,
            cx,
        );
        let task = cx.spawn_in(window, async move |this, cx| {
            let mut locked = initial_locked;
            while update_subscription.changed().await {
                let snapshot = update_supervisor.snapshot_shared();
                let next_locked = snapshot.recording_context_locked;
                let lock_changed = next_locked != locked;
                locked = next_locked;
                if this
                    .update_in(cx, |view, window, cx| {
                        view.apply_locked(next_locked, cx);
                        view.sync_edit_state(window, cx);
                        if lock_changed {
                            cx.defer_in(window, |view, window, cx| {
                                window.focus(&view.focus, cx);
                            });
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
                if crate::runtime_probe::enabled() {
                    crate::runtime_probe::notify();
                }
            }
        });
        view._subscription = Some(subscription);
        view._task = Some(task);
        view
    }

    pub fn from_inspection(
        provenance: RecordingProvenance,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        Self::construct(
            WindowMode::Inspector(Box::new(provenance)),
            RecordingContext::default(),
            window,
            cx,
        )
    }

    fn build_field_input(
        field: Field,
        initial_text: String,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
        scroll: &ScrollHandle,
        observers: &mut Vec<Subscription>,
    ) -> FieldInput {
        let input = cx.new(|cx| ContextTextInput::new(field.label(), initial_text, cx));
        let state_focus = StateFocus {
            unknown: cx.focus_handle().tab_index(0).tab_stop(true),
            not_applicable: cx.focus_handle().tab_index(0).tab_stop(true),
            supplied: cx.focus_handle().tab_index(0).tab_stop(true),
        };
        let unit_focus = field
            .units()
            .iter()
            .map(|_| cx.focus_handle().tab_index(0).tab_stop(true))
            .collect::<Vec<_>>();
        let toggle_focus = cx.focus_handle().tab_index(0).tab_stop(true);
        for handle in [
            state_focus.unknown.clone(),
            state_focus.not_applicable.clone(),
            state_focus.supplied.clone(),
            toggle_focus.clone(),
        ] {
            let scroll = scroll.clone();
            observers.push(cx.on_focus(&handle, window, move |_, _, cx| {
                scroll_to_anchor(&scroll, Anchor::Field(field));
                cx.notify();
            }));
        }
        let input_focus = input.focus_handle(cx);
        for handle in unit_focus.iter().cloned().chain([input_focus]) {
            let scroll = scroll.clone();
            observers.push(cx.on_focus(&handle, window, move |_, _, cx| {
                scroll_to_anchor_bottom(&scroll, Anchor::Field(field));
                cx.notify();
            }));
        }
        observers.push(cx.observe_in(&input, window, move |this, _, window, cx| {
            this.sync_edit_state(window, cx);
            cx.notify();
        }));
        FieldInput {
            input,
            state_focus,
            unit_focus,
            toggle_focus,
        }
    }

    fn construct(
        mode: WindowMode,
        context: RecordingContext,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        window.set_rem_size(crate::ui_design::rem_size_for_width(f32::from(
            window.viewport_size().width,
        )));
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let draft = ContextDraft::new(&context);
        let scroll = ScrollHandle::new();
        let mut observers = vec![
            cx.observe_window_appearance(window, |_, _, cx| cx.notify()),
            cx.observe_window_bounds(window, |this, window, cx| {
                window.set_rem_size(crate::ui_design::rem_size_for_width(f32::from(
                    window.viewport_size().width,
                )));
                this.reveal_focused_field(window, cx);
                cx.notify();
            }),
        ];
        let fields = FieldInputs {
            skin_sample: Self::build_field_input(
                Field::Skin,
                draft.value(Field::Skin).text.clone(),
                window,
                cx,
                &scroll,
                &mut observers,
            ),
            drift_rate: Self::build_field_input(
                Field::Drift,
                draft.value(Field::Drift).text.clone(),
                window,
                cx,
                &scroll,
                &mut observers,
            ),
            contact_force: Self::build_field_input(
                Field::Force,
                draft.value(Field::Force).text.clone(),
                window,
                cx,
                &scroll,
                &mut observers,
            ),
            contact_timing: Self::build_field_input(
                Field::Timing,
                draft.value(Field::Timing).text.clone(),
                window,
                cx,
                &scroll,
                &mut observers,
            ),
            calibration_reference: Self::build_field_input(
                Field::Calibration,
                draft.value(Field::Calibration).text.clone(),
                window,
                cx,
                &scroll,
                &mut observers,
            ),
            reference_channel: Self::build_field_input(
                Field::Reference,
                draft.value(Field::Reference).text.clone(),
                window,
                cx,
                &scroll,
                &mut observers,
            ),
            rig_identity: Self::build_field_input(
                Field::Rig,
                draft.value(Field::Rig).text.clone(),
                window,
                cx,
                &scroll,
                &mut observers,
            ),
            profile_identity: Self::build_field_input(
                Field::Profile,
                draft.value(Field::Profile).text.clone(),
                window,
                cx,
                &scroll,
                &mut observers,
            ),
            profile_sha256: Self::build_field_input(
                Field::Hash,
                draft.value(Field::Hash).text.clone(),
                window,
                cx,
                &scroll,
                &mut observers,
            ),
        };
        let choice_focus = ChoiceFocus {
            intent: std::array::from_fn(|_| cx.focus_handle().tab_index(0).tab_stop(true)),
            loading: std::array::from_fn(|_| cx.focus_handle().tab_index(0).tab_stop(true)),
            calibration: std::array::from_fn(|_| cx.focus_handle().tab_index(0).tab_stop(true)),
        };
        let save_focus = cx.focus_handle().tab_index(0).tab_stop(true);
        let copy_path_focus = cx.focus_handle().tab_index(0).tab_stop(true);
        let copy_focus = cx.focus_handle().tab_index(0).tab_stop(true);
        let close_focus = cx.focus_handle().tab_index(0).tab_stop(true);
        let keep_editing_focus = cx.focus_handle().tab_index(0).tab_stop(true);
        let discard_focus = cx.focus_handle().tab_index(0).tab_stop(true);
        for handle in &choice_focus.intent {
            let scroll = scroll.clone();
            observers.push(cx.on_focus(handle, window, move |_, _, cx| {
                scroll_to_anchor(&scroll, Anchor::Intent);
                cx.notify();
            }));
        }
        for handle in &choice_focus.loading {
            let scroll = scroll.clone();
            observers.push(cx.on_focus(handle, window, move |_, _, cx| {
                scroll_to_anchor(&scroll, Anchor::Loading);
                cx.notify();
            }));
        }
        for handle in &choice_focus.calibration {
            let scroll = scroll.clone();
            observers.push(cx.on_focus(handle, window, move |_, _, cx| {
                scroll_to_anchor(&scroll, Anchor::Calibration);
                cx.notify();
            }));
        }
        let weak = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |this, cx| {
                if !this.draft_differs(cx) {
                    return true;
                }
                this.close_prompt = ClosePrompt::ConfirmDiscard;
                this.message =
                    "Discard unsaved edits and close this window? Saved context is unchanged."
                        .into();
                window.focus(&this.keep_editing_focus, cx);
                cx.notify();
                false
            })
            .unwrap_or(true)
        });
        Self {
            mode,
            baseline: context,
            draft,
            fields,
            issues: Vec::new(),
            message: String::new(),
            focus,
            choice_focus,
            save_focus,
            copy_path_focus,
            copy_focus,
            close_focus,
            keep_editing_focus,
            discard_focus,
            expanded: None,
            scroll,
            close_prompt: ClosePrompt::None,
            _subscription: None,
            _task: None,
            _observers: observers,
        }
    }

    fn locked(&self) -> bool {
        match &self.mode {
            WindowMode::Editor(supervisor) => supervisor.snapshot_shared().recording_context_locked,
            WindowMode::Inspector(_) => true,
        }
    }

    fn editing(&self) -> bool {
        matches!(self.mode, WindowMode::Editor(_))
    }

    fn draft_differs(&self, cx: &App) -> bool {
        self.editing()
            && !self
                .collect_draft(cx)
                .context()
                .is_ok_and(|context| context == self.baseline)
    }

    fn request_close(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.close_prompt == ClosePrompt::ConfirmDiscard {
            self.close_prompt = ClosePrompt::None;
            self.message.clear();
            window.focus(&self.close_focus, cx);
            cx.notify();
            return;
        }
        if self.draft_differs(cx) {
            self.close_prompt = ClosePrompt::ConfirmDiscard;
            self.message =
                "Discard unsaved edits and close this window? Saved context is unchanged.".into();
            window.focus(&self.keep_editing_focus, cx);
            cx.notify();
            return;
        }
        window.remove_window();
    }

    fn keep_editing(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.close_prompt = ClosePrompt::None;
        self.message.clear();
        window.focus(&self.close_focus, cx);
        cx.notify();
    }

    fn apply_locked(&mut self, locked: bool, cx: &mut Context<'_, Self>) {
        for field in Field::ALL {
            self.fields.get(field).input.update(cx, |input, cx| {
                input.set_read_only(locked, cx);
            });
        }
    }

    fn sync_edit_state(&mut self, window: &mut Window, cx: &App) {
        let dirty = self.draft_differs(cx);
        window.set_window_edited(dirty);
        if !dirty {
            self.close_prompt = ClosePrompt::None;
        }
    }

    fn reveal_focused_field(&self, window: &Window, cx: &App) {
        for field in Field::ALL {
            let input = self.fields.get(field);
            if input.input.focus_handle(cx).is_focused(window)
                || input
                    .unit_focus
                    .iter()
                    .any(|focus| focus.is_focused(window))
            {
                scroll_to_anchor_bottom(&self.scroll, Anchor::Field(field));
                return;
            }
            if input.toggle_focus.is_focused(window) || input.state_focus.any_focused(window) {
                scroll_to_anchor(&self.scroll, Anchor::Field(field));
                return;
            }
        }
        for focus in &self.choice_focus.intent {
            if focus.is_focused(window) {
                scroll_to_anchor(&self.scroll, Anchor::Intent);
                return;
            }
        }
        for focus in &self.choice_focus.loading {
            if focus.is_focused(window) {
                scroll_to_anchor(&self.scroll, Anchor::Loading);
                return;
            }
        }
        for focus in &self.choice_focus.calibration {
            if focus.is_focused(window) {
                scroll_to_anchor(&self.scroll, Anchor::Calibration);
                return;
            }
        }
    }

    fn collect_draft(&self, cx: &App) -> ContextDraft {
        let mut draft = self.draft.clone();
        for field in Field::ALL {
            draft.value_mut(field).text = self.fields.get(field).input.read(cx).text().to_string();
        }
        draft
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.close_prompt = ClosePrompt::None;
        let WindowMode::Editor(supervisor) = &self.mode else {
            return;
        };
        let snapshot = supervisor.snapshot_shared();
        if snapshot.recording_context_locked {
            self.message =
                "Context is frozen for this recording. Stop recording before saving edits.".into();
            cx.notify();
            return;
        }
        if snapshot.recording_context != self.baseline {
            self.message = "Saved context changed in another window. Close and reopen this editor before saving.".into();
            cx.notify();
            return;
        }
        if let Some(field) = Field::ALL.into_iter().find(|field| {
            self.draft.value(*field).state == ValueState::Supplied
                && self.fields.get(*field).input.read(cx).is_composing()
        }) {
            self.message = "Finish composing the current text, then choose Save Context.".into();
            window.focus(&self.fields.get(field).input.focus_handle(cx), cx);
            cx.notify();
            return;
        }
        match self.collect_draft(cx).context() {
            Ok(context) => match supervisor.update_recording_context(context.clone()) {
                Ok(()) => {
                    self.baseline = context;
                    self.issues.clear();
                    self.message = "Context saved for the next recording.".into();
                }
                Err(error) => {
                    self.message = format!(
                        "Context was not saved: {error}. Stop recording, then try Save Context again."
                    )
                }
            },
            Err(issues) => {
                self.message = "Context was not saved. Correct the marked fields.".into();
                self.issues = issues;
                for field in Field::ALL {
                    let error = self
                        .issues
                        .iter()
                        .find(|issue| issue.field == field)
                        .map(|issue| issue.message.clone());
                    self.fields
                        .get(field)
                        .input
                        .update(cx, |input, cx| input.set_error(error, cx));
                }
                if let Some(issue) = self.issues.first() {
                    let field = issue.field;
                    self.expanded = Some(field);
                    scroll_to_anchor(&self.scroll, Anchor::Field(field));
                    let handle = if self.draft.value(field).state == ValueState::Supplied {
                        self.fields.get(field).input.focus_handle(cx)
                    } else {
                        self.fields
                            .get(field)
                            .state_focus
                            .handle(ValueState::Supplied)
                    };
                    window.focus(&handle, cx);
                }
            }
        }
        self.sync_edit_state(window, cx);
        cx.notify();
    }

    fn toggle_field(&mut self, field: Field, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.locked() {
            return;
        }
        if self.expanded == Some(field) {
            self.expanded = None;
            window.focus(&self.fields.get(field).toggle_focus, cx);
        } else {
            self.expanded = Some(field);
            self.issues.retain(|issue| issue.field != field);
            let handle = if self.draft.value(field).state == ValueState::Supplied {
                self.fields.get(field).input.focus_handle(cx)
            } else {
                self.fields
                    .get(field)
                    .state_focus
                    .handle(ValueState::Unknown)
            };
            window.focus(&handle, cx);
        }
        cx.notify();
    }

    fn set_state(
        &mut self,
        field: Field,
        state: ValueState,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.locked() {
            return;
        }
        self.expanded = Some(field);
        self.draft.value_mut(field).state = state;
        self.issues.retain(|issue| issue.field != field);
        self.fields
            .get(field)
            .input
            .update(cx, |input, cx| input.set_error(None, cx));
        if state == ValueState::Supplied {
            window.focus(&self.fields.get(field).input.focus_handle(cx), cx);
        }
        self.sync_edit_state(window, cx);
        cx.notify();
    }

    fn field_row(
        &self,
        field: Field,
        palette: Palette,
        cx: &Context<'_, Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let value = self.draft.value(field);
        let inputs = self.fields.get(field);
        let expanded = self.expanded == Some(field);
        let (summary, reason) = draft_value_display(field, value);
        let state_line = match (&reason, value.state) {
            (Some(reason), ValueState::Supplied) => {
                format!("{}: {summary}. {reason}", value.state.label())
            }
            (Some(reason), _) => format!("{}. {reason}", value.state.label()),
            (None, _) => format!("{}: {summary}", value.state.label()),
        };
        let mut card = div()
            .id(format!("context-field-{}", field.key()))
            .debug_selector(move || format!("context-field-{}", field.key()))
            .role(gpui::Role::Group)
            .aria_label(format!("{}. {}", field.label(), state_line))
            .aria_description(field.help())
            .w_full()
            .flex_none()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .bg(rgb(palette.surface))
            .border(rems(0.0625))
            .border_color(rgb(palette.border))
            .rounded_lg()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_wrap()
                    .items_start()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(label(field.label(), palette))
                            .child(caption(state_line, palette)),
                    )
                    .child(bind_activation(
                        compact_button(
                            format!("context-field-{}-toggle", field.key()),
                            if expanded { "Done" } else { "Change" },
                            palette,
                        )
                        .track_focus(&inputs.toggle_focus)
                        .aria_expanded(expanded)
                        .aria_label(if expanded {
                            format!("Close {} controls", field.label())
                        } else {
                            format!("Change {}", field.label())
                        })
                        .aria_description(field.help()),
                        cx.listener(move |this, _, window, cx| {
                            this.toggle_field(field, window, cx)
                        }),
                    )),
            );
        if expanded {
            card = card.child(caption(field.help(), palette));
            card = card.child(
                div().flex().flex_wrap().gap_2().children(
                    ValueState::ALL
                        .into_iter()
                        .enumerate()
                        .map(|(state_index, state)| {
                            let focus = inputs.state_focus.handle(state);
                            bind_activation(
                                choice(
                                    format!("context-{}-state-{state_index}", field.key()),
                                    state.label(),
                                    value.state == state,
                                    &focus,
                                    palette,
                                )
                                .aria_label(format!("{}: {}", field.label(), state.label()))
                                .aria_description(field.help()),
                                cx.listener(move |this, _, window, cx| {
                                    this.set_state(field, state, window, cx)
                                }),
                            )
                        }),
                ),
            );
        }
        if expanded && value.state == ValueState::Supplied {
            card = card.child(inputs.input.clone());
            if !field.units().is_empty() {
                card = card.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            div()
                                .py_2()
                                .child(if value.unit == ContextUnit::Unspecified {
                                    "Choose a unit:"
                                } else {
                                    "Unit:"
                                }),
                        )
                        .children(field.units().iter().copied().enumerate().map(
                            |(unit_index, unit)| {
                                bind_activation(
                                    choice(
                                        format!("context-{}-unit-{unit_index}", field.key()),
                                        unit_label(unit),
                                        value.unit == unit,
                                        &inputs.unit_focus[unit_index],
                                        palette,
                                    )
                                    .aria_label(format!(
                                        "{} unit: {}",
                                        field.label(),
                                        unit_label(unit)
                                    ))
                                    .aria_description(format!(
                                        "Selects {} as the unit for {}.",
                                        unit_label(unit),
                                        field.label()
                                    )),
                                    cx.listener(move |this, _, window, cx| {
                                        if !this.locked() {
                                            this.draft.value_mut(field).unit = unit;
                                            this.sync_edit_state(window, cx);
                                            cx.notify();
                                        }
                                    }),
                                )
                            },
                        )),
                );
            }
        }
        for issue in self.issues.iter().filter(|issue| issue.field == field) {
            card = card.child(
                div()
                    .id(format!("context-field-{}-error", field.key()))
                    .debug_selector(move || format!("context-field-{}-error", field.key()))
                    .role(gpui::Role::Alert)
                    .aria_label(format!("{}: {}", field.label(), issue.message))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(palette.danger))
                    .whitespace_normal()
                    .child(issue.message.clone()),
            );
        }
        card
    }

    fn editor_summary(&self, palette: Palette, cx: &Context<'_, Self>) -> Stateful<Div> {
        let draft = self.collect_draft(cx);
        let (declaration, detail) = match draft.context() {
            Ok(context) => {
                let missing = context.missing_research_fields();
                let declaration = if context.intent == RecordingIntent::ResearchDeclared {
                    if missing.is_empty() {
                        "All context fields are accounted for.".to_string()
                    } else {
                        format!("{} context values are still unknown.", missing.len())
                    }
                } else {
                    "Bench capture. Unknown values are allowed.".to_string()
                };
                (declaration, completeness(&context))
            }
            Err(issues) => (
                format!(
                    "{} marked field{} need{} correction before saving.",
                    issues.len(),
                    if issues.len() == 1 { "" } else { "s" },
                    if issues.len() == 1 { "s" } else { "" }
                ),
                "Correct the marked fields. Unknown and Not applicable remain valid choices."
                    .to_string(),
            ),
        };
        let items = [
            ("Recording intent", intent_label(draft.intent)),
            ("Operator declaration", declaration.as_str()),
            ("Calibration", calibration_label(draft.calibration)),
        ];
        let aria = items
            .iter()
            .map(|(label, value)| format!("{label}: {value}"))
            .chain(std::iter::once(detail.clone()))
            .collect::<Vec<_>>()
            .join(". ");
        div()
            .id("context-summary")
            .debug_selector(|| "context-summary".into())
            .role(gpui::Role::Group)
            .aria_label(aria)
            .flex_none()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .bg(rgb(palette.inset))
            .border(rems(0.0625))
            .border_color(rgb(palette.accent))
            .rounded_lg()
            .child(caption(
                "Values are saved as declared: known, unknown or not applicable.",
                palette,
            ))
            .child(
                div().flex().flex_wrap().gap_3().children(
                    items
                        .into_iter()
                        .map(|(label, value)| summary_item(label, value.to_string(), palette)),
                ),
            )
            .child(caption(detail, palette))
    }

    fn choice_card(
        &self,
        id: &'static str,
        title: &'static str,
        help: &'static str,
        options: Vec<(String, &'static str, bool, FocusHandle, ChoiceAction)>,
        palette: Palette,
        cx: &Context<'_, Self>,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .debug_selector(move || id.to_string())
            .role(gpui::Role::Group)
            .aria_label(title)
            .aria_description(help)
            .w_full()
            .min_w_0()
            .flex_none()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .bg(rgb(palette.surface))
            .border(rems(0.0625))
            .border_color(rgb(palette.border))
            .rounded_lg()
            .child(label(title, palette))
            .child(caption(help, palette))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .children(
                        options
                            .into_iter()
                            .map(|(id, text, selected, focus, action)| {
                                bind_activation(
                                    choice(id, text, selected, &focus, palette)
                                        .aria_label(format!("{title}: {text}"))
                                        .aria_description(help),
                                    cx.listener(move |this, _, window, cx| {
                                        if this.locked() {
                                            return;
                                        }
                                        match action {
                                            ChoiceAction::Intent(value) => {
                                                this.draft.intent = value
                                            }
                                            ChoiceAction::Loading(value) => {
                                                this.draft.loading = value
                                            }
                                            ChoiceAction::Calibration(value) => {
                                                this.draft.calibration = value
                                            }
                                        }
                                        this.sync_edit_state(window, cx);
                                        cx.notify();
                                    }),
                                )
                            }),
                    ),
            )
    }

    fn editor_rows(&self, palette: Palette, cx: &Context<'_, Self>) -> Vec<gpui::AnyElement> {
        EDITOR_BLOCKS
            .into_iter()
            .map(|block| match block {
                EditorBlock::Summary => self.editor_summary(palette, cx).into_any_element(),
                EditorBlock::Heading(text) => heading(text, palette).into_any_element(),
                EditorBlock::Choice(ChoiceGroup::Intent) => self
                    .choice_card(
                        "context-intent-group",
                        "Recording intent",
                        "Research intent is an operator declaration. It does not qualify the trial.",
                        INTENT_CHOICES
                            .into_iter()
                            .enumerate()
                            .map(|(index, value)| {
                                (
                                    format!("context-intent-{index}"),
                                    intent_label(value),
                                    self.draft.intent == value,
                                    self.choice_focus.intent[index].clone(),
                                    ChoiceAction::Intent(value),
                                )
                            })
                            .collect(),
                        palette,
                        cx,
                    )
                    .into_any_element(),
                EditorBlock::Choice(ChoiceGroup::Loading) => self
                    .choice_card(
                        "context-loading-group",
                        "Loading mode",
                        "Declare how the sample is loaded, or mark it Unknown or Not applicable.",
                        LOADING_CHOICES
                            .into_iter()
                            .enumerate()
                            .map(|(index, value)| {
                                (
                                    format!("context-loading-{index}"),
                                    loading_label(value),
                                    self.draft.loading == value,
                                    self.choice_focus.loading[index].clone(),
                                    ChoiceAction::Loading(value),
                                )
                            })
                            .collect(),
                        palette,
                        cx,
                    )
                    .into_any_element(),
                EditorBlock::Choice(ChoiceGroup::Calibration) => self
                    .choice_card(
                        "context-calibration-group",
                        "Calibration status",
                        "Operator-declared calibration requires a calibration reference below.",
                        CALIBRATION_CHOICES
                            .into_iter()
                            .enumerate()
                            .map(|(index, value)| {
                                (
                                    format!("context-calibration-{index}"),
                                    calibration_label(value),
                                    self.draft.calibration == value,
                                    self.choice_focus.calibration[index].clone(),
                                    ChoiceAction::Calibration(value),
                                )
                            })
                            .collect(),
                        palette,
                        cx,
                    )
                    .into_any_element(),
                EditorBlock::Field(field) => {
                    self.field_row(field, palette, cx).into_any_element()
                }
                EditorBlock::Note => caption(
                    "Biases and threshold registers are fixed when recording starts. Inspect a saved MCAP for requested, applied and readback evidence.",
                    palette,
                )
                .into_any_element(),
            })
            .collect()
    }

    fn evidence_sections(&self, bounded: bool) -> Vec<EvidenceSection> {
        match &self.mode {
            WindowMode::Inspector(provenance) => inspection_sections(provenance, bounded),
            WindowMode::Editor(supervisor) => {
                let snapshot = supervisor.snapshot_shared();
                admitted_sections(
                    snapshot.recorded_context_path.as_deref(),
                    snapshot.recorded_context.as_ref(),
                )
            }
        }
    }

    #[cfg(test)]
    fn inspector_rows(&self) -> Vec<(String, String)> {
        self.evidence_sections(true)
            .into_iter()
            .flat_map(|section| {
                section
                    .rows
                    .into_iter()
                    .map(|row| (row.label, row.value))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    fn recording_path(&self) -> Option<String> {
        match &self.mode {
            WindowMode::Inspector(provenance) => Some(provenance.path.display().to_string()),
            WindowMode::Editor(supervisor) => {
                supervisor.snapshot_shared().recorded_context_path.clone()
            }
        }
    }

    fn copy_text(&self) -> String {
        evidence_text(&self.evidence_sections(false))
    }

    fn inspector_elements(
        &self,
        palette: Palette,
        _cx: &Context<'_, Self>,
    ) -> Vec<gpui::AnyElement> {
        self.evidence_sections(true)
            .into_iter()
            .enumerate()
            .map(|(index, section)| {
                let selector = format!("provenance-section-{}", section.id.key());
                let summary = section.summary.clone();
                let is_file = section.id == SectionId::File;
                let mut card = div()
                    .id(("evidence-section", index))
                    .debug_selector({
                        let selector = selector.clone();
                        move || selector.clone()
                    })
                    .role(gpui::Role::Group)
                    .aria_label(format!("{} section", section.title))
                    .w_full()
                    .flex_none()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .bg(rgb(if is_file {
                        palette.inset
                    } else {
                        palette.surface
                    }))
                    .border(rems(0.0625))
                    .border_color(rgb(if is_file {
                        palette.accent
                    } else {
                        palette.border
                    }))
                    .rounded_lg()
                    .child(card_heading(section.title, palette));
                if let Some(summary) = summary {
                    card = card.child(caption(summary, palette));
                }
                for (row_index, row) in section.rows.into_iter().enumerate() {
                    card = card.child(evidence_row_element(
                        row,
                        palette,
                        section.id.key(),
                        row_index,
                    ));
                }
                if let Some(bias) = section.bias {
                    card = card.child(bias_table_element(bias, palette));
                }
                card.into_any_element()
            })
            .collect()
    }
}

impl Render for RecordingContextWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let palette = Palette::for_appearance(window.appearance());
        let editing = self.editing();
        let locked = self.locked();
        let dirty = self.draft_differs(cx);
        let message = if self.close_prompt == ClosePrompt::ConfirmDiscard {
            self.message.clone()
        } else if editing && locked {
            "Recording context is frozen. Stop recording to edit. Unsaved edits are retained."
                .to_string()
        } else if dirty
            && (self.message.is_empty() || self.message == "Context saved for the next recording.")
        {
            "Unsaved edits. Save Context to use them for the next recording.".to_string()
        } else {
            self.message.clone()
        };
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
        let content = if editing && !locked {
            self.editor_rows(palette, cx)
        } else {
            self.inspector_elements(palette, cx)
        };
        let scroll_label = if editing && !locked {
            "Recording context sections"
        } else {
            "Recording evidence sections"
        };
        let path_available = self.recording_path().is_some();
        div()
            .id("recording-context-window")
            .debug_selector(|| "recording-context-window".into())
            .role(gpui::Role::Application)
            .aria_label(title)
            .track_focus(&self.focus)
            .size_full()
            .min_w_0()
            .flex()
            .flex_col()
            .bg(rgb(palette.background))
            .text_color(rgb(palette.text))
            .font_family(".SystemUIFont")
            .text_size(rems(BODY_TEXT_REM))
            .line_height(rems(BODY_LINE_HEIGHT_REM))
            .child(
                div()
                    .flex_none()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .id("context-title")
                            .debug_selector(|| "context-title".into())
                            .role(gpui::Role::Heading)
                            .aria_level(1)
                            .aria_label(title)
                            .text_size(rems(TITLE_TEXT_REM))
                            .line_height(rems(TITLE_LINE_HEIGHT_REM))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(caption(scope, palette))
                    .child(caption(hint, palette)),
            )
            .child(
                div()
                    .id("context-scroll")
                    .debug_selector(|| "context-scroll".into())
                    .role(gpui::Role::ScrollView)
                    .aria_label(scroll_label)
                    .tab_index(0)
                    .tab_stop(!editing || locked)
                    .border(rems(0.125))
                    .border_color(rgb(palette.background))
                    .focus_visible(|style| style.border_color(rgb(palette.accent)))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .px_3()
                    .pb_3()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .children(content),
            )
            .child(
                div()
                    .id("context-footer")
                    .debug_selector(|| "context-footer".into())
                    .role(gpui::Role::Group)
                    .aria_label("Recording context actions")
                    .flex_none()
                    .p_3()
                    .bg(rgb(palette.surface))
                    .border_t(rems(0.0625))
                    .border_color(rgb(palette.border))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .id("context-message")
                            .role(gpui::Role::Status)
                            .aria_label(message.clone())
                            .whitespace_normal()
                            .child(message),
                    )
                    .when(self.close_prompt == ClosePrompt::ConfirmDiscard, |footer| {
                        footer.child(
                            div()
                                .id("context-discard-confirmation")
                                .debug_selector(|| "context-discard-confirmation".into())
                                .role(gpui::Role::Alert)
                                .aria_label(
                                    "Discard unsaved edits and close this window? Saved context is unchanged.",
                                )
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap_3()
                                .child(caption(
                                    "Unsaved edits will be discarded. Saved context is unchanged.",
                                    palette,
                                ))
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap_2()
                                        .child(bind_activation(
                                            button(
                                                "context-keep-editing",
                                                "Keep Editing",
                                                palette,
                                                ButtonRole::Secondary,
                                            )
                                            .track_focus(&self.keep_editing_focus)
                                            .aria_description(
                                                "Keeps this window open. Unsaved edits stay in the editor.",
                                            ),
                                            cx.listener(|this, _, window, cx| {
                                                this.keep_editing(window, cx)
                                            }),
                                        ))
                                        .child(bind_activation(
                                            button(
                                                "context-discard",
                                                "Discard and Close",
                                                palette,
                                                ButtonRole::Destructive,
                                            )
                                            .track_focus(&self.discard_focus)
                                            .aria_description(
                                                "Closes this window and discards unsaved edits. Saved context is unchanged.",
                                            ),
                                            cx.listener(|this, _, window, _| {
                                                this.close_prompt = ClosePrompt::None;
                                                window.remove_window();
                                            }),
                                        )),
                                ),
                        )
                    })
                    .when(self.close_prompt != ClosePrompt::ConfirmDiscard, |footer| {
                        footer.child(
                            div()
                                .id("context-footer-actions")
                                .debug_selector(|| "context-footer-actions".into())
                                .role(gpui::Role::Group)
                                .aria_label("Context actions")
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap_3()
                                .child(
                                    div()
                                        .id("context-destructive-actions")
                                        .debug_selector(|| "context-destructive-actions".into())
                                        .role(gpui::Role::Group)
                                        .aria_label("Close window")
                                        .flex()
                                        .flex_none()
                                        .items_center()
                                        .gap_2()
                                        .child(bind_activation(
                                            button(
                                                "context-close",
                                                if dirty {
                                                    "Discard and Close"
                                                } else {
                                                    "Close"
                                                },
                                                palette,
                                                if dirty {
                                                    ButtonRole::Destructive
                                                } else {
                                                    ButtonRole::Secondary
                                                },
                                            )
                                            .track_focus(&self.close_focus)
                                            .aria_description(if dirty {
                                                "Closes this window. You will be asked before unsaved edits are discarded."
                                            } else {
                                                "Closes this window. Saved context is unchanged."
                                            }),
                                            cx.listener(|this, _, window, cx| {
                                                this.request_close(window, cx)
                                            }),
                                        )),
                                )
                                .child(
                                    div()
                                        .id("context-secondary-actions")
                                        .debug_selector(|| "context-secondary-actions".into())
                                        .role(gpui::Role::Group)
                                        .aria_label("Copy actions")
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap_2()
                                        .when(path_available, |group| {
                                            group.child(bind_activation(
                                                button(
                                                    "context-copy-path",
                                                    "Copy Path",
                                                    palette,
                                                    ButtonRole::Secondary,
                                                )
                                                .track_focus(&self.copy_path_focus)
                                                .aria_description(
                                                    "Copies the full recording file path to the clipboard.",
                                                ),
                                                cx.listener(|this, _, _, cx| {
                                                    match this.recording_path() {
                                                        Some(path) => {
                                                            cx.write_to_clipboard(
                                                                ClipboardItem::new_string(path),
                                                            );
                                                            this.message =
                                                                "Recording path copied.".into();
                                                        }
                                                        None => {
                                                            this.message =
                                                                "No recording path is available to copy."
                                                                    .into()
                                                        }
                                                    }
                                                    cx.notify();
                                                }),
                                            ))
                                        })
                                        .when(!editing || locked, |group| {
                                            group.child(bind_activation(
                                                button(
                                                    "context-copy",
                                                    "Copy Provenance",
                                                    palette,
                                                    ButtonRole::Secondary,
                                                )
                                                .track_focus(&self.copy_focus)
                                                .aria_description(
                                                    "Copies the full recording provenance evidence to the clipboard, including entries not shown in the window.",
                                                ),
                                                cx.listener(|this, _, _, cx| {
                                                    cx.write_to_clipboard(
                                                        ClipboardItem::new_string(this.copy_text()),
                                                    );
                                                    this.message = "Provenance copied.".into();
                                                    cx.notify();
                                                }),
                                            ))
                                        }),
                                )
                                .when(editing && !locked, |row| {
                                    row.child(
                                        div()
                                            .id("context-primary-actions")
                                            .debug_selector(|| "context-primary-actions".into())
                                            .role(gpui::Role::Group)
                                            .aria_label("Primary action")
                                            .flex()
                                            .flex_none()
                                            .items_center()
                                            .child(bind_activation(
                                                button(
                                                    "context-save",
                                                    "Save Context",
                                                    palette,
                                                    ButtonRole::Primary,
                                                )
                                                .track_focus(&self.save_focus)
                                                .aria_description(
                                                    "Saves the recording context for the next recording. This does not edit a saved MCAP.",
                                                ),
                                                cx.listener(|this, _, window, cx| {
                                                    this.save(window, cx)
                                                }),
                                            )),
                                    )
                                }),
                        )
                    }),
            )
            .on_action(
                cx.listener(|this, _: &crate::app_menu::CloseWindow, window, cx| {
                    this.request_close(window, cx);
                }),
            )
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "tab" => {
                        if event.keystroke.modifiers.shift {
                            window.focus_prev(cx);
                        } else {
                            window.focus_next(cx);
                        }
                        cx.stop_propagation();
                    }
                    "enter" if event.keystroke.modifiers.platform => {
                        this.save(window, cx);
                        cx.stop_propagation();
                    }
                    "w" if event.keystroke.modifiers.platform => {
                        this.request_close(window, cx);
                        cx.stop_propagation();
                    }
                    "pagedown" | "pageup" => {
                        let mut offset = this.scroll.offset();
                        let delta = this.scroll.bounds().size.height * 0.8;
                        offset.y += if event.keystroke.key == "pageup" {
                            delta
                        } else {
                            -delta
                        };
                        this.scroll.set_offset(offset);
                        cx.notify();
                        cx.stop_propagation();
                    }
                    "escape" => {
                        this.request_close(window, cx);
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            }))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ButtonRole {
    Primary,
    Secondary,
    Destructive,
}

impl ButtonRole {
    fn min_height_rem(self) -> f32 {
        match self {
            Self::Primary => PRIMARY_CONTROL_MIN_HEIGHT_REM,
            Self::Secondary | Self::Destructive => CONTROL_MIN_HEIGHT_REM,
        }
    }
}

fn bind_activation(
    control: gpui::Stateful<gpui::Div>,
    activate: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let activate = std::rc::Rc::new(activate);
    let keyboard = activate.clone();
    control
        .on_click(move |event, window, cx| activate(event, window, cx))
        .capture_key_down(move |event: &gpui::KeyDownEvent, window, cx| {
            if event.is_held || event.keystroke.modifiers.modified() {
                return;
            }
            if event.keystroke.key != "enter" && event.keystroke.key != "space" {
                return;
            }
            window.prevent_default();
            cx.stop_propagation();
            keyboard(&ClickEvent::default(), window, cx);
        })
}

fn button(
    id: impl Into<SharedString>,
    text: impl Into<SharedString>,
    palette: Palette,
    role: ButtonRole,
) -> gpui::Stateful<gpui::Div> {
    let text = text.into();
    let id = id.into();
    let (border, background, foreground) = match role {
        ButtonRole::Primary => (palette.accent, palette.accent, palette.on_accent),
        ButtonRole::Secondary => (palette.control_border, palette.inset, palette.text),
        ButtonRole::Destructive => (palette.danger, palette.inset, palette.danger),
    };
    div()
        .id(id.clone())
        .debug_selector(move || id.to_string())
        .tab_index(0)
        .tab_stop(true)
        .role(gpui::Role::Button)
        .aria_label(text.clone())
        .aria_keyshortcuts("Enter Space")
        .min_h(rems(role.min_height_rem()))
        .px_3()
        .py_0()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .whitespace_nowrap()
        .border(rems(0.125))
        .rounded_md()
        .cursor_pointer()
        .border_color(rgb(border))
        .bg(rgb(background))
        .text_color(rgb(foreground))
        .focus_visible(move |style| {
            style.border_color(rgb(if role == ButtonRole::Primary {
                palette.on_accent
            } else {
                palette.accent
            }))
        })
        .child(text)
}

fn choice(
    id: impl Into<SharedString>,
    text: &'static str,
    selected: bool,
    focus: &FocusHandle,
    palette: Palette,
) -> gpui::Stateful<gpui::Div> {
    button(
        id,
        if selected {
            format!("✓ {text}")
        } else {
            text.into()
        },
        palette,
        ButtonRole::Secondary,
    )
    .track_focus(focus)
    .aria_label(text)
    .aria_selected(selected)
    .when(selected, |control| {
        control
            .font_weight(FontWeight::SEMIBOLD)
            .bg(rgb(palette.surface))
    })
}

fn compact_button(
    id: impl Into<SharedString>,
    text: impl Into<SharedString>,
    palette: Palette,
) -> gpui::Stateful<gpui::Div> {
    let text = text.into();
    let id = id.into();
    div()
        .id(id.clone())
        .debug_selector(move || id.to_string())
        .tab_index(0)
        .tab_stop(true)
        .role(gpui::Role::Button)
        .aria_label(text.clone())
        .aria_keyshortcuts("Enter Space")
        .min_h(rems(CONTROL_MIN_HEIGHT_REM))
        .px_2()
        .py_0()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .whitespace_nowrap()
        .border(rems(0.125))
        .rounded_md()
        .cursor_pointer()
        .border_color(rgb(palette.control_border))
        .bg(rgb(palette.inset))
        .text_color(rgb(palette.text))
        .text_size(rems(CAPTION_TEXT_REM))
        .focus_visible(move |style| style.border_color(rgb(palette.accent)))
        .child(text)
}

fn caption(text: impl Into<SharedString>, palette: Palette) -> gpui::Div {
    crate::design_controls::helper_text(text, palette).whitespace_normal()
}

fn label(text: impl Into<SharedString>, palette: Palette) -> gpui::Div {
    div()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(palette.text))
        .whitespace_normal()
        .child(text.into())
}

fn summary_item(text_label: &'static str, value: String, palette: Palette) -> gpui::Div {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_1()
        .child(caption(text_label, palette))
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .whitespace_normal()
                .child(value),
        )
}

fn card_heading(text: &'static str, palette: Palette) -> gpui::Stateful<gpui::Div> {
    div()
        .id(format!("evidence-heading-{text}"))
        .role(gpui::Role::Heading)
        .aria_level(2)
        .aria_label(text)
        .w_full()
        .min_w_0()
        .flex_none()
        .text_size(rems(SECTION_TEXT_REM))
        .line_height(rems(SECTION_LINE_HEIGHT_REM))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(palette.text))
        .child(text)
}

fn evidence_row_element(
    row: EvidenceRow,
    palette: Palette,
    section_key: &'static str,
    index: usize,
) -> Stateful<Div> {
    let aria = match &row.detail {
        Some(detail) => format!("{}: {}. {detail}", row.label, row.value),
        None => format!("{}: {}", row.label, row.value),
    };
    div()
        .id(format!("evidence-row-{section_key}-{index}"))
        .role(gpui::Role::Group)
        .aria_label(aria)
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_1()
        .py_1()
        .child(caption(row.label, palette))
        .child(
            div()
                .whitespace_normal()
                .when(row.monospace, |value| value.font_family("Menlo"))
                .child(row.value),
        )
        .when_some(row.detail, |value, detail| {
            value.child(caption(detail, palette))
        })
}

fn bias_column_header(text: String, palette: Palette) -> gpui::Div {
    div()
        .flex_1()
        .min_w_0()
        .text_size(rems(CAPTION_TEXT_REM))
        .line_height(rems(CAPTION_LINE_HEIGHT_REM))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(palette.secondary))
        .whitespace_normal()
        .child(text)
}

fn bias_value_cell(value: Option<i16>, palette: Palette) -> gpui::Div {
    let recorded = value.is_some();
    div()
        .flex_1()
        .min_w_0()
        .font_family("Menlo")
        .text_color(rgb(if recorded {
            palette.text
        } else {
            palette.secondary
        }))
        .child(bias_cell(value))
}

fn bias_table_element(bias: BiasEvidence, palette: Palette) -> Stateful<Div> {
    let headers = [
        "Requested".to_string(),
        bias.applied_header.clone(),
        bias.current_header.clone(),
    ];
    let mut table = div()
        .id("provenance-bias-table")
        .debug_selector(|| "provenance-bias-table".into())
        .role(gpui::Role::Group)
        .aria_label("Bias register comparison: requested, applied and current evidence")
        .w_full()
        .min_w_0()
        .flex_none()
        .flex()
        .flex_col()
        .gap_2()
        .child(caption(bias.note, palette))
        .child(
            div().flex().gap_2().children(
                headers
                    .into_iter()
                    .map(|header| bias_column_header(header, palette)),
            ),
        );
    for row in bias.rows {
        let aria = format!(
            "{} ({}): requested {}, applied {}, current {}",
            row.name,
            row.register,
            row.requested,
            bias_cell(row.applied),
            bias_cell(row.current)
        );
        table = table.child(
            div()
                .id(format!("bias-row-{}", row.register))
                .debug_selector({
                    let register = row.register;
                    move || format!("provenance-bias-{register}")
                })
                .role(gpui::Role::Group)
                .aria_label(aria)
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .p_2()
                .bg(rgb(palette.inset))
                .rounded_md()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .whitespace_normal()
                        .child(format!("{} ({})", row.name, row.register)),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_family("Menlo")
                                .child(row.requested.to_string()),
                        )
                        .child(bias_value_cell(row.applied, palette))
                        .child(bias_value_cell(row.current, palette)),
                ),
        );
    }
    table
}

fn heading(text: &'static str, palette: Palette) -> gpui::Stateful<gpui::Div> {
    div()
        .id(format!("context-section-{text}"))
        .role(gpui::Role::Heading)
        .aria_level(2)
        .aria_label(text)
        .flex_none()
        .w_full()
        .min_w_0()
        .pt_4()
        .text_size(rems(SECTION_TEXT_REM))
        .line_height(rems(SECTION_LINE_HEIGHT_REM))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(palette.text))
        .child(text)
}

pub fn open_editor_task(
    supervisor: Supervisor,
    cx: &mut App,
) -> Task<gpui::Result<WindowHandle<RecordingContextWindow>>> {
    crate::gpui_task::open_window_task(
        cx,
        window_options("Recording context", cx),
        move |window, cx| cx.new(|cx| RecordingContextWindow::new(supervisor, window, cx)),
    )
}

pub fn open_inspector_task(
    provenance: RecordingProvenance,
    cx: &mut App,
) -> Task<gpui::Result<WindowHandle<RecordingContextWindow>>> {
    crate::gpui_task::open_window_task(
        cx,
        window_options("Recording provenance", cx),
        move |window, cx| {
            cx.new(|cx| RecordingContextWindow::from_inspection(provenance, window, cx))
        },
    )
}

fn window_options(title: &'static str, cx: &App) -> WindowOptions {
    let display = crate::display_capabilities::main_display();
    let (width, height) = context_window_size_for_display(display);
    let (minimum_width, minimum_height) = content_minimum_size();
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(gpui::Bounds::centered(
            None,
            size(px(width), px(height)),
            cx,
        ))),
        window_min_size: Some(size(px(minimum_width), px(minimum_height))),
        titlebar: Some(gpui::TitlebarOptions {
            title: Some(title.into()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use native_stream_types::recording_context::{ContextQuantity, ContextValue, LoadingMode};
    use std::path::PathBuf;

    fn display(visible_width: u32, visible_height: u32) -> DisplayCapabilities {
        DisplayCapabilities {
            max_fps: 60,
            native_width: visible_width,
            native_height: visible_height,
            visible_width,
            visible_height,
        }
    }

    #[test]
    fn initial_window_follows_the_display_and_never_goes_below_the_content_minimum() {
        let (minimum_width, minimum_height) = content_minimum_size();
        assert_eq!((minimum_width, minimum_height), (MIN_WIDTH, MIN_HEIGHT));
        for (visible_width, visible_height) in [(0, 0), (640, 480), (800, 600)] {
            let (width, height) =
                context_window_size_for_display(display(visible_width, visible_height));
            assert!(width >= minimum_width, "{width} x {height}");
            assert!(height >= minimum_height, "{width} x {height}");
            if visible_width >= minimum_width as u32 {
                assert!(width <= visible_width as f32);
            }
            if visible_height >= minimum_height as u32 {
                assert!(height <= visible_height as f32);
            }
        }
        let laptop = context_window_size_for_display(display(1440, 900));
        assert_eq!(laptop, (979.0, 738.0));
        let large = context_window_size_for_display(display(3840, 2160));
        assert_eq!(large, (2611.0, 1771.0));
        assert!(large.0 <= 3840.0 && large.1 <= 2160.0);
    }

    fn keys(cx: &mut gpui::VisualTestContext, keys: &'static str) {
        for key in keys.split_whitespace() {
            let keystroke = gpui::Keystroke::parse(key).unwrap();
            cx.simulate_event(gpui::KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            cx.simulate_event(gpui::KeyUpEvent { keystroke });
            cx.update(|window, app| window.draw(app).clear(app));
        }
    }

    fn selector(id: String) -> &'static str {
        Box::leak(id.into_boxed_str())
    }

    fn click(cx: &mut gpui::VisualTestContext, id: &'static str) {
        cx.update(|window, app| window.draw(app).clear(app));
        let bounds = cx
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("missing control {id}"));
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        cx.update(|window, app| window.draw(app).clear(app));
    }

    fn reveal_field(
        cx: &mut gpui::VisualTestContext,
        view: &Entity<RecordingContextWindow>,
        field: Field,
    ) {
        view.update(cx, |view, cx| {
            scroll_to_anchor(&view.scroll, Anchor::Field(field));
            cx.notify();
        });
        cx.update(|window, app| window.draw(app).clear(app));
    }

    fn expand_field(
        cx: &mut gpui::VisualTestContext,
        view: &Entity<RecordingContextWindow>,
        field: Field,
    ) {
        reveal_field(cx, view, field);
        if view.read_with(cx, |view, _| view.expanded != Some(field)) {
            click(
                cx,
                selector(format!("context-field-{}-toggle", field.key())),
            );
        }
    }

    async fn wait_for_snapshot(
        supervisor: &Supervisor,
        subscription: &SnapshotSubscription,
        stage: &str,
        predicate: impl Fn(&crate::process_supervisor::Snapshot) -> bool,
    ) -> crate::process_supervisor::Snapshot {
        println!("context_pipeline_wait={stage}");
        loop {
            let snapshot = supervisor.snapshot();
            if predicate(&snapshot) {
                println!("context_pipeline_reached={stage}");
                return snapshot;
            }
            assert!(
                !matches!(
                    snapshot.phase,
                    crate::process_supervisor::Phase::Error
                        | crate::process_supervisor::Phase::Completed
                ),
                "synthetic worker stopped before the expected state: {snapshot:?}"
            );
            assert!(
                subscription.changed().await,
                "supervisor subscription closed"
            );
        }
    }

    fn inspect_off_thread(path: &std::path::Path) -> RecordingProvenance {
        let ui_thread = std::thread::current().id();
        std::thread::scope(|scope| {
            scope
                .spawn(move || {
                    assert_ne!(std::thread::current().id(), ui_thread);
                    crate::recording_provenance::load(
                        path,
                        &std::sync::atomic::AtomicBool::new(false),
                    )
                })
                .join()
                .unwrap()
                .unwrap()
        })
    }

    #[gpui::test]
    async fn mounted_context_controls_record_and_inspect_selected_synthetic_context(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::capture_protocol::{Source, UiCommand, wire};
        use crate::process_supervisor::{Launch, Phase};
        use sha2::{Digest, Sha256};

        cx.executor().allow_parking();
        cx.update(crate::context_text_input::init);
        let directory = tempfile::tempdir().unwrap();
        let recording_path = directory.path().join("context-ui-synthetic-試料.mcap");
        let supervisor = Supervisor::new();
        let subscription = supervisor.subscribe();
        supervisor
            .start_source(
                Launch {
                    program: crate::backend_paths::native_replay_worker(),
                    args: vec!["synthetic".into()],
                    output: PathBuf::new(),
                    telemetry: false,
                },
                Some(Source::Synthetic),
            )
            .unwrap();
        wait_for_snapshot(&supervisor, &subscription, "source_ready", |snapshot| {
            snapshot.phase == Phase::Running
                && snapshot.source == Some(Source::Synthetic)
                && snapshot.frame.is_some()
                && snapshot.configuration_state.is_some()
        })
        .await;
        assert!(!recording_path.exists());
        let worker = supervisor.clone();
        let (view, window_cx) =
            cx.add_window_view(move |window, cx| RecordingContextWindow::new(worker, window, cx));
        window_cx.update(|window, app| window.draw(app).clear(app));
        keys(window_cx, "tab tab space");
        assert_eq!(
            view.read_with(window_cx, |view, _| view.draft.intent),
            RecordingIntent::ResearchDeclared
        );
        expand_field(window_cx, &view, Field::Skin);
        click(window_cx, "context-skin_sample-state-2");
        window_cx
            .update(|_, app| app.write_to_clipboard(ClipboardItem::new_string("試料 🧪".into())));
        keys(window_cx, "cmd-v");
        keys(window_cx, "cmd-enter");
        assert_eq!(
            supervisor.snapshot().recording_context.skin_sample,
            ContextValue::Known("試料 🧪".into())
        );
        window_cx.update(|window, app| {
            view.update(app, |view, cx| {
                view.fields.get(Field::Skin).input.update(cx, |input, cx| {
                    gpui::EntityInputHandler::replace_and_mark_text_in_range(
                        input,
                        Some(0..5),
                        "仮",
                        Some(0..1),
                        window,
                        cx,
                    );
                });
            })
        });
        keys(window_cx, "cmd-enter");
        assert_eq!(
            supervisor.snapshot().recording_context.skin_sample,
            ContextValue::Known("試料 🧪".into())
        );
        assert!(view.read_with(window_cx, |view, _| {
            view.message.contains("Finish composing")
        }));
        window_cx.update(|window, app| {
            view.update(app, |view, cx| {
                view.fields.get(Field::Skin).input.update(cx, |input, cx| {
                    gpui::EntityInputHandler::replace_text_in_range(
                        input,
                        None,
                        "試料 🧪",
                        window,
                        cx,
                    );
                });
            })
        });
        expand_field(window_cx, &view, Field::Force);
        click(window_cx, "context-contact_force-state-2");
        window_cx.simulate_input("bad-number");
        keys(window_cx, "cmd-enter");
        assert_eq!(
            view.read_with(window_cx, |view, _| view.issues[0].field),
            Field::Force
        );
        assert_eq!(
            supervisor.snapshot().recording_context.contact_force,
            ContextValue::Unknown
        );
        keys(window_cx, "cmd-a");
        window_cx.simulate_input("12.5");
        click(window_cx, "context-contact_force-unit-2");
        keys(window_cx, "cmd-enter");
        assert_eq!(
            supervisor.snapshot().recording_context.contact_force,
            ContextValue::Known(ContextQuantity {
                value: 12.5,
                unit: ContextUnit::RawCounts
            })
        );
        expand_field(window_cx, &view, Field::Timing);
        click(window_cx, "context-contact_timing-state-1");
        click(window_cx, "context-save");
        let saved = supervisor.snapshot().recording_context;
        assert_eq!(saved.contact_timing, ContextValue::NotApplicable);
        assert_eq!(saved.drift_rate, ContextValue::Unknown);
        expand_field(window_cx, &view, Field::Skin);
        click(window_cx, "context-skin_sample-state-2");
        keys(window_cx, "cmd-a");
        window_cx.simulate_input("next synthetic fixture Ω");
        supervisor
            .start_recording(recording_path.to_string_lossy().into_owned(), 50)
            .unwrap();
        let recording = wait_for_snapshot(
            &supervisor,
            &subscription,
            "recording_started",
            |snapshot| {
                snapshot.diagnostics.as_ref().is_some_and(|diagnostics| {
                    diagnostics.recording.phase == Some(wire::RecordingPhase::Recording)
                })
            },
        )
        .await;
        let prior_events = recording.diagnostics.unwrap().acquisition.total_events;
        supervisor
            .command(UiCommand::ResumePreview, String::new(), 50)
            .unwrap();
        wait_for_snapshot(
            &supervisor,
            &subscription,
            "synthetic_batch_released",
            |snapshot| {
                snapshot
                    .diagnostics
                    .as_ref()
                    .is_some_and(|diagnostics| diagnostics.acquisition.total_events > prior_events)
            },
        )
        .await;
        supervisor
            .command(UiCommand::ResumePreview, String::new(), 50)
            .unwrap();
        wait_for_snapshot(
            &supervisor,
            &subscription,
            "recording_events_written",
            |snapshot| {
                snapshot.diagnostics.as_ref().is_some_and(|diagnostics| {
                    diagnostics.recording.phase == Some(wire::RecordingPhase::Recording)
                        && diagnostics
                            .recording
                            .events_written
                            .is_some_and(|count| count > 0)
                })
            },
        )
        .await;
        window_cx.run_until_parked();
        keys(window_cx, "cmd-enter");
        assert_eq!(supervisor.snapshot().recorded_context, Some(saved.clone()));
        assert!(supervisor.snapshot().recording_context_locked);
        assert!(window_cx.debug_bounds("context-save").is_none());
        window_cx.simulate_input("blocked mutation");
        assert_eq!(supervisor.snapshot().recording_context, saved);
        assert!(view.read_with(window_cx, |view, _| {
            view.inspector_rows()
                .iter()
                .any(|(name, value)| name == "Skin sample" && value == "試料 🧪")
        }));
        assert_eq!(
            view.read_with(window_cx, |view, app| view
                .fields
                .get(Field::Skin)
                .input
                .read(app)
                .text()
                .to_string()),
            "next synthetic fixture Ω"
        );
        supervisor
            .command(UiCommand::StopRecording, String::new(), 50)
            .unwrap();
        let finalized = wait_for_snapshot(
            &supervisor,
            &subscription,
            "recording_finalized",
            |snapshot| {
                !snapshot.recording_context_locked
                    && snapshot
                        .diagnostics
                        .as_ref()
                        .is_some_and(|diagnostics| diagnostics.recording.finalized)
            },
        )
        .await;
        assert_eq!(finalized.phase, Phase::Running);
        assert!(finalized.frame.is_some());
        let recorded_events = finalized
            .diagnostics
            .unwrap()
            .recording
            .events_written
            .unwrap();
        window_cx.run_until_parked();
        window_cx.update(|window, app| window.draw(app).clear(app));
        click(window_cx, "context-save");
        assert_eq!(
            supervisor.snapshot().recording_context.skin_sample,
            ContextValue::Known("next synthetic fixture Ω".into())
        );
        assert_eq!(supervisor.snapshot().recorded_context, Some(saved.clone()));
        supervisor.stop();
        wait_for_snapshot(&supervisor, &subscription, "worker_completed", |snapshot| {
            snapshot.phase == Phase::Completed
        })
        .await;

        let original_hash = Sha256::digest(std::fs::read(&recording_path).unwrap());
        let original_hash_hex = original_hash
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let provenance = inspect_off_thread(&recording_path);
        assert_eq!(provenance.context, Some(saved.clone()));
        assert_eq!(provenance.validation.event_count, Some(recorded_events));
        let inspected_path = provenance.path.display().to_string();
        let (inspector, inspector_cx) = cx.add_window_view(move |window, app| {
            RecordingContextWindow::from_inspection(provenance, window, app)
        });
        for section in ["file", "declaration", "configuration", "validation"] {
            let id = selector(format!("provenance-section-{section}"));
            assert!(
                inspector_cx.debug_bounds(id).is_some(),
                "missing provenance section {section}"
            );
        }
        click(inspector_cx, "context-copy-path");
        let copied_path =
            inspector_cx.update(|_, app| app.read_from_clipboard().unwrap().text().unwrap());
        assert_eq!(copied_path, inspected_path);
        click(inspector_cx, "context-copy");
        let copied =
            inspector_cx.update(|_, app| app.read_from_clipboard().unwrap().text().unwrap());
        assert!(copied.contains(recording_path.to_str().unwrap()));
        assert!(copied.contains("試料 🧪"));
        assert!(copied.contains("12.5 Raw counts"));
        assert!(!copied.contains("next synthetic fixture"));
        assert!(!copied.contains("ApplicationShadow"));
        assert!(inspector.read_with(inspector_cx, |view, _| view.locked()));
        assert!(inspector_cx.debug_bounds("context-save").is_none());
        assert_eq!(
            Sha256::digest(std::fs::read(&recording_path).unwrap()),
            original_hash
        );
        println!(
            "mounted_context_pipeline=passed source_events={recorded_events} frozen_context=preserved inspector=off_thread_adapter source_sha256={original_hash_hex}"
        );
    }

    #[gpui::test]
    async fn mounted_editor_activates_controls_from_the_keyboard(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        cx.update(crate::context_text_input::init);
        let supervisor = Supervisor::new();
        let worker = supervisor.clone();
        let (view, window_cx) =
            cx.add_window_view(move |window, cx| RecordingContextWindow::new(worker, window, cx));
        window_cx.update(|window, _| window.activate_window());
        window_cx.update(|window, app| window.draw(app).clear(app));

        keys(window_cx, "tab tab enter");
        assert_eq!(
            view.read_with(window_cx, |view, _| view.draft.intent),
            RecordingIntent::ResearchDeclared
        );
        keys(window_cx, "tab tab space");
        assert_eq!(
            view.read_with(window_cx, |view, _| view.draft.loading),
            LoadingMode::NotApplicable
        );

        expand_field(window_cx, &view, Field::Skin);
        click(window_cx, "context-skin_sample-state-2");
        keys(window_cx, "cmd-a");
        window_cx.simulate_input("keyboard sample");
        window_cx.update(|window, app| {
            view.update(app, |view, cx| window.focus(&view.save_focus, cx));
        });
        keys(window_cx, "enter");
        assert_eq!(
            supervisor.snapshot().recording_context.skin_sample,
            ContextValue::Known("keyboard sample".into())
        );
        assert!(!view.read_with(window_cx, |view, cx| view.draft_differs(cx)));

        expand_field(window_cx, &view, Field::Force);
        click(window_cx, "context-contact_force-state-2");
        window_cx.simulate_input("bad-number");
        window_cx.update(|window, app| {
            view.update(app, |view, cx| window.focus(&view.save_focus, cx));
        });
        keys(window_cx, "enter");
        assert_eq!(
            view.read_with(window_cx, |view, _| view.issues[0].field),
            Field::Force
        );

        window_cx.update(|window, app| {
            view.update(app, |view, cx| {
                window.focus(
                    &view.fields.get(Field::Force).state_focus.not_applicable,
                    cx,
                )
            });
        });
        keys(window_cx, "space");
        assert_eq!(
            view.read_with(window_cx, |view, _| view.draft.value(Field::Force).state),
            ValueState::NotApplicable
        );
        window_cx.update(|window, app| {
            view.update(app, |view, cx| window.focus(&view.save_focus, cx));
        });
        keys(window_cx, "enter");
        assert_eq!(
            supervisor.snapshot().recording_context.contact_force,
            ContextValue::NotApplicable
        );

        window_cx.update(|window, app| {
            view.update(app, |view, cx| {
                window.focus(&view.choice_focus.loading[3], cx)
            });
        });
        keys(window_cx, "enter");
        assert_eq!(
            view.read_with(window_cx, |view, _| view.draft.loading),
            LoadingMode::Pressure
        );
        assert!(view.read_with(window_cx, |view, cx| view.draft_differs(cx)));

        window_cx.update(|window, app| {
            view.update(app, |view, cx| window.focus(&view.close_focus, cx));
        });
        keys(window_cx, "space");
        assert!(view.read_with(window_cx, |view, _| view.close_prompt
            == ClosePrompt::ConfirmDiscard));
        assert!(window_cx.debug_bounds("recording-context-window").is_some());
        assert!(
            window_cx
                .debug_bounds("context-discard-confirmation")
                .is_some()
        );
        assert!(window_cx.debug_bounds("context-save").is_none());
        keys(window_cx, "enter");
        assert!(view.read_with(window_cx, |view, _| view.close_prompt
            != ClosePrompt::ConfirmDiscard));
        assert!(window_cx.debug_bounds("context-save").is_some());

        keys(window_cx, "escape");
        assert!(view.read_with(window_cx, |view, _| view.close_prompt
            == ClosePrompt::ConfirmDiscard));
        assert!(window_cx.debug_bounds("recording-context-window").is_some());
        keys(window_cx, "escape");
        assert!(view.read_with(window_cx, |view, _| view.close_prompt
            != ClosePrompt::ConfirmDiscard));
        assert!(window_cx.debug_bounds("recording-context-window").is_some());
        assert!(view.read_with(window_cx, |view, cx| view.draft_differs(cx)));
        assert!(!window_cx.simulate_close());
        assert!(view.read_with(window_cx, |view, _| view.close_prompt
            == ClosePrompt::ConfirmDiscard));
        assert!(window_cx.debug_bounds("recording-context-window").is_some());
    }

    #[gpui::test]
    async fn mounted_editor_shows_admitted_snapshot_and_preserves_local_edits_while_locked(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        cx.update(crate::context_text_input::init);
        let supervisor = Supervisor::new();
        let saved = RecordingContext {
            skin_sample: ContextValue::Known("saved sample".into()),
            ..Default::default()
        };
        supervisor.update_recording_context(saved.clone()).unwrap();
        let worker = supervisor.clone();
        let (view, window_cx) =
            cx.add_window_view(move |window, cx| RecordingContextWindow::new(worker, window, cx));
        expand_field(window_cx, &view, Field::Skin);
        click(window_cx, "context-skin_sample-state-2");
        keys(window_cx, "cmd-a");
        window_cx.simulate_input("unsaved sample");
        let mut snapshot = supervisor.snapshot();
        snapshot.recording_context_locked = true;
        snapshot.recorded_context = Some(saved.clone());
        let _receiver = supervisor.install_test_control_channel(snapshot);
        keys(window_cx, "cmd-enter");
        assert!(window_cx.debug_bounds("context-save").is_none());
        assert_eq!(supervisor.snapshot().recording_context, saved);
        assert!(view.read_with(window_cx, |view, _| {
            view.inspector_rows()
                .iter()
                .any(|(name, value)| name == "Skin sample" && value == "saved sample")
        }));
        assert_eq!(
            view.read_with(window_cx, |view, cx| view
                .fields
                .get(Field::Skin)
                .input
                .read(cx)
                .text()
                .to_string()),
            "unsaved sample"
        );
        let mut snapshot = supervisor.snapshot();
        snapshot.recording_context_locked = false;
        let _receiver = supervisor.install_test_control_channel(snapshot);
        window_cx.run_until_parked();
        window_cx.update(|window, app| window.draw(app).clear(app));
        keys(window_cx, "cmd-enter");
        assert_eq!(
            supervisor.snapshot().recording_context.skin_sample,
            ContextValue::Known("unsaved sample".into())
        );
        assert_eq!(supervisor.snapshot().recorded_context, Some(saved));
    }

    #[gpui::test]
    async fn mounted_inspector_uses_recorded_context_and_copies_full_identity(
        cx: &mut gpui::TestAppContext,
    ) {
        let path = PathBuf::from("/records/a-long-recording-試料.mcap");
        let context = RecordingContext {
            skin_sample: ContextValue::Known("recorded sample".into()),
            ..Default::default()
        };
        let provenance = RecordingProvenance {
            path: path.clone(),
            context: Some(context),
            configuration: None,
            validation: ValidationEvidence {
                completion: Some(CompletionEvidence::Verified),
                event_count: Some(128),
                trigger_count: Some(16),
                source_sha256: Some("c".repeat(64)),
                ..Default::default()
            },
            notices: vec![],
        };
        let (view, window_cx) = cx.add_window_view(move |window, cx| {
            RecordingContextWindow::from_inspection(provenance, window, cx)
        });
        window_cx.simulate_resize(size(px(640.), px(480.)));
        window_cx.update(|window, app| window.draw(app).clear(app));
        keys(window_cx, "pagedown");
        assert!(view.read_with(window_cx, |view, _| view.scroll.offset().y < px(0.)));
        click(window_cx, "context-copy-path");
        let copied_path =
            window_cx.update(|_, app| app.read_from_clipboard().unwrap().text().unwrap());
        assert_eq!(copied_path, path.display().to_string());
        click(window_cx, "context-copy");
        let clipboard =
            window_cx.update(|_, app| app.read_from_clipboard().unwrap().text().unwrap());
        assert!(clipboard.contains(path.to_str().unwrap()));
        assert!(clipboard.contains("recorded sample"));
        assert!(clipboard.contains("not scientific validation"));
        assert!(clipboard.contains("128 events and 16 trigger edges"));
        assert!(!clipboard.contains("ApplicationShadow"));
        assert!(window_cx.debug_bounds("context-save").is_none());
    }

    #[gpui::test]
    async fn mounted_inspector_copies_the_recorded_context(cx: &mut gpui::TestAppContext) {
        use crate::capture_protocol::{
            configuration::{ConfigurationState, DeviceSensorConfiguration},
            wire,
        };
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
        let context = RecordingContext {
            intent: RecordingIntent::ResearchDeclared,
            loading_mode: LoadingMode::Pressure,
            skin_sample: ContextValue::Known("sample with a very long identity 試料".into()),
            contact_force: ContextValue::NotApplicable,
            ..Default::default()
        };
        let provenance = RecordingProvenance {
            path: PathBuf::from(
                "/records/a-really-long-directory-name-for-reflow/another-long-segment/recording-試料.mcap",
            ),
            context: Some(context),
            configuration: Some(configuration),
            validation: ValidationEvidence {
                completion: Some(CompletionEvidence::LegacyUnknown),
                event_count: Some(64),
                trigger_count: Some(8),
                source_sha256: Some("d".repeat(64)),
                ..Default::default()
            },
            notices: vec![
                ProvenanceNotice::configuration("Apply status", "Applied, not verified"),
                ProvenanceNotice::legacy("Loading mode", "Pressure"),
                ProvenanceNotice::inspection("Configuration packet unavailable"),
            ],
        };
        let (view, window_cx) = cx.add_window_view(move |window, cx| {
            RecordingContextWindow::from_inspection(provenance, window, cx)
        });
        let copied = view.read_with(window_cx, |view, _| view.copy_text());
        assert!(copied.contains("sample with a very long identity 試料"));
        assert!(copied.contains("Not applicable"));
        assert!(copied.contains("ON threshold (diff_on): Requested 77"));
        assert!(copied.contains("Applied (not recorded)"));
        assert!(copied.contains("Current (not recorded)"));
        assert!(!copied.contains("AppliedUnverified"));
        assert!(!copied.contains("ApplicationShadow"));
        assert!(copied.contains("Configuration provenance"));
        assert!(copied.contains("Legacy declarations"));
        assert!(copied.contains("Inspection notes"));
        assert!(window_cx.debug_bounds("context-save").is_none());
    }
}
