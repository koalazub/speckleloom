fn raw_test_info() -> NativeDeviceInfo {
    NativeDeviceInfo {
        name: "Prophesee EVK4".into(),
        serial: "00000001".into(),
        width: 1280,
        height: 720,
    }
}

fn raw_test_evt3_state() -> NativeEvt3State {
    NativeEvt3State {
        sensor_time_us: 43_444_008,
        overflows: 2,
        previous_msb_t: 0x96E,
        previous_lsb_t: 0x62,
        x: 17,
        y: 9,
        polarity_on: true,
    }
}

fn raw_test_configuration() -> NativeRecordingConfiguration {
    recording_configuration_snapshot(None, None, NO_HOT_PIXEL_EVIDENCE)
        .expect("unavailable recording snapshot")
}

#[test]
fn recording_configuration_snapshot_preserves_typed_encode_error_chain() {
    let mut state = configuration_state_fixture();
    state.requested.x_mask = vec![0];
    let error = recording_configuration_snapshot(Some(&state), None, NO_HOT_PIXEL_EVIDENCE)
        .expect_err("invalid configuration state must not build a recording snapshot");
    assert!(matches!(
        &error,
        RecordingConfigurationError::Encode {
            source: OutputError::ConfigurationEncode {
                packet: OutputPacketKind::ConfigurationState,
                source:
                    capture_protocol_core::configuration::ConfigurationError::InvalidMaskLength(
                        "x_mask"
                    ),
            }
        }
    ));
    let encode_source =
        std::error::Error::source(&error).and_then(|source| source.downcast_ref::<OutputError>());
    assert!(matches!(
        encode_source,
        Some(OutputError::ConfigurationEncode {
            packet: OutputPacketKind::ConfigurationState,
            source: capture_protocol_core::configuration::ConfigurationError::InvalidMaskLength(
                "x_mask"
            ),
        })
    ));
    assert!(matches!(
        encode_source
            .and_then(|source| std::error::Error::source(source))
            .and_then(|source| source
                .downcast_ref::<capture_protocol_core::configuration::ConfigurationError>()),
        Some(capture_protocol_core::configuration::ConfigurationError::InvalidMaskLength(
            "x_mask"
        ))
    ));
}

#[test]
fn recording_start_configuration_preserves_typed_context_failure_chain() {
    let context = recording_context::RecordingContext {
        rig_identity: recording_context::ContextValue::Known("x".repeat(513)),
        ..Default::default()
    };
    let error = recording_start_configuration(
        &PathBuf::from("recording.mcap"),
        &SensorCall::Idle,
        None,
        None,
        false,
        &context,
        NO_HOT_PIXEL_EVIDENCE,
    )
    .expect_err("overlong recording context must be rejected");
    assert!(matches!(
        &error,
        RecordingConfigurationError::Context {
            stage: crate::camera_configuration::RecordingContextStage::Validate,
            source: recording_context::RecordingContextError::InvalidTextField { .. },
        }
    ));
    assert!(matches!(
        std::error::Error::source(&error)
            .and_then(|source| source
                .downcast_ref::<recording_context::RecordingContextError>()),
        Some(recording_context::RecordingContextError::InvalidTextField { .. })
    ));
}

#[test]
fn raw_spec_reuses_recording_snapshot_manifest_and_typed_attachments() {
    let scratch = ScratchDirectory::new();
    let path = scratch.path().join("trial.mcap");
    let state = configuration_state_fixture();
    let capabilities =
        device_capabilities_packet(&native_configuration::evk4_capabilities().unwrap())
            .unwrap();
    let evidence = hot_pixel_evidence_fixture();
    let configuration = recording_start_configuration(
        &path,
        &SensorCall::Idle,
        Some(&state),
        Some(&capabilities),
        false,
        &recording_context::RecordingContext::default(),
        HotPixelRecordingEvidence::Available(&evidence),
    )
    .unwrap();
    let info = raw_test_info();
    let (raw_path, spec) = raw_evt3_spec(RawEvidenceInput {
        recording_path: &path,
        info: &info,
        model: &CameraModelId::new("prophesee_evk4"),
        configuration: &configuration,
        evt3_state: Some(raw_test_evt3_state()),
    })
    .unwrap();
    assert_eq!(raw_path, scratch.path().join("trial.evt3"));
    assert_eq!(spec.version, native_raw_evt3::ContainerVersion::CURRENT);
    assert_eq!(spec.source.kind, SourceKind::Camera);
    assert_eq!(spec.source.model, SourceModel::PropheseeEvk4);
    assert_eq!(spec.source.name, info.name);
    assert_eq!(spec.source.serial, info.serial);
    assert_eq!(
        (spec.geometry.width_px(), spec.geometry.height_px()),
        (info.width, info.height)
    );
    assert_ne!(spec.session_id, [0_u8; 16]);
    assert_ne!(spec.created_unix_ns, 0);
    let manifest: BTreeMap<_, _> = spec
        .manifest_entries
        .iter()
        .map(|entry| (entry.key.as_str(), entry.value.as_str()))
        .collect();
    assert_eq!(
        manifest.get("configuration_state_status"),
        Some(&"available")
    );
    assert_eq!(
        manifest.get("device_capabilities_status"),
        Some(&"available")
    );
    assert_eq!(
        manifest.get("hot_pixel_baseline_status"),
        Some(&"COMPLETED")
    );
    assert_eq!(manifest.get("recording_context.schema_version"), Some(&"1"));
    assert_eq!(manifest.get("recording_context.intent"), Some(&"bench"));
    assert_eq!(
        spec.sensor_clock_start,
        SensorClockStartMicros::new(43_444_008)
    );
    assert_eq!(
        spec.evt3_initial_state,
        Some(native_raw_evt3::Evt3InitialState {
            sensor_time_us: 43_444_008,
            overflows: 2,
            previous_msb_t: 0x96E,
            previous_lsb_t: 0x62,
            x: 17,
            y: 9,
            polarity_on: true,
        })
    );
    assert!(manifest.values().all(|value| !value.is_empty()));
    assert_eq!(
        manifest.get("recording_context.skin_sample.state"),
        Some(&"unknown")
    );
    assert_eq!(
        manifest.get("recording_context.skin_sample.value"),
        Some(&native_raw_evt3::EMPTY_MANIFEST_VALUE)
    );
    RawEvt3Writer::create(&raw_path, spec.clone(), RawEvt3PoolConfig::default())
        .expect("default recording context must produce a writable raw EVT3 container");
    assert_eq!(spec.attachments.len(), 2);
    for (kind, name) in [
        (
            AttachmentKind::ConfigurationState,
            "configuration-state.pcapmsg",
        ),
        (
            AttachmentKind::DeviceCapabilities,
            "device-capabilities.pcapmsg",
        ),
    ] {
        let attachment = spec
            .attachments
            .iter()
            .find(|attachment| attachment.kind == kind)
            .expect("typed raw attachment");
        assert_eq!(attachment.name, name);
        let expected = configuration
            .attachments
            .iter()
            .find(|(candidate, _, _)| candidate == name)
            .expect("recording snapshot attachment")
            .2
            .clone();
        assert_eq!(attachment.payload, expected);
    }
}

#[test]
fn raw_destination_refuses_existing_evidence_and_evt3_destinations() {
    let scratch = ScratchDirectory::new();
    let path = scratch.path().join("trial.mcap");
    let raw_path = raw_evidence_path(&path).unwrap();
    assert_eq!(raw_path, scratch.path().join("trial.evt3"));
    std::fs::write(&raw_path, b"existing evidence").unwrap();
    assert!(raw_destination_available(&raw_path).is_err());
    assert!(raw_evidence_path(&scratch.path().join("trial.evt3")).is_err());
    std::fs::write(&path, b"existing recording").unwrap();
    assert!(recording_destination_available(&path).is_err());
    let error = RawRecordingSession::create(RawEvidenceInput {
        recording_path: &path,
        info: &raw_test_info(),
        model: &CameraModelId::new("prophesee_evk4"),
        configuration: &raw_test_configuration(),
        evt3_state: None,
    })
    .err()
    .expect("existing raw evidence is refused");
    assert!(error.contains("will not be overwritten"));
    assert_eq!(
        std::fs::read(&raw_path).unwrap(),
        b"existing evidence".to_vec()
    );
}

#[test]
fn raw_preparation_failure_removes_partial_spool_and_container() {
    let scratch = ScratchDirectory::new();
    let path = scratch.path().join("pool-failure.mcap");
    let raw_path = raw_evidence_path(&path).unwrap();
    let spool_path = piezo_spool_path(&path);
    let error = RawRecordingPreparation::prepare_with_pool_for_test(
        RawRecordingRequest {
            recording_path: &path,
            info: &raw_test_info(),
            model: &CameraModelId::new("prophesee_evk4"),
            configuration: &raw_test_configuration(),
        },
        RawEvt3PoolConfig {
            slots: 0,
            block_capacity_bytes: 64,
        },
    )
    .err()
    .expect("invalid pool must fail preparation");
    assert!(error.contains("pool slot count"));
    assert!(!raw_path.exists());
    assert!(!spool_path.exists());
    assert!(!path.exists());

    let prepared = RawRecordingPreparation::prepare(RawRecordingRequest {
        recording_path: &path,
        info: &raw_test_info(),
        model: &CameraModelId::new("prophesee_evk4"),
        configuration: &raw_test_configuration(),
    })
    .unwrap();
    assert!(raw_path.exists());
    assert!(spool_path.exists());
    let invalid = NativeEvt3State {
        sensor_time_us: 1,
        overflows: 0,
        previous_msb_t: 5_000,
        previous_lsb_t: 0,
        x: 0,
        y: 0,
        polarity_on: false,
    };
    let error = prepared
        .start(Some(invalid))
        .err()
        .expect("invalid initial EVT3 state must fail start");
    assert!(error.contains("EVT3 timestamp fields"));
    assert!(!raw_path.exists());
    assert!(!spool_path.exists());
    assert!(!path.exists());
    let prepared = RawRecordingPreparation::prepare(RawRecordingRequest {
        recording_path: &path,
        info: &raw_test_info(),
        model: &CameraModelId::new("prophesee_evk4"),
        configuration: &raw_test_configuration(),
    })
    .unwrap();
    assert!(raw_path.exists());
    assert!(spool_path.exists());
    drop(prepared);
    assert!(!raw_path.exists());
    assert!(!spool_path.exists());
}

#[test]
fn raw_preparation_performs_file_work_before_start_and_start_is_metadata_only(
) -> Result<(), Box<dyn std::error::Error>> {
    let scratch = ScratchDirectory::new();
    let gate_parent = scratch.path().join("startup-gate");
    std::fs::create_dir(&gate_parent)?;
    let gate_path = gate_parent.join("prepared.mcap");
    let prepared = RawRecordingPreparation::prepare(RawRecordingRequest {
        recording_path: &gate_path,
        info: &raw_test_info(),
        model: &CameraModelId::new("prophesee_evk4"),
        configuration: &raw_test_configuration(),
    })
    .map_err(io::Error::other)?;
    std::fs::rename(&gate_parent, scratch.path().join("startup-gate-moved"))?;
    let session = match prepared.start(Some(raw_test_evt3_state())) {
        Ok(session) => session,
        Err(error) => {
            return Err(io::Error::other(format!(
                "raw start unexpectedly awaited gated preamble I/O: {error}"
            ))
            .into());
        }
    };
    let error = match session.wait_ready() {
        Ok(()) => {
            return Err(io::Error::other(
                "gated preamble directory sync unexpectedly succeeded",
            )
            .into());
        }
        Err(error) => error,
    };
    assert!(error.contains("raw EVT3 container I/O failed"), "{error}");
    let stop = session.stop(
        || true,
        || (NativeRawSinkTelemetry::default(), None),
        None,
    );
    let report = stop.finish();
    assert!(matches!(
        report.receipt.as_ref().map(|receipt| &receipt.outcome),
        Some(RawEvt3Outcome::Incomplete(IncompleteReason::SinkFailure {
            operation,
            ..
        })) if operation.as_str() == "sync_directory"
    ));

    let path = scratch.path().join("prepared.mcap");
    let raw_path = raw_evidence_path(&path).map_err(io::Error::other)?;
    let spool_path = piezo_spool_path(&path);
    let prepared = RawRecordingPreparation::prepare(RawRecordingRequest {
        recording_path: &path,
        info: &raw_test_info(),
        model: &CameraModelId::new("prophesee_evk4"),
        configuration: &raw_test_configuration(),
    })
    .map_err(io::Error::other)?;
    assert!(raw_path.exists());
    assert!(spool_path.exists());
    let session = prepared
        .start(Some(raw_test_evt3_state()))
        .map_err(io::Error::other)?;
    session.wait_ready().map_err(io::Error::other)?;
    let stop = session.stop(
        || true,
        || (NativeRawSinkTelemetry::default(), None),
        None,
    );
    let report = stop.finish();
    let recovered = native_raw_evt3::RecoveredRecording::read(&report.path)?;
    assert_eq!(
        recovered.manifest.evt3_initial_state()?,
        Some(native_raw_evt3::Evt3InitialState {
            sensor_time_us: 43_444_008,
            overflows: 2,
            previous_msb_t: 0x96E,
            previous_lsb_t: 0x62,
            x: 17,
            y: 9,
            polarity_on: true,
        })
    );
    assert!(spool_path.exists());
    Ok(())
}

#[test]
fn raw_session_preserves_blocks_admitted_while_preamble_is_pending() {
    let scratch = ScratchDirectory::new();
    let path = scratch.path().join("pending-preamble.mcap");
    let prepared = RawRecordingPreparation::prepare(RawRecordingRequest {
        recording_path: &path,
        info: &raw_test_info(),
        model: &CameraModelId::new("prophesee_evk4"),
        configuration: &raw_test_configuration(),
    })
    .unwrap();
    let session = prepared.start(Some(raw_test_evt3_state())).unwrap();
    let sink = session.sink();
    let first = vec![0x11, 0x22, 0x33, 0x44];
    let second = vec![0x55, 0x66];
    sink.try_admit_block(
        NativeRawBlockReceipt {
            unix_ns: 1_000,
            monotonic_ns: 10,
        },
        &first,
    )
    .unwrap();
    session.wait_ready().unwrap();
    sink.try_admit_block(
        NativeRawBlockReceipt {
            unix_ns: 1_100,
            monotonic_ns: 20,
        },
        &second,
    )
    .unwrap();
    let stop = session.stop(
        || true,
        || {
            (
                NativeRawSinkTelemetry {
                    raw_blocks_admitted: 2,
                    raw_bytes_admitted: (first.len() + second.len()) as u64,
                    raw_admission_failures: 0,
                },
                None,
            )
        },
        None,
    );
    let report = stop.finish();
    assert!(matches!(
        report.receipt.as_ref().map(|receipt| &receipt.outcome),
        Some(RawEvt3Outcome::Complete(_))
    ));
    let recovered = native_raw_evt3::RecoveredRecording::read(&report.path).unwrap();
    assert_eq!(recovered.blocks.len(), 2);
    assert_eq!(recovered.blocks[0].sequence, 0);
    assert_eq!(recovered.blocks[0].payload, first);
    assert_eq!(recovered.blocks[1].sequence, 1);
    assert_eq!(recovered.blocks[1].payload, second);
}

#[test]
fn raw_sink_admits_exact_driver_blocks_and_stop_detaches_before_writer_take() {
    let scratch = ScratchDirectory::new();
    let path = scratch.path().join("trial.mcap");
    let session = RawRecordingSession::create(RawEvidenceInput {
        recording_path: &path,
        info: &raw_test_info(),
        model: &CameraModelId::new("prophesee_evk4"),
        configuration: &raw_test_configuration(),
        evt3_state: None,
    })
    .unwrap();
    let sink = session.sink();
    let writer_slot = Arc::clone(&session.writer);
    let first = vec![0x11, 0x22, 0x33, 0x44];
    let second = vec![0x55, 0x66];
    sink.try_admit_block(
        NativeRawBlockReceipt {
            unix_ns: 1_000,
            monotonic_ns: 10,
        },
        &first,
    )
    .unwrap();
    sink.try_admit_block(
        NativeRawBlockReceipt {
            unix_ns: 1_100,
            monotonic_ns: 20,
        },
        &second,
    )
    .unwrap();
    let order = std::cell::RefCell::new(Vec::new());
    let stop = session.stop(
        || {
            order.borrow_mut().push("detach");
            assert!(writer_slot.lock().unwrap().is_some());
            true
        },
        || {
            order.borrow_mut().push("evidence");
            (
                NativeRawSinkTelemetry {
                    raw_blocks_admitted: 2,
                    raw_bytes_admitted: (first.len() + second.len()) as u64,
                    raw_admission_failures: 0,
                },
                None,
            )
        },
        None,
    );
    assert_eq!(order.into_inner(), ["detach", "evidence"]);
    let report = stop.finish();
    assert!(report.receipt.is_some());
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = Arc::new(OutputBus::default());
    assert_eq!(apply_raw_stop(&report, &stats, &bus), None);
    let recovered = native_raw_evt3::RecoveredRecording::read(&report.path).unwrap();
    assert!(matches!(
        recovered.outcome,
        native_raw_evt3::RecoveryOutcome::Complete(_)
    ));
    assert_eq!(recovered.blocks.len(), 2);
    assert_eq!(recovered.blocks[0].payload, first);
    assert_eq!(recovered.blocks[1].payload, second);
    assert_eq!(recovered.blocks[0].host_receipt_unix_ns, 1_000);
    assert_eq!(recovered.blocks[1].host_receipt_monotonic_ns, 20);
    let recording = &stats.lock().unwrap().recording;
    assert!(recording.raw.finalized());
    assert_eq!(recording.raw.outcome(), wire::RecordingOutcome::Completed);
    assert_eq!(recording.raw.blocks_admitted(), 2);
    assert_eq!(recording.phase(), wire::RecordingPhase::Completed);
}

#[test]
fn raw_admission_failure_is_visible_and_never_claims_completion() {
    let overflow = native_raw_admission_failure(AdmissionError::Incomplete(
        IncompleteReason::PoolExhausted { slots: 4 },
    ));
    assert_eq!(overflow.kind(), NativeRawAdmissionFailureKind::Overflow);
    let failure = native_raw_admission_failure(AdmissionError::Closed);
    assert_eq!(failure.kind(), NativeRawAdmissionFailureKind::Failure);

    let scratch = ScratchDirectory::new();
    let path = scratch.path().join("trial.mcap");
    let (raw_path, spec) = raw_evt3_spec(RawEvidenceInput {
        recording_path: &path,
        info: &raw_test_info(),
        model: &CameraModelId::new("prophesee_evk4"),
        configuration: &raw_test_configuration(),
        evt3_state: None,
    })
    .unwrap();
    let writer = RawEvt3Writer::create(&raw_path, spec, RawEvt3PoolConfig::default()).unwrap();
    let receipt = {
        writer.cancel();
        writer.finish()
    };
    assert!(matches!(
        receipt.outcome,
        RawEvt3Outcome::Incomplete(IncompleteReason::Cancelled)
    ));
    let report = RawStopReport {
        path: raw_path,
        sink_detached: true,
        telemetry: NativeRawSinkTelemetry {
            raw_blocks_admitted: 0,
            raw_bytes_admitted: 0,
            raw_admission_failures: 1,
        },
        admission_failure: Some(NativeRawAdmissionFailure::overflow(
            "raw EVT3 block pool with 4 slots was exhausted",
        )),
        abort: None,
        receipt: Some(receipt),
    };
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = Arc::new(OutputBus::default());
    let message = apply_raw_stop(&report, &stats, &bus).expect("raw admission failure");
    assert!(message.contains("admission overflow"));
    assert!(message.contains("pool with 4 slots"));
    {
        let recording = &stats.lock().unwrap().recording;
        assert!(!recording.raw.finalized());
        assert_eq!(
            recording.raw.outcome(),
            wire::RecordingOutcome::FailedIncomplete
        );
        assert_eq!(recording.phase(), wire::RecordingPhase::Failed);
        assert!(recording
            .raw
            .error()
            .is_some_and(|error| error.contains("admission overflow")
                && error.contains("pool with 4 slots")));
    }
    let queue = RecorderQueue::new();
    request_derived_recording_stop(Some(&message), &queue, &bus);
    let mut queued = queue.state.lock().expect("recorder queue state lock");
    let popped = queued.core.pop();
    assert_eq!(queued.core.pending_control_operations(), 1);
    assert!(matches!(
        popped,
        Some(RecorderInput::Abort(reason)) if reason == message.message()
    ));
}

#[test]
fn raw_stop_distinguishes_operator_abort_from_execution_failure() {
    let scratch = ScratchDirectory::new();
    let report_for = |path: &Path, abort: RawAbort| {
        let (raw_path, spec) = raw_evt3_spec(RawEvidenceInput {
            recording_path: path,
            info: &raw_test_info(),
            model: &CameraModelId::new("prophesee_evk4"),
            configuration: &raw_test_configuration(),
            evt3_state: None,
        })
        .unwrap();
        let writer = RawEvt3Writer::create(&raw_path, spec, RawEvt3PoolConfig::default()).unwrap();
        writer.cancel();
        let receipt = writer.finish();
        RawStopReport {
            path: raw_path,
            sink_detached: true,
            telemetry: NativeRawSinkTelemetry::default(),
            admission_failure: None,
            abort: Some(abort),
            receipt: Some(receipt),
        }
    };
    let bus = Arc::new(OutputBus::default());
    let failure = report_for(
        &scratch.path().join("failure.mcap"),
        RawAbort::Failure("camera read failed".into()),
    );
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let message = apply_raw_stop(&failure, &stats, &bus).expect("failure message");
    assert_eq!(message, "camera read failed");
    {
        let recording = &stats.lock().unwrap().recording;
        assert_eq!(
            recording.raw.outcome(),
            wire::RecordingOutcome::FailedIncomplete
        );
        assert!(!recording.raw.error().unwrap().contains("cancelled"));
    }
    let operator = report_for(
        &scratch.path().join("operator.mcap"),
        RawAbort::Operator("operator stopped capture".into()),
    );
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let message = apply_raw_stop(&operator, &stats, &bus).expect("operator abort message");
    assert!(message.contains("operator stopped capture"));
    assert!(message.contains("raw recording was cancelled"));
    assert_eq!(
        stats.lock().unwrap().recording.raw.outcome(),
        wire::RecordingOutcome::AbortedIncomplete
    );
}

#[test]
fn raw_stop_rejects_complete_receipts_with_aborts_and_sink_loss_on_operator_abort() {
    let scratch = ScratchDirectory::new();
    let bus = Arc::new(OutputBus::default());
    let make_report =
        |path: &Path, abort: Option<RawAbort>, sink_detached: bool, cancel: bool| {
            let (raw_path, spec) = raw_evt3_spec(RawEvidenceInput {
                recording_path: path,
                info: &raw_test_info(),
                model: &CameraModelId::new("prophesee_evk4"),
                configuration: &raw_test_configuration(),
                evt3_state: None,
            })
            .unwrap();
            let writer =
                RawEvt3Writer::create(&raw_path, spec, RawEvt3PoolConfig::default()).unwrap();
            if cancel {
                writer.cancel();
            }
            let receipt = writer.finish();
            RawStopReport {
                path: raw_path,
                sink_detached,
                telemetry: NativeRawSinkTelemetry::default(),
                admission_failure: None,
                abort,
                receipt: Some(receipt),
            }
        };

    for abort in [
        RawAbort::Operator("operator stopped capture".into()),
        RawAbort::Failure("raw execution failed".into()),
    ] {
        let report = make_report(
            &scratch.path().join(format!(
                "abort-complete-{}.mcap",
                matches!(&abort, RawAbort::Operator(_))
            )),
            Some(abort),
            true,
            false,
        );
        assert!(matches!(
            report.receipt.as_ref().map(|receipt| &receipt.outcome),
            Some(RawEvt3Outcome::Complete(_))
        ));
        let stats = Arc::new(Mutex::new(StreamStats::default()));
        let message = apply_raw_stop(&report, &stats, &bus).expect("abort must be incomplete");
        assert!(!message.is_empty());
        let recording = stats.lock().unwrap().recording.clone();
        assert_eq!(
            recording.raw.outcome(),
            wire::RecordingOutcome::FailedIncomplete
        );
        assert!(!recording.raw.finalized());
        assert_eq!(recording.phase(), wire::RecordingPhase::Failed);
    }

    let report = make_report(
        &scratch.path().join("operator-sink-lost.mcap"),
        Some(RawAbort::Operator("operator stopped capture".into())),
        false,
        true,
    );
    assert!(matches!(
        report.receipt.as_ref().map(|receipt| &receipt.outcome),
        Some(RawEvt3Outcome::Incomplete(
            IncompleteReason::Cancelled
        ))
    ));
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let message = apply_raw_stop(&report, &stats, &bus).expect("sink loss must be incomplete");
    assert!(message.contains("operator stopped capture"));
    let recording = stats.lock().unwrap().recording.clone();
    assert_eq!(
        recording.raw.outcome(),
        wire::RecordingOutcome::FailedIncomplete
    );
    assert!(!recording.raw.finalized());
    assert_eq!(recording.phase(), wire::RecordingPhase::Failed);
}

#[test]
fn raw_finalize_failure_is_trial_critical_while_derived_mcap_failure_is_not() {
    let derived_failure = DerivedOutputFailure::finish("MCAP finalization failed");
    let derived_only = recording_finish(
        RawTrialPhase::Complete,
        wire::RecordingOutcome::Completed,
        None,
        None,
        Some(&derived_failure),
    );
    assert_eq!(
        derived_only,
        RecordingFinish::Finalized {
            derived_failure: Some(derived_failure.clone()),
        }
    );
    assert!(derived_only.derived_failure());
    assert!(derived_only.failure_report().is_none());

    let raw_failure_value = RawFinalizeFailure::new(
        RawFinalizeFailureKind::IncompleteEvidence,
        wire::RecordingOutcome::FailedIncomplete,
        "raw EVT3 evidence is incomplete: pool exhausted",
    );
    let raw_failure = recording_finish(
        RawTrialPhase::Incomplete,
        wire::RecordingOutcome::FailedIncomplete,
        Some(&raw_failure_value),
        Some(&derived_failure),
        None,
    );
    assert!(!raw_failure.derived_failure());
    let report = raw_failure.failure_report().expect("trial failure");
    assert!(report.contains("pool exhausted"));
    assert!(report.contains("MCAP finalization failed"));
    let mut recording = RecordingStats {
        raw: RawTrialState::Incomplete {
            path: "trial.evt3".into(),
            bytes_written: 0,
            blocks_admitted: 0,
            blocks_written: 0,
            outcome: wire::RecordingOutcome::FailedIncomplete,
            failure: raw_failure_value.clone(),
        },
        ..RecordingStats::default()
    };
    raw_failure.apply(&mut recording);
    assert_eq!(recording.phase(), wire::RecordingPhase::Failed);
    assert_eq!(
        recording.outcome(),
        wire::RecordingOutcome::FailedIncomplete
    );
    assert!(!recording.finalized());
    assert!(
        recording
            .error_text()
            .as_deref()
            .is_some_and(|error| error.contains("MCAP finalization failed"))
    );

    let legacy_failure = DerivedOutputFailure::finish("writer failed");
    let legacy = recording_finish(
        RawTrialPhase::Absent,
        wire::RecordingOutcome::Unknown,
        None,
        None,
        Some(&legacy_failure),
    );
    assert_eq!(legacy.failure_report().as_deref(), Some("writer failed"));
    assert!(!legacy.derived_failure());
    let mut recording = RecordingStats::default();
    legacy.apply(&mut recording);
    assert_eq!(recording.phase(), wire::RecordingPhase::Failed);
    assert_eq!(
        recording.outcome(),
        wire::RecordingOutcome::FailedIncomplete
    );
    assert!(!recording.finalized());
}

#[test]
fn diagnostics_report_raw_evidence_separately_from_derived_event_output() {
    let mut stats = StreamStats::default();
    stats.recording.path = Some("/scratch/trial.mcap".into());
    stats.recording.raw = RawTrialState::Complete {
        path: "/scratch/trial.evt3".into(),
        bytes_written: 4_096,
        blocks_admitted: 3,
        blocks_written: 3,
    };
    stats.recording.derived = DerivedMcapStats {
        phase: DerivedMcapPhase::Complete,
        path: Some("/scratch/trial.mcap".into()),
        events_written: 1_234,
        triggers_written: 4,
        bytes_written: 7_000,
        ..DerivedMcapStats::default()
    };
    stats.recording.failure = Some(RecordingLifecycleError::DerivedOutput(
        DerivedOutputFailure::finish("MCAP writer failed"),
    ));
    let packet = diagnostics_packet(&stats, 0, 1, 1).unwrap();
    let recording = packet_envelope(&packet)
        .payload_as_diagnostics()
        .unwrap()
        .recording()
        .unwrap();
    assert_eq!(recording.path(), Some("/scratch/trial.mcap"));
    assert_eq!(recording.bytes_written(), 7_000);
    assert!(recording.finalized());
    assert_eq!(recording.outcome(), wire::RecordingOutcome::Completed);
    let raw = recording.raw_evidence().unwrap();
    assert_eq!(raw.phase(), wire::RawEvidencePhase::Complete);
    assert_eq!(raw.path(), Some("/scratch/trial.evt3"));
    assert_eq!(raw.bytes_written(), 4_096);
    assert!(raw.finalized());
    let derived = recording.derived_mcap().unwrap();
    assert_eq!(derived.phase(), wire::DerivedMcapPhase::Complete);
    assert_eq!(derived.path(), Some("/scratch/trial.mcap"));
    assert_eq!(derived.events_written(), 1_234);
    assert_eq!(derived.triggers_written(), 4);
    assert_eq!(derived.bytes_written(), 7_000);
    assert!(derived.finalized());
    assert!(
        recording
            .error()
            .is_some_and(|error| error.contains("derived event MCAP: MCAP writer failed"))
    );
}

#[test]
fn completed_hot_pixel_baseline_is_not_reused_after_apply_or_reopen() {
    let mut evidence = HotPixelEvidenceState::new();
    assert!(matches!(
        evidence.recording_evidence(),
        HotPixelRecordingEvidence::Unavailable("no_completed_baseline")
    ));
    evidence.record(hot_pixel_evidence_fixture());
    let available =
        recording_configuration_snapshot(None, None, evidence.recording_evidence()).unwrap();
    let metadata: BTreeMap<_, _> = available.metadata.iter().cloned().collect();
    assert_eq!(metadata["hot_pixel_baseline_status"], "COMPLETED");
    for (invalidation, reason) in [
        (
            HotPixelEvidenceState::invalidate_for_mask_apply
                as fn(&mut HotPixelEvidenceState),
            "invalidated_by_mask_apply",
        ),
        (
            HotPixelEvidenceState::invalidate_for_camera_reopen
                as fn(&mut HotPixelEvidenceState),
            "invalidated_by_camera_reopen",
        ),
    ] {
        evidence.record(hot_pixel_evidence_fixture());
        invalidation(&mut evidence);
        assert!(matches!(
            evidence.recording_evidence(),
            HotPixelRecordingEvidence::Unavailable(current) if current == reason
        ));
        let snapshot =
            recording_configuration_snapshot(None, None, evidence.recording_evidence()).unwrap();
        let metadata: BTreeMap<_, _> = snapshot.metadata.iter().cloned().collect();
        assert_eq!(metadata["hot_pixel_baseline_status"], "unavailable");
        assert_eq!(metadata["hot_pixel_baseline_missing_reason"], reason);
        assert_eq!(metadata["hot_pixel_baseline_mask_words"], "unavailable");
        assert_eq!(metadata["hot_pixel_baseline_top_candidates"], "unavailable");
    }
}

fn write_hot_pixel_evidence_mcap(
    path: &Path,
    evidence: Option<&HotPixelBaselineEvidence>,
) -> prophesee_events::provenance::RecordingInspection {
    let info = NativeDeviceInfo {
        name: "synthetic-hot-pixel-evidence".into(),
        serial: "hot-pixel-evidence-test".into(),
        width: 32,
        height: 24,
    };
    let mut configuration = recording_configuration_snapshot(
        None,
        None,
        match evidence {
            Some(evidence) => HotPixelRecordingEvidence::Available(evidence),
            None => NO_HOT_PIXEL_EVIDENCE,
        },
    )
    .expect("recording snapshot");
    configuration
        .metadata
        .push(("source_kind".into(), "synthetic".into()));
    assert!(configuration.metadata.len() <= 32);
    let mut recorder = NativeRecorder::start(path, &info, Some(&configuration))
        .expect("start native recording");
    recorder
        .submit(Arc::new(NativeBatch {
            events: vec![native_stream_types::NativeEvent {
                t_us: 1,
                x: 1,
                y: 1,
                on: true,
            }],
            triggers: Vec::new(),
            sensor_clock_us: 1,
            received_at: Instant::now(),
            health: None,
        }))
        .expect("submit recording batch");
    let receipt = recorder.finish().expect("finalize native recording");
    assert_eq!(receipt.events_written, 1);
    prophesee_events::provenance::inspect(path, &AtomicBool::new(false))
        .expect("read back provenance")
}

#[test]
fn real_mcap_recording_configuration_preserves_hot_pixel_baseline_evidence() {
    let scratch = ScratchDirectory::new();
    let path = scratch.path().join("hot-pixel-evidence.mcap");
    let evidence = hot_pixel_evidence_fixture();
    let state = configuration_state_fixture();
    let with_state = recording_configuration_snapshot(
        Some(&state),
        None,
        HotPixelRecordingEvidence::Available(&evidence),
    )
    .unwrap();
    assert!(with_state.metadata.len() <= 32);
    assert!(
        with_state
            .metadata
            .iter()
            .any(|(key, value)| key == "hot_pixel_baseline_status" && value == "COMPLETED")
    );
    let inspection = write_hot_pixel_evidence_mcap(&path, Some(&evidence));
    assert_eq!(
        inspection.completion,
        prophesee_events::provenance::CompletionClassification::Verified
    );
    assert_eq!(inspection.event_count, 1);
    let metadata = inspection
        .configuration_metadata
        .expect("recording configuration metadata");
    assert_eq!(metadata["hot_pixel_baseline_status"], "COMPLETED");
    assert_eq!(
        metadata["hot_pixel_baseline_missing_reason"],
        "not_applicable"
    );
    assert_eq!(metadata["hot_pixel_baseline_generation"], "7");
    assert_eq!(metadata["hot_pixel_baseline_sensor_width"], "320");
    assert_eq!(metadata["hot_pixel_baseline_sensor_height"], "240");
    assert_eq!(metadata["hot_pixel_baseline_window_us"], "2000000");
    assert_eq!(metadata["hot_pixel_baseline_sampled_events"], "5000");
    assert_eq!(metadata["hot_pixel_baseline_median_rate_hz"], "2.500000");
    assert_eq!(
        metadata["hot_pixel_baseline_threshold_rate_hz"],
        "250.000000"
    );
    assert_eq!(metadata["hot_pixel_baseline_candidate_count"], "2");
    assert_eq!(metadata["hot_pixel_baseline_overflow_count"], "3");
    assert_eq!(
        metadata["hot_pixel_baseline_mask_profile"],
        "support=supported,width=320,height=240,maximum_entries=32,code_bits=17,word_count=9,word_bits=64,encoding=row_major_code,index_offset=1"
    );
    assert_eq!(
        metadata["hot_pixel_baseline_detection_profile"],
        "median_multiplier=25,minimum_events=2,candidate_limit=5,baseline_window_us=2000000"
    );
    assert_eq!(
        metadata["hot_pixel_baseline_top_candidates"],
        "1,3,2,1200,600.000000;2,4,1,42,21.000000"
    );
    let words = metadata["hot_pixel_baseline_mask_words"]
        .split(',')
        .map(|word| u64::from_str_radix(word, 16).expect("mask word hex"))
        .collect::<Vec<_>>();
    assert_eq!(words.len(), ALTERNATE_TEST_PIXEL_MASK_PROFILE.word_count);
    assert_eq!(words[0], 644 | (325 << 17));
    assert!(words[1..].iter().all(|word| *word == 0));
}

#[test]
fn real_mcap_without_a_report_records_explicit_unavailable_evidence() {
    let scratch = ScratchDirectory::new();
    let path = scratch.path().join("hot-pixel-evidence-unavailable.mcap");
    let inspection = write_hot_pixel_evidence_mcap(&path, None);
    assert_eq!(
        inspection.completion,
        prophesee_events::provenance::CompletionClassification::Verified
    );
    let metadata = inspection
        .configuration_metadata
        .expect("recording configuration metadata");
    assert_eq!(metadata["hot_pixel_baseline_status"], "unavailable");
    assert_eq!(
        metadata["hot_pixel_baseline_missing_reason"],
        "no_completed_baseline"
    );
    for key in [
        "hot_pixel_baseline_generation",
        "hot_pixel_baseline_sensor_width",
        "hot_pixel_baseline_sensor_height",
        "hot_pixel_baseline_window_us",
        "hot_pixel_baseline_sampled_events",
        "hot_pixel_baseline_median_rate_hz",
        "hot_pixel_baseline_threshold_rate_hz",
        "hot_pixel_baseline_candidate_count",
        "hot_pixel_baseline_overflow_count",
        "hot_pixel_baseline_mask_profile",
        "hot_pixel_baseline_detection_profile",
        "hot_pixel_baseline_mask_words",
        "hot_pixel_baseline_top_candidates",
    ] {
        assert_eq!(metadata[key], "unavailable", "{key} fabricated a value");
        assert_ne!(metadata[key], "0");
    }
}

#[test]
fn real_writer_failure_latches_admission_and_reports_one_cause() {
    let scratch = ScratchDirectory::new();
    let path = scratch
        .path()
        .join("invalid-coordinate-synthetic-fixture.mcap");
    let info = NativeDeviceInfo {
        name: "synthetic-labeled-fixture".into(),
        serial: "recorder-failure-test".into(),
        width: 32,
        height: 24,
    };
    let configuration = native_stream_types::NativeRecordingConfiguration {
        attachments: Vec::new(),
        metadata: vec![("source_kind".into(), "synthetic".into())],
    };
    let mut active = NativeRecorder::start(&path, &info, Some(&configuration)).unwrap();
    active
        .submit(Arc::new(NativeBatch {
            events: vec![native_stream_types::NativeEvent {
                t_us: 1,
                x: 32,
                y: 0,
                on: true,
            }],
            triggers: Vec::new(),
            sensor_clock_us: 1,
            received_at: Instant::now(),
            health: None,
        }))
        .unwrap();
    let mut recorder = Some(active);
    let queue = Arc::new(RecorderQueue::new());
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    stats.lock().unwrap().recording.path = Some(path.to_string_lossy().into_owned());
    let bus = Arc::new(OutputBus::default());
    finish_recording(&mut recorder, &stats, &queue, &bus, None);

    let failure = queue.admission_failure().expect("writer failure is sticky");
    assert!(failure.contains("exceeds device geometry"));
    assert!(queue.take_unreported_failure().is_none());
    let (retained, report) = queue.latch_failure("later submission failed".into());
    assert_eq!(retained, failure);
    assert!(!report);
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
    let recording = stats.lock().unwrap().recording.clone();
    assert_eq!(recording.phase(), wire::RecordingPhase::Failed);
    assert_eq!(recording.error_text().as_deref(), Some(failure.as_str()));
    assert!(!recording.finalized());
    assert!(recorder.is_none());
    assert_eq!(recording.path.as_deref(), path.to_str());
    assert_eq!(
        recording.derived.bytes_written,
        std::fs::metadata(&path).unwrap().len()
    );
    assert!(recording.derived.bytes_written > 0);

    bus.close();
    let mut error_categories = Vec::new();
    while let Some(item) = bus.wait_next() {
        if let OutputItem::Packet(packet) = item {
            let envelope = packet_envelope(&packet);
            if let Some(error) = envelope.payload_as_session_error() {
                error_categories.push(error.category().unwrap().to_owned());
            }
        }
    }
    assert_eq!(error_categories, vec!["recording_finish"]);
}

#[test]
fn driver_call_returned_blocks_recording_until_a_fresh_applied_shadow_exists() {
    let pending = pending_configuration_fixture();
    let returned =
        native_configuration::driver_call_returned_state(pending.requested, &pending.previous);
    let queue = RecorderQueue::new();
    let path = PathBuf::from("synthetic-boundary-fixture.mcap");
    let error = queue_recording_start_typed(
        &queue,
        &path,
        &SensorCall::Idle,
        Some(&returned),
        None,
        false,
    )
    .expect_err("driver-returned configuration blocks recording start");
    assert!(matches!(
        &error,
        RecordingStartQueueError::Configuration {
            source: crate::camera_configuration::RecordingConfigurationError::UnappliedConfiguration
        }
    ));
    let cause = std::error::Error::source(&error)
        .and_then(|source| source.downcast_ref::<RecordingConfigurationError>());
    assert!(matches!(
        cause,
        Some(RecordingConfigurationError::UnappliedConfiguration)
    ));
    assert!(queue.state.lock().expect("recorder queue state lock").core.is_empty());
    let mut reopened = returned.clone();
    reopened.session_generation += 1;
    reopened.request_id = 1;
    reopened.acknowledged_request_id = 1;
    reopened.recording.session_generation = reopened.session_generation;
    reopened.current = Some(reopened.requested.clone());
    reopened.applied = Some(reopened.requested.clone());
    reopened.apply_status = wire::ApplyStatus::AppliedUnverified;
    assert!(
        queue_recording_start_typed(&queue, &path, &SensorCall::Idle, Some(&reopened), None, false)
            .is_ok()
    );
    assert_eq!(reopened.readback_mode, wire::ReadbackMode::Unavailable);
}

#[test]
fn asynchronous_last_batch_failure_wakes_the_bridge_without_another_command() {
    let scratch = ScratchDirectory::new();
    let queue = Arc::new(RecorderQueue::new());
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = Arc::new(OutputBus::default());
    queue
        .push_control(unavailable_recording_start(
            scratch.path().join("invalid-synthetic.mcap"),
        ))
        .unwrap();
    queue
        .push_batch(Arc::new(NativeBatch {
            events: vec![native_stream_types::NativeEvent {
                t_us: 1,
                x: 8,
                y: 0,
                on: true,
            }],
            triggers: Vec::new(),
            sensor_clock_us: 1,
            received_at: Instant::now(),
            health: None,
        }))
        .unwrap();
    let worker = {
        let queue = Arc::clone(&queue);
        let stats = Arc::clone(&stats);
        let bus = Arc::clone(&bus);
        thread::spawn(move || {
            recorder_worker(
                NativeDeviceInfo {
                    name: "synthetic-last-batch-failure".into(),
                    serial: "no-camera".into(),
                    width: 8,
                    height: 8,
                },
                queue,
                stats,
                bus,
            )
        })
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut failure_packet = None;
    while Instant::now() < deadline {
        match bus.wait_next_timeout(Duration::from_millis(50)) {
            Some(OutputItem::Packet(packet)) => {
                if packet_envelope(&packet).payload_type() == wire::Payload::SessionError {
                    failure_packet = Some(packet);
                    break;
                }
            }
            Some(OutputItem::Diagnostics(ticket)) => bus.complete_diagnostics(ticket),
            None => {}
        }
    }
    assert!(
        failure_packet.is_some(),
        "asynchronous writer failure must wake the idle bridge"
    );
    assert_eq!(
        stats.lock().unwrap().recording.phase(),
        wire::RecordingPhase::Failed
    );
    assert!(
        queue
            .admission_failure()
            .unwrap()
            .contains("exceeds device geometry")
    );
    queue.close_for_shutdown(None);
    worker.join().unwrap();
    assert_eq!(stats.lock().unwrap().recording.derived.queue_bytes, 0);
    assert!(!stats.lock().unwrap().recording.finalized());
}

#[test]
fn output_error_unwinds_through_worker_cleanup_and_finalizes_an_incomplete_record() {
    fn saturated_output(workers: CaptureWorkers, bus: &OutputBus) -> Result<(), OutputError> {
        let _workers = workers;
        bus.publish_critical(vec![0])?;
        Ok(())
    }
    let scratch = ScratchDirectory::new();
    let path = scratch.path().join("output-failure-synthetic.mcap");
    let queue = Arc::new(RecorderQueue::new());
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = Arc::new(OutputBus::default());
    let info = NativeDeviceInfo {
        name: "synthetic-output-failure".into(),
        serial: "no-camera".into(),
        width: 32,
        height: 24,
    };
    for _ in 0..OUTPUT_CONTROL_LIMIT {
        bus.publish_critical(ready_packet(&info, 0).unwrap()).unwrap();
    }
    queue
        .push_control(unavailable_recording_start(path.clone()))
        .unwrap();
    queue.push_batch(oversized_for_queue_batch(100)).unwrap();
    let preview_input = Arc::new(LatestSlot::<PreviewInput>::new());
    let preview_finished = Arc::new(AtomicBool::new(false));
    let preview = {
        let input = Arc::clone(&preview_input);
        let finished = Arc::clone(&preview_finished);
        thread::spawn(move || {
            while input.wait_take().is_some() {}
            finished.store(true, Ordering::Release);
        })
    };
    let recording = {
        let queue = Arc::clone(&queue);
        let stats = Arc::clone(&stats);
        let bus = Arc::clone(&bus);
        thread::spawn(move || recorder_worker(info, queue, stats, bus))
    };
    let workers = CaptureWorkers {
        preview_input,
        recording_input: Arc::clone(&queue),
        preview: Some(preview),
        recording: Some(recording),
    };
    let error = saturated_output(workers, &bus)
        .expect_err("saturated output must reject the critical packet");
    assert!(error.to_string().contains("queue is full"));
    assert!(preview_finished.load(Ordering::Acquire));
    let recording = stats.lock().unwrap().recording.clone();
    assert_eq!(recording.phase(), wire::RecordingPhase::Failed);
    assert!(!recording.finalized());
    assert_eq!(
        recording.derived.events_written,
        MAX_NATIVE_BATCH_EVENTS as u64
    );
    assert_eq!(recording.derived.queue_bytes, 0);
    assert_eq!(
        recording.derived.bytes_written,
        std::fs::metadata(&path).unwrap().len()
    );
    assert!(
        std::fs::read(path)
            .unwrap()
            .windows(b"completion.pcapmsg".len())
            .any(|window| window == b"completion.pcapmsg")
    );
    assert_eq!(
        queue.state.lock().expect("recorder queue state lock").core.lifecycle(),
        QueueLifecycle::Closed
    );
}

#[test]
fn recording_lifecycle_errors_map_to_explicit_categories_and_scopes() {
    use crate::diagnostic_category::DiagnosticCategory;
    use native_recording::{NativeRecordingFailureKind, NativeRecordingFinalizeError};

    let start = RecordingStartFailure::new(RecordingStartFailureKind::Destination, "exists");
    assert_eq!(start.category(), DiagnosticCategory::RecordingStart);
    assert_eq!(start.scope(), RecordingFailureScope::TrialCritical);

    let raw_cancel = RawFinalizeFailure::new(
        RawFinalizeFailureKind::OperatorAbort,
        wire::RecordingOutcome::AbortedIncomplete,
        "operator stopped",
    );
    assert_eq!(raw_cancel.category(), DiagnosticCategory::RecordingAbort);
    let raw_failure = RawFinalizeFailure::new(
        RawFinalizeFailureKind::AdmissionFailure,
        wire::RecordingOutcome::FailedIncomplete,
        "raw admission overflow",
    );
    assert_eq!(raw_failure.category(), DiagnosticCategory::RecordingRawFinalize);
    assert_eq!(raw_failure.scope(), RecordingFailureScope::TrialCritical);

    let disk_full_error = NativeRecordingFinalizeError::Failed {
        message: "disk full".into(),
        source: None,
    };
    let disk_full = DerivedOutputFailure::from_finalize_error(&disk_full_error, "disk full");
    assert_eq!(disk_full.category(), DiagnosticCategory::RecordingFinish);
    assert_eq!(
        disk_full.finalize_failure_kind(),
        Some(NativeFinalizeFailureKind::Failed)
    );
    assert_eq!(disk_full.scope(), RecordingFailureScope::DerivedOnly);
    let admission = DerivedOutputFailure::admission("live MCAP overflow");
    assert_eq!(admission.category(), DiagnosticCategory::RecordingOverflow);
    assert_eq!(
        admission.native_failure_kind(),
        Some(NativeRecordingFailureKind::Admission)
    );
    let submit = DerivedOutputFailure::submit("writer failed");
    assert_eq!(submit.category(), DiagnosticCategory::RecordingSubmit);
    let recovery = DerivedOutputFailure::recovery("raw derivation failed");
    assert_eq!(recovery.category(), DiagnosticCategory::RecordingDerivedOutput);
    assert_eq!(recovery.scope(), RecordingFailureScope::DerivedOnly);
    let piezo = DerivedOutputFailure::piezo_spool("spool failed");
    assert_eq!(piezo.category(), DiagnosticCategory::PiezoSpool);

    let camera = CameraTerminalFailure::categorized(
        DiagnosticCategory::CameraConfiguration,
        "configuration rejected",
    );
    assert_eq!(camera.kind(), CameraTerminalFailureKind::Configuration);
    assert_eq!(camera.category(), DiagnosticCategory::CameraConfiguration);
    assert_eq!(camera.scope(), RecordingFailureScope::TrialCritical);
    let wrapped = RecordingLifecycleError::from(camera);
    assert_eq!(wrapped.category(), DiagnosticCategory::CameraConfiguration);
    assert_eq!(wrapped.scope(), RecordingFailureScope::TrialCritical);
}

#[test]
fn diagnostics_map_typed_lifecycle_failures_to_separate_protocol_fields() {
    use crate::diagnostic_category::DiagnosticCategory;

    let raw_failure = RawFinalizeFailure::new(
        RawFinalizeFailureKind::AdmissionFailure,
        wire::RecordingOutcome::FailedIncomplete,
        "raw admission overflow",
    );
    let derived_failure = DerivedOutputFailure::submit("live MCAP submit failed");
    let mut stats = StreamStats::default();
    stats.recording.path = Some("trial.mcap".into());
    stats.recording.raw = RawTrialState::Incomplete {
        path: "trial.evt3".into(),
        bytes_written: 0,
        blocks_admitted: 0,
        blocks_written: 0,
        outcome: wire::RecordingOutcome::FailedIncomplete,
        failure: raw_failure,
    };
    stats.recording.derived.phase = DerivedMcapPhase::LiveUnavailable;
    stats.recording.derived.failure = Some(derived_failure.clone());
    stats.recording.failure = Some(RecordingLifecycleError::DerivedOutput(derived_failure));
    let packet = diagnostics_packet(&stats, 0, 1, 1).unwrap();
    let recording = packet_envelope(&packet)
        .payload_as_diagnostics()
        .unwrap()
        .recording()
        .unwrap();
    assert_eq!(recording.phase(), wire::RecordingPhase::Failed);
    assert_eq!(recording.outcome(), wire::RecordingOutcome::FailedIncomplete);
    assert_eq!(
        recording.error_category(),
        Some(DiagnosticCategory::RecordingRawFinalize.as_str())
    );
    assert_eq!(
        recording.raw_evidence().unwrap().error_category(),
        Some(DiagnosticCategory::RecordingRawFinalize.as_str())
    );
    assert_eq!(
        recording.derived_mcap().unwrap().error_category(),
        Some(DiagnosticCategory::RecordingSubmit.as_str())
    );

    let mut live = StreamStats::default();
    live.recording.path = Some("trial.mcap".into());
    live.recording.raw = RawTrialState::active("trial.evt3".into());
    live.recording
        .note_derived_failure(DerivedOutputFailure::submit("live MCAP write failed"));
    let packet = diagnostics_packet(&live, 0, 1, 1).unwrap();
    let recording = packet_envelope(&packet)
        .payload_as_diagnostics()
        .unwrap()
        .recording()
        .unwrap();
    assert_eq!(recording.phase(), wire::RecordingPhase::Recording);
    assert_eq!(recording.outcome(), wire::RecordingOutcome::Unknown);
    assert_eq!(
        recording.error_category(),
        Some(DiagnosticCategory::RecordingSubmit.as_str())
    );
    assert_eq!(recording.raw_evidence().unwrap().error(), None);
    assert_eq!(recording.raw_evidence().unwrap().error_category(), None);
    assert_eq!(
        recording.derived_mcap().unwrap().error_category(),
        Some(DiagnosticCategory::RecordingSubmit.as_str())
    );

    let mut recovered = StreamStats::default();
    recovered.recording.path = Some("trial.mcap".into());
    recovered.recording.raw = RawTrialState::Complete {
        path: "trial.evt3".into(),
        bytes_written: 16,
        blocks_admitted: 1,
        blocks_written: 1,
    };
    let recovery_failure = DerivedOutputFailure::recovery("raw derivation failed");
    recovered.recording.derived.derivation_failed(recovery_failure.clone());
    recovered.recording.failure =
        Some(RecordingLifecycleError::DerivedOutput(recovery_failure));
    let packet = diagnostics_packet(&recovered, 0, 1, 1).unwrap();
    let recording = packet_envelope(&packet)
        .payload_as_diagnostics()
        .unwrap()
        .recording()
        .unwrap();
    assert_eq!(recording.phase(), wire::RecordingPhase::Completed);
    assert_eq!(recording.outcome(), wire::RecordingOutcome::Completed);
    assert!(recording.finalized());
    assert_eq!(
        recording.error_category(),
        Some(DiagnosticCategory::RecordingDerivedOutput.as_str())
    );
    let raw = recording.raw_evidence().unwrap();
    assert!(raw.finalized());
    assert_eq!(raw.error(), None);
    assert_eq!(raw.error_category(), None);
    let derived = recording.derived_mcap().unwrap();
    assert_eq!(derived.phase(), wire::DerivedMcapPhase::Unavailable);
    assert_eq!(
        derived.error_category(),
        Some(DiagnosticCategory::RecordingDerivedOutput.as_str())
    );
}

#[test]
fn raw_finalize_failure_is_applied_before_derived_stop_is_queued() {
    use crate::diagnostic_category::DiagnosticCategory;

    let scratch = ScratchDirectory::new();
    let destination = scratch.path().join("stop-ordering.mcap");
    let session = RawRecordingSession::create(RawEvidenceInput {
        recording_path: &destination,
        info: &raw_test_info(),
        model: &CameraModelId::new("prophesee_evk4"),
        configuration: &raw_test_configuration(),
        evt3_state: None,
    })
    .unwrap();
    let stop = session.stop(
        || true,
        || (NativeRawSinkTelemetry::default(), None),
        Some(RawAbort::Failure("raw finalize failed".into())),
    );
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let queue = Arc::new(RecorderQueue::new());
    let bus = Arc::new(OutputBus::default());
    finish_raw_recording(stop, &stats, &queue, &bus);
    let recording = stats.lock().unwrap().recording.clone();
    let raw_failure = recording
        .raw
        .failure()
        .expect("typed raw finalize failure");
    assert_eq!(raw_failure.kind(), RawFinalizeFailureKind::ExecutionAbort);
    assert_eq!(raw_failure.category(), DiagnosticCategory::RecordingRawFinalize);
    assert_eq!(recording.phase(), wire::RecordingPhase::Failed);
    assert_eq!(
        recording.failure_scope(),
        Some(RecordingFailureScope::TrialCritical)
    );
    let mut queued = queue.state.lock().expect("recorder queue state lock");
    let popped = queued.core.pop();
    assert_eq!(queued.core.pending_control_operations(), 1);
    assert!(matches!(
        popped,
        Some(RecorderInput::Abort(message)) if message == "raw finalize failed"
    ));
}
