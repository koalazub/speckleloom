use std::{
    error::Error,
    fmt::{Display, Formatter},
    io::{self, Read},
};

use flatbuffers::{FlatBufferBuilder, VerifierOptions, WIPOffset};

use crate::configuration::ConfigurationError;
use crate::recording_context::RecordingContextCodecError;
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
    Configuration(ConfigurationError),
    InvalidRecordingContext(RecordingContextCodecError),
    InvalidCommand,
    InvalidDisplayAdjustment,
    InvalidAcquisitionWindow,
    InvalidHotPixelCommand,
    InvalidHotPixelReport,
    InvalidPiezoBatch,
    Extension {
        payload_type: wire::Payload,
        message: String,
    },
}

impl Display for ProtocolError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            ProtocolError::TruncatedPrefix => formatter.write_str(
                "The capture protocol message ended before its length prefix. Restart capture and retry.",
            ),
            ProtocolError::InvalidLength => formatter.write_str(
                "The capture protocol message has an invalid length. Restart capture and retry.",
            ),
            ProtocolError::TooLarge => formatter.write_str(
                "The capture protocol message exceeds the 4 MiB limit. Restart capture and retry.",
            ),
            ProtocolError::LengthMismatch => formatter.write_str(
                "The capture protocol message length does not match its payload. Restart capture and retry.",
            ),
            ProtocolError::InvalidFlatbuffer(_) => formatter.write_str(
                "The capture protocol message payload is invalid. Restart capture and retry.",
            ),
            ProtocolError::UnsupportedVersion(version) => write!(
                formatter,
                "Capture protocol version {version} is not supported. This app requires version {PROTOCOL_VERSION}; update or restart the app and worker together."
            ),
            ProtocolError::UnsupportedPayload(_) => formatter.write_str(
                "The capture message type is not supported. Update or restart the app and worker together.",
            ),
            ProtocolError::UnknownUnion => formatter.write_str(
                "The capture message does not identify a supported payload. Update or restart the app and worker together.",
            ),
            ProtocolError::InvalidFrameDimensions => formatter.write_str(
                "The preview frame dimensions are invalid. Restart preview and retry.",
            ),
            ProtocolError::InvalidFramePixels => formatter.write_str(
                "The preview frame contains an invalid pixel count. Restart preview and retry.",
            ),
            ProtocolError::InvalidSequence { previous, received } => write!(
                formatter,
                "Capture message sequence skipped from {previous} to {received}. Restart capture and retry."
            ),
            ProtocolError::Configuration(detail) => detail.fmt(formatter),
            ProtocolError::InvalidRecordingContext(detail) => detail.fmt(formatter),
            ProtocolError::InvalidCommand => formatter.write_str(
                "The capture protocol command does not match its command kind. Restart capture and retry.",
            ),
            ProtocolError::InvalidDisplayAdjustment => formatter.write_str(
                "The preview display adjustment is invalid. Restart preview and retry.",
            ),
            ProtocolError::InvalidAcquisitionWindow => formatter.write_str(
                "The representative event window is invalid. Restart capture and retry.",
            ),
            ProtocolError::InvalidHotPixelCommand => formatter.write_str(
                "The hot-pixel baseline command is invalid. Restart capture and retry.",
            ),
            ProtocolError::InvalidHotPixelReport => formatter.write_str(
                "The hot-pixel baseline report is invalid. Retry the baseline; if it persists, restart capture.",
            ),
            ProtocolError::InvalidPiezoBatch => formatter.write_str(
                "The piezo sample batch is invalid. Check the piezo USB cable, then choose Reconnect Piezo.",
            ),
            ProtocolError::Extension { message, .. } => formatter.write_str(message),
        }
    }
}

impl Error for ProtocolError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Configuration(error) => Some(error),
            Self::InvalidRecordingContext(error) => Some(error),
            _ => None,
        }
    }
}

pub(crate) fn decode_envelope_bounded(
    bytes: &[u8],
    max_packet_bytes: usize,
) -> Result<wire::Envelope<'_>, ProtocolError> {
    if bytes.len() < 12 {
        return Err(ProtocolError::InvalidLength);
    }
    if bytes.len() > max_packet_bytes {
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

pub fn decode_envelope(bytes: &[u8]) -> Result<wire::Envelope<'_>, ProtocolError> {
    decode_envelope_bounded(bytes, MAX_ENVELOPE_PACKET_BYTES)
}

pub(crate) enum PrefixFrame {
    Eof,
    Partial,
    Complete([u8; std::mem::size_of::<u32>()]),
}

pub(crate) fn read_prefix<R: Read>(reader: &mut R) -> io::Result<PrefixFrame> {
    let mut prefix = [0_u8; std::mem::size_of::<u32>()];
    let mut got = 0;
    while got < prefix.len() {
        match reader.read(&mut prefix[got..])? {
            0 if got == 0 => return Ok(PrefixFrame::Eof),
            0 => return Ok(PrefixFrame::Partial),
            count => got += count,
        }
    }
    Ok(PrefixFrame::Complete(prefix))
}

pub(crate) fn validate_prefix_length(length: usize) -> Result<(), ProtocolError> {
    if length < 8 {
        return Err(ProtocolError::InvalidLength);
    }
    if length > MAX_ENVELOPE_BYTES {
        return Err(ProtocolError::TooLarge);
    }
    Ok(())
}

pub fn read_packet<R: Read>(reader: &mut R) -> io::Result<Option<Vec<u8>>> {
    let prefix = match read_prefix(reader)? {
        PrefixFrame::Eof => return Ok(None),
        PrefixFrame::Partial => {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated packet prefix",
            ));
        }
        PrefixFrame::Complete(prefix) => prefix,
    };
    let length = u32::from_le_bytes(prefix) as usize;
    if validate_prefix_length(length).is_err() {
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

fn finish_envelope(
    builder: &mut FlatBufferBuilder<'_>,
    version: u16,
    payload_type: wire::Payload,
    payload: WIPOffset<flatbuffers::UnionWIPOffset>,
) {
    let envelope = wire::Envelope::create(
        builder,
        &wire::EnvelopeArgs {
            version,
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
    finish_envelope(builder, PROTOCOL_VERSION, payload_type, payload);
    builder.finished_data().to_vec()
}

pub fn encode_packet_bounded(
    builder: &mut FlatBufferBuilder<'_>,
    payload_type: wire::Payload,
    payload: WIPOffset<flatbuffers::UnionWIPOffset>,
) -> Result<Vec<u8>, ProtocolError> {
    encode_packet_with_limit(builder, payload_type, payload, MAX_ENVELOPE_PACKET_BYTES)
}

pub(crate) fn encode_packet_with_limit(
    builder: &mut FlatBufferBuilder<'_>,
    payload_type: wire::Payload,
    payload: WIPOffset<flatbuffers::UnionWIPOffset>,
    max_packet_bytes: usize,
) -> Result<Vec<u8>, ProtocolError> {
    encode_packet_versioned_with_limit(
        builder,
        PROTOCOL_VERSION,
        payload_type,
        payload,
        max_packet_bytes,
    )
}

pub(crate) fn encode_packet_versioned_with_limit(
    builder: &mut FlatBufferBuilder<'_>,
    version: u16,
    payload_type: wire::Payload,
    payload: WIPOffset<flatbuffers::UnionWIPOffset>,
    max_packet_bytes: usize,
) -> Result<Vec<u8>, ProtocolError> {
    finish_envelope(builder, version, payload_type, payload);
    let packet = builder.finished_data();
    if packet.len() > max_packet_bytes {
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
