from __future__ import annotations

import hashlib
import math
import struct
import threading
import warnings
import zlib
from collections.abc import Callable, Iterator
from dataclasses import dataclass, replace
from pathlib import Path

import numpy as np
import zstandard
from mcap.opcode import Opcode
from mcap.reader import FOOTER_SIZE, MAGIC_SIZE, SeekingReader, breakup_chunk
from mcap.records import Attachment, Channel, Chunk, Footer, Message, Schema
from mcap.stream_reader import StreamReader

import capture_data
import configuration as capture_configuration
from binding_bootstrap import (
    FbEnvelope,
    FbPayload,
    FbSessionFinished,
    FbSessionReady,
    FbSource,
)
from capture_data import EventBatch, TriggerBatch
from capture_protocol import MAX_PACKET_BYTES, VERSION, DeviceInfo

MCAP_MAGIC = b"\x89MCAP0\r\n"
MAX_RECORD_BYTES = 8 * 1024 * 1024
MAX_SUMMARY_BYTES = 16 * 1024 * 1024
MAX_ATTACHMENTS = 8
MAX_ATTACHMENT_BYTES = 2 * MAX_PACKET_BYTES
MAX_METADATA_RECORDS = 8
MAX_METADATA_FIELDS = 32
MAX_METADATA_TEXT = 4096
MAX_METADATA_BYTES = 256 * 1024
MAX_FLATBUFFER_TEXT = 1024
MAX_CHUNK_BYTES = 8 * 1024 * 1024
MAX_FRAME_EDGE = 640
MAX_FRAME_BYTES = MAX_FRAME_EDGE * MAX_FRAME_EDGE * 3
UINT64_MAX = (1 << 64) - 1
EMPTY_UINT64 = np.empty(0, dtype=np.uint64)
EMPTY_UINT16 = np.empty(0, dtype=np.uint16)
EMPTY_BOOL = np.empty(0, dtype=np.bool_)
EMPTY_UINT8 = np.empty(0, dtype=np.uint8)
CHANNEL_LAYOUTS = {
    topic: (schema_name, "speckle-bin-v1", schema_data, "speckle-bin-v1")
    for topic, schema_name, schema_data, _ in capture_data.CHANNELS
}
ReplayPacket = tuple[EventBatch, TriggerBatch, None]
WaitHook = Callable[[threading.Event, float], bool]
CONFIGURATION_STATE_ATTACHMENT = "configuration-state.pcapmsg"
DEVICE_CAPABILITIES_ATTACHMENT = "device-capabilities.pcapmsg"
FLATBUFFERS_MEDIA_TYPE = "application/x-flatbuffers"
_RECORDING_PROVENANCE_KEYS = frozenset(
    {
        "configuration_state_status",
        "configuration_state_sha256",
        "configuration_state_missing_reason",
        "configuration_acknowledged_application_status",
        "device_capabilities_status",
        "device_capabilities_sha256",
        "device_capabilities_missing_reason",
    }
)
_LEGACY_RECORDING_PROVENANCE_KEYS = frozenset(
    {
        "configuration_state_status",
        "configuration_state_sha256",
        "configuration_acknowledged_application_status",
        "configuration_acknowledged_application_sha256",
        "configuration_acknowledged_application_request_id",
        "device_capabilities_status",
        "device_capabilities_sha256",
    }
)
_LEGACY_RECORDING_PROVENANCE_BASE_KEYS = frozenset(
    {
        "configuration_state_status",
        "configuration_state_sha256",
        "configuration_acknowledged_application_status",
        "device_capabilities_status",
        "device_capabilities_sha256",
    }
)
_DECLARED_RECORDING_PROVENANCE_KEYS = (
    _RECORDING_PROVENANCE_KEYS | _LEGACY_RECORDING_PROVENANCE_KEYS
)


@dataclass(frozen=True, slots=True)
class SnapshotEvidence:
    status: str
    sha256: str | None
    missing_reason: str | None
    data: bytes | None


@dataclass(frozen=True, slots=True)
class RecordingProvenance:
    configuration_state: SnapshotEvidence
    device_capabilities: SnapshotEvidence
    configuration_acknowledged_application_status: str
    metadata: tuple[tuple[str, str], ...]
    declaration: str


class ReplayPacketStream(Iterator[ReplayPacket]):
    def __init__(
        self, packets: Iterator[ReplayPacket], provenance: RecordingProvenance
    ) -> None:
        self._packets = packets
        self.provenance = provenance

    def __iter__(self) -> ReplayPacketStream:
        return self

    def __next__(self) -> ReplayPacket:
        return next(self._packets)


def _empty_events() -> EventBatch:
    return EventBatch(EMPTY_UINT64, EMPTY_UINT16, EMPTY_UINT16, EMPTY_BOOL)


def _empty_triggers() -> TriggerBatch:
    return TriggerBatch(EMPTY_UINT64, EMPTY_UINT8, EMPTY_BOOL)


def _decode_text(value: object, name: str, limit: int = MAX_FLATBUFFER_TEXT) -> str:
    if value is None:
        return ""
    if isinstance(value, bytes):
        decoded = value.decode("utf-8", "strict")
    elif isinstance(value, str):
        decoded = value
    else:
        raise ValueError(f"{name} is not UTF-8 text")
    if len(decoded.encode("utf-8")) > limit:
        raise ValueError(f"{name} exceeds the text limit")
    return decoded


def _metadata_integer(
    metadata: dict[str, str], name: str, maximum: int = UINT64_MAX
) -> int:
    value = metadata.get(name)
    if (
        not isinstance(value, str)
        or not value
        or len(value) > 20
        or not value.isascii()
        or not value.isdecimal()
    ):
        raise ValueError(
            f"MCAP metadata field {name} is not a bounded unsigned integer"
        )
    parsed = int(value)
    if parsed > maximum:
        raise ValueError(f"MCAP metadata field {name} exceeds its range")
    return parsed


def _metadata_map(records: Iterator[object]) -> dict[str, dict[str, str]]:
    metadata: dict[str, dict[str, str]] = {}
    metadata_bytes = 0
    for record_count, record in enumerate(records, start=1):
        if record_count > MAX_METADATA_RECORDS:
            raise ValueError("MCAP has too many metadata records")
        name = _decode_text(record.name, "metadata name")
        if not name or name in metadata or len(record.metadata) > MAX_METADATA_FIELDS:
            raise ValueError("MCAP has duplicate or oversized metadata")
        record_bytes = len(name.encode("utf-8"))
        if metadata_bytes + record_bytes > MAX_METADATA_BYTES:
            raise ValueError("MCAP metadata exceeds the bounded replay limit")
        values: dict[str, str] = {}
        for key, value in record.metadata.items():
            decoded_key = _decode_text(key, "metadata key", MAX_METADATA_TEXT)
            decoded_value = _decode_text(value, "metadata value", MAX_METADATA_TEXT)
            field_bytes = len(decoded_key.encode("utf-8")) + len(
                decoded_value.encode("utf-8")
            )
            if metadata_bytes + record_bytes + field_bytes > MAX_METADATA_BYTES:
                raise ValueError("MCAP metadata exceeds the bounded replay limit")
            values[decoded_key] = decoded_value
            record_bytes += field_bytes
        metadata_bytes += record_bytes
        metadata[name] = values
    if not {"bench", "run_stats"}.issubset(metadata):
        raise ValueError("MCAP is missing required recording metadata")
    return metadata


def _validate_recording_provenance(
    metadata: dict[str, dict[str, str]], attachments: dict[str, Attachment]
) -> RecordingProvenance:
    values = metadata.get("recording_configuration", {})
    declared = _DECLARED_RECORDING_PROVENANCE_KEYS.intersection(values)
    has_snapshot_attachment = any(
        name in attachments
        for name in (CONFIGURATION_STATE_ATTACHMENT, DEVICE_CAPABILITIES_ATTACHMENT)
    )
    if not declared:
        if has_snapshot_attachment:
            raise ValueError("MCAP provenance attachments have no metadata declaration")
        unknown = SnapshotEvidence("legacy_unknown", None, None, None)
        return RecordingProvenance(
            unknown,
            unknown,
            "legacy_unknown",
            tuple(sorted(values.items())),
            "legacy_unknown",
        )

    complete = _RECORDING_PROVENANCE_KEYS.issubset(values)
    if not complete and not _LEGACY_RECORDING_PROVENANCE_BASE_KEYS.issubset(values):
        raise ValueError("MCAP recording provenance metadata is incomplete")
    declaration = "complete" if complete else "legacy_partial"

    def validate_snapshot(
        label: str,
        status_key: str,
        hash_key: str,
        reason_key: str,
        attachment_name: str,
    ) -> SnapshotEvidence:
        status = values[status_key]
        digest = values[hash_key]
        reason = values.get(reason_key)
        if status not in {"available", "unavailable"}:
            raise ValueError(f"MCAP {label} provenance has an invalid status")
        expected_reason = (
            "not_applicable"
            if status == "available"
            else "not_available_at_recording_start"
        )
        if reason is None:
            reason = "not_declared"
        if complete and reason != expected_reason:
            raise ValueError(f"MCAP {label} provenance has an invalid missing reason")
        if not complete and reason not in {expected_reason, "not_declared"}:
            raise ValueError(f"MCAP {label} provenance has an invalid missing reason")
        attachment = attachments.get(attachment_name)
        if status == "available":
            if len(digest) != 64 or any(
                character not in "0123456789abcdef" for character in digest
            ):
                raise ValueError(f"MCAP {label} provenance has a malformed SHA-256")
            if attachment is None:
                raise ValueError(f"MCAP {label} provenance is missing its attachment")
            if attachment.media_type != FLATBUFFERS_MEDIA_TYPE:
                raise ValueError(
                    f"MCAP {label} provenance attachment has an invalid media type"
                )
            if hashlib.sha256(attachment.data).hexdigest() != digest:
                raise ValueError(
                    f"MCAP {label} provenance SHA-256 does not match its attachment"
                )
            try:
                if attachment_name == CONFIGURATION_STATE_ATTACHMENT:
                    capture_configuration.decode_configuration_state(attachment.data)
                else:
                    capture_configuration.decode_device_capabilities(attachment.data)
            except (
                capture_configuration.ConfigurationError,
                ValueError,
                TypeError,
            ) as error:
                raise ValueError(
                    f"MCAP {label} provenance attachment is malformed"
                ) from error
            return SnapshotEvidence(status, digest, reason, attachment.data)
        if digest != "unavailable":
            raise ValueError(f"MCAP {label} unavailable provenance is inconsistent")
        if attachment is not None:
            raise ValueError(f"MCAP {label} unavailable provenance has an attachment")
        return SnapshotEvidence(status, None, reason, None)

    configuration_state = validate_snapshot(
        "configuration state",
        "configuration_state_status",
        "configuration_state_sha256",
        "configuration_state_missing_reason",
        CONFIGURATION_STATE_ATTACHMENT,
    )
    device_capabilities = validate_snapshot(
        "device capabilities",
        "device_capabilities_status",
        "device_capabilities_sha256",
        "device_capabilities_missing_reason",
        DEVICE_CAPABILITIES_ATTACHMENT,
    )
    acknowledged_status = values["configuration_acknowledged_application_status"]
    if acknowledged_status not in {"available", "unavailable"}:
        raise ValueError(
            "MCAP acknowledged-application provenance has an invalid status"
        )
    if (
        configuration_state.status == "unavailable"
        and acknowledged_status != "unavailable"
    ):
        raise ValueError(
            "MCAP acknowledged-application provenance lacks configuration state"
        )
    return RecordingProvenance(
        configuration_state,
        device_capabilities,
        acknowledged_status,
        tuple(sorted(values.items())),
        declaration,
    )


def _verify_footer(stream, file_size: int) -> None:
    if file_size < FOOTER_SIZE + 2 * MAGIC_SIZE:
        raise ValueError("MCAP file is too short to be finalized")
    stream.seek(0)
    if stream.read(MAGIC_SIZE) != MCAP_MAGIC:
        raise ValueError("invalid MCAP file magic")
    stream.seek(-MAGIC_SIZE, 2)
    if stream.read(MAGIC_SIZE) != MCAP_MAGIC:
        raise ValueError("MCAP is missing its final magic")
    footer_offset = file_size - FOOTER_SIZE - MAGIC_SIZE
    stream.seek(footer_offset)
    footer = next(
        StreamReader(
            stream, skip_magic=True, record_size_limit=MAX_RECORD_BYTES
        ).records,
        None,
    )
    if not isinstance(footer, Footer):
        raise ValueError("MCAP does not end with a footer")
    if footer.summary_start <= 0 or footer.summary_start >= footer_offset:
        raise ValueError("MCAP does not contain a finalized summary")
    summary_size = footer_offset - footer.summary_start
    if summary_size > MAX_SUMMARY_BYTES:
        raise ValueError("MCAP summary exceeds the bounded replay limit")
    if (
        footer.summary_offset_start
        and not footer.summary_start <= footer.summary_offset_start <= footer_offset
    ):
        raise ValueError("MCAP summary offsets are invalid")
    stream.seek(footer.summary_start)
    remaining = summary_size
    checksum = 0
    while remaining:
        block = stream.read(min(1024 * 1024, remaining))
        if not block:
            raise ValueError("MCAP summary is truncated")
        checksum = zlib.crc32(block, checksum)
        remaining -= len(block)
    footer_prefix = struct.pack(
        "<BQQQ",
        int(Opcode.FOOTER),
        FOOTER_SIZE - 9,
        footer.summary_start,
        footer.summary_offset_start,
    )
    checksum = zlib.crc32(footer_prefix, checksum) & 0xFFFFFFFF
    if footer.summary_crc == 0 or checksum != footer.summary_crc:
        raise ValueError("MCAP summary CRC mismatch")


def _verify_attachment_crc(stream, index: object) -> None:
    stream.seek(index.offset)
    header = stream.read(9)
    if len(header) != 9 or header[0] != int(Opcode.ATTACHMENT):
        raise ValueError("MCAP attachment index points to an invalid record")
    record_size = struct.unpack_from("<Q", header, 1)[0]
    if record_size < 4 or record_size > MAX_RECORD_BYTES:
        raise ValueError("MCAP attachment exceeds the bounded record limit")
    remaining = record_size - 4
    checksum = 0
    while remaining:
        block = stream.read(min(64 * 1024, remaining))
        if not block:
            raise ValueError("MCAP attachment is truncated")
        checksum = zlib.crc32(block, checksum)
        remaining -= len(block)
    expected_crc = stream.read(4)
    if len(expected_crc) != 4:
        raise ValueError("MCAP attachment is truncated")
    if struct.unpack("<I", expected_crc)[0] != checksum & 0xFFFFFFFF:
        raise ValueError("MCAP attachment CRC mismatch")


def _read_indexed_text(
    stream, record_end: int, name: str, limit: int
) -> tuple[str, int]:
    length_bytes = stream.read(4)
    if len(length_bytes) != 4:
        raise ValueError(f"MCAP {name} is truncated")
    text_size = struct.unpack("<I", length_bytes)[0]
    if text_size > limit or stream.tell() + text_size > record_end:
        raise ValueError(f"MCAP {name} exceeds its bounded record limit")
    encoded = stream.read(text_size)
    if len(encoded) != text_size:
        raise ValueError(f"MCAP {name} is truncated")
    return _decode_text(encoded, name, limit), text_size


def _validate_metadata_records(stream, indexes: list[object]) -> None:
    if len(indexes) > MAX_METADATA_RECORDS:
        raise ValueError("MCAP has too many metadata records")
    total_bytes = 0
    for index in indexes:
        stream.seek(index.offset)
        header = stream.read(9)
        if len(header) != 9 or header[0] != int(Opcode.METADATA):
            raise ValueError("MCAP metadata index points to an invalid record")
        record_size = struct.unpack_from("<Q", header, 1)[0]
        if (
            record_size < 8
            or record_size > MAX_METADATA_BYTES + 8 + 8 * MAX_METADATA_FIELDS
        ):
            raise ValueError("MCAP metadata exceeds the bounded replay limit")
        record_end = stream.tell() + record_size
        _name, name_size = _read_indexed_text(
            stream, record_end, "metadata name", MAX_FLATBUFFER_TEXT
        )
        metadata_length = stream.read(4)
        if len(metadata_length) != 4:
            raise ValueError("MCAP metadata is truncated")
        metadata_end = stream.tell() + struct.unpack("<I", metadata_length)[0]
        if metadata_end != record_end:
            raise ValueError("MCAP metadata record length is inconsistent")
        record_bytes = name_size
        field_count = 0
        while stream.tell() < metadata_end:
            field_count += 1
            if field_count > MAX_METADATA_FIELDS:
                raise ValueError("MCAP has too many metadata fields")
            _key, key_size = _read_indexed_text(
                stream, metadata_end, "metadata key", MAX_METADATA_TEXT
            )
            _value, value_size = _read_indexed_text(
                stream, metadata_end, "metadata value", MAX_METADATA_TEXT
            )
            record_bytes += key_size + value_size
            if total_bytes + record_bytes > MAX_METADATA_BYTES:
                raise ValueError("MCAP metadata exceeds the bounded replay limit")
        if stream.tell() != metadata_end:
            raise ValueError("MCAP metadata record length is inconsistent")
        total_bytes += record_bytes


def _validate_attachment_records(stream, indexes: list[object]) -> None:
    if len(indexes) > MAX_ATTACHMENTS:
        raise ValueError("MCAP has too many attachments")
    total_bytes = 0
    for index in indexes:
        stream.seek(index.offset)
        header = stream.read(9)
        if len(header) != 9 or header[0] != int(Opcode.ATTACHMENT):
            raise ValueError("MCAP attachment index points to an invalid record")
        record_size = struct.unpack_from("<Q", header, 1)[0]
        if record_size < 36 or record_size > MAX_RECORD_BYTES:
            raise ValueError("MCAP attachment exceeds the bounded record limit")
        record_end = stream.tell() + record_size
        if len(stream.read(16)) != 16:
            raise ValueError("MCAP attachment is truncated")
        _name, _name_size = _read_indexed_text(
            stream, record_end, "attachment name", MAX_FLATBUFFER_TEXT
        )
        _media_type, _media_type_size = _read_indexed_text(
            stream, record_end, "attachment media type", MAX_FLATBUFFER_TEXT
        )
        data_length = stream.read(8)
        if len(data_length) != 8:
            raise ValueError("MCAP attachment is truncated")
        data_size = struct.unpack("<Q", data_length)[0]
        if (
            data_size > MAX_PACKET_BYTES
            or data_size != index.data_size
            or stream.tell() + data_size + 4 != record_end
        ):
            raise ValueError("MCAP attachment exceeds the bounded record limit")
        total_bytes += data_size
        if total_bytes > MAX_ATTACHMENT_BYTES:
            raise ValueError("MCAP attachments exceed the bounded replay limit")
        stream.seek(data_size, 1)
        if len(stream.read(4)) != 4:
            raise ValueError("MCAP attachment is truncated")


def _flatbuffer_payload(data: bytes, expected_type: int):
    if len(data) < 12 or len(data) > MAX_PACKET_BYTES:
        raise ValueError("MCAP FlatBuffer attachment is outside the packet bounds")
    if struct.unpack_from("<I", data)[0] != len(data) - 4:
        raise ValueError("MCAP FlatBuffer attachment length mismatch")
    if not FbEnvelope.Envelope.EnvelopeBufferHasIdentifier(data, 0, size_prefixed=True):
        raise ValueError("MCAP FlatBuffer attachment has an invalid identifier")
    envelope = FbEnvelope.Envelope.GetRootAs(data, 4)
    if envelope.Version() != VERSION or envelope.PayloadType() != expected_type:
        raise ValueError("MCAP FlatBuffer attachment has an incompatible payload")
    payload = envelope.Payload()
    if payload is None:
        raise ValueError("MCAP FlatBuffer attachment has no payload")
    return payload


def _device_info(data: bytes, bench: dict[str, str]) -> DeviceInfo:
    payload = _flatbuffer_payload(data, FbPayload.Payload.SessionReady)
    ready = FbSessionReady.SessionReady()
    ready.Init(payload.Bytes, payload.Pos)
    device = ready.Device()
    if device is None:
        raise ValueError("MCAP device attachment is missing its device")
    source = int(ready.Source())
    if source not in (FbSource.Source.Camera, FbSource.Source.Synthetic):
        raise ValueError("MCAP recording source is incompatible with replay")
    name = _decode_text(device.Name(), "device name")
    serial = _decode_text(device.Serial(), "device serial")
    device_error = _decode_text(device.Error(), "device error")
    width = int(device.Width())
    height = int(device.Height())
    if device_error:
        raise ValueError(f"MCAP device attachment reports an error: {device_error}")
    if not name or not 1 <= width <= 65535 or not 1 <= height <= 65535:
        raise ValueError("MCAP device attachment has invalid geometry or identity")
    source_kind = "synthetic" if source == FbSource.Source.Synthetic else "camera"
    if bench.get("source_kind") != source_kind:
        raise ValueError("MCAP source metadata disagrees with its device attachment")
    if (
        _metadata_integer(bench, "sensor_width", 65535) != width
        or _metadata_integer(bench, "sensor_height", 65535) != height
    ):
        raise ValueError("MCAP device geometry disagrees with recording metadata")
    if bench.get("schema_version") != "1":
        raise ValueError("MCAP recording schema version is incompatible")
    if (
        bench.get("sensor_time_unit") != "microseconds"
        or bench.get("sensor_time_domain") != "sensor_clock"
    ):
        raise ValueError(
            "MCAP sensor timestamps are not in the supported sensor-clock unit"
        )
    return DeviceInfo(name, serial, width, height)


def _validate_finalization(
    attachments: dict[str, Attachment], run_stats: dict[str, str]
) -> tuple[int, int]:
    if "device.pcapmsg" not in attachments or "completion.pcapmsg" not in attachments:
        raise ValueError("MCAP is missing its device or completion attachment")
    device_attachment = attachments["device.pcapmsg"]
    completion_attachment = attachments["completion.pcapmsg"]
    if (
        device_attachment.media_type != "application/x-flatbuffers"
        or completion_attachment.media_type != "application/x-flatbuffers"
    ):
        raise ValueError("MCAP finalization attachments have an incompatible encoding")
    expected_events = _metadata_integer(run_stats, "events_total")
    expected_triggers = _metadata_integer(run_stats, "triggers_total")
    width = _metadata_integer(run_stats, "sensor_width", 65535)
    height = _metadata_integer(run_stats, "sensor_height", 65535)
    if (
        width < 1
        or height < 1
        or _metadata_integer(run_stats, "rate_window_us") != capture_data.RATE_WINDOW_US
    ):
        raise ValueError("MCAP run statistics are incompatible")
    payload = _flatbuffer_payload(
        completion_attachment.data, FbPayload.Payload.SessionFinished
    )
    finished = FbSessionFinished.SessionFinished()
    finished.Init(payload.Bytes, payload.Pos)
    error = _decode_text(finished.Error(), "completion error")
    elapsed = float(finished.ElapsedSeconds())
    if error or not math.isfinite(elapsed) or elapsed < 0:
        raise ValueError("MCAP completion attachment reports an incomplete recording")
    if int(finished.TotalEvents()) != expected_events:
        raise ValueError("MCAP completion and run statistics disagree on event count")
    return expected_events, expected_triggers


def _schema_signature(schema: Schema) -> tuple[int, str, str, bytes]:
    return schema.id, schema.name, schema.encoding, schema.data


def _channel_signature(channel: Channel) -> tuple[int, int, str, str, dict[str, str]]:
    return (
        channel.id,
        channel.schema_id,
        channel.topic,
        channel.message_encoding,
        channel.metadata,
    )


def _validate_schema(summary: object) -> tuple[dict[int, Schema], dict[int, Channel]]:
    schemas: dict[int, Schema] = summary.schemas
    channels: dict[int, Channel] = summary.channels
    if len(schemas) != len(capture_data.CHANNELS) or len(channels) != len(
        capture_data.CHANNELS
    ):
        raise ValueError("MCAP has a missing or unexpected channel schema")
    topics: set[str] = set()
    schema_names: set[str] = set()
    for channel in channels.values():
        if channel.topic not in CHANNEL_LAYOUTS or channel.topic in topics:
            raise ValueError("MCAP has a duplicate or unsupported channel")
        topics.add(channel.topic)
        schema_name, schema_encoding, schema_data, message_encoding = CHANNEL_LAYOUTS[
            channel.topic
        ]
        schema = schemas.get(channel.schema_id)
        if schema is None or channel.schema_id == 0:
            raise ValueError(f"MCAP channel {channel.topic} is missing its schema")
        if _schema_signature(schema)[1:] != (schema_name, schema_encoding, schema_data):
            raise ValueError(f"MCAP channel {channel.topic} has an incompatible schema")
        if channel.message_encoding != message_encoding:
            raise ValueError(
                f"MCAP channel {channel.topic} has an incompatible message encoding"
            )
        schema_names.add(schema.name)
    if topics != set(CHANNEL_LAYOUTS) or len(schema_names) != len(schemas):
        raise ValueError("MCAP channel schema set is incomplete or ambiguous")
    return schemas, channels


def _inspect(
    path: Path,
) -> tuple[object, DeviceInfo, int, int, RecordingProvenance]:
    file_size = path.stat().st_size
    with path.open("rb") as stream:
        _verify_footer(stream, file_size)
        stream.seek(0)
        reader = SeekingReader(
            stream, validate_crcs=True, record_size_limit=MAX_RECORD_BYTES
        )
        summary = reader.get_summary()
        if summary is None:
            raise ValueError("MCAP has no summary and is not finalized")
        _validate_schema(summary)
        metadata_indexes = summary.metadata_indexes
        _validate_metadata_records(stream, metadata_indexes)
        metadata = _metadata_map(reader.iter_metadata())
        indexes = summary.attachment_indexes
        _validate_attachment_records(stream, indexes)
        indexed_attachment_bytes = 0
        for index in indexes:
            indexed_attachment_bytes += index.data_size
            if indexed_attachment_bytes > MAX_ATTACHMENT_BYTES:
                raise ValueError("MCAP attachments exceed the bounded replay limit")
        attachments: dict[str, Attachment] = {}
        retained_attachment_bytes = 0
        for index, attachment in zip(indexes, reader.iter_attachments(), strict=True):
            name = _decode_text(attachment.name, "attachment name")
            data_size = len(attachment.data)
            if (
                not name
                or name in attachments
                or data_size > MAX_PACKET_BYTES
                or data_size != index.data_size
                or retained_attachment_bytes + data_size > MAX_ATTACHMENT_BYTES
            ):
                raise ValueError("MCAP has a duplicate or oversized attachment")
            _verify_attachment_crc(stream, index)
            attachments[name] = attachment
            retained_attachment_bytes += data_size
    bench = metadata["bench"]
    run_stats = metadata["run_stats"]
    expected_events, expected_triggers = _validate_finalization(attachments, run_stats)
    if _metadata_integer(run_stats, "sensor_width", 65535) != _metadata_integer(
        bench, "sensor_width", 65535
    ):
        raise ValueError("MCAP run statistics and bench metadata disagree on width")
    if _metadata_integer(run_stats, "sensor_height", 65535) != _metadata_integer(
        bench, "sensor_height", 65535
    ):
        raise ValueError("MCAP run statistics and bench metadata disagree on height")
    device = _device_info(attachments["device.pcapmsg"].data, bench)
    if device.width != _metadata_integer(
        run_stats, "sensor_width", 65535
    ) or device.height != _metadata_integer(run_stats, "sensor_height", 65535):
        raise ValueError("MCAP device geometry disagrees with run statistics")
    provenance = _validate_recording_provenance(metadata, attachments)
    return summary, device, expected_events, expected_triggers, provenance


def _decompress_zstd_chunk(chunk: Chunk) -> bytes:
    if (
        len(chunk.data) > MAX_CHUNK_BYTES
        or chunk.uncompressed_size < 0
        or chunk.uncompressed_size > MAX_CHUNK_BYTES
    ):
        raise ValueError("MCAP zstd chunk exceeds the bounded replay limit")
    try:
        frame_parameters = zstandard.get_frame_parameters(chunk.data)
    except zstandard.ZstdError as error:
        raise ValueError("MCAP zstd chunk has an invalid frame header") from error
    if frame_parameters.dict_id:
        raise ValueError("MCAP zstd chunk requires an unsupported dictionary")
    if frame_parameters.window_size > MAX_CHUNK_BYTES:
        raise ValueError("MCAP zstd chunk exceeds the bounded window limit")
    frame_content_size = frame_parameters.content_size
    if frame_content_size == zstandard.CONTENTSIZE_ERROR:
        raise ValueError("MCAP zstd chunk has an invalid content size")
    if frame_content_size != zstandard.CONTENTSIZE_UNKNOWN:
        if frame_content_size > MAX_CHUNK_BYTES:
            raise ValueError("MCAP zstd chunk exceeds the bounded replay limit")
        if frame_content_size > chunk.uncompressed_size:
            raise ValueError("MCAP zstd chunk exceeds its declared uncompressed size")
    try:
        decoded = zstandard.ZstdDecompressor(
            max_window_size=MAX_CHUNK_BYTES
        ).decompress(
            chunk.data,
            max_output_size=chunk.uncompressed_size + 1,
            allow_extra_data=False,
        )
    except zstandard.ZstdError as error:
        raise ValueError("MCAP zstd chunk is incomplete or invalid") from error
    if len(decoded) > chunk.uncompressed_size:
        raise ValueError("MCAP zstd chunk exceeds its declared uncompressed size")
    if len(decoded) != chunk.uncompressed_size:
        raise ValueError("MCAP zstd chunk size does not match its declaration")
    return decoded


def _expanded_records(stream) -> Iterator[object]:
    reader = StreamReader(
        stream, emit_chunks=True, validate_crcs=True, record_size_limit=MAX_RECORD_BYTES
    )
    for record in reader.records:
        if not isinstance(record, Chunk):
            yield record
            continue
        if record.uncompressed_size < 0 or record.uncompressed_size > MAX_CHUNK_BYTES:
            raise ValueError("MCAP chunk exceeds the bounded replay limit")
        if record.compression == "":
            if (
                len(record.data) > MAX_CHUNK_BYTES
                or len(record.data) != record.uncompressed_size
            ):
                raise ValueError(
                    "MCAP uncompressed chunk size does not match its declaration"
                )
            expanded = record
        elif record.compression == "zstd":
            expanded = replace(
                record, compression="", data=_decompress_zstd_chunk(record)
            )
        else:
            raise ValueError(
                f"unsupported MCAP chunk compression: {record.compression!r}"
            )
        yield from breakup_chunk(expanded, validate_crc=True)


def _decode_event(data: bytes, width: int, height: int) -> EventBatch:
    max_length = 16 + capture_data.MAX_BATCH_EVENTS * capture_data.EVENT_DTYPE.itemsize
    if len(data) < 16 or len(data) > max_length or data[:4] != b"EVB1":
        raise ValueError("MCAP event message has an invalid EVB1 encoding or size")
    count, start = struct.unpack_from("<IQ", data, 4)
    if (
        count > capture_data.MAX_BATCH_EVENTS
        or len(data) != 16 + count * capture_data.EVENT_DTYPE.itemsize
    ):
        raise ValueError("MCAP event message exceeds its batch or length bounds")
    records = np.frombuffer(data, dtype=capture_data.EVENT_DTYPE, offset=16)
    if count == 0 and start != 0:
        raise ValueError("empty MCAP event message has a nonzero timestamp")
    if count and int(records["dt_us"][-1]) > UINT64_MAX - start:
        raise ValueError("MCAP event timestamp overflows uint64")
    batch = EventBatch(*capture_data.unpack_event_batch(data))
    if batch.count and (np.any(batch.x >= width) or np.any(batch.y >= height)):
        raise ValueError("MCAP event coordinates exceed the attached device geometry")
    return batch


def _decode_trigger(data: bytes) -> TriggerBatch:
    max_length = 8 + capture_data.MAX_BATCH_EVENTS * capture_data.TRIGGER_DTYPE.itemsize
    if len(data) < 8 or len(data) > max_length or data[:4] != b"TRG1":
        raise ValueError("MCAP trigger message has an invalid TRG1 encoding or size")
    count = struct.unpack_from("<I", data, 4)[0]
    if (
        count > capture_data.MAX_BATCH_EVENTS
        or len(data) != 8 + count * capture_data.TRIGGER_DTYPE.itemsize
    ):
        raise ValueError("MCAP trigger message exceeds its batch or length bounds")
    return TriggerBatch(*capture_data.unpack_trigger_batch(data))


def _validate_derived_message(topic: str, data: bytes, width: int, height: int) -> None:
    if topic == "/dsp/rates":
        if len(data) < 8 or data[:4] != b"RTE1":
            raise ValueError("MCAP rate message has an invalid RTE1 encoding")
        count = struct.unpack_from("<I", data, 4)[0]
        if (
            count > capture_data.MAX_BATCH_EVENTS
            or len(data) != 8 + count * capture_data.RATE_DTYPE.itemsize
        ):
            raise ValueError("MCAP rate message exceeds its batch or length bounds")
        records = np.frombuffer(data, dtype=capture_data.RATE_DTYPE, offset=8)
        for field in ("total", "on", "off", "trigger"):
            values = records[field]
            if not np.isfinite(values).all() or np.any(values < 0):
                raise ValueError("MCAP rate message contains invalid rates")
        return
    if topic == "/dsp/frames":
        if len(data) < 16 or data[:4] != b"FRM1":
            raise ValueError("MCAP frame message has an invalid FRM1 encoding")
        _timestamp, frame_width, frame_height = struct.unpack_from("<QHH", data, 4)
        if not 1 <= frame_width <= min(
            width, MAX_FRAME_EDGE
        ) or not 1 <= frame_height <= min(height, MAX_FRAME_EDGE):
            raise ValueError("MCAP frame geometry exceeds the attached device bounds")
        frame_bytes = frame_width * frame_height * 3
        if frame_bytes > MAX_FRAME_BYTES or len(data) != 16 + frame_bytes:
            raise ValueError("MCAP frame payload exceeds its length bounds")
        return
    raise ValueError(f"MCAP contains unsupported channel {topic}")


def _slice_triggers(batch: TriggerBatch, start: int, stop: int) -> TriggerBatch:
    return TriggerBatch(
        batch.t[start:stop], batch.ids[start:stop], batch.rising[start:stop]
    )


def _packet_iterator(
    path: Path,
    summary: object,
    device: DeviceInfo,
    expected_events: int,
    expected_triggers: int,
    stop_event: threading.Event,
) -> Iterator[ReplayPacket]:
    schemas, channels = _validate_schema(summary)
    seen_schemas: dict[int, Schema] = {}
    seen_channels: dict[int, Channel] = {}
    message_count = 0
    event_count = 0
    trigger_count = 0
    last_event_timestamp: int | None = None
    last_trigger_timestamp: int | None = None
    previous_sensor_time: int | None = None
    pending_event: EventBatch | None = None
    future_t: np.ndarray | None = None
    future_ids: np.ndarray | None = None
    future_rising: np.ndarray | None = None
    future_count = 0

    def emit(events: EventBatch, triggers: TriggerBatch) -> ReplayPacket | None:
        nonlocal previous_sensor_time
        if stop_event.is_set():
            return None
        sensor_time = max(
            int(events.t[-1]) if events.count else 0,
            int(triggers.t[-1]) if triggers.count else 0,
        )
        if previous_sensor_time is not None:
            if sensor_time < previous_sensor_time:
                raise ValueError(
                    "MCAP event and trigger timestamps regress during replay"
                )
        if stop_event.is_set():
            return None
        previous_sensor_time = sensor_time
        return events, triggers, None

    def flush_pending(next_event_end: int | None = None) -> Iterator[ReplayPacket]:
        nonlocal pending_event, future_count
        if pending_event is not None:
            packet = emit(pending_event, _empty_triggers())
            pending_event = None
            if packet is not None:
                yield packet
        if stop_event.is_set():
            return
        if future_count:
            ready_count = (
                future_count
                if next_event_end is None
                else int(
                    np.searchsorted(
                        future_t[:future_count], next_event_end, side="right"
                    )
                )
            )
            if ready_count:
                packet = emit(
                    _empty_events(),
                    TriggerBatch(
                        future_t[:ready_count].copy(),
                        future_ids[:ready_count].copy(),
                        future_rising[:ready_count].copy(),
                    ),
                )
                if packet is not None:
                    yield packet
                remaining = future_count - ready_count
                if remaining:
                    np.copyto(future_t[:remaining], future_t[ready_count:future_count])
                    np.copyto(
                        future_ids[:remaining], future_ids[ready_count:future_count]
                    )
                    np.copyto(
                        future_rising[:remaining],
                        future_rising[ready_count:future_count],
                    )
                future_count = remaining

    with path.open("rb") as stream:
        for record in _expanded_records(stream):
            if stop_event.is_set():
                return
            if isinstance(record, Schema):
                expected = schemas.get(record.id)
                if expected is None or (
                    record.id,
                    record.name,
                    record.encoding,
                    record.data,
                ) != (expected.id, expected.name, expected.encoding, expected.data):
                    raise ValueError(
                        "MCAP data section schema differs from its summary"
                    )
                seen_schemas[record.id] = record
                continue
            if isinstance(record, Channel):
                expected = channels.get(record.id)
                if expected is None or (
                    record.id,
                    record.schema_id,
                    record.topic,
                    record.message_encoding,
                    record.metadata,
                ) != (
                    expected.id,
                    expected.schema_id,
                    expected.topic,
                    expected.message_encoding,
                    expected.metadata,
                ):
                    raise ValueError(
                        "MCAP data section channel differs from its summary"
                    )
                seen_channels[record.id] = record
                continue
            if not isinstance(record, Message):
                continue
            message_count += 1
            channel = seen_channels.get(record.channel_id)
            if channel is None or channel.schema_id not in seen_schemas:
                raise ValueError("MCAP message references a missing channel or schema")
            if channel.topic == "/events":
                batch = _decode_event(record.data, device.width, device.height)
                if not batch.count:
                    continue
                if (
                    last_event_timestamp is not None
                    and int(batch.t[0]) < last_event_timestamp
                ):
                    raise ValueError("MCAP event timestamps regress across messages")
                last_event_timestamp = int(batch.t[-1])
                event_count += batch.count
                if pending_event is not None or future_count:
                    yield from flush_pending(int(batch.t[-1]))
                    if stop_event.is_set():
                        return
                pending_event = batch
                continue
            if channel.topic == "/triggers":
                batch = _decode_trigger(record.data)
                if not batch.count:
                    continue
                if (
                    last_trigger_timestamp is not None
                    and int(batch.t[0]) < last_trigger_timestamp
                ):
                    raise ValueError("MCAP trigger timestamps regress across messages")
                last_trigger_timestamp = int(batch.t[-1])
                trigger_count += batch.count
                split_at = (
                    0
                    if pending_event is None
                    else int(
                        np.searchsorted(batch.t, int(pending_event.t[-1]), side="right")
                    )
                )
                if split_at:
                    packet = emit(_empty_events(), _slice_triggers(batch, 0, split_at))
                    if packet is None:
                        return
                    yield packet
                remaining = batch.count - split_at
                if remaining:
                    if future_count + remaining > capture_data.MAX_BATCH_EVENTS:
                        raise ValueError(
                            "MCAP trigger interval exceeds the bounded replay buffer"
                        )
                    else:
                        if future_t is None:
                            future_t = np.empty(
                                capture_data.MAX_BATCH_EVENTS, dtype=np.uint64
                            )
                            future_ids = np.empty(
                                capture_data.MAX_BATCH_EVENTS, dtype=np.uint8
                            )
                            future_rising = np.empty(
                                capture_data.MAX_BATCH_EVENTS, dtype=np.bool_
                            )
                        stop = future_count + remaining
                        np.copyto(future_t[future_count:stop], batch.t[split_at:])
                        np.copyto(future_ids[future_count:stop], batch.ids[split_at:])
                        np.copyto(
                            future_rising[future_count:stop], batch.rising[split_at:]
                        )
                        future_count = stop
                continue
            _validate_derived_message(
                channel.topic, record.data, device.width, device.height
            )
    if stop_event.is_set():
        return
    if set(seen_schemas) != set(schemas) or set(seen_channels) != set(channels):
        raise ValueError("MCAP data section is missing a schema or channel declaration")
    statistics = getattr(summary, "statistics", None)
    if statistics is None or message_count != statistics.message_count:
        raise ValueError("MCAP message count does not match its finalized summary")
    if event_count != expected_events or trigger_count != expected_triggers:
        raise ValueError(
            "MCAP event or trigger counts disagree with finalized metadata"
        )
    yield from flush_pending()


def open_replay(
    path: Path,
    *,
    stop_event: threading.Event | None = None,
    speed: float | None = None,
    max_delay_s: float | None = None,
    wait_hook: WaitHook | None = None,
) -> tuple[Iterator[ReplayPacket], DeviceInfo]:
    if not isinstance(path, Path):
        raise TypeError("replay path must be a pathlib.Path")
    if speed is not None or max_delay_s is not None or wait_hook is not None:
        warnings.warn(
            "Replay pacing was removed; speed, max_delay_s, and wait_hook are ignored. "
            "Replay now streams immediately while preserving sensor timestamps.",
            DeprecationWarning,
            stacklevel=2,
        )
    stop = stop_event if stop_event is not None else threading.Event()
    summary, device, expected_events, expected_triggers, provenance = _inspect(path)
    packets = _packet_iterator(
        path,
        summary,
        device,
        expected_events,
        expected_triggers,
        stop,
    )
    return ReplayPacketStream(packets, provenance), device
