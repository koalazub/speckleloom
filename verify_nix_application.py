#!/usr/bin/env python3
"""Verify the Nix-managed application runtime without opening a camera."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import pathlib
import plistlib
import shutil
import signal
import subprocess
import sys
import tempfile

from ui_test_native import NativeHelperBlocked, NativeUIHelper

ROOT = pathlib.Path(__file__).resolve().parent
SCRATCH = pathlib.Path.home() / ".hermes/cache/scratch"
APP_DEFAULT = ROOT / "result" / "Applications" / "Prophesee Capture.app"


class GateFailure(RuntimeError):
    pass


class GateBlocked(GateFailure):
    pass


WORKER_LAUNCH = r"""
import importlib
import pathlib
import runpy
import sys

resources = pathlib.Path(sys.argv[1]).resolve()
worker = pathlib.Path(sys.argv[2]).resolve()
arguments = sys.argv[3:]
assert worker == resources / "capture_worker.py", worker
sys.path.insert(0, str(resources))
import binding_bootstrap
import capture_protocol
import capture_data
import capture_replay
for module in (binding_bootstrap, capture_protocol, capture_data, capture_replay):
    origin = pathlib.Path(module.__file__).resolve()
    assert origin.is_relative_to(resources), (module.__name__, origin)
sys.argv = [str(worker), *arguments]
runpy.run_path(str(worker), run_name="__main__")
"""


NIX_RUNTIME_PROBE = r"""
import ctypes
import hashlib
import importlib
import importlib.machinery
import json
import os
import pathlib
import queue
import signal
import sys
import subprocess
import threading
import time

worker_launch = sys.argv[1]
resources = pathlib.Path(sys.argv[2]).resolve()
worker = pathlib.Path(sys.argv[3]).resolve()
recording = pathlib.Path(sys.argv[4]).resolve()
raw_stdout_path = pathlib.Path(sys.argv[5])
raw_stderr_path = pathlib.Path(sys.argv[6])
worker_pid_path = pathlib.Path(sys.argv[7])
work = pathlib.Path(sys.argv[8]).resolve()
home = pathlib.Path(os.environ["HOME"]).resolve()
runtime_closure = tuple(pathlib.Path(path).resolve() for path in json.loads(sys.argv[9]))


def require(condition, message):
    if not condition:
        raise AssertionError(message)


def text(value):
    if value is None:
        return ""
    return value.decode("utf-8", "strict") if isinstance(value, bytes) else str(value)


def sha256(path):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        while block := stream.read(1024 * 1024):
            digest.update(block)
    return digest.hexdigest()


require(resources.is_dir(), f"bundle resources are missing: {resources}")
require(worker == resources / "capture_worker.py", f"unexpected worker path: {worker}")
require(recording.parent == work, f"recording must be scratch-owned: {recording}")
require("synthetic-labeled-fixture" in recording.name, f"recording is not labeled synthetic: {recording}")
require(not recording.exists(), f"refusing to overwrite an existing recording: {recording}")
runtime_manifest_path = resources / "build.json"
require(
    not runtime_manifest_path.is_symlink() and runtime_manifest_path.is_file(),
    f"required Nix runtime manifest is missing or not a regular file: {runtime_manifest_path}",
)
runtime_manifest = json.loads(runtime_manifest_path.read_text(encoding="utf-8"))
require(
    isinstance(runtime_manifest, dict)
    and runtime_manifest.get("format") == "nix-managed-application-v1",
    f"unsupported runtime manifest: {runtime_manifest}",
)
runtime_value = runtime_manifest.get("pythonRuntime")
require(isinstance(runtime_value, str), f"runtime manifest has no Python closure: {runtime_value}")
runtime_path = pathlib.Path(runtime_value)
require(runtime_path.is_absolute() and runtime_path.parent == pathlib.Path("/nix/store"), f"invalid declared Python runtime: {runtime_value}")
python_runtime = runtime_path.resolve()
require(python_runtime == runtime_path, f"declared Python runtime resolves elsewhere: {runtime_value}")
require(bool(runtime_closure) and all(path.parent == pathlib.Path("/nix/store") for path in runtime_closure), f"invalid declared Nix runtime closure: {runtime_closure}")
require(python_runtime in runtime_closure, f"Python runtime is absent from its declared closure: {python_runtime}")
python_executable = (python_runtime / "bin/python").resolve()
require(pathlib.Path(sys.prefix).resolve() == python_runtime, f"runtime prefix differs from manifest: {sys.prefix} != {python_runtime}")
require(pathlib.Path(sys.executable).resolve() == python_executable, f"runtime interpreter differs from manifest entrypoint: {sys.executable} != {python_executable}")
require(pathlib.Path(sys.base_prefix).resolve() in runtime_closure, f"base interpreter is outside the declared closure: {sys.base_prefix}")
runtime_roots = runtime_closure


def runtime_path_allowed(path):
    resolved = pathlib.Path(path).resolve()
    return resolved.is_relative_to(resources) or any(resolved.is_relative_to(root) for root in runtime_roots)


sys.path.insert(0, str(resources))

import binding_bootstrap
import capture_data
import capture_protocol
import capture_replay
import numpy

runtime_modules = (
    "numpy",
    "neuromorphic_drivers",
    "flatbuffers",
    "mcap",
    "rerun",
    "pyarrow",
    "PIL",
    "psutil",
    "attrs",
    "typing_extensions",
    "ssl",
    "sqlite3",
    "ctypes",
    "binding_bootstrap",
    "capture_protocol",
    "capture_data",
    "capture_replay",
)
modules = tuple(importlib.import_module(name) for name in runtime_modules)
for module in modules:
    origin = getattr(module, "__file__", None)
    require(origin is not None, f"module has no file origin: {module.__name__}")
    require(
        runtime_path_allowed(origin),
        f"module escaped its declared runtime: {module.__name__}: {origin}",
    )
for path in sys.path:
    require(
        not path or runtime_path_allowed(path),
        f"import path escaped its declared runtime: {path}",
    )
wire_root = resources / "fbgen"
wire_modules = binding_bootstrap.load_bundled_wire_bindings()
require(bool(wire_modules), "bundled generated bindings are empty")
for module in wire_modules:
    origin = pathlib.Path(module.__file__).resolve()
    require(origin.is_relative_to(wire_root), f"binding escaped bundle: {origin}")
require(float(numpy.linalg.det(numpy.eye(3))) == 1.0, "embedded NumPy native algebra failed")

from binding_bootstrap import (
    FbDiagnostics,
    FbEnvelope,
    FbFrame,
    FbPayload,
    FbRecordingPhase,
    FbSessionError,
    FbSessionFinished,
    FbSessionReady,
    FbSource,
)
from mcap.reader import make_reader


def table(envelope, generated):
    payload = envelope.Payload()
    require(payload is not None, "worker envelope has no payload")
    value = generated()
    value.Init(payload.Bytes, payload.Pos)
    return value


def decode_worker_packet(packet):
    require(
        FbEnvelope.Envelope.EnvelopeBufferHasIdentifier(
            packet, 0, size_prefixed=True
        ),
        "worker emitted an invalid PCAP identifier",
    )
    envelope = FbEnvelope.Envelope.GetRootAs(packet, 4)
    require(envelope.Version() == capture_protocol.VERSION, "worker protocol version mismatch")
    payload_type = envelope.PayloadType()
    if payload_type == FbPayload.Payload.SessionReady:
        ready = table(envelope, FbSessionReady.SessionReady)
        device = ready.Device()
        return {
            "kind": "ready",
            "source": ready.Source(),
            "name": text(device.Name()),
            "width": device.Width(),
            "height": device.Height(),
        }
    if payload_type == FbPayload.Payload.Diagnostics:
        diagnostics = table(envelope, FbDiagnostics.Diagnostics)
        acquisition = diagnostics.Acquisition()
        recording_state = diagnostics.Recording()
        require(acquisition is not None and recording_state is not None, "incomplete Diagnostics")
        return {
            "kind": "diagnostics",
            "total_events": acquisition.TotalEvents(),
            "recording_phase": recording_state.Phase(),
            "recording_path": text(recording_state.Path()),
            "recording_events": recording_state.EventsWritten(),
            "recording_triggers": recording_state.TriggersWritten(),
            "recording_bytes": recording_state.BytesWritten(),
            "recording_finalized": recording_state.Finalized(),
        }
    if payload_type == FbPayload.Payload.Frame:
        frame = table(envelope, FbFrame.Frame)
        pixels = frame.PixelsAsNumpy()
        require(
            frame.PixelsLength() == frame.Width() * frame.Height(),
            "worker frame dimensions do not match its pixels",
        )
        return {
            "kind": "frame",
            "sequence": frame.Sequence(),
            "width": frame.Width(),
            "height": frame.Height(),
            "nonempty": bool(pixels.size and pixels.any()),
        }
    if payload_type == FbPayload.Payload.SessionError:
        error = table(envelope, FbSessionError.SessionError)
        return {"kind": "error", "category": text(error.Category()), "message": text(error.Message())}
    if payload_type == FbPayload.Payload.SessionFinished:
        finished = table(envelope, FbSessionFinished.SessionFinished)
        return {
            "kind": "finished",
            "total_events": finished.TotalEvents(),
            "error": text(finished.Error()),
        }
    return {"kind": "other", "payload_type": payload_type}


events = queue.Queue()
recording_path = str(recording)
command_count = 0


def send_command(child, kind, path=""):
    global command_count
    require(child.stdin is not None and not child.stdin.closed, "worker control pipe is closed")
    packet = capture_protocol.encode_command(capture_protocol.Command(kind, path))
    child.stdin.write(packet)
    child.stdin.flush()
    command_count += 1


def read_stdout(child, raw_log):
    try:
        while True:
            packet = capture_protocol.read_packet(child.stdout)
            if packet is None:
                break
            raw_log.write(packet)
            raw_log.flush()
            try:
                events.put(("packet", decode_worker_packet(packet)))
            except BaseException as error:
                events.put(("reader-error", f"{type(error).__name__}: {error}"))
    except BaseException as error:
        events.put(("reader-error", f"{type(error).__name__}: {error}"))
    finally:
        events.put(("stdout-eof", None))


def read_stderr(child, raw_log):
    try:
        while True:
            block = os.read(child.stderr.fileno(), 65536)
            if not block:
                break
            raw_log.write(block)
            raw_log.flush()
    except BaseException as error:
        events.put(("reader-error", f"stderr drain: {type(error).__name__}: {error}"))
    finally:
        events.put(("stderr-eof", None))


def watch_exit(child):
    try:
        events.put(("child-exit", child.wait()))
    except BaseException as error:
        events.put(("reader-error", f"child reap: {type(error).__name__}: {error}"))


worker_arguments = [
    sys.executable,
    "-I",
    "-B",
    "-c",
    worker_launch,
    str(resources),
    str(worker),
    "synthetic",
    "--accumulation-ms",
    "50",
    "--preview-fps",
    "30",
]
child = subprocess.Popen(
    worker_arguments,
    cwd=home,
    env=os.environ.copy(),
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    start_new_session=True,
)
worker_pid_path.write_text(str(child.pid), encoding="ascii")
require(child.stdin is not None and child.stdout is not None and child.stderr is not None, "worker pipes unavailable")
with raw_stdout_path.open("wb") as raw_stdout, raw_stderr_path.open("wb") as raw_stderr:
    readers = (
        threading.Thread(target=read_stdout, args=(child, raw_stdout), daemon=True),
        threading.Thread(target=read_stderr, args=(child, raw_stderr), daemon=True),
        threading.Thread(target=watch_exit, args=(child,), daemon=True),
    )
    for reader in readers:
        reader.start()

    deadline = time.monotonic() + 60
    ready_seen = False
    start_sent = False
    starting_seen = False
    recording_start_total = None
    recording_start_frame_sequence = 0
    last_frame_sequence = 0
    frame_progress = False
    event_progress = False
    last_batch_total = None
    progress_releases = 0
    flushing_seen = False
    stop_sent = False
    final_recording = None
    shutdown_sent = False
    finished = None
    stdout_eof = False
    stderr_eof = False
    child_exit = None
    stdout_packets = 0
    protocol_errors = []
    group_cleanup_sent = False

    try:
        while not (stdout_eof and stderr_eof and child_exit is not None):
            remaining = deadline - time.monotonic()
            require(remaining > 0, "worker lifecycle exceeded its bounded deadline")
            try:
                event_kind, value = events.get(timeout=remaining)
            except queue.Empty as error:
                raise TimeoutError("worker produced no lifecycle event before the deadline") from error
            if event_kind == "packet":
                stdout_packets += 1
                kind = value["kind"]
                if kind == "ready":
                    require(not ready_seen, "worker emitted duplicate SessionReady")
                    require(value["source"] == FbSource.Source.Synthetic, f"unexpected source: {value}")
                    require(value["name"] == "synthetic-labeled-fixture", f"unexpected synthetic label: {value}")
                    require((value["width"], value["height"]) == (64, 48), f"unexpected synthetic extent: {value}")
                    ready_seen = True
                    send_command(child, capture_protocol.CommandKind.START_RECORDING, recording_path)
                    start_sent = True
                elif kind == "diagnostics":
                    phase = value["recording_phase"]
                    total = value["total_events"]
                    path = value["recording_path"]
                    if path == recording_path and phase == FbRecordingPhase.RecordingPhase.Starting:
                        starting_seen = True
                    if path == recording_path and phase == FbRecordingPhase.RecordingPhase.Recording:
                        if recording_start_total is None:
                            recording_start_total = total
                            recording_start_frame_sequence = last_frame_sequence
                            last_batch_total = total
                            require(progress_releases < 8, "MCAP writer made no reported progress after eight event-driven releases")
                            send_command(child, capture_protocol.CommandKind.RESUME_PREVIEW)
                            progress_releases += 1
                        elif total > last_batch_total:
                            last_batch_total = total
                            if value["recording_events"] > 0:
                                event_progress = total > recording_start_total
                            else:
                                require(progress_releases < 8, "MCAP writer made no reported progress after eight event-driven releases")
                                send_command(child, capture_protocol.CommandKind.RESUME_PREVIEW)
                                progress_releases += 1
                        if phase == FbRecordingPhase.RecordingPhase.Recording and value["recording_events"] > 0 and total > recording_start_total:
                            event_progress = True
                    if path == recording_path and phase == FbRecordingPhase.RecordingPhase.Flushing:
                        flushing_seen = True
                    if path == recording_path and phase == FbRecordingPhase.RecordingPhase.Completed:
                        require(stop_sent and flushing_seen, "recording finalized without the observed Stop/Flushing transition")
                        require(value["recording_finalized"], "recording stop did not finalize MCAP")
                        require(value["recording_events"] > 0 and value["recording_bytes"] > 0, f"recording finalized without data: {value}")
                        final_recording = value
                        if not shutdown_sent:
                            send_command(child, capture_protocol.CommandKind.SHUTDOWN)
                            child.stdin.close()
                            shutdown_sent = True
                elif kind == "frame":
                    require(value["sequence"] > 0, f"invalid preview sequence: {value}")
                    last_frame_sequence = max(last_frame_sequence, value["sequence"])
                    if value["nonempty"] and value["sequence"] > recording_start_frame_sequence:
                        frame_progress = True
                elif kind == "error":
                    raise AssertionError(f"worker SessionError {value['category']}: {value['message']}")
                elif kind == "finished":
                    require(finished is None, "worker emitted duplicate SessionFinished")
                    require(shutdown_sent and final_recording is not None, "worker finished before recording Stop/finalization")
                    require(not value["error"], f"worker SessionFinished error: {value['error']}")
                    require(value["total_events"] > 0, "worker SessionFinished reported no events")
                    require(value["total_events"] >= final_recording["recording_events"], "session total is below the recorded event count")
                    finished = value
                if event_progress and frame_progress and not stop_sent:
                    require(start_sent and starting_seen and recording_start_total is not None, "recording progress preceded its start acknowledgement")
                    send_command(child, capture_protocol.CommandKind.STOP_RECORDING)
                    stop_sent = True
            elif event_kind == "stdout-eof":
                stdout_eof = True
            elif event_kind == "stderr-eof":
                stderr_eof = True
            elif event_kind == "child-exit":
                child_exit = value
                if not (stdout_eof and stderr_eof) and not group_cleanup_sent:
                    try:
                        os.killpg(child.pid, signal.SIGTERM)
                    except ProcessLookupError:
                        pass
                    group_cleanup_sent = True
            elif event_kind == "reader-error":
                protocol_errors.append(value)
                raise AssertionError(value)
        require(not protocol_errors, f"worker protocol reader errors: {protocol_errors}")
        require(child_exit == 0, f"worker exited with status {child_exit}")
        require(ready_seen and start_sent and starting_seen, "SessionReady/record-start handshake was incomplete")
        require(event_progress and frame_progress, "worker did not produce nonempty post-start batch and preview progress")
        require(stop_sent and flushing_seen and final_recording is not None, "record-stop/finalization handshake was incomplete")
        require(shutdown_sent and finished is not None, "Stop/SessionFinished handshake was incomplete")
        require(stdout_eof and stderr_eof, "worker pipes did not both reach EOF")
    except BaseException:
        if child.poll() is None:
            try:
                if child.stdin is not None and not child.stdin.closed:
                    send_command(child, capture_protocol.CommandKind.SHUTDOWN)
                    child.stdin.close()
            except BaseException:
                pass
        cleanup_deadline = time.monotonic() + 10
        while time.monotonic() < cleanup_deadline and not (stdout_eof and stderr_eof and child_exit is not None):
            try:
                event_kind, value = events.get(timeout=max(0.0, cleanup_deadline - time.monotonic()))
            except queue.Empty:
                break
            if event_kind == "stdout-eof":
                stdout_eof = True
            elif event_kind == "stderr-eof":
                stderr_eof = True
            elif event_kind == "child-exit":
                child_exit = value
            elif event_kind == "reader-error":
                protocol_errors.append(value)
        if child.poll() is None:
            try:
                os.killpg(child.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            cleanup_deadline = time.monotonic() + 4
            while time.monotonic() < cleanup_deadline and not (stdout_eof and stderr_eof and child_exit is not None):
                try:
                    event_kind, value = events.get(timeout=max(0.0, cleanup_deadline - time.monotonic()))
                except queue.Empty:
                    break
                if event_kind == "stdout-eof":
                    stdout_eof = True
                elif event_kind == "stderr-eof":
                    stderr_eof = True
                elif event_kind == "child-exit":
                    child_exit = value
        if child.poll() is None:
            try:
                os.killpg(child.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            try:
                child.wait(timeout=3)
            except subprocess.TimeoutExpired:
                pass
        for reader in readers:
            reader.join(timeout=2)
        raise
    for reader in readers:
        reader.join(timeout=2)
    require(all(not reader.is_alive() for reader in readers), "worker drain/reap threads did not finish")

recording_hash = sha256(recording)
with recording.open("rb") as stream:
    reader = make_reader(stream, validate_crcs=True)
    summary = reader.get_summary()
    require(summary is not None, "MCAP has no finalized summary")
    event_count = 0
    trigger_count = 0
    message_count = 0
    metadata = {item.name: item.metadata for item in reader.iter_metadata()}
    for _schema, channel, message in reader.iter_messages(log_time_order=False):
        message_count += 1
        if channel.topic == "/events":
            event_count += len(capture_data.unpack_event_batch(message.data)[0])
        elif channel.topic == "/triggers":
            trigger_count += len(capture_data.unpack_trigger_batch(message.data)[0])
require(event_count == final_recording["recording_events"] > 0, (event_count, final_recording))
require(trigger_count == final_recording["recording_triggers"], (trigger_count, final_recording))
require(summary.statistics is not None and message_count == summary.statistics.message_count, "MCAP message count differs from its finalized summary")
require(metadata.get("bench", {}).get("source_kind") == "synthetic", metadata)
require(metadata.get("bench", {}).get("research_trial") == "False", metadata)
replay_packets, device = capture_replay.open_replay(recording)
replay_events = 0
replay_triggers = 0
for event_batch, trigger_batch, _status in replay_packets:
    replay_events += event_batch.count
    replay_triggers += trigger_batch.count
require(device.name == "synthetic-labeled-fixture", f"MCAP device attachment lost synthetic label: {device}")
require((device.width, device.height) == (64, 48), f"unexpected MCAP device extent: {device}")
require(replay_events == event_count and replay_triggers == trigger_count, (replay_events, replay_triggers, event_count, trigger_count))
require(recording.stat().st_size == final_recording["recording_bytes"], "finalized byte count differs from MCAP size")
require(sha256(recording) == recording_hash, "MCAP changed during independent readback")
cli = resources.parent / "MacOS/prophesee-events"
require(cli.is_file(), f"packaged event CLI is missing: {cli}")
cli_input = work / "synthetic-labeled-cli fixture.mcap"
cli_events = capture_data.EventBatch(
    numpy.asarray([1_708_000, 1_708_010, 1_708_011, 1_708_100], dtype=numpy.uint64),
    numpy.asarray([0, 63, 9, 1], dtype=numpy.uint16),
    numpy.asarray([47, 0, 12, 2], dtype=numpy.uint16),
    numpy.asarray([True, False, False, True], dtype=numpy.bool_),
)
cli_triggers = capture_data.TriggerBatch(
    numpy.asarray([1_707_990, 1_708_005, 1_708_200], dtype=numpy.uint64),
    numpy.asarray([3, 0, 2], dtype=numpy.uint8),
    numpy.asarray([False, True, False], dtype=numpy.bool_),
)
cli_sink = capture_data.RecordingSink(
    cli_input, "Synthetic packaged CLI fixture", "packaged-cli-fixture", 64, 48, "synthetic"
)
try:
    cli_sink.submit("/events", int(cli_events.t[-1]), cli_events.encode())
    cli_sink.submit("/triggers", int(cli_triggers.t[-1]), cli_triggers.encode())
finally:
    cli_sink.finish()
cli_input_hash = sha256(cli_input)
cli_output = work / "packaged event arrays"
cli_result = subprocess.run(
    [str(cli), "export", str(cli_input), "--output", str(cli_output)],
    cwd=home, capture_output=True, text=True, timeout=30,
)
require(cli_result.returncode == 0, f"packaged export failed: {cli_result.stderr}")
require(not (cli_output / "INCOMPLETE.txt").exists(), "packaged export is not finalized")
exported_events = numpy.load(cli_output / "events.npy", allow_pickle=False)
exported_triggers = numpy.load(cli_output / "triggers.npy", allow_pickle=False)
require(exported_events.dtype == numpy.dtype([("t", "<u8"), ("x", "<u2"), ("y", "<u2"), ("on", "?")]), exported_events.dtype)
require(exported_triggers.dtype == numpy.dtype([("t", "<u8"), ("ids", "u1"), ("rising", "?")]), exported_triggers.dtype)
for name, expected in zip(("t", "x", "y", "on"), (cli_events.t, cli_events.x, cli_events.y, cli_events.on), strict=True):
    numpy.testing.assert_array_equal(exported_events[name], expected)
for name, expected in zip(("t", "ids", "rising"), (cli_triggers.t, cli_triggers.ids, cli_triggers.rising), strict=True):
    numpy.testing.assert_array_equal(exported_triggers[name], expected)
with cli_input.open("rb") as stream:
    cli_reader = make_reader(stream, validate_crcs=True)
    require(cli_reader.get_summary() is not None, "CLI input MCAP summary is missing")
    for _schema, channel, message in cli_reader.iter_messages(log_time_order=False):
        if channel.topic == "/events":
            decoded = capture_data.unpack_event_batch(message.data)
            for name, expected in zip(("t", "x", "y", "on"), decoded, strict=True):
                numpy.testing.assert_array_equal(exported_events[name], expected)
        elif channel.topic == "/triggers":
            decoded = capture_data.unpack_trigger_batch(message.data)
            for name, expected in zip(("t", "ids", "rising"), decoded, strict=True):
                numpy.testing.assert_array_equal(exported_triggers[name], expected)
require(sha256(cli_input) == cli_input_hash, "packaged CLI changed the input MCAP")
module_origins = {}
for module in modules:
    origin = pathlib.Path(module.__file__).resolve()
    require(runtime_path_allowed(origin), f"module origin changed outside its declared runtime: {module.__name__}: {origin}")
    module_origins[module.__name__] = str(origin)
for path in sys.path:
    require(not path or runtime_path_allowed(path), f"import path changed outside its declared runtime: {path}")
for module in wire_modules:
    origin = pathlib.Path(module.__file__).resolve()
    require(origin.is_relative_to(wire_root), f"binding escaped bundle after CLI export: {origin}")
extension_suffixes = tuple(importlib.machinery.EXTENSION_SUFFIXES)
for module in tuple(sys.modules.values()):
    origin = getattr(module, "__file__", None)
    if origin and origin.endswith(extension_suffixes):
        require(runtime_path_allowed(origin), f"native Python extension escaped its declared runtime: {origin}")
dyld = ctypes.CDLL(None)
image_count = dyld._dyld_image_count
image_count.argtypes = []
image_count.restype = ctypes.c_uint32
image_name = dyld._dyld_get_image_name
image_name.argtypes = [ctypes.c_uint32]
image_name.restype = ctypes.c_char_p
system_roots = (
    "/System/Library/",
    "/usr/lib/",
    "/System/Volumes/Preboot/Cryptexes/OS/usr/lib/",
    "/Library/Apple/System/Library/",
)
loaded_images = []
for index in range(image_count()):
    raw_name = image_name(index)
    if not raw_name:
        continue
    name = os.fsdecode(raw_name)
    resolved = pathlib.Path(name).resolve()
    if runtime_path_allowed(resolved):
        loaded_images.append(name)
        continue
    if any(name.startswith(root) for root in system_roots):
        continue
    raise AssertionError(f"loaded native library escaped its declared runtime/system roots: {name}")
print(json.dumps({
    "source": "synthetic-labeled-fixture",
    "recording": str(recording),
    "events": event_count,
    "triggers": trigger_count,
    "messages": message_count,
    "bytes": recording.stat().st_size,
    "mcap_sha256": recording_hash,
    "session_events": finished["total_events"],
    "preview_sequence": last_frame_sequence,
    "controls_sent": command_count,
    "protocol_packets": stdout_packets,
    "wire_bindings": len(wire_modules),
    "loaded_runtime_images": len(loaded_images),
    "runtime_contract": {
        "format": runtime_manifest["format"],
        "python_runtime": str(python_runtime),
        "python_prefix": str(pathlib.Path(sys.prefix).resolve()),
        "python_executable": str(pathlib.Path(sys.executable).resolve()),
        "closure_roots": len(runtime_roots),
        "module_origins": module_origins,
    },
    "packaged_cli": {
        "sha256": sha256(cli),
        "events": len(exported_events),
        "triggers": len(exported_triggers),
        "input_sha256": cli_input_hash,
        "events_npy_sha256": sha256(cli_output / "events.npy"),
        "triggers_npy_sha256": sha256(cli_output / "triggers.npy"),
        "all_fields_equal": True,
        "input_unchanged": True,
    },
}, sort_keys=True))
"""


def run(arguments, *, env=None, cwd=None, timeout=30):
    result = subprocess.run(
        arguments, env=env, cwd=cwd, capture_output=True, timeout=timeout
    )
    if result.returncode:
        raise GateFailure(
            f"Command exited {result.returncode}: {arguments[0]}: "
            f"{result.stderr.decode(errors='replace')}"
        )
    return result.stdout


def sha256_file(path: pathlib.Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        while block := stream.read(1024 * 1024):
            digest.update(block)
    return digest.hexdigest()


def read_managed_manifest(resources: pathlib.Path) -> dict[str, object]:
    manifest_path = resources / "build.json"
    if manifest_path.is_symlink() or not manifest_path.is_file():
        raise GateFailure(
            f"Required Nix runtime manifest is missing or not a regular file: {manifest_path}"
        )
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    if (
        not isinstance(manifest, dict)
        or manifest.get("format") != "nix-managed-application-v1"
    ):
        raise GateFailure(f"Unsupported runtime manifest: {manifest_path}")
    return manifest


def artifact_hashes(app: pathlib.Path) -> dict[str, str]:
    paths = {
        "main": app / "Contents/MacOS/prophesee-gpui",
        "native_worker": app / "Contents/MacOS/capture_native",
        "events_cli": app / "Contents/MacOS/prophesee-events",
        "rerun_importer": app / "Contents/MacOS/rerun-importer-prophesee",
        "python_worker": app / "Contents/Resources/capture_worker.py",
        "python_entrypoint": app / "Contents/Resources/python/bin/python3",
    }
    manifest = app / "Contents/Resources/build.json"
    read_managed_manifest(app / "Contents/Resources")
    paths["build_manifest"] = manifest
    missing = [str(path) for path in paths.values() if not path.is_file()]
    if missing:
        raise GateFailure(f"Bundle acceptance inputs are missing: {missing}")
    return {name: sha256_file(path) for name, path in paths.items()}


def verify_signature(app: pathlib.Path) -> None:
    run(["/usr/bin/codesign", "--verify", "--deep", "--strict", str(app)])


def verify_managed_runtime(
    app: pathlib.Path,
    work: pathlib.Path,
    env: dict[str, str],
    home: pathlib.Path,
) -> dict[str, object]:
    resources = app / "Contents/Resources"
    worker = resources / "capture_worker.py"
    python = resources / "python/bin/python3"
    if not worker.is_file():
        raise GateFailure(f"Packaged worker missing: {worker}")
    if python.is_symlink() or not python.is_file() or not os.access(python, os.X_OK):
        raise GateFailure(
            f"Packaged Python entrypoint is not a regular executable: {python}"
        )
    if not (resources / "fbgen").is_dir():
        raise GateFailure("Bundled production FlatBuffers bindings are missing")

    manifest = read_managed_manifest(resources)
    runtime_value = manifest.get("pythonRuntime")
    if not isinstance(runtime_value, str):
        raise GateFailure(
            f"Runtime manifest has no Python closure: {resources / 'build.json'}"
        )
    runtime_path = pathlib.Path(runtime_value)
    if not runtime_path.is_absolute() or runtime_path.parent != pathlib.Path(
        "/nix/store"
    ):
        raise GateFailure(f"Invalid declared Python runtime: {runtime_value}")
    runtime_closure = [
        str(pathlib.Path(value).resolve())
        for value in run(["nix", "path-info", "--recursive", str(runtime_path)])
        .decode("utf-8")
        .splitlines()
        if value
    ]
    if str(runtime_path.resolve()) not in runtime_closure or any(
        pathlib.Path(value).parent != pathlib.Path("/nix/store")
        for value in runtime_closure
    ):
        raise GateFailure(
            f"Invalid Nix closure for declared Python runtime: {runtime_path}"
        )

    recording = work / "synthetic-labeled-fixture with spaces.mcap"
    stdout_log = work / "worker-probe.stdout.json"
    stderr_log = work / "worker-probe.stderr.log"
    raw_stdout_log = work / "worker-stdout.pcapmsg"
    raw_stderr_log = work / "worker-stderr.log"
    worker_pid_path = work / "worker.pid"
    arguments = [
        str(python),
        "-I",
        "-B",
        "-c",
        NIX_RUNTIME_PROBE,
        WORKER_LAUNCH,
        str(resources),
        str(worker),
        str(recording),
        str(raw_stdout_log),
        str(raw_stderr_log),
        str(worker_pid_path),
        str(work),
        json.dumps(runtime_closure),
    ]
    with stdout_log.open("wb") as stdout, stderr_log.open("wb") as stderr:
        process = subprocess.Popen(
            arguments,
            env=env,
            cwd=home,
            stdout=stdout,
            stderr=stderr,
            start_new_session=True,
        )
        try:
            process.wait(timeout=90)
        except subprocess.TimeoutExpired as error:
            try:
                worker_pid = int(worker_pid_path.read_text(encoding="ascii"))
                os.killpg(worker_pid, signal.SIGTERM)
            except (FileNotFoundError, ValueError, ProcessLookupError):
                pass
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                process.wait(timeout=5)
            raise GateFailure(
                f"Nix runtime probe timed out; raw evidence retained in {work}"
            ) from error
    if process.returncode:
        detail = stderr_log.read_text(errors="replace")
        raise GateFailure(
            f"Nix runtime probe exited {process.returncode}; "
            f"stderr={stderr_log}; raw worker evidence={raw_stdout_log}; {detail[-4000:]}"
        )
    try:
        result = json.loads(stdout_log.read_text(encoding="utf-8"))
    except json.JSONDecodeError as error:
        raise GateFailure(
            f"Nix runtime probe emitted invalid JSON; see {stdout_log} and {stderr_log}"
        ) from error
    print(
        "PASS embedded production imports, binding origins, native libraries, "
        f"synthetic worker controls and MCAP CRC/readback: events={result['events']} "
        f"triggers={result['triggers']} frames={result['preview_sequence']}"
    )
    print(
        "PASS packaged native event export and independent NumPy/MCAP readback: "
        f"events={result['packaged_cli']['events']} "
        f"triggers={result['packaged_cli']['triggers']} input unchanged"
    )
    return result


def verify_rerun(
    resources: pathlib.Path, env: dict[str, str], home: pathlib.Path
) -> str:
    manifest = read_managed_manifest(resources)
    runtime_value = manifest.get("pythonRuntime")
    viewer_value = manifest.get("rerunViewer")
    if not isinstance(runtime_value, str):
        raise GateFailure(
            f"Runtime manifest has no Python closure: {resources / 'build.json'}"
        )
    if not isinstance(viewer_value, str):
        raise GateFailure(
            f"Runtime manifest has no declared Rerun viewer: {resources / 'build.json'}"
        )
    runtime = pathlib.Path(runtime_value).resolve()
    viewer = pathlib.Path(viewer_value).resolve()
    if not viewer.is_relative_to(runtime):
        raise GateFailure(f"Declared Rerun viewer escaped the Python runtime: {viewer}")
    nested_apps = [viewer]
    viewers = []
    for nested_app in nested_apps:
        metadata = plistlib.loads((nested_app / "Contents/Info.plist").read_bytes())
        executable = nested_app / "Contents/MacOS" / metadata["CFBundleExecutable"]
        if executable.is_file() and os.access(executable, os.X_OK):
            viewers.append(executable)
    if len(viewers) != 1:
        raise GateFailure(
            f"Expected one declared Nix-runtime Rerun native viewer, found {viewers}"
        )
    version = run([str(viewers[0]), "--version"], env=env, cwd=home).decode().strip()
    print(f"PASS declared Nix-runtime native Rerun executable: {version}")
    return version


def verify_rerun_source(
    app: pathlib.Path,
    source: pathlib.Path,
    env: dict[str, str],
    home: pathlib.Path,
) -> dict[str, object]:
    cli = app / "Contents/MacOS/prophesee-events"
    manifest = read_managed_manifest(app / "Contents/Resources")
    original_hash = sha256_file(source)
    metadata = json.loads(run([str(cli), "inspect", str(source)], env=env, cwd=home))
    first_us = int(metadata["events"]["t_min_us"])
    last_us = int(metadata["events"]["t_max_us"])
    process = subprocess.Popen(
        [
            str(cli),
            "view",
            str(source),
            "--viewer-app",
            str(manifest["rerunViewer"]),
            "--headless",
        ],
        env=env,
        cwd=home,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        start_new_session=True,
    )
    try:
        stdout, stderr = process.communicate(timeout=20)
        if process.returncode:
            raise GateFailure(
                f"Viewer-owned source loading failed: {stderr.decode(errors='replace')}"
            )
        ports = [
            int(line.partition("\t")[2])
            for line in stdout.decode().splitlines()
            if line.startswith("PCAP_EVENT_SOURCE_VIEWER\t")
        ]
        if len(ports) != 1:
            raise GateFailure(
                "Native source launcher did not report one playback endpoint"
            )
        endpoint = f"http://127.0.0.1:{ports[0]}"
        for cursor in (first_us, (first_us + last_us) // 2):
            acknowledgement = run(
                [
                    str(cli),
                    "viewer-state",
                    str(source),
                    "--endpoint",
                    endpoint,
                    "--seek-us",
                    str(cursor),
                    "--play",
                    "false",
                ],
                env=env,
                cwd=home,
                timeout=10,
            ).decode()
            if (
                f"Acknowledged sensor_time_us={cursor} playing=false"
                not in acknowledgement
            ):
                raise GateFailure(
                    "Rerun did not acknowledge the exact source sensor cursor"
                )
            if (
                'name: "sensor_time"' not in acknowledgement
                or "DurationNs" not in acknowledgement
            ):
                raise GateFailure(
                    "Rerun loaded generic MCAP instead of the sensor-time importer"
                )
        if sha256_file(source) != original_hash:
            raise GateFailure("Viewer-owned loading changed the original MCAP")
        if list(pathlib.Path(env["TMPDIR"]).glob("prophesee-source-*.prophesee")):
            raise GateFailure("Viewer launch left a temporary source reference behind")
        print(
            "PASS independent Rerun source loading, sensor-time seek acknowledgements and source immutability"
        )
        return {
            "source_sha256": original_hash,
            "sensor_first_us": first_us,
            "sensor_last_us": last_us,
            "seek_acknowledgements": 2,
            "intermediate_recording": False,
            "visible_gui": "NOT RUN (headless viewer)",
        }
    finally:
        try:
            os.killpg(process.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        if process.poll() is None:
            process.wait(timeout=5)


def run_ui_probe(
    helper: pathlib.Path, pid: int, env: dict[str, str], home: pathlib.Path
) -> dict[str, object]:
    try:
        result = subprocess.run(
            ["/usr/bin/swift", str(helper), str(pid)],
            env=env,
            cwd=home,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=20,
        )
    except subprocess.TimeoutExpired as error:
        raise GateBlocked(f"Bounded Accessibility helper timed out: {error}") from error
    text_output = (result.stdout + "\n" + result.stderr).strip()
    if result.returncode:
        if any(
            token in text_output.lower()
            for token in (
                "not trusted",
                "not authorized",
                "permission",
                "-25211",
                "api disabled",
                "screen is locked",
            )
        ):
            raise GateBlocked(text_output[:2000])
        raise GateFailure(
            text_output[:2000] or f"Accessibility helper exited {result.returncode}"
        )
    try:
        evidence = json.loads(result.stdout)
    except json.JSONDecodeError as error:
        raise GateFailure(
            f"Invalid Accessibility helper JSON: {result.stdout[:2000]}"
        ) from error
    if evidence.get("state") != "PASS":
        raise GateFailure(f"Native menu/Settings acceptance failed: {evidence}")
    print("PASS native menu and Settings accessibility readback")
    return evidence


def verify_native_window_and_menus(
    app: pathlib.Path, work: pathlib.Path, env: dict[str, str], home: pathlib.Path
) -> None:
    executable = app / "Contents/MacOS/prophesee-gpui"
    launch_log = work / "gui-window.log"
    gui_env = env.copy()
    gui_env["PROPHESEE_TEXT_DIAGNOSTIC"] = "1"
    gui_env["PROPHESEE_DISABLE_AUTO_PREVIEW"] = "1"
    with NativeUIHelper(work / "native-window-observer", home, timeout=20) as observer:
        try:
            observer.preflight()
        except NativeHelperBlocked as error:
            raise GateBlocked(str(error)) from error
        with launch_log.open("wb") as log:
            process = subprocess.Popen(
                [str(executable)], env=gui_env, cwd=home, stdout=log, stderr=log
            )
        try:
            try:
                own_window = observer.await_window(
                    process.pid, title="Prophesee Capture", timeout=15
                )
            except (RuntimeError, TimeoutError) as error:
                if process.poll() is not None:
                    details = launch_log.read_text(errors="replace")[-4000:]
                    raise GateFailure(
                        f"Copied app exited {process.returncode}: {details}"
                    ) from error
                raise GateBlocked(str(error)) from error
            bounds = own_window.get("kCGWindowBounds", {})
            if (
                own_window.get("kCGWindowOwnerPID") != process.pid
                or own_window.get("kCGWindowLayer") != 0
                or bounds.get("Width", 0) <= 100
                or bounds.get("Height", 0) <= 100
            ):
                raise GateFailure(f"Invalid copied app-owned window: {own_window}")
            if "GPUI text backend: PASS" not in launch_log.read_text(errors="replace"):
                raise GateFailure("Copied GPUI text diagnostic did not pass")
            print(
                "PASS copied native app window and font diagnostic: "
                f"pid={process.pid} window={own_window['kCGWindowNumber']}"
            )
            verify_signature(app)
            run_ui_probe(ROOT / "verify_native_menus.swift", process.pid, gui_env, home)
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=7)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=3)


def verify_gpui_runtime(
    app: pathlib.Path, env: dict[str, str], work: pathlib.Path
) -> None:
    result = subprocess.run(
        [
            sys.executable,
            "-B",
            str(ROOT / "verify_gpui_runtime.py"),
            "--app",
            str(app),
        ],
        env=env,
        cwd=ROOT,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=240,
    )
    if result.stdout:
        print(result.stdout.strip())
    if result.returncode:
        raise GateFailure(
            f"Maintained GPUI runtime acceptance exited {result.returncode}; "
            f"stdout={result.stdout[-3000:]} stderr={result.stderr[-3000:]} evidence={work}"
        )
    print("PASS maintained GPUI preview/record/replay/settings/Quit runtime gate")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--app",
        type=pathlib.Path,
        default=APP_DEFAULT,
        help="signed Nix-managed app bundle to verify",
    )
    parser.add_argument(
        "--headless",
        action="store_true",
        help="run Nix runtime, protocol, MCAP, and signature checks without launching the GPUI app",
    )
    args = parser.parse_args(argv)
    work = None
    retain_evidence = False
    try:
        app_source = args.app.expanduser().resolve(strict=True)
        if not app_source.is_dir() or app_source.suffix != ".app":
            raise GateFailure(f"Packaged app not found: {app_source}")
        SCRATCH.mkdir(parents=True, exist_ok=True)
        work = pathlib.Path(
            tempfile.mkdtemp(prefix="prophesee-nix-verification-", dir=SCRATCH)
        )
        app = work / "Copied Prophesee Capture.app"
        home = work / "empty-home"
        home.mkdir()
        env = {
            "HOME": str(home),
            "PATH": "/usr/bin:/bin:/usr/sbin:/sbin",
            "TMPDIR": str(work),
            "LANG": "en_US.UTF-8",
            "PYTHONDONTWRITEBYTECODE": "1",
            "PYTHONNOUSERSITE": "1",
            "RERUN_ANALYTICS_ENABLED": "false",
        }
        verify_signature(app_source)
        source_hashes = artifact_hashes(app_source)
        shutil.copytree(app_source, app, symlinks=True)
        verify_signature(app)
        copied_hashes = artifact_hashes(app)
        if source_hashes != copied_hashes:
            raise GateFailure(
                f"Copied bundle executable identities differ: {source_hashes} != {copied_hashes}"
            )
        print(f"Testing signed Nix-managed app: {app_source}")
        print(f"Main executable SHA-256: {source_hashes['main']}")
        print(f"Native worker SHA-256: {source_hashes['native_worker']}")
        print(f"Packaged Python worker SHA-256: {source_hashes['python_worker']}")
        runtime = verify_managed_runtime(app, work, env, home)
        rerun_version = verify_rerun(app / "Contents/Resources", env, home)
        rerun_source = verify_rerun_source(
            app, pathlib.Path(runtime["recording"]), env, home
        )
        verify_signature(app)
        if artifact_hashes(app) != copied_hashes:
            raise GateFailure(
                "Copied app executable resources changed during headless runtime"
            )
        print("PASS copied bundle signature and executable hashes after runtime")
        results: dict[str, object] = {
            "app": str(app_source),
            "copied_app": str(app),
            "main_sha256": source_hashes["main"],
            "native_worker_sha256": source_hashes["native_worker"],
            "events_cli_sha256": source_hashes["events_cli"],
            "python_worker_sha256": source_hashes["python_worker"],
            "python_entrypoint_sha256": source_hashes["python_entrypoint"],
            "build_manifest_sha256": source_hashes.get("build_manifest"),
            "rerun_version": rerun_version,
            "rerun_source": rerun_source,
            "runtime": runtime,
            "native_ui": "NOT RUN (--headless)" if args.headless else "PENDING",
        }
        if not args.headless:
            verify_native_window_and_menus(app, work, env, home)
            verify_gpui_runtime(app, os.environ.copy(), work)
            verify_signature(app)
            if artifact_hashes(app) != copied_hashes:
                raise GateFailure(
                    "Copied app executable resources changed during GPUI acceptance"
                )
            results["native_ui"] = "PASS"
            print("PASS copied bundle signature after GPUI acceptance")
        else:
            print("UI: NOT RUN (--headless); no app window or camera was opened")
        print("RESULTS " + json.dumps(results, sort_keys=True))
        return 0
    except GateBlocked as error:
        retain_evidence = True
        print(f"BLOCKED: {error}", file=sys.stderr)
        if work is not None:
            print(f"Raw evidence retained: {work}", file=sys.stderr)
        return 2
    except (
        GateFailure,
        OSError,
        ValueError,
        subprocess.SubprocessError,
        KeyError,
    ) as error:
        retain_evidence = True
        print(f"FAIL: {error}", file=sys.stderr)
        if work is not None:
            print(f"Raw evidence retained: {work}", file=sys.stderr)
        return 1
    except KeyboardInterrupt:
        retain_evidence = True
        raise
    finally:
        if work is not None and not retain_evidence:
            shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    raise SystemExit(main())
