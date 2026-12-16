use crate::wire;

use super::super::DeviceGeometry;
use super::MAX_RECORDING_CONFIGURATION_ATTACHMENT_BYTES;

pub(crate) fn attachment_envelope<'a>(
    data: &'a [u8],
    name: &str,
) -> Result<wire::Envelope<'a>, String> {
    if data.len() < 12 || data.len() > MAX_RECORDING_CONFIGURATION_ATTACHMENT_BYTES {
        return Err(format!(
            "MCAP {name} attachment is outside the 4 MiB packet bounds"
        ));
    }
    let declared = u32::from_le_bytes(
        data[..4]
            .try_into()
            .map_err(|_| format!("MCAP {name} size prefix is truncated"))?,
    ) as usize;
    if declared != data.len() - 4 {
        return Err(format!(
            "MCAP {name} size prefix does not match its attachment length"
        ));
    }
    if !flatbuffers::buffer_has_identifier(data, "PCAP", true) {
        return Err(format!("MCAP {name} file identifier is not PCAP"));
    }
    let options = flatbuffers::VerifierOptions {
        max_depth: 32,
        max_tables: 16_384,
        max_apparent_size: 4 * MAX_RECORDING_CONFIGURATION_ATTACHMENT_BYTES,
        ..Default::default()
    };
    let envelope = wire::size_prefixed_root_as_envelope_with_opts(&options, data)
        .map_err(|error| format!("invalid MCAP {name} FlatBuffer: {error}"))?;
    if envelope.version() != 1 {
        return Err(format!(
            "unsupported MCAP {name} protocol version {}",
            envelope.version()
        ));
    }
    Ok(envelope)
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
