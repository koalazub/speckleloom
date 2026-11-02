from __future__ import annotations

import hashlib
import os
import pathlib
import subprocess
import sys
import tempfile
import threading
import unittest
from collections.abc import Iterator
from time import perf_counter_ns

import numpy as np

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent / "fbgen"))

from mcap.reader import make_reader

import capture_data
import capture_protocol
import capture_worker
import replay_analysis_runtime
import replay_navigation
from Capture.Wire import (
    Diagnostics,
    Frame,
    Payload,
    SessionError,
    SessionReady,
    Source,
)
from Capture.Wire import (
    ReplayAnalysisProgressEvent as FbReplayAnalysisProgressEvent,
)
from Capture.Wire import (
    ReplayAnalysisReady as FbReplayAnalysisReady,
)
from Capture.Wire import (
    ReplayAnalysisResult as FbReplayAnalysisResult,
)
from event_filters import PolarityFilter, TemporalRangeFilter
from replay_analysis_protocol import (
    ClipExportMode,
    ReplayAnalysisRequest,
    ReplayAnalysisResult,
    ReplayExportCancelRequest,
    ReplayOperation,
    ReplayOperationKind,
    ReplayOutcomeKind,
    decode_replay_analysis_message,
    encode_replay_analysis_request,
    encode_replay_export_cancel_request,
)
from replay_navigation import IndexedMcapReader, ReplayNavigationController
from test_capture_replay import _raw_fingerprints
from test_capture_worker import WorkerPacketReader, table

WORKER = pathlib.Path(__file__).with_name("capture_worker.py")


class ReplayAnalysisRuntimeTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary_directory = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self.temporary_directory.name)
        self.source = self.root / "recording-sink replay fixture.mcap"
        self.expected_on_events = self._write_recording(self.source, 24, 4)
        self.source_hash = self._hash(self.source)

    def tearDown(self) -> None:
        self.temporary_directory.cleanup()

    @staticmethod
    def _hash(path: pathlib.Path) -> str:
        digest = hashlib.sha256()
        with path.open("rb") as stream:
            for block in iter(lambda: stream.read(64 * 1024), b""):
                digest.update(block)
        return digest.hexdigest()

    @staticmethod
    def _write_recording(path: pathlib.Path, event_count: int, batch_size: int) -> int:
        width = 16
        height = 8
        start = 1_000_000
        indices = np.arange(event_count, dtype=np.uint64)
        timestamps = start + indices * 10
        x = (indices % width).astype(np.uint16)
        y = ((indices // width) % height).astype(np.uint16)
        on = indices % 2 == 0
        sink = capture_data.RecordingSink(
            path,
            "Replay analysis fixture",
            "replay-analysis-fixture",
            width,
            height,
            "synthetic",
        )
        for offset in range(0, event_count, batch_size):
            stop = min(offset + batch_size, event_count)
            events = capture_data.EventBatch(
                timestamps[offset:stop], x[offset:stop], y[offset:stop], on[offset:stop]
            )
            sink.submit("/events", int(events.t[-1]), events.encode())
            trigger_time = int(events.t[0]) + 5
            trigger = capture_data.TriggerBatch(
                np.array([trigger_time], dtype=np.uint64),
                np.array([offset // batch_size % 4], dtype=np.uint8),
                np.array([offset // batch_size % 2 == 0], dtype=np.bool_),
            )
            sink.submit("/triggers", trigger_time, trigger.encode())
        sink.finish()
        return int(np.count_nonzero(on))

    def _spawn(
        self,
        mode: str,
        *,
        input_path: pathlib.Path | None = None,
        output_path: pathlib.Path | None = None,
        accumulation_ms: int | None = None,
    ):
        arguments = [str(sys.executable), str(WORKER), mode]
        if input_path is not None:
            arguments.extend(["--input", str(input_path)])
        if output_path is not None:
            arguments.extend(["--output", str(output_path)])
        if accumulation_ms is not None:
            arguments.extend(["--accumulation-ms", str(accumulation_ms)])
        if mode == "replay":
            arguments.append("--replay-analysis")
        child = subprocess.Popen(
            arguments,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            bufsize=0,
        )
        return child, WorkerPacketReader(child)

    @staticmethod
    def _send(child: subprocess.Popen, packet: bytes) -> None:
        if child.stdin is None or child.stdin.closed:
            raise AssertionError("worker control pipe is not open")
        child.stdin.write(packet)
        child.stdin.flush()

    @staticmethod
    def _raw_for(reader: WorkerPacketReader, envelope) -> bytes:
        index = next(
            index for index, packet in enumerate(reader.packets) if packet is envelope
        )
        return reader.raw_packets[index]

    def _wait_replay_message(self, reader: WorkerPacketReader, predicate):
        try:
            envelope = reader.wait_for(predicate)
        except TimeoutError as error:
            messages = [
                decode_replay_analysis_message(raw)
                for packet, raw in zip(reader.packets, reader.raw_packets, strict=True)
                if packet.PayloadType()
                in (
                    Payload.Payload.ReplayAnalysisProgressEvent,
                    Payload.Payload.ReplayAnalysisResult,
                )
            ]
            raise AssertionError(
                f"missing replay message; child={reader.child.poll()}; "
                f"messages={messages!r}; stderr={bytes(reader.stderr_data)!r}"
            ) from error
        return decode_replay_analysis_message(self._raw_for(reader, envelope))

    def _wait_result(
        self,
        reader: WorkerPacketReader,
        request_id: int,
        *,
        generation: int | None = None,
    ) -> ReplayAnalysisResult:
        try:
            envelope = reader.wait_for(
                lambda packet: (
                    packet.PayloadType() == Payload.Payload.ReplayAnalysisResult
                    and table(
                        packet, FbReplayAnalysisResult.ReplayAnalysisResult
                    ).RequestId()
                    == request_id
                    and (
                        generation is None
                        or table(
                            packet, FbReplayAnalysisResult.ReplayAnalysisResult
                        ).Generation()
                        == generation
                    )
                )
            )
        except (TimeoutError, AssertionError) as error:
            payload_types = [packet.PayloadType() for packet in reader.packets]
            session_errors = [
                (
                    table(packet, SessionError.SessionError).Category(),
                    table(packet, SessionError.SessionError).Message(),
                )
                for packet in reader.packets
                if packet.PayloadType() == Payload.Payload.SessionError
            ]
            raise AssertionError(
                f"missing replay result {request_id}; child={reader.child.poll()}; "
                f"payload_types={payload_types}; session_errors={session_errors!r}; "
                f"stderr={bytes(reader.stderr_data)!r}"
            ) from error
        result = decode_replay_analysis_message(self._raw_for(reader, envelope))
        if not isinstance(result, ReplayAnalysisResult):
            raise AssertionError("worker response was not a replay result")
        return result

    def _wait_ready(self, reader: WorkerPacketReader):
        session = reader.wait_for(
            lambda packet: packet.PayloadType() == Payload.Payload.SessionReady
        )
        self.assertEqual(
            table(session, SessionReady.SessionReady).Source(), Source.Source.Replay
        )
        envelope = reader.wait_for(
            lambda packet: packet.PayloadType() == Payload.Payload.ReplayAnalysisReady
        )
        raw = self._raw_for(reader, envelope)
        envelope = capture_protocol.FbEnvelope.Envelope.GetRootAs(raw, 4)
        payload = envelope.Payload()
        ready = FbReplayAnalysisReady.ReplayAnalysisReady()
        ready.Init(payload.Bytes, payload.Pos)
        self.assertGreater(ready.Generation(), 0)
        self.assertIsNotNone(ready.Snapshot())
        generation, snapshot = decode_replay_analysis_message(raw)
        self.assertGreater(generation, 0)
        return generation, snapshot

    @staticmethod
    def _finish_worker(child: subprocess.Popen, reader: WorkerPacketReader):
        if child.stdin is not None and not child.stdin.closed:
            if child.poll() is None:
                shutdown = capture_protocol.Command(
                    capture_protocol.CommandKind.SHUTDOWN
                )
                child.stdin.write(capture_protocol.encode_command(shutdown))
                child.stdin.flush()
            child.stdin.close()
        try:
            stderr = reader.finish(timeout=30.0)
        except TimeoutError:
            if child.poll() is None:
                child.terminate()
            stderr = reader.finish(timeout=10.0)
        exit_code = child.wait(timeout=10.0)
        for stream in (child.stdout, child.stderr):
            if stream is not None:
                stream.close()
        return exit_code, stderr

    def _request(
        self,
        child: subprocess.Popen,
        generation: int,
        request_id: int,
        operation: ReplayOperation,
        *,
        input_path: pathlib.Path | None = None,
    ) -> None:
        request = ReplayAnalysisRequest(
            generation,
            request_id,
            self.source if input_path is None else input_path,
            operation,
        )
        self._send(child, encode_replay_analysis_request(request))

    def _exercise_native_analysis_worker(
        self,
        source: pathlib.Path,
        *,
        expected_events: int,
        expected_triggers: int,
        expected_start_us: int,
        expected_end_us: int,
    ) -> None:
        source_hash = self._hash(source)
        index = IndexedMcapReader(source)
        self.assertEqual(index.bounds.event_count, expected_events)
        self.assertEqual(index.bounds.trigger_count, expected_triggers)
        self.assertEqual(index.bounds.start_sensor_time_us, expected_start_us)
        self.assertEqual(index.bounds.end_sensor_time_us, expected_end_us)
        last_packet = ReplayNavigationController(index).scrub(expected_end_us - 1)
        expected_filter_input = last_packet.events.count
        expected_filter_retained = int(np.count_nonzero(last_packet.events.on))
        index.close()

        source_root = pathlib.Path(__file__).resolve().parent
        for module in (
            capture_data,
            capture_protocol,
            capture_worker,
            replay_analysis_runtime,
            replay_navigation,
        ):
            self.assertEqual(
                pathlib.Path(module.__file__).resolve().parent, source_root
            )

        child, reader = self._spawn("replay", input_path=source)
        try:
            generation, snapshot = self._wait_ready(reader)
            self.assertEqual(snapshot.timeline.source_path, source.resolve())
            self.assertEqual(snapshot.timeline.start_us, expected_start_us)
            self.assertEqual(snapshot.timeline.end_us_inclusive, expected_end_us)
            self.assertGreater(generation, 0)
            self.assertIsNone(child.poll())
            reader.wait_for(
                lambda packet: (
                    packet.PayloadType() == Payload.Payload.Diagnostics
                    and table(packet, Diagnostics.Diagnostics)
                    .Acquisition()
                    .TotalEvents()
                    == expected_events
                    and table(packet, Diagnostics.Diagnostics)
                    .Acquisition()
                    .SensorClockUs()
                    == expected_end_us
                )
            )
            self.assertIsNone(child.poll())
            self._request(
                child,
                generation,
                60,
                ReplayOperation(ReplayOperationKind.SET_PLAYBACK, playing=False),
                input_path=source,
            )
            paused = self._wait_result(reader, 60, generation=generation)
            self.assertIs(paused.outcome, ReplayOutcomeKind.APPLIED, paused.message)
            self.assertFalse(paused.snapshot.timeline.playing)

            middle_us = expected_start_us + (expected_end_us - expected_start_us) // 2
            for request_id, target_us in enumerate(
                (expected_start_us, middle_us, expected_end_us), start=61
            ):
                self._request(
                    child,
                    generation,
                    request_id,
                    ReplayOperation(
                        ReplayOperationKind.SEEK,
                        sensor_time_us=target_us,
                        reset_temporal_state=True,
                    ),
                    input_path=source,
                )
                result = self._wait_result(reader, request_id, generation=generation)
                self.assertIs(result.outcome, ReplayOutcomeKind.APPLIED, result.message)
                self.assertEqual(result.snapshot.timeline.cursor_us, target_us)

            filter_target_us = expected_end_us - 1
            self._request(
                child,
                generation,
                64,
                ReplayOperation(
                    ReplayOperationKind.SEEK,
                    sensor_time_us=filter_target_us,
                    reset_temporal_state=True,
                ),
                input_path=source,
            )
            filter_target = self._wait_result(reader, 64, generation=generation)
            self.assertIs(
                filter_target.outcome, ReplayOutcomeKind.APPLIED, filter_target.message
            )
            self.assertEqual(
                filter_target.snapshot.timeline.cursor_us, filter_target_us
            )

            filters = (
                TemporalRangeFilter(expected_start_us, expected_end_us + 1),
                PolarityFilter(True, False),
            )
            self._request(
                child,
                generation,
                65,
                ReplayOperation(
                    ReplayOperationKind.SET_FILTERS,
                    preserve_original_events=True,
                    reset_temporal_state=True,
                    filters=filters,
                ),
                input_path=source,
            )
            filtered = self._wait_result(reader, 65, generation=generation)
            self.assertIs(filtered.outcome, ReplayOutcomeKind.APPLIED, filtered.message)
            self.assertEqual(filtered.snapshot.filters, filters)
            self.assertIsNotNone(filtered.snapshot.filter_counts)
            assert filtered.snapshot.filter_counts is not None
            self.assertEqual(
                filtered.snapshot.filter_counts.input_count, expected_filter_input
            )
            self.assertEqual(
                filtered.snapshot.filter_counts.retained_count,
                expected_filter_retained,
            )
            self.assertEqual(
                filtered.snapshot.filter_counts.rejected_count,
                expected_filter_input - expected_filter_retained,
            )
            self.assertIsNone(child.poll())
        finally:
            exit_code, stderr = self._finish_worker(child, reader)
        self.assertEqual(exit_code, 0, stderr.decode(errors="replace"))
        self.assertEqual(stderr, b"")
        self.assertEqual(self._hash(source), source_hash)

    def test_event_bearing_worker_seeks_paint_intermediate_frames_and_reaches_final_target(
        self,
    ) -> None:
        source = self.root / "continuous scrub event fixture.mcap"
        start_us = 1_000_000
        targets = [start_us + index * 10_000 for index in range(5)]
        coordinates = [(1, 1), (4, 2), (7, 3), (10, 4), (13, 5)]
        sink = capture_data.RecordingSink(
            source,
            "Continuous scrub fixture",
            "continuous-scrub-event-fixture",
            16,
            8,
            "synthetic",
        )
        for index, (sensor_time_us, (x, y)) in enumerate(
            zip(targets, coordinates, strict=True)
        ):
            events = capture_data.EventBatch(
                np.array([sensor_time_us], dtype=np.uint64),
                np.array([x], dtype=np.uint16),
                np.array([y], dtype=np.uint16),
                np.array([index % 2 == 0], dtype=np.bool_),
            )
            sink.submit("/events", sensor_time_us, events.encode())
            trigger = capture_data.TriggerBatch(
                np.array([sensor_time_us + 1], dtype=np.uint64),
                np.array([index % 4], dtype=np.uint8),
                np.array([index % 2 == 0], dtype=np.bool_),
            )
            sink.submit("/triggers", sensor_time_us + 1, trigger.encode())
        sink.finish()
        source_hash = self._hash(source)

        child, reader = self._spawn("replay", input_path=source, accumulation_ms=1)
        try:
            generation, snapshot = self._wait_ready(reader)
            self.assertEqual(snapshot.timeline.cursor_us, start_us)
            pause_id = 100
            self._request(
                child,
                generation,
                pause_id,
                ReplayOperation(ReplayOperationKind.SET_PLAYBACK, playing=False),
                input_path=source,
            )
            paused = self._wait_result(reader, pause_id, generation=generation)
            self.assertIs(paused.outcome, ReplayOutcomeKind.APPLIED, paused.message)
            self.assertFalse(paused.snapshot.timeline.playing)

            last_sequence = max(
                (
                    table(packet, Frame.Frame).Sequence()
                    for packet in reader.packets
                    if packet.PayloadType() == Payload.Payload.Frame
                ),
                default=0,
            )
            observed_pixels: list[bytes] = []
            observed_targets: list[int] = []
            latencies_ms: list[float] = []
            for request_id, target_us in enumerate(targets, start=pause_id + 1):
                seek_started_ns = perf_counter_ns()
                self._request(
                    child,
                    generation,
                    request_id,
                    ReplayOperation(
                        ReplayOperationKind.SEEK,
                        sensor_time_us=target_us,
                        reset_temporal_state=True,
                    ),
                    input_path=source,
                )
                result = self._wait_result(reader, request_id, generation=generation)
                self.assertIs(result.outcome, ReplayOutcomeKind.APPLIED, result.message)
                self.assertEqual(result.snapshot.timeline.cursor_us, target_us)
                frame_packet = reader.wait_for(
                    lambda packet: (
                        packet.PayloadType() == Payload.Payload.Frame
                        and table(packet, Frame.Frame).Sequence() > last_sequence
                        and table(packet, Frame.Frame).SensorClockUs() == target_us
                    )
                )
                latencies_ms.append((perf_counter_ns() - seek_started_ns) / 1_000_000)
                frame = table(frame_packet, Frame.Frame)
                last_sequence = frame.Sequence()
                pixels = bytes(
                    frame.Pixels(index) for index in range(frame.PixelsLength())
                )
                occupied = [
                    index for index, pixel in enumerate(pixels) if pixel in (1, 2)
                ]
                self.assertEqual(len(occupied), 1)
                x, y = coordinates[len(observed_pixels)]
                self.assertEqual(occupied[0], y * 16 + x)
                if observed_pixels:
                    self.assertNotEqual(pixels, observed_pixels[-1])
                observed_pixels.append(pixels)
                observed_targets.append(target_us)

            self.assertEqual(observed_targets, targets)
            self.assertLess(max(latencies_ms), 1_500.0, latencies_ms)
            print(
                "synthetic replay seek-to-frame latency ms: "
                + ", ".join(f"{latency:.2f}" for latency in latencies_ms)
            )
            self.assertIsNone(child.poll())
        finally:
            exit_code, stderr = self._finish_worker(child, reader)
        self.assertEqual(exit_code, 0, stderr.decode(errors="replace"))
        self.assertEqual(stderr, b"")
        self.assertEqual(self._hash(source), source_hash)

    def test_analysis_worker_accepts_chunked_recording_without_summary_indexes(
        self,
    ) -> None:
        from test_replay_navigation import ReplayNavigationTests

        source = self.root / "unindexed analysis fixture.mcap"
        ReplayNavigationTests._write_unindexed_recording(self.source, source)
        with source.open("rb") as stream:
            summary = make_reader(stream, validate_crcs=True).get_summary()
        self.assertIsNotNone(summary)
        assert summary is not None
        self.assertEqual(summary.chunk_indexes, [])
        source_hash = self._hash(source)
        verify_native_recorder_analysis(
            source,
            expected_events=24,
            expected_triggers=6,
            expected_start_us=1_000_000,
            expected_end_us=1_000_230,
        )
        self.assertEqual(self._hash(source), source_hash)
        self.assertEqual(self._hash(self.source), self.source_hash)

    def test_worker_reports_nonzero_origin_mcap_duration_and_correlated_seek_frames(
        self,
    ) -> None:
        source = self.root / "nonzero origin scrub duration fixture.mcap"
        start_us = 1_708_000
        targets = [
            1_708_000,
            17_893_815,
            34_079_630,
            50_265_444,
            66_451_259,
        ]
        coordinates = [(1, 1), (4, 2), (7, 3), (10, 4), (13, 5)]
        sink = capture_data.RecordingSink(
            source,
            "Nonzero origin scrub duration fixture",
            "nonzero-origin-scrub-duration-fixture",
            16,
            8,
            "synthetic",
        )
        messages: list[tuple[int, str, bytes | Iterator[bytes]]] = []
        for index, (sensor_time_us, (x, y)) in enumerate(
            zip(targets, coordinates, strict=True)
        ):
            events = capture_data.EventBatch(
                np.array([sensor_time_us], dtype=np.uint64),
                np.array([x], dtype=np.uint16),
                np.array([y], dtype=np.uint16),
                np.array([index % 2 == 0], dtype=np.bool_),
            )
            messages.append((sensor_time_us, "/events", events.encode()))
            trigger_time_us = (
                sensor_time_us + 1 if index + 1 < len(targets) else sensor_time_us - 1
            )
            triggers = capture_data.TriggerBatch(
                np.array([trigger_time_us], dtype=np.uint64),
                np.array([index % 4], dtype=np.uint8),
                np.array([index % 2 == 0], dtype=np.bool_),
            )
            messages.append((trigger_time_us, "/triggers", triggers.encode()))
        for log_time_us, topic, payload in sorted(messages):
            sink.submit(topic, log_time_us, payload)
        sink.finish()
        source_hash = self._hash(source)

        child, reader = self._spawn("replay", input_path=source, accumulation_ms=1)
        try:
            generation, snapshot = self._wait_ready(reader)
            self.assertEqual(snapshot.timeline.start_us, start_us)
            self.assertEqual(snapshot.timeline.end_us_inclusive, targets[-1])
            self.assertEqual(snapshot.timeline.cursor_us, start_us)
            self.assertEqual(
                snapshot.timeline.end_us_inclusive - snapshot.timeline.start_us,
                64_743_259,
            )
            pause_id = 200
            self._request(
                child,
                generation,
                pause_id,
                ReplayOperation(ReplayOperationKind.SET_PLAYBACK, playing=False),
                input_path=source,
            )
            paused = self._wait_result(reader, pause_id, generation=generation)
            self.assertIs(paused.outcome, ReplayOutcomeKind.APPLIED, paused.message)
            assert paused.snapshot is not None
            self.assertFalse(paused.snapshot.timeline.playing)

            last_sequence = max(
                (
                    table(packet, Frame.Frame).Sequence()
                    for packet in reader.packets
                    if packet.PayloadType() == Payload.Payload.Frame
                ),
                default=0,
            )
            observed_targets: list[int] = []
            observed_pixels: list[bytes] = []
            for request_id, (target_us, (x, y)) in enumerate(
                zip(targets, coordinates, strict=True), start=pause_id + 1
            ):
                self._request(
                    child,
                    generation,
                    request_id,
                    ReplayOperation(
                        ReplayOperationKind.SEEK,
                        sensor_time_us=target_us,
                        reset_temporal_state=True,
                    ),
                    input_path=source,
                )
                result = self._wait_result(reader, request_id, generation=generation)
                self.assertIs(result.outcome, ReplayOutcomeKind.APPLIED, result.message)
                assert result.snapshot is not None
                self.assertEqual(result.snapshot.timeline.cursor_us, target_us)
                frame_packet = reader.wait_for(
                    lambda packet: (
                        packet.PayloadType() == Payload.Payload.Frame
                        and table(packet, Frame.Frame).Sequence() > last_sequence
                        and table(packet, Frame.Frame).SensorClockUs() == target_us
                    )
                )
                frame = table(frame_packet, Frame.Frame)
                last_sequence = frame.Sequence()
                pixels = bytes(
                    frame.Pixels(index) for index in range(frame.PixelsLength())
                )
                occupied = [
                    index for index, pixel in enumerate(pixels) if pixel in (1, 2)
                ]
                self.assertEqual(occupied, [y * 16 + x])
                observed_targets.append(target_us)
                observed_pixels.append(pixels)
            self.assertEqual(observed_targets, targets)
            self.assertEqual(len(set(observed_pixels)), len(targets))
            self.assertIsNone(child.poll())
        finally:
            exit_code, stderr = self._finish_worker(child, reader)
        self.assertEqual(exit_code, 0, stderr.decode(errors="replace"))
        self.assertEqual(stderr, b"")
        self.assertEqual(self._hash(source), source_hash)

    def test_analysis_worker_replays_interleaved_unindexed_native_fragments(
        self,
    ) -> None:
        from test_replay_navigation import ReplayNavigationTests

        source = self.root / "interleaved native-style replay fixture.mcap"
        unindexed = self.root / "interleaved native-style unindexed fixture.mcap"
        base = (1 << 32) + 102
        far = base + (1 << 32)
        event_times = np.array([100, 120, 130, base, base + 1, far], dtype=np.uint64)
        event_indices = np.arange(len(event_times), dtype=np.uint16)
        event_x = (event_indices % 16).astype(np.uint16)
        event_y = ((event_indices // 16) % 8).astype(np.uint16)
        event_batch_ranges = ((0, 3), (3, 5), (5, 6))
        sink = capture_data.RecordingSink(
            source,
            "Native-style replay regression",
            "native-style-replay-regression",
            16,
            8,
            "synthetic",
        )
        on = np.array([True, False, True, False, False, True], dtype=np.bool_)
        for start, stop in event_batch_ranges:
            batch = capture_data.EventBatch(
                event_times[start:stop],
                event_x[start:stop],
                event_y[start:stop],
                on[start:stop],
            )
            sink.submit("/events", int(batch.t[-1]), batch.encode())
        trigger_batch = capture_data.TriggerBatch(
            np.array([110, 129, base + 2, far + 1], dtype=np.uint64),
            np.array([0, 1, 2, 3], dtype=np.uint8),
            np.array([True, False, True, False], dtype=np.bool_),
        )
        sink.submit("/triggers", int(trigger_batch.t[-1]), trigger_batch.encode())
        sink.finish()
        ReplayNavigationTests._write_unindexed_recording(source, unindexed)
        with unindexed.open("rb") as stream:
            summary = make_reader(stream, validate_crcs=True).get_summary()
        self.assertIsNotNone(summary)
        assert summary is not None
        self.assertEqual(summary.chunk_indexes, [])
        source_hash = self._hash(unindexed)
        runtime = replay_analysis_runtime.ReplayAnalysisRuntime(
            unindexed,
            1,
            stop_event=threading.Event(),
            on_progress=lambda _event: None,
            on_result=lambda _result: None,
        )
        replayed_event_fields = [[], [], [], []]
        replayed_trigger_fields = [[], [], []]
        rate = capture_data.RateAccumulator()
        try:
            while (packet := runtime.next_packet()) is not None:
                events, triggers, _status = packet
                self.assertLessEqual(
                    events.count + triggers.count, capture_data.MAX_BATCH_EVENTS
                )
                self.assertLessEqual(
                    runtime.cache_bytes, replay_navigation.DEFAULT_CACHE_BYTES
                )
                rate.add_pair(events, triggers)
                for field, values in zip(
                    replayed_event_fields,
                    (events.t, events.x, events.y, events.on),
                    strict=True,
                ):
                    field.extend(values.tolist())
                for field, values in zip(
                    replayed_trigger_fields,
                    (triggers.t, triggers.ids, triggers.rising),
                    strict=True,
                ):
                    field.extend(values.tolist())
            rate.finish()
        finally:
            runtime.close()
        for actual, expected in zip(
            replayed_event_fields, (event_times, event_x, event_y, on), strict=True
        ):
            np.testing.assert_array_equal(actual, expected)
        for actual, expected in zip(
            replayed_trigger_fields,
            (
                trigger_batch.t,
                trigger_batch.ids,
                trigger_batch.rising,
            ),
            strict=True,
        ):
            np.testing.assert_array_equal(actual, expected)
        self.assertEqual(rate.published_counts, (3, 3, 2))
        self._exercise_native_analysis_worker(
            unindexed,
            expected_events=6,
            expected_triggers=4,
            expected_start_us=100,
            expected_end_us=far + 1,
        )
        self.assertEqual(self._hash(unindexed), source_hash)

    def test_worker_dispatch_navigation_filters_and_clip_exports(self) -> None:
        original_path = self.root / "original.mcap"
        derived_path = self.root / "derived.mcap"
        failed_path = self.root / "missing" / "failed.mcap"
        child, reader = self._spawn("replay", input_path=self.source)
        try:
            generation, snapshot = self._wait_ready(reader)
            self.assertEqual(snapshot.timeline.source_path, self.source.resolve())
            self.assertEqual(snapshot.timeline.start_us, 1_000_000)
            self.assertEqual(snapshot.timeline.end_us_inclusive, 1_000_230)
            pause = ReplayOperation(ReplayOperationKind.SET_PLAYBACK, playing=False)
            self._request(child, generation, 1, pause)
            paused = self._wait_result(reader, 1, generation=generation)
            self.assertIs(paused.outcome, ReplayOutcomeKind.APPLIED)
            self.assertFalse(paused.snapshot.timeline.playing)

            seek = ReplayOperation(
                ReplayOperationKind.SEEK,
                sensor_time_us=1_000_025,
                reset_temporal_state=True,
            )
            self._request(child, generation, 2, seek)
            sought = self._wait_result(reader, 2, generation=generation)
            self.assertIs(sought.outcome, ReplayOutcomeKind.APPLIED)
            self.assertEqual(sought.snapshot.timeline.cursor_us, 1_000_025)
            self.assertTrue(sought.temporal_state_reset)

            next_target = sought.snapshot.timeline.next_step_target_us
            self.assertIsNotNone(next_target)
            self._request(
                child,
                generation,
                3,
                ReplayOperation(
                    ReplayOperationKind.STEP_FORWARD,
                    from_sensor_time_us=sought.snapshot.timeline.cursor_us,
                    to_sensor_time_us=next_target,
                    reset_temporal_state=True,
                ),
            )
            stepped_forward = self._wait_result(reader, 3, generation=generation)
            self.assertIs(stepped_forward.outcome, ReplayOutcomeKind.APPLIED)
            self.assertEqual(stepped_forward.snapshot.timeline.cursor_us, next_target)
            previous_target = stepped_forward.snapshot.timeline.previous_step_target_us
            self.assertIsNotNone(previous_target)
            self._request(
                child,
                generation,
                4,
                ReplayOperation(
                    ReplayOperationKind.STEP_BACKWARD,
                    from_sensor_time_us=stepped_forward.snapshot.timeline.cursor_us,
                    to_sensor_time_us=previous_target,
                    reset_temporal_state=True,
                ),
            )
            stepped_backward = self._wait_result(reader, 4, generation=generation)
            self.assertIs(stepped_backward.outcome, ReplayOutcomeKind.APPLIED)
            self.assertEqual(
                stepped_backward.snapshot.timeline.cursor_us, previous_target
            )

            self._request(
                child,
                generation,
                5,
                ReplayOperation(
                    ReplayOperationKind.SET_IN_POINT, sensor_time_us=1_000_010
                ),
            )
            in_point = self._wait_result(reader, 5, generation=generation)
            self.assertEqual(in_point.snapshot.timeline.in_point_us, 1_000_010)
            self._request(
                child,
                generation,
                6,
                ReplayOperation(
                    ReplayOperationKind.SET_OUT_POINT,
                    range_end_us_exclusive=1_000_221,
                ),
            )
            out_point = self._wait_result(reader, 6, generation=generation)
            self.assertEqual(
                out_point.snapshot.timeline.out_point_us_exclusive, 1_000_221
            )
            self._request(
                child,
                generation,
                7,
                ReplayOperation(
                    ReplayOperationKind.SET_RANGE,
                    range_start_us=1_000_010,
                    range_end_us_exclusive=1_000_221,
                ),
            )
            selected_range = self._wait_result(reader, 7, generation=generation)
            self.assertEqual(selected_range.snapshot.timeline.in_point_us, 1_000_010)
            self.assertEqual(
                selected_range.snapshot.timeline.out_point_us_exclusive, 1_000_221
            )

            filters = (
                TemporalRangeFilter(1_000_000, 1_000_231),
                PolarityFilter(True, False),
            )
            self._request(
                child,
                generation,
                8,
                ReplayOperation(
                    ReplayOperationKind.SET_FILTERS,
                    preserve_original_events=True,
                    reset_temporal_state=True,
                    filters=filters,
                ),
            )
            configured = self._wait_result(reader, 8, generation=generation)
            self.assertIs(
                configured.outcome, ReplayOutcomeKind.APPLIED, configured.message
            )
            self.assertEqual(configured.snapshot.filters, filters)
            self.assertTrue(configured.temporal_state_reset)
            self._request(
                child,
                generation,
                9,
                ReplayOperation(
                    ReplayOperationKind.SET_BYPASS,
                    preserve_original_events=True,
                    reset_temporal_state=True,
                    bypassed=True,
                ),
            )
            bypassed = self._wait_result(reader, 9, generation=generation)
            self.assertTrue(bypassed.snapshot.filters_bypassed)
            self.assertIsNone(bypassed.snapshot.filter_counts)
            self._request(
                child,
                generation,
                10,
                ReplayOperation(
                    ReplayOperationKind.SET_BYPASS,
                    preserve_original_events=True,
                    reset_temporal_state=True,
                    bypassed=False,
                ),
            )
            unbypassed = self._wait_result(reader, 10, generation=generation)
            self.assertFalse(unbypassed.snapshot.filters_bypassed)
            self._request(
                child,
                generation,
                11,
                ReplayOperation(
                    ReplayOperationKind.RESET_FILTERS,
                    preserve_original_events=True,
                    reset_temporal_state=True,
                ),
            )
            reset = self._wait_result(reader, 11, generation=generation)
            self.assertEqual(reset.snapshot.filters, ())
            self.assertFalse(reset.snapshot.filters_bypassed)

            self._request(
                child,
                generation,
                12,
                ReplayOperation(ReplayOperationKind.SET_PLAYBACK, playing=True),
            )
            resumed = self._wait_result(reader, 12, generation=generation)
            self.assertTrue(resumed.snapshot.timeline.playing)
            self._request(
                child,
                generation,
                13,
                ReplayOperation(
                    ReplayOperationKind.SEEK,
                    sensor_time_us=999_999,
                ),
            )
            invalid_seek = self._wait_result(reader, 13, generation=generation)
            self.assertIs(invalid_seek.outcome, ReplayOutcomeKind.REJECTED)

            end_exclusive = 1_000_231
            self._request(
                child,
                generation,
                14,
                ReplayOperation(
                    ReplayOperationKind.EXPORT_CLIP,
                    range_start_us=1_000_000,
                    range_end_us_exclusive=end_exclusive,
                    clip_mode=ClipExportMode.ORIGINAL_EVENTS,
                    output_path=original_path,
                    source_generation=generation,
                ),
            )
            original = self._wait_result(reader, 14, generation=generation)
            self.assertIs(original.outcome, ReplayOutcomeKind.EXPORTED)
            self.assertEqual(original.receipt.clip_type, ClipExportMode.ORIGINAL_EVENTS)
            self.assertEqual(
                original.receipt.input_identity.path, self.source.resolve()
            )
            self.assertEqual(original.receipt.events_written, 24)
            self.assertEqual(original.receipt.triggers_written, 6)
            self.assertTrue(original_path.is_file())
            self.assertEqual(
                _raw_fingerprints(original_path)[:4],
                _raw_fingerprints(self.source)[:4],
            )

            derived_filters = (PolarityFilter(True, False),)
            self._request(
                child,
                generation,
                15,
                ReplayOperation(
                    ReplayOperationKind.EXPORT_CLIP,
                    range_start_us=1_000_000,
                    range_end_us_exclusive=end_exclusive,
                    filters=derived_filters,
                    clip_mode=ClipExportMode.FILTERED_DERIVED,
                    output_path=derived_path,
                    source_generation=generation,
                ),
            )
            derived = self._wait_result(reader, 15, generation=generation)
            self.assertIs(derived.outcome, ReplayOutcomeKind.EXPORTED)
            self.assertEqual(derived.receipt.clip_type, ClipExportMode.FILTERED_DERIVED)
            self.assertEqual(derived.receipt.events_written, self.expected_on_events)
            self.assertEqual(derived.receipt.triggers_written, 6)
            self.assertEqual(
                _raw_fingerprints(derived_path)[0], self.expected_on_events
            )
            self.assertEqual(_raw_fingerprints(derived_path)[1], 6)

            self._request(
                child,
                generation,
                16,
                ReplayOperation(
                    ReplayOperationKind.EXPORT_CLIP,
                    range_start_us=1_000_000,
                    range_end_us_exclusive=end_exclusive,
                    clip_mode=ClipExportMode.ORIGINAL_EVENTS,
                    output_path=failed_path,
                    source_generation=generation,
                ),
            )
            export_failure = self._wait_result(reader, 16, generation=generation)
            self.assertIs(export_failure.outcome, ReplayOutcomeKind.EXPORT_FAILED)
            self.assertFalse(failed_path.exists())

            self._request(
                child,
                generation + 1,
                17,
                ReplayOperation(ReplayOperationKind.SET_PLAYBACK, playing=False),
            )
            stale = self._wait_result(reader, 17, generation=generation + 1)
            self.assertIs(stale.outcome, ReplayOutcomeKind.REJECTED)
            self._request(
                child,
                generation,
                18,
                ReplayOperation(ReplayOperationKind.SET_PLAYBACK, playing=False),
                input_path=original_path,
            )
            wrong_source = self._wait_result(reader, 18, generation=generation)
            self.assertIs(wrong_source.outcome, ReplayOutcomeKind.REJECTED)
        finally:
            exit_code, stderr = self._finish_worker(child, reader)
        self.assertEqual(exit_code, 0, stderr.decode(errors="replace"))
        self.assertEqual(stderr, b"")
        self.assertEqual(self._hash(self.source), self.source_hash)

        replay_messages = [
            decode_replay_analysis_message(raw)
            for packet, raw in zip(reader.packets, reader.raw_packets, strict=True)
            if packet.PayloadType()
            in (
                Payload.Payload.ReplayAnalysisProgressEvent,
                Payload.Payload.ReplayAnalysisResult,
            )
        ]
        for request_id in (14, 15):
            progress = [
                message
                for message in replay_messages
                if not isinstance(message, ReplayAnalysisResult)
                and message.request_id == request_id
            ]
            self.assertTrue(progress)
            self.assertTrue(
                all(message.generation == generation for message in progress)
            )

    def test_export_cancel_is_correlated_and_removes_partial_output(self) -> None:
        large_source = self.root / "large replay cancellation fixture.mcap"
        self._write_recording(large_source, 1_000_000, 100_000)
        source_hash = self._hash(large_source)
        output_path = self.root / "cancelled.mcap"
        child, reader = self._spawn("replay", input_path=large_source)
        try:
            generation, snapshot = self._wait_ready(reader)
            request_id = 41
            self._request(
                child,
                generation,
                request_id,
                ReplayOperation(
                    ReplayOperationKind.EXPORT_CLIP,
                    range_start_us=snapshot.timeline.start_us,
                    range_end_us_exclusive=snapshot.timeline.end_us_inclusive + 1,
                    clip_mode=ClipExportMode.ORIGINAL_EVENTS,
                    output_path=output_path,
                    source_generation=generation,
                ),
                input_path=large_source,
            )
            progress = self._wait_replay_message(
                reader,
                lambda packet: (
                    packet.PayloadType() == Payload.Payload.ReplayAnalysisProgressEvent
                    and table(
                        packet,
                        FbReplayAnalysisProgressEvent.ReplayAnalysisProgressEvent,
                    ).RequestId()
                    == request_id
                ),
            )
            self.assertGreater(
                progress.progress.input_events + progress.progress.input_triggers, 0
            )
            self._send(
                child,
                encode_replay_export_cancel_request(
                    ReplayExportCancelRequest(generation, request_id)
                ),
            )
            cancelled = self._wait_result(reader, request_id, generation=generation)
            self.assertIs(cancelled.outcome, ReplayOutcomeKind.EXPORT_CANCELLED)
            self.assertFalse(output_path.exists())
            self.assertEqual(list(self.root.glob(".cancelled.mcap.*.partial")), [])
        finally:
            exit_code, stderr = self._finish_worker(child, reader)
        self.assertEqual(exit_code, 0, stderr.decode(errors="replace"))
        self.assertEqual(stderr, b"")
        self.assertEqual(self._hash(large_source), source_hash)

    def test_live_recording_rejects_replay_analysis_request(self) -> None:
        recording_path = self.root / "active synthetic recording.mcap"
        child, reader = self._spawn("synthetic", output_path=recording_path)
        try:
            reader.wait_for(
                lambda packet: packet.PayloadType() == Payload.Payload.SessionReady
            )
            self._send(
                child,
                encode_replay_analysis_request(
                    ReplayAnalysisRequest(
                        1,
                        51,
                        self.source,
                        ReplayOperation(
                            ReplayOperationKind.SET_PLAYBACK, playing=False
                        ),
                    )
                ),
            )
            rejected = self._wait_result(reader, 51, generation=1)
            self.assertIs(rejected.outcome, ReplayOutcomeKind.REJECTED)
            self.assertIn("unavailable", rejected.message)
            self.assertTrue(recording_path.is_file())
            self._send(
                child,
                capture_protocol.encode_command(
                    capture_protocol.Command(
                        capture_protocol.CommandKind.STOP_RECORDING
                    )
                ),
            )
        finally:
            exit_code, stderr = self._finish_worker(child, reader)
        self.assertEqual(exit_code, 0, stderr.decode(errors="replace"))
        self.assertEqual(stderr, b"")
        self.assertTrue(recording_path.is_file())
        self.assertGreater(recording_path.stat().st_size, 0)

    def test_control_reader_bounds_replay_request_queue(self) -> None:
        read_fd, write_fd = os.pipe()
        reader = capture_worker.CommandReader(read_fd)
        request_packet = encode_replay_analysis_request(
            ReplayAnalysisRequest(
                1,
                1,
                self.source,
                ReplayOperation(ReplayOperationKind.SET_PLAYBACK, playing=False),
            )
        )
        try:
            os.write(
                write_fd,
                request_packet * (capture_worker.MAX_QUEUED_CONTROL_MESSAGES + 8),
            )
            os.close(write_fd)
            write_fd = -1
            reader.thread.join(timeout=5.0)
            self.assertFalse(reader.thread.is_alive())
            self.assertEqual(
                reader.commands.qsize(), capture_worker.MAX_QUEUED_CONTROL_MESSAGES
            )
        finally:
            if write_fd >= 0:
                os.close(write_fd)
            reader.close()


def verify_native_recorder_analysis(
    source: pathlib.Path,
    *,
    expected_events: int,
    expected_triggers: int,
    expected_start_us: int,
    expected_end_us: int,
) -> None:
    verifier = ReplayAnalysisRuntimeTests("runTest")
    verifier._exercise_native_analysis_worker(
        source,
        expected_events=expected_events,
        expected_triggers=expected_triggers,
        expected_start_us=expected_start_us,
        expected_end_us=expected_end_us,
    )
