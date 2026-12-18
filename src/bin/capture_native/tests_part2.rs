fn pending_configuration_fixture() -> PendingSensorConfiguration {
    let previous = configuration_state_fixture();
    let mut requested = previous.clone();
    requested.request_id = 2;
    requested.requested.biases.fo = 84;
    let requested = native_configuration::pending_state(requested, &previous);
    PendingSensorConfiguration {
        ticket: NativeConfigurationTicket {
            session_generation: 73,
            request_id: 2,
        },
        requested,
        previous,
    }
}

fn next_packet(bus: &OutputBus) -> Vec<u8> {
    match bus.wait_next() {
        Some(OutputItem::Packet(packet)) => packet,
        Some(OutputItem::Diagnostics(_)) => panic!("configuration emitted diagnostics first"),
        None => panic!("expected a published worker packet"),
    }
}

#[test]
fn invalid_preview_settings_publish_error_close_slot_and_skip_acknowledgement() {
    let input = Arc::new(LatestSlot::new());
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    stats.lock().unwrap().preview.accumulation_ms = 10;
    let bus = Arc::new(OutputBus::default());
    let worker = {
        let input = Arc::clone(&input);
        let stats = Arc::clone(&stats);
        let bus = Arc::clone(&bus);
        thread::spawn(move || {
            preview_worker(input, SensorGeometry::new(1, 1).unwrap(), 10, 120, stats, bus)
        })
    };

    assert!(
        input
            .publish(PreviewInput {
                batch: None,
                settings: PreviewSettings {
                    accumulation_ms: 0,
                    target_fps: 120,
                    paused: true,
                    generation: 1,
                    display_mode: wire::DisplayMode::Manual,
                    display_preset: wire::DisplayPreset::Balanced,
                },
            })
            .is_ok()
    );
    let output = bus.wait_next().expect("preview settings error packet");
    let input_closed_on_error = input.counters().closed;
    input.close();
    worker
        .join()
        .expect("preview worker exits after settings error");
    assert!(input_closed_on_error);

    let OutputItem::Packet(packet) = output else {
        panic!("invalid preview settings were acknowledged");
    };
    let error = packet_envelope(&packet)
        .payload_as_session_error()
        .expect("preview settings error payload");
    assert_eq!(error.category(), Some("preview_settings"));
    let stats = stats.lock().unwrap();
    assert_eq!(stats.preview.accumulation_ms, 10);
    assert!(!stats.preview.paused);
}

#[test]
fn returned_configuration_submission_publishes_unverified_terminal_state() {
    let owner = pending_configuration_fixture();
    let previous = owner.previous.clone();
    let ticket = owner.ticket;
    let mut pending = SensorCall::Pending(owner);
    let mut current = CameraConfigurationState::Available(previous.clone());
    let bus = OutputBus::default();

    reconcile_configuration_submission_result(
        Ok(Some(NativeConfigurationSubmission {
            ticket,
            status: NativeConfigurationCallStatus::DriverCallReturned,
        })),
        false,
        &mut pending,
        &mut current,
        &bus,
    )
    .unwrap();

    assert!(!pending.is_pending());
    let current = current.state().unwrap().clone();
    assert_eq!(current.request_id, ticket.request_id);
    assert_eq!(current.apply_status, wire::ApplyStatus::DriverCallReturned);
    assert_eq!(
        current.acknowledged_request_id,
        previous.acknowledged_request_id
    );
    assert_eq!(current.current, previous.current);
    assert_eq!(current.current_origin, previous.current_origin);
    assert_eq!(current.applied, previous.applied);
    assert_eq!(current.applied_origin, previous.applied_origin);
    assert_eq!(current.readback_mode, wire::ReadbackMode::Unavailable);
    assert_ne!(current.requested, previous.requested);

    let packet = next_packet(&bus);
    let decoded =
        configuration::decode_configuration_state(&packet, Some(73), Some(1), None).unwrap();
    assert_eq!(decoded, current);
    assert_eq!(
        packet_envelope(&packet).payload_type(),
        wire::Payload::ConfigurationState
    );
}

#[test]
fn lost_configuration_completion_publishes_failed_terminal_state_without_acknowledgement() {
    let owner = pending_configuration_fixture();
    let previous = owner.previous.clone();
    let ticket = owner.ticket;
    let mut pending = SensorCall::Pending(owner);
    let mut current = CameraConfigurationState::Available(previous.clone());
    let bus = OutputBus::default();

    reconcile_configuration_submission_result(
        Ok(Some(NativeConfigurationSubmission {
            ticket,
            status: NativeConfigurationCallStatus::NotificationLost,
        })),
        false,
        &mut pending,
        &mut current,
        &bus,
    )
    .unwrap();

    assert!(!pending.is_pending());
    let current = current.state().unwrap().clone();
    assert_eq!(current.request_id, ticket.request_id);
    assert_eq!(current.apply_status, wire::ApplyStatus::Failed);
    assert_eq!(
        current.acknowledged_request_id,
        previous.acknowledged_request_id
    );
    assert!(
        current
            .error
            .as_deref()
            .is_some_and(|error| error.contains("did not report configuration completion")),
        "{:?}",
        current.error
    );
    let packet = next_packet(&bus);
    let decoded =
        configuration::decode_configuration_state(&packet, Some(73), Some(1), None).unwrap();
    assert_eq!(decoded, current);
}

#[test]
fn older_terminal_configuration_completion_does_not_replace_newer_request_state() {
    let owner = pending_configuration_fixture();
    let ticket = owner.ticket;
    let previous = owner.previous.clone();
    let mut newer_request = previous.clone();
    newer_request.request_id = ticket.request_id + 1;
    newer_request.requested.biases.fo = 96;
    let newer = native_configuration::rejected_state(
        newer_request,
        &previous,
        "newer request was rejected while the driver call was pending".into(),
    );
    let mut pending = SensorCall::Pending(owner);
    let mut current = CameraConfigurationState::Available(newer.clone());
    let bus = OutputBus::default();

    reconcile_configuration_submission_result(
        Ok(Some(NativeConfigurationSubmission {
            ticket,
            status: NativeConfigurationCallStatus::DriverCallReturned,
        })),
        false,
        &mut pending,
        &mut current,
        &bus,
    )
    .unwrap();

    assert!(!pending.is_pending());
    assert_eq!(current.state().unwrap(), &newer);
    let response =
        configuration::decode_configuration_state(&next_packet(&bus), Some(73), Some(1), None)
            .unwrap();
    assert_eq!(response.request_id, ticket.request_id);
    assert_eq!(response.apply_status, wire::ApplyStatus::DriverCallReturned);
    assert_eq!(
        response.acknowledged_request_id,
        previous.acknowledged_request_id
    );
}

#[test]
fn stale_and_duplicate_configuration_completions_never_replace_the_current_owner() {
    let owner = pending_configuration_fixture();
    let ticket = owner.ticket;
    let previous = owner.previous.clone();
    let mut pending = SensorCall::Pending(owner);
    let mut current = CameraConfigurationState::Available(previous.clone());
    let bus = OutputBus::default();
    let stale = NativeConfigurationSubmission {
        ticket: NativeConfigurationTicket {
            session_generation: 72,
            request_id: ticket.request_id,
        },
        status: NativeConfigurationCallStatus::DriverCallReturned,
    };

    reconcile_configuration_submission_result(
        Ok(Some(stale)),
        false,
        &mut pending,
        &mut current,
        &bus,
    )
    .unwrap();
    assert_eq!(pending.pending().unwrap().ticket, ticket);
    assert_eq!(current.state().unwrap(), &previous);
    let stale_error = next_packet(&bus);
    assert_eq!(
        packet_envelope(&stale_error).payload_type(),
        wire::Payload::SessionError
    );

    let matching = NativeConfigurationSubmission {
        ticket,
        status: NativeConfigurationCallStatus::DriverCallReturned,
    };
    reconcile_configuration_submission_result(
        Ok(Some(matching)),
        false,
        &mut pending,
        &mut current,
        &bus,
    )
    .unwrap();
    assert!(!pending.is_pending());
    let completed = current.state().unwrap().clone();
    let _ = next_packet(&bus);

    reconcile_configuration_submission_result(
        Ok(Some(matching)),
        false,
        &mut pending,
        &mut current,
        &bus,
    )
    .unwrap();
    assert!(!pending.is_pending());
    assert_eq!(current.state().unwrap(), &completed);
    let duplicate_error = next_packet(&bus);
    let duplicate_envelope = packet_envelope(&duplicate_error);
    assert_eq!(
        duplicate_envelope.payload_type(),
        wire::Payload::SessionError
    );
    assert_eq!(
        duplicate_envelope
            .payload_as_session_error()
            .unwrap()
            .category(),
        Some("configuration_orphan_completion")
    );
}

#[test]
fn camera_close_fails_only_the_matching_pending_request_and_keeps_acknowledged_shadow() {
    let owner = pending_configuration_fixture();
    let previous = owner.previous.clone();
    let mut pending = SensorCall::Pending(owner);
    let mut current = CameraConfigurationState::Available(previous.clone());
    let bus = OutputBus::default();

    reconcile_configuration_submission_result(
        Err(NativeConfigurationError::SubmissionNotificationsClosed),
        true,
        &mut pending,
        &mut current,
        &bus,
    )
    .unwrap();

    assert!(!pending.is_pending());
    let failed = current.state().unwrap().clone();
    assert_eq!(failed.apply_status, wire::ApplyStatus::Failed);
    assert_eq!(
        failed.acknowledged_request_id,
        previous.acknowledged_request_id
    );
    assert_eq!(failed.current, previous.current);
    assert_eq!(failed.applied, previous.applied);
    assert!(
        failed
            .error
            .as_deref()
            .is_some_and(|error| error.contains("closed"))
    );
    let packet = next_packet(&bus);
    let decoded =
        configuration::decode_configuration_state(&packet, Some(73), Some(1), None).unwrap();
    assert_eq!(decoded, failed);
}

#[test]
fn pending_configuration_blocks_record_start_but_does_not_block_shutdown() {
    let owner = pending_configuration_fixture();
    let queue = RecorderQueue::new();
    let path = PathBuf::from("synthetic-labeled-fixture.mcap");
    assert!(
        queue_recording_start_typed(
            &queue,
            &path,
            &SensorCall::Pending(owner),
            None,
            None,
            false
        )
        .is_err()
    );
    assert!(queue.state.lock().expect("recorder queue state lock").core.is_empty());

    assert!(SessionStatus::Shutdown.is_stopping());
    assert!(
        SessionStatus::Failed(NativeWorkerFailure::state("worker is stopping"))
            .is_stopping()
    );
    assert!(!SessionStatus::Running.is_stopping());
    assert!(
        queue_recording_start_typed(&queue, &path, &SensorCall::Idle, None, None, false).is_ok()
    );
    match queue.wait_pop() {
        Some(RecorderItem::Input(RecorderInput::Start(queued_path, configuration))) => {
            assert_eq!(queued_path, path);
            let metadata: BTreeMap<_, _> = configuration.metadata.into_iter().collect();
            assert_eq!(metadata["configuration_state_status"], "unavailable");
            assert_eq!(
                metadata["configuration_state_missing_reason"],
                "not_available_at_recording_start"
            );
            assert_eq!(metadata["device_capabilities_status"], "unavailable");
            assert_eq!(configuration.attachments.len(), 0);
        }
        _ => panic!("recording start was not queued after configuration release"),
    }
}

#[test]
fn control_decoder_preserves_explicit_reconnect_with_unchanged_settings() {
    let state = configuration_state_fixture();
    let packet = configuration::encode_camera_reconnect_request(&state).unwrap();
    let WorkerCommand::Reconnect(request) = decode_control(&packet).unwrap() else {
        panic!("reconnect intent was discarded");
    };
    assert_eq!(request, state);
    let ordinary = configuration::encode_configuration_state(&state).unwrap();
    let WorkerCommand::Configure(request) = decode_control(&ordinary).unwrap() else {
        panic!("ordinary configuration acquired reconnect intent");
    };
    assert_eq!(request, state);
}

#[test]
fn control_decoder_preserves_recording_context_on_the_start_command() {
    let context = recording_context::RecordingContext {
        intent: recording_context::RecordingIntent::ResearchDeclared,
        loading_mode: recording_context::LoadingMode::Pressure,
        skin_sample: recording_context::ContextValue::Known("declared sample".into()),
        ..Default::default()
    };
    let packet =
        recording_context::encode_start_recording("/fixture.mcap", 50, &context).unwrap();
    let WorkerCommand::StartRecording(path, accumulation, decoded) =
        decode_control(&packet).unwrap()
    else {
        panic!("recording context must remain attached to StartRecording");
    };
    assert_eq!(path, PathBuf::from("/fixture.mcap"));
    assert_eq!(accumulation, 50);
    assert_eq!(decoded, context);
}

#[test]
fn control_decoder_maps_piezo_reconnect_without_payload() {
    let packet = capture_protocol_core::encode_command(
        capture_protocol_core::CommandKind::ReconnectPiezo,
        "",
        0,
    )
    .unwrap();
    let WorkerCommand::ReconnectPiezo = decode_control(&packet).unwrap() else {
        panic!("piezo reconnect command was lost");
    };
    let with_path = capture_protocol_core::encode_command(
        capture_protocol_core::CommandKind::ReconnectPiezo,
        "/unexpected",
        0,
    )
    .unwrap();
    assert!(matches!(
        decode_control(&with_path),
        Ok(WorkerCommand::Unsupported(_))
    ));
}

#[test]
fn control_decoder_carries_hot_pixel_baseline_generations() {
    let start = capture_protocol_core::encode_hot_pixel_baseline_command(
        capture_protocol_core::CommandKind::StartHotPixelBaseline,
        41,
    )
    .unwrap();
    let WorkerCommand::StartHotPixelBaseline(41) = decode_control(&start).unwrap() else {
        panic!("hot-pixel baseline start generation was lost");
    };
    let stop = capture_protocol_core::encode_hot_pixel_baseline_command(
        capture_protocol_core::CommandKind::StopHotPixelBaseline,
        42,
    )
    .unwrap();
    let WorkerCommand::StopHotPixelBaseline(42) = decode_control(&stop).unwrap() else {
        panic!("hot-pixel baseline stop generation was lost");
    };
    let missing = capture_protocol_core::encode_command(
        capture_protocol_core::CommandKind::StartHotPixelBaseline,
        "",
        0,
    )
    .unwrap();
    assert!(matches!(
        decode_control(&missing).unwrap(),
        WorkerCommand::Unsupported(message) if message.contains("nonzero generation")
    ));
    assert!(
        capture_protocol_core::encode_hot_pixel_baseline_command(
            capture_protocol_core::CommandKind::StartHotPixelBaseline,
            0,
        )
        .is_err()
    );
}

#[test]
fn rerun_stream_command_is_view_only_and_rejects_a_recording_path() {
    let stream = capture_protocol_core::encode_command(
        capture_protocol_core::CommandKind::EnableRerun,
        "",
        0,
    )
    .unwrap();
    assert!(matches!(
        decode_control(&stream).unwrap(),
        WorkerCommand::EnableRerun
    ));
    let recording = capture_protocol_core::encode_command(
        capture_protocol_core::CommandKind::EnableRerun,
        "/fixture/view.rrd",
        0,
    )
    .unwrap();
    assert!(matches!(
        decode_control(&recording).unwrap(),
        WorkerCommand::Unsupported(message) if message.contains("view-only")
    ));
}

#[test]
fn hot_pixel_report_packet_preserves_candidates_mask_and_rejections() {
    let profile = HotPixelProfile {
        mask: ALTERNATE_TEST_PIXEL_MASK_PROFILE,
        detection: ALTERNATE_TEST_DETECTION_PROFILE,
    };
    let mut pixel_mask = vec![0_u64; profile.mask.word_count];
    profile
        .mask
        .place_pixel(&mut pixel_mask, 0, 17, 23)
        .unwrap();
    let report = NativeHotPixelReport {
        status: NativeHotPixelStatus::Completed,
        generation: 4,
        mask_profile: profile.mask,
        detection_profile: profile.detection,
        sensor_width: profile.mask.sensor_width,
        sensor_height: profile.mask.sensor_height,
        start_sensor_time_us: 100,
        end_sensor_time_us: 1_000_100,
        window_duration_us: 1_000_000,
        sampled_event_count: 3,
        median_rate_hz: 1.0,
        threshold_rate_hz: 25.0,
        candidate_count: 1,
        overflow_count: 0,
        candidates: vec![HotPixelCandidate {
            x: 17,
            y: 23,
            event_count: 3,
            rate_hz: 3.0,
        }],
        pixel_mask,
    };
    let decoded = capture_protocol_core::decode_hot_pixel_baseline_report(
        &hot_pixel_report_packet(&report).unwrap(),
    )
    .unwrap();
    assert_eq!(decoded.status, wire::HotPixelBaselineStatus::Completed);
    assert_eq!(decoded.generation, 4);
    assert_eq!(
        (decoded.sensor_width, decoded.sensor_height),
        (profile.mask.sensor_width, profile.mask.sensor_height)
    );
    assert_eq!(decoded.window_duration_us, 1_000_000);
    assert_eq!(decoded.sampled_event_count, 3);
    assert_eq!(decoded.candidate_count, 1);
    assert_eq!(decoded.candidates[0].x, 17);
    assert_eq!(decoded.candidates[0].y, 23);
    assert_eq!(
        decoded.profile,
        capture_protocol_core::HotPixelProfileState::Active(profile)
    );
    assert_eq!(decoded.pixel_mask.len(), profile.mask.word_count);
    assert_eq!(
        profile.mask.read_entry(&decoded.pixel_mask, 0),
        Some(23 * 320 + 17 + 1)
    );

    let rejected = rejected_hot_pixel_report(
        capture_protocol_core::HotPixelProfileState::Active(profile),
        9,
        SensorGeometry::new(profile.mask.sensor_width, profile.mask.sensor_height).unwrap(),
        NativeHotPixelStatus::RejectedNotIdle,
    )
    .unwrap();
    let decoded = capture_protocol_core::decode_hot_pixel_baseline_report(
        &hot_pixel_report_packet(&rejected).unwrap(),
    )
    .unwrap();
    assert_eq!(
        decoded.status,
        wire::HotPixelBaselineStatus::RejectedNotIdle
    );
    assert_eq!(decoded.generation, 9);
    assert_eq!(decoded.pixel_mask, vec![0; profile.mask.word_count]);
}

#[test]
fn rejected_recording_start_preserves_stream_state_and_creates_no_file() {
    for requires_reopen in [true, false] {
        let scratch = ScratchDirectory::new();
        let path = scratch.path().join("unopened.mcap");
        let queue = RecorderQueue::new();
        let stats = Arc::new(Mutex::new(StreamStats::default()));
        {
            let mut stats = stats.lock().unwrap();
            stats.acquisition.sensor_clock_us = 987_654;
            stats.acquisition.total_events = 345;
            stats.preview.sequence = 17;
            stats.preview.accumulation_ms = 50;
            stats.visualization.phase = wire::VisualizationPhase::Connected;
            stats.visualization.sampled_events = 32;
            stats.recording = recording_with_lifecycle(RecordingLifecycle::Completed);
            stats.recording.derived.events_written = 200;
        }
        let bus = Arc::new(OutputBus::default());
        bus.publish_frame(vec![1, 2, 3]);
        let preview_slot = LatestSlot::new();
        let before_slot = preview_slot.counters();
        let mut preview_settings = PreviewSettings {
            accumulation_ms: 50,
            target_fps: 120,
            paused: false,
            generation: 8,
            display_mode: wire::DisplayMode::Manual,
            display_preset: wire::DisplayPreset::Balanced,
        };
        let mut configuration = configuration_state_fixture();
        if !requires_reopen {
            configuration.apply_status = wire::ApplyStatus::DriverCallReturned;
        }
        let original_configuration = configuration.clone();
        let mut configuration = CameraConfigurationState::Available(configuration);
        let info = NativeDeviceInfo {
            name: "synthetic-recording-start".into(),
            serial: "recording-start-test".into(),
            width: 1280,
            height: 720,
        };
        let mut recording = RecordingRuntime::default();
        RecordingStart {
            queue: &queue,
            camera: RecordingCamera::Unavailable,
            info: &info,
            pending_sensor: &SensorCall::Idle,
            pending_display: false,
            configuration: &mut configuration,
            capabilities_packet: None,
            requires_reopen,
            recording: &mut recording,
            preview_settings: &mut preview_settings,
            preview_slot: &preview_slot,
            stats: &stats,
            bus: &bus,
            hot_pixel: NO_HOT_PIXEL_EVIDENCE,
        }
        .submit(&path, 80)
        .unwrap();

        assert!(!path.exists());
        assert!(queue.state.lock().expect("recorder queue state lock").core.is_empty());
        assert!(!queue.has_pending_control_operations());
        assert!(!recording.is_requested());
        assert!(!recording.raw_is_active());
        assert!(!recording.raw_is_finalizing());
        assert_eq!(configuration.state(), Some(&original_configuration));
        assert_eq!(preview_slot.counters(), before_slot);
        assert_eq!(preview_settings.accumulation_ms, 50);
        assert_eq!(preview_settings.generation, 8);
        assert!(!preview_settings.paused);
        let snapshot = stats.lock().unwrap();
        assert_eq!(snapshot.acquisition.sensor_clock_us, 987_654);
        assert_eq!(snapshot.acquisition.total_events, 345);
        assert_eq!(snapshot.preview.sequence, 17);
        assert_eq!(
            snapshot.visualization.phase,
            wire::VisualizationPhase::Connected
        );
        assert_eq!(snapshot.visualization.sampled_events, 32);
        let cause = match snapshot.recording.failure.as_ref() {
            Some(RecordingLifecycleError::StartRejected(failure)) => failure.cause(),
            _ => None,
        };
        let cause_matches = if requires_reopen {
            matches!(
                cause,
                Some(RecordingStartFailureCause::Configuration { source })
                    if matches!(&**source, RecordingConfigurationError::ReopenRequired)
            )
        } else {
            matches!(
                cause,
                Some(RecordingStartFailureCause::Configuration { source })
                    if matches!(
                        &**source,
                        RecordingConfigurationError::UnappliedConfiguration
                    )
            )
        };
        assert!(cause_matches);
        assert_eq!(snapshot.recording.phase(), wire::RecordingPhase::Idle);
        assert!(!recording_freezes_sensor_configuration(
            false,
            snapshot.recording.phase()
        ));
        let packet = diagnostics_packet(&snapshot, 0, 1, 1).unwrap();
        let recording = packet_envelope(&packet)
            .payload_as_diagnostics()
            .unwrap()
            .recording()
            .unwrap();
        assert_eq!(recording.path(), path.to_str());
        assert!(recording.error().is_some());
        assert!(!recording.finalized());
        assert_eq!(
            recording
                .derived_mcap()
                .map_or(0, |derived| derived.events_written()),
            0
        );
        assert_eq!(
            recording
                .derived_mcap()
                .map_or(0, |derived| derived.bytes_written()),
            0
        );
        drop(snapshot);
        let error_packet = next_packet(&bus);
        assert_eq!(
            packet_envelope(&error_packet)
                .payload_as_session_error()
                .unwrap()
                .category(),
            Some("recording_start")
        );
        assert!(
            matches!(bus.wait_next(), Some(OutputItem::Packet(frame)) if frame == vec![1, 2, 3])
        );
        assert!(matches!(bus.wait_next(), Some(OutputItem::Diagnostics(_))));
    }
}

#[test]
fn configuration_reconcile_output_failure_preserves_typed_source_chain() {
    let owner = pending_configuration_fixture();
    let ticket = owner.ticket;
    let mut pending = SensorCall::Pending(owner);
    let mut current = CameraConfigurationState::Unavailable;
    let bus = OutputBus::default();
    bus.close();
    let error = reconcile_configuration_submission_result(
        Ok(Some(NativeConfigurationSubmission {
            ticket,
            status: NativeConfigurationCallStatus::DriverCallReturned,
        })),
        false,
        &mut pending,
        &mut current,
        &bus,
    )
    .expect_err("closed output must reject configuration state publication");
    assert!(matches!(
        &error,
        ConfigurationReconcileError::Output {
            source: OutputError::Publish {
                operation: OutputOperation::PublishConfigurationState,
                source: native_acquisition::OutputPublishError::Closed,
            }
        }
    ));
    let output_source = std::error::Error::source(&error)
        .and_then(|source| source.downcast_ref::<OutputError>());
    assert!(matches!(
        output_source,
        Some(OutputError::Publish {
            operation: OutputOperation::PublishConfigurationState,
            source: native_acquisition::OutputPublishError::Closed,
        })
    ));
    let publish_source = output_source
        .and_then(|source| std::error::Error::source(source))
        .and_then(|source| source.downcast_ref::<native_acquisition::OutputPublishError>());
    assert!(matches!(
        publish_source,
        Some(native_acquisition::OutputPublishError::Closed)
    ));
    let worker_failure: NativeWorkerFailure = error.into();
    assert_eq!(
        worker_failure.category(),
        crate::diagnostic_category::DiagnosticCategory::CameraConfiguration
    );
    assert!(matches!(
        std::error::Error::source(&worker_failure)
            .and_then(|source| source.downcast_ref::<ConfigurationReconcileError>()),
        Some(ConfigurationReconcileError::Output { .. })
    ));
    assert_eq!(bus.lifecycle(), QueueLifecycle::Closed);
}

#[test]
fn rejected_recording_start_reports_typed_output_failure() {
    let stats = Mutex::new(StreamStats::default());
    let queue = RecorderQueue::new();
    let bus = OutputBus::default();
    bus.close();
    let error = reject_recording_start(
        &stats,
        &queue,
        &bus,
        Path::new("rejected.mcap"),
        false,
        &RecordingStartFailure::new(
            RecordingStartFailureKind::CaptureAdmission,
            "start rejected",
        ),
    )
    .expect_err("closed output rejects the recording-start rejection packet");
    assert!(matches!(
        &error,
        OutputError::Publish {
            operation: OutputOperation::PublishError,
            source: native_acquisition::OutputPublishError::Closed,
        }
    ));
    let failure = RecordingStartFailure::from_output(
        RecordingStartFailureKind::CaptureAdmission,
        error.clone(),
    );
    assert!(matches!(
        failure.cause(),
        Some(RecordingStartFailureCause::Output { source })
            if matches!(
                &**source,
                OutputError::Publish {
                    operation: OutputOperation::PublishError,
                    source: native_acquisition::OutputPublishError::Closed,
                }
            )
    ));
    assert!(matches!(
        std::error::Error::source(&failure)
            .and_then(|source| source.downcast_ref::<RecordingStartFailureCause>()),
        Some(RecordingStartFailureCause::Output { .. })
    ));
    assert!(matches!(
        bus.output_failure(),
        Some(OutputFailure::Report {
            category: crate::diagnostic_category::DiagnosticCategory::RecordingStart,
            ..
        })
    ));
}

#[test]
fn rejected_start_does_not_replace_an_active_or_failed_recording() {
    for lifecycle in [
        RecordingLifecycle::Recording,
        RecordingLifecycle::Failed {
            outcome: wire::RecordingOutcome::FailedIncomplete,
        },
    ] {
        let stats = Mutex::new(StreamStats::default());
        {
            let mut stats = stats.lock().unwrap();
            stats.recording = recording_with_lifecycle(lifecycle);
            stats.recording.path = Some("existing.mcap".into());
            stats.recording.derived.events_written = 19;
            stats.recording.failure = Some(RecordingLifecycleError::DerivedOutput(
                DerivedOutputFailure::other("original recording status"),
            ));
        }
        reject_recording_start(
            &stats,
            &RecorderQueue::new(),
            &OutputBus::default(),
            Path::new("rejected.mcap"),
            false,
            &RecordingStartFailure::new(
                RecordingStartFailureKind::CaptureAdmission,
                "start rejected",
            ),
        )
        .unwrap();
        let stats = stats.lock().unwrap();
        assert_eq!(stats.recording.phase(), lifecycle.phase());
        assert_eq!(stats.recording.path.as_deref(), Some("existing.mcap"));
        assert_eq!(stats.recording.derived.events_written, 19);
        assert_eq!(
            stats
                .recording
                .failure
                .as_ref()
                .map(RecordingLifecycleError::message),
            Some("original recording status")
        );
    }
}

#[test]
fn recording_start_queues_starting_snapshot_and_keeps_live_state_on_rejection() {
    let path = PathBuf::from("requested/output/recording.mcap");
    let state = configuration_state_fixture();
    let original = state.clone();
    let capabilities =
        configuration::evk4_device_capabilities("0.18.2", None).expect("build EVK4 snapshot");
    let capabilities_packet =
        device_capabilities_packet(&capabilities).expect("encode EVK4 capabilities snapshot");
    let accepted = RecorderQueue::new();
    let mut context = recording_context::RecordingContext {
        intent: recording_context::RecordingIntent::ResearchDeclared,
        loading_mode: recording_context::LoadingMode::Shear,
        skin_sample: recording_context::ContextValue::Known("frozen sample".into()),
        ..Default::default()
    };
    let expected_context = context.clone();

    queue_recording_start_with_context(
        &accepted,
        &path,
        &SensorCall::Idle,
        Some(&state),
        Some(&capabilities_packet),
        false,
        &context,
    )
    .expect("recording start admitted");
    context.skin_sample = recording_context::ContextValue::Known("later edit".into());
    assert_eq!(state, original);

    let queued_configuration = match accepted.wait_pop() {
        Some(RecorderItem::Input(RecorderInput::Start(queued_path, configuration))) => {
            assert_eq!(queued_path, path);
            configuration
        }
        _ => panic!("recording start was not admitted to the production recorder queue"),
    };
    let metadata: BTreeMap<_, _> = queued_configuration.metadata.iter().cloned().collect();
    assert_eq!(
        queued_configuration.recording_context().unwrap(),
        expected_context
    );
    assert_ne!(queued_configuration.recording_context().unwrap(), context);
    assert_eq!(metadata["configuration_recording_phase"], "STARTING");
    assert_eq!(metadata["configuration_session_generation"], "73");
    assert_eq!(metadata["configuration_request_id"], "1");
    assert_eq!(metadata["configuration_apply_status"], "APPLIED_UNVERIFIED");
    assert_eq!(
        metadata["configuration_sensor_policy"],
        "FREEZE_DURING_RECORDING"
    );
    assert_eq!(metadata["configuration_acknowledged_request_id"], "1");
    assert_eq!(
        metadata["configuration_acknowledged_application_status"],
        "available"
    );
    assert_eq!(
        metadata["configuration_current_origin"],
        "APPLICATION_SHADOW"
    );
    assert_eq!(
        metadata["configuration_applied_origin"],
        "APPLICATION_SHADOW"
    );
    assert_eq!(metadata["configuration_readback_mode"], "UNAVAILABLE");
    assert_eq!(metadata["device_capabilities_status"], "available");
    assert_eq!(
        metadata["device_capabilities_sha256"],
        sha256_hex(&capabilities_packet)
    );
    assert_eq!(
        metadata["device_capabilities_missing_reason"],
        "not_applicable"
    );
    assert_eq!(queued_configuration.attachments.len(), 2);
    assert!(
        recorder_start_retained_bytes(&path, &queued_configuration)
            <= RECORDER_START_CONFIGURATION_BYTES_LIMIT
    );

    let packet = queued_configuration
        .attachments
        .iter()
        .find(|(name, _, _)| name == "configuration-state.pcapmsg")
        .map(|(_, _, packet)| packet)
        .expect("queued configuration-state attachment");
    assert_eq!(
        configuration::decode_configuration_state(
            packet,
            Some(state.session_generation),
            Some(state.request_id),
            None,
        ),
        Err(configuration::ConfigurationError::InvalidRequestId)
    );
    let decoded = configuration::decode_configuration_state(
        packet,
        Some(state.session_generation),
        None,
        None,
    )
    .expect("decode queued recording-start snapshot");
    let mut expected = state.clone();
    expected.recording.phase = wire::RecordingPhase::Starting;
    expected.recording.output_path = Some(path.to_str().unwrap().to_owned());
    assert_eq!(decoded, expected);

    let capability_packet = queued_configuration
        .attachments
        .iter()
        .find(|(name, _, _)| name == "device-capabilities.pcapmsg")
        .map(|(_, _, packet)| packet)
        .expect("queued device-capabilities attachment");
    assert_eq!(
        configuration::decode_device_capabilities(capability_packet)
            .expect("decode queued device-capabilities snapshot"),
        capabilities
    );
    assert_eq!(state, original);

    let rejected = RecorderQueue::new();
    for _ in 0..RECORDER_QUEUE_CONTROL_LIMIT {
        rejected
            .push_control(RecorderInput::Stop)
            .expect("fill bounded recorder control queue");
    }
    let error = queue_recording_start_typed(
        &rejected,
        &path,
        &SensorCall::Idle,
        Some(&state),
        Some(&capabilities_packet),
        false,
    )
    .expect_err("full recorder queue rejects start admission");
    assert!(matches!(
        &error,
        RecordingStartQueueError::Queue {
            source: native_acquisition::QueueError::ControlCapacityFull
        }
    ));
    assert!(error.to_string().contains("queue is full"));
    assert_eq!(state, original);
    let mut rejected_queue = rejected.state.lock().expect("recorder queue state lock");
    assert_eq!(rejected_queue.core.len(), RECORDER_QUEUE_CONTROL_LIMIT);
    while let Some(RecorderInput::Stop) = rejected_queue.core.pop() {}
    assert!(rejected_queue.core.is_empty());
}

#[test]
fn reopen_admission_blocks_active_recording_and_pending_recorder_controls() {
    assert!(
        camera_reopen_block_reason(false, true, false, wire::RecordingPhase::Idle).is_some()
    );
    assert!(
        camera_reopen_block_reason(false, false, false, wire::RecordingPhase::Recording)
            .is_some()
    );
    assert!(
        camera_reopen_block_reason(false, false, true, wire::RecordingPhase::Idle).is_some()
    );
    assert!(
        camera_reopen_block_reason(true, false, false, wire::RecordingPhase::Idle).is_some()
    );
    assert_eq!(
        camera_reopen_block_reason(false, false, false, wire::RecordingPhase::Idle),
        None
    );
}

#[test]
fn ready_and_terminal_packets_use_the_production_v1_envelope() {
    let info = NativeDeviceInfo {
        name: "EVK fixture descriptor".into(),
        serial: "fixture-serial".into(),
        width: 640,
        height: 480,
    };
    let ready = ready_packet(&info, 17).unwrap();
    let envelope = packet_envelope(&ready);
    assert_eq!(envelope.version(), 1);
    assert_eq!(envelope.payload_type(), wire::Payload::SessionReady);
    assert!(flatbuffers::buffer_has_identifier(&ready, "PCAP", true));
    let finished = finished_packet(12, 0.5, None).unwrap();
    let envelope = packet_envelope(&finished);
    assert_eq!(envelope.version(), 1);
    assert_eq!(envelope.payload_type(), wire::Payload::SessionFinished);
    assert!(flatbuffers::buffer_has_identifier(&finished, "PCAP", true));
}

#[test]
fn latest_frame_output_is_coalesced_before_terminal_completion() {
    let bus = OutputBus::default();
    assert!(!bus.publish_frame(vec![1]));
    assert!(bus.publish_frame(vec![2]));
    bus.publish_terminal(finished_packet(0, 0.0, None).unwrap()).unwrap();
    assert!(matches!(bus.wait_next(), Some(OutputItem::Packet(_))));
    assert!(bus.wait_next().is_none());
}

#[test]
fn recorder_queue_rejects_batches_after_close_and_bounds_control_count() {
    let queue = RecorderQueue::new();
    for _ in 0..64 {
        queue.push_control(RecorderInput::Stop).unwrap();
    }
    let full_error = queue
        .push_control(RecorderInput::Stop)
        .expect_err("full recorder control queue rejects stop");
    assert_eq!(full_error, native_acquisition::QueueError::ControlCapacityFull);
    assert!(full_error.to_string().contains("control queue is full"));
    queue.close();
    let closed_error = queue
        .push_control(RecorderInput::Shutdown)
        .expect_err("closed recorder queue rejects shutdown");
    assert_eq!(closed_error, native_acquisition::QueueError::Closed);
    assert!(closed_error.to_string().contains("closed"));
}

#[test]
fn recorder_queue_raw_fatal_failure_latches_the_first_cause_until_consumed() {
    let queue = RecorderQueue::new();
    queue.request_raw_fatal_failure("piezo spool could not open".into());
    queue.request_raw_fatal_failure("later duplicate failure".into());
    assert_eq!(
        queue.take_raw_fatal_failure().as_deref(),
        Some("piezo spool could not open")
    );
    assert_eq!(queue.take_raw_fatal_failure(), None);
}

#[test]
fn recorder_queue_raw_piezo_lane_is_bounded_and_survives_derived_failure() {
    let queue = RecorderQueue::new();
    let epoch = native_camera::NativeRawRecordingEpoch::from_sequence(1);
    let over_budget = Arc::new(PiezoBatch {
        samples: Vec::with_capacity(
            RAW_PIEZO_PENDING_BYTES_LIMIT / std::mem::size_of::<PiezoSample>() + 1,
        ),
    });
    let error = queue
        .push_raw_piezo(epoch, over_budget)
        .expect_err("raw piezo pending bytes are bounded");
    assert!(matches!(
        &error,
        native_acquisition::QueueError::RawPiezoBytesExceeded { .. }
    ));
    assert!(error.to_string().contains("raw piezo spool"));
    assert_eq!(queue.pending_bytes(), 0);
    let (failure, report) = queue.latch_failure("derived admission failed".into());
    assert!(report);
    assert_eq!(failure, "derived admission failed");
    let batch = Arc::new(PiezoBatch {
        samples: vec![PiezoSample {
            device_us: 500,
            raw: 1_000,
            host_mono_ns: 1_000_000,
        }],
    });
    queue.push_raw_piezo(epoch, Arc::clone(&batch)).unwrap();
    let Some(RecorderItem::Input(RecorderInput::RawPiezo {
        epoch: queued_epoch,
        batch: queued,
    })) = queue.wait_pop()
    else {
        panic!("raw piezo must remain admissible after derived queue failure");
    };
    assert_eq!(queued_epoch, epoch);
    assert!(Arc::ptr_eq(&queued, &batch));
    let bytes = queued
        .retained_bytes()
        .saturating_add(RECORDING_BATCH_HANDOFF_OVERHEAD);
    drop(queued);
    queue.complete_raw_piezo_operation(bytes);
    assert_eq!(queue.pending_bytes(), 0);
    assert_eq!(
        queue.admission_failure().as_deref(),
        Some("derived admission failed")
    );
}

#[test]
fn many_tiny_batches_do_not_consume_terminal_control_capacity() {
    let queue = RecorderQueue::new();
    let mut expected_bytes = 0;
    for t_us in 0..256 {
        let batch = Arc::new(NativeBatch {
            events: vec![native_stream_types::NativeEvent {
                t_us,
                x: 0,
                y: 0,
                on: t_us % 2 == 0,
            }],
            triggers: Vec::new(),
            sensor_clock_us: t_us,
            received_at: Instant::now(),
            health: None,
        });
        expected_bytes += batch.retained_bytes() + RECORDING_BATCH_HANDOFF_OVERHEAD;
        queue.push_batch(batch).unwrap();
    }
    assert_eq!(queue.pending_bytes(), expected_bytes);
    assert!(expected_bytes < RECORDING_PENDING_BYTES_LIMIT);
    assert!(queue.admission_failure().is_none());
    queue.push_control(RecorderInput::Stop).unwrap();
    queue.push_control(RecorderInput::Shutdown).unwrap();
    for t_us in 0..256 {
        let Some(RecorderItem::Input(RecorderInput::Batch(batch))) = queue.wait_pop() else {
            panic!("admitted batch is missing");
        };
        assert_eq!(batch.sensor_clock_us, t_us);
        let bytes = batch.retained_bytes() + RECORDING_BATCH_HANDOFF_OVERHEAD;
        drop(batch);
        queue.complete_batch_operation(bytes);
    }
    assert_eq!(queue.pending_bytes(), 0);
    assert!(matches!(
        queue.wait_pop(),
        Some(RecorderItem::Input(RecorderInput::Stop))
    ));
    assert!(matches!(
        queue.wait_pop(),
        Some(RecorderItem::Input(RecorderInput::Shutdown))
    ));
}

#[test]
fn bridge_reserves_one_start_through_clone_and_active_recording() {
    let scratch = ScratchDirectory::new();
    let queue = RecorderQueue::new();
    let first = scratch.path().join("first.mcap");
    let second = scratch.path().join("second.mcap");
    queue
        .push_control(unavailable_recording_start(first))
        .unwrap();
    let reserved = queue
        .state
        .lock()
        .expect("recorder queue state lock")
        .core
        .queued_configuration_bytes();
    assert!(reserved > 0);
    assert!(
        queue
            .push_control(unavailable_recording_start(second.clone()))
            .is_err()
    );
    let Some(RecorderItem::Input(RecorderInput::Start(path, configuration))) = queue.wait_pop()
    else {
        panic!("missing start");
    };
    assert_eq!(
        queue
            .state
            .lock()
            .expect("recorder queue state lock")
            .core
            .queued_configuration_bytes(),
        reserved
    );
    assert!(
        queue
            .push_control(unavailable_recording_start(second.clone()))
            .is_err()
    );
    drop(configuration);
    drop(path);
    queue.complete_start_operation(true);
    assert_eq!(
        queue
            .state
            .lock()
            .expect("recorder queue state lock")
            .core
            .queued_configuration_bytes(),
        0
    );
    assert!(
        queue
            .push_control(unavailable_recording_start(second.clone()))
            .is_err()
    );
    queue.release_recording_start();
    queue
        .push_control(unavailable_recording_start(second))
        .unwrap();
}

#[test]
fn bridge_accounts_inflight_batches_and_retained_capacity_without_queue_growth() {
    let queue = RecorderQueue::new();
    let info = NativeDeviceInfo {
        name: "synthetic".into(),
        serial: "no-camera".into(),
        width: 1,
        height: 1,
    };
    let reserve = queue.external_reserve_bytes(&info);
    let capacity = queue.state.lock().expect("recorder queue state lock").core.capacity();
    let mut admitted = 0;
    loop {
        let batch = Arc::new(NativeBatch {
            events: Vec::new(),
            triggers: Vec::new(),
            sensor_clock_us: admitted,
            received_at: Instant::now(),
            health: None,
        });
        if queue.push_batch(batch).is_err() {
            break;
        }
        admitted += 1;
    }
    assert!(admitted > 1000);
    for _ in 0..admitted {
        let bytes_before_pop = queue.pending_bytes();
        let Some(RecorderItem::Input(RecorderInput::Batch(batch))) = queue.wait_pop() else {
            panic!("accepted batch missing");
        };
        let bytes = batch.retained_bytes() + RECORDING_BATCH_HANDOFF_OVERHEAD;
        assert_eq!(queue.pending_bytes(), bytes_before_pop);
        drop(batch);
        queue.complete_batch_operation(bytes);
        assert_eq!(queue.pending_bytes(), bytes_before_pop - bytes);
    }
    assert_eq!(queue.pending_bytes(), 0);
    for _ in 0..RECORDER_QUEUE_CONTROL_LIMIT {
        queue.push_control(RecorderInput::Stop).unwrap();
    }
    queue.close_for_shutdown(Some("synthetic queue teardown".into()));
    assert_eq!(
        queue.state.lock().expect("recorder queue state lock").core.capacity(),
        capacity
    );
    while let Some(RecorderItem::Input(_)) = queue.wait_pop() {
        queue.complete_control_operation();
    }
    assert_eq!(
        queue.state.lock().expect("recorder queue state lock").core.capacity(),
        capacity
    );
    assert_eq!(queue.external_reserve_bytes(&info), reserve);
    assert!(reserve < MAX_NATIVE_RECORDING_BYTES);
}

#[test]
fn bridge_start_capacity_limit_rejects_before_file_creation() {
    let scratch = ScratchDirectory::new();
    let queue = RecorderQueue::new();
    let path = scratch.path().join("not-created.mcap");
    let mut configuration = NativeRecordingConfiguration::default();
    configuration.attachments.push((
        "synthetic".into(),
        "application/octet-stream".into(),
        Vec::with_capacity(RECORDER_START_CONFIGURATION_BYTES_LIMIT),
    ));
    let budget_error = queue
        .push_control(RecorderInput::Start(path.clone(), configuration))
        .expect_err("recorder start over configuration budget is rejected");
    assert_eq!(
        budget_error,
        native_acquisition::QueueError::StartConfigurationExceeded
    );
    assert!(budget_error.to_string().contains("budget"));
    assert!(!path.exists());
    assert!(
        !queue
            .state
            .lock()
            .expect("recorder queue state lock")
            .core
            .recording_start_reserved()
    );
    assert_eq!(
        queue
            .state
            .lock()
            .expect("recorder queue state lock")
            .core
            .queued_configuration_bytes(),
        0
    );
}

#[test]
fn pending_recording_control_stays_guarded_until_flush_completion() {
    let queue = RecorderQueue::new();
    queue
        .push_control(RecorderInput::Stop)
        .expect("queue recording stop");
    assert!(queue.has_pending_control_operations());
    assert!(matches!(
        queue.wait_pop(),
        Some(RecorderItem::Input(RecorderInput::Stop))
    ));
    assert!(queue.has_pending_control_operations());
    queue.complete_control_operation();
    assert!(!queue.has_pending_control_operations());
}

#[test]
fn pending_start_and_queue_overflow_abort_without_successful_finalization() {
    let scratch = ScratchDirectory::new();
    let path = scratch.path().join("overflow-synthetic-fixture.mcap");
    let queue = Arc::new(RecorderQueue::new());
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = Arc::new(OutputBus::default());
    queue
        .push_control(unavailable_recording_start(path.clone()))
        .expect("queue recording start before recorder worker");
    queue
        .push_batch(oversized_for_queue_batch(100))
        .expect("queue first synthetic batch");
    queue
        .push_batch(oversized_for_queue_batch(200))
        .expect("queue second synthetic batch");
    queue
        .push_control(RecorderInput::Stop)
        .expect("queue stop before overflow becomes visible");
    queue
        .push_control(RecorderInput::Shutdown)
        .expect("queue shutdown before overflow becomes visible");
    let overflow = queue
        .push_batch(oversized_for_queue_batch(300))
        .expect_err("bounded queue rejects a batch beyond its byte budget");
    assert!(matches!(
        &overflow,
        native_acquisition::QueueError::PendingBytesExceeded { .. }
    ));
    assert!(overflow.to_string().contains("budget"));
    let first_failure = queue
        .take_unreported_failure()
        .expect("first overflow diagnostic is available");
    assert_eq!(first_failure, overflow);
    let first_failure_message = first_failure.to_string();
    bus.publish_recording_failure(
        crate::diagnostic_category::DiagnosticCategory::RecordingOverflow,
        &first_failure_message,
    )
    .unwrap();
    assert!(queue.take_unreported_failure().is_none());
    assert!(
        queue
            .push_control(unavailable_recording_start(
                scratch.path().join("retry.mcap")
            ))
            .is_err()
    );

    let info = NativeDeviceInfo {
        name: "synthetic-labeled-fixture".into(),
        serial: "recorder-overflow-test".into(),
        width: 32,
        height: 24,
    };
    recorder_worker(
        info,
        Arc::clone(&queue),
        Arc::clone(&stats),
        Arc::clone(&bus),
    );

    let recording = stats
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .recording
        .clone();
    assert_eq!(recording.phase(), wire::RecordingPhase::Failed);
    assert!(!recording.finalized());
    assert!(
        recording
            .error_text()
            .as_deref()
            .is_some_and(|message| message.contains("budget"))
    );
    assert!(
        std::fs::metadata(&path)
            .expect("real native MCAP was created")
            .len()
            > 0
    );

    bus.close();
    let mut saw_overflow_error = false;
    let mut recording_error_count = 0;
    let mut saw_failed_diagnostics = false;
    let mut saw_completed_diagnostics = false;
    while let Some(item) = bus.wait_next() {
        match item {
            OutputItem::Packet(packet) => {
                let envelope = packet_envelope(&packet);
                if envelope.payload_type() == wire::Payload::SessionError {
                    let error = envelope
                        .payload_as_session_error()
                        .expect("session error payload");
                    if error
                        .category()
                        .is_some_and(|category| category.starts_with("recording_"))
                    {
                        recording_error_count += 1;
                    }
                    saw_overflow_error |= error.category() == Some("recording_overflow");
                }
            }
            OutputItem::Diagnostics(ticket) => {
                let packet = {
                    let snapshot = stats
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    diagnostics_packet(&snapshot, queue.pending_bytes(), 1, 1).unwrap()
                };
                bus.complete_diagnostics(ticket);
                let diagnostics = packet_envelope(&packet)
                    .payload_as_diagnostics()
                    .expect("diagnostics payload");
                let recording = diagnostics.recording().expect("recording diagnostics");
                saw_failed_diagnostics |=
                    recording.phase() == wire::RecordingPhase::Failed && !recording.finalized();
                saw_completed_diagnostics |=
                    recording.phase() == wire::RecordingPhase::Completed;
            }
        }
    }
    assert!(saw_overflow_error);
    assert_eq!(recording_error_count, 1);
    assert!(saw_failed_diagnostics);
    assert!(!saw_completed_diagnostics);
}

#[test]
fn failed_start_rejects_batches_and_retry_with_a_saturated_output_queue() {
    let scratch = ScratchDirectory::new();
    let path = scratch.path().join("missing-parent/recording.mcap");
    let queued_retry = scratch.path().join("queued-retry.mcap");
    let info = NativeDeviceInfo {
        name: "synthetic-labeled-fixture".into(),
        serial: "failed-start-regression".into(),
        width: 32,
        height: 24,
    };
    let queue = Arc::new(RecorderQueue::new());
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = Arc::new(OutputBus::default());
    for _ in 0..OUTPUT_CONTROL_LIMIT {
        bus.publish_critical(ready_packet(&info, 0).unwrap()).unwrap();
    }
    queue
        .push_control(unavailable_recording_start(path.clone()))
        .unwrap();
    let pending_error = queue
        .push_control(unavailable_recording_start(queued_retry.clone()))
        .expect_err("duplicate recording start is rejected");
    assert_eq!(
        pending_error,
        native_acquisition::QueueError::StartAlreadyReserved
    );
    assert!(
        pending_error
            .to_string()
            .contains("already pending or active")
    );
    queue.push_control(RecorderInput::Stop).unwrap();
    queue.push_control(RecorderInput::Shutdown).unwrap();
    recorder_worker(
        info,
        Arc::clone(&queue),
        Arc::clone(&stats),
        Arc::clone(&bus),
    );

    let failure = queue
        .admission_failure()
        .expect("failed start blocks admission");
    assert!(failure.contains("could not start native recording"));
    let admission_error = queue
        .push_batch(oversized_for_queue_batch(1))
        .expect_err("reported admission failure rejects batch");
    assert!(matches!(
        &admission_error,
        native_acquisition::QueueError::ReportedFailure { message } if message == &failure
    ));
    assert_eq!(admission_error.to_string(), failure);
    assert!(
        queue
            .push_control(unavailable_recording_start(path.clone()))
            .is_err()
    );
    assert_eq!(queue.pending_bytes(), 0);
    assert!(!queue.has_pending_control_operations());
    assert!(!path.exists());
    assert!(!queued_retry.exists());
    let recording = stats.lock().unwrap().recording.clone();
    assert_eq!(recording.phase(), wire::RecordingPhase::Failed);
    assert_eq!(
        recording.outcome(),
        wire::RecordingOutcome::AbortedIncomplete
    );
    assert!(!recording.finalized());
    assert_eq!(recording.error_text().as_deref(), Some(failure.as_str()));

    let packet = next_packet(&bus);
    let envelope = packet_envelope(&packet);
    let error = envelope
        .payload_as_session_error()
        .expect("reserved failure packet");
    assert_eq!(error.category(), Some("recording_start"));
    assert_eq!(error.message(), Some(failure.as_str()));
    bus.publish_recording_failure(
        crate::diagnostic_category::DiagnosticCategory::RecordingSubmit,
        "duplicate failure",
    )
    .unwrap();
    assert!(bus.publish_terminal(finished_packet(0, 0.0, None).unwrap()).is_ok());
    bus.close();
    let mut ordinary_packets = 0;
    let mut terminal_packets = 0;
    while let Some(item) = bus.wait_next() {
        if let OutputItem::Packet(packet) = item {
            match packet_envelope(&packet).payload_type() {
                wire::Payload::SessionReady => ordinary_packets += 1,
                wire::Payload::SessionFinished => terminal_packets += 1,
                other => panic!("unexpected output packet {other:?}"),
            }
        }
    }
    assert_eq!(ordinary_packets, OUTPUT_CONTROL_LIMIT);
    assert_eq!(terminal_packets, 1);
}
