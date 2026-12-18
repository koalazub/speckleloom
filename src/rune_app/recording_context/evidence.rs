use std::path::PathBuf;

use capture_protocol_core::configuration::{
    BiasField, Biases, ConfigurationState, DeviceCapabilities,
};
use capture_protocol_core::wire;
use native_stream_types::recording_context::{RecordingContext, RecordingIntent};

use super::model::{
    ContextDraft, Field, FieldPresentation, calibration_detail, calibration_label, completeness,
    draft_value_display, intent_label, loading_detail, loading_label,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NoticeCategory {
    Configuration,
    LegacyDeclaration,
    #[default]
    Inspection,
}

impl NoticeCategory {
    pub fn title(self) -> &'static str {
        match self {
            Self::Configuration => "Configuration provenance",
            Self::LegacyDeclaration => "Legacy declarations",
            Self::Inspection => "Inspection notes",
        }
    }

    pub fn summary(self) -> &'static str {
        match self {
            Self::Configuration => "Metadata written alongside the typed configuration evidence.",
            Self::LegacyDeclaration => {
                "Declared by an older recorder. These entries are not typed operator context."
            }
            Self::Inspection => "Additional notes produced while reading the recording.",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Configuration => "configuration-provenance",
            Self::LegacyDeclaration => "legacy-declarations",
            Self::Inspection => "inspection-notes",
        }
    }

    pub const ORDER: [NoticeCategory; 3] = [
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
    pub fn label(self) -> &'static str {
        match self {
            Self::Verified => "Completion markers verified",
            Self::LegacyUnknown => "Completion markers unavailable",
        }
    }

    pub fn detail(self) -> &'static str {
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

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ValidationEvidence {
    pub completion: Option<CompletionEvidence>,
    pub completion_detail: Option<String>,
    pub event_count: Option<u64>,
    pub trigger_count: Option<u64>,
    pub source_sha256: Option<String>,
    pub capabilities: Option<DeviceCapabilities>,
}

#[derive(Clone, Debug, Default, PartialEq)]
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
pub enum SectionId {
    File,
    Declaration,
    Configuration,
    Validation,
    Notices(NoticeCategory),
}

impl SectionId {
    pub fn key(self) -> &'static str {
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
pub struct EvidenceRow {
    pub label: String,
    pub value: String,
    pub detail: Option<String>,
    pub monospace: bool,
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
pub struct BiasRow {
    pub name: &'static str,
    pub register: &'static str,
    pub requested: i16,
    pub applied: Option<i16>,
    pub current: Option<i16>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BiasEvidence {
    pub applied_header: String,
    pub current_header: String,
    pub rows: Vec<BiasRow>,
    pub note: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvidenceSection {
    pub id: SectionId,
    pub title: &'static str,
    pub summary: Option<String>,
    pub rows: Vec<EvidenceRow>,
    pub bias: Option<BiasEvidence>,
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

pub fn evidence_text(sections: &[EvidenceSection]) -> String {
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

pub fn bias_cell(value: Option<i16>) -> String {
    match value {
        Some(recorded) => recorded.to_string(),
        None => "Not recorded".into(),
    }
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
enum EvidenceCountUnit {
    Events,
    TriggerEdges,
    Descriptors,
}

impl EvidenceCountUnit {
    fn singular_plural(self) -> (&'static str, &'static str) {
        match self {
            Self::Events => ("event", "events"),
            Self::TriggerEdges => ("trigger edge", "trigger edges"),
            Self::Descriptors => ("descriptor", "descriptors"),
        }
    }
}

fn compact_magnitude(value: u64) -> String {
    if value < 1_000 {
        return value.to_string();
    }
    const UNITS: [(u64, &str); 6] = [
        (1_000, "k"),
        (1_000_000, "M"),
        (1_000_000_000, "G"),
        (1_000_000_000_000, "T"),
        (1_000_000_000_000_000, "P"),
        (1_000_000_000_000_000_000, "E"),
    ];
    let mut unit_index = 0usize;
    for (index, (threshold, _)) in UNITS.iter().enumerate() {
        if value >= *threshold {
            unit_index = index;
        } else {
            break;
        }
    }
    let Some((mut unit_threshold, mut unit_label)) = UNITS.get(unit_index).copied() else {
        return value.to_string();
    };
    let mut scaled = value as f64 / unit_threshold as f64;
    if scaled >= 999.5
        && let Some((threshold, label)) = UNITS.get(unit_index + 1).copied()
    {
        unit_threshold = threshold;
        unit_label = label;
        scaled = value as f64 / unit_threshold as f64;
    }
    if scaled >= 100.0 {
        format!("{scaled:.0} {unit_label}")
    } else {
        format!("{scaled:.1} {unit_label}")
    }
}

fn format_evidence_count(value: Option<u64>, unit: EvidenceCountUnit) -> String {
    let Some(recorded) = value else {
        return "Unavailable".into();
    };
    let (singular, plural) = unit.singular_plural();
    if recorded == 1 {
        return format!("1 {singular}");
    }
    format!("{} {plural}", compact_magnitude(recorded))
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
    }
}

fn value_origin_label(origin: wire::ValueOrigin) -> &'static str {
    match origin {
        wire::ValueOrigin::Unknown => "Origin unknown",
        wire::ValueOrigin::DriverDefault => "Driver default",
        wire::ValueOrigin::ApplicationRequest => "Application request",
        wire::ValueOrigin::DeviceReadback => "Device readback",
        wire::ValueOrigin::ApplicationShadow => "Application shadow",
    }
}

fn readback_mode_label(mode: wire::ReadbackMode) -> &'static str {
    match mode {
        wire::ReadbackMode::Unknown => "Readback mode unknown",
        wire::ReadbackMode::DeviceReadback => "Device readback",
        wire::ReadbackMode::ApplicationShadow => "Application shadow",
        wire::ReadbackMode::Unavailable => "Readback unavailable",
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
    }
}

fn device_model_label(model: wire::DeviceModel) -> &'static str {
    match model {
        wire::DeviceModel::Unknown => "Device model unknown",
        wire::DeviceModel::PropheseeEvk4 => "Prophesee EVK4",
        wire::DeviceModel::PropheseeEvk3Hd => "Prophesee EVK3 HD",
    }
}

fn sensor_policy_label(policy: wire::SensorConfigurationPolicy) -> &'static str {
    match policy {
        wire::SensorConfigurationPolicy::FreezeDuringRecording => "Frozen while recording",
        wire::SensorConfigurationPolicy::ExplicitOverrideRequired => "Explicit override required",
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
            format_evidence_count(Some(events), EvidenceCountUnit::Events),
            format_evidence_count(Some(triggers), EvidenceCountUnit::TriggerEdges)
        ),
        _ => "Not reported in this file.".into(),
    }
}

fn configuration_summary(configuration: Option<&ConfigurationState>) -> String {
    let Some(recorded) = configuration else {
        return "Not recorded in this file.".into();
    };
    let status = apply_status_label(recorded.apply_status);
    if recorded.apply_status == wire::ApplyStatus::VerifiedReadback {
        return format!("{status}.");
    }
    let evidence = if recorded.current.is_some() {
        format!(
            "Current values: {}.",
            value_origin_label(recorded.current_origin)
        )
    } else if recorded.applied.is_some() {
        format!(
            "Applied values: {}.",
            value_origin_label(recorded.applied_origin)
        )
    } else {
        "No applied or current values were recorded.".into()
    };
    format!("{status}. {evidence}")
}

fn file_section(provenance: &RecordingProvenance) -> EvidenceSection {
    let name = match provenance
        .path
        .file_name()
        .and_then(|file_name| file_name.to_str())
    {
        Some(file_name) => file_name,
        None => "Recording file",
    };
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
    let Some(declared) = context else {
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
            intent_label(declared.intent),
        ))
        .row(EvidenceRow::detailed(
            "Loading mode",
            loading_label(declared.loading_mode),
            loading_detail(declared.loading_mode),
        ))
        .row(EvidenceRow::detailed(
            "Calibration status",
            calibration_label(declared.calibration_status),
            calibration_detail(declared.calibration_status),
        ));
    if declared.intent == RecordingIntent::ResearchDeclared {
        section = section.row(EvidenceRow::new(
            "Context completeness",
            completeness(declared),
        ));
    } else {
        section = section.row(EvidenceRow::new(
            "Context completeness",
            "Bench capture. Unknown values are allowed.",
        ));
    }
    let draft = ContextDraft::new(declared);
    for field in Field::ALL {
        let (value, detail) = match draft.value(field) {
            Some(draft_value) => draft_value_display(field, draft_value),
            None => (
                "Unavailable".into(),
                Some("This context field is unavailable.".into()),
            ),
        };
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

fn bias_rows(biases: &Biases) -> [(&'static str, &'static str, i16); BiasField::COUNT] {
    BiasField::ALL.map(|field| (field.context_label(), field.key(), field.value(biases)))
}

fn bias_evidence(configuration: &ConfigurationState) -> BiasEvidence {
    let applied = match configuration.applied.as_ref() {
        Some(state) => Some(bias_rows(&state.biases)),
        None => None,
    };
    let current = match configuration.current.as_ref() {
        Some(state) => Some(bias_rows(&state.biases)),
        None => None,
    };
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
            applied: applied
                .as_ref()
                .and_then(|values| values.get(index).map(|row| row.2)),
            current: current
                .as_ref()
                .and_then(|values| values.get(index).map(|row| row.2)),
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
    let Some(recorded) = configuration else {
        return section.row(EvidenceRow::detailed(
            "Recording-start configuration",
            "Not recorded in this file.",
            "No bias values, application status or device readback are inferred.",
        ));
    };
    let applied_detail = match recorded.applied.as_ref() {
        Some(_) => format!(
            "{} record.",
            value_origin_label(recorded.applied_origin)
        ),
        None => "No application record in this file.".into(),
    };
    let current_detail = match recorded.current.as_ref() {
        Some(_) => format!(
            "{} record.",
            value_origin_label(recorded.current_origin)
        ),
        None => "No current-value record in this file.".into(),
    };
    section = section
        .row(EvidenceRow::new(
            "Session generation",
            recorded.session_generation.to_string(),
        ))
        .row(EvidenceRow::detailed(
            "Request",
            recorded.request_id.to_string(),
            format!(
                "Acknowledged request {}.",
                recorded.acknowledged_request_id
            ),
        ))
        .row(EvidenceRow::detailed(
            "Apply status",
            apply_status_label(recorded.apply_status),
            apply_status_detail(recorded.apply_status),
        ))
        .row(EvidenceRow::detailed(
            "Applied values",
            if recorded.applied.is_some() {
                "Recorded"
            } else {
                "Not recorded"
            },
            applied_detail,
        ))
        .row(EvidenceRow::detailed(
            "Current values",
            if recorded.current.is_some() {
                "Recorded"
            } else {
                "Not recorded"
            },
            current_detail,
        ))
        .row(EvidenceRow::detailed(
            "Readback",
            readback_mode_label(recorded.readback_mode),
            readback_mode_detail(recorded.readback_mode),
        ))
        .row(EvidenceRow::detailed(
            "Sensor configuration policy",
            sensor_policy_label(recorded.recording.sensor_configuration_policy),
            "Policy recorded with the configuration.",
        ));
    if let Some(error) = &recorded.error {
        section = section.row(EvidenceRow::new(
            "Recorded configuration error",
            error.clone(),
        ));
    }
    section.bias(bias_evidence(recorded))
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
        match validation.completion {
            Some(completion) => completion.detail(),
            None => "The recording does not report a completion result.",
        },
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
            match validation.event_count {
                Some(count) => format_evidence_count(Some(count), EvidenceCountUnit::Events),
                None => "Not reported in this file.".into(),
            },
        ))
        .row(EvidenceRow::new(
            "Trigger edges",
            match validation.trigger_count {
                Some(count) => {
                    format_evidence_count(Some(count), EvidenceCountUnit::TriggerEdges)
                }
                None => "Not reported in this file.".into(),
            },
        ))
        .row(EvidenceRow::new(
            "Source SHA-256",
            match &validation.source_sha256 {
                Some(hash) => hash.clone(),
                None => "Not reported in this file.".into(),
            },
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
                    format_evidence_count(
                        Some(capabilities.attributes.len() as u64),
                        EvidenceCountUnit::Descriptors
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
    let limit = if bounded { MAX_NOTICE_ROWS } else { notices.len() };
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

pub fn inspection_sections(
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

pub fn admitted_sections(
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
        Some(recording_path) => {
            file.row(EvidenceRow::technical("Recording destination", recording_path))
        }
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
    use capture_protocol_core::configuration::{ConfigurationState, DeviceSensorConfiguration};
    use native_stream_types::recording_context::{ContextQuantity, ContextUnit, ContextValue};

    fn section(sections: &[EvidenceSection], id: SectionId) -> Result<&EvidenceSection, Box<dyn std::error::Error>> {
        match sections.iter().find(|section| section.id == id) {
            Some(found) => Ok(found),
            None => Err(Box::new(std::io::Error::other("missing section"))),
        }
    }

    #[test]
    fn inspection_bounds_notices_without_replacing_absent_context_or_losing_copy_data() -> Result<(), Box<dyn std::error::Error>> {
        let long_notice = "試料".repeat(MAX_NOTICE_CHARACTERS);
        let provenance = RecordingProvenance {
            path: "fixture.mcap".into(),
            context: None,
            configuration: None,
            validation: ValidationEvidence::default(),
            notices: vec![ProvenanceNotice::inspection(long_notice.clone()); MAX_NOTICE_ROWS + 1],
        };
        let displayed = inspection_sections(&provenance, true);
        let notes = section(&displayed, SectionId::Notices(NoticeCategory::Inspection))?;
        assert_eq!(notes.rows.len(), MAX_NOTICE_ROWS + 1);
        assert!(
            notes
                .rows
                .iter()
                .take(MAX_NOTICE_ROWS)
                .all(|row| row.value.ends_with("Copy provenance for the full text."))
        );
        assert_eq!(
            notes.rows.last().ok_or("additional entries row")?.label,
            "Additional entries"
        );
        let declaration = section(&displayed, SectionId::Declaration)?;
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
        Ok(())
    }

    #[test]
    fn inspection_separates_validation_configuration_and_declaration_notices() -> Result<(), Box<dyn std::error::Error>> {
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
        let configuration = section(&sections, SectionId::Notices(NoticeCategory::Configuration))?;
        assert_eq!(configuration.title, "Configuration provenance");
        assert_eq!(
            configuration.rows.first().ok_or("apply status row")?.label,
            "Apply status"
        );
        let legacy = section(
            &sections,
            SectionId::Notices(NoticeCategory::LegacyDeclaration),
        )?;
        assert_eq!(legacy.title, "Legacy declarations");
        assert_eq!(
            legacy.rows.first().ok_or("legacy value row")?.value,
            "Pressure"
        );
        let notes = section(&sections, SectionId::Notices(NoticeCategory::Inspection))?;
        assert_eq!(notes.title, "Inspection notes");
        assert_eq!(
            notes.rows.first().ok_or("inspection note row")?.label,
            "Inspection note"
        );
        Ok(())
    }

    #[test]
    fn inspection_preserves_requested_applied_and_shadow_origins_without_readback_claims() -> Result<(), Box<dyn std::error::Error>> {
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
        let configuration_evidence = section(&sections, SectionId::Configuration)?;
        let bias = configuration_evidence.bias.as_ref().ok_or("bias section")?;
        assert_eq!(bias.applied_header, "Applied (not recorded)");
        assert_eq!(bias.current_header, "Current (Application shadow)");
        let diff_on = bias
            .rows
            .iter()
            .find(|row| row.register == "diff_on")
            .ok_or("diff_on row")?;
        assert_eq!(diff_on.name, "ON threshold");
        assert_eq!(diff_on.requested, 77);
        assert_eq!(diff_on.applied, None);
        assert_eq!(diff_on.current, Some(66));
        assert!(configuration_evidence.rows.iter().any(|row| {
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
        Ok(())
    }

    #[test]
    fn calibration_requires_reference_and_complete_context_never_claims_validation() -> Result<(), Box<dyn std::error::Error>> {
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
            .ok_or("skin sample row")?;
        assert_eq!(skin.value, "Unknown");
        assert_eq!(
            skin.detail.as_deref(),
            Some("No sample identity was declared.")
        );
        Ok(())
    }

    #[test]
    fn legacy_unknown_completion_is_explicit_in_evidence_and_copy() -> Result<(), Box<dyn std::error::Error>> {
        let provenance = RecordingProvenance {
            path: "/records/legacy.mcap".into(),
            context: None,
            configuration: None,
            validation: ValidationEvidence {
                completion: Some(CompletionEvidence::LegacyUnknown),
                completion_detail: Some("legacy_unknown".into()),
                event_count: Some(64),
                trigger_count: Some(8),
                source_sha256: Some("d".repeat(64)),
                capabilities: None,
            },
            notices: vec![ProvenanceNotice::legacy("Loading mode", "Pressure")],
        };
        let sections = inspection_sections(&provenance, true);
        let validation = section(&sections, SectionId::Validation)?;
        let completion = validation
            .rows
            .iter()
            .find(|row| row.label == "Completion")
            .ok_or("completion row")?;
        assert_eq!(completion.value, "Completion markers unavailable");
        assert!(
            completion
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("predates completion markers"))
        );
        let copied = evidence_text(&inspection_sections(&provenance, false));
        assert!(copied.contains("legacy_unknown"));
        assert!(copied.contains("64 events and 8 trigger edges"));
        assert!(copied.contains("Legacy declarations"));
        Ok(())
    }

    #[test]
    fn validated_record_counts_scale_compactly_in_summary_and_validation_rows() -> Result<(), Box<dyn std::error::Error>> {
        let validation = ValidationEvidence {
            event_count: Some(1_234_567_890),
            trigger_count: Some(25_000),
            ..Default::default()
        };
        assert_eq!(
            record_counts(&validation),
            "1.2 G events and 25.0 k trigger edges"
        );
        let validation_rows = validation_section(&validation);
        let events = validation_rows
            .rows
            .iter()
            .find(|row| row.label == "Validated events")
            .ok_or("validated events row")?;
        let triggers = validation_rows
            .rows
            .iter()
            .find(|row| row.label == "Trigger edges")
            .ok_or("trigger edges row")?;
        assert_eq!(events.value, "1.2 G events");
        assert_eq!(triggers.value, "25.0 k trigger edges");
        Ok(())
    }

    #[test]
    fn admitted_sections_show_frozen_context_and_known_not_applicable_distinctly() -> Result<(), Box<dyn std::error::Error>> {
        let context = RecordingContext {
            skin_sample: ContextValue::Known("saved sample".into()),
            contact_force: ContextValue::NotApplicable,
            contact_timing: ContextValue::Known(ContextQuantity {
                value: 1.5,
                unit: ContextUnit::Milliseconds,
            }),
            ..Default::default()
        };
        let sections = admitted_sections(Some("/records/run.mcap"), Some(&context));
        let file = section(&sections, SectionId::File)?;
        assert!(file.rows.iter().any(|row| {
            row.label == "Recording destination" && row.value == "/records/run.mcap"
        }));
        let declaration = section(&sections, SectionId::Declaration)?;
        let force = declaration
            .rows
            .iter()
            .find(|row| row.label == "Contact-force setting")
            .ok_or("contact force row")?;
        assert_eq!(force.value, "Not applicable");
        assert!(
            force
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("contact force as not applicable"))
        );
        let timing = declaration
            .rows
            .iter()
            .find(|row| row.label == "Contact-timing setting")
            .ok_or("contact timing row")?;
        assert_eq!(timing.value, "1.5 ms");
        Ok(())
    }
}
