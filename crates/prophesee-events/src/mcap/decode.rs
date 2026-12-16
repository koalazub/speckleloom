use std::collections::HashMap;

use native_stream_types::{MAX_NATIVE_BATCH_EVENTS, NativeEvent, NativeTrigger};

use super::super::observation_scan::BatchKind;
use super::MESSAGE_ENCODING;
use super::model::{ChannelInfo, DeviceGeometry, SchemaInfo, SensorRecord, TimeStats};

fn read_u16(data: &[u8], offset: usize) -> Result<u16, String> {
    data.get(offset..offset + 2)
        .and_then(|bytes| bytes.try_into().ok())
        .map(u16::from_le_bytes)
        .ok_or_else(|| "MCAP payload is missing a uint16 field".into())
}

fn read_u64(data: &[u8], offset: usize) -> Result<u64, String> {
    data.get(offset..offset + 8)
        .and_then(|bytes| bytes.try_into().ok())
        .map(u64::from_le_bytes)
        .ok_or_else(|| "MCAP payload is missing a uint64 field".into())
}

pub(crate) fn register_topic(slot: &mut Option<u16>, id: u16, topic: &str) -> Result<(), String> {
    if slot.is_some_and(|previous| previous != id) {
        return Err(format!("MCAP has multiple channels named {topic}"));
    }
    *slot = Some(id);
    Ok(())
}

pub(crate) fn validate_schema(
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

pub(crate) fn decode_sensor_batch<F>(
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
        BatchKind::Events => {
            let geometry = geometry.ok_or_else(|| {
                "MCAP /events data requires a preceding device.pcapmsg geometry attachment"
                    .to_owned()
            })?;
            decode_events(data, geometry, last_us, stats, on_record)
        }
        BatchKind::Triggers => decode_triggers(data, last_us, stats, on_record),
    }
}

pub(crate) fn decode_events<F>(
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
    let count = u32::from_le_bytes(
        data[4..8]
            .try_into()
            .map_err(|_| "invalid EVB1 event count width".to_string())?,
    );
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
    let base_us = read_u64(data, 8)?;
    if count == 0 && base_us != 0 {
        return Err("empty EVB1 event batch has a nonzero timestamp base".into());
    }
    for record in data[16..].as_chunks::<10>().0 {
        let delta_us = u32::from_le_bytes(
            record[0..4]
                .try_into()
                .map_err(|_| "invalid EVB1 event delta width".to_string())?,
        );
        let timestamp_us = base_us.checked_add(u64::from(delta_us)).ok_or_else(|| {
            "EVB1 absolute sensor timestamp exceeds uint64 microseconds".to_string()
        })?;
        let x = read_u16(record, 4)?;
        let y = read_u16(record, 6)?;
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

pub(crate) fn decode_triggers<F>(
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
    let count = u32::from_le_bytes(
        data[4..8]
            .try_into()
            .map_err(|_| "invalid TRG1 trigger count width".to_string())?,
    );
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
        let timestamp_us = read_u64(record, 0)?;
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
