use super::*;
use capture_protocol::{
    configuration::{self, ConfigurationState, DeviceSensorConfiguration, RecordingState},
    wire::{ApplyStatus, ReadbackMode, RecordingPhase, ValueOrigin},
};

fn initial_state(generation: u64, phase: RecordingPhase) -> ConfigurationState {
    ConfigurationState {
        session_generation: generation,
        request_id: 1,
        requested: DeviceSensorConfiguration::default(),
        current: None,
        current_origin: ValueOrigin::Unknown,
        applied: None,
        applied_origin: ValueOrigin::Unknown,
        apply_status: ApplyStatus::NotRequested,
        readback_mode: ReadbackMode::Unavailable,
        acknowledged_request_id: 0,
        transport: configuration::TransportOptions::default(),
        visualization: configuration::VisualizationSettings::default(),
        recording: RecordingState {
            phase,
            output_path: None,
            session_generation: generation,
            sensor_configuration_policy:
                capture_protocol::wire::SensorConfigurationPolicy::FreezeDuringRecording,
        },
        error: None,
    }
}

fn diagnostics_with_recording_phase(phase: Option<RecordingPhase>) -> Diagnostics {
    Diagnostics {
        acquisition: capture_protocol::AcquisitionDiagnostics {
            sensor_clock_us: None,
            total_events: None,
            positive_events: None,
            negative_events: None,
            total_rate_hz: None,
            positive_rate_hz: None,
            negative_rate_hz: None,
            backlog: None,
            dropped_packets: None,
            dropped_packets_available: false,
            delivery_latency_ms: None,
            driver_status_available: false,
            representative_window: None,
        },
        recording: capture_protocol::RecordingDiagnostics {
            phase,
            path: None,
            bytes_written: None,
            events_written: None,
            triggers_written: None,
            queue_bytes: None,
            finalized: false,
            error: None,
            error_category: None,
            outcome: capture_protocol::wire::RecordingOutcome::Unknown,
            raw_evidence: Default::default(),
            derived_mcap: Default::default(),
        },
        preview: capture_protocol::PreviewDiagnostics {
            display_adjustment: None,
            sequence: None,
            fps: None,
            accumulation_ms: None,
            paused: false,
            skipped_batches: None,
            processing_ms: None,
        },
        visualization: capture_protocol::VisualizationDiagnostics {
            phase: None,
            sampled_events: None,
            skipped_batches: None,
            queue_bytes: None,
            error: None,
        },
        session_generation: 0,
        diagnostic_sequence: 0,
        piezo: Default::default(),
    }
}

#[test]
fn supervisor_routes_hot_pixel_baselines_with_generation_correlation() {
    let supervisor = Supervisor::new();
    let (sender, receiver) = mpsc::sync_channel(8);
    *supervisor
        .control
        .lock()
        .expect("camera configuration supervisor test operation") = Some(sender);
    *supervisor
        .inner
        .lock()
        .expect("camera configuration supervisor test operation") = Snapshot {
        phase: Phase::Running,
        source: Some(capture_protocol::Source::Camera),
        camera_ready: true,
        diagnostics: Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle))),
        ..Snapshot::default()
    };

    let generation = supervisor
        .start_hot_pixel_baseline()
        .expect("camera configuration supervisor test operation");
    assert_eq!(generation, 1);
    let Control::HotPixelBaseline(packet, sent_generation) = receiver
        .try_recv()
        .expect("camera configuration supervisor test operation")
    else {
        panic!("production supervisor did not enqueue a hot-pixel start command");
    };
    assert_eq!(sent_generation, generation);
    let envelope = capture_protocol_core::decode_envelope(&packet)
        .expect("camera configuration supervisor test operation");
    let command = capture_protocol_core::decode_command(
        envelope
            .payload_as_command()
            .expect("camera configuration supervisor test operation"),
    )
    .expect("camera configuration supervisor test operation");
    assert_eq!(
        command.kind,
        capture_protocol::wire::CommandKind::StartHotPixelBaseline
    );
    assert_eq!(command.baseline_generation, generation);
    let snapshot = supervisor.snapshot();
    assert_eq!(snapshot.hot_pixel.requested_generation(), generation);
    assert_eq!(snapshot.hot_pixel.awaiting_generation(), Some(generation));
    assert!(snapshot.hot_pixel.latest_report.is_none());

    let stopped_generation = supervisor
        .stop_hot_pixel_baseline()
        .expect("camera configuration supervisor test operation");
    assert_eq!(stopped_generation, generation);
    let Control::HotPixelBaseline(packet, sent_generation) = receiver
        .try_recv()
        .expect("camera configuration supervisor test operation")
    else {
        panic!("production supervisor did not enqueue a hot-pixel stop command");
    };
    assert_eq!(sent_generation, generation);
    let envelope = capture_protocol_core::decode_envelope(&packet)
        .expect("camera configuration supervisor test operation");
    let command = capture_protocol_core::decode_command(
        envelope
            .payload_as_command()
            .expect("camera configuration supervisor test operation"),
    )
    .expect("camera configuration supervisor test operation");
    assert_eq!(
        command.kind,
        capture_protocol::wire::CommandKind::StopHotPixelBaseline
    );
    assert_eq!(command.baseline_generation, generation);
    assert!(supervisor.snapshot().hot_pixel.stop_requested());
    assert!(
        supervisor
            .stop_hot_pixel_baseline()
            .unwrap_err()
            .contains("already finishing")
    );
}

#[test]
fn supervisor_rejects_hot_pixel_baselines_without_a_ready_idle_camera() {
    let supervisor = Supervisor::new();
    let (sender, receiver) = mpsc::sync_channel(8);
    *supervisor
        .control
        .lock()
        .expect("camera configuration supervisor test operation") = Some(sender);
    let mut snapshot = Snapshot {
        phase: Phase::Running,
        source: Some(capture_protocol::Source::Camera),
        camera_ready: true,
        diagnostics: Some(diagnostics_with_recording_phase(Some(
            RecordingPhase::Recording,
        ))),
        ..Snapshot::default()
    };
    *supervisor
        .inner
        .lock()
        .expect("camera configuration supervisor test operation") = snapshot.clone();
    assert!(
        supervisor
            .start_hot_pixel_baseline()
            .unwrap_err()
            .contains("recording")
    );

    snapshot.diagnostics = None;
    *supervisor
        .inner
        .lock()
        .expect("camera configuration supervisor test operation") = snapshot.clone();
    assert!(supervisor.start_hot_pixel_baseline().is_err());

    snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle)));
    snapshot.source = Some(capture_protocol::Source::Replay);
    *supervisor
        .inner
        .lock()
        .expect("camera configuration supervisor test operation") = snapshot.clone();
    assert!(
        supervisor
            .start_hot_pixel_baseline()
            .unwrap_err()
            .contains("camera")
    );

    snapshot.source = Some(capture_protocol::Source::Camera);
    snapshot.camera_ready = false;
    *supervisor
        .inner
        .lock()
        .expect("camera configuration supervisor test operation") = snapshot;
    assert!(supervisor.start_hot_pixel_baseline().is_err());
    assert!(receiver.try_recv().is_err());
}

fn hot_pixel_report_fixture(
    generation: u64,
    status: capture_protocol::wire::HotPixelBaselineStatus,
) -> HotPixelBaselineReport {
    let profile = native_stream_types::EVK4_HOT_PIXEL_PROFILE;
    HotPixelBaselineReport {
        status,
        generation,
        sensor_width: profile.mask.sensor_width,
        sensor_height: profile.mask.sensor_height,
        start_sensor_time_us: 0,
        end_sensor_time_us: 1_000_000,
        window_duration_us: 1_000_000,
        sampled_event_count: 10_000,
        median_rate_hz: 1.0,
        threshold_rate_hz: 100.0,
        candidate_count: 0,
        overflow_count: 0,
        candidates: Vec::new(),
        profile: capture_protocol::HotPixelProfileState::Active(profile),
        pixel_mask: vec![0; profile.mask.word_count],
    }
}

fn running_hot_pixel_baseline(
    generation: u64,
    latest_report: Option<HotPixelBaselineReport>,
) -> HotPixelBaselineState {
    HotPixelBaselineState {
        lifecycle: HotPixelBaselineLifecycle::Running {
            generation,
            stop_requested: false,
        },
        next_generation: generation.saturating_add(1),
        latest_report,
    }
}

#[test]
fn hot_pixel_baseline_lifecycle_rejects_invalid_transitions_and_keeps_report_history() {
    let mut state = HotPixelBaselineState::default();
    assert_eq!(
        state.request_stop(),
        Err(HotPixelBaselineStopError::NotRunning)
    );
    assert_eq!(state.request_start(), Ok(1));
    assert_eq!(
        state.request_start(),
        Err(HotPixelBaselineStartError::AlreadyRunning { generation: 1 })
    );
    assert_eq!(state.request_stop(), Ok(1));
    assert!(state.stop_requested());
    assert_eq!(
        state.request_stop(),
        Err(HotPixelBaselineStopError::AlreadyStopping { generation: 1 })
    );
    assert_eq!(
        state.accept_report(&hot_pixel_report_fixture(
            1,
            capture_protocol::wire::HotPixelBaselineStatus::Running
        )),
        HotPixelBaselineReportDisposition::Transitioned
    );
    let completed =
        hot_pixel_report_fixture(1, capture_protocol::wire::HotPixelBaselineStatus::Completed);
    assert_eq!(
        state.accept_report(&completed),
        HotPixelBaselineReportDisposition::Transitioned
    );
    assert_eq!(
        state.lifecycle,
        HotPixelBaselineLifecycle::Completed {
            report: completed.clone()
        }
    );
    assert!(state.report_is_current());
    assert_eq!(
        state.accept_report(&completed),
        HotPixelBaselineReportDisposition::Recorded
    );
    assert_eq!(
        state.accept_report(&hot_pixel_report_fixture(
            0,
            capture_protocol::wire::HotPixelBaselineStatus::Completed
        )),
        HotPixelBaselineReportDisposition::InvalidGeneration
    );
    assert_eq!(state.request_start(), Ok(2));
    assert_eq!(
        state.accept_report(&hot_pixel_report_fixture(
            2,
            capture_protocol::wire::HotPixelBaselineStatus::Running
        )),
        HotPixelBaselineReportDisposition::Transitioned
    );
    assert_eq!(
        state.accept_report(&hot_pixel_report_fixture(
            1,
            capture_protocol::wire::HotPixelBaselineStatus::Completed
        )),
        HotPixelBaselineReportDisposition::StaleGeneration
    );
    assert!(state.fail(2, "delivery failed"));
    assert_eq!(state.failure_message(), Some("delivery failed"));
    assert!(!state.fail(2, "second failure"));
    assert_eq!(state.request_start(), Ok(3));
    let cancellation = state
        .cancel(HotPixelBaselineCancellationReason::SourceNotReady)
        .expect("running baseline cancels");
    assert_eq!(cancellation.generation, 3);
    assert_eq!(
        state.accept_report(&hot_pixel_report_fixture(
            3,
            capture_protocol::wire::HotPixelBaselineStatus::Completed
        )),
        HotPixelBaselineReportDisposition::CancelledGeneration
    );
    assert!(state.latest_report.as_ref().is_some_and(|report| {
        report.status == capture_protocol::wire::HotPixelBaselineStatus::Cancelled
    }));
    assert_eq!(state.requested_generation(), 3);
}

#[test]
fn hot_pixel_calibration_current_requires_matching_post_mask_evidence() {
    let mut state = HotPixelCalibrationState::default();
    assert_eq!(
        state.status(),
        HotPixelCalibrationStatus::Unavailable(HotPixelCalibrationUnavailableReason::NoBaseline)
    );
    assert!(!state.is_current());
    state.begin_application(hot_pixel_calibration_record());
    assert_eq!(
        state.status(),
        HotPixelCalibrationStatus::AwaitingVerification
    );
    assert!(state.current_post_mask_report().is_none());
    assert!(!state.attach_post_mask_report(
        &hot_pixel_calibration_report(8, &[]),
        Some(51),
        Some(&hot_pixel_calibration_words()),
        9
    ));
    assert!(state.attach_post_mask_report(
        &hot_pixel_calibration_report(9, &[]),
        Some(51),
        Some(&hot_pixel_calibration_words()),
        9
    ));
    assert!(state.is_current());
    assert_eq!(
        state
            .current_post_mask_report()
            .expect("camera configuration supervisor test operation")
            .generation,
        9
    );
    state.invalidate(HotPixelCalibrationInvalidationReason::MaskChanged);
    assert!(!state.is_current());
    assert!(state.current_post_mask_report().is_none());
    assert!(state.record().is_some());
    assert_eq!(
        state.status(),
        HotPixelCalibrationStatus::Invalidated(HotPixelCalibrationInvalidationReason::MaskChanged)
    );
}

#[test]
fn supervisor_accepts_only_newer_hot_pixel_reports_and_clears_awaiting_on_terminal_status() {
    let mut snapshot = Snapshot {
        hot_pixel: HotPixelBaselineState {
            lifecycle: HotPixelBaselineLifecycle::Running {
                generation: 5,
                stop_requested: false,
            },
            next_generation: 6,
            latest_report: None,
        },
        ..Snapshot::default()
    };
    assert!(accept_hot_pixel_baseline_report(
        &mut snapshot,
        hot_pixel_report_fixture(5, capture_protocol::wire::HotPixelBaselineStatus::Running)
    ));
    assert_eq!(snapshot.hot_pixel.awaiting_generation(), Some(5));
    assert!(!accept_hot_pixel_baseline_report(
        &mut snapshot,
        hot_pixel_report_fixture(4, capture_protocol::wire::HotPixelBaselineStatus::Completed)
    ));
    assert_eq!(
        snapshot
            .hot_pixel
            .latest_report
            .as_ref()
            .expect("camera configuration supervisor test operation")
            .status,
        capture_protocol::wire::HotPixelBaselineStatus::Running
    );
    assert!(accept_hot_pixel_baseline_report(
        &mut snapshot,
        hot_pixel_report_fixture(5, capture_protocol::wire::HotPixelBaselineStatus::Completed)
    ));
    assert_eq!(snapshot.hot_pixel.awaiting_generation(), None);
    assert!(!snapshot.hot_pixel.stop_requested());
    assert!(snapshot.hot_pixel.report_is_current());
    assert!(accept_hot_pixel_baseline_report(
        &mut snapshot,
        hot_pixel_report_fixture(6, capture_protocol::wire::HotPixelBaselineStatus::Completed)
    ));
    assert_eq!(
        snapshot
            .hot_pixel
            .latest_report
            .as_ref()
            .expect("camera configuration supervisor test operation")
            .generation,
        6
    );
    assert!(!snapshot.hot_pixel.report_is_current());
}

fn hot_pixel_calibration_report(
    generation: u64,
    candidates: &[(u16, u16)],
) -> HotPixelBaselineReport {
    let mut report = hot_pixel_report_fixture(
        generation,
        capture_protocol::wire::HotPixelBaselineStatus::Completed,
    );
    report.candidates = candidates
        .iter()
        .map(|(x, y)| capture_protocol::HotPixelCandidateReport {
            x: *x,
            y: *y,
            event_count: 500,
            rate_hz: 5.0,
        })
        .collect();
    report.candidate_count = report.candidates.len() as u32;
    report
}

fn hot_pixel_calibration_words() -> Vec<u64> {
    let profile = native_stream_types::EVK4_HOT_PIXEL_PROFILE;
    let mut words = vec![0_u64; profile.mask.word_count];
    profile
        .mask
        .place_pixel(&mut words, 0, 17, 23)
        .expect("slot zero packs");
    profile
        .mask
        .place_pixel(&mut words, 1, 1167, 601)
        .expect("slot one packs");
    words
}

fn hot_pixel_calibration_slots() -> Vec<HotPixelCalibrationSlot> {
    vec![
        HotPixelCalibrationSlot {
            slot: 0,
            x: 17,
            y: 23,
        },
        HotPixelCalibrationSlot {
            slot: 1,
            x: 1167,
            y: 601,
        },
    ]
}

fn hot_pixel_calibration_record() -> HotPixelCalibrationRecord {
    HotPixelCalibrationRecord {
        pre_mask_report: hot_pixel_calibration_report(7, &[(17, 23), (1167, 601)]),
        pre_mask_generation: 7,
        selected_slots: hot_pixel_calibration_slots(),
        applied_mask_words: hot_pixel_calibration_words(),
        configuration_request_id: 2,
        applied_session_generation: 51,
        reopened_session_generation: None,
        verification_floor_generation: 7,
    }
}

fn hot_pixel_calibration_state(post_mask_generation: Option<u64>) -> HotPixelCalibrationState {
    let record = hot_pixel_calibration_record();
    let evidence = match post_mask_generation {
        Some(generation) => HotPixelCalibrationEvidence::Current {
            record: Box::new(record),
            post_mask_report: Box::new(hot_pixel_calibration_report(generation, &[])),
        },
        None => HotPixelCalibrationEvidence::AwaitingVerification {
            record: Box::new(record),
        },
    };
    HotPixelCalibrationState { evidence }
}

fn hot_pixel_calibration_snapshot(
    session_generation: u64,
    active_words: Vec<u64>,
    calibration: HotPixelCalibrationState,
) -> Snapshot {
    let configuration = DeviceSensorConfiguration {
        pixel_mask: active_words,
        ..DeviceSensorConfiguration::default()
    };
    let mut state = initial_state(session_generation, RecordingPhase::Idle);
    state.request_id = 1;
    state.acknowledged_request_id = 1;
    state.requested = configuration.clone();
    state.current = Some(configuration.clone());
    state.current_origin = ValueOrigin::ApplicationShadow;
    state.applied = Some(configuration.clone());
    state.applied_origin = ValueOrigin::ApplicationShadow;
    state.apply_status = ApplyStatus::AppliedUnverified;
    state.readback_mode = ReadbackMode::ApplicationShadow;
    Snapshot {
        phase: Phase::Running,
        source: Some(capture_protocol::Source::Camera),
        camera_ready: true,
        diagnostics: Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle))),
        device_capabilities: Some(
            configuration::evk4_device_capabilities("0.17.0", None)
                .expect("camera configuration supervisor test operation"),
        ),
        configuration_state: Some(state),
        acknowledged_configuration: Some(configuration),
        hot_pixel: HotPixelBaselineState {
            lifecycle: HotPixelBaselineLifecycle::Completed {
                report: hot_pixel_calibration_report(7, &[(17, 23), (1167, 601)]),
            },
            next_generation: 8,
            latest_report: Some(hot_pixel_calibration_report(7, &[(17, 23), (1167, 601)])),
        },
        hot_pixel_calibration: calibration,
        ..Snapshot::default()
    }
}

#[test]
fn hot_pixel_calibration_apply_submission_invalidates_and_retains_exact_mask() {
    let calibration = hot_pixel_calibration_state(Some(9));
    let snapshot = hot_pixel_calibration_snapshot(51, hot_pixel_calibration_words(), calibration);
    let supervisor = Supervisor::new();
    let (sender, _receiver) = mpsc::sync_channel(8);
    *supervisor
        .control
        .lock()
        .expect("camera configuration supervisor test operation") = Some(sender);
    *supervisor
        .inner
        .lock()
        .expect("camera configuration supervisor test operation") = snapshot.clone();
    let mut draft = snapshot
        .configuration_state
        .clone()
        .expect("camera configuration supervisor test operation");
    draft.requested.biases.diff_on = draft.requested.biases.diff_on.saturating_add(1);
    supervisor
        .submit_configuration_state(draft)
        .expect("camera configuration supervisor test operation");
    let invalidated = supervisor.snapshot();
    assert_eq!(
        invalidated.hot_pixel_calibration.status(),
        HotPixelCalibrationStatus::Invalidated(
            HotPixelCalibrationInvalidationReason::ConfigurationApplySubmitted
        )
    );
    assert!(!invalidated.hot_pixel_calibration.is_current());
    assert!(
        invalidated
            .hot_pixel_calibration
            .current_post_mask_report()
            .is_none()
    );
    let record = invalidated
        .hot_pixel_calibration
        .record()
        .expect("camera configuration supervisor test operation");
    assert_eq!(record.applied_mask_words, hot_pixel_calibration_words());

    let supervisor = Supervisor::new();
    let (sender, _receiver) = mpsc::sync_channel(8);
    *supervisor
        .control
        .lock()
        .expect("camera configuration supervisor test operation") = Some(sender);
    let snapshot = hot_pixel_calibration_snapshot(
        51,
        vec![0; native_stream_types::EVK4_HOT_PIXEL_PROFILE.mask.word_count],
        HotPixelCalibrationState::default(),
    );
    *supervisor
        .inner
        .lock()
        .expect("camera configuration supervisor test operation") = snapshot.clone();
    let mut state = snapshot
        .configuration_state
        .clone()
        .expect("camera configuration supervisor test operation");
    state.requested.pixel_mask = hot_pixel_calibration_words();
    let application = HotPixelMaskApplication {
        pre_mask_report: hot_pixel_calibration_report(7, &[(17, 23), (1167, 601)]),
        selected_slots: hot_pixel_calibration_slots(),
        applied_mask_words: hot_pixel_calibration_words(),
    };
    let request_id = supervisor
        .submit_hot_pixel_mask_application(state, application)
        .expect("camera configuration supervisor test operation");
    assert_eq!(request_id, 2);
    let recorded = supervisor.snapshot();
    assert_eq!(
        recorded.hot_pixel_calibration.status(),
        HotPixelCalibrationStatus::AwaitingVerification
    );
    assert!(!recorded.hot_pixel_calibration.is_current());
    assert!(
        recorded
            .hot_pixel_calibration
            .current_post_mask_report()
            .is_none()
    );
    let record = recorded
        .hot_pixel_calibration
        .record()
        .expect("camera configuration supervisor test operation");
    assert_eq!(record.configuration_request_id, request_id);
    assert_eq!(record.applied_session_generation, 51);
    assert_eq!(record.pre_mask_report.generation, 7);
    assert_eq!(record.selected_slots, hot_pixel_calibration_slots());
    assert_eq!(record.applied_mask_words, hot_pixel_calibration_words());
    assert_eq!(record.verification_floor_generation, 7);
}

#[test]
fn hot_pixel_calibration_reopen_invalidates_current_evidence_and_tracks_session() {
    let calibration = hot_pixel_calibration_state(Some(9));
    let mut snapshot =
        hot_pixel_calibration_snapshot(51, hot_pixel_calibration_words(), calibration);
    snapshot.pending_configuration_request = Some((51, 2));
    snapshot.pending_camera_reopen = true;
    snapshot
        .configuration_state
        .as_mut()
        .expect("camera configuration supervisor test operation")
        .request_id = 2;
    snapshot
        .configuration_state
        .as_mut()
        .expect("camera configuration supervisor test operation")
        .apply_status = ApplyStatus::Pending;
    snapshot.hot_pixel_calibration.camera_reopen_submitted();
    assert_eq!(
        snapshot.hot_pixel_calibration.status(),
        HotPixelCalibrationStatus::Invalidated(
            HotPixelCalibrationInvalidationReason::CameraReopenSubmitted
        )
    );
    let mut reopened = initial_state(52, RecordingPhase::Idle);
    let configuration = DeviceSensorConfiguration {
        pixel_mask: hot_pixel_calibration_words().to_vec(),
        ..DeviceSensorConfiguration::default()
    };
    reopened.request_id = 1;
    reopened.acknowledged_request_id = 1;
    reopened.requested = configuration.clone();
    reopened.current = Some(configuration.clone());
    reopened.current_origin = ValueOrigin::ApplicationShadow;
    reopened.applied = Some(configuration.clone());
    reopened.applied_origin = ValueOrigin::ApplicationShadow;
    reopened.apply_status = ApplyStatus::AppliedUnverified;
    accept_configuration_state(&mut snapshot, reopened)
        .expect("camera configuration supervisor test operation");
    assert_eq!(
        snapshot.hot_pixel_calibration.status(),
        HotPixelCalibrationStatus::Invalidated(
            HotPixelCalibrationInvalidationReason::CameraReopened
        )
    );
    assert!(!snapshot.hot_pixel_calibration.is_current());
    assert!(
        snapshot
            .hot_pixel_calibration
            .current_post_mask_report()
            .is_none()
    );
    let record = snapshot
        .hot_pixel_calibration
        .record()
        .expect("camera configuration supervisor test operation");
    assert_eq!(record.applied_session_generation, 51);
    assert_eq!(record.reopened_session_generation, Some(52));
    assert_eq!(record.applied_mask_words, hot_pixel_calibration_words());
}

#[test]
fn hot_pixel_calibration_mask_change_invalidates_current_evidence() {
    let calibration = hot_pixel_calibration_state(Some(9));
    let mut snapshot =
        hot_pixel_calibration_snapshot(51, hot_pixel_calibration_words(), calibration);
    snapshot
        .hot_pixel_calibration
        .observe_applied_mask(&[0; native_stream_types::EVK4_HOT_PIXEL_PROFILE.mask.word_count]);
    assert_eq!(
        snapshot.hot_pixel_calibration.status(),
        HotPixelCalibrationStatus::Invalidated(HotPixelCalibrationInvalidationReason::MaskChanged)
    );
    assert!(!snapshot.hot_pixel_calibration.is_current());
    assert!(
        snapshot
            .hot_pixel_calibration
            .current_post_mask_report()
            .is_none()
    );
}

#[test]
fn hot_pixel_calibration_session_generation_change_invalidates() {
    let calibration = hot_pixel_calibration_state(Some(9));
    let mut snapshot =
        hot_pixel_calibration_snapshot(51, hot_pixel_calibration_words(), calibration);
    assert!(
        accept_configuration_state(&mut snapshot, initial_state(52, RecordingPhase::Idle)).is_err()
    );
    assert_eq!(
        snapshot.hot_pixel_calibration.status(),
        HotPixelCalibrationStatus::Invalidated(
            HotPixelCalibrationInvalidationReason::SessionGenerationChanged
        )
    );
    assert!(!snapshot.hot_pixel_calibration.is_current());
    assert!(
        snapshot
            .hot_pixel_calibration
            .current_post_mask_report()
            .is_none()
    );
}

#[test]
fn hot_pixel_calibration_rejects_stale_and_pre_apply_reports_as_verification() {
    let calibration = hot_pixel_calibration_state(None);
    let mut snapshot =
        hot_pixel_calibration_snapshot(51, hot_pixel_calibration_words(), calibration);
    assert!(
        snapshot
            .hot_pixel_calibration
            .current_post_mask_report()
            .is_none()
    );
    let pre_apply_report = hot_pixel_calibration_report(7, &[(17, 23), (1167, 601)]);
    assert!(!attach_hot_pixel_calibration_verification(
        &mut snapshot,
        &pre_apply_report
    ));
    assert!(!attach_hot_pixel_calibration_verification(
        &mut snapshot,
        &hot_pixel_calibration_report(6, &[])
    ));
    assert!(!attach_hot_pixel_calibration_verification(
        &mut snapshot,
        &hot_pixel_calibration_report(8, &[])
    ));
    let mut running = hot_pixel_calibration_report(8, &[]);
    running.status = capture_protocol::wire::HotPixelBaselineStatus::Running;
    assert!(!attach_hot_pixel_calibration_verification(
        &mut snapshot,
        &running
    ));
    assert!(
        snapshot
            .hot_pixel_calibration
            .current_post_mask_report()
            .is_none()
    );
    snapshot.hot_pixel.lifecycle = HotPixelBaselineLifecycle::Running {
        generation: 8,
        stop_requested: false,
    };
    snapshot.hot_pixel.next_generation = 9;
    let verification = hot_pixel_calibration_report(8, &[]);
    assert!(attach_hot_pixel_calibration_verification(
        &mut snapshot,
        &verification
    ));
    assert!(snapshot.hot_pixel_calibration.is_current());
    assert_eq!(
        snapshot
            .hot_pixel_calibration
            .current_post_mask_report()
            .expect("camera configuration supervisor test operation")
            .generation,
        8
    );
    let record = snapshot
        .hot_pixel_calibration
        .record()
        .expect("camera configuration supervisor test operation");
    assert_eq!(record.pre_mask_report.generation, 7);
}

#[test]
fn supervisor_hot_pixel_delivery_failure_clears_awaiting_and_reports_the_reason() {
    let mut snapshot = Snapshot {
        hot_pixel: HotPixelBaselineState {
            lifecycle: HotPixelBaselineLifecycle::Running {
                generation: 9,
                stop_requested: false,
            },
            next_generation: 10,
            latest_report: None,
        },
        ..Snapshot::default()
    };
    fail_hot_pixel_request(
        &mut snapshot,
        9,
        "hot-pixel baseline command delivery failed",
    );
    assert_eq!(snapshot.hot_pixel.awaiting_generation(), None);
    assert_eq!(
        snapshot.hot_pixel.failure_message(),
        Some("hot-pixel baseline command delivery failed")
    );
}

#[test]
fn supervisor_camera_reopen_cancels_active_hot_pixel_baseline() {
    let supervisor = Supervisor::new();
    let state = initial_state(78, RecordingPhase::Idle);
    let (sender, receiver) = mpsc::sync_channel(8);
    *supervisor
        .control
        .lock()
        .expect("camera configuration supervisor test operation") = Some(sender);
    *supervisor
        .inner
        .lock()
        .expect("camera configuration supervisor test operation") = Snapshot {
        phase: Phase::Running,
        source: Some(capture_protocol::Source::Camera),
        camera_ready: true,
        diagnostics: Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle))),
        device_capabilities: Some(
            configuration::evk4_device_capabilities("0.17.0", None)
                .expect("camera configuration supervisor test operation"),
        ),
        configuration_state: Some(state.clone()),
        hot_pixel: running_hot_pixel_baseline(
            12,
            Some(hot_pixel_report_fixture(
                12,
                capture_protocol::wire::HotPixelBaselineStatus::Running,
            )),
        ),
        ..Snapshot::default()
    };
    let mut draft = state;
    draft.requested.clock = capture_protocol::wire::ClockValue::External;
    supervisor
        .submit_camera_reopen_state(draft)
        .expect("camera configuration supervisor test operation");
    let Control::Configuration(_, generation, request_id) = receiver
        .try_recv()
        .expect("camera configuration supervisor test operation")
    else {
        panic!("camera reopen did not enqueue the configuration request");
    };
    assert_eq!((generation, request_id), (78, 2));
    let Control::HotPixelBaseline(packet, cancelled_generation) = receiver
        .try_recv()
        .expect("camera configuration supervisor test operation")
    else {
        panic!("camera reopen did not enqueue the hot-pixel stop");
    };
    assert_eq!(cancelled_generation, 12);
    let envelope = capture_protocol_core::decode_envelope(&packet)
        .expect("camera configuration supervisor test operation");
    let command = capture_protocol_core::decode_command(
        envelope
            .payload_as_command()
            .expect("camera configuration supervisor test operation"),
    )
    .expect("camera configuration supervisor test operation");
    assert_eq!(
        command.kind,
        capture_protocol::wire::CommandKind::StopHotPixelBaseline
    );
    assert_eq!(command.baseline_generation, 12);

    let mut snapshot = supervisor.snapshot();
    assert_eq!(snapshot.hot_pixel.awaiting_generation(), None);
    assert!(!snapshot.hot_pixel.stop_requested());
    assert_eq!(snapshot.hot_pixel.requested_generation(), 12);
    let cancellation = snapshot
        .hot_pixel
        .cancellation()
        .expect("camera configuration supervisor test operation");
    assert_eq!(cancellation.generation, 12);
    assert_eq!(
        cancellation.reason,
        HotPixelBaselineCancellationReason::CameraReopen
    );
    let report = snapshot
        .hot_pixel
        .latest_report
        .clone()
        .expect("camera configuration supervisor test operation");
    assert_eq!(report.generation, 12);
    assert_eq!(
        report.status,
        capture_protocol::wire::HotPixelBaselineStatus::Cancelled
    );
    assert!(snapshot.hot_pixel.report_is_current());
    assert!(!accept_hot_pixel_baseline_report(
        &mut snapshot,
        hot_pixel_report_fixture(
            12,
            capture_protocol::wire::HotPixelBaselineStatus::Completed
        )
    ));
    assert_eq!(
        snapshot
            .hot_pixel
            .latest_report
            .as_ref()
            .expect("camera configuration supervisor test operation")
            .status,
        capture_protocol::wire::HotPixelBaselineStatus::Cancelled
    );
}

#[test]
fn supervisor_session_generation_change_cancels_active_hot_pixel_baseline() {
    let mut snapshot = Snapshot {
        configuration_state: Some(initial_state(51, RecordingPhase::Idle)),
        hot_pixel: running_hot_pixel_baseline(
            17,
            Some(hot_pixel_report_fixture(
                17,
                capture_protocol::wire::HotPixelBaselineStatus::Running,
            )),
        ),
        ..Snapshot::default()
    };
    assert!(
        accept_configuration_state(&mut snapshot, initial_state(52, RecordingPhase::Idle)).is_err()
    );
    assert_eq!(snapshot.hot_pixel.awaiting_generation(), None);
    let cancellation = snapshot
        .hot_pixel
        .cancellation()
        .expect("camera configuration supervisor test operation");
    assert_eq!(cancellation.generation, 17);
    assert_eq!(
        cancellation.reason,
        HotPixelBaselineCancellationReason::SessionGenerationChanged
    );
    let report = snapshot
        .hot_pixel
        .latest_report
        .expect("camera configuration supervisor test operation");
    assert_eq!(report.generation, 17);
    assert_eq!(
        report.status,
        capture_protocol::wire::HotPixelBaselineStatus::Cancelled
    );
}

#[test]
fn supervisor_source_loss_cancels_active_hot_pixel_baseline() {
    let inner = Arc::new(Mutex::new(Snapshot {
        phase: Phase::Running,
        source: Some(capture_protocol::Source::Camera),
        camera_ready: true,
        hot_pixel: running_hot_pixel_baseline(
            23,
            Some(hot_pixel_report_fixture(
                23,
                capture_protocol::wire::HotPixelBaselineStatus::Running,
            )),
        ),
        ..Snapshot::default()
    }));
    let notifications = Arc::new(NotificationRegistry::default());
    set(&inner, &notifications, |snapshot| {
        snapshot.phase = Phase::Stopping;
    });
    let snapshot = inner
        .lock()
        .expect("camera configuration supervisor test operation");
    assert_eq!(snapshot.hot_pixel.awaiting_generation(), None);
    let cancellation = snapshot
        .hot_pixel
        .cancellation()
        .expect("camera configuration supervisor test operation");
    assert_eq!(cancellation.generation, 23);
    assert_eq!(
        cancellation.reason,
        HotPixelBaselineCancellationReason::SourceNotReady
    );
    let report = snapshot
        .hot_pixel
        .latest_report
        .as_ref()
        .expect("camera configuration supervisor test operation");
    assert_eq!(report.generation, 23);
    assert_eq!(
        report.status,
        capture_protocol::wire::HotPixelBaselineStatus::Cancelled
    );
}

#[test]
fn supervisor_normal_hot_pixel_stop_accepts_the_completed_report() {
    let supervisor = Supervisor::new();
    let (sender, receiver) = mpsc::sync_channel(8);
    *supervisor
        .control
        .lock()
        .expect("camera configuration supervisor test operation") = Some(sender);
    *supervisor
        .inner
        .lock()
        .expect("camera configuration supervisor test operation") = Snapshot {
        phase: Phase::Running,
        source: Some(capture_protocol::Source::Camera),
        camera_ready: true,
        diagnostics: Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle))),
        ..Snapshot::default()
    };
    let generation = supervisor
        .start_hot_pixel_baseline()
        .expect("camera configuration supervisor test operation");
    let Control::HotPixelBaseline(_, started_generation) = receiver
        .try_recv()
        .expect("camera configuration supervisor test operation")
    else {
        panic!("hot-pixel start was not enqueued");
    };
    assert_eq!(started_generation, generation);
    assert_eq!(
        supervisor
            .stop_hot_pixel_baseline()
            .expect("camera configuration supervisor test operation"),
        generation
    );
    let Control::HotPixelBaseline(packet, stopped_generation) = receiver
        .try_recv()
        .expect("camera configuration supervisor test operation")
    else {
        panic!("hot-pixel stop was not enqueued");
    };
    assert_eq!(stopped_generation, generation);
    let envelope = capture_protocol_core::decode_envelope(&packet)
        .expect("camera configuration supervisor test operation");
    let command = capture_protocol_core::decode_command(
        envelope
            .payload_as_command()
            .expect("camera configuration supervisor test operation"),
    )
    .expect("camera configuration supervisor test operation");
    assert_eq!(
        command.kind,
        capture_protocol::wire::CommandKind::StopHotPixelBaseline
    );
    let mut snapshot = supervisor.snapshot();
    assert!(snapshot.hot_pixel.stop_requested());
    assert!(accept_hot_pixel_baseline_report(
        &mut snapshot,
        hot_pixel_report_fixture(
            generation,
            capture_protocol::wire::HotPixelBaselineStatus::Completed
        )
    ));
    assert_eq!(snapshot.hot_pixel.awaiting_generation(), None);
    assert!(!snapshot.hot_pixel.stop_requested());
    assert!(snapshot.hot_pixel.cancellation().is_none());
    assert_eq!(
        snapshot
            .hot_pixel
            .latest_report
            .as_ref()
            .expect("camera configuration supervisor test operation")
            .status,
        capture_protocol::wire::HotPixelBaselineStatus::Completed
    );
    assert!(snapshot.hot_pixel.report_is_current());
}

fn calibrated_recording_context() -> RecordingContext {
    RecordingContext {
        intent: recording_context::RecordingIntent::ResearchDeclared,
        loading_mode: recording_context::LoadingMode::Pressure,
        skin_sample: recording_context::ContextValue::Known("calibrated recording fixture".into()),
        ..Default::default()
    }
}

fn calibrated_recording_plan() -> CalibratedRecordingPlan {
    CalibratedRecordingPlan {
        destination: "state-machine.mcap".into(),
        accumulation_ms: 50,
        recording_context: calibrated_recording_context(),
        selection: HotPixelMaskSelection::Dominant,
        verify_post_mask: true,
        start_recording: true,
        session_generation: 51,
        profile: native_stream_types::EVK4_HOT_PIXEL_PROFILE,
    }
}

fn calibrated_recording_mask() -> CalibratedRecordingMask {
    CalibratedRecordingMask {
        baseline_generation: 7,
        selected_slots: vec![HotPixelCalibrationSlot {
            slot: 0,
            x: 1167,
            y: 601,
        }],
        words: expected_dominant_mask(1167, 601),
        profile: native_stream_types::EVK4_HOT_PIXEL_PROFILE,
    }
}

#[test]
fn calibrated_recording_state_rejects_invalid_transitions_and_preserves_its_plan() {
    let mut idle = CalibratedRecordingState::default();
    assert_eq!(idle.stage(), CalibratedRecordingStage::Idle);
    assert!(!idle.is_active());
    assert!(idle.plan().is_none());
    assert_eq!(
        idle.begin_baseline(7, Instant::now()),
        Err(CalibratedRecordingTransitionError::NotActive)
    );
    assert_eq!(
        idle.cancel(CalibratedRecordingCancellation {
            stage: CalibratedRecordingFailureStage::Baseline,
            reason: CalibratedRecordingCancellationReason::OperatorRequested,
        }),
        Err(CalibratedRecordingTransitionError::NotActive)
    );

    let plan = calibrated_recording_plan();
    let mask = calibrated_recording_mask();
    let mut state = CalibratedRecordingState::preserve(plan.clone());
    assert!(state.is_active());
    assert_eq!(state.stage(), CalibratedRecordingStage::Baseline);
    assert_eq!(state.plan(), Some(&plan));
    assert!(state.mask().is_none());
    assert!(state.baseline_deadline().is_none());
    assert_eq!(
        state.submit_reopen(CalibratedRequest::new(51, 2)),
        Err(CalibratedRecordingTransitionError::InvalidTransition(
            CalibratedRecordingStage::Baseline
        ))
    );
    assert_eq!(
        state.request_stop(7),
        Err(CalibratedRecordingTransitionError::InvalidTransition(
            CalibratedRecordingStage::Baseline
        ))
    );

    state
        .begin_baseline(7, Instant::now())
        .expect("camera configuration supervisor test operation");
    assert_eq!(state.baseline_generation(), Some(7));
    assert!(state.baseline_deadline().is_some());
    assert_eq!(
        state.begin_baseline(8, Instant::now()),
        Err(CalibratedRecordingTransitionError::InvalidTransition(
            CalibratedRecordingStage::Baseline
        ))
    );
    assert_eq!(
        state.request_stop(8),
        Err(CalibratedRecordingTransitionError::InvalidTransition(
            CalibratedRecordingStage::Baseline
        ))
    );
    state
        .request_stop(7)
        .expect("camera configuration supervisor test operation");
    assert_eq!(state.stage(), CalibratedRecordingStage::Baseline);
    assert_eq!(state.baseline_generation(), Some(7));

    state
        .submit_mask_apply(CalibratedRequest::new(51, 2), mask.clone())
        .expect("camera configuration supervisor test operation");
    assert_eq!(state.stage(), CalibratedRecordingStage::Apply);
    assert_eq!(state.mask(), Some(&mask));
    assert_eq!(
        state.begin_verification(8, Instant::now()),
        Err(CalibratedRecordingTransitionError::InvalidTransition(
            CalibratedRecordingStage::Apply
        ))
    );
    state
        .submit_reopen(CalibratedRequest::new(51, 2))
        .expect("camera configuration supervisor test operation");
    assert_eq!(state.stage(), CalibratedRecordingStage::Reopen);
    state
        .begin_verification(8, Instant::now())
        .expect("camera configuration supervisor test operation");
    assert_eq!(state.stage(), CalibratedRecordingStage::Verification);
    assert_eq!(state.verification_generation(), Some(8));
    assert_eq!(
        state.complete_recording_start(),
        Err(CalibratedRecordingTransitionError::InvalidTransition(
            CalibratedRecordingStage::Verification
        ))
    );
    state
        .begin_recording_start()
        .expect("camera configuration supervisor test operation");
    assert_eq!(state.stage(), CalibratedRecordingStage::RecordingStart);
    assert_eq!(
        state.complete_verification(),
        Err(CalibratedRecordingTransitionError::InvalidTransition(
            CalibratedRecordingStage::RecordingStart
        ))
    );
    state
        .complete_recording_start()
        .expect("camera configuration supervisor test operation");
    assert_eq!(state.stage(), CalibratedRecordingStage::Completed);
    assert!(!state.is_active());
    assert_eq!(state.plan(), Some(&plan));
    assert_eq!(state.mask(), Some(&mask));
    assert!(state.failure().is_none());
    assert!(state.cancellation().is_none());
    assert_eq!(
        state.fail(CalibratedRecordingFailure {
            stage: CalibratedRecordingFailureStage::Baseline,
            reason: CalibratedRecordingFailureReason::BaselineCommandFailed,
            detail: String::new(),
        }),
        Err(CalibratedRecordingTransitionError::NotActive)
    );

    let mut cancelled = CalibratedRecordingState::preserve(plan);
    let cancellation = CalibratedRecordingCancellation {
        stage: CalibratedRecordingFailureStage::Baseline,
        reason: CalibratedRecordingCancellationReason::OperatorRequested,
    };
    cancelled
        .cancel(cancellation.clone())
        .expect("camera configuration supervisor test operation");
    assert_eq!(cancelled.stage(), CalibratedRecordingStage::Cancelled);
    assert_eq!(cancelled.cancellation(), Some(&cancellation));
    assert!(cancelled.plan().is_some());
    assert!(cancelled.mask().is_none());
}

fn calibrated_recording_base(context: RecordingContext) -> Snapshot {
    let configuration = DeviceSensorConfiguration::default();
    let mut state = initial_state(51, RecordingPhase::Idle);
    state.request_id = 1;
    state.acknowledged_request_id = 1;
    state.requested = configuration.clone();
    state.current = Some(configuration.clone());
    state.current_origin = ValueOrigin::ApplicationShadow;
    state.applied = Some(configuration.clone());
    state.applied_origin = ValueOrigin::ApplicationShadow;
    state.apply_status = ApplyStatus::AppliedUnverified;
    state.readback_mode = ReadbackMode::ApplicationShadow;
    Snapshot {
        phase: Phase::Running,
        source: Some(capture_protocol::Source::Camera),
        camera_ready: true,
        diagnostics: Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle))),
        device_capabilities: Some(
            configuration::evk4_device_capabilities("0.17.0", None)
                .expect("camera configuration supervisor test operation"),
        ),
        configuration_state: Some(state),
        acknowledged_configuration: Some(configuration),
        recording_context: context,
        ..Snapshot::default()
    }
}

struct CalibratedRecordingHarness {
    supervisor: Supervisor,
    receiver: Receiver<Control>,
    context: RecordingContext,
}

impl CalibratedRecordingHarness {
    fn new() -> Self {
        let supervisor = Supervisor::new();
        let context = calibrated_recording_context();
        let receiver =
            supervisor.install_test_control_channel(calibrated_recording_base(context.clone()));
        Self {
            supervisor,
            receiver,
            context,
        }
    }

    fn start(&self, destination: &str) {
        self.supervisor
            .start_calibrated_recording(
                destination.into(),
                50,
                HotPixelMaskSelection::Dominant,
                true,
                true,
            )
            .expect("camera configuration supervisor test operation");
    }

    fn start_without_verification(&self, destination: &str) {
        self.supervisor
            .start_calibrated_recording(
                destination.into(),
                50,
                HotPixelMaskSelection::Dominant,
                false,
                true,
            )
            .expect("camera configuration supervisor test operation");
    }

    fn start_detected(&self, destination: &str) {
        self.supervisor
            .start_calibrated_recording(
                destination.into(),
                50,
                HotPixelMaskSelection::Detected,
                true,
                true,
            )
            .expect("camera configuration supervisor test operation");
    }

    fn start_calibration_only(&self) {
        self.supervisor
            .start_calibrated_recording(
                "calibration-only.mcap".into(),
                50,
                HotPixelMaskSelection::Detected,
                true,
                false,
            )
            .expect("camera configuration supervisor test operation");
    }

    fn accept_report(&self, generation: u64, candidates: &[(u16, u16)]) {
        let mut snapshot = self.supervisor.snapshot();
        assert!(accept_hot_pixel_baseline_report(
            &mut snapshot,
            hot_pixel_calibration_report(generation, candidates)
        ));
        *self
            .supervisor
            .inner
            .lock()
            .expect("camera configuration supervisor test operation") = snapshot;
    }

    fn accept_completed_baseline(&self) -> u64 {
        let generation = self
            .supervisor
            .snapshot()
            .hot_pixel
            .awaiting_generation()
            .expect("baseline awaiting report");
        self.accept_report(generation, &[(1167, 601), (17, 23)]);
        generation
    }

    fn acknowledge_mask_apply(&self) {
        let snapshot = self.supervisor.snapshot();
        let (session_generation, request_id) = snapshot
            .pending_configuration_request
            .expect("mask apply pending");
        let mut state = snapshot
            .configuration_state
            .clone()
            .expect("camera configuration supervisor test operation");
        assert_eq!(
            (state.session_generation, state.request_id),
            (session_generation, request_id)
        );
        state.current = Some(state.requested.clone());
        state.current_origin = ValueOrigin::ApplicationShadow;
        state.applied = Some(state.requested.clone());
        state.applied_origin = ValueOrigin::ApplicationShadow;
        state.acknowledged_request_id = request_id;
        state.apply_status = ApplyStatus::AppliedUnverified;
        state.readback_mode = ReadbackMode::ApplicationShadow;
        state.error = None;
        self.supervisor
            .accept_worker_configuration_state_for_test(state)
            .expect("camera configuration supervisor test operation");
    }

    fn reject_pending_configuration(&self, error: &str) {
        let snapshot = self.supervisor.snapshot();
        let (session_generation, request_id) = snapshot
            .pending_configuration_request
            .expect("configuration pending");
        let mut state = snapshot
            .configuration_state
            .clone()
            .expect("camera configuration supervisor test operation");
        assert_eq!(
            (state.session_generation, state.request_id),
            (session_generation, request_id)
        );
        state.acknowledged_request_id = snapshot
            .configuration_state
            .as_ref()
            .expect("camera configuration supervisor test operation")
            .acknowledged_request_id;
        state.apply_status = ApplyStatus::Rejected;
        state.error = Some(error.into());
        self.supervisor
            .accept_worker_configuration_state_for_test(state)
            .expect("camera configuration supervisor test operation");
    }

    fn acknowledge_reopen(&self) -> u64 {
        let snapshot = self.supervisor.snapshot();
        assert!(snapshot.pending_camera_reopen);
        let (_, request_id) = snapshot
            .pending_configuration_request
            .expect("reopen pending");
        let previous = snapshot
            .configuration_state
            .clone()
            .expect("camera configuration supervisor test operation");
        assert_eq!(previous.request_id, request_id);
        let generation = previous.session_generation + 1;
        let mut reopened = initial_state(generation, RecordingPhase::Idle);
        reopened.request_id = 1;
        reopened.acknowledged_request_id = 1;
        reopened.requested = previous.requested.clone();
        reopened.current = Some(previous.requested.clone());
        reopened.current_origin = ValueOrigin::ApplicationShadow;
        reopened.applied = Some(previous.requested.clone());
        reopened.applied_origin = ValueOrigin::ApplicationShadow;
        reopened.apply_status = ApplyStatus::AppliedUnverified;
        reopened.readback_mode = ReadbackMode::ApplicationShadow;
        self.supervisor
            .accept_worker_configuration_state_for_test(reopened)
            .expect("camera configuration supervisor test operation");
        generation
    }
}

fn next_hot_pixel_control(
    receiver: &Receiver<Control>,
    expected: capture_protocol::wire::CommandKind,
) -> u64 {
    let Control::HotPixelBaseline(packet, generation) =
        receiver.try_recv().expect("hot-pixel control")
    else {
        panic!("expected a hot-pixel baseline control");
    };
    let envelope = capture_protocol_core::decode_envelope(&packet)
        .expect("camera configuration supervisor test operation");
    let command = capture_protocol_core::decode_command(
        envelope
            .payload_as_command()
            .expect("camera configuration supervisor test operation"),
    )
    .expect("camera configuration supervisor test operation");
    assert_eq!(command.kind, expected);
    assert_eq!(command.baseline_generation, generation);
    generation
}

fn next_configuration_control(receiver: &Receiver<Control>) -> Vec<u8> {
    let Control::Configuration(packet, _, _) = receiver.try_recv().expect("configuration control")
    else {
        panic!("expected a configuration control");
    };
    packet
}

fn next_recording_start(receiver: &Receiver<Control>) -> (String, u32, RecordingContext) {
    let Control::StartRecording(packet) = receiver.try_recv().expect("recording start control")
    else {
        panic!("expected a recording start control");
    };
    let envelope = capture_protocol_core::decode_envelope(&packet)
        .expect("camera configuration supervisor test operation");
    let command = capture_protocol_core::decode_command(
        envelope
            .payload_as_command()
            .expect("camera configuration supervisor test operation"),
    )
    .expect("camera configuration supervisor test operation");
    assert_eq!(
        command.kind,
        capture_protocol::wire::CommandKind::StartRecording
    );
    (
        command.path,
        command.accumulation_ms,
        command.recording_context.expect("recording start context"),
    )
}

fn expected_dominant_mask(x: u16, y: u16) -> Vec<u64> {
    let profile = native_stream_types::EVK4_HOT_PIXEL_PROFILE;
    let mut words = vec![0_u64; profile.mask.word_count];
    profile
        .mask
        .place_pixel(&mut words, 0, x, y)
        .expect("camera configuration supervisor test operation");
    words
}

#[test]
fn calibration_only_completes_without_starting_recording() {
    let harness = CalibratedRecordingHarness::new();
    harness.start_calibration_only();
    next_hot_pixel_control(
        &harness.receiver,
        capture_protocol::wire::CommandKind::StartHotPixelBaseline,
    );
    harness.accept_completed_baseline();
    assert_eq!(
        harness.supervisor.advance_calibrated_recording(),
        CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Apply)
    );
    let _apply = next_configuration_control(&harness.receiver);
    harness.acknowledge_mask_apply();
    assert_eq!(
        harness.supervisor.advance_calibrated_recording(),
        CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Reopen)
    );
    let _reopen = next_configuration_control(&harness.receiver);
    harness.acknowledge_reopen();
    assert_eq!(
        harness.supervisor.advance_calibrated_recording(),
        CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Verification)
    );
    let verification_generation = next_hot_pixel_control(
        &harness.receiver,
        capture_protocol::wire::CommandKind::StartHotPixelBaseline,
    );
    harness.accept_report(verification_generation, &[]);
    assert_eq!(
        harness.supervisor.advance_calibrated_recording(),
        CalibratedRecordingAdvance::Completed
    );
    assert_eq!(
        harness.supervisor.calibrated_recording().stage(),
        CalibratedRecordingStage::Completed
    );
    while let Ok(control) = harness.receiver.try_recv() {
        assert!(
            !matches!(control, Control::StartRecording(_)),
            "calibration-only must not submit a recording start"
        );
    }
}

#[test]
fn detected_selection_masks_every_ranked_candidate() {
    let harness = CalibratedRecordingHarness::new();
    harness.start_detected("detected-trial.mcap");
    let started = harness.supervisor.calibrated_recording();
    assert_eq!(started.stage(), CalibratedRecordingStage::Baseline);
    assert_eq!(
        started.plan().expect("plan").selection,
        HotPixelMaskSelection::Detected
    );
    next_hot_pixel_control(
        &harness.receiver,
        capture_protocol::wire::CommandKind::StartHotPixelBaseline,
    );
    harness.accept_completed_baseline();
    assert_eq!(
        harness.supervisor.advance_calibrated_recording(),
        CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Apply)
    );
    let apply_packet = next_configuration_control(&harness.receiver);
    let apply = configuration::decode_configuration_state(&apply_packet, Some(51), Some(1), None)
        .expect("camera configuration supervisor test operation");
    assert!(apply.requested.pixel_mask.iter().any(|word| *word != 0));
    let record = harness
        .supervisor
        .snapshot()
        .hot_pixel_calibration
        .record()
        .cloned()
        .expect("session calibration record");
    assert_eq!(record.selected_slots.len(), 2);
    assert_eq!(
        (
            record.selected_slots[0].slot,
            record.selected_slots[0].x,
            record.selected_slots[0].y
        ),
        (0, 1167, 601)
    );
    assert_eq!(
        (
            record.selected_slots[1].slot,
            record.selected_slots[1].x,
            record.selected_slots[1].y
        ),
        (1, 17, 23)
    );
}

#[test]
fn hot_pixel_calibrated_recording_orders_apply_reopen_verify_and_recording_with_preserved_context()
{
    let harness = CalibratedRecordingHarness::new();
    harness.start("calibrated-trial.mcap");
    let started = harness.supervisor.calibrated_recording();
    assert_eq!(started.stage(), CalibratedRecordingStage::Baseline);
    let started_plan = started.plan().expect("preserved plan");
    assert_eq!(started_plan.destination, "calibrated-trial.mcap");
    assert_eq!(started_plan.recording_context, harness.context);
    assert_eq!(started_plan.selection, HotPixelMaskSelection::Dominant);
    let baseline_generation = next_hot_pixel_control(
        &harness.receiver,
        capture_protocol::wire::CommandKind::StartHotPixelBaseline,
    );
    assert!(harness.receiver.try_recv().is_err());
    let blocked = harness
        .supervisor
        .start_recording("uncalibrated-trial.mcap".into(), 50)
        .unwrap_err();
    assert!(blocked.contains("Calibrate and Record"), "{blocked}");
    assert!(harness.receiver.try_recv().is_err());

    let completed_generation = harness.accept_completed_baseline();
    assert_eq!(baseline_generation, completed_generation);
    assert_eq!(
        harness.supervisor.advance_calibrated_recording(),
        CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Apply)
    );
    let apply_packet = next_configuration_control(&harness.receiver);
    assert!(harness.receiver.try_recv().is_err());
    let apply = configuration::decode_configuration_state(&apply_packet, Some(51), Some(1), None)
        .expect("camera configuration supervisor test operation");
    assert_eq!(
        apply.requested.pixel_mask,
        expected_dominant_mask(1167, 601)
    );
    assert_eq!(
        apply.apply_status,
        capture_protocol::wire::ApplyStatus::Pending
    );
    let record = harness
        .supervisor
        .snapshot()
        .hot_pixel_calibration
        .record()
        .cloned()
        .expect("session calibration record");
    assert_eq!(record.selected_slots.len(), 1);
    assert_eq!(
        (
            record.selected_slots[0].slot,
            record.selected_slots[0].x,
            record.selected_slots[0].y
        ),
        (0, 1167, 601)
    );
    assert_eq!(record.configuration_request_id, 2);
    assert_eq!(record.applied_session_generation, 51);

    harness.acknowledge_mask_apply();
    assert_eq!(
        harness.supervisor.advance_calibrated_recording(),
        CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Reopen)
    );
    let reopen_packet = next_configuration_control(&harness.receiver);
    assert!(harness.receiver.try_recv().is_err());
    let reopen = configuration::decode_camera_reconnect_request(&reopen_packet)
        .expect("camera configuration supervisor test operation");
    assert_eq!(
        reopen.requested.pixel_mask,
        expected_dominant_mask(1167, 601)
    );

    let reopened_generation = harness.acknowledge_reopen();
    assert_eq!(reopened_generation, 52);
    assert_eq!(
        harness.supervisor.advance_calibrated_recording(),
        CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Verification)
    );
    let verification_generation = next_hot_pixel_control(
        &harness.receiver,
        capture_protocol::wire::CommandKind::StartHotPixelBaseline,
    );
    assert_ne!(verification_generation, baseline_generation);
    assert!(harness.receiver.try_recv().is_err());

    harness.accept_report(verification_generation, &[]);
    assert_eq!(
        harness.supervisor.advance_calibrated_recording(),
        CalibratedRecordingAdvance::Completed
    );
    let (destination, accumulation_ms, context) = next_recording_start(&harness.receiver);
    assert!(harness.receiver.try_recv().is_err());
    assert_eq!(destination, "calibrated-trial.mcap");
    assert_eq!(accumulation_ms, 50);
    assert_eq!(context, harness.context);
    let snapshot = harness.supervisor.snapshot();
    assert_eq!(snapshot.recorded_context, Some(harness.context.clone()));
    assert_eq!(
        snapshot.recorded_context_path.as_deref(),
        Some("calibrated-trial.mcap")
    );
    assert!(snapshot.recording_context_locked);
    assert!(snapshot.hot_pixel_calibration.is_current());
    assert_eq!(
        snapshot
            .hot_pixel_calibration
            .record()
            .expect("camera configuration supervisor test operation")
            .reopened_session_generation,
        Some(52)
    );
    let completed = harness.supervisor.calibrated_recording();
    assert_eq!(completed.stage(), CalibratedRecordingStage::Completed);
    assert!(completed.failure().is_none());
    assert!(completed.cancellation().is_none());
    assert_eq!(
        harness.supervisor.advance_calibrated_recording(),
        CalibratedRecordingAdvance::Completed
    );
    assert!(harness.receiver.try_recv().is_err());
}

#[test]
fn hot_pixel_calibrated_recording_cancels_before_apply_when_the_session_changes() {
    let harness = CalibratedRecordingHarness::new();
    harness.start("cancelled-trial.mcap");
    next_hot_pixel_control(
        &harness.receiver,
        capture_protocol::wire::CommandKind::StartHotPixelBaseline,
    );
    let next_session = initial_state(52, RecordingPhase::Idle);
    assert!(
        harness
            .supervisor
            .accept_worker_configuration_state_for_test(next_session)
            .is_err()
    );
    let failure = match harness.supervisor.advance_calibrated_recording() {
        CalibratedRecordingAdvance::Failed(failure) => failure,
        other => panic!("expected a typed failure, got {other:?}"),
    };
    assert_eq!(failure.stage, CalibratedRecordingFailureStage::Baseline);
    assert_eq!(
        failure.reason,
        CalibratedRecordingFailureReason::BaselineCancelled(
            HotPixelBaselineCancellationReason::SessionGenerationChanged
        )
    );
    assert_eq!(
        harness.supervisor.calibrated_recording().stage(),
        CalibratedRecordingStage::Failed
    );
    assert!(harness.receiver.try_recv().is_err());
    assert!(
        !harness
            .supervisor
            .snapshot()
            .hot_pixel_calibration
            .is_current()
    );
}

#[test]
fn hot_pixel_calibrated_recording_rejects_a_stale_pre_apply_baseline() {
    let harness = CalibratedRecordingHarness::new();
    harness.start("stale-baseline.mcap");
    let baseline_generation = next_hot_pixel_control(
        &harness.receiver,
        capture_protocol::wire::CommandKind::StartHotPixelBaseline,
    );
    let mut snapshot = harness.supervisor.snapshot();
    assert!(accept_hot_pixel_baseline_report(
        &mut snapshot,
        hot_pixel_calibration_report(baseline_generation + 1, &[(17, 23)])
    ));
    snapshot.hot_pixel.lifecycle = HotPixelBaselineLifecycle::Idle;
    *harness
        .supervisor
        .inner
        .lock()
        .expect("camera configuration supervisor test operation") = snapshot;
    let failure = match harness.supervisor.advance_calibrated_recording() {
        CalibratedRecordingAdvance::Failed(failure) => failure,
        other => panic!("expected a stale-report failure, got {other:?}"),
    };
    assert_eq!(failure.stage, CalibratedRecordingFailureStage::Baseline);
    assert_eq!(
        failure.reason,
        CalibratedRecordingFailureReason::BaselineReportStale {
            report_generation: baseline_generation + 1,
            requested_generation: baseline_generation,
        }
    );
    assert!(harness.receiver.try_recv().is_err());
    assert!(
        harness
            .supervisor
            .snapshot()
            .hot_pixel_calibration
            .record()
            .is_none()
    );
}

#[test]
fn hot_pixel_calibrated_recording_rejects_a_stale_report_as_post_mask_verification() {
    let harness = CalibratedRecordingHarness::new();
    harness.start("stale-verification.mcap");
    let baseline_generation = next_hot_pixel_control(
        &harness.receiver,
        capture_protocol::wire::CommandKind::StartHotPixelBaseline,
    );
    harness.accept_completed_baseline();
    assert_eq!(
        harness.supervisor.advance_calibrated_recording(),
        CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Apply)
    );
    next_configuration_control(&harness.receiver);
    harness.acknowledge_mask_apply();
    assert_eq!(
        harness.supervisor.advance_calibrated_recording(),
        CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Reopen)
    );
    next_configuration_control(&harness.receiver);
    harness.acknowledge_reopen();
    assert_eq!(
        harness.supervisor.advance_calibrated_recording(),
        CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Verification)
    );
    let verification_generation = next_hot_pixel_control(
        &harness.receiver,
        capture_protocol::wire::CommandKind::StartHotPixelBaseline,
    );
    let mut snapshot = harness.supervisor.snapshot();
    assert!(accept_hot_pixel_baseline_report(
        &mut snapshot,
        hot_pixel_calibration_report(baseline_generation, &[])
    ));
    snapshot.hot_pixel.lifecycle = HotPixelBaselineLifecycle::Idle;
    *harness
        .supervisor
        .inner
        .lock()
        .expect("camera configuration supervisor test operation") = snapshot;
    let failure = match harness.supervisor.advance_calibrated_recording() {
        CalibratedRecordingAdvance::Failed(failure) => failure,
        other => panic!("expected a stale verification failure, got {other:?}"),
    };
    assert_eq!(failure.stage, CalibratedRecordingFailureStage::Verification);
    assert_eq!(
        failure.reason,
        CalibratedRecordingFailureReason::VerificationReportStale {
            report_generation: baseline_generation,
            requested_generation: verification_generation,
        }
    );
    assert!(harness.receiver.try_recv().is_err());
    assert!(
        !harness
            .supervisor
            .snapshot()
            .hot_pixel_calibration
            .is_current()
    );
}

#[test]
fn hot_pixel_calibrated_recording_apply_rejection_blocks_recording() {
    let harness = CalibratedRecordingHarness::new();
    harness.start("rejected-apply.mcap");
    next_hot_pixel_control(
        &harness.receiver,
        capture_protocol::wire::CommandKind::StartHotPixelBaseline,
    );
    harness.accept_completed_baseline();
    assert_eq!(
        harness.supervisor.advance_calibrated_recording(),
        CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Apply)
    );
    next_configuration_control(&harness.receiver);
    harness.reject_pending_configuration("fixture rejected the mask apply");
    let failure = match harness.supervisor.advance_calibrated_recording() {
        CalibratedRecordingAdvance::Failed(failure) => failure,
        other => panic!("expected an apply failure, got {other:?}"),
    };
    assert_eq!(failure.stage, CalibratedRecordingFailureStage::Apply);
    assert_eq!(
        failure.reason,
        CalibratedRecordingFailureReason::CalibrationInvalidated(
            HotPixelCalibrationInvalidationReason::ConfigurationRejected
        )
    );
    assert!(harness.receiver.try_recv().is_err());
}

#[test]
fn hot_pixel_calibrated_recording_reopen_rejection_blocks_recording() {
    let harness = CalibratedRecordingHarness::new();
    harness.start("rejected-reopen.mcap");
    next_hot_pixel_control(
        &harness.receiver,
        capture_protocol::wire::CommandKind::StartHotPixelBaseline,
    );
    harness.accept_completed_baseline();
    assert_eq!(
        harness.supervisor.advance_calibrated_recording(),
        CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Apply)
    );
    next_configuration_control(&harness.receiver);
    harness.acknowledge_mask_apply();
    assert_eq!(
        harness.supervisor.advance_calibrated_recording(),
        CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Reopen)
    );
    next_configuration_control(&harness.receiver);
    harness.reject_pending_configuration("fixture rejected the camera reopen");
    let failure = match harness.supervisor.advance_calibrated_recording() {
        CalibratedRecordingAdvance::Failed(failure) => failure,
        other => panic!("expected a reopen failure, got {other:?}"),
    };
    assert_eq!(failure.stage, CalibratedRecordingFailureStage::Reopen);
    assert_eq!(
        failure.reason,
        CalibratedRecordingFailureReason::ReopenRejected
    );
    assert!(harness.receiver.try_recv().is_err());
}

#[test]
fn hot_pixel_calibrated_recording_without_verification_never_starts_recording() {
    let harness = CalibratedRecordingHarness::new();
    harness.start_without_verification("unverified-trial.mcap");
    next_hot_pixel_control(
        &harness.receiver,
        capture_protocol::wire::CommandKind::StartHotPixelBaseline,
    );
    harness.accept_completed_baseline();
    assert_eq!(
        harness.supervisor.advance_calibrated_recording(),
        CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Apply)
    );
    next_configuration_control(&harness.receiver);
    harness.acknowledge_mask_apply();
    assert_eq!(
        harness.supervisor.advance_calibrated_recording(),
        CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Reopen)
    );
    next_configuration_control(&harness.receiver);
    harness.acknowledge_reopen();
    let failure = match harness.supervisor.advance_calibrated_recording() {
        CalibratedRecordingAdvance::Failed(failure) => failure,
        other => panic!("expected a verification failure, got {other:?}"),
    };
    assert_eq!(failure.stage, CalibratedRecordingFailureStage::Verification);
    assert_eq!(
        failure.reason,
        CalibratedRecordingFailureReason::VerificationNotRequested
    );
    assert!(harness.receiver.try_recv().is_err());
}

#[test]
fn hot_pixel_calibrated_recording_blocks_recording_when_the_active_mask_changes_after_verification()
{
    let harness = CalibratedRecordingHarness::new();
    harness.start("changed-mask.mcap");
    next_hot_pixel_control(
        &harness.receiver,
        capture_protocol::wire::CommandKind::StartHotPixelBaseline,
    );
    harness.accept_completed_baseline();
    assert_eq!(
        harness.supervisor.advance_calibrated_recording(),
        CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Apply)
    );
    next_configuration_control(&harness.receiver);
    harness.acknowledge_mask_apply();
    assert_eq!(
        harness.supervisor.advance_calibrated_recording(),
        CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Reopen)
    );
    next_configuration_control(&harness.receiver);
    harness.acknowledge_reopen();
    assert_eq!(
        harness.supervisor.advance_calibrated_recording(),
        CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Verification)
    );
    let verification_generation = next_hot_pixel_control(
        &harness.receiver,
        capture_protocol::wire::CommandKind::StartHotPixelBaseline,
    );
    harness.accept_report(verification_generation, &[]);
    let mut snapshot = harness.supervisor.snapshot();
    assert!(snapshot.hot_pixel_calibration.is_current());
    snapshot
        .acknowledged_configuration
        .as_mut()
        .expect("camera configuration supervisor test operation")
        .pixel_mask = vec![0; native_stream_types::EVK4_HOT_PIXEL_PROFILE.mask.word_count];
    snapshot
        .configuration_state
        .as_mut()
        .expect("camera configuration supervisor test operation")
        .applied
        .as_mut()
        .expect("camera configuration supervisor test operation")
        .pixel_mask = vec![0; native_stream_types::EVK4_HOT_PIXEL_PROFILE.mask.word_count];
    *harness
        .supervisor
        .inner
        .lock()
        .expect("camera configuration supervisor test operation") = snapshot;
    let failure = match harness.supervisor.advance_calibrated_recording() {
        CalibratedRecordingAdvance::Failed(failure) => failure,
        other => panic!("expected a changed-mask failure, got {other:?}"),
    };
    assert_eq!(failure.stage, CalibratedRecordingFailureStage::Verification);
    assert_eq!(
        failure.reason,
        CalibratedRecordingFailureReason::VerificationNotCurrent
    );
    assert!(harness.receiver.try_recv().is_err());
}

#[test]
fn hot_pixel_calibrated_recording_cancels_verification_when_the_session_changes() {
    let harness = CalibratedRecordingHarness::new();
    harness.start("verification-cancel.mcap");
    next_hot_pixel_control(
        &harness.receiver,
        capture_protocol::wire::CommandKind::StartHotPixelBaseline,
    );
    harness.accept_completed_baseline();
    assert_eq!(
        harness.supervisor.advance_calibrated_recording(),
        CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Apply)
    );
    next_configuration_control(&harness.receiver);
    harness.acknowledge_mask_apply();
    assert_eq!(
        harness.supervisor.advance_calibrated_recording(),
        CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Reopen)
    );
    next_configuration_control(&harness.receiver);
    harness.acknowledge_reopen();
    assert_eq!(
        harness.supervisor.advance_calibrated_recording(),
        CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Verification)
    );
    next_hot_pixel_control(
        &harness.receiver,
        capture_protocol::wire::CommandKind::StartHotPixelBaseline,
    );
    let next_session = initial_state(53, RecordingPhase::Idle);
    assert!(
        harness
            .supervisor
            .accept_worker_configuration_state_for_test(next_session)
            .is_err()
    );
    let failure = match harness.supervisor.advance_calibrated_recording() {
        CalibratedRecordingAdvance::Failed(failure) => failure,
        other => panic!("expected a verification cancellation, got {other:?}"),
    };
    assert_eq!(failure.stage, CalibratedRecordingFailureStage::Verification);
    assert_eq!(
        failure.reason,
        CalibratedRecordingFailureReason::VerificationCancelled(
            HotPixelBaselineCancellationReason::SessionGenerationChanged
        )
    );
    assert!(harness.receiver.try_recv().is_err());
    assert!(
        !harness
            .supervisor
            .snapshot()
            .hot_pixel_calibration
            .is_current()
    );
}

#[test]
fn hot_pixel_calibrated_recording_rejects_a_second_active_flow() {
    let harness = CalibratedRecordingHarness::new();
    harness.start("first-flow.mcap");
    let error = harness
        .supervisor
        .start_calibrated_recording(
            "second-flow.mcap".into(),
            50,
            HotPixelMaskSelection::Dominant,
            true,
            true,
        )
        .unwrap_err();
    assert!(error.contains("already active"), "{error}");
    next_hot_pixel_control(
        &harness.receiver,
        capture_protocol::wire::CommandKind::StartHotPixelBaseline,
    );
    assert!(harness.receiver.try_recv().is_err());
    assert_eq!(
        harness
            .supervisor
            .calibrated_recording()
            .plan()
            .expect("camera configuration supervisor test operation")
            .destination,
        "first-flow.mcap"
    );
}

#[test]
fn hot_pixel_calibrated_recording_operator_cancel_stops_the_baseline_and_never_records() {
    let harness = CalibratedRecordingHarness::new();
    harness.start("cancelled-by-operator.mcap");
    let baseline_generation = next_hot_pixel_control(
        &harness.receiver,
        capture_protocol::wire::CommandKind::StartHotPixelBaseline,
    );
    let cancellation = harness
        .supervisor
        .cancel_calibrated_recording(CalibratedRecordingCancellationReason::OperatorRequested)
        .expect("active flow cancellation");
    assert_eq!(
        cancellation.stage,
        CalibratedRecordingFailureStage::Baseline
    );
    assert_eq!(
        cancellation.reason,
        CalibratedRecordingCancellationReason::OperatorRequested
    );
    let stopped_generation = next_hot_pixel_control(
        &harness.receiver,
        capture_protocol::wire::CommandKind::StopHotPixelBaseline,
    );
    assert_eq!(stopped_generation, baseline_generation);
    assert!(harness.receiver.try_recv().is_err());
    let state = harness.supervisor.calibrated_recording();
    assert_eq!(state.stage(), CalibratedRecordingStage::Cancelled);
    assert_eq!(
        state
            .cancellation()
            .expect("camera configuration supervisor test operation")
            .reason,
        CalibratedRecordingCancellationReason::OperatorRequested
    );
    assert_eq!(
        harness.supervisor.advance_calibrated_recording(),
        CalibratedRecordingAdvance::Cancelled(cancellation)
    );
    assert_eq!(
        harness
            .supervisor
            .snapshot()
            .hot_pixel
            .cancellation()
            .expect("camera configuration supervisor test operation")
            .reason,
        HotPixelBaselineCancellationReason::CalibratedRecordingStopped
    );
}

#[test]
fn hot_pixel_calibrated_recording_fails_before_recording_when_the_source_is_not_ready() {
    let harness = CalibratedRecordingHarness::new();
    harness.start("source-loss.mcap");
    let baseline_generation = next_hot_pixel_control(
        &harness.receiver,
        capture_protocol::wire::CommandKind::StartHotPixelBaseline,
    );
    harness
        .supervisor
        .inner
        .lock()
        .expect("camera configuration supervisor test operation")
        .camera_ready = false;
    let failure = match harness.supervisor.advance_calibrated_recording() {
        CalibratedRecordingAdvance::Failed(failure) => failure,
        other => panic!("expected a source failure, got {other:?}"),
    };
    assert_eq!(failure.stage, CalibratedRecordingFailureStage::Baseline);
    assert_eq!(
        failure.reason,
        CalibratedRecordingFailureReason::SourceNotReady
    );
    assert_eq!(
        next_hot_pixel_control(
            &harness.receiver,
            capture_protocol::wire::CommandKind::StopHotPixelBaseline,
        ),
        baseline_generation
    );
    assert!(harness.receiver.try_recv().is_err());
}

#[test]
fn supervisor_api_emits_typed_mask_and_absent_rate_limiter_request() {
    let supervisor = Supervisor::new();
    let state = initial_state(73, RecordingPhase::Idle);
    let capabilities = configuration::evk4_device_capabilities("fixture", None)
        .expect("camera configuration supervisor test operation");
    let (sender, receiver) = mpsc::sync_channel(8);
    *supervisor
        .control
        .lock()
        .expect("camera configuration supervisor test operation") = Some(sender);
    *supervisor
        .inner
        .lock()
        .expect("camera configuration supervisor test operation") = Snapshot {
        phase: Phase::Running,
        source: Some(capture_protocol::Source::Camera),
        camera_ready: true,
        configuration_state: Some(state.clone()),
        device_capabilities: Some(capabilities),
        diagnostics: Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle))),
        ..Snapshot::default()
    };
    let mut draft = state.clone();
    draft.requested.pixel_mask[0] = 1;
    draft.requested.rate_limiter = None;
    supervisor
        .submit_configuration_state(draft)
        .expect("camera configuration supervisor test operation");
    let Control::Configuration(packet, generation, request_id) = receiver
        .try_recv()
        .expect("camera configuration supervisor test operation")
    else {
        panic!("production supervisor did not enqueue a configuration envelope");
    };
    assert_eq!((generation, request_id), (73, 2));
    let decoded = configuration::decode_configuration_state(&packet, Some(73), Some(1), None)
        .expect("camera configuration supervisor test operation");
    assert_eq!(decoded.requested.pixel_mask[0], 1);
    assert_eq!(decoded.requested.rate_limiter, None);
    assert_eq!(decoded.current, None);
    assert_eq!(decoded.applied, None);
    assert_eq!(
        supervisor.snapshot().pending_configuration_request,
        Some((73, 2))
    );
}

#[test]
fn display_request_encodes_acknowledged_camera_shadow_not_caller_fields() {
    let supervisor = Supervisor::new();
    let mut acknowledged_state = initial_state(77, RecordingPhase::Idle);
    let acknowledged = DeviceSensorConfiguration::default();
    acknowledged_state.current = Some(acknowledged.clone());
    acknowledged_state.current_origin = ValueOrigin::ApplicationShadow;
    acknowledged_state.applied = Some(acknowledged.clone());
    acknowledged_state.applied_origin = ValueOrigin::ApplicationShadow;
    acknowledged_state.apply_status = ApplyStatus::AppliedUnverified;
    acknowledged_state.readback_mode = ReadbackMode::ApplicationShadow;
    acknowledged_state.acknowledged_request_id = acknowledged_state.request_id;
    let (sender, receiver) = mpsc::sync_channel(8);
    *supervisor
        .control
        .lock()
        .expect("camera configuration supervisor test operation") = Some(sender);
    *supervisor
        .inner
        .lock()
        .expect("camera configuration supervisor test operation") = Snapshot {
        phase: Phase::Running,
        source: Some(capture_protocol::Source::Camera),
        camera_ready: true,
        configuration_state: Some(acknowledged_state.clone()),
        ..Snapshot::default()
    };
    let mut request = acknowledged_state;
    request.visualization.display_mode = capture_protocol::wire::DisplayMode::Automatic;
    request.visualization.display_preset = capture_protocol::wire::DisplayPreset::Detail;
    request.visualization.accumulation_ms = 25;
    let mut forged_current = acknowledged.clone();
    forged_current.biases.pr = 901;
    let mut forged_applied = acknowledged.clone();
    forged_applied.biases.fo = -902;
    request.current = Some(forged_current);
    request.current_origin = ValueOrigin::DriverDefault;
    request.applied = Some(forged_applied);
    request.applied_origin = ValueOrigin::ApplicationRequest;
    request.readback_mode = ReadbackMode::Unavailable;
    supervisor
        .submit_configuration_state(request)
        .expect("camera configuration supervisor test operation");
    let Control::Configuration(packet, generation, request_id) = receiver
        .try_recv()
        .expect("camera configuration supervisor test operation")
    else {
        panic!("production supervisor did not enqueue the display request");
    };
    assert_eq!((generation, request_id), (77, 2));
    let decoded = configuration::decode_configuration_state(&packet, Some(77), Some(1), None)
        .expect("camera configuration supervisor test operation");
    assert_eq!(decoded.current, Some(acknowledged.clone()));
    assert_eq!(decoded.current_origin, ValueOrigin::ApplicationShadow);
    assert_eq!(decoded.applied, Some(acknowledged));
    assert_eq!(decoded.applied_origin, ValueOrigin::ApplicationShadow);
    assert_eq!(decoded.readback_mode, ReadbackMode::ApplicationShadow);
    assert_eq!(decoded.acknowledged_request_id, 0);
    assert_eq!(decoded.apply_status, ApplyStatus::Pending);
    assert_eq!(
        decoded.visualization.display_mode,
        capture_protocol::wire::DisplayMode::Automatic
    );
    assert_eq!(
        decoded.visualization.display_preset,
        capture_protocol::wire::DisplayPreset::Detail
    );
}

#[test]
fn supervisor_rejects_configuration_for_non_camera_source_without_enqueue() {
    let supervisor = Supervisor::new();
    let state = initial_state(74, RecordingPhase::Idle);
    let (sender, receiver) = mpsc::sync_channel(8);
    *supervisor
        .control
        .lock()
        .expect("camera configuration supervisor test operation") = Some(sender);
    *supervisor
        .inner
        .lock()
        .expect("camera configuration supervisor test operation") = Snapshot {
        phase: Phase::Running,
        source: Some(capture_protocol::Source::Synthetic),
        camera_ready: false,
        configuration_state: Some(state.clone()),
        ..Snapshot::default()
    };
    let mut request = state;
    request.requested.enable_output = false;
    assert!(
        supervisor
            .submit_configuration_state(request)
            .unwrap_err()
            .contains("physical camera controls require a ready, active camera")
    );
    assert!(receiver.try_recv().is_err());
    assert_eq!(supervisor.snapshot().pending_configuration_request, None);
}

#[test]
fn supervisor_explicit_reopen_route_accepts_valid_open_time_draft_only() {
    let supervisor = Supervisor::new();
    let state = initial_state(78, RecordingPhase::Idle);
    let (sender, receiver) = mpsc::sync_channel(8);
    *supervisor
        .control
        .lock()
        .expect("camera configuration supervisor test operation") = Some(sender);
    *supervisor
        .inner
        .lock()
        .expect("camera configuration supervisor test operation") = Snapshot {
        phase: Phase::Running,
        source: Some(capture_protocol::Source::Camera),
        camera_ready: true,
        diagnostics: Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle))),
        device_capabilities: Some(
            configuration::evk4_device_capabilities("0.17.0", None)
                .expect("camera configuration supervisor test operation"),
        ),
        configuration_state: Some(state.clone()),
        ..Snapshot::default()
    };

    let mut draft = state;
    draft.requested.clock = capture_protocol::wire::ClockValue::External;
    draft.requested.enable_external_trigger = false;
    draft.requested.rate_limiter = Some(configuration::RateLimiter {
        reference_period_us: 31,
        maximum_events_per_period: 4_000_000,
    });

    assert!(
        supervisor
            .submit_configuration_state(draft.clone())
            .is_err()
    );
    assert!(receiver.try_recv().is_err());
    supervisor
        .submit_camera_reopen_state(draft)
        .expect("camera configuration supervisor test operation");
    let Control::Configuration(packet, generation, request_id) = receiver
        .try_recv()
        .expect("camera configuration supervisor test operation")
    else {
        panic!("production supervisor did not enqueue the reopen request");
    };
    assert_eq!((generation, request_id), (78, 2));
    let decoded = configuration::decode_camera_reconnect_request(&packet)
        .expect("camera configuration supervisor test operation");
    assert_eq!(
        decoded.requested.clock,
        capture_protocol::wire::ClockValue::External
    );
    assert!(!decoded.requested.enable_external_trigger);
    assert_eq!(
        decoded.requested.rate_limiter,
        Some(configuration::RateLimiter {
            reference_period_us: 31,
            maximum_events_per_period: 4_000_000,
        })
    );
}

#[test]
fn supervisor_admits_only_native_threshold_wire_representation_through_the_live_queue() {
    let supervisor = Supervisor::new();
    let state = initial_state(81, RecordingPhase::Idle);
    let (sender, receiver) = mpsc::sync_channel(8);
    *supervisor
        .control
        .lock()
        .expect("camera configuration supervisor test operation") = Some(sender);
    let legacy_capabilities = configuration::evk4_device_capabilities("0.18.2", None)
        .expect("camera configuration supervisor test operation");
    let legacy_threshold = legacy_capabilities
        .attributes
        .iter()
        .find(|attribute| attribute.id == capture_protocol::wire::AttributeId::BiasDiffOn)
        .expect("camera configuration supervisor test operation");
    assert_eq!(
        legacy_capabilities.model,
        capture_protocol::wire::DeviceModel::PropheseeEvk4
    );
    assert_eq!(legacy_capabilities.driver_name, "neuromorphic_drivers");
    assert_eq!(legacy_capabilities.driver_version, "0.18.2");
    assert_eq!(
        legacy_threshold.bounds.knowledge,
        capture_protocol::wire::ConstraintKnowledge::Unknown
    );
    assert_eq!(
        legacy_threshold.bounds.provenance,
        capture_protocol::wire::ConstraintProvenance::Unknown
    );
    assert!(legacy_threshold.bounds.minimum.is_none());
    assert!(legacy_threshold.bounds.maximum.is_none());
    *supervisor
        .inner
        .lock()
        .expect("camera configuration supervisor test operation") = Snapshot {
        phase: Phase::Running,
        source: Some(capture_protocol::Source::Camera),
        camera_ready: true,
        diagnostics: Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle))),
        device_capabilities: Some(legacy_capabilities),
        configuration_state: Some(state.clone()),
        ..Snapshot::default()
    };
    let mut requested = state.clone();
    requested.requested.biases.diff_on = 1;
    let error = supervisor
        .submit_configuration_state(requested)
        .unwrap_err();
    assert!(
        error.contains("device-reported safe bounds are unavailable for BiasDiffOn"),
        "{error}"
    );
    assert!(receiver.try_recv().is_err());

    let native_capabilities = configuration::evk4_device_capabilities("0.17.0", None)
        .expect("camera configuration supervisor test operation");
    let native_threshold = native_capabilities
        .attributes
        .iter()
        .find(|attribute| attribute.id == capture_protocol::wire::AttributeId::BiasDiffOff)
        .expect("camera configuration supervisor test operation");
    assert_eq!(
        native_capabilities.model,
        capture_protocol::wire::DeviceModel::PropheseeEvk4
    );
    assert_eq!(native_capabilities.driver_name, "neuromorphic_drivers");
    assert_eq!(native_capabilities.driver_version, "0.17.0");
    assert_eq!(
        native_threshold.bounds.provenance,
        capture_protocol::wire::ConstraintProvenance::WireType
    );
    assert_eq!(
        native_threshold.bounds.minimum,
        Some(configuration::CapabilityValue::Int16(0))
    );
    assert_eq!(
        native_threshold.bounds.maximum,
        Some(configuration::CapabilityValue::Int16(i16::from(u8::MAX)))
    );
    *supervisor
        .inner
        .lock()
        .expect("camera configuration supervisor test operation") = Snapshot {
        phase: Phase::Running,
        source: Some(capture_protocol::Source::Camera),
        camera_ready: true,
        diagnostics: Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle))),
        device_capabilities: Some(native_capabilities),
        configuration_state: Some(state.clone()),
        ..Snapshot::default()
    };
    let mut requested = state.clone();
    requested.requested.biases.diff_off = i16::from(u8::MAX);
    supervisor
        .submit_configuration_state(requested.clone())
        .expect("camera configuration supervisor test operation");
    let Control::Configuration(packet, generation, request_id) = receiver
        .try_recv()
        .expect("camera configuration supervisor test operation")
    else {
        panic!("production supervisor did not enqueue a live threshold request");
    };
    assert_eq!((generation, request_id), (81, 2));
    let decoded = configuration::decode_configuration_state(&packet, Some(81), Some(1), None)
        .expect("camera configuration supervisor test operation");
    assert_eq!(decoded.requested.biases.diff_on, 0);
    assert_eq!(decoded.requested.biases.diff_off, i16::from(u8::MAX));
    assert_eq!(decoded.apply_status, ApplyStatus::Pending);
    assert_eq!(decoded.applied, state.applied);
    assert_eq!(decoded.readback_mode, ReadbackMode::Unavailable);
}

#[test]
fn supervisor_rejects_reopen_during_recording_and_stale_generation() {
    let supervisor = Supervisor::new();
    let state = initial_state(78, RecordingPhase::Recording);
    let (sender, receiver) = mpsc::sync_channel(8);
    *supervisor
        .control
        .lock()
        .expect("camera configuration supervisor test operation") = Some(sender);
    *supervisor
        .inner
        .lock()
        .expect("camera configuration supervisor test operation") = Snapshot {
        phase: Phase::Running,
        source: Some(capture_protocol::Source::Camera),
        camera_ready: true,
        diagnostics: Some(diagnostics_with_recording_phase(Some(
            RecordingPhase::Recording,
        ))),
        device_capabilities: Some(
            configuration::evk4_device_capabilities("0.17.0", None)
                .expect("camera configuration supervisor test operation"),
        ),
        configuration_state: Some(state.clone()),
        ..Snapshot::default()
    };
    assert!(
        supervisor
            .submit_camera_reopen_state(state.clone())
            .is_err()
    );
    assert!(receiver.try_recv().is_err());
    let mut draft = state;
    draft.requested.clock = capture_protocol::wire::ClockValue::External;
    assert!(
        supervisor
            .submit_camera_reopen_state(draft.clone())
            .is_err()
    );
    assert!(receiver.try_recv().is_err());

    let mut stale = draft;
    stale.session_generation = 77;
    assert!(supervisor.submit_camera_reopen_state(stale).is_err());
    assert!(receiver.try_recv().is_err());
}

#[test]
fn supervisor_accepts_only_matching_fresh_generation_after_reopen() {
    let requested = DeviceSensorConfiguration {
        clock: capture_protocol::wire::ClockValue::External,
        enable_external_trigger: false,
        rate_limiter: Some(configuration::RateLimiter {
            reference_period_us: 31,
            maximum_events_per_period: 4_000_000,
        }),
        ..DeviceSensorConfiguration::default()
    };
    let mut pending = initial_state(78, RecordingPhase::Idle);
    pending.request_id = 3;
    pending.acknowledged_request_id = 2;
    pending.requested = requested.clone();
    pending.apply_status = ApplyStatus::Pending;
    let mut snapshot = Snapshot {
        configuration_state: Some(pending),
        pending_configuration_request: Some((78, 3)),
        pending_camera_reopen: true,
        session_errors: vec![SessionDiagnostic::from_category(
            crate::session_diagnostics::DiagnosticCategory::CameraUnavailable,
            "previous camera generation failed",
        )],
        stderr: "previous generation log".into(),
        ..Snapshot::default()
    };
    let mut reopened = initial_state(79, RecordingPhase::Idle);
    reopened.requested = requested.clone();
    reopened.current = Some(requested.clone());
    reopened.current_origin = ValueOrigin::ApplicationShadow;
    reopened.applied = Some(requested.clone());
    reopened.applied_origin = ValueOrigin::ApplicationShadow;
    reopened.apply_status = ApplyStatus::AppliedUnverified;
    reopened.request_id = 1;
    reopened.acknowledged_request_id = 1;

    let mut stale_acknowledgement = reopened.clone();
    stale_acknowledgement.acknowledged_request_id = 2;
    assert!(accept_configuration_state(&mut snapshot, stale_acknowledgement).is_err());
    assert_eq!(snapshot.pending_configuration_request, Some((78, 3)));
    assert!(snapshot.pending_camera_reopen);

    accept_configuration_state(&mut snapshot, reopened.clone())
        .expect("camera configuration supervisor test operation");

    assert_eq!(snapshot.configuration_state, Some(reopened));
    assert_eq!(snapshot.pending_configuration_request, None);
    assert!(!snapshot.pending_camera_reopen);
    assert_eq!(snapshot.acknowledged_configuration, Some(requested));
    assert!(snapshot.session_errors.is_empty());
    assert!(snapshot.stderr.is_empty());
}

#[test]
fn supervisor_retries_failed_sensor_requests_against_the_acknowledged_configuration() {
    for apply_status in [ApplyStatus::Rejected, ApplyStatus::Failed] {
        let acknowledged = DeviceSensorConfiguration::default();
        let mut failed = initial_state(82, RecordingPhase::Idle);
        failed.request_id = 2;
        failed.acknowledged_request_id = 1;
        failed.requested.enable_output = false;
        failed.current = Some(acknowledged.clone());
        failed.current_origin = ValueOrigin::ApplicationShadow;
        failed.applied = Some(acknowledged.clone());
        failed.applied_origin = ValueOrigin::ApplicationShadow;
        failed.apply_status = apply_status;
        failed.error = Some(format!("{apply_status:?} from the backend"));
        let capabilities = configuration::evk4_device_capabilities("0.17.0", None)
            .expect("camera configuration supervisor test operation");

        let locked = Supervisor::new();
        let (locked_sender, locked_receiver) = mpsc::sync_channel(8);
        *locked
            .control
            .lock()
            .expect("camera configuration supervisor test operation") = Some(locked_sender);
        *locked
            .inner
            .lock()
            .expect("camera configuration supervisor test operation") = Snapshot {
            phase: Phase::Running,
            source: Some(capture_protocol::Source::Camera),
            camera_ready: true,
            diagnostics: Some(diagnostics_with_recording_phase(Some(
                RecordingPhase::Recording,
            ))),
            device_capabilities: Some(capabilities.clone()),
            configuration_state: Some(failed.clone()),
            acknowledged_configuration: Some(acknowledged.clone()),
            ..Snapshot::default()
        };
        let error = locked
            .submit_configuration_state(failed.clone())
            .unwrap_err();
        assert!(error.contains("locked during recording"), "{error}");
        assert!(locked_receiver.try_recv().is_err());
        assert_eq!(locked.snapshot().pending_configuration_request, None);

        let supervisor = Supervisor::new();
        let (sender, receiver) = mpsc::sync_channel(8);
        *supervisor
            .control
            .lock()
            .expect("camera configuration supervisor test operation") = Some(sender);
        *supervisor
            .inner
            .lock()
            .expect("camera configuration supervisor test operation") = Snapshot {
            phase: Phase::Running,
            source: Some(capture_protocol::Source::Camera),
            camera_ready: true,
            diagnostics: Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle))),
            device_capabilities: Some(capabilities),
            configuration_state: Some(failed.clone()),
            acknowledged_configuration: Some(acknowledged.clone()),
            ..Snapshot::default()
        };

        supervisor
            .submit_configuration_state(failed.clone())
            .expect("camera configuration supervisor test operation");
        let Control::Configuration(packet, generation, request_id) = receiver
            .try_recv()
            .expect("camera configuration supervisor test operation")
        else {
            panic!("matching failed request was not re-enqueued by the production supervisor");
        };
        assert_eq!((generation, request_id), (82, 3));
        let decoded = configuration::decode_configuration_state(&packet, Some(82), Some(2), None)
            .expect("camera configuration supervisor test operation");
        assert_eq!(decoded.requested, failed.requested);
        assert_eq!(decoded.apply_status, ApplyStatus::Pending);
        assert_eq!(decoded.acknowledged_request_id, 0);
        assert_eq!(decoded.current, Some(acknowledged.clone()));
        assert_eq!(decoded.applied, Some(acknowledged.clone()));

        let accepted = supervisor.snapshot();
        assert_eq!(accepted.pending_configuration_request, Some((82, 3)));
        assert_eq!(
            accepted.acknowledged_configuration,
            Some(acknowledged.clone())
        );
        assert_eq!(
            accepted
                .configuration_state
                .as_ref()
                .expect("camera configuration supervisor test operation")
                .acknowledged_request_id,
            1
        );
        assert_eq!(
            accepted
                .configuration_state
                .as_ref()
                .expect("camera configuration supervisor test operation")
                .applied,
            Some(acknowledged.clone())
        );
    }
}

#[test]
fn supervisor_does_not_accept_unrequested_or_mismatched_new_generation() {
    let mut pending = initial_state(78, RecordingPhase::Idle);
    pending.request_id = 2;
    pending.requested.clock = capture_protocol::wire::ClockValue::External;
    pending.apply_status = ApplyStatus::Pending;
    let mut snapshot = Snapshot {
        configuration_state: Some(pending),
        pending_configuration_request: Some((78, 2)),
        pending_camera_reopen: true,
        ..Snapshot::default()
    };
    let mut unexpected = initial_state(79, RecordingPhase::Idle);
    unexpected.current = Some(DeviceSensorConfiguration::default());
    unexpected.current_origin = ValueOrigin::ApplicationShadow;
    unexpected.applied = Some(DeviceSensorConfiguration::default());
    unexpected.applied_origin = ValueOrigin::ApplicationShadow;
    unexpected.apply_status = ApplyStatus::AppliedUnverified;
    unexpected.acknowledged_request_id = 1;

    assert!(accept_configuration_state(&mut snapshot, unexpected).is_err());
    assert_eq!(snapshot.pending_configuration_request, Some((78, 2)));
    assert!(snapshot.pending_camera_reopen);
}

#[test]
fn supervisor_admits_display_only_request_during_synthetic_recording() {
    let supervisor = Supervisor::new();
    let state = initial_state(78, RecordingPhase::Recording);
    let (sender, receiver) = mpsc::sync_channel(8);
    *supervisor
        .control
        .lock()
        .expect("camera configuration supervisor test operation") = Some(sender);
    *supervisor
        .inner
        .lock()
        .expect("camera configuration supervisor test operation") = Snapshot {
        phase: Phase::Running,
        source: Some(capture_protocol::Source::Synthetic),
        camera_ready: false,
        configuration_state: Some(state.clone()),
        ..Snapshot::default()
    };
    let mut request = state;
    request.visualization.display_mode = capture_protocol::wire::DisplayMode::Automatic;
    request.visualization.display_preset = capture_protocol::wire::DisplayPreset::Context;
    supervisor
        .submit_configuration_state(request)
        .expect("camera configuration supervisor test operation");
    let Control::Configuration(packet, generation, request_id) = receiver
        .try_recv()
        .expect("camera configuration supervisor test operation")
    else {
        panic!("production supervisor did not enqueue synthetic display settings");
    };
    assert_eq!((generation, request_id), (78, 2));
    let decoded = configuration::decode_configuration_state(&packet, Some(78), Some(1), None)
        .expect("camera configuration supervisor test operation");
    assert_eq!(decoded.requested, DeviceSensorConfiguration::default());
    assert_eq!(decoded.recording.phase, RecordingPhase::Recording);
    assert_eq!(
        decoded.visualization.display_mode,
        capture_protocol::wire::DisplayMode::Automatic
    );
    assert_eq!(
        decoded.visualization.display_preset,
        capture_protocol::wire::DisplayPreset::Context
    );
    assert_eq!(
        supervisor.snapshot().pending_configuration_request,
        Some((78, 2))
    );
}

#[test]
fn unknown_reported_bias_bounds_reject_only_changed_biases() {
    let before = DeviceSensorConfiguration::default();
    let mut after = before.clone();
    after.x_mask[0] = 1;
    let unknown = configuration::evk4_device_capabilities("fixture", None)
        .expect("camera configuration supervisor test operation");
    assert!(validate_live_sensor_changes(&before, &after, Some(&unknown)).is_ok());
    after.biases.fo = 1;
    assert!(
        validate_live_sensor_changes(&before, &after, Some(&unknown))
            .unwrap_err()
            .contains("bounds are unavailable")
    );
    let mut bounds = configuration::BiasBoundsTable::new();
    bounds.insert(
        configuration::BiasField::Fo,
        configuration::BiasBounds::new(0, 2)
            .expect("camera configuration supervisor test operation"),
    );
    let known = configuration::evk4_device_capabilities("fixture", Some(&bounds))
        .expect("camera configuration supervisor test operation");
    assert!(validate_live_sensor_changes(&before, &after, Some(&known)).is_ok());
    after.biases.fo = 3;
    assert!(validate_live_sensor_changes(&before, &after, Some(&known)).is_err());
}

#[test]
fn stale_or_replayed_diagnostics_never_replace_the_reader_state() {
    let mut reader = ReaderState::default();
    let mut current = diagnostics_with_recording_phase(Some(RecordingPhase::Recording));
    current.session_generation = 73;
    current.diagnostic_sequence = 9;
    assert!(accept_worker_diagnostics(&mut reader, current));
    let accepted = reader.diagnostics.clone().expect("accepted diagnostics");

    let mut older_generation = diagnostics_with_recording_phase(Some(RecordingPhase::Idle));
    older_generation.session_generation = 72;
    older_generation.diagnostic_sequence = 10;
    assert!(!accept_worker_diagnostics(&mut reader, older_generation));
    assert_eq!(reader.diagnostics.as_ref(), Some(&accepted));

    let mut replayed_sequence = diagnostics_with_recording_phase(Some(RecordingPhase::Idle));
    replayed_sequence.session_generation = 73;
    replayed_sequence.diagnostic_sequence = 9;
    assert!(!accept_worker_diagnostics(&mut reader, replayed_sequence));
    assert_eq!(reader.diagnostics.as_ref(), Some(&accepted));

    let mut newer = diagnostics_with_recording_phase(Some(RecordingPhase::Flushing));
    newer.session_generation = 73;
    newer.diagnostic_sequence = 10;
    assert!(accept_worker_diagnostics(&mut reader, newer));
    assert_eq!(
        reader
            .diagnostics
            .as_ref()
            .and_then(|value| value.recording.phase),
        Some(RecordingPhase::Flushing)
    );
}

#[test]
fn reader_accepts_retry_after_rejected_start_but_not_after_incomplete_failure() {
    let mut reader = ReaderState::default();
    let mut rejected = diagnostics_with_recording_phase(Some(RecordingPhase::Failed));
    rejected.session_generation = 73;
    rejected.diagnostic_sequence = 1;
    rejected.recording.outcome = capture_protocol::wire::RecordingOutcome::Rejected;
    assert!(accept_worker_diagnostics(&mut reader, rejected));

    let mut restarted = diagnostics_with_recording_phase(Some(RecordingPhase::Starting));
    restarted.session_generation = 73;
    restarted.diagnostic_sequence = 2;
    assert!(accept_worker_diagnostics(&mut reader, restarted));
    assert_eq!(
        reader
            .diagnostics
            .as_ref()
            .and_then(|value| value.recording.phase),
        Some(RecordingPhase::Starting)
    );

    let mut incomplete = diagnostics_with_recording_phase(Some(RecordingPhase::Failed));
    incomplete.session_generation = 73;
    incomplete.diagnostic_sequence = 3;
    incomplete.recording.outcome = capture_protocol::wire::RecordingOutcome::FailedIncomplete;
    assert!(accept_worker_diagnostics(&mut reader, incomplete));
    let mut later_idle = diagnostics_with_recording_phase(Some(RecordingPhase::Idle));
    later_idle.session_generation = 73;
    later_idle.diagnostic_sequence = 4;
    assert!(!accept_worker_diagnostics(&mut reader, later_idle));
    assert_eq!(
        reader
            .diagnostics
            .as_ref()
            .and_then(|value| value.recording.phase),
        Some(RecordingPhase::Failed)
    );
}

#[test]
fn reader_accepts_healthy_higher_generation_after_terminal_recording_failure() {
    let mut reader = ReaderState::default();
    let mut failed = diagnostics_with_recording_phase(Some(RecordingPhase::Failed));
    failed.session_generation = 73;
    failed.diagnostic_sequence = 1;
    failed.recording.outcome = capture_protocol::wire::RecordingOutcome::FailedIncomplete;
    failed.recording.error = Some("terminal recording failure".into());
    assert!(accept_worker_diagnostics(&mut reader, failed));

    let mut stale_same_session = diagnostics_with_recording_phase(Some(RecordingPhase::Idle));
    stale_same_session.session_generation = 73;
    stale_same_session.diagnostic_sequence = 2;
    assert!(!accept_worker_diagnostics(&mut reader, stale_same_session));
    assert_eq!(
        reader
            .diagnostics
            .as_ref()
            .and_then(|value| value.recording.phase),
        Some(RecordingPhase::Failed)
    );

    let mut healthy = diagnostics_with_recording_phase(Some(RecordingPhase::Recording));
    healthy.session_generation = 74;
    healthy.diagnostic_sequence = 1;
    healthy.acquisition.total_events = Some(42);
    healthy.acquisition.total_rate_hz = Some(1234.5);
    assert!(accept_worker_diagnostics(&mut reader, healthy));
    let accepted = reader
        .diagnostics
        .as_ref()
        .expect("healthy session diagnostics");
    assert_eq!(accepted.session_generation, 74);
    assert_eq!(accepted.recording.phase, Some(RecordingPhase::Recording));
    assert_eq!(accepted.acquisition.total_events, Some(42));
    assert_eq!(accepted.acquisition.total_rate_hz, Some(1234.5));

    let mut healthy_next = diagnostics_with_recording_phase(Some(RecordingPhase::Idle));
    healthy_next.session_generation = 74;
    healthy_next.diagnostic_sequence = 2;
    healthy_next.acquisition.total_events = Some(84);
    assert!(accept_worker_diagnostics(&mut reader, healthy_next));
    let accepted = reader
        .diagnostics
        .as_ref()
        .expect("later healthy diagnostics");
    assert_eq!(accepted.recording.phase, Some(RecordingPhase::Idle));
    assert_eq!(accepted.acquisition.total_events, Some(84));

    let mut stale_sequence = diagnostics_with_recording_phase(Some(RecordingPhase::Recording));
    stale_sequence.session_generation = 73;
    stale_sequence.diagnostic_sequence = 99;
    assert!(!accept_worker_diagnostics(&mut reader, stale_sequence));
    assert_eq!(
        reader
            .diagnostics
            .as_ref()
            .expect("camera configuration supervisor test operation")
            .session_generation,
        74
    );
}

#[test]
fn idle_error_unlocks_recording_context_without_clearing_the_visible_failure() {
    let mut snapshot = Snapshot {
        phase: Phase::Running,
        source: Some(capture_protocol::Source::Synthetic),
        diagnostics: Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle))),
        recording_context_locked: true,
        ..Snapshot::default()
    };
    {
        let recording = &mut snapshot
            .diagnostics
            .as_mut()
            .expect("camera configuration supervisor test operation")
            .recording;
        recording.error = Some("recording start was rejected".into());
        recording.path = Some("/scratch/idle-failure.mcap".into());
    }
    snapshot.recorded_context_path = Some("/scratch/idle-failure.mcap".into());
    let recording = snapshot
        .diagnostics
        .as_ref()
        .expect("camera configuration supervisor test operation")
        .recording
        .clone();
    reconcile_recording_context(&mut snapshot, &recording);
    assert!(!snapshot.recording_context_locked);
    assert!(!recording_locked(&snapshot));
    assert_eq!(
        snapshot
            .diagnostics
            .as_ref()
            .expect("camera configuration supervisor test operation")
            .recording
            .error
            .as_deref(),
        Some("recording start was rejected")
    );
}

#[test]
fn rejected_start_unlocks_recording_but_incomplete_failure_keeps_it_locked() {
    let mut snapshot = Snapshot {
        phase: Phase::Running,
        source: Some(capture_protocol::Source::Synthetic),
        diagnostics: Some(diagnostics_with_recording_phase(Some(
            RecordingPhase::Failed,
        ))),
        recording_context_locked: true,
        ..Snapshot::default()
    };
    {
        let recording = &mut snapshot
            .diagnostics
            .as_mut()
            .expect("camera configuration supervisor test operation")
            .recording;
        recording.outcome = capture_protocol::wire::RecordingOutcome::Rejected;
        recording.path = Some("/scratch/rejected.mcap".into());
    }
    snapshot.recorded_context_path = Some("/scratch/rejected.mcap".into());
    let recording = snapshot
        .diagnostics
        .as_ref()
        .expect("camera configuration supervisor test operation")
        .recording
        .clone();
    reconcile_recording_context(&mut snapshot, &recording);
    assert!(!snapshot.recording_context_locked);
    assert!(!recording_locked(&snapshot));

    snapshot.recording_context_locked = true;
    {
        let recording = &mut snapshot
            .diagnostics
            .as_mut()
            .expect("camera configuration supervisor test operation")
            .recording;
        recording.outcome = capture_protocol::wire::RecordingOutcome::FailedIncomplete;
    }
    let recording = snapshot
        .diagnostics
        .as_ref()
        .expect("camera configuration supervisor test operation")
        .recording
        .clone();
    reconcile_recording_context(&mut snapshot, &recording);
    assert!(snapshot.recording_context_locked);
    assert!(recording_locked(&snapshot));
}

#[test]
fn live_recording_diagnostics_override_idle_embedded_recording_phase() {
    let snapshot = Snapshot {
        configuration_state: Some(initial_state(73, RecordingPhase::Idle)),
        diagnostics: Some(diagnostics_with_recording_phase(Some(
            RecordingPhase::Recording,
        ))),
        ..Default::default()
    };
    assert!(recording_locked(&snapshot));
}

#[test]
fn recording_lock_fails_closed_without_diagnostics_or_known_recording_phase() {
    let mut snapshot = Snapshot {
        configuration_state: Some(initial_state(73, RecordingPhase::Idle)),
        ..Default::default()
    };
    assert!(recording_locked(&snapshot));
    snapshot.diagnostics = Some(diagnostics_with_recording_phase(None));
    assert!(recording_locked(&snapshot));
    snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle)));
    assert!(!recording_locked(&snapshot));
    snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(
        RecordingPhase::Completed,
    )));
    assert!(!recording_locked(&snapshot));
}

#[test]
fn driver_call_returned_releases_lifecycle_without_advancing_acknowledged_shadow() {
    let mut snapshot = Snapshot {
        configuration_state: Some(initial_state(73, RecordingPhase::Idle)),
        ..Default::default()
    };
    let mut latest = initial_state(73, RecordingPhase::Idle);
    latest.request_id = 2;
    latest.apply_status = ApplyStatus::Pending;
    snapshot.configuration_state = Some(latest.clone());
    snapshot.pending_configuration_request = Some((73, 2));
    let stale = initial_state(73, RecordingPhase::Idle);
    assert!(accept_configuration_state(&mut snapshot, stale).is_err());
    assert_eq!(snapshot.pending_configuration_request, Some((73, 2)));
    assert_eq!(
        snapshot
            .configuration_state
            .as_ref()
            .expect("camera configuration supervisor test operation")
            .request_id,
        2
    );

    let mut returned = latest.clone();
    returned.apply_status = ApplyStatus::DriverCallReturned;
    accept_configuration_state(&mut snapshot, returned.clone())
        .expect("camera configuration supervisor test operation");
    assert_eq!(snapshot.pending_configuration_request, None);
    assert_eq!(snapshot.configuration_state, Some(returned));
    assert_eq!(
        snapshot
            .configuration_state
            .as_ref()
            .expect("camera configuration supervisor test operation")
            .acknowledged_request_id,
        0
    );
    assert!(snapshot.acknowledged_configuration.is_none());

    let mut shadow_changed = latest;
    shadow_changed.apply_status = ApplyStatus::DriverCallReturned;
    shadow_changed.current = Some(DeviceSensorConfiguration::default());
    let mut snapshot = Snapshot {
        pending_configuration_request: Some((73, 2)),
        ..Default::default()
    };
    let mut latest = initial_state(73, RecordingPhase::Idle);
    latest.request_id = 2;
    latest.apply_status = ApplyStatus::Pending;
    snapshot.configuration_state = Some(latest);
    assert!(accept_configuration_state(&mut snapshot, shadow_changed).is_err());
    assert_eq!(snapshot.pending_configuration_request, Some((73, 2)));
}

struct ScriptedInstrumentLink {
    responses: std::collections::BTreeMap<String, VecDeque<String>>,
    last_values: std::collections::BTreeMap<String, String>,
}

impl ScriptedInstrumentLink {
    fn new(entries: Vec<(&str, Vec<&str>)>) -> Self {
        let mut responses: std::collections::BTreeMap<String, VecDeque<String>> =
            std::collections::BTreeMap::new();
        for (query, values) in entries {
            responses.insert(
                query.to_string(),
                values.iter().map(|value| value.to_string()).collect(),
            );
        }
        Self {
            responses,
            last_values: std::collections::BTreeMap::new(),
        }
    }
}

impl native_instruments::InstrumentLink for ScriptedInstrumentLink {
    fn query(&mut self, command: &str) -> Result<String, native_instruments::InstrumentError> {
        if let Some(queue) = self.responses.get_mut(command)
            && let Some(value) = queue.pop_front()
        {
            self.last_values.insert(command.to_string(), value.clone());
            return Ok(value);
        }
        self.last_values.get(command).cloned().ok_or_else(|| {
            native_instruments::InstrumentError::BulkIn {
                context: "fake instrument link query failed".to_owned(),
                source: format!("no scripted response for {command}"),
            }
        })
    }

    fn write(&mut self, _command: &str) -> Result<(), native_instruments::InstrumentError> {
        Ok(())
    }
}

fn scripted_wavegen_link() -> ScriptedInstrumentLink {
    ScriptedInstrumentLink::new(vec![
        ("*IDN?", vec!["Keysight Technologies,33521A,MY50002254,1.0"]),
        ("FUNCtion?", vec!["SINusoid", "SINusoid"]),
        ("FREQuency?", vec!["0.5", "0.5"]),
        ("VOLTage?", vec!["0.36", "0.36"]),
        ("VOLTage:OFFSet?", vec!["0.18", "0.18"]),
        ("PHASe?", vec!["0", "0"]),
        ("OUTPut?", vec!["0", "0"]),
        ("OUTPut:SYNC?", vec!["1", "1"]),
        ("DISPlay?", vec!["1", "0", "0", "1", "1", "0"]),
        ("SYSTem:ERRor?", vec!["+0,No error", "+0,No error"]),
    ])
}

fn scripted_scope_link() -> ScriptedInstrumentLink {
    ScriptedInstrumentLink::new(vec![
        (
            "*IDN?",
            vec!["Keysight Technologies,DSO-X 2024A,MY51290250,1.0"],
        ),
        (":CHANnel4:DISPlay?", vec!["1", "0", "0", "1", "1", "0"]),
        (":CHANnel4:SCALe?", vec!["0.2", "0.2"]),
        (":CHANnel4:COUPling?", vec!["DC", "DC"]),
        (":TIMebase:SCALe?", vec!["0.5", "0.5"]),
        (
            ":DISPlay:INTensity:WAVeform?",
            vec!["75", "0", "0", "75", "75", "0"],
        ),
        (":DISPlay:LABel?", vec!["1", "0", "0", "1", "1", "0"]),
    ])
}

#[test]
fn recording_is_blocked_until_bench_displays_verify() {
    let harness = CalibratedRecordingHarness::new();
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(None, None);
    harness
        .supervisor
        .install_test_bench_instruments(instruments, updates);
    let error = harness
        .supervisor
        .start_recording("dark-gate.mcap".to_owned(), 50)
        .expect_err("unreachable bench instruments must block recording");
    assert!(
        error.contains("not found on USB for display darkening"),
        "{error}"
    );
    assert!(!error.contains(';'), "{error}");
    assert!(harness.receiver.try_recv().is_err());
}

#[test]
fn recording_starts_once_bench_displays_verify_dark_and_blanked() {
    let harness = CalibratedRecordingHarness::new();
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(scripted_wavegen_link())),
        Some(Box::new(scripted_scope_link())),
    );
    harness
        .supervisor
        .install_test_bench_instruments(instruments, updates);
    wait_for_bench_state(
        &harness.supervisor,
        native_instruments::InstrumentDisplayState::DarkConfirmed,
        native_instruments::InstrumentDisplayState::BlankedConfirmed,
    );
    harness
        .supervisor
        .start_recording("dark-verified.mcap".to_owned(), 50)
        .expect("verified bench displays must admit recording");
    assert!(matches!(
        harness.receiver.try_recv(),
        Ok(Control::StartRecording(_))
    ));
}

fn wait_for_bench_state(
    supervisor: &Supervisor,
    wavegen: native_instruments::InstrumentDisplayState,
    scope: native_instruments::InstrumentDisplayState,
) {
    loop {
        let bench = {
            let lifecycle = supervisor
                .bench
                .lifecycle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match &*lifecycle {
                BenchLifecycle::Active { handle, .. } => handle.state(),
                _ => native_instruments::BenchInstrumentsUpdate::default(),
            }
        };
        if bench.wavegen_display == wavegen && bench.scope_display == scope {
            return;
        }
        if matches!(
            bench.wavegen_display,
            native_instruments::InstrumentDisplayState::Failed { .. }
        ) || matches!(
            bench.scope_display,
            native_instruments::InstrumentDisplayState::Failed { .. }
        ) {
            panic!("bench instrument failed while waiting for {wavegen:?}/{scope:?}: {bench:?}");
        }
        let mut guard = supervisor
            .bench
            .updates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .as_mut()
            .expect("test bench updates receiver installed")
            .recv_timeout(Duration::from_secs(5))
            .expect("bench update event must arrive");
        drop(guard);
        supervisor.bench_record_event(BenchEvent::UpdateObserved);
    }
}

fn wait_for_confirmed_display_generation(
    supervisor: &Supervisor,
    minimum_generation: u64,
) -> native_instruments::BenchInstrumentsUpdate {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let state = supervisor.bench_state();
        if state.display_generation >= minimum_generation
            && state.wavegen_display == native_instruments::InstrumentDisplayState::DarkConfirmed
            && state.scope_display == native_instruments::InstrumentDisplayState::BlankedConfirmed
        {
            return state;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for confirmed display generation {minimum_generation}: {state:?}"
        );
        let mut guard = supervisor
            .bench
            .updates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let received = guard
            .as_mut()
            .expect("test bench updates receiver installed")
            .recv_timeout(Duration::from_secs(2))
            .expect("bench update event must arrive");
        drop(guard);
        let _ = received;
        supervisor.bench_record_event(BenchEvent::UpdateObserved);
    }
}

#[test]
fn finishing_recording_restores_bench_displays() {
    let harness = CalibratedRecordingHarness::new();
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(scripted_wavegen_link())),
        Some(Box::new(scripted_scope_link())),
    );
    harness
        .supervisor
        .install_test_bench_instruments(instruments, updates);
    wait_for_bench_state(
        &harness.supervisor,
        native_instruments::InstrumentDisplayState::DarkConfirmed,
        native_instruments::InstrumentDisplayState::BlankedConfirmed,
    );
    harness
        .supervisor
        .start_recording("restore-after.mcap".to_owned(), 50)
        .expect("verified bench displays must admit recording");
    assert!(matches!(
        harness.receiver.try_recv(),
        Ok(Control::StartRecording(_))
    ));
    harness.supervisor.restore_bench_displays_after_recording();
    wait_for_bench_state(
        &harness.supervisor,
        native_instruments::InstrumentDisplayState::Unknown,
        native_instruments::InstrumentDisplayState::Unknown,
    );
}

#[test]
fn recording_attempt_after_restore_redarkens_and_blocks_until_verified() {
    let harness = CalibratedRecordingHarness::new();
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(scripted_wavegen_link())),
        Some(Box::new(scripted_scope_link())),
    );
    harness
        .supervisor
        .install_test_bench_instruments(instruments, updates);
    wait_for_bench_state(
        &harness.supervisor,
        native_instruments::InstrumentDisplayState::DarkConfirmed,
        native_instruments::InstrumentDisplayState::BlankedConfirmed,
    );
    harness.supervisor.restore_bench_displays_after_recording();
    wait_for_bench_state(
        &harness.supervisor,
        native_instruments::InstrumentDisplayState::Unknown,
        native_instruments::InstrumentDisplayState::Unknown,
    );
    let blocked = harness
        .supervisor
        .start_recording("redarken.mcap".to_owned(), 50)
        .expect_err("restored displays must block until re-verified");
    assert!(
        blocked.contains("display has not been verified dark or blanked"),
        "{blocked}"
    );
    assert!(!blocked.contains(';'), "{blocked}");
    wait_for_bench_state(
        &harness.supervisor,
        native_instruments::InstrumentDisplayState::DarkConfirmed,
        native_instruments::InstrumentDisplayState::BlankedConfirmed,
    );
    harness
        .supervisor
        .start_recording("redarken.mcap".to_owned(), 50)
        .expect("re-darkened bench displays must admit recording");
    assert!(matches!(
        harness.receiver.try_recv(),
        Ok(Control::StartRecording(_))
    ));
}

fn scripted_wavegen_link_failing_first_off_then_succeeding() -> ScriptedInstrumentLink {
    ScriptedInstrumentLink::new(vec![
        ("*IDN?", vec!["Keysight Technologies,33521A,MY50002254,1.0"]),
        (
            "FUNCtion?",
            vec!["SINusoid", "SINusoid", "SINusoid", "SINusoid"],
        ),
        ("FREQuency?", vec!["0.5", "0.5", "0.5", "0.5"]),
        ("VOLTage?", vec!["0.36", "0.36", "0.36", "0.36"]),
        ("VOLTage:OFFSet?", vec!["0.18", "0.18", "0.18", "0.18"]),
        ("PHASe?", vec!["0", "0", "0", "0"]),
        ("OUTPut?", vec!["0", "1", "1", "1"]),
        ("OUTPut:SYNC?", vec!["1", "1", "1", "1"]),
        ("DISPlay?", vec!["1", "0", "0", "0"]),
        (
            "SYSTem:ERRor?",
            vec!["+0,No error", "+0,No error", "+0,No error", "+0,No error"],
        ),
    ])
}

fn scripted_scope_link_failing_first_off_then_succeeding() -> ScriptedInstrumentLink {
    ScriptedInstrumentLink::new(vec![
        (
            "*IDN?",
            vec!["Keysight Technologies,DSO-X 2024A,MY51290250,1.0"],
        ),
        (":CHANnel4:DISPlay?", vec!["1", "0", "0", "0"]),
        (":CHANnel4:SCALe?", vec!["0.2", "0.5", "0.5", "0.5"]),
        (":CHANnel4:COUPling?", vec!["DC", "DC", "DC", "DC"]),
        (":TIMebase:SCALe?", vec!["0.5", "0.5", "0.5", "0.5"]),
        (":DISPlay:INTensity:WAVeform?", vec!["75", "0", "0", "0"]),
        (":DISPlay:LABel?", vec!["1", "0", "0", "0"]),
    ])
}

fn wait_for_bench_failure_message(supervisor: &Supervisor) -> String {
    let subscription = supervisor.subscribe();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        {
            let lifecycle = supervisor
                .bench
                .lifecycle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let BenchLifecycle::Failed { message, .. } = &*lifecycle {
                return message.clone();
            }
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            subscription.wait_timeout(remaining),
            "timed out waiting for bench lifecycle failure"
        );
    }
}

fn wait_for_bench_active(supervisor: &Supervisor) {
    let subscription = supervisor.subscribe();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if matches!(
            &*supervisor
                .bench
                .lifecycle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
            BenchLifecycle::Active { .. }
        ) {
            return;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            subscription.wait_timeout(remaining),
            "timed out waiting for bench lifecycle activation"
        );
    }
}

fn wait_for_bench_failed(supervisor: &Supervisor) {
    loop {
        let bench = {
            let lifecycle = supervisor
                .bench
                .lifecycle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match &*lifecycle {
                BenchLifecycle::Active { handle, .. } => handle.state(),
                _ => native_instruments::BenchInstrumentsUpdate::default(),
            }
        };
        if matches!(
            bench.wavegen_display,
            native_instruments::InstrumentDisplayState::Failed { .. }
        ) && matches!(
            bench.scope_display,
            native_instruments::InstrumentDisplayState::Failed { .. }
        ) {
            return;
        }
        let mut guard = supervisor
            .bench
            .updates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .as_mut()
            .expect("test bench updates receiver installed")
            .recv_timeout(Duration::from_secs(5))
            .expect("bench update event must arrive");
        drop(guard);
        supervisor.bench_record_event(BenchEvent::UpdateObserved);
    }
}

fn install_test_bench_standby_proxied(
    supervisor: &Supervisor,
    instruments: native_instruments::BenchInstruments,
    worker_updates: Receiver<native_instruments::BenchInstrumentsUpdate>,
) -> (
    Receiver<native_instruments::BenchInstrumentsUpdate>,
    SyncSender<native_instruments::BenchInstrumentsUpdate>,
) {
    let (proxy_sender, proxy_receiver) = mpsc::sync_channel(32);
    install_test_bench_standby(supervisor, instruments, proxy_receiver);
    (worker_updates, proxy_sender)
}

fn wait_for_pumped_bench_setup_generation(
    supervisor: &Supervisor,
    worker_updates: &Receiver<native_instruments::BenchInstrumentsUpdate>,
    proxy_sender: &SyncSender<native_instruments::BenchInstrumentsUpdate>,
    minimum_generation: u64,
) -> native_instruments::BenchInstrumentsUpdate {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let update = worker_updates
            .recv_timeout(remaining)
            .expect("bench worker update must arrive");
        proxy_sender
            .send(update)
            .expect("bench proxy update channel must remain open");
        let state = supervisor.pump_bench_state();
        if state.setup_generation >= minimum_generation {
            return state;
        }
        assert!(
            Instant::now() < deadline,
            "bench setup generation {minimum_generation} was not observed"
        );
    }
}

fn wait_for_bench_setup_generation(
    supervisor: &Supervisor,
    minimum: u64,
) -> native_instruments::BenchInstrumentsUpdate {
    loop {
        let state = supervisor.bench_state();
        if state.setup_generation >= minimum
            && !matches!(
                state.wavegen_setup,
                native_instruments::InstrumentSetupState::Failed { .. }
            )
            && !matches!(
                state.scope_setup,
                native_instruments::InstrumentSetupState::Failed { .. }
            )
        {
            return state;
        }
        assert!(
            !matches!(
                state.wavegen_setup,
                native_instruments::InstrumentSetupState::Failed { .. }
            ) && !matches!(
                state.scope_setup,
                native_instruments::InstrumentSetupState::Failed { .. }
            ),
            "bench setup failed while waiting for generation {minimum}: {state:?}"
        );
        let mut guard = supervisor
            .bench
            .updates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .as_mut()
            .expect("test bench updates receiver installed")
            .recv_timeout(Duration::from_secs(5))
            .expect("bench update event must arrive");
        drop(guard);
        supervisor.bench_record_event(BenchEvent::UpdateObserved);
    }
}

fn wait_for_bench_darkened(supervisor: &Supervisor) {
    loop {
        let bench = {
            let lifecycle = supervisor
                .bench
                .lifecycle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match &*lifecycle {
                BenchLifecycle::Active { handle, .. } => handle.state(),
                _ => native_instruments::BenchInstrumentsUpdate::default(),
            }
        };
        if bench.wavegen_display == native_instruments::InstrumentDisplayState::DarkConfirmed
            && bench.scope_display == native_instruments::InstrumentDisplayState::BlankedConfirmed
        {
            return;
        }
        let mut guard = supervisor
            .bench
            .updates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .as_mut()
            .expect("test bench updates receiver installed")
            .recv_timeout(Duration::from_secs(5))
            .expect("bench update event must arrive");
        drop(guard);
        supervisor.bench_record_event(BenchEvent::UpdateObserved);
    }
}

#[test]
fn bench_start_panic_captures_payload_in_failed_lifecycle() {
    let supervisor = Supervisor::new();
    supervisor.inject_bench_start_panic_for_test("synthetic discovery panic");
    supervisor.set_bench_displays_required(true);
    let message = wait_for_bench_failure_message(&supervisor);
    assert!(message.contains("panicked"), "{message}");
    assert!(message.contains("synthetic discovery panic"), "{message}");
    let state = supervisor.bench_state();
    match state.wavegen_display {
        native_instruments::InstrumentDisplayState::Failed { message } => {
            assert!(message.contains("synthetic discovery panic"), "{message}");
        }
        other => panic!("expected failed wavegen display, got {other:?}"),
    }
    match state.scope_display {
        native_instruments::InstrumentDisplayState::Failed { message } => {
            assert!(message.contains("synthetic discovery panic"), "{message}");
        }
        other => panic!("expected failed scope display, got {other:?}"),
    }
}

#[test]
fn bench_start_worker_spawn_failure_enters_failed_lifecycle_once() {
    let supervisor = Supervisor::new();
    supervisor.fail_bench_worker_spawn_for_test();
    supervisor.set_bench_displays_required(true);
    let message = wait_for_bench_failure_message(&supervisor);
    assert!(
        message.contains("bench instrument worker could not start"),
        "{message}"
    );
    assert!(
        message.contains("synthetic bench start worker spawn failure"),
        "{message}"
    );
    assert!(!supervisor.bench_forwarder_installed_for_test());
    let lifecycle = supervisor
        .bench
        .lifecycle
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match &*lifecycle {
        BenchLifecycle::Failed {
            desired,
            arm_submission,
            ..
        } => {
            assert_eq!(*desired, BenchDesired::On);
            assert_eq!(*arm_submission, BenchArmSubmission::Idle);
        }
        other => panic!(
            "expected failed bench lifecycle, got {}",
            other.state_name()
        ),
    }
}

#[test]
fn bench_updater_spawn_failure_fails_lifecycle_and_stops_worker() {
    let supervisor = Supervisor::new();
    supervisor.use_links_bench_start_for_test();
    supervisor.fail_bench_updater_spawn_for_test();
    supervisor.set_bench_displays_required(true);
    let message = wait_for_bench_failure_message(&supervisor);
    assert!(
        message.contains("bench status updater could not start"),
        "{message}"
    );
    assert!(
        message.contains("synthetic bench update forwarder spawn failure"),
        "{message}"
    );
    assert!(!supervisor.bench_forwarder_installed_for_test());
    let lifecycle = supervisor
        .bench
        .lifecycle
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    assert!(
        matches!(&*lifecycle, BenchLifecycle::Failed { .. }),
        "expected failed bench lifecycle, got {}",
        lifecycle.state_name()
    );
}

#[test]
fn bench_start_with_links_installs_forwarder_and_joins_it_on_drop() {
    let supervisor = Supervisor::new();
    supervisor.use_links_bench_start_for_test();
    supervisor.set_bench_displays_required(true);
    wait_for_bench_active(&supervisor);
    assert!(supervisor.bench_forwarder_installed_for_test());
    drop(supervisor);
}

#[test]
fn bench_state_surfaces_start_failure_instead_of_unknown() {
    let supervisor = Supervisor::new();
    *supervisor
        .bench.lifecycle
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = BenchLifecycle::Failed {
        message: "The bench instrument worker could not start. Restart Prophesee Capture, then choose Recheck USB.".to_owned(),
        desired: BenchDesired::On,
        setup: BenchSetupDesired::default(),
        arm_submission: BenchArmSubmission::Idle,
        persisted: PersistedCapture::Empty,
    };
    let state = supervisor.bench_state();
    match state.wavegen_display {
        native_instruments::InstrumentDisplayState::Failed { message } => {
            assert!(message.contains("could not start"), "{message}");
        }
        other => panic!("expected wavegen Failed, got {other:?}"),
    }
    match state.scope_display {
        native_instruments::InstrumentDisplayState::Failed { message } => {
            assert!(message.contains("could not start"), "{message}");
        }
        other => panic!("expected scope Failed, got {other:?}"),
    }
}

#[test]
fn bench_state_represents_starting_without_fabricating_failures_and_gates_fail_closed() {
    let supervisor = Supervisor::new();
    *supervisor
        .bench
        .lifecycle
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = BenchLifecycle::Starting {
        desired: BenchDesired::On,
        setup: BenchSetupDesired::default(),
        arm_submission: BenchArmSubmission::Idle,
        persisted: PersistedCapture::Empty,
    };
    let state = supervisor.bench_state();
    assert_eq!(
        state.wavegen_display,
        native_instruments::InstrumentDisplayState::Unknown
    );
    assert_eq!(
        state.scope_display,
        native_instruments::InstrumentDisplayState::Unknown
    );
    assert_eq!(
        state.wavegen_setup,
        native_instruments::InstrumentSetupState::Idle
    );
    assert_eq!(
        state.scope_setup,
        native_instruments::InstrumentSetupState::Idle
    );
    let display_error =
        native_instruments::recording_display_gate(true, &state).expect_err("starting");
    assert!(
        display_error.contains("waveform generator display has not been verified"),
        "{display_error}"
    );
    assert!(
        display_error.contains("oscilloscope display has not been verified"),
        "{display_error}"
    );
    let preset = native_instruments::BenchPreset::default();
    let setup_error = native_instruments::recording_setup_gate(
        native_instruments::BenchInstrumentTargets::Both,
        1,
        &preset,
        &state,
    )
    .expect_err("starting");
    assert!(
        setup_error.contains("presets have not been applied")
            || setup_error.contains("preset has not been applied"),
        "{setup_error}"
    );

    let mut mixed = state.clone();
    mixed.wavegen_display = native_instruments::InstrumentDisplayState::Failed {
        message: "claim failed".to_owned(),
    };
    mixed.scope_display = native_instruments::InstrumentDisplayState::Unreachable;
    let mixed_error =
        native_instruments::recording_display_gate(true, &mixed).expect_err("mixed states");
    assert!(
        mixed_error.contains("waveform generator display could not be darkened"),
        "{mixed_error}"
    );
    assert!(
        mixed_error.contains("oscilloscope was not found on USB"),
        "{mixed_error}"
    );
    assert!(!mixed_error.contains("claim failed"), "{mixed_error}");
}

#[test]
fn bench_sync_requeues_displays_off_after_failed_attempt() {
    let harness = CalibratedRecordingHarness::new();
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(
            scripted_wavegen_link_failing_first_off_then_succeeding(),
        )),
        Some(Box::new(
            scripted_scope_link_failing_first_off_then_succeeding(),
        )),
    );
    harness
        .supervisor
        .install_test_bench_instruments(instruments, updates);
    wait_for_bench_failed(&harness.supervisor);
    harness.supervisor.set_bench_displays_required(true);
    wait_for_bench_darkened(&harness.supervisor);
    harness
        .supervisor
        .start_recording("retry-after-failure.mcap".to_owned(), 50)
        .expect("requeued displays off must verify and admit recording");
    assert!(matches!(
        harness.receiver.try_recv(),
        Ok(Control::StartRecording(_))
    ));
}

fn spare_bench_handle() -> native_instruments::BenchInstruments {
    native_instruments::BenchInstruments::start_with_links(None, None).0
}

fn sample_captured_displays() -> native_instruments::CapturedDisplaySettings {
    native_instruments::CapturedDisplaySettings {
        wavegen_display_on: Some(true),
        scope_waveform_intensity: Some(75),
        scope_labels_on: Some(true),
        scope_ch4_display_on: Some(true),
    }
}

#[test]
fn bench_lifecycle_transition_table_accepts_valid_and_rejects_invalid() {
    let captured = sample_captured_displays();
    let mut lifecycle = BenchLifecycle::stopped(PersistedCapture::Empty);
    assert_eq!(lifecycle.desired(), BenchDesired::Off);
    let invalid = lifecycle
        .transition(BenchEvent::RecordingStarted)
        .expect_err("recording started while stopped");
    assert_eq!(
        invalid.to_string(),
        "invalid bench lifecycle transition: recording-started while stopped"
    );
    assert!(lifecycle.transition(BenchEvent::StartSpawned).is_err());
    assert!(
        lifecycle
            .transition(BenchEvent::StartInstalled(spare_bench_handle()))
            .is_err()
    );
    assert!(lifecycle.transition(BenchEvent::RecordingFinished).is_err());
    assert_eq!(
        lifecycle
            .transition(BenchEvent::SetDesired(BenchDesired::Off))
            .expect("stopped stays stopped without persisted captures"),
        BenchTransitionEffects::none()
    );
    assert!(matches!(lifecycle, BenchLifecycle::Stopped { .. }));
    assert_eq!(
        lifecycle
            .transition(BenchEvent::SetDesired(BenchDesired::On))
            .expect("stopped starts when desired on"),
        BenchTransitionEffects::one(BenchEffect::SpawnStart)
    );
    assert!(matches!(
        lifecycle,
        BenchLifecycle::Starting {
            desired: BenchDesired::On,
            ..
        }
    ));
    assert_eq!(
        lifecycle
            .transition(BenchEvent::SetDesired(BenchDesired::Off))
            .expect("starting desired flips off"),
        BenchTransitionEffects::none()
    );
    assert_eq!(
        lifecycle
            .transition(BenchEvent::SetDesired(BenchDesired::On))
            .expect("starting desired flips on"),
        BenchTransitionEffects::none()
    );
    assert_eq!(
        lifecycle
            .transition(BenchEvent::StartInstalled(spare_bench_handle()))
            .expect("starting installs handle"),
        BenchTransitionEffects::one(BenchEffect::SetDisplaysOff)
    );
    match &lifecycle {
        BenchLifecycle::Active {
            desired, recording, ..
        } => {
            assert_eq!(*desired, BenchDesired::On);
            assert_eq!(*recording, BenchRecordingPhase::Standby);
        }
        other => panic!("expected Active, got {}", other.state_name()),
    }
    assert!(
        lifecycle
            .transition(BenchEvent::StartInstalled(spare_bench_handle()))
            .is_err()
    );
    assert!(lifecycle.transition(BenchEvent::RecordingFinished).is_err());
    assert_eq!(
        lifecycle
            .transition(BenchEvent::RecordingStarted)
            .expect("recording starts while active and desired on"),
        BenchTransitionEffects::none()
    );
    assert!(lifecycle.transition(BenchEvent::RecordingStarted).is_err());
    assert_eq!(
        lifecycle
            .transition(BenchEvent::RecordingFinished)
            .expect("recording finishes"),
        BenchTransitionEffects::one(BenchEffect::SetDisplaysOn)
    );
    assert_eq!(
        lifecycle
            .transition(BenchEvent::SetDesired(BenchDesired::On))
            .expect("unchanged desired on reconciles displays off"),
        BenchTransitionEffects::one(BenchEffect::ReconcileDisplaysOff)
    );
    assert_eq!(
        lifecycle
            .transition(BenchEvent::SetDesired(BenchDesired::Off))
            .expect("desired off turns displays on"),
        BenchTransitionEffects::one(BenchEffect::SetDisplaysOn)
    );
    assert_eq!(
        lifecycle
            .transition(BenchEvent::SetDesired(BenchDesired::Off))
            .expect("unchanged desired off reconciles displays on"),
        BenchTransitionEffects::one(BenchEffect::ReconcileDisplaysOn)
    );
    assert_eq!(
        lifecycle
            .transition(BenchEvent::SetDesired(BenchDesired::On))
            .expect("desired on turns displays off"),
        BenchTransitionEffects::one(BenchEffect::SetDisplaysOff)
    );
    assert!(matches!(
        lifecycle,
        BenchLifecycle::Active {
            desired: BenchDesired::On,
            ..
        }
    ));
    assert_eq!(
        lifecycle
            .transition(BenchEvent::CapturesChanged(captured))
            .expect("first captures sync persists"),
        BenchTransitionEffects::one(BenchEffect::PersistCaptures(captured))
    );
    assert_eq!(lifecycle.persisted(), PersistedCapture::Empty);
    assert_eq!(
        lifecycle
            .transition(BenchEvent::PersistedWriteCompleted(captured))
            .expect("persisted write completes"),
        BenchTransitionEffects::none()
    );
    assert_eq!(lifecycle.persisted(), PersistedCapture::Present(captured));
    assert_eq!(
        lifecycle
            .transition(BenchEvent::CapturesChanged(captured))
            .expect("unchanged captures do not persist again"),
        BenchTransitionEffects::none()
    );
    assert_eq!(
        lifecycle
            .transition(BenchEvent::CapturesChanged(
                native_instruments::CapturedDisplaySettings::default()
            ))
            .expect("cleared captures persist"),
        BenchTransitionEffects::one(BenchEffect::PersistCaptures(
            native_instruments::CapturedDisplaySettings::default()
        ))
    );
    let mut unsynced = BenchLifecycle::stopped(PersistedCapture::NotYetSynced);
    assert_eq!(
        unsynced
            .transition(BenchEvent::CapturesChanged(captured))
            .expect("first sync of unsynced captures persists"),
        BenchTransitionEffects::one(BenchEffect::PersistCaptures(captured))
    );
    assert_eq!(unsynced.persisted(), PersistedCapture::NotYetSynced);
}

#[test]
fn bench_lifecycle_install_seeds_persisted_captures_and_failed_retries() {
    let captured = sample_captured_displays();
    let mut lifecycle = BenchLifecycle::Starting {
        desired: BenchDesired::Off,
        setup: BenchSetupDesired::default(),
        arm_submission: BenchArmSubmission::Idle,
        persisted: PersistedCapture::Present(captured),
    };
    assert_eq!(
        lifecycle
            .transition(BenchEvent::StartInstalled(spare_bench_handle()))
            .expect("install with seeded captures"),
        BenchTransitionEffects::many(vec![
            BenchEffect::SeedCaptures(captured),
            BenchEffect::SetDisplaysOn,
        ])
    );
    let mut stopped = BenchLifecycle::stopped(PersistedCapture::Present(captured));
    assert_eq!(
        stopped
            .transition(BenchEvent::SetDesired(BenchDesired::Off))
            .expect("persisted captures start recovery"),
        BenchTransitionEffects::one(BenchEffect::SpawnStart)
    );
    assert!(matches!(
        stopped,
        BenchLifecycle::Starting {
            desired: BenchDesired::Off,
            ..
        }
    ));
    assert_eq!(
        stopped
            .transition(BenchEvent::StartFailed("boom".to_owned()))
            .expect("start failure recorded"),
        BenchTransitionEffects::none()
    );
    match &stopped {
        BenchLifecycle::Failed {
            message, desired, ..
        } => {
            assert_eq!(message, "boom");
            assert_eq!(*desired, BenchDesired::Off);
        }
        other => panic!("expected Failed, got {}", other.state_name()),
    }
    assert_eq!(
        stopped
            .transition(BenchEvent::SetDesired(BenchDesired::On))
            .expect("failed retries when desired on"),
        BenchTransitionEffects::one(BenchEffect::SpawnStart)
    );
    assert!(matches!(
        stopped,
        BenchLifecycle::Starting {
            desired: BenchDesired::On,
            ..
        }
    ));
    assert!(stopped.transition(BenchEvent::RecordingStarted).is_err());
}

#[test]
fn first_persisted_sync_writes_bench_capture_file() {
    let mut supervisor = Supervisor::new();
    let unique = std::env::temp_dir().join(format!(
        "prophesee-bench-captures-sync-test-{}.state",
        std::process::id()
    ));
    match std::fs::remove_file(&unique) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!("remove stale bench capture file: {error}"),
    }
    supervisor.bench.state_path = unique.clone();
    *supervisor
        .bench
        .lifecycle
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) =
        BenchLifecycle::stopped(PersistedCapture::Empty);
    let captured = sample_captured_displays();
    supervisor.sync_persisted_bench_captures(captured);
    let contents = std::fs::read_to_string(&unique).expect("first sync must write capture file");
    assert!(contents.contains("wavegen_display_on=true"), "{contents}");
    assert!(
        contents.contains("scope_waveform_intensity=75"),
        "{contents}"
    );
    assert!(contents.contains("scope_labels_on=true"), "{contents}");
    assert!(contents.contains("scope_ch4_display_on=true"), "{contents}");
    {
        let lifecycle = supervisor
            .bench
            .lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(lifecycle.persisted(), PersistedCapture::Present(captured));
    }
    match std::fs::remove_file(&unique) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!("remove bench capture file: {error}"),
    }
}

#[test]
fn captures_matching_seeded_persisted_capture_leave_file_unchanged() {
    let mut supervisor = Supervisor::new();
    let unique = std::env::temp_dir().join(format!(
        "prophesee-bench-captures-seeded-test-{}.state",
        std::process::id()
    ));
    let captured = sample_captured_displays();
    write_bench_captures(&unique, &captured).expect("write seeded bench captures");
    let before = std::fs::read_to_string(&unique).expect("read seeded bench captures");
    supervisor.bench.state_path = unique.clone();
    *supervisor
        .bench
        .lifecycle
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = BenchLifecycle::stopped(
        PersistedCapture::from_captures(read_bench_captures(&unique)),
    );
    supervisor.sync_persisted_bench_captures(captured);
    let after = std::fs::read_to_string(&unique).expect("read bench captures after sync");
    assert_eq!(before, after);
    match std::fs::remove_file(&unique) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!("remove bench capture file: {error}"),
    }
}

#[test]
fn first_persisted_sync_from_not_yet_synced_writes_bench_capture_file() {
    let mut supervisor = Supervisor::new();
    let unique = std::env::temp_dir().join(format!(
        "prophesee-bench-captures-unsynced-test-{}.state",
        std::process::id()
    ));
    match std::fs::remove_file(&unique) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!("remove stale bench capture file: {error}"),
    }
    supervisor.bench.state_path = unique.clone();
    *supervisor
        .bench
        .lifecycle
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) =
        BenchLifecycle::stopped(PersistedCapture::NotYetSynced);
    let captured = sample_captured_displays();
    supervisor.sync_persisted_bench_captures(captured);
    let contents =
        std::fs::read_to_string(&unique).expect("first unsynced sync must write capture file");
    assert!(contents.contains("wavegen_display_on=true"), "{contents}");
    assert!(
        contents.contains("scope_waveform_intensity=75"),
        "{contents}"
    );
    {
        let lifecycle = supervisor
            .bench
            .lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(lifecycle.persisted(), PersistedCapture::Present(captured));
    }
    match std::fs::remove_file(&unique) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!("remove bench capture file: {error}"),
    }
}

#[test]
fn bench_lifecycle_lenient_completions_absorbed_in_every_state() {
    let captured = sample_captured_displays();
    let mut stopped = BenchLifecycle::stopped(PersistedCapture::Empty);
    assert_eq!(
        stopped
            .transition(BenchEvent::CommandCompleted)
            .expect("command completed absorbed while stopped"),
        BenchTransitionEffects::none()
    );
    assert!(matches!(stopped, BenchLifecycle::Stopped { .. }));
    assert_eq!(
        stopped
            .transition(BenchEvent::PersistedWriteCompleted(captured))
            .expect("persisted write completed while stopped"),
        BenchTransitionEffects::none()
    );
    assert_eq!(stopped.persisted(), PersistedCapture::Present(captured));
    assert_eq!(
        stopped
            .transition(BenchEvent::CommandFailed("boom".to_owned()))
            .expect("command failed while stopped records failure"),
        BenchTransitionEffects::none()
    );
    match &stopped {
        BenchLifecycle::Failed {
            message,
            desired,
            persisted,
            ..
        } => {
            assert_eq!(message, "boom");
            assert_eq!(*desired, BenchDesired::Off);
            assert_eq!(*persisted, PersistedCapture::Present(captured));
        }
        other => panic!("expected Failed, got {}", other.state_name()),
    }
    let mut starting = BenchLifecycle::Starting {
        desired: BenchDesired::On,
        setup: BenchSetupDesired::default(),
        arm_submission: BenchArmSubmission::Idle,
        persisted: PersistedCapture::Empty,
    };
    assert_eq!(
        starting
            .transition(BenchEvent::CommandCompleted)
            .expect("command completed absorbed while starting"),
        BenchTransitionEffects::none()
    );
    assert!(matches!(
        starting,
        BenchLifecycle::Starting {
            desired: BenchDesired::On,
            ..
        }
    ));
    assert_eq!(
        starting
            .transition(BenchEvent::PersistWriteFailed("io".to_owned()))
            .expect("persist failure while starting records failure"),
        BenchTransitionEffects::none()
    );
    match &starting {
        BenchLifecycle::Failed {
            message, desired, ..
        } => {
            assert_eq!(message, "io");
            assert_eq!(*desired, BenchDesired::On);
        }
        other => panic!("expected Failed, got {}", other.state_name()),
    }
    let mut failed = BenchLifecycle::Failed {
        message: "first".to_owned(),
        desired: BenchDesired::On,
        setup: BenchSetupDesired::default(),
        arm_submission: BenchArmSubmission::Idle,
        persisted: PersistedCapture::Empty,
    };
    assert_eq!(
        failed
            .transition(BenchEvent::CommandCompleted)
            .expect("command completed absorbed while failed"),
        BenchTransitionEffects::none()
    );
    match &failed {
        BenchLifecycle::Failed { message, .. } => assert_eq!(message, "first"),
        other => panic!("expected Failed, got {}", other.state_name()),
    }
    assert_eq!(
        failed
            .transition(BenchEvent::CommandFailed("second".to_owned()))
            .expect("command failed while failed refreshes message"),
        BenchTransitionEffects::none()
    );
    match &failed {
        BenchLifecycle::Failed { message, .. } => assert_eq!(message, "second"),
        other => panic!("expected Failed, got {}", other.state_name()),
    }
    assert_eq!(
        failed
            .transition(BenchEvent::PersistedWriteCompleted(captured))
            .expect("persisted write completed while failed"),
        BenchTransitionEffects::none()
    );
    assert_eq!(failed.persisted(), PersistedCapture::Present(captured));
}

#[test]
fn bench_lifecycle_recording_finished_undarkened_cases() {
    let mut lifecycle = BenchLifecycle::Starting {
        desired: BenchDesired::On,
        setup: BenchSetupDesired::default(),
        arm_submission: BenchArmSubmission::Idle,
        persisted: PersistedCapture::Empty,
    };
    lifecycle
        .transition(BenchEvent::StartInstalled(spare_bench_handle()))
        .expect("install handle");
    assert!(lifecycle.transition(BenchEvent::RecordingFinished).is_err());
    assert_eq!(
        lifecycle
            .transition(BenchEvent::RecordingFinishedUndarkened)
            .expect("undarkened restore while active desired on standby"),
        BenchTransitionEffects::one(BenchEffect::SetDisplaysOn)
    );
    match &lifecycle {
        BenchLifecycle::Active { recording, .. } => {
            assert_eq!(*recording, BenchRecordingPhase::Standby);
        }
        other => panic!("expected Active, got {}", other.state_name()),
    }
    lifecycle
        .transition(BenchEvent::RecordingStarted)
        .expect("recording starts");
    assert!(
        lifecycle
            .transition(BenchEvent::RecordingFinishedUndarkened)
            .is_err()
    );
    assert_eq!(
        lifecycle
            .transition(BenchEvent::RecordingFinished)
            .expect("recording finishes"),
        BenchTransitionEffects::one(BenchEffect::SetDisplaysOn)
    );
    lifecycle
        .transition(BenchEvent::SetDesired(BenchDesired::Off))
        .expect("desired off");
    assert!(
        lifecycle
            .transition(BenchEvent::RecordingFinishedUndarkened)
            .is_err()
    );
    let mut stopped = BenchLifecycle::stopped(PersistedCapture::Empty);
    assert!(
        stopped
            .transition(BenchEvent::RecordingFinishedUndarkened)
            .is_err()
    );
}

#[test]
fn restoring_bench_displays_without_recording_turns_displays_back_on() {
    let harness = CalibratedRecordingHarness::new();
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(scripted_wavegen_link())),
        Some(Box::new(scripted_scope_link())),
    );
    harness
        .supervisor
        .install_test_bench_instruments(instruments, updates);
    wait_for_bench_state(
        &harness.supervisor,
        native_instruments::InstrumentDisplayState::DarkConfirmed,
        native_instruments::InstrumentDisplayState::BlankedConfirmed,
    );
    harness.supervisor.restore_bench_displays_after_recording();
    wait_for_bench_state(
        &harness.supervisor,
        native_instruments::InstrumentDisplayState::Unknown,
        native_instruments::InstrumentDisplayState::Unknown,
    );
}

struct StatefulWavegenLink {
    writes: Arc<Mutex<Vec<String>>>,
    function: String,
    frequency: String,
    voltage: String,
    offset: String,
    phase: String,
    output_on: bool,
    sync_on: bool,
    display_on: bool,
    fail_display_off: bool,
}

impl StatefulWavegenLink {
    fn new(writes: Arc<Mutex<Vec<String>>>) -> Self {
        Self {
            writes,
            function: "SINusoid".to_owned(),
            frequency: "0.5".to_owned(),
            voltage: "0.36".to_owned(),
            offset: "0.18".to_owned(),
            phase: "0".to_owned(),
            output_on: false,
            sync_on: false,
            display_on: true,
            fail_display_off: false,
        }
    }
}

impl native_instruments::InstrumentLink for StatefulWavegenLink {
    fn query(&mut self, command: &str) -> Result<String, native_instruments::InstrumentError> {
        match command {
            "*IDN?" => Ok("Keysight Technologies,33521A,MY50002254,1.0".to_owned()),
            "FUNCtion?" => Ok(self.function.clone()),
            "FREQuency?" => Ok(self.frequency.clone()),
            "VOLTage?" => Ok(self.voltage.clone()),
            "VOLTage:OFFSet?" => Ok(self.offset.clone()),
            "PHASe?" => Ok(self.phase.clone()),
            "OUTPut?" => Ok(if self.output_on { "1" } else { "0" }.to_owned()),
            "OUTPut:SYNC?" => Ok(if self.sync_on { "1" } else { "0" }.to_owned()),
            "DISPlay?" => Ok(if self.display_on { "1" } else { "0" }.to_owned()),
            "SYSTem:ERRor?" => Ok("+0,No error".to_owned()),
            other => Err(native_instruments::InstrumentError::BulkIn {
                context: "unexpected wavegen query".to_owned(),
                source: other.to_owned(),
            }),
        }
    }

    fn write(&mut self, command: &str) -> Result<(), native_instruments::InstrumentError> {
        self.writes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(command.to_owned());
        if command == "*CLS" {
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("DISPlay ") {
            if value == "OFF" && self.fail_display_off {
                return Err(native_instruments::InstrumentError::BulkOut {
                    context: "injected wavegen display failure".to_owned(),
                    source: "display command rejected".to_owned(),
                });
            }
            self.display_on = value.eq_ignore_ascii_case("ON") || value == "1";
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("FUNCtion ") {
            self.function = value.to_owned();
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("FREQuency ") {
            self.frequency = value.to_owned();
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("VOLTage:OFFSet ") {
            self.offset = value.to_owned();
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("VOLTage ") {
            self.voltage = value.to_owned();
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("PHASe ") {
            self.phase = value.to_owned();
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("OUTPut:SYNC ") {
            self.sync_on = value.eq_ignore_ascii_case("ON") || value == "1";
            return Ok(());
        }
        if let Some(value) = command.strip_prefix("OUTPut ") {
            self.output_on = value.eq_ignore_ascii_case("ON") || value == "1";
            return Ok(());
        }
        Ok(())
    }
}

struct StatefulScopeLink {
    writes: Arc<Mutex<Vec<String>>>,
    ch4_display_on: bool,
    ch4_scale: String,
    ch4_coupling: String,
    timebase_scale: String,
    waveform_intensity: u64,
    labels_on: bool,
    fail_display_off: bool,
    fail_scale_readback: bool,
}

impl StatefulScopeLink {
    fn new(writes: Arc<Mutex<Vec<String>>>) -> Self {
        Self {
            writes,
            ch4_display_on: true,
            ch4_scale: "0.2".to_owned(),
            ch4_coupling: "DC".to_owned(),
            timebase_scale: "0.5".to_owned(),
            waveform_intensity: 75,
            labels_on: true,
            fail_display_off: false,
            fail_scale_readback: false,
        }
    }
}

impl native_instruments::InstrumentLink for StatefulScopeLink {
    fn query(&mut self, command: &str) -> Result<String, native_instruments::InstrumentError> {
        match command {
            "*IDN?" => Ok("Keysight Technologies,DSO-X 2024A,MY51290250,1.0".to_owned()),
            ":CHANnel4:DISPlay?" => Ok(if self.ch4_display_on { "1" } else { "0" }.to_owned()),
            ":CHANnel4:SCALe?" => {
                if self.fail_scale_readback {
                    Ok("9.9".to_owned())
                } else {
                    Ok(self.ch4_scale.clone())
                }
            }
            ":CHANnel4:COUPling?" => Ok(self.ch4_coupling.clone()),
            ":TIMebase:SCALe?" => Ok(self.timebase_scale.clone()),
            ":DISPlay:INTensity:WAVeform?" => Ok(self.waveform_intensity.to_string()),
            ":DISPlay:LABel?" => Ok(if self.labels_on { "1" } else { "0" }.to_owned()),
            other => Err(native_instruments::InstrumentError::BulkIn {
                context: "unexpected scope query".to_owned(),
                source: other.to_owned(),
            }),
        }
    }

    fn write(&mut self, command: &str) -> Result<(), native_instruments::InstrumentError> {
        self.writes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(command.to_owned());
        if let Some(value) = command.strip_prefix(":DISPlay:INTensity:WAVeform ") {
            if value == "0" && self.fail_display_off {
                return Err(native_instruments::InstrumentError::BulkOut {
                    context: "injected scope display failure".to_owned(),
                    source: "intensity command rejected".to_owned(),
                });
            }
            self.waveform_intensity = value.parse().unwrap_or(self.waveform_intensity);
            return Ok(());
        }
        if let Some(value) = command.strip_prefix(":DISPlay:LABel ") {
            self.labels_on = value.eq_ignore_ascii_case("ON") || value == "1";
            return Ok(());
        }
        if let Some(value) = command.strip_prefix(":CHANnel4:DISPlay ") {
            self.ch4_display_on = value.eq_ignore_ascii_case("ON") || value == "1";
            return Ok(());
        }
        if let Some(value) = command.strip_prefix(":CHANnel4:SCALe ") {
            self.ch4_scale = value.to_owned();
            return Ok(());
        }
        if let Some(value) = command.strip_prefix(":TIMebase:SCALe ") {
            self.timebase_scale = value.to_owned();
            return Ok(());
        }
        Ok(())
    }
}

fn install_test_bench_standby(
    supervisor: &Supervisor,
    instruments: native_instruments::BenchInstruments,
    receiver: Receiver<native_instruments::BenchInstrumentsUpdate>,
) {
    *supervisor
        .bench
        .lifecycle
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = BenchLifecycle::Active {
        handle: instruments,
        desired: BenchDesired::Off,
        setup: BenchSetupDesired::default(),
        arm_submission: BenchArmSubmission::Idle,
        stage_submission: BenchStageSubmission::Idle,
        display_reconcile: DisplayReconcileState::Idle,
        recording: BenchRecordingPhase::Standby,
        persisted: PersistedCapture::Empty,
        last_failure: None,
        watermark: BenchUpdateWatermark::new(),
    };
    *supervisor
        .bench
        .updates
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(receiver);
}

fn wait_for_preparation_settled(supervisor: &Supervisor) -> RecordingPreparationSnapshot {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let state = supervisor.advance_recording_preparation();
        if !state.is_active() {
            return state;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for preparation to settle; stuck in {state:?}"
        );
        let mut receiver = supervisor
            .bench
            .updates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(rx) = receiver.as_mut() {
            let received = rx.recv_timeout(Duration::from_millis(50)).is_ok();
            drop(receiver);
            if received {
                supervisor.bench_record_event(BenchEvent::UpdateObserved);
            }
        } else {
            panic!("bench updates receiver must be installed while preparation is active");
        }
    }
}

fn preparation_context(
    harness: &CalibratedRecordingHarness,
    destination: &str,
) -> RecordingPreparationContext {
    RecordingPreparationContext {
        destination: destination.to_owned(),
        accumulation_ms: 50,
        recording_context: harness.context.clone(),
    }
}

#[test]
fn bench_lifecycle_setup_transitions_accept_valid_and_reject_invalid() {
    let preset = native_instruments::BenchPreset::default();
    let mut invalid_preset = preset;
    invalid_preset.wavegen.amplitude_vpp = 0.0;
    let mut lifecycle = BenchLifecycle::stopped(PersistedCapture::Empty);
    assert!(
        lifecycle
            .transition(BenchEvent::SetSetup(BenchSetupDesired::Stage {
                targets: native_instruments::BenchInstrumentTargets::None,
                preset,
            }))
            .is_err()
    );
    assert!(
        lifecycle
            .transition(BenchEvent::SetSetup(BenchSetupDesired::Stage {
                targets: native_instruments::BenchInstrumentTargets::Both,
                preset: invalid_preset,
            }))
            .is_err()
    );
    assert!(
        lifecycle
            .transition(BenchEvent::SetSetup(BenchSetupDesired::Arm {
                request_id: 0,
                targets: native_instruments::BenchInstrumentTargets::Both,
                preset,
            }))
            .is_err()
    );
    assert!(
        lifecycle
            .transition(BenchEvent::ArmSubmitted {
                request_id: 1,
                generation: 1,
            })
            .is_err()
    );
    assert_eq!(
        lifecycle
            .transition(BenchEvent::SetSetup(BenchSetupDesired::Stage {
                targets: native_instruments::BenchInstrumentTargets::ScopeOnly,
                preset: invalid_preset,
            }))
            .expect("scope-only setup ignores disabled invalid wavegen fields"),
        BenchTransitionEffects::one(BenchEffect::SpawnStart)
    );
    assert_eq!(
        lifecycle
            .transition(BenchEvent::SetDesired(BenchDesired::On))
            .expect("enable displays while starting"),
        BenchTransitionEffects::none()
    );
    assert_eq!(
        lifecycle
            .transition(BenchEvent::SetSetup(BenchSetupDesired::Arm {
                request_id: 3,
                targets: native_instruments::BenchInstrumentTargets::Both,
                preset,
            }))
            .expect("update starting setup to arm"),
        BenchTransitionEffects::none()
    );
    let installed = lifecycle
        .transition(BenchEvent::StartInstalled(spare_bench_handle()))
        .expect("install with arm and displays on");
    assert_eq!(
        installed,
        BenchTransitionEffects::many(vec![
            BenchEffect::SetDisplaysOff,
            BenchEffect::ArmForRecording {
                request_id: 3,
                targets: native_instruments::BenchInstrumentTargets::Both,
                preset,
            },
        ])
    );
    assert!(
        lifecycle
            .transition(BenchEvent::ArmSubmitted {
                request_id: 99,
                generation: 1,
            })
            .is_err()
    );
    assert!(
        lifecycle
            .transition(BenchEvent::ArmSubmitted {
                request_id: 3,
                generation: 0,
            })
            .is_err()
    );
    assert_eq!(
        lifecycle
            .transition(BenchEvent::ArmSubmitted {
                request_id: 3,
                generation: 7,
            })
            .expect("matching arm submission accepted"),
        BenchTransitionEffects::none()
    );
    assert!(
        lifecycle
            .transition(BenchEvent::ArmSubmitted {
                request_id: 3,
                generation: 7,
            })
            .is_err()
    );
    lifecycle
        .transition(BenchEvent::RecordingStarted)
        .expect("recording starts");
    assert!(
        lifecycle
            .transition(BenchEvent::SetSetup(BenchSetupDesired::Stage {
                targets: native_instruments::BenchInstrumentTargets::Both,
                preset,
            }))
            .is_err()
    );
    assert!(
        lifecycle
            .transition(BenchEvent::SetSetup(BenchSetupDesired::Arm {
                request_id: 4,
                targets: native_instruments::BenchInstrumentTargets::Both,
                preset,
            }))
            .is_err()
    );
    assert_eq!(
        lifecycle
            .transition(BenchEvent::RecordingFinished)
            .expect("recording finishes without staging or disarming"),
        BenchTransitionEffects::one(BenchEffect::SetDisplaysOn)
    );
    assert_eq!(
        lifecycle.setup(),
        BenchSetupDesired::Arm {
            request_id: 3,
            targets: native_instruments::BenchInstrumentTargets::Both,
            preset,
        }
    );
    assert_eq!(
        lifecycle
            .transition(BenchEvent::SetSetup(BenchSetupDesired::Off { preset }))
            .expect("turning setup off never emits hardware writes"),
        BenchTransitionEffects::none()
    );
}

#[test]
fn recording_preparation_transition_table_enforces_safety_order() {
    let context = RecordingPreparationContext {
        destination: "trial.mcap".to_owned(),
        accumulation_ms: 50,
        recording_context: calibrated_recording_context(),
    };
    let full_plan = RecordingPreparationPlan {
        calibrate_hot_pixels: true,
        darken_displays: true,
        instrument_targets: native_instruments::BenchInstrumentTargets::Both,
        preset: native_instruments::BenchPreset::default(),
    };
    let now = Instant::now();
    let deadline = now + Duration::from_secs(15);
    let mut prep = RecordingPreparation::Idle;
    assert!(
        prep.transition(RecordingPreparationEvent::Complete)
            .is_err()
    );
    assert!(
        prep.transition(RecordingPreparationEvent::Cancel {
            message: "nope".into(),
        })
        .is_err()
    );
    assert!(
        prep.transition(RecordingPreparationEvent::Fail {
            message: "nope".into(),
        })
        .is_err()
    );
    assert!(
        prep.transition(RecordingPreparationEvent::StartArming {
            context: context.clone(),
            plan: full_plan,
            generation: BenchArmToken::AwaitingSubmission { request_id: 1 },
            deadline,
        })
        .is_err()
    );
    prep.transition(RecordingPreparationEvent::StartCalibrating {
        context: context.clone(),
        plan: full_plan,
        calibration_started_at: now,
        deadline,
    })
    .expect("idle -> calibrating");
    assert!(
        prep.transition(RecordingPreparationEvent::AdvanceToArming {
            generation: BenchArmToken::AwaitingSubmission { request_id: 1 },
            deadline,
        })
        .is_err()
    );
    assert!(
        prep.transition(RecordingPreparationEvent::Complete)
            .is_err()
    );
    assert!(prep.transition(RecordingPreparationEvent::Reset).is_err());
    prep.transition(RecordingPreparationEvent::AdvanceToDarkening { deadline })
        .expect("calibrating -> darkening");
    assert!(
        prep.transition(RecordingPreparationEvent::Complete)
            .is_err()
    );
    prep.transition(RecordingPreparationEvent::AdvanceToArming {
        generation: BenchArmToken::AwaitingSubmission { request_id: 1 },
        deadline,
    })
    .expect("darkening -> arming");
    assert!(
        prep.transition(RecordingPreparationEvent::Complete)
            .is_err()
    );
    assert!(
        prep.transition(RecordingPreparationEvent::RecordArmGeneration {
            request_id: 2,
            generation: 1,
        })
        .is_err()
    );
    prep.transition(RecordingPreparationEvent::RecordArmGeneration {
        request_id: 1,
        generation: 5,
    })
    .expect("record arm generation");
    prep.transition(RecordingPreparationEvent::Complete)
        .expect("arming -> idle");
    assert_eq!(prep.stage(), RecordingPreparationStage::Idle);
}

#[test]
fn prepared_recording_camera_not_ready_aborts_with_zero_instrument_writes() {
    let harness = CalibratedRecordingHarness::new();
    {
        let mut snapshot = harness
            .supervisor
            .inner
            .lock()
            .expect("camera configuration supervisor test operation");
        snapshot.camera_ready = false;
    }
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(StatefulWavegenLink::new(Arc::clone(
            &wavegen_writes,
        )))),
        Some(Box::new(StatefulScopeLink::new(Arc::clone(&scope_writes)))),
    );
    install_test_bench_standby(&harness.supervisor, instruments, updates);
    let plan = RecordingPreparationPlan {
        calibrate_hot_pixels: false,
        darken_displays: true,
        instrument_targets: native_instruments::BenchInstrumentTargets::Both,
        preset: native_instruments::BenchPreset::default(),
    };
    let error = harness
        .supervisor
        .start_prepared_recording(preparation_context(&harness, "no-cam.mcap"), plan)
        .expect_err("unready camera must fail immediately");
    assert!(error.contains("active camera"), "{error}");
    assert!(
        wavegen_writes
            .lock()
            .expect("camera configuration supervisor test operation")
            .is_empty()
    );
    assert!(
        scope_writes
            .lock()
            .expect("camera configuration supervisor test operation")
            .is_empty()
    );
    assert!(harness.receiver.try_recv().is_err());
    assert_eq!(
        harness.supervisor.recording_preparation(),
        RecordingPreparationSnapshot::Idle
    );
}

#[test]
fn prepared_recording_calibration_failure_aborts_before_darkening_or_wavegen_arming() {
    let harness = CalibratedRecordingHarness::new();
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(StatefulWavegenLink::new(Arc::clone(
            &wavegen_writes,
        )))),
        Some(Box::new(StatefulScopeLink::new(Arc::clone(&scope_writes)))),
    );
    install_test_bench_standby(&harness.supervisor, instruments, updates);
    let plan = RecordingPreparationPlan {
        calibrate_hot_pixels: true,
        darken_displays: true,
        instrument_targets: native_instruments::BenchInstrumentTargets::Both,
        preset: native_instruments::BenchPreset::default(),
    };
    harness
        .supervisor
        .start_prepared_recording(preparation_context(&harness, "cal-fail.mcap"), plan)
        .expect("calibration stage starts");
    assert_eq!(
        harness.supervisor.recording_preparation().stage(),
        RecordingPreparationStage::CalibratingHotPixels
    );
    assert!(matches!(
        harness.receiver.try_recv(),
        Ok(Control::HotPixelBaseline(_, _))
    ));
    harness.accept_report(1, &[]);
    let settled = harness.supervisor.advance_recording_preparation();
    assert!(matches!(
        settled,
        RecordingPreparationSnapshot::Failed {
            stage: RecordingPreparationStage::CalibratingHotPixels,
            ..
        }
    ));
    assert!(
        wavegen_writes
            .lock()
            .expect("camera configuration supervisor test operation")
            .is_empty()
    );
    assert!(
        scope_writes
            .lock()
            .expect("camera configuration supervisor test operation")
            .is_empty()
    );
    assert!(harness.receiver.try_recv().is_err());
}

#[test]
fn prepared_recording_display_failure_aborts_before_wavegen_arming() {
    let harness = CalibratedRecordingHarness::new();
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let mut scope_link = StatefulScopeLink::new(Arc::clone(&scope_writes));
    scope_link.fail_display_off = true;
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(StatefulWavegenLink::new(Arc::clone(
            &wavegen_writes,
        )))),
        Some(Box::new(scope_link)),
    );
    install_test_bench_standby(&harness.supervisor, instruments, updates);
    let plan = RecordingPreparationPlan {
        calibrate_hot_pixels: false,
        darken_displays: true,
        instrument_targets: native_instruments::BenchInstrumentTargets::Both,
        preset: native_instruments::BenchPreset::default(),
    };
    if let Err(error) = harness
        .supervisor
        .start_prepared_recording(preparation_context(&harness, "disp-fail.mcap"), plan)
    {
        eprintln!("prepared recording display failure start result: {error}");
    }
    let settled = wait_for_preparation_settled(&harness.supervisor);
    assert!(matches!(
        settled,
        RecordingPreparationSnapshot::Failed {
            stage: RecordingPreparationStage::DarkeningDisplays,
            ..
        }
    ));
    let writes = wavegen_writes
        .lock()
        .expect("camera configuration supervisor test operation")
        .clone();
    assert!(
        !writes.iter().any(|cmd| cmd.starts_with("OUTPut")
            || cmd.starts_with("FUNCtion")
            || cmd.starts_with("VOLTage")
            || cmd.starts_with("FREQuency")),
        "wavegen must never be configured or energized when display darkening fails: {writes:?}"
    );
    assert!(harness.receiver.try_recv().is_err());
}

#[test]
fn prepared_recording_scope_missing_with_both_aborts_without_activating_wavegen() {
    let harness = CalibratedRecordingHarness::new();
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(StatefulWavegenLink::new(Arc::clone(
            &wavegen_writes,
        )))),
        None,
    );
    install_test_bench_standby(&harness.supervisor, instruments, updates);
    let plan = RecordingPreparationPlan {
        calibrate_hot_pixels: false,
        darken_displays: false,
        instrument_targets: native_instruments::BenchInstrumentTargets::Both,
        preset: native_instruments::BenchPreset::default(),
    };
    if let Err(error) = harness
        .supervisor
        .start_prepared_recording(preparation_context(&harness, "scope-miss.mcap"), plan)
    {
        eprintln!("prepared recording scope-missing start result: {error}");
    }
    let settled = wait_for_preparation_settled(&harness.supervisor);
    assert!(matches!(
        settled,
        RecordingPreparationSnapshot::Failed {
            stage: RecordingPreparationStage::ArmingBench,
            ..
        }
    ));
    assert!(
        wavegen_writes
            .lock()
            .expect("camera configuration supervisor test operation")
            .is_empty(),
        "missing scope under Both must cause zero wavegen writes: {:?}",
        wavegen_writes
            .lock()
            .expect("camera configuration supervisor test operation")
    );
    assert!(harness.receiver.try_recv().is_err());
}

#[test]
fn prepared_recording_scope_readback_failure_with_both_aborts_without_activating_wavegen() {
    let harness = CalibratedRecordingHarness::new();
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let mut scope_link = StatefulScopeLink::new(Arc::clone(&scope_writes));
    scope_link.fail_scale_readback = true;
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(StatefulWavegenLink::new(Arc::clone(
            &wavegen_writes,
        )))),
        Some(Box::new(scope_link)),
    );
    install_test_bench_standby(&harness.supervisor, instruments, updates);
    let plan = RecordingPreparationPlan {
        calibrate_hot_pixels: false,
        darken_displays: false,
        instrument_targets: native_instruments::BenchInstrumentTargets::Both,
        preset: native_instruments::BenchPreset::default(),
    };
    if let Err(error) = harness
        .supervisor
        .start_prepared_recording(preparation_context(&harness, "scope-bad.mcap"), plan)
    {
        eprintln!("prepared recording scope-readback start result: {error}");
    }
    let settled = wait_for_preparation_settled(&harness.supervisor);
    assert!(matches!(
        settled,
        RecordingPreparationSnapshot::Failed {
            stage: RecordingPreparationStage::ArmingBench,
            ..
        }
    ));
    assert!(
        wavegen_writes
            .lock()
            .expect("camera configuration supervisor test operation")
            .is_empty(),
        "failed scope verification under Both must cause zero wavegen writes: {:?}",
        wavegen_writes
            .lock()
            .expect("camera configuration supervisor test operation")
    );
    assert!(harness.receiver.try_recv().is_err());
}

#[test]
fn prepared_recording_independent_targets_work_without_disabled_sections() {
    let mut wavegen_only_preset = native_instruments::BenchPreset::default();
    wavegen_only_preset.scope.ch4_scale_v_per_div = -1.0;
    let harness = CalibratedRecordingHarness::new();
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(StatefulWavegenLink::new(Arc::clone(
            &wavegen_writes,
        )))),
        None,
    );
    install_test_bench_standby(&harness.supervisor, instruments, updates);
    let plan = RecordingPreparationPlan {
        calibrate_hot_pixels: false,
        darken_displays: false,
        instrument_targets: native_instruments::BenchInstrumentTargets::WavegenOnly,
        preset: wavegen_only_preset,
    };
    harness
        .supervisor
        .start_prepared_recording(preparation_context(&harness, "wg-only.mcap"), plan)
        .expect("WavegenOnly must not require scope or valid scope preset");
    let settled = wait_for_preparation_settled(&harness.supervisor);
    assert_eq!(settled, RecordingPreparationSnapshot::Idle);
    assert!(matches!(
        harness.receiver.try_recv(),
        Ok(Control::StartRecording(_))
    ));
    assert!(
        wavegen_writes
            .lock()
            .expect("camera configuration supervisor test operation")
            .iter()
            .any(|cmd| cmd == "OUTPut ON")
    );

    let mut scope_only_preset = native_instruments::BenchPreset::default();
    scope_only_preset.wavegen.amplitude_vpp = 0.0;
    let harness = CalibratedRecordingHarness::new();
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        None,
        Some(Box::new(StatefulScopeLink::new(Arc::clone(&scope_writes)))),
    );
    install_test_bench_standby(&harness.supervisor, instruments, updates);
    let plan = RecordingPreparationPlan {
        calibrate_hot_pixels: false,
        darken_displays: false,
        instrument_targets: native_instruments::BenchInstrumentTargets::ScopeOnly,
        preset: scope_only_preset,
    };
    harness
        .supervisor
        .start_prepared_recording(preparation_context(&harness, "scope-only.mcap"), plan)
        .expect("ScopeOnly must not require wavegen or valid wavegen preset");
    let settled = wait_for_preparation_settled(&harness.supervisor);
    assert_eq!(settled, RecordingPreparationSnapshot::Idle);
    assert!(matches!(
        harness.receiver.try_recv(),
        Ok(Control::StartRecording(_))
    ));
    assert!(
        scope_writes
            .lock()
            .expect("camera configuration supervisor test operation")
            .iter()
            .any(|cmd| cmd.starts_with(":CHANnel4:SCALe "))
    );

    let harness = CalibratedRecordingHarness::new();
    let plan = RecordingPreparationPlan {
        calibrate_hot_pixels: false,
        darken_displays: false,
        instrument_targets: native_instruments::BenchInstrumentTargets::None,
        preset: native_instruments::BenchPreset::default(),
    };
    harness
        .supervisor
        .start_prepared_recording(preparation_context(&harness, "none-only.mcap"), plan)
        .expect("None target starts recording immediately");
    assert_eq!(
        harness.supervisor.recording_preparation(),
        RecordingPreparationSnapshot::Idle
    );
    assert!(matches!(
        harness.receiver.try_recv(),
        Ok(Control::StartRecording(_))
    ));
}

#[test]
fn prepared_recording_darkens_arms_starts_and_stop_keeps_wavegen_output_on() {
    let harness = CalibratedRecordingHarness::new();
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(StatefulWavegenLink::new(Arc::clone(
            &wavegen_writes,
        )))),
        Some(Box::new(StatefulScopeLink::new(Arc::clone(&scope_writes)))),
    );
    install_test_bench_standby(&harness.supervisor, instruments, updates);
    let preset = native_instruments::BenchPreset::default();
    let plan = RecordingPreparationPlan {
        calibrate_hot_pixels: false,
        darken_displays: true,
        instrument_targets: native_instruments::BenchInstrumentTargets::Both,
        preset,
    };
    harness
        .supervisor
        .start_prepared_recording(preparation_context(&harness, "full-flow.mcap"), plan)
        .expect("prepared recording starts");
    let settled = wait_for_preparation_settled(&harness.supervisor);
    assert_eq!(settled, RecordingPreparationSnapshot::Idle);
    assert!(matches!(
        harness.receiver.try_recv(),
        Ok(Control::StartRecording(_))
    ));
    let writes_before_restore = wavegen_writes
        .lock()
        .expect("camera configuration supervisor test operation")
        .clone();
    let display_off_pos = writes_before_restore
        .iter()
        .position(|cmd| cmd == "DISPlay OFF")
        .expect("wavegen display must darken");
    let output_on_pos = writes_before_restore
        .iter()
        .position(|cmd| cmd == "OUTPut ON")
        .expect("wavegen must arm");
    assert!(
        display_off_pos < output_on_pos,
        "displays must darken strictly before wavegen arms: {writes_before_restore:?}"
    );
    let writes_count_at_start = writes_before_restore.len();
    harness.supervisor.restore_bench_displays_after_recording();
    wait_for_bench_state(
        &harness.supervisor,
        native_instruments::InstrumentDisplayState::Unknown,
        native_instruments::InstrumentDisplayState::Unknown,
    );
    let post_restore_writes = wavegen_writes
        .lock()
        .expect("camera configuration supervisor test operation")[writes_count_at_start..]
        .to_vec();
    assert!(
        post_restore_writes.iter().any(|cmd| cmd == "DISPlay ON"),
        "displays must restore after recording: {post_restore_writes:?}"
    );
    assert!(
        !post_restore_writes.iter().any(|cmd| cmd == "OUTPut OFF"),
        "stop recording must keep wavegen output ON: {post_restore_writes:?}"
    );
    assert!(matches!(
        harness.supervisor.bench_state().wavegen_setup,
        native_instruments::InstrumentSetupState::Armed { .. }
    ));
    {
        let mut snapshot = harness
            .supervisor
            .inner
            .lock()
            .expect("camera configuration supervisor test operation");
        snapshot.recording_context_locked = false;
    }
    let writes_before_retry = wavegen_writes
        .lock()
        .expect("camera configuration supervisor test operation")
        .len();
    harness.supervisor.retry_bench_setup();
    wait_for_bench_state(
        &harness.supervisor,
        native_instruments::InstrumentDisplayState::DarkConfirmed,
        native_instruments::InstrumentDisplayState::BlankedConfirmed,
    );
    let retry_writes = wavegen_writes
        .lock()
        .expect("camera configuration supervisor test operation")[writes_before_retry..]
        .to_vec();
    assert!(
        !retry_writes.iter().any(|cmd| cmd.starts_with("OUTPut")
            || cmd.starts_with("FUNCtion")
            || cmd.starts_with("VOLTage")
            || cmd.starts_with("FREQuency")),
        "USB recheck after stop must not disarm output: {retry_writes:?}"
    );
    let writes_before_reconcile = wavegen_writes
        .lock()
        .expect("camera configuration supervisor test operation")
        .len();
    harness
        .supervisor
        .set_bench_auto_setup(native_instruments::BenchInstrumentTargets::Both, preset);
    wait_for_bench_state(
        &harness.supervisor,
        native_instruments::InstrumentDisplayState::DarkConfirmed,
        native_instruments::InstrumentDisplayState::BlankedConfirmed,
    );
    let reconcile_writes = wavegen_writes
        .lock()
        .expect("camera configuration supervisor test operation")[writes_before_reconcile..]
        .to_vec();
    assert!(
        !reconcile_writes.iter().any(|cmd| cmd.starts_with("OUTPut")
            || cmd.starts_with("FUNCtion")
            || cmd.starts_with("VOLTage")
            || cmd.starts_with("FREQuency")),
        "re-calling set_bench_auto_setup while armed must only reconcile displays and keep output on: {reconcile_writes:?}"
    );
    assert!(matches!(
        harness.supervisor.bench_state().wavegen_setup,
        native_instruments::InstrumentSetupState::Armed { .. }
    ));
}

#[test]
fn prepared_recording_cancellation_timeout_and_concurrent_start_rejection() {
    let harness = CalibratedRecordingHarness::new();
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(StatefulWavegenLink::new(Arc::clone(
            &wavegen_writes,
        )))),
        Some(Box::new(StatefulScopeLink::new(Arc::clone(&scope_writes)))),
    );
    install_test_bench_standby(&harness.supervisor, instruments, updates);
    assert!(harness.supervisor.cancel_recording_preparation().is_err());
    let plan = RecordingPreparationPlan {
        calibrate_hot_pixels: true,
        darken_displays: true,
        instrument_targets: native_instruments::BenchInstrumentTargets::Both,
        preset: native_instruments::BenchPreset::default(),
    };
    harness
        .supervisor
        .start_prepared_recording(preparation_context(&harness, "cancel-me.mcap"), plan)
        .expect("start calibrating");
    let rejected = harness
        .supervisor
        .start_recording("manual.mcap".to_owned(), 50)
        .expect_err("manual start_recording must reject during active preparation");
    assert!(
        rejected.contains("Recording preparation is active"),
        "{rejected}"
    );
    harness
        .supervisor
        .cancel_recording_preparation()
        .expect("cancel active preparation");
    assert!(matches!(
        harness.supervisor.recording_preparation(),
        RecordingPreparationSnapshot::Cancelled {
            stage: RecordingPreparationStage::CalibratingHotPixels,
            ..
        }
    ));
    assert!(
        wavegen_writes
            .lock()
            .expect("camera configuration supervisor test operation")
            .is_empty()
    );
    assert!(
        scope_writes
            .lock()
            .expect("camera configuration supervisor test operation")
            .is_empty()
    );

    let harness = CalibratedRecordingHarness::new();
    *harness
        .supervisor
        .recording_preparation
        .lock()
        .expect("camera configuration supervisor test operation") =
        AdvanceSlot::Ready(RecordingPreparation::DarkeningDisplays {
            context: preparation_context(&harness, "timeout-dark.mcap"),
            plan: RecordingPreparationPlan {
                calibrate_hot_pixels: false,
                darken_displays: true,
                instrument_targets: native_instruments::BenchInstrumentTargets::Both,
                preset: native_instruments::BenchPreset::default(),
            },
            deadline: Instant::now() - Duration::from_secs(1),
        });
    *harness
        .supervisor
        .bench
        .lifecycle
        .lock()
        .expect("camera configuration supervisor test operation") = BenchLifecycle::Starting {
        desired: BenchDesired::On,
        setup: BenchSetupDesired::default(),
        arm_submission: BenchArmSubmission::Idle,
        persisted: PersistedCapture::Empty,
    };
    let timed_out = harness.supervisor.advance_recording_preparation();
    assert!(matches!(
        timed_out,
        RecordingPreparationSnapshot::Failed {
            stage: RecordingPreparationStage::DarkeningDisplays,
            ..
        }
    ));
    assert!(harness.receiver.try_recv().is_err());

    let harness = CalibratedRecordingHarness::new();
    *harness
        .supervisor
        .recording_preparation
        .lock()
        .expect("camera configuration supervisor test operation") =
        AdvanceSlot::Ready(RecordingPreparation::ArmingBench {
            context: preparation_context(&harness, "timeout-arm.mcap"),
            plan: RecordingPreparationPlan {
                calibrate_hot_pixels: false,
                darken_displays: false,
                instrument_targets: native_instruments::BenchInstrumentTargets::WavegenOnly,
                preset: native_instruments::BenchPreset::default(),
            },
            generation: BenchArmToken::AwaitingSubmission { request_id: 1 },
            deadline: Instant::now() - Duration::from_secs(1),
        });
    *harness
        .supervisor
        .bench
        .lifecycle
        .lock()
        .expect("camera configuration supervisor test operation") = BenchLifecycle::Starting {
        desired: BenchDesired::Off,
        setup: BenchSetupDesired::Arm {
            request_id: 1,
            targets: native_instruments::BenchInstrumentTargets::WavegenOnly,
            preset: native_instruments::BenchPreset::default(),
        },
        arm_submission: BenchArmSubmission::Pending { request_id: 1 },
        persisted: PersistedCapture::Empty,
    };
    let timed_out = harness.supervisor.advance_recording_preparation();
    assert!(matches!(
        timed_out,
        RecordingPreparationSnapshot::Failed {
            stage: RecordingPreparationStage::ArmingBench,
            ..
        }
    ));
    assert!(harness.receiver.try_recv().is_err());

    let harness = CalibratedRecordingHarness::new();
    *harness
        .supervisor
        .recording_preparation
        .lock()
        .expect("camera configuration supervisor test operation") =
        AdvanceSlot::Ready(RecordingPreparation::DarkeningDisplays {
            context: preparation_context(&harness, "stop-me.mcap"),
            plan: RecordingPreparationPlan {
                calibrate_hot_pixels: false,
                darken_displays: true,
                instrument_targets: native_instruments::BenchInstrumentTargets::None,
                preset: native_instruments::BenchPreset::default(),
            },
            deadline: Instant::now() + Duration::from_secs(15),
        });
    harness.supervisor.stop();
    assert!(matches!(
        harness.supervisor.recording_preparation(),
        RecordingPreparationSnapshot::Cancelled {
            stage: RecordingPreparationStage::DarkeningDisplays,
            ..
        }
    ));
}

#[test]
fn set_bench_auto_setup_stages_selected_targets_and_never_disarms_when_turned_off() {
    let harness = CalibratedRecordingHarness::new();
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(StatefulWavegenLink::new(Arc::clone(
            &wavegen_writes,
        )))),
        Some(Box::new(StatefulScopeLink::new(Arc::clone(&scope_writes)))),
    );
    let (worker_updates, proxy_sender) =
        install_test_bench_standby_proxied(&harness.supervisor, instruments, updates);
    let preset = native_instruments::BenchPreset::default();
    let before = harness.supervisor.bench_state().updated_unix_ms;
    harness
        .supervisor
        .set_bench_auto_setup(native_instruments::BenchInstrumentTargets::Both, preset);
    assert_eq!(
        harness.supervisor.bench_setup_targets(),
        native_instruments::BenchInstrumentTargets::Both
    );
    assert!(harness.supervisor.bench_auto_setup_enabled());
    let state = wait_for_pumped_bench_setup_generation(
        &harness.supervisor,
        &worker_updates,
        &proxy_sender,
        1,
    );
    assert_ne!(state.updated_unix_ms, before);
    assert_eq!(
        state.applied_targets,
        native_instruments::BenchInstrumentTargets::Both
    );
    assert!(matches!(
        state.wavegen_setup,
        native_instruments::InstrumentSetupState::Staged { .. }
    ));
    assert!(matches!(
        state.scope_setup,
        native_instruments::InstrumentSetupState::Staged { .. }
    ));
    let setup_generation_before_off = state.setup_generation;
    let writes_before_off = wavegen_writes
        .lock()
        .expect("camera configuration supervisor test operation")
        .len();
    harness
        .supervisor
        .set_bench_auto_setup(native_instruments::BenchInstrumentTargets::None, preset);
    assert_eq!(
        harness.supervisor.bench_setup_targets(),
        native_instruments::BenchInstrumentTargets::None
    );
    assert!(!harness.supervisor.bench_auto_setup_enabled());
    let settled = harness.supervisor.pump_bench_state();
    assert_eq!(settled.setup_generation, setup_generation_before_off);
    assert_eq!(
        wavegen_writes
            .lock()
            .expect("camera configuration supervisor test operation")
            .len(),
        writes_before_off
    );
}

#[test]
fn prepared_recording_unreachable_displays_abort_before_wavegen_arming() {
    let harness = CalibratedRecordingHarness::new();
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(None, None);
    install_test_bench_standby(&harness.supervisor, instruments, updates);
    let plan = RecordingPreparationPlan {
        calibrate_hot_pixels: false,
        darken_displays: true,
        instrument_targets: native_instruments::BenchInstrumentTargets::Both,
        preset: native_instruments::BenchPreset::default(),
    };
    if let Err(error) = harness
        .supervisor
        .start_prepared_recording(preparation_context(&harness, "unreach-disp.mcap"), plan)
    {
        eprintln!("prepared recording unreachable-display start result: {error}");
    }
    let settled = wait_for_preparation_settled(&harness.supervisor);
    assert!(matches!(
        settled,
        RecordingPreparationSnapshot::Failed {
            stage: RecordingPreparationStage::DarkeningDisplays,
            ..
        }
    ));
    assert_eq!(harness.supervisor.bench_state().setup_generation, 0);
    assert!(harness.receiver.try_recv().is_err());
}

#[test]
fn prepared_recording_orders_calibration_then_darkening_then_arming_then_recording() {
    let harness = CalibratedRecordingHarness::new();
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(StatefulWavegenLink::new(Arc::clone(
            &wavegen_writes,
        )))),
        Some(Box::new(StatefulScopeLink::new(Arc::clone(&scope_writes)))),
    );
    install_test_bench_standby(&harness.supervisor, instruments, updates);
    let plan = RecordingPreparationPlan {
        calibrate_hot_pixels: true,
        darken_displays: true,
        instrument_targets: native_instruments::BenchInstrumentTargets::Both,
        preset: native_instruments::BenchPreset::default(),
    };
    harness
        .supervisor
        .start_prepared_recording(preparation_context(&harness, "three-stage.mcap"), plan)
        .expect("full three-stage preparation starts");
    assert_eq!(
        harness.supervisor.recording_preparation().stage(),
        RecordingPreparationStage::CalibratingHotPixels
    );
    next_hot_pixel_control(
        &harness.receiver,
        capture_protocol::wire::CommandKind::StartHotPixelBaseline,
    );
    assert!(
        wavegen_writes
            .lock()
            .expect("camera configuration supervisor test operation")
            .is_empty()
    );
    assert!(
        scope_writes
            .lock()
            .expect("camera configuration supervisor test operation")
            .is_empty()
    );

    harness.accept_completed_baseline();
    assert_eq!(
        harness.supervisor.advance_recording_preparation().stage(),
        RecordingPreparationStage::CalibratingHotPixels
    );
    let _apply = next_configuration_control(&harness.receiver);
    harness.acknowledge_mask_apply();
    assert_eq!(
        harness.supervisor.advance_recording_preparation().stage(),
        RecordingPreparationStage::CalibratingHotPixels
    );
    let _reopen = next_configuration_control(&harness.receiver);
    harness.acknowledge_reopen();
    assert_eq!(
        harness.supervisor.advance_recording_preparation().stage(),
        RecordingPreparationStage::CalibratingHotPixels
    );
    let verification_generation = next_hot_pixel_control(
        &harness.receiver,
        capture_protocol::wire::CommandKind::StartHotPixelBaseline,
    );
    assert!(
        wavegen_writes
            .lock()
            .expect("camera configuration supervisor test operation")
            .is_empty()
    );
    assert!(
        scope_writes
            .lock()
            .expect("camera configuration supervisor test operation")
            .is_empty()
    );

    harness.accept_report(verification_generation, &[]);
    let settled = wait_for_preparation_settled(&harness.supervisor);
    assert_eq!(settled, RecordingPreparationSnapshot::Idle);
    assert!(
        harness
            .supervisor
            .snapshot()
            .hot_pixel_calibration
            .is_current()
    );
    let (destination, accumulation_ms, context) = next_recording_start(&harness.receiver);
    assert_eq!(destination, "three-stage.mcap");
    assert_eq!(accumulation_ms, 50);
    assert_eq!(context, harness.context);
    let writes = wavegen_writes
        .lock()
        .expect("camera configuration supervisor test operation")
        .clone();
    let display_off_pos = writes
        .iter()
        .position(|cmd| cmd == "DISPlay OFF")
        .expect("displays must darken");
    let output_on_pos = writes
        .iter()
        .position(|cmd| cmd == "OUTPut ON")
        .expect("wavegen must arm");
    assert!(display_off_pos < output_on_pos, "{writes:?}");
}

#[test]
fn prepared_recording_context_change_mid_calibration_aborts_before_bench_writes() {
    let harness = CalibratedRecordingHarness::new();
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(StatefulWavegenLink::new(Arc::clone(
            &wavegen_writes,
        )))),
        Some(Box::new(StatefulScopeLink::new(Arc::clone(&scope_writes)))),
    );
    install_test_bench_standby(&harness.supervisor, instruments, updates);
    let plan = RecordingPreparationPlan {
        calibrate_hot_pixels: true,
        darken_displays: true,
        instrument_targets: native_instruments::BenchInstrumentTargets::Both,
        preset: native_instruments::BenchPreset::default(),
    };
    harness
        .supervisor
        .start_prepared_recording(preparation_context(&harness, "ctx-change.mcap"), plan)
        .expect("calibration starts");
    let _baseline = next_hot_pixel_control(
        &harness.receiver,
        capture_protocol::wire::CommandKind::StartHotPixelBaseline,
    );
    let mut altered = harness.context.clone();
    altered.skin_sample =
        recording_context::ContextValue::Known("mutated during calibration".to_owned());
    harness
        .supervisor
        .update_recording_context(altered)
        .expect("context update while idle");
    let settled = harness.supervisor.advance_recording_preparation();
    assert!(matches!(
        settled,
        RecordingPreparationSnapshot::Failed {
            stage: RecordingPreparationStage::CalibratingHotPixels,
            ..
        }
    ));
    assert!(
        wavegen_writes
            .lock()
            .expect("camera configuration supervisor test operation")
            .is_empty()
    );
    assert!(
        scope_writes
            .lock()
            .expect("camera configuration supervisor test operation")
            .is_empty()
    );
    while let Ok(control) = harness.receiver.try_recv() {
        assert!(
            !matches!(control, Control::StartRecording(_)),
            "must never start recording after context mutation"
        );
    }
}

#[test]
fn initial_worker_update_does_not_forward_empty_captures_over_seeded_state() {
    let mut forwarder = WorkerCaptureForwarder::new();
    assert!(!forwarder.accepts_captures());
    assert!(forwarder.accepts_captures());
    assert!(forwarder.accepts_captures());
    let captured = sample_captured_displays();
    let mut lifecycle = BenchLifecycle::Starting {
        desired: BenchDesired::Off,
        setup: BenchSetupDesired::default(),
        arm_submission: BenchArmSubmission::Idle,
        persisted: PersistedCapture::Present(captured),
    };
    lifecycle
        .transition(BenchEvent::StartInstalled(spare_bench_handle()))
        .expect("install with seeded captures");
    assert_eq!(lifecycle.persisted(), PersistedCapture::Present(captured));
}

#[test]
fn retry_bench_setup_without_targets_keeps_stopped_state() {
    let supervisor = Supervisor::new();
    let preset = native_instruments::BenchPreset::default();
    {
        let mut lifecycle = supervisor
            .bench
            .lifecycle
            .lock()
            .expect("camera configuration supervisor test operation");
        *lifecycle = BenchLifecycle::Stopped {
            persisted: PersistedCapture::Empty,
            setup_preset: preset,
        };
    }
    supervisor.retry_bench_setup();
    {
        let lifecycle = supervisor
            .bench
            .lifecycle
            .lock()
            .expect("camera configuration supervisor test operation");
        assert!(matches!(&*lifecycle, BenchLifecycle::Stopped { .. }));
    }
    assert_eq!(
        supervisor.bench_setup_targets(),
        native_instruments::BenchInstrumentTargets::None
    );
    assert_eq!(supervisor.bench_setup_preset(), preset);
}

#[test]
fn sync_bench_requirements_defers_targets_and_darkening_together_during_recording() {
    let supervisor = Supervisor::new();
    supervisor.suppress_bench_spawn_for_test();
    let preset = native_instruments::BenchPreset::default();
    supervisor.sync_bench_requirements(crate::hardware_requirements::BenchRequirements::new(
        native_instruments::BenchInstrumentTargets::Both,
        preset,
        true,
    ));
    assert_eq!(
        supervisor.bench_setup_targets(),
        native_instruments::BenchInstrumentTargets::Both
    );
    assert!(supervisor.bench_displays_required());
    supervisor
        .inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .recording_context_locked = true;
    supervisor.sync_bench_requirements(crate::hardware_requirements::BenchRequirements::new(
        native_instruments::BenchInstrumentTargets::None,
        preset,
        false,
    ));
    assert_eq!(
        supervisor.bench_setup_targets(),
        native_instruments::BenchInstrumentTargets::Both,
        "recording must defer target changes"
    );
    assert!(
        supervisor.bench_displays_required(),
        "recording must defer display darkening changes in the same requirements model"
    );
    supervisor
        .inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .recording_context_locked = false;
    assert!(supervisor.pending_bench_setup_present_for_test());
    let before_pump = supervisor.bench_state();
    assert!(matches!(
        &*supervisor
            .bench
            .lifecycle
            .lock()
            .expect("camera configuration supervisor test operation"),
        BenchLifecycle::Starting { .. }
    ));
    assert_eq!(
        supervisor.bench_setup_targets(),
        native_instruments::BenchInstrumentTargets::Both
    );
    assert!(supervisor.bench_displays_required());
    assert!(supervisor.pending_bench_setup_present_for_test());
    assert!(matches!(
        &*supervisor
            .bench
            .lifecycle
            .lock()
            .expect("camera configuration supervisor test operation"),
        BenchLifecycle::Starting { .. }
    ));
    assert_eq!(
        supervisor.bench_state().updated_unix_ms,
        before_pump.updated_unix_ms
    );
    assert_eq!(
        supervisor.bench_state_snapshot().updated_unix_ms,
        before_pump.updated_unix_ms
    );
    let _ = supervisor.snapshot_shared();
    let _ = supervisor.snapshot();
    assert!(supervisor.pending_bench_setup_present_for_test());
    assert_eq!(
        supervisor.bench_setup_targets(),
        native_instruments::BenchInstrumentTargets::Both
    );
    assert!(supervisor.bench_displays_required());
    let _ = supervisor.pump_bench_state();
    assert!(!supervisor.pending_bench_setup_present_for_test());
    assert_eq!(
        supervisor.bench_setup_targets(),
        native_instruments::BenchInstrumentTargets::None
    );
    assert!(!supervisor.bench_displays_required());
}

#[test]
fn pure_bench_reads_leave_pending_setup_and_instrument_writes_unchanged() {
    let harness = CalibratedRecordingHarness::new();
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(StatefulWavegenLink::new(Arc::clone(
            &wavegen_writes,
        )))),
        Some(Box::new(StatefulScopeLink::new(Arc::clone(&scope_writes)))),
    );
    install_test_bench_standby(&harness.supervisor, instruments, updates);
    let subscription = harness.supervisor.subscribe();
    assert!(subscription.wait_timeout(Duration::ZERO));
    let preset = native_instruments::BenchPreset::default();
    harness
        .supervisor
        .inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .recording_context_locked = true;
    harness.supervisor.sync_bench_requirements(
        crate::hardware_requirements::BenchRequirements::new(
            native_instruments::BenchInstrumentTargets::Both,
            preset,
            true,
        ),
    );
    assert!(harness.supervisor.pending_bench_setup_present_for_test());
    let before = harness.supervisor.bench_state();
    let wavegen_before = wavegen_writes
        .lock()
        .expect("camera configuration supervisor test operation")
        .len();
    let scope_before = scope_writes
        .lock()
        .expect("camera configuration supervisor test operation")
        .len();
    let _ = harness.supervisor.bench_state();
    let _ = harness.supervisor.bench_state_snapshot();
    let _ = harness.supervisor.snapshot_shared();
    let _ = harness.supervisor.snapshot();
    let _ = harness.supervisor.bench_requirements();
    assert!(!subscription.wait_timeout(Duration::ZERO));
    assert!(harness.supervisor.pending_bench_setup_present_for_test());
    assert_eq!(
        harness.supervisor.bench_setup_targets(),
        native_instruments::BenchInstrumentTargets::None
    );
    assert!(!harness.supervisor.bench_displays_required());
    assert_eq!(harness.supervisor.bench_state(), before);
    assert_eq!(
        wavegen_writes
            .lock()
            .expect("camera configuration supervisor test operation")
            .len(),
        wavegen_before
    );
    assert_eq!(
        scope_writes
            .lock()
            .expect("camera configuration supervisor test operation")
            .len(),
        scope_before
    );
    assert!(harness.receiver.try_recv().is_err());
}

#[test]
fn pump_bench_state_drains_queued_updates_without_advancing_unchanged_timestamp() {
    let supervisor = Supervisor::new();
    let (instruments, _updates) =
        native_instruments::BenchInstruments::start_with_links(None, None);
    let (sender, receiver) = mpsc::channel();
    install_test_bench_standby(&supervisor, instruments, receiver);
    let subscription = supervisor.subscribe();
    assert!(subscription.wait_timeout(Duration::ZERO));
    let before = supervisor.bench_state();
    assert_eq!(before.updated_unix_ms, 0);
    sender
        .send(native_instruments::BenchInstrumentsUpdate::default())
        .expect("camera configuration supervisor test operation");
    sender
        .send(native_instruments::BenchInstrumentsUpdate::default())
        .expect("camera configuration supervisor test operation");
    assert_eq!(supervisor.bench_state(), before);
    assert_eq!(supervisor.bench_state_snapshot(), before);
    assert!(!subscription.wait_timeout(Duration::ZERO));
    let pumped = supervisor.pump_bench_state();
    assert_eq!(pumped.updated_unix_ms, before.updated_unix_ms);
    assert!(subscription.wait_timeout(Duration::ZERO));
    assert!(!subscription.wait_timeout(Duration::ZERO));
    let _ = supervisor.pump_bench_state();
    assert!(!subscription.wait_timeout(Duration::ZERO));
}

#[test]
fn pump_bench_state_advances_timestamp_after_worker_state_changes() {
    let harness = CalibratedRecordingHarness::new();
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(StatefulWavegenLink::new(Arc::clone(
            &wavegen_writes,
        )))),
        Some(Box::new(StatefulScopeLink::new(Arc::clone(&scope_writes)))),
    );
    let (worker_updates, proxy_sender) =
        install_test_bench_standby_proxied(&harness.supervisor, instruments, updates);
    let preset = native_instruments::BenchPreset::default();
    let before = harness.supervisor.bench_state();
    assert_eq!(before.updated_unix_ms, 0);
    harness
        .supervisor
        .set_bench_auto_setup(native_instruments::BenchInstrumentTargets::Both, preset);
    assert_eq!(harness.supervisor.bench_state().updated_unix_ms, 0);
    let pumped = wait_for_pumped_bench_setup_generation(
        &harness.supervisor,
        &worker_updates,
        &proxy_sender,
        1,
    );
    assert!(pumped.setup_generation >= 1);
    let changed = harness.supervisor.bench_state();
    assert_ne!(changed.updated_unix_ms, before.updated_unix_ms);
    assert!(
        !wavegen_writes
            .lock()
            .expect("camera configuration supervisor test operation")
            .is_empty()
            || !scope_writes
                .lock()
                .expect("camera configuration supervisor test operation")
                .is_empty()
    );
}

#[test]
fn recording_start_flushes_pending_bench_setup_before_verification_gates() {
    let harness = CalibratedRecordingHarness::new();
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(None, None);
    install_test_bench_standby(&harness.supervisor, instruments, updates);
    let preset = native_instruments::BenchPreset::default();
    harness
        .supervisor
        .inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .recording_context_locked = true;
    harness.supervisor.sync_bench_requirements(
        crate::hardware_requirements::BenchRequirements::new(
            native_instruments::BenchInstrumentTargets::Both,
            preset,
            true,
        ),
    );
    assert!(harness.supervisor.pending_bench_setup_present_for_test());
    harness
        .supervisor
        .inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .recording_context_locked = false;
    let result = harness
        .supervisor
        .start_recording("pending-start.mcap".to_owned(), 50);
    assert!(
        result.is_err(),
        "freshly applied darkening must still wait for verification"
    );
    assert!(!harness.supervisor.pending_bench_setup_present_for_test());
    assert_eq!(
        harness.supervisor.bench_setup_targets(),
        native_instruments::BenchInstrumentTargets::Both
    );
    assert!(harness.supervisor.bench_displays_required());
    assert!(harness.receiver.try_recv().is_err());
}

#[test]
fn active_bench_state_ignores_status_only_updates_until_worker_answers() {
    let supervisor = Supervisor::new();
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(None, None);
    install_test_bench_standby(&supervisor, instruments, updates);
    let initial = supervisor.bench_state().updated_unix_ms;
    assert_eq!(initial, 0);
    assert_eq!(supervisor.bench_state_snapshot().updated_unix_ms, 0);
    supervisor.bench_record_event(BenchEvent::UpdateObserved);
    assert_eq!(supervisor.bench_state().updated_unix_ms, initial);
    assert_eq!(supervisor.bench_state_snapshot().updated_unix_ms, initial);
}

#[test]
fn arm_failure_advances_active_bench_timestamp() {
    let supervisor = Supervisor::new();
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(None, None);
    install_test_bench_standby(&supervisor, instruments, updates);
    let preset = native_instruments::BenchPreset::default();
    {
        let mut lifecycle = supervisor
            .bench
            .lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let BenchLifecycle::Active {
            setup,
            arm_submission,
            recording,
            ..
        } = &mut *lifecycle
        else {
            panic!("test bench standby must be active");
        };
        *setup = BenchSetupDesired::Arm {
            request_id: 7,
            targets: native_instruments::BenchInstrumentTargets::WavegenOnly,
            preset,
        };
        *arm_submission = BenchArmSubmission::Pending { request_id: 7 };
        *recording = BenchRecordingPhase::DarkenedForRecording;
    }
    let before = supervisor.bench_state().updated_unix_ms;
    supervisor.bench_shared().execute_step(
        BenchEffect::ArmForRecording {
            request_id: 7,
            targets: native_instruments::BenchInstrumentTargets::WavegenOnly,
            preset,
        },
        &supervisor.notifications,
    );
    let after = supervisor.bench_state();
    assert_ne!(after.updated_unix_ms, before);
    assert!(matches!(
        after.wavegen_display,
        native_instruments::InstrumentDisplayState::Failed { .. }
    ));
}

#[test]
fn topology_reconcile_retries_darken_only_failed_bench_controls() {
    let supervisor = Supervisor::new();
    supervisor.suppress_bench_spawn_for_test();
    let preset = native_instruments::BenchPreset::default();
    *supervisor
        .bench
        .lifecycle
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = BenchLifecycle::Failed {
        message: "bench display start failed".to_owned(),
        desired: BenchDesired::On,
        setup: BenchSetupDesired::Off { preset },
        arm_submission: BenchArmSubmission::Idle,
        persisted: PersistedCapture::Empty,
    };
    supervisor.reconcile_bench(BenchReconcileTrigger::UsbTopologyChanged);
    let lifecycle = supervisor
        .bench
        .lifecycle
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    assert!(
        matches!(
            &*lifecycle,
            BenchLifecycle::Starting {
                desired: BenchDesired::On,
                setup: BenchSetupDesired::Off { .. },
                ..
            }
        ),
        "darken-only topology reconciliation must restart failed controls, got {}",
        lifecycle.state_name()
    );
}

#[test]
fn retry_bench_setup_from_failed_reenters_stage_setup() {
    let supervisor = Supervisor::new();
    supervisor.suppress_bench_spawn_for_test();
    let preset = native_instruments::BenchPreset::default();
    {
        let mut lifecycle = supervisor
            .bench
            .lifecycle
            .lock()
            .expect("camera configuration supervisor test operation");
        *lifecycle = BenchLifecycle::Failed {
            message: "bench instruments start failed".to_owned(),
            desired: BenchDesired::Off,
            setup: BenchSetupDesired::Stage {
                targets: native_instruments::BenchInstrumentTargets::Both,
                preset,
            },
            arm_submission: BenchArmSubmission::Idle,
            persisted: PersistedCapture::Empty,
        };
    }
    supervisor.retry_bench_setup();
    assert_eq!(
        supervisor.bench_setup_targets(),
        native_instruments::BenchInstrumentTargets::Both
    );
    assert!(supervisor.bench_setup_preset().approx_eq(&preset));
    {
        let lifecycle = supervisor
            .bench
            .lifecycle
            .lock()
            .expect("camera configuration supervisor test operation");
        assert!(
            matches!(
                &*lifecycle,
                BenchLifecycle::Starting {
                    setup: BenchSetupDesired::Stage {
                        targets: native_instruments::BenchInstrumentTargets::Both,
                        ..
                    },
                    ..
                }
            ),
            "retry must spawn stage setup through the existing starting transition"
        );
        assert_eq!(
            lifecycle.setup(),
            BenchSetupDesired::Stage {
                targets: native_instruments::BenchInstrumentTargets::Both,
                preset,
            }
        );
    }
}

#[test]
fn retry_bench_setup_active_nonrecording_restages_with_output_off() {
    let harness = CalibratedRecordingHarness::new();
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(StatefulWavegenLink::new(Arc::clone(
            &wavegen_writes,
        )))),
        Some(Box::new(StatefulScopeLink::new(Arc::clone(&scope_writes)))),
    );
    install_test_bench_standby(&harness.supervisor, instruments, updates);
    let preset = native_instruments::BenchPreset::default();
    harness
        .supervisor
        .set_bench_auto_setup(native_instruments::BenchInstrumentTargets::Both, preset);
    let staged = wait_for_bench_setup_generation(&harness.supervisor, 1);
    assert_eq!(
        staged.applied_targets,
        native_instruments::BenchInstrumentTargets::Both
    );
    assert!(matches!(
        staged.wavegen_setup,
        native_instruments::InstrumentSetupState::Staged { .. }
    ));
    let generation_before = staged.setup_generation;
    let mut changed_preset = preset;
    changed_preset.wavegen.amplitude_vpp = 0.5;
    {
        let mut lifecycle = harness
            .supervisor
            .bench
            .lifecycle
            .lock()
            .expect("camera configuration supervisor test operation");
        let BenchLifecycle::Active { setup, .. } = &mut *lifecycle else {
            panic!("active bench lifecycle");
        };
        *setup = BenchSetupDesired::Stage {
            targets: native_instruments::BenchInstrumentTargets::Both,
            preset: changed_preset,
        };
    }
    let writes_before = wavegen_writes
        .lock()
        .expect("camera configuration supervisor test operation")
        .len();
    harness.supervisor.retry_bench_setup();
    let retried = wait_for_bench_setup_generation(&harness.supervisor, generation_before + 1);
    assert!(
        retried.setup_generation > generation_before,
        "retry must issue a fresh stage generation"
    );
    assert!(matches!(
        retried.wavegen_setup,
        native_instruments::InstrumentSetupState::Staged { .. }
    ));
    assert!(matches!(
        retried.scope_setup,
        native_instruments::InstrumentSetupState::Staged { .. }
    ));
    let retry_writes = wavegen_writes
        .lock()
        .expect("camera configuration supervisor test operation")[writes_before..]
        .to_vec();
    assert!(
        retry_writes.iter().any(|command| command == "OUTPut OFF"),
        "retry must re-stage with output off: {retry_writes:?}"
    );
    assert!(
        !retry_writes.iter().any(|command| command == "OUTPut ON"),
        "retry must not activate the waveform generator: {retry_writes:?}"
    );
}

#[test]
fn retry_bench_setup_leaves_starting_and_darkened_recording_untouched() {
    let harness = CalibratedRecordingHarness::new();
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let preset = native_instruments::BenchPreset::default();
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(StatefulWavegenLink::new(Arc::clone(
            &wavegen_writes,
        )))),
        Some(Box::new(StatefulScopeLink::new(Arc::clone(&scope_writes)))),
    );
    install_test_bench_standby(&harness.supervisor, instruments, updates);
    {
        let mut lifecycle = harness
            .supervisor
            .bench
            .lifecycle
            .lock()
            .expect("camera configuration supervisor test operation");
        *lifecycle = BenchLifecycle::Starting {
            desired: BenchDesired::Off,
            setup: BenchSetupDesired::Stage {
                targets: native_instruments::BenchInstrumentTargets::Both,
                preset,
            },
            arm_submission: BenchArmSubmission::Idle,
            persisted: PersistedCapture::Empty,
        };
    }
    harness.supervisor.retry_bench_setup();
    {
        let lifecycle = harness
            .supervisor
            .bench
            .lifecycle
            .lock()
            .expect("camera configuration supervisor test operation");
        assert!(matches!(
            &*lifecycle,
            BenchLifecycle::Starting {
                setup: BenchSetupDesired::Stage {
                    targets: native_instruments::BenchInstrumentTargets::Both,
                    ..
                },
                ..
            }
        ));
    }
    assert!(
        wavegen_writes
            .lock()
            .expect("camera configuration supervisor test operation")
            .is_empty()
    );
    assert!(
        scope_writes
            .lock()
            .expect("camera configuration supervisor test operation")
            .is_empty()
    );

    let harness = CalibratedRecordingHarness::new();
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(StatefulWavegenLink::new(Arc::clone(
            &wavegen_writes,
        )))),
        Some(Box::new(StatefulScopeLink::new(Arc::clone(&scope_writes)))),
    );
    install_test_bench_standby(&harness.supervisor, instruments, updates);
    {
        let mut lifecycle = harness
            .supervisor
            .bench
            .lifecycle
            .lock()
            .expect("camera configuration supervisor test operation");
        let BenchLifecycle::Active {
            desired,
            setup,
            arm_submission,
            recording,
            ..
        } = &mut *lifecycle
        else {
            panic!("installed active lifecycle");
        };
        *desired = BenchDesired::On;
        *setup = BenchSetupDesired::Stage {
            targets: native_instruments::BenchInstrumentTargets::Both,
            preset,
        };
        *arm_submission = BenchArmSubmission::Idle;
        *recording = BenchRecordingPhase::DarkenedForRecording;
    }
    harness.supervisor.retry_bench_setup();
    {
        let lifecycle = harness
            .supervisor
            .bench
            .lifecycle
            .lock()
            .expect("camera configuration supervisor test operation");
        assert!(matches!(
            &*lifecycle,
            BenchLifecycle::Active {
                recording: BenchRecordingPhase::DarkenedForRecording,
                setup: BenchSetupDesired::Stage {
                    targets: native_instruments::BenchInstrumentTargets::Both,
                    ..
                },
                ..
            }
        ));
    }
    wait_for_bench_state(
        &harness.supervisor,
        native_instruments::InstrumentDisplayState::DarkConfirmed,
        native_instruments::InstrumentDisplayState::BlankedConfirmed,
    );
    let state = harness.supervisor.bench_state();
    assert_eq!(state.setup_generation, 0);
    let display_writes = wavegen_writes
        .lock()
        .expect("camera configuration supervisor test operation")
        .clone();
    assert!(
        !display_writes
            .iter()
            .any(|command| command.starts_with("OUTPut")
                || command.starts_with("FUNCtion")
                || command.starts_with("VOLTage")
                || command.starts_with("FREQuency")),
        "recording display refresh must not reconfigure or disarm output: {display_writes:?}"
    );
}

#[test]
fn manual_recording_blocks_until_bench_setup_is_armed_for_the_expected_preset() {
    let harness = CalibratedRecordingHarness::new();
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(StatefulWavegenLink::new(Arc::clone(
            &wavegen_writes,
        )))),
        Some(Box::new(StatefulScopeLink::new(Arc::clone(&scope_writes)))),
    );
    install_test_bench_standby(&harness.supervisor, instruments, updates);
    let preset = native_instruments::BenchPreset::default();
    harness
        .supervisor
        .set_bench_auto_setup(native_instruments::BenchInstrumentTargets::Both, preset);
    wait_for_bench_setup_generation(&harness.supervisor, 1);
    let error = harness
        .supervisor
        .start_recording("setup-gate.mcap".to_owned(), 50)
        .expect_err("staged but unarmed setup must block recording");
    assert!(
        error.contains("waveform generator output is staged with output off"),
        "{error}"
    );
    assert!(error.contains("Record control"), "{error}");
    assert!(!error.contains("failed:"), "{error}");
    assert!(!error.contains(';'), "{error}");
    assert!(harness.receiver.try_recv().is_err());
}

#[test]
fn cancelling_arming_preparation_replaces_pending_arm_with_stage_setup() {
    let harness = CalibratedRecordingHarness::new();
    let preset = native_instruments::BenchPreset::default();
    let plan = RecordingPreparationPlan {
        calibrate_hot_pixels: false,
        darken_displays: false,
        instrument_targets: native_instruments::BenchInstrumentTargets::Both,
        preset,
    };
    *harness
        .supervisor
        .recording_preparation
        .lock()
        .expect("camera configuration supervisor test operation") =
        AdvanceSlot::Ready(RecordingPreparation::ArmingBench {
            context: preparation_context(&harness, "cancel-arm.mcap"),
            plan,
            generation: BenchArmToken::AwaitingSubmission { request_id: 9 },
            deadline: Instant::now() + Duration::from_secs(15),
        });
    *harness
        .supervisor
        .bench
        .lifecycle
        .lock()
        .expect("camera configuration supervisor test operation") = BenchLifecycle::Starting {
        desired: BenchDesired::Off,
        setup: BenchSetupDesired::Arm {
            request_id: 9,
            targets: native_instruments::BenchInstrumentTargets::Both,
            preset,
        },
        arm_submission: BenchArmSubmission::Pending { request_id: 9 },
        persisted: PersistedCapture::Empty,
    };
    harness
        .supervisor
        .cancel_recording_preparation()
        .expect("cancel arming preparation");
    assert!(matches!(
        harness.supervisor.recording_preparation(),
        RecordingPreparationSnapshot::Cancelled {
            stage: RecordingPreparationStage::ArmingBench,
            ..
        }
    ));
    {
        let lifecycle = harness
            .supervisor
            .bench
            .lifecycle
            .lock()
            .expect("camera configuration supervisor test operation");
        assert!(matches!(
            &*lifecycle,
            BenchLifecycle::Starting {
                setup: BenchSetupDesired::Stage {
                    targets: native_instruments::BenchInstrumentTargets::Both,
                    ..
                },
                arm_submission: BenchArmSubmission::Idle,
                ..
            }
        ));
    }
}

#[test]
fn stopping_recording_after_turning_display_requirement_off_still_restores_displays() {
    let mut lifecycle = BenchLifecycle::Starting {
        desired: BenchDesired::On,
        setup: BenchSetupDesired::default(),
        arm_submission: BenchArmSubmission::Idle,
        persisted: PersistedCapture::Empty,
    };
    lifecycle
        .transition(BenchEvent::StartInstalled(spare_bench_handle()))
        .expect("install active bench");
    lifecycle
        .transition(BenchEvent::RecordingStarted)
        .expect("recording darkens displays");
    lifecycle
        .transition(BenchEvent::SetDesired(BenchDesired::Off))
        .expect("desired flips off during recording");
    assert_eq!(
        lifecycle
            .transition(BenchEvent::RecordingFinished)
            .expect("recording finish restores darkened displays"),
        BenchTransitionEffects::one(BenchEffect::SetDisplaysOn)
    );
    match lifecycle {
        BenchLifecycle::Active {
            desired, recording, ..
        } => {
            assert_eq!(desired, BenchDesired::Off);
            assert_eq!(recording, BenchRecordingPhase::Standby);
        }
        other => panic!("expected Active, got {}", other.state_name()),
    }
}

fn wait_for_next_bench_update(
    supervisor: &Supervisor,
) -> native_instruments::BenchInstrumentsUpdate {
    let update = {
        let mut guard = supervisor
            .bench
            .updates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .as_mut()
            .expect("test bench updates receiver installed")
            .recv_timeout(Duration::from_secs(2))
            .expect("bench update event must arrive")
    };
    supervisor.bench_record_event(BenchEvent::UpdateObserved);
    update
}

#[test]
fn retry_bench_setup_healthy_after_stop_queries_without_disarming_output() {
    let harness = CalibratedRecordingHarness::new();
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(StatefulWavegenLink::new(Arc::clone(
            &wavegen_writes,
        )))),
        Some(Box::new(StatefulScopeLink::new(Arc::clone(&scope_writes)))),
    );
    install_test_bench_standby(&harness.supervisor, instruments, updates);
    let preset = native_instruments::BenchPreset::default();
    let plan = RecordingPreparationPlan {
        calibrate_hot_pixels: false,
        darken_displays: false,
        instrument_targets: native_instruments::BenchInstrumentTargets::Both,
        preset,
    };
    harness
        .supervisor
        .start_prepared_recording(preparation_context(&harness, "healthy-stop.mcap"), plan)
        .expect("prepared recording starts");
    let settled = wait_for_preparation_settled(&harness.supervisor);
    assert_eq!(settled, RecordingPreparationSnapshot::Idle);
    let (destination, _, _) = next_recording_start(&harness.receiver);
    assert_eq!(destination, "healthy-stop.mcap");
    assert!(
        wavegen_writes
            .lock()
            .expect("camera configuration supervisor test operation")
            .iter()
            .any(|command| command == "OUTPut ON")
    );
    harness
        .supervisor
        .inner
        .lock()
        .expect("camera configuration supervisor test operation")
        .recording_context_locked = false;
    let _ = harness.supervisor.pump_bench_state();
    let writes_before = wavegen_writes
        .lock()
        .expect("camera configuration supervisor test operation")
        .len();
    harness.supervisor.retry_bench_setup();
    let queried = wait_for_next_bench_update(&harness.supervisor);
    assert!(matches!(
        queried.wavegen_setup,
        native_instruments::InstrumentSetupState::Armed { .. }
    ));
    let post_retry_writes = wavegen_writes
        .lock()
        .expect("camera configuration supervisor test operation")[writes_before..]
        .to_vec();
    assert!(
        post_retry_writes.is_empty(),
        "healthy USB recheck must only query state: {post_retry_writes:?}"
    );
    assert_eq!(
        harness.supervisor.bench_setup_targets(),
        native_instruments::BenchInstrumentTargets::Both
    );
}

#[test]
fn retry_bench_setup_coalesces_pending_stage_submission() {
    let harness = CalibratedRecordingHarness::new();
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(StatefulWavegenLink::new(Arc::clone(
            &wavegen_writes,
        )))),
        Some(Box::new(StatefulScopeLink::new(Arc::clone(&scope_writes)))),
    );
    install_test_bench_standby(&harness.supervisor, instruments, updates);
    let preset = native_instruments::BenchPreset::default();
    {
        let mut lifecycle = harness
            .supervisor
            .bench
            .lifecycle
            .lock()
            .expect("camera configuration supervisor test operation");
        let BenchLifecycle::Active {
            setup,
            stage_submission,
            ..
        } = &mut *lifecycle
        else {
            panic!("active bench lifecycle");
        };
        *setup = BenchSetupDesired::Stage {
            targets: native_instruments::BenchInstrumentTargets::Both,
            preset,
        };
        *stage_submission = BenchStageSubmission::Submitted { generation: 9 };
    }
    harness.supervisor.retry_bench_setup();
    assert!(
        wavegen_writes
            .lock()
            .expect("camera configuration supervisor test operation")
            .is_empty()
    );
    assert!(
        scope_writes
            .lock()
            .expect("camera configuration supervisor test operation")
            .is_empty()
    );
    assert_eq!(harness.supervisor.bench_state().setup_generation, 0);
}

#[test]
fn usb_topology_reconcile_restages_healthy_bench_setup_with_output_off() {
    let harness = CalibratedRecordingHarness::new();
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(StatefulWavegenLink::new(Arc::clone(
            &wavegen_writes,
        )))),
        Some(Box::new(StatefulScopeLink::new(Arc::clone(&scope_writes)))),
    );
    install_test_bench_standby(&harness.supervisor, instruments, updates);
    let preset = native_instruments::BenchPreset::default();
    harness
        .supervisor
        .set_bench_auto_setup(native_instruments::BenchInstrumentTargets::Both, preset);
    let staged = wait_for_bench_setup_generation(&harness.supervisor, 1);
    let generation_before = staged.setup_generation;
    let wavegen_before = wavegen_writes
        .lock()
        .expect("camera configuration supervisor test operation")
        .len();
    let scope_before = scope_writes
        .lock()
        .expect("camera configuration supervisor test operation")
        .len();
    harness
        .supervisor
        .reconcile_bench(BenchReconcileTrigger::UsbTopologyChanged);
    let restaged = wait_for_bench_setup_generation(&harness.supervisor, generation_before + 1);
    assert!(
        restaged.setup_generation > generation_before,
        "USB topology change must issue a fresh stage generation"
    );
    assert_eq!(
        restaged.applied_targets,
        native_instruments::BenchInstrumentTargets::Both
    );
    assert!(matches!(
        restaged.wavegen_setup,
        native_instruments::InstrumentSetupState::Staged { .. }
    ));
    assert!(matches!(
        restaged.scope_setup,
        native_instruments::InstrumentSetupState::Staged { .. }
    ));
    let retry_wavegen = wavegen_writes
        .lock()
        .expect("camera configuration supervisor test operation")[wavegen_before..]
        .to_vec();
    assert!(
        retry_wavegen.iter().any(|command| command == "OUTPut OFF"),
        "topology restage must keep output off: {retry_wavegen:?}"
    );
    assert!(
        !retry_wavegen.iter().any(|command| command == "OUTPut ON"),
        "topology restage must not activate the waveform generator: {retry_wavegen:?}"
    );
    let retry_scope = scope_writes
        .lock()
        .expect("camera configuration supervisor test operation")[scope_before..]
        .to_vec();
    assert!(
        retry_scope
            .iter()
            .any(|command| command.starts_with(":CHANnel4:SCALe ")),
        "topology restage must reapply scope settings: {retry_scope:?}"
    );
}

#[test]
fn usb_topology_reconcile_preserves_darkened_recording_bench() {
    let harness = CalibratedRecordingHarness::new();
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(StatefulWavegenLink::new(Arc::clone(
            &wavegen_writes,
        )))),
        Some(Box::new(StatefulScopeLink::new(Arc::clone(&scope_writes)))),
    );
    install_test_bench_standby(&harness.supervisor, instruments, updates);
    let preset = native_instruments::BenchPreset::default();
    harness
        .supervisor
        .set_bench_auto_setup(native_instruments::BenchInstrumentTargets::Both, preset);
    let staged = wait_for_bench_setup_generation(&harness.supervisor, 1);
    {
        let mut lifecycle = harness
            .supervisor
            .bench
            .lifecycle
            .lock()
            .expect("camera configuration supervisor test operation");
        let BenchLifecycle::Active {
            desired,
            setup,
            recording,
            stage_submission,
            ..
        } = &mut *lifecycle
        else {
            panic!("active bench lifecycle");
        };
        *desired = BenchDesired::On;
        *setup = BenchSetupDesired::Stage {
            targets: native_instruments::BenchInstrumentTargets::Both,
            preset,
        };
        *recording = BenchRecordingPhase::DarkenedForRecording;
        *stage_submission = BenchStageSubmission::Idle;
    }
    let wavegen_before = wavegen_writes
        .lock()
        .expect("camera configuration supervisor test operation")
        .len();
    let scope_before = scope_writes
        .lock()
        .expect("camera configuration supervisor test operation")
        .len();
    harness
        .supervisor
        .reconcile_bench(BenchReconcileTrigger::UsbTopologyChanged);
    let _queried = wait_for_next_bench_update(&harness.supervisor);
    assert_eq!(
        harness.supervisor.bench_state().setup_generation,
        staged.setup_generation,
        "darkened recording must not restage bench setup"
    );
    let retry_wavegen = wavegen_writes
        .lock()
        .expect("camera configuration supervisor test operation")[wavegen_before..]
        .to_vec();
    assert!(
        !retry_wavegen
            .iter()
            .any(|command| command.starts_with("OUTPut")
                || command.starts_with("FUNCtion")
                || command.starts_with("VOLTage")
                || command.starts_with("FREQuency")
                || command.starts_with("PHASe")),
        "darkened recording must not reconfigure wavegen: {retry_wavegen:?}"
    );
    let retry_scope = scope_writes
        .lock()
        .expect("camera configuration supervisor test operation")[scope_before..]
        .to_vec();
    assert!(
        !retry_scope
            .iter()
            .any(|command| command.starts_with(":CHANnel4:SCALe ")
                || command.starts_with(":TIMebase:SCALe ")),
        "darkened recording must not reconfigure scope: {retry_scope:?}"
    );
    {
        let mut snapshot = harness
            .supervisor
            .inner
            .lock()
            .expect("camera configuration supervisor test operation");
        snapshot
            .diagnostics
            .as_mut()
            .expect("camera configuration supervisor test operation")
            .recording
            .phase = Some(RecordingPhase::Recording);
    }
    let wavegen_before = wavegen_writes
        .lock()
        .expect("camera configuration supervisor test operation")
        .len();
    let scope_before = scope_writes
        .lock()
        .expect("camera configuration supervisor test operation")
        .len();
    harness
        .supervisor
        .reconcile_bench(BenchReconcileTrigger::UsbTopologyChanged);
    let _queried = wait_for_next_bench_update(&harness.supervisor);
    assert_eq!(
        harness.supervisor.bench_state().setup_generation,
        staged.setup_generation,
        "recording in progress must not restage bench setup"
    );
    let retry_wavegen = wavegen_writes
        .lock()
        .expect("camera configuration supervisor test operation")[wavegen_before..]
        .to_vec();
    assert!(
        !retry_wavegen
            .iter()
            .any(|command| command.starts_with("OUTPut")
                || command.starts_with("FUNCtion")
                || command.starts_with("VOLTage")
                || command.starts_with("FREQuency")
                || command.starts_with("PHASe")),
        "recording in progress must not reconfigure wavegen: {retry_wavegen:?}"
    );
    let retry_scope = scope_writes
        .lock()
        .expect("camera configuration supervisor test operation")[scope_before..]
        .to_vec();
    assert!(
        !retry_scope
            .iter()
            .any(|command| command.starts_with(":CHANnel4:SCALe ")
                || command.starts_with(":TIMebase:SCALe ")),
        "recording in progress must not reconfigure scope: {retry_scope:?}"
    );
    {
        let lifecycle = harness
            .supervisor
            .bench
            .lifecycle
            .lock()
            .expect("camera configuration supervisor test operation");
        let BenchLifecycle::Active {
            setup,
            recording,
            last_failure,
            ..
        } = &*lifecycle
        else {
            panic!("active bench lifecycle remains active");
        };
        assert!(matches!(
            setup,
            BenchSetupDesired::Stage {
                targets: native_instruments::BenchInstrumentTargets::Both,
                ..
            }
        ));
        assert_eq!(*recording, BenchRecordingPhase::DarkenedForRecording);
        assert!(last_failure.is_none());
    }
}

#[test]
fn usb_topology_reconcile_does_not_restage_during_recording_preparation() {
    let harness = CalibratedRecordingHarness::new();
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(StatefulWavegenLink::new(Arc::clone(
            &wavegen_writes,
        )))),
        Some(Box::new(StatefulScopeLink::new(Arc::clone(&scope_writes)))),
    );
    install_test_bench_standby(&harness.supervisor, instruments, updates);
    let preset = native_instruments::BenchPreset::default();
    harness
        .supervisor
        .set_bench_auto_setup(native_instruments::BenchInstrumentTargets::Both, preset);
    let staged = wait_for_bench_setup_generation(&harness.supervisor, 1);
    *harness
        .supervisor
        .recording_preparation
        .lock()
        .expect("camera configuration supervisor test operation") =
        AdvanceSlot::Ready(RecordingPreparation::ArmingBench {
            context: preparation_context(&harness, "topology-during-prep.mcap"),
            plan: RecordingPreparationPlan {
                calibrate_hot_pixels: false,
                darken_displays: false,
                instrument_targets: native_instruments::BenchInstrumentTargets::Both,
                preset,
            },
            generation: BenchArmToken::AwaitingSubmission { request_id: 1 },
            deadline: Instant::now() + Duration::from_secs(15),
        });
    let wavegen_before = wavegen_writes
        .lock()
        .expect("camera configuration supervisor test operation")
        .len();
    let scope_before = scope_writes
        .lock()
        .expect("camera configuration supervisor test operation")
        .len();
    harness
        .supervisor
        .reconcile_bench(BenchReconcileTrigger::UsbTopologyChanged);
    assert!(
        harness.supervisor.is_recording_preparation_active(),
        "topology reconciliation must leave active preparation untouched"
    );
    assert_eq!(
        harness.supervisor.bench_state().setup_generation,
        staged.setup_generation
    );
    assert_eq!(
        wavegen_writes
            .lock()
            .expect("camera configuration supervisor test operation")
            .len(),
        wavegen_before
    );
    assert_eq!(
        scope_writes
            .lock()
            .expect("camera configuration supervisor test operation")
            .len(),
        scope_before
    );
}

#[test]
fn set_bench_auto_setup_off_during_preparation_defers_until_cancellation() {
    let harness = CalibratedRecordingHarness::new();
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(StatefulWavegenLink::new(Arc::clone(
            &wavegen_writes,
        )))),
        Some(Box::new(StatefulScopeLink::new(Arc::clone(&scope_writes)))),
    );
    install_test_bench_standby(&harness.supervisor, instruments, updates);
    let preset = native_instruments::BenchPreset::default();
    harness
        .supervisor
        .set_bench_auto_setup(native_instruments::BenchInstrumentTargets::Both, preset);
    wait_for_bench_setup_generation(&harness.supervisor, 1);
    let plan = RecordingPreparationPlan {
        calibrate_hot_pixels: true,
        darken_displays: false,
        instrument_targets: native_instruments::BenchInstrumentTargets::Both,
        preset,
    };
    harness
        .supervisor
        .start_prepared_recording(preparation_context(&harness, "deferred-off.mcap"), plan)
        .expect("calibration preparation starts");
    let _baseline = next_hot_pixel_control(
        &harness.receiver,
        capture_protocol::wire::CommandKind::StartHotPixelBaseline,
    );
    harness.supervisor.set_bench_auto_setup(
        native_instruments::BenchInstrumentTargets::ScopeOnly,
        preset,
    );
    assert_eq!(
        harness.supervisor.bench_setup_targets(),
        native_instruments::BenchInstrumentTargets::Both,
        "nonempty setup changes must also defer during active preparation"
    );
    harness
        .supervisor
        .set_bench_auto_setup(native_instruments::BenchInstrumentTargets::None, preset);
    assert_eq!(
        harness.supervisor.bench_setup_targets(),
        native_instruments::BenchInstrumentTargets::Both,
        "setup must not mutate underneath active preparation"
    );
    harness
        .supervisor
        .cancel_recording_preparation()
        .expect("cancel calibration preparation");
    assert_eq!(
        harness.supervisor.bench_setup_targets(),
        native_instruments::BenchInstrumentTargets::None
    );
    assert!(!harness.supervisor.bench_auto_setup_enabled());
    assert_eq!(harness.supervisor.bench_setup_preset(), preset);
    harness
        .supervisor
        .start_recording("deferred-off.mcap".to_owned(), 50)
        .expect("deferred off must not block later recording");
    let mut started = false;
    while let Ok(control) = harness.receiver.try_recv() {
        if matches!(control, Control::StartRecording(_)) {
            started = true;
        }
    }
    assert!(started);
}

#[test]
fn usb_topology_reconcile_defers_during_recording_and_restages_after_stop() {
    let harness = CalibratedRecordingHarness::new();
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(StatefulWavegenLink::new(Arc::clone(
            &wavegen_writes,
        )))),
        Some(Box::new(StatefulScopeLink::new(Arc::clone(&scope_writes)))),
    );
    install_test_bench_standby(&harness.supervisor, instruments, updates);
    let preset = native_instruments::BenchPreset::default();
    harness
        .supervisor
        .set_bench_auto_setup(native_instruments::BenchInstrumentTargets::Both, preset);
    let staged = wait_for_bench_setup_generation(&harness.supervisor, 1);
    harness
        .supervisor
        .inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .recording_context_locked = true;
    assert!(
        !harness
            .supervisor
            .reconcile_bench(BenchReconcileTrigger::UsbTopologyChanged),
        "topology reconciliation during recording must be deferred"
    );
    let queried = wait_for_next_bench_update(&harness.supervisor);
    assert_eq!(queried.setup_generation, staged.setup_generation);
    assert_eq!(
        harness.supervisor.bench_state().setup_generation,
        staged.setup_generation
    );
    harness
        .supervisor
        .inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .recording_context_locked = false;
    let _ = harness.supervisor.pump_bench_state();
    let restaged =
        wait_for_bench_setup_generation(&harness.supervisor, staged.setup_generation + 1);
    assert!(
        restaged.setup_generation > staged.setup_generation,
        "deferred topology reconciliation must restage after recording ends"
    );
}

#[test]
fn set_bench_auto_setup_off_fences_pending_arm_before_clearing_setup() {
    let harness = CalibratedRecordingHarness::new();
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(StatefulWavegenLink::new(Arc::clone(
            &wavegen_writes,
        )))),
        Some(Box::new(StatefulScopeLink::new(Arc::clone(&scope_writes)))),
    );
    install_test_bench_standby(&harness.supervisor, instruments, updates);
    let preset = native_instruments::BenchPreset::default();
    harness
        .supervisor
        .set_bench_auto_setup(native_instruments::BenchInstrumentTargets::Both, preset);
    wait_for_bench_setup_generation(&harness.supervisor, 1);
    {
        let mut lifecycle = harness
            .supervisor
            .bench
            .lifecycle
            .lock()
            .expect("camera configuration supervisor test operation");
        let BenchLifecycle::Active {
            setup,
            arm_submission,
            ..
        } = &mut *lifecycle
        else {
            panic!("active bench lifecycle");
        };
        *setup = BenchSetupDesired::Arm {
            request_id: 77,
            targets: native_instruments::BenchInstrumentTargets::Both,
            preset,
        };
        *arm_submission = BenchArmSubmission::Submitted {
            request_id: 77,
            generation: 1,
        };
    }
    let writes_before = wavegen_writes
        .lock()
        .expect("camera configuration supervisor test operation")
        .len();
    harness
        .supervisor
        .set_bench_auto_setup(native_instruments::BenchInstrumentTargets::None, preset);
    assert_eq!(
        harness.supervisor.bench_setup_targets(),
        native_instruments::BenchInstrumentTargets::None
    );
    let _ = wait_for_bench_setup_generation(&harness.supervisor, 2);
    let fence_writes = wavegen_writes
        .lock()
        .expect("camera configuration supervisor test operation")[writes_before..]
        .to_vec();
    assert!(
        fence_writes.iter().any(|command| command == "OUTPut OFF"),
        "pending arm fence must stage outputs off: {fence_writes:?}"
    );
    assert!(
        !fence_writes.iter().any(|command| command == "OUTPut ON"),
        "fence must never activate output: {fence_writes:?}"
    );
    harness
        .supervisor
        .start_recording("off-after-fence.mcap".to_owned(), 50)
        .expect("cleared setup must not block recording");
}

#[test]
fn bench_state_surfaces_command_failure_when_displays_are_confirmed_dark() {
    let harness = CalibratedRecordingHarness::new();
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(StatefulWavegenLink::new(Arc::clone(
            &wavegen_writes,
        )))),
        Some(Box::new(StatefulScopeLink::new(Arc::clone(&scope_writes)))),
    );
    install_test_bench_standby(&harness.supervisor, instruments, updates);
    harness.supervisor.set_bench_displays_required(true);
    wait_for_bench_state(
        &harness.supervisor,
        native_instruments::InstrumentDisplayState::DarkConfirmed,
        native_instruments::InstrumentDisplayState::BlankedConfirmed,
    );
    {
        let mut lifecycle = harness
            .supervisor
            .bench
            .lifecycle
            .lock()
            .expect("camera configuration supervisor test operation");
        let BenchLifecycle::Active { last_failure, .. } = &mut *lifecycle else {
            panic!("active bench lifecycle");
        };
        *last_failure = Some("bench stage command failed".to_owned());
    }
    let failed = harness.supervisor.bench_state();
    match failed.wavegen_display {
        native_instruments::InstrumentDisplayState::Failed { message } => {
            assert_eq!(message, "bench stage command failed");
        }
        other => panic!("expected wavegen Failed, got {other:?}"),
    }
    match failed.scope_display {
        native_instruments::InstrumentDisplayState::Failed { message } => {
            assert_eq!(message, "bench stage command failed");
        }
        other => panic!("expected scope Failed, got {other:?}"),
    }
    harness.supervisor.set_bench_displays_required(true);
    let recovered = harness.supervisor.bench_state();
    assert_eq!(
        recovered.wavegen_display,
        native_instruments::InstrumentDisplayState::DarkConfirmed
    );
    assert_eq!(
        recovered.scope_display,
        native_instruments::InstrumentDisplayState::BlankedConfirmed
    );
}

#[test]
fn prepared_start_result_rejects_cancelled_or_failed_terminals() {
    assert!(prepared_start_result(RecordingPreparationSnapshot::Idle).is_ok());
    assert!(
        prepared_start_result(RecordingPreparationSnapshot::ArmingBench {
            destination: "trial.mcap".to_owned(),
            targets: native_instruments::BenchInstrumentTargets::Both,
            preset_summary: "preset".to_owned(),
        })
        .is_ok()
    );
    for (snapshot, message) in [
        (
            RecordingPreparationSnapshot::Failed {
                stage: RecordingPreparationStage::CalibratingHotPixels,
                message: "calibration failed".to_owned(),
            },
            "calibration failed",
        ),
        (
            RecordingPreparationSnapshot::Cancelled {
                stage: RecordingPreparationStage::CalibratingHotPixels,
                message: "cancelled during calibration".to_owned(),
            },
            "cancelled during calibration",
        ),
        (
            RecordingPreparationSnapshot::Cancelled {
                stage: RecordingPreparationStage::DarkeningDisplays,
                message: "cancelled during darkening".to_owned(),
            },
            "cancelled during darkening",
        ),
        (
            RecordingPreparationSnapshot::Cancelled {
                stage: RecordingPreparationStage::ArmingBench,
                message: "cancelled during arming".to_owned(),
            },
            "cancelled during arming",
        ),
    ] {
        assert_eq!(prepared_start_result(snapshot), Err(message.to_owned()));
    }
}

#[test]
fn reconcile_displays_off_requests_fresh_generation_even_when_dark_confirmed() {
    let harness = CalibratedRecordingHarness::new();
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(StatefulWavegenLink::new(Arc::clone(
            &wavegen_writes,
        )))),
        Some(Box::new(StatefulScopeLink::new(Arc::clone(&scope_writes)))),
    );
    install_test_bench_standby(&harness.supervisor, instruments, updates);
    harness.supervisor.set_bench_displays_required(true);
    let first = wait_for_confirmed_display_generation(&harness.supervisor, 1);
    let generation_before = first.display_generation;
    harness.supervisor.set_bench_displays_required(true);
    let refreshed =
        wait_for_confirmed_display_generation(&harness.supervisor, generation_before + 1);
    assert!(
        refreshed.display_generation > generation_before,
        "reconcile must dispatch fresh hardware verification instead of trusting cached dark state"
    );
}

#[test]
fn auto_setup_already_satisfied_requests_fresh_display_verification_without_restaging() {
    let harness = CalibratedRecordingHarness::new();
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let preset = native_instruments::BenchPreset::default();
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(StatefulWavegenLink::new(Arc::clone(
            &wavegen_writes,
        )))),
        Some(Box::new(StatefulScopeLink::new(Arc::clone(&scope_writes)))),
    );
    install_test_bench_standby(&harness.supervisor, instruments, updates);
    harness.supervisor.set_bench_displays_required(true);
    let initial = wait_for_confirmed_display_generation(&harness.supervisor, 1);
    harness
        .supervisor
        .set_bench_auto_setup(native_instruments::BenchInstrumentTargets::Both, preset);
    let after_first =
        wait_for_confirmed_display_generation(&harness.supervisor, initial.display_generation + 1);
    let setup_generation = after_first.setup_generation;
    assert!(setup_generation >= 1);
    harness
        .supervisor
        .set_bench_auto_setup(native_instruments::BenchInstrumentTargets::Both, preset);
    let after_second = wait_for_confirmed_display_generation(
        &harness.supervisor,
        after_first.display_generation + 1,
    );
    assert_eq!(after_second.setup_generation, setup_generation);
    assert!(after_second.display_generation > after_first.display_generation);
}

#[test]
fn prepared_recording_darkening_entry_requests_fresh_display_verification_when_already_dark() {
    let harness = CalibratedRecordingHarness::new();
    let wavegen_writes = Arc::new(Mutex::new(Vec::new()));
    let scope_writes = Arc::new(Mutex::new(Vec::new()));
    let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
        Some(Box::new(StatefulWavegenLink::new(Arc::clone(
            &wavegen_writes,
        )))),
        Some(Box::new(StatefulScopeLink::new(Arc::clone(&scope_writes)))),
    );
    install_test_bench_standby(&harness.supervisor, instruments, updates);
    harness.supervisor.set_bench_displays_required(true);
    let before = wait_for_confirmed_display_generation(&harness.supervisor, 1);
    let wavegen_writes_before = wavegen_writes
        .lock()
        .expect("camera configuration supervisor test operation")
        .len();
    let scope_writes_before = scope_writes
        .lock()
        .expect("camera configuration supervisor test operation")
        .len();
    let plan = RecordingPreparationPlan {
        calibrate_hot_pixels: false,
        darken_displays: true,
        instrument_targets: native_instruments::BenchInstrumentTargets::None,
        preset: native_instruments::BenchPreset::default(),
    };
    harness
        .supervisor
        .start_prepared_recording(preparation_context(&harness, "fresh-dark.mcap"), plan)
        .expect("prepared recording darkening entry");
    let settled = wait_for_preparation_settled(&harness.supervisor);
    assert_eq!(settled, RecordingPreparationSnapshot::Idle);
    assert!(matches!(
        harness.receiver.try_recv(),
        Ok(Control::StartRecording(_))
    ));
    let after =
        wait_for_confirmed_display_generation(&harness.supervisor, before.display_generation + 1);
    assert!(after.display_generation > before.display_generation);
    assert_eq!(
        wavegen_writes
            .lock()
            .expect("camera configuration supervisor test operation")
            .len(),
        wavegen_writes_before,
        "fresh idempotent display verification must not write redundant display commands"
    );
    assert_eq!(
        scope_writes
            .lock()
            .expect("camera configuration supervisor test operation")
            .len(),
        scope_writes_before,
        "fresh idempotent display verification must not write redundant display commands"
    );
}

#[test]
fn calibrated_recording_request_transitions_reuse_the_phase_owned_mask() {
    let mut state = CalibratedRecordingState::preserve(calibrated_recording_plan());
    let mask = calibrated_recording_mask();
    state
        .begin_baseline(7, Instant::now())
        .expect("camera configuration supervisor test operation");
    state
        .submit_mask_apply(CalibratedRequest::new(51, 2), mask.clone())
        .expect("camera configuration supervisor test operation");
    assert_eq!(state.stage(), CalibratedRecordingStage::Apply);
    assert_eq!(state.mask(), Some(&mask));
    state
        .submit_reopen(CalibratedRequest::new(51, 3))
        .expect("camera configuration supervisor test operation");
    assert_eq!(state.stage(), CalibratedRecordingStage::Reopen);
    assert_eq!(state.mask(), Some(&mask));
    state
        .begin_verification(8, Instant::now())
        .expect("camera configuration supervisor test operation");
    assert_eq!(state.mask(), Some(&mask));
    state
        .begin_recording_start()
        .expect("camera configuration supervisor test operation");
    assert_eq!(state.mask(), Some(&mask));
    state
        .complete_recording_start()
        .expect("camera configuration supervisor test operation");
    assert_eq!(state.stage(), CalibratedRecordingStage::Completed);
    assert_eq!(state.mask(), Some(&mask));
}

#[test]
fn advance_slot_rejects_reentry_until_the_guard_restores_ready_state() {
    let slot = Mutex::new(AdvanceSlot::Ready(RecordingPreparation::Idle));
    assert!(
        slot.lock()
            .expect("camera configuration supervisor test operation")
            .begin_advance()
    );
    assert!(
        !slot
            .lock()
            .expect("camera configuration supervisor test operation")
            .begin_advance()
    );
    assert!(matches!(
        &*slot
            .lock()
            .expect("camera configuration supervisor test operation"),
        AdvanceSlot::Advancing(_)
    ));
    drop(AdvanceGuard(&slot));
    assert!(matches!(
        &*slot
            .lock()
            .expect("camera configuration supervisor test operation"),
        AdvanceSlot::Ready(_)
    ));
}

#[test]
fn supervisor_with_bench_state_uses_the_injected_persistence_without_reading_the_path() {
    let path = std::env::temp_dir().join("prophesee-injected-bench-state-not-read");
    let supervisor = Supervisor::with_bench_state(path, PersistedCapture::Empty);
    assert!(matches!(
        &*supervisor
            .bench
            .lifecycle
            .lock()
            .expect("camera configuration supervisor test operation"),
        BenchLifecycle::Stopped {
            persisted: PersistedCapture::Empty,
            ..
        }
    ));
    assert_eq!(
        supervisor.bench_state().captured,
        native_instruments::CapturedDisplaySettings::default()
    );
}
