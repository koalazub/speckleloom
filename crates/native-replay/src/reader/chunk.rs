use mcap::{read::ChunkReader, records::Record};
use native_stream_types::{NativeEvent, NativeTrigger};

use crate::{
    NativeReplayError, NativeReplayResult,
    catalog::{ReplayEntry, read_chunk_payload},
    payload::{
        decode_event_payload, decode_trigger_payload, validate_frame_payload, validate_rate_payload,
    },
};

use super::{ActiveChunk, NativeReplayReader, ReaderCursor};

pub(super) struct DecodedChunk {
    pub(super) events: Vec<NativeEvent>,
    pub(super) triggers: Vec<NativeTrigger>,
    pub(super) spans: Vec<ReplayEntry>,
    pub(super) uncompressed_size: u64,
}

impl NativeReplayReader {
    pub(super) fn activate(
        &mut self,
        decoded: DecodedChunk,
        event_offset: usize,
        trigger_offset: usize,
        chunk_ordinal: usize,
    ) -> NativeReplayResult<()> {
        if event_offset > decoded.events.len() || trigger_offset > decoded.triggers.len() {
            return Err(NativeReplayError::InvalidSource(
                "replay seek offsets are out of range".to_owned(),
            ));
        }
        self.counters.chunks_loaded = self.counters.chunks_loaded.saturating_add(1);
        self.counters.bytes_decompressed = self
            .counters
            .bytes_decompressed
            .saturating_add(decoded.uncompressed_size);
        self.cursor = ReaderCursor::Active(ActiveChunk {
            events: decoded.events,
            triggers: decoded.triggers,
            spans: decoded.spans,
            event_cursor: event_offset,
            trigger_cursor: trigger_offset,
            chunk_ordinal,
        });
        self.observe_retained_bytes();
        Ok(())
    }

    pub(super) fn decode_chunk(&self, ordinal: usize) -> NativeReplayResult<DecodedChunk> {
        let chunk = self.catalog.chunks.get(ordinal).ok_or_else(|| {
            NativeReplayError::InvalidSource(format!(
                "replay chunk ordinal {ordinal} is out of range"
            ))
        })?;
        self.source.verify_unchanged()?;
        let (header, data) = read_chunk_payload(self.source.bytes(), chunk, ordinal)?;
        let mut events = Vec::new();
        let mut triggers = Vec::new();
        let mut spans = Vec::new();
        let mut message_count = 0_u64;
        let mut event_count = 0_u64;
        let mut trigger_count = 0_u64;
        let mut log_start = None;
        let mut log_end = None;
        let mut last_event_us = None;
        let mut last_trigger_us = None;
        let mut reader = ChunkReader::new(header, data)?;
        for record in &mut reader {
            match record? {
                Record::Schema { .. } | Record::Channel(_) => {}
                Record::Message { header, data } => {
                    message_count += 1;
                    log_start = Some(
                        log_start.map_or(header.log_time, |value: u64| value.min(header.log_time)),
                    );
                    log_end = Some(
                        log_end.map_or(header.log_time, |value: u64| value.max(header.log_time)),
                    );
                    if header.channel_id == self.catalog.event_channel_id {
                        let event_offset = events.len();
                        let trigger_offset = triggers.len();
                        let previous = last_event_us;
                        if let Some(summary) =
                            decode_event_payload(&data, self.catalog.geometry, |event| {
                                events.push(event);
                            })?
                        {
                            if previous.is_some_and(|value| summary.first_us < value) {
                                return Err(NativeReplayError::InvalidSource(format!(
                                    "replay chunk {ordinal} event sensor timestamps regress"
                                )));
                            }
                            last_event_us = Some(summary.last_us);
                            event_count += summary.count;
                            spans.push(ReplayEntry {
                                sensor_start_us: summary.first_us,
                                sensor_end_us: summary.last_us,
                                chunk_ordinal: ordinal,
                                message_offset: None,
                                event_offset: u32::try_from(event_offset).map_err(|source| {
                                    NativeReplayError::IntegerConversion {
                                        context: "chunk event offset",
                                        source,
                                    }
                                })?,
                                trigger_offset: u32::try_from(trigger_offset).map_err(
                                    |source| NativeReplayError::IntegerConversion {
                                        context: "chunk trigger offset",
                                        source,
                                    },
                                )?,
                                channel_id: header.channel_id,
                            });
                        }
                    } else if header.channel_id == self.catalog.trigger_channel_id {
                        let event_offset = events.len();
                        let trigger_offset = triggers.len();
                        let previous = last_trigger_us;
                        if let Some(summary) = decode_trigger_payload(&data, |trigger| {
                            triggers.push(trigger);
                        })? {
                            if previous.is_some_and(|value| summary.first_us < value) {
                                return Err(NativeReplayError::InvalidSource(format!(
                                    "replay chunk {ordinal} trigger sensor timestamps regress"
                                )));
                            }
                            last_trigger_us = Some(summary.last_us);
                            trigger_count += summary.count;
                            spans.push(ReplayEntry {
                                sensor_start_us: summary.first_us,
                                sensor_end_us: summary.last_us,
                                chunk_ordinal: ordinal,
                                message_offset: None,
                                event_offset: u32::try_from(event_offset).map_err(|source| {
                                    NativeReplayError::IntegerConversion {
                                        context: "chunk event offset",
                                        source,
                                    }
                                })?,
                                trigger_offset: u32::try_from(trigger_offset).map_err(
                                    |source| NativeReplayError::IntegerConversion {
                                        context: "chunk trigger offset",
                                        source,
                                    },
                                )?,
                                channel_id: header.channel_id,
                            });
                        }
                    } else {
                        let channel = self.catalog_channel(header.channel_id).ok_or_else(|| {
                            NativeReplayError::InvalidSource(format!(
                                "replay chunk {ordinal} references unknown channel {}",
                                header.channel_id
                            ))
                        })?;
                        match channel {
                            crate::RATE_TOPIC => validate_rate_payload(&data)?,
                            crate::FRAME_TOPIC => {
                                validate_frame_payload(&data, self.catalog.geometry)?
                            }
                            crate::PIEZO_TOPIC => {
                                native_stream_types::decode_piezo_batch(&data).map_err(
                                    |source| NativeReplayError::PiezoPayload {
                                        location: "replay chunk",
                                        chunk_ordinal: Some(ordinal),
                                        source,
                                    },
                                )?;
                            }
                            crate::LVDT_TOPIC => {
                                native_stream_types::decode_lvdt_batch(&data).map_err(
                                    |source| NativeReplayError::LvdtPayload {
                                        location: "replay chunk",
                                        chunk_ordinal: Some(ordinal),
                                        source,
                                    },
                                )?;
                            }
                            crate::CLOCK_ANCHOR_TOPIC => {
                                native_stream_types::clock::ClockAnchor::decode(&data).map_err(
                                    |source| NativeReplayError::ClockAnchorPayload {
                                        location: "replay chunk",
                                        chunk_ordinal: Some(ordinal),
                                        source,
                                    },
                                )?;
                            }
                            other => {
                                return Err(NativeReplayError::InvalidSource(format!(
                                    "replay chunk {ordinal} has unsupported channel {other}"
                                )));
                            }
                        }
                    }
                }
                _ => {
                    return Err(NativeReplayError::UnsupportedLayout(format!(
                        "replay chunk {ordinal} contains an unsupported record"
                    )));
                }
            }
        }
        let counts = crate::catalog::ChunkCounts {
            message_count,
            event_count,
            trigger_count,
        };
        if let Some(expected) = chunk.counts
            && expected != counts
        {
            return Err(NativeReplayError::InvalidSource(format!(
                "replay chunk {ordinal} decoded {counts:?} but the index declares {expected:?}"
            )));
        }
        let observed_bounds = if message_count == 0 {
            (0, 0)
        } else {
            (
                log_start.ok_or_else(|| {
                    NativeReplayError::InvalidSource(format!(
                        "replay chunk {ordinal} has messages without a log start"
                    ))
                })?,
                log_end.ok_or_else(|| {
                    NativeReplayError::InvalidSource(format!(
                        "replay chunk {ordinal} has messages without a log end"
                    ))
                })?,
            )
        };
        if observed_bounds != (chunk.message_start_time, chunk.message_end_time) {
            return Err(NativeReplayError::InvalidSource(format!(
                "replay chunk {ordinal} log bounds {observed_bounds:?} disagree with its header {:?}",
                (chunk.message_start_time, chunk.message_end_time)
            )));
        }
        Ok(DecodedChunk {
            events,
            triggers,
            spans,
            uncompressed_size: chunk.uncompressed_size,
        })
    }

    fn catalog_channel(&self, channel_id: u16) -> Option<&'static str> {
        if channel_id == self.catalog.event_channel_id {
            Some(crate::EVENT_TOPIC)
        } else if channel_id == self.catalog.trigger_channel_id {
            Some(crate::TRIGGER_TOPIC)
        } else if self.catalog.rate_channel_id == Some(channel_id) {
            Some(crate::RATE_TOPIC)
        } else if self.catalog.frame_channel_id == Some(channel_id) {
            Some(crate::FRAME_TOPIC)
        } else if self.catalog.piezo_channel_id == Some(channel_id) {
            Some(crate::PIEZO_TOPIC)
        } else if self.catalog.lvdt_channel_id == Some(channel_id) {
            Some(crate::LVDT_TOPIC)
        } else if self.catalog.clock_anchor_channel_id == Some(channel_id) {
            Some(crate::CLOCK_ANCHOR_TOPIC)
        } else {
            None
        }
    }
}
