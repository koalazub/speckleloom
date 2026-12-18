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
    interrupts.set_wake(Arc::new(move || match sender.try_send(()) {
        Ok(()) => {}
        Err(mpsc::TrySendError::Full(())) => {}
        Err(mpsc::TrySendError::Disconnected(())) => {}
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
    bus.set_wake(Arc::new(move || match sender.try_send(()) {
        Ok(()) => {}
        Err(mpsc::TrySendError::Full(())) => {}
        Err(mpsc::TrySendError::Disconnected(())) => {}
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
            assert!(matches!(
                &reason,
                OutputError::Publish {
                    operation: OutputOperation::PublishConfigurationState,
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

fn preview_parity_settings(accumulation_ms: u32, target_fps: u16, generation: u64) -> PreviewSettings {
    PreviewSettings {
        accumulation_ms,
        target_fps,
        paused: false,
        generation,
        display_mode: wire::DisplayMode::Manual,
        display_preset: wire::DisplayPreset::Balanced,
    }
}

fn preview_parity_batch(start_us: u64) -> NativeBatch {
    use native_stream_types::{NativeEvent, NativeTrigger};
    NativeBatch {
        events: (0..64)
            .map(|index| NativeEvent {
                t_us: start_us + index * 15,
                x: (index % 8) as u16,
                y: (index / 8 % 8) as u16,
                on: index % 2 == 0,
            })
            .collect(),
        triggers: vec![
            NativeTrigger {
                t_us: start_us,
                id: 2,
                rising: true,
            },
            NativeTrigger {
                t_us: start_us + 960,
                id: 2,
                rising: false,
            },
        ],
        sensor_clock_us: start_us + 1_000,
        received_at: Instant::now(),
        health: None,
    }
}

#[derive(Debug)]
enum PreviewParityError {
    Timeout(&'static str),
    Protocol(String),
    PreviewFailed(String),
    WorkerPanicked,
    MutexPoisoned,
    Unexpected(String),
}

impl std::fmt::Display for PreviewParityError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Timeout(label) => write!(formatter, "timed out waiting for {label}"),
            Self::Protocol(message) => write!(formatter, "invalid preview protocol: {message}"),
            Self::PreviewFailed(message) => write!(formatter, "preview failed: {message}"),
            Self::WorkerPanicked => formatter.write_str("preview worker panicked"),
            Self::MutexPoisoned => formatter.write_str("preview test mutex was poisoned"),
            Self::Unexpected(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for PreviewParityError {}

fn preview_deadline() -> Instant {
    Instant::now() + Duration::from_secs(5)
}

fn decode_preview_packet(packet: &[u8]) -> Result<wire::Envelope<'_>, PreviewParityError> {
    wire::size_prefixed_root_as_envelope_with_opts(
        &flatbuffers::VerifierOptions::default(),
        packet,
    )
    .map_err(|error| PreviewParityError::Protocol(error.to_string()))
}

fn lock_preview_stats(
    stats: &Mutex<StreamStats>,
) -> Result<std::sync::MutexGuard<'_, StreamStats>, PreviewParityError> {
    match stats.lock() {
        Ok(guard) => Ok(guard),
        Err(_) => Err(PreviewParityError::MutexPoisoned),
    }
}

fn join_preview_worker(worker: thread::JoinHandle<()>) -> Result<(), PreviewParityError> {
    match worker.join() {
        Ok(()) => Ok(()),
        Err(_) => Err(PreviewParityError::WorkerPanicked),
    }
}

fn wait_preview_packet(
    bus: &OutputBus,
    expect_frame: bool,
) -> Result<Vec<u8>, PreviewParityError> {
    let label = if expect_frame {
        "preview frame packet"
    } else {
        "preview error packet"
    };
    let deadline = preview_deadline();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(PreviewParityError::Timeout(label));
        }
        let item = bus
            .wait_next_timeout(remaining)
            .ok_or(PreviewParityError::Timeout(label))?;
        match item {
            OutputItem::Diagnostics(_) => {}
            OutputItem::Packet(packet) => {
                let envelope = decode_preview_packet(&packet)?;
                match (envelope.payload_type(), expect_frame) {
                    (wire::Payload::Frame, true) => return Ok(packet),
                    (wire::Payload::SessionError, false) => return Ok(packet),
                    (wire::Payload::SessionError, true) => {
                        let error = envelope
                            .payload_as_session_error()
                            .ok_or_else(|| {
                                PreviewParityError::Protocol(
                                    "session error payload is missing".into(),
                                )
                            })?;
                        return Err(PreviewParityError::PreviewFailed(
                            error.message().unwrap_or("missing session error message").into(),
                        ));
                    }
                    _ => {}
                }
            }
        }
    }
}

fn wait_preview_frame_packet(bus: &OutputBus) -> Result<Vec<u8>, PreviewParityError> {
    wait_preview_packet(bus, true)
}

fn wait_preview_error_packet(bus: &OutputBus) -> Result<Vec<u8>, PreviewParityError> {
    wait_preview_packet(bus, false)
}

#[test]
fn preview_worker_matches_core_pipeline_for_frames_and_settings(
) -> Result<(), Box<dyn std::error::Error>> {
    use native_acquisition::{MonoTime, PreviewPipeline, PreviewWorkerOutput};

    let geometry = SensorGeometry::new(8, 8)?;
    let initial = preview_parity_settings(50, 120, 0);
    let applied = preview_parity_settings(25, 60, 1);
    let batch = Arc::new(preview_parity_batch(0));

    let core_backend = NativePreviewBackend::new(geometry, initial.accumulation_ms)?;
    let mut core =
        PreviewPipeline::new(geometry, initial.clone(), core_backend, MonoTime::ZERO)?;
    let core_applied = core.worker_step_with(
        Some(native_acquisition::PreviewInput {
            batch: Some(Arc::clone(&batch)),
            settings: applied.clone(),
        }),
        || MonoTime::ZERO,
    );
    assert!(matches!(
        core_applied,
        PreviewWorkerOutput::BatchApplied {
            applied_generation: 1,
            force_diagnostics: true,
            wake_session: true,
            ..
        }
    ));
    let core_frame = match core.worker_step_with(None, || MonoTime::ZERO) {
        PreviewWorkerOutput::Frame(frame) => frame,
        other => {
            return Err(PreviewParityError::Unexpected(format!(
                "expected core preview frame, got {other:?}"
            ))
            .into());
        }
    };
    let core_stats = core.stats().clone();

    let input = Arc::new(LatestSlot::<PreviewInput>::new());
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = Arc::new(OutputBus::default());
    let worker = {
        let input = Arc::clone(&input);
        let stats = Arc::clone(&stats);
        let bus = Arc::clone(&bus);
        let initial = initial.clone();
        thread::spawn(move || {
            preview_worker(
                input,
                geometry,
                initial.accumulation_ms,
                initial.target_fps,
                stats,
                bus,
            )
        })
    };
    update_preview_slot(&input, &stats, &bus, &applied, Some(Arc::clone(&batch)));
    let production_packet = wait_preview_frame_packet(&bus)?;
    input.close();
    join_preview_worker(worker)?;
    let production_stats = lock_preview_stats(&stats)?;

    assert_eq!(production_packet, core_frame.packet);
    assert_eq!(core_frame.info.sequence, 1);
    assert_eq!(production_stats.preview.sequence, core_stats.sequence);
    assert_eq!(production_stats.preview.sequence, 1);
    assert_eq!(
        production_stats.preview.applied_generation,
        core_stats.applied_generation
    );
    assert_eq!(production_stats.preview.applied_generation, 1);
    assert_eq!(
        production_stats.preview.applied_settings,
        core_stats.applied_settings
    );
    assert_eq!(
        production_stats.preview.applied_settings,
        Some(applied.visualization())
    );
    assert_eq!(
        production_stats.preview.accumulation_ms,
        core_stats.accumulation_ms
    );
    assert_eq!(production_stats.preview.accumulation_ms, 25);
    assert_eq!(
        production_stats.preview.display_policy,
        core_stats.display_policy
    );
    assert_eq!(production_stats.preview.paused, core_stats.paused);
    assert_eq!(
        production_stats.preview.skipped_batches,
        core_stats.skipped_batches
    );
    assert_eq!(production_stats.preview.error, core_stats.error);
    assert_eq!(production_stats.preview.fps, core_stats.fps);
    assert!(production_stats.preview.processing_ms >= 0.0);
    Ok(())
}

#[test]
fn preview_worker_matches_core_pipeline_for_pause_and_settings_application(
) -> Result<(), Box<dyn std::error::Error>> {
    use native_acquisition::{
        MonoTime, PreviewPipeline, PreviewSubmitOutcome, PreviewWorkerOutput,
    };

    let geometry = SensorGeometry::new(8, 8)?;
    let initial = preview_parity_settings(50, 120, 0);
    let paused = PreviewSettings {
        paused: true,
        generation: 2,
        ..preview_parity_settings(25, 60, 2)
    };

    let core_backend = NativePreviewBackend::new(geometry, initial.accumulation_ms)?;
    let mut core =
        PreviewPipeline::new(geometry, initial.clone(), core_backend, MonoTime::ZERO)?;
    assert_eq!(
        core.submit_settings(paused.clone(), MonoTime::ZERO),
        Ok(PreviewSubmitOutcome::Published)
    );
    let output = core.worker_step(MonoTime::ZERO);
    assert!(matches!(
        output,
        PreviewWorkerOutput::SettingsApplied {
            generation: 2,
            paused: true,
            clear_frame: true,
            force_diagnostics: true,
            wake_session: true,
        }
    ));
    let core_stats = core.stats().clone();

    let input = Arc::new(LatestSlot::<PreviewInput>::new());
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = Arc::new(OutputBus::default());
    let (sender, receiver) = mpsc::sync_channel(8);
    bus.set_wake(Arc::new(move || {
        sender.try_send(()).unwrap_or(());
    }));
    let worker = {
        let input = Arc::clone(&input);
        let stats = Arc::clone(&stats);
        let bus = Arc::clone(&bus);
        let initial = initial.clone();
        thread::spawn(move || {
            preview_worker(
                input,
                geometry,
                initial.accumulation_ms,
                initial.target_fps,
                stats,
                bus,
            )
        })
    };
    update_preview_slot(&input, &stats, &bus, &paused, None);
    let deadline = preview_deadline();
    loop {
        if lock_preview_stats(&stats)?.preview.applied_generation == 2 {
            break;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(PreviewParityError::Timeout("preview settings application wake").into());
        }
        match receiver.recv_timeout(remaining) {
            Ok(()) => {}
            Err(_) => {
                return Err(
                    PreviewParityError::Timeout("preview settings application wake").into(),
                );
            }
        }
    }
    input.close();
    join_preview_worker(worker)?;
    let production_stats = lock_preview_stats(&stats)?;

    assert_eq!(
        production_stats.preview.applied_generation,
        core_stats.applied_generation
    );
    assert_eq!(production_stats.preview.applied_generation, 2);
    assert_eq!(production_stats.preview.paused, core_stats.paused);
    assert!(production_stats.preview.paused);
    assert_eq!(
        production_stats.preview.applied_settings,
        core_stats.applied_settings
    );
    assert_eq!(
        production_stats.preview.applied_settings,
        Some(paused.visualization())
    );
    assert_eq!(
        production_stats.preview.accumulation_ms,
        core_stats.accumulation_ms
    );
    assert_eq!(production_stats.preview.accumulation_ms, 25);
    assert_eq!(
        production_stats.preview.display_policy,
        core_stats.display_policy
    );
    assert_eq!(production_stats.preview.error, core_stats.error);
    Ok(())
}

#[test]
fn preview_worker_matches_core_pipeline_failure() -> Result<(), Box<dyn std::error::Error>> {
    use native_acquisition::{MonoTime, PreviewFailureKind, PreviewPipeline, PreviewWorkerOutput};

    let geometry = SensorGeometry::new(8, 8)?;
    let initial = preview_parity_settings(50, 120, 0);
    let invalid = PreviewSettings {
        accumulation_ms: 0,
        paused: true,
        generation: 1,
        ..preview_parity_settings(0, 120, 1)
    };

    let core_backend = NativePreviewBackend::new(geometry, initial.accumulation_ms)?;
    let mut core =
        PreviewPipeline::new(geometry, initial.clone(), core_backend, MonoTime::ZERO)?;
    let core_failure = match core.worker_step_with(
        Some(native_acquisition::PreviewInput {
            batch: None,
            settings: invalid.clone(),
        }),
        || MonoTime::ZERO,
    ) {
        PreviewWorkerOutput::Failed(failure) => failure,
        other => {
            return Err(PreviewParityError::Unexpected(format!(
                "expected core preview failure, got {other:?}"
            ))
            .into());
        }
    };
    assert_eq!(core_failure.kind(), PreviewFailureKind::Settings);
    assert_eq!(core_failure.category().as_str(), "preview_settings");
    let core_failure_message = core_failure.message();

    let input = Arc::new(LatestSlot::<PreviewInput>::new());
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = Arc::new(OutputBus::default());
    let worker = {
        let input = Arc::clone(&input);
        let stats = Arc::clone(&stats);
        let bus = Arc::clone(&bus);
        let initial = initial.clone();
        thread::spawn(move || {
            preview_worker(
                input,
                geometry,
                initial.accumulation_ms,
                initial.target_fps,
                stats,
                bus,
            )
        })
    };
    update_preview_slot(&input, &stats, &bus, &invalid, None);
    let packet = wait_preview_error_packet(&bus)?;
    let closed = input.counters().closed;
    join_preview_worker(worker)?;
    assert!(closed);
    let envelope = decode_preview_packet(&packet)?;
    let error = envelope
        .payload_as_session_error()
        .ok_or_else(|| PreviewParityError::Protocol("preview session error payload missing".into()))?;
    assert_eq!(error.category(), Some(core_failure.category().as_str()));
    assert_eq!(error.category(), Some("preview_settings"));
    assert_eq!(error.message(), Some(core_failure_message.as_str()));
    let production_stats = lock_preview_stats(&stats)?;
    assert_eq!(
        production_stats.preview.error.as_deref(),
        Some(core_failure_message.as_str())
    );
    assert_eq!(
        core.stats().error.as_deref(),
        Some(core_failure_message.as_str())
    );
    assert_eq!(
        production_stats.preview.accumulation_ms,
        core.stats().accumulation_ms
    );
    assert_eq!(production_stats.preview.paused, core.stats().paused);
    Ok(())
}

#[test]
fn preview_slot_replacement_policy_matches_core_pipeline() -> Result<(), Box<dyn std::error::Error>>
{
    use native_acquisition::{MonoTime, PreviewPipeline, PreviewSubmitOutcome, SlotError};

    let geometry = SensorGeometry::new(8, 8)?;
    let initial = preview_parity_settings(50, 120, 0);
    let batch = Arc::new(preview_parity_batch(0));
    let second = Arc::new(preview_parity_batch(2_000));

    let slot = LatestSlot::<PreviewInput>::new();
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = Arc::new(OutputBus::default());
    update_preview_slot(&slot, &stats, &bus, &initial, Some(Arc::clone(&batch)));
    update_preview_slot(&slot, &stats, &bus, &initial, Some(Arc::clone(&second)));
    assert_eq!(slot.counters().publications, 2);
    assert_eq!(slot.counters().replacements, 1);
    assert_eq!(lock_preview_stats(&stats)?.preview.skipped_batches, 1);
    assert!(bus.diagnostics_counters().requested >= 1);

    let core_backend = NativePreviewBackend::new(geometry, initial.accumulation_ms)?;
    let mut core =
        PreviewPipeline::new(geometry, initial.clone(), core_backend, MonoTime::ZERO)?;
    assert_eq!(
        core.submit_batch(Arc::clone(&batch), MonoTime::ZERO),
        PreviewSubmitOutcome::Published
    );
    assert_eq!(
        core.submit_batch(Arc::clone(&second), MonoTime::ZERO),
        PreviewSubmitOutcome::Replaced
    );
    assert_eq!(core.stats().skipped_batches, 1);
    assert_eq!(core.slot().counters().replacements, 1);
    assert_eq!(
        lock_preview_stats(&stats)?.preview.skipped_batches,
        core.stats().skipped_batches
    );
    slot.close();
    let closed = slot
        .publish(PreviewInput {
            batch: None,
            settings: initial,
        })
        .err()
        .ok_or_else(|| {
            PreviewParityError::Unexpected("closed preview slot accepted input".into())
        })?;
    assert_eq!(closed, SlotError::Closed);
    assert!(slot.counters().closed);
    Ok(())
}

fn preview_pipeline_batch(event_count: usize, sensor_clock_us: u64) -> NativeBatch {
    use native_stream_types::NativeEvent;

    NativeBatch {
        events: (0..event_count)
            .map(|index| NativeEvent {
                t_us: sensor_clock_us.saturating_sub(event_count as u64) + index as u64,
                x: (index % 8) as u16,
                y: ((index / 8) % 8) as u16,
                on: index % 2 == 0,
            })
            .collect(),
        triggers: Vec::new(),
        sensor_clock_us,
        received_at: Instant::now(),
        health: None,
    }
}

fn poison_preview_test_mutex<T>(mutex: &Mutex<T>) -> Result<(), PreviewParityError> {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let guard = match mutex.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        std::hint::black_box(&guard);
        std::panic::panic_any("intentional preview test mutex poison");
    }));
    match outcome {
        Ok(()) => Err(PreviewParityError::Unexpected(
            "preview test mutex was not poisoned".into(),
        )),
        Err(_) => Ok(()),
    }
}

#[test]
fn preview_slot_rejection_through_camera_pipeline_latches_typed_failure(
) -> Result<(), Box<dyn std::error::Error>> {
    use native_acquisition::{PreviewFailureKind, SlotError};

    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = Arc::new(OutputBus::default());
    let preview_slot = LatestSlot::<PreviewInput>::with_test_limit(1024);
    let settings = PreviewSettings::default();
    let queue = RecorderQueue::new();
    let mut recording = RecordingRuntime::default();
    recording.activate_request();
    let mut last_diagnostic_clock_us = 0;
    let mut hot_pixel = HotPixelRuntime::new(capture_protocol_core::HotPixelProfileState::Legacy)?;
    let batch = Arc::new(preview_pipeline_batch(128, 1_000));
    assert!(
        batch
            .retained_bytes()
            .saturating_add(std::mem::size_of::<PreviewInput>())
            > 1024
    );
    let progress = crate::acquisition::CameraReadPipeline {
        stats: &stats,
        bus: &bus,
        preview_slot: &preview_slot,
        preview_settings: &settings,
        rerun: None,
        recorder_queue: &queue,
        recording: &mut recording,
        last_diagnostic_clock_us: &mut last_diagnostic_clock_us,
        hot_pixel: &mut hot_pixel,
    }
    .route(Ok(NativeCameraRead::Batch(Arc::clone(&batch))))
    .map_err(|failure| {
        PreviewParityError::Unexpected(format!(
            "camera pipeline rejected batch: {}",
            failure.message
        ))
    })?;
    assert_eq!(progress, CameraReadProgress::Continue);
    let counters = preview_slot.counters();
    assert_eq!(counters.publications, 0);
    assert_eq!(counters.replacements, 0);
    assert_eq!(counters.takes, 0);
    assert!(counters.closed);
    let (failure_kind, failure_message, recorded_error) = {
        let status = lock_preview_stats(&stats)?;
        let failure = status
            .preview
            .failure
            .as_ref()
            .ok_or_else(|| PreviewParityError::Unexpected("preview failure was not latched".into()))?;
        (
            failure.kind(),
            failure.message(),
            status.preview.error.clone(),
        )
    };
    assert_eq!(failure_kind, PreviewFailureKind::Slot);
    let message = recorded_error.ok_or_else(|| {
        PreviewParityError::Unexpected("preview error text was not latched".into())
    })?;
    assert_eq!(message, failure_message);
    assert!(message.contains("replace-latest slot bound"), "{message}");
    let failure_source = {
        let status = lock_preview_stats(&stats)?;
        status
            .preview
            .failure
            .as_ref()
            .and_then(|failure| std::error::Error::source(failure))
            .and_then(|source| source.downcast_ref::<SlotError>())
            .cloned()
    };
    assert!(matches!(failure_source, Some(SlotError::ItemTooLarge { .. })));
    let packet = wait_preview_error_packet(&bus)?;
    let envelope = decode_preview_packet(&packet)?;
    let error = envelope
        .payload_as_session_error()
        .ok_or_else(|| PreviewParityError::Protocol("session error payload missing".into()))?;
    assert_eq!(error.category(), Some("preview_settings"));
    assert_eq!(error.message(), Some(message.as_str()));
    let Some(RecorderItem::Input(RecorderInput::Batch(queued))) = queue.wait_pop() else {
        return Err(PreviewParityError::Unexpected(
            "camera pipeline did not keep recording the batch".into(),
        )
        .into());
    };
    assert_eq!(queued.sensor_clock_us, batch.sensor_clock_us);
    let bytes = queued
        .retained_bytes()
        .saturating_add(RECORDING_BATCH_HANDOFF_OVERHEAD);
    queue.complete_batch_operation(bytes);
    let closed_error = preview_slot
        .publish(PreviewInput {
            batch: None,
            settings,
        })
        .err()
        .ok_or_else(|| {
            PreviewParityError::Unexpected("closed preview slot accepted input".into())
        })?;
    assert_eq!(closed_error, SlotError::Closed);
    Ok(())
}

#[test]
fn closed_preview_slot_through_camera_pipeline_latches_slot_failure_once(
) -> Result<(), Box<dyn std::error::Error>> {
    use native_acquisition::PreviewFailureKind;

    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = Arc::new(OutputBus::default());
    let preview_slot = LatestSlot::<PreviewInput>::new();
    preview_slot.close();
    let settings = PreviewSettings::default();
    let queue = RecorderQueue::new();
    let mut recording = RecordingRuntime::default();
    recording.activate_request();
    let mut last_diagnostic_clock_us = 0;
    let mut hot_pixel = HotPixelRuntime::new(capture_protocol_core::HotPixelProfileState::Legacy)?;
    let first = Arc::new(preview_pipeline_batch(4, 1_000));
    let progress = crate::acquisition::CameraReadPipeline {
        stats: &stats,
        bus: &bus,
        preview_slot: &preview_slot,
        preview_settings: &settings,
        rerun: None,
        recorder_queue: &queue,
        recording: &mut recording,
        last_diagnostic_clock_us: &mut last_diagnostic_clock_us,
        hot_pixel: &mut hot_pixel,
    }
    .route(Ok(NativeCameraRead::Batch(first)))
    .map_err(|failure| {
        PreviewParityError::Unexpected(format!(
            "camera pipeline rejected batch: {}",
            failure.message
        ))
    })?;
    assert_eq!(progress, CameraReadProgress::Continue);
    let first_snapshot = {
        let status = lock_preview_stats(&stats)?;
        let failure = status
            .preview
            .failure
            .as_ref()
            .ok_or_else(|| PreviewParityError::Unexpected("closed slot did not latch".into()))?;
        let kind = failure.kind();
        let message = failure.message();
        let error = status.preview.error.clone();
        (kind, message, error)
    };
    assert_eq!(first_snapshot.0, PreviewFailureKind::Slot);
    assert!(
        first_snapshot.1.contains("slot is closed"),
        "{}",
        first_snapshot.1
    );
    assert_eq!(first_snapshot.2.as_deref(), Some(first_snapshot.1.as_str()));
    let packet = wait_preview_error_packet(&bus)?;
    let envelope = decode_preview_packet(&packet)?;
    let error = envelope
        .payload_as_session_error()
        .ok_or_else(|| PreviewParityError::Protocol("session error payload missing".into()))?;
    assert_eq!(error.category(), Some("preview_settings"));
    assert_eq!(error.message(), Some(first_snapshot.1.as_str()));
    let second = Arc::new(preview_pipeline_batch(4, 2_000));
    let progress = crate::acquisition::CameraReadPipeline {
        stats: &stats,
        bus: &bus,
        preview_slot: &preview_slot,
        preview_settings: &settings,
        rerun: None,
        recorder_queue: &queue,
        recording: &mut recording,
        last_diagnostic_clock_us: &mut last_diagnostic_clock_us,
        hot_pixel: &mut hot_pixel,
    }
    .route(Ok(NativeCameraRead::Batch(second)))
    .map_err(|failure| {
        PreviewParityError::Unexpected(format!(
            "camera pipeline rejected second batch: {}",
            failure.message
        ))
    })?;
    assert_eq!(progress, CameraReadProgress::Continue);
    let second_snapshot = {
        let status = lock_preview_stats(&stats)?;
        (
            status.preview.failure.as_ref().map(|failure| failure.kind()),
            status.preview.error.clone(),
        )
    };
    assert_eq!(second_snapshot.0, Some(PreviewFailureKind::Slot));
    assert_eq!(second_snapshot.1, first_snapshot.2);
    Ok(())
}

#[test]
fn native_preview_backend_failure_preserves_typed_source(
) -> Result<(), Box<dyn std::error::Error>> {
    use native_acquisition::PreviewFailureKind;
    use native_preview::PreviewError;

    let geometry = SensorGeometry::new(8, 8)?;
    let failure = match NativePreviewBackend::new(geometry, 0) {
        Ok(_) => {
            return Err(PreviewParityError::Unexpected(
                "zero accumulation preview backend unexpectedly initialized".into(),
            )
            .into());
        }
        Err(failure) => failure,
    };
    assert_eq!(failure.kind(), PreviewFailureKind::Init);
    let backend_source = std::error::Error::source(&failure).ok_or_else(|| {
        PreviewParityError::Unexpected("preview backend failure had no source".into())
    })?;
    let backend = backend_source
        .downcast_ref::<native_acquisition::PreviewBackendError>()
        .ok_or_else(|| {
            PreviewParityError::Unexpected(
                "preview backend failure source was not PreviewBackendError".into(),
            )
        })?;
    assert!(matches!(
        backend.downcast_ref::<PreviewError>(),
        Some(PreviewError::AccumulationOutOfRange {
            accumulation_ms: 0
        })
    ));
    let leaf = std::error::Error::source(backend).ok_or_else(|| {
        PreviewParityError::Unexpected("preview backend wrapper had no leaf source".into())
    })?;
    assert!(matches!(
        leaf.downcast_ref::<PreviewError>(),
        Some(PreviewError::AccumulationOutOfRange {
            accumulation_ms: 0
        })
    ));
    Ok(())
}

#[test]
fn preview_clock_conversions_report_typed_regression_and_overflow(
) -> Result<(), Box<dyn std::error::Error>> {
    use crate::preview::{
        PreviewClockError, duration_nanoseconds, instant_after_duration,
        monotonic_nanoseconds,
    };

    assert_eq!(
        duration_nanoseconds(Duration::from_secs(u64::MAX)),
        Err(PreviewClockError::NanosecondsOverflow)
    );
    let origin = Instant::now();
    let earlier = origin
        .checked_sub(Duration::from_millis(1))
        .ok_or_else(|| PreviewParityError::Unexpected("monotonic instant earlier than origin".into()))?;
    assert_eq!(
        monotonic_nanoseconds(origin, earlier),
        Err(PreviewClockError::BeforeOrigin)
    );
    assert_eq!(monotonic_nanoseconds(origin, origin), Ok(0));
    assert_eq!(
        instant_after_duration(origin, Duration::from_secs(u64::MAX)),
        Err(PreviewClockError::InstantOverflow)
    );
    assert_eq!(PreviewClockError::BeforeOrigin.boundary_nanoseconds(), 0);
    assert_eq!(
        PreviewClockError::NanosecondsOverflow.boundary_nanoseconds(),
        u64::MAX
    );
    assert_eq!(PreviewClockError::boundary_instant(origin), origin);
    Ok(())
}

#[test]
fn preview_slot_and_stats_poison_latch_visible_typed_failures(
) -> Result<(), Box<dyn std::error::Error>> {
    use crate::mutex_poison::MutexScope;
    use native_acquisition::PreviewFailureKind;

    let settings = PreviewSettings::default();
    let slot = LatestSlot::<PreviewInput>::new();
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = Arc::new(OutputBus::default());
    assert!(slot.poison_for_test());
    update_preview_slot(&slot, &stats, &bus, &settings, None);
    let slot_snapshot = {
        let status = lock_preview_stats(&stats)?;
        (
            status
                .preview
                .failure
                .as_ref()
                .map(|failure| failure.kind()),
            status.preview.lock_failure.clone(),
            status.preview.error.clone(),
        )
    };
    assert_eq!(slot_snapshot.0, Some(PreviewFailureKind::Update));
    assert_eq!(
        slot_snapshot.1.as_ref().map(|poison| poison.scope()),
        Some(MutexScope::PreviewSlot)
    );
    let poison_failure_source = {
        let status = lock_preview_stats(&stats)?;
        status
            .preview
            .failure
            .as_ref()
            .and_then(|failure| std::error::Error::source(failure))
            .and_then(|source| source.downcast_ref::<native_acquisition::PreviewBackendError>())
            .and_then(|source| source.downcast_ref::<crate::mutex_poison::MutexPoison>())
            .cloned()
    };
    assert_eq!(
        poison_failure_source.as_ref().map(|poison| poison.scope()),
        Some(MutexScope::PreviewSlot)
    );
    assert!(
        slot_snapshot
            .2
            .as_deref()
            .is_some_and(|message| message.contains("preview input slot"))
    );
    assert!(slot.counters().closed);
    let packet = wait_preview_error_packet(&bus)?;
    let envelope = decode_preview_packet(&packet)?;
    let error = envelope
        .payload_as_session_error()
        .ok_or_else(|| PreviewParityError::Protocol("session error payload missing".into()))?;
    assert_eq!(error.category(), Some("preview_update"));

    let stats_slot = LatestSlot::<PreviewInput>::new();
    let initial_batch = Arc::new(preview_pipeline_batch(2, 20));
    stats_slot
        .publish(PreviewInput {
            batch: Some(initial_batch),
            settings: settings.clone(),
        })
        .map_err(|error| {
            PreviewParityError::Unexpected(format!("preview slot rejected test input: {error:?}"))
        })?;
    let stats_bus = Arc::new(OutputBus::default());
    let poisoned_stats = Arc::new(Mutex::new(StreamStats::default()));
    poison_preview_test_mutex(&poisoned_stats)?;
    update_preview_slot(
        &stats_slot,
        &poisoned_stats,
        &stats_bus,
        &settings,
        None,
    );
    let stats_snapshot = {
        let status = lock_preview_stats(&poisoned_stats)?;
        (
            status
                .preview
                .failure
                .as_ref()
                .map(|failure| failure.kind()),
            status.preview.lock_failure.clone(),
            status.preview.error.clone(),
        )
    };
    assert_eq!(stats_snapshot.0, Some(PreviewFailureKind::Update));
    assert_eq!(
        stats_snapshot.1.as_ref().map(|poison| poison.scope()),
        Some(MutexScope::PreviewStats)
    );
    assert!(
        stats_snapshot
            .2
            .as_deref()
            .is_some_and(|message| message.contains("preview stats"))
    );
    assert!(stats_slot.counters().closed);
    let packet = wait_preview_error_packet(&stats_bus)?;
    let envelope = decode_preview_packet(&packet)?;
    assert_eq!(
        envelope
            .payload_as_session_error()
            .and_then(|error| error.category()),
        Some("preview_update")
    );
    Ok(())
}

#[test]
fn capture_workers_finish_reports_typed_worker_panic_and_records_cleanup_failure(
) -> Result<(), Box<dyn std::error::Error>> {
    use crate::acquisition::{CaptureWorkersCause, CaptureWorkersPhase};

    let preview_input = Arc::new(LatestSlot::<PreviewInput>::new());
    let recording_input = Arc::new(RecorderQueue::new());
    let recording_probe = Arc::clone(&recording_input);
    let preview = thread::spawn(|| {
        std::panic::panic_any("preview worker cleanup panic");
    });
    let recording = thread::spawn(|| {});
    let mut workers = CaptureWorkers {
        preview_input,
        recording_input,
        preview: Some(preview),
        recording: Some(recording),
    };
    let error = match workers.finish(None) {
        Ok(()) => {
            return Err(PreviewParityError::Unexpected(
                "preview worker panic was not reported".into(),
            )
            .into());
        }
        Err(error) => error,
    };
    assert_eq!(error.phase(), CaptureWorkersPhase::JoinPreview);
    assert_eq!(error.cause(), &CaptureWorkersCause::WorkerPanicked);
    assert!(std::error::Error::source(&error).is_some());
    let recorded = recording_probe
        .worker_cleanup_failure()
        .ok_or_else(|| {
            PreviewParityError::Unexpected("worker cleanup failure was not recorded".into())
        })?;
    assert_eq!(recorded.phase(), CaptureWorkersPhase::JoinPreview);
    assert_eq!(recorded.cause(), &CaptureWorkersCause::WorkerPanicked);
    assert!(
        recording_probe
            .admission_failure()
            .is_some_and(|failure| failure.contains("panicked"))
    );

    let cleanup_queue = Arc::new(RecorderQueue::new());
    let cleanup_probe = Arc::clone(&cleanup_queue);
    let mut cleanup_workers = CaptureWorkers {
        preview_input: Arc::new(LatestSlot::new()),
        recording_input: cleanup_queue,
        preview: None,
        recording: None,
    };
    cleanup_workers.drop_with_cleanup(Err("cleanup owner rejected begin cleanup".to_owned()));
    let cleanup_failure = cleanup_probe
        .worker_cleanup_failure()
        .ok_or_else(|| {
            PreviewParityError::Unexpected("cleanup failure was not recorded".into())
        })?;
    assert_eq!(cleanup_failure.phase(), CaptureWorkersPhase::BeginCleanup);
    assert_eq!(
        cleanup_failure.cause(),
        &CaptureWorkersCause::CleanupOwner(
            "cleanup owner rejected begin cleanup".into()
        )
    );
    assert!(
        cleanup_probe
            .admission_failure()
            .is_some_and(|failure| failure.contains("cleanup owner rejected"))
    );
    Ok(())
}
