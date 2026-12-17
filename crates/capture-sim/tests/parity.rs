use std::collections::BTreeSet;
use std::env;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use capture_sim::{
    AppendOpen, ArtifactViolation, ClipLimits, ClipMode, ClipRequest, FinalizationErrorKind,
    MCAP_MAGIC, McapChannel, McapRecording, OutputHash, PiezoSample, PiezoSpoolWriter,
    RECORDING_MARKER_CONTENT, RawEvt3Recording, RrdOpen, RunOutcome, ScenarioId, ScenarioPlan,
    SettingsDocument, SettingsStore, SimSeed, SourceIdentity, StorageError, StorageLimits, Vfs,
    VfsPath, clip_temporary_path, crc32, encode_mcap_artifact, encode_mcap_footer,
    encode_mcap_header, encode_mcap_record, encode_piezo_batch, encode_raw_block_record,
    encode_raw_completion_record, encode_raw_header, encode_replay_index, encode_rrd_artifact,
    export_clip, piezo_spool_path, read_piezo_spool, recording_marker_paths, run_scenario,
    settings_temp_path, validate_mcap_artifact, validate_mcap_path, validate_piezo_payload,
    validate_raw_evidence, validate_raw_path, validate_replay_index, validate_replay_index_path,
    validate_rrd_artifact, validate_rrd_path, write_replay_index, write_rrd_artifact,
};
use native_replay::replay_protocol::{self as protocol};
use native_stream_types::{
    PiezoBatch, PiezoSample as ProductionPiezoSample, decode_piezo_batch,
    encode_piezo_batch as encode_production_piezo_batch, mcap_contract,
};
use sha2::{Digest, Sha256};

static NEXT_TREE: AtomicU64 = AtomicU64::new(1);

struct TempTree {
    root: PathBuf,
}

impl TempTree {
    fn new(label: &str) -> Self {
        let id = NEXT_TREE.fetch_add(1, Ordering::Relaxed);
        let root = env::temp_dir().join(format!(
            "capture-sim-parity-{}-{id}-{label}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        Self { root }
    }

    fn resolve(&self, path: &VfsPath) -> PathBuf {
        let mut resolved = self.root.clone();
        for component in path.as_str().split('/') {
            if !component.is_empty() {
                resolved.push(component);
            }
        }
        resolved
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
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
    real: &[u8],
) -> Result<(), ParityDrift> {
    if simulated == real {
        return Ok(());
    }
    let mismatch = simulated
        .iter()
        .zip(real)
        .position(|(left, right)| left != right)
        .unwrap_or_else(|| simulated.len().min(real.len()));
    Err(ParityDrift {
        field,
        detail: format!(
            "byte mismatch at offset {mismatch}: simulated_bytes={} real_bytes={}",
            simulated.len(),
            real.len()
        ),
    })
}

fn check_parity_u64(field: &'static str, simulated: u64, real: u64) -> Result<(), ParityDrift> {
    if simulated == real {
        return Ok(());
    }
    Err(ParityDrift {
        field,
        detail: format!("simulated={simulated} real={real}"),
    })
}

fn check_source_identity(expected: &SourceIdentity, real_bytes: &[u8]) -> Result<(), ParityDrift> {
    let actual_size = real_bytes.len() as u64;
    if actual_size != expected.size_bytes {
        return Err(ParityDrift {
            field: "source_identity.size_bytes",
            detail: format!("expected={} actual={actual_size}", expected.size_bytes),
        });
    }
    let actual_digest = OutputHash::from_hex(&sha256_hex(real_bytes)).unwrap();
    if actual_digest != expected.digest {
        return Err(ParityDrift {
            field: "source_identity.digest",
            detail: format!(
                "expected={} actual={}",
                expected.digest.to_hex(),
                actual_digest.to_hex()
            ),
        });
    }
    Ok(())
}

fn p(input: &str) -> VfsPath {
    VfsPath::parse(input).unwrap()
}

fn fresh_vfs() -> Vfs {
    Vfs::new(StorageLimits::new(
        8 * 1024 * 1024,
        4 * 1024 * 1024,
        256,
        64,
    ))
    .unwrap()
}

fn vfs_write_durable(vfs: &mut Vfs, path: &VfsPath, bytes: &[u8]) {
    let handle = vfs.create_new_file(path).unwrap();
    vfs.write_all(handle, bytes).unwrap();
    vfs.flush(handle).unwrap();
    vfs.sync_file(handle).unwrap();
    vfs.close(handle).unwrap();
}

fn real_write_new_file(path: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut output = String::with_capacity(64);
    for byte in digest {
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn real_write_mcap_recording(
    tree: &TempTree,
    vfs_path: &VfsPath,
    records: &[(McapChannel, u64, &[u8])],
) -> (Vec<u8>, Vec<u8>) {
    let real_path = tree.resolve(vfs_path);
    let marker_paths = recording_marker_paths(vfs_path).unwrap();
    let real_marker = tree.resolve(&marker_paths.marker);
    let real_recovery = tree.resolve(&marker_paths.recovery);
    real_write_new_file(&real_marker, RECORDING_MARKER_CONTENT).unwrap();
    let marker_bytes = fs::read(&real_marker).unwrap();
    if let Some(parent) = real_path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&real_path)
        .unwrap();
    file.write_all(&encode_mcap_header()).unwrap();
    for (channel, log_time_ns, payload) in records {
        let record = encode_mcap_record(*channel, *log_time_ns, payload).unwrap();
        file.write_all(&record).unwrap();
    }
    file.write_all(&encode_mcap_footer()).unwrap();
    file.sync_all().unwrap();
    drop(file);
    fs::remove_file(&real_marker).unwrap();
    assert!(!real_marker.exists());
    assert!(!real_recovery.exists());
    (fs::read(&real_path).unwrap(), marker_bytes)
}

#[test]
fn every_scenario_plan_round_trips_with_stable_config_hash() {
    for &scenario in ScenarioId::ALL {
        let plan = ScenarioPlan::default_for(scenario);
        plan.validate().unwrap();
        assert_eq!(ScenarioId::parse(scenario.name()).unwrap(), scenario);
        let canonical = plan.canonical_json().unwrap();
        let parsed = ScenarioPlan::from_json_str(&canonical).unwrap();
        assert_eq!(parsed, plan);
        assert_eq!(parsed.config_hash().unwrap(), plan.config_hash().unwrap());
        assert!(canonical.contains(&format!("\"scenario\":\"{}\"", scenario.name())));
    }
}

#[test]
fn parity_harness_detects_injected_drift() {
    let bytes = [1_u8, 2, 3, 4];
    assert_eq!(check_parity_bytes("artifact", &bytes, &bytes), Ok(()));
    let mut drifted = bytes;
    drifted[2] ^= 0x01;
    let error = check_parity_bytes("artifact", &drifted, &bytes).unwrap_err();
    assert_eq!(error.field, "artifact");
    assert!(error.detail.contains("offset 2"));
    assert!(error.detail.contains("simulated_bytes=4 real_bytes=4"));
    let length_error = check_parity_bytes("artifact", &bytes[..3], &bytes).unwrap_err();
    assert!(length_error.detail.contains("offset 3"));
    assert_eq!(check_parity_u64("count", 7, 7), Ok(()));
    let count_error = check_parity_u64("count", 7, 8).unwrap_err();
    assert_eq!(count_error.field, "count");
    assert!(count_error.detail.contains("simulated=7 real=8"));
}

#[test]
fn mcap_channels_artifacts_and_recording_match_production_contract_and_real_files() {
    let contract = [
        (McapChannel::Events, mcap_contract::EVENT_CHANNEL),
        (McapChannel::Triggers, mcap_contract::TRIGGER_CHANNEL),
        (McapChannel::Rates, mcap_contract::RATE_CHANNEL),
        (McapChannel::Frames, mcap_contract::FRAME_CHANNEL),
        (McapChannel::Piezo, mcap_contract::PIEZO_CHANNEL),
    ];
    assert_eq!(contract.len(), McapChannel::ALL.len());
    for (channel, production) in contract {
        assert!(McapChannel::ALL.contains(&channel));
        assert_eq!(channel.topic(), production.topic);
        assert_eq!(channel.schema_name(), production.schema_name);
    }
    let simulated_topics = McapChannel::ALL
        .iter()
        .map(|channel| channel.topic())
        .collect::<BTreeSet<_>>();
    let production_topics = mcap_contract::CHANNELS
        .iter()
        .map(|channel| channel.topic)
        .collect::<BTreeSet<_>>();
    assert_eq!(simulated_topics, production_topics);

    let payloads: [&[u8]; 5] = [b"events", b"triggers", b"rates", b"frames", b"piezo"];
    let records = McapChannel::ALL
        .iter()
        .copied()
        .zip(payloads)
        .enumerate()
        .map(|(index, (channel, payload))| (channel, 1_000 + index as u64, payload))
        .collect::<Vec<_>>();
    let artifact = encode_mcap_artifact(&records);
    assert_eq!(&artifact[..8], &MCAP_MAGIC[..]);
    let summary = validate_mcap_artifact(&artifact).unwrap();
    assert_eq!(summary.records, records.len() as u64);
    assert_eq!(
        summary.payload_bytes,
        records
            .iter()
            .map(|(_, _, payload)| payload.len() as u64)
            .sum::<u64>()
    );
    assert_eq!(summary.file_bytes, artifact.len() as u64);

    let mut vfs = fresh_vfs();
    vfs.create_dir(&p("out")).unwrap();
    vfs.sync_dir(&VfsPath::root()).unwrap();
    let artifact_path = p("out/artifact.mcap");
    vfs_write_durable(&mut vfs, &artifact_path, &artifact);
    let tree = TempTree::new("mcap");
    let real_artifact_path = tree.resolve(&artifact_path);
    real_write_new_file(&real_artifact_path, &artifact).unwrap();
    let disk_artifact = fs::read(&real_artifact_path).unwrap();
    assert_eq!(
        check_parity_bytes("mcap_artifact", &artifact, &disk_artifact),
        Ok(())
    );
    assert_eq!(
        validate_mcap_path(&vfs, &artifact_path).unwrap(),
        validate_mcap_artifact(&disk_artifact).unwrap()
    );
    assert_eq!(
        vfs.metadata(&artifact_path).unwrap().size_bytes,
        disk_artifact.len() as u64
    );

    let recording_path = p("out/session.mcap");
    let mut recording = McapRecording::create(&mut vfs, &recording_path).unwrap();
    let marker_paths = recording_marker_paths(&recording_path).unwrap();
    let marker_bytes = vfs.file_bytes(&marker_paths.marker).unwrap().to_vec();
    assert_eq!(marker_bytes, RECORDING_MARKER_CONTENT);
    assert!(marker_bytes.starts_with(b"speckle-native-completion-v1"));
    for (channel, log_time_ns, payload) in &records {
        recording
            .append_record(&mut vfs, *channel, *log_time_ns, payload)
            .unwrap();
    }
    let receipt = recording.finalize(&mut vfs, 12_345).unwrap();
    assert!(vfs.symlink_metadata(&marker_paths.marker).is_err());
    assert!(vfs.symlink_metadata(&marker_paths.recovery).is_err());
    assert_eq!(receipt.records, records.len() as u64);
    assert_eq!(
        receipt.payload_bytes,
        records
            .iter()
            .map(|(_, _, payload)| payload.len() as u64)
            .sum::<u64>()
    );
    let virtual_recording = vfs.file_bytes(&recording_path).unwrap().to_vec();
    let tree = TempTree::new("mcap-recording");
    let (real_recording, real_marker_bytes) =
        real_write_mcap_recording(&tree, &recording_path, &records);
    assert_eq!(real_marker_bytes, marker_bytes);
    assert_eq!(
        check_parity_bytes("mcap_recording", &virtual_recording, &real_recording),
        Ok(())
    );
    assert_eq!(
        check_parity_u64(
            "mcap_recording.bytes_written",
            receipt.bytes_written,
            real_recording.len() as u64
        ),
        Ok(())
    );
    let real_summary = validate_mcap_artifact(&real_recording).unwrap();
    assert_eq!(
        check_parity_u64(
            "mcap_recording.records",
            receipt.records,
            real_summary.records
        ),
        Ok(())
    );
    assert_eq!(
        check_parity_u64(
            "mcap_recording.payload_bytes",
            receipt.payload_bytes,
            real_summary.payload_bytes
        ),
        Ok(())
    );
    vfs.verify_invariants().unwrap();
}

#[test]
fn typed_storage_error_parity_for_missing_and_colliding_paths() {
    let mut vfs = fresh_vfs();
    let missing = p("missing.mcap");
    let missing_error = validate_mcap_path(&vfs, &missing).unwrap_err();
    assert!(matches!(
        missing_error.kind,
        FinalizationErrorKind::StorageFailure
    ));
    assert!(matches!(
        &missing_error.cause,
        Some(StorageError::NotFound { .. })
    ));
    let tree = TempTree::new("storage-errors");
    let real_missing = tree.resolve(&missing);
    assert_eq!(
        fs::read(&real_missing).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );

    let mcap_path = p("existing.mcap");
    let mcap_bytes = encode_mcap_artifact(&[(McapChannel::Events, 1, b"existing")]);
    vfs_write_durable(&mut vfs, &mcap_path, &mcap_bytes);
    let mcap_error = McapRecording::create(&mut vfs, &mcap_path)
        .err()
        .expect("existing destination");
    assert!(matches!(
        mcap_error.kind,
        FinalizationErrorKind::DestinationExists
    ));
    assert_eq!(vfs.file_bytes(&mcap_path).unwrap(), mcap_bytes.as_slice());
    let real_mcap_path = tree.resolve(&mcap_path);
    real_write_new_file(&real_mcap_path, &mcap_bytes).unwrap();
    let real_mcap_error = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&real_mcap_path)
        .unwrap_err();
    assert_eq!(real_mcap_error.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(&real_mcap_path).unwrap(), mcap_bytes);

    let rrd_path = p("existing.rrd");
    let rrd_bytes = encode_rrd_artifact(b"rrd");
    vfs_write_durable(&mut vfs, &rrd_path, &rrd_bytes);
    let rrd_error =
        write_rrd_artifact(&mut vfs, &rrd_path, b"other", RrdOpen::CreateNew).unwrap_err();
    assert!(matches!(
        rrd_error.kind,
        FinalizationErrorKind::DestinationExists
    ));
    assert_eq!(vfs.file_bytes(&rrd_path).unwrap(), rrd_bytes.as_slice());
    let real_rrd_path = tree.resolve(&rrd_path);
    real_write_new_file(&real_rrd_path, &rrd_bytes).unwrap();
    let real_rrd_error = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&real_rrd_path)
        .unwrap_err();
    assert_eq!(real_rrd_error.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(&real_rrd_path).unwrap(), rrd_bytes);
}

#[test]
fn raw_evt3_recording_parity_preserves_blocks_counts_and_completion_bytes() {
    let mut vfs = fresh_vfs();
    vfs.create_dir(&p("rec")).unwrap();
    vfs.sync_dir(&VfsPath::root()).unwrap();
    let recording_path = p("rec/trial.mcap");
    let mut recording =
        RawEvt3Recording::create(&mut vfs, &recording_path, 1_000, 1_280, 720).unwrap();
    let raw_path = recording.path().clone();
    assert_eq!(raw_path, p("rec/trial.evt3"));
    let blocks: [&[u8]; 2] = [&[1, 2, 3, 4], &[5, 6]];
    assert_eq!(
        recording
            .admit_block(&mut vfs, 2_000, 500, blocks[0])
            .unwrap(),
        0
    );
    assert_eq!(
        recording
            .admit_block(&mut vfs, 2_001, 600, blocks[1])
            .unwrap(),
        1
    );
    let receipt = recording.finish(&mut vfs, 3_000).unwrap();
    let virtual_bytes = vfs.file_bytes(&raw_path).unwrap().to_vec();
    let summary = validate_raw_path(&vfs, &raw_path).unwrap();
    assert_eq!(receipt.blocks_written, 2);
    assert_eq!(receipt.payload_bytes, 6);
    assert_eq!(receipt.marker.block_count, 2);
    assert_eq!(receipt.marker.payload_bytes, 6);
    assert_eq!(receipt.marker.completed_unix_ns, 3_000);
    assert_eq!(summary.blocks, 2);
    assert_eq!(summary.payload_bytes, 6);
    assert_eq!(summary.completed_unix_ns, 3_000);
    let payload_crc = crc32(&[1, 2, 3, 4, 5, 6]);
    assert_eq!(receipt.marker.payload_crc32, payload_crc);
    assert_eq!(summary.payload_crc32, payload_crc);

    let tree = TempTree::new("raw-evt3");
    let real_path = tree.resolve(&raw_path);
    let mut real_bytes = encode_raw_header(1_000, [0x5a; 16], 1_280, 720);
    real_bytes.extend_from_slice(&encode_raw_block_record(0, 2_000, 500, blocks[0]).unwrap());
    real_bytes.extend_from_slice(&encode_raw_block_record(1, 2_001, 600, blocks[1]).unwrap());
    real_bytes.extend_from_slice(&encode_raw_completion_record(2, 6, 3_000, payload_crc));
    real_write_new_file(&real_path, &real_bytes).unwrap();
    let disk_bytes = fs::read(&real_path).unwrap();
    assert_eq!(
        check_parity_bytes(
            "raw_evt3.header_prefix",
            &virtual_bytes[..36],
            &disk_bytes[..36]
        ),
        Ok(())
    );
    assert_eq!(
        check_parity_bytes(
            "raw_evt3.records_and_completion",
            &virtual_bytes[64..],
            &disk_bytes[64..]
        ),
        Ok(())
    );
    assert_eq!(
        check_parity_u64(
            "raw_evt3.file_bytes",
            summary.file_bytes,
            disk_bytes.len() as u64
        ),
        Ok(())
    );
    let real_summary = validate_raw_evidence(&disk_bytes).unwrap();
    assert_eq!(real_summary, summary);
    assert_eq!(receipt.marker.block_count, real_summary.blocks);
    assert_eq!(receipt.marker.payload_bytes, real_summary.payload_bytes);
    assert_eq!(
        receipt.marker.completed_unix_ns,
        real_summary.completed_unix_ns
    );
    assert_eq!(receipt.marker.payload_crc32, real_summary.payload_crc32);
    vfs.verify_invariants().unwrap();
}

#[test]
fn piezo_codec_matches_production_codec_and_spool_parity_with_real_file() {
    let batch_a = [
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
    let batch_b = [PiezoSample {
        device_us: 240,
        raw: 9,
        host_mono_ns: 1_240_000,
    }];
    let sim_payload_a = encode_piezo_batch(&batch_a).unwrap();
    let sim_payload_b = encode_piezo_batch(&batch_b).unwrap();
    let production_a = PiezoBatch {
        samples: batch_a
            .iter()
            .map(|sample| ProductionPiezoSample {
                device_us: sample.device_us,
                raw: sample.raw,
                host_mono_ns: sample.host_mono_ns,
            })
            .collect(),
    };
    let production_b = PiezoBatch {
        samples: batch_b
            .iter()
            .map(|sample| ProductionPiezoSample {
                device_us: sample.device_us,
                raw: sample.raw,
                host_mono_ns: sample.host_mono_ns,
            })
            .collect(),
    };
    let production_payload_a = encode_production_piezo_batch(&production_a).unwrap();
    let production_payload_b = encode_production_piezo_batch(&production_b).unwrap();
    assert_eq!(
        check_parity_bytes("piezo_payload_a", &sim_payload_a, &production_payload_a),
        Ok(())
    );
    assert_eq!(
        check_parity_bytes("piezo_payload_b", &sim_payload_b, &production_payload_b),
        Ok(())
    );
    let decoded = decode_piezo_batch(&sim_payload_a).unwrap();
    assert_eq!(decoded.samples.len(), batch_a.len());
    assert_eq!(decoded.samples, production_a.samples);
    assert_eq!(validate_piezo_payload(&sim_payload_a).unwrap(), 2);

    let mut vfs = fresh_vfs();
    vfs.create_dir(&p("rec")).unwrap();
    vfs.sync_dir(&VfsPath::root()).unwrap();
    let recording_path = p("rec/session.mcap");
    let spool = piezo_spool_path(&recording_path).unwrap();
    assert_eq!(spool, p("rec/session.mcap.piezo.partial"));
    let mut writer = PiezoSpoolWriter::create_new(&mut vfs, &recording_path).unwrap();
    writer.append_batch(&mut vfs, &batch_a).unwrap();
    writer.append_batch(&mut vfs, &batch_b).unwrap();
    let receipt = writer.finish(&mut vfs).unwrap();
    let virtual_bytes = vfs.file_bytes(&spool).unwrap().to_vec();
    let summary = read_piezo_spool(&vfs, &spool).unwrap();
    assert_eq!(receipt.path, spool);
    assert_eq!(summary.path, spool);
    let tree = TempTree::new("piezo-spool");
    let real_spool = tree.resolve(&spool);
    let mut real_bytes = Vec::new();
    for payload in [&production_payload_a, &production_payload_b] {
        real_bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        real_bytes.extend_from_slice(payload);
    }
    real_write_new_file(&real_spool, &real_bytes).unwrap();
    let disk_bytes = fs::read(&real_spool).unwrap();
    assert_eq!(
        check_parity_bytes("piezo_spool", &virtual_bytes, &disk_bytes),
        Ok(())
    );
    assert_eq!(
        check_parity_u64("piezo_spool.records", receipt.records, 2),
        Ok(())
    );
    assert_eq!(
        check_parity_u64(
            "piezo_spool.payload_bytes",
            receipt.payload_bytes,
            (sim_payload_a.len() + sim_payload_b.len()) as u64
        ),
        Ok(())
    );
    assert_eq!(
        check_parity_u64("piezo_spool.summary.records", summary.records, 2),
        Ok(())
    );
    assert_eq!(
        check_parity_u64(
            "piezo_spool.summary.payload_bytes",
            summary.payload_bytes,
            (sim_payload_a.len() + sim_payload_b.len()) as u64
        ),
        Ok(())
    );
    assert_eq!(
        check_parity_u64(
            "piezo_spool.summary.file_bytes",
            summary.file_bytes,
            disk_bytes.len() as u64
        ),
        Ok(())
    );

    let truncated = &sim_payload_a[..sim_payload_a.len() - 1];
    assert!(decode_piezo_batch(truncated).is_err());
    let mut corrupt_vfs = fresh_vfs();
    let corrupt_path = p("corrupt.piezo.partial");
    let mut corrupt_file = (sim_payload_a.len() as u32).to_le_bytes().to_vec();
    corrupt_file.extend_from_slice(truncated);
    vfs_write_durable(&mut corrupt_vfs, &corrupt_path, &corrupt_file);
    let error = read_piezo_spool(&corrupt_vfs, &corrupt_path).unwrap_err();
    assert!(matches!(
        error.kind,
        FinalizationErrorKind::Validation(ArtifactViolation::PiezoSpoolTruncatedPayload { .. })
    ));
    vfs.verify_invariants().unwrap();
}

#[test]
fn rrd_artifact_parity_between_virtual_writer_and_real_file() {
    let payload = b"rrd-payload-0123456789";
    let mut vfs = fresh_vfs();
    vfs.create_dir(&p("out")).unwrap();
    vfs.sync_dir(&VfsPath::root()).unwrap();
    let path = p("out/final.rrd");
    let receipt = write_rrd_artifact(&mut vfs, &path, payload, RrdOpen::CreateNew).unwrap();
    let virtual_bytes = vfs.file_bytes(&path).unwrap().to_vec();
    let real_bytes = encode_rrd_artifact(payload);
    let tree = TempTree::new("rrd");
    let real_path = tree.resolve(&path);
    real_write_new_file(&real_path, &real_bytes).unwrap();
    let disk_bytes = fs::read(&real_path).unwrap();
    assert_eq!(
        check_parity_bytes("rrd_artifact", &virtual_bytes, &disk_bytes),
        Ok(())
    );
    let budget = disk_bytes.len() as u64 + 1;
    let simulated_summary = validate_rrd_path(&vfs, &path, budget).unwrap();
    let real_summary = validate_rrd_artifact(&disk_bytes, budget).unwrap();
    assert_eq!(simulated_summary, real_summary);
    assert_eq!(simulated_summary.payload_bytes, payload.len() as u64);
    assert_eq!(
        check_parity_u64(
            "rrd.payload_bytes",
            receipt.payload_bytes,
            real_summary.payload_bytes
        ),
        Ok(())
    );
    assert_eq!(
        check_parity_u64(
            "rrd.file_bytes",
            receipt.file_bytes,
            disk_bytes.len() as u64
        ),
        Ok(())
    );
    assert_eq!(
        check_parity_u64(
            "rrd.payload_crc32",
            u64::from(receipt.payload_crc32),
            u64::from(real_summary.payload_crc32)
        ),
        Ok(())
    );
    assert_eq!(receipt.path, path);
    let mut drifted = disk_bytes.clone();
    drifted[10] ^= 0x01;
    assert!(validate_rrd_artifact(&drifted, budget).is_err());
    assert_eq!(
        check_parity_bytes("rrd_artifact_drift", &virtual_bytes, &drifted)
            .unwrap_err()
            .field,
        "rrd_artifact_drift"
    );
    vfs.verify_invariants().unwrap();
}

#[test]
fn settings_atomic_save_parity_with_real_temp_and_rename() {
    let mut vfs = fresh_vfs();
    let path = p("settings.conf");
    let mut store = SettingsStore::new(&path, 7);
    let first = SettingsDocument::parse(b"output_dir=/tmp/events\naccumulation_ms=50\n").unwrap();
    let receipt = store.save(&mut vfs, &first).unwrap();
    let temp = settings_temp_path(&path, 7, 0).unwrap();
    assert_eq!(receipt.temporary, temp);
    assert_eq!(receipt.bytes_written, first.bytes().len() as u64);
    assert!(vfs.symlink_metadata(&receipt.temporary).is_err());
    let virtual_bytes = vfs.file_bytes(&path).unwrap().to_vec();
    let tree = TempTree::new("settings");
    let real_path = tree.resolve(&path);
    let real_temp = tree.resolve(&receipt.temporary);
    real_write_new_file(&real_temp, first.bytes()).unwrap();
    fs::rename(&real_temp, &real_path).unwrap();
    assert!(!real_temp.exists());
    let disk_bytes = fs::read(&real_path).unwrap();
    assert_eq!(
        check_parity_bytes("settings", &virtual_bytes, &disk_bytes),
        Ok(())
    );
    assert_eq!(disk_bytes.as_slice(), first.bytes());
    assert_eq!(
        check_parity_u64(
            "settings.bytes_written",
            receipt.bytes_written,
            disk_bytes.len() as u64
        ),
        Ok(())
    );

    let second = SettingsDocument::parse(b"output_dir=/tmp/second\naccumulation_ms=25\n").unwrap();
    let receipt_two = store.save(&mut vfs, &second).unwrap();
    let temp_two = settings_temp_path(&path, 7, 1).unwrap();
    assert_eq!(receipt_two.temporary, temp_two);
    assert!(vfs.symlink_metadata(&receipt_two.temporary).is_err());
    let real_temp_two = tree.resolve(&receipt_two.temporary);
    real_write_new_file(&real_temp_two, second.bytes()).unwrap();
    fs::rename(&real_temp_two, &real_path).unwrap();
    assert!(!real_temp_two.exists());
    assert_eq!(vfs.file_bytes(&path).unwrap(), second.bytes());
    assert_eq!(fs::read(&real_path).unwrap().as_slice(), second.bytes());
    let loaded = store.load(&vfs).unwrap().unwrap();
    assert_eq!(loaded.bytes(), second.bytes());
    vfs.verify_invariants().unwrap();
}

#[test]
fn clip_export_parity_with_real_temp_hardlink_publication_and_collision() {
    let source_bytes = encode_mcap_artifact(&[(McapChannel::Events, 100, b"source-events")]);
    let clip_bytes = b"clip-payload-bytes";
    let mut vfs = fresh_vfs();
    vfs.create_dir(&p("clips")).unwrap();
    vfs.sync_dir(&VfsPath::root()).unwrap();
    let source = p("clips/source.mcap");
    vfs_write_durable(&mut vfs, &source, &source_bytes);
    let output = p("clips/out.mcap");
    let temporary = clip_temporary_path(&output, 42, 7).unwrap();
    assert_eq!(temporary, p("clips/.out.mcap.42.7.partial"));
    let request = ClipRequest {
        start_us: 0,
        end_us_exclusive: 100,
        mode: ClipMode::OriginalEvents,
        filter_count: 0,
        decoded_sensor_bytes: source_bytes.len() as u64,
        output_payload_bytes: clip_bytes.len() as u64,
        limits: ClipLimits::default(),
    };
    let receipt = export_clip(
        &mut vfs,
        &source,
        &output,
        &temporary,
        &request,
        clip_bytes,
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(receipt.bytes_written, clip_bytes.len() as u64);
    assert_eq!(vfs.file_bytes(&output).unwrap(), clip_bytes);
    assert!(vfs.symlink_metadata(&temporary).is_err());
    let virtual_bytes = vfs.file_bytes(&output).unwrap().to_vec();

    let tree = TempTree::new("clip");
    let real_source = tree.resolve(&source);
    real_write_new_file(&real_source, &source_bytes).unwrap();
    let real_output = tree.resolve(&output);
    let real_temp = tree.resolve(&temporary);
    real_write_new_file(&real_temp, clip_bytes).unwrap();
    fs::hard_link(&real_temp, &real_output).unwrap();
    fs::remove_file(&real_temp).unwrap();
    assert!(!real_temp.exists());
    let disk_bytes = fs::read(&real_output).unwrap();
    assert_eq!(
        check_parity_bytes("clip_export", &virtual_bytes, &disk_bytes),
        Ok(())
    );
    assert_eq!(
        check_parity_u64(
            "clip_export.bytes_written",
            receipt.bytes_written,
            disk_bytes.len() as u64
        ),
        Ok(())
    );

    let existing = p("clips/existing.mcap");
    vfs_write_durable(&mut vfs, &existing, b"known-good");
    let temp_existing = clip_temporary_path(&existing, 42, 8).unwrap();
    let error = export_clip(
        &mut vfs,
        &source,
        &existing,
        &temp_existing,
        &request,
        clip_bytes,
        |_| Ok(()),
    )
    .unwrap_err();
    assert!(matches!(
        error.kind,
        FinalizationErrorKind::DestinationExists
    ));
    assert_eq!(vfs.file_bytes(&existing).unwrap(), b"known-good");
    assert!(vfs.symlink_metadata(&temp_existing).is_err());

    let real_existing = tree.resolve(&existing);
    real_write_new_file(&real_existing, b"known-good").unwrap();
    let real_temp_existing = tree.resolve(&temp_existing);
    real_write_new_file(&real_temp_existing, clip_bytes).unwrap();
    let io_error = fs::hard_link(&real_temp_existing, &real_existing).unwrap_err();
    assert_eq!(io_error.kind(), std::io::ErrorKind::AlreadyExists);
    fs::remove_file(&real_temp_existing).unwrap();
    assert_eq!(fs::read(&real_existing).unwrap().as_slice(), b"known-good");
    vfs.verify_invariants().unwrap();
}

#[test]
fn replay_index_identity_and_source_mutation_parity_with_real_files() {
    let source_bytes = encode_mcap_artifact(&[(McapChannel::Events, 200, b"index-source")]);
    let payload = b"index-payload";
    let mut vfs = fresh_vfs();
    vfs.create_dir(&p("idx")).unwrap();
    vfs.sync_dir(&VfsPath::root()).unwrap();
    let source = p("idx/source.mcap");
    vfs_write_durable(&mut vfs, &source, &source_bytes);
    let output = p("idx/source.idx");
    let receipt = write_replay_index(&mut vfs, &source, &output, payload, |_| Ok(())).unwrap();
    let virtual_index = vfs.file_bytes(&output).unwrap().to_vec();
    let summary = validate_replay_index_path(&vfs, &output).unwrap();
    assert_eq!(summary.payload_len, payload.len() as u64);
    assert_eq!(summary.source_size, source_bytes.len() as u64);
    assert_eq!(summary.source_digest, receipt.identity.digest);
    let digest = OutputHash::from_hex(&sha256_hex(&source_bytes)).unwrap();
    assert_eq!(summary.source_digest, digest);

    let tree = TempTree::new("replay-index");
    let real_source = tree.resolve(&source);
    real_write_new_file(&real_source, &source_bytes).unwrap();
    let real_source_bytes = fs::read(&real_source).unwrap();
    assert_eq!(
        check_source_identity(&receipt.identity, &real_source_bytes),
        Ok(())
    );
    let real_index_bytes = encode_replay_index(
        real_source_bytes.len() as u64,
        &receipt.identity.digest,
        receipt.identity.revision,
        payload,
    );
    let real_output = tree.resolve(&output);
    real_write_new_file(&real_output, &real_index_bytes).unwrap();
    let disk_index = fs::read(&real_output).unwrap();
    assert_eq!(
        check_parity_bytes("replay_index", &virtual_index, &disk_index),
        Ok(())
    );
    let real_summary = validate_replay_index(&disk_index).unwrap();
    assert_eq!(summary, real_summary);

    let mutated_source = p("idx/mutated.mcap");
    vfs_write_durable(&mut vfs, &mutated_source, &source_bytes);
    let mutated_output = p("idx/mutated.idx");
    let mutation_error =
        write_replay_index(&mut vfs, &mutated_source, &mutated_output, payload, |vfs| {
            let handle = vfs
                .open_append_file(&mutated_source, AppendOpen::Existing)
                .unwrap();
            vfs.write_all(handle, b"mutation").unwrap();
            vfs.flush(handle).unwrap();
            vfs.sync_file(handle).unwrap();
            vfs.close(handle).unwrap();
            Ok(())
        })
        .unwrap_err();
    assert!(matches!(
        mutation_error.kind,
        FinalizationErrorKind::SourceChanged { .. }
    ));
    assert!(vfs.symlink_metadata(&mutated_output).is_err());

    let real_mutated = tree.resolve(&mutated_source);
    real_write_new_file(&real_mutated, &source_bytes).unwrap();
    assert_eq!(
        check_source_identity(&receipt.identity, &fs::read(&real_mutated).unwrap()),
        Ok(())
    );
    let mut real_bytes = fs::read(&real_mutated).unwrap();
    real_bytes[0] ^= 0x01;
    fs::write(&real_mutated, &real_bytes).unwrap();
    let drift =
        check_source_identity(&receipt.identity, &fs::read(&real_mutated).unwrap()).unwrap_err();
    assert_eq!(drift.field, "source_identity.digest");
    vfs.verify_invariants().unwrap();
}

#[test]
fn production_replay_protocol_codecs_align_with_simulated_decode_faults() {
    let command_kinds = [
        protocol::CommandKind::StartRecording,
        protocol::CommandKind::StopRecording,
        protocol::CommandKind::PausePreview,
        protocol::CommandKind::ResumePreview,
        protocol::CommandKind::Shutdown,
        protocol::CommandKind::EnableRerun,
        protocol::CommandKind::DisableRerun,
        protocol::CommandKind::StartHotPixelBaseline,
        protocol::CommandKind::StopHotPixelBaseline,
        protocol::CommandKind::ReconnectPiezo,
    ];
    for kind in command_kinds {
        let path = if kind == protocol::CommandKind::StartRecording {
            "/sim/recording.mcap"
        } else {
            ""
        };
        let packet = protocol::encode_command_with_path(kind.wire_kind(), path, 0).unwrap();
        let decoded = protocol::decode_control(&packet).unwrap();
        match decoded {
            protocol::ControlMessage::Command(command) => {
                assert_eq!(command.kind, kind);
                assert_eq!(command.path, path);
                assert_eq!(command.accumulation_ms, 0);
            }
            other => panic!("unexpected control message: {other:?}"),
        }
    }

    let filter = event_filters::FilterSpec::Polarity {
        include_on: true,
        include_off: false,
    };
    let operations = [
        protocol::ReplayOperation::SetPlayback { playing: true },
        protocol::ReplayOperation::SetRate { rate: 2.0 },
        protocol::ReplayOperation::Seek {
            sensor_time_us: 10_000,
        },
        protocol::ReplayOperation::SetRange {
            start_us: 0,
            end_us_exclusive: 50_000,
        },
        protocol::ReplayOperation::SetFilters {
            filters: vec![filter],
            preserve_original_events: true,
        },
        protocol::ReplayOperation::ExportClip {
            start_us: 0,
            end_us_exclusive: 100_000,
            clip_mode: protocol::wire::ClipExportMode::OriginalEvents,
            output_path: Some("/sim/clip.mcap".to_owned()),
            filters: Vec::new(),
        },
        protocol::ReplayOperation::RelocateSource,
    ];
    for operation in operations {
        let command = protocol::ReplayCommand {
            generation: 7,
            request_id: 11,
            source_generation: 7,
            input_path: Some("/sim/source.mcap".to_owned()),
            operation,
        };
        let packet = protocol::encode_replay_command(&command).unwrap();
        assert_eq!(
            protocol::decode_control(&packet).unwrap(),
            protocol::ControlMessage::Replay(command)
        );
    }

    let mut malformed = 16_u32.to_le_bytes().to_vec();
    malformed.extend_from_slice(&[0_u8; 16]);
    let mut truncated = 20_u32.to_le_bytes().to_vec();
    truncated.extend_from_slice(&[0_u8; 8]);
    let mut oversized = ((4 * 1024 * 1024 + 1) as u32).to_le_bytes().to_vec();
    oversized.extend_from_slice(&[0_u8; 8]);
    let unknown_enum = protocol::encode_command(protocol::wire::CommandKind(250)).unwrap();
    let malformed_packets = [
        ("malformed", malformed),
        ("truncated", truncated),
        ("oversized", oversized),
        ("unknown_enum", unknown_enum),
    ];
    for (kind, packet) in malformed_packets {
        let error = protocol::decode_control(&packet).expect_err(kind);
        assert!(!error.message.is_empty(), "{kind}");
    }

    let plan = ScenarioPlan::default_for(ScenarioId::ReplayWorker);
    let report = run_scenario(SimSeed::new(9), &plan).unwrap();
    assert_eq!(report.outcome, RunOutcome::Passed);
    let trace = String::from_utf8(report.trace.bytes.clone()).unwrap();
    for kind in ["malformed", "truncated", "oversized", "unknown_enum"] {
        assert!(
            trace.contains(&format!("event=decode_rejected kind={kind}")),
            "trace missing {kind}"
        );
    }
    let output = String::from_utf8(report.output.clone()).unwrap();
    assert!(output.contains("decode_rejections=4"));
}

#[test]
fn cli_run_is_identical_across_working_directories_paths_and_plan_formatting() {
    let tree = TempTree::new("cli-parity");
    for &scenario in ScenarioId::ALL {
        let plan = ScenarioPlan::default_for(scenario);
        let canonical = plan.canonical_json().unwrap();
        let first_dir = tree.resolve(&p(&format!("first-{}", scenario.name())));
        let second_dir = tree.resolve(&p(&format!("second-{}", scenario.name())));
        fs::create_dir_all(&first_dir).unwrap();
        fs::create_dir_all(&second_dir).unwrap();
        let first_plan = first_dir.join("alpha.plan.json");
        let second_plan = second_dir.join("beta-plan.json");
        fs::write(&first_plan, &canonical).unwrap();
        fs::write(&second_plan, format!("\n  {canonical}\n")).unwrap();
        let first_trace = first_dir.join("trace.log");
        let second_trace = second_dir.join("unrelated-trace.log");
        let run = |cwd: &Path, plan_path: &Path, trace_path: &Path| -> Output {
            Command::new(env!("CARGO_BIN_EXE_capture-sim"))
                .current_dir(cwd)
                .args([
                    "run",
                    "--seed",
                    "17",
                    "--plan",
                    plan_path.to_str().unwrap(),
                    "--trace",
                    trace_path.to_str().unwrap(),
                ])
                .output()
                .unwrap()
        };
        let first = run(&first_dir, &first_plan, &first_trace);
        let second = run(&second_dir, &second_plan, &second_trace);
        assert!(
            first.status.success(),
            "{}",
            String::from_utf8_lossy(&first.stderr)
        );
        assert!(
            second.status.success(),
            "{}",
            String::from_utf8_lossy(&second.stderr)
        );
        assert_eq!(first.stdout, second.stdout);
        let first_trace_bytes = fs::read(&first_trace).unwrap();
        let second_trace_bytes = fs::read(&second_trace).unwrap();
        assert_eq!(
            check_parity_bytes("cli_trace", &first_trace_bytes, &second_trace_bytes),
            Ok(())
        );
        let api = run_scenario(SimSeed::new(17), &plan).unwrap();
        assert_eq!(first_trace_bytes, api.trace.bytes);
        let output = String::from_utf8(first.stdout.clone()).unwrap();
        assert!(output.contains(&format!("trace_sha256={}", api.trace.hash.to_hex())));
        assert!(output.contains(&format!("output_sha256={}", api.output_hash.to_hex())));
        assert!(output.contains(&format!(
            "config_sha256={}",
            plan.config_hash().unwrap().to_hex()
        )));
    }
}
