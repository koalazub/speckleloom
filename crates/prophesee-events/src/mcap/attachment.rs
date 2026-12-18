use capture_protocol_core::{ProtocolError, decode_envelope_with_options};
use flatbuffers::VerifierOptions;

use crate::wire;

use super::super::DeviceGeometry;
use super::MAX_RECORDING_CONFIGURATION_ATTACHMENT_BYTES;

fn attachment_error(name: &str, error: ProtocolError) -> String {
    match error {
        ProtocolError::InvalidLength => {
            format!("MCAP {name} size prefix is outside the attachment packet bounds")
        }
        ProtocolError::LengthMismatch => {
            format!("MCAP {name} size prefix does not match its attachment length")
        }
        ProtocolError::TooLarge => format!(
            "MCAP {name} attachment exceeds the {MAX_RECORDING_CONFIGURATION_ATTACHMENT_BYTES} byte envelope packet bounds"
        ),
        ProtocolError::InvalidFlatbuffer(detail) => {
            format!("invalid MCAP {name} FlatBuffer: {detail}")
        }
        ProtocolError::UnsupportedVersion(version) => {
            format!("unsupported MCAP {name} protocol version {version}")
        }
        ProtocolError::InvalidIdentifier => format!("invalid MCAP {name} envelope identifier"),
        ProtocolError::TruncatedPrefix => format!("MCAP {name} size prefix is truncated"),
        other => format!("invalid MCAP {name} envelope: {other}"),
    }
}

pub(crate) fn attachment_envelope<'a>(
    data: &'a [u8],
    name: &str,
) -> Result<wire::Envelope<'a>, String> {
    let options = VerifierOptions {
        max_depth: 32,
        max_tables: 16_384,
        max_apparent_size: 4 * MAX_RECORDING_CONFIGURATION_ATTACHMENT_BYTES,
        ..Default::default()
    };
    decode_envelope_with_options(data, MAX_RECORDING_CONFIGURATION_ATTACHMENT_BYTES, &options)
        .map_err(|error| attachment_error(name, error))
}

pub(crate) fn decode_device_geometry(data: &[u8]) -> Result<DeviceGeometry, String> {
    let envelope = attachment_envelope(data, "device.pcapmsg")?;
    if envelope.payload_type() != wire::Payload::SessionReady {
        return Err("device.pcapmsg payload is not SessionReady".into());
    }
    let ready = envelope
        .payload_as_session_ready()
        .ok_or_else(|| "device.pcapmsg SessionReady payload is missing".to_string())?;
    let device = ready
        .device()
        .ok_or_else(|| "device.pcapmsg SessionReady has no device geometry".to_string())?;
    let geometry = native_stream_types::SensorGeometry::new_bounded(
        device.width(),
        device.height(),
        native_stream_types::UINT16_SENSOR_BOUNDS,
    )
    .map_err(|error| {
        format!(
            "device.pcapmsg geometry {}×{} is outside the speckle-bin-v1 uint16 bounds: {error}",
            device.width(),
            device.height()
        )
    })?;
    Ok(DeviceGeometry {
        width: geometry.width(),
        height: geometry.height(),
    })
}
