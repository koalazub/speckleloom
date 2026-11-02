from __future__ import annotations

import hashlib
import io
import os
import pathlib
import selectors
import struct
import subprocess
import sys
import tempfile
import threading
import time
import unittest

import numpy as np
from mcap.reader import make_reader

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent / "fbgen"))

import capture_data
import capture_protocol
import capture_worker
from Capture.Wire import (
    Diagnostics,
    Envelope,
    Frame,
    Payload,
    RecordingPhase,
    SessionError,
    SessionFinished,
    SessionReady,
    Source,
    VisualizationPhase,
)

WORKER = pathlib.Path(__file__).with_name("capture_worker.py")
PYTHON = sys.executable
RERUN_CLI = pathlib.Path(PYTHON).with_name("rerun")


def decode_packets(data: bytes):
    offset = 0
    while offset < len(data):
        if len(data) - offset < 4:
            raise AssertionError("trailing protocol bytes")
        size = struct.unpack_from("<I", data, offset)[0]
        stop = offset + size + 4
        if stop > len(data):
            raise AssertionError("truncated worker packet")
        packet = data[offset:stop]
        if not Envelope.Envelope.EnvelopeBufferHasIdentifier(
            packet, 0, size_prefixed=True
        ):
            raise AssertionError("invalid worker file identifier")
        envelope = Envelope.Envelope.GetRootAs(packet, 4)
        yield envelope
        offset = stop


def table(envelope, cls):
    raw = envelope.Payload()
    result = cls()
    result.Init(raw.Bytes, raw.Pos)
    return result


class WorkerPacketReader:
    def __init__(self, child: subprocess.Popen):
        assert child.stdout is not None
        self.child = child
        self.stream = child.stdout
        self.selector = selectors.DefaultSelector()
        self.selector.register(self.stream, selectors.EVENT_READ)
        if child.stderr is not None:
            self.selector.register(child.stderr, selectors.EVENT_READ)
        self.buffer = bytearray()
        self.stderr_data = bytearray()
        self.packets = []
        self.raw_packets = []

    def _feed(self, data: bytes) -> None:
        self.buffer.extend(data)
        while len(self.buffer) >= 4:
            size = struct.unpack_from("<I", self.buffer)[0]
            if size > capture_protocol.MAX_PACKET_BYTES:
                raise AssertionError(f"worker packet exceeds limit: {size}")
            stop = size + 4
            if len(self.buffer) < stop:
                return
            packet = bytes(self.buffer[:stop])
            del self.buffer[:stop]
            self.raw_packets.append(packet)
            self.packets.append(next(decode_packets(packet)))

    def _read_available(self, timeout: float) -> None:
        ready = self.selector.select(timeout)
        if not ready:
            raise TimeoutError("worker pipe drain exceeded its deadline")
        for key, _ in ready:
            data = os.read(key.fd, 65536)
            if not data:
                self.selector.unregister(key.fileobj)
            elif key.fileobj is self.stream:
                self._feed(data)
            else:
                self.stderr_data.extend(data)

    def wait_for(self, predicate, timeout: float = 10.0):
        deadline = time.monotonic() + timeout
        while True:
            for packet in self.packets:
                if predicate(packet):
                    return packet
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError(
                    f"worker did not emit the expected packet within {timeout:g}s"
                )
            if not self.selector.get_map():
                raise AssertionError(
                    "worker closed stdout before emitting the expected packet"
                )
            self._read_available(remaining)

    def finish(self, timeout: float = 15.0) -> bytes:
        deadline = time.monotonic() + timeout
        try:
            while self.selector.get_map():
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError("worker pipe drain exceeded its deadline")
                self._read_available(remaining)
            if self.buffer:
                raise AssertionError("worker exited with a truncated protocol packet")
            self.child.wait(timeout=max(0.0, deadline - time.monotonic()))
            return bytes(self.stderr_data)
        finally:
            self.selector.close()


def stop_worker(child: subprocess.Popen) -> None:
    if child.poll() is None:
        child.terminate()
        try:
            child.wait(timeout=5)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait(timeout=5)
    for stream in (child.stdin, child.stdout, child.stderr):
        if stream is not None and not stream.closed:
            stream.close()


def text(value):
    return value.decode() if isinstance(value, bytes) else value


def recording_diagnostics(packet, path: pathlib.Path | str | None = None):
    if packet.PayloadType() != Payload.Payload.Diagnostics:
        return None
    recording = table(packet, Diagnostics.Diagnostics).Recording()
    actual_path = text(recording.Path())
    if path is not None and actual_path != str(path):
        return None
    return recording


def wait_recording(
    reader: WorkerPacketReader, path: pathlib.Path, predicate, timeout: float = 10.0
):
    packet = reader.wait_for(
        lambda packet: (
            (recording := recording_diagnostics(packet, path)) is not None
            and predicate(recording)
        ),
        timeout,
    )
    return recording_diagnostics(packet, path)


def wait_for_recording_source_progress(
    reader: WorkerPacketReader, path: pathlib.Path, previous_total_events: int
) -> None:
    reader.wait_for(
        lambda packet: (
            (record := recording_diagnostics(packet, path)) is not None
            and record.Phase() == RecordingPhase.RecordingPhase.Recording
            and table(packet, Diagnostics.Diagnostics).Acquisition().TotalEvents()
            > previous_total_events
        )
    )


def frame_sequence(packet):
    if packet.PayloadType() == Payload.Payload.Frame:
        return table(packet, Frame.Frame).Sequence()
    return None


def send_command(
    child: subprocess.Popen,
    kind: capture_protocol.CommandKind,
    path: pathlib.Path | None = None,
) -> None:
    assert child.stdin is not None
    command = capture_protocol.Command(kind, str(path) if path is not None else "")
    child.stdin.write(capture_protocol.encode_command(command))
    child.stdin.flush()


def close_command_stream(child: subprocess.Popen) -> None:
    if child.stdin is not None and not child.stdin.closed:
        child.stdin.close()


def mcap_record_counts(path: pathlib.Path) -> tuple[int, int]:
    events = 0
    triggers = 0
    with path.open("rb") as handle:
        reader = make_reader(handle, validate_crcs=True)
        summary = reader.get_summary()
        if summary is None:
            raise AssertionError(f"MCAP has no summary: {path}")
        for _schema, channel, message in reader.iter_messages(log_time_order=False):
            if channel.topic == "/events":
                events += struct.unpack_from("<I", message.data, 4)[0]
            elif channel.topic == "/triggers":
                triggers += struct.unpack_from("<I", message.data, 4)[0]
    return events, triggers


def mcap_event_times(path: pathlib.Path) -> np.ndarray:
    times = []
    with path.open("rb") as handle:
        reader = make_reader(handle, validate_crcs=True)
        if reader.get_summary() is None:
            raise AssertionError(f"MCAP has no summary: {path}")
        for _schema, channel, message in reader.iter_messages(log_time_order=False):
            if channel.topic == "/events":
                times.append(capture_data.unpack_event_batch(message.data)[0])
    return np.concatenate(times) if times else np.empty(0, dtype=np.uint64)


def _record_replay_fixture(path: pathlib.Path, gap: bool = False) -> tuple[int, int]:
    second_times = [10_000_100, 10_000_110] if gap else [120, 130]
    batches = (
        capture_data.EventBatch(
            np.array([100, 110], dtype=np.uint64),
            np.array([1, 2], dtype=np.uint16),
            np.array([1, 2], dtype=np.uint16),
            np.array([1, 0], dtype=np.uint8),
        ),
        capture_data.EventBatch(
            np.array(second_times, dtype=np.uint64),
            np.array([3, 4], dtype=np.uint16),
            np.array([3, 4], dtype=np.uint16),
            np.array([1, 1], dtype=np.uint8),
        ),
    )
    triggers = capture_data.TriggerBatch(
        np.array([second_times[-1], second_times[-1]], dtype=np.uint64),
        np.array([0, 1], dtype=np.uint8),
        np.array([1, 0], dtype=np.uint8),
    )
    sink = capture_data.RecordingSink(
        path, "Synthetic replay fixture", "fixture-serial", 32, 24, "synthetic"
    )
    for batch in batches:
        sink.submit("/events", int(batch.t[-1]), batch.encode())
    sink.submit("/triggers", int(triggers.t[-1]), triggers.encode())
    sink.finish()
    return sum(batch.count for batch in batches), triggers.count


def _sha256(path: pathlib.Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def run_worker(*args: str, cwd: pathlib.Path, keep_stdin: bool = True):
    child = subprocess.Popen(
        [PYTHON, "-I", "-B", str(WORKER), *args],
        cwd=cwd,
        stdin=subprocess.PIPE if keep_stdin else subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    return child


def finish_worker(
    child: subprocess.Popen,
    timeout: float = 15,
    reader: WorkerPacketReader | None = None,
):
    assert child.stdout is not None and child.stderr is not None
    if reader is None:
        child.wait(timeout=timeout)
        stdout = child.stdout.read()
        stderr = child.stderr.read()
    else:
        stderr = reader.finish(timeout=timeout)
        stdout = b""
    if child.stdin is not None and not child.stdin.closed:
        child.stdin.close()
    child.stdout.close()
    child.stderr.close()
    return stdout, stderr


class TypedCaptureTests(unittest.TestCase):
    def test_command_reader_decodes_from_a_real_pipe_and_releases_synthetic_source(
        self,
    ):
        input_fd, output_fd = os.pipe()
        reader = capture_worker.CommandReader(input_fd)
        try:
            self.assertTrue(reader.waiting_for_input.wait(5.0))
            packet = capture_protocol.encode_command(
                capture_protocol.Command(capture_protocol.CommandKind.RESUME_PREVIEW)
            )
            self.assertEqual(os.write(output_fd, packet), len(packet))
            message = reader.commands.get(timeout=5.0)
            self.assertIsInstance(message, capture_protocol.Command)
            self.assertEqual(message.kind, capture_protocol.CommandKind.RESUME_PREVIEW)
            self.assertTrue(reader.wait_for_synthetic_release())
        finally:
            reader.close()
            os.close(output_fd)

    def test_stdin_eof_is_published_before_camera_read_wake(self):
        input_fd, output_fd = os.pipe()
        wake_called = threading.Event()
        wake_observations = []
        reader = None

        def wake_camera_read():
            wake_observations.append(
                (reader.commands.get_nowait(), reader.stop_requested.is_set())
            )
            wake_called.set()

        reader = capture_worker.CommandReader(input_fd, wake_camera_read)
        try:
            self.assertTrue(reader.waiting_for_input.wait(timeout=5))
            os.close(output_fd)
            output_fd = None
            self.assertTrue(wake_called.wait(timeout=5))
            reader.thread.join(timeout=5)
            self.assertFalse(reader.thread.is_alive())
            self.assertEqual(wake_observations, [(None, True)])
            self.assertTrue(reader.available.is_set())
        finally:
            reader.close()
            if output_fd is not None:
                os.close(output_fd)

    def test_startup_stdin_eof_is_replayed_when_camera_wake_registers(self):
        input_fd, output_fd = os.pipe()
        reader = capture_worker.CommandReader(input_fd)
        wake_observations = []

        def wake_camera_read():
            wake_observations.append(
                (reader.commands.get_nowait(), reader.stop_requested.is_set())
            )

        try:
            self.assertTrue(reader.waiting_for_input.wait(timeout=5))
            os.close(output_fd)
            output_fd = None
            reader.thread.join(timeout=5)
            self.assertFalse(reader.thread.is_alive())
            self.assertTrue(reader.available.is_set())
            reader.register_wake_camera_read(wake_camera_read)
            self.assertEqual(wake_observations, [(None, True)])
        finally:
            reader.close()
            if output_fd is not None:
                os.close(output_fd)

    def test_stdin_eof_is_preserved_when_control_queue_is_full(self):
        input_fd, output_fd = os.pipe()
        wake_called = threading.Event()
        reader = capture_worker.CommandReader(input_fd, wake_called.set)
        command = capture_protocol.Command(capture_protocol.CommandKind.RESUME_PREVIEW)
        try:
            self.assertTrue(reader.waiting_for_input.wait(timeout=5))
            for _ in range(capture_worker.MAX_QUEUED_CONTROL_MESSAGES):
                reader.commands.put_nowait(command)
            os.close(output_fd)
            output_fd = None
            reader.thread.join(timeout=5)
            self.assertFalse(reader.thread.is_alive())
            self.assertTrue(wake_called.is_set())
            self.assertEqual(
                reader.commands.qsize(),
                capture_worker.MAX_QUEUED_CONTROL_MESSAGES + 1,
            )
            for _ in range(capture_worker.MAX_QUEUED_CONTROL_MESSAGES):
                self.assertEqual(reader.commands.get_nowait(), command)
            self.assertIsNone(reader.commands.get_nowait())
            self.assertTrue(reader.stop_requested.is_set())
            self.assertTrue(reader.available.is_set())
        finally:
            reader.close()
            if output_fd is not None:
                os.close(output_fd)

    def test_synthetic_source_shutdown_wakes_a_blocked_condition_wait(self):
        original_stop = capture_worker.STOP
        capture_worker.STOP = False
        input_fd, output_fd = os.pipe()
        reader = capture_worker.CommandReader(input_fd)
        batches = iter(capture_worker._source_synthetic(reader, 4, 3))
        first, _triggers, _status = next(batches)
        self.assertEqual(first.count, 1024)
        outcome: list[str] = []

        def read_next_batch() -> None:
            try:
                next(batches)
            except StopIteration:
                outcome.append("stopped")

        consumer = threading.Thread(target=read_next_batch)
        try:
            consumer.start()
            self.assertTrue(reader.waiting_for_synthetic_release.wait(5.0))
            reader.wake_shutdown()
            consumer.join(5.0)
            self.assertFalse(consumer.is_alive())
            self.assertEqual(outcome, ["stopped"])
        finally:
            reader.close()
            os.close(output_fd)
            capture_worker.STOP = original_stop

    def test_rerun_status_never_treats_sink_setup_as_viewer_connection(self):
        self.assertEqual(
            capture_worker.RerunWorker._reported_phase("", False),
            VisualizationPhase.VisualizationPhase.Disabled,
        )
        self.assertEqual(
            capture_worker.RerunWorker._reported_phase("", True),
            VisualizationPhase.VisualizationPhase.Connecting,
        )
        self.assertEqual(
            capture_worker.RerunWorker._reported_phase("connection failed", True),
            VisualizationPhase.VisualizationPhase.Failed,
        )

    def test_large_camera_packet_is_split_without_losing_events_or_triggers(self):
        count = capture_data.MAX_BATCH_EVENTS * 2 + 17
        events = np.zeros(
            count, dtype=[("t", "<u8"), ("x", "<u2"), ("y", "<u2"), ("on", "u1")]
        )
        events["t"] = np.arange(count, dtype=np.uint64)
        events["x"] = np.arange(count, dtype=np.uint64) % 1280
        events["y"] = np.arange(count, dtype=np.uint64) % 720
        events["on"] = np.arange(count, dtype=np.uint64) % 2
        triggers = np.zeros(4, dtype=[("t", "<u8"), ("id", "u1"), ("rising", "u1")])
        triggers["t"] = [0, capture_data.MAX_BATCH_EVENTS, count - 1, count + 1]
        triggers["rising"] = [1, 0, 1, 0]
        status = object()
        batches = list(
            capture_worker._camera_batches(
                {"polarity_events": events, "trigger_events": triggers}, status
            )
        )
        for event_batch, trigger_batch, _ in batches:
            self.assertGreater(event_batch.count + trigger_batch.count, 0)
            self.assertLessEqual(
                event_batch.count + trigger_batch.count,
                capture_data.MAX_BATCH_EVENTS,
            )
        self.assertEqual(sum(batch.count for batch, _, _ in batches), count)
        self.assertEqual(sum(batch.count for _, batch, _ in batches), len(triggers))
        for field in ("t", "x", "y", "on"):
            np.testing.assert_array_equal(
                np.concatenate([getattr(batch, field) for batch, _, _ in batches]),
                events[field],
            )
        np.testing.assert_array_equal(
            np.concatenate([batch.t for _, batch, _ in batches]), triggers["t"]
        )
        for batch, _, received_status in batches:
            self.assertIs(received_status, status)
            if batch.count:
                self.assertTrue(np.shares_memory(batch.t, events))
            else:
                self.assertEqual(batch.t.nbytes, 0)
            restored = capture_data.unpack_event_batch(batch.encode())
            np.testing.assert_array_equal(restored[0], batch.t)
        with self.assertRaises(ValueError):
            capture_data.EventBatch(*(events[field] for field in ("t", "x", "y", "on")))

    def test_camera_timeout_retains_typed_empty_batch(self):
        batches = list(capture_worker._camera_batches(None, None))
        self.assertEqual(len(batches), 1)
        self.assertEqual(batches[0][0].count, 0)
        self.assertEqual(batches[0][1].count, 0)

    def test_camera_chunks_reject_timestamp_regression_at_boundary(self):
        count = capture_data.MAX_BATCH_EVENTS + 1
        events = np.zeros(
            count, dtype=[("t", "<u8"), ("x", "<u2"), ("y", "<u2"), ("on", "u1")]
        )
        events["t"] = np.arange(count, dtype=np.uint64)
        events["t"][-1] = 0
        with self.assertRaisesRegex(ValueError, "across chunks"):
            list(capture_worker._camera_batches({"polarity_events": events}, None))

    def test_rate_windows_accumulate_across_packet_boundaries(self):
        rate = capture_data.RateAccumulator()
        for timestamp, polarity in ((100, 1), (200, 0), (300, 1)):
            batch = capture_data.EventBatch(
                np.array([timestamp], dtype=np.uint64),
                np.array([0], dtype=np.uint16),
                np.array([0], dtype=np.uint16),
                np.array([polarity], dtype=np.uint8),
            )
            self.assertEqual(rate.add_events(batch).count, 0)
        for timestamp in (150, 250):
            rate.add_triggers(
                capture_data.TriggerBatch(
                    np.array([timestamp], dtype=np.uint64),
                    np.array([0], dtype=np.uint8),
                    np.array([True]),
                )
            )
        rates = rate.finish()
        scale = 1_000_000 / rate.window_us
        self.assertEqual(rates.total_hz.tolist(), [3 * scale])
        self.assertEqual(rates.on_hz.tolist(), [2 * scale])
        self.assertEqual(rates.off_hz.tolist(), [scale])
        self.assertEqual(rates.trigger_hz.tolist(), [2 * scale])

    def test_metadata_is_native_mcap_with_flatbuffer_attachments(self):
        with tempfile.TemporaryDirectory() as temp:
            path = pathlib.Path(temp) / "metadata.mcap"
            sink = capture_data.RecordingSink(
                path, "Synthetic fixture", "fixture", 4, 3, "synthetic"
            )
            events = capture_data.EventBatch(
                np.array([100], dtype=np.uint64),
                np.array([0], dtype=np.uint16),
                np.array([0], dtype=np.uint16),
                np.array([True]),
            )
            sink.submit("/events", 100, events.encode())
            sink.finish()
            self.assertEqual(sink.bytes_written, path.stat().st_size)
            with path.open("rb") as handle:
                reader = make_reader(handle, validate_crcs=True)
                metadata = {item.name: item.metadata for item in reader.iter_metadata()}
                attachments = list(reader.iter_attachments())
            self.assertEqual(metadata["bench"]["research_trial"], "False")
            self.assertEqual(metadata["bench"]["calibration"], "unknown")
            self.assertEqual(metadata["run_stats"]["events_total"], "1")
            self.assertFalse(any("json" in item for item in metadata.values()))
            self.assertEqual(
                {item.name for item in attachments},
                {"device.pcapmsg", "completion.pcapmsg"},
            )
            for item in attachments:
                self.assertEqual(item.media_type, "application/x-flatbuffers")
                self.assertEqual(len(list(decode_packets(item.data))), 1)

    def test_replay_worker_reaches_eof_with_real_mcap_and_no_output(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            path = root / "replay recording ü with spaces.mcap"
            expected_events, expected_triggers = _record_replay_fixture(path)
            before_hash = _sha256(path)
            before_entries = {item.name for item in root.iterdir()}
            child = run_worker("replay", "--input", str(path), cwd=root)
            reader = WorkerPacketReader(child)
            try:
                reader.wait_for(
                    lambda packet: packet.PayloadType() == Payload.Payload.SessionReady
                )
                _stdout, stderr = finish_worker(child, reader=reader)
            finally:
                stop_worker(child)
            self.assertEqual(child.returncode, 0, stderr.decode(errors="replace"))
            packets = reader.packets
            ready = table(
                next(
                    packet
                    for packet in packets
                    if packet.PayloadType() == Payload.Payload.SessionReady
                ),
                SessionReady.SessionReady,
            )
            self.assertEqual(ready.Source(), Source.Source.Replay)
            device = ready.Device()
            self.assertEqual(
                (
                    text(device.Name()),
                    text(device.Serial()),
                    device.Width(),
                    device.Height(),
                ),
                ("Synthetic replay fixture", "fixture-serial", 32, 24),
            )
            frames = [
                table(packet, Frame.Frame)
                for packet in packets
                if packet.PayloadType() == Payload.Payload.Frame
            ]
            self.assertTrue(
                any(
                    any(frame.Pixels(i) for i in range(frame.PixelsLength()))
                    for frame in frames
                )
            )
            diagnostics = [
                table(packet, Diagnostics.Diagnostics)
                for packet in packets
                if packet.PayloadType() == Payload.Payload.Diagnostics
            ]
            self.assertTrue(
                any(
                    item.Acquisition().TotalEvents() == expected_events
                    for item in diagnostics
                )
            )
            finished = [
                table(packet, SessionFinished.SessionFinished)
                for packet in packets
                if packet.PayloadType() == Payload.Payload.SessionFinished
            ]
            self.assertEqual(len(finished), 1)
            self.assertEqual(finished[0].TotalEvents(), expected_events)
            self.assertIsNone(finished[0].Error())
            self.assertEqual(
                mcap_record_counts(path), (expected_events, expected_triggers)
            )
            self.assertFalse(
                any(
                    packet.PayloadType() == Payload.Payload.SessionError
                    for packet in packets
                )
            )
            self.assertEqual(_sha256(path), before_hash)
            self.assertEqual({item.name for item in root.iterdir()}, before_entries)

    def test_replay_streams_sensor_time_gap_without_wallclock_pacing(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            path = root / "streamed replay ü.mcap"
            expected_events, _expected_triggers = _record_replay_fixture(path, gap=True)
            before_hash = _sha256(path)
            before_entries = {item.name for item in root.iterdir()}
            child = run_worker("replay", "--input", str(path), cwd=root)
            reader = WorkerPacketReader(child)
            try:
                reader.wait_for(
                    lambda packet: (
                        packet.PayloadType() == Payload.Payload.SessionFinished
                    )
                )
                _stdout, stderr = finish_worker(child, reader=reader)
            finally:
                stop_worker(child)
            self.assertEqual(child.returncode, 0, stderr.decode(errors="replace"))
            packets = reader.packets
            frame_clocks = [
                table(packet, Frame.Frame).SensorClockUs()
                for packet in packets
                if packet.PayloadType() == Payload.Payload.Frame
            ]
            self.assertIn(10_000_110, frame_clocks)
            acquisition_clocks = [
                table(packet, Diagnostics.Diagnostics).Acquisition().SensorClockUs()
                for packet in packets
                if packet.PayloadType() == Payload.Payload.Diagnostics
            ]
            self.assertIn(110, acquisition_clocks)
            self.assertIn(10_000_110, acquisition_clocks)
            finished = [
                table(packet, SessionFinished.SessionFinished)
                for packet in packets
                if packet.PayloadType() == Payload.Payload.SessionFinished
            ]
            self.assertEqual(len(finished), 1)
            self.assertEqual(finished[0].TotalEvents(), expected_events)
            self.assertIsNone(finished[0].Error())
            self.assertEqual(_sha256(path), before_hash)
            self.assertEqual({item.name for item in root.iterdir()}, before_entries)

    def test_malformed_replay_reports_error_completion_without_writes(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            path = root / "broken recording ü.mcap"
            path.write_bytes(b"not an MCAP")
            before_hash = _sha256(path)
            before_entries = {item.name for item in root.iterdir()}
            child = run_worker("replay", "--input", str(path), cwd=root)
            reader = WorkerPacketReader(child)
            try:
                reader.wait_for(
                    lambda packet: packet.PayloadType() == Payload.Payload.SessionError
                )
                finish_worker(child, reader=reader)
            finally:
                stop_worker(child)
            self.assertEqual(child.returncode, 2)
            packets = reader.packets
            error_packet = next(
                packet
                for packet in packets
                if packet.PayloadType() == Payload.Payload.SessionError
            )
            error = table(error_packet, SessionError.SessionError)
            self.assertEqual(text(error.Category()), "acquisition")
            self.assertIn("MCAP", text(error.Message()))
            finished = [
                table(packet, SessionFinished.SessionFinished)
                for packet in packets
                if packet.PayloadType() == Payload.Payload.SessionFinished
            ]
            self.assertEqual(len(finished), 1)
            self.assertEqual(finished[0].TotalEvents(), 0)
            self.assertIn("MCAP", text(finished[0].Error()))
            self.assertFalse(
                any(
                    packet.PayloadType() == Payload.Payload.SessionReady
                    for packet in packets
                )
            )
            self.assertEqual(_sha256(path), before_hash)
            self.assertEqual({item.name for item in root.iterdir()}, before_entries)

    def test_flatbuffer_command_roundtrip_and_reject_malformed(self):
        command = capture_protocol.Command(
            capture_protocol.CommandKind.START_RECORDING, "/capture/sample.mcap", 20
        )
        packet = capture_protocol.encode_command(command)
        self.assertEqual(capture_protocol.decode_command(packet), command)
        with self.assertRaises(ValueError):
            capture_protocol.decode_command(packet[:-1])
        with self.assertRaises(ValueError):
            capture_protocol.read_packet(io.BytesIO(b"\x10\x00"))
        with self.assertRaises(ValueError):
            capture_protocol.read_packet(io.BytesIO(struct.pack("<I", 8) + b"PC"))

    def test_vectorized_event_trigger_and_rate_layouts_match_evs_io(self):
        events = capture_data.EventBatch(
            np.array([100, 101, 102], dtype=np.uint64),
            np.array([1, 2, 3], dtype=np.uint16),
            np.array([4, 5, 6], dtype=np.uint16),
            np.array([1, 0, 1], dtype=np.uint8),
        )
        encoded = events.encode()
        self.assertEqual(encoded[:4], b"EVB1")
        self.assertEqual(struct.unpack_from("<IQ", encoded, 4), (3, 100))
        t, x, y, on = capture_data.unpack_event_batch(encoded)
        np.testing.assert_array_equal(t, events.t)
        np.testing.assert_array_equal(x, events.x)
        np.testing.assert_array_equal(y, events.y)
        np.testing.assert_array_equal(on, events.on.astype(bool))
        trigger = capture_data.TriggerBatch(
            np.array([110, 120], dtype=np.uint64),
            np.array([0, 1], dtype=np.uint8),
            np.array([1, 0], dtype=np.uint8),
        )
        self.assertEqual(
            capture_data.unpack_trigger_batch(trigger.encode())[0].tolist(), [110, 120]
        )
        rate = capture_data.RateAccumulator()
        events = capture_data.EventBatch(
            np.array([100, 5100, 10_100], dtype=np.uint64),
            np.array([1, 1, 1], dtype=np.uint16),
            np.array([1, 1, 1], dtype=np.uint16),
            np.array([1, 0, 1], dtype=np.uint8),
        )
        first = rate.add_events(events)
        final = rate.finish()
        samples = capture_data.RateBatch(
            np.concatenate((first.center_us, final.center_us)),
            np.concatenate((first.total_hz, final.total_hz)),
            np.concatenate((first.on_hz, final.on_hz)),
            np.concatenate((first.off_hz, final.off_hz)),
            np.concatenate((first.trigger_hz, final.trigger_hz)),
        )
        self.assertEqual(samples.center_us.tolist(), [5_000, 15_000])
        self.assertEqual(samples.total_hz.tolist(), [200.0, 100.0])
        self.assertEqual(samples.on_hz.tolist(), [100.0, 100.0])
        self.assertEqual(samples.off_hz.tolist(), [100.0, 0.0])
        self.assertEqual(samples.encode()[:4], b"RTE1")

    def test_preview_only_has_binary_frames_and_no_capture_file(self):
        with tempfile.TemporaryDirectory(dir=pathlib.Path(__file__).parents[1]) as temp:
            root = pathlib.Path(temp)
            child = run_worker("synthetic", cwd=root)
            reader = WorkerPacketReader(child)
            reader.wait_for(
                lambda packet: packet.PayloadType() == Payload.Payload.SessionReady
            )
            send_command(child, capture_protocol.CommandKind.RESUME_PREVIEW)
            reader.wait_for(
                lambda packet: packet.PayloadType() == Payload.Payload.Frame
            )
            send_command(child, capture_protocol.CommandKind.SHUTDOWN)
            close_command_stream(child)
            reader.wait_for(
                lambda packet: packet.PayloadType() == Payload.Payload.SessionFinished
            )
            _stdout, stderr = finish_worker(child, reader=reader)
            self.assertEqual(child.returncode, 0, stderr.decode(errors="replace"))
            self.assertEqual(list(root.glob("*.mcap")), [])
            packets = reader.packets
            kinds = [packet.PayloadType() for packet in packets]
            self.assertIn(Payload.Payload.SessionReady, kinds)
            self.assertIn(Payload.Payload.Frame, kinds)
            self.assertIn(Payload.Payload.Diagnostics, kinds)
            frames = [
                table(packet, Frame.Frame)
                for packet in packets
                if packet.PayloadType() == Payload.Payload.Frame
            ]
            self.assertGreater(len(frames), 0)
            self.assertTrue(
                any(
                    any(frame.Pixels(i) for i in range(frame.PixelsLength()))
                    for frame in frames
                )
            )
            diagnostics = [
                table(packet, Diagnostics.Diagnostics)
                for packet in packets
                if packet.PayloadType() == Payload.Payload.Diagnostics
            ]
            self.assertTrue(
                any(item.Acquisition().TotalEvents() > 0 for item in diagnostics)
            )
            self.assertTrue(
                any(item.Acquisition().TotalRateHz() > 0 for item in diagnostics)
            )

    def test_mcap_is_independently_readable_and_preserves_stream_events(self):
        with tempfile.TemporaryDirectory(dir=pathlib.Path(__file__).parents[1]) as temp:
            root = pathlib.Path(temp)
            output = root / "bench.mcap"
            child = run_worker("synthetic", "--output", str(output), cwd=root)
            reader = WorkerPacketReader(child)
            reader.wait_for(
                lambda packet: packet.PayloadType() == Payload.Payload.SessionReady
            )
            send_command(child, capture_protocol.CommandKind.RESUME_PREVIEW)
            reader.wait_for(
                lambda packet: (
                    packet.PayloadType() == Payload.Payload.Diagnostics
                    and table(packet, Diagnostics.Diagnostics)
                    .Acquisition()
                    .TotalEvents()
                    > 0
                )
            )
            send_command(child, capture_protocol.CommandKind.SHUTDOWN)
            close_command_stream(child)
            reader.wait_for(
                lambda packet: packet.PayloadType() == Payload.Payload.SessionFinished
            )
            _stdout, stderr = finish_worker(child, reader=reader)
            self.assertEqual(child.returncode, 0, stderr.decode(errors="replace"))
            packets = reader.packets
            records = [
                table(packet, Diagnostics.Diagnostics).Recording()
                for packet in packets
                if packet.PayloadType() == Payload.Payload.Diagnostics
            ]
            self.assertTrue(
                any(
                    record.Phase() == RecordingPhase.RecordingPhase.Completed
                    and record.Finalized()
                    for record in records
                ),
                [(record.Phase(), record.Finalized()) for record in records],
            )
            events = []
            topics = set()
            with output.open("rb") as handle:
                reader = make_reader(handle, validate_crcs=True)
                summary = reader.get_summary()
                self.assertIsNotNone(summary)
                channels = {channel.topic for channel in summary.channels.values()}
                for _schema, channel, message in reader.iter_messages(
                    log_time_order=False
                ):
                    topics.add(channel.topic)
                    if channel.topic == "/events":
                        events.append(capture_data.unpack_event_batch(message.data)[0])
                    if channel.topic == "/dsp/rates":
                        self.assertEqual(message.data[:4], b"RTE1")
            self.assertEqual(
                channels, {"/events", "/triggers", "/dsp/rates", "/dsp/frames"}
            )
            self.assertIn("/dsp/rates", topics)
            combined = np.concatenate(events)
            self.assertGreater(len(combined), 0)
            self.assertEqual(int(combined[0]), 0)
            finished = [
                packet
                for packet in packets
                if packet.PayloadType() == Payload.Payload.SessionFinished
            ]
            self.assertEqual(len(finished), 1)
            expected_events = table(
                finished[0], SessionFinished.SessionFinished
            ).TotalEvents()
            self.assertEqual(len(combined), expected_events)
            self.assertGreater(int(combined[-1]), 1023)

    def test_start_stop_recording_does_not_restart_synthetic_stream(self):
        with tempfile.TemporaryDirectory(dir=pathlib.Path(__file__).parents[1]) as temp:
            root = pathlib.Path(temp)
            first, second = root / "first.mcap", root / "second.mcap"
            child = run_worker("synthetic", cwd=root)
            self.addCleanup(stop_worker, child)
            reader = WorkerPacketReader(child)
            ready_packet = reader.wait_for(
                lambda packet: packet.PayloadType() == Payload.Payload.SessionReady
            )
            ready = table(ready_packet, SessionReady.SessionReady)
            self.assertEqual(ready.Source(), Source.Source.Synthetic)

            send_command(child, capture_protocol.CommandKind.START_RECORDING, first)
            wait_recording(
                reader,
                first,
                lambda record: (
                    record.Phase() == RecordingPhase.RecordingPhase.Recording
                ),
            )
            source_events_before_first = max(
                (
                    table(packet, Diagnostics.Diagnostics).Acquisition().TotalEvents()
                    for packet in reader.packets
                    if packet.PayloadType() == Payload.Payload.Diagnostics
                ),
                default=0,
            )
            send_command(child, capture_protocol.CommandKind.RESUME_PREVIEW)
            wait_for_recording_source_progress(
                reader, first, source_events_before_first
            )
            send_command(child, capture_protocol.CommandKind.RESUME_PREVIEW)
            first_progress = wait_recording(
                reader, first, lambda record: record.EventsWritten() > 0
            )
            self.assertGreater(first_progress.EventsWritten(), 0)
            first_frame_before_stop = max(
                (
                    sequence
                    for packet in reader.packets
                    if (sequence := frame_sequence(packet)) is not None
                ),
                default=0,
            )
            send_command(child, capture_protocol.CommandKind.STOP_RECORDING)
            first_completed = wait_recording(
                reader,
                first,
                lambda record: (
                    record.Phase() == RecordingPhase.RecordingPhase.Completed
                    and record.Finalized()
                ),
            )
            reader.wait_for(
                lambda packet: (
                    (sequence := frame_sequence(packet)) is not None
                    and sequence > first_frame_before_stop
                )
            )

            send_command(child, capture_protocol.CommandKind.START_RECORDING, second)
            wait_recording(
                reader,
                second,
                lambda record: (
                    record.Phase() == RecordingPhase.RecordingPhase.Recording
                ),
            )
            source_events_before_second = max(
                (
                    table(packet, Diagnostics.Diagnostics).Acquisition().TotalEvents()
                    for packet in reader.packets
                    if packet.PayloadType() == Payload.Payload.Diagnostics
                ),
                default=0,
            )
            send_command(child, capture_protocol.CommandKind.RESUME_PREVIEW)
            wait_for_recording_source_progress(
                reader, second, source_events_before_second
            )
            send_command(child, capture_protocol.CommandKind.RESUME_PREVIEW)
            try:
                second_progress = wait_recording(
                    reader, second, lambda record: record.EventsWritten() > 0
                )
            except TimeoutError as error:
                records = [
                    (
                        record.Phase(),
                        record.EventsWritten(),
                        text(record.Error()),
                    )
                    for packet in reader.packets
                    if (record := recording_diagnostics(packet, second)) is not None
                ]
                self.fail(f"{error}; second recording diagnostics={records}")
            self.assertGreater(second_progress.EventsWritten(), 0)
            second_frame_before_stop = max(
                (
                    sequence
                    for packet in reader.packets
                    if (sequence := frame_sequence(packet)) is not None
                ),
                default=0,
            )
            send_command(child, capture_protocol.CommandKind.STOP_RECORDING)
            second_completed = wait_recording(
                reader,
                second,
                lambda record: (
                    record.Phase() == RecordingPhase.RecordingPhase.Completed
                    and record.Finalized()
                ),
            )
            reader.wait_for(
                lambda packet: (
                    (sequence := frame_sequence(packet)) is not None
                    and sequence > second_frame_before_stop
                )
            )

            send_command(child, capture_protocol.CommandKind.SHUTDOWN)
            close_command_stream(child)
            reader.wait_for(
                lambda packet: packet.PayloadType() == Payload.Payload.SessionFinished
            )
            _stdout, stderr = finish_worker(child, reader=reader)
            self.assertEqual(child.returncode, 0, stderr.decode(errors="replace"))
            ready_packets = [
                packet
                for packet in reader.packets
                if packet.PayloadType() == Payload.Payload.SessionReady
            ]
            self.assertEqual(len(ready_packets), 1)
            self.assertEqual(
                table(ready_packets[0], SessionReady.SessionReady).Source(),
                Source.Source.Synthetic,
            )

            recorded_sensor_times = []
            for path, completed in (
                (first, first_completed),
                (second, second_completed),
            ):
                self.assertTrue(path.is_file())
                events, triggers = mcap_record_counts(path)
                self.assertGreater(events, 0)
                self.assertEqual(completed.EventsWritten(), events)
                self.assertEqual(completed.TriggersWritten(), triggers)
                self.assertEqual(completed.BytesWritten(), path.stat().st_size)
                self.assertEqual(completed.QueueBytes(), 0)
                self.assertTrue(completed.Finalized())
                sensor_times = mcap_event_times(path)
                self.assertEqual(sensor_times.size, events)
                self.assertTrue(np.all(np.diff(sensor_times) > 0))
                recorded_sensor_times.append(sensor_times)
            self.assertGreater(
                recorded_sensor_times[1][0], recorded_sensor_times[0][-1]
            )

    def test_failed_mcap_directory_sync_reports_failure_and_keeps_preview_live(self):
        with tempfile.TemporaryDirectory(dir=pathlib.Path(__file__).parents[1]) as temp:
            root = pathlib.Path(temp)
            recording_directory = root / "recording"
            recording_directory.mkdir()
            relocated_directory = root / "relocated"
            output = recording_directory / "failed.mcap"
            child = run_worker("synthetic", cwd=root)
            self.addCleanup(stop_worker, child)
            reader = WorkerPacketReader(child)

            send_command(child, capture_protocol.CommandKind.START_RECORDING, output)
            wait_recording(
                reader,
                output,
                lambda record: (
                    record.Phase() == RecordingPhase.RecordingPhase.Recording
                ),
            )
            source_events_before_recording = max(
                (
                    table(packet, Diagnostics.Diagnostics).Acquisition().TotalEvents()
                    for packet in reader.packets
                    if packet.PayloadType() == Payload.Payload.Diagnostics
                ),
                default=0,
            )
            send_command(child, capture_protocol.CommandKind.RESUME_PREVIEW)
            wait_for_recording_source_progress(
                reader, output, source_events_before_recording
            )
            self.assertTrue(output.is_file())
            frame_before_failure = max(
                (
                    sequence
                    for packet in reader.packets
                    if (sequence := frame_sequence(packet)) is not None
                ),
                default=0,
            )

            recording_directory.rename(relocated_directory)
            recording_directory.symlink_to(
                root / "missing-directory", target_is_directory=True
            )
            relocated_output = relocated_directory / output.name
            send_command(child, capture_protocol.CommandKind.STOP_RECORDING)
            failure_packet = reader.wait_for(
                lambda packet: (
                    (record := recording_diagnostics(packet, output)) is not None
                    and record.Phase() == RecordingPhase.RecordingPhase.Failed
                    and not record.Finalized()
                )
            )
            send_command(child, capture_protocol.CommandKind.RESUME_PREVIEW)
            reader.wait_for(
                lambda packet: (
                    (sequence := frame_sequence(packet)) is not None
                    and sequence > frame_before_failure
                )
            )

            send_command(child, capture_protocol.CommandKind.SHUTDOWN)
            close_command_stream(child)
            finished_packet = reader.wait_for(
                lambda packet: packet.PayloadType() == Payload.Payload.SessionFinished
            )
            _stdout, stderr = finish_worker(child, reader=reader)
            self.assertEqual(child.returncode, 3, stderr.decode(errors="replace"))
            self.assertTrue(recording_directory.is_symlink())
            self.assertTrue(relocated_output.is_file())

            failed_records = [
                recording_diagnostics(packet, output) for packet in reader.packets
            ]
            failed_records = [
                record
                for record in failed_records
                if record is not None
                and record.Phase() == RecordingPhase.RecordingPhase.Failed
            ]
            self.assertGreaterEqual(len(failed_records), 1)
            failed = failed_records[-1]
            self.assertFalse(failed.Finalized())
            self.assertGreater(failed.EventsWritten(), 0)
            self.assertEqual(failed.QueueBytes(), 0)
            self.assertIn("No such file or directory", text(failed.Error()))
            events, triggers = mcap_record_counts(relocated_output)
            self.assertEqual(failed.EventsWritten(), events)
            self.assertEqual(failed.TriggersWritten(), triggers)
            self.assertEqual(failed.BytesWritten(), relocated_output.stat().st_size)

            packets = reader.packets
            error_packets = [
                packet
                for packet in packets
                if packet.PayloadType() == Payload.Payload.SessionError
            ]
            record_errors = [
                table(packet, SessionError.SessionError)
                for packet in error_packets
                if text(table(packet, SessionError.SessionError).Category())
                == "recording"
            ]
            self.assertTrue(record_errors)
            failure_index = packets.index(failure_packet)
            error_index = next(
                index
                for index, packet in enumerate(packets)
                if packet.PayloadType() == Payload.Payload.SessionError
                and text(table(packet, SessionError.SessionError).Category())
                == "recording"
            )
            finished_index = packets.index(finished_packet)
            self.assertLess(error_index, failure_index)
            self.assertLess(failure_index, finished_index)
            post_failure_records = [
                record
                for packet in packets[failure_index:finished_index]
                if (record := recording_diagnostics(packet, output)) is not None
            ]
            self.assertTrue(post_failure_records)
            self.assertTrue(
                all(
                    record.Phase() == RecordingPhase.RecordingPhase.Failed
                    and not record.Finalized()
                    for record in post_failure_records
                )
            )
            self.assertIn(
                "No such file or directory",
                text(table(finished_packet, SessionFinished.SessionFinished).Error()),
            )

    def test_existing_output_is_never_overwritten(self):
        with tempfile.TemporaryDirectory(dir=pathlib.Path(__file__).parents[1]) as temp:
            root = pathlib.Path(temp)
            path = root / "existing.mcap"
            original = b"existing recording"
            path.write_bytes(original)
            child = run_worker(
                "synthetic", "--output", str(path), cwd=root, keep_stdin=False
            )
            stdout, stderr = finish_worker(child)
            self.assertNotEqual(child.returncode, 0)
            self.assertEqual(path.read_bytes(), original)
            self.assertIn(
                Payload.Payload.SessionError,
                [packet.PayloadType() for packet in decode_packets(stdout)],
            )

    def test_rerun_writes_sampled_sensor_data_and_reads_back_dashboard_without_viewer(
        self,
    ):
        with tempfile.TemporaryDirectory(dir=pathlib.Path(__file__).parents[1]) as temp:
            output = pathlib.Path(temp) / "derived.rrd"
            worker = capture_worker.RerunWorker(output, 4, 4, spawn=False)
            with worker._condition:
                worker._condition.wait_for(
                    lambda: worker._ready or worker.error, timeout=15.0
                )
            self.assertTrue(
                worker._ready, worker.error or "Rerun worker did not initialize"
            )
            self.assertFalse(worker.live_requested)
            self.assertEqual(worker.file_status, capture_worker.RerunFileStatus.READY)
            self.assertEqual(
                worker.snapshot().phase, VisualizationPhase.VisualizationPhase.Disabled
            )
            events = capture_data.EventBatch(
                np.array([10, 20, 30, 40], dtype=np.uint64),
                np.array([0, 1, 2, 3], dtype=np.uint16),
                np.array([0, 1, 2, 3], dtype=np.uint16),
                np.array([1, 0, 1, 0], dtype=np.uint8),
            )
            triggers = capture_data.TriggerBatch(
                np.array([25], dtype=np.uint64),
                np.array([2], dtype=np.uint8),
                np.array([1], dtype=np.uint8),
            )
            acquisition = capture_protocol.AcquisitionState(
                sensor_clock_us=40,
                total_events=4,
                total_rate_hz=1000.0,
                positive_rate_hz=500.0,
                negative_rate_hz=500.0,
                backlog=1,
                dropped_packets=0,
                dropped_packets_available=True,
                delivery_latency_ms=2.5,
                driver_status_available=True,
            )
            rates = capture_data.RateBatch(
                np.array([5_000, 15_000], dtype=np.uint64),
                np.array([100.0, 200.0], dtype=np.float32),
                np.array([50.0, 100.0], dtype=np.float32),
                np.array([50.0, 100.0], dtype=np.float32),
                np.array([0.0, 100.0], dtype=np.float32),
            )
            worker.submit(events, triggers, acquisition, rates)
            worker.close()
            self.assertFalse(worker.error, worker.error)
            self.assertEqual(worker.sampled_events, 4)
            self.assertTrue(output.is_file())
            self.assertGreater(output.stat().st_size, 0)
            verify = subprocess.run(
                [str(RERUN_CLI), "rrd", "verify", str(output)],
                capture_output=True,
                text=True,
                timeout=20,
            )
            self.assertEqual(verify.returncode, 0, verify.stdout + verify.stderr)
            readback = subprocess.run(
                [str(RERUN_CLI), "rrd", "print", "-vv", str(output)],
                capture_output=True,
                text=True,
                timeout=20,
            )
            self.assertEqual(readback.returncode, 0, readback.stdout + readback.stderr)
            for entity in (
                "events/activity",
                "events/age",
                "events/xy_time",
                "signals/rates/total_hz",
                "signals/rates/on_hz",
                "signals/rates/off_hz",
                "signals/rates/rising_trigger_hz",
                "triggers/edges/rising",
                "triggers/markers",
                "health/packets/backlog",
                "health/latency/delivery_ms",
                "health/visualization/coalesced_events",
                "health/visualization/aggregated_events",
                "health/visualization/queue_bytes",
                "health/visualization/queue_high_water_bytes",
                "health/visualization/max_update_hz",
                "health/visualization/derived_recording_bytes",
                "health/visualization/xyt_slab_clipped",
            ):
                self.assertIn(entity, readback.stdout)
            self.assertIn("Blueprint", readback.stdout)
            import rerun as rr

            blueprint = worker._blueprint(rr)
            self.assertIsInstance(blueprint.root_container, rr.blueprint.Vertical)
            self.assertEqual(len(blueprint.root_container.contents), 4)
            self.assertNotIn("Tabs", readback.stdout)
            self.assertEqual(worker.rrd_final_bytes, output.stat().st_size)
            print(
                f"rrd_readback_bytes={output.stat().st_size} checked_entities=18 root_views=4 composite=True"
            )

    def test_rerun_worker_releases_large_backing_owner_after_processing(self):
        base = np.zeros(
            200_000, dtype=[("t", "<u8"), ("x", "<u2"), ("y", "<u2"), ("on", "u1")]
        )
        base["t"] = np.arange(len(base), dtype=np.uint64)
        view = base[33_334:]
        events = capture_data.EventBatch(view["t"], view["x"], view["y"], view["on"])
        triggers = capture_data.TriggerBatch(
            np.empty(0, dtype=np.uint64),
            np.empty(0, dtype=np.uint8),
            np.empty(0, dtype=np.uint8),
        )
        with tempfile.TemporaryDirectory(dir=pathlib.Path(__file__).parents[1]) as temp:
            output = pathlib.Path(temp) / "owner-transition.rrd"
            worker = capture_worker.RerunWorker(output, 4, 3, spawn=False)
            with worker._condition:
                worker._condition.wait_for(
                    lambda: worker._ready or worker.error, timeout=15.0
                )
            self.assertTrue(
                worker._ready, worker.error or "Rerun worker did not initialize"
            )
            acquisition = capture_protocol.AcquisitionState(
                sensor_clock_us=int(view["t"][-1])
            )
            worker.submit(events, triggers, acquisition)
            worker.close()
            self.assertFalse(worker.error, worker.error)
            self.assertEqual(worker._processing_event_bytes, 0)
            self.assertEqual(worker._visualization.history_events, len(view))
            retained = worker._visualization._history[0]
            self.assertEqual(retained.nbytes, len(view) * retained.dtype.itemsize)
            self.assertIsNone(retained.base)
            self.assertFalse(np.shares_memory(retained, base))
            self.assertEqual(
                worker._representation_bytes,
                worker._visualization.render(int(view["t"][-1])).memory_bytes,
            )
            self.assertEqual(worker.rrd_final_bytes, output.stat().st_size)
            verify = subprocess.run(
                [str(RERUN_CLI), "rrd", "verify", str(output)],
                capture_output=True,
                text=True,
                timeout=20,
            )
            self.assertEqual(verify.returncode, 0, verify.stdout + verify.stderr)

    def test_rerun_long_burst_idle_bounds_history_queue_updates_rss_and_shutdown(self):
        from test_rerun_recording_limit import run_byte_driven_recording_limit

        metrics = run_byte_driven_recording_limit(self)
        metrics_text = repr(metrics)
        self.assertFalse(metrics["worker_error"], metrics_text)
        self.assertFalse(metrics["close_error"], metrics_text)
        self.assertFalse(metrics["worker_thread_alive_after_close"], metrics_text)
        self.assertLess(metrics["shutdown_seconds"], 10.0, metrics_text)
        self.assertGreaterEqual(metrics["frame_updates"], 100, metrics_text)
        self.assertGreater(
            metrics["observed_update_hz_from_frame_acknowledgements"], 0.0
        )
        self.assertGreater(metrics["coalesced_batches"], 0, metrics_text)
        self.assertGreater(metrics["coalesced_events"], 0, metrics_text)
        self.assertEqual(
            metrics["consumed_events"],
            metrics["submitted_events"] - metrics["coalesced_events"],
            metrics_text,
        )
        self.assertLessEqual(
            metrics["max_queue_bytes"],
            metrics["max_representation_bytes"]
            + 2 * capture_worker.MAX_BATCH_EVENTS * 13
            + capture_worker.MAX_PENDING_RATE_SAMPLES * 28
            + capture_worker.MAX_PENDING_TRIGGER_EVENTS * 10,
            metrics_text,
        )
        self.assertLessEqual(
            metrics["max_representation_bytes"], 192 * 1024 * 1024, metrics_text
        )
        self.assertGreaterEqual(
            metrics["file_bytes_high_water"],
            capture_worker.DERIVED_RRD_STOP_THRESHOLD_BYTES,
            metrics_text,
        )
        self.assertTrue(metrics["stop_requested"], metrics_text)
        self.assertEqual(metrics["stop_reason"], "size_threshold", metrics_text)
        self.assertIsNotNone(metrics["final_stat_bytes"], metrics_text)
        self.assertEqual(
            metrics["worker_reported_final_bytes"],
            metrics["final_stat_bytes"],
            metrics_text,
        )
        self.assertEqual(
            metrics["worker_reported_threshold_overshoot_bytes"],
            max(
                0,
                metrics["final_stat_bytes"] - metrics["threshold_bytes"],
            ),
            metrics_text,
        )
        self.assertEqual(
            pathlib.Path(str(metrics["rrd_path"])).stat().st_size,
            metrics["final_stat_bytes"],
            metrics_text,
        )
        self.assertIsNotNone(metrics["rss_sample_range_bytes"], metrics_text)
        self.assertLess(
            metrics["rss_sample_range_bytes"], 128 * 1024 * 1024, metrics_text
        )
        self.assertLess(
            metrics["process_peak_rss_bytes"], 512 * 1024 * 1024, metrics_text
        )
        self.assertEqual(metrics["idle_updates_after_work"], 0, metrics_text)
        self.assertGreater(metrics["worker_cpu_seconds"], 0.0, metrics_text)
        self.assertEqual(metrics["rrd_verify_returncode"], 0, metrics_text)

    def test_preview_accumulator_is_bounded_and_keeps_window_across_batches(self):
        pipeline = capture_worker.PreviewWorker
        module_spec = __import__(
            "importlib.util", fromlist=["spec_from_file_location"]
        ).spec_from_file_location(
            "event_pipeline_test", WORKER.with_name("event_pipeline.py")
        )
        module = __import__("importlib.util", fromlist=["module_from_spec"])
        spec = module.module_from_spec(module_spec)
        sys.modules[module_spec.name] = spec
        module_spec.loader.exec_module(spec)
        accumulator = spec.EventPipeline(4, 4, 100)
        accumulator.update(np.array([1]), np.array([0]), np.array([0]), np.array([1]))
        accumulator.update(np.array([2]), np.array([3]), np.array([3]), np.array([0]))
        pixels = np.frombuffer(accumulator.frame().pixels, dtype=np.uint8).reshape(4, 4)
        self.assertEqual((int(pixels[0, 0]), int(pixels[3, 3])), (1, 2))
        self.assertLessEqual(
            accumulator._positive.nbytes + accumulator._negative.nbytes, 4 * 4 * 10 * 8
        )
        self.assertTrue(callable(pipeline))


if __name__ == "__main__":
    unittest.main()
