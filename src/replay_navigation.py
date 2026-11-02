from __future__ import annotations

import io
import struct
import threading
import zlib
from collections import OrderedDict
from dataclasses import dataclass
from enum import Enum
from pathlib import Path
from typing import Iterator, NewType

import numpy as np
from mcap.data_stream import ReadDataStream
from mcap.opcode import Opcode
from mcap.reader import FOOTER_SIZE, MAGIC_SIZE
from mcap.records import Channel, Chunk, ChunkIndex, Footer, Message, Schema
from mcap.stream_reader import StreamReader

import capture_replay
from capture_data import EventBatch, TriggerBatch
from capture_protocol import DeviceInfo
from event_filters import EventFilterPipeline, EventFilterResult

SensorTimeUs = NewType("SensorTimeUs", int)
ReplayPacket = capture_replay.ReplayPacket

UINT64_MAX = (1 << 64) - 1
DEFAULT_CACHE_BYTES = 16 * 1024 * 1024
MAX_CACHE_BYTES = 64 * 1024 * 1024
MAX_INDEX_BYTES = 64 * 1024 * 1024
MAX_INDEX_CHUNKS = 250_000
MAX_CHUNK_MESSAGES = 200_000
MAX_TOTAL_MESSAGES = 5_000_000
EVENT_KIND = 1
TRIGGER_KIND = 2
INDEX_RECORD = struct.Struct("<QQQIIIIHB")
INDEX_DTYPE = np.dtype(
    [
        ("sensor_start_us", "<u8"),
        ("sensor_end_us", "<u8"),
        ("log_time_ns", "<u8"),
        ("chunk_ordinal", "<u4"),
        ("message_ordinal", "<u4"),
        ("message_offset", "<u4"),
        ("sequence", "<u4"),
        ("channel_id", "<u2"),
        ("kind", "u1"),
    ]
)


class ReplayNavigationError(ValueError):
    pass


class ReplayCancelled(ReplayNavigationError):
    pass


class NavigationDirection(Enum):
    BACKWARD = -1
    FORWARD = 1


@dataclass(frozen=True, slots=True)
class RecordingBounds:
    start_sensor_time_us: SensorTimeUs
    end_sensor_time_us: SensorTimeUs
    event_count: int
    trigger_count: int
    message_count: int
    chunk_count: int
    device: DeviceInfo


@dataclass(frozen=True, slots=True)
class NavigationState:
    sensor_time_us: SensorTimeUs | None
    paused: bool
    source_generation: int


@dataclass(frozen=True, slots=True)
class NavigationResult:
    requested_sensor_time_us: SensorTimeUs
    sensor_time_us: SensorTimeUs
    packet_start_sensor_time_us: SensorTimeUs
    packet_end_sensor_time_us: SensorTimeUs
    packet: ReplayPacket
    filter_result: EventFilterResult | None
    timeline_index: int
    timeline_count: int
    paused: bool
    reset_temporal_state: bool
    at_boundary: bool

    @property
    def events(self) -> EventBatch:
        if self.filter_result is not None:
            return self.filter_result.events
        return self.packet[0]

    @property
    def triggers(self) -> TriggerBatch:
        return self.packet[1]


def _checked_integer(value: object, name: str, maximum: int) -> int:
    if isinstance(value, (bool, np.bool_)) or not isinstance(value, (int, np.integer)):
        raise ValueError(f"{name} must be an integer")
    normalized = int(value)
    if not 0 <= normalized <= maximum:
        raise ValueError(f"{name} is outside its supported range")
    return normalized


def _source_identity(path: Path) -> tuple[int, int, int, int, int]:
    stat = path.stat()
    return (
        stat.st_dev,
        stat.st_ino,
        stat.st_size,
        stat.st_mtime_ns,
        stat.st_ctime_ns,
    )


def _scan_unindexed_chunk_indexes(
    stream,
    summary_start: int,
    file_size: int,
    path: Path,
    source_identity: tuple[int, int, int, int, int],
    cancel_event: threading.Event,
) -> Iterator[ChunkIndex]:
    offset = MAGIC_SIZE
    record_count = 0
    chunk_count = 0
    while offset < summary_start:
        if cancel_event.is_set():
            raise ReplayCancelled("replay navigation was cancelled")
        record_count += 1
        if record_count > MAX_INDEX_CHUNKS + 64:
            raise ReplayNavigationError(
                "recording exceeds the bounded data-section scan"
            )
        if summary_start - offset < 9 or offset + 9 > file_size:
            raise ReplayNavigationError("MCAP data section record header is truncated")
        stream.seek(offset)
        header = stream.read(9)
        if len(header) != 9:
            raise ReplayNavigationError("MCAP data section record header is truncated")
        record_length = struct.unpack_from("<Q", header, 1)[0]
        record_end = offset + 9 + record_length
        if (
            record_length > capture_replay.MAX_RECORD_BYTES
            or record_end > summary_start
            or record_end > file_size
        ):
            raise ReplayNavigationError(
                "MCAP data section record exceeds physical file bounds"
            )
        if header[0] == int(Opcode.MESSAGE):
            raise ReplayNavigationError(
                "recording contains messages outside bounded MCAP chunks"
            )
        if header[0] == int(Opcode.CHUNK):
            if chunk_count >= MAX_INDEX_CHUNKS:
                raise ReplayNavigationError("recording exceeds the bounded chunk index")
            if _source_identity(path) != source_identity:
                raise ReplayNavigationError(
                    "recording changed after its sensor index was built"
                )
            stream.seek(offset + 9)
            record_stream = ReadDataStream(stream)
            try:
                message_start_time = record_stream.read8()
                message_end_time = record_stream.read8()
                uncompressed_size = record_stream.read8()
                record_stream.read4()
                compression_length = record_stream.read4()
                if (
                    compression_length > 16
                    or record_stream.count + compression_length + 8 > record_length
                ):
                    raise ReplayNavigationError("MCAP chunk header is invalid")
                compression_bytes = record_stream.read(compression_length)
                if len(compression_bytes) != compression_length:
                    raise ReplayNavigationError("MCAP chunk header is truncated")
                compression = compression_bytes.decode("utf-8", "strict")
                compressed_size = record_stream.read8()
                if (
                    compressed_size > capture_replay.MAX_RECORD_BYTES
                    or record_stream.count + compressed_size != record_length
                ):
                    raise ReplayNavigationError("MCAP chunk data length is invalid")
            except ReplayNavigationError:
                raise
            except Exception as error:
                raise ReplayNavigationError(
                    "MCAP chunk record is unreadable"
                ) from error
            stream.seek(record_end)
            if uncompressed_size > capture_replay.MAX_CHUNK_BYTES:
                raise ReplayNavigationError(
                    "MCAP chunk exceeds the bounded replay limit"
                )
            if message_start_time > message_end_time:
                raise ReplayNavigationError("MCAP chunk time bounds are invalid")
            chunk_count += 1
            chunk_index = ChunkIndex(
                chunk_length=9 + record_length,
                chunk_start_offset=offset,
                compression=compression,
                compressed_size=compressed_size,
                message_end_time=message_end_time,
                message_index_length=0,
                message_index_offsets={},
                message_start_time=message_start_time,
                uncompressed_size=uncompressed_size,
            )
            offset = record_end
            yield chunk_index
        else:
            offset = record_end


def _event_slice_through(
    events: EventBatch, sensor_time_us: SensorTimeUs
) -> EventBatch:
    stop = int(np.searchsorted(events.t, sensor_time_us, side="right"))
    if stop == events.count:
        return events
    return EventBatch(
        events.t[:stop].copy(),
        events.x[:stop].copy(),
        events.y[:stop].copy(),
        events.on[:stop].copy(),
    )


def _trigger_slice_through(
    triggers: TriggerBatch, sensor_time_us: SensorTimeUs
) -> TriggerBatch:
    stop = int(np.searchsorted(triggers.t, sensor_time_us, side="right"))
    if stop == triggers.count:
        return triggers
    return TriggerBatch(
        triggers.t[:stop].copy(),
        triggers.ids[:stop].copy(),
        triggers.rising[:stop].copy(),
    )


class IndexedMcapReader:
    def __init__(
        self,
        path: Path,
        *,
        max_cache_bytes: int = DEFAULT_CACHE_BYTES,
        cancel_event: threading.Event | None = None,
    ) -> None:
        if not isinstance(path, Path):
            raise TypeError("recording path must be a pathlib.Path")
        if isinstance(max_cache_bytes, (bool, np.bool_)) or not isinstance(
            max_cache_bytes, (int, np.integer)
        ):
            raise ValueError("cache limit must be an integer byte count")
        max_cache_bytes = int(max_cache_bytes)
        if not 0 <= max_cache_bytes <= MAX_CACHE_BYTES:
            raise ValueError("cache limit exceeds the bounded replay cache")
        self.path = path
        self.max_cache_bytes = max_cache_bytes
        self._cancel_event = (
            cancel_event if cancel_event is not None else threading.Event()
        )
        self._lock = threading.RLock()
        self._chunk_cache: OrderedDict[int, bytes] = OrderedDict()
        self._cache_bytes = 0
        self._closed = False
        self._source_identity = _source_identity(path)
        self._check_cancelled()
        summary, self.device, expected_events, expected_triggers, self.provenance = (
            capture_replay._inspect(path)
        )
        self._verify_source_identity()
        if len(summary.chunk_indexes) > MAX_INDEX_CHUNKS:
            raise ReplayNavigationError("recording exceeds the bounded chunk index")
        statistics = getattr(summary, "statistics", None)
        if statistics is None:
            raise ReplayNavigationError("recording is missing indexed statistics")
        if statistics.chunk_count > MAX_INDEX_CHUNKS:
            raise ReplayNavigationError("recording exceeds the bounded chunk index")
        self._summary = summary
        self._channels: dict[int, Channel] = summary.channels
        self._index_storage = bytearray()
        file_size = path.stat().st_size
        with path.open("rb") as stream:
            summary_start = self._summary_start(stream, file_size)
            if summary.chunk_indexes:
                if statistics.chunk_count != len(summary.chunk_indexes):
                    raise ReplayNavigationError(
                        "recording chunk index count is inconsistent"
                    )
                self._chunks = tuple(
                    sorted(
                        summary.chunk_indexes,
                        key=lambda item: item.chunk_start_offset,
                    )
                )
            else:
                self._chunks = tuple(
                    _scan_unindexed_chunk_indexes(
                        stream,
                        summary_start,
                        file_size,
                        path,
                        self._source_identity,
                        self._cancel_event,
                    )
                )
                if not self._chunks:
                    raise ReplayNavigationError(
                        "recording has no chunked MCAP data for bounded sensor navigation"
                    )
                if statistics.chunk_count != len(self._chunks):
                    raise ReplayNavigationError(
                        "MCAP physical chunk count disagrees with its summary"
                    )
            index_values = self._build_index(
                stream,
                summary_start,
                expected_events,
                expected_triggers,
                statistics,
            )
        self._verify_source_identity()
        (
            event_count,
            trigger_count,
            message_count,
            sensor_start_us,
            sensor_end_us,
        ) = index_values
        self._entries = np.frombuffer(self._index_storage, dtype=INDEX_DTYPE)
        if not len(self._entries):
            raise ReplayNavigationError(
                "recording contains no event or trigger sensor timestamps"
            )
        self._sensor_order = np.argsort(self._entries["sensor_end_us"], kind="stable")
        self._sensor_end_times = self._entries["sensor_end_us"][self._sensor_order]
        self.bounds = RecordingBounds(
            SensorTimeUs(sensor_start_us),
            SensorTimeUs(sensor_end_us),
            event_count,
            trigger_count,
            message_count,
            len(self._chunks),
            self.device,
        )

    @property
    def packet_count(self) -> int:
        return len(self._entries)

    @property
    def cache_bytes(self) -> int:
        with self._lock:
            return self._cache_bytes

    def cancel(self) -> None:
        self._cancel_event.set()

    def close(self) -> None:
        with self._lock:
            self._chunk_cache.clear()
            self._cache_bytes = 0
            self._closed = True

    def read_packet(self, packet_index: int) -> ReplayPacket:
        index = _checked_integer(packet_index, "packet_index", UINT64_MAX)
        if index >= self.packet_count:
            raise IndexError("packet_index is outside the sensor index")
        self._check_cancelled()
        entry = self._entries[index]
        message = self._message_for_entry(entry)
        channel = self._channels[int(entry["channel_id"])]
        if channel.topic == "/events":
            events = capture_replay._decode_event(
                message.data, self.device.width, self.device.height
            )
            return events, capture_replay._empty_triggers(), None
        triggers = capture_replay._decode_trigger(message.data)
        return capture_replay._empty_events(), triggers, None

    def _check_cancelled(self) -> None:
        if self._cancel_event.is_set():
            raise ReplayCancelled("replay navigation was cancelled")
        if self._closed:
            raise ReplayNavigationError("replay reader is closed")

    def _verify_source_identity(self) -> None:
        if _source_identity(self.path) != self._source_identity:
            raise ReplayNavigationError(
                "recording changed after its sensor index was built"
            )

    @staticmethod
    def _summary_start(stream, file_size: int) -> int:
        footer_offset = file_size - FOOTER_SIZE - MAGIC_SIZE
        if footer_offset <= MAGIC_SIZE:
            raise ReplayNavigationError(
                "recording is too short to contain an MCAP footer"
            )
        stream.seek(footer_offset)
        footer = next(
            StreamReader(
                stream,
                skip_magic=True,
                record_size_limit=capture_replay.MAX_RECORD_BYTES,
            ).records,
            None,
        )
        if not isinstance(footer, Footer):
            raise ReplayNavigationError("recording footer is invalid")
        if not 0 < footer.summary_start < footer_offset:
            raise ReplayNavigationError("recording summary offset is invalid")
        return footer.summary_start

    def _read_chunk(self, stream, chunk_index: ChunkIndex, summary_start: int) -> Chunk:
        start = chunk_index.chunk_start_offset
        end = start + chunk_index.chunk_length
        if (
            start < MAGIC_SIZE
            or chunk_index.chunk_length < 9
            or chunk_index.chunk_length > capture_replay.MAX_RECORD_BYTES + 9
            or end > summary_start
        ):
            raise ReplayNavigationError(
                "MCAP chunk index points outside the data section"
            )
        stream.seek(start)
        try:
            record = next(
                StreamReader(
                    stream,
                    skip_magic=True,
                    emit_chunks=True,
                    validate_crcs=True,
                    record_size_limit=capture_replay.MAX_RECORD_BYTES,
                ).records,
                None,
            )
        except Exception as error:
            raise ReplayNavigationError("MCAP indexed chunk is unreadable") from error
        if (
            not isinstance(record, Chunk)
            or stream.tell() - start != chunk_index.chunk_length
        ):
            raise ReplayNavigationError("MCAP chunk index points to an invalid chunk")
        if (
            record.compression != chunk_index.compression
            or len(record.data) != chunk_index.compressed_size
            or record.uncompressed_size != chunk_index.uncompressed_size
            or record.message_start_time != chunk_index.message_start_time
            or record.message_end_time != chunk_index.message_end_time
        ):
            raise ReplayNavigationError("MCAP chunk index metadata is inconsistent")
        if record.message_start_time > record.message_end_time:
            raise ReplayNavigationError("MCAP chunk time bounds are invalid")
        return record

    @staticmethod
    def _decompress_chunk(chunk: Chunk) -> bytes:
        if chunk.compression == "":
            if (
                len(chunk.data) > capture_replay.MAX_CHUNK_BYTES
                or len(chunk.data) != chunk.uncompressed_size
            ):
                raise ReplayNavigationError("uncompressed MCAP chunk size is invalid")
            data = chunk.data
        elif chunk.compression == "zstd":
            data = capture_replay._decompress_zstd_chunk(chunk)
        else:
            raise ReplayNavigationError(
                f"unsupported MCAP chunk compression: {chunk.compression!r}"
            )
        if (
            chunk.uncompressed_crc
            and zlib.crc32(data) & 0xFFFFFFFF != chunk.uncompressed_crc
        ):
            raise ReplayNavigationError("MCAP chunk CRC mismatch")
        return data

    def _build_index(
        self,
        stream,
        summary_start: int,
        expected_events: int,
        expected_triggers: int,
        statistics: object,
    ) -> tuple[int, int, int, int, int]:
        event_count = 0
        trigger_count = 0
        message_count = 0
        channel_message_counts: dict[int, int] = {}
        seen_schemas: set[int] = set()
        seen_channels: set[int] = set()
        sensor_start_us: int | None = None
        sensor_end_us: int | None = None
        last_event_timestamp: int | None = None
        last_trigger_timestamp: int | None = None
        previous_chunk_end = MAGIC_SIZE
        for chunk_ordinal, chunk_index in enumerate(self._chunks):
            self._check_cancelled()
            self._verify_source_identity()
            if chunk_index.chunk_start_offset < previous_chunk_end:
                raise ReplayNavigationError("MCAP chunk indexes overlap or regress")
            previous_chunk_end = (
                chunk_index.chunk_start_offset + chunk_index.chunk_length
            )
            chunk = self._read_chunk(stream, chunk_index, summary_start)
            chunk_data = self._decompress_chunk(chunk)
            record_stream = ReadDataStream(io.BytesIO(chunk_data))
            indexed_messages: dict[int, bytearray] = {}
            chunk_message_count = 0
            chunk_log_start: int | None = None
            chunk_log_end: int | None = None
            while record_stream.count < len(chunk_data):
                self._check_cancelled()
                message_offset = record_stream.count
                opcode = record_stream.read1()
                record_length = record_stream.read8()
                record_end = record_stream.count + record_length
                if record_length > capture_replay.MAX_RECORD_BYTES or record_end > len(
                    chunk_data
                ):
                    raise ReplayNavigationError(
                        "MCAP chunk contains an oversized record"
                    )
                if opcode == Opcode.MESSAGE:
                    if record_length < 22:
                        raise ReplayNavigationError(
                            "MCAP chunk contains a short message"
                        )
                    message = Message.read(record_stream, record_length)
                    if message.channel_id not in self._channels:
                        raise ReplayNavigationError(
                            "MCAP message references an unknown channel"
                        )
                    channel = self._channels[message.channel_id]
                    if channel.schema_id not in self._summary.schemas:
                        raise ReplayNavigationError(
                            "MCAP message channel references an unknown schema"
                        )
                    if (
                        not chunk_index.message_start_time
                        <= message.log_time
                        <= chunk_index.message_end_time
                    ):
                        raise ReplayNavigationError(
                            "MCAP message is outside its indexed log-time bounds"
                        )
                    chunk_log_start = (
                        message.log_time
                        if chunk_log_start is None
                        else min(chunk_log_start, message.log_time)
                    )
                    chunk_log_end = (
                        message.log_time
                        if chunk_log_end is None
                        else max(chunk_log_end, message.log_time)
                    )
                    channel_indexes = indexed_messages.setdefault(
                        message.channel_id, bytearray()
                    )
                    channel_indexes.extend(
                        struct.pack("<QQ", message.log_time, message_offset)
                    )
                    chunk_message_count += 1
                    message_count += 1
                    channel_message_counts[message.channel_id] = (
                        channel_message_counts.get(message.channel_id, 0) + 1
                    )
                    if (
                        chunk_message_count > MAX_CHUNK_MESSAGES
                        or message_count > MAX_TOTAL_MESSAGES
                    ):
                        raise ReplayNavigationError(
                            "recording exceeds the bounded message index"
                        )
                    topic = channel.topic
                    if topic == "/events":
                        batch = capture_replay._decode_event(
                            message.data, self.device.width, self.device.height
                        )
                        if batch.count:
                            first = int(batch.t[0])
                            last = int(batch.t[-1])
                            if (
                                last_event_timestamp is not None
                                and first < last_event_timestamp
                            ):
                                raise ReplayNavigationError(
                                    "event sensor timestamps regress"
                                )
                            last_event_timestamp = last
                            event_count += batch.count
                            sensor_start_us = (
                                first
                                if sensor_start_us is None
                                else min(sensor_start_us, first)
                            )
                            sensor_end_us = (
                                last
                                if sensor_end_us is None
                                else max(sensor_end_us, last)
                            )
                            self._append_index_entry(
                                message,
                                chunk_ordinal,
                                chunk_message_count - 1,
                                message_offset,
                                first,
                                last,
                                EVENT_KIND,
                            )
                    elif topic == "/triggers":
                        batch = capture_replay._decode_trigger(message.data)
                        if batch.count:
                            first = int(batch.t[0])
                            last = int(batch.t[-1])
                            if (
                                last_trigger_timestamp is not None
                                and first < last_trigger_timestamp
                            ):
                                raise ReplayNavigationError(
                                    "trigger sensor timestamps regress"
                                )
                            last_trigger_timestamp = last
                            trigger_count += batch.count
                            sensor_start_us = (
                                first
                                if sensor_start_us is None
                                else min(sensor_start_us, first)
                            )
                            sensor_end_us = (
                                last
                                if sensor_end_us is None
                                else max(sensor_end_us, last)
                            )
                            self._append_index_entry(
                                message,
                                chunk_ordinal,
                                chunk_message_count - 1,
                                message_offset,
                                first,
                                last,
                                TRIGGER_KIND,
                            )
                    else:
                        capture_replay._validate_derived_message(
                            topic, message.data, self.device.width, self.device.height
                        )
                elif opcode == Opcode.CHANNEL:
                    channel = Channel.read(record_stream)
                    expected = self._summary.channels.get(channel.id)
                    if expected is None or capture_replay._channel_signature(
                        channel
                    ) != capture_replay._channel_signature(expected):
                        raise ReplayNavigationError(
                            "MCAP chunk channel differs from its summary"
                        )
                    seen_channels.add(channel.id)
                elif opcode == Opcode.SCHEMA:
                    schema = Schema.read(record_stream)
                    expected = self._summary.schemas.get(schema.id)
                    if expected is None or capture_replay._schema_signature(
                        schema
                    ) != capture_replay._schema_signature(expected):
                        raise ReplayNavigationError(
                            "MCAP chunk schema differs from its summary"
                        )
                    seen_schemas.add(schema.id)
                else:
                    record_stream.read(record_length)
                if record_stream.count > record_end:
                    raise ReplayNavigationError(
                        "MCAP chunk record exceeds its declared length"
                    )
                if record_stream.count < record_end:
                    record_stream.read(record_end - record_stream.count)
            message_bounds = (
                (chunk_log_start, chunk_log_end) if chunk_message_count else (0, 0)
            )
            if message_bounds != (
                chunk_index.message_start_time,
                chunk_index.message_end_time,
            ):
                raise ReplayNavigationError(
                    "MCAP chunk message times disagree with its index"
                )
            self._validate_message_indexes(
                stream, chunk_index, indexed_messages, summary_start
            )
        if message_count != statistics.message_count:
            raise ReplayNavigationError(
                "MCAP contains messages outside its bounded chunk index or has a count mismatch"
            )
        if channel_message_counts != dict(statistics.channel_message_counts):
            raise ReplayNavigationError(
                "MCAP channel message counts disagree with its summary"
            )
        if seen_schemas != set(self._summary.schemas) or seen_channels != set(
            self._summary.channels
        ):
            raise ReplayNavigationError(
                "MCAP schema or channel declarations are outside indexed chunks"
            )
        if event_count != expected_events or trigger_count != expected_triggers:
            raise ReplayNavigationError(
                "MCAP sensor message counts disagree with its metadata"
            )
        if sensor_start_us is None or sensor_end_us is None:
            raise ReplayNavigationError("recording contains no sensor timestamps")
        return (
            event_count,
            trigger_count,
            message_count,
            sensor_start_us,
            sensor_end_us,
        )

    def _append_index_entry(
        self,
        message: Message,
        chunk_ordinal: int,
        message_ordinal: int,
        message_offset: int,
        sensor_start_us: int,
        sensor_end_us: int,
        kind: int,
    ) -> None:
        if len(self._index_storage) + INDEX_RECORD.size > MAX_INDEX_BYTES:
            raise ReplayNavigationError("sensor-time index exceeds its byte budget")
        self._index_storage.extend(
            INDEX_RECORD.pack(
                sensor_start_us,
                sensor_end_us,
                message.log_time,
                chunk_ordinal,
                message_ordinal,
                message_offset,
                message.sequence,
                message.channel_id,
                kind,
            )
        )

    @staticmethod
    def _validate_message_indexes(
        stream,
        chunk_index: ChunkIndex,
        expected: dict[int, bytearray],
        summary_start: int,
    ) -> None:
        offsets = chunk_index.message_index_offsets
        if not offsets:
            if chunk_index.message_index_length:
                raise ReplayNavigationError("MCAP message index offsets are missing")
            return
        if set(offsets) != set(expected) or len(set(offsets.values())) != len(offsets):
            raise ReplayNavigationError(
                "MCAP message index channel set is inconsistent"
            )
        total_length = 0
        chunk_end = chunk_index.chunk_start_offset + chunk_index.chunk_length
        for channel_id, offset in offsets.items():
            if offset < chunk_end or offset + 15 > summary_start:
                raise ReplayNavigationError(
                    "MCAP message index points outside the summary"
                )
            stream.seek(offset)
            header = stream.read(9)
            if len(header) != 9 or header[0] != int(Opcode.MESSAGE_INDEX):
                raise ReplayNavigationError(
                    "MCAP chunk index points to an invalid message index"
                )
            record_length = struct.unpack_from("<Q", header, 1)[0]
            if record_length < 6 or record_length > capture_replay.MAX_SUMMARY_BYTES:
                raise ReplayNavigationError(
                    "MCAP message index exceeds its bounded limit"
                )
            record_end = offset + 9 + record_length
            if record_end > summary_start:
                raise ReplayNavigationError("MCAP message index exceeds the summary")
            index_stream = ReadDataStream(stream)
            indexed_channel_id = index_stream.read2()
            records_length = index_stream.read4()
            expected_records = expected[channel_id]
            if (
                indexed_channel_id != channel_id
                or records_length != record_length - 6
                or records_length != len(expected_records)
                or records_length % 16
            ):
                raise ReplayNavigationError("MCAP message index record is inconsistent")
            for record_offset in range(0, records_length, 16):
                if (
                    index_stream.read(16)
                    != expected_records[record_offset : record_offset + 16]
                ):
                    raise ReplayNavigationError(
                        "MCAP message index entries disagree with chunk data"
                    )
            if offset + 9 + index_stream.count != record_end:
                raise ReplayNavigationError("MCAP message index length is inconsistent")
            total_length += record_end - offset
        if total_length != chunk_index.message_index_length:
            raise ReplayNavigationError(
                "MCAP chunk message index length is inconsistent"
            )

    def _message_for_entry(self, entry: np.void) -> Message:
        chunk_ordinal = int(entry["chunk_ordinal"])
        chunk_data = self._chunk_data(chunk_ordinal)
        offset = int(entry["message_offset"])
        if offset + 9 > len(chunk_data):
            raise ReplayNavigationError(
                "sensor index points outside its uncompressed chunk"
            )
        message_stream = io.BytesIO(chunk_data)
        message_stream.seek(offset)
        record_stream = ReadDataStream(message_stream)
        opcode = record_stream.read1()
        record_length = record_stream.read8()
        if (
            opcode != int(Opcode.MESSAGE)
            or record_length < 22
            or record_length > capture_replay.MAX_RECORD_BYTES
            or offset + 9 + record_length > len(chunk_data)
        ):
            raise ReplayNavigationError("sensor index points to an invalid message")
        message = Message.read(record_stream, record_length)
        if (
            record_stream.count != 9 + record_length
            or message.channel_id != int(entry["channel_id"])
            or message.log_time != int(entry["log_time_ns"])
            or message.sequence != int(entry["sequence"])
        ):
            raise ReplayNavigationError("sensor index message identity is inconsistent")
        return message

    def _chunk_data(self, chunk_ordinal: int) -> bytes:
        self._check_cancelled()
        self._verify_source_identity()
        with self._lock:
            if self._closed:
                raise ReplayNavigationError("replay reader is closed")
            cached = self._chunk_cache.get(chunk_ordinal)
            if cached is not None:
                self._chunk_cache.move_to_end(chunk_ordinal)
                return cached
            with self.path.open("rb") as stream:
                chunk = self._read_chunk(
                    stream,
                    self._chunks[chunk_ordinal],
                    self._summary_start_for_current_file(stream),
                )
                decoded = self._decompress_chunk(chunk)
            self._verify_source_identity()
            if len(decoded) <= self.max_cache_bytes:
                while (
                    self._chunk_cache
                    and self._cache_bytes + len(decoded) > self.max_cache_bytes
                ):
                    _old_index, old_data = self._chunk_cache.popitem(last=False)
                    self._cache_bytes -= len(old_data)
                self._chunk_cache[chunk_ordinal] = decoded
                self._cache_bytes += len(decoded)
            return decoded

    def _summary_start_for_current_file(self, stream) -> int:
        file_size = self.path.stat().st_size
        return self._summary_start(stream, file_size)


class ReplayNavigationController:
    def __init__(
        self,
        reader: IndexedMcapReader,
        *,
        filter_pipeline: EventFilterPipeline | None = None,
        source_generation: int = 0,
        paused: bool = False,
    ) -> None:
        if not isinstance(reader, IndexedMcapReader):
            raise TypeError("reader must be an IndexedMcapReader")
        if filter_pipeline is not None and not isinstance(
            filter_pipeline, EventFilterPipeline
        ):
            raise TypeError("filter_pipeline must be an EventFilterPipeline or None")
        if filter_pipeline is not None and (
            filter_pipeline.geometry.width != reader.device.width
            or filter_pipeline.geometry.height != reader.device.height
        ):
            raise ValueError("filter geometry differs from the recording device")
        if not isinstance(paused, bool):
            raise ValueError("paused must be boolean")
        self.reader = reader
        self.filter_pipeline = filter_pipeline
        self._source_generation = self._validated_generation(source_generation)
        self._generation_reset_pending = False
        self._paused = paused
        self._cursor_sensor_time_us: SensorTimeUs | None = None
        self._timeline_index: int | None = None
        self._last_result_generation: int | None = None

    @property
    def source_generation(self) -> int:
        return self._source_generation

    @property
    def state(self) -> NavigationState:
        return NavigationState(
            self._cursor_sensor_time_us, self._paused, self._source_generation
        )

    def pause(self) -> NavigationState:
        self._paused = True
        return self.state

    def resume(self) -> NavigationState:
        self._paused = False
        return self.state

    def cancel(self) -> None:
        self.reader.cancel()

    def set_source_generation(self, source_generation: int) -> NavigationState:
        generation = self._validated_generation(source_generation)
        if generation != self._source_generation:
            self._source_generation = generation
            self._generation_reset_pending = True
            if self.filter_pipeline is not None:
                self.filter_pipeline.reset(source_generation=generation)
        return self.state

    def scrub(self, sensor_time_us: SensorTimeUs) -> NavigationResult:
        requested = SensorTimeUs(
            _checked_integer(sensor_time_us, "sensor_time_us", UINT64_MAX)
        )
        cursor = SensorTimeUs(
            min(
                max(requested, self.reader.bounds.start_sensor_time_us),
                self.reader.bounds.end_sensor_time_us,
            )
        )
        position = self._position_for_sensor_time(cursor)
        return self._make_result(
            requested,
            cursor,
            position,
            force_temporal_reset=True,
            at_boundary=(
                cursor != requested
                or cursor == self.reader.bounds.start_sensor_time_us
                or cursor == self.reader.bounds.end_sensor_time_us
            ),
        )

    def seek_backward(self, delta_us: int) -> NavigationResult:
        delta = self._positive_delta(delta_us)
        origin = (
            self.reader.bounds.end_sensor_time_us
            if self._cursor_sensor_time_us is None
            else self._cursor_sensor_time_us
        )
        requested = max(0, origin - delta)
        return self.scrub(SensorTimeUs(requested))

    def seek_forward(self, delta_us: int) -> NavigationResult:
        delta = self._positive_delta(delta_us)
        origin = (
            self.reader.bounds.start_sensor_time_us
            if self._cursor_sensor_time_us is None
            else self._cursor_sensor_time_us
        )
        requested = min(UINT64_MAX, origin + delta)
        return self.scrub(SensorTimeUs(requested))

    def step(self, direction: NavigationDirection) -> NavigationResult:
        if not isinstance(direction, NavigationDirection):
            raise TypeError("direction must be a NavigationDirection")
        count = self.reader.packet_count
        if self._timeline_index is None:
            position = 0 if direction is NavigationDirection.FORWARD else count - 1
        else:
            position = self._timeline_index + direction.value
            position = min(max(position, 0), count - 1)
        at_boundary = position == 0 or position == count - 1
        entry_index = int(self.reader._sensor_order[position])
        entry = self.reader._entries[entry_index]
        cursor = SensorTimeUs(int(entry["sensor_end_us"]))
        return self._make_result(
            cursor,
            cursor,
            position,
            force_temporal_reset=direction is NavigationDirection.BACKWARD,
            at_boundary=at_boundary,
        )

    def _position_for_sensor_time(self, sensor_time_us: SensorTimeUs) -> int:
        order = self.reader._sensor_order
        sorted_ends = self.reader._sensor_end_times
        position = int(np.searchsorted(sorted_ends, sensor_time_us, side="left"))
        if position >= len(order):
            return len(order) - 1
        entry_index = int(order[position])
        entry = self.reader._entries[entry_index]
        if int(entry["sensor_start_us"]) > sensor_time_us and position > 0:
            return position - 1
        return position

    def _make_result(
        self,
        requested_sensor_time_us: SensorTimeUs,
        sensor_time_us: SensorTimeUs,
        timeline_index: int,
        *,
        force_temporal_reset: bool,
        at_boundary: bool,
    ) -> NavigationResult:
        self.reader._check_cancelled()
        entry_index = int(self.reader._sensor_order[timeline_index])
        entry = self.reader._entries[entry_index]
        raw_events, raw_triggers, _status = self.reader.read_packet(entry_index)
        events = _event_slice_through(raw_events, sensor_time_us)
        triggers = _trigger_slice_through(raw_triggers, sensor_time_us)
        packet: ReplayPacket = (events, triggers, None)
        generation_changed = (
            self._last_result_generation is not None
            and self.source_generation != self._last_result_generation
        )
        moved_backwards = (
            self._cursor_sensor_time_us is not None
            and sensor_time_us < self._cursor_sensor_time_us
        )
        reset_temporal_state = (
            force_temporal_reset
            or self._generation_reset_pending
            or generation_changed
            or moved_backwards
        )
        filter_result = None
        if self.filter_pipeline is not None:
            filter_result = self.filter_pipeline.apply(
                events,
                source_generation=self.source_generation,
                seek=reset_temporal_state,
                triggers=triggers,
            )
            if filter_result.triggers is not triggers:
                raise ReplayNavigationError(
                    "analysis filter changed the recorded trigger batch"
                )
        self._generation_reset_pending = False
        self._cursor_sensor_time_us = sensor_time_us
        self._timeline_index = timeline_index
        self._last_result_generation = self.source_generation
        return NavigationResult(
            requested_sensor_time_us,
            sensor_time_us,
            SensorTimeUs(int(entry["sensor_start_us"])),
            SensorTimeUs(int(entry["sensor_end_us"])),
            packet,
            filter_result,
            timeline_index,
            self.reader.packet_count,
            self._paused,
            reset_temporal_state,
            at_boundary,
        )

    @staticmethod
    def _positive_delta(delta_us: int) -> int:
        delta = _checked_integer(delta_us, "delta_us", UINT64_MAX)
        if delta == 0:
            raise ValueError("delta_us must be positive")
        return delta

    @staticmethod
    def _validated_generation(source_generation: int) -> int:
        return _checked_integer(source_generation, "source_generation", UINT64_MAX)
