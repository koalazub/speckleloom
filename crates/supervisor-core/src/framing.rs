use std::fmt;

use capture_protocol_core::{CommonMessage, ProtocolError};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FramingFault {
    ChunkTooLarge { bytes: usize, limit: usize },
    BufferLimit { bytes: usize, limit: usize },
    Trail { remaining: usize },
    Protocol(ProtocolError),
}

impl fmt::Display for FramingFault {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ChunkTooLarge { bytes, limit } => {
                write!(
                    formatter,
                    "framing chunk of {bytes} bytes exceeds limit {limit}"
                )
            }
            Self::BufferLimit { bytes, limit } => {
                write!(
                    formatter,
                    "framing buffer of {bytes} bytes exceeds limit {limit}"
                )
            }
            Self::Trail { remaining } => {
                write!(
                    formatter,
                    "framing stream ended with {remaining} pending bytes"
                )
            }
            Self::Protocol(error) => write!(formatter, "framing protocol error: {error}"),
        }
    }
}

impl std::error::Error for FramingFault {}

#[derive(Clone, Debug)]
pub struct FrameDecoder {
    buffer: Vec<u8>,
    last_sequence: u64,
    max_packet_bytes: usize,
    max_chunk_bytes: usize,
    decoded: u64,
}

impl FrameDecoder {
    pub fn new(max_packet_bytes: usize, max_chunk_bytes: usize) -> Self {
        Self {
            buffer: Vec::new(),
            last_sequence: 0,
            max_packet_bytes,
            max_chunk_bytes,
            decoded: 0,
        }
    }

    pub fn last_sequence(&self) -> u64 {
        self.last_sequence
    }

    pub fn decoded_frames(&self) -> u64 {
        self.decoded
    }

    pub fn pending_bytes(&self) -> usize {
        self.buffer.len()
    }

    fn prefix(&self) -> Option<[u8; 4]> {
        let bytes = self.buffer.get(..4)?;
        let mut prefix = [0u8; 4];
        prefix.copy_from_slice(bytes);
        Some(prefix)
    }

    fn total_length(&self) -> Result<Option<usize>, FramingFault> {
        let Some(prefix) = self.prefix() else {
            return Ok(None);
        };
        let declared = capture_protocol_core::declared_packet_length(prefix)
            .map_err(FramingFault::Protocol)?;
        let total = declared
            .checked_add(capture_protocol_core::ENVELOPE_PREFIX_BYTES)
            .ok_or(FramingFault::BufferLimit {
                bytes: usize::MAX,
                limit: self.max_packet_bytes,
            })?;
        if total > self.max_packet_bytes {
            return Err(FramingFault::BufferLimit {
                bytes: total,
                limit: self.max_packet_bytes,
            });
        }
        Ok(Some(total))
    }

    pub fn feed(
        &mut self,
        chunk: &[u8],
        output: &mut Vec<CommonMessage>,
    ) -> Result<(), FramingFault> {
        self.feed_with(chunk, output, |packet, last_sequence| {
            capture_protocol_core::decode_size_prefixed(packet, last_sequence)
        })
    }

    pub fn feed_with<T>(
        &mut self,
        chunk: &[u8],
        output: &mut Vec<T>,
        mut decode: impl FnMut(&[u8], &mut u64) -> Result<T, ProtocolError>,
    ) -> Result<(), FramingFault> {
        if chunk.len() > self.max_chunk_bytes {
            return Err(FramingFault::ChunkTooLarge {
                bytes: chunk.len(),
                limit: self.max_chunk_bytes,
            });
        }
        let mut remaining = chunk;
        while !remaining.is_empty() {
            let needed = match self.total_length()? {
                Some(total) => total.saturating_sub(self.buffer.len()),
                None => capture_protocol_core::ENVELOPE_PREFIX_BYTES - self.buffer.len(),
            };
            let take = needed.min(remaining.len());
            let Some((head, tail)) = remaining.split_at_checked(take) else {
                return Err(FramingFault::BufferLimit {
                    bytes: take,
                    limit: remaining.len(),
                });
            };
            self.buffer.extend_from_slice(head);
            remaining = tail;
            if let Some(total) = self.total_length()?
                && self.buffer.len() == total
            {
                let packet = std::mem::take(&mut self.buffer);
                let message =
                    decode(&packet, &mut self.last_sequence).map_err(FramingFault::Protocol)?;
                self.decoded = self.decoded.saturating_add(1);
                output.push(message);
            }
            if self.buffer.len() > self.max_packet_bytes {
                return Err(FramingFault::BufferLimit {
                    bytes: self.buffer.len(),
                    limit: self.max_packet_bytes,
                });
            }
        }
        Ok(())
    }

    pub fn finish(&mut self) -> Result<(), FramingFault> {
        if self.buffer.is_empty() {
            Ok(())
        } else {
            Err(FramingFault::Trail {
                remaining: self.buffer.len(),
            })
        }
    }
}
