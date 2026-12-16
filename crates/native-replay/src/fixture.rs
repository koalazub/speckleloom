use std::{
    borrow::Cow,
    collections::BTreeMap,
    fs::File,
    io::{BufWriter, Write},
    path::Path,
};

use mcap::records::{MessageHeader, Metadata};
use mcap::{Attachment, Compression, WriteOptions, Writer};
use native_stream_types::{
    MAX_NATIVE_BATCH_EVENTS, PiezoBatch, PiezoSample, SensorGeometry, UINT16_SENSOR_BOUNDS,
    encode_piezo_batch,
};

use crate::{
    EVENT_SCHEMA, EVENT_SCHEMA_NAME, EVENT_TOPIC, FRAME_SCHEMA, FRAME_SCHEMA_NAME, FRAME_TOPIC,
    MAX_DEVICE_ATTACHMENT_BYTES, MESSAGE_ENCODING, NativeReplayError, NativeReplayResult,
    PIEZO_SCHEMA, PIEZO_SCHEMA_NAME, PIEZO_TOPIC, RATE_SCHEMA, RATE_SCHEMA_NAME, RATE_TOPIC,
    TRIGGER_SCHEMA, TRIGGER_SCHEMA_NAME, TRIGGER_TOPIC,
};

const LOG_TIME_BASE_NS: u64 = 1_700_000_000_000_000_000;

#[derive(Clone, Debug)]
pub struct FixtureConfig {
    pub events: u64,
    pub events_per_message: usize,
    pub trigger_interval_us: u64,
    pub start_us: u64,
    pub width: u32,
    pub height: u32,
    pub chunk_size_bytes: u64,
    pub indexed: bool,
    pub message_indexes: bool,
    pub device_attachment: Option<Vec<u8>>,
}

impl FixtureConfig {
    pub const DEFAULT: Self = Self {
        events: 10_000,
        events_per_message: 1_024,
        trigger_interval_us: 100_000,
        start_us: 0,
        width: 1_280,
        height: 720,
        chunk_size_bytes: 64 * 1024,
        indexed: true,
        message_indexes: true,
        device_attachment: None,
    };
}

impl Default for FixtureConfig {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl FixtureConfig {
    fn geometry(&self) -> NativeReplayResult<SensorGeometry> {
        SensorGeometry::new_bounded(self.width, self.height, UINT16_SENSOR_BOUNDS).map_err(
            |error| {
                NativeReplayError::InvalidOption(format!(
                    "fixture geometry is outside the uint16 sensor bounds: {error}"
                ))
            },
        )
    }

    pub fn validate(&self) -> NativeReplayResult<()> {
        let _ = self.geometry()?;
        self.validate_fields()
    }

    fn validate_fields(&self) -> NativeReplayResult<()> {
        if self.events == 0 {
            return Err(NativeReplayError::InvalidOption(
                "fixture event count must be positive".to_owned(),
            ));
        }
        if self.events_per_message == 0 || self.events_per_message > MAX_NATIVE_BATCH_EVENTS {
            return Err(NativeReplayError::InvalidOption(format!(
                "fixture events_per_message must be between 1 and {MAX_NATIVE_BATCH_EVENTS}"
            )));
        }
        if self.trigger_interval_us == 0 {
            return Err(NativeReplayError::InvalidOption(
                "fixture trigger interval must be positive".to_owned(),
            ));
        }
        if self.chunk_size_bytes == 0 {
            return Err(NativeReplayError::InvalidOption(
                "fixture chunk size must be positive".to_owned(),
            ));
        }
        if self
            .device_attachment
            .as_ref()
            .is_some_and(|attachment| attachment.len() > MAX_DEVICE_ATTACHMENT_BYTES)
        {
            return Err(NativeReplayError::InvalidOption(
                "fixture device attachment exceeds the replay limit".to_owned(),
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FixtureReport {
    pub events: u64,
    pub triggers: u64,
    pub event_messages: u64,
    pub trigger_messages: u64,
    pub piezo_messages: u64,
    pub bytes: u64,
}

pub fn write_fixture(path: &Path, config: &FixtureConfig) -> NativeReplayResult<FixtureReport> {
    write_fixture_inner(path, config, 0)
}

pub fn write_fixture_with_piezo_messages(
    path: &Path,
    config: &FixtureConfig,
    piezo_messages: u64,
) -> NativeReplayResult<FixtureReport> {
    write_fixture_inner(path, config, piezo_messages)
}

fn write_fixture_inner(
    path: &Path,
    config: &FixtureConfig,
    piezo_messages: u64,
) -> NativeReplayResult<FixtureReport> {
    let geometry = config.geometry()?;
    config.validate_fields()?;
    let options = WriteOptions::new()
        .profile("")
        .library("Prophesee Capture fixture")
        .compression(Some(Compression::Zstd))
        .chunk_size(Some(config.chunk_size_bytes))
        .compression_level(1)
        .emit_summary_records(config.indexed)
        .emit_summary_offsets(config.indexed)
        .emit_message_indexes(config.indexed && config.message_indexes)
        .emit_chunk_indexes(config.indexed)
        .emit_statistics(config.indexed)
        .emit_metadata_indexes(config.indexed)
        .emit_attachment_indexes(config.indexed)
        .repeat_channels(config.indexed)
        .repeat_schemas(config.indexed)
        .calculate_chunk_crcs(true)
        .calculate_data_section_crc(true)
        .calculate_summary_section_crc(config.indexed);
    let file = File::create(path)?;
    let mut writer = Writer::with_options(BufWriter::new(file), options)?;
    let event_schema = writer.add_schema(EVENT_SCHEMA_NAME, MESSAGE_ENCODING, EVENT_SCHEMA)?;
    let trigger_schema =
        writer.add_schema(TRIGGER_SCHEMA_NAME, MESSAGE_ENCODING, TRIGGER_SCHEMA)?;
    let rate_schema = writer.add_schema(RATE_SCHEMA_NAME, MESSAGE_ENCODING, RATE_SCHEMA)?;
    let frame_schema = writer.add_schema(FRAME_SCHEMA_NAME, MESSAGE_ENCODING, FRAME_SCHEMA)?;
    let piezo_schema = writer.add_schema(PIEZO_SCHEMA_NAME, MESSAGE_ENCODING, PIEZO_SCHEMA)?;
    let event_channel = writer.add_channel(
        event_schema,
        EVENT_TOPIC,
        MESSAGE_ENCODING,
        &BTreeMap::new(),
    )?;
    let trigger_channel = writer.add_channel(
        trigger_schema,
        TRIGGER_TOPIC,
        MESSAGE_ENCODING,
        &BTreeMap::new(),
    )?;
    let _rate_channel =
        writer.add_channel(rate_schema, RATE_TOPIC, MESSAGE_ENCODING, &BTreeMap::new())?;
    let _frame_channel = writer.add_channel(
        frame_schema,
        FRAME_TOPIC,
        MESSAGE_ENCODING,
        &BTreeMap::new(),
    )?;
    let piezo_channel = writer.add_channel(
        piezo_schema,
        PIEZO_TOPIC,
        MESSAGE_ENCODING,
        &BTreeMap::new(),
    )?;
    let mut bench = BTreeMap::new();
    bench.insert("schema_version".to_owned(), "1".to_owned());
    bench.insert("source_kind".to_owned(), "synthetic".to_owned());
    bench.insert("sensor_width".to_owned(), geometry.width().to_string());
    bench.insert("sensor_height".to_owned(), geometry.height().to_string());
    bench.insert("sensor_time_unit".to_owned(), "microseconds".to_owned());
    bench.insert("sensor_time_domain".to_owned(), "sensor_clock".to_owned());
    writer.write_metadata(&Metadata {
        name: "bench".to_owned(),
        metadata: bench,
    })?;
    if let Some(attachment) = config.device_attachment.as_deref() {
        writer.attach(&Attachment {
            log_time: LOG_TIME_BASE_NS,
            create_time: LOG_TIME_BASE_NS,
            name: "device.pcapmsg".to_owned(),
            media_type: "application/x-flatbuffers".to_owned(),
            data: Cow::Borrowed(attachment),
        })?;
    }
    let mut event_sequence = 0_u32;
    let mut trigger_sequence = 0_u32;
    let mut events_written = 0_u64;
    let mut triggers_written = 0_u64;
    let mut event_messages = 0_u64;
    let mut trigger_messages = 0_u64;
    let mut piezo_sequence = 0_u32;
    let mut piezo_written = 0_u64;
    let mut next_trigger_us = config.start_us;
    let mut batch_start_us = config.start_us;
    while events_written < config.events {
        let remaining = config.events - events_written;
        let count = remaining.min(config.events_per_message as u64) as usize;
        let batch_end_us = batch_start_us + count as u64 - 1;
        while next_trigger_us <= batch_end_us {
            let payload = trigger_payload(next_trigger_us, (triggers_written % 2) as u8);
            write_message(
                &mut writer,
                trigger_channel,
                &mut trigger_sequence,
                next_trigger_us,
                &payload,
            )?;
            triggers_written += 1;
            trigger_messages += 1;
            next_trigger_us = next_trigger_us
                .checked_add(config.trigger_interval_us)
                .ok_or_else(|| {
                    NativeReplayError::InvalidOption(
                        "fixture trigger schedule overflows".to_owned(),
                    )
                })?;
        }
        let payload = event_payload(batch_start_us, count, events_written, geometry);
        write_message(
            &mut writer,
            event_channel,
            &mut event_sequence,
            batch_start_us,
            &payload,
        )?;
        events_written += count as u64;
        event_messages += 1;
        if piezo_written < piezo_messages {
            let payload = encode_piezo_batch(&PiezoBatch {
                samples: vec![PiezoSample {
                    device_us: batch_start_us,
                    raw: 2048,
                    host_mono_ns: batch_start_us.saturating_mul(1_000),
                }],
            })
            .map_err(|error| {
                NativeReplayError::InvalidOption(format!(
                    "fixture piezo payload is invalid: {error}"
                ))
            })?;
            write_message(
                &mut writer,
                piezo_channel,
                &mut piezo_sequence,
                batch_start_us,
                &payload,
            )?;
            piezo_written += 1;
        }
        batch_start_us = batch_end_us + 1;
    }
    let mut run_stats = BTreeMap::new();
    run_stats.insert("events_total".to_owned(), events_written.to_string());
    run_stats.insert("triggers_total".to_owned(), triggers_written.to_string());
    run_stats.insert("sensor_width".to_owned(), geometry.width().to_string());
    run_stats.insert("sensor_height".to_owned(), geometry.height().to_string());
    writer.write_metadata(&Metadata {
        name: "run_stats".to_owned(),
        metadata: run_stats,
    })?;
    writer.finish()?;
    let mut inner = writer.into_inner();
    inner.flush()?;
    let bytes = std::fs::metadata(path)?.len();
    Ok(FixtureReport {
        events: events_written,
        triggers: triggers_written,
        event_messages,
        trigger_messages,
        piezo_messages: piezo_written,
        bytes,
    })
}

fn write_message(
    writer: &mut Writer<BufWriter<File>>,
    channel_id: u16,
    sequence: &mut u32,
    sensor_us: u64,
    payload: &[u8],
) -> NativeReplayResult<()> {
    let log_time = LOG_TIME_BASE_NS
        .checked_add(sensor_us.checked_mul(1_000).ok_or_else(|| {
            NativeReplayError::InvalidOption("fixture log time overflows".to_owned())
        })?)
        .ok_or_else(|| NativeReplayError::InvalidOption("fixture log time overflows".to_owned()))?;
    writer.write_to_known_channel(
        &MessageHeader {
            channel_id,
            sequence: *sequence,
            log_time,
            publish_time: log_time,
        },
        payload,
    )?;
    *sequence = sequence.wrapping_add(1);
    Ok(())
}

fn event_payload(
    base_us: u64,
    count: usize,
    first_ordinal: u64,
    geometry: SensorGeometry,
) -> Vec<u8> {
    let mut payload = Vec::with_capacity(16 + count * 10);
    payload.extend_from_slice(b"EVB1");
    payload.extend_from_slice(&(count as u32).to_le_bytes());
    payload.extend_from_slice(&base_us.to_le_bytes());
    for ordinal in 0..count {
        let index = first_ordinal + ordinal as u64;
        let delta = ordinal as u32;
        let x = ((index * 37 + 11) % u64::from(geometry.width())) as u16;
        let y = ((index * 53 + 7) % u64::from(geometry.height())) as u16;
        payload.extend_from_slice(&delta.to_le_bytes());
        payload.extend_from_slice(&x.to_le_bytes());
        payload.extend_from_slice(&y.to_le_bytes());
        payload.push((index % 2) as u8);
        payload.push(0);
    }
    payload
}

fn trigger_payload(t_us: u64, id: u8) -> Vec<u8> {
    let mut payload = Vec::with_capacity(18);
    payload.extend_from_slice(b"TRG1");
    payload.extend_from_slice(&1_u32.to_le_bytes());
    payload.extend_from_slice(&t_us.to_le_bytes());
    payload.push(id);
    payload.push(1);
    payload
}
