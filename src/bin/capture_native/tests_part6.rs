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

fn pop_production_batch(
    queue: &RecorderQueue,
) -> Result<Arc<NativeBatch>, Box<dyn std::error::Error>> {
    let Some(RecorderItem::Input(RecorderInput::Batch(batch))) = queue.wait_pop() else {
        return Err(io::Error::other("expected a queued production batch").into());
    };
    let bytes = batch
        .retained_bytes()
        .saturating_add(RECORDING_BATCH_HANDOFF_OVERHEAD);
    queue.complete_batch_operation(bytes);
    Ok(batch)
}

fn lock_queue_state(
    queue: &RecorderQueue,
) -> Result<std::sync::MutexGuard<'_, RecorderQueueState>, io::Error> {
    let (guard, poison) = crate::mutex_poison::lock_recovering(
        &queue.state,
        crate::mutex_poison::MutexScope::RecorderQueue,
    );
    if let Some(poison) = poison {
        return Err(io::Error::other(poison.to_string()));
    }
    Ok(guard)
}

#[test]
fn acquisition_adapter_matches_core_routing_counters_and_clock_fence(
) -> Result<(), Box<dyn std::error::Error>> {
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = Arc::new(OutputBus::default());
    let preview_slot = Arc::new(LatestSlot::new());
    let mut preview_settings = PreviewSettings::default();
    let queue = RecorderQueue::new();
    let mut recording = RecordingRuntime::default();
    recording.activate_request();
    let mut last_diagnostic_clock_us = 0;
    let mut hot_pixel =
        HotPixelRuntime::new(capture_protocol_core::HotPixelProfileState::Legacy)?;
    let mut core = native_acquisition::AcquisitionCore::new(
        native_acquisition::HotPixelRuntime::new(
            capture_protocol_core::HotPixelProfileState::Legacy,
        )?,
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
        .map_err(|failure| PreviewParityError::Unexpected(format!(
            "production routing rejected first batch: {}",
            failure.message
        )))?,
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
        let snapshot = lock_preview_stats(&stats)?;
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
    assert!(Arc::ptr_eq(&pop_production_batch(&queue)?, &first));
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
        .map_err(|failure| PreviewParityError::Unexpected(format!(
            "production routing rejected second batch: {}",
            failure.message
        )))?,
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
    assert_eq!(
        lock_preview_stats(&stats)?.acquisition.total_events,
        6
    );
    assert_eq!(preview_slot.counters().publications, 2);
    assert_eq!(core.preview_routed_batches(), 2);
    assert_eq!(
        bus.diagnostics_counters().requested,
        core.diagnostics_requested()
    );
    assert_eq!(core.diagnostics_requested(), 1);
    assert!(Arc::ptr_eq(&pop_production_batch(&queue)?, &second));

    let regression = Arc::new(native_routing_batch(50, 1));
    let production_error = match route_production_read(
        &stats,
        &bus,
        &preview_slot,
        &preview_settings,
        &queue,
        &mut recording,
        &mut last_diagnostic_clock_us,
        &mut hot_pixel,
        Ok(NativeCameraRead::Batch(Arc::clone(&regression))),
    ) {
        Ok(progress) => {
            return Err(PreviewParityError::Unexpected(format!(
                "clock regression was accepted as {progress:?}"
            ))
            .into());
        }
        Err(error) => error,
    };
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
        .map_err(|failure| PreviewParityError::Unexpected(format!(
            "production routing rejected paused batch: {}",
            failure.message
        )))?,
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
    assert!(Arc::ptr_eq(&pop_production_batch(&queue)?, &paused));
    Ok(())
}

#[test]
fn recorder_queue_adapter_matches_core_control_and_accounting_contracts(
) -> Result<(), Box<dyn std::error::Error>> {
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

    queue.push_control(RecorderInput::Start(
        PathBuf::from(path),
        configuration.clone(),
    ))?;
    core.push_control(native_acquisition::RecordingQueueEntry::start(
        path,
        &configuration,
        native_acquisition::RecordingStorageHandle::new(1),
    ))?;
    {
        let state = lock_queue_state(&queue)?;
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
    let duplicate_queue = match queue.push_control(RecorderInput::Start(
        PathBuf::from(path),
        configuration.clone(),
    )) {
        Ok(()) => return Err(io::Error::other("duplicate queue start accepted").into()),
        Err(error) => error,
    };
    let duplicate_core = match core.push_control(
        native_acquisition::RecordingQueueEntry::start(
            path,
            &configuration,
            native_acquisition::RecordingStorageHandle::new(2),
        ),
    ) {
        Ok(()) => return Err(io::Error::other("duplicate core start accepted").into()),
        Err(error) => error,
    };
    assert_eq!(duplicate_queue, duplicate_core);
    assert_eq!(
        duplicate_queue.to_string(),
        duplicate_core.to_string()
    );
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
        let state = lock_queue_state(&queue)?;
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
        limited.push_control(RecorderInput::Stop)?;
        core_limited
            .push_control(native_acquisition::RecordingQueueEntry::Stop)?;
    }
    let limited_error = match limited.push_control(RecorderInput::Stop) {
        Ok(()) => return Err(io::Error::other("full control queue accepted stop").into()),
        Err(error) => error,
    };
    let core_limited_error = match core_limited
        .push_control(native_acquisition::RecordingQueueEntry::Stop)
    {
        Ok(()) => return Err(io::Error::other("full core control queue accepted stop").into()),
        Err(error) => error,
    };
    assert_eq!(limited_error, core_limited_error);
    assert_eq!(
        limited_error.to_string(),
        core_limited_error.to_string()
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
    limited.push_raw_piezo(epoch, Arc::clone(&batch))?;
    core_limited.push_raw_piezo(
        native_acquisition::RecordEpoch::from_sequence(3),
        Arc::clone(&batch),
    )?;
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
    let oversized_error =
        match limited.push_raw_piezo(epoch, oversized.clone()) {
            Ok(()) => {
                return Err(io::Error::other("oversized raw piezo batch accepted").into());
            }
            Err(error) => error,
        };
    let core_oversized_error = match core_limited.push_raw_piezo(
        native_acquisition::RecordEpoch::from_sequence(3),
        oversized,
    ) {
        Ok(()) => {
            return Err(io::Error::other("oversized core raw piezo batch accepted").into());
        }
        Err(error) => error,
    };
    assert_eq!(oversized_error, core_oversized_error);
    assert_eq!(
        oversized_error.to_string(),
        core_oversized_error.to_string()
    );
    assert_eq!(limited.pending_bytes(), core_limited.pending_bytes());
    let Some(RecorderItem::Input(RecorderInput::RawPiezo {
        epoch: queued_epoch,
        batch: queued_batch,
    })) = limited.wait_pop()
    else {
        return Err(io::Error::other("expected raw piezo entry").into());
    };
    assert_eq!(queued_epoch, epoch);
    assert!(Arc::ptr_eq(&queued_batch, &batch));
    let Some(native_acquisition::RecordingQueueEntry::RawPiezo {
        epoch: core_epoch,
        batch: core_batch,
    }) = core_limited.pop()
    else {
        return Err(io::Error::other("expected core raw piezo entry").into());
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
    accounted.push_batch(Arc::clone(&accounted_batch))?;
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
    accounted.push_piezo(Arc::clone(&accounted_piezo))?;
    assert_eq!(
        accounted.pending_bytes(),
        batch_bytes.saturating_add(piezo_bytes)
    );
    {
        let state = lock_queue_state(&accounted)?;
        assert_eq!(state.core.verify_invariants(), Ok(()));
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
    let overflow_error = match overflow_queue.push_batch(overflow_native) {
        Ok(()) => {
            return Err(io::Error::other("oversized production batch was admitted").into());
        }
        Err(error) => error,
    };
    let mut overflow_core = native_acquisition::RecordingQueueCore::new();
    let core_overflow_error = match overflow_core.push_batch(Arc::new(
        native_acquisition::CapturedBatch {
            events: Vec::with_capacity(
                RECORDING_PENDING_BYTES_LIMIT / std::mem::size_of::<NativeEvent>() + 1,
            ),
            triggers: Vec::new(),
            sensor_clock_us: 1,
            received_monotonic_ns: 1,
            health: None,
        },
    )) {
        Ok(()) => {
            return Err(io::Error::other("oversized core batch was admitted").into());
        }
        Err(error) => error,
    };
    assert_eq!(overflow_error, core_overflow_error);
    assert_eq!(
        overflow_error.to_string(),
        core_overflow_error.to_string()
    );
    assert!(matches!(
        &overflow_error,
        native_acquisition::QueueError::PendingBytesExceeded { .. }
    ));
    assert_eq!(overflow_queue.pending_bytes(), 0);
    assert_eq!(
        overflow_queue.admission_failure(),
        overflow_core.admission_failure()
    );
    let production_overflow_snapshot = lock_queue_state(&overflow_queue)?.core.snapshot();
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
    let shutdown_error = match shutdown_queue.push_control(RecorderInput::Stop) {
        Ok(()) => {
            return Err(io::Error::other("closed shutdown queue accepted stop").into());
        }
        Err(error) => error,
    };
    let core_shutdown_error = match shutdown_core
        .push_control(native_acquisition::RecordingQueueEntry::Stop)
    {
        Ok(()) => {
            return Err(io::Error::other("closed core shutdown queue accepted stop").into());
        }
        Err(error) => error,
    };
    assert_eq!(shutdown_error, core_shutdown_error);
    assert_eq!(
        shutdown_error.to_string(),
        core_shutdown_error.to_string()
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
        let state = lock_queue_state(&reserve_queue)?;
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
    Ok(())
}

#[test]
fn recorder_queue_poison_returns_typed_error_and_latches_admission_failure(
) -> Result<(), Box<dyn std::error::Error>> {
    use crate::mutex_poison::{MutexPoison, MutexScope};

    let queue = RecorderQueue::new();
    poison_preview_test_mutex(&queue.state)?;
    let expected_poison = MutexPoison::new(MutexScope::RecorderQueue);
    let error = match queue.push_control(RecorderInput::Stop) {
        Ok(()) => return Err(io::Error::other("poisoned queue accepted stop").into()),
        Err(error) => error,
    };
    assert_eq!(
        error,
        native_acquisition::QueueError::ReportedFailure {
            message: expected_poison.to_string(),
        }
    );
    assert_eq!(queue.lock_poison(), Some(expected_poison.clone()));
    let admission = queue
        .admission_failure()
        .ok_or_else(|| io::Error::other("poisoned queue did not latch admission failure"))?;
    assert!(admission.contains("recorder queue"), "{admission}");
    let next_error = match queue.push_batch(Arc::new(NativeBatch {
        events: Vec::new(),
        triggers: Vec::new(),
        sensor_clock_us: 1,
        received_at: Instant::now(),
        health: None,
    })) {
        Ok(()) => return Err(io::Error::other("poisoned queue accepted a batch").into()),
        Err(error) => error,
    };
    assert_eq!(
        next_error,
        native_acquisition::QueueError::ReportedFailure {
            message: expected_poison.to_string(),
        }
    );
    Ok(())
}

#[test]
fn output_bus_adapter_matches_core_ordering_and_failure_publication(
) -> Result<(), Box<dyn std::error::Error>> {
    use native_acquisition::{FailureCategory, MonoTime, OutputBusCore, OutputLimits};

    let bus = OutputBus::default();
    let mut core = OutputBusCore::new(OutputLimits::default());
    bus.publish_critical(vec![1]).map_err(io::Error::other)?;
    core.publish_critical(vec![1])?;
    assert!(!bus.publish_frame(vec![2]));
    assert!(!core.publish_frame(vec![2]));
    assert!(!bus.publish_piezo(vec![3]));
    assert!(!core.publish_piezo(vec![3]));
    bus.publish_recording_failure(
        crate::diagnostic_category::DiagnosticCategory::RecordingOverflow,
        "overflow",
    )
    .map_err(io::Error::other)?;
    core.publish_recording_failure(
        FailureCategory::RecordingOverflow,
        "overflow",
        MonoTime::ZERO,
    )?;
    let production_counters = bus.diagnostics_counters();
    let core_counters = core.diagnostics_counters();
    assert_eq!(production_counters.requested, core_counters.requested);
    assert_eq!(production_counters.published, core_counters.published);
    assert_eq!(production_counters.coalesced, core_counters.coalesced);
    assert_eq!(production_counters.forced, core_counters.forced);
    bus.publish_terminal(vec![9]).map_err(io::Error::other)?;
    core.publish_terminal(vec![9], MonoTime::ZERO)?;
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
        production_packets.first(),
        Some(
            &error_packet(
                crate::diagnostic_category::DiagnosticCategory::RecordingOverflow,
                "overflow",
            )
            .map_err(io::Error::other)?
        )
    );
    assert_eq!(production_packets.get(1), Some(&vec![1]));
    assert_eq!(production_packets.get(2), Some(&vec![9]));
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
    Ok(())
}

#[test]
fn preview_slot_adapter_matches_core_replace_latest_slot(
) -> Result<(), Box<dyn std::error::Error>> {
    use native_acquisition::SlotError;

    let slot = LatestSlot::<PreviewInput>::new();
    let mut core = native_acquisition::ReplaceLatestSlot::<PreviewInput>::new(
        native_acquisition::PREVIEW_SLOT_BYTES_LIMIT,
    );
    let input = || PreviewInput {
        batch: None,
        settings: PreviewSettings::default(),
    };
    let first_adapter = slot.publish(input()).map_err(|error| {
        PreviewParityError::Unexpected(format!("preview slot rejected input: {error:?}"))
    })?;
    assert!(first_adapter.is_none());
    let first_core = core.publish(input()).map_err(|error| {
        PreviewParityError::Unexpected(format!("core preview slot rejected input: {error:?}"))
    })?;
    assert!(first_core.is_none());
    let replaced_adapter = slot.publish(input()).map_err(|error| {
        PreviewParityError::Unexpected(format!("preview slot rejected replacement: {error:?}"))
    })?;
    assert!(replaced_adapter.is_some());
    let replaced_core = core.publish(input()).map_err(|error| {
        PreviewParityError::Unexpected(format!("core preview slot rejected replacement: {error:?}"))
    })?;
    assert!(replaced_core.is_some());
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
    slot.publish(input()).map_err(|error| {
        PreviewParityError::Unexpected(format!("preview slot rejected input: {error:?}"))
    })?;
    core.publish(input()).map_err(|error| {
        PreviewParityError::Unexpected(format!("core preview slot rejected input: {error:?}"))
    })?;
    assert!(slot.wait_take_timeout(Duration::ZERO).is_some());
    assert!(core.take().is_some());
    assert_eq!(slot.counters().takes, core.counters().takes);
    slot.close();
    core.close();
    let adapter_closed = slot.publish(input()).err().ok_or_else(|| {
        PreviewParityError::Unexpected("closed preview slot accepted input".into())
    })?;
    assert_eq!(adapter_closed, SlotError::Closed);
    let core_closed = core.publish(input()).err().ok_or_else(|| {
        PreviewParityError::Unexpected("closed core preview slot accepted input".into())
    })?;
    assert_eq!(core_closed, SlotError::Closed);
    assert!(slot.counters().closed);
    assert!(core.counters().closed);
    assert!(slot.wait_take_timeout(Duration::ZERO).is_none());
    Ok(())
}

#[test]
fn production_recording_storage_adapter_records_raw_and_live_mcap(
) -> Result<(), Box<dyn std::error::Error>> {
    use native_stream_types::NativeTrigger;

    let scratch = ScratchDirectory::new();
    let destination = scratch.path().join("adapter-live.mcap");
    let raw_path = raw_evidence_path(&destination).map_err(io::Error::other)?;
    let request = native_acquisition::RecordingStorageRequest {
        recording_path: destination.to_string_lossy().into_owned(),
        raw_path: raw_path.to_string_lossy().into_owned(),
        info: raw_test_info(),
        model: native_acquisition::CameraModelId::new("prophesee_evk4"),
        configuration: raw_test_configuration(),
    };
    let mut storage = ProductionRecordingStorage::new();
    let handle = storage.create_recording(&request)?;
    storage.open_piezo_spool(handle)?;
    let piezo = piezo_batch_fixture();
    storage.append_piezo_spool(handle, &piezo)?;
    storage.admit_raw_block(
        handle,
        native_acquisition::RawBlockReceipt {
            unix_ns: 1_000,
            monotonic_ns: 2_000,
        },
        &[0x11, 0x22, 0x33, 0x44],
    )?;
    let batch = native_acquisition::CapturedBatch {
        events: vec![
            NativeEvent {
                t_us: 100,
                x: 10,
                y: 20,
                on: true,
            },
            NativeEvent {
                t_us: 101,
                x: 11,
                y: 21,
                on: false,
            },
        ],
        triggers: vec![NativeTrigger {
            t_us: 102,
            id: 3,
            rising: true,
        }],
        sensor_clock_us: 102,
        received_monotonic_ns: 1_000,
        health: None,
    };
    storage.submit_mcap_batch(handle, &batch, 1_000)?;
    storage.submit_mcap_piezo(handle, &piezo, 1_000)?;
    let raw_receipt = storage.finish_raw(handle, None, 2_500);
    assert!(raw_receipt.complete);
    assert!(raw_receipt.failure.is_none());
    assert_eq!(raw_receipt.blocks_admitted, 1);
    assert_eq!(raw_receipt.blocks_written, 1);
    storage.finish_piezo_spool(handle)?;
    let mcap_receipt = storage.finish_mcap(handle, 2_500)?;
    assert_eq!(mcap_receipt.events_written, 2);
    assert_eq!(mcap_receipt.triggers_written, 1);
    assert_eq!(mcap_receipt.piezo_samples_written, 2);
    assert!(mcap_receipt.bytes_written > 0);
    let artifact = storage
        .artifact_bytes(handle)
        .ok_or_else(|| io::Error::other("missing recorded artifact bytes"))?;
    assert_eq!(artifact.len() as u64, mcap_receipt.bytes_written);
    assert_eq!(
        std::fs::metadata(&destination)?.len(),
        mcap_receipt.bytes_written
    );
    let recovered = native_raw_evt3::RecoveredRecording::read(&raw_path)?;
    assert!(matches!(
        recovered.outcome,
        native_raw_evt3::RecoveryOutcome::Complete(_)
    ));
    assert_eq!(recovered.blocks.len(), 1);
    Ok(())
}

#[test]
fn production_recording_storage_adapter_derives_and_propagates_typed_errors(
) -> Result<(), Box<dyn std::error::Error>> {
    let scratch = ScratchDirectory::new();
    let destination = scratch.path().join("adapter-derived.mcap");
    let raw_path = raw_evidence_path(&destination).map_err(io::Error::other)?;
    let request = native_acquisition::RecordingStorageRequest {
        recording_path: destination.to_string_lossy().into_owned(),
        raw_path: raw_path.to_string_lossy().into_owned(),
        info: raw_test_info(),
        model: native_acquisition::CameraModelId::new("prophesee_evk4"),
        configuration: raw_test_configuration(),
    };
    let mut storage = ProductionRecordingStorage::new();
    let handle = storage.create_recording(&request)?;
    let missing = match storage.mark_mcap_incomplete(
        native_acquisition::RecordingStorageHandle::new(999),
        "missing",
    ) {
        Ok(()) => return Err(io::Error::other("unknown handle was accepted").into()),
        Err(error) => error,
    };
    assert_eq!(
        missing.operation(),
        native_acquisition::RecordingStorageOperation::MarkMcapIncomplete
    );
    assert!(matches!(
        missing.failure(),
        native_acquisition::RecordingStorageFailure::UnknownHandle { .. }
    ));
    storage.open_piezo_spool(handle)?;
    let piezo = piezo_batch_fixture();
    storage.append_piezo_spool(handle, &piezo)?;
    storage.finish_piezo_spool(handle)?;
    let payload: Vec<u8> = [0x6005u16, 0x0009, 0x2811, 0x2012, 0xA301, 0xA500]
        .iter()
        .flat_map(|word| word.to_le_bytes())
        .collect();
    storage.admit_raw_block(
        handle,
        native_acquisition::RawBlockReceipt {
            unix_ns: 1_000,
            monotonic_ns: 2_000,
        },
        &payload,
    )?;
    let raw_receipt = storage.finish_raw(handle, None, 2_000);
    assert!(raw_receipt.complete);
    let repeated = storage.finish_raw(handle, None, 2_000);
    assert!(!repeated.complete);
    assert!(matches!(
        repeated.failure.as_ref().map(|error| error.failure()),
        Some(native_acquisition::RecordingStorageFailure::RawRecordingFinalized)
    ));
    let zero = match storage.derive_mcap_from_raw(handle, 0) {
        Ok(_) => return Err(io::Error::other("zero completion timestamp derived").into()),
        Err(error) => error,
    };
    assert_eq!(
        zero.operation(),
        native_acquisition::RecordingStorageOperation::DeriveMcapFromRaw
    );
    assert!(matches!(
        zero.failure(),
        native_acquisition::RecordingStorageFailure::RawDerivation {
            source: native_acquisition::RawEvidenceDerivationError::CompletionTimestampZero
        }
    ));
    storage.mark_mcap_incomplete(handle, "derived MCAP failed")?;
    let marked = match storage.finish_mcap(handle, 2_000) {
        Ok(_) => return Err(io::Error::other("marked MCAP finalized").into()),
        Err(error) => error,
    };
    assert!(matches!(
        marked.failure(),
        native_acquisition::RecordingStorageFailure::McapMarkedIncomplete { reason }
            if reason.as_str() == "derived MCAP failed"
    ));
    storage.abandon_mcap(handle, "derived MCAP failed")?;
    assert!(!destination.exists());
    let derived = storage.derive_mcap_from_raw(handle, 2_000)?;
    assert_eq!(derived.events_written, 2);
    assert_eq!(derived.triggers_written, 2);
    assert_eq!(derived.piezo_samples_written, 2);
    assert_eq!(
        std::fs::metadata(&destination)?.len(),
        derived.bytes_written
    );
    let invalid_path = match storage.remove_piezo_spool("../escape.mcap") {
        Ok(()) => return Err(io::Error::other("parent path accepted").into()),
        Err(error) => error,
    };
    assert_eq!(
        invalid_path.operation(),
        native_acquisition::RecordingStorageOperation::RemovePiezoSpool
    );
    assert!(matches!(
        invalid_path.failure(),
        native_acquisition::RecordingStorageFailure::InvalidPath { path, .. }
            if path.as_str() == "../escape.mcap"
    ));
    assert_eq!(
        invalid_path.downcast_source::<crate::recording_storage::StoragePathError>(),
        Some(&crate::recording_storage::StoragePathError::ParentComponent)
    );
    let abort_destination = scratch.path().join("adapter-abort.mcap");
    let abort_raw = raw_evidence_path(&abort_destination).map_err(io::Error::other)?;
    let abort_request = native_acquisition::RecordingStorageRequest {
        recording_path: abort_destination.to_string_lossy().into_owned(),
        raw_path: abort_raw.to_string_lossy().into_owned(),
        info: raw_test_info(),
        model: native_acquisition::CameraModelId::new("prophesee_evk4"),
        configuration: raw_test_configuration(),
    };
    let abort_handle = storage.create_recording(&abort_request)?;
    let aborted = storage.finish_raw(
        abort_handle,
        Some(native_acquisition::RawStorageAbort::Operator),
        3_000,
    );
    assert!(!aborted.complete);
    assert!(matches!(
        aborted.failure.as_ref().map(|error| error.failure()),
        Some(native_acquisition::RecordingStorageFailure::RawRecordingAborted {
            abort: native_acquisition::RawStorageAbort::Operator
        })
    ));
    Ok(())
}

#[test]
fn production_recording_storage_adapter_isolates_handles_and_cleanup(
) -> Result<(), Box<dyn std::error::Error>> {
    let scratch = ScratchDirectory::new();
    let first_destination = scratch.path().join("adapter-first.mcap");
    let second_destination = scratch.path().join("adapter-second.mcap");
    let request = |destination: &Path, raw: &Path| {
        native_acquisition::RecordingStorageRequest {
            recording_path: destination.to_string_lossy().into_owned(),
            raw_path: raw.to_string_lossy().into_owned(),
            info: raw_test_info(),
            model: native_acquisition::CameraModelId::new("prophesee_evk4"),
            configuration: raw_test_configuration(),
        }
    };
    let first_raw = raw_evidence_path(&first_destination).map_err(io::Error::other)?;
    let second_raw = raw_evidence_path(&second_destination).map_err(io::Error::other)?;
    let mut storage = ProductionRecordingStorage::new();
    let first = storage.create_recording(&request(&first_destination, &first_raw))?;
    let second = storage.create_recording(&request(&second_destination, &second_raw))?;
    storage.open_piezo_spool(first)?;
    storage.append_piezo_spool(first, &piezo_batch_fixture())?;
    storage.open_piezo_spool(second)?;
    storage.append_piezo_spool(second, &later_piezo_batch(1))?;
    storage.discard_piezo_spool(first)?;
    assert!(!piezo_spool_path(&first_destination).exists());
    storage.finish_piezo_spool(second)?;
    assert!(piezo_spool_path(&second_destination).exists());
    storage.admit_raw_block(
        second,
        native_acquisition::RawBlockReceipt {
            unix_ns: 1_000,
            monotonic_ns: 2_000,
        },
        &[0x11, 0x22, 0x33, 0x44],
    )?;
    let first_raw_receipt = storage.finish_raw(first, None, 2_000);
    assert!(first_raw_receipt.complete);
    let second_raw_receipt = storage.finish_raw(second, None, 2_000);
    assert!(second_raw_receipt.complete);
    storage.finish_mcap(first, 2_000)?;
    storage.finish_mcap(second, 2_000)?;
    assert!(first_destination.exists());
    assert!(second_destination.exists());
    storage.remove_piezo_spool(second_destination.to_string_lossy().as_ref())?;
    assert!(!piezo_spool_path(&second_destination).exists());
    assert!(first_destination.exists());
    Ok(())
}

#[test]
fn production_recording_storage_adapter_recovery_preserves_typed_derivation_failure(
) -> Result<(), Box<dyn std::error::Error>> {
    let scratch = ScratchDirectory::new();
    let destination = scratch.path().join("adapter-recovery-failure.mcap");
    let (raw_path, receipt) = write_complete_raw_fixture(&destination);
    assert!(matches!(receipt.outcome, RawEvt3Outcome::Complete(_)));
    let raw_before = std::fs::read(&raw_path)?;
    std::fs::write(piezo_spool_path(&destination), [1_u8, 2, 3])?;
    let error = match crate::recording_storage::recover_derived_mcap_paths(
        &destination,
        &raw_path,
    ) {
        Ok(_) => return Err(io::Error::other("corrupt spool recovery succeeded").into()),
        Err(error) => error,
    };
    assert_eq!(
        error.operation(),
        native_acquisition::RecordingStorageOperation::DeriveMcapFromRaw
    );
    assert!(matches!(
        error.failure(),
        native_acquisition::RecordingStorageFailure::Finalization { .. }
    ));
    assert!(
        error
            .downcast_source::<prophesee_events::raw_evt3::DerivationError>()
            .is_some()
    );
    assert_eq!(std::fs::read(&raw_path)?, raw_before);
    assert!(piezo_spool_path(&destination).exists());
    assert!(!destination.exists());
    Ok(())
}

#[test]
fn production_recording_storage_adapter_matches_native_raw_receipts_and_derivation(
) -> Result<(), Box<dyn std::error::Error>> {
    let scratch = ScratchDirectory::new();
    let destination = scratch.path().join("adapter-parity.mcap");
    let raw_path = raw_evidence_path(&destination).map_err(io::Error::other)?;
    let request = native_acquisition::RecordingStorageRequest {
        recording_path: destination.to_string_lossy().into_owned(),
        raw_path: raw_path.to_string_lossy().into_owned(),
        info: raw_test_info(),
        model: native_acquisition::CameraModelId::new("prophesee_evk4"),
        configuration: raw_test_configuration(),
    };
    let payload: Vec<u8> = [0x6005u16, 0x0009, 0x2811, 0x2012, 0xA301, 0xA500]
        .iter()
        .flat_map(|word| word.to_le_bytes())
        .collect();
    let (reference_raw_path, reference_spec) = raw_evt3_spec(RawEvidenceInput {
        recording_path: &scratch.path().join("reference.mcap"),
        info: &raw_test_info(),
        model: &CameraModelId::new("prophesee_evk4"),
        configuration: &raw_test_configuration(),
        evt3_state: None,
    })?;
    let reference_writer =
        RawEvt3Writer::create(&reference_raw_path, reference_spec, RawEvt3PoolConfig::default())
            .map_err(io::Error::other)?;
    reference_writer
        .admit_block(
            native_raw_evt3::HostReceipt {
                unix_ns: 1_000,
                monotonic_ns: 2_000,
            },
            &payload,
        )
        .map_err(io::Error::other)?;
    let reference_receipt = reference_writer.finish();
    let mut storage = ProductionRecordingStorage::new();
    let handle = storage.create_recording(&request)?;
    storage.admit_raw_block(
        handle,
        native_acquisition::RawBlockReceipt {
            unix_ns: 1_000,
            monotonic_ns: 2_000,
        },
        &payload,
    )?;
    let receipt = storage.finish_raw(handle, None, 2_000);
    assert!(receipt.complete);
    assert_eq!(receipt.blocks_admitted, 1);
    assert_eq!(receipt.blocks_written, reference_receipt.blocks_written);
    assert_eq!(receipt.bytes_written, reference_receipt.payload_bytes_written);
    let reference_recovered = native_raw_evt3::RecoveredRecording::read(&reference_raw_path)?;
    let recovered = native_raw_evt3::RecoveredRecording::read(&raw_path)?;
    assert_eq!(recovered.blocks, reference_recovered.blocks);
    assert_eq!(
        recovered.manifest.entries().count(),
        reference_recovered.manifest.entries().count()
    );
    let zero_derived = storage.remove_piezo_spool("../bad.mcap");
    assert!(zero_derived.is_err());
    Ok(())
}

#[test]
fn piezo_spool_adapter_matches_native_piezo_seam_and_cleanup(
) -> Result<(), Box<dyn std::error::Error>> {
    let scratch = ScratchDirectory::new();
    let adapter_destination = scratch.path().join("adapter-spool.mcap");
    let native_destination = scratch.path().join("native-spool.mcap");
    assert_eq!(
        piezo_spool_path(&adapter_destination),
        native_piezo::spool_path(&adapter_destination)
    );
    let batches = [piezo_batch_fixture(), later_piezo_batch(1)];
    let mut adapter = PiezoSpoolWriter::open(&adapter_destination)
        .map_err(io::Error::other)?;
    let mut native = native_piezo::PiezoSpoolWriter::open(&native_destination)
        .map_err(|error| io::Error::other(error.to_string()))?;
    for batch in &batches {
        adapter.append(batch).map_err(io::Error::other)?;
        native
            .append(batch)
            .map_err(|error| io::Error::other(error.to_string()))?;
    }
    adapter.finish().map_err(io::Error::other)?;
    native
        .finish()
        .map_err(|error| io::Error::other(error.to_string()))?;
    let adapter_path = piezo_spool_path(&adapter_destination);
    let native_path = native_piezo::spool_path(&native_destination);
    let adapter_bytes = std::fs::read(&adapter_path)?;
    let native_bytes = std::fs::read(&native_path)?;
    assert_eq!(adapter_bytes, native_bytes);
    let adapter_summary = native_piezo::read_spool(&adapter_path)
        .map_err(|error| io::Error::other(error.to_string()))?;
    let native_summary = native_piezo::read_spool(&native_path)
        .map_err(|error| io::Error::other(error.to_string()))?;
    assert_eq!(adapter_summary.records, native_summary.records);
    assert_eq!(adapter_summary.payload_bytes, native_summary.payload_bytes);
    assert_eq!(adapter_summary.file_bytes, native_summary.file_bytes);
    remove_piezo_spool(&adapter_destination).map_err(io::Error::other)?;
    assert!(!adapter_path.exists());
    remove_piezo_spool(&adapter_destination).map_err(io::Error::other)?;
    assert!(!adapter_path.exists());

    let preserved_destination = scratch.path().join("preserved-spool.mcap");
    let mut preserved = PiezoSpoolWriter::open(&preserved_destination)
        .map_err(io::Error::other)?;
    preserved.append(&batches[0]).map_err(io::Error::other)?;
    preserved.preserve().map_err(io::Error::other)?;
    let preserved_path = piezo_spool_path(&preserved_destination);
    assert!(preserved_path.exists());
    let preserved_summary = native_piezo::read_spool(&preserved_path)
        .map_err(|error| io::Error::other(error.to_string()))?;
    assert_eq!(preserved_summary.records, 1);
    remove_piezo_spool(&preserved_destination).map_err(io::Error::other)?;
    assert!(!preserved_path.exists());
    Ok(())
}
