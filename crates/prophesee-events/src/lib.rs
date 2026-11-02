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
pub mod importer;
mod rrd_output;
pub mod viewer_control;
pub mod wire;

const MAX_MCAP_RECORD_BYTES: usize = 8 * 1024 * 1024;
const MAX_MCAP_READ_REQUEST_BYTES: usize = MAX_MCAP_RECORD_BYTES + 64;
const PROGRESS_INTERVAL_BYTES: u64 = 1024 * 1024;
const PROGRESS_PREFIX: &str = "PCAP_EVENT_PROGRESS";
const MAX_DEFINITION_BYTES: usize = 256 * 1024;
const MAX_RECORDING_CONFIGURATION_FIELDS: usize = 32;
const MAX_RECORDING_CONFIGURATION_TEXT_BYTES: usize = 4096;
const MAX_RECORDING_CONFIGURATION_BYTES: usize = 256 * 1024;
const MAX_RECORDING_CONFIGURATION_ATTACHMENT_BYTES: usize = 4 * 1024 * 1024;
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
const EVENT_SCHEMA_NAME: &str = "speckle.events.v1";
const TRIGGER_SCHEMA_NAME: &str = "speckle.triggers.v1";
const EVENT_SCHEMA_DATA: &[u8] = b"EVB1:dt_us:u32,x:u16,y:u16,polarity:u8,pad:u8;t_start_us:u64";
const TRIGGER_SCHEMA_DATA: &[u8] = b"TRG1:t_us:u64,id:u8,rising:u8";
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

struct McapState {
    header_seen: bool,
    data_end_seen: bool,
    footer_seen: bool,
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
    sensor_message_seen: bool,
    last_event_us: Option<u64>,
    last_trigger_us: Option<u64>,
    stats: RecordingStats,
}

impl McapState {
    fn new() -> Self {
        Self {
            header_seen: false,
            data_end_seen: false,
            footer_seen: false,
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
            sensor_message_seen: false,
            last_event_us: None,
            last_trigger_us: None,
            stats: RecordingStats::default(),
        }
    }

    fn accept<F>(&mut self, opcode: u8, data: &[u8], on_record: &mut F) -> Result<(), String>
    where
        F: FnMut(SensorRecord, ScanContext) -> Result<(), String>,
    {
        self.record_count = self
            .record_count
            .checked_add(1)
            .ok_or_else(|| "MCAP record count exceeds uint64".to_string())?;
        let record = parse_record(opcode, data)
            .map_err(|error| format!("invalid MCAP record 0x{opcode:02x}: {error}"))?;
        match record {
            Record::Header(_) => {
                if self.header_seen || self.record_count != 1 {
                    return Err("MCAP header is duplicated or is not the first record".into());
                }
                self.header_seen = true;
            }
            Record::Schema { header, data } => {
                if !self.header_seen || self.footer_seen || header.id == 0 {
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
                if !self.header_seen || self.footer_seen || channel.id == 0 {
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
                if !self.header_seen || self.data_end_seen || self.footer_seen {
                    return Err("MCAP message occurs outside the data section".into());
                }
                self.sensor_message_seen = true;
                self.accept_message(header.channel_id, &data, on_record)?;
            }
            Record::DataEnd(end) => {
                if !self.header_seen || self.data_end_seen || self.footer_seen {
                    return Err("MCAP data-end record has an invalid position".into());
                }
                self.data_section_crc = Some(if end.data_section_crc == 0 {
                    ChecksumStatus::Absent
                } else {
                    ChecksumStatus::Verified
                });
                self.data_end_seen = true;
            }
            Record::Footer(footer) => {
                if !self.data_end_seen || self.footer_seen {
                    return Err("MCAP footer has an invalid position".into());
                }
                self.summary_section_crc = Some(if footer.summary_crc == 0 {
                    ChecksumStatus::Absent
                } else {
                    ChecksumStatus::Verified
                });
                self.footer_seen = true;
            }
            Record::Attachment { header, data, crc } => {
                if !self.header_seen || self.footer_seen {
                    return Err("MCAP attachment has an invalid position".into());
                }
                if header.name == "configuration-state.pcapmsg" {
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
                if !self.header_seen {
                    return Err("MCAP record precedes the file header".into());
                }
                if metadata.name == "recording_configuration" {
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
                if !self.header_seen {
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

    fn accept_message<F>(
        &mut self,
        channel_id: u16,
        data: &[u8],
        on_record: &mut F,
    ) -> Result<(), String>
    where
        F: FnMut(SensorRecord, ScanContext) -> Result<(), String>,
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
        let mut forward_record = |record| on_record(record, context);
        if self.event_channel == Some(channel_id) {
            validate_schema(
                &channel,
                &self.schemas,
                EVENT_SCHEMA_NAME,
                EVENT_SCHEMA_DATA,
            )?;
            decode_events(
                data,
                self.device_geometry.ok_or_else(|| {
                    "MCAP /events data requires a preceding device.pcapmsg geometry attachment"
                        .to_string()
                })?,
                &mut self.last_event_us,
                &mut self.stats.events,
                &mut forward_record,
            )
        } else if self.trigger_channel == Some(channel_id) {
            validate_schema(
                &channel,
                &self.schemas,
                TRIGGER_SCHEMA_NAME,
                TRIGGER_SCHEMA_DATA,
            )?;
            decode_triggers(
                data,
                &mut self.last_trigger_us,
                &mut self.stats.triggers,
                &mut forward_record,
            )
        } else {
            Ok(())
        }
    }

    fn finish(self) -> Result<RecordingStats, String> {
        if !self.header_seen || !self.data_end_seen || !self.footer_seen {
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
        stats.geometry = Some(geometry);
        stats.device_attachment_crc = self.device_attachment_crc;
        stats.data_section_crc = self.data_section_crc;
        stats.summary_section_crc = self.summary_section_crc;
        stats.recording_provenance = validate_recording_provenance(
            self.recording_configuration_metadata.as_ref(),
            self.configuration_state_attachment.as_ref(),
            self.device_capabilities_attachment.as_ref(),
        )?;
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
    let envelope = wire::size_prefixed_root_as_envelope_with_opts(
        &flatbuffers::VerifierOptions::default(),
        data,
    )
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
    if channel.message_encoding != "speckle-bin-v1" {
        return Err(format!(
            "MCAP channel {} must use speckle-bin-v1 message encoding",
            channel.topic
        ));
    }
    let schema = schemas
        .get(&channel.schema_id)
        .ok_or_else(|| format!("MCAP channel {} has no schema definition", channel.topic))?;
    if schema.name != expected_name
        || schema.encoding != "speckle-bin-v1"
        || schema.data != expected_data
    {
        return Err(format!(
            "MCAP channel {} schema does not match {expected_name} speckle-bin-v1",
            channel.topic
        ));
    }
    Ok(())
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
    let mut offset = 16;
    for _ in 0..count {
        let delta_us = u32::from_le_bytes(
            data[offset..offset + 4]
                .try_into()
                .expect("four-byte event delta"),
        );
        check_interrupted()?;
        let timestamp_us = base_us.checked_add(u64::from(delta_us)).ok_or_else(|| {
            "EVB1 absolute sensor timestamp exceeds uint64 microseconds".to_string()
        })?;
        let x = u16::from_le_bytes(
            data[offset + 4..offset + 6]
                .try_into()
                .expect("two-byte event x coordinate"),
        );
        let y = u16::from_le_bytes(
            data[offset + 6..offset + 8]
                .try_into()
                .expect("two-byte event y coordinate"),
        );
        let polarity = data[offset + 8];
        let padding = data[offset + 9];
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
        offset += 10;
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
    let mut offset = 8;
    for _ in 0..count {
        check_interrupted()?;
        let timestamp_us = u64::from_le_bytes(
            data[offset..offset + 8]
                .try_into()
                .expect("eight-byte trigger timestamp"),
        );
        let id = data[offset + 8];
        let edge = data[offset + 9];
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
        offset += 10;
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
        check_interrupted()?;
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
                            check_interrupted()?;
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
                state.accept(opcode, data, on_record)?;
            }
        }
    }
    let context = ScanContext {
        geometry: state.device_geometry,
        event_channel_declared: state.event_channel.is_some(),
        trigger_channel_declared: state.trigger_channel.is_some(),
    };
    Ok(ScanResult {
        stats: state.finish()?,
        source_sha256: source_hasher.finalize().into(),
        context,
    })
}

fn report_progress(stage: &str, completed_bytes: u64, total_bytes: u64) {
    if env::var_os("PROPHESEE_EVENTS_PROGRESS").is_some() {
        eprintln!("{PROGRESS_PREFIX}\t{stage}\t{completed_bytes}\t{total_bytes}");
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

fn verify_input_unchanged(path: &Path, file: &File, expected: &FileIdentity) -> Result<(), String> {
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

fn inspect(input: &Path) -> Result<(), String> {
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
    output.commit()?;
    println!(
        "Export complete: {} ({} events, {} triggers; sensor timestamps in microseconds)",
        destination.display(),
        first_pass.stats.events.count,
        first_pass.stats.triggers.count
    );
    Ok(())
}

fn usage() -> &'static str {
    concat!(
        "Usage:\n  prophesee-events inspect INPUT.mcap\n",
        "  prophesee-events view INPUT.mcap --viewer-app Rerun.app [--start-us N --end-us N --stride N] [--headless]\n",
        "  prophesee-events viewer-state INPUT.mcap --endpoint http://127.0.0.1:PORT [--seek-us N --play true|false]\n",
        "  prophesee-events observe INPUT.mcap --output NEW_FILE.rrd [--start-us N --end-us N --stride N]\n",
        "  prophesee-events export INPUT.mcap --output NEW_DIRECTORY\n",
        "  prophesee-events analyze INPUT.mcap --output NEW_FILE.rrd [--window-us N] [--xy-slab-us N] [--spatial-soft-budget-bytes N] [--no-xy-time]\n",
        "  prophesee-events analyze INPUT.mcap --viewer-app Rerun.app [--window-us N] [--xy-slab-us N] [--spatial-soft-budget-bytes N] [--no-xy-time]\n\n",
        "view opens the original MCAP in an independent Rerun Viewer. The Viewer owns incremental import; Capture need not run. No intermediate recording is written. Overview retains one in 256 events per polarity across the source; stride 1 requests exact bounded interval inspection. Both spatial views share sensor_time in seconds and sensor_time_us as exact integers. viewer-state inspects the real control server and can seek the same source.\n",
        "observe writes the same production importer observation writer to a derived RRD for headless readback: exact event rows on the shared sensor_time and sensor_time_us timelines, a bounded selected interval or a whole-recording stride sample. Coverage, stride, capacity, empty trigger state and integrity are logged explicitly; exceeding capacity fails visibly instead of keeping a prefix. The original MCAP is never modified. view remains the app-selected viewer-owned route.\n",
        "export writes lossless events.npy and triggers.npy. analyze is a separate derived operation, not the file-opening route. Offline observe/analyze RRDs use private staging and are published without overwriting only after flush, close and sync. NPY exports remain marker-gated; reject them while INCOMPLETE.txt exists.\n",
    )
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
        Some("inspect") => {
            if args.next().is_some() {
                return Err(usage().into());
            }
            inspect(&input)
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
                    Some("--start-us") => {
                        coverage.start_us = value
                            .to_string_lossy()
                            .parse()
                            .map_err(|error| format!("Invalid display start: {error}"))?
                    }
                    Some("--end-us") => {
                        coverage.end_us_exclusive = value
                            .to_string_lossy()
                            .parse()
                            .map_err(|error| format!("Invalid display end: {error}"))?
                    }
                    Some("--stride") => {
                        coverage.stride = value
                            .to_string_lossy()
                            .parse()
                            .map_err(|error| format!("Invalid display stride: {error}"))?
                    }
                    _ => return Err(format!("Unknown view option: {}", option.to_string_lossy())),
                }
            }
            let application =
                viewer.ok_or_else(|| "view requires --viewer-app Rerun.app".to_owned())?;
            let executable = std::env::current_exe()
                .map_err(|error| format!("Cannot locate packaged importer: {error}"))?;
            let importer = executable.with_file_name("rerun-importer-prophesee");
            let port = importer::open_viewer(&input, &application, &importer, coverage, headless)?;
            println!("PCAP_EVENT_SOURCE_VIEWER\t{port}");
            println!(
                "Rerun opens the original MCAP independently. No event data passes through Capture; loading and integrity remain viewer-owned."
            );
            Ok(())
        }
        Some("observe") => {
            let mut output = None;
            let mut coverage = importer::DisplayCoverage::default();
            while let Some(option) = args.next() {
                match option.to_str() {
                    Some("--output") if output.is_none() => {
                        output = Some(PathBuf::from(
                            args.next()
                                .ok_or("observe --output requires a new RRD file path")?,
                        ));
                    }
                    Some("--start-us") => {
                        coverage.start_us = args
                            .next()
                            .and_then(|value| value.to_str().and_then(|value| value.parse().ok()))
                            .ok_or("--start-us requires absolute integer sensor microseconds")?;
                    }
                    Some("--end-us") => {
                        coverage.end_us_exclusive = args
                            .next()
                            .and_then(|value| value.to_str().and_then(|value| value.parse().ok()))
                            .ok_or("--end-us requires absolute integer sensor microseconds")?;
                    }
                    Some("--stride") => {
                        coverage.stride = args
                            .next()
                            .and_then(|value| value.to_str().and_then(|value| value.parse().ok()))
                            .ok_or("--stride requires a positive event stride")?;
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
            let coverage = coverage.validate()?;
            let _interrupt = InterruptGuard::install()?;
            let summary = importer::run_to_rrd(&input, &output, coverage)?;
            println!(
                "Observation complete: {} displayed of {} events, {} displayed of {} triggers; stride {}, interval [{}, {}) sensor microseconds. The original MCAP is unchanged.",
                summary.events_displayed,
                summary.events_seen,
                summary.triggers_displayed,
                summary.triggers_seen,
                coverage.stride,
                coverage.start_us,
                coverage.end_us_exclusive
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
}
