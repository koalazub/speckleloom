from __future__ import annotations

from collections.abc import Sequence
from dataclasses import dataclass

import numpy as np

from capture_data import EventBatch, TriggerBatch

MAX_SENSOR_COORDINATE = 1 << 16
MAX_SENSOR_PIXELS = 64_000_000
MAX_STATE_SENSOR_PIXELS = 2_097_152
MAX_FILTER_STATE_BYTES = 48 * 1024 * 1024
MAX_NEIGHBOR_RADIUS = 4
MAX_FILTER_COUNT = 5
UINT64_MAX = (1 << 64) - 1
UINT64_SPACE = 1 << 64
_PIXEL_TIMESTAMP_DTYPE = np.dtype([("pixel", "<u8"), ("timestamp_us", "<u8")])


def _validated_integer(value: object, name: str, minimum: int, maximum: int) -> int:
    if isinstance(value, (bool, np.bool_)) or not isinstance(value, (int, np.integer)):
        raise ValueError(f"{name} must be an integer")
    normalized = int(value)
    if not minimum <= normalized <= maximum:
        raise ValueError(f"{name} must be between {minimum} and {maximum}")
    return normalized


@dataclass(frozen=True)
class SensorGeometry:
    width: int
    height: int

    def __post_init__(self) -> None:
        width = _validated_integer(self.width, "sensor width", 1, MAX_SENSOR_COORDINATE)
        height = _validated_integer(
            self.height, "sensor height", 1, MAX_SENSOR_COORDINATE
        )
        if width * height > MAX_SENSOR_PIXELS:
            raise ValueError("sensor geometry exceeds the analysis pixel bound")
        object.__setattr__(self, "width", width)
        object.__setattr__(self, "height", height)

    @property
    def pixel_count(self) -> int:
        return self.width * self.height


@dataclass(frozen=True)
class TemporalRangeFilter:
    start_us: int
    end_us_exclusive: int

    def __post_init__(self) -> None:
        start_us = _validated_integer(self.start_us, "start_us", 0, UINT64_MAX)
        end_us_exclusive = _validated_integer(
            self.end_us_exclusive, "end_us_exclusive", 1, UINT64_SPACE
        )
        if end_us_exclusive <= start_us:
            raise ValueError("end_us_exclusive must be greater than start_us")
        object.__setattr__(self, "start_us", start_us)
        object.__setattr__(self, "end_us_exclusive", end_us_exclusive)


@dataclass(frozen=True)
class SpatialROIFilter:
    x_min: int
    y_min: int
    x_max_exclusive: int
    y_max_exclusive: int

    def __post_init__(self) -> None:
        x_min = _validated_integer(self.x_min, "x_min", 0, MAX_SENSOR_COORDINATE)
        y_min = _validated_integer(self.y_min, "y_min", 0, MAX_SENSOR_COORDINATE)
        x_max_exclusive = _validated_integer(
            self.x_max_exclusive, "x_max_exclusive", 0, MAX_SENSOR_COORDINATE
        )
        y_max_exclusive = _validated_integer(
            self.y_max_exclusive, "y_max_exclusive", 0, MAX_SENSOR_COORDINATE
        )
        if x_max_exclusive <= x_min or y_max_exclusive <= y_min:
            raise ValueError("spatial ROI must have positive width and height")
        object.__setattr__(self, "x_min", x_min)
        object.__setattr__(self, "y_min", y_min)
        object.__setattr__(self, "x_max_exclusive", x_max_exclusive)
        object.__setattr__(self, "y_max_exclusive", y_max_exclusive)


@dataclass(frozen=True)
class PolarityFilter:
    include_on: bool = True
    include_off: bool = True

    def __post_init__(self) -> None:
        if not isinstance(self.include_on, (bool, np.bool_)):
            raise ValueError("include_on must be boolean")
        if not isinstance(self.include_off, (bool, np.bool_)):
            raise ValueError("include_off must be boolean")
        object.__setattr__(self, "include_on", bool(self.include_on))
        object.__setattr__(self, "include_off", bool(self.include_off))


@dataclass(frozen=True)
class PerPixelRefractoryFilter:
    refractory_us: int

    def __post_init__(self) -> None:
        refractory_us = _validated_integer(
            self.refractory_us, "refractory_us", 1, UINT64_MAX
        )
        object.__setattr__(self, "refractory_us", refractory_us)


@dataclass(frozen=True)
class SpatiotemporalNeighborFilter:
    time_window_us: int
    radius_px: int
    min_neighbors: int

    def __post_init__(self) -> None:
        time_window_us = _validated_integer(
            self.time_window_us, "time_window_us", 1, UINT64_MAX
        )
        radius_px = _validated_integer(
            self.radius_px, "radius_px", 1, MAX_NEIGHBOR_RADIUS
        )
        neighbor_limit = (2 * radius_px + 1) ** 2 - 1
        min_neighbors = _validated_integer(
            self.min_neighbors, "min_neighbors", 1, neighbor_limit
        )
        object.__setattr__(self, "time_window_us", time_window_us)
        object.__setattr__(self, "radius_px", radius_px)
        object.__setattr__(self, "min_neighbors", min_neighbors)


FilterSpec = (
    TemporalRangeFilter
    | SpatialROIFilter
    | PolarityFilter
    | PerPixelRefractoryFilter
    | SpatiotemporalNeighborFilter
)


@dataclass(frozen=True)
class FilterStageCounts:
    filter_name: str
    input_count: int
    retained_count: int
    rejected_count: int


@dataclass(frozen=True)
class EventFilterResult:
    events: EventBatch
    triggers: TriggerBatch | None
    input_count: int
    retained_count: int
    rejected_count: int
    stages: tuple[FilterStageCounts, ...]


class _PixelTimestampState:
    def __init__(self, pixel_count: int):
        self.last_timestamp_us = np.zeros(pixel_count, dtype=np.uint64)
        self.seen = np.zeros(pixel_count, dtype=np.bool_)

    @property
    def memory_bytes(self) -> int:
        return self.last_timestamp_us.nbytes + self.seen.nbytes

    def reset(self) -> None:
        self.last_timestamp_us.fill(0)
        self.seen.fill(False)


class _NeighborTimestampState(_PixelTimestampState):
    def __init__(self, pixel_count: int):
        super().__init__(pixel_count)
        self.previous_timestamp_us = np.zeros(pixel_count, dtype=np.uint64)
        self.previous_seen = np.zeros(pixel_count, dtype=np.bool_)

    @property
    def memory_bytes(self) -> int:
        return (
            super().memory_bytes
            + self.previous_timestamp_us.nbytes
            + self.previous_seen.nbytes
        )

    def reset(self) -> None:
        super().reset()
        self.previous_timestamp_us.fill(0)
        self.previous_seen.fill(False)


class EventFilterPipeline:
    def __init__(
        self,
        geometry: SensorGeometry,
        filters: Sequence[FilterSpec] = (),
    ):
        if not isinstance(geometry, SensorGeometry):
            raise TypeError("geometry must be a SensorGeometry")
        self.geometry = geometry
        self._filters: tuple[FilterSpec, ...] = ()
        self._refractory_state: _PixelTimestampState | None = None
        self._neighbor_state: _NeighborTimestampState | None = None
        self._source_generation: int | None = None
        self._last_input_timestamp_us: int | None = None
        self.configure(filters)

    @property
    def filters(self) -> tuple[FilterSpec, ...]:
        return self._filters

    @property
    def state_bytes(self) -> int:
        return sum(
            state.memory_bytes
            for state in (self._refractory_state, self._neighbor_state)
            if state is not None
        )

    def configure(self, filters: Sequence[FilterSpec]) -> None:
        if not isinstance(filters, Sequence):
            raise TypeError("filters must be a finite sequence")
        if len(filters) > MAX_FILTER_COUNT:
            raise ValueError("filter pipeline exceeds the supported filter count")
        normalized = tuple(filters)
        supported_types = (
            TemporalRangeFilter,
            SpatialROIFilter,
            PolarityFilter,
            PerPixelRefractoryFilter,
            SpatiotemporalNeighborFilter,
        )
        seen_types: set[type[object]] = set()
        for filter_spec in normalized:
            if not isinstance(filter_spec, supported_types):
                raise TypeError("pipeline contains an unsupported filter type")
            filter_type = type(filter_spec)
            if filter_type in seen_types:
                raise ValueError("a filter type may appear only once in the pipeline")
            seen_types.add(filter_type)
            if isinstance(filter_spec, SpatialROIFilter) and (
                filter_spec.x_max_exclusive > self.geometry.width
                or filter_spec.y_max_exclusive > self.geometry.height
            ):
                raise ValueError("spatial ROI exceeds sensor geometry")
        has_refractory = any(
            isinstance(filter_spec, PerPixelRefractoryFilter)
            for filter_spec in normalized
        )
        has_neighbor = any(
            isinstance(filter_spec, SpatiotemporalNeighborFilter)
            for filter_spec in normalized
        )
        if (has_refractory or has_neighbor) and (
            self.geometry.pixel_count > MAX_STATE_SENSOR_PIXELS
        ):
            raise ValueError("temporal filters exceed the bounded sensor-state size")
        state_bytes = (
            self.geometry.pixel_count
            * (np.dtype(np.uint64).itemsize + np.dtype(np.bool_).itemsize)
            * (int(has_refractory) + 2 * int(has_neighbor))
        )
        if state_bytes > MAX_FILTER_STATE_BYTES:
            raise ValueError("filter temporal state exceeds its byte budget")
        refractory_state = (
            _PixelTimestampState(self.geometry.pixel_count) if has_refractory else None
        )
        neighbor_state = (
            _NeighborTimestampState(self.geometry.pixel_count) if has_neighbor else None
        )
        self._filters = normalized
        self._refractory_state = refractory_state
        self._neighbor_state = neighbor_state
        self.reset()

    def reset(self, *, source_generation: int | None = None) -> None:
        if source_generation is not None:
            source_generation = _validated_integer(
                source_generation, "source_generation", 0, UINT64_MAX
            )
        self._source_generation = source_generation
        self._last_input_timestamp_us = None
        for state in (self._refractory_state, self._neighbor_state):
            if state is not None:
                state.reset()

    def apply(
        self,
        events: EventBatch,
        *,
        source_generation: int,
        seek: bool = False,
        triggers: TriggerBatch | None = None,
    ) -> EventFilterResult:
        generation = _validated_integer(
            source_generation, "source_generation", 0, UINT64_MAX
        )
        if not isinstance(seek, (bool, np.bool_)):
            raise ValueError("seek must be boolean")
        if not isinstance(events, EventBatch):
            raise TypeError("events must be a capture_data.EventBatch")
        if triggers is not None and not isinstance(triggers, TriggerBatch):
            raise TypeError("triggers must be a capture_data.TriggerBatch or None")
        self._validate_batch(events)
        timestamps = np.asarray(events.t, dtype=np.uint64)
        moved_backwards = bool(
            timestamps.size
            and self._last_input_timestamp_us is not None
            and int(timestamps[0]) < self._last_input_timestamp_us
        )
        generation_changed = (
            self._source_generation is not None
            and generation != self._source_generation
        )
        if seek or generation_changed or moved_backwards:
            self.reset(source_generation=generation)
        else:
            self._source_generation = generation
        input_count = events.count
        current = events
        stage_counts: list[FilterStageCounts] = []
        for filter_spec in self._filters:
            stage_input_count = current.count
            mask = self._filter_mask(filter_spec, current)
            current = _select_events(current, mask)
            retained_count = current.count
            stage_counts.append(
                FilterStageCounts(
                    type(filter_spec).__name__,
                    stage_input_count,
                    retained_count,
                    stage_input_count - retained_count,
                )
            )
        if timestamps.size:
            self._last_input_timestamp_us = int(timestamps[-1])
        return EventFilterResult(
            current,
            triggers,
            input_count,
            current.count,
            input_count - current.count,
            tuple(stage_counts),
        )

    def _validate_batch(self, events: EventBatch) -> None:
        arrays = (events.t, events.x, events.y, events.on)
        if any(not isinstance(array, np.ndarray) for array in arrays):
            raise ValueError("event fields must remain NumPy arrays")
        if len({len(array) for array in arrays}) != 1:
            raise ValueError("event fields have inconsistent lengths")
        if any(array.dtype.kind not in "iu" for array in arrays[:3]):
            raise ValueError("event timestamps and coordinates must be integers")
        if events.on.dtype.kind not in "biu":
            raise ValueError("event polarity must be boolean or integer")
        if events.t.size and (
            np.any(events.t < 0) or np.any(events.t[1:] < events.t[:-1])
        ):
            raise ValueError("event timestamps must be nonnegative and nondecreasing")
        if events.x.size and (
            np.any(events.x < 0)
            or np.any(events.x > MAX_SENSOR_COORDINATE - 1)
            or np.any(events.y < 0)
            or np.any(events.y > MAX_SENSOR_COORDINATE - 1)
        ):
            raise ValueError("event coordinates exceed the uint16 sensor range")
        if events.on.size and not np.isin(events.on, (0, 1, False, True)).all():
            raise ValueError("event polarity must be 0 or 1")
        if events.x.size and (
            np.any(events.x >= self.geometry.width)
            or np.any(events.y >= self.geometry.height)
        ):
            raise ValueError("event coordinates exceed sensor geometry")

    def _filter_mask(self, filter_spec: FilterSpec, events: EventBatch) -> np.ndarray:
        timestamps = np.asarray(events.t, dtype=np.uint64)
        xs = np.asarray(events.x, dtype=np.int64)
        ys = np.asarray(events.y, dtype=np.int64)
        if isinstance(filter_spec, TemporalRangeFilter):
            lower_bound = timestamps >= np.uint64(filter_spec.start_us)
            if filter_spec.end_us_exclusive == UINT64_SPACE:
                return lower_bound
            return lower_bound & (timestamps < np.uint64(filter_spec.end_us_exclusive))
        if isinstance(filter_spec, SpatialROIFilter):
            return (
                (xs >= filter_spec.x_min)
                & (xs < filter_spec.x_max_exclusive)
                & (ys >= filter_spec.y_min)
                & (ys < filter_spec.y_max_exclusive)
            )
        if isinstance(filter_spec, PolarityFilter):
            polarity = np.asarray(events.on, dtype=np.bool_)
            return (polarity & filter_spec.include_on) | (
                ~polarity & filter_spec.include_off
            )
        if isinstance(filter_spec, PerPixelRefractoryFilter):
            if self._refractory_state is None:
                raise RuntimeError("refractory state is not configured")
            return self._refractory_mask(events, timestamps, xs, ys, filter_spec)
        if isinstance(filter_spec, SpatiotemporalNeighborFilter):
            if self._neighbor_state is None:
                raise RuntimeError("neighbor state is not configured")
            return self._neighbor_mask(events, timestamps, xs, ys, filter_spec)
        raise TypeError("pipeline contains an unsupported filter type")

    def _refractory_mask(
        self,
        events: EventBatch,
        timestamps: np.ndarray,
        xs: np.ndarray,
        ys: np.ndarray,
        filter_spec: PerPixelRefractoryFilter,
    ) -> np.ndarray:
        count = events.count
        if count == 0:
            return np.empty(0, dtype=np.bool_)
        state = self._refractory_state
        if state is None:
            raise RuntimeError("refractory state is not configured")
        pixel_ids = ys * self.geometry.width + xs
        order = np.lexsort((timestamps, pixel_ids))
        ordered_pixels = pixel_ids[order]
        ordered_timestamps = timestamps[order]
        group_starts = np.empty(count, dtype=np.bool_)
        group_starts[0] = True
        group_starts[1:] = ordered_pixels[1:] != ordered_pixels[:-1]
        previous_timestamps = np.empty(count, dtype=np.uint64)
        previous_seen = np.empty(count, dtype=np.bool_)
        first_indices = np.flatnonzero(group_starts)
        first_pixels = ordered_pixels[first_indices]
        previous_timestamps[first_indices] = state.last_timestamp_us[first_pixels]
        previous_seen[first_indices] = state.seen[first_pixels]
        within_group = ~group_starts
        within_indices = np.flatnonzero(within_group)
        previous_timestamps[within_indices] = ordered_timestamps[within_indices - 1]
        previous_seen[within_indices] = True
        retained_sorted = ~previous_seen
        eligible_indices = np.flatnonzero(previous_seen)
        retained_sorted[eligible_indices] = ordered_timestamps[
            eligible_indices
        ] - previous_timestamps[eligible_indices] >= np.uint64(
            filter_spec.refractory_us
        )
        keep = np.empty(count, dtype=np.bool_)
        keep[order] = retained_sorted
        group_ends = np.empty(count, dtype=np.bool_)
        group_ends[:-1] = ordered_pixels[:-1] != ordered_pixels[1:]
        group_ends[-1] = True
        last_indices = np.flatnonzero(group_ends)
        last_pixels = ordered_pixels[last_indices]
        state.last_timestamp_us[last_pixels] = ordered_timestamps[last_indices]
        state.seen[last_pixels] = True
        return keep

    def _neighbor_mask(
        self,
        events: EventBatch,
        timestamps: np.ndarray,
        xs: np.ndarray,
        ys: np.ndarray,
        filter_spec: SpatiotemporalNeighborFilter,
    ) -> np.ndarray:
        count = events.count
        if count == 0:
            return np.empty(0, dtype=np.bool_)
        state = self._neighbor_state
        if state is None:
            raise RuntimeError("neighbor state is not configured")
        pixel_ids = ys * self.geometry.width + xs
        history_keys = np.empty(count, dtype=_PIXEL_TIMESTAMP_DTYPE)
        history_keys["pixel"] = pixel_ids
        history_keys["timestamp_us"] = timestamps
        history_keys.sort(order=("pixel", "timestamp_us"), kind="stable")
        keep = np.zeros(count, dtype=np.bool_)
        neighbor_counts = np.zeros(count, dtype=np.uint8)
        radius = filter_spec.radius_px
        time_window = np.uint64(filter_spec.time_window_us)
        for delta_y in range(-radius, radius + 1):
            for delta_x in range(-radius, radius + 1):
                if delta_x == 0 and delta_y == 0:
                    continue
                neighbor_x = xs + delta_x
                neighbor_y = ys + delta_y
                in_sensor = (
                    (neighbor_x >= 0)
                    & (neighbor_x < self.geometry.width)
                    & (neighbor_y >= 0)
                    & (neighbor_y < self.geometry.height)
                )
                neighbor_ids = np.zeros(count, dtype=np.uint64)
                valid_indices = np.flatnonzero(in_sensor)
                neighbor_ids[valid_indices] = (
                    neighbor_y[valid_indices] * self.geometry.width
                    + neighbor_x[valid_indices]
                )
                query_keys = np.empty(count, dtype=_PIXEL_TIMESTAMP_DTYPE)
                query_keys["pixel"] = neighbor_ids
                query_keys["timestamp_us"] = timestamps
                positions = np.searchsorted(history_keys, query_keys, side="left")
                prior_positions = np.maximum(positions - 1, 0)
                batch_pixels = history_keys["pixel"][prior_positions]
                batch_timestamps = history_keys["timestamp_us"][prior_positions]
                has_batch_neighbor = (
                    in_sensor
                    & (positions > 0)
                    & (batch_pixels == neighbor_ids)
                    & ((timestamps - batch_timestamps) <= time_window)
                )
                state_seen = state.seen[neighbor_ids]
                state_timestamps = state.last_timestamp_us[neighbor_ids]
                equal_timestamp = state_seen & (state_timestamps == timestamps)
                state_timestamps = np.where(
                    equal_timestamp,
                    state.previous_timestamp_us[neighbor_ids],
                    state_timestamps,
                )
                state_seen = np.where(
                    equal_timestamp, state.previous_seen[neighbor_ids], state_seen
                )
                has_state_neighbor = (
                    in_sensor
                    & state_seen
                    & (state_timestamps < timestamps)
                    & ((timestamps - state_timestamps) <= time_window)
                )
                neighbor_counts += (has_batch_neighbor | has_state_neighbor).astype(
                    np.uint8
                )
        keep[:] = neighbor_counts >= filter_spec.min_neighbors
        group_ends = np.empty(count, dtype=np.bool_)
        ordered_pixels = history_keys["pixel"]
        group_ends[:-1] = ordered_pixels[:-1] != ordered_pixels[1:]
        group_ends[-1] = True
        last_indices = np.flatnonzero(group_ends)
        last_pixels = ordered_pixels[last_indices]
        last_timestamps = history_keys["timestamp_us"][last_indices]
        advanced = (~state.seen[last_pixels]) | (
            state.last_timestamp_us[last_pixels] < last_timestamps
        )
        advanced_pixels = last_pixels[advanced]
        state.previous_timestamp_us[advanced_pixels] = state.last_timestamp_us[
            advanced_pixels
        ]
        state.previous_seen[advanced_pixels] = state.seen[advanced_pixels]
        prior_positions = (
            np.searchsorted(history_keys, history_keys[last_indices], side="left") - 1
        )
        has_batch_previous = (prior_positions >= 0) & (
            ordered_pixels[np.maximum(prior_positions, 0)] == last_pixels
        )
        prior_pixels = last_pixels[has_batch_previous]
        state.previous_timestamp_us[prior_pixels] = history_keys["timestamp_us"][
            prior_positions[has_batch_previous]
        ]
        state.previous_seen[prior_pixels] = True
        state.last_timestamp_us[last_pixels] = last_timestamps
        state.seen[last_pixels] = True
        return keep


def _select_events(events: EventBatch, mask: np.ndarray) -> EventBatch:
    if mask.shape != (events.count,):
        raise ValueError("filter mask does not match the event batch")
    if bool(np.all(mask)):
        return events
    return EventBatch(events.t[mask], events.x[mask], events.y[mask], events.on[mask])
