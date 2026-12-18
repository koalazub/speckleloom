type PresetMutation = fn(&mut DeviceSensorConfiguration);

fn preset_snapshot() -> Snapshot {
    let mut state = configuration_state(44, 2, 2, wire::ApplyStatus::AppliedUnverified);
    state.current = Some(state.requested.clone());
    state.current_origin = wire::ValueOrigin::ApplicationShadow;
    state.applied = Some(state.requested.clone());
    state.applied_origin = wire::ValueOrigin::ApplicationShadow;
    let mut snapshot = camera_request_snapshot(state.clone(), state.requested.clone(), None);
    snapshot.device_capabilities = Some(
        configuration::evk4_device_capabilities("0.17.0", None)
            .expect("EVK4 capabilities fixture"),
    );
    snapshot
}

fn preset_for(snapshot: &Snapshot, configuration: DeviceSensorConfiguration) -> SensorPreset {
    let capabilities = snapshot
        .device_capabilities
        .as_ref()
        .expect("EVK4 capabilities fixture");
    SensorPreset::from_draft(
        "Named test preset".into(),
        PresetDriver::from_capabilities(capabilities).expect("EVK4 preset driver"),
        configuration,
    )
    .expect("valid preset fixture")
}

#[test]
fn preset_file_load_changes_only_draft_and_preserves_apply_and_reconnect_routes() {
    let snapshot = preset_snapshot();
    let mut controller = DeviceControlsController::default();
    controller.sync(&snapshot);
    let checkpoint = controller
        .preset_checkpoint(&snapshot)
        .expect("preset checkpoint fixture");
    let original_state = snapshot.configuration_state.clone();
    let acknowledged = controller.applied().cloned();
    let mut candidate = checkpoint.draft.clone();
    *candidate.x_mask.first_mut().expect("x mask word") = 5;
    candidate.enable_external_trigger = !candidate.enable_external_trigger;
    candidate.rate_limiter = Some(RateLimiter {
        reference_period_us: 20,
        maximum_events_per_period: 100,
    });
    let directory = tempfile::tempdir().expect("temporary directory");
    let path = directory.path().join("Requested settings.sensor-preset");
    let capabilities = snapshot
        .device_capabilities
        .as_ref()
        .expect("EVK4 capabilities fixture");
    let driver = PresetDriver::from_capabilities(capabilities).expect("EVK4 preset driver");
    sensor_presets::save_new(&path, driver.clone(), candidate.clone()).expect("save preset");
    let preset = sensor_presets::load(&path, &driver).expect("load preset");
    controller
        .stage_preset(&preset, &checkpoint, &snapshot, false)
        .expect("stage valid preset");
    controller.sync(&snapshot);
    assert_eq!(controller.configuration(), Some(&candidate));
    assert_eq!(controller.applied().cloned(), acknowledged);
    assert_eq!(controller.pending_request(), None);
    assert_eq!(controller.submitted_request(), None);
    assert_eq!(snapshot.configuration_state, original_state);
    assert_eq!(
        snapshot
            .configuration_state
            .as_ref()
            .expect("configuration state fixture")
            .applied,
        Some(checkpoint.draft.clone())
    );
    assert!(controller.may_apply_live(&snapshot));
    assert!(!controller.may_apply_reopen(&snapshot));
    let live = controller
        .requested_live_configuration(&snapshot)
        .expect("live configuration fixture");
    assert_eq!(live.x_mask.first().copied(), Some(5));
    assert_eq!(
        live.enable_external_trigger,
        checkpoint.draft.enable_external_trigger
    );
    assert_eq!(live.rate_limiter, checkpoint.draft.rate_limiter);
    let reopen = controller
        .requested_reopen_configuration(&snapshot)
        .expect("reopen configuration fixture");
    assert_eq!(reopen.x_mask, checkpoint.draft.x_mask);
    assert_eq!(
        reopen.enable_external_trigger,
        candidate.enable_external_trigger
    );
    assert_eq!(reopen.rate_limiter, candidate.rate_limiter);
}

#[test]
fn preset_open_time_only_draft_requires_explicit_reconnect() {
    let snapshot = preset_snapshot();
    let mut controller = DeviceControlsController::default();
    controller.sync(&snapshot);
    let checkpoint = controller
        .preset_checkpoint(&snapshot)
        .expect("preset checkpoint fixture");
    let mut candidate = checkpoint.draft.clone();
    candidate.clock = wire::ClockValue::External;
    let preset = preset_for(&snapshot, candidate);
    controller
        .stage_preset(&preset, &checkpoint, &snapshot, false)
        .expect("stage open-time-only preset");
    assert!(!controller.may_apply_live(&snapshot));
    assert!(controller.may_apply_reopen(&snapshot));
    assert_eq!(
        controller.applied().cloned().as_ref(),
        Some(&checkpoint.draft)
    );
    assert_eq!(controller.pending_request(), None);
}

#[test]
fn preset_load_rechecks_recording_source_pending_and_session_after_disk_io() {
    let snapshot = preset_snapshot();
    let mut original = DeviceControlsController::default();
    original.sync(&snapshot);
    let checkpoint = original
        .preset_checkpoint(&snapshot)
        .expect("preset checkpoint fixture");
    let mut candidate = checkpoint.draft.clone();
    *candidate.x_mask.first_mut().expect("x mask word") = 7;
    let preset = preset_for(&snapshot, candidate);
    let mut blocked = Vec::new();
    for phase in [
        None,
        Some(wire::RecordingPhase::Starting),
        Some(wire::RecordingPhase::Recording),
        Some(wire::RecordingPhase::Flushing),
        Some(wire::RecordingPhase::Failed),
    ] {
        let mut snapshot = snapshot.clone();
        snapshot.diagnostics = Some(diagnostics_with_recording_phase(phase));
        blocked.push((snapshot, CameraControlError::PresetWritesUnavailable));
    }
    for source in [None, Some(Source::Replay), Some(Source::Synthetic)] {
        let mut snapshot = snapshot.clone();
        snapshot.source = source;
        blocked.push((snapshot, CameraControlError::PresetWritesUnavailable));
    }
    let mut pending = snapshot.clone();
    pending.pending_configuration_request = Some((44, 3));
    blocked.push((pending, CameraControlError::PresetOperationPending));
    let mut reopen = snapshot.clone();
    reopen.pending_camera_reopen = true;
    blocked.push((reopen, CameraControlError::PresetOperationPending));
    let mut restarted = snapshot.clone();
    restarted
        .configuration_state
        .as_mut()
        .expect("configuration state fixture")
        .session_generation += 1;
    blocked.push((
        restarted,
        CameraControlError::CurrentConfigurationUnavailable,
    ));
    let mut newer = snapshot.clone();
    newer
        .configuration_state
        .as_mut()
        .expect("configuration state fixture")
        .request_id += 1;
    blocked.push((newer, CameraControlError::PresetSessionChanged));
    for (blocked, expected_error) in blocked {
        let mut controller = original.clone();
        assert_eq!(
            controller.stage_preset(&preset, &checkpoint, &blocked, false),
            Err(expected_error)
        );
        assert_eq!(controller.configuration().cloned(), original.configuration().cloned());
        assert_eq!(controller.applied().cloned(), original.applied().cloned());
        assert_eq!(controller.pending_request(), original.pending_request());
    }
    let mut edited = original.clone();
    edited
        .update(|config| {
            *config.x_mask.first_mut().expect("x mask word") = 2;
        })
        .expect("update mask draft");
    let before = edited.configuration().cloned();
    assert_eq!(
        edited.stage_preset(&preset, &checkpoint, &snapshot, false),
        Err(CameraControlError::PresetSessionChanged)
    );
    assert_eq!(edited.configuration().cloned(), before);
}

#[test]
fn preset_rejects_read_only_biases_and_requires_current_expert_opt_in() {
    let snapshot = preset_snapshot();
    let mut original = DeviceControlsController::default();
    original.sync(&snapshot);
    let checkpoint = original
        .preset_checkpoint(&snapshot)
        .expect("preset checkpoint fixture");
    for (field, expected_error) in [
        (
            BiasField::Pr,
            CameraControlError::PresetReadOnlyBias {
                field: BiasField::Pr,
            },
        ),
        (
            BiasField::Diff,
            CameraControlError::PresetReadOnlyBias {
                field: BiasField::Diff,
            },
        ),
        (
            BiasField::Fo,
            CameraControlError::PresetUndocumentedBias {
                field: BiasField::Fo,
            },
        ),
    ] {
        let mut candidate = checkpoint.draft.clone();
        field.set(&mut candidate.biases, 1);
        let preset = preset_for(&snapshot, candidate);
        let mut controller = original.clone();
        assert_eq!(
            controller.stage_preset(&preset, &checkpoint, &snapshot, true),
            Err(expected_error)
        );
        assert_eq!(controller.configuration().cloned(), original.configuration().cloned());
    }
    let mut candidate = checkpoint.draft.clone();
    candidate.biases.diff_on = 42;
    let preset = preset_for(&snapshot, candidate.clone());
    assert_eq!(
        original.stage_preset(&preset, &checkpoint, &snapshot, false),
        Err(CameraControlError::PresetUndocumentedBias {
            field: BiasField::DiffOn
        })
    );
    assert_eq!(
        original.configuration().cloned(),
        Some(checkpoint.draft.clone())
    );
    original
        .stage_preset(&preset, &checkpoint, &snapshot, true)
        .expect("expert raw threshold opt-in accepts preset");
    assert_eq!(original.configuration().cloned(), Some(candidate));
    assert_eq!(
        original.applied().cloned(),
        Some(checkpoint.draft.clone())
    );
    assert_eq!(original.pending_request(), None);

}

#[test]
fn preset_load_cannot_bypass_descriptor_access_or_changed_driver() {
    let snapshot = preset_snapshot();
    let mut original = DeviceControlsController::default();
    original.sync(&snapshot);
    let checkpoint = original
        .preset_checkpoint(&snapshot)
        .expect("preset checkpoint fixture");
    let mut candidate = checkpoint.draft.clone();
    *candidate.x_mask.first_mut().expect("x mask word") = 1;
    let preset = preset_for(&snapshot, candidate);
    for change_driver in [false, true] {
        let mut changed = snapshot.clone();
        let capabilities = changed
            .device_capabilities
            .as_mut()
            .expect("EVK4 capabilities fixture");
        if change_driver {
            capabilities.driver_version = "0.18.2".into();
        } else {
            capabilities
                .attributes
                .iter_mut()
                .find(|attribute| attribute.id == wire::AttributeId::XMask)
                .expect("X mask descriptor")
                .writable = false;
        }
        let mut controller = original.clone();
        let result = controller.stage_preset(&preset, &checkpoint, &changed, false);
        if change_driver {
            assert!(matches!(
                result,
                Err(CameraControlError::PresetDriverRejected { .. })
            ));
        } else {
            assert!(matches!(
                result,
                Err(CameraControlError::PresetUnavailableField { field })
                    if field == "X mask"
            ));
        }
        assert_eq!(controller.configuration().cloned(), original.configuration().cloned());
        assert_eq!(controller.applied().cloned(), original.applied().cloned());
    }
}

#[test]
fn preset_rejects_unavailable_mask_and_flag_fields_with_their_own_labels() {
    fn change_x_mask(configuration: &mut DeviceSensorConfiguration) {
        *configuration.x_mask.first_mut().expect("x mask word") = 1;
    }
    fn change_y_mask(configuration: &mut DeviceSensorConfiguration) {
        *configuration.y_mask.first_mut().expect("y mask word") = 1;
    }
    fn change_pixel_mask(configuration: &mut DeviceSensorConfiguration) {
        *configuration
            .pixel_mask
            .first_mut()
            .expect("pixel mask word") = 1;
    }
    fn change_mask_intersection_only(configuration: &mut DeviceSensorConfiguration) {
        configuration.mask_intersection_only = !configuration.mask_intersection_only;
    }
    fn change_enable_output(configuration: &mut DeviceSensorConfiguration) {
        configuration.enable_output = !configuration.enable_output;
    }
    let snapshot = preset_snapshot();
    let mut original = DeviceControlsController::default();
    original.sync(&snapshot);
    let checkpoint = original
        .preset_checkpoint(&snapshot)
        .expect("preset checkpoint fixture");
    let cases: [(wire::AttributeId, PresetMutation); 5] = [
        (wire::AttributeId::XMask, change_x_mask),
        (wire::AttributeId::YMask, change_y_mask),
        (wire::AttributeId::PixelMask, change_pixel_mask),
        (
            wire::AttributeId::MaskIntersectionOnly,
            change_mask_intersection_only,
        ),
        (wire::AttributeId::EnableOutput, change_enable_output),
    ];
    for (id, change) in cases {
        let mut candidate = checkpoint.draft.clone();
        change(&mut candidate);
        let preset = preset_for(&snapshot, candidate);
        let mut blocked = snapshot.clone();
        blocked
            .device_capabilities
            .as_mut()
            .expect("EVK4 capabilities fixture")
            .attributes
            .iter_mut()
            .find(|attribute| attribute.id == id)
            .expect("attribute descriptor")
            .writable = false;
        let mut controller = original.clone();
        let error = controller
            .stage_preset(&preset, &checkpoint, &blocked, false)
            .expect_err("unavailable preset field must fail");
        let label = attribute_label(id).expect("non-bias field label");
        assert_eq!(error, CameraControlError::PresetUnavailableField { field: label });
        assert_eq!(controller.configuration().cloned(), original.configuration().cloned());
        assert_eq!(controller.applied().cloned(), original.applied().cloned());
    }
}
