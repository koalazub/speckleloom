use std::env;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::Instant;

use app_service_core::{Settings, render_settings};
use capture_sim::{
    FinalizationExpectation, FinalizationOracle, FinalizationProtocol, FinalizationViolation,
    McapRecording, PiezoSample, PiezoSpoolWriter, RECORDING_MARKER_CONTENT,
    REPLAY_INDEX_ACTIVITY_BYTES, REPLAY_INDEX_CHANNEL_BYTES, REPLAY_INDEX_ENTRY_BYTES,
    REPLAY_INDEX_HEADER_BYTES, REPLAY_INDEX_MAGIC, REPLAY_INDEX_VERSION, Vfs, VfsPath,
    encode_piezo_batch, encode_raw_block_record, encode_raw_completion_record, encode_replay_index,
    recording_marker_paths, validate_replay_index, validate_settings_bytes,
};
use native_raw_evt3::{
    CompletionMarker, Evt3InitialState, Evt3TimestampStateError, RawEvt3Outcome, RawEvt3PoolConfig,
    RawEvt3Spec, RawEvt3Writer, RecoveredRecording, RecoveryOutcome, SensorGeometry, SourceIdentity,
    SourceKind, SourceModel, encode_evidence_block_record, encode_evidence_completion_record,
};
use native_recording::{
    INCOMPLETE_MARKER_CONTENT, NativeDeviceInfo, NativeRecorder, NativeRecordingConfiguration,
    recording_marker_path, recovery_marker_path,
};
use native_stream_types::{
    NativeBatch, NativeEvent, NativeTrigger, PiezoBatch, PiezoSample as ProductionPiezoSample,
    encode_piezo_batch as encode_production_piezo_batch,
};
use prophesee_events::replay_index::{
    REPLAY_INDEX_MAGIC as PRODUCTION_INDEX_MAGIC, ReplayIndexHeader as ProductionReplayIndexHeader,
    RrdOutput, RrdOutputError, build_replay_index, inspect_replay_index,
};

static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(1);

struct TempTree(PathBuf);

impl TempTree {
    fn new(label: &str) -> io::Result<Self> {
        let id = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let root = env::temp_dir().join(format!(
            "capture-sim-storage-parity-{}-{id}-{label}",
            std::process::id()
        ));
        fs::create_dir_all(&root)?;
        Ok(Self(root))
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!(
                "failed to remove temporary storage parity tree {}: {error}",
                self.0.display()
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
    production: &[u8],
) -> Result<(), ParityDrift> {
    if simulated == production {
        return Ok(());
    }
    let mismatch = match simulated
        .iter()
        .zip(production)
        .position(|(left, right)| left != right)
    {
        Some(mismatch) => mismatch,
        None => simulated.len().min(production.len()),
    };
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

fn p(input: &str) -> Result<VfsPath, Box<dyn std::error::Error>> {
    Ok(VfsPath::parse(input)?)
}

fn write_durable(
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

fn production_batch(samples: Vec<ProductionPiezoSample>) -> PiezoBatch {
    PiezoBatch { samples }
}

fn production_marker_content() -> &'static [u8] {
    INCOMPLETE_MARKER_CONTENT
}

#[test]
fn injected_codec_and_byte_drift_is_detected_against_production_encoders()
-> Result<(), Box<dyn std::error::Error>> {
    let payload = [1_u8, 2, 3, 4];
    let simulated_block = encode_raw_block_record(0, 2_000, 500, &payload)?;
    let production_block = encode_evidence_block_record(0, 2_000, 500, &payload);
    assert_eq!(
        check_parity_bytes("raw_evt3.block", &simulated_block, &production_block),
        Ok(())
    );
    let mut drifted_block = simulated_block.clone();
    xor_byte(&mut drifted_block, 20, 0x01)?;
    let error = check_parity_bytes("raw_evt3.block", &drifted_block, &production_block)
        .err()
        .ok_or_else(|| io::Error::other("drifted raw block must be rejected"))?;
    assert_eq!(error.field, "raw_evt3.block");
    assert!(error.detail.contains("offset 20"));
    let shifted_sequence = encode_raw_block_record(1, 2_000, 500, &payload)?;
    let sequence_error = check_parity_bytes(
        "raw_evt3.block.sequence",
        &shifted_sequence,
        &production_block,
    )
    .err()
    .ok_or_else(|| io::Error::other("shifted raw block sequence must be rejected"))?;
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
    xor_byte(&mut drifted_completion, 16, 0x01)?;
    let completion_error = check_parity_bytes(
        "raw_evt3.completion",
        &drifted_completion,
        &production_completion,
    )
    .err()
    .ok_or_else(|| io::Error::other("drifted raw completion must be rejected"))?;
    assert_eq!(completion_error.field, "raw_evt3.completion");
    assert!(completion_error.detail.contains("offset 16"));

    let sim_samples = [PiezoSample {
        device_us: 100,
        raw: 7,
        host_mono_ns: 1_000_000,
    }];
    let sim_payload = encode_piezo_batch(&sim_samples)?;
    let production_payload =
        encode_production_piezo_batch(&production_batch(vec![ProductionPiezoSample {
            device_us: 100,
            raw: 7,
            host_mono_ns: 1_000_000,
        }]))?;
    assert_eq!(
        check_parity_bytes("piezo.payload", &sim_payload, &production_payload),
        Ok(())
    );
    let drifted_samples = [PiezoSample {
        device_us: 100,
        raw: 8,
        host_mono_ns: 1_000_000,
    }];
    let drifted_payload = encode_piezo_batch(&drifted_samples)?;
    let piezo_error = check_parity_bytes("piezo.payload", &drifted_payload, &production_payload)
        .err()
        .ok_or_else(|| io::Error::other("drifted piezo payload must be rejected"))?;
    assert_eq!(piezo_error.field, "piezo.payload");
    assert!(piezo_error.detail.contains("offset 28"));

    let rendered = render_settings(&Settings::default());
    assert!(validate_settings_bytes(rendered.as_bytes()).is_ok());
    let production_settings = rendered.clone().into_bytes();
    let mut drifted_settings = rendered.into_bytes();
    let offset = drifted_settings
        .iter()
        .position(|byte| *byte == b'=')
        .ok_or_else(|| io::Error::other("rendered settings separator is absent"))?;
    let settings_byte = drifted_settings
        .get_mut(offset)
        .ok_or_else(|| io::Error::other(format!("settings byte offset {offset} is absent")))?;
    *settings_byte = b':';
    let settings_error =
        check_parity_bytes("settings", &drifted_settings, &production_settings)
            .err()
            .ok_or_else(|| io::Error::other("drifted settings must be rejected"))?;
    assert_eq!(settings_error.field, "settings");
    assert!(settings_error.detail.contains(&format!("offset {offset}")));
    assert!(validate_settings_bytes(&drifted_settings).is_err());
    Ok(())
}

#[test]
fn injected_count_and_spool_byte_drift_is_detected_against_production_spool()
-> Result<(), Box<dyn std::error::Error>> {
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
    let mut vfs = Vfs::new(capture_sim::StorageLimits::new(1_000_000, 500_000, 64, 8))?;
    vfs.create_dir(&p("rec")?)?;
    vfs.sync_dir(&VfsPath::root())?;
    let recording = p("rec/session.mcap")?;
    let spool = capture_sim::piezo_spool_path(&recording)?;
    let mut writer = PiezoSpoolWriter::create_new(&mut vfs, &recording)?;
    writer.append_batch(&mut vfs, &sim_samples)?;
    let receipt = writer.finish(&mut vfs)?;
    let simulated_bytes = vfs.file_bytes(&spool)?.to_vec();

    let tree = TempTree::new("spool-drift")?;
    let real_recording = tree.path("rec/session.mcap");
    fs::create_dir_all(
        real_recording
            .parent()
            .ok_or_else(|| io::Error::other("production spool recording has no parent directory"))?,
    )?;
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
        native_piezo::PiezoSpoolWriter::create_new(&real_recording)?;
    production_writer.append(&production_samples)?;
    let production_receipt = production_writer.finish()?;
    let production_bytes = fs::read(&real_spool)?;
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
    xor_byte(&mut drifted_bytes, last, 0x01)?;
    let byte_drift = check_parity_bytes("piezo_spool", &simulated_bytes, &drifted_bytes)
        .err()
        .ok_or_else(|| io::Error::other("drifted piezo spool bytes must be rejected"))?;
    assert_eq!(byte_drift.field, "piezo_spool");
    assert!(byte_drift.detail.contains("byte mismatch at offset"));
    let count_drift = check_parity_u64(
        "piezo_spool.records",
        receipt.records + 1,
        production_receipt.records,
    )
    .err()
    .ok_or_else(|| io::Error::other("drifted piezo record count must be rejected"))?;
    assert_eq!(count_drift.field, "piezo_spool.records");
    assert!(count_drift.detail.contains("simulated=2 production=1"));
    let payload_drift = check_parity_u64(
        "piezo_spool.payload_bytes",
        receipt.payload_bytes + 1,
        production_receipt.payload_bytes,
    )
    .err()
    .ok_or_else(|| io::Error::other("drifted piezo payload bytes must be rejected"))?;
    assert_eq!(payload_drift.field, "piezo_spool.payload_bytes");

    let raw_corrupt = tree.path("rec/truncated.piezo.partial");
    fs::write(
        &raw_corrupt,
        production_bytes
            .get(..production_bytes.len() - 1)
            .ok_or_else(|| io::Error::other("truncated production spool range is absent"))?,
    )?;
    assert!(matches!(
        native_piezo::read_spool(&raw_corrupt),
        Err(native_piezo::PiezoSpoolError::TruncatedPayload { .. })
    ));
    let sim_payload = encode_piezo_batch(&sim_samples)?;
    let mut sim_corrupt = (sim_payload.len() as u32).to_le_bytes().to_vec();
    sim_corrupt.extend_from_slice(
        sim_payload
            .get(..sim_payload.len() - 1)
            .ok_or_else(|| io::Error::other("truncated simulated spool range is absent"))?,
    );
    let bad_vfs_path = p("truncated.piezo.partial")?;
    let mut corrupt_vfs =
        Vfs::new(capture_sim::StorageLimits::new(1_000_000, 500_000, 64, 8))?;
    write_durable(&mut corrupt_vfs, &bad_vfs_path, &sim_corrupt)?;
    assert!(capture_sim::read_piezo_spool(&corrupt_vfs, &bad_vfs_path).is_err());
    vfs.crash();
    assert_eq!(vfs.file_bytes(&spool)?, simulated_bytes.as_slice());
    Ok(())
}

fn production_replay_index_header_from_sim(
    header: &capture_sim::ReplayIndexHeader,
) -> ProductionReplayIndexHeader {
    ProductionReplayIndexHeader {
        version: header.version,
        header_bytes: header.header_bytes,
        source_size: header.source_size,
        source_mtime_ns: header.source_mtime_ns,
        source_ctime_ns: header.source_ctime_ns,
        source_device: header.source_device,
        source_inode: header.source_inode,
        data_end_offset: header.data_end_offset,
        declared_crc: header.declared_crc,
        calculated_crc: header.calculated_crc,
        declared_crc_present: header.declared_crc_present,
        chunk_count: header.chunk_count,
        entry_count: header.entry_count,
        message_count: header.message_count,
        event_count: header.event_count,
        trigger_count: header.trigger_count,
        sensor_start_us: header.sensor_start_us,
        sensor_end_us: header.sensor_end_us,
        channel_count: header.channel_count,
        entries_crc: header.entries_crc,
        activity_crc: header.activity_crc,
    }
}

fn assert_replay_index_header_parity(
    simulated: &capture_sim::ReplayIndexHeader,
    production: &ProductionReplayIndexHeader,
) {
    assert_eq!(simulated.version, production.version);
    assert_eq!(simulated.header_bytes, production.header_bytes);
    assert_eq!(simulated.source_size, production.source_size);
    assert_eq!(simulated.source_mtime_ns, production.source_mtime_ns);
    assert_eq!(simulated.source_ctime_ns, production.source_ctime_ns);
    assert_eq!(simulated.source_device, production.source_device);
    assert_eq!(simulated.source_inode, production.source_inode);
    assert_eq!(simulated.data_end_offset, production.data_end_offset);
    assert_eq!(simulated.declared_crc, production.declared_crc);
    assert_eq!(simulated.calculated_crc, production.calculated_crc);
    assert_eq!(
        simulated.declared_crc_present,
        production.declared_crc_present
    );
    assert_eq!(simulated.chunk_count, production.chunk_count);
    assert_eq!(simulated.entry_count, production.entry_count);
    assert_eq!(simulated.message_count, production.message_count);
    assert_eq!(simulated.event_count, production.event_count);
    assert_eq!(simulated.trigger_count, production.trigger_count);
    assert_eq!(simulated.sensor_start_us, production.sensor_start_us);
    assert_eq!(simulated.sensor_end_us, production.sensor_end_us);
    assert_eq!(simulated.channel_count, production.channel_count);
    assert_eq!(simulated.entries_crc, production.entries_crc);
    assert_eq!(simulated.activity_crc, production.activity_crc);
}

#[test]
fn replay_index_simulated_and_production_codecs_consume_each_other_and_reject_real_layout_drift()
-> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(REPLAY_INDEX_HEADER_BYTES, 140);
    assert_eq!(REPLAY_INDEX_VERSION, 3);
    assert_eq!(REPLAY_INDEX_MAGIC, PRODUCTION_INDEX_MAGIC);
    let tree = TempTree::new("index-drift")?;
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
    )?;
    let index_path = tree.path("source.idx");
    let index_report = build_replay_index(&source, &index_path)?;
    assert_eq!(index_report.event_count, report.events);
    assert_eq!(index_report.trigger_count, report.triggers);
    let production_bytes = fs::read(&index_path)?;
    let production_summary = inspect_replay_index(&production_bytes)?;
    let production_header_bytes = production_summary.header.encode();
    assert_eq!(
        production_bytes.get(..REPLAY_INDEX_HEADER_BYTES),
        Some(production_header_bytes.as_slice())
    );

    let simulated_reads_production = validate_replay_index(&production_bytes)?;
    assert_replay_index_header_parity(
        &simulated_reads_production.header,
        &production_summary.header,
    );
    assert_eq!(
        simulated_reads_production.file_bytes,
        production_bytes.len() as u64
    );
    assert_eq!(
        simulated_reads_production.header.encode(),
        production_summary.header.encode()
    );
    assert_eq!(
        production_replay_index_header_from_sim(&simulated_reads_production.header).encode(),
        production_summary.header.encode()
    );

    let sim_payload = b"simulated-index-payload-with-sixty-four-bytes-for-entry-alignment";
    let sim_source_bytes =
        capture_sim::encode_mcap_artifact(&[(capture_sim::McapChannel::Events, 100, b"events")]);
    let mut vfs = Vfs::new(capture_sim::StorageLimits::new(1_000_000, 500_000, 64, 8))?;
    write_durable(&mut vfs, &p("source.mcap")?, &sim_source_bytes)?;
    vfs.sync_dir(&VfsPath::root())?;
    let receipt = capture_sim::write_replay_index(
        &mut vfs,
        &p("source.mcap")?,
        &p("source.idx")?,
        sim_payload,
        |_| Ok(()),
    )?;
    let simulated_index = vfs.file_bytes(&p("source.idx")?)?.to_vec();
    let simulated_summary =
        capture_sim::validate_replay_index_path(&vfs, &p("source.idx")?)?;
    assert_eq!(simulated_index.get(..8), Some(PRODUCTION_INDEX_MAGIC.as_slice()));
    let production_reads_simulation = inspect_replay_index(&simulated_index)?;
    assert_replay_index_header_parity(
        &simulated_summary.header,
        &production_reads_simulation.header,
    );
    assert_eq!(
        production_replay_index_header_from_sim(&simulated_summary.header),
        production_reads_simulation.header
    );
    assert_eq!(
        simulated_summary.header.encode(),
        production_reads_simulation.header.encode()
    );
    assert_eq!(
        simulated_index.len() as u64,
        REPLAY_INDEX_HEADER_BYTES as u64
            + simulated_summary.header.entry_count * REPLAY_INDEX_ENTRY_BYTES as u64
            + u64::from(simulated_summary.header.channel_count) * REPLAY_INDEX_CHANNEL_BYTES as u64
            + REPLAY_INDEX_ACTIVITY_BYTES as u64
    );
    assert_eq!(
        production_reads_simulation.file_bytes,
        simulated_index.len() as u64
    );
    assert_eq!(
        production_reads_simulation.header.source_size,
        sim_source_bytes.len() as u64
    );
    assert_eq!(
        production_reads_simulation.header.source_inode,
        receipt.identity.revision
    );
    assert_eq!(
        production_reads_simulation.header.entry_count,
        sim_payload.len().div_ceil(REPLAY_INDEX_ENTRY_BYTES) as u64
    );
    let reencoded = encode_replay_index(
        receipt.identity.size_bytes,
        &receipt.identity.digest,
        receipt.identity.revision,
        sim_payload,
    );
    assert_eq!(reencoded, simulated_index);
    assert!(inspect_replay_index(&reencoded).is_ok());

    let mut bad_magic = production_bytes.clone();
    xor_byte(&mut bad_magic, 0, 0xff)?;
    assert!(inspect_replay_index(&bad_magic).is_err());
    assert!(matches!(
        validate_replay_index(&bad_magic),
        Err(capture_sim::ArtifactViolation::ReplayIndexMagicMismatch)
    ));
    let mut bad_version = production_bytes.clone();
    bad_version
        .get_mut(8..12)
        .ok_or_else(|| io::Error::other("replay index version range is absent"))?
        .copy_from_slice(&99_u32.to_le_bytes());
    assert!(inspect_replay_index(&bad_version).is_err());
    assert!(matches!(
        validate_replay_index(&bad_version),
        Err(capture_sim::ArtifactViolation::ReplayIndexVersionMismatch { .. })
    ));
    let mut bad_header_len = production_bytes.clone();
    bad_header_len
        .get_mut(12..16)
        .ok_or_else(|| io::Error::other("replay index header length range is absent"))?
        .copy_from_slice(&71_u32.to_le_bytes());
    assert!(inspect_replay_index(&bad_header_len).is_err());
    assert!(matches!(
        validate_replay_index(&bad_header_len),
        Err(capture_sim::ArtifactViolation::ReplayIndexHeaderLengthMismatch { .. })
    ));
    let mut bad_entries = production_bytes.clone();
    xor_byte(&mut bad_entries, REPLAY_INDEX_HEADER_BYTES, 0x01)?;
    assert!(matches!(
        inspect_replay_index(&bad_entries),
        Err(prophesee_events::replay_index::ReplayIndexError::EntriesCrcMismatch { .. })
    ));
    assert!(matches!(
        validate_replay_index(&bad_entries),
        Err(capture_sim::ArtifactViolation::ReplayIndexEntriesCrcMismatch { .. })
    ));
    let mut bad_activity = production_bytes.clone();
    let last = bad_activity.len() - 1;
    xor_byte(&mut bad_activity, last, 0x01)?;
    assert!(matches!(
        inspect_replay_index(&bad_activity),
        Err(prophesee_events::replay_index::ReplayIndexError::ActivityCrcMismatch { .. })
    ));
    assert!(matches!(
        validate_replay_index(&bad_activity),
        Err(capture_sim::ArtifactViolation::ReplayIndexActivityCrcMismatch { .. })
    ));
    let mut truncated = production_bytes.clone();
    truncated.truncate(truncated.len() - 1);
    assert!(inspect_replay_index(&truncated).is_err());
    assert!(matches!(
        validate_replay_index(&truncated),
        Err(capture_sim::ArtifactViolation::ReplayIndexActivityLengthMismatch { .. })
    ));
    let entries_len = production_summary.header.entry_count as usize * REPLAY_INDEX_ENTRY_BYTES;
    let channels_len =
        production_summary.header.channel_count as usize * REPLAY_INDEX_CHANNEL_BYTES;
    let mut missing_entries = production_bytes.clone();
    missing_entries.truncate(REPLAY_INDEX_HEADER_BYTES + entries_len / 2);
    assert!(inspect_replay_index(&missing_entries).is_err());
    assert!(matches!(
        validate_replay_index(&missing_entries),
        Err(capture_sim::ArtifactViolation::ReplayIndexEntriesLengthMismatch { .. })
    ));
    let mut missing_channels = production_bytes.clone();
    missing_channels.truncate(REPLAY_INDEX_HEADER_BYTES + entries_len + channels_len / 2);
    assert!(inspect_replay_index(&missing_channels).is_err());
    assert!(matches!(
        validate_replay_index(&missing_channels),
        Err(capture_sim::ArtifactViolation::ReplayIndexChannelsLengthMismatch { .. })
    ));
    let mut drifted_header = production_summary.header;
    drifted_header.entry_count += 1;
    let mut drifted_entry_count = production_bytes.clone();
    drifted_entry_count
        .get_mut(..REPLAY_INDEX_HEADER_BYTES)
        .ok_or_else(|| io::Error::other("drifted replay index header range is absent"))?
        .copy_from_slice(&drifted_header.encode());
    assert!(inspect_replay_index(&drifted_entry_count).is_err());
    assert!(matches!(
        validate_replay_index(&drifted_entry_count),
        Err(capture_sim::ArtifactViolation::ReplayIndexActivityLengthMismatch { .. })
    ));
    let mut drifted_channel_header = production_summary.header;
    drifted_channel_header.channel_count += 1;
    let mut drifted_channel_count = production_bytes.clone();
    drifted_channel_count
        .get_mut(..REPLAY_INDEX_HEADER_BYTES)
        .ok_or_else(|| io::Error::other("drifted replay index header range is absent"))?
        .copy_from_slice(&drifted_channel_header.encode());
    assert!(inspect_replay_index(&drifted_channel_count).is_err());
    assert!(matches!(
        validate_replay_index(&drifted_channel_count),
        Err(capture_sim::ArtifactViolation::ReplayIndexActivityLengthMismatch { .. })
    ));
    vfs.verify_invariants()?;
    Ok(())
}

fn production_raw_spec() -> Result<RawEvt3Spec, Box<dyn std::error::Error>> {
    let source = SourceIdentity::new(
        SourceKind::Camera,
        SourceModel::PropheseeEvk4,
        "EVK4",
        "real-chain-parity",
    )?;
    Ok(RawEvt3Spec::new(
        source,
        SensorGeometry::new(1_280, 720)?,
        1_700_000_000_000_000_000,
        [0x5a; 16],
    ))
}

#[test]
fn real_filesystem_artifact_chains_preserve_ordered_cleanup_and_no_overwrite()
-> Result<(), Box<dyn std::error::Error>> {
    let tree = TempTree::new("real-chains")?;
    let raw_dir = tree.path("raw");
    fs::create_dir_all(&raw_dir)?;
    let raw_path = tree.path("raw/session.evt3");
    let writer = RawEvt3Writer::create(
        &raw_path,
        production_raw_spec()?,
        RawEvt3PoolConfig::default(),
    )?;
    writer.admit_block(
        native_raw_evt3::HostReceipt {
            unix_ns: 2_000,
            monotonic_ns: 500,
        },
        &[1, 2, 3, 4],
    )?;
    let raw_receipt = writer.finish();
    assert!(matches!(raw_receipt.outcome, RawEvt3Outcome::Complete(_)));
    let raw_bytes = fs::read(&raw_path)?;
    let recovered = RecoveredRecording::read(&raw_path)?;
    assert_eq!(recovered.blocks.len(), 1);
    assert!(matches!(recovered.outcome, RecoveryOutcome::Complete(_)));
    assert!(matches!(
        RawEvt3Writer::create(
            &raw_path,
            production_raw_spec()?,
            RawEvt3PoolConfig::default()
        ),
        Err(native_raw_evt3::RawEvt3Error::AlreadyExists(_))
    ));
    assert_eq!(fs::read(&raw_path)?, raw_bytes);
    let prepared_path = tree.path("raw/unstarted.evt3");
    let prepared = RawEvt3Writer::prepare(
        &prepared_path,
        production_raw_spec()?,
        RawEvt3PoolConfig::default(),
    )?;
    assert!(prepared_path.exists());
    drop(prepared);
    assert!(!prepared_path.exists());
    let invalid_path = tree.path("raw/invalid-start.evt3");
    let prepared = RawEvt3Writer::prepare(
        &invalid_path,
        production_raw_spec()?,
        RawEvt3PoolConfig::default(),
    )?;
    let invalid_state = Evt3InitialState {
        sensor_time_us: 1,
        overflows: 0,
        previous_msb_t: 5_000,
        previous_lsb_t: 0,
        x: 0,
        y: 0,
        polarity_on: false,
    };
    assert!(matches!(
        prepared.start(None, Some(invalid_state)),
        Err(native_raw_evt3::RawEvt3Error::InvalidTimestampState(
            Evt3TimestampStateError::TimestampFieldsOutOfRange
        ))
    ));
    assert!(!invalid_path.exists());
    let mut raw_names = fs::read_dir(&raw_dir)?
        .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
        .collect::<Result<Vec<_>, io::Error>>()?;
    raw_names.sort();
    assert_eq!(raw_names, vec!["session.evt3".to_owned()]);

    let mcap_dir = tree.path("mcap");
    fs::create_dir_all(&mcap_dir)?;
    let mcap_path = tree.path("mcap/session.mcap");
    let device = NativeDeviceInfo {
        name: "real-chain-device".into(),
        serial: "real-chain-serial".into(),
        width: 16,
        height: 16,
    };
    let configuration = NativeRecordingConfiguration {
        attachments: Vec::new(),
        metadata: vec![("source_kind".into(), "synthetic".into())],
    };
    let mut recorder = NativeRecorder::start(&mcap_path, &device, Some(&configuration))?;
    assert_eq!(
        fs::read(recording_marker_path(&mcap_path))?,
        INCOMPLETE_MARKER_CONTENT
    );
    recorder.submit(Arc::new(NativeBatch {
        events: vec![NativeEvent {
            t_us: 100,
            x: 2,
            y: 3,
            on: true,
        }],
        triggers: vec![NativeTrigger {
            t_us: 150,
            id: 3,
            rising: true,
        }],
        sensor_clock_us: 150,
        received_at: Instant::now(),
        health: None,
    }))?;
    recorder.finish()?;
    assert!(!recording_marker_path(&mcap_path).exists());
    assert!(!recovery_marker_path(&mcap_path).exists());
    let mcap_bytes = fs::read(&mcap_path)?;
    assert!(mcap_bytes.len() > 8);
    let existing_mcap = tree.path("mcap/existing.mcap");
    fs::write(&existing_mcap, b"known-good")?;
    assert!(NativeRecorder::start(&existing_mcap, &device, Some(&configuration)).is_err());
    assert_eq!(fs::read(&existing_mcap)?, b"known-good");
    assert!(!recording_marker_path(&existing_mcap).exists());
    let blocked_mcap = tree.path("mcap/blocked.mcap");
    let blocked_marker = recording_marker_path(&blocked_mcap);
    let blocked_recovery = recovery_marker_path(&blocked_mcap);
    fs::write(&blocked_mcap, b"partial-recording")?;
    fs::write(&blocked_marker, INCOMPLETE_MARKER_CONTENT)?;
    fs::hard_link(&blocked_marker, &blocked_recovery)?;
    assert!(NativeRecorder::start(&blocked_mcap, &device, Some(&configuration)).is_err());
    assert_eq!(fs::read(&blocked_mcap)?, b"partial-recording");
    assert_eq!(
        fs::read(&blocked_marker)?,
        INCOMPLETE_MARKER_CONTENT
    );
    assert!(blocked_recovery.exists());
    native_recording::discard_incomplete_output(&blocked_mcap)?;
    assert!(!blocked_marker.exists());
    assert!(!blocked_recovery.exists());
    assert!(!blocked_mcap.exists());
    let index_path = tree.path("mcap/session.idx");
    let index_report = build_replay_index(&mcap_path, &index_path)?;
    assert_eq!(index_report.event_count, 1);
    let index_bytes = fs::read(&index_path)?;
    assert_eq!(
        inspect_replay_index(&index_bytes)?.file_bytes,
        index_bytes.len() as u64
    );
    assert!(matches!(
        build_replay_index(&mcap_path, &index_path),
        Err(prophesee_events::replay_index::ReplayIndexError::DestinationExists { .. })
    ));
    assert_eq!(fs::read(&index_path)?, index_bytes);

    let piezo_dir = tree.path("piezo");
    fs::create_dir_all(&piezo_dir)?;
    let piezo_recording = tree.path("piezo/session.mcap");
    let spool_path = native_piezo::spool_path(&piezo_recording);
    let first_batch = PiezoBatch {
        samples: vec![ProductionPiezoSample {
            device_us: 100,
            raw: 7,
            host_mono_ns: 1_000_000,
        }],
    };
    let second_batch = PiezoBatch {
        samples: vec![ProductionPiezoSample {
            device_us: 140,
            raw: 8,
            host_mono_ns: 1_100_000,
        }],
    };
    let mut spool = native_piezo::PiezoSpoolWriter::create_new(&piezo_recording)?;
    spool.append(&first_batch)?;
    let spool_receipt = spool.finish()?;
    let spool_bytes = fs::read(&spool_path)?;
    assert_eq!(spool_receipt.file_bytes, spool_bytes.len() as u64);
    assert_eq!(native_piezo::read_spool(&spool_path)?.records, 1);
    assert!(matches!(
        native_piezo::PiezoSpoolWriter::create_new(&piezo_recording),
        Err(native_piezo::PiezoSpoolError::DestinationExists { .. })
    ));
    assert_eq!(fs::read(&spool_path)?, spool_bytes);
    let mut preserved = native_piezo::PiezoSpoolWriter::open(&piezo_recording)?;
    preserved.append(&second_batch)?;
    preserved.preserve()?;
    assert_eq!(native_piezo::read_spool(&spool_path)?.records, 2);
    let discarded = native_piezo::PiezoSpoolWriter::open(&piezo_recording)?;
    discarded.discard()?;
    assert!(!spool_path.exists());
    let piezo_names = fs::read_dir(&piezo_dir)?
        .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
        .collect::<Result<Vec<_>, io::Error>>()?;
    assert!(piezo_names.is_empty(), "{piezo_names:?}");

    let rrd_dir = tree.path("rrd");
    fs::create_dir_all(&rrd_dir)?;
    let rrd_path = tree.path("rrd/final.rrd");
    let mut output = RrdOutput::create(&rrd_path, 1024)?;
    let staging = output
        .path()
        .parent()
        .ok_or_else(|| io::Error::other("RRD output has no parent directory"))?
        .to_path_buf();
    fs::write(output.path(), b"rrd-final-bytes")?;
    let published = output.commit()?;
    assert_eq!(published, 15);
    drop(output);
    assert!(!staging.exists());
    assert_eq!(fs::read(&rrd_path)?, b"rrd-final-bytes");
    let existing_rrd = tree.path("rrd/existing.rrd");
    fs::write(&existing_rrd, b"known-good")?;
    assert!(matches!(
        RrdOutput::create(&existing_rrd, 1024),
        Err(RrdOutputError::DestinationExists { .. })
    ));
    assert_eq!(fs::read(&existing_rrd)?, b"known-good");
    let abandoned_path = tree.path("rrd/abandoned.rrd");
    let mut abandoned = RrdOutput::create(&abandoned_path, 4)?;
    let abandoned_staging = abandoned
        .path()
        .parent()
        .ok_or_else(|| io::Error::other("abandoned RRD output has no parent directory"))?
        .to_path_buf();
    fs::write(abandoned.path(), b"too large")?;
    assert!(matches!(
        abandoned.commit(),
        Err(RrdOutputError::BudgetExceeded { .. })
    ));
    drop(abandoned);
    assert!(!abandoned_path.exists());
    assert!(!abandoned_staging.exists());
    let rrd_names = fs::read_dir(&rrd_dir)?
        .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
        .collect::<Result<Vec<_>, io::Error>>()?;
    assert_eq!(rrd_names.len(), 2, "{rrd_names:?}");
    Ok(())
}

#[test]
fn injected_durability_marker_and_link_drift_is_detected_by_oracle()
-> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(
        check_parity_bytes(
            "recording_marker",
            RECORDING_MARKER_CONTENT,
            production_marker_content()
        ),
        Ok(())
    );
    let mut drifted_marker = RECORDING_MARKER_CONTENT.to_vec();
    xor_byte(&mut drifted_marker, 0, 0x01)?;
    let marker_error = check_parity_bytes(
        "recording_marker",
        &drifted_marker,
        production_marker_content(),
    )
    .err()
    .ok_or_else(|| io::Error::other("drifted recording marker must be rejected"))?;
    assert_eq!(marker_error.field, "recording_marker");
    assert!(marker_error.detail.contains("offset 0"));

    let tree = TempTree::new("marker-drift")?;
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
    )?;
    let marker_path = recording_marker_path(&production_path);
    assert_eq!(fs::read(&marker_path)?, RECORDING_MARKER_CONTENT);
    assert!(!recovery_marker_path(&production_path).exists());
    recorder.finish()?;
    assert!(!marker_path.exists());
    assert!(!recovery_marker_path(&production_path).exists());

    let mut vfs = Vfs::new(capture_sim::StorageLimits::new(1_000_000, 500_000, 64, 8))?;
    vfs.create_dir(&p("rec")?)?;
    vfs.sync_dir(&VfsPath::root())?;
    let sim_recording = p("rec/session.mcap")?;
    let simulated = McapRecording::create(&mut vfs, &sim_recording)?;
    let marker_paths = recording_marker_paths(&sim_recording)?;
    assert_eq!(
        check_parity_bytes(
            "recording_marker",
            vfs.file_bytes(&marker_paths.marker)?,
            production_marker_content()
        ),
        Ok(())
    );
    simulated.discard(&mut vfs)?;
    assert!(vfs.symlink_metadata(&marker_paths.marker).is_err());

    let artifact = p("artifact.idx")?;
    write_durable(&mut vfs, &artifact, b"payload")?;
    vfs.sync_dir(&VfsPath::root())?;
    let expectation = FinalizationExpectation::new(FinalizationProtocol::ReplayIndex, &artifact);
    FinalizationOracle::verify(&vfs, &expectation)?;
    vfs.crash();
    FinalizationOracle::verify(&vfs, &expectation)?;

    let unsynced_dir = p("unsynced")?;
    vfs.create_dir(&unsynced_dir)?;
    let drifted_artifact = p("unsynced/artifact.idx")?;
    write_durable(&mut vfs, &drifted_artifact, b"payload")?;
    let drifted_expectation =
        FinalizationExpectation::new(FinalizationProtocol::ReplayIndex, &drifted_artifact);
    let link_violation = FinalizationOracle::verify(&vfs, &drifted_expectation)
        .err()
        .ok_or_else(|| io::Error::other("unsynced artifact must be rejected"))?;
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

    let marker_artifact = p("artifact.idx")?;
    let marker_only = p("artifact.idx.incomplete")?;
    write_durable(&mut vfs, &marker_only, b"effectively-incomplete-marker")?;
    vfs.sync_dir(&VfsPath::root())?;
    vfs.remove_file(&marker_only)?;
    let marker_expectation =
        FinalizationExpectation::new(FinalizationProtocol::ReplayIndex, &marker_artifact)
            .with_marker(&marker_only);
    assert!(matches!(
        FinalizationOracle::verify(&vfs, &marker_expectation),
        Err(FinalizationViolation::MarkerStillPresent { .. })
    ));
    vfs.sync_dir(&VfsPath::root())?;
    FinalizationOracle::verify(&vfs, &marker_expectation)?;
    vfs.verify_invariants()?;
    Ok(())
}
