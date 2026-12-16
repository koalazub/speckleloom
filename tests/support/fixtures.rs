use std::{borrow::Cow, collections::BTreeMap, fs::File, io::BufWriter, path::Path};

use mcap::{
    Attachment, Compression, WriteOptions, Writer,
    records::{MessageHeader, Metadata},
};
use native_replay::fixture::{FixtureConfig, FixtureReport, write_fixture};
use native_stream_types::mcap_contract::{EVENT_CHANNEL, MESSAGE_ENCODING, TRIGGER_CHANNEL};

use super::protocol::{self, DeviceInfo};

pub const FIXTURE_WIDTH: u32 = 320;
pub const FIXTURE_HEIGHT: u32 = 240;
const DEFAULT_EVENTS_PER_MESSAGE: usize = 1_000;
const DEFAULT_CHUNK_BYTES: u64 = 64 * 1024;
const LOG_TIME_BASE_NS: u64 = 1_700_000_000_000_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipSourceVariant {
    MissingBenchMetadata,
    MissingRunStatsMetadata,
    MissingDeviceAttachment,
    MissingSummary,
    InvalidDeviceAttachment,
}

pub fn device_info(serial: &str) -> DeviceInfo {
    DeviceInfo {
        name: "Prophesee EVK4".into(),
        serial: serial.into(),
        width: FIXTURE_WIDTH,
        height: FIXTURE_HEIGHT,
    }
}

pub fn device_attachment(serial: &str) -> (DeviceInfo, Vec<u8>) {
    let device = device_info(serial);
    let attachment = protocol::session_ready(Some(&device), 0).expect("device attachment");
    (device, attachment)
}

pub fn standard_fixture_config(
    events: u64,
    trigger_interval_us: u64,
    indexed: bool,
    device_attachment: Option<Vec<u8>>,
) -> FixtureConfig {
    FixtureConfig {
        events,
        events_per_message: DEFAULT_EVENTS_PER_MESSAGE,
        trigger_interval_us,
        start_us: 0,
        width: FIXTURE_WIDTH,
        height: FIXTURE_HEIGHT,
        chunk_size_bytes: DEFAULT_CHUNK_BYTES,
        indexed,
        message_indexes: indexed,
        device_attachment,
    }
}

pub fn fixture(path: &Path, events: u64, indexed: bool) -> FixtureReport {
    write_fixture(path, &standard_fixture_config(events, 5_000, indexed, None)).expect("fixture")
}

pub fn clip_fixture(
    path: &Path,
    events: u64,
    trigger_interval_us: u64,
) -> (DeviceInfo, FixtureReport) {
    let (device, attachment) = device_attachment("clip-fixture");
    let report = write_fixture(
        path,
        &standard_fixture_config(events, trigger_interval_us, true, Some(attachment)),
    )
    .expect("clip fixture");
    (device, report)
}

pub fn device_fixture(path: &Path, events: u64, serial: &str) -> (DeviceInfo, FixtureReport) {
    let (device, attachment) = device_attachment(serial);
    let report = write_fixture(
        path,
        &standard_fixture_config(events, 5_000, true, Some(attachment)),
    )
    .expect("device fixture");
    (device, report)
}

pub fn benchmark_fixture(path: &Path, events: u64) -> FixtureReport {
    write_fixture(
        path,
        &FixtureConfig {
            events,
            events_per_message: 8_192,
            trigger_interval_us: 100_000,
            start_us: 0,
            width: 640,
            height: 480,
            chunk_size_bytes: 1024 * 1024,
            indexed: true,
            message_indexes: true,
            device_attachment: None,
        },
    )
    .expect("benchmark fixture")
}

pub fn write_clip_source_variant(path: &Path, variant: ClipSourceVariant) -> FixtureReport {
    let events = 10_000_u64;
    let trigger_interval_us = 150_u64;
    let indexed = variant != ClipSourceVariant::MissingSummary;
    let mut writer = Writer::with_options(
        BufWriter::new(File::create(path).expect("create clip source variant")),
        WriteOptions::new()
            .profile("")
            .library("Prophesee Capture test fixture")
            .compression(Some(Compression::Zstd))
            .chunk_size(Some(DEFAULT_CHUNK_BYTES))
            .compression_level(1)
            .emit_summary_records(indexed)
            .emit_summary_offsets(indexed)
            .emit_message_indexes(indexed)
            .emit_chunk_indexes(indexed)
            .emit_statistics(indexed)
            .emit_metadata_indexes(indexed)
            .emit_attachment_indexes(indexed)
            .repeat_channels(indexed)
            .repeat_schemas(indexed)
            .calculate_chunk_crcs(true)
            .calculate_data_section_crc(true)
            .calculate_summary_section_crc(indexed),
    )
    .expect("clip variant writer");
    let event_schema = writer
        .add_schema(
            EVENT_CHANNEL.schema_name,
            MESSAGE_ENCODING,
            EVENT_CHANNEL.schema,
        )
        .expect("event schema");
    let trigger_schema = writer
        .add_schema(
            TRIGGER_CHANNEL.schema_name,
            MESSAGE_ENCODING,
            TRIGGER_CHANNEL.schema,
        )
        .expect("trigger schema");
    let event_channel = writer
        .add_channel(
            event_schema,
            EVENT_CHANNEL.topic,
            MESSAGE_ENCODING,
            &BTreeMap::new(),
        )
        .expect("event channel");
    let trigger_channel = writer
        .add_channel(
            trigger_schema,
            TRIGGER_CHANNEL.topic,
            MESSAGE_ENCODING,
            &BTreeMap::new(),
        )
        .expect("trigger channel");
    if variant != ClipSourceVariant::MissingBenchMetadata {
        writer
            .write_metadata(&Metadata {
                name: "bench".into(),
                metadata: BTreeMap::from([
                    ("schema_version".into(), "1".into()),
                    ("source_kind".into(), "synthetic".into()),
                    ("sensor_width".into(), FIXTURE_WIDTH.to_string()),
                    ("sensor_height".into(), FIXTURE_HEIGHT.to_string()),
                    ("sensor_time_unit".into(), "microseconds".into()),
                    ("sensor_time_domain".into(), "sensor_clock".into()),
                ]),
            })
            .expect("bench metadata");
    }
    let attachment = match variant {
        ClipSourceVariant::MissingDeviceAttachment => None,
        ClipSourceVariant::InvalidDeviceAttachment => {
            Some(b"not a session ready envelope".to_vec())
        }
        ClipSourceVariant::MissingBenchMetadata
        | ClipSourceVariant::MissingRunStatsMetadata
        | ClipSourceVariant::MissingSummary => Some(device_attachment("variant-fixture").1),
    };
    if let Some(bytes) = attachment {
        writer
            .attach(&Attachment {
                log_time: LOG_TIME_BASE_NS,
                create_time: LOG_TIME_BASE_NS,
                name: "device.pcapmsg".into(),
                media_type: "application/x-flatbuffers".into(),
                data: Cow::Owned(bytes),
            })
            .expect("device attachment");
    }
    let mut event_sequence = 0_u32;
    let mut trigger_sequence = 0_u32;
    let mut events_written = 0_u64;
    let mut triggers_written = 0_u64;
    let mut next_trigger_us = 0_u64;
    let mut batch_start_us = 0_u64;
    while events_written < events {
        let remaining = events - events_written;
        let count = remaining.min(DEFAULT_EVENTS_PER_MESSAGE as u64) as usize;
        let batch_end_us = batch_start_us + count as u64 - 1;
        while next_trigger_us <= batch_end_us {
            let mut payload = Vec::with_capacity(18);
            payload.extend_from_slice(b"TRG1");
            payload.extend_from_slice(&1_u32.to_le_bytes());
            payload.extend_from_slice(&next_trigger_us.to_le_bytes());
            payload.push((triggers_written % 2) as u8);
            payload.push(1);
            write_message(
                &mut writer,
                trigger_channel,
                &mut trigger_sequence,
                next_trigger_us,
                &payload,
            );
            triggers_written += 1;
            next_trigger_us = next_trigger_us
                .checked_add(trigger_interval_us)
                .expect("trigger schedule");
        }
        let mut payload = Vec::with_capacity(16 + count * 10);
        payload.extend_from_slice(b"EVB1");
        payload.extend_from_slice(&(count as u32).to_le_bytes());
        payload.extend_from_slice(&batch_start_us.to_le_bytes());
        for ordinal in 0..count {
            let index = events_written + ordinal as u64;
            payload.extend_from_slice(&(ordinal as u32).to_le_bytes());
            payload.extend_from_slice(
                &(((index * 37 + 11) % u64::from(FIXTURE_WIDTH)) as u16).to_le_bytes(),
            );
            payload.extend_from_slice(
                &(((index * 53 + 7) % u64::from(FIXTURE_HEIGHT)) as u16).to_le_bytes(),
            );
            payload.push((index % 2) as u8);
            payload.push(0);
        }
        write_message(
            &mut writer,
            event_channel,
            &mut event_sequence,
            batch_start_us,
            &payload,
        );
        events_written += count as u64;
        batch_start_us = batch_end_us + 1;
    }
    if variant != ClipSourceVariant::MissingRunStatsMetadata {
        writer
            .write_metadata(&Metadata {
                name: "run_stats".into(),
                metadata: BTreeMap::from([
                    ("events_total".into(), events_written.to_string()),
                    ("triggers_total".into(), triggers_written.to_string()),
                    ("sensor_width".into(), FIXTURE_WIDTH.to_string()),
                    ("sensor_height".into(), FIXTURE_HEIGHT.to_string()),
                ]),
            })
            .expect("run_stats metadata");
    }
    writer.finish().expect("finish clip source variant");
    let mut inner = writer.into_inner();
    std::io::Write::flush(&mut inner).expect("flush clip source variant");
    FixtureReport {
        events: events_written,
        triggers: triggers_written,
        event_messages: events_written / DEFAULT_EVENTS_PER_MESSAGE as u64,
        trigger_messages: triggers_written,
        piezo_messages: 0,
        bytes: std::fs::metadata(path)
            .expect("clip source variant size")
            .len(),
    }
}

fn write_message(
    writer: &mut Writer<BufWriter<File>>,
    channel_id: u16,
    sequence: &mut u32,
    sensor_us: u64,
    payload: &[u8],
) {
    let log_time = LOG_TIME_BASE_NS
        .checked_add(sensor_us.checked_mul(1_000).expect("log time"))
        .expect("log time");
    writer
        .write_to_known_channel(
            &MessageHeader {
                channel_id,
                sequence: *sequence,
                log_time,
                publish_time: log_time,
            },
            payload,
        )
        .expect("write fixture message");
    *sequence = sequence.wrapping_add(1);
}
