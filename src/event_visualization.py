from __future__ import annotations

import math
from collections import deque
from dataclasses import dataclass

import numpy as np

DEFAULT_DISPLAY_WINDOW_US = 50_000
DEFAULT_RATE_BIN_US = 10_000
DEFAULT_VISIBLE_HISTORY_US = 1_000_000
DEFAULT_XYT_WINDOW_US = 400_000
DEFAULT_XYT_POINT_LIMIT = 4096
MAX_DISPLAY_EDGE = 640
MAX_HISTORY_EVENTS = 1_000_000
MAX_TRIGGER_HISTORY = 4096
MAX_SENSOR_PIXELS = 2_097_152
MAX_REPRESENTATION_BYTES = 192 * 1024 * 1024
EVENT_DTYPE = np.dtype([("t", "<u8"), ("x", "<u2"), ("y", "<u2"), ("on", "u1")])


@dataclass(frozen=True)
class VisualizationConfig:
    display_window_us: int = DEFAULT_DISPLAY_WINDOW_US
    rate_bin_us: int = DEFAULT_RATE_BIN_US
    visible_history_us: int = DEFAULT_VISIBLE_HISTORY_US
    xyt_window_us: int = DEFAULT_XYT_WINDOW_US
    xyt_point_limit: int = DEFAULT_XYT_POINT_LIMIT
    history_event_limit: int = MAX_HISTORY_EVENTS

    def __post_init__(self) -> None:
        if (
            self.display_window_us <= 0
            or self.rate_bin_us <= 0
            or self.visible_history_us <= 0
        ):
            raise ValueError("visualization windows must be positive")
        if (
            self.xyt_window_us <= 0
            or not 1 <= self.xyt_point_limit <= DEFAULT_XYT_POINT_LIMIT
        ):
            raise ValueError(
                "XY-time window and point limit are outside the bounded range"
            )
        if not 1 <= self.history_event_limit <= MAX_HISTORY_EVENTS:
            raise ValueError(
                "visualization history exceeds the one-million-event bound"
            )


@dataclass(frozen=True)
class VisualizationFrame:
    sensor_time_us: int
    width: int
    height: int
    count_on: np.ndarray
    count_off: np.ndarray
    age_on_ms: np.ndarray
    age_off_ms: np.ndarray
    points_xyz: np.ndarray
    points_rgb: np.ndarray
    point_anchor_us: int
    point_window_start_us: int
    point_window_end_us: int
    point_raw_events: int
    point_sampled_events: int
    point_slab_clipped: bool
    window_events: int
    history_events: int
    history_evicted_events: int
    memory_bytes: int


def activity_rgb(frame: VisualizationFrame) -> np.ndarray:
    count_on = np.log1p(frame.count_on.astype(np.float32)) / np.float32(
        math.log1p(255.0)
    )
    count_off = np.log1p(frame.count_off.astype(np.float32)) / np.float32(
        math.log1p(255.0)
    )
    count_on = np.clip(count_on, 0.0, 1.0)
    count_off = np.clip(count_off, 0.0, 1.0)
    image = np.empty((frame.height, frame.width, 3), dtype=np.uint8)
    image[..., 0] = np.rint(count_on * 255.0).astype(np.uint8)
    image[..., 1] = np.rint(
        np.minimum(1.0, count_on * (165.0 / 255.0) + count_off * (210.0 / 255.0))
        * 255.0
    ).astype(np.uint8)
    image[..., 2] = np.rint(count_off * 255.0).astype(np.uint8)
    return image


def age_rgb(
    frame: VisualizationFrame, display_window_us: int = DEFAULT_DISPLAY_WINDOW_US
) -> np.ndarray:
    on_valid = frame.age_on_ms >= 0.0
    off_valid = frame.age_off_ms >= 0.0
    on = np.where(
        on_valid,
        np.clip(1.0 - frame.age_on_ms / (display_window_us / 1000.0), 0.0, 1.0),
        0.0,
    )
    off = np.where(
        off_valid,
        np.clip(1.0 - frame.age_off_ms / (display_window_us / 1000.0), 0.0, 1.0),
        0.0,
    )
    image = np.empty((frame.height, frame.width, 3), dtype=np.uint8)
    image[..., 0] = np.rint(on * 255.0).astype(np.uint8)
    image[..., 1] = np.rint(
        np.minimum(1.0, on * (165.0 / 255.0) + off * (210.0 / 255.0)) * 255.0
    ).astype(np.uint8)
    image[..., 2] = np.rint(off * 255.0).astype(np.uint8)
    return image


class EventVisualization:
    def __init__(
        self,
        sensor_width: int,
        sensor_height: int,
        config: VisualizationConfig | None = None,
    ):
        if (
            sensor_width <= 0
            or sensor_height <= 0
            or sensor_width * sensor_height > MAX_SENSOR_PIXELS
        ):
            raise ValueError(
                "sensor geometry is outside the bounded visualization range"
            )
        self.sensor_width = sensor_width
        self.sensor_height = sensor_height
        self.config = config or VisualizationConfig()
        self.width = max(
            1,
            int(
                sensor_width
                * min(
                    1.0,
                    MAX_DISPLAY_EDGE / sensor_width,
                    MAX_DISPLAY_EDGE / sensor_height,
                )
            ),
        )
        self.height = max(
            1,
            int(
                sensor_height
                * min(
                    1.0,
                    MAX_DISPLAY_EDGE / sensor_width,
                    MAX_DISPLAY_EDGE / sensor_height,
                )
            ),
        )
        self._last_on = np.zeros((sensor_height, sensor_width), dtype=np.uint64)
        self._last_off = np.zeros((sensor_height, sensor_width), dtype=np.uint64)
        self._seen_on = np.zeros((sensor_height, sensor_width), dtype=np.bool_)
        self._seen_off = np.zeros((sensor_height, sensor_width), dtype=np.bool_)
        self._history: deque[np.ndarray] = deque()
        self._history_events = 0
        self._history_floor_us = 0
        self._triggers: deque[tuple[int, int, bool]] = deque()
        self._last_trigger_timestamp_us: int | None = None
        self._last_event_timestamp_us: int | None = None
        self._latest_sensor_time_us = 0
        self.total_events_aggregated = 0
        self.history_evicted_events = 0
        self.trigger_history_evicted = 0
        self._x_targets = (
            np.arange(sensor_width, dtype=np.int64) * self.width
        ) // sensor_width
        self._y_targets = (
            np.arange(sensor_height, dtype=np.int64) * self.height
        ) // sensor_height

    @property
    def history_events(self) -> int:
        return self._history_events

    @property
    def memory_bytes(self) -> int:
        planes = (
            self._last_on.nbytes
            + self._last_off.nbytes
            + self._seen_on.nbytes
            + self._seen_off.nbytes
        )
        planes += self._x_targets.nbytes + self._y_targets.nbytes
        history = sum(batch.nbytes for batch in self._history)
        return planes + history + len(self._triggers) * 64

    def add_events(self, events: object) -> None:
        count = int(getattr(events, "count"))
        if count == 0:
            return
        times = np.asarray(getattr(events, "t"), dtype=np.uint64)
        xs = np.asarray(getattr(events, "x"), dtype=np.int64)
        ys = np.asarray(getattr(events, "y"), dtype=np.int64)
        polarities = np.asarray(getattr(events, "on"), dtype=np.uint8)
        if not (len(times) == len(xs) == len(ys) == len(polarities) == count):
            raise ValueError("event fields have inconsistent lengths")
        if np.any(xs >= self.sensor_width) or np.any(ys >= self.sensor_height):
            raise ValueError("event coordinates exceed fixed sensor geometry")
        if np.any(times[1:] < times[:-1]):
            raise ValueError("event timestamps must be nondecreasing")
        if (
            self._last_event_timestamp_us is not None
            and int(times[0]) < self._last_event_timestamp_us
        ):
            raise ValueError("event timestamps regressed across visualization batches")
        if np.any(polarities > 1):
            raise ValueError("event polarity must be 0 or 1")
        packed = np.empty(count, dtype=EVENT_DTYPE)
        packed["t"] = times
        packed["x"] = xs
        packed["y"] = ys
        packed["on"] = polarities
        flat = ys * self.sensor_width + xs
        on_mask = polarities.astype(bool, copy=False)
        np.maximum.at(self._last_on.reshape(-1), flat[on_mask], times[on_mask])
        np.maximum.at(self._last_off.reshape(-1), flat[~on_mask], times[~on_mask])
        self._seen_on.reshape(-1)[flat[on_mask]] = True
        self._seen_off.reshape(-1)[flat[~on_mask]] = True
        self._last_event_timestamp_us = int(times[-1])
        self._latest_sensor_time_us = max(self._latest_sensor_time_us, int(times[-1]))
        self.total_events_aggregated += count
        if len(packed) > self.config.history_event_limit:
            lost = len(packed) - self.config.history_event_limit
            self.history_evicted_events += lost
            self._history_floor_us = max(
                self._history_floor_us, int(times[lost - 1]) + 1
            )
            packed = packed[-self.config.history_event_limit :].copy()
        self._history.append(packed)
        self._history_events += len(packed)
        self._trim_history()

    def add_triggers(self, triggers: object) -> None:
        count = int(getattr(triggers, "count"))
        if count == 0:
            return
        times = np.asarray(getattr(triggers, "t"), dtype=np.uint64)
        ids = np.asarray(getattr(triggers, "ids"), dtype=np.uint8)
        rising = np.asarray(getattr(triggers, "rising"), dtype=np.bool_)
        if not (len(times) == len(ids) == len(rising) == count):
            raise ValueError("trigger fields have inconsistent lengths")
        if np.any(times[1:] < times[:-1]):
            raise ValueError("trigger timestamps must be nondecreasing")
        if (
            self._last_trigger_timestamp_us is not None
            and int(times[0]) < self._last_trigger_timestamp_us
        ):
            raise ValueError(
                "trigger timestamps regressed across visualization batches"
            )
        for timestamp, channel, is_rising in zip(times, ids, rising):
            self._triggers.append((int(timestamp), int(channel), bool(is_rising)))
        self._last_trigger_timestamp_us = int(times[-1])
        self._latest_sensor_time_us = max(self._latest_sensor_time_us, int(times[-1]))
        while len(self._triggers) > MAX_TRIGGER_HISTORY:
            self._triggers.popleft()
            self.trigger_history_evicted += 1
        cutoff = max(0, self._latest_sensor_time_us - self.config.visible_history_us)
        while self._triggers and self._triggers[0][0] < cutoff:
            self._triggers.popleft()
        self._trim_history()

    def clear_spatial(self) -> None:
        if self._history:
            self._history_floor_us = max(
                self._history_floor_us, self._latest_sensor_time_us + 1
            )
        self._history.clear()
        self._history_events = 0
        self._last_on.fill(0)
        self._last_off.fill(0)
        self._seen_on.fill(False)
        self._seen_off.fill(False)
        self._last_event_timestamp_us = None

    def render(
        self, sensor_time_us: int | None = None, include_cloud: bool = True
    ) -> VisualizationFrame:
        now_us = max(self._latest_sensor_time_us, int(sensor_time_us or 0))
        self._latest_sensor_time_us = now_us
        cutoff = max(0, now_us - self.config.display_window_us)
        full_on = np.zeros((self.sensor_height, self.sensor_width), dtype=np.uint32)
        full_off = np.zeros_like(full_on)
        window_events = 0
        for batch in self._history:
            times = batch["t"]
            selected = times > cutoff
            if not np.any(selected):
                continue
            pixels = (
                batch["y"][selected].astype(np.int64) * self.sensor_width
                + batch["x"][selected]
            )
            polarities = batch["on"][selected].astype(bool, copy=False)
            if np.any(polarities):
                full_on.reshape(-1)[:] += np.bincount(
                    pixels[polarities], minlength=self.sensor_width * self.sensor_height
                ).astype(np.uint32)
            if np.any(~polarities):
                full_off.reshape(-1)[:] += np.bincount(
                    pixels[~polarities],
                    minlength=self.sensor_width * self.sensor_height,
                ).astype(np.uint32)
            window_events += len(pixels)
        count_on = self._downscale_counts(full_on)
        count_off = self._downscale_counts(full_off)
        age_on = self._downscale_ages(self._last_on, self._seen_on, now_us)
        age_off = self._downscale_ages(self._last_off, self._seen_off, now_us)
        points, point_colors, anchor_us, start_us, end_us, raw_points, slab_clipped = (
            self._spacetime_points(now_us)
            if include_cloud
            else (
                np.empty((0, 3), dtype=np.float32),
                np.empty((0, 3), dtype=np.uint8),
                now_us,
                now_us,
                now_us,
                0,
                False,
            )
        )
        arrays = (count_on, count_off, age_on, age_off, points, point_colors)
        frame_bytes = (
            sum(array.nbytes for array in arrays) + 2 * self.width * self.height * 3
        )
        memory_bytes = self.memory_bytes + frame_bytes
        if memory_bytes > MAX_REPRESENTATION_BYTES:
            raise MemoryError(
                "visualization representation exceeded its fixed memory budget"
            )
        return VisualizationFrame(
            now_us,
            self.width,
            self.height,
            count_on,
            count_off,
            age_on,
            age_off,
            points,
            point_colors,
            anchor_us,
            start_us,
            end_us,
            raw_points,
            len(points),
            slab_clipped,
            window_events,
            self._history_events,
            self.history_evicted_events,
            memory_bytes,
        )

    def _trim_history(self) -> None:
        retained_window_us = (
            self.config.visible_history_us + self.config.xyt_window_us // 2
        )
        cutoff = max(0, self._latest_sensor_time_us - retained_window_us)
        while self._history:
            batch = self._history[0]
            expired = int(np.searchsorted(batch["t"], cutoff, side="left"))
            if expired == 0:
                break
            self._history_floor_us = max(
                self._history_floor_us, int(batch["t"][expired - 1]) + 1
            )
            if expired == len(batch):
                self._history.popleft()
                self._history_events -= expired
            else:
                self._history[0] = batch[expired:].copy()
                self._history_events -= expired
                break
        while self._history_events > self.config.history_event_limit:
            excess = self._history_events - self.config.history_event_limit
            batch = self._history[0]
            removed = min(excess, len(batch))
            self._history_floor_us = max(
                self._history_floor_us, int(batch[removed - 1]["t"]) + 1
            )
            if removed == len(batch):
                self._history.popleft()
            else:
                self._history[0] = batch[removed:].copy()
            self._history_events -= removed
            self.history_evicted_events += removed

    def _downscale_counts(self, counts: np.ndarray) -> np.ndarray:
        if self.width == self.sensor_width and self.height == self.sensor_height:
            return counts.copy()
        target = (
            self._y_targets[:, None] * self.width + self._x_targets[None, :]
        ).reshape(-1)
        reduced = np.bincount(
            target, weights=counts.reshape(-1), minlength=self.width * self.height
        )
        return reduced.reshape(self.height, self.width).astype(np.uint32)

    def _downscale_ages(
        self, timestamps: np.ndarray, seen: np.ndarray, now_us: int
    ) -> np.ndarray:
        delta = now_us - timestamps
        valid = seen & (timestamps <= now_us) & (delta < self.config.display_window_us)
        ages = np.full((self.sensor_height, self.sensor_width), -1.0, dtype=np.float32)
        ages[valid] = delta[valid].astype(np.float64).astype(np.float32) / 1000.0
        if self.width == self.sensor_width and self.height == self.sensor_height:
            return ages
        target = (
            self._y_targets[:, None] * self.width + self._x_targets[None, :]
        ).reshape(-1)
        flat_ages = ages.reshape(-1)
        present = flat_ages >= 0.0
        minimum = np.full(self.width * self.height, np.inf, dtype=np.float32)
        np.minimum.at(minimum, target[present], flat_ages[present])
        result = np.full(self.width * self.height, -1.0, dtype=np.float32)
        valid_output = np.isfinite(minimum)
        result[valid_output] = minimum[valid_output]
        return result.reshape(self.height, self.width)

    def _spacetime_points(
        self, now_us: int
    ) -> tuple[np.ndarray, np.ndarray, int, int, int, int, bool]:
        rising = [
            timestamp
            for timestamp, _channel, is_rising in self._triggers
            if is_rising
            and timestamp <= now_us
            and now_us - timestamp <= self.config.visible_history_us
        ]
        if rising:
            anchor_us = rising[-1]
            half = self.config.xyt_window_us // 2
            start_us = max(0, anchor_us - half)
            end_us = anchor_us + (self.config.xyt_window_us - half)
        else:
            anchor_us = now_us
            start_us = max(0, now_us - self.config.xyt_window_us)
            end_us = now_us
        if start_us < self._history_floor_us:
            return (
                np.empty((0, 3), dtype=np.float32),
                np.empty((0, 3), dtype=np.uint8),
                anchor_us,
                start_us,
                end_us,
                0,
                True,
            )
        candidate_parts = []
        for batch in self._history:
            times = batch["t"]
            selected = (times >= start_us) & (times <= min(now_us, end_us))
            if np.any(selected):
                candidate_parts.append(batch[selected])
        if not candidate_parts:
            return (
                np.empty((0, 3), dtype=np.float32),
                np.empty((0, 3), dtype=np.uint8),
                anchor_us,
                start_us,
                end_us,
                0,
                False,
            )
        candidates = np.concatenate(candidate_parts)
        raw_count = len(candidates)
        if raw_count > self.config.xyt_point_limit:
            selection = np.linspace(
                0, raw_count - 1, self.config.xyt_point_limit, dtype=np.int64
            )
            candidates = candidates[selection]
        positions = np.empty((len(candidates), 3), dtype=np.float32)
        positions[:, 0] = candidates["x"]
        positions[:, 1] = candidates["y"]
        positions[:, 2] = (candidates["t"].astype(np.float64) - anchor_us) / 1000.0
        colors = np.empty((len(candidates), 3), dtype=np.uint8)
        positive = candidates["on"].astype(bool, copy=False)
        colors[positive] = [255, 165, 0]
        colors[~positive] = [0, 210, 255]
        return positions, colors, anchor_us, start_us, end_us, raw_count, False
