use evs_io::{RateRecord, SnapshotFrame, TrialWriter, read_trial};
use evs_schema::{
    EventCd, EvtFormat, LoadingMode, ReferenceChannel, SensorConfig, SensorGeometry, SourceKind,
    TrialMeta, TriggerEvent,
};
use native_recording::{NativeRecorder, SOURCE_KIND_METADATA_KEY};
use native_replay::{NativeReplayReader, ReplayOptions};
use native_stream_types::mcap_contract::{
    EVENT_CHANNEL, FRAME_CHANNEL, MESSAGE_ENCODING, RATE_CHANNEL, TRIGGER_CHANNEL,
};
use native_stream_types::recording_context::{
    ContextQuantity, ContextUnit, ContextValue, LoadingMode as NativeLoadingMode, RecordingContext,
    RecordingIntent,
};
use native_stream_types::{
    NativeBatch, NativeDeviceInfo, NativeEvent, NativeRecordingConfiguration, NativeTrigger,
};
use std::sync::Arc;
use std::time::Instant;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn native_writer_mcap_reads_through_research_reader() -> TestResult {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("native-writer.mcap");
    let device = NativeDeviceInfo {
        name: "synthetic-labeled-fixture".into(),
        serial: "native-serial".into(),
        width: 32,
        height: 24,
    };
    let mut configuration = NativeRecordingConfiguration {
        attachments: Vec::new(),
        metadata: vec![(SOURCE_KIND_METADATA_KEY.into(), "synthetic".into())],
    };
    let context = RecordingContext {
        intent: RecordingIntent::ResearchDeclared,
        loading_mode: NativeLoadingMode::Shear,
        skin_sample: ContextValue::Known("silicone-A".into()),
        drift_rate: ContextValue::Known(ContextQuantity {
            value: 1.5,
            unit: ContextUnit::MillimetersPerSecond,
        }),
        contact_force: ContextValue::Known(ContextQuantity {
            value: 2.5,
            unit: ContextUnit::RawCounts,
        }),
        contact_timing: ContextValue::Known(ContextQuantity {
            value: 10.0,
            unit: ContextUnit::Milliseconds,
        }),
        calibration_status: native_stream_types::recording_context::CalibrationStatus::Uncalibrated,
        reference_channel: ContextValue::Known("external-trigger:2".into()),
        rig_identity: ContextValue::Known("fixture-rig".into()),
        ..Default::default()
    };
    configuration.set_recording_context(&context)?;
    let mut recorder = NativeRecorder::start(&path, &device, Some(&configuration))?;
    let events = vec![
        NativeEvent {
            t_us: 100,
            x: 1,
            y: 2,
            on: true,
        },
        NativeEvent {
            t_us: 250,
            x: 4,
            y: 5,
            on: false,
        },
        NativeEvent {
            t_us: 900,
            x: 7,
            y: 8,
            on: true,
        },
    ];
    let triggers = vec![NativeTrigger {
        t_us: 150,
        id: 3,
        rising: true,
    }];
    recorder
        .submit(Arc::new(NativeBatch {
            events: events.clone(),
            triggers: triggers.clone(),
            sensor_clock_us: 900,
            received_at: Instant::now(),
            health: None,
        }))?;
    recorder.finish()?;

    let trial = read_trial(&path)?;
    assert!(trial.meta.trial_id.starts_with("bench-"));
    assert!(!trial.meta.started_at_utc.is_empty());
    assert_eq!(trial.meta.loading_mode, Some(LoadingMode::Shear));
    assert_eq!(trial.meta.skin_sample.as_deref(), Some("silicone-A"));
    assert_eq!(
        trial.meta.reference_channel,
        ReferenceChannel::ExternalTrigger
    );
    assert_eq!(trial.meta.drift_rate_setting.as_deref(), Some("1.5 mm/s"));
    assert_eq!(
        trial.meta.contact_force_setting.as_deref(),
        Some("2.5 raw_counts")
    );
    assert_eq!(
        trial.meta.contact_timing_setting.as_deref(),
        Some("10.0 ms")
    );
    assert_eq!(
        trial
            .meta
            .rig
            .fields
            .get("rig_identity")
            .map(String::as_str),
        Some("fixture-rig")
    );
    assert_eq!(
        trial.meta.source,
        SourceKind::Native {
            source_kind: "synthetic".into()
        }
    );
    let sensor = trial
        .meta
        .sensor
        .as_ref()
        .ok_or("native trial sensor metadata is missing")?;
    assert_eq!(sensor.name.as_deref(), Some("synthetic-labeled-fixture"));
    assert_eq!(sensor.serial.as_deref(), Some("native-serial"));
    assert_eq!(
        sensor.geometry,
        Some(SensorGeometry {
            width: 32,
            height: 24
        })
    );
    assert_eq!(
        trial.events,
        events
            .iter()
            .map(|event| EventCd {
                t_sensor_us: event.t_us,
                x: event.x,
                y: event.y,
                polarity: event.on,
            })
            .collect::<Vec<_>>()
    );
    assert_eq!(
        trial.triggers,
        triggers
            .iter()
            .map(|trigger| TriggerEvent {
                t_sensor_us: trigger.t_us,
                id: trigger.id,
                rising: trigger.rising,
            })
            .collect::<Vec<_>>()
    );
    assert!(!trial.rates.is_empty());
    let stats_text = trial
        .stats_json
        .as_deref()
        .ok_or("native trial stats JSON is missing")?;
    let stats: serde_json::Value = serde_json::from_str(stats_text)?;
    assert_eq!(stats["events_total"], "3");
    assert_eq!(stats["triggers_total"], "1");
    Ok(())
}

#[test]
fn research_writer_mcap_reads_through_native_reader_and_back() -> TestResult {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("research-writer.mcap");
    let mut meta = TrialMeta::new("research-native-roundtrip", "2026-12-16T00:00:00Z");
    meta.loading_mode = Some(LoadingMode::Pressure);
    meta.skin_sample = Some("silicone-A".into());
    meta.reference_channel = ReferenceChannel::ExternalTrigger;
    meta.contact_force_setting = Some("12 mN".into());
    meta.sensor = Some(SensorConfig {
        name: Some("Prophesee EVK4".into()),
        serial: Some("research-serial".into()),
        geometry: Some(SensorGeometry {
            width: 64,
            height: 48,
        }),
        evt_format: Some(EvtFormat::Evt30),
        contrast_threshold_setting_verbatim: Some("ct-42".into()),
        biases_verbatim: Some("biases-fixed".into()),
    });
    meta.source = SourceKind::Camera {
        device: "Prophesee EVK4".into(),
    };
    let events: Vec<EventCd> = (0..8_u64)
        .map(|index| EventCd {
            t_sensor_us: 1_000 + index * 37,
            x: (index * 3) as u16,
            y: (index * 2) as u16,
            polarity: index.is_multiple_of(2),
        })
        .collect();
    let triggers = vec![
        TriggerEvent {
            t_sensor_us: 1_100,
            id: 0,
            rising: true,
        },
        TriggerEvent {
            t_sensor_us: 1_250,
            id: 1,
            rising: false,
        },
    ];
    let rates = vec![RateRecord {
        window_center_sensor_us: 5_000,
        total_hz: 120.0,
        on_hz: 80.0,
        off_hz: 40.0,
        trig_rising_hz: 1.0,
    }];
    let snapshot = SnapshotFrame {
        frame_center_sensor_us: 5_000,
        width: 4,
        height: 3,
        rgb8_row_major: (0..36).collect(),
    };
    {
        let mut writer = TrialWriter::create(&path, &meta)?;
        writer.write_events(&events)?;
        writer.write_triggers(&triggers)?;
        writer.write_rates(&rates)?;
        writer.write_snapshot(&snapshot)?;
        writer.finish(r#"{"events_total":8}"#)?;
    }

    let options = ReplayOptions {
        background_index: false,
        ..ReplayOptions::default()
    };
    let mut reader = NativeReplayReader::open_with_options(&path, options)?;
    assert_eq!(reader.geometry().width(), 64);
    assert_eq!(reader.geometry().height(), 48);
    assert_eq!(reader.info().declared_event_count, Some(8));
    assert_eq!(reader.info().declared_trigger_count, Some(2));
    reader.index_now()?;
    assert_eq!(reader.info().indexed_event_count, 8);
    assert_eq!(reader.info().indexed_trigger_count, 2);
    let mut batch = NativeBatch {
        events: Vec::new(),
        triggers: Vec::new(),
        sensor_clock_us: 0,
        received_at: Instant::now(),
        health: None,
    };
    let mut replay_events = Vec::new();
    let mut replay_triggers = Vec::new();
    while reader.read_batch_into(&mut batch)? {
        replay_events.extend(batch.events.iter().map(|event| EventCd {
            t_sensor_us: event.t_us,
            x: event.x,
            y: event.y,
            polarity: event.on,
        }));
        replay_triggers.extend(batch.triggers.iter().map(|trigger| TriggerEvent {
            t_sensor_us: trigger.t_us,
            id: trigger.id,
            rising: trigger.rising,
        }));
    }
    assert_eq!(replay_events, events);
    assert_eq!(replay_triggers, triggers);

    let bytes = std::fs::read(&path)?;
    let summary = mcap::Summary::read(&bytes)?.ok_or("MCAP summary is missing")?;
    for channel in summary.channels.values() {
        let spec = match channel.topic.as_str() {
            topic if topic == EVENT_CHANNEL.topic => EVENT_CHANNEL,
            topic if topic == TRIGGER_CHANNEL.topic => TRIGGER_CHANNEL,
            topic if topic == RATE_CHANNEL.topic => RATE_CHANNEL,
            topic if topic == FRAME_CHANNEL.topic => FRAME_CHANNEL,
            other => return Err(format!("unexpected research channel {other}").into()),
        };
        assert_eq!(channel.message_encoding, MESSAGE_ENCODING);
        let schema = channel
            .schema
            .as_ref()
            .ok_or("research channel schema is missing")?;
        assert_eq!(schema.name, spec.schema_name);
        assert_eq!(schema.encoding, MESSAGE_ENCODING);
        assert_eq!(schema.data.as_ref(), spec.schema);
    }
    let metadata_names: Vec<&str> = summary
        .metadata_indexes
        .iter()
        .map(|index| index.name.as_str())
        .collect();
    assert!(metadata_names.contains(&"bench"));
    assert!(metadata_names.contains(&"recording_context"));
    assert!(metadata_names.contains(&"run_stats"));
    let attachment_names: Vec<&str> = summary
        .attachment_indexes
        .iter()
        .map(|index| index.name.as_str())
        .collect();
    assert!(attachment_names.contains(&"device.pcapmsg"));
    assert!(attachment_names.contains(&"completion.pcapmsg"));

    let trial = read_trial(&path)?;
    assert_eq!(trial.meta.trial_id, meta.trial_id);
    assert_eq!(trial.meta.started_at_utc, meta.started_at_utc);
    assert_eq!(trial.meta.loading_mode, meta.loading_mode);
    assert_eq!(trial.meta.skin_sample, meta.skin_sample);
    assert_eq!(trial.meta.reference_channel, meta.reference_channel);
    assert_eq!(trial.meta.contact_force_setting, meta.contact_force_setting);
    assert_eq!(trial.meta.source, meta.source);
    let sensor = trial
        .meta
        .sensor
        .as_ref()
        .ok_or("research trial sensor metadata is missing")?;
    let expected_sensor = meta
        .sensor
        .as_ref()
        .ok_or("expected sensor metadata is missing")?;
    assert_eq!(sensor.name, expected_sensor.name);
    assert_eq!(sensor.serial, expected_sensor.serial);
    assert_eq!(sensor.geometry, expected_sensor.geometry);
    assert_eq!(sensor.evt_format, expected_sensor.evt_format);
    assert_eq!(
        sensor.contrast_threshold_setting_verbatim,
        expected_sensor.contrast_threshold_setting_verbatim
    );
    assert_eq!(sensor.biases_verbatim, expected_sensor.biases_verbatim);
    assert_eq!(trial.events, events);
    assert_eq!(trial.triggers, triggers);
    assert_eq!(trial.rates, rates);
    assert_eq!(trial.snapshots, vec![snapshot]);
    assert_eq!(trial.stats_json.as_deref(), Some(r#"{"events_total":8}"#));
    Ok(())
}

#[test]
fn legacy_recording_context_metadata_on_disk_contract_is_pinned() -> TestResult {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("legacy-context.mcap");
    let mut meta = TrialMeta::new("legacy-context", "2026-12-16T00:00:00Z");
    meta.loading_mode = Some(LoadingMode::Pressure);
    meta.skin_sample = Some("silicone-A".into());
    meta.reference_channel = ReferenceChannel::ExternalTrigger;
    meta.rig.set("rig_identity", "legacy-rig");
    meta.drift_rate_setting = Some("0.5 mm/s".into());
    meta.contact_force_setting = Some("12 mN".into());
    meta.contact_timing_setting = Some("20 ms".into());
    meta.sensor = Some(SensorConfig {
        name: Some("Prophesee EVK4".into()),
        serial: Some("legacy-serial".into()),
        geometry: Some(SensorGeometry {
            width: 64,
            height: 48,
        }),
        evt_format: Some(EvtFormat::Evt30),
        contrast_threshold_setting_verbatim: Some("ct-42".into()),
        biases_verbatim: Some("biases-fixed".into()),
    });
    {
        let writer = TrialWriter::create(&path, &meta)?;
        writer.finish("{}")?;
    }
    let bytes = std::fs::read(&path)?;
    let summary = mcap::Summary::read(&bytes)?.ok_or("MCAP summary is missing")?;
    let context_index = summary
        .metadata_indexes
        .iter()
        .find(|index| index.name == "recording_context")
        .ok_or("recording_context metadata index is missing")?;
    let context_record = mcap::read::metadata(&bytes, context_index)?;
    assert_eq!(context_record.name, "recording_context");
    assert_eq!(
        context_record
            .metadata
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect::<Vec<_>>(),
        [
            ("calibration_reference.state", "unknown"),
            ("calibration_reference.value", ""),
            ("calibration_status", "unknown"),
            ("contact_force.state", "unknown"),
            ("contact_force.unit", "unspecified"),
            ("contact_force.value", ""),
            ("contact_timing.state", "unknown"),
            ("contact_timing.unit", "unspecified"),
            ("contact_timing.value", ""),
            ("drift_rate.state", "unknown"),
            ("drift_rate.unit", "unspecified"),
            ("drift_rate.value", ""),
            ("intent", "bench"),
            ("loading_mode", "pressure"),
            ("profile_identity.state", "unknown"),
            ("profile_identity.value", ""),
            ("profile_sha256.state", "unknown"),
            ("profile_sha256.value", ""),
            ("qualification", "operator_declaration_not_validation"),
            ("reference_channel.state", "known"),
            ("reference_channel.value", "external-trigger"),
            ("rig_identity.state", "known"),
            ("rig_identity.value", "legacy-rig"),
            ("schema_version", "1"),
            ("skin_sample.state", "known"),
            ("skin_sample.value", "silicone-A"),
        ]
    );
    let bench_index = summary
        .metadata_indexes
        .iter()
        .find(|index| index.name == "bench")
        .ok_or("bench metadata index is missing")?;
    let bench = mcap::read::metadata(&bytes, bench_index)?.metadata;
    for (key, value) in [
        ("drift_rate_setting", "0.5 mm/s"),
        ("contact_force_setting", "12 mN"),
        ("contact_timing_setting", "20 ms"),
        ("contrast_threshold_setting", "ct-42"),
        ("biases", "biases-fixed"),
    ] {
        assert_eq!(bench.get(key).map(String::as_str), Some(value));
    }
    let trial = read_trial(&path)?;
    assert_eq!(trial.meta.drift_rate_setting.as_deref(), Some("0.5 mm/s"));
    assert_eq!(trial.meta.contact_force_setting.as_deref(), Some("12 mN"));
    assert_eq!(trial.meta.contact_timing_setting.as_deref(), Some("20 ms"));
    assert_eq!(
        trial
            .meta
            .rig
            .fields
            .get("rig_identity")
            .map(String::as_str),
        Some("legacy-rig")
    );
    Ok(())
}
