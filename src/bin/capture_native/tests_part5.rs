#[test]
fn recording_destinations_require_mcap_and_reserve_sibling_evt3() {
    let scratch = ScratchDirectory::new();
    let mcap = scratch.path().join("trial.mcap");
    assert!(recording_destination_available(&mcap).is_ok());
    assert!(
        recording_destination_available(&scratch.path().join("trial.evt3")).is_err(),
        "raw evidence extension must not be a recording destination"
    );
    assert!(
        recording_destination_available(&scratch.path().join("trial.bin")).is_err(),
        "unplayable recording destinations must be rejected"
    );
    assert_eq!(
        raw_evidence_path(&mcap).unwrap(),
        scratch.path().join("trial.evt3")
    );
    let upper = scratch.path().join("TRIAL.MCAP");
    assert!(recording_destination_available(&upper).is_ok());
    assert_eq!(
        raw_evidence_path(&upper).unwrap(),
        scratch.path().join("TRIAL.evt3")
    );
}

fn piezo_batch_fixture() -> PiezoBatch {
    PiezoBatch {
        samples: vec![
            PiezoSample {
                device_us: 500,
                raw: 1_000,
                host_mono_ns: 1_000_000,
            },
            PiezoSample {
                device_us: 1_500,
                raw: 1_100,
                host_mono_ns: 2_000_000,
            },
        ],
    }
}

fn write_complete_raw_fixture(destination: &std::path::Path) -> (PathBuf, RawEvt3Receipt) {
    let mut spool = PiezoSpoolWriter::open(destination).unwrap();
    spool.append(&piezo_batch_fixture()).unwrap();
    spool.finish().unwrap();
    let (raw_path, spec) = raw_evt3_spec(RawEvidenceInput {
        recording_path: destination,
        info: &raw_test_info(),
        model: &CameraModelId::new("prophesee_evk4"),
        configuration: &raw_test_configuration(),
        evt3_state: None,
    })
    .unwrap();
    let writer = RawEvt3Writer::create(&raw_path, spec, RawEvt3PoolConfig::default()).unwrap();
    let payload: Vec<u8> = [0x6005u16, 0x0009, 0x2811, 0x2012, 0xA301, 0xA500]
        .iter()
        .flat_map(|word| word.to_le_bytes())
        .collect();
    writer
        .admit_block(
            native_raw_evt3::HostReceipt {
                unix_ns: 1_000,
                monotonic_ns: 2_000,
            },
            &payload,
        )
        .unwrap();
    let receipt = writer.finish();
    (raw_path, receipt)
}

#[test]
fn complete_raw_evidence_recovers_a_failed_live_mcap_losslessly() {
    let scratch = ScratchDirectory::new();
    let destination = scratch.path().join("trial.mcap");
    let (raw_path, receipt) = write_complete_raw_fixture(&destination);
    assert!(matches!(receipt.outcome, RawEvt3Outcome::Complete(_)));
    let raw_before = std::fs::read(&raw_path).unwrap();

    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = Arc::new(OutputBus::default());
    {
        let mut stats = stats.lock().unwrap();
        stats.recording.path = Some(destination.to_string_lossy().into_owned());
        stats.recording.raw = RawTrialState::Complete {
            path: raw_path.to_string_lossy().into_owned(),
            bytes_written: receipt.file_bytes_written,
            blocks_admitted: 1,
            blocks_written: receipt.blocks_written,
        };
        stats
            .recording
            .derived
            .live_unavailable(DerivedOutputFailure::admission(
                "live MCAP admission overflow",
            ));
    }

    complete_derived_recovery(&stats, &bus);

    let recording = stats.lock().unwrap().recording.clone();
    assert_eq!(recording.phase(), wire::RecordingPhase::Completed);
    assert_eq!(recording.outcome(), wire::RecordingOutcome::Completed);
    assert!(recording.finalized());
    assert_eq!(recording.derived.phase, DerivedMcapPhase::Complete);
    assert_eq!(recording.derived.events_written, 2);
    assert_eq!(recording.derived.triggers_written, 2);
    assert_eq!(recording.derived.piezo_samples_written, 2);
    assert_eq!(recording.derived.live_failures, 1);
    assert_eq!(recording.derived.admission_failures, 1);
    assert_eq!(recording.derived.recovery_attempts, 1);
    assert!(recording.derived.failure.is_none());
    assert_eq!(
        recording.derived.bytes_written,
        std::fs::metadata(&destination).unwrap().len()
    );
    assert!(!piezo_spool_path(&destination).exists());
    let derived_bytes = std::fs::read(&destination).unwrap();
    let piezo_messages: Vec<_> = mcap::MessageStream::new(&derived_bytes)
        .unwrap()
        .map(|message| message.expect("derived message"))
        .filter(|message| message.channel.topic == "/piezo/samples")
        .collect();
    assert_eq!(piezo_messages.len(), 1);
    assert_eq!(
        native_stream_types::decode_piezo_batch(piezo_messages[0].data.as_ref()).unwrap(),
        piezo_batch_fixture()
    );
    assert_eq!(std::fs::read(&raw_path).unwrap(), raw_before);
    let raw_size = std::fs::metadata(&raw_path).unwrap().len();
    let recovered = native_raw_evt3::RecoveredRecording::read(&raw_path).unwrap();
    assert!(matches!(
        recovered.outcome,
        native_raw_evt3::RecoveryOutcome::Complete(_)
    ));

    complete_derived_recovery(&stats, &bus);
    let repeated = stats.lock().unwrap().recording.clone();
    assert_eq!(repeated.derived.phase, DerivedMcapPhase::Complete);
    assert_eq!(repeated.derived.recovery_attempts, 1);
    assert_eq!(std::fs::metadata(&raw_path).unwrap().len(), raw_size);
}

#[test]
fn recovery_failure_from_a_corrupt_piezo_spool_stays_visible() {
    let scratch = ScratchDirectory::new();
    let destination = scratch.path().join("trial.mcap");
    let (raw_path, receipt) = write_complete_raw_fixture(&destination);
    let raw_before = std::fs::read(&raw_path).unwrap();
    std::fs::write(piezo_spool_path(&destination), [1_u8, 2, 3]).unwrap();
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = Arc::new(OutputBus::default());
    {
        let mut stats = stats.lock().unwrap();
        stats.recording.path = Some(destination.to_string_lossy().into_owned());
        stats.recording.raw = RawTrialState::Complete {
            path: raw_path.to_string_lossy().into_owned(),
            bytes_written: receipt.file_bytes_written,
            blocks_admitted: 1,
            blocks_written: receipt.blocks_written,
        };
        stats
            .recording
            .derived
            .live_unavailable(DerivedOutputFailure::admission(
                "live MCAP admission overflow",
            ));
    }
    complete_derived_recovery(&stats, &bus);
    let recording = stats.lock().unwrap().recording.clone();
    assert_eq!(recording.derived.phase, DerivedMcapPhase::Unavailable);
    assert!(
        recording
            .error_text()
            .as_deref()
            .is_some_and(|error| error.contains("Raw EVT3 evidence is complete")
                && error.contains("Derived event MCAP unavailable"))
    );
    assert_eq!(std::fs::read(&raw_path).unwrap(), raw_before);
    assert!(piezo_spool_path(&destination).exists());
    assert!(!destination.exists());
}

#[test]
fn recovery_refuses_a_non_mcap_destination_without_touching_raw_evidence() {
    let scratch = ScratchDirectory::new();
    let destination = scratch.path().join("trial.mcap");
    let (raw_path, receipt) = write_complete_raw_fixture(&destination);
    let raw_before = std::fs::read(&raw_path).unwrap();

    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = Arc::new(OutputBus::default());
    {
        let mut stats = stats.lock().unwrap();
        stats.recording.path = Some(raw_path.to_string_lossy().into_owned());
        stats.recording.raw = RawTrialState::Complete {
            path: raw_path.to_string_lossy().into_owned(),
            bytes_written: receipt.file_bytes_written,
            blocks_admitted: 1,
            blocks_written: receipt.blocks_written,
        };
        stats
            .recording
            .derived
            .live_unavailable(DerivedOutputFailure::admission(
                "live MCAP admission overflow",
            ));
    }

    complete_derived_recovery(&stats, &bus);

    let recording = stats.lock().unwrap().recording.clone();
    assert_eq!(recording.derived.phase, DerivedMcapPhase::Unavailable);
    assert!(
        recording
            .derived
            .error()
            .is_some_and(|error| error.contains(".mcap destination"))
    );
    assert_eq!(std::fs::read(&raw_path).unwrap(), raw_before);
    assert!(!raw_path.with_extension("mcap").exists());
}

#[test]
fn active_raw_evidence_keeps_recording_when_the_derived_mcap_fails() {
    let prior_failure = DerivedOutputFailure::submit("MCAP admission overflow");
    let finish = recording_finish(
        RawTrialPhase::Active,
        wire::RecordingOutcome::Unknown,
        None,
        Some(&prior_failure),
        None,
    );
    assert_eq!(
        finish,
        RecordingFinish::Continuing {
            derived_failure: Some(prior_failure),
        }
    );
    assert!(finish.derived_failure());
    assert!(finish.failure_report().is_none());
    let mut recording = recording_with_lifecycle(RecordingLifecycle::Recording);
    finish.apply(&mut recording);
    assert_eq!(recording.phase(), wire::RecordingPhase::Recording);
    assert_eq!(recording.outcome(), wire::RecordingOutcome::Unknown);
    assert!(!recording.finalized());
    assert_eq!(recording.derived.phase, DerivedMcapPhase::LiveUnavailable);
}

#[test]
fn recording_phase_is_projected_from_the_raw_and_derived_artifacts() {
    let mut recording = RecordingStats::default();
    assert_eq!(recording.lifecycle(), RecordingLifecycle::Idle);
    recording.path = Some("trial.mcap".into());
    recording.derived.phase = DerivedMcapPhase::Starting;
    assert_eq!(recording.phase(), wire::RecordingPhase::Starting);
    assert_eq!(recording.outcome(), wire::RecordingOutcome::Unknown);
    assert!(!recording.finalized());

    recording.raw = RawTrialState::active("trial.evt3".into());
    recording.derived.phase = DerivedMcapPhase::Live;
    assert_eq!(recording.phase(), wire::RecordingPhase::Recording);
    assert_eq!(recording.outcome(), wire::RecordingOutcome::Unknown);
    assert!(!recording.finalized());

    recording.raw = RawTrialState::Complete {
        path: "trial.evt3".into(),
        bytes_written: 0,
        blocks_admitted: 0,
        blocks_written: 0,
    };
    recording.derived.phase = DerivedMcapPhase::LiveUnavailable;
    assert_eq!(recording.phase(), wire::RecordingPhase::Flushing);
    assert_eq!(recording.outcome(), wire::RecordingOutcome::Completed);
    assert!(!recording.finalized());

    recording.derived.phase = DerivedMcapPhase::Complete;
    assert_eq!(recording.phase(), wire::RecordingPhase::Completed);
    assert!(recording.finalized());

    recording.derived.phase = DerivedMcapPhase::Unavailable;
    assert_eq!(recording.phase(), wire::RecordingPhase::Completed);
    assert!(recording.finalized());

    recording.raw = RawTrialState::Incomplete {
        path: "trial.evt3".into(),
        bytes_written: 0,
        blocks_admitted: 0,
        blocks_written: 0,
        outcome: wire::RecordingOutcome::FailedIncomplete,
        failure: RawFinalizeFailure::new(
            RawFinalizeFailureKind::IncompleteEvidence,
            wire::RecordingOutcome::FailedIncomplete,
            "raw EVT3 evidence is incomplete",
        ),
    };
    assert_eq!(recording.phase(), wire::RecordingPhase::Failed);
    assert_eq!(
        recording.outcome(),
        wire::RecordingOutcome::FailedIncomplete
    );
    assert!(!recording.finalized());

    let mut rejected = RecordingStats::default();
    rejected.derived.phase = DerivedMcapPhase::Failed {
        outcome: wire::RecordingOutcome::AbortedIncomplete,
    };
    assert_eq!(rejected.phase(), wire::RecordingPhase::Failed);
    assert_eq!(
        rejected.outcome(),
        wire::RecordingOutcome::AbortedIncomplete
    );
    assert!(!rejected.finalized());
}

#[test]
fn piezo_spool_finish_sync_failure_preserves_spool_and_original_error() {
    let scratch = ScratchDirectory::new();
    let destination = scratch.path().join("spool-sync-failure.mcap");
    let mut spool = PiezoSpoolWriter::open(&destination).unwrap();
    spool.append(&piezo_batch_fixture()).unwrap();
    spool.inject_sync_failure("injected spool sync failure");
    let error = spool.finish().expect_err("injected sync failure");
    assert!(error.contains("injected spool sync failure"), "{error}");
    let spool_path = piezo_spool_path(&destination);
    let bytes = std::fs::read(&spool_path).expect("sync failure must preserve the spool");
    assert!(bytes.len() > 4);
    let length = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
    assert_eq!(bytes.len(), 4 + length);
    assert_eq!(
        native_stream_types::decode_piezo_batch(&bytes[4..]).unwrap(),
        piezo_batch_fixture()
    );
    assert!(!destination.exists());
    std::fs::remove_file(&spool_path).unwrap();
}

fn later_piezo_batch(seed: u64) -> PiezoBatch {
    let base_device_us = 2_500 + seed * 2_000;
    let base_host_ns = 5_000_000 + seed * 2_000_000;
    PiezoBatch {
        samples: vec![
            PiezoSample {
                device_us: base_device_us,
                raw: 2_000 + seed as u16,
                host_mono_ns: base_host_ns,
            },
            PiezoSample {
                device_us: base_device_us + 1_000,
                raw: 2_001 + seed as u16,
                host_mono_ns: base_host_ns + 1_000_000,
            },
        ],
    }
}

fn wait_for_recording_condition(
    bus: &OutputBus,
    condition: impl Fn() -> bool,
) {
    let state = bus.state.lock().unwrap();
    let (state, timeout) = bus
        .changed
        .wait_timeout_while(state, Duration::from_secs(5), |_| !condition())
        .unwrap();
    assert!(!timeout.timed_out(), "timed out waiting for recorder state");
    drop(state);
}

fn mark_raw_complete(stats: &Arc<Mutex<StreamStats>>, raw_path: &Path, receipt: &RawEvt3Receipt) {
    let mut stats = stats.lock().unwrap();
    stats.recording.raw = RawTrialState::Complete {
        path: raw_path.to_string_lossy().into_owned(),
        bytes_written: receipt.file_bytes_written,
        blocks_admitted: receipt.blocks_accepted,
        blocks_written: receipt.blocks_written,
    };
}

fn finish_worker_after_raw_stop(
    queue: &RecorderQueue,
    stats: &Arc<Mutex<StreamStats>>,
    raw_path: &Path,
    receipt: &RawEvt3Receipt,
    worker: thread::JoinHandle<()>,
) {
    mark_raw_complete(stats, raw_path, receipt);
    queue.push_control(RecorderInput::Stop).unwrap();
    queue.push_control(RecorderInput::Shutdown).unwrap();
    worker.join().unwrap();
}

#[test]
fn raw_piezo_spool_survives_derived_start_failure_and_stop_recovers() {
    let scratch = ScratchDirectory::new();
    let destination = scratch.path().join("derived-start-failure.mcap");
    let (raw_path, receipt) = write_complete_raw_fixture(&destination);
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = Arc::new(OutputBus::default());
    {
        let mut stats = stats.lock().unwrap();
        stats.recording.path = Some(destination.to_string_lossy().into_owned());
        stats.recording.raw = RawTrialState::active(raw_path.to_string_lossy().into_owned());
    }
    let queue = Arc::new(RecorderQueue::new());
    let worker = {
        let queue = Arc::clone(&queue);
        let stats = Arc::clone(&stats);
        let bus = Arc::clone(&bus);
        thread::spawn(move || recorder_worker(raw_test_info(), queue, stats, bus))
    };
    queue
        .push_control(RecorderInput::Start(
            destination.clone(),
            NativeRecordingConfiguration {
                attachments: Vec::new(),
                metadata: vec![("source_kind".into(), "invalid".into())],
            },
        ))
        .unwrap();
    wait_for_recording_condition(&bus, || {
        stats.lock().unwrap().recording.derived.is_unavailable()
    });
    assert!(piezo_spool_path(&destination).exists());
    let epoch = native_camera::NativeRawRecordingEpoch::from_sequence(1);
    queue
        .push_raw_piezo(epoch, Arc::new(later_piezo_batch(0)))
        .unwrap();
    finish_worker_after_raw_stop(&queue, &stats, &raw_path, &receipt, worker);

    let recording = stats.lock().unwrap().recording.clone();
    assert_eq!(recording.raw.phase(), RawTrialPhase::Complete);
    assert_eq!(recording.derived.phase, DerivedMcapPhase::Complete);
    assert_eq!(recording.derived.events_written, 2);
    assert_eq!(recording.derived.triggers_written, 2);
    assert_eq!(recording.derived.piezo_samples_written, 4);
    assert_eq!(recording.derived.recovery_attempts, 1);
    assert!(recording.derived.failure.is_none());
    assert_eq!(recording.phase(), wire::RecordingPhase::Completed);
    assert!(!piezo_spool_path(&destination).exists());
}

#[test]
fn raw_piezo_spool_survives_writer_status_failure_and_stop_recovers() {
    let scratch = ScratchDirectory::new();
    let destination = scratch.path().join("writer-status-failure.mcap");
    let (raw_path, receipt) = write_complete_raw_fixture(&destination);
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = Arc::new(OutputBus::default());
    {
        let mut stats = stats.lock().unwrap();
        stats.recording.path = Some(destination.to_string_lossy().into_owned());
        stats.recording.raw = RawTrialState::active(raw_path.to_string_lossy().into_owned());
    }
    let queue = Arc::new(RecorderQueue::new());
    let worker = {
        let queue = Arc::clone(&queue);
        let stats = Arc::clone(&stats);
        let bus = Arc::clone(&bus);
        thread::spawn(move || recorder_worker(raw_test_info(), queue, stats, bus))
    };
    queue
        .push_control(RecorderInput::Start(
            destination.clone(),
            raw_test_configuration(),
        ))
        .unwrap();
    wait_for_recording_condition(&bus, || {
        stats.lock().unwrap().recording.derived.phase == DerivedMcapPhase::Live
    });
    queue
        .push_batch(Arc::new(NativeBatch {
            events: vec![native_stream_types::NativeEvent {
                t_us: 1,
                x: 2_000,
                y: 0,
                on: true,
            }],
            triggers: Vec::new(),
            sensor_clock_us: 1,
            received_at: Instant::now(),
            health: None,
        }))
        .unwrap();
    wait_for_recording_condition(&bus, || {
        stats.lock().unwrap().recording.derived.phase == DerivedMcapPhase::LiveUnavailable
    });
    let epoch = native_camera::NativeRawRecordingEpoch::from_sequence(1);
    queue
        .push_raw_piezo(epoch, Arc::new(later_piezo_batch(0)))
        .unwrap();
    finish_worker_after_raw_stop(&queue, &stats, &raw_path, &receipt, worker);

    let recording = stats.lock().unwrap().recording.clone();
    assert_eq!(recording.raw.phase(), RawTrialPhase::Complete);
    assert_eq!(recording.derived.phase, DerivedMcapPhase::Complete);
    assert_eq!(recording.derived.events_written, 2);
    assert_eq!(recording.derived.triggers_written, 2);
    assert_eq!(recording.derived.piezo_samples_written, 4);
    assert_eq!(recording.derived.recovery_attempts, 1);
    assert!(recording.derived.failure.is_none());
    assert_eq!(recording.phase(), wire::RecordingPhase::Completed);
    assert!(!piezo_spool_path(&destination).exists());
}

#[test]
fn raw_piezo_spool_survives_recorder_queue_abort_and_stop_recovers() {
    let scratch = ScratchDirectory::new();
    let destination = scratch.path().join("queue-abort.mcap");
    let (raw_path, receipt) = write_complete_raw_fixture(&destination);
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = Arc::new(OutputBus::default());
    {
        let mut stats = stats.lock().unwrap();
        stats.recording.path = Some(destination.to_string_lossy().into_owned());
        stats.recording.raw = RawTrialState::active(raw_path.to_string_lossy().into_owned());
    }
    let queue = Arc::new(RecorderQueue::new());
    let worker = {
        let queue = Arc::clone(&queue);
        let stats = Arc::clone(&stats);
        let bus = Arc::clone(&bus);
        thread::spawn(move || recorder_worker(raw_test_info(), queue, stats, bus))
    };
    queue
        .push_control(RecorderInput::Start(
            destination.clone(),
            raw_test_configuration(),
        ))
        .unwrap();
    wait_for_recording_condition(&bus, || {
        stats.lock().unwrap().recording.derived.phase == DerivedMcapPhase::Live
    });
    let epoch = native_camera::NativeRawRecordingEpoch::from_sequence(1);
    queue
        .push_raw_piezo(epoch, Arc::new(later_piezo_batch(0)))
        .unwrap();
    let over_budget_batch = Arc::new(NativeBatch {
        events: Vec::with_capacity(
            RECORDING_PENDING_BYTES_LIMIT
                / std::mem::size_of::<native_stream_types::NativeEvent>()
                + 1,
        ),
        triggers: Vec::new(),
        sensor_clock_us: 1,
        received_at: Instant::now(),
        health: None,
    });
    let overflow = queue
        .push_batch(over_budget_batch)
        .expect_err("over-budget derived batch must abort admission");
    assert_eq!(
        overflow,
        native_acquisition::QueueError::PendingBytesExceeded {
            limit: RECORDING_PENDING_BYTES_LIMIT,
        }
    );
    assert!(queue.admission_failure().is_some());
    queue
        .push_raw_piezo(epoch, Arc::new(later_piezo_batch(1)))
        .unwrap();
    wait_for_recording_condition(&bus, || {
        stats.lock().unwrap().recording.derived.phase == DerivedMcapPhase::LiveUnavailable
    });
    queue
        .push_raw_piezo(epoch, Arc::new(later_piezo_batch(2)))
        .unwrap();
    finish_worker_after_raw_stop(&queue, &stats, &raw_path, &receipt, worker);

    let recording = stats.lock().unwrap().recording.clone();
    assert_eq!(recording.raw.phase(), RawTrialPhase::Complete);
    assert_eq!(recording.derived.phase, DerivedMcapPhase::Complete);
    assert_eq!(recording.derived.events_written, 2);
    assert_eq!(recording.derived.triggers_written, 2);
    assert_eq!(recording.derived.piezo_samples_written, 8);
    assert_eq!(recording.derived.recovery_attempts, 1);
    assert!(recording.derived.failure.is_none());
    assert_eq!(recording.phase(), wire::RecordingPhase::Completed);
    assert!(!piezo_spool_path(&destination).exists());
    assert_eq!(queue.pending_bytes(), 0);
}

#[test]
fn raw_membership_boundary_skips_prequeued_batches_and_routes_only_matching_epochs() {
    let scratch = ScratchDirectory::new();
    let destination = scratch.path().join("boundary.mcap");
    let epoch = native_camera::NativeRawRecordingEpoch::from_sequence(4);
    let session = RawRecordingSession::create(RawEvidenceInput {
        recording_path: &destination,
        info: &raw_test_info(),
        model: &CameraModelId::new("prophesee_evk4"),
        configuration: &raw_test_configuration(),
        evt3_state: None,
    })
    .unwrap();
    let mut recording = RecordingRuntime::default();
    recording.begin_raw(session, epoch);
    recording.activate_request();
    assert_eq!(recording.active_raw_epoch(), Some(epoch));
    let queue = RecorderQueue::new();
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = Arc::new(OutputBus::default());
    let preview_slot = Arc::new(LatestSlot::new());
    let settings = PreviewSettings {
        accumulation_ms: 20,
        target_fps: 120,
        paused: false,
        generation: 1,
        display_mode: wire::DisplayMode::Manual,
        display_preset: wire::DisplayPreset::Balanced,
    };
    let mut last_diagnostic_clock_us = 0;
    let mut hot_pixel = HotPixelRuntime::new(capture_protocol_core::HotPixelProfileState::Legacy)
        .unwrap();
    let mut route = |recording: &mut RecordingRuntime,
                 membership: native_camera::NativeRawMembership,
                 sensor_clock_us: u64| {
        let batch = Arc::new(NativeBatch {
            events: vec![native_stream_types::NativeEvent {
                t_us: sensor_clock_us,
                x: 1,
                y: 1,
                on: true,
            }],
            triggers: Vec::new(),
            sensor_clock_us,
            received_at: Instant::now(),
            health: None,
        });
        let mut pipeline = crate::acquisition::CameraReadPipeline {
            stats: &stats,
            bus: &bus,
            preview_slot: &preview_slot,
            preview_settings: &settings,
            rerun: None,
            recorder_queue: &queue,
            recording,
            last_diagnostic_clock_us: &mut last_diagnostic_clock_us,
            hot_pixel: &mut hot_pixel,
        };
        pipeline
            .route(Ok(NativeCameraRead::Recorded(
                native_camera::NativeCameraRecordedBatch {
                    batch,
                    raw_membership: membership,
                },
            )))
            .unwrap();
    };

    route(
        &mut recording,
        native_camera::NativeRawMembership::Unrecorded,
        10,
    );
    assert_eq!(stats.lock().unwrap().acquisition.sensor_clock_us, 10);
    assert_eq!(stats.lock().unwrap().acquisition.total_events, 1);
    assert_eq!(queue.pending_bytes(), 0);

    route(
        &mut recording,
        native_camera::NativeRawMembership::RawRecording { epoch },
        20,
    );
    let Some(RecorderItem::Input(RecorderInput::Batch(batch))) = queue.wait_pop() else {
        panic!("matching raw batch must be forwarded to derived recording");
    };
    assert_eq!(batch.sensor_clock_us, 20);
    let bytes = batch
        .retained_bytes()
        .saturating_add(RECORDING_BATCH_HANDOFF_OVERHEAD);
    drop(batch);
    queue.complete_batch_operation(bytes);
    assert_eq!(queue.pending_bytes(), 0);

    route(
        &mut recording,
        native_camera::NativeRawMembership::RawRecording {
            epoch: native_camera::NativeRawRecordingEpoch::from_sequence(9),
        },
        30,
    );
    assert_eq!(stats.lock().unwrap().acquisition.sensor_clock_us, 30);
    assert_eq!(queue.pending_bytes(), 0);

    recording.deactivate_request();
    route(
        &mut recording,
        native_camera::NativeRawMembership::RawRecording { epoch },
        40,
    );
    assert_eq!(stats.lock().unwrap().acquisition.sensor_clock_us, 40);
    assert_eq!(stats.lock().unwrap().acquisition.total_events, 4);
    assert_eq!(queue.pending_bytes(), 0);
}

#[test]
fn transport_summary_reports_the_explicit_budget_and_every_counter() {
    let telemetry = NativeTransportTelemetry {
        raw_bytes_received: 11,
        raw_bytes_admitted: 12,
        raw_bytes_written: 13,
        raw_blocks_received: 14,
        raw_blocks_admitted: 15,
        raw_blocks_written: 16,
        transport_overflow_count: 17,
        backlog_high_water_blocks: 18,
        oldest_queued_block_age_high_water_us: 19,
        decoded_batch_wait_total_us: 24,
        decoded_batch_wait_high_water_us: 25,
        decoded_batches_dropped: 26,
        decoded_events_dropped: 27,
        decoded_triggers_dropped: 29,
        decoded_batch_high_water_batches: 28,
    };
    let summary = transport_summary_text(&telemetry, NATIVE_TRANSPORT_BUDGET);
    assert!(summary.len() < 1024);
    for expected in [
        "raw_bytes_received=11",
        "raw_bytes_admitted=12",
        "raw_bytes_written=13",
        "raw_blocks_received=14",
        "raw_blocks_admitted=15",
        "raw_blocks_written=16",
        "transport_overflow_count=17",
        "backlog_high_water_blocks=18",
        "oldest_queued_block_age_high_water_us=19",
        "decoded_batch_wait_total_us=24",
        "decoded_batch_wait_high_water_us=25",
        "decoded_batches_dropped=26",
        "decoded_events_dropped=27",
        "decoded_triggers_dropped=29",
        "decoded_batch_high_water_batches=28",
        "transport_budget_bytes=134217728",
        "ring_slots=4096",
        "transfer_queue_depth=32",
    ] {
        assert!(summary.contains(expected), "missing {expected}");
    }
}

#[test]
fn configuration_adapter_delegates_core_decision_matrix_and_display_ack() {
    use native_acquisition::{
        CameraConfigurationDecision, CameraConfigurationRuntime,
    };
    let initial = configuration_state_fixture();
    let mut runtime = CameraConfigurationRuntime::new();
    runtime.replace(initial.clone());

    let mut stale = initial.clone();
    stale.request_id = 2;
    stale.session_generation = 72;
    assert_eq!(
        runtime.apply_request_with_display_generation(
            stale,
            false,
            false,
            wire::RecordingPhase::Idle,
            false,
            1,
        ),
        CameraConfigurationDecision::StaleGeneration
    );

    let mut invalid = initial.clone();
    invalid.request_id = 2;
    invalid.visualization.target_fps = 0;
    assert!(matches!(
        runtime.apply_request_with_display_generation(
            invalid,
            false,
            false,
            wire::RecordingPhase::Idle,
            false,
            1,
        ),
        CameraConfigurationDecision::Rejected { .. }
    ));
    let rejected = runtime.state().unwrap();
    assert_eq!(rejected.apply_status, wire::ApplyStatus::Rejected);
    assert_eq!(rejected.visualization, initial.visualization);

    let mut display = initial.clone();
    display.request_id = 3;
    display.visualization.accumulation_ms = 25;
    assert_eq!(
        runtime.apply_request_with_display_generation(
            display.clone(),
            false,
            false,
            wire::RecordingPhase::Idle,
            false,
            9,
        ),
        CameraConfigurationDecision::BeginDisplayApply { generation: 9 }
    );
    assert!(runtime.pending_display.is_pending());
    assert!(
        runtime
            .reconcile_display_response(8, Some(&display.visualization), None)
            .is_none()
    );
    assert!(runtime.pending_display.is_pending());
    let response = runtime
        .reconcile_display_response(9, Some(&display.visualization), None)
        .expect("display acknowledgement");
    assert_eq!(response.apply_status, wire::ApplyStatus::AppliedUnverified);
    assert_eq!(response.request_id, 3);
    assert_eq!(response.visualization.accumulation_ms, 25);
    assert!(!runtime.pending_display.is_pending());
    assert_eq!(runtime.state().unwrap().request_id, 3);
}

#[test]
fn hot_pixel_adapter_delegates_core_runtime_and_shares_packet_contract() {
    use native_stream_types::NativeEvent;
    let profile = capture_protocol_core::HotPixelProfileState::Active(
        native_stream_types::EVK4_HOT_PIXEL_PROFILE,
    );
    let geometry = SensorGeometry::new(1280, 720).unwrap();
    let bus = OutputBus::default();
    let mut runtime = HotPixelRuntime::new(profile).unwrap();
    runtime
        .start_baseline(false, 1, geometry, &bus)
        .unwrap();
    assert!(matches!(
        runtime.recording_evidence(),
        HotPixelRecordingEvidence::Unavailable("no_completed_baseline")
    ));
    let events = (0..500)
        .map(|index| NativeEvent {
            t_us: index * 10,
            x: 9,
            y: 9,
            on: true,
        })
        .chain((0..50).map(|index| NativeEvent {
            t_us: index * 100,
            x: 3,
            y: 4,
            on: true,
        }))
        .collect::<Vec<_>>();
    let batch = NativeBatch {
        events,
        triggers: Vec::new(),
        sensor_clock_us: 5_000,
        received_at: Instant::now(),
        health: None,
    };
    runtime.observe(&batch);
    runtime.stop_baseline(1, geometry, &bus).unwrap();
    let evidence = match runtime.recording_evidence() {
        HotPixelRecordingEvidence::Available(report) => report.clone(),
        other => panic!("expected completed evidence, got {other:?}"),
    };
    assert_eq!(evidence.status, NativeHotPixelStatus::Completed);
    assert_eq!(evidence.generation, 1);
    assert!(evidence.candidate_count >= 1);
    assert_eq!(
        hot_pixel_report_packet(&evidence).unwrap(),
        native_acquisition::hot_pixel_report_packet(&evidence).unwrap()
    );
    let metadata = hot_pixel_baseline_metadata(runtime.recording_evidence());
    assert_eq!(metadata["hot_pixel_baseline_status"], "COMPLETED");
    assert_eq!(metadata["hot_pixel_baseline_generation"], "1");
    runtime.invalidate_for_mask_apply();
    assert!(matches!(
        runtime.recording_evidence(),
        HotPixelRecordingEvidence::Unavailable("invalidated_by_mask_apply")
    ));
}

#[test]
fn hot_pixel_output_failure_preserves_typed_output_source_chain(
) -> Result<(), Box<dyn std::error::Error>> {
    let profile = capture_protocol_core::HotPixelProfileState::Active(
        native_stream_types::EVK4_HOT_PIXEL_PROFILE,
    );
    let geometry = SensorGeometry::new(1280, 720).expect("geometry");
    let bus = OutputBus::default();
    for _ in 0..OUTPUT_CONTROL_LIMIT {
        bus.publish_critical(vec![1])?;
    }
    let mut runtime = HotPixelRuntime::new(profile)?;
    let error = runtime
        .start_baseline(false, 1, geometry, &bus)
        .expect_err("saturated output must reject the hot-pixel baseline report");
    assert!(matches!(
        &error,
        HotPixelError::Output(OutputError::Publish {
            operation: OutputOperation::PublishCritical,
            source: native_acquisition::OutputPublishError::ControlQueueFull,
        })
    ));
    let output_source = std::error::Error::source(&error)
        .and_then(|source| source.downcast_ref::<OutputError>());
    assert!(matches!(
        output_source,
        Some(OutputError::Publish {
            operation: OutputOperation::PublishCritical,
            source: native_acquisition::OutputPublishError::ControlQueueFull,
        })
    ));
    assert!(matches!(
        output_source
            .and_then(|source| std::error::Error::source(source))
            .and_then(|source| source
                .downcast_ref::<native_acquisition::OutputPublishError>()),
        Some(native_acquisition::OutputPublishError::ControlQueueFull)
    ));
    let worker_failure: NativeWorkerFailure = error.into();
    let worker_source = std::error::Error::source(&worker_failure)
        .and_then(|source| source.downcast_ref::<HotPixelError>());
    assert!(matches!(
        worker_source,
        Some(HotPixelError::Output(OutputError::Publish {
            operation: OutputOperation::PublishCritical,
            source: native_acquisition::OutputPublishError::ControlQueueFull,
        }))
    ));
    let worker_output_source = worker_source
        .and_then(|source| std::error::Error::source(source))
        .and_then(|source| source.downcast_ref::<OutputError>());
    assert!(matches!(
        worker_output_source,
        Some(OutputError::Publish {
            operation: OutputOperation::PublishCritical,
            source: native_acquisition::OutputPublishError::ControlQueueFull,
        })
    ));
    assert!(matches!(
        worker_output_source
            .and_then(|source| std::error::Error::source(source))
            .and_then(|source| source
                .downcast_ref::<native_acquisition::OutputPublishError>()),
        Some(native_acquisition::OutputPublishError::ControlQueueFull)
    ));
    Ok(())
}

#[test]
fn display_cadence_adapter_matches_core_for_seeded_target_sequences() {
    use native_acquisition::{DisplayCadenceCore, MonoTime};
    let origin = Instant::now();
    let mut adapter = DisplayCadence::new(120, origin);
    let mut core = DisplayCadenceCore::new(120, MonoTime::ZERO);
    let mut offset_us = 0u64;
    let mut seed = 0x5eed_1234_u64;
    let targets = [120u16, 30, 60, 240, 15];
    for step in 0..96u64 {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        offset_us = offset_us.saturating_add(250 + (seed >> 58) * 1_000);
        let now = origin + Duration::from_micros(offset_us);
        let mono = MonoTime::from_nanoseconds(offset_us * 1_000);
        assert_eq!(adapter.is_due(now), core.is_due(mono));
        if adapter.is_due(now) {
            let adapter_fps = adapter.published(now);
            let core_fps = core.published(mono);
            assert!((adapter_fps - core_fps).abs() < 1e-9);
        }
        assert_eq!(
            adapter.deadline().duration_since(origin).as_nanos(),
            u128::from(core.deadline().nanoseconds())
        );
        if step % 13 == 12 {
            let target = targets[(step as usize / 13) % targets.len()];
            adapter.set_target_fps(target, now);
            core.set_target_fps(target, mono);
        }
        if step % 29 == 28 {
            adapter.clear_publication(now);
            core.clear_publication(mono);
        }
    }
}

#[test]
fn recording_runtime_adapter_matches_core_membership_gating() {
    use native_acquisition::RecordingRuntimeCore;
    let mut adapter = RecordingRuntime::default();
    let mut core = RecordingRuntimeCore::new();
    let epoch = native_camera::NativeRawRecordingEpoch::from_sequence(4);
    let membership = |epoch_value: u64| {
        Some(native_camera::NativeRawMembership::RawRecording {
            epoch: native_camera::NativeRawRecordingEpoch::from_sequence(epoch_value),
        })
    };
    for step in 0..16u64 {
        match (step * 7 + 3) % 5 {
            0 => {
                adapter.activate_request();
                core.activate_request();
            }
            1 => {
                adapter.deactivate_request();
                core.deactivate_request();
            }
            2 => {
                assert_eq!(adapter.is_requested(), core.is_requested());
                assert_eq!(adapter.raw_is_active(), core.raw_is_active());
                assert_eq!(adapter.raw_is_finalizing(), core.raw_is_finalizing());
            }
            _ => {
                let candidate = epoch.sequence() + (step % 2);
                assert_eq!(
                    adapter.accepts_membership(membership(candidate)),
                    core.accepts_membership(Some(
                        native_acquisition::RecordEpoch::from_sequence(candidate)
                    ))
                );
            }
        }
        assert!(
            !adapter.accepts_membership(Some(native_camera::NativeRawMembership::Unrecorded))
        );
    }
    assert_eq!(adapter.accepts_membership(None), core.accepts_membership(None));
    assert_eq!(adapter.active_raw_epoch(), None);
}

#[test]
fn recording_failure_publish_error_latches_visible_output_failure() {
    let bus = OutputBus::default();
    bus.close();
    publish_recording_failure(
        &bus,
        crate::diagnostic_category::DiagnosticCategory::RecordingSubmit,
        "submission rejected",
    );
    match bus.output_failure() {
        Some(OutputFailure::Report {
            category,
            message,
            reason,
        }) => {
            assert_eq!(
                category,
                crate::diagnostic_category::DiagnosticCategory::RecordingSubmit
            );
            assert_eq!(category.as_str(), "recording_submit");
            assert_eq!(message, "submission rejected");
            assert!(matches!(
                &reason,
                OutputError::Publish {
                    operation: OutputOperation::PublishRecordingFailure,
                    source: native_acquisition::OutputPublishError::Closed,
                }
            ));
            assert_eq!(
                std::error::Error::source(&reason).and_then(|source| {
                    source.downcast_ref::<native_acquisition::OutputPublishError>()
                }),
                Some(&native_acquisition::OutputPublishError::Closed)
            );
        }
        other => panic!("unexpected output failure {other:?}"),
    }
    assert!(bus.output_error().is_some());
    let first = bus.output_failure();
    publish_recording_failure(
        &bus,
        crate::diagnostic_category::DiagnosticCategory::RecordingFinish,
        "later failure",
    );
    assert_eq!(bus.output_failure(), first);
}
