use native_stream_types::recording_context::{
    CalibrationStatus, ContextField, ContextFieldDescriptor, ContextQuantity, ContextUnit,
    ContextValue, LoadingMode, MissingResearchField, QuantityField, RecordingContext,
    RecordingContextError, RecordingIntent, TextField,
};

pub type Field = ContextField;

pub trait FieldPresentation {
    fn label(self) -> &'static str;
    fn help(self) -> &'static str;
    fn unknown_reason(self) -> &'static str;
    fn not_applicable_reason(self) -> &'static str;
}

impl FieldPresentation for Field {
    fn label(self) -> &'static str {
        match self {
            Self::Text(TextField::SkinSample) => "Skin sample",
            Self::Quantity(QuantityField::DriftRate) => "Commanded drift rate",
            Self::Quantity(QuantityField::ContactForce) => "Contact-force setting",
            Self::Quantity(QuantityField::ContactTiming) => "Contact-timing setting",
            Self::Text(TextField::CalibrationReference) => "Calibration reference",
            Self::Text(TextField::ReferenceChannel) => "Reference channel",
            Self::Text(TextField::RigIdentity) => "Rig identity",
            Self::Text(TextField::ProfileIdentity) => "Profile identity",
            Self::Text(TextField::ProfileSha256) => "Profile SHA-256",
        }
    }

    fn help(self) -> &'static str {
        match self {
            Self::Text(TextField::SkinSample) => {
                "Identify the sample used. Keep Unknown if it has not been identified."
            }
            Self::Quantity(QuantityField::DriftRate) => {
                "Commanded setting, not measured drift. Choose a unit when supplying a number."
            }
            Self::Quantity(QuantityField::ContactForce) => {
                "Commanded setting. Raw counts do not establish calibrated force."
            }
            Self::Quantity(QuantityField::ContactTiming) => {
                "Nonnegative commanded timing. This does not replace recorded sensor-clock trigger edges."
            }
            Self::Text(TextField::CalibrationReference) => {
                "Identify the calibration record. Required for operator-declared calibration."
            }
            Self::Text(TextField::ReferenceChannel) => {
                "Identify the timing channel. Mark Not applicable when no contact or channel applies."
            }
            Self::Text(TextField::RigIdentity) => {
                "Identify the rig configuration used for this recording."
            }
            Self::Text(TextField::ProfileIdentity) => {
                "Identify the schedule or profile used. Include its path if known."
            }
            Self::Text(TextField::ProfileSha256) => {
                "Supply the profile's 64-character lowercase SHA-256. No hash is inferred from its name."
            }
        }
    }

    fn unknown_reason(self) -> &'static str {
        match self {
            Self::Text(TextField::SkinSample) => "No sample identity was declared.",
            Self::Quantity(QuantityField::DriftRate) => "No commanded drift rate was declared.",
            Self::Quantity(QuantityField::ContactForce) => {
                "No commanded contact-force setting was declared."
            }
            Self::Quantity(QuantityField::ContactTiming) => {
                "No commanded contact-timing setting was declared."
            }
            Self::Text(TextField::CalibrationReference) => "No calibration record was identified.",
            Self::Text(TextField::ReferenceChannel) => "No reference timing channel was declared.",
            Self::Text(TextField::RigIdentity) => "No rig identity was declared.",
            Self::Text(TextField::ProfileIdentity) => "No profile identity was declared.",
            Self::Text(TextField::ProfileSha256) => "No profile SHA-256 was declared.",
        }
    }

    fn not_applicable_reason(self) -> &'static str {
        match self {
            Self::Text(TextField::SkinSample) => {
                "The operator marked sample identity as not applicable."
            }
            Self::Quantity(QuantityField::DriftRate) => {
                "The operator marked commanded drift as not applicable."
            }
            Self::Quantity(QuantityField::ContactForce) => {
                "The operator marked contact force as not applicable."
            }
            Self::Quantity(QuantityField::ContactTiming) => {
                "The operator marked contact timing as not applicable."
            }
            Self::Text(TextField::CalibrationReference) => {
                "The operator marked calibration reference as not applicable."
            }
            Self::Text(TextField::ReferenceChannel) => {
                "The operator marked reference channel as not applicable."
            }
            Self::Text(TextField::RigIdentity) => {
                "The operator marked rig identity as not applicable."
            }
            Self::Text(TextField::ProfileIdentity) => {
                "The operator marked profile identity as not applicable."
            }
            Self::Text(TextField::ProfileSha256) => {
                "The operator marked the profile hash as not applicable."
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueState {
    Unknown,
    NotApplicable,
    Supplied,
}

impl ValueState {
    pub const ALL: [ValueState; 3] = [
        ValueState::Unknown,
        ValueState::NotApplicable,
        ValueState::Supplied,
    ];

    pub fn label(self) -> &'static str {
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

#[derive(Clone, Debug, PartialEq)]
pub struct DraftValue {
    pub state: ValueState,
    pub text: String,
    pub unit: ContextUnit,
}

impl DraftValue {
    fn from_text(value: &ContextValue<String>) -> Self {
        let state = ValueState::from_value(value);
        let text = match value {
            ContextValue::Known(inner) => inner.clone(),
            ContextValue::Unknown | ContextValue::NotApplicable => String::new(),
        };
        Self {
            state,
            text,
            unit: ContextUnit::Unspecified,
        }
    }

    fn from_quantity(value: &ContextValue<ContextQuantity>) -> Self {
        let state = ValueState::from_value(value);
        let (text, unit) = match value {
            ContextValue::Known(quantity) => (quantity.value.to_string(), quantity.unit),
            ContextValue::Unknown | ContextValue::NotApplicable => {
                (String::new(), ContextUnit::Unspecified)
            }
        };
        Self { state, text, unit }
    }

    pub fn context_text(&self) -> ContextValue<String> {
        match self.state {
            ValueState::Unknown => ContextValue::Unknown,
            ValueState::NotApplicable => ContextValue::NotApplicable,
            ValueState::Supplied => ContextValue::Known(self.text.clone()),
        }
    }
}

#[derive(Clone, Debug)]
pub struct DraftFields {
    values: [DraftValue; Field::COUNT],
}

impl DraftFields {
    fn from_context(context: &RecordingContext) -> Self {
        let values = Field::ALL.map(|field| match field.descriptor() {
            ContextFieldDescriptor::Text {
                field: text_field, ..
            } => DraftValue::from_text(text_field.value(context)),
            ContextFieldDescriptor::Quantity {
                field: quantity_field,
                ..
            } => DraftValue::from_quantity(quantity_field.value(context)),
        });
        Self { values }
    }

    pub fn get(&self, field: Field) -> Option<&DraftValue> {
        self.values.get(field.index())
    }

    pub fn get_mut(&mut self, field: Field) -> Option<&mut DraftValue> {
        self.values.get_mut(field.index())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum FieldIssueKind {
    FieldUnavailable,
    NotANumber,
    Context(RecordingContextError),
}

#[derive(Clone, Debug, PartialEq)]
pub struct FieldIssue {
    pub field: Field,
    pub kind: FieldIssueKind,
}

impl FieldIssue {
    pub fn message(&self) -> String {
        match &self.kind {
            FieldIssueKind::FieldUnavailable => "This context field is unavailable.".into(),
            FieldIssueKind::NotANumber => {
                "Enter a number, or choose Unknown or Not applicable.".into()
            }
            FieldIssueKind::Context(RecordingContextError::MissingCalibrationReference) => {
                "Supply the calibration reference, or change calibration status to Unknown, Not applicable or Uncalibrated.".into()
            }
            FieldIssueKind::Context(error) => {
                format!("{error}. Correct this value, or choose Unknown or Not applicable.")
            }
        }
    }
}

impl std::fmt::Display for FieldIssue {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

#[derive(Clone, Debug)]
pub struct ContextDraft {
    pub intent: RecordingIntent,
    pub loading: LoadingMode,
    pub calibration: CalibrationStatus,
    values: DraftFields,
}

impl Default for ContextDraft {
    fn default() -> Self {
        Self::new(&RecordingContext::default())
    }
}

impl ContextDraft {
    pub fn new(context: &RecordingContext) -> Self {
        Self {
            intent: context.intent,
            loading: context.loading_mode,
            calibration: context.calibration_status,
            values: DraftFields::from_context(context),
        }
    }

    pub fn value(&self, field: Field) -> Option<&DraftValue> {
        self.values.get(field)
    }

    pub fn value_mut(&mut self, field: Field) -> Option<&mut DraftValue> {
        self.values.get_mut(field)
    }

    fn convert_text(
        &self,
        field: Field,
        text_field: TextField,
        issues: &mut Vec<FieldIssue>,
    ) -> ContextValue<String> {
        let Some(value) = self.value(field) else {
            issues.push(FieldIssue {
                field,
                kind: FieldIssueKind::FieldUnavailable,
            });
            return ContextValue::Unknown;
        };
        let context_value = value.context_text();
        if let Err(error) = text_field.validate(&context_value) {
            issues.push(validation_issue(error));
        }
        context_value
    }

    fn convert_quantity(
        &self,
        field: Field,
        quantity_field: QuantityField,
        issues: &mut Vec<FieldIssue>,
    ) -> ContextValue<ContextQuantity> {
        let Some(value) = self.value(field) else {
            issues.push(FieldIssue {
                field,
                kind: FieldIssueKind::FieldUnavailable,
            });
            return ContextValue::Unknown;
        };
        match value.state {
            ValueState::Unknown => ContextValue::Unknown,
            ValueState::NotApplicable => ContextValue::NotApplicable,
            ValueState::Supplied => match value.text.trim().parse::<f64>() {
                Ok(number) => {
                    let converted = ContextValue::Known(ContextQuantity {
                        value: number,
                        unit: value.unit,
                    });
                    if let Err(error) = quantity_field.validate(&converted) {
                        issues.push(validation_issue(error));
                    }
                    converted
                }
                Err(_) => {
                    issues.push(FieldIssue {
                        field,
                        kind: FieldIssueKind::NotANumber,
                    });
                    ContextValue::Unknown
                }
            },
        }
    }

    pub fn context(&self) -> Result<RecordingContext, Vec<FieldIssue>> {
        let mut issues = Vec::new();
        let mut context = RecordingContext {
            intent: self.intent,
            loading_mode: self.loading,
            calibration_status: self.calibration,
            ..RecordingContext::default()
        };
        for field in Field::ALL {
            match field.descriptor() {
                ContextFieldDescriptor::Text {
                    field: text_field, ..
                } => {
                    let value = self.convert_text(field, text_field, &mut issues);
                    text_field.assign(&mut context, value);
                }
                ContextFieldDescriptor::Quantity {
                    field: quantity_field,
                    ..
                } => {
                    let value = self.convert_quantity(field, quantity_field, &mut issues);
                    quantity_field.assign(&mut context, value);
                }
            }
        }
        if let Err(error) = context.validate_checked() {
            let issue = validation_issue(error);
            if !issues.iter().any(|existing| existing.field == issue.field) {
                issues.push(issue);
            }
        }
        if issues.is_empty() {
            Ok(context)
        } else {
            Err(issues)
        }
    }
}

pub fn validation_issue(error: RecordingContextError) -> FieldIssue {
    let field = match error.context_field() {
        Some(context_field) => context_field,
        None => Field::Text(TextField::CalibrationReference),
    };
    FieldIssue {
        field,
        kind: FieldIssueKind::Context(error),
    }
}

pub fn unit_label(unit: ContextUnit) -> &'static str {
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

pub fn draft_value_display(field: Field, value: &DraftValue) -> (String, Option<String>) {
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

fn named_field(field: MissingResearchField) -> &'static str {
    match field {
        MissingResearchField::LoadingMode => "Loading mode",
        MissingResearchField::Context(context_field) => context_field.label(),
        MissingResearchField::CalibrationStatus => "Calibration status",
    }
}

pub fn completeness(context: &RecordingContext) -> String {
    let missing = context.missing_research_context_fields();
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

pub fn intent_label(intent: RecordingIntent) -> &'static str {
    match intent {
        RecordingIntent::Bench => "Bench capture",
        RecordingIntent::ResearchDeclared => "Research, operator-declared",
    }
}

pub fn loading_label(mode: LoadingMode) -> &'static str {
    match mode {
        LoadingMode::Unknown => "Unknown",
        LoadingMode::NotApplicable => "Not applicable",
        LoadingMode::NoContact => "No contact",
        LoadingMode::Pressure => "Pressure",
        LoadingMode::Shear => "Shear",
        LoadingMode::Combined => "Combined",
    }
}

pub fn loading_detail(mode: LoadingMode) -> &'static str {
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

pub fn calibration_label(status: CalibrationStatus) -> &'static str {
    match status {
        CalibrationStatus::Unknown => "Unknown",
        CalibrationStatus::NotApplicable => "Not applicable",
        CalibrationStatus::Uncalibrated => "Uncalibrated",
        CalibrationStatus::OperatorDeclaredCalibrated => "Calibrated, operator-declared",
    }
}

pub fn calibration_detail(status: CalibrationStatus) -> &'static str {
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

pub const INTENT_CHOICES: [RecordingIntent; 2] =
    [RecordingIntent::Bench, RecordingIntent::ResearchDeclared];

pub const LOADING_CHOICES: [LoadingMode; 6] = [
    LoadingMode::Unknown,
    LoadingMode::NotApplicable,
    LoadingMode::NoContact,
    LoadingMode::Pressure,
    LoadingMode::Shear,
    LoadingMode::Combined,
];

pub const CALIBRATION_CHOICES: [CalibrationStatus; 4] = [
    CalibrationStatus::Unknown,
    CalibrationStatus::NotApplicable,
    CalibrationStatus::Uncalibrated,
    CalibrationStatus::OperatorDeclaredCalibrated,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChoiceGroup {
    Intent,
    Loading,
    Calibration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditorAnchor {
    Summary,
    Intent,
    Loading,
    Calibration,
    Field(Field),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditorBlock {
    Summary,
    Heading(&'static str),
    Choice(ChoiceGroup),
    Field(Field),
    Note,
}

impl EditorBlock {
    pub fn anchor(self) -> Option<EditorAnchor> {
        match self {
            Self::Summary => Some(EditorAnchor::Summary),
            Self::Heading(_) | Self::Note => None,
            Self::Choice(ChoiceGroup::Intent) => Some(EditorAnchor::Intent),
            Self::Choice(ChoiceGroup::Loading) => Some(EditorAnchor::Loading),
            Self::Choice(ChoiceGroup::Calibration) => Some(EditorAnchor::Calibration),
            Self::Field(field) => Some(EditorAnchor::Field(field)),
        }
    }
}

pub const EDITOR_BLOCKS: [EditorBlock; 18] = [
    EditorBlock::Summary,
    EditorBlock::Heading("Intent and sample"),
    EditorBlock::Choice(ChoiceGroup::Intent),
    EditorBlock::Choice(ChoiceGroup::Loading),
    EditorBlock::Field(Field::Text(TextField::SkinSample)),
    EditorBlock::Heading("Commanded settings"),
    EditorBlock::Field(Field::Quantity(QuantityField::DriftRate)),
    EditorBlock::Field(Field::Quantity(QuantityField::ContactForce)),
    EditorBlock::Field(Field::Quantity(QuantityField::ContactTiming)),
    EditorBlock::Heading("Calibration and reference"),
    EditorBlock::Choice(ChoiceGroup::Calibration),
    EditorBlock::Field(Field::Text(TextField::CalibrationReference)),
    EditorBlock::Field(Field::Text(TextField::ReferenceChannel)),
    EditorBlock::Heading("Rig and profile"),
    EditorBlock::Field(Field::Text(TextField::RigIdentity)),
    EditorBlock::Field(Field::Text(TextField::ProfileIdentity)),
    EditorBlock::Field(Field::Text(TextField::ProfileSha256)),
    EditorBlock::Note,
];

pub fn anchor_index(anchor: EditorAnchor) -> Option<usize> {
    EDITOR_BLOCKS
        .iter()
        .position(|block| block.anchor() == Some(anchor))
}

pub fn field_state_line(field: Field, value: &DraftValue) -> String {
    let (summary, reason) = draft_value_display(field, value);
    match (&reason, value.state) {
        (Some(reason), ValueState::Supplied) => {
            format!("{}: {summary}. {reason}", value.state.label())
        }
        (Some(reason), _) => format!("{}. {reason}", value.state.label()),
        (None, _) => format!("{}: {summary}", value.state.label()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expect_context(
        draft: &ContextDraft,
    ) -> Result<RecordingContext, Box<dyn std::error::Error>> {
        match draft.context() {
            Ok(context) => Ok(context),
            Err(issues) => Err(Box::new(std::io::Error::other(format!(
                "unexpected validation issues: {}",
                issues.len()
            )))),
        }
    }

    #[test]
    fn bench_unknown_and_explicit_not_applicable_are_preserved()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut draft = ContextDraft::new(&RecordingContext::default());
        assert_eq!(expect_context(&draft)?, RecordingContext::default());
        let contact_force = draft
            .value_mut(Field::Quantity(QuantityField::ContactForce))
            .ok_or("contact force draft field")?;
        contact_force.state = ValueState::NotApplicable;
        let context = expect_context(&draft)?;
        assert_eq!(context.contact_force, ContextValue::NotApplicable);
        assert_eq!(context.contact_timing, ContextValue::Unknown);
        let missing = context.missing_research_context_fields();
        assert!(
            !missing.contains(&MissingResearchField::Context(Field::Quantity(
                QuantityField::ContactForce
            )))
        );
        assert!(
            missing.contains(&MissingResearchField::Context(Field::Quantity(
                QuantityField::ContactTiming
            )))
        );
        Ok(())
    }

    #[test]
    fn validation_collects_numeric_unit_and_hash_failures_and_recovers()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut draft = ContextDraft::new(&RecordingContext::default());
        for field in [
            Field::Quantity(QuantityField::ContactForce),
            Field::Quantity(QuantityField::ContactTiming),
            Field::Text(TextField::ProfileSha256),
        ] {
            draft.value_mut(field).ok_or("draft field")?.state = ValueState::Supplied;
        }
        draft
            .value_mut(Field::Quantity(QuantityField::ContactForce))
            .ok_or("contact force draft field")?
            .text = "NaN".into();
        draft
            .value_mut(Field::Quantity(QuantityField::ContactTiming))
            .ok_or("contact timing draft field")?
            .text = "-1".into();
        draft
            .value_mut(Field::Quantity(QuantityField::ContactTiming))
            .ok_or("contact timing draft field")?
            .unit = ContextUnit::Seconds;
        draft
            .value_mut(Field::Text(TextField::ProfileSha256))
            .ok_or("profile hash draft field")?
            .text = "not-a-hash".into();
        let issues = draft.context().err().ok_or("invalid context")?;
        assert_eq!(
            issues.iter().map(|issue| issue.field).collect::<Vec<_>>(),
            [
                Field::Quantity(QuantityField::ContactForce),
                Field::Quantity(QuantityField::ContactTiming),
                Field::Text(TextField::ProfileSha256)
            ]
        );
        assert!(issues.iter().all(|issue| {
            issue
                .message()
                .ends_with(". Correct this value, or choose Unknown or Not applicable.")
        }));
        draft
            .value_mut(Field::Quantity(QuantityField::ContactForce))
            .ok_or("contact force draft field")?
            .text = "4.2".into();
        draft
            .value_mut(Field::Quantity(QuantityField::ContactForce))
            .ok_or("contact force draft field")?
            .unit = ContextUnit::RawCounts;
        draft
            .value_mut(Field::Quantity(QuantityField::ContactTiming))
            .ok_or("contact timing draft field")?
            .text = "1".into();
        draft
            .value_mut(Field::Text(TextField::ProfileSha256))
            .ok_or("profile hash draft field")?
            .state = ValueState::Unknown;
        let context = expect_context(&draft)?;
        assert_eq!(
            context.contact_force,
            ContextValue::Known(ContextQuantity {
                value: 4.2,
                unit: ContextUnit::RawCounts
            })
        );
        Ok(())
    }

    #[test]
    fn validation_reports_typed_calibration_error_alongside_field_errors()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut draft = ContextDraft::new(&RecordingContext::default());
        draft.calibration = CalibrationStatus::OperatorDeclaredCalibrated;
        let contact_force = draft
            .value_mut(Field::Quantity(QuantityField::ContactForce))
            .ok_or("contact force draft field")?;
        contact_force.state = ValueState::Supplied;
        contact_force.text = "not-a-number".into();
        let issues = draft.context().err().ok_or("invalid context")?;
        assert_eq!(
            issues.iter().map(|issue| issue.field).collect::<Vec<_>>(),
            [
                Field::Quantity(QuantityField::ContactForce),
                Field::Text(TextField::CalibrationReference)
            ]
        );
        assert_eq!(
            issues.first().ok_or("contact force issue")?.message(),
            "Enter a number, or choose Unknown or Not applicable."
        );
        assert_eq!(
            issues.get(1).ok_or("calibration reference issue")?.kind,
            FieldIssueKind::Context(RecordingContextError::MissingCalibrationReference)
        );
        assert_eq!(
            issues
                .get(1)
                .ok_or("calibration reference issue")?
                .message(),
            "Supply the calibration reference, or change calibration status to Unknown, Not applicable or Uncalibrated."
        );
        Ok(())
    }

    #[test]
    fn calibration_requires_reference_and_complete_context_never_claims_validation()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut draft = ContextDraft::new(&RecordingContext::default());
        draft.calibration = CalibrationStatus::OperatorDeclaredCalibrated;
        let issues = draft
            .context()
            .err()
            .ok_or("missing calibration reference")?;
        assert_eq!(issues.len(), 1);
        let issue = issues.first().ok_or("calibration reference issue")?;
        assert_eq!(issue.field, Field::Text(TextField::CalibrationReference));
        assert_eq!(
            issue.message(),
            "Supply the calibration reference, or change calibration status to Unknown, Not applicable or Uncalibrated."
        );
        let reference = draft
            .value_mut(Field::Text(TextField::CalibrationReference))
            .ok_or("calibration reference draft field")?;
        reference.state = ValueState::Supplied;
        reference.text = "calibration-record-17".into();
        expect_context(&draft)?;
        let context = RecordingContext {
            intent: RecordingIntent::ResearchDeclared,
            ..Default::default()
        };
        assert!(completeness(&context).contains("Skin sample"));
        Ok(())
    }

    #[test]
    fn unknown_and_not_applicable_values_carry_explicit_reasons()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut draft = ContextDraft::new(&RecordingContext::default());
        let contact_force = draft
            .value(Field::Quantity(QuantityField::ContactForce))
            .ok_or("contact force draft field")?;
        let (display_value, reason) =
            draft_value_display(Field::Quantity(QuantityField::ContactForce), contact_force);
        assert_eq!(display_value, "Unknown");
        assert_eq!(
            reason.as_deref(),
            Some("No commanded contact-force setting was declared.")
        );
        draft
            .value_mut(Field::Quantity(QuantityField::ContactForce))
            .ok_or("contact force draft field")?
            .state = ValueState::NotApplicable;
        let not_applicable_force = draft
            .value(Field::Quantity(QuantityField::ContactForce))
            .ok_or("contact force draft field")?;
        let (na_value, na_reason) = draft_value_display(
            Field::Quantity(QuantityField::ContactForce),
            not_applicable_force,
        );
        assert_eq!(na_value, "Not applicable");
        assert_eq!(
            na_reason.as_deref(),
            Some("The operator marked contact force as not applicable.")
        );
        Ok(())
    }

    #[test]
    fn editor_anchors_follow_the_explicit_rendered_block_index_table()
    -> Result<(), Box<dyn std::error::Error>> {
        let expected = [
            Some(EditorAnchor::Summary),
            None,
            Some(EditorAnchor::Intent),
            Some(EditorAnchor::Loading),
            Some(EditorAnchor::Field(Field::Text(TextField::SkinSample))),
            None,
            Some(EditorAnchor::Field(Field::Quantity(
                QuantityField::DriftRate,
            ))),
            Some(EditorAnchor::Field(Field::Quantity(
                QuantityField::ContactForce,
            ))),
            Some(EditorAnchor::Field(Field::Quantity(
                QuantityField::ContactTiming,
            ))),
            None,
            Some(EditorAnchor::Calibration),
            Some(EditorAnchor::Field(Field::Text(
                TextField::CalibrationReference,
            ))),
            Some(EditorAnchor::Field(Field::Text(
                TextField::ReferenceChannel,
            ))),
            None,
            Some(EditorAnchor::Field(Field::Text(TextField::RigIdentity))),
            Some(EditorAnchor::Field(Field::Text(TextField::ProfileIdentity))),
            Some(EditorAnchor::Field(Field::Text(TextField::ProfileSha256))),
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
        assert_eq!(
            anchor_index(EditorAnchor::Field(Field::Text(TextField::ProfileSha256))),
            Some(16)
        );
        assert_eq!(
            anchor_index(EditorAnchor::Field(Field::Text(TextField::SkinSample))),
            Some(4)
        );
        Ok(())
    }
}
