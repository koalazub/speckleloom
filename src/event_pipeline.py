from __future__ import annotations

from dataclasses import dataclass

import numpy as np

MAX_SENSOR_PIXELS = 64_000_000
MAX_PREVIEW_EDGE = 640
MAX_ACCUMULATION_MS = 10_000


@dataclass(frozen=True)
class Frame:
    width: int
    height: int
    sequence: int
    sensor_width: int
    sensor_height: int
    sensor_clock_us: int
    pixels: bytes


class EventPipeline:
    def __init__(self, sensor_width: int, sensor_height: int, accumulation_ms: int):
        if not (1 <= sensor_width and 1 <= sensor_height):
            raise ValueError("sensor dimensions must be positive")
        if sensor_width * sensor_height > MAX_SENSOR_PIXELS:
            raise ValueError("sensor dimensions exceed safety limit")
        if not (1 <= accumulation_ms <= MAX_ACCUMULATION_MS):
            raise ValueError("accumulation-ms must be between 1 and 10000")
        scale = min(
            1.0, MAX_PREVIEW_EDGE / sensor_width, MAX_PREVIEW_EDGE / sensor_height
        )
        self.width = max(1, int(sensor_width * scale))
        self.height = max(1, int(sensor_height * scale))
        self.sensor_width = sensor_width
        self.sensor_height = sensor_height
        self.window_us = accumulation_ms * 1000
        self.bucket_us = max(1, self.window_us // 10)
        self.bucket_count = max(
            1, (self.window_us + self.bucket_us - 1) // self.bucket_us
        )
        cells = self.width * self.height
        self._positive = np.zeros((self.bucket_count, cells), dtype=np.uint32)
        self._negative = np.zeros_like(self._positive)
        self._last_bucket: int | None = None
        self._latest_t = 0
        self._sequence = 0

    def reset(self) -> None:
        self._positive.fill(0)
        self._negative.fill(0)
        self._last_bucket = None
        self._latest_t = 0

    def configure_window(self, accumulation_ms: int) -> None:
        if not (1 <= accumulation_ms <= MAX_ACCUMULATION_MS):
            raise ValueError("accumulation-ms must be between 1 and 10000")
        window_us = accumulation_ms * 1000
        if window_us == self.window_us:
            return
        self.window_us = window_us
        self.bucket_us = max(1, self.window_us // 10)
        self.bucket_count = max(
            1, (self.window_us + self.bucket_us - 1) // self.bucket_us
        )
        cells = self.width * self.height
        self._positive = np.zeros((self.bucket_count, cells), dtype=np.uint32)
        self._negative = np.zeros_like(self._positive)
        self._last_bucket = None

    def update(self, t: object, x: object, y: object, on: object) -> None:
        ts = np.asarray(t, dtype=np.int64).reshape(-1)
        xs = np.asarray(x, dtype=np.int64).reshape(-1)
        ys = np.asarray(y, dtype=np.int64).reshape(-1)
        polarity = np.asarray(on).reshape(-1)
        if not (len(ts) == len(xs) == len(ys) == len(polarity)):
            raise ValueError("event field arrays have inconsistent lengths")
        if polarity.size and not np.isin(polarity, (0, 1, False, True)).all():
            raise ValueError("event polarity values must be 0/1")
        cells = self.width * self.height
        if len(ts):
            if (
                np.any(ts < 0)
                or np.any(xs < 0)
                or np.any(xs >= self.sensor_width)
                or np.any(ys < 0)
                or np.any(ys >= self.sensor_height)
            ):
                raise ValueError("event timestamp or coordinates outside sensor range")
            if np.any(ts[1:] < ts[:-1]):
                raise ValueError("event timestamps must be nondecreasing")
            self._latest_t = max(self._latest_t, int(ts[-1]))
            buckets = ts // self.bucket_us
            unique = np.unique(buckets)
            for bucket in unique:
                b = int(bucket)
                if self._last_bucket is None:
                    self._last_bucket = b
                elif b > self._last_bucket:
                    advance = min(b - self._last_bucket, self.bucket_count)
                    if advance == self.bucket_count:
                        self._positive.fill(0)
                        self._negative.fill(0)
                    else:
                        for step in range(1, advance + 1):
                            slot = (self._last_bucket + step) % self.bucket_count
                            self._positive[slot].fill(0)
                            self._negative[slot].fill(0)
                    self._last_bucket = b
                selected = buckets == b
                px = (xs[selected] * self.width) // self.sensor_width
                py = (ys[selected] * self.height) // self.sensor_height
                ids = py * self.width + px
                pol = polarity[selected].astype(bool, copy=False)
                self._positive[b % self.bucket_count] += np.bincount(
                    ids[pol], minlength=cells
                ).astype(np.uint32)
                self._negative[b % self.bucket_count] += np.bincount(
                    ids[~pol], minlength=cells
                ).astype(np.uint32)

    def add(self, t: object, x: object, y: object, on: object) -> Frame:
        self.update(t, x, y, on)
        return self.frame()

    def frame(self) -> Frame:
        positive = self._positive.sum(axis=0, dtype=np.uint64)
        negative = self._negative.sum(axis=0, dtype=np.uint64)
        pixels = np.zeros(self.width * self.height, dtype=np.uint8)
        pixels[positive > negative] = 1
        pixels[negative > positive] = 2
        self._sequence += 1
        return Frame(
            self.width,
            self.height,
            self._sequence,
            self.sensor_width,
            self.sensor_height,
            self._latest_t,
            pixels.tobytes(),
        )
