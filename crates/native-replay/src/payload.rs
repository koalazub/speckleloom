use native_stream_types::{MAX_NATIVE_BATCH_EVENTS, NativeEvent, NativeTrigger};

use crate::{NativeReplayError, NativeReplayResult, SensorGeometry};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EventPayloadSummary {
    pub(crate) count: u64,
    pub(crate) first_us: u64,
    pub(crate) last_us: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TriggerPayloadSummary {
    pub(crate) count: u64,
    pub(crate) first_us: u64,
    pub(crate) last_us: u64,
}

pub(crate) fn decode_event_payload(
    data: &[u8],
    geometry: SensorGeometry,
    mut push: impl FnMut(NativeEvent),
) -> NativeReplayResult<Option<EventPayloadSummary>> {
    if data.len() < 16 || &data[..4] != b"EVB1" {
        return Err(NativeReplayError::InvalidSource(
            "invalid EVB1 event payload header".to_owned(),
        ));
    }
    let count = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
    let count = usize::try_from(count).map_err(|error| {
        NativeReplayError::InvalidSource(format!("event payload count is invalid: {error}"))
    })?;
    if count > MAX_NATIVE_BATCH_EVENTS {
        return Err(NativeReplayError::LimitExceeded(format!(
            "EVB1 batch has {count} events; limit is {MAX_NATIVE_BATCH_EVENTS}"
        )));
    }
    let expected_len = count
        .checked_mul(10)
        .and_then(|length| length.checked_add(16))
        .ok_or_else(|| {
            NativeReplayError::InvalidSource("EVB1 payload length overflows usize".to_owned())
        })?;
    if data.len() != expected_len {
        return Err(NativeReplayError::InvalidSource(format!(
            "EVB1 count/length mismatch: {count} records require {expected_len} bytes, found {}",
            data.len()
        )));
    }
    let base_us = u64::from_le_bytes([
        data[8], data[9], data[10], data[11], data[12], data[13], data[14], data[15],
    ]);
    if count == 0 {
        if base_us != 0 {
            return Err(NativeReplayError::InvalidSource(
                "empty EVB1 batch has a nonzero timestamp base".to_owned(),
            ));
        }
        return Ok(None);
    }
    let records = &data[16..];
    if records.len() % 10 != 0 {
        return Err(NativeReplayError::InvalidSource(
            "EVB1 event records are not aligned to ten bytes".to_owned(),
        ));
    }
    let mut previous_delta = 0_u32;
    let mut first_us = None;
    let mut last_us = 0_u64;
    for (ordinal, record) in records.as_chunks::<10>().0.iter().enumerate() {
        let delta = u32::from_le_bytes([record[0], record[1], record[2], record[3]]);
        let x = u16::from_le_bytes([record[4], record[5]]);
        let y = u16::from_le_bytes([record[6], record[7]]);
        let polarity = record[8];
        let padding = record[9];
        if polarity > 1 || padding != 0 {
            return Err(NativeReplayError::InvalidSource(
                "EVB1 event has invalid polarity or a nonzero reserved byte".to_owned(),
            ));
        }
        if !geometry.contains(x, y) {
            return Err(NativeReplayError::InvalidSource(format!(
                "EVB1 coordinate ({x}, {y}) exceeds geometry {}x{}",
                geometry.width(),
                geometry.height()
            )));
        }
        if ordinal > 0 && delta < previous_delta {
            return Err(NativeReplayError::InvalidSource(
                "EVB1 event timestamps regress within a batch".to_owned(),
            ));
        }
        let timestamp_us = base_us.checked_add(u64::from(delta)).ok_or_else(|| {
            NativeReplayError::InvalidSource(
                "EVB1 absolute sensor timestamp exceeds uint64 microseconds".to_owned(),
            )
        })?;
        previous_delta = delta;
        if first_us.is_none() {
            first_us = Some(timestamp_us);
        }
        last_us = timestamp_us;
        push(NativeEvent {
            t_us: timestamp_us,
            x,
            y,
            on: polarity == 1,
        });
    }
    let first_us = first_us.ok_or_else(|| {
        NativeReplayError::InvalidSource("EVB1 nonempty batch has no timestamps".to_owned())
    })?;
    Ok(Some(EventPayloadSummary {
        count: count as u64,
        first_us,
        last_us,
    }))
}

pub(crate) fn decode_trigger_payload(
    data: &[u8],
    mut push: impl FnMut(NativeTrigger),
) -> NativeReplayResult<Option<TriggerPayloadSummary>> {
    if data.len() < 8 || &data[..4] != b"TRG1" {
        return Err(NativeReplayError::InvalidSource(
            "invalid TRG1 trigger payload header".to_owned(),
        ));
    }
    let count = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
    let count = usize::try_from(count).map_err(|error| {
        NativeReplayError::InvalidSource(format!("trigger payload count is invalid: {error}"))
    })?;
    if count > MAX_NATIVE_BATCH_EVENTS {
        return Err(NativeReplayError::LimitExceeded(format!(
            "TRG1 batch has {count} triggers; limit is {MAX_NATIVE_BATCH_EVENTS}"
        )));
    }
    let expected_len = count
        .checked_mul(10)
        .and_then(|length| length.checked_add(8))
        .ok_or_else(|| {
            NativeReplayError::InvalidSource("TRG1 payload length overflows usize".to_owned())
        })?;
    if data.len() != expected_len {
        return Err(NativeReplayError::InvalidSource(format!(
            "TRG1 count/length mismatch: {count} records require {expected_len} bytes, found {}",
            data.len()
        )));
    }
    if count == 0 {
        return Ok(None);
    }
    let records = &data[8..];
    if records.len() % 10 != 0 {
        return Err(NativeReplayError::InvalidSource(
            "TRG1 trigger records are not aligned to ten bytes".to_owned(),
        ));
    }
    let mut previous_us = None;
    let mut first_us = 0_u64;
    let mut last_us = 0_u64;
    for (ordinal, record) in records.as_chunks::<10>().0.iter().enumerate() {
        let timestamp_us = u64::from_le_bytes([
            record[0], record[1], record[2], record[3], record[4], record[5], record[6], record[7],
        ]);
        let id = record[8];
        let rising = record[9];
        if rising > 1 {
            return Err(NativeReplayError::InvalidSource(
                "TRG1 trigger has an invalid rising edge value".to_owned(),
            ));
        }
        if previous_us.is_some_and(|previous| timestamp_us < previous) {
            return Err(NativeReplayError::InvalidSource(
                "TRG1 trigger timestamps regress within a batch".to_owned(),
            ));
        }
        if ordinal == 0 {
            first_us = timestamp_us;
        }
        previous_us = Some(timestamp_us);
        last_us = timestamp_us;
        push(NativeTrigger {
            t_us: timestamp_us,
            id,
            rising: rising == 1,
        });
    }
    Ok(Some(TriggerPayloadSummary {
        count: count as u64,
        first_us,
        last_us,
    }))
}

pub(crate) fn validate_rate_payload(data: &[u8]) -> NativeReplayResult<()> {
    if data.len() < 8 || &data[..4] != b"RTE1" {
        return Err(NativeReplayError::InvalidSource(
            "invalid RTE1 rate payload header".to_owned(),
        ));
    }
    let count = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
    let count = usize::try_from(count).map_err(|error| {
        NativeReplayError::InvalidSource(format!("rate payload count is invalid: {error}"))
    })?;
    if count > MAX_NATIVE_BATCH_EVENTS {
        return Err(NativeReplayError::LimitExceeded(format!(
            "RTE1 batch has {count} rates; limit is {MAX_NATIVE_BATCH_EVENTS}"
        )));
    }
    let expected_len = count
        .checked_mul(24)
        .and_then(|length| length.checked_add(8))
        .ok_or_else(|| {
            NativeReplayError::InvalidSource("RTE1 payload length overflows usize".to_owned())
        })?;
    if data.len() != expected_len {
        return Err(NativeReplayError::InvalidSource(format!(
            "RTE1 count/length mismatch: {count} records require {expected_len} bytes, found {}",
            data.len()
        )));
    }
    for record in data[8..].as_chunks::<24>().0 {
        for offset in [8, 12, 16, 20] {
            let value = f32::from_le_bytes([
                record[offset],
                record[offset + 1],
                record[offset + 2],
                record[offset + 3],
            ]);
            if !value.is_finite() || value < 0.0 {
                return Err(NativeReplayError::InvalidSource(
                    "RTE1 rate contains an invalid value".to_owned(),
                ));
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_frame_payload(
    data: &[u8],
    geometry: SensorGeometry,
) -> NativeReplayResult<()> {
    if data.len() < 16 || &data[..4] != b"FRM1" {
        return Err(NativeReplayError::InvalidSource(
            "invalid FRM1 frame payload header".to_owned(),
        ));
    }
    let width = u16::from_le_bytes([data[12], data[13]]);
    let height = u16::from_le_bytes([data[14], data[15]]);
    let frame = SensorGeometry::new_bounded(
        u32::from(width),
        u32::from(height),
        native_stream_types::UINT16_SENSOR_BOUNDS,
    )
    .map_err(|error| {
        NativeReplayError::InvalidSource(format!(
            "FRM1 frame geometry exceeds the sensor bounds: {error}"
        ))
    })?;
    if !frame.fits_within(geometry) {
        return Err(NativeReplayError::InvalidSource(
            "FRM1 frame geometry exceeds the sensor bounds".to_owned(),
        ));
    }
    let expected_len = frame
        .pixel_count_usize()
        .map_err(|error| {
            NativeReplayError::InvalidSource(format!(
                "FRM1 payload length overflows usize: {error}"
            ))
        })?
        .checked_mul(3)
        .and_then(|bytes| bytes.checked_add(16))
        .ok_or_else(|| {
            NativeReplayError::InvalidSource("FRM1 payload length overflows usize".to_owned())
        })?;
    if data.len() != expected_len {
        return Err(NativeReplayError::InvalidSource(format!(
            "FRM1 payload length mismatch: expected {expected_len}, found {}",
            data.len()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn overflowing_event_payload(base_us: u64, delta: u32) -> Vec<u8> {
        let mut payload = Vec::with_capacity(26);
        payload.extend_from_slice(b"EVB1");
        payload.extend_from_slice(&1_u32.to_le_bytes());
        payload.extend_from_slice(&base_us.to_le_bytes());
        payload.extend_from_slice(&delta.to_le_bytes());
        payload.extend_from_slice(&1_u16.to_le_bytes());
        payload.extend_from_slice(&1_u16.to_le_bytes());
        payload.push(0);
        payload.push(0);
        payload
    }

    #[test]
    fn event_payload_rejects_overflowing_timestamp_without_wrapping() {
        let payload = overflowing_event_payload(u64::MAX, 1);
        let error = decode_event_payload(&payload, SensorGeometry::new(8, 8).unwrap(), |_| {})
            .expect_err("overflow must be rejected");
        assert!(matches!(error, NativeReplayError::InvalidSource(_)));
        assert!(error.to_string().contains("uint64"))
    }

    #[test]
    fn event_payload_rejects_overflow_at_first_record() {
        let payload = overflowing_event_payload(u64::MAX, 7);
        let error = decode_event_payload(&payload, SensorGeometry::new(8, 8).unwrap(), |_| {})
            .expect_err("overflow must be rejected");
        assert!(matches!(error, NativeReplayError::InvalidSource(_)));
    }

    fn frame_payload(width: u16, height: u16, pixel_bytes: usize) -> Vec<u8> {
        let mut payload = vec![0_u8; 16 + pixel_bytes];
        payload[..4].copy_from_slice(b"FRM1");
        payload[12..14].copy_from_slice(&width.to_le_bytes());
        payload[14..16].copy_from_slice(&height.to_le_bytes());
        payload
    }

    #[test]
    fn frame_payload_uses_checked_geometry_for_zero_bounds_and_length() {
        let geometry = SensorGeometry::new(8, 8).unwrap();
        assert!(validate_frame_payload(&frame_payload(0, 1, 0), geometry).is_err());
        assert!(validate_frame_payload(&frame_payload(1, 0, 0), geometry).is_err());
        assert!(validate_frame_payload(&frame_payload(9, 1, 27), geometry).is_err());
        assert!(validate_frame_payload(&frame_payload(2, 2, 11), geometry).is_err());
        assert!(validate_frame_payload(&frame_payload(2, 2, 12), geometry).is_ok());
    }
}
