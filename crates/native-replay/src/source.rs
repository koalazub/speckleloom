use std::{
    collections::BTreeMap,
    fs::{self, File},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use mcap::{
    read::{footer, metadata as read_metadata_record},
    sans_io::{LinearReadEvent, LinearReader as SansIoLinearReader, LinearReaderOptions},
};
use native_stream_types::mcap_contract::PIEZO_LEGACY_SCHEMA;

use crate::mapped::SharedMapping;
use crate::{
    CLOCK_ANCHOR_SCHEMA, CLOCK_ANCHOR_SCHEMA_NAME, CLOCK_ANCHOR_TOPIC, EVENT_SCHEMA,
    EVENT_SCHEMA_NAME, EVENT_TOPIC, FRAME_SCHEMA, FRAME_SCHEMA_NAME, FRAME_TOPIC, LVDT_SCHEMA,
    LVDT_SCHEMA_NAME, LVDT_TOPIC, MESSAGE_ENCODING, NativeReplayError, NativeReplayResult,
    PIEZO_SCHEMA, PIEZO_SCHEMA_NAME, PIEZO_TOPIC, RATE_SCHEMA, RATE_SCHEMA_NAME, RATE_TOPIC,
    SensorGeometry, TRIGGER_SCHEMA, TRIGGER_SCHEMA_NAME, TRIGGER_TOPIC,
};

pub const MAX_METADATA_RECORDS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceIdentity {
    pub device: u64,
    pub inode: u64,
    pub size: u64,
    pub modified_ns: u64,
    pub changed_ns: u64,
}

impl SourceIdentity {
    pub fn from_path(path: &Path) -> NativeReplayResult<Self> {
        let metadata = fs::metadata(path)?;
        Self::from_metadata(&metadata)
    }

    fn from_metadata(metadata: &fs::Metadata) -> NativeReplayResult<Self> {
        if !metadata.is_file() {
            return Err(NativeReplayError::InvalidSource(
                "source is not a regular file".to_owned(),
            ));
        }
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.size(),
            modified_ns: unix_ns(metadata.mtime(), metadata.mtime_nsec())?,
            changed_ns: unix_ns(metadata.ctime(), metadata.ctime_nsec())?,
        })
    }
}

fn unix_ns(seconds: i64, nanos: i64) -> NativeReplayResult<u64> {
    let seconds =
        u64::try_from(seconds).map_err(|source| NativeReplayError::IntegerConversion {
            context: "source timestamp seconds",
            source,
        })?;
    let nanos = u64::try_from(nanos).map_err(|source| NativeReplayError::IntegerConversion {
        context: "source timestamp nanoseconds",
        source,
    })?;
    seconds
        .checked_mul(1_000_000_000)
        .and_then(|base| base.checked_add(nanos))
        .ok_or_else(|| {
            NativeReplayError::InvalidSource(
                "source timestamp exceeds the nanosecond range".to_owned(),
            )
        })
}

pub(crate) fn validate_file_crcs(bytes: &[u8]) -> NativeReplayResult<()> {
    let options = LinearReaderOptions::default()
        .with_emit_chunks(true)
        .with_validate_data_section_crc(true)
        .with_validate_summary_section_crc(true)
        .with_record_length_limit(bytes.len());
    let mut reader = SansIoLinearReader::new_with_options(options);
    let mut cursor = 0_usize;
    while let Some(event) = reader.next_event() {
        match event? {
            LinearReadEvent::ReadRequest(hint) => {
                let available = bytes.len().saturating_sub(cursor);
                let take = hint.min(available);
                if take == 0 {
                    reader.notify_read(0);
                    continue;
                }
                let end = cursor.checked_add(take).ok_or_else(|| {
                    NativeReplayError::InvalidSource("MCAP read cursor overflows".to_owned())
                })?;
                let chunk = bytes.get(cursor..end).ok_or_else(|| {
                    NativeReplayError::InvalidSource(
                        "MCAP read chunk is outside the source".to_owned(),
                    )
                })?;
                reader.insert(take).copy_from_slice(chunk);
                cursor = end;
                reader.notify_read(take);
            }
            LinearReadEvent::Record { .. } => {}
        }
    }
    Ok(())
}

pub(crate) fn visit_records(
    data: &[u8],
    mut visit: impl FnMut(mcap::records::Record<'_>) -> NativeReplayResult<()>,
) -> NativeReplayResult<()> {
    let options = LinearReaderOptions::default()
        .with_skip_start_magic(true)
        .with_skip_end_magic(true)
        .with_emit_chunks(true)
        .with_validate_chunk_crcs(false)
        .with_record_length_limit(data.len());
    let mut reader = SansIoLinearReader::new_with_options(options);
    let mut cursor = 0_usize;
    while let Some(event) = reader.next_event() {
        match event? {
            LinearReadEvent::ReadRequest(hint) => {
                let available = data.len().saturating_sub(cursor);
                let take = hint.min(available);
                if take == 0 {
                    reader.notify_read(0);
                    break;
                }
                let end = cursor.checked_add(take).ok_or_else(|| {
                    NativeReplayError::InvalidSource("MCAP record cursor overflows".to_owned())
                })?;
                let chunk = data.get(cursor..end).ok_or_else(|| {
                    NativeReplayError::InvalidSource(
                        "MCAP record chunk is outside the data section".to_owned(),
                    )
                })?;
                reader.insert(take).copy_from_slice(chunk);
                cursor = end;
                reader.notify_read(take);
            }
            LinearReadEvent::Record { data, opcode } => {
                visit(mcap::parse_record(opcode, data)?)?;
            }
        }
    }
    Ok(())
}

pub(crate) struct SourceFile {
    path: PathBuf,
    mmap: SharedMapping,
    identity: SourceIdentity,
}

impl SourceFile {
    pub(crate) fn open(path: &Path) -> NativeReplayResult<Self> {
        let file = File::open(path)?;
        let metadata = file.metadata()?;
        let identity = SourceIdentity::from_metadata(&metadata)?;
        let mmap = SharedMapping::map_checked(&file, identity.size)?;
        let source = Self {
            path: path.to_path_buf(),
            mmap,
            identity,
        };
        source.verify_unchanged()?;
        Ok(source)
    }

    pub(crate) fn shared_bytes(&self) -> SharedMapping {
        self.mmap.clone()
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        self.mmap.bytes()
    }

    pub(crate) fn identity(&self) -> SourceIdentity {
        self.identity
    }

    pub(crate) fn len(&self) -> u64 {
        self.identity.size
    }

    pub(crate) fn verify_unchanged(&self) -> NativeReplayResult<()> {
        if SourceIdentity::from_path(&self.path)? == self.identity {
            Ok(())
        } else {
            Err(NativeReplayError::SourceChanged)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SchemaSignature {
    pub(crate) name: String,
    pub(crate) encoding: String,
    pub(crate) data: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChannelSignature {
    pub(crate) topic: String,
    pub(crate) message_encoding: String,
    pub(crate) schema_id: u16,
    pub(crate) metadata: BTreeMap<String, String>,
}

pub(crate) fn schema_signature(name: &str, encoding: &str, data: &[u8]) -> SchemaSignature {
    SchemaSignature {
        name: name.to_owned(),
        encoding: encoding.to_owned(),
        data: data.to_vec(),
    }
}

pub(crate) fn channel_signature(
    topic: &str,
    message_encoding: &str,
    schema_id: u16,
    metadata: &BTreeMap<String, String>,
) -> ChannelSignature {
    ChannelSignature {
        topic: topic.to_owned(),
        message_encoding: message_encoding.to_owned(),
        schema_id,
        metadata: metadata.clone(),
    }
}

pub(crate) fn expected_schema(topic: &str) -> Option<(&'static str, &'static [u8])> {
    match topic {
        EVENT_TOPIC => Some((EVENT_SCHEMA_NAME, EVENT_SCHEMA)),
        TRIGGER_TOPIC => Some((TRIGGER_SCHEMA_NAME, TRIGGER_SCHEMA)),
        RATE_TOPIC => Some((RATE_SCHEMA_NAME, RATE_SCHEMA)),
        FRAME_TOPIC => Some((FRAME_SCHEMA_NAME, FRAME_SCHEMA)),
        PIEZO_TOPIC => Some((PIEZO_SCHEMA_NAME, PIEZO_SCHEMA)),
        LVDT_TOPIC => Some((LVDT_SCHEMA_NAME, LVDT_SCHEMA)),
        CLOCK_ANCHOR_TOPIC => Some((CLOCK_ANCHOR_SCHEMA_NAME, CLOCK_ANCHOR_SCHEMA)),
        _ => None,
    }
}

fn accepted_schema_data(name: &str) -> Option<&'static [u8]> {
    match name {
        PIEZO_SCHEMA_NAME => Some(PIEZO_LEGACY_SCHEMA),
        _ => None,
    }
}

pub(crate) fn validate_schema(signature: &SchemaSignature) -> NativeReplayResult<()> {
    let Some((expected_name, expected_data)) = topic_for_schema(signature) else {
        return Err(NativeReplayError::InvalidSource(format!(
            "unsupported schema {}",
            signature.name
        )));
    };
    if signature.encoding != MESSAGE_ENCODING {
        return Err(NativeReplayError::InvalidSource(format!(
            "schema {expected_name} uses encoding {} instead of {MESSAGE_ENCODING}",
            signature.encoding
        )));
    }
    if signature.name != expected_name {
        return Err(NativeReplayError::InvalidSource(format!(
            "schema name {} does not match {expected_name}",
            signature.name
        )));
    }
    if signature.data != expected_data
        && !accepted_schema_data(&signature.name).is_some_and(|data| signature.data == data)
    {
        return Err(NativeReplayError::InvalidSource(format!(
            "schema {expected_name} does not match its expected binary layout"
        )));
    }
    Ok(())
}

fn topic_for_schema(signature: &SchemaSignature) -> Option<(&'static str, &'static [u8])> {
    match signature.name.as_str() {
        EVENT_SCHEMA_NAME => Some((EVENT_SCHEMA_NAME, EVENT_SCHEMA)),
        TRIGGER_SCHEMA_NAME => Some((TRIGGER_SCHEMA_NAME, TRIGGER_SCHEMA)),
        RATE_SCHEMA_NAME => Some((RATE_SCHEMA_NAME, RATE_SCHEMA)),
        FRAME_SCHEMA_NAME => Some((FRAME_SCHEMA_NAME, FRAME_SCHEMA)),
        PIEZO_SCHEMA_NAME => Some((PIEZO_SCHEMA_NAME, PIEZO_SCHEMA)),
        LVDT_SCHEMA_NAME => Some((LVDT_SCHEMA_NAME, LVDT_SCHEMA)),
        CLOCK_ANCHOR_SCHEMA_NAME => Some((CLOCK_ANCHOR_SCHEMA_NAME, CLOCK_ANCHOR_SCHEMA)),
        _ => None,
    }
}

pub(crate) fn validate_channel(
    signature: &ChannelSignature,
    schema: &SchemaSignature,
    geometry: SensorGeometry,
) -> NativeReplayResult<()> {
    let Some((expected_name, _)) = expected_schema(&signature.topic) else {
        return Err(NativeReplayError::InvalidSource(format!(
            "unsupported channel topic {}",
            signature.topic
        )));
    };
    if signature.message_encoding != MESSAGE_ENCODING {
        return Err(NativeReplayError::InvalidSource(format!(
            "channel {} uses encoding {} instead of {MESSAGE_ENCODING}",
            signature.topic, signature.message_encoding
        )));
    }
    if schema.name != expected_name {
        return Err(NativeReplayError::InvalidSource(format!(
            "channel {} references schema {} instead of {expected_name}",
            signature.topic, schema.name
        )));
    }
    for (key, expected) in [
        ("sensor_width", geometry.width()),
        ("sensor_height", geometry.height()),
    ] {
        if let Some(value) = signature.metadata.get(key) {
            let parsed = value.parse::<u32>().map_err(|error| {
                NativeReplayError::InvalidSource(format!(
                    "channel {} {key} is invalid: {error}",
                    signature.topic
                ))
            })?;
            if parsed != expected {
                return Err(NativeReplayError::InvalidSource(format!(
                    "channel {} {key} {parsed} disagrees with run_stats {expected}",
                    signature.topic
                )));
            }
        }
    }
    Ok(())
}

pub(crate) fn read_metadata(
    source: &SourceFile,
    summary: Option<&mcap::Summary>,
) -> NativeReplayResult<BTreeMap<String, BTreeMap<String, String>>> {
    let mut metadata = BTreeMap::new();
    match summary {
        Some(summary) => {
            for index in &summary.metadata_indexes {
                let record = read_metadata_record(source.bytes(), index)?;
                insert_metadata(&mut metadata, record)?;
            }
        }
        None => {
            let bytes = source.bytes();
            let footer = footer(bytes)?;
            let footer_start = bytes
                .len()
                .checked_sub(8 + 29)
                .ok_or_else(|| NativeReplayError::InvalidSource("MCAP is too short".to_owned()))?;
            let data_end = if footer.summary_start == 0 {
                footer_start
            } else {
                usize::try_from(footer.summary_start).map_err(|source| {
                    NativeReplayError::IntegerConversion {
                        context: "MCAP summary offset",
                        source,
                    }
                })?
            };
            let data = bytes.get(8..data_end).ok_or_else(|| {
                NativeReplayError::InvalidSource("MCAP data section is out of bounds".to_owned())
            })?;
            visit_records(data, |record| {
                if let mcap::records::Record::Metadata(record) = record {
                    insert_metadata(&mut metadata, record)?;
                }
                Ok(())
            })?;
        }
    }
    Ok(metadata)
}

pub(crate) fn read_device_attachment(
    source: &SourceFile,
    summary: Option<&mcap::Summary>,
) -> NativeReplayResult<Option<Vec<u8>>> {
    let Some(summary) = summary else {
        return Ok(None);
    };
    let mut attachment = None;
    for index in &summary.attachment_indexes {
        let record = mcap::read::attachment(source.bytes(), index)?;
        if record.name != "device.pcapmsg" {
            continue;
        }
        if record.data.len() > crate::MAX_DEVICE_ATTACHMENT_BYTES {
            return Err(NativeReplayError::LimitExceeded(format!(
                "device attachment exceeds {} bytes",
                crate::MAX_DEVICE_ATTACHMENT_BYTES
            )));
        }
        if attachment.replace(record.data.into_owned()).is_some() {
            return Err(NativeReplayError::InvalidSource(
                "MCAP contains more than one device attachment".to_owned(),
            ));
        }
    }
    Ok(attachment)
}

fn insert_metadata(
    metadata: &mut BTreeMap<String, BTreeMap<String, String>>,
    record: mcap::records::Metadata,
) -> NativeReplayResult<()> {
    if metadata.len() >= MAX_METADATA_RECORDS {
        return Err(NativeReplayError::LimitExceeded(
            "metadata record count".to_owned(),
        ));
    }
    if metadata
        .insert(record.name.clone(), record.metadata)
        .is_some()
    {
        return Err(NativeReplayError::InvalidSource(format!(
            "MCAP contains duplicate {} metadata",
            record.name
        )));
    }
    Ok(())
}

pub(crate) fn sensor_geometry(
    metadata: &BTreeMap<String, BTreeMap<String, String>>,
) -> NativeReplayResult<SensorGeometry> {
    let run_stats = metadata.get("run_stats").ok_or_else(|| {
        NativeReplayError::InvalidSource("MCAP is missing run_stats metadata".to_owned())
    })?;
    let width = metadata_u32(run_stats, "sensor_width")?;
    let height = metadata_u32(run_stats, "sensor_height")?;
    let geometry =
        SensorGeometry::new_bounded(width, height, native_stream_types::UINT16_SENSOR_BOUNDS)
            .map_err(|error| {
                NativeReplayError::InvalidSource(format!(
                    "run_stats geometry is outside the uint16 sensor bounds: {error}"
                ))
            })?;
    if let Some(bench) = metadata.get("bench") {
        for (key, value) in [
            ("sensor_width", geometry.width()),
            ("sensor_height", geometry.height()),
        ] {
            if let Some(encoded) = bench.get(key) {
                let parsed = encoded.parse::<u32>().map_err(|error| {
                    NativeReplayError::InvalidSource(format!("bench {key} is invalid: {error}"))
                })?;
                if parsed != value {
                    return Err(NativeReplayError::InvalidSource(format!(
                        "bench and run_stats disagree on {key}: {parsed} versus {value}"
                    )));
                }
            }
        }
    }
    Ok(geometry)
}

pub(crate) fn expected_counts(
    metadata: &BTreeMap<String, BTreeMap<String, String>>,
) -> NativeReplayResult<(Option<u64>, Option<u64>)> {
    let Some(run_stats) = metadata.get("run_stats") else {
        return Ok((None, None));
    };
    let events = run_stats
        .get("events_total")
        .map(|value| parse_u64(value, "events_total"))
        .transpose()?;
    let triggers = run_stats
        .get("triggers_total")
        .map(|value| parse_u64(value, "triggers_total"))
        .transpose()?;
    Ok((events, triggers))
}

fn parse_u64(value: &str, key: &str) -> NativeReplayResult<u64> {
    value.parse::<u64>().map_err(|error| {
        NativeReplayError::InvalidSource(format!("run_stats {key} is invalid: {error}"))
    })
}

fn metadata_u32(metadata: &BTreeMap<String, String>, key: &str) -> NativeReplayResult<u32> {
    let value = metadata
        .get(key)
        .ok_or_else(|| NativeReplayError::InvalidSource(format!("run_stats is missing {key}")))?;
    value.parse::<u32>().map_err(|error| {
        NativeReplayError::InvalidSource(format!("run_stats {key} is invalid: {error}"))
    })
}
