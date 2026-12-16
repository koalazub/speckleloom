use super::attachment::{attachment_envelope, decode_device_geometry};
use super::model::DeviceGeometry;
use crate::files::{file_identity, verify_input_unchanged};
use crate::wire;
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
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    builder.finished_data().to_vec()
}

#[test]
fn attachments_check_size_identifier_version_and_geometry_before_consumption() {
    let valid = device_packet(1);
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
        wrong_length[..4].copy_from_slice(&0_u32.to_le_bytes());
        assert!(
            attachment_envelope(&wrong_length, name)
                .unwrap_err()
                .contains("prefix")
        );
        let mut trailing = valid.clone();
        trailing.push(0);
        assert!(attachment_envelope(&trailing, name).is_err());
        assert!(attachment_envelope(&valid[..11], name).is_err());
        assert!(attachment_envelope(&device_packet(2), name).is_err());
    }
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
