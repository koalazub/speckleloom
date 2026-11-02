from __future__ import annotations

import struct
from dataclasses import dataclass
from enum import IntEnum
from pathlib import Path
from typing import TypeAlias

import flatbuffers

import capture_protocol
from binding_bootstrap import (
    FbClipExportMode,
    FbClipExportProgress,
    FbClipExportReceipt,
    FbClipInputIdentity,
    FbEnvelope,
    FbPayload,
    FbReplayAnalysisOutcomeKind,
    FbReplayAnalysisProgressEvent,
    FbReplayAnalysisReady,
    FbReplayAnalysisRequest,
    FbReplayAnalysisResult,
    FbReplayAnalysisSnapshot,
    FbReplayExportCancelRequest,
    FbReplayFilterCounts,
    FbReplayFilterKind,
    FbReplayFilterSpec,
    FbReplayFilterStageCounts,
    FbReplayOperationKind,
    FbReplayTimelineDescriptor,
)
from event_filters import (
    EventFilterPipeline,
    FilterSpec,
    PerPixelRefractoryFilter,
    PolarityFilter,
    SensorGeometry,
    SpatialROIFilter,
    SpatiotemporalNeighborFilter,
    TemporalRangeFilter,
)

UINT64_MAX = (1 << 64) - 1
UINT64_SPACE = 1 << 64
MAX_FILTERS = 5
MAX_TEXT_BYTES = 4096


class ReplayOperationKind(IntEnum):
    SET_PLAYBACK = FbReplayOperationKind.ReplayOperationKind.SetPlayback
    SEEK = FbReplayOperationKind.ReplayOperationKind.Seek
    STEP_BACKWARD = FbReplayOperationKind.ReplayOperationKind.StepBackward
    STEP_FORWARD = FbReplayOperationKind.ReplayOperationKind.StepForward
    SET_IN_POINT = FbReplayOperationKind.ReplayOperationKind.SetInPoint
    SET_OUT_POINT = FbReplayOperationKind.ReplayOperationKind.SetOutPoint
    SET_RANGE = FbReplayOperationKind.ReplayOperationKind.SetRange
    SET_FILTERS = FbReplayOperationKind.ReplayOperationKind.SetFilters
    SET_BYPASS = FbReplayOperationKind.ReplayOperationKind.SetBypass
    RESET_FILTERS = FbReplayOperationKind.ReplayOperationKind.ResetFilters
    EXPORT_CLIP = FbReplayOperationKind.ReplayOperationKind.ExportClip


class ReplayFilterKind(IntEnum):
    TEMPORAL_RANGE = FbReplayFilterKind.ReplayFilterKind.TemporalRange
    SPATIAL_ROI = FbReplayFilterKind.ReplayFilterKind.SpatialRoi
    POLARITY = FbReplayFilterKind.ReplayFilterKind.Polarity
    PER_PIXEL_REFRACTORY = FbReplayFilterKind.ReplayFilterKind.PerPixelRefractory
    SPATIOTEMPORAL_NEIGHBOR = FbReplayFilterKind.ReplayFilterKind.SpatiotemporalNeighbor


class ClipExportMode(IntEnum):
    ORIGINAL_EVENTS = FbClipExportMode.ClipExportMode.OriginalEvents
    FILTERED_DERIVED = FbClipExportMode.ClipExportMode.FilteredDerived


class ReplayOutcomeKind(IntEnum):
    APPLIED = FbReplayAnalysisOutcomeKind.ReplayAnalysisOutcomeKind.Applied
    REJECTED = FbReplayAnalysisOutcomeKind.ReplayAnalysisOutcomeKind.Rejected
    EXPORTED = FbReplayAnalysisOutcomeKind.ReplayAnalysisOutcomeKind.Exported
    EXPORT_FAILED = FbReplayAnalysisOutcomeKind.ReplayAnalysisOutcomeKind.ExportFailed
    EXPORT_CANCELLED = (
        FbReplayAnalysisOutcomeKind.ReplayAnalysisOutcomeKind.ExportCancelled
    )


@dataclass(frozen=True, slots=True)
class ReplayOperation:
    kind: ReplayOperationKind
    playing: bool = False
    sensor_time_us: int = 0
    from_sensor_time_us: int = 0
    to_sensor_time_us: int = 0
    range_start_us: int = 0
    range_end_us_exclusive: int = 0
    preserve_original_events: bool = True
    reset_temporal_state: bool = False
    bypassed: bool = False
    filters: tuple[FilterSpec, ...] = ()
    clip_mode: ClipExportMode = ClipExportMode.ORIGINAL_EVENTS
    output_path: Path | None = None
    source_generation: int = 0


@dataclass(frozen=True, slots=True)
class ReplayAnalysisRequest:
    generation: int
    request_id: int
    input_path: Path
    operation: ReplayOperation


@dataclass(frozen=True, slots=True)
class ReplayExportCancelRequest:
    generation: int
    export_request_id: int


@dataclass(frozen=True, slots=True)
class ReplayTimelineDescriptor:
    source_path: Path
    start_us: int
    end_us_inclusive: int
    cursor_us: int
    playing: bool
    in_point_us: int | None
    out_point_us_exclusive: int | None
    previous_step_target_us: int | None
    next_step_target_us: int | None
    geometry: SensorGeometry


@dataclass(frozen=True, slots=True)
class ReplayFilterStageCounts:
    kind: ReplayFilterKind
    input_count: int
    retained_count: int
    rejected_count: int


@dataclass(frozen=True, slots=True)
class ReplayFilterCounts:
    input_count: int
    retained_count: int
    rejected_count: int
    stages: tuple[ReplayFilterStageCounts, ...]


@dataclass(frozen=True, slots=True)
class ReplayAnalysisSnapshot:
    timeline: ReplayTimelineDescriptor
    filters: tuple[FilterSpec, ...]
    filters_bypassed: bool
    filter_counts: ReplayFilterCounts | None


@dataclass(frozen=True, slots=True)
class ClipInputIdentity:
    path: Path
    device: int
    inode: int
    size_bytes: int
    modified_ns: int
    capture_id: str


@dataclass(frozen=True, slots=True)
class ClipExportReceipt:
    input_identity: ClipInputIdentity
    output_path: Path
    start_sensor_time_us: int
    end_sensor_time_us_exclusive: int
    clip_type: ClipExportMode
    events_written: int
    triggers_written: int
    decoded_sensor_bytes: int
    output_payload_bytes: int
    output_file_bytes: int
    applied_filters_json: str


@dataclass(frozen=True, slots=True)
class ClipExportProgress:
    input_events: int
    input_triggers: int
    selected_events: int
    selected_triggers: int
    decoded_sensor_bytes: int
    output_payload_bytes: int


@dataclass(frozen=True, slots=True)
class ReplayAnalysisResult:
    generation: int
    request_id: int
    outcome: ReplayOutcomeKind
    snapshot: ReplayAnalysisSnapshot | None = None
    temporal_state_reset: bool = False
    message: str = ""
    receipt: ClipExportReceipt | None = None


@dataclass(frozen=True, slots=True)
class ReplayAnalysisProgressEvent:
    generation: int
    request_id: int
    progress: ClipExportProgress


ReplayAnalysisMessage: TypeAlias = (
    tuple[int, ReplayAnalysisSnapshot]
    | ReplayAnalysisResult
    | ReplayAnalysisProgressEvent
)


def _bounded_uint(value: object, name: str, maximum: int = UINT64_MAX) -> int:
    if (
        isinstance(value, bool)
        or not isinstance(value, int)
        or not 0 <= value <= maximum
    ):
        raise ValueError(f"{name} is outside its supported unsigned range")
    return value


def _u128_halves(value: object, name: str) -> tuple[int, int]:
    normalized = _bounded_uint(value, name, UINT64_SPACE)
    return normalized >> 64, normalized & UINT64_MAX


def _decode_u128(high: int, low: int, name: str) -> int:
    if high > 1 or (high == 1 and low != 0):
        raise ValueError(f"{name} exceeds the 2^64 exclusive sensor-time boundary")
    return (high << 64) | low


def _text(value: bytes | str | None, name: str, *, nonempty: bool = False) -> str:
    if isinstance(value, bytes):
        decoded = value.decode("utf-8", "strict")
    elif isinstance(value, str):
        decoded = value
    elif value is None:
        decoded = ""
    else:
        raise ValueError(f"{name} is not UTF-8 text")
    if len(decoded.encode("utf-8")) > MAX_TEXT_BYTES or (nonempty and not decoded):
        raise ValueError(f"{name} is empty or exceeds its text limit")
    return decoded


def _packet_root(packet: bytes, payload_type: int):
    if (
        not isinstance(packet, bytes)
        or len(packet) < 12
        or len(packet) > capture_protocol.MAX_PACKET_BYTES
    ):
        raise ValueError("replay-analysis packet length outside bounds")
    if struct.unpack_from("<I", packet, 0)[0] != len(packet) - 4:
        raise ValueError("replay-analysis size-prefixed length mismatch")
    if not FbEnvelope.Envelope.EnvelopeBufferHasIdentifier(
        packet, 0, size_prefixed=True
    ):
        raise ValueError("invalid PCAP file identifier")
    envelope = FbEnvelope.Envelope.GetRootAs(packet, 4)
    if envelope.Version() != capture_protocol.VERSION or (
        payload_type is not None and envelope.PayloadType() != payload_type
    ):
        raise ValueError("unexpected replay-analysis envelope")
    payload = envelope.Payload()
    if payload is None:
        raise ValueError("replay-analysis payload is missing")
    return envelope, payload


def _wrap(builder: flatbuffers.Builder, payload_type: int, payload: int) -> bytes:
    FbEnvelope.EnvelopeStart(builder)
    FbEnvelope.EnvelopeAddVersion(builder, capture_protocol.VERSION)
    FbEnvelope.EnvelopeAddPayloadType(builder, payload_type)
    FbEnvelope.EnvelopeAddPayload(builder, payload)
    root = FbEnvelope.EnvelopeEnd(builder)
    builder.FinishSizePrefixed(root, file_identifier=b"PCAP")
    packet = bytes(builder.Output())
    if len(packet) > capture_protocol.MAX_PACKET_BYTES:
        raise ValueError("replay-analysis packet exceeds the 4 MiB protocol limit")
    return packet


def _build_table(
    builder: flatbuffers.Builder, module, name: str, values: list[tuple[str, object]]
) -> int:
    getattr(module, f"{name}Start")(builder)
    for field, value in values:
        if value is not None:
            getattr(module, f"{name}Add{field}")(builder, value)
    return getattr(module, f"{name}End")(builder)


def _build_filter(builder: flatbuffers.Builder, filter_spec: FilterSpec) -> int:
    values: list[tuple[str, object]] = []
    if isinstance(filter_spec, TemporalRangeFilter):
        high, low = _u128_halves(filter_spec.end_us_exclusive, "end_us_exclusive")
        values = [
            ("Kind", ReplayFilterKind.TEMPORAL_RANGE),
            ("StartUs", filter_spec.start_us),
            ("EndUsExclusiveHi", high),
            ("EndUsExclusiveLo", low),
        ]
    elif isinstance(filter_spec, SpatialROIFilter):
        values = [
            ("Kind", ReplayFilterKind.SPATIAL_ROI),
            ("XMin", filter_spec.x_min),
            ("YMin", filter_spec.y_min),
            ("XMaxExclusive", filter_spec.x_max_exclusive),
            ("YMaxExclusive", filter_spec.y_max_exclusive),
        ]
    elif isinstance(filter_spec, PolarityFilter):
        values = [
            ("Kind", ReplayFilterKind.POLARITY),
            ("IncludeOn", filter_spec.include_on),
            ("IncludeOff", filter_spec.include_off),
        ]
    elif isinstance(filter_spec, PerPixelRefractoryFilter):
        values = [
            ("Kind", ReplayFilterKind.PER_PIXEL_REFRACTORY),
            ("RefractoryUs", filter_spec.refractory_us),
        ]
    elif isinstance(filter_spec, SpatiotemporalNeighborFilter):
        values = [
            ("Kind", ReplayFilterKind.SPATIOTEMPORAL_NEIGHBOR),
            ("TimeWindowUs", filter_spec.time_window_us),
            ("RadiusPx", filter_spec.radius_px),
            ("MinNeighbors", filter_spec.min_neighbors),
        ]
    else:
        raise TypeError("unsupported replay-analysis filter type")
    return _build_table(builder, FbReplayFilterSpec, "ReplayFilterSpec", values)


def _decode_filter(value) -> FilterSpec:
    kind = value.Kind()
    if kind == ReplayFilterKind.TEMPORAL_RANGE:
        end = _decode_u128(
            value.EndUsExclusiveHi(), value.EndUsExclusiveLo(), "temporal filter end"
        )
        return TemporalRangeFilter(value.StartUs(), end)
    if kind == ReplayFilterKind.SPATIAL_ROI:
        return SpatialROIFilter(
            value.XMin(), value.YMin(), value.XMaxExclusive(), value.YMaxExclusive()
        )
    if kind == ReplayFilterKind.POLARITY:
        return PolarityFilter(value.IncludeOn(), value.IncludeOff())
    if kind == ReplayFilterKind.PER_PIXEL_REFRACTORY:
        return PerPixelRefractoryFilter(value.RefractoryUs())
    if kind == ReplayFilterKind.SPATIOTEMPORAL_NEIGHBOR:
        return SpatiotemporalNeighborFilter(
            value.TimeWindowUs(), value.RadiusPx(), value.MinNeighbors()
        )
    raise ValueError("unknown replay-analysis filter kind")


def _decode_filters(value, length: int) -> tuple[FilterSpec, ...]:
    if length > MAX_FILTERS:
        raise ValueError("replay filter chain exceeds five filters")
    filters = tuple(_decode_filter(value.Filters(index)) for index in range(length))
    if len({type(item) for item in filters}) != len(filters):
        raise ValueError("replay filter chain contains a duplicate filter type")
    return filters


def _build_offset_vector(builder: flatbuffers.Builder, offsets: list[int]) -> int:
    builder.StartVector(4, len(offsets), 4)
    for offset in reversed(offsets):
        builder.PrependUOffsetTRelative(offset)
    return builder.EndVector()


def _build_filter_vector(
    builder: flatbuffers.Builder, filters: tuple[FilterSpec, ...]
) -> int | None:
    if not filters:
        return None
    if len(filters) > MAX_FILTERS or len({type(item) for item in filters}) != len(
        filters
    ):
        raise ValueError("replay filter chain must contain at most five distinct types")
    offsets = [_build_filter(builder, item) for item in filters]
    return _build_offset_vector(builder, offsets)


def _build_counts(
    builder: flatbuffers.Builder, counts: ReplayFilterCounts | None
) -> int | None:
    if counts is None:
        return None
    stages = [
        _build_table(
            builder,
            FbReplayFilterStageCounts,
            "ReplayFilterStageCounts",
            [
                ("Kind", stage.kind),
                ("InputCount", stage.input_count),
                ("RetainedCount", stage.retained_count),
                ("RejectedCount", stage.rejected_count),
            ],
        )
        for stage in counts.stages
    ]
    stage_vector = _build_offset_vector(builder, stages) if stages else None
    return _build_table(
        builder,
        FbReplayFilterCounts,
        "ReplayFilterCounts",
        [
            ("InputCount", counts.input_count),
            ("RetainedCount", counts.retained_count),
            ("RejectedCount", counts.rejected_count),
            ("Stages", stage_vector),
        ],
    )


def _build_snapshot(
    builder: flatbuffers.Builder, snapshot: ReplayAnalysisSnapshot
) -> int:
    timeline = snapshot.timeline
    out_hi, out_lo = _u128_halves(
        timeline.out_point_us_exclusive or 0, "out_point_us_exclusive"
    )
    timeline_path = builder.CreateString(str(timeline.source_path))
    timeline_offset = _build_table(
        builder,
        FbReplayTimelineDescriptor,
        "ReplayTimelineDescriptor",
        [
            ("SourcePath", timeline_path),
            ("StartUs", timeline.start_us),
            ("EndUsInclusive", timeline.end_us_inclusive),
            ("CursorUs", timeline.cursor_us),
            ("Playing", timeline.playing),
            ("HasInPoint", timeline.in_point_us is not None),
            ("InPointUs", timeline.in_point_us or 0),
            ("HasOutPoint", timeline.out_point_us_exclusive is not None),
            ("OutPointUsExclusiveHi", out_hi),
            ("OutPointUsExclusiveLo", out_lo),
            ("HasPreviousStepTarget", timeline.previous_step_target_us is not None),
            ("PreviousStepTargetUs", timeline.previous_step_target_us or 0),
            ("HasNextStepTarget", timeline.next_step_target_us is not None),
            ("NextStepTargetUs", timeline.next_step_target_us or 0),
            ("Width", timeline.geometry.width),
            ("Height", timeline.geometry.height),
        ],
    )
    filters = _build_filter_vector(builder, snapshot.filters)
    counts = _build_counts(builder, snapshot.filter_counts)
    return _build_table(
        builder,
        FbReplayAnalysisSnapshot,
        "ReplayAnalysisSnapshot",
        [
            ("Timeline", timeline_offset),
            ("Filters", filters),
            ("FiltersBypassed", snapshot.filters_bypassed),
            ("FilterCounts", counts),
        ],
    )


def _decode_counts(value) -> ReplayFilterCounts | None:
    if value is None:
        return None
    stages = tuple(
        ReplayFilterStageCounts(
            ReplayFilterKind(value.Stages(index).Kind()),
            value.Stages(index).InputCount(),
            value.Stages(index).RetainedCount(),
            value.Stages(index).RejectedCount(),
        )
        for index in range(value.StagesLength())
    )
    result = ReplayFilterCounts(
        value.InputCount(), value.RetainedCount(), value.RejectedCount(), stages
    )
    if (
        result.input_count - result.retained_count != result.rejected_count
        or result.retained_count > result.input_count
    ):
        raise ValueError("invalid replay filter count totals")
    for stage in stages:
        if (
            stage.retained_count > stage.input_count
            or stage.input_count - stage.retained_count != stage.rejected_count
        ):
            raise ValueError("invalid replay filter stage count totals")
    return result


def _decode_snapshot(value) -> ReplayAnalysisSnapshot:
    timeline_value = value.Timeline()
    if timeline_value is None:
        raise ValueError("replay snapshot has no timeline")
    source_path = Path(_text(timeline_value.SourcePath(), "source_path", nonempty=True))
    start = timeline_value.StartUs()
    end = timeline_value.EndUsInclusive()
    cursor = timeline_value.CursorUs()
    geometry = SensorGeometry(timeline_value.Width(), timeline_value.Height())
    if end < start or not start <= cursor <= end:
        raise ValueError("replay timeline bounds or cursor are invalid")
    in_point = timeline_value.InPointUs() if timeline_value.HasInPoint() else None
    out_point = (
        _decode_u128(
            timeline_value.OutPointUsExclusiveHi(),
            timeline_value.OutPointUsExclusiveLo(),
            "out point",
        )
        if timeline_value.HasOutPoint()
        else None
    )
    previous = (
        timeline_value.PreviousStepTargetUs()
        if timeline_value.HasPreviousStepTarget()
        else None
    )
    next_target = (
        timeline_value.NextStepTargetUs()
        if timeline_value.HasNextStepTarget()
        else None
    )
    timeline = ReplayTimelineDescriptor(
        source_path,
        start,
        end,
        cursor,
        timeline_value.Playing(),
        in_point,
        out_point,
        previous,
        next_target,
        geometry,
    )
    filters = tuple(
        _decode_filter(value.Filters(index)) for index in range(value.FiltersLength())
    )
    if len(filters) > MAX_FILTERS or len({type(item) for item in filters}) != len(
        filters
    ):
        raise ValueError("replay snapshot filter chain is invalid")
    counts = _decode_counts(value.FilterCounts())
    return ReplayAnalysisSnapshot(timeline, filters, value.FiltersBypassed(), counts)


def _build_receipt(builder: flatbuffers.Builder, receipt: ClipExportReceipt) -> int:
    identity = receipt.input_identity
    identity_path = builder.CreateString(str(identity.path))
    capture_id = builder.CreateString(identity.capture_id)
    identity_offset = _build_table(
        builder,
        FbClipInputIdentity,
        "ClipInputIdentity",
        [
            ("Path", identity_path),
            ("Device", identity.device),
            ("Inode", identity.inode),
            ("SizeBytes", identity.size_bytes),
            ("ModifiedNs", identity.modified_ns),
            ("CaptureId", capture_id),
        ],
    )
    output_path = builder.CreateString(str(receipt.output_path))
    end_hi, end_lo = _u128_halves(receipt.end_sensor_time_us_exclusive, "clip end")
    applied = builder.CreateString(receipt.applied_filters_json)
    return _build_table(
        builder,
        FbClipExportReceipt,
        "ClipExportReceipt",
        [
            ("InputIdentity", identity_offset),
            ("OutputPath", output_path),
            ("StartSensorTimeUs", receipt.start_sensor_time_us),
            ("EndSensorTimeUsExclusiveHi", end_hi),
            ("EndSensorTimeUsExclusiveLo", end_lo),
            ("ClipType", receipt.clip_type),
            ("EventsWritten", receipt.events_written),
            ("TriggersWritten", receipt.triggers_written),
            ("DecodedSensorBytes", receipt.decoded_sensor_bytes),
            ("OutputPayloadBytes", receipt.output_payload_bytes),
            ("OutputFileBytes", receipt.output_file_bytes),
            ("AppliedFiltersJson", applied),
        ],
    )


def _decode_receipt(value) -> ClipExportReceipt:
    identity_value = value.InputIdentity()
    if identity_value is None:
        raise ValueError("clip receipt has no input identity")
    identity = ClipInputIdentity(
        Path(_text(identity_value.Path(), "clip input path", nonempty=True)),
        identity_value.Device(),
        identity_value.Inode(),
        identity_value.SizeBytes(),
        identity_value.ModifiedNs(),
        _text(identity_value.CaptureId(), "capture_id"),
    )
    return ClipExportReceipt(
        identity,
        Path(_text(value.OutputPath(), "clip output path", nonempty=True)),
        value.StartSensorTimeUs(),
        _decode_u128(
            value.EndSensorTimeUsExclusiveHi(),
            value.EndSensorTimeUsExclusiveLo(),
            "clip end",
        ),
        ClipExportMode(value.ClipType()),
        value.EventsWritten(),
        value.TriggersWritten(),
        value.DecodedSensorBytes(),
        value.OutputPayloadBytes(),
        value.OutputFileBytes(),
        _text(value.AppliedFiltersJson(), "applied_filters_json"),
    )


def _build_progress(builder: flatbuffers.Builder, progress: ClipExportProgress) -> int:
    if (
        progress.selected_events > progress.input_events
        or progress.selected_triggers > progress.input_triggers
    ):
        raise ValueError("selected clip counts exceed input counts")
    return _build_table(
        builder,
        FbClipExportProgress,
        "ClipExportProgress",
        [
            ("InputEvents", progress.input_events),
            ("InputTriggers", progress.input_triggers),
            ("SelectedEvents", progress.selected_events),
            ("SelectedTriggers", progress.selected_triggers),
            ("DecodedSensorBytes", progress.decoded_sensor_bytes),
            ("OutputPayloadBytes", progress.output_payload_bytes),
        ],
    )


def _decode_progress(value) -> ClipExportProgress:
    progress = ClipExportProgress(
        value.InputEvents(),
        value.InputTriggers(),
        value.SelectedEvents(),
        value.SelectedTriggers(),
        value.DecodedSensorBytes(),
        value.OutputPayloadBytes(),
    )
    if (
        progress.selected_events > progress.input_events
        or progress.selected_triggers > progress.input_triggers
    ):
        raise ValueError("selected clip counts exceed input counts")
    return progress


def decode_replay_analysis_request(packet: bytes) -> ReplayAnalysisRequest:
    _envelope, payload = _packet_root(packet, FbPayload.Payload.ReplayAnalysisRequest)
    request = FbReplayAnalysisRequest.ReplayAnalysisRequest()
    request.Init(payload.Bytes, payload.Pos)
    generation = _bounded_uint(request.Generation(), "generation")
    request_id = _bounded_uint(request.RequestId(), "request_id")
    if generation == 0 or request_id == 0:
        raise ValueError("replay generation and request ID must be nonzero")
    input_path = Path(_text(request.InputPath(), "input_path", nonempty=True))
    try:
        kind = ReplayOperationKind(request.Operation())
    except ValueError as error:
        raise ValueError("unknown replay operation") from error
    filters = _decode_filters(request, request.FiltersLength())
    output_path_value = _text(request.OutputPath(), "output_path")
    source_generation = request.SourceGeneration()
    if source_generation and source_generation != generation:
        raise ValueError("clip source generation does not match its request generation")
    clip_mode_value = request.ClipMode()
    try:
        clip_mode = ClipExportMode(clip_mode_value)
    except ValueError as error:
        raise ValueError("unknown clip export mode") from error
    if (
        kind in (ReplayOperationKind.SET_FILTERS, ReplayOperationKind.EXPORT_CLIP)
        and not filters
        and kind == ReplayOperationKind.EXPORT_CLIP
        and clip_mode == ClipExportMode.FILTERED_DERIVED
    ):
        raise ValueError("filtered derived export requires a nonempty filter chain")
    operation = ReplayOperation(
        kind=kind,
        playing=request.Playing(),
        sensor_time_us=request.SensorTimeUs(),
        from_sensor_time_us=request.FromSensorTimeUs(),
        to_sensor_time_us=request.ToSensorTimeUs(),
        range_start_us=request.RangeStartUs(),
        range_end_us_exclusive=_decode_u128(
            request.RangeEndUsExclusiveHi(),
            request.RangeEndUsExclusiveLo(),
            "range end",
        ),
        preserve_original_events=request.PreserveOriginalEvents(),
        reset_temporal_state=request.ResetTemporalState(),
        bypassed=request.Bypassed(),
        filters=filters,
        clip_mode=clip_mode,
        output_path=Path(output_path_value) if output_path_value else None,
        source_generation=source_generation,
    )
    return ReplayAnalysisRequest(generation, request_id, input_path, operation)


def decode_replay_export_cancel_request(packet: bytes) -> ReplayExportCancelRequest:
    _envelope, payload = _packet_root(
        packet, FbPayload.Payload.ReplayExportCancelRequest
    )
    value = FbReplayExportCancelRequest.ReplayExportCancelRequest()
    value.Init(payload.Bytes, payload.Pos)
    generation = _bounded_uint(value.Generation(), "generation")
    request_id = _bounded_uint(value.ExportRequestId(), "export_request_id")
    if not generation or not request_id:
        raise ValueError("cancel request generation and ID must be nonzero")
    return ReplayExportCancelRequest(generation, request_id)


def encode_replay_analysis_request(request: ReplayAnalysisRequest) -> bytes:
    if request.generation <= 0 or request.request_id <= 0:
        raise ValueError("replay generation and request ID must be nonzero")
    operation = request.operation
    range_hi, range_lo = _u128_halves(operation.range_end_us_exclusive, "range end")
    filters = _build_filter_vector(
        _builder := flatbuffers.Builder(1024), operation.filters
    )
    input_path = _builder.CreateString(str(request.input_path))
    output_path = (
        _builder.CreateString(str(operation.output_path))
        if operation.output_path is not None
        else None
    )
    operation_offset = _build_table(
        _builder,
        FbReplayAnalysisRequest,
        "ReplayAnalysisRequest",
        [
            ("Generation", request.generation),
            ("RequestId", request.request_id),
            ("InputPath", input_path),
            ("Operation", operation.kind),
            ("Playing", operation.playing),
            ("SensorTimeUs", operation.sensor_time_us),
            ("FromSensorTimeUs", operation.from_sensor_time_us),
            ("ToSensorTimeUs", operation.to_sensor_time_us),
            ("RangeStartUs", operation.range_start_us),
            ("RangeEndUsExclusiveHi", range_hi),
            ("RangeEndUsExclusiveLo", range_lo),
            ("PreserveOriginalEvents", operation.preserve_original_events),
            ("ResetTemporalState", operation.reset_temporal_state),
            ("Bypassed", operation.bypassed),
            ("Filters", filters),
            ("ClipMode", operation.clip_mode),
            ("OutputPath", output_path),
            ("SourceGeneration", operation.source_generation),
        ],
    )
    return _wrap(_builder, FbPayload.Payload.ReplayAnalysisRequest, operation_offset)


def encode_replay_export_cancel_request(request: ReplayExportCancelRequest) -> bytes:
    if request.generation <= 0 or request.export_request_id <= 0:
        raise ValueError("cancel request generation and ID must be nonzero")
    builder = flatbuffers.Builder(128)
    payload = _build_table(
        builder,
        FbReplayExportCancelRequest,
        "ReplayExportCancelRequest",
        [
            ("Generation", request.generation),
            ("ExportRequestId", request.export_request_id),
        ],
    )
    return _wrap(builder, FbPayload.Payload.ReplayExportCancelRequest, payload)


def encode_replay_analysis_ready(
    generation: int, snapshot: ReplayAnalysisSnapshot
) -> bytes:
    if generation <= 0:
        raise ValueError("replay generation must be nonzero")
    builder = flatbuffers.Builder(1024)
    snapshot_offset = _build_snapshot(builder, snapshot)
    payload = _build_table(
        builder,
        FbReplayAnalysisReady,
        "ReplayAnalysisReady",
        [("Generation", generation), ("Snapshot", snapshot_offset)],
    )
    return _wrap(builder, FbPayload.Payload.ReplayAnalysisReady, payload)


def encode_replay_analysis_progress(event: ReplayAnalysisProgressEvent) -> bytes:
    if event.generation <= 0 or event.request_id <= 0:
        raise ValueError("replay progress generation and request ID must be nonzero")
    builder = flatbuffers.Builder(256)
    progress = _build_progress(builder, event.progress)
    payload = _build_table(
        builder,
        FbReplayAnalysisProgressEvent,
        "ReplayAnalysisProgressEvent",
        [
            ("Generation", event.generation),
            ("RequestId", event.request_id),
            ("Progress", progress),
        ],
    )
    return _wrap(builder, FbPayload.Payload.ReplayAnalysisProgressEvent, payload)


def encode_replay_analysis_result(result: ReplayAnalysisResult) -> bytes:
    if result.generation <= 0 or result.request_id <= 0:
        raise ValueError("replay result generation and request ID must be nonzero")
    builder = flatbuffers.Builder(1024)
    snapshot = (
        _build_snapshot(builder, result.snapshot)
        if result.snapshot is not None
        else None
    )
    message = builder.CreateString(result.message) if result.message else None
    receipt = (
        _build_receipt(builder, result.receipt) if result.receipt is not None else None
    )
    payload = _build_table(
        builder,
        FbReplayAnalysisResult,
        "ReplayAnalysisResult",
        [
            ("Generation", result.generation),
            ("RequestId", result.request_id),
            ("Outcome", result.outcome),
            ("Snapshot", snapshot),
            ("TemporalStateReset", result.temporal_state_reset),
            ("Message", message),
            ("Receipt", receipt),
        ],
    )
    return _wrap(builder, FbPayload.Payload.ReplayAnalysisResult, payload)


def decode_replay_analysis_message(packet: bytes) -> ReplayAnalysisMessage:
    envelope, payload = _packet_root(packet, None)
    payload_type = envelope.PayloadType()
    if payload_type == FbPayload.Payload.ReplayAnalysisReady:
        value = FbReplayAnalysisReady.ReplayAnalysisReady()
        value.Init(payload.Bytes, payload.Pos)
        snapshot_value = value.Snapshot()
        if snapshot_value is None or not value.Generation():
            raise ValueError("replay-ready message is incomplete")
        return value.Generation(), _decode_snapshot(snapshot_value)
    if payload_type == FbPayload.Payload.ReplayAnalysisProgressEvent:
        value = FbReplayAnalysisProgressEvent.ReplayAnalysisProgressEvent()
        value.Init(payload.Bytes, payload.Pos)
        progress = value.Progress()
        if progress is None:
            raise ValueError("replay progress message is incomplete")
        return ReplayAnalysisProgressEvent(
            value.Generation(), value.RequestId(), _decode_progress(progress)
        )
    if payload_type == FbPayload.Payload.ReplayAnalysisResult:
        value = FbReplayAnalysisResult.ReplayAnalysisResult()
        value.Init(payload.Bytes, payload.Pos)
        try:
            outcome = ReplayOutcomeKind(value.Outcome())
        except ValueError as error:
            raise ValueError("unknown replay-analysis outcome") from error
        snapshot_value = value.Snapshot()
        receipt_value = value.Receipt()
        message = _text(value.Message(), "result message")
        result = ReplayAnalysisResult(
            value.Generation(),
            value.RequestId(),
            outcome,
            _decode_snapshot(snapshot_value) if snapshot_value is not None else None,
            value.TemporalStateReset(),
            message,
            _decode_receipt(receipt_value) if receipt_value is not None else None,
        )
        if result.generation == 0 or result.request_id == 0:
            raise ValueError("replay result generation and ID must be nonzero")
        if outcome == ReplayOutcomeKind.APPLIED and result.snapshot is None:
            raise ValueError("applied replay result has no snapshot")
        if outcome == ReplayOutcomeKind.EXPORTED and result.receipt is None:
            raise ValueError("exported replay result has no receipt")
        return result
    raise ValueError("unexpected replay-analysis payload type")


def filter_pipeline(
    filters: tuple[FilterSpec, ...], geometry: SensorGeometry
) -> EventFilterPipeline:
    return EventFilterPipeline(geometry, filters)
