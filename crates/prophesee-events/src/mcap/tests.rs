use super::MAX_RECORDING_CONFIGURATION_ATTACHMENT_BYTES;
use super::attachment::{attachment_envelope, decode_device_geometry};
use super::model::DeviceGeometry;
use crate::files::{file_identity, verify_input_unchanged};
use crate::wire;
use capture_protocol_core::{
    ENVELOPE_IDENTIFIER, ENVELOPE_PREFIX_BYTES, MAX_ENVELOPE_BYTES, MAX_ENVELOPE_PACKET_BYTES,
    MIN_ENVELOPE_PACKET_BYTES, PROTOCOL_VERSION,
};
use native_stream_types::mcap_contract::{PIEZO_CHANNEL, PIEZO_LEGACY_SCHEMA};
use native_stream_types::{PiezoBatch, PiezoSample, encode_piezo_batch};
use std::collections::BTreeMap;
use std::path::PathBuf;

fn device_packet(version: u16) -> Vec<u8> {
    let mut builder = flatbuffers::FlatBufferBuilder::new();
    let device = wire::Device::create(
        &mut builder,
        &wire::DeviceArgs {
            width: 1280,
            height: 720,
            ..Default::default()
        },
    );
    let ready = wire::SessionReady::create(
        &mut builder,
        &wire::SessionReadyArgs {
            device: Some(device),
            ..Default::default()
        },
    );
    let envelope = wire::Envelope::create(
        &mut builder,
        &wire::EnvelopeArgs {
            version,
            payload_type: wire::Payload::SessionReady,
            payload: Some(ready.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some(ENVELOPE_IDENTIFIER));
    builder.finished_data().to_vec()
}

fn session_error_packet(message_bytes: usize) -> Vec<u8> {
    let mut builder = flatbuffers::FlatBufferBuilder::new();
    let message = builder.create_string(&"x".repeat(message_bytes));
    let error = wire::SessionError::create(
        &mut builder,
        &wire::SessionErrorArgs {
            category: None,
            message: Some(message),
        },
    );
    let envelope = wire::Envelope::create(
        &mut builder,
        &wire::EnvelopeArgs {
            version: PROTOCOL_VERSION,
            payload_type: wire::Payload::SessionError,
            payload: Some(error.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some(ENVELOPE_IDENTIFIER));
    builder.finished_data().to_vec()
}

fn packet_with_total_length(total_length: usize) -> Vec<u8> {
    let empty_length = session_error_packet(0).len();
    let packet = session_error_packet(total_length - empty_length);
    assert_eq!(packet.len(), total_length);
    packet
}

#[test]
fn attachments_check_size_identifier_version_and_geometry_before_consumption() {
    assert_eq!(
        MAX_RECORDING_CONFIGURATION_ATTACHMENT_BYTES,
        MAX_ENVELOPE_PACKET_BYTES
    );
    assert_eq!(
        MAX_ENVELOPE_PACKET_BYTES,
        MAX_ENVELOPE_BYTES + ENVELOPE_PREFIX_BYTES
    );
    let valid = device_packet(PROTOCOL_VERSION);
    assert_eq!(
        decode_device_geometry(&valid).unwrap(),
        DeviceGeometry {
            width: 1280,
            height: 720
        }
    );
    for name in [
        "device.pcapmsg",
        "completion.pcapmsg",
        "configuration-state.pcapmsg",
        "device-capabilities.pcapmsg",
    ] {
        assert!(attachment_envelope(&valid, name).is_ok());
        let mut wrong_id = valid.clone();
        wrong_id[8..12].copy_from_slice(b"NOPE");
        assert!(
            attachment_envelope(&wrong_id, name)
                .unwrap_err()
                .contains("identifier")
        );
        let mut wrong_length = valid.clone();
        wrong_length[..ENVELOPE_PREFIX_BYTES].copy_from_slice(&0_u32.to_le_bytes());
        assert!(
            attachment_envelope(&wrong_length, name)
                .unwrap_err()
                .contains("prefix")
        );
        let mut trailing = valid.clone();
        trailing.push(0);
        assert!(attachment_envelope(&trailing, name).is_err());
        assert!(attachment_envelope(&valid[..MIN_ENVELOPE_PACKET_BYTES - 1], name).is_err());
        assert!(attachment_envelope(&device_packet(PROTOCOL_VERSION + 1), name).is_err());
    }
}

#[test]
fn attachment_envelope_shares_the_envelope_packet_boundary() {
    let name = "device.pcapmsg";
    let exact = packet_with_total_length(MAX_ENVELOPE_PACKET_BYTES);
    assert_eq!(exact.len(), MAX_ENVELOPE_PACKET_BYTES);
    assert!(attachment_envelope(&exact, name).is_ok());

    let mut declared_too_large = exact.clone();
    declared_too_large[..ENVELOPE_PREFIX_BYTES]
        .copy_from_slice(&(MAX_ENVELOPE_BYTES as u32 + 1).to_le_bytes());
    assert!(
        attachment_envelope(&declared_too_large, name)
            .unwrap_err()
            .contains("packet")
    );

    let mut oversized = exact.clone();
    oversized.push(0);
    oversized[..ENVELOPE_PREFIX_BYTES]
        .copy_from_slice(&(MAX_ENVELOPE_BYTES as u32 + 1).to_le_bytes());
    assert!(
        attachment_envelope(&oversized, name)
            .unwrap_err()
            .contains("packet")
    );

    let mut mismatched = exact;
    mismatched[..ENVELOPE_PREFIX_BYTES]
        .copy_from_slice(&(MAX_ENVELOPE_BYTES as u32 - 1).to_le_bytes());
    assert!(
        attachment_envelope(&mismatched, name)
            .unwrap_err()
            .contains("prefix")
    );
}

#[test]
fn scan_accepts_legacy_piezo_schema_description() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("legacy-piezo.mcap");
    let file = std::fs::File::create(&path)?;
    let mut writer = mcap::Writer::new(std::io::BufWriter::new(file))?;
    let schema = writer.add_schema(
        PIEZO_CHANNEL.schema_name,
        "speckle-bin-v1",
        PIEZO_LEGACY_SCHEMA,
    )?;
    let channel = writer.add_channel(
        schema,
        PIEZO_CHANNEL.topic,
        "speckle-bin-v1",
        &BTreeMap::new(),
    )?;
    writer.attach(&mcap::Attachment {
        log_time: 0,
        create_time: 0,
        name: "device.pcapmsg".to_owned(),
        media_type: "application/x-flatbuffers".to_owned(),
        data: std::borrow::Cow::Owned(device_packet(PROTOCOL_VERSION)),
    })?;
    let payload = encode_piezo_batch(&PiezoBatch {
        samples: vec![PiezoSample {
            device_us: 1_000,
            raw: 400,
            host_mono_ns: 5_000_000,
        }],
    })?;
    writer.write_to_known_channel(
        &mcap::records::MessageHeader {
            channel_id: channel,
            sequence: 1,
            log_time: 1_000,
            publish_time: 1_000,
        },
        &payload,
    )?;
    writer.finish()?;
    let mut file = std::fs::File::open(&path)?;
    let scan = super::scan_mcap(&mut file, |_| Ok(())).map_err(std::io::Error::other)?;
    assert_eq!(scan.stats.piezo.count, 1);
    assert_eq!(scan.stats.piezo.first_device_us, Some(1_000));
    assert_eq!(scan.stats.piezo.last_host_mono_ns, Some(5_000_000));
    Ok(())
}

#[test]
fn completion_marker_appearing_after_open_vetoes_final_identity_check() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("identity-fixture.mcap");
    std::fs::write(&path, b"unchanged synthetic identity fixture").unwrap();
    let file = std::fs::File::open(&path).unwrap();
    let identity = file_identity(&file.metadata().unwrap());
    verify_input_unchanged(&path, &file, &identity).unwrap();
    for suffix in [".incomplete", ".incomplete.recovery"] {
        let mut marker = path.as_os_str().to_owned();
        marker.push(suffix);
        let marker = PathBuf::from(marker);
        std::fs::write(&marker, b"unconfirmed").unwrap();
        assert!(
            verify_input_unchanged(&path, &file, &identity)
                .unwrap_err()
                .contains("incomplete")
        );
        assert_eq!(file_identity(&file.metadata().unwrap()), identity);
        std::fs::remove_file(marker).unwrap();
        verify_input_unchanged(&path, &file, &identity).unwrap();
    }
}
