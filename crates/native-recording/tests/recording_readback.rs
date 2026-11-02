use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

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

#[test]
fn actual_native_mcap_round_trips_through_the_existing_python_reader() {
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
    recorder.submit(first).expect("admit first native batch");
    recorder.submit(second).expect("admit second native batch");
    let live = recorder.stats();
    assert_eq!(live.phase, NativeRecordingPhase::Recording);
    assert!(live.queue_bytes <= live.queue_capacity_bytes);
    assert!(live.retained_bytes <= live.retained_limit_bytes);
    assert_eq!(live.retained_limit_bytes, MAX_NATIVE_RECORDING_BYTES);
    let receipt = recorder.finish().expect("finalize and sync native MCAP");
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
    verify_python_readback(&path);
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

fn verify_python_readback(path: &Path) {
    let project_root = std::env::current_dir()
        .expect("Cargo test package directory")
        .join("../..")
        .canonicalize()
        .expect("resolve candidate project root");
    let reader_python = std::env::var_os("PROPHESEE_READER_PYTHON")
        .map(PathBuf::from)
        .unwrap_or_else(|| project_root.join(".venv/bin/python"));
    let script = r#"
import pathlib
import sys
import threading

project_root = pathlib.Path(sys.argv[1])
recording_path = pathlib.Path(sys.argv[2])

sys.path.insert(0, str(project_root / "src"))
import capture_data
import capture_replay
from capture_replay import open_replay
from mcap.reader import make_reader

assert pathlib.Path(capture_data.__file__).resolve() == project_root / "src" / "capture_data.py"
assert pathlib.Path(capture_data.__file__).read_bytes() == (project_root / "src" / "capture_data.py").read_bytes()
assert pathlib.Path(capture_replay.__file__).resolve() == project_root / "src" / "capture_replay.py"
assert pathlib.Path(capture_replay.__file__).read_bytes() == (project_root / "src" / "capture_replay.py").read_bytes()

base = 2**32 + 102
far = base + 2**32
expected_events = [
    (100, 2, 3, True),
    (120, 5, 8, False),
    (130, 31, 23, True),
    (base, 9, 10, False),
    (base + 1, 11, 12, True),
    (far, 13, 14, False),
]
expected_triggers = [
    (110, 3, True),
    (129, 4, False),
    (base + 2, 7, True),
    (far + 1, 8, False),
]
raw_events = []
raw_triggers = []
with recording_path.open("rb") as stream:
    reader = make_reader(stream, validate_crcs=True)
    summary = reader.get_summary()
    assert summary is not None
    assert summary.statistics is not None
    assert summary.chunk_indexes, "native MCAP must publish bounded chunk indexes"
    assert any(
        chunk.message_index_length > 0 and chunk.message_index_offsets
        for chunk in summary.chunk_indexes
    ), "native MCAP must publish message indexes for indexed replay"
    for _schema, channel, message in reader.iter_messages(log_time_order=False):
        if channel.topic == "/events":
            times, xs, ys, polarities = capture_data.unpack_event_batch(message.data)
            raw_events.extend(
                (int(t), int(x), int(y), bool(on))
                for t, x, y, on in zip(times, xs, ys, polarities)
            )
        elif channel.topic == "/triggers":
            times, ids, rising = capture_data.unpack_trigger_batch(message.data)
            raw_triggers.extend(
                (int(t), int(identifier), bool(edge))
                for t, identifier, edge in zip(times, ids, rising)
            )
assert raw_events == expected_events, (raw_events, expected_events)
assert raw_triggers == expected_triggers, (raw_triggers, expected_triggers)
packets, device = open_replay(recording_path)
assert (device.name, device.serial, device.width, device.height) == (
    "synthetic-labeled-fixture", "native-recording-test", 32, 24
)
replay_events = []
replay_triggers = []
for event_batch, trigger_batch, _status in packets:
    replay_events.extend(
        (int(t), int(x), int(y), bool(on))
        for t, x, y, on in zip(
            event_batch.t, event_batch.x, event_batch.y, event_batch.on
        )
    )
    replay_triggers.extend(
        (int(t), int(identifier), bool(edge))
        for t, identifier, edge in zip(
            trigger_batch.t, trigger_batch.ids, trigger_batch.rising
        )
    )
assert replay_events == expected_events, (replay_events, expected_events)
assert replay_triggers == expected_triggers, (replay_triggers, expected_triggers)
from test_replay_analysis_runtime import verify_native_recorder_analysis
verify_native_recorder_analysis(
    recording_path,
    expected_events=len(expected_events),
    expected_triggers=len(expected_triggers),
    expected_start_us=100,
    expected_end_us=far + 1,
)
print(f"python_reader_events={len(raw_events)} triggers={len(raw_triggers)} replay_events={len(replay_events)} replay_triggers={len(replay_triggers)}")
"#;
    let output = Command::new(reader_python)
        .args(["-I", "-B", "-c", script])
        .arg(&project_root)
        .arg(path)
        .output()
        .expect("run the tested checkout's prepared Python MCAP reader");
    assert!(
        output.status.success(),
        "existing Python reader failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .contains("python_reader_events=6 triggers=4 replay_events=6 replay_triggers=4")
    );
    println!("{}", String::from_utf8_lossy(&output.stdout).trim());
}
