from __future__ import annotations

import dataclasses
import hashlib
import pathlib
import shutil
import struct
import sys
import tempfile
import threading
import unittest

import numpy as np
import zstandard
from mcap.reader import breakup_chunk, make_reader
from mcap.records import Chunk
from mcap.stream_reader import StreamReader
from mcap.writer import CompressionType, Writer

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

import capture_data
import capture_replay
import configuration
import recording_clips
from capture_data import EventBatch, RecordingSink, TriggerBatch
from capture_replay import open_replay
from event_pipeline import EventPipeline
from recording_configuration import (
    CONFIGURATION_STATE_ATTACHMENT,
    DEVICE_CAPABILITIES_ATTACHMENT,
    build_recording_configuration_snapshot,
    unavailable_recording_configuration,
)
from test_configuration import FIXTURE_STATE

EVENT_RECORDS = np.dtype(
    [("dt_us", "<u4"), ("x", "<u2"), ("y", "<u2"), ("polarity", "u1"), ("pad", "u1")]
)
TRIGGER_RECORDS = np.dtype([("t_us", "<u8"), ("id", "u1"), ("rising", "u1")])


def _digest_events(
    digest: object,
    timestamps: np.ndarray,
    x: np.ndarray,
    y: np.ndarray,
    polarity: np.ndarray,
) -> None:
    records = np.empty(
        len(timestamps),
        dtype=[("t", "<u8"), ("x", "<u2"), ("y", "<u2"), ("polarity", "u1")],
    )
    records["t"] = timestamps
    records["x"] = x
    records["y"] = y
    records["polarity"] = polarity
    digest.update(records.tobytes())


def _digest_triggers(
    digest: object, timestamps: np.ndarray, ids: np.ndarray, rising: np.ndarray
) -> None:
    records = np.empty(
        len(timestamps), dtype=[("t", "<u8"), ("id", "u1"), ("rising", "u1")]
    )
    records["t"] = timestamps
    records["id"] = ids
    records["rising"] = rising
    digest.update(records.tobytes())


def _event_batch(
    timestamps: np.ndarray, x: np.ndarray, y: np.ndarray, polarity: np.ndarray
) -> EventBatch:
    return EventBatch(timestamps, x, y, polarity)


def _record_fixture(
    path: pathlib.Path,
    count: int = 16,
    width: int = 32,
    height: int = 24,
    configuration_snapshot: object | None = None,
) -> tuple[list[EventBatch], TriggerBatch]:
    start = 100_000
    indices = np.arange(count, dtype=np.uint64)
    timestamps = start + indices * 10
    x = (indices * 7 % width).astype(np.uint16)
    y = (indices * 13 % height).astype(np.uint16)
    polarity = (indices % 3 != 0).astype(np.bool_)
    split = min(capture_data.MAX_BATCH_EVENTS, count - 1)
    events = [
        _event_batch(timestamps[:split], x[:split], y[:split], polarity[:split]),
        _event_batch(timestamps[split:], x[split:], y[split:], polarity[split:]),
    ]
    trigger_times = np.array(
        [start + 5, start + (split - 1) * 10, int(timestamps[-1]) + 5], dtype=np.uint64
    )
    triggers = TriggerBatch(
        trigger_times,
        np.array([0, 1, 2], dtype=np.uint8),
        np.array([1, 0, 1], dtype=np.bool_),
    )
    sink = RecordingSink(
        path,
        "Synthetic replay fixture",
        "fixture-serial",
        width,
        height,
        "synthetic",
        configuration_snapshot=configuration_snapshot,
    )
    sink.submit("/events", int(events[0].t[-1]), events[0].encode())
    sink.submit("/triggers", int(triggers.t[-1]), triggers.encode())
    sink.submit("/events", int(events[1].t[-1]), events[1].encode())
    sink.finish()
    return events, triggers


def _record_gap_fixture(path: pathlib.Path, width: int = 4, height: int = 3) -> None:
    first = EventBatch(
        np.array([100, 110], dtype=np.uint64),
        np.array([0, 1], dtype=np.uint16),
        np.array([0, 1], dtype=np.uint16),
        np.array([1, 0], dtype=np.bool_),
    )
    second = EventBatch(
        np.array([10**15, 10**15 + 10], dtype=np.uint64),
        np.array([2, 3], dtype=np.uint16),
        np.array([2, 0], dtype=np.uint16),
        np.array([1, 1], dtype=np.bool_),
    )
    sink = RecordingSink(
        path, "Synthetic gap fixture", "gap-fixture", width, height, "synthetic"
    )
    sink.submit("/events", 110, first.encode())
    sink.submit("/events", 10**15 + 10, second.encode())
    sink.finish()


def _raw_fingerprints(path: pathlib.Path) -> tuple[int, int, str, str, int, int]:
    event_hash = hashlib.sha256()
    trigger_hash = hashlib.sha256()
    event_count = 0
    trigger_count = 0
    first_event = 0
    last_event = 0
    with path.open("rb") as stream:
        reader = make_reader(stream, validate_crcs=True)
        for _schema, channel, message in reader.iter_messages(log_time_order=False):
            if channel.topic == "/events":
                if message.data[:4] != b"EVB1":
                    raise AssertionError(
                        "independent event decoder found a wrong encoding"
                    )
                count, start = struct.unpack_from("<IQ", message.data, 4)
                records = np.frombuffer(message.data, dtype=EVENT_RECORDS, offset=16)
                times = records["dt_us"].astype(np.uint64) + start
                _digest_events(
                    event_hash,
                    times,
                    records["x"],
                    records["y"],
                    records["polarity"] != 0,
                )
                event_count += count
                if count:
                    if not first_event:
                        first_event = int(times[0])
                    last_event = int(times[-1])
            elif channel.topic == "/triggers":
                if message.data[:4] != b"TRG1":
                    raise AssertionError(
                        "independent trigger decoder found a wrong encoding"
                    )
                count = struct.unpack_from("<I", message.data, 4)[0]
                records = np.frombuffer(message.data, dtype=TRIGGER_RECORDS, offset=8)
                _digest_triggers(
                    trigger_hash, records["t_us"], records["id"], records["rising"] != 0
                )
                trigger_count += count
    return (
        event_count,
        trigger_count,
        event_hash.hexdigest(),
        trigger_hash.hexdigest(),
        first_event,
        last_event,
    )


def _file_hash(path: pathlib.Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def _metadata_and_attachments(
    path: pathlib.Path,
) -> tuple[dict[str, dict[str, str]], dict[str, object]]:
    with path.open("rb") as stream:
        reader = make_reader(stream, validate_crcs=True)
        metadata = {item.name: dict(item.metadata) for item in reader.iter_metadata()}
        attachments = {item.name: item for item in reader.iter_attachments()}
    return metadata, attachments


def _rewrite_fixture(
    source: pathlib.Path,
    destination: pathlib.Path,
    *,
    channel_encoding: dict[str, str] | None = None,
    schema_data: dict[str, bytes] | None = None,
    missing_schema_topic: str | None = None,
    drop_attachment: str | None = None,
    event_magic: bytes | None = None,
    compression: CompressionType | str = "zstd",
    chunk_size: int = 1024 * 1024,
    metadata_records: list[tuple[str, dict[str, str]]] | None = None,
    extra_attachments: list[tuple[str, bytes]] | None = None,
    attachment_overrides: dict[str, bytes] | None = None,
) -> None:
    channel_encoding = channel_encoding or {}
    schema_data = schema_data or {}
    attachment_overrides = attachment_overrides or {}
    with source.open("rb") as stream:
        reader = make_reader(stream, validate_crcs=True)
        summary = reader.get_summary()
        if summary is None:
            raise AssertionError("RecordingSink fixture has no summary")
        metadata = list(reader.iter_metadata())
        attachments = list(reader.iter_attachments())
        with destination.open("wb") as output:
            writer = Writer(output, chunk_size=chunk_size, compression=compression)
            writer.start(profile="", library="replay test fixture")
            schema_ids: dict[int, int] = {}
            for schema in summary.schemas.values():
                schema_ids[schema.id] = writer.register_schema(
                    schema.name,
                    schema.encoding,
                    schema_data.get(schema.name, schema.data),
                )
            channel_ids: dict[int, int] = {}
            for channel in summary.channels.values():
                schema_id = (
                    0
                    if channel.topic == missing_schema_topic
                    else schema_ids[channel.schema_id]
                )
                channel_ids[channel.id] = writer.register_channel(
                    channel.topic,
                    channel_encoding.get(channel.topic, channel.message_encoding),
                    schema_id,
                )
            if metadata_records is None:
                for item in metadata:
                    writer.add_metadata(item.name, item.metadata)
            else:
                for name, values in metadata_records:
                    writer.add_metadata(name, values)
            for item in attachments:
                if item.name != drop_attachment:
                    writer.add_attachment(
                        item.create_time,
                        item.log_time,
                        item.name,
                        item.media_type,
                        attachment_overrides.get(item.name, item.data),
                    )
            for name, data in extra_attachments or []:
                writer.add_attachment(0, 0, name, "application/octet-stream", data)
            for _schema, channel, message in reader.iter_messages(log_time_order=False):
                data = message.data
                if channel.topic == "/events" and event_magic is not None:
                    data = event_magic + data[4:]
                writer.add_message(
                    channel_ids[channel.id],
                    message.log_time,
                    data,
                    message.publish_time,
                    sequence=message.sequence,
                )
            writer.finish()


def _metadata_bytes(records: list[tuple[str, dict[str, str]]]) -> int:
    return sum(
        len(name.encode("utf-8"))
        + sum(
            len(key.encode("utf-8")) + len(value.encode("utf-8"))
            for key, value in values.items()
        )
        for name, values in records
    )


def _metadata_records_with_size(
    source: pathlib.Path, target_bytes: int
) -> list[tuple[str, dict[str, str]]]:
    with source.open("rb") as stream:
        base_records = [
            (item.name, dict(item.metadata))
            for item in make_reader(stream).iter_metadata()
        ]
    records = base_records + [
        (
            f"configuration_snapshot_{index}",
            {
                f"configuration_field_{index}_{field}": "v"
                * capture_replay.MAX_METADATA_TEXT
                for field in range(capture_replay.MAX_METADATA_FIELDS)
            },
        )
        for index in range(2)
    ]
    excess = _metadata_bytes(records) - target_bytes
    if excess < 0:
        raise AssertionError(
            "writer metadata fixture does not reach the requested size"
        )
    for key in reversed(list(records[-1][1])):
        value = records[-1][1][key]
        trim = min(excess, len(value))
        records[-1][1][key] = value[:-trim] if trim else value
        excess -= trim
        if not excess:
            break
    if excess or _metadata_bytes(records) != target_bytes:
        raise AssertionError(
            "writer metadata fixture could not reach the requested size"
        )
    return records


def _chunk_record_with_data(path: pathlib.Path, chunk: Chunk, data: bytes) -> bytes:
    with path.open("rb") as stream:
        summary = make_reader(stream, validate_crcs=True).get_summary()
    if summary is None or not summary.chunk_indexes:
        raise AssertionError("MCAP writer fixture has no chunk index")
    with path.open("rb") as stream:
        stream.seek(summary.chunk_indexes[0].chunk_start_offset)
        header = stream.read(9)
        if len(header) != 9:
            raise AssertionError("MCAP writer fixture has a truncated chunk header")
        record_size = struct.unpack_from("<Q", header, 1)[0]
        body = stream.read(record_size)
        if len(body) != record_size:
            raise AssertionError("MCAP writer fixture has a truncated chunk record")
    record = bytearray(header + body)
    data_offset = record.find(chunk.data)
    if data_offset < 0:
        raise AssertionError("MCAP writer fixture chunk data is missing")
    record[data_offset : data_offset + len(chunk.data)] = data
    struct.pack_into("<Q", record, 1, record_size + len(data) - len(chunk.data))
    return capture_replay.MCAP_MAGIC + record


class CaptureReplayTests(unittest.TestCase):
    def test_production_recording_and_exported_clip_replay_preserve_streams(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            source = root / "synthetic-production-source.mcap"
            clip = root / "synthetic-production-clip.mcap"
            groups = np.repeat(np.arange(8, dtype=np.uint64), 24)
            samples = np.tile(np.arange(24, dtype=np.uint64), 8)
            timestamps = 1_000_000 + groups * 50_000 + samples * 1_000
            indices = np.arange(len(timestamps), dtype=np.uint64)
            events = EventBatch(
                timestamps,
                (10 + groups * 17 + (samples % 4) * 2).astype(np.uint16),
                (8 + groups * 8 + (samples // 4) * 2).astype(np.uint16),
                (indices % 2 == 0),
            )
            trigger_offsets = np.array(
                [
                    0,
                    25_000,
                    50_000,
                    75_000,
                    100_000,
                    125_000,
                    175_000,
                    200_000,
                    225_000,
                    275_000,
                    300_000,
                    325_000,
                    375_000,
                    400_000,
                ],
                dtype=np.uint64,
            )
            triggers = TriggerBatch(
                1_050_000 + trigger_offsets,
                np.arange(len(trigger_offsets), dtype=np.uint8),
                np.arange(len(trigger_offsets), dtype=np.uint8) % 2 == 0,
            )
            sink = RecordingSink(
                source,
                "Synthetic production replay fixture",
                "production-clip-fixture",
                160,
                80,
                "synthetic",
            )
            sink.submit("/events", int(events.t[-1]), events.encode())
            sink.submit("/triggers", int(triggers.t[-1]), triggers.encode())
            sink.finish()
            source_hash = _file_hash(source)

            start_sensor_time_us = 1_050_000
            end_sensor_time_us_exclusive = 1_300_000
            selected_events = (events.t >= start_sensor_time_us) & (
                events.t < end_sensor_time_us_exclusive
            )
            expected_clip_events = EventBatch(
                events.t[selected_events],
                events.x[selected_events],
                events.y[selected_events],
                events.on[selected_events],
            )
            selected_triggers = (triggers.t >= start_sensor_time_us) & (
                triggers.t < end_sensor_time_us_exclusive
            )
            expected_clip_triggers = TriggerBatch(
                triggers.t[selected_triggers],
                triggers.ids[selected_triggers],
                triggers.rising[selected_triggers],
            )
            export = recording_clips.export_mcap_clip(
                source,
                start_sensor_time_us,
                end_sensor_time_us_exclusive,
                clip,
            )
            self.assertEqual(export.events_written, expected_clip_events.count)
            self.assertEqual(export.triggers_written, expected_clip_triggers.count)

            for path, expected_events, expected_triggers in (
                (source, events, triggers),
                (clip, expected_clip_events, expected_clip_triggers),
            ):
                packets, _device = open_replay(path)
                observed_events: list[list[np.ndarray]] = [[], [], [], []]
                observed_triggers: list[list[np.ndarray]] = [[], [], []]
                previous_sensor_time: int | None = None
                for event_batch, trigger_batch, status in packets:
                    self.assertIsNone(status)
                    sensor_time = max(
                        int(event_batch.t[-1]) if event_batch.count else 0,
                        int(trigger_batch.t[-1]) if trigger_batch.count else 0,
                    )
                    if previous_sensor_time is not None:
                        self.assertGreaterEqual(sensor_time, previous_sensor_time)
                    previous_sensor_time = sensor_time
                    if event_batch.count:
                        for target, values in zip(
                            observed_events,
                            (
                                event_batch.t,
                                event_batch.x,
                                event_batch.y,
                                event_batch.on,
                            ),
                            strict=True,
                        ):
                            target.append(values.copy())
                    if trigger_batch.count:
                        for target, values in zip(
                            observed_triggers,
                            (
                                trigger_batch.t,
                                trigger_batch.ids,
                                trigger_batch.rising,
                            ),
                            strict=True,
                        ):
                            target.append(values.copy())
                for observed, expected in zip(
                    observed_events,
                    (
                        expected_events.t,
                        expected_events.x,
                        expected_events.y,
                        expected_events.on,
                    ),
                    strict=True,
                ):
                    np.testing.assert_array_equal(np.concatenate(observed), expected)
                for observed, expected in zip(
                    observed_triggers,
                    (
                        expected_triggers.t,
                        expected_triggers.ids,
                        expected_triggers.rising,
                    ),
                    strict=True,
                ):
                    np.testing.assert_array_equal(np.concatenate(observed), expected)
            self.assertEqual(_file_hash(source), source_hash)

    def test_provenance_and_clip_readback_preserve_available_snapshots_identity_and_order(
        self,
    ):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            source = root / "provenance-source.mcap"
            clip = root / "provenance-clip.mcap"
            snapshot = build_recording_configuration_snapshot(
                FIXTURE_STATE, configuration.evk4_device_capabilities("0.18.2")
            )
            expected_events, expected_triggers = _record_fixture(
                source, configuration_snapshot=snapshot
            )
            source_hash = _file_hash(source)
            packets, _device = open_replay(source)
            provenance = packets.provenance
            expected_attachments = {
                name: packet for name, _media_type, packet in snapshot.attachments
            }
            self.assertEqual(provenance.declaration, "complete")
            self.assertEqual(provenance.configuration_state.status, "available")
            self.assertEqual(
                provenance.configuration_state.data,
                expected_attachments[CONFIGURATION_STATE_ATTACHMENT],
            )
            self.assertEqual(provenance.device_capabilities.status, "available")
            self.assertEqual(
                provenance.device_capabilities.data,
                expected_attachments[DEVICE_CAPABILITIES_ATTACHMENT],
            )
            source_metadata, source_attachments = _metadata_and_attachments(source)
            configuration_metadata = source_metadata["recording_configuration"]
            self.assertEqual(
                provenance.configuration_state.sha256,
                configuration_metadata["configuration_state_sha256"],
            )
            self.assertEqual(
                provenance.device_capabilities.sha256,
                configuration_metadata["device_capabilities_sha256"],
            )
            for name, packet in expected_attachments.items():
                self.assertEqual(source_attachments[name].data, packet)
                self.assertEqual(
                    hashlib.sha256(source_attachments[name].data).hexdigest(),
                    configuration_metadata[
                        "configuration_state_sha256"
                        if name == CONFIGURATION_STATE_ATTACHMENT
                        else "device_capabilities_sha256"
                    ],
                )

            exported = recording_clips.export_mcap_clip(source, 100_000, 100_160, clip)
            self.assertEqual(
                exported.input_identity.capture_id,
                source_metadata["bench"]["capture_id"],
            )
            clip_metadata, clip_attachments = _metadata_and_attachments(clip)
            self.assertEqual(
                clip_metadata["recording_configuration"], configuration_metadata
            )
            self.assertEqual(
                clip_attachments[CONFIGURATION_STATE_ATTACHMENT].data,
                expected_attachments[CONFIGURATION_STATE_ATTACHMENT],
            )
            self.assertEqual(
                clip_attachments[DEVICE_CAPABILITIES_ATTACHMENT].data,
                expected_attachments[DEVICE_CAPABILITIES_ATTACHMENT],
            )
            clip_metadata_values = next(
                values
                for name, values in clip_metadata.items()
                if name.startswith("clip_provenance")
            )
            identity = exported.input_identity
            self.assertEqual(clip_metadata_values["input_path"], identity.path)
            self.assertEqual(clip_metadata_values["input_device"], str(identity.device))
            self.assertEqual(clip_metadata_values["input_inode"], str(identity.inode))
            self.assertEqual(
                clip_metadata_values["input_size_bytes"], str(identity.size_bytes)
            )
            self.assertEqual(
                clip_metadata_values["input_mtime_ns"], str(identity.modified_ns)
            )
            self.assertEqual(
                clip_metadata_values["source_capture_id"], identity.capture_id
            )
            for name, packet in expected_attachments.items():
                digest_key = (
                    "configuration_state_sha256"
                    if name == CONFIGURATION_STATE_ATTACHMENT
                    else "device_capabilities_sha256"
                )
                self.assertEqual(
                    hashlib.sha256(clip_attachments[name].data).hexdigest(),
                    clip_metadata["recording_configuration"][digest_key],
                )
                self.assertEqual(clip_attachments[name].data, packet)

            clip_packets, _clip_device = open_replay(clip)
            self.assertEqual(
                clip_packets.provenance.configuration_state.data,
                expected_attachments[CONFIGURATION_STATE_ATTACHMENT],
            )
            self.assertEqual(
                clip_packets.provenance.device_capabilities.data,
                expected_attachments[DEVICE_CAPABILITIES_ATTACHMENT],
            )
            observed_events: list[tuple[int, int, int, bool]] = []
            observed_triggers: list[tuple[int, int, bool]] = []
            for events, triggers, _status in clip_packets:
                observed_events.extend(
                    (int(t), int(x), int(y), bool(on))
                    for t, x, y, on in zip(
                        events.t, events.x, events.y, events.on, strict=True
                    )
                )
                observed_triggers.extend(
                    (int(t), int(identifier), bool(rising))
                    for t, identifier, rising in zip(
                        triggers.t, triggers.ids, triggers.rising, strict=True
                    )
                )
            expected_event_records = [
                (int(t), int(x), int(y), bool(on))
                for batch in expected_events
                for t, x, y, on in zip(batch.t, batch.x, batch.y, batch.on, strict=True)
            ]
            expected_trigger_records = [
                (int(t), int(identifier), bool(rising))
                for t, identifier, rising in zip(
                    expected_triggers.t,
                    expected_triggers.ids,
                    expected_triggers.rising,
                    strict=True,
                )
                if 100_000 <= int(t) < 100_160
            ]
            self.assertEqual(observed_events, expected_event_records)
            self.assertEqual(observed_triggers, expected_trigger_records)
            self.assertEqual(_file_hash(source), source_hash)

    def test_provenance_unavailable_legacy_unknown_and_inconsistent_evidence(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            unavailable_snapshot = unavailable_recording_configuration()
            unavailable_source = root / "unavailable.mcap"
            _record_fixture(
                unavailable_source, configuration_snapshot=unavailable_snapshot
            )
            unavailable_packets, _device = open_replay(unavailable_source)
            unavailable = unavailable_packets.provenance
            self.assertEqual(unavailable.declaration, "complete")
            self.assertEqual(unavailable.configuration_state.status, "unavailable")
            self.assertEqual(
                unavailable.configuration_state.missing_reason,
                "not_available_at_recording_start",
            )
            self.assertIsNone(unavailable.configuration_state.data)
            self.assertEqual(unavailable.device_capabilities.status, "unavailable")
            self.assertEqual(
                unavailable.device_capabilities.missing_reason,
                "not_available_at_recording_start",
            )

            legacy_source = root / "legacy.mcap"
            _record_fixture(legacy_source)
            legacy_metadata, _legacy_attachments = _metadata_and_attachments(
                legacy_source
            )
            legacy_records = [
                (name, values)
                for name, values in legacy_metadata.items()
                if name != "recording_configuration"
            ]
            legacy = root / "legacy-without-provenance.mcap"
            _rewrite_fixture(legacy_source, legacy, metadata_records=legacy_records)
            legacy_packets, _device = open_replay(legacy)
            self.assertEqual(legacy_packets.provenance.declaration, "legacy_unknown")
            self.assertEqual(
                legacy_packets.provenance.configuration_state.status,
                "legacy_unknown",
            )
            self.assertEqual(
                legacy_packets.provenance.device_capabilities.status,
                "legacy_unknown",
            )
            self.assertEqual(
                legacy_packets.provenance.configuration_acknowledged_application_status,
                "legacy_unknown",
            )

            with legacy.open("rb") as stream:
                legacy_metadata_records = [
                    (item.name, dict(item.metadata))
                    for item in make_reader(stream).iter_metadata()
                ]
            legacy_with_orphan = root / "legacy-with-orphan-snapshot.mcap"
            _rewrite_fixture(
                legacy,
                legacy_with_orphan,
                metadata_records=legacy_metadata_records,
                extra_attachments=[
                    (CONFIGURATION_STATE_ATTACHMENT, b"orphan snapshot")
                ],
            )
            with self.assertRaisesRegex(ValueError, "no metadata declaration"):
                open_replay(legacy_with_orphan)

            available_snapshot = build_recording_configuration_snapshot(
                FIXTURE_STATE, configuration.evk4_device_capabilities("0.18.2")
            )
            available_source = root / "available.mcap"
            _record_fixture(available_source, configuration_snapshot=available_snapshot)
            available_records, _attachments = _metadata_and_attachments(
                available_source
            )
            metadata_records = [
                (name, dict(values)) for name, values in available_records.items()
            ]
            malformed_hash_records = [
                (name, dict(values)) for name, values in metadata_records
            ]
            malformed_hash_records[
                next(
                    index
                    for index, (name, _values) in enumerate(malformed_hash_records)
                    if name == "recording_configuration"
                )
            ][1]["configuration_state_sha256"] = "not-a-sha256"
            malformed_hash = root / "malformed-provenance-hash.mcap"
            _rewrite_fixture(
                available_source,
                malformed_hash,
                metadata_records=malformed_hash_records,
            )
            with self.assertRaisesRegex(ValueError, "malformed SHA-256"):
                open_replay(malformed_hash)

            missing_snapshot = root / "missing-provenance-attachment.mcap"
            _rewrite_fixture(
                available_source,
                missing_snapshot,
                drop_attachment=CONFIGURATION_STATE_ATTACHMENT,
            )
            with self.assertRaisesRegex(ValueError, "missing its attachment"):
                open_replay(missing_snapshot)

            mismatched_snapshot = root / "mismatched-provenance-attachment.mcap"
            _rewrite_fixture(
                available_source,
                mismatched_snapshot,
                attachment_overrides={
                    CONFIGURATION_STATE_ATTACHMENT: b"changed configuration snapshot"
                },
            )
            with self.assertRaisesRegex(ValueError, "does not match its attachment"):
                open_replay(mismatched_snapshot)

            unavailable_records = [
                (name, dict(values))
                for name, values in _metadata_and_attachments(unavailable_source)[
                    0
                ].items()
            ]
            attached_unavailable = root / "unavailable-with-snapshot.mcap"
            _rewrite_fixture(
                unavailable_source,
                attached_unavailable,
                metadata_records=unavailable_records,
                extra_attachments=[
                    (
                        CONFIGURATION_STATE_ATTACHMENT,
                        unavailable_snapshot.configuration_state_packet
                        or b"unexpected",
                    )
                ],
            )
            with self.assertRaisesRegex(
                ValueError, "unavailable provenance has an attachment"
            ):
                open_replay(attached_unavailable)

            malformed_packet = root / "malformed-claimed-snapshot.mcap"
            malformed_packet_metadata = [
                (name, dict(values))
                for name, values in _metadata_and_attachments(available_source)[
                    0
                ].items()
            ]
            bad_packet = b"not-a-flatbuffer"
            next(
                values
                for name, values in malformed_packet_metadata
                if name == "recording_configuration"
            )["configuration_state_sha256"] = hashlib.sha256(bad_packet).hexdigest()
            _rewrite_fixture(
                available_source,
                malformed_packet,
                metadata_records=malformed_packet_metadata,
                attachment_overrides={CONFIGURATION_STATE_ATTACHMENT: bad_packet},
            )
            with self.assertRaisesRegex(
                ValueError, "provenance attachment is malformed"
            ):
                open_replay(malformed_packet)

    def test_legacy_metadata_shape_remains_replayable_with_partial_provenance(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            snapshot = build_recording_configuration_snapshot(
                FIXTURE_STATE, configuration.evk4_device_capabilities("0.18.2")
            )
            source = root / "current-metadata.mcap"
            expected_events, expected_triggers = _record_fixture(
                source, configuration_snapshot=snapshot
            )
            current_metadata, _attachments = _metadata_and_attachments(source)
            current_values = dict(current_metadata["recording_configuration"])
            legacy_values = {
                key: value
                for key, value in current_values.items()
                if key
                not in {
                    "configuration_state_missing_reason",
                    "device_capabilities_missing_reason",
                }
            }
            legacy_values["configuration_acknowledged_application_sha256"] = (
                "unavailable"
            )
            legacy_values["configuration_acknowledged_application_request_id"] = (
                "unavailable"
            )
            self.assertEqual(
                set(legacy_values),
                {
                    "configuration_state_status",
                    "configuration_state_sha256",
                    "configuration_acknowledged_application_status",
                    "configuration_acknowledged_application_sha256",
                    "configuration_acknowledged_application_request_id",
                    "device_capabilities_status",
                    "device_capabilities_sha256",
                    "configuration_session_generation",
                    "configuration_request_id",
                    "configuration_apply_status",
                    "configuration_acknowledged_request_id",
                    "configuration_readback_mode",
                    "configuration_current_origin",
                    "configuration_applied_origin",
                    "configuration_recording_phase",
                    "configuration_sensor_policy",
                },
            )
            legacy_records = [
                (
                    name,
                    legacy_values
                    if name == "recording_configuration"
                    else dict(values),
                )
                for name, values in current_metadata.items()
            ]
            legacy = root / "legacy-metadata-shape.mcap"
            _rewrite_fixture(source, legacy, metadata_records=legacy_records)
            packets, _device = open_replay(legacy)
            provenance = packets.provenance
            self.assertEqual(provenance.declaration, "legacy_partial")
            self.assertEqual(provenance.configuration_state.status, "available")
            self.assertEqual(
                provenance.configuration_state.missing_reason, "not_declared"
            )
            self.assertEqual(
                provenance.configuration_state.sha256,
                current_values["configuration_state_sha256"],
            )
            self.assertEqual(
                provenance.configuration_state.data,
                snapshot.configuration_state_packet,
            )
            self.assertEqual(provenance.device_capabilities.status, "available")
            self.assertEqual(
                provenance.device_capabilities.missing_reason, "not_declared"
            )
            self.assertEqual(
                provenance.device_capabilities.data,
                snapshot.device_capabilities_packet,
            )
            observed_events: list[tuple[int, int, int, bool]] = []
            observed_triggers: list[tuple[int, int, bool]] = []
            for events, triggers, _status in packets:
                observed_events.extend(
                    (int(t), int(x), int(y), bool(on))
                    for t, x, y, on in zip(
                        events.t, events.x, events.y, events.on, strict=True
                    )
                )
                observed_triggers.extend(
                    (int(t), int(identifier), bool(rising))
                    for t, identifier, rising in zip(
                        triggers.t, triggers.ids, triggers.rising, strict=True
                    )
                )
            self.assertEqual(
                observed_events,
                [
                    (int(t), int(x), int(y), bool(on))
                    for batch in expected_events
                    for t, x, y, on in zip(
                        batch.t, batch.x, batch.y, batch.on, strict=True
                    )
                ],
            )
            self.assertEqual(
                observed_triggers,
                [
                    (int(t), int(identifier), bool(rising))
                    for t, identifier, rising in zip(
                        expected_triggers.t,
                        expected_triggers.ids,
                        expected_triggers.rising,
                        strict=True,
                    )
                ],
            )

            unavailable_snapshot = unavailable_recording_configuration()
            unavailable_source = root / "legacy-unavailable.mcap"
            unavailable_events, unavailable_triggers = _record_fixture(
                unavailable_source, configuration_snapshot=unavailable_snapshot
            )
            unavailable_metadata, _unavailable_attachments = _metadata_and_attachments(
                unavailable_source
            )
            unavailable_values = {
                key: value
                for key, value in dict(
                    unavailable_metadata["recording_configuration"]
                ).items()
                if key
                not in {
                    "configuration_state_missing_reason",
                    "device_capabilities_missing_reason",
                }
            }
            unavailable_values["configuration_acknowledged_application_sha256"] = (
                "unavailable"
            )
            unavailable_values["configuration_acknowledged_application_request_id"] = (
                "unavailable"
            )
            unavailable_records = [
                (
                    name,
                    unavailable_values
                    if name == "recording_configuration"
                    else dict(values),
                )
                for name, values in unavailable_metadata.items()
            ]
            legacy_unavailable = root / "legacy-unavailable-shape.mcap"
            _rewrite_fixture(
                unavailable_source,
                legacy_unavailable,
                metadata_records=unavailable_records,
            )
            unavailable_packets, _device = open_replay(legacy_unavailable)
            unavailable_provenance = unavailable_packets.provenance
            self.assertEqual(unavailable_provenance.declaration, "legacy_partial")
            self.assertEqual(
                unavailable_provenance.configuration_state.status, "unavailable"
            )
            self.assertEqual(
                unavailable_provenance.configuration_state.missing_reason,
                "not_declared",
            )
            self.assertIsNone(unavailable_provenance.configuration_state.data)
            self.assertEqual(
                unavailable_provenance.device_capabilities.missing_reason,
                "not_declared",
            )
            self.assertEqual(
                unavailable_provenance.configuration_acknowledged_application_status,
                "unavailable",
            )
            unavailable_observed_events: list[tuple[int, int, int, bool]] = []
            unavailable_observed_triggers: list[tuple[int, int, bool]] = []
            for events, triggers, _status in unavailable_packets:
                unavailable_observed_events.extend(
                    (int(t), int(x), int(y), bool(on))
                    for t, x, y, on in zip(
                        events.t, events.x, events.y, events.on, strict=True
                    )
                )
                unavailable_observed_triggers.extend(
                    (int(t), int(identifier), bool(rising))
                    for t, identifier, rising in zip(
                        triggers.t, triggers.ids, triggers.rising, strict=True
                    )
                )
            self.assertEqual(
                unavailable_observed_events,
                [
                    (int(t), int(x), int(y), bool(on))
                    for event_batch in unavailable_events
                    for t, x, y, on in zip(
                        event_batch.t,
                        event_batch.x,
                        event_batch.y,
                        event_batch.on,
                        strict=True,
                    )
                ],
            )
            self.assertEqual(
                unavailable_observed_triggers,
                [
                    (int(t), int(identifier), bool(rising))
                    for t, identifier, rising in zip(
                        unavailable_triggers.t,
                        unavailable_triggers.ids,
                        unavailable_triggers.rising,
                        strict=True,
                    )
                ],
            )

    def test_metadata_count_and_aggregate_byte_limits(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            source = root / "source.mcap"
            _record_fixture(source, 16)
            original_hash = _file_hash(source)
            with source.open("rb") as stream:
                base_metadata = [
                    (item.name, dict(item.metadata))
                    for item in make_reader(stream).iter_metadata()
                ]
            within_count = base_metadata + [
                (f"configuration_snapshot_{index}", {"key": "value"})
                for index in range(
                    capture_replay.MAX_METADATA_RECORDS - len(base_metadata)
                )
            ]
            count_at_limit = root / "metadata-count-at-limit.mcap"
            _rewrite_fixture(source, count_at_limit, metadata_records=within_count)
            capture_replay._inspect(count_at_limit)
            count_over_limit = root / "metadata-count-over-limit.mcap"
            _rewrite_fixture(
                source,
                count_over_limit,
                metadata_records=within_count + [("extra", {"key": "value"})],
            )
            with self.assertRaisesRegex(ValueError, "too many metadata records"):
                capture_replay._inspect(count_over_limit)

            byte_at_limit = root / "metadata-bytes-at-limit.mcap"
            _rewrite_fixture(
                source,
                byte_at_limit,
                metadata_records=_metadata_records_with_size(
                    source, capture_replay.MAX_METADATA_BYTES
                ),
            )
            capture_replay._inspect(byte_at_limit)
            byte_over_limit = root / "metadata-bytes-over-limit.mcap"
            _rewrite_fixture(
                source,
                byte_over_limit,
                metadata_records=_metadata_records_with_size(
                    source, capture_replay.MAX_METADATA_BYTES + 1
                ),
            )
            with self.assertRaisesRegex(
                ValueError, "metadata exceeds the bounded replay limit"
            ):
                capture_replay._inspect(byte_over_limit)
            self.assertEqual(_file_hash(source), original_hash)

    def test_attachment_count_and_aggregate_byte_limits(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            source = root / "source.mcap"
            _record_fixture(source, 16)
            original_hash = _file_hash(source)
            with source.open("rb") as stream:
                base_attachments = list(make_reader(stream).iter_attachments())
            base_attachment_bytes = sum(len(item.data) for item in base_attachments)
            within_count = [
                (f"configuration_snapshot_{index}", b"snapshot")
                for index in range(
                    capture_replay.MAX_ATTACHMENTS - len(base_attachments)
                )
            ]
            count_at_limit = root / "attachment-count-at-limit.mcap"
            _rewrite_fixture(source, count_at_limit, extra_attachments=within_count)
            capture_replay._inspect(count_at_limit)
            count_over_limit = root / "attachment-count-over-limit.mcap"
            _rewrite_fixture(
                source,
                count_over_limit,
                extra_attachments=within_count + [("extra", b"snapshot")],
            )
            with self.assertRaisesRegex(ValueError, "too many attachments"):
                capture_replay._inspect(count_over_limit)

            remaining = capture_replay.MAX_ATTACHMENT_BYTES - base_attachment_bytes
            first_size = capture_replay.MAX_PACKET_BYTES
            second_size = remaining - first_size
            self.assertGreaterEqual(second_size, 0)
            self.assertLessEqual(second_size, capture_replay.MAX_PACKET_BYTES)
            byte_at_limit = root / "attachment-bytes-at-limit.mcap"
            _rewrite_fixture(
                source,
                byte_at_limit,
                extra_attachments=[
                    ("configuration_snapshot_first", b"a" * first_size),
                    ("configuration_snapshot_second", b"b" * second_size),
                ],
            )
            capture_replay._inspect(byte_at_limit)
            byte_over_limit = root / "attachment-bytes-over-limit.mcap"
            _rewrite_fixture(
                source,
                byte_over_limit,
                extra_attachments=[
                    ("configuration_snapshot_first", b"a" * first_size),
                    ("configuration_snapshot_second", b"b" * (second_size + 1)),
                ],
            )
            with self.assertRaisesRegex(
                ValueError, "attachments exceed the bounded replay limit"
            ):
                capture_replay._inspect(byte_over_limit)
            self.assertEqual(_file_hash(source), original_hash)

    def test_recording_sink_stream_matches_independent_decoder_and_pipeline(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            path = root / "synthetic-fixture.mcap"
            expected_events, expected_triggers = _record_fixture(
                path, capture_data.MAX_BATCH_EVENTS + 17
            )
            before_hash = _file_hash(path)
            before_entries = {item.name for item in root.iterdir()}
            raw = _raw_fingerprints(path)
            self.assertEqual(raw[:2], (capture_data.MAX_BATCH_EVENTS + 17, 3))
            self.assertEqual(
                raw[4:], (int(expected_events[0].t[0]), int(expected_events[-1].t[-1]))
            )
            expected_event_hash = hashlib.sha256()
            for batch in expected_events:
                _digest_events(expected_event_hash, batch.t, batch.x, batch.y, batch.on)
            expected_trigger_hash = hashlib.sha256()
            _digest_triggers(
                expected_trigger_hash,
                expected_triggers.t,
                expected_triggers.ids,
                expected_triggers.rising,
            )
            self.assertEqual(raw[2], expected_event_hash.hexdigest())
            self.assertEqual(raw[3], expected_trigger_hash.hexdigest())
            packets, device = open_replay(path)
            self.assertEqual(
                (device.name, device.serial, device.width, device.height),
                ("Synthetic replay fixture", "fixture-serial", 32, 24),
            )
            pipeline = EventPipeline(device.width, device.height, 100)
            replay_event_hash = hashlib.sha256()
            replay_trigger_hash = hashlib.sha256()
            replay_event_count = 0
            replay_trigger_count = 0
            max_event_count = 0
            max_trigger_count = 0
            final_frame = None
            for events, triggers, status in packets:
                self.assertIsNone(status)
                self.assertLessEqual(events.count, capture_data.MAX_BATCH_EVENTS)
                self.assertLessEqual(triggers.count, capture_data.MAX_BATCH_EVENTS)
                for array in (
                    events.t,
                    events.x,
                    events.y,
                    events.on,
                    triggers.t,
                    triggers.ids,
                    triggers.rising,
                ):
                    backing = array
                    while isinstance(backing.base, np.ndarray):
                        backing = backing.base
                    self.assertTrue(backing.flags.owndata)
                    self.assertLessEqual(
                        backing.nbytes,
                        capture_data.MAX_BATCH_EVENTS * array.dtype.itemsize,
                    )
                    self.assertLessEqual(array.nbytes, backing.nbytes)
                max_event_count = max(max_event_count, events.count)
                max_trigger_count = max(max_trigger_count, triggers.count)
                replay_event_count += events.count
                replay_trigger_count += triggers.count
                if events.count:
                    _digest_events(
                        replay_event_hash, events.t, events.x, events.y, events.on
                    )
                    pipeline.update(events.t, events.x, events.y, events.on)
                    final_frame = pipeline.frame()
                if triggers.count:
                    _digest_triggers(
                        replay_trigger_hash, triggers.t, triggers.ids, triggers.rising
                    )
            self.assertEqual(replay_event_count, raw[0])
            self.assertEqual(replay_trigger_count, raw[1])
            self.assertEqual(replay_event_hash.hexdigest(), raw[2])
            self.assertEqual(replay_trigger_hash.hexdigest(), raw[3])
            self.assertEqual(max_event_count, capture_data.MAX_BATCH_EVENTS)
            self.assertLessEqual(max_trigger_count, capture_data.MAX_BATCH_EVENTS)
            self.assertIsNotNone(final_frame)
            self.assertEqual((final_frame.width, final_frame.height), (32, 24))
            self.assertEqual(final_frame.sensor_clock_us, raw[5])
            self.assertTrue(any(final_frame.pixels))
            self.assertEqual(_file_hash(path), before_hash)
            self.assertEqual({item.name for item in root.iterdir()}, before_entries)

    def test_rejects_lz4_chunks_before_yield_with_underreported_decoded_size(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            source = root / "recording-sink.mcap"
            valid_lz4 = root / "valid-lz4.mcap"
            underreported_lz4 = root / "underreported-lz4.mcap"
            _record_fixture(source, 16)
            _rewrite_fixture(source, valid_lz4, compression=CompressionType.LZ4)
            with valid_lz4.open("rb") as stream:
                chunk = next(
                    record
                    for record in StreamReader(
                        stream, emit_chunks=True, validate_crcs=True
                    ).records
                    if isinstance(record, Chunk)
                )
                self.assertEqual(chunk.compression, "lz4")
                self.assertGreater(chunk.uncompressed_size, 1)
                self.assertTrue(breakup_chunk(chunk, validate_crc=True))
            with valid_lz4.open("rb") as stream:
                summary = make_reader(stream, validate_crcs=True).get_summary()
            self.assertIsNotNone(summary)
            self.assertTrue(summary.chunk_indexes)
            packets, _device = open_replay(valid_lz4)
            with self.assertRaisesRegex(
                ValueError, "unsupported MCAP chunk compression"
            ):
                next(packets)
            shutil.copyfile(valid_lz4, underreported_lz4)
            chunk_index = summary.chunk_indexes[0]
            with underreported_lz4.open("r+b") as stream:
                stream.seek(chunk_index.chunk_start_offset + 9 + 8 + 8)
                stream.write(struct.pack("<Q", 1))
            packets, _device = open_replay(underreported_lz4)
            with self.assertRaisesRegex(
                ValueError, "unsupported MCAP chunk compression"
            ):
                next(packets)

    def test_zstd_requires_complete_single_checksum_frame_before_packet_yield(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            source = root / "recording-sink.mcap"
            compressed = root / "compressed-zstd.mcap"
            _record_fixture(source, 16)
            _rewrite_fixture(source, compressed, compression=CompressionType.ZSTD)
            with compressed.open("rb") as stream:
                chunk = next(
                    record
                    for record in StreamReader(
                        stream, emit_chunks=True, validate_crcs=True
                    ).records
                    if isinstance(record, Chunk)
                )
            self.assertEqual(chunk.compression, "zstd")
            raw = capture_replay._decompress_zstd_chunk(chunk)
            self.assertTrue(
                breakup_chunk(
                    dataclasses.replace(chunk, compression="", data=raw),
                    validate_crc=True,
                )
            )
            summary, device, expected_events, expected_triggers, _provenance = (
                capture_replay._inspect(compressed)
            )
            checked_compressor = zstandard.ZstdCompressor(write_checksum=True)
            checksummed_frame = checked_compressor.compress(raw)
            unknown_size_frame = zstandard.ZstdCompressor(
                write_checksum=True, write_content_size=False
            ).compress(raw)
            self.assertTrue(
                zstandard.get_frame_parameters(checksummed_frame).has_checksum
            )
            self.assertEqual(
                zstandard.get_frame_parameters(unknown_size_frame).content_size,
                zstandard.CONTENTSIZE_UNKNOWN,
            )
            for frame in (checksummed_frame, unknown_size_frame):
                candidate = dataclasses.replace(chunk, data=frame)
                self.assertEqual(capture_replay._decompress_zstd_chunk(candidate), raw)
                self.assertTrue(
                    breakup_chunk(
                        dataclasses.replace(candidate, compression="", data=raw),
                        validate_crc=True,
                    )
                )
            split = len(raw) // 2
            concatenated = checked_compressor.compress(
                raw[:split]
            ) + checked_compressor.compress(raw[split:])
            invalid_frames = {
                "truncated_checksum_byte": checksummed_frame[:-1],
                "missing_checksum": checksummed_frame[:-4],
                "truncated_payload_end": checksummed_frame[:-5],
                "bad_checksum": checksummed_frame[:-1]
                + bytes((checksummed_frame[-1] ^ 1,)),
                "concatenated_frame": concatenated,
                "trailing_bytes": checksummed_frame + b"junk",
            }
            for name, frame in invalid_frames.items():
                with self.subTest(frame=name):
                    malformed_path = root / f"{name}.mcap"
                    malformed_path.write_bytes(
                        _chunk_record_with_data(compressed, chunk, frame)
                    )
                    packets = capture_replay._packet_iterator(
                        malformed_path,
                        summary,
                        device,
                        expected_events,
                        expected_triggers,
                        threading.Event(),
                    )
                    with self.assertRaisesRegex(ValueError, "MCAP zstd chunk"):
                        next(packets)
            dictionary = zstandard.ZstdCompressionDict(
                b"known dictionary material " * 128,
                dict_type=zstandard.DICT_TYPE_RAWCONTENT,
            )
            dictionary_frame = zstandard.ZstdCompressor(dict_data=dictionary).compress(
                b"known dictionary material " * 16
            )
            with self.assertRaisesRegex(ValueError, "MCAP zstd chunk"):
                capture_replay._decompress_zstd_chunk(
                    dataclasses.replace(chunk, data=dictionary_frame)
                )
            overflow_frame = checked_compressor.compress(
                b"x" * (capture_replay.MAX_CHUNK_BYTES + 1)
            )
            oversized_frame = dataclasses.replace(
                chunk,
                data=overflow_frame,
                uncompressed_size=capture_replay.MAX_CHUNK_BYTES,
            )
            with self.assertRaisesRegex(ValueError, "bounded replay limit"):
                capture_replay._decompress_zstd_chunk(oversized_frame)
            oversized_declaration = dataclasses.replace(
                chunk, uncompressed_size=capture_replay.MAX_CHUNK_BYTES + 1
            )
            with self.assertRaisesRegex(ValueError, "bounded replay limit"):
                capture_replay._decompress_zstd_chunk(oversized_declaration)

    def test_zstd_stream_replay_bounds_declared_output_and_checks_crc(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            source = root / "recording-sink.mcap"
            compressed = root / "compressed-zstd.mcap"
            underreported = root / "underreported-zstd.mcap"
            _record_fixture(source, 16)
            _rewrite_fixture(source, compressed, compression=CompressionType.ZSTD)
            with compressed.open("rb") as stream:
                chunk = next(
                    record
                    for record in StreamReader(
                        stream, emit_chunks=True, validate_crcs=True
                    ).records
                    if isinstance(record, Chunk)
                )
                self.assertEqual(chunk.compression, "zstd")
            packets, device = open_replay(compressed)
            self.assertEqual((device.width, device.height), (32, 24))
            counts = [0, 0]
            for events, triggers, _status in packets:
                counts[0] += events.count
                counts[1] += triggers.count
            self.assertEqual(counts, [16, 3])
            with compressed.open("rb") as stream:
                summary = make_reader(stream, validate_crcs=True).get_summary()
            self.assertIsNotNone(summary)
            self.assertTrue(summary.chunk_indexes)
            shutil.copyfile(compressed, underreported)
            chunk_index = summary.chunk_indexes[0]
            with underreported.open("r+b") as stream:
                stream.seek(chunk_index.chunk_start_offset + 9 + 8 + 8)
                stream.write(struct.pack("<Q", 1))
            packets, _device = open_replay(underreported)
            with self.assertRaisesRegex(
                ValueError, "exceeds its declared uncompressed size"
            ):
                next(packets)

    def test_rejects_unsupported_non_mcap_input_clearly(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = pathlib.Path(temporary) / "unsupported.csv"
            path.write_text("unsupported CSV input", encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "MCAP"):
                open_replay(path)

    def test_rejects_chunk_attachment_and_truncation_corruption(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            path = root / "good.mcap"
            _record_fixture(path, 8)
            with path.open("rb") as stream:
                summary = make_reader(stream, validate_crcs=True).get_summary()
            self.assertIsNotNone(summary)
            self.assertTrue(summary.chunk_indexes)
            chunk_path = root / "bad-chunk.mcap"
            shutil.copyfile(path, chunk_path)
            chunk = summary.chunk_indexes[0]
            with chunk_path.open("r+b") as stream:
                crc_offset = chunk.chunk_start_offset + 9 + 8 + 8 + 8
                stream.seek(crc_offset)
                original = stream.read(1)
                stream.seek(crc_offset)
                stream.write(bytes((original[0] ^ 1,)))
            with self.assertRaises(Exception):
                list(open_replay(chunk_path)[0])
            attachment_path = root / "bad-attachment-crc.mcap"
            shutil.copyfile(path, attachment_path)
            attachment = summary.attachment_indexes[0]
            with attachment_path.open("r+b") as stream:
                stream.seek(attachment.offset + attachment.length - 1)
                original = stream.read(1)
                stream.seek(attachment.offset + attachment.length - 1)
                stream.write(bytes((original[0] ^ 1,)))
            with self.assertRaisesRegex(ValueError, "attachment CRC"):
                open_replay(attachment_path)
            truncated_path = root / "truncated.mcap"
            shutil.copyfile(path, truncated_path)
            with truncated_path.open("r+b") as stream:
                stream.truncate(path.stat().st_size - 5)
            with self.assertRaises(Exception):
                open_replay(truncated_path)

    def test_rejects_wrong_encoding_missing_and_incompatible_schema(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            path = root / "good.mcap"
            _record_fixture(path, 8)
            wrong_encoding = root / "wrong-channel-encoding.mcap"
            _rewrite_fixture(path, wrong_encoding, channel_encoding={"/events": "json"})
            with self.assertRaisesRegex(ValueError, "encoding"):
                open_replay(wrong_encoding)
            wrong_payload = root / "wrong-payload-encoding.mcap"
            _rewrite_fixture(path, wrong_payload, event_magic=b"TXT1")
            with self.assertRaisesRegex(ValueError, "EVB1"):
                list(open_replay(wrong_payload)[0])
            missing_schema = root / "missing-schema.mcap"
            _rewrite_fixture(path, missing_schema, missing_schema_topic="/events")
            with self.assertRaisesRegex(ValueError, "schema"):
                open_replay(missing_schema)
            incompatible_schema = root / "incompatible-schema.mcap"
            _rewrite_fixture(
                path,
                incompatible_schema,
                schema_data={"speckle.events.v1": b"EVB2 incompatible layout"},
            )
            with self.assertRaisesRegex(ValueError, "schema"):
                open_replay(incompatible_schema)
            missing_attachment = root / "missing-device.mcap"
            _rewrite_fixture(path, missing_attachment, drop_attachment="device.pcapmsg")
            with self.assertRaisesRegex(ValueError, "attachment"):
                open_replay(missing_attachment)

    def test_rejects_event_geometry_outside_device_attachment(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            path = root / "good.mcap"
            _record_fixture(path, 8, 4, 3)
            invalid = root / "bad-geometry.mcap"
            with path.open("rb") as stream:
                reader = make_reader(stream, validate_crcs=True)
                summary = reader.get_summary()
                self.assertIsNotNone(summary)
                with invalid.open("wb") as output:
                    writer = Writer(output, chunk_size=1024 * 1024, compression="zstd")
                    writer.start(profile="", library="geometry fixture")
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
                    for item in reader.iter_metadata():
                        writer.add_metadata(item.name, item.metadata)
                    for item in reader.iter_attachments():
                        writer.add_attachment(
                            item.create_time,
                            item.log_time,
                            item.name,
                            item.media_type,
                            item.data,
                        )
                    for _schema, channel, message in reader.iter_messages(
                        log_time_order=False
                    ):
                        data = message.data
                        if channel.topic == "/events":
                            records = np.frombuffer(
                                data, dtype=EVENT_RECORDS, offset=16
                            ).copy()
                            records["x"][0] = 4
                            data = data[:16] + records.tobytes()
                        writer.add_message(
                            channel_ids[channel.id],
                            message.log_time,
                            data,
                            message.publish_time,
                            sequence=message.sequence,
                        )
                    writer.finish()
            with self.assertRaisesRegex(ValueError, "geometry"):
                list(open_replay(invalid)[0])

    def test_large_sensor_timestamp_gap_streams_immediately_and_is_preserved(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = pathlib.Path(temporary) / "gap.mcap"
            _record_gap_fixture(path)
            with self.assertWarns(DeprecationWarning):
                packets, _device = open_replay(path, max_delay_s=0.02)
            received = [(events, triggers) for events, triggers, _status in packets]
            event_timestamps = np.concatenate(
                [events.t for events, _triggers in received if events.count]
            )
            self.assertEqual(event_timestamps.tolist(), [100, 110, 10**15, 10**15 + 10])

    def test_stop_event_stops_replay_at_the_next_record_boundary(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = pathlib.Path(temporary) / "gap.mcap"
            _record_gap_fixture(path)
            stop_event = threading.Event()
            packets, _device = open_replay(path, stop_event=stop_event)
            first = next(packets)
            self.assertEqual(first[0].count, 2)
            stop_event.set()
            with self.assertRaises(StopIteration):
                next(packets)
            self.assertTrue(stop_event.is_set())


if __name__ == "__main__":
    unittest.main()
