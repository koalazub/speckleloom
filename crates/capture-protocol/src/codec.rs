use std::io::{self, Read};

use crate::{CommonMessage, ProtocolError, wire};

enum MessagePayload<'a> {
    Devices(wire::DeviceList<'a>),
    Ready(wire::SessionReady<'a>),
    Diagnostics(wire::Diagnostics<'a>),
    Frame(wire::Frame<'a>),
    Error(wire::SessionError<'a>),
    Finished(wire::SessionFinished<'a>),
    DeviceCapabilities,
    ConfigurationState,
    Command(wire::Command<'a>),
    PiezoBatch(wire::PiezoBatch<'a>),
    Extension(wire::Payload),
}

impl<'a> MessagePayload<'a> {
    fn parse(envelope: &wire::Envelope<'a>) -> Result<Self, ProtocolError> {
        let payload_type = envelope.payload_type();
        Ok(match payload_type {
            wire::Payload::DeviceList => Self::Devices(
                envelope
                    .payload_as_device_list()
                    .ok_or(ProtocolError::UnknownUnion)?,
            ),
            wire::Payload::SessionReady => Self::Ready(
                envelope
                    .payload_as_session_ready()
                    .ok_or(ProtocolError::UnknownUnion)?,
            ),
            wire::Payload::Diagnostics => Self::Diagnostics(
                envelope
                    .payload_as_diagnostics()
                    .ok_or(ProtocolError::UnknownUnion)?,
            ),
            wire::Payload::Frame => Self::Frame(
                envelope
                    .payload_as_frame()
                    .ok_or(ProtocolError::UnknownUnion)?,
            ),
            wire::Payload::SessionError => Self::Error(
                envelope
                    .payload_as_session_error()
                    .ok_or(ProtocolError::UnknownUnion)?,
            ),
            wire::Payload::SessionFinished => Self::Finished(
                envelope
                    .payload_as_session_finished()
                    .ok_or(ProtocolError::UnknownUnion)?,
            ),
            wire::Payload::DeviceCapabilities => Self::DeviceCapabilities,
            wire::Payload::ConfigurationState => Self::ConfigurationState,
            wire::Payload::Command => Self::Command(
                envelope
                    .payload_as_command()
                    .ok_or(ProtocolError::UnknownUnion)?,
            ),
            wire::Payload::PiezoBatch => Self::PiezoBatch(
                envelope
                    .payload_as_piezo_batch()
                    .ok_or(ProtocolError::UnknownUnion)?,
            ),
            other => Self::Extension(other),
        })
    }
}

pub fn read_message<R: Read>(
    reader: &mut R,
    last_sequence: &mut u64,
) -> io::Result<Option<Result<CommonMessage, ProtocolError>>> {
    read_message_ext(reader, last_sequence, unsupported_extension)
}

pub fn read_message_ext<M, R: Read>(
    reader: &mut R,
    last_sequence: &mut u64,
    extension: impl FnOnce(wire::Payload, &wire::Envelope<'_>) -> Result<M, ProtocolError>,
) -> io::Result<Option<Result<M, ProtocolError>>>
where
    M: From<CommonMessage>,
{
    let prefix = match crate::envelope::read_prefix(reader)? {
        crate::envelope::PrefixFrame::Eof => return Ok(None),
        crate::envelope::PrefixFrame::Partial => {
            return Ok(Some(Err(ProtocolError::TruncatedPrefix)));
        }
        crate::envelope::PrefixFrame::Complete(prefix) => prefix,
    };
    let length = match crate::envelope::declared_packet_length(prefix) {
        Ok(length) => length,
        Err(error) => return Ok(Some(Err(error))),
    };
    let mut bytes = vec![0; length + crate::envelope::ENVELOPE_PREFIX_BYTES];
    bytes[..crate::envelope::ENVELOPE_PREFIX_BYTES].copy_from_slice(&prefix);
    if reader
        .read_exact(&mut bytes[crate::envelope::ENVELOPE_PREFIX_BYTES..])
        .is_err()
    {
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
) -> Result<CommonMessage, ProtocolError> {
    decode_size_prefixed_ext(bytes, last_sequence, unsupported_extension)
}

pub fn decode_size_prefixed_ext<M>(
    bytes: &[u8],
    last_sequence: &mut u64,
    extension: impl FnOnce(wire::Payload, &wire::Envelope<'_>) -> Result<M, ProtocolError>,
) -> Result<M, ProtocolError>
where
    M: From<CommonMessage>,
{
    let envelope = crate::envelope::decode_envelope(bytes)?;
    decode_message_ext(&envelope, bytes, last_sequence, extension)
}

pub fn decode_message_ext<M>(
    envelope: &wire::Envelope<'_>,
    bytes: &[u8],
    last_sequence: &mut u64,
    extension: impl FnOnce(wire::Payload, &wire::Envelope<'_>) -> Result<M, ProtocolError>,
) -> Result<M, ProtocolError>
where
    M: From<CommonMessage>,
{
    let message = match MessagePayload::parse(envelope)? {
        MessagePayload::Devices(list) => {
            CommonMessage::Devices(crate::message::decode_device_list(list))
        }
        MessagePayload::Ready(ready) => CommonMessage::Ready {
            source: crate::message::source_from_wire(ready.source())?,
            device: ready.device().map(crate::message::decode_device_descriptor),
            sensor_clock_us: ready.sensor_clock_us(),
        },
        MessagePayload::Diagnostics(diagnostics) => CommonMessage::Diagnostics(Box::new(
            crate::diagnostics::decode_diagnostics(diagnostics)?,
        )),
        MessagePayload::Frame(frame) => {
            CommonMessage::Frame(crate::message::decode_frame(frame, last_sequence)?)
        }
        MessagePayload::Error(error) => CommonMessage::Error {
            category: error.category().unwrap_or_default().to_owned(),
            message: error.message().unwrap_or_default().to_owned(),
        },
        MessagePayload::Finished(finished) => CommonMessage::Finished {
            total_events: finished.total_events(),
            elapsed_seconds: finished.elapsed_seconds(),
            error: finished
                .error()
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
        },
        MessagePayload::DeviceCapabilities => CommonMessage::DeviceCapabilities(
            crate::configuration::decode_device_capabilities(bytes)
                .map_err(ProtocolError::Configuration)?,
        ),
        MessagePayload::ConfigurationState => CommonMessage::ConfigurationState(Box::new(
            crate::configuration::decode_configuration_state(bytes, None, None, None)
                .map_err(ProtocolError::Configuration)?,
        )),
        MessagePayload::Command(command) => {
            CommonMessage::Command(crate::commands::decode_command(command)?)
        }
        MessagePayload::PiezoBatch(batch) => {
            CommonMessage::Piezo(Box::new(crate::piezo::decode_piezo_batch(batch)?))
        }
        MessagePayload::Extension(payload_type) => {
            return extension(payload_type, envelope);
        }
    };
    Ok(M::from(message))
}

fn unsupported_extension<M>(
    payload_type: wire::Payload,
    _envelope: &wire::Envelope<'_>,
) -> Result<M, ProtocolError> {
    Err(ProtocolError::UnsupportedPayload(payload_type))
}
