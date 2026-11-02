use evs_schema::{
    EventCd, EvtFormat, SensorConfig, SensorGeometry, SourceKind, TrialMeta, TriggerEvent,
};
use std::{
    collections::BTreeMap,
    io::{Seek, Write},
    path::Path,
};

pub const EVENTS_TOPIC: &str = "/events";
pub const TRIGGERS_TOPIC: &str = "/triggers";
pub const RATES_TOPIC: &str = "/dsp/rates";
pub const SNAPSHOTS_TOPIC: &str = "/dsp/frames";
pub const EVENTS_SCHEMA_NAME: &str = "speckle.events.v1";
pub const TRIGGERS_SCHEMA_NAME: &str = "speckle.triggers.v1";
pub const RATES_SCHEMA_NAME: &str = "speckle.rates.v1";
pub const SNAPSHOTS_SCHEMA_NAME: &str = "speckle.frames.v1";
pub const MSG_ENCODING: &str = "speckle-bin-v1";

const EVENTS_SCHEMA_JSON: &str = r#"{
  "title": "speckle.events.v1",
  "description": "Batch of change-detection events, sensor-clock microseconds.",
  "type": "object",
  "properties": {
    "magic": {"const": "EVB1"},
    "n_events": {"type": "integer", "minimum": 0},
    "t_start_us": {"type": "integer"},
    "records": {
      "type": "array",
      "items": {
        "type": "object",
        "properties": {
          "dt_us": {"type": "integer"}, 
          "x": {"type": "integer"},
          "y": {"type": "integer"},
          "polarity": {"enum": [0, 1]},
          "pad": {"const": 0}
        }
      }
    }
  },
  "binary_layout": {
    "endian": "little",
    "header": [{"name":"magic","bytes":4},{"name":"n_events","bytes":4},{"name":"t_start_us","bytes":8}],
    "record_size_bytes": 10,
    "record_fields": [
      {"name":"dt_us","bytes":4},{"name":"x","bytes":2},
      {"name":"y","bytes":2},{"name":"polarity","bytes":1},{"name":"pad","bytes":1}
    ]
  }
}"#;

const TRIGGERS_SCHEMA_JSON: &str = r#"{
  "title": "speckle.triggers.v1",
  "description": "External-trigger edges in the sensor clock domain (contact-timing reference).",
  "type": "object",
  "properties": {
    "magic": {"const": "TRG1"},
    "n_triggers": {"type": "integer", "minimum": 0}
  },
  "binary_layout": {
    "endian": "little",
    "header": [{"name":"magic","bytes":4},{"name":"n_triggers","bytes":4}],
    "record_size_bytes": 10,
    "record_fields": [
      {"name":"t_us","bytes":8},{"name":"id","bytes":1},{"name":"rising","bytes":1}
    ]
  }
}"#;

const RATES_SCHEMA_JSON: &str = r#"{
  "title": "speckle.rates.v1",
  "description": "Fixed-window event-rate samples as displayed during acquisition. Deterministically derivable from /events given the window parameter recorded in run_stats; stored so the operator-facing signal is part of the research record.",
  "type": "object",
  "properties": {
    "magic": {"const": "RTE1"},
    "n_samples": {"type": "integer", "minimum": 0}
  },
  "binary_layout": {
    "endian": "little",
    "header": [{"name":"magic","bytes":4},{"name":"n_samples","bytes":4}],
    "record_size_bytes": 24,
    "record_fields": [
      {"name":"window_center_sensor_us","bytes":8},
      {"name":"total_hz","bytes":4,"type":"float32"},
      {"name":"on_hz","bytes":4,"type":"float32"},
      {"name":"off_hz","bytes":4,"type":"float32"},
      {"name":"trig_rising_hz","bytes":4,"type":"float32"}
    ]
  }
}"#;

const SNAPSHOTS_SCHEMA_JSON: &str = r#"{
  "title": "speckle.frames.v1",
  "description": "Downscaled activity-frame snapshots (ON red, OFF blue) as rendered live. One MCAP message per frame; optional channel enabled at acquisition time. Derivable from /events up to the recorded downscale factor.",
  "type": "object",
  "properties": {
    "magic": {"const": "FRM1"}
  },
  "binary_layout": {
    "endian": "little",
    "per_message": [
      {"name":"magic","bytes":4},
      {"name":"frame_center_sensor_us","bytes":8},
      {"name":"width","bytes":2},
      {"name":"height","bytes":2},
      {"name":"rgb8_row_major","bytes":"width*height*3"}
    ]
  }
}"#;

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
}

const EVENTS_HEADER: usize = 4 + 4 + 8;
const EVENTS_RECORD: usize = 10;
const TRIGGERS_HEADER: usize = 4 + 4;
const TRIGGERS_RECORD: usize = 10;
const RATES_HEADER: usize = 4 + 4;
const RATES_RECORD: usize = 24;
const SNAPSHOT_HEADER: usize = 4 + 8 + 2 + 2;

fn le_u<const N: usize>(bytes: &[u8]) -> Result<[u8; N], BatchError> {
    bytes.try_into().map_err(|_| BatchError::Truncated {
        need: N,
        got: bytes.len(),
    })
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

pub fn pack_events(events: &[EventCd]) -> Result<Vec<u8>, BatchError> {
    if events.len() > u32::MAX as usize {
        return Err(BatchError::TooManyRecords {
            count: events.len(),
            max: u32::MAX as usize,
        });
    }
    let t_start = events.first().map(|e| e.t_sensor_us).unwrap_or(0);
    if events
        .windows(2)
        .any(|pair| pair[0].t_sensor_us > pair[1].t_sensor_us)
    {
        return Err(BatchError::NonMonotonicEvents);
    }
    if let Some(last) = events.last() {
        let span = last.t_sensor_us - t_start;
        if span > u64::from(u32::MAX) {
            return Err(BatchError::TimestampSpan { span });
        }
    }
    let mut b = Vec::with_capacity(EVENTS_HEADER + events.len() * EVENTS_RECORD);
    b.extend_from_slice(b"EVB1");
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

pub fn unpack_events(mut data: &[u8]) -> Result<Vec<EventCd>, BatchError> {
    if data.len() < EVENTS_HEADER {
        return Err(BatchError::Truncated {
            need: EVENTS_HEADER,
            got: data.len(),
        });
    }
    let Some(head) = data.first_chunk::<EVENTS_HEADER>() else {
        return Err(BatchError::Truncated {
            need: EVENTS_HEADER,
            got: data.len(),
        });
    };
    let head = *head;
    data = &data[EVENTS_HEADER..];
    if &head[0..4] != b"EVB1" {
        return Err(BatchError::BadMagic);
    }
    let n = le_u32(&head[4..8])? as usize;
    let t_start = le_u64(&head[8..16])?;
    if data.len() < n * EVENTS_RECORD {
        return Err(BatchError::CountMismatch {
            declared: n,
            fits: data.len() / EVENTS_RECORD,
        });
    }
    let expected_len = n * EVENTS_RECORD;
    if data.len() != expected_len {
        return Err(BatchError::TrailingData {
            expected: expected_len,
            got: data.len(),
        });
    }
    let mut out = Vec::with_capacity(n);
    for r in data.as_chunks::<EVENTS_RECORD>().0.iter().take(n) {
        if r[8] > 1 {
            return Err(BatchError::InvalidBoolean(r[8]));
        }
        if r[9] != 0 {
            return Err(BatchError::ReservedByte);
        }
        let offset = u32::from_le_bytes(le_u::<4>(&r[0..4])?) as u64;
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
            x: u16::from_le_bytes(le_u::<2>(&r[4..6])?),
            y: u16::from_le_bytes(le_u::<2>(&r[6..8])?),
            polarity: r[8] != 0,
        });
    }
    Ok(out)
}

pub fn pack_triggers(triggers: &[TriggerEvent]) -> Result<Vec<u8>, BatchError> {
    if triggers.len() > u32::MAX as usize {
        return Err(BatchError::TooManyRecords {
            count: triggers.len(),
            max: u32::MAX as usize,
        });
    }
    if triggers
        .windows(2)
        .any(|pair| pair[0].t_sensor_us > pair[1].t_sensor_us)
    {
        return Err(BatchError::NonMonotonicTriggers);
    }
    let mut b = Vec::with_capacity(TRIGGERS_HEADER + triggers.len() * TRIGGERS_RECORD);
    b.extend_from_slice(b"TRG1");
    b.extend_from_slice(&(triggers.len() as u32).to_le_bytes());
    for t in triggers {
        b.extend_from_slice(&t.t_sensor_us.to_le_bytes());
        b.push(t.id);
        b.push(t.rising as u8);
    }
    Ok(b)
}

pub fn unpack_triggers(mut data: &[u8]) -> Result<Vec<TriggerEvent>, BatchError> {
    if data.len() < TRIGGERS_HEADER {
        return Err(BatchError::Truncated {
            need: TRIGGERS_HEADER,
            got: data.len(),
        });
    }
    if &data[0..4] != b"TRG1" {
        return Err(BatchError::BadMagic);
    }
    let n = le_u32(&data[4..8])? as usize;
    data = &data[TRIGGERS_HEADER..];
    if data.len() < n * TRIGGERS_RECORD {
        return Err(BatchError::CountMismatch {
            declared: n,
            fits: data.len() / TRIGGERS_RECORD,
        });
    }
    let expected_len = n * TRIGGERS_RECORD;
    if data.len() != expected_len {
        return Err(BatchError::TrailingData {
            expected: expected_len,
            got: data.len(),
        });
    }
    let mut out = Vec::with_capacity(n);
    for r in data.as_chunks::<TRIGGERS_RECORD>().0.iter().take(n) {
        if r[9] > 1 {
            return Err(BatchError::InvalidBoolean(r[9]));
        }
        let t_sensor_us = u64::from_le_bytes(le_u::<8>(&r[0..8])?);
        if out
            .last()
            .is_some_and(|previous: &TriggerEvent| previous.t_sensor_us > t_sensor_us)
        {
            return Err(BatchError::NonMonotonicTriggers);
        }
        out.push(TriggerEvent {
            t_sensor_us,
            id: r[8],
            rising: r[9] != 0,
        });
    }
    Ok(out)
}

// ============= Rate samples (derived, stored for the research record) =============

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RateRecord {
    pub window_center_sensor_us: u64,
    pub total_hz: f32,
    pub on_hz: f32,
    pub off_hz: f32,
    pub trig_rising_hz: f32,
}

pub fn pack_rates(samples: &[RateRecord]) -> Result<Vec<u8>, BatchError> {
    if samples.len() > u32::MAX as usize {
        return Err(BatchError::TooManyRecords {
            count: samples.len(),
            max: u32::MAX as usize,
        });
    }
    if samples
        .windows(2)
        .any(|pair| pair[0].window_center_sensor_us > pair[1].window_center_sensor_us)
    {
        return Err(BatchError::NonMonotonicRates);
    }
    if samples.iter().any(|sample| {
        !sample.total_hz.is_finite()
            || !sample.on_hz.is_finite()
            || !sample.off_hz.is_finite()
            || !sample.trig_rising_hz.is_finite()
    }) {
        return Err(BatchError::InvalidRate);
    }
    let mut b = Vec::with_capacity(RATES_HEADER + samples.len() * RATES_RECORD);
    b.extend_from_slice(b"RTE1");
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

pub fn unpack_rates(mut data: &[u8]) -> Result<Vec<RateRecord>, BatchError> {
    if data.len() < RATES_HEADER {
        return Err(BatchError::Truncated {
            need: RATES_HEADER,
            got: data.len(),
        });
    }
    if &data[0..4] != b"RTE1" {
        return Err(BatchError::BadMagic);
    }
    let n = le_u32(&data[4..8])? as usize;
    data = &data[RATES_HEADER..];
    if data.len() < n * RATES_RECORD {
        return Err(BatchError::CountMismatch {
            declared: n,
            fits: data.len() / RATES_RECORD,
        });
    }
    let expected_len = n * RATES_RECORD;
    if data.len() != expected_len {
        return Err(BatchError::TrailingData {
            expected: expected_len,
            got: data.len(),
        });
    }
    let mut out = Vec::with_capacity(n);
    for r in data.as_chunks::<RATES_RECORD>().0.iter().take(n) {
        let record = RateRecord {
            window_center_sensor_us: u64::from_le_bytes(le_u::<8>(&r[0..8])?),
            total_hz: f32::from_le_bytes(le_u::<4>(&r[8..12])?),
            on_hz: f32::from_le_bytes(le_u::<4>(&r[12..16])?),
            off_hz: f32::from_le_bytes(le_u::<4>(&r[16..20])?),
            trig_rising_hz: f32::from_le_bytes(le_u::<4>(&r[20..24])?),
        };
        if !record.total_hz.is_finite()
            || !record.on_hz.is_finite()
            || !record.off_hz.is_finite()
            || !record.trig_rising_hz.is_finite()
        {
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
    if frame.width == 0 || frame.height == 0 {
        return Err(BatchError::InvalidDimensions {
            width: frame.width,
            height: frame.height,
        });
    }
    let expected = (frame.width as usize)
        .checked_mul(frame.height as usize)
        .and_then(|pixels| pixels.checked_mul(3))
        .ok_or(BatchError::InvalidDimensions {
            width: frame.width,
            height: frame.height,
        })?;
    if frame.rgb8_row_major.len() != expected {
        return Err(BatchError::CountMismatch {
            declared: expected,
            fits: frame.rgb8_row_major.len(),
        });
    }
    let mut b = Vec::with_capacity(SNAPSHOT_HEADER + expected);
    b.extend_from_slice(b"FRM1");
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
    if &data[0..4] != b"FRM1" {
        return Err(BatchError::BadMagic);
    }
    let width = le_u16(&data[12..14])?;
    let height = le_u16(&data[14..16])?;
    if width == 0 || height == 0 {
        return Err(BatchError::InvalidDimensions { width, height });
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(3))
        .ok_or(BatchError::InvalidDimensions { width, height })?;
    let rgb = data[SNAPSHOT_HEADER..].to_vec();
    if rgb.len() != expected {
        return Err(BatchError::CountMismatch {
            declared: expected,
            fits: rgb.len(),
        });
    }
    Ok(SnapshotFrame {
        frame_center_sensor_us: le_u64(&data[4..12])?,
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
    Mcap(String),
    #[error("metadata serialization: {0}")]
    MetaJson(#[from] serde_json::Error),
    #[error("packed batch: {0}")]
    Batch(#[from] BatchError),
    #[error("invalid trial metadata: {0}")]
    InvalidMeta(String),
    #[error("output already exists: {0}")]
    OutputExists(String),
    #[error("output path aliases an input or profile file: {0}")]
    OutputAliasesInput(String),
}

pub struct TrialWriter<W: Write + Seek> {
    writer: mcap::Writer<W>,
    events_ch: u16,
    trig_ch: u16,
    rates_ch: u16,
    snapshot_ch: u16,
    sequence: u32,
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
        meta.validate()
            .map_err(|e| TrialIoError::InvalidMeta(e.to_string()))?;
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
                TrialIoError::OutputExists(path.display().to_string())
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
        let mut writer =
            mcap::Writer::new(sink).map_err(|e| TrialIoError::Mcap(format!("open: {e}")))?;
        let schema_events = writer
            .add_schema(
                EVENTS_SCHEMA_NAME,
                SCHEMA_ENCODING,
                EVENTS_SCHEMA_JSON.as_bytes(),
            )
            .map_err(mcap_err)?;
        let events_ch = writer
            .add_channel(schema_events, EVENTS_TOPIC, MSG_ENCODING, &BTreeMap::new())
            .map_err(mcap_err)?;
        let schema_trig = writer
            .add_schema(
                TRIGGERS_SCHEMA_NAME,
                SCHEMA_ENCODING,
                TRIGGERS_SCHEMA_JSON.as_bytes(),
            )
            .map_err(mcap_err)?;
        let trig_ch = writer
            .add_channel(schema_trig, TRIGGERS_TOPIC, MSG_ENCODING, &BTreeMap::new())
            .map_err(mcap_err)?;

        let schema_rates = writer
            .add_schema(
                RATES_SCHEMA_NAME,
                SCHEMA_ENCODING,
                RATES_SCHEMA_JSON.as_bytes(),
            )
            .map_err(mcap_err)?;
        let rates_ch = writer
            .add_channel(schema_rates, RATES_TOPIC, MSG_ENCODING, &BTreeMap::new())
            .map_err(mcap_err)?;

        let schema_snapshots = writer
            .add_schema(
                SNAPSHOTS_SCHEMA_NAME,
                SCHEMA_ENCODING,
                SNAPSHOTS_SCHEMA_JSON.as_bytes(),
            )
            .map_err(mcap_err)?;
        let snapshot_ch = writer
            .add_channel(
                schema_snapshots,
                SNAPSHOTS_TOPIC,
                MSG_ENCODING,
                &BTreeMap::new(),
            )
            .map_err(mcap_err)?;

        let mut md: BTreeMap<String, String> = BTreeMap::new();
        md.insert("json".to_string(), serde_json::to_string(meta)?);
        md.insert(
            "schema_version".to_string(),
            meta.schema_version.to_string(),
        );
        write_named_metadata(&mut writer, "trial", md)?;

        Ok(TrialWriter {
            writer,
            events_ch,
            trig_ch,
            rates_ch,
            snapshot_ch,
            sequence: 0,
        })
    }

    pub fn attach_biases(&mut self, bytes: &[u8]) -> Result<(), TrialIoError> {
        let attachment = mcap::Attachment {
            log_time: wall_clock_nanos(),
            create_time: 0,
            name: "biases".to_string(),
            media_type: "application/octet-stream".to_string(),
            data: std::borrow::Cow::Borrowed(bytes),
        };
        self.writer.attach(&attachment).map_err(mcap_err)
    }

    pub fn write_events(&mut self, events: &[EventCd]) -> Result<(), TrialIoError> {
        if events.is_empty() {
            return Ok(());
        }
        self.write_batch(self.events_ch, &pack_events(events)?)
    }

    pub fn write_triggers(&mut self, triggers: &[TriggerEvent]) -> Result<(), TrialIoError> {
        if triggers.is_empty() {
            return Ok(());
        }
        self.write_batch(self.trig_ch, &pack_triggers(triggers)?)
    }

    pub fn write_rates(&mut self, samples: &[RateRecord]) -> Result<(), TrialIoError> {
        if samples.is_empty() {
            return Ok(());
        }
        self.write_batch(self.rates_ch, &pack_rates(samples)?)
    }

    pub fn write_snapshot(&mut self, frame: &SnapshotFrame) -> Result<(), TrialIoError> {
        self.write_batch(self.snapshot_ch, &pack_snapshot(frame)?)
    }

    fn write_batch(&mut self, channel_id: u16, batch: &[u8]) -> Result<(), TrialIoError> {
        let header = mcap::records::MessageHeader {
            channel_id,
            sequence: self.sequence,
            log_time: wall_clock_nanos(),
            publish_time: wall_clock_nanos(),
        };
        self.sequence += 1;
        self.writer
            .write_to_known_channel(&header, batch)
            .map_err(mcap_err)
    }

    pub fn finish(mut self, stats_json: &str) -> Result<(), TrialIoError> {
        let mut md = BTreeMap::new();
        md.insert("json".to_string(), stats_json.to_string());
        write_named_metadata(&mut self.writer, "run_stats", md)?;
        self.writer.finish().map_err(mcap_err)?;
        Ok(())
    }
}

const SCHEMA_ENCODING: &str = "jsonschema";

fn write_named_metadata<W: Write + Seek>(
    writer: &mut mcap::Writer<W>,
    name: &str,
    map: BTreeMap<String, String>,
) -> Result<(), TrialIoError> {
    let record = mcap::records::Metadata {
        name: name.to_string(),
        metadata: map,
    };
    writer.write_metadata(&record).map_err(mcap_err)
}

fn wall_clock_nanos() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64
}

fn mcap_err(e: impl std::fmt::Display) -> TrialIoError {
    TrialIoError::Mcap(e.to_string())
}

pub struct Trial {
    pub meta: TrialMeta,
    pub stats_json: Option<String>,
    pub events: Vec<EventCd>,
    pub triggers: Vec<TriggerEvent>,
    pub rates: Vec<RateRecord>,
    pub snapshots: Vec<SnapshotFrame>,
}

pub fn read_trial(path: &Path) -> Result<Trial, TrialIoError> {
    let data = std::fs::read(path)?;
    match read_trial_bytes(&data) {
        Err(TrialIoError::InvalidMeta(message)) if message.contains("missing 'trial'") => {
            let trial_id = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("camera-trial");
            read_camera_trial_bytes(&data, trial_id)
        }
        other => other,
    }
}

/// Read a camera-bench MCAP that predates the finalized `trial` metadata
/// record. It carries `research_trial`, `sensor_width`/`sensor_height` and
/// `run_stats` instead, plus the same `/events` and `/triggers` channels.
fn read_camera_trial_bytes(data: &[u8], trial_id: &str) -> Result<Trial, TrialIoError> {
    let summary = read_summary(data)?;
    let metadata = metadata_map(data, &summary, "research_trial")?.unwrap_or_default();
    let started = metadata
        .get("started_at_utc")
        .cloned()
        .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_owned());
    let width = metadata
        .get("sensor_width")
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or(1280);
    let height = metadata
        .get("sensor_height")
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or(720);
    let mut meta = TrialMeta::new(trial_id, started);
    meta.sensor = Some(SensorConfig {
        name: Some("Prophesee EVK4".to_owned()),
        serial: None,
        geometry: Some(SensorGeometry { width, height }),
        evt_format: Some(EvtFormat::Evt30),
        contrast_threshold_setting_verbatim: metadata
            .get("contrast_threshold_setting")
            .cloned()
            .filter(|value| value != "unknown"),
        biases_verbatim: metadata
            .get("biases")
            .cloned()
            .filter(|value| value != "unknown"),
    });
    meta.source = SourceKind::Camera {
        device: "Prophesee EVK4".to_owned(),
    };
    meta.software = "speckle-rec camera-bench".to_owned();
    meta.notes = Some("camera-bench recording without a trial metadata record".to_owned());
    meta.validate()
        .map_err(|error| TrialIoError::InvalidMeta(error.to_string()))?;

    let stats_json = metadata_map(data, &summary, "run_stats")?
        .map(|stats| serde_json::to_string(&stats))
        .transpose()?;

    let mut events = vec![];
    let mut triggers = vec![];
    for msg in mcap::MessageStream::new(data).map_err(mcap_err)? {
        let msg = msg.map_err(mcap_err)?;
        match msg.channel.topic.as_str() {
            EVENTS_TOPIC => {
                let batch = unpack_events(&msg.data)?;
                ensure_ordered_batch(
                    &events,
                    &batch,
                    |event| event.t_sensor_us,
                    BatchError::NonMonotonicEvents,
                )?;
                events.extend(batch);
            }
            TRIGGERS_TOPIC => {
                let batch = unpack_triggers(&msg.data)?;
                ensure_ordered_batch(
                    &triggers,
                    &batch,
                    |trigger| trigger.t_sensor_us,
                    BatchError::NonMonotonicTriggers,
                )?;
                triggers.extend(batch);
            }
            _ => {}
        }
    }

    Ok(Trial {
        meta,
        stats_json,
        events,
        triggers,
        rates: vec![],
        snapshots: vec![],
    })
}

pub fn read_trial_bytes(data: &[u8]) -> Result<Trial, TrialIoError> {
    let summary = read_summary(data)?;

    let meta_json = metadata_json(data, &summary, "trial")?
        .ok_or_else(|| TrialIoError::InvalidMeta("missing 'trial' metadata record".into()))?;
    let meta: TrialMeta = serde_json::from_str(&meta_json)?;
    meta.validate()
        .map_err(|error| TrialIoError::InvalidMeta(error.to_string()))?;
    let stats_json = metadata_json(data, &summary, "run_stats")?;

    let mut events = vec![];
    let mut triggers = vec![];
    let mut rates = vec![];
    let mut snapshots = vec![];
    validate_channels(&summary)?;
    for msg in mcap::MessageStream::new(data).map_err(mcap_err)? {
        let msg = msg.map_err(mcap_err)?;
        match msg.channel.topic.as_str() {
            EVENTS_TOPIC => {
                let batch = unpack_events(&msg.data)?;
                ensure_ordered_batch(
                    &events,
                    &batch,
                    |event| event.t_sensor_us,
                    BatchError::NonMonotonicEvents,
                )?;
                events.extend(batch);
            }
            TRIGGERS_TOPIC => {
                let batch = unpack_triggers(&msg.data)?;
                ensure_ordered_batch(
                    &triggers,
                    &batch,
                    |trigger| trigger.t_sensor_us,
                    BatchError::NonMonotonicTriggers,
                )?;
                triggers.extend(batch);
            }
            RATES_TOPIC => {
                let batch = unpack_rates(&msg.data)?;
                ensure_ordered_batch(
                    &rates,
                    &batch,
                    |sample| sample.window_center_sensor_us,
                    BatchError::NonMonotonicRates,
                )?;
                rates.extend(batch);
            }
            SNAPSHOTS_TOPIC => {
                let batch = unpack_snapshot(&msg.data)?;
                if snapshots.last().is_some_and(|previous: &SnapshotFrame| {
                    previous.frame_center_sensor_us > batch.frame_center_sensor_us
                }) {
                    return Err(BatchError::NonMonotonicSnapshots.into());
                }
                snapshots.push(batch);
            }
            _ => {}
        }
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
) -> Result<(), TrialIoError> {
    let mut last = existing.last().map(&timestamp);
    for item in batch {
        let current = timestamp(item);
        if last.is_some_and(|previous| current < previous) {
            return Err(error.into());
        }
        last = Some(current);
    }
    Ok(())
}

fn validate_channels(summary: &mcap::Summary) -> Result<(), TrialIoError> {
    let expected = [
        (EVENTS_TOPIC, EVENTS_SCHEMA_NAME),
        (TRIGGERS_TOPIC, TRIGGERS_SCHEMA_NAME),
        (RATES_TOPIC, RATES_SCHEMA_NAME),
        (SNAPSHOTS_TOPIC, SNAPSHOTS_SCHEMA_NAME),
    ];
    for (topic, schema_name) in expected {
        let channel = summary
            .channels
            .values()
            .find(|channel| channel.topic == topic)
            .ok_or_else(|| TrialIoError::Mcap(format!("missing MCAP channel {topic}")))?;
        if channel.message_encoding != MSG_ENCODING {
            return Err(TrialIoError::Mcap(format!(
                "channel {topic} uses message encoding {}, expected {MSG_ENCODING}",
                channel.message_encoding
            )));
        }
        let schema = channel
            .schema
            .as_ref()
            .ok_or_else(|| TrialIoError::Mcap(format!("channel {topic} has no schema")))?;
        if schema.name != schema_name || schema.encoding != SCHEMA_ENCODING {
            return Err(TrialIoError::Mcap(format!(
                "channel {topic} has schema {}/{}, expected {schema_name}/{SCHEMA_ENCODING}",
                schema.name, schema.encoding
            )));
        }
    }
    Ok(())
}

fn read_summary(data: &[u8]) -> Result<mcap::Summary, TrialIoError> {
    match mcap::Summary::read(data) {
        Ok(Some(summary)) => Ok(summary),
        Ok(None) => Err(TrialIoError::Mcap(
            "file has no summary section (unclosed recording?)".into(),
        )),
        Err(e) => Err(TrialIoError::Mcap(format!(
            "summary unreadable ({e}); file may be an unclosed recording"
        ))),
    }
}

fn metadata_json(
    data: &[u8],
    summary: &mcap::Summary,
    name: &str,
) -> Result<Option<String>, TrialIoError> {
    for index in &summary.metadata_indexes {
        if index.name != name {
            continue;
        }
        let record = mcap::read::metadata(data, index).map_err(mcap_err)?;
        return Ok(record.metadata.get("json").cloned());
    }
    Ok(None)
}

fn metadata_map(
    data: &[u8],
    summary: &mcap::Summary,
    name: &str,
) -> Result<Option<BTreeMap<String, String>>, TrialIoError> {
    for index in &summary.metadata_indexes {
        if index.name != name {
            continue;
        }
        let record = mcap::read::metadata(data, index).map_err(mcap_err)?;
        return Ok(Some(record.metadata));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_path(name: &str) -> std::path::PathBuf {
        static CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let call = CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let d = std::env::temp_dir().join(format!(
            "evs-io-test-{}-{}-{call}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d.join(name)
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
    fn pack_roundtrip_events_and_triggers() {
        let evs: Vec<EventCd> = (0..5_u64)
            .map(|i| EventCd {
                t_sensor_us: 1_000 + i * 37,
                x: (i * 11) as u16,
                y: (i * 7) as u16,
                polarity: i % 2 == 0,
            })
            .collect();
        let back = unpack_events(&pack_events(&evs).unwrap()).unwrap();
        assert_eq!(back, evs);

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
        assert_eq!(unpack_triggers(&pack_triggers(&trg).unwrap()).unwrap(), trg);
    }

    #[test]
    fn unpackers_reject_nonmonotonic_timestamps() {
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
        let mut event_bytes = pack_events(&events).unwrap();
        event_bytes[16..20].copy_from_slice(&10u32.to_le_bytes());
        event_bytes[26..30].copy_from_slice(&0u32.to_le_bytes());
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
    }

    #[test]
    fn pack_rejects_garbage() {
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
    }

    #[test]
    fn rate_records_roundtrip() {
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
        assert_eq!(
            unpack_rates(&pack_rates(&samples).unwrap()).unwrap(),
            samples
        );
    }

    #[test]
    fn snapshot_frames_roundtrip_and_validate_size() {
        let frame = SnapshotFrame {
            frame_center_sensor_us: 42_000,
            width: 4,
            height: 3,
            rgb8_row_major: vec![7; 4 * 3 * 3],
        };
        let packed = pack_snapshot(&frame).unwrap();
        assert_eq!(unpack_snapshot(&packed).unwrap(), frame);
        let mut truncated = packed;
        truncated.pop();
        assert!(unpack_snapshot(&truncated).is_err());
    }

    #[test]
    fn trial_file_roundtrip_persists_derived_channels() {
        let path = tmp_path("derived.mcap");
        {
            let mut w = TrialWriter::create(&path, &sample_meta()).unwrap();
            w.write_rates(&[RateRecord {
                window_center_sensor_us: 1_000,
                total_hz: 100.0,
                on_hz: 60.0,
                off_hz: 40.0,
                trig_rising_hz: 1.0,
            }])
            .unwrap();
            w.write_snapshot(&SnapshotFrame {
                frame_center_sensor_us: 1_000,
                width: 2,
                height: 2,
                rgb8_row_major: vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12],
            })
            .unwrap();
            w.finish("{}").unwrap();
        }
        let t = read_trial(&path).unwrap();
        assert_eq!(t.rates.len(), 1);
        assert_eq!(t.rates[0].total_hz, 100.0);
        assert_eq!(t.snapshots.len(), 1);
        assert_eq!(t.snapshots[0].width, 2);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn trial_file_roundtrip_with_metadata() {
        let path = tmp_path("trial.mcap");
        let meta = sample_meta();
        {
            let mut w = TrialWriter::create(&path, &meta).unwrap();
            let evs: Vec<EventCd> = (0..3)
                .map(|i| EventCd {
                    t_sensor_us: 500 + i,
                    x: i as u16,
                    y: 1,
                    polarity: true,
                })
                .collect();
            w.write_events(&evs).unwrap();
            w.write_triggers(&[TriggerEvent {
                t_sensor_us: 501,
                id: 0,
                rising: true,
            }])
            .unwrap();
            w.finish(r#"{"events_total":3}"#).unwrap();
        }
        let t = read_trial(&path).unwrap();
        assert_eq!(t.meta, meta);
        assert_eq!(t.events.len(), 3);
        assert_eq!(t.events[2].t_sensor_us, 502);
        assert_eq!(t.triggers.len(), 1);
        assert_eq!(t.stats_json.as_deref(), Some(r#"{"events_total":3}"#));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn crash_before_finish_still_yields_metadata_and_messages() {
        let path = tmp_path("partial.mcap");
        {
            let mut w = TrialWriter::create(&path, &sample_meta()).unwrap();
            w.write_events(&[EventCd {
                t_sensor_us: 1,
                x: 0,
                y: 0,
                polarity: true,
            }])
            .unwrap();
        }
        let t = read_trial(&path).unwrap();
        assert_eq!(t.meta.trial_id, "trial-x");
        assert_eq!(t.events.len(), 1);
        assert!(t.stats_json.is_none());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn truncated_file_reports_missing_summary() {
        let path = tmp_path("truncated.mcap");
        std::fs::write(&path, b"\x89MCAP0\r\n\x1F").unwrap();
        match read_trial(&path) {
            Err(TrialIoError::Mcap(m)) => assert!(m.contains("summary")),
            other => panic!(
                "expected summary-missing error, got {:?}",
                other.map(|t| t.events.len())
            ),
        }
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
