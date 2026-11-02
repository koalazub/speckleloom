from __future__ import annotations

import threading
from dataclasses import dataclass
from pathlib import Path
from types import ModuleType
from typing import Callable

import numpy as np

import capture_data
import event_filters
from capture_data import EventBatch, TriggerBatch
from event_filters import (
    EventFilterPipeline,
    EventFilterResult,
    FilterSpec,
    PerPixelRefractoryFilter,
    PolarityFilter,
    SensorGeometry,
    SpatialROIFilter,
    SpatiotemporalNeighborFilter,
    TemporalRangeFilter,
)
from recording_clips import (
    ClipExportCancelled,
    export_mcap_clip,
)
from recording_clips import (
    ClipExportProgress as ProducerClipExportProgress,
)
from recording_clips import (
    ClipExportResult as ProducerClipExportResult,
)
from replay_analysis_protocol import (
    ClipExportMode,
    ClipExportProgress,
    ClipExportReceipt,
    ClipInputIdentity,
    ReplayAnalysisProgressEvent,
    ReplayAnalysisRequest,
    ReplayAnalysisResult,
    ReplayAnalysisSnapshot,
    ReplayFilterCounts,
    ReplayFilterKind,
    ReplayFilterStageCounts,
    ReplayOperationKind,
    ReplayOutcomeKind,
    ReplayTimelineDescriptor,
)
from replay_navigation import (
    EVENT_KIND,
    TRIGGER_KIND,
    IndexedMcapReader,
    NavigationResult,
    ReplayNavigationController,
    ReplayPacket,
    SensorTimeUs,
)

UINT64_MAX = (1 << 64) - 1
UINT64_SPACE = 1 << 64

_FILTER_KINDS = {
    TemporalRangeFilter: ReplayFilterKind.TEMPORAL_RANGE,
    SpatialROIFilter: ReplayFilterKind.SPATIAL_ROI,
    PolarityFilter: ReplayFilterKind.POLARITY,
    PerPixelRefractoryFilter: ReplayFilterKind.PER_PIXEL_REFRACTORY,
    SpatiotemporalNeighborFilter: ReplayFilterKind.SPATIOTEMPORAL_NEIGHBOR,
}


@dataclass(slots=True)
class _ActiveExport:
    generation: int
    request_id: int
    cancellation: threading.Event
    thread: threading.Thread | None = None


class ReplayAnalysisRuntime:
    def __init__(
        self,
        source_path: Path,
        generation: int,
        *,
        stop_event: threading.Event,
        on_progress: Callable[[ReplayAnalysisProgressEvent], None],
        on_result: Callable[[ReplayAnalysisResult], None],
        max_cache_bytes: int = 16 * 1024 * 1024,
    ) -> None:
        if not isinstance(source_path, Path):
            raise TypeError("source_path must be a pathlib.Path")
        if (
            isinstance(generation, bool)
            or not isinstance(generation, int)
            or not 1 <= generation <= UINT64_MAX
        ):
            raise ValueError("generation is outside the supported unsigned range")
        if not isinstance(stop_event, threading.Event):
            raise TypeError("stop_event must be a threading.Event")
        if not callable(on_progress) or not callable(on_result):
            raise TypeError(
                "replay-analysis result and progress callbacks are required"
            )
        self.source_path = source_path.expanduser().resolve(strict=True)
        self.generation = generation
        self.stop_event = stop_event
        self.on_progress = on_progress
        self.on_result = on_result
        self.reader = IndexedMcapReader(
            self.source_path,
            max_cache_bytes=max_cache_bytes,
            cancel_event=stop_event,
        )
        self.geometry = SensorGeometry(
            self.reader.device.width, self.reader.device.height
        )
        self.filters: tuple[FilterSpec, ...] = ()
        self.filters_bypassed = False
        self.pipeline = event_filters.EventFilterPipeline(self.geometry)
        self.navigation = ReplayNavigationController(
            self.reader,
            filter_pipeline=self.pipeline,
            source_generation=generation,
            paused=False,
        )
        self.playing = True
        self.in_point_us: int | None = None
        self.out_point_us_exclusive: int | None = None
        self.cursor_us = int(self.reader.bounds.start_sensor_time_us)
        self.filter_counts: ReplayFilterCounts | None = None
        self._pending_packet: ReplayPacket | None = None
        self._closed = False
        self._event_entry_indexes = np.flatnonzero(
            self.reader._entries["kind"] == EVENT_KIND
        ).astype(np.uint32)
        self._trigger_entry_indexes = np.flatnonzero(
            self.reader._entries["kind"] == TRIGGER_KIND
        ).astype(np.uint32)
        self._event_message_position = 0
        self._trigger_message_position = 0
        self._event_batch: EventBatch | None = None
        self._trigger_batch: TriggerBatch | None = None
        self._event_offset = 0
        self._trigger_offset = 0
        self._event_eof = False
        self._trigger_eof = False
        self._playback_after_sensor_time_us: int | None = None
        self._export_lock = threading.RLock()
        self._active_export: _ActiveExport | None = None
        self._reset_playback_cursor(None)

    def snapshot(self) -> ReplayAnalysisSnapshot:
        bounds = self.reader.bounds
        previous_target, next_target = self._step_targets()
        timeline = ReplayTimelineDescriptor(
            self.source_path,
            int(bounds.start_sensor_time_us),
            int(bounds.end_sensor_time_us),
            self.cursor_us,
            self.playing,
            self.in_point_us,
            self.out_point_us_exclusive,
            previous_target,
            next_target,
            self.geometry,
        )
        return ReplayAnalysisSnapshot(
            timeline,
            self.filters,
            self.filters_bypassed,
            None if self.filters_bypassed else self.filter_counts,
        )

    @property
    def cache_bytes(self) -> int:
        return self.reader.cache_bytes

    @property
    def export_active(self) -> bool:
        with self._export_lock:
            return self._active_export is not None

    def take_pending_packet(self) -> ReplayPacket | None:
        packet = self._pending_packet
        self._pending_packet = None
        return packet

    def next_packet(self) -> ReplayPacket | None:
        if self._closed or self.stop_event.is_set():
            return None
        if not self.playing:
            return None
        self._load_playback_event_batch()
        self._load_playback_trigger_batch()
        if self._event_batch is None and self._trigger_batch is None:
            return None
        event_start = self._event_offset
        trigger_start = self._trigger_offset
        if self._event_batch is not None and self._trigger_batch is not None:
            cutoff_us = min(
                int(self._event_batch.t[-1]), int(self._trigger_batch.t[-1])
            )
        elif self._event_batch is not None:
            cutoff_us = int(self._event_batch.t[-1])
        else:
            assert self._trigger_batch is not None
            cutoff_us = int(self._trigger_batch.t[-1])
        event_stop = (
            int(np.searchsorted(self._event_batch.t, cutoff_us, side="right"))
            if self._event_batch is not None
            else event_start
        )
        trigger_stop = (
            int(np.searchsorted(self._trigger_batch.t, cutoff_us, side="right"))
            if self._trigger_batch is not None
            else trigger_start
        )
        candidate_count = event_stop - event_start + trigger_stop - trigger_start
        if candidate_count > capture_data.MAX_BATCH_EVENTS:
            event_times = (
                self._event_batch.t[event_start:event_stop]
                if self._event_batch is not None
                else np.empty(0, dtype=np.uint64)
            )
            trigger_times = (
                self._trigger_batch.t[trigger_start:trigger_stop]
                if self._trigger_batch is not None
                else np.empty(0, dtype=np.uint64)
            )
            combined_times = np.concatenate((event_times, trigger_times))
            threshold_us = int(
                np.partition(combined_times, capture_data.MAX_BATCH_EVENTS - 1)[
                    capture_data.MAX_BATCH_EVENTS - 1
                ]
            )
            event_less = (
                int(np.searchsorted(self._event_batch.t, threshold_us, side="left"))
                if self._event_batch is not None
                else event_start
            )
            trigger_less = (
                int(np.searchsorted(self._trigger_batch.t, threshold_us, side="left"))
                if self._trigger_batch is not None
                else trigger_start
            )
            remaining = capture_data.MAX_BATCH_EVENTS - (
                event_less - event_start + trigger_less - trigger_start
            )
            event_equal_stop = (
                int(np.searchsorted(self._event_batch.t, threshold_us, side="right"))
                if self._event_batch is not None
                else event_start
            )
            event_stop = event_less + min(remaining, event_equal_stop - event_less)
            remaining -= event_stop - event_less
            trigger_equal_stop = (
                int(np.searchsorted(self._trigger_batch.t, threshold_us, side="right"))
                if self._trigger_batch is not None
                else trigger_start
            )
            trigger_stop = trigger_less + min(
                remaining, trigger_equal_stop - trigger_less
            )
        if self._event_batch is None:
            empty_events = np.empty(0, dtype=np.uint64)
            events = EventBatch(
                empty_events,
                np.empty(0, dtype=np.uint16),
                np.empty(0, dtype=np.uint16),
                np.empty(0, dtype=np.bool_),
            )
        else:
            events = EventBatch(
                self._event_batch.t[event_start:event_stop],
                self._event_batch.x[event_start:event_stop],
                self._event_batch.y[event_start:event_stop],
                self._event_batch.on[event_start:event_stop],
            )
        if self._trigger_batch is None:
            triggers = TriggerBatch(
                np.empty(0, dtype=np.uint64),
                np.empty(0, dtype=np.uint8),
                np.empty(0, dtype=np.bool_),
            )
        else:
            triggers = TriggerBatch(
                self._trigger_batch.t[trigger_start:trigger_stop],
                self._trigger_batch.ids[trigger_start:trigger_stop],
                self._trigger_batch.rising[trigger_start:trigger_stop],
            )
        self._event_offset = event_stop
        self._trigger_offset = trigger_stop
        self._load_playback_event_batch()
        self._load_playback_trigger_batch()
        last_time_us = max(
            int(events.t[-1]) if events.count else 0,
            int(triggers.t[-1]) if triggers.count else 0,
        )
        if events.count or triggers.count:
            self.cursor_us = max(self.cursor_us, last_time_us)
            self.navigation._cursor_sensor_time_us = SensorTimeUs(self.cursor_us)
            self.navigation._last_result_generation = self.generation
            timeline_position = (
                int(
                    np.searchsorted(
                        self.reader._sensor_end_times, self.cursor_us, side="right"
                    )
                )
                - 1
            )
            if timeline_position >= 0:
                self.navigation._timeline_index = timeline_position
        filter_result = self.pipeline.apply(
            events,
            source_generation=self.generation,
            seek=False,
            triggers=triggers,
        )
        if filter_result.triggers is not triggers:
            raise ValueError("analysis filter changed the recorded trigger batch")
        self.filter_counts = (
            None
            if self.filters_bypassed
            else _filter_counts(filter_result, self.filters)
        )
        return filter_result.events, triggers, None

    def _reset_playback_cursor(self, after_sensor_time_us: int | None) -> None:
        self._playback_after_sensor_time_us = after_sensor_time_us
        self._event_message_position = self._message_position_after(
            self._event_entry_indexes, after_sensor_time_us
        )
        self._trigger_message_position = self._message_position_after(
            self._trigger_entry_indexes, after_sensor_time_us
        )
        self._event_batch = None
        self._trigger_batch = None
        self._event_offset = 0
        self._trigger_offset = 0
        self._event_eof = False
        self._trigger_eof = False

    def _message_position_after(
        self, entry_indexes: np.ndarray, sensor_time_us: int | None
    ) -> int:
        if sensor_time_us is None:
            return 0
        low = 0
        high = len(entry_indexes)
        while low < high:
            middle = (low + high) // 2
            entry = self.reader._entries[int(entry_indexes[middle])]
            if int(entry["sensor_end_us"]) <= sensor_time_us:
                low = middle + 1
            else:
                high = middle
        return low

    def _load_playback_event_batch(self) -> None:
        if (
            self._event_batch is not None
            and self._event_offset < self._event_batch.count
        ):
            return
        self._event_batch = None
        self._event_offset = 0
        while not self._event_eof:
            if self._event_message_position >= len(self._event_entry_indexes):
                self._event_eof = True
                return
            entry_index = int(self._event_entry_indexes[self._event_message_position])
            self._event_message_position += 1
            events, _triggers, _status = self.reader.read_packet(entry_index)
            offset = 0
            if self._playback_after_sensor_time_us is not None:
                offset = int(
                    np.searchsorted(
                        events.t,
                        self._playback_after_sensor_time_us,
                        side="right",
                    )
                )
            if offset < events.count:
                self._event_batch = events
                self._event_offset = offset
                return

    def _load_playback_trigger_batch(self) -> None:
        if (
            self._trigger_batch is not None
            and self._trigger_offset < self._trigger_batch.count
        ):
            return
        self._trigger_batch = None
        self._trigger_offset = 0
        while not self._trigger_eof:
            if self._trigger_message_position >= len(self._trigger_entry_indexes):
                self._trigger_eof = True
                return
            entry_index = int(
                self._trigger_entry_indexes[self._trigger_message_position]
            )
            self._trigger_message_position += 1
            _events, triggers, _status = self.reader.read_packet(entry_index)
            offset = 0
            if self._playback_after_sensor_time_us is not None:
                offset = int(
                    np.searchsorted(
                        triggers.t,
                        self._playback_after_sensor_time_us,
                        side="right",
                    )
                )
            if offset < triggers.count:
                self._trigger_batch = triggers
                self._trigger_offset = offset
                return

    def handle_request(
        self, request: ReplayAnalysisRequest
    ) -> ReplayAnalysisResult | None:
        if not isinstance(request, ReplayAnalysisRequest):
            raise TypeError("request must be a ReplayAnalysisRequest")
        if request.generation != self.generation:
            return self._rejected(request, "replay session generation is stale")
        if request.input_path.expanduser().resolve(strict=False) != self.source_path:
            return self._rejected(
                request, "request source path does not match the active recording"
            )
        if self._closed or self.stop_event.is_set():
            return self._rejected(request, "replay runtime is stopping")
        operation = request.operation
        if operation.kind == ReplayOperationKind.EXPORT_CLIP:
            return self._start_export(request)
        try:
            temporal_reset = False
            if operation.kind == ReplayOperationKind.SET_PLAYBACK:
                self.playing = bool(operation.playing)
                if self.playing:
                    self.navigation.resume()
                else:
                    self.navigation.pause()
            elif operation.kind == ReplayOperationKind.SEEK:
                self._validate_cursor(operation.sensor_time_us)
                result = self.navigation.scrub(SensorTimeUs(operation.sensor_time_us))
                temporal_reset = result.reset_temporal_state
                self._accept_navigation_result(result)
                self._pending_packet = (result.events, result.triggers, None)
            elif operation.kind in (
                ReplayOperationKind.STEP_BACKWARD,
                ReplayOperationKind.STEP_FORWARD,
            ):
                forward = operation.kind == ReplayOperationKind.STEP_FORWARD
                snapshot = self.snapshot()
                expected_from = snapshot.timeline.cursor_us
                expected_target = (
                    snapshot.timeline.next_step_target_us
                    if forward
                    else snapshot.timeline.previous_step_target_us
                )
                if (
                    operation.from_sensor_time_us != expected_from
                    or expected_target is None
                    or operation.to_sensor_time_us != expected_target
                ):
                    return self._rejected(
                        request,
                        "step source or target does not match the acknowledged timeline",
                    )
                result = self.navigation.scrub(
                    SensorTimeUs(operation.to_sensor_time_us)
                )
                temporal_reset = result.reset_temporal_state
                if result.sensor_time_us != operation.to_sensor_time_us:
                    return self._rejected(
                        request,
                        "step target cannot be reached in the indexed sensor timeline",
                    )
                self._accept_navigation_result(result)
                self._pending_packet = (result.events, result.triggers, None)
            elif operation.kind == ReplayOperationKind.SET_IN_POINT:
                self._validate_cursor(operation.sensor_time_us)
                if (
                    self.out_point_us_exclusive is not None
                    and operation.sensor_time_us >= self.out_point_us_exclusive
                ):
                    return self._rejected(
                        request, "in point must precede the exclusive out point"
                    )
                self.in_point_us = operation.sensor_time_us
            elif operation.kind == ReplayOperationKind.SET_OUT_POINT:
                end = operation.range_end_us_exclusive
                if (
                    not self.reader.bounds.start_sensor_time_us
                    < end
                    <= self._end_exclusive
                ):
                    return self._rejected(
                        request, "exclusive out point is outside the sensor-time range"
                    )
                if self.in_point_us is not None and end <= self.in_point_us:
                    return self._rejected(
                        request, "exclusive out point must follow the in point"
                    )
                self.out_point_us_exclusive = end
            elif operation.kind == ReplayOperationKind.SET_RANGE:
                self._validate_range(
                    operation.range_start_us, operation.range_end_us_exclusive
                )
                self.in_point_us = operation.range_start_us
                self.out_point_us_exclusive = operation.range_end_us_exclusive
            elif operation.kind == ReplayOperationKind.SET_FILTERS:
                if not operation.preserve_original_events:
                    return self._rejected(
                        request, "replay filters cannot replace original source events"
                    )
                self._validate_filter_chain(operation.filters)
                self.filters = operation.filters
                self.pipeline.configure(
                    self.filters if not self.filters_bypassed else ()
                )
                temporal_reset = True
                self._refresh_cursor_packet()
            elif operation.kind == ReplayOperationKind.SET_BYPASS:
                if not operation.preserve_original_events:
                    return self._rejected(
                        request, "filter bypass cannot replace original source events"
                    )
                self.filters_bypassed = operation.bypassed
                self.pipeline.configure(() if self.filters_bypassed else self.filters)
                temporal_reset = True
                self._refresh_cursor_packet()
            elif operation.kind == ReplayOperationKind.RESET_FILTERS:
                if not operation.preserve_original_events:
                    return self._rejected(
                        request, "filter reset cannot replace original source events"
                    )
                self.filters = ()
                self.filters_bypassed = False
                self.pipeline.configure(())
                self.filter_counts = None
                temporal_reset = True
                self._refresh_cursor_packet()
            else:
                return self._rejected(request, "unsupported replay operation")
            if operation.kind in (
                ReplayOperationKind.SEEK,
                ReplayOperationKind.STEP_BACKWARD,
                ReplayOperationKind.STEP_FORWARD,
                ReplayOperationKind.SET_FILTERS,
                ReplayOperationKind.SET_BYPASS,
                ReplayOperationKind.RESET_FILTERS,
            ):
                self._reset_playback_cursor(self.cursor_us)
            return ReplayAnalysisResult(
                self.generation,
                request.request_id,
                ReplayOutcomeKind.APPLIED,
                self.snapshot(),
                temporal_reset,
            )
        except (ValueError, TypeError, IndexError) as error:
            return self._rejected(request, f"{type(error).__name__}: {error}")

    def cancel_export(self, generation: int, request_id: int) -> bool:
        with self._export_lock:
            active = self._active_export
            if (
                active is None
                or generation != active.generation
                or request_id != active.request_id
            ):
                return False
            active.cancellation.set()
            return True

    def close(self, timeout: float = 10.0) -> None:
        if self._closed:
            return
        self._closed = True
        self.stop_event.set()
        self.navigation.cancel()
        with self._export_lock:
            active = self._active_export
            if active is not None:
                active.cancellation.set()
                thread = active.thread
            else:
                thread = None
        if thread is not None:
            thread.join(timeout)
        self.reader.close()

    @property
    def _end_exclusive(self) -> int:
        return int(self.reader.bounds.end_sensor_time_us) + 1

    def _step_targets(self) -> tuple[int | None, int | None]:
        values = self.reader._sensor_end_times
        previous: int | None = None
        next_target: int | None = None
        for item in values:
            sensor_time = int(item)
            if sensor_time < self.cursor_us:
                previous = sensor_time
            elif sensor_time > self.cursor_us:
                next_target = sensor_time
                break
        return previous, next_target

    def _accept_navigation_result(self, result: NavigationResult) -> None:
        self.cursor_us = int(result.sensor_time_us)
        self._pending_packet = None
        filter_result = result.filter_result
        if filter_result is None or self.filters_bypassed:
            self.filter_counts = None
            return
        self.filter_counts = _filter_counts(filter_result, self.filters)

    def _refresh_cursor_packet(self) -> None:
        result = self.navigation.scrub(SensorTimeUs(self.cursor_us))
        self._accept_navigation_result(result)
        self._pending_packet = (result.events, result.triggers, None)

    def _validate_cursor(self, sensor_time_us: int) -> None:
        if isinstance(sensor_time_us, bool) or not isinstance(sensor_time_us, int):
            raise ValueError("sensor time must be an integer")
        if (
            not self.reader.bounds.start_sensor_time_us
            <= sensor_time_us
            <= self.reader.bounds.end_sensor_time_us
        ):
            raise ValueError("sensor time is outside the indexed recording bounds")

    def _validate_range(self, start_us: int, end_us_exclusive: int) -> None:
        if isinstance(start_us, bool) or not isinstance(start_us, int):
            raise ValueError("range start must be an integer")
        if isinstance(end_us_exclusive, bool) or not isinstance(end_us_exclusive, int):
            raise ValueError("range end must be an integer")
        if (
            not self.reader.bounds.start_sensor_time_us
            <= start_us
            < end_us_exclusive
            <= self._end_exclusive
        ):
            raise ValueError(
                "half-open range must be nonempty and inside the indexed recording"
            )

    def _validate_filter_chain(self, filters: tuple[FilterSpec, ...]) -> None:
        EventFilterPipeline(self.geometry, filters)
        for filter_spec in filters:
            if isinstance(filter_spec, TemporalRangeFilter):
                self._validate_range(filter_spec.start_us, filter_spec.end_us_exclusive)
            elif isinstance(filter_spec, SpatialROIFilter):
                if (
                    filter_spec.x_max_exclusive > self.geometry.width
                    or filter_spec.y_max_exclusive > self.geometry.height
                ):
                    raise ValueError("spatial ROI exceeds recording geometry")

    def _rejected(
        self, request: ReplayAnalysisRequest, message: str
    ) -> ReplayAnalysisResult:
        return ReplayAnalysisResult(
            request.generation,
            request.request_id,
            ReplayOutcomeKind.REJECTED,
            message=message,
        )

    def _start_export(
        self, request: ReplayAnalysisRequest
    ) -> ReplayAnalysisResult | None:
        operation = request.operation
        if operation.source_generation != self.generation:
            return self._rejected(request, "clip source generation is stale")
        try:
            self._validate_range(
                operation.range_start_us, operation.range_end_us_exclusive
            )
            output_path = operation.output_path
            if output_path is None:
                return self._rejected(request, "clip export output path is missing")
            if output_path.expanduser().resolve(strict=False) == self.source_path:
                return self._rejected(
                    request, "clip export cannot overwrite its source"
                )
            if operation.clip_mode == ClipExportMode.ORIGINAL_EVENTS:
                if operation.filters:
                    return self._rejected(
                        request, "original clip export cannot carry filters"
                    )
                filter_api = None
            else:
                if not operation.filters:
                    return self._rejected(
                        request, "filtered derived export requires filters"
                    )
                self._validate_filter_chain(operation.filters)
                filter_api = event_filters
        except (ValueError, TypeError) as error:
            return self._rejected(request, f"{type(error).__name__}: {error}")
        with self._export_lock:
            if self._active_export is not None:
                return self._rejected(request, "another clip export is already active")
            active = _ActiveExport(
                request.generation, request.request_id, threading.Event()
            )
            self._active_export = active
        thread = threading.Thread(
            target=self._run_export,
            args=(request, active, filter_api),
            name=f"replay-clip-export-{request.request_id}",
            daemon=True,
        )
        active.thread = thread
        thread.start()
        return None

    def _run_export(
        self,
        request: ReplayAnalysisRequest,
        active: _ActiveExport,
        filter_api: ModuleType | None,
    ) -> None:
        operation = request.operation

        def publish_progress(progress: ProducerClipExportProgress) -> None:
            self.on_progress(
                ReplayAnalysisProgressEvent(
                    request.generation,
                    request.request_id,
                    ClipExportProgress(
                        progress.input_events,
                        progress.input_triggers,
                        progress.selected_events,
                        progress.selected_triggers,
                        progress.decoded_sensor_bytes,
                        progress.output_payload_bytes,
                    ),
                )
            )

        try:
            result: ProducerClipExportResult = export_mcap_clip(
                self.source_path,
                operation.range_start_us,
                operation.range_end_us_exclusive,
                operation.output_path,
                cancel_event=active.cancellation,
                filter_api=filter_api,
                filter_specs=operation.filters,
                source_generation=request.generation,
                on_progress=publish_progress,
            )
            receipt = ClipExportReceipt(
                ClipInputIdentity(
                    Path(result.input_identity.path),
                    result.input_identity.device,
                    result.input_identity.inode,
                    result.input_identity.size_bytes,
                    result.input_identity.modified_ns,
                    result.input_identity.capture_id,
                ),
                result.output_path,
                result.start_sensor_time_us,
                result.end_sensor_time_us_exclusive,
                operation.clip_mode,
                result.events_written,
                result.triggers_written,
                result.decoded_sensor_bytes,
                result.output_payload_bytes,
                result.output_file_bytes,
                result.applied_filters_json,
            )
            outcome = ReplayAnalysisResult(
                request.generation,
                request.request_id,
                ReplayOutcomeKind.EXPORTED,
                receipt=receipt,
            )
        except ClipExportCancelled as error:
            outcome = ReplayAnalysisResult(
                request.generation,
                request.request_id,
                ReplayOutcomeKind.EXPORT_CANCELLED,
                message=str(error),
            )
        except BaseException as error:
            outcome = ReplayAnalysisResult(
                request.generation,
                request.request_id,
                ReplayOutcomeKind.EXPORT_FAILED,
                message=f"{type(error).__name__}: {error}",
            )
        finally:
            with self._export_lock:
                if self._active_export is active:
                    self._active_export = None
        self.on_result(outcome)


def _filter_counts(
    result: EventFilterResult, filters: tuple[FilterSpec, ...]
) -> ReplayFilterCounts:
    stages = tuple(
        ReplayFilterStageCounts(
            _FILTER_KINDS[type(filters[index])],
            stage.input_count,
            stage.retained_count,
            stage.rejected_count,
        )
        for index, stage in enumerate(result.stages)
    )
    return ReplayFilterCounts(
        result.input_count,
        result.retained_count,
        result.rejected_count,
        stages,
    )
