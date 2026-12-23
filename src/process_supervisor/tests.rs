use super::*;
use std::{
    fs,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
fn launch(args: &[&str], output: PathBuf) -> Launch {
    let worker = worker();
    let worker_text = worker.to_string_lossy();
    let args = args
        .iter()
        .filter(|argument| **argument != worker_text.as_ref())
        .map(|argument| (*argument).to_owned())
        .collect();
    Launch {
        program: worker,
        args,
        output,
        telemetry: true,
    }
}
fn worker() -> PathBuf {
    crate::backend_paths::native_replay_worker()
}

#[test]
#[ignore = "requires a connected event camera"]
fn live_calibration_only_reaches_completed_with_real_camera() {
    let supervisor = Supervisor::new();
    supervisor
        .start_source(
            Launch {
                program: crate::backend_paths::native_worker(),
                args: vec![
                    "camera".into(),
                    "--accumulation-ms".into(),
                    "50".into(),
                    "--preview-fps".into(),
                    "120".into(),
                ],
                output: PathBuf::new(),
                telemetry: true,
            },
            Some(capture_protocol::Source::Camera),
        )
        .expect("process supervisor test operation");
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let snapshot = supervisor.snapshot();
        if snapshot.phase == Phase::Running
            && snapshot.camera_ready
            && snapshot.device_capabilities.is_some()
            && snapshot.configuration_state.is_some()
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "camera did not become ready: {snapshot:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let directory = tempfile::tempdir().expect("process supervisor test operation");
    let destination = directory.path().join("calibration-only.mcap");
    supervisor
        .start_calibrated_recording(
            destination.display().to_string(),
            50,
            HotPixelMaskSelection::Detected,
            true,
            false,
        )
        .expect("process supervisor test operation");
    let deadline = Instant::now() + Duration::from_secs(45);
    loop {
        let state = supervisor.calibrated_recording();
        eprintln!(
            "calibration stage {:?} hot_pixel={:?} awaiting={:?} error={:?}",
            state.stage(),
            supervisor
                .snapshot()
                .hot_pixel
                .latest_report
                .as_ref()
                .map(|report| report.status),
            supervisor.snapshot().hot_pixel.awaiting_generation(),
            supervisor.snapshot().hot_pixel.failure_message()
        );
        if let Some(failure) = state.failure() {
            panic!("{}", failure.copy());
        }
        if state.stage() == CalibratedRecordingStage::Completed {
            break;
        }
        assert!(Instant::now() < deadline, "calibration timed out");
        supervisor.advance_calibrated_recording();
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(
        supervisor.calibrated_recording().stage(),
        CalibratedRecordingStage::Completed
    );
    supervisor.stop();
}

#[test]
fn completion_reason_separates_natural_end_from_operator_stop_and_failure() {
    assert_eq!(
        completion_reason_for(&Phase::Completed, false),
        Some(CompletionReason::NaturalEnd)
    );
    assert_eq!(
        completion_reason_for(&Phase::Completed, true),
        Some(CompletionReason::OperatorStop)
    );
    assert_eq!(
        completion_reason_for(&Phase::Error, false),
        Some(CompletionReason::Failed)
    );
    for phase in [
        Phase::Idle,
        Phase::Starting,
        Phase::Running,
        Phase::Stopping,
    ] {
        assert_eq!(completion_reason_for(&phase, false), None);
    }
}

#[test]
fn texture_keeps_sparse_positive_and_negative_pixels() {
    let frame = PreviewFrame::from_compact(1, 10, vec![0, 1, 0, 2, 0, 0], 3, 2, 3, 2)
        .expect("valid test frame");
    assert_eq!((frame.positive_count, frame.negative_count), (1, 1));
    let bytes = frame.rgba_pixels();
    assert_eq!(bytes.len(), 24);
    assert_eq!(&bytes[4..8], &[255, 205, 0, 255]);
    assert_eq!(&bytes[12..16], &[0, 184, 255, 255]);
    assert_eq!(
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[0..3] == [255, 205, 0])
            .count(),
        1
    );
    assert_eq!(
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[0..3] == [0, 184, 255])
            .count(),
        1
    );
    let invalid = PreviewFrame::from_compact(2, 20, vec![3], 1, 1, 1, 1)
        .expect("invalid pixel maps to black");
    assert_eq!(invalid.rgba_pixels(), vec![0, 0, 0, 255]);
    assert!(PreviewFrame::from_compact(3, 30, vec![0], 2, 2, 2, 2).is_err());
}
fn wait(s: &Supervisor, phase: Phase) -> Snapshot {
    let subscription = s.subscribe();
    wait_for_event(
        s,
        &subscription,
        Instant::now() + Duration::from_secs(8),
        |snapshot| snapshot.phase == phase,
        "supervisor did not reach the requested phase",
    )
}
fn wait_frame(s: &Supervisor) {
    let subscription = s.subscribe();
    wait_for_synthetic_ready(s, &subscription);
    let snapshot = wait_for_event(
        s,
        &subscription,
        Instant::now() + Duration::from_secs(5),
        |snapshot| {
            snapshot.frame.is_some() || matches!(snapshot.phase, Phase::Error | Phase::Completed)
        },
        "binary frame handshake timed out after acknowledged source startup",
    );
    assert!(snapshot.frame.is_some(), "{snapshot:?}");
}

fn wait_for_event(
    supervisor: &Supervisor,
    subscription: &SnapshotSubscription,
    deadline: Instant,
    predicate: impl Fn(&Snapshot) -> bool,
    message: &str,
) -> Snapshot {
    loop {
        let snapshot = supervisor.snapshot();
        if predicate(&snapshot) {
            return snapshot;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "{message}: {snapshot:?}");
        assert!(
            subscription.wait_timeout(remaining),
            "{message}: {snapshot:?}"
        );
    }
}

fn wait_for_initial_configuration(
    supervisor: &Supervisor,
    subscription: &SnapshotSubscription,
) -> Snapshot {
    let ready = wait_for_event(
        supervisor,
        subscription,
        Instant::now() + Duration::from_secs(30),
        |snapshot| {
            snapshot
                .configuration_state
                .as_ref()
                .is_some_and(|state| state.session_generation > 0)
                || matches!(snapshot.phase, Phase::Completed | Phase::Error)
        },
        "worker did not publish its startup identity",
    );
    assert!(
        ready
            .configuration_state
            .as_ref()
            .is_some_and(|state| state.session_generation > 0),
        "worker exited without its startup identity: {ready:?}"
    );
    ready
}

fn wait_for_synthetic_ready(supervisor: &Supervisor, subscription: &SnapshotSubscription) {
    let ready = wait_for_initial_configuration(supervisor, subscription);
    assert!(
        ready
            .configuration_state
            .as_ref()
            .expect("process supervisor test operation")
            .session_generation
            > 0,
        "worker must acknowledge its own initial configuration"
    );
    assert_eq!(ready.phase, Phase::Running, "{ready:?}");
}

fn wait_until_synthetic_recorded(
    supervisor: &Supervisor,
    subscription: &SnapshotSubscription,
) -> capture_protocol::RecordingDiagnostics {
    let deadline = Instant::now() + Duration::from_secs(8);
    let snapshot = wait_for_event(
        supervisor,
        subscription,
        deadline,
        |snapshot| {
            snapshot.diagnostics.as_ref().is_some_and(|diagnostics| {
                diagnostics.recording.phase
                    == Some(capture_protocol::wire::RecordingPhase::Recording)
                    && diagnostics
                        .recording
                        .events_written
                        .is_some_and(|count| count > 0)
            })
        },
        "synthetic recording did not publish written events",
    );
    snapshot
        .diagnostics
        .as_ref()
        .expect("process supervisor test operation")
        .recording
        .clone()
}

fn frame_message(sequence: u64, pixels: &[u8]) -> Vec<u8> {
    let mut builder = flatbuffers::FlatBufferBuilder::new();
    let pixels = builder.create_vector(pixels);
    let frame = capture_protocol::wire::Frame::create(
        &mut builder,
        &capture_protocol::wire::FrameArgs {
            sequence,
            width: 2,
            height: 1,
            sensor_width: 2,
            sensor_height: 1,
            sensor_clock_us: sequence,
            pixels: Some(pixels),
        },
    );
    let envelope = capture_protocol::wire::Envelope::create(
        &mut builder,
        &capture_protocol::wire::EnvelopeArgs {
            version: 1,
            payload_type: capture_protocol::wire::Payload::Frame,
            payload: Some(frame.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    builder.finished_data().to_vec()
}

fn error_message(category: &str, message: &str) -> Vec<u8> {
    let mut builder = flatbuffers::FlatBufferBuilder::new();
    let category = builder.create_string(category);
    let message = builder.create_string(message);
    let error = capture_protocol::wire::SessionError::create(
        &mut builder,
        &capture_protocol::wire::SessionErrorArgs {
            category: Some(category),
            message: Some(message),
        },
    );
    let envelope = capture_protocol::wire::Envelope::create(
        &mut builder,
        &capture_protocol::wire::EnvelopeArgs {
            version: 1,
            payload_type: capture_protocol::wire::Payload::SessionError,
            payload: Some(error.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    builder.finished_data().to_vec()
}

fn finished_message(total_events: u64) -> Vec<u8> {
    let mut builder = flatbuffers::FlatBufferBuilder::new();
    let finished = capture_protocol::wire::SessionFinished::create(
        &mut builder,
        &capture_protocol::wire::SessionFinishedArgs {
            total_events,
            elapsed_seconds: 0.1,
            error: None,
        },
    );
    let envelope = capture_protocol::wire::Envelope::create(
        &mut builder,
        &capture_protocol::wire::EnvelopeArgs {
            version: 1,
            payload_type: capture_protocol::wire::Payload::SessionFinished,
            payload: Some(finished.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    builder.finished_data().to_vec()
}

fn diagnostics_message(phase: capture_protocol::wire::RecordingPhase, path: &str) -> Vec<u8> {
    diagnostics_message_tagged(
        1,
        1,
        capture_protocol::wire::RecordingOutcome::Unknown,
        phase,
        path,
    )
}

fn diagnostics_message_tagged(
    generation: u64,
    sequence: u64,
    outcome: capture_protocol::wire::RecordingOutcome,
    phase: capture_protocol::wire::RecordingPhase,
    path: &str,
) -> Vec<u8> {
    let mut builder = flatbuffers::FlatBufferBuilder::new();
    let path = builder.create_string(path);
    let recording = capture_protocol::wire::RecordingDiagnostics::create(
        &mut builder,
        &capture_protocol::wire::RecordingDiagnosticsArgs {
            phase: phase.into(),
            path: Some(path),
            finalized: false,
            outcome: outcome.into(),
            ..Default::default()
        },
    );
    let diagnostics = capture_protocol::wire::Diagnostics::create(
        &mut builder,
        &capture_protocol::wire::DiagnosticsArgs {
            recording: Some(recording),
            session_generation: generation,
            diagnostic_sequence: sequence,
            ..Default::default()
        },
    );
    let envelope = capture_protocol::wire::Envelope::create(
        &mut builder,
        &capture_protocol::wire::EnvelopeArgs {
            version: 1,
            payload_type: capture_protocol::wire::Payload::Diagnostics,
            payload: Some(diagnostics.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    builder.finished_data().to_vec()
}

static NEXT_FIXTURE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

struct LifecycleDiagnosticsFixture<'a> {
    phase: capture_protocol::wire::RecordingPhase,
    outcome: capture_protocol::wire::RecordingOutcome,
    finalized: bool,
    raw_phase: capture_protocol::wire::RawEvidencePhase,
    raw_path: Option<&'a str>,
    raw_error: Option<&'a str>,
    raw_category: Option<&'a str>,
    derived_phase: capture_protocol::wire::DerivedMcapPhase,
    derived_error: Option<&'a str>,
    derived_category: Option<&'a str>,
    error: Option<&'a str>,
    error_category: Option<&'a str>,
}

fn lifecycle_diagnostics_message(fixture: &LifecycleDiagnosticsFixture<'_>) -> Vec<u8> {
    use capture_protocol::wire;
    let mut builder = flatbuffers::FlatBufferBuilder::new();
    let path = builder.create_string("fixture.mcap");
    let raw_path = fixture.raw_path.map(|value| builder.create_string(value));
    let raw_error = fixture.raw_error.map(|value| builder.create_string(value));
    let raw_category = fixture
        .raw_category
        .map(|value| builder.create_string(value));
    let derived_path = builder.create_string("fixture.mcap");
    let derived_error = fixture
        .derived_error
        .map(|value| builder.create_string(value));
    let derived_category = fixture
        .derived_category
        .map(|value| builder.create_string(value));
    let error = fixture.error.map(|value| builder.create_string(value));
    let error_category = fixture
        .error_category
        .map(|value| builder.create_string(value));
    let raw_evidence = wire::RawEvidenceDiagnostics::create(
        &mut builder,
        &wire::RawEvidenceDiagnosticsArgs {
            phase: fixture.raw_phase.into(),
            path: raw_path,
            bytes_written: 1,
            blocks_written: 1,
            blocks_admitted: 1,
            finalized: fixture.raw_phase == wire::RawEvidencePhase::Complete,
            error: raw_error,
            error_category: raw_category,
        },
    );
    let derived_mcap = wire::DerivedMcapDiagnostics::create(
        &mut builder,
        &wire::DerivedMcapDiagnosticsArgs {
            phase: fixture.derived_phase.into(),
            path: Some(derived_path),
            bytes_written: 1,
            events_written: 1,
            triggers_written: 1,
            finalized: fixture.derived_phase == wire::DerivedMcapPhase::Complete,
            error: derived_error,
            error_category: derived_category,
            ..Default::default()
        },
    );
    let recording = wire::RecordingDiagnostics::create(
        &mut builder,
        &wire::RecordingDiagnosticsArgs {
            phase: fixture.phase.into(),
            path: Some(path),
            bytes_written: 1,
            events_written: 1,
            triggers_written: 1,
            queue_bytes: 0,
            finalized: fixture.finalized,
            error,
            error_category,
            outcome: fixture.outcome.into(),
            raw_evidence: Some(raw_evidence),
            derived_mcap: Some(derived_mcap),
        },
    );
    let diagnostics = wire::Diagnostics::create(
        &mut builder,
        &wire::DiagnosticsArgs {
            recording: Some(recording),
            session_generation: 1,
            diagnostic_sequence: 1,
            ..Default::default()
        },
    );
    let envelope = wire::Envelope::create(
        &mut builder,
        &wire::EnvelopeArgs {
            version: 1,
            payload_type: wire::Payload::Diagnostics,
            payload: Some(diagnostics.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    builder.finished_data().to_vec()
}

fn fixture_program() -> PathBuf {
    let root = std::env::var_os("PROPHESEE_SOURCE_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    root.join("target").join("debug").join("supervisor_fixture")
}

fn fixture_file(bytes: &[u8]) -> PathBuf {
    let sequence = NEXT_FIXTURE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "prophesee-supervisor-fixture-{}-{sequence}.bin",
        std::process::id()
    ));
    fs::write(&path, bytes).expect("write supervisor fixture input");
    path
}

fn fixture_launch(
    payload: &[u8],
    stderr: &[u8],
    exit: i32,
    hold_stdin: bool,
    ignore_sigint: bool,
    stall: bool,
    announce: bool,
) -> Launch {
    let mut args = Vec::new();
    if !payload.is_empty() {
        args.push("--payload".to_owned());
        args.push(fixture_file(payload).to_string_lossy().into_owned());
    }
    if !stderr.is_empty() {
        args.push("--stderr".to_owned());
        args.push(fixture_file(stderr).to_string_lossy().into_owned());
    }
    if exit != 0 {
        args.push("--exit".to_owned());
        args.push(exit.to_string());
    }
    if hold_stdin {
        args.push("--hold-stdin".to_owned());
    }
    if ignore_sigint {
        args.push("--ignore-sigint".to_owned());
    }
    if stall {
        args.push("--stall".to_owned());
    }
    if announce {
        args.push("--announce".to_owned());
    }
    Launch {
        program: fixture_program(),
        args,
        output: PathBuf::new(),
        telemetry: false,
    }
}

fn child_for_bytes(bytes: &[u8], stderr: &str, exit: i32) -> Launch {
    fixture_launch(bytes, stderr.as_bytes(), exit, false, false, false, false)
}

#[test]
fn real_child_error_packets_are_typed_deduplicated_and_not_joined_with_stderr() {
    let cause = "EVK4: device not found; EVK3 HD: device not found";
    let mut bytes = error_message("camera_unavailable", cause);
    bytes.extend(error_message("camera_unavailable", cause));
    bytes.extend(error_message("camera_busy", cause));
    let launch = child_for_bytes(&bytes, "native_worker: duplicated detail\n", 0);
    let supervisor = Supervisor::new();
    let subscription = supervisor.subscribe();
    supervisor
        .start_source(launch, Some(capture_protocol::Source::Camera))
        .expect("process supervisor test operation");
    let snapshot = wait_for_event(
        &supervisor,
        &subscription,
        Instant::now() + Duration::from_secs(8),
        |snapshot| snapshot.phase == Phase::Error && snapshot.session_errors.len() == 2,
        "camera error packet was not retained as one typed diagnostic",
    );
    assert_eq!(
        snapshot.session_errors[0].kind,
        crate::session_diagnostics::DiagnosticKind::CameraUnavailable
    );
    assert_eq!(snapshot.session_errors[0].detail, cause);
    assert_eq!(
        snapshot.session_errors[1].kind,
        crate::session_diagnostics::DiagnosticKind::CameraBusy
    );
    assert!(snapshot.stderr.contains("duplicated detail"));
    assert!(!snapshot.message.contains(cause));
    let primary = SessionDiagnostic::primary(&snapshot.session_errors)
        .expect("process supervisor test operation");
    assert_eq!(primary.title(), "No camera connected");
    assert_eq!(primary.copy_text().matches(cause).count(), 1);
}

#[test]
fn reader_state_caps_diagnostic_count_and_deduplicates_category_and_cause() {
    use crate::session_diagnostics::DiagnosticCategory;
    let mut state = ReaderState::default();
    state.push_session_error(DiagnosticCategory::CameraUnavailable, "same cause");
    state.push_session_error(DiagnosticCategory::CameraUnavailable, "same cause");
    assert_eq!(state.session_errors.len(), 1);
    state.push_session_error(DiagnosticCategory::CameraBusy, "same cause");
    assert_eq!(state.session_errors.len(), 2);
    for index in 0..(MAX_SESSION_DIAGNOSTICS + 4) {
        state.push_session_error(
            DiagnosticCategory::CameraRead,
            &format!("read error {index}"),
        );
    }
    assert_eq!(state.session_errors.len(), MAX_SESSION_DIAGNOSTICS);
    assert!(
        state
            .session_errors
            .iter()
            .all(|diagnostic| diagnostic.detail.len()
                <= crate::session_diagnostics::MAX_DIAGNOSTIC_DETAIL_BYTES)
    );
}

#[test]
fn retry_and_source_restart_clear_the_previous_error_set() {
    let mut bytes = error_message("camera_unavailable", "fixture: no camera");
    let supervisor = Supervisor::new();
    let subscription = supervisor.subscribe();
    let launch = |bytes: &[u8]| child_for_bytes(bytes, "", 0);
    supervisor
        .start_source(launch(&bytes), Some(capture_protocol::Source::Camera))
        .expect("process supervisor test operation");
    let first = wait_for_event(
        &supervisor,
        &subscription,
        Instant::now() + Duration::from_secs(8),
        |snapshot| snapshot.phase == Phase::Error && !snapshot.session_errors.is_empty(),
        "fixture camera error did not reach terminal state",
    );
    assert_eq!(first.session_errors.len(), 1);

    supervisor
        .start_source(
            launch(&finished_message(0)),
            Some(capture_protocol::Source::Camera),
        )
        .expect("process supervisor test operation");
    let retry = wait_for_event(
        &supervisor,
        &subscription,
        Instant::now() + Duration::from_secs(8),
        |snapshot| snapshot.phase == Phase::Completed,
        "camera retry fixture did not complete",
    );
    assert!(retry.session_errors.is_empty());

    bytes = error_message("camera_busy", "fixture: busy");
    supervisor
        .start_source(launch(&bytes), Some(capture_protocol::Source::Camera))
        .expect("process supervisor test operation");
    let second = wait_for_event(
        &supervisor,
        &subscription,
        Instant::now() + Duration::from_secs(8),
        |snapshot| snapshot.phase == Phase::Error && !snapshot.session_errors.is_empty(),
        "second fixture error did not reach terminal state",
    );
    assert_eq!(
        second.session_errors[0].kind,
        crate::session_diagnostics::DiagnosticKind::CameraBusy
    );

    supervisor
        .start_source(
            launch(&finished_message(0)),
            Some(capture_protocol::Source::Synthetic),
        )
        .expect("process supervisor test operation");
    let changed_source = wait_for_event(
        &supervisor,
        &subscription,
        Instant::now() + Duration::from_secs(8),
        |snapshot| snapshot.phase == Phase::Completed,
        "source restart fixture did not complete",
    );
    assert_eq!(
        changed_source.source,
        Some(capture_protocol::Source::Synthetic)
    );
    assert!(changed_source.session_errors.is_empty());
}

fn decoded_event_count(path: &std::path::Path) -> u64 {
    let bytes = fs::read(path).expect("read native MCAP for event count");
    let mut total = 0_u64;
    for message in mcap::MessageStream::new(&bytes).expect("open native MCAP messages") {
        let message = message.expect("read native MCAP message");
        if message.channel.topic == "/events" {
            total += u64::from(u32::from_le_bytes(
                message.data[4..8]
                    .try_into()
                    .expect("native event batch count"),
            ));
        }
    }
    total
}
fn replay_recording(path: &Path) -> (u64, u64) {
    use native_recording::NativeRecorder;
    use native_stream_types::{NativeBatch, NativeDeviceInfo, NativeEvent, NativeTrigger};
    let info = NativeDeviceInfo {
        name: "Synthetic replay fixture".into(),
        serial: "fixture-serial".into(),
        width: 32,
        height: 24,
    };
    let batch = NativeBatch {
        events: vec![
            NativeEvent {
                t_us: 100,
                x: 1,
                y: 1,
                on: true,
            },
            NativeEvent {
                t_us: 110,
                x: 2,
                y: 2,
                on: false,
            },
            NativeEvent {
                t_us: 120,
                x: 3,
                y: 3,
                on: true,
            },
            NativeEvent {
                t_us: 130,
                x: 4,
                y: 4,
                on: true,
            },
        ],
        triggers: vec![
            NativeTrigger {
                t_us: 130,
                id: 0,
                rising: true,
            },
            NativeTrigger {
                t_us: 130,
                id: 1,
                rising: false,
            },
        ],
        sensor_clock_us: 130,
        received_at: Instant::now(),
        health: None,
    };
    let mut recorder =
        NativeRecorder::start(path, &info, None).expect("start native replay fixture");
    recorder
        .submit(Arc::new(batch))
        .expect("submit native replay fixture");
    let receipt = recorder.finish().expect("finalize native replay fixture");
    (receipt.events_written, receipt.triggers_written)
}
fn file_sha256(path: &Path) -> String {
    use sha2::{Digest, Sha256};
    let digest: [u8; 32] = Sha256::digest(fs::read(path).expect("read hashed file")).into();
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}
fn directory_entries(path: &Path) -> Vec<std::ffi::OsString> {
    let mut entries = fs::read_dir(path)
        .expect("process supervisor test operation")
        .map(|entry| {
            entry
                .expect("process supervisor test operation")
                .file_name()
        })
        .collect::<Vec<_>>();
    entries.sort();
    entries
}
#[test]
fn shared_snapshot_read_does_not_flush_pending_bench_setup_or_clone() {
    let supervisor = Supervisor::new();
    supervisor.suppress_bench_spawn_for_test();
    let _control = supervisor.install_test_control_channel(Snapshot {
        message: "locked".into(),
        recording_context_locked: true,
        ..Snapshot::default()
    });
    let targets = native_instruments::BenchInstrumentTargets::WavegenOnly;
    supervisor.sync_bench_requirements(crate::hardware_requirements::BenchRequirements::new(
        targets,
        native_instruments::BenchPreset::default(),
        false,
    ));
    let first = supervisor.snapshot_shared();
    let second = supervisor.snapshot_shared();
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(first.message, "locked");
    assert!(matches!(
        *supervisor.bench.pending_setup.lock().expect("process supervisor test operation"),
        PendingBenchSetup::Desired {
            targets: pending_targets,
            ..
        } if pending_targets == targets
    ));
    assert_eq!(supervisor.snapshot().message, "locked");
    assert_eq!(supervisor.bench_state().updated_unix_ms, 0);
    assert_eq!(supervisor.bench_state_snapshot().updated_unix_ms, 0);
    assert!(matches!(
        *supervisor.bench.pending_setup.lock().expect("process supervisor test operation"),
        PendingBenchSetup::Desired {
            targets: pending_targets,
            ..
        } if pending_targets == targets
    ));
    set(&supervisor.inner, &supervisor.notifications, |snapshot| {
        snapshot.message = "updated".into();
    });
    let updated = supervisor.snapshot_shared();
    assert!(!Arc::ptr_eq(&first, &updated));
    assert_eq!(first.message, "locked");
    assert_eq!(updated.message, "updated");
    assert_eq!(supervisor.bench_state().updated_unix_ms, 0);
    assert!(matches!(
        *supervisor.bench.pending_setup.lock().expect("process supervisor test operation"),
        PendingBenchSetup::Desired {
            targets: pending_targets,
            ..
        } if pending_targets == targets
    ));
}

#[test]
fn bench_state_timestamp_stays_stable_through_starting_and_changes_on_failure() {
    let supervisor = Supervisor::new();
    supervisor.suppress_bench_spawn_for_test();
    let targets = native_instruments::BenchInstrumentTargets::WavegenOnly;
    let preset = native_instruments::BenchPreset::default();

    let stopped_stamp = supervisor.bench_state().updated_unix_ms;
    supervisor.set_bench_auto_setup(targets, preset);
    assert_eq!(supervisor.bench_state().updated_unix_ms, stopped_stamp);
    assert_eq!(
        supervisor.bench_state_snapshot().updated_unix_ms,
        stopped_stamp
    );
    supervisor.bench_record_event(BenchEvent::StartFailed("wavegen missing".into()));
    let failed_stamp = supervisor.bench_state().updated_unix_ms;
    assert_ne!(failed_stamp, stopped_stamp);
    assert_eq!(
        supervisor.bench_state_snapshot().updated_unix_ms,
        failed_stamp
    );

    supervisor.set_bench_auto_setup(targets, preset);
    assert_eq!(supervisor.bench_state().updated_unix_ms, failed_stamp);
    supervisor.bench_record_event(BenchEvent::StartFailed("wavegen still missing".into()));
    let second_failed_stamp = supervisor.bench_state().updated_unix_ms;
    assert_ne!(second_failed_stamp, failed_stamp);

    assert!(supervisor.reconcile_bench(BenchReconcileTrigger::OperatorRecheck));
    assert_eq!(
        supervisor.bench_state().updated_unix_ms,
        second_failed_stamp
    );
    assert_eq!(
        supervisor.bench_state_snapshot().updated_unix_ms,
        second_failed_stamp
    );
}

#[test]
fn synthetic_child_publishes_final_count_and_image_without_output_file() {
    let mut encoded = frame_message(1, &[1, 2]);
    encoded.extend(finished_message(2));
    let supervisor = Supervisor::new();
    supervisor
        .start(child_for_bytes(&encoded, "", 0))
        .expect("process supervisor test operation");
    let done = wait(&supervisor, Phase::Completed);
    assert_eq!(done.total_events, 2);
    assert_eq!(done.output_bytes, 0);
    assert_eq!(done.completion_reason, Some(CompletionReason::NaturalEnd));
    let frame = done
        .frame
        .expect("replay frame must be published before completion");
    assert_eq!((frame.sensor_width, frame.sensor_height), (2, 1));
    assert_eq!((frame.positive_count, frame.negative_count), (1, 1));
}
#[test]
fn native_worker_replays_production_mcap_to_eof() {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("process supervisor test operation")
        .as_nanos();
    let directory = std::env::temp_dir().join(format!(
        "prophesee replay ü {} {unique}",
        std::process::id()
    ));
    fs::create_dir(&directory).expect("process supervisor test operation");
    let input = directory.join("recording with spaces ü.mcap");
    let (expected_events, expected_triggers) = replay_recording(&input);
    assert_eq!((expected_events, expected_triggers), (4, 2));
    let before_hash = file_sha256(&input);
    let before_entries = directory_entries(&directory);
    let supervisor = Supervisor::new();
    let subscription = supervisor.subscribe();
    supervisor
        .start(Launch {
            program: worker(),
            args: vec![
                "replay".into(),
                "--input".into(),
                input.to_string_lossy().into_owned(),
                "--accumulation-ms".into(),
                "50".into(),
            ],
            output: PathBuf::new(),
            telemetry: true,
        })
        .expect("process supervisor test operation");
    wait_for_initial_configuration(&supervisor, &subscription);
    let eof = wait_for_event(
        &supervisor,
        &subscription,
        Instant::now() + Duration::from_secs(10),
        |snapshot| snapshot.total_events == expected_events && snapshot.frame.is_some(),
        "native replay did not reach EOF and publish its final frame",
    );
    assert_eq!(eof.phase, Phase::Running);
    assert_eq!(eof.output_bytes, 0);
    let frame = eof
        .frame
        .expect("replay must flush its final rendered frame");
    assert_eq!((frame.sensor_width, frame.sensor_height), (32, 24));
    assert!(frame.positive_count + frame.negative_count > 0);
    supervisor.stop();
    let done = wait(&supervisor, Phase::Completed);
    assert_eq!(done.total_events, expected_events);
    assert_eq!(done.completion_reason, Some(CompletionReason::OperatorStop));
    assert_eq!(file_sha256(&input), before_hash);
    assert_eq!(directory_entries(&directory), before_entries);
    fs::remove_dir_all(directory).expect("process supervisor test operation");
}
fn replay_analysis_launch(input: &Path) -> Launch {
    Launch {
        program: worker(),
        args: [
            "replay".to_owned(),
            "--input".to_owned(),
            input.to_string_lossy().into_owned(),
            "--accumulation-ms".to_owned(),
            "50".to_owned(),
        ]
        .into(),
        output: PathBuf::new(),
        telemetry: true,
    }
}

fn replay_analysis_ready_message(generation: u64, source_path: &str) -> Vec<u8> {
    use capture_protocol::wire;
    let mut builder = flatbuffers::FlatBufferBuilder::new();
    let source = builder.create_string(source_path);
    let timeline = wire::ReplayTimelineDescriptor::create(
        &mut builder,
        &wire::ReplayTimelineDescriptorArgs {
            source_path: Some(source),
            start_us: 0,
            end_us_inclusive: 1_000,
            cursor_us: 0,
            width: 32,
            height: 24,
            rate: 1.0,
            ..Default::default()
        },
    );
    let snapshot = wire::ReplayAnalysisSnapshot::create(
        &mut builder,
        &wire::ReplayAnalysisSnapshotArgs {
            timeline: Some(timeline),
            ..Default::default()
        },
    );
    let ready = wire::ReplayAnalysisReady::create(
        &mut builder,
        &wire::ReplayAnalysisReadyArgs {
            generation,
            snapshot: Some(snapshot),
        },
    );
    let envelope = wire::Envelope::create(
        &mut builder,
        &wire::EnvelopeArgs {
            version: 1,
            payload_type: wire::Payload::ReplayAnalysisReady,
            payload: Some(ready.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    builder.finished_data().to_vec()
}

fn replay_result_from_events(
    events: &[ReplayAnalysisEvent],
    generation: u64,
    request_id: u64,
) -> Option<ReplayAnalysisResult> {
    events.iter().find_map(|event| match event {
        ReplayAnalysisEvent::Result(result)
            if result.generation.0 == generation && result.request_id.0 == request_id =>
        {
            Some(result.as_ref().clone())
        }
        _ => None,
    })
}

fn wait_for_replay_result_events(
    supervisor: &Supervisor,
    subscription: &SnapshotSubscription,
    generation: u64,
    request_id: u64,
    deadline: Instant,
) -> (ReplayAnalysisResult, Vec<ReplayAnalysisEvent>) {
    loop {
        let events = supervisor.take_replay_analysis_events();
        if let Some(result) = replay_result_from_events(&events, generation, request_id) {
            return (result, events);
        }
        let snapshot = supervisor.snapshot();
        if matches!(snapshot.phase, Phase::Completed | Phase::Error) {
            let trailing = supervisor.take_replay_analysis_events();
            if let Some(result) = replay_result_from_events(&trailing, generation, request_id) {
                return (result, trailing);
            }
            assert!(
                !matches!(snapshot.phase, Phase::Completed | Phase::Error),
                "replay acknowledgement {generation}/{request_id} ended without a result: {snapshot:?}; trailing events: {trailing:?}"
            );
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "replay acknowledgement {generation}/{request_id} timed out: {:?}",
            snapshot
        );
        assert!(
            subscription.wait_timeout(remaining),
            "replay acknowledgement {generation}/{request_id} produced no supervisor event: {:?}",
            supervisor.snapshot()
        );
    }
}

fn wait_for_replay_result(
    supervisor: &Supervisor,
    subscription: &SnapshotSubscription,
    generation: u64,
    request_id: u64,
    deadline: Instant,
) -> ReplayAnalysisResult {
    let (result, _events) = wait_for_replay_result_events(
        supervisor,
        subscription,
        generation,
        request_id,
        deadline,
    );
    result
}

#[test]
fn native_worker_replay_analysis_handshakes_dispatches_after_eof_and_reopens() {
    for _ in 0..8 {
        replay_analysis_handshake_and_reopen_cycle();
    }
}

fn replay_analysis_handshake_and_reopen_cycle() {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("process supervisor test operation")
        .as_nanos();
    let directory = std::env::temp_dir().join(format!(
        "prophesee analysis replay ü {} {unique}",
        std::process::id()
    ));
    fs::create_dir(&directory).expect("process supervisor test operation");
    let directory = directory
        .canonicalize()
        .expect("process supervisor test operation");
    let input = directory.join("analysis source with spaces ü.mcap");
    let export = directory.join("analysis exported clip.mcap");
    let (expected_events, expected_triggers) = replay_recording(&input);
    assert_eq!((expected_events, expected_triggers), (4, 2));
    let before_hash = file_sha256(&input);
    let supervisor = Supervisor::new();
    let subscription = supervisor.subscribe();
    supervisor
        .start_source(
            replay_analysis_launch(&input),
            Some(capture_protocol::Source::Replay),
        )
        .expect("process supervisor test operation");
    let ready_snapshot = wait_for_event(
        &supervisor,
        &subscription,
        Instant::now() + Duration::from_secs(20),
        |snapshot| snapshot.phase == Phase::Running && snapshot.replay_analysis_ready.is_some(),
        "production replay worker did not provide validated analysis readiness",
    );
    let ready = ready_snapshot
        .replay_analysis_ready
        .expect("validated replay readiness was observed");
    let generation = ready.generation.0;
    assert_ne!(generation, 0);
    assert_eq!(
        ready.snapshot.timeline.source_path,
        input
            .canonicalize()
            .expect("process supervisor test operation")
    );
    let eof_snapshot = wait_for_event(
        &supervisor,
        &subscription,
        Instant::now() + Duration::from_secs(20),
        |snapshot| snapshot.phase == Phase::Running && snapshot.total_events == expected_events,
        "replay did not consume its MCAP through EOF while retaining the analysis session",
    );
    assert_eq!(eof_snapshot.phase, Phase::Running);
    assert!(eof_snapshot.replay_analysis_ready.is_some());

    let stale_request = ReplayAnalysisRequest {
        generation: crate::replay_analysis::ReplaySessionGeneration(generation + 1),
        request_id: crate::replay_analysis::ReplayRequestId(1),
        input_path: input.clone(),
        operation: ReplayOperation::SetPlayback { playing: false },
    };
    assert!(
        supervisor
            .submit_replay_analysis_request(stale_request)
            .unwrap_err()
            .contains("stale")
    );

    supervisor
        .submit_replay_analysis_request(ReplayAnalysisRequest {
            generation: ready.generation,
            request_id: crate::replay_analysis::ReplayRequestId(1),
            input_path: input.clone(),
            operation: ReplayOperation::SetPlayback { playing: false },
        })
        .unwrap_or_else(|error| {
            panic!(
                "replay pause admission failed: {error}; snapshot={:?}",
                supervisor.snapshot()
            )
        });
    let paused = wait_for_replay_result(
        &supervisor,
        &subscription,
        generation,
        1,
        Instant::now() + Duration::from_secs(20),
    );
    let crate::replay_analysis::ReplayAnalysisOutcome::Applied {
        snapshot: paused_snapshot,
        ..
    } = paused.outcome
    else {
        panic!("playback pause was not acknowledged by the replay worker: {paused:?}");
    };
    assert!(!paused_snapshot.timeline.playing);

    supervisor
        .submit_replay_analysis_request(ReplayAnalysisRequest {
            generation: ready.generation,
            request_id: crate::replay_analysis::ReplayRequestId(2),
            input_path: input.clone(),
            operation: ReplayOperation::Seek {
                sensor_time_us: 110,
                reset_temporal_state: true,
            },
        })
        .expect("process supervisor test operation");
    let sought = wait_for_replay_result(
        &supervisor,
        &subscription,
        generation,
        2,
        Instant::now() + Duration::from_secs(20),
    );
    let crate::replay_analysis::ReplayAnalysisOutcome::Applied {
        snapshot: sought_snapshot,
        temporal_state_reset,
    } = sought.outcome
    else {
        panic!("seek was not acknowledged by the replay worker: {sought:?}");
    };
    assert_eq!(sought_snapshot.timeline.cursor_us, 110);
    assert!(temporal_state_reset);

    let filters = crate::replay_analysis::ReplayFilterChain {
        filters: vec![crate::replay_analysis::ReplayFilterSpec::Polarity(
            crate::replay_analysis::PolarityFilter {
                include_on: true,
                include_off: false,
            },
        )],
    };
    supervisor
        .submit_replay_analysis_request(ReplayAnalysisRequest {
            generation: ready.generation,
            request_id: crate::replay_analysis::ReplayRequestId(3),
            input_path: input.clone(),
            operation: ReplayOperation::SetFilters {
                filters: filters.clone(),
                preserve_original_events: true,
                reset_temporal_state: true,
            },
        })
        .expect("process supervisor test operation");
    let filtered = wait_for_replay_result(
        &supervisor,
        &subscription,
        generation,
        3,
        Instant::now() + Duration::from_secs(20),
    );
    let crate::replay_analysis::ReplayAnalysisOutcome::Applied {
        snapshot: filtered_snapshot,
        ..
    } = filtered.outcome
    else {
        panic!("filter update was not acknowledged by the replay worker: {filtered:?}");
    };
    assert_eq!(filtered_snapshot.filters, filters);

    let range = crate::replay_analysis::SensorTimeRange::new(100, 131)
        .expect("process supervisor test operation");
    supervisor
        .submit_replay_analysis_request(ReplayAnalysisRequest {
            generation: ready.generation,
            request_id: crate::replay_analysis::ReplayRequestId(4),
            input_path: input.clone(),
            operation: ReplayOperation::ExportClip {
                range,
                mode: crate::replay_analysis::ClipExportMode::OriginalEvents,
                filter_specs: crate::replay_analysis::ReplayFilterChain::empty(),
                output_path: export.clone(),
                source_generation: ready.generation,
            },
        })
        .expect("process supervisor test operation");
    let exported = wait_for_replay_result(
        &supervisor,
        &subscription,
        generation,
        4,
        Instant::now() + Duration::from_secs(20),
    );
    let crate::replay_analysis::ReplayAnalysisOutcome::Exported(receipt) = exported.outcome else {
        panic!("clip export was not acknowledged by the replay worker: {exported:?}");
    };
    assert_eq!(receipt.events_written, expected_events);
    assert_eq!(receipt.triggers_written, expected_triggers);
    assert_eq!(receipt.output_path, export);
    assert_eq!(decoded_event_count(&receipt.output_path), expected_events);
    assert_eq!(file_sha256(&input), before_hash);

    supervisor.stop();
    let stopped = wait_for_event(
        &supervisor,
        &subscription,
        Instant::now() + Duration::from_secs(10),
        |snapshot| matches!(snapshot.phase, Phase::Completed | Phase::Error),
        "replay analysis stop did not drain pipes and reap its worker",
    );
    assert_eq!(stopped.phase, Phase::Completed, "{}", stopped.message);

    assert!(stopped.replay_analysis_ready.is_none());
    assert!(
        supervisor
            .submit_replay_analysis_request(ReplayAnalysisRequest {
                generation: ready.generation,
                request_id: crate::replay_analysis::ReplayRequestId(5),
                input_path: input.clone(),
                operation: ReplayOperation::SetPlayback { playing: true },
            })
            .unwrap_err()
            .contains("active replay")
    );

    supervisor
        .start_source(
            replay_analysis_launch(&input),
            Some(capture_protocol::Source::Replay),
        )
        .expect("process supervisor test operation");
    let reopened_snapshot = wait_for_event(
        &supervisor,
        &subscription,
        Instant::now() + Duration::from_secs(20),
        |snapshot| snapshot.phase == Phase::Running && snapshot.replay_analysis_ready.is_some(),
        "reopened replay did not establish a new analysis readiness handshake",
    );
    let reopened = reopened_snapshot
        .replay_analysis_ready
        .expect("reopened replay readiness was observed");
    assert_ne!(reopened.generation, ready.generation);
    assert_eq!(
        reopened.snapshot.timeline.source_path,
        input
            .canonicalize()
            .expect("process supervisor test operation")
    );
    assert!(
        supervisor
            .submit_replay_analysis_request(ReplayAnalysisRequest {
                generation: ready.generation,
                request_id: crate::replay_analysis::ReplayRequestId(1),
                input_path: input.clone(),
                operation: ReplayOperation::Seek {
                    sensor_time_us: 120,
                    reset_temporal_state: true,
                },
            })
            .unwrap_err()
            .contains("stale")
    );
    supervisor
        .submit_replay_analysis_request(ReplayAnalysisRequest {
            generation: reopened.generation,
            request_id: crate::replay_analysis::ReplayRequestId(1),
            input_path: input.clone(),
            operation: ReplayOperation::Seek {
                sensor_time_us: 120,
                reset_temporal_state: true,
            },
        })
        .expect("process supervisor test operation");
    let reopened_seek = wait_for_replay_result(
        &supervisor,
        &subscription,
        reopened.generation.0,
        1,
        Instant::now() + Duration::from_secs(20),
    );
    assert!(matches!(
        reopened_seek.outcome,
        crate::replay_analysis::ReplayAnalysisOutcome::Applied { .. }
    ));
    supervisor.stop();
    let reopened_stopped = wait_for_event(
        &supervisor,
        &subscription,
        Instant::now() + Duration::from_secs(10),
        |snapshot| matches!(snapshot.phase, Phase::Completed | Phase::Error),
        "reopened replay did not cleanly stop",
    );
    assert_eq!(
        reopened_stopped.phase,
        Phase::Completed,
        "{}; worker diagnostics: {}",
        reopened_stopped.message,
        reopened_stopped.stderr
    );
    assert!(reopened_stopped.replay_analysis_ready.is_none());
    assert_eq!(file_sha256(&input), before_hash);
    fs::remove_dir_all(directory).expect("process supervisor test operation");
}

#[test]
fn replay_analysis_relocates_after_rename_and_accepts_playback() {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("process supervisor test operation")
        .as_nanos();
    let directory = std::env::temp_dir().join(format!(
        "prophesee rename replay ü {} {unique}",
        std::process::id()
    ));
    fs::create_dir(&directory).expect("process supervisor test operation");
    let directory = directory
        .canonicalize()
        .expect("process supervisor test operation");
    let input = directory.join("rename source.mcap");
    let renamed = directory.join("rename target.mcap");
    let _ = replay_recording(&input);
    let supervisor = Supervisor::new();
    let subscription = supervisor.subscribe();
    supervisor
        .start_source(
            replay_analysis_launch(&input),
            Some(capture_protocol::Source::Replay),
        )
        .expect("process supervisor test operation");
    let ready_snapshot = wait_for_event(
        &supervisor,
        &subscription,
        Instant::now() + Duration::from_secs(20),
        |snapshot| snapshot.phase == Phase::Running && snapshot.replay_analysis_ready.is_some(),
        "replay worker did not provide validated analysis readiness",
    );
    let ready = ready_snapshot
        .replay_analysis_ready
        .expect("validated replay readiness was observed");
    fs::rename(&input, &renamed).expect("process supervisor test operation");
    supervisor
        .submit_replay_analysis_request(ReplayAnalysisRequest {
            generation: ready.generation,
            request_id: crate::replay_analysis::ReplayRequestId(1),
            input_path: renamed.clone(),
            operation: ReplayOperation::RelocateSource {
                path: renamed.clone(),
            },
        })
        .expect("process supervisor test operation");
    let relocated = wait_for_replay_result(
        &supervisor,
        &subscription,
        ready.generation.0,
        1,
        Instant::now() + Duration::from_secs(20),
    );
    let crate::replay_analysis::ReplayAnalysisOutcome::Applied {
        snapshot: relocated_snapshot,
        ..
    } = relocated.outcome
    else {
        panic!("source relocation was not acknowledged: {relocated:?}");
    };
    let renamed = renamed
        .canonicalize()
        .expect("process supervisor test operation");
    assert_eq!(relocated_snapshot.timeline.source_path, renamed);
    let updated_snapshot = wait_for_event(
        &supervisor,
        &subscription,
        Instant::now() + Duration::from_secs(5),
        |snapshot| {
            snapshot
                .replay_analysis_ready
                .as_ref()
                .is_some_and(|ready| ready.snapshot.timeline.source_path == renamed)
        },
        "supervisor did not refresh the relocated replay source path",
    );
    let updated = updated_snapshot
        .replay_analysis_ready
        .expect("relocation must refresh the supervisor readiness snapshot");
    assert_eq!(updated.snapshot.timeline.source_path, renamed);

    supervisor
        .submit_replay_analysis_request(ReplayAnalysisRequest {
            generation: ready.generation,
            request_id: crate::replay_analysis::ReplayRequestId(2),
            input_path: renamed.clone(),
            operation: ReplayOperation::SetPlayback { playing: true },
        })
        .expect("process supervisor test operation");
    let played = wait_for_replay_result(
        &supervisor,
        &subscription,
        ready.generation.0,
        2,
        Instant::now() + Duration::from_secs(20),
    );
    let crate::replay_analysis::ReplayAnalysisOutcome::Applied {
        snapshot: played_snapshot,
        ..
    } = played.outcome
    else {
        panic!("playback after rename was not acknowledged: {played:?}");
    };
    assert!(played_snapshot.timeline.playing);
    supervisor.stop();
    let stopped = wait_for_event(
        &supervisor,
        &subscription,
        Instant::now() + Duration::from_secs(10),
        |snapshot| matches!(snapshot.phase, Phase::Completed | Phase::Error),
        "renamed replay did not cleanly stop",
    );
    assert_eq!(stopped.phase, Phase::Completed, "{}", stopped.message);
    fs::remove_dir_all(directory).expect("process supervisor test operation");
}

#[test]
fn replay_child_exit_rejects_pending_analysis_request() {
    let input = PathBuf::from("/recordings/worker-exit-source.mcap");
    let ready_bytes = replay_analysis_ready_message(
        3,
        input.to_str().expect("process supervisor test operation"),
    );
    let supervisor = Supervisor::new();
    let subscription = supervisor.subscribe();
    supervisor
        .start_source(
            fixture_launch(&ready_bytes, b"", 0, true, false, false, false),
            Some(capture_protocol::Source::Replay),
        )
        .expect("process supervisor test operation");
    let ready_snapshot = wait_for_event(
        &supervisor,
        &subscription,
        Instant::now() + Duration::from_secs(8),
        |snapshot| snapshot.phase == Phase::Running && snapshot.replay_analysis_ready.is_some(),
        "supervisor fixture did not publish replay analysis readiness",
    );
    let ready = ready_snapshot
        .replay_analysis_ready
        .expect("validated replay readiness was observed");
    assert_eq!(ready.generation.0, 3);
    supervisor
        .submit_replay_analysis_request(ReplayAnalysisRequest {
            generation: ready.generation,
            request_id: crate::replay_analysis::ReplayRequestId(1),
            input_path: input.clone(),
            operation: ReplayOperation::SetPlayback { playing: false },
        })
        .expect("process supervisor test operation");
    let (result, drained_events) = wait_for_replay_result_events(
        &supervisor,
        &subscription,
        ready.generation.0,
        1,
        Instant::now() + Duration::from_secs(8),
    );
    assert_eq!(result.generation, ready.generation);
    assert_eq!(
        result.request_id,
        crate::replay_analysis::ReplayRequestId(1)
    );
    let reason = match result.outcome {
        crate::replay_analysis::ReplayAnalysisOutcome::Rejected(reason) => Some(reason),
        _ => None,
    }
    .expect("replay worker exit must reject the pending request");
    assert!(!reason.is_empty());
    let same_batch_results = drained_events
        .iter()
        .filter(|event| {
            matches!(
                event,
                ReplayAnalysisEvent::Result(candidate)
                    if candidate.generation == ready.generation
                        && candidate.request_id == crate::replay_analysis::ReplayRequestId(1)
            )
        })
        .count();
    assert_eq!(
        same_batch_results, 1,
        "replay rejection must appear exactly once in its drained batch: {drained_events:?}"
    );
    let terminal = wait_for_event(
        &supervisor,
        &subscription,
        Instant::now() + Duration::from_secs(8),
        |snapshot| matches!(snapshot.phase, Phase::Completed | Phase::Error),
        "replay worker exit did not reach a terminal phase",
    );
    assert!(terminal.replay_analysis_ready.is_none());
    let duplicate_results = supervisor
        .take_replay_analysis_events()
        .into_iter()
        .filter(|event| {
            matches!(
                event,
                ReplayAnalysisEvent::Result(result)
                    if result.generation == ready.generation
                        && result.request_id == crate::replay_analysis::ReplayRequestId(1)
            )
        })
        .count();
    assert_eq!(duplicate_results, 0);
}

#[test]
fn replay_analysis_loops_full_recording_and_selected_range_without_stalling() {
    use native_recording::NativeRecorder;
    use native_stream_types::{NativeBatch, NativeDeviceInfo, NativeEvent};

    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("process supervisor test operation")
        .as_nanos();
    let directory = std::env::temp_dir().join(format!(
        "prophesee loop replay {} {unique}",
        std::process::id()
    ));
    fs::create_dir(&directory).expect("process supervisor test operation");
    let directory = directory
        .canonicalize()
        .expect("process supervisor test operation");
    let input = directory.join("loop source.mcap");
    let info = NativeDeviceInfo {
        name: "Synthetic loop fixture".into(),
        serial: "loop-serial".into(),
        width: 32,
        height: 24,
    };
    let mut recorder =
        NativeRecorder::start(&input, &info, None).expect("start loop replay fixture");
    let base_us = 1_000_000_u64;
    for step in 0..40_u64 {
        let t0 = base_us + step * 10_000;
        let events = (0..5_u64)
            .map(|offset| NativeEvent {
                t_us: t0 + offset * 2_000,
                x: ((step + offset) % 32) as u16,
                y: (step % 24) as u16,
                on: (step + offset) % 2 == 0,
            })
            .collect::<Vec<_>>();
        recorder
            .submit(Arc::new(NativeBatch {
                sensor_clock_us: t0 + 8_000,
                events,
                triggers: Vec::new(),
                received_at: Instant::now(),
                health: None,
            }))
            .expect("write loop batch");
    }
    recorder.finish().expect("finish loop replay fixture");

    let supervisor = Supervisor::new();
    let subscription = supervisor.subscribe();
    let mut launch = replay_analysis_launch(&input);
    launch.args.extend(["--preview-fps".into(), "60".into()]);
    supervisor
        .start_source(launch, Some(capture_protocol::Source::Replay))
        .expect("process supervisor test operation");
    let ready_snapshot = wait_for_event(
        &supervisor,
        &subscription,
        Instant::now() + Duration::from_secs(20),
        |snapshot| snapshot.phase == Phase::Running && snapshot.replay_analysis_ready.is_some(),
        "loop replay worker did not become ready",
    );
    let ready = ready_snapshot
        .replay_analysis_ready
        .expect("validated loop replay readiness");
    let canonical = input
        .canonicalize()
        .expect("process supervisor test operation");
    assert!(!ready.snapshot.timeline.playback_loop);

    let _ = wait_for_event(
        &supervisor,
        &subscription,
        Instant::now() + Duration::from_secs(10),
        |snapshot| {
            snapshot
                .frame
                .as_ref()
                .is_some_and(|frame| frame.sensor_clock_us >= base_us + 398_000)
        },
        "initial non-looping replay did not reach the end of the recording",
    );

    supervisor
        .submit_replay_analysis_request(ReplayAnalysisRequest {
            generation: ready.generation,
            request_id: crate::replay_analysis::ReplayRequestId(1),
            input_path: canonical.clone(),
            operation: ReplayOperation::SetPlaybackLoop { enabled: true },
        })
        .expect("process supervisor test operation");
    let looped = wait_for_replay_result(
        &supervisor,
        &subscription,
        ready.generation.0,
        1,
        Instant::now() + Duration::from_secs(10),
    );
    let crate::replay_analysis::ReplayAnalysisOutcome::Applied {
        snapshot: looped_snapshot,
        ..
    } = looped.outcome
    else {
        panic!("enabling playback loop was not acknowledged: {looped:?}");
    };
    assert!(looped_snapshot.timeline.playback_loop);
    assert_eq!(looped_snapshot.timeline.cursor_us, base_us);

    let mut full_wraps = 0_usize;
    let mut full_last_seq = supervisor
        .snapshot()
        .frame
        .as_ref()
        .map_or(0, |frame| frame.sequence);
    let mut full_last_clock = 0_u64;
    let full_deadline = Instant::now() + Duration::from_secs(10);
    while full_wraps < 1 {
        let current = supervisor.snapshot();
        if let Some(frame) = current.frame.as_ref()
            && frame.sequence > full_last_seq
        {
            full_last_seq = frame.sequence;
            if full_last_clock >= base_us + 250_000 && frame.sensor_clock_us <= base_us + 150_000 {
                full_wraps += 1;
            }
            full_last_clock = frame.sensor_clock_us;
        }
        if full_wraps >= 1 {
            break;
        }
        let remaining = full_deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "expected full-recording loop to wrap across EOF without stalling (last_clock={full_last_clock})"
        );
        let _ = subscription.wait_timeout(remaining);
    }

    let range_start = base_us + 100_000;
    let range_end_exclusive = base_us + 200_000;
    supervisor
        .submit_replay_analysis_request(ReplayAnalysisRequest {
            generation: ready.generation,
            request_id: crate::replay_analysis::ReplayRequestId(2),
            input_path: canonical.clone(),
            operation: ReplayOperation::SelectRange {
                range: crate::replay_analysis::SensorTimeRange::new(
                    range_start,
                    u128::from(range_end_exclusive),
                )
                .expect("process supervisor test operation"),
            },
        })
        .expect("process supervisor test operation");
    let ranged = wait_for_replay_result(
        &supervisor,
        &subscription,
        ready.generation.0,
        2,
        Instant::now() + Duration::from_secs(10),
    );
    let crate::replay_analysis::ReplayAnalysisOutcome::Applied {
        snapshot: ranged_snapshot,
        ..
    } = ranged.outcome
    else {
        panic!("range selection was not acknowledged: {ranged:?}");
    };
    assert!(ranged_snapshot.timeline.playback_loop);
    assert_eq!(ranged_snapshot.timeline.cursor_us, range_start);

    let mut wraps = 0_usize;
    let mut last_sequence = supervisor
        .snapshot()
        .frame
        .as_ref()
        .map_or(0, |frame| frame.sequence);
    let mut last_clock = 0_u64;
    let deadline = Instant::now() + Duration::from_secs(10);
    while wraps < 2 {
        let current = supervisor.snapshot();
        if let Some(frame) = current.frame.as_ref()
            && frame.sequence > last_sequence
        {
            last_sequence = frame.sequence;
            if frame.sensor_clock_us >= range_start && frame.sensor_clock_us < range_end_exclusive {
                if last_clock > 0 && frame.sensor_clock_us + 20_000 < last_clock {
                    wraps += 1;
                }
                last_clock = frame.sensor_clock_us;
            }
        }
        if wraps >= 2 {
            break;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "expected at least 2 loop wraps inside [{range_start}, {range_end_exclusive}), observed {wraps} (last_clock={last_clock})"
        );
        let _ = subscription.wait_timeout(remaining);
    }

    supervisor
        .submit_replay_analysis_request(ReplayAnalysisRequest {
            generation: ready.generation,
            request_id: crate::replay_analysis::ReplayRequestId(3),
            input_path: canonical.clone(),
            operation: ReplayOperation::SetPlaybackLoop { enabled: false },
        })
        .expect("process supervisor test operation");
    let unlooped = wait_for_replay_result(
        &supervisor,
        &subscription,
        ready.generation.0,
        3,
        Instant::now() + Duration::from_secs(10),
    );
    let crate::replay_analysis::ReplayAnalysisOutcome::Applied {
        snapshot: unlooped_snapshot,
        ..
    } = unlooped.outcome
    else {
        panic!("disabling playback loop was not acknowledged: {unlooped:?}");
    };
    assert!(!unlooped_snapshot.timeline.playback_loop);

    let _ = wait_for_event(
        &supervisor,
        &subscription,
        Instant::now() + Duration::from_secs(10),
        |snapshot| {
            snapshot
                .frame
                .as_ref()
                .is_some_and(|frame| frame.sensor_clock_us >= base_us + 350_000)
        },
        "disabling loop did not allow playback to continue past the old out point",
    );

    supervisor.stop();
    let stopped = wait_for_event(
        &supervisor,
        &subscription,
        Instant::now() + Duration::from_secs(10),
        |snapshot| matches!(snapshot.phase, Phase::Completed | Phase::Error),
        "loop replay did not cleanly stop",
    );
    assert_eq!(stopped.phase, Phase::Completed, "{}", stopped.message);
    fs::remove_dir_all(directory).expect("process supervisor test operation");
}

#[test]
fn malformed_analysis_replay_fails_without_ready_and_drains_pipes() {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("process supervisor test operation")
        .as_nanos();
    let directory = std::env::temp_dir().join(format!(
        "prophesee malformed replay ü {} {unique}",
        std::process::id()
    ));
    fs::create_dir(&directory).expect("process supervisor test operation");
    let input = directory.join("malformed replay.mcap");
    fs::write(&input, b"not an MCAP recording").expect("process supervisor test operation");
    let supervisor = Supervisor::new();
    let subscription = supervisor.subscribe();
    supervisor
        .start_source(
            replay_analysis_launch(&input),
            Some(capture_protocol::Source::Replay),
        )
        .expect("process supervisor test operation");
    let failed = wait_for_event(
        &supervisor,
        &subscription,
        Instant::now() + Duration::from_secs(20),
        |snapshot| matches!(snapshot.phase, Phase::Completed | Phase::Error),
        "malformed MCAP replay did not report a terminal worker result",
    );
    assert_eq!(failed.phase, Phase::Error, "{}", failed.message);
    assert!(failed.replay_analysis_ready.is_none());
    let diagnostic = failed
        .session_errors
        .iter()
        .find(|diagnostic| {
            diagnostic.category == crate::session_diagnostics::DiagnosticCategory::Acquisition
        })
        .expect("malformed replay must retain its structured acquisition error");
    assert!(!diagnostic.detail.is_empty());
    assert!(!failed.stderr.contains("acquisition:"));
    assert_eq!(failed.output_bytes, 0);
    assert_eq!(
        fs::read(&input).expect("process supervisor test operation"),
        b"not an MCAP recording"
    );
    fs::remove_dir_all(directory).expect("process supervisor test operation");
}

#[test]
fn spawn_failure_surfaces() {
    let s = Supervisor::new();
    s.start(Launch {
        program: PathBuf::from("/no/such/program"),
        args: vec![],
        output: PathBuf::new(),
        telemetry: false,
    })
    .expect("process supervisor test operation");
    let result = wait(&s, Phase::Error);
    assert!(result.message.contains("Could not start"));
}
#[test]
fn worker_error_and_stderr_are_surfaced() {
    let encoded = error_message("recording", "fixture injected writer failure");
    let launch = child_for_bytes(&encoded, "fixture child stderr\n", 7);
    let s = Supervisor::new();
    s.start(launch).expect("process supervisor test operation");
    let result = wait(&s, Phase::Error);
    assert!(result.message.contains("exit status: 7"));
    assert_eq!(result.session_errors.len(), 1);
    let diagnostic = &result.session_errors[0];
    assert_eq!(
        diagnostic.category,
        crate::session_diagnostics::DiagnosticCategory::Recording
    );
    assert_eq!(diagnostic.detail, "fixture injected writer failure");
    assert_eq!(
        diagnostic.severity(),
        crate::session_diagnostics::DiagnosticSeverity::DataIntegrity
    );
    assert!(!result.stderr.contains("fixture injected writer failure"));
    assert!(result.stderr.contains("fixture child stderr"));
}

#[test]
fn multibyte_and_invalid_stderr_are_drained_through_the_final_diagnostic() {
    let supervisor = Supervisor::new();
    let mut stderr = "🧪".repeat(400).into_bytes();
    stderr.extend_from_slice(b"\xff\nfinal-diagnostic-sentinel\n");
    supervisor
        .start(fixture_launch(&[], &stderr, 1, false, false, false, false))
        .expect("process supervisor test operation");
    let snapshot = wait(&supervisor, Phase::Error);
    assert!(
        snapshot.stderr.contains("final-diagnostic-sentinel"),
        "{}",
        snapshot.stderr
    );
    assert!(snapshot.stderr.len() <= STDERR_LIMIT);
}

#[test]
fn stalled_control_reader_cannot_defeat_stop_deadline_or_reaping() {
    let supervisor = Supervisor::new();
    let subscription = supervisor.subscribe();
    supervisor
        .start(fixture_launch(&[], b"", 0, false, true, true, true))
        .expect("process supervisor test operation");
    let started = Instant::now();
    let deadline = started + Duration::from_secs(8);
    let ready = wait_for_event(
        &supervisor,
        &subscription,
        deadline,
        |snapshot| snapshot.stderr.contains("fixture pid="),
        "stalled control fixture did not start",
    );
    let pid: i32 = ready
        .stderr
        .lines()
        .find_map(|line| line.strip_prefix("fixture pid="))
        .expect("process supervisor test operation")
        .parse()
        .expect("process supervisor test operation");
    supervisor
        .control
        .lock()
        .expect("process supervisor test operation")
        .as_ref()
        .expect("process supervisor test operation")
        .try_send(Control::Configuration(
            vec![0; capture_protocol::MAX_ENVELOPE_BYTES],
            1,
            2,
        ))
        .expect("process supervisor test operation");
    supervisor.signal_worker(WakeReason::Control);
    supervisor.stop();
    let terminal = wait_for_event(
        &supervisor,
        &subscription,
        deadline,
        |snapshot| {
            !matches!(
                snapshot.phase,
                Phase::Starting | Phase::Running | Phase::Stopping
            )
        },
        "stalled control fixture survived the stop deadline",
    );
    assert!(started.elapsed() < Duration::from_secs(8));
    assert_eq!(terminal.phase, Phase::Error);
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
}
#[test]
fn duplicate_start_is_rejected() {
    let output =
        std::env::temp_dir().join(format!("prophesee-duplicate-{}.mcap", std::process::id()));
    let s = Supervisor::new();
    s.start(launch(
        &[
            worker()
                .to_str()
                .expect("process supervisor test operation"),
            "synthetic",
        ],
        output.clone(),
    ))
    .expect("process supervisor test operation");
    wait_frame(&s);
    assert!(s.start(launch(&[], PathBuf::new())).is_err());
    s.stop();
    let _ = wait(&s, Phase::Completed);
}
#[test]
fn preview_is_bounded_under_overflow() {
    let mut encoded = Vec::new();
    for sequence in 1..=1024 {
        encoded.extend(frame_message(sequence, &[1, 2]));
    }
    encoded.extend(finished_message(0));
    let s = Supervisor::new();
    s.start(child_for_bytes(&encoded, "", 0))
        .expect("process supervisor test operation");
    let done = wait(&s, Phase::Completed);
    let frame = done
        .frame
        .expect("latest frame must survive bounded preview overflow");
    assert_eq!(frame.sequence, 1024);
    assert_eq!((frame.positive_count, frame.negative_count), (1, 1));
    assert_eq!(
        frame.rgba_pixels(),
        vec![255, 205, 0, 255, 0, 184, 255, 255]
    );
    assert_eq!(done.output_bytes, 0);
}
#[test]
fn completion_on_unexpected_exit_preserves_status_and_stderr() {
    let s = Supervisor::new();
    s.start(fixture_launch(
        &[],
        b"fixture stream disconnected\n",
        7,
        false,
        false,
        false,
        false,
    ))
    .expect("process supervisor test operation");
    let result = wait(&s, Phase::Error);
    assert!(result.message.contains("exit status: 7"));
    assert!(result.stderr.contains("fixture stream disconnected"));
}

#[test]
fn successful_exit_without_session_finished_is_error_and_fails_unconfirmed_recording() {
    let bytes = diagnostics_message(
        capture_protocol::wire::RecordingPhase::Recording,
        "/scratch/abandoned.mcap",
    );
    let supervisor = Supervisor::new();
    supervisor
        .start(child_for_bytes(&bytes, "", 0))
        .expect("process supervisor test operation");
    let snapshot = wait(&supervisor, Phase::Error);
    assert!(
        snapshot.message.contains("completion acknowledgement"),
        "{}",
        snapshot.message
    );
    let recording = snapshot
        .diagnostics
        .as_ref()
        .expect("recording diagnostics")
        .recording
        .clone();
    assert_eq!(
        recording.phase,
        Some(capture_protocol::wire::RecordingPhase::Failed)
    );
    assert_eq!(
        recording.outcome,
        capture_protocol::wire::RecordingOutcome::AbortedIncomplete
    );
    assert!(!recording.finalized);
    assert!(
        recording
            .error
            .as_deref()
            .is_some_and(|error| error.contains("incomplete or unconfirmed")),
        "{recording:?}"
    );
}

#[test]
fn stop_timeout_with_active_recording_fails_unconfirmed_recording() {
    let bytes = diagnostics_message(
        capture_protocol::wire::RecordingPhase::Recording,
        "/scratch/stop-timeout.mcap",
    );
    let supervisor = Supervisor::new();
    let subscription = supervisor.subscribe();
    supervisor
        .start_source(
            fixture_launch(&bytes, b"", 0, false, true, true, false),
            Some(capture_protocol::Source::Synthetic),
        )
        .expect("process supervisor test operation");
    wait_for_event(
        &supervisor,
        &subscription,
        Instant::now() + Duration::from_secs(5),
        |snapshot| {
            snapshot.diagnostics.as_ref().is_some_and(|diagnostics| {
                diagnostics.recording.phase
                    == Some(capture_protocol::wire::RecordingPhase::Recording)
            })
        },
        "fixture did not publish its active recording diagnostics",
    );
    supervisor.stop();
    let snapshot = wait_for_event(
        &supervisor,
        &subscription,
        Instant::now() + Duration::from_secs(10),
        |snapshot| snapshot.phase == Phase::Error,
        "forced stop did not reach a terminal error",
    );
    assert!(
        snapshot.message.contains("Stop timed out"),
        "{}",
        snapshot.message
    );
    let recording = snapshot
        .diagnostics
        .as_ref()
        .expect("recording diagnostics")
        .recording
        .clone();
    assert_eq!(
        recording.phase,
        Some(capture_protocol::wire::RecordingPhase::Failed)
    );
    assert_eq!(
        recording.outcome,
        capture_protocol::wire::RecordingOutcome::AbortedIncomplete
    );
    assert!(!recording.finalized);
    assert!(
        recording
            .error
            .as_deref()
            .is_some_and(|error| error.contains("incomplete or unconfirmed")),
        "{recording:?}"
    );
}
#[test]
fn recording_start_and_stop_are_independent_of_preview_and_session() {
    let dir = std::env::temp_dir().join(format!(
        "prophesee-independent-record-{}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("process supervisor test operation");
    let out = dir.join("independent.mcap");
    let s = Supervisor::new();
    let subscription = s.subscribe();
    s.start_source(
        launch(
            &[
                worker()
                    .to_str()
                    .expect("process supervisor test operation"),
                "synthetic",
            ],
            PathBuf::new(),
        ),
        Some(capture_protocol::Source::Synthetic),
    )
    .expect("process supervisor test operation");
    wait_frame(&s);
    s.command(
        UiCommand::StartRecording,
        out.to_string_lossy().into_owned(),
        50,
    )
    .expect("process supervisor test operation");
    wait_for_event(
        &s,
        &subscription,
        Instant::now() + Duration::from_secs(8),
        |snapshot| {
            snapshot.diagnostics.as_ref().is_some_and(|diagnostics| {
                diagnostics.recording.phase
                    == Some(capture_protocol::wire::RecordingPhase::Recording)
            })
        },
        "recording did not acknowledge start",
    );
    wait_until_synthetic_recorded(&s, &subscription);
    s.command(UiCommand::StopRecording, String::new(), 50)
        .expect("process supervisor test operation");
    let finalized = wait_for_event(
        &s,
        &subscription,
        Instant::now() + Duration::from_secs(5),
        |snapshot| {
            snapshot
                .diagnostics
                .as_ref()
                .is_some_and(|diagnostics| diagnostics.recording.finalized)
        },
        "recording did not finalize",
    );
    assert_eq!(finalized.phase, Phase::Running);
    assert!(finalized.frame.is_some());
    let recording = finalized
        .diagnostics
        .expect("process supervisor test operation")
        .recording;
    assert!(
        recording
            .events_written
            .expect("process supervisor test operation")
            > 0
    );
    assert_eq!(
        decoded_event_count(&out),
        recording
            .events_written
            .expect("process supervisor test operation")
    );
    assert_eq!(
        fs::metadata(&out)
            .expect("process supervisor test operation")
            .len(),
        recording
            .bytes_written
            .expect("process supervisor test operation")
    );
    assert!(recording.finalized);
    s.stop();
    assert_eq!(wait(&s, Phase::Completed).phase, Phase::Completed);
    fs::remove_dir_all(dir).expect("process supervisor test operation");
}

#[test]
fn recording_failure_keeps_preview_running_until_source_exit() {
    let dir = std::env::temp_dir().join(format!("prophesee-record-failure-{}", std::process::id()));
    match fs::remove_dir_all(&dir) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            eprintln!("could not remove stale process supervisor test directory: {error}")
        }
    }
    let recording_directory = dir.join("active");
    let relocated_directory = dir.join("relocated");
    let output = recording_directory.join("failed.mcap");
    fs::create_dir_all(&recording_directory).expect("process supervisor test operation");
    let supervisor = Supervisor::new();
    let subscription = supervisor.subscribe();
    supervisor
        .start_source(
            launch(
                &[
                    worker()
                        .to_str()
                        .expect("process supervisor test operation"),
                    "synthetic",
                ],
                PathBuf::new(),
            ),
            Some(capture_protocol::Source::Synthetic),
        )
        .expect("process supervisor test operation");
    wait_for_synthetic_ready(&supervisor, &subscription);
    wait_for_event(
        &supervisor,
        &subscription,
        Instant::now() + Duration::from_secs(5),
        |snapshot| snapshot.phase == Phase::Running && snapshot.frame.is_some(),
        "synthetic source did not publish its initial frame",
    );
    supervisor
        .command(
            UiCommand::StartRecording,
            output.to_string_lossy().into_owned(),
            50,
        )
        .expect("process supervisor test operation");
    wait_for_event(
        &supervisor,
        &subscription,
        Instant::now() + Duration::from_secs(5),
        |snapshot| {
            snapshot.diagnostics.as_ref().is_some_and(|diagnostics| {
                diagnostics.recording.phase
                    == Some(capture_protocol::wire::RecordingPhase::Recording)
            })
        },
        "worker did not acknowledge recording start",
    );
    let recording_started = wait_until_synthetic_recorded(&supervisor, &subscription);
    assert!(recording_started.events_written.unwrap_or(0) > 0);
    fs::rename(&recording_directory, &relocated_directory)
        .expect("process supervisor test operation");
    std::os::unix::fs::symlink(dir.join("missing"), &recording_directory)
        .expect("process supervisor test operation");
    let relocated_output = relocated_directory.join("failed.mcap");
    assert!(relocated_output.is_file());
    supervisor
        .command(UiCommand::StopRecording, String::new(), 50)
        .expect("process supervisor test operation");
    let failed_snapshot = wait_for_event(
        &supervisor,
        &subscription,
        Instant::now() + Duration::from_secs(5),
        |snapshot| {
            snapshot.diagnostics.as_ref().is_some_and(|diagnostics| {
                let recording = &diagnostics.recording;
                recording.phase == Some(capture_protocol::wire::RecordingPhase::Failed)
                    && !recording.finalized
                    && recording.events_written.unwrap_or(0) > 0
                    && recording
                        .error
                        .as_deref()
                        .is_some_and(|error| error.contains("No such file or directory"))
            })
        },
        "worker did not report the real directory-finalization failure",
    );
    let failed = failed_snapshot
        .diagnostics
        .as_ref()
        .expect("process supervisor test operation")
        .recording
        .clone();
    let failure_frame_sequence = failed_snapshot
        .frame
        .as_ref()
        .map(|frame| frame.sequence)
        .unwrap_or(0);
    supervisor
        .command(UiCommand::ResumePreview, String::new(), 50)
        .expect("process supervisor test operation");
    let preview_progress = wait_for_event(
        &supervisor,
        &subscription,
        Instant::now() + Duration::from_secs(5),
        |snapshot| {
            snapshot
                .frame
                .as_ref()
                .is_some_and(|frame| frame.sequence > failure_frame_sequence)
        },
        "preview did not advance on a post-failure source batch",
    );
    supervisor.stop();
    let terminal = wait_for_event(
        &supervisor,
        &subscription,
        Instant::now() + Duration::from_secs(7),
        |snapshot| matches!(snapshot.phase, Phase::Completed | Phase::Error),
        "worker did not exit after source shutdown",
    );
    assert_eq!(terminal.phase, Phase::Error);
    let diagnostic = terminal
        .session_errors
        .iter()
        .find(|diagnostic| {
            diagnostic.category == crate::session_diagnostics::DiagnosticCategory::Recording
        })
        .expect("recording failure must survive preview updates and shutdown");
    assert_eq!(
        diagnostic.severity(),
        crate::session_diagnostics::DiagnosticSeverity::DataIntegrity
    );
    assert!(
        diagnostic.detail.contains("No such file or directory"),
        "{}",
        diagnostic.detail
    );
    assert!(preview_progress.frame.is_some());
    assert!(
        decoded_event_count(&relocated_output)
            >= failed
                .events_written
                .expect("process supervisor test operation"),
        "failed recording contains fewer decoded events than its published count"
    );
    assert!(
        fs::metadata(&relocated_output)
            .expect("process supervisor test operation")
            .len()
            >= failed
                .bytes_written
                .expect("process supervisor test operation"),
        "failed recording is smaller than its last published byte count"
    );
    assert!(failed.triggers_written.is_some());
    fs::remove_dir_all(dir).expect("process supervisor test operation");
}

#[test]
fn synthetic_rate_is_published() {
    let s = Supervisor::new();
    let subscription = s.subscribe();
    s.start(launch(&["synthetic"], PathBuf::new()))
        .expect("process supervisor test operation");
    wait_for_synthetic_ready(&s, &subscription);
    let current = wait_for_event(
        &s,
        &subscription,
        Instant::now() + Duration::from_secs(5),
        |snapshot| snapshot.total_events > 0 && snapshot.event_rate.is_some_and(|rate| rate > 0.0),
        "no positive rate was published after genuine synthetic events",
    );
    assert!(current.total_events > 0);
    assert!(current.event_rate.is_some_and(|rate| rate > 0.0));
    s.stop();
    wait_for_event(
        &s,
        &subscription,
        Instant::now() + Duration::from_secs(7),
        |snapshot| matches!(snapshot.phase, Phase::Completed | Phase::Error),
        "synthetic rate worker did not terminate",
    );
}
#[test]
fn forced_timeout_kills_and_reaps() {
    let dir = std::env::temp_dir().join(format!("prophesee-timeout-{}", std::process::id()));
    fs::create_dir_all(&dir).expect("create forced timeout process supervisor test directory");
    let out = dir.join("timeout.mcap");
    let encoded = frame_message(1, &[1, 2]);
    let s = Supervisor::new();
    let subscription = s.subscribe();
    let mut launch = fixture_launch(&encoded, b"", 0, true, true, false, true);
    launch.output = out;
    s.start(launch).expect("process supervisor test operation");
    let ready = wait_for_event(
        &s,
        &subscription,
        Instant::now() + Duration::from_secs(5),
        |snapshot| snapshot.frame.is_some() && snapshot.stderr.contains("fixture pid="),
        "live pipe fixture did not acknowledge readiness",
    );
    let pid = ready
        .stderr
        .lines()
        .find_map(|line| line.strip_prefix("fixture pid="))
        .expect("fixture PID was drained from stderr")
        .to_owned();
    let alive = Command::new("/bin/kill")
        .args(["-0", &pid])
        .stderr(Stdio::null())
        .status()
        .expect("process supervisor test operation");
    assert!(alive.success(), "pipe fixture {pid} exited before Stop");
    s.stop();
    let terminal = wait_for_event(
        &s,
        &subscription,
        Instant::now() + Duration::from_secs(7),
        |snapshot| matches!(snapshot.phase, Phase::Completed | Phase::Error),
        "supervisor did not finish the forced-stop path",
    );
    assert_eq!(terminal.phase, Phase::Error);
    assert!(
        terminal.message.contains("child processes were killed"),
        "{}",
        terminal.message
    );
    let alive = Command::new("/bin/kill")
        .args(["-0", &pid])
        .stderr(Stdio::null())
        .status()
        .expect("process supervisor test operation");
    assert!(
        !alive.success(),
        "timed-out fixture PID {pid} is still alive"
    );
}

#[test]
fn malformed_and_truncated_binary_messages_are_protocol_errors() {
    let valid = frame_message(1, &[1, 2]);
    let mut malformed = valid.clone();
    malformed[8..12].copy_from_slice(b"NOPE");
    let mut truncated = valid;
    truncated.pop();
    for (name, encoded) in [
        ("bad-identifier", malformed),
        ("short-payload", truncated),
        ("oversized-frame", vec![0xff; 4]),
        ("truncated-prefix", vec![0x0a, 0x00, 0x00]),
    ] {
        let s = Supervisor::new();
        s.start(child_for_bytes(&encoded, "", 0))
            .expect("process supervisor test operation");
        let result = wait(&s, Phase::Error);
        assert!(
            result.message.contains("stdout protocol error"),
            "{name}: {}",
            result.message
        );
        assert!(
            result.session_errors.iter().any(|diagnostic| {
                diagnostic.category == crate::session_diagnostics::DiagnosticCategory::Protocol
            }),
            "{name}: {:?}",
            result.session_errors
        );
    }
}

#[test]
fn lifecycle_failure_categories_are_distinct_through_supervisor_and_diagnostics() {
    use crate::session_diagnostics::DiagnosticCategory;
    use capture_protocol::wire::{
        DerivedMcapPhase, RawEvidencePhase, RecordingOutcome, RecordingPhase,
    };
    use std::collections::HashSet;

    let cases = [
        (
            "overflow",
            DiagnosticCategory::RecordingOverflow,
            LifecycleDiagnosticsFixture {
                phase: RecordingPhase::Recording,
                outcome: RecordingOutcome::Unknown,
                finalized: false,
                raw_phase: RawEvidencePhase::Recording,
                raw_path: Some("fixture.evt3"),
                raw_error: None,
                raw_category: None,
                derived_phase: DerivedMcapPhase::LiveUnavailable,
                derived_error: Some("live MCAP overflow"),
                derived_category: Some("recording_overflow"),
                error: Some("derived event MCAP: live MCAP overflow"),
                error_category: Some("recording_overflow"),
            },
            true,
            Some(DiagnosticCategory::RecordingOverflow),
            None,
            Some(DiagnosticCategory::RecordingOverflow),
            Some(false),
        ),
        (
            "disk-full",
            DiagnosticCategory::RecordingFinish,
            LifecycleDiagnosticsFixture {
                phase: RecordingPhase::Failed,
                outcome: RecordingOutcome::FailedIncomplete,
                finalized: false,
                raw_phase: RawEvidencePhase::Idle,
                raw_path: None,
                raw_error: None,
                raw_category: None,
                derived_phase: DerivedMcapPhase::Live,
                derived_error: Some("disk full"),
                derived_category: Some("recording_finish"),
                error: Some("disk full"),
                error_category: Some("recording_finish"),
            },
            true,
            Some(DiagnosticCategory::RecordingFinish),
            None,
            Some(DiagnosticCategory::RecordingFinish),
            Some(true),
        ),
        (
            "cancellation",
            DiagnosticCategory::RecordingAbort,
            LifecycleDiagnosticsFixture {
                phase: RecordingPhase::Failed,
                outcome: RecordingOutcome::AbortedIncomplete,
                finalized: false,
                raw_phase: RawEvidencePhase::Failed,
                raw_path: Some("fixture.evt3"),
                raw_error: Some("operator cancelled capture"),
                raw_category: Some("recording_abort"),
                derived_phase: DerivedMcapPhase::LiveUnavailable,
                derived_error: Some("live MCAP incomplete"),
                derived_category: Some("recording_derived_output"),
                error: Some("operator cancelled capture; derived event MCAP: live MCAP incomplete"),
                error_category: Some("recording_abort"),
            },
            true,
            Some(DiagnosticCategory::RecordingAbort),
            Some(DiagnosticCategory::RecordingAbort),
            Some(DiagnosticCategory::RecordingDerivedOutput),
            Some(true),
        ),
        (
            "configuration",
            DiagnosticCategory::CameraConfiguration,
            LifecycleDiagnosticsFixture {
                phase: RecordingPhase::Idle,
                outcome: RecordingOutcome::Unknown,
                finalized: false,
                raw_phase: RawEvidencePhase::Idle,
                raw_path: None,
                raw_error: None,
                raw_category: None,
                derived_phase: DerivedMcapPhase::Idle,
                derived_error: None,
                derived_category: None,
                error: None,
                error_category: None,
            },
            true,
            None,
            None,
            None,
            None,
        ),
        (
            "raw-finalize",
            DiagnosticCategory::RecordingRawFinalize,
            LifecycleDiagnosticsFixture {
                phase: RecordingPhase::Failed,
                outcome: RecordingOutcome::FailedIncomplete,
                finalized: false,
                raw_phase: RawEvidencePhase::Failed,
                raw_path: Some("fixture.evt3"),
                raw_error: Some("raw finalize failed"),
                raw_category: Some("recording_raw_finalize"),
                derived_phase: DerivedMcapPhase::LiveUnavailable,
                derived_error: Some("live MCAP submit failed"),
                derived_category: Some("recording_submit"),
                error: Some("raw finalize failed; derived event MCAP: live MCAP submit failed"),
                error_category: Some("recording_raw_finalize"),
            },
            true,
            Some(DiagnosticCategory::RecordingRawFinalize),
            Some(DiagnosticCategory::RecordingRawFinalize),
            Some(DiagnosticCategory::RecordingSubmit),
            Some(true),
        ),
        (
            "derivation",
            DiagnosticCategory::RecordingDerivedOutput,
            LifecycleDiagnosticsFixture {
                phase: RecordingPhase::Completed,
                outcome: RecordingOutcome::Completed,
                finalized: true,
                raw_phase: RawEvidencePhase::Complete,
                raw_path: Some("fixture.evt3"),
                raw_error: None,
                raw_category: None,
                derived_phase: DerivedMcapPhase::Unavailable,
                derived_error: Some("raw derivation failed"),
                derived_category: Some("recording_derived_output"),
                error: Some(
                    "Raw EVT3 evidence is complete at fixture.evt3. Derived event MCAP unavailable: raw derivation failed",
                ),
                error_category: Some("recording_derived_output"),
            },
            false,
            Some(DiagnosticCategory::RecordingDerivedOutput),
            None,
            Some(DiagnosticCategory::RecordingDerivedOutput),
            Some(false),
        ),
    ];
    let mut seen = HashSet::new();
    for (
        name,
        expected,
        fixture,
        session_error,
        expected_recording_category,
        expected_raw_category,
        expected_derived_category,
        command_error,
    ) in cases
    {
        assert!(
            seen.insert(expected.clone()),
            "duplicate category for {name}"
        );
        let mut payload = lifecycle_diagnostics_message(&fixture);
        if session_error {
            payload.extend(error_message(expected.as_str(), &format!("{name} failure")));
        }
        payload.extend(finished_message(0));
        let supervisor = Supervisor::new();
        let subscription = supervisor.subscribe();
        supervisor
            .start(child_for_bytes(&payload, "", 0))
            .expect("process supervisor test operation");
        let snapshot = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(8),
            |snapshot| matches!(snapshot.phase, Phase::Completed | Phase::Error),
            "lifecycle fixture did not terminate",
        );
        let expected_phase = if session_error {
            Phase::Error
        } else {
            Phase::Completed
        };
        assert_eq!(
            snapshot.phase, expected_phase,
            "{name}: {}",
            snapshot.message
        );
        assert_eq!(
            snapshot.recording_error_category(),
            expected_recording_category,
            "{name}: recording error category"
        );
        assert_eq!(
            snapshot.raw_evidence_error_category(),
            expected_raw_category,
            "{name}: raw evidence error category"
        );
        assert_eq!(
            snapshot.derived_mcap_error_category(),
            expected_derived_category,
            "{name}: derived MCAP error category"
        );
        if session_error {
            assert!(
                snapshot
                    .session_errors
                    .iter()
                    .any(|diagnostic| diagnostic.category == expected),
                "{name}: session diagnostic category missing: {:?}",
                snapshot.session_errors
            );
        } else {
            assert!(
                snapshot.session_errors.is_empty(),
                "{name}: derived-only failure produced terminal session errors: {:?}",
                snapshot.session_errors
            );
        }
        if let Some(expected_error) = command_error {
            let mut commands = crate::command_state::CommandState::default();
            commands.begin_source(capture_protocol::Source::Synthetic);
            commands.reconcile(&snapshot);
            assert_eq!(
                commands.has_error(),
                expected_error,
                "{name}: command state severity {}",
                commands.message().unwrap_or("")
            );
        }
    }

    let valid = frame_message(1, &[1, 2]);
    let mut malformed = valid;
    malformed[8..12].copy_from_slice(b"NOPE");
    let supervisor = Supervisor::new();
    let subscription = supervisor.subscribe();
    supervisor
        .start(child_for_bytes(&malformed, "", 0))
        .expect("process supervisor test operation");
    let snapshot = wait_for_event(
        &supervisor,
        &subscription,
        Instant::now() + Duration::from_secs(8),
        |snapshot| snapshot.phase == Phase::Error,
        "protocol mismatch fixture did not terminate",
    );
    assert!(
        snapshot
            .session_errors
            .iter()
            .any(|diagnostic| diagnostic.category == DiagnosticCategory::Protocol),
        "protocol mismatch category missing: {:?}",
        snapshot.session_errors
    );
    assert_eq!(snapshot.recording_error_category(), None);
    assert!(seen.insert(DiagnosticCategory::Protocol));
    assert_eq!(seen.len(), 7);
}

#[test]
fn event_latch_coalesces_and_drains_shared_wake_reasons() {
    let latch = EventLatch::default();
    latch.signal(WakeReason::Control);
    latch.signal(WakeReason::StdoutState);
    latch.signal(WakeReason::Control);
    let reasons = latch.wait(None).expect("coalesced wake reasons");
    assert!(WakeReason::Control.present(reasons));
    assert!(WakeReason::StdoutState.present(reasons));
    assert!(!WakeReason::Stderr.present(reasons));
    assert_eq!(latch.wait(Some(Duration::ZERO)), None);
}
