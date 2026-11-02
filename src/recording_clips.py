from __future__ import annotations

import dataclasses
import json
import os
import stat
import tempfile
import threading
import time
from collections.abc import Callable, Sequence
from dataclasses import dataclass, fields
from pathlib import Path
from types import ModuleType

import numpy as np
from mcap.reader import make_reader
from mcap.writer import CompressionType, Writer

import capture_data
import capture_replay
import event_filters
from capture_data import EventBatch, RunStatistics, TriggerBatch, mcap_metadata
from capture_protocol import encode_finished

UINT64_MAX = (1 << 64) - 1
UINT64_SPACE = 1 << 64
DEFAULT_MAX_INPUT_BYTES = 64 * 1024**3
DEFAULT_MAX_DECODED_SENSOR_BYTES = 256 * 1024**3
DEFAULT_MAX_OUTPUT_PAYLOAD_BYTES = 64 * 1024**3


class ClipExportCancelled(InterruptedError):
    pass


class ClipExportBudgetExceeded(ValueError):
    pass


@dataclass(frozen=True)
class ClipExportLimits:
    max_input_bytes: int = DEFAULT_MAX_INPUT_BYTES
    max_decoded_sensor_bytes: int = DEFAULT_MAX_DECODED_SENSOR_BYTES
    max_output_payload_bytes: int = DEFAULT_MAX_OUTPUT_PAYLOAD_BYTES

    def __post_init__(self) -> None:
        for field in fields(self):
            value = getattr(self, field.name)
            if isinstance(value, bool) or not isinstance(value, int) or value < 1:
                raise ValueError(f"{field.name} must be a positive integer")


@dataclass(frozen=True)
class ClipInputIdentity:
    path: str
    device: int
    inode: int
    size_bytes: int
    modified_ns: int
    capture_id: str


@dataclass(frozen=True)
class ClipExportProgress:
    input_events: int
    input_triggers: int
    selected_events: int
    selected_triggers: int
    decoded_sensor_bytes: int
    output_payload_bytes: int


@dataclass(frozen=True)
class ClipExportResult:
    input_identity: ClipInputIdentity
    output_path: Path
    start_sensor_time_us: int
    end_sensor_time_us_exclusive: int
    clip_type: str
    events_written: int
    triggers_written: int
    decoded_sensor_bytes: int
    output_payload_bytes: int
    output_file_bytes: int
    applied_filters_json: str


def _boundary(value: object, name: str, maximum: int) -> int:
    if isinstance(value, (bool, np.bool_)) or not isinstance(value, (int, np.integer)):
        raise TypeError(f"{name} must be an integer")
    normalized = int(value)
    if not 0 <= normalized <= maximum:
        raise ValueError(f"{name} is outside the supported sensor-time range")
    return normalized


def _stat_identity(value: os.stat_result) -> tuple[int, int, int, int]:
    return value.st_dev, value.st_ino, value.st_size, value.st_mtime_ns


def _assert_input_unchanged(
    source_path: Path, source_stream, expected: tuple[int, int, int, int]
) -> None:
    if (
        _stat_identity(os.fstat(source_stream.fileno())) != expected
        or _stat_identity(source_path.stat()) != expected
    ):
        raise OSError("MCAP input identity changed during clip export")


def _resolve_paths(input_path: Path, output_path: Path) -> tuple[Path, Path]:
    if not isinstance(input_path, Path) or not isinstance(output_path, Path):
        raise TypeError("input_path and output_path must be pathlib.Path values")
    source_path = input_path.expanduser().resolve(strict=True)
    if not source_path.is_file():
        raise ValueError("MCAP input must be a regular file")
    if not output_path.name:
        raise ValueError("output_path must name a file")
    output_parent = output_path.expanduser().parent.resolve(strict=True)
    if not output_parent.is_dir():
        raise ValueError("output parent must be an existing directory")
    destination = output_parent / output_path.name
    if source_path == destination.resolve(strict=False):
        raise ValueError("input and output paths must differ")
    if destination.exists() or destination.is_symlink():
        if destination.exists() and os.path.samefile(source_path, destination):
            raise ValueError("input and output paths must differ")
        raise FileExistsError(destination)
    return source_path, destination


def _source_records(
    source_path: Path,
) -> tuple[list[tuple[str, dict[str, str]]], tuple[object, ...]]:
    with source_path.open("rb") as source_stream:
        reader = make_reader(source_stream, validate_crcs=True)
        metadata_records = [
            (record.name, dict(record.metadata)) for record in reader.iter_metadata()
        ]
        attachments = tuple(reader.iter_attachments())
    return metadata_records, attachments


def _validate_metadata_records(
    metadata_records: Sequence[tuple[str, dict[str, str]]],
) -> None:
    if len(metadata_records) > capture_replay.MAX_METADATA_RECORDS:
        raise ValueError("clip metadata exceeds the replay record limit")
    names: set[str] = set()
    total_bytes = 0
    for name, values in metadata_records:
        if not isinstance(name, str) or not name or name in names:
            raise ValueError("clip metadata has an empty or duplicate record name")
        names.add(name)
        if len(values) > capture_replay.MAX_METADATA_FIELDS:
            raise ValueError("clip metadata exceeds the replay field limit")
        encoded_name = name.encode("utf-8")
        if len(encoded_name) > capture_replay.MAX_FLATBUFFER_TEXT:
            raise ValueError("clip metadata record name exceeds the replay text limit")
        total_bytes += len(encoded_name)
        for key, value in values.items():
            encoded_key = key.encode("utf-8")
            encoded_value = value.encode("utf-8")
            if (
                len(encoded_key) > capture_replay.MAX_METADATA_TEXT
                or len(encoded_value) > capture_replay.MAX_METADATA_TEXT
            ):
                raise ValueError("clip metadata field exceeds the replay text limit")
            total_bytes += len(encoded_key) + len(encoded_value)
            if total_bytes > capture_replay.MAX_METADATA_BYTES:
                raise ValueError("clip metadata exceeds the replay byte limit")


def _metadata_with_provenance(
    source_records: Sequence[tuple[str, dict[str, str]]],
    provenance: dict[str, str],
    width: int,
    height: int,
) -> list[tuple[str, dict[str, str]]]:
    names = [name for name, _values in source_records]
    if (
        len(names) != len(set(names))
        or "bench" not in names
        or "run_stats" not in names
    ):
        raise ValueError("MCAP metadata is missing required unique recording records")
    preserved = [
        (name, dict(values)) for name, values in source_records if name != "run_stats"
    ]
    if len(preserved) + 2 <= capture_replay.MAX_METADATA_RECORDS:
        provenance_name = "clip_provenance"
        suffix = 2
        while provenance_name in names:
            provenance_name = f"clip_provenance_{suffix}"
            suffix += 1
        preserved.append((provenance_name, provenance))
    else:
        bench_index = next(
            index for index, item in enumerate(preserved) if item[0] == "bench"
        )
        bench_name, bench_values = preserved[bench_index]
        merged = dict(bench_values)
        clip_fields = {f"clip_{key}": value for key, value in provenance.items()}
        if any(key in merged for key in clip_fields):
            raise ValueError("no bounded metadata space remains for clip provenance")
        merged.update(clip_fields)
        if len(merged) > capture_replay.MAX_METADATA_FIELDS:
            raise ValueError("no bounded metadata fields remain for clip provenance")
        preserved[bench_index] = (bench_name, merged)
    run_stats_template = mcap_metadata(
        RunStatistics(
            0,
            0,
            width,
            height,
            capture_data.RATE_WINDOW_US,
            derived_rate_error="derived_channels_omitted_for_clip",
        )
    )
    _validate_metadata_records([*preserved, ("run_stats", run_stats_template)])
    return preserved


def _filter_configuration(
    filter_api: ModuleType | None,
    filter_specs: Sequence[object],
    width: int,
    height: int,
) -> tuple[object | None, str, str]:
    if isinstance(filter_specs, (str, bytes)) or not isinstance(filter_specs, Sequence):
        raise TypeError("filter_specs must be a finite sequence")
    specs = tuple(filter_specs)
    if filter_api is None:
        if specs:
            raise ValueError("filtered exports require the tested event filter API")
        return None, "original_unfiltered", "[]"
    if not isinstance(filter_api, ModuleType):
        raise TypeError("filter_api must be the tested event_filters module")
    if filter_api is not event_filters:
        raise ValueError("filtered exports require the imported event_filters API")
    if not specs:
        raise ValueError("filtered exports require at least one explicit filter")
    geometry_type = getattr(filter_api, "SensorGeometry", None)
    pipeline_type = getattr(filter_api, "EventFilterPipeline", None)
    if (
        not isinstance(geometry_type, type)
        or geometry_type is not event_filters.SensorGeometry
        or not isinstance(pipeline_type, type)
        or pipeline_type is not event_filters.EventFilterPipeline
    ):
        raise TypeError("event_filters module is missing its tested pipeline API")
    supported_filter_types = (
        event_filters.TemporalRangeFilter,
        event_filters.SpatialROIFilter,
        event_filters.PolarityFilter,
        event_filters.PerPixelRefractoryFilter,
        event_filters.SpatiotemporalNeighborFilter,
    )
    descriptors = []
    for spec in specs:
        if type(spec) not in supported_filter_types or not dataclasses.is_dataclass(
            spec
        ):
            raise TypeError(
                "filter_specs must be tested event_filters dataclass values"
            )
        descriptors.append(
            {"name": type(spec).__name__, "parameters": dataclasses.asdict(spec)}
        )
    applied_filters_json = json.dumps(
        descriptors, ensure_ascii=False, sort_keys=True, separators=(",", ":")
    )
    if len(applied_filters_json.encode("utf-8")) > capture_replay.MAX_METADATA_TEXT:
        raise ValueError("applied filter metadata exceeds the replay text limit")
    geometry = geometry_type(width, height)
    pipeline = pipeline_type(geometry, specs)
    return pipeline, "derived_filtered", applied_filters_json


def _clip_provenance(
    identity: ClipInputIdentity,
    start_sensor_time_us: int,
    end_sensor_time_us_exclusive: int,
    clip_type: str,
    applied_filters_json: str,
) -> dict[str, str]:
    return {
        "clip_type": clip_type,
        "selection_start_sensor_time_us": str(start_sensor_time_us),
        "selection_end_sensor_time_us_exclusive": str(end_sensor_time_us_exclusive),
        "selection_semantics": "start_inclusive_end_exclusive",
        "input_path": identity.path,
        "input_device": str(identity.device),
        "input_inode": str(identity.inode),
        "input_size_bytes": str(identity.size_bytes),
        "input_mtime_ns": str(identity.modified_ns),
        "source_capture_id": identity.capture_id,
        "input_identity_method": "resolved_path+st_dev+st_ino+st_size+st_mtime_ns; no content hash",
        "applied_filters_json": applied_filters_json,
        "derived_channels_policy": "rates_and_frames_omitted_not_copied",
        "sensor_timestamp_policy": "absolute_sensor_clock_microseconds_preserved",
        "mcap_log_time_policy": "regenerated_wall_clock_nanoseconds",
    }


def _slice_bounds(
    timestamps: np.ndarray, start_sensor_time_us: int, end_sensor_time_us_exclusive: int
) -> tuple[int, int]:
    first = int(
        np.searchsorted(timestamps, np.uint64(start_sensor_time_us), side="left")
    )
    last = (
        len(timestamps)
        if end_sensor_time_us_exclusive == UINT64_SPACE
        else int(
            np.searchsorted(
                timestamps, np.uint64(end_sensor_time_us_exclusive), side="left"
            )
        )
    )
    return first, last


def _clip_events(
    events: EventBatch, start_sensor_time_us: int, end_sensor_time_us_exclusive: int
) -> EventBatch | None:
    first, last = _slice_bounds(
        events.t, start_sensor_time_us, end_sensor_time_us_exclusive
    )
    if first == last:
        return None
    return EventBatch(
        events.t[first:last],
        events.x[first:last],
        events.y[first:last],
        events.on[first:last],
    )


def _clip_triggers(
    triggers: TriggerBatch,
    start_sensor_time_us: int,
    end_sensor_time_us_exclusive: int,
) -> TriggerBatch | None:
    first, last = _slice_bounds(
        triggers.t, start_sensor_time_us, end_sensor_time_us_exclusive
    )
    if first == last:
        return None
    return TriggerBatch(
        triggers.t[first:last], triggers.ids[first:last], triggers.rising[first:last]
    )


def _decoded_sensor_bytes(events: EventBatch, triggers: TriggerBatch) -> int:
    return sum(
        array.nbytes
        for array in (
            events.t,
            events.x,
            events.y,
            events.on,
            triggers.t,
            triggers.ids,
            triggers.rising,
        )
    )


def _write_payload(
    writer: Writer,
    channel_id: int,
    sequence: int,
    payload: bytes,
    output_payload_bytes: int,
    limits: ClipExportLimits,
) -> tuple[int, int]:
    if len(payload) > capture_data.MAX_PARTITIONED_MCAP_MESSAGE_PAYLOAD_BYTES:
        raise ClipExportBudgetExceeded("MCAP message exceeds its payload budget")
    if output_payload_bytes + len(payload) > limits.max_output_payload_bytes:
        raise ClipExportBudgetExceeded("clip exceeds its output payload budget")
    if sequence > 0xFFFFFFFF:
        raise ClipExportBudgetExceeded("clip exceeds the MCAP message sequence range")
    log_time = time.time_ns()
    writer.add_message(channel_id, log_time, payload, log_time, sequence=sequence)
    return sequence + 1, output_payload_bytes + len(payload)


def _sync_directory(directory: Path) -> None:
    directory_fd = os.open(directory, os.O_RDONLY)
    try:
        os.fsync(directory_fd)
    finally:
        os.close(directory_fd)


def _remove_owned_temporary(
    temporary_path: Path | None,
    temporary_identity: tuple[int, int] | None,
) -> None:
    if temporary_path is None or temporary_identity is None:
        return
    try:
        current = temporary_path.stat(follow_symlinks=False)
    except FileNotFoundError:
        return
    if (current.st_dev, current.st_ino) == temporary_identity:
        temporary_path.unlink()


def export_mcap_clip(
    input_path: Path,
    start_sensor_time_us: int,
    end_sensor_time_us_exclusive: int,
    output_path: Path,
    *,
    cancel_event: threading.Event | None = None,
    limits: ClipExportLimits = ClipExportLimits(),
    filter_api: ModuleType | None = None,
    filter_specs: Sequence[object] = (),
    source_generation: int = 0,
    on_progress: Callable[[ClipExportProgress], None] | None = None,
) -> ClipExportResult:
    start = _boundary(start_sensor_time_us, "start_sensor_time_us", UINT64_MAX)
    end = _boundary(
        end_sensor_time_us_exclusive, "end_sensor_time_us_exclusive", UINT64_SPACE
    )
    if end <= start:
        raise ValueError("end_sensor_time_us_exclusive must be greater than start")
    if not isinstance(limits, ClipExportLimits):
        raise TypeError("limits must be a ClipExportLimits value")
    if cancel_event is not None and not isinstance(cancel_event, threading.Event):
        raise TypeError("cancel_event must be a threading.Event")
    if on_progress is not None and not callable(on_progress):
        raise TypeError("on_progress must be callable")
    source_generation = _boundary(source_generation, "source_generation", UINT64_MAX)
    source_path, destination = _resolve_paths(input_path, output_path)
    cancellation = cancel_event if cancel_event is not None else threading.Event()
    if cancellation.is_set():
        raise ClipExportCancelled("clip export was cancelled before reading")

    temporary_path: Path | None = None
    temporary_identity: tuple[int, int] | None = None
    with source_path.open("rb") as source_stream:
        initial_stat = os.fstat(source_stream.fileno())
        if not stat.S_ISREG(initial_stat.st_mode):
            raise ValueError("MCAP input must be a regular file")
        initial_identity = _stat_identity(initial_stat)
        if initial_stat.st_size > limits.max_input_bytes:
            raise ClipExportBudgetExceeded("MCAP input exceeds its byte budget")
        _assert_input_unchanged(source_path, source_stream, initial_identity)
        replay_packets, device = capture_replay.open_replay(
            source_path, stop_event=cancellation
        )
        source_metadata, source_attachments = _source_records(source_path)
        _assert_input_unchanged(source_path, source_stream, initial_identity)
        if cancellation.is_set():
            raise ClipExportCancelled("clip export was cancelled before writing")
        metadata_by_name = {name: values for name, values in source_metadata}
        bench = metadata_by_name.get("bench")
        if bench is None:
            raise ValueError("MCAP input has no bench metadata")
        input_identity = ClipInputIdentity(
            str(source_path),
            initial_identity[0],
            initial_identity[1],
            initial_identity[2],
            initial_identity[3],
            bench.get("capture_id", ""),
        )
        filter_pipeline, clip_type, applied_filters_json = _filter_configuration(
            filter_api, filter_specs, device.width, device.height
        )
        provenance = _clip_provenance(
            input_identity, start, end, clip_type, applied_filters_json
        )
        preserved_metadata = _metadata_with_provenance(
            source_metadata, provenance, device.width, device.height
        )
        if cancellation.is_set():
            raise ClipExportCancelled("clip export was cancelled before writing")

        temporary_fd, temporary_name = tempfile.mkstemp(
            prefix=f".{destination.name}.",
            suffix=".partial",
            dir=destination.parent,
        )
        temporary_path = Path(temporary_name)
        temporary_stat = os.fstat(temporary_fd)
        temporary_identity = temporary_stat.st_dev, temporary_stat.st_ino
        input_events = 0
        input_triggers = 0
        events_written = 0
        triggers_written = 0
        decoded_sensor_bytes = 0
        output_payload_bytes = 0
        sequence = 0
        started_monotonic = time.monotonic()
        published_identity: tuple[int, int] | None = None
        try:
            with os.fdopen(temporary_fd, "wb") as output_stream:
                writer = Writer(
                    output_stream,
                    chunk_size=capture_data.MCAP_CHUNK_SIZE,
                    compression=CompressionType.ZSTD,
                )
                writer.start(profile="", library="Prophesee Capture Clip Export")
                channel_ids: dict[str, int] = {}
                for topic, schema_name, schema_data, _kind in capture_data.CHANNELS:
                    schema_id = writer.register_schema(
                        schema_name, "speckle-bin-v1", schema_data
                    )
                    channel_ids[topic] = writer.register_channel(
                        topic, "speckle-bin-v1", schema_id
                    )
                for name, values in preserved_metadata:
                    writer.add_metadata(name, values)
                for attachment in source_attachments:
                    if attachment.name != "completion.pcapmsg":
                        writer.add_attachment(
                            attachment.create_time,
                            attachment.log_time,
                            attachment.name,
                            attachment.media_type,
                            attachment.data,
                        )
                for events, triggers, _frame in replay_packets:
                    if cancellation.is_set():
                        raise ClipExportCancelled("clip export was cancelled")
                    input_events += events.count
                    input_triggers += triggers.count
                    decoded_sensor_bytes += _decoded_sensor_bytes(events, triggers)
                    if decoded_sensor_bytes > limits.max_decoded_sensor_bytes:
                        raise ClipExportBudgetExceeded(
                            "decoded sensor batches exceed their byte budget"
                        )
                    selected_events = _clip_events(events, start, end)
                    selected_triggers = _clip_triggers(triggers, start, end)
                    if filter_pipeline is not None and selected_events is not None:
                        filtered_result = filter_pipeline.apply(
                            selected_events,
                            source_generation=source_generation,
                            seek=False,
                            triggers=selected_triggers,
                        )
                        selected_events = filtered_result.events
                    if selected_events is not None:
                        sequence, output_payload_bytes = _write_payload(
                            writer,
                            channel_ids["/events"],
                            sequence,
                            selected_events.encode(),
                            output_payload_bytes,
                            limits,
                        )
                        events_written += selected_events.count
                    if selected_triggers is not None:
                        encoded_triggers = selected_triggers.encode()
                        payloads = (
                            (encoded_triggers,)
                            if isinstance(encoded_triggers, bytes)
                            else encoded_triggers
                        )
                        for payload in payloads:
                            sequence, output_payload_bytes = _write_payload(
                                writer,
                                channel_ids["/triggers"],
                                sequence,
                                payload,
                                output_payload_bytes,
                                limits,
                            )
                        triggers_written += selected_triggers.count
                    if on_progress is not None:
                        on_progress(
                            ClipExportProgress(
                                input_events,
                                input_triggers,
                                events_written,
                                triggers_written,
                                decoded_sensor_bytes,
                                output_payload_bytes,
                            )
                        )
                    if cancellation.is_set():
                        raise ClipExportCancelled("clip export was cancelled")
                if cancellation.is_set():
                    raise ClipExportCancelled("clip export was cancelled")
                _assert_input_unchanged(source_path, source_stream, initial_identity)
                run_stats = RunStatistics(
                    events_written,
                    triggers_written,
                    device.width,
                    device.height,
                    capture_data.RATE_WINDOW_US,
                    derived_rate_error="derived_channels_omitted_for_clip",
                )
                writer.add_metadata("run_stats", mcap_metadata(run_stats))
                completed = time.time_ns()
                writer.add_attachment(
                    completed,
                    completed,
                    "completion.pcapmsg",
                    "application/x-flatbuffers",
                    encode_finished(
                        events_written, time.monotonic() - started_monotonic
                    ),
                )
                writer.finish()
                output_stream.flush()
                os.fsync(output_stream.fileno())
            _assert_input_unchanged(source_path, source_stream, initial_identity)
            if cancellation.is_set():
                raise ClipExportCancelled("clip export was cancelled before publish")
            os.link(temporary_path, destination)
            published_identity = temporary_identity
            _sync_directory(destination.parent)
            output_file_bytes = destination.stat().st_size
        except BaseException:
            if published_identity is not None:
                try:
                    current_destination = destination.stat(follow_symlinks=False)
                    if (
                        current_destination.st_dev,
                        current_destination.st_ino,
                    ) == published_identity:
                        destination.unlink()
                        _sync_directory(destination.parent)
                except OSError:
                    pass
            raise
        finally:
            _remove_owned_temporary(temporary_path, temporary_identity)

    return ClipExportResult(
        input_identity,
        destination,
        start,
        end,
        clip_type,
        events_written,
        triggers_written,
        decoded_sensor_bytes,
        output_payload_bytes,
        output_file_bytes,
        applied_filters_json,
    )
