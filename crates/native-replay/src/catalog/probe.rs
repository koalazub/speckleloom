use mcap::{read::ChunkReader, records::Record};

use crate::{
    CLOCK_ANCHOR_TOPIC, FRAME_TOPIC, LVDT_TOPIC, NativeReplayError, NativeReplayResult,
    PIEZO_TOPIC, RATE_TOPIC, SensorGeometry,
    payload::{
        decode_event_payload, decode_trigger_payload, validate_frame_payload, validate_rate_payload,
    },
};

use super::{ReplayChunk, Signatures, read_chunk_payload};

#[derive(Clone, Copy, Debug)]
struct ChunkSensor {
    first_us: u64,
    last_us: u64,
    first_log_time: u64,
    last_log_time: u64,
}

pub(super) struct BoundsProbe {
    pub(super) start_us: u64,
    pub(super) end_us: u64,
    pub(super) first_log_time: u64,
    pub(super) last_log_time: u64,
    pub(super) chunks_decoded: usize,
    pub(super) bytes_decompressed: u64,
}

pub(super) fn probe_sensor_bounds(
    bytes: &[u8],
    chunks: &[ReplayChunk],
    geometry: SensorGeometry,
    event_channel_id: u16,
    trigger_channel_id: u16,
    signatures: &Signatures,
) -> NativeReplayResult<BoundsProbe> {
    let mut first = None;
    let mut chunks_decoded = 0_usize;
    let mut bytes_decompressed = 0_u64;
    for (ordinal, chunk) in chunks.iter().enumerate() {
        let probed = probe_chunk(
            bytes,
            chunk,
            ordinal,
            geometry,
            event_channel_id,
            trigger_channel_id,
            signatures,
        )?;
        chunks_decoded += 1;
        bytes_decompressed = bytes_decompressed.saturating_add(chunk.uncompressed_size);
        if let Some(sensor) = probed {
            first = Some((ordinal, sensor));
            break;
        }
    }
    let (first_ordinal, first_sensor) = first.ok_or_else(|| {
        NativeReplayError::InvalidSource(
            "MCAP contains no event or trigger sensor messages".to_owned(),
        )
    })?;
    let last = if first_ordinal + 1 == chunks.len() {
        first_sensor
    } else {
        let mut last = None;
        for ordinal in (first_ordinal + 1..chunks.len()).rev() {
            let Some(chunk) = chunks.get(ordinal) else {
                return Err(NativeReplayError::InvalidSource(
                    "replay chunk ordinal is out of range".to_owned(),
                ));
            };
            let probed = probe_chunk(
                bytes,
                chunk,
                ordinal,
                geometry,
                event_channel_id,
                trigger_channel_id,
                signatures,
            )?;
            chunks_decoded += 1;
            bytes_decompressed = bytes_decompressed.saturating_add(chunk.uncompressed_size);
            if let Some(sensor) = probed {
                last = Some(sensor);
                break;
            }
        }
        last.ok_or_else(|| {
            NativeReplayError::InvalidSource(
                "MCAP contains no event or trigger sensor messages".to_owned(),
            )
        })?
    };
    Ok(BoundsProbe {
        start_us: first_sensor.first_us.min(last.first_us),
        end_us: first_sensor.last_us.max(last.last_us),
        first_log_time: first_sensor.first_log_time,
        last_log_time: last.last_log_time,
        chunks_decoded,
        bytes_decompressed,
    })
}

fn probe_chunk(
    bytes: &[u8],
    chunk: &ReplayChunk,
    ordinal: usize,
    geometry: SensorGeometry,
    event_channel_id: u16,
    trigger_channel_id: u16,
    signatures: &Signatures,
) -> NativeReplayResult<Option<ChunkSensor>> {
    let (header, data) = read_chunk_payload(bytes, chunk, ordinal)?;
    let mut first: Option<(u64, u64)> = None;
    let mut last: Option<(u64, u64)> = None;
    let mut log_start = None;
    let mut log_end = None;
    let mut message_count = 0_u64;
    let mut reader = ChunkReader::new(header, data)?;
    for record in &mut reader {
        match record? {
            Record::Schema { .. } | Record::Channel(_) => {}
            Record::Message { header, data } => {
                message_count += 1;
                log_start = Some(
                    log_start.map_or(header.log_time, |value: u64| value.min(header.log_time)),
                );
                log_end =
                    Some(log_end.map_or(header.log_time, |value: u64| value.max(header.log_time)));
                if header.channel_id == event_channel_id {
                    if let Some(summary) = decode_event_payload(&data, geometry, |_| {})? {
                        let entry = (summary.first_us, header.log_time);
                        first =
                            Some(first.map_or(entry, |value| {
                                if entry.0 < value.0 { entry } else { value }
                            }));
                        let entry = (summary.last_us, header.log_time);
                        last =
                            Some(last.map_or(
                                entry,
                                |value| {
                                    if entry.0 > value.0 { entry } else { value }
                                },
                            ));
                    }
                } else if header.channel_id == trigger_channel_id {
                    if let Some(summary) = decode_trigger_payload(&data, |_| {})? {
                        let entry = (summary.first_us, header.log_time);
                        first =
                            Some(first.map_or(entry, |value| {
                                if entry.0 < value.0 { entry } else { value }
                            }));
                        let entry = (summary.last_us, header.log_time);
                        last =
                            Some(last.map_or(
                                entry,
                                |value| {
                                    if entry.0 > value.0 { entry } else { value }
                                },
                            ));
                    }
                } else {
                    let channel = signatures.channels.get(&header.channel_id).ok_or_else(|| {
                        NativeReplayError::InvalidSource(format!(
                            "chunk {ordinal} references unknown channel {}",
                            header.channel_id
                        ))
                    })?;
                    match channel.topic.as_str() {
                        RATE_TOPIC => validate_rate_payload(&data)?,
                        FRAME_TOPIC => validate_frame_payload(&data, geometry)?,
                        PIEZO_TOPIC => {
                            native_stream_types::decode_piezo_batch(&data).map_err(|source| {
                                NativeReplayError::PiezoPayload {
                                    location: "chunk",
                                    chunk_ordinal: Some(ordinal),
                                    source,
                                }
                            })?;
                        }
                        LVDT_TOPIC => {
                            native_stream_types::decode_lvdt_batch(&data).map_err(|source| {
                                NativeReplayError::LvdtPayload {
                                    location: "chunk",
                                    chunk_ordinal: Some(ordinal),
                                    source,
                                }
                            })?;
                        }
                        CLOCK_ANCHOR_TOPIC => {
                            native_stream_types::clock::ClockAnchor::decode(&data).map_err(
                                |source| NativeReplayError::ClockAnchorPayload {
                                    location: "chunk",
                                    chunk_ordinal: Some(ordinal),
                                    source,
                                },
                            )?;
                        }
                        other => {
                            return Err(NativeReplayError::InvalidSource(format!(
                                "chunk {ordinal} has unsupported channel {other}"
                            )));
                        }
                    }
                }
            }
            _ => {
                return Err(NativeReplayError::UnsupportedLayout(format!(
                    "MCAP chunk {ordinal} contains an unsupported record"
                )));
            }
        }
    }
    let observed_bounds = if message_count == 0 {
        (0, 0)
    } else {
        (
            log_start.ok_or_else(|| {
                NativeReplayError::InvalidSource(format!(
                    "chunk {ordinal} has messages without a log start"
                ))
            })?,
            log_end.ok_or_else(|| {
                NativeReplayError::InvalidSource(format!(
                    "chunk {ordinal} has messages without a log end"
                ))
            })?,
        )
    };
    if observed_bounds != (chunk.message_start_time, chunk.message_end_time) {
        return Err(NativeReplayError::InvalidSource(format!(
            "chunk {ordinal} log bounds {observed_bounds:?} disagree with its header {:?}",
            (chunk.message_start_time, chunk.message_end_time)
        )));
    }
    match (first, last) {
        (Some(first), Some(last)) => Ok(Some(ChunkSensor {
            first_us: first.0,
            last_us: last.0,
            first_log_time: first.1,
            last_log_time: last.1,
        })),
        (None, None) => Ok(None),
        _ => Err(NativeReplayError::InvalidSource(format!(
            "chunk {ordinal} has an incomplete sensor range"
        ))),
    }
}
