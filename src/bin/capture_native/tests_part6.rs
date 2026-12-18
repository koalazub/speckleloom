use native_stream_types::NativeEvent;

fn captured_routing_batch(batch: &NativeBatch) -> Arc<native_acquisition::CapturedBatch> {
    Arc::new(native_acquisition::CapturedBatch {
        events: batch.events.clone(),
        triggers: batch.triggers.clone(),
        sensor_clock_us: batch.sensor_clock_us,
        received_monotonic_ns: 42,
        health: batch.health,
    })
}

fn native_routing_batch(sensor_clock_us: u64, events: usize) -> NativeBatch {
    NativeBatch {
        events: (0..events)
            .map(|index| native_stream_types::NativeEvent {
                t_us: sensor_clock_us.saturating_sub(events as u64) + index as u64,
                x: 1,
                y: 2,
                on: index % 2 == 0,
            })
            .collect(),
        triggers: vec![native_stream_types::NativeTrigger {
            t_us: sensor_clock_us,
            id: 3,
            rising: true,
        }],
        sensor_clock_us,
        received_at: Instant::now(),
        health: None,
    }
}

#[allow(clippy::too_many_arguments)]
fn route_production_read(
    stats: &Arc<Mutex<StreamStats>>,
    bus: &Arc<OutputBus>,
    preview_slot: &LatestSlot<PreviewInput>,
    preview_settings: &PreviewSettings,
    queue: &RecorderQueue,
    recording: &mut RecordingRuntime,
    last_diagnostic_clock_us: &mut u64,
    hot_pixel: &mut HotPixelRuntime,
    read: Result<NativeCameraRead, NativeAcquisitionError>,
) -> Result<CameraReadProgress, crate::acquisition::CameraReadFailure> {
    crate::acquisition::CameraReadPipeline {
        stats,
        bus,
        preview_slot,
        preview_settings,
        rerun: None,
        recorder_queue: queue,
        recording,
        last_diagnostic_clock_us,
        hot_pixel,
    }
    .route(read)
}

fn pop_production_batch(queue: &RecorderQueue) -> Arc<NativeBatch> {
    let Some(RecorderItem::Input(RecorderInput::Batch(batch))) = queue.wait_pop() else {
        panic!("expected a queued production batch");
    };
    let bytes = batch
        .retained_bytes()
        .saturating_add(RECORDING_BATCH_HANDOFF_OVERHEAD);
    queue.complete_batch_operation(bytes);
    batch
}

#[test]
fn acquisition_adapter_matches_core_routing_counters_and_clock_fence() {
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = Arc::new(OutputBus::default());
    let preview_slot = Arc::new(LatestSlot::new());
    let mut preview_settings = PreviewSettings::default();
    let queue = RecorderQueue::new();
    let mut recording = RecordingRuntime::default();
    recording.activate_request();
    let mut last_diagnostic_clock_us = 0;
    let mut hot_pixel =
        HotPixelRuntime::new(capture_protocol_core::HotPixelProfileState::Legacy).unwrap();
    let mut core = native_acquisition::AcquisitionCore::new(
        native_acquisition::HotPixelRuntime::new(
            capture_protocol_core::HotPixelProfileState::Legacy,
        )
        .map_err(|error| error.to_string())
        .unwrap(),
        PreviewSettings::default(),
    );
    core.runtime_mut().activate_request();

    let first = Arc::new(native_routing_batch(100, 4));
    assert_eq!(
        route_production_read(
            &stats,
            &bus,
            &preview_slot,
            &preview_settings,
            &queue,
            &mut recording,
            &mut last_diagnostic_clock_us,
            &mut hot_pixel,
            Ok(NativeCameraRead::Batch(Arc::clone(&first))),
        )
        .unwrap(),
        CameraReadProgress::Continue
    );
    assert!(matches!(
        core.route_batch(
            captured_routing_batch(&first),
            None,
            native_acquisition::MonoTime::ZERO,
        ),
        native_acquisition::BatchRouting::Accepted {
            queued_for_recording: true,
            raw_membership: None,
            diagnostics_requested: false,
            preview_routed: true,
        }
    ));
    let counters = core.counters();
    {
        let snapshot = stats.lock().unwrap();
        assert_eq!(
            snapshot.acquisition.sensor_clock_us,
            counters.sensor_clock_us
        );
        assert_eq!(snapshot.acquisition.total_events, counters.total_events);
        assert_eq!(
            snapshot.acquisition.positive_events,
            counters.positive_events
        );
        assert_eq!(
            snapshot.acquisition.negative_events,
            counters.negative_events
        );
    }
    assert_eq!(core.queue().len(), 1);
    assert_eq!(preview_slot.counters().publications, 1);
    assert_eq!(core.preview_routed_batches(), 1);
    assert_eq!(
        bus.diagnostics_counters().requested,
        core.diagnostics_requested()
    );
    assert!(Arc::ptr_eq(&pop_production_batch(&queue), &first));
    assert!(preview_slot.take().is_some());

    let second = Arc::new(native_routing_batch(100_100, 2));
    assert_eq!(
        route_production_read(
            &stats,
            &bus,
            &preview_slot,
            &preview_settings,
            &queue,
            &mut recording,
            &mut last_diagnostic_clock_us,
            &mut hot_pixel,
            Ok(NativeCameraRead::Batch(Arc::clone(&second))),
        )
        .unwrap(),
        CameraReadProgress::Continue
    );
    assert!(matches!(
        core.route_batch(
            captured_routing_batch(&second),
            None,
            native_acquisition::MonoTime::ZERO,
        ),
        native_acquisition::BatchRouting::Accepted {
            queued_for_recording: true,
            diagnostics_requested: true,
            preview_routed: true,
            ..
        }
    ));
    assert_eq!(core.counters().total_events, 6);
    assert_eq!(stats.lock().unwrap().acquisition.total_events, 6);
    assert_eq!(preview_slot.counters().publications, 2);
    assert_eq!(core.preview_routed_batches(), 2);
    assert_eq!(
        bus.diagnostics_counters().requested,
        core.diagnostics_requested()
    );
    assert_eq!(core.diagnostics_requested(), 1);
    assert!(Arc::ptr_eq(&pop_production_batch(&queue), &second));

    let regression = Arc::new(native_routing_batch(50, 1));
    let production_error = route_production_read(
        &stats,
        &bus,
        &preview_slot,
        &preview_settings,
        &queue,
        &mut recording,
        &mut last_diagnostic_clock_us,
        &mut hot_pixel,
        Ok(NativeCameraRead::Batch(Arc::clone(&regression))),
    )
    .unwrap_err();
    assert_eq!(
        production_error.category,
        crate::diagnostic_category::DiagnosticCategory::CameraDecode
    );
    assert_eq!(
        production_error.message,
        "sensor clock regressed from 100100 to 50 microseconds"
    );
    assert_eq!(
        core.route_batch(
            captured_routing_batch(&regression),
            None,
            native_acquisition::MonoTime::ZERO,
        ),
        native_acquisition::BatchRouting::RejectedClockRegression {
            previous_us: 100_100,
            current_us: 50,
        }
    );

    preview_settings.paused = true;
    core.set_preview_paused(true);
    let paused = Arc::new(native_routing_batch(200_000, 2));
    assert_eq!(
        route_production_read(
            &stats,
            &bus,
            &preview_slot,
            &preview_settings,
            &queue,
            &mut recording,
            &mut last_diagnostic_clock_us,
            &mut hot_pixel,
            Ok(NativeCameraRead::Batch(Arc::clone(&paused))),
        )
        .unwrap(),
        CameraReadProgress::Continue
    );
    assert!(matches!(
        core.route_batch(
            captured_routing_batch(&paused),
            None,
            native_acquisition::MonoTime::ZERO,
        ),
        native_acquisition::BatchRouting::Accepted {
            preview_routed: false,
            ..
        }
    ));
    assert_eq!(preview_slot.counters().publications, 2);
    assert_eq!(core.preview_routed_batches(), 2);
    assert!(Arc::ptr_eq(&pop_production_batch(&queue), &paused));
}

#[test]
fn recorder_queue_adapter_matches_core_control_and_accounting_contracts() {
    let path = "adapter-parity.mcap";
    let configuration = NativeRecordingConfiguration::default();
    let queue = RecorderQueue::new();
    let mut core = native_acquisition::RecordingQueueCore::new();
    queue.request_raw_fatal_failure("first fatal".into());
    core.request_raw_fatal_failure("first fatal".into());
    queue.request_raw_fatal_failure("later fatal".into());
    core.request_raw_fatal_failure("later fatal".into());
    assert_eq!(
        queue.take_raw_fatal_failure(),
        core.take_raw_fatal_failure()
    );
    assert_eq!(queue.take_raw_fatal_failure(), None);
    assert_eq!(core.take_raw_fatal_failure(), None);

    queue
        .push_control(RecorderInput::Start(
            PathBuf::from(path),
            configuration.clone(),
        ))
        .unwrap();
    core.push_control(native_acquisition::RecordingQueueEntry::start(
        path,
        &configuration,
        native_acquisition::RecordingStorageHandle::new(1),
    ))
    .unwrap();
    {
        let state = queue.state.lock().unwrap();
        assert_eq!(
            state.core.recording_start_reserved(),
            core.recording_start_reserved()
        );
        assert_eq!(
            state.core.pending_control_operations(),
            core.pending_control_operations()
        );
        assert_eq!(
            state.core.queued_configuration_bytes(),
            core.queued_configuration_bytes()
        );
    }
    let duplicate_queue = queue
        .push_control(RecorderInput::Start(
            PathBuf::from(path),
            configuration.clone(),
        ))
        .unwrap_err();
    let duplicate_core = core
        .push_control(native_acquisition::RecordingQueueEntry::start(
            path,
            &configuration,
            native_acquisition::RecordingStorageHandle::new(2),
        ))
        .unwrap_err()
        .to_string();
    assert_eq!(duplicate_queue, duplicate_core);
    assert!(matches!(
        queue.wait_pop(),
        Some(RecorderItem::Input(RecorderInput::Start(_, _)))
    ));
    assert_eq!(
        core.pop().map(|entry| entry.kind()),
        Some(native_acquisition::RecordingQueueEntryKind::Start)
    );
    queue.complete_start_operation(true);
    core.complete_start_operation(true);
    {
        let state = queue.state.lock().unwrap();
        assert!(state.core.recording_start_reserved());
        assert_eq!(state.core.pending_control_operations(), 0);
        assert_eq!(state.core.queued_configuration_bytes(), 0);
        assert_eq!(
            state.core.recording_start_reserved(),
            core.recording_start_reserved()
        );
        assert_eq!(
            state.core.pending_control_operations(),
            core.pending_control_operations()
        );
        assert_eq!(
            state.core.queued_configuration_bytes(),
            core.queued_configuration_bytes()
        );
    }
    queue.release_recording_start();
    core.release_recording_start();
    assert!(!core.recording_start_reserved());

    let limited = RecorderQueue::new();
    let mut core_limited = native_acquisition::RecordingQueueCore::new();
    for _ in 0..RECORDER_QUEUE_CONTROL_LIMIT {
        limited.push_control(RecorderInput::Stop).unwrap();
        core_limited
            .push_control(native_acquisition::RecordingQueueEntry::Stop)
            .unwrap();
    }
    assert_eq!(
        limited.push_control(RecorderInput::Stop).unwrap_err(),
        core_limited
            .push_control(native_acquisition::RecordingQueueEntry::Stop)
            .unwrap_err()
            .to_string()
    );
    for _ in 0..RECORDER_QUEUE_CONTROL_LIMIT {
        assert!(matches!(
            limited.wait_pop(),
            Some(RecorderItem::Input(RecorderInput::Stop))
        ));
        limited.complete_control_operation();
        assert_eq!(
            core_limited
                .pop()
                .map(|entry| entry.kind()),
            Some(native_acquisition::RecordingQueueEntryKind::Stop)
        );
        core_limited.complete_control_operation();
    }

    let epoch = native_camera::NativeRawRecordingEpoch::from_sequence(3);
    let batch = Arc::new(PiezoBatch {
        samples: vec![PiezoSample {
            device_us: 500,
            raw: 1_000,
            host_mono_ns: 1_000_000,
        }],
    });
    limited.push_raw_piezo(epoch, Arc::clone(&batch)).unwrap();
    core_limited
        .push_raw_piezo(
            native_acquisition::RecordEpoch::from_sequence(3),
            Arc::clone(&batch),
        )
        .unwrap();
    assert_eq!(limited.pending_bytes(), core_limited.pending_bytes());
    assert_eq!(
        limited.admission_failure(),
        core_limited.admission_failure()
    );
    let oversized = Arc::new(PiezoBatch {
        samples: Vec::with_capacity(
            RAW_PIEZO_PENDING_BYTES_LIMIT / std::mem::size_of::<PiezoSample>() + 1,
        ),
    });
    assert_eq!(
        limited.push_raw_piezo(epoch, oversized.clone()).unwrap_err(),
        core_limited
            .push_raw_piezo(
                native_acquisition::RecordEpoch::from_sequence(3),
                oversized,
            )
            .unwrap_err()
            .to_string()
    );
    assert_eq!(limited.pending_bytes(), core_limited.pending_bytes());
    let Some(RecorderItem::Input(RecorderInput::RawPiezo {
        epoch: queued_epoch,
        batch: queued_batch,
    })) = limited.wait_pop()
    else {
        panic!("expected raw piezo entry");
    };
    assert_eq!(queued_epoch, epoch);
    assert!(Arc::ptr_eq(&queued_batch, &batch));
    let Some(native_acquisition::RecordingQueueEntry::RawPiezo {
        epoch: core_epoch,
        batch: core_batch,
    }) = core_limited.pop()
    else {
        panic!("expected core raw piezo entry");
    };
    assert_eq!(core_epoch.sequence(), 3);
    assert!(Arc::ptr_eq(&core_batch, &batch));
    let bytes = batch
        .retained_bytes()
        .saturating_add(RECORDING_BATCH_HANDOFF_OVERHEAD);
    limited.complete_raw_piezo_operation(bytes);
    core_limited.complete_raw_piezo_operation(bytes);
    assert_eq!(limited.pending_bytes(), 0);
    assert_eq!(limited.pending_bytes(), core_limited.pending_bytes());

    let long = format!("{}é", "x".repeat(RECORDER_ERROR_BYTES_LIMIT));
    assert_eq!(
        bounded_recording_error(long.clone()),
        native_acquisition::bounded_recording_error(long)
    );
    let path_buf = PathBuf::from(path);
    let configuration = NativeRecordingConfiguration {
        attachments: Vec::new(),
        metadata: vec![("key".into(), "value".into())],
    };
    assert_eq!(
        recorder_start_retained_bytes(&path_buf, &configuration),
        native_acquisition::recorder_start_retained_bytes(path, &configuration)
    );

    let accounted = RecorderQueue::new();
    let accounted_batch = Arc::new(NativeBatch {
        events: vec![native_stream_types::NativeEvent {
            t_us: 7,
            x: 1,
            y: 2,
            on: true,
        }],
        triggers: Vec::new(),
        sensor_clock_us: 7,
        received_at: Instant::now(),
        health: None,
    });
    let batch_bytes = accounted_batch
        .retained_bytes()
        .saturating_add(RECORDING_BATCH_HANDOFF_OVERHEAD);
    accounted
        .push_batch(Arc::clone(&accounted_batch))
        .unwrap();
    let accounted_piezo = Arc::new(PiezoBatch {
        samples: vec![PiezoSample {
            device_us: 9,
            raw: 3,
            host_mono_ns: 90,
        }],
    });
    let piezo_bytes = accounted_piezo
        .retained_bytes()
        .saturating_add(RECORDING_BATCH_HANDOFF_OVERHEAD);
    accounted
        .push_piezo(Arc::clone(&accounted_piezo))
        .unwrap();
    assert_eq!(
        accounted.pending_bytes(),
        batch_bytes.saturating_add(piezo_bytes)
    );
    {
        let state = accounted.state.lock().unwrap();
        assert!(state.core.verify_invariants().is_ok());
        let snapshot = state.core.snapshot();
        assert_eq!(snapshot.items, 2);
        assert_eq!(snapshot.queued_bytes, batch_bytes + piezo_bytes);
        assert_eq!(snapshot.pending_control_operations, 0);
    }
    assert!(matches!(
        accounted.wait_pop(),
        Some(RecorderItem::Input(RecorderInput::Batch(_)))
    ));
    accounted.complete_batch_operation(batch_bytes);
    assert!(matches!(
        accounted.wait_pop(),
        Some(RecorderItem::Input(RecorderInput::Piezo(_)))
    ));
    accounted.complete_batch_operation(piezo_bytes);
    assert_eq!(accounted.pending_bytes(), 0);

    let overflow_queue = RecorderQueue::new();
    let overflow_native = Arc::new(NativeBatch {
        events: Vec::with_capacity(
            RECORDING_PENDING_BYTES_LIMIT / std::mem::size_of::<NativeEvent>() + 1,
        ),
        triggers: Vec::new(),
        sensor_clock_us: 1,
        received_at: Instant::now(),
        health: None,
    });
    let overflow_error = overflow_queue
        .push_batch(overflow_native)
        .expect_err("oversized production batch must fail admission");
    let mut overflow_core = native_acquisition::RecordingQueueCore::new();
    let core_overflow_error = overflow_core
        .push_batch(Arc::new(native_acquisition::CapturedBatch {
            events: Vec::with_capacity(
                RECORDING_PENDING_BYTES_LIMIT / std::mem::size_of::<NativeEvent>() + 1,
            ),
            triggers: Vec::new(),
            sensor_clock_us: 1,
            received_monotonic_ns: 1,
            health: None,
        }))
        .expect_err("oversized core batch must fail admission")
        .to_string();
    assert_eq!(overflow_error, core_overflow_error);
    assert_eq!(overflow_queue.pending_bytes(), 0);
    assert_eq!(
        overflow_queue.admission_failure(),
        overflow_core.admission_failure()
    );
    let production_overflow_snapshot = overflow_queue.state.lock().unwrap().core.snapshot();
    let core_overflow_snapshot = overflow_core.snapshot();
    assert_eq!(
        production_overflow_snapshot.items,
        core_overflow_snapshot.items
    );
    assert_eq!(
        production_overflow_snapshot.pending_control_operations,
        core_overflow_snapshot.pending_control_operations
    );
    assert_eq!(
        production_overflow_snapshot.admission_failure,
        core_overflow_snapshot.admission_failure
    );
    assert!(matches!(
        overflow_queue.wait_pop(),
        Some(RecorderItem::Input(RecorderInput::Abort(_)))
    ));
    assert!(matches!(
        overflow_core.pop(),
        Some(native_acquisition::RecordingQueueEntry::Abort(_))
    ));

    let shutdown_queue = RecorderQueue::new();
    let mut shutdown_core = native_acquisition::RecordingQueueCore::new();
    shutdown_queue.close_for_shutdown(Some("teardown failure".into()));
    shutdown_core.close_for_shutdown(Some("teardown failure".into()));
    assert_eq!(
        shutdown_queue.take_unreported_failure(),
        shutdown_core.take_unreported_failure()
    );
    assert_eq!(
        shutdown_queue.admission_failure(),
        shutdown_core.admission_failure()
    );
    assert_eq!(
        shutdown_queue.has_pending_control_operations(),
        shutdown_core.has_pending_control_operations()
    );
    assert_eq!(
        shutdown_queue.push_control(RecorderInput::Stop).unwrap_err(),
        shutdown_core
            .push_control(native_acquisition::RecordingQueueEntry::Stop)
            .unwrap_err()
            .to_string()
    );
    assert!(matches!(
        shutdown_queue.wait_pop(),
        Some(RecorderItem::Input(RecorderInput::Abort(_)))
    ));
    assert!(matches!(
        shutdown_core.pop(),
        Some(native_acquisition::RecordingQueueEntry::Abort(_))
    ));
    assert!(shutdown_queue.wait_pop().is_none());
    assert!(shutdown_core.pop().is_none());

    let reserve_info = NativeDeviceInfo {
        name: "synthetic".into(),
        serial: "serial".into(),
        width: 1,
        height: 1,
    };
    let reserve_queue = RecorderQueue::new();
    let expected_reserve = {
        let state = reserve_queue.state.lock().unwrap();
        RECORDING_PENDING_BYTES_LIMIT
            .saturating_add(RAW_PIEZO_PENDING_BYTES_LIMIT)
            .saturating_add(
                state
                    .core
                    .capacity()
                    .saturating_mul(std::mem::size_of::<RecorderInput>()),
            )
            .saturating_add(native_acquisition::RECORDER_QUEUE_FIXED_RESERVE_BYTES)
            .saturating_add(std::mem::size_of::<NativeDeviceInfo>())
            .saturating_add(reserve_info.name.capacity())
            .saturating_add(reserve_info.serial.capacity())
    };
    assert_eq!(
        reserve_queue.external_reserve_bytes(&reserve_info),
        expected_reserve
    );
}

#[test]
fn output_bus_adapter_matches_core_ordering_and_failure_publication() {
    use native_acquisition::{FailureCategory, MonoTime, OutputBusCore, OutputLimits};

    let bus = OutputBus::default();
    let mut core = OutputBusCore::new(OutputLimits::default());
    bus.publish_critical(vec![1]).unwrap();
    core.publish_critical(vec![1]).unwrap();
    assert!(!bus.publish_frame(vec![2]));
    assert!(!core.publish_frame(vec![2]));
    assert!(!bus.publish_piezo(vec![3]));
    assert!(!core.publish_piezo(vec![3]));
    bus.publish_recording_failure(
        crate::diagnostic_category::DiagnosticCategory::RecordingOverflow,
        "overflow",
    )
    .unwrap();
    core.publish_recording_failure(
        FailureCategory::RecordingOverflow,
        "overflow",
        MonoTime::ZERO,
    )
    .unwrap();
    let production_counters = bus.diagnostics_counters();
    let core_counters = core.diagnostics_counters();
    assert_eq!(production_counters.requested, core_counters.requested);
    assert_eq!(production_counters.published, core_counters.published);
    assert_eq!(production_counters.coalesced, core_counters.coalesced);
    assert_eq!(production_counters.forced, core_counters.forced);
    bus.publish_terminal(vec![9]).unwrap();
    core.publish_terminal(vec![9], MonoTime::ZERO).unwrap();
    assert_eq!(bus.lifecycle(), QueueLifecycle::Closed);
    assert_eq!(core.lifecycle(), QueueLifecycle::Closed);

    let mut production_packets = Vec::new();
    while let Some(item) = bus.wait_next() {
        match item {
            OutputItem::Packet(packet) => production_packets.push(packet),
            OutputItem::Diagnostics(ticket) => bus.complete_diagnostics(ticket),
        }
    }
    let mut core_packets = Vec::new();
    let now = MonoTime::from_nanoseconds(u64::MAX);
    while let Some(item) = core.next_item(now) {
        match item {
            OutputItem::Packet(packet) => core_packets.push(packet),
            OutputItem::Diagnostics(ticket) => core.complete_diagnostics(now, ticket),
        }
    }
    assert_eq!(production_packets, core_packets);
    assert_eq!(production_packets.len(), 3);
    assert_eq!(
        production_packets[0],
        error_packet(
            crate::diagnostic_category::DiagnosticCategory::RecordingOverflow,
            "overflow",
        )
        .unwrap()
    );
    assert_eq!(production_packets[1], vec![1]);
    assert_eq!(production_packets[2], vec![9]);
    assert_eq!(bus.output_failure(), None);
    assert_eq!(core.output_failure(), None);
    assert_eq!(
        bus.diagnostics_counters().published,
        core.diagnostics_counters().published
    );
    assert_eq!(
        bus.diagnostics_counters().forced,
        core.diagnostics_counters().forced
    );
}

#[test]
fn preview_slot_adapter_matches_core_replace_latest_slot() {
    let slot = LatestSlot::<PreviewInput>::new();
    let mut core = native_acquisition::ReplaceLatestSlot::<PreviewInput>::new(
        native_acquisition::PREVIEW_SLOT_BYTES_LIMIT,
    );
    let input = || PreviewInput {
        batch: None,
        settings: PreviewSettings::default(),
    };
    assert!(slot.publish(input()).unwrap().is_none());
    assert!(core.publish(input()).unwrap().is_none());
    assert!(slot.publish(input()).unwrap().is_some());
    assert!(core.publish(input()).unwrap().is_some());
    let adapter = slot.counters();
    let reference = core.counters();
    assert_eq!(adapter.publications, reference.publications);
    assert_eq!(adapter.replacements, reference.replacements);
    assert_eq!(adapter.pending_bytes, reference.pending_bytes);
    assert_eq!(adapter.pending_items, reference.pending_items);
    assert!(slot.take().is_some());
    assert!(core.take().is_some());
    assert_eq!(slot.counters().takes, core.counters().takes);
    assert!(slot.wait_take_timeout(Duration::ZERO).is_none());
    slot.publish(input()).unwrap();
    core.publish(input()).unwrap();
    assert!(slot.wait_take_timeout(Duration::ZERO).is_some());
    assert!(core.take().is_some());
    assert_eq!(slot.counters().takes, core.counters().takes);
    slot.close();
    core.close();
    assert!(slot.publish(input()).is_err());
    assert!(core.publish(input()).is_err());
    assert!(slot.counters().closed);
    assert!(core.counters().closed);
    assert!(slot.wait_take_timeout(Duration::ZERO).is_none());
}

#[test]
fn piezo_spool_adapter_matches_native_piezo_seam_and_cleanup() {
    let scratch = ScratchDirectory::new();
    let adapter_destination = scratch.path().join("adapter-spool.mcap");
    let native_destination = scratch.path().join("native-spool.mcap");
    assert_eq!(
        piezo_spool_path(&adapter_destination),
        native_piezo::spool_path(&adapter_destination)
    );
    let batches = [piezo_batch_fixture(), later_piezo_batch(1)];
    let mut adapter = PiezoSpoolWriter::open(&adapter_destination).unwrap();
    let mut native = native_piezo::PiezoSpoolWriter::open(&native_destination).unwrap();
    for batch in &batches {
        adapter.append(batch).unwrap();
        native.append(batch).unwrap();
    }
    adapter.finish().unwrap();
    native.finish().unwrap();
    let adapter_path = piezo_spool_path(&adapter_destination);
    let native_path = native_piezo::spool_path(&native_destination);
    let adapter_bytes = std::fs::read(&adapter_path).unwrap();
    let native_bytes = std::fs::read(&native_path).unwrap();
    assert_eq!(adapter_bytes, native_bytes);
    let adapter_summary = native_piezo::read_spool(&adapter_path).unwrap();
    let native_summary = native_piezo::read_spool(&native_path).unwrap();
    assert_eq!(adapter_summary.records, native_summary.records);
    assert_eq!(adapter_summary.payload_bytes, native_summary.payload_bytes);
    assert_eq!(adapter_summary.file_bytes, native_summary.file_bytes);
    remove_piezo_spool(&adapter_destination);
    assert!(!adapter_path.exists());
    remove_piezo_spool(&adapter_destination);
    assert!(!adapter_path.exists());

    let preserved_destination = scratch.path().join("preserved-spool.mcap");
    let mut preserved = PiezoSpoolWriter::open(&preserved_destination).unwrap();
    preserved.append(&batches[0]).unwrap();
    preserved.preserve().unwrap();
    let preserved_path = piezo_spool_path(&preserved_destination);
    assert!(preserved_path.exists());
    let preserved_summary = native_piezo::read_spool(&preserved_path).unwrap();
    assert_eq!(preserved_summary.records, 1);
    remove_piezo_spool(&preserved_destination);
    assert!(!preserved_path.exists());
}
