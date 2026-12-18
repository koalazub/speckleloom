use std::collections::BTreeSet;

use capture_protocol_core::{
    HotPixelBaselineReport, HotPixelCandidateReport, HotPixelProfileState, Source,
    configuration::{
        self as protocol_configuration, BiasField, ConfigurationState, DeviceSensorConfiguration,
        Evk4DeviceCapabilities, RateLimiter, VisualizationSettings,
    },
    wire,
};
use native_stream_types::{
    EVK4_HOT_PIXEL_PROFILE, EVK4_PIXEL_MASK_PROFILE, HotPixelProfile, PixelMaskProfile,
};

use super::*;
use crate::rune_app::state::AppState;

type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

fn required<T>(value: Option<T>, context: &str) -> TestResult<T> {
    match value {
        Some(value) => Ok(value),
        None => Err(format!("{context}: missing").into()),
    }
}

fn expect_error<T>(
    result: Result<T, DeviceControlsError>,
    context: &str,
) -> TestResult<DeviceControlsError> {
    match result {
        Ok(_) => Err(format!("{context}: expected an error").into()),
        Err(error) => Ok(error),
    }
}

fn capabilities() -> TestResult<Evk4DeviceCapabilities> {
    Ok(protocol_configuration::evk4_device_capabilities(
        "0.17.0", None,
    )?)
}

fn documented_capabilities() -> TestResult<Evk4DeviceCapabilities> {
    let mut caps = capabilities()?;
    let descriptor = required(
        caps.attributes
            .iter_mut()
            .find(|attribute| attribute.id == wire::AttributeId::BiasFo),
        "feedback bias descriptor",
    )?;
    descriptor.bounds.knowledge = wire::ConstraintKnowledge::Known;
    descriptor.bounds.minimum = Some(protocol_configuration::CapabilityValue::Int16(0));
    descriptor.bounds.maximum = Some(protocol_configuration::CapabilityValue::Int16(100));
    descriptor.bounds.provenance = wire::ConstraintProvenance::DriverDocumentation;
    descriptor.bounds.minimum_provenance = wire::ConstraintProvenance::DriverDocumentation;
    descriptor.bounds.maximum_provenance = wire::ConstraintProvenance::DriverDocumentation;
    Ok(caps)
}

fn configuration_state(
    generation: u64,
    request_id: u64,
    acknowledged_request_id: u64,
    apply_status: wire::ApplyStatus,
) -> ConfigurationState {
    ConfigurationState {
        session_generation: generation,
        request_id,
        requested: DeviceSensorConfiguration::default(),
        current: None,
        current_origin: wire::ValueOrigin::Unknown,
        applied: None,
        applied_origin: wire::ValueOrigin::Unknown,
        apply_status,
        readback_mode: wire::ReadbackMode::Unavailable,
        acknowledged_request_id,
        transport: protocol_configuration::TransportOptions::default(),
        visualization: VisualizationSettings::default(),
        recording: protocol_configuration::RecordingState::default(),
        error: None,
    }
}

fn shadow_state(
    generation: u64,
    request_id: u64,
    acknowledged_request_id: u64,
    apply_status: wire::ApplyStatus,
    configuration: &DeviceSensorConfiguration,
) -> ConfigurationState {
    let mut state = configuration_state(
        generation,
        request_id,
        acknowledged_request_id,
        apply_status,
    );
    state.requested = configuration.clone();
    state.current = Some(configuration.clone());
    state.current_origin = wire::ValueOrigin::ApplicationShadow;
    state.applied = Some(configuration.clone());
    state.applied_origin = wire::ValueOrigin::ApplicationShadow;
    state.readback_mode = wire::ReadbackMode::ApplicationShadow;
    state
}

fn live_observation(
    state: ConfigurationState,
    caps: Option<Evk4DeviceCapabilities>,
) -> DeviceObservation {
    DeviceObservation {
        source: Some(Source::Camera),
        phase: RunPhase::Running,
        camera_ready: true,
        recording_phase: Some(wire::RecordingPhase::Idle),
        configuration_state: Some(state),
        device_capabilities: caps,
        ..DeviceObservation::default()
    }
}

fn prepared_state() -> TestResult<DeviceControlsState> {
    let original = DeviceSensorConfiguration::default();
    let state = shadow_state(10, 1, 1, wire::ApplyStatus::AppliedUnverified, &original);
    let mut observation = live_observation(state, Some(capabilities()?));
    observation.acknowledged_configuration = Some(original);
    let mut controls = DeviceControlsState::default();
    controls.observe(observation);
    Ok(controls)
}

fn mask_text(words: usize) -> String {
    vec!["0"; words].join(",")
}

fn hot_pixel_candidate(x: u16, y: u16, event_count: u64, rate_hz: f64) -> HotPixelCandidateReport {
    HotPixelCandidateReport {
        x,
        y,
        event_count,
        rate_hz,
    }
}

fn hot_pixel_report(
    generation: u64,
    status: wire::HotPixelBaselineStatus,
    sampled_event_count: u64,
    median_rate_hz: f64,
    threshold_rate_hz: f64,
    candidates: Vec<HotPixelCandidateReport>,
    overflow_count: u32,
) -> HotPixelBaselineReport {
    HotPixelBaselineReport {
        status,
        generation,
        sensor_width: 1280,
        sensor_height: 720,
        start_sensor_time_us: 10,
        end_sensor_time_us: 10_000_010,
        window_duration_us: 10_000_000,
        sampled_event_count,
        median_rate_hz,
        threshold_rate_hz,
        candidate_count: u32::try_from(candidates.len()).unwrap_or(u32::MAX),
        overflow_count,
        candidates,
        profile: HotPixelProfileState::Active(EVK4_HOT_PIXEL_PROFILE),
        pixel_mask: vec![0; EVK4_PIXEL_MASK_PROFILE.word_count],
    }
}

fn hot_pixel_observation(
    report: HotPixelBaselineReport,
    requested_generation: u64,
) -> TestResult<DeviceObservation> {
    let original = DeviceSensorConfiguration::default();
    let state = shadow_state(51, 1, 1, wire::ApplyStatus::AppliedUnverified, &original);
    let mut observation = live_observation(state, Some(capabilities()?));
    observation.acknowledged_configuration = Some(original);
    observation.hot_pixel.latest_report = Some(report.clone());
    observation.hot_pixel.requested_generation = requested_generation;
    observation.hot_pixel.lifecycle = HotPixelBaselineLifecycle::Completed { report };
    Ok(observation)
}

#[test]
fn bias_validation_threshold_raw_and_capability_locks() -> TestResult<()> {
    let original = DeviceSensorConfiguration::default();
    let state = shadow_state(7, 1, 1, wire::ApplyStatus::AppliedUnverified, &original);
    let observation = live_observation(state, Some(documented_capabilities()?));
    let mut controls = DeviceControlsState::default();
    controls.observe(observation);

    controls.edit_bias(BiasField::Fo, " 42 ")?;
    assert_eq!(
        controls
            .configuration
            .configuration()
            .map(|configuration| configuration.biases.fo),
        Some(42)
    );
    assert!(controls.configuration.dirty());

    let out_of_range = expect_error(controls.edit_bias(BiasField::Fo, "101"), "bounds")?;
    assert!(matches!(
        out_of_range,
        DeviceControlsError::BiasValueOutOfRange {
            field: BiasField::Fo,
            minimum: 0,
            maximum: 100,
            actual: 101
        }
    ));

    let negative = expect_error(controls.edit_bias(BiasField::Fo, "-1"), "negative")?;
    assert!(matches!(
        negative,
        DeviceControlsError::RawBiasRegisterOutOfBounds
    ));

    let parse = expect_error(controls.edit_bias(BiasField::Fo, "1.5"), "parse")?;
    assert!(matches!(
        parse,
        DeviceControlsError::InvalidBiasValue {
            field: BiasField::Fo,
            ..
        }
    ));
    assert!(std::error::Error::source(&parse).is_some());

    let unqualified = expect_error(controls.edit_bias(BiasField::Pr, "10"), "pr")?;
    assert!(matches!(
        unqualified,
        DeviceControlsError::BiasUnqualified {
            field: BiasField::Pr
        }
    ));

    let shared = expect_error(controls.edit_bias(BiasField::Diff, "10"), "diff")?;
    assert!(matches!(
        shared,
        DeviceControlsError::BiasSharedReference {
            field: BiasField::Diff
        }
    ));

    let mut undocumented_controls = prepared_state()?;
    let unavailable = expect_error(
        undocumented_controls.edit_bias(BiasField::Hpf, "10"),
        "undocumented",
    )?;
    assert!(matches!(
        unavailable,
        DeviceControlsError::BiasBoundsUnavailable {
            field: BiasField::Hpf
        }
    ));

    let mut raw_controls = prepared_state()?;
    let raw_required = expect_error(
        raw_controls.edit_raw_threshold(BiasField::DiffOn, "77"),
        "raw opt-in",
    )?;
    assert!(matches!(
        raw_required,
        DeviceControlsError::ExpertRawEntryRequired
    ));
    raw_controls.set_expert_raw_thresholds(true);
    raw_controls.edit_raw_threshold(BiasField::DiffOn, "0")?;
    raw_controls.edit_raw_threshold(BiasField::DiffOff, "255")?;
    let draft = required(raw_controls.configuration.configuration(), "draft")?;
    assert_eq!(draft.biases.diff_on, 0);
    assert_eq!(draft.biases.diff_off, 255);

    let raw_high = expect_error(
        raw_controls.edit_raw_threshold(BiasField::DiffOn, "256"),
        "raw high",
    )?;
    assert!(matches!(
        raw_high,
        DeviceControlsError::RawThresholdRegisterOutOfRange
    ));
    let raw_low = expect_error(
        raw_controls.edit_raw_threshold(BiasField::DiffOn, "-1"),
        "raw low",
    )?;
    assert!(matches!(
        raw_low,
        DeviceControlsError::RawThresholdRegisterOutOfRange
    ));
    let raw_parse = expect_error(
        raw_controls.edit_raw_threshold(BiasField::DiffOn, "1.5"),
        "raw parse",
    )?;
    assert!(matches!(
        raw_parse,
        DeviceControlsError::RawThresholdParse { .. }
    ));
    assert!(std::error::Error::source(&raw_parse).is_some());
    let raw_wrong_field = expect_error(
        raw_controls.edit_raw_threshold(BiasField::Diff, "7"),
        "raw wrong field",
    )?;
    assert!(matches!(
        raw_wrong_field,
        DeviceControlsError::ExpertRawThresholdFieldOnly
    ));

    let mut wrong_driver = raw_controls.observation.clone();
    let mut other_caps = capabilities()?;
    other_caps.driver_version = "0.18.2".into();
    wrong_driver.device_capabilities = Some(other_caps);
    raw_controls.observe(wrong_driver);
    let no_descriptor = expect_error(
        raw_controls.edit_raw_threshold(BiasField::DiffOn, "7"),
        "wrong driver",
    )?;
    assert!(matches!(
        no_descriptor,
        DeviceControlsError::RawThresholdDescriptorUnavailable {
            field: BiasField::DiffOn
        }
    ));

    let mut recording = raw_controls.observation.clone();
    recording.recording_phase = Some(wire::RecordingPhase::Recording);
    raw_controls.observe(recording);
    let locked = expect_error(
        raw_controls.edit_raw_threshold(BiasField::DiffOn, "7"),
        "recording lock",
    )?;
    assert!(matches!(
        locked,
        DeviceControlsError::SensorWritesLocked {
            reason: WriteLockReason::RecordingActive
        }
    ));
    Ok(())
}

#[test]
fn mask_editing_validation_copy_and_editor_commit() -> TestResult<()> {
    let mut controls = prepared_state()?;
    let x_words = mask_length(EditTarget::XMask);
    let y_words = mask_length(EditTarget::YMask);
    let pixel_words = mask_length(EditTarget::PixelMask);
    assert_eq!((x_words, y_words, pixel_words), (20, 12, 21));

    controls.edit_mask(MaskKind::X, &mask_text(x_words))?;
    controls.edit_mask(MaskKind::Y, &mask_text(y_words))?;
    controls.edit_mask(MaskKind::Pixel, &mask_text(pixel_words))?;

    let short = expect_error(controls.edit_mask(MaskKind::X, "0,0"), "short mask")?;
    assert!(matches!(
        short,
        DeviceControlsError::MaskWordCountMismatch {
            expected: 20,
            received: 2
        }
    ));
    let bad_word = expect_error(controls.edit_mask(MaskKind::Y, "bad"), "bad word")?;
    assert!(matches!(
        bad_word,
        DeviceControlsError::MaskWordParse { .. }
    ));
    assert!(std::error::Error::source(&bad_word).is_some());
    let too_long = expect_error(
        controls.edit_mask(MaskKind::Pixel, &"1".repeat(513)),
        "too long",
    )?;
    assert!(matches!(too_long, DeviceControlsError::MaskEditorTooLong));

    controls.copy_mask(MaskKind::Pixel)?;
    let copied = required(controls.last_copied.as_deref(), "copied mask")?;
    assert_eq!(copied.split(',').count(), pixel_words);
    assert!(matches!(
        controls.queued_commands().back(),
        Some(DeviceControlsCommand::CopyText { label, .. }) if label.as_str() == "Pixel mask"
    ));

    controls.begin_edit(EditTarget::XMask)?;
    assert!(controls.editor.is_open());
    controls.set_editor_text("1")?;
    let commit_error = expect_error(controls.commit_edit(), "editor commit")?;
    assert!(matches!(
        commit_error,
        DeviceControlsError::MaskWordCountMismatch { expected: 20, .. }
    ));
    assert!(controls.editor.is_open());
    let buffer = required(controls.editor.buffer(), "editor buffer")?;
    assert_eq!(buffer, "1");
    controls.cancel_edit();
    assert!(!controls.editor.is_open());

    controls.set_expert_raw_thresholds(true);
    controls.begin_edit(EditTarget::Bias(BiasField::DiffOn))?;
    assert!(controls.editor.is_expert_raw_threshold());
    controls.set_editor_text("77")?;
    controls.commit_edit()?;
    assert!(!controls.editor.is_open());
    assert_eq!(
        controls
            .configuration
            .configuration()
            .map(|configuration| configuration.biases.diff_on),
        Some(77)
    );
    Ok(())
}

#[test]
fn write_gating_and_recording_locks_are_typed() -> TestResult<()> {
    let mut observation = DeviceObservation::default();
    assert_eq!(
        observation.write_access(),
        WriteAccess::Locked(WriteLockReason::NoCameraPreview)
    );
    observation.source = Some(Source::Replay);
    assert_eq!(
        observation.sensor_write_lock_reason(),
        Some(WriteLockReason::ReplaySource)
    );
    observation.source = Some(Source::Synthetic);
    assert_eq!(
        observation.sensor_write_lock_reason(),
        Some(WriteLockReason::SyntheticSource)
    );
    observation.source = Some(Source::Camera);
    observation.phase = RunPhase::Starting;
    assert_eq!(
        observation.sensor_write_lock_reason(),
        Some(WriteLockReason::CameraConnecting)
    );
    observation.phase = RunPhase::Running;
    observation.camera_ready = true;
    observation.recording_phase = Some(wire::RecordingPhase::Recording);
    assert_eq!(
        observation.sensor_write_lock_reason(),
        Some(WriteLockReason::RecordingActive)
    );
    assert!(!writes_allowed(&observation));
    observation.recording_phase = Some(wire::RecordingPhase::Idle);
    assert!(writes_allowed(&observation));
    observation.pending_camera_reopen = true;
    assert_eq!(
        observation.sensor_write_lock_reason(),
        Some(WriteLockReason::CameraReconnecting)
    );
    observation.pending_camera_reopen = false;
    observation.hot_pixel.lifecycle = HotPixelBaselineLifecycle::Running {
        generation: 4,
        stop_requested: false,
    };
    assert_eq!(
        observation.sensor_write_lock_reason(),
        Some(WriteLockReason::HotPixelMeasuring)
    );

    let mut controls = prepared_state()?;
    let mut recording = controls.observation.clone();
    recording.recording_phase = Some(wire::RecordingPhase::Recording);
    controls.observe(recording);
    let apply_error = expect_error(controls.apply(), "locked apply")?;
    assert!(matches!(
        apply_error,
        DeviceControlsError::CameraSensorWritesUnavailable {
            reason: WriteLockReason::RecordingActive
        }
    ));
    let revert_error = expect_error(controls.revert(), "locked revert")?;
    assert!(matches!(
        revert_error,
        DeviceControlsError::SensorWritesLocked {
            reason: WriteLockReason::RecordingActive
        }
    ));
    Ok(())
}

#[test]
fn apply_request_generation_fencing_and_provenance() -> TestResult<()> {
    let original = DeviceSensorConfiguration::default();
    let shadow = shadow_state(10, 1, 1, wire::ApplyStatus::AppliedUnverified, &original);
    let mut observation = live_observation(shadow, Some(capabilities()?));
    observation.acknowledged_configuration = Some(original.clone());
    let mut controls = DeviceControlsState::default();
    controls.observe(observation.clone());

    assert_eq!(controls.configuration.generation(), Some(10));
    let provenance = controls.configuration.provenance().clone();
    assert_eq!(provenance.requested, Some(original.clone()));
    assert_eq!(provenance.shadow, Some(original.clone()));
    assert_eq!(provenance.driver_returned, None);
    assert_eq!(provenance.readback, None);
    assert_eq!(provenance.provenance(), ReadbackProvenance::RequestedShadow);
    assert_eq!(provenance.readback_label(), "Application shadow");

    controls.set_expert_raw_thresholds(true);
    controls.edit_raw_threshold(BiasField::DiffOn, "77")?;

    let expected = controls.apply()?;
    assert_eq!(expected, ConfigurationRequest::new(10, 2));
    let command = required(
        controls.take_pending_commands().into_iter().next(),
        "apply command",
    )?;
    let DeviceControlsCommand::SubmitConfiguration(submission) = command else {
        return Err("expected configuration submission".into());
    };
    assert_eq!(submission.expected, ConfigurationRequest::new(10, 2));
    assert_eq!(submission.kind, ConfigurationSubmissionKind::LiveSensor);
    assert_eq!(submission.state.requested.biases.diff_on, 77);
    assert_eq!(submission.state.requested.clock, wire::ClockValue::Internal);
    assert!(submission.state.requested.enable_external_trigger);
    assert_eq!(submission.state.requested.rate_limiter, None);
    assert_eq!(
        controls.configuration.pending_request(),
        Some(ConfigurationRequest::new(10, 2))
    );

    let mut stale_generation = observation.clone();
    let mut stale_state = shadow_state(9, 5, 5, wire::ApplyStatus::AppliedUnverified, &original);
    stale_state.requested.mask_intersection_only = true;
    stale_generation.configuration_state = Some(stale_state);
    controls.observe(stale_generation);
    assert_eq!(controls.configuration.generation(), Some(10));
    assert_eq!(
        controls.configuration.pending_request(),
        Some(ConfigurationRequest::new(10, 2))
    );

    let mut stale_ack = observation.clone();
    let mut stale_ack_state = shadow_state(
        10,
        4,
        4,
        wire::ApplyStatus::AppliedUnverified,
        &DeviceSensorConfiguration {
            enable_output: false,
            ..DeviceSensorConfiguration::default()
        },
    );
    stale_ack_state.requested.biases.diff_on = 5;
    stale_ack.configuration_state = Some(stale_ack_state);
    stale_ack.pending_configuration_request = Some(ConfigurationRequest::new(10, 2));
    controls.observe(stale_ack);
    assert_eq!(
        controls.configuration.pending_request(),
        Some(ConfigurationRequest::new(10, 2))
    );
    assert_eq!(controls.configuration.applied(), Some(&original));
    assert_eq!(
        controls
            .configuration
            .configuration()
            .map(|configuration| configuration.biases.diff_on),
        Some(77)
    );

    let mut returned_config = original.clone();
    returned_config.biases.diff_on = 77;
    let mut returned_state = configuration_state(10, 2, 1, wire::ApplyStatus::DriverCallReturned);
    returned_state.requested = returned_config.clone();
    returned_state.current = Some(original.clone());
    returned_state.current_origin = wire::ValueOrigin::ApplicationShadow;
    returned_state.applied = Some(original.clone());
    returned_state.applied_origin = wire::ValueOrigin::ApplicationShadow;
    returned_state.readback_mode = wire::ReadbackMode::ApplicationShadow;
    let mut returned = live_observation(returned_state, Some(capabilities()?));
    returned.acknowledged_configuration = Some(original.clone());
    controls.observe(returned);
    assert_eq!(
        controls.configuration.submitted_request(),
        Some(ConfigurationRequest::new(10, 2))
    );
    assert_eq!(controls.configuration.applied(), Some(&original));
    let returned_provenance = controls.configuration.provenance();
    assert_eq!(
        returned_provenance.driver_returned,
        Some(returned_config.clone())
    );
    assert_eq!(returned_provenance.readback, None);
    assert_eq!(
        returned_provenance.provenance(),
        ReadbackProvenance::DriverReturned
    );

    let mut applied_config = original.clone();
    applied_config.biases.diff_on = 77;
    let mut applied_state = shadow_state(
        10,
        2,
        2,
        wire::ApplyStatus::AppliedUnverified,
        &applied_config,
    );
    applied_state.requested = applied_config.clone();
    let mut applied_observation = live_observation(applied_state, Some(capabilities()?));
    applied_observation.acknowledged_configuration = Some(applied_config.clone());
    controls.observe(applied_observation);
    assert_eq!(controls.configuration.applied(), Some(&applied_config));
    assert_eq!(
        controls
            .configuration
            .configuration()
            .map(|configuration| configuration.biases.diff_on),
        Some(77)
    );
    assert!(!controls.configuration.dirty());
    assert_eq!(controls.configuration.submitted_request(), None);
    assert_eq!(controls.configuration.provenance().readback, None);

    let mut readback_state = shadow_state(
        10,
        3,
        3,
        wire::ApplyStatus::VerifiedReadback,
        &applied_config,
    );
    readback_state.applied_origin = wire::ValueOrigin::DeviceReadback;
    readback_state.current_origin = wire::ValueOrigin::DeviceReadback;
    readback_state.readback_mode = wire::ReadbackMode::DeviceReadback;
    let mut readback_observation = live_observation(readback_state, Some(capabilities()?));
    readback_observation.acknowledged_configuration = Some(applied_config.clone());
    controls.observe(readback_observation);
    let readback_provenance = controls.configuration.provenance();
    assert_eq!(readback_provenance.readback, Some(applied_config));
    assert_eq!(
        readback_provenance.provenance(),
        ReadbackProvenance::DeviceReadback
    );
    assert_eq!(readback_provenance.readback_label(), "Device readback");
    Ok(())
}

#[test]
fn failure_interrupts_retry_and_revert_preserve_acknowledged_baseline() -> TestResult<()> {
    let original = DeviceSensorConfiguration::default();
    let mut controls = prepared_state()?;
    controls.set_expert_raw_thresholds(true);
    controls.edit_raw_threshold(BiasField::DiffOn, "77")?;
    let expected = controls.apply()?;
    assert_eq!(expected, ConfigurationRequest::new(10, 2));

    let mut failed_state = configuration_state(10, 2, 1, wire::ApplyStatus::Rejected);
    failed_state.requested.biases.diff_on = 77;
    failed_state.error = Some("driver rejected request".into());
    let mut failed_observation = live_observation(failed_state, Some(capabilities()?));
    failed_observation.configuration_error = Some("driver rejected request".into());
    failed_observation.acknowledged_configuration = Some(original.clone());
    controls.observe(failed_observation);
    assert_eq!(controls.configuration.pending_request(), None);
    assert_eq!(controls.configuration.submitted_request(), None);
    assert_eq!(controls.configuration.applied(), Some(&original));
    assert_eq!(
        controls
            .configuration
            .configuration()
            .map(|configuration| configuration.biases.diff_on),
        Some(77)
    );
    assert!(controls.configuration.error().is_some());

    controls.revert()?;
    assert_eq!(controls.configuration.configuration(), Some(&original));
    assert!(!controls.configuration.dirty());
    controls.edit_raw_threshold(BiasField::DiffOn, "77")?;
    let retry = controls.apply()?;
    assert_eq!(retry, ConfigurationRequest::new(10, 3));
    controls.expire_configuration_request(ConfigurationRequest::new(10, 3), "deadline".into())?;
    assert_eq!(
        controls.configuration.failed_request(),
        Some(ConfigurationRequest::new(10, 3))
    );
    let after_timeout = controls.apply()?;
    assert_eq!(after_timeout, ConfigurationRequest::new(10, 4));
    let mut late_state = shadow_state(
        10,
        3,
        3,
        wire::ApplyStatus::AppliedUnverified,
        &DeviceSensorConfiguration {
            enable_output: false,
            ..DeviceSensorConfiguration::default()
        },
    );
    late_state.requested.biases.diff_on = 5;
    let mut late = controls.observation.clone();
    late.configuration_state = Some(late_state);
    late.acknowledged_configuration = Some(DeviceSensorConfiguration {
        enable_output: false,
        ..DeviceSensorConfiguration::default()
    });
    controls.observe(late);
    assert_eq!(
        controls.configuration.pending_request(),
        Some(ConfigurationRequest::new(10, 4))
    );
    assert_eq!(
        controls.configuration.applied(),
        Some(&DeviceSensorConfiguration::default())
    );
    assert_eq!(
        controls
            .configuration
            .configuration()
            .map(|configuration| configuration.biases.diff_on),
        Some(77)
    );

    let mut pending = prepared_state()?;
    pending.toggle_enable_output()?;
    pending.apply()?;
    let mut disconnected = pending.observation.clone();
    disconnected.phase = RunPhase::Error;
    disconnected.configuration_state = None;
    disconnected.configuration_error = Some("camera disconnected".into());
    pending.observe(disconnected);
    assert_eq!(pending.configuration.pending_request(), None);
    assert_eq!(pending.configuration.submitted_request(), None);
    assert!(pending.configuration.error().is_some());
    assert_eq!(
        pending.configuration.applied(),
        Some(&DeviceSensorConfiguration::default())
    );
    Ok(())
}

#[test]
fn explicit_ack_reject_and_stale_response_actions_are_typed() -> TestResult<()> {
    let original = DeviceSensorConfiguration::default();
    let mut controls = prepared_state()?;
    controls.set_expert_raw_thresholds(true);
    controls.edit_raw_threshold(BiasField::DiffOn, "77")?;
    let request = controls.apply()?;
    assert_eq!(request, ConfigurationRequest::new(10, 2));
    let stale = expect_error(
        controls
            .acknowledge_configuration_request(ConfigurationRequest::new(10, 99), original.clone()),
        "stale ack",
    )?;
    assert!(matches!(
        stale,
        DeviceControlsError::StaleConfigurationRequest {
            active_request_id: 2,
            received_request_id: 99
        }
    ));
    let stale_generation = expect_error(
        controls
            .fail_configuration_request(ConfigurationRequest::new(9, 2), "stale generation".into()),
        "stale generation fail",
    )?;
    assert!(matches!(
        stale_generation,
        DeviceControlsError::ConfigurationGenerationStale { .. }
    ));
    let mut acknowledged = original.clone();
    acknowledged.biases.diff_on = 77;
    controls.acknowledge_configuration_request(request, acknowledged.clone())?;
    assert_eq!(controls.configuration.applied(), Some(&acknowledged));
    assert!(!controls.configuration.dirty());
    assert_eq!(
        controls
            .configuration
            .configuration()
            .map(|configuration| configuration.biases.diff_on),
        Some(77)
    );
    let none_active = expect_error(
        controls.acknowledge_configuration_request(request, acknowledged),
        "no active request",
    )?;
    assert!(matches!(
        none_active,
        DeviceControlsError::NoActiveConfigurationRequest
    ));

    let mut rejected = prepared_state()?;
    rejected.set_expert_raw_thresholds(true);
    rejected.edit_raw_threshold(BiasField::DiffOn, "88")?;
    let request = rejected.apply()?;
    assert_eq!(request, ConfigurationRequest::new(10, 2));
    rejected.reject_configuration_request(request, String::new())?;
    assert_eq!(rejected.configuration.failed_request(), Some(request));
    assert_eq!(rejected.configuration.applied(), Some(&original));
    assert_eq!(
        rejected
            .configuration
            .configuration()
            .map(|configuration| configuration.biases.diff_on),
        Some(88)
    );
    assert_eq!(
        rejected.message,
        "The camera rejected the configuration request."
    );
    let mut late = rejected.observation.clone();
    let mut late_state = shadow_state(10, 2, 2, wire::ApplyStatus::AppliedUnverified, &original);
    late_state.requested.biases.diff_on = 88;
    late.configuration_state = Some(late_state);
    late.acknowledged_configuration = Some(original);
    rejected.observe(late);
    assert_eq!(
        rejected.configuration.applied(),
        Some(&DeviceSensorConfiguration::default())
    );
    Ok(())
}

#[test]
fn open_time_settings_validation_apply_and_reconnect() -> TestResult<()> {
    let mut controls = prepared_state()?;
    assert!(matches!(
        expect_error(controls.edit_rate_period("0"), "period low")?,
        DeviceControlsError::ReferencePeriodOutOfRange
    ));
    assert!(matches!(
        expect_error(controls.edit_rate_period("201"), "period high")?,
        DeviceControlsError::ReferencePeriodOutOfRange
    ));
    let parse = expect_error(controls.edit_rate_period("abc"), "period parse")?;
    assert!(matches!(
        parse,
        DeviceControlsError::InvalidReferencePeriodText { .. }
    ));
    assert!(std::error::Error::source(&parse).is_some());
    controls.edit_rate_period("50")?;
    assert!(matches!(
        expect_error(controls.edit_rate_limit("4194304"), "limit high")?,
        DeviceControlsError::EventRateLimitOutOfRange
    ));
    controls.edit_rate_limit("4194303")?;
    let limiter = required(
        controls
            .configuration
            .configuration()
            .and_then(|configuration| configuration.rate_limiter.clone()),
        "rate limiter",
    )?;
    assert_eq!(
        limiter,
        RateLimiter {
            reference_period_us: 50,
            maximum_events_per_period: 4_194_303
        }
    );
    controls.disable_rate_limiter()?;
    assert_eq!(
        controls
            .configuration
            .configuration()
            .and_then(|configuration| configuration.rate_limiter.clone()),
        None
    );

    controls.set_clock(wire::ClockValue::External)?;
    controls.set_external_trigger(false)?;
    controls.edit_rate_period("33")?;
    assert!(matches!(
        expect_error(controls.apply(), "open-time live apply")?,
        DeviceControlsError::OpenTimeChangesRequireReconnect
    ));

    let mut live_change = prepared_state()?;
    live_change.set_clock(wire::ClockValue::External)?;
    live_change.toggle_enable_output()?;
    assert!(matches!(
        expect_error(live_change.apply_reopen(), "live first")?,
        DeviceControlsError::ApplyLiveSensorChangesFirst
    ));
    let request = live_change.apply()?;
    assert_eq!(request, ConfigurationRequest::new(10, 2));
    let command = required(
        live_change.take_pending_commands().into_iter().next(),
        "live command",
    )?;
    let DeviceControlsCommand::SubmitConfiguration(submission) = command else {
        return Err("expected configuration submission".into());
    };
    assert!(!submission.state.requested.enable_output);
    assert_eq!(submission.state.requested.clock, wire::ClockValue::Internal);
    assert!(submission.state.requested.enable_external_trigger);

    let applied = submission.state.requested.clone();
    let mut applied_state = shadow_state(10, 2, 2, wire::ApplyStatus::AppliedUnverified, &applied);
    applied_state.requested = applied.clone();
    let mut observation = live_observation(applied_state, Some(capabilities()?));
    observation.acknowledged_configuration = Some(applied);
    live_change.observe(observation);
    let reopen = live_change.apply_reopen()?;
    assert_eq!(reopen, ConfigurationRequest::new(10, 3));
    let command = required(
        live_change.take_pending_commands().into_iter().next(),
        "reopen command",
    )?;
    let DeviceControlsCommand::SubmitConfiguration(submission) = command else {
        return Err("expected configuration submission".into());
    };
    assert_eq!(submission.kind, ConfigurationSubmissionKind::ReopenCamera);
    assert_eq!(submission.state.requested.clock, wire::ClockValue::External);
    assert!(!submission.state.requested.enable_output);
    Ok(())
}

#[test]
fn display_mode_presets_apply_revert_and_provenance() -> TestResult<()> {
    let original = DeviceSensorConfiguration::default();
    let mut state = shadow_state(41, 1, 1, wire::ApplyStatus::AppliedUnverified, &original);
    state.visualization = VisualizationSettings::default();
    let mut observation = live_observation(state, Some(capabilities()?));
    observation.acknowledged_configuration = Some(original);
    let mut controls = DeviceControlsState::default();
    controls.observe(observation.clone());
    assert_eq!(
        controls
            .display
            .configuration()
            .map(|settings| settings.display_mode),
        Some(wire::DisplayMode::Manual)
    );
    assert!(matches!(
        expect_error(controls.apply_display(), "unchanged display")?,
        DeviceControlsError::NoDisplayChangesToApply
    ));

    controls.stage_display_mode(wire::DisplayMode::Automatic)?;
    controls.stage_display_preset(wire::DisplayPreset::Detail)?;
    let draft = required(controls.display.configuration(), "display draft")?;
    assert_eq!(draft.display_mode, wire::DisplayMode::Automatic);
    assert_eq!(draft.display_preset, wire::DisplayPreset::Detail);
    assert_eq!(draft.accumulation_ms, 25);
    let expected = controls.apply_display()?;
    assert_eq!(expected, ConfigurationRequest::new(41, 2));
    let command = required(
        controls.take_pending_commands().into_iter().next(),
        "display command",
    )?;
    let DeviceControlsCommand::SubmitConfiguration(submission) = command else {
        return Err("expected configuration submission".into());
    };
    assert_eq!(submission.kind, ConfigurationSubmissionKind::Display);
    assert_eq!(
        submission.state.visualization.display_preset,
        wire::DisplayPreset::Detail
    );
    assert!(matches!(
        expect_error(controls.revert_display(), "pending display")?,
        DeviceControlsError::DisplaySubmissionPending
    ));

    let mut returned_state = observation.configuration_state.clone().ok_or("state")?;
    returned_state.request_id = 2;
    returned_state.visualization = submission.state.visualization.clone();
    returned_state.apply_status = wire::ApplyStatus::DriverCallReturned;
    observation.configuration_state = Some(returned_state);
    controls.observe(observation.clone());
    assert_eq!(
        controls.display.submitted_request(),
        Some(ConfigurationRequest::new(41, 2))
    );
    assert_eq!(
        controls
            .display
            .applied()
            .map(|settings| settings.display_preset),
        Some(wire::DisplayPreset::Balanced)
    );

    let mut completed_state = observation.configuration_state.clone().ok_or("state")?;
    completed_state.acknowledged_request_id = 2;
    completed_state.apply_status = wire::ApplyStatus::AppliedUnverified;
    observation.configuration_state = Some(completed_state);
    controls.observe(observation);
    assert_eq!(
        controls
            .display
            .applied()
            .map(|settings| settings.display_preset),
        Some(wire::DisplayPreset::Detail)
    );
    assert!(!controls.display.dirty());

    controls.stage_display_mode(wire::DisplayMode::Manual)?;
    controls.revert_display()?;
    assert_eq!(
        controls
            .display
            .configuration()
            .map(|settings| settings.display_mode),
        Some(wire::DisplayMode::Automatic)
    );
    let mut no_source = live_observation(
        configuration_state(41, 1, 1, wire::ApplyStatus::AppliedUnverified),
        Some(capabilities()?),
    );
    no_source.source = None;
    no_source.phase = RunPhase::Idle;
    let mut controls = DeviceControlsState::default();
    controls.observe(no_source);
    assert!(matches!(
        expect_error(
            controls.stage_display_mode(wire::DisplayMode::Automatic),
            "no source"
        )?,
        DeviceControlsError::DisplayRequiresActiveSource
    ));
    Ok(())
}

#[test]
fn hot_pixel_check_selection_review_and_apply_gating() -> TestResult<()> {
    let candidate = hot_pixel_candidate(1167, 601, 900_000, 90_000.0);
    let report = hot_pixel_report(
        7,
        wire::HotPixelBaselineStatus::Completed,
        1_000_000,
        2.5,
        250.0,
        vec![candidate.clone()],
        0,
    );
    let observation = hot_pixel_observation(report.clone(), 7)?;
    let mut controls = DeviceControlsState::default();
    controls.observe(observation);

    let assessment = hot_pixel_report_assessment(Some(&report), 7);
    assert!(assessment.is_selectable());
    assert!(matches!(
        controls.hot_pixel_apply_blocker(),
        Some(HotPixelApplyBlocker::NoSelection)
    ));
    assert!(matches!(
        expect_error(controls.toggle_hot_pixel_review(), "review no selection")?,
        DeviceControlsError::HotPixelApplyBlocked {
            blocker: HotPixelApplyBlocker::NoSelection
        }
    ));
    assert!(controls.toggle_hot_pixel_candidate(1167, 601)?);
    assert_eq!(controls.hot_pixel.selection.len(), 1);
    assert_eq!(controls.hot_pixel.review, HotPixelReview::Pending);
    assert!(matches!(
        controls.hot_pixel_apply_blocker(),
        Some(HotPixelApplyBlocker::ReviewRequired)
    ));
    controls.toggle_hot_pixel_review()?;
    assert_eq!(controls.hot_pixel.review, HotPixelReview::Confirmed);
    assert!(controls.hot_pixel_apply_blocker().is_none());
    let request = controls.apply_hot_pixel_mask()?;
    assert_eq!(request, ConfigurationRequest::new(51, 2));
    assert_eq!(controls.hot_pixel.review, HotPixelReview::Pending);
    let command = required(
        controls.take_pending_commands().into_iter().next(),
        "mask command",
    )?;
    let DeviceControlsCommand::SubmitConfiguration(submission) = command else {
        return Err("expected configuration submission".into());
    };
    let ConfigurationSubmissionKind::HotPixelMask(application) = submission.kind else {
        return Err("expected hot-pixel mask submission".into());
    };
    assert_eq!(application.pre_mask_report.generation, 7);
    assert_eq!(
        application.selected_slots,
        vec![HotPixelCalibrationSlot {
            slot: 0,
            x: 1167,
            y: 601
        }]
    );
    let mut expected_words = vec![0_u64; EVK4_PIXEL_MASK_PROFILE.word_count];
    EVK4_PIXEL_MASK_PROFILE.place_pixel(&mut expected_words, 0, 1167, 601)?;
    assert_eq!(application.applied_mask_words, expected_words);
    assert_eq!(submission.state.requested.pixel_mask, expected_words);

    let mut controls = DeviceControlsState::default();
    controls.observe(hot_pixel_observation(report.clone(), 7)?);
    controls.toggle_hot_pixel_candidate(1167, 601)?;
    controls.toggle_hot_pixel_review()?;
    controls.toggle_mask_intersection_only()?;
    assert!(matches!(
        controls.hot_pixel_apply_blocker(),
        Some(HotPixelApplyBlocker::OtherSensorChangesStaged)
    ));
    controls.revert()?;
    assert!(!controls.toggle_hot_pixel_candidate(1167, 601)?);
    assert_eq!(controls.hot_pixel.review, HotPixelReview::Pending);
    assert!(controls.hot_pixel.selection.is_empty());

    assert!(controls.toggle_hot_pixel_candidate(1167, 601)?);
    controls.toggle_hot_pixel_review()?;
    let mut recording = controls.observation.clone();
    recording.recording_phase = Some(wire::RecordingPhase::Recording);
    controls.observe(recording);
    assert!(matches!(
        controls.hot_pixel_apply_blocker(),
        Some(HotPixelApplyBlocker::SensorWritesLocked(
            WriteLockReason::RecordingActive
        ))
    ));

    let stale = hot_pixel_report_assessment(Some(&report), 8);
    assert!(matches!(
        stale,
        HotPixelReportAssessment::Stale {
            report_generation: 7,
            requested_generation: 8
        }
    ));
    let empty = hot_pixel_report(
        7,
        wire::HotPixelBaselineStatus::Completed,
        1_000_000,
        2.5,
        250.0,
        vec![],
        0,
    );
    assert!(matches!(
        hot_pixel_report_assessment(Some(&empty), 7),
        HotPixelReportAssessment::NoCandidates
    ));
    let measuring = hot_pixel_report(
        8,
        wire::HotPixelBaselineStatus::Running,
        0,
        0.0,
        0.0,
        vec![],
        0,
    );
    assert!(matches!(
        hot_pixel_report_assessment(Some(&measuring), 8),
        HotPixelReportAssessment::Measuring
    ));
    Ok(())
}

#[test]
fn hot_pixel_selection_limit_packing_and_review_reset() -> TestResult<()> {
    let candidates = (0..65)
        .map(|index| hot_pixel_candidate(index, 0, 1000 - index as u64, 100.0))
        .collect::<Vec<_>>();
    let report = hot_pixel_report(
        9,
        wire::HotPixelBaselineStatus::Completed,
        1_000_000,
        1.0,
        100.0,
        candidates.clone(),
        0,
    );
    let mut controls = DeviceControlsState::default();
    controls.observe(hot_pixel_observation(report, 9)?);
    for index in 0..64u16 {
        assert!(controls.toggle_hot_pixel_candidate(index, 0)?);
    }
    assert_eq!(controls.hot_pixel.selection.len(), 64);
    let overflow = expect_error(
        controls.toggle_hot_pixel_candidate(64, 0),
        "selection limit",
    )?;
    assert!(matches!(
        overflow,
        DeviceControlsError::HotPixelSelectionLimit { limit: 64 }
    ));
    assert_eq!(controls.hot_pixel.selection.len(), 64);
    controls.clear_hot_pixel_selection();
    assert!(controls.hot_pixel.selection.is_empty());
    assert_eq!(controls.hot_pixel.review, HotPixelReview::Pending);

    let first = required(candidates.first(), "first candidate")?;
    let second = required(candidates.get(1), "second candidate")?;
    let profile = EVK4_HOT_PIXEL_PROFILE;
    let words = hot_pixel_mask_words(&[first, second], profile)?;
    assert_eq!(words.len(), profile.mask.word_count);
    assert_eq!(
        profile.mask.read_entry(&words, 0),
        profile.mask.pixel_code(first.x, first.y)
    );
    assert_eq!(
        profile.mask.read_entry(&words, 1),
        profile.mask.pixel_code(second.x, second.y)
    );
    let duplicate = expect_error(
        hot_pixel_mask_words(&[first, first], profile),
        "duplicate candidate",
    )?;
    assert!(matches!(
        duplicate,
        DeviceControlsError::HotPixelDuplicateCandidate { x: 0, y: 0 }
    ));
    let empty = expect_error(hot_pixel_mask_words(&[], profile), "empty selection")?;
    assert!(matches!(
        empty,
        DeviceControlsError::HotPixelApplyBlocked {
            blocker: HotPixelApplyBlocker::NoSelection
        }
    ));

    let overflowing = (0..65)
        .map(|index| hot_pixel_candidate(index, 0, 10, 1.0))
        .collect::<Vec<_>>();
    let refs = overflowing.iter().collect::<Vec<_>>();
    let too_many = expect_error(hot_pixel_mask_words(&refs, profile), "too many")?;
    assert!(matches!(
        too_many,
        DeviceControlsError::HotPixelSelectionOverflow {
            limit: 64,
            selected: 65
        }
    ));
    Ok(())
}

#[test]
fn hot_pixel_start_stop_copy_and_calibrated_flow() -> TestResult<()> {
    let mut controls = prepared_state()?;
    let generation = controls.check_hot_pixels()?;
    assert_eq!(generation, 1);
    assert_eq!(controls.hot_pixel.awaiting_generation, Some(1));
    assert!(matches!(
        controls.queued_commands().back(),
        Some(DeviceControlsCommand::StartHotPixelBaseline { generation: 1 })
    ));
    assert!(matches!(
        expect_error(controls.check_hot_pixels(), "already running")?,
        DeviceControlsError::HotPixelAlreadyRunning
    ));
    assert!(matches!(
        expect_error(
            controls.calibrate_and_record("recording.mcap".into(), 50),
            "calibrate while baseline"
        )?,
        DeviceControlsError::HotPixelStartBlocked {
            blocker: HotPixelStartBlocker::ActiveBaseline
        }
    ));
    assert_eq!(controls.stop_hot_pixel_check()?, 1);
    assert!(controls.hot_pixel.stop_requested);
    assert!(matches!(
        controls.queued_commands().back(),
        Some(DeviceControlsCommand::StopHotPixelBaseline { generation: 1 })
    ));
    assert!(matches!(
        expect_error(controls.stop_hot_pixel_check(), "already stopping")?,
        DeviceControlsError::HotPixelAlreadyStopping
    ));

    let mut replay = controls.observation.clone();
    replay.source = Some(Source::Replay);
    let mut replay_controls = DeviceControlsState::default();
    replay_controls.observe(replay);
    assert!(matches!(
        expect_error(replay_controls.check_hot_pixels(), "replay start")?,
        DeviceControlsError::HotPixelStartBlocked {
            blocker: HotPixelStartBlocker::ReplaySource
        }
    ));

    let candidate = hot_pixel_candidate(1167, 601, 900_000, 90_000.0);
    let report = hot_pixel_report(
        3,
        wire::HotPixelBaselineStatus::Completed,
        1_000_000,
        2.5,
        250.0,
        vec![candidate],
        0,
    );
    let mut controls = DeviceControlsState::default();
    controls.observe(hot_pixel_observation(report, 3)?);
    controls.copy_hot_pixel_summary()?;
    let summary = required(controls.last_copied.as_deref(), "hot-pixel summary")?;
    assert!(summary.contains("Hot-pixel baseline generation 3"));
    assert!(matches!(
        controls.queued_commands().back(),
        Some(DeviceControlsCommand::CopyText { label, .. }) if label.as_str() == "Hot-pixel detection summary"
    ));

    let mut controls = prepared_state()?;
    assert!(matches!(
        expect_error(
            controls.calibrate_and_record("  ".into(), 50),
            "empty destination"
        )?,
        DeviceControlsError::CalibratedDestinationEmpty
    ));
    let plan = controls.calibrate_and_record("capture.mcap".into(), 50)?;
    assert_eq!(plan.destination, "capture.mcap");
    assert_eq!(plan.accumulation_ms, 50);
    assert_eq!(plan.selection, HotPixelMaskSelection::Detected);
    assert!(plan.verify_post_mask);
    assert!(plan.start_recording);
    assert_eq!(
        controls.calibrated_recording.stage,
        CalibratedRecordingStage::Baseline
    );
    assert!(matches!(
        controls.queued_commands().back(),
        Some(DeviceControlsCommand::StartCalibratedRecording { .. })
    ));
    assert!(matches!(
        expect_error(
            controls.calibrate_and_record("other.mcap".into(), 50),
            "already calibrating"
        )?,
        DeviceControlsError::CalibratedRecordingAlreadyActive
    ));
    assert!(matches!(
        controls.hot_pixel_start_blocker(),
        Some(HotPixelStartBlocker::ActiveCalibration)
    ));
    assert!(matches!(
        controls.hot_pixel_apply_blocker(),
        Some(HotPixelApplyBlocker::CalibratedRecordingActive)
    ));
    controls.advance_calibrated_recording(CalibratedRecordingStage::Apply, None)?;
    assert_eq!(
        controls.calibrated_recording.stage,
        CalibratedRecordingStage::Apply
    );
    controls.advance_calibrated_recording(CalibratedRecordingStage::Completed, None)?;
    assert_eq!(
        controls.calibrated_recording.stage,
        CalibratedRecordingStage::Completed
    );
    assert!(!controls.calibrated_recording.is_active());
    assert!(matches!(
        expect_error(controls.cancel_calibrated_recording(), "not active")?,
        DeviceControlsError::CalibratedRecordingNotRunning
    ));

    let mut controls = prepared_state()?;
    controls.calibrate_and_record("capture.mcap".into(), 50)?;
    controls.cancel_calibrated_recording()?;
    assert_eq!(
        controls.calibrated_recording.stage,
        CalibratedRecordingStage::Cancelled
    );
    assert!(matches!(
        controls.queued_commands().back(),
        Some(DeviceControlsCommand::CancelCalibratedRecording)
    ));
    Ok(())
}

#[test]
fn preset_schema_is_strict_bounded_and_never_overwrites() -> TestResult<()> {
    let caps = capabilities()?;
    let driver = PresetDriver::from_capabilities(&caps)?;
    let mut configuration = DeviceSensorConfiguration::default();
    configuration.biases.diff_on = 42;
    configuration.biases.diff_off = 17;
    configuration.x_mask[19] = u64::MAX;
    configuration.y_mask[11] = 65535;
    configuration.pixel_mask[0] = 1280 * 720;
    configuration.clock = wire::ClockValue::InternalWithOutputEnabled;
    configuration.rate_limiter = Some(RateLimiter {
        reference_period_us: 200,
        maximum_events_per_period: 4_194_303,
    });
    let preset = SensorPreset::from_draft(
        "Bench thresholds".into(),
        driver.clone(),
        configuration.clone(),
    )?;
    let bytes = preset.encode()?;
    let text = std::str::from_utf8(&bytes)?;
    let lines = text.lines().collect::<Vec<_>>();
    assert_eq!(lines.len(), 31);
    assert_eq!(
        lines.first().copied(),
        Some("format=prophesee-sensor-preset")
    );
    assert_eq!(lines.get(1).copied(), Some("schema_version=1"));
    assert_eq!(lines.get(2).copied(), Some("name=Bench thresholds"));
    assert!(text.contains("value_origin=operator-draft\n"));
    assert!(text.contains("hardware_verification=not-asserted\n"));
    assert!(text.contains("clock=internal-with-output\n"));
    let decoded = SensorPreset::decode(&bytes, &driver)?;
    assert_eq!(decoded, preset);
    assert_eq!(decoded.configuration(), &configuration);

    let schema_error = match SensorPreset::decode(
        text.replace("schema_version=1", "schema_version=2")
            .as_bytes(),
        &driver,
    ) {
        Ok(_) => return Err("schema version 2 must fail".into()),
        Err(error) => error,
    };
    assert!(matches!(
        schema_error,
        PresetError::UnsupportedConstant {
            field: PresetField::SchemaVersion,
            ..
        }
    ));
    assert!(matches!(
        SensorPreset::decode(
            text.replace("biases.diff_on=42", "biases.diff_on=256")
                .as_bytes(),
            &driver
        ),
        Err(PresetError::BiasRegisterOutOfRange)
    ));
    assert!(matches!(
        SensorPreset::decode(
            text.replace("biases.diff_on=42", "biases.diff_on=+42")
                .as_bytes(),
            &driver
        ),
        Err(PresetError::InvalidDecimal(PresetField::Bias(
            BiasField::DiffOn
        )))
    ));
    assert!(matches!(
        SensorPreset::decode(
            text.replace("driver.version=0.17.0", "driver.version=0.18.2")
                .as_bytes(),
            &driver
        ),
        Err(PresetError::DriverProfileMismatch)
    ));
    assert!(matches!(
        SensorPreset::decode(
            text.replace("enable_output=true", "enable_output=1")
                .as_bytes(),
            &driver
        ),
        Err(PresetError::InvalidBoolean(PresetField::EnableOutput))
    ));
    assert!(matches!(
        SensorPreset::decode(
            text.replace("clock=internal-with-output", "clock=unknown")
                .as_bytes(),
            &driver
        ),
        Err(PresetError::UnsupportedClock)
    ));
    assert!(matches!(
        SensorPreset::decode(
            text.replace("name=Bench thresholds", "name= ").as_bytes(),
            &driver
        ),
        Err(PresetError::InvalidName)
    ));
    assert!(matches!(
        SensorPreset::decode(text.replace("biases.fo=0\n", "").as_bytes(), &driver),
        Err(PresetError::MissingField(PresetField::Bias(BiasField::Fo)))
    ));
    assert!(matches!(
        SensorPreset::decode(format!("{text}applied=true\n").as_bytes(), &driver),
        Err(PresetError::DuplicateOrTooManyFields)
    ));
    let huge = vec![b'x'; MAX_PRESET_BYTES + 1];
    assert!(matches!(
        SensorPreset::decode(&huge, &driver),
        Err(PresetError::TooLarge)
    ));
    assert!(matches!(
        SensorPreset::decode(&[255, 254], &driver),
        Err(PresetError::NotUtf8(_))
    ));

    let directory = tempfile::tempdir()?;
    let path = directory.path().join("Bench thresholds.sensor-preset");
    let saved = save_new_preset(&path, driver.clone(), configuration.clone())?;
    assert_eq!(saved, preset);
    let loaded = load_preset_file(&path, &driver)?;
    assert_eq!(loaded, preset);
    let existing = directory.path().join("Existing.sensor-preset");
    std::fs::write(&existing, b"user-authored contents")?;
    let already = match save_new_preset(&existing, driver.clone(), configuration.clone()) {
        Ok(_) => return Err("overwrite must fail".into()),
        Err(error) => error,
    };
    assert_eq!(already, PresetError::AlreadyExists);
    assert_eq!(std::fs::read(&existing)?, b"user-authored contents");
    let invalid = directory.path().join("Invalid.sensor-preset");
    let mut invalid_configuration = configuration.clone();
    invalid_configuration.biases.fo = 256;
    assert!(save_new_preset(&invalid, driver.clone(), invalid_configuration).is_err());
    assert!(!invalid.exists());
    let missing_extension = directory.path().join("No extension");
    assert!(matches!(
        save_new_preset(&missing_extension, driver, configuration),
        Err(PresetError::InvalidExtension)
    ));
    Ok(())
}

#[test]
fn preset_load_stages_only_draft_and_respects_expert_opt_in() -> TestResult<()> {
    let mut controls = prepared_state()?;
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("Open time.sensor-preset");
    let driver = PresetDriver::from_capabilities(required(
        controls.observation.device_capabilities.as_ref(),
        "caps",
    )?)?;
    let mut configuration = DeviceSensorConfiguration::default();
    configuration.biases.diff_on = 77;
    configuration.enable_output = false;
    configuration.x_mask[0] = 1;
    configuration.clock = wire::ClockValue::External;
    save_new_preset(&path, driver.clone(), configuration.clone())?;

    let error = expect_error(controls.load_preset(&path), "preset without opt-in")?;
    assert!(matches!(
        error,
        DeviceControlsError::PresetUndocumentedBias {
            field: BiasField::DiffOn
        }
    ));
    controls.set_expert_raw_thresholds(true);
    let loaded = controls.load_preset(&path)?;
    assert_eq!(loaded.name(), "Open time");
    let draft = required(controls.configuration.configuration(), "preset draft")?;
    assert_eq!(draft.biases.diff_on, 77);
    assert!(!draft.enable_output);
    assert_eq!(draft.x_mask[0], 1);
    assert_eq!(draft.clock, wire::ClockValue::External);
    assert_eq!(
        controls.configuration.applied(),
        Some(&DeviceSensorConfiguration::default())
    );
    assert!(controls.configuration.dirty());
    assert!(controls.preset_status.contains("Loaded preset Open time"));

    let live = required(
        controls
            .configuration
            .requested_live_configuration(&controls.observation),
        "live request",
    )?;
    assert_eq!(live.biases.diff_on, 77);
    assert_eq!(live.x_mask[0], 1);
    assert!(!live.enable_output);
    assert_eq!(live.clock, wire::ClockValue::Internal);
    let reopen = required(
        controls
            .configuration
            .requested_reopen_configuration(&controls.observation),
        "reopen request",
    )?;
    assert_eq!(reopen.clock, wire::ClockValue::External);

    controls.revert()?;
    assert_eq!(
        controls.configuration.configuration(),
        Some(&DeviceSensorConfiguration::default())
    );

    let preserve_path = directory.path().join("Preserve.sensor-preset");
    save_new_preset(&preserve_path, driver.clone(), configuration.clone())?;
    let read_only_file = std::fs::read_to_string(&preserve_path)?;
    let read_only_file = read_only_file
        .replace("biases.pr=0", "biases.pr=10")
        .replace("name=Preserve", "name=Read only");
    std::fs::write(&preserve_path, read_only_file)?;
    let read_only_error = expect_error(controls.load_preset(&preserve_path), "read-only bias")?;
    assert!(matches!(
        read_only_error,
        DeviceControlsError::PresetReadOnlyBias {
            field: BiasField::Pr
        }
    ));
    let mut wrong_driver_caps = capabilities()?;
    wrong_driver_caps.driver_version = "0.18.2".into();
    let mut wrong_controls = DeviceControlsState::default();
    let mut observation = live_observation(
        configuration_state(5, 1, 1, wire::ApplyStatus::AppliedUnverified),
        Some(wrong_driver_caps),
    );
    observation.acknowledged_configuration = Some(DeviceSensorConfiguration::default());
    wrong_controls.observe(observation);
    let driver_error = expect_error(wrong_controls.preset_availability(), "driver mismatch")?;
    assert!(matches!(
        driver_error,
        DeviceControlsError::Preset {
            source: PresetError::DriverProfileMismatch
        }
    ));
    Ok(())
}

#[test]
fn view_renders_stable_keys_roles_labels_and_operates_headlessly() -> TestResult<()> {
    let candidate = hot_pixel_candidate(1167, 601, 900_000, 90_000.0);
    let report = hot_pixel_report(
        7,
        wire::HotPixelBaselineStatus::Completed,
        1_000_000,
        2.5,
        250.0,
        vec![candidate],
        0,
    );
    let mut controls = DeviceControlsState::default();
    controls.observe(hot_pixel_observation(report, 7)?);
    let mut app = AppState::default();
    app.device_controls = controls;
    let mut runtime = rune::Runtime::new(
        app,
        super::view,
        (1400.0, 1200.0),
        rune::Env::new(true, 1.0),
    );
    runtime.frame(0.0);
    let elements = runtime.elements();
    let has_key = |key: &str| {
        elements
            .iter()
            .any(|element| element.key.as_deref() == Some(key))
    };
    assert!(has_key("device-controls-root"));
    assert!(has_key("dc-status"));
    assert!(has_key("dc-write-state"));
    for field in BiasField::ALL {
        let id = field.id().raw_value();
        assert!(has_key(&format!("dc-bias-{id}")));
        assert!(has_key(&format!("dc-bias-value-{id}")));
        assert!(has_key(&format!("dc-bias-edit-{id}")));
    }
    for key in [
        "dc-expert-raw-thresholds",
        "dc-flag-17",
        "dc-flag-21",
        "dc-x-mask",
        "dc-x-mask-edit",
        "dc-x-mask-copy",
        "dc-y-mask",
        "dc-y-mask-edit",
        "dc-y-mask-copy",
        "dc-pixel-mask",
        "dc-pixel-mask-edit",
        "dc-pixel-mask-copy",
        "dc-open-trigger",
        "dc-clock-internal",
        "dc-clock-sync-output",
        "dc-clock-external",
        "dc-erc-period",
        "dc-erc-period-edit",
        "dc-erc-maximum",
        "dc-erc-maximum-edit",
        "dc-erc-disable",
        "dc-apply-and-reconnect",
        "dc-preset-path",
        "dc-preset-save",
        "dc-preset-load",
        "dc-stage-driver-defaults",
        "display-mode-manual",
        "display-mode-automatic",
        "display-preset-balanced",
        "display-preset-detail",
        "display-preset-context",
        "display-apply",
        "display-revert",
        "display-status",
        "dc-hot-pixel-start",
        "dc-hot-pixel-stop",
        "dc-hot-pixel-clear",
        "dc-hot-pixel-copy",
        "dc-hot-pixel-status",
        "dc-hot-pixel-review",
        "dc-hot-pixel-apply",
        "dc-hot-pixel-candidate-0",
        "dc-calibration-destination",
        "dc-hot-pixel-calibrate-record",
        "dc-hot-pixel-calibrate-cancel",
        "dc-group-diagnostics",
        "dc-diagnostic-driver",
        "dc-diagnostic-model",
        "dc-diagnostic-sensor",
        "dc-diagnostic-readback",
        "dc-provenance-requested",
        "dc-provenance-shadow",
        "dc-provenance-driver-returned",
        "dc-provenance-readback",
        "dc-diagnostics-copy",
        "dc-apply",
        "dc-revert",
        "dc-footer-state",
    ] {
        assert!(has_key(key), "missing view key {key}");
    }
    let root = required(
        elements
            .iter()
            .find(|element| element.key.as_deref() == Some("device-controls-root")),
        "root element",
    )?;
    assert_eq!(root.role, "group");
    assert!(
        root.accessible_name
            .as_deref()
            .is_some_and(|name| name.contains("Camera Controls"))
            || root.label.as_deref() == Some("Camera Controls")
    );
    let value = required(
        elements
            .iter()
            .find(|element| element.key.as_deref() == Some("dc-bias-value-4")),
        "bias value element",
    )?;
    assert_eq!(value.role, "textbox");
    assert!(
        value
            .label
            .as_deref()
            .is_some_and(|label| label.contains("ON threshold bias"))
    );
    let apply = required(
        elements
            .iter()
            .find(|element| element.key.as_deref() == Some("dc-hot-pixel-apply")),
        "apply mask button",
    )?;
    assert_eq!(apply.role, "button");
    assert!(apply.disabled);
    let candidate_button = required(
        elements
            .iter()
            .find(|element| element.key.as_deref() == Some("dc-hot-pixel-candidate-0")),
        "candidate button",
    )?;
    assert_eq!(candidate_button.role, "switch");

    runtime.try_click("dc-expert-raw-thresholds")?;
    runtime.frame(0.0);
    assert!(runtime.state.device_controls.expert_raw_thresholds);
    runtime.update(|app, _tx| {
        if let Err(error) = app
            .device_controls
            .begin_edit(EditTarget::Bias(BiasField::DiffOn))
        {
            app.device_controls.message = error.to_string();
        }
    });
    runtime.frame(0.0);
    let elements = runtime.elements();
    assert!(
        elements
            .iter()
            .any(|element| element.key.as_deref() == Some("dc-editor"))
    );
    runtime.update(|app, _tx| {
        if let Err(error) = app.device_controls.set_editor_text("77") {
            app.device_controls.message = error.to_string();
        }
    });
    runtime.frame(0.0);
    runtime.try_click("dc-editor-submit")?;
    runtime.frame(0.0);
    assert!(!runtime.state.device_controls.editor.is_open());
    assert_eq!(
        runtime
            .state
            .device_controls
            .configuration
            .configuration()
            .map(|configuration| configuration.biases.diff_on),
        Some(77)
    );

    let mut empty_app = AppState::default();
    empty_app.device_controls = DeviceControlsState::default();
    let mut empty_runtime = rune::Runtime::new(
        empty_app,
        super::view,
        (1400.0, 1200.0),
        rune::Env::new(true, 1.0),
    );
    empty_runtime.frame(0.0);
    let elements = empty_runtime.elements();
    let readback = required(
        elements
            .iter()
            .find(|element| element.key.as_deref() == Some("dc-provenance-readback")),
        "readback provenance",
    )?;
    assert_eq!(readback.role, "textbox");
    assert!(
        elements
            .iter()
            .any(|element| element.text.as_deref() == Some("Unavailable"))
    );
    assert_eq!(
        empty_runtime
            .state
            .device_controls
            .configuration
            .provenance()
            .readback,
        None
    );
    assert_eq!(
        empty_runtime
            .state
            .device_controls
            .configuration
            .provenance()
            .provenance(),
        ReadbackProvenance::Unavailable
    );
    Ok(())
}

#[test]
fn provenance_view_reports_unavailable_and_never_fabricates_zero() -> TestResult<()> {
    let empty = ConfigurationProvenanceView::default();
    assert_eq!(empty.requested, None);
    assert_eq!(empty.shadow, None);
    assert_eq!(empty.driver_returned, None);
    assert_eq!(empty.readback, None);
    assert_eq!(empty.provenance(), ReadbackProvenance::Unavailable);
    assert_eq!(empty.readback_label(), "Unavailable");

    let original = DeviceSensorConfiguration::default();
    let mut state = shadow_state(21, 3, 2, wire::ApplyStatus::VerifiedReadback, &original);
    state.applied_origin = wire::ValueOrigin::ApplicationShadow;
    state.current_origin = wire::ValueOrigin::ApplicationShadow;
    state.readback_mode = wire::ReadbackMode::DeviceReadback;
    let observation = live_observation(state, Some(capabilities()?));
    let provenance = ConfigurationProvenanceView::from_observation(&observation);
    assert_eq!(provenance.readback, None);
    assert_eq!(provenance.provenance(), ReadbackProvenance::RequestedShadow);
    assert_eq!(provenance.readback_label(), "Device readback");
    let mut unavailable = observation.clone();
    unavailable.configuration_state = None;
    unavailable.configuration_error = Some("worker unavailable".into());
    let provenance = ConfigurationProvenanceView::from_observation(&unavailable);
    assert!(!provenance.configuration_available);
    assert_eq!(provenance.requested, None);
    assert_eq!(provenance.readback, None);
    assert_eq!(provenance.provenance(), ReadbackProvenance::Unavailable);
    assert_eq!(provenance.error.as_deref(), Some("worker unavailable"));
    Ok(())
}

#[test]
fn hot_pixel_profile_errors_preserve_typed_sources() -> TestResult<()> {
    let profile = EVK4_HOT_PIXEL_PROFILE;
    let mut legacy = hot_pixel_report(
        1,
        wire::HotPixelBaselineStatus::Completed,
        100,
        1.0,
        100.0,
        vec![],
        0,
    );
    legacy.profile = HotPixelProfileState::Legacy;
    assert!(matches!(
        hot_pixel_profile_for_report(&legacy),
        Err(HotPixelProfileBlocker::Legacy)
    ));
    let unsupported = PixelMaskProfile {
        encoding: native_stream_types::PixelMaskEncoding::Unsupported,
        ..profile.mask
    };
    legacy.profile = HotPixelProfileState::Unsupported {
        mask: unsupported,
        detection: profile.detection,
    };
    let unsupported_error = match hot_pixel_profile_for_report(&legacy) {
        Ok(_) => return Err("unsupported profile must fail".into()),
        Err(error) => error,
    };
    assert!(matches!(
        unsupported_error,
        HotPixelProfileBlocker::Unsupported {
            width: 1280,
            height: 720
        }
    ));
    let mut mismatched = hot_pixel_report(
        1,
        wire::HotPixelBaselineStatus::Completed,
        100,
        1.0,
        100.0,
        vec![],
        0,
    );
    mismatched.sensor_width = 640;
    assert!(matches!(
        hot_pixel_profile_for_report(&mismatched),
        Err(HotPixelProfileBlocker::GeometryMismatch { .. })
    ));
    let mut words = mismatched;
    words.sensor_width = 1280;
    words.pixel_mask = vec![0; 1];
    assert!(matches!(
        hot_pixel_profile_for_report(&words),
        Err(HotPixelProfileBlocker::WordCountMismatch { .. })
    ));
    let mut invalid_mask = profile;
    invalid_mask.mask.word_count = 0;
    let mut invalid_report = hot_pixel_report(
        1,
        wire::HotPixelBaselineStatus::Completed,
        100,
        1.0,
        100.0,
        vec![],
        0,
    );
    invalid_report.profile = HotPixelProfileState::Active(invalid_mask);
    let invalid = match hot_pixel_profile_for_report(&invalid_report) {
        Ok(_) => return Err("invalid mask profile must fail".into()),
        Err(error) => error,
    };
    assert!(matches!(
        invalid,
        HotPixelProfileBlocker::InvalidMaskProfile { .. }
    ));
    let error = DeviceControlsError::from(HotPixelProfileBlocker::Legacy);
    assert!(error.to_string().contains("legacy"));
    assert!(std::error::Error::source(&error).is_some());
    Ok(())
}

#[test]
fn calibrated_flow_copy_and_error_sources_are_typed() -> TestResult<()> {
    let mut flow = CalibratedRecordingFlow::default();
    assert!(!flow.is_active());
    let profile: HotPixelProfile = EVK4_HOT_PIXEL_PROFILE;
    flow.begin(CalibratedRecordingPlan {
        destination: "capture.mcap".into(),
        accumulation_ms: 50,
        selection: HotPixelMaskSelection::Selected(BTreeSet::from([(1, 2)])),
        verify_post_mask: true,
        start_recording: true,
        session_generation: 4,
        profile,
    });
    assert!(flow.is_active());
    assert!(flow.message.contains("Hot-pixel baseline in progress"));
    flow.update(CalibratedRecordingStage::Reopen, None);
    assert!(flow.message.contains("Camera reopen in progress"));
    flow.update(
        CalibratedRecordingStage::Failed,
        Some("Camera reopen stopped: the camera rejected the reopen request.".into()),
    );
    assert_eq!(flow.stage, CalibratedRecordingStage::Failed);
    assert!(flow.message.contains("rejected the reopen request"));
    let mut zero_flow = CalibratedRecordingFlow::default();
    zero_flow.begin(CalibratedRecordingPlan {
        destination: "capture.mcap".into(),
        accumulation_ms: 50,
        selection: HotPixelMaskSelection::Dominant,
        verify_post_mask: true,
        start_recording: false,
        session_generation: 4,
        profile,
    });
    zero_flow.update(CalibratedRecordingStage::Completed, None);
    assert!(zero_flow.message.contains("Recording was not started"));

    let error = DeviceControlsError::HotPixelStartBlocked {
        blocker: HotPixelStartBlocker::Profile {
            source: HotPixelProfileBlocker::CapabilitiesUnavailable,
        },
    };
    assert!(std::error::Error::source(&error).is_some());
    assert!(error.to_string().contains("hot-pixel profile"));
    Ok(())
}
