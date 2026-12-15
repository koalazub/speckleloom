use crate::capture_protocol::configuration::{Biases, ConfigurationState, DeviceCapabilities};
use crate::capture_protocol::wire;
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
use native_stream_types::recording_context::{
    CalibrationStatus, ContextQuantity, ContextUnit, ContextValue, LoadingMode, RecordingContext,
    RecordingIntent,
};
use std::path::PathBuf;

use crate::context_text_input::ContextTextInput;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NoticeCategory {
    Configuration,
    LegacyDeclaration,
    #[default]
    Inspection,
}

impl NoticeCategory {
    fn title(self) -> &'static str {
        match self {
            Self::Configuration => "Configuration provenance",
            Self::LegacyDeclaration => "Legacy declarations",
            Self::Inspection => "Inspection notes",
        }
    }

    fn summary(self) -> &'static str {
        match self {
            Self::Configuration => "Metadata written alongside the typed configuration evidence.",
            Self::LegacyDeclaration => {
                "Declared by an older recorder. These entries are not typed operator context."
            }
            Self::Inspection => "Additional notes produced while reading the recording.",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Configuration => "configuration-provenance",
            Self::LegacyDeclaration => "legacy-declarations",
            Self::Inspection => "inspection-notes",
        }
    }

    const ORDER: [NoticeCategory; 3] = [
        NoticeCategory::Configuration,
        NoticeCategory::LegacyDeclaration,
        NoticeCategory::Inspection,
    ];
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProvenanceNotice {
    pub category: NoticeCategory,
    pub label: String,
    pub text: String,
}

impl ProvenanceNotice {
    pub fn configuration(label: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            category: NoticeCategory::Configuration,
            label: label.into(),
            text: text.into(),
        }
    }

    pub fn legacy(label: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            category: NoticeCategory::LegacyDeclaration,
            label: label.into(),
            text: text.into(),
        }
    }

    pub fn inspection(text: impl Into<String>) -> Self {
        Self {
            category: NoticeCategory::Inspection,
            label: "Inspection note".into(),
            text: text.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompletionEvidence {
    Verified,
    LegacyUnknown,
}

impl CompletionEvidence {
    fn label(self) -> &'static str {
        match self {
            Self::Verified => "Completion markers verified",
            Self::LegacyUnknown => "Completion markers unavailable",
        }
    }

    fn detail(self) -> &'static str {
        match self {
            Self::Verified => {
                "The recorder wrote completion markers and the decoded event count matches them."
            }
            Self::LegacyUnknown => {
                "The file predates completion markers, so acquisition completion and a declared event count are unknown."
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ValidationEvidence {
    pub completion: Option<CompletionEvidence>,
    pub completion_detail: Option<String>,
    pub event_count: Option<u64>,
    pub trigger_count: Option<u64>,
    pub source_sha256: Option<String>,
    pub capabilities: Option<DeviceCapabilities>,
}

#[derive(Clone, Debug)]
pub struct RecordingProvenance {
    pub path: PathBuf,
    pub context: Option<RecordingContext>,
    pub configuration: Option<ConfigurationState>,
    pub validation: ValidationEvidence,
    pub notices: Vec<ProvenanceNotice>,
}

const MAX_NOTICE_ROWS: usize = 16;
const MAX_NOTICE_CHARACTERS: usize = 512;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SectionId {
    File,
    Declaration,
    Configuration,
    Validation,
    Notices(NoticeCategory),
}

impl SectionId {
    fn key(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Declaration => "declaration",
            Self::Configuration => "configuration",
            Self::Validation => "validation",
            Self::Notices(category) => category.key(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct EvidenceRow {
    label: String,
    value: String,
    detail: Option<String>,
    monospace: bool,
}

impl EvidenceRow {
    fn new(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            detail: None,
            monospace: false,
        }
    }

    fn detailed(
        label: impl Into<String>,
        value: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            detail: Some(detail.into()),
            ..Self::new(label, value)
        }
    }

    fn technical(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            monospace: true,
            ..Self::new(label, value)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BiasRow {
    name: &'static str,
    register: &'static str,
    requested: i16,
    applied: Option<i16>,
    current: Option<i16>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BiasEvidence {
    applied_header: String,
    current_header: String,
    rows: Vec<BiasRow>,
    note: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct EvidenceSection {
    id: SectionId,
    title: &'static str,
    summary: Option<String>,
    rows: Vec<EvidenceRow>,
    bias: Option<BiasEvidence>,
}

impl EvidenceSection {
    fn new(id: SectionId, title: &'static str, summary: impl Into<String>) -> Self {
        Self {
            id,
            title,
            summary: Some(summary.into()),
            rows: Vec::new(),
            bias: None,
        }
    }

    fn row(mut self, row: EvidenceRow) -> Self {
        self.rows.push(row);
        self
    }

    fn bias(mut self, bias: BiasEvidence) -> Self {
        self.bias = Some(bias);
        self
    }
}

fn evidence_text(sections: &[EvidenceSection]) -> String {
    sections
        .iter()
        .map(|section| {
            let mut lines = vec![section.title.to_string()];
            if let Some(summary) = &section.summary {
                lines.push(summary.clone());
            }
            for row in &section.rows {
                lines.push(format!("{}: {}", row.label, row.value));
                if let Some(detail) = &row.detail {
                    lines.push(format!("  {detail}"));
                }
            }
            if let Some(bias) = &section.bias {
                lines.push(format!(
                    "Bias register comparison: Requested | {} | {}",
                    bias.applied_header, bias.current_header
                ));
                for row in &bias.rows {
                    lines.push(format!(
                        "{} ({}): Requested {} | Applied {} | Current {}",
                        row.name,
                        row.register,
                        row.requested,
                        bias_cell(row.applied),
                        bias_cell(row.current)
                    ));
                }
                lines.push(bias.note.clone());
            }
            lines.join("\n")
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn bias_cell(value: Option<i16>) -> String {
    value
        .map(|value| value.to_string())
        .unwrap_or_else(|| "Not recorded".into())
}

fn bounded_notice_text(text: &str) -> String {
    if text.chars().count() > MAX_NOTICE_CHARACTERS {
        format!(
            "{}… Copy provenance for the full text.",
            text.chars().take(MAX_NOTICE_CHARACTERS).collect::<String>()
        )
    } else {
        text.to_string()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Skin,
    Drift,
    Force,
    Timing,
    Calibration,
    Reference,
    Rig,
    Profile,
    Hash,
}

const FIELDS: [Field; 9] = [
    Field::Skin,
    Field::Drift,
    Field::Force,
    Field::Timing,
    Field::Calibration,
    Field::Reference,
    Field::Rig,
    Field::Profile,
    Field::Hash,
];

impl Field {
    fn key(self) -> &'static str {
        match self {
            Self::Skin => "skin_sample",
            Self::Drift => "drift_rate",
            Self::Force => "contact_force",
            Self::Timing => "contact_timing",
            Self::Calibration => "calibration_reference",
            Self::Reference => "reference_channel",
            Self::Rig => "rig_identity",
            Self::Profile => "profile_identity",
            Self::Hash => "profile_sha256",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Skin => "Skin sample",
            Self::Drift => "Commanded drift rate",
            Self::Force => "Contact-force setting",
            Self::Timing => "Contact-timing setting",
            Self::Calibration => "Calibration reference",
            Self::Reference => "Reference channel",
            Self::Rig => "Rig identity",
            Self::Profile => "Profile identity",
            Self::Hash => "Profile SHA-256",
        }
    }

    fn help(self) -> &'static str {
        match self {
            Self::Skin => "Identify the sample used. Keep Unknown if it has not been identified.",
            Self::Drift => {
                "Commanded setting, not measured drift. Choose a unit when supplying a number."
            }
            Self::Force => "Commanded setting. Raw counts do not establish calibrated force.",
            Self::Timing => {
                "Nonnegative commanded timing. This does not replace recorded sensor-clock trigger edges."
            }
            Self::Calibration => {
                "Identify the calibration record. Required for operator-declared calibration."
            }
            Self::Reference => {
                "Identify the timing channel. Mark Not applicable when no contact or channel applies."
            }
            Self::Rig => "Identify the rig configuration used for this recording.",
            Self::Profile => "Identify the schedule or profile used. Include its path if known.",
            Self::Hash => {
                "Supply the profile's 64-character lowercase SHA-256. No hash is inferred from its name."
            }
        }
    }

    fn units(self) -> &'static [ContextUnit] {
        match self {
            Self::Drift => &[
                ContextUnit::MicrometersPerSecond,
                ContextUnit::MillimetersPerSecond,
                ContextUnit::NewtonsPerSecond,
            ],
            Self::Force => &[
                ContextUnit::Newtons,
                ContextUnit::Millinewtons,
                ContextUnit::RawCounts,
            ],
            Self::Timing => &[
                ContextUnit::Seconds,
                ContextUnit::Milliseconds,
                ContextUnit::Microseconds,
            ],
            _ => &[],
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Skin => 0,
            Self::Drift => 1,
            Self::Force => 2,
            Self::Timing => 3,
            Self::Calibration => 4,
            Self::Reference => 5,
            Self::Rig => 6,
            Self::Profile => 7,
            Self::Hash => 8,
        }
    }

    fn unknown_reason(self) -> &'static str {
        match self {
            Self::Skin => "No sample identity was declared.",
            Self::Drift => "No commanded drift rate was declared.",
            Self::Force => "No commanded contact-force setting was declared.",
            Self::Timing => "No commanded contact-timing setting was declared.",
            Self::Calibration => "No calibration record was identified.",
            Self::Reference => "No reference timing channel was declared.",
            Self::Rig => "No rig identity was declared.",
            Self::Profile => "No profile identity was declared.",
            Self::Hash => "No profile SHA-256 was declared.",
        }
    }

    fn not_applicable_reason(self) -> &'static str {
        match self {
            Self::Skin => "The operator marked sample identity as not applicable.",
            Self::Drift => "The operator marked commanded drift as not applicable.",
            Self::Force => "The operator marked contact force as not applicable.",
            Self::Timing => "The operator marked contact timing as not applicable.",
            Self::Calibration => "The operator marked calibration reference as not applicable.",
            Self::Reference => "The operator marked reference channel as not applicable.",
            Self::Rig => "The operator marked rig identity as not applicable.",
            Self::Profile => "The operator marked profile identity as not applicable.",
            Self::Hash => "The operator marked the profile hash as not applicable.",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ValueState {
    Unknown,
    NotApplicable,
    Supplied,
}

impl ValueState {
    fn label(self) -> &'static str {
        match self {
            Self::Unknown => "Unknown",
            Self::NotApplicable => "Not applicable",
            Self::Supplied => "Known",
        }
    }

    fn from_value<T>(value: &ContextValue<T>) -> Self {
        match value {
            ContextValue::Unknown => Self::Unknown,
            ContextValue::NotApplicable => Self::NotApplicable,
            ContextValue::Known(_) => Self::Supplied,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Anchor {
    Summary,
    Intent,
    Loading,
    Calibration,
    Field(Field),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChoiceGroup {
    Intent,
    Loading,
    Calibration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChoiceAction {
    Intent(RecordingIntent),
    Loading(LoadingMode),
    Calibration(CalibrationStatus),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditorBlock {
    Summary,
    Heading(&'static str),
    Choice(ChoiceGroup),
    Field(Field),
    Note,
}

impl EditorBlock {
    fn anchor(self) -> Option<Anchor> {
        match self {
            Self::Summary => Some(Anchor::Summary),
            Self::Heading(_) | Self::Note => None,
            Self::Choice(ChoiceGroup::Intent) => Some(Anchor::Intent),
            Self::Choice(ChoiceGroup::Loading) => Some(Anchor::Loading),
            Self::Choice(ChoiceGroup::Calibration) => Some(Anchor::Calibration),
            Self::Field(field) => Some(Anchor::Field(field)),
        }
    }
}

const EDITOR_BLOCKS: [EditorBlock; 18] = [
    EditorBlock::Summary,
    EditorBlock::Heading("Intent and sample"),
    EditorBlock::Choice(ChoiceGroup::Intent),
    EditorBlock::Choice(ChoiceGroup::Loading),
    EditorBlock::Field(Field::Skin),
    EditorBlock::Heading("Commanded settings"),
    EditorBlock::Field(Field::Drift),
    EditorBlock::Field(Field::Force),
    EditorBlock::Field(Field::Timing),
    EditorBlock::Heading("Calibration and reference"),
    EditorBlock::Choice(ChoiceGroup::Calibration),
    EditorBlock::Field(Field::Calibration),
    EditorBlock::Field(Field::Reference),
    EditorBlock::Heading("Rig and profile"),
    EditorBlock::Field(Field::Rig),
    EditorBlock::Field(Field::Profile),
    EditorBlock::Field(Field::Hash),
    EditorBlock::Note,
];

fn anchor_index(anchor: Anchor) -> Option<usize> {
    EDITOR_BLOCKS
        .iter()
        .position(|block| block.anchor() == Some(anchor))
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

#[derive(Clone, Debug)]
struct DraftValue {
    state: ValueState,
    text: String,
    unit: ContextUnit,
}

#[derive(Clone, Debug)]
struct ContextDraft {
    intent: RecordingIntent,
    loading: LoadingMode,
    calibration: CalibrationStatus,
    values: Vec<DraftValue>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FieldIssue {
    field: Field,
    message: String,
}

impl ContextDraft {
    fn new(context: &RecordingContext) -> Self {
        let values = FIELDS
            .into_iter()
            .map(|field| {
                let quantity = match field {
                    Field::Drift => Some(&context.drift_rate),
                    Field::Force => Some(&context.contact_force),
                    Field::Timing => Some(&context.contact_timing),
                    _ => None,
                };
                if let Some(value) = quantity {
                    let (text, unit) = match value {
                        ContextValue::Known(value) => (value.value.to_string(), value.unit),
                        _ => (String::new(), ContextUnit::Unspecified),
                    };
                    DraftValue {
                        state: ValueState::from_value(value),
                        text,
                        unit,
                    }
                } else {
                    let value = match field {
                        Field::Skin => &context.skin_sample,
                        Field::Calibration => &context.calibration_reference,
                        Field::Reference => &context.reference_channel,
                        Field::Rig => &context.rig_identity,
                        Field::Profile => &context.profile_identity,
                        Field::Hash => &context.profile_sha256,
                        _ => unreachable!(),
                    };
                    DraftValue {
                        state: ValueState::from_value(value),
                        text: match value {
                            ContextValue::Known(value) => value.clone(),
                            _ => String::new(),
                        },
                        unit: ContextUnit::Unspecified,
                    }
                }
            })
            .collect();
        Self {
            intent: context.intent,
            loading: context.loading_mode,
            calibration: context.calibration_status,
            values,
        }
    }

    fn context(&self) -> Result<RecordingContext, Vec<FieldIssue>> {
        let mut context = RecordingContext {
            intent: self.intent,
            loading_mode: self.loading,
            calibration_status: self.calibration,
            ..Default::default()
        };
        let mut issues = Vec::new();
        for field in FIELDS {
            let value = &self.values[field.index()];
            let mut single = RecordingContext::default();
            if field.units().is_empty() {
                let value = match value.state {
                    ValueState::Unknown => ContextValue::Unknown,
                    ValueState::NotApplicable => ContextValue::NotApplicable,
                    ValueState::Supplied => ContextValue::Known(value.text.clone()),
                };
                match field {
                    Field::Skin => {
                        single.skin_sample = value.clone();
                        context.skin_sample = value;
                    }
                    Field::Calibration => {
                        single.calibration_reference = value.clone();
                        context.calibration_reference = value;
                    }
                    Field::Reference => {
                        single.reference_channel = value.clone();
                        context.reference_channel = value;
                    }
                    Field::Rig => {
                        single.rig_identity = value.clone();
                        context.rig_identity = value;
                    }
                    Field::Profile => {
                        single.profile_identity = value.clone();
                        context.profile_identity = value;
                    }
                    Field::Hash => {
                        single.profile_sha256 = value.clone();
                        context.profile_sha256 = value;
                    }
                    _ => unreachable!(),
                }
            } else {
                let quantity = match value.state {
                    ValueState::Unknown => ContextValue::Unknown,
                    ValueState::NotApplicable => ContextValue::NotApplicable,
                    ValueState::Supplied => match value.text.trim().parse::<f64>() {
                        Ok(number) => ContextValue::Known(ContextQuantity {
                            value: number,
                            unit: value.unit,
                        }),
                        Err(_) => {
                            issues.push(FieldIssue {
                                field,
                                message: "Enter a number, or choose Unknown or Not applicable."
                                    .into(),
                            });
                            continue;
                        }
                    },
                };
                match field {
                    Field::Drift => {
                        single.drift_rate = quantity.clone();
                        context.drift_rate = quantity;
                    }
                    Field::Force => {
                        single.contact_force = quantity.clone();
                        context.contact_force = quantity;
                    }
                    Field::Timing => {
                        single.contact_timing = quantity.clone();
                        context.contact_timing = quantity;
                    }
                    _ => unreachable!(),
                }
            }
            if let Err(error) = single.validate() {
                issues.push(FieldIssue {
                    field,
                    message: format!(
                        "{error}. Correct this value, or choose Unknown or Not applicable."
                    ),
                });
            }
        }
        if self.calibration == CalibrationStatus::OperatorDeclaredCalibrated
            && !matches!(context.calibration_reference, ContextValue::Known(_))
        {
            issues.push(FieldIssue { field: Field::Calibration, message: "Supply the calibration reference, or change calibration status to Unknown, Not applicable or Uncalibrated.".into() });
        }
        if issues.is_empty() {
            Ok(context)
        } else {
            Err(issues)
        }
    }
}

struct FieldInput {
    input: Entity<ContextTextInput>,
    state_focus: Vec<FocusHandle>,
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
    fields: Vec<FieldInput>,
    issues: Vec<FieldIssue>,
    message: String,
    focus: FocusHandle,
    choice_focus: Vec<FocusHandle>,
    save_focus: FocusHandle,
    copy_path_focus: FocusHandle,
    copy_focus: FocusHandle,
    close_focus: FocusHandle,
    keep_editing_focus: FocusHandle,
    discard_focus: FocusHandle,
    expanded: Option<Field>,
    scroll: ScrollHandle,
    rendered_locked: bool,
    rendered_dirty: bool,
    close_prompt: ClosePrompt,
    _subscription: Option<SnapshotSubscription>,
    _task: Option<gpui::Task<()>>,
    _observers: Vec<Subscription>,
}

impl RecordingContextWindow {
    pub fn new(supervisor: Supervisor, window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let context = supervisor.snapshot().recording_context;
        let subscription = supervisor.subscribe();
        let task = crate::spawn_snapshot_updates(
            cx,
            supervisor.clone(),
            subscription.clone(),
            |this: &mut Self, snapshot, cx| {
                for field in &this.fields {
                    field.input.update(cx, |input, cx| {
                        input.set_read_only(snapshot.recording_context_locked, cx)
                    });
                }
                cx.notify();
            },
        );
        let mut view = Self::construct(
            WindowMode::Editor(Box::new(supervisor)),
            context,
            window,
            cx,
        );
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
        let fields = FIELDS
            .into_iter()
            .map(|field| {
                let input = cx.new(|cx| {
                    ContextTextInput::new(
                        field.label(),
                        draft.values[field.index()].text.clone(),
                        cx,
                    )
                });
                let state_focus = (0..3)
                    .map(|_| cx.focus_handle().tab_index(0).tab_stop(true))
                    .collect::<Vec<_>>();
                let unit_focus = field
                    .units()
                    .iter()
                    .map(|_| cx.focus_handle().tab_index(0).tab_stop(true))
                    .collect::<Vec<_>>();
                let toggle_focus = cx.focus_handle().tab_index(0).tab_stop(true);
                for handle in state_focus.iter().cloned().chain([toggle_focus.clone()]) {
                    let scroll = scroll.clone();
                    observers.push(cx.on_focus(&handle, window, move |_, _, cx| {
                        scroll_to_anchor(&scroll, Anchor::Field(field));
                        cx.notify();
                    }));
                }
                for handle in unit_focus.iter().cloned().chain([input.focus_handle(cx)]) {
                    let scroll = scroll.clone();
                    observers.push(cx.on_focus(&handle, window, move |_, _, cx| {
                        scroll_to_anchor_bottom(&scroll, Anchor::Field(field));
                        cx.notify();
                    }));
                }
                observers.push(cx.observe(&input, |_, _, cx| cx.notify()));
                FieldInput {
                    input,
                    state_focus,
                    unit_focus,
                    toggle_focus,
                }
            })
            .collect();
        let choice_focus = (0..12)
            .map(|_| cx.focus_handle().tab_index(0).tab_stop(true))
            .collect::<Vec<_>>();
        let save_focus = cx.focus_handle().tab_index(0).tab_stop(true);
        let copy_path_focus = cx.focus_handle().tab_index(0).tab_stop(true);
        let copy_focus = cx.focus_handle().tab_index(0).tab_stop(true);
        let close_focus = cx.focus_handle().tab_index(0).tab_stop(true);
        let keep_editing_focus = cx.focus_handle().tab_index(0).tab_stop(true);
        let discard_focus = cx.focus_handle().tab_index(0).tab_stop(true);
        for (index, handle) in choice_focus.iter().enumerate() {
            let scroll = scroll.clone();
            let anchor = if index < 2 {
                Anchor::Intent
            } else if index < 8 {
                Anchor::Loading
            } else {
                Anchor::Calibration
            };
            observers.push(cx.on_focus(handle, window, move |_, _, cx| {
                scroll_to_anchor(&scroll, anchor);
                cx.notify();
            }));
        }
        let rendered_locked = match &mode {
            WindowMode::Editor(supervisor) => supervisor.snapshot().recording_context_locked,
            WindowMode::Inspector(_) => true,
        };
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
            rendered_locked,
            rendered_dirty: false,
            close_prompt: ClosePrompt::None,
            _subscription: None,
            _task: None,
            _observers: observers,
        }
    }

    fn locked(&self) -> bool {
        match &self.mode {
            WindowMode::Editor(supervisor) => supervisor.snapshot().recording_context_locked,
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

    fn reveal_focused_field(&self, window: &Window, cx: &App) {
        for field in FIELDS {
            let input = &self.fields[field.index()];
            if input.input.focus_handle(cx).is_focused(window)
                || input
                    .unit_focus
                    .iter()
                    .any(|focus| focus.is_focused(window))
            {
                scroll_to_anchor_bottom(&self.scroll, Anchor::Field(field));
                return;
            }
            if input.toggle_focus.is_focused(window)
                || input
                    .state_focus
                    .iter()
                    .any(|focus| focus.is_focused(window))
            {
                scroll_to_anchor(&self.scroll, Anchor::Field(field));
                return;
            }
        }
        for (index, focus) in self.choice_focus.iter().enumerate() {
            if focus.is_focused(window) {
                let anchor = if index < 2 {
                    Anchor::Intent
                } else if index < 8 {
                    Anchor::Loading
                } else {
                    Anchor::Calibration
                };
                scroll_to_anchor(&self.scroll, anchor);
                return;
            }
        }
    }

    fn collect_draft(&self, cx: &App) -> ContextDraft {
        let mut draft = self.draft.clone();
        for (value, field) in draft.values.iter_mut().zip(&self.fields) {
            value.text = field.input.read(cx).text().to_string();
        }
        draft
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.close_prompt = ClosePrompt::None;
        let WindowMode::Editor(supervisor) = &self.mode else {
            return;
        };
        let snapshot = supervisor.snapshot();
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
        if let Some(field) = FIELDS.into_iter().find(|field| {
            self.draft.values[field.index()].state == ValueState::Supplied
                && self.fields[field.index()].input.read(cx).is_composing()
        }) {
            self.message = "Finish composing the current text, then choose Save Context.".into();
            window.focus(&self.fields[field.index()].input.focus_handle(cx), cx);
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
                for field in FIELDS {
                    let error = self
                        .issues
                        .iter()
                        .find(|issue| issue.field == field)
                        .map(|issue| issue.message.clone());
                    self.fields[field.index()]
                        .input
                        .update(cx, |input, cx| input.set_error(error, cx));
                }
                if let Some(issue) = self.issues.first() {
                    let field = issue.field;
                    self.expanded = Some(field);
                    scroll_to_anchor(&self.scroll, Anchor::Field(field));
                    let handle = if self.draft.values[field.index()].state == ValueState::Supplied {
                        self.fields[field.index()].input.focus_handle(cx)
                    } else {
                        self.fields[field.index()].state_focus[2].clone()
                    };
                    window.focus(&handle, cx);
                }
            }
        }
        cx.notify();
    }

    fn toggle_field(&mut self, field: Field, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.locked() {
            return;
        }
        if self.expanded == Some(field) {
            self.expanded = None;
            window.focus(&self.fields[field.index()].toggle_focus, cx);
        } else {
            self.expanded = Some(field);
            self.issues.retain(|issue| issue.field != field);
            let handle = if self.draft.values[field.index()].state == ValueState::Supplied {
                self.fields[field.index()].input.focus_handle(cx)
            } else {
                self.fields[field.index()].state_focus[0].clone()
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
        self.draft.values[field.index()].state = state;
        self.issues.retain(|issue| issue.field != field);
        self.fields[field.index()]
            .input
            .update(cx, |input, cx| input.set_error(None, cx));
        if state == ValueState::Supplied {
            window.focus(&self.fields[field.index()].input.focus_handle(cx), cx);
        }
        cx.notify();
    }

    fn field_row(
        &self,
        field: Field,
        palette: Palette,
        cx: &Context<'_, Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let index = field.index();
        let value = &self.draft.values[index];
        let inputs = &self.fields[index];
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
                    [
                        ValueState::Unknown,
                        ValueState::NotApplicable,
                        ValueState::Supplied,
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(state_index, state)| {
                        bind_activation(
                            choice(
                                format!("context-{}-state-{state_index}", field.key()),
                                state.label(),
                                value.state == state,
                                &inputs.state_focus[state_index],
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
                                    cx.listener(move |this, _, _, cx| {
                                        if !this.locked() {
                                            this.draft.values[index].unit = unit;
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
                                    cx.listener(move |this, _, _, cx| {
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
                        vec![
                            (
                                "context-intent-0".into(),
                                "Bench capture",
                                self.draft.intent == RecordingIntent::Bench,
                                self.choice_focus[0].clone(),
                                ChoiceAction::Intent(RecordingIntent::Bench),
                            ),
                            (
                                "context-intent-1".into(),
                                "Research, operator-declared",
                                self.draft.intent == RecordingIntent::ResearchDeclared,
                                self.choice_focus[1].clone(),
                                ChoiceAction::Intent(RecordingIntent::ResearchDeclared),
                            ),
                        ],
                        palette,
                        cx,
                    )
                    .into_any_element(),
                EditorBlock::Choice(ChoiceGroup::Loading) => self
                    .choice_card(
                        "context-loading-group",
                        "Loading mode",
                        "Declare how the sample is loaded, or mark it Unknown or Not applicable.",
                        [
                            (LoadingMode::Unknown, "Unknown"),
                            (LoadingMode::NotApplicable, "Not applicable"),
                            (LoadingMode::NoContact, "No contact"),
                            (LoadingMode::Pressure, "Pressure"),
                            (LoadingMode::Shear, "Shear"),
                            (LoadingMode::Combined, "Combined"),
                        ]
                        .into_iter()
                        .enumerate()
                        .map(|(index, (value, text))| {
                            (
                                format!("context-loading-{index}"),
                                text,
                                self.draft.loading == value,
                                self.choice_focus[index + 2].clone(),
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
                        [
                            (CalibrationStatus::Unknown, "Unknown"),
                            (CalibrationStatus::NotApplicable, "Not applicable"),
                            (CalibrationStatus::Uncalibrated, "Uncalibrated"),
                            (
                                CalibrationStatus::OperatorDeclaredCalibrated,
                                "Calibrated, operator-declared",
                            ),
                        ]
                        .into_iter()
                        .enumerate()
                        .map(|(index, (value, text))| {
                            (
                                format!("context-calibration-{index}"),
                                text,
                                self.draft.calibration == value,
                                self.choice_focus[index + 8].clone(),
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
                let snapshot = supervisor.snapshot();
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
            WindowMode::Editor(supervisor) => supervisor.snapshot().recorded_context_path,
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
        if self.rendered_locked != locked {
            self.rendered_locked = locked;
            cx.defer_in(window, |this, window, cx| window.focus(&this.focus, cx));
        }
        let dirty = self.draft_differs(cx);
        if !dirty {
            self.close_prompt = ClosePrompt::None;
        }
        if self.rendered_dirty != dirty {
            self.rendered_dirty = dirty;
            cx.defer_in(window, move |_, window, _| window.set_window_edited(dirty));
        }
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
    div()
        .text_size(rems(CAPTION_TEXT_REM))
        .line_height(rems(CAPTION_LINE_HEIGHT_REM))
        .text_color(rgb(palette.secondary))
        .whitespace_normal()
        .child(text.into())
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

fn unit_label(unit: ContextUnit) -> &'static str {
    match unit {
        ContextUnit::MicrometersPerSecond => "µm/s",
        ContextUnit::MillimetersPerSecond => "mm/s",
        ContextUnit::NewtonsPerSecond => "N/s",
        ContextUnit::Microseconds => "µs",
        ContextUnit::Milliseconds => "ms",
        ContextUnit::Seconds => "s",
        ContextUnit::Newtons => "N",
        ContextUnit::Millinewtons => "mN",
        ContextUnit::RawCounts => "Raw counts",
        ContextUnit::Unspecified => "Unit not selected",
    }
}

fn draft_value_display(field: Field, value: &DraftValue) -> (String, Option<String>) {
    match value.state {
        ValueState::Unknown => ("Unknown".into(), Some(field.unknown_reason().into())),
        ValueState::NotApplicable => (
            "Not applicable".into(),
            Some(field.not_applicable_reason().into()),
        ),
        ValueState::Supplied if value.text.trim().is_empty() => (
            "No value recorded".into(),
            Some("Enter a value, or choose Unknown or Not applicable.".into()),
        ),
        ValueState::Supplied if field.units().is_empty() => (value.text.clone(), None),
        ValueState::Supplied if value.unit == ContextUnit::Unspecified => (
            value.text.clone(),
            Some("Choose a unit for this commanded value.".into()),
        ),
        ValueState::Supplied => (format!("{} {}", value.text, unit_label(value.unit)), None),
    }
}

fn named_field(key: &str) -> &str {
    FIELDS
        .into_iter()
        .find(|field| field.key() == key)
        .map(Field::label)
        .unwrap_or(match key {
            "loading_mode" => "Loading mode",
            "calibration_status" => "Calibration status",
            _ => key,
        })
}

fn completeness(context: &RecordingContext) -> String {
    let missing = context.missing_research_fields();
    if missing.is_empty() {
        "All context fields are accounted for. This remains an operator declaration, not a qualified research trial.".into()
    } else {
        format!(
            "Research context still unknown: {}. Supply known values or explicitly choose Not applicable where appropriate. Saving incomplete context does not qualify the recording.",
            missing
                .into_iter()
                .map(named_field)
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

fn intent_label(intent: RecordingIntent) -> &'static str {
    match intent {
        RecordingIntent::Bench => "Bench capture",
        RecordingIntent::ResearchDeclared => "Research, operator-declared",
    }
}

fn loading_label(mode: LoadingMode) -> &'static str {
    match mode {
        LoadingMode::Unknown => "Unknown",
        LoadingMode::NotApplicable => "Not applicable",
        LoadingMode::NoContact => "No contact",
        LoadingMode::Pressure => "Pressure",
        LoadingMode::Shear => "Shear",
        LoadingMode::Combined => "Combined",
    }
}

fn loading_detail(mode: LoadingMode) -> &'static str {
    match mode {
        LoadingMode::Unknown => "The operator did not declare a loading mode.",
        LoadingMode::NotApplicable => "The operator marked loading as not applicable.",
        LoadingMode::NoContact => {
            "The operator declared that the sample was not contacting the sensor."
        }
        LoadingMode::Pressure => "The operator declared pressure loading only.",
        LoadingMode::Shear => "The operator declared shear loading only.",
        LoadingMode::Combined => "The operator declared combined pressure and shear loading.",
    }
}

fn calibration_detail(status: CalibrationStatus) -> &'static str {
    match status {
        CalibrationStatus::Unknown => "The operator did not declare a calibration status.",
        CalibrationStatus::NotApplicable => {
            "The operator marked calibration status as not applicable."
        }
        CalibrationStatus::Uncalibrated => {
            "The operator declared that the recording is uncalibrated."
        }
        CalibrationStatus::OperatorDeclaredCalibrated => {
            "Declaration only. A calibration reference is required, and this is not independent validation."
        }
    }
}

fn calibration_label(status: CalibrationStatus) -> &'static str {
    match status {
        CalibrationStatus::Unknown => "Unknown",
        CalibrationStatus::NotApplicable => "Not applicable",
        CalibrationStatus::Uncalibrated => "Uncalibrated",
        CalibrationStatus::OperatorDeclaredCalibrated => "Calibrated, operator-declared",
    }
}

fn apply_status_label(status: wire::ApplyStatus) -> &'static str {
    match status {
        wire::ApplyStatus::NotRequested => "Not requested",
        wire::ApplyStatus::Pending => "Request pending",
        wire::ApplyStatus::Rejected => "Rejected by the device",
        wire::ApplyStatus::Submitted => "Submitted to the driver",
        wire::ApplyStatus::DriverCallReturned => "Driver call returned",
        wire::ApplyStatus::AppliedUnverified => "Reported applied, not verified",
        wire::ApplyStatus::VerifiedReadback => "Verified by device readback",
        wire::ApplyStatus::Failed => "Apply failed",
        _ => "Unknown apply status",
    }
}

fn apply_status_detail(status: wire::ApplyStatus) -> &'static str {
    match status {
        wire::ApplyStatus::NotRequested => "No configuration request was recorded.",
        wire::ApplyStatus::Pending => "The request had not completed when the recording started.",
        wire::ApplyStatus::Rejected => "The device rejected the requested configuration.",
        wire::ApplyStatus::Submitted => {
            "The request reached the driver. Application is not confirmed."
        }
        wire::ApplyStatus::DriverCallReturned => {
            "The driver call returned, but no hardware readback confirms the applied values."
        }
        wire::ApplyStatus::AppliedUnverified => {
            "The recorder reported the values as applied without hardware readback."
        }
        wire::ApplyStatus::VerifiedReadback => "Device readback confirms the applied values.",
        wire::ApplyStatus::Failed => "The configuration request failed.",
        _ => "The meaning of this recorded status is unknown.",
    }
}

fn value_origin_label(origin: wire::ValueOrigin) -> &'static str {
    match origin {
        wire::ValueOrigin::Unknown => "Origin unknown",
        wire::ValueOrigin::DriverDefault => "Driver default",
        wire::ValueOrigin::ApplicationRequest => "Application request",
        wire::ValueOrigin::DeviceReadback => "Device readback",
        wire::ValueOrigin::ApplicationShadow => "Application shadow",
        _ => "Unknown origin",
    }
}

fn readback_mode_label(mode: wire::ReadbackMode) -> &'static str {
    match mode {
        wire::ReadbackMode::Unknown => "Readback mode unknown",
        wire::ReadbackMode::DeviceReadback => "Device readback",
        wire::ReadbackMode::ApplicationShadow => "Application shadow",
        wire::ReadbackMode::Unavailable => "Readback unavailable",
        _ => "Unknown readback mode",
    }
}

fn readback_mode_detail(mode: wire::ReadbackMode) -> &'static str {
    match mode {
        wire::ReadbackMode::Unknown => {
            "The recording does not say whether the values were read back from the device."
        }
        wire::ReadbackMode::DeviceReadback => {
            "Values were read back from the device and confirm hardware state."
        }
        wire::ReadbackMode::ApplicationShadow => {
            "Values are the application's shadow copy, not hardware readback."
        }
        wire::ReadbackMode::Unavailable => {
            "This device or connection does not provide readback for these values."
        }
        _ => "The meaning of this recorded readback mode is unknown.",
    }
}

fn device_model_label(model: wire::DeviceModel) -> &'static str {
    match model {
        wire::DeviceModel::Unknown => "Device model unknown",
        wire::DeviceModel::PropheseeEvk4 => "Prophesee EVK4",
        wire::DeviceModel::PropheseeEvk3Hd => "Prophesee EVK3 HD",
        _ => "Unknown device model",
    }
}

fn sensor_policy_label(policy: wire::SensorConfigurationPolicy) -> &'static str {
    match policy {
        wire::SensorConfigurationPolicy::FreezeDuringRecording => "Frozen while recording",
        wire::SensorConfigurationPolicy::ExplicitOverrideRequired => "Explicit override required",
        _ => "Unknown policy",
    }
}

fn completion_summary(validation: &ValidationEvidence) -> String {
    match validation.completion {
        Some(completion) => completion.label().into(),
        None => "Not reported in this file.".into(),
    }
}

fn count_label(count: u64, singular: &str, plural: &str) -> String {
    if count == 1 {
        format!("1 {singular}")
    } else {
        format!("{count} {plural}")
    }
}

fn record_counts(validation: &ValidationEvidence) -> String {
    match (validation.event_count, validation.trigger_count) {
        (Some(events), Some(triggers)) => format!(
            "{} and {}",
            count_label(events, "event", "events"),
            count_label(triggers, "trigger edge", "trigger edges")
        ),
        _ => "Not reported in this file.".into(),
    }
}

fn configuration_summary(configuration: Option<&ConfigurationState>) -> String {
    let Some(configuration) = configuration else {
        return "Not recorded in this file.".into();
    };
    let status = apply_status_label(configuration.apply_status);
    if configuration.apply_status == wire::ApplyStatus::VerifiedReadback {
        return format!("{status}.");
    }
    let evidence = if configuration.current.is_some() {
        format!(
            "Current values: {}.",
            value_origin_label(configuration.current_origin)
        )
    } else if configuration.applied.is_some() {
        format!(
            "Applied values: {}.",
            value_origin_label(configuration.applied_origin)
        )
    } else {
        "No applied or current values were recorded.".into()
    };
    format!("{status}. {evidence}")
}

fn file_section(provenance: &RecordingProvenance) -> EvidenceSection {
    let name = provenance
        .path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("Recording file");
    EvidenceSection::new(
        SectionId::File,
        "Recording file",
        format!("{name}. Read-only inspection. Nothing here changes the file."),
    )
    .row(EvidenceRow::technical(
        "Path",
        provenance.path.display().to_string(),
    ))
    .row(EvidenceRow::new(
        "Operator declaration",
        match &provenance.context {
            Some(context) => intent_label(context.intent),
            None => "Not recorded in this file.",
        },
    ))
    .row(EvidenceRow::new(
        "Configuration evidence",
        configuration_summary(provenance.configuration.as_ref()),
    ))
    .row(EvidenceRow::new(
        "Validation",
        completion_summary(&provenance.validation),
    ))
    .row(EvidenceRow::new(
        "Validated records",
        record_counts(&provenance.validation),
    ))
    .row(EvidenceRow::new(
        "Read-only",
        "Yes. This inspection never modifies the recording.",
    ))
}

fn declaration_section(context: Option<&RecordingContext>) -> EvidenceSection {
    let mut section = EvidenceSection::new(
        SectionId::Declaration,
        "Operator declaration",
        "Values declared by the operator at recording start. Declarations are not scientific validation.",
    );
    let Some(context) = context else {
        return section
            .row(EvidenceRow::detailed(
                "Recording context",
                "Not recorded in this file.",
                "Intent, loading mode, calibration and experiment settings are unknown. Nothing is inferred.",
            ))
            .row(EvidenceRow::new(
                "Qualification",
                "Operator declaration, not scientific validation.",
            ));
    };
    section = section
        .row(EvidenceRow::new(
            "Recording intent",
            intent_label(context.intent),
        ))
        .row(EvidenceRow::detailed(
            "Loading mode",
            loading_label(context.loading_mode),
            loading_detail(context.loading_mode),
        ))
        .row(EvidenceRow::detailed(
            "Calibration status",
            calibration_label(context.calibration_status),
            calibration_detail(context.calibration_status),
        ));
    if context.intent == RecordingIntent::ResearchDeclared {
        section = section.row(EvidenceRow::new(
            "Context completeness",
            completeness(context),
        ));
    } else {
        section = section.row(EvidenceRow::new(
            "Context completeness",
            "Bench capture. Unknown values are allowed.",
        ));
    }
    let draft = ContextDraft::new(context);
    for field in FIELDS {
        let (value, detail) = draft_value_display(field, &draft.values[field.index()]);
        section = section.row(EvidenceRow {
            label: field.label().into(),
            value,
            detail,
            monospace: false,
        });
    }
    section.row(EvidenceRow::new(
        "Qualification",
        "Operator declaration, not scientific validation.",
    ))
}

fn bias_rows(biases: &Biases) -> [(&'static str, &'static str, i16); 13] {
    [
        ("Photoreceptor", "pr", biases.pr),
        ("Feedback", "fo", biases.fo),
        ("High-pass filter", "hpf", biases.hpf),
        ("ON threshold", "diff_on", biases.diff_on),
        ("Difference amplifier", "diff", biases.diff),
        ("OFF threshold", "diff_off", biases.diff_off),
        ("Inverter", "inv", biases.inv),
        ("Refractory period", "refr", biases.refr),
        ("Request pull-up Y", "reqpuy", biases.reqpuy),
        ("Request pull-up X", "reqpux", biases.reqpux),
        ("Send request pull-down Y", "sendreqpdy", biases.sendreqpdy),
        ("Undocumented register 1", "unknown_1", biases.unknown_1),
        ("Undocumented register 2", "unknown_2", biases.unknown_2),
    ]
}

fn bias_evidence(configuration: &ConfigurationState) -> BiasEvidence {
    let applied = configuration
        .applied
        .as_ref()
        .map(|state| bias_rows(&state.biases));
    let current = configuration
        .current
        .as_ref()
        .map(|state| bias_rows(&state.biases));
    let applied_header = match &configuration.applied {
        Some(_) => format!(
            "Applied ({})",
            value_origin_label(configuration.applied_origin)
        ),
        None => "Applied (not recorded)".into(),
    };
    let current_header = match &configuration.current {
        Some(_) => format!(
            "Current ({})",
            value_origin_label(configuration.current_origin)
        ),
        None => "Current (not recorded)".into(),
    };
    let rows = bias_rows(&configuration.requested.biases)
        .into_iter()
        .enumerate()
        .map(|(index, (name, register, requested))| BiasRow {
            name,
            register,
            requested,
            applied: applied.as_ref().map(|values| values[index].2),
            current: current.as_ref().map(|values| values[index].2),
        })
        .collect();
    BiasEvidence {
        applied_header,
        current_header,
        rows,
        note: "Raw driver register values. Threshold registers are not calibrated contrast percentages. An application shadow is not hardware readback.".into(),
    }
}

fn configuration_section(configuration: Option<&ConfigurationState>) -> EvidenceSection {
    let mut section = EvidenceSection::new(
        SectionId::Configuration,
        "Configuration evidence",
        "Recorded sensor configuration and the strength of its evidence. Values are raw driver registers.",
    );
    let Some(configuration) = configuration else {
        return section.row(EvidenceRow::detailed(
            "Recording-start configuration",
            "Not recorded in this file.",
            "No bias values, application status or device readback are inferred.",
        ));
    };
    let applied_detail = match configuration.applied.as_ref() {
        Some(_) => format!(
            "{} record.",
            value_origin_label(configuration.applied_origin)
        ),
        None => "No application record in this file.".into(),
    };
    let current_detail = match configuration.current.as_ref() {
        Some(_) => format!(
            "{} record.",
            value_origin_label(configuration.current_origin)
        ),
        None => "No current-value record in this file.".into(),
    };
    section = section
        .row(EvidenceRow::new(
            "Session generation",
            configuration.session_generation.to_string(),
        ))
        .row(EvidenceRow::detailed(
            "Request",
            configuration.request_id.to_string(),
            format!(
                "Acknowledged request {}.",
                configuration.acknowledged_request_id
            ),
        ))
        .row(EvidenceRow::detailed(
            "Apply status",
            apply_status_label(configuration.apply_status),
            apply_status_detail(configuration.apply_status),
        ))
        .row(EvidenceRow::detailed(
            "Applied values",
            if configuration.applied.is_some() {
                "Recorded"
            } else {
                "Not recorded"
            },
            applied_detail,
        ))
        .row(EvidenceRow::detailed(
            "Current values",
            if configuration.current.is_some() {
                "Recorded"
            } else {
                "Not recorded"
            },
            current_detail,
        ))
        .row(EvidenceRow::detailed(
            "Readback",
            readback_mode_label(configuration.readback_mode),
            readback_mode_detail(configuration.readback_mode),
        ))
        .row(EvidenceRow::detailed(
            "Sensor configuration policy",
            sensor_policy_label(configuration.recording.sensor_configuration_policy),
            "Policy recorded with the configuration.",
        ));
    if let Some(error) = &configuration.error {
        section = section.row(EvidenceRow::new(
            "Recorded configuration error",
            error.clone(),
        ));
    }
    section.bias(bias_evidence(configuration))
}

fn validation_section(validation: &ValidationEvidence) -> EvidenceSection {
    let mut section = EvidenceSection::new(
        SectionId::Validation,
        "Validation",
        "Checks performed while reading the file. Validation does not make this a qualified research trial.",
    )
    .row(EvidenceRow::detailed(
        "Completion",
        completion_summary(validation),
        validation
            .completion
            .map(CompletionEvidence::detail)
            .unwrap_or("The recording does not report a completion result."),
    ));
    if let Some(detail) = &validation.completion_detail {
        section = section.row(EvidenceRow::technical(
            "Recorded completion report",
            detail.clone(),
        ));
    }
    section = section
        .row(EvidenceRow::new(
            "Validated events",
            validation
                .event_count
                .map(|count| format!("{count} events"))
                .unwrap_or_else(|| "Not reported in this file.".into()),
        ))
        .row(EvidenceRow::new(
            "Trigger edges",
            validation
                .trigger_count
                .map(|count| format!("{count} trigger edges"))
                .unwrap_or_else(|| "Not reported in this file.".into()),
        ))
        .row(EvidenceRow::new(
            "Source SHA-256",
            validation
                .source_sha256
                .clone()
                .unwrap_or_else(|| "Not reported in this file.".into()),
        ));
    match &validation.capabilities {
        Some(capabilities) => section
            .row(EvidenceRow::new(
                "Device",
                format!(
                    "{} {} ({})",
                    capabilities.driver_name,
                    capabilities.driver_version,
                    device_model_label(capabilities.model)
                ),
            ))
            .row(EvidenceRow::new(
                "Sensor",
                format!("{} × {} pixels", capabilities.width, capabilities.height),
            ))
            .row(EvidenceRow::new(
                "Capability readback",
                readback_mode_label(capabilities.readback_mode),
            ))
            .row(EvidenceRow::new(
                "Field descriptors",
                format!(
                    "{} recorded",
                    count_label(
                        capabilities.attributes.len() as u64,
                        "descriptor",
                        "descriptors"
                    )
                ),
            )),
        None => section.row(EvidenceRow::detailed(
            "Device capabilities",
            "Not recorded in this file.",
            "Device model, sensor size and readback support are unknown.",
        )),
    }
}

fn notice_section(
    category: NoticeCategory,
    notices: &[&ProvenanceNotice],
    bounded: bool,
) -> EvidenceSection {
    let mut section = EvidenceSection::new(
        SectionId::Notices(category),
        category.title(),
        category.summary(),
    );
    let limit = if bounded {
        MAX_NOTICE_ROWS
    } else {
        notices.len()
    };
    for notice in notices.iter().take(limit) {
        let text = if bounded {
            bounded_notice_text(&notice.text)
        } else {
            notice.text.clone()
        };
        section = section.row(EvidenceRow::new(notice.label.clone(), text));
    }
    if notices.len() > limit {
        section = section.row(EvidenceRow::detailed(
            "Additional entries",
            format!("{} more are not shown.", notices.len() - limit),
            "Copy provenance includes every entry in full.",
        ));
    }
    section
}

fn inspection_sections(provenance: &RecordingProvenance, bounded: bool) -> Vec<EvidenceSection> {
    let mut sections = vec![
        file_section(provenance),
        declaration_section(provenance.context.as_ref()),
        configuration_section(provenance.configuration.as_ref()),
        validation_section(&provenance.validation),
    ];
    for category in NoticeCategory::ORDER {
        let notices = provenance
            .notices
            .iter()
            .filter(|notice| notice.category == category)
            .collect::<Vec<_>>();
        if !notices.is_empty() {
            sections.push(notice_section(category, &notices, bounded));
        }
    }
    sections
}

fn admitted_sections(
    path: Option<&str>,
    context: Option<&RecordingContext>,
) -> Vec<EvidenceSection> {
    let mut file = EvidenceSection::new(
        SectionId::File,
        "Recording file",
        "Recording-start context, frozen when recording began. This window does not modify the MCAP.",
    )
    .row(EvidenceRow::new(
        "Status",
        "Frozen at recording start. Unsaved editor changes stay local until recording stops.",
    ));
    file = match path {
        Some(path) => file.row(EvidenceRow::technical("Recording destination", path)),
        None => file.row(EvidenceRow::new(
            "Recording destination",
            "Not recorded in this window.",
        )),
    };
    let declaration = declaration_section(context);
    let configuration = EvidenceSection::new(
        SectionId::Configuration,
        "Configuration evidence",
        "Requested, applied and current values are read from the saved MCAP.",
    )
    .row(EvidenceRow::detailed(
        "Recording-start configuration",
        "Not available in this window.",
        "Inspect the finalized recording to read requested, applied and current evidence.",
    ));
    let validation = EvidenceSection::new(
        SectionId::Validation,
        "Validation",
        "Validation runs when the recorded file is inspected.",
    )
    .row(EvidenceRow::detailed(
        "File validation",
        "Not available while recording.",
        "Inspect the finalized MCAP for completion markers, record counts and the source hash.",
    ));
    vec![file, declaration, configuration, validation]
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

    #[test]
    fn bench_unknown_and_explicit_not_applicable_are_preserved() {
        let mut draft = ContextDraft::new(&RecordingContext::default());
        assert_eq!(draft.context().unwrap(), RecordingContext::default());
        draft.values[Field::Force.index()].state = ValueState::NotApplicable;
        let context = draft.context().unwrap();
        assert_eq!(context.contact_force, ContextValue::NotApplicable);
        assert_eq!(context.contact_timing, ContextValue::Unknown);
        assert!(!context.missing_research_fields().contains(&"contact_force"));
        assert!(
            context
                .missing_research_fields()
                .contains(&"contact_timing")
        );
    }

    #[test]
    fn validation_collects_numeric_unit_and_hash_failures_and_recovers() {
        let mut draft = ContextDraft::new(&RecordingContext::default());
        for field in [Field::Force, Field::Timing, Field::Hash] {
            draft.values[field.index()].state = ValueState::Supplied;
        }
        draft.values[Field::Force.index()].text = "NaN".into();
        draft.values[Field::Timing.index()].text = "-1".into();
        draft.values[Field::Timing.index()].unit = ContextUnit::Seconds;
        draft.values[Field::Hash.index()].text = "not-a-hash".into();
        let issues = draft.context().unwrap_err();
        assert_eq!(
            issues.iter().map(|issue| issue.field).collect::<Vec<_>>(),
            [Field::Force, Field::Timing, Field::Hash]
        );
        draft.values[Field::Force.index()].text = "4.2".into();
        draft.values[Field::Force.index()].unit = ContextUnit::RawCounts;
        draft.values[Field::Timing.index()].text = "1".into();
        draft.values[Field::Hash.index()].state = ValueState::Unknown;
        let context = draft.context().unwrap();
        assert_eq!(
            context.contact_force,
            ContextValue::Known(ContextQuantity {
                value: 4.2,
                unit: ContextUnit::RawCounts
            })
        );
    }

    fn section(sections: &[EvidenceSection], id: SectionId) -> &EvidenceSection {
        sections
            .iter()
            .find(|section| section.id == id)
            .unwrap_or_else(|| panic!("missing section {id:?}"))
    }

    #[test]
    fn inspection_bounds_notices_without_replacing_absent_context_or_losing_copy_data() {
        let long_notice = "試料".repeat(MAX_NOTICE_CHARACTERS);
        let provenance = RecordingProvenance {
            path: "fixture.mcap".into(),
            context: None,
            configuration: None,
            validation: ValidationEvidence::default(),
            notices: vec![ProvenanceNotice::inspection(long_notice.clone()); MAX_NOTICE_ROWS + 1],
        };
        let displayed = inspection_sections(&provenance, true);
        let notes = section(&displayed, SectionId::Notices(NoticeCategory::Inspection));
        assert_eq!(notes.rows.len(), MAX_NOTICE_ROWS + 1);
        assert!(
            notes
                .rows
                .iter()
                .take(MAX_NOTICE_ROWS)
                .all(|row| row.value.ends_with("Copy provenance for the full text."))
        );
        assert_eq!(notes.rows.last().unwrap().label, "Additional entries");
        let declaration = section(&displayed, SectionId::Declaration);
        assert!(declaration.rows.iter().any(
            |row| row.label == "Recording context" && row.value == "Not recorded in this file."
        ));
        assert!(
            !declaration
                .rows
                .iter()
                .any(|row| row.label == "Recording intent")
        );
        let complete = inspection_sections(&provenance, false);
        let copied = evidence_text(&complete);
        assert_eq!(copied.matches(&long_notice).count(), MAX_NOTICE_ROWS + 1);
        assert!(!copied.contains("Additional entries"));
        assert!(!copied.contains("Inspection detail"));
    }

    #[test]
    fn inspection_separates_validation_configuration_and_declaration_notices() {
        let provenance = RecordingProvenance {
            path: "fixture.mcap".into(),
            context: None,
            configuration: None,
            validation: ValidationEvidence::default(),
            notices: vec![
                ProvenanceNotice::configuration("Apply status", "Applied, not verified"),
                ProvenanceNotice::legacy("Loading mode", "Pressure"),
                ProvenanceNotice::inspection("Configuration packet unavailable"),
            ],
        };
        let sections = inspection_sections(&provenance, true);
        assert_eq!(
            sections
                .iter()
                .filter(|section| matches!(section.id, SectionId::Notices(_)))
                .count(),
            3
        );
        let configuration = section(&sections, SectionId::Notices(NoticeCategory::Configuration));
        assert_eq!(configuration.title, "Configuration provenance");
        assert_eq!(configuration.rows[0].label, "Apply status");
        let legacy = section(
            &sections,
            SectionId::Notices(NoticeCategory::LegacyDeclaration),
        );
        assert_eq!(legacy.title, "Legacy declarations");
        assert_eq!(legacy.rows[0].value, "Pressure");
        let notes = section(&sections, SectionId::Notices(NoticeCategory::Inspection));
        assert_eq!(notes.title, "Inspection notes");
        assert_eq!(notes.rows[0].label, "Inspection note");
    }

    #[test]
    fn inspection_preserves_requested_applied_and_shadow_origins_without_readback_claims() {
        use crate::capture_protocol::{configuration::DeviceSensorConfiguration, wire};
        let mut requested = DeviceSensorConfiguration::default();
        requested.biases.diff_on = 77;
        let mut current = requested.clone();
        current.biases.diff_on = 66;
        let configuration = ConfigurationState {
            session_generation: 4,
            request_id: 5,
            acknowledged_request_id: 3,
            requested,
            current: Some(current),
            current_origin: wire::ValueOrigin::ApplicationShadow,
            applied: None,
            applied_origin: wire::ValueOrigin::Unknown,
            apply_status: wire::ApplyStatus::DriverCallReturned,
            readback_mode: wire::ReadbackMode::ApplicationShadow,
            transport: Default::default(),
            visualization: Default::default(),
            recording: Default::default(),
            error: None,
        };
        let sections = inspection_sections(
            &RecordingProvenance {
                path: "fixture.mcap".into(),
                context: None,
                configuration: Some(configuration),
                validation: ValidationEvidence::default(),
                notices: vec![],
            },
            true,
        );
        let configuration = section(&sections, SectionId::Configuration);
        let bias = configuration.bias.as_ref().unwrap();
        assert_eq!(bias.applied_header, "Applied (not recorded)");
        assert_eq!(bias.current_header, "Current (Application shadow)");
        let diff_on = bias
            .rows
            .iter()
            .find(|row| row.register == "diff_on")
            .unwrap();
        assert_eq!(diff_on.name, "ON threshold");
        assert_eq!(diff_on.requested, 77);
        assert_eq!(diff_on.applied, None);
        assert_eq!(diff_on.current, Some(66));
        assert!(configuration.rows.iter().any(|row| {
            row.label == "Apply status"
                && row.value == "Driver call returned"
                && row
                    .detail
                    .as_deref()
                    .is_some_and(|detail| detail.contains("no hardware readback"))
        }));
        let copied = evidence_text(&sections);
        assert!(
            copied.contains(
                "ON threshold (diff_on): Requested 77 | Applied Not recorded | Current 66"
            )
        );
        assert!(!copied.contains("ApplicationShadow"));
        assert!(!copied.contains("ReadbackMode"));
        assert!(copied.contains("An application shadow is not hardware readback."));
    }

    #[test]
    fn calibration_requires_reference_and_complete_context_never_claims_validation() {
        let mut draft = ContextDraft::new(&RecordingContext::default());
        draft.calibration = CalibrationStatus::OperatorDeclaredCalibrated;
        assert_eq!(draft.context().unwrap_err()[0].field, Field::Calibration);
        draft.values[Field::Calibration.index()].state = ValueState::Supplied;
        draft.values[Field::Calibration.index()].text = "calibration-record-17".into();
        assert!(draft.context().is_ok());
        let context = RecordingContext {
            intent: RecordingIntent::ResearchDeclared,
            ..Default::default()
        };
        let declaration = declaration_section(Some(&context));
        assert!(declaration.rows.iter().any(|row| {
            row.label == "Qualification" && row.value.contains("not scientific validation")
        }));
        let skin = declaration
            .rows
            .iter()
            .find(|row| row.label == "Skin sample")
            .unwrap();
        assert_eq!(skin.value, "Unknown");
        assert!(
            skin.detail
                .as_deref()
                .is_some_and(|detail| detail == "No sample identity was declared.")
        );
        assert!(completeness(&context).contains("Skin sample"));
    }

    #[test]
    fn unknown_and_not_applicable_values_carry_explicit_reasons() {
        let mut draft = ContextDraft::new(&RecordingContext::default());
        let (value, reason) =
            draft_value_display(Field::Force, &draft.values[Field::Force.index()]);
        assert_eq!(value, "Unknown");
        assert_eq!(
            reason.as_deref(),
            Some("No commanded contact-force setting was declared.")
        );
        draft.values[Field::Force.index()].state = ValueState::NotApplicable;
        let (value, reason) =
            draft_value_display(Field::Force, &draft.values[Field::Force.index()]);
        assert_eq!(value, "Not applicable");
        assert_eq!(
            reason.as_deref(),
            Some("The operator marked contact force as not applicable.")
        );
    }

    #[test]
    fn editor_anchors_follow_the_rendered_block_order_without_fixed_rows() {
        let mut seen = Vec::new();
        for (index, block) in EDITOR_BLOCKS.into_iter().enumerate() {
            if let Some(anchor) = block.anchor() {
                assert!(!seen.contains(&anchor));
                assert_eq!(anchor_index(anchor), Some(index));
                seen.push(anchor);
            }
        }
        assert_eq!(seen.len(), 13);
        assert_eq!(anchor_index(Anchor::Field(Field::Hash)), Some(16));
        assert_eq!(anchor_index(Anchor::Field(Field::Skin)), Some(4));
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
                view.fields[Field::Skin.index()]
                    .input
                    .update(cx, |input, cx| {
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
                view.fields[Field::Skin.index()]
                    .input
                    .update(cx, |input, cx| {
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
            view.read_with(window_cx, |view, app| view.fields[0]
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
                window.focus(&view.fields[Field::Force.index()].state_focus[1], cx)
            });
        });
        keys(window_cx, "space");
        assert_eq!(
            view.read_with(window_cx, |view, _| view.draft.values[Field::Force.index()]
                .state),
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
            view.update(app, |view, cx| window.focus(&view.choice_focus[5], cx));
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
            view.read_with(window_cx, |view, cx| view.fields[0]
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
        use crate::capture_protocol::{configuration::DeviceSensorConfiguration, wire};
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
