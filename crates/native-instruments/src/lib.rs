use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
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
    let model_matches = identity.model.contains(kind.model())
        || (kind == InstrumentKind::Oscilloscope && identity.model.contains("DSO-X 2024"));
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
                    "open USB device on bus {bus} address {address} failed: {error}"
                )
            }
            DiscoveryFailure::NoUsbtmcEndpoints { bus, address } => {
                write!(
                    formatter,
                    "no USBTMC endpoints on bus {bus} address {address}"
                )
            }
            DiscoveryFailure::ClaimFailed {
                bus,
                address,
                interface,
                error,
            } => write!(
                formatter,
                "claim interface {interface} on bus {bus} address {address}: {error}"
            ),
            DiscoveryFailure::IdentifyQueryFailed {
                bus,
                address,
                error,
            } => write!(
                formatter,
                "identify USBTMC device on bus {bus} address {address} failed: {error}"
            ),
            DiscoveryFailure::IdentityMismatch {
                bus,
                address,
                expected,
                got,
            } => write!(
                formatter,
                "identity mismatch on bus {bus} address {address}: expected {expected}, got {got}"
            ),
            DiscoveryFailure::DescriptorFailed {
                bus,
                address,
                error,
            } => {
                write!(
                    formatter,
                    "read USB descriptor on bus {bus} address {address} failed: {error}"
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BenchInstrumentCommand {
    SetDisplaysOff,
    SetDisplaysOn,
    QueryState,
    SeedCaptures(CapturedDisplaySettings),
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct BenchInstrumentsUpdate {
    pub wavegen_display: InstrumentDisplayState,
    pub scope_display: InstrumentDisplayState,
    pub wavegen_snapshot: Option<InstrumentSnapshot>,
    pub scope_snapshot: Option<InstrumentSnapshot>,
    pub updated_unix_ms: u64,
    pub captured: CapturedDisplaySettings,
}

fn display_gate_token(state: &InstrumentDisplayState) -> String {
    match state {
        InstrumentDisplayState::Unknown => "unknown".to_owned(),
        InstrumentDisplayState::Unreachable => "unreachable over USB".to_owned(),
        InstrumentDisplayState::Failed { message } => format!("failed: {message}"),
        InstrumentDisplayState::DarkConfirmed => "dark confirmed".to_owned(),
        InstrumentDisplayState::BlankedConfirmed => "blanked confirmed".to_owned(),
    }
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
        Err(format!(
            "Recording blocked: bench displays not verified (wavegen {}; scope {})",
            display_gate_token(&update.wavegen_display),
            display_gate_token(&update.scope_display)
        ))
    }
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
        detach_failure = Some(format!("detach kernel driver failed: {error}"));
    }
    let needs_configuration = match handle.active_configuration() {
        Ok(active) => active != endpoints.configuration,
        Err(_) => true,
    };
    let mut configuration_failure: Option<String> = None;
    if needs_configuration
        && let Err(error) = handle.set_active_configuration(endpoints.configuration)
    {
        configuration_failure = Some(format!("set active configuration failed: {error}"));
    }
    let claim_failure = |error: String| DiscoveryFailure::ClaimFailed {
        bus: key.bus_number,
        address: key.address,
        interface: endpoints.interface,
        error,
    };
    let claim_error = match handle.claim_interface(endpoints.interface) {
        Ok(()) => None,
        Err(first_error) => match handle.set_active_configuration(endpoints.configuration) {
            Ok(()) => match handle.claim_interface(endpoints.interface) {
                Ok(()) => None,
                Err(second_error) => Some(format!(
                    "claim interface failed: {first_error}; retry after set active configuration failed: {second_error}"
                )),
            },
            Err(configuration_error) => Some(format!(
                "claim interface failed: {first_error}; retry set active configuration failed: {configuration_error}"
            )),
        },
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
        return Err(claim_failure(details.join("; ")));
    }
    if endpoints.setting != 0
        && let Err(error) = handle.set_alternate_setting(endpoints.interface, endpoints.setting)
    {
        return Err(claim_failure(format!(
            "set alternate setting failed: {error}"
        )));
    }
    Ok(UsbtmcLink {
        transport: Box::new(RusbBulkTransport { handle }),
        bulk_in: endpoints.bulk_in,
        bulk_out: endpoints.bulk_out,
        b_tag: 0,
    })
}

fn identify_usbtmc_link(
    link: &mut UsbtmcLink,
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
            message: bounded_message(format!("{} discovery failed: {failure}", kind.name())),
        };
    }
    if attributed_devices == 0 && failures.is_empty() {
        return InstrumentDisplayState::Unreachable;
    }
    if failures.is_empty() {
        return InstrumentDisplayState::Failed {
            message: bounded_message(format!(
                "{} discovery failed: no matching Keysight instrument was enumerated",
                kind.name()
            )),
        };
    }
    let joined = failures
        .iter()
        .map(|failure| failure.to_string())
        .collect::<Vec<_>>()
        .join("; ");
    InstrumentDisplayState::Failed {
        message: bounded_message(format!("{} discovery failed: {joined}", kind.name())),
    }
}

#[derive(Default)]
struct DiscoveryAttributionCounts {
    enumerated_keysight_devices: usize,
    identified_wavegen_devices: usize,
    identified_scope_devices: usize,
    unattributed_failed_devices: usize,
}

fn resolve_discovery_attribution(
    counts: DiscoveryAttributionCounts,
    wavegen_missing: bool,
    scope_missing: bool,
    mut wavegen_failures: Vec<DiscoveryFailure>,
    mut scope_failures: Vec<DiscoveryFailure>,
    unattributed: Vec<DiscoveryFailure>,
) -> (Vec<DiscoveryFailure>, Vec<DiscoveryFailure>) {
    let missing_count = usize::from(wavegen_missing) + usize::from(scope_missing);
    if missing_count == 1 {
        let identified_as_other = if wavegen_missing {
            counts.identified_scope_devices
        } else {
            counts.identified_wavegen_devices
        };
        if counts.enumerated_keysight_devices
            == identified_as_other + counts.unattributed_failed_devices
        {
            if wavegen_missing {
                wavegen_failures.extend(unattributed);
            } else {
                scope_failures.extend(unattributed);
            }
        }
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
    wavegen: &mut WorkerInstrument,
    scope: &mut WorkerInstrument,
    allow_discovery: bool,
) -> DiscoveryDisplays {
    let mut displays = DiscoveryDisplays::default();
    if !allow_discovery {
        displays.wavegen = InstrumentDisplayState::Unreachable;
        displays.scope = InstrumentDisplayState::Unreachable;
        return displays;
    }
    if wavegen.link.is_some() && scope.link.is_some() {
        return displays;
    }
    let excluded: [Option<DiscoveredDeviceKey>; 2] = [wavegen.device_key, scope.device_key];
    let devices = match rusb::devices() {
        Ok(devices) => devices,
        Err(error) => {
            let failure = DiscoveryFailure::EnumerateFailed {
                error: error.to_string(),
            };
            displays.wavegen = discovery_display_for_missing(
                InstrumentKind::WaveformGenerator,
                allow_discovery,
                0,
                Some(&failure),
                &[],
            );
            displays.scope = discovery_display_for_missing(
                InstrumentKind::Oscilloscope,
                allow_discovery,
                0,
                Some(&failure),
                &[],
            );
            return displays;
        }
    };
    let mut enumerated_keysight_devices = 0usize;
    let mut identified_wavegen_devices = 0usize;
    let mut identified_scope_devices = 0usize;
    let mut unattributed_failed_devices = 0usize;
    let mut wavegen_failures: Vec<DiscoveryFailure> = Vec::new();
    let mut scope_failures: Vec<DiscoveryFailure> = Vec::new();
    let mut unattributed_failures: Vec<DiscoveryFailure> = Vec::new();
    let mut discovered_wavegen: Option<DiscoveredLink> = None;
    let mut discovered_scope: Option<DiscoveredLink> = None;
    for device in devices.iter() {
        let key = device_key(&device);
        if excluded.contains(&Some(key)) {
            continue;
        }
        let descriptor = match device.device_descriptor() {
            Ok(descriptor) => descriptor,
            Err(error) => {
                unattributed_failures.push(DiscoveryFailure::DescriptorFailed {
                    bus: key.bus_number,
                    address: key.address,
                    error: error.to_string(),
                });
                continue;
            }
        };
        if descriptor.vendor_id() != KEYSIGHT_USB_VID {
            continue;
        }
        enumerated_keysight_devices += 1;
        let mut link = match open_claimed_usbtmc_link(&device) {
            Ok(link) => link,
            Err(failure) => {
                unattributed_failed_devices += 1;
                unattributed_failures.push(failure);
                continue;
            }
        };
        let kind = match identify_usbtmc_link(&mut link, key) {
            Ok(kind) => kind,
            Err(failure) => {
                unattributed_failed_devices += 1;
                unattributed_failures.push(failure);
                continue;
            }
        };
        match kind {
            InstrumentKind::WaveformGenerator => identified_wavegen_devices += 1,
            InstrumentKind::Oscilloscope => identified_scope_devices += 1,
        }
        if let Err(failure) = assign_discovered_link(
            kind,
            Box::new(link),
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
    if wavegen.link.is_none()
        && let Some(discovered) = discovered_wavegen
    {
        wavegen.device_key = discovered.device_key;
        wavegen.link = Some(discovered.link);
    }
    if scope.link.is_none()
        && let Some(discovered) = discovered_scope
    {
        scope.device_key = discovered.device_key;
        scope.link = Some(discovered.link);
    }
    let (wavegen_failures, scope_failures) = resolve_discovery_attribution(
        DiscoveryAttributionCounts {
            enumerated_keysight_devices,
            identified_wavegen_devices,
            identified_scope_devices,
            unattributed_failed_devices,
        },
        wavegen.link.is_none(),
        scope.link.is_none(),
        wavegen_failures,
        scope_failures,
        unattributed_failures,
    );
    if wavegen.link.is_none() {
        displays.wavegen = discovery_display_for_missing(
            InstrumentKind::WaveformGenerator,
            allow_discovery,
            identified_wavegen_devices,
            None,
            &wavegen_failures,
        );
    }
    if scope.link.is_none() {
        displays.scope = discovery_display_for_missing(
            InstrumentKind::Oscilloscope,
            allow_discovery,
            identified_scope_devices,
            None,
            &scope_failures,
        );
    }
    displays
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
    let display = match kind {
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
    };
    OperationOutcome {
        display,
        snapshot: Some(snapshot),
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
    ) {
        if matches!(display, InstrumentDisplayState::Failed { .. }) && snapshot.is_none() {
            self.link = None;
            self.device_key = None;
        }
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

struct WorkerContext {
    wavegen: WorkerInstrument,
    scope: WorkerInstrument,
    allow_discovery: bool,
    commands: Receiver<BenchInstrumentCommand>,
    updates: SyncSender<BenchInstrumentsUpdate>,
    shared: Arc<Mutex<BenchInstrumentsUpdate>>,
    stop: Arc<AtomicBool>,
    displays_off_in_flight: Arc<AtomicBool>,
    displays_on_in_flight: Arc<AtomicBool>,
}

fn run_worker(context: WorkerContext) {
    let WorkerContext {
        mut wavegen,
        mut scope,
        allow_discovery,
        commands,
        updates,
        shared,
        stop,
        displays_off_in_flight,
        displays_on_in_flight,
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
    let mut wavegen_snapshot: Option<InstrumentSnapshot> = None;
    let mut scope_snapshot: Option<InstrumentSnapshot> = None;
    publish(
        &shared,
        &updates,
        BenchInstrumentsUpdate {
            wavegen_display: wavegen_display.clone(),
            scope_display: scope_display.clone(),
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
            BenchInstrumentCommand::SetDisplaysOff => {
                let discovery = ensure_both_links(&mut wavegen, &mut scope, allow_discovery);
                match wavegen.link.as_deref_mut() {
                    Some(link) => {
                        let outcome = apply_wavegen_displays(
                            link,
                            false,
                            &mut wavegen.captured_wavegen_display_on,
                        );
                        wavegen.drop_link_after_failed_outcome(&outcome.display, &outcome.snapshot);
                        wavegen_display = outcome.display;
                        wavegen_snapshot = outcome.snapshot;
                    }
                    None => {
                        wavegen_display = discovery.wavegen;
                        wavegen_snapshot = None;
                    }
                }
                match scope.link.as_deref_mut() {
                    Some(link) => {
                        let outcome = apply_scope_displays(
                            link,
                            false,
                            &mut scope.captured_waveform_intensity,
                            &mut scope.captured_labels_on,
                            &mut scope.captured_ch4_display_on,
                        );
                        scope.drop_link_after_failed_outcome(&outcome.display, &outcome.snapshot);
                        scope_display = outcome.display;
                        scope_snapshot = outcome.snapshot;
                    }
                    None => {
                        scope_display = discovery.scope;
                        scope_snapshot = None;
                    }
                }
            }
            BenchInstrumentCommand::SetDisplaysOn => {
                let discovery = ensure_both_links(&mut wavegen, &mut scope, allow_discovery);
                match wavegen.link.as_deref_mut() {
                    Some(link) => {
                        let outcome = apply_wavegen_displays(
                            link,
                            true,
                            &mut wavegen.captured_wavegen_display_on,
                        );
                        wavegen.drop_link_after_failed_outcome(&outcome.display, &outcome.snapshot);
                        wavegen_display = outcome.display;
                        wavegen_snapshot = outcome.snapshot;
                    }
                    None => {
                        wavegen_display = discovery.wavegen;
                        wavegen_snapshot = None;
                    }
                }
                match scope.link.as_deref_mut() {
                    Some(link) => {
                        let outcome = apply_scope_displays(
                            link,
                            true,
                            &mut scope.captured_waveform_intensity,
                            &mut scope.captured_labels_on,
                            &mut scope.captured_ch4_display_on,
                        );
                        scope.drop_link_after_failed_outcome(&outcome.display, &outcome.snapshot);
                        scope_display = outcome.display;
                        scope_snapshot = outcome.snapshot;
                    }
                    None => {
                        scope_display = discovery.scope;
                        scope_snapshot = None;
                    }
                }
            }
            BenchInstrumentCommand::QueryState => {
                let discovery = ensure_both_links(&mut wavegen, &mut scope, allow_discovery);
                match wavegen.link.as_deref_mut() {
                    Some(link) => {
                        let outcome = query_instrument(
                            link,
                            InstrumentKind::WaveformGenerator,
                            &wavegen_display,
                        );
                        wavegen.drop_link_after_failed_outcome(&outcome.display, &outcome.snapshot);
                        wavegen_display = outcome.display;
                        wavegen_snapshot = outcome.snapshot;
                    }
                    None => {
                        wavegen_display = discovery.wavegen;
                        wavegen_snapshot = None;
                    }
                }
                match scope.link.as_deref_mut() {
                    Some(link) => {
                        let outcome =
                            query_instrument(link, InstrumentKind::Oscilloscope, &scope_display);
                        scope.drop_link_after_failed_outcome(&outcome.display, &outcome.snapshot);
                        scope_display = outcome.display;
                        scope_snapshot = outcome.snapshot;
                    }
                    None => {
                        scope_display = discovery.scope;
                        scope_snapshot = None;
                    }
                }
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
        }
        match command {
            BenchInstrumentCommand::SetDisplaysOff => {
                displays_off_in_flight.store(false, Ordering::SeqCst);
            }
            BenchInstrumentCommand::SetDisplaysOn => {
                displays_on_in_flight.store(false, Ordering::SeqCst);
            }
            BenchInstrumentCommand::QueryState | BenchInstrumentCommand::SeedCaptures(_) => {}
        }
        publish(
            &shared,
            &updates,
            BenchInstrumentsUpdate {
                wavegen_display: wavegen_display.clone(),
                scope_display: scope_display.clone(),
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
    displays_off_in_flight: Arc<AtomicBool>,
    displays_on_in_flight: Arc<AtomicBool>,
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
        )
    }

    fn new_with_discovered_links(
        wavegen_link: Option<DiscoveredLink>,
        scope_link: Option<DiscoveredLink>,
        allow_discovery: bool,
        spawn_worker: bool,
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
            wavegen_snapshot: None,
            scope_snapshot: None,
            updated_unix_ms: now_unix_ms(),
            captured: CapturedDisplaySettings::default(),
        };
        let state = Arc::new(Mutex::new(initial));
        let stop = Arc::new(AtomicBool::new(false));
        let displays_off_in_flight = Arc::new(AtomicBool::new(false));
        let displays_on_in_flight = Arc::new(AtomicBool::new(false));
        let (command_sender, command_receiver) = sync_channel(COMMAND_CHANNEL_CAPACITY);
        let (update_sender, update_receiver) = sync_channel(UPDATE_CHANNEL_CAPACITY);
        let worker_state = Arc::clone(&state);
        let worker_stop = Arc::clone(&stop);
        let worker_displays_off_in_flight = Arc::clone(&displays_off_in_flight);
        let worker_displays_on_in_flight = Arc::clone(&displays_on_in_flight);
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
                        wavegen: wavegen_worker,
                        scope: scope_worker,
                        allow_discovery,
                        commands: command_receiver,
                        updates: update_sender,
                        shared: worker_state,
                        stop: worker_stop,
                        displays_off_in_flight: worker_displays_off_in_flight,
                        displays_on_in_flight: worker_displays_on_in_flight,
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
                displays_off_in_flight,
                displays_on_in_flight,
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
            self.displays_off_in_flight.store(false, Ordering::SeqCst);
            self.displays_on_in_flight.store(false, Ordering::SeqCst);
            let message = "bench instruments worker is not running".to_owned();
            self.record_send_failure(&message);
            return Err(InstrumentError::WorkerUnavailable { message });
        }
        let in_flight = match command {
            BenchInstrumentCommand::SetDisplaysOff => Some(&self.displays_off_in_flight),
            BenchInstrumentCommand::SetDisplaysOn => Some(&self.displays_on_in_flight),
            BenchInstrumentCommand::QueryState | BenchInstrumentCommand::SeedCaptures(_) => None,
        };
        if let Some(flag) = in_flight
            && flag.swap(true, Ordering::SeqCst)
        {
            return Ok(());
        }
        let clear_in_flight = |flag: &Option<&Arc<AtomicBool>>| {
            if let Some(flag) = flag {
                flag.store(false, Ordering::SeqCst);
            }
        };
        let Some(sender) = self.commands.as_ref() else {
            clear_in_flight(&in_flight);
            let message = "bench instruments worker is stopped".to_owned();
            self.record_send_failure(&message);
            return Err(InstrumentError::WorkerUnavailable { message });
        };
        match sender.try_send(command) {
            Ok(()) => Ok(()),
            Err(error) => {
                clear_in_flight(&in_flight);
                let message = format!("bench instruments command queue unavailable: {error}");
                let display_command = matches!(
                    command,
                    BenchInstrumentCommand::SetDisplaysOff | BenchInstrumentCommand::SetDisplaysOn
                );
                if display_command {
                    self.record_send_failure(&message);
                }
                Err(InstrumentError::WorkerUnavailable { message })
            }
        }
    }

    pub fn set_displays_off(&self) -> Result<(), InstrumentError> {
        self.send(BenchInstrumentCommand::SetDisplaysOff)
    }

    pub fn set_displays_on(&self) -> Result<(), InstrumentError> {
        self.send(BenchInstrumentCommand::SetDisplaysOn)
    }

    pub fn query_state(&self) -> Result<(), InstrumentError> {
        self.send(BenchInstrumentCommand::QueryState)
    }

    pub fn seed_captures(&self, captured: CapturedDisplaySettings) -> Result<(), InstrumentError> {
        self.send(BenchInstrumentCommand::SeedCaptures(captured))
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

        let (mut absent, _absent_updates) =
            BenchInstruments::new_with_discovered_links(None, None, false, false);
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
            "Recording blocked: bench displays not verified (wavegen dark confirmed; scope unknown)"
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
            "open USB device on bus 1 address 3 failed: boom"
        );
        assert_eq!(
            DiscoveryFailure::NoUsbtmcEndpoints { bus: 1, address: 3 }.to_string(),
            "no USBTMC endpoints on bus 1 address 3"
        );
        assert_eq!(
            DiscoveryFailure::ClaimFailed {
                bus: 1,
                address: 3,
                interface: 0,
                error: "Entity not found".to_owned(),
            }
            .to_string(),
            "claim interface 0 on bus 1 address 3: Entity not found"
        );
        assert_eq!(
            DiscoveryFailure::IdentifyQueryFailed {
                bus: 2,
                address: 5,
                error: "USBTMC bulk-in transfer failed: timeout".to_owned(),
            }
            .to_string(),
            "identify USBTMC device on bus 2 address 5 failed: USBTMC bulk-in transfer failed: timeout"
        );
        assert_eq!(
            DiscoveryFailure::IdentityMismatch {
                bus: 1,
                address: 3,
                expected: "33521A MY50002254".to_owned(),
                got: "other".to_owned(),
            }
            .to_string(),
            "identity mismatch on bus 1 address 3: expected 33521A MY50002254, got other"
        );
        assert_eq!(
            InstrumentError::Discovery(DiscoveryFailure::NoUsbtmcEndpoints { bus: 1, address: 3 })
                .to_string(),
            "no USBTMC endpoints on bus 1 address 3"
        );
        assert_eq!(
            DiscoveryFailure::DescriptorFailed {
                bus: 1,
                address: 3,
                error: "boom".to_owned()
            }
            .to_string(),
            "read USB descriptor on bus 1 address 3 failed: boom"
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
                message: "waveform generator discovery failed: claim interface 0 on bus 1 address 3: Entity not found".to_owned(),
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
                message: "oscilloscope discovery failed: USB device enumeration failed: boom"
                    .to_owned(),
            }
        );
        assert_eq!(
            discovery_display_for_missing(InstrumentKind::Oscilloscope, true, 1, None, &[]),
            InstrumentDisplayState::Failed {
                message:
                    "oscilloscope discovery failed: no matching Keysight instrument was enumerated"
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
            DiscoveryAttributionCounts {
                enumerated_keysight_devices: 1,
                identified_wavegen_devices: 1,
                identified_scope_devices: 0,
                unattributed_failed_devices: 0,
            },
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
                message: "waveform generator discovery failed: claim interface 0 on bus 1 address 3: Entity not found".to_owned(),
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
    fn discovery_attribution_attaches_unattributed_only_to_sole_missing_kind() {
        let claim_failure = DiscoveryFailure::ClaimFailed {
            bus: 1,
            address: 7,
            interface: 0,
            error: "Entity not found".to_owned(),
        };
        let (wavegen_failures, scope_failures) = resolve_discovery_attribution(
            DiscoveryAttributionCounts {
                enumerated_keysight_devices: 1,
                identified_wavegen_devices: 0,
                identified_scope_devices: 0,
                unattributed_failed_devices: 1,
            },
            false,
            true,
            Vec::new(),
            Vec::new(),
            vec![claim_failure.clone()],
        );
        assert!(wavegen_failures.is_empty());
        assert_eq!(scope_failures, vec![claim_failure.clone()]);
        let (wavegen_failures, scope_failures) = resolve_discovery_attribution(
            DiscoveryAttributionCounts {
                enumerated_keysight_devices: 1,
                identified_wavegen_devices: 0,
                identified_scope_devices: 0,
                unattributed_failed_devices: 1,
            },
            true,
            true,
            Vec::new(),
            Vec::new(),
            vec![claim_failure],
        );
        assert!(wavegen_failures.is_empty());
        assert!(scope_failures.is_empty());
        let mismatch = DiscoveryFailure::IdentityMismatch {
            bus: 1,
            address: 9,
            expected: "33521A MY50002254 or DSO-X 2024A MY51290250".to_owned(),
            got: "other".to_owned(),
        };
        let (wavegen_failures, scope_failures) = resolve_discovery_attribution(
            DiscoveryAttributionCounts {
                enumerated_keysight_devices: 2,
                identified_wavegen_devices: 0,
                identified_scope_devices: 1,
                unattributed_failed_devices: 1,
            },
            true,
            false,
            Vec::new(),
            Vec::new(),
            vec![mismatch.clone()],
        );
        assert!(scope_failures.is_empty());
        assert_eq!(wavegen_failures, vec![mismatch]);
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
        let error = identify_usbtmc_link(&mut link, key).expect_err("unknown identity");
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
}
