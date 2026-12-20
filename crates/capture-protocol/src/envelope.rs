use std::{
    error::Error,
    fmt::{Display, Formatter},
    io::{self, Read},
};

use flatbuffers::{FlatBufferBuilder, VerifierOptions, WIPOffset};
use native_stream_types::{FrameGeometryError, LvdtCodecError, PiezoCodecError};

use crate::configuration::ConfigurationError;
use crate::pixel_profile::PixelProfileError;
use crate::recording_context::RecordingContextCodecError;
use crate::{UnknownWireEnum, wire};

pub const MAX_ENVELOPE_BYTES: usize = 4 * 1024 * 1024;
pub const ENVELOPE_PREFIX_BYTES: usize = std::mem::size_of::<u32>();
pub const PROTOCOL_VERSION: u16 = 1;
pub const ENVELOPE_IDENTIFIER: &str = "PCAP";
pub const MAX_ENVELOPE_PACKET_BYTES: usize = MAX_ENVELOPE_BYTES + ENVELOPE_PREFIX_BYTES;
pub const MIN_ENVELOPE_BYTES: usize = 8;
pub const MIN_ENVELOPE_PACKET_BYTES: usize = MIN_ENVELOPE_BYTES + ENVELOPE_PREFIX_BYTES;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProtocolError {
    TruncatedPrefix,
    InvalidLength,
    TooLarge,
    LengthMismatch,
    InvalidFlatbuffer(flatbuffers::InvalidFlatbuffer),
    InvalidIdentifier,
    UnsupportedVersion(u16),
    UnsupportedPayload(wire::Payload),
    UnknownUnion,
    InvalidFrameGeometry(FrameGeometryError),
    InvalidFramePixels,
    InvalidSequence {
        previous: u64,
        received: u64,
    },
    Configuration(ConfigurationError),
    InvalidRecordingContext(RecordingContextCodecError),
    UnknownEnum(UnknownWireEnum),
    InvalidCommand,
    InvalidDisplayAdjustment,
    InvalidAcquisitionWindow,
    InvalidHotPixelCommand,
    InvalidHotPixelCommandEncoding(Box<ProtocolError>),
    InvalidHotPixelReport,
    HotPixelProfile(PixelProfileError),
    InvalidPiezoBatch,
    PiezoCodec(PiezoCodecError),
    InvalidLvdtBatch,
    LvdtCodec(LvdtCodecError),
    InvalidReplayLvdtBatch,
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
            ProtocolError::InvalidFlatbuffer(_) | ProtocolError::InvalidIdentifier => {
                formatter.write_str(
                    "The capture protocol message payload is invalid. Restart capture and retry.",
                )
            }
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
            ProtocolError::InvalidFrameGeometry(error) => write!(
                formatter,
                "The preview frame geometry is invalid: {error}. Restart preview and retry."
            ),
            ProtocolError::InvalidFramePixels => formatter.write_str(
                "The preview frame contains an invalid pixel value. Restart preview and retry.",
            ),
            ProtocolError::InvalidSequence { previous, received } => write!(
                formatter,
                "Capture message sequence skipped from {previous} to {received}. Restart capture and retry."
            ),
            ProtocolError::Configuration(detail) => detail.fmt(formatter),
            ProtocolError::InvalidRecordingContext(detail) => detail.fmt(formatter),
            ProtocolError::UnknownEnum(detail) => write!(
                formatter,
                "The capture protocol message contains an unknown {} discriminant {}. Update or restart the app and worker together.",
                detail.enum_name, detail.raw
            ),
            ProtocolError::InvalidCommand => formatter.write_str(
                "The capture protocol command does not match its command kind. Restart capture and retry.",
            ),
            ProtocolError::InvalidDisplayAdjustment => formatter.write_str(
                "The preview display adjustment is invalid. Restart preview and retry.",
            ),
            ProtocolError::InvalidAcquisitionWindow => formatter.write_str(
                "The representative event window is invalid. Restart capture and retry.",
            ),
            ProtocolError::InvalidHotPixelCommand
            | ProtocolError::InvalidHotPixelCommandEncoding(_) => formatter.write_str(
                "The hot-pixel baseline command is invalid. Restart capture and retry.",
            ),
            ProtocolError::InvalidHotPixelReport | ProtocolError::HotPixelProfile(_) => {
                formatter.write_str(
                    "The hot-pixel baseline report is invalid. Retry the baseline; if it persists, restart capture.",
                )
            }
            ProtocolError::InvalidPiezoBatch | ProtocolError::PiezoCodec(_) => {
                formatter.write_str(
                    "The piezo sample batch is invalid. Check the piezo USB cable, then choose Reconnect Piezo.",
                )
            }
            ProtocolError::InvalidLvdtBatch | ProtocolError::LvdtCodec(_) => formatter.write_str(
                "The LVDT sample batch is invalid. Check the LVDT oscilloscope channel and reconnect the oscilloscope.",
            ),
            ProtocolError::InvalidReplayLvdtBatch => {
                formatter.write_str("The replay LVDT frame is invalid. Restart replay and retry.")
            }
            ProtocolError::Extension { message, .. } => formatter.write_str(message),
        }
    }
}

impl Error for ProtocolError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::InvalidFlatbuffer(error) => Some(error),
            Self::Configuration(error) => Some(error),
            Self::InvalidRecordingContext(error) => Some(error),
            Self::InvalidFrameGeometry(error) => Some(error),
            Self::UnknownEnum(error) => Some(error),
            Self::InvalidHotPixelCommandEncoding(error) => Some(error.as_ref()),
            Self::HotPixelProfile(error) => Some(error),
            Self::PiezoCodec(error) => Some(error),
            Self::LvdtCodec(error) => Some(error),
            Self::TruncatedPrefix
            | Self::InvalidLength
            | Self::TooLarge
            | Self::LengthMismatch
            | Self::InvalidIdentifier
            | Self::UnsupportedVersion(_)
            | Self::UnsupportedPayload(_)
            | Self::UnknownUnion
            | Self::InvalidFramePixels
            | Self::InvalidSequence { .. }
            | Self::InvalidCommand
            | Self::InvalidDisplayAdjustment
            | Self::InvalidAcquisitionWindow
            | Self::InvalidHotPixelCommand
            | Self::InvalidHotPixelReport
            | Self::InvalidPiezoBatch
            | Self::InvalidLvdtBatch
            | Self::InvalidReplayLvdtBatch
            | Self::Extension { .. } => None,
        }
    }
}

pub(crate) fn decode_envelope_bounded(
    bytes: &[u8],
    max_packet_bytes: usize,
) -> Result<wire::Envelope<'_>, ProtocolError> {
    decode_envelope_with_options(bytes, max_packet_bytes, &VerifierOptions::default())
}

pub fn decode_envelope_with_options<'a>(
    bytes: &'a [u8],
    max_packet_bytes: usize,
    options: &VerifierOptions,
) -> Result<wire::Envelope<'a>, ProtocolError> {
    validate_packet_size_bounded(bytes, max_packet_bytes)?;
    if !flatbuffers::buffer_has_identifier(bytes, ENVELOPE_IDENTIFIER, true) {
        return Err(ProtocolError::InvalidIdentifier);
    }
    let envelope = wire::size_prefixed_root_as_envelope_with_opts(options, bytes)
        .map_err(ProtocolError::InvalidFlatbuffer)?;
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
    Complete([u8; ENVELOPE_PREFIX_BYTES]),
}

pub(crate) fn read_prefix<R: Read>(reader: &mut R) -> io::Result<PrefixFrame> {
    let mut prefix = [0_u8; ENVELOPE_PREFIX_BYTES];
    let mut got = 0;
    while got < prefix.len() {
        let target = match prefix.get_mut(got..) {
            Some(target) => target,
            None => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "packet prefix cursor exceeded its capacity",
                ));
            }
        };
        match reader.read(target)? {
            0 if got == 0 => return Ok(PrefixFrame::Eof),
            0 => return Ok(PrefixFrame::Partial),
            count => got += count,
        }
    }
    Ok(PrefixFrame::Complete(prefix))
}

pub fn declared_packet_length(prefix: [u8; ENVELOPE_PREFIX_BYTES]) -> Result<usize, ProtocolError> {
    let length = u32::from_le_bytes(prefix) as usize;
    validate_prefix_length(length)?;
    Ok(length)
}

pub(crate) fn validate_prefix_length(length: usize) -> Result<(), ProtocolError> {
    if length < MIN_ENVELOPE_BYTES {
        return Err(ProtocolError::InvalidLength);
    }
    if length > MAX_ENVELOPE_BYTES {
        return Err(ProtocolError::TooLarge);
    }
    Ok(())
}

fn validate_packet_size_bounded(
    packet: &[u8],
    max_packet_bytes: usize,
) -> Result<(), ProtocolError> {
    if packet.len() < MIN_ENVELOPE_PACKET_BYTES {
        return Err(ProtocolError::InvalidLength);
    }
    if packet.len() > max_packet_bytes.min(MAX_ENVELOPE_PACKET_BYTES) {
        return Err(ProtocolError::TooLarge);
    }
    let prefix_bytes = packet
        .get(..ENVELOPE_PREFIX_BYTES)
        .ok_or(ProtocolError::InvalidLength)?;
    let prefix: [u8; ENVELOPE_PREFIX_BYTES] =
        match <[u8; ENVELOPE_PREFIX_BYTES]>::try_from(prefix_bytes) {
            Ok(prefix) => prefix,
            Err(_) => return Err(ProtocolError::InvalidLength),
        };
    let declared = declared_packet_length(prefix)?;
    if declared != packet.len().saturating_sub(ENVELOPE_PREFIX_BYTES) {
        return Err(ProtocolError::LengthMismatch);
    }
    Ok(())
}

impl ProtocolError {
    pub fn read_packet_frame<R: Read>(
        reader: &mut R,
    ) -> io::Result<Option<Result<Vec<u8>, ProtocolError>>> {
        let prefix = match read_prefix(reader)? {
            PrefixFrame::Eof => return Ok(None),
            PrefixFrame::Partial => return Ok(Some(Err(ProtocolError::TruncatedPrefix))),
            PrefixFrame::Complete(prefix) => prefix,
        };
        let length = match declared_packet_length(prefix) {
            Ok(length) => length,
            Err(error) => return Ok(Some(Err(error))),
        };
        let mut bytes = vec![0; length + ENVELOPE_PREFIX_BYTES];
        for (target, byte) in bytes.iter_mut().take(ENVELOPE_PREFIX_BYTES).zip(prefix) {
            *target = byte;
        }
        let Some(payload) = bytes.get_mut(ENVELOPE_PREFIX_BYTES..) else {
            return Ok(Some(Err(ProtocolError::InvalidLength)));
        };
        match reader.read_exact(payload) {
            Ok(()) => Ok(Some(Ok(bytes))),
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                Ok(Some(Err(ProtocolError::LengthMismatch)))
            }
            Err(error) => Err(error),
        }
    }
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
    let length = declared_packet_length(prefix)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let mut bytes = vec![0_u8; length + ENVELOPE_PREFIX_BYTES];
    for (target, byte) in bytes.iter_mut().take(ENVELOPE_PREFIX_BYTES).zip(prefix) {
        *target = byte;
    }
    let Some(payload) = bytes.get_mut(ENVELOPE_PREFIX_BYTES..) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "packet payload exceeds allocated frame",
        ));
    };
    reader.read_exact(payload)?;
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
) -> Result<Vec<u8>, ProtocolError> {
    encode_packet_bounded(builder, payload_type, payload)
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
    if packet.len() > max_packet_bytes.min(MAX_ENVELOPE_PACKET_BYTES) {
        return Err(ProtocolError::TooLarge);
    }
    Ok(packet.to_vec())
}

pub(crate) fn encode_packet_versioned(
    builder: &mut FlatBufferBuilder<'_>,
    version: u16,
    payload_type: wire::Payload,
    payload: WIPOffset<flatbuffers::UnionWIPOffset>,
) -> Result<Vec<u8>, ProtocolError> {
    encode_packet_versioned_with_limit(
        builder,
        version,
        payload_type,
        payload,
        MAX_ENVELOPE_PACKET_BYTES,
    )
}

pub fn validate_packet_size(packet: &[u8]) -> Result<(), ProtocolError> {
    validate_packet_size_bounded(packet, MAX_ENVELOPE_PACKET_BYTES)
}
