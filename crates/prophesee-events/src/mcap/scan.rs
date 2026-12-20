use std::{
    collections::{BTreeMap, HashMap},
    env,
    fs::File,
    io::{self, Read, Seek, SeekFrom},
};

use mcap::{
    parse_record,
    records::Record,
    sans_io::{LinearReadEvent, LinearReader, LinearReaderOptions},
};
use native_stream_types::clock::{ClockAnchor, ClockAnchorTracker};
use native_stream_types::decode_piezo_batch;
use native_stream_types::recording_context::CONTEXT_METADATA_NAME;
use native_stream_types::recording_provenance::{
    BENCH_METADATA_NAME, RECORDING_CONFIGURATION_METADATA_NAME,
};
use native_stream_types::{LvdtBatch, LvdtCodecError};
use sha2::{Digest, Sha256};

use crate::cancellation::Cancellation;
use crate::child_progress;
use crate::provenance;

use super::attachment::decode_device_geometry;
use super::completion::{CompletionAttachment, RecordingCompletion};
use super::decode::{
    decode_sensor_batch, register_topic, validate_lvdt_schema, validate_piezo_schema,
    validate_schema,
};
use super::model::{
    ChannelInfo, ChecksumStatus, DeviceGeometry, McapPhase, RecordingStats, ScanContext,
    ScanResult, SchemaInfo, SensorRecord,
};
use super::recording_provenance::{
    ProvenanceAttachment, provenance_attachment, validate_recording_provenance,
};
use super::{
    CLOCK_ANCHOR_SCHEMA_DATA, CLOCK_ANCHOR_SCHEMA_NAME, EVENT_SCHEMA_DATA, EVENT_SCHEMA_NAME,
    LVDT_SCHEMA_DATA, LVDT_SCHEMA_NAME, LvdtStats, MAX_CHANNELS, MAX_DEFINITION_BYTES,
    MAX_MCAP_READ_REQUEST_BYTES, MAX_MCAP_RECORD_BYTES, MAX_RECORDING_CONFIGURATION_BYTES,
    MAX_RECORDING_CONFIGURATION_FIELDS, MAX_RECORDING_CONFIGURATION_TEXT_BYTES, MAX_SCHEMAS,
    PROGRESS_INTERVAL_BYTES, TRIGGER_SCHEMA_DATA, TRIGGER_SCHEMA_NAME,
};
use crate::observation_scan::{
    BatchCache, BatchKind, BatchSummary, ScanVisitor, payload_may_intersect,
};

#[derive(Debug, thiserror::Error)]
enum ScanPayloadError {
    #[error("invalid MCAP /piezo/samples payload: {source}")]
    PiezoPayload {
        #[source]
        source: native_stream_types::PiezoCodecError,
    },
    #[error("invalid MCAP /lvdt/samples payload: {source}")]
    LvdtPayload {
        #[source]
        source: LvdtCodecError,
    },
    #[error("invalid MCAP /clock/anchors payload: {source}")]
    ClockAnchorPayload {
        #[source]
        source: native_stream_types::clock::ClockAnchorError,
    },
    #[error("invalid MCAP /clock/anchors sequence: {source}")]
    ClockAnchorSequence {
        #[source]
        source: native_stream_types::clock::ClockAnchorSequenceError,
    },
}

fn decode_lvdt_batch(data: &[u8]) -> Result<LvdtBatch, ScanPayloadError> {
    native_stream_types::decode_lvdt_batch(data)
        .map_err(|source| ScanPayloadError::LvdtPayload { source })
}

pub(crate) struct McapState {
    phase: McapPhase,
    record_count: u64,
    definition_bytes: usize,
    schemas: HashMap<u16, SchemaInfo>,
    channels: HashMap<u16, ChannelInfo>,
    event_channel: Option<u16>,
    trigger_channel: Option<u16>,
    piezo_channel: Option<u16>,
    lvdt_channel: Option<u16>,
    clock_anchor_channel: Option<u16>,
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
    clock_anchor_tracker: ClockAnchorTracker,
    stats: RecordingStats,
    stored_provenance: provenance::StoredProvenance,
}

impl McapState {
    pub(crate) fn new() -> Self {
        Self {
            phase: McapPhase::AwaitingHeader,
            record_count: 0,
            definition_bytes: 0,
            schemas: HashMap::new(),
            channels: HashMap::new(),
            event_channel: None,
            trigger_channel: None,
            piezo_channel: None,
            lvdt_channel: None,
            clock_anchor_channel: None,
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
            clock_anchor_tracker: ClockAnchorTracker::default(),
            stats: RecordingStats::default(),
            stored_provenance: provenance::StoredProvenance::default(),
        }
    }

    pub(crate) fn accept<V>(
        &mut self,
        opcode: u8,
        data: &[u8],
        visitor: &mut V,
        cache: Option<&mut BatchCache<'_>>,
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
                if metadata.name == RECORDING_CONFIGURATION_METADATA_NAME {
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
                } else if metadata.name == CONTEXT_METADATA_NAME {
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
                } else if metadata.name == BENCH_METADATA_NAME {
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
            "/piezo/samples" => register_topic(&mut self.piezo_channel, id, "/piezo/samples")?,
            "/lvdt/samples" => register_topic(&mut self.lvdt_channel, id, "/lvdt/samples")?,
            "/clock/anchors" => {
                register_topic(&mut self.clock_anchor_channel, id, "/clock/anchors")?
            }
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
        cache: Option<&mut BatchCache<'_>>,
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
        if self.piezo_channel == Some(channel_id) {
            validate_piezo_schema(&channel, &self.schemas)?;
            let batch = match decode_piezo_batch(data) {
                Ok(batch) => batch,
                Err(source) => {
                    return Err(ScanPayloadError::PiezoPayload { source }.to_string());
                }
            };
            for sample in batch.samples {
                self.stats.piezo.add(sample)?;
            }
            return Ok(());
        }
        if self.clock_anchor_channel == Some(channel_id) {
            validate_schema(
                &channel,
                &self.schemas,
                CLOCK_ANCHOR_SCHEMA_NAME,
                CLOCK_ANCHOR_SCHEMA_DATA,
            )?;
            let anchor = match ClockAnchor::decode(data) {
                Ok(anchor) => anchor,
                Err(source) => {
                    return Err(ScanPayloadError::ClockAnchorPayload { source }.to_string());
                }
            };
            if let Err(source) = self.clock_anchor_tracker.observe(anchor) {
                return Err(ScanPayloadError::ClockAnchorSequence { source }.to_string());
            }
            return Ok(());
        }
        if self.lvdt_channel == Some(channel_id) {
            validate_lvdt_schema(&channel, &self.schemas)?;
            let batch = match decode_lvdt_batch(data) {
                Ok(batch) => batch,
                Err(error) => return Err(error.to_string()),
            };
            let stats: &mut LvdtStats = &mut self.stats.lvdt;
            stats.add_batch(&batch)?;
            return Ok(());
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
                    let polarity = usize::from(event.on);
                    let count = summary.polarity_counts.get_mut(polarity).ok_or_else(|| {
                        "event polarity index exceeds the batch summary table".to_string()
                    })?;
                    *count = count
                        .checked_add(1)
                        .ok_or_else(|| "event polarity count exceeds uint64".to_string())?;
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

    pub(crate) fn finish(self) -> Result<RecordingStats, String> {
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
            (
                "/clock/anchors",
                self.clock_anchor_channel,
                CLOCK_ANCHOR_SCHEMA_NAME,
                CLOCK_ANCHOR_SCHEMA_DATA,
            ),
            (
                "/lvdt/samples",
                self.lvdt_channel,
                LVDT_SCHEMA_NAME,
                LVDT_SCHEMA_DATA,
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
        if let Some(id) = self.piezo_channel {
            let channel = self
                .channels
                .get(&id)
                .ok_or_else(|| format!("MCAP /piezo/samples channel ID {id} disappeared"))?;
            validate_piezo_schema(channel, &self.schemas)?;
        }
        let geometry = self.device_geometry.ok_or_else(|| {
            "MCAP is missing the required device.pcapmsg sensor geometry attachment".to_string()
        })?;
        let mut stats = self.stats;
        stats.clock_anchors = self.clock_anchor_tracker.into_summary();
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

pub(crate) fn scan_mcap<F>(file: &mut File, mut on_record: F) -> Result<ScanResult, String>
where
    F: FnMut(SensorRecord) -> Result<(), String>,
{
    scan_mcap_with_progress(file, &mut on_record, "validate", Cancellation::none())
}

pub(crate) fn scan_mcap_with_progress<F>(
    file: &mut File,
    on_record: &mut F,
    stage: &str,
    cancellation: Cancellation<'_>,
) -> Result<ScanResult, String>
where
    F: FnMut(SensorRecord) -> Result<(), String>,
{
    let mut forward_record = |record, _context| on_record(record);
    scan_mcap_with_context(file, &mut forward_record, stage, cancellation)
}

pub(crate) fn scan_mcap_with_context<F>(
    file: &mut File,
    on_record: &mut F,
    stage: &str,
    cancellation: Cancellation<'_>,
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

    scan_mcap_visiting(
        file,
        &mut SequentialVisitor(on_record),
        stage,
        None,
        cancellation,
    )
}

pub(crate) fn scan_mcap_visiting<V: ScanVisitor>(
    file: &mut File,
    visitor: &mut V,
    stage: &str,
    mut cache: Option<&mut BatchCache<'_>>,
    cancellation: Cancellation<'_>,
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
        cancellation.check()?;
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
                            cancellation.check()?;
                            visitor.check_cancelled()?;
                        }
                        Err(error) => return Err(format!("cannot read MCAP input: {error}")),
                    }
                };
                consumed_bytes = consumed_bytes
                    .checked_add(read as u64)
                    .ok_or_else(|| "MCAP progress byte count exceeds uint64".to_string())?;
                let buffer_len = input.len();
                let chunk = input.get(..read).ok_or_else(|| {
                    format!("MCAP read of {read} bytes exceeds the {buffer_len}-byte input buffer")
                })?;
                source_hasher.update(chunk);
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

pub(crate) fn report_progress(stage: &str, completed_bytes: u64, total_bytes: u64) {
    if env::var_os(child_progress::ENVIRONMENT).is_some() {
        let Some(stage) = child_progress::ProgressStage::parse(stage) else {
            return;
        };
        eprintln!(
            "{}",
            child_progress::progress_line(stage, completed_bytes, total_bytes)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lvdt_scan_payload_error_preserves_codec_source() -> Result<(), Box<dyn std::error::Error>> {
        let error = match decode_lvdt_batch(&[0_u8; 11]) {
            Ok(_) => return Err("short LVDT payload must be rejected".into()),
            Err(error) => error,
        };
        assert!(
            error
                .to_string()
                .contains("invalid MCAP /lvdt/samples payload")
        );
        assert!(error.to_string().contains("shorter than the LVD1 header"));
        let source = std::error::Error::source(&error)
            .and_then(|source| source.downcast_ref::<LvdtCodecError>());
        assert!(matches!(source, Some(LvdtCodecError::TruncatedHeader)));
        Ok(())
    }
}
