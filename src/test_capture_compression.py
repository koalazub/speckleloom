from __future__ import annotations

import hashlib
import pathlib
import struct
import sys
import tempfile
import unittest

import numpy as np
from mcap.reader import make_reader

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

import capture_data
from binding_bootstrap import FbEnvelope, FbPayload, FbSessionFinished, FbSessionReady

REPLAY_MAX_CHUNK_BYTES = 8 * 1024 * 1024
TRIGGER_COUNT_OVER_REPLAY_LIMIT = (REPLAY_MAX_CHUNK_BYTES - 8) // 10 + 1


def expected_structured_hashes(
    magic: bytes,
    arrays: tuple[np.ndarray, ...],
    dtype: np.dtype,
    chunk_records: int,
) -> tuple[str, list[str]]:
    full_hash = hashlib.sha256(magic + struct.pack("<I", len(arrays[0])))
    chunk_hashes = []
    for start in range(0, len(arrays[0]), chunk_records):
        stop = min(start + chunk_records, len(arrays[0]))
        records = np.empty(stop - start, dtype=dtype)
        for name, values in zip(dtype.names, arrays, strict=True):
            records[name] = values[start:stop]
        record_bytes = records.tobytes()
        full_hash.update(record_bytes)
        payload = magic + struct.pack("<I", stop - start) + record_bytes
        chunk_hashes.append(hashlib.sha256(payload).hexdigest())
    return full_hash.hexdigest(), chunk_hashes


def read_envelope(packet: bytes):
    if not FbEnvelope.Envelope.EnvelopeBufferHasIdentifier(
        packet, 0, size_prefixed=True
    ):
        raise AssertionError("invalid FlatBuffers attachment identifier")
    envelope = FbEnvelope.Envelope.GetRootAs(packet, 4)
    if envelope.Version() != 1:
        raise AssertionError("unsupported FlatBuffers attachment version")
    return envelope


class RecordingCompressionTests(unittest.TestCase):
    def test_admission_budget_reserves_maximum_writer_buffer(self):
        max_partitioned_message_payload_bytes = max(
            16 + capture_data.MAX_BATCH_EVENTS * capture_data.EVENT_DTYPE.itemsize,
            8 + capture_data.MAX_BATCH_EVENTS * capture_data.TRIGGER_DTYPE.itemsize,
            8 + capture_data.MAX_BATCH_EVENTS * capture_data.RATE_DTYPE.itemsize,
        )
        self.assertEqual(max_partitioned_message_payload_bytes, 4_800_008)
        self.assertEqual(
            capture_data.MAX_PARTITIONED_MCAP_MESSAGE_PAYLOAD_BYTES,
            max_partitioned_message_payload_bytes,
        )
        self.assertEqual(
            capture_data.MAX_WRITER_BUFFER_RESERVE_BYTES,
            capture_data.MCAP_CHUNK_SIZE
            + max_partitioned_message_payload_bytes
            + capture_data.MCAP_MESSAGE_RECORD_OVERHEAD_BYTES
            + capture_data.MCAP_CHUNK_OVERHEAD_RESERVE_BYTES,
        )
        self.assertEqual(capture_data.MAX_WRITER_BUFFER_RESERVE_BYTES, 5_849_639)
        self.assertEqual(
            capture_data.MAX_RETAINED_ENCODED_PAYLOAD_BUDGET_BYTES,
            32 * 1024 * 1024,
        )
        self.assertEqual(
            capture_data.MAX_ADMITTED_QUEUE_BYTES
            + capture_data.MAX_WRITER_BUFFER_RESERVE_BYTES,
            capture_data.MAX_RETAINED_ENCODED_PAYLOAD_BUDGET_BYTES,
        )
        self.assertEqual(capture_data.MAX_ADMITTED_QUEUE_BYTES, 27_704_793)
        self.assertTrue(
            capture_data.admission_budget_allows_payload(
                capture_data.MAX_ADMITTED_QUEUE_BYTES - 1, 1
            )
        )
        self.assertTrue(
            capture_data.admission_budget_allows_payload(
                capture_data.MAX_ADMITTED_QUEUE_BYTES, 0
            )
        )
        self.assertFalse(
            capture_data.admission_budget_allows_payload(
                capture_data.MAX_ADMITTED_QUEUE_BYTES, 1
            )
        )
        self.assertFalse(capture_data.admission_budget_allows_payload(-1, 1))
        self.assertFalse(capture_data.admission_budget_allows_payload(0, -1))
        with tempfile.TemporaryDirectory(
            dir=pathlib.Path(__file__).resolve().parents[1]
        ) as temp:
            output = pathlib.Path(temp) / "admission-budget.mcap"
            sink = capture_data.RecordingSink(
                output, "Synthetic admission fixture", "fixture", 32, 24, "synthetic"
            )
            self.assertEqual(sink.queue.maxsize, 16)
            self.assertEqual(sink.queued_bytes, 0)
            with self.assertRaisesRegex(BufferError, "bounded fragment size"):
                sink.submit(
                    "/dsp/rates",
                    0,
                    bytes(capture_data.MAX_PARTITIONED_MCAP_MESSAGE_PAYLOAD_BYTES + 1),
                )
            self.assertEqual(sink.queued_bytes, 0)
            sink.finish()
            self.assertEqual(sink.queued_bytes, 0)
            self.assertEqual(sink.bytes_written, output.stat().st_size)

    def test_recording_sink_emits_zstd_and_roundtrips_maximum_event_batch(self):
        with tempfile.TemporaryDirectory(
            dir=pathlib.Path(__file__).resolve().parents[1]
        ) as temp:
            output = pathlib.Path(temp) / "maximum-event-batch.mcap"
            width, height = 32, 24
            indices = np.arange(capture_data.MAX_BATCH_EVENTS, dtype=np.uint64)
            events = capture_data.EventBatch(
                indices + 30_000,
                (indices % width).astype(np.uint16),
                ((indices * 7) % height).astype(np.uint16),
                (indices % 2).astype(np.uint8),
            )
            triggers = capture_data.TriggerBatch(
                np.array([30_000, 100_000, 229_999], dtype=np.uint64),
                np.array([1, 7, 9], dtype=np.uint8),
                np.array([True, False, True], dtype=np.bool_),
            )
            event_payload = events.encode()
            trigger_payload = triggers.encode()
            self.assertGreater(len(event_payload), 1024 * 1024)
            event_hash = hashlib.sha256(event_payload).hexdigest()
            trigger_hash = hashlib.sha256(trigger_payload).hexdigest()
            sink = capture_data.RecordingSink(
                output,
                "Synthetic compression fixture",
                "fixture",
                width,
                height,
                "synthetic",
            )
            sink.submit("/events", int(events.t[-1]), event_payload)
            sink.submit("/triggers", int(triggers.t[-1]), trigger_payload)
            sink.finish()

            self.assertEqual(sink.events_written, events.count)
            self.assertEqual(sink.triggers_written, triggers.count)
            self.assertEqual(sink.bytes_written, output.stat().st_size)

            with output.open("rb") as handle:
                reader = make_reader(handle, validate_crcs=True)
                summary = reader.get_summary()
                self.assertIsNotNone(summary)
                chunks = summary.chunk_indexes
                self.assertTrue(chunks)
                self.assertEqual({chunk.compression for chunk in chunks}, {"zstd"})
                max_uncompressed_chunk_bytes = max(
                    chunk.uncompressed_size for chunk in chunks
                )
                self.assertGreaterEqual(
                    max_uncompressed_chunk_bytes, len(event_payload)
                )
                self.assertLessEqual(
                    max_uncompressed_chunk_bytes, REPLAY_MAX_CHUNK_BYTES
                )
                messages = list(reader.iter_messages(log_time_order=False))
                metadata = {
                    record.name: record.metadata for record in reader.iter_metadata()
                }
                attachments = {
                    attachment.name: attachment
                    for attachment in reader.iter_attachments()
                }

            messages_by_topic = {
                channel.topic: message for _, channel, message in messages
            }
            self.assertEqual(set(messages_by_topic), {"/events", "/triggers"})
            event_message = messages_by_topic["/events"]
            trigger_message = messages_by_topic["/triggers"]
            self.assertEqual(hashlib.sha256(event_message.data).hexdigest(), event_hash)
            self.assertEqual(
                hashlib.sha256(trigger_message.data).hexdigest(), trigger_hash
            )
            event_times, event_x, event_y, event_on = capture_data.unpack_event_batch(
                event_message.data
            )
            trigger_times, trigger_ids, trigger_rising = (
                capture_data.unpack_trigger_batch(trigger_message.data)
            )
            np.testing.assert_array_equal(event_times, events.t)
            np.testing.assert_array_equal(event_x, events.x)
            np.testing.assert_array_equal(event_y, events.y)
            np.testing.assert_array_equal(event_on, events.on.astype(bool))
            np.testing.assert_array_equal(trigger_times, triggers.t)
            np.testing.assert_array_equal(trigger_ids, triggers.ids)
            np.testing.assert_array_equal(trigger_rising, triggers.rising.astype(bool))
            self.assertEqual(int(event_times[0]), 30_000)
            self.assertEqual(int(event_times[-1]), 229_999)
            self.assertEqual(trigger_times.tolist(), [30_000, 100_000, 229_999])
            self.assertEqual(metadata["run_stats"]["events_total"], str(events.count))
            self.assertEqual(
                metadata["run_stats"]["triggers_total"], str(triggers.count)
            )
            self.assertEqual(metadata["run_stats"]["sensor_width"], str(width))
            self.assertEqual(metadata["run_stats"]["sensor_height"], str(height))
            self.assertEqual(set(attachments), {"device.pcapmsg", "completion.pcapmsg"})
            device_attachment = attachments["device.pcapmsg"]
            self.assertEqual(device_attachment.media_type, "application/x-flatbuffers")
            ready_envelope = read_envelope(device_attachment.data)
            self.assertEqual(
                ready_envelope.PayloadType(), FbPayload.Payload.SessionReady
            )
            ready_payload = ready_envelope.Payload()
            ready = FbSessionReady.SessionReady()
            ready.Init(ready_payload.Bytes, ready_payload.Pos)
            device = ready.Device()
            self.assertEqual(device.Name(), b"Synthetic compression fixture")
            self.assertEqual(device.Serial(), b"fixture")
            self.assertEqual((device.Width(), device.Height()), (width, height))
            finished_attachment = attachments["completion.pcapmsg"]
            self.assertEqual(
                finished_attachment.media_type, "application/x-flatbuffers"
            )
            finished_envelope = read_envelope(finished_attachment.data)
            self.assertEqual(
                finished_envelope.PayloadType(), FbPayload.Payload.SessionFinished
            )
            finished_payload = finished_envelope.Payload()
            finished = FbSessionFinished.SessionFinished()
            finished.Init(finished_payload.Bytes, finished_payload.Pos)
            self.assertEqual(finished.TotalEvents(), events.count)
            self.assertIsNone(finished.Error())
            self.assertGreaterEqual(finished.ElapsedSeconds(), 0.0)
            print(
                f"mcap_codec=zstd chunks={len(chunks)} "
                f"max_uncompressed_chunk_bytes={max_uncompressed_chunk_bytes} "
                f"event_payload_bytes={len(event_payload)} "
                f"trigger_payload_bytes={len(trigger_payload)} "
                f"final_file_bytes={output.stat().st_size}"
            )

    def test_recording_sink_splits_oversized_trigger_and_rate_batches(self):
        trigger_count = TRIGGER_COUNT_OVER_REPLAY_LIMIT
        self.assertEqual(trigger_count, 838_861)
        self.assertGreater(
            8 + trigger_count * capture_data.TRIGGER_DTYPE.itemsize,
            REPLAY_MAX_CHUNK_BYTES,
        )
        trigger_indices = np.arange(trigger_count, dtype=np.uint64)
        trigger_times = 1_000_000 + trigger_indices * (
            capture_data.MAX_BATCH_EVENTS - 1
        ) // (trigger_count - 1)
        triggers = capture_data.TriggerBatch(
            trigger_times,
            (trigger_indices % 251).astype(np.uint8),
            trigger_indices % 2 == 0,
        )
        trigger_payloads = triggers.encode()
        self.assertNotIsInstance(trigger_payloads, bytes)
        trigger_full_hash, trigger_chunk_hashes = expected_structured_hashes(
            b"TRG1",
            (triggers.t, triggers.ids, triggers.rising),
            capture_data.TRIGGER_DTYPE,
            capture_data.MAX_BATCH_EVENTS,
        )

        event_indices = np.arange(capture_data.MAX_BATCH_EVENTS, dtype=np.uint64)
        events = capture_data.EventBatch(
            event_indices + 1_000_000,
            (event_indices % 32).astype(np.uint16),
            ((event_indices * 7) % 24).astype(np.uint16),
            (event_indices % 2).astype(np.uint8),
        )
        event_payload = events.encode()
        event_hash = hashlib.sha256(event_payload).hexdigest()
        self.assertEqual(
            len(event_payload),
            16 + events.count * capture_data.EVENT_DTYPE.itemsize,
        )

        partial_rate_count = 42_000
        partial_rate_indices = np.arange(partial_rate_count, dtype=np.uint64)
        partial_rate_values = partial_rate_indices.astype(np.float32) / 10
        partial_rates = capture_data.RateBatch(
            partial_rate_indices * 10_000,
            partial_rate_values,
            partial_rate_values + 1,
            partial_rate_values + 2,
            partial_rate_values + 3,
        )
        partial_rate_payload = partial_rates.encode()
        self.assertIsInstance(partial_rate_payload, bytes)
        self.assertEqual(
            len(partial_rate_payload),
            8 + partial_rates.count * capture_data.RATE_DTYPE.itemsize,
        )
        self.assertLess(
            len(partial_rate_payload)
            + capture_data.MCAP_MESSAGE_RECORD_OVERHEAD_BYTES
            + capture_data.MCAP_CHUNK_OVERHEAD_RESERVE_BYTES,
            capture_data.MCAP_CHUNK_SIZE,
        )
        self.assertGreater(
            capture_data.MCAP_CHUNK_SIZE
            - len(partial_rate_payload)
            - capture_data.MCAP_MESSAGE_RECORD_OVERHEAD_BYTES,
            capture_data.MCAP_CHUNK_OVERHEAD_RESERVE_BYTES,
        )

        large_rate_count = capture_data.MAX_BATCH_EVENTS + 1
        large_rate_indices = np.arange(large_rate_count, dtype=np.uint64)
        large_rate_values = large_rate_indices.astype(np.float32) / 5
        large_rates = capture_data.RateBatch(
            (large_rate_indices + partial_rate_count) * 10_000,
            large_rate_values,
            large_rate_values + 1,
            large_rate_values + 2,
            large_rate_values + 3,
        )
        large_rate_payloads = large_rates.encode()
        self.assertNotIsInstance(large_rate_payloads, bytes)
        large_rate_full_hash, large_rate_chunk_hashes = expected_structured_hashes(
            b"RTE1",
            (
                large_rates.center_us,
                large_rates.total_hz,
                large_rates.on_hz,
                large_rates.off_hz,
                large_rates.trigger_hz,
            ),
            capture_data.RATE_DTYPE,
            capture_data.MAX_BATCH_EVENTS,
        )

        trailing_triggers = capture_data.TriggerBatch(
            triggers.t[-1] + np.array([1, 2], dtype=np.uint64),
            np.array([17, 3], dtype=np.uint8),
            np.array([False, True], dtype=np.bool_),
        )
        trailing_trigger_payload = trailing_triggers.encode()
        self.assertIsInstance(trailing_trigger_payload, bytes)

        with tempfile.TemporaryDirectory(
            prefix="pcap-n51-13-3-reader-integration-",
        ) as temp:
            output = pathlib.Path(temp) / "bounded-trigger-batches.mcap"
            sink = capture_data.RecordingSink(
                output,
                "Synthetic bounded-trigger fixture",
                "fixture",
                32,
                24,
                "synthetic",
            )
            self.assertEqual(sink.queue.maxsize, 16)
            self.assertEqual(
                capture_data.MAX_RETAINED_ENCODED_PAYLOAD_BUDGET_BYTES,
                32 * 1024 * 1024,
            )
            sink.submit(
                "/dsp/rates", int(partial_rates.center_us[-1]), partial_rate_payload
            )
            sink.submit("/events", int(events.t[-1]), event_payload)
            sink.submit("/triggers", int(triggers.t[-1]), trigger_payloads)
            sink.submit(
                "/dsp/rates", int(large_rates.center_us[-1]), large_rate_payloads
            )
            sink.submit(
                "/triggers", int(trailing_triggers.t[-1]), trailing_trigger_payload
            )
            sink.finish()

            self.assertEqual(sink.events_written, events.count)
            self.assertEqual(
                sink.triggers_written, trigger_count + trailing_triggers.count
            )
            self.assertEqual(sink.queued_bytes, 0)
            self.assertEqual(sink.bytes_written, output.stat().st_size)

            with output.open("rb") as handle:
                reader = make_reader(handle, validate_crcs=True)
                summary = reader.get_summary()
                self.assertIsNotNone(summary)
                chunks = summary.chunk_indexes
                chunk_sizes = [chunk.uncompressed_size for chunk in chunks]
                self.assertTrue(chunks)
                self.assertEqual({chunk.compression for chunk in chunks}, {"zstd"})
                self.assertLessEqual(max(chunk_sizes), REPLAY_MAX_CHUNK_BYTES)
                max_partitioned_chunk_bound = max(
                    capture_data.MCAP_CHUNK_SIZE
                    + header_size
                    + capture_data.MAX_BATCH_EVENTS * dtype.itemsize
                    + capture_data.MCAP_MESSAGE_RECORD_OVERHEAD_BYTES
                    + capture_data.MCAP_CHUNK_OVERHEAD_RESERVE_BYTES
                    for dtype, header_size in (
                        (capture_data.EVENT_DTYPE, 16),
                        (capture_data.TRIGGER_DTYPE, 8),
                        (capture_data.RATE_DTYPE, 8),
                    )
                )
                self.assertEqual(max_partitioned_chunk_bound, 5_849_639)
                self.assertLessEqual(
                    max_partitioned_chunk_bound, REPLAY_MAX_CHUNK_BYTES
                )
                self.assertLessEqual(
                    capture_data.MCAP_CHUNK_SIZE
                    + 8
                    + capture_data.MAX_BATCH_EVENTS * capture_data.RATE_DTYPE.itemsize
                    + capture_data.MCAP_MESSAGE_RECORD_OVERHEAD_BYTES
                    + capture_data.MCAP_CHUNK_OVERHEAD_RESERVE_BYTES,
                    REPLAY_MAX_CHUNK_BYTES,
                )
                messages = list(reader.iter_messages(log_time_order=False))
                metadata = {
                    record.name: record.metadata for record in reader.iter_metadata()
                }

            message_records = [message for _, _, message in messages]
            topics = [channel.topic for _, channel, _ in messages]
            self.assertEqual(
                topics,
                ["/dsp/rates", "/events"]
                + ["/triggers"] * 5
                + ["/dsp/rates"] * 2
                + ["/triggers"],
            )
            self.assertEqual(
                [message.sequence for message in message_records],
                list(range(len(message_records))),
            )
            self.assertTrue(
                all(
                    message.log_time == message.publish_time
                    for message in message_records
                )
            )

            event_message = message_records[1]
            self.assertEqual(hashlib.sha256(event_message.data).hexdigest(), event_hash)
            event_times, event_x, event_y, event_on = capture_data.unpack_event_batch(
                event_message.data
            )
            np.testing.assert_array_equal(event_times, events.t)
            np.testing.assert_array_equal(event_x, events.x)
            np.testing.assert_array_equal(event_y, events.y)
            np.testing.assert_array_equal(event_on, events.on.astype(bool))

            trigger_messages = message_records[2:7]
            expected_trigger_counts = [capture_data.MAX_BATCH_EVENTS] * 4 + [
                trigger_count - 4 * capture_data.MAX_BATCH_EVENTS
            ]
            self.assertEqual(
                [
                    struct.unpack_from("<I", message.data, 4)[0]
                    for message in trigger_messages
                ],
                expected_trigger_counts,
            )
            self.assertEqual(
                [
                    hashlib.sha256(message.data).hexdigest()
                    for message in trigger_messages
                ],
                trigger_chunk_hashes,
            )
            actual_trigger_full_hash = hashlib.sha256(
                b"TRG1" + struct.pack("<I", trigger_count)
            )
            trigger_cursor = 0
            for message in trigger_messages:
                trigger_times, trigger_ids, trigger_rising = (
                    capture_data.unpack_trigger_batch(message.data)
                )
                count = len(trigger_times)
                source_slice = slice(trigger_cursor, trigger_cursor + count)
                np.testing.assert_array_equal(trigger_times, triggers.t[source_slice])
                np.testing.assert_array_equal(trigger_ids, triggers.ids[source_slice])
                np.testing.assert_array_equal(
                    trigger_rising, triggers.rising[source_slice]
                )
                actual_trigger_full_hash.update(message.data[8:])
                trigger_cursor += count
            self.assertEqual(trigger_cursor, trigger_count)
            self.assertEqual(actual_trigger_full_hash.hexdigest(), trigger_full_hash)

            rate_messages = [
                message
                for topic, message in zip(topics, message_records, strict=True)
                if topic == "/dsp/rates"
            ]
            self.assertEqual(len(rate_messages), 3)
            self.assertEqual(
                hashlib.sha256(rate_messages[0].data).hexdigest(),
                hashlib.sha256(partial_rate_payload).hexdigest(),
            )
            self.assertEqual(
                [
                    hashlib.sha256(message.data).hexdigest()
                    for message in rate_messages[1:]
                ],
                large_rate_chunk_hashes,
            )
            actual_large_rate_hash = hashlib.sha256(
                b"RTE1" + struct.pack("<I", large_rate_count)
            )
            rate_expectations = [
                (partial_rates, slice(0, partial_rate_count)),
                (large_rates, slice(0, capture_data.MAX_BATCH_EVENTS)),
                (large_rates, slice(capture_data.MAX_BATCH_EVENTS, large_rate_count)),
            ]
            for message, (source, source_slice) in zip(
                rate_messages, rate_expectations, strict=True
            ):
                records = np.frombuffer(
                    message.data, dtype=capture_data.RATE_DTYPE, offset=8
                )
                self.assertEqual(len(records), source_slice.stop - source_slice.start)
                for field, values in zip(
                    ("center", "total", "on", "off", "trigger"),
                    (
                        source.center_us,
                        source.total_hz,
                        source.on_hz,
                        source.off_hz,
                        source.trigger_hz,
                    ),
                    strict=True,
                ):
                    np.testing.assert_array_equal(records[field], values[source_slice])
                if source is large_rates:
                    actual_large_rate_hash.update(message.data[8:])
            self.assertEqual(actual_large_rate_hash.hexdigest(), large_rate_full_hash)
            self.assertEqual(len(rate_messages[0].data), len(partial_rate_payload))
            self.assertLessEqual(
                len(partial_rate_payload), capture_data.MCAP_CHUNK_SIZE
            )
            self.assertGreater(
                capture_data.MCAP_CHUNK_SIZE
                - len(partial_rate_payload)
                - capture_data.MCAP_MESSAGE_RECORD_OVERHEAD_BYTES,
                capture_data.MCAP_CHUNK_OVERHEAD_RESERVE_BYTES,
            )
            self.assertEqual(len(rate_messages[1].data), 4_800_008)
            self.assertGreater(chunk_sizes[0], len(partial_rate_payload))
            self.assertLessEqual(max(chunk_sizes), REPLAY_MAX_CHUNK_BYTES)

            trailing_message = message_records[-1]
            self.assertEqual(
                hashlib.sha256(trailing_message.data).hexdigest(),
                hashlib.sha256(trailing_trigger_payload).hexdigest(),
            )
            trailing_times, trailing_ids, trailing_rising = (
                capture_data.unpack_trigger_batch(trailing_message.data)
            )
            np.testing.assert_array_equal(trailing_times, trailing_triggers.t)
            np.testing.assert_array_equal(trailing_ids, trailing_triggers.ids)
            np.testing.assert_array_equal(trailing_rising, trailing_triggers.rising)
            self.assertEqual(metadata["run_stats"]["events_total"], str(events.count))
            self.assertEqual(
                metadata["run_stats"]["triggers_total"],
                str(trigger_count + trailing_triggers.count),
            )
            input_sha256 = hashlib.sha256(output.read_bytes()).hexdigest()
            import capture_replay

            replay_packets, replay_device = capture_replay.open_replay(
                output, speed=1000.0
            )
            replay_event_batches = []
            replay_trigger_batches = []
            replay_packet_count = 0
            for replay_events, replay_triggers, replay_status in replay_packets:
                replay_packet_count += 1
                self.assertIsNone(replay_status)
                self.assertLessEqual(replay_events.count, capture_data.MAX_BATCH_EVENTS)
                self.assertLessEqual(
                    replay_triggers.count, capture_data.MAX_BATCH_EVENTS
                )
                if replay_events.count:
                    replay_event_batches.append(replay_events)
                if replay_triggers.count:
                    replay_trigger_batches.append(replay_triggers)
            self.assertEqual((replay_device.width, replay_device.height), (32, 24))
            self.assertEqual(replay_device.name, "Synthetic bounded-trigger fixture")
            self.assertEqual(len(replay_event_batches), 1)
            replayed_events = replay_event_batches[0]
            np.testing.assert_array_equal(replayed_events.t, events.t)
            np.testing.assert_array_equal(replayed_events.x, events.x)
            np.testing.assert_array_equal(replayed_events.y, events.y)
            np.testing.assert_array_equal(replayed_events.on, events.on.astype(bool))
            self.assertEqual(
                hashlib.sha256(replayed_events.encode()).hexdigest(), event_hash
            )
            self.assertEqual(
                sum(batch.count for batch in replay_trigger_batches),
                trigger_count + trailing_triggers.count,
            )
            replayed_trigger_times = np.concatenate(
                [batch.t for batch in replay_trigger_batches]
            )
            replayed_trigger_ids = np.concatenate(
                [batch.ids for batch in replay_trigger_batches]
            )
            replayed_trigger_edges = np.concatenate(
                [batch.rising for batch in replay_trigger_batches]
            )
            np.testing.assert_array_equal(
                replayed_trigger_times,
                np.concatenate((triggers.t, trailing_triggers.t)),
            )
            np.testing.assert_array_equal(
                replayed_trigger_ids,
                np.concatenate((triggers.ids, trailing_triggers.ids)),
            )
            np.testing.assert_array_equal(
                replayed_trigger_edges,
                np.concatenate((triggers.rising, trailing_triggers.rising)),
            )
            replayed_trigger_hash, _ = expected_structured_hashes(
                b"TRG1",
                (
                    replayed_trigger_times[:trigger_count],
                    replayed_trigger_ids[:trigger_count],
                    replayed_trigger_edges[:trigger_count],
                ),
                capture_data.TRIGGER_DTYPE,
                capture_data.MAX_BATCH_EVENTS,
            )
            self.assertEqual(replayed_trigger_hash, trigger_full_hash)
            self.assertEqual(
                hashlib.sha256(output.read_bytes()).hexdigest(), input_sha256
            )
            print(
                f"split_trigger_count={trigger_count} trigger_parts={len(trigger_messages)} "
                f"trigger_logical_payload_bytes={8 + trigger_count * capture_data.TRIGGER_DTYPE.itemsize} "
                f"trigger_full_sha256={trigger_full_hash} "
                f"trigger_chunk_sha256={trigger_chunk_hashes} "
                f"event_full_sha256={event_hash} "
                f"split_rate_count={large_rate_count} "
                f"rate_full_sha256={large_rate_full_hash} "
                f"decoded_chunk_sizes={chunk_sizes} "
                f"event_count={sink.events_written} trigger_total={sink.triggers_written} "
                f"rate_total={partial_rate_count + large_rate_count} "
                f"partition_bound_bytes={max_partitioned_chunk_bound} "
                f"replay_events={sum(batch.count for batch in replay_event_batches)} "
                f"replay_triggers={sum(batch.count for batch in replay_trigger_batches)} "
                f"replay_packets={replay_packet_count} input_sha256={input_sha256} "
                f"final_file_bytes={output.stat().st_size}"
            )


if __name__ == "__main__":
    unittest.main()
