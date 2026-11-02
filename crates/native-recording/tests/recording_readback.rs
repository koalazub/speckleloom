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
use native_recording::{NativeRecorder, NativeRecordingPhase, SOURCE_KIND_METADATA_KEY};
use native_stream_types::{
    MAX_NATIVE_RECORDING_BYTES, NativeBatch, NativeDeviceInfo, NativeEvent,
    NativeRecordingConfiguration, NativeTrigger,
};

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

struct ScratchDirectory(PathBuf);

impl ScratchDirectory {
    fn new() -> Self {
        let root = PathBuf::from(std::env::var_os("TMPDIR").expect("scratch TMPDIR"));
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock after Unix epoch")
            .as_nanos();
        let sequence = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let path = root.join(format!(
            "native-recording-{}-{unique}-{sequence}",
            std::process::id()
        ));
        fs::create_dir(&path).expect("create isolated recording test directory");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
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
fn recording_context_native_writer_snapshot_and_command_round_trip() {
    use context_protocol::{
        CalibrationStatus, ContextQuantity, ContextUnit, ContextValue, LoadingMode,
        RecordingContext,
    };
    let scratch = ScratchDirectory::new();
    let path = scratch.path().join("context.mcap");
    let default_path = scratch.path().join("default.mcap");
    let expected = declared_recording_context();
    let default_recorder =
        NativeRecorder::start(&default_path, &device(), Some(&configuration())).unwrap();
    let default_bytes = default_recorder.stats().configuration_bytes;
    default_recorder.finish().unwrap();
    let mut configuration = configuration();
    configuration.set_recording_context(&expected).unwrap();
    let mut recorder = NativeRecorder::start(&path, &device(), Some(&configuration)).unwrap();
    let stats = recorder.stats();
    assert!(stats.configuration_bytes > default_bytes);
    assert!(stats.retained_bytes <= MAX_NATIVE_RECORDING_BYTES);
    configuration
        .set_recording_context(&context_protocol::RecordingContext::default())
        .unwrap();
    assert_ne!(configuration.recording_context().unwrap(), expected);
    recorder
        .submit(batch(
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
        ))
        .unwrap();
    recorder.finish().unwrap();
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
        parity_configuration.set_recording_context(context).unwrap();
        NativeRecorder::start(
            &scratch.path().join(format!("parity-{index}.mcap")),
            &device(),
            Some(&parity_configuration),
        )
        .unwrap()
        .finish()
        .unwrap();
    }
    let packet = context_protocol::encode_start_recording("/fixture.mcap", 50, &expected).unwrap();
    let envelope = wire::size_prefixed_root_as_envelope(&packet).unwrap();
    assert_eq!(
        context_protocol::command_context(envelope.payload_as_command().unwrap()).unwrap(),
        expected
    );
    println!(
        "context_snapshot=immutable context_fields=26 command_round_trip=verified native_variants=10"
    );
}

#[test]
fn recording_context_invalid_metadata_fails_before_file_creation() {
    let scratch = ScratchDirectory::new();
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
        configuration
            .set_recording_context(&declared_recording_context())
            .unwrap();
        let field = format!("recording_context.{key}");
        configuration
            .metadata
            .iter_mut()
            .find(|(name, _)| name == &field)
            .unwrap()
            .1 = value.into();
        assert!(NativeRecorder::start(&path, &device(), Some(&configuration)).is_err());
        assert!(!path.exists());
        assert!(!path.with_extension("mcap.incomplete").exists());
    }
    let path = scratch.path().join("partial.mcap");
    let mut configuration = configuration();
    configuration
        .metadata
        .push(("recording_context.intent".into(), "bench".into()));
    assert!(NativeRecorder::start(&path, &device(), Some(&configuration)).is_err());
    assert!(!path.exists());
}

#[test]
fn actual_native_mcap_round_trips_through_the_native_reader() {
    let scratch = ScratchDirectory::new();
    let path = match std::env::var_os("NATIVE_RECORDING_TEST_ARTIFACT_DIR") {
        Some(directory) => {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock after Unix epoch")
                .as_nanos();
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
    let mut recorder = NativeRecorder::start(&path, &device(), Some(&configuration()))
        .expect("start production native MCAP writer");
    assert!(path.with_extension("mcap.incomplete").is_file());
    recorder.submit(first).expect("admit first native batch");
    recorder.submit(second).expect("admit second native batch");
    let live = recorder.stats();
    assert_eq!(live.phase, NativeRecordingPhase::Recording);
    assert!(live.queue_bytes <= live.queue_capacity_bytes);
    assert!(live.retained_bytes <= live.retained_limit_bytes);
    assert_eq!(live.retained_limit_bytes, MAX_NATIVE_RECORDING_BYTES);
    let receipt = recorder.finish().expect("finalize and sync native MCAP");
    assert!(!path.with_extension("mcap.incomplete").exists());
    assert!(!path.with_extension("mcap.incomplete.recovery").exists());
    assert_eq!(receipt.events_written, 6);
    assert_eq!(receipt.triggers_written, 4);
    assert!(receipt.bytes_written > 0);
    assert_eq!(
        fs::metadata(&path).expect("read finalized file size").len(),
        receipt.bytes_written
    );
    println!(
        "rust_artifact={} events_written={} triggers_written={} bytes_written={}",
        path.display(),
        receipt.events_written,
        receipt.triggers_written,
        receipt.bytes_written
    );
    verify_native_readback(&path);
}

#[test]
fn byte_overflow_is_sticky_and_cannot_return_a_success_receipt() {
    let scratch = ScratchDirectory::new();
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
    let mut recorder = NativeRecorder::start(&path, &device(), Some(&configuration))
        .expect("start recorder with bounded attachment");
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
    let error = recorder
        .submit(oversized)
        .expect_err("oversized batch must be rejected without blocking");
    assert!(error.contains("overflow"));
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
    assert!(recorder.finish().is_err());
    assert!(path.with_extension("mcap.incomplete").is_file());
}

#[test]
fn existing_destinations_and_missing_output_directories_fail_without_overwrite() {
    let scratch = ScratchDirectory::new();
    let existing = scratch.path().join("existing.mcap");
    fs::write(&existing, b"preserve-existing-bytes").expect("create protected destination");
    let error = match NativeRecorder::start(&existing, &device(), None) {
        Ok(recorder) => {
            drop(recorder);
            panic!("existing destination must be rejected");
        }
        Err(error) => error,
    };
    assert!(error.contains("cannot create"));
    assert_eq!(
        fs::read(&existing).expect("read preserved destination"),
        b"preserve-existing-bytes".to_vec()
    );

    let missing_parent = scratch.path().join("missing").join("recording.mcap");
    let error = match NativeRecorder::start(&missing_parent, &device(), None) {
        Ok(recorder) => {
            drop(recorder);
            panic!("missing parent must be reported");
        }
        Err(error) => error,
    };
    assert!(error.contains("cannot create"));
    assert!(!missing_parent.exists());
}

fn verify_native_readback(path: &Path) {
    let bytes = fs::read(path).expect("read finalized native MCAP");
    let summary = mcap::Summary::read(&bytes)
        .expect("read native MCAP summary")
        .expect("native MCAP summary");
    assert!(summary.stats.is_some());
    assert!(!summary.chunk_indexes.is_empty());
    assert!(summary.chunk_indexes.iter().any(|chunk| {
        chunk.message_index_length > 0 && !chunk.message_index_offsets.is_empty()
    }));
    let device_index = summary
        .attachment_indexes
        .iter()
        .find(|index| index.name == "device.pcapmsg")
        .expect("native MCAP device attachment");
    let attachment =
        mcap::read::attachment(&bytes, device_index).expect("read native MCAP device attachment");
    let envelope = wire::size_prefixed_root_as_envelope(attachment.data.as_ref())
        .expect("decode native device attachment");
    let device = envelope
        .payload_as_session_ready()
        .expect("native device attachment payload")
        .device()
        .expect("native device attachment identity");
    assert_eq!(device.name(), Some("synthetic-labeled-fixture"));
    assert_eq!(device.serial(), Some("native-recording-test"));
    assert_eq!((device.width(), device.height()), (32, 24));
    let mut events = Vec::new();
    let mut triggers = Vec::new();
    for message in mcap::MessageStream::new(&bytes).expect("open native MCAP messages") {
        let message = message.expect("read native MCAP message");
        match message.channel.topic.as_str() {
            "/events" => {
                let data = message.data.as_ref();
                assert_eq!(&data[..4], b"EVB1");
                let count = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
                assert_eq!(data.len(), 16 + 10 * count);
                let base = u64::from_le_bytes(data[8..16].try_into().unwrap());
                for record in data[16..].as_chunks::<10>().0 {
                    assert_eq!(record[9], 0);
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
                assert_eq!(&data[..4], b"TRG1");
                let count = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
                assert_eq!(data.len(), 8 + 10 * count);
                for record in data[8..].as_chunks::<10>().0 {
                    triggers.push((
                        u64::from_le_bytes(record[..8].try_into().unwrap()),
                        record[8],
                        record[9] != 0,
                    ));
                }
            }
            "/dsp/rates" => {}
            topic => panic!("unexpected native MCAP topic {topic}"),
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
}
