use std::{
    borrow::Cow,
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use mcap::{
    Attachment, WriteOptions, Writer as McapWriter,
    records::{MessageHeader, op},
};
use native_recording::{NativeRecorder, SOURCE_KIND_METADATA_KEY};
use native_stream_types::{NativeBatch, NativeDeviceInfo, NativeEvent, NativeTrigger};
use sha2::{Digest, Sha256};

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);
const EVENT_SCHEMA_NAME: &str = "speckle.events.v1";
const TRIGGER_SCHEMA_NAME: &str = "speckle.triggers.v1";
const EVENT_SCHEMA_DATA: &[u8] = b"EVB1:dt_us:u32,x:u16,y:u16,polarity:u8,pad:u8;t_start_us:u64";
const TRIGGER_SCHEMA_DATA: &[u8] = b"TRG1:t_us:u64,id:u8,rising:u8";

struct ScratchDirectory {
    path: PathBuf,
    retained: bool,
}

impl ScratchDirectory {
    fn new(label: &str) -> Self {
        let scratch = PathBuf::from(std::env::var_os("TMPDIR").expect("scratch TMPDIR"));
        let retained = std::env::var_os("PROPHESEE_EVENTS_TEST_ARTIFACT_ROOT").is_some();
        let root = std::env::var_os("PROPHESEE_EVENTS_TEST_ARTIFACT_ROOT")
            .map(PathBuf::from)
            .unwrap_or(scratch);
        fs::create_dir_all(&root).expect("create CLI test artifact root");
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock after Unix epoch")
            .as_nanos();
        let sequence = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let path = root.join(format!(
            "prophesee-events-{label}-{}-{unique}-{sequence}",
            std::process::id()
        ));
        fs::create_dir(&path).expect("create isolated CLI test directory");
        Self { path, retained }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchDirectory {
    fn drop(&mut self) {
        if !self.retained {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

fn project_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("resolve candidate project root")
}

fn reader_python() -> PathBuf {
    std::env::var_os("PROPHESEE_READER_PYTHON")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("PROPHESEE_PYTHON")
                .map(PathBuf::from)
                .filter(|python| python.is_file())
        })
        .unwrap_or_else(|| project_root().join(".venv/bin/python"))
}

fn cli() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_prophesee-events"))
}

fn device() -> NativeDeviceInfo {
    NativeDeviceInfo {
        name: "synthetic-labeled-fixture".into(),
        serial: "prophesee-events-cli-test".into(),
        width: u16::MAX.into(),
        height: u16::MAX.into(),
    }
}

fn native_configuration() -> native_stream_types::NativeRecordingConfiguration {
    native_stream_types::NativeRecordingConfiguration {
        attachments: Vec::new(),
        metadata: vec![(SOURCE_KIND_METADATA_KEY.into(), "synthetic".into())],
    }
}

fn snapshot_sha256(data: &[u8]) -> String {
    let digest: [u8; 32] = Sha256::digest(data).into();
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn python_recording_snapshot_packets(
    state_path: &Path,
    capabilities_path: &Path,
) -> (Vec<u8>, Vec<u8>) {
    let script = r#"
import pathlib
import sys
root = pathlib.Path(sys.argv[1])
sys.path.insert(0, str(root / "src"))
import configuration
import recording_configuration
from test_configuration import FIXTURE_STATE
assert pathlib.Path(recording_configuration.__file__).resolve() == root / "src" / "recording_configuration.py"
snapshot = recording_configuration.build_recording_configuration_snapshot(
    FIXTURE_STATE, configuration.evk4_device_capabilities("0.18.2")
)
attachments = {name: data for name, _media_type, data in snapshot.attachments}
pathlib.Path(sys.argv[2]).write_bytes(attachments[recording_configuration.CONFIGURATION_STATE_ATTACHMENT])
pathlib.Path(sys.argv[3]).write_bytes(attachments[recording_configuration.DEVICE_CAPABILITIES_ATTACHMENT])
"#;
    let output = Command::new(reader_python())
        .args(["-I", "-B", "-c", script])
        .arg(project_root())
        .arg(state_path)
        .arg(capabilities_path)
        .output()
        .expect("encode typed provenance with the prepared production Python modules");
    assert_success(&output, "typed configuration provenance fixture");
    (
        fs::read(state_path).expect("read encoded configuration state packet"),
        fs::read(capabilities_path).expect("read encoded device capabilities packet"),
    )
}

fn native_configuration_with_snapshots(
    state_packet: Option<Vec<u8>>,
    capabilities_packet: Option<Vec<u8>>,
) -> native_stream_types::NativeRecordingConfiguration {
    let state_status = if state_packet.is_some() {
        "available"
    } else {
        "unavailable"
    };
    let capabilities_status = if capabilities_packet.is_some() {
        "available"
    } else {
        "unavailable"
    };
    let metadata = vec![
        (SOURCE_KIND_METADATA_KEY.into(), "synthetic".into()),
        ("configuration_state_status".into(), state_status.into()),
        (
            "configuration_state_sha256".into(),
            state_packet
                .as_deref()
                .map(snapshot_sha256)
                .unwrap_or_else(|| "unavailable".into()),
        ),
        (
            "configuration_state_missing_reason".into(),
            if state_packet.is_some() {
                "not_applicable"
            } else {
                "not_available_at_recording_start"
            }
            .into(),
        ),
        (
            "configuration_acknowledged_application_status".into(),
            state_status.into(),
        ),
        (
            "device_capabilities_status".into(),
            capabilities_status.into(),
        ),
        (
            "device_capabilities_sha256".into(),
            capabilities_packet
                .as_deref()
                .map(snapshot_sha256)
                .unwrap_or_else(|| "unavailable".into()),
        ),
        (
            "device_capabilities_missing_reason".into(),
            if capabilities_packet.is_some() {
                "not_applicable"
            } else {
                "not_available_at_recording_start"
            }
            .into(),
        ),
    ];
    let mut attachments = Vec::new();
    if let Some(packet) = state_packet {
        attachments.push((
            "configuration-state.pcapmsg".into(),
            "application/x-flatbuffers".into(),
            packet,
        ));
    }
    if let Some(packet) = capabilities_packet {
        attachments.push((
            "device-capabilities.pcapmsg".into(),
            "application/x-flatbuffers".into(),
            packet,
        ));
    }
    native_stream_types::NativeRecordingConfiguration {
        attachments,
        metadata,
    }
}

fn native_configuration_with_legacy_snapshots(
    state_packet: Option<Vec<u8>>,
    capabilities_packet: Option<Vec<u8>>,
) -> native_stream_types::NativeRecordingConfiguration {
    let mut configuration = native_configuration_with_snapshots(state_packet, capabilities_packet);
    configuration.metadata.retain(|(key, _)| {
        key != "configuration_state_missing_reason" && key != "device_capabilities_missing_reason"
    });
    configuration.metadata.extend([
        (
            "configuration_acknowledged_application_sha256".into(),
            "unavailable".into(),
        ),
        (
            "configuration_acknowledged_application_request_id".into(),
            "unavailable".into(),
        ),
    ]);
    configuration
}

fn batch(events: Vec<NativeEvent>, triggers: Vec<NativeTrigger>) -> NativeBatch {
    let sensor_clock_us = events
        .last()
        .map(|event| event.t_us)
        .into_iter()
        .chain(triggers.last().map(|trigger| trigger.t_us))
        .max()
        .unwrap_or(0);
    NativeBatch {
        events,
        triggers,
        sensor_clock_us,
        received_at: std::time::Instant::now(),
        health: None,
    }
}

fn record_native(path: &Path, events: Vec<NativeEvent>, triggers: Vec<NativeTrigger>) {
    record_native_with_geometry(path, device(), events, triggers);
}

fn record_native_with_geometry(
    path: &Path,
    device_info: NativeDeviceInfo,
    events: Vec<NativeEvent>,
    triggers: Vec<NativeTrigger>,
) {
    record_native_with_configuration(path, device_info, events, triggers, &native_configuration());
}

fn record_native_with_configuration(
    path: &Path,
    device_info: NativeDeviceInfo,
    events: Vec<NativeEvent>,
    triggers: Vec<NativeTrigger>,
    configuration: &native_stream_types::NativeRecordingConfiguration,
) {
    let mut recorder = NativeRecorder::start(path, &device_info, Some(configuration))
        .expect("start actual native recording writer");
    if !events.is_empty() || !triggers.is_empty() {
        recorder
            .submit(std::sync::Arc::new(batch(events, triggers)))
            .expect("submit actual native recording payload");
    }
    let receipt = recorder.finish().expect("finalize actual native MCAP");
    assert!(receipt.bytes_written > 0);
    assert_eq!(
        fs::metadata(path).expect("stat native recording").len(),
        receipt.bytes_written
    );
    println!(
        "native_recording={} events={} triggers={} bytes={}",
        path.display(),
        receipt.events_written,
        receipt.triggers_written,
        receipt.bytes_written
    );
}

fn analysis_device(width: u32, height: u32) -> NativeDeviceInfo {
    NativeDeviceInfo {
        name: "synthetic-labeled-fixture".into(),
        serial: "prophesee-native-analysis-test".into(),
        width,
        height,
    }
}

fn analyze_cli(input: &Path, output: &Path, extra: &[&std::ffi::OsStr]) -> Output {
    let mut command = Command::new(cli());
    command
        .env("PROPHESEE_EVENTS_PROGRESS", "1")
        .arg("analyze")
        .arg(input)
        .arg("--output")
        .arg(output);
    command.args(extra);
    command.output().expect("run native event analysis CLI")
}

fn rerun_cli() -> PathBuf {
    std::env::var_os("PROPHESEE_RERUN_CLI")
        .map(PathBuf::from)
        .unwrap_or_else(|| reader_python().with_file_name("rerun"))
}

fn run_rrd(arguments: &[&std::ffi::OsStr]) -> Output {
    Command::new(rerun_cli())
        .args(arguments)
        .output()
        .expect("run the pinned Rerun CLI against native analysis output")
}

fn rerun_entity_text(output: &Path, entity: &str) -> String {
    let result = run_rrd(&[
        "rrd".as_ref(),
        "print".as_ref(),
        "-vvv".as_ref(),
        "--transposed".as_ref(),
        "true".as_ref(),
        "--entity".as_ref(),
        entity.as_ref(),
        output.as_os_str(),
    ]);
    assert_success(&result, "independent Rerun entity readback");
    String::from_utf8_lossy(&result.stdout).into_owned()
}

fn assert_rrd_provenance(output: &Path, expected_fields: &[(&str, &str)]) {
    let text = rerun_entity_text(output, "analysis/provenance");
    for (field, value) in expected_fields {
        let expected = format!("{field}={value}");
        assert!(
            text.contains(&expected),
            "missing persisted RRD provenance field {expected}: {text}"
        );
    }
}

fn run_cli(args: &[&std::ffi::OsStr]) -> Output {
    Command::new(cli())
        .env("PROPHESEE_EVENTS_PROGRESS", "1")
        .args(args)
        .output()
        .expect("run compiled prophesee-events CLI")
}

fn inspect(path: &Path) -> Output {
    run_cli(&["inspect".as_ref(), path.as_os_str()])
}

fn export(input: &Path, output: &Path) -> Output {
    run_cli(&[
        "export".as_ref(),
        input.as_os_str(),
        "--output".as_ref(),
        output.as_os_str(),
    ])
}

fn assert_progress_stages(output: &Output, expected_stages: &[&str]) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    for expected in expected_stages {
        assert!(
            stderr.lines().any(|line| {
                let mut fields = line.split('\t');
                fields.next() == Some("PCAP_EVENT_PROGRESS")
                    && fields.next() == Some(expected)
                    && fields
                        .next()
                        .is_some_and(|value| value.parse::<u64>().is_ok())
                    && fields
                        .next()
                        .is_some_and(|value| value.parse::<u64>().is_ok())
                    && fields.next().is_none()
            }),
            "missing structured {expected} progress in CLI stderr: {stderr}"
        );
    }
}

fn device_attachment_bytes(width: u32, height: u32) -> Vec<u8> {
    let mut builder = flatbuffers::FlatBufferBuilder::new();
    let name = builder.create_string("synthetic-labeled-fixture");
    let serial = builder.create_string("prophesee-events-cli-test");
    let device = prophesee_events::wire::Device::create(
        &mut builder,
        &prophesee_events::wire::DeviceArgs {
            name: Some(name),
            serial: Some(serial),
            width,
            height,
            error: None,
        },
    );
    let ready = prophesee_events::wire::SessionReady::create(
        &mut builder,
        &prophesee_events::wire::SessionReadyArgs {
            source: prophesee_events::wire::Source::Synthetic,
            device: Some(device),
            sensor_clock_us: 0,
        },
    );
    let envelope = prophesee_events::wire::Envelope::create(
        &mut builder,
        &prophesee_events::wire::EnvelopeArgs {
            version: 1,
            payload_type: prophesee_events::wire::Payload::SessionReady,
            payload: Some(ready.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    builder.finished_data().to_vec()
}

fn assert_success(output: &Output, context: &str) {
    assert!(
        output.status.success(),
        "{context} failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn assert_failure(output: &Output, context: &str) -> String {
    assert!(
        output.status.code().is_some_and(|code| code != 0),
        "{context} unexpectedly succeeded"
    );
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn source_sha256(path: &Path) -> String {
    let script = "import hashlib,sys\nh=hashlib.sha256()\nwith open(sys.argv[1],'rb') as f:\n while b:=f.read(1024*1024): h.update(b)\nprint(h.hexdigest())";
    let output = Command::new(reader_python())
        .args(["-I", "-B", "-c", script])
        .arg(path)
        .output()
        .expect("hash input with selected independent Python interpreter");
    assert_success(&output, "independent source SHA-256");
    String::from_utf8(output.stdout)
        .expect("SHA-256 output is UTF-8")
        .trim()
        .to_owned()
}

fn python_readback(
    input: &Path,
    output_dir: &Path,
    expected_events: &[NativeEvent],
    expected_triggers: &[NativeTrigger],
    expect_no_summary: bool,
) {
    let script = r#"
import json
import pathlib
import sys
import numpy as np
from mcap.reader import make_reader

source = pathlib.Path(sys.argv[1])
output_dir = pathlib.Path(sys.argv[2])
expected_events = json.loads(sys.argv[3])
expected_triggers = json.loads(sys.argv[4])
expect_no_summary = sys.argv[5] == "true"
project_root = pathlib.Path(sys.argv[6])
assert pathlib.Path(np.__file__).resolve().is_relative_to(pathlib.Path(sys.prefix).resolve()), np.__file__
event_dtype = np.dtype([("t", "<u8"), ("x", "<u2"), ("y", "<u2"), ("on", "|b1")])
trigger_dtype = np.dtype([("t", "<u8"), ("ids", "|u1"), ("rising", "|b1")])
events = np.load(output_dir / "events.npy", mmap_mode="r", allow_pickle=False)
triggers = np.load(output_dir / "triggers.npy", mmap_mode="r", allow_pickle=False)
assert events.dtype == event_dtype, events.dtype
assert triggers.dtype == trigger_dtype, triggers.dtype
assert events.dtype.names == ("t", "x", "y", "on")
assert triggers.dtype.names == ("t", "ids", "rising")
assert events.shape == (len(expected_events),), events.shape
assert triggers.shape == (len(expected_triggers),), triggers.shape
expected_event_array = np.array([tuple(item) for item in expected_events], dtype=event_dtype)
expected_trigger_array = np.array([tuple(item) for item in expected_triggers], dtype=trigger_dtype)
assert np.array_equal(events, expected_event_array), (events[:10], expected_event_array[:10])
assert np.array_equal(triggers, expected_trigger_array), (triggers[:10], expected_trigger_array[:10])
metadata = json.loads((output_dir / "metadata.json").read_text())
assert metadata["sensor_time_unit"] == "microseconds"
assert metadata["sensor_time_domain"] == "absolute sensor clock"
assert metadata["events"]["count"] == str(len(expected_events))
assert metadata["triggers"]["count"] == str(len(expected_triggers))
assert not (output_dir / "INCOMPLETE.txt").exists()
with source.open("rb") as stream:
    reader = make_reader(stream, validate_crcs=True)
    summary = reader.get_summary()
    assert (summary is None) == expect_no_summary, summary
    decoded_messages = sum(1 for _schema, _channel, _message in reader.iter_messages())
print(f"numpy_readback={output_dir} events={len(events)} triggers={len(triggers)} dtype={events.dtype} trigger_dtype={triggers.dtype} mcap_messages={decoded_messages} summary={'none' if summary is None else 'present'}")
"#;
    let output = Command::new(reader_python())
        .args(["-I", "-B", "-c", script])
        .arg(input)
        .arg(output_dir)
        .arg(expected_events_json(expected_events))
        .arg(expected_triggers_json(expected_triggers))
        .arg(if expect_no_summary { "true" } else { "false" })
        .arg(project_root())
        .output()
        .expect("independently read NPY with the prepared project interpreter");
    assert_success(&output, "independent NumPy and MCAP readback");
    println!("{}", String::from_utf8_lossy(&output.stdout).trim());
}

fn expected_events_json(events: &[NativeEvent]) -> String {
    let values = events
        .iter()
        .map(|event| format!("[{}, {}, {}, {}]", event.t_us, event.x, event.y, event.on))
        .collect::<Vec<_>>()
        .join(",");
    format!("[{values}]")
}

fn expected_triggers_json(triggers: &[NativeTrigger]) -> String {
    let values = triggers
        .iter()
        .map(|trigger| format!("[{}, {}, {}]", trigger.t_us, trigger.id, trigger.rising))
        .collect::<Vec<_>>()
        .join(",");
    format!("[{values}]")
}

fn python_export_clip(input: &Path, clip: &Path, start_us: u64, end_us: u64) {
    let script = r#"
import pathlib
import sys
root = pathlib.Path(sys.argv[1])
sys.path.insert(0, str(root / "src"))
import recording_clips
assert pathlib.Path(recording_clips.__file__).resolve() == root / "src" / "recording_clips.py"
result = recording_clips.export_mcap_clip(
    pathlib.Path(sys.argv[2]), int(sys.argv[4]), int(sys.argv[5]), pathlib.Path(sys.argv[3])
)
print(f"production_clip={result.output_path} events={result.events_written} triggers={result.triggers_written} start_us={result.start_sensor_time_us} end_us={result.end_sensor_time_us_exclusive}")
"#;
    let output = Command::new(reader_python())
        .args(["-I", "-B", "-c", script])
        .arg(project_root())
        .arg(input)
        .arg(clip)
        .arg(start_us.to_string())
        .arg(end_us.to_string())
        .output()
        .expect("run actual production clip exporter");
    assert_success(&output, "production MCAP clip exporter");
    println!("{}", String::from_utf8_lossy(&output.stdout).trim());
}

fn python_clip_provenance_readback(
    source: &Path,
    clip: &Path,
    expected_events: &[NativeEvent],
    expected_triggers: &[NativeTrigger],
) {
    let script = r#"
import hashlib
import json
import pathlib
import sys
from mcap.reader import make_reader
root = pathlib.Path(sys.argv[1])
sys.path.insert(0, str(root / "src"))
import capture_replay
import recording_clips
assert pathlib.Path(capture_replay.__file__).resolve() == root / "src" / "capture_replay.py"
assert pathlib.Path(recording_clips.__file__).resolve() == root / "src" / "recording_clips.py"
source = pathlib.Path(sys.argv[2]).resolve()
clip = pathlib.Path(sys.argv[3])
expected_events = [tuple(item) for item in json.loads(sys.argv[4])]
expected_triggers = [tuple(item) for item in json.loads(sys.argv[5])]
def read_records(path):
    with path.open("rb") as stream:
        reader = make_reader(stream, validate_crcs=True)
        metadata = {item.name: dict(item.metadata) for item in reader.iter_metadata()}
        attachments = {item.name: item for item in reader.iter_attachments()}
    return metadata, attachments
source_metadata, source_attachments = read_records(source)
clip_metadata, clip_attachments = read_records(clip)
configuration = source_metadata["recording_configuration"]
assert clip_metadata["recording_configuration"] == configuration
for name, digest_key in (
    ("configuration-state.pcapmsg", "configuration_state_sha256"),
    ("device-capabilities.pcapmsg", "device_capabilities_sha256"),
):
    source_attachment = source_attachments[name]
    clip_attachment = clip_attachments[name]
    assert source_attachment.media_type == clip_attachment.media_type == "application/x-flatbuffers"
    assert source_attachment.data == clip_attachment.data
    assert hashlib.sha256(clip_attachment.data).hexdigest() == configuration[digest_key]
source_stat = source.stat()
bench = source_metadata["bench"]
clip_provenance = next(values for name, values in clip_metadata.items() if name.startswith("clip_provenance"))
assert clip_provenance["input_path"] == str(source)
assert clip_provenance["input_device"] == str(source_stat.st_dev)
assert clip_provenance["input_inode"] == str(source_stat.st_ino)
assert clip_provenance["input_size_bytes"] == str(source_stat.st_size)
assert clip_provenance["input_mtime_ns"] == str(source_stat.st_mtime_ns)
assert clip_provenance["source_capture_id"] == bench["capture_id"]
source_hash = hashlib.sha256(source.read_bytes()).hexdigest()
packets, _device = capture_replay.open_replay(clip)
assert packets.provenance.configuration_state.sha256 == configuration["configuration_state_sha256"]
assert packets.provenance.device_capabilities.sha256 == configuration["device_capabilities_sha256"]
observed_events = []
observed_triggers = []
for events, triggers, _status in packets:
    observed_events.extend((int(t), int(x), int(y), bool(on)) for t, x, y, on in zip(events.t, events.x, events.y, events.on, strict=True))
    observed_triggers.extend((int(t), int(identifier), bool(rising)) for t, identifier, rising in zip(triggers.t, triggers.ids, triggers.rising, strict=True))
assert observed_events == expected_events, (observed_events, expected_events)
assert observed_triggers == expected_triggers, (observed_triggers, expected_triggers)
assert hashlib.sha256(source.read_bytes()).hexdigest() == source_hash
print(f"clip_readback={clip} provenance=verified events={len(observed_events)} triggers={len(observed_triggers)} source_identity=verified")
"#;
    let output = Command::new(reader_python())
        .args(["-I", "-B", "-c", script])
        .arg(project_root())
        .arg(source)
        .arg(clip)
        .arg(expected_events_json(expected_events))
        .arg(expected_triggers_json(expected_triggers))
        .output()
        .expect("read back exported clip provenance and ordered sensor records");
    assert_success(&output, "production clip provenance readback");
    println!("{}", String::from_utf8_lossy(&output.stdout).trim());
}

fn python_replay_provenance_readback(
    source: &Path,
    expected_events: &[NativeEvent],
    expected_triggers: &[NativeTrigger],
    declaration: &str,
    configuration_status: &str,
    missing_reason: &str,
) {
    let script = r#"
import json
import pathlib
import sys
root = pathlib.Path(sys.argv[1])
sys.path.insert(0, str(root / "src"))
import capture_replay
assert pathlib.Path(capture_replay.__file__).resolve() == root / "src" / "capture_replay.py"
source = pathlib.Path(sys.argv[2])
expected_events = [tuple(item) for item in json.loads(sys.argv[3])]
expected_triggers = [tuple(item) for item in json.loads(sys.argv[4])]
declaration = sys.argv[5]
configuration_status = sys.argv[6]
missing_reason = sys.argv[7]
packets, _device = capture_replay.open_replay(source)
provenance = packets.provenance
assert provenance.declaration == declaration, provenance.declaration
assert provenance.configuration_state.status == configuration_status, provenance.configuration_state.status
assert provenance.configuration_state.missing_reason == missing_reason, provenance.configuration_state.missing_reason
observed_events = []
observed_triggers = []
for events, triggers, _status in packets:
    observed_events.extend((int(t), int(x), int(y), bool(on)) for t, x, y, on in zip(events.t, events.x, events.y, events.on, strict=True))
    observed_triggers.extend((int(t), int(identifier), bool(rising)) for t, identifier, rising in zip(triggers.t, triggers.ids, triggers.rising, strict=True))
assert observed_events == expected_events, (observed_events, expected_events)
assert observed_triggers == expected_triggers, (observed_triggers, expected_triggers)
print(f"replay_readback={source} declaration={declaration} configuration_status={configuration_status} missing_reason={missing_reason} events={len(observed_events)} triggers={len(observed_triggers)}")
"#;
    let output = Command::new(reader_python())
        .args(["-I", "-B", "-c", script])
        .arg(project_root())
        .arg(source)
        .arg(expected_events_json(expected_events))
        .arg(expected_triggers_json(expected_triggers))
        .arg(declaration)
        .arg(configuration_status)
        .arg(missing_reason)
        .output()
        .expect("read back replay provenance and ordered sensor records");
    assert_success(&output, "production replay provenance readback");
    println!("{}", String::from_utf8_lossy(&output.stdout).trim());
}

fn write_unindexed_mcap(path: &Path, events: &[NativeEvent], triggers: &[NativeTrigger]) {
    write_fixture_mcap(path, events, triggers, false, "unindexed_mcap");
}

fn write_uncompressed_chunked_mcap(
    path: &Path,
    events: &[NativeEvent],
    triggers: &[NativeTrigger],
) {
    write_fixture_mcap(path, events, triggers, true, "uncompressed_chunked_mcap");
}

fn write_fixture_mcap(
    path: &Path,
    events: &[NativeEvent],
    triggers: &[NativeTrigger],
    use_chunks: bool,
    label: &str,
) {
    let file = File::create(path).expect("create unindexed MCAP fixture");
    let mut writer = McapWriter::with_options(
        file,
        WriteOptions::new()
            .compression(None)
            .use_chunks(use_chunks)
            .emit_summary_records(false)
            .emit_summary_offsets(false),
    )
    .expect("create unindexed MCAP writer");
    let event_schema = writer
        .add_schema(EVENT_SCHEMA_NAME, "speckle-bin-v1", EVENT_SCHEMA_DATA)
        .expect("register event schema");
    let trigger_schema = writer
        .add_schema(TRIGGER_SCHEMA_NAME, "speckle-bin-v1", TRIGGER_SCHEMA_DATA)
        .expect("register trigger schema");
    let event_channel = writer
        .add_channel(event_schema, "/events", "speckle-bin-v1", &BTreeMap::new())
        .expect("register event channel");
    let trigger_channel = writer
        .add_channel(
            trigger_schema,
            "/triggers",
            "speckle-bin-v1",
            &BTreeMap::new(),
        )
        .expect("register trigger channel");
    writer
        .attach(&Attachment {
            log_time: 1,
            create_time: 1,
            name: "device.pcapmsg".into(),
            media_type: "application/x-flatbuffers".into(),
            data: Cow::Owned(device_attachment_bytes(u16::MAX.into(), u16::MAX.into())),
        })
        .expect("write device geometry attachment");
    if !events.is_empty() {
        writer
            .write_to_known_channel(
                &MessageHeader {
                    channel_id: event_channel,
                    sequence: 0,
                    log_time: 1,
                    publish_time: 1,
                },
                &encode_event_batch(events),
            )
            .expect("write event message to unindexed MCAP");
    }
    if !triggers.is_empty() {
        writer
            .write_to_known_channel(
                &MessageHeader {
                    channel_id: trigger_channel,
                    sequence: 1,
                    log_time: 2,
                    publish_time: 2,
                },
                &encode_trigger_batch(triggers),
            )
            .expect("write trigger message to unindexed MCAP");
    }
    writer.finish().expect("finalize unindexed MCAP");
    println!("{label}={}", path.display());
}

fn write_unindexed_event_messages(path: &Path, schema_data: &[u8], messages: &[Vec<u8>]) {
    write_unindexed_event_messages_with_geometry(
        path,
        schema_data,
        messages,
        u16::MAX.into(),
        u16::MAX.into(),
    );
}

fn write_unindexed_event_messages_with_geometry(
    path: &Path,
    schema_data: &[u8],
    messages: &[Vec<u8>],
    width: u32,
    height: u32,
) {
    let file = File::create(path).expect("create unindexed event-message fixture");
    let mut writer = McapWriter::with_options(
        file,
        WriteOptions::new()
            .compression(None)
            .use_chunks(false)
            .emit_summary_records(false)
            .emit_summary_offsets(false),
    )
    .expect("create unindexed event-message writer");
    let event_schema = writer
        .add_schema(EVENT_SCHEMA_NAME, "speckle-bin-v1", schema_data)
        .expect("register event schema");
    let event_channel = writer
        .add_channel(event_schema, "/events", "speckle-bin-v1", &BTreeMap::new())
        .expect("register event channel");
    writer
        .attach(&Attachment {
            log_time: 1,
            create_time: 1,
            name: "device.pcapmsg".into(),
            media_type: "application/x-flatbuffers".into(),
            data: Cow::Owned(device_attachment_bytes(width, height)),
        })
        .expect("write device geometry attachment");
    for (sequence, payload) in messages.iter().enumerate() {
        let log_time = sequence as u64 + 1;
        writer
            .write_to_known_channel(
                &MessageHeader {
                    channel_id: event_channel,
                    sequence: sequence as u32,
                    log_time,
                    publish_time: log_time,
                },
                payload,
            )
            .expect("write event message");
    }
    writer
        .finish()
        .expect("finalize unindexed event-message fixture");
}

fn encode_event_batch(events: &[NativeEvent]) -> Vec<u8> {
    let base_us = events.first().map_or(0, |event| event.t_us);
    let mut payload = Vec::with_capacity(16 + events.len() * 10);
    payload.extend_from_slice(b"EVB1");
    payload.extend_from_slice(&(events.len() as u32).to_le_bytes());
    payload.extend_from_slice(&base_us.to_le_bytes());
    for event in events {
        let delta_us = u32::try_from(event.t_us - base_us).expect("event delta fits EVB1");
        payload.extend_from_slice(&delta_us.to_le_bytes());
        payload.extend_from_slice(&event.x.to_le_bytes());
        payload.extend_from_slice(&event.y.to_le_bytes());
        payload.push(u8::from(event.on));
        payload.push(0);
    }
    payload
}

fn encode_empty_event_batch(base_us: u64) -> Vec<u8> {
    let mut payload = Vec::with_capacity(16);
    payload.extend_from_slice(b"EVB1");
    payload.extend_from_slice(&0_u32.to_le_bytes());
    payload.extend_from_slice(&base_us.to_le_bytes());
    payload
}

fn encode_trigger_batch(triggers: &[NativeTrigger]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(8 + triggers.len() * 10);
    payload.extend_from_slice(b"TRG1");
    payload.extend_from_slice(&(triggers.len() as u32).to_le_bytes());
    for trigger in triggers {
        payload.extend_from_slice(&trigger.t_us.to_le_bytes());
        payload.push(trigger.id);
        payload.push(u8::from(trigger.rising));
    }
    payload
}

fn production_records(base_us: u64) -> (Vec<NativeEvent>, Vec<NativeTrigger>) {
    let events = vec![
        NativeEvent {
            t_us: base_us + 100,
            x: 1,
            y: 2,
            on: true,
        },
        NativeEvent {
            t_us: base_us + 200,
            x: 65_534,
            y: 65_533,
            on: false,
        },
        NativeEvent {
            t_us: base_us + 300,
            x: 7,
            y: 9,
            on: true,
        },
        NativeEvent {
            t_us: base_us + 400,
            x: 13,
            y: 17,
            on: false,
        },
        NativeEvent {
            t_us: base_us + 500,
            x: 31,
            y: 23,
            on: true,
        },
        NativeEvent {
            t_us: base_us + 600,
            x: 255,
            y: 257,
            on: false,
        },
    ];
    let triggers = vec![
        NativeTrigger {
            t_us: base_us + 150,
            id: 3,
            rising: true,
        },
        NativeTrigger {
            t_us: base_us + 250,
            id: 4,
            rising: false,
        },
        NativeTrigger {
            t_us: base_us + 350,
            id: 7,
            rising: true,
        },
        NativeTrigger {
            t_us: base_us + 450,
            id: 19,
            rising: false,
        },
        NativeTrigger {
            t_us: base_us + 550,
            id: 255,
            rising: true,
        },
    ];
    (events, triggers)
}

fn corrupt_first_chunk_crc(source: &Path, destination: &Path) {
    let mut bytes = fs::read(source).expect("read source for controlled CRC damage");
    let mut offset = 8usize;
    let found_chunk = loop {
        let opcode = *bytes.get(offset).expect("find data-end record");
        let length_bytes: [u8; 8] = bytes[offset + 1..offset + 9]
            .try_into()
            .expect("MCAP record length field");
        let length =
            usize::try_from(u64::from_le_bytes(length_bytes)).expect("record length fits usize");
        if opcode == 0x06 {
            bytes[offset + 9 + 24] ^= 1;
            break true;
        }
        if opcode == 0x0f {
            break false;
        }
        offset = offset
            .checked_add(9 + length)
            .expect("MCAP record offset does not overflow");
    };
    assert!(
        found_chunk,
        "production source contains a compressed data chunk"
    );
    fs::write(destination, bytes).expect("write CRC-corrupt MCAP fixture");
}

fn top_level_record_offset(bytes: &[u8], opcode: u8) -> Option<(usize, usize)> {
    let mut offset = 8usize;
    while offset.checked_add(9)? <= bytes.len() {
        let record_opcode = *bytes.get(offset)?;
        let length_bytes: [u8; 8] = bytes.get(offset + 1..offset + 9)?.try_into().ok()?;
        let length = usize::try_from(u64::from_le_bytes(length_bytes)).ok()?;
        let end = offset.checked_add(9)?.checked_add(length)?;
        if end > bytes.len() {
            return None;
        }
        if record_opcode == opcode {
            return Some((offset, length));
        }
        offset = end;
    }
    None
}

fn corrupt_record_checksum(source: &Path, destination: &Path, opcode: u8) {
    let mut bytes = fs::read(source).expect("read source for controlled checksum damage");
    let (record_offset, body_length) =
        top_level_record_offset(&bytes, opcode).expect("find checksummed MCAP record");
    let checksum_offset = match opcode {
        op::ATTACHMENT => body_length
            .checked_sub(4)
            .expect("attachment checksum field"),
        op::DATA_END => 0,
        op::FOOTER => 16,
        _ => panic!("unsupported checksum record opcode {opcode:#04x}"),
    };
    let start = record_offset + 9 + checksum_offset;
    let end = start + 4;
    assert!(end <= record_offset + 9 + body_length);
    let previous = u32::from_le_bytes(bytes[start..end].try_into().expect("four-byte checksum"));
    bytes[start..end].copy_from_slice(&(previous ^ 1).to_le_bytes());
    fs::write(destination, bytes).expect("write checksum-corrupt MCAP fixture");
}

fn truncate_file(source: &Path, destination: &Path) {
    let mut bytes = fs::read(source).expect("read MCAP source for truncation");
    assert!(bytes.len() > 32);
    bytes.truncate(bytes.len() - 12);
    fs::write(destination, bytes).expect("write truncated MCAP fixture");
}

#[test]
fn help_native_recording_cli_and_production_clip_are_lossless() {
    let scratch = ScratchDirectory::new("production");
    let help = Command::new(cli())
        .arg("--help")
        .output()
        .expect("run CLI help");
    assert_success(&help, "CLI help");
    assert!(
        String::from_utf8_lossy(&help.stdout).contains("export INPUT.mcap --output NEW_DIRECTORY")
    );

    let base_us = (1u64 << 63) + 123_456_789;
    let (events, triggers) = production_records(base_us);
    let input = scratch.path().join("native-recorder.mcap");
    record_native(&input, events.clone(), triggers.clone());
    let before = source_sha256(&input);
    let inspected = inspect(&input);
    assert_success(&inspected, "native MCAP inspect");
    let inspect_json = String::from_utf8_lossy(&inspected.stdout);
    assert!(inspect_json.contains("\"count\": \"6\""));
    assert!(inspect_json.contains("\"count\": \"5\""));
    let exported = scratch.path().join("native-recorder-export");
    let result = export(&input, &exported);
    assert_success(&result, "native MCAP export");
    assert_progress_stages(&result, &["validate", "export", "finalize"]);
    assert!(String::from_utf8_lossy(&result.stdout).contains("6 events, 5 triggers"));
    python_readback(&input, &exported, &events, &triggers, false);
    assert_eq!(
        source_sha256(&input),
        before,
        "CLI changed native source digest"
    );
    println!("cli_export={} source_sha256={before}", exported.display());

    let clip = scratch.path().join("production-clip.mcap");
    let clip_start = base_us + 150;
    let clip_end = base_us + 551;
    let clip_before = source_sha256(&input);
    python_export_clip(&input, &clip, clip_start, clip_end);
    let clip_events = events
        .iter()
        .copied()
        .filter(|event| event.t_us >= clip_start && event.t_us < clip_end)
        .collect::<Vec<_>>();
    let clip_triggers = triggers
        .iter()
        .copied()
        .filter(|trigger| trigger.t_us >= clip_start && trigger.t_us < clip_end)
        .collect::<Vec<_>>();
    let clip_digest = source_sha256(&clip);
    let clip_output = scratch.path().join("production-clip-export");
    let clip_result = export(&clip, &clip_output);
    assert_success(&clip_result, "production clip MCAP export");
    python_readback(&clip, &clip_output, &clip_events, &clip_triggers, false);
    assert_eq!(
        source_sha256(&input),
        clip_before,
        "clip exporter changed native source"
    );
    assert_eq!(
        source_sha256(&clip),
        clip_digest,
        "CLI changed production clip source"
    );
    println!(
        "cli_clip_export={} clip_source_sha256={clip_digest}",
        clip_output.display()
    );
}

#[test]
fn unindexed_native_mcap_without_summary_exports_all_records() {
    let scratch = ScratchDirectory::new("unindexed");
    let base_us = (1u64 << 63) + 987_654_321;
    let events = vec![
        NativeEvent {
            t_us: base_us,
            x: 0,
            y: 65_534,
            on: false,
        },
        NativeEvent {
            t_us: base_us + 42,
            x: 65_534,
            y: 0,
            on: true,
        },
    ];
    let triggers = vec![
        NativeTrigger {
            t_us: base_us + 7,
            id: 0,
            rising: false,
        },
        NativeTrigger {
            t_us: base_us + 43,
            id: 255,
            rising: true,
        },
    ];
    let input = scratch.path().join("unindexed.mcap");
    write_unindexed_mcap(&input, &events, &triggers);
    let before = source_sha256(&input);
    assert_success(&inspect(&input), "unindexed MCAP inspect");
    let output = scratch.path().join("unindexed-export");
    assert_success(&export(&input, &output), "unindexed MCAP export");
    python_readback(&input, &output, &events, &triggers, true);
    assert_eq!(
        source_sha256(&input),
        before,
        "CLI changed unindexed source digest"
    );
    println!(
        "cli_unindexed_export={} source_sha256={before}",
        output.display()
    );
}

#[test]
fn uncompressed_chunked_mcap_exports_all_records() {
    let scratch = ScratchDirectory::new("uncompressed-chunked");
    let base_us = (1_u64 << 63) + 321;
    let events = vec![
        NativeEvent {
            t_us: base_us,
            x: 1,
            y: 2,
            on: true,
        },
        NativeEvent {
            t_us: base_us + 1,
            x: 3,
            y: 4,
            on: false,
        },
    ];
    let triggers = vec![NativeTrigger {
        t_us: base_us + 2,
        id: 11,
        rising: true,
    }];
    let input = scratch.path().join("uncompressed-chunked.mcap");
    write_uncompressed_chunked_mcap(&input, &events, &triggers);
    let bytes = fs::read(&input).expect("read uncompressed chunk fixture");
    assert!(
        top_level_record_offset(&bytes, op::CHUNK).is_some(),
        "fixture must contain a top-level uncompressed CHUNK"
    );
    assert_success(&inspect(&input), "uncompressed chunked MCAP inspect");
    let output = scratch.path().join("uncompressed-chunked-export");
    assert_success(&export(&input, &output), "uncompressed chunked MCAP export");
    python_readback(&input, &output, &events, &triggers, true);
}

#[test]
fn invalid_schema_and_regressing_sensor_time_fail_without_partial_exports() {
    let scratch = ScratchDirectory::new("schema-time");
    let base_us = 1u64 << 63;
    let event = NativeEvent {
        t_us: base_us + 1,
        x: 1,
        y: 2,
        on: true,
    };
    let payload = encode_event_batch(&[event]);
    let schema_input = scratch.path().join("wrong-schema.mcap");
    write_unindexed_event_messages(
        &schema_input,
        b"EVB1:dt_us:u32,x:u16,y:u16,polarity:u8,pad:u8;t_start_us:u64 ",
        std::slice::from_ref(&payload),
    );
    let schema_error = assert_failure(&inspect(&schema_input), "schema mismatch inspect");
    assert!(
        schema_error.contains("schema does not match"),
        "unexpected schema error: {schema_error}"
    );
    let schema_output = scratch.path().join("wrong-schema-export");
    let schema_error = assert_failure(
        &export(&schema_input, &schema_output),
        "schema mismatch export",
    );
    assert!(schema_error.contains("schema does not match"));
    assert!(
        !schema_output.exists(),
        "schema failure left a partial destination"
    );

    let time_input = scratch.path().join("regressing-time.mcap");
    let messages = vec![
        encode_event_batch(&[NativeEvent {
            t_us: base_us + 2,
            x: 2,
            y: 3,
            on: false,
        }]),
        encode_event_batch(&[NativeEvent {
            t_us: base_us + 1,
            x: 3,
            y: 4,
            on: true,
        }]),
    ];
    write_unindexed_event_messages(&time_input, EVENT_SCHEMA_DATA, &messages);
    let time_error = assert_failure(&inspect(&time_input), "timestamp regression inspect");
    assert!(
        time_error.contains("sensor timestamps regress"),
        "unexpected time error: {time_error}"
    );
    let time_output = scratch.path().join("regressing-time-export");
    let time_error = assert_failure(
        &export(&time_input, &time_output),
        "timestamp regression export",
    );
    assert!(time_error.contains("sensor timestamps regress"));
    assert!(
        !time_output.exists(),
        "time validation failure left a partial destination"
    );
    println!("invalid_schemas=1 regressing_time_recordings=1 partial_exports=0");
}

#[test]
fn empty_and_sparse_channels_export_valid_zero_length_arrays() {
    let scratch = ScratchDirectory::new("sparse");
    let empty_input = scratch.path().join("empty.mcap");
    record_native(&empty_input, Vec::new(), Vec::new());
    let empty_before = source_sha256(&empty_input);
    let empty_output = scratch.path().join("empty-export");
    assert_success(&export(&empty_input, &empty_output), "empty MCAP export");
    python_readback(&empty_input, &empty_output, &[], &[], false);
    assert_eq!(source_sha256(&empty_input), empty_before);

    let base_us = (1u64 << 63) + 555;
    let sparse_triggers = vec![
        NativeTrigger {
            t_us: base_us + 1,
            id: 8,
            rising: true,
        },
        NativeTrigger {
            t_us: base_us + 9,
            id: 200,
            rising: false,
        },
    ];
    let sparse_input = scratch.path().join("trigger-only.mcap");
    record_native(&sparse_input, Vec::new(), sparse_triggers.clone());
    let sparse_before = source_sha256(&sparse_input);
    let sparse_output = scratch.path().join("trigger-only-export");
    assert_success(
        &export(&sparse_input, &sparse_output),
        "trigger-only MCAP export",
    );
    python_readback(&sparse_input, &sparse_output, &[], &sparse_triggers, false);
    assert_eq!(source_sha256(&sparse_input), sparse_before);
    println!(
        "cli_empty_export={} cli_trigger_only_export={}",
        empty_output.display(),
        sparse_output.display()
    );
}

#[test]
fn event_bounds_use_attached_geometry_and_empty_evb1_base_must_be_zero() {
    let scratch = ScratchDirectory::new("geometry-empty-base");
    let out_of_bounds = scratch.path().join("out-of-bounds.mcap");
    let out_of_bounds_message = encode_event_batch(&[NativeEvent {
        t_us: 10,
        x: 2,
        y: 0,
        on: true,
    }]);
    write_unindexed_event_messages_with_geometry(
        &out_of_bounds,
        EVENT_SCHEMA_DATA,
        &[out_of_bounds_message],
        2,
        1,
    );
    let geometry_error = assert_failure(
        &inspect(&out_of_bounds),
        "event outside attached device geometry",
    );
    assert!(
        geometry_error.contains("coordinate (2, 0) exceeds device geometry 2×1"),
        "unexpected attached-geometry error: {geometry_error}"
    );
    let rejected_export = scratch.path().join("out-of-bounds-export");
    assert_failure(
        &export(&out_of_bounds, &rejected_export),
        "out-of-bounds event export",
    );
    assert!(!rejected_export.exists());

    let empty_input = scratch.path().join("empty-zero-base.mcap");
    write_unindexed_event_messages(
        &empty_input,
        EVENT_SCHEMA_DATA,
        &[encode_empty_event_batch(0)],
    );
    assert_success(
        &inspect(&empty_input),
        "canonical empty EVB1 batch with zero base timestamp",
    );
    let empty_output = scratch.path().join("empty-zero-base-export");
    assert_success(
        &export(&empty_input, &empty_output),
        "canonical empty EVB1 batch export",
    );
    python_readback(&empty_input, &empty_output, &[], &[], true);

    let nonzero_base = scratch.path().join("empty-nonzero-base.mcap");
    write_unindexed_event_messages(
        &nonzero_base,
        EVENT_SCHEMA_DATA,
        &[encode_empty_event_batch(u64::MAX)],
    );
    let base_error = assert_failure(
        &inspect(&nonzero_base),
        "empty EVB1 batch with a nonzero timestamp base",
    );
    assert!(
        base_error.contains("nonzero timestamp base"),
        "{base_error}"
    );
    let rejected_base_export = scratch.path().join("empty-nonzero-base-export");
    assert_failure(
        &export(&nonzero_base, &rejected_base_export),
        "empty EVB1 batch with a nonzero base export",
    );
    assert!(!rejected_base_export.exists());

    let empty_invalid_geometry = scratch.path().join("empty-invalid-geometry.mcap");
    write_unindexed_event_messages_with_geometry(
        &empty_invalid_geometry,
        EVENT_SCHEMA_DATA,
        &[encode_empty_event_batch(0)],
        0,
        1,
    );
    let geometry_error = assert_failure(
        &inspect(&empty_invalid_geometry),
        "empty EVB1 batch with invalid attached sensor geometry",
    );
    assert!(geometry_error.contains("geometry"), "{geometry_error}");
}

#[test]
fn native_writer_provenance_flows_through_sequential_analysis_and_clip_readback() {
    let scratch = ScratchDirectory::new("provenance-chain");
    let state_path = scratch.path().join("configuration-state.bin");
    let capabilities_path = scratch.path().join("device-capabilities.bin");
    let (state_packet, capabilities_packet) =
        python_recording_snapshot_packets(&state_path, &capabilities_path);
    let configuration = native_configuration_with_snapshots(
        Some(state_packet.clone()),
        Some(capabilities_packet.clone()),
    );
    let base_us = (1_u64 << 63) + 123_456_789;
    let events = vec![
        NativeEvent {
            t_us: base_us + 100,
            x: 0,
            y: 0,
            on: true,
        },
        NativeEvent {
            t_us: base_us + 200,
            x: 1,
            y: 0,
            on: false,
        },
        NativeEvent {
            t_us: base_us + 300,
            x: 2,
            y: 1,
            on: true,
        },
        NativeEvent {
            t_us: base_us + 500,
            x: 3,
            y: 1,
            on: false,
        },
    ];
    let triggers = vec![
        NativeTrigger {
            t_us: base_us + 150,
            id: 3,
            rising: true,
        },
        NativeTrigger {
            t_us: base_us + 250,
            id: 4,
            rising: false,
        },
        NativeTrigger {
            t_us: base_us + 350,
            id: 7,
            rising: true,
        },
        NativeTrigger {
            t_us: base_us + 550,
            id: 9,
            rising: false,
        },
    ];
    let source = scratch.path().join("native-provenance.mcap");
    record_native_with_configuration(
        &source,
        analysis_device(4, 2),
        events.clone(),
        triggers.clone(),
        &configuration,
    );
    let state_hash = snapshot_sha256(&state_packet);
    let capabilities_hash = snapshot_sha256(&capabilities_packet);
    let source_hash = source_sha256(&source);
    let inspected = inspect(&source);
    assert_success(&inspected, "inspect native recording with provenance");
    let inspect_json = String::from_utf8_lossy(&inspected.stdout);
    assert!(inspect_json.contains("\"configuration_state\":{\"status\":\"available\""));
    assert!(inspect_json.contains(&state_hash));
    assert!(inspect_json.contains("\"device_capabilities\":{\"status\":\"available\""));
    assert!(inspect_json.contains(&capabilities_hash));

    let exported = scratch.path().join("native-provenance-export");
    let export_result = export(&source, &exported);
    assert_success(&export_result, "export native recording with provenance");
    let export_metadata = fs::read_to_string(exported.join("metadata.json"))
        .expect("read native export provenance metadata");
    assert!(export_metadata.contains(&state_hash));
    assert!(export_metadata.contains(&capabilities_hash));
    python_readback(&source, &exported, &events, &triggers, false);

    let analysis = scratch.path().join("native-provenance.rrd");
    let analysis_result = analyze_cli(&source, &analysis, &[]);
    assert_success(&analysis_result, "analyze native recording with provenance");
    assert_rrd_provenance(
        &analysis,
        &[
            ("recording_provenance.declaration", "complete"),
            ("configuration_state.status", "available"),
            ("configuration_state.sha256", state_hash.as_str()),
            ("configuration_state.missing_reason", "not_applicable"),
            (
                "configuration_state.attachment",
                "verified media_type=application/x-flatbuffers",
            ),
            ("configuration_acknowledged_application_status", "available"),
            ("device_capabilities.status", "available"),
            ("device_capabilities.sha256", capabilities_hash.as_str()),
            ("device_capabilities.missing_reason", "not_applicable"),
            (
                "device_capabilities.attachment",
                "verified media_type=application/x-flatbuffers",
            ),
        ],
    );

    let clip_start = base_us + 150;
    let clip_end = base_us + 501;
    let clip = scratch.path().join("native-provenance-clip.mcap");
    python_export_clip(&source, &clip, clip_start, clip_end);
    let clip_events = events
        .iter()
        .filter(|event| event.t_us >= clip_start && event.t_us < clip_end)
        .copied()
        .collect::<Vec<_>>();
    let clip_triggers = triggers
        .iter()
        .filter(|trigger| trigger.t_us >= clip_start && trigger.t_us < clip_end)
        .copied()
        .collect::<Vec<_>>();
    python_clip_provenance_readback(&source, &clip, &clip_events, &clip_triggers);
    assert_eq!(source_sha256(&source), source_hash);
    let clip_inspect = inspect(&clip);
    assert_success(
        &clip_inspect,
        "native sequential read of exported provenance clip",
    );
    let clip_analysis = scratch.path().join("native-provenance-clip.rrd");
    let clip_analysis_result = analyze_cli(&clip, &clip_analysis, &[]);
    assert_success(&clip_analysis_result, "analyze exported provenance clip");
    assert_rrd_provenance(
        &clip_analysis,
        &[
            ("recording_provenance.declaration", "complete"),
            ("configuration_state.status", "available"),
            ("configuration_state.sha256", state_hash.as_str()),
            ("configuration_state.missing_reason", "not_applicable"),
            (
                "configuration_state.attachment",
                "verified media_type=application/x-flatbuffers",
            ),
            ("configuration_acknowledged_application_status", "available"),
            ("device_capabilities.status", "available"),
            ("device_capabilities.sha256", capabilities_hash.as_str()),
            ("device_capabilities.missing_reason", "not_applicable"),
            (
                "device_capabilities.attachment",
                "verified media_type=application/x-flatbuffers",
            ),
        ],
    );
}

#[test]
fn native_analysis_exposes_unavailable_and_legacy_unknown_provenance() {
    let scratch = ScratchDirectory::new("provenance-availability");
    let base_us = (1u64 << 63) + 77;
    let events = vec![
        NativeEvent {
            t_us: base_us + 100,
            x: 0,
            y: 0,
            on: true,
        },
        NativeEvent {
            t_us: base_us + 200,
            x: 1,
            y: 0,
            on: false,
        },
        NativeEvent {
            t_us: base_us + 300,
            x: 2,
            y: 1,
            on: true,
        },
        NativeEvent {
            t_us: base_us + 500,
            x: 3,
            y: 1,
            on: false,
        },
    ];
    let triggers = vec![
        NativeTrigger {
            t_us: base_us + 150,
            id: 3,
            rising: true,
        },
        NativeTrigger {
            t_us: base_us + 250,
            id: 4,
            rising: false,
        },
        NativeTrigger {
            t_us: base_us + 350,
            id: 7,
            rising: true,
        },
        NativeTrigger {
            t_us: base_us + 550,
            id: 9,
            rising: false,
        },
    ];

    let unavailable_configuration = native_configuration_with_snapshots(None, None);
    let unavailable_source = scratch.path().join("unavailable.mcap");
    record_native_with_configuration(
        &unavailable_source,
        analysis_device(4, 2),
        events.clone(),
        triggers.clone(),
        &unavailable_configuration,
    );
    let unavailable_inspect = inspect(&unavailable_source);
    assert_success(
        &unavailable_inspect,
        "inspect explicit unavailable provenance",
    );
    let unavailable_json = String::from_utf8_lossy(&unavailable_inspect.stdout);
    assert!(unavailable_json.contains("\"status\":\"unavailable\""));
    assert!(unavailable_json.contains("not_available_at_recording_start"));
    let unavailable_analysis = scratch.path().join("unavailable.rrd");
    let unavailable_result = analyze_cli(&unavailable_source, &unavailable_analysis, &[]);
    assert_success(
        &unavailable_result,
        "analyze explicit unavailable provenance",
    );
    assert_rrd_provenance(
        &unavailable_analysis,
        &[
            ("recording_provenance.declaration", "complete"),
            ("configuration_state.status", "unavailable"),
            ("configuration_state.sha256", "unavailable"),
            (
                "configuration_state.missing_reason",
                "not_available_at_recording_start",
            ),
            ("configuration_state.attachment", "absent"),
            (
                "configuration_acknowledged_application_status",
                "unavailable",
            ),
            ("device_capabilities.status", "unavailable"),
            ("device_capabilities.sha256", "unavailable"),
            (
                "device_capabilities.missing_reason",
                "not_available_at_recording_start",
            ),
            ("device_capabilities.attachment", "absent"),
        ],
    );

    let legacy_source = scratch.path().join("legacy-no-provenance.mcap");
    write_unindexed_event_messages_with_geometry(
        &legacy_source,
        EVENT_SCHEMA_DATA,
        &[encode_event_batch(&events)],
        4,
        2,
    );
    let legacy_inspect = inspect(&legacy_source);
    assert_success(
        &legacy_inspect,
        "inspect legacy MCAP without provenance declaration",
    );
    let legacy_json = String::from_utf8_lossy(&legacy_inspect.stdout);
    assert!(legacy_json.contains("legacy_unknown"));
    assert!(!legacy_json.contains("\"status\":\"available\""));
    let legacy_analysis = scratch.path().join("legacy-no-provenance.rrd");
    let legacy_result = analyze_cli(&legacy_source, &legacy_analysis, &[]);
    assert_success(
        &legacy_result,
        "analyze legacy MCAP without provenance declaration",
    );
    assert_rrd_provenance(
        &legacy_analysis,
        &[
            ("recording_provenance.declaration", "legacy_unknown"),
            ("configuration_state.status", "legacy_unknown"),
            ("configuration_state.sha256", "not_declared"),
            ("configuration_state.missing_reason", "not_declared"),
            (
                "configuration_state.attachment",
                "not_declared_legacy_unknown",
            ),
            (
                "configuration_acknowledged_application_status",
                "legacy_unknown",
            ),
            ("device_capabilities.status", "legacy_unknown"),
            ("device_capabilities.sha256", "not_declared"),
            ("device_capabilities.missing_reason", "not_declared"),
            (
                "device_capabilities.attachment",
                "not_declared_legacy_unknown",
            ),
        ],
    );
}

#[test]
fn native_analysis_accepts_legacy_recording_configuration_metadata_shape() {
    let scratch = ScratchDirectory::new("provenance-legacy-shape");
    let state_path = scratch.path().join("legacy-configuration-state.bin");
    let capabilities_path = scratch.path().join("legacy-device-capabilities.bin");
    let (state_packet, capabilities_packet) =
        python_recording_snapshot_packets(&state_path, &capabilities_path);
    let configuration =
        native_configuration_with_legacy_snapshots(Some(state_packet), Some(capabilities_packet));
    let state_hash = snapshot_sha256(
        configuration
            .attachments
            .iter()
            .find(|(name, _, _)| name == "configuration-state.pcapmsg")
            .map(|(_, _, data)| data)
            .expect("legacy configuration attachment"),
    );
    let capabilities_hash = snapshot_sha256(
        configuration
            .attachments
            .iter()
            .find(|(name, _, _)| name == "device-capabilities.pcapmsg")
            .map(|(_, _, data)| data)
            .expect("legacy capabilities attachment"),
    );
    let base_us = (1_u64 << 63) + 900;
    let events = vec![
        NativeEvent {
            t_us: base_us + 10,
            x: 0,
            y: 0,
            on: true,
        },
        NativeEvent {
            t_us: base_us + 20,
            x: 3,
            y: 1,
            on: false,
        },
        NativeEvent {
            t_us: base_us + 30,
            x: 2,
            y: 0,
            on: true,
        },
    ];
    let triggers = vec![
        NativeTrigger {
            t_us: base_us + 15,
            id: 2,
            rising: true,
        },
        NativeTrigger {
            t_us: base_us + 25,
            id: 5,
            rising: false,
        },
    ];
    let source = scratch.path().join("legacy-metadata-shape.mcap");
    record_native_with_configuration(
        &source,
        analysis_device(4, 2),
        events.clone(),
        triggers.clone(),
        &configuration,
    );

    let inspected = inspect(&source);
    assert_success(&inspected, "inspect legacy metadata shape");
    let inspect_json = String::from_utf8_lossy(&inspected.stdout);
    assert!(inspect_json.contains("\"declaration\":\"legacy_partial\""));
    assert!(inspect_json.contains("\"status\":\"available\""));
    assert!(inspect_json.contains("\"missing_reason\":\"not_declared\""));
    assert!(inspect_json.contains(&state_hash));
    assert!(inspect_json.contains(&capabilities_hash));

    let analysis = scratch.path().join("legacy-metadata-shape.rrd");
    let analysis_result = analyze_cli(&source, &analysis, &[]);
    assert_success(&analysis_result, "analyze legacy metadata shape");
    assert_rrd_provenance(
        &analysis,
        &[
            ("recording_provenance.declaration", "legacy_partial"),
            ("configuration_state.status", "available"),
            ("configuration_state.sha256", state_hash.as_str()),
            ("configuration_state.missing_reason", "not_declared"),
            (
                "configuration_state.attachment",
                "verified media_type=application/x-flatbuffers",
            ),
            ("configuration_acknowledged_application_status", "available"),
            ("device_capabilities.status", "available"),
            ("device_capabilities.sha256", capabilities_hash.as_str()),
            ("device_capabilities.missing_reason", "not_declared"),
            (
                "device_capabilities.attachment",
                "verified media_type=application/x-flatbuffers",
            ),
        ],
    );
    python_replay_provenance_readback(
        &source,
        &events,
        &triggers,
        "legacy_partial",
        "available",
        "not_declared",
    );
}

#[test]
fn live_analysis_rejects_an_rrd_output_argument() {
    let scratch = ScratchDirectory::new("live-output-contract");
    let output = scratch.path().join("not-created.rrd");
    let viewer = scratch.path().join("Packaged Rerun.app");
    let result = run_cli(&[
        "analyze".as_ref(),
        scratch.path().join("unused.mcap").as_os_str(),
        "--viewer-app".as_ref(),
        viewer.as_os_str(),
        "--output".as_ref(),
        output.as_os_str(),
    ]);
    let error = assert_failure(&result, "live Rerun analysis output contract");
    assert!(
        error.contains("live analysis streams to the Rerun viewer and does not accept --output"),
        "{error}"
    );
    assert!(!output.exists());
}

#[test]
fn native_analysis_handles_trigger_only_input_with_registered_empty_event_channel() {
    let scratch = ScratchDirectory::new("trigger-only-analysis");
    let source = scratch.path().join("trigger-only.mcap");
    let output = scratch.path().join("trigger-only.rrd");
    let base_us = (1_u64 << 63) + 321;
    let triggers = vec![
        NativeTrigger {
            t_us: base_us,
            id: 3,
            rising: false,
        },
        NativeTrigger {
            t_us: base_us + 20_000,
            id: 7,
            rising: true,
        },
    ];
    record_native_with_geometry(&source, analysis_device(4, 2), Vec::new(), triggers);
    let source_before = source_sha256(&source);
    let result = analyze_cli(&source, &output, &[]);
    assert_success(&result, "trigger-only native MCAP analysis");
    assert!(
        String::from_utf8_lossy(&result.stdout).contains("0 events, 2 triggers"),
        "{}",
        String::from_utf8_lossy(&result.stdout)
    );
    assert_success(
        &run_rrd(&["rrd".as_ref(), "verify".as_ref(), output.as_os_str()]),
        "trigger-only native analysis RRD verification",
    );
    assert_eq!(source_sha256(&source), source_before);
}

#[test]
fn native_analysis_handles_dense_events_before_a_sparse_trigger() {
    let scratch = ScratchDirectory::new("sparse-trigger-analysis");
    let source = scratch.path().join("sparse-trigger.mcap");
    let output = scratch.path().join("sparse-trigger.rrd");
    let base_us = (1_u64 << 63) + 321;
    let event_count = 400_001_usize;
    let mut recorder = NativeRecorder::start(
        &source,
        &analysis_device(4, 2),
        Some(&native_configuration()),
    )
    .expect("start sparse-trigger native recording");
    for start in (0..event_count).step_by(native_stream_types::MAX_NATIVE_BATCH_EVENTS) {
        let end = start
            .saturating_add(native_stream_types::MAX_NATIVE_BATCH_EVENTS)
            .min(event_count);
        let events = (start..end)
            .map(|index| NativeEvent {
                t_us: base_us + index as u64 * 10,
                x: (index % 4) as u16,
                y: ((index / 4) % 2) as u16,
                on: index % 2 == 0,
            })
            .collect();
        recorder
            .submit(std::sync::Arc::new(batch(events, Vec::new())))
            .expect("submit dense events before any trigger");
    }
    recorder
        .submit(std::sync::Arc::new(batch(
            Vec::new(),
            vec![NativeTrigger {
                t_us: base_us + event_count as u64 * 10,
                id: 7,
                rising: true,
            }],
        )))
        .expect("submit actual sparse trigger after dense events");
    let receipt = recorder.finish().expect("finalize sparse-trigger MCAP");
    assert_eq!(receipt.events_written, event_count as u64);
    assert_eq!(receipt.triggers_written, 1);
    let source_before = source_sha256(&source);
    let result = analyze_cli(&source, &output, &[]);
    assert_success(&result, "native dense-event sparse-trigger analysis");
    assert!(
        String::from_utf8_lossy(&result.stdout).contains("400001 events, 1 triggers"),
        "{}",
        String::from_utf8_lossy(&result.stdout)
    );
    assert_success(
        &run_rrd(&["rrd".as_ref(), "verify".as_ref(), output.as_os_str()]),
        "sparse-trigger native analysis RRD verification",
    );
    assert_eq!(source_sha256(&source), source_before);
}

#[test]
fn native_analysis_writes_verified_rerun_with_coverage_counts_ages_and_trigger_anchors() {
    let scratch = ScratchDirectory::new("native-analysis");
    let source = scratch.path().join("analysis-fixture.mcap");
    let output = scratch.path().join("analysis.rrd");
    let events = vec![
        NativeEvent {
            t_us: 1_000,
            x: 0,
            y: 0,
            on: true,
        },
        NativeEvent {
            t_us: 20_000,
            x: 0,
            y: 0,
            on: false,
        },
        NativeEvent {
            t_us: 40_000,
            x: 1,
            y: 0,
            on: false,
        },
        NativeEvent {
            t_us: 42_000,
            x: 1,
            y: 0,
            on: true,
        },
        NativeEvent {
            t_us: 47_000,
            x: 1,
            y: 0,
            on: false,
        },
        NativeEvent {
            t_us: 49_000,
            x: 2,
            y: 1,
            on: true,
        },
        NativeEvent {
            t_us: 91_000,
            x: 3,
            y: 1,
            on: true,
        },
        NativeEvent {
            t_us: 100_000,
            x: 3,
            y: 0,
            on: false,
        },
    ];
    let triggers = vec![
        NativeTrigger {
            t_us: 45_000,
            id: 7,
            rising: true,
        },
        NativeTrigger {
            t_us: 95_000,
            id: 7,
            rising: true,
        },
    ];
    record_native_with_geometry(&source, analysis_device(4, 2), events, triggers);
    let source_before = source_sha256(&source);
    let window = "10000";
    let result = analyze_cli(&source, &output, &["--window-us".as_ref(), window.as_ref()]);
    assert_success(&result, "native MCAP analysis to Rerun");
    assert_progress_stages(&result, &["validate", "analyze", "finalize"]);
    assert!(output.is_file(), "analysis did not create an RRD file");
    assert!(output.metadata().expect("stat RRD output").len() > 0);
    assert!(
        !PathBuf::from(format!("{}.INCOMPLETE.txt", output.display())).exists(),
        "finalized RRD retained its incomplete marker"
    );
    assert_eq!(
        source_sha256(&source),
        source_before,
        "analysis changed its MCAP source"
    );

    let verified = run_rrd(&["rrd".as_ref(), "verify".as_ref(), output.as_os_str()]);
    assert_success(
        &verified,
        "Rerun CLI verification of native analysis output",
    );
    let finalized_rrd = fs::read(&output).expect("read completed RRD before collision probe");
    let collision = analyze_cli(&source, &output, &["--window-us".as_ref(), window.as_ref()]);
    let collision_error = assert_failure(&collision, "existing RRD output rejection");
    assert!(collision_error.contains("refusing to overwrite"));
    assert_eq!(
        fs::read(&output).expect("read RRD after rejected collision"),
        finalized_rrd
    );
    assert!(
        !PathBuf::from(format!("{}.INCOMPLETE.txt", output.display())).exists(),
        "rejected RRD collision left an incomplete marker"
    );

    let windows_text = rerun_entity_text(&output, "events/window/status");
    for expected in ["partial sensor-time window", "complete sensor-time window"] {
        assert!(
            windows_text.contains(expected),
            "missing {expected:?}: {windows_text}"
        );
    }
    let on_counts = rerun_entity_text(&output, "events/window/on_events");
    let off_counts = rerun_entity_text(&output, "events/window/off_events");
    let total_rates = rerun_entity_text(&output, "events/temporal/rates/total_hz");
    let on_rates = rerun_entity_text(&output, "events/temporal/rates/on_hz");
    let off_rates = rerun_entity_text(&output, "events/temporal/rates/off_hz");
    let balance = rerun_entity_text(&output, "events/temporal/polarity_balance");
    for (name, values, expected) in [
        ("ON window counts", on_counts.as_str(), "2.0"),
        ("OFF window counts", off_counts.as_str(), "1.0"),
        ("total event rates", total_rates.as_str(), "300.0"),
        ("ON event rates", on_rates.as_str(), "200.0"),
        ("OFF event rates", off_rates.as_str(), "100.0"),
        ("polarity balance", balance.as_str(), "0.333"),
    ] {
        assert!(
            values.contains(expected),
            "missing {name}={expected}: {values}"
        );
    }
    let on_ages = rerun_entity_text(&output, "events/age_on_ms");
    let off_ages = rerun_entity_text(&output, "events/age_off_ms");
    for (polarity, points) in [("ON", &on_ages), ("OFF", &off_ages)] {
        assert!(
            points.contains("Points2D:positions"),
            "{polarity} age view has no spatial positions: {points}"
        );
        assert!(
            points.contains(&format!("{polarity} age ")),
            "{polarity} age view has no nonempty point-age labels: {points}"
        );
    }
    let on_ages = rerun_entity_text(&output, "events/age_on_ms/status");
    let off_ages = rerun_entity_text(&output, "events/age_off_ms/status");
    for expected in ["fresh=", "stale=", "unseen="] {
        assert!(
            on_ages.contains(expected),
            "ON age state {expected:?} missing: {on_ages}"
        );
        assert!(
            off_ages.contains(expected),
            "OFF age state {expected:?} missing: {off_ages}"
        );
    }
    let xyt_text = rerun_entity_text(&output, "events/xy_time/status");
    assert!(xyt_text.contains("complete"), "{xyt_text}");
    assert!(
        xyt_text.contains("anchor_sensor_time_us=95000"),
        "{xyt_text}"
    );
    let xy_anchor_text = rerun_entity_text(&output, "events/xy_time/anchor_sensor_time_us");
    assert!(
        xy_anchor_text.contains("anchor_sensor_time_us=95000"),
        "{xy_anchor_text}"
    );
    let xy_raw = rerun_entity_text(&output, "events/xy_time/raw_events");
    let xy_sampled = rerun_entity_text(&output, "events/xy_time/sampled_events");
    assert!(xy_raw.contains("8.0"), "raw XY event count: {xy_raw}");
    assert!(
        xy_sampled.contains("8.0"),
        "sampled XY event count: {xy_sampled}"
    );
    println!(
        "native_analysis_rrd={} bytes={} source_sha256={} window_status_readback=verified xyt_status_readback=verified",
        output.display(),
        output.metadata().expect("stat finalized RRD").len(),
        source_before
    );
}

#[test]
fn native_analysis_distinguishes_disabled_empty_and_clipped_xy_time() {
    let scratch = ScratchDirectory::new("xy-time-states");

    let empty_source = scratch.path().join("empty-analysis.mcap");
    let empty_output = scratch.path().join("empty-analysis.rrd");
    record_native_with_geometry(&empty_source, analysis_device(4, 2), Vec::new(), Vec::new());
    let empty_result = analyze_cli(&empty_source, &empty_output, &[]);
    assert_success(&empty_result, "empty source native analysis");
    assert!(String::from_utf8_lossy(&empty_result.stdout).contains("XY-time=empty"));
    assert_success(
        &run_rrd(&["rrd".as_ref(), "verify".as_ref(), empty_output.as_os_str()]),
        "empty analysis RRD verification",
    );
    let empty_status = rerun_entity_text(&empty_output, "events/xy_time/status");
    assert!(
        empty_status.contains("empty: no sensor timestamps"),
        "{empty_status}"
    );

    let disabled_source = scratch.path().join("disabled-analysis.mcap");
    let disabled_output = scratch.path().join("disabled-analysis.rrd");
    record_native_with_geometry(
        &disabled_source,
        analysis_device(4, 2),
        vec![NativeEvent {
            t_us: 1_000,
            x: 0,
            y: 0,
            on: true,
        }],
        Vec::new(),
    );
    let disabled_result = analyze_cli(
        &disabled_source,
        &disabled_output,
        &["--no-xy-time".as_ref()],
    );
    assert_success(&disabled_result, "disabled XY-time native analysis");
    assert!(String::from_utf8_lossy(&disabled_result.stdout).contains("XY-time=disabled"));
    assert_success(
        &run_rrd(&[
            "rrd".as_ref(),
            "verify".as_ref(),
            disabled_output.as_os_str(),
        ]),
        "disabled XY-time RRD verification",
    );
    let disabled_status = rerun_entity_text(&disabled_output, "events/xy_time/status");
    assert!(
        disabled_status.contains("disabled / omitted by request"),
        "{disabled_status}"
    );

    let clipped_source = scratch.path().join("clipped-analysis.mcap");
    let clipped_output = scratch.path().join("clipped-analysis.rrd");
    let base_us = 1_000_u64;
    let events = (0..5_000_u64)
        .map(|index| NativeEvent {
            t_us: base_us + index,
            x: (index % 4) as u16,
            y: (index % 2) as u16,
            on: index % 2 == 0,
        })
        .collect();
    let triggers = vec![NativeTrigger {
        t_us: base_us + 2_500,
        id: 1,
        rising: true,
    }];
    record_native_with_geometry(&clipped_source, analysis_device(4, 2), events, triggers);
    let clipped_result = analyze_cli(&clipped_source, &clipped_output, &[]);
    assert_success(&clipped_result, "clipped XY-time native analysis");
    let clipped_summary = String::from_utf8_lossy(&clipped_result.stdout);
    assert!(
        clipped_summary.contains("XY-time=clipped raw=5000 sampled=4096"),
        "{clipped_summary}"
    );
    assert_success(
        &run_rrd(&[
            "rrd".as_ref(),
            "verify".as_ref(),
            clipped_output.as_os_str(),
        ]),
        "clipped XY-time RRD verification",
    );
    let clipped_status = rerun_entity_text(&clipped_output, "events/xy_time/status");
    assert!(clipped_status.contains("clipped"), "{clipped_status}");
    let raw_count = rerun_entity_text(&clipped_output, "events/xy_time/raw_events");
    let sampled_count = rerun_entity_text(&clipped_output, "events/xy_time/sampled_events");
    assert!(raw_count.contains("5000.0"), "raw XY count: {raw_count}");
    assert!(
        sampled_count.contains("4096.0"),
        "sampled XY count: {sampled_count}"
    );
}

#[test]
fn export_rejects_source_mutation_between_validation_and_write_passes() {
    let scratch = ScratchDirectory::new("source-mutation");
    let source = scratch.path().join("mutable-source.mcap");
    let output = scratch.path().join("mutable-export");
    let event_count = 200_000usize;
    let base_us = (1_u64 << 63) + 7_000_000;
    let events = (0..event_count)
        .map(|index| NativeEvent {
            t_us: base_us + index as u64,
            x: (index % 100) as u16,
            y: ((index * 7) % 100) as u16,
            on: index % 2 == 0,
        })
        .collect();
    record_native(&source, events, Vec::new());
    let original_length = fs::metadata(&source)
        .expect("inspect immutable source before export")
        .len();
    let mut child = Command::new(cli())
        .arg("export")
        .arg(&source)
        .arg("--output")
        .arg(&output)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn actual export CLI for mutation regression");
    let stderr = child.stderr.take().expect("capture export progress");
    let mut stderr_reader = BufReader::new(stderr);
    let mut progress = String::new();
    stderr_reader
        .read_line(&mut progress)
        .expect("wait for first-pass completion progress");
    assert!(
        progress.contains("writing bounded NPY arrays"),
        "export did not reach the second-pass boundary: {progress}"
    );
    OpenOptions::new()
        .append(true)
        .open(&source)
        .and_then(|mut file| file.write_all(&[0xA5]).and_then(|()| file.sync_all()))
        .expect("mutate source after validation pass and before second-pass completion");
    let mut remaining_stderr = String::new();
    stderr_reader
        .read_to_string(&mut remaining_stderr)
        .expect("read export validation failure");
    let status = child.wait().expect("wait for export CLI");
    let error = format!("{progress}{remaining_stderr}");
    assert!(
        !status.success(),
        "changed MCAP unexpectedly exported: {error}"
    );
    assert_eq!(
        fs::metadata(&source)
            .expect("inspect deliberately mutated source")
            .len(),
        original_length + 1
    );
    assert!(
        !output.exists(),
        "failed export left a partial output directory"
    );
    assert!(
        !PathBuf::from(format!("{}.INCOMPLETE.txt", output.display())).exists(),
        "failed export left its incomplete marker"
    );
    println!("export_source_mutation_rejected=true output_cleanup=true");
}

#[test]
fn corrupt_truncated_and_existing_outputs_fail_without_partial_publication() {
    let scratch = ScratchDirectory::new("invalid");
    let (events, triggers) = production_records((1u64 << 63) + 9_000);
    let source = scratch.path().join("valid.mcap");
    record_native(&source, events, triggers);
    let source_before = source_sha256(&source);

    let corrupt = scratch.path().join("corrupt-crc.mcap");
    corrupt_first_chunk_crc(&source, &corrupt);
    let crc_error = assert_failure(&inspect(&corrupt), "corrupt MCAP inspect");
    assert!(
        crc_error.contains("CRC"),
        "unexpected CRC error: {crc_error}"
    );
    let corrupt_output = scratch.path().join("corrupt-export");
    let crc_error = assert_failure(&export(&corrupt, &corrupt_output), "corrupt MCAP export");
    assert!(
        crc_error.contains("CRC"),
        "unexpected CRC export error: {crc_error}"
    );
    assert!(
        !corrupt_output.exists(),
        "corrupt export left a partial destination"
    );

    for (label, opcode) in [
        ("attachment", op::ATTACHMENT),
        ("data-section", op::DATA_END),
        ("summary-section", op::FOOTER),
    ] {
        let damaged = scratch.path().join(format!("corrupt-{label}-crc.mcap"));
        corrupt_record_checksum(&source, &damaged, opcode);
        let inspection_error = assert_failure(&inspect(&damaged), "independent MCAP CRC inspect");
        assert!(
            inspection_error.contains("CRC"),
            "{label} CRC corruption was not rejected: {inspection_error}"
        );
        let damaged_output = scratch.path().join(format!("corrupt-{label}-export"));
        let export_error = assert_failure(
            &export(&damaged, &damaged_output),
            "independent MCAP CRC export",
        );
        assert!(
            export_error.contains("CRC"),
            "{label} CRC export was not rejected: {export_error}"
        );
        assert!(!damaged_output.exists());
    }

    let truncated = scratch.path().join("truncated.mcap");
    truncate_file(&source, &truncated);
    let truncated_error = assert_failure(&inspect(&truncated), "truncated MCAP inspect");
    assert!(
        truncated_error.contains("truncated") || truncated_error.contains("EOF"),
        "unexpected truncation error: {truncated_error}"
    );
    let truncated_output = scratch.path().join("truncated-export");
    assert_failure(
        &export(&truncated, &truncated_output),
        "truncated MCAP export",
    );
    assert!(
        !truncated_output.exists(),
        "truncated export left a partial destination"
    );

    let existing = scratch.path().join("existing-output");
    fs::create_dir(&existing).expect("create protected output directory");
    fs::write(existing.join("sentinel"), b"keep these bytes").expect("write protected sentinel");
    let existing_error = assert_failure(&export(&source, &existing), "existing output rejection");
    assert!(existing_error.contains("exclusively create"));
    assert_eq!(
        fs::read(existing.join("sentinel")).expect("read protected sentinel"),
        b"keep these bytes"
    );
    assert_eq!(
        source_sha256(&source),
        source_before,
        "validation failures changed good input"
    );
    println!(
        "invalid_inputs=corrupt_crc,truncated existing_output_preserved={}",
        existing.display()
    );
}

#[test]
fn larger_native_recording_is_exported_and_compared_in_full_with_mmap() {
    let scratch = ScratchDirectory::new("large");
    let input = scratch.path().join("million-events.mcap");
    let event_count = 1_000_000usize;
    let trigger_count = 1_000usize;
    let base_us = (1u64 << 63) + 4_000_000;
    let mut recorder = NativeRecorder::start(&input, &device(), Some(&native_configuration()))
        .expect("start bounded large native recorder");
    for batch_index in 0..5usize {
        let first = batch_index * 200_000;
        let last = first + 200_000;
        let events = (first..last)
            .map(|index| NativeEvent {
                t_us: base_us + index as u64,
                x: (index % u16::MAX as usize) as u16,
                y: ((index * 7) % u16::MAX as usize) as u16,
                on: index % 2 == 0,
            })
            .collect::<Vec<_>>();
        let triggers = (first / 1_000..last / 1_000)
            .map(|index| NativeTrigger {
                t_us: base_us + (index * 1_000 + 500) as u64,
                id: (index % 256) as u8,
                rising: index % 2 == 0,
            })
            .collect::<Vec<_>>();
        recorder
            .submit(std::sync::Arc::new(batch(events, triggers)))
            .expect("submit within native recorder byte budget");
    }
    let receipt = recorder.finish().expect("finalize large native recording");
    assert_eq!(receipt.events_written, event_count as u64);
    assert_eq!(receipt.triggers_written, trigger_count as u64);
    let before = source_sha256(&input);
    assert_success(&inspect(&input), "large MCAP inspect");
    let output = scratch.path().join("million-events-export");
    assert_success(&export(&input, &output), "large MCAP export");
    let script = r#"
import json
import pathlib
import sys
import numpy as np
from mcap.reader import make_reader
source = pathlib.Path(sys.argv[1])
output_dir = pathlib.Path(sys.argv[2])
event_count = int(sys.argv[3])
trigger_count = int(sys.argv[4])
base = int(sys.argv[5])
project_root = pathlib.Path(sys.argv[6])
assert pathlib.Path(np.__file__).resolve().is_relative_to(pathlib.Path(sys.prefix).resolve()), np.__file__
event_dtype = np.dtype([("t", "<u8"), ("x", "<u2"), ("y", "<u2"), ("on", "|b1")])
trigger_dtype = np.dtype([("t", "<u8"), ("ids", "|u1"), ("rising", "|b1")])
events = np.load(output_dir / "events.npy", mmap_mode="r", allow_pickle=False)
triggers = np.load(output_dir / "triggers.npy", mmap_mode="r", allow_pickle=False)
assert events.dtype == event_dtype and events.shape == (event_count,), (events.dtype, events.shape)
assert triggers.dtype == trigger_dtype and triggers.shape == (trigger_count,), (triggers.dtype, triggers.shape)
indices = np.arange(event_count, dtype=np.uint64)
assert np.array_equal(events["t"], np.uint64(base) + indices)
assert np.array_equal(events["x"], (indices % np.uint64(65535)).astype(np.uint16))
assert np.array_equal(events["y"], ((indices * np.uint64(7)) % np.uint64(65535)).astype(np.uint16))
assert np.array_equal(events["on"], indices % np.uint64(2) == 0)
trigger_indices = np.arange(trigger_count, dtype=np.uint64)
assert np.array_equal(triggers["t"], np.uint64(base) + trigger_indices * np.uint64(1000) + np.uint64(500))
assert np.array_equal(triggers["ids"], (trigger_indices % np.uint64(256)).astype(np.uint8))
assert np.array_equal(triggers["rising"], trigger_indices % np.uint64(2) == 0)
with source.open("rb") as stream:
    reader = make_reader(stream, validate_crcs=True)
    assert sum(1 for _schema, _channel, _message in reader.iter_messages()) >= 10
metadata = json.loads((output_dir / "metadata.json").read_text())
assert metadata["events"]["count"] == str(event_count)
assert metadata["triggers"]["count"] == str(trigger_count)
print(f"numpy_mmap_full_readback={output_dir} events={len(events)} triggers={len(triggers)} input_bytes={source.stat().st_size} output_bytes={(output_dir / 'events.npy').stat().st_size + (output_dir / 'triggers.npy').stat().st_size}")
"#;
    let python = Command::new(reader_python())
        .args(["-I", "-B", "-c", script])
        .arg(&input)
        .arg(&output)
        .arg(event_count.to_string())
        .arg(trigger_count.to_string())
        .arg(base_us.to_string())
        .arg(project_root())
        .output()
        .expect("compare every mmap event and trigger field independently");
    assert_success(&python, "full large NumPy readback");
    println!("{}", String::from_utf8_lossy(&python.stdout).trim());
    assert_eq!(
        source_sha256(&input),
        before,
        "large export changed input digest"
    );
    println!(
        "cli_large_export={} events={event_count} triggers={trigger_count} source_sha256={before}",
        output.display()
    );
}

#[test]
fn native_analysis_soft_watermark_omits_dense_spatial_frames_without_losing_temporal_data() {
    assert_native_analysis_soft_watermark("dense-spatial-watermark", 2_000_000, 9, 1);
}

#[test]
fn native_analysis_soft_watermark_counts_off_cadence_terminal_frame() {
    assert_native_analysis_soft_watermark("terminal-spatial-watermark", 1_900_000, 9, 1);
}

#[test]
fn native_analysis_soft_watermark_counts_scheduled_and_terminal_frames() {
    assert_native_analysis_soft_watermark("scheduled-terminal-spatial-watermark", 2_100_000, 10, 2);
}

fn assert_native_analysis_soft_watermark(
    fixture_name: &str,
    final_offset_us: u64,
    planned_frames: u64,
    omitted_frames: u64,
) {
    let scratch = ScratchDirectory::new(fixture_name);
    let source = scratch.path().join("dense-native-recorder.mcap");
    let output = scratch.path().join("dense-analysis.rrd");
    let base_us = (1_u64 << 63) + 123_000_000;
    let mut events = Vec::with_capacity(9 * 512);
    for frame in 0..=8_u64 {
        let offset_us = if frame == 8 {
            final_offset_us
        } else {
            frame * 250_000
        };
        let timestamp_us = base_us + offset_us;
        for index in 0..256_u32 {
            let x = (index % 16) as u16;
            let y = (index / 16) as u16;
            events.push(NativeEvent {
                t_us: timestamp_us,
                x,
                y,
                on: true,
            });
            events.push(NativeEvent {
                t_us: timestamp_us,
                x,
                y,
                on: false,
            });
        }
    }
    let triggers = vec![
        NativeTrigger {
            t_us: base_us + 125_000,
            id: 9,
            rising: true,
        },
        NativeTrigger {
            t_us: base_us + 1_875_000,
            id: 9,
            rising: false,
        },
    ];
    record_native_with_geometry(&source, analysis_device(16, 16), events, triggers);
    let source_before = source_sha256(&source);
    let result = analyze_cli(
        &source,
        &output,
        &[
            "--window-us".as_ref(),
            "10000".as_ref(),
            "--spatial-soft-budget-bytes".as_ref(),
            "1".as_ref(),
            "--no-xy-time".as_ref(),
        ],
    );
    assert_success(&result, "dense native MCAP soft-watermark analysis");
    let summary = String::from_utf8_lossy(&result.stdout);
    let expected_frames = format!("spatial_frames=8/{planned_frames}");
    let expected_omitted = format!("spatial_omitted={omitted_frames}");
    for expected in [
        "4608 events, 2 triggers",
        expected_frames.as_str(),
        expected_omitted.as_str(),
        "spatial_points=64 (1 per polarity/view/frame)",
        "soft_cutoff=spatial soft watermark reached",
    ] {
        assert!(
            summary.contains(expected),
            "missing {expected:?}: {summary}"
        );
    }
    let output_bytes = fs::metadata(&output)
        .expect("stat finalized dense analysis RRD")
        .len();
    assert!(output_bytes > 0);
    assert!(
        output_bytes <= 256 * 1024 * 1024,
        "RRD is {output_bytes} bytes"
    );
    assert!(
        !PathBuf::from(format!("{}.INCOMPLETE.txt", output.display())).exists(),
        "finalized dense analysis retained its incomplete marker"
    );

    let verified = run_rrd(&["rrd".as_ref(), "verify".as_ref(), output.as_os_str()]);
    assert_success(
        &verified,
        "Rerun verification of dense soft-watermark output",
    );
    let on_counts = rerun_entity_text(&output, "events/window/on_events");
    let off_counts = rerun_entity_text(&output, "events/window/off_events");
    let total_rates = rerun_entity_text(&output, "events/temporal/rates/total_hz");
    let on_rates = rerun_entity_text(&output, "events/temporal/rates/on_hz");
    let off_rates = rerun_entity_text(&output, "events/temporal/rates/off_hz");
    for (name, values) in [
        ("exact ON temporal window count", on_counts.as_str()),
        ("exact OFF temporal window count", off_counts.as_str()),
    ] {
        assert!(values.contains("256.0"), "{name}: {values}");
    }
    for (name, values) in [
        ("exact total temporal rate", total_rates.as_str()),
        ("exact ON temporal rate", on_rates.as_str()),
        ("exact OFF temporal rate", off_rates.as_str()),
    ] {
        let expected = match name {
            "exact total temporal rate" => "51200.0",
            _ => "25600.0",
        };
        assert!(values.contains(expected), "{name}={expected}: {values}");
    }
    let dense_activity = rerun_entity_text(&output, "events/age/state");
    assert!(
        dense_activity.contains("active ON/OFF cells=256/256"),
        "{dense_activity}"
    );
    let spatial_status = rerun_entity_text(&output, "analysis/spatial/status");
    let expected_plan = format!("planned_frames_max={planned_frames}");
    let expected_watermark_omissions = format!("frames_omitted_by_soft_watermark={omitted_frames}");
    for expected in [
        expected_plan.as_str(),
        "frames_logged=8",
        expected_watermark_omissions.as_str(),
        "soft_watermark_bytes=1",
        "spatial points are deterministic samples, not complete event data",
    ] {
        assert!(
            spatial_status.contains(expected),
            "missing {expected:?}: {spatial_status}"
        );
    }
    let cutoff = rerun_entity_text(&output, "analysis/spatial/cutoff");
    assert!(cutoff.contains("after 8 sampled frames"), "{cutoff}");
    assert!(
        cutoff.contains(&format!("{omitted_frames} planned spatial frames omitted")),
        "{cutoff}"
    );

    let inspected = inspect(&source);
    assert_success(
        &inspected,
        "read back unchanged primary MCAP after analysis",
    );
    let inspect_json = String::from_utf8_lossy(&inspected.stdout);
    assert!(
        inspect_json.contains("\"count\": \"4608\""),
        "{inspect_json}"
    );
    assert!(inspect_json.contains("\"count\": \"2\""), "{inspect_json}");
    assert_eq!(source_sha256(&source), source_before);
    println!(
        "dense_spatial_watermark_rrd={} bytes={} exact_temporal_counts=verified spatial_frames=8/{planned_frames} omitted={omitted_frames} source_sha256={source_before}",
        output.display(),
        output_bytes
    );
}
