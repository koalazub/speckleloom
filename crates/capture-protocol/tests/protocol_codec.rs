use capture_protocol_core::{
    AcquisitionReport, CommandKind, CommonMessage, DeviceDescriptor, DiagnosticsReport,
    DisplayAdjustmentReport, FramePacket, HotPixelBaselineReport, HotPixelCandidateReport,
    HotPixelProfileState, PixelProfileError, PreviewReport, ProtocolError, RecordingReport,
    Source, VisualizationReport, configuration, decode_hot_pixel_baseline_report,
    decode_size_prefixed, encode_command, encode_device_list, encode_diagnostics,
    encode_frame_packet, encode_hot_pixel_baseline_command, encode_hot_pixel_baseline_report,
    encode_piezo_batch, encode_session_error, encode_session_finished, encode_session_ready,
    read_message, read_packet, recording_context, wire,
};
use flatbuffers::FlatBufferBuilder;
use native_stream_types::{
    EVK4_HOT_PIXEL_PROFILE, FrameGeometryError, GeometryAxis, HotPixelDetectionProfile,
    HotPixelProfile, MAX_NATIVE_PREVIEW_EDGE, MAX_SENSOR_EDGE_PX, MAX_SENSOR_PIXELS, PiezoBatch,
    PiezoCodecError, PiezoSample, PixelMaskEncoding, PixelMaskProfile, PixelMaskProfileError,
    PreviewEdgeError, SensorGeometryError,
};
use std::time::Duration;

fn device(name: &str, serial: &str) -> DeviceDescriptor {
    DeviceDescriptor {
        name: name.to_owned(),
        serial: serial.to_owned(),
        width: 1_280,
        height: 720,
        error: None,
    }
}

fn frame_packet(sequence: u64, width: u32, height: u32, pixels: &[u8]) -> FramePacket<'_> {
    FramePacket {
        sequence,
        width,
        height,
        sensor_width: 1_280,
        sensor_height: 720,
        sensor_clock_us: 77,
        pixels,
    }
}

fn diagnostics_report() -> DiagnosticsReport {
    DiagnosticsReport {
        acquisition: AcquisitionReport {
            sensor_clock_us: 1_000,
            total_events: 42,
            positive_events: 30,
            negative_events: 12,
            total_rate_hz: 1_000.5,
            positive_rate_hz: 700.25,
            negative_rate_hz: 300.25,
            backlog: 7,
            dropped_packets: 3,
            dropped_packets_available: true,
            delivery_latency_ms: 1.5,
            driver_status_available: true,
            representative_window: Some(capture_protocol_core::RepresentativeEventWindowReport {
                bucket_duration_us: 200_000,
                window_duration_us: 400_000,
                total_events: 42,
                positive_events: 30,
                negative_events: 12,
                total_rate_hz: 105_000.0,
                positive_rate_hz: 75_000.0,
                negative_rate_hz: 30_000.0,
                buckets: vec![
                    capture_protocol_core::RepresentativeEventWindowBucketReport {
                        start_us: 200_000,
                        total_events: 20,
                        positive_events: 14,
                        negative_events: 6,
                    },
                    capture_protocol_core::RepresentativeEventWindowBucketReport {
                        start_us: 400_000,
                        total_events: 22,
                        positive_events: 16,
                        negative_events: 6,
                    },
                ],
            }),
        },
        recording: RecordingReport {
            phase: wire::RecordingPhase::Recording,
            path: Some("/tmp/run.mcap".to_owned()),
            bytes_written: 1_048_576,
            events_written: 42,
            triggers_written: 2,
            queue_bytes: 4_096,
            finalized: false,
            error: None,
            error_category: None,
            outcome: wire::RecordingOutcome::Unknown,
            raw_evidence: capture_protocol_core::RawEvidenceReport {
                phase: wire::RawEvidencePhase::Recording,
                path: Some("/tmp/run.evt3".to_owned()),
                bytes_written: 2_097_152,
                blocks_written: 12,
                blocks_admitted: 12,
                finalized: false,
                error: None,
                error_category: None,
            },
            derived_mcap: capture_protocol_core::DerivedMcapReport {
                phase: wire::DerivedMcapPhase::Live,
                path: Some("/tmp/run.mcap".to_owned()),
                events_written: 42,
                triggers_written: 2,
                bytes_written: 1_048_576,
                queue_bytes: 4_096,
                queue_high_water_bytes: 8_192,
                live_failures: 0,
                admission_failures: 0,
                recovery_attempts: 0,
                derivation_elapsed_ms: 0,
                finalized: false,
                error: None,
                error_category: None,
                piezo_samples_written: 5,
            },
        },
        preview: PreviewReport {
            sequence: 9,
            fps: 59.5,
            accumulation_ms: 50,
            paused: false,
            skipped_batches: 3,
            processing_ms: 8.25,
            display_adjustment: Some(DisplayAdjustmentReport {
                applied_accumulation_ms: 50,
                mode: wire::DisplayMode::Automatic,
                preset: wire::DisplayPreset::Balanced,
                reason: wire::DisplayAdjustmentReason::TargetEventCount,
                provenance: wire::DisplayAdjustmentProvenance::ApplicationPolicy,
                observed_batches: Some(24),
                median_events_per_us: Some(0.75),
            }),
        },
        visualization: VisualizationReport {
            phase: wire::VisualizationPhase::Connected,
            sampled_events: 400,
            skipped_batches: 1,
            queue_bytes: 2_048,
            error: None,
        },
        piezo: capture_protocol_core::PiezoReport {
            phase: wire::PiezoPhase::Streaming,
            port: Some("/dev/cu.usbmodem1101".to_owned()),
            message: None,
            samples_received: 5,
        },
        session_generation: 77,
        diagnostic_sequence: 19,
    }
}

#[test]
fn common_envelopes_round_trip_with_typed_fields()
-> Result<(), Box<dyn std::error::Error>> {
    let camera = device("Prophesee EVK4", "camera-serial");
    let ready = encode_session_ready(Source::Camera, Some(&camera), 123)?;
    assert_eq!(
        decode_size_prefixed(&ready, &mut 0)?,
        CommonMessage::Ready {
            source: Source::Camera,
            device: Some(camera.clone()),
            sensor_clock_us: 123,
        }
    );

    let list = encode_device_list(&[
        camera.clone(),
        DeviceDescriptor {
            error: Some("open failed".to_owned()),
            ..device("Prophesee EVK4", "offline-serial")
        },
    ])?;
    let CommonMessage::Devices(devices) = decode_size_prefixed(&list, &mut 0)? else {
        return Err("device list expected".into());
    };
    assert_eq!(
        devices,
        vec![
            capture_protocol_core::DeviceStatus::Connected(capture_protocol_core::DeviceIdentity {
                model: "Prophesee EVK4".to_owned(),
                serial: "camera-serial".to_owned(),
            }),
            capture_protocol_core::DeviceStatus::Disconnected {
                identity: capture_protocol_core::DeviceIdentity {
                    model: "Prophesee EVK4".to_owned(),
                    serial: "offline-serial".to_owned(),
                },
                error: Some("open failed".to_owned()),
            },
        ]
    );

    let error = encode_session_error("acquisition", "camera failed")?;
    assert_eq!(
        decode_size_prefixed(&error, &mut 0)?,
        CommonMessage::Error {
            category: "acquisition".to_owned(),
            message: "camera failed".to_owned(),
        }
    );

    let finished = encode_session_finished(42, 1.25, Some("stopped"))?;
    assert_eq!(
        decode_size_prefixed(&finished, &mut 0)?,
        CommonMessage::Finished {
            total_events: 42,
            elapsed_seconds: 1.25,
            error: Some("stopped".to_owned()),
        }
    );

    let command = encode_command(CommandKind::StartRecording, "/tmp/run.mcap", 50)?;
    let CommonMessage::Command(command) = decode_size_prefixed(&command, &mut 0)? else {
        return Err("command expected".into());
    };
    assert_eq!(command.kind, wire::CommandKind::StartRecording);
    assert_eq!(command.path, "/tmp/run.mcap");
    assert_eq!(command.accumulation_ms, 50);
    assert!(command.recording_context.is_none());

    let context = recording_context::RecordingContext::default();
    let with_context = recording_context::encode_start_recording("/tmp/run.mcap", 50, &context)?;
    let CommonMessage::Command(command) = decode_size_prefixed(&with_context, &mut 0)? else {
        return Err("command expected".into());
    };
    assert_eq!(command.recording_context, Some(context));
    Ok(())
}

#[test]
fn command_kinds_and_labels_cover_every_wire_kind()
-> Result<(), Box<dyn std::error::Error>> {
    let covered = [
        (
            CommandKind::StartRecording,
            wire::CommandKind::StartRecording,
            "Start recording",
        ),
        (
            CommandKind::StopRecording,
            wire::CommandKind::StopRecording,
            "Stop recording",
        ),
        (
            CommandKind::PausePreview,
            wire::CommandKind::PausePreview,
            "Pause preview",
        ),
        (
            CommandKind::ResumePreview,
            wire::CommandKind::ResumePreview,
            "Resume preview",
        ),
        (
            CommandKind::Shutdown,
            wire::CommandKind::Shutdown,
            "Shutdown",
        ),
        (
            CommandKind::EnableRerun,
            wire::CommandKind::EnableRerun,
            "Open in Rerun",
        ),
        (
            CommandKind::DisableRerun,
            wire::CommandKind::DisableRerun,
            "Disconnect Rerun",
        ),
        (
            CommandKind::StartHotPixelBaseline,
            wire::CommandKind::StartHotPixelBaseline,
            "Measure hot pixels",
        ),
        (
            CommandKind::StopHotPixelBaseline,
            wire::CommandKind::StopHotPixelBaseline,
            "Finish hot-pixel measurement",
        ),
        (
            CommandKind::ReconnectPiezo,
            wire::CommandKind::ReconnectPiezo,
            "Reconnect piezo",
        ),
    ];
    for wire_kind in wire::CommandKind::ENUM_VALUES {
        assert!(
            covered.iter().any(|(_, kind, _)| kind == wire_kind),
            "uncovered wire command kind {wire_kind:?}"
        );
    }
    assert_eq!(covered.len(), wire::CommandKind::ENUM_VALUES.len());
    for (kind, wire_kind, label) in covered {
        assert_eq!(kind.wire_kind(), wire_kind);
        assert_eq!(CommandKind::from_wire(wire_kind), Some(kind));
        assert_eq!(kind.label(), label);
        let packet = match kind {
            CommandKind::StartRecording => encode_command(kind, "/tmp/run.mcap", 50)?,
            CommandKind::StartHotPixelBaseline | CommandKind::StopHotPixelBaseline => {
                encode_hot_pixel_baseline_command(kind, 7)?
            }
            _ => encode_command(kind, "", 0)?,
        };
        let CommonMessage::Command(decoded) = decode_size_prefixed(&packet, &mut 0)? else {
            return Err("command expected".into());
        };
        assert_eq!(decoded.semantic_kind(), Some(kind));
        let spec = capture_protocol_core::CommandSpec::try_from(&decoded)?;
        assert_eq!(spec.kind(), kind);
    }
    assert_eq!(CommandKind::from_wire(wire::raw::CommandKind(250)), None);
    assert_eq!(
        CommandKind::try_from(wire::raw::CommandKind(250)),
        Err(capture_protocol_core::UnknownWireEnum {
            enum_name: "CommandKind",
            raw: 250,
        })
    );
    Ok(())
}

#[test]
fn closed_command_spec_rejects_invalid_wire_combinations()
-> Result<(), Box<dyn std::error::Error>> {
    let mut builder = FlatBufferBuilder::new();
    let command = wire::Command::create(
        &mut builder,
        &wire::CommandArgs {
            kind: wire::raw::CommandKind(250),
            ..Default::default()
        },
    );
    builder.finish(command, None);
    let command = flatbuffers::root::<wire::Command<'_>>(builder.finished_data())?;
    assert_eq!(
        capture_protocol_core::CommandSpec::try_from(command),
        Err(ProtocolError::InvalidCommand)
    );
    let invalid_path = encode_command(CommandKind::Shutdown, "/unexpected", 0)?;
    let envelope = capture_protocol_core::decode_envelope(&invalid_path)?;
    let command = envelope
        .payload_as_command()
        .ok_or("command payload expected")?;
    assert_eq!(
        capture_protocol_core::decode_command(command),
        Err(ProtocolError::InvalidCommand)
    );
    let zero_generation = encode_command(CommandKind::StartHotPixelBaseline, "", 0)?;
    let envelope = capture_protocol_core::decode_envelope(&zero_generation)?;
    let command = envelope
        .payload_as_command()
        .ok_or("command payload expected")?;
    assert_eq!(
        capture_protocol_core::decode_command(command),
        Err(ProtocolError::InvalidCommand)
    );
    Ok(())
}

#[test]
fn diagnostics_round_trip_preserves_availability_and_display_adjustment()
-> Result<(), Box<dyn std::error::Error>> {
    let report = diagnostics_report();
    let packet = encode_diagnostics(&report)?;
    let CommonMessage::Diagnostics(decoded) = decode_size_prefixed(&packet, &mut 0)? else {
        return Err("diagnostics expected".into());
    };
    assert_eq!(decoded.acquisition.sensor_clock_us, Some(1_000));
    assert_eq!(decoded.acquisition.total_events, Some(42));
    assert!(decoded.acquisition.driver_status_available);
    assert_eq!(decoded.acquisition.backlog, Some(7));
    assert_eq!(decoded.acquisition.dropped_packets, Some(3));
    assert!(decoded.acquisition.dropped_packets_available);
    assert_eq!(decoded.acquisition.delivery_latency_ms, Some(1.5));
    let window = decoded
        .acquisition
        .representative_window
        .as_ref()
        .ok_or("representative event window")?;
    assert_eq!(window.bucket_duration_us, 200_000);
    assert_eq!(window.window_duration_us, 400_000);
    assert_eq!(window.total_events, 42);
    assert_eq!(window.positive_events, 30);
    assert_eq!(window.negative_events, 12);
    assert_eq!(window.total_rate_hz, 105_000.0);
    assert_eq!(window.buckets.len(), 2);
    assert_eq!(
        window.buckets.first().ok_or("first bucket")?.start_us,
        200_000
    );
    assert_eq!(
        window
            .buckets
            .get(1)
            .ok_or("second bucket")?
            .positive_events,
        16
    );
    assert_eq!(
        decoded.recording.phase,
        Some(wire::RecordingPhase::Recording)
    );
    assert_eq!(decoded.recording.path.as_deref(), Some("/tmp/run.mcap"));
    assert_eq!(decoded.recording.queue_bytes, Some(4_096));
    assert!(!decoded.recording.finalized);
    assert_eq!(
        decoded.recording.raw_evidence.phase,
        Some(wire::RawEvidencePhase::Recording)
    );
    assert_eq!(
        decoded.recording.raw_evidence.path.as_deref(),
        Some("/tmp/run.evt3")
    );
    assert_eq!(
        decoded.recording.raw_evidence.bytes_written,
        Some(2_097_152)
    );
    assert_eq!(decoded.recording.raw_evidence.blocks_written, Some(12));
    assert_eq!(decoded.recording.raw_evidence.blocks_admitted, Some(12));
    assert!(!decoded.recording.raw_evidence.finalized);
    assert_eq!(
        decoded.recording.derived_mcap.phase,
        Some(wire::DerivedMcapPhase::Live)
    );
    assert_eq!(
        decoded.recording.derived_mcap.path.as_deref(),
        Some("/tmp/run.mcap")
    );
    assert_eq!(decoded.recording.derived_mcap.events_written, Some(42));
    assert_eq!(decoded.recording.derived_mcap.triggers_written, Some(2));
    assert_eq!(
        decoded.recording.derived_mcap.queue_high_water_bytes,
        Some(8_192)
    );
    assert_eq!(decoded.recording.derived_mcap.live_failures, Some(0));
    assert_eq!(decoded.recording.derived_mcap.admission_failures, Some(0));
    assert_eq!(decoded.recording.derived_mcap.recovery_attempts, 0);
    assert!(!decoded.recording.derived_mcap.finalized);
    assert_eq!(decoded.preview.sequence, Some(9));
    assert_eq!(decoded.preview.fps, Some(59.5));
    let adjustment = decoded
        .preview
        .display_adjustment
        .as_ref()
        .ok_or("display adjustment")?;
    assert_eq!(adjustment.applied_accumulation_ms, 50);
    assert_eq!(adjustment.mode, wire::DisplayMode::Automatic);
    assert_eq!(
        adjustment.reason,
        wire::DisplayAdjustmentReason::TargetEventCount
    );
    assert_eq!(adjustment.observed_batches, Some(24));
    assert_eq!(adjustment.median_events_per_us, Some(0.75));
    assert_eq!(
        decoded.visualization.phase,
        Some(wire::VisualizationPhase::Connected)
    );
    assert_eq!(decoded.visualization.sampled_events, Some(400));
    assert_eq!(decoded.piezo.phase, Some(wire::PiezoPhase::Streaming));
    assert_eq!(decoded.piezo.port.as_deref(), Some("/dev/cu.usbmodem1101"));
    assert_eq!(decoded.piezo.samples_received, Some(5));
    assert_eq!(
        decoded.recording.derived_mcap.piezo_samples_written,
        Some(5)
    );
    assert_eq!(decoded.session_generation, 77);
    assert_eq!(decoded.diagnostic_sequence, 19);
    assert_eq!(decoded.recording.outcome, wire::RecordingOutcome::Unknown);

    let mut unavailable = diagnostics_report();
    unavailable.acquisition.driver_status_available = false;
    unavailable.acquisition.dropped_packets_available = false;
    unavailable.acquisition.representative_window = None;
    unavailable.preview.display_adjustment = None;
    let packet = encode_diagnostics(&unavailable)?;
    let CommonMessage::Diagnostics(decoded) = decode_size_prefixed(&packet, &mut 0)? else {
        return Err("diagnostics expected".into());
    };
    assert!(!decoded.acquisition.driver_status_available);
    assert_eq!(decoded.acquisition.backlog, None);
    assert_eq!(decoded.acquisition.delivery_latency_ms, None);
    assert_eq!(decoded.acquisition.dropped_packets, None);
    assert_eq!(decoded.acquisition.representative_window, None);
    assert_eq!(decoded.preview.display_adjustment, None);
    Ok(())
}

#[test]
fn legacy_diagnostics_without_representative_window_decode_as_unknown()
-> Result<(), Box<dyn std::error::Error>> {
    let mut builder = FlatBufferBuilder::new();
    let acquisition = wire::AcquisitionDiagnostics::create(
        &mut builder,
        &wire::AcquisitionDiagnosticsArgs {
            sensor_clock_us: 50,
            total_events: 9,
            positive_events: 5,
            negative_events: 4,
            total_rate_hz: 90.0,
            positive_rate_hz: 50.0,
            negative_rate_hz: 40.0,
            ..Default::default()
        },
    );
    let diagnostics = wire::Diagnostics::create(
        &mut builder,
        &wire::DiagnosticsArgs {
            acquisition: Some(acquisition),
            ..Default::default()
        },
    );
    let envelope = wire::Envelope::create(
        &mut builder,
        &wire::EnvelopeArgs {
            version: 1,
            payload_type: wire::Payload::Diagnostics,
            payload: Some(diagnostics.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    let packet = builder.finished_data().to_vec();
    let CommonMessage::Diagnostics(decoded) = decode_size_prefixed(&packet, &mut 0)? else {
        return Err("diagnostics expected".into());
    };
    assert_eq!(decoded.acquisition.total_events, Some(9));
    assert_eq!(decoded.acquisition.representative_window, None);
    Ok(())
}

#[test]
fn inconsistent_representative_window_counts_are_rejected()
-> Result<(), Box<dyn std::error::Error>> {
    let mut report = diagnostics_report();
    let window = report
        .acquisition
        .representative_window
        .as_mut()
        .ok_or("window fixture")?;
    window
        .buckets
        .first_mut()
        .ok_or("first bucket")?
        .positive_events = 15;
    let packet = encode_diagnostics(&report)?;
    assert_eq!(
        decode_size_prefixed(&packet, &mut 0),
        Err(ProtocolError::InvalidAcquisitionWindow)
    );
    Ok(())
}

#[test]
fn piezo_batch_round_trips_and_rejects_regression()
-> Result<(), Box<dyn std::error::Error>> {
    let batch = PiezoBatch {
        samples: vec![
            PiezoSample {
                device_us: 1_000,
                raw: 400,
                host_mono_ns: 9_000_000_000,
            },
            PiezoSample {
                device_us: 1_120,
                raw: 18_356,
                host_mono_ns: 9_000_120_000,
            },
        ],
    };
    let packet = encode_piezo_batch(&batch)?;
    let CommonMessage::Piezo(decoded) = decode_size_prefixed(&packet, &mut 0)? else {
        return Err("piezo batch expected".into());
    };
    assert_eq!(decoded.as_ref(), &batch);
    let regressing = PiezoBatch {
        samples: vec![
            PiezoSample {
                device_us: 2_000,
                raw: 1,
                host_mono_ns: 9_000_000_000,
            },
            PiezoSample {
                device_us: 1_000,
                raw: 2,
                host_mono_ns: 9_000_120_000,
            },
        ],
    };
    assert_eq!(
        encode_piezo_batch(&regressing),
        Err(ProtocolError::PiezoCodec(PiezoCodecError::TimestampsRegress))
    );
    Ok(())
}

#[test]
fn diagnostics_without_session_tags_remain_decodable_as_untagged()
-> Result<(), Box<dyn std::error::Error>> {
    let mut builder = FlatBufferBuilder::new();
    let recording = wire::RecordingDiagnostics::create(
        &mut builder,
        &wire::RecordingDiagnosticsArgs {
            phase: wire::RecordingPhase::Failed.into(),
            path: None,
            finalized: false,
            ..Default::default()
        },
    );
    let diagnostics = wire::Diagnostics::create(
        &mut builder,
        &wire::DiagnosticsArgs {
            recording: Some(recording),
            ..Default::default()
        },
    );
    let envelope = wire::Envelope::create(
        &mut builder,
        &wire::EnvelopeArgs {
            version: 1,
            payload_type: wire::Payload::Diagnostics,
            payload: Some(diagnostics.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    let packet = builder.finished_data().to_vec();
    let CommonMessage::Diagnostics(decoded) = decode_size_prefixed(&packet, &mut 0)? else {
        return Err("diagnostics expected".into());
    };
    assert_eq!(decoded.session_generation, 0);
    assert_eq!(decoded.diagnostic_sequence, 0);
    assert_eq!(decoded.recording.outcome, wire::RecordingOutcome::Unknown);
    assert!(!decoded.recording.retry_allowed());
    Ok(())
}

#[test]
fn configuration_state_round_trips_through_the_shared_envelope()
-> Result<(), Box<dyn std::error::Error>> {
    let state = configuration_state();
    let packet = configuration::encode_configuration_state(&state)?;
    assert_eq!(
        decode_size_prefixed(&packet, &mut 0)?,
        CommonMessage::ConfigurationState(Box::new(state.clone()))
    );
    assert_eq!(
        configuration::decode_configuration_state(&packet, None, None, None)?,
        state
    );
    let reencoded = configuration::encode_configuration_state(&state)?;
    assert_eq!(packet, reencoded, "configuration encoding is not stable");
    Ok(())
}

#[test]
fn closed_wire_enums_match_generated_discriminants_and_reject_unknown_values()
-> Result<(), Box<dyn std::error::Error>> {
    macro_rules! verify {
        ($closed:path, $raw:path) => {
            assert_eq!(<$closed>::ENUM_VALUES.len(), <$raw>::ENUM_VALUES.len());
            for (index, value) in <$closed>::ENUM_VALUES.iter().enumerate() {
                assert_eq!(value.raw_value() as usize, index);
                assert_eq!(
                    value.name(),
                    <$raw>::ENUM_VALUES
                        .get(index)
                        .ok_or("raw enum variant missing")?
                        .variant_name()
                        .ok_or("raw enum variant name missing")?
                );
                assert_eq!((*value).wire().0, value.raw_value());
                assert_eq!(<$raw>::from(*value), (*value).wire());
                assert_eq!(
                    <$closed>::try_from((*value).wire()),
                    Ok(*value),
                    "closed enum conversion changed {}",
                    stringify!($closed)
                );
            }
            let next = <$closed>::ENUM_VALUES
                .last()
                .ok_or("closed enum empty")?
                .raw_value()
                + 1;
            assert_eq!(<$closed>::from_raw(next), None);
        };
    }
    assert_eq!(
        wire::RecordingPhase::try_from(wire::raw::RecordingPhase(6)),
        Err(capture_protocol_core::UnknownWireEnum {
            enum_name: "RecordingPhase",
            raw: 6,
        })
    );
    assert_eq!(
        wire::AttributeId::try_from(wire::raw::AttributeId(44)),
        Err(capture_protocol_core::UnknownWireEnum {
            enum_name: "AttributeId",
            raw: 44,
        })
    );
    assert_eq!(
        wire::ConnectionKind::try_from(wire::raw::ConnectionKind(8)),
        Err(capture_protocol_core::UnknownWireEnum {
            enum_name: "ConnectionKind",
            raw: 8,
        })
    );
    assert_eq!(
        wire::Source::try_from(wire::raw::Source(3)),
        Err(capture_protocol_core::UnknownWireEnum {
            enum_name: "Source",
            raw: 3,
        })
    );
    assert_eq!(
        wire::ContextValueState::try_from(wire::raw::ContextValueState(3)),
        Err(capture_protocol_core::UnknownWireEnum {
            enum_name: "ContextValueState",
            raw: 3,
        })
    );
    verify!(wire::Source, wire::raw::Source);
    verify!(wire::ContextValueState, wire::raw::ContextValueState);
    verify!(wire::RecordingPhase, wire::raw::RecordingPhase);
    verify!(wire::RecordingOutcome, wire::raw::RecordingOutcome);
    verify!(wire::RawEvidencePhase, wire::raw::RawEvidencePhase);
    verify!(wire::DerivedMcapPhase, wire::raw::DerivedMcapPhase);
    verify!(wire::VisualizationPhase, wire::raw::VisualizationPhase);
    verify!(wire::PiezoPhase, wire::raw::PiezoPhase);
    verify!(wire::DeviceModel, wire::raw::DeviceModel);
    verify!(wire::ClockValue, wire::raw::ClockValue);
    verify!(wire::ConnectionKind, wire::raw::ConnectionKind);
    verify!(wire::AttributeId, wire::raw::AttributeId);
    verify!(wire::AttributeValueType, wire::raw::AttributeValueType);
    verify!(wire::AttributeUnit, wire::raw::AttributeUnit);
    verify!(wire::DefaultProvenance, wire::raw::DefaultProvenance);
    verify!(wire::ConstraintKnowledge, wire::raw::ConstraintKnowledge);
    verify!(wire::ConstraintProvenance, wire::raw::ConstraintProvenance);
    verify!(wire::ChangeMode, wire::raw::ChangeMode);
    verify!(wire::ReadbackMode, wire::raw::ReadbackMode);
    verify!(wire::ValueOrigin, wire::raw::ValueOrigin);
    verify!(wire::ApplyStatus, wire::raw::ApplyStatus);
    verify!(
        wire::SensorConfigurationPolicy,
        wire::raw::SensorConfigurationPolicy
    );
    verify!(
        wire::VisualizationSamplingPolicy,
        wire::raw::VisualizationSamplingPolicy
    );
    verify!(wire::DisplayMode, wire::raw::DisplayMode);
    verify!(wire::DisplayPreset, wire::raw::DisplayPreset);
    verify!(
        wire::DisplayAdjustmentReason,
        wire::raw::DisplayAdjustmentReason
    );
    verify!(
        wire::DisplayAdjustmentProvenance,
        wire::raw::DisplayAdjustmentProvenance
    );
    verify!(wire::FeatureId, wire::raw::FeatureId);
    verify!(wire::FeatureSupport, wire::raw::FeatureSupport);
    verify!(
        wire::HotPixelBaselineStatus,
        wire::raw::HotPixelBaselineStatus
    );
    verify!(wire::PixelMaskSupport, wire::raw::PixelMaskSupport);
    verify!(
        wire::PixelMaskEncodingKind,
        wire::raw::PixelMaskEncodingKind
    );
    Ok(())
}

#[test]
fn session_ready_decode_rejects_unknown_wire_source() {
    let mut builder = FlatBufferBuilder::new();
    let ready = wire::SessionReady::create(
        &mut builder,
        &wire::SessionReadyArgs {
            source: wire::raw::Source(3),
            ..Default::default()
        },
    );
    let envelope = wire::Envelope::create(
        &mut builder,
        &wire::EnvelopeArgs {
            version: capture_protocol_core::PROTOCOL_VERSION,
            payload_type: wire::Payload::SessionReady,
            payload: Some(ready.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    assert_eq!(
        decode_size_prefixed(builder.finished_data(), &mut 0),
        Err(ProtocolError::UnknownEnum(
            capture_protocol_core::UnknownWireEnum {
                enum_name: "Source",
                raw: 3,
            }
        ))
    );
}

#[test]
fn exact_camera_ready_packet_bytes_are_stable()
-> Result<(), Box<dyn std::error::Error>> {
    let packet = encode_session_ready(
        Source::Camera,
        Some(&device("Prophesee EVK4", "fixture-serial")),
        0,
    )?;
    assert_eq!(hex(&packet), CAMERA_READY_HEX);
    let replay = encode_session_ready(
        Source::Replay,
        Some(&device("Prophesee EVK4", "fixture-serial")),
        0,
    )?;
    assert_eq!(hex(&replay), REPLAY_READY_HEX);
    Ok(())
}

#[test]
fn exact_command_and_error_packet_bytes_are_stable()
-> Result<(), Box<dyn std::error::Error>> {
    let packet = encode_command(CommandKind::Shutdown, "", 0)?;
    assert_eq!(hex(&packet), SHUTDOWN_COMMAND_HEX);
    let packet = encode_session_error("acquisition", "camera failed")?;
    assert_eq!(hex(&packet), SESSION_ERROR_HEX);
    let packet = encode_session_finished(42, 1.25, None)?;
    assert_eq!(hex(&packet), SESSION_FINISHED_HEX);
    Ok(())
}

fn hot_pixel_report() -> Result<HotPixelBaselineReport, Box<dyn std::error::Error>> {
    let profile = EVK4_HOT_PIXEL_PROFILE;
    let mut pixel_mask = vec![0_u64; profile.mask.word_count];
    profile.mask.place_pixel(&mut pixel_mask, 0, 17, 23)?;
    Ok(HotPixelBaselineReport {
        status: wire::HotPixelBaselineStatus::Completed,
        generation: 12,
        sensor_width: profile.mask.sensor_width,
        sensor_height: profile.mask.sensor_height,
        start_sensor_time_us: 1_000,
        end_sensor_time_us: 1_001_000,
        window_duration_us: 1_000_000,
        sampled_event_count: 3,
        median_rate_hz: 1.0,
        threshold_rate_hz: 100.0,
        candidate_count: 1,
        overflow_count: 0,
        candidates: vec![HotPixelCandidateReport {
            x: 17,
            y: 23,
            event_count: 3,
            rate_hz: 3.0,
        }],
        profile: HotPixelProfileState::Active(profile),
        pixel_mask,
    })
}

fn alternate_profile() -> HotPixelProfile {
    HotPixelProfile {
        mask: PixelMaskProfile {
            sensor_width: 320,
            sensor_height: 240,
            maximum_entries: 32,
            code_bits: 17,
            word_count: 9,
            word_bits: 64,
            encoding: PixelMaskEncoding::RowMajorCode { index_offset: 1 },
        },
        detection: HotPixelDetectionProfile {
            median_multiplier: 25,
            minimum_events: 3,
            candidate_limit: 5,
            baseline_window: Duration::from_secs(2),
        },
    }
}

fn alternate_hot_pixel_report() -> Result<HotPixelBaselineReport, Box<dyn std::error::Error>> {
    let profile = alternate_profile();
    let mut pixel_mask = vec![0_u64; profile.mask.word_count];
    profile.mask.place_pixel(&mut pixel_mask, 0, 300, 200)?;
    profile.mask.place_pixel(&mut pixel_mask, 1, 10, 20)?;
    Ok(HotPixelBaselineReport {
        status: wire::HotPixelBaselineStatus::Completed,
        generation: 9,
        sensor_width: 320,
        sensor_height: 240,
        start_sensor_time_us: 5_000,
        end_sensor_time_us: 2_005_000,
        window_duration_us: 2_000_000,
        sampled_event_count: 1_000,
        median_rate_hz: 2.0,
        threshold_rate_hz: 50.0,
        candidate_count: 2,
        overflow_count: 0,
        candidates: vec![
            HotPixelCandidateReport {
                x: 300,
                y: 200,
                event_count: 100,
                rate_hz: 50.0,
            },
            HotPixelCandidateReport {
                x: 10,
                y: 20,
                event_count: 20,
                rate_hz: 10.0,
            },
        ],
        profile: HotPixelProfileState::Active(profile),
        pixel_mask,
    })
}

fn encode_legacy_report(
    report: &HotPixelBaselineReport,
    word_count: usize,
) -> Result<Vec<u8>, ProtocolError> {
    let mut builder = FlatBufferBuilder::new();
    let candidates = report
        .candidates
        .iter()
        .map(|candidate| {
            wire::HotPixelCandidate::create(
                &mut builder,
                &wire::HotPixelCandidateArgs {
                    x: candidate.x,
                    y: candidate.y,
                    event_count: candidate.event_count,
                    rate_hz: candidate.rate_hz,
                },
            )
        })
        .collect::<Vec<_>>();
    let candidates = builder.create_vector(&candidates);
    let pixel_mask = builder.create_vector(&vec![0_u64; word_count]);
    let report = wire::HotPixelBaselineReport::create(
        &mut builder,
        &wire::HotPixelBaselineReportArgs {
            status: report.status.into(),
            generation: report.generation,
            sensor_width: report.sensor_width,
            sensor_height: report.sensor_height,
            start_sensor_time_us: report.start_sensor_time_us,
            end_sensor_time_us: report.end_sensor_time_us,
            window_duration_us: report.window_duration_us,
            sampled_event_count: report.sampled_event_count,
            median_rate_hz: report.median_rate_hz,
            threshold_rate_hz: report.threshold_rate_hz,
            candidate_count: report.candidate_count,
            overflow_count: report.overflow_count,
            candidates: Some(candidates),
            pixel_mask: Some(pixel_mask),
            mask_profile: None,
            detection_profile: None,
        },
    );
    capture_protocol_core::encode_packet(
        &mut builder,
        wire::Payload::HotPixelBaselineReport,
        report.as_union_value(),
    )
}

#[test]
fn hot_pixel_baseline_commands_carry_their_generation()
-> Result<(), Box<dyn std::error::Error>> {
    for (kind, generation) in [
        (CommandKind::StartHotPixelBaseline, 21),
        (CommandKind::StopHotPixelBaseline, 22),
    ] {
        let packet = encode_hot_pixel_baseline_command(kind, generation)?;
        let CommonMessage::Command(command) = decode_size_prefixed(&packet, &mut 0)? else {
            return Err("command expected".into());
        };
        assert_eq!(command.baseline_generation, generation);
        assert_eq!(command.semantic_kind(), Some(kind));
    }
    assert_eq!(
        encode_hot_pixel_baseline_command(CommandKind::StartHotPixelBaseline, 0),
        Err(ProtocolError::InvalidHotPixelCommand)
    );
    assert_eq!(
        encode_hot_pixel_baseline_command(CommandKind::Shutdown, 3),
        Err(ProtocolError::InvalidHotPixelCommand)
    );
    let packet = encode_command(CommandKind::Shutdown, "", 0)?;
    let CommonMessage::Command(command) = decode_size_prefixed(&packet, &mut 0)? else {
        return Err("command expected".into());
    };
    assert_eq!(command.baseline_generation, 0);
    Ok(())
}

#[test]
fn hot_pixel_baseline_report_round_trips_evk4_profile_and_mask()
-> Result<(), Box<dyn std::error::Error>> {
    let report = hot_pixel_report()?;
    let packet = encode_hot_pixel_baseline_report(&report)?;
    let decoded = decode_hot_pixel_baseline_report(&packet)?;
    assert_eq!(decoded, report);
    assert_eq!(
        decoded.profile.mask_profile(),
        Some(EVK4_HOT_PIXEL_PROFILE.mask)
    );
    assert_eq!(
        decoded.pixel_mask.len(),
        EVK4_HOT_PIXEL_PROFILE.mask.word_count
    );
    assert_eq!(
        decode_size_prefixed(&packet, &mut 0),
        Err(ProtocolError::UnsupportedPayload(
            wire::Payload::HotPixelBaselineReport
        ))
    );
    let command = encode_command(CommandKind::Shutdown, "", 0)?;
    assert_eq!(
        decode_hot_pixel_baseline_report(&command),
        Err(ProtocolError::UnsupportedPayload(wire::Payload::Command))
    );
    Ok(())
}

#[test]
fn hot_pixel_baseline_report_round_trips_alternate_profile_and_mask()
-> Result<(), Box<dyn std::error::Error>> {
    let profile = alternate_profile();
    let report = alternate_hot_pixel_report()?;
    let packet = encode_hot_pixel_baseline_report(&report)?;
    let decoded = decode_hot_pixel_baseline_report(&packet)?;
    assert_eq!(decoded, report);
    assert_eq!(decoded.profile.active(), Some(profile));
    assert_eq!(decoded.pixel_mask.len(), profile.mask.word_count);
    for (ordinal, candidate) in report.candidates.iter().enumerate() {
        let code = profile
            .mask
            .read_entry(&decoded.pixel_mask, ordinal)
            .ok_or("pixel mask entry fixture")?;
        assert_eq!(
            profile.mask.pixel_from_code(code),
            Some((candidate.x, candidate.y))
        );
    }
    Ok(())
}

#[test]
fn hot_pixel_baseline_report_round_trips_an_explicit_unsupported_mask()
-> Result<(), Box<dyn std::error::Error>> {
    let mut report = hot_pixel_report()?;
    report.profile = HotPixelProfileState::Unsupported {
        mask: PixelMaskProfile {
            sensor_width: 1280,
            sensor_height: 720,
            maximum_entries: 0,
            code_bits: 0,
            word_count: 0,
            word_bits: 0,
            encoding: PixelMaskEncoding::Unsupported,
        },
        detection: EVK4_HOT_PIXEL_PROFILE.detection,
    };
    report.candidates.clear();
    report.candidate_count = 0;
    report.overflow_count = 0;
    report.pixel_mask.clear();
    let packet = encode_hot_pixel_baseline_report(&report)?;
    assert_eq!(decode_hot_pixel_baseline_report(&packet)?, report);
    Ok(())
}

#[test]
fn hot_pixel_baseline_report_decode_rejects_unknown_wire_status() {
    let mut builder = FlatBufferBuilder::new();
    let report = wire::HotPixelBaselineReport::create(
        &mut builder,
        &wire::HotPixelBaselineReportArgs {
            status: wire::raw::HotPixelBaselineStatus(9),
            ..Default::default()
        },
    );
    let envelope = wire::Envelope::create(
        &mut builder,
        &wire::EnvelopeArgs {
            version: capture_protocol_core::PROTOCOL_VERSION,
            payload_type: wire::Payload::HotPixelBaselineReport,
            payload: Some(report.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    assert_eq!(
        decode_hot_pixel_baseline_report(builder.finished_data()),
        Err(ProtocolError::UnknownEnum(
            capture_protocol_core::UnknownWireEnum {
                enum_name: "HotPixelBaselineStatus",
                raw: 9,
            }
        ))
    );
}

#[test]
fn hot_pixel_baseline_report_decoder_reads_missing_profiles_as_legacy()
-> Result<(), Box<dyn std::error::Error>> {
    for word_count in [21, 20, 3] {
        let source = hot_pixel_report()?;
        let packet = encode_legacy_report(&source, word_count)?;
        let decoded = decode_hot_pixel_baseline_report(&packet)?;
        assert_eq!(decoded.profile, HotPixelProfileState::Legacy);
        assert!(decoded.profile.mask_profile().is_none());
        assert_eq!(decoded.pixel_mask, vec![0; word_count]);
        assert_eq!(decoded.candidates, source.candidates);
        assert_eq!(decoded.candidate_count, source.candidate_count);
    }
    Ok(())
}

#[test]
fn hot_pixel_baseline_report_rejects_inconsistent_or_unbounded_payloads()
-> Result<(), Box<dyn std::error::Error>> {
    let mut report = hot_pixel_report()?;
    report.candidate_count = 2;
    assert_eq!(
        encode_hot_pixel_baseline_report(&report),
        Err(ProtocolError::InvalidHotPixelReport)
    );
    let mut report = hot_pixel_report()?;
    report
        .candidates
        .first_mut()
        .ok_or("candidate fixture")?
        .x = 1280;
    assert_eq!(
        encode_hot_pixel_baseline_report(&report),
        Err(ProtocolError::InvalidHotPixelReport)
    );
    let mut report = hot_pixel_report()?;
    report.window_duration_us = 0;
    assert_eq!(
        encode_hot_pixel_baseline_report(&report),
        Err(ProtocolError::InvalidHotPixelReport)
    );
    let mut report = hot_pixel_report()?;
    report.threshold_rate_hz = 99.0;
    assert_eq!(
        encode_hot_pixel_baseline_report(&report),
        Err(ProtocolError::InvalidHotPixelReport)
    );
    let mut report = alternate_hot_pixel_report()?;
    report.candidates = (0..=alternate_profile().detection.candidate_limit)
        .map(|index| HotPixelCandidateReport {
            x: index as u16,
            y: 0,
            event_count: 1,
            rate_hz: 1.0,
        })
        .collect();
    report.candidate_count = report.candidates.len() as u32;
    assert_eq!(
        encode_hot_pixel_baseline_report(&report),
        Err(ProtocolError::InvalidHotPixelReport)
    );
    let mut report = alternate_hot_pixel_report()?;
    report.pixel_mask.pop().ok_or("pixel mask word fixture")?;
    assert_eq!(
        encode_hot_pixel_baseline_report(&report),
        Err(ProtocolError::InvalidHotPixelReport)
    );
    let mut report = alternate_hot_pixel_report()?;
    *report
        .pixel_mask
        .first_mut()
        .ok_or("pixel mask word fixture")? |= 130_000;
    assert_eq!(
        encode_hot_pixel_baseline_report(&report),
        Err(ProtocolError::InvalidHotPixelReport)
    );
    let mut report = alternate_hot_pixel_report()?;
    report.sensor_width = 640;
    assert_eq!(
        encode_hot_pixel_baseline_report(&report),
        Err(ProtocolError::InvalidHotPixelReport)
    );
    let mut report = alternate_hot_pixel_report()?;
    report.sampled_event_count = alternate_profile().detection.minimum_events - 1;
    assert_eq!(
        encode_hot_pixel_baseline_report(&report),
        Err(ProtocolError::InvalidHotPixelReport)
    );
    let mut report = hot_pixel_report()?;
    report.profile = HotPixelProfileState::Legacy;
    assert_eq!(
        encode_hot_pixel_baseline_report(&report),
        Err(ProtocolError::HotPixelProfile(
            PixelProfileError::LegacyStateCannotBeEncoded
        ))
    );
    Ok(())
}

fn wire_profile_tables_raw<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    mask: Option<(
        PixelMaskProfile,
        wire::raw::PixelMaskSupport,
        wire::raw::PixelMaskEncodingKind,
        u32,
    )>,
    detection: Option<HotPixelDetectionProfile>,
) -> (
    Option<flatbuffers::WIPOffset<wire::PixelMaskProfile<'a>>>,
    Option<flatbuffers::WIPOffset<wire::HotPixelDetectionProfile<'a>>>,
) {
    let mask = mask.map(|(profile, support, encoding, index_offset)| {
        wire::PixelMaskProfile::create(
            builder,
            &wire::PixelMaskProfileArgs {
                support,
                width: profile.sensor_width,
                height: profile.sensor_height,
                maximum_entries: profile.maximum_entries as u32,
                code_bits: profile.code_bits,
                word_count: profile.word_count as u32,
                word_bits: profile.word_bits,
                encoding,
                index_offset,
            },
        )
    });
    let detection = detection.map(|profile| {
        wire::HotPixelDetectionProfile::create(
            builder,
            &wire::HotPixelDetectionProfileArgs {
                median_multiplier: profile.median_multiplier,
                minimum_events: profile.minimum_events,
                candidate_limit: profile.candidate_limit as u32,
                baseline_window_us: profile.baseline_window.as_micros() as u64,
            },
        )
    });
    (mask, detection)
}

fn profile_report(
    profile: HotPixelProfileState,
    mask_len: usize,
) -> Result<HotPixelBaselineReport, Box<dyn std::error::Error>> {
    let mut report = hot_pixel_report()?;
    report.profile = profile;
    report.candidates.clear();
    report.candidate_count = 0;
    report.overflow_count = 0;
    report.pixel_mask = vec![0; mask_len];
    Ok(report)
}

fn encode_report_with_profiles(
    report: &HotPixelBaselineReport,
    mask: Option<(
        PixelMaskProfile,
        wire::PixelMaskSupport,
        wire::PixelMaskEncodingKind,
        u32,
    )>,
    detection: Option<HotPixelDetectionProfile>,
    mask_len: usize,
) -> Result<Vec<u8>, ProtocolError> {
    encode_report_with_raw_profiles(
        report,
        mask.map(|(profile, support, encoding, index_offset)| {
            (profile, support.into(), encoding.into(), index_offset)
        }),
        detection,
        mask_len,
    )
}

fn encode_report_with_raw_profiles(
    report: &HotPixelBaselineReport,
    mask: Option<(
        PixelMaskProfile,
        wire::raw::PixelMaskSupport,
        wire::raw::PixelMaskEncodingKind,
        u32,
    )>,
    detection: Option<HotPixelDetectionProfile>,
    mask_len: usize,
) -> Result<Vec<u8>, ProtocolError> {
    let mut builder = FlatBufferBuilder::new();
    let (mask_profile, detection_profile) = wire_profile_tables_raw(&mut builder, mask, detection);
    let candidates =
        builder.create_vector::<flatbuffers::WIPOffset<wire::HotPixelCandidate<'_>>>(&[]);
    let pixel_mask = builder.create_vector(&vec![0_u64; mask_len]);
    let value = wire::HotPixelBaselineReport::create(
        &mut builder,
        &wire::HotPixelBaselineReportArgs {
            status: wire::HotPixelBaselineStatus::Completed.into(),
            generation: report.generation,
            sensor_width: report.sensor_width,
            sensor_height: report.sensor_height,
            start_sensor_time_us: report.start_sensor_time_us,
            end_sensor_time_us: report.end_sensor_time_us,
            window_duration_us: report.window_duration_us,
            sampled_event_count: report.sampled_event_count,
            median_rate_hz: report.median_rate_hz,
            threshold_rate_hz: report.threshold_rate_hz,
            candidate_count: 0,
            overflow_count: 0,
            candidates: Some(candidates),
            pixel_mask: Some(pixel_mask),
            mask_profile,
            detection_profile,
        },
    );
    capture_protocol_core::encode_packet(
        &mut builder,
        wire::Payload::HotPixelBaselineReport,
        value.as_union_value(),
    )
}

#[test]
fn hot_pixel_baseline_report_decoder_propagates_unknown_profile_discriminants()
-> Result<(), Box<dyn std::error::Error>> {
    let evk4 = EVK4_HOT_PIXEL_PROFILE;
    let report = profile_report(HotPixelProfileState::Active(evk4), evk4.mask.word_count)?;
    for (support, encoding, expected_enum) in [
        (
            wire::raw::PixelMaskSupport::Supported,
            wire::raw::PixelMaskEncodingKind(250),
            "PixelMaskEncodingKind",
        ),
        (
            wire::raw::PixelMaskSupport(250),
            wire::raw::PixelMaskEncodingKind::RowMajorCode,
            "PixelMaskSupport",
        ),
    ] {
        let packet = encode_report_with_raw_profiles(
            &report,
            Some((evk4.mask, support, encoding, 1)),
            Some(evk4.detection),
            evk4.mask.word_count,
        )?;
        assert_eq!(
            decode_hot_pixel_baseline_report(&packet),
            Err(ProtocolError::UnknownEnum(
                capture_protocol_core::UnknownWireEnum {
                    enum_name: expected_enum,
                    raw: 250,
                }
            ))
        );
    }
    Ok(())
}

#[test]
fn hot_pixel_baseline_report_decoder_rejects_inconsistent_profiles()
-> Result<(), Box<dyn std::error::Error>> {
    let evk4 = EVK4_HOT_PIXEL_PROFILE;
    let report = profile_report(HotPixelProfileState::Active(evk4), evk4.mask.word_count)?;
    let missing_detection = encode_report_with_profiles(
        &report,
        Some((
            evk4.mask,
            wire::PixelMaskSupport::Supported,
            wire::PixelMaskEncodingKind::RowMajorCode,
            1,
        )),
        None,
        evk4.mask.word_count,
    )?;
    assert_eq!(
        decode_hot_pixel_baseline_report(&missing_detection),
        Err(ProtocolError::HotPixelProfile(
            PixelProfileError::UnpairedProfiles
        ))
    );

    let support_mismatch = encode_report_with_profiles(
        &report,
        Some((
            evk4.mask,
            wire::PixelMaskSupport::Unsupported,
            wire::PixelMaskEncodingKind::RowMajorCode,
            1,
        )),
        Some(evk4.detection),
        evk4.mask.word_count,
    )?;
    assert_eq!(
        decode_hot_pixel_baseline_report(&support_mismatch),
        Err(ProtocolError::HotPixelProfile(
            PixelProfileError::SupportEncodingMismatch
        ))
    );

    let offset_mismatch = encode_report_with_profiles(
        &report,
        Some((
            evk4.mask,
            wire::PixelMaskSupport::Supported,
            wire::PixelMaskEncodingKind::PackedCoordinateList,
            1,
        )),
        Some(evk4.detection),
        evk4.mask.word_count,
    )?;
    assert_eq!(
        decode_hot_pixel_baseline_report(&offset_mismatch),
        Err(ProtocolError::HotPixelProfile(
            PixelProfileError::UnexpectedIndexOffset
        ))
    );

    let mask_length_mismatch = encode_report_with_profiles(
        &report,
        Some((
            evk4.mask,
            wire::PixelMaskSupport::Supported,
            wire::PixelMaskEncodingKind::RowMajorCode,
            1,
        )),
        Some(evk4.detection),
        evk4.mask.word_count - 1,
    )?;
    assert_eq!(
        decode_hot_pixel_baseline_report(&mask_length_mismatch),
        Err(ProtocolError::InvalidHotPixelReport)
    );

    let narrow_codes = PixelMaskProfile {
        code_bits: 65,
        ..evk4.mask
    };
    let invalid_code_width = encode_report_with_profiles(
        &report,
        Some((
            narrow_codes,
            wire::PixelMaskSupport::Supported,
            wire::PixelMaskEncodingKind::RowMajorCode,
            1,
        )),
        Some(evk4.detection),
        evk4.mask.word_count,
    )?;
    assert_eq!(
        decode_hot_pixel_baseline_report(&invalid_code_width),
        Err(ProtocolError::HotPixelProfile(
            PixelProfileError::InvalidMaskProfile(PixelMaskProfileError::InvalidCodeBits {
                code_bits: 65,
                word_bits: 64,
            })
        ))
    );

    let overfull = PixelMaskProfile {
        maximum_entries: 1_000,
        ..evk4.mask
    };
    let invalid_capacity = encode_report_with_profiles(
        &report,
        Some((
            overfull,
            wire::PixelMaskSupport::Supported,
            wire::PixelMaskEncodingKind::RowMajorCode,
            1,
        )),
        Some(evk4.detection),
        evk4.mask.word_count,
    )?;
    assert_eq!(
        decode_hot_pixel_baseline_report(&invalid_capacity),
        Err(ProtocolError::HotPixelProfile(
            PixelProfileError::InvalidMaskProfile(
                PixelMaskProfileError::InsufficientCapacity {
                    capacity_entries: 64,
                    maximum_entries: 1_000,
                }
            )
        ))
    );

    let mut builder = FlatBufferBuilder::new();
    let candidate = wire::HotPixelCandidate::create(
        &mut builder,
        &wire::HotPixelCandidateArgs {
            x: 17,
            y: 23,
            event_count: 3,
            rate_hz: 3.0,
        },
    );
    let candidates = builder.create_vector(&[candidate]);
    let pixel_mask = builder.create_vector(&[0_u64; 21]);
    let report = wire::HotPixelBaselineReport::create(
        &mut builder,
        &wire::HotPixelBaselineReportArgs {
            status: wire::HotPixelBaselineStatus::Completed.into(),
            generation: 12,
            sensor_width: 1280,
            sensor_height: 720,
            start_sensor_time_us: 1_000,
            end_sensor_time_us: 1_001_000,
            window_duration_us: 1_000_000,
            sampled_event_count: 3,
            median_rate_hz: 1.0,
            threshold_rate_hz: 100.0,
            candidate_count: 2,
            overflow_count: 0,
            candidates: Some(candidates),
            pixel_mask: Some(pixel_mask),
            mask_profile: None,
            detection_profile: None,
        },
    );
    let packet = capture_protocol_core::encode_packet(
        &mut builder,
        wire::Payload::HotPixelBaselineReport,
        report.as_union_value(),
    )?;
    assert_eq!(
        decode_hot_pixel_baseline_report(&packet),
        Err(ProtocolError::InvalidHotPixelReport)
    );
    Ok(())
}

#[test]
fn envelope_payload_and_packet_boundaries_are_enforced_consistently()
-> Result<(), Box<dyn std::error::Error>> {
    use capture_protocol_core::{MAX_ENVELOPE_BYTES, MAX_ENVELOPE_PACKET_BYTES};
    fn sized(
        payload_len: usize,
        declared: usize,
    ) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let mut packet = vec![0_u8; payload_len + capture_protocol_core::ENVELOPE_PREFIX_BYTES];
        let prefix = packet
            .get_mut(..capture_protocol_core::ENVELOPE_PREFIX_BYTES)
            .ok_or("packet prefix fixture")?;
        prefix.copy_from_slice(&(declared as u32).to_le_bytes());
        Ok(packet)
    }
    assert_eq!(
        capture_protocol_core::validate_packet_size(&sized(
            MAX_ENVELOPE_BYTES - 1,
            MAX_ENVELOPE_BYTES - 1
        )?),
        Ok(())
    );
    assert_eq!(
        capture_protocol_core::validate_packet_size(&sized(
            MAX_ENVELOPE_BYTES,
            MAX_ENVELOPE_BYTES
        )?),
        Ok(())
    );
    assert_eq!(
        capture_protocol_core::validate_packet_size(&sized(
            MAX_ENVELOPE_BYTES + 1,
            MAX_ENVELOPE_BYTES + 1
        )?),
        Err(ProtocolError::TooLarge)
    );
    assert_eq!(
        capture_protocol_core::validate_packet_size(&sized(
            MAX_ENVELOPE_BYTES - 1,
            MAX_ENVELOPE_BYTES
        )?),
        Err(ProtocolError::LengthMismatch)
    );
    assert_eq!(
        capture_protocol_core::validate_packet_size(&sized(
            MAX_ENVELOPE_BYTES,
            MAX_ENVELOPE_BYTES - 1
        )?),
        Err(ProtocolError::LengthMismatch)
    );
    assert_eq!(
        capture_protocol_core::validate_packet_size(&sized(
            MAX_ENVELOPE_BYTES + 1,
            MAX_ENVELOPE_BYTES
        )?),
        Err(ProtocolError::TooLarge)
    );
    assert_eq!(
        MAX_ENVELOPE_PACKET_BYTES,
        MAX_ENVELOPE_BYTES + capture_protocol_core::ENVELOPE_PREFIX_BYTES
    );
    let boundary = sized(MAX_ENVELOPE_BYTES, MAX_ENVELOPE_BYTES)?;
    let mut reader = std::io::Cursor::new(boundary.clone());
    assert_eq!(read_packet(&mut reader)?, Some(boundary));
    assert_eq!(read_packet(&mut reader)?, None);
    let mut over_prefix =
        std::io::Cursor::new(((MAX_ENVELOPE_BYTES + 1) as u32).to_le_bytes().to_vec());
    let prefix_error = match read_packet(&mut over_prefix) {
        Err(error) => error,
        Ok(_) => return Err("oversized packet prefix must fail".into()),
    };
    assert_eq!(prefix_error.kind(), std::io::ErrorKind::InvalidData);
    assert_eq!(
        decode_size_prefixed(&vec![0; MAX_ENVELOPE_PACKET_BYTES + 1], &mut 0),
        Err(ProtocolError::TooLarge)
    );
    let oversized_command =
        encode_command(CommandKind::Shutdown, &"x".repeat(MAX_ENVELOPE_BYTES), 0);
    assert_eq!(oversized_command, Err(ProtocolError::TooLarge));
    Ok(())
}

#[test]
fn shared_bounded_envelope_decode_enforces_packet_limit_and_verifier_options()
-> Result<(), Box<dyn std::error::Error>> {
    use capture_protocol_core::{MAX_ENVELOPE_PACKET_BYTES, decode_envelope_with_options};
    let fixture = encode_command(CommandKind::Shutdown, "", 0)?;
    let defaults = flatbuffers::VerifierOptions::default();
    let decoded =
        decode_envelope_with_options(&fixture, MAX_ENVELOPE_PACKET_BYTES, &defaults)?;
    assert_eq!(decoded.version(), capture_protocol_core::PROTOCOL_VERSION);
    assert_eq!(
        decode_envelope_with_options(&fixture, fixture.len() - 1, &defaults).err(),
        Some(ProtocolError::TooLarge)
    );
    let bounded_tables = flatbuffers::VerifierOptions {
        max_tables: 1,
        ..Default::default()
    };
    assert!(matches!(
        decode_envelope_with_options(&fixture, MAX_ENVELOPE_PACKET_BYTES, &bounded_tables),
        Err(ProtocolError::InvalidFlatbuffer(_))
    ));
    Ok(())
}

#[test]
fn configuration_state_decode_rejects_unknown_wire_enums_at_the_boundary()
-> Result<(), Box<dyn std::error::Error>> {
    fn packet(clock: wire::raw::ClockValue) -> Vec<u8> {
        let mut builder = FlatBufferBuilder::new();
        let defaults = configuration::DeviceSensorConfiguration::default();
        let biases = wire::Biases::create(&mut builder, &wire::BiasesArgs::default());
        let x_mask = builder.create_vector(&defaults.x_mask);
        let y_mask = builder.create_vector(&defaults.y_mask);
        let pixel_mask = builder.create_vector(&defaults.pixel_mask);
        let sensor = wire::DeviceSensorConfiguration::create(
            &mut builder,
            &wire::DeviceSensorConfigurationArgs {
                biases: Some(biases),
                x_mask: Some(x_mask),
                y_mask: Some(y_mask),
                pixel_mask: Some(pixel_mask),
                clock,
                ..Default::default()
            },
        );
        let ring =
            wire::RingConfiguration::create(&mut builder, &wire::RingConfigurationArgs::default());
        let transport = wire::TransportOptions::create(
            &mut builder,
            &wire::TransportOptionsArgs {
                ring: Some(ring),
                ..Default::default()
            },
        );
        let visualization = wire::VisualizationSettings::create(
            &mut builder,
            &wire::VisualizationSettingsArgs::default(),
        );
        let recording = wire::RecordingState::create(
            &mut builder,
            &wire::RecordingStateArgs {
                session_generation: 1,
                ..Default::default()
            },
        );
        let state = wire::ConfigurationState::create(
            &mut builder,
            &wire::ConfigurationStateArgs {
                model: wire::raw::DeviceModel::PropheseeEvk4,
                configuration_schema_version: configuration::CONFIGURATION_SCHEMA_VERSION,
                session_generation: 1,
                request_id: 1,
                requested: Some(sensor),
                transport: Some(transport),
                visualization: Some(visualization),
                recording: Some(recording),
                ..Default::default()
            },
        );
        let envelope = wire::Envelope::create(
            &mut builder,
            &wire::EnvelopeArgs {
                version: capture_protocol_core::PROTOCOL_VERSION,
                payload_type: wire::Payload::ConfigurationState,
                payload: Some(state.as_union_value()),
            },
        );
        builder.finish_size_prefixed(envelope, Some("PCAP"));
        builder.finished_data().to_vec()
    }
    let decoded = configuration::decode_configuration_state(
        &packet(wire::raw::ClockValue::Internal),
        None,
        None,
        None,
    )?;
    assert_eq!(decoded.requested.clock, wire::ClockValue::Internal);
    assert_eq!(
        configuration::decode_configuration_state(
            &packet(wire::raw::ClockValue(3)),
            None,
            None,
            None
        ),
        Err(configuration::ConfigurationError::Field(
            configuration::FieldError::new(
                configuration::FieldIdentity::ClockValue,
                configuration::FieldProblem::UnknownEnum(capture_protocol_core::UnknownWireEnum {
                    enum_name: "ClockValue",
                    raw: 3,
                }),
            )
        ))
    );
    Ok(())
}

#[test]
fn rejects_wrong_identifier_version_length_and_oversize()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = encode_command(CommandKind::Shutdown, "", 0)?;
    let mut wrong_identifier = fixture.clone();
    wrong_identifier
        .get_mut(8..12)
        .ok_or("identifier fixture range")?
        .copy_from_slice(b"NOPE");
    assert_eq!(
        decode_size_prefixed(&wrong_identifier, &mut 0),
        Err(ProtocolError::InvalidIdentifier)
    );

    let mut wrong_length = fixture.clone();
    let first = wrong_length.first_mut().ok_or("packet prefix fixture")?;
    let length_byte = *first;
    *first = length_byte.wrapping_add(1);
    assert_eq!(
        decode_size_prefixed(&wrong_length, &mut 0),
        Err(ProtocolError::LengthMismatch)
    );

    for length in 0..12 {
        let mut bytes = vec![0; length];
        if length >= 4 {
            bytes
                .get_mut(..4)
                .ok_or("short length fixture prefix")?
                .copy_from_slice(&((length - 4) as u32).to_le_bytes());
        }
        assert_eq!(
            decode_size_prefixed(&bytes, &mut 0),
            Err(ProtocolError::InvalidLength)
        );
    }

    let oversized = vec![0; capture_protocol_core::MAX_ENVELOPE_PACKET_BYTES + 1];
    assert_eq!(
        decode_size_prefixed(&oversized, &mut 0),
        Err(ProtocolError::TooLarge)
    );

    let mut builder = FlatBufferBuilder::new();
    let category = builder.create_string("acquisition");
    let error = wire::SessionError::create(
        &mut builder,
        &wire::SessionErrorArgs {
            category: Some(category),
            message: None,
        },
    );
    let envelope = wire::Envelope::create(
        &mut builder,
        &wire::EnvelopeArgs {
            version: 2,
            payload_type: wire::Payload::SessionError,
            payload: Some(error.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    assert_eq!(
        decode_size_prefixed(builder.finished_data(), &mut 0),
        Err(ProtocolError::UnsupportedVersion(2))
    );
    Ok(())
}

fn raw_frame_packet(
    sequence: u64,
    width: u32,
    height: u32,
    sensor_width: u32,
    sensor_height: u32,
    pixels: &[u8],
) -> Result<Vec<u8>, ProtocolError> {
    let mut builder = FlatBufferBuilder::new();
    let pixels = builder.create_vector(pixels);
    let value = wire::Frame::create(
        &mut builder,
        &wire::FrameArgs {
            sequence,
            width,
            height,
            sensor_width,
            sensor_height,
            sensor_clock_us: 77,
            pixels: Some(pixels),
        },
    );
    capture_protocol_core::encode_packet(&mut builder, wire::Payload::Frame, value.as_union_value())
}

#[test]
fn frame_pixel_bounds_and_monotonic_sequence_are_enforced()
-> Result<(), Box<dyn std::error::Error>> {
    let valid = [1_u8, 2];
    let mut sequence = 0;
    let packet = encode_frame_packet(&frame_packet(1, 2, 1, &valid))?;
    let CommonMessage::Frame(decoded) = decode_size_prefixed(&packet, &mut sequence)? else {
        return Err("frame expected".into());
    };
    assert_eq!((decoded.sequence, decoded.width, decoded.height), (1, 2, 1));
    assert_eq!(decoded.pixels, vec![1, 2]);

    assert_eq!(
        decode_size_prefixed(&packet, &mut sequence),
        Err(ProtocolError::InvalidSequence {
            previous: 1,
            received: 1
        })
    );
    assert_eq!(
        decode_size_prefixed(&raw_frame_packet(2, 1, 1, 1_280, 720, &[3])?, &mut sequence),
        Err(ProtocolError::InvalidFramePixels)
    );
    assert_eq!(
        decode_size_prefixed(&raw_frame_packet(2, 2, 2, 1_280, 720, &[1])?, &mut sequence),
        Err(ProtocolError::InvalidFrameGeometry(
            FrameGeometryError::PixelLengthMismatch {
                expected: 4,
                actual: 1
            }
        ))
    );
    assert_eq!(
        encode_frame_packet(&frame_packet(2, 0, 1, &[])),
        Err(ProtocolError::InvalidFrameGeometry(
            FrameGeometryError::FrameEdge {
                axis: GeometryAxis::Width,
                error: PreviewEdgeError::Zero
            }
        ))
    );
    let oversized_pixels = vec![1_u8; 1_281];
    assert_eq!(
        encode_frame_packet(&frame_packet(2, 1_281, 1, &oversized_pixels)),
        Err(ProtocolError::InvalidFrameGeometry(
            FrameGeometryError::FrameEdge {
                axis: GeometryAxis::Width,
                error: PreviewEdgeError::ExceedsMaximum {
                    value: 1_281,
                    max_edge_px: MAX_NATIVE_PREVIEW_EDGE
                }
            }
        ))
    );
    let drawn = [1_u8, 2];
    let mut narrow_sensor = frame_packet(1, 2, 1, &drawn);
    narrow_sensor.sensor_width = 1;
    assert_eq!(
        encode_frame_packet(&narrow_sensor),
        Err(ProtocolError::InvalidFrameGeometry(
            FrameGeometryError::FrameExceedsSensor {
                frame_width: 2,
                frame_height: 1,
                sensor_width: 1,
                sensor_height: 720
            }
        ))
    );
    let mut sequence = 0;
    let packet = encode_frame_packet(&frame_packet(3, 1, 1, &[0]))?;
    assert_eq!(
        decode_size_prefixed(&packet, &mut sequence)?,
        CommonMessage::Frame(capture_protocol_core::FrameData {
            sequence: 3,
            width: 1,
            height: 1,
            sensor_width: 1_280,
            sensor_height: 720,
            sensor_clock_us: 77,
            pixels: vec![0],
        })
    );
    Ok(())
}

#[test]
fn frame_geometry_boundaries_report_structured_zero_overflow_sensor_and_maximum_errors()
-> Result<(), Box<dyn std::error::Error>> {
    let mut sequence = 0;
    assert_eq!(
        decode_size_prefixed(&raw_frame_packet(1, 1, 1, 0, 720, &[0])?, &mut sequence),
        Err(ProtocolError::InvalidFrameGeometry(
            FrameGeometryError::Sensor(SensorGeometryError::ZeroDimension {
                width: 0,
                height: 720
            })
        ))
    );
    assert_eq!(
        decode_size_prefixed(
            &raw_frame_packet(1, 1, 1, MAX_SENSOR_EDGE_PX + 1, 1, &[0])?,
            &mut sequence
        ),
        Err(ProtocolError::InvalidFrameGeometry(
            FrameGeometryError::Sensor(SensorGeometryError::EdgeExceeded {
                width: MAX_SENSOR_EDGE_PX + 1,
                height: 1,
                max_edge_px: MAX_SENSOR_EDGE_PX
            })
        ))
    );
    assert_eq!(
        decode_size_prefixed(&raw_frame_packet(1, 1, 1, 65_536, 977, &[0])?, &mut sequence),
        Err(ProtocolError::InvalidFrameGeometry(
            FrameGeometryError::Sensor(SensorGeometryError::PixelCountExceeded {
                width: 65_536,
                height: 977,
                pixels: 64_028_672,
                max_pixels: MAX_SENSOR_PIXELS
            })
        ))
    );
    assert_eq!(
        decode_size_prefixed(
            &raw_frame_packet(1, u32::MAX, u32::MAX, 1_280, 720, &[0])?,
            &mut sequence
        ),
        Err(ProtocolError::InvalidFrameGeometry(
            FrameGeometryError::FrameEdge {
                axis: GeometryAxis::Width,
                error: PreviewEdgeError::ExceedsMaximum {
                    value: u32::MAX,
                    max_edge_px: MAX_NATIVE_PREVIEW_EDGE
                }
            }
        ))
    );
    assert_eq!(
        decode_size_prefixed(&raw_frame_packet(1, 1, 1, 65_536, 1, &[0])?, &mut sequence)?,
        CommonMessage::Frame(capture_protocol_core::FrameData {
            sequence: 1,
            width: 1,
            height: 1,
            sensor_width: 65_536,
            sensor_height: 1,
            sensor_clock_us: 77,
            pixels: vec![0]
        })
    );
    let maximum_pixels =
        vec![1_u8; MAX_NATIVE_PREVIEW_EDGE as usize * MAX_NATIVE_PREVIEW_EDGE as usize];
    let packet = encode_frame_packet(&FramePacket {
        sequence: 2,
        width: MAX_NATIVE_PREVIEW_EDGE,
        height: MAX_NATIVE_PREVIEW_EDGE,
        sensor_width: MAX_NATIVE_PREVIEW_EDGE,
        sensor_height: MAX_NATIVE_PREVIEW_EDGE,
        sensor_clock_us: 78,
        pixels: &maximum_pixels,
    })?;
    let CommonMessage::Frame(decoded) = decode_size_prefixed(&packet, &mut sequence)? else {
        return Err("frame expected".into());
    };
    assert_eq!(decoded.sequence, 2);
    assert_eq!(
        (decoded.width, decoded.height),
        (MAX_NATIVE_PREVIEW_EDGE, MAX_NATIVE_PREVIEW_EDGE)
    );
    assert_eq!(
        (decoded.sensor_width, decoded.sensor_height),
        (MAX_NATIVE_PREVIEW_EDGE, MAX_NATIVE_PREVIEW_EDGE)
    );
    assert_eq!(decoded.pixels.len(), maximum_pixels.len());
    assert_eq!(
        decode_size_prefixed(
            &raw_frame_packet(
                3,
                MAX_NATIVE_PREVIEW_EDGE,
                MAX_NATIVE_PREVIEW_EDGE,
                1_280,
                720,
                &maximum_pixels
            )?,
            &mut sequence
        ),
        Err(ProtocolError::InvalidFrameGeometry(
            FrameGeometryError::FrameExceedsSensor {
                frame_width: MAX_NATIVE_PREVIEW_EDGE,
                frame_height: MAX_NATIVE_PREVIEW_EDGE,
                sensor_width: 1_280,
                sensor_height: 720
            }
        ))
    );
    Ok(())
}

#[test]
fn stream_reader_preserves_size_prefix_and_rejects_truncation()
-> Result<(), Box<dyn std::error::Error>> {
    let mut encoded = encode_command(CommandKind::PausePreview, "", 0)?;
    encoded.extend(encode_command(CommandKind::ResumePreview, "", 0)?);
    let mut reader = std::io::Cursor::new(encoded);
    for expected in [
        wire::CommandKind::PausePreview,
        wire::CommandKind::ResumePreview,
    ] {
        let message = read_message(&mut reader, &mut 0)?.ok_or("message expected")?;
        let message = message?;
        let CommonMessage::Command(command) = message else {
            return Err("command expected".into());
        };
        assert_eq!(command.kind, expected);
    }
    assert!(read_message(&mut reader, &mut 0)?.is_none());

    let mut sequence = 0;
    let mut prefix = std::io::Cursor::new(vec![1, 2]);
    assert_eq!(
        read_message(&mut prefix, &mut sequence)?,
        Some(Err(ProtocolError::TruncatedPrefix))
    );
    let mut encoded = encode_command(CommandKind::Shutdown, "", 0)?;
    encoded.pop().ok_or("packet byte to truncate")?;
    let mut truncated = std::io::Cursor::new(encoded);
    assert_eq!(
        read_message(&mut truncated, &mut sequence)?,
        Some(Err(ProtocolError::LengthMismatch))
    );
    let mut short_length = std::io::Cursor::new(7_u32.to_le_bytes().to_vec());
    assert_eq!(
        read_message(&mut short_length, &mut sequence)?,
        Some(Err(ProtocolError::InvalidLength))
    );
    let mut oversized_prefix = std::io::Cursor::new(
        ((capture_protocol_core::MAX_ENVELOPE_BYTES as u32) + 1)
            .to_le_bytes()
            .to_vec(),
    );
    assert_eq!(
        read_message(&mut oversized_prefix, &mut sequence)?,
        Some(Err(ProtocolError::TooLarge))
    );
    struct FailingReader;
    impl std::io::Read for FailingReader {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "fixture source failed",
            ))
        }
    }
    let source_error = match read_message(&mut FailingReader, &mut sequence) {
        Err(error) => error,
        Ok(_) => return Err("source failure must propagate".into()),
    };
    assert_eq!(source_error.kind(), std::io::ErrorKind::BrokenPipe);
    Ok(())
}

#[test]
fn control_packet_reader_matches_envelope_bounds()
-> Result<(), Box<dyn std::error::Error>> {
    let packet = encode_command(CommandKind::Shutdown, "", 0)?;
    let mut reader = std::io::Cursor::new(packet.clone());
    assert_eq!(read_packet(&mut reader)?, Some(packet));
    assert_eq!(read_packet(&mut reader)?, None);

    let mut short = std::io::Cursor::new(vec![1, 2]);
    let short_error = match read_packet(&mut short) {
        Err(error) => error,
        Ok(_) => return Err("truncated packet prefix must fail".into()),
    };
    assert_eq!(short_error.kind(), std::io::ErrorKind::UnexpectedEof);

    let mut oversized_prefix = std::io::Cursor::new(
        (capture_protocol_core::MAX_ENVELOPE_BYTES as u32 + 1)
            .to_le_bytes()
            .to_vec(),
    );
    let oversized_error = match read_packet(&mut oversized_prefix) {
        Err(error) => error,
        Ok(_) => return Err("oversized packet prefix must fail".into()),
    };
    assert_eq!(oversized_error.kind(), std::io::ErrorKind::InvalidData);
    Ok(())
}

#[test]
fn envelope_union_mismatch_and_default_unhandled_payloads_are_rejected() {
    let mut builder = FlatBufferBuilder::new();
    let missing_payload = wire::Envelope::create(
        &mut builder,
        &wire::EnvelopeArgs {
            version: capture_protocol_core::PROTOCOL_VERSION,
            payload_type: wire::Payload::Frame,
            payload: None,
        },
    );
    builder.finish_size_prefixed(missing_payload, Some("PCAP"));
    assert!(matches!(
        decode_size_prefixed(builder.finished_data(), &mut 0),
        Err(ProtocolError::InvalidFlatbuffer(_))
    ));

    let mut builder = FlatBufferBuilder::new();
    let payload =
        wire::ReplayAnalysisReady::create(&mut builder, &wire::ReplayAnalysisReadyArgs::default());
    let unhandled = wire::Envelope::create(
        &mut builder,
        &wire::EnvelopeArgs {
            version: capture_protocol_core::PROTOCOL_VERSION,
            payload_type: wire::Payload::ReplayAnalysisReady,
            payload: Some(payload.as_union_value()),
        },
    );
    builder.finish_size_prefixed(unhandled, Some("PCAP"));
    assert_eq!(
        decode_size_prefixed(builder.finished_data(), &mut 0),
        Err(ProtocolError::UnsupportedPayload(
            wire::Payload::ReplayAnalysisReady
        ))
    );
}

#[test]
fn extension_hook_receives_unhandled_payloads_once()
-> Result<(), Box<dyn std::error::Error>> {
    let packet = encode_command(CommandKind::Shutdown, "", 0)?;
    let mut calls = 0;
    let result = capture_protocol_core::decode_size_prefixed_ext(
        &packet,
        &mut 0,
        |payload_type, _envelope| {
            calls += 1;
            Err::<CommonMessage, ProtocolError>(ProtocolError::UnsupportedPayload(payload_type))
        },
    );
    let message = result?;
    let CommonMessage::Command(command) = message else {
        return Err("command expected".into());
    };
    assert_eq!(command.kind, CommandKind::Shutdown);
    assert_eq!(calls, 0);

    let mut builder = FlatBufferBuilder::new();
    let payload =
        wire::ReplayAnalysisReady::create(&mut builder, &wire::ReplayAnalysisReadyArgs::default());
    let envelope = wire::Envelope::create(
        &mut builder,
        &wire::EnvelopeArgs {
            version: 1,
            payload_type: wire::Payload::ReplayAnalysisReady,
            payload: Some(payload.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    let result = capture_protocol_core::decode_size_prefixed_ext(
        builder.finished_data(),
        &mut 0,
        |payload_type, _envelope| {
            calls += 1;
            Err::<CommonMessage, ProtocolError>(ProtocolError::UnsupportedPayload(payload_type))
        },
    );
    assert_eq!(
        result,
        Err(ProtocolError::UnsupportedPayload(
            wire::Payload::ReplayAnalysisReady
        ))
    );
    assert_eq!(calls, 1);
    Ok(())
}

#[test]
fn diagnostics_round_trip_preserves_recording_error_categories()
-> Result<(), Box<dyn std::error::Error>> {
    let mut report = diagnostics_report();
    report.recording.error = Some("raw failed".into());
    report.recording.error_category = Some("recording_raw_finalize".into());
    report.recording.raw_evidence.error = Some("raw failed".into());
    report.recording.raw_evidence.error_category = Some("recording_raw_finalize".into());
    report.recording.derived_mcap.error = Some("derived failed".into());
    report.recording.derived_mcap.error_category = Some("recording_derived_output".into());
    let packet = encode_diagnostics(&report)?;
    let CommonMessage::Diagnostics(decoded) = decode_size_prefixed(&packet, &mut 0)? else {
        return Err("diagnostics expected".into());
    };
    assert_eq!(
        decoded.recording.error_category.as_deref(),
        Some("recording_raw_finalize")
    );
    assert_eq!(
        decoded.recording.raw_evidence.error_category.as_deref(),
        Some("recording_raw_finalize")
    );
    assert_eq!(
        decoded.recording.derived_mcap.error_category.as_deref(),
        Some("recording_derived_output")
    );
    Ok(())
}

fn configuration_state() -> configuration::ConfigurationState {
    configuration::ConfigurationState {
        session_generation: 42,
        request_id: 1,
        requested: configuration::DeviceSensorConfiguration::default(),
        current: None,
        current_origin: wire::ValueOrigin::Unknown,
        applied: None,
        applied_origin: wire::ValueOrigin::Unknown,
        apply_status: wire::ApplyStatus::NotRequested,
        readback_mode: wire::ReadbackMode::Unavailable,
        acknowledged_request_id: 0,
        transport: configuration::TransportOptions::default(),
        visualization: configuration::VisualizationSettings::default(),
        recording: configuration::RecordingState {
            session_generation: 42,
            ..Default::default()
        },
        error: None,
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut value = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        value.push_str(&format!("{byte:02x}"));
    }
    value
}

const CAMERA_READY_HEX: &str = "78000000140000005043415000000a000c000000070008000a000000000000020c000000080008000000040008000000100000000c001400040008000c0010000c000000240000000c00000000050000d00200000e000000666978747572652d73657269616c00000e00000050726f7068657365652045564b340000";
const REPLAY_READY_HEX: &str = "7c000000140000005043415000000a000c000000070008000a000000000000020c00000008000c00070008000800000000000002100000000c001400040008000c0010000c000000240000000c00000000050000d00200000e000000666978747572652d73657269616c00000e00000050726f7068657365652045564b340000";
const SHUTDOWN_COMMAND_HEX: &str = "30000000140000005043415000000a000e000000070008000a000000000000070c00000000000600080007000600000000000004";
const SESSION_ERROR_HEX: &str = "58000000140000005043415000000a000c000000070008000a000000000000050c00000008000c0004000800080000001c000000040000000d00000063616d657261206661696c65640000000b0000006163717569736974696f6e00";
const SESSION_FINISHED_HEX: &str = "3c000000140000005043415000000a000c000000070008000a000000000000060c0000000800140004000c00080000002a00000000000000000000000000f43f";
