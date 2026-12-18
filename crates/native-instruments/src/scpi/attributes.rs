use std::collections::{BTreeMap, BTreeSet};

use crate::instrument::InstrumentKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WavegenAttribute {
    Function,
    FrequencyHz,
    VoltageVpp,
    OffsetV,
    PhaseDeg,
    OutputOn,
    SyncOn,
    DisplayOn,
    ErrorQueue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ScopeAttribute {
    Ch4DisplayOn,
    Ch4ScaleVPerDiv,
    Ch4Coupling,
    TimebaseSPerDiv,
    WaveformIntensity,
    LabelsOn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AttributeId {
    WaveformGenerator(WavegenAttribute),
    Oscilloscope(ScopeAttribute),
}

impl AttributeId {
    pub fn waveform_generator(attribute: WavegenAttribute) -> Self {
        AttributeId::WaveformGenerator(attribute)
    }

    pub fn oscilloscope(attribute: ScopeAttribute) -> Self {
        AttributeId::Oscilloscope(attribute)
    }

    pub fn instrument(self) -> InstrumentKind {
        match self {
            AttributeId::WaveformGenerator(_) => InstrumentKind::WaveformGenerator,
            AttributeId::Oscilloscope(_) => InstrumentKind::Oscilloscope,
        }
    }

    pub fn token(self) -> &'static str {
        match self {
            AttributeId::WaveformGenerator(WavegenAttribute::Function) => "wavegen.function",
            AttributeId::WaveformGenerator(WavegenAttribute::FrequencyHz) => "wavegen.frequency_hz",
            AttributeId::WaveformGenerator(WavegenAttribute::VoltageVpp) => "wavegen.voltage_vpp",
            AttributeId::WaveformGenerator(WavegenAttribute::OffsetV) => "wavegen.offset_v",
            AttributeId::WaveformGenerator(WavegenAttribute::PhaseDeg) => "wavegen.phase_deg",
            AttributeId::WaveformGenerator(WavegenAttribute::OutputOn) => "wavegen.output_on",
            AttributeId::WaveformGenerator(WavegenAttribute::SyncOn) => "wavegen.sync_on",
            AttributeId::WaveformGenerator(WavegenAttribute::DisplayOn) => "wavegen.display_on",
            AttributeId::WaveformGenerator(WavegenAttribute::ErrorQueue) => "wavegen.error_queue",
            AttributeId::Oscilloscope(ScopeAttribute::Ch4DisplayOn) => "scope.ch4_display_on",
            AttributeId::Oscilloscope(ScopeAttribute::Ch4ScaleVPerDiv) => {
                "scope.ch4_scale_v_per_div"
            }
            AttributeId::Oscilloscope(ScopeAttribute::Ch4Coupling) => "scope.ch4_coupling",
            AttributeId::Oscilloscope(ScopeAttribute::TimebaseSPerDiv) => {
                "scope.timebase_s_per_div"
            }
            AttributeId::Oscilloscope(ScopeAttribute::WaveformIntensity) => {
                "scope.waveform_intensity"
            }
            AttributeId::Oscilloscope(ScopeAttribute::LabelsOn) => "scope.labels_on",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttributeValueKind {
    Bool,
    U64,
    I64,
    F64,
    Text,
}

#[derive(Clone, Debug, PartialEq)]
pub enum InstrumentValue {
    Bool(bool),
    U64(u64),
    I64(i64),
    F64(f64),
    Text(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttributeDefinition {
    pub id: AttributeId,
    pub label: &'static str,
    pub unit: &'static str,
    pub query: &'static str,
    pub set_template: Option<&'static str>,
    pub kind: AttributeValueKind,
    pub display_relevant: bool,
}

pub const WAVEFORM_GENERATOR_REGISTRY: &[AttributeDefinition] = &[
    AttributeDefinition {
        id: AttributeId::WaveformGenerator(WavegenAttribute::Function),
        label: "function",
        unit: "",
        query: "FUNCtion?",
        set_template: Some("FUNCtion {}"),
        kind: AttributeValueKind::Text,
        display_relevant: false,
    },
    AttributeDefinition {
        id: AttributeId::WaveformGenerator(WavegenAttribute::FrequencyHz),
        label: "frequency",
        unit: "Hz",
        query: "FREQuency?",
        set_template: Some("FREQuency {}"),
        kind: AttributeValueKind::F64,
        display_relevant: false,
    },
    AttributeDefinition {
        id: AttributeId::WaveformGenerator(WavegenAttribute::VoltageVpp),
        label: "voltage",
        unit: "Vpp",
        query: "VOLTage?",
        set_template: Some("VOLTage {}"),
        kind: AttributeValueKind::F64,
        display_relevant: false,
    },
    AttributeDefinition {
        id: AttributeId::WaveformGenerator(WavegenAttribute::OffsetV),
        label: "offset voltage",
        unit: "V",
        query: "VOLTage:OFFSet?",
        set_template: Some("VOLTage:OFFSet {}"),
        kind: AttributeValueKind::F64,
        display_relevant: false,
    },
    AttributeDefinition {
        id: AttributeId::WaveformGenerator(WavegenAttribute::PhaseDeg),
        label: "phase",
        unit: "deg",
        query: "PHASe?",
        set_template: Some("PHASe {}"),
        kind: AttributeValueKind::F64,
        display_relevant: false,
    },
    AttributeDefinition {
        id: AttributeId::WaveformGenerator(WavegenAttribute::OutputOn),
        label: "output on",
        unit: "",
        query: "OUTPut?",
        set_template: Some("OUTPut {}"),
        kind: AttributeValueKind::Bool,
        display_relevant: false,
    },
    AttributeDefinition {
        id: AttributeId::WaveformGenerator(WavegenAttribute::SyncOn),
        label: "sync on",
        unit: "",
        query: "OUTPut:SYNC?",
        set_template: Some("OUTPut:SYNC {}"),
        kind: AttributeValueKind::Bool,
        display_relevant: false,
    },
    AttributeDefinition {
        id: AttributeId::WaveformGenerator(WavegenAttribute::DisplayOn),
        label: "display on",
        unit: "",
        query: "DISPlay?",
        set_template: Some("DISPlay {}"),
        kind: AttributeValueKind::Bool,
        display_relevant: true,
    },
    AttributeDefinition {
        id: AttributeId::WaveformGenerator(WavegenAttribute::ErrorQueue),
        label: "error queue",
        unit: "",
        query: "SYSTem:ERRor?",
        set_template: None,
        kind: AttributeValueKind::Text,
        display_relevant: false,
    },
];

pub const OSCILLOSCOPE_REGISTRY: &[AttributeDefinition] = &[
    AttributeDefinition {
        id: AttributeId::Oscilloscope(ScopeAttribute::Ch4DisplayOn),
        label: "channel 4 display on",
        unit: "",
        query: ":CHANnel4:DISPlay?",
        set_template: Some(":CHANnel4:DISPlay {}"),
        kind: AttributeValueKind::Bool,
        display_relevant: true,
    },
    AttributeDefinition {
        id: AttributeId::Oscilloscope(ScopeAttribute::Ch4ScaleVPerDiv),
        label: "channel 4 scale",
        unit: "V/div",
        query: ":CHANnel4:SCALe?",
        set_template: Some(":CHANnel4:SCALe {}"),
        kind: AttributeValueKind::F64,
        display_relevant: false,
    },
    AttributeDefinition {
        id: AttributeId::Oscilloscope(ScopeAttribute::Ch4Coupling),
        label: "channel 4 coupling",
        unit: "",
        query: ":CHANnel4:COUPling?",
        set_template: Some(":CHANnel4:COUPling {}"),
        kind: AttributeValueKind::Text,
        display_relevant: false,
    },
    AttributeDefinition {
        id: AttributeId::Oscilloscope(ScopeAttribute::TimebaseSPerDiv),
        label: "timebase scale",
        unit: "s/div",
        query: ":TIMebase:SCALe?",
        set_template: Some(":TIMebase:SCALe {}"),
        kind: AttributeValueKind::F64,
        display_relevant: false,
    },
    AttributeDefinition {
        id: AttributeId::Oscilloscope(ScopeAttribute::WaveformIntensity),
        label: "waveform intensity",
        unit: "%",
        query: ":DISPlay:INTensity:WAVeform?",
        set_template: Some(":DISPlay:INTensity:WAVeform {}"),
        kind: AttributeValueKind::U64,
        display_relevant: true,
    },
    AttributeDefinition {
        id: AttributeId::Oscilloscope(ScopeAttribute::LabelsOn),
        label: "labels on",
        unit: "",
        query: ":DISPlay:LABel?",
        set_template: Some(":DISPlay:LABel {}"),
        kind: AttributeValueKind::Bool,
        display_relevant: true,
    },
];

pub type InstrumentSnapshot = BTreeMap<AttributeId, InstrumentValue>;

pub fn registry_for(kind: InstrumentKind) -> &'static [AttributeDefinition] {
    match kind {
        InstrumentKind::WaveformGenerator => WAVEFORM_GENERATOR_REGISTRY,
        InstrumentKind::Oscilloscope => OSCILLOSCOPE_REGISTRY,
    }
}

pub fn attribute_definition(id: AttributeId) -> Option<&'static AttributeDefinition> {
    registry_for(id.instrument())
        .iter()
        .find(|definition| definition.id == id)
}

fn parse_bool(raw: &str) -> Result<InstrumentValue, String> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("1") || trimmed.eq_ignore_ascii_case("ON") {
        Ok(InstrumentValue::Bool(true))
    } else if trimmed.eq_ignore_ascii_case("0") || trimmed.eq_ignore_ascii_case("OFF") {
        Ok(InstrumentValue::Bool(false))
    } else {
        Err(format!("invalid boolean response {raw:?}"))
    }
}

fn parse_u64(raw: &str) -> Result<InstrumentValue, String> {
    let trimmed = raw.trim();
    if let Ok(value) = trimmed.parse::<u64>() {
        return Ok(InstrumentValue::U64(value));
    }
    let value = match trimmed.parse::<f64>() {
        Ok(value) => value,
        Err(error) => {
            return Err(format!(
                "invalid unsigned integer response {raw:?}: {error}"
            ));
        }
    };
    if value < 0.0 || value.fract() != 0.0 || value > u64::MAX as f64 {
        return Err(format!("invalid unsigned integer response {raw:?}"));
    }
    Ok(InstrumentValue::U64(value as u64))
}

fn parse_i64(raw: &str) -> Result<InstrumentValue, String> {
    let trimmed = raw.trim();
    if let Ok(value) = trimmed.parse::<i64>() {
        return Ok(InstrumentValue::I64(value));
    }
    let value = match trimmed.parse::<f64>() {
        Ok(value) => value,
        Err(error) => {
            return Err(format!("invalid integer response {raw:?}: {error}"));
        }
    };
    if value.fract() != 0.0 || value < i64::MIN as f64 || value > i64::MAX as f64 {
        return Err(format!("invalid integer response {raw:?}"));
    }
    Ok(InstrumentValue::I64(value as i64))
}

pub fn parse_attribute_value(
    definition: &AttributeDefinition,
    raw: &str,
) -> Result<InstrumentValue, String> {
    let value = match definition.kind {
        AttributeValueKind::Bool => parse_bool(raw),
        AttributeValueKind::U64 => parse_u64(raw),
        AttributeValueKind::I64 => parse_i64(raw),
        AttributeValueKind::F64 => match raw.trim().parse::<f64>() {
            Ok(value) => Ok(InstrumentValue::F64(value)),
            Err(error) => Err(format!("invalid numeric response {raw:?}: {error}")),
        },
        AttributeValueKind::Text => Ok(InstrumentValue::Text(raw.trim().to_string())),
    };
    match value {
        Ok(value) => Ok(value),
        Err(message) => Err(format!(
            "cannot parse {} response {raw:?}: {message}",
            definition.label
        )),
    }
}

pub fn format_attribute_value(value: &InstrumentValue) -> String {
    match value {
        InstrumentValue::Bool(on) => {
            if *on {
                "ON".to_string()
            } else {
                "OFF".to_string()
            }
        }
        InstrumentValue::U64(value) => value.to_string(),
        InstrumentValue::I64(value) => value.to_string(),
        InstrumentValue::F64(value) => format!("{value}"),
        InstrumentValue::Text(value) => value.clone(),
    }
}

pub fn build_set_command(
    definition: &AttributeDefinition,
    value: &InstrumentValue,
) -> Result<String, String> {
    let kind_matches = matches!(
        (definition.kind, value),
        (AttributeValueKind::Bool, InstrumentValue::Bool(_))
            | (AttributeValueKind::U64, InstrumentValue::U64(_))
            | (AttributeValueKind::I64, InstrumentValue::I64(_))
            | (AttributeValueKind::F64, InstrumentValue::F64(_))
            | (AttributeValueKind::Text, InstrumentValue::Text(_))
    );
    if !kind_matches {
        return Err(format!(
            "value kind does not match attribute {} ({:?})",
            definition.label, definition.kind
        ));
    }
    if let InstrumentValue::Text(text) = value
        && (text.contains(';') || text.contains('\n') || text.contains('\r'))
    {
        return Err(format!(
            "text value for attribute {} contains a SCPI separator",
            definition.label
        ));
    }
    let template = definition
        .set_template
        .ok_or_else(|| format!("attribute {} is read-only", definition.label))?;
    Ok(template.replace("{}", &format_attribute_value(value)))
}

#[cfg(test)]
pub fn build_set_command_for(id: AttributeId, value: &InstrumentValue) -> Result<String, String> {
    let definition =
        attribute_definition(id).ok_or_else(|| format!("unknown instrument attribute {id:?}"))?;
    build_set_command(definition, value)
}

pub(crate) fn values_equal(
    left: Option<&InstrumentValue>,
    right: Option<&InstrumentValue>,
) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(InstrumentValue::F64(left)), Some(InstrumentValue::F64(right))) => {
            let tolerance = 1e-9_f64.max(left.abs().max(right.abs()) * 1e-9);
            (left - right).abs() <= tolerance
        }
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

pub fn verify_unchanged_except(
    before: &InstrumentSnapshot,
    after: &InstrumentSnapshot,
    allowed_changed: &BTreeSet<AttributeId>,
) -> Result<(), Vec<AttributeId>> {
    let mut ids: BTreeSet<AttributeId> = BTreeSet::new();
    ids.extend(before.keys().copied());
    ids.extend(after.keys().copied());
    let changed: Vec<AttributeId> = ids
        .into_iter()
        .filter(|id| !allowed_changed.contains(id))
        .filter(|id| !values_equal(before.get(id), after.get(id)))
        .collect();
    if changed.is_empty() {
        Ok(())
    } else {
        Err(changed)
    }
}
