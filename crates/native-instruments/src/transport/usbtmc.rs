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

struct DevDepMsgInHeader {
    transfer_size: usize,
    eom: bool,
}

fn parse_dev_dep_msg_in_header(chunk: &[u8]) -> Result<DevDepMsgInHeader, InstrumentError> {
    if chunk.len() < USBTMC_HEADER_BYTES {
        return Err(InstrumentError::HeaderTooShort { got: chunk.len() });
    }
    if chunk[0] != USBTMC_MSG_IN {
        return Err(InstrumentError::MessageIdMismatch {
            got: chunk[0],
            expected: USBTMC_MSG_IN,
        });
    }
    let transfer_size = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]) as usize;
    if transfer_size > MAX_RESPONSE_BYTES {
        return Err(InstrumentError::ResponseTooLarge {
            declared: transfer_size,
            max: MAX_RESPONSE_BYTES,
        });
    }
    Ok(DevDepMsgInHeader {
        transfer_size,
        eom: chunk[8] & USBTMC_EOM != 0,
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
            let written = self
                .transport
                .write_bulk(self.bulk_out, &packet[offset..])
                .map_err(|error| match error {
                    InstrumentError::BulkOut { source, .. } => InstrumentError::BulkOut {
                        context: format!(
                            "USBTMC bulk-out transfer failed (message id {message_id}, endpoint {:#04x})",
                            self.bulk_out
                        ),
                        source,
                    },
                    InstrumentError::UsbBulkOut { source, .. } => InstrumentError::UsbBulkOut {
                        context: format!(
                            "USBTMC bulk-out transfer failed (message id {message_id}, endpoint {:#04x})",
                            self.bulk_out
                        ),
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
            let header = parse_dev_dep_msg_in_header(&buffer[..count])?;
            if header.transfer_size > request_bytes {
                return Err(InstrumentError::SegmentExceedsRequest {
                    declared: header.transfer_size,
                    requested: request_bytes,
                });
            }
            let mut segment_len = 0usize;
            let available = count - USBTMC_HEADER_BYTES;
            let take = available.min(header.transfer_size);
            response.extend_from_slice(&buffer[USBTMC_HEADER_BYTES..USBTMC_HEADER_BYTES + take]);
            segment_len += take;
            while segment_len < header.transfer_size {
                let count = self.transport.read_bulk(self.bulk_in, &mut buffer)?;
                if count == 0 {
                    return Err(InstrumentError::ZeroProgressInSegment);
                }
                let remaining = header.transfer_size - segment_len;
                let take = count.min(remaining);
                response.extend_from_slice(&buffer[..take]);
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
