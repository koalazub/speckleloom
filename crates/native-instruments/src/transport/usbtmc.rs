use crate::scpi::error::InstrumentError;
use crate::scpi::link::InstrumentLink;

use super::{
    MAX_RESPONSE_BYTES, USBTMC_EOM, USBTMC_HEADER_BYTES, USBTMC_IN_REQUEST_BYTES, USBTMC_MSG_IN,
    USBTMC_MSG_IN_REQUEST, USBTMC_MSG_OUT,
};

pub(crate) trait BulkTransport: Send {
    fn write_bulk(&mut self, endpoint: u8, data: &[u8]) -> Result<usize, InstrumentError>;

    fn read_bulk(&mut self, endpoint: u8, buffer: &mut [u8]) -> Result<usize, InstrumentError>;
}

pub(crate) fn build_bulk_out_packet(
    message_id: u8,
    b_tag: u8,
    transfer_size: u32,
    attributes: u8,
    terminator: u8,
    payload: &[u8],
) -> Vec<u8> {
    let mut packet = Vec::with_capacity(USBTMC_HEADER_BYTES + payload.len() + 3);
    packet.push(message_id);
    packet.push(b_tag);
    packet.push(!b_tag);
    packet.push(0);
    packet.extend_from_slice(&transfer_size.to_le_bytes());
    packet.push(attributes);
    packet.push(terminator);
    packet.push(0);
    packet.push(0);
    packet.extend_from_slice(payload);
    while packet.len() % 4 != 0 {
        packet.push(0);
    }
    packet
}

fn scpi_command_payload(command: &str) -> Vec<u8> {
    let mut payload = command.as_bytes().to_vec();
    if !matches!(payload.last(), Some(b'\n' | b'\r')) {
        payload.push(b'\n');
    }
    payload
}

fn bulk_out_failure_context(message_id: u8, endpoint: u8) -> String {
    format!("USBTMC bulk-out transfer failed (message id {message_id}, endpoint {endpoint:#04x})")
}

struct DevDepMsgInHeader {
    transfer_size: usize,
    eom: bool,
}

fn parse_dev_dep_msg_in_header(chunk: &[u8]) -> Result<DevDepMsgInHeader, InstrumentError> {
    if chunk.len() < USBTMC_HEADER_BYTES {
        return Err(InstrumentError::HeaderTooShort { got: chunk.len() });
    }
    let message_id = *chunk
        .first()
        .ok_or(InstrumentError::HeaderTooShort { got: chunk.len() })?;
    if message_id != USBTMC_MSG_IN {
        return Err(InstrumentError::MessageIdMismatch {
            got: message_id,
            expected: USBTMC_MSG_IN,
        });
    }
    let transfer_bytes: [u8; 4] = match chunk.get(4..8) {
        Some(range) => match range.try_into() {
            Ok(bytes) => bytes,
            Err(_) => return Err(InstrumentError::HeaderTooShort { got: chunk.len() }),
        },
        None => return Err(InstrumentError::HeaderTooShort { got: chunk.len() }),
    };
    let transfer_size = u32::from_le_bytes(transfer_bytes) as usize;
    if transfer_size > MAX_RESPONSE_BYTES {
        return Err(InstrumentError::ResponseTooLarge {
            declared: transfer_size,
            max: MAX_RESPONSE_BYTES,
        });
    }
    Ok(DevDepMsgInHeader {
        transfer_size,
        eom: chunk
            .get(8)
            .is_some_and(|attribute| attribute & USBTMC_EOM != 0),
    })
}

pub struct UsbtmcLink {
    transport: Box<dyn BulkTransport>,
    bulk_in: u8,
    bulk_out: u8,
    b_tag: u8,
}

impl UsbtmcLink {
    pub(crate) fn from_parts(transport: Box<dyn BulkTransport>, bulk_in: u8, bulk_out: u8) -> Self {
        Self {
            transport,
            bulk_in,
            bulk_out,
            b_tag: 0,
        }
    }

    fn next_tag(&mut self) -> u8 {
        self.b_tag = (self.b_tag % 255) + 1;
        self.b_tag
    }

    fn send_bulk_out(
        &mut self,
        message_id: u8,
        transfer_size: u32,
        attributes: u8,
        terminator: u8,
        payload: &[u8],
    ) -> Result<u8, InstrumentError> {
        let b_tag = self.next_tag();
        let packet = build_bulk_out_packet(
            message_id,
            b_tag,
            transfer_size,
            attributes,
            terminator,
            payload,
        );
        let mut offset = 0;
        while offset < packet.len() {
            let remaining = packet
                .get(offset..)
                .ok_or(InstrumentError::InvalidBufferRange {
                    context: "USBTMC bulk-out packet",
                    range_start: offset,
                    range_end: packet.len(),
                    len: packet.len(),
                })?;
            let written = self
                .transport
                .write_bulk(self.bulk_out, remaining)
                .map_err(|error| match error {
                    InstrumentError::BulkOut { source, .. } => InstrumentError::BulkOut {
                        context: bulk_out_failure_context(message_id, self.bulk_out),
                        source,
                    },
                    InstrumentError::UsbBulkOut { source, .. } => InstrumentError::UsbBulkOut {
                        context: bulk_out_failure_context(message_id, self.bulk_out),
                        source,
                    },
                    other => other,
                })?;
            if written == 0 {
                return Err(InstrumentError::ZeroProgressOut);
            }
            offset += written;
        }
        Ok(b_tag)
    }

    fn read_response(&mut self) -> Result<String, InstrumentError> {
        let mut response: Vec<u8> = Vec::new();
        let mut buffer = vec![0u8; USBTMC_HEADER_BYTES + USBTMC_IN_REQUEST_BYTES];
        loop {
            if response.len() >= MAX_RESPONSE_BYTES {
                return Err(InstrumentError::AccumulatedResponseTooLarge {
                    declared: response.len(),
                    max: MAX_RESPONSE_BYTES,
                });
            }
            let request_bytes = USBTMC_IN_REQUEST_BYTES.min(MAX_RESPONSE_BYTES - response.len());
            self.send_bulk_out(USBTMC_MSG_IN_REQUEST, request_bytes as u32, 0, 0, &[])?;
            let count = self.transport.read_bulk(self.bulk_in, &mut buffer)?;
            if count == 0 {
                return Err(InstrumentError::ZeroProgressIn);
            }
            let header_bytes = buffer
                .get(..count)
                .ok_or(InstrumentError::InvalidBufferRange {
                    context: "USBTMC response header",
                    range_start: 0,
                    range_end: count,
                    len: buffer.len(),
                })?;
            let header = parse_dev_dep_msg_in_header(header_bytes)?;
            if header.transfer_size > request_bytes {
                return Err(InstrumentError::SegmentExceedsRequest {
                    declared: header.transfer_size,
                    requested: request_bytes,
                });
            }
            let mut segment_len = 0usize;
            let available = count
                .checked_sub(USBTMC_HEADER_BYTES)
                .ok_or(InstrumentError::HeaderTooShort { got: count })?;
            let take = available.min(header.transfer_size);
            let header_end = USBTMC_HEADER_BYTES.saturating_add(take);
            let body = buffer.get(USBTMC_HEADER_BYTES..header_end).ok_or(
                InstrumentError::InvalidBufferRange {
                    context: "USBTMC response body",
                    range_start: USBTMC_HEADER_BYTES,
                    range_end: header_end,
                    len: buffer.len(),
                },
            )?;
            response.extend_from_slice(body);
            segment_len += take;
            while segment_len < header.transfer_size {
                let count = self.transport.read_bulk(self.bulk_in, &mut buffer)?;
                if count == 0 {
                    return Err(InstrumentError::ZeroProgressInSegment);
                }
                let remaining = header.transfer_size - segment_len;
                let take = count.min(remaining);
                let segment = buffer
                    .get(..take)
                    .ok_or(InstrumentError::InvalidBufferRange {
                        context: "USBTMC response segment",
                        range_start: 0,
                        range_end: take,
                        len: buffer.len(),
                    })?;
                response.extend_from_slice(segment);
                segment_len += take;
            }
            if header.eom {
                break;
            }
            if header.transfer_size == 0 {
                return Err(InstrumentError::ZeroProgressNoEom);
            }
        }
        let text = String::from_utf8_lossy(&response).trim().to_string();
        Ok(text)
    }
}

impl InstrumentLink for UsbtmcLink {
    fn query(&mut self, command: &str) -> Result<String, InstrumentError> {
        if command.is_empty() {
            return Err(InstrumentError::EmptyCommand);
        }
        let payload = scpi_command_payload(command);
        self.send_bulk_out(
            USBTMC_MSG_OUT,
            payload.len() as u32,
            USBTMC_EOM,
            0,
            &payload,
        )?;
        self.read_response()
    }

    fn write(&mut self, command: &str) -> Result<(), InstrumentError> {
        if command.is_empty() {
            return Err(InstrumentError::EmptyCommand);
        }
        let payload = scpi_command_payload(command);
        self.send_bulk_out(
            USBTMC_MSG_OUT,
            payload.len() as u32,
            USBTMC_EOM,
            0,
            &payload,
        )?;
        Ok(())
    }
}
