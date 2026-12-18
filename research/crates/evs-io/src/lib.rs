mod metadata;

use evs_schema::{EventCd, SensorGeometry, TrialMeta, TriggerEvent};
use metadata::{
    BENCH_METADATA_NAME, COMPLETION_ATTACHMENT_NAME, CONFIGURATION_METADATA_NAME,
    CONFIGURATION_STATE_ATTACHMENT_NAME, CONTEXT_METADATA_NAME, DEVICE_ATTACHMENT_NAME,
    DEVICE_CAPABILITIES_ATTACHMENT_NAME, FLATBUFFERS_MEDIA_TYPE, RUN_STATS_METADATA_NAME,
    bench_metadata, completion_attachment_payload, device_attachment_payload,
    parse_completion_attachment, parse_device_attachment, recording_context_metadata,
    trial_geometry, trial_meta_from_native, validate_bench, validate_configuration,
    validate_flatbuffer_attachment,
};
use native_stream_types::MAX_NATIVE_BATCH_EVENTS;
use native_stream_types::mcap_contract::{
    ChannelSpec, EVENT_CHANNEL, EVENT_HEADER_BYTES, EVENT_RECORD_BYTES, FRAME_CHANNEL,
    MESSAGE_ENCODING, PIEZO_CHANNEL, RATE_CHANNEL, RATE_RECORD_BYTES, TRIGGER_CHANNEL,
    TRIGGER_RECORD_BYTES,
};
use native_stream_types::recording_context::RecordingContext;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io::{Seek, Write},
    path::Path,
    time::Instant,
};

pub const EVENTS_TOPIC: &str = EVENT_CHANNEL.topic;
pub const TRIGGERS_TOPIC: &str = TRIGGER_CHANNEL.topic;
pub const RATES_TOPIC: &str = RATE_CHANNEL.topic;
pub const SNAPSHOTS_TOPIC: &str = FRAME_CHANNEL.topic;
pub const EVENTS_SCHEMA_NAME: &str = EVENT_CHANNEL.schema_name;
pub const TRIGGERS_SCHEMA_NAME: &str = TRIGGER_CHANNEL.schema_name;
pub const RATES_SCHEMA_NAME: &str = RATE_CHANNEL.schema_name;
pub const SNAPSHOTS_SCHEMA_NAME: &str = FRAME_CHANNEL.schema_name;
pub const MSG_ENCODING: &str = MESSAGE_ENCODING;

#[derive(Debug, thiserror::Error)]
pub enum BatchError {
    #[error("bad magic bytes")]
    BadMagic,
    #[error("truncated batch: need at least {need} bytes, got {got}")]
    Truncated { need: usize, got: usize },
    #[error("record count mismatch: header says {declared}, buffer fits {fits}")]
    CountMismatch { declared: usize, fits: usize },
    #[error("batch contains {count} records, maximum is {max}")]
    TooManyRecords { count: usize, max: usize },
    #[error("event timestamps must be nondecreasing")]
    NonMonotonicEvents,
    #[error("trigger timestamps must be nondecreasing")]
    NonMonotonicTriggers,
    #[error("rate window timestamps must be nondecreasing")]
    NonMonotonicRates,
    #[error("snapshot timestamps must be nondecreasing")]
    NonMonotonicSnapshots,
    #[error("event timestamp span {span} exceeds the 32-bit batch delta")]
    TimestampSpan { span: u64 },
    #[error("timestamp addition overflow")]
    TimestampOverflow,
    #[error("unexpected trailing batch data: expected {expected} bytes, got {got}")]
    TrailingData { expected: usize, got: usize },
    #[error("invalid boolean value {0}")]
    InvalidBoolean(u8),
    #[error("invalid reserved byte in event record")]
    ReservedByte,
    #[error("invalid snapshot dimensions {width}x{height}")]
    InvalidDimensions { width: u16, height: u16 },
    #[error("invalid rate value")]
    InvalidRate,
    #[error("empty batch has a nonzero timestamp base")]
    EmptyBatchBase,
    #[error("event coordinate ({x}, {y}) exceeds geometry {width}x{height}")]
    CoordinateOutOfBounds {
        x: u16,
        y: u16,
        width: u16,
        height: u16,
    },
    #[error("batch record length overflows usize")]
    LengthOverflow,
}

const TRIGGERS_HEADER: usize = 4 + 4;
const RATES_HEADER: usize = 4 + 4;
const SNAPSHOT_HEADER: usize = 4 + 8 + 2 + 2;

fn le_u<const N: usize>(bytes: &[u8]) -> Result<[u8; N], BatchError> {
    if bytes.len() < N {
        return Err(BatchError::Truncated {
            need: N,
            got: bytes.len(),
        });
    }
    let mut output = [0_u8; N];
    let Some(prefix) = bytes.get(..N) else {
        return Err(BatchError::Truncated {
            need: N,
            got: bytes.len(),
        });
    };
    output.copy_from_slice(prefix);
    Ok(output)
}

fn le_u16(bytes: &[u8]) -> Result<u16, BatchError> {
    Ok(u16::from_le_bytes(le_u::<2>(bytes)?))
}

fn le_u32(bytes: &[u8]) -> Result<u32, BatchError> {
    Ok(u32::from_le_bytes(le_u::<4>(bytes)?))
}

fn le_u64(bytes: &[u8]) -> Result<u64, BatchError> {
    Ok(u64::from_le_bytes(le_u::<8>(bytes)?))
}

fn contract_magic(schema: &[u8]) -> Result<[u8; 4], BatchError> {
    let bytes = schema.get(..4).ok_or(BatchError::BadMagic)?;
    let magic = *bytes.first_chunk::<4>().ok_or(BatchError::BadMagic)?;
    Ok(magic)
}

fn check_record_count(count: usize) -> Result<(), BatchError> {
    if count > MAX_NATIVE_BATCH_EVENTS {
        return Err(BatchError::TooManyRecords {
            count,
            max: MAX_NATIVE_BATCH_EVENTS,
        });
    }
    Ok(())
}

pub fn pack_events(events: &[EventCd]) -> Result<Vec<u8>, BatchError> {
    check_record_count(events.len())?;
    let t_start = events.first().map_or(0, |event| event.t_sensor_us);
    ensure_ordered_batch(
        &[],
        events,
        |e| e.t_sensor_us,
        BatchError::NonMonotonicEvents,
    )?;
    if let Some(last) = events.last() {
        let span = last.t_sensor_us - t_start;
        if span > u64::from(u32::MAX) {
            return Err(BatchError::TimestampSpan { span });
        }
    }
    let mut b = Vec::with_capacity(EVENT_HEADER_BYTES + events.len() * EVENT_RECORD_BYTES);
    b.extend_from_slice(&contract_magic(EVENT_CHANNEL.schema)?);
    b.extend_from_slice(&(events.len() as u32).to_le_bytes());
    b.extend_from_slice(&t_start.to_le_bytes());
    for e in events {
        let offset_us = e.t_sensor_us - t_start;
        b.extend_from_slice(&(offset_us as u32).to_le_bytes());
        b.extend_from_slice(&e.x.to_le_bytes());
        b.extend_from_slice(&e.y.to_le_bytes());
        b.push(e.polarity as u8);
        b.push(0);
    }
    Ok(b)
}

pub fn unpack_events(data: &[u8]) -> Result<Vec<EventCd>, BatchError> {
    let magic = contract_magic(EVENT_CHANNEL.schema)?;
    let (body, n) = declared_records::<{ EVENT_HEADER_BYTES }, { EVENT_RECORD_BYTES }>(
        data,
        magic.as_slice(),
    )?;
    check_record_count(n)?;
    let t_start = data
        .get(8..16)
        .ok_or(BatchError::Truncated {
            need: EVENT_HEADER_BYTES,
            got: data.len(),
        })
        .and_then(le_u64)?;
    if n == 0 && t_start != 0 {
        return Err(BatchError::EmptyBatchBase);
    }
    let data = body;
    let mut out = Vec::with_capacity(n);
    for r in data.as_chunks::<{ EVENT_RECORD_BYTES }>().0.iter().take(n) {
        let [d0, d1, d2, d3, x0, x1, y0, y1, polarity, padding] = *r;
        if polarity > 1 {
            return Err(BatchError::InvalidBoolean(polarity));
        }
        if padding != 0 {
            return Err(BatchError::ReservedByte);
        }
        let offset = u64::from(u32::from_le_bytes([d0, d1, d2, d3]));
        let t_sensor_us = t_start
            .checked_add(offset)
            .ok_or(BatchError::TimestampOverflow)?;
        if out
            .last()
            .is_some_and(|previous: &EventCd| previous.t_sensor_us > t_sensor_us)
        {
            return Err(BatchError::NonMonotonicEvents);
        }
        out.push(EventCd {
            t_sensor_us,
            x: u16::from_le_bytes([x0, x1]),
            y: u16::from_le_bytes([y0, y1]),
            polarity: polarity != 0,
        });
    }
    Ok(out)
}

pub fn pack_triggers(triggers: &[TriggerEvent]) -> Result<Vec<u8>, BatchError> {
    check_record_count(triggers.len())?;
    ensure_ordered_batch(
        &[],
        triggers,
        |t| t.t_sensor_us,
        BatchError::NonMonotonicTriggers,
    )?;
    let mut b = Vec::with_capacity(TRIGGERS_HEADER + triggers.len() * TRIGGER_RECORD_BYTES);
    b.extend_from_slice(&contract_magic(TRIGGER_CHANNEL.schema)?);
    b.extend_from_slice(&(triggers.len() as u32).to_le_bytes());
    for t in triggers {
        b.extend_from_slice(&t.t_sensor_us.to_le_bytes());
        b.push(t.id);
        b.push(t.rising as u8);
    }
    Ok(b)
}

pub fn unpack_triggers(data: &[u8]) -> Result<Vec<TriggerEvent>, BatchError> {
    let magic = contract_magic(TRIGGER_CHANNEL.schema)?;
    let (data, n) = declared_records::<TRIGGERS_HEADER, { TRIGGER_RECORD_BYTES }>(
        data,
        magic.as_slice(),
    )?;
    check_record_count(n)?;
    let mut out = Vec::with_capacity(n);
    for r in data
        .as_chunks::<{ TRIGGER_RECORD_BYTES }>()
        .0
        .iter()
        .take(n)
    {
        let [t0, t1, t2, t3, t4, t5, t6, t7, id, rising] = *r;
        if rising > 1 {
            return Err(BatchError::InvalidBoolean(rising));
        }
        let t_sensor_us = u64::from_le_bytes([t0, t1, t2, t3, t4, t5, t6, t7]);
        if out
            .last()
            .is_some_and(|previous: &TriggerEvent| previous.t_sensor_us > t_sensor_us)
        {
            return Err(BatchError::NonMonotonicTriggers);
        }
        out.push(TriggerEvent {
            t_sensor_us,
            id,
            rising: rising != 0,
        });
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RateRecord {
    pub window_center_sensor_us: u64,
    pub total_hz: f32,
    pub on_hz: f32,
    pub off_hz: f32,
    pub trig_rising_hz: f32,
}

impl RateRecord {
    fn is_valid(self) -> bool {
        [self.total_hz, self.on_hz, self.off_hz, self.trig_rising_hz]
            .into_iter()
            .all(|value| value.is_finite() && value >= 0.0)
    }
}

pub fn pack_rates(samples: &[RateRecord]) -> Result<Vec<u8>, BatchError> {
    check_record_count(samples.len())?;
    ensure_ordered_batch(
        &[],
        samples,
        |s| s.window_center_sensor_us,
        BatchError::NonMonotonicRates,
    )?;
    if samples.iter().any(|sample| !sample.is_valid()) {
        return Err(BatchError::InvalidRate);
    }
    let mut b = Vec::with_capacity(RATES_HEADER + samples.len() * RATE_RECORD_BYTES);
    b.extend_from_slice(&contract_magic(RATE_CHANNEL.schema)?);
    b.extend_from_slice(&(samples.len() as u32).to_le_bytes());
    for s in samples {
        b.extend_from_slice(&s.window_center_sensor_us.to_le_bytes());
        b.extend_from_slice(&s.total_hz.to_le_bytes());
        b.extend_from_slice(&s.on_hz.to_le_bytes());
        b.extend_from_slice(&s.off_hz.to_le_bytes());
        b.extend_from_slice(&s.trig_rising_hz.to_le_bytes());
    }
    Ok(b)
}

pub fn unpack_rates(data: &[u8]) -> Result<Vec<RateRecord>, BatchError> {
    let magic = contract_magic(RATE_CHANNEL.schema)?;
    let (data, n) = declared_records::<RATES_HEADER, { RATE_RECORD_BYTES }>(
        data,
        magic.as_slice(),
    )?;
    check_record_count(n)?;
    let mut out = Vec::with_capacity(n);
    for r in data.as_chunks::<{ RATE_RECORD_BYTES }>().0.iter().take(n) {
        let record_bytes = r.as_slice();
        let record = RateRecord {
            window_center_sensor_us: u64::from_le_bytes(le_u::<8>(
                record_bytes.get(0..8).ok_or(BatchError::Truncated {
                    need: 8,
                    got: record_bytes.len(),
                })?,
            )?),
            total_hz: f32::from_le_bytes(le_u::<4>(
                record_bytes.get(8..12).ok_or(BatchError::Truncated {
                    need: 12,
                    got: record_bytes.len(),
                })?,
            )?),
            on_hz: f32::from_le_bytes(le_u::<4>(
                record_bytes.get(12..16).ok_or(BatchError::Truncated {
                    need: 16,
                    got: record_bytes.len(),
                })?,
            )?),
            off_hz: f32::from_le_bytes(le_u::<4>(
                record_bytes.get(16..20).ok_or(BatchError::Truncated {
                    need: 20,
                    got: record_bytes.len(),
                })?,
            )?),
            trig_rising_hz: f32::from_le_bytes(le_u::<4>(
                record_bytes.get(20..24).ok_or(BatchError::Truncated {
                    need: 24,
                    got: record_bytes.len(),
                })?,
            )?),
        };
        if !record.is_valid() {
            return Err(BatchError::InvalidRate);
        }
        if out.last().is_some_and(|previous: &RateRecord| {
            previous.window_center_sensor_us > record.window_center_sensor_us
        }) {
            return Err(BatchError::NonMonotonicRates);
        }
        out.push(record);
    }
    Ok(out)
}

#[derive(Clone, Debug, PartialEq)]
pub struct SnapshotFrame {
    pub frame_center_sensor_us: u64,
    pub width: u16,
    pub height: u16,
    pub rgb8_row_major: Vec<u8>,
}

pub fn pack_snapshot(frame: &SnapshotFrame) -> Result<Vec<u8>, BatchError> {
    let expected = snapshot_rgb_len(frame.width, frame.height)?;
    if frame.rgb8_row_major.len() != expected {
        return Err(BatchError::CountMismatch {
            declared: expected,
            fits: frame.rgb8_row_major.len(),
        });
    }
    let mut b = Vec::with_capacity(SNAPSHOT_HEADER + expected);
    b.extend_from_slice(&contract_magic(FRAME_CHANNEL.schema)?);
    b.extend_from_slice(&frame.frame_center_sensor_us.to_le_bytes());
    b.extend_from_slice(&frame.width.to_le_bytes());
    b.extend_from_slice(&frame.height.to_le_bytes());
    b.extend_from_slice(&frame.rgb8_row_major);
    Ok(b)
}

pub fn unpack_snapshot(data: &[u8]) -> Result<SnapshotFrame, BatchError> {
    if data.len() < SNAPSHOT_HEADER {
        return Err(BatchError::Truncated {
            need: SNAPSHOT_HEADER,
            got: data.len(),
        });
    }
    let magic = contract_magic(FRAME_CHANNEL.schema)?;
    if data.get(..4) != Some(magic.as_slice()) {
        return Err(BatchError::BadMagic);
    }
    let width = le_u16(data.get(12..14).ok_or(BatchError::Truncated {
        need: SNAPSHOT_HEADER,
        got: data.len(),
    })?)?;
    let height = le_u16(data.get(14..16).ok_or(BatchError::Truncated {
        need: SNAPSHOT_HEADER,
        got: data.len(),
    })?)?;
    let expected = snapshot_rgb_len(width, height)?;
    let rgb = data
        .get(SNAPSHOT_HEADER..)
        .ok_or(BatchError::Truncated {
            need: SNAPSHOT_HEADER,
            got: data.len(),
        })?
        .to_vec();
    if rgb.len() != expected {
        return Err(BatchError::CountMismatch {
            declared: expected,
            fits: rgb.len(),
        });
    }
    Ok(SnapshotFrame {
        frame_center_sensor_us: le_u64(data.get(4..12).ok_or(BatchError::Truncated {
            need: SNAPSHOT_HEADER,
            got: data.len(),
        })?)?,
        width,
        height,
        rgb8_row_major: rgb,
    })
}

#[derive(Debug, thiserror::Error)]
pub enum TrialIoError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("mcap: {0}")]
    Mcap(#[from] mcap::McapError),
    #[error("summary unreadable ({source}); file may be an unclosed recording")]
    MalformedSummary {
        #[source]
        source: mcap::McapError,
    },
    #[error("file has no summary section (unclosed recording?)")]
    MissingSummary,
    #[error("metadata serialization: {0}")]
    MetaJson(#[from] serde_json::Error),
    #[error("packed batch: {0}")]
    Batch(#[from] BatchError),
    #[error("invalid trial metadata: {0}")]
    InvalidMeta(#[from] evs_schema::MetaError),
    #[error("attachment protocol: {0}")]
    AttachmentProtocol(#[from] capture_protocol_core::ProtocolError),
    #[error("invalid {name} attachment envelope: {source}")]
    AttachmentEnvelope {
        name: String,
        #[source]
        source: capture_protocol_core::ProtocolError,
    },
    #[error("output already exists: {}", .path.display())]
    OutputExists { path: std::path::PathBuf },
    #[error("output path aliases an input or profile file: {}", .path.display())]
    OutputAliasesInput { path: std::path::PathBuf },
    #[error("event count overflows uint64")]
    EventCountOverflow,
    #[error("trigger count overflows uint64")]
    TriggerCountOverflow,
    #[error("MCAP message sequence overflows uint32")]
    MessageSequenceOverflow,
    #[error("clock time precedes UNIX epoch: {source}")]
    Clock {
        #[source]
        source: std::time::SystemTimeError,
    },
    #[error("wall-clock nanoseconds exceed uint64: {nanos}")]
    ClockOverflow {
        nanos: u128,
        #[source]
        source: std::num::TryFromIntError,
    },
    #[error("MCAP is missing the required device.pcapmsg sensor geometry attachment")]
    MissingDeviceAttachment,
    #[error("MCAP configuration attachments have no recording_configuration metadata declaration")]
    ConfigurationWithoutMetadata,
    #[error("missing native bench metadata record")]
    MissingBenchMetadata,
    #[error("MCAP message references unknown channel {channel_id}")]
    UnknownChannel { channel_id: u16 },
    #[error("event coordinate ({x}, {y}) exceeds geometry {width}x{height}")]
    EventCoordinateOutOfBounds {
        x: u16,
        y: u16,
        width: u16,
        height: u16,
    },
    #[error(
        "frame dimensions {width}x{height} exceed geometry {geometry_width}x{geometry_height}"
    )]
    FrameDimensionsOutOfBounds {
        width: u16,
        height: u16,
        geometry_width: u16,
        geometry_height: u16,
    },
    #[error("invalid piezo payload: {source}")]
    PiezoPayload {
        #[source]
        source: native_stream_types::PiezoCodecError,
    },
    #[error("decoded event count {decoded} disagrees with run_stats {expected}")]
    EventCountMismatch { decoded: u64, expected: u64 },
    #[error("decoded trigger count {decoded} disagrees with run_stats {expected}")]
    TriggerCountMismatch { decoded: u64, expected: u64 },
    #[error("completion.pcapmsg declares {declared} events but decoded {decoded}")]
    CompletionEventCountMismatch { declared: u64, decoded: u64 },
    #[error("MCAP contains multiple {name} attachments")]
    DuplicateAttachment { name: String },
    #[error("MCAP {name} attachment has an unsupported media type")]
    UnsupportedAttachmentMediaType { name: String },
    #[error("MCAP contains duplicate {name} metadata")]
    DuplicateMetadata { name: String },
    #[error("MCAP summary statistics disagree with its indexes")]
    SummaryStatisticsMismatch,
    #[error("MCAP channel topic {topic} is not supported")]
    UnsupportedChannel { topic: String },
    #[error("MCAP has multiple channels named {topic}")]
    DuplicateChannelTopic { topic: String },
    #[error("channel {topic} uses message encoding {encoding}, expected speckle-bin-v1")]
    UnsupportedChannelEncoding { topic: String, encoding: String },
    #[error("channel {topic} has no schema")]
    MissingChannelSchema { topic: String },
    #[error("channel {topic} schema does not match {expected_schema}/speckle-bin-v1")]
    ChannelSchemaMismatch {
        topic: String,
        expected_schema: &'static str,
    },
    #[error("missing MCAP channel {topic}")]
    MissingChannel { topic: &'static str },
    #[error("{name} metadata has {count} fields, maximum is {limit}")]
    MetadataFieldLimit {
        name: String,
        count: usize,
        limit: usize,
    },
    #[error("{name} metadata field exceeds {limit} bytes or has an empty key")]
    MetadataFieldBounds { name: String, limit: usize },
    #[error("{name} metadata exceeds {limit} bytes")]
    MetadataByteLimit { name: String, limit: usize },
    #[error("{name} metadata is missing {key}")]
    MissingMetadataField { name: String, key: String },
    #[error("{name} metadata {key} value {value:?} is not an integer: {source}")]
    MetadataInvalidInteger {
        name: String,
        key: String,
        value: String,
        #[source]
        source: std::num::ParseIntError,
    },
    #[error("bench metadata {key} value {value:?} is not a boolean: {source}")]
    MetadataInvalidBoolean {
        key: &'static str,
        value: String,
        #[source]
        source: std::str::ParseBoolError,
    },
    #[error("{name} metadata is not valid JSON: {source}")]
    MetadataInvalidJson {
        name: &'static str,
        #[source]
        source: serde_json::Error,
    },
    #[error("{name} {key} {declared} disagrees with device attachment {expected}")]
    MetadataGeometryMismatch {
        name: String,
        key: &'static str,
        declared: u32,
        expected: u32,
    },
    #[error("invalid evt_format metadata value {value:?}")]
    InvalidEvtFormat { value: String },
    #[error("invalid sensor {axis} {value}: {source}")]
    InvalidSensorDimension {
        axis: &'static str,
        value: u32,
        #[source]
        source: std::num::TryFromIntError,
    },
    #[error("invalid {name} attachment: {source}")]
    InvalidAttachmentEnvelope {
        name: String,
        #[source]
        source: capture_protocol_core::ProtocolError,
    },
    #[error("MCAP {name} payload is not {expected}")]
    UnexpectedAttachmentPayload {
        name: String,
        expected: &'static str,
    },
    #[error("MCAP {name} {expected} payload is missing")]
    MissingAttachmentPayload {
        name: String,
        expected: &'static str,
    },
    #[error("MCAP device.pcapmsg geometry {width}x{height} is outside uint16 bounds")]
    InvalidDeviceGeometry { width: u32, height: u32 },
    #[error("MCAP completion.pcapmsg reports an incomplete recording: {error}")]
    IncompleteRecording { error: String },
    #[error("MCAP completion.pcapmsg elapsed_seconds must be finite and nonnegative")]
    InvalidCompletionElapsed,
    #[error("invalid recording_context metadata: {source}")]
    RecordingContext {
        #[source]
        source: native_stream_types::recording_context::RecordingContextError,
    },
}

pub struct TrialWriter<W: Write + Seek> {
    writer: mcap::Writer<W>,
    events_ch: u16,
    trig_ch: u16,
    rates_ch: u16,
    snapshot_ch: u16,
    sequence: u32,
    events_total: u64,
    triggers_total: u64,
    last_event_us: Option<u64>,
    last_trigger_us: Option<u64>,
    last_rate_us: Option<u64>,
    last_snapshot_us: Option<u64>,
    geometry: SensorGeometry,
    started: Instant,
}

impl TrialWriter<std::io::BufWriter<std::fs::File>> {
    pub fn create(path: &Path, meta: &TrialMeta) -> Result<Self, TrialIoError> {
        Self::create_with_overwrite(path, meta, false)
    }

    pub fn create_with_overwrite(
        path: &Path,
        meta: &TrialMeta,
        overwrite: bool,
    ) -> Result<Self, TrialIoError> {
        meta.validate()?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true);
        if overwrite {
            options.truncate(true).create(true);
        } else {
            options.create_new(true);
        }
        let file = options.open(path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                TrialIoError::OutputExists {
                    path: path.to_path_buf(),
                }
            } else {
                TrialIoError::Io(error)
            }
        })?;
        Self::into_writer(std::io::BufWriter::new(file), meta)
    }

    fn into_writer<W: Write + Seek>(
        sink: W,
        meta: &TrialMeta,
    ) -> Result<TrialWriter<W>, TrialIoError> {
        let mut writer = mcap::Writer::with_options(
            sink,
            mcap::WriteOptions::new().library("Prophesee Capture"),
        )?;
        let events_ch = add_contract_channel(&mut writer, &EVENT_CHANNEL)?;
        let trig_ch = add_contract_channel(&mut writer, &TRIGGER_CHANNEL)?;
        let rates_ch = add_contract_channel(&mut writer, &RATE_CHANNEL)?;
        let snapshot_ch = add_contract_channel(&mut writer, &FRAME_CHANNEL)?;
        let geometry = trial_geometry(meta);
        write_named_metadata(
            &mut writer,
            BENCH_METADATA_NAME,
            bench_metadata(meta, geometry)?,
        )?;
        write_named_metadata(
            &mut writer,
            CONTEXT_METADATA_NAME,
            recording_context_metadata(meta)?,
        )?;
        let log_time = wall_clock_nanos()?;
        let device_payload = device_attachment_payload(meta, geometry)?;
        writer.attach(&mcap::Attachment {
            log_time,
            create_time: log_time,
            name: DEVICE_ATTACHMENT_NAME.to_string(),
            media_type: FLATBUFFERS_MEDIA_TYPE.to_string(),
            data: std::borrow::Cow::Owned(device_payload),
        })?;
        Ok(TrialWriter {
            writer,
            events_ch,
            trig_ch,
            rates_ch,
            snapshot_ch,
            sequence: 0,
            events_total: 0,
            triggers_total: 0,
            last_event_us: None,
            last_trigger_us: None,
            last_rate_us: None,
            last_snapshot_us: None,
            geometry,
            started: Instant::now(),
        })
    }

    pub fn attach_biases(&mut self, bytes: &[u8]) -> Result<(), TrialIoError> {
        let attachment = mcap::Attachment {
            log_time: wall_clock_nanos()?,
            create_time: 0,
            name: "biases".to_string(),
            media_type: "application/octet-stream".to_string(),
            data: std::borrow::Cow::Borrowed(bytes),
        };
        self.writer.attach(&attachment)?;
        Ok(())
    }

    pub fn write_events(&mut self, events: &[EventCd]) -> Result<(), TrialIoError> {
        if events.is_empty() {
            return Ok(());
        }
        let Some(first_event) = events.first() else {
            return Ok(());
        };
        let first = first_event.t_sensor_us;
        if self.last_event_us.is_some_and(|previous| first < previous) {
            return Err(BatchError::NonMonotonicEvents.into());
        }
        for event in events {
            if event.x >= self.geometry.width || event.y >= self.geometry.height {
                return Err(BatchError::CoordinateOutOfBounds {
                    x: event.x,
                    y: event.y,
                    width: self.geometry.width,
                    height: self.geometry.height,
                }
                .into());
            }
        }
        let mut written = 0_u64;
        for chunk in events.chunks(MAX_NATIVE_BATCH_EVENTS) {
            self.write_batch(self.events_ch, &pack_events(chunk)?)?;
            written = written
                .checked_add(chunk.len() as u64)
                .ok_or(TrialIoError::EventCountOverflow)?;
        }
        self.events_total = self
            .events_total
            .checked_add(written)
            .ok_or(TrialIoError::EventCountOverflow)?;
        self.last_event_us = events.last().map(|event| event.t_sensor_us);
        Ok(())
    }

    pub fn write_triggers(&mut self, triggers: &[TriggerEvent]) -> Result<(), TrialIoError> {
        if triggers.is_empty() {
            return Ok(());
        }
        let Some(first_trigger) = triggers.first() else {
            return Ok(());
        };
        let first = first_trigger.t_sensor_us;
        if self
            .last_trigger_us
            .is_some_and(|previous| first < previous)
        {
            return Err(BatchError::NonMonotonicTriggers.into());
        }
        let mut written = 0_u64;
        for chunk in triggers.chunks(MAX_NATIVE_BATCH_EVENTS) {
            self.write_batch(self.trig_ch, &pack_triggers(chunk)?)?;
            written = written
                .checked_add(chunk.len() as u64)
                .ok_or(TrialIoError::TriggerCountOverflow)?;
        }
        self.triggers_total = self
            .triggers_total
            .checked_add(written)
            .ok_or(TrialIoError::TriggerCountOverflow)?;
        self.last_trigger_us = triggers.last().map(|trigger| trigger.t_sensor_us);
        Ok(())
    }

    pub fn write_rates(&mut self, samples: &[RateRecord]) -> Result<(), TrialIoError> {
        if samples.is_empty() {
            return Ok(());
        }
        let Some(first_sample) = samples.first() else {
            return Ok(());
        };
        let first = first_sample.window_center_sensor_us;
        if self.last_rate_us.is_some_and(|previous| first < previous) {
            return Err(BatchError::NonMonotonicRates.into());
        }
        for chunk in samples.chunks(MAX_NATIVE_BATCH_EVENTS) {
            self.write_batch(self.rates_ch, &pack_rates(chunk)?)?;
        }
        self.last_rate_us = samples.last().map(|sample| sample.window_center_sensor_us);
        Ok(())
    }

    pub fn write_snapshot(&mut self, frame: &SnapshotFrame) -> Result<(), TrialIoError> {
        if self
            .last_snapshot_us
            .is_some_and(|previous| frame.frame_center_sensor_us < previous)
        {
            return Err(BatchError::NonMonotonicSnapshots.into());
        }
        if frame.width > self.geometry.width || frame.height > self.geometry.height {
            return Err(BatchError::InvalidDimensions {
                width: frame.width,
                height: frame.height,
            }
            .into());
        }
        self.write_batch(self.snapshot_ch, &pack_snapshot(frame)?)?;
        self.last_snapshot_us = Some(frame.frame_center_sensor_us);
        Ok(())
    }

    fn write_batch(&mut self, channel_id: u16, batch: &[u8]) -> Result<(), TrialIoError> {
        let now = wall_clock_nanos()?;
        let header = mcap::records::MessageHeader {
            channel_id,
            sequence: self.sequence,
            log_time: now,
            publish_time: now,
        };
        self.sequence = self
            .sequence
            .checked_add(1)
            .ok_or(TrialIoError::MessageSequenceOverflow)?;
        self.writer.write_to_known_channel(&header, batch)?;
        Ok(())
    }

    pub fn finish(mut self, stats_json: &str) -> Result<(), TrialIoError> {
        let mut md = BTreeMap::new();
        md.insert("sensor_width".into(), self.geometry.width.to_string());
        md.insert("sensor_height".into(), self.geometry.height.to_string());
        md.insert("events_total".into(), self.events_total.to_string());
        md.insert("triggers_total".into(), self.triggers_total.to_string());
        md.insert("json".into(), stats_json.to_string());
        write_named_metadata(&mut self.writer, RUN_STATS_METADATA_NAME, md)?;
        let completion =
            completion_attachment_payload(self.events_total, self.started.elapsed().as_secs_f64())?;
        let log_time = wall_clock_nanos()?;
        self.writer.attach(&mcap::Attachment {
            log_time,
            create_time: log_time,
            name: COMPLETION_ATTACHMENT_NAME.to_string(),
            media_type: FLATBUFFERS_MEDIA_TYPE.to_string(),
            data: std::borrow::Cow::Owned(completion),
        })?;
        self.writer.finish()?;
        Ok(())
    }
}

fn add_contract_channel<W: Write + Seek>(
    writer: &mut mcap::Writer<W>,
    spec: &ChannelSpec,
) -> Result<u16, TrialIoError> {
    let schema = writer.add_schema(spec.schema_name, MESSAGE_ENCODING, spec.schema)?;
    Ok(writer.add_channel(schema, spec.topic, MESSAGE_ENCODING, &BTreeMap::new())?)
}

fn write_named_metadata<W: Write + Seek>(
    writer: &mut mcap::Writer<W>,
    name: &str,
    map: BTreeMap<String, String>,
) -> Result<(), TrialIoError> {
    let record = mcap::records::Metadata {
        name: name.to_string(),
        metadata: map,
    };
    writer.write_metadata(&record)?;
    Ok(())
}

fn wall_clock_nanos() -> Result<u64, TrialIoError> {
    nanos_since_epoch(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH))
}

fn nanos_since_epoch(
    elapsed: Result<std::time::Duration, std::time::SystemTimeError>,
) -> Result<u64, TrialIoError> {
    let elapsed = elapsed.map_err(|source| TrialIoError::Clock { source })?;
    let nanos = elapsed.as_nanos();
    u64::try_from(nanos).map_err(|source| TrialIoError::ClockOverflow { nanos, source })
}

pub struct Trial {
    pub meta: TrialMeta,
    pub stats_json: Option<String>,
    pub events: Vec<EventCd>,
    pub triggers: Vec<TriggerEvent>,
    pub rates: Vec<RateRecord>,
    pub snapshots: Vec<SnapshotFrame>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum TrialTopic {
    Events,
    Triggers,
    Rates,
    Frames,
    Piezo,
}

impl TrialTopic {
    fn label(self) -> &'static str {
        match self {
            Self::Events => EVENT_CHANNEL.topic,
            Self::Triggers => TRIGGER_CHANNEL.topic,
            Self::Rates => RATE_CHANNEL.topic,
            Self::Frames => FRAME_CHANNEL.topic,
            Self::Piezo => PIEZO_CHANNEL.topic,
        }
    }
}

fn channel_spec(topic: &str) -> Option<(TrialTopic, ChannelSpec)> {
    if topic == EVENT_CHANNEL.topic {
        Some((TrialTopic::Events, EVENT_CHANNEL))
    } else if topic == TRIGGER_CHANNEL.topic {
        Some((TrialTopic::Triggers, TRIGGER_CHANNEL))
    } else if topic == RATE_CHANNEL.topic {
        Some((TrialTopic::Rates, RATE_CHANNEL))
    } else if topic == FRAME_CHANNEL.topic {
        Some((TrialTopic::Frames, FRAME_CHANNEL))
    } else if topic == PIEZO_CHANNEL.topic {
        Some((TrialTopic::Piezo, PIEZO_CHANNEL))
    } else {
        None
    }
}

pub fn read_trial(path: &Path) -> Result<Trial, TrialIoError> {
    let data = std::fs::read(path)?;
    read_trial_bytes(&data)
}

pub fn read_trial_bytes(data: &[u8]) -> Result<Trial, TrialIoError> {
    let summary = read_summary(data)?;
    let metadata = read_metadata_map(data, &summary)?;
    let context = parse_recording_context(&metadata)?;
    let attachments = read_attachments(data, &summary)?;
    let device = attachments
        .device
        .ok_or(TrialIoError::MissingDeviceAttachment)?;
    if attachments.configuration_attached && !metadata.contains_key(CONFIGURATION_METADATA_NAME) {
        return Err(TrialIoError::ConfigurationWithoutMetadata);
    }
    validate_geometry_metadata(&metadata, &device)?;
    validate_summary_statistics(&summary)?;
    let channel_topics = validate_channels(&summary, device.geometry)?;
    let bench = metadata
        .get(BENCH_METADATA_NAME)
        .ok_or(TrialIoError::MissingBenchMetadata)?;
    let meta = trial_meta_from_native(bench, context.as_ref(), &device)?;
    let stats_json = match metadata.get(RUN_STATS_METADATA_NAME) {
        Some(stats) => Some(match stats.get("json") {
            Some(json) => json.clone(),
            None => serde_json::to_string(stats)?,
        }),
        None => None,
    };

    let mut events = vec![];
    let mut triggers = vec![];
    let mut rates = vec![];
    let mut snapshots = vec![];
    for msg in mcap::MessageStream::new(data)? {
        let msg = msg?;
        let topic = channel_topics.get(&msg.channel.id).ok_or(TrialIoError::UnknownChannel {
            channel_id: msg.channel.id,
        })?;
        match topic {
            TrialTopic::Events => {
                let batch = unpack_events(&msg.data)?;
                for event in &batch {
                    if event.x >= device.geometry.width || event.y >= device.geometry.height {
                        return Err(TrialIoError::EventCoordinateOutOfBounds {
                            x: event.x,
                            y: event.y,
                            width: device.geometry.width,
                            height: device.geometry.height,
                        });
                    }
                }
                ensure_ordered_batch(
                    &events,
                    &batch,
                    |event| event.t_sensor_us,
                    BatchError::NonMonotonicEvents,
                )?;
                events.extend(batch);
            }
            TrialTopic::Triggers => {
                let batch = unpack_triggers(&msg.data)?;
                ensure_ordered_batch(
                    &triggers,
                    &batch,
                    |trigger| trigger.t_sensor_us,
                    BatchError::NonMonotonicTriggers,
                )?;
                triggers.extend(batch);
            }
            TrialTopic::Rates => {
                let batch = unpack_rates(&msg.data)?;
                ensure_ordered_batch(
                    &rates,
                    &batch,
                    |sample| sample.window_center_sensor_us,
                    BatchError::NonMonotonicRates,
                )?;
                rates.extend(batch);
            }
            TrialTopic::Frames => {
                let frame = unpack_snapshot(&msg.data)?;
                if frame.width > device.geometry.width || frame.height > device.geometry.height {
                    return Err(TrialIoError::FrameDimensionsOutOfBounds {
                        width: frame.width,
                        height: frame.height,
                        geometry_width: device.geometry.width,
                        geometry_height: device.geometry.height,
                    });
                }
                if snapshots.last().is_some_and(|previous: &SnapshotFrame| {
                    previous.frame_center_sensor_us > frame.frame_center_sensor_us
                }) {
                    return Err(BatchError::NonMonotonicSnapshots.into());
                }
                snapshots.push(frame);
            }
            TrialTopic::Piezo => {
                native_stream_types::decode_piezo_batch(&msg.data)
                    .map_err(|source| TrialIoError::PiezoPayload { source })?;
            }
        }
    }
    if let Some(stats) = metadata.get(RUN_STATS_METADATA_NAME) {
        let expected_events = parse_required_metadata_u64(stats, "events_total")?;
        if expected_events != events.len() as u64 {
            return Err(TrialIoError::EventCountMismatch {
                decoded: events.len() as u64,
                expected: expected_events,
            });
        }
        let expected_triggers = parse_required_metadata_u64(stats, "triggers_total")?;
        if expected_triggers != triggers.len() as u64 {
            return Err(TrialIoError::TriggerCountMismatch {
                decoded: triggers.len() as u64,
                expected: expected_triggers,
            });
        }
    }
    if let Some(expected_events) = attachments.completion_events
        && expected_events != events.len() as u64
    {
        return Err(TrialIoError::CompletionEventCountMismatch {
            declared: expected_events,
            decoded: events.len() as u64,
        });
    }

    Ok(Trial {
        meta,
        stats_json,
        events,
        triggers,
        rates,
        snapshots,
    })
}

fn ensure_ordered_batch<T>(
    existing: &[T],
    batch: &[T],
    timestamp: impl Fn(&T) -> u64,
    error: BatchError,
) -> Result<(), BatchError> {
    let mut last = existing.last().map(&timestamp);
    for item in batch {
        let current = timestamp(item);
        if last.is_some_and(|previous| current < previous) {
            return Err(error);
        }
        last = Some(current);
    }
    Ok(())
}

fn declared_records<'a, const HEADER: usize, const RECORD: usize>(
    data: &'a [u8],
    magic: &[u8],
) -> Result<(&'a [u8], usize), BatchError> {
    if data.len() < HEADER {
        return Err(BatchError::Truncated {
            need: HEADER,
            got: data.len(),
        });
    }
    let prefix = data.get(..4).ok_or(BatchError::Truncated {
        need: HEADER,
        got: data.len(),
    })?;
    if prefix != magic {
        return Err(BatchError::BadMagic);
    }
    let count_bytes = data.get(4..8).ok_or(BatchError::Truncated {
        need: HEADER,
        got: data.len(),
    })?;
    let n = le_u32(count_bytes)? as usize;
    let body = data.get(HEADER..).ok_or(BatchError::Truncated {
        need: HEADER,
        got: data.len(),
    })?;
    let expected_len = n.checked_mul(RECORD).ok_or(BatchError::LengthOverflow)?;
    if body.len() < expected_len {
        return Err(BatchError::CountMismatch {
            declared: n,
            fits: body.len() / RECORD,
        });
    }
    if body.len() != expected_len {
        return Err(BatchError::TrailingData {
            expected: expected_len,
            got: body.len(),
        });
    }
    Ok((body, n))
}

fn snapshot_rgb_len(width: u16, height: u16) -> Result<usize, BatchError> {
    let invalid = || BatchError::InvalidDimensions { width, height };
    if width == 0 || height == 0 {
        return Err(invalid());
    }
    (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(3))
        .ok_or_else(invalid)
}

struct ParsedAttachments {
    device: Option<metadata::DeviceIdentity>,
    completion_events: Option<u64>,
    configuration_attached: bool,
}

fn read_attachments(
    data: &[u8],
    summary: &mcap::Summary,
) -> Result<ParsedAttachments, TrialIoError> {
    let mut device = None;
    let mut completion_events = None;
    let mut configuration_attached = false;
    let mut seen_names = BTreeSet::new();
    for index in &summary.attachment_indexes {
        let attachment = mcap::read::attachment(data, index)?;
        match attachment.name.as_str() {
            DEVICE_ATTACHMENT_NAME => {
                if !seen_names.insert(attachment.name.clone()) {
                    return Err(TrialIoError::DuplicateAttachment {
                        name: attachment.name.clone(),
                    });
                }
                if attachment.media_type != FLATBUFFERS_MEDIA_TYPE {
                    return Err(TrialIoError::UnsupportedAttachmentMediaType {
                        name: attachment.name.clone(),
                    });
                }
                device = Some(parse_device_attachment(&attachment.data)?);
            }
            COMPLETION_ATTACHMENT_NAME => {
                if !seen_names.insert(attachment.name.clone()) {
                    return Err(TrialIoError::DuplicateAttachment {
                        name: attachment.name.clone(),
                    });
                }
                if attachment.media_type != FLATBUFFERS_MEDIA_TYPE {
                    return Err(TrialIoError::UnsupportedAttachmentMediaType {
                        name: attachment.name.clone(),
                    });
                }
                completion_events = Some(parse_completion_attachment(&attachment.data)?);
            }
            CONFIGURATION_STATE_ATTACHMENT_NAME | DEVICE_CAPABILITIES_ATTACHMENT_NAME => {
                if !seen_names.insert(attachment.name.clone()) {
                    return Err(TrialIoError::DuplicateAttachment {
                        name: attachment.name.clone(),
                    });
                }
                if attachment.media_type != FLATBUFFERS_MEDIA_TYPE {
                    return Err(TrialIoError::UnsupportedAttachmentMediaType {
                        name: attachment.name.clone(),
                    });
                }
                validate_flatbuffer_attachment(&attachment.name, &attachment.data)?;
                configuration_attached = true;
            }
            _ => {}
        }
    }
    Ok(ParsedAttachments {
        device,
        completion_events,
        configuration_attached,
    })
}

fn read_metadata_map(
    data: &[u8],
    summary: &mcap::Summary,
) -> Result<BTreeMap<String, BTreeMap<String, String>>, TrialIoError> {
    let mut metadata = BTreeMap::new();
    for index in &summary.metadata_indexes {
        let record = mcap::read::metadata(data, index)?;
        if metadata
            .insert(record.name.clone(), record.metadata)
            .is_some()
        {
            return Err(TrialIoError::DuplicateMetadata {
                name: record.name,
            });
        }
    }
    Ok(metadata)
}

fn parse_recording_context(
    metadata: &BTreeMap<String, BTreeMap<String, String>>,
) -> Result<Option<RecordingContext>, TrialIoError> {
    let Some(fields) = metadata.get(CONTEXT_METADATA_NAME) else {
        return Ok(None);
    };
    RecordingContext::from_metadata_checked(fields)
        .map(Some)
        .map_err(|source| TrialIoError::RecordingContext { source })
}

fn validate_geometry_metadata(
    metadata: &BTreeMap<String, BTreeMap<String, String>>,
    device: &metadata::DeviceIdentity,
) -> Result<(), TrialIoError> {
    if let Some(bench) = metadata.get(BENCH_METADATA_NAME) {
        validate_bench(bench)?;
        validate_metadata_geometry(bench, BENCH_METADATA_NAME, device.geometry, false)?;
    }
    if let Some(configuration) = metadata.get(CONFIGURATION_METADATA_NAME) {
        validate_configuration(configuration)?;
    }
    if let Some(stats) = metadata.get(RUN_STATS_METADATA_NAME) {
        validate_metadata_geometry(stats, RUN_STATS_METADATA_NAME, device.geometry, true)?;
    }
    Ok(())
}

fn validate_summary_statistics(summary: &mcap::Summary) -> Result<(), TrialIoError> {
    let Some(stats) = summary.stats.as_ref() else {
        return Ok(());
    };
    if stats.channel_count as usize != summary.channels.len()
        || stats.schema_count as usize != summary.schemas.len()
        || stats.chunk_count as usize != summary.chunk_indexes.len()
    {
        return Err(TrialIoError::SummaryStatisticsMismatch);
    }
    Ok(())
}

fn validate_metadata_geometry(
    metadata: &BTreeMap<String, String>,
    name: &str,
    geometry: SensorGeometry,
    required: bool,
) -> Result<(), TrialIoError> {
    for (key, expected) in [
        ("sensor_width", u32::from(geometry.width)),
        ("sensor_height", u32::from(geometry.height)),
    ] {
        let Some(raw) = metadata.get(key) else {
            if required {
                return Err(TrialIoError::MissingMetadataField {
                    name: name.to_owned(),
                    key: key.to_owned(),
                });
            }
            continue;
        };
        let parsed = raw.parse::<u32>().map_err(|source| {
            TrialIoError::MetadataInvalidInteger {
                name: name.to_owned(),
                key: key.to_owned(),
                value: raw.clone(),
                source,
            }
        })?;
        if parsed != expected {
            return Err(TrialIoError::MetadataGeometryMismatch {
                name: name.to_owned(),
                key,
                declared: parsed,
                expected,
            });
        }
    }
    Ok(())
}

fn parse_required_metadata_u64(
    metadata: &BTreeMap<String, String>,
    key: &str,
) -> Result<u64, TrialIoError> {
    let raw = metadata
        .get(key)
        .ok_or_else(|| TrialIoError::MissingMetadataField {
            name: RUN_STATS_METADATA_NAME.to_owned(),
            key: key.to_owned(),
        })?;
    raw.parse::<u64>()
        .map_err(|source| TrialIoError::MetadataInvalidInteger {
            name: RUN_STATS_METADATA_NAME.to_owned(),
            key: key.to_owned(),
            value: raw.clone(),
            source,
        })
}

fn validate_channels(
    summary: &mcap::Summary,
    geometry: SensorGeometry,
) -> Result<HashMap<u16, TrialTopic>, TrialIoError> {
    let mut seen_topics = BTreeSet::new();
    let mut present_topics = BTreeSet::new();
    let mut by_id = HashMap::new();
    for channel in summary.channels.values() {
        let (topic, spec) = channel_spec(&channel.topic).ok_or_else(|| {
            TrialIoError::UnsupportedChannel {
                topic: channel.topic.clone(),
            }
        })?;
        if !seen_topics.insert(channel.topic.clone()) {
            return Err(TrialIoError::DuplicateChannelTopic {
                topic: channel.topic.clone(),
            });
        }
        if channel.message_encoding != MESSAGE_ENCODING {
            return Err(TrialIoError::UnsupportedChannelEncoding {
                topic: channel.topic.clone(),
                encoding: channel.message_encoding.clone(),
            });
        }
        let schema = channel.schema.as_ref().ok_or_else(|| {
            TrialIoError::MissingChannelSchema {
                topic: channel.topic.clone(),
            }
        })?;
        if schema.name != spec.schema_name
            || schema.encoding != MESSAGE_ENCODING
            || schema.data.as_ref() != spec.schema
        {
            return Err(TrialIoError::ChannelSchemaMismatch {
                topic: channel.topic.clone(),
                expected_schema: spec.schema_name,
            });
        }
        for (key, expected) in [
            ("sensor_width", u32::from(geometry.width)),
            ("sensor_height", u32::from(geometry.height)),
        ] {
            if let Some(raw) = channel.metadata.get(key) {
                let parsed = match raw.parse::<u32>() {
                    Ok(parsed) => parsed,
                    Err(source) => {
                        return Err(TrialIoError::MetadataInvalidInteger {
                            name: format!("channel {}", channel.topic),
                            key: key.to_owned(),
                            value: raw.clone(),
                            source,
                        });
                    }
                };
                if parsed != expected {
                    return Err(TrialIoError::MetadataGeometryMismatch {
                        name: format!("channel {}", channel.topic),
                        key,
                        declared: parsed,
                        expected,
                    });
                }
            }
        }
        present_topics.insert(topic);
        by_id.insert(channel.id, topic);
    }
    for required in [
        TrialTopic::Events,
        TrialTopic::Triggers,
        TrialTopic::Rates,
        TrialTopic::Frames,
    ] {
        if !present_topics.contains(&required) {
            return Err(TrialIoError::MissingChannel {
                topic: required.label(),
            });
        }
    }
    Ok(by_id)
}

fn read_summary(data: &[u8]) -> Result<mcap::Summary, TrialIoError> {
    match mcap::Summary::read(data) {
        Ok(Some(summary)) => Ok(summary),
        Ok(None) => Err(TrialIoError::MissingSummary),
        Err(source) => Err(TrialIoError::MalformedSummary { source }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::error::Error;

    type TestResult = Result<(), Box<dyn Error>>;

    fn tmp_path(name: &str) -> Result<(tempfile::TempDir, std::path::PathBuf), std::io::Error> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join(name);
        Ok((dir, path))
    }

    fn sample_meta() -> TrialMeta {
        let mut m = TrialMeta::new("trial-x", "2026-08-23T00:00:00Z");
        m.source = evs_schema::SourceKind::Synthetic {
            params: evs_schema::SyntheticParams {
                geometry: evs_schema::SensorGeometry::EVK4,
                seed: 1,
                rate_base_hz: 1.0,
                burst_rate_hz: 2.0,
                burst_period_s: 0.0,
                burst_duration_s: 0.0,
                burst_sigma_px: 1.0,
                ramp_s: 0.0,
                trigger_period_s: 1.0,
            },
        };
        m
    }

    #[test]
    fn pack_roundtrip_events_and_triggers() -> TestResult {
        let evs: Vec<EventCd> = (0..5_u64)
            .map(|i| EventCd {
                t_sensor_us: 1_000 + i * 37,
                x: (i * 11) as u16,
                y: (i * 7) as u16,
                polarity: i % 2 == 0,
            })
            .collect();
        let packed = pack_events(&evs)?;
        assert_eq!(unpack_events(&packed)?, evs);

        let trg: Vec<TriggerEvent> = vec![
            TriggerEvent {
                t_sensor_us: 10,
                id: 0,
                rising: true,
            },
            TriggerEvent {
                t_sensor_us: 20,
                id: 1,
                rising: false,
            },
        ];
        let packed = pack_triggers(&trg)?;
        assert_eq!(unpack_triggers(&packed)?, trg);
        Ok(())
    }

    #[test]
    fn unpackers_reject_nonmonotonic_timestamps() -> TestResult {
        let events = vec![
            EventCd {
                t_sensor_us: 100,
                x: 1,
                y: 2,
                polarity: true,
            },
            EventCd {
                t_sensor_us: 200,
                x: 3,
                y: 4,
                polarity: false,
            },
        ];
        let mut event_bytes = pack_events(&events)?;
        let offset_range = event_bytes
            .get_mut(16..20)
            .ok_or("event fixture offset range")?;
        offset_range.copy_from_slice(&10_u32.to_le_bytes());
        let second_offset = event_bytes
            .get_mut(26..30)
            .ok_or("event fixture second offset range")?;
        second_offset.copy_from_slice(&0_u32.to_le_bytes());
        assert!(matches!(
            unpack_events(&event_bytes),
            Err(BatchError::NonMonotonicEvents)
        ));

        let triggers = vec![
            TriggerEvent {
                t_sensor_us: 20,
                id: 0,
                rising: true,
            },
            TriggerEvent {
                t_sensor_us: 10,
                id: 0,
                rising: false,
            },
        ];
        assert!(matches!(
            pack_triggers(&triggers),
            Err(BatchError::NonMonotonicTriggers)
        ));

        let rates = vec![
            RateRecord {
                window_center_sensor_us: 20,
                total_hz: 1.0,
                on_hz: 1.0,
                off_hz: 0.0,
                trig_rising_hz: 0.0,
            },
            RateRecord {
                window_center_sensor_us: 10,
                total_hz: 0.0,
                on_hz: 0.0,
                off_hz: 0.0,
                trig_rising_hz: 0.0,
            },
        ];
        assert!(matches!(
            pack_rates(&rates),
            Err(BatchError::NonMonotonicRates)
        ));
        Ok(())
    }

    #[test]
    fn pack_rejects_garbage() -> TestResult {
        assert!(matches!(
            unpack_events(b"nope"),
            Err(BatchError::Truncated { .. })
        ));
        assert!(matches!(
            unpack_events(b"XXXX000000000000000"),
            Err(BatchError::BadMagic)
        ));
        assert!(matches!(
            unpack_rates(b"JUNK"),
            Err(BatchError::Truncated { .. })
        ));
        assert!(matches!(
            unpack_snapshot(b"FRM1xxxx"),
            Err(BatchError::Truncated { .. })
        ));
        Ok(())
    }

    #[test]
    fn batch_bounds_match_native_record_limit() -> TestResult {
        let events: Vec<EventCd> = (0..=MAX_NATIVE_BATCH_EVENTS)
            .map(|i| EventCd {
                t_sensor_us: i as u64,
                x: 0,
                y: 0,
                polarity: true,
            })
            .collect();
        assert!(matches!(
            pack_events(&events),
            Err(BatchError::TooManyRecords { .. })
        ));
        let negative = RateRecord {
            window_center_sensor_us: 0,
            total_hz: -1.0,
            on_hz: 0.0,
            off_hz: 0.0,
            trig_rising_hz: 0.0,
        };
        assert!(matches!(
            pack_rates(&[negative]),
            Err(BatchError::InvalidRate)
        ));
        Ok(())
    }

    #[test]
    fn rate_records_roundtrip() -> TestResult {
        let samples = vec![
            RateRecord {
                window_center_sensor_us: 5_000,
                total_hz: 120_000.5,
                on_hz: 80_000.25,
                off_hz: 40_000.25,
                trig_rising_hz: 1.0,
            },
            RateRecord {
                window_center_sensor_us: 15_000,
                total_hz: 0.0,
                on_hz: 0.0,
                off_hz: 0.0,
                trig_rising_hz: 0.0,
            },
        ];
        let packed = pack_rates(&samples)?;
        assert_eq!(unpack_rates(&packed)?, samples);
        Ok(())
    }

    #[test]
    fn snapshot_frames_roundtrip_and_validate_size() -> TestResult {
        let frame = SnapshotFrame {
            frame_center_sensor_us: 42_000,
            width: 4,
            height: 3,
            rgb8_row_major: vec![7; 4 * 3 * 3],
        };
        let packed = pack_snapshot(&frame)?;
        assert_eq!(unpack_snapshot(&packed)?, frame);
        let mut truncated = packed;
        truncated.pop();
        assert!(matches!(
            unpack_snapshot(&truncated),
            Err(BatchError::CountMismatch { .. })
        ));
        Ok(())
    }

    #[test]
    fn trial_file_roundtrip_persists_derived_channels() -> TestResult {
        let (dir, path) = tmp_path("derived.mcap")?;
        {
            let mut w = TrialWriter::create(&path, &sample_meta())?;
            w.write_rates(&[RateRecord {
                window_center_sensor_us: 1_000,
                total_hz: 100.0,
                on_hz: 60.0,
                off_hz: 40.0,
                trig_rising_hz: 1.0,
            }])?;
            w.write_snapshot(&SnapshotFrame {
                frame_center_sensor_us: 1_000,
                width: 2,
                height: 2,
                rgb8_row_major: vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12],
            })?;
            w.finish("{}")?;
        }
        let t = read_trial(&path)?;
        assert_eq!(t.rates.len(), 1);
        assert_eq!(
            t.rates.first().map(|rate| rate.total_hz),
            Some(100.0)
        );
        assert_eq!(t.snapshots.len(), 1);
        assert_eq!(t.snapshots.first().map(|frame| frame.width), Some(2));
        drop(dir);
        Ok(())
    }

    #[test]
    fn trial_file_roundtrip_with_metadata() -> TestResult {
        let (dir, path) = tmp_path("trial.mcap")?;
        let meta = sample_meta();
        {
            let mut w = TrialWriter::create(&path, &meta)?;
            let evs: Vec<EventCd> = (0..3)
                .map(|i| EventCd {
                    t_sensor_us: 500 + i,
                    x: i as u16,
                    y: 1,
                    polarity: true,
                })
                .collect();
            w.write_events(&evs)?;
            w.write_triggers(&[TriggerEvent {
                t_sensor_us: 501,
                id: 0,
                rising: true,
            }])?;
            w.finish(r#"{"events_total":3}"#)?;
        }
        let t = read_trial(&path)?;
        assert_eq!(t.meta.trial_id, meta.trial_id);
        assert_eq!(t.meta.started_at_utc, meta.started_at_utc);
        assert_eq!(t.meta.source, meta.source);
        assert_eq!(t.meta.software, meta.software);
        assert_eq!(t.meta.reference_channel, meta.reference_channel);
        assert_eq!(
            t.meta.sensor.as_ref().and_then(|sensor| sensor.geometry),
            Some(SensorGeometry::EVK4)
        );
        assert_eq!(t.events.len(), 3);
        assert_eq!(t.events.get(2).map(|event| event.t_sensor_us), Some(502));
        assert_eq!(t.triggers.len(), 1);
        assert_eq!(t.stats_json.as_deref(), Some(r#"{"events_total":3}"#));
        drop(dir);
        Ok(())
    }

    #[test]
    fn crash_before_finish_still_yields_metadata_and_messages() -> TestResult {
        let (dir, path) = tmp_path("partial.mcap")?;
        {
            let mut w = TrialWriter::create(&path, &sample_meta())?;
            w.write_events(&[EventCd {
                t_sensor_us: 1,
                x: 0,
                y: 0,
                polarity: true,
            }])?;
        }
        let t = read_trial(&path)?;
        assert_eq!(t.meta.trial_id, "trial-x");
        assert_eq!(t.events.len(), 1);
        assert!(t.stats_json.is_none());
        drop(dir);
        Ok(())
    }

    #[test]
    fn truncated_file_reports_malformed_summary_with_source() -> TestResult {
        let (dir, path) = tmp_path("truncated.mcap")?;
        std::fs::write(&path, b"\x89MCAP0\r\n\x1F")?;
        let error = match read_trial(&path) {
            Ok(_) => return Err("truncated file must fail".into()),
            Err(error) => error,
        };
        assert!(error.to_string().contains("summary"));
        assert!(matches!(&error, TrialIoError::MalformedSummary { .. }));
        assert!(error.source().is_some());
        drop(dir);
        Ok(())
    }

    #[test]
    fn output_and_metadata_failures_are_typed() -> TestResult {
        let (dir, path) = tmp_path("existing.mcap")?;
        std::fs::write(&path, b"existing")?;
        let error = match TrialWriter::create(&path, &sample_meta()) {
            Ok(_) => return Err("existing output must be rejected".into()),
            Err(error) => error,
        };
        assert!(matches!(
            &error,
            TrialIoError::OutputExists { path: existing } if existing == &path
        ));

        let invalid_meta = TrialMeta::new("", "2026-08-23T00:00:00Z");
        let fresh = dir.path().join("invalid.mcap");
        let error = match TrialWriter::create(&fresh, &invalid_meta) {
            Ok(_) => return Err("invalid metadata must be rejected".into()),
            Err(error) => error,
        };
        assert!(matches!(
            &error,
            TrialIoError::InvalidMeta(evs_schema::MetaError::EmptyTrialId)
        ));
        assert!(error.source().is_some());

        let bench = BTreeMap::from([
            ("capture_id".into(), "fixture".into()),
            ("started_at_utc".into(), "2026-08-23T00:00:00Z".into()),
            ("schema_version".into(), "invalid".into()),
        ]);
        let device = super::metadata::DeviceIdentity {
            name: "fixture".into(),
            serial: "serial".into(),
            geometry: SensorGeometry::EVK4,
        };
        let error = match super::metadata::trial_meta_from_native(&bench, None, &device) {
            Ok(_) => return Err("invalid bench integer must fail".into()),
            Err(error) => error,
        };
        let TrialIoError::MetadataInvalidInteger {
            name,
            key,
            value,
            source: parse_source,
        } = &error
        else {
            return Err(format!("unexpected metadata error: {error}").into());
        };
        assert_eq!(name.as_str(), "bench");
        assert_eq!(key.as_str(), "schema_version");
        assert_eq!(value.as_str(), "invalid");
        assert!(!parse_source.to_string().is_empty());
        assert!(error.source().is_some());
        drop(dir);
        Ok(())
    }

    #[test]
    fn geometry_metadata_failures_are_typed() -> TestResult {
        let missing = BTreeMap::new();
        let error = validate_metadata_geometry(
            &missing,
            RUN_STATS_METADATA_NAME,
            SensorGeometry::EVK4,
            true,
        )
        .expect_err("required geometry metadata must fail");
        let TrialIoError::MissingMetadataField { name, key } = &error else {
            return Err(format!("unexpected geometry metadata error: {error}").into());
        };
        assert_eq!(name.as_str(), RUN_STATS_METADATA_NAME);
        assert_eq!(key.as_str(), "sensor_width");

        let mismatch = BTreeMap::from([
            ("sensor_width".to_owned(), "10".to_owned()),
            ("sensor_height".to_owned(), "720".to_owned()),
        ]);
        let error = validate_metadata_geometry(
            &mismatch,
            BENCH_METADATA_NAME,
            SensorGeometry::EVK4,
            false,
        )
        .expect_err("mismatched geometry metadata must fail");
        let TrialIoError::MetadataGeometryMismatch {
            name,
            key,
            declared,
            expected,
        } = &error
        else {
            return Err(format!("unexpected geometry metadata error: {error}").into());
        };
        assert_eq!(name.as_str(), BENCH_METADATA_NAME);
        assert_eq!(*key, "sensor_width");
        assert_eq!((*declared, *expected), (10, 1280));

        let invalid = BTreeMap::from([
            ("sensor_width".to_owned(), "wide".to_owned()),
            ("sensor_height".to_owned(), "720".to_owned()),
        ]);
        let error = validate_metadata_geometry(
            &invalid,
            RUN_STATS_METADATA_NAME,
            SensorGeometry::EVK4,
            true,
        )
        .expect_err("invalid geometry metadata integer must fail");
        let TrialIoError::MetadataInvalidInteger {
            name,
            key,
            value,
            ..
        } = &error
        else {
            return Err(format!("unexpected geometry metadata error: {error}").into());
        };
        assert_eq!(name.as_str(), RUN_STATS_METADATA_NAME);
        assert_eq!(key.as_str(), "sensor_width");
        assert_eq!(value.as_str(), "wide");
        assert!(error.source().is_some());
        Ok(())
    }

    #[test]
    fn clock_before_epoch_is_typed() -> TestResult {
        let later = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1);
        let elapsed = std::time::UNIX_EPOCH.duration_since(later);
        let error = nanos_since_epoch(elapsed).expect_err("pre-epoch clock must fail");
        assert!(matches!(&error, TrialIoError::Clock { .. }));
        assert!(error.source().is_some());
        Ok(())
    }
}
