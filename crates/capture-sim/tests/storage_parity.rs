use std::env;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use app_service_core::{Settings, render_settings};
use capture_sim::{
    FinalizationExpectation, FinalizationOracle, FinalizationProtocol, FinalizationViolation,
    McapRecording, PiezoSample, PiezoSpoolWriter, RECORDING_MARKER_CONTENT, REPLAY_INDEX_MAGIC,
    REPLAY_INDEX_VERSION, Vfs, VfsPath, encode_piezo_batch, encode_raw_block_record,
    encode_raw_completion_record, encode_replay_index, recording_marker_paths,
    validate_replay_index, validate_settings_bytes,
};
use native_raw_evt3::{
    CompletionMarker, encode_evidence_block_record, encode_evidence_completion_record,
};
use native_recording::{
    INCOMPLETE_MARKER_CONTENT, NativeDeviceInfo, NativeRecorder, NativeRecordingConfiguration,
    recording_marker_path, recovery_marker_path,
};
use native_stream_types::{
    PiezoBatch, PiezoSample as ProductionPiezoSample,
    encode_piezo_batch as encode_production_piezo_batch,
};
use prophesee_events::replay_index::{
    REPLAY_INDEX_MAGIC as PRODUCTION_INDEX_MAGIC, build_replay_index, inspect_replay_index,
};

static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(1);

struct TempTree(PathBuf);

impl TempTree {
    fn new(label: &str) -> Self {
        let id = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let root = env::temp_dir().join(format!(
            "capture-sim-storage-parity-{}-{id}-{label}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, PartialEq, Eq)]
struct ParityDrift {
    field: &'static str,
    detail: String,
}

fn check_parity_bytes(
    field: &'static str,
    simulated: &[u8],
    production: &[u8],
) -> Result<(), ParityDrift> {
    if simulated == production {
        return Ok(());
    }
    let mismatch = simulated
        .iter()
        .zip(production)
        .position(|(left, right)| left != right)
        .unwrap_or_else(|| simulated.len().min(production.len()));
    Err(ParityDrift {
        field,
        detail: format!(
            "byte mismatch at offset {mismatch}: simulated_bytes={} production_bytes={}",
            simulated.len(),
            production.len()
        ),
    })
}

fn check_parity_u64(
    field: &'static str,
    simulated: u64,
    production: u64,
) -> Result<(), ParityDrift> {
    if simulated == production {
        return Ok(());
    }
    Err(ParityDrift {
        field,
        detail: format!("simulated={simulated} production={production}"),
    })
}

fn p(input: &str) -> VfsPath {
    VfsPath::parse(input).unwrap()
}

fn write_durable(vfs: &mut Vfs, path: &VfsPath, bytes: &[u8]) {
    let handle = vfs.create_new_file(path).unwrap();
    vfs.write_all(handle, bytes).unwrap();
    vfs.flush(handle).unwrap();
    vfs.sync_file(handle).unwrap();
    vfs.close(handle).unwrap();
}

fn production_batch(samples: Vec<ProductionPiezoSample>) -> PiezoBatch {
    PiezoBatch { samples }
}

fn production_marker_content() -> &'static [u8] {
    INCOMPLETE_MARKER_CONTENT
}

#[test]
fn injected_codec_and_byte_drift_is_detected_against_production_encoders() {
    let payload = [1_u8, 2, 3, 4];
    let simulated_block = encode_raw_block_record(0, 2_000, 500, &payload).unwrap();
    let production_block = encode_evidence_block_record(0, 2_000, 500, &payload);
    assert_eq!(
        check_parity_bytes("raw_evt3.block", &simulated_block, &production_block),
        Ok(())
    );
    let mut drifted_block = simulated_block.clone();
    drifted_block[20] ^= 0x01;
    let error =
        check_parity_bytes("raw_evt3.block", &drifted_block, &production_block).unwrap_err();
    assert_eq!(error.field, "raw_evt3.block");
    assert!(error.detail.contains("offset 20"));
    let shifted_sequence = encode_raw_block_record(1, 2_000, 500, &payload).unwrap();
    let sequence_error = check_parity_bytes(
        "raw_evt3.block.sequence",
        &shifted_sequence,
        &production_block,
    )
    .unwrap_err();
    assert_eq!(sequence_error.field, "raw_evt3.block.sequence");
    assert!(
        sequence_error
            .detail
            .contains("simulated_bytes=56 production_bytes=56")
    );

    let simulated_completion = encode_raw_completion_record(1, 4, 3_000, 0x1234_5678);
    let production_completion = encode_evidence_completion_record(CompletionMarker {
        block_count: 1,
        payload_bytes: 4,
        payload_crc32: 0x1234_5678,
        completed_unix_ns: 3_000,
    });
    assert_eq!(
        check_parity_bytes(
            "raw_evt3.completion",
            &simulated_completion,
            &production_completion
        ),
        Ok(())
    );
    let mut drifted_completion = production_completion.clone();
    drifted_completion[16] ^= 0x01;
    let completion_error = check_parity_bytes(
        "raw_evt3.completion",
        &drifted_completion,
        &production_completion,
    )
    .unwrap_err();
    assert_eq!(completion_error.field, "raw_evt3.completion");
    assert!(completion_error.detail.contains("offset 16"));

    let sim_samples = [PiezoSample {
        device_us: 100,
        raw: 7,
        host_mono_ns: 1_000_000,
    }];
    let sim_payload = encode_piezo_batch(&sim_samples).unwrap();
    let production_payload =
        encode_production_piezo_batch(&production_batch(vec![ProductionPiezoSample {
            device_us: 100,
            raw: 7,
            host_mono_ns: 1_000_000,
        }]))
        .unwrap();
    assert_eq!(
        check_parity_bytes("piezo.payload", &sim_payload, &production_payload),
        Ok(())
    );
    let drifted_samples = [PiezoSample {
        device_us: 100,
        raw: 8,
        host_mono_ns: 1_000_000,
    }];
    let drifted_payload = encode_piezo_batch(&drifted_samples).unwrap();
    let piezo_error =
        check_parity_bytes("piezo.payload", &drifted_payload, &production_payload).unwrap_err();
    assert_eq!(piezo_error.field, "piezo.payload");
    assert!(piezo_error.detail.contains("offset 28"));

    let rendered = render_settings(&Settings::default());
    assert!(validate_settings_bytes(rendered.as_bytes()).is_ok());
    let production_settings = rendered.clone().into_bytes();
    let mut drifted_settings = rendered.into_bytes();
    let offset = drifted_settings
        .iter()
        .position(|byte| *byte == b'=')
        .unwrap();
    drifted_settings[offset] = b':';
    let settings_error =
        check_parity_bytes("settings", &drifted_settings, &production_settings).unwrap_err();
    assert_eq!(settings_error.field, "settings");
    assert!(settings_error.detail.contains(&format!("offset {offset}")));
    assert!(validate_settings_bytes(&drifted_settings).is_err());
}

#[test]
fn injected_count_and_spool_byte_drift_is_detected_against_production_spool() {
    let sim_samples = [
        PiezoSample {
            device_us: 100,
            raw: 7,
            host_mono_ns: 1_000_000,
        },
        PiezoSample {
            device_us: 140,
            raw: 8,
            host_mono_ns: 1_100_000,
        },
    ];
    let mut vfs = Vfs::new(capture_sim::StorageLimits::new(1_000_000, 500_000, 64, 8)).unwrap();
    vfs.create_dir(&p("rec")).unwrap();
    vfs.sync_dir(&VfsPath::root()).unwrap();
    let recording = p("rec/session.mcap");
    let spool = capture_sim::piezo_spool_path(&recording).unwrap();
    let mut writer = PiezoSpoolWriter::create_new(&mut vfs, &recording).unwrap();
    writer.append_batch(&mut vfs, &sim_samples).unwrap();
    let receipt = writer.finish(&mut vfs).unwrap();
    let simulated_bytes = vfs.file_bytes(&spool).unwrap().to_vec();

    let tree = TempTree::new("spool-drift");
    let real_recording = tree.path("rec/session.mcap");
    fs::create_dir_all(real_recording.parent().unwrap()).unwrap();
    let real_spool = tree.path("rec/session.mcap.piezo.partial");
    let production_samples = production_batch(vec![
        ProductionPiezoSample {
            device_us: 100,
            raw: 7,
            host_mono_ns: 1_000_000,
        },
        ProductionPiezoSample {
            device_us: 140,
            raw: 8,
            host_mono_ns: 1_100_000,
        },
    ]);
    let mut production_writer =
        native_piezo::PiezoSpoolWriter::create_new(&real_recording).unwrap();
    production_writer.append(&production_samples).unwrap();
    let production_receipt = production_writer.finish().unwrap();
    let production_bytes = fs::read(&real_spool).unwrap();
    assert_eq!(
        check_parity_bytes("piezo_spool", &simulated_bytes, &production_bytes),
        Ok(())
    );
    assert_eq!(
        check_parity_u64(
            "piezo_spool.records",
            receipt.records,
            production_receipt.records
        ),
        Ok(())
    );
    let mut drifted_bytes = production_bytes.clone();
    let last = drifted_bytes.len() - 7;
    drifted_bytes[last] ^= 0x01;
    let byte_drift =
        check_parity_bytes("piezo_spool", &simulated_bytes, &drifted_bytes).unwrap_err();
    assert_eq!(byte_drift.field, "piezo_spool");
    assert!(byte_drift.detail.contains("byte mismatch at offset"));
    let count_drift = check_parity_u64(
        "piezo_spool.records",
        receipt.records + 1,
        production_receipt.records,
    )
    .unwrap_err();
    assert_eq!(count_drift.field, "piezo_spool.records");
    assert!(count_drift.detail.contains("simulated=2 production=1"));
    let payload_drift = check_parity_u64(
        "piezo_spool.payload_bytes",
        receipt.payload_bytes + 1,
        production_receipt.payload_bytes,
    )
    .unwrap_err();
    assert_eq!(payload_drift.field, "piezo_spool.payload_bytes");

    let raw_corrupt = tree.path("rec/truncated.piezo.partial");
    fs::write(
        &raw_corrupt,
        &production_bytes[..production_bytes.len() - 1],
    )
    .unwrap();
    assert!(matches!(
        native_piezo::read_spool(&raw_corrupt),
        Err(native_piezo::PiezoSpoolError::TruncatedPayload { .. })
    ));
    let sim_payload = encode_piezo_batch(&sim_samples).unwrap();
    let mut sim_corrupt = (sim_payload.len() as u32).to_le_bytes().to_vec();
    sim_corrupt.extend_from_slice(&sim_payload[..sim_payload.len() - 1]);
    let bad_vfs_path = p("truncated.piezo.partial");
    let mut corrupt_vfs =
        Vfs::new(capture_sim::StorageLimits::new(1_000_000, 500_000, 64, 8)).unwrap();
    write_durable(&mut corrupt_vfs, &bad_vfs_path, &sim_corrupt);
    assert!(capture_sim::read_piezo_spool(&corrupt_vfs, &bad_vfs_path).is_err());
    vfs.crash();
    assert_eq!(vfs.file_bytes(&spool).unwrap(), simulated_bytes.as_slice());
}

#[test]
fn injected_replay_index_count_and_crc_drift_is_detected_by_production_codec() {
    let tree = TempTree::new("index-drift");
    let source = tree.path("source.mcap");
    let report = native_replay::fixture::write_fixture(
        &source,
        &native_replay::fixture::FixtureConfig {
            events: 12,
            events_per_message: 4,
            trigger_interval_us: 5,
            start_us: 0,
            width: 32,
            height: 24,
            chunk_size_bytes: 64 * 1024,
            indexed: true,
            message_indexes: true,
            device_attachment: None,
        },
    )
    .unwrap();
    assert_eq!(report.events, 12);
    let index_path = tree.path("source.idx");
    let index_report = build_replay_index(&source, &index_path).unwrap();
    assert_eq!(index_report.event_count, report.events);
    assert_eq!(index_report.trigger_count, report.triggers);
    let index_bytes = fs::read(&index_path).unwrap();
    let summary = inspect_replay_index(&index_bytes).unwrap();
    assert_eq!(
        check_parity_bytes(
            "replay_index.magic",
            &index_bytes[..8],
            &PRODUCTION_INDEX_MAGIC[..]
        ),
        Ok(())
    );
    assert_eq!(
        check_parity_bytes(
            "replay_index.magic",
            &REPLAY_INDEX_MAGIC,
            &PRODUCTION_INDEX_MAGIC
        ),
        Ok(())
    );
    assert_eq!(
        check_parity_u64(
            "replay_index.version",
            u64::from(REPLAY_INDEX_VERSION),
            u64::from(summary.header.version)
        ),
        Ok(())
    );
    assert_eq!(
        check_parity_u64(
            "replay_index.event_count",
            index_report.event_count,
            summary.header.event_count
        ),
        Ok(())
    );
    assert_eq!(
        check_parity_u64(
            "replay_index.trigger_count",
            index_report.trigger_count,
            summary.header.trigger_count
        ),
        Ok(())
    );
    assert_eq!(
        check_parity_u64(
            "replay_index.message_count",
            index_report.message_count,
            summary.header.message_count
        ),
        Ok(())
    );
    let count_drift = check_parity_u64(
        "replay_index.event_count",
        index_report.event_count + 1,
        summary.header.event_count,
    )
    .unwrap_err();
    assert_eq!(count_drift.field, "replay_index.event_count");
    assert!(count_drift.detail.contains("simulated=13 production=12"));
    let mut drifted_magic = index_bytes[..8].to_vec();
    drifted_magic[0] ^= 0xff;
    assert!(
        check_parity_bytes(
            "replay_index.magic",
            &drifted_magic,
            &PRODUCTION_INDEX_MAGIC
        )
        .is_err()
    );
    let mut bad_crc = index_bytes.clone();
    let last = bad_crc.len() - 1;
    bad_crc[last] ^= 0xff;
    assert!(inspect_replay_index(&bad_crc).is_err());
    let mut bad_version = index_bytes.clone();
    bad_version[8..12].copy_from_slice(&99_u32.to_le_bytes());
    assert!(inspect_replay_index(&bad_version).is_err());
    let mut bad_header_len = index_bytes.clone();
    bad_header_len[12..16].copy_from_slice(&71_u32.to_le_bytes());
    assert!(inspect_replay_index(&bad_header_len).is_err());

    let sim_payload = b"index-payload";
    let sim_source_bytes =
        capture_sim::encode_mcap_artifact(&[(capture_sim::McapChannel::Events, 100, b"events")]);
    let mut vfs = Vfs::new(capture_sim::StorageLimits::new(1_000_000, 500_000, 64, 8)).unwrap();
    write_durable(&mut vfs, &p("source.mcap"), &sim_source_bytes);
    vfs.sync_dir(&VfsPath::root()).unwrap();
    let receipt = capture_sim::write_replay_index(
        &mut vfs,
        &p("source.mcap"),
        &p("source.idx"),
        sim_payload,
        |_| Ok(()),
    )
    .unwrap();
    let simulated_index = vfs.file_bytes(&p("source.idx")).unwrap().to_vec();
    let simulated_summary =
        capture_sim::validate_replay_index_path(&vfs, &p("source.idx")).unwrap();
    assert_eq!(
        check_parity_bytes(
            "replay_index.magic",
            &simulated_index[..8],
            &index_bytes[..8]
        ),
        Ok(())
    );
    assert_eq!(
        check_parity_u64(
            "replay_index.simulated_version",
            u64::from(simulated_summary.version),
            u64::from(summary.header.version)
        ),
        Ok(())
    );
    let reencoded = encode_replay_index(
        receipt.identity.size_bytes,
        &receipt.identity.digest,
        receipt.identity.revision,
        sim_payload,
    );
    assert_eq!(
        validate_replay_index(&reencoded).unwrap().payload_len,
        sim_payload.len() as u64
    );
    let mut drifted_sim = simulated_index.clone();
    drifted_sim[40] ^= 0x01;
    assert!(check_parity_bytes("replay_index.layout", &drifted_sim, &simulated_index).is_err());
    vfs.verify_invariants().unwrap();
}

#[test]
fn injected_durability_marker_and_link_drift_is_detected_by_oracle() {
    assert_eq!(
        check_parity_bytes(
            "recording_marker",
            RECORDING_MARKER_CONTENT,
            production_marker_content()
        ),
        Ok(())
    );
    let mut drifted_marker = RECORDING_MARKER_CONTENT.to_vec();
    drifted_marker[0] ^= 0x01;
    let marker_error = check_parity_bytes(
        "recording_marker",
        &drifted_marker,
        production_marker_content(),
    )
    .unwrap_err();
    assert_eq!(marker_error.field, "recording_marker");
    assert!(marker_error.detail.contains("offset 0"));

    let tree = TempTree::new("marker-drift");
    let production_path = tree.path("session.mcap");
    let recorder = NativeRecorder::start(
        &production_path,
        &NativeDeviceInfo {
            name: "marker-device".into(),
            serial: "marker-serial".into(),
            width: 16,
            height: 16,
        },
        Some(&NativeRecordingConfiguration {
            attachments: Vec::new(),
            metadata: vec![("source_kind".into(), "synthetic".into())],
        }),
    )
    .unwrap();
    let marker_path = recording_marker_path(&production_path);
    assert_eq!(fs::read(&marker_path).unwrap(), RECORDING_MARKER_CONTENT);
    assert!(!recovery_marker_path(&production_path).exists());
    recorder.finish().unwrap();
    assert!(!marker_path.exists());
    assert!(!recovery_marker_path(&production_path).exists());

    let mut vfs = Vfs::new(capture_sim::StorageLimits::new(1_000_000, 500_000, 64, 8)).unwrap();
    vfs.create_dir(&p("rec")).unwrap();
    vfs.sync_dir(&VfsPath::root()).unwrap();
    let sim_recording = p("rec/session.mcap");
    let simulated = McapRecording::create(&mut vfs, &sim_recording).unwrap();
    let marker_paths = recording_marker_paths(&sim_recording).unwrap();
    assert_eq!(
        check_parity_bytes(
            "recording_marker",
            vfs.file_bytes(&marker_paths.marker).unwrap(),
            production_marker_content()
        ),
        Ok(())
    );
    simulated.discard(&mut vfs).unwrap();
    assert!(vfs.symlink_metadata(&marker_paths.marker).is_err());

    let artifact = p("artifact.idx");
    write_durable(&mut vfs, &artifact, b"payload");
    vfs.sync_dir(&VfsPath::root()).unwrap();
    let expectation = FinalizationExpectation::new(FinalizationProtocol::ReplayIndex, &artifact);
    FinalizationOracle::verify(&vfs, &expectation).unwrap();
    vfs.crash();
    FinalizationOracle::verify(&vfs, &expectation).unwrap();

    let unsynced_dir = p("unsynced");
    vfs.create_dir(&unsynced_dir).unwrap();
    let drifted_artifact = p("unsynced/artifact.idx");
    write_durable(&mut vfs, &drifted_artifact, b"payload");
    let drifted_expectation =
        FinalizationExpectation::new(FinalizationProtocol::ReplayIndex, &drifted_artifact);
    let link_violation = FinalizationOracle::verify(&vfs, &drifted_expectation).unwrap_err();
    assert!(matches!(
        link_violation,
        FinalizationViolation::CommittedArtifactNotDurablyReachable { .. }
    ));
    vfs.crash();
    assert!(vfs.symlink_metadata(&drifted_artifact).is_err());
    assert!(matches!(
        FinalizationOracle::verify(&vfs, &drifted_expectation),
        Err(FinalizationViolation::CommittedArtifactMissing { .. })
    ));

    let marker_artifact = p("artifact.idx");
    let marker_only = p("artifact.idx.incomplete");
    write_durable(&mut vfs, &marker_only, b"effectively-incomplete-marker");
    vfs.sync_dir(&VfsPath::root()).unwrap();
    vfs.remove_file(&marker_only).unwrap();
    let marker_expectation =
        FinalizationExpectation::new(FinalizationProtocol::ReplayIndex, &marker_artifact)
            .with_marker(&marker_only);
    assert!(matches!(
        FinalizationOracle::verify(&vfs, &marker_expectation),
        Err(FinalizationViolation::MarkerStillPresent { .. })
    ));
    vfs.sync_dir(&VfsPath::root()).unwrap();
    FinalizationOracle::verify(&vfs, &marker_expectation).unwrap();
    vfs.verify_invariants().unwrap();
}
