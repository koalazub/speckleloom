from __future__ import annotations

import hashlib
import json
import os
import struct
import tempfile
import threading
import unittest
from pathlib import Path

import numpy as np
from mcap.reader import make_reader
from mcap.writer import CompressionType, Writer

import capture_data
import capture_replay
import event_filters
import recording_clips
import replay_navigation
from capture_data import EventBatch, RecordingSink, TriggerBatch
from recording_clips import (
    ClipExportBudgetExceeded,
    ClipExportCancelled,
    ClipExportLimits,
    export_mcap_clip,
)

SCRATCH_DIR = Path(tempfile.gettempdir())
UINT64_MAX = (1 << 64) - 1
UINT64_SPACE = 1 << 64
EVENT_RECORDS = np.dtype(
    [("dt_us", "<u4"), ("x", "<u2"), ("y", "<u2"), ("polarity", "u1"), ("pad", "u1")]
)
TRIGGER_RECORDS = np.dtype([("t_us", "<u8"), ("id", "u1"), ("rising", "u1")])


def _write_recording(path: Path) -> None:
    timestamps = np.array([1, 10, 11, 99, 100, 199, 200, 201], dtype=np.uint64)
    indices = np.arange(len(timestamps), dtype=np.uint16)
    events_first = EventBatch(
        timestamps[:4],
        indices[:4],
        (indices[:4] % 6).astype(np.uint16),
        np.array([False, True, False, True], dtype=np.bool_),
    )
    events_second = EventBatch(
        timestamps[4:],
        indices[4:],
        (indices[4:] % 6).astype(np.uint16),
        np.array([True, False, True, False], dtype=np.bool_),
    )
    triggers = TriggerBatch(
        np.array([1, 10, 99, 199, 200, 250], dtype=np.uint64),
        np.array([3, 7, 9, 11, 13, 15], dtype=np.uint8),
        np.array([True, False, True, False, True, False], dtype=np.bool_),
    )
    sink = RecordingSink(path, "Clip fixture", "clip-fixture-serial", 8, 6, "synthetic")
    sink.submit("/events", int(events_first.t[-1]), events_first.encode())
    sink.submit("/triggers", int(triggers.t[-1]), triggers.encode())
    sink.submit("/events", int(events_second.t[-1]), events_second.encode())
    sink.finish()


def _add_configuration_snapshot(source: Path, destination: Path) -> None:
    with source.open("rb") as source_stream:
        reader = make_reader(source_stream, validate_crcs=True)
        summary = reader.get_summary()
        if summary is None:
            raise AssertionError("RecordingSink fixture has no summary")
        metadata = list(reader.iter_metadata())
        attachments = list(reader.iter_attachments())
        with destination.open("xb") as output_stream:
            writer = Writer(
                output_stream,
                chunk_size=capture_data.MCAP_CHUNK_SIZE,
                compression=CompressionType.ZSTD,
            )
            writer.start(profile="", library="RecordingSink metadata fixture")
            schema_ids = {
                schema.id: writer.register_schema(
                    schema.name, schema.encoding, schema.data
                )
                for schema in summary.schemas.values()
            }
            channel_ids = {
                channel.id: writer.register_channel(
                    channel.topic,
                    channel.message_encoding,
                    schema_ids[channel.schema_id],
                )
                for channel in summary.channels.values()
            }
            for item in metadata:
                writer.add_metadata(item.name, item.metadata)
            writer.add_metadata(
                "configuration_snapshot_sensor",
                {"bias_setting": "fixture-fixed", "origin": "RecordingSink fixture"},
            )
            for item in attachments:
                writer.add_attachment(
                    item.create_time,
                    item.log_time,
                    item.name,
                    item.media_type,
                    item.data,
                )
            for _schema, channel, message in reader.iter_messages(log_time_order=False):
                writer.add_message(
                    channel_ids[channel.id],
                    message.log_time,
                    message.data,
                    message.publish_time,
                    sequence=message.sequence,
                )
            writer.finish()
            output_stream.flush()
            os.fsync(output_stream.fileno())


def _read_primary(path: Path):
    events: list[tuple[int, int, int, int]] = []
    triggers: list[tuple[int, int, int]] = []
    with path.open("rb") as stream:
        reader = make_reader(stream, validate_crcs=True)
        summary = reader.get_summary()
        if summary is None:
            raise AssertionError("MCAP output has no finalized summary")
        metadata = {item.name: dict(item.metadata) for item in reader.iter_metadata()}
        attachments = {item.name: item for item in reader.iter_attachments()}
        message_count = 0
        for _schema, channel, message in reader.iter_messages(log_time_order=False):
            message_count += 1
            if channel.topic == "/events":
                if len(message.data) < 16 or message.data[:4] != b"EVB1":
                    raise AssertionError(
                        "independent reader found invalid event payload"
                    )
                count, start = struct.unpack_from("<IQ", message.data, 4)
                if len(message.data) != 16 + count * EVENT_RECORDS.itemsize:
                    raise AssertionError(
                        "independent reader found inconsistent event length"
                    )
                records = np.frombuffer(message.data, dtype=EVENT_RECORDS, offset=16)
                if np.any(records["pad"] != 0) or np.any(records["polarity"] > 1):
                    raise AssertionError(
                        "independent reader found invalid event fields"
                    )
                events.extend(
                    (
                        int(record["dt_us"]) + start,
                        int(record["x"]),
                        int(record["y"]),
                        int(record["polarity"]),
                    )
                    for record in records
                )
            elif channel.topic == "/triggers":
                if len(message.data) < 8 or message.data[:4] != b"TRG1":
                    raise AssertionError(
                        "independent reader found invalid trigger payload"
                    )
                count = struct.unpack_from("<I", message.data, 4)[0]
                if len(message.data) != 8 + count * TRIGGER_RECORDS.itemsize:
                    raise AssertionError(
                        "independent reader found inconsistent trigger length"
                    )
                records = np.frombuffer(message.data, dtype=TRIGGER_RECORDS, offset=8)
                if np.any(records["rising"] > 1):
                    raise AssertionError(
                        "independent reader found invalid trigger fields"
                    )
                triggers.extend(
                    (int(record["t_us"]), int(record["id"]), int(record["rising"]))
                    for record in records
                )
        if summary.statistics is None:
            raise AssertionError("MCAP output has no finalized statistics")
        if summary.statistics.message_count != message_count:
            raise AssertionError("MCAP summary message count differs from readback")
    return events, triggers, metadata, attachments, summary


def _event_hash(events: list[tuple[int, int, int, int]]) -> str:
    digest = hashlib.sha256()
    for timestamp, x, y, polarity in events:
        digest.update(struct.pack("<QHHB", timestamp, x, y, polarity))
    return digest.hexdigest()


def _trigger_hash(triggers: list[tuple[int, int, int]]) -> str:
    digest = hashlib.sha256()
    for timestamp, edge_id, rising in triggers:
        digest.update(struct.pack("<QBB", timestamp, edge_id, rising))
    return digest.hexdigest()


def _file_hash(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


class RecordingClipTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary_directory = tempfile.TemporaryDirectory(
            dir=SCRATCH_DIR, prefix="recording-clips-test-"
        )
        self.root = Path(self.temporary_directory.name)

    def tearDown(self) -> None:
        self.temporary_directory.cleanup()

    def test_recordingsink_half_open_clip_independent_crc_count_hash_readback(self):
        base = self.root / "capture µ with spaces.mcap"
        source = self.root / "capture µ with spaces and snapshot.mcap"
        output = self.root / "selected clip Δ [10,200).mcap"
        _write_recording(base)
        _add_configuration_snapshot(base, source)
        source_events, source_triggers, source_metadata, source_attachments, _ = (
            _read_primary(source)
        )
        source_hash = _file_hash(source)
        expected_events = [record for record in source_events if 10 <= record[0] < 200]
        expected_triggers = [
            record for record in source_triggers if 10 <= record[0] < 200
        ]

        result = export_mcap_clip(source, 10, 200, output)

        actual_events, actual_triggers, metadata, attachments, summary = _read_primary(
            output
        )
        self.assertEqual(actual_events, expected_events)
        self.assertEqual(actual_triggers, expected_triggers)
        self.assertEqual(_event_hash(actual_events), _event_hash(expected_events))
        self.assertEqual(
            _trigger_hash(actual_triggers), _trigger_hash(expected_triggers)
        )
        message_evidence = []
        channel_message_counts = {"/events": 0, "/triggers": 0}
        with output.open("rb") as output_stream:
            output_reader = make_reader(output_stream, validate_crcs=True)
            output_summary = output_reader.get_summary()
            if output_summary is None or output_summary.statistics is None:
                raise AssertionError(
                    "independent MCAP evidence read lacks final statistics"
                )
            for _schema, channel, message in output_reader.iter_messages(
                log_time_order=False
            ):
                if channel.topic == "/events":
                    count, start = struct.unpack_from("<IQ", message.data, 4)
                    records = np.frombuffer(
                        message.data, dtype=EVENT_RECORDS, offset=16
                    )
                    sensor_timestamps = tuple(
                        start + int(record["dt_us"]) for record in records
                    )
                elif channel.topic == "/triggers":
                    count = struct.unpack_from("<I", message.data, 4)[0]
                    records = np.frombuffer(
                        message.data, dtype=TRIGGER_RECORDS, offset=8
                    )
                    sensor_timestamps = tuple(int(value) for value in records["t_us"])
                else:
                    raise AssertionError(
                        f"unexpected clip data channel {channel.topic}"
                    )
                channel_message_counts[channel.topic] += 1
                message_evidence.append(
                    (
                        channel.topic,
                        message.sequence,
                        message.log_time,
                        message.publish_time,
                        len(message.data),
                        count,
                        sensor_timestamps,
                    )
                )
            reported_channel_counts = {
                channel.topic: output_summary.statistics.channel_message_counts.get(
                    channel.id, 0
                )
                for channel in output_summary.channels.values()
            }
        self.assertEqual(
            [
                (topic, sequence, payload_bytes, count, timestamps)
                for topic, sequence, _log_time, _publish_time, payload_bytes, count, timestamps in message_evidence
            ],
            [
                ("/triggers", 0, 28, 2, (10, 99)),
                ("/events", 1, 46, 3, (10, 11, 99)),
                ("/triggers", 2, 18, 1, (199,)),
                ("/events", 3, 36, 2, (100, 199)),
            ],
        )
        self.assertTrue(
            all(
                log_time == publish_time
                for _topic, _sequence, log_time, publish_time, *_ in message_evidence
            )
        )
        self.assertEqual(channel_message_counts, {"/events": 2, "/triggers": 2})
        self.assertEqual(
            reported_channel_counts,
            {"/events": 2, "/triggers": 2, "/dsp/rates": 0, "/dsp/frames": 0},
        )
        self.assertEqual(output_summary.statistics.message_count, len(message_evidence))
        self.assertEqual(result.events_written, 5)
        self.assertEqual(result.triggers_written, 3)
        self.assertEqual(metadata["run_stats"]["events_total"], "5")
        self.assertEqual(metadata["run_stats"]["triggers_total"], "3")
        self.assertNotEqual(
            metadata["run_stats"]["events_total"],
            source_metadata["run_stats"]["events_total"],
        )
        self.assertEqual(
            metadata["run_stats"]["derived_rate_error"],
            "derived_channels_omitted_for_clip",
        )
        self.assertEqual(metadata["bench"], source_metadata["bench"])
        self.assertEqual(
            metadata["configuration_snapshot_sensor"],
            {
                "bias_setting": "fixture-fixed",
                "origin": "RecordingSink fixture",
            },
        )
        provenance = metadata["clip_provenance"]
        self.assertEqual(provenance["clip_type"], "original_unfiltered")
        self.assertEqual(provenance["selection_start_sensor_time_us"], "10")
        self.assertEqual(provenance["selection_end_sensor_time_us_exclusive"], "200")
        self.assertEqual(
            provenance["selection_semantics"], "start_inclusive_end_exclusive"
        )
        self.assertEqual(provenance["input_path"], str(source.resolve()))
        self.assertEqual(
            provenance["source_capture_id"], source_metadata["bench"]["capture_id"]
        )
        self.assertEqual(provenance["applied_filters_json"], "[]")
        self.assertEqual(provenance["input_size_bytes"], str(source.stat().st_size))
        self.assertEqual(provenance["input_inode"], str(source.stat().st_ino))
        self.assertEqual(
            attachments["device.pcapmsg"].data,
            source_attachments["device.pcapmsg"].data,
        )
        self.assertEqual(summary.statistics.message_count, 4)
        self.assertEqual(_file_hash(source), source_hash)
        self.assertEqual(output.stat().st_size, result.output_file_bytes)
        packets, device = capture_replay.open_replay(output)
        self.assertEqual((device.width, device.height), (8, 6))
        replayed_events = []
        replayed_triggers = []
        for event_batch, trigger_batch, _frame in packets:
            replayed_events.extend(
                zip(
                    (int(value) for value in event_batch.t),
                    (int(value) for value in event_batch.x),
                    (int(value) for value in event_batch.y),
                    (int(value) for value in event_batch.on),
                    strict=True,
                )
            )
            replayed_triggers.extend(
                zip(
                    (int(value) for value in trigger_batch.t),
                    (int(value) for value in trigger_batch.ids),
                    (int(value) for value in trigger_batch.rising),
                    strict=True,
                )
            )
        self.assertEqual(replayed_events, expected_events)
        self.assertEqual(replayed_triggers, expected_triggers)

    def test_empty_valid_interval_finalizes_zero_counts(self):
        source = self.root / "source.mcap"
        output = self.root / "empty clip.mcap"
        _write_recording(source)

        result = export_mcap_clip(source, 300, 400, output)

        events, triggers, metadata, _attachments, summary = _read_primary(output)
        self.assertEqual(events, [])
        self.assertEqual(triggers, [])
        self.assertEqual(result.events_written, 0)
        self.assertEqual(result.triggers_written, 0)
        self.assertEqual(metadata["run_stats"]["events_total"], "0")
        self.assertEqual(metadata["run_stats"]["triggers_total"], "0")
        self.assertEqual(summary.statistics.message_count, 0)
        packets, _device = capture_replay.open_replay(output)
        self.assertEqual(list(packets), [])

    def test_uint64_space_exclusive_end_includes_maximum_sensor_timestamp(self):
        source = self.root / "maximum timestamp.mcap"
        output = self.root / "maximum clip.mcap"
        event = EventBatch(
            np.array([UINT64_MAX], dtype=np.uint64),
            np.array([2], dtype=np.uint16),
            np.array([3], dtype=np.uint16),
            np.array([True], dtype=np.bool_),
        )
        trigger = TriggerBatch(
            np.array([UINT64_MAX], dtype=np.uint64),
            np.array([37], dtype=np.uint8),
            np.array([False], dtype=np.bool_),
        )
        sink = RecordingSink(
            source, "Maximum fixture", "maximum-serial", 8, 6, "synthetic"
        )
        sink.submit("/events", UINT64_MAX, event.encode())
        sink.submit("/triggers", UINT64_MAX, trigger.encode())
        sink.finish()

        export_mcap_clip(source, UINT64_MAX, UINT64_SPACE, output)

        events, triggers, metadata, _attachments, _summary = _read_primary(output)
        self.assertEqual(events, [(UINT64_MAX, 2, 3, 1)])
        self.assertEqual(triggers, [(UINT64_MAX, 37, 0)])
        self.assertEqual(
            metadata["clip_provenance"]["selection_end_sensor_time_us_exclusive"],
            str(UINT64_SPACE),
        )

    def test_invalid_intervals_are_rejected_without_output(self):
        source = self.root / "source.mcap"
        _write_recording(source)
        invalid_ranges = (
            (10, 10),
            (11, 10),
            (-1, 10),
            (0, UINT64_SPACE + 1),
            (True, 10),
            (0, False),
        )
        for index, (start, end) in enumerate(invalid_ranges):
            output = self.root / f"invalid-{index}.mcap"
            with (
                self.subTest(start=start, end=end),
                self.assertRaises((TypeError, ValueError)),
            ):
                export_mcap_clip(source, start, end, output)
            self.assertFalse(output.exists())

    def test_existing_output_and_input_alias_are_never_overwritten(self):
        source = self.root / "source.mcap"
        _write_recording(source)
        source_hash = _file_hash(source)
        output = self.root / "already exists.mcap"
        original = b"existing output remains byte-for-byte"
        output.write_bytes(original)
        with self.assertRaises(FileExistsError):
            export_mcap_clip(source, 10, 200, output)
        self.assertEqual(output.read_bytes(), original)
        with self.assertRaises(ValueError):
            export_mcap_clip(source, 10, 200, source)
        self.assertEqual(_file_hash(source), source_hash)
        self.assertEqual(list(self.root.glob(".*.partial")), [])

    def test_cancellation_after_payload_write_removes_partial_output(self):
        source = self.root / "source.mcap"
        output = self.root / "cancelled clip.mcap"
        _write_recording(source)
        source_hash = _file_hash(source)
        cancellation = threading.Event()
        progress = []

        def cancel_after_write(update) -> None:
            progress.append(update)
            if update.output_payload_bytes:
                cancellation.set()

        with self.assertRaises(ClipExportCancelled):
            export_mcap_clip(
                source,
                10,
                200,
                output,
                cancel_event=cancellation,
                on_progress=cancel_after_write,
            )
        self.assertTrue(progress)
        self.assertGreater(progress[-1].output_payload_bytes, 0)
        self.assertFalse(output.exists())
        self.assertEqual(list(self.root.glob(f".{output.name}.*.partial")), [])
        self.assertEqual(_file_hash(source), source_hash)

    def test_input_decoded_and_output_payload_budgets_are_enforced(self):
        source = self.root / "budget source.mcap"
        _write_recording(source)
        budgets = (
            ClipExportLimits(max_input_bytes=source.stat().st_size - 1),
            ClipExportLimits(max_decoded_sensor_bytes=1),
            ClipExportLimits(max_output_payload_bytes=1),
        )
        for index, limits in enumerate(budgets):
            output = self.root / f"budget-{index}.mcap"
            with self.subTest(index=index), self.assertRaises(ClipExportBudgetExceeded):
                export_mcap_clip(source, 10, 200, output, limits=limits)
            self.assertFalse(output.exists())
            self.assertEqual(list(self.root.glob(f".{output.name}.*.partial")), [])

    def test_filtered_clip_uses_actual_api_and_time_selects_triggers_independently(
        self,
    ):
        source = self.root / "filtered source.mcap"
        output = self.root / "filtered result.mcap"
        _write_recording(source)
        self.assertIs(recording_clips.event_filters, event_filters)
        self.assertIs(
            replay_navigation.EventFilterPipeline, event_filters.EventFilterPipeline
        )
        self.assertEqual(
            Path(event_filters.__file__).resolve(),
            Path(__file__).resolve().with_name("event_filters.py"),
        )
        self.assertIs(
            type(event_filters.SensorGeometry(8, 6)), event_filters.SensorGeometry
        )
        self.assertIs(
            type(event_filters.PolarityFilter(include_on=True, include_off=False)),
            event_filters.PolarityFilter,
        )
        source_events, source_triggers, _metadata, _attachments, _summary = (
            _read_primary(source)
        )
        source_hash = _file_hash(source)
        expected_events = [
            record
            for record in source_events
            if 10 <= record[0] < 200 and record[3] == 1
        ]
        expected_triggers = [
            record for record in source_triggers if 10 <= record[0] < 200
        ]

        result = export_mcap_clip(
            source,
            10,
            200,
            output,
            filter_api=event_filters,
            filter_specs=(
                event_filters.PolarityFilter(include_on=True, include_off=False),
            ),
        )

        actual_events, actual_triggers, metadata, _attachments, _summary = (
            _read_primary(output)
        )
        self.assertEqual(actual_events, expected_events)
        self.assertEqual(actual_triggers, expected_triggers)
        self.assertEqual(result.clip_type, "derived_filtered")
        self.assertEqual(metadata["clip_provenance"]["clip_type"], "derived_filtered")
        applied = json.loads(metadata["clip_provenance"]["applied_filters_json"])
        self.assertEqual(
            applied,
            [
                {
                    "name": "PolarityFilter",
                    "parameters": {"include_off": False, "include_on": True},
                }
            ],
        )
        self.assertEqual(_file_hash(source), source_hash)

    def test_filtered_temporal_state_starts_at_clip_and_triggers_are_independent(self):
        source = self.root / "stateful filter source.mcap"
        output = self.root / "stateful filter clip.mcap"
        events = EventBatch(
            np.array([90, 105], dtype=np.uint64),
            np.array([2, 2], dtype=np.uint16),
            np.array([3, 3], dtype=np.uint16),
            np.array([False, True], dtype=np.bool_),
        )
        triggers = TriggerBatch(
            np.array([90, 105], dtype=np.uint64),
            np.array([21, 22], dtype=np.uint8),
            np.array([False, True], dtype=np.bool_),
        )
        sink = RecordingSink(
            source, "Stateful clip fixture", "stateful-serial", 8, 6, "synthetic"
        )
        sink.submit("/events", 105, events.encode())
        sink.submit("/triggers", 105, triggers.encode())
        sink.finish()

        export_mcap_clip(
            source,
            100,
            110,
            output,
            filter_api=event_filters,
            filter_specs=(event_filters.PerPixelRefractoryFilter(refractory_us=20),),
        )

        actual_events, actual_triggers, metadata, _attachments, _summary = (
            _read_primary(output)
        )
        self.assertEqual(actual_events, [(105, 2, 3, 1)])
        self.assertEqual(actual_triggers, [(105, 22, 1)])
        applied = json.loads(metadata["clip_provenance"]["applied_filters_json"])
        self.assertEqual(applied[0]["name"], "PerPixelRefractoryFilter")
        self.assertEqual(applied[0]["parameters"], {"refractory_us": 20})

    def test_recordingsink_navigation_reset_and_clip_exports_read_back(self):
        source_directory = Path(__file__).resolve().parent
        for module in (
            capture_data,
            capture_replay,
            event_filters,
            recording_clips,
            replay_navigation,
        ):
            self.assertEqual(Path(module.__file__).resolve().parent, source_directory)
        base = self.root / "compatibility RecordingSink.mcap"
        source = self.root / "compatibility recording with configuration.mcap"
        original_output = self.root / "original clip [100,140).mcap"
        derived_output = self.root / "derived clip [100,140).mcap"
        malformed_output = self.root / "malformed derived clip.mcap"
        wrong_api_output = self.root / "wrong api derived clip.mcap"
        first_events = EventBatch(
            np.array([90, 105], dtype=np.uint64),
            np.array([2, 2], dtype=np.uint16),
            np.array([3, 3], dtype=np.uint16),
            np.array([False, True], dtype=np.bool_),
        )
        second_events = EventBatch(
            np.array([115, 120, 150], dtype=np.uint64),
            np.array([2, 2, 2], dtype=np.uint16),
            np.array([3, 3, 3], dtype=np.uint16),
            np.array([True, False, True], dtype=np.bool_),
        )
        triggers = TriggerBatch(
            np.array([95, 100, 110, 125, 139, 140], dtype=np.uint64),
            np.array([1, 2, 3, 4, 5, 6], dtype=np.uint8),
            np.array([True, False, True, False, True, False], dtype=np.bool_),
        )
        sink = RecordingSink(
            base,
            "Compatibility chain fixture",
            "compatibility-chain-serial",
            8,
            6,
            "synthetic",
        )
        sink.submit("/events", int(first_events.t[-1]), first_events.encode())
        sink.submit("/triggers", int(triggers.t[-1]), triggers.encode())
        sink.submit("/events", int(second_events.t[-1]), second_events.encode())
        sink.finish()
        _add_configuration_snapshot(base, source)
        source_events, source_triggers, source_metadata, source_attachments, _ = (
            _read_primary(source)
        )
        self.assertEqual(
            source_events,
            [
                (90, 2, 3, 0),
                (105, 2, 3, 1),
                (115, 2, 3, 1),
                (120, 2, 3, 0),
                (150, 2, 3, 1),
            ],
        )
        self.assertEqual(
            source_triggers,
            [
                (95, 1, 1),
                (100, 2, 0),
                (110, 3, 1),
                (125, 4, 0),
                (139, 5, 1),
                (140, 6, 0),
            ],
        )
        source_hash = _file_hash(source)
        source_configuration = source_metadata["configuration_snapshot_sensor"]
        reader = replay_navigation.IndexedMcapReader(source)
        navigation_pipeline = event_filters.EventFilterPipeline(
            event_filters.SensorGeometry(8, 6),
            (event_filters.PerPixelRefractoryFilter(20),),
        )
        controller = replay_navigation.ReplayNavigationController(
            reader, filter_pipeline=navigation_pipeline, source_generation=4
        )
        try:
            first_navigation = controller.step(
                replay_navigation.NavigationDirection.FORWARD
            )
            np.testing.assert_array_equal(first_navigation.events.t, [90])
            self.assertIsNotNone(first_navigation.filter_result)
            assert first_navigation.filter_result is not None
            self.assertIs(
                first_navigation.filter_result.triggers, first_navigation.triggers
            )
            controller.set_source_generation(5)
            trigger_navigation = controller.step(
                replay_navigation.NavigationDirection.FORWARD
            )
            self.assertTrue(trigger_navigation.reset_temporal_state)
            self.assertIsNotNone(trigger_navigation.filter_result)
            assert trigger_navigation.filter_result is not None
            self.assertIs(
                trigger_navigation.filter_result.triggers, trigger_navigation.triggers
            )
            np.testing.assert_array_equal(
                trigger_navigation.triggers.t, [95, 100, 110, 125, 139, 140]
            )
            second_navigation = controller.step(
                replay_navigation.NavigationDirection.FORWARD
            )
            np.testing.assert_array_equal(second_navigation.events.t, [115, 150])
            self.assertFalse(second_navigation.reset_temporal_state)
            self.assertEqual(controller.state.source_generation, 5)
        finally:
            reader.close()

        with self.assertRaisesRegex(TypeError, "tested event_filters dataclass"):
            export_mcap_clip(
                source,
                100,
                140,
                malformed_output,
                filter_api=event_filters,
                filter_specs=(object(),),
            )
        with self.assertRaisesRegex(ValueError, "imported event_filters API"):
            export_mcap_clip(
                source,
                100,
                140,
                wrong_api_output,
                filter_api=replay_navigation,
                filter_specs=(event_filters.PerPixelRefractoryFilter(20),),
            )
        self.assertFalse(malformed_output.exists())
        self.assertFalse(wrong_api_output.exists())

        original_result = export_mcap_clip(source, 100, 140, original_output)
        derived_result = export_mcap_clip(
            source,
            100,
            140,
            derived_output,
            filter_api=event_filters,
            filter_specs=(event_filters.PerPixelRefractoryFilter(20),),
            source_generation=5,
        )
        (
            original_events,
            original_triggers,
            original_metadata,
            original_attachments,
            original_summary,
        ) = _read_primary(original_output)
        (
            derived_events,
            derived_triggers,
            derived_metadata,
            derived_attachments,
            derived_summary,
        ) = _read_primary(derived_output)
        expected_original_events = [(105, 2, 3, 1), (115, 2, 3, 1), (120, 2, 3, 0)]
        expected_triggers = [(100, 2, 0), (110, 3, 1), (125, 4, 0), (139, 5, 1)]
        expected_derived_events = [(105, 2, 3, 1)]
        self.assertEqual(original_events, expected_original_events)
        self.assertEqual(derived_events, expected_derived_events)
        self.assertEqual(original_triggers, expected_triggers)
        self.assertEqual(derived_triggers, expected_triggers)
        self.assertEqual(
            _event_hash(original_events), _event_hash(expected_original_events)
        )
        self.assertEqual(
            _event_hash(derived_events), _event_hash(expected_derived_events)
        )
        self.assertEqual(
            _trigger_hash(original_triggers), _trigger_hash(expected_triggers)
        )
        self.assertEqual(
            _trigger_hash(derived_triggers), _trigger_hash(expected_triggers)
        )
        self.assertEqual(original_result.clip_type, "original_unfiltered")
        self.assertEqual(derived_result.clip_type, "derived_filtered")
        self.assertEqual(original_result.events_written, 3)
        self.assertEqual(derived_result.events_written, 1)
        self.assertEqual(original_result.triggers_written, 4)
        self.assertEqual(derived_result.triggers_written, 4)
        for metadata, summary, event_total, message_total, event_messages in (
            (original_metadata, original_summary, "3", 4, 2),
            (derived_metadata, derived_summary, "1", 4, 2),
        ):
            self.assertEqual(metadata["run_stats"]["events_total"], event_total)
            self.assertEqual(metadata["run_stats"]["triggers_total"], "4")
            self.assertEqual(
                metadata["configuration_snapshot_sensor"], source_configuration
            )
            self.assertEqual(metadata["bench"], source_metadata["bench"])
            self.assertEqual(summary.statistics.message_count, message_total)
            self.assertEqual(
                {
                    channel.topic: summary.statistics.channel_message_counts.get(
                        channel.id, 0
                    )
                    for channel in summary.channels.values()
                },
                {
                    "/events": event_messages,
                    "/triggers": 2,
                    "/dsp/rates": 0,
                    "/dsp/frames": 0,
                },
            )
        for metadata in (original_metadata, derived_metadata):
            provenance = metadata["clip_provenance"]
            self.assertEqual(provenance["selection_start_sensor_time_us"], "100")
            self.assertEqual(
                provenance["selection_end_sensor_time_us_exclusive"], "140"
            )
            self.assertEqual(
                provenance["selection_semantics"], "start_inclusive_end_exclusive"
            )
            self.assertEqual(provenance["input_path"], str(source.resolve()))
            self.assertEqual(
                provenance["source_capture_id"], source_metadata["bench"]["capture_id"]
            )
        self.assertEqual(
            original_metadata["clip_provenance"]["clip_type"], "original_unfiltered"
        )
        self.assertEqual(
            original_metadata["clip_provenance"]["applied_filters_json"], "[]"
        )
        self.assertEqual(
            derived_metadata["clip_provenance"]["clip_type"], "derived_filtered"
        )
        self.assertEqual(
            json.loads(derived_metadata["clip_provenance"]["applied_filters_json"]),
            [
                {
                    "name": "PerPixelRefractoryFilter",
                    "parameters": {"refractory_us": 20},
                }
            ],
        )
        self.assertEqual(
            original_attachments["device.pcapmsg"].data,
            source_attachments["device.pcapmsg"].data,
        )
        self.assertEqual(
            derived_attachments["device.pcapmsg"].data,
            source_attachments["device.pcapmsg"].data,
        )
        self.assertIn("completion.pcapmsg", original_attachments)
        self.assertIn("completion.pcapmsg", derived_attachments)
        self.assertEqual(_file_hash(source), source_hash)


if __name__ == "__main__":
    unittest.main()
