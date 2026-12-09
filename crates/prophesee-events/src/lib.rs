use std::{
    collections::{BTreeMap, HashMap},
    env,
    fs::{self, File, Metadata, OpenOptions},
    io::{self, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::SystemTime,
};

use mcap::{
    parse_record,
    records::Record,
    sans_io::{LinearReadEvent, LinearReader, LinearReaderOptions},
};
use native_stream_types::{MAX_NATIVE_BATCH_EVENTS, NativeEvent, NativeTrigger};
use sha2::{Digest, Sha256};

pub mod analysis;
pub mod calibration;
pub mod importer;
mod kymograph;
mod observation_scan;
pub mod provenance;
pub mod raw_evt3;
pub mod replay_index;
mod rrd_output;
pub mod signals;
pub mod signals_view;
pub mod viewer_control;
mod visuals;
pub use capture_protocol_core::wire;

use observation_scan::{BatchCache, BatchKind, BatchSummary, ScanVisitor, payload_may_intersect};

pub mod child_progress {
    pub const PREFIX: &str = "PCAP_EVENT_PROGRESS";
    pub const ENVIRONMENT: &str = "PROPHESEE_EVENTS_PROGRESS";
    pub const SOURCE_VIEWER_PREFIX: &str = "PCAP_EVENT_SOURCE_VIEWER\t";
    pub const VIEWER_READY_PREFIX: &str = "PCAP_EVENT_VIEWER_READY\t";
    pub const LIVE_DATA_LINE: &str = "PCAP_EVENT_LIVE_DATA";

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum ProgressStage {
        Validate,
        Export,
        Analyze,
        Spatial,
        Finalize,
    }

    impl ProgressStage {
        pub const ALL: [Self; 5] = [
            Self::Validate,
            Self::Export,
            Self::Analyze,
            Self::Spatial,
            Self::Finalize,
        ];

        pub fn as_str(self) -> &'static str {
            match self {
                Self::Validate => "validate",
                Self::Export => "export",
                Self::Analyze => "analyze",
                Self::Spatial => "spatial",
                Self::Finalize => "finalize",
            }
        }

        pub fn parse(token: &str) -> Option<Self> {
            Self::ALL.into_iter().find(|stage| stage.as_str() == token)
        }
    }

    pub fn progress_line(stage: ProgressStage, completed_bytes: u64, total_bytes: u64) -> String {
        format!(
            "{PREFIX}\t{}\t{completed_bytes}\t{total_bytes}",
            stage.as_str()
        )
    }

    pub fn parse_progress_line(line: &str) -> Option<(ProgressStage, u64, u64)> {
        let mut fields = line.split('\t');
        if fields.next()? != PREFIX {
            return None;
        }
        let stage = ProgressStage::parse(fields.next()?)?;
        let completed_bytes = fields.next()?.parse().ok()?;
        let total_bytes = fields.next()?.parse().ok()?;
        if fields.next().is_some() {
            return None;
        }
        Some((stage, completed_bytes, total_bytes))
    }
}

const MAX_MCAP_RECORD_BYTES: usize = 8 * 1024 * 1024;
const MAX_MCAP_READ_REQUEST_BYTES: usize = MAX_MCAP_RECORD_BYTES + 64;
const PROGRESS_INTERVAL_BYTES: u64 = 1024 * 1024;
const MAX_DEFINITION_BYTES: usize = 256 * 1024;
const MAX_RECORDING_CONFIGURATION_FIELDS: usize = 32;
const MAX_RECORDING_CONFIGURATION_TEXT_BYTES: usize = 4096;
const MAX_RECORDING_CONFIGURATION_BYTES: usize = 256 * 1024;
const MAX_RECORDING_CONFIGURATION_ATTACHMENT_BYTES: usize = 4 * 1024 * 1024;
const MAX_COMPLETION_ERROR_BYTES: usize = 32 * 1024;
const RECORDING_PROVENANCE_KEYS: [&str; 7] = [
    "configuration_state_status",
    "configuration_state_sha256",
    "configuration_state_missing_reason",
    "configuration_acknowledged_application_status",
    "device_capabilities_status",
    "device_capabilities_sha256",
    "device_capabilities_missing_reason",
];
const LEGACY_RECORDING_PROVENANCE_KEYS: [&str; 7] = [
    "configuration_state_status",
    "configuration_state_sha256",
    "configuration_acknowledged_application_status",
    "configuration_acknowledged_application_sha256",
    "configuration_acknowledged_application_request_id",
    "device_capabilities_status",
    "device_capabilities_sha256",
];
const LEGACY_RECORDING_PROVENANCE_BASE_KEYS: [&str; 5] = [
    "configuration_state_status",
    "configuration_state_sha256",
    "configuration_acknowledged_application_status",
    "device_capabilities_status",
    "device_capabilities_sha256",
];
const MAX_CHANNELS: usize = u16::MAX as usize;
const MAX_SCHEMAS: usize = u16::MAX as usize;
const MAX_ZSTD_WINDOW_BYTES: u64 = 1 << 27;
use native_stream_types::mcap_contract::{EVENT_CHANNEL, MESSAGE_ENCODING, TRIGGER_CHANNEL};

const EVENT_SCHEMA_NAME: &str = EVENT_CHANNEL.schema_name;
const TRIGGER_SCHEMA_NAME: &str = TRIGGER_CHANNEL.schema_name;
const EVENT_SCHEMA_DATA: &[u8] = EVENT_CHANNEL.schema;
const TRIGGER_SCHEMA_DATA: &[u8] = TRIGGER_CHANNEL.schema;
const INCOMPLETE_MARKER: &str = "INCOMPLETE.txt";
const EVENT_DTYPE: &str = "[('t', '<u8'), ('x', '<u2'), ('y', '<u2'), ('on', '|b1')]";
const TRIGGER_DTYPE: &str = "[('t', '<u8'), ('ids', '|u1'), ('rising', '|b1')]";

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn handle_interrupt(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::SeqCst);
}

#[cfg(unix)]
struct InterruptGuard {
    previous: libc::sighandler_t,
}

#[cfg(unix)]
impl InterruptGuard {
    fn install() -> Result<Self, String> {
        INTERRUPTED.store(false, Ordering::SeqCst);
        let previous = unsafe {
            libc::signal(
                libc::SIGINT,
                handle_interrupt as *const () as libc::sighandler_t,
            )
        };
        if previous == libc::SIG_ERR {
            return Err("cannot install Ctrl-C cleanup handler".into());
        }
        Ok(Self { previous })
    }
}

#[cfg(unix)]
impl Drop for InterruptGuard {
    fn drop(&mut self) {
        unsafe {
            libc::signal(libc::SIGINT, self.previous);
        }
    }
}

#[cfg(not(unix))]
struct InterruptGuard;

#[cfg(not(unix))]
impl InterruptGuard {
    fn install() -> Result<Self, String> {
        INTERRUPTED.store(false, Ordering::SeqCst);
        Ok(Self)
    }
}

fn check_interrupted() -> Result<(), String> {
    if INTERRUPTED.load(Ordering::SeqCst) {
        Err("export cancelled by Ctrl-C; incomplete output will be removed".into())
    } else {
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct TimeStats {
    count: u64,
    first_us: Option<u64>,
    last_us: Option<u64>,
}

impl TimeStats {
    fn add(&mut self, timestamp_us: u64) -> Result<(), String> {
        self.count = self
            .count
            .checked_add(1)
            .ok_or_else(|| "record count exceeds uint64".to_string())?;
        if self.first_us.is_none() {
            self.first_us = Some(timestamp_us);
        }
        self.last_us = Some(timestamp_us);
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SnapshotEvidence {
    status: String,
    sha256: Option<String>,
    missing_reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProvenanceAttachment {
    sha256: String,
    media_type: String,
    size: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RecordingProvenance {
    configuration_state: SnapshotEvidence,
    device_capabilities: SnapshotEvidence,
    configuration_acknowledged_application_status: String,
    declaration: String,
}

impl RecordingProvenance {
    fn legacy_unknown() -> Self {
        let unknown = SnapshotEvidence {
            status: "legacy_unknown".into(),
            sha256: None,
            missing_reason: None,
        };
        Self {
            configuration_state: unknown.clone(),
            device_capabilities: unknown,
            configuration_acknowledged_application_status: "legacy_unknown".into(),
            declaration: "legacy_unknown".into(),
        }
    }
}

impl Default for RecordingProvenance {
    fn default() -> Self {
        Self::legacy_unknown()
    }
}

fn provenance_attachment(
    name: &str,
    media_type: &str,
    data: &[u8],
) -> Result<ProvenanceAttachment, String> {
    if media_type != "application/x-flatbuffers" {
        return Err(format!(
            "MCAP {name} attachment has an unsupported media type"
        ));
    }
    let envelope = attachment_envelope(data, name)?;
    let payload_valid = if name == "configuration-state.pcapmsg" {
        envelope.payload_type() == wire::Payload::ConfigurationState
            && envelope.payload_as_configuration_state().is_some()
    } else {
        envelope.payload_type() == wire::Payload::DeviceCapabilities
            && envelope.payload_as_device_capabilities().is_some()
    };
    if !payload_valid {
        return Err(format!(
            "MCAP {name} has an incompatible FlatBuffer payload"
        ));
    }
    let digest: [u8; 32] = Sha256::digest(data).into();
    Ok(ProvenanceAttachment {
        sha256: hex_digest(&digest),
        media_type: media_type.to_owned(),
        size: data.len(),
    })
}

fn validate_recording_provenance(
    metadata: Option<&BTreeMap<String, String>>,
    configuration_attachment: Option<&ProvenanceAttachment>,
    capabilities_attachment: Option<&ProvenanceAttachment>,
) -> Result<RecordingProvenance, String> {
    let Some(metadata) = metadata else {
        if configuration_attachment.is_some() || capabilities_attachment.is_some() {
            return Err("MCAP provenance attachments have no metadata declaration".into());
        }
        return Ok(RecordingProvenance::legacy_unknown());
    };
    let declared = RECORDING_PROVENANCE_KEYS
        .iter()
        .chain(LEGACY_RECORDING_PROVENANCE_KEYS.iter())
        .any(|key| metadata.contains_key(*key));
    if !declared {
        if configuration_attachment.is_some() || capabilities_attachment.is_some() {
            return Err("MCAP provenance attachments have no metadata declaration".into());
        }
        return Ok(RecordingProvenance::legacy_unknown());
    }
    let complete = RECORDING_PROVENANCE_KEYS
        .iter()
        .all(|key| metadata.contains_key(*key));
    if !complete
        && LEGACY_RECORDING_PROVENANCE_BASE_KEYS
            .iter()
            .any(|key| !metadata.contains_key(*key))
    {
        return Err("MCAP recording provenance metadata is incomplete".into());
    }
    let declaration = if complete {
        "complete"
    } else {
        "legacy_partial"
    };

    fn snapshot(
        label: &str,
        status: &str,
        sha256: &str,
        missing_reason: Option<&str>,
        complete: bool,
        attachment: Option<&ProvenanceAttachment>,
    ) -> Result<SnapshotEvidence, String> {
        if status != "available" && status != "unavailable" {
            return Err(format!("MCAP {label} provenance has an invalid status"));
        }
        let expected_reason = if status == "available" {
            "not_applicable"
        } else {
            "not_available_at_recording_start"
        };
        let missing_reason = missing_reason.unwrap_or("not_declared");
        if complete && missing_reason != expected_reason {
            return Err(format!(
                "MCAP {label} provenance has an invalid missing reason"
            ));
        }
        if !complete && missing_reason != expected_reason && missing_reason != "not_declared" {
            return Err(format!(
                "MCAP {label} provenance has an invalid missing reason"
            ));
        }
        if status == "available" {
            if sha256.len() != 64
                || !sha256
                    .bytes()
                    .all(|value| value.is_ascii_digit() || (b'a'..=b'f').contains(&value))
            {
                return Err(format!("MCAP {label} provenance has a malformed SHA-256"));
            }
            let attachment = attachment
                .ok_or_else(|| format!("MCAP {label} provenance is missing its attachment"))?;
            if attachment.media_type != "application/x-flatbuffers"
                || attachment.size > MAX_RECORDING_CONFIGURATION_ATTACHMENT_BYTES
            {
                return Err(format!("MCAP {label} provenance attachment is invalid"));
            }
            if attachment.sha256 != sha256 {
                return Err(format!(
                    "MCAP {label} provenance SHA-256 does not match its attachment"
                ));
            }
            return Ok(SnapshotEvidence {
                status: status.into(),
                sha256: Some(sha256.into()),
                missing_reason: Some(missing_reason.into()),
            });
        }
        if sha256 != "unavailable" {
            return Err(format!(
                "MCAP {label} unavailable provenance is inconsistent"
            ));
        }
        if attachment.is_some() {
            return Err(format!(
                "MCAP {label} unavailable provenance has an attachment"
            ));
        }
        Ok(SnapshotEvidence {
            status: status.into(),
            sha256: None,
            missing_reason: Some(missing_reason.into()),
        })
    }

    let value = |key: &str| {
        metadata
            .get(key)
            .map(String::as_str)
            .ok_or_else(|| format!("MCAP recording provenance is missing {key}"))
    };
    let reason = |key: &str| metadata.get(key).map(String::as_str);
    let configuration_state = snapshot(
        "configuration state",
        value("configuration_state_status")?,
        value("configuration_state_sha256")?,
        reason("configuration_state_missing_reason"),
        complete,
        configuration_attachment,
    )?;
    let device_capabilities = snapshot(
        "device capabilities",
        value("device_capabilities_status")?,
        value("device_capabilities_sha256")?,
        reason("device_capabilities_missing_reason"),
        complete,
        capabilities_attachment,
    )?;
    let acknowledged_status = value("configuration_acknowledged_application_status")?;
    if acknowledged_status != "available" && acknowledged_status != "unavailable" {
        return Err("MCAP acknowledged-application provenance has an invalid status".into());
    }
    if configuration_state.status == "unavailable" && acknowledged_status != "unavailable" {
        return Err("MCAP acknowledged-application provenance lacks configuration state".into());
    }
    Ok(RecordingProvenance {
        configuration_state,
        device_capabilities,
        configuration_acknowledged_application_status: acknowledged_status.into(),
        declaration: declaration.into(),
    })
}

fn optional_json_string(value: Option<&str>) -> String {
    value.map_or_else(|| "null".into(), |value| format!("\"{value}\""))
}

fn recording_provenance_json(provenance: &RecordingProvenance) -> String {
    let configuration = &provenance.configuration_state;
    let capabilities = &provenance.device_capabilities;
    format!(
        concat!(
            "{{\"declaration\":\"{}\",",
            "\"configuration_state\":{{\"status\":\"{}\",\"sha256\":{},\"missing_reason\":{}}},",
            "\"configuration_acknowledged_application_status\":\"{}\",",
            "\"device_capabilities\":{{\"status\":\"{}\",\"sha256\":{},\"missing_reason\":{}}}}}"
        ),
        provenance.declaration,
        configuration.status,
        optional_json_string(configuration.sha256.as_deref()),
        optional_json_string(configuration.missing_reason.as_deref()),
        provenance.configuration_acknowledged_application_status,
        capabilities.status,
        optional_json_string(capabilities.sha256.as_deref()),
        optional_json_string(capabilities.missing_reason.as_deref()),
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CompletionAttachment {
    total_events: u64,
    elapsed_seconds_bits: u64,
    error: String,
    sha256: String,
    crc: ChecksumStatus,
}

impl CompletionAttachment {
    fn decode(media_type: &str, data: &[u8], crc: u32) -> Result<Self, String> {
        if media_type != "application/x-flatbuffers" {
            return Err("MCAP completion.pcapmsg attachment has an unsupported media type".into());
        }
        let envelope = attachment_envelope(data, "completion.pcapmsg")?;
        if envelope.payload_type() != wire::Payload::SessionFinished {
            return Err("MCAP completion.pcapmsg payload is not SessionFinished".into());
        }
        let finished = envelope.payload_as_session_finished().ok_or_else(|| {
            "MCAP completion.pcapmsg SessionFinished payload is missing".to_owned()
        })?;
        let error = finished.error().unwrap_or("");
        if error.len() > MAX_COMPLETION_ERROR_BYTES {
            return Err("MCAP completion.pcapmsg error exceeds the 32 KiB text limit".into());
        }
        let elapsed = finished.elapsed_seconds();
        if !elapsed.is_finite() || elapsed < 0.0 {
            return Err(format!(
                "MCAP completion.pcapmsg elapsed_seconds must be finite and nonnegative; declared_events={}; acquisition_error={error:?}",
                finished.total_events()
            ));
        }
        Ok(Self {
            total_events: finished.total_events(),
            elapsed_seconds_bits: elapsed.to_bits(),
            error: error.to_owned(),
            sha256: hex_digest(&Sha256::digest(data).into()),
            crc: if crc == 0 {
                ChecksumStatus::Absent
            } else {
                ChecksumStatus::Verified
            },
        })
    }

    fn description(&self) -> String {
        format!(
            "declared_events={}; elapsed_seconds={}; acquisition_error={:?}; sha256={}; attachment_crc={}",
            self.total_events,
            f64::from_bits(self.elapsed_seconds_bits),
            self.error,
            self.sha256,
            self.crc.label()
        )
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum RecordingCompletion {
    #[default]
    LegacyUnknown,
    Verified(CompletionAttachment),
}

impl RecordingCompletion {
    fn status(&self) -> &'static str {
        match self {
            Self::LegacyUnknown => "legacy_unknown",
            Self::Verified(_) => "verified",
        }
    }

    fn validate(
        attachment: Option<CompletionAttachment>,
        events: u64,
        triggers: u64,
    ) -> Result<Self, String> {
        let Some(attachment) = attachment else {
            return Ok(Self::LegacyUnknown);
        };
        if !attachment.error.is_empty() || attachment.total_events != events {
            return Err(format!(
                "MCAP completion.pcapmsg reports an incomplete recording: {}; observed_events={events}; observed_triggers={triggers}; event_count_match={}",
                attachment.description(),
                attachment.total_events == events
            ));
        }
        Ok(Self::Verified(attachment))
    }

    fn description(&self) -> String {
        match self {
            Self::LegacyUnknown => "recording_completion.status=legacy_unknown; completion.pcapmsg is missing; acquisition completion and declared event count are unknown".into(),
            Self::Verified(attachment) => format!(
                "recording_completion.status=verified; {}; event count matches decoded records; completion does not declare a trigger count",
                attachment.description()
            ),
        }
    }

    fn json(&self) -> String {
        match self {
            Self::LegacyUnknown => concat!(
                "{\"status\":\"legacy_unknown\",\"missing_reason\":\"missing_completion_attachment\",",
                "\"declared_events\":null,\"elapsed_seconds\":null,\"error\":null,\"sha256\":null,\"attachment_crc\":null,",
                "\"trigger_count_status\":\"not_declared_by_completion\"}"
            ).into(),
            Self::Verified(attachment) => format!(
                concat!(
                    "{{\"status\":\"verified\",\"missing_reason\":null,\"declared_events\":\"{}\",",
                    "\"elapsed_seconds\":{},\"error\":null,\"sha256\":\"{}\",\"attachment_crc\":\"{}\",",
                    "\"trigger_count_status\":\"not_declared_by_completion\"}}"
                ),
                attachment.total_events,
                f64::from_bits(attachment.elapsed_seconds_bits),
                attachment.sha256,
                attachment.crc.label()
            ),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct RecordingStats {
    events: TimeStats,
    triggers: TimeStats,
    schemas: u64,
    channels: u64,
    geometry: Option<DeviceGeometry>,
    device_attachment_crc: Option<ChecksumStatus>,
    data_section_crc: Option<ChecksumStatus>,
    summary_section_crc: Option<ChecksumStatus>,
    recording_provenance: RecordingProvenance,
    recording_completion: RecordingCompletion,
    stored_provenance: provenance::StoredProvenance,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DeviceGeometry {
    width: u32,
    height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChecksumStatus {
    Absent,
    Verified,
}

impl ChecksumStatus {
    fn label(self) -> &'static str {
        match self {
            Self::Absent => "absent_zero_crc",
            Self::Verified => "verified_nonzero_crc",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ScanResult {
    stats: RecordingStats,
    source_sha256: [u8; 32],
    context: ScanContext,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ScanContext {
    geometry: Option<DeviceGeometry>,
    event_channel_declared: bool,
    trigger_channel_declared: bool,
}

#[derive(Clone, Copy)]
enum SensorRecord {
    Event(NativeEvent),
    Trigger(NativeTrigger),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SchemaInfo {
    name: String,
    encoding: String,
    data: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ChannelInfo {
    schema_id: u16,
    topic: String,
    message_encoding: String,
    metadata: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum McapPhase {
    AwaitingHeader,
    Data,
    DataEnd,
    Footer,
}

struct McapState {
    phase: McapPhase,
    record_count: u64,
    definition_bytes: usize,
    schemas: HashMap<u16, SchemaInfo>,
    channels: HashMap<u16, ChannelInfo>,
    event_channel: Option<u16>,
    trigger_channel: Option<u16>,
    device_geometry: Option<DeviceGeometry>,
    device_attachment_crc: Option<ChecksumStatus>,
    data_section_crc: Option<ChecksumStatus>,
    summary_section_crc: Option<ChecksumStatus>,
    recording_configuration_metadata: Option<BTreeMap<String, String>>,
    configuration_state_attachment: Option<ProvenanceAttachment>,
    device_capabilities_attachment: Option<ProvenanceAttachment>,
    completion_attachment: Option<CompletionAttachment>,
    sensor_message_seen: bool,
    last_event_us: Option<u64>,
    last_trigger_us: Option<u64>,
    stats: RecordingStats,
    stored_provenance: provenance::StoredProvenance,
}

impl McapState {
    fn new() -> Self {
        Self {
            phase: McapPhase::AwaitingHeader,
            record_count: 0,
            definition_bytes: 0,
            schemas: HashMap::new(),
            channels: HashMap::new(),
            event_channel: None,
            trigger_channel: None,
            device_geometry: None,
            device_attachment_crc: None,
            data_section_crc: None,
            summary_section_crc: None,
            recording_configuration_metadata: None,
            configuration_state_attachment: None,
            device_capabilities_attachment: None,
            completion_attachment: None,
            sensor_message_seen: false,
            last_event_us: None,
            last_trigger_us: None,
            stats: RecordingStats::default(),
            stored_provenance: provenance::StoredProvenance::default(),
        }
    }

    fn accept<V>(
        &mut self,
        opcode: u8,
        data: &[u8],
        visitor: &mut V,
        cache: Option<&mut BatchCache>,
    ) -> Result<(), String>
    where
        V: ScanVisitor,
    {
        self.record_count = self
            .record_count
            .checked_add(1)
            .ok_or_else(|| "MCAP record count exceeds uint64".to_string())?;
        let record =
            match provenance::bounded_metadata(opcode, data).map_err(|error| error.to_string())? {
                Some(metadata) => Record::Metadata(metadata),
                None => parse_record(opcode, data)
                    .map_err(|error| format!("invalid MCAP record 0x{opcode:02x}: {error}"))?,
            };
        match record {
            Record::Header(_) => {
                if self.phase != McapPhase::AwaitingHeader || self.record_count != 1 {
                    return Err("MCAP header is duplicated or is not the first record".into());
                }
                self.phase = McapPhase::Data;
            }
            Record::Schema { header, data } => {
                if !matches!(self.phase, McapPhase::Data | McapPhase::DataEnd) || header.id == 0 {
                    return Err("MCAP schema has an invalid position or zero ID".into());
                }
                let info = SchemaInfo {
                    name: header.name,
                    encoding: header.encoding,
                    data: data.to_vec(),
                };
                self.register_schema(header.id, info)?;
            }
            Record::Channel(channel) => {
                if !matches!(self.phase, McapPhase::Data | McapPhase::DataEnd) || channel.id == 0 {
                    return Err("MCAP channel has an invalid position or zero ID".into());
                }
                let info = ChannelInfo {
                    schema_id: channel.schema_id,
                    topic: channel.topic,
                    message_encoding: channel.message_encoding,
                    metadata: channel.metadata,
                };
                self.register_channel(channel.id, info)?;
            }
            Record::Message { header, data } => {
                if self.phase != McapPhase::Data {
                    return Err("MCAP message occurs outside the data section".into());
                }
                self.sensor_message_seen = true;
                self.accept_message(header.channel_id, &data, visitor, cache)?;
            }
            Record::DataEnd(end) => {
                if self.phase != McapPhase::Data {
                    return Err("MCAP data-end record has an invalid position".into());
                }
                self.data_section_crc = Some(if end.data_section_crc == 0 {
                    ChecksumStatus::Absent
                } else {
                    ChecksumStatus::Verified
                });
                self.phase = McapPhase::DataEnd;
            }
            Record::Footer(footer) => {
                if self.phase != McapPhase::DataEnd {
                    return Err("MCAP footer has an invalid position".into());
                }
                self.summary_section_crc = Some(if footer.summary_crc == 0 {
                    ChecksumStatus::Absent
                } else {
                    ChecksumStatus::Verified
                });
                self.phase = McapPhase::Footer;
            }
            Record::Attachment { header, data, crc } => {
                if self.phase != McapPhase::Data {
                    return Err("MCAP attachment has an invalid position".into());
                }
                if header.name == "completion.pcapmsg" {
                    let decoded = CompletionAttachment::decode(&header.media_type, &data, crc);
                    if let Some(previous) = &self.completion_attachment {
                        let incoming = decoded
                            .map_or_else(|error| error, |attachment| attachment.description());
                        return Err(format!(
                            "MCAP contains multiple completion.pcapmsg attachments; first: {}; duplicate: {incoming}",
                            previous.description()
                        ));
                    }
                    self.completion_attachment = Some(decoded?);
                } else if header.name == "configuration-state.pcapmsg" {
                    if self.configuration_state_attachment.is_some() {
                        return Err(
                            "MCAP contains multiple configuration-state.pcapmsg attachments".into(),
                        );
                    }
                    self.configuration_state_attachment = Some(provenance_attachment(
                        "configuration-state.pcapmsg",
                        &header.media_type,
                        &data,
                    )?);
                    if visitor.retain_configuration_packets() {
                        self.stored_provenance.configuration_state_packet = Some(data.to_vec());
                    }
                } else if header.name == "device-capabilities.pcapmsg" {
                    if self.device_capabilities_attachment.is_some() {
                        return Err(
                            "MCAP contains multiple device-capabilities.pcapmsg attachments".into(),
                        );
                    }
                    self.device_capabilities_attachment = Some(provenance_attachment(
                        "device-capabilities.pcapmsg",
                        &header.media_type,
                        &data,
                    )?);
                    if visitor.retain_configuration_packets() {
                        self.stored_provenance.device_capabilities_packet = Some(data.to_vec());
                    }
                } else if header.name == "device.pcapmsg" {
                    if self.device_geometry.is_some() || self.device_attachment_crc.is_some() {
                        return Err("MCAP contains multiple device.pcapmsg attachments".into());
                    }
                    if self.sensor_message_seen {
                        return Err("MCAP device.pcapmsg attachment follows sensor messages".into());
                    }
                    if header.media_type != "application/x-flatbuffers" {
                        return Err(
                            "MCAP device.pcapmsg attachment has an unsupported media type".into(),
                        );
                    }
                    self.device_geometry = Some(decode_device_geometry(&data)?);
                    self.device_attachment_crc = Some(if crc == 0 {
                        ChecksumStatus::Absent
                    } else {
                        ChecksumStatus::Verified
                    });
                }
            }
            Record::Metadata(metadata) => {
                if self.phase == McapPhase::AwaitingHeader {
                    return Err("MCAP record precedes the file header".into());
                }
                if metadata.name == "recording_configuration" {
                    if self.phase != McapPhase::Data {
                        return Err(
                            "MCAP recording_configuration occurs outside the data section".into(),
                        );
                    }
                    if self.recording_configuration_metadata.is_some() {
                        return Err(
                            "MCAP contains multiple recording_configuration metadata records"
                                .into(),
                        );
                    }
                    if metadata.metadata.len() > MAX_RECORDING_CONFIGURATION_FIELDS {
                        return Err("MCAP recording_configuration has too many fields".into());
                    }
                    let mut fields = BTreeMap::new();
                    let mut retained_bytes = metadata.name.len();
                    for (key, value) in metadata.metadata {
                        if key.len() > MAX_RECORDING_CONFIGURATION_TEXT_BYTES
                            || value.len() > MAX_RECORDING_CONFIGURATION_TEXT_BYTES
                        {
                            return Err(
                                "MCAP recording_configuration field exceeds the text limit".into(),
                            );
                        }
                        retained_bytes = retained_bytes
                            .saturating_add(key.len())
                            .saturating_add(value.len());
                        if retained_bytes > MAX_RECORDING_CONFIGURATION_BYTES {
                            return Err(
                                "MCAP recording_configuration exceeds the 256 KiB limit".into()
                            );
                        }
                        if fields.insert(key, value).is_some() {
                            return Err("MCAP recording_configuration has duplicate fields".into());
                        }
                    }
                    self.recording_configuration_metadata = Some(fields);
                } else if metadata.name
                    == native_stream_types::recording_context::CONTEXT_METADATA_NAME
                {
                    if self.stored_provenance.context_metadata.is_some() {
                        return Err(
                            "MCAP contains multiple recording_context metadata records".into()
                        );
                    }
                    if self.phase != McapPhase::Data {
                        return Err("MCAP recording_context occurs outside the data section".into());
                    }
                    native_stream_types::recording_context::RecordingContext::from_metadata(
                        &metadata.metadata,
                    )?;
                    self.stored_provenance.context_metadata = Some(metadata.metadata);
                } else if metadata.name == "bench" {
                    if self.phase != McapPhase::Data {
                        return Err("MCAP bench metadata occurs outside the data section".into());
                    }
                    if self.stored_provenance.bench_metadata.is_some() {
                        return Err("MCAP contains multiple bench metadata records".into());
                    }
                    self.stored_provenance.bench_metadata = Some(metadata.metadata);
                }
            }
            Record::Unknown { opcode, .. } if opcode < 0x80 => {
                return Err(format!("MCAP uses reserved record opcode 0x{opcode:02x}"));
            }
            Record::Chunk { .. } => {
                return Err("MCAP chunk was not expanded by the streaming reader".into());
            }
            Record::MessageIndex(_)
            | Record::ChunkIndex(_)
            | Record::AttachmentIndex(_)
            | Record::Statistics(_)
            | Record::MetadataIndex(_)
            | Record::SummaryOffset(_)
            | Record::Unknown { .. } => {
                if self.phase == McapPhase::AwaitingHeader {
                    return Err("MCAP record precedes the file header".into());
                }
            }
        }
        Ok(())
    }

    fn register_schema(&mut self, id: u16, info: SchemaInfo) -> Result<(), String> {
        if let Some(previous) = self.schemas.get(&id) {
            if previous != &info {
                return Err(format!("MCAP schema ID {id} has conflicting definitions"));
            }
            return Ok(());
        }
        if self.schemas.len() >= MAX_SCHEMAS {
            return Err("MCAP schema count exceeds uint16 ID capacity".into());
        }
        let bytes = info
            .name
            .len()
            .saturating_add(info.encoding.len())
            .saturating_add(info.data.len());
        self.add_definition_bytes(bytes)?;
        self.schemas.insert(id, info);
        self.stats.schemas = self
            .stats
            .schemas
            .checked_add(1)
            .ok_or_else(|| "MCAP schema count exceeds uint64".to_string())?;
        Ok(())
    }

    fn register_channel(&mut self, id: u16, info: ChannelInfo) -> Result<(), String> {
        if let Some(previous) = self.channels.get(&id) {
            if previous != &info {
                return Err(format!("MCAP channel ID {id} has conflicting definitions"));
            }
            return Ok(());
        }
        if self.channels.len() >= MAX_CHANNELS {
            return Err("MCAP channel count exceeds uint16 ID capacity".into());
        }
        match info.topic.as_str() {
            "/events" => register_topic(&mut self.event_channel, id, "/events")?,
            "/triggers" => register_topic(&mut self.trigger_channel, id, "/triggers")?,
            _ => {}
        }
        let mut bytes = info.topic.len().saturating_add(info.message_encoding.len());
        for (key, value) in &info.metadata {
            bytes = bytes.saturating_add(key.len()).saturating_add(value.len());
        }
        self.add_definition_bytes(bytes)?;
        self.channels.insert(id, info);
        self.stats.channels = self
            .stats
            .channels
            .checked_add(1)
            .ok_or_else(|| "MCAP channel count exceeds uint64".to_string())?;
        Ok(())
    }

    fn add_definition_bytes(&mut self, bytes: usize) -> Result<(), String> {
        let total = self.definition_bytes.saturating_add(bytes);
        if total > MAX_DEFINITION_BYTES {
            return Err("MCAP schema and channel definitions exceed the 256 KiB limit".into());
        }
        self.definition_bytes = total;
        Ok(())
    }

    fn accept_message<V>(
        &mut self,
        channel_id: u16,
        data: &[u8],
        visitor: &mut V,
        cache: Option<&mut BatchCache>,
    ) -> Result<(), String>
    where
        V: ScanVisitor,
    {
        let channel =
            self.channels.get(&channel_id).cloned().ok_or_else(|| {
                format!("MCAP message references unknown channel ID {channel_id}")
            })?;
        if channel.schema_id != 0 && !self.schemas.contains_key(&channel.schema_id) {
            return Err(format!(
                "MCAP channel {} references unknown schema ID {}",
                channel.topic, channel.schema_id
            ));
        }
        let context = ScanContext {
            geometry: self.device_geometry,
            event_channel_declared: self.event_channel.is_some(),
            trigger_channel_declared: self.trigger_channel.is_some(),
        };
        let kind = if self.event_channel == Some(channel_id) {
            validate_schema(
                &channel,
                &self.schemas,
                EVENT_SCHEMA_NAME,
                EVENT_SCHEMA_DATA,
            )?;
            BatchKind::Events
        } else if self.trigger_channel == Some(channel_id) {
            validate_schema(
                &channel,
                &self.schemas,
                TRIGGER_SCHEMA_NAME,
                TRIGGER_SCHEMA_DATA,
            )?;
            BatchKind::Triggers
        } else {
            return Ok(());
        };
        let geometry = match kind {
            BatchKind::Events => Some(self.device_geometry.ok_or_else(|| {
                "MCAP /events data requires a preceding device.pcapmsg geometry attachment"
                    .to_owned()
            })?),
            BatchKind::Triggers => None,
        };
        let (stats, last_us) = match kind {
            BatchKind::Events => (&mut self.stats.events, &mut self.last_event_us),
            BatchKind::Triggers => (&mut self.stats.triggers, &mut self.last_trigger_us),
        };
        let Some(interval) = visitor.interval() else {
            return decode_sensor_batch(kind, geometry, data, last_us, stats, &mut |record| {
                visitor.check_cancelled()?;
                visitor.record(record, context)
            });
        };
        let mut cache = cache;
        if let Some(summary) = cache
            .as_mut()
            .and_then(|cache| cache.skipped_batch(data.len(), context, kind, interval))
        {
            summary.apply(stats, last_us)?;
            return visitor.skipped(&summary);
        }
        let forward = payload_may_intersect(kind, data, interval);
        let mut summary = BatchSummary::new(kind);
        let mut decoded_last = *last_us;
        decode_sensor_batch(
            kind,
            geometry,
            data,
            &mut decoded_last,
            &mut summary.times,
            &mut |record| {
                visitor.check_cancelled()?;
                if let SensorRecord::Event(event) = record {
                    summary.polarity_counts[usize::from(event.on)] += 1;
                }
                if forward {
                    visitor.record(record, context)
                } else {
                    Ok(())
                }
            },
        )?;
        summary.apply(stats, last_us)?;
        if !forward {
            visitor.skipped(&summary)?;
        }
        if let Some(cache) = cache {
            cache.decoded(data.len(), context, summary);
        }
        Ok(())
    }

    fn finish(self) -> Result<RecordingStats, String> {
        if self.phase != McapPhase::Footer {
            return Err("MCAP is missing its header, data-end record, or footer".into());
        }
        for (topic, id, schema_name, schema_data) in [
            (
                "/events",
                self.event_channel,
                EVENT_SCHEMA_NAME,
                EVENT_SCHEMA_DATA,
            ),
            (
                "/triggers",
                self.trigger_channel,
                TRIGGER_SCHEMA_NAME,
                TRIGGER_SCHEMA_DATA,
            ),
        ] {
            if let Some(id) = id {
                let channel = self
                    .channels
                    .get(&id)
                    .ok_or_else(|| format!("MCAP {topic} channel ID {id} disappeared"))?;
                validate_schema(channel, &self.schemas, schema_name, schema_data)?;
            }
        }
        let geometry = self.device_geometry.ok_or_else(|| {
            "MCAP is missing the required device.pcapmsg sensor geometry attachment".to_string()
        })?;
        let mut stats = self.stats;
        stats.recording_completion = RecordingCompletion::validate(
            self.completion_attachment,
            stats.events.count,
            stats.triggers.count,
        )?;
        stats.geometry = Some(geometry);
        stats.device_attachment_crc = self.device_attachment_crc;
        stats.data_section_crc = self.data_section_crc;
        stats.summary_section_crc = self.summary_section_crc;
        stats.recording_provenance = validate_recording_provenance(
            self.recording_configuration_metadata.as_ref(),
            self.configuration_state_attachment.as_ref(),
            self.device_capabilities_attachment.as_ref(),
        )?;
        stats.stored_provenance = self.stored_provenance;
        stats.stored_provenance.configuration_metadata = self.recording_configuration_metadata;
        Ok(stats)
    }
}

fn attachment_envelope<'a>(data: &'a [u8], name: &str) -> Result<wire::Envelope<'a>, String> {
    if data.len() < 12 || data.len() > MAX_RECORDING_CONFIGURATION_ATTACHMENT_BYTES {
        return Err(format!(
            "MCAP {name} attachment is outside the 4 MiB packet bounds"
        ));
    }
    let declared =
        u32::from_le_bytes(data[..4].try_into().expect("validated size prefix")) as usize;
    if declared != data.len() - 4 {
        return Err(format!(
            "MCAP {name} size prefix does not match its attachment length"
        ));
    }
    if !flatbuffers::buffer_has_identifier(data, "PCAP", true) {
        return Err(format!("MCAP {name} file identifier is not PCAP"));
    }
    let options = flatbuffers::VerifierOptions {
        max_depth: 32,
        max_tables: 16_384,
        max_apparent_size: 4 * MAX_RECORDING_CONFIGURATION_ATTACHMENT_BYTES,
        ..Default::default()
    };
    let envelope = wire::size_prefixed_root_as_envelope_with_opts(&options, data)
        .map_err(|error| format!("invalid MCAP {name} FlatBuffer: {error}"))?;
    if envelope.version() != 1 {
        return Err(format!(
            "unsupported MCAP {name} protocol version {}",
            envelope.version()
        ));
    }
    Ok(envelope)
}

fn decode_device_geometry(data: &[u8]) -> Result<DeviceGeometry, String> {
    let envelope = attachment_envelope(data, "device.pcapmsg")?;
    if envelope.payload_type() != wire::Payload::SessionReady {
        return Err("device.pcapmsg payload is not SessionReady".into());
    }
    let ready = envelope
        .payload_as_session_ready()
        .ok_or_else(|| "device.pcapmsg SessionReady payload is missing".to_string())?;
    let device = ready
        .device()
        .ok_or_else(|| "device.pcapmsg SessionReady has no device geometry".to_string())?;
    let geometry = DeviceGeometry {
        width: device.width(),
        height: device.height(),
    };
    if geometry.width == 0
        || geometry.height == 0
        || geometry.width > u32::from(u16::MAX)
        || geometry.height > u32::from(u16::MAX)
    {
        return Err(format!(
            "device.pcapmsg geometry {}×{} is outside the speckle-bin-v1 uint16 bounds",
            geometry.width, geometry.height
        ));
    }
    Ok(geometry)
}

fn register_topic(slot: &mut Option<u16>, id: u16, topic: &str) -> Result<(), String> {
    if slot.is_some_and(|previous| previous != id) {
        return Err(format!("MCAP has multiple channels named {topic}"));
    }
    *slot = Some(id);
    Ok(())
}

fn validate_schema(
    channel: &ChannelInfo,
    schemas: &HashMap<u16, SchemaInfo>,
    expected_name: &str,
    expected_data: &[u8],
) -> Result<(), String> {
    if channel.message_encoding != MESSAGE_ENCODING {
        return Err(format!(
            "MCAP channel {} must use {MESSAGE_ENCODING} message encoding",
            channel.topic
        ));
    }
    let schema = schemas
        .get(&channel.schema_id)
        .ok_or_else(|| format!("MCAP channel {} has no schema definition", channel.topic))?;
    if schema.name != expected_name
        || schema.encoding != MESSAGE_ENCODING
        || schema.data != expected_data
    {
        return Err(format!(
            "MCAP channel {} schema does not match {expected_name} {MESSAGE_ENCODING}",
            channel.topic
        ));
    }
    Ok(())
}

fn decode_sensor_batch<F>(
    kind: BatchKind,
    geometry: Option<DeviceGeometry>,
    data: &[u8],
    last_us: &mut Option<u64>,
    stats: &mut TimeStats,
    on_record: &mut F,
) -> Result<(), String>
where
    F: FnMut(SensorRecord) -> Result<(), String>,
{
    match kind {
        BatchKind::Events => decode_events(
            data,
            geometry.expect("validated event geometry"),
            last_us,
            stats,
            on_record,
        ),
        BatchKind::Triggers => decode_triggers(data, last_us, stats, on_record),
    }
}

fn decode_events<F>(
    data: &[u8],
    geometry: DeviceGeometry,
    last_timestamp_us: &mut Option<u64>,
    stats: &mut TimeStats,
    on_record: &mut F,
) -> Result<(), String>
where
    F: FnMut(SensorRecord) -> Result<(), String>,
{
    if data.len() < 16 || &data[..4] != b"EVB1" {
        return Err("invalid EVB1 event payload header".into());
    }
    let count = u32::from_le_bytes(data[4..8].try_into().expect("four-byte event count"));
    let count =
        usize::try_from(count).map_err(|error| format!("event count is invalid: {error}"))?;
    if count > MAX_NATIVE_BATCH_EVENTS {
        return Err(format!(
            "EVB1 event batch has {count} records; limit is {MAX_NATIVE_BATCH_EVENTS}"
        ));
    }
    let expected_len = count
        .checked_mul(10)
        .and_then(|length| length.checked_add(16))
        .ok_or_else(|| "EVB1 event payload length overflows usize".to_string())?;
    if data.len() != expected_len {
        return Err(format!(
            "EVB1 event count/length mismatch: {count} records require {expected_len} bytes, found {}",
            data.len()
        ));
    }
    let base_us = u64::from_le_bytes(data[8..16].try_into().expect("eight-byte event base"));
    if count == 0 && base_us != 0 {
        return Err("empty EVB1 event batch has a nonzero timestamp base".into());
    }
    for record in data[16..].as_chunks::<10>().0 {
        let delta_us = u32::from_le_bytes(record[0..4].try_into().expect("four-byte event delta"));
        let timestamp_us = base_us.checked_add(u64::from(delta_us)).ok_or_else(|| {
            "EVB1 absolute sensor timestamp exceeds uint64 microseconds".to_string()
        })?;
        let x = u16::from_le_bytes(
            record[4..6]
                .try_into()
                .expect("two-byte event x coordinate"),
        );
        let y = u16::from_le_bytes(
            record[6..8]
                .try_into()
                .expect("two-byte event y coordinate"),
        );
        let polarity = record[8];
        let padding = record[9];
        if polarity > 1 || padding != 0 {
            return Err("EVB1 event has invalid polarity or nonzero reserved byte".into());
        }
        if u32::from(x) >= geometry.width || u32::from(y) >= geometry.height {
            return Err(format!(
                "EVB1 event coordinate ({x}, {y}) exceeds device geometry {}×{}",
                geometry.width, geometry.height
            ));
        }
        if last_timestamp_us.is_some_and(|previous| timestamp_us < previous) {
            return Err("event sensor timestamps regress within or across /events messages".into());
        }
        stats.add(timestamp_us)?;
        on_record(SensorRecord::Event(NativeEvent {
            t_us: timestamp_us,
            x,
            y,
            on: polarity != 0,
        }))?;
        *last_timestamp_us = Some(timestamp_us);
    }
    Ok(())
}

fn decode_triggers<F>(
    data: &[u8],
    last_timestamp_us: &mut Option<u64>,
    stats: &mut TimeStats,
    on_record: &mut F,
) -> Result<(), String>
where
    F: FnMut(SensorRecord) -> Result<(), String>,
{
    if data.len() < 8 || &data[..4] != b"TRG1" {
        return Err("invalid TRG1 trigger payload header".into());
    }
    let count = u32::from_le_bytes(data[4..8].try_into().expect("four-byte trigger count"));
    let count =
        usize::try_from(count).map_err(|error| format!("trigger count is invalid: {error}"))?;
    if count > MAX_NATIVE_BATCH_EVENTS {
        return Err(format!(
            "TRG1 trigger batch has {count} records; limit is {MAX_NATIVE_BATCH_EVENTS}"
        ));
    }
    let expected_len = count
        .checked_mul(10)
        .and_then(|length| length.checked_add(8))
        .ok_or_else(|| "TRG1 trigger payload length overflows usize".to_string())?;
    if data.len() != expected_len {
        return Err(format!(
            "TRG1 trigger count/length mismatch: {count} records require {expected_len} bytes, found {}",
            data.len()
        ));
    }
    for record in data[8..].as_chunks::<10>().0 {
        let timestamp_us = u64::from_le_bytes(
            record[0..8]
                .try_into()
                .expect("eight-byte trigger timestamp"),
        );
        let id = record[8];
        let edge = record[9];
        if edge > 1 {
            return Err("TRG1 trigger has invalid rising edge value".into());
        }
        if last_timestamp_us.is_some_and(|previous| timestamp_us < previous) {
            return Err(
                "trigger sensor timestamps regress within or across /triggers messages".into(),
            );
        }
        stats.add(timestamp_us)?;
        on_record(SensorRecord::Trigger(NativeTrigger {
            t_us: timestamp_us,
            id,
            rising: edge != 0,
        }))?;
        *last_timestamp_us = Some(timestamp_us);
    }
    Ok(())
}

fn scan_mcap<F>(file: &mut File, mut on_record: F) -> Result<ScanResult, String>
where
    F: FnMut(SensorRecord) -> Result<(), String>,
{
    scan_mcap_with_progress(file, &mut on_record, "validate")
}

fn scan_mcap_with_progress<F>(
    file: &mut File,
    on_record: &mut F,
    stage: &str,
) -> Result<ScanResult, String>
where
    F: FnMut(SensorRecord) -> Result<(), String>,
{
    let mut forward_record = |record, _context| on_record(record);
    scan_mcap_with_context(file, &mut forward_record, stage)
}

fn scan_mcap_with_context<F>(
    file: &mut File,
    on_record: &mut F,
    stage: &str,
) -> Result<ScanResult, String>
where
    F: FnMut(SensorRecord, ScanContext) -> Result<(), String>,
{
    struct SequentialVisitor<'a, F>(&'a mut F);

    impl<F> ScanVisitor for SequentialVisitor<'_, F>
    where
        F: FnMut(SensorRecord, ScanContext) -> Result<(), String>,
    {
        fn record(&mut self, record: SensorRecord, context: ScanContext) -> Result<(), String> {
            self.0(record, context)
        }
    }

    scan_mcap_visiting(file, &mut SequentialVisitor(on_record), stage, None)
}

fn scan_mcap_visiting<V: ScanVisitor>(
    file: &mut File,
    visitor: &mut V,
    stage: &str,
    mut cache: Option<&mut BatchCache>,
) -> Result<ScanResult, String> {
    let total_bytes = file
        .metadata()
        .map_err(|error| format!("cannot inspect MCAP input size: {error}"))?
        .len();
    file.seek(SeekFrom::Start(0))
        .map_err(|error| format!("cannot rewind MCAP input: {error}"))?;
    let options = LinearReaderOptions::default()
        .with_validate_chunk_crcs(true)
        .with_prevalidate_chunk_crcs(true)
        .with_validate_data_section_crc(true)
        .with_validate_summary_section_crc(true)
        .with_check_finishes_after_end_magic(true)
        .with_record_length_limit(MAX_MCAP_RECORD_BYTES);
    let mut reader = LinearReader::new_with_options(options);
    let mut state = McapState::new();
    let mut source_hasher = Sha256::new();
    let mut consumed_bytes = 0_u64;
    let mut last_progress_bytes = 0_u64;
    report_progress(stage, consumed_bytes, total_bytes);
    loop {
        visitor.checkpoint()?;
        let Some(event) = reader.next_event() else {
            break;
        };
        match event.map_err(|error| format!("invalid or truncated MCAP: {error}"))? {
            LinearReadEvent::ReadRequest(need) => {
                if need > MAX_MCAP_READ_REQUEST_BYTES {
                    return Err(format!(
                        "MCAP reader requested {need} bytes at once; limit is {MAX_MCAP_READ_REQUEST_BYTES}"
                    ));
                }
                let input = reader.insert(need);
                let read = loop {
                    match file.read(input) {
                        Ok(read) => break read,
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                            visitor.check_cancelled()?;
                        }
                        Err(error) => return Err(format!("cannot read MCAP input: {error}")),
                    }
                };
                consumed_bytes = consumed_bytes
                    .checked_add(read as u64)
                    .ok_or_else(|| "MCAP progress byte count exceeds uint64".to_string())?;
                source_hasher.update(&input[..read]);
                reader.notify_read(read);
                if consumed_bytes.saturating_sub(last_progress_bytes) >= PROGRESS_INTERVAL_BYTES
                    || consumed_bytes >= total_bytes
                {
                    report_progress(stage, consumed_bytes, total_bytes);
                    last_progress_bytes = consumed_bytes;
                }
            }
            LinearReadEvent::Record { opcode, data } => {
                state.accept(opcode, data, visitor, cache.as_deref_mut())?;
            }
        }
    }
    let context = ScanContext {
        geometry: state.device_geometry,
        event_channel_declared: state.event_channel.is_some(),
        trigger_channel_declared: state.trigger_channel.is_some(),
    };
    let result = ScanResult {
        stats: state.finish()?,
        source_sha256: source_hasher.finalize().into(),
        context,
    };
    if let Some(cache) = cache {
        cache.confirm_source_fingerprint(result.source_sha256)?;
    }
    Ok(result)
}

fn report_progress(stage: &str, completed_bytes: u64, total_bytes: u64) {
    if env::var_os(child_progress::ENVIRONMENT).is_some() {
        let Some(stage) = child_progress::ProgressStage::parse(stage) else {
            return;
        };
        eprintln!(
            "{}",
            child_progress::progress_line(stage, completed_bytes, total_bytes)
        );
        let _ = io::stderr().flush();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileIdentity {
    length: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
    #[cfg(unix)]
    changed_seconds: i64,
    #[cfg(unix)]
    changed_nanoseconds: i64,
}

fn file_identity(metadata: &Metadata) -> FileIdentity {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        FileIdentity {
            length: metadata.len(),
            modified: metadata.modified().ok(),
            device: metadata.dev(),
            inode: metadata.ino(),
            changed_seconds: metadata.ctime(),
            changed_nanoseconds: metadata.ctime_nsec(),
        }
    }
    #[cfg(not(unix))]
    {
        FileIdentity {
            length: metadata.len(),
            modified: metadata.modified().ok(),
        }
    }
}

#[cfg(test)]
mod child_progress_tests {
    use super::child_progress::{ProgressStage, parse_progress_line, progress_line};

    #[test]
    fn child_progress_stage_vocabulary_round_trips_through_the_wire_line() {
        for stage in ProgressStage::ALL {
            let line = progress_line(stage, 42, 100);
            assert_eq!(
                line,
                format!("PCAP_EVENT_PROGRESS\t{}\t42\t100", stage.as_str())
            );
            assert_eq!(parse_progress_line(&line), Some((stage, 42, 100)));
            assert_eq!(ProgressStage::parse(stage.as_str()), Some(stage));
        }
    }

    #[test]
    fn child_progress_rejects_unknown_truncated_and_overlong_lines() {
        assert_eq!(
            parse_progress_line("PCAP_EVENT_PROGRESS\tunknown\t1\t2"),
            None
        );
        assert_eq!(parse_progress_line("PCAP_EVENT_PROGRESS\tanalyze\t1"), None);
        assert_eq!(
            parse_progress_line("PCAP_EVENT_PROGRESS\tanalyze\t1\t2\t3"),
            None
        );
        assert_eq!(
            parse_progress_line("PCAP_EVENT_PROGRESS\tanalyze\tx\t2"),
            None
        );
        assert_eq!(
            parse_progress_line("PCAP_EVENT_PROGRESS\tANALYZE\t1\t2"),
            None
        );
    }
}

#[cfg(test)]
mod completion_alias_tests;

#[cfg(test)]
mod completion_marker_tests {
    use super::*;

    #[test]
    fn completion_marker_appearing_after_open_vetoes_final_identity_check() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("identity-fixture.mcap");
        fs::write(&path, b"unchanged synthetic identity fixture").unwrap();
        let file = File::open(&path).unwrap();
        let identity = file_identity(&file.metadata().unwrap());
        verify_input_unchanged(&path, &file, &identity).unwrap();
        for suffix in [".incomplete", ".incomplete.recovery"] {
            let mut marker = path.as_os_str().to_owned();
            marker.push(suffix);
            let marker = PathBuf::from(marker);
            fs::write(&marker, b"unconfirmed").unwrap();
            assert!(
                verify_input_unchanged(&path, &file, &identity)
                    .unwrap_err()
                    .contains("incomplete")
            );
            assert_eq!(file_identity(&file.metadata().unwrap()), identity);
            fs::remove_file(marker).unwrap();
            verify_input_unchanged(&path, &file, &identity).unwrap();
        }
    }
}

fn verify_path_completion_markers(path: &Path) -> Result<(), String> {
    for suffix in [".incomplete", ".incomplete.recovery"] {
        let mut marker = path.as_os_str().to_owned();
        marker.push(suffix);
        let marker = PathBuf::from(marker);
        match fs::symlink_metadata(&marker) {
            Ok(_) => {
                return Err(format!(
                    "MCAP recording is incomplete or finalization is unconfirmed: {}",
                    marker.display()
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "cannot inspect MCAP completion marker {}: {error}",
                    marker.display()
                ));
            }
        }
    }
    Ok(())
}

fn verify_recording_completion_markers(path: &Path) -> Result<(), String> {
    verify_path_completion_markers(path)?;
    let resolved = path
        .canonicalize()
        .map_err(|error| format!("cannot resolve MCAP input path {}: {error}", path.display()))?;
    if resolved != path {
        verify_path_completion_markers(&resolved)?;
    }
    if !fs::metadata(&resolved)
        .map_err(|error| format!("cannot inspect MCAP input {}: {error}", resolved.display()))?
        .is_file()
    {
        return Err("MCAP input must be a regular file".into());
    }
    Ok(())
}

fn verify_input_unchanged(path: &Path, file: &File, expected: &FileIdentity) -> Result<(), String> {
    verify_recording_completion_markers(path)?;
    let open_identity = file
        .metadata()
        .map_err(|error| format!("cannot inspect MCAP input: {error}"))?;
    let path_identity =
        fs::metadata(path).map_err(|error| format!("cannot recheck MCAP input path: {error}"))?;
    if !open_identity.is_file()
        || !path_identity.is_file()
        || file_identity(&open_identity) != *expected
        || file_identity(&path_identity) != *expected
    {
        return Err("MCAP input changed while it was being inspected or exported".into());
    }
    Ok(())
}

struct OutputDirectory {
    path: PathBuf,
    marker: PathBuf,
    committed: bool,
}

impl OutputDirectory {
    fn reserve(path: &Path) -> Result<Self, String> {
        fs::create_dir(path).map_err(|error| {
            format!(
                "cannot exclusively create export directory {}: {error}",
                path.display()
            )
        })?;
        let marker = path.join(INCOMPLETE_MARKER);
        let result = (|| {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&marker)
                .map_err(|error| format!("cannot create incomplete-output marker: {error}"))?;
            file.write_all(b"This export is incomplete. Do not consume its arrays.\n")
                .map_err(|error| format!("cannot write incomplete-output marker: {error}"))?;
            file.sync_all()
                .map_err(|error| format!("cannot sync incomplete-output marker: {error}"))?;
            File::open(path)
                .and_then(|directory| directory.sync_all())
                .map_err(|error| format!("cannot sync export directory: {error}"))?;
            Ok(())
        })();
        if let Err(error) = result {
            let _ = fs::remove_dir_all(path);
            return Err(error);
        }
        Ok(Self {
            path: path.to_path_buf(),
            marker,
            committed: false,
        })
    }

    fn commit(&mut self) -> Result<(), String> {
        File::open(&self.path)
            .and_then(|directory| directory.sync_all())
            .map_err(|error| format!("cannot sync completed NPY files: {error}"))?;
        fs::remove_file(&self.marker)
            .map_err(|error| format!("cannot remove incomplete-output marker: {error}"))?;
        File::open(&self.path)
            .and_then(|directory| directory.sync_all())
            .map_err(|error| format!("cannot sync completed export directory: {error}"))?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for OutputDirectory {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

struct NpyOutput {
    events: BufWriter<File>,
    triggers: BufWriter<File>,
    expected_events: u64,
    expected_triggers: u64,
    events_written: u64,
    triggers_written: u64,
}

impl NpyOutput {
    fn create(path: &Path, stats: &RecordingStats) -> Result<Self, String> {
        let event_file = create_new_file(&path.join("events.npy"))?;
        let trigger_file = create_new_file(&path.join("triggers.npy"))?;
        let mut events = BufWriter::with_capacity(256 * 1024, event_file);
        let mut triggers = BufWriter::with_capacity(64 * 1024, trigger_file);
        events
            .write_all(&npy_header(EVENT_DTYPE, stats.events.count)?)
            .map_err(|error| format!("cannot write events.npy header: {error}"))?;
        triggers
            .write_all(&npy_header(TRIGGER_DTYPE, stats.triggers.count)?)
            .map_err(|error| format!("cannot write triggers.npy header: {error}"))?;
        Ok(Self {
            events,
            triggers,
            expected_events: stats.events.count,
            expected_triggers: stats.triggers.count,
            events_written: 0,
            triggers_written: 0,
        })
    }

    fn write_event(&mut self, event: NativeEvent) -> Result<(), String> {
        if self.events_written >= self.expected_events {
            return Err("MCAP event count changed between export passes".into());
        }
        self.events
            .write_all(&event.t_us.to_le_bytes())
            .and_then(|()| self.events.write_all(&event.x.to_le_bytes()))
            .and_then(|()| self.events.write_all(&event.y.to_le_bytes()))
            .and_then(|()| self.events.write_all(&[u8::from(event.on)]))
            .map_err(|error| format!("cannot write events.npy record: {error}"))?;
        self.events_written += 1;
        Ok(())
    }

    fn write_trigger(&mut self, trigger: NativeTrigger) -> Result<(), String> {
        if self.triggers_written >= self.expected_triggers {
            return Err("MCAP trigger count changed between export passes".into());
        }
        self.triggers
            .write_all(&trigger.t_us.to_le_bytes())
            .and_then(|()| self.triggers.write_all(&[trigger.id]))
            .and_then(|()| self.triggers.write_all(&[u8::from(trigger.rising)]))
            .map_err(|error| format!("cannot write triggers.npy record: {error}"))?;
        self.triggers_written += 1;
        Ok(())
    }

    fn finish(mut self) -> Result<(), String> {
        if self.events_written != self.expected_events
            || self.triggers_written != self.expected_triggers
        {
            return Err(format!(
                "MCAP counts changed between export passes: events {}/{}, triggers {}/{}",
                self.events_written,
                self.expected_events,
                self.triggers_written,
                self.expected_triggers
            ));
        }
        self.events
            .flush()
            .map_err(|error| format!("cannot flush events.npy: {error}"))?;
        self.events
            .get_ref()
            .sync_all()
            .map_err(|error| format!("cannot sync events.npy: {error}"))?;
        self.triggers
            .flush()
            .map_err(|error| format!("cannot flush triggers.npy: {error}"))?;
        self.triggers
            .get_ref()
            .sync_all()
            .map_err(|error| format!("cannot sync triggers.npy: {error}"))?;
        Ok(())
    }
}

fn create_new_file(path: &Path) -> Result<File, String> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| format!("cannot exclusively create {}: {error}", path.display()))
}

fn npy_header(dtype: &str, count: u64) -> Result<Vec<u8>, String> {
    let mut header =
        format!("{{'descr': {dtype}, 'fortran_order': False, 'shape': ({count},), }}").into_bytes();
    let padding = (16 - ((10 + header.len() + 1) % 16)) % 16;
    header.extend(std::iter::repeat_n(b' ', padding));
    header.push(b'\n');
    let length = u16::try_from(header.len())
        .map_err(|error| format!("NumPy v1 header exceeds uint16: {error}"))?;
    let mut output = Vec::with_capacity(10 + header.len());
    output.extend_from_slice(b"\x93NUMPY\x01\x00");
    output.extend_from_slice(&length.to_le_bytes());
    output.extend_from_slice(&header);
    Ok(output)
}

fn optional_timestamp(value: Option<u64>) -> String {
    value.map_or_else(|| "null".into(), |timestamp| format!("\"{timestamp}\""))
}

fn metadata_json(stats: &RecordingStats, source_sha256: &[u8; 32]) -> String {
    let geometry = stats.geometry.expect("validated recording geometry");
    format!(
        concat!(
            "{{\n",
            "  \"format\": \"prophesee-events-npy-v1\",\n",
            "  \"source_format\": \"MCAP speckle-bin-v1\",\n",
            "  \"source_sha256\": \"{}\",\n",
            "  \"recording_provenance\": {},\n",
            "  \"recording_completion\": {},\n",
            "  \"sensor_time_unit\": \"microseconds\",\n",
            "  \"sensor_time_domain\": \"absolute sensor clock\",\n",
            "  \"sensor_geometry\": {{\"width\": {}, \"height\": {}}},\n",
            "  \"events\": {{\"file\": \"events.npy\", \"dtype\": ",
            "[\"t:<u8\", \"x:<u2\", \"y:<u2\", \"on:bool\"], ",
            "\"count\": \"{}\", \"t_min_us\": {}, \"t_max_us\": {}}},\n",
            "  \"triggers\": {{\"file\": \"triggers.npy\", \"dtype\": ",
            "[\"t:<u8\", \"ids:u1\", \"rising:bool\"], ",
            "\"count\": \"{}\", \"t_min_us\": {}, \"t_max_us\": {}}},\n",
            "  \"validation\": {{\"chunk_crc\": \"checked_when_nonzero\", ",
            "\"device_attachment_crc\": \"{}\", ",
            "\"data_section_crc\": \"{}\", ",
            "\"summary_section_crc\": \"{}\"}},\n",
            "  \"publication\": {{\"mode\": \"marker-gated-after-sync\", ",
            "\"rename_atomic\": false, ",
            "\"consumer_rule\": \"reject while INCOMPLETE.txt exists\"}},\n",
            "  \"limits\": {{\"record_and_chunk_bytes\": {}, ",
            "\"zstd_decoder_window_bytes\": {}}}\n",
            "}}\n"
        ),
        hex_digest(source_sha256),
        recording_provenance_json(&stats.recording_provenance),
        stats.recording_completion.json(),
        geometry.width,
        geometry.height,
        stats.events.count,
        optional_timestamp(stats.events.first_us),
        optional_timestamp(stats.events.last_us),
        stats.triggers.count,
        optional_timestamp(stats.triggers.first_us),
        optional_timestamp(stats.triggers.last_us),
        stats
            .device_attachment_crc
            .expect("validated attachment checksum")
            .label(),
        stats
            .data_section_crc
            .expect("validated data-section checksum")
            .label(),
        stats
            .summary_section_crc
            .expect("validated summary checksum")
            .label(),
        MAX_MCAP_RECORD_BYTES,
        MAX_ZSTD_WINDOW_BYTES
    )
}

fn hex_digest(digest: &[u8; 32]) -> String {
    let mut output = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        write!(&mut output, "{byte:02x}").expect("writing into a String cannot fail");
    }
    output
}

#[derive(Default)]
struct CoverageCliState {
    explicit_start: bool,
    explicit_end: bool,
    explicit_stride: bool,
    trigger_index: Option<usize>,
    trigger_edge: Option<importer::TriggerEdgeFilter>,
    pre_ms: Option<u64>,
    post_ms: Option<u64>,
}

fn is_coverage_option(flag: &str) -> bool {
    matches!(
        flag,
        "--start-us"
            | "--end-us"
            | "--stride"
            | "--roi"
            | "--compare-roi"
            | "--trigger-index"
            | "--trigger-edge"
            | "--pre-ms"
            | "--post-ms"
    )
}

fn parse_coverage_option(
    flag: &str,
    value: &std::ffi::OsStr,
    coverage: &mut importer::DisplayCoverage,
    state: &mut CoverageCliState,
) -> Result<bool, String> {
    let text = value
        .to_str()
        .ok_or_else(|| format!("{flag} requires valid UTF-8"))?;
    match flag {
        "--start-us" => {
            coverage.start_us = text
                .parse()
                .map_err(|error| format!("Invalid display start: {error}"))?;
            state.explicit_start = true;
            Ok(true)
        }
        "--end-us" => {
            coverage.end_us_exclusive = text
                .parse()
                .map_err(|error| format!("Invalid display end: {error}"))?;
            state.explicit_end = true;
            Ok(true)
        }
        "--stride" => {
            coverage.stride = text
                .parse()
                .map_err(|error| format!("Invalid display stride: {error}"))?;
            state.explicit_stride = true;
            Ok(true)
        }
        "--roi" => {
            coverage.roi = Some(importer::SpatialRoi::parse(text)?);
            Ok(true)
        }
        "--compare-roi" => {
            coverage.compare_roi = Some(importer::SpatialRoi::parse(text)?);
            Ok(true)
        }
        "--trigger-index" => {
            state.trigger_index = Some(
                text.parse()
                    .map_err(|error| format!("Invalid --trigger-index value {text:?}: {error}"))?,
            );
            Ok(true)
        }
        "--trigger-edge" => {
            state.trigger_edge = Some(importer::TriggerEdgeFilter::parse(text)?);
            Ok(true)
        }
        "--pre-ms" => {
            state.pre_ms = Some(
                text.parse()
                    .map_err(|error| format!("Invalid --pre-ms value {text:?}: {error}"))?,
            );
            Ok(true)
        }
        "--post-ms" => {
            state.post_ms = Some(
                text.parse()
                    .map_err(|error| format!("Invalid --post-ms value {text:?}: {error}"))?,
            );
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn finalize_coverage_cli(
    input: &Path,
    mut coverage: importer::DisplayCoverage,
    state: CoverageCliState,
) -> Result<importer::DisplayCoverage, String> {
    if let Some(index) = state.trigger_index {
        if state.explicit_start || state.explicit_end {
            return Err(
                "--trigger-index cannot be combined with explicit --start-us or --end-us.".into(),
            );
        }
        let pre_us = state
            .pre_ms
            .unwrap_or(50)
            .checked_mul(1_000)
            .ok_or_else(|| "--pre-ms exceeds sensor-time microseconds.".to_owned())?;
        let post_us = state
            .post_ms
            .unwrap_or(450)
            .checked_mul(1_000)
            .ok_or_else(|| "--post-ms exceeds sensor-time microseconds.".to_owned())?;
        let resolved = importer::resolve_trigger_window(
            input,
            importer::TriggerWindowSpec {
                index,
                edge: state.trigger_edge.unwrap_or_default(),
                pre_us,
                post_us,
            },
        )?;
        coverage.start_us = resolved.start_us;
        coverage.end_us_exclusive = resolved.end_us_exclusive;
        coverage.anchor_us = Some(resolved.anchor_us);
    } else if state.trigger_edge.is_some() || state.pre_ms.is_some() || state.post_ms.is_some() {
        return Err("--trigger-edge, --pre-ms and --post-ms require --trigger-index N.".into());
    }
    if !state.explicit_stride && coverage.roi.is_some() && coverage.is_bounded() {
        coverage.stride = 1;
    }
    coverage.validate()
}

fn format_coverage_roi_note(coverage: importer::DisplayCoverage) -> String {
    match (coverage.roi, coverage.compare_roi) {
        (Some(roi), Some(compare)) => format!(
            ", ROI {}, compare ROI {}",
            roi.format_compact(),
            compare.format_compact()
        ),
        (Some(roi), None) => format!(", ROI {}", roi.format_compact()),
        _ => String::new(),
    }
}

fn list_triggers_cli(input: &Path) -> Result<(), String> {
    let inventory = importer::list_triggers(input)?;
    let geometry = inventory.geometry_px.map_or_else(
        || "unknown".to_owned(),
        |(width, height)| format!("{width}x{height}"),
    );
    println!(
        "Recorded /triggers inventory for {} (geometry={}, origin_us={:?}, total_triggers={}, recording_completion.status={}; recorded trigger edges only, not calibrated contact onset):",
        input.display(),
        geometry,
        inventory.origin_us,
        inventory.triggers.len(),
        inventory.recording_completion_status
    );
    let origin = inventory.origin_us.unwrap_or(0);
    for (index, trigger) in inventory.triggers.iter().enumerate() {
        let rel_ms = (i128::from(trigger.t_us) - i128::from(origin)) as f64 / 1_000.0;
        let edge = if trigger.rising { "rising" } else { "falling" };
        println!(
            "  [{index}] sensor_time_us={} delta_ms={rel_ms:.3} id={} edge={edge}",
            trigger.t_us, trigger.id
        );
    }
    Ok(())
}

fn inspect(input: &Path) -> Result<(), String> {
    verify_recording_completion_markers(input)?;
    let mut file = File::open(input)
        .map_err(|error| format!("cannot open MCAP input {}: {error}", input.display()))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("cannot inspect MCAP input: {error}"))?;
    if !metadata.is_file() {
        return Err("MCAP input must be a regular file".into());
    }
    let identity = file_identity(&metadata);
    let scan = scan_mcap(&mut file, |_| Ok(()))?;
    verify_input_unchanged(input, &file, &identity)?;
    print!("{}", metadata_json(&scan.stats, &scan.source_sha256));
    Ok(())
}

fn export(input: &Path, destination: &Path) -> Result<(), String> {
    verify_recording_completion_markers(input)?;
    let _interrupt = InterruptGuard::install()?;
    let mut output = OutputDirectory::reserve(destination)?;
    let mut file = File::open(input)
        .map_err(|error| format!("cannot open MCAP input {}: {error}", input.display()))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("cannot inspect MCAP input: {error}"))?;
    if !metadata.is_file() {
        return Err("MCAP input must be a regular file".into());
    }
    let identity = file_identity(&metadata);
    let first_pass = scan_mcap_with_progress(&mut file, &mut |_| Ok(()), "validate")?;
    verify_input_unchanged(input, &file, &identity)?;
    let mut arrays = NpyOutput::create(&output.path, &first_pass.stats)?;
    eprintln!(
        "writing bounded NPY arrays inside {}",
        output.path.display()
    );
    io::stderr()
        .flush()
        .map_err(|error| format!("cannot flush export progress: {error}"))?;
    let second_pass = scan_mcap_with_progress(
        &mut file,
        &mut |record| match record {
            SensorRecord::Event(event) => arrays.write_event(event),
            SensorRecord::Trigger(trigger) => arrays.write_trigger(trigger),
        },
        "export",
    )?;
    check_interrupted()?;
    verify_input_unchanged(input, &file, &identity)?;
    if second_pass != first_pass {
        return Err("MCAP contents or source bytes changed between export passes".into());
    }
    arrays.finish()?;
    check_interrupted()?;
    let metadata_path = output.path.join("metadata.json");
    let mut metadata_file = BufWriter::new(create_new_file(&metadata_path)?);
    metadata_file
        .write_all(metadata_json(&first_pass.stats, &first_pass.source_sha256).as_bytes())
        .map_err(|error| format!("cannot write metadata.json: {error}"))?;
    metadata_file
        .flush()
        .map_err(|error| format!("cannot flush metadata.json: {error}"))?;
    metadata_file
        .get_ref()
        .sync_all()
        .map_err(|error| format!("cannot sync metadata.json: {error}"))?;
    drop(metadata_file);
    check_interrupted()?;
    report_progress("finalize", 0, 0);
    verify_input_unchanged(input, &file, &identity)?;
    output.commit()?;
    println!(
        "Export complete: {} ({} events, {} triggers; sensor timestamps in microseconds). {}",
        destination.display(),
        first_pass.stats.events.count,
        first_pass.stats.triggers.count,
        first_pass.stats.recording_completion.description()
    );
    Ok(())
}

fn usage() -> &'static str {
    concat!(
        "Usage:\n  prophesee-events inspect INPUT.mcap\n",
        "  prophesee-events triggers INPUT.mcap\n",
        "  prophesee-events replay-index INPUT.mcap --output NEW_FILE.idx\n",
        "  prophesee-events derive-raw INPUT.evt3 --output NEW_FILE.mcap [--checkpoint-blocks N]\n",
        "  prophesee-events raw-seek INPUT.evt3 --checkpoint SIDECAR.pcapckp --from-block N [--resynchronise | --verify-full]\n",
        "  prophesee-events view INPUT.mcap --viewer-app Rerun.app [--start-us N --end-us N | --trigger-index N [--trigger-edge any|rising|falling] [--pre-ms N] [--post-ms N]] [--roi X0,Y0,X1,Y1 [--compare-roi X0,Y0,X1,Y1]] [--stride N] [--headless]\n",
        "  prophesee-events viewer-state INPUT.mcap --endpoint http://127.0.0.1:PORT [--seek-us N --play true|false]\n",
        "  prophesee-events observe INPUT.mcap --output NEW_FILE.rrd [--start-us N --end-us N | --trigger-index N [--trigger-edge any|rising|falling] [--pre-ms N] [--post-ms N]] [--roi X0,Y0,X1,Y1 [--compare-roi X0,Y0,X1,Y1]] [--stride N]\n",
        "  prophesee-events export INPUT.mcap --output NEW_DIRECTORY\n",
        "  prophesee-events analyze INPUT.mcap --output NEW_FILE.rrd [--window-us N] [--xy-slab-us N] [--signal-window-us N] [--signal-bin-us N] [--signal-grid COLUMNSxROWS] [--spatial-soft-budget-bytes N] [--visual-soft-budget-bytes N] [--no-xy-time]\n",
        "  prophesee-events analyze INPUT.mcap --viewer-app Rerun.app [--window-us N] [--xy-slab-us N] [--signal-window-us N] [--signal-bin-us N] [--signal-grid COLUMNSxROWS] [--spatial-soft-budget-bytes N] [--visual-soft-budget-bytes N] [--no-xy-time]\n\n",
        "view opens the original MCAP in an independent Rerun Viewer. The Viewer owns incremental import; Capture need not run. No intermediate recording is written. Overview retains one in 256 events per polarity across the source; stride 1 requests exact bounded interval inspection. Both spatial views share sensor_time in seconds and sensor_time_us as exact integers. viewer-state inspects the real control server and can seek the same source.\n",
        "observe writes the same production importer observation writer to a derived RRD for headless readback: exact event rows on the shared sensor_time and sensor_time_us timelines, a bounded selected interval or a whole-recording stride sample. Coverage, stride, capacity, empty trigger state and integrity are logged explicitly; exceeding capacity fails visibly instead of keeping a prefix. The original MCAP is never modified. view remains the app-selected viewer-owned route.\n",
        "export writes lossless events.npy and triggers.npy. analyze is a separate derived operation, not the file-opening route. Offline observe/analyze RRDs use private staging and are published without overwriting only after flush, close and sync. NPY exports remain marker-gated; reject them while INCOMPLETE.txt exists.\n",
        "analyze publishes a derived Signal layer using an explicit typed configuration. Defaults are 100000 µs window, 10000 µs bins and a 32x18 cell grid; --signal-window-us, --signal-bin-us and --signal-grid COLUMNSxROWS select other values within the bounded limits. The Rerun Signal tab and signals/info state the active window, bin and grid. observe remains the raw importer pass without the derived Signal layer.\n",
        "derive-raw is the strict offline path from a completed raw EVT3 evidence container to the derived event MCAP. It refuses incomplete or truncated containers, existing output paths and replay-source evidence, and it reproduces typed configuration-state and device-capabilities attachments byte-for-byte when the container carries them. --checkpoint-blocks selects the decoder checkpoint interval. Derivation also publishes NEW_FILE.mcap.pcapckp atomically without overwriting an existing sidecar; the sidecar is bound to the raw container SHA-256, byte length and session. The raw container is never modified.\n",
        "raw-seek resumes decoding at the newest PCAPCKP1 checkpoint at or before --from-block, using the checkpoint's exact EVT3 adapter state. It refuses a sidecar bound to another raw container, corrupt checkpoint records and incomplete raw evidence. --verify-full also decodes the same block range sequentially and fails unless the tail digest matches exactly. --resynchronise is the explicit recovery mode for a missed or partially written block: it reports the gap, suppresses the unlocked prefix until the decoder relocks, and records the suppressed event and trigger counts. The two verification modes are exclusive.\n",
        "All readers reject failed, malformed, duplicate or count-mismatched completion.pcapmsg attachments. Files without completion.pcapmsg are accepted as legacy_unknown: decoded records remain available, but acquisition completion is unknown.\n",
    )
}

fn print_raw_derivation_report(report: &raw_evt3::RawDerivationReport) {
    println!("Raw EVT3 derivation complete: {}", report.output.display());
    println!(
        "  container: {} version={} bytes={} sha256={}",
        report.container_name,
        report.container_version,
        report.container_bytes,
        report.container_sha256
    );
    println!(
        "  session: {} created_unix_ns={} completed_unix_ns={} capture_elapsed_seconds={:.6}",
        report.session_id,
        report.created_unix_ns,
        report.completed_unix_ns,
        report.capture_elapsed_seconds
    );
    println!(
        "  source: kind={} model={} name={:?} serial={:?}",
        report.source_kind, report.source_model, report.source_name, report.source_serial
    );
    println!(
        "  evidence: blocks={} evt3_payload_bytes={} completion_payload_crc32={:08x} manifest_entries={}",
        report.block_count,
        report.evt3_payload_bytes,
        report.completion_payload_crc32,
        report.manifest_entry_count
    );
    println!(
        "  decoded: events={} triggers={} first_event_us={:?} last_event_us={:?} first_trigger_us={:?} last_trigger_us={:?}",
        report.event_count,
        report.trigger_count,
        report.first_event_us,
        report.last_event_us,
        report.first_trigger_us,
        report.last_trigger_us
    );
    println!(
        "  receipts: first_unix_ns={:?} last_unix_ns={:?}",
        report.first_receipt_unix_ns, report.last_receipt_unix_ns
    );
    println!(
        "  checkpoints: count={} interval_blocks={} resynchronisations={} suppressed_events={} suppressed_triggers={}",
        report.checkpoint_index.len(),
        report.checkpoint_index.interval_blocks(),
        report.resynchronisations,
        report.suppressed_events,
        report.suppressed_triggers
    );
    println!(
        "  checkpoint_sidecar: {} bytes={}",
        report.checkpoint_sidecar.display(),
        report.checkpoint_sidecar_bytes
    );
    println!(
        "  attachments: present={} reproduced={:?} unavailable={:?}",
        report.attachment_count, report.reproduced_attachments, report.unavailable_attachments
    );
    println!("  output_bytes={}", report.output_bytes);
}

fn print_raw_seek_report(
    input: &Path,
    checkpoint_path: &Path,
    index: &raw_evt3::CheckpointIndex,
    report: &raw_evt3::TailSeekReport,
    verified: bool,
) {
    println!("Raw EVT3 seek complete: {}", input.display());
    println!("  sidecar: {}", checkpoint_path.display());
    println!(
        "  checkpoint: block={} offset={} sensor_time_us={} overflows={} locked={} resynchronising={}",
        report.checkpoint_next_block_sequence,
        report.checkpoint_next_block_offset,
        report.checkpoint_sensor_time_us,
        report.checkpoint_overflows,
        report.checkpoint_locked,
        report.checkpoint_resynchronising
    );
    println!(
        "  sidecar_index: entries={} interval_blocks={} container_bytes={}",
        index.len(),
        index.interval_blocks(),
        index.binding().map_or(0, |binding| binding.container_bytes)
    );
    println!(
        "  tail: blocks={} events={} triggers={} first_block={:?} last_block={:?}",
        report.decoded_blocks,
        report.event_count,
        report.trigger_count,
        report.first_block_sequence,
        report.last_block_sequence
    );
    println!(
        "  events: first_us={:?} last_us={:?}",
        report.first_event_us, report.last_event_us
    );
    println!(
        "  triggers: first_us={:?} last_us={:?}",
        report.first_trigger_us, report.last_trigger_us
    );
    println!(
        "  recovery: resynchronisations={} suppressed_events={} suppressed_triggers={} discontinuities={:?}",
        report.resynchronisations,
        report.suppressed_events,
        report.suppressed_triggers,
        report
            .discontinuities
            .iter()
            .map(|discontinuity| (
                discontinuity.expected_sequence,
                discontinuity.found_sequence
            ))
            .collect::<Vec<_>>()
    );
    println!(
        "  sensor_clock_us={} digest_sha256={}",
        report.sensor_clock_us, report.digest_sha256
    );
    println!("  verification: sequential_tail_exact={verified}");
}

pub fn run_cli() -> Result<(), String> {
    let mut args = env::args_os();
    let _program = args.next();
    let Some(command) = args.next() else {
        return Err(usage().into());
    };
    if command == "--help" || command == "-h" || command == "help" {
        print!("{}", usage());
        return Ok(());
    }
    let Some(input) = args.next().map(PathBuf::from) else {
        return Err(usage().into());
    };
    match command.to_str() {
        Some("viewer-state") => {
            let mut endpoint = None;
            let mut seek = None;
            let mut playing = false;
            while let Some(option) = args.next() {
                let value = args
                    .next()
                    .and_then(|value| value.into_string().ok())
                    .ok_or_else(|| format!("{} requires a value", option.to_string_lossy()))?;
                match option.to_str() {
                    Some("--endpoint") => endpoint = Some(value),
                    Some("--seek-us") => {
                        seek = Some(
                            value
                                .parse::<u64>()
                                .map_err(|error| format!("Invalid sensor cursor: {error}"))?,
                        )
                    }
                    Some("--play") => {
                        playing = value
                            .parse::<bool>()
                            .map_err(|error| format!("Invalid playback state: {error}"))?
                    }
                    _ => {
                        return Err(format!(
                            "Unknown viewer-state option: {}",
                            option.to_string_lossy()
                        ));
                    }
                }
            }
            let mut viewer =
                viewer_control::ViewerConnection::connect(&endpoint.ok_or_else(|| {
                    "viewer-state requires --endpoint http://127.0.0.1:PORT".to_owned()
                })?)
                .map_err(|error| error.to_string())?;
            if let Some(sensor_time_us) = seek {
                viewer
                    .seek_source_when_ready(
                        &input,
                        viewer_control::PlaybackCursor {
                            sensor_time_us,
                            playing,
                        },
                    )
                    .map_err(|error| error.to_string())?;
                println!("Acknowledged sensor_time_us={sensor_time_us} playing={playing}");
            }
            println!("{:?}", viewer.state().map_err(|error| error.to_string())?);
            Ok(())
        }
        Some("replay-index") => {
            let Some(option) = args.next() else {
                return Err(usage().into());
            };
            if option != "--output" {
                return Err("replay-index requires --output NEW_FILE".into());
            }
            let Some(output) = args.next().map(PathBuf::from) else {
                return Err("replay-index requires --output NEW_FILE".into());
            };
            if args.next().is_some() {
                return Err(usage().into());
            }
            let report = replay_index::build_replay_index(&input, &output)
                .map_err(|error| error.to_string())?;
            println!(
                "Replay index complete: {} chunks, {} sensor entries, {} events, {} triggers, {}..{} us, crc_verified={}, workers={}, total_ms={:.3}",
                report.chunk_count,
                report.entry_count,
                report.event_count,
                report.trigger_count,
                report.sensor_start_us,
                report.sensor_end_us,
                report.crc_verified,
                report.workers,
                report.total.as_secs_f64() * 1_000.0
            );
            Ok(())
        }
        Some("derive-raw") => {
            let mut output = None;
            let mut checkpoint_blocks = None;
            while let Some(option) = args.next() {
                let value = args
                    .next()
                    .ok_or_else(|| format!("{} requires a value", option.to_string_lossy()))?;
                match option.to_str() {
                    Some("--output") if output.is_none() => output = Some(PathBuf::from(value)),
                    Some("--checkpoint-blocks") if checkpoint_blocks.is_none() => {
                        let text = value.to_str().ok_or_else(|| {
                            "--checkpoint-blocks requires a positive integer".to_string()
                        })?;
                        let parsed = text.parse::<u32>().map_err(|error| {
                            format!("invalid --checkpoint-blocks value {text:?}: {error}")
                        })?;
                        if parsed == 0 {
                            return Err("--checkpoint-blocks must be positive".into());
                        }
                        checkpoint_blocks = Some(parsed);
                    }
                    Some("--output") | Some("--checkpoint-blocks") => {
                        return Err(format!(
                            "{} may be given only once",
                            option.to_string_lossy()
                        ));
                    }
                    _ => {
                        return Err(format!(
                            "Unknown derive-raw option: {}",
                            option.to_string_lossy()
                        ));
                    }
                }
            }
            let output =
                output.ok_or_else(|| "derive-raw requires --output NEW_FILE.mcap".to_string())?;
            let options = raw_evt3::DerivationOptions {
                checkpoint_interval_blocks: checkpoint_blocks
                    .unwrap_or(raw_evt3::DEFAULT_CHECKPOINT_INTERVAL_BLOCKS),
            };
            let report = raw_evt3::derive_raw_evt3_container(&input, &output, &options)
                .map_err(|error| error.to_string())?;
            print_raw_derivation_report(&report);
            Ok(())
        }
        Some("raw-seek") => {
            let mut checkpoint = None;
            let mut from_block = None;
            let mut resynchronise = false;
            let mut verify_full = false;
            while let Some(option) = args.next() {
                match option.to_str() {
                    Some("--resynchronise") if !resynchronise => {
                        resynchronise = true;
                        continue;
                    }
                    Some("--resynchronise") => {
                        return Err("--resynchronise may be given only once".into());
                    }
                    Some("--verify-full") if !verify_full => {
                        verify_full = true;
                        continue;
                    }
                    Some("--verify-full") => {
                        return Err("--verify-full may be given only once".into());
                    }
                    _ => {}
                }
                let value = args
                    .next()
                    .ok_or_else(|| format!("{} requires a value", option.to_string_lossy()))?;
                match option.to_str() {
                    Some("--checkpoint") if checkpoint.is_none() => {
                        checkpoint = Some(PathBuf::from(value));
                    }
                    Some("--from-block") if from_block.is_none() => {
                        let text = value.to_str().ok_or_else(|| {
                            "--from-block requires a nonnegative integer".to_string()
                        })?;
                        from_block = Some(text.parse::<u64>().map_err(|error| {
                            format!("invalid --from-block value {text:?}: {error}")
                        })?);
                    }
                    Some("--checkpoint") | Some("--from-block") => {
                        return Err(format!(
                            "{} may be given only once",
                            option.to_string_lossy()
                        ));
                    }
                    _ => {
                        return Err(format!(
                            "Unknown raw-seek option: {}",
                            option.to_string_lossy()
                        ));
                    }
                }
            }
            if resynchronise && verify_full {
                return Err(
                    "--resynchronise and --verify-full are mutually exclusive; resynchronisation suppresses an unlocked prefix"
                        .into(),
                );
            }
            let checkpoint_path = checkpoint
                .ok_or_else(|| "raw-seek requires --checkpoint SIDECAR.pcapckp".to_string())?;
            let from_block =
                from_block.ok_or_else(|| "raw-seek requires --from-block N".to_string())?;
            let recording =
                raw_evt3::RawEvt3Recording::read(&input).map_err(|error| error.to_string())?;
            let index = raw_evt3::read_checkpoint_sidecar(&checkpoint_path)
                .map_err(|error| error.to_string())?;
            let report =
                raw_evt3::seek_raw_evt3_tail(&recording, &index, from_block, resynchronise, |_| {})
                    .map_err(|error| error.to_string())?;
            if verify_full {
                let sequential = raw_evt3::sequential_tail_digest(
                    &recording,
                    report.checkpoint_next_block_sequence,
                )
                .map_err(|error| error.to_string())?;
                if sequential != report.digest_sha256 {
                    return Err(format!(
                        "checkpoint tail digest {} disagrees with the sequential tail digest {}",
                        report.digest_sha256, sequential
                    ));
                }
            }
            print_raw_seek_report(&input, &checkpoint_path, &index, &report, verify_full);
            Ok(())
        }
        Some("inspect") => {
            if args.next().is_some() {
                return Err(usage().into());
            }
            inspect(&input)
        }
        Some("triggers") => {
            if args.next().is_some() {
                return Err(usage().into());
            }
            list_triggers_cli(&input)
        }
        Some("export") => {
            let Some(option) = args.next() else {
                return Err(usage().into());
            };
            if option != "--output" {
                return Err("export requires --output NEW_DIRECTORY".into());
            }
            let Some(destination) = args.next().map(PathBuf::from) else {
                return Err("export requires an output directory".into());
            };
            if args.next().is_some() {
                return Err(usage().into());
            }
            export(&input, &destination)
        }
        Some("view") => {
            let mut viewer = None;
            let mut headless = false;
            let mut coverage = importer::DisplayCoverage::default();
            let mut parsed = CoverageCliState::default();
            while let Some(option) = args.next() {
                if option == "--headless" {
                    headless = true;
                    continue;
                }
                let value = args
                    .next()
                    .ok_or_else(|| format!("{} requires a value", option.to_string_lossy()))?;
                match option.to_str() {
                    Some("--viewer-app") => viewer = Some(PathBuf::from(value)),
                    Some(flag)
                        if parse_coverage_option(flag, &value, &mut coverage, &mut parsed)? => {}
                    _ => return Err(format!("Unknown view option: {}", option.to_string_lossy())),
                }
            }
            let application =
                viewer.ok_or_else(|| "view requires --viewer-app Rerun.app".to_owned())?;
            let coverage = finalize_coverage_cli(&input, coverage, parsed)?;
            let coverage = importer::capacity_safe_overview(&input, coverage);
            let executable = std::env::current_exe()
                .map_err(|error| format!("Cannot locate packaged importer: {error}"))?;
            let importer = executable.with_file_name("rerun-importer-prophesee");
            let port = importer::open_viewer(&input, &application, &importer, coverage, headless)?;
            println!("{}{port}", child_progress::SOURCE_VIEWER_PREFIX);
            println!(
                "Rerun acknowledged sensor-time rows for the original MCAP at display start {} µs and stride {}. No event data passes through Capture; loading and integrity remain viewer-owned.",
                coverage.start_us, coverage.stride
            );
            Ok(())
        }
        Some("observe") => {
            let mut output = None;
            let mut coverage = importer::DisplayCoverage::default();
            let mut parsed = CoverageCliState::default();
            while let Some(option) = args.next() {
                match option.to_str() {
                    Some("--output") if output.is_none() => {
                        output = Some(PathBuf::from(
                            args.next()
                                .ok_or("observe --output requires a new RRD file path")?,
                        ));
                    }
                    Some(flag) if is_coverage_option(flag) => {
                        let value = args
                            .next()
                            .ok_or_else(|| format!("{flag} requires a value"))?;
                        parse_coverage_option(flag, &value, &mut coverage, &mut parsed)?;
                    }
                    _ => {
                        return Err(format!(
                            "Unknown or repeated observe option: {}",
                            option.to_string_lossy()
                        ));
                    }
                }
            }
            let output = output.ok_or("observe requires --output NEW_FILE.rrd")?;
            let coverage = finalize_coverage_cli(&input, coverage, parsed)?;
            let _interrupt = InterruptGuard::install()?;
            let summary = importer::run_to_rrd(&input, &output, coverage)?;
            println!(
                "Observation complete: {} displayed of {} events, {} displayed of {} triggers; stride {}, interval [{}, {}) sensor microseconds{}. The original MCAP is unchanged. recording_completion.status={}",
                summary.events_displayed,
                summary.events_seen,
                summary.triggers_displayed,
                summary.triggers_seen,
                coverage.stride,
                coverage.start_us,
                coverage.end_us_exclusive,
                format_coverage_roi_note(coverage),
                summary.recording_completion_status
            );
            Ok(())
        }
        Some("analyze") => {
            let mut output = None;
            let mut viewer_app = None;
            let mut config = analysis::AnalysisConfig::default();
            while let Some(option) = args.next() {
                match option.to_str() {
                    Some("--output") => {
                        output = args.next().map(PathBuf::from);
                        if output.is_none() {
                            return Err("analyze requires an output RRD path".into());
                        }
                    }
                    Some("--viewer-app") => {
                        viewer_app = args.next().map(PathBuf::from);
                        if viewer_app.is_none() {
                            return Err("--viewer-app requires a packaged Rerun.app path".into());
                        }
                    }
                    Some("--window-us") => {
                        let value = args
                            .next()
                            .and_then(|value| value.to_str().map(str::to_owned))
                            .ok_or_else(|| {
                                "--window-us requires an unsigned integer".to_string()
                            })?;
                        config.window_us = value
                            .parse::<u64>()
                            .map_err(|error| format!("invalid --window-us value: {error}"))?;
                    }
                    Some("--signal-window-us") => {
                        let value = args
                            .next()
                            .and_then(|value| value.to_str().map(str::to_owned))
                            .ok_or_else(|| {
                                "--signal-window-us requires an unsigned integer".to_string()
                            })?;
                        config.signal.window_us = value.parse::<u64>().map_err(|error| {
                            format!("invalid --signal-window-us value: {error}")
                        })?;
                    }
                    Some("--signal-bin-us") => {
                        let value = args
                            .next()
                            .and_then(|value| value.to_str().map(str::to_owned))
                            .ok_or_else(|| {
                                "--signal-bin-us requires an unsigned integer".to_string()
                            })?;
                        config.signal.bin_us = value
                            .parse::<u64>()
                            .map_err(|error| format!("invalid --signal-bin-us value: {error}"))?;
                    }
                    Some("--signal-grid") => {
                        let value = args
                            .next()
                            .and_then(|value| value.to_str().map(str::to_owned))
                            .ok_or_else(|| "--signal-grid requires COLUMNSxROWS".to_string())?;
                        let (columns, rows) = value
                            .split_once('x')
                            .ok_or_else(|| "--signal-grid requires COLUMNSxROWS".to_string())?;
                        config.signal.columns = columns.parse::<usize>().map_err(|error| {
                            format!("invalid --signal-grid COLUMNS value: {error}")
                        })?;
                        config.signal.rows = rows.parse::<usize>().map_err(|error| {
                            format!("invalid --signal-grid ROWS value: {error}")
                        })?;
                    }
                    Some("--xy-slab-us") => {
                        let value = args
                            .next()
                            .and_then(|value| value.to_str().map(str::to_owned))
                            .ok_or_else(|| {
                                "--xy-slab-us requires an unsigned integer".to_string()
                            })?;
                        config.xy_slab_us = value
                            .parse::<u64>()
                            .map_err(|error| format!("invalid --xy-slab-us value: {error}"))?;
                    }
                    Some("--spatial-soft-budget-bytes") => {
                        let value = args
                            .next()
                            .and_then(|value| value.to_str().map(str::to_owned))
                            .ok_or_else(|| {
                                "--spatial-soft-budget-bytes requires an unsigned integer"
                                    .to_string()
                            })?;
                        config.spatial_soft_budget_bytes =
                            value.parse::<u64>().map_err(|error| {
                                format!("invalid --spatial-soft-budget-bytes value: {error}")
                            })?;
                    }
                    Some("--visual-soft-budget-bytes") => {
                        let value = args
                            .next()
                            .and_then(|value| value.to_str().map(str::to_owned))
                            .ok_or_else(|| {
                                "--visual-soft-budget-bytes requires an unsigned integer"
                                    .to_string()
                            })?;
                        config.visual_soft_budget_bytes =
                            value.parse::<u64>().map_err(|error| {
                                format!("invalid --visual-soft-budget-bytes value: {error}")
                            })?;
                    }
                    Some("--no-xy-time") => config.xy_time_enabled = false,
                    _ => return Err(usage().into()),
                }
            }
            let _interrupt = InterruptGuard::install()?;
            match (viewer_app, output) {
                (Some(viewer_app), None) => {
                    analysis::run_live(&input, &viewer_app, config).map(|_| ())
                }
                (Some(_), Some(_)) => Err(
                    "live analysis streams to the Rerun viewer and does not accept --output".into(),
                ),
                (None, Some(output)) => analysis::run(&input, &output, config).map(|_| ()),
                (None, None) => Err("offline analyze requires --output NEW_FILE.rrd".into()),
            }
        }
        _ => Err(usage().into()),
    }
}

#[cfg(test)]
mod attachment_tests {
    use super::*;

    fn device_packet(version: u16) -> Vec<u8> {
        let mut builder = flatbuffers::FlatBufferBuilder::new();
        let device = wire::Device::create(
            &mut builder,
            &wire::DeviceArgs {
                width: 1280,
                height: 720,
                ..Default::default()
            },
        );
        let ready = wire::SessionReady::create(
            &mut builder,
            &wire::SessionReadyArgs {
                device: Some(device),
                ..Default::default()
            },
        );
        let envelope = wire::Envelope::create(
            &mut builder,
            &wire::EnvelopeArgs {
                version,
                payload_type: wire::Payload::SessionReady,
                payload: Some(ready.as_union_value()),
            },
        );
        builder.finish_size_prefixed(envelope, Some("PCAP"));
        builder.finished_data().to_vec()
    }

    #[test]
    fn attachments_check_size_identifier_version_and_geometry_before_consumption() {
        let valid = device_packet(1);
        assert_eq!(
            decode_device_geometry(&valid).unwrap(),
            DeviceGeometry {
                width: 1280,
                height: 720
            }
        );
        for name in [
            "device.pcapmsg",
            "completion.pcapmsg",
            "configuration-state.pcapmsg",
            "device-capabilities.pcapmsg",
        ] {
            assert!(attachment_envelope(&valid, name).is_ok());
            let mut wrong_id = valid.clone();
            wrong_id[8..12].copy_from_slice(b"NOPE");
            assert!(
                attachment_envelope(&wrong_id, name)
                    .unwrap_err()
                    .contains("identifier")
            );
            let mut wrong_length = valid.clone();
            wrong_length[..4].copy_from_slice(&0_u32.to_le_bytes());
            assert!(
                attachment_envelope(&wrong_length, name)
                    .unwrap_err()
                    .contains("prefix")
            );
            let mut trailing = valid.clone();
            trailing.push(0);
            assert!(attachment_envelope(&trailing, name).is_err());
            assert!(attachment_envelope(&valid[..11], name).is_err());
            assert!(attachment_envelope(&device_packet(2), name).is_err());
        }
    }

    #[test]
    fn coverage_cli_defaults_bounded_roi_to_stride_1_and_rejects_conflicting_trigger_flags() {
        use std::ffi::OsStr;

        let mut coverage = importer::DisplayCoverage::default();
        let mut state = CoverageCliState::default();
        parse_coverage_option("--start-us", OsStr::new("1000"), &mut coverage, &mut state).unwrap();
        parse_coverage_option("--end-us", OsStr::new("2000"), &mut coverage, &mut state).unwrap();
        parse_coverage_option(
            "--roi",
            OsStr::new("10,20,42,52"),
            &mut coverage,
            &mut state,
        )
        .unwrap();
        let resolved =
            finalize_coverage_cli(Path::new("/nonexistent.mcap"), coverage, state).unwrap();
        assert_eq!(resolved.stride, 1);
        assert_eq!(
            resolved.roi,
            Some(importer::SpatialRoi::new(10, 20, 42, 52).unwrap())
        );

        let mut conflict_cov = importer::DisplayCoverage::default();
        let mut conflict_state = CoverageCliState::default();
        parse_coverage_option(
            "--start-us",
            OsStr::new("1000"),
            &mut conflict_cov,
            &mut conflict_state,
        )
        .unwrap();
        parse_coverage_option(
            "--trigger-index",
            OsStr::new("0"),
            &mut conflict_cov,
            &mut conflict_state,
        )
        .unwrap();
        assert!(
            finalize_coverage_cli(Path::new("/nonexistent.mcap"), conflict_cov, conflict_state)
                .unwrap_err()
                .contains("cannot be combined")
        );

        let mut orphan_cov = importer::DisplayCoverage::default();
        let mut orphan_state = CoverageCliState::default();
        parse_coverage_option(
            "--pre-ms",
            OsStr::new("25"),
            &mut orphan_cov,
            &mut orphan_state,
        )
        .unwrap();
        assert!(
            finalize_coverage_cli(Path::new("/nonexistent.mcap"), orphan_cov, orphan_state)
                .unwrap_err()
                .contains("require --trigger-index")
        );
    }
}
