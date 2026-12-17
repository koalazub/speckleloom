#[test]
fn camera_wake_and_terminal_bridge_preserves_exact_mcap_payloads_and_failure() {
    use native_stream_types::{NativeEvent, NativeTrigger};

    for failure in [
        None,
        Some(NativeAcquisitionError::TransportOverflow),
        Some(NativeAcquisitionError::PacketUnaligned { length: 3 }),
    ] {
        let scratch = ScratchDirectory::new();
        let path = scratch.path().join("camera-outcomes-synthetic.mcap");
        let queue = Arc::new(RecorderQueue::new());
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
        queue
            .push_control(RecorderInput::Start(
                path.clone(),
                NativeRecordingConfiguration {
                    attachments: Vec::new(),
                    metadata: vec![(
                        native_recording::SOURCE_KIND_METADATA_KEY.into(),
                        "synthetic".into(),
                    )],
                },
            ))
            .unwrap();
        let mut recording_runtime = RecordingRuntime::default();
        recording_runtime.activate_request();
        let mut last_diagnostic_clock_us = 0;
        let mut hot_pixel = HotPixelRuntime::new(capture_protocol_core::HotPixelProfileState::Active(
            native_stream_types::EVK4_HOT_PIXEL_PROFILE,
        ))
        .unwrap();
        let mut router = crate::acquisition::CameraReadPipeline {
            stats: &stats,
            bus: &bus,
            preview_slot: &preview_slot,
            preview_settings: &settings,
            rerun: None,
            recorder_queue: &queue,
            recording: &mut recording_runtime,
            last_diagnostic_clock_us: &mut last_diagnostic_clock_us,
            hot_pixel: &mut hot_pixel,
        };
        for batch in [
            NativeBatch {
                events: vec![NativeEvent {
                    t_us: 100,
                    x: 1279,
                    y: 719,
                    on: true,
                }],
                triggers: vec![NativeTrigger {
                    t_us: 101,
                    id: 3,
                    rising: false,
                }],
                sensor_clock_us: 101,
                received_at: Instant::now(),
                health: None,
            },
            NativeBatch {
                events: vec![
                    NativeEvent {
                        t_us: u64::from(u32::MAX) + 103,
                        x: 17,
                        y: 23,
                        on: false,
                    },
                    NativeEvent {
                        t_us: u64::MAX - 2,
                        x: 1278,
                        y: 718,
                        on: true,
                    },
                ],
                triggers: vec![NativeTrigger {
                    t_us: u64::MAX - 1,
                    id: 7,
                    rising: true,
                }],
                sensor_clock_us: u64::MAX - 1,
                received_at: Instant::now(),
                health: None,
            },
        ] {
            assert_eq!(
                router.route(Ok(NativeCameraRead::Wake)).unwrap(),
                CameraReadProgress::Continue
            );
            assert_eq!(
                router
                    .route(Ok(NativeCameraRead::Batch(Arc::new(batch))))
                    .unwrap(),
                CameraReadProgress::Continue
            );
        }
        assert_eq!(
            router.route(Ok(NativeCameraRead::Wake)).unwrap(),
            CameraReadProgress::Continue
        );
        let (terminal_error, terminal_category) = match &failure {
            Some(error) => {
                let observed = router.route(Err(error.clone())).unwrap_err();
                assert_eq!(observed.category, crate::acquisition::acquisition_category(error));
                assert_eq!(observed.message, format!("camera read failed: {error}"));
                (Some(observed.message), Some(observed.category))
            }
            None => {
                assert_eq!(
                    router.route(Ok(NativeCameraRead::Finished)).unwrap(),
                    CameraReadProgress::Finished
                );
                (None, None)
            }
        };
        assert_eq!(
            terminal_category,
            failure
                .as_ref()
                .map(crate::acquisition::acquisition_category)
        );
        assert!(recording_runtime.is_requested());
        assert_eq!(stats.lock().unwrap().acquisition.total_events, 3);
        let recording = {
            let queue = Arc::clone(&queue);
            let stats = Arc::clone(&stats);
            let bus = Arc::clone(&bus);
            thread::spawn(move || {
                recorder_worker(
                    NativeDeviceInfo {
                        name: "synthetic-camera-outcomes".into(),
                        serial: "no-camera".into(),
                        width: 1280,
                        height: 720,
                    },
                    queue,
                    stats,
                    bus,
                )
            })
        };
        let mut workers = CaptureWorkers {
            preview_input: preview_slot,
            recording_input: Arc::clone(&queue),
            preview: None,
            recording: Some(recording),
        };
        workers.finish(terminal_error.clone()).unwrap();
        let recording = stats.lock().unwrap().recording.clone();
        assert_eq!(recording.derived.events_written, 3);
        assert_eq!(recording.derived.triggers_written, 2);
        assert_eq!(recording.derived.queue_bytes, 0);
        assert_eq!(
            recording.derived.bytes_written,
            std::fs::metadata(&path).unwrap().len()
        );
        assert_eq!(recording.finalized(), failure.is_none());
        assert_eq!(
            recording.phase(),
            if failure.is_some() {
                wire::RecordingPhase::Failed
            } else {
                wire::RecordingPhase::Completed
            }
        );
        assert_eq!(recording.error_text(), terminal_error);
        let diagnostics = diagnostics_packet(&stats.lock().unwrap(), queue.pending_bytes(), 1, 1)
            .unwrap();
        let envelope = wire::size_prefixed_root_as_envelope(&diagnostics).unwrap();
        let diagnostic_recording = envelope
            .payload_as_diagnostics()
            .unwrap()
            .recording()
            .unwrap();
        assert_eq!(diagnostic_recording.finalized(), failure.is_none());
        assert_eq!(diagnostic_recording.phase(), recording.phase());
        verify_camera_outcome_readback(&path, terminal_error.as_deref().unwrap_or(""));
    }
}

fn verify_camera_outcome_readback(path: &Path, expected_error: &str) {
    let bytes = std::fs::read(path).expect("read camera outcome MCAP");
    let summary = mcap::Summary::read(&bytes)
        .expect("read camera outcome summary")
        .expect("camera outcome summary");
    let mut events = Vec::new();
    let mut triggers = Vec::new();
    for message in mcap::MessageStream::new(&bytes).expect("open camera outcome messages") {
        let message = message.expect("read camera outcome message");
        match message.channel.topic.as_str() {
            "/events" => {
                let data = message.data.as_ref();
                let base = u64::from_le_bytes(data[8..16].try_into().unwrap());
                for record in data[16..].as_chunks::<10>().0 {
                    events.push((
                        base + u64::from(u32::from_le_bytes(record[..4].try_into().unwrap())),
                        u16::from_le_bytes(record[4..6].try_into().unwrap()),
                        u16::from_le_bytes(record[6..8].try_into().unwrap()),
                        record[8] != 0,
                    ));
                }
            }
            "/triggers" => {
                let data = message.data.as_ref();
                for record in data[8..].as_chunks::<10>().0 {
                    triggers.push((
                        u64::from_le_bytes(record[..8].try_into().unwrap()),
                        record[8],
                        record[9] != 0,
                    ));
                }
            }
            _ => {}
        }
    }
    assert_eq!(
        events,
        vec![
            (100, 1_279, 719, true),
            (u64::from(u32::MAX) + 103, 17, 23, false),
            (u64::MAX - 2, 1_278, 718, true),
        ]
    );
    assert_eq!(triggers, vec![(101, 3, false), (u64::MAX - 1, 7, true)]);
    let completion = summary
        .attachment_indexes
        .iter()
        .find(|index| index.name == "completion.pcapmsg")
        .expect("camera outcome completion attachment");
    let attachment =
        mcap::read::attachment(&bytes, completion).expect("read camera outcome attachment");
    assert_eq!(attachment.media_type, "application/x-flatbuffers");
    let envelope = wire::size_prefixed_root_as_envelope(attachment.data.as_ref())
        .expect("decode camera outcome completion");
    let finished = envelope
        .payload_as_session_finished()
        .expect("camera outcome session finished payload");
    assert_eq!(finished.total_events(), 3);
    assert_eq!(
        finished.error(),
        (!expected_error.is_empty()).then_some(expected_error)
    );
    if !expected_error.is_empty() {
        let error = prophesee_events::provenance::inspect(
            path,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .expect_err("failed acquisition was accepted as complete");
        assert!(matches!(
            error,
            prophesee_events::provenance::ProvenanceError::CompletionMarkers { .. }
        ));
    }
}

#[test]
fn sigint_notifications_wake_an_idle_owner() {
    let interrupts = InterruptNotifications::new().unwrap();
    let (sender, receiver) = mpsc::sync_channel(1);
    interrupts.set_wake(Arc::new(move || {
        let _ = sender.try_send(());
    }));
    let worker = interrupts.worker_handle().unwrap();
    crate::unix_lifecycle::signals::signal_thread(
        worker,
        crate::unix_lifecycle::signals::Signal::Interrupt,
    )
    .unwrap();
    receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("SIGINT wakes the idle owner");
    assert!(interrupts.take_interrupted());
    drop(interrupts);
}

#[test]
fn a_non_draining_protocol_pipe_fails_within_its_write_deadline() {
    use std::os::fd::AsRawFd;
    let (reader, writer) = unix_lifecycle::pipe_pair().unwrap();
    let _reader = reader;
    unix_lifecycle::set_nonblocking(
        writer.as_raw_fd(),
        unix_lifecycle::NonBlocking::Enabled,
    )
    .unwrap();
    let payload = vec![0u8; 64 * 1024];
    loop {
        match unix_lifecycle::write_descriptor(writer.as_raw_fd(), &payload) {
            Ok(written) => assert!(written > 0),
            Err(error) => {
                assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
                break;
            }
        }
    }
    let error = write_output_packet(
        writer.as_raw_fd(),
        &[1],
        &OutputBus::default(),
        Duration::from_millis(10),
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
}

#[test]
fn display_acknowledgement_waits_for_actual_preview_settings_application() {
    let input = Arc::new(LatestSlot::new());
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = Arc::new(OutputBus::default());
    let (sender, receiver) = mpsc::sync_channel(8);
    bus.set_wake(Arc::new(move || {
        let _ = sender.try_send(());
    }));
    let mut previous = configuration_state_fixture();
    previous.visualization.accumulation_ms = 10;
    let mut requested = previous.clone();
    requested.request_id += 1;
    requested.visualization.accumulation_ms = 25;
    requested.visualization.target_fps = 15;
    let mut pending = DisplayCall::Pending(PendingDisplayConfiguration {
        generation: 1,
        requested: requested.clone(),
        previous: previous.clone(),
    });
    let mut current =
        CameraConfigurationState::Available(native_configuration::pending_state(requested, &previous));
    reconcile_display_call(&mut pending, &mut current, &stats, &bus).unwrap();
    assert!(pending.is_pending());
    assert!(bus.wait_next_timeout(Duration::ZERO).is_none());
    let worker = {
        let input = Arc::clone(&input);
        let stats = Arc::clone(&stats);
        let bus = Arc::clone(&bus);
        thread::spawn(move || {
            preview_worker(input, SensorGeometry::new(8, 8).unwrap(), 10, 120, stats, bus)
        })
    };
    assert!(
        input
            .publish(PreviewInput {
                batch: None,
                settings: PreviewSettings {
                    accumulation_ms: 25,
                    target_fps: 15,
                    paused: false,
                    generation: 1,
                    display_mode: wire::DisplayMode::Manual,
                    display_preset: wire::DisplayPreset::Balanced,
                }
            })
            .is_ok()
    );
    receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("preview settings wake the owner only after application");
    reconcile_display_call(&mut pending, &mut current, &stats, &bus).unwrap();
    assert!(!pending.is_pending());
    let response =
        configuration::decode_configuration_state(&next_packet(&bus), Some(73), Some(1), None)
            .unwrap();
    assert_eq!(response.apply_status, wire::ApplyStatus::AppliedUnverified);
    assert_eq!(response.visualization.accumulation_ms, 25);
    assert_eq!(stats.lock().unwrap().preview.accumulation_ms, 25);
    assert_eq!(stats.lock().unwrap().preview.applied_generation, 1);
    input.close();
    worker.join().unwrap();
}

#[test]
fn display_cadence_uses_publication_time_and_never_catches_up_in_a_burst() {
    let start = Instant::now();
    let mut cadence = DisplayCadence::new(30, start);
    assert!(cadence.is_due(start));
    assert_eq!(cadence.published(start), 0.0);
    assert!(!cadence.is_due(start + Duration::from_millis(1)));
    let delayed = start + Duration::from_millis(100);
    assert!(cadence.is_due(delayed));
    assert!((cadence.published(delayed) - 10.0).abs() < 0.001);
    assert!(!cadence.is_due(delayed + Duration::from_millis(1)));
    cadence.set_target_fps(15, delayed);
    assert!(!cadence.is_due(delayed + Duration::from_millis(60)));
    assert!(cadence.is_due(delayed + Duration::from_millis(67)));
}

#[test]
fn display_cadence_clears_publication_time_across_pause_and_resume() {
    let start = Instant::now();
    let mut cadence = DisplayCadence::new(30, start);
    assert_eq!(cadence.published(start), 0.0);
    let paused = start + Duration::from_millis(50);
    cadence.clear_publication(paused);
    assert!(cadence.is_due(paused));
    let resumed = paused + Duration::from_secs(5);
    assert_eq!(cadence.published(resumed), 0.0);
    let next = resumed + Duration::from_millis(100);
    assert!((cadence.published(next) - 10.0).abs() < 0.001);
}

#[test]
fn pending_display_failure_rolls_back_visualization_and_shadow_state() {
    let previous = configuration_state_fixture();
    let mut requested = previous.clone();
    requested.request_id += 1;
    requested.visualization.accumulation_ms = 25;
    requested.visualization.target_fps = 30;
    let pending_request = native_configuration::pending_state(requested.clone(), &previous);
    let mut runtime = crate::camera_configuration::ConfigurationRuntime::new();
    runtime.current = CameraConfigurationState::Available(pending_request);
    runtime.pending_sensor = SensorCall::Idle;
    runtime.pending_display = DisplayCall::Pending(PendingDisplayConfiguration {
        generation: 1,
        requested,
        previous: previous.clone(),
    });
    let bus = OutputBus::default();
    crate::camera_configuration::publish_pending_failures(&mut runtime, &bus);
    assert!(!runtime.pending_display.is_pending());
    let packet = next_packet(&bus);
    let response =
        configuration::decode_configuration_state(&packet, Some(73), Some(1), None).unwrap();
    assert_eq!(response.apply_status, wire::ApplyStatus::Failed);
    assert_eq!(response.visualization, previous.visualization);
    assert_eq!(
        response.acknowledged_request_id,
        previous.acknowledged_request_id
    );
    assert_eq!(response.current, previous.current);
    assert_eq!(response.applied, previous.applied);
    assert_eq!(response.readback_mode, previous.readback_mode);
    assert!(
        response
            .error
            .as_deref()
            .is_some_and(|error| error.contains("display settings"))
    );
}

#[test]
fn pending_configuration_failure_publish_latches_visible_output_failure() {
    let previous = configuration_state_fixture();
    let mut requested = previous.clone();
    requested.request_id += 1;
    requested.visualization.accumulation_ms = 25;
    requested.visualization.target_fps = 30;
    let mut runtime = crate::camera_configuration::ConfigurationRuntime::new();
    runtime.current = CameraConfigurationState::Unavailable;
    runtime.pending_sensor = SensorCall::Pending(pending_configuration_fixture());
    runtime.pending_display = DisplayCall::Pending(PendingDisplayConfiguration {
        generation: 1,
        requested,
        previous,
    });
    let bus = OutputBus::default();
    bus.close();
    crate::camera_configuration::publish_pending_failures(&mut runtime, &bus);
    assert!(!runtime.pending_sensor.is_pending());
    assert!(!runtime.pending_display.is_pending());
    match bus.output_failure() {
        Some(OutputFailure::Report {
            category,
            message,
            reason,
        }) => {
            assert_eq!(
                category,
                crate::diagnostic_category::DiagnosticCategory::ConfigurationState
            );
            assert!(message.contains("configuration submission"), "{message}");
            assert!(reason.contains("closed"), "{reason}");
        }
        other => panic!("unexpected output failure {other:?}"),
    }
    assert!(
        bus.output_error().is_some_and(|error| {
            error.contains("configuration_state") && error.contains("configuration submission")
        }),
        "{:?}",
        bus.output_error()
    );
}

#[test]
fn camera_arguments_use_the_supplied_display_rate_up_to_240() {
    let arguments = |values: &[&str]| {
        values
            .iter()
            .map(|value| (*value).to_owned())
            .collect::<Vec<_>>()
            .into_iter()
    };
    let defaults = parse_argument_list(arguments(&["camera-isolated"])).unwrap();
    assert_eq!(defaults.preview_fps, 120);
    assert_eq!(defaults.accumulation_ms, 50);
    let supplied = parse_argument_list(arguments(&[
        "camera-isolated",
        "--accumulation-ms",
        "25",
        "--preview-fps",
        "240",
    ]))
    .unwrap();
    assert_eq!(supplied.accumulation_ms, 25);
    assert_eq!(supplied.preview_fps, 240);
    assert!(
        parse_argument_list(arguments(&["camera-isolated", "--preview-fps", "241"])).is_err()
    );
    assert!(parse_argument_list(arguments(&["camera-isolated", "--preview-fps", "0"])).is_err());
    assert!(
        parse_argument_list(arguments(&["camera-isolated", "--preview-fps", "30"]))
            .unwrap()
            .preview_fps
            == 30
    );
}
