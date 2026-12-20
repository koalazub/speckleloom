use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use capture_protocol_core::{recording_context as context_protocol, wire};
use native_recording::{
    NativeRecorder, NativeRecordingError, NativeRecordingFinalizeError, NativeRecordingPhase,
    RecordingTopic, SOURCE_KIND_METADATA_KEY,
};
use native_stream_types::clock::ClockAnchor;
use native_stream_types::{
    LvdtBatch, LvdtChannel, LvdtSample, MAX_NATIVE_RECORDING_BYTES, NativeBatch, NativeDeviceInfo,
    NativeEvent, NativeRecordingConfiguration, NativeTrigger, PiezoBatch, PiezoSample,
    decode_lvdt_batch, decode_piezo_batch, mcap_contract::MESSAGE_ENCODING,
};

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

type EventRecord = (u64, u16, u16, bool);
type TriggerRecord = (u64, u8, bool);

fn invalid_data(message: impl Into<String>) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, message.into())
}

fn payload_header<'a>(
    data: &'a [u8],
    magic: &[u8; 4],
) -> Result<(usize, &'a [u8]), Box<dyn std::error::Error>> {
    let Some(rest) = data.strip_prefix(magic.as_slice()) else {
        return Err(invalid_data(format!("payload does not begin with {magic:?}")).into());
    };
    let Some((count_bytes, body)) = rest.split_first_chunk::<4>() else {
        return Err(invalid_data("payload is missing its four-byte record count").into());
    };
    let count = usize::try_from(u32::from_le_bytes(*count_bytes))?;
    Ok((count, body))
}

fn parse_events_payload(data: &[u8]) -> Result<Vec<EventRecord>, Box<dyn std::error::Error>> {
    let (count, body) = payload_header(data, b"EVB1")?;
    let Some((base_bytes, records_data)) = body.split_first_chunk::<8>() else {
        return Err(invalid_data("event payload is missing its eight-byte base timestamp").into());
    };
    let base = u64::from_le_bytes(*base_bytes);
    let (records, remainder) = records_data.as_chunks::<10>();
    if !remainder.is_empty() || records.len() != count {
        return Err(invalid_data(format!(
            "event payload expected {count} ten-byte records, found {} records and {} trailing bytes",
            records.len(),
            remainder.len()
        ))
        .into());
    }
    let mut events = Vec::with_capacity(count);
    for record in records {
        let [delta0, delta1, delta2, delta3, x0, x1, y0, y1, on, reserved] = *record;
        if reserved != 0 {
            return Err(invalid_data("event payload reserved byte is nonzero").into());
        }
        events.push((
            base + u64::from(u32::from_le_bytes([delta0, delta1, delta2, delta3])),
            u16::from_le_bytes([x0, x1]),
            u16::from_le_bytes([y0, y1]),
            on != 0,
        ));
    }
    Ok(events)
}

fn parse_triggers_payload(data: &[u8]) -> Result<Vec<TriggerRecord>, Box<dyn std::error::Error>> {
    let (count, body) = payload_header(data, b"TRG1")?;
    let (records, remainder) = body.as_chunks::<10>();
    if !remainder.is_empty() || records.len() != count {
        return Err(invalid_data(format!(
            "trigger payload expected {count} ten-byte records, found {} records and {} trailing bytes",
            records.len(),
            remainder.len()
        ))
        .into());
    }
    let mut triggers = Vec::with_capacity(count);
    for record in records {
        let [t0, t1, t2, t3, t4, t5, t6, t7, id, rising] = *record;
        triggers.push((
            u64::from_le_bytes([t0, t1, t2, t3, t4, t5, t6, t7]),
            id,
            rising != 0,
        ));
    }
    Ok(triggers)
}

fn validate_rates_payload(data: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
    let (count, body) = payload_header(data, b"RTE1")?;
    assert!((1..=4096).contains(&count));
    let expected_bytes = count
        .checked_mul(24)
        .ok_or_else(|| invalid_data("rate payload byte length overflows"))?;
    if body.len() != expected_bytes {
        return Err(invalid_data(format!(
            "rate payload expected {expected_bytes} row bytes, found {}",
            body.len()
        ))
        .into());
    }
    Ok(())
}

struct ScratchDirectory(PathBuf);

impl ScratchDirectory {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let Some(root_os) = std::env::var_os("TMPDIR") else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "scratch TMPDIR is not set",
            )
            .into());
        };
        let root = PathBuf::from(root_os);
        let unique = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let sequence = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let path = root.join(format!(
            "native-recording-{}-{unique}-{sequence}",
            std::process::id()
        ));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchDirectory {
    fn drop(&mut self) {
        match fs::remove_dir_all(&self.0) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                eprintln!(
                    "cannot remove scratch directory {}: {error}",
                    self.0.display()
                );
            }
        }
    }
}

fn device() -> NativeDeviceInfo {
    NativeDeviceInfo {
        name: "synthetic-labeled-fixture".into(),
        serial: "native-recording-test".into(),
        width: 32,
        height: 24,
    }
}

fn configuration() -> NativeRecordingConfiguration {
    NativeRecordingConfiguration {
        attachments: Vec::new(),
        metadata: vec![
            (SOURCE_KIND_METADATA_KEY.into(), "synthetic".into()),
            (
                "fixture_label".into(),
                "generated behavioral fixture".into(),
            ),
        ],
    }
}

fn batch(
    events: Vec<NativeEvent>,
    triggers: Vec<NativeTrigger>,
    sensor_clock_us: u64,
) -> Arc<NativeBatch> {
    Arc::new(NativeBatch {
        events,
        triggers,
        sensor_clock_us,
        received_at: Instant::now(),
        health: None,
    })
}

fn declared_recording_context() -> context_protocol::RecordingContext {
    use context_protocol::*;
    RecordingContext {
        intent: RecordingIntent::ResearchDeclared,
        loading_mode: LoadingMode::Shear,
        skin_sample: ContextValue::Known("fixture silicone α".into()),
        drift_rate: ContextValue::Known(ContextQuantity {
            value: -0.25,
            unit: ContextUnit::MillimetersPerSecond,
        }),
        contact_force: ContextValue::Known(ContextQuantity {
            value: 12.5,
            unit: ContextUnit::RawCounts,
        }),
        contact_timing: ContextValue::NotApplicable,
        calibration_status: CalibrationStatus::Uncalibrated,
        calibration_reference: ContextValue::NotApplicable,
        reference_channel: ContextValue::Known("external-trigger:3".into()),
        rig_identity: ContextValue::Known("fixture-rig".into()),
        profile_identity: ContextValue::Known("fixture-profile".into()),
        profile_sha256: ContextValue::Known("a".repeat(64)),
    }
}

#[test]
fn recording_context_native_writer_snapshot_and_command_round_trip()
-> Result<(), Box<dyn std::error::Error>> {
    use context_protocol::{
        CalibrationStatus, ContextQuantity, ContextUnit, ContextValue, LoadingMode,
        RecordingContext,
    };
    let scratch = ScratchDirectory::new()?;
    let path = scratch.path().join("context.mcap");
    let default_path = scratch.path().join("default.mcap");
    let expected = declared_recording_context();
    let default_recorder = NativeRecorder::start(&default_path, &device(), Some(&configuration()))?;
    let default_bytes = default_recorder.stats().configuration_bytes;
    default_recorder.finish()?;
    let mut configuration = configuration();
    configuration.set_recording_context(&expected)?;
    let mut recorder = NativeRecorder::start(&path, &device(), Some(&configuration))?;
    let stats = recorder.stats();
    assert!(stats.configuration_bytes > default_bytes);
    assert!(stats.retained_bytes <= MAX_NATIVE_RECORDING_BYTES);
    configuration.set_recording_context(&context_protocol::RecordingContext::default())?;
    assert_ne!(configuration.recording_context()?, expected);
    recorder.submit(batch(
        vec![
            NativeEvent {
                t_us: 100,
                x: 2,
                y: 3,
                on: true,
            },
            NativeEvent {
                t_us: 200,
                x: 4,
                y: 5,
                on: false,
            },
        ],
        vec![NativeTrigger {
            t_us: 150,
            id: 3,
            rising: true,
        }],
        200,
    ))?;
    recorder.finish()?;
    assert!(!path.with_extension("mcap.incomplete").exists());
    let mut parity_contexts = vec![
        RecordingContext::default(),
        expected.clone(),
        RecordingContext {
            loading_mode: LoadingMode::NotApplicable,
            skin_sample: ContextValue::NotApplicable,
            drift_rate: ContextValue::NotApplicable,
            contact_force: ContextValue::NotApplicable,
            contact_timing: ContextValue::NotApplicable,
            calibration_status: CalibrationStatus::NotApplicable,
            ..Default::default()
        },
    ];
    for value in [0.0, -0.0, 1.0, 1e-5, 1e-4, 5e-324, 1e12] {
        parity_contexts.push(RecordingContext {
            drift_rate: ContextValue::Known(ContextQuantity {
                value: -value,
                unit: ContextUnit::MicrometersPerSecond,
            }),
            contact_force: ContextValue::Known(ContextQuantity {
                value,
                unit: ContextUnit::Newtons,
            }),
            contact_timing: ContextValue::Known(ContextQuantity {
                value,
                unit: ContextUnit::Seconds,
            }),
            calibration_status: CalibrationStatus::OperatorDeclaredCalibrated,
            calibration_reference: ContextValue::Known(
                "fixture calibration reference, operator declaration only".into(),
            ),
            ..expected.clone()
        });
    }
    for (index, context) in parity_contexts.iter().enumerate() {
        let mut parity_configuration = configuration.clone();
        parity_configuration.set_recording_context(context)?;
        NativeRecorder::start(
            &scratch.path().join(format!("parity-{index}.mcap")),
            &device(),
            Some(&parity_configuration),
        )?
        .finish()?;
    }
    let packet = context_protocol::encode_start_recording("/fixture.mcap", 50, &expected)?;
    let envelope = wire::size_prefixed_root_as_envelope(&packet)?;
    let command = envelope
        .payload_as_command()
        .ok_or_else(|| invalid_data("encoded start recording envelope has no command payload"))?;
    assert_eq!(context_protocol::command_context(command)?, expected);
    println!(
        "context_snapshot=immutable context_fields=26 command_round_trip=verified native_variants=10"
    );
    Ok(())
}

#[test]
fn recording_context_invalid_metadata_fails_before_file_creation()
-> Result<(), Box<dyn std::error::Error>> {
    let scratch = ScratchDirectory::new()?;
    for (index, (key, value)) in [
        ("schema_version", "2"),
        ("intent", "validated_research"),
        ("contact_force.unit", "ms"),
        ("contact_force.value", "NaN"),
        ("contact_timing.value", "10"),
        ("profile_sha256.value", "invented"),
    ]
    .into_iter()
    .enumerate()
    {
        let path = scratch.path().join(format!("invalid-{index}.mcap"));
        let mut configuration = configuration();
        configuration.set_recording_context(&declared_recording_context())?;
        let field = format!("recording_context.{key}");
        let Some((_, entry_value)) = configuration
            .metadata
            .iter_mut()
            .find(|(name, _)| name == &field)
        else {
            return Err(format!("recording context metadata field {field} is missing").into());
        };
        *entry_value = value.into();
        match NativeRecorder::start(&path, &device(), Some(&configuration)) {
            Err(NativeRecordingError::Configuration(_)) => {}
            Err(other) => {
                return Err(
                    format!("expected configuration rejection for {field}, got {other:?}").into(),
                );
            }
            Ok(_) => {
                return Err(
                    format!("invalid recording context metadata {field} must be rejected").into(),
                );
            }
        }
        assert!(!path.exists());
        assert!(!path.with_extension("mcap.incomplete").exists());
    }
    let path = scratch.path().join("partial.mcap");
    let mut configuration = configuration();
    configuration
        .metadata
        .push(("recording_context.intent".into(), "bench".into()));
    match NativeRecorder::start(&path, &device(), Some(&configuration)) {
        Err(NativeRecordingError::Configuration(_)) => {}
        Err(other) => {
            return Err(format!(
                "expected configuration rejection for partial context, got {other:?}"
            )
            .into());
        }
        Ok(_) => return Err("partial recording context metadata must be rejected".into()),
    }
    assert!(!path.exists());
    Ok(())
}

#[test]
fn actual_native_mcap_round_trips_through_the_native_reader()
-> Result<(), Box<dyn std::error::Error>> {
    let scratch = ScratchDirectory::new()?;
    let path = match std::env::var_os("NATIVE_RECORDING_TEST_ARTIFACT_DIR") {
        Some(directory) => {
            let unique = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
            PathBuf::from(directory).join(format!(
                "native-synthetic-fixture-{}-{unique}.mcap",
                std::process::id()
            ))
        }
        None => scratch.path().join("native-synthetic-fixture.mcap"),
    };
    let first = batch(
        vec![
            NativeEvent {
                t_us: 100,
                x: 2,
                y: 3,
                on: true,
            },
            NativeEvent {
                t_us: 120,
                x: 5,
                y: 8,
                on: false,
            },
            NativeEvent {
                t_us: 130,
                x: 31,
                y: 23,
                on: true,
            },
        ],
        vec![
            NativeTrigger {
                t_us: 110,
                id: 3,
                rising: true,
            },
            NativeTrigger {
                t_us: 129,
                id: 4,
                rising: false,
            },
        ],
        130,
    );
    let second_base = u64::from(u32::MAX) + 103;
    let second_far = second_base + u64::from(u32::MAX) + 1;
    let second = batch(
        vec![
            NativeEvent {
                t_us: second_base,
                x: 9,
                y: 10,
                on: false,
            },
            NativeEvent {
                t_us: second_base + 1,
                x: 11,
                y: 12,
                on: true,
            },
            NativeEvent {
                t_us: second_far,
                x: 13,
                y: 14,
                on: false,
            },
        ],
        vec![
            NativeTrigger {
                t_us: second_base + 2,
                id: 7,
                rising: true,
            },
            NativeTrigger {
                t_us: second_far + 1,
                id: 8,
                rising: false,
            },
        ],
        second_far + 1,
    );
    let mut recorder = NativeRecorder::start(&path, &device(), Some(&configuration()))?;
    assert!(path.with_extension("mcap.incomplete").is_file());
    recorder.submit(first)?;
    recorder.submit(second)?;
    let live = recorder.stats();
    assert_eq!(live.phase, NativeRecordingPhase::Recording);
    assert!(live.queue_bytes <= live.queue_capacity_bytes);
    assert!(live.retained_bytes <= live.retained_limit_bytes);
    assert_eq!(live.retained_limit_bytes, MAX_NATIVE_RECORDING_BYTES);
    let receipt = recorder.finish()?;
    assert!(!path.with_extension("mcap.incomplete").exists());
    assert!(!path.with_extension("mcap.incomplete.recovery").exists());
    assert_eq!(receipt.events_written, 6);
    assert_eq!(receipt.triggers_written, 4);
    assert!(receipt.bytes_written > 0);
    assert_eq!(fs::metadata(&path)?.len(), receipt.bytes_written);
    println!(
        "rust_artifact={} events_written={} triggers_written={} bytes_written={}",
        path.display(),
        receipt.events_written,
        receipt.triggers_written,
        receipt.bytes_written
    );
    verify_native_readback(&path)?;
    Ok(())
}

#[test]
fn byte_overflow_is_sticky_and_cannot_return_a_success_receipt()
-> Result<(), Box<dyn std::error::Error>> {
    let scratch = ScratchDirectory::new()?;
    let path = scratch.path().join("overflow-synthetic-fixture.mcap");
    let attachment_bytes = 7 * 1024 * 1024 / 2;
    let configuration = NativeRecordingConfiguration {
        attachments: vec![
            (
                "fixture-a.bin".into(),
                "application/octet-stream".into(),
                vec![0; attachment_bytes],
            ),
            (
                "fixture-b.bin".into(),
                "application/octet-stream".into(),
                vec![0; attachment_bytes],
            ),
        ],
        metadata: vec![(SOURCE_KIND_METADATA_KEY.into(), "synthetic".into())],
    };
    let mut recorder = NativeRecorder::start(&path, &device(), Some(&configuration))?;
    let capacity = recorder.stats().queue_capacity_bytes;
    let event_count = capacity / std::mem::size_of::<NativeEvent>() + 1;
    let oversized = batch(
        vec![
            NativeEvent {
                t_us: 1,
                x: 0,
                y: 0,
                on: false,
            };
            event_count
        ],
        Vec::new(),
        1,
    );
    let error = match recorder.submit(oversized) {
        Ok(()) => return Err("oversized batch must be rejected without blocking".into()),
        Err(error) => error,
    };
    match &error {
        NativeRecordingError::Admission { message, .. } => assert!(message.contains("overflow")),
        other => {
            return Err(format!(
                "expected Admission overflow error for oversized batch, got {other:?}"
            )
            .into());
        }
    }
    let stats = recorder.stats();
    assert_eq!(stats.phase, NativeRecordingPhase::Failed);
    assert!(
        stats
            .error
            .as_deref()
            .is_some_and(|message| message.contains("overflow"))
    );
    assert_eq!(stats.queue_bytes, 0);
    assert!(stats.retained_bytes <= MAX_NATIVE_RECORDING_BYTES);
    let finish_error = match recorder.finish() {
        Ok(_) => return Err("failed recording must not produce a success receipt".into()),
        Err(error) => error,
    };
    match finish_error {
        NativeRecordingFinalizeError::Failed { .. } => {}
        other => {
            return Err(format!(
                "expected failed finalization for overflowed recording, got {other:?}"
            )
            .into());
        }
    }
    assert!(path.with_extension("mcap.incomplete").is_file());
    Ok(())
}

#[test]
fn existing_destinations_and_missing_output_directories_fail_without_overwrite()
-> Result<(), Box<dyn std::error::Error>> {
    let scratch = ScratchDirectory::new()?;
    let existing = scratch.path().join("existing.mcap");
    fs::write(&existing, b"preserve-existing-bytes")?;
    let error = match NativeRecorder::start(&existing, &device(), None) {
        Ok(_) => return Err("existing destination must be rejected".into()),
        Err(error) => error,
    };
    match error {
        NativeRecordingError::CreateFile { path, .. } => assert_eq!(path, existing),
        other => {
            return Err(format!(
                "expected CreateFile error for existing destination, got {other:?}"
            )
            .into());
        }
    }
    assert_eq!(fs::read(&existing)?, b"preserve-existing-bytes".to_vec());

    let missing_parent = scratch.path().join("missing").join("recording.mcap");
    let error = match NativeRecorder::start(&missing_parent, &device(), None) {
        Ok(_) => return Err("missing parent must be reported".into()),
        Err(error) => error,
    };
    match error {
        NativeRecordingError::CreateFile { path, .. } => assert_eq!(path, missing_parent),
        other => {
            return Err(
                format!("expected CreateFile error for missing parent, got {other:?}").into(),
            );
        }
    }
    assert!(!missing_parent.exists());
    Ok(())
}

#[test]
fn device_geometry_failure_preserves_sensor_geometry_source()
-> Result<(), Box<dyn std::error::Error>> {
    let scratch = ScratchDirectory::new()?;
    let path = scratch.path().join("invalid-geometry.mcap");
    let invalid = NativeDeviceInfo {
        name: "device".into(),
        serial: "serial".into(),
        width: 0,
        height: 720,
    };
    let error = match NativeRecorder::start(&path, &invalid, None) {
        Ok(_) => return Err("zero-width device geometry must be rejected".into()),
        Err(error) => error,
    };
    assert!(matches!(error, NativeRecordingError::DeviceGeometry(_)));
    let Some(source) = std::error::Error::source(&error) else {
        return Err("device geometry error must preserve its source".into());
    };
    assert!(
        source
            .downcast_ref::<native_stream_types::SensorGeometryError>()
            .is_some()
    );
    assert!(!path.exists());
    Ok(())
}

fn verify_native_readback(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let bytes = fs::read(path)?;
    let summary = mcap::Summary::read(&bytes)?
        .ok_or_else(|| invalid_data("native MCAP summary is missing"))?;
    assert!(summary.stats.is_some());
    assert!(!summary.chunk_indexes.is_empty());
    assert!(summary.chunk_indexes.iter().any(|chunk| {
        chunk.message_index_length > 0 && !chunk.message_index_offsets.is_empty()
    }));
    let device_index = summary
        .attachment_indexes
        .iter()
        .find(|index| index.name == "device.pcapmsg")
        .ok_or_else(|| invalid_data("native MCAP device attachment is missing"))?;
    let attachment = mcap::read::attachment(&bytes, device_index)?;
    let envelope = wire::size_prefixed_root_as_envelope(attachment.data.as_ref())?;
    let device = envelope
        .payload_as_session_ready()
        .ok_or_else(|| invalid_data("native device attachment has no session-ready payload"))?
        .device()
        .ok_or_else(|| invalid_data("native device attachment has no device identity"))?;
    assert_eq!(device.name(), Some("synthetic-labeled-fixture"));
    assert_eq!(device.serial(), Some("native-recording-test"));
    assert_eq!((device.width(), device.height()), (32, 24));
    let mut events = Vec::new();
    let mut triggers = Vec::new();
    for message in mcap::MessageStream::new(&bytes)? {
        let message = message?;
        match RecordingTopic::from_topic(&message.channel.topic) {
            Some(RecordingTopic::Events) => {
                let data = message.data.as_ref();
                events.extend(parse_events_payload(data)?);
            }
            Some(RecordingTopic::Triggers) => {
                let data = message.data.as_ref();
                triggers.extend(parse_triggers_payload(data)?);
            }
            Some(RecordingTopic::Rates) => {}
            Some(RecordingTopic::Piezo) => {
                decode_piezo_batch(message.data.as_ref()).map_err(|error| {
                    invalid_data(format!("invalid piezo payload: {error}"))
                })?;
            }
            Some(RecordingTopic::Lvdt) => {
                decode_lvdt_batch(message.data.as_ref()).map_err(|error| {
                    invalid_data(format!("invalid lvdt payload: {error}"))
                })?;
            }
            Some(RecordingTopic::ClockAnchors) => {
                ClockAnchor::decode(message.data.as_ref()).map_err(|error| {
                    invalid_data(format!("invalid clock anchor payload: {error}"))
                })?;
            }
            Some(topic) => {
                return Err(invalid_data(format!(
                    "unexpected native MCAP topic {}",
                    topic.topic()
                ))
                .into());
            }
            None => {
                return Err(invalid_data(format!(
                    "unexpected native MCAP topic {}",
                    message.channel.topic
                ))
                .into());
            }
        }
    }
    let base = u64::from(u32::MAX) + 103;
    let far = base + u64::from(u32::MAX) + 1;
    assert_eq!(
        events,
        vec![
            (100, 2, 3, true),
            (120, 5, 8, false),
            (130, 31, 23, true),
            (base, 9, 10, false),
            (base + 1, 11, 12, true),
            (far, 13, 14, false),
        ]
    );
    assert_eq!(
        triggers,
        vec![
            (110, 3, true),
            (129, 4, false),
            (base + 2, 7, true),
            (far + 1, 8, false),
        ]
    );
    println!(
        "native_reader_events={} triggers={}",
        events.len(),
        triggers.len()
    );
    Ok(())
}

#[test]
fn piezo_samples_round_trip_through_native_mcap_reader() -> Result<(), Box<dyn std::error::Error>> {
    let scratch = ScratchDirectory::new()?;
    let path = scratch.path().join("piezo.mcap");
    let mut recorder = NativeRecorder::start(&path, &device(), Some(&configuration()))?;
    let first = PiezoBatch {
        samples: vec![
            PiezoSample {
                device_us: 1_000_000,
                raw: 400,
                host_mono_ns: 9_000_000_000,
            },
            PiezoSample {
                device_us: 1_000_120,
                raw: 401,
                host_mono_ns: 9_000_120_000,
            },
            PiezoSample {
                device_us: 1_000_240,
                raw: 18_356,
                host_mono_ns: 9_000_240_000,
            },
        ],
    };
    let second = PiezoBatch {
        samples: vec![
            PiezoSample {
                device_us: 1_500_000,
                raw: 399,
                host_mono_ns: 9_500_000_000,
            },
            PiezoSample {
                device_us: 1_500_120,
                raw: 0,
                host_mono_ns: 9_500_120_000,
            },
        ],
    };
    let expected: Vec<PiezoSample> = first
        .samples
        .iter()
        .chain(second.samples.iter())
        .copied()
        .collect();
    recorder.submit_piezo(Arc::new(first))?;
    recorder.submit_piezo(Arc::new(second))?;
    let receipt = recorder.finish()?;
    assert_eq!(receipt.piezo_samples_written, 5);
    let bytes = fs::read(&path)?;
    let summary = mcap::Summary::read(&bytes)?
        .ok_or_else(|| invalid_data("piezo MCAP summary is missing"))?;
    assert!(
        summary
            .schemas
            .values()
            .any(|schema| schema.name == RecordingTopic::Piezo.schema_name()),
        "piezo schema missing from MCAP summary"
    );
    let mut decoded = Vec::new();
    let mut piezo_messages = 0usize;
    for message in mcap::MessageStream::new(&bytes)? {
        let message = message?;
        if RecordingTopic::from_topic(&message.channel.topic) == Some(RecordingTopic::Piezo) {
            piezo_messages += 1;
            assert!(message.data.starts_with(b"PZO1"));
            decoded.extend(decode_piezo_batch(message.data.as_ref())?.samples);
        }
    }
    assert_eq!(piezo_messages, 2);
    assert_eq!(decoded.len(), expected.len());
    assert_eq!(decoded, expected);
    Ok(())
}

#[test]
fn full_recording_carries_events_triggers_rates_and_piezo_samples()
-> Result<(), Box<dyn std::error::Error>> {
    let scratch = ScratchDirectory::new()?;
    let path = scratch.path().join("full-recording.mcap");
    let mut recorder = NativeRecorder::start(&path, &device(), Some(&configuration()))?;
    let expected_events = [
        (100u64, 2u16, 3u16, true),
        (120, 5, 8, false),
        (200, 9, 10, false),
        (220, 11, 12, true),
    ];
    let expected_triggers = [(110u64, 3u8, true), (210, 7, false)];
    let [
        (event_t0, event_x0, event_y0, event_on0),
        (event_t1, event_x1, event_y1, event_on1),
        (event_t2, event_x2, event_y2, event_on2),
        (event_t3, event_x3, event_y3, event_on3),
    ] = expected_events;
    let [
        (trigger_t0, trigger_id0, trigger_rising0),
        (trigger_t1, trigger_id1, trigger_rising1),
    ] = expected_triggers;
    recorder.submit(batch(
        vec![
            NativeEvent {
                t_us: event_t0,
                x: event_x0,
                y: event_y0,
                on: event_on0,
            },
            NativeEvent {
                t_us: event_t1,
                x: event_x1,
                y: event_y1,
                on: event_on1,
            },
        ],
        vec![NativeTrigger {
            t_us: trigger_t0,
            id: trigger_id0,
            rising: trigger_rising0,
        }],
        120,
    ))?;
    let first_piezo = PiezoBatch {
        samples: vec![
            PiezoSample {
                device_us: 1_000_000,
                raw: 400,
                host_mono_ns: 9_000_000_000,
            },
            PiezoSample {
                device_us: 1_000_120,
                raw: 18_356,
                host_mono_ns: 9_000_120_000,
            },
        ],
    };
    let second_piezo = PiezoBatch {
        samples: vec![PiezoSample {
            device_us: 1_500_000,
            raw: 399,
            host_mono_ns: 9_500_000_000,
        }],
    };
    let expected_piezo: Vec<PiezoSample> = first_piezo
        .samples
        .iter()
        .chain(second_piezo.samples.iter())
        .copied()
        .collect();
    recorder.submit_piezo(Arc::new(first_piezo))?;
    recorder.submit(batch(
        vec![
            NativeEvent {
                t_us: event_t2,
                x: event_x2,
                y: event_y2,
                on: event_on2,
            },
            NativeEvent {
                t_us: event_t3,
                x: event_x3,
                y: event_y3,
                on: event_on3,
            },
        ],
        vec![NativeTrigger {
            t_us: trigger_t1,
            id: trigger_id1,
            rising: trigger_rising1,
        }],
        220,
    ))?;
    recorder.submit_piezo(Arc::new(second_piezo))?;
    let receipt = recorder.finish()?;
    assert_eq!(receipt.events_written, expected_events.len() as u64);
    assert_eq!(receipt.triggers_written, expected_triggers.len() as u64);
    assert_eq!(receipt.piezo_samples_written, expected_piezo.len() as u64);
    let bytes = fs::read(&path)?;
    let summary = mcap::Summary::read(&bytes)?
        .ok_or_else(|| invalid_data("full recording MCAP summary is missing"))?;
    let mut channels_by_id: Vec<_> = summary.channels.values().collect();
    channels_by_id.sort_by_key(|channel| channel.id);
    let registered_topics: Vec<&str> = channels_by_id
        .iter()
        .map(|channel| channel.topic.as_str())
        .collect();
    let expected_registrations: Vec<&str> = RecordingTopic::ALL
        .iter()
        .map(|topic| topic.topic())
        .collect();
    assert_eq!(registered_topics, expected_registrations);
    for topic in RecordingTopic::ALL {
        let Some(channel) = summary
            .channels
            .values()
            .find(|channel| channel.topic == topic.topic())
        else {
            return Err(invalid_data(format!("missing channel for {}", topic.topic())).into());
        };
        assert_eq!(channel.message_encoding, MESSAGE_ENCODING);
        let Some(schema) = channel.schema.as_ref() else {
            return Err(invalid_data(format!("missing schema for {}", topic.topic())).into());
        };
        assert_eq!(schema.name, topic.schema_name());
        assert_eq!(schema.encoding, MESSAGE_ENCODING);
        assert_eq!(schema.data.as_ref(), topic.schema());
    }
    let mut events = Vec::new();
    let mut triggers = Vec::new();
    let mut piezo = Vec::new();
    let mut lvdt = Vec::new();
    let mut rates_messages = 0usize;
    let mut clock_anchor_messages = 0usize;
    for message in mcap::MessageStream::new(&bytes)? {
        let message = message?;
        let data = message.data.as_ref();
        match RecordingTopic::from_topic(&message.channel.topic) {
            Some(RecordingTopic::Events) => events.extend(parse_events_payload(data)?),
            Some(RecordingTopic::Triggers) => triggers.extend(parse_triggers_payload(data)?),
            Some(RecordingTopic::Rates) => {
                validate_rates_payload(data)?;
                rates_messages += 1;
            }
            Some(RecordingTopic::Piezo) => {
                piezo.extend(decode_piezo_batch(data)?.samples);
            }
            Some(RecordingTopic::Lvdt) => {
                lvdt.extend(decode_lvdt_batch(data)?.samples);
            }
            Some(RecordingTopic::ClockAnchors) => {
                ClockAnchor::decode(data).map_err(|error| {
                    invalid_data(format!("invalid clock anchor payload: {error}"))
                })?;
                clock_anchor_messages += 1;
            }
            Some(topic) => {
                return Err(invalid_data(format!(
                    "unexpected full recording topic {}",
                    topic.topic()
                ))
                .into());
            }
            None => {
                return Err(invalid_data(format!(
                    "unexpected full recording topic {}",
                    message.channel.topic
                ))
                .into());
            }
        }
    }
    assert_eq!(events, expected_events);
    assert_eq!(triggers, expected_triggers);
    assert!(rates_messages > 0);
    assert!(clock_anchor_messages > 0);
    assert_eq!(piezo.len(), expected_piezo.len());
    assert_eq!(piezo, expected_piezo);
    assert!(lvdt.is_empty());
    Ok(())
}

#[test]
fn lvdt_samples_round_trip_through_native_mcap_reader() -> Result<(), Box<dyn std::error::Error>> {
    let scratch = ScratchDirectory::new()?;
    let path = scratch.path().join("lvdt.mcap");
    let mut recorder = NativeRecorder::start(&path, &device(), Some(&configuration()))?;
    let first = LvdtBatch {
        channel: LvdtChannel::Three,
        samples: vec![
            LvdtSample {
                host_mono_ns: 9_000_000_000,
                voltage_v: -0.125,
            },
            LvdtSample {
                host_mono_ns: 9_000_100_000,
                voltage_v: 0.375,
            },
        ],
    };
    let second = LvdtBatch {
        channel: LvdtChannel::Three,
        samples: vec![LvdtSample {
            host_mono_ns: 9_500_000_000,
            voltage_v: 0.5,
        }],
    };
    let expected: Vec<LvdtSample> = first
        .samples
        .iter()
        .chain(second.samples.iter())
        .copied()
        .collect();
    recorder.submit_lvdt(Arc::new(first))?;
    recorder.submit_lvdt(Arc::new(second))?;
    let receipt = recorder.finish()?;
    assert_eq!(receipt.lvdt_samples_written, 3);
    assert_eq!(receipt.events_written, 0);
    assert_eq!(receipt.triggers_written, 0);
    assert_eq!(receipt.piezo_samples_written, 0);
    let bytes = fs::read(&path)?;
    let summary = mcap::Summary::read(&bytes)?
        .ok_or_else(|| invalid_data("lvdt MCAP summary is missing"))?;
    assert!(
        summary
            .schemas
            .values()
            .any(|schema| schema.name == RecordingTopic::Lvdt.schema_name()),
        "lvdt schema missing from MCAP summary"
    );
    let mut decoded = Vec::new();
    let mut lvdt_messages = 0usize;
    for message in mcap::MessageStream::new(&bytes)? {
        let message = message?;
        if RecordingTopic::from_topic(&message.channel.topic) == Some(RecordingTopic::Lvdt) {
            lvdt_messages += 1;
            assert!(message.data.starts_with(b"LVD1"));
            let batch = decode_lvdt_batch(message.data.as_ref())?;
            assert_eq!(batch.channel, LvdtChannel::Three);
            decoded.extend(batch.samples);
        }
    }
    assert_eq!(lvdt_messages, 2);
    assert_eq!(decoded, expected);
    Ok(())
}
