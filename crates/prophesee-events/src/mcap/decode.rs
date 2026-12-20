use std::collections::HashMap;

use native_stream_types::mcap_contract::{LVDT_CHANNEL, PIEZO_CHANNEL, PIEZO_LEGACY_SCHEMA};
use native_stream_types::{MAX_NATIVE_BATCH_EVENTS, NativeEvent, NativeTrigger};

use super::super::observation_scan::BatchKind;
use super::MESSAGE_ENCODING;
use super::model::{ChannelInfo, DeviceGeometry, SchemaInfo, SensorRecord, TimeStats};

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
    validate_schema_data(channel, schemas, expected_name, &[expected_data])
}

pub(crate) fn validate_piezo_schema(
    channel: &ChannelInfo,
    schemas: &HashMap<u16, SchemaInfo>,
) -> Result<(), String> {
    validate_schema_data(
        channel,
        schemas,
        PIEZO_CHANNEL.schema_name,
        &[PIEZO_CHANNEL.schema, PIEZO_LEGACY_SCHEMA],
    )
}

pub(crate) fn validate_lvdt_schema(
    channel: &ChannelInfo,
    schemas: &HashMap<u16, SchemaInfo>,
) -> Result<(), String> {
    validate_schema(
        channel,
        schemas,
        LVDT_CHANNEL.schema_name,
        LVDT_CHANNEL.schema,
    )
}

fn validate_schema_data(
    channel: &ChannelInfo,
    schemas: &HashMap<u16, SchemaInfo>,
    expected_name: &str,
    accepted_data: &[&[u8]],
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
        || !accepted_data.contains(&schema.data.as_slice())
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
    if data.len() < 16 || data.get(..4) != Some(&b"EVB1"[..]) {
        return Err("invalid EVB1 event payload header".into());
    }
    let count_bytes = data
        .get(4..8)
        .and_then(|bytes| bytes.first_chunk::<4>())
        .ok_or_else(|| "invalid EVB1 event count width".to_string())?;
    let count = match usize::try_from(u32::from_le_bytes(*count_bytes)) {
        Ok(count) => count,
        Err(error) => return Err(format!("event count is invalid: {error}")),
    };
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
    let base_bytes = data
        .get(8..16)
        .and_then(|bytes| bytes.first_chunk::<8>())
        .ok_or_else(|| "MCAP payload is missing a uint64 field".to_string())?;
    let base_us = u64::from_le_bytes(*base_bytes);
    if count == 0 && base_us != 0 {
        return Err("empty EVB1 event batch has a nonzero timestamp base".into());
    }
    for record in data
        .get(16..)
        .ok_or_else(|| "invalid EVB1 event payload header".to_string())?
        .as_chunks::<10>()
        .0
    {
        let [d0, d1, d2, d3, x0, x1, y0, y1, polarity, padding] = *record;
        let delta_us = u32::from_le_bytes([d0, d1, d2, d3]);
        let timestamp_us = base_us.checked_add(u64::from(delta_us)).ok_or_else(|| {
            "EVB1 absolute sensor timestamp exceeds uint64 microseconds".to_string()
        })?;
        let x = u16::from_le_bytes([x0, x1]);
        let y = u16::from_le_bytes([y0, y1]);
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
    if data.len() < 8 || data.get(..4) != Some(&b"TRG1"[..]) {
        return Err("invalid TRG1 trigger payload header".into());
    }
    let count_bytes = data
        .get(4..8)
        .and_then(|bytes| bytes.first_chunk::<4>())
        .ok_or_else(|| "invalid TRG1 trigger count width".to_string())?;
    let count = match usize::try_from(u32::from_le_bytes(*count_bytes)) {
        Ok(count) => count,
        Err(error) => return Err(format!("trigger count is invalid: {error}")),
    };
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
    for record in data
        .get(8..)
        .ok_or_else(|| "invalid TRG1 trigger payload header".to_string())?
        .as_chunks::<10>()
        .0
    {
        let [t0, t1, t2, t3, t4, t5, t6, t7, id, edge] = *record;
        let timestamp_us = u64::from_le_bytes([t0, t1, t2, t3, t4, t5, t6, t7]);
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
