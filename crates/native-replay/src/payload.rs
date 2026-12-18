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

fn bytes_at<const N: usize>(data: &[u8], offset: usize) -> Option<[u8; N]> {
    let end = offset.checked_add(N)?;
    let slice = data.get(offset..end)?;
    match <[u8; N]>::try_from(slice) {
        Ok(array) => Some(array),
        Err(_) => None,
    }
}

fn u16_at(data: &[u8], offset: usize) -> Option<u16> {
    bytes_at::<2>(data, offset).map(u16::from_le_bytes)
}

fn u32_at(data: &[u8], offset: usize) -> Option<u32> {
    bytes_at::<4>(data, offset).map(u32::from_le_bytes)
}

fn u64_at(data: &[u8], offset: usize) -> Option<u64> {
    bytes_at::<8>(data, offset).map(u64::from_le_bytes)
}

pub(crate) fn decode_event_payload(
    data: &[u8],
    geometry: SensorGeometry,
    mut push: impl FnMut(NativeEvent),
) -> NativeReplayResult<Option<EventPayloadSummary>> {
    if data.len() < 16 || data.get(..4) != Some(b"EVB1".as_slice()) {
        return Err(NativeReplayError::InvalidSource(
            "invalid EVB1 event payload header".to_owned(),
        ));
    }
    let count = u32_at(data, 4).ok_or_else(|| {
        NativeReplayError::InvalidSource("EVB1 event payload count is truncated".to_owned())
    })?;
    let count = usize::try_from(count).map_err(|source| NativeReplayError::IntegerConversion {
        context: "EVB1 event payload count",
        source,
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
    let base_us = u64_at(data, 8).ok_or_else(|| {
        NativeReplayError::InvalidSource("EVB1 event timestamp base is truncated".to_owned())
    })?;
    if count == 0 {
        if base_us != 0 {
            return Err(NativeReplayError::InvalidSource(
                "empty EVB1 batch has a nonzero timestamp base".to_owned(),
            ));
        }
        return Ok(None);
    }
    let records = data.get(16..).ok_or_else(|| {
        NativeReplayError::InvalidSource("EVB1 event records are truncated".to_owned())
    })?;
    if records.len() % 10 != 0 {
        return Err(NativeReplayError::InvalidSource(
            "EVB1 event records are not aligned to ten bytes".to_owned(),
        ));
    }
    let mut previous_delta = 0_u32;
    let mut first_us = None;
    let mut last_us = 0_u64;
    for (ordinal, record) in records.as_chunks::<10>().0.iter().enumerate() {
        let &[d0, d1, d2, d3, x0, x1, y0, y1, polarity, padding] = record;
        let delta = u32::from_le_bytes([d0, d1, d2, d3]);
        let x = u16::from_le_bytes([x0, x1]);
        let y = u16::from_le_bytes([y0, y1]);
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
    if data.len() < 8 || data.get(..4) != Some(b"TRG1".as_slice()) {
        return Err(NativeReplayError::InvalidSource(
            "invalid TRG1 trigger payload header".to_owned(),
        ));
    }
    let count = u32_at(data, 4).ok_or_else(|| {
        NativeReplayError::InvalidSource("TRG1 trigger payload count is truncated".to_owned())
    })?;
    let count = usize::try_from(count).map_err(|source| NativeReplayError::IntegerConversion {
        context: "TRG1 trigger payload count",
        source,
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
    let records = data.get(8..).ok_or_else(|| {
        NativeReplayError::InvalidSource("TRG1 trigger records are truncated".to_owned())
    })?;
    if records.len() % 10 != 0 {
        return Err(NativeReplayError::InvalidSource(
            "TRG1 trigger records are not aligned to ten bytes".to_owned(),
        ));
    }
    let mut previous_us = None;
    let mut first_us = 0_u64;
    let mut last_us = 0_u64;
    for (ordinal, record) in records.as_chunks::<10>().0.iter().enumerate() {
        let &[t0, t1, t2, t3, t4, t5, t6, t7, id, rising] = record;
        let timestamp_us = u64::from_le_bytes([t0, t1, t2, t3, t4, t5, t6, t7]);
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
    if data.len() < 8 || data.get(..4) != Some(b"RTE1".as_slice()) {
        return Err(NativeReplayError::InvalidSource(
            "invalid RTE1 rate payload header".to_owned(),
        ));
    }
    let count = u32_at(data, 4).ok_or_else(|| {
        NativeReplayError::InvalidSource("RTE1 rate payload count is truncated".to_owned())
    })?;
    let count = usize::try_from(count).map_err(|source| NativeReplayError::IntegerConversion {
        context: "RTE1 rate payload count",
        source,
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
    let records = data.get(8..).ok_or_else(|| {
        NativeReplayError::InvalidSource("RTE1 rate records are truncated".to_owned())
    })?;
    for record in records.as_chunks::<24>().0 {
        for offset in [8, 12, 16, 20] {
            let bytes = bytes_at::<4>(record, offset).ok_or_else(|| {
                NativeReplayError::InvalidSource("RTE1 rate record is truncated".to_owned())
            })?;
            let value = f32::from_le_bytes(bytes);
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
    if data.len() < 16 || data.get(..4) != Some(b"FRM1".as_slice()) {
        return Err(NativeReplayError::InvalidSource(
            "invalid FRM1 frame payload header".to_owned(),
        ));
    }
    let width = u16_at(data, 12).ok_or_else(|| {
        NativeReplayError::InvalidSource("FRM1 frame width is truncated".to_owned())
    })?;
    let height = u16_at(data, 14).ok_or_else(|| {
        NativeReplayError::InvalidSource("FRM1 frame height is truncated".to_owned())
    })?;
    let frame = SensorGeometry::new_bounded(
        u32::from(width),
        u32::from(height),
        native_stream_types::UINT16_SENSOR_BOUNDS,
    )
    .map_err(|source| NativeReplayError::Geometry {
        context: "FRM1 frame geometry",
        source,
    })?;
    if !frame.fits_within(geometry) {
        return Err(NativeReplayError::InvalidSource(
            "FRM1 frame geometry exceeds the sensor bounds".to_owned(),
        ));
    }
    let expected_len = frame
        .pixel_count_usize()
        .map_err(|source| NativeReplayError::Geometry {
            context: "FRM1 payload length",
            source,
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
    fn event_payload_rejects_overflowing_timestamp_without_wrapping(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let payload = overflowing_event_payload(u64::MAX, 1);
        let geometry = SensorGeometry::new(8, 8)?;
        let error = match decode_event_payload(&payload, geometry, |_| {}) {
            Ok(_) => {
                return Err(std::io::Error::other("overflow must be rejected").into());
            }
            Err(error) => error,
        };
        match error {
            NativeReplayError::InvalidSource(message) => {
                assert!(message.contains("timestamp exceeds uint64 microseconds"));
            }
            other => {
                return Err(std::io::Error::other(format!(
                    "unexpected event payload error: {other}"
                ))
                .into());
            }
        }
        Ok(())
    }

    #[test]
    fn event_payload_rejects_overflow_at_first_record(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let payload = overflowing_event_payload(u64::MAX, 7);
        let geometry = SensorGeometry::new(8, 8)?;
        let error = match decode_event_payload(&payload, geometry, |_| {}) {
            Ok(_) => {
                return Err(std::io::Error::other("overflow must be rejected").into());
            }
            Err(error) => error,
        };
        match error {
            NativeReplayError::InvalidSource(message) => {
                assert!(message.contains("timestamp exceeds uint64 microseconds"));
            }
            other => {
                return Err(std::io::Error::other(format!(
                    "unexpected event payload error: {other}"
                ))
                .into());
            }
        }
        Ok(())
    }

    fn frame_payload(width: u16, height: u16, pixel_bytes: usize) -> Vec<u8> {
        let mut payload = Vec::with_capacity(16 + pixel_bytes);
        payload.extend_from_slice(b"FRM1");
        payload.extend_from_slice(&[0_u8; 8]);
        payload.extend_from_slice(&width.to_le_bytes());
        payload.extend_from_slice(&height.to_le_bytes());
        payload.resize(16 + pixel_bytes, 0);
        payload
    }

    #[test]
    fn frame_payload_uses_checked_geometry_for_zero_bounds_and_length(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let geometry = SensorGeometry::new(8, 8)?;
        let zero_width = frame_payload(0, 1, 0);
        assert!(matches!(
            validate_frame_payload(&zero_width, geometry),
            Err(NativeReplayError::Geometry {
                context: "FRM1 frame geometry",
                source: native_stream_types::SensorGeometryError::ZeroDimension {
                    width: 0,
                    height: 1,
                },
            })
        ));
        let zero_height = frame_payload(1, 0, 0);
        assert!(matches!(
            validate_frame_payload(&zero_height, geometry),
            Err(NativeReplayError::Geometry {
                context: "FRM1 frame geometry",
                source: native_stream_types::SensorGeometryError::ZeroDimension {
                    width: 1,
                    height: 0,
                },
            })
        ));
        let outside_sensor = frame_payload(9, 1, 27);
        assert!(matches!(
            validate_frame_payload(&outside_sensor, geometry),
            Err(NativeReplayError::InvalidSource(message))
                if message.contains("exceeds the sensor bounds")
        ));
        let short_payload = frame_payload(2, 2, 11);
        assert!(matches!(
            validate_frame_payload(&short_payload, geometry),
            Err(NativeReplayError::InvalidSource(message))
                if message.contains("payload length mismatch")
        ));
        validate_frame_payload(&frame_payload(2, 2, 12), geometry)?;
        Ok(())
    }
}
