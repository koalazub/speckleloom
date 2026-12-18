use super::*;
use crate::clock::{SimClock, SimDuration, SimTime};
use crate::kernel::ActorId;
use crate::rng::{RngDomain, RngStream, SimSeed};

fn p(input: &str) -> VfsPath {
    VfsPath::parse(input).unwrap()
}

fn big_limits() -> StorageLimits {
    StorageLimits::new(1_000_000, 500_000, 256, 64)
}

fn write_durable_file(vfs: &mut Vfs, path: &VfsPath, bytes: &[u8]) {
    let handle = vfs.create_new_file(path).unwrap();
    vfs.write_all(handle, bytes).unwrap();
    vfs.flush(handle).unwrap();
    vfs.sync_file(handle).unwrap();
    vfs.close(handle).unwrap();
}

fn write_mcap_source(vfs: &mut Vfs, path: &VfsPath, payload: &[u8]) {
    let bytes = encode_mcap_artifact(&[(McapChannel::Events, 100, payload)]);
    write_durable_file(vfs, path, &bytes);
    let parent = path.parent().unwrap_or_else(VfsPath::root);
    vfs.sync_dir(&parent).unwrap();
}

fn rule(operation: VfsOperation, path: Option<VfsPath>, outcome: FaultOutcome) -> FaultRule {
    FaultRule {
        trigger: FaultTrigger::Operation {
            operation,
            path,
            occurrence: 1,
        },
        outcome,
    }
}

#[test]
fn paths_limits_and_operation_validation() {
    assert_eq!(VfsPath::parse("").unwrap().as_str(), "");
    assert_eq!(VfsPath::parse("/abs"), Err(PathError::AbsolutePath));
    assert_eq!(VfsPath::parse("a//b"), Err(PathError::EmptyComponent));
    assert_eq!(VfsPath::parse("a/../b"), Err(PathError::ParentComponent));
    let path = p("dir/recording.mcap");
    assert_eq!(path.file_name(), Some("recording.mcap"));
    assert_eq!(path.extension(), Some("mcap"));
    assert_eq!(path.parent(), Some(p("dir")));
    assert_eq!(
        path.with_extension("evt3").unwrap(),
        p("dir/recording.evt3")
    );
    assert_eq!(
        path.with_suffix(".incomplete").unwrap(),
        p("dir/recording.mcap.incomplete")
    );
    assert_eq!(p("top").parent(), Some(VfsPath::root()));
    assert_eq!(VfsPath::root().parent(), None);
    assert_eq!(
        StorageLimits::new(0, 1, 1, 1),
        StorageLimits::new(0, 1, 1, 1)
    );
    assert!(Vfs::new(StorageLimits::new(0, 1, 1, 1)).is_err());
    assert!(Vfs::new(StorageLimits::new(10, 11, 1, 1)).is_err());
    assert!(Vfs::new(StorageLimits::new(10, 10, 0, 1)).is_err());
    assert!(Vfs::new(StorageLimits::new(10, 10, 1, 0)).is_err());
    let mut vfs = Vfs::new(big_limits()).unwrap();
    assert!(vfs.verify_invariants().is_ok());
    assert!(vfs.create_dir(&VfsPath::root()).is_err());
    assert!(matches!(
        vfs.metadata(&p("missing")),
        Err(StorageError::NotFound {
            operation: VfsOperation::Inspect,
            ..
        })
    ));
}

#[test]
fn durable_crash_model_truncates_and_discards_unsynced_state() {
    let mut vfs = Vfs::new(big_limits()).unwrap();
    vfs.create_dir(&p("recordings")).unwrap();
    vfs.sync_dir(&VfsPath::root()).unwrap();
    let artifact = p("recordings/session.bin");
    let handle = vfs.create_new_file(&artifact).unwrap();
    vfs.sync_dir(&p("recordings")).unwrap();
    vfs.write_all(handle, b"durable").unwrap();
    vfs.flush(handle).unwrap();
    vfs.sync_file(handle).unwrap();
    vfs.write_all(handle, b"-volatile").unwrap();
    let report = vfs.crash();
    assert_eq!(report.discarded_handles, 1);
    assert_eq!(report.truncated_files, 1);
    assert_eq!(report.lost_volatile_bytes, 9);
    assert_eq!(vfs.file_bytes(&artifact).unwrap(), b"durable");
    assert_eq!(
        vfs.close(handle),
        Err(StorageError::InvalidHandle { handle })
    );
    vfs.verify_invariants().unwrap();

    let unsynced = p("recordings/unsynced.bin");
    let handle = vfs.create_new_file(&unsynced).unwrap();
    vfs.write_all(handle, b"x").unwrap();
    vfs.sync_file(handle).unwrap();
    let report = vfs.crash();
    assert_eq!(report.discarded_files, 1);
    assert_eq!(report.discarded_bytes, 1);
    assert!(vfs.symlink_metadata(&unsynced).is_err());
    vfs.verify_invariants().unwrap();
}

#[test]
fn enospc_is_typed_for_file_and_device_capacity() {
    let mut vfs = Vfs::new(StorageLimits::new(16, 8, 8, 4)).unwrap();
    let first = vfs.create_new_file(&p("a")).unwrap();
    vfs.write_all(first, b"12345678").unwrap();
    vfs.flush(first).unwrap();
    vfs.sync_file(first).unwrap();
    vfs.close(first).unwrap();
    let second = vfs.create_new_file(&p("b")).unwrap();
    let error = vfs.write_all(second, b"123456789").unwrap_err();
    assert!(matches!(
        error,
        StorageError::NoSpace {
            resource: StorageResource::FileBytes,
            limit_bytes: 8,
            used_bytes: 0,
            ..
        }
    ));
    assert_eq!(vfs.metadata(&p("b")).unwrap().size_bytes, 0);
    vfs.write_all(second, b"12345678").unwrap();
    let error = vfs.write_all(second, b"x").unwrap_err();
    assert!(matches!(
        error,
        StorageError::NoSpace {
            resource: StorageResource::DeviceBytes,
            limit_bytes: 16,
            used_bytes: 16,
            ..
        }
    ));
    assert_eq!(vfs.file_bytes(&p("b")).unwrap(), b"12345678");
    let accounting = vfs.verify_invariants().unwrap();
    assert_eq!(accounting.total_file_bytes, 16);
    assert_eq!(accounting.peak_file_bytes, 16);
    assert!(accounting.volatile_file_bytes >= 8);
    vfs.close(second).unwrap();
}

#[test]
fn injected_io_short_write_and_crash_faults_are_deterministic() {
    let plan = FaultPlan::new(vec![
        rule(
            VfsOperation::Write,
            Some(p("io.bin")),
            FaultOutcome::IoError {
                class: IoErrorClass::Uncategorized,
            },
        ),
        rule(
            VfsOperation::Write,
            Some(p("short.bin")),
            FaultOutcome::ShortWrite { accepted_bytes: 3 },
        ),
        rule(
            VfsOperation::SyncFile,
            Some(p("before.bin")),
            FaultOutcome::CrashBefore,
        ),
        rule(
            VfsOperation::SyncFile,
            Some(p("after.bin")),
            FaultOutcome::CrashAfter,
        ),
    ])
    .unwrap();
    let mut vfs = Vfs::with_faults(big_limits(), plan).unwrap();

    let io_handle = vfs.create_new_file(&p("io.bin")).unwrap();
    let error = vfs.write_all(io_handle, b"abc").unwrap_err();
    assert!(matches!(
        error,
        StorageError::Io {
            operation: VfsOperation::Write,
            class: IoErrorClass::Uncategorized,
            ..
        }
    ));
    assert_eq!(vfs.metadata(&p("io.bin")).unwrap().size_bytes, 0);

    let short_handle = vfs.create_new_file(&p("short.bin")).unwrap();
    let error = vfs.write_all(short_handle, b"abcde").unwrap_err();
    assert!(matches!(
        error,
        StorageError::ShortWrite {
            requested_bytes: 5,
            written_bytes: 3,
            ..
        }
    ));
    assert_eq!(vfs.file_bytes(&p("short.bin")).unwrap(), b"abc");
    assert_eq!(vfs.accounting().short_writes, 1);

    let before_handle = vfs.create_new_file(&p("before.bin")).unwrap();
    vfs.write_all(before_handle, b"abc").unwrap();
    vfs.flush(before_handle).unwrap();
    vfs.sync_dir(&VfsPath::root()).unwrap();
    let error = vfs.sync_file(before_handle).unwrap_err();
    assert!(matches!(error, StorageError::Crashed { .. }));
    assert_eq!(vfs.file_bytes(&p("before.bin")).unwrap(), b"");
    assert_eq!(vfs.accounting().crashes, 1);

    let after_handle = vfs.create_new_file(&p("after.bin")).unwrap();
    vfs.write_all(after_handle, b"xyz").unwrap();
    vfs.flush(after_handle).unwrap();
    vfs.sync_dir(&VfsPath::root()).unwrap();
    vfs.sync_file(after_handle).unwrap();
    assert_eq!(vfs.file_bytes(&p("after.bin")).unwrap(), b"xyz");
    assert_eq!(vfs.accounting().crashes, 2);
    let accounting = vfs.verify_invariants().unwrap();
    assert_eq!(accounting.injected_faults, 4);
    assert!(
        vfs.operation_history()
            .iter()
            .any(|record| record.result == StorageOperationResult::InjectedIo)
    );
    assert!(
        vfs.operation_history()
            .iter()
            .any(|record| record.result == StorageOperationResult::ShortWrite)
    );
    assert!(
        vfs.operation_history()
            .iter()
            .any(|record| record.result == StorageOperationResult::Crashed)
    );
}

#[test]
fn hardlinks_symlinks_rename_and_collision_invariants_hold() {
    let mut vfs = Vfs::new(big_limits()).unwrap();
    vfs.create_dir(&p("dir")).unwrap();
    vfs.sync_dir(&VfsPath::root()).unwrap();
    let original = p("dir/original.bin");
    write_durable_file(&mut vfs, &original, b"shared");
    vfs.sync_dir(&p("dir")).unwrap();
    let link = p("dir/link.bin");
    vfs.hard_link(&original, &link).unwrap();
    assert_eq!(vfs.file_bytes(&link).unwrap(), b"shared");
    assert_eq!(vfs.metadata(&link).unwrap().live_links, 2);
    let accounting = vfs.verify_invariants().unwrap();
    assert_eq!(accounting.total_file_bytes, 6);
    assert_eq!(accounting.file_inodes, 1);
    assert_eq!(accounting.hardlinks, 1);
    vfs.remove_file(&original).unwrap();
    assert_eq!(vfs.file_bytes(&link).unwrap(), b"shared");
    vfs.verify_invariants().unwrap();

    let dangling = p("dir/dangling");
    vfs.symlink(&p("dir/missing"), &dangling).unwrap();
    assert_eq!(
        vfs.symlink_metadata(&dangling).unwrap().kind,
        NodeKind::Symlink
    );
    assert!(matches!(
        vfs.metadata(&dangling),
        Err(StorageError::NotFound { .. })
    ));
    assert!(matches!(
        vfs.create_new_file(&dangling),
        Err(StorageError::AlreadyExists { .. })
    ));
    assert!(matches!(
        vfs.hard_link(&dangling, &p("dir/new-link")),
        Err(StorageError::NotRegularFile { .. })
    ));
    assert_eq!(
        vfs.symlink_metadata(&dangling).unwrap().kind,
        NodeKind::Symlink
    );
    vfs.remove_file(&dangling).unwrap();
    assert!(vfs.symlink_metadata(&dangling).is_err());

    let collision = p("dir/collision.bin");
    write_durable_file(&mut vfs, &collision, b"keep");
    let temporary = p("dir/temp.bin");
    write_durable_file(&mut vfs, &temporary, b"new");
    assert!(matches!(
        vfs.rename_no_replace(&temporary, &collision),
        Err(StorageError::AlreadyExists { .. })
    ));
    assert_eq!(vfs.file_bytes(&collision).unwrap(), b"keep");
    assert_eq!(vfs.file_bytes(&temporary).unwrap(), b"new");
    vfs.rename(&temporary, &collision).unwrap();
    assert_eq!(vfs.file_bytes(&collision).unwrap(), b"new");
    assert!(vfs.symlink_metadata(&temporary).is_err());
    vfs.sync_dir(&p("dir")).unwrap();
    vfs.verify_invariants().unwrap();
}

#[test]
fn mcap_recording_commits_marker_and_rejects_short_append() {
    let mut vfs = Vfs::new(big_limits()).unwrap();
    vfs.create_dir(&p("rec")).unwrap();
    vfs.sync_dir(&VfsPath::root()).unwrap();
    let path = p("rec/session.mcap");
    let mut recording = McapRecording::create(&mut vfs, &path).unwrap();
    assert!(matches!(
        recording.state(),
        McapRecordingState::Recording { .. }
    ));
    recording
        .append_record(&mut vfs, McapChannel::Events, 100, b"events")
        .unwrap();
    recording
        .append_record(&mut vfs, McapChannel::Triggers, 200, b"trig")
        .unwrap();
    let marker_paths = recording_marker_paths(&path).unwrap();
    let receipt = recording.finalize(&mut vfs, 12_345).unwrap();
    assert_eq!(receipt.records, 2);
    assert_eq!(receipt.payload_bytes, 10);
    assert_eq!(receipt.marker_state, RecordingMarkerState::Committed);
    assert!(matches!(
        recording.state(),
        McapRecordingState::Committed { .. }
    ));
    let summary = validate_mcap_path(&vfs, &path).unwrap();
    assert_eq!(summary.records, 2);
    assert_eq!(summary.payload_bytes, 10);
    assert!(!vfs.path_has_open_handle(&path));
    let expectation =
        FinalizationExpectation::new(FinalizationProtocol::NativeRecordingMcap, &path)
            .with_marker(&marker_paths.marker)
            .with_recovery(&marker_paths.recovery);
    FinalizationOracle::verify(&vfs, &expectation).unwrap();
    vfs.crash();
    validate_mcap_path(&vfs, &path).unwrap();
    assert!(vfs.symlink_metadata(&marker_paths.marker).is_err());
    assert!(vfs.symlink_metadata(&marker_paths.recovery).is_err());
    FinalizationOracle::verify(&vfs, &expectation).unwrap();

    let discarded = p("rec/discarded.mcap");
    let discarded_marker = recording_marker_paths(&discarded).unwrap();
    let recording = McapRecording::create(&mut vfs, &discarded).unwrap();
    recording.discard(&mut vfs).unwrap();
    assert!(vfs.symlink_metadata(&discarded).is_err());
    assert!(vfs.symlink_metadata(&discarded_marker.marker).is_err());
    assert!(vfs.symlink_metadata(&discarded_marker.recovery).is_err());

    let faulted = p("rec/faulted.mcap");
    let faulted_marker = recording_marker_paths(&faulted).unwrap();
    let plan = FaultPlan::new(vec![FaultRule {
        trigger: FaultTrigger::Operation {
            operation: VfsOperation::Write,
            path: Some(faulted.clone()),
            occurrence: 2,
        },
        outcome: FaultOutcome::ShortWrite { accepted_bytes: 2 },
    }])
    .unwrap();
    vfs.set_fault_plan(plan);
    let mut recording = McapRecording::create(&mut vfs, &faulted).unwrap();
    let error = recording
        .append_record(&mut vfs, McapChannel::Events, 100, b"partial")
        .unwrap_err();
    assert!(matches!(
        &error.cause,
        Some(StorageError::ShortWrite {
            written_bytes: 2,
            ..
        })
    ));
    assert!(matches!(
        recording.state(),
        McapRecordingState::Failed { .. }
    ));
    let error = recording.finalize(&mut vfs, 1).unwrap_err();
    assert_eq!(error.stage, FinalizationStage::WriteArtifact);
    assert!(vfs.symlink_metadata(&faulted).is_ok());
    assert!(vfs.symlink_metadata(&faulted_marker.marker).is_ok());
    recording.discard(&mut vfs).unwrap();
    assert!(vfs.symlink_metadata(&faulted).is_err());
    assert!(vfs.symlink_metadata(&faulted_marker.marker).is_err());
    assert!(vfs.symlink_metadata(&faulted_marker.recovery).is_err());
    vfs.verify_invariants().unwrap();
}

#[test]
fn raw_evt3_evidence_sink_frames_and_validates_completion_marker() {
    let mut vfs = Vfs::new(big_limits()).unwrap();
    vfs.create_dir(&p("rec")).unwrap();
    vfs.sync_dir(&VfsPath::root()).unwrap();
    let recording_path = p("rec/trial.mcap");
    let mut recording =
        RawEvt3Recording::create(&mut vfs, &recording_path, 1_000, 1280, 720).unwrap();
    let raw_path = recording.path().clone();
    assert_eq!(raw_path, p("rec/trial.evt3"));
    assert_eq!(recording.phase(), RawEvidencePhase::Accepting);
    assert_eq!(
        recording
            .admit_block(&mut vfs, 2_000, 500, &[1, 2, 3, 4])
            .unwrap(),
        0
    );
    assert_eq!(
        recording
            .admit_block(&mut vfs, 2_001, 600, &[5, 6])
            .unwrap(),
        1
    );
    let receipt = recording.finish(&mut vfs, 3_000).unwrap();
    assert_eq!(receipt.blocks_written, 2);
    assert_eq!(receipt.payload_bytes, 6);
    assert_eq!(receipt.marker.block_count, 2);
    assert_eq!(receipt.marker.payload_bytes, 6);
    let summary = validate_raw_path(&vfs, &raw_path).unwrap();
    assert_eq!(summary.blocks, 2);
    assert_eq!(summary.payload_bytes, 6);
    assert_eq!(summary.completed_unix_ns, 3_000);
    FinalizationOracle::verify(
        &vfs,
        &FinalizationExpectation::new(FinalizationProtocol::RawEvt3Evidence, &raw_path),
    )
    .unwrap();

    let raw_bytes = vfs.file_bytes(&raw_path).unwrap().to_vec();
    let truncated = p("rec/truncated.evt3");
    write_durable_file(&mut vfs, &truncated, &raw_bytes[..raw_bytes.len() - 12]);
    let error = validate_raw_path(&vfs, &truncated).unwrap_err();
    assert!(matches!(error.kind, FinalizationErrorKind::Validation(_)));
    let mut corrupted = raw_bytes;
    let last = corrupted.len() - 1;
    corrupted[last] ^= 0xff;
    let tampered = p("rec/tampered.evt3");
    write_durable_file(&mut vfs, &tampered, &corrupted);
    let error = validate_raw_path(&vfs, &tampered).unwrap_err();
    assert!(matches!(
        error.kind,
        FinalizationErrorKind::Validation(ArtifactViolation::RawCompletionTrailerMismatch)
    ));
}

#[test]
fn recording_marker_commits_durably_and_survives_crash() {
    let mut vfs = Vfs::new(big_limits()).unwrap();
    vfs.create_dir(&p("rec")).unwrap();
    vfs.sync_dir(&VfsPath::root()).unwrap();
    let artifact = p("rec/session.mcap");
    let handle = vfs.create_new_file(&artifact).unwrap();
    let mut marker = RecordingMarker::begin(&mut vfs, &artifact).unwrap();
    assert_eq!(marker.state(), RecordingMarkerState::Incomplete);
    let marker_path = marker.paths.marker.clone();
    let recovery_path = marker.paths.recovery.clone();
    assert_eq!(marker_path, p("rec/session.mcap.incomplete"));
    assert_eq!(recovery_path, p("rec/session.mcap.incomplete.recovery"));
    assert_eq!(
        vfs.file_bytes(&marker_path).unwrap(),
        RECORDING_MARKER_CONTENT
    );
    vfs.write_all(handle, b"mcap-final").unwrap();
    vfs.flush(handle).unwrap();
    vfs.sync_file(handle).unwrap();
    vfs.close(handle).unwrap();
    vfs.sync_dir(&p("rec")).unwrap();
    marker.finish(&mut vfs).unwrap();
    assert_eq!(marker.state(), RecordingMarkerState::Committed);
    assert!(vfs.symlink_metadata(&marker_path).is_err());
    assert!(vfs.symlink_metadata(&recovery_path).is_err());
    assert_eq!(vfs.file_bytes(&artifact).unwrap(), b"mcap-final");
    let expectation =
        FinalizationExpectation::new(FinalizationProtocol::NativeRecordingMcap, &artifact)
            .with_marker(&marker_path)
            .with_recovery(&recovery_path);
    FinalizationOracle::verify(&vfs, &expectation).unwrap();
    vfs.crash();
    assert_eq!(vfs.file_bytes(&artifact).unwrap(), b"mcap-final");
    assert!(vfs.symlink_metadata(&marker_path).is_err());
    assert!(vfs.symlink_metadata(&recovery_path).is_err());
    FinalizationOracle::verify(&vfs, &expectation).unwrap();
}

#[test]
fn recording_marker_cleanup_faults_retain_recovery_and_allow_retry() {
    let artifact = p("rec/session.mcap");
    let marker_path = recording_marker_path(&artifact).unwrap();
    let recovery_path = recording_marker_paths(&artifact).unwrap().recovery;
    let plan = FaultPlan::new(vec![rule(
        VfsOperation::RemoveFile,
        Some(marker_path.clone()),
        FaultOutcome::IoError {
            class: IoErrorClass::PermissionDenied,
        },
    )])
    .unwrap();
    let mut vfs = Vfs::with_faults(big_limits(), plan).unwrap();
    vfs.create_dir(&p("rec")).unwrap();
    vfs.sync_dir(&VfsPath::root()).unwrap();
    let handle = vfs.create_new_file(&artifact).unwrap();
    let mut marker = RecordingMarker::begin(&mut vfs, &artifact).unwrap();
    vfs.write_all(handle, b"payload").unwrap();
    vfs.flush(handle).unwrap();
    vfs.sync_file(handle).unwrap();
    vfs.close(handle).unwrap();
    vfs.sync_dir(&p("rec")).unwrap();
    let error = marker.finish(&mut vfs).unwrap_err();
    assert_eq!(error.stage, FinalizationStage::RemoveMarker);
    assert!(error.recovery_retained);
    assert!(matches!(
        error.cause,
        Some(StorageError::Io {
            class: IoErrorClass::PermissionDenied,
            ..
        })
    ));
    assert!(vfs.symlink_metadata(&marker_path).is_ok());
    assert!(vfs.symlink_metadata(&recovery_path).is_ok());
    assert_eq!(vfs.file_bytes(&artifact).unwrap(), b"payload");
    assert_eq!(
        marker.state(),
        RecordingMarkerState::RecoveryRetained {
            marker_present: true
        }
    );
    marker.finish(&mut vfs).unwrap();
    assert!(vfs.symlink_metadata(&marker_path).is_err());
    assert!(vfs.symlink_metadata(&recovery_path).is_err());
    vfs.verify_invariants().unwrap();
}

#[test]
fn recording_marker_sync_removal_failure_restores_marker_and_retries() {
    let artifact = p("rec/session.mcap");
    let parent = p("rec");
    let plan = FaultPlan::new(vec![FaultRule {
        trigger: FaultTrigger::Operation {
            operation: VfsOperation::SyncDir,
            path: Some(parent),
            occurrence: 4,
        },
        outcome: FaultOutcome::IoError {
            class: IoErrorClass::Uncategorized,
        },
    }])
    .unwrap();
    let mut vfs = Vfs::with_faults(big_limits(), plan).unwrap();
    vfs.create_dir(&p("rec")).unwrap();
    vfs.sync_dir(&VfsPath::root()).unwrap();
    let handle = vfs.create_new_file(&artifact).unwrap();
    let mut marker = RecordingMarker::begin(&mut vfs, &artifact).unwrap();
    let marker_path = marker.paths.marker.clone();
    let recovery_path = marker.paths.recovery.clone();
    vfs.write_all(handle, b"payload").unwrap();
    vfs.flush(handle).unwrap();
    vfs.sync_file(handle).unwrap();
    vfs.close(handle).unwrap();
    vfs.sync_dir(&p("rec")).unwrap();
    let error = marker.finish(&mut vfs).unwrap_err();
    assert_eq!(error.stage, FinalizationStage::SyncMarkerRemoval);
    assert!(error.marker_restored);
    assert!(error.recovery_retained);
    assert!(vfs.same_file(&marker_path, &recovery_path).unwrap());
    assert_eq!(
        marker.state(),
        RecordingMarkerState::RecoveryRetained {
            marker_present: true
        }
    );
    marker.finish(&mut vfs).unwrap();
    assert!(vfs.symlink_metadata(&marker_path).is_err());
    assert!(vfs.symlink_metadata(&recovery_path).is_err());
    assert_eq!(vfs.file_bytes(&artifact).unwrap(), b"payload");
    let expectation =
        FinalizationExpectation::new(FinalizationProtocol::NativeRecordingMcap, &artifact)
            .with_marker(&marker_path)
            .with_recovery(&recovery_path);
    FinalizationOracle::verify(&vfs, &expectation).unwrap();
}

#[test]
fn recording_marker_recovery_removal_sync_failure_restores_both_markers_and_retries() {
    let artifact = p("rec/final-sync.mcap");
    let parent = p("rec");
    let plan = FaultPlan::new(vec![FaultRule {
        trigger: FaultTrigger::Operation {
            operation: VfsOperation::SyncDir,
            path: Some(parent.clone()),
            occurrence: 5,
        },
        outcome: FaultOutcome::IoError {
            class: IoErrorClass::Uncategorized,
        },
    }])
    .unwrap();
    let mut vfs = Vfs::with_faults(big_limits(), plan).unwrap();
    vfs.create_dir(&parent).unwrap();
    vfs.sync_dir(&VfsPath::root()).unwrap();
    let handle = vfs.create_new_file(&artifact).unwrap();
    let mut marker = RecordingMarker::begin(&mut vfs, &artifact).unwrap();
    let marker_path = marker.paths.marker.clone();
    let recovery_path = marker.paths.recovery.clone();
    vfs.write_all(handle, b"payload").unwrap();
    vfs.flush(handle).unwrap();
    vfs.sync_file(handle).unwrap();
    vfs.close(handle).unwrap();
    vfs.sync_dir(&parent).unwrap();
    let error = marker.finish(&mut vfs).unwrap_err();
    assert_eq!(error.stage, FinalizationStage::SyncDirectory);
    assert!(error.recovery_retained);
    assert!(error.marker_restored);
    assert!(vfs.same_file(&marker_path, &recovery_path).unwrap());
    assert_eq!(
        marker.state(),
        RecordingMarkerState::RecoveryRetained {
            marker_present: true
        }
    );
    assert_eq!(
        vfs.file_bytes(&marker_path).unwrap(),
        RECORDING_MARKER_CONTENT
    );
    marker.finish(&mut vfs).unwrap();
    assert!(vfs.symlink_metadata(&marker_path).is_err());
    assert!(vfs.symlink_metadata(&recovery_path).is_err());
    vfs.verify_invariants().unwrap();
}

#[test]
fn recording_marker_collision_never_overwrites_existing_recovery() {
    let mut vfs = Vfs::new(big_limits()).unwrap();
    let artifact = p("rec.mcap");
    let paths = recording_marker_paths(&artifact).unwrap();
    write_durable_file(&mut vfs, &paths.recovery, b"other-owner");
    let error = RecordingMarker::begin(&mut vfs, &artifact).err().unwrap();
    assert_eq!(error.kind, FinalizationErrorKind::MarkerCollision);
    assert_eq!(vfs.file_bytes(&paths.recovery).unwrap(), b"other-owner");
    assert!(vfs.symlink_metadata(&paths.marker).is_err());
}

#[test]
fn derived_mcap_reservation_commit_and_cleanup_are_structured() {
    let mut vfs = Vfs::new(big_limits()).unwrap();
    vfs.create_dir(&p("out")).unwrap();
    vfs.sync_dir(&VfsPath::root()).unwrap();
    let artifact = p("out/derived.mcap");
    let (mut reservation, output) = DerivedMcapReservation::reserve(&mut vfs, &artifact).unwrap();
    let marker = reservation.marker().clone();
    assert_eq!(marker, p("out/derived.mcap.incomplete"));
    assert_eq!(
        vfs.file_bytes(&marker).unwrap(),
        DERIVED_MCAP_MARKER_CONTENT
    );
    vfs.write_all(output, b"derived").unwrap();
    vfs.flush(output).unwrap();
    vfs.sync_file(output).unwrap();
    vfs.close(output).unwrap();
    reservation.commit(&mut vfs).unwrap();
    assert_eq!(reservation.state(), DerivedMcapState::Committed);
    assert!(vfs.symlink_metadata(&marker).is_err());
    let expectation = FinalizationExpectation::new(FinalizationProtocol::DerivedMcap, &artifact)
        .with_marker(&marker);
    FinalizationOracle::verify(&vfs, &expectation).unwrap();
    reservation.release(&mut vfs).unwrap();
    vfs.crash();
    assert_eq!(vfs.file_bytes(&artifact).unwrap(), b"derived");
    assert!(vfs.symlink_metadata(&marker).is_err());
    FinalizationOracle::verify(&vfs, &expectation).unwrap();

    let collided = p("out/collided.mcap");
    write_durable_file(&mut vfs, &collided, b"keep");
    let error = DerivedMcapReservation::reserve(&mut vfs, &collided)
        .err()
        .unwrap();
    assert_eq!(error.kind, FinalizationErrorKind::DestinationExists);
    assert_eq!(vfs.file_bytes(&collided).unwrap(), b"keep");

    let failure_marker = p("out/failed.mcap.incomplete");
    let plan = FaultPlan::new(vec![rule(
        VfsOperation::RemoveFile,
        Some(failure_marker.clone()),
        FaultOutcome::IoError {
            class: IoErrorClass::Uncategorized,
        },
    )])
    .unwrap();
    vfs.set_fault_plan(plan);
    let failed_artifact = p("out/failed.mcap");
    let (mut failed, handle) = DerivedMcapReservation::reserve(&mut vfs, &failed_artifact).unwrap();
    vfs.write_all(handle, b"x").unwrap();
    vfs.close(handle).unwrap();
    let error = failed.commit(&mut vfs).unwrap_err();
    assert_eq!(error.stage, FinalizationStage::RemoveMarker);
    assert!(vfs.symlink_metadata(&failure_marker).is_ok());
    failed.release(&mut vfs).unwrap();
    assert!(vfs.symlink_metadata(&failed_artifact).is_err());
    assert!(vfs.symlink_metadata(&failure_marker).is_err());
    vfs.verify_invariants().unwrap();
}

#[test]
fn native_rrd_reservation_validates_and_syncs_before_commit() {
    let mut vfs = Vfs::new(big_limits()).unwrap();
    vfs.create_dir(&p("out")).unwrap();
    vfs.sync_dir(&VfsPath::root()).unwrap();
    let destination = p("out/final.rrd");
    let mut reservation = RrdReservation::reserve(&mut vfs, &destination).unwrap();
    let marker = reservation.marker().clone();
    let recovery = reservation.recovery().clone();
    assert_eq!(marker, p("out/final.rrd.INCOMPLETE.txt"));
    assert_eq!(recovery, p("out/final.rrd.INCOMPLETE.txt.recovery"));
    assert_eq!(vfs.file_bytes(&marker).unwrap(), NATIVE_RRD_MARKER_CONTENT);
    let receipt =
        write_rrd_artifact(&mut vfs, &destination, b"rrd-payload", RrdOpen::Existing).unwrap();
    assert_eq!(receipt.payload_bytes, 11);
    validate_rrd_path(&vfs, &destination, 1024).unwrap();
    reservation
        .commit(&mut vfs, |vfs| {
            validate_rrd_path(vfs, &destination, 1024).map(|_| ())
        })
        .unwrap();
    assert_eq!(reservation.state(), RrdReservationState::Committed);
    assert!(vfs.symlink_metadata(&marker).is_err());
    assert!(vfs.symlink_metadata(&recovery).is_err());
    validate_rrd_path(&vfs, &destination, 1024).unwrap();
    let expectation = FinalizationExpectation::new(FinalizationProtocol::NativeRrd, &destination)
        .with_marker(&marker)
        .with_recovery(&recovery);
    FinalizationOracle::verify(&vfs, &expectation).unwrap();
    vfs.crash();
    assert!(vfs.symlink_metadata(&marker).is_err());
    validate_rrd_path(&vfs, &destination, 1024).unwrap();
    FinalizationOracle::verify(&vfs, &expectation).unwrap();
}

#[test]
fn native_rrd_marker_collision_preserves_foreign_marker_and_removes_output() {
    let mut vfs = Vfs::new(big_limits()).unwrap();
    let destination = p("final.rrd");
    let marker = rrd_marker_path(&destination).unwrap();
    write_durable_file(&mut vfs, &marker, b"foreign-marker");
    let error = RrdReservation::reserve(&mut vfs, &destination)
        .err()
        .unwrap();
    assert_eq!(error.kind, FinalizationErrorKind::MarkerCollision);
    assert_eq!(vfs.file_bytes(&marker).unwrap(), b"foreign-marker");
    assert!(vfs.symlink_metadata(&destination).is_err());
    vfs.verify_invariants().unwrap();
}

#[test]
fn staged_rrd_publication_commit_retry_restores_marker_and_releases_staging() {
    let mut vfs = Vfs::new(big_limits()).unwrap();
    vfs.create_dir(&p("out")).unwrap();
    vfs.sync_dir(&VfsPath::root()).unwrap();
    let destination = p("out/final.rrd");
    let staging = p("out/.prophesee-rrd-0");
    let mut publication =
        StagedRrdPublication::create(&mut vfs, &destination, &staging, 1024).unwrap();
    let staged_path = publication.staged_path().clone();
    let marker = publication.marker().clone();
    let recovery = publication.recovery().clone();
    let mut writer = RrdArtifactWriter::create_new(&mut vfs, &staged_path).unwrap();
    writer.append_payload(&mut vfs, b"rrd-data").unwrap();
    writer.finish(&mut vfs).unwrap();
    let expected_bytes = vfs.file_bytes(&staged_path).unwrap().len() as u64;
    let bytes = publication.commit(&mut vfs).unwrap();
    assert_eq!(bytes, expected_bytes);
    assert_eq!(publication.state(), StagedRrdState::Committed { bytes });
    assert_eq!(vfs.file_bytes(&destination).unwrap().len() as u64, bytes);
    assert!(vfs.symlink_metadata(&marker).is_err());
    assert!(vfs.symlink_metadata(&recovery).is_ok());
    publication.release(&mut vfs).unwrap();
    assert!(vfs.symlink_metadata(&staged_path).is_err());
    assert!(vfs.symlink_metadata(&staging).is_err());
    let expectation = FinalizationExpectation::new(FinalizationProtocol::StagedRrd, &destination)
        .with_staging(&staged_path)
        .with_marker(&marker)
        .with_recovery(&recovery);
    FinalizationOracle::verify(&vfs, &expectation).unwrap();

    let parent = p("out");
    let destination_two = p("out/second.rrd");
    let staging_two = p("out/.prophesee-rrd-1");
    let plan = FaultPlan::new(vec![FaultRule {
        trigger: FaultTrigger::Operation {
            operation: VfsOperation::SyncDir,
            path: Some(parent),
            occurrence: 3,
        },
        outcome: FaultOutcome::IoError {
            class: IoErrorClass::Uncategorized,
        },
    }])
    .unwrap();
    vfs.set_fault_plan(plan);
    let mut publication =
        StagedRrdPublication::create(&mut vfs, &destination_two, &staging_two, 1024).unwrap();
    let staged_two = publication.staged_path().clone();
    let marker_two = publication.marker().clone();
    let recovery_two = publication.recovery().clone();
    let mut writer = RrdArtifactWriter::create_new(&mut vfs, &staged_two).unwrap();
    writer.append_payload(&mut vfs, b"second").unwrap();
    writer.finish(&mut vfs).unwrap();
    let error = publication.commit(&mut vfs).unwrap_err();
    assert_eq!(error.stage, FinalizationStage::SyncMarkerRemoval);
    assert!(error.publication_incomplete);
    assert!(error.marker_restored);
    assert!(error.recovery_retained);
    assert!(vfs.same_file(&marker_two, &recovery_two).unwrap());
    let bytes = publication.commit(&mut vfs).unwrap();
    assert!(bytes > 0);
    publication.release(&mut vfs).unwrap();
    assert!(vfs.symlink_metadata(&staged_two).is_err());
    assert!(vfs.symlink_metadata(&staging_two).is_err());
    FinalizationOracle::verify(
        &vfs,
        &FinalizationExpectation::new(FinalizationProtocol::StagedRrd, &destination_two)
            .with_staging(&staged_two)
            .with_marker(&marker_two)
            .with_recovery(&recovery_two),
    )
    .unwrap();
}

#[test]
fn staged_rrd_budget_failure_cleans_private_staging_on_release() {
    let mut vfs = Vfs::new(big_limits()).unwrap();
    vfs.create_dir(&p("out")).unwrap();
    let destination = p("out/over.rrd");
    let staging = p("out/.prophesee-rrd-budget");
    let mut publication =
        StagedRrdPublication::create(&mut vfs, &destination, &staging, 4).unwrap();
    let staged = publication.staged_path().clone();
    let mut writer = RrdArtifactWriter::create_new(&mut vfs, &staged).unwrap();
    writer.append_payload(&mut vfs, b"too-large").unwrap();
    writer.finish(&mut vfs).unwrap();
    let error = publication.commit(&mut vfs).unwrap_err();
    assert_eq!(error.stage, FinalizationStage::CheckBudget);
    assert!(matches!(
        error.kind,
        FinalizationErrorKind::BudgetExceeded { limit_bytes: 4, .. }
    ));
    assert!(vfs.symlink_metadata(&destination).is_err());
    publication.release(&mut vfs).unwrap();
    assert!(vfs.symlink_metadata(&staging).is_err());
    assert!(vfs.symlink_metadata(&staged).is_err());
    vfs.verify_invariants().unwrap();
}

#[test]
fn export_directory_marker_gating_and_retry_semantics() {
    let mut vfs = Vfs::new(big_limits()).unwrap();
    let directory = p("export");
    let marker = export_marker_path(&directory).unwrap();
    let mut export = ExportDirectory::reserve(&mut vfs, &directory).unwrap();
    assert_eq!(
        vfs.file_bytes(&marker).unwrap(),
        EXPORT_INCOMPLETE_MARKER_CONTENT
    );
    let events = p("export/events.npy");
    write_durable_file(&mut vfs, &events, b"events");
    vfs.sync_dir(&directory).unwrap();
    export.commit(&mut vfs).unwrap();
    assert_eq!(export.state(), ExportDirectoryState::Committed);
    assert!(vfs.symlink_metadata(&marker).is_err());
    let expectation =
        FinalizationExpectation::new(FinalizationProtocol::ExportDirectory, &directory)
            .with_marker(&marker);
    FinalizationOracle::verify(&vfs, &expectation).unwrap();
    export.release(&mut vfs).unwrap();
    assert!(vfs.symlink_metadata(&events).is_ok());

    let failed_marker = export_marker_path(&p("retry-export")).unwrap();
    let plan = FaultPlan::new(vec![rule(
        VfsOperation::RemoveFile,
        Some(failed_marker.clone()),
        FaultOutcome::IoError {
            class: IoErrorClass::Uncategorized,
        },
    )])
    .unwrap();
    vfs.set_fault_plan(plan);
    let mut export = ExportDirectory::reserve(&mut vfs, &p("retry-export")).unwrap();
    let error = export.commit(&mut vfs).unwrap_err();
    assert_eq!(error.stage, FinalizationStage::RemoveMarker);
    assert_eq!(export.state(), ExportDirectoryState::Incomplete);
    assert!(vfs.symlink_metadata(&failed_marker).is_ok());
    export.commit(&mut vfs).unwrap();
    assert_eq!(export.state(), ExportDirectoryState::Committed);
    assert!(vfs.symlink_metadata(&failed_marker).is_err());
    export.release(&mut vfs).unwrap();
}

#[test]
fn piezo_spool_records_fit_codec_and_preserve_on_failure() {
    let mut vfs = Vfs::new(big_limits()).unwrap();
    let recording = p("rec.mcap");
    let spool = piezo_spool_path(&recording).unwrap();
    assert_eq!(spool, p("rec.mcap.piezo.partial"));
    let samples = [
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
    let mut writer = PiezoSpoolWriter::create_new(&mut vfs, &recording).unwrap();
    writer.append_batch(&mut vfs, &samples).unwrap();
    let receipt = writer.finish(&mut vfs).unwrap();
    assert_eq!(receipt.records, 1);
    assert_eq!(receipt.path, spool);
    let summary = read_piezo_spool(&vfs, &spool).unwrap();
    assert_eq!(summary.records, 1);
    assert_eq!(
        summary.payload_bytes,
        encode_piezo_batch(&samples).unwrap().len() as u64
    );
    FinalizationOracle::verify(
        &vfs,
        &FinalizationExpectation::new(FinalizationProtocol::PiezoSpool, &spool),
    )
    .unwrap();

    let mut preserved = PiezoSpoolWriter::open(&mut vfs, &recording).unwrap();
    preserved.append_batch(&mut vfs, &samples).unwrap();
    preserved.preserve(&mut vfs).unwrap();
    assert_eq!(read_piezo_spool(&vfs, &spool).unwrap().records, 2);
    let discarded = PiezoSpoolWriter::open(&mut vfs, &recording).unwrap();
    discarded.discard(&mut vfs).unwrap();
    assert!(vfs.symlink_metadata(&spool).is_err());

    let truncated = p("truncated.mcap.piezo.partial");
    write_durable_file(&mut vfs, &truncated, &[0, 0]);
    let error = read_piezo_spool(&vfs, &truncated).unwrap_err();
    assert!(matches!(
        error.kind,
        FinalizationErrorKind::Validation(ArtifactViolation::PiezoSpoolTruncatedHeader { .. })
    ));
    let truncated_payload = p("payload.mcap.piezo.partial");
    write_durable_file(&mut vfs, &truncated_payload, &[5, 0, 0, 0, 1, 2]);
    let error = read_piezo_spool(&vfs, &truncated_payload).unwrap_err();
    assert!(matches!(
        error.kind,
        FinalizationErrorKind::Validation(ArtifactViolation::PiezoSpoolTruncatedPayload { .. })
    ));

    let failed_recording = p("failed.mcap");
    let failed_spool = piezo_spool_path(&failed_recording).unwrap();
    let plan = FaultPlan::new(vec![rule(
        VfsOperation::SyncFile,
        Some(failed_spool.clone()),
        FaultOutcome::IoError {
            class: IoErrorClass::Uncategorized,
        },
    )])
    .unwrap();
    vfs.set_fault_plan(plan);
    let mut writer = PiezoSpoolWriter::create_new(&mut vfs, &failed_recording).unwrap();
    writer.append_batch(&mut vfs, &samples).unwrap();
    let error = writer.finish(&mut vfs).unwrap_err();
    assert_eq!(error.stage, FinalizationStage::SyncArtifact);
    assert!(vfs.symlink_metadata(&failed_spool).is_ok());
    assert_eq!(read_piezo_spool(&vfs, &failed_spool).unwrap().records, 1);
    let discarded = PiezoSpoolWriter::open(&mut vfs, &failed_recording).unwrap();
    discarded.discard(&mut vfs).unwrap();
    assert!(vfs.symlink_metadata(&failed_spool).is_err());
}

#[test]
fn settings_atomic_save_recovery_and_failure_preserve_known_good() {
    let mut vfs = Vfs::new(big_limits()).unwrap();
    let path = p("settings.conf");
    let mut store = SettingsStore::new(&path, 7);
    let first = SettingsDocument::parse(b"output_dir=/tmp/events\naccumulation_ms=50\n").unwrap();
    let receipt = store.save(&mut vfs, &first).unwrap();
    assert_eq!(receipt.temporary, p("settings.7.0.tmp"));
    assert!(vfs.symlink_metadata(&receipt.temporary).is_err());
    assert_eq!(vfs.file_bytes(&path).unwrap(), first.bytes());
    let expectation = FinalizationExpectation::new(FinalizationProtocol::Settings, &path)
        .with_staging(&receipt.temporary);
    FinalizationOracle::verify(&vfs, &expectation).unwrap();

    let second = SettingsDocument::parse(b"output_dir=/tmp/second\n").unwrap();
    let receipt_two = store.save(&mut vfs, &second).unwrap();
    assert_eq!(receipt_two.temporary, p("settings.7.1.tmp"));
    assert_eq!(vfs.file_bytes(&path).unwrap(), second.bytes());
    FinalizationOracle::verify(
        &vfs,
        &FinalizationExpectation::new(FinalizationProtocol::Settings, &path)
            .with_staging(&receipt_two.temporary),
    )
    .unwrap();
    vfs.crash();
    assert_eq!(vfs.file_bytes(&path).unwrap(), second.bytes());

    let corrupt = b"broken-line-without-separator\n";
    let handle = vfs
        .open_truncate_file(&path, TruncateOpen::Existing)
        .unwrap();
    vfs.write_all(handle, corrupt).unwrap();
    vfs.flush(handle).unwrap();
    vfs.sync_file(handle).unwrap();
    vfs.close(handle).unwrap();
    vfs.sync_dir(&VfsPath::root()).unwrap();
    let error = store.save(&mut vfs, &first).unwrap_err();
    assert_eq!(error.kind, FinalizationErrorKind::RecoveryRequired);
    assert_eq!(vfs.file_bytes(&path).unwrap(), corrupt);
    let recovered = store.recover(&mut vfs, &first).unwrap();
    assert_eq!(recovered.backup, Some(p("settings.7.2.corrupt")));
    assert_eq!(recovered.temporary, p("settings.7.3.tmp"));
    assert_eq!(vfs.file_bytes(&p("settings.7.2.corrupt")).unwrap(), corrupt);
    assert_eq!(vfs.file_bytes(&path).unwrap(), first.bytes());
    assert!(vfs.symlink_metadata(&recovered.temporary).is_err());
    FinalizationOracle::verify(
        &vfs,
        &FinalizationExpectation::new(FinalizationProtocol::Settings, &path)
            .with_staging(&recovered.temporary),
    )
    .unwrap();

    let fault_temp = p("settings.7.4.tmp");
    let plan = FaultPlan::new(vec![rule(
        VfsOperation::Write,
        Some(fault_temp.clone()),
        FaultOutcome::ShortWrite { accepted_bytes: 3 },
    )])
    .unwrap();
    vfs.set_fault_plan(plan);
    let error = store.save(&mut vfs, &second).unwrap_err();
    assert!(matches!(
        &error.cause,
        Some(StorageError::ShortWrite {
            written_bytes: 3,
            ..
        })
    ));
    assert_eq!(
        error.cause,
        Some(StorageError::ShortWrite {
            operation: VfsOperation::Write,
            path: fault_temp.clone(),
            requested_bytes: second.bytes().len() as u64,
            written_bytes: 3,
        })
    );
    assert_eq!(vfs.file_bytes(&path).unwrap(), first.bytes());
    assert!(vfs.symlink_metadata(&fault_temp).is_err());
    vfs.verify_invariants().unwrap();

    let fault_temp_rename = p("settings.7.5.tmp");
    let plan = FaultPlan::new(vec![rule(
        VfsOperation::Rename,
        Some(path.clone()),
        FaultOutcome::IoError {
            class: IoErrorClass::PermissionDenied,
        },
    )])
    .unwrap();
    vfs.set_fault_plan(plan);
    let error = store.save(&mut vfs, &second).unwrap_err();
    assert_eq!(error.stage, FinalizationStage::Publish);
    assert_eq!(vfs.file_bytes(&path).unwrap(), first.bytes());
    assert!(vfs.symlink_metadata(&fault_temp_rename).is_err());
    let history = vfs.operation_history();
    let removed = history
        .iter()
        .rev()
        .find(|record| {
            record.operation == VfsOperation::RemoveFile
                && record.path == fault_temp_rename
                && record.result == StorageOperationResult::Succeeded
        })
        .map(|record| record.sequence)
        .expect("failed rename cleanup removes the temporary settings file");
    let synced = history
        .iter()
        .rev()
        .find(|record| {
            record.operation == VfsOperation::SyncDir
                && record.path == VfsPath::root()
                && record.sequence > removed
                && record.result == StorageOperationResult::Succeeded
        })
        .map(|record| record.sequence)
        .expect("failed rename cleanup syncs the settings directory");
    assert!(synced > removed);
    vfs.verify_invariants().unwrap();
}

#[test]
fn replay_source_identity_index_and_quarantine_are_enforced() {
    let mut vfs = Vfs::new(big_limits()).unwrap();
    let source = p("source.mcap");
    write_mcap_source(&mut vfs, &source, b"events");
    let output = p("source.idx");
    let receipt =
        write_replay_index(&mut vfs, &source, &output, b"index-payload", |_| Ok(())).unwrap();
    assert_eq!(
        receipt.summary.header.source_size,
        vfs.metadata(&source).unwrap().size_bytes
    );
    assert_eq!(receipt.summary.header.version, REPLAY_INDEX_VERSION);
    assert_eq!(
        receipt.summary.header.header_bytes as usize,
        REPLAY_INDEX_HEADER_BYTES
    );
    assert_eq!(
        validate_replay_index_path(&vfs, &output)
            .unwrap()
            .header
            .entry_count,
        1
    );
    assert_eq!(
        receipt.summary.file_bytes,
        vfs.file_bytes(&output).unwrap().len() as u64
    );
    FinalizationOracle::verify(
        &vfs,
        &FinalizationExpectation::new(FinalizationProtocol::ReplayIndex, &output),
    )
    .unwrap();
    vfs.crash();
    assert_eq!(
        validate_replay_index_path(&vfs, &output)
            .unwrap()
            .header
            .entry_count,
        1
    );

    let fault_output = p("fault.idx");
    let plan = FaultPlan::new(vec![rule(
        VfsOperation::Write,
        Some(fault_output.clone()),
        FaultOutcome::ShortWrite { accepted_bytes: 4 },
    )])
    .unwrap();
    vfs.set_fault_plan(plan);
    let error =
        write_replay_index(&mut vfs, &source, &fault_output, b"payload", |_| Ok(())).unwrap_err();
    assert!(matches!(
        &error.cause,
        Some(StorageError::ShortWrite {
            written_bytes: 4,
            ..
        })
    ));
    assert!(matches!(
        &error.cause,
        Some(StorageError::ShortWrite {
            requested_bytes,
            ..
        }) if *requested_bytes > 4
    ));
    assert!(vfs.symlink_metadata(&fault_output).is_err());
    vfs.verify_invariants().unwrap();

    let mutated = p("mutated.idx");
    let error = write_replay_index(&mut vfs, &source, &mutated, b"index", |vfs| {
        let handle = vfs.open_append_file(&source, AppendOpen::Existing).unwrap();
        vfs.write_all(handle, b"mutation").unwrap();
        vfs.flush(handle).unwrap();
        vfs.sync_file(handle).unwrap();
        vfs.close(handle).unwrap();
        Ok(())
    })
    .unwrap_err();
    assert!(matches!(
        error.kind,
        FinalizationErrorKind::SourceChanged { .. }
    ));
    assert!(vfs.symlink_metadata(&mutated).is_err());
    let records = vfs.operation_history();
    let mutated_remove = records
        .iter()
        .rev()
        .find(|record| {
            record.operation == VfsOperation::RemoveFile
                && record.path == mutated
                && record.result == StorageOperationResult::Succeeded
        })
        .map(|record| record.sequence)
        .expect("source mutation cleanup removes the partial index");
    let cleanup_sync = records
        .iter()
        .rev()
        .find(|record| {
            record.operation == VfsOperation::SyncDir
                && record.path == VfsPath::root()
                && record.sequence > mutated_remove
                && record.result == StorageOperationResult::Succeeded
        })
        .map(|record| record.sequence)
        .expect("source mutation cleanup syncs the parent directory");
    assert!(cleanup_sync > mutated_remove);

    let corrupt = p("corrupt.idx");
    let corrupt_bytes = b"not-an-index";
    write_durable_file(&mut vfs, &corrupt, corrupt_bytes);
    vfs.sync_dir(&VfsPath::root()).unwrap();
    assert!(matches!(
        validate_replay_index_path(&vfs, &corrupt),
        Err(FinalizationError {
            kind: FinalizationErrorKind::Validation(ArtifactViolation::ReplayIndexMagicMismatch),
            ..
        })
    ));
    let quarantine = p("corrupt.idx.quarantine");
    quarantine_artifact(&mut vfs, &corrupt, &quarantine).unwrap();
    assert!(vfs.symlink_metadata(&corrupt).is_err());
    assert_eq!(vfs.file_bytes(&quarantine).unwrap(), corrupt_bytes);

    let competing = p("competing.idx");
    write_durable_file(&mut vfs, &competing, b"known-good");
    let error = quarantine_artifact(&mut vfs, &competing, &quarantine).unwrap_err();
    assert_eq!(error.kind, FinalizationErrorKind::DestinationExists);
    assert_eq!(vfs.file_bytes(&competing).unwrap(), b"known-good");
    assert_eq!(vfs.file_bytes(&quarantine).unwrap(), corrupt_bytes);
    vfs.verify_invariants().unwrap();
}

#[test]
fn replay_index_integer_conversion_preserves_source_variant() -> Result<(), String> {
    let source = match u8::try_from(256_u16) {
        Ok(_) => return Err("expected conversion failure".to_owned()),
        Err(source) => source,
    };
    let error = ArtifactViolation::from(
        native_replay::replay_index_codec::ReplayIndexCodecError::IntegerConversion { source },
    );
    if !matches!(
        &error,
        ArtifactViolation::ReplayIndexIntegerConversion { .. }
    ) {
        return Err(format!("unexpected artifact violation: {error:?}"));
    }
    let preserved = std::error::Error::source(&error)
        .ok_or_else(|| "replay index conversion source missing".to_owned())?;
    if !preserved.is::<std::num::TryFromIntError>() {
        return Err(format!("unexpected source type: {preserved:?}"));
    }
    if !error.to_string().contains("integer conversion failed") {
        return Err(format!("missing conversion context: {error}"));
    }
    Ok(())
}

#[test]
fn clip_export_publishes_without_overwrite_or_stale_temp() {
    let mut vfs = Vfs::new(big_limits()).unwrap();
    vfs.create_dir(&p("clips")).unwrap();
    vfs.sync_dir(&VfsPath::root()).unwrap();
    let source = p("clips/source.mcap");
    write_mcap_source(&mut vfs, &source, b"source-events");
    let output = p("clips/out.mcap");
    let temporary = clip_temporary_path(&output, 42, 7).unwrap();
    assert_eq!(temporary, p("clips/.out.mcap.42.7.partial"));
    let request = ClipRequest {
        start_us: 0,
        end_us_exclusive: 100,
        mode: ClipMode::OriginalEvents,
        filter_count: 0,
        decoded_sensor_bytes: 100,
        output_payload_bytes: 64,
        limits: ClipLimits {
            max_decoded_sensor_bytes: 1000,
            max_output_payload_bytes: 1000,
        },
    };
    let payload = encode_mcap_artifact(&[(McapChannel::Events, 50, b"clipped")]);
    let receipt = export_clip(
        &mut vfs,
        &source,
        &output,
        &temporary,
        &request,
        &payload,
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(receipt.bytes_written, payload.len() as u64);
    assert_eq!(vfs.file_bytes(&output).unwrap(), payload);
    assert!(vfs.symlink_metadata(&temporary).is_err());
    validate_mcap_path(&vfs, &output).unwrap();
    let expectation = FinalizationExpectation::new(FinalizationProtocol::ClipExport, &output)
        .with_staging(&temporary);
    FinalizationOracle::verify(&vfs, &expectation).unwrap();

    let collision_temp = clip_temporary_path(&output, 42, 8).unwrap();
    let error = export_clip(
        &mut vfs,
        &source,
        &output,
        &collision_temp,
        &request,
        &payload,
        |_| Ok(()),
    )
    .unwrap_err();
    assert_eq!(error.kind, FinalizationErrorKind::DestinationExists);
    assert_eq!(vfs.file_bytes(&output).unwrap(), payload);
    assert!(vfs.symlink_metadata(&collision_temp).is_err());

    let output_two = p("clips/second.mcap");
    let temp_two = clip_temporary_path(&output_two, 42, 9).unwrap();
    let plan = FaultPlan::new(vec![rule(
        VfsOperation::Write,
        Some(temp_two.clone()),
        FaultOutcome::ShortWrite { accepted_bytes: 2 },
    )])
    .unwrap();
    vfs.set_fault_plan(plan);
    let error = export_clip(
        &mut vfs,
        &source,
        &output_two,
        &temp_two,
        &request,
        &payload,
        |_| Ok(()),
    )
    .unwrap_err();
    assert!(matches!(
        error.cause,
        Some(StorageError::ShortWrite {
            written_bytes: 2,
            ..
        })
    ));
    assert!(vfs.symlink_metadata(&output_two).is_err());
    assert!(vfs.symlink_metadata(&temp_two).is_err());

    let output_three = p("clips/third.mcap");
    let temp_three = clip_temporary_path(&output_three, 42, 10).unwrap();
    let error = export_clip(
        &mut vfs,
        &source,
        &output_three,
        &temp_three,
        &request,
        &payload,
        |vfs| {
            let handle = vfs.open_append_file(&source, AppendOpen::Existing).unwrap();
            vfs.write_all(handle, b"mutated").unwrap();
            vfs.close(handle).unwrap();
            Ok(())
        },
    )
    .unwrap_err();
    assert!(matches!(
        error.kind,
        FinalizationErrorKind::SourceChanged { .. }
    ));
    assert!(vfs.symlink_metadata(&output_three).is_err());
    assert!(vfs.symlink_metadata(&temp_three).is_err());

    let mut invalid = request;
    invalid.end_us_exclusive = invalid.start_us;
    assert!(matches!(
        export_clip(
            &mut vfs,
            &source,
            &p("clips/invalid.mcap"),
            &p("clips/invalid.tmp"),
            &invalid,
            &payload,
            |_| Ok(()),
        )
        .unwrap_err()
        .kind,
        FinalizationErrorKind::Validation(ArtifactViolation::ClipWindowInvalid)
    ));
    let mut filtered = request;
    filtered.mode = ClipMode::FilteredDerived;
    assert!(matches!(
        export_clip(
            &mut vfs,
            &source,
            &p("clips/filtered.mcap"),
            &p("clips/filtered.tmp"),
            &filtered,
            &payload,
            |_| Ok(()),
        )
        .unwrap_err()
        .kind,
        FinalizationErrorKind::Validation(ArtifactViolation::ClipFilteredWithoutFilters)
    ));
    let mut over_budget = request;
    over_budget.decoded_sensor_bytes = 1001;
    assert!(matches!(
        export_clip(
            &mut vfs,
            &source,
            &p("clips/over.mcap"),
            &p("clips/over.tmp"),
            &over_budget,
            &payload,
            |_| Ok(()),
        )
        .unwrap_err()
        .kind,
        FinalizationErrorKind::Validation(ArtifactViolation::ClipDecodedBudgetExceeded { .. })
    ));
}

#[test]
fn bounded_queue_and_node_handle_bounds_hold() {
    let mut queue = BoundedByteQueue::<u32>::new(10).unwrap();
    queue.push(1, 6).unwrap();
    assert!(matches!(
        queue.push(2, 5),
        Err(QueueError::CapacityExceeded {
            capacity_bytes: 10,
            queued_bytes: 6,
            requested_bytes: 5
        })
    ));
    assert_eq!(queue.rejected_items(), 1);
    assert_eq!(queue.rejected_bytes(), 5);
    assert_eq!(queue.pop(), Some(1));
    assert_eq!(queue.queued_bytes(), 0);
    queue.push(3, 5).unwrap();
    assert_eq!(queue.high_water_bytes(), 6);
    assert!(queue.invariants_hold());
    assert!(matches!(
        BoundedByteQueue::<u32>::new(0),
        Err(QueueError::ZeroCapacity)
    ));

    let mut vfs = Vfs::new(StorageLimits::new(1000, 1000, 2, 1)).unwrap();
    let first = vfs.create_new_file(&p("a")).unwrap();
    assert!(matches!(
        vfs.create_new_file(&p("b")),
        Err(StorageError::LimitExceeded {
            resource: StorageResource::OpenHandles,
            limit: 1,
            used: 1,
            ..
        })
    ));
    vfs.close(first).unwrap();
    let second = vfs.create_new_file(&p("b")).unwrap();
    assert!(matches!(
        vfs.create_new_file(&p("c")),
        Err(StorageError::LimitExceeded {
            resource: StorageResource::Nodes,
            limit: 2,
            used: 2,
            ..
        })
    ));
    vfs.close(second).unwrap();
    vfs.verify_invariants().unwrap();
}

#[test]
fn finalization_oracle_detects_unflushed_unsynced_and_marker_violations() {
    let mut vfs = Vfs::new(big_limits()).unwrap();
    let unsynced = p("unsynced.idx");
    let handle = vfs.create_new_file(&unsynced).unwrap();
    vfs.write_all(handle, b"payload").unwrap();
    let expectation = FinalizationExpectation::new(FinalizationProtocol::ReplayIndex, &unsynced);
    let violation = FinalizationOracle::verify(&vfs, &expectation).unwrap_err();
    assert!(matches!(
        violation,
        FinalizationViolation::CommittedArtifactNotDurable { .. }
    ));
    vfs.flush(handle).unwrap();
    vfs.sync_file(handle).unwrap();
    vfs.close(handle).unwrap();
    vfs.sync_dir(&VfsPath::root()).unwrap();
    assert!(FinalizationOracle::verify(&vfs, &expectation).is_ok());

    let no_flush = p("no-flush.idx");
    let handle = vfs.create_new_file(&no_flush).unwrap();
    vfs.write_all(handle, b"payload").unwrap();
    vfs.sync_file(handle).unwrap();
    vfs.close(handle).unwrap();
    vfs.sync_dir(&VfsPath::root()).unwrap();
    let violation = FinalizationOracle::verify(
        &vfs,
        &FinalizationExpectation::new(FinalizationProtocol::ReplayIndex, &no_flush),
    )
    .unwrap_err();
    assert!(matches!(
        violation,
        FinalizationViolation::MissingOrderingStep {
            step: FinalizationOrderingStep::Flush,
            ..
        }
    ));

    let marker = p("marker.idx.incomplete");
    write_durable_file(&mut vfs, &marker, b"still-incomplete");
    let violation = FinalizationOracle::verify(
        &vfs,
        &FinalizationExpectation::new(FinalizationProtocol::ReplayIndex, &unsynced)
            .with_marker(&marker),
    )
    .unwrap_err();
    assert!(matches!(
        violation,
        FinalizationViolation::MarkerStillPresent { .. }
    ));

    let dangling = p("dangling.idx");
    vfs.symlink(&p("absent.idx"), &dangling).unwrap();
    let violation = FinalizationOracle::verify(
        &vfs,
        &FinalizationExpectation::new(FinalizationProtocol::ReplayIndex, &dangling),
    )
    .unwrap_err();
    assert!(matches!(
        violation,
        FinalizationViolation::DanglingSymlink { .. }
    ));
}

#[test]
fn cleanup_paths_remove_partial_outputs_before_parent_directory_syncs() {
    let mut vfs = Vfs::new(big_limits()).unwrap();
    vfs.create_dir(&p("rec")).unwrap();
    vfs.create_dir(&p("clips")).unwrap();
    vfs.sync_dir(&VfsPath::root()).unwrap();

    let raw_path = p("rec/failed-create.evt3");
    let plan = FaultPlan::new(vec![rule(
        VfsOperation::SyncDir,
        Some(p("rec")),
        FaultOutcome::IoError {
            class: IoErrorClass::Uncategorized,
        },
    )])
    .unwrap();
    vfs.set_fault_plan(plan);
    let error = RawEvt3Recording::create(&mut vfs, &p("rec/failed-create.mcap"), 1_000, 1_280, 720)
        .err()
        .expect("create directory sync failure must fail");
    assert_eq!(error.stage, FinalizationStage::SyncDirectory);
    assert!(vfs.symlink_metadata(&raw_path).is_err());
    let history = vfs.operation_history();
    let removed = history
        .iter()
        .rev()
        .find(|record| {
            record.operation == VfsOperation::RemoveFile
                && record.path == raw_path
                && record.result == StorageOperationResult::Succeeded
        })
        .map(|record| record.sequence)
        .expect("failed raw creation removes the partial container");
    let synced = history
        .iter()
        .rev()
        .find(|record| {
            record.operation == VfsOperation::SyncDir
                && record.path == p("rec")
                && record.sequence > removed
                && record.result == StorageOperationResult::Succeeded
        })
        .map(|record| record.sequence)
        .expect("failed raw creation cleanup syncs the parent directory");
    assert!(synced > removed);
    vfs.set_fault_plan(FaultPlan::empty());

    let source = p("clips/source.mcap");
    let source_bytes = encode_mcap_artifact(&[(McapChannel::Events, 100, b"source")]);
    write_durable_file(&mut vfs, &source, &source_bytes);
    vfs.sync_dir(&p("clips")).unwrap();
    let existing = p("clips/existing.mcap");
    write_durable_file(&mut vfs, &existing, b"known-good");
    vfs.sync_dir(&p("clips")).unwrap();
    let temporary = clip_temporary_path(&existing, 42, 7).unwrap();
    let request = ClipRequest {
        start_us: 0,
        end_us_exclusive: 100,
        mode: ClipMode::OriginalEvents,
        filter_count: 0,
        decoded_sensor_bytes: source_bytes.len() as u64,
        output_payload_bytes: 64,
        limits: ClipLimits::default(),
    };
    let error = export_clip(
        &mut vfs,
        &source,
        &existing,
        &temporary,
        &request,
        b"clip-payload",
        |_| Ok(()),
    )
    .unwrap_err();
    assert_eq!(error.kind, FinalizationErrorKind::DestinationExists);
    assert_eq!(vfs.file_bytes(&existing).unwrap(), b"known-good");
    assert!(vfs.symlink_metadata(&temporary).is_err());
    let history = vfs.operation_history();
    let removed = history
        .iter()
        .rev()
        .find(|record| {
            record.operation == VfsOperation::RemoveFile
                && record.path == temporary
                && record.result == StorageOperationResult::Succeeded
        })
        .map(|record| record.sequence)
        .expect("clip publish collision cleanup removes the temporary file");
    let synced = history
        .iter()
        .rev()
        .find(|record| {
            record.operation == VfsOperation::SyncDir
                && record.path == p("clips")
                && record.sequence > removed
                && record.result == StorageOperationResult::Succeeded
        })
        .map(|record| record.sequence)
        .expect("clip publish collision cleanup syncs the parent directory");
    assert!(synced > removed);

    let mutated_source = p("clips/mutated.mcap");
    write_durable_file(&mut vfs, &mutated_source, &source_bytes);
    vfs.sync_dir(&p("clips")).unwrap();
    let mutated_output = p("clips/mutated-out.mcap");
    let mutated_temp = clip_temporary_path(&mutated_output, 42, 8).unwrap();
    let error = export_clip(
        &mut vfs,
        &mutated_source,
        &mutated_output,
        &mutated_temp,
        &request,
        b"clip-payload",
        |vfs| {
            let handle = vfs
                .open_append_file(&mutated_source, AppendOpen::Existing)
                .unwrap();
            vfs.write_all(handle, b"mutation").unwrap();
            vfs.flush(handle).unwrap();
            vfs.sync_file(handle).unwrap();
            vfs.close(handle).unwrap();
            Ok(())
        },
    )
    .unwrap_err();
    assert!(matches!(
        error.kind,
        FinalizationErrorKind::SourceChanged { .. }
    ));
    assert!(vfs.symlink_metadata(&mutated_output).is_err());
    assert!(vfs.symlink_metadata(&mutated_temp).is_err());
    let history = vfs.operation_history();
    let removed = history
        .iter()
        .rev()
        .find(|record| {
            record.operation == VfsOperation::RemoveFile
                && record.path == mutated_temp
                && record.result == StorageOperationResult::Succeeded
        })
        .map(|record| record.sequence)
        .expect("clip source mutation cleanup removes the temporary file");
    let synced = history
        .iter()
        .rev()
        .find(|record| {
            record.operation == VfsOperation::SyncDir
                && record.path == p("clips")
                && record.sequence > removed
                && record.result == StorageOperationResult::Succeeded
        })
        .map(|record| record.sequence)
        .expect("clip source mutation cleanup syncs the parent directory");
    assert!(synced > removed);

    let recording = p("rec/trial.mcap");
    let spool = piezo_spool_path(&recording).unwrap();
    let mut writer = PiezoSpoolWriter::create_new(&mut vfs, &recording).unwrap();
    writer
        .append_batch(
            &mut vfs,
            &[PiezoSample {
                device_us: 100,
                raw: 7,
                host_mono_ns: 1_000_000,
            }],
        )
        .unwrap();
    writer.discard(&mut vfs).unwrap();
    assert!(vfs.symlink_metadata(&spool).is_err());
    let history = vfs.operation_history();
    let removed = history
        .iter()
        .rev()
        .find(|record| {
            record.operation == VfsOperation::RemoveFile
                && record.path == spool
                && record.result == StorageOperationResult::Succeeded
        })
        .map(|record| record.sequence)
        .expect("spool discard removes the spool file");
    let synced = history
        .iter()
        .rev()
        .find(|record| {
            record.operation == VfsOperation::SyncDir
                && record.path == p("rec")
                && record.sequence > removed
                && record.result == StorageOperationResult::Succeeded
        })
        .map(|record| record.sequence)
        .expect("spool discard syncs the parent directory");
    assert!(synced > removed);

    let raw_recording = p("rec/durable.mcap");
    let durable_raw =
        RawEvt3Recording::create(&mut vfs, &raw_recording, 1_000, 1_280, 720).unwrap();
    let raw_path = durable_raw.path().clone();
    vfs.crash();
    assert!(vfs.symlink_metadata(&raw_path).is_ok());
    vfs.verify_invariants().unwrap();
}

fn seeded_run(seed: SimSeed) -> (String, StorageAccounting) {
    let mut rng = RngStream::new(seed, RngDomain::Storage, ActorId::new(1), 0).generator();
    let choice = rng.below(6);
    let mut clock = SimClock::new(SimTime::from_nanoseconds(1_000_000));
    let mut vfs = Vfs::new(big_limits()).unwrap();
    vfs.create_dir(&p("rec")).unwrap();
    vfs.sync_dir(&VfsPath::root()).unwrap();
    let recording = p("rec/stream.mcap");
    let raw = raw_evidence_path(&recording).unwrap();
    let mut recorder =
        RawEvt3Recording::create(&mut vfs, &recording, clock.now().nanoseconds(), 1280, 720)
            .unwrap();
    let rules = match choice {
        0 => vec![rule(
            VfsOperation::Write,
            Some(raw.clone()),
            FaultOutcome::ShortWrite { accepted_bytes: 4 },
        )],
        1 => vec![rule(
            VfsOperation::SyncFile,
            Some(raw.clone()),
            FaultOutcome::IoError {
                class: IoErrorClass::Uncategorized,
            },
        )],
        2 => vec![rule(
            VfsOperation::SyncFile,
            Some(raw.clone()),
            FaultOutcome::CrashBefore,
        )],
        3 => vec![rule(
            VfsOperation::SyncFile,
            Some(raw.clone()),
            FaultOutcome::CrashAfter,
        )],
        4 => vec![rule(
            VfsOperation::Truncate,
            Some(raw.clone()),
            FaultOutcome::IoError {
                class: IoErrorClass::InvalidInput,
            },
        )],
        _ => Vec::new(),
    };
    vfs.set_fault_plan(FaultPlan::new(rules).unwrap());
    let first = recorder.admit_block(&mut vfs, 10, 100, &[1, 2, 3, 4]);
    if first.is_ok() {
        let _second_admission = recorder.admit_block(&mut vfs, 20, 120, &[5, 6, 7, 8]);
    }
    let finish_time = clock
        .now()
        .checked_add(SimDuration::from_nanoseconds(1_000))
        .unwrap();
    clock.advance_to(finish_time).unwrap();
    let _finish_result = recorder.finish(&mut vfs, finish_time.nanoseconds());
    let _ = vfs.verify_invariants().unwrap();
    (vfs.state_hash().to_hex(), vfs.accounting())
}

#[test]
fn accepted_artifacts_survive_crash_and_incomplete_or_orphan_states_are_rejected() {
    let mut vfs = Vfs::new(big_limits()).unwrap();
    vfs.create_dir(&p("out")).unwrap();
    vfs.create_dir(&p("rec")).unwrap();
    vfs.sync_dir(&VfsPath::root()).unwrap();

    let rrd_path = p("out/final.rrd");
    let mut rrd = RrdArtifactWriter::create_new(&mut vfs, &rrd_path).unwrap();
    rrd.append_payload(&mut vfs, b"rrd-durable-payload")
        .unwrap();
    let rrd_receipt = rrd.finish(&mut vfs).unwrap();
    let rrd_bytes = vfs.file_bytes(&rrd_path).unwrap().to_vec();
    assert_eq!(rrd_receipt.file_bytes, rrd_bytes.len() as u64);
    assert_eq!(
        vfs.metadata(&rrd_path).unwrap().durable_bytes,
        rrd_bytes.len() as u64
    );
    assert!(!vfs.path_has_open_handle(&rrd_path));
    let accounting = vfs.accounting();
    assert!(accounting.durable_file_bytes >= rrd_bytes.len() as u64);
    assert!(accounting.file_syncs >= 1);
    assert!(accounting.dir_syncs >= 1);
    assert!(accounting.total_file_bytes <= vfs.limits().capacity_bytes);
    vfs.crash();
    assert_eq!(vfs.file_bytes(&rrd_path).unwrap(), rrd_bytes.as_slice());

    let recording_path = p("rec/crash-trial.mcap");
    let mut raw = RawEvt3Recording::create(&mut vfs, &recording_path, 1_000, 1_280, 720).unwrap();
    let raw_path = raw.path().clone();
    raw.admit_block(&mut vfs, 2_000, 500, &[1, 2, 3, 4])
        .unwrap();
    raw.finish(&mut vfs, 3_000).unwrap();
    let raw_bytes = vfs.file_bytes(&raw_path).unwrap().to_vec();
    assert!(!vfs.path_has_open_handle(&raw_path));
    assert_eq!(
        vfs.metadata(&raw_path).unwrap().durable_bytes,
        raw_bytes.len() as u64
    );
    let raw_expectation =
        FinalizationExpectation::new(FinalizationProtocol::RawEvt3Evidence, &raw_path);
    FinalizationOracle::verify(&vfs, &raw_expectation).unwrap();
    vfs.crash();
    assert_eq!(vfs.file_bytes(&raw_path).unwrap(), raw_bytes.as_slice());
    validate_raw_path(&vfs, &raw_path).unwrap();
    FinalizationOracle::verify(&vfs, &raw_expectation).unwrap();

    let spool_path = piezo_spool_path(&recording_path).unwrap();
    let samples = [PiezoSample {
        device_us: 100,
        raw: 7,
        host_mono_ns: 1_000_000,
    }];
    let mut spool = PiezoSpoolWriter::create_new(&mut vfs, &recording_path).unwrap();
    spool.append_batch(&mut vfs, &samples).unwrap();
    spool.finish(&mut vfs).unwrap();
    let spool_bytes = vfs.file_bytes(&spool_path).unwrap().to_vec();
    assert!(!vfs.path_has_open_handle(&spool_path));
    assert_eq!(
        vfs.metadata(&spool_path).unwrap().durable_bytes,
        spool_bytes.len() as u64
    );
    let spool_expectation =
        FinalizationExpectation::new(FinalizationProtocol::PiezoSpool, &spool_path);
    FinalizationOracle::verify(&vfs, &spool_expectation).unwrap();
    vfs.crash();
    assert_eq!(vfs.file_bytes(&spool_path).unwrap(), spool_bytes.as_slice());
    assert_eq!(read_piezo_spool(&vfs, &spool_path).unwrap().records, 1);
    FinalizationOracle::verify(&vfs, &spool_expectation).unwrap();

    let orphan_dir = p("unsynced");
    vfs.create_dir(&orphan_dir).unwrap();
    let orphan = p("unsynced/orphan.idx");
    let handle = vfs.create_new_file(&orphan).unwrap();
    vfs.write_all(handle, b"orphan-payload").unwrap();
    vfs.flush(handle).unwrap();
    vfs.sync_file(handle).unwrap();
    vfs.close(handle).unwrap();
    let orphan_expectation =
        FinalizationExpectation::new(FinalizationProtocol::ReplayIndex, &orphan);
    assert!(matches!(
        FinalizationOracle::verify(&vfs, &orphan_expectation),
        Err(FinalizationViolation::CommittedArtifactNotDurablyReachable { .. })
    ));
    let report = vfs.crash();
    assert!(report.discarded_files >= 1);
    assert!(vfs.symlink_metadata(&orphan).is_err());
    assert!(matches!(
        FinalizationOracle::verify(&vfs, &orphan_expectation),
        Err(FinalizationViolation::CommittedArtifactMissing { .. })
    ));

    let marker_artifact = p("rec/incomplete.mcap");
    let handle = vfs.create_new_file(&marker_artifact).unwrap();
    let mut marker = RecordingMarker::begin(&mut vfs, &marker_artifact).unwrap();
    let marker_path = marker.paths.marker.clone();
    let recovery_path = marker.paths.recovery.clone();
    vfs.write_all(handle, b"partial").unwrap();
    vfs.flush(handle).unwrap();
    vfs.sync_file(handle).unwrap();
    vfs.close(handle).unwrap();
    vfs.sync_dir(&p("rec")).unwrap();
    let marker_expectation =
        FinalizationExpectation::new(FinalizationProtocol::NativeRecordingMcap, &marker_artifact)
            .with_marker(&marker_path)
            .with_recovery(&recovery_path);
    assert!(matches!(
        FinalizationOracle::verify(&vfs, &marker_expectation),
        Err(FinalizationViolation::MarkerStillPresent { .. })
    ));
    marker.finish(&mut vfs).unwrap();
    vfs.crash();
    FinalizationOracle::verify(&vfs, &marker_expectation).unwrap();
}

#[test]
fn directory_sync_failures_fail_finalization_and_crash_discards_unaccepted_artifacts() {
    let mut vfs = Vfs::new(big_limits()).unwrap();
    vfs.create_dir(&p("out")).unwrap();
    vfs.create_dir(&p("rec")).unwrap();
    vfs.sync_dir(&VfsPath::root()).unwrap();

    let rrd_path = p("out/failed.rrd");
    let plan = FaultPlan::new(vec![rule(
        VfsOperation::SyncDir,
        Some(p("out")),
        FaultOutcome::IoError {
            class: IoErrorClass::Uncategorized,
        },
    )])
    .unwrap();
    vfs.set_fault_plan(plan);
    let mut rrd = RrdArtifactWriter::create_new(&mut vfs, &rrd_path).unwrap();
    rrd.append_payload(&mut vfs, b"rrd").unwrap();
    let error = rrd.finish(&mut vfs).unwrap_err();
    assert_eq!(error.stage, FinalizationStage::SyncDirectory);
    vfs.crash();
    assert!(vfs.symlink_metadata(&rrd_path).is_err());

    let recording_path = p("rec/failed.mcap");
    let raw_path = p("rec/failed.evt3");
    let mut raw = RawEvt3Recording::create(&mut vfs, &recording_path, 1_000, 1_280, 720).unwrap();
    raw.admit_block(&mut vfs, 2_000, 500, &[1, 2]).unwrap();
    let plan = FaultPlan::new(vec![rule(
        VfsOperation::SyncDir,
        Some(p("rec")),
        FaultOutcome::IoError {
            class: IoErrorClass::Uncategorized,
        },
    )])
    .unwrap();
    vfs.set_fault_plan(plan);
    let error = raw.finish(&mut vfs, 3_000).unwrap_err();
    assert_eq!(error.stage, FinalizationStage::SyncDirectory);
    vfs.crash();
    assert!(vfs.symlink_metadata(&raw_path).is_ok());
    assert!(matches!(
        validate_raw_path(&vfs, &raw_path).unwrap_err().kind,
        FinalizationErrorKind::Validation(ArtifactViolation::RawCompletionMissing)
    ));

    let spool_path = piezo_spool_path(&recording_path).unwrap();
    let plan = FaultPlan::new(vec![rule(
        VfsOperation::SyncDir,
        Some(p("rec")),
        FaultOutcome::IoError {
            class: IoErrorClass::Uncategorized,
        },
    )])
    .unwrap();
    vfs.set_fault_plan(plan);
    let mut spool = PiezoSpoolWriter::create_new(&mut vfs, &recording_path).unwrap();
    spool
        .append_batch(
            &mut vfs,
            &[PiezoSample {
                device_us: 100,
                raw: 7,
                host_mono_ns: 1_000_000,
            }],
        )
        .unwrap();
    let error = spool.finish(&mut vfs).unwrap_err();
    assert_eq!(error.stage, FinalizationStage::SyncDirectory);
    vfs.crash();
    assert!(vfs.symlink_metadata(&spool_path).is_err());
    vfs.verify_invariants().unwrap();
}

#[test]
fn finalization_oracle_rejects_marker_removal_missing_directory_sync_after_crash() {
    let mut vfs = Vfs::new(big_limits()).unwrap();
    let artifact = p("artifact.idx");
    write_durable_file(&mut vfs, &artifact, b"payload");
    vfs.sync_dir(&VfsPath::root()).unwrap();
    let marker = p("artifact.idx.incomplete");
    write_durable_file(&mut vfs, &marker, b"marker");
    vfs.sync_dir(&VfsPath::root()).unwrap();
    vfs.remove_file(&marker).unwrap();
    let expectation = FinalizationExpectation::new(FinalizationProtocol::ReplayIndex, &artifact)
        .with_marker(&marker);
    assert!(matches!(
        FinalizationOracle::verify(&vfs, &expectation),
        Err(FinalizationViolation::MarkerStillPresent { .. })
    ));
    vfs.sync_dir(&VfsPath::root()).unwrap();
    FinalizationOracle::verify(&vfs, &expectation).unwrap();
}

#[test]
fn seeded_fault_matrix_replays_identical_state_hashes() {
    let mut hashes = Vec::new();
    for seed_value in 1..=8 {
        let seed = SimSeed::new(seed_value);
        let first = seeded_run(seed);
        let second = seeded_run(seed);
        assert_eq!(first, second);
        hashes.push(first.0);
    }
    hashes.sort();
    hashes.dedup();
    assert!(hashes.len() >= 2);
}
