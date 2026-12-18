use std::path::PathBuf;

use native_stream_types::recording_context::{
    CalibrationStatus, ContextField, ContextUnit, LoadingMode, RecordingContext, RecordingIntent,
};
use rune::TextEdit;

use super::evidence::{
    EvidenceSection, RecordingProvenance, admitted_sections, evidence_text, inspection_sections,
};
use super::model::{
    ContextDraft, EditorAnchor, FieldIssue, ValueState, calibration_label, completeness,
    intent_label,
};
use super::provenance::RecordingProvenanceError;
use super::scan::{
    ProvenanceLoadState, ProvenanceScanOutcome, ProvenanceScanState, ProvenanceScanTicket,
};

const DISCARD_PROMPT_MESSAGE: &str =
    "Discard unsaved edits and close this window? Saved context is unchanged.";
const SAVED_MESSAGE: &str = "Context saved for the next recording.";
const FROZEN_SAVE_MESSAGE: &str =
    "Context is frozen for this recording. Stop recording before saving edits.";
const STALE_BASELINE_MESSAGE: &str =
    "Saved context changed in another window. Close and reopen this editor before saving.";
const COMPOSING_MESSAGE: &str = "Finish composing the current text, then choose Save Context.";
const VALIDATION_MESSAGE: &str = "Context was not saved. Correct the marked fields.";
const FROZEN_VIEW_MESSAGE: &str =
    "Recording context is frozen. Stop recording to edit. Unsaved edits are retained.";
const UNSAVED_VIEW_MESSAGE: &str =
    "Unsaved edits. Save Context to use them for the next recording.";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RecordingContextMode {
    Editor,
    Inspector,
    #[default]
    Closed,
}

impl RecordingContextMode {
    pub fn is_open(self) -> bool {
        !matches!(self, Self::Closed)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RecordingContextSnapshot {
    pub context: RecordingContext,
    pub locked: bool,
    pub recorded_context: Option<RecordingContext>,
    pub recorded_context_path: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ClosePrompt {
    #[default]
    None,
    ConfirmDiscard,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseOutcome {
    Closed,
    AwaitingConfirmation,
    ConfirmationDismissed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusTarget {
    FieldInput(ContextField),
    FieldToggle(ContextField),
    FieldState(ContextField, ValueState),
    Save,
    Close,
    KeepEditing,
    Discard,
    CopyPath,
    CopyProvenance,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SaveRejection {
    NotEditing,
    Frozen,
    StaleBaseline,
    Composing { field: ContextField },
    Validation(Vec<FieldIssue>),
}

impl std::fmt::Display for SaveRejection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotEditing => formatter.write_str("The recording context editor is not open."),
            Self::Frozen => formatter.write_str(FROZEN_SAVE_MESSAGE),
            Self::StaleBaseline => formatter.write_str(STALE_BASELINE_MESSAGE),
            Self::Composing { .. } => formatter.write_str(COMPOSING_MESSAGE),
            Self::Validation(issues) => {
                write!(
                    formatter,
                    "{} marked context fields need correction.",
                    issues.len()
                )
            }
        }
    }
}

impl std::error::Error for SaveRejection {}

#[derive(Clone, Debug, PartialEq)]
pub enum SaveAttempt {
    Queued(RecordingContext),
    Rejected(SaveRejection),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyKind {
    Path,
    Provenance,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopyRequest {
    pub kind: CopyKind,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditorSummaryItem {
    pub label: &'static str,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditorSummary {
    pub items: Vec<EditorSummaryItem>,
    pub detail: String,
    pub aria: String,
}

struct FieldEdits {
    entries: [TextEdit; ContextField::COUNT],
}

impl FieldEdits {
    fn from_draft(draft: &ContextDraft) -> Self {
        let entries = std::array::from_fn(|index| {
            let text = match ContextField::ALL
                .get(index)
                .and_then(|field| draft.value(*field))
            {
                Some(value) => value.text.clone(),
                None => String::new(),
            };
            TextEdit::new(text)
        });
        Self { entries }
    }

    fn get(&self, field: ContextField) -> Option<&TextEdit> {
        self.entries.get(field.index())
    }

    fn get_mut(&mut self, field: ContextField) -> Option<&mut TextEdit> {
        self.entries.get_mut(field.index())
    }
}

pub struct RecordingContextState {
    mode: RecordingContextMode,
    baseline: RecordingContext,
    saved_context: RecordingContext,
    locked: bool,
    recorded_context: Option<RecordingContext>,
    recorded_path: Option<String>,
    draft: ContextDraft,
    edits: FieldEdits,
    issues: Vec<FieldIssue>,
    expanded: Option<ContextField>,
    close_prompt: ClosePrompt,
    message: String,
    focus_target: Option<FocusTarget>,
    scroll_target: Option<EditorAnchor>,
    provenance: ProvenanceScanState,
    copy_outbox: Vec<CopyRequest>,
    save_requests: Vec<RecordingContext>,
}

impl Default for RecordingContextState {
    fn default() -> Self {
        let draft = ContextDraft::default();
        let edits = FieldEdits::from_draft(&draft);
        Self {
            mode: RecordingContextMode::Closed,
            baseline: RecordingContext::default(),
            saved_context: RecordingContext::default(),
            locked: false,
            recorded_context: None,
            recorded_path: None,
            draft,
            edits,
            issues: Vec::new(),
            expanded: None,
            close_prompt: ClosePrompt::None,
            message: String::new(),
            focus_target: None,
            scroll_target: None,
            provenance: ProvenanceScanState::default(),
            copy_outbox: Vec::new(),
            save_requests: Vec::new(),
        }
    }
}

impl RecordingContextState {
    pub fn mode(&self) -> RecordingContextMode {
        self.mode
    }

    pub fn is_open(&self) -> bool {
        self.mode.is_open()
    }

    pub fn is_editor(&self) -> bool {
        self.mode == RecordingContextMode::Editor
    }

    pub fn is_inspector(&self) -> bool {
        self.mode == RecordingContextMode::Inspector
    }

    pub fn locked(&self) -> bool {
        match self.mode {
            RecordingContextMode::Editor => self.locked,
            RecordingContextMode::Inspector => true,
            RecordingContextMode::Closed => true,
        }
    }

    pub fn editor_locked(&self) -> bool {
        self.mode == RecordingContextMode::Editor && self.locked
    }

    pub fn editable(&self) -> bool {
        self.mode == RecordingContextMode::Editor && !self.locked
    }

    pub fn baseline(&self) -> &RecordingContext {
        &self.baseline
    }

    pub fn saved_context(&self) -> &RecordingContext {
        &self.saved_context
    }

    pub fn draft(&self) -> &ContextDraft {
        &self.draft
    }

    pub fn field_edit(&self, field: ContextField) -> Option<&TextEdit> {
        self.edits.get(field)
    }

    pub fn edit_mut(&mut self, field: ContextField) -> Option<&mut TextEdit> {
        if !self.editable() {
            return None;
        }
        self.edits.get_mut(field)
    }

    pub fn issues(&self) -> &[FieldIssue] {
        &self.issues
    }

    pub fn issue_for(&self, field: ContextField) -> Option<&FieldIssue> {
        self.issues.iter().find(|issue| issue.field == field)
    }

    pub fn expanded(&self) -> Option<ContextField> {
        self.expanded
    }

    pub fn close_prompt(&self) -> ClosePrompt {
        self.close_prompt
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn focus_target(&self) -> Option<FocusTarget> {
        self.focus_target
    }

    pub fn scroll_target(&self) -> Option<EditorAnchor> {
        self.scroll_target
    }

    pub fn recorded_context(&self) -> Option<&RecordingContext> {
        self.recorded_context.as_ref()
    }

    pub fn recorded_path(&self) -> Option<&str> {
        self.recorded_path.as_deref()
    }

    pub fn copy_outbox(&self) -> &[CopyRequest] {
        &self.copy_outbox
    }

    pub fn take_copy_outbox(&mut self) -> Vec<CopyRequest> {
        std::mem::take(&mut self.copy_outbox)
    }

    pub fn pending_save_requests(&self) -> &[RecordingContext] {
        &self.save_requests
    }

    pub fn take_save_requests(&mut self) -> Vec<RecordingContext> {
        std::mem::take(&mut self.save_requests)
    }

    pub fn provenance(&self) -> Option<&RecordingProvenance> {
        self.provenance.provenance()
    }

    pub fn provenance_load_state(&self) -> &ProvenanceLoadState {
        self.provenance.load_state()
    }

    pub fn provenance_error(&self) -> Option<&RecordingProvenanceError> {
        self.provenance.error()
    }

    pub fn provenance_generation(&self) -> u64 {
        self.provenance.generation()
    }

    pub fn is_dirty(&self) -> bool {
        if self.mode != RecordingContextMode::Editor {
            return false;
        }
        match self.draft.context() {
            Ok(context) => context != self.baseline,
            Err(_) => true,
        }
    }

    pub fn open_editor(&mut self, context: RecordingContext) {
        self.mode = RecordingContextMode::Editor;
        self.baseline = context.clone();
        self.saved_context = context.clone();
        self.draft = ContextDraft::new(&context);
        self.edits = FieldEdits::from_draft(&self.draft);
        self.issues.clear();
        self.expanded = None;
        self.close_prompt = ClosePrompt::None;
        self.message.clear();
        self.focus_target = None;
        self.scroll_target = None;
        self.provenance.reset();
    }

    pub fn open_inspector(&mut self, provenance: RecordingProvenance) {
        self.mode = RecordingContextMode::Inspector;
        self.clear_editor_view_state();
        self.provenance.install_loaded(provenance);
    }

    pub fn open_inspector_for_path(&mut self, path: PathBuf) -> ProvenanceScanTicket {
        self.start_provenance_scan(path)
    }

    pub fn start_provenance_scan(&mut self, path: PathBuf) -> ProvenanceScanTicket {
        self.mode = RecordingContextMode::Inspector;
        self.clear_editor_view_state();
        self.provenance.begin(path)
    }

    pub fn cancel_provenance_scan(&mut self) -> Option<u64> {
        self.provenance.cancel()
    }

    pub fn finish_provenance_scan(
        &mut self,
        generation: u64,
        result: Result<RecordingProvenance, RecordingProvenanceError>,
    ) -> ProvenanceScanOutcome {
        self.provenance.finish(generation, result)
    }

    pub fn sync_snapshot(&mut self, snapshot: RecordingContextSnapshot) {
        self.saved_context = snapshot.context;
        self.locked = snapshot.locked;
        self.recorded_context = snapshot.recorded_context;
        self.recorded_path = snapshot.recorded_context_path;
    }

    pub fn sync_context_and_lock(&mut self, context: RecordingContext, locked: bool) {
        self.saved_context = context;
        self.locked = locked;
    }

    pub fn sync_context(&mut self, context: RecordingContext) {
        self.saved_context = context;
    }

    pub fn sync_lock(&mut self, locked: bool) {
        self.locked = locked;
    }

    pub fn toggle_field(&mut self, field: ContextField) -> bool {
        if !self.editable() {
            return false;
        }
        if self.expanded == Some(field) {
            self.expanded = None;
            self.focus_target = Some(FocusTarget::FieldToggle(field));
        } else {
            self.expanded = Some(field);
            self.issues.retain(|issue| issue.field != field);
            let state = match self.draft.value(field) {
                Some(value) => value.state,
                None => ValueState::Unknown,
            };
            self.focus_target = Some(if state == ValueState::Supplied {
                FocusTarget::FieldInput(field)
            } else {
                FocusTarget::FieldState(field, ValueState::Unknown)
            });
        }
        true
    }

    pub fn set_field_state(&mut self, field: ContextField, state: ValueState) -> bool {
        if !self.editable() {
            return false;
        }
        let Some(value) = self.draft.value_mut(field) else {
            return false;
        };
        value.state = state;
        self.expanded = Some(field);
        self.issues.retain(|issue| issue.field != field);
        if state == ValueState::Supplied {
            self.focus_target = Some(FocusTarget::FieldInput(field));
        }
        self.sync_dirty_state();
        true
    }

    pub fn set_field_unit(&mut self, field: ContextField, unit: ContextUnit) -> bool {
        if !self.editable() {
            return false;
        }
        let ContextField::Quantity(quantity_field) = field else {
            return false;
        };
        if !quantity_field.accepts_unit(unit) {
            return false;
        }
        let Some(value) = self.draft.value_mut(field) else {
            return false;
        };
        value.unit = unit;
        self.sync_dirty_state();
        true
    }

    pub fn set_field_text(&mut self, field: ContextField, text: impl Into<String>) -> bool {
        if !self.editable() {
            return false;
        }
        let text_value = text.into();
        let Some(value) = self.draft.value_mut(field) else {
            return false;
        };
        value.text = text_value.clone();
        if let Some(edit) = self.edits.get_mut(field) {
            edit.replace_text(text_value);
        }
        self.sync_dirty_state();
        true
    }

    pub fn enter_field_value(&mut self, field: ContextField, text: impl Into<String>) -> bool {
        if !self.editable() {
            return false;
        }
        let text_value = text.into();
        let Some(value) = self.draft.value_mut(field) else {
            return false;
        };
        value.state = ValueState::Supplied;
        value.text = text_value.clone();
        if let Some(edit) = self.edits.get_mut(field) {
            edit.replace_text(text_value);
        }
        self.expanded = Some(field);
        self.issues.retain(|issue| issue.field != field);
        self.focus_target = Some(FocusTarget::FieldInput(field));
        self.sync_dirty_state();
        true
    }

    pub fn sync_field_text_from_edit(&mut self, field: ContextField) -> bool {
        if !self.editable() {
            return false;
        }
        let Some(edit) = self.edits.get(field) else {
            return false;
        };
        let text_value = edit.text.clone();
        let Some(value) = self.draft.value_mut(field) else {
            return false;
        };
        value.text = text_value;
        self.sync_dirty_state();
        true
    }

    pub fn set_intent(&mut self, intent: RecordingIntent) -> bool {
        if !self.editable() {
            return false;
        }
        self.draft.intent = intent;
        self.sync_dirty_state();
        true
    }

    pub fn set_loading(&mut self, mode: LoadingMode) -> bool {
        if !self.editable() {
            return false;
        }
        self.draft.loading = mode;
        self.sync_dirty_state();
        true
    }

    pub fn set_calibration(&mut self, status: CalibrationStatus) -> bool {
        if !self.editable() {
            return false;
        }
        self.draft.calibration = status;
        self.sync_dirty_state();
        true
    }

    pub fn request_close(&mut self) -> CloseOutcome {
        if self.close_prompt == ClosePrompt::ConfirmDiscard {
            self.keep_editing();
            return CloseOutcome::ConfirmationDismissed;
        }
        match self.mode {
            RecordingContextMode::Closed => CloseOutcome::Closed,
            RecordingContextMode::Inspector => {
                self.finish_close();
                CloseOutcome::Closed
            }
            RecordingContextMode::Editor => {
                if !self.is_dirty() {
                    self.finish_close();
                    return CloseOutcome::Closed;
                }
                self.close_prompt = ClosePrompt::ConfirmDiscard;
                self.message = DISCARD_PROMPT_MESSAGE.into();
                self.focus_target = Some(FocusTarget::KeepEditing);
                CloseOutcome::AwaitingConfirmation
            }
        }
    }

    pub fn keep_editing(&mut self) {
        self.close_prompt = ClosePrompt::None;
        self.message.clear();
        self.focus_target = Some(FocusTarget::Close);
    }

    pub fn confirm_discard_and_close(&mut self) {
        self.close_prompt = ClosePrompt::None;
        self.finish_close();
    }

    pub fn prepare_save(&mut self) -> Result<RecordingContext, SaveRejection> {
        self.close_prompt = ClosePrompt::None;
        if self.mode != RecordingContextMode::Editor {
            return Err(SaveRejection::NotEditing);
        }
        if self.locked {
            self.message = FROZEN_SAVE_MESSAGE.into();
            return Err(SaveRejection::Frozen);
        }
        if self.saved_context != self.baseline {
            self.message = STALE_BASELINE_MESSAGE.into();
            return Err(SaveRejection::StaleBaseline);
        }
        self.sync_all_edits_into_draft();
        for field in ContextField::ALL {
            let is_supplied = self
                .draft
                .value(field)
                .is_some_and(|value| value.state == ValueState::Supplied);
            if is_supplied
                && self
                    .edits
                    .get(field)
                    .is_some_and(|edit| edit.is_composing())
            {
                self.message = COMPOSING_MESSAGE.into();
                self.expanded = Some(field);
                self.focus_target = Some(FocusTarget::FieldInput(field));
                return Err(SaveRejection::Composing { field });
            }
        }
        match self.draft.context() {
            Ok(context) => {
                self.issues.clear();
                Ok(context)
            }
            Err(issues) => {
                self.record_validation_issues(&issues);
                Err(SaveRejection::Validation(issues))
            }
        }
    }

    pub fn request_save(&mut self) -> SaveAttempt {
        match self.prepare_save() {
            Ok(context) => {
                self.message = "Context save requested. Waiting for confirmation.".into();
                self.save_requests.push(context.clone());
                SaveAttempt::Queued(context)
            }
            Err(rejection) => SaveAttempt::Rejected(rejection),
        }
    }

    pub fn apply_draft(&mut self) -> Result<RecordingContext, SaveRejection> {
        let context = self.prepare_save()?;
        self.commit_saved_context(context.clone());
        Ok(context)
    }

    pub fn commit_saved_context(&mut self, context: RecordingContext) {
        self.baseline = context.clone();
        self.saved_context = context;
        self.issues.clear();
        self.close_prompt = ClosePrompt::None;
        self.message = SAVED_MESSAGE.into();
        self.focus_target = None;
        self.scroll_target = None;
    }

    pub fn fail_save(&mut self, detail: impl std::fmt::Display) {
        self.message = format!(
            "Context was not saved: {detail}. Stop recording, then try Save Context again."
        );
    }

    pub fn display_message(&self) -> String {
        if self.close_prompt == ClosePrompt::ConfirmDiscard {
            return self.message.clone();
        }
        if self.mode == RecordingContextMode::Editor && self.locked {
            return FROZEN_VIEW_MESSAGE.into();
        }
        if self.is_dirty() && (self.message.is_empty() || self.message == SAVED_MESSAGE) {
            return UNSAVED_VIEW_MESSAGE.into();
        }
        self.message.clone()
    }

    pub fn summary(&self) -> EditorSummary {
        let (declaration, detail) = match self.draft.context() {
            Ok(context) => {
                let missing = context.missing_research_context_fields();
                let declaration_value = if context.intent == RecordingIntent::ResearchDeclared {
                    if missing.is_empty() {
                        "All context fields are accounted for.".to_string()
                    } else {
                        format!("{} context values are still unknown.", missing.len())
                    }
                } else {
                    "Bench capture. Unknown values are allowed.".to_string()
                };
                (declaration_value, completeness(&context))
            }
            Err(issues) => {
                let count = issues.len();
                let field_suffix = if count == 1 { "" } else { "s" };
                let need_suffix = if count == 1 { "s" } else { "" };
                (
                    format!(
                        "{count} marked field{field_suffix} need{need_suffix} correction before saving."
                    ),
                    "Correct the marked fields. Unknown and Not applicable remain valid choices."
                        .to_string(),
                )
            }
        };
        let items = vec![
            EditorSummaryItem {
                label: "Recording intent",
                value: intent_label(self.draft.intent).to_string(),
            },
            EditorSummaryItem {
                label: "Operator declaration",
                value: declaration,
            },
            EditorSummaryItem {
                label: "Calibration",
                value: calibration_label(self.draft.calibration).to_string(),
            },
        ];
        let aria = items
            .iter()
            .map(|item| format!("{}: {}", item.label, item.value))
            .chain(std::iter::once(detail.clone()))
            .collect::<Vec<_>>()
            .join(". ");
        EditorSummary {
            items,
            detail,
            aria,
        }
    }

    pub fn recording_path(&self) -> Option<String> {
        match self.mode {
            RecordingContextMode::Inspector => match self.provenance.provenance() {
                Some(provenance) => Some(provenance.path.display().to_string()),
                None => self
                    .provenance
                    .load_state()
                    .path()
                    .map(|path| path.display().to_string()),
            },
            RecordingContextMode::Editor => self.recorded_path.clone(),
            RecordingContextMode::Closed => None,
        }
    }

    pub fn evidence_sections(&self, bounded: bool) -> Vec<EvidenceSection> {
        match self.mode {
            RecordingContextMode::Inspector => match self.provenance.provenance() {
                Some(provenance) => inspection_sections(provenance, bounded),
                None => Vec::new(),
            },
            RecordingContextMode::Editor => admitted_sections(
                self.recorded_path.as_deref(),
                self.recorded_context.as_ref(),
            ),
            RecordingContextMode::Closed => Vec::new(),
        }
    }

    pub fn provenance_text(&self) -> String {
        evidence_text(&self.evidence_sections(false))
    }

    pub fn copy_path(&mut self) -> Option<String> {
        match self.recording_path() {
            Some(path) => {
                self.message = "Recording path copied.".into();
                self.copy_outbox.push(CopyRequest {
                    kind: CopyKind::Path,
                    text: path.clone(),
                });
                Some(path)
            }
            None => {
                self.message = "No recording path is available to copy.".into();
                None
            }
        }
    }

    pub fn copy_provenance(&mut self) -> Option<String> {
        let provenance_text = self.provenance_text();
        if provenance_text.is_empty() {
            self.message = "No provenance evidence is available to copy.".into();
            return None;
        }
        self.message = "Provenance copied.".into();
        self.copy_outbox.push(CopyRequest {
            kind: CopyKind::Provenance,
            text: provenance_text.clone(),
        });
        Some(provenance_text)
    }

    fn sync_all_edits_into_draft(&mut self) {
        for field in ContextField::ALL {
            let Some(edit) = self.edits.get(field) else {
                continue;
            };
            let text_value = edit.text.clone();
            if let Some(value) = self.draft.value_mut(field) {
                value.text = text_value;
            }
        }
    }

    fn sync_dirty_state(&mut self) {
        if !self.is_dirty() {
            if self.close_prompt == ClosePrompt::ConfirmDiscard {
                self.close_prompt = ClosePrompt::None;
                if self.message == DISCARD_PROMPT_MESSAGE {
                    self.message.clear();
                }
            }
        }
    }

    fn record_validation_issues(&mut self, issues: &[FieldIssue]) {
        self.issues = issues.to_vec();
        self.message = VALIDATION_MESSAGE.into();
        if let Some(first) = issues.first() {
            let first_field = first.field;
            self.expanded = Some(first_field);
            self.scroll_target = Some(EditorAnchor::Field(first_field));
            let is_supplied = self
                .draft
                .value(first_field)
                .is_some_and(|value| value.state == ValueState::Supplied);
            self.focus_target = Some(if is_supplied {
                FocusTarget::FieldInput(first_field)
            } else {
                FocusTarget::FieldState(first_field, ValueState::Supplied)
            });
        }
    }

    fn clear_editor_view_state(&mut self) {
        self.issues.clear();
        self.expanded = None;
        self.close_prompt = ClosePrompt::None;
        self.message.clear();
        self.focus_target = None;
        self.scroll_target = None;
    }

    fn finish_close(&mut self) {
        self.mode = RecordingContextMode::Closed;
        self.issues.clear();
        self.expanded = None;
        self.close_prompt = ClosePrompt::None;
        self.message.clear();
        self.focus_target = None;
        self.scroll_target = None;
        self.draft = ContextDraft::new(&self.baseline);
        self.edits = FieldEdits::from_draft(&self.draft);
        self.provenance.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rune_app::recording_context::evidence::{
        CompletionEvidence, ProvenanceNotice, SectionId, ValidationEvidence,
    };
    use crate::rune_app::recording_context::provenance::RecordingProvenanceError;
    use native_stream_types::recording_context::{
        ContextQuantity, ContextValue, MissingResearchField, QuantityField, TextField,
    };

    fn provenance_fixture(path: &str) -> RecordingProvenance {
        RecordingProvenance {
            path: PathBuf::from(path),
            ..Default::default()
        }
    }

    #[test]
    fn editor_save_preserves_unknown_and_explicit_not_applicable()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut state = RecordingContextState::default();
        assert_eq!(state.mode(), RecordingContextMode::Closed);
        state.open_editor(RecordingContext::default());
        assert!(state.is_editor());
        assert!(!state.is_dirty());
        assert!(state.set_field_state(
            ContextField::Quantity(QuantityField::ContactForce),
            ValueState::NotApplicable
        ));
        assert!(state.is_dirty());
        let saved = state.apply_draft()?;
        assert_eq!(saved.contact_force, ContextValue::NotApplicable);
        assert_eq!(saved.contact_timing, ContextValue::Unknown);
        assert_eq!(state.baseline(), &saved);
        assert_eq!(state.saved_context(), &saved);
        assert!(!state.is_dirty());
        assert_eq!(state.message(), "Context saved for the next recording.");
        let missing = saved.missing_research_context_fields();
        assert!(
            !missing.contains(&MissingResearchField::Context(ContextField::Quantity(
                QuantityField::ContactForce
            )))
        );
        assert!(
            missing.contains(&MissingResearchField::Context(ContextField::Quantity(
                QuantityField::ContactTiming
            )))
        );
        Ok(())
    }

    #[test]
    fn validation_collects_numeric_unit_and_hash_failures_and_recovers()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut state = RecordingContextState::default();
        state.open_editor(RecordingContext::default());
        assert!(
            state.enter_field_value(ContextField::Quantity(QuantityField::ContactForce), "NaN")
        );
        assert!(
            state.enter_field_value(ContextField::Quantity(QuantityField::ContactTiming), "-1")
        );
        assert!(state.set_field_unit(
            ContextField::Quantity(QuantityField::ContactTiming),
            ContextUnit::Seconds
        ));
        assert!(
            state.enter_field_value(ContextField::Text(TextField::ProfileSha256), "not-a-hash")
        );
        let rejection = state
            .apply_draft()
            .err()
            .ok_or("invalid draft must be rejected")?;
        let issues = match &rejection {
            SaveRejection::Validation(issues) => issues,
            _ => {
                return Err(Box::new(std::io::Error::other(
                    "expected validation rejection",
                )));
            }
        };
        assert_eq!(
            issues.iter().map(|issue| issue.field).collect::<Vec<_>>(),
            [
                ContextField::Quantity(QuantityField::ContactForce),
                ContextField::Quantity(QuantityField::ContactTiming),
                ContextField::Text(TextField::ProfileSha256)
            ]
        );
        assert!(issues.iter().all(|issue| {
            issue
                .message()
                .ends_with(". Correct this value, or choose Unknown or Not applicable.")
        }));
        assert_eq!(state.issues().len(), 3);
        assert_eq!(
            state.expanded(),
            Some(ContextField::Quantity(QuantityField::ContactForce))
        );
        assert_eq!(
            state.focus_target(),
            Some(FocusTarget::FieldInput(ContextField::Quantity(
                QuantityField::ContactForce
            )))
        );
        assert_eq!(
            state.scroll_target(),
            Some(EditorAnchor::Field(ContextField::Quantity(
                QuantityField::ContactForce
            )))
        );
        assert_eq!(
            state.message(),
            "Context was not saved. Correct the marked fields."
        );
        assert_eq!(state.baseline(), &RecordingContext::default());
        assert!(state.is_dirty());
        assert!(
            state.enter_field_value(ContextField::Quantity(QuantityField::ContactForce), "4.2")
        );
        assert!(state.set_field_unit(
            ContextField::Quantity(QuantityField::ContactForce),
            ContextUnit::RawCounts
        ));
        assert!(state.enter_field_value(ContextField::Quantity(QuantityField::ContactTiming), "1"));
        assert!(state.set_field_state(
            ContextField::Text(TextField::ProfileSha256),
            ValueState::Unknown
        ));
        let saved = state.apply_draft()?;
        assert_eq!(
            saved.contact_force,
            ContextValue::Known(ContextQuantity {
                value: 4.2,
                unit: ContextUnit::RawCounts
            })
        );
        assert!(state.issues().is_empty());
        assert!(!state.is_dirty());
        Ok(())
    }

    #[test]
    fn calibration_requires_reference_and_issues_are_typed_alongside_field_errors()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut state = RecordingContextState::default();
        state.open_editor(RecordingContext::default());
        assert!(state.set_calibration(CalibrationStatus::OperatorDeclaredCalibrated));
        assert!(state.enter_field_value(
            ContextField::Quantity(QuantityField::ContactForce),
            "not-a-number"
        ));
        let rejection = state
            .apply_draft()
            .err()
            .ok_or("invalid calibration draft must be rejected")?;
        let issues = match &rejection {
            SaveRejection::Validation(issues) => issues,
            _ => {
                return Err(Box::new(std::io::Error::other(
                    "expected validation rejection",
                )));
            }
        };
        assert_eq!(
            issues.iter().map(|issue| issue.field).collect::<Vec<_>>(),
            [
                ContextField::Quantity(QuantityField::ContactForce),
                ContextField::Text(TextField::CalibrationReference)
            ]
        );
        let reference_issue = state
            .issue_for(ContextField::Text(TextField::CalibrationReference))
            .ok_or("calibration reference issue")?;
        assert_eq!(
            reference_issue.kind,
            crate::rune_app::recording_context::model::FieldIssueKind::Context(
                native_stream_types::recording_context::RecordingContextError::MissingCalibrationReference
            )
        );
        assert_eq!(
            reference_issue.message(),
            "Supply the calibration reference, or change calibration status to Unknown, Not applicable or Uncalibrated."
        );
        assert!(state.enter_field_value(
            ContextField::Text(TextField::CalibrationReference),
            "calibration-record-17"
        ));
        assert!(state.set_field_state(
            ContextField::Quantity(QuantityField::ContactForce),
            ValueState::Unknown
        ));
        let saved = state.apply_draft()?;
        assert_eq!(
            saved.calibration_status,
            CalibrationStatus::OperatorDeclaredCalibrated
        );
        assert_eq!(
            saved.calibration_reference,
            ContextValue::Known("calibration-record-17".into())
        );
        Ok(())
    }

    #[test]
    fn dirty_close_requires_confirmation_and_keep_editing_preserves_draft()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut state = RecordingContextState::default();
        state.open_editor(RecordingContext::default());
        assert_eq!(state.request_close(), CloseOutcome::Closed);
        assert_eq!(state.mode(), RecordingContextMode::Closed);
        state.open_editor(RecordingContext::default());
        assert!(state.set_loading(LoadingMode::Pressure));
        assert!(state.is_dirty());
        assert_eq!(state.request_close(), CloseOutcome::AwaitingConfirmation);
        assert_eq!(state.close_prompt(), ClosePrompt::ConfirmDiscard);
        assert_eq!(
            state.display_message(),
            "Discard unsaved edits and close this window? Saved context is unchanged."
        );
        assert_eq!(state.focus_target(), Some(FocusTarget::KeepEditing));
        state.keep_editing();
        assert_eq!(state.close_prompt(), ClosePrompt::None);
        assert_eq!(state.focus_target(), Some(FocusTarget::Close));
        assert!(state.is_editor());
        assert!(state.is_dirty());
        assert_eq!(state.request_close(), CloseOutcome::AwaitingConfirmation);
        assert_eq!(state.request_close(), CloseOutcome::ConfirmationDismissed);
        assert_eq!(state.close_prompt(), ClosePrompt::None);
        assert_eq!(state.request_close(), CloseOutcome::AwaitingConfirmation);
        state.confirm_discard_and_close();
        assert_eq!(state.mode(), RecordingContextMode::Closed);
        assert_eq!(state.close_prompt(), ClosePrompt::None);
        state.open_editor(RecordingContext::default());
        assert_eq!(state.draft().loading, LoadingMode::Unknown);
        assert!(!state.is_dirty());
        Ok(())
    }

    #[test]
    fn frozen_lock_blocks_edits_and_retains_unsaved_draft_until_unlock()
    -> Result<(), Box<dyn std::error::Error>> {
        let saved = RecordingContext {
            skin_sample: ContextValue::Known("saved sample".into()),
            ..Default::default()
        };
        let mut state = RecordingContextState::default();
        state.open_editor(saved.clone());
        assert!(
            state.enter_field_value(ContextField::Text(TextField::SkinSample), "unsaved sample")
        );
        state.sync_snapshot(RecordingContextSnapshot {
            context: saved.clone(),
            locked: true,
            recorded_context: Some(saved.clone()),
            recorded_context_path: Some("/records/frozen.mcap".into()),
        });
        assert!(state.locked());
        assert!(state.editor_locked());
        assert!(!state.editable());
        assert!(!state.set_intent(RecordingIntent::ResearchDeclared));
        assert!(!state.set_field_text(ContextField::Text(TextField::SkinSample), "blocked"));
        assert_eq!(
            state
                .draft()
                .value(ContextField::Text(TextField::SkinSample))
                .map(|value| value.text.as_str()),
            Some("unsaved sample")
        );
        assert_eq!(state.prepare_save().err(), Some(SaveRejection::Frozen));
        assert_eq!(
            state.message(),
            "Context is frozen for this recording. Stop recording before saving edits."
        );
        assert_eq!(
            state.display_message(),
            "Recording context is frozen. Stop recording to edit. Unsaved edits are retained."
        );
        let sections = state.evidence_sections(true);
        let declaration = sections
            .iter()
            .find(|section| section.id == SectionId::Declaration)
            .ok_or("declaration section")?;
        assert!(
            declaration
                .rows
                .iter()
                .any(|row| { row.label == "Skin sample" && row.value == "saved sample" })
        );
        let file = sections
            .iter()
            .find(|section| section.id == SectionId::File)
            .ok_or("file section")?;
        assert!(file.rows.iter().any(|row| {
            row.label == "Recording destination" && row.value == "/records/frozen.mcap"
        }));
        assert_eq!(state.recorded_context(), Some(&saved));
        state.sync_snapshot(RecordingContextSnapshot {
            context: saved.clone(),
            locked: false,
            recorded_context: Some(saved.clone()),
            recorded_context_path: Some("/records/frozen.mcap".into()),
        });
        assert!(state.editable());
        assert!(state.is_dirty());
        let saved_unsaved = state.apply_draft()?;
        assert_eq!(
            saved_unsaved.skin_sample,
            ContextValue::Known("unsaved sample".into())
        );
        assert_eq!(state.recorded_context(), Some(&saved));
        assert_eq!(state.baseline(), &saved_unsaved);
        Ok(())
    }

    #[test]
    fn stale_baseline_rejects_save_until_editor_reopens() -> Result<(), Box<dyn std::error::Error>>
    {
        let opened = RecordingContext {
            skin_sample: ContextValue::Known("opened".into()),
            ..Default::default()
        };
        let mut state = RecordingContextState::default();
        state.open_editor(opened.clone());
        assert!(state.enter_field_value(ContextField::Text(TextField::SkinSample), "local edit"));
        let changed_elsewhere = RecordingContext {
            skin_sample: ContextValue::Known("changed elsewhere".into()),
            ..Default::default()
        };
        state.sync_context(changed_elsewhere.clone());
        assert_eq!(
            state.prepare_save().err(),
            Some(SaveRejection::StaleBaseline)
        );
        assert_eq!(
            state.message(),
            "Saved context changed in another window. Close and reopen this editor before saving."
        );
        assert_eq!(state.baseline(), &opened);
        state.open_editor(changed_elsewhere.clone());
        assert!(!state.is_dirty());
        assert!(
            state.enter_field_value(ContextField::Text(TextField::SkinSample), "reopened edit")
        );
        state.apply_draft()?;
        assert_eq!(
            state.saved_context().skin_sample,
            ContextValue::Known("reopened edit".into())
        );
        Ok(())
    }

    #[test]
    fn save_outbox_is_transactional_until_supervisor_confirmation()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut state = RecordingContextState::default();
        state.open_editor(RecordingContext::default());
        assert!(
            state.enter_field_value(ContextField::Text(TextField::SkinSample), "queued sample")
        );
        let context = match state.request_save() {
            SaveAttempt::Queued(context) => context,
            SaveAttempt::Rejected(_) => {
                return Err(Box::new(std::io::Error::other("expected queued save")));
            }
        };
        assert_eq!(state.baseline(), &RecordingContext::default());
        assert_eq!(state.pending_save_requests().len(), 1);
        assert_eq!(
            state.message(),
            "Context save requested. Waiting for confirmation."
        );
        state.fail_save("recorder busy");
        assert_eq!(
            state.message(),
            "Context was not saved: recorder busy. Stop recording, then try Save Context again."
        );
        assert_eq!(state.baseline(), &RecordingContext::default());
        assert!(state.is_dirty());
        state.commit_saved_context(context.clone());
        assert_eq!(state.baseline(), &context);
        assert_eq!(state.saved_context(), &context);
        assert!(!state.is_dirty());
        assert_eq!(state.message(), "Context saved for the next recording.");
        assert_eq!(state.take_save_requests(), vec![context]);
        assert!(state.pending_save_requests().is_empty());
        Ok(())
    }

    #[test]
    fn inspector_copy_actions_record_full_outbox_and_legacy_evidence()
    -> Result<(), Box<dyn std::error::Error>> {
        let provenance = RecordingProvenance {
            path: PathBuf::from("/records/run.mcap"),
            context: Some(RecordingContext {
                skin_sample: ContextValue::Known("recorded sample".into()),
                ..Default::default()
            }),
            configuration: None,
            validation: ValidationEvidence {
                completion: Some(CompletionEvidence::LegacyUnknown),
                completion_detail: Some("legacy_unknown".into()),
                event_count: Some(128),
                trigger_count: Some(16),
                source_sha256: Some("c".repeat(64)),
                capabilities: None,
            },
            notices: vec![
                ProvenanceNotice::legacy("Loading mode", "Pressure"),
                ProvenanceNotice::inspection("Configuration packet unavailable"),
            ],
        };
        let mut state = RecordingContextState::default();
        state.open_inspector(provenance);
        assert_eq!(state.recording_path().as_deref(), Some("/records/run.mcap"));
        let copied_path = state.copy_path().ok_or("path copy")?;
        assert_eq!(copied_path, "/records/run.mcap");
        assert_eq!(state.message(), "Recording path copied.");
        let copied_provenance = state.copy_provenance().ok_or("provenance copy")?;
        assert!(copied_provenance.contains("/records/run.mcap"));
        assert!(copied_provenance.contains("recorded sample"));
        assert!(copied_provenance.contains("Completion markers unavailable"));
        assert!(copied_provenance.contains("Legacy declarations"));
        assert!(copied_provenance.contains("128 events and 16 trigger edges"));
        assert!(copied_provenance.contains("Configuration packet unavailable"));
        let outbox = state.take_copy_outbox();
        assert_eq!(outbox.len(), 2);
        assert_eq!(outbox.first().map(|item| item.kind), Some(CopyKind::Path));
        assert_eq!(
            outbox.get(1).map(|item| item.kind),
            Some(CopyKind::Provenance)
        );
        assert_eq!(
            outbox.get(1).map(|item| item.text.as_str()),
            Some(copied_provenance.as_str())
        );
        assert!(state.take_copy_outbox().is_empty());
        Ok(())
    }

    #[test]
    fn provenance_scan_generation_fences_stale_and_cancelled_results()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut state = RecordingContextState::default();
        let first = state.open_inspector_for_path(PathBuf::from("first.mcap"));
        assert!(state.is_inspector());
        assert!(matches!(
            state.provenance_load_state(),
            ProvenanceLoadState::Loading { generation, .. } if *generation == first.generation()
        ));
        let second = state.start_provenance_scan(PathBuf::from("second.mcap"));
        assert!(first.is_cancelled());
        assert_eq!(
            state.finish_provenance_scan(first.generation(), Ok(provenance_fixture("first.mcap"))),
            ProvenanceScanOutcome::StaleGeneration
        );
        assert!(state.provenance().is_none());
        assert_eq!(
            state
                .finish_provenance_scan(second.generation(), Ok(provenance_fixture("second.mcap"))),
            ProvenanceScanOutcome::Applied
        );
        assert_eq!(
            state.provenance().map(|provenance| provenance.path.clone()),
            Some(PathBuf::from("second.mcap"))
        );
        let third = state.open_inspector_for_path(PathBuf::from("third.mcap"));
        assert_eq!(state.cancel_provenance_scan(), Some(third.generation()));
        assert!(matches!(
            state.provenance_load_state(),
            ProvenanceLoadState::Cancelled { .. }
        ));
        assert_eq!(
            state.finish_provenance_scan(third.generation(), Ok(provenance_fixture("third.mcap"))),
            ProvenanceScanOutcome::Cancelled
        );
        assert!(state.provenance().is_none());
        let fourth = state.open_inspector_for_path(PathBuf::from("fourth.mcap"));
        assert_eq!(
            state.finish_provenance_scan(
                fourth.generation(),
                Err(RecordingProvenanceError::NotMcap)
            ),
            ProvenanceScanOutcome::Applied
        );
        assert!(matches!(
            state.provenance_error(),
            Some(RecordingProvenanceError::NotMcap)
        ));
        assert!(matches!(
            state.provenance_load_state(),
            ProvenanceLoadState::Failed { .. }
        ));
        Ok(())
    }

    #[test]
    fn snapshot_sync_and_inspector_close_clear_transient_state()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut state = RecordingContextState::default();
        state.open_inspector(provenance_fixture("/records/done.mcap"));
        assert!(state.locked());
        assert_eq!(state.copy_path().as_deref(), Some("/records/done.mcap"));
        assert_eq!(state.request_close(), CloseOutcome::Closed);
        assert_eq!(state.mode(), RecordingContextMode::Closed);
        assert!(state.provenance().is_none());
        assert!(state.recording_path().is_none());
        let context = RecordingContext {
            loading_mode: LoadingMode::Shear,
            ..Default::default()
        };
        state.sync_context_and_lock(context.clone(), true);
        assert_eq!(state.saved_context(), &context);
        assert!(state.locked());
        Ok(())
    }
}
