use std::io::{self, Read};

use flatbuffers::{FlatBufferBuilder, VerifierOptions, WIPOffset};

use crate::wire;

pub const MAX_ENVELOPE_BYTES: usize = 4 * 1024 * 1024;
pub const PROTOCOL_VERSION: u16 = 1;
pub const ENVELOPE_IDENTIFIER: &str = "PCAP";
pub const MAX_ENVELOPE_PACKET_BYTES: usize = MAX_ENVELOPE_BYTES + std::mem::size_of::<u32>();

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProtocolError {
    TruncatedPrefix,
    InvalidLength,
    TooLarge,
    LengthMismatch,
    InvalidFlatbuffer(String),
    UnsupportedVersion(u16),
    UnsupportedPayload(wire::Payload),
    UnknownUnion,
    InvalidFrameDimensions,
    InvalidFramePixels,
    InvalidSequence {
        previous: u64,
        received: u64,
    },
    Configuration(String),
    InvalidDisplayAdjustment,
    InvalidHotPixelCommand,
    InvalidHotPixelReport,
    InvalidPiezoBatch,
    Extension {
        payload_type: wire::Payload,
        message: String,
    },
}

impl std::fmt::Display for ProtocolError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl std::error::Error for ProtocolError {}

pub fn decode_envelope(bytes: &[u8]) -> Result<wire::Envelope<'_>, ProtocolError> {
    if bytes.len() < 12 {
        return Err(ProtocolError::InvalidLength);
    }
    if bytes.len() > MAX_ENVELOPE_PACKET_BYTES {
        return Err(ProtocolError::TooLarge);
    }
    let declared = u32::from_le_bytes(
        bytes
            .get(..std::mem::size_of::<u32>())
            .and_then(|prefix| <[u8; std::mem::size_of::<u32>()]>::try_from(prefix).ok())
            .ok_or(ProtocolError::InvalidLength)?,
    ) as usize;
    if declared != bytes.len() - std::mem::size_of::<u32>() {
        return Err(ProtocolError::LengthMismatch);
    }
    if !flatbuffers::buffer_has_identifier(bytes, ENVELOPE_IDENTIFIER, true) {
        return Err(ProtocolError::InvalidFlatbuffer(
            "file identifier is not PCAP".into(),
        ));
    }
    let envelope =
        wire::size_prefixed_root_as_envelope_with_opts(&VerifierOptions::default(), bytes)
            .map_err(|error| ProtocolError::InvalidFlatbuffer(error.to_string()))?;
    if envelope.version() != PROTOCOL_VERSION {
        return Err(ProtocolError::UnsupportedVersion(envelope.version()));
    }
    Ok(envelope)
}

pub fn read_packet<R: Read>(reader: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut prefix = [0_u8; std::mem::size_of::<u32>()];
    let mut got = 0;
    while got < prefix.len() {
        match reader.read(&mut prefix[got..])? {
            0 if got == 0 => return Ok(None),
            0 => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated packet prefix",
                ));
            }
            count => got += count,
        }
    }
    let length = u32::from_le_bytes(prefix) as usize;
    if !(8..=MAX_ENVELOPE_BYTES).contains(&length) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "packet length is outside protocol bounds",
        ));
    }
    let mut bytes = vec![0_u8; length + prefix.len()];
    bytes[..prefix.len()].copy_from_slice(&prefix);
    reader.read_exact(&mut bytes[prefix.len()..])?;
    Ok(Some(bytes))
}

pub fn read_message<R: Read>(
    reader: &mut R,
    last_sequence: &mut u64,
) -> io::Result<Option<Result<crate::CommonMessage, ProtocolError>>> {
    read_message_ext(reader, last_sequence, unsupported_extension)
}

pub fn read_message_ext<M, R: Read>(
    reader: &mut R,
    last_sequence: &mut u64,
    extension: impl FnOnce(wire::Payload, &wire::Envelope<'_>) -> Result<M, ProtocolError>,
) -> io::Result<Option<Result<M, ProtocolError>>>
where
    M: From<crate::CommonMessage>,
{
    let mut prefix = [0_u8; std::mem::size_of::<u32>()];
    let mut got = 0;
    while got < prefix.len() {
        match reader.read(&mut prefix[got..])? {
            0 if got == 0 => return Ok(None),
            0 => return Ok(Some(Err(ProtocolError::TruncatedPrefix))),
            count => got += count,
        }
    }
    let length = u32::from_le_bytes(prefix) as usize;
    if length < 8 {
        return Ok(Some(Err(ProtocolError::InvalidLength)));
    }
    if length > MAX_ENVELOPE_BYTES {
        return Ok(Some(Err(ProtocolError::TooLarge)));
    }
    let mut bytes = vec![0; length + prefix.len()];
    bytes[..prefix.len()].copy_from_slice(&prefix);
    if reader.read_exact(&mut bytes[prefix.len()..]).is_err() {
        return Ok(Some(Err(ProtocolError::LengthMismatch)));
    }
    Ok(Some(decode_size_prefixed_ext(
        &bytes,
        last_sequence,
        extension,
    )))
}

pub fn decode_size_prefixed(
    bytes: &[u8],
    last_sequence: &mut u64,
) -> Result<crate::CommonMessage, ProtocolError> {
    decode_size_prefixed_ext(bytes, last_sequence, unsupported_extension)
}

pub fn decode_size_prefixed_ext<M>(
    bytes: &[u8],
    last_sequence: &mut u64,
    extension: impl FnOnce(wire::Payload, &wire::Envelope<'_>) -> Result<M, ProtocolError>,
) -> Result<M, ProtocolError>
where
    M: From<crate::CommonMessage>,
{
    let envelope = decode_envelope(bytes)?;
    decode_message_ext(&envelope, bytes, last_sequence, extension)
}

pub fn decode_message_ext<M>(
    envelope: &wire::Envelope<'_>,
    bytes: &[u8],
    last_sequence: &mut u64,
    extension: impl FnOnce(wire::Payload, &wire::Envelope<'_>) -> Result<M, ProtocolError>,
) -> Result<M, ProtocolError>
where
    M: From<crate::CommonMessage>,
{
    let payload_type = envelope.payload_type();
    let message = match payload_type {
        wire::Payload::DeviceList => crate::CommonMessage::Devices(crate::decode_device_list(
            envelope
                .payload_as_device_list()
                .ok_or(ProtocolError::UnknownUnion)?,
        )),
        wire::Payload::SessionReady => {
            let ready = envelope
                .payload_as_session_ready()
                .ok_or(ProtocolError::UnknownUnion)?;
            crate::CommonMessage::Ready {
                source: crate::source_from_wire(ready.source())?,
                device: ready.device().map(crate::decode_device_descriptor),
                sensor_clock_us: ready.sensor_clock_us(),
            }
        }
        wire::Payload::Diagnostics => {
            let diagnostics = envelope
                .payload_as_diagnostics()
                .ok_or(ProtocolError::UnknownUnion)?;
            crate::CommonMessage::Diagnostics(Box::new(crate::decode_diagnostics(diagnostics)?))
        }
        wire::Payload::Frame => {
            let frame = envelope
                .payload_as_frame()
                .ok_or(ProtocolError::UnknownUnion)?;
            crate::CommonMessage::Frame(crate::decode_frame(frame, last_sequence)?)
        }
        wire::Payload::SessionError => {
            let error = envelope
                .payload_as_session_error()
                .ok_or(ProtocolError::UnknownUnion)?;
            crate::CommonMessage::Error {
                category: error.category().unwrap_or("Unknown error").to_owned(),
                message: error.message().unwrap_or("No details supplied").to_owned(),
            }
        }
        wire::Payload::SessionFinished => {
            let finished = envelope
                .payload_as_session_finished()
                .ok_or(ProtocolError::UnknownUnion)?;
            crate::CommonMessage::Finished {
                total_events: finished.total_events(),
                elapsed_seconds: finished.elapsed_seconds(),
                error: finished
                    .error()
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned),
            }
        }
        wire::Payload::DeviceCapabilities => crate::CommonMessage::DeviceCapabilities(
            crate::configuration::decode_device_capabilities(bytes)
                .map_err(|error| ProtocolError::Configuration(format!("{error:?}")))?,
        ),
        wire::Payload::ConfigurationState => crate::CommonMessage::ConfigurationState(Box::new(
            crate::configuration::decode_configuration_state(bytes, None, None, None)
                .map_err(|error| ProtocolError::Configuration(format!("{error:?}")))?,
        )),
        wire::Payload::Command => {
            let command = envelope
                .payload_as_command()
                .ok_or(ProtocolError::UnknownUnion)?;
            crate::CommonMessage::Command(crate::decode_command(command)?)
        }
        wire::Payload::PiezoBatch => {
            let batch = envelope
                .payload_as_piezo_batch()
                .ok_or(ProtocolError::UnknownUnion)?;
            crate::CommonMessage::Piezo(Box::new(crate::decode_piezo_batch(batch)?))
        }
        _ => return extension(payload_type, envelope),
    };
    Ok(M::from(message))
}

fn unsupported_extension<M>(
    payload_type: wire::Payload,
    _envelope: &wire::Envelope<'_>,
) -> Result<M, ProtocolError> {
    Err(ProtocolError::UnsupportedPayload(payload_type))
}

fn finish_envelope(
    builder: &mut FlatBufferBuilder<'_>,
    payload_type: wire::Payload,
    payload: WIPOffset<flatbuffers::UnionWIPOffset>,
) {
    let envelope = wire::Envelope::create(
        builder,
        &wire::EnvelopeArgs {
            version: PROTOCOL_VERSION,
            payload_type,
            payload: Some(payload),
        },
    );
    builder.finish_size_prefixed(envelope, Some(ENVELOPE_IDENTIFIER));
}

pub fn encode_packet(
    builder: &mut FlatBufferBuilder<'_>,
    payload_type: wire::Payload,
    payload: WIPOffset<flatbuffers::UnionWIPOffset>,
) -> Vec<u8> {
    finish_envelope(builder, payload_type, payload);
    builder.finished_data().to_vec()
}

pub fn encode_packet_bounded(
    builder: &mut FlatBufferBuilder<'_>,
    payload_type: wire::Payload,
    payload: WIPOffset<flatbuffers::UnionWIPOffset>,
) -> Result<Vec<u8>, ProtocolError> {
    finish_envelope(builder, payload_type, payload);
    let packet = builder.finished_data();
    if packet.len() > MAX_ENVELOPE_PACKET_BYTES {
        return Err(ProtocolError::TooLarge);
    }
    Ok(packet.to_vec())
}

pub fn validate_packet_size(packet: &[u8]) -> Result<(), ProtocolError> {
    if packet.len() < 8 {
        return Err(ProtocolError::InvalidLength);
    }
    if packet.len() > MAX_ENVELOPE_PACKET_BYTES {
        return Err(ProtocolError::TooLarge);
    }
    Ok(())
}
