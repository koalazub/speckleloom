use std::collections::BTreeSet;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use app_service_core::{
    Settings, SettingsStorage, SettingsStorageError, parse_settings, render_settings, save_settings,
};
use capture_sim::{
    AppendOpen, ArtifactViolation, ClipLimits, ClipMode, ClipRequest, FinalizationError,
    FinalizationErrorKind, FinalizationExpectation, FinalizationOracle, FinalizationProtocol,
    FinalizationStage, MCAP_COMPLETION_ATTACHMENT_NAME, MCAP_MAGIC, McapChannel, McapRecording,
    PiezoSample, PiezoSpoolWriter, RECORDING_MARKER_CONTENT,
    REPLAY_INDEX_HEADER_BYTES as SIM_REPLAY_INDEX_HEADER_BYTES, REPLAY_INDEX_MAGIC,
    REPLAY_INDEX_VERSION, RawEvt3Recording, RrdArtifactWriter, RrdOpen, STAGED_RRD_OUTPUT_NAME,
    STAGED_RRD_RECOVERY_NAME, ScenarioId, ScenarioPlan, SettingsDocument, SettingsStore, SimSeed,
    StagedRrdPublication, StagedRrdState, StorageError, StorageLimits, Vfs, VfsPath,
    clip_temporary_path, crc32, encode_mcap_artifact, encode_piezo_batch, encode_rrd_artifact,
    export_clip, piezo_spool_path, read_piezo_spool, recording_marker_paths, run_scenario,
    settings_temp_path, validate_mcap_path, validate_piezo_payload, validate_raw_path,
    validate_replay_index_path, validate_rrd_path, write_replay_index, write_rrd_artifact,
};
use mcap::Summary;
use native_raw_evt3::{
    HostReceipt, RawEvt3Outcome, RawEvt3PoolConfig, RawEvt3Spec, RawEvt3Writer, RecoveredRecording,
    RecoveryOutcome, encode_evidence_completion_record,
};
use native_recording::{
    INCOMPLETE_MARKER_CONTENT, NativeDeviceInfo, NativeRecorder, NativeRecordingConfiguration,
    NativeRecordingError, recording_marker_path, recovery_marker_path,
};
use native_stream_types::{
    NativeBatch, NativeEvent, NativeTrigger, PiezoBatch, PiezoSample as ProductionPiezoSample,
    decode_piezo_batch, encode_piezo_batch as encode_production_piezo_batch, mcap_contract,
};
use prophesee_events::replay_index::{
    REPLAY_INDEX_HEADER_BYTES, REPLAY_INDEX_MAGIC as PRODUCTION_INDEX_MAGIC,
    REPLAY_INDEX_VERSION as PRODUCTION_INDEX_VERSION, ReplayIndexError, RrdOutput, RrdOutputError,
    build_replay_index, inspect_replay_index,
};

mod protocol {
    pub use native_replay::replay_protocol::*;
}

#[allow(dead_code)]
#[path = "../../../src/replay_clip.rs"]
mod replay_clip;

#[derive(Debug)]
struct ClipExportFailure(replay_clip::ClipError);

impl std::fmt::Display for ClipExportFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

impl std::error::Error for ClipExportFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        std::error::Error::source(&self.0)
    }
}

static NEXT_TREE: AtomicU64 = AtomicU64::new(1);
static NEXT_SETTINGS_TEMP: AtomicU64 = AtomicU64::new(1);

struct TempTree {
    root: PathBuf,
}

impl TempTree {
    fn new(label: &str) -> io::Result<Self> {
        let id = NEXT_TREE.fetch_add(1, Ordering::Relaxed);
        let root = env::temp_dir().join(format!(
            "capture-sim-parity-{}-{id}-{label}",
            std::process::id()
        ));
        fs::create_dir_all(&root)?;
        Ok(Self { root })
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

    fn root(&self) -> &Path {
        &self.root
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.root) {
            eprintln!(
                "failed to remove temporary parity tree {}: {error}",
                self.root.display()
            );
        }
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
    let mismatch = match simulated
        .iter()
        .zip(real)
        .position(|(left, right)| left != right)
    {
        Some(mismatch) => mismatch,
        None => simulated.len().min(real.len()),
    };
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

fn p(input: &str) -> Result<VfsPath, Box<dyn std::error::Error>> {
    Ok(VfsPath::parse(input)?)
}

fn fresh_vfs() -> Result<Vfs, Box<dyn std::error::Error>> {
    Ok(Vfs::new(StorageLimits::new(
        8 * 1024 * 1024,
        4 * 1024 * 1024,
        256,
        64,
    ))?)
}

fn vfs_write_durable(
    vfs: &mut Vfs,
    path: &VfsPath,
    bytes: &[u8],
) -> Result<(), Box<dyn std::error::Error>> {
    let handle = vfs.create_new_file(path)?;
    vfs.write_all(handle, bytes)?;
    vfs.flush(handle)?;
    vfs.sync_file(handle)?;
    vfs.close(handle)?;
    Ok(())
}

fn xor_byte(bytes: &mut [u8], offset: usize, mask: u8) -> Result<(), Box<dyn std::error::Error>> {
    let byte = bytes
        .get_mut(offset)
        .ok_or_else(|| io::Error::other(format!("byte offset {offset} is absent")))?;
    *byte ^= mask;
    Ok(())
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

fn production_device() -> NativeDeviceInfo {
    NativeDeviceInfo {
        name: "parity-device".into(),
        serial: "parity-serial".into(),
        width: 32,
        height: 24,
    }
}

fn production_configuration() -> NativeRecordingConfiguration {
    NativeRecordingConfiguration {
        attachments: Vec::new(),
        metadata: vec![("source_kind".into(), "synthetic".into())],
    }
}

fn production_batch(
    events: Vec<NativeEvent>,
    triggers: Vec<NativeTrigger>,
    sensor_clock_us: u64,
) -> Arc<NativeBatch> {
    Arc::new(NativeBatch {
        events,
        triggers,
        sensor_clock_us,
        received_at: Instant::now(),
        health: None,
    })
}

#[derive(Debug)]
struct SettingsTemporaryCleanupError {
    primary: std::io::Error,
    cleanup: std::io::Error,
}

impl std::fmt::Display for SettingsTemporaryCleanupError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{}; temporary settings cleanup failed: {}",
            self.primary, self.cleanup
        )
    }
}

impl std::error::Error for SettingsTemporaryCleanupError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.primary)
    }
}

struct RealSettingsStorage {
    path: PathBuf,
}

impl SettingsStorage for RealSettingsStorage {
    fn read(&self) -> Result<Option<String>, SettingsStorageError> {
        match fs::read_to_string(&self.path) {
            Ok(contents) => Ok(Some(contents)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(SettingsStorageError::read(error)),
        }
    }

    fn write_atomic(&self, content: &str) -> Result<(), SettingsStorageError> {
        let parent = match self
            .path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            Some(parent) => parent,
            None => Path::new("."),
        };
        let sequence = NEXT_SETTINGS_TEMP.fetch_add(1, Ordering::Relaxed);
        let temporary = parent.join(format!(".settings-{}-{sequence}.tmp", std::process::id()));
        let result = (|| -> Result<(), std::io::Error> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)?;
            file.write_all(content.as_bytes())?;
            file.flush()?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temporary, &self.path)?;
            fs::File::open(parent)?.sync_all()?;
            Ok(())
        })();
        if let Err(error) = result {
            return Err(match fs::remove_file(&temporary) {
                Ok(()) => SettingsStorageError::write(error),
                Err(cleanup_error) => SettingsStorageError::write(SettingsTemporaryCleanupError {
                    primary: error,
                    cleanup: cleanup_error,
                }),
            });
        }
        Ok(())
    }
}

fn assert_no_partial_entries(directory: &Path) -> Result<(), Box<dyn std::error::Error>> {
    for entry in fs::read_dir(directory)? {
        let name = entry?.file_name();
        let name = name.to_string_lossy();
        assert!(
            !name.starts_with('.') && !name.ends_with(".partial") && !name.ends_with(".tmp"),
            "unexpected partial entry {name}"
        );
    }
    Ok(())
}

#[test]
fn every_scenario_plan_round_trips_with_stable_config_hash()
-> Result<(), Box<dyn std::error::Error>> {
    for &scenario in ScenarioId::ALL {
        let plan = ScenarioPlan::default_for(scenario);
        plan.validate()?;
        assert_eq!(ScenarioId::parse(scenario.name())?, scenario);
        let canonical = plan.canonical_json()?;
        let parsed = ScenarioPlan::from_json_str(&canonical)?;
        assert_eq!(parsed, plan);
        assert_eq!(parsed.config_hash()?, plan.config_hash()?);
        assert!(canonical.contains(&format!("\"scenario\":\"{}\"", scenario.name())));
    }
    Ok(())
}

#[test]
fn parity_harness_detects_injected_drift() -> Result<(), Box<dyn std::error::Error>> {
    let bytes = [1_u8, 2, 3, 4];
    assert_eq!(check_parity_bytes("artifact", &bytes, &bytes), Ok(()));
    let mut drifted = bytes;
    xor_byte(&mut drifted, 2, 0x01)?;
    let error = check_parity_bytes("artifact", &drifted, &bytes)
        .err()
        .ok_or_else(|| io::Error::other("drifted artifact must be rejected"))?;
    assert_eq!(error.field, "artifact");
    assert!(error.detail.contains("offset 2"));
    assert!(error.detail.contains("simulated_bytes=4 real_bytes=4"));
    let prefix = bytes
        .get(..3)
        .ok_or_else(|| io::Error::other("artifact prefix is absent"))?;
    let length_error = check_parity_bytes("artifact", prefix, &bytes)
        .err()
        .ok_or_else(|| io::Error::other("truncated artifact must be rejected"))?;
    assert!(length_error.detail.contains("offset 3"));
    assert_eq!(check_parity_u64("count", 7, 7), Ok(()));
    let count_error = check_parity_u64("count", 7, 8)
        .err()
        .ok_or_else(|| io::Error::other("mismatched count must be rejected"))?;
    assert_eq!(count_error.field, "count");
    assert!(count_error.detail.contains("simulated=7 real=8"));
    Ok(())
}

#[test]
fn mcap_simulated_container_semantics_match_production_native_recorder_with_non_byte_identical_codecs()
-> Result<(), Box<dyn std::error::Error>> {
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
    let recording_topics = native_recording::RecordingTopic::ALL
        .iter()
        .map(|topic| topic.topic())
        .collect::<BTreeSet<_>>();
    assert_eq!(simulated_topics, recording_topics);
    assert_eq!(
        MCAP_COMPLETION_ATTACHMENT_NAME,
        mcap_contract::COMPLETION_ATTACHMENT_NAME.as_bytes()
    );

    let tree = TempTree::new("production-mcap")?;
    let production_path = tree.resolve(&p("out/session.mcap")?);
    fs::create_dir_all(
        production_path
            .parent()
            .ok_or_else(|| io::Error::other("production MCAP path has no parent directory"))?,
    )?;
    let production_marker = recording_marker_path(&production_path);
    let production_recovery = recovery_marker_path(&production_path);
    let mut recorder = NativeRecorder::start(
        &production_path,
        &production_device(),
        Some(&production_configuration()),
    )?;
    assert_eq!(fs::read(&production_marker)?, INCOMPLETE_MARKER_CONTENT);
    assert_eq!(INCOMPLETE_MARKER_CONTENT, RECORDING_MARKER_CONTENT);
    assert!(!production_recovery.exists());
    recorder.submit(production_batch(
        vec![
            NativeEvent {
                t_us: 100,
                x: 2,
                y: 3,
                on: true,
            },
            NativeEvent {
                t_us: 200,
                x: 4,
                y: 5,
                on: false,
            },
        ],
        vec![NativeTrigger {
            t_us: 150,
            id: 3,
            rising: true,
        }],
        200,
    ))?;
    recorder.submit_piezo(Arc::new(PiezoBatch {
        samples: vec![ProductionPiezoSample {
            device_us: 1_000,
            raw: 400,
            host_mono_ns: 5_000_000,
        }],
    }))?;
    let production_receipt = recorder.finish()?;
    assert!(!production_marker.exists());
    assert!(!production_recovery.exists());
    assert_eq!(production_receipt.events_written, 2);
    assert_eq!(production_receipt.triggers_written, 1);
    assert_eq!(production_receipt.piezo_samples_written, 1);
    let production_bytes = fs::read(&production_path)?;
    assert_eq!(
        production_bytes.len() as u64,
        production_receipt.bytes_written
    );
    assert_eq!(production_bytes.get(..8), Some(MCAP_MAGIC.as_slice()));
    let production_summary = Summary::read(&production_bytes)?
        .ok_or_else(|| io::Error::other("production MCAP summary is absent"))?;
    let production_stats = production_summary
        .stats
        .as_ref()
        .ok_or_else(|| io::Error::other("production MCAP statistics are absent"))?;
    for spec in mcap_contract::CHANNELS {
        assert!(
            production_summary.schemas.values().any(|schema| {
                let schema_data: &[u8] = schema.data.as_ref();
                schema.name == spec.schema_name && schema_data == spec.schema
            }),
            "production schema {} missing",
            spec.schema_name
        );
    }
    assert!(
        production_summary
            .attachment_indexes
            .iter()
            .any(|index| index.name == "completion.pcapmsg")
    );
    let mut records: Vec<(McapChannel, u64, Vec<u8>)> = Vec::new();
    for message in mcap::MessageStream::new(&production_bytes)? {
        let message = message?;
        let channel = McapChannel::ALL
            .iter()
            .copied()
            .find(|channel| channel.topic() == message.channel.topic.as_str())
            .ok_or_else(|| {
                io::Error::other(format!(
                    "unexpected production topic {}",
                    message.channel.topic
                ))
            })?;
        let data: &[u8] = message.data.as_ref();
        records.push((channel, message.log_time, data.to_vec()));
    }
    assert_eq!(records.len() as u64, production_stats.message_count);
    let production_payload_bytes = records
        .iter()
        .map(|(_, _, payload)| payload.len() as u64)
        .sum::<u64>();

    let mut vfs = fresh_vfs()?;
    vfs.create_dir(&p("out")?)?;
    vfs.sync_dir(&VfsPath::root())?;
    let simulated_path = p("out/simulated.mcap")?;
    let mut simulated = McapRecording::create(&mut vfs, &simulated_path)?;
    let marker_paths = recording_marker_paths(&simulated_path)?;
    assert_eq!(
        vfs.file_bytes(&marker_paths.marker)?,
        INCOMPLETE_MARKER_CONTENT
    );
    assert_eq!(RECORDING_MARKER_CONTENT, INCOMPLETE_MARKER_CONTENT);
    for (channel, log_time, payload) in &records {
        simulated.append_record(&mut vfs, *channel, *log_time, payload)?;
    }
    let simulated_receipt = simulated.finalize(&mut vfs, 12_345)?;
    let simulated_bytes = vfs.file_bytes(&simulated_path)?.to_vec();
    assert_eq!(simulated_bytes.get(..8), Some(MCAP_MAGIC.as_slice()));
    assert_ne!(simulated_bytes, production_bytes);
    let simulated_summary = validate_mcap_path(&vfs, &simulated_path)?;
    assert_eq!(
        check_parity_u64(
            "mcap.messages.count",
            simulated_receipt.records,
            production_stats.message_count
        ),
        Ok(())
    );
    assert_eq!(
        check_parity_u64(
            "mcap.messages.payload_bytes",
            simulated_receipt.payload_bytes,
            production_payload_bytes
        ),
        Ok(())
    );
    assert_eq!(
        check_parity_u64(
            "mcap.summary.records",
            simulated_summary.records,
            production_stats.message_count
        ),
        Ok(())
    );
    assert_eq!(
        check_parity_u64(
            "mcap.summary.payload_bytes",
            simulated_summary.payload_bytes,
            production_payload_bytes
        ),
        Ok(())
    );
    let expectation =
        FinalizationExpectation::new(FinalizationProtocol::NativeRecordingMcap, &simulated_path)
            .with_marker(&marker_paths.marker)
            .with_recovery(&marker_paths.recovery);
    FinalizationOracle::verify(&vfs, &expectation)?;
    vfs.crash();
    validate_mcap_path(&vfs, &simulated_path)?;
    FinalizationOracle::verify(&vfs, &expectation)?;
    Ok(())
}

#[test]
fn typed_storage_error_parity_for_missing_and_colliding_paths()
-> Result<(), Box<dyn std::error::Error>> {
    let mut vfs = fresh_vfs()?;
    let missing = p("missing.mcap")?;
    let missing_error = validate_mcap_path(&vfs, &missing)
        .err()
        .ok_or_else(|| io::Error::other("missing MCAP must be rejected"))?;
    assert!(matches!(
        missing_error.kind,
        FinalizationErrorKind::StorageFailure
    ));
    assert!(matches!(
        &missing_error.cause,
        Some(StorageError::NotFound { .. })
    ));
    let tree = TempTree::new("storage-errors")?;
    let real_missing = tree.resolve(&missing);
    let missing_io = fs::read(&real_missing)
        .err()
        .ok_or_else(|| io::Error::other("missing real MCAP must be rejected"))?;
    assert_eq!(missing_io.kind(), std::io::ErrorKind::NotFound);

    let mcap_path = p("existing.mcap")?;
    let mcap_bytes = encode_mcap_artifact(&[(McapChannel::Events, 1, b"existing")]);
    vfs_write_durable(&mut vfs, &mcap_path, &mcap_bytes)?;
    let mcap_error = McapRecording::create(&mut vfs, &mcap_path)
        .err()
        .ok_or_else(|| io::Error::other("existing MCAP destination must be rejected"))?;
    assert!(matches!(
        mcap_error.kind,
        FinalizationErrorKind::DestinationExists
    ));
    assert_eq!(vfs.file_bytes(&mcap_path)?, mcap_bytes.as_slice());
    let real_mcap_path = tree.resolve(&mcap_path);
    real_write_new_file(&real_mcap_path, &mcap_bytes)?;
    let production_collision = NativeRecorder::start(
        &real_mcap_path,
        &production_device(),
        Some(&production_configuration()),
    )
    .err()
    .ok_or_else(|| io::Error::other("existing production destination must be rejected"))?;
    assert!(matches!(
        &production_collision,
        NativeRecordingError::CreateFile { .. }
    ));
    assert!(production_collision.to_string().contains("cannot create"));
    assert_eq!(fs::read(&real_mcap_path)?, mcap_bytes);
    assert!(!recording_marker_path(&real_mcap_path).exists());

    let rrd_path = p("existing.rrd")?;
    let rrd_bytes = encode_rrd_artifact(b"rrd");
    vfs_write_durable(&mut vfs, &rrd_path, &rrd_bytes)?;
    let rrd_error = write_rrd_artifact(&mut vfs, &rrd_path, b"other", RrdOpen::CreateNew)
        .err()
        .ok_or_else(|| io::Error::other("existing RRD destination must be rejected"))?;
    assert!(matches!(
        rrd_error.kind,
        FinalizationErrorKind::DestinationExists
    ));
    assert_eq!(vfs.file_bytes(&rrd_path)?, rrd_bytes.as_slice());
    let real_rrd_path = tree.resolve(&rrd_path);
    real_write_new_file(&real_rrd_path, &rrd_bytes)?;
    let real_rrd_error = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&real_rrd_path)
        .err()
        .ok_or_else(|| io::Error::other("existing real RRD destination must be rejected"))?;
    assert_eq!(real_rrd_error.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(&real_rrd_path)?, rrd_bytes);
    Ok(())
}

#[test]
fn raw_evt3_recording_parity_uses_production_codec_and_writer_bytes()
-> Result<(), Box<dyn std::error::Error>> {
    let mut vfs = fresh_vfs()?;
    vfs.create_dir(&p("rec")?)?;
    vfs.sync_dir(&VfsPath::root())?;
    let recording_path = p("rec/trial.mcap")?;
    let mut recording = RawEvt3Recording::create(&mut vfs, &recording_path, 1_000, 1_280, 720)?;
    let raw_path = recording.path().clone();
    assert_eq!(raw_path, p("rec/trial.evt3")?);
    let blocks: [&[u8]; 2] = [&[1, 2, 3, 4], &[5, 6]];
    let [first_block, second_block] = blocks;
    assert_eq!(recording.admit_block(&mut vfs, 2_000, 500, first_block)?, 0);
    assert_eq!(
        recording.admit_block(&mut vfs, 2_001, 600, second_block)?,
        1
    );
    let receipt = recording.finish(&mut vfs, 3_000)?;
    let virtual_bytes = vfs.file_bytes(&raw_path)?.to_vec();
    let summary = validate_raw_path(&vfs, &raw_path)?;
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

    let simulated_recovered = RecoveredRecording::read_bytes(&virtual_bytes)?;
    assert_eq!(simulated_recovered.blocks.len(), 2);
    let production_spec = RawEvt3Spec::new(
        simulated_recovered.header.source.clone(),
        simulated_recovered.header.geometry,
        simulated_recovered.header.created_unix_ns,
        simulated_recovered.header.session_id,
    );
    let tree = TempTree::new("raw-evt3-production")?;
    let real_path = tree.resolve(&raw_path);
    fs::create_dir_all(
        real_path
            .parent()
            .ok_or_else(|| io::Error::other("production raw path has no parent directory"))?,
    )?;
    let writer = RawEvt3Writer::create(
        &real_path,
        production_spec,
        RawEvt3PoolConfig::new(4, 64 * 1024)?,
    )?;
    assert_eq!(
        writer.admit_block(
            HostReceipt {
                unix_ns: 2_000,
                monotonic_ns: 500,
            },
            first_block,
        )?,
        0
    );
    assert_eq!(
        writer.admit_block(
            HostReceipt {
                unix_ns: 2_001,
                monotonic_ns: 600,
            },
            second_block,
        )?,
        1
    );
    let production_receipt = writer.finish();
    let production_marker = match production_receipt.outcome {
        RawEvt3Outcome::Complete(marker) => marker,
        RawEvt3Outcome::Incomplete(reason) => {
            return Err(
                io::Error::other(format!("production raw writer incomplete: {reason:?}")).into(),
            );
        }
    };
    let production_bytes = fs::read(&real_path)?;
    assert_eq!(
        check_parity_u64(
            "raw_evt3.production.file_bytes",
            production_receipt.file_bytes_written,
            production_bytes.len() as u64
        ),
        Ok(())
    );
    assert_eq!(
        check_parity_u64(
            "raw_evt3.file_bytes",
            receipt.file_bytes,
            production_bytes.len() as u64
        ),
        Ok(())
    );
    let production_recovered = RecoveredRecording::read(&real_path)?;
    assert_eq!(production_recovered.header, simulated_recovered.header);
    assert_eq!(production_recovered.manifest, simulated_recovered.manifest);
    assert_eq!(
        production_recovered.attachments.len(),
        simulated_recovered.attachments.len()
    );
    assert_eq!(
        production_recovered.outcome,
        RecoveryOutcome::Complete(production_marker)
    );
    assert!(matches!(
        &simulated_recovered.outcome,
        RecoveryOutcome::Complete(_)
    ));
    let simulated_first_block = simulated_recovered
        .blocks
        .first()
        .ok_or_else(|| io::Error::other("simulated recovery has no first block"))?;
    let production_first_block = production_recovered
        .blocks
        .first()
        .ok_or_else(|| io::Error::other("production recovery has no first block"))?;
    let preamble_len = simulated_first_block.record_offset_bytes as usize;
    assert_eq!(
        production_first_block.record_offset_bytes as usize,
        preamble_len
    );
    let simulated_preamble = virtual_bytes
        .get(..preamble_len)
        .ok_or_else(|| io::Error::other("simulated raw preamble range is absent"))?;
    let production_preamble = production_bytes
        .get(..preamble_len)
        .ok_or_else(|| io::Error::other("production raw preamble range is absent"))?;
    assert_eq!(
        check_parity_bytes(
            "raw_evt3.production_preamble",
            simulated_preamble,
            production_preamble
        ),
        Ok(())
    );
    for (simulated_block, production_block) in simulated_recovered
        .blocks
        .iter()
        .zip(production_recovered.blocks.iter())
    {
        assert_eq!(simulated_block.sequence, production_block.sequence);
        assert_eq!(
            simulated_block.host_receipt_unix_ns,
            production_block.host_receipt_unix_ns
        );
        assert_eq!(
            simulated_block.host_receipt_monotonic_ns,
            production_block.host_receipt_monotonic_ns
        );
        assert_eq!(simulated_block.payload, production_block.payload);
        let offset = simulated_block.record_offset_bytes as usize;
        let length = simulated_block.record_bytes as usize;
        assert_eq!(production_block.record_offset_bytes as usize, offset);
        assert_eq!(production_block.record_bytes as usize, length);
        let end = offset
            .checked_add(length)
            .ok_or_else(|| io::Error::other("raw block byte range overflows"))?;
        let simulated_block_bytes = virtual_bytes
            .get(offset..end)
            .ok_or_else(|| io::Error::other("simulated raw block byte range is absent"))?;
        let production_block_bytes = production_bytes
            .get(offset..end)
            .ok_or_else(|| io::Error::other("production raw block byte range is absent"))?;
        assert_eq!(
            check_parity_bytes(
                "raw_evt3.production_block",
                simulated_block_bytes,
                production_block_bytes
            ),
            Ok(())
        );
    }
    let production_codec_marker = native_raw_evt3::CompletionMarker {
        block_count: production_marker.block_count,
        payload_bytes: production_marker.payload_bytes,
        payload_crc32: production_marker.payload_crc32,
        completed_unix_ns: production_marker.completed_unix_ns,
    };
    let production_completion = encode_evidence_completion_record(production_codec_marker);
    let completion_len = production_completion.len();
    let production_completion_start = production_bytes
        .len()
        .checked_sub(completion_len)
        .ok_or_else(|| io::Error::other("production completion suffix range is absent"))?;
    let production_completion_bytes = production_bytes
        .get(production_completion_start..)
        .ok_or_else(|| io::Error::other("production completion suffix is absent"))?;
    assert_eq!(
        check_parity_bytes(
            "raw_evt3.production_completion",
            production_completion_bytes,
            &production_completion
        ),
        Ok(())
    );
    let simulated_codec_marker = native_raw_evt3::CompletionMarker {
        block_count: receipt.marker.block_count,
        payload_bytes: receipt.marker.payload_bytes,
        payload_crc32: receipt.marker.payload_crc32,
        completed_unix_ns: receipt.marker.completed_unix_ns,
    };
    let simulated_completion = encode_evidence_completion_record(simulated_codec_marker);
    let simulated_completion_start = virtual_bytes
        .len()
        .checked_sub(completion_len)
        .ok_or_else(|| io::Error::other("simulated completion suffix range is absent"))?;
    let simulated_completion_bytes = virtual_bytes
        .get(simulated_completion_start..)
        .ok_or_else(|| io::Error::other("simulated completion suffix is absent"))?;
    assert_eq!(
        check_parity_bytes(
            "raw_evt3.simulated_completion",
            simulated_completion_bytes,
            &simulated_completion
        ),
        Ok(())
    );
    assert_eq!(
        check_parity_u64(
            "raw_evt3.marker.block_count",
            receipt.marker.block_count,
            production_marker.block_count
        ),
        Ok(())
    );
    assert_eq!(
        check_parity_u64(
            "raw_evt3.marker.payload_bytes",
            receipt.marker.payload_bytes,
            production_marker.payload_bytes
        ),
        Ok(())
    );
    assert_eq!(
        check_parity_u64(
            "raw_evt3.marker.payload_crc32",
            u64::from(receipt.marker.payload_crc32),
            u64::from(production_marker.payload_crc32)
        ),
        Ok(())
    );
    assert_ne!(
        receipt.marker.completed_unix_ns,
        production_marker.completed_unix_ns
    );
    vfs.verify_invariants()?;
    Ok(())
}

#[test]
fn piezo_codec_matches_production_codec_and_production_spool_writer_bytes()
-> Result<(), Box<dyn std::error::Error>> {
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
    let sim_payload_a = encode_piezo_batch(&batch_a)?;
    let sim_payload_b = encode_piezo_batch(&batch_b)?;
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
    let production_payload_a = encode_production_piezo_batch(&production_a)?;
    let production_payload_b = encode_production_piezo_batch(&production_b)?;
    assert_eq!(
        check_parity_bytes("piezo_payload_a", &sim_payload_a, &production_payload_a),
        Ok(())
    );
    assert_eq!(
        check_parity_bytes("piezo_payload_b", &sim_payload_b, &production_payload_b),
        Ok(())
    );
    let decoded = decode_piezo_batch(&sim_payload_a)?;
    assert_eq!(decoded.samples.len(), batch_a.len());
    assert_eq!(decoded.samples, production_a.samples);
    assert_eq!(validate_piezo_payload(&sim_payload_a)?, 2);

    let mut vfs = fresh_vfs()?;
    vfs.create_dir(&p("rec")?)?;
    vfs.sync_dir(&VfsPath::root())?;
    let recording_path = p("rec/session.mcap")?;
    let spool = piezo_spool_path(&recording_path)?;
    assert_eq!(spool, p("rec/session.mcap.piezo.partial")?);
    let mut writer = PiezoSpoolWriter::create_new(&mut vfs, &recording_path)?;
    writer.append_batch(&mut vfs, &batch_a)?;
    writer.append_batch(&mut vfs, &batch_b)?;
    let receipt = writer.finish(&mut vfs)?;
    let virtual_bytes = vfs.file_bytes(&spool)?.to_vec();
    let summary = read_piezo_spool(&vfs, &spool)?;
    assert_eq!(receipt.path, spool);
    assert_eq!(summary.path, spool);
    let tree = TempTree::new("piezo-production-spool")?;
    let real_recording = tree.resolve(&recording_path);
    fs::create_dir_all(
        real_recording.parent().ok_or_else(|| {
            io::Error::other("production piezo recording has no parent directory")
        })?,
    )?;
    let real_spool = tree.resolve(&spool);
    assert_eq!(native_piezo::spool_path(&real_recording), real_spool);
    let mut production_writer = native_piezo::PiezoSpoolWriter::create_new(&real_recording)?;
    production_writer.append(&production_a)?;
    production_writer.append(&production_b)?;
    let production_receipt = production_writer.finish()?;
    let disk_bytes = fs::read(&real_spool)?;
    assert_eq!(
        check_parity_bytes("piezo_spool", &virtual_bytes, &disk_bytes),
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
    assert_eq!(
        check_parity_u64(
            "piezo_spool.payload_bytes",
            receipt.payload_bytes,
            production_receipt.payload_bytes
        ),
        Ok(())
    );
    assert_eq!(
        check_parity_u64(
            "piezo_spool.file_bytes",
            receipt.file_bytes,
            production_receipt.file_bytes
        ),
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
    let production_summary = native_piezo::read_spool(&real_spool)?;
    assert_eq!(
        check_parity_u64(
            "piezo_spool.production_summary.records",
            summary.records,
            production_summary.records
        ),
        Ok(())
    );
    assert_eq!(
        check_parity_u64(
            "piezo_spool.production_summary.payload_bytes",
            summary.payload_bytes,
            production_summary.payload_bytes
        ),
        Ok(())
    );
    assert_eq!(
        check_parity_u64(
            "piezo_spool.production_summary.file_bytes",
            summary.file_bytes,
            production_summary.file_bytes
        ),
        Ok(())
    );

    let truncated = sim_payload_a
        .get(..sim_payload_a.len() - 1)
        .ok_or_else(|| io::Error::other("truncated piezo payload range is absent"))?;
    assert!(decode_piezo_batch(truncated).is_err());
    let mut corrupt_vfs = fresh_vfs()?;
    let corrupt_path = p("corrupt.piezo.partial")?;
    let mut corrupt_file = (sim_payload_a.len() as u32).to_le_bytes().to_vec();
    corrupt_file.extend_from_slice(truncated);
    vfs_write_durable(&mut corrupt_vfs, &corrupt_path, &corrupt_file)?;
    let error = read_piezo_spool(&corrupt_vfs, &corrupt_path)
        .err()
        .ok_or_else(|| io::Error::other("truncated piezo spool must be rejected"))?;
    assert!(matches!(
        error.kind,
        FinalizationErrorKind::Validation(ArtifactViolation::PiezoSpoolTruncatedPayload { .. })
    ));
    let production_corrupt = tree.resolve(&p("corrupt.piezo.partial")?);
    fs::write(&production_corrupt, &corrupt_file)?;
    assert!(matches!(
        native_piezo::read_spool(&production_corrupt),
        Err(native_piezo::PiezoSpoolError::TruncatedPayload { .. })
    ));
    let existing_spool = tree.resolve(&p("existing.mcap.piezo.partial")?);
    fs::write(&existing_spool, b"known-good")?;
    let existing_recording = tree.resolve(&p("existing.mcap")?);
    assert!(native_piezo::PiezoSpoolWriter::create_new(&existing_recording).is_err());
    assert_eq!(fs::read(&existing_spool)?, b"known-good");
    vfs.verify_invariants()?;
    Ok(())
}

#[test]
fn rrd_staged_publication_matches_production_rrd_output_and_simulated_envelope_bytes()
-> Result<(), Box<dyn std::error::Error>> {
    let payload = b"rrd-payload-0123456789";
    let encoded = encode_rrd_artifact(payload);
    let mut vfs = fresh_vfs()?;
    vfs.create_dir(&p("out")?)?;
    vfs.sync_dir(&VfsPath::root())?;
    let destination = p("out/final.rrd")?;
    let staging = p("out/.prophesee-rrd-0")?;
    let mut publication = StagedRrdPublication::create(&mut vfs, &destination, &staging, 1024)?;
    let staged_path = publication.staged_path().clone();
    let recovery = publication.recovery().clone();
    let marker = publication.marker().clone();
    assert_eq!(staged_path.file_name(), Some(STAGED_RRD_OUTPUT_NAME));
    assert_eq!(recovery.file_name(), Some(STAGED_RRD_RECOVERY_NAME));
    assert_eq!(marker.as_str(), "out/final.rrd.INCOMPLETE.txt");
    let mut writer = RrdArtifactWriter::create_new(&mut vfs, &staged_path)?;
    writer.append_payload(&mut vfs, payload)?;
    writer.finish(&mut vfs)?;
    let bytes = publication.commit(&mut vfs)?;
    assert_eq!(bytes, encoded.len() as u64);
    assert_eq!(vfs.file_bytes(&destination)?, encoded.as_slice());
    assert_eq!(publication.state(), StagedRrdState::Committed { bytes });
    publication.release(&mut vfs)?;
    let expectation = FinalizationExpectation::new(FinalizationProtocol::StagedRrd, &destination)
        .with_staging(&staged_path)
        .with_marker(&marker)
        .with_recovery(&recovery);
    FinalizationOracle::verify(&vfs, &expectation)?;
    vfs.crash();
    validate_rrd_path(&vfs, &destination, 1024)?;
    FinalizationOracle::verify(&vfs, &expectation)?;

    let tree = TempTree::new("rrd-production")?;
    let real_destination = tree.resolve(&destination);
    fs::create_dir_all(
        real_destination.parent().ok_or_else(|| {
            io::Error::other("production RRD destination has no parent directory")
        })?,
    )?;
    let mut output = RrdOutput::create(&real_destination, 1024)?;
    let production_staging = output
        .path()
        .parent()
        .ok_or_else(|| io::Error::other("production RRD output has no parent directory"))?
        .to_path_buf();
    assert_eq!(
        output.path().file_name().and_then(|name| name.to_str()),
        Some(STAGED_RRD_OUTPUT_NAME)
    );
    assert_eq!(output.destination(), real_destination.as_path());
    fs::write(output.path(), &encoded)?;
    let production_bytes = output.commit()?;
    assert_eq!(production_bytes, encoded.len() as u64);
    assert_eq!(fs::read(&real_destination)?, encoded);
    let production_marker = PathBuf::from(format!("{}.INCOMPLETE.txt", real_destination.display()));
    assert!(!production_marker.exists());
    drop(output);
    assert!(!production_staging.exists());
    let simulated_rrd = vfs.file_bytes(&destination)?;
    let production_rrd = fs::read(&real_destination)?;
    assert_eq!(
        check_parity_bytes("rrd_publication", simulated_rrd, &production_rrd),
        Ok(())
    );
    assert_eq!(
        check_parity_u64("rrd_publication.bytes", bytes, production_bytes),
        Ok(())
    );

    let existing_destination = tree.resolve(&p("existing.rrd")?);
    fs::write(&existing_destination, b"known-good")?;
    match RrdOutput::create(&existing_destination, 1024) {
        Err(RrdOutputError::DestinationExists { destination }) => {
            assert_eq!(destination, existing_destination);
        }
        _ => return Err(io::Error::other("existing RRD output must be rejected").into()),
    }
    assert_eq!(fs::read(&existing_destination)?, b"known-good");

    let contested_destination = tree.resolve(&p("contested.rrd")?);
    let mut contested = RrdOutput::create(&contested_destination, 1024)?;
    let contested_staging = contested
        .path()
        .parent()
        .ok_or_else(|| io::Error::other("contested RRD output has no parent directory"))?
        .to_path_buf();
    fs::write(contested.path(), &encoded)?;
    fs::write(&contested_destination, b"other-owner")?;
    assert!(matches!(
        contested.commit(),
        Err(RrdOutputError::Publish { .. })
    ));
    assert_eq!(fs::read(&contested_destination)?, b"other-owner");
    drop(contested);
    assert_eq!(fs::read(&contested_destination)?, b"other-owner");
    assert!(!contested_staging.exists());

    let marker_collision_destination = tree.resolve(&p("marker-collision.rrd")?);
    let foreign_marker = PathBuf::from(format!(
        "{}.INCOMPLETE.txt",
        marker_collision_destination.display()
    ));
    fs::write(&foreign_marker, b"other-owner-marker")?;
    let mut collided = RrdOutput::create(&marker_collision_destination, 1024)?;
    let collided_staging = collided
        .path()
        .parent()
        .ok_or_else(|| io::Error::other("collided RRD output has no parent directory"))?
        .to_path_buf();
    fs::write(collided.path(), &encoded)?;
    assert!(matches!(
        collided.commit(),
        Err(RrdOutputError::ReserveMarker { .. })
    ));
    assert_eq!(fs::read(&foreign_marker)?, b"other-owner-marker");
    assert!(!marker_collision_destination.exists());
    assert!(collided_staging.join(STAGED_RRD_RECOVERY_NAME).exists());
    drop(collided);
    assert_eq!(fs::read(&foreign_marker)?, b"other-owner-marker");
    assert!(!marker_collision_destination.exists());
    assert!(!collided_staging.exists());
    Ok(())
}

#[test]
fn settings_codec_and_atomic_publication_match_production_policy_and_real_file()
-> Result<(), Box<dyn std::error::Error>> {
    let mut settings = Settings {
        output_dir: "/tmp/events".into(),
        accumulation_ms: 50,
        ..Default::default()
    };
    let rendered = render_settings(&settings);
    assert!(parse_settings(&rendered).clean());
    let document = SettingsDocument::parse(rendered.as_bytes())?;
    let mut vfs = fresh_vfs()?;
    let path = p("settings.conf")?;
    let mut store = SettingsStore::new(&path, 7);
    let receipt = store.save(&mut vfs, &document)?;
    let temp = settings_temp_path(&path, 7, 0)?;
    assert_eq!(receipt.temporary, temp);
    assert_eq!(receipt.bytes_written, rendered.len() as u64);
    assert!(vfs.symlink_metadata(&receipt.temporary).is_err());
    let virtual_bytes = vfs.file_bytes(&path)?.to_vec();
    assert_eq!(
        check_parity_bytes("settings_codec", &virtual_bytes, rendered.as_bytes()),
        Ok(())
    );
    let expectation = FinalizationExpectation::new(FinalizationProtocol::Settings, &path)
        .with_staging(&receipt.temporary);
    FinalizationOracle::verify(&vfs, &expectation)?;
    vfs.crash();
    assert_eq!(vfs.file_bytes(&path)?, rendered.as_bytes());

    let tree = TempTree::new("settings-production")?;
    let real_path = tree.resolve(&path);
    let storage = RealSettingsStorage {
        path: real_path.clone(),
    };
    save_settings(&storage, &settings)?;
    let stored_settings = storage.read()?;
    assert_eq!(stored_settings.as_deref(), Some(rendered.as_str()));
    let disk_bytes = fs::read(&real_path)?;
    assert_eq!(
        check_parity_bytes("settings_file", &virtual_bytes, &disk_bytes),
        Ok(())
    );
    let loaded_text = String::from_utf8(disk_bytes.clone())?;
    let loaded = parse_settings(&loaded_text);
    assert!(loaded.clean());
    assert_eq!(loaded.settings, settings);
    let loaded_sim = store
        .load(&vfs)?
        .ok_or_else(|| io::Error::other("stored settings document is absent"))?;
    assert_eq!(loaded_sim.bytes(), disk_bytes.as_slice());

    settings.accumulation_ms = 25;
    let second_rendered = render_settings(&settings);
    let second = SettingsDocument::parse(second_rendered.as_bytes())?;
    let receipt_two = store.save(&mut vfs, &second)?;
    let temp_two = settings_temp_path(&path, 7, 1)?;
    assert_eq!(receipt_two.temporary, temp_two);
    assert!(vfs.symlink_metadata(&receipt_two.temporary).is_err());
    save_settings(&storage, &settings)?;
    assert_eq!(fs::read(&real_path)?, second_rendered.as_bytes());
    assert_eq!(vfs.file_bytes(&path)?, second_rendered.as_bytes());
    let production_replacement = fs::read(&real_path)?;
    assert_eq!(
        check_parity_bytes(
            "settings_replacement",
            vfs.file_bytes(&path)?,
            &production_replacement
        ),
        Ok(())
    );
    assert_no_partial_entries(tree.root())?;
    FinalizationOracle::verify(
        &vfs,
        &FinalizationExpectation::new(FinalizationProtocol::Settings, &path)
            .with_staging(&receipt_two.temporary),
    )?;
    vfs.verify_invariants()?;
    Ok(())
}

#[test]
fn clip_export_publication_matches_production_writer_and_real_filesystem()
-> Result<(), Box<dyn std::error::Error>> {
    let tree = TempTree::new("clip-production")?;
    let source_path = tree.resolve(&p("source.mcap")?);
    let device = protocol::DeviceInfo {
        name: "Prophesee EVK4".into(),
        serial: "clip-production".into(),
        width: 320,
        height: 240,
    };
    let attachment = protocol::session_ready(Some(&device), 0)?;
    let report = native_replay::fixture::write_fixture(
        &source_path,
        &native_replay::fixture::FixtureConfig {
            events: 200,
            events_per_message: 50,
            trigger_interval_us: 150,
            start_us: 0,
            width: 320,
            height: 240,
            chunk_size_bytes: 64 * 1024,
            indexed: true,
            message_indexes: true,
            device_attachment: Some(attachment),
        },
    )?;
    let output_path = tree.resolve(&p("clip.mcap")?);
    let cancel = Arc::new(AtomicBool::new(false));
    let receipt = replay_clip::export_clip(
        &source_path,
        &output_path,
        0,
        100,
        replay_clip::ClipMode::OriginalEvents,
        &[],
        1,
        &cancel,
        |_| {},
    )
    .map_err(ClipExportFailure)?;
    assert_eq!(receipt.events_written, 100);
    assert_eq!(receipt.triggers_written, 1);
    assert_eq!(receipt.output_file_bytes, fs::metadata(&output_path)?.len());
    let clip_bytes = fs::read(&output_path)?;
    assert_eq!(
        check_parity_u64(
            "clip.output_file_bytes",
            receipt.output_file_bytes,
            clip_bytes.len() as u64
        ),
        Ok(())
    );
    assert!(receipt.output_file_bytes > 0);
    assert!(receipt.output_payload_bytes > 0);
    assert_eq!(clip_bytes.get(..8), Some(MCAP_MAGIC.as_slice()));
    let clip_summary = Summary::read(&clip_bytes)?
        .ok_or_else(|| io::Error::other("clip MCAP summary is absent"))?;
    assert!(clip_summary.stats.is_some());
    assert!(
        clip_summary
            .attachment_indexes
            .iter()
            .any(|index| index.name == "completion.pcapmsg")
    );
    let metadata = clip_summary
        .metadata_indexes
        .iter()
        .map(|index| mcap::read::metadata(&clip_bytes, index))
        .collect::<Result<Vec<_>, _>>()?;
    assert!(metadata.iter().any(|record| record.name == "bench"));
    assert!(metadata.iter().any(|record| record.name == "run_stats"));
    assert!(
        metadata
            .iter()
            .any(|record| record.name == "clip_provenance")
    );
    assert_eq!(report.events, 200);

    let existing_path = tree.resolve(&p("existing.mcap")?);
    fs::write(&existing_path, b"known-good")?;
    let error = replay_clip::export_clip(
        &source_path,
        &existing_path,
        0,
        100,
        replay_clip::ClipMode::OriginalEvents,
        &[],
        1,
        &cancel,
        |_| {},
    )
    .err()
    .ok_or_else(|| io::Error::other("existing clip destination must be rejected"))?;
    match &error {
        replay_clip::ClipError::OutputExists { source } => {
            assert_eq!(source.kind(), io::ErrorKind::AlreadyExists);
        }
        other => {
            return Err(io::Error::other(format!(
                "expected ClipError::OutputExists, got {other:?}"
            ))
            .into());
        }
    }
    let source = std::error::Error::source(&error)
        .ok_or_else(|| io::Error::other("clip overwrite error must expose a source"))?;
    let io_source = source.downcast_ref::<io::Error>().ok_or_else(|| {
        io::Error::other(format!("clip overwrite source must be io::Error: {source}"))
    })?;
    assert_eq!(io_source.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(&existing_path)?, b"known-good");
    assert_no_partial_entries(tree.root())?;

    let mutated_source = tree.resolve(&p("mutated-source.mcap")?);
    fs::copy(&source_path, &mutated_source)?;
    let mutated_output = tree.resolve(&p("mutated-clip.mcap")?);
    let mutation_path = mutated_source.clone();
    let mutation_flag = Arc::new(AtomicBool::new(false));
    let mut mutation_failure: Option<io::Error> = None;
    let mutation_result = replay_clip::export_clip(
        &mutated_source,
        &mutated_output,
        0,
        100,
        replay_clip::ClipMode::OriginalEvents,
        &[],
        1,
        &cancel,
        |_| {
            if !mutation_flag.swap(true, Ordering::AcqRel) {
                let result = (|| -> io::Result<()> {
                    let mut file = OpenOptions::new().append(true).open(&mutation_path)?;
                    file.write_all(b"x")?;
                    file.sync_all()?;
                    Ok(())
                })();
                if let Err(failure) = result {
                    mutation_failure = Some(failure);
                }
            }
        },
    );
    if let Some(failure) = mutation_failure {
        return Err(failure.into());
    }
    let error = mutation_result
        .err()
        .ok_or_else(|| io::Error::other("mutated clip source must be rejected"))?;
    match &error {
        replay_clip::ClipError::ReplayRead { source } => {
            assert!(matches!(
                source,
                native_replay::NativeReplayError::SourceChanged
            ));
            let exposed = std::error::Error::source(&error)
                .and_then(|source| source.downcast_ref::<native_replay::NativeReplayError>());
            assert!(matches!(
                exposed,
                Some(native_replay::NativeReplayError::SourceChanged)
            ));
        }
        replay_clip::ClipError::SourceChanged => {
            assert!(std::error::Error::source(&error).is_none());
        }
        other => {
            return Err(io::Error::other(format!(
                "expected source-changed clip error, got {other:?}"
            ))
            .into());
        }
    }
    assert!(!mutated_output.exists());
    assert_no_partial_entries(tree.root())?;

    let preserved_source = tree.resolve(&p("preserved-source.mcap")?);
    fs::copy(&source_path, &preserved_source)?;
    let preserved_output = tree.resolve(&p("preserved-output.mcap")?);
    fs::write(&preserved_output, b"known-good")?;
    let preserved_mutation = preserved_source.clone();
    let preserved_flag = Arc::new(AtomicBool::new(false));
    let mut preserved_failure: Option<io::Error> = None;
    let preserved_result = replay_clip::export_clip(
        &preserved_source,
        &preserved_output,
        0,
        100,
        replay_clip::ClipMode::OriginalEvents,
        &[],
        1,
        &cancel,
        |_| {
            if !preserved_flag.swap(true, Ordering::AcqRel) {
                let result = (|| -> io::Result<()> {
                    let mut file = OpenOptions::new().append(true).open(&preserved_mutation)?;
                    file.write_all(b"x")?;
                    file.sync_all()?;
                    Ok(())
                })();
                if let Err(failure) = result {
                    preserved_failure = Some(failure);
                }
            }
        },
    );
    if let Some(failure) = preserved_failure {
        return Err(failure.into());
    }
    let error = preserved_result
        .err()
        .ok_or_else(|| io::Error::other("preserved clip source must be rejected"))?;
    match &error {
        replay_clip::ClipError::ReplayRead { source } => {
            assert!(matches!(
                source,
                native_replay::NativeReplayError::SourceChanged
            ));
            let exposed = std::error::Error::source(&error)
                .and_then(|source| source.downcast_ref::<native_replay::NativeReplayError>());
            assert!(matches!(
                exposed,
                Some(native_replay::NativeReplayError::SourceChanged)
            ));
        }
        replay_clip::ClipError::SourceChanged => {
            assert!(std::error::Error::source(&error).is_none());
        }
        other => {
            return Err(io::Error::other(format!(
                "expected source-changed clip error, got {other:?}"
            ))
            .into());
        }
    }
    assert_eq!(fs::read(&preserved_output)?, b"known-good");
    assert_no_partial_entries(tree.root())?;

    let source_bytes = encode_mcap_artifact(&[(McapChannel::Events, 100, b"source-events")]);
    let clip_bytes_sim = b"clip-payload-bytes";
    let mut vfs = fresh_vfs()?;
    vfs.create_dir(&p("clips")?)?;
    vfs.sync_dir(&VfsPath::root())?;
    let source = p("clips/source.mcap")?;
    vfs_write_durable(&mut vfs, &source, &source_bytes)?;
    let output = p("clips/out.mcap")?;
    let temporary = clip_temporary_path(&output, 42, 7)?;
    assert_eq!(temporary, p("clips/.out.mcap.42.7.partial")?);
    let request = ClipRequest {
        start_us: 0,
        end_us_exclusive: 100,
        mode: ClipMode::OriginalEvents,
        filter_count: 0,
        decoded_sensor_bytes: source_bytes.len() as u64,
        output_payload_bytes: clip_bytes_sim.len() as u64,
        limits: ClipLimits::default(),
    };
    let simulated_receipt = export_clip(
        &mut vfs,
        &source,
        &output,
        &temporary,
        &request,
        clip_bytes_sim,
        |_| Ok(()),
    )?;
    assert_eq!(simulated_receipt.bytes_written, clip_bytes_sim.len() as u64);
    assert_eq!(vfs.file_bytes(&output)?, clip_bytes_sim);
    assert!(vfs.symlink_metadata(&temporary).is_err());
    let expectation = FinalizationExpectation::new(FinalizationProtocol::ClipExport, &output)
        .with_staging(&temporary);
    FinalizationOracle::verify(&vfs, &expectation)?;
    vfs.crash();
    assert_eq!(vfs.file_bytes(&output)?, clip_bytes_sim);
    FinalizationOracle::verify(&vfs, &expectation)?;

    let existing = p("clips/existing.mcap")?;
    vfs_write_durable(&mut vfs, &existing, b"known-good")?;
    let temp_existing = clip_temporary_path(&existing, 42, 8)?;
    let error = export_clip(
        &mut vfs,
        &source,
        &existing,
        &temp_existing,
        &request,
        clip_bytes_sim,
        |_| Ok(()),
    )
    .err()
    .ok_or_else(|| io::Error::other("existing simulated clip destination must be rejected"))?;
    assert!(matches!(
        error.kind,
        FinalizationErrorKind::DestinationExists
    ));
    assert_eq!(vfs.file_bytes(&existing)?, b"known-good");
    assert!(vfs.symlink_metadata(&temp_existing).is_err());
    vfs.verify_invariants()?;
    Ok(())
}

#[test]
fn replay_index_production_codec_and_simulation_identity_parity_with_real_files()
-> Result<(), Box<dyn std::error::Error>> {
    let tree = TempTree::new("replay-index-production")?;
    let real_source = tree.resolve(&p("source.mcap")?);
    let mut recorder = NativeRecorder::start(
        &real_source,
        &production_device(),
        Some(&production_configuration()),
    )?;
    recorder.submit(production_batch(
        vec![
            NativeEvent {
                t_us: 100,
                x: 2,
                y: 3,
                on: true,
            },
            NativeEvent {
                t_us: 200,
                x: 4,
                y: 5,
                on: false,
            },
            NativeEvent {
                t_us: 250,
                x: 6,
                y: 7,
                on: true,
            },
        ],
        vec![NativeTrigger {
            t_us: 150,
            id: 3,
            rising: true,
        }],
        250,
    ))?;
    let recording_receipt = recorder.finish()?;
    let real_index = tree.resolve(&p("source.idx")?);
    let report = build_replay_index(&real_source, &real_index)?;
    let index_bytes = fs::read(&real_index)?;
    let production_summary = inspect_replay_index(&index_bytes)?;
    assert_eq!(
        index_bytes.get(..8),
        Some(PRODUCTION_INDEX_MAGIC.as_slice())
    );
    assert_eq!(PRODUCTION_INDEX_MAGIC, REPLAY_INDEX_MAGIC);
    assert_eq!(PRODUCTION_INDEX_VERSION, REPLAY_INDEX_VERSION);
    assert_eq!(REPLAY_INDEX_HEADER_BYTES, 140);
    assert_eq!(SIM_REPLAY_INDEX_HEADER_BYTES, 140);
    assert_eq!(production_summary.header.version, 3);
    assert_eq!(production_summary.header.header_bytes as usize, 140);
    assert_eq!(
        production_summary.header.event_count,
        recording_receipt.events_written
    );
    assert_eq!(
        production_summary.header.trigger_count,
        recording_receipt.triggers_written
    );
    assert_eq!(production_summary.header.event_count, 3);
    assert_eq!(production_summary.header.trigger_count, 1);
    assert_eq!(
        production_summary.header.source_size,
        fs::metadata(&real_source)?.len()
    );
    assert_eq!(
        production_summary.header.source_device,
        fs::metadata(&real_source)?.dev()
    );
    assert_eq!(
        production_summary.header.source_inode,
        fs::metadata(&real_source)?.ino()
    );
    assert_eq!(
        production_summary.header.sensor_start_us,
        report.sensor_start_us
    );
    assert_eq!(
        production_summary.header.sensor_end_us,
        report.sensor_end_us
    );
    assert_eq!(
        production_summary.header.message_count,
        report.message_count
    );
    assert_eq!(
        production_summary.header.chunk_count as usize,
        report.chunk_count
    );
    assert_eq!(
        production_summary.header.entry_count as usize,
        report.entry_count
    );
    assert_eq!(production_summary.file_bytes, index_bytes.len() as u64);

    let existing_index = tree.resolve(&p("existing.idx")?);
    real_write_new_file(&existing_index, b"known-good")?;
    let error = build_replay_index(&real_source, &existing_index)
        .err()
        .ok_or_else(|| io::Error::other("existing replay index destination must be rejected"))?;
    assert!(matches!(error, ReplayIndexError::DestinationExists { .. }));
    assert_eq!(fs::read(&existing_index)?, b"known-good");

    let mut bad_magic = index_bytes.clone();
    xor_byte(&mut bad_magic, 0, 0xff)?;
    assert!(matches!(
        inspect_replay_index(&bad_magic),
        Err(ReplayIndexError::InvalidMagic)
    ));
    let mut bad_activity = index_bytes.clone();
    let last = bad_activity.len() - 1;
    xor_byte(&mut bad_activity, last, 0xff)?;
    assert!(matches!(
        inspect_replay_index(&bad_activity),
        Err(ReplayIndexError::ActivityCrcMismatch { .. })
    ));
    let mut truncated = index_bytes.clone();
    truncated.truncate(truncated.len() - 1);
    assert!(matches!(
        inspect_replay_index(&truncated),
        Err(ReplayIndexError::ActivityLengthMismatch { .. })
    ));

    let source_bytes = encode_mcap_artifact(&[(McapChannel::Events, 200, b"index-source")]);
    let payload = b"index-payload";
    let mut vfs = fresh_vfs()?;
    vfs.create_dir(&p("idx")?)?;
    vfs.sync_dir(&VfsPath::root())?;
    let source = p("idx/source.mcap")?;
    vfs_write_durable(&mut vfs, &source, &source_bytes)?;
    vfs.sync_dir(&p("idx")?)?;
    let output = p("idx/source.idx")?;
    let receipt = write_replay_index(&mut vfs, &source, &output, payload, |_| Ok(()))?;
    let virtual_index = vfs.file_bytes(&output)?.to_vec();
    let simulated_summary = validate_replay_index_path(&vfs, &output)?;
    assert_eq!(
        check_parity_u64(
            "replay_index.version",
            u64::from(simulated_summary.header.version),
            u64::from(PRODUCTION_INDEX_VERSION)
        ),
        Ok(())
    );
    let simulated_magic = virtual_index
        .get(..8)
        .ok_or_else(|| io::Error::other("simulated replay index magic range is absent"))?;
    assert_eq!(
        check_parity_bytes(
            "replay_index.magic",
            simulated_magic,
            PRODUCTION_INDEX_MAGIC.as_slice()
        ),
        Ok(())
    );
    assert_eq!(
        check_parity_u64(
            "replay_index.header_bytes",
            u64::from(simulated_summary.header.header_bytes),
            SIM_REPLAY_INDEX_HEADER_BYTES as u64
        ),
        Ok(())
    );
    assert_eq!(
        check_parity_u64(
            "replay_index.source_size",
            simulated_summary.header.source_size,
            source_bytes.len() as u64
        ),
        Ok(())
    );
    assert_eq!(
        simulated_summary.header.entry_count,
        payload
            .len()
            .div_ceil(capture_sim::REPLAY_INDEX_ENTRY_BYTES) as u64
    );
    assert_eq!(
        simulated_summary.header.entry_count,
        receipt.summary.header.entry_count
    );
    assert_eq!(receipt.summary.file_bytes, virtual_index.len() as u64);
    let production_from_sim = inspect_replay_index(&virtual_index)?;
    assert_eq!(
        production_from_sim.header.source_size,
        simulated_summary.header.source_size
    );
    assert_eq!(
        production_from_sim.header.entry_count,
        simulated_summary.header.entry_count
    );
    assert_eq!(
        production_from_sim.header.entries_crc,
        simulated_summary.header.entries_crc
    );
    assert_eq!(
        production_from_sim.header.activity_crc,
        simulated_summary.header.activity_crc
    );
    assert_eq!(production_from_sim.file_bytes, simulated_summary.file_bytes);

    let mutated_source = p("idx/mutated.mcap")?;
    vfs_write_durable(&mut vfs, &mutated_source, &source_bytes)?;
    vfs.sync_dir(&p("idx")?)?;
    let mutated_output = p("idx/mutated.idx")?;
    let mutation_error =
        write_replay_index(&mut vfs, &mutated_source, &mutated_output, payload, |vfs| {
            (|| -> Result<(), StorageError> {
                let handle = vfs.open_append_file(&mutated_source, AppendOpen::Existing)?;
                vfs.write_all(handle, b"mutation")?;
                vfs.flush(handle)?;
                vfs.sync_file(handle)?;
                vfs.close(handle)?;
                Ok(())
            })()
            .map_err(|error| FinalizationError::storage(FinalizationStage::WriteArtifact, error))
        })
        .err()
        .ok_or_else(|| io::Error::other("mutated replay index must be rejected"))?;
    assert!(matches!(
        mutation_error.kind,
        FinalizationErrorKind::SourceChanged { .. }
    ));
    assert!(vfs.symlink_metadata(&mutated_output).is_err());
    let existing = p("idx/existing.idx")?;
    vfs_write_durable(&mut vfs, &existing, b"known-good")?;
    vfs.sync_dir(&p("idx")?)?;
    let collision = write_replay_index(&mut vfs, &source, &existing, payload, |_| Ok(()))
        .err()
        .ok_or_else(|| io::Error::other("existing replay index destination must be rejected"))?;
    assert!(matches!(
        collision.kind,
        FinalizationErrorKind::DestinationExists
    ));
    assert_eq!(vfs.file_bytes(&existing)?, b"known-good");
    FinalizationOracle::verify(
        &vfs,
        &FinalizationExpectation::new(FinalizationProtocol::ReplayIndex, &output),
    )?;
    vfs.crash();
    validate_replay_index_path(&vfs, &output)?;
    vfs.verify_invariants()?;
    Ok(())
}

#[test]
fn production_raw_evt3_evidence_rejects_preexisting_destination_without_overwrite()
-> Result<(), Box<dyn std::error::Error>> {
    let tree = TempTree::new("raw-existing")?;
    let real_path = tree.resolve(&p("trial.evt3")?);
    fs::write(&real_path, b"existing-evidence")?;
    let source = native_raw_evt3::SourceIdentity::new(
        native_raw_evt3::SourceKind::Camera,
        native_raw_evt3::SourceModel::PropheseeEvk4,
        "EVK4",
        "serial",
    )?;
    let geometry = native_raw_evt3::SensorGeometry::new(1_280, 720)?;
    let spec = RawEvt3Spec::new(source, geometry, 1_000, [0x5a; 16]);
    let err = match RawEvt3Writer::create(&real_path, spec, RawEvt3PoolConfig::default()) {
        Ok(_) => {
            return Err(io::Error::other("existing raw container must be rejected").into());
        }
        Err(error) => error,
    };
    assert!(matches!(
        err,
        native_raw_evt3::RawEvt3Error::AlreadyExists(_)
    ));
    assert_eq!(fs::read(&real_path)?, b"existing-evidence");
    Ok(())
}

#[test]
fn production_replay_protocol_codecs_align_with_simulated_decode_faults()
-> Result<(), Box<dyn std::error::Error>> {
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
        let packet = protocol::encode_command_with_path(kind.wire_kind(), path, 0)?;
        let decoded = protocol::decode_control(&packet)?;
        match decoded {
            protocol::ControlMessage::Command(command) => {
                assert_eq!(command.kind, kind);
                assert_eq!(command.path, path);
                assert_eq!(command.accumulation_ms, 0);
            }
            other => {
                return Err(
                    io::Error::other(format!("unexpected control message: {other:?}")).into(),
                );
            }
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
        let packet = protocol::encode_replay_command(&command)?;
        assert_eq!(
            protocol::decode_control(&packet)?,
            protocol::ControlMessage::Replay(command)
        );
    }

    let mut malformed = 16_u32.to_le_bytes().to_vec();
    malformed.extend_from_slice(&[0_u8; 16]);
    let mut truncated = 20_u32.to_le_bytes().to_vec();
    truncated.extend_from_slice(&[0_u8; 8]);
    let mut oversized = ((4 * 1024 * 1024 + 1) as u32).to_le_bytes().to_vec();
    oversized.extend_from_slice(&[0_u8; 8]);
    let unknown_enum = protocol::encode_command(protocol::wire::CommandKind(250))?;
    let malformed_packets = [
        ("malformed", malformed),
        ("truncated", truncated),
        ("oversized", oversized),
        ("unknown_enum", unknown_enum),
    ];
    for (kind, packet) in malformed_packets {
        let error = protocol::decode_control(&packet)
            .err()
            .ok_or_else(|| io::Error::other(format!("expected decode rejection for {kind}")))?;
        assert!(!error.message.is_empty(), "{kind}");
    }

    let plan = ScenarioPlan::default_for(ScenarioId::ReplayWorker);
    let report = run_scenario(SimSeed::new(9), &plan)?;
    assert_eq!(report.outcome, capture_sim::RunOutcome::Passed);
    let trace = String::from_utf8(report.trace.bytes.clone())?;
    for kind in ["malformed", "truncated", "oversized", "unknown_enum"] {
        assert!(
            trace.contains(&format!("event=decode_rejected kind={kind}")),
            "trace missing {kind}"
        );
    }
    let output = String::from_utf8(report.output.clone())?;
    assert!(output.contains("decode_rejections=4"));
    Ok(())
}

#[test]
fn cli_run_is_identical_across_working_directories_paths_and_plan_formatting()
-> Result<(), Box<dyn std::error::Error>> {
    let tree = TempTree::new("cli-parity")?;
    for &scenario in ScenarioId::ALL {
        let plan = ScenarioPlan::default_for(scenario);
        let canonical = plan.canonical_json()?;
        let first_dir = tree.resolve(&p(&format!("first-{}", scenario.name()))?);
        let second_dir = tree.resolve(&p(&format!("second-{}", scenario.name()))?);
        fs::create_dir_all(&first_dir)?;
        fs::create_dir_all(&second_dir)?;
        let first_plan = first_dir.join("alpha.plan.json");
        let second_plan = second_dir.join("beta-plan.json");
        fs::write(&first_plan, &canonical)?;
        fs::write(&second_plan, format!("\n  {canonical}\n"))?;
        let first_trace = first_dir.join("trace.log");
        let second_trace = second_dir.join("unrelated-trace.log");
        let run = |cwd: &Path,
                   plan_path: &Path,
                   trace_path: &Path|
         -> Result<Output, Box<dyn std::error::Error>> {
            let plan_path = plan_path
                .to_str()
                .ok_or_else(|| io::Error::other("plan path is not UTF-8"))?;
            let trace_path = trace_path
                .to_str()
                .ok_or_else(|| io::Error::other("trace path is not UTF-8"))?;
            let output = Command::new(env!("CARGO_BIN_EXE_capture-sim"))
                .current_dir(cwd)
                .args([
                    "run", "--seed", "17", "--plan", plan_path, "--trace", trace_path,
                ])
                .output()?;
            Ok(output)
        };
        let first = run(&first_dir, &first_plan, &first_trace)?;
        let second = run(&second_dir, &second_plan, &second_trace)?;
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
        let first_trace_bytes = fs::read(&first_trace)?;
        let second_trace_bytes = fs::read(&second_trace)?;
        assert_eq!(
            check_parity_bytes("cli_trace", &first_trace_bytes, &second_trace_bytes),
            Ok(())
        );
        let api = run_scenario(SimSeed::new(17), &plan)?;
        assert_eq!(first_trace_bytes, api.trace.bytes);
        let output = String::from_utf8(first.stdout.clone())?;
        assert!(output.contains(&format!("trace_sha256={}", api.trace.hash.to_hex())));
        assert!(output.contains(&format!("output_sha256={}", api.output_hash.to_hex())));
        assert!(output.contains(&format!("config_sha256={}", plan.config_hash()?.to_hex())));
    }
    Ok(())
}
