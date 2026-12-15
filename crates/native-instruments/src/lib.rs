use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread::{self, JoinHandle},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const COMMAND_CHANNEL_CAPACITY: usize = 32;
pub const UPDATE_CHANNEL_CAPACITY: usize = 32;
pub const QUERY_TIMEOUT: Duration = Duration::from_secs(5);
pub const MAX_RESPONSE_BYTES: usize = 16384;
pub const KEYSIGHT_USB_VID: u16 = 0x0957;
pub const WAVEFORM_GENERATOR_MODEL: &str = "33521A";
pub const WAVEFORM_GENERATOR_SERIAL: &str = "MY50002254";
pub const OSCILLOSCOPE_MODEL: &str = "DSO-X 2024A";
pub const OSCILLOSCOPE_SERIAL: &str = "MY51290250";
pub const MAX_WAVEGEN_VPP_INTO_50OHM: f64 = 10.0;
pub const MIN_WAVEGEN_VPP_INTO_50OHM: f64 = 0.001;
pub const MAX_WAVEGEN_DC_OFFSET_V: f64 = 5.0;
pub const MIN_WAVEGEN_FREQUENCY_HZ: f64 = 1e-6;
pub const MAX_WAVEGEN_FREQUENCY_HZ: f64 = 30_000_000.0;
pub const MIN_SCOPE_CH4_SCALE_V_PER_DIV: f64 = 0.001;
pub const MAX_SCOPE_CH4_SCALE_V_PER_DIV: f64 = 10.0;
pub const MIN_SCOPE_TIMEBASE_S_PER_DIV: f64 = 2e-9;
pub const MAX_SCOPE_TIMEBASE_S_PER_DIV: f64 = 50.0;
pub const DEFAULT_WAVEGEN_FREQUENCY_HZ: f64 = 0.5;
pub const DEFAULT_WAVEGEN_AMPLITUDE_VPP: f64 = 0.36;
pub const DEFAULT_WAVEGEN_OFFSET_V: f64 = 0.18;
pub const DEFAULT_WAVEGEN_PHASE_DEG: f64 = 0.0;
pub const DEFAULT_WAVEGEN_SYNC: bool = true;
pub const DEFAULT_SCOPE_CH4_SCALE_V_PER_DIV: f64 = 0.2;
pub const DEFAULT_SCOPE_TIMEBASE_S_PER_DIV: f64 = 0.5;

pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

const USBTMC_CLASS: u8 = 0xFE;
const USBTMC_SUBCLASS: u8 = 3;
const USBTMC_PROTOCOLS: [u8; 2] = [0, 1];
const USBTMC_MSG_OUT: u8 = 1;
const USBTMC_MSG_IN_REQUEST: u8 = 2;
const USBTMC_MSG_IN: u8 = 2;
const USBTMC_HEADER_BYTES: usize = 12;
const USBTMC_EOM: u8 = 0x01;
const USBTMC_TERM_CHAR_ENABLE: u8 = 0x02;
const USBTMC_TERM_CHAR: u8 = b'\n';
const USBTMC_IN_REQUEST_BYTES: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstrumentKind {
    WaveformGenerator,
    Oscilloscope,
}

impl InstrumentKind {
    pub fn model(self) -> &'static str {
        match self {
            InstrumentKind::WaveformGenerator => WAVEFORM_GENERATOR_MODEL,
            InstrumentKind::Oscilloscope => OSCILLOSCOPE_MODEL,
        }
    }

    pub fn serial(self) -> &'static str {
        match self {
            InstrumentKind::WaveformGenerator => WAVEFORM_GENERATOR_SERIAL,
            InstrumentKind::Oscilloscope => OSCILLOSCOPE_SERIAL,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            InstrumentKind::WaveformGenerator => "waveform generator",
            InstrumentKind::Oscilloscope => "oscilloscope",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            InstrumentKind::WaveformGenerator => "Waveform generator",
            InstrumentKind::Oscilloscope => "Oscilloscope",
        }
    }
}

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

pub fn display_attributes(kind: InstrumentKind) -> BTreeSet<AttributeId> {
    registry_for(kind)
        .iter()
        .filter(|definition| definition.display_relevant)
        .map(|definition| definition.id)
        .collect()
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
    let value = trimmed
        .parse::<f64>()
        .map_err(|_| format!("invalid unsigned integer response {raw:?}"))?;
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
    let value = trimmed
        .parse::<f64>()
        .map_err(|_| format!("invalid integer response {raw:?}"))?;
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
        AttributeValueKind::F64 => raw
            .trim()
            .parse::<f64>()
            .map(InstrumentValue::F64)
            .map_err(|_| format!("invalid numeric response {raw:?}")),
        AttributeValueKind::Text => Ok(InstrumentValue::Text(raw.trim().to_string())),
    };
    value.map_err(|message| {
        format!(
            "cannot parse {} response {raw:?}: {message}",
            definition.label
        )
    })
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

pub fn build_set_command_for(id: AttributeId, value: &InstrumentValue) -> Result<String, String> {
    let definition =
        attribute_definition(id).ok_or_else(|| format!("unknown instrument attribute {id:?}"))?;
    build_set_command(definition, value)
}

fn values_equal(left: Option<&InstrumentValue>, right: Option<&InstrumentValue>) -> bool {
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstrumentIdentity {
    pub manufacturer: String,
    pub model: String,
    pub serial: String,
    pub firmware: String,
}

pub fn parse_identity(raw: &str) -> Result<InstrumentIdentity, String> {
    let fields: Vec<String> = raw
        .split(',')
        .map(|field| field.trim().to_string())
        .collect();
    if fields.len() < 2 {
        return Err(format!("invalid *IDN? response {raw:?}"));
    }
    Ok(InstrumentIdentity {
        manufacturer: fields.first().cloned().unwrap_or_default(),
        model: fields.get(1).cloned().unwrap_or_default(),
        serial: fields.get(2).cloned().unwrap_or_default(),
        firmware: fields.get(3).cloned().unwrap_or_default(),
    })
}

pub fn verify_identity_response(
    kind: InstrumentKind,
    raw: &str,
) -> Result<InstrumentIdentity, String> {
    let identity = parse_identity(raw)?;
    let model_matches = identity.model == kind.model();
    if !model_matches {
        return Err(format!(
            "identity mismatch for {}: expected model {}, got {:?}",
            kind.name(),
            kind.model(),
            identity.model
        ));
    }
    if identity.serial != kind.serial() {
        return Err(format!(
            "identity mismatch for {}: expected serial {}, got {:?}",
            kind.name(),
            kind.serial(),
            identity.serial
        ));
    }
    Ok(identity)
}

pub const IDENTITY_SNIPPET_MAX_CHARS: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiscoveryFailure {
    EnumerateFailed {
        error: String,
    },
    OpenFailed {
        bus: u8,
        address: u8,
        error: String,
    },
    NoUsbtmcEndpoints {
        bus: u8,
        address: u8,
    },
    ClaimFailed {
        bus: u8,
        address: u8,
        interface: u8,
        error: String,
    },
    IdentifyQueryFailed {
        bus: u8,
        address: u8,
        error: String,
    },
    IdentityMismatch {
        bus: u8,
        address: u8,
        expected: String,
        got: String,
    },
    DescriptorFailed {
        bus: u8,
        address: u8,
        error: String,
    },
}

impl std::fmt::Display for DiscoveryFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DiscoveryFailure::EnumerateFailed { error } => {
                write!(formatter, "USB device enumeration failed: {error}")
            }
            DiscoveryFailure::OpenFailed {
                bus,
                address,
                error,
            } => {
                write!(
                    formatter,
                    "Opening USB device on bus {bus} address {address} failed: {error}"
                )
            }
            DiscoveryFailure::NoUsbtmcEndpoints { bus, address } => {
                write!(
                    formatter,
                    "No USBTMC endpoints on bus {bus} address {address}"
                )
            }
            DiscoveryFailure::ClaimFailed {
                bus,
                address,
                interface,
                error,
            } => write!(
                formatter,
                "Claiming interface {interface} on bus {bus} address {address} failed: {error}"
            ),
            DiscoveryFailure::IdentifyQueryFailed {
                bus,
                address,
                error,
            } => write!(
                formatter,
                "Identifying USBTMC device on bus {bus} address {address} failed: {error}"
            ),
            DiscoveryFailure::IdentityMismatch {
                bus,
                address,
                expected,
                got,
            } => write!(
                formatter,
                "Identity mismatch on bus {bus} address {address}: expected {expected}, got {got}"
            ),
            DiscoveryFailure::DescriptorFailed {
                bus,
                address,
                error,
            } => {
                write!(
                    formatter,
                    "Reading USB descriptor on bus {bus} address {address} failed: {error}"
                )
            }
        }
    }
}

impl std::error::Error for DiscoveryFailure {}

impl From<DiscoveryFailure> for InstrumentError {
    fn from(failure: DiscoveryFailure) -> Self {
        InstrumentError::Discovery(failure)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstrumentError {
    EmptyCommand,
    BulkOut { context: String, source: String },
    BulkIn { context: String, source: String },
    MessageIdMismatch { got: u8, expected: u8 },
    HeaderTooShort { got: usize },
    ResponseTooLarge { declared: usize, max: usize },
    AccumulatedResponseTooLarge { declared: usize, max: usize },
    SegmentExceedsRequest { declared: usize, requested: usize },
    ZeroProgressOut,
    ZeroProgressIn,
    ZeroProgressInSegment,
    ZeroProgressNoEom,
    InvalidResponse { context: String, source: String },
    WorkerUnavailable { message: String },
    Discovery(DiscoveryFailure),
}

impl std::fmt::Display for InstrumentError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InstrumentError::EmptyCommand => write!(formatter, "empty SCPI command"),
            InstrumentError::BulkOut { context, source } => {
                write!(formatter, "{context}: {source}")
            }
            InstrumentError::BulkIn { context, source } => {
                write!(formatter, "{context}: {source}")
            }
            InstrumentError::MessageIdMismatch { got, expected } => write!(
                formatter,
                "USBTMC bulk-in message id mismatch: got {got}, expected {expected}"
            ),
            InstrumentError::HeaderTooShort { got } => write!(
                formatter,
                "USBTMC bulk-in transfer too short for header: {got} bytes"
            ),
            InstrumentError::ResponseTooLarge { declared, max } => write!(
                formatter,
                "USBTMC bulk-in response exceeds bound: {declared} > {max}"
            ),
            InstrumentError::AccumulatedResponseTooLarge { declared, max } => write!(
                formatter,
                "USBTMC bulk-in response exceeds bound: {declared} >= {max}"
            ),
            InstrumentError::SegmentExceedsRequest {
                declared,
                requested,
            } => write!(
                formatter,
                "USBTMC bulk-in segment exceeds requested size: {declared} > {requested}"
            ),
            InstrumentError::ZeroProgressOut => {
                write!(formatter, "USBTMC bulk-out transfer wrote no bytes")
            }
            InstrumentError::ZeroProgressIn => {
                write!(formatter, "USBTMC bulk-in transfer returned no bytes")
            }
            InstrumentError::ZeroProgressInSegment => {
                write!(
                    formatter,
                    "USBTMC bulk-in transfer returned no bytes during segment"
                )
            }
            InstrumentError::ZeroProgressNoEom => write!(
                formatter,
                "USBTMC bulk-in segment made no progress without end-of-message"
            ),
            InstrumentError::InvalidResponse { context, source } => {
                write!(formatter, "{context}: {source}")
            }
            InstrumentError::WorkerUnavailable { message } => write!(formatter, "{message}"),
            InstrumentError::Discovery(failure) => write!(formatter, "{failure}"),
        }
    }
}

impl std::error::Error for InstrumentError {}

fn bounded_snippet(raw: &str) -> String {
    raw.chars().take(IDENTITY_SNIPPET_MAX_CHARS).collect()
}

fn expected_bench_identities() -> String {
    format!(
        "{} {} or {} {}",
        WAVEFORM_GENERATOR_MODEL,
        WAVEFORM_GENERATOR_SERIAL,
        OSCILLOSCOPE_MODEL,
        OSCILLOSCOPE_SERIAL
    )
}

pub trait InstrumentLink: Send {
    fn query(&mut self, command: &str) -> Result<String, InstrumentError>;
    fn write(&mut self, command: &str) -> Result<(), InstrumentError>;
}

pub fn verify_link_identity(
    link: &mut dyn InstrumentLink,
    kind: InstrumentKind,
) -> Result<InstrumentIdentity, InstrumentError> {
    let raw = link.query("*IDN?")?;
    verify_identity_response(kind, &raw).map_err(|_| {
        InstrumentError::Discovery(DiscoveryFailure::IdentityMismatch {
            bus: 0,
            address: 0,
            expected: format!("{} {}", kind.model(), kind.serial()),
            got: bounded_snippet(&raw),
        })
    })
}

pub fn blanket_snapshot(
    link: &mut dyn InstrumentLink,
    kind: InstrumentKind,
) -> Result<InstrumentSnapshot, InstrumentError> {
    let mut snapshot = InstrumentSnapshot::new();
    for definition in registry_for(kind) {
        let raw = link
            .query(definition.query)
            .map_err(|error| InstrumentError::BulkIn {
                context: format!(
                    "cannot query {} {} on {}",
                    definition.label,
                    definition.query,
                    kind.name()
                ),
                source: error.to_string(),
            })?;
        let value = parse_attribute_value(definition, &raw).map_err(|message| {
            InstrumentError::InvalidResponse {
                context: format!(
                    "cannot parse {} {} on {}",
                    definition.label,
                    definition.query,
                    kind.name()
                ),
                source: message,
            }
        })?;
        snapshot.insert(definition.id, value);
    }
    Ok(snapshot)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WaveformFunction {
    #[default]
    Sine,
    Square,
    Ramp,
    Pulse,
    Noise,
    Dc,
}

impl WaveformFunction {
    pub const ALL: [Self; 6] = [
        Self::Sine,
        Self::Square,
        Self::Ramp,
        Self::Pulse,
        Self::Noise,
        Self::Dc,
    ];

    pub fn scpi_name(self) -> &'static str {
        match self {
            Self::Sine => "SINusoid",
            Self::Square => "SQUare",
            Self::Ramp => "RAMP",
            Self::Pulse => "PULSe",
            Self::Noise => "NOISe",
            Self::Dc => "DC",
        }
    }

    pub fn config_value(self) -> &'static str {
        match self {
            Self::Sine => "sine",
            Self::Square => "square",
            Self::Ramp => "ramp",
            Self::Pulse => "pulse",
            Self::Noise => "noise",
            Self::Dc => "dc",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Sine => "Sine",
            Self::Square => "Square",
            Self::Ramp => "Ramp",
            Self::Pulse => "Pulse",
            Self::Noise => "Noise",
            Self::Dc => "DC",
        }
    }

    pub fn supports_phase(self) -> bool {
        matches!(self, Self::Sine | Self::Square | Self::Ramp | Self::Pulse)
    }

    pub fn uses_frequency_and_amplitude(self) -> bool {
        !matches!(self, Self::Dc)
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("sine")
            || trimmed.eq_ignore_ascii_case("sin")
            || trimmed.eq_ignore_ascii_case("sinusoid")
        {
            Some(Self::Sine)
        } else if trimmed.eq_ignore_ascii_case("square") || trimmed.eq_ignore_ascii_case("squ") {
            Some(Self::Square)
        } else if trimmed.eq_ignore_ascii_case("ramp") {
            Some(Self::Ramp)
        } else if trimmed.eq_ignore_ascii_case("pulse") || trimmed.eq_ignore_ascii_case("puls") {
            Some(Self::Pulse)
        } else if trimmed.eq_ignore_ascii_case("noise") || trimmed.eq_ignore_ascii_case("nois") {
            Some(Self::Noise)
        } else if trimmed.eq_ignore_ascii_case("dc") {
            Some(Self::Dc)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WavegenPreset {
    pub waveform: WaveformFunction,
    pub frequency_hz: f64,
    pub amplitude_vpp: f64,
    pub offset_v: f64,
    pub phase_deg: f64,
    pub sync: bool,
}

impl Default for WavegenPreset {
    fn default() -> Self {
        Self {
            waveform: WaveformFunction::Sine,
            frequency_hz: DEFAULT_WAVEGEN_FREQUENCY_HZ,
            amplitude_vpp: DEFAULT_WAVEGEN_AMPLITUDE_VPP,
            offset_v: DEFAULT_WAVEGEN_OFFSET_V,
            phase_deg: DEFAULT_WAVEGEN_PHASE_DEG,
            sync: DEFAULT_WAVEGEN_SYNC,
        }
    }
}

impl WavegenPreset {
    pub fn validate(&self) -> Result<(), String> {
        if !self.frequency_hz.is_finite()
            || !self.amplitude_vpp.is_finite()
            || !self.offset_v.is_finite()
            || !self.phase_deg.is_finite()
        {
            return Err("Waveform generator parameters must be finite numbers.".into());
        }
        if !(-360.0..=360.0).contains(&self.phase_deg) {
            return Err("Waveform phase must be within -360 to 360 degrees.".into());
        }
        if self.offset_v.abs() > MAX_WAVEGEN_DC_OFFSET_V + 1e-9 {
            return Err(if self.waveform == WaveformFunction::Dc {
                format!("DC offset must be within ±{MAX_WAVEGEN_DC_OFFSET_V} V into 50 Ω.")
            } else {
                format!("Waveform offset must be within ±{MAX_WAVEGEN_DC_OFFSET_V} V into 50 Ω.")
            });
        }
        if self.waveform == WaveformFunction::Dc {
            return Ok(());
        }
        if self.frequency_hz < MIN_WAVEGEN_FREQUENCY_HZ
            || self.frequency_hz > MAX_WAVEGEN_FREQUENCY_HZ
        {
            return Err(format!(
                "Waveform frequency must be between {} Hz and {} Hz.",
                format_scpi_number(MIN_WAVEGEN_FREQUENCY_HZ),
                format_scpi_number(MAX_WAVEGEN_FREQUENCY_HZ),
            ));
        }
        if self.amplitude_vpp < MIN_WAVEGEN_VPP_INTO_50OHM {
            return Err(format!(
                "Waveform amplitude must be at least {MIN_WAVEGEN_VPP_INTO_50OHM} Vpp into 50 Ω."
            ));
        }
        let limit = MAX_WAVEGEN_VPP_INTO_50OHM - 2.0 * self.offset_v.abs();
        if self.amplitude_vpp > limit + 1e-9 {
            return Err(format!(
                "Amplitude {} Vpp exceeds the 33521A limit {:.3} Vpp for offset {} V into 50 Ω.",
                format_scpi_number(self.amplitude_vpp),
                limit.max(0.0),
                format_scpi_number(self.offset_v),
            ));
        }
        Ok(())
    }

    pub fn summary(&self) -> String {
        if self.waveform == WaveformFunction::Dc {
            format!("DC {} V", format_scpi_number(self.offset_v))
        } else {
            format!(
                "{} {} Hz, {} Vpp, {} V",
                self.waveform.label(),
                format_scpi_number(self.frequency_hz),
                format_scpi_number(self.amplitude_vpp),
                format_scpi_number(self.offset_v),
            )
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WavegenOutputMode {
    StagedOff,
    ArmedOn { sync: bool },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScopePreset {
    pub ch4_scale_v_per_div: f64,
    pub timebase_scale_s_per_div: f64,
}

impl Default for ScopePreset {
    fn default() -> Self {
        Self {
            ch4_scale_v_per_div: DEFAULT_SCOPE_CH4_SCALE_V_PER_DIV,
            timebase_scale_s_per_div: DEFAULT_SCOPE_TIMEBASE_S_PER_DIV,
        }
    }
}

impl ScopePreset {
    pub fn validate(&self) -> Result<(), String> {
        if !self.ch4_scale_v_per_div.is_finite()
            || self.ch4_scale_v_per_div < MIN_SCOPE_CH4_SCALE_V_PER_DIV
            || self.ch4_scale_v_per_div > MAX_SCOPE_CH4_SCALE_V_PER_DIV
        {
            return Err(format!(
                "Oscilloscope CH4 scale must be between {} and {} V/div.",
                format_scpi_number(MIN_SCOPE_CH4_SCALE_V_PER_DIV),
                format_scpi_number(MAX_SCOPE_CH4_SCALE_V_PER_DIV),
            ));
        }
        if !self.timebase_scale_s_per_div.is_finite()
            || self.timebase_scale_s_per_div < MIN_SCOPE_TIMEBASE_S_PER_DIV
            || self.timebase_scale_s_per_div > MAX_SCOPE_TIMEBASE_S_PER_DIV
        {
            return Err(format!(
                "Oscilloscope timebase scale must be between {} and {} s/div.",
                format_scpi_number(MIN_SCOPE_TIMEBASE_S_PER_DIV),
                format_scpi_number(MAX_SCOPE_TIMEBASE_S_PER_DIV),
            ));
        }
        Ok(())
    }

    pub fn summary(&self) -> String {
        format!(
            "CH4 {} V/div, {} s/div",
            format_scpi_number(self.ch4_scale_v_per_div),
            format_scpi_number(self.timebase_scale_s_per_div),
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BenchPreset {
    pub wavegen: WavegenPreset,
    pub scope: ScopePreset,
}

impl BenchPreset {
    pub fn validate(&self) -> Result<(), String> {
        self.wavegen.validate()?;
        self.scope.validate()?;
        Ok(())
    }

    pub fn approx_eq(&self, other: &Self) -> bool {
        self.wavegen.waveform == other.wavegen.waveform
            && self.wavegen.sync == other.wavegen.sync
            && float_near(self.wavegen.frequency_hz, other.wavegen.frequency_hz, 1e-9)
            && float_near(
                self.wavegen.amplitude_vpp,
                other.wavegen.amplitude_vpp,
                1e-9,
            )
            && float_near(self.wavegen.offset_v, other.wavegen.offset_v, 1e-9)
            && float_near(self.wavegen.phase_deg, other.wavegen.phase_deg, 1e-9)
            && float_near(
                self.scope.ch4_scale_v_per_div,
                other.scope.ch4_scale_v_per_div,
                1e-9,
            )
            && float_near(
                self.scope.timebase_scale_s_per_div,
                other.scope.timebase_scale_s_per_div,
                1e-9,
            )
    }
}

pub fn format_scpi_number(value: f64) -> String {
    if value == 0.0 {
        return "0".to_owned();
    }
    let abs = value.abs();
    if !(1e-4..1e9).contains(&abs) {
        let scientific = format!("{value:.9e}");
        if let Some((mantissa, exponent)) = scientific.split_once('e') {
            let trimmed_mantissa = mantissa.trim_end_matches('0').trim_end_matches('.');
            return format!("{trimmed_mantissa}e{exponent}");
        }
        return scientific;
    }
    let formatted = format!("{value:.10}");
    let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
    if trimmed == "-0" {
        "0".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn float_near(left: f64, right: f64, rel_tol: f64) -> bool {
    let tol = rel_tol.max(left.abs().max(right.abs()) * rel_tol);
    (left - right).abs() <= tol
}

pub fn build_wavegen_parameter_commands(preset: &WavegenPreset) -> Result<Vec<String>, String> {
    preset.validate()?;
    let mut commands = vec![
        "*CLS".to_owned(),
        "OUTPut:SYNC OFF".to_owned(),
        "OUTPut OFF".to_owned(),
        "VOLTage:OFFSet 0".to_owned(),
    ];
    if preset.waveform == WaveformFunction::Dc {
        commands.push("FUNCtion DC".to_owned());
        commands.push(format!(
            "VOLTage:OFFSet {}",
            format_scpi_number(preset.offset_v)
        ));
    } else {
        commands.push(format!(
            "VOLTage {}",
            format_scpi_number(MIN_WAVEGEN_VPP_INTO_50OHM)
        ));
        commands.push(format!("FUNCtion {}", preset.waveform.scpi_name()));
        commands.push(format!(
            "FREQuency {}",
            format_scpi_number(preset.frequency_hz)
        ));
        commands.push(format!(
            "VOLTage:OFFSet {}",
            format_scpi_number(preset.offset_v)
        ));
        commands.push(format!(
            "VOLTage {}",
            format_scpi_number(preset.amplitude_vpp)
        ));
    }
    if preset.waveform.supports_phase() {
        commands.push(format!("PHASe {}", format_scpi_number(preset.phase_deg)));
    }
    Ok(commands)
}

pub fn build_wavegen_activation_commands(sync: bool) -> Vec<String> {
    vec![
        "OUTPut ON".to_owned(),
        if sync {
            "OUTPut:SYNC ON".to_owned()
        } else {
            "OUTPut:SYNC OFF".to_owned()
        },
    ]
}

pub fn build_wavegen_commands(
    preset: &WavegenPreset,
    mode: WavegenOutputMode,
) -> Result<Vec<String>, String> {
    let mut commands = build_wavegen_parameter_commands(preset)?;
    match mode {
        WavegenOutputMode::StagedOff => {}
        WavegenOutputMode::ArmedOn { sync } => {
            commands.extend(build_wavegen_activation_commands(sync));
        }
    }
    Ok(commands)
}

pub fn build_scope_commands(preset: &ScopePreset) -> Result<Vec<String>, String> {
    preset.validate()?;
    Ok(vec![
        format!(
            ":CHANnel4:SCALe {}",
            format_scpi_number(preset.ch4_scale_v_per_div)
        ),
        format!(
            ":TIMebase:SCALe {}",
            format_scpi_number(preset.timebase_scale_s_per_div)
        ),
    ])
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum InstrumentDisplayState {
    #[default]
    Unknown,
    Unreachable,
    Failed {
        message: String,
    },
    DarkConfirmed,
    BlankedConfirmed,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum InstrumentSetupState {
    #[default]
    Idle,
    Staged {
        applied_unix_ms: u64,
    },
    Armed {
        applied_unix_ms: u64,
    },
    Unreachable,
    Failed {
        message: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct CapturedDisplaySettings {
    pub wavegen_display_on: Option<bool>,
    pub scope_waveform_intensity: Option<u64>,
    pub scope_labels_on: Option<bool>,
    pub scope_ch4_display_on: Option<bool>,
}

impl CapturedDisplaySettings {
    pub fn any(self) -> bool {
        self.wavegen_display_on.is_some()
            || self.scope_waveform_intensity.is_some()
            || self.scope_labels_on.is_some()
            || self.scope_ch4_display_on.is_some()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BenchInstrumentTargets {
    #[default]
    None,
    WavegenOnly,
    ScopeOnly,
    Both,
}

impl BenchInstrumentTargets {
    pub fn from_sections(wavegen: bool, scope: bool) -> Self {
        match (wavegen, scope) {
            (false, false) => Self::None,
            (true, false) => Self::WavegenOnly,
            (false, true) => Self::ScopeOnly,
            (true, true) => Self::Both,
        }
    }

    pub fn includes_wavegen(self) -> bool {
        matches!(self, Self::WavegenOnly | Self::Both)
    }

    pub fn includes_scope(self) -> bool {
        matches!(self, Self::ScopeOnly | Self::Both)
    }

    pub fn is_empty(self) -> bool {
        matches!(self, Self::None)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BenchInstrumentCommand {
    SetDisplaysOff {
        generation: u64,
    },
    SetDisplaysOn {
        generation: u64,
    },
    QueryState,
    SeedCaptures(CapturedDisplaySettings),
    StageSetup {
        generation: u64,
        targets: BenchInstrumentTargets,
        preset: BenchPreset,
    },
    ArmForRecording {
        generation: u64,
        targets: BenchInstrumentTargets,
        preset: BenchPreset,
    },
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct BenchInstrumentsUpdate {
    pub wavegen_display: InstrumentDisplayState,
    pub scope_display: InstrumentDisplayState,
    pub display_generation: u64,
    pub wavegen_setup: InstrumentSetupState,
    pub scope_setup: InstrumentSetupState,
    pub setup_generation: u64,
    pub applied_targets: BenchInstrumentTargets,
    pub applied_preset: Option<BenchPreset>,
    pub wavegen_snapshot: Option<InstrumentSnapshot>,
    pub scope_snapshot: Option<InstrumentSnapshot>,
    pub updated_unix_ms: u64,
    pub captured: CapturedDisplaySettings,
}

fn gate_failure_fragment(message: &str) -> String {
    message.trim_end_matches('.').replace(';', ".")
}

fn display_gate_token(state: &InstrumentDisplayState) -> String {
    match state {
        InstrumentDisplayState::Unknown => "unknown".to_owned(),
        InstrumentDisplayState::Unreachable => "not found on USB".to_owned(),
        InstrumentDisplayState::Failed { message } => {
            format!("failed: {}", gate_failure_fragment(message))
        }
        InstrumentDisplayState::DarkConfirmed => "dark confirmed".to_owned(),
        InstrumentDisplayState::BlankedConfirmed => "blanked confirmed".to_owned(),
    }
}

fn setup_gate_token(state: &InstrumentSetupState) -> String {
    match state {
        InstrumentSetupState::Idle => "idle".to_owned(),
        InstrumentSetupState::Staged { .. } => "staged".to_owned(),
        InstrumentSetupState::Armed { .. } => "armed".to_owned(),
        InstrumentSetupState::Unreachable => "not found on USB".to_owned(),
        InstrumentSetupState::Failed { message } => {
            format!("failed: {}", gate_failure_fragment(message))
        }
    }
}

fn display_gate_error(update: &BenchInstrumentsUpdate) -> String {
    format!(
        "Recording is blocked because the bench displays are not verified. Waveform generator: {}. Oscilloscope: {}.",
        display_gate_token(&update.wavegen_display),
        display_gate_token(&update.scope_display)
    )
}

fn setup_gate_error(update: &BenchInstrumentsUpdate) -> String {
    format!(
        "Recording is blocked because the bench setup is not verified. Waveform generator: {}. Oscilloscope: {}.",
        setup_gate_token(&update.wavegen_setup),
        setup_gate_token(&update.scope_setup)
    )
}

pub fn recording_display_gate(
    required: bool,
    update: &BenchInstrumentsUpdate,
) -> Result<(), String> {
    if !required {
        return Ok(());
    }
    if update.wavegen_display == InstrumentDisplayState::DarkConfirmed
        && update.scope_display == InstrumentDisplayState::BlankedConfirmed
    {
        Ok(())
    } else {
        Err(display_gate_error(update))
    }
}

pub fn recording_setup_gate(
    targets: BenchInstrumentTargets,
    expected_generation: u64,
    expected_preset: &BenchPreset,
    update: &BenchInstrumentsUpdate,
) -> Result<(), String> {
    if targets.is_empty() {
        return Ok(());
    }
    if update.setup_generation < expected_generation || update.applied_targets != targets {
        return Err(setup_gate_error(update));
    }
    let Some(applied) = update.applied_preset.as_ref() else {
        return Err(setup_gate_error(update));
    };
    let wavegen_ok = if targets.includes_wavegen() {
        matches!(update.wavegen_setup, InstrumentSetupState::Armed { .. })
            && wavegen_preset_approx_eq(&applied.wavegen, &expected_preset.wavegen)
    } else {
        true
    };
    let scope_ok = if targets.includes_scope() {
        matches!(update.scope_setup, InstrumentSetupState::Staged { .. })
            && scope_preset_approx_eq(&applied.scope, &expected_preset.scope)
    } else {
        true
    };
    if wavegen_ok && scope_ok {
        Ok(())
    } else {
        Err(setup_gate_error(update))
    }
}

fn wavegen_preset_approx_eq(left: &WavegenPreset, right: &WavegenPreset) -> bool {
    left.waveform == right.waveform
        && left.sync == right.sync
        && float_near(left.frequency_hz, right.frequency_hz, 1e-9)
        && float_near(left.amplitude_vpp, right.amplitude_vpp, 1e-9)
        && float_near(left.offset_v, right.offset_v, 1e-9)
        && float_near(left.phase_deg, right.phase_deg, 1e-9)
}

fn scope_preset_approx_eq(left: &ScopePreset, right: &ScopePreset) -> bool {
    float_near(left.ch4_scale_v_per_div, right.ch4_scale_v_per_div, 1e-9)
        && float_near(
            left.timebase_scale_s_per_div,
            right.timebase_scale_s_per_div,
            1e-9,
        )
}

trait BulkTransport: Send {
    fn write_bulk(&mut self, endpoint: u8, data: &[u8]) -> Result<usize, InstrumentError>;

    fn read_bulk(&mut self, endpoint: u8, buffer: &mut [u8]) -> Result<usize, InstrumentError>;
}

struct RusbBulkTransport {
    handle: rusb::DeviceHandle<rusb::GlobalContext>,
}

impl BulkTransport for RusbBulkTransport {
    fn write_bulk(&mut self, endpoint: u8, data: &[u8]) -> Result<usize, InstrumentError> {
        self.handle
            .write_bulk(endpoint, data, QUERY_TIMEOUT)
            .map_err(|error| InstrumentError::BulkOut {
                context: "USBTMC bulk-out transfer failed".to_owned(),
                source: error.to_string(),
            })
    }

    fn read_bulk(&mut self, endpoint: u8, buffer: &mut [u8]) -> Result<usize, InstrumentError> {
        self.handle
            .read_bulk(endpoint, buffer, QUERY_TIMEOUT)
            .map_err(|error| InstrumentError::BulkIn {
                context: "USBTMC bulk-in transfer failed".to_owned(),
                source: error.to_string(),
            })
    }
}

fn build_bulk_out_packet(
    message_id: u8,
    b_tag: u8,
    transfer_size: u32,
    attributes: u8,
    terminator: u8,
    payload: &[u8],
) -> Vec<u8> {
    let mut packet = Vec::with_capacity(USBTMC_HEADER_BYTES + payload.len() + 3);
    packet.push(message_id);
    packet.push(b_tag);
    packet.push(!b_tag);
    packet.push(0);
    packet.extend_from_slice(&transfer_size.to_le_bytes());
    packet.push(attributes);
    packet.push(terminator);
    packet.push(0);
    packet.push(0);
    packet.extend_from_slice(payload);
    while packet.len() % 4 != 0 {
        packet.push(0);
    }
    packet
}

fn scpi_command_payload(command: &str) -> Vec<u8> {
    let mut payload = command.as_bytes().to_vec();
    if !matches!(payload.last(), Some(b'\n' | b'\r')) {
        payload.push(b'\n');
    }
    payload
}

struct DevDepMsgInHeader {
    transfer_size: usize,
    eom: bool,
}

fn parse_dev_dep_msg_in_header(chunk: &[u8]) -> Result<DevDepMsgInHeader, InstrumentError> {
    if chunk.len() < USBTMC_HEADER_BYTES {
        return Err(InstrumentError::HeaderTooShort { got: chunk.len() });
    }
    if chunk[0] != USBTMC_MSG_IN {
        return Err(InstrumentError::MessageIdMismatch {
            got: chunk[0],
            expected: USBTMC_MSG_IN,
        });
    }
    let transfer_size = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]) as usize;
    if transfer_size > MAX_RESPONSE_BYTES {
        return Err(InstrumentError::ResponseTooLarge {
            declared: transfer_size,
            max: MAX_RESPONSE_BYTES,
        });
    }
    Ok(DevDepMsgInHeader {
        transfer_size,
        eom: chunk[8] & USBTMC_EOM != 0,
    })
}

pub struct UsbtmcLink {
    transport: Box<dyn BulkTransport>,
    bulk_in: u8,
    bulk_out: u8,
    b_tag: u8,
}

impl UsbtmcLink {
    fn next_tag(&mut self) -> u8 {
        self.b_tag = (self.b_tag % 255) + 1;
        self.b_tag
    }

    fn send_bulk_out(
        &mut self,
        message_id: u8,
        transfer_size: u32,
        attributes: u8,
        terminator: u8,
        payload: &[u8],
    ) -> Result<u8, InstrumentError> {
        let b_tag = self.next_tag();
        let packet = build_bulk_out_packet(
            message_id,
            b_tag,
            transfer_size,
            attributes,
            terminator,
            payload,
        );
        let mut offset = 0;
        while offset < packet.len() {
            let written = self
                .transport
                .write_bulk(self.bulk_out, &packet[offset..])?;
            if written == 0 {
                return Err(InstrumentError::ZeroProgressOut);
            }
            offset += written;
        }
        Ok(b_tag)
    }

    fn read_response(&mut self) -> Result<String, InstrumentError> {
        let mut response: Vec<u8> = Vec::new();
        let mut buffer = vec![0u8; USBTMC_HEADER_BYTES + USBTMC_IN_REQUEST_BYTES];
        loop {
            if response.len() >= MAX_RESPONSE_BYTES {
                return Err(InstrumentError::AccumulatedResponseTooLarge {
                    declared: response.len(),
                    max: MAX_RESPONSE_BYTES,
                });
            }
            let request_bytes = USBTMC_IN_REQUEST_BYTES.min(MAX_RESPONSE_BYTES - response.len());
            self.send_bulk_out(
                USBTMC_MSG_IN_REQUEST,
                request_bytes as u32,
                USBTMC_TERM_CHAR_ENABLE,
                USBTMC_TERM_CHAR,
                &[],
            )?;
            let count = self.transport.read_bulk(self.bulk_in, &mut buffer)?;
            if count == 0 {
                return Err(InstrumentError::ZeroProgressIn);
            }
            let header = parse_dev_dep_msg_in_header(&buffer[..count])?;
            if header.transfer_size > request_bytes {
                return Err(InstrumentError::SegmentExceedsRequest {
                    declared: header.transfer_size,
                    requested: request_bytes,
                });
            }
            let mut segment_len = 0usize;
            let available = count - USBTMC_HEADER_BYTES;
            let take = available.min(header.transfer_size);
            response.extend_from_slice(&buffer[USBTMC_HEADER_BYTES..USBTMC_HEADER_BYTES + take]);
            segment_len += take;
            while segment_len < header.transfer_size {
                let count = self.transport.read_bulk(self.bulk_in, &mut buffer)?;
                if count == 0 {
                    return Err(InstrumentError::ZeroProgressInSegment);
                }
                let remaining = header.transfer_size - segment_len;
                let take = count.min(remaining);
                response.extend_from_slice(&buffer[..take]);
                segment_len += take;
            }
            if header.eom {
                break;
            }
            if header.transfer_size == 0 {
                return Err(InstrumentError::ZeroProgressNoEom);
            }
        }
        let text = String::from_utf8_lossy(&response).trim().to_string();
        Ok(text)
    }
}

impl InstrumentLink for UsbtmcLink {
    fn query(&mut self, command: &str) -> Result<String, InstrumentError> {
        if command.is_empty() {
            return Err(InstrumentError::EmptyCommand);
        }
        let payload = scpi_command_payload(command);
        self.send_bulk_out(
            USBTMC_MSG_OUT,
            payload.len() as u32,
            USBTMC_EOM,
            0,
            &payload,
        )?;
        self.read_response()
    }

    fn write(&mut self, command: &str) -> Result<(), InstrumentError> {
        if command.is_empty() {
            return Err(InstrumentError::EmptyCommand);
        }
        let payload = scpi_command_payload(command);
        self.send_bulk_out(
            USBTMC_MSG_OUT,
            payload.len() as u32,
            USBTMC_EOM,
            0,
            &payload,
        )?;
        Ok(())
    }
}

struct UsbtmcEndpoints {
    configuration: u8,
    interface: u8,
    setting: u8,
    bulk_in: u8,
    bulk_out: u8,
}

fn find_usbtmc_endpoints(
    device: &rusb::Device<rusb::GlobalContext>,
    key: DiscoveredDeviceKey,
) -> Result<Option<UsbtmcEndpoints>, DiscoveryFailure> {
    let descriptor =
        device
            .device_descriptor()
            .map_err(|error| DiscoveryFailure::DescriptorFailed {
                bus: key.bus_number,
                address: key.address,
                error: error.to_string(),
            })?;
    let mut fallback: Option<UsbtmcEndpoints> = None;
    for config_index in 0..descriptor.num_configurations() {
        let config = device.config_descriptor(config_index).map_err(|error| {
            DiscoveryFailure::DescriptorFailed {
                bus: key.bus_number,
                address: key.address,
                error: format!("configuration {config_index}: {error}"),
            }
        })?;
        for interface in config.interfaces() {
            for interface_descriptor in interface.descriptors() {
                let mut bulk_in: Option<u8> = None;
                let mut bulk_out: Option<u8> = None;
                for endpoint in interface_descriptor.endpoint_descriptors() {
                    if endpoint.transfer_type() != rusb::TransferType::Bulk {
                        continue;
                    }
                    match endpoint.direction() {
                        rusb::Direction::In => bulk_in = Some(endpoint.address()),
                        rusb::Direction::Out => bulk_out = Some(endpoint.address()),
                    }
                }
                let (Some(bulk_in), Some(bulk_out)) = (bulk_in, bulk_out) else {
                    continue;
                };
                let endpoints = UsbtmcEndpoints {
                    configuration: config.number(),
                    interface: interface_descriptor.interface_number(),
                    setting: interface_descriptor.setting_number(),
                    bulk_in,
                    bulk_out,
                };
                let is_usbtmc = interface_descriptor.class_code() == USBTMC_CLASS
                    && interface_descriptor.sub_class_code() == USBTMC_SUBCLASS
                    && USBTMC_PROTOCOLS.contains(&interface_descriptor.protocol_code());
                if is_usbtmc {
                    return Ok(Some(endpoints));
                }
                if fallback.is_none() {
                    fallback = Some(endpoints);
                }
            }
        }
    }
    Ok(fallback)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DiscoveredDeviceKey {
    bus_number: u8,
    address: u8,
}

struct DiscoveredLink {
    link: Box<dyn InstrumentLink>,
    device_key: Option<DiscoveredDeviceKey>,
}

fn device_key(device: &rusb::Device<rusb::GlobalContext>) -> DiscoveredDeviceKey {
    DiscoveredDeviceKey {
        bus_number: device.bus_number(),
        address: device.address(),
    }
}

fn open_claimed_usbtmc_link(
    device: &rusb::Device<rusb::GlobalContext>,
) -> Result<UsbtmcLink, DiscoveryFailure> {
    let key = device_key(device);
    let handle = device
        .open()
        .map_err(|error| DiscoveryFailure::OpenFailed {
            bus: key.bus_number,
            address: key.address,
            error: error.to_string(),
        })?;
    let endpoints =
        find_usbtmc_endpoints(device, key)?.ok_or(DiscoveryFailure::NoUsbtmcEndpoints {
            bus: key.bus_number,
            address: key.address,
        })?;
    let mut detach_failure: Option<String> = None;
    if let Ok(true) = handle.kernel_driver_active(endpoints.interface)
        && let Err(error) = handle.detach_kernel_driver(endpoints.interface)
    {
        detach_failure = Some(format!("Detach kernel driver failed: {error}"));
    }
    let needs_configuration = match handle.active_configuration() {
        Ok(active) => active != endpoints.configuration,
        Err(_) => true,
    };
    let mut configuration_failure: Option<String> = None;
    if needs_configuration
        && let Err(error) = handle.set_active_configuration(endpoints.configuration)
    {
        configuration_failure = Some(format!("Set active configuration failed: {error}"));
    }
    let claim_failure = |error: String| DiscoveryFailure::ClaimFailed {
        bus: key.bus_number,
        address: key.address,
        interface: endpoints.interface,
        error,
    };
    let claim_error = match handle.claim_interface(endpoints.interface) {
        Ok(()) => None,
        Err(first_error) => {
            if let Ok(true) = handle.kernel_driver_active(endpoints.interface)
                && let Err(error) = handle.detach_kernel_driver(endpoints.interface)
            {
                detach_failure = Some(format!(
                    "Retry detach kernel driver after claim failure failed: {error}"
                ));
            }
            match handle.set_active_configuration(endpoints.configuration) {
                Ok(()) => match handle.claim_interface(endpoints.interface) {
                    Ok(()) => None,
                    Err(second_error) => Some(format!(
                        "Claim interface failed: {first_error}. Retry after setting the active configuration failed: {second_error}"
                    )),
                },
                Err(configuration_error) => Some(format!(
                    "Claim interface failed: {first_error}. Retry setting the active configuration failed: {configuration_error}"
                )),
            }
        }
    };
    if let Some(error) = claim_error {
        let mut details = Vec::new();
        if let Some(detach) = detach_failure {
            details.push(detach);
        }
        if let Some(configuration) = configuration_failure {
            details.push(configuration);
        }
        details.push(error);
        return Err(claim_failure(details.join(". ")));
    }
    if endpoints.setting != 0
        && let Err(error) = handle.set_alternate_setting(endpoints.interface, endpoints.setting)
    {
        return Err(claim_failure(format!(
            "Setting alternate setting {} failed: {error}",
            endpoints.setting
        )));
    }
    Ok(UsbtmcLink {
        transport: Box::new(RusbBulkTransport { handle }),
        bulk_in: endpoints.bulk_in,
        bulk_out: endpoints.bulk_out,
        b_tag: 0,
    })
}

fn identify_instrument_link(
    link: &mut dyn InstrumentLink,
    key: DiscoveredDeviceKey,
) -> Result<InstrumentKind, DiscoveryFailure> {
    let raw = link
        .query("*IDN?")
        .map_err(|error| DiscoveryFailure::IdentifyQueryFailed {
            bus: key.bus_number,
            address: key.address,
            error: error.to_string(),
        })?;
    if verify_identity_response(InstrumentKind::WaveformGenerator, &raw).is_ok() {
        return Ok(InstrumentKind::WaveformGenerator);
    }
    if verify_identity_response(InstrumentKind::Oscilloscope, &raw).is_ok() {
        return Ok(InstrumentKind::Oscilloscope);
    }
    Err(DiscoveryFailure::IdentityMismatch {
        bus: key.bus_number,
        address: key.address,
        expected: expected_bench_identities(),
        got: bounded_snippet(&raw),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct UsbDeviceDescriptor {
    key: DiscoveredDeviceKey,
    vendor_id: u16,
}

enum UsbDiscoveryEntry {
    Device(UsbDeviceDescriptor),
    DescriptorFailed {
        key: DiscoveredDeviceKey,
        error: String,
    },
}

trait BenchUsbBackend: Send {
    fn enumerate(&mut self) -> Result<Vec<UsbDiscoveryEntry>, DiscoveryFailure>;

    fn open_link(
        &mut self,
        device: &UsbDeviceDescriptor,
    ) -> Result<Box<dyn InstrumentLink>, DiscoveryFailure>;
}

struct RusbBenchUsbBackend {
    devices: Vec<rusb::Device<rusb::GlobalContext>>,
}

impl RusbBenchUsbBackend {
    fn new() -> Self {
        Self {
            devices: Vec::new(),
        }
    }
}

impl BenchUsbBackend for RusbBenchUsbBackend {
    fn enumerate(&mut self) -> Result<Vec<UsbDiscoveryEntry>, DiscoveryFailure> {
        let devices = rusb::devices().map_err(|error| DiscoveryFailure::EnumerateFailed {
            error: error.to_string(),
        })?;
        self.devices = devices.iter().collect();
        Ok(self
            .devices
            .iter()
            .map(|device| {
                let key = device_key(device);
                match device.device_descriptor() {
                    Ok(descriptor) => UsbDiscoveryEntry::Device(UsbDeviceDescriptor {
                        key,
                        vendor_id: descriptor.vendor_id(),
                    }),
                    Err(error) => UsbDiscoveryEntry::DescriptorFailed {
                        key,
                        error: error.to_string(),
                    },
                }
            })
            .collect())
    }

    fn open_link(
        &mut self,
        device: &UsbDeviceDescriptor,
    ) -> Result<Box<dyn InstrumentLink>, DiscoveryFailure> {
        let Some(rusb_device) = self
            .devices
            .iter()
            .find(|candidate| device_key(candidate) == device.key)
        else {
            return Err(DiscoveryFailure::OpenFailed {
                bus: device.key.bus_number,
                address: device.key.address,
                error: "device disappeared before it could be opened".to_owned(),
            });
        };
        open_claimed_usbtmc_link(rusb_device).map(|link| Box::new(link) as Box<dyn InstrumentLink>)
    }
}

#[derive(Default)]
struct DiscoveryDisplays {
    wavegen: InstrumentDisplayState,
    scope: InstrumentDisplayState,
}

const DISCOVERY_MESSAGE_MAX_CHARS: usize = 512;

fn bounded_message(message: String) -> String {
    if message.chars().count() <= DISCOVERY_MESSAGE_MAX_CHARS {
        return message;
    }
    message.chars().take(DISCOVERY_MESSAGE_MAX_CHARS).collect()
}

fn discovery_display_for_missing(
    kind: InstrumentKind,
    allow_discovery: bool,
    attributed_devices: usize,
    enumeration_failure: Option<&DiscoveryFailure>,
    failures: &[DiscoveryFailure],
) -> InstrumentDisplayState {
    if !allow_discovery {
        return InstrumentDisplayState::Unreachable;
    }
    if let Some(failure) = enumeration_failure {
        return InstrumentDisplayState::Failed {
            message: bounded_message(format!(
                "{} discovery failed. {failure}",
                kind.display_name()
            )),
        };
    }
    if attributed_devices == 0 && failures.is_empty() {
        return InstrumentDisplayState::Unreachable;
    }
    if failures.is_empty() {
        return InstrumentDisplayState::Failed {
            message: bounded_message(format!(
                "{} discovery failed. No matching Keysight instrument was enumerated.",
                kind.display_name()
            )),
        };
    }
    let joined = failures
        .iter()
        .map(|failure| failure.to_string())
        .collect::<Vec<_>>()
        .join(". ");
    InstrumentDisplayState::Failed {
        message: bounded_message(format!(
            "{} discovery failed. {joined}",
            kind.display_name()
        )),
    }
}

fn resolve_discovery_attribution(
    wavegen_missing: bool,
    scope_missing: bool,
    mut wavegen_failures: Vec<DiscoveryFailure>,
    mut scope_failures: Vec<DiscoveryFailure>,
    unattributed: Vec<DiscoveryFailure>,
) -> (Vec<DiscoveryFailure>, Vec<DiscoveryFailure>) {
    match (wavegen_missing, scope_missing) {
        (true, true) => {
            if !unattributed.is_empty() {
                wavegen_failures.extend(unattributed.iter().cloned());
                scope_failures.extend(unattributed);
            }
        }
        (true, false) => wavegen_failures.extend(unattributed),
        (false, true) => scope_failures.extend(unattributed),
        (false, false) => {}
    }
    (wavegen_failures, scope_failures)
}

fn assign_discovered_link(
    kind: InstrumentKind,
    link: Box<dyn InstrumentLink>,
    key: DiscoveredDeviceKey,
    wavegen: &mut Option<DiscoveredLink>,
    scope: &mut Option<DiscoveredLink>,
) -> Result<(), DiscoveryFailure> {
    let slot = match kind {
        InstrumentKind::WaveformGenerator => wavegen,
        InstrumentKind::Oscilloscope => scope,
    };
    if slot.is_some() {
        return Err(DiscoveryFailure::IdentityMismatch {
            bus: key.bus_number,
            address: key.address,
            expected: format!("{} {}", kind.model(), kind.serial()),
            got: "a second device verified as the same instrument".to_owned(),
        });
    }
    *slot = Some(DiscoveredLink {
        link,
        device_key: Some(key),
    });
    Ok(())
}

fn ensure_both_links(
    usb: &mut dyn BenchUsbBackend,
    wavegen: &mut WorkerInstrument,
    scope: &mut WorkerInstrument,
    allow_discovery: bool,
) -> DiscoveryDisplays {
    ensure_links_for(
        usb,
        wavegen,
        scope,
        allow_discovery,
        BenchInstrumentTargets::Both,
    )
}

fn retained_device_key_excludes(
    key: DiscoveredDeviceKey,
    wavegen_key: Option<DiscoveredDeviceKey>,
    scope_key: Option<DiscoveredDeviceKey>,
) -> bool {
    wavegen_key == Some(key) || scope_key == Some(key)
}

fn discover_bench_links(
    backend: &mut dyn BenchUsbBackend,
    wavegen: &mut WorkerInstrument,
    scope: &mut WorkerInstrument,
    targets: BenchInstrumentTargets,
) -> DiscoveryDisplays {
    let mut displays = DiscoveryDisplays::default();
    let need_wavegen = targets.includes_wavegen() && wavegen.link.is_none();
    let need_scope = targets.includes_scope() && scope.link.is_none();
    if !need_wavegen && !need_scope {
        return displays;
    }
    let entries = match backend.enumerate() {
        Ok(entries) => entries,
        Err(failure) => {
            displays.wavegen = discovery_display_for_missing(
                InstrumentKind::WaveformGenerator,
                true,
                0,
                Some(&failure),
                &[],
            );
            displays.scope = discovery_display_for_missing(
                InstrumentKind::Oscilloscope,
                true,
                0,
                Some(&failure),
                &[],
            );
            return displays;
        }
    };
    let mut identified_wavegen_devices = 0usize;
    let mut identified_scope_devices = 0usize;
    let mut wavegen_failures: Vec<DiscoveryFailure> = Vec::new();
    let mut scope_failures: Vec<DiscoveryFailure> = Vec::new();
    let mut unattributed_failures: Vec<DiscoveryFailure> = Vec::new();
    let mut discovered_wavegen: Option<DiscoveredLink> = None;
    let mut discovered_scope: Option<DiscoveredLink> = None;
    for entry in entries {
        let descriptor = match entry {
            UsbDiscoveryEntry::Device(descriptor) => descriptor,
            UsbDiscoveryEntry::DescriptorFailed { key, error } => {
                unattributed_failures.push(DiscoveryFailure::DescriptorFailed {
                    bus: key.bus_number,
                    address: key.address,
                    error,
                });
                continue;
            }
        };
        let key = descriptor.key;
        if retained_device_key_excludes(key, wavegen.device_key, scope.device_key) {
            continue;
        }
        if descriptor.vendor_id != KEYSIGHT_USB_VID {
            continue;
        }
        let mut link = match backend.open_link(&descriptor) {
            Ok(link) => link,
            Err(failure) => {
                unattributed_failures.push(failure);
                continue;
            }
        };
        let kind = match identify_instrument_link(link.as_mut(), key) {
            Ok(kind) => kind,
            Err(failure) => {
                unattributed_failures.push(failure);
                continue;
            }
        };
        match kind {
            InstrumentKind::WaveformGenerator => {
                identified_wavegen_devices += 1;
                if !need_wavegen {
                    continue;
                }
            }
            InstrumentKind::Oscilloscope => {
                identified_scope_devices += 1;
                if !need_scope {
                    continue;
                }
            }
        }
        if let Err(failure) = assign_discovered_link(
            kind,
            link,
            key,
            &mut discovered_wavegen,
            &mut discovered_scope,
        ) {
            match kind {
                InstrumentKind::WaveformGenerator => wavegen_failures.push(failure),
                InstrumentKind::Oscilloscope => scope_failures.push(failure),
            }
        }
    }
    if need_wavegen && let Some(discovered) = discovered_wavegen {
        wavegen.device_key = discovered.device_key;
        wavegen.link = Some(discovered.link);
    }
    if need_scope && let Some(discovered) = discovered_scope {
        scope.device_key = discovered.device_key;
        scope.link = Some(discovered.link);
    }
    let still_missing_wavegen = targets.includes_wavegen() && wavegen.link.is_none();
    let still_missing_scope = targets.includes_scope() && scope.link.is_none();
    let (wavegen_failures, scope_failures) = resolve_discovery_attribution(
        still_missing_wavegen,
        still_missing_scope,
        wavegen_failures,
        scope_failures,
        unattributed_failures,
    );
    if still_missing_wavegen {
        displays.wavegen = discovery_display_for_missing(
            InstrumentKind::WaveformGenerator,
            true,
            identified_wavegen_devices,
            None,
            &wavegen_failures,
        );
    }
    if still_missing_scope {
        displays.scope = discovery_display_for_missing(
            InstrumentKind::Oscilloscope,
            true,
            identified_scope_devices,
            None,
            &scope_failures,
        );
    }
    displays
}

fn ensure_links_for(
    usb: &mut dyn BenchUsbBackend,
    wavegen: &mut WorkerInstrument,
    scope: &mut WorkerInstrument,
    allow_discovery: bool,
    targets: BenchInstrumentTargets,
) -> DiscoveryDisplays {
    let mut displays = DiscoveryDisplays::default();
    let need_wavegen = targets.includes_wavegen() && wavegen.link.is_none();
    let need_scope = targets.includes_scope() && scope.link.is_none();
    if !allow_discovery {
        if need_wavegen {
            displays.wavegen = InstrumentDisplayState::Unreachable;
        }
        if need_scope {
            displays.scope = InstrumentDisplayState::Unreachable;
        }
        return displays;
    }
    if !need_wavegen && !need_scope {
        return displays;
    }
    discover_bench_links(usb, wavegen, scope, targets)
}

struct OperationOutcome {
    display: InstrumentDisplayState,
    snapshot: Option<InstrumentSnapshot>,
}

fn failed_outcome(message: String) -> OperationOutcome {
    OperationOutcome {
        display: InstrumentDisplayState::Failed { message },
        snapshot: None,
    }
}

fn failed_display_change(error: DisplayChangeError) -> OperationOutcome {
    OperationOutcome {
        display: InstrumentDisplayState::Failed {
            message: error.message,
        },
        snapshot: error.after,
    }
}

struct DisplayChangeError {
    message: String,
    before: Option<InstrumentSnapshot>,
    after: Option<InstrumentSnapshot>,
}

fn display_change_error(
    message: String,
    before: Option<InstrumentSnapshot>,
    after: Option<InstrumentSnapshot>,
) -> DisplayChangeError {
    DisplayChangeError {
        message,
        before,
        after,
    }
}

fn run_display_change(
    link: &mut dyn InstrumentLink,
    kind: InstrumentKind,
    targets: &[(AttributeId, InstrumentValue)],
) -> Result<(InstrumentSnapshot, InstrumentSnapshot), DisplayChangeError> {
    verify_link_identity(link, kind).map_err(|error| {
        display_change_error(
            format!("cannot read *IDN? from {}: {error}", kind.name()),
            None,
            None,
        )
    })?;
    let before = blanket_snapshot(link, kind)
        .map_err(|error| display_change_error(error.to_string(), None, None))?;
    let allowed_changed: BTreeSet<AttributeId> = targets.iter().map(|(id, _)| *id).collect();
    for (id, value) in targets {
        let definition = attribute_definition(*id).ok_or_else(|| {
            display_change_error(
                format!("unknown instrument attribute {id:?}"),
                Some(before.clone()),
                None,
            )
        })?;
        if !definition.display_relevant {
            return Err(display_change_error(
                format!(
                    "attribute {} is not a display attribute and must never be written by a display change",
                    definition.label
                ),
                Some(before.clone()),
                None,
            ));
        }
        let command = build_set_command(definition, value)
            .map_err(|message| display_change_error(message, Some(before.clone()), None))?;
        link.write(&command).map_err(|message| {
            display_change_error(
                format!(
                    "cannot write {} {} on {}: {command}: {message}",
                    definition.label,
                    definition.query,
                    kind.name()
                ),
                Some(before.clone()),
                None,
            )
        })?;
    }
    let after = blanket_snapshot(link, kind)
        .map_err(|error| display_change_error(error.to_string(), Some(before.clone()), None))?;
    verify_unchanged_except(&before, &after, &allowed_changed).map_err(|changed| {
        display_change_error(
            format!(
                "blanket verification failed for {}: changed attributes beyond display attributes: {changed:?}",
                kind.name()
            ),
            Some(before.clone()),
            Some(after.clone()),
        )
    })?;
    for (id, value) in targets {
        if !values_equal(after.get(id), Some(value)) {
            return Err(display_change_error(
                format!(
                    "display attribute {id:?} on {} did not reach requested value {}",
                    kind.name(),
                    format_attribute_value(value)
                ),
                Some(before.clone()),
                Some(after.clone()),
            ));
        }
    }
    Ok((before, after))
}

fn capture_scope_display_values(
    before: &InstrumentSnapshot,
    captured_intensity: &mut Option<u64>,
    captured_labels_on: &mut Option<bool>,
    captured_ch4_display_on: &mut Option<bool>,
) {
    if captured_intensity.is_none()
        && let Some(InstrumentValue::U64(intensity)) = before.get(&AttributeId::Oscilloscope(
            ScopeAttribute::WaveformIntensity,
        ))
    {
        *captured_intensity = Some(*intensity);
    }
    if captured_labels_on.is_none()
        && let Some(InstrumentValue::Bool(labels_on)) =
            before.get(&AttributeId::Oscilloscope(ScopeAttribute::LabelsOn))
    {
        *captured_labels_on = Some(*labels_on);
    }
    if captured_ch4_display_on.is_none()
        && let Some(InstrumentValue::Bool(ch4_display_on)) =
            before.get(&AttributeId::Oscilloscope(ScopeAttribute::Ch4DisplayOn))
    {
        *captured_ch4_display_on = Some(*ch4_display_on);
    }
}

fn capture_wavegen_display(before: &InstrumentSnapshot, captured_display_on: &mut Option<bool>) {
    if captured_display_on.is_none()
        && let Some(InstrumentValue::Bool(display_on)) =
            before.get(&AttributeId::WaveformGenerator(WavegenAttribute::DisplayOn))
    {
        *captured_display_on = Some(*display_on);
    }
}

fn apply_wavegen_displays(
    link: &mut dyn InstrumentLink,
    displays_on: bool,
    captured_display_on: &mut Option<bool>,
) -> OperationOutcome {
    if displays_on {
        let targets: Vec<(AttributeId, InstrumentValue)> = captured_display_on
            .map(|display_on| {
                vec![(
                    AttributeId::WaveformGenerator(WavegenAttribute::DisplayOn),
                    InstrumentValue::Bool(display_on),
                )]
            })
            .unwrap_or_default();
        return match run_display_change(link, InstrumentKind::WaveformGenerator, &targets) {
            Ok((_, after)) => {
                *captured_display_on = None;
                OperationOutcome {
                    display: InstrumentDisplayState::Unknown,
                    snapshot: Some(after),
                }
            }
            Err(error) => failed_display_change(error),
        };
    }
    let targets = vec![(
        AttributeId::WaveformGenerator(WavegenAttribute::DisplayOn),
        InstrumentValue::Bool(false),
    )];
    match run_display_change(link, InstrumentKind::WaveformGenerator, &targets) {
        Ok((before, after)) => {
            capture_wavegen_display(&before, captured_display_on);
            OperationOutcome {
                display: InstrumentDisplayState::DarkConfirmed,
                snapshot: Some(after),
            }
        }
        Err(error) => {
            if let Some(before) = &error.before {
                capture_wavegen_display(before, captured_display_on);
            }
            failed_display_change(error)
        }
    }
}

fn apply_scope_displays(
    link: &mut dyn InstrumentLink,
    displays_on: bool,
    captured_intensity: &mut Option<u64>,
    captured_labels_on: &mut Option<bool>,
    captured_ch4_display_on: &mut Option<bool>,
) -> OperationOutcome {
    if displays_on {
        let mut targets: Vec<(AttributeId, InstrumentValue)> = Vec::new();
        if let Some(intensity) = *captured_intensity {
            targets.push((
                AttributeId::Oscilloscope(ScopeAttribute::WaveformIntensity),
                InstrumentValue::U64(intensity),
            ));
        }
        if let Some(labels_on) = *captured_labels_on {
            targets.push((
                AttributeId::Oscilloscope(ScopeAttribute::LabelsOn),
                InstrumentValue::Bool(labels_on),
            ));
        }
        if let Some(ch4_display_on) = *captured_ch4_display_on {
            targets.push((
                AttributeId::Oscilloscope(ScopeAttribute::Ch4DisplayOn),
                InstrumentValue::Bool(ch4_display_on),
            ));
        }
        return match run_display_change(link, InstrumentKind::Oscilloscope, &targets) {
            Ok((_, after)) => {
                *captured_intensity = None;
                *captured_labels_on = None;
                *captured_ch4_display_on = None;
                OperationOutcome {
                    display: InstrumentDisplayState::Unknown,
                    snapshot: Some(after),
                }
            }
            Err(error) => failed_display_change(error),
        };
    }
    let targets = vec![
        (
            AttributeId::Oscilloscope(ScopeAttribute::WaveformIntensity),
            InstrumentValue::U64(0),
        ),
        (
            AttributeId::Oscilloscope(ScopeAttribute::LabelsOn),
            InstrumentValue::Bool(false),
        ),
        (
            AttributeId::Oscilloscope(ScopeAttribute::Ch4DisplayOn),
            InstrumentValue::Bool(false),
        ),
    ];
    match run_display_change(link, InstrumentKind::Oscilloscope, &targets) {
        Ok((before, after)) => {
            capture_scope_display_values(
                &before,
                captured_intensity,
                captured_labels_on,
                captured_ch4_display_on,
            );
            OperationOutcome {
                display: InstrumentDisplayState::BlankedConfirmed,
                snapshot: Some(after),
            }
        }
        Err(error) => {
            if let Some(before) = &error.before {
                capture_scope_display_values(
                    before,
                    captured_intensity,
                    captured_labels_on,
                    captured_ch4_display_on,
                );
            }
            failed_display_change(error)
        }
    }
}

fn query_instrument(
    link: &mut dyn InstrumentLink,
    kind: InstrumentKind,
    previous_display: &InstrumentDisplayState,
) -> OperationOutcome {
    if let Err(error) = verify_link_identity(link, kind) {
        return failed_outcome(format!("cannot read *IDN? from {}: {error}", kind.name()));
    }
    let snapshot = match blanket_snapshot(link, kind) {
        Ok(snapshot) => snapshot,
        Err(error) => return failed_outcome(error.to_string()),
    };
    let display = reconcile_display_from_snapshot(kind, previous_display, &snapshot);
    OperationOutcome {
        display,
        snapshot: Some(snapshot),
    }
}

struct SetupOutcome {
    setup: InstrumentSetupState,
    snapshot: Option<InstrumentSnapshot>,
}

fn reconcile_display_from_snapshot(
    kind: InstrumentKind,
    previous_display: &InstrumentDisplayState,
    snapshot: &InstrumentSnapshot,
) -> InstrumentDisplayState {
    match kind {
        InstrumentKind::WaveformGenerator => {
            let display_on =
                snapshot.get(&AttributeId::WaveformGenerator(WavegenAttribute::DisplayOn));
            if *previous_display == InstrumentDisplayState::DarkConfirmed
                && display_on == Some(&InstrumentValue::Bool(false))
            {
                InstrumentDisplayState::DarkConfirmed
            } else {
                InstrumentDisplayState::Unknown
            }
        }
        InstrumentKind::Oscilloscope => {
            let blanked = snapshot.get(&AttributeId::Oscilloscope(ScopeAttribute::Ch4DisplayOn))
                == Some(&InstrumentValue::Bool(false))
                && snapshot.get(&AttributeId::Oscilloscope(
                    ScopeAttribute::WaveformIntensity,
                )) == Some(&InstrumentValue::U64(0))
                && snapshot.get(&AttributeId::Oscilloscope(ScopeAttribute::LabelsOn))
                    == Some(&InstrumentValue::Bool(false));
            if *previous_display == InstrumentDisplayState::BlankedConfirmed && blanked {
                InstrumentDisplayState::BlankedConfirmed
            } else {
                InstrumentDisplayState::Unknown
            }
        }
    }
}

fn reconcile_display_after_setup(
    kind: InstrumentKind,
    previous_display: &InstrumentDisplayState,
    setup: &InstrumentSetupState,
    snapshot: &Option<InstrumentSnapshot>,
) -> InstrumentDisplayState {
    if let Some(snapshot) = snapshot {
        reconcile_display_from_snapshot(kind, previous_display, snapshot)
    } else {
        match setup {
            InstrumentSetupState::Unreachable => InstrumentDisplayState::Unreachable,
            InstrumentSetupState::Failed { message } => InstrumentDisplayState::Failed {
                message: message.clone(),
            },
            InstrumentSetupState::Idle
            | InstrumentSetupState::Staged { .. }
            | InstrumentSetupState::Armed { .. } => previous_display.clone(),
        }
    }
}

fn setup_state_from_missing_display(display: InstrumentDisplayState) -> InstrumentSetupState {
    match display {
        InstrumentDisplayState::Failed { message } => InstrumentSetupState::Failed { message },
        InstrumentDisplayState::Unknown
        | InstrumentDisplayState::Unreachable
        | InstrumentDisplayState::DarkConfirmed
        | InstrumentDisplayState::BlankedConfirmed => InstrumentSetupState::Unreachable,
    }
}

fn error_queue_is_clean(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed == "0" || trimmed == "+0" || trimmed.starts_with("+0,") || trimmed.starts_with("0,")
}

fn preflight_instrument(
    link: &mut dyn InstrumentLink,
    kind: InstrumentKind,
) -> Result<InstrumentSnapshot, InstrumentSetupState> {
    if let Err(error) = verify_link_identity(link, kind) {
        return Err(InstrumentSetupState::Failed {
            message: format!("cannot read *IDN? from {}: {error}", kind.name()),
        });
    }
    blanket_snapshot(link, kind).map_err(|error| InstrumentSetupState::Failed {
        message: error.to_string(),
    })
}

fn verify_wavegen_snapshot(
    before: &InstrumentSnapshot,
    after: &InstrumentSnapshot,
    preset: &WavegenPreset,
    expected_output: bool,
    expected_sync: bool,
) -> Result<(), String> {
    let allowed_changed = BTreeSet::from([
        AttributeId::WaveformGenerator(WavegenAttribute::Function),
        AttributeId::WaveformGenerator(WavegenAttribute::FrequencyHz),
        AttributeId::WaveformGenerator(WavegenAttribute::VoltageVpp),
        AttributeId::WaveformGenerator(WavegenAttribute::OffsetV),
        AttributeId::WaveformGenerator(WavegenAttribute::PhaseDeg),
        AttributeId::WaveformGenerator(WavegenAttribute::OutputOn),
        AttributeId::WaveformGenerator(WavegenAttribute::SyncOn),
        AttributeId::WaveformGenerator(WavegenAttribute::ErrorQueue),
    ]);
    if let Err(changed) = verify_unchanged_except(before, after, &allowed_changed) {
        return Err(format!(
            "waveform generator preset altered unexpected attributes: {changed:?}"
        ));
    }
    let mut mismatches = Vec::new();
    match after.get(&AttributeId::WaveformGenerator(WavegenAttribute::Function)) {
        Some(InstrumentValue::Text(raw))
            if WaveformFunction::parse(raw) == Some(preset.waveform) => {}
        other => mismatches.push(format!(
            "function: expected {}, read back {other:?}",
            preset.waveform.scpi_name()
        )),
    }
    if preset.waveform.uses_frequency_and_amplitude() {
        let freq_tol = 0.001_f64.max(preset.frequency_hz * 0.001);
        match after.get(&AttributeId::WaveformGenerator(
            WavegenAttribute::FrequencyHz,
        )) {
            Some(InstrumentValue::F64(actual))
                if (actual - preset.frequency_hz).abs() <= freq_tol => {}
            other => mismatches.push(format!(
                "frequency: expected {} Hz, read back {other:?}",
                preset.frequency_hz
            )),
        }
        match after.get(&AttributeId::WaveformGenerator(
            WavegenAttribute::VoltageVpp,
        )) {
            Some(InstrumentValue::F64(actual))
                if (actual - preset.amplitude_vpp).abs() <= 0.005 => {}
            other => mismatches.push(format!(
                "amplitude: expected {} Vpp, read back {other:?}",
                preset.amplitude_vpp
            )),
        }
    }
    match after.get(&AttributeId::WaveformGenerator(WavegenAttribute::OffsetV)) {
        Some(InstrumentValue::F64(actual)) if (actual - preset.offset_v).abs() <= 0.005 => {}
        other => mismatches.push(format!(
            "offset: expected {} V, read back {other:?}",
            preset.offset_v
        )),
    }
    if preset.waveform.supports_phase() {
        match after.get(&AttributeId::WaveformGenerator(WavegenAttribute::PhaseDeg)) {
            Some(InstrumentValue::F64(actual)) if (actual - preset.phase_deg).abs() <= 0.1 => {}
            other => mismatches.push(format!(
                "phase: expected {} deg, read back {other:?}",
                preset.phase_deg
            )),
        }
    }
    if after.get(&AttributeId::WaveformGenerator(WavegenAttribute::OutputOn))
        != Some(&InstrumentValue::Bool(expected_output))
    {
        mismatches.push(format!(
            "output: expected {expected_output}, read back {:?}",
            after.get(&AttributeId::WaveformGenerator(WavegenAttribute::OutputOn))
        ));
    }
    if after.get(&AttributeId::WaveformGenerator(WavegenAttribute::SyncOn))
        != Some(&InstrumentValue::Bool(expected_sync))
    {
        mismatches.push(format!(
            "sync: expected {expected_sync}, read back {:?}",
            after.get(&AttributeId::WaveformGenerator(WavegenAttribute::SyncOn))
        ));
    }
    match after.get(&AttributeId::WaveformGenerator(
        WavegenAttribute::ErrorQueue,
    )) {
        Some(InstrumentValue::Text(error_text)) if error_queue_is_clean(error_text) => {}
        Some(InstrumentValue::Text(error_text)) => {
            mismatches.push(format!("instrument error queue: {error_text}"))
        }
        other => mismatches.push(format!("instrument error queue unavailable: {other:?}")),
    }
    if !mismatches.is_empty() {
        return Err(format!(
            "waveform generator readback mismatch: {}",
            mismatches.join(". ")
        ));
    }
    Ok(())
}

fn rollback_wavegen_activation(link: &mut dyn InstrumentLink) -> Option<InstrumentSnapshot> {
    let _ = link.write("OUTPut:SYNC OFF");
    let _ = link.write("OUTPut OFF");
    let _ = link.write("*CLS");
    blanket_snapshot(link, InstrumentKind::WaveformGenerator).ok()
}

fn activation_failure_outcome(
    message: String,
    rollback_snapshot: Option<InstrumentSnapshot>,
) -> SetupOutcome {
    let mut problems: Vec<String> = Vec::new();
    match &rollback_snapshot {
        None => problems
            .push("The waveform generator link was lost while turning the output off.".to_owned()),
        Some(snapshot) => {
            if snapshot.get(&AttributeId::WaveformGenerator(WavegenAttribute::OutputOn))
                != Some(&InstrumentValue::Bool(false))
            {
                problems
                    .push("The waveform generator output could not be confirmed off.".to_owned());
            }
            if snapshot.get(&AttributeId::WaveformGenerator(WavegenAttribute::SyncOn))
                != Some(&InstrumentValue::Bool(false))
            {
                problems.push("Waveform generator sync could not be confirmed off.".to_owned());
            }
            match snapshot.get(&AttributeId::WaveformGenerator(
                WavegenAttribute::ErrorQueue,
            )) {
                Some(InstrumentValue::Text(error_text)) if error_queue_is_clean(error_text) => {}
                Some(InstrumentValue::Text(error_text)) => problems.push(format!(
                    "Instrument error queue is not clean after rollback: {error_text}."
                )),
                other => problems.push(format!(
                    "Instrument error queue could not be verified after rollback: {other:?}."
                )),
            }
        }
    }
    let message = if problems.is_empty() {
        message
    } else {
        format!("{message}. {}", problems.join(" "))
    };
    SetupOutcome {
        setup: InstrumentSetupState::Failed { message },
        snapshot: rollback_snapshot,
    }
}

fn apply_wavegen_preset_with_before(
    link: &mut dyn InstrumentLink,
    preset: &WavegenPreset,
    mode: WavegenOutputMode,
    before: InstrumentSnapshot,
) -> SetupOutcome {
    let parameter_commands = match build_wavegen_parameter_commands(preset) {
        Ok(commands) => commands,
        Err(message) => {
            return SetupOutcome {
                setup: InstrumentSetupState::Failed { message },
                snapshot: Some(before),
            };
        }
    };
    for command in &parameter_commands {
        if let Err(error) = link.write(command) {
            return SetupOutcome {
                setup: InstrumentSetupState::Failed {
                    message: format!("cannot write waveform generator command {command}: {error}"),
                },
                snapshot: None,
            };
        }
    }
    let staged_after = match blanket_snapshot(link, InstrumentKind::WaveformGenerator) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            return SetupOutcome {
                setup: InstrumentSetupState::Failed {
                    message: error.to_string(),
                },
                snapshot: None,
            };
        }
    };
    if let Err(message) = verify_wavegen_snapshot(&before, &staged_after, preset, false, false) {
        return SetupOutcome {
            setup: InstrumentSetupState::Failed { message },
            snapshot: Some(staged_after),
        };
    }
    match mode {
        WavegenOutputMode::StagedOff => SetupOutcome {
            setup: InstrumentSetupState::Staged {
                applied_unix_ms: now_unix_ms(),
            },
            snapshot: Some(staged_after),
        },
        WavegenOutputMode::ArmedOn { sync } => {
            let activation_commands = build_wavegen_activation_commands(sync);
            for command in &activation_commands {
                if let Err(error) = link.write(command) {
                    let rollback = rollback_wavegen_activation(link);
                    return activation_failure_outcome(
                        format!("cannot write waveform generator command {command}: {error}"),
                        rollback,
                    );
                }
            }
            let armed_after = match blanket_snapshot(link, InstrumentKind::WaveformGenerator) {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    let rollback = rollback_wavegen_activation(link);
                    return activation_failure_outcome(error.to_string(), rollback);
                }
            };
            if let Err(message) =
                verify_wavegen_snapshot(&staged_after, &armed_after, preset, true, sync)
            {
                let rollback = rollback_wavegen_activation(link);
                return activation_failure_outcome(message, rollback);
            }
            SetupOutcome {
                setup: InstrumentSetupState::Armed {
                    applied_unix_ms: now_unix_ms(),
                },
                snapshot: Some(armed_after),
            }
        }
    }
}

#[cfg(test)]
fn apply_wavegen_preset(
    link: &mut dyn InstrumentLink,
    preset: &WavegenPreset,
    mode: WavegenOutputMode,
) -> SetupOutcome {
    match preflight_instrument(link, InstrumentKind::WaveformGenerator) {
        Ok(before) => apply_wavegen_preset_with_before(link, preset, mode, before),
        Err(setup) => SetupOutcome {
            setup,
            snapshot: None,
        },
    }
}

fn apply_scope_preset_with_before(
    link: &mut dyn InstrumentLink,
    preset: &ScopePreset,
    before: InstrumentSnapshot,
) -> SetupOutcome {
    let commands = match build_scope_commands(preset) {
        Ok(commands) => commands,
        Err(message) => {
            return SetupOutcome {
                setup: InstrumentSetupState::Failed { message },
                snapshot: Some(before),
            };
        }
    };
    for command in &commands {
        if let Err(error) = link.write(command) {
            return SetupOutcome {
                setup: InstrumentSetupState::Failed {
                    message: format!("cannot write oscilloscope command {command}: {error}"),
                },
                snapshot: None,
            };
        }
    }
    let after = match blanket_snapshot(link, InstrumentKind::Oscilloscope) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            return SetupOutcome {
                setup: InstrumentSetupState::Failed {
                    message: error.to_string(),
                },
                snapshot: None,
            };
        }
    };
    let allowed_changed = BTreeSet::from([
        AttributeId::Oscilloscope(ScopeAttribute::Ch4ScaleVPerDiv),
        AttributeId::Oscilloscope(ScopeAttribute::TimebaseSPerDiv),
    ]);
    if let Err(changed) = verify_unchanged_except(&before, &after, &allowed_changed) {
        return SetupOutcome {
            setup: InstrumentSetupState::Failed {
                message: format!("oscilloscope preset altered unexpected attributes: {changed:?}"),
            },
            snapshot: Some(after),
        };
    }
    let mut mismatches = Vec::new();
    let ch4_tol = 1e-4_f64.max(preset.ch4_scale_v_per_div * 0.02);
    match after.get(&AttributeId::Oscilloscope(ScopeAttribute::Ch4ScaleVPerDiv)) {
        Some(InstrumentValue::F64(actual))
            if (actual - preset.ch4_scale_v_per_div).abs() <= ch4_tol => {}
        other => mismatches.push(format!(
            "CH4 scale: expected {} V/div, read back {other:?}",
            preset.ch4_scale_v_per_div
        )),
    }
    let tb_tol = 1e-6_f64.max(preset.timebase_scale_s_per_div * 0.02);
    match after.get(&AttributeId::Oscilloscope(ScopeAttribute::TimebaseSPerDiv)) {
        Some(InstrumentValue::F64(actual))
            if (actual - preset.timebase_scale_s_per_div).abs() <= tb_tol => {}
        other => mismatches.push(format!(
            "timebase scale: expected {} s/div, read back {other:?}",
            preset.timebase_scale_s_per_div
        )),
    }
    if !mismatches.is_empty() {
        return SetupOutcome {
            setup: InstrumentSetupState::Failed {
                message: format!("oscilloscope readback mismatch: {}", mismatches.join(". ")),
            },
            snapshot: Some(after),
        };
    }
    SetupOutcome {
        setup: InstrumentSetupState::Staged {
            applied_unix_ms: now_unix_ms(),
        },
        snapshot: Some(after),
    }
}

struct AtomicSetupResult {
    wavegen_setup: InstrumentSetupState,
    scope_setup: InstrumentSetupState,
    wavegen_snapshot: Option<InstrumentSnapshot>,
    scope_snapshot: Option<InstrumentSnapshot>,
    applied_targets: BenchInstrumentTargets,
    applied_preset: Option<BenchPreset>,
}

struct BenchPreflightOutcome {
    wavegen_before: Option<InstrumentSnapshot>,
    scope_before: Option<InstrumentSnapshot>,
    wavegen_error: Option<InstrumentSetupState>,
    scope_error: Option<InstrumentSetupState>,
}

fn preflight_bench_setup(
    usb: &mut dyn BenchUsbBackend,
    wavegen: &mut WorkerInstrument,
    scope: &mut WorkerInstrument,
    allow_discovery: bool,
    targets: BenchInstrumentTargets,
) -> BenchPreflightOutcome {
    let mut wavegen_before: Option<InstrumentSnapshot> = None;
    let mut scope_before: Option<InstrumentSnapshot> = None;
    let mut wavegen_error: Option<InstrumentSetupState> = None;
    let mut scope_error: Option<InstrumentSetupState> = None;
    for attempt in 0..2 {
        let discovery = ensure_links_for(usb, wavegen, scope, allow_discovery, targets);
        let mut dropped_retained_wavegen = false;
        let mut dropped_retained_scope = false;
        if targets.includes_wavegen() && wavegen_before.is_none() {
            wavegen_error = None;
            match wavegen.link.as_deref_mut() {
                Some(link) => match preflight_instrument(link, InstrumentKind::WaveformGenerator) {
                    Ok(snapshot) => wavegen_before = Some(snapshot),
                    Err(failed) => {
                        dropped_retained_wavegen = true;
                        wavegen.drop_link_after_failed_setup(&failed, &None);
                        wavegen_error = Some(failed);
                    }
                },
                None => {
                    wavegen_error = Some(setup_state_from_missing_display(discovery.wavegen));
                }
            }
        }
        if targets.includes_scope() && scope_before.is_none() {
            scope_error = None;
            match scope.link.as_deref_mut() {
                Some(link) => match preflight_instrument(link, InstrumentKind::Oscilloscope) {
                    Ok(snapshot) => scope_before = Some(snapshot),
                    Err(failed) => {
                        dropped_retained_scope = true;
                        scope.drop_link_after_failed_setup(&failed, &None);
                        scope_error = Some(failed);
                    }
                },
                None => {
                    scope_error = Some(setup_state_from_missing_display(discovery.scope));
                }
            }
        }
        let should_retry =
            attempt == 0 && allow_discovery && (dropped_retained_wavegen || dropped_retained_scope);
        if !should_retry {
            break;
        }
    }
    if !targets.includes_wavegen() {
        wavegen_error = None;
    }
    if !targets.includes_scope() {
        scope_error = None;
    }
    BenchPreflightOutcome {
        wavegen_before,
        scope_before,
        wavegen_error,
        scope_error,
    }
}

fn execute_atomic_bench_setup(
    usb: &mut dyn BenchUsbBackend,
    wavegen: &mut WorkerInstrument,
    scope: &mut WorkerInstrument,
    allow_discovery: bool,
    targets: BenchInstrumentTargets,
    preset: BenchPreset,
    wavegen_mode: WavegenOutputMode,
) -> AtomicSetupResult {
    if targets.is_empty() {
        return AtomicSetupResult {
            wavegen_setup: InstrumentSetupState::Idle,
            scope_setup: InstrumentSetupState::Idle,
            wavegen_snapshot: None,
            scope_snapshot: None,
            applied_targets: BenchInstrumentTargets::None,
            applied_preset: None,
        };
    }
    if targets.includes_wavegen()
        && let Err(message) = preset.wavegen.validate()
    {
        return AtomicSetupResult {
            wavegen_setup: InstrumentSetupState::Failed {
                message: message.clone(),
            },
            scope_setup: if targets.includes_scope() {
                InstrumentSetupState::Failed {
                    message: format!("aborted before writes: {message}"),
                }
            } else {
                InstrumentSetupState::Idle
            },
            wavegen_snapshot: None,
            scope_snapshot: None,
            applied_targets: BenchInstrumentTargets::None,
            applied_preset: None,
        };
    }
    if targets.includes_scope()
        && let Err(message) = preset.scope.validate()
    {
        return AtomicSetupResult {
            wavegen_setup: if targets.includes_wavegen() {
                InstrumentSetupState::Failed {
                    message: format!("aborted before writes: {message}"),
                }
            } else {
                InstrumentSetupState::Idle
            },
            scope_setup: InstrumentSetupState::Failed { message },
            wavegen_snapshot: None,
            scope_snapshot: None,
            applied_targets: BenchInstrumentTargets::None,
            applied_preset: None,
        };
    }

    let BenchPreflightOutcome {
        mut wavegen_before,
        mut scope_before,
        wavegen_error: wavegen_preflight_err,
        scope_error: scope_preflight_err,
    } = preflight_bench_setup(usb, wavegen, scope, allow_discovery, targets);

    if wavegen_preflight_err.is_some() || scope_preflight_err.is_some() {
        let wavegen_setup = if !targets.includes_wavegen() {
            InstrumentSetupState::Idle
        } else if let Some(err) = wavegen_preflight_err {
            err
        } else {
            let reason = scope_preflight_err
                .as_ref()
                .map(setup_gate_token)
                .unwrap_or_else(|| "unavailable".to_owned());
            InstrumentSetupState::Failed {
                message: format!(
                    "aborted without activating waveform generator: oscilloscope {reason}"
                ),
            }
        };
        let scope_setup = if !targets.includes_scope() {
            InstrumentSetupState::Idle
        } else if let Some(err) = scope_preflight_err {
            err
        } else {
            InstrumentSetupState::Failed {
                message: "aborted without configuring oscilloscope: waveform generator unavailable"
                    .to_owned(),
            }
        };
        return AtomicSetupResult {
            wavegen_setup,
            scope_setup,
            wavegen_snapshot: wavegen_before,
            scope_snapshot: scope_before,
            applied_targets: BenchInstrumentTargets::None,
            applied_preset: None,
        };
    }

    let mut scope_setup = InstrumentSetupState::Idle;
    let mut scope_snapshot = scope_before.clone();
    if targets.includes_scope() {
        let before = scope_before.take().expect("scope preflight verified");
        let link = scope.link.as_deref_mut().expect("scope link verified");
        let outcome = apply_scope_preset_with_before(link, &preset.scope, before);
        scope.drop_link_after_failed_setup(&outcome.setup, &outcome.snapshot);
        scope_setup = outcome.setup;
        if let Some(snapshot) = outcome.snapshot {
            scope_snapshot = Some(snapshot);
        }
        if !matches!(scope_setup, InstrumentSetupState::Staged { .. }) {
            let wavegen_setup = if targets.includes_wavegen() {
                InstrumentSetupState::Failed {
                    message: format!(
                        "aborted without activating waveform generator: oscilloscope {}",
                        setup_gate_token(&scope_setup)
                    ),
                }
            } else {
                InstrumentSetupState::Idle
            };
            return AtomicSetupResult {
                wavegen_setup,
                scope_setup,
                wavegen_snapshot: wavegen_before,
                scope_snapshot,
                applied_targets: BenchInstrumentTargets::None,
                applied_preset: None,
            };
        }
    }

    let mut wavegen_setup = InstrumentSetupState::Idle;
    let mut wavegen_snapshot = wavegen_before.clone();
    if targets.includes_wavegen() {
        let before = wavegen_before.take().expect("wavegen preflight verified");
        let link = wavegen.link.as_deref_mut().expect("wavegen link verified");
        let outcome = apply_wavegen_preset_with_before(link, &preset.wavegen, wavegen_mode, before);
        wavegen.drop_link_after_failed_setup(&outcome.setup, &outcome.snapshot);
        wavegen_setup = outcome.setup;
        if let Some(snapshot) = outcome.snapshot {
            wavegen_snapshot = Some(snapshot);
        }
    }

    let wavegen_ok = !targets.includes_wavegen()
        || matches!(
            (&wavegen_mode, &wavegen_setup),
            (
                WavegenOutputMode::StagedOff,
                InstrumentSetupState::Staged { .. }
            ) | (
                WavegenOutputMode::ArmedOn { .. },
                InstrumentSetupState::Armed { .. }
            )
        );
    let scope_ok =
        !targets.includes_scope() || matches!(scope_setup, InstrumentSetupState::Staged { .. });
    let (applied_targets, applied_preset) = if wavegen_ok && scope_ok {
        (targets, Some(preset))
    } else {
        (BenchInstrumentTargets::None, None)
    };
    AtomicSetupResult {
        wavegen_setup,
        scope_setup,
        wavegen_snapshot,
        scope_snapshot,
        applied_targets,
        applied_preset,
    }
}

struct WorkerInstrument {
    link: Option<Box<dyn InstrumentLink>>,
    device_key: Option<DiscoveredDeviceKey>,
    captured_waveform_intensity: Option<u64>,
    captured_labels_on: Option<bool>,
    captured_ch4_display_on: Option<bool>,
    captured_wavegen_display_on: Option<bool>,
}

impl WorkerInstrument {
    fn present(&self) -> bool {
        self.link.is_some()
    }

    fn drop_link_after_failed_outcome(
        &mut self,
        display: &InstrumentDisplayState,
        snapshot: &Option<InstrumentSnapshot>,
    ) -> bool {
        if matches!(display, InstrumentDisplayState::Failed { .. }) && snapshot.is_none() {
            self.link = None;
            self.device_key = None;
            true
        } else {
            false
        }
    }

    fn drop_link_after_failed_setup(
        &mut self,
        setup: &InstrumentSetupState,
        snapshot: &Option<InstrumentSnapshot>,
    ) -> bool {
        if matches!(setup, InstrumentSetupState::Failed { .. }) && snapshot.is_none() {
            self.link = None;
            self.device_key = None;
            true
        } else {
            false
        }
    }
}

fn invalidate_setup_for_dropped_link(
    kind: InstrumentKind,
    dropped: bool,
    setup: &mut InstrumentSetupState,
) {
    if dropped {
        *setup = InstrumentSetupState::Failed {
            message: format!("{} connection was lost", kind.name()),
        };
    }
}

fn publish(
    shared: &Arc<Mutex<BenchInstrumentsUpdate>>,
    updates: &SyncSender<BenchInstrumentsUpdate>,
    mut update: BenchInstrumentsUpdate,
) {
    update.updated_unix_ms = now_unix_ms();
    {
        let mut current = shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *current = update.clone();
    }
    let _ = updates.try_send(update);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DisplayCommandKind {
    Off,
    On,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct DisplayQueueState {
    next_generation: u64,
    last_queued: Option<(DisplayCommandKind, u64)>,
    completed_generation: u64,
}

struct WorkerContext {
    usb: Box<dyn BenchUsbBackend>,
    wavegen: WorkerInstrument,
    scope: WorkerInstrument,
    allow_discovery: bool,
    commands: Receiver<BenchInstrumentCommand>,
    updates: SyncSender<BenchInstrumentsUpdate>,
    shared: Arc<Mutex<BenchInstrumentsUpdate>>,
    stop: Arc<AtomicBool>,
    display_queue: Arc<Mutex<DisplayQueueState>>,
    cancelled_arm_generation: Arc<AtomicU64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DisplayOperation {
    Off,
    On,
    Query,
}

struct DisplayOperationContext<'a> {
    usb: &'a mut dyn BenchUsbBackend,
    wavegen: &'a mut WorkerInstrument,
    scope: &'a mut WorkerInstrument,
    allow_discovery: bool,
    wavegen_display: &'a mut InstrumentDisplayState,
    scope_display: &'a mut InstrumentDisplayState,
    wavegen_setup: &'a mut InstrumentSetupState,
    scope_setup: &'a mut InstrumentSetupState,
    wavegen_snapshot: &'a mut Option<InstrumentSnapshot>,
    scope_snapshot: &'a mut Option<InstrumentSnapshot>,
}

impl DisplayOperationContext<'_> {
    fn run(self, operation: DisplayOperation) {
        let DisplayOperationContext {
            usb,
            wavegen,
            scope,
            allow_discovery,
            wavegen_display,
            scope_display,
            wavegen_setup,
            scope_setup,
            wavegen_snapshot,
            scope_snapshot,
        } = self;
        for attempt in 0..2 {
            let discovery = ensure_both_links(usb, wavegen, scope, allow_discovery);
            let will_retry = attempt == 0 && allow_discovery;
            let mut dropped_wavegen = false;
            let mut dropped_scope = false;
            match wavegen.link.as_deref_mut() {
                Some(link) => {
                    let outcome = match operation {
                        DisplayOperation::Off => apply_wavegen_displays(
                            link,
                            false,
                            &mut wavegen.captured_wavegen_display_on,
                        ),
                        DisplayOperation::On => apply_wavegen_displays(
                            link,
                            true,
                            &mut wavegen.captured_wavegen_display_on,
                        ),
                        DisplayOperation::Query => query_instrument(
                            link,
                            InstrumentKind::WaveformGenerator,
                            wavegen_display,
                        ),
                    };
                    let dropped =
                        wavegen.drop_link_after_failed_outcome(&outcome.display, &outcome.snapshot);
                    if dropped {
                        invalidate_setup_for_dropped_link(
                            InstrumentKind::WaveformGenerator,
                            true,
                            wavegen_setup,
                        );
                        *wavegen_display = if will_retry {
                            InstrumentDisplayState::Unknown
                        } else {
                            InstrumentDisplayState::Unreachable
                        };
                        dropped_wavegen = true;
                    } else {
                        *wavegen_display = outcome.display;
                    }
                    *wavegen_snapshot = outcome.snapshot;
                }
                None => {
                    *wavegen_display = discovery.wavegen;
                    *wavegen_snapshot = None;
                }
            }
            match scope.link.as_deref_mut() {
                Some(link) => {
                    let outcome = match operation {
                        DisplayOperation::Off => apply_scope_displays(
                            link,
                            false,
                            &mut scope.captured_waveform_intensity,
                            &mut scope.captured_labels_on,
                            &mut scope.captured_ch4_display_on,
                        ),
                        DisplayOperation::On => apply_scope_displays(
                            link,
                            true,
                            &mut scope.captured_waveform_intensity,
                            &mut scope.captured_labels_on,
                            &mut scope.captured_ch4_display_on,
                        ),
                        DisplayOperation::Query => {
                            query_instrument(link, InstrumentKind::Oscilloscope, scope_display)
                        }
                    };
                    let dropped =
                        scope.drop_link_after_failed_outcome(&outcome.display, &outcome.snapshot);
                    if dropped {
                        invalidate_setup_for_dropped_link(
                            InstrumentKind::Oscilloscope,
                            true,
                            scope_setup,
                        );
                        *scope_display = if will_retry {
                            InstrumentDisplayState::Unknown
                        } else {
                            InstrumentDisplayState::Unreachable
                        };
                        dropped_scope = true;
                    } else {
                        *scope_display = outcome.display;
                    }
                    *scope_snapshot = outcome.snapshot;
                }
                None => {
                    *scope_display = discovery.scope;
                    *scope_snapshot = None;
                }
            }
            if attempt == 0 && allow_discovery && (dropped_wavegen || dropped_scope) {
                continue;
            }
            break;
        }
    }
}

fn run_worker(context: WorkerContext) {
    let WorkerContext {
        mut usb,
        mut wavegen,
        mut scope,
        allow_discovery,
        commands,
        updates,
        shared,
        stop,
        display_queue,
        cancelled_arm_generation,
    } = context;
    let mut wavegen_display = if wavegen.present() {
        InstrumentDisplayState::Unknown
    } else {
        InstrumentDisplayState::Unreachable
    };
    let mut scope_display = if scope.present() {
        InstrumentDisplayState::Unknown
    } else {
        InstrumentDisplayState::Unreachable
    };
    let mut display_generation = 0_u64;
    let mut wavegen_setup = InstrumentSetupState::Idle;
    let mut scope_setup = InstrumentSetupState::Idle;
    let mut setup_generation = 0_u64;
    let mut applied_targets = BenchInstrumentTargets::None;
    let mut applied_preset: Option<BenchPreset> = None;
    let mut wavegen_snapshot: Option<InstrumentSnapshot> = None;
    let mut scope_snapshot: Option<InstrumentSnapshot> = None;
    publish(
        &shared,
        &updates,
        BenchInstrumentsUpdate {
            wavegen_display: wavegen_display.clone(),
            scope_display: scope_display.clone(),
            display_generation,
            wavegen_setup: wavegen_setup.clone(),
            scope_setup: scope_setup.clone(),
            setup_generation,
            applied_targets,
            applied_preset,
            wavegen_snapshot: wavegen_snapshot.clone(),
            scope_snapshot: scope_snapshot.clone(),
            updated_unix_ms: 0,
            captured: CapturedDisplaySettings {
                wavegen_display_on: wavegen.captured_wavegen_display_on,
                scope_waveform_intensity: scope.captured_waveform_intensity,
                scope_labels_on: scope.captured_labels_on,
                scope_ch4_display_on: scope.captured_ch4_display_on,
            },
        },
    );
    while !stop.load(Ordering::SeqCst) {
        let command = match commands.recv() {
            Ok(command) => command,
            Err(_) => break,
        };
        if stop.load(Ordering::SeqCst) {
            break;
        }
        match command {
            BenchInstrumentCommand::SetDisplaysOff { generation } => {
                DisplayOperationContext {
                    usb: usb.as_mut(),
                    wavegen: &mut wavegen,
                    scope: &mut scope,
                    allow_discovery,
                    wavegen_display: &mut wavegen_display,
                    scope_display: &mut scope_display,
                    wavegen_setup: &mut wavegen_setup,
                    scope_setup: &mut scope_setup,
                    wavegen_snapshot: &mut wavegen_snapshot,
                    scope_snapshot: &mut scope_snapshot,
                }
                .run(DisplayOperation::Off);
                display_generation = display_generation.max(generation);
                let mut queue = display_queue
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                queue.completed_generation = queue.completed_generation.max(generation);
            }
            BenchInstrumentCommand::SetDisplaysOn { generation } => {
                DisplayOperationContext {
                    usb: usb.as_mut(),
                    wavegen: &mut wavegen,
                    scope: &mut scope,
                    allow_discovery,
                    wavegen_display: &mut wavegen_display,
                    scope_display: &mut scope_display,
                    wavegen_setup: &mut wavegen_setup,
                    scope_setup: &mut scope_setup,
                    wavegen_snapshot: &mut wavegen_snapshot,
                    scope_snapshot: &mut scope_snapshot,
                }
                .run(DisplayOperation::On);
                display_generation = display_generation.max(generation);
                let mut queue = display_queue
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                queue.completed_generation = queue.completed_generation.max(generation);
            }
            BenchInstrumentCommand::QueryState => {
                DisplayOperationContext {
                    usb: usb.as_mut(),
                    wavegen: &mut wavegen,
                    scope: &mut scope,
                    allow_discovery,
                    wavegen_display: &mut wavegen_display,
                    scope_display: &mut scope_display,
                    wavegen_setup: &mut wavegen_setup,
                    scope_setup: &mut scope_setup,
                    wavegen_snapshot: &mut wavegen_snapshot,
                    scope_snapshot: &mut scope_snapshot,
                }
                .run(DisplayOperation::Query);
            }
            BenchInstrumentCommand::SeedCaptures(seeded) => {
                if wavegen.captured_wavegen_display_on.is_none() {
                    wavegen.captured_wavegen_display_on = seeded.wavegen_display_on;
                }
                if scope.captured_waveform_intensity.is_none() {
                    scope.captured_waveform_intensity = seeded.scope_waveform_intensity;
                }
                if scope.captured_labels_on.is_none() {
                    scope.captured_labels_on = seeded.scope_labels_on;
                }
                if scope.captured_ch4_display_on.is_none() {
                    scope.captured_ch4_display_on = seeded.scope_ch4_display_on;
                }
            }
            BenchInstrumentCommand::StageSetup {
                generation,
                targets,
                preset,
            } => {
                let outcome = execute_atomic_bench_setup(
                    usb.as_mut(),
                    &mut wavegen,
                    &mut scope,
                    allow_discovery,
                    targets,
                    preset,
                    WavegenOutputMode::StagedOff,
                );
                if targets.includes_wavegen() {
                    wavegen_display = reconcile_display_after_setup(
                        InstrumentKind::WaveformGenerator,
                        &wavegen_display,
                        &outcome.wavegen_setup,
                        &outcome.wavegen_snapshot,
                    );
                }
                if targets.includes_scope() {
                    scope_display = reconcile_display_after_setup(
                        InstrumentKind::Oscilloscope,
                        &scope_display,
                        &outcome.scope_setup,
                        &outcome.scope_snapshot,
                    );
                }
                wavegen_setup = outcome.wavegen_setup;
                scope_setup = outcome.scope_setup;
                if targets.includes_wavegen() {
                    wavegen_snapshot = outcome.wavegen_snapshot;
                }
                if targets.includes_scope() {
                    scope_snapshot = outcome.scope_snapshot;
                }
                setup_generation = generation;
                applied_targets = outcome.applied_targets;
                applied_preset = outcome.applied_preset;
            }
            BenchInstrumentCommand::ArmForRecording {
                generation,
                targets,
                preset,
            } => {
                if generation <= cancelled_arm_generation.load(Ordering::SeqCst) {
                    if targets.includes_wavegen() {
                        wavegen_setup = InstrumentSetupState::Failed {
                            message: "bench arming cancelled before hardware write".to_owned(),
                        };
                        wavegen_snapshot = None;
                    }
                    if targets.includes_scope() {
                        scope_setup = InstrumentSetupState::Failed {
                            message: "bench arming cancelled before hardware write".to_owned(),
                        };
                        scope_snapshot = None;
                    }
                    setup_generation = generation;
                    applied_targets = BenchInstrumentTargets::None;
                    applied_preset = None;
                } else {
                    let outcome = execute_atomic_bench_setup(
                        usb.as_mut(),
                        &mut wavegen,
                        &mut scope,
                        allow_discovery,
                        targets,
                        preset,
                        WavegenOutputMode::ArmedOn {
                            sync: preset.wavegen.sync,
                        },
                    );
                    if targets.includes_wavegen() {
                        wavegen_display = reconcile_display_after_setup(
                            InstrumentKind::WaveformGenerator,
                            &wavegen_display,
                            &outcome.wavegen_setup,
                            &outcome.wavegen_snapshot,
                        );
                    }
                    if targets.includes_scope() {
                        scope_display = reconcile_display_after_setup(
                            InstrumentKind::Oscilloscope,
                            &scope_display,
                            &outcome.scope_setup,
                            &outcome.scope_snapshot,
                        );
                    }
                    wavegen_setup = outcome.wavegen_setup;
                    scope_setup = outcome.scope_setup;
                    if targets.includes_wavegen() {
                        wavegen_snapshot = outcome.wavegen_snapshot;
                    }
                    if targets.includes_scope() {
                        scope_snapshot = outcome.scope_snapshot;
                    }
                    setup_generation = generation;
                    applied_targets = outcome.applied_targets;
                    applied_preset = outcome.applied_preset;
                }
            }
        }
        publish(
            &shared,
            &updates,
            BenchInstrumentsUpdate {
                wavegen_display: wavegen_display.clone(),
                scope_display: scope_display.clone(),
                display_generation,
                wavegen_setup: wavegen_setup.clone(),
                scope_setup: scope_setup.clone(),
                setup_generation,
                applied_targets,
                applied_preset,
                wavegen_snapshot: wavegen_snapshot.clone(),
                scope_snapshot: scope_snapshot.clone(),
                updated_unix_ms: 0,
                captured: CapturedDisplaySettings {
                    wavegen_display_on: wavegen.captured_wavegen_display_on,
                    scope_waveform_intensity: scope.captured_waveform_intensity,
                    scope_labels_on: scope.captured_labels_on,
                    scope_ch4_display_on: scope.captured_ch4_display_on,
                },
            },
        );
    }
}

pub struct BenchInstruments {
    state: Arc<Mutex<BenchInstrumentsUpdate>>,
    stop: Arc<AtomicBool>,
    commands: Option<SyncSender<BenchInstrumentCommand>>,
    worker: Option<JoinHandle<()>>,
    display_queue: Arc<Mutex<DisplayQueueState>>,
    next_setup_generation: AtomicU64,
    cancelled_arm_generation: Arc<AtomicU64>,
}

fn display_after_send_failure(
    current: InstrumentDisplayState,
    message: &str,
) -> InstrumentDisplayState {
    match current {
        InstrumentDisplayState::Unknown => InstrumentDisplayState::Failed {
            message: message.to_owned(),
        },
        InstrumentDisplayState::Unreachable => InstrumentDisplayState::Unreachable,
        InstrumentDisplayState::Failed { message: existing } => {
            InstrumentDisplayState::Failed { message: existing }
        }
        InstrumentDisplayState::DarkConfirmed => InstrumentDisplayState::DarkConfirmed,
        InstrumentDisplayState::BlankedConfirmed => InstrumentDisplayState::BlankedConfirmed,
    }
}

impl BenchInstruments {
    pub fn start() -> (Self, Receiver<BenchInstrumentsUpdate>) {
        Self::new_with_links(None, None, true)
    }

    pub fn start_with_links(
        wavegen: Option<Box<dyn InstrumentLink>>,
        scope: Option<Box<dyn InstrumentLink>>,
    ) -> (Self, Receiver<BenchInstrumentsUpdate>) {
        Self::new_with_links(wavegen, scope, false)
    }

    #[cfg(test)]
    fn start_with_links_and_backend(
        wavegen_link: Option<Box<dyn InstrumentLink>>,
        scope_link: Option<Box<dyn InstrumentLink>>,
        backend: Box<dyn BenchUsbBackend>,
    ) -> (Self, Receiver<BenchInstrumentsUpdate>) {
        Self::new_with_discovered_links(
            wavegen_link.map(|link| DiscoveredLink {
                link,
                device_key: None,
            }),
            scope_link.map(|link| DiscoveredLink {
                link,
                device_key: None,
            }),
            true,
            true,
            backend,
        )
    }

    fn new_with_links(
        wavegen_link: Option<Box<dyn InstrumentLink>>,
        scope_link: Option<Box<dyn InstrumentLink>>,
        allow_discovery: bool,
    ) -> (Self, Receiver<BenchInstrumentsUpdate>) {
        Self::new_with_discovered_links(
            wavegen_link.map(|link| DiscoveredLink {
                link,
                device_key: None,
            }),
            scope_link.map(|link| DiscoveredLink {
                link,
                device_key: None,
            }),
            allow_discovery,
            true,
            Box::new(RusbBenchUsbBackend::new()),
        )
    }

    fn new_with_discovered_links(
        wavegen_link: Option<DiscoveredLink>,
        scope_link: Option<DiscoveredLink>,
        allow_discovery: bool,
        spawn_worker: bool,
        usb: Box<dyn BenchUsbBackend>,
    ) -> (Self, Receiver<BenchInstrumentsUpdate>) {
        let wavegen_present = wavegen_link.is_some();
        let scope_present = scope_link.is_some();
        let initial = BenchInstrumentsUpdate {
            wavegen_display: if wavegen_present {
                InstrumentDisplayState::Unknown
            } else {
                InstrumentDisplayState::Unreachable
            },
            scope_display: if scope_present {
                InstrumentDisplayState::Unknown
            } else {
                InstrumentDisplayState::Unreachable
            },
            display_generation: 0,
            wavegen_setup: InstrumentSetupState::Idle,
            scope_setup: InstrumentSetupState::Idle,
            setup_generation: 0,
            applied_targets: BenchInstrumentTargets::None,
            applied_preset: None,
            wavegen_snapshot: None,
            scope_snapshot: None,
            updated_unix_ms: now_unix_ms(),
            captured: CapturedDisplaySettings::default(),
        };
        let state = Arc::new(Mutex::new(initial));
        let stop = Arc::new(AtomicBool::new(false));
        let display_queue = Arc::new(Mutex::new(DisplayQueueState::default()));
        let cancelled_arm_generation = Arc::new(AtomicU64::new(0));
        let (command_sender, command_receiver) = sync_channel(COMMAND_CHANNEL_CAPACITY);
        let (update_sender, update_receiver) = sync_channel(UPDATE_CHANNEL_CAPACITY);
        let worker_state = Arc::clone(&state);
        let worker_stop = Arc::clone(&stop);
        let worker_display_queue = Arc::clone(&display_queue);
        let worker_cancelled_arm = Arc::clone(&cancelled_arm_generation);
        let wavegen_device_key = wavegen_link
            .as_ref()
            .and_then(|discovered| discovered.device_key);
        let wavegen_link = wavegen_link.map(|discovered| discovered.link);
        let scope_device_key = scope_link
            .as_ref()
            .and_then(|discovered| discovered.device_key);
        let scope_link = scope_link.map(|discovered| discovered.link);
        let wavegen_worker = WorkerInstrument {
            link: wavegen_link,
            device_key: wavegen_device_key,
            captured_waveform_intensity: None,
            captured_labels_on: None,
            captured_ch4_display_on: None,
            captured_wavegen_display_on: None,
        };
        let scope_worker = WorkerInstrument {
            link: scope_link,
            device_key: scope_device_key,
            captured_waveform_intensity: None,
            captured_labels_on: None,
            captured_ch4_display_on: None,
            captured_wavegen_display_on: None,
        };
        let worker = if spawn_worker {
            thread::Builder::new()
                .name("native-instruments".into())
                .spawn(move || {
                    run_worker(WorkerContext {
                        usb,
                        wavegen: wavegen_worker,
                        scope: scope_worker,
                        allow_discovery,
                        commands: command_receiver,
                        updates: update_sender,
                        shared: worker_state,
                        stop: worker_stop,
                        display_queue: worker_display_queue,
                        cancelled_arm_generation: worker_cancelled_arm,
                    })
                })
                .ok()
        } else {
            None
        };
        if worker.is_none() {
            let message = "bench instruments worker is not running".to_owned();
            {
                let mut current = state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if wavegen_present {
                    current.wavegen_display = InstrumentDisplayState::Failed {
                        message: message.clone(),
                    };
                }
                if scope_present {
                    current.scope_display = InstrumentDisplayState::Failed {
                        message: message.clone(),
                    };
                }
                current.updated_unix_ms = now_unix_ms();
            }
        }
        (
            Self {
                state,
                stop,
                commands: Some(command_sender),
                worker,
                display_queue,
                next_setup_generation: AtomicU64::new(1),
                cancelled_arm_generation,
            },
            update_receiver,
        )
    }

    pub fn state(&self) -> BenchInstrumentsUpdate {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn record_send_failure(&self, message: &str) {
        let mut current = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        current.wavegen_display =
            display_after_send_failure(current.wavegen_display.clone(), message);
        current.scope_display = display_after_send_failure(current.scope_display.clone(), message);
        current.updated_unix_ms = now_unix_ms();
    }

    fn send(&self, command: BenchInstrumentCommand) -> Result<(), InstrumentError> {
        let worker_not_running = self.worker.is_none()
            || self
                .worker
                .as_ref()
                .is_some_and(|worker| worker.is_finished());
        if worker_not_running {
            let message = "bench instruments worker is not running".to_owned();
            self.record_send_failure(&message);
            return Err(InstrumentError::WorkerUnavailable { message });
        }
        let Some(sender) = self.commands.as_ref() else {
            let message = "bench instruments worker is stopped".to_owned();
            self.record_send_failure(&message);
            return Err(InstrumentError::WorkerUnavailable { message });
        };
        match sender.try_send(command) {
            Ok(()) => Ok(()),
            Err(error) => {
                let message = format!("bench instruments command queue unavailable: {error}");
                let display_command = matches!(
                    command,
                    BenchInstrumentCommand::SetDisplaysOff { .. }
                        | BenchInstrumentCommand::SetDisplaysOn { .. }
                );
                if display_command {
                    self.record_send_failure(&message);
                }
                Err(InstrumentError::WorkerUnavailable { message })
            }
        }
    }

    fn enqueue_display_command(&self, kind: DisplayCommandKind) -> Result<u64, InstrumentError> {
        let worker_not_running = self.worker.is_none()
            || self
                .worker
                .as_ref()
                .is_some_and(|worker| worker.is_finished());
        if worker_not_running {
            let message = "bench instruments worker is not running".to_owned();
            self.record_send_failure(&message);
            return Err(InstrumentError::WorkerUnavailable { message });
        }
        let (generation, previous) = {
            let mut queue = self
                .display_queue
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some((queued_kind, queued_generation)) = queue.last_queued
                && queued_kind == kind
                && queue.completed_generation < queued_generation
            {
                return Ok(queued_generation);
            }
            let previous = queue.last_queued;
            queue.next_generation = queue.next_generation.saturating_add(1);
            let generation = queue.next_generation;
            queue.last_queued = Some((kind, generation));
            (generation, previous)
        };
        let command = match kind {
            DisplayCommandKind::Off => BenchInstrumentCommand::SetDisplaysOff { generation },
            DisplayCommandKind::On => BenchInstrumentCommand::SetDisplaysOn { generation },
        };
        match self.send(command) {
            Ok(()) => Ok(generation),
            Err(error) => {
                let mut queue = self
                    .display_queue
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if queue.last_queued == Some((kind, generation)) {
                    queue.last_queued = previous;
                }
                Err(error)
            }
        }
    }

    pub fn set_displays_off(&self) -> Result<u64, InstrumentError> {
        self.enqueue_display_command(DisplayCommandKind::Off)
    }

    pub fn set_displays_on(&self) -> Result<u64, InstrumentError> {
        self.enqueue_display_command(DisplayCommandKind::On)
    }

    pub fn cancel_arm_through(&self, generation: u64) {
        self.cancelled_arm_generation
            .fetch_max(generation, Ordering::SeqCst);
    }

    pub fn cancel_all_pending_arms(&self) {
        let latest_issued = self
            .next_setup_generation
            .load(Ordering::SeqCst)
            .saturating_sub(1);
        if latest_issued > 0 {
            self.cancel_arm_through(latest_issued);
        }
    }

    pub fn query_state(&self) -> Result<(), InstrumentError> {
        self.send(BenchInstrumentCommand::QueryState)
    }

    pub fn seed_captures(&self, captured: CapturedDisplaySettings) -> Result<(), InstrumentError> {
        self.send(BenchInstrumentCommand::SeedCaptures(captured))
    }

    pub fn stage_setup(
        &self,
        targets: BenchInstrumentTargets,
        preset: BenchPreset,
    ) -> Result<u64, InstrumentError> {
        if targets.includes_wavegen() {
            preset
                .wavegen
                .validate()
                .map_err(|source| InstrumentError::InvalidResponse {
                    context: "invalid waveform generator preset".to_owned(),
                    source,
                })?;
        }
        if targets.includes_scope() {
            preset
                .scope
                .validate()
                .map_err(|source| InstrumentError::InvalidResponse {
                    context: "invalid oscilloscope preset".to_owned(),
                    source,
                })?;
        }
        let generation = self.next_setup_generation.fetch_add(1, Ordering::SeqCst);
        self.send(BenchInstrumentCommand::StageSetup {
            generation,
            targets,
            preset,
        })?;
        Ok(generation)
    }

    pub fn arm_for_recording(
        &self,
        targets: BenchInstrumentTargets,
        preset: BenchPreset,
    ) -> Result<u64, InstrumentError> {
        if targets.includes_wavegen() {
            preset
                .wavegen
                .validate()
                .map_err(|source| InstrumentError::InvalidResponse {
                    context: "invalid waveform generator preset".to_owned(),
                    source,
                })?;
        }
        if targets.includes_scope() {
            preset
                .scope
                .validate()
                .map_err(|source| InstrumentError::InvalidResponse {
                    context: "invalid oscilloscope preset".to_owned(),
                    source,
                })?;
        }
        let generation = self.next_setup_generation.fetch_add(1, Ordering::SeqCst);
        self.send(BenchInstrumentCommand::ArmForRecording {
            generation,
            targets,
            preset,
        })?;
        Ok(generation)
    }

    pub fn shutdown(&mut self) {
        drop(self.commands.take());
        self.stop.store(true, Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for BenchInstruments {
    fn drop(&mut self) {
        drop(self.commands.take());
        self.stop.store(true, Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    struct FakeLink {
        responses: BTreeMap<String, VecDeque<String>>,
        written: Vec<String>,
    }

    impl FakeLink {
        fn new(entries: Vec<(&str, Vec<&str>)>) -> Self {
            let mut responses: BTreeMap<String, VecDeque<String>> = BTreeMap::new();
            for (query, values) in entries {
                responses.insert(
                    query.to_string(),
                    values.iter().map(|value| value.to_string()).collect(),
                );
            }
            Self {
                responses,
                written: Vec::new(),
            }
        }
    }

    impl InstrumentLink for FakeLink {
        fn query(&mut self, command: &str) -> Result<String, InstrumentError> {
            let queue = self
                .responses
                .get_mut(command)
                .ok_or_else(|| InstrumentError::BulkIn {
                    context: "fake instrument link query failed".to_owned(),
                    source: format!("no scripted response for {command}"),
                })?;
            queue.pop_front().ok_or_else(|| InstrumentError::BulkIn {
                context: "fake instrument link query failed".to_owned(),
                source: format!("scripted responses exhausted for {command}"),
            })
        }

        fn write(&mut self, command: &str) -> Result<(), InstrumentError> {
            self.written.push(command.to_string());
            Ok(())
        }
    }

    fn wavegen_link(display_after: &str, output_after: &str) -> FakeLink {
        FakeLink::new(vec![
            ("*IDN?", vec!["Keysight Technologies,33521A,MY50002254,1.0"]),
            ("FUNCtion?", vec!["SINusoid", "SINusoid"]),
            ("FREQuency?", vec!["0.5", "0.5"]),
            ("VOLTage?", vec!["0.36", "0.36"]),
            ("VOLTage:OFFSet?", vec!["0.18", "0.18"]),
            ("PHASe?", vec!["0", "0"]),
            ("OUTPut?", vec!["0", output_after]),
            ("OUTPut:SYNC?", vec!["1", "1"]),
            ("DISPlay?", vec!["1", display_after]),
            ("SYSTem:ERRor?", vec!["+0,No error", "+0,No error"]),
        ])
    }

    fn scope_link(
        ch4_after: &str,
        scale_after: &str,
        intensity_after: &str,
        labels_after: &str,
    ) -> FakeLink {
        FakeLink::new(vec![
            (
                "*IDN?",
                vec!["Keysight Technologies,DSO-X 2024A,MY51290250,1.0"],
            ),
            (":CHANnel4:DISPlay?", vec!["1", ch4_after]),
            (":CHANnel4:SCALe?", vec!["0.2", scale_after]),
            (":CHANnel4:COUPling?", vec!["DC", "DC"]),
            (":TIMebase:SCALe?", vec!["0.5", "0.5"]),
            (":DISPlay:INTensity:WAVeform?", vec!["75", intensity_after]),
            (":DISPlay:LABel?", vec!["1", labels_after]),
        ])
    }

    fn assert_float(value: Option<&InstrumentValue>, expected: f64) {
        match value {
            Some(InstrumentValue::F64(actual)) => {
                assert!((actual - expected).abs() < 1e-12, "{actual} != {expected}")
            }
            other => panic!("expected float {expected}, got {other:?}"),
        }
    }

    #[test]
    fn blanket_snapshot_parses_all_wavegen_attributes() {
        let mut link = FakeLink::new(vec![
            ("FUNCtion?", vec!["SINusoid"]),
            ("FREQuency?", vec!["0.5"]),
            ("VOLTage?", vec!["0.36"]),
            ("VOLTage:OFFSet?", vec!["0.18"]),
            ("PHASe?", vec!["0"]),
            ("OUTPut?", vec!["0"]),
            ("OUTPut:SYNC?", vec!["1"]),
            ("DISPlay?", vec!["1"]),
            ("SYSTem:ERRor?", vec!["+0,No error"]),
        ]);
        let snapshot = blanket_snapshot(&mut link, InstrumentKind::WaveformGenerator)
            .expect("wavegen blanket snapshot");
        assert_eq!(snapshot.len(), WAVEFORM_GENERATOR_REGISTRY.len());
        assert_eq!(
            snapshot.get(&AttributeId::WaveformGenerator(WavegenAttribute::Function)),
            Some(&InstrumentValue::Text("SINusoid".to_string()))
        );
        assert_float(
            snapshot.get(&AttributeId::WaveformGenerator(
                WavegenAttribute::FrequencyHz,
            )),
            0.5,
        );
        assert_float(
            snapshot.get(&AttributeId::WaveformGenerator(
                WavegenAttribute::VoltageVpp,
            )),
            0.36,
        );
        assert_float(
            snapshot.get(&AttributeId::WaveformGenerator(WavegenAttribute::OffsetV)),
            0.18,
        );
        assert_eq!(
            snapshot.get(&AttributeId::WaveformGenerator(WavegenAttribute::OutputOn)),
            Some(&InstrumentValue::Bool(false))
        );
        assert_eq!(
            snapshot.get(&AttributeId::WaveformGenerator(WavegenAttribute::SyncOn)),
            Some(&InstrumentValue::Bool(true))
        );
        assert_eq!(
            snapshot.get(&AttributeId::WaveformGenerator(WavegenAttribute::DisplayOn)),
            Some(&InstrumentValue::Bool(true))
        );
        assert_eq!(
            snapshot.get(&AttributeId::WaveformGenerator(
                WavegenAttribute::ErrorQueue
            )),
            Some(&InstrumentValue::Text("+0,No error".to_string()))
        );
    }

    #[test]
    fn blanket_snapshot_parses_all_scope_attributes() {
        let mut link = scope_link("1", "0.2", "75", "1");
        let snapshot = blanket_snapshot(&mut link, InstrumentKind::Oscilloscope)
            .expect("scope blanket snapshot");
        assert_eq!(snapshot.len(), OSCILLOSCOPE_REGISTRY.len());
        assert_eq!(
            snapshot.get(&AttributeId::Oscilloscope(ScopeAttribute::Ch4DisplayOn)),
            Some(&InstrumentValue::Bool(true))
        );
        assert_float(
            snapshot.get(&AttributeId::Oscilloscope(ScopeAttribute::Ch4ScaleVPerDiv)),
            0.2,
        );
        assert_eq!(
            snapshot.get(&AttributeId::Oscilloscope(ScopeAttribute::Ch4Coupling)),
            Some(&InstrumentValue::Text("DC".to_string()))
        );
        assert_float(
            snapshot.get(&AttributeId::Oscilloscope(ScopeAttribute::TimebaseSPerDiv)),
            0.5,
        );
        assert_eq!(
            snapshot.get(&AttributeId::Oscilloscope(
                ScopeAttribute::WaveformIntensity
            )),
            Some(&InstrumentValue::U64(75))
        );
        assert_eq!(
            snapshot.get(&AttributeId::Oscilloscope(ScopeAttribute::LabelsOn)),
            Some(&InstrumentValue::Bool(true))
        );
    }

    #[test]
    fn verify_unchanged_except_allows_only_listed_changes() {
        let display = AttributeId::WaveformGenerator(WavegenAttribute::DisplayOn);
        let output = AttributeId::WaveformGenerator(WavegenAttribute::OutputOn);
        let before = InstrumentSnapshot::from([
            (display, InstrumentValue::Bool(true)),
            (output, InstrumentValue::Bool(false)),
        ]);
        let after_display_only = InstrumentSnapshot::from([
            (display, InstrumentValue::Bool(false)),
            (output, InstrumentValue::Bool(false)),
        ]);
        assert!(
            verify_unchanged_except(&before, &after_display_only, &BTreeSet::from([display]))
                .is_ok()
        );
        let after_output_changed = InstrumentSnapshot::from([
            (display, InstrumentValue::Bool(false)),
            (output, InstrumentValue::Bool(true)),
        ]);
        assert_eq!(
            verify_unchanged_except(&before, &after_output_changed, &BTreeSet::from([display])),
            Err(vec![output])
        );
    }

    #[test]
    fn wavegen_darkening_confirms_when_only_display_changes() {
        let mut link = wavegen_link("0", "0");
        let mut captured_display = None;
        let outcome = apply_wavegen_displays(&mut link, false, &mut captured_display);
        assert_eq!(captured_display, Some(true));
        assert_eq!(outcome.display, InstrumentDisplayState::DarkConfirmed);
        let snapshot = outcome.snapshot.expect("after snapshot");
        assert_eq!(
            snapshot.get(&AttributeId::WaveformGenerator(WavegenAttribute::DisplayOn)),
            Some(&InstrumentValue::Bool(false))
        );
        assert_eq!(link.written, vec!["DISPlay OFF".to_string()]);
    }

    #[test]
    fn wavegen_darkening_fails_when_output_changes() {
        let mut link = wavegen_link("0", "1");
        let mut captured_display = None;
        let outcome = apply_wavegen_displays(&mut link, false, &mut captured_display);
        match outcome.display {
            InstrumentDisplayState::Failed { message } => {
                assert!(message.contains("OutputOn"), "{message}");
                assert!(message.contains("blanket verification failed"), "{message}");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        assert_eq!(link.written, vec!["DISPlay OFF".to_string()]);
    }

    #[test]
    fn scope_blanking_confirms_when_channels_and_display_attributes_change() {
        let mut link = scope_link("0", "0.2", "0", "0");
        let mut intensity = None;
        let mut labels = None;
        let mut ch4_display = None;
        let outcome = apply_scope_displays(
            &mut link,
            false,
            &mut intensity,
            &mut labels,
            &mut ch4_display,
        );
        assert_eq!(outcome.display, InstrumentDisplayState::BlankedConfirmed);
        assert_eq!(intensity, Some(75));
        assert_eq!(labels, Some(true));
        assert_eq!(ch4_display, Some(true));
        let snapshot = outcome.snapshot.expect("after snapshot");
        assert_eq!(
            snapshot.get(&AttributeId::Oscilloscope(ScopeAttribute::Ch4DisplayOn)),
            Some(&InstrumentValue::Bool(false))
        );
        assert_eq!(
            snapshot.get(&AttributeId::Oscilloscope(
                ScopeAttribute::WaveformIntensity
            )),
            Some(&InstrumentValue::U64(0))
        );
        assert_eq!(
            snapshot.get(&AttributeId::Oscilloscope(ScopeAttribute::LabelsOn)),
            Some(&InstrumentValue::Bool(false))
        );
        assert_eq!(
            link.written,
            vec![
                ":DISPlay:INTensity:WAVeform 0".to_string(),
                ":DISPlay:LABel OFF".to_string(),
                ":CHANnel4:DISPlay OFF".to_string(),
            ]
        );
    }

    #[test]
    fn scope_blanking_fails_when_scale_changes() {
        let mut link = scope_link("0", "0.5", "0", "0");
        let mut intensity = None;
        let mut labels = None;
        let mut ch4_display = None;
        let outcome = apply_scope_displays(
            &mut link,
            false,
            &mut intensity,
            &mut labels,
            &mut ch4_display,
        );
        match outcome.display {
            InstrumentDisplayState::Failed { message } => {
                assert!(message.contains("Ch4ScaleVPerDiv"), "{message}");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[test]
    fn identity_model_and_serial_mismatches_fail_without_confirming() {
        let mut wrong_model = FakeLink::new(vec![
            ("*IDN?", vec!["Keysight Technologies,33522A,MY50002254,1.0"]),
            ("DISPlay?", vec!["1"]),
        ]);
        let mut captured_display = None;
        let outcome = apply_wavegen_displays(&mut wrong_model, false, &mut captured_display);
        assert!(matches!(
            outcome.display,
            InstrumentDisplayState::Failed { .. }
        ));

        let mut wrong_serial = scope_link("0", "0.2", "0", "0");
        wrong_serial.responses.insert(
            "*IDN?".to_string(),
            ["Keysight Technologies,DSO-X 2024A,MY99999999,1.0".to_string()]
                .into_iter()
                .collect(),
        );
        let mut intensity = None;
        let mut labels = None;
        let mut ch4_display = None;
        let outcome = apply_scope_displays(
            &mut wrong_serial,
            false,
            &mut intensity,
            &mut labels,
            &mut ch4_display,
        );
        assert!(matches!(
            outcome.display,
            InstrumentDisplayState::Failed { .. }
        ));
        assert!(wrong_serial.written.is_empty());

        let missing_serial = verify_identity_response(
            InstrumentKind::WaveformGenerator,
            "Keysight Technologies,33521A,,1.0",
        )
        .expect_err("empty serial must be rejected");
        assert!(
            missing_serial.contains("expected serial"),
            "{missing_serial}"
        );
    }

    #[test]
    fn set_commands_use_registry_templates() {
        assert_eq!(
            build_set_command_for(
                AttributeId::WaveformGenerator(WavegenAttribute::DisplayOn),
                &InstrumentValue::Bool(false),
            )
            .expect("wavegen display command"),
            "DISPlay OFF"
        );
        assert_eq!(
            build_set_command_for(
                AttributeId::WaveformGenerator(WavegenAttribute::DisplayOn),
                &InstrumentValue::Bool(true),
            )
            .expect("wavegen display command"),
            "DISPlay ON"
        );
        assert_eq!(
            build_set_command_for(
                AttributeId::Oscilloscope(ScopeAttribute::Ch4DisplayOn),
                &InstrumentValue::Bool(false),
            )
            .expect("scope display command"),
            ":CHANnel4:DISPlay OFF"
        );
        assert_eq!(
            build_set_command_for(
                AttributeId::Oscilloscope(ScopeAttribute::WaveformIntensity),
                &InstrumentValue::U64(0),
            )
            .expect("scope intensity command"),
            ":DISPlay:INTensity:WAVeform 0"
        );
        assert_eq!(
            build_set_command_for(
                AttributeId::Oscilloscope(ScopeAttribute::LabelsOn),
                &InstrumentValue::Bool(false),
            )
            .expect("scope labels command"),
            ":DISPlay:LABel OFF"
        );
        assert!(
            build_set_command_for(
                AttributeId::WaveformGenerator(WavegenAttribute::ErrorQueue),
                &InstrumentValue::Text("+0,No error".to_string()),
            )
            .is_err()
        );
    }

    #[test]
    fn worker_restore_returns_scope_display_attributes_to_captured_values() {
        let scope = FakeLink::new(vec![
            (
                "*IDN?",
                vec![
                    "Keysight Technologies,DSO-X 2024A,MY51290250,1.0",
                    "Keysight Technologies,DSO-X 2024A,MY51290250,1.0",
                ],
            ),
            (":CHANnel4:DISPlay?", vec!["1", "0", "0", "1"]),
            (":CHANnel4:SCALe?", vec!["0.2", "0.2", "0.2", "0.2"]),
            (":CHANnel4:COUPling?", vec!["DC", "DC", "DC", "DC"]),
            (":TIMebase:SCALe?", vec!["0.5", "0.5", "0.5", "0.5"]),
            (":DISPlay:INTensity:WAVeform?", vec!["75", "0", "0", "75"]),
            (":DISPlay:LABel?", vec!["1", "0", "0", "1"]),
        ]);
        let (mut instruments, updates) =
            BenchInstruments::start_with_links(None, Some(Box::new(scope)));
        let initial = updates.recv().expect("initial update");
        assert_eq!(initial.wavegen_display, InstrumentDisplayState::Unreachable);
        assert_eq!(initial.scope_display, InstrumentDisplayState::Unknown);

        instruments.set_displays_off().expect("queue displays off");
        let blanked = updates.recv().expect("blanked update");
        assert_eq!(
            blanked.scope_display,
            InstrumentDisplayState::BlankedConfirmed
        );
        assert_eq!(blanked.wavegen_display, InstrumentDisplayState::Unreachable);
        let blanked_snapshot = blanked.scope_snapshot.expect("blanked snapshot");
        assert_eq!(
            blanked_snapshot.get(&AttributeId::Oscilloscope(
                ScopeAttribute::WaveformIntensity
            )),
            Some(&InstrumentValue::U64(0))
        );

        instruments.set_displays_on().expect("queue displays on");
        let restored = updates.recv().expect("restored update");
        assert_eq!(restored.scope_display, InstrumentDisplayState::Unknown);
        let restored_snapshot = restored.scope_snapshot.expect("restored snapshot");
        assert_eq!(
            restored_snapshot.get(&AttributeId::Oscilloscope(ScopeAttribute::Ch4DisplayOn)),
            Some(&InstrumentValue::Bool(true))
        );
        assert_eq!(
            restored_snapshot.get(&AttributeId::Oscilloscope(
                ScopeAttribute::WaveformIntensity
            )),
            Some(&InstrumentValue::U64(75))
        );
        assert_eq!(
            restored_snapshot.get(&AttributeId::Oscilloscope(ScopeAttribute::LabelsOn)),
            Some(&InstrumentValue::Bool(true))
        );
        instruments.shutdown();
    }

    #[test]
    fn seeded_captures_restore_scope_after_crash_recovery() {
        let scope = FakeLink::new(vec![
            (
                "*IDN?",
                vec!["Keysight Technologies,DSO-X 2024A,MY51290250,1.0"],
            ),
            (":CHANnel4:DISPlay?", vec!["0", "1"]),
            (":CHANnel4:SCALe?", vec!["0.2", "0.2"]),
            (":CHANnel4:COUPling?", vec!["DC", "DC"]),
            (":TIMebase:SCALe?", vec!["0.5", "0.5"]),
            (":DISPlay:INTensity:WAVeform?", vec!["0", "75"]),
            (":DISPlay:LABel?", vec!["0", "1"]),
        ]);
        let (mut instruments, updates) =
            BenchInstruments::start_with_links(None, Some(Box::new(scope)));
        let _initial = updates.recv().expect("initial update");
        instruments
            .seed_captures(CapturedDisplaySettings {
                scope_waveform_intensity: Some(75),
                scope_labels_on: Some(true),
                scope_ch4_display_on: Some(true),
                ..CapturedDisplaySettings::default()
            })
            .expect("queue seed captures");
        let seeded = updates.recv().expect("seeded update");
        assert_eq!(seeded.captured.scope_waveform_intensity, Some(75));
        instruments.set_displays_on().expect("queue displays on");
        let restored = updates.recv().expect("restored update");
        let snapshot = restored.scope_snapshot.expect("restored snapshot");
        assert_eq!(
            snapshot.get(&AttributeId::Oscilloscope(
                ScopeAttribute::WaveformIntensity
            )),
            Some(&InstrumentValue::U64(75))
        );
        assert_eq!(
            snapshot.get(&AttributeId::Oscilloscope(ScopeAttribute::Ch4DisplayOn)),
            Some(&InstrumentValue::Bool(true))
        );
        assert_eq!(restored.captured, CapturedDisplaySettings::default());
        instruments.shutdown();
    }

    #[test]
    fn worker_reports_unreachable_for_absent_instruments() {
        let (mut instruments, updates) = BenchInstruments::start_with_links(None, None);
        let initial = updates.recv().expect("initial update");
        assert_eq!(initial.wavegen_display, InstrumentDisplayState::Unreachable);
        assert_eq!(initial.scope_display, InstrumentDisplayState::Unreachable);
        instruments.set_displays_off().expect("queue displays off");
        let update = updates.recv().expect("unreachable update");
        assert_eq!(update.wavegen_display, InstrumentDisplayState::Unreachable);
        assert_eq!(update.scope_display, InstrumentDisplayState::Unreachable);
        instruments.shutdown();
    }

    struct BlockingFirstQueryLink {
        inner: FakeLink,
        release: Receiver<()>,
        blocked: bool,
    }

    impl InstrumentLink for BlockingFirstQueryLink {
        fn query(&mut self, command: &str) -> Result<String, InstrumentError> {
            if !self.blocked {
                self.blocked = true;
                let received = self.release.recv();
                assert!(received.is_ok());
            }
            self.inner.query(command)
        }

        fn write(&mut self, command: &str) -> Result<(), InstrumentError> {
            self.inner.write(command)
        }
    }

    #[test]
    fn worker_spawn_failure_publishes_failed_instead_of_unknown() {
        let (mut instruments, _updates) = BenchInstruments::new_with_discovered_links(
            Some(DiscoveredLink {
                link: Box::new(wavegen_link("0", "0")),
                device_key: None,
            }),
            Some(DiscoveredLink {
                link: Box::new(scope_link("0", "0.2", "0", "0")),
                device_key: None,
            }),
            false,
            false,
            Box::new(RusbBenchUsbBackend::new()),
        );
        let state = instruments.state();
        match state.wavegen_display {
            InstrumentDisplayState::Failed { message } => {
                assert!(message.contains("not running"), "{message}");
            }
            other => panic!("expected wavegen Failed, got {other:?}"),
        }
        match state.scope_display {
            InstrumentDisplayState::Failed { message } => {
                assert!(message.contains("not running"), "{message}");
            }
            other => panic!("expected scope Failed, got {other:?}"),
        }
        assert!(instruments.set_displays_off().is_err());
        let after_send = instruments.state();
        assert!(matches!(
            after_send.wavegen_display,
            InstrumentDisplayState::Failed { .. }
        ));
        assert!(matches!(
            after_send.scope_display,
            InstrumentDisplayState::Failed { .. }
        ));
        instruments.shutdown();

        let (mut absent, _absent_updates) = BenchInstruments::new_with_discovered_links(
            None,
            None,
            false,
            false,
            Box::new(RusbBenchUsbBackend::new()),
        );
        let absent_state = absent.state();
        assert_eq!(
            absent_state.wavegen_display,
            InstrumentDisplayState::Unreachable
        );
        assert_eq!(
            absent_state.scope_display,
            InstrumentDisplayState::Unreachable
        );
        assert!(absent.set_displays_off().is_err());
        assert_eq!(
            absent.state().wavegen_display,
            InstrumentDisplayState::Unreachable
        );
        absent.shutdown();
    }

    #[test]
    fn send_failure_after_worker_exit_publishes_failed_instead_of_unknown() {
        let (mut instruments, updates) = BenchInstruments::start_with_links(
            Some(Box::new(wavegen_link("0", "0"))),
            Some(Box::new(scope_link("0", "0.2", "0", "0"))),
        );
        let initial = updates.recv().expect("initial update");
        assert_eq!(initial.wavegen_display, InstrumentDisplayState::Unknown);
        assert_eq!(initial.scope_display, InstrumentDisplayState::Unknown);
        instruments.shutdown();
        assert!(instruments.set_displays_off().is_err());
        let state = instruments.state();
        match state.wavegen_display {
            InstrumentDisplayState::Failed { message } => {
                assert!(message.contains("not running"), "{message}");
            }
            other => panic!("expected wavegen Failed, got {other:?}"),
        }
        match state.scope_display {
            InstrumentDisplayState::Failed { message } => {
                assert!(message.contains("not running"), "{message}");
            }
            other => panic!("expected scope Failed, got {other:?}"),
        }
    }

    #[test]
    fn duplicate_displays_off_while_in_flight_is_suppressed_until_completion() {
        let (release_sender, release_receiver) = sync_channel(1);
        let inner = FakeLink::new(vec![
            (
                "*IDN?",
                vec![
                    "Keysight Technologies,33521A,MY50002254,1.0",
                    "Keysight Technologies,33521A,MY50002254,1.0",
                ],
            ),
            (
                "FUNCtion?",
                vec!["SINusoid", "SINusoid", "SINusoid", "SINusoid"],
            ),
            ("FREQuency?", vec!["0.5", "0.5", "0.5", "0.5"]),
            ("VOLTage?", vec!["0.36", "0.36", "0.36", "0.36"]),
            ("VOLTage:OFFSet?", vec!["0.18", "0.18", "0.18", "0.18"]),
            ("PHASe?", vec!["0", "0", "0", "0"]),
            ("OUTPut?", vec!["0", "0", "0", "0"]),
            ("OUTPut:SYNC?", vec!["1", "1", "1", "1"]),
            ("DISPlay?", vec!["1", "0", "0", "1"]),
            (
                "SYSTem:ERRor?",
                vec!["+0,No error", "+0,No error", "+0,No error", "+0,No error"],
            ),
        ]);
        let link = BlockingFirstQueryLink {
            inner,
            release: release_receiver,
            blocked: false,
        };
        let (mut instruments, updates) =
            BenchInstruments::start_with_links(Some(Box::new(link)), None);
        let initial = updates.recv().expect("initial update");
        assert_eq!(initial.wavegen_display, InstrumentDisplayState::Unknown);
        assert_eq!(initial.scope_display, InstrumentDisplayState::Unreachable);
        instruments.set_displays_off().expect("queue displays off");
        instruments
            .set_displays_off()
            .expect("duplicate displays off while in flight");
        release_sender.send(()).expect("release blocked query");
        let dark = updates.recv().expect("dark update");
        assert_eq!(dark.wavegen_display, InstrumentDisplayState::DarkConfirmed);
        assert_eq!(dark.scope_display, InstrumentDisplayState::Unreachable);
        instruments.set_displays_on().expect("queue displays on");
        let restored = updates.recv().expect("restored update");
        assert_eq!(restored.wavegen_display, InstrumentDisplayState::Unknown);
        instruments.shutdown();
    }

    #[test]
    fn recording_gate_opens_only_on_verified_dark_and_blanked_states() {
        let update = |wavegen_display, scope_display| BenchInstrumentsUpdate {
            wavegen_display,
            scope_display,
            updated_unix_ms: 1_000_000,
            ..BenchInstrumentsUpdate::default()
        };
        assert!(
            recording_display_gate(
                false,
                &update(
                    InstrumentDisplayState::Unreachable,
                    InstrumentDisplayState::Unreachable,
                ),
            )
            .is_ok()
        );
        assert!(
            recording_display_gate(
                true,
                &update(
                    InstrumentDisplayState::DarkConfirmed,
                    InstrumentDisplayState::BlankedConfirmed,
                ),
            )
            .is_ok()
        );
        let blocked = recording_display_gate(
            true,
            &update(
                InstrumentDisplayState::DarkConfirmed,
                InstrumentDisplayState::Unknown,
            ),
        )
        .expect_err("scope not blanked must block recording");
        assert_eq!(
            blocked,
            "Recording is blocked because the bench displays are not verified. Waveform generator: dark confirmed. Oscilloscope: unknown."
        );
        let unreachable = recording_display_gate(
            true,
            &update(
                InstrumentDisplayState::Unreachable,
                InstrumentDisplayState::Unknown,
            ),
        )
        .expect_err("absent instruments must be reported clearly");
        assert!(
            unreachable.contains("Waveform generator: not found on USB"),
            "{unreachable}"
        );
        let failed = recording_display_gate(
            true,
            &update(
                InstrumentDisplayState::Failed {
                    message: "output changed".to_owned(),
                },
                InstrumentDisplayState::BlankedConfirmed,
            ),
        )
        .expect_err("wavegen failure must block recording");
        assert!(failed.contains("failed: output changed"), "{failed}");
    }

    #[test]
    fn scope_restore_without_capture_writes_nothing() {
        let mut link = scope_link("1", "0.2", "75", "1");
        let mut intensity = None;
        let mut labels = None;
        let mut ch4_display = None;
        let outcome = apply_scope_displays(
            &mut link,
            true,
            &mut intensity,
            &mut labels,
            &mut ch4_display,
        );
        assert_eq!(outcome.display, InstrumentDisplayState::Unknown);
        assert!(link.written.is_empty(), "{:?}", link.written);
    }

    #[test]
    fn scope_restore_returns_ch4_to_previously_off_state() {
        let mut off_link = FakeLink::new(vec![
            (
                "*IDN?",
                vec!["Keysight Technologies,DSO-X 2024A,MY51290250,1.0"],
            ),
            (":CHANnel4:DISPlay?", vec!["0", "0"]),
            (":CHANnel4:SCALe?", vec!["0.2", "0.2"]),
            (":CHANnel4:COUPling?", vec!["DC", "DC"]),
            (":TIMebase:SCALe?", vec!["0.5", "0.5"]),
            (":DISPlay:INTensity:WAVeform?", vec!["75", "0"]),
            (":DISPlay:LABel?", vec!["1", "0"]),
        ]);
        let mut intensity = None;
        let mut labels = None;
        let mut ch4_display = None;
        let off = apply_scope_displays(
            &mut off_link,
            false,
            &mut intensity,
            &mut labels,
            &mut ch4_display,
        );
        assert_eq!(off.display, InstrumentDisplayState::BlankedConfirmed);
        assert_eq!(ch4_display, Some(false));

        let mut on_link = FakeLink::new(vec![
            (
                "*IDN?",
                vec!["Keysight Technologies,DSO-X 2024A,MY51290250,1.0"],
            ),
            (":CHANnel4:DISPlay?", vec!["0", "0"]),
            (":CHANnel4:SCALe?", vec!["0.2", "0.2"]),
            (":CHANnel4:COUPling?", vec!["DC", "DC"]),
            (":TIMebase:SCALe?", vec!["0.5", "0.5"]),
            (":DISPlay:INTensity:WAVeform?", vec!["0", "75"]),
            (":DISPlay:LABel?", vec!["0", "1"]),
        ]);
        let on = apply_scope_displays(
            &mut on_link,
            true,
            &mut intensity,
            &mut labels,
            &mut ch4_display,
        );
        assert_eq!(on.display, InstrumentDisplayState::Unknown);
        assert_eq!(
            on_link.written,
            vec![
                ":DISPlay:INTensity:WAVeform 75".to_string(),
                ":DISPlay:LABel ON".to_string(),
                ":CHANnel4:DISPlay OFF".to_string(),
            ]
        );
        assert_eq!(intensity, None);
        assert_eq!(labels, None);
        assert_eq!(ch4_display, None);
    }

    #[test]
    fn scope_repeated_off_keeps_first_captured_originals() {
        let mut link = FakeLink::new(vec![
            (
                "*IDN?",
                vec!["Keysight Technologies,DSO-X 2024A,MY51290250,1.0"],
            ),
            (":CHANnel4:DISPlay?", vec!["0", "0"]),
            (":CHANnel4:SCALe?", vec!["0.2", "0.2"]),
            (":CHANnel4:COUPling?", vec!["DC", "DC"]),
            (":TIMebase:SCALe?", vec!["0.5", "0.5"]),
            (":DISPlay:INTensity:WAVeform?", vec!["0", "0"]),
            (":DISPlay:LABel?", vec!["0", "0"]),
        ]);
        let mut intensity = Some(75);
        let mut labels = Some(true);
        let mut ch4_display = Some(true);
        let outcome = apply_scope_displays(
            &mut link,
            false,
            &mut intensity,
            &mut labels,
            &mut ch4_display,
        );
        assert_eq!(outcome.display, InstrumentDisplayState::BlankedConfirmed);
        assert_eq!(intensity, Some(75));
        assert_eq!(labels, Some(true));
        assert_eq!(ch4_display, Some(true));
    }

    struct FakeBulkTransport {
        written: Arc<Mutex<Vec<Vec<u8>>>>,
        read_chunks: VecDeque<Vec<u8>>,
    }

    impl BulkTransport for FakeBulkTransport {
        fn write_bulk(&mut self, _endpoint: u8, data: &[u8]) -> Result<usize, InstrumentError> {
            self.written
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(data.to_vec());
            Ok(data.len())
        }

        fn read_bulk(
            &mut self,
            _endpoint: u8,
            buffer: &mut [u8],
        ) -> Result<usize, InstrumentError> {
            let chunk = self
                .read_chunks
                .pop_front()
                .ok_or_else(|| InstrumentError::BulkIn {
                    context: "fake bulk transport read failed".to_owned(),
                    source: "fake bulk transport has no scripted read chunk".to_owned(),
                })?;
            if chunk.len() > buffer.len() {
                return Err(InstrumentError::BulkIn {
                    context: "fake bulk transport read failed".to_owned(),
                    source: format!(
                        "fake bulk read chunk {} exceeds buffer {}",
                        chunk.len(),
                        buffer.len()
                    ),
                });
            }
            buffer[..chunk.len()].copy_from_slice(&chunk);
            Ok(chunk.len())
        }
    }

    fn fake_usbtmc_link(read_chunks: Vec<Vec<u8>>) -> (UsbtmcLink, Arc<Mutex<Vec<Vec<u8>>>>) {
        let written = Arc::new(Mutex::new(Vec::new()));
        let link = UsbtmcLink {
            transport: Box::new(FakeBulkTransport {
                written: Arc::clone(&written),
                read_chunks: read_chunks.into(),
            }),
            bulk_in: 0x81,
            bulk_out: 0x02,
            b_tag: 0,
        };
        (link, written)
    }

    fn dev_dep_msg_in_segment(b_tag: u8, payload: &[u8], eom: bool) -> Vec<u8> {
        build_bulk_out_packet(
            USBTMC_MSG_IN,
            b_tag,
            payload.len() as u32,
            u8::from(eom),
            0,
            payload,
        )
    }

    fn captured_written(written: &Arc<Mutex<Vec<Vec<u8>>>>) -> Vec<Vec<u8>> {
        written
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    #[test]
    fn usbtmc_query_writes_lf_terminated_command_and_segment_request() {
        let (mut link, written) = fake_usbtmc_link(vec![dev_dep_msg_in_segment(
            2,
            b"Keysight Technologies,33521A,MY50002254,1.0\n",
            true,
        )]);
        let response = link.query("*IDN?").expect("identity response");
        assert_eq!(response, "Keysight Technologies,33521A,MY50002254,1.0");
        assert_eq!(
            captured_written(&written),
            vec![
                vec![
                    1, 1, 254, 0, 6, 0, 0, 0, 1, 0, 0, 0, b'*', b'I', b'D', b'N', b'?', b'\n', 0,
                    0,
                ],
                vec![2, 2, 253, 0, 0, 16, 0, 0, 2, b'\n', 0, 0],
            ]
        );
    }

    #[test]
    fn usbtmc_write_writes_lf_terminated_command_once() {
        let (mut link, written) = fake_usbtmc_link(vec![]);
        link.write("DISPlay OFF").expect("display command");
        assert_eq!(
            captured_written(&written),
            vec![vec![
                1, 1, 254, 0, 12, 0, 0, 0, 1, 0, 0, 0, b'D', b'I', b'S', b'P', b'l', b'a', b'y',
                b' ', b'O', b'F', b'F', b'\n',
            ]]
        );

        let (mut terminated_link, terminated_written) = fake_usbtmc_link(vec![]);
        terminated_link
            .write("DISPlay OFF\n")
            .expect("display command");
        assert_eq!(
            captured_written(&terminated_written),
            vec![vec![
                1, 1, 254, 0, 12, 0, 0, 0, 1, 0, 0, 0, b'D', b'I', b'S', b'P', b'l', b'a', b'y',
                b' ', b'O', b'F', b'F', b'\n',
            ]]
        );
    }

    #[test]
    fn usbtmc_read_reassembles_segments_with_per_request_headers() {
        let (mut link, written) = fake_usbtmc_link(vec![
            dev_dep_msg_in_segment(2, b"Keysight Technologies,335", false),
            dev_dep_msg_in_segment(3, b"21A,MY50002254,1.0\n", true),
        ]);
        let response = link.query("*IDN?").expect("identity response");
        assert_eq!(response, "Keysight Technologies,33521A,MY50002254,1.0");
        let written = captured_written(&written);
        assert_eq!(written.len(), 3);
        assert_eq!(written[1], vec![2, 2, 253, 0, 0, 16, 0, 0, 2, b'\n', 0, 0]);
        assert_eq!(written[2], vec![2, 3, 252, 0, 0, 16, 0, 0, 2, b'\n', 0, 0]);
    }

    #[test]
    fn usbtmc_read_reassembles_headerless_continuations_within_segment() {
        let payload = b"Keysight Technologies,33521A,MY50002254,1.0\n";
        let mut first = vec![USBTMC_MSG_IN, 2, 253, 0];
        first.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        first.extend_from_slice(&[1, 0, 0, 0]);
        first.extend_from_slice(&payload[..10]);
        let (mut link, _written) = fake_usbtmc_link(vec![first, payload[10..].to_vec()]);
        let response = link.query("*IDN?").expect("identity response");
        assert_eq!(response, "Keysight Technologies,33521A,MY50002254,1.0");
    }

    #[test]
    fn usbtmc_read_tolerates_btag_mismatch_when_framing_is_coherent() {
        let (mut link, _written) =
            fake_usbtmc_link(vec![dev_dep_msg_in_segment(200, b"1\n", true)]);
        let response = link.query("DISPlay?").expect("display response");
        assert_eq!(response, "1");
    }

    #[test]
    fn usbtmc_read_rejects_wrong_message_id() {
        let mut segment = dev_dep_msg_in_segment(2, b"1\n", true);
        segment[0] = 9;
        let (mut link, _written) = fake_usbtmc_link(vec![segment]);
        let error = link.query("DISPlay?").expect_err("wrong message id");
        assert_eq!(
            error,
            InstrumentError::MessageIdMismatch {
                got: 9,
                expected: 2
            }
        );
        assert!(error.to_string().contains("message id mismatch"), "{error}");
    }

    #[test]
    fn usbtmc_read_rejects_segment_exceeding_requested_size() {
        let segment = build_bulk_out_packet(USBTMC_MSG_IN, 2, 4097, 1, 0, b"x");
        let (mut link, _written) = fake_usbtmc_link(vec![segment]);
        let error = link.query("*IDN?").expect_err("oversized segment");
        assert_eq!(
            error,
            InstrumentError::SegmentExceedsRequest {
                declared: 4097,
                requested: 4096
            }
        );
        assert!(
            error.to_string().contains("exceeds requested size"),
            "{error}"
        );
    }

    #[test]
    fn usbtmc_read_rejects_zero_progress_segment_without_eom() {
        let (mut link, _written) = fake_usbtmc_link(vec![dev_dep_msg_in_segment(2, b"", false)]);
        let error = link.query("*IDN?").expect_err("zero progress segment");
        assert_eq!(error, InstrumentError::ZeroProgressNoEom);
        assert!(error.to_string().contains("no progress"), "{error}");
    }

    #[test]
    fn start_publishes_unreachable_without_waiting_for_discovery() {
        let (mut instruments, _updates) = BenchInstruments::start();
        let state = instruments.state();
        assert_eq!(state.wavegen_display, InstrumentDisplayState::Unreachable);
        assert_eq!(state.scope_display, InstrumentDisplayState::Unreachable);
        instruments.shutdown();
    }

    #[test]
    fn instrument_error_display_strings_are_exact() {
        assert_eq!(
            InstrumentError::EmptyCommand.to_string(),
            "empty SCPI command"
        );
        assert_eq!(
            InstrumentError::BulkOut {
                context: "USBTMC bulk-out transfer failed".to_owned(),
                source: "Entity not found".to_owned(),
            }
            .to_string(),
            "USBTMC bulk-out transfer failed: Entity not found"
        );
        assert_eq!(
            InstrumentError::BulkIn {
                context: "USBTMC bulk-in transfer failed".to_owned(),
                source: "No device".to_owned(),
            }
            .to_string(),
            "USBTMC bulk-in transfer failed: No device"
        );
        assert_eq!(
            InstrumentError::MessageIdMismatch {
                got: 9,
                expected: 2
            }
            .to_string(),
            "USBTMC bulk-in message id mismatch: got 9, expected 2"
        );
        assert_eq!(
            InstrumentError::HeaderTooShort { got: 5 }.to_string(),
            "USBTMC bulk-in transfer too short for header: 5 bytes"
        );
        assert_eq!(
            InstrumentError::ResponseTooLarge {
                declared: 20000,
                max: 16384
            }
            .to_string(),
            "USBTMC bulk-in response exceeds bound: 20000 > 16384"
        );
        assert_eq!(
            InstrumentError::SegmentExceedsRequest {
                declared: 4097,
                requested: 4096
            }
            .to_string(),
            "USBTMC bulk-in segment exceeds requested size: 4097 > 4096"
        );
        assert_eq!(
            InstrumentError::AccumulatedResponseTooLarge {
                declared: 16384,
                max: 16384
            }
            .to_string(),
            "USBTMC bulk-in response exceeds bound: 16384 >= 16384"
        );
        assert_eq!(
            InstrumentError::ZeroProgressOut.to_string(),
            "USBTMC bulk-out transfer wrote no bytes"
        );
        assert_eq!(
            InstrumentError::ZeroProgressIn.to_string(),
            "USBTMC bulk-in transfer returned no bytes"
        );
        assert_eq!(
            InstrumentError::ZeroProgressInSegment.to_string(),
            "USBTMC bulk-in transfer returned no bytes during segment"
        );
        assert_eq!(
            InstrumentError::ZeroProgressNoEom.to_string(),
            "USBTMC bulk-in segment made no progress without end-of-message"
        );
        assert_eq!(
            InstrumentError::InvalidResponse {
                context: "cannot parse function on waveform generator".to_owned(),
                source: "invalid numeric response".to_owned(),
            }
            .to_string(),
            "cannot parse function on waveform generator: invalid numeric response"
        );
        assert_eq!(
            InstrumentError::WorkerUnavailable {
                message: "bench instruments worker is not running".to_owned()
            }
            .to_string(),
            "bench instruments worker is not running"
        );
    }

    #[test]
    fn discovery_failure_display_strings_are_exact() {
        assert_eq!(
            DiscoveryFailure::EnumerateFailed {
                error: "boom".to_owned()
            }
            .to_string(),
            "USB device enumeration failed: boom"
        );
        assert_eq!(
            DiscoveryFailure::OpenFailed {
                bus: 1,
                address: 3,
                error: "boom".to_owned()
            }
            .to_string(),
            "Opening USB device on bus 1 address 3 failed: boom"
        );
        assert_eq!(
            DiscoveryFailure::NoUsbtmcEndpoints { bus: 1, address: 3 }.to_string(),
            "No USBTMC endpoints on bus 1 address 3"
        );
        assert_eq!(
            DiscoveryFailure::ClaimFailed {
                bus: 1,
                address: 3,
                interface: 0,
                error: "Entity not found".to_owned(),
            }
            .to_string(),
            "Claiming interface 0 on bus 1 address 3 failed: Entity not found"
        );
        assert_eq!(
            DiscoveryFailure::IdentifyQueryFailed {
                bus: 2,
                address: 5,
                error: "USBTMC bulk-in transfer failed: timeout".to_owned(),
            }
            .to_string(),
            "Identifying USBTMC device on bus 2 address 5 failed: USBTMC bulk-in transfer failed: timeout"
        );
        assert_eq!(
            DiscoveryFailure::IdentityMismatch {
                bus: 1,
                address: 3,
                expected: "33521A MY50002254".to_owned(),
                got: "other".to_owned(),
            }
            .to_string(),
            "Identity mismatch on bus 1 address 3: expected 33521A MY50002254, got other"
        );
        assert_eq!(
            InstrumentError::Discovery(DiscoveryFailure::NoUsbtmcEndpoints { bus: 1, address: 3 })
                .to_string(),
            "No USBTMC endpoints on bus 1 address 3"
        );
        assert_eq!(
            DiscoveryFailure::DescriptorFailed {
                bus: 1,
                address: 3,
                error: "boom".to_owned()
            }
            .to_string(),
            "Reading USB descriptor on bus 1 address 3 failed: boom"
        );
    }

    #[test]
    fn discovery_display_distinguishes_absent_from_present_but_failing() {
        assert_eq!(
            discovery_display_for_missing(InstrumentKind::WaveformGenerator, true, 0, None, &[]),
            InstrumentDisplayState::Unreachable
        );
        assert_eq!(
            discovery_display_for_missing(InstrumentKind::WaveformGenerator, false, 4, None, &[]),
            InstrumentDisplayState::Unreachable
        );
        let failures = vec![DiscoveryFailure::ClaimFailed {
            bus: 1,
            address: 3,
            interface: 0,
            error: "Entity not found".to_owned(),
        }];
        assert_eq!(
            discovery_display_for_missing(
                InstrumentKind::WaveformGenerator,
                true,
                1,
                None,
                &failures,
            ),
            InstrumentDisplayState::Failed {
                message: "Waveform generator discovery failed. Claiming interface 0 on bus 1 address 3 failed: Entity not found".to_owned(),
            }
        );
        let enumeration = DiscoveryFailure::EnumerateFailed {
            error: "boom".to_owned(),
        };
        assert_eq!(
            discovery_display_for_missing(
                InstrumentKind::Oscilloscope,
                true,
                0,
                Some(&enumeration),
                &[],
            ),
            InstrumentDisplayState::Failed {
                message: "Oscilloscope discovery failed. USB device enumeration failed: boom"
                    .to_owned(),
            }
        );
        assert_eq!(
            discovery_display_for_missing(InstrumentKind::Oscilloscope, true, 1, None, &[]),
            InstrumentDisplayState::Failed {
                message:
                    "Oscilloscope discovery failed. No matching Keysight instrument was enumerated."
                        .to_owned(),
            }
        );
    }

    #[test]
    fn discovery_attribution_keeps_keyed_wavegen_failure_off_scope() {
        let claim_failure = DiscoveryFailure::ClaimFailed {
            bus: 1,
            address: 3,
            interface: 0,
            error: "Entity not found".to_owned(),
        };
        let (wavegen_failures, scope_failures) = resolve_discovery_attribution(
            false,
            true,
            vec![claim_failure.clone()],
            Vec::new(),
            Vec::new(),
        );
        assert_eq!(wavegen_failures, vec![claim_failure]);
        assert!(scope_failures.is_empty());
        assert_eq!(
            discovery_display_for_missing(
                InstrumentKind::WaveformGenerator,
                true,
                1,
                None,
                &wavegen_failures,
            ),
            InstrumentDisplayState::Failed {
                message: "Waveform generator discovery failed. Claiming interface 0 on bus 1 address 3 failed: Entity not found".to_owned(),
            }
        );
        assert_eq!(
            discovery_display_for_missing(
                InstrumentKind::Oscilloscope,
                true,
                0,
                None,
                &scope_failures,
            ),
            InstrumentDisplayState::Unreachable
        );
    }

    #[test]
    fn discovery_attribution_surfaces_unattributed_failures_to_missing_instruments() {
        let claim_failure = DiscoveryFailure::ClaimFailed {
            bus: 1,
            address: 7,
            interface: 0,
            error: "Entity not found".to_owned(),
        };
        let (wavegen_failures, scope_failures) = resolve_discovery_attribution(
            false,
            true,
            Vec::new(),
            Vec::new(),
            vec![claim_failure.clone()],
        );
        assert!(wavegen_failures.is_empty());
        assert_eq!(scope_failures, vec![claim_failure.clone()]);
        let (wavegen_failures, scope_failures) = resolve_discovery_attribution(
            true,
            true,
            Vec::new(),
            Vec::new(),
            vec![claim_failure.clone()],
        );
        assert_eq!(wavegen_failures, vec![claim_failure.clone()]);
        assert_eq!(scope_failures, vec![claim_failure]);
        let mismatch = DiscoveryFailure::IdentityMismatch {
            bus: 1,
            address: 9,
            expected: "33521A MY50002254 or DSO-X 2024A MY51290250".to_owned(),
            got: "other".to_owned(),
        };
        let (wavegen_failures, scope_failures) = resolve_discovery_attribution(
            true,
            false,
            Vec::new(),
            Vec::new(),
            vec![mismatch.clone()],
        );
        assert!(scope_failures.is_empty());
        assert_eq!(wavegen_failures, vec![mismatch]);
    }

    #[derive(Clone)]
    enum FakeUsbOutcome {
        Link { idn: String },
        QueryFailed,
        OpenFailed(DiscoveryFailure),
    }

    struct FakeUsbLink {
        idn: String,
        query_fails: bool,
    }

    impl InstrumentLink for FakeUsbLink {
        fn query(&mut self, command: &str) -> Result<String, InstrumentError> {
            if self.query_fails {
                return Err(InstrumentError::BulkIn {
                    context: "fake USB identification query failed".to_owned(),
                    source: "injected query failure".to_owned(),
                });
            }
            if command == "*IDN?" {
                Ok(self.idn.clone())
            } else {
                Err(InstrumentError::BulkIn {
                    context: "fake USB link query failed".to_owned(),
                    source: format!("no scripted response for {command}"),
                })
            }
        }

        fn write(&mut self, _command: &str) -> Result<(), InstrumentError> {
            Ok(())
        }
    }

    struct FakeBenchUsb {
        enumerations: VecDeque<Vec<UsbDiscoveryEntry>>,
        outcomes: Vec<(DiscoveredDeviceKey, FakeUsbOutcome)>,
        opened: Vec<DiscoveredDeviceKey>,
    }

    impl FakeBenchUsb {
        fn new(
            enumerations: Vec<Vec<UsbDiscoveryEntry>>,
            outcomes: Vec<(DiscoveredDeviceKey, FakeUsbOutcome)>,
        ) -> Self {
            Self {
                enumerations: enumerations.into(),
                outcomes,
                opened: Vec::new(),
            }
        }
    }

    impl BenchUsbBackend for FakeBenchUsb {
        fn enumerate(&mut self) -> Result<Vec<UsbDiscoveryEntry>, DiscoveryFailure> {
            Ok(self.enumerations.pop_front().unwrap_or_default())
        }

        fn open_link(
            &mut self,
            device: &UsbDeviceDescriptor,
        ) -> Result<Box<dyn InstrumentLink>, DiscoveryFailure> {
            self.opened.push(device.key);
            let Some((_, outcome)) = self.outcomes.iter().find(|(key, _)| *key == device.key)
            else {
                return Err(DiscoveryFailure::OpenFailed {
                    bus: device.key.bus_number,
                    address: device.key.address,
                    error: "fake device has no scripted outcome".to_owned(),
                });
            };
            match outcome {
                FakeUsbOutcome::OpenFailed(failure) => Err(failure.clone()),
                FakeUsbOutcome::QueryFailed => Ok(Box::new(FakeUsbLink {
                    idn: String::new(),
                    query_fails: true,
                })),
                FakeUsbOutcome::Link { idn } => Ok(Box::new(FakeUsbLink {
                    idn: idn.clone(),
                    query_fails: false,
                })),
            }
        }
    }

    fn empty_worker_instrument() -> WorkerInstrument {
        WorkerInstrument {
            link: None,
            device_key: None,
            captured_waveform_intensity: None,
            captured_labels_on: None,
            captured_ch4_display_on: None,
            captured_wavegen_display_on: None,
        }
    }

    fn usb_key(bus: u8, address: u8) -> DiscoveredDeviceKey {
        DiscoveredDeviceKey {
            bus_number: bus,
            address,
        }
    }

    fn usb_device_entry(bus: u8, address: u8, vendor_id: u16) -> UsbDiscoveryEntry {
        UsbDiscoveryEntry::Device(UsbDeviceDescriptor {
            key: usb_key(bus, address),
            vendor_id,
        })
    }

    const FAKE_WAVEGEN_IDN: &str = "Keysight Technologies,33521A,MY50002254,1.0";
    const FAKE_SCOPE_IDN: &str = "Keysight Technologies,DSO-X 2024A,MY51290250,1.0";

    fn fake_link_identifies(link: &mut Option<Box<dyn InstrumentLink>>) -> bool {
        link.as_deref_mut()
            .and_then(|link| link.query("*IDN?").ok())
            .is_some()
    }

    #[test]
    fn discovery_is_topology_independent_for_direct_and_nested_hub_devices() {
        let direct_wavegen = usb_key(1, 4);
        let direct_scope = usb_key(1, 5);
        let mut direct_backend = FakeBenchUsb::new(
            vec![vec![
                usb_device_entry(1, 4, KEYSIGHT_USB_VID),
                usb_device_entry(1, 5, KEYSIGHT_USB_VID),
            ]],
            vec![
                (
                    direct_wavegen,
                    FakeUsbOutcome::Link {
                        idn: FAKE_WAVEGEN_IDN.to_owned(),
                    },
                ),
                (
                    direct_scope,
                    FakeUsbOutcome::Link {
                        idn: FAKE_SCOPE_IDN.to_owned(),
                    },
                ),
            ],
        );
        let mut direct_wavegen_worker = empty_worker_instrument();
        let mut direct_scope_worker = empty_worker_instrument();
        let direct_displays = discover_bench_links(
            &mut direct_backend,
            &mut direct_wavegen_worker,
            &mut direct_scope_worker,
            BenchInstrumentTargets::Both,
        );
        assert_eq!(direct_wavegen_worker.device_key, Some(direct_wavegen));
        assert_eq!(direct_scope_worker.device_key, Some(direct_scope));
        assert!(fake_link_identifies(&mut direct_wavegen_worker.link));
        assert!(fake_link_identifies(&mut direct_scope_worker.link));
        assert_eq!(direct_displays.wavegen, InstrumentDisplayState::Unknown);
        assert_eq!(direct_displays.scope, InstrumentDisplayState::Unknown);

        let nested_wavegen = usb_key(3, 11);
        let nested_scope = usb_key(3, 12);
        let mut nested_backend = FakeBenchUsb::new(
            vec![vec![
                usb_device_entry(3, 1, 0x2109),
                usb_device_entry(3, 2, 0x05e3),
                usb_device_entry(3, 3, 0x05e3),
                usb_device_entry(3, 12, KEYSIGHT_USB_VID),
                usb_device_entry(3, 11, KEYSIGHT_USB_VID),
            ]],
            vec![
                (
                    nested_wavegen,
                    FakeUsbOutcome::Link {
                        idn: FAKE_WAVEGEN_IDN.to_owned(),
                    },
                ),
                (
                    nested_scope,
                    FakeUsbOutcome::Link {
                        idn: FAKE_SCOPE_IDN.to_owned(),
                    },
                ),
            ],
        );
        let mut nested_wavegen_worker = empty_worker_instrument();
        let mut nested_scope_worker = empty_worker_instrument();
        let nested_displays = discover_bench_links(
            &mut nested_backend,
            &mut nested_wavegen_worker,
            &mut nested_scope_worker,
            BenchInstrumentTargets::Both,
        );
        assert_eq!(nested_wavegen_worker.device_key, Some(nested_wavegen));
        assert_eq!(nested_scope_worker.device_key, Some(nested_scope));
        assert!(fake_link_identifies(&mut nested_wavegen_worker.link));
        assert!(fake_link_identifies(&mut nested_scope_worker.link));
        assert_eq!(nested_displays.wavegen, InstrumentDisplayState::Unknown);
        assert_eq!(nested_displays.scope, InstrumentDisplayState::Unknown);
        assert_eq!(nested_backend.opened, vec![nested_scope, nested_wavegen]);
    }

    #[test]
    fn discovery_rediscovers_after_hub_reenumeration_changes_bus_address() {
        let old_wavegen = usb_key(2, 6);
        let old_scope = usb_key(2, 7);
        let new_wavegen = usb_key(4, 21);
        let new_scope = usb_key(4, 22);
        let mut backend = FakeBenchUsb::new(
            vec![
                vec![
                    usb_device_entry(2, 6, KEYSIGHT_USB_VID),
                    usb_device_entry(2, 7, KEYSIGHT_USB_VID),
                ],
                vec![
                    usb_device_entry(4, 22, KEYSIGHT_USB_VID),
                    usb_device_entry(4, 21, KEYSIGHT_USB_VID),
                ],
            ],
            vec![
                (
                    old_wavegen,
                    FakeUsbOutcome::Link {
                        idn: FAKE_WAVEGEN_IDN.to_owned(),
                    },
                ),
                (
                    old_scope,
                    FakeUsbOutcome::Link {
                        idn: FAKE_SCOPE_IDN.to_owned(),
                    },
                ),
                (
                    new_wavegen,
                    FakeUsbOutcome::Link {
                        idn: FAKE_WAVEGEN_IDN.to_owned(),
                    },
                ),
                (
                    new_scope,
                    FakeUsbOutcome::Link {
                        idn: FAKE_SCOPE_IDN.to_owned(),
                    },
                ),
            ],
        );
        let mut wavegen = empty_worker_instrument();
        let mut scope = empty_worker_instrument();
        let first = discover_bench_links(
            &mut backend,
            &mut wavegen,
            &mut scope,
            BenchInstrumentTargets::Both,
        );
        assert_eq!(first.wavegen, InstrumentDisplayState::Unknown);
        assert_eq!(wavegen.device_key, Some(old_wavegen));
        assert_eq!(scope.device_key, Some(old_scope));
        wavegen.drop_link_after_failed_setup(
            &InstrumentSetupState::Failed {
                message: "transfer failed after hub reset".to_owned(),
            },
            &None,
        );
        scope.drop_link_after_failed_setup(
            &InstrumentSetupState::Failed {
                message: "transfer failed after hub reset".to_owned(),
            },
            &None,
        );
        assert!(wavegen.link.is_none());
        assert!(wavegen.device_key.is_none());
        assert!(scope.link.is_none());
        assert!(scope.device_key.is_none());
        let second = discover_bench_links(
            &mut backend,
            &mut wavegen,
            &mut scope,
            BenchInstrumentTargets::Both,
        );
        assert_eq!(second.wavegen, InstrumentDisplayState::Unknown);
        assert_eq!(wavegen.device_key, Some(new_wavegen));
        assert_eq!(scope.device_key, Some(new_scope));
        assert!(fake_link_identifies(&mut wavegen.link));
        assert!(fake_link_identifies(&mut scope.link));
    }

    #[test]
    fn discovery_assigns_slots_by_identity_across_order_and_address() {
        let scope_key = usb_key(1, 2);
        let wavegen_key = usb_key(1, 9);
        let mut backend = FakeBenchUsb::new(
            vec![vec![
                usb_device_entry(1, 2, KEYSIGHT_USB_VID),
                usb_device_entry(1, 9, KEYSIGHT_USB_VID),
            ]],
            vec![
                (
                    scope_key,
                    FakeUsbOutcome::Link {
                        idn: FAKE_SCOPE_IDN.to_owned(),
                    },
                ),
                (
                    wavegen_key,
                    FakeUsbOutcome::Link {
                        idn: FAKE_WAVEGEN_IDN.to_owned(),
                    },
                ),
            ],
        );
        let mut wavegen = empty_worker_instrument();
        let mut scope = empty_worker_instrument();
        let displays = discover_bench_links(
            &mut backend,
            &mut wavegen,
            &mut scope,
            BenchInstrumentTargets::Both,
        );
        assert_eq!(displays.wavegen, InstrumentDisplayState::Unknown);
        assert_eq!(displays.scope, InstrumentDisplayState::Unknown);
        assert_eq!(wavegen.device_key, Some(wavegen_key));
        assert_eq!(scope.device_key, Some(scope_key));
        assert_eq!(
            wavegen.link.as_deref_mut().unwrap().query("*IDN?").unwrap(),
            FAKE_WAVEGEN_IDN
        );
        assert_eq!(
            scope.link.as_deref_mut().unwrap().query("*IDN?").unwrap(),
            FAKE_SCOPE_IDN
        );
    }

    #[test]
    fn discovery_ignores_hub_and_dock_devices_without_keysight_vid() {
        let wavegen_key = usb_key(1, 8);
        let scope_key = usb_key(1, 9);
        let mut backend = FakeBenchUsb::new(
            vec![vec![
                usb_device_entry(1, 1, 0x2109),
                usb_device_entry(1, 2, 0x05e3),
                usb_device_entry(1, 3, 0x05e3),
                usb_device_entry(1, 8, KEYSIGHT_USB_VID),
                usb_device_entry(1, 9, KEYSIGHT_USB_VID),
            ]],
            vec![
                (
                    wavegen_key,
                    FakeUsbOutcome::Link {
                        idn: FAKE_WAVEGEN_IDN.to_owned(),
                    },
                ),
                (
                    scope_key,
                    FakeUsbOutcome::Link {
                        idn: FAKE_SCOPE_IDN.to_owned(),
                    },
                ),
            ],
        );
        let mut wavegen = empty_worker_instrument();
        let mut scope = empty_worker_instrument();
        let displays = discover_bench_links(
            &mut backend,
            &mut wavegen,
            &mut scope,
            BenchInstrumentTargets::Both,
        );
        assert_eq!(displays.wavegen, InstrumentDisplayState::Unknown);
        assert_eq!(displays.scope, InstrumentDisplayState::Unknown);
        assert_eq!(backend.opened, vec![wavegen_key, scope_key]);
    }

    #[test]
    fn discovery_failure_on_one_hub_branch_does_not_hide_another_device() {
        let failed_wavegen = usb_key(1, 10);
        let scope_key = usb_key(1, 11);
        let open_failure = DiscoveryFailure::ClaimFailed {
            bus: 1,
            address: 10,
            interface: 0,
            error: "Resource busy".to_owned(),
        };
        let mut backend = FakeBenchUsb::new(
            vec![vec![
                usb_device_entry(1, 2, 0x05e3),
                usb_device_entry(1, 10, KEYSIGHT_USB_VID),
                usb_device_entry(1, 11, KEYSIGHT_USB_VID),
            ]],
            vec![
                (
                    failed_wavegen,
                    FakeUsbOutcome::OpenFailed(open_failure.clone()),
                ),
                (
                    scope_key,
                    FakeUsbOutcome::Link {
                        idn: FAKE_SCOPE_IDN.to_owned(),
                    },
                ),
            ],
        );
        let mut wavegen = empty_worker_instrument();
        let mut scope = empty_worker_instrument();
        let displays = discover_bench_links(
            &mut backend,
            &mut wavegen,
            &mut scope,
            BenchInstrumentTargets::Both,
        );
        assert!(wavegen.link.is_none());
        assert_eq!(scope.device_key, Some(scope_key));
        assert!(fake_link_identifies(&mut scope.link));
        assert_eq!(
            displays.wavegen,
            InstrumentDisplayState::Failed {
                message: format!("Waveform generator discovery failed. {open_failure}"),
            }
        );
        assert_eq!(displays.scope, InstrumentDisplayState::Unknown);
    }

    #[test]
    fn discovery_descriptor_query_and_identity_failures_remain_typed_and_bounded() {
        let scope_key = usb_key(1, 20);
        let failed_key = usb_key(1, 19);
        let long_error = "x".repeat(900);
        let mut descriptor_backend = FakeBenchUsb::new(
            vec![vec![
                UsbDiscoveryEntry::DescriptorFailed {
                    key: failed_key,
                    error: long_error,
                },
                usb_device_entry(1, 20, KEYSIGHT_USB_VID),
            ]],
            vec![(
                scope_key,
                FakeUsbOutcome::Link {
                    idn: FAKE_SCOPE_IDN.to_owned(),
                },
            )],
        );
        let mut wavegen = empty_worker_instrument();
        let mut scope = empty_worker_instrument();
        let displays = discover_bench_links(
            &mut descriptor_backend,
            &mut wavegen,
            &mut scope,
            BenchInstrumentTargets::Both,
        );
        match displays.wavegen {
            InstrumentDisplayState::Failed { message } => {
                assert!(
                    message
                        .starts_with("Waveform generator discovery failed. Reading USB descriptor")
                );
                assert_eq!(message.chars().count(), DISCOVERY_MESSAGE_MAX_CHARS);
            }
            other => panic!("expected bounded discovery failure, got {other:?}"),
        }
        assert_eq!(scope.device_key, Some(scope_key));
        assert_eq!(displays.scope, InstrumentDisplayState::Unknown);

        let mut query_backend = FakeBenchUsb::new(
            vec![vec![
                usb_device_entry(1, 30, KEYSIGHT_USB_VID),
                usb_device_entry(1, 31, KEYSIGHT_USB_VID),
            ]],
            vec![
                (usb_key(1, 30), FakeUsbOutcome::QueryFailed),
                (
                    usb_key(1, 31),
                    FakeUsbOutcome::Link {
                        idn: FAKE_SCOPE_IDN.to_owned(),
                    },
                ),
            ],
        );
        let mut wavegen = empty_worker_instrument();
        let mut scope = empty_worker_instrument();
        let query_displays = discover_bench_links(
            &mut query_backend,
            &mut wavegen,
            &mut scope,
            BenchInstrumentTargets::Both,
        );
        assert!(matches!(
            query_displays.wavegen,
            InstrumentDisplayState::Failed { ref message }
                if message.contains("Identifying USBTMC device on bus 1 address 30 failed")
        ));
        assert_eq!(scope.device_key, Some(usb_key(1, 31)));
        assert_eq!(query_displays.scope, InstrumentDisplayState::Unknown);

        let mut mismatch_backend = FakeBenchUsb::new(
            vec![vec![
                usb_device_entry(1, 40, KEYSIGHT_USB_VID),
                usb_device_entry(1, 41, KEYSIGHT_USB_VID),
            ]],
            vec![
                (
                    usb_key(1, 40),
                    FakeUsbOutcome::Link {
                        idn: "Other,Device,123,1.0".to_owned(),
                    },
                ),
                (
                    usb_key(1, 41),
                    FakeUsbOutcome::Link {
                        idn: FAKE_SCOPE_IDN.to_owned(),
                    },
                ),
            ],
        );
        let mut wavegen = empty_worker_instrument();
        let mut scope = empty_worker_instrument();
        let mismatch_displays = discover_bench_links(
            &mut mismatch_backend,
            &mut wavegen,
            &mut scope,
            BenchInstrumentTargets::Both,
        );
        assert!(matches!(
            mismatch_displays.wavegen,
            InstrumentDisplayState::Failed { ref message }
                if message.contains("Identity mismatch on bus 1 address 40")
        ));
        assert_eq!(scope.device_key, Some(usb_key(1, 41)));

        let mut empty_backend =
            FakeBenchUsb::new(vec![vec![usb_device_entry(1, 1, 0x05e3)]], Vec::new());
        let mut wavegen = empty_worker_instrument();
        let mut scope = empty_worker_instrument();
        let absent = discover_bench_links(
            &mut empty_backend,
            &mut wavegen,
            &mut scope,
            BenchInstrumentTargets::Both,
        );
        assert_eq!(absent.wavegen, InstrumentDisplayState::Unreachable);
        assert_eq!(absent.scope, InstrumentDisplayState::Unreachable);
        assert!(empty_backend.opened.is_empty());
    }

    struct ResetDisplayLink {
        kind: InstrumentKind,
        offline: Option<Arc<AtomicBool>>,
        attributes: BTreeMap<String, String>,
    }

    impl ResetDisplayLink {
        fn new(kind: InstrumentKind, offline: Option<Arc<AtomicBool>>) -> Self {
            let mut attributes = BTreeMap::new();
            match kind {
                InstrumentKind::WaveformGenerator => {
                    for (query, value) in [
                        ("*IDN?", FAKE_WAVEGEN_IDN),
                        ("FUNCtion?", "SINusoid"),
                        ("FREQuency?", "0.5"),
                        ("VOLTage?", "0.36"),
                        ("VOLTage:OFFSet?", "0.18"),
                        ("PHASe?", "0"),
                        ("OUTPut?", "0"),
                        ("OUTPut:SYNC?", "0"),
                        ("DISPlay?", "1"),
                        ("SYSTem:ERRor?", "+0,No error"),
                    ] {
                        attributes.insert(query.to_owned(), value.to_owned());
                    }
                }
                InstrumentKind::Oscilloscope => {
                    for (query, value) in [
                        ("*IDN?", FAKE_SCOPE_IDN),
                        (":CHANnel4:DISPlay?", "1"),
                        (":CHANnel4:SCALe?", "0.2"),
                        (":CHANnel4:COUPling?", "DC"),
                        (":TIMebase:SCALe?", "0.5"),
                        (":DISPlay:INTensity:WAVeform?", "75"),
                        (":DISPlay:LABel?", "1"),
                    ] {
                        attributes.insert(query.to_owned(), value.to_owned());
                    }
                }
            }
            Self {
                kind,
                offline,
                attributes,
            }
        }

        fn offline(&self) -> bool {
            self.offline
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::SeqCst))
        }
    }

    impl InstrumentLink for ResetDisplayLink {
        fn query(&mut self, command: &str) -> Result<String, InstrumentError> {
            if self.offline() {
                return Err(InstrumentError::BulkIn {
                    context: "fake reset link query failed".to_owned(),
                    source: "hub reset disconnected the device".to_owned(),
                });
            }
            self.attributes
                .get(command)
                .cloned()
                .ok_or_else(|| InstrumentError::BulkIn {
                    context: "fake reset link query failed".to_owned(),
                    source: format!("no attribute response for {command}"),
                })
        }

        fn write(&mut self, command: &str) -> Result<(), InstrumentError> {
            if self.offline() {
                return Err(InstrumentError::BulkOut {
                    context: "fake reset link write failed".to_owned(),
                    source: "hub reset disconnected the device".to_owned(),
                });
            }
            match self.kind {
                InstrumentKind::WaveformGenerator => match command {
                    "DISPlay OFF" => {
                        self.attributes
                            .insert("DISPlay?".to_owned(), "0".to_owned());
                    }
                    "DISPlay ON" => {
                        self.attributes
                            .insert("DISPlay?".to_owned(), "1".to_owned());
                    }
                    _ => {}
                },
                InstrumentKind::Oscilloscope => {
                    if command == ":DISPlay:INTensity:WAVeform 0" {
                        self.attributes
                            .insert(":DISPlay:INTensity:WAVeform?".to_owned(), "0".to_owned());
                    } else if let Some(value) = command.strip_prefix(":DISPlay:INTensity:WAVeform ")
                    {
                        self.attributes
                            .insert(":DISPlay:INTensity:WAVeform?".to_owned(), value.to_owned());
                    } else if command == ":DISPlay:LABel OFF" {
                        self.attributes
                            .insert(":DISPlay:LABel?".to_owned(), "0".to_owned());
                    } else if command == ":DISPlay:LABel ON" {
                        self.attributes
                            .insert(":DISPlay:LABel?".to_owned(), "1".to_owned());
                    } else if command == ":CHANnel4:DISPlay OFF" {
                        self.attributes
                            .insert(":CHANnel4:DISPlay?".to_owned(), "0".to_owned());
                    } else if command == ":CHANnel4:DISPlay ON" {
                        self.attributes
                            .insert(":CHANnel4:DISPlay?".to_owned(), "1".to_owned());
                    }
                }
            }
            Ok(())
        }
    }

    struct ResetUsbBackend {
        enumerations: VecDeque<Vec<UsbDiscoveryEntry>>,
        devices: Vec<(DiscoveredDeviceKey, InstrumentKind, Option<Arc<AtomicBool>>)>,
        opened: Arc<Mutex<Vec<DiscoveredDeviceKey>>>,
    }

    impl BenchUsbBackend for ResetUsbBackend {
        fn enumerate(&mut self) -> Result<Vec<UsbDiscoveryEntry>, DiscoveryFailure> {
            Ok(self.enumerations.pop_front().unwrap_or_default())
        }

        fn open_link(
            &mut self,
            device: &UsbDeviceDescriptor,
        ) -> Result<Box<dyn InstrumentLink>, DiscoveryFailure> {
            self.opened
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(device.key);
            let Some((_, kind, offline)) =
                self.devices.iter().find(|(key, _, _)| *key == device.key)
            else {
                return Err(DiscoveryFailure::OpenFailed {
                    bus: device.key.bus_number,
                    address: device.key.address,
                    error: "fake reset device has no scripted identity".to_owned(),
                });
            };
            Ok(Box::new(ResetDisplayLink::new(*kind, offline.clone())))
        }
    }

    fn reset_backend(
        enumerations: Vec<Vec<UsbDiscoveryEntry>>,
        devices: Vec<(DiscoveredDeviceKey, InstrumentKind, Option<Arc<AtomicBool>>)>,
    ) -> (ResetUsbBackend, Arc<Mutex<Vec<DiscoveredDeviceKey>>>) {
        let opened = Arc::new(Mutex::new(Vec::new()));
        (
            ResetUsbBackend {
                enumerations: enumerations.into(),
                devices,
                opened: Arc::clone(&opened),
            },
            opened,
        )
    }

    #[test]
    fn hub_reset_query_downgrades_cached_dark_state_until_fresh_reconfirmation() {
        let offline = Arc::new(AtomicBool::new(false));
        let old_wavegen = usb_key(1, 4);
        let old_scope = usb_key(1, 5);
        let new_wavegen = usb_key(4, 14);
        let new_scope = usb_key(4, 15);
        let (backend, opened) = reset_backend(
            vec![
                vec![
                    usb_device_entry(1, 1, 0x05e3),
                    usb_device_entry(1, 4, KEYSIGHT_USB_VID),
                    usb_device_entry(1, 5, KEYSIGHT_USB_VID),
                ],
                vec![
                    usb_device_entry(4, 1, 0x05e3),
                    usb_device_entry(4, 14, KEYSIGHT_USB_VID),
                    usb_device_entry(4, 15, KEYSIGHT_USB_VID),
                ],
            ],
            vec![
                (
                    old_wavegen,
                    InstrumentKind::WaveformGenerator,
                    Some(Arc::clone(&offline)),
                ),
                (
                    old_scope,
                    InstrumentKind::Oscilloscope,
                    Some(Arc::clone(&offline)),
                ),
                (new_wavegen, InstrumentKind::WaveformGenerator, None),
                (new_scope, InstrumentKind::Oscilloscope, None),
            ],
        );
        let (mut bench, updates) =
            BenchInstruments::start_with_links_and_backend(None, None, Box::new(backend));
        let initial = updates.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(initial.wavegen_display, InstrumentDisplayState::Unreachable);
        assert_eq!(initial.scope_display, InstrumentDisplayState::Unreachable);
        bench.set_displays_off().expect("initial displays off");
        let dark = updates.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(dark.wavegen_display, InstrumentDisplayState::DarkConfirmed);
        assert_eq!(dark.scope_display, InstrumentDisplayState::BlankedConfirmed);
        offline.store(true, Ordering::SeqCst);
        bench.query_state().expect("queue state query after reset");
        let queried = updates.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(queried.wavegen_display, InstrumentDisplayState::Unknown);
        assert_eq!(queried.scope_display, InstrumentDisplayState::Unknown);
        let opened_keys = opened.lock().unwrap().clone();
        assert_eq!(
            opened_keys,
            vec![old_wavegen, old_scope, new_wavegen, new_scope]
        );
        bench.set_displays_off().expect("re-confirm displays off");
        let redarkened = updates.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(
            redarkened.wavegen_display,
            InstrumentDisplayState::DarkConfirmed
        );
        assert_eq!(
            redarkened.scope_display,
            InstrumentDisplayState::BlankedConfirmed
        );
        bench.shutdown();
    }

    #[test]
    fn hub_reset_without_rediscovered_devices_reports_unreachable_not_dark() {
        let offline = Arc::new(AtomicBool::new(false));
        let old_wavegen = usb_key(1, 4);
        let old_scope = usb_key(1, 5);
        let (backend, _opened) = reset_backend(
            vec![vec![
                usb_device_entry(1, 4, KEYSIGHT_USB_VID),
                usb_device_entry(1, 5, KEYSIGHT_USB_VID),
            ]],
            vec![
                (
                    old_wavegen,
                    InstrumentKind::WaveformGenerator,
                    Some(Arc::clone(&offline)),
                ),
                (
                    old_scope,
                    InstrumentKind::Oscilloscope,
                    Some(Arc::clone(&offline)),
                ),
            ],
        );
        let (mut bench, updates) =
            BenchInstruments::start_with_links_and_backend(None, None, Box::new(backend));
        let _initial = updates.recv_timeout(Duration::from_secs(2)).unwrap();
        bench.set_displays_off().expect("initial displays off");
        let dark = updates.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(dark.wavegen_display, InstrumentDisplayState::DarkConfirmed);
        assert_eq!(dark.scope_display, InstrumentDisplayState::BlankedConfirmed);
        offline.store(true, Ordering::SeqCst);
        bench
            .set_displays_off()
            .expect("retry displays off after reset");
        let lost = updates.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(lost.wavegen_display, InstrumentDisplayState::Unreachable);
        assert_eq!(lost.scope_display, InstrumentDisplayState::Unreachable);
        bench.shutdown();
    }

    #[test]
    fn retained_scope_link_is_never_reopened_as_wavegen_during_discovery() {
        let retained_scope_key = usb_key(1, 6);
        let wavegen_key = usb_key(1, 7);
        let mut backend = FakeBenchUsb::new(
            vec![vec![
                usb_device_entry(1, 6, KEYSIGHT_USB_VID),
                usb_device_entry(1, 7, KEYSIGHT_USB_VID),
            ]],
            vec![(
                wavegen_key,
                FakeUsbOutcome::Link {
                    idn: FAKE_WAVEGEN_IDN.to_owned(),
                },
            )],
        );
        let mut wavegen = empty_worker_instrument();
        let mut scope = WorkerInstrument {
            link: Some(Box::new(FakeUsbLink {
                idn: FAKE_SCOPE_IDN.to_owned(),
                query_fails: false,
            })),
            device_key: Some(retained_scope_key),
            captured_waveform_intensity: None,
            captured_labels_on: None,
            captured_ch4_display_on: None,
            captured_wavegen_display_on: None,
        };
        let displays = discover_bench_links(
            &mut backend,
            &mut wavegen,
            &mut scope,
            BenchInstrumentTargets::Both,
        );
        assert_eq!(backend.opened, vec![wavegen_key]);
        assert_eq!(wavegen.device_key, Some(wavegen_key));
        assert!(fake_link_identifies(&mut wavegen.link));
        assert_eq!(scope.device_key, Some(retained_scope_key));
        assert!(fake_link_identifies(&mut scope.link));
        assert_eq!(displays.wavegen, InstrumentDisplayState::Unknown);
        assert_eq!(displays.scope, InstrumentDisplayState::Unknown);
    }

    #[test]
    fn retained_device_keys_exclude_only_matching_retained_links() {
        let wavegen_key = usb_key(1, 4);
        let scope_key = usb_key(1, 5);
        assert!(retained_device_key_excludes(
            wavegen_key,
            Some(wavegen_key),
            Some(scope_key)
        ));
        assert!(retained_device_key_excludes(
            scope_key,
            Some(wavegen_key),
            Some(scope_key)
        ));
        assert!(!retained_device_key_excludes(
            usb_key(2, 6),
            Some(wavegen_key),
            Some(scope_key)
        ));
        assert!(!retained_device_key_excludes(wavegen_key, None, None));
    }

    struct ZeroWriteTransport;

    impl BulkTransport for ZeroWriteTransport {
        fn write_bulk(&mut self, _endpoint: u8, _data: &[u8]) -> Result<usize, InstrumentError> {
            Ok(0)
        }

        fn read_bulk(
            &mut self,
            _endpoint: u8,
            _buffer: &mut [u8],
        ) -> Result<usize, InstrumentError> {
            Ok(0)
        }
    }

    #[test]
    fn usbtmc_zero_write_and_zero_read_report_direction() {
        let mut write_link = UsbtmcLink {
            transport: Box::new(ZeroWriteTransport),
            bulk_in: 0x81,
            bulk_out: 0x02,
            b_tag: 0,
        };
        let error = write_link.query("*IDN?").expect_err("zero write");
        assert_eq!(error, InstrumentError::ZeroProgressOut);
        assert_eq!(error.to_string(), "USBTMC bulk-out transfer wrote no bytes");
        let (mut read_link, _written) = fake_usbtmc_link(vec![Vec::new()]);
        let error = read_link.query("*IDN?").expect_err("zero read");
        assert_eq!(error, InstrumentError::ZeroProgressIn);
        assert_eq!(
            error.to_string(),
            "USBTMC bulk-in transfer returned no bytes"
        );
    }

    #[test]
    fn identify_mismatch_bounds_snippet_to_sixty_four_chars() {
        let raw = "X".repeat(100);
        let (mut link, _written) = fake_usbtmc_link(vec![dev_dep_msg_in_segment(
            2,
            format!("{raw}\n").as_bytes(),
            true,
        )]);
        let key = DiscoveredDeviceKey {
            bus_number: 1,
            address: 3,
        };
        let error = identify_instrument_link(&mut link, key).expect_err("unknown identity");
        match error {
            DiscoveryFailure::IdentityMismatch {
                bus,
                address,
                expected,
                got,
            } => {
                assert_eq!(bus, 1);
                assert_eq!(address, 3);
                assert!(expected.contains("33521A"), "{expected}");
                assert!(expected.contains("DSO-X 2024A"), "{expected}");
                assert_eq!(got.chars().count(), 64);
                assert!(got.chars().all(|character| character == 'X'));
            }
            other => panic!("expected IdentityMismatch, got {other:?}"),
        }
    }

    #[test]
    fn assign_discovered_link_fills_each_slot_once_and_rejects_duplicates() {
        let wavegen_key = DiscoveredDeviceKey {
            bus_number: 1,
            address: 3,
        };
        let scope_key = DiscoveredDeviceKey {
            bus_number: 1,
            address: 4,
        };
        let mut wavegen: Option<DiscoveredLink> = None;
        let mut scope: Option<DiscoveredLink> = None;
        assign_discovered_link(
            InstrumentKind::WaveformGenerator,
            Box::new(FakeLink::new(vec![])),
            wavegen_key,
            &mut wavegen,
            &mut scope,
        )
        .expect("assign wavegen");
        assign_discovered_link(
            InstrumentKind::Oscilloscope,
            Box::new(FakeLink::new(vec![])),
            scope_key,
            &mut wavegen,
            &mut scope,
        )
        .expect("assign scope");
        assert_eq!(
            wavegen.as_ref().and_then(|link| link.device_key),
            Some(wavegen_key)
        );
        assert_eq!(
            scope.as_ref().and_then(|link| link.device_key),
            Some(scope_key)
        );
        let duplicate = assign_discovered_link(
            InstrumentKind::WaveformGenerator,
            Box::new(FakeLink::new(vec![])),
            DiscoveredDeviceKey {
                bus_number: 2,
                address: 9,
            },
            &mut wavegen,
            &mut scope,
        );
        match duplicate {
            Err(DiscoveryFailure::IdentityMismatch { bus, address, .. }) => {
                assert_eq!(bus, 2);
                assert_eq!(address, 9);
            }
            other => panic!("expected IdentityMismatch, got {other:?}"),
        }
        assert_eq!(
            wavegen.as_ref().and_then(|link| link.device_key),
            Some(wavegen_key)
        );
    }

    #[test]
    fn usbtmc_read_rejects_declared_size_above_response_bound() {
        let segment = build_bulk_out_packet(USBTMC_MSG_IN, 2, 20000, 1, 0, b"x");
        let (mut link, _written) = fake_usbtmc_link(vec![segment]);
        let error = link.query("*IDN?").expect_err("declared size above bound");
        assert_eq!(
            error,
            InstrumentError::ResponseTooLarge {
                declared: 20000,
                max: MAX_RESPONSE_BYTES
            }
        );
    }

    #[test]
    fn bench_default_preset_matches_verified_values_and_rejects_50ohm_headroom_overflow() {
        let preset = BenchPreset::default();
        assert_eq!(preset.wavegen.waveform, WaveformFunction::Sine);
        assert!((preset.wavegen.frequency_hz - 0.5).abs() < 1e-12);
        assert!((preset.wavegen.amplitude_vpp - 0.36).abs() < 1e-12);
        assert!((preset.wavegen.offset_v - 0.18).abs() < 1e-12);
        assert!((preset.wavegen.phase_deg - 0.0).abs() < 1e-12);
        assert!(preset.wavegen.sync);
        assert!((preset.scope.ch4_scale_v_per_div - 0.2).abs() < 1e-12);
        assert!((preset.scope.timebase_scale_s_per_div - 0.5).abs() < 1e-12);
        assert!(preset.validate().is_ok());

        let mut overflow = preset.wavegen;
        overflow.offset_v = 3.0;
        overflow.amplitude_vpp = 5.0;
        assert!(overflow.validate().is_err());

        let mut zero_freq = preset.wavegen;
        zero_freq.frequency_hz = 0.0;
        assert!(zero_freq.validate().is_err());

        let mut bad_scope = preset.scope;
        bad_scope.ch4_scale_v_per_div = 0.0;
        assert!(bad_scope.validate().is_err());

        let mut dc_over_5v = WavegenPreset {
            waveform: WaveformFunction::Dc,
            offset_v: 5.5,
            ..WavegenPreset::default()
        };
        assert!(dc_over_5v.validate().is_err());
        dc_over_5v.offset_v = 5.0;
        assert!(dc_over_5v.validate().is_ok());

        let mut too_fast = preset.wavegen;
        too_fast.frequency_hz = MAX_WAVEGEN_FREQUENCY_HZ + 1.0;
        assert!(too_fast.validate().is_err());

        let mut tiny_timebase = preset.scope;
        tiny_timebase.timebase_scale_s_per_div = MIN_SCOPE_TIMEBASE_S_PER_DIV;
        assert!(tiny_timebase.validate().is_ok());
        assert_ne!(format_scpi_number(MIN_SCOPE_TIMEBASE_S_PER_DIV), "0");
        assert_eq!(format_scpi_number(MIN_SCOPE_TIMEBASE_S_PER_DIV), "2e-9");
        assert_eq!(format_scpi_number(MIN_WAVEGEN_FREQUENCY_HZ), "1e-6");
    }

    #[test]
    fn wavegen_commands_never_use_apply_reset_neutral_and_never_enable_sync_while_output_off() {
        let preset = WavegenPreset::default();
        let staged =
            build_wavegen_commands(&preset, WavegenOutputMode::StagedOff).expect("staged cmds");
        assert!(
            staged
                .iter()
                .all(|cmd| !cmd.to_ascii_uppercase().contains("APPL")),
            "{staged:?}"
        );
        assert_eq!(staged[0], "*CLS");
        assert_eq!(staged[1], "OUTPut:SYNC OFF");
        assert_eq!(staged[2], "OUTPut OFF");
        assert_eq!(staged[3], "VOLTage:OFFSet 0");
        assert_eq!(staged[4], "VOLTage 0.001");
        assert!(!staged.iter().any(|cmd| cmd == "OUTPut ON"));
        assert!(!staged.iter().any(|cmd| cmd == "OUTPut:SYNC ON"));

        let armed = build_wavegen_commands(&preset, WavegenOutputMode::ArmedOn { sync: true })
            .expect("armed cmds");
        assert!(
            armed
                .iter()
                .all(|cmd| !cmd.to_ascii_uppercase().contains("APPL")),
            "{armed:?}"
        );
        let out_on = armed.iter().position(|cmd| cmd == "OUTPut ON").unwrap();
        let sync_on = armed
            .iter()
            .position(|cmd| cmd == "OUTPut:SYNC ON")
            .unwrap();
        assert!(
            out_on < sync_on,
            "OUTPut ON must precede OUTPut:SYNC ON to avoid floating amplifier crosstalk: {armed:?}"
        );
    }

    #[test]
    fn scope_commands_touch_only_ch4_scale_and_timebase() {
        let commands = build_scope_commands(&ScopePreset::default()).expect("scope cmds");
        assert_eq!(commands, vec![":CHANnel4:SCALe 0.2", ":TIMebase:SCALe 0.5"]);
    }

    #[test]
    fn worker_stages_then_arms_presets_preserving_darkened_displays_and_verifying_gate() {
        let wavegen = FakeLink::new(vec![
            (
                "*IDN?",
                vec![
                    "Keysight Technologies,33521A,MY50002254,1.0",
                    "Keysight Technologies,33521A,MY50002254,1.0",
                    "Keysight Technologies,33521A,MY50002254,1.0",
                ],
            ),
            (
                "FUNCtion?",
                vec!["SIN", "SIN", "SIN", "SIN", "SIN", "SIN", "SIN"],
            ),
            (
                "FREQuency?",
                vec!["1.0", "0.5", "0.5", "0.5", "0.5", "0.5", "0.5"],
            ),
            (
                "VOLTage?",
                vec!["0.1", "0.36", "0.36", "0.36", "0.36", "0.36", "0.36"],
            ),
            (
                "VOLTage:OFFSet?",
                vec!["0", "0.18", "0.18", "0.18", "0.18", "0.18", "0.18"],
            ),
            ("PHASe?", vec!["0", "0", "0", "0", "0", "0", "0"]),
            ("OUTPut?", vec!["0", "0", "0", "0", "0", "0", "1"]),
            ("OUTPut:SYNC?", vec!["0", "0", "0", "0", "0", "0", "1"]),
            ("DISPlay?", vec!["1", "1", "1", "0", "0", "0", "0"]),
            (
                "SYSTem:ERRor?",
                vec![
                    "-113,Undefined header",
                    "+0,No error",
                    "+0,No error",
                    "+0,No error",
                    "+0,No error",
                    "+0,No error",
                    "+0,No error",
                ],
            ),
        ]);
        let scope = FakeLink::new(vec![
            (
                "*IDN?",
                vec![
                    "Keysight Technologies,DSO-X 2024A,MY51290250,1.0",
                    "Keysight Technologies,DSO-X 2024A,MY51290250,1.0",
                    "Keysight Technologies,DSO-X 2024A,MY51290250,1.0",
                ],
            ),
            (":CHANnel4:DISPlay?", vec!["1", "1", "1", "0", "0", "0"]),
            (
                ":CHANnel4:SCALe?",
                vec!["0.5", "0.2", "0.2", "0.2", "0.2", "0.2"],
            ),
            (
                ":CHANnel4:COUPling?",
                vec!["DC", "DC", "DC", "DC", "DC", "DC"],
            ),
            (
                ":TIMebase:SCALe?",
                vec!["1.0", "0.5", "0.5", "0.5", "0.5", "0.5"],
            ),
            (
                ":DISPlay:INTensity:WAVeform?",
                vec!["75", "75", "75", "0", "0", "0"],
            ),
            (":DISPlay:LABel?", vec!["1", "1", "1", "0", "0", "0"]),
        ]);
        let (mut bench, updates) =
            BenchInstruments::start_with_links(Some(Box::new(wavegen)), Some(Box::new(scope)));
        let _initial = updates.recv_timeout(Duration::from_secs(2)).unwrap();

        let preset = BenchPreset::default();
        let stage_gen = bench
            .stage_setup(BenchInstrumentTargets::Both, preset)
            .expect("stage");
        let staged = updates.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(staged.setup_generation, stage_gen);
        assert!(matches!(
            staged.wavegen_setup,
            InstrumentSetupState::Staged { .. }
        ));
        assert!(matches!(
            staged.scope_setup,
            InstrumentSetupState::Staged { .. }
        ));
        assert!(
            recording_setup_gate(BenchInstrumentTargets::Both, stage_gen, &preset, &staged)
                .is_err()
        );

        bench.set_displays_off().expect("darken");
        let darkened = updates.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(
            darkened.wavegen_display,
            InstrumentDisplayState::DarkConfirmed
        );
        assert_eq!(
            darkened.scope_display,
            InstrumentDisplayState::BlankedConfirmed
        );
        assert!(matches!(
            darkened.wavegen_setup,
            InstrumentSetupState::Staged { .. }
        ));

        let arm_gen = bench
            .arm_for_recording(BenchInstrumentTargets::Both, preset)
            .expect("arm");
        let armed = updates.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(armed.setup_generation, arm_gen);
        assert!(matches!(
            armed.wavegen_setup,
            InstrumentSetupState::Armed { .. }
        ));
        assert!(matches!(
            armed.scope_setup,
            InstrumentSetupState::Staged { .. }
        ));
        assert_eq!(armed.wavegen_display, InstrumentDisplayState::DarkConfirmed);
        assert_eq!(
            armed.scope_display,
            InstrumentDisplayState::BlankedConfirmed
        );
        assert!(
            recording_setup_gate(BenchInstrumentTargets::Both, arm_gen, &preset, &armed).is_ok()
        );
        assert!(recording_display_gate(true, &armed).is_ok());

        bench.shutdown();
    }

    struct RecordingFakeLink<L = FakeLink> {
        inner: L,
        written: Arc<Mutex<Vec<String>>>,
    }

    impl<L: InstrumentLink> InstrumentLink for RecordingFakeLink<L> {
        fn query(&mut self, command: &str) -> Result<String, InstrumentError> {
            self.inner.query(command)
        }

        fn write(&mut self, command: &str) -> Result<(), InstrumentError> {
            self.written
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(command.to_owned());
            self.inner.write(command)
        }
    }

    #[test]
    fn arm_for_recording_aborts_without_activating_wavegen_when_scope_is_missing() {
        let wavegen_written = Arc::new(Mutex::new(Vec::new()));
        let wavegen = RecordingFakeLink {
            inner: FakeLink::new(vec![
                ("*IDN?", vec!["Keysight Technologies,33521A,MY50002254,1.0"]),
                ("FUNCtion?", vec!["SIN"]),
                ("FREQuency?", vec!["0.5"]),
                ("VOLTage?", vec!["0.36"]),
                ("VOLTage:OFFSet?", vec!["0.18"]),
                ("PHASe?", vec!["0"]),
                ("OUTPut?", vec!["0"]),
                ("OUTPut:SYNC?", vec!["0"]),
                ("DISPlay?", vec!["1"]),
                ("SYSTem:ERRor?", vec!["+0,No error"]),
            ]),
            written: Arc::clone(&wavegen_written),
        };
        let (mut bench, updates) =
            BenchInstruments::start_with_links(Some(Box::new(wavegen)), None);
        let _initial = updates.recv_timeout(Duration::from_secs(2)).unwrap();

        let preset = BenchPreset::default();
        let generation = bench
            .arm_for_recording(BenchInstrumentTargets::Both, preset)
            .expect("arm command queued");
        let after = updates.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(after.setup_generation, generation);
        assert_eq!(after.scope_setup, InstrumentSetupState::Unreachable);
        assert!(matches!(
            after.wavegen_setup,
            InstrumentSetupState::Failed { ref message } if message.contains("aborted without activating")
        ));
        assert!(
            wavegen_written.lock().unwrap().is_empty(),
            "wavegen must receive zero write commands when scope is missing: {:?}",
            *wavegen_written.lock().unwrap()
        );
        assert!(
            recording_setup_gate(BenchInstrumentTargets::Both, generation, &preset, &after)
                .is_err()
        );
        bench.shutdown();
    }

    #[test]
    fn arm_for_recording_aborts_without_activating_wavegen_when_scope_readback_fails() {
        let wavegen_written = Arc::new(Mutex::new(Vec::new()));
        let wavegen = RecordingFakeLink {
            inner: FakeLink::new(vec![
                ("*IDN?", vec!["Keysight Technologies,33521A,MY50002254,1.0"]),
                ("FUNCtion?", vec!["SIN"]),
                ("FREQuency?", vec!["0.5"]),
                ("VOLTage?", vec!["0.36"]),
                ("VOLTage:OFFSet?", vec!["0.18"]),
                ("PHASe?", vec!["0"]),
                ("OUTPut?", vec!["0"]),
                ("OUTPut:SYNC?", vec!["0"]),
                ("DISPlay?", vec!["1"]),
                ("SYSTem:ERRor?", vec!["+0,No error"]),
            ]),
            written: Arc::clone(&wavegen_written),
        };
        let bad_scope = FakeLink::new(vec![
            (
                "*IDN?",
                vec!["Keysight Technologies,DSO-X 2024A,MY51290250,1.0"],
            ),
            (":CHANnel4:DISPlay?", vec!["1", "1"]),
            (":CHANnel4:SCALe?", vec!["0.5", "0.5"]),
            (":CHANnel4:COUPling?", vec!["DC", "DC"]),
            (":TIMebase:SCALe?", vec!["1.0", "0.5"]),
            (":DISPlay:INTensity:WAVeform?", vec!["75", "75"]),
            (":DISPlay:LABel?", vec!["1", "1"]),
        ]);
        let (mut bench, updates) =
            BenchInstruments::start_with_links(Some(Box::new(wavegen)), Some(Box::new(bad_scope)));
        let _initial = updates.recv_timeout(Duration::from_secs(2)).unwrap();

        let preset = BenchPreset::default();
        let generation = bench
            .arm_for_recording(BenchInstrumentTargets::Both, preset)
            .expect("arm command queued");
        let after = updates.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(after.setup_generation, generation);
        assert!(matches!(
            after.scope_setup,
            InstrumentSetupState::Failed { .. }
        ));
        assert!(matches!(
            after.wavegen_setup,
            InstrumentSetupState::Failed { ref message } if message.contains("aborted without activating")
        ));
        assert!(
            wavegen_written.lock().unwrap().is_empty(),
            "wavegen must receive zero write commands when scope fails verification: {:?}",
            *wavegen_written.lock().unwrap()
        );
        bench.shutdown();
    }

    #[test]
    fn arm_for_recording_aborts_without_writing_scope_when_wavegen_is_missing() {
        let scope_written = Arc::new(Mutex::new(Vec::new()));
        let scope = RecordingFakeLink {
            inner: FakeLink::new(vec![
                (
                    "*IDN?",
                    vec!["Keysight Technologies,DSO-X 2024A,MY51290250,1.0"],
                ),
                (":CHANnel4:DISPlay?", vec!["1"]),
                (":CHANnel4:SCALe?", vec!["0.2"]),
                (":CHANnel4:COUPling?", vec!["DC"]),
                (":TIMebase:SCALe?", vec!["0.5"]),
                (":DISPlay:INTensity:WAVeform?", vec!["75"]),
                (":DISPlay:LABel?", vec!["1"]),
            ]),
            written: Arc::clone(&scope_written),
        };
        let (mut bench, updates) = BenchInstruments::start_with_links(None, Some(Box::new(scope)));
        let _initial = updates.recv_timeout(Duration::from_secs(2)).unwrap();

        let preset = BenchPreset::default();
        let generation = bench
            .arm_for_recording(BenchInstrumentTargets::Both, preset)
            .expect("arm command queued");
        let after = updates.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(after.setup_generation, generation);
        assert_eq!(after.wavegen_setup, InstrumentSetupState::Unreachable);
        assert!(
            scope_written.lock().unwrap().is_empty(),
            "scope must receive zero write commands when wavegen is missing: {:?}",
            *scope_written.lock().unwrap()
        );
        bench.shutdown();
    }

    #[test]
    fn independent_section_targets_arm_enabled_instrument_without_requiring_disabled_one() {
        let wavegen = FakeLink::new(vec![
            ("*IDN?", vec!["Keysight Technologies,33521A,MY50002254,1.0"]),
            ("FUNCtion?", vec!["SIN", "SIN", "SIN"]),
            ("FREQuency?", vec!["0.5", "0.5", "0.5"]),
            ("VOLTage?", vec!["0.36", "0.36", "0.36"]),
            ("VOLTage:OFFSet?", vec!["0.18", "0.18", "0.18"]),
            ("PHASe?", vec!["0", "0", "0"]),
            ("OUTPut?", vec!["0", "0", "1"]),
            ("OUTPut:SYNC?", vec!["0", "0", "1"]),
            ("DISPlay?", vec!["1", "1", "1"]),
            (
                "SYSTem:ERRor?",
                vec!["+0,No error", "+0,No error", "+0,No error"],
            ),
        ]);
        let (mut bench, updates) =
            BenchInstruments::start_with_links(Some(Box::new(wavegen)), None);
        let _initial = updates.recv_timeout(Duration::from_secs(2)).unwrap();

        let preset = BenchPreset::default();
        let generation = bench
            .arm_for_recording(BenchInstrumentTargets::WavegenOnly, preset)
            .expect("wavegen only arm");
        let after = updates.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(
            after.wavegen_setup,
            InstrumentSetupState::Armed { .. }
        ));
        assert_eq!(after.scope_setup, InstrumentSetupState::Idle);
        assert!(
            recording_setup_gate(
                BenchInstrumentTargets::WavegenOnly,
                generation,
                &preset,
                &after
            )
            .is_ok()
        );
        assert!(
            recording_setup_gate(BenchInstrumentTargets::Both, generation, &preset, &after)
                .is_err()
        );
        bench.shutdown();
    }

    #[test]
    fn wavegen_preset_rejects_unexpected_display_change_and_error_queue() {
        let mut display_drifted = FakeLink::new(vec![
            ("*IDN?", vec!["Keysight Technologies,33521A,MY50002254,1.0"]),
            ("FUNCtion?", vec!["SIN", "SIN"]),
            ("FREQuency?", vec!["0.5", "0.5"]),
            ("VOLTage?", vec!["0.36", "0.36"]),
            ("VOLTage:OFFSet?", vec!["0.18", "0.18"]),
            ("PHASe?", vec!["0", "0"]),
            ("OUTPut?", vec!["0", "0"]),
            ("OUTPut:SYNC?", vec!["0", "0"]),
            ("DISPlay?", vec!["0", "1"]),
            ("SYSTem:ERRor?", vec!["+0,No error", "+0,No error"]),
        ]);
        let outcome = apply_wavegen_preset(
            &mut display_drifted,
            &WavegenPreset::default(),
            WavegenOutputMode::StagedOff,
        );
        assert!(matches!(
            outcome.setup,
            InstrumentSetupState::Failed { ref message } if message.contains("unexpected attributes")
        ));

        let written = Arc::new(Mutex::new(Vec::new()));
        let mut error_queued = RecordingFakeLink {
            inner: FakeLink::new(vec![
                ("*IDN?", vec!["Keysight Technologies,33521A,MY50002254,1.0"]),
                ("FUNCtion?", vec!["SIN", "SIN"]),
                ("FREQuency?", vec!["0.5", "0.5"]),
                ("VOLTage?", vec!["0.36", "0.36"]),
                ("VOLTage:OFFSet?", vec!["0.18", "0.18"]),
                ("PHASe?", vec!["0", "0"]),
                ("OUTPut?", vec!["0", "0"]),
                ("OUTPut:SYNC?", vec!["0", "0"]),
                ("DISPlay?", vec!["1", "1"]),
                (
                    "SYSTem:ERRor?",
                    vec!["+0,No error", "-222,Data out of range"],
                ),
            ]),
            written: Arc::clone(&written),
        };
        let err_outcome = apply_wavegen_preset(
            &mut error_queued,
            &WavegenPreset::default(),
            WavegenOutputMode::ArmedOn { sync: true },
        );
        assert!(matches!(
            err_outcome.setup,
            InstrumentSetupState::Failed { ref message } if message.contains("error queue")
        ));
        let sent = written.lock().unwrap();
        assert!(
            !sent
                .iter()
                .any(|cmd| cmd == "OUTPut ON" || cmd == "OUTPut:SYNC ON"),
            "output must never be energized when phase 1 parameter verification fails: {sent:?}"
        );
    }

    #[test]
    fn arm_cancellation_fence_skips_queued_arm_without_writing_hardware() {
        let (release_sender, release_receiver) = std::sync::mpsc::channel();
        let written = Arc::new(Mutex::new(Vec::new()));
        let blocked = RecordingFakeLink {
            inner: BlockingFirstQueryLink {
                inner: FakeLink::new(vec![
                    ("*IDN?", vec!["Keysight Technologies,33521A,MY50002254,1.0"]),
                    ("FUNCtion?", vec!["SIN", "SIN"]),
                    ("FREQuency?", vec!["0.5", "0.5"]),
                    ("VOLTage?", vec!["0.36", "0.36"]),
                    ("VOLTage:OFFSet?", vec!["0.18", "0.18"]),
                    ("PHASe?", vec!["0", "0"]),
                    ("OUTPut?", vec!["0", "0"]),
                    ("OUTPut:SYNC?", vec!["0", "0"]),
                    ("DISPlay?", vec!["1", "0"]),
                    ("SYSTem:ERRor?", vec!["+0,No error", "+0,No error"]),
                ]),
                release: release_receiver,
                blocked: false,
            },
            written: Arc::clone(&written),
        };
        let (mut bench, updates) =
            BenchInstruments::start_with_links(Some(Box::new(blocked)), None);
        let _initial = updates.recv_timeout(Duration::from_secs(2)).unwrap();

        let _disp_gen = bench.set_displays_off().expect("queue displays off");
        let arm_gen = bench
            .arm_for_recording(BenchInstrumentTargets::WavegenOnly, BenchPreset::default())
            .expect("queue arm");
        bench.cancel_arm_through(arm_gen);
        release_sender.send(()).expect("release worker");

        let _dark = updates.recv_timeout(Duration::from_secs(2)).unwrap();
        let cancelled = updates.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(cancelled.setup_generation, arm_gen);
        assert!(matches!(
            cancelled.wavegen_setup,
            InstrumentSetupState::Failed { ref message } if message.contains("cancelled")
        ));
        let sent = written.lock().unwrap();
        assert!(
            !sent
                .iter()
                .any(|cmd| cmd == "OUTPut ON" || cmd == "OUTPut:SYNC ON"),
            "cancelled arm must never send activation commands: {sent:?}"
        );
        bench.shutdown();
    }

    #[test]
    fn display_generation_advances_across_off_on_off_and_setup_reconciles_drifted_display() {
        let wavegen = FakeLink::new(vec![
            (
                "*IDN?",
                vec![
                    "Keysight Technologies,33521A,MY50002254,1.0",
                    "Keysight Technologies,33521A,MY50002254,1.0",
                    "Keysight Technologies,33521A,MY50002254,1.0",
                    "Keysight Technologies,33521A,MY50002254,1.0",
                ],
            ),
            (
                "FUNCtion?",
                vec!["SIN", "SIN", "SIN", "SIN", "SIN", "SIN", "SIN", "SIN"],
            ),
            (
                "FREQuency?",
                vec!["0.5", "0.5", "0.5", "0.5", "0.5", "0.5", "0.5", "0.5"],
            ),
            (
                "VOLTage?",
                vec![
                    "0.36", "0.36", "0.36", "0.36", "0.36", "0.36", "0.36", "0.36",
                ],
            ),
            (
                "VOLTage:OFFSet?",
                vec![
                    "0.18", "0.18", "0.18", "0.18", "0.18", "0.18", "0.18", "0.18",
                ],
            ),
            ("PHASe?", vec!["0", "0", "0", "0", "0", "0", "0", "0"]),
            ("OUTPut?", vec!["0", "0", "0", "0", "0", "0", "0", "0"]),
            ("OUTPut:SYNC?", vec!["0", "0", "0", "0", "0", "0", "0", "0"]),
            ("DISPlay?", vec!["1", "0", "0", "1", "1", "0", "1", "1"]),
            (
                "SYSTem:ERRor?",
                vec![
                    "+0,No error",
                    "+0,No error",
                    "+0,No error",
                    "+0,No error",
                    "+0,No error",
                    "+0,No error",
                    "+0,No error",
                    "+0,No error",
                ],
            ),
        ]);
        let (mut bench, updates) =
            BenchInstruments::start_with_links(Some(Box::new(wavegen)), None);
        let _initial = updates.recv_timeout(Duration::from_secs(2)).unwrap();

        let off1 = bench.set_displays_off().expect("off1");
        let on1 = bench.set_displays_on().expect("on1");
        let off2 = bench.set_displays_off().expect("off2");
        assert!(
            off1 < on1 && on1 < off2,
            "generations must strictly increase: {off1}, {on1}, {off2}"
        );

        let u1 = updates.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(u1.display_generation, off1);
        assert_eq!(u1.wavegen_display, InstrumentDisplayState::DarkConfirmed);
        let u2 = updates.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(u2.display_generation, on1);
        assert_eq!(u2.wavegen_display, InstrumentDisplayState::Unknown);
        let u3 = updates.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(u3.display_generation, off2);
        assert_eq!(u3.wavegen_display, InstrumentDisplayState::DarkConfirmed);

        let stage_gen = bench
            .stage_setup(BenchInstrumentTargets::WavegenOnly, BenchPreset::default())
            .expect("stage");
        let u4 = updates.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(u4.setup_generation, stage_gen);
        assert_eq!(
            u4.wavegen_display,
            InstrumentDisplayState::Unknown,
            "StageSetup must downgrade stale DarkConfirmed when hardware DISPlay? read back 1"
        );
        bench.shutdown();
    }

    #[test]
    fn preset_validation_enforces_50ohm_limits_and_bounds() {
        let valid = BenchPreset::default();
        assert!(valid.validate().is_ok());

        let mut over_offset = valid.wavegen;
        over_offset.offset_v = 5.5;
        over_offset.amplitude_vpp = MIN_WAVEGEN_VPP_INTO_50OHM;
        let error = over_offset.validate().expect_err("offset above ±5 V");
        assert!(error.contains("±5 V"), "{error}");
        assert!(error.contains("50 Ω"), "{error}");
        assert!(!error.contains(';'), "{error}");

        let mut at_offset_limit = valid.wavegen;
        at_offset_limit.offset_v = -5.0;
        at_offset_limit.amplitude_vpp = MIN_WAVEGEN_VPP_INTO_50OHM;
        assert!(at_offset_limit.validate().is_err());

        let mut headroom = valid.wavegen;
        headroom.offset_v = 1.0;
        headroom.amplitude_vpp = 8.0;
        assert!(headroom.validate().is_ok());
        headroom.amplitude_vpp = 8.001;
        assert!(headroom.validate().is_err());

        let mut below_min_amplitude = valid.wavegen;
        below_min_amplitude.amplitude_vpp = MIN_WAVEGEN_VPP_INTO_50OHM - 0.0001;
        assert!(below_min_amplitude.validate().is_err());

        let mut phase_range = valid.wavegen;
        phase_range.phase_deg = 361.0;
        assert!(phase_range.validate().is_err());
        phase_range.phase_deg = -360.0;
        assert!(phase_range.validate().is_ok());

        let mut non_finite = valid.wavegen;
        non_finite.frequency_hz = f64::NAN;
        assert!(non_finite.validate().is_err());
        non_finite.frequency_hz = 1.0;
        non_finite.amplitude_vpp = f64::INFINITY;
        assert!(non_finite.validate().is_err());

        let dc = WavegenPreset {
            waveform: WaveformFunction::Dc,
            frequency_hz: 0.0,
            amplitude_vpp: 0.0,
            offset_v: -5.0,
            phase_deg: 0.0,
            sync: false,
        };
        assert!(dc.validate().is_ok());
        let mut dc_over = dc;
        dc_over.offset_v = -5.0001;
        assert!(dc_over.validate().is_err());

        let scope_low = ScopePreset {
            ch4_scale_v_per_div: MIN_SCOPE_CH4_SCALE_V_PER_DIV,
            timebase_scale_s_per_div: MIN_SCOPE_TIMEBASE_S_PER_DIV,
        };
        assert!(scope_low.validate().is_ok());
        let mut scope_high = valid.scope;
        scope_high.ch4_scale_v_per_div = MAX_SCOPE_CH4_SCALE_V_PER_DIV;
        scope_high.timebase_scale_s_per_div = MAX_SCOPE_TIMEBASE_S_PER_DIV;
        assert!(scope_high.validate().is_ok());
        scope_high.ch4_scale_v_per_div = MAX_SCOPE_CH4_SCALE_V_PER_DIV + 0.1;
        assert!(scope_high.validate().is_err());
        scope_high.ch4_scale_v_per_div = MAX_SCOPE_CH4_SCALE_V_PER_DIV;
        scope_high.timebase_scale_s_per_div = MAX_SCOPE_TIMEBASE_S_PER_DIV + 0.1;
        assert!(scope_high.validate().is_err());
        scope_high.timebase_scale_s_per_div = f64::NAN;
        assert!(scope_high.validate().is_err());
    }

    #[test]
    fn recording_gates_report_clear_sentence_copy_for_each_instrument() {
        let preset = BenchPreset::default();
        let mut update = BenchInstrumentsUpdate {
            wavegen_setup: InstrumentSetupState::Armed {
                applied_unix_ms: 10,
            },
            scope_setup: InstrumentSetupState::Staged {
                applied_unix_ms: 10,
            },
            setup_generation: 4,
            applied_targets: BenchInstrumentTargets::Both,
            applied_preset: Some(preset),
            ..BenchInstrumentsUpdate::default()
        };
        assert!(recording_setup_gate(BenchInstrumentTargets::Both, 4, &preset, &update).is_ok());
        assert!(recording_setup_gate(BenchInstrumentTargets::Both, 5, &preset, &update).is_err());
        update.scope_setup = InstrumentSetupState::Failed {
            message: "readback failed.".to_owned(),
        };
        let error = recording_setup_gate(BenchInstrumentTargets::Both, 4, &preset, &update)
            .expect_err("failed scope must block");
        assert_eq!(
            error,
            "Recording is blocked because the bench setup is not verified. Waveform generator: armed. Oscilloscope: failed: readback failed."
        );
        update.scope_setup = InstrumentSetupState::Armed {
            applied_unix_ms: 10,
        };
        let error = recording_setup_gate(BenchInstrumentTargets::Both, 4, &preset, &update)
            .expect_err("scope must be staged, not armed");
        assert!(error.contains("Oscilloscope: armed."), "{error}");
        update.scope_setup = InstrumentSetupState::Unreachable;
        let error = recording_setup_gate(BenchInstrumentTargets::Both, 4, &preset, &update)
            .expect_err("unreachable scope must block");
        assert!(error.contains("Oscilloscope: not found on USB."), "{error}");
        assert!(!error.contains(';'), "{error}");
        let mut wavegen_only_update = update.clone();
        wavegen_only_update.applied_targets = BenchInstrumentTargets::WavegenOnly;
        wavegen_only_update.scope_setup = InstrumentSetupState::Idle;
        assert!(
            recording_setup_gate(
                BenchInstrumentTargets::WavegenOnly,
                4,
                &preset,
                &wavegen_only_update
            )
            .is_ok()
        );
        assert!(
            recording_setup_gate(
                BenchInstrumentTargets::Both,
                4,
                &preset,
                &wavegen_only_update
            )
            .is_err()
        );
        update.wavegen_setup = InstrumentSetupState::Staged {
            applied_unix_ms: 10,
        };
        let error = recording_setup_gate(BenchInstrumentTargets::Both, 4, &preset, &update)
            .expect_err("staged wavegen cannot arm recording");
        assert_eq!(
            error,
            "Recording is blocked because the bench setup is not verified. Waveform generator: staged. Oscilloscope: not found on USB."
        );
        let mut wrong_preset = preset;
        wrong_preset.wavegen.amplitude_vpp = 0.5;
        update.wavegen_setup = InstrumentSetupState::Armed {
            applied_unix_ms: 10,
        };
        update.scope_setup = InstrumentSetupState::Staged {
            applied_unix_ms: 10,
        };
        assert!(
            recording_setup_gate(BenchInstrumentTargets::Both, 4, &wrong_preset, &update).is_err()
        );
        let mut scope_only_update = update.clone();
        scope_only_update.applied_targets = BenchInstrumentTargets::ScopeOnly;
        scope_only_update.wavegen_setup = InstrumentSetupState::Failed {
            message: "stale wavegen failure".to_owned(),
        };
        assert!(
            recording_setup_gate(
                BenchInstrumentTargets::ScopeOnly,
                4,
                &wrong_preset,
                &scope_only_update
            )
            .is_ok()
        );
        assert!(
            recording_setup_gate(
                BenchInstrumentTargets::Both,
                4,
                &wrong_preset,
                &scope_only_update
            )
            .is_err()
        );
    }

    #[test]
    fn error_queue_cleanliness_rejects_empty_and_nonzero_readbacks() {
        assert!(error_queue_is_clean("+0,No error"));
        assert!(error_queue_is_clean("0"));
        assert!(error_queue_is_clean("+0"));
        assert!(!error_queue_is_clean(""));
        assert!(!error_queue_is_clean("   "));
        assert!(!error_queue_is_clean("-222,Data out of range"));
        assert!(!error_queue_is_clean("+1,Command error"));
    }

    struct FailingActivationLink {
        inner: FakeLink,
        written: Arc<Mutex<Vec<String>>>,
    }

    impl InstrumentLink for FailingActivationLink {
        fn query(&mut self, command: &str) -> Result<String, InstrumentError> {
            self.inner.query(command)
        }

        fn write(&mut self, command: &str) -> Result<(), InstrumentError> {
            self.written
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(command.to_owned());
            if command == "OUTPut:SYNC ON" {
                return Err(InstrumentError::BulkOut {
                    context: "injected activation failure".to_owned(),
                    source: "sync command rejected".to_owned(),
                });
            }
            self.inner.write(command)
        }
    }

    #[test]
    fn activation_failure_rolls_back_output_off_and_keeps_link_identity() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let mut link = FailingActivationLink {
            inner: FakeLink::new(vec![
                ("*IDN?", vec!["Keysight Technologies,33521A,MY50002254,1.0"]),
                ("FUNCtion?", vec!["SINusoid", "SINusoid", "SINusoid"]),
                ("FREQuency?", vec!["0.5", "0.5", "0.5"]),
                ("VOLTage?", vec!["0.36", "0.36", "0.36"]),
                ("VOLTage:OFFSet?", vec!["0.18", "0.18", "0.18"]),
                ("PHASe?", vec!["0", "0", "0"]),
                ("OUTPut?", vec!["0", "0", "0"]),
                ("OUTPut:SYNC?", vec!["0", "0", "0"]),
                ("DISPlay?", vec!["1", "1", "1"]),
                (
                    "SYSTem:ERRor?",
                    vec!["+0,No error", "+0,No error", "+0,No error"],
                ),
            ]),
            written: Arc::clone(&written),
        };
        let outcome = apply_wavegen_preset(
            &mut link,
            &WavegenPreset::default(),
            WavegenOutputMode::ArmedOn { sync: true },
        );
        match outcome.setup {
            InstrumentSetupState::Failed { message } => {
                assert!(
                    message.contains("cannot write waveform generator command OUTPut:SYNC ON"),
                    "{message}"
                );
                assert!(!message.contains(';'), "{message}");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        let snapshot = outcome.snapshot.expect("rollback snapshot");
        assert_eq!(
            snapshot.get(&AttributeId::WaveformGenerator(WavegenAttribute::OutputOn)),
            Some(&InstrumentValue::Bool(false))
        );
        let commands = written.lock().unwrap().clone();
        let activated = commands
            .iter()
            .position(|command| command == "OUTPut ON")
            .expect("activation attempted");
        assert_eq!(commands[activated + 1], "OUTPut:SYNC ON");
        assert_eq!(commands[activated + 2], "OUTPut:SYNC OFF");
        assert_eq!(commands[activated + 3], "OUTPut OFF");
        assert_eq!(commands[activated + 4], "*CLS");
        assert!(
            commands.iter().all(|command| {
                let upper = command.to_ascii_uppercase();
                !upper.contains("APPL") && !upper.contains("*RST")
            }),
            "{commands:?}"
        );
    }

    #[test]
    fn restoring_wavegen_displays_only_writes_display_attribute_and_keeps_output() {
        let mut link = FakeLink::new(vec![
            (
                "*IDN?",
                vec![
                    "Keysight Technologies,33521A,MY50002254,1.0",
                    "Keysight Technologies,33521A,MY50002254,1.0",
                ],
            ),
            (
                "FUNCtion?",
                vec!["SINusoid", "SINusoid", "SINusoid", "SINusoid"],
            ),
            ("FREQuency?", vec!["0.5", "0.5", "0.5", "0.5"]),
            ("VOLTage?", vec!["0.36", "0.36", "0.36", "0.36"]),
            ("VOLTage:OFFSet?", vec!["0.18", "0.18", "0.18", "0.18"]),
            ("PHASe?", vec!["0", "0", "0", "0"]),
            ("OUTPut?", vec!["1", "1", "1", "1"]),
            ("OUTPut:SYNC?", vec!["1", "1", "1", "1"]),
            ("DISPlay?", vec!["1", "0", "0", "1"]),
            (
                "SYSTem:ERRor?",
                vec!["+0,No error", "+0,No error", "+0,No error", "+0,No error"],
            ),
        ]);
        let mut captured_display_on = None;
        let dark = apply_wavegen_displays(&mut link, false, &mut captured_display_on);
        assert_eq!(dark.display, InstrumentDisplayState::DarkConfirmed);
        assert_eq!(captured_display_on, Some(true));
        link.written.clear();
        let restored = apply_wavegen_displays(&mut link, true, &mut captured_display_on);
        assert_eq!(restored.display, InstrumentDisplayState::Unknown);
        assert_eq!(link.written, vec!["DISPlay ON".to_string()]);
        let snapshot = restored.snapshot.expect("restored snapshot");
        assert_eq!(
            snapshot.get(&AttributeId::WaveformGenerator(WavegenAttribute::OutputOn)),
            Some(&InstrumentValue::Bool(true))
        );
        assert_eq!(captured_display_on, None);
    }

    #[test]
    fn display_changes_preserve_setup_gate_state_generation_targets_and_preset() {
        let wavegen = FakeLink::new(vec![
            (
                "*IDN?",
                vec![
                    "Keysight Technologies,33521A,MY50002254,1.0",
                    "Keysight Technologies,33521A,MY50002254,1.0",
                    "Keysight Technologies,33521A,MY50002254,1.0",
                ],
            ),
            ("FUNCtion?", vec!["SINusoid"; 6]),
            ("FREQuency?", vec!["0.5"; 6]),
            ("VOLTage?", vec!["0.36"; 6]),
            ("VOLTage:OFFSet?", vec!["0.18"; 6]),
            ("PHASe?", vec!["0"; 6]),
            ("OUTPut?", vec!["0"; 6]),
            ("OUTPut:SYNC?", vec!["0"; 6]),
            ("DISPlay?", vec!["1", "1", "1", "0", "0", "1"]),
            ("SYSTem:ERRor?", vec!["+0,No error"; 6]),
        ]);
        let (mut bench, updates) =
            BenchInstruments::start_with_links(Some(Box::new(wavegen)), None);
        let _initial = updates.recv_timeout(Duration::from_secs(2)).unwrap();
        let preset = BenchPreset::default();
        let stage_generation = bench
            .stage_setup(BenchInstrumentTargets::WavegenOnly, preset)
            .expect("stage wavegen");
        let staged = updates.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(staged.setup_generation, stage_generation);
        assert_eq!(staged.applied_targets, BenchInstrumentTargets::WavegenOnly);
        assert_eq!(staged.applied_preset, Some(preset));
        assert!(matches!(
            staged.wavegen_setup,
            InstrumentSetupState::Staged { .. }
        ));

        let off_generation = bench.set_displays_off().expect("displays off");
        let dark = updates.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(dark.display_generation, off_generation);
        assert_eq!(dark.wavegen_display, InstrumentDisplayState::DarkConfirmed);
        assert_eq!(dark.setup_generation, stage_generation);
        assert_eq!(dark.applied_targets, BenchInstrumentTargets::WavegenOnly);
        assert_eq!(dark.applied_preset, Some(preset));
        assert!(matches!(
            dark.wavegen_setup,
            InstrumentSetupState::Staged { .. }
        ));

        let on_generation = bench.set_displays_on().expect("displays on");
        let restored = updates.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(restored.display_generation, on_generation);
        assert_eq!(restored.wavegen_display, InstrumentDisplayState::Unknown);
        assert_eq!(restored.setup_generation, stage_generation);
        assert_eq!(
            restored.applied_targets,
            BenchInstrumentTargets::WavegenOnly
        );
        assert_eq!(restored.applied_preset, Some(preset));
        assert!(matches!(
            restored.wavegen_setup,
            InstrumentSetupState::Staged { .. }
        ));
        bench.shutdown();
    }

    #[test]
    fn identity_matching_requires_exact_model_token_and_serial() {
        assert!(
            verify_identity_response(
                InstrumentKind::WaveformGenerator,
                "Keysight Technologies,33521A,MY50002254,1.0",
            )
            .is_ok()
        );
        assert!(
            verify_identity_response(
                InstrumentKind::Oscilloscope,
                "Keysight Technologies,DSO-X 2024A,MY51290250,1.0",
            )
            .is_ok()
        );
        for raw in [
            "Keysight Technologies,33521A-X,MY50002254,1.0",
            "Keysight Technologies,33521,MY50002254,1.0",
            "Agilent Technologies,33522A,MY50002254,1.0",
        ] {
            let error = verify_identity_response(InstrumentKind::WaveformGenerator, raw)
                .expect_err("near-miss wavegen model must fail");
            assert!(error.contains("expected model 33521A"), "{error}");
        }
        for raw in [
            "Keysight Technologies,DSO-X 2024,MY51290250,1.0",
            "Keysight Technologies,DSO-X 2024A Plus,MY51290250,1.0",
            "Keysight Technologies,DSO-X 2022A,MY51290250,1.0",
        ] {
            let error = verify_identity_response(InstrumentKind::Oscilloscope, raw)
                .expect_err("near-miss scope model must fail");
            assert!(error.contains("expected model DSO-X 2024A"), "{error}");
        }
        let serial_error = verify_identity_response(
            InstrumentKind::Oscilloscope,
            "Keysight Technologies,DSO-X 2024A,MY51290251,1.0",
        )
        .expect_err("wrong serial must fail");
        assert!(
            serial_error.contains("expected serial MY51290250"),
            "{serial_error}"
        );
    }

    #[test]
    fn activation_failure_reports_partial_or_unconfirmed_rollback() {
        let dirty = InstrumentSnapshot::from([
            (
                AttributeId::WaveformGenerator(WavegenAttribute::OutputOn),
                InstrumentValue::Bool(true),
            ),
            (
                AttributeId::WaveformGenerator(WavegenAttribute::SyncOn),
                InstrumentValue::Bool(true),
            ),
            (
                AttributeId::WaveformGenerator(WavegenAttribute::ErrorQueue),
                InstrumentValue::Text("-113,Undefined header".to_owned()),
            ),
        ]);
        let outcome = activation_failure_outcome("activation failed".to_owned(), Some(dirty));
        match outcome.setup {
            InstrumentSetupState::Failed { message } => {
                assert!(message.contains("activation failed"), "{message}");
                assert!(
                    message.contains("output could not be confirmed off"),
                    "{message}"
                );
                assert!(
                    message.contains("sync could not be confirmed off"),
                    "{message}"
                );
                assert!(message.contains("error queue is not clean"), "{message}");
                assert!(!message.contains(';'), "{message}");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        let lost = activation_failure_outcome("activation failed".to_owned(), None);
        match lost.setup {
            InstrumentSetupState::Failed { message } => {
                assert!(message.contains("link was lost"), "{message}");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[test]
    fn armed_sync_false_confirms_output_on_then_sync_off() {
        let preset = WavegenPreset {
            sync: false,
            ..WavegenPreset::default()
        };
        let commands = build_wavegen_commands(&preset, WavegenOutputMode::ArmedOn { sync: false })
            .expect("sync-off armed commands");
        let out_on = commands
            .iter()
            .position(|command| command == "OUTPut ON")
            .expect("output activation");
        assert!(
            commands[..out_on]
                .iter()
                .any(|command| command == "OUTPut:SYNC OFF")
        );
        assert_eq!(commands[out_on + 1], "OUTPut:SYNC OFF");
        assert!(
            commands.iter().all(|command| command != "OUTPut:SYNC ON"),
            "{commands:?}"
        );
        let mut link = FakeLink::new(vec![
            ("*IDN?", vec!["Keysight Technologies,33521A,MY50002254,1.0"]),
            ("FUNCtion?", vec!["SINusoid", "SINusoid", "SINusoid"]),
            ("FREQuency?", vec!["0.5", "0.5", "0.5"]),
            ("VOLTage?", vec!["0.36", "0.36", "0.36"]),
            ("VOLTage:OFFSet?", vec!["0.18", "0.18", "0.18"]),
            ("PHASe?", vec!["0", "0", "0"]),
            ("OUTPut?", vec!["0", "0", "1"]),
            ("OUTPut:SYNC?", vec!["0", "0", "0"]),
            ("DISPlay?", vec!["1", "1", "1"]),
            (
                "SYSTem:ERRor?",
                vec!["+0,No error", "+0,No error", "+0,No error"],
            ),
        ]);
        let outcome = apply_wavegen_preset(
            &mut link,
            &preset,
            WavegenOutputMode::ArmedOn { sync: false },
        );
        assert!(matches!(outcome.setup, InstrumentSetupState::Armed { .. }));
        let snapshot = outcome.snapshot.expect("armed snapshot");
        assert_eq!(
            snapshot.get(&AttributeId::WaveformGenerator(WavegenAttribute::OutputOn)),
            Some(&InstrumentValue::Bool(true))
        );
        assert_eq!(
            snapshot.get(&AttributeId::WaveformGenerator(WavegenAttribute::SyncOn)),
            Some(&InstrumentValue::Bool(false))
        );
    }
}
