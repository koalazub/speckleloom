from __future__ import annotations

import hashlib
import pathlib
import random
import struct
import sys
import tempfile
import threading
import unittest

import numpy as np
from mcap.reader import make_reader
from mcap.writer import CompressionType, IndexType, Writer

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

from capture_data import EventBatch, RecordingSink, TriggerBatch
from event_filters import (
    EventFilterPipeline,
    PerPixelRefractoryFilter,
    SensorGeometry,
    TemporalRangeFilter,
)
from replay_navigation import (
    IndexedMcapReader,
    NavigationDirection,
    ReplayCancelled,
    ReplayNavigationController,
    ReplayNavigationError,
    _scan_unindexed_chunk_indexes,
    _source_identity,
)


class ReplayNavigationTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary_directory = tempfile.TemporaryDirectory()
        self.recording_path = (
            pathlib.Path(self.temporary_directory.name) / "fixture.mcap"
        )
        self._write_recording(self.recording_path)
        self.initial_hash = self._hash_file(self.recording_path)

    def tearDown(self) -> None:
        self.temporary_directory.cleanup()

    @staticmethod
    def _write_recording(path: pathlib.Path) -> None:
        first_events = EventBatch(
            np.array([1_000, 1_010, 1_020, 1_030], dtype=np.uint64),
            np.array([1, 1, 1, 1], dtype=np.uint16),
            np.array([1, 1, 1, 1], dtype=np.uint16),
            np.array([1, 0, 1, 0], dtype=np.bool_),
        )
        triggers = TriggerBatch(
            np.array([1_005, 1_015, 2_005, 2_015], dtype=np.uint64),
            np.array([0, 1, 2, 3], dtype=np.uint8),
            np.array([1, 0, 1, 0], dtype=np.bool_),
        )
        second_events = EventBatch(
            np.array([2_000, 2_010, 2_020, 2_030], dtype=np.uint64),
            np.array([2, 2, 2, 2], dtype=np.uint16),
            np.array([1, 1, 1, 1], dtype=np.uint16),
            np.array([1, 1, 0, 0], dtype=np.bool_),
        )
        sink = RecordingSink(
            path, "Navigation fixture", "nav-fixture", 4, 3, "synthetic"
        )
        sink.submit("/events", int(first_events.t[-1]), first_events.encode())
        sink.submit("/triggers", int(triggers.t[-1]), triggers.encode())
        sink.submit("/events", int(second_events.t[-1]), second_events.encode())
        sink.finish()

    @staticmethod
    def _write_unindexed_recording(
        source_path: pathlib.Path,
        output_path: pathlib.Path,
        *,
        enable_data_crcs: bool = True,
    ) -> None:
        with source_path.open("rb") as source_stream:
            reader = make_reader(source_stream, validate_crcs=True)
            summary = reader.get_summary()
            if summary is None:
                raise ValueError("fixture source has no MCAP summary")
            with output_path.open("wb") as output_stream:
                writer = Writer(
                    output_stream,
                    chunk_size=1,
                    compression=CompressionType.ZSTD,
                    index_types=IndexType.ATTACHMENT | IndexType.METADATA,
                    enable_crcs=True,
                    enable_data_crcs=enable_data_crcs,
                )
                writer.start(profile="", library="Replay navigation test")
                schema_ids = {
                    old_id: writer.register_schema(
                        schema.name, schema.encoding, schema.data
                    )
                    for old_id, schema in summary.schemas.items()
                }
                channel_ids = {
                    channel.id: writer.register_channel(
                        channel.topic,
                        channel.message_encoding,
                        schema_ids[channel.schema_id],
                        metadata=dict(channel.metadata),
                    )
                    for channel in summary.channels.values()
                }
                for metadata in reader.iter_metadata():
                    writer.add_metadata(metadata.name, dict(metadata.metadata))
                for attachment in reader.iter_attachments():
                    writer.add_attachment(
                        attachment.create_time,
                        attachment.log_time,
                        attachment.name,
                        attachment.media_type,
                        attachment.data,
                    )
                for _schema, channel, message in reader.iter_messages(
                    log_time_order=False
                ):
                    writer.add_message(
                        channel_ids[channel.id],
                        message.log_time,
                        message.data,
                        message.publish_time,
                        sequence=message.sequence,
                    )
                writer.finish()

    @staticmethod
    def _hash_file(path: pathlib.Path) -> str:
        digest = hashlib.sha256()
        with path.open("rb") as stream:
            for block in iter(lambda: stream.read(64 * 1024), b""):
                digest.update(block)
        return digest.hexdigest()

    def _reader(self, **kwargs: object) -> IndexedMcapReader:
        return IndexedMcapReader(self.recording_path, **kwargs)

    def _assert_recording_unchanged(self) -> None:
        self.assertEqual(self._hash_file(self.recording_path), self.initial_hash)

    def test_recording_bounds_use_sensor_time_not_mcap_log_time(self) -> None:
        reader = self._reader()
        self.assertEqual(reader.bounds.start_sensor_time_us, 1_000)
        self.assertEqual(reader.bounds.end_sensor_time_us, 2_030)
        self.assertEqual(reader.bounds.event_count, 8)
        self.assertEqual(reader.bounds.trigger_count, 4)
        self.assertEqual(reader.packet_count, 3)
        self.assertTrue(np.all(reader._entries["log_time_ns"] > 2_030))
        reader.close()
        self._assert_recording_unchanged()

    def test_chunked_recording_without_summary_indexes_builds_bounded_navigation(
        self,
    ) -> None:
        path = pathlib.Path(self.temporary_directory.name) / "unindexed-chunks.mcap"
        self._write_unindexed_recording(self.recording_path, path)
        before_hash = self._hash_file(path)
        with path.open("rb") as stream:
            summary = make_reader(stream, validate_crcs=True).get_summary()
        self.assertIsNotNone(summary)
        assert summary is not None
        self.assertEqual(summary.chunk_indexes, [])
        self.assertGreater(summary.statistics.chunk_count, 1)

        reader = IndexedMcapReader(path)
        self.assertEqual(reader.bounds.start_sensor_time_us, 1_000)
        self.assertEqual(reader.bounds.end_sensor_time_us, 2_030)
        self.assertEqual(reader.bounds.event_count, 8)
        self.assertEqual(reader.bounds.trigger_count, 4)
        self.assertEqual(reader.bounds.message_count, 3)
        self.assertEqual(reader.bounds.chunk_count, summary.statistics.chunk_count)
        controller = ReplayNavigationController(reader)
        first = controller.scrub(1_000)
        np.testing.assert_array_equal(first.events.t, [1_000])
        np.testing.assert_array_equal(first.triggers.t, [])
        middle = controller.scrub(1_500)
        np.testing.assert_array_equal(middle.events.t, [])
        np.testing.assert_array_equal(middle.triggers.t, [1_005, 1_015])
        last = controller.scrub(2_030)
        np.testing.assert_array_equal(last.events.t, [2_000, 2_010, 2_020, 2_030])
        reader.close()
        self.assertEqual(self._hash_file(path), before_hash)
        self._assert_recording_unchanged()

    def test_unindexed_chunk_scan_rejects_a_record_crossing_summary_boundary(
        self,
    ) -> None:
        path = pathlib.Path(self.temporary_directory.name) / "bad-chunk-boundary.mcap"
        self._write_unindexed_recording(
            self.recording_path, path, enable_data_crcs=False
        )
        file_size = path.stat().st_size
        source_identity = _source_identity(path)
        with path.open("rb") as stream:
            summary_start = IndexedMcapReader._summary_start(stream, file_size)
            first_chunk = next(
                _scan_unindexed_chunk_indexes(
                    stream,
                    summary_start,
                    file_size,
                    path,
                    source_identity,
                    threading.Event(),
                )
            )
        with path.open("r+b") as stream:
            stream.seek(first_chunk.chunk_start_offset + 1)
            stream.write(
                struct.pack("<Q", summary_start - first_chunk.chunk_start_offset)
            )
        with self.assertRaisesRegex(ReplayNavigationError, "physical file bounds"):
            IndexedMcapReader(path)
        self._assert_recording_unchanged()

    def test_unindexed_chunk_scan_rejects_a_truncated_chunk_record(self) -> None:
        path = pathlib.Path(self.temporary_directory.name) / "truncated-chunk.mcap"
        self._write_unindexed_recording(
            self.recording_path, path, enable_data_crcs=False
        )
        file_size = path.stat().st_size
        source_identity = _source_identity(path)
        with path.open("rb") as stream:
            summary_start = IndexedMcapReader._summary_start(stream, file_size)
            first_chunk = next(
                _scan_unindexed_chunk_indexes(
                    stream,
                    summary_start,
                    file_size,
                    path,
                    source_identity,
                    threading.Event(),
                )
            )
        with path.open("r+b") as stream:
            stream.seek(first_chunk.chunk_start_offset + 1)
            stream.write(struct.pack("<Q", first_chunk.chunk_length - 10))
        with self.assertRaisesRegex(
            ReplayNavigationError, "chunk data length is invalid"
        ):
            IndexedMcapReader(path)
        self._assert_recording_unchanged()

    def test_unindexed_chunk_scan_observes_cancellation_mid_fallback(self) -> None:
        path = pathlib.Path(self.temporary_directory.name) / "cancelled-chunk-scan.mcap"
        self._write_unindexed_recording(self.recording_path, path)
        file_size = path.stat().st_size
        source_identity = _source_identity(path)
        cancel_event = threading.Event()
        with path.open("rb") as stream:
            summary_start = IndexedMcapReader._summary_start(stream, file_size)
            scanner = _scan_unindexed_chunk_indexes(
                stream,
                summary_start,
                file_size,
                path,
                source_identity,
                cancel_event,
            )
            first_chunk = next(scanner)
            self.assertGreater(first_chunk.chunk_length, 9)
            cancel_event.set()
            with self.assertRaises(ReplayCancelled):
                next(scanner)
        self._assert_recording_unchanged()

    def test_absolute_scrub_forward_and_backward_seek(self) -> None:
        controller = ReplayNavigationController(self._reader())
        first = controller.scrub(1_010)
        self.assertEqual(first.sensor_time_us, 1_010)
        np.testing.assert_array_equal(first.events.t, [1_000, 1_010])
        self.assertTrue(first.reset_temporal_state)
        forward = controller.seek_forward(10)
        self.assertEqual(forward.requested_sensor_time_us, 1_020)
        np.testing.assert_array_equal(forward.events.t, [1_000, 1_010, 1_020])
        backward = controller.seek_backward(15)
        self.assertEqual(backward.requested_sensor_time_us, 1_005)
        np.testing.assert_array_equal(backward.events.t, [1_000])
        self.assertTrue(backward.reset_temporal_state)
        self._assert_recording_unchanged()

    def test_scrub_clamps_to_recording_sensor_bounds(self) -> None:
        controller = ReplayNavigationController(self._reader())
        before_start = controller.scrub(0)
        self.assertEqual(before_start.sensor_time_us, 1_000)
        self.assertTrue(before_start.at_boundary)
        exact_start = controller.scrub(1_000)
        self.assertTrue(exact_start.at_boundary)
        exact_end = controller.scrub(2_030)
        self.assertTrue(exact_end.at_boundary)
        after_end = controller.scrub(3_000)
        self.assertEqual(after_end.sensor_time_us, 2_030)
        self.assertTrue(after_end.at_boundary)
        self.assertEqual(after_end.packet_end_sensor_time_us, 2_030)
        self._assert_recording_unchanged()

    def test_analysis_time_range_is_half_open_and_preserves_triggers(self) -> None:
        pipeline = EventFilterPipeline(
            SensorGeometry(4, 3), [TemporalRangeFilter(1_010, 1_020)]
        )
        controller = ReplayNavigationController(
            self._reader(), filter_pipeline=pipeline
        )
        result = controller.scrub(1_030)
        self.assertIsNotNone(result.filter_result)
        assert result.filter_result is not None
        np.testing.assert_array_equal(result.filter_result.events.t, [1_010])
        self.assertEqual(result.filter_result.input_count, 4)
        self.assertEqual(result.filter_result.retained_count, 1)
        self.assertEqual(result.filter_result.rejected_count, 3)
        self.assertEqual(result.filter_result.stages[0].rejected_count, 3)
        trigger_result = controller.scrub(1_500)
        self.assertIsNotNone(trigger_result.filter_result)
        assert trigger_result.filter_result is not None
        self.assertIs(trigger_result.filter_result.triggers, trigger_result.packet[1])
        np.testing.assert_array_equal(trigger_result.triggers.t, [1_005, 1_015])
        self._assert_recording_unchanged()

    def test_step_walks_sensor_index_and_holds_at_edges(self) -> None:
        controller = ReplayNavigationController(self._reader())
        first = controller.step(NavigationDirection.FORWARD)
        self.assertEqual(first.timeline_index, 0)
        self.assertTrue(first.at_boundary)
        self.assertEqual(first.packet_end_sensor_time_us, 1_030)
        middle = controller.step(NavigationDirection.FORWARD)
        self.assertEqual(middle.timeline_index, 1)
        self.assertFalse(middle.at_boundary)
        self.assertEqual(middle.packet_start_sensor_time_us, 1_005)
        last = controller.step(NavigationDirection.FORWARD)
        self.assertEqual(last.timeline_index, 2)
        self.assertTrue(last.at_boundary)
        self.assertEqual(last.packet_end_sensor_time_us, 2_030)
        held = controller.step(NavigationDirection.FORWARD)
        self.assertEqual(held.timeline_index, 2)
        self.assertTrue(held.at_boundary)
        back = controller.step(NavigationDirection.BACKWARD)
        self.assertEqual(back.timeline_index, 1)
        self.assertTrue(back.reset_temporal_state)
        start = controller.step(NavigationDirection.BACKWARD)
        self.assertEqual(start.timeline_index, 0)
        self.assertTrue(start.at_boundary)
        held_start = controller.step(NavigationDirection.BACKWARD)
        self.assertEqual(held_start.timeline_index, 0)
        self.assertTrue(held_start.at_boundary)
        self._assert_recording_unchanged()

    def test_pause_and_resume_are_explicit_without_blocking_navigation(self) -> None:
        controller = ReplayNavigationController(self._reader())
        self.assertFalse(controller.state.paused)
        paused = controller.pause()
        self.assertTrue(paused.paused)
        result = controller.scrub(1_010)
        self.assertTrue(result.paused)
        self.assertEqual(result.sensor_time_us, 1_010)
        resumed = controller.resume()
        self.assertFalse(resumed.paused)
        self._assert_recording_unchanged()

    def test_random_scrubs_and_backward_movements_remain_bounded(self) -> None:
        reader = self._reader(max_cache_bytes=128)
        controller = ReplayNavigationController(reader)
        generator = random.Random(71_109)
        targets = [generator.randint(1_000, 2_030) for _ in range(40)]
        for target in targets:
            result = controller.scrub(target)
            self.assertEqual(result.sensor_time_us, target)
            self.assertGreaterEqual(result.timeline_index, 0)
            self.assertLess(result.timeline_index, result.timeline_count)
            self.assertLessEqual(reader.cache_bytes, 128)
        self.assertTrue(any(left > right for left, right in zip(targets, targets[1:])))
        self._assert_recording_unchanged()

    def test_temporal_reset_for_backward_and_generation_changes(self) -> None:
        pipeline = EventFilterPipeline(
            SensorGeometry(4, 3), [PerPixelRefractoryFilter(100)]
        )
        controller = ReplayNavigationController(
            self._reader(), filter_pipeline=pipeline
        )
        first = controller.scrub(1_030)
        self.assertTrue(first.reset_temporal_state)
        self.assertEqual(first.events.count, 1)
        controller.step(NavigationDirection.FORWARD)
        last = controller.step(NavigationDirection.FORWARD)
        self.assertEqual(last.timeline_index, 2)
        controller.step(NavigationDirection.BACKWARD)
        moved_back = controller.step(NavigationDirection.BACKWARD)
        self.assertTrue(moved_back.reset_temporal_state)
        controller.set_source_generation(9)
        controller.set_source_generation(0)
        generation_reset = controller.step(NavigationDirection.FORWARD)
        self.assertTrue(generation_reset.reset_temporal_state)
        self.assertEqual(controller.state.source_generation, 0)
        self._assert_recording_unchanged()

    def test_cancellation_is_observed_before_indexed_read(self) -> None:
        cancel_event = threading.Event()
        cancel_event.set()
        with self.assertRaises(ReplayCancelled):
            self._reader(cancel_event=cancel_event)
        reader = self._reader()
        controller = ReplayNavigationController(reader)
        reader.cancel()
        with self.assertRaises(ReplayCancelled):
            controller.scrub(1_010)
        self._assert_recording_unchanged()

    def test_explicit_cache_limit_and_closed_reader(self) -> None:
        reader = self._reader(max_cache_bytes=0)
        controller = ReplayNavigationController(reader)
        controller.scrub(1_010)
        self.assertEqual(reader.cache_bytes, 0)
        reader.close()
        with self.assertRaises(ValueError):
            controller.scrub(1_020)
        self._assert_recording_unchanged()

    def test_multi_chunk_recording_random_seeks_keep_cache_bounded(self) -> None:
        path = pathlib.Path(self.temporary_directory.name) / "multi-chunk.mcap"
        sink = RecordingSink(
            path, "Large navigation fixture", "multi-chunk", 64, 32, "synthetic"
        )
        event_count = 70_000
        offsets = np.arange(event_count, dtype=np.uint64)
        starts = [50_000 + batch_index * 100_000 for batch_index in range(4)]
        for batch_index, start in enumerate(starts):
            events = EventBatch(
                offsets + start,
                (offsets % 64).astype(np.uint16),
                (offsets % 32).astype(np.uint16),
                (offsets % 2).astype(np.bool_),
            )
            sink.submit("/events", int(events.t[-1]), events.encode())
        sink.finish()
        before_hash = self._hash_file(path)
        reader = IndexedMcapReader(path, max_cache_bytes=96 * 1024)
        self.assertGreaterEqual(reader.bounds.chunk_count, 2)
        controller = ReplayNavigationController(reader)
        generator = random.Random(91_337)
        for _ in range(24):
            batch_index = generator.randrange(len(starts))
            target = starts[batch_index] + generator.randrange(event_count)
            result = controller.scrub(target)
            self.assertEqual(result.sensor_time_us, target)
            self.assertEqual(result.packet_start_sensor_time_us, starts[batch_index])
            self.assertLessEqual(reader.cache_bytes, 96 * 1024)
        self.assertEqual(self._hash_file(path), before_hash)


if __name__ == "__main__":
    unittest.main()
