use crate::capture_protocol::configuration::{Biases, ConfigurationState, DeviceCapabilities};
use crate::capture_protocol::wire;
use crate::ui_design::{CountUnit, format_count};
use native_stream_types::recording_context::{
    CalibrationStatus, ContextQuantity, ContextUnit, ContextValue, LoadingMode,
    MAX_CONTEXT_TEXT_BYTES, RecordingContext, RecordingIntent,
};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NoticeCategory {
    Configuration,
    LegacyDeclaration,
    #[default]
    Inspection,
}

impl NoticeCategory {
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Configuration => "Configuration provenance",
            Self::LegacyDeclaration => "Legacy declarations",
            Self::Inspection => "Inspection notes",
        }
    }

    pub(super) fn summary(self) -> &'static str {
        match self {
            Self::Configuration => "Metadata written alongside the typed configuration evidence.",
            Self::LegacyDeclaration => {
                "Declared by an older recorder. These entries are not typed operator context."
            }
            Self::Inspection => "Additional notes produced while reading the recording.",
        }
    }

    pub(super) fn key(self) -> &'static str {
        match self {
            Self::Configuration => "configuration-provenance",
            Self::LegacyDeclaration => "legacy-declarations",
            Self::Inspection => "inspection-notes",
        }
    }

    pub(super) const ORDER: [NoticeCategory; 3] = [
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SectionId {
    File,
    Declaration,
    Configuration,
    Validation,
    Notices(NoticeCategory),
}

impl SectionId {
    pub(super) fn key(self) -> &'static str {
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
pub(super) struct EvidenceRow {
    pub(super) label: String,
    pub(super) value: String,
    pub(super) detail: Option<String>,
    pub(super) monospace: bool,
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
pub(super) struct BiasRow {
    pub(super) name: &'static str,
    pub(super) register: &'static str,
    pub(super) requested: i16,
    pub(super) applied: Option<i16>,
    pub(super) current: Option<i16>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BiasEvidence {
    pub(super) applied_header: String,
    pub(super) current_header: String,
    pub(super) rows: Vec<BiasRow>,
    pub(super) note: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct EvidenceSection {
    pub(super) id: SectionId,
    pub(super) title: &'static str,
    pub(super) summary: Option<String>,
    pub(super) rows: Vec<EvidenceRow>,
    pub(super) bias: Option<BiasEvidence>,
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

pub(super) fn evidence_text(sections: &[EvidenceSection]) -> String {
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

pub(super) fn bias_cell(value: Option<i16>) -> String {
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
pub(super) enum Field {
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

impl Field {
    pub(super) const ALL: [Field; 9] = [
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

    pub(super) fn key(self) -> &'static str {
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

    pub(super) fn from_key(key: &str) -> Option<Self> {
        match key {
            "skin_sample" => Some(Self::Skin),
            "drift_rate" => Some(Self::Drift),
            "contact_force" => Some(Self::Force),
            "contact_timing" => Some(Self::Timing),
            "calibration_reference" => Some(Self::Calibration),
            "reference_channel" => Some(Self::Reference),
            "rig_identity" => Some(Self::Rig),
            "profile_identity" => Some(Self::Profile),
            "profile_sha256" => Some(Self::Hash),
            _ => None,
        }
    }

    pub(super) fn label(self) -> &'static str {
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

    pub(super) fn help(self) -> &'static str {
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

    pub(super) fn units(self) -> &'static [ContextUnit] {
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

    pub(super) fn is_quantity(self) -> bool {
        !self.units().is_empty()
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
pub(super) enum ValueState {
    Unknown,
    NotApplicable,
    Supplied,
}

impl ValueState {
    pub(super) const ALL: [ValueState; 3] = [
        ValueState::Unknown,
        ValueState::NotApplicable,
        ValueState::Supplied,
    ];

    pub(super) fn label(self) -> &'static str {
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
pub(super) enum Anchor {
    Summary,
    Intent,
    Loading,
    Calibration,
    Field(Field),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ChoiceGroup {
    Intent,
    Loading,
    Calibration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ChoiceAction {
    Intent(RecordingIntent),
    Loading(LoadingMode),
    Calibration(CalibrationStatus),
}

pub(super) const INTENT_CHOICES: [RecordingIntent; 2] =
    [RecordingIntent::Bench, RecordingIntent::ResearchDeclared];

pub(super) const LOADING_CHOICES: [LoadingMode; 6] = [
    LoadingMode::Unknown,
    LoadingMode::NotApplicable,
    LoadingMode::NoContact,
    LoadingMode::Pressure,
    LoadingMode::Shear,
    LoadingMode::Combined,
];

pub(super) const CALIBRATION_CHOICES: [CalibrationStatus; 4] = [
    CalibrationStatus::Unknown,
    CalibrationStatus::NotApplicable,
    CalibrationStatus::Uncalibrated,
    CalibrationStatus::OperatorDeclaredCalibrated,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EditorBlock {
    Summary,
    Heading(&'static str),
    Choice(ChoiceGroup),
    Field(Field),
    Note,
}

impl EditorBlock {
    pub(super) fn anchor(self) -> Option<Anchor> {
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

pub(super) const EDITOR_BLOCKS: [EditorBlock; 18] = [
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

pub(super) fn anchor_index(anchor: Anchor) -> Option<usize> {
    EDITOR_BLOCKS
        .iter()
        .position(|block| block.anchor() == Some(anchor))
}

#[derive(Clone, Debug)]
pub(super) struct DraftValue {
    pub(super) state: ValueState,
    pub(super) text: String,
    pub(super) unit: ContextUnit,
}

impl DraftValue {
    fn from_text(value: &ContextValue<String>) -> Self {
        Self {
            state: ValueState::from_value(value),
            text: match value {
                ContextValue::Known(value) => value.clone(),
                ContextValue::Unknown | ContextValue::NotApplicable => String::new(),
            },
            unit: ContextUnit::Unspecified,
        }
    }

    fn from_quantity(value: &ContextValue<ContextQuantity>) -> Self {
        let (text, unit) = match value {
            ContextValue::Known(value) => (value.value.to_string(), value.unit),
            ContextValue::Unknown | ContextValue::NotApplicable => {
                (String::new(), ContextUnit::Unspecified)
            }
        };
        Self {
            state: ValueState::from_value(value),
            text,
            unit,
        }
    }

    fn context_text(&self) -> ContextValue<String> {
        match self.state {
            ValueState::Unknown => ContextValue::Unknown,
            ValueState::NotApplicable => ContextValue::NotApplicable,
            ValueState::Supplied => ContextValue::Known(self.text.clone()),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct DraftFields {
    skin_sample: DraftValue,
    drift_rate: DraftValue,
    contact_force: DraftValue,
    contact_timing: DraftValue,
    calibration_reference: DraftValue,
    reference_channel: DraftValue,
    rig_identity: DraftValue,
    profile_identity: DraftValue,
    profile_sha256: DraftValue,
}

impl DraftFields {
    fn from_context(context: &RecordingContext) -> Self {
        Self {
            skin_sample: DraftValue::from_text(&context.skin_sample),
            drift_rate: DraftValue::from_quantity(&context.drift_rate),
            contact_force: DraftValue::from_quantity(&context.contact_force),
            contact_timing: DraftValue::from_quantity(&context.contact_timing),
            calibration_reference: DraftValue::from_text(&context.calibration_reference),
            reference_channel: DraftValue::from_text(&context.reference_channel),
            rig_identity: DraftValue::from_text(&context.rig_identity),
            profile_identity: DraftValue::from_text(&context.profile_identity),
            profile_sha256: DraftValue::from_text(&context.profile_sha256),
        }
    }

    pub(super) fn get(&self, field: Field) -> &DraftValue {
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

    pub(super) fn get_mut(&mut self, field: Field) -> &mut DraftValue {
        match field {
            Field::Skin => &mut self.skin_sample,
            Field::Drift => &mut self.drift_rate,
            Field::Force => &mut self.contact_force,
            Field::Timing => &mut self.contact_timing,
            Field::Calibration => &mut self.calibration_reference,
            Field::Reference => &mut self.reference_channel,
            Field::Rig => &mut self.rig_identity,
            Field::Profile => &mut self.profile_identity,
            Field::Hash => &mut self.profile_sha256,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FieldIssue {
    pub(super) field: Field,
    pub(super) message: String,
}

#[derive(Clone, Debug)]
pub(super) struct ContextDraft {
    pub(super) intent: RecordingIntent,
    pub(super) loading: LoadingMode,
    pub(super) calibration: CalibrationStatus,
    values: DraftFields,
}

fn field_for_validation_error(error: &str) -> Option<Field> {
    error
        .strip_prefix("recording context ")
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(Field::from_key)
        .or_else(|| {
            Field::ALL
                .into_iter()
                .find(|field| error.contains(field.key()))
        })
}

fn validate_text_field(field: Field, value: &ContextValue<String>) -> Result<(), String> {
    let ContextValue::Known(text) = value else {
        return Ok(());
    };
    if text.trim().is_empty()
        || text.len() > MAX_CONTEXT_TEXT_BYTES
        || text.chars().any(char::is_control)
    {
        return Err(format!(
            "recording context {} requires nonempty text without control characters, at most {MAX_CONTEXT_TEXT_BYTES} UTF-8 bytes",
            field.key()
        ));
    }
    if field == Field::Hash
        && (text.len() != 64
            || !text
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()))
    {
        return Err(
            "recording context profile_sha256 requires 64 lowercase hexadecimal characters".into(),
        );
    }
    Ok(())
}

fn validate_quantity_field(
    field: Field,
    value: &ContextValue<ContextQuantity>,
) -> Result<(), String> {
    let ContextValue::Known(quantity) = value else {
        return Ok(());
    };
    if !quantity.value.is_finite() || quantity.value.abs() > 1e12 {
        return Err(format!(
            "recording context {} must be finite with magnitude at most 1e12",
            field.key()
        ));
    }
    if !field.units().contains(&quantity.unit) {
        return Err(format!(
            "recording context {} has incompatible unit {}",
            field.key(),
            quantity.unit.as_str()
        ));
    }
    if field == Field::Timing && quantity.value < 0.0 {
        return Err("recording context contact_timing cannot be negative".into());
    }
    Ok(())
}

impl ContextDraft {
    pub(super) fn new(context: &RecordingContext) -> Self {
        Self {
            intent: context.intent,
            loading: context.loading_mode,
            calibration: context.calibration_status,
            values: DraftFields::from_context(context),
        }
    }

    pub(super) fn value(&self, field: Field) -> &DraftValue {
        self.values.get(field)
    }

    pub(super) fn value_mut(&mut self, field: Field) -> &mut DraftValue {
        self.values.get_mut(field)
    }

    fn convert_text(&self, field: Field, issues: &mut Vec<FieldIssue>) -> ContextValue<String> {
        let value = self.value(field).context_text();
        if let Err(error) = validate_text_field(field, &value) {
            issues.push(FieldIssue {
                field,
                message: format!(
                    "{error}. Correct this value, or choose Unknown or Not applicable."
                ),
            });
        }
        value
    }

    fn convert_quantity(
        &self,
        field: Field,
        issues: &mut Vec<FieldIssue>,
    ) -> ContextValue<ContextQuantity> {
        let value = self.value(field);
        match value.state {
            ValueState::Unknown => ContextValue::Unknown,
            ValueState::NotApplicable => ContextValue::NotApplicable,
            ValueState::Supplied => match value.text.trim().parse::<f64>() {
                Ok(number) => {
                    let converted = ContextValue::Known(ContextQuantity {
                        value: number,
                        unit: value.unit,
                    });
                    if let Err(error) = validate_quantity_field(field, &converted) {
                        issues.push(FieldIssue {
                            field,
                            message: format!(
                                "{error}. Correct this value, or choose Unknown or Not applicable."
                            ),
                        });
                    }
                    converted
                }
                Err(_) => {
                    issues.push(FieldIssue {
                        field,
                        message: "Enter a number, or choose Unknown or Not applicable.".into(),
                    });
                    ContextValue::Unknown
                }
            },
        }
    }

    pub(super) fn context(&self) -> Result<RecordingContext, Vec<FieldIssue>> {
        let mut issues = Vec::new();
        let skin_sample = self.convert_text(Field::Skin, &mut issues);
        let drift_rate = self.convert_quantity(Field::Drift, &mut issues);
        let contact_force = self.convert_quantity(Field::Force, &mut issues);
        let contact_timing = self.convert_quantity(Field::Timing, &mut issues);
        let calibration_reference = self.convert_text(Field::Calibration, &mut issues);
        let reference_channel = self.convert_text(Field::Reference, &mut issues);
        let rig_identity = self.convert_text(Field::Rig, &mut issues);
        let profile_identity = self.convert_text(Field::Profile, &mut issues);
        let profile_sha256 = self.convert_text(Field::Hash, &mut issues);
        if self.calibration == CalibrationStatus::OperatorDeclaredCalibrated
            && !matches!(&calibration_reference, ContextValue::Known(_))
        {
            issues.push(FieldIssue {
                field: Field::Calibration,
                message: "Supply the calibration reference, or change calibration status to Unknown, Not applicable or Uncalibrated.".into(),
            });
        }
        if !issues.is_empty() {
            return Err(issues);
        }
        let context = RecordingContext {
            intent: self.intent,
            loading_mode: self.loading,
            calibration_status: self.calibration,
            skin_sample,
            drift_rate,
            contact_force,
            contact_timing,
            calibration_reference,
            reference_channel,
            rig_identity,
            profile_identity,
            profile_sha256,
        };
        if let Err(error) = context.validate() {
            let error = error.to_string();
            let field = field_for_validation_error(&error).unwrap_or(Field::Calibration);
            return Err(vec![FieldIssue {
                field,
                message: format!(
                    "{error}. Correct this value, or choose Unknown or Not applicable."
                ),
            }]);
        }
        Ok(context)
    }
}

pub(super) fn unit_label(unit: ContextUnit) -> &'static str {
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

pub(super) fn draft_value_display(field: Field, value: &DraftValue) -> (String, Option<String>) {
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
        ValueState::Supplied if !field.is_quantity() => (value.text.clone(), None),
        ValueState::Supplied if value.unit == ContextUnit::Unspecified => (
            value.text.clone(),
            Some("Choose a unit for this commanded value.".into()),
        ),
        ValueState::Supplied => (format!("{} {}", value.text, unit_label(value.unit)), None),
    }
}

fn named_field(key: &str) -> &str {
    Field::from_key(key).map(Field::label).unwrap_or(match key {
        "loading_mode" => "Loading mode",
        "calibration_status" => "Calibration status",
        _ => key,
    })
}

pub(super) fn completeness(context: &RecordingContext) -> String {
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

pub(super) fn intent_label(intent: RecordingIntent) -> &'static str {
    match intent {
        RecordingIntent::Bench => "Bench capture",
        RecordingIntent::ResearchDeclared => "Research, operator-declared",
    }
}

pub(super) fn loading_label(mode: LoadingMode) -> &'static str {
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

pub(super) fn calibration_label(status: CalibrationStatus) -> &'static str {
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

fn record_counts(validation: &ValidationEvidence) -> String {
    match (validation.event_count, validation.trigger_count) {
        (Some(events), Some(triggers)) => format!(
            "{} and {}",
            format_count(Some(events), CountUnit::Events),
            format_count(Some(triggers), CountUnit::TriggerEdges)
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
    for field in Field::ALL {
        let (value, detail) = draft_value_display(field, draft.value(field));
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
                .map(|count| format_count(Some(count), CountUnit::Events))
                .unwrap_or_else(|| "Not reported in this file.".into()),
        ))
        .row(EvidenceRow::new(
            "Trigger edges",
            validation
                .trigger_count
                .map(|count| format_count(Some(count), CountUnit::TriggerEdges))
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
                    format_count(
                        Some(capabilities.attributes.len() as u64),
                        CountUnit::Descriptors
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

pub(super) fn inspection_sections(
    provenance: &RecordingProvenance,
    bounded: bool,
) -> Vec<EvidenceSection> {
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

pub(super) fn admitted_sections(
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bench_unknown_and_explicit_not_applicable_are_preserved() {
        let mut draft = ContextDraft::new(&RecordingContext::default());
        assert_eq!(draft.context().unwrap(), RecordingContext::default());
        draft.value_mut(Field::Force).state = ValueState::NotApplicable;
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
            draft.value_mut(field).state = ValueState::Supplied;
        }
        draft.value_mut(Field::Force).text = "NaN".into();
        draft.value_mut(Field::Timing).text = "-1".into();
        draft.value_mut(Field::Timing).unit = ContextUnit::Seconds;
        draft.value_mut(Field::Hash).text = "not-a-hash".into();
        let issues = draft.context().unwrap_err();
        assert_eq!(
            issues.iter().map(|issue| issue.field).collect::<Vec<_>>(),
            [Field::Force, Field::Timing, Field::Hash]
        );
        draft.value_mut(Field::Force).text = "4.2".into();
        draft.value_mut(Field::Force).unit = ContextUnit::RawCounts;
        draft.value_mut(Field::Timing).text = "1".into();
        draft.value_mut(Field::Hash).state = ValueState::Unknown;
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
        draft.value_mut(Field::Calibration).state = ValueState::Supplied;
        draft.value_mut(Field::Calibration).text = "calibration-record-17".into();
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
        let (value, reason) = draft_value_display(Field::Force, draft.value(Field::Force));
        assert_eq!(value, "Unknown");
        assert_eq!(
            reason.as_deref(),
            Some("No commanded contact-force setting was declared.")
        );
        draft.value_mut(Field::Force).state = ValueState::NotApplicable;
        let (value, reason) = draft_value_display(Field::Force, draft.value(Field::Force));
        assert_eq!(value, "Not applicable");
        assert_eq!(
            reason.as_deref(),
            Some("The operator marked contact force as not applicable.")
        );
    }

    #[test]
    fn editor_anchors_follow_the_explicit_rendered_block_index_table() {
        let expected = [
            Some(Anchor::Summary),
            None,
            Some(Anchor::Intent),
            Some(Anchor::Loading),
            Some(Anchor::Field(Field::Skin)),
            None,
            Some(Anchor::Field(Field::Drift)),
            Some(Anchor::Field(Field::Force)),
            Some(Anchor::Field(Field::Timing)),
            None,
            Some(Anchor::Calibration),
            Some(Anchor::Field(Field::Calibration)),
            Some(Anchor::Field(Field::Reference)),
            None,
            Some(Anchor::Field(Field::Rig)),
            Some(Anchor::Field(Field::Profile)),
            Some(Anchor::Field(Field::Hash)),
            None,
        ];
        assert_eq!(EDITOR_BLOCKS.len(), expected.len());
        assert_eq!(EDITOR_BLOCKS.map(EditorBlock::anchor), expected);
        let mut anchored = Vec::new();
        for (index, anchor) in expected.into_iter().enumerate() {
            let Some(anchor) = anchor else {
                continue;
            };
            assert!(!anchored.contains(&anchor));
            assert_eq!(anchor_index(anchor), Some(index));
            anchored.push(anchor);
        }
        assert_eq!(anchored.len(), 13);
        assert_eq!(anchor_index(Anchor::Field(Field::Hash)), Some(16));
        assert_eq!(anchor_index(Anchor::Field(Field::Skin)), Some(4));
    }

    #[test]
    fn validated_record_counts_scale_compactly_in_summary_and_validation_rows() {
        let validation = ValidationEvidence {
            event_count: Some(1_234_567_890),
            trigger_count: Some(25_000),
            ..Default::default()
        };
        assert_eq!(
            record_counts(&validation),
            "1.2 G events and 25.0 k trigger edges"
        );
        let section = validation_section(&validation);
        let events = section
            .rows
            .iter()
            .find(|row| row.label == "Validated events")
            .expect("validated events row");
        let triggers = section
            .rows
            .iter()
            .find(|row| row.label == "Trigger edges")
            .expect("trigger edges row");
        assert_eq!(events.value, "1.2 G events");
        assert_eq!(triggers.value, "25.0 k trigger edges");
    }
}
