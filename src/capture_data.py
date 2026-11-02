from __future__ import annotations

import os
import queue
import struct
import threading
import time
from collections.abc import Iterator
from dataclasses import dataclass, fields
from pathlib import Path

import numpy as np
from mcap.writer import CompressionType, Writer

from binding_bootstrap import Source
from capture_protocol import DeviceInfo, encode_finished, encode_ready
from recording_configuration import (
    RecordingConfigurationSnapshot,
    unavailable_recording_configuration,
)

MAX_BATCH_EVENTS = 200_000
MAX_RETAINED_ENCODED_PAYLOAD_BUDGET_BYTES = 32 * 1024 * 1024
MAX_QUEUE_BYTES = MAX_RETAINED_ENCODED_PAYLOAD_BUDGET_BYTES
MCAP_CHUNK_SIZE = 1024 * 1024
REPLAY_MAX_CHUNK_BYTES = 8 * 1024 * 1024
MCAP_MESSAGE_RECORD_OVERHEAD_BYTES = 31
MCAP_CHUNK_OVERHEAD_RESERVE_BYTES = 1024
MAX_MCAP_MESSAGE_PAYLOAD_BYTES = (
    REPLAY_MAX_CHUNK_BYTES
    - MCAP_CHUNK_SIZE
    - MCAP_MESSAGE_RECORD_OVERHEAD_BYTES
    - MCAP_CHUNK_OVERHEAD_RESERVE_BYTES
    - 1
)
RATE_WINDOW_US = 10_000
EVENT_DTYPE = np.dtype(
    [("dt_us", "<u4"), ("x", "<u2"), ("y", "<u2"), ("polarity", "u1"), ("pad", "u1")]
)
TRIGGER_DTYPE = np.dtype([("t_us", "<u8"), ("id", "u1"), ("rising", "u1")])
RATE_DTYPE = np.dtype(
    [
        ("center", "<u8"),
        ("total", "<f4"),
        ("on", "<f4"),
        ("off", "<f4"),
        ("trigger", "<f4"),
    ]
)


MAX_PARTITIONED_MCAP_MESSAGE_PAYLOAD_BYTES = max(
    16 + MAX_BATCH_EVENTS * EVENT_DTYPE.itemsize,
    8 + MAX_BATCH_EVENTS * TRIGGER_DTYPE.itemsize,
    8 + MAX_BATCH_EVENTS * RATE_DTYPE.itemsize,
)
MAX_WRITER_BUFFER_RESERVE_BYTES = (
    MCAP_CHUNK_SIZE
    + MAX_PARTITIONED_MCAP_MESSAGE_PAYLOAD_BYTES
    + MCAP_MESSAGE_RECORD_OVERHEAD_BYTES
    + MCAP_CHUNK_OVERHEAD_RESERVE_BYTES
)
MAX_ADMITTED_QUEUE_BYTES = (
    MAX_RETAINED_ENCODED_PAYLOAD_BUDGET_BYTES - MAX_WRITER_BUFFER_RESERVE_BYTES
)


def admission_budget_allows_payload(
    admitted_payload_bytes: int, incoming_payload_bytes: int
) -> bool:
    return (
        admitted_payload_bytes >= 0
        and incoming_payload_bytes >= 0
        and admitted_payload_bytes + incoming_payload_bytes <= MAX_ADMITTED_QUEUE_BYTES
    )


def _encode_structured_payload(
    magic: bytes,
    arrays: tuple[np.ndarray, ...],
    dtype: np.dtype,
    header_size: int,
) -> bytes | Iterator[bytes]:
    count = len(arrays[0])
    max_records = min(
        MAX_BATCH_EVENTS,
        (MAX_MCAP_MESSAGE_PAYLOAD_BYTES - header_size) // dtype.itemsize,
    )
    if max_records < 1:
        raise ValueError("MCAP payload budget cannot hold one record")

    def encode_slice(start: int, stop: int) -> bytes:
        records = np.empty(stop - start, dtype=dtype)
        for name, values in zip(dtype.names, arrays, strict=True):
            records[name] = values[start:stop]
        return magic + struct.pack("<I", stop - start) + records.tobytes()

    if count <= max_records:
        return encode_slice(0, count)
    return (
        encode_slice(start, min(start + max_records, count))
        for start in range(0, count, max_records)
    )


@dataclass(frozen=True)
class EventBatch:
    t: np.ndarray
    x: np.ndarray
    y: np.ndarray
    on: np.ndarray

    def __post_init__(self) -> None:
        sizes = {len(self.t), len(self.x), len(self.y), len(self.on)}
        if len(sizes) != 1:
            raise ValueError("event batch arrays have different lengths")
        if len(self.t) > MAX_BATCH_EVENTS:
            raise ValueError("event batch exceeds 200000-event limit")
        if (
            self.t.dtype.kind not in "iu"
            or self.x.dtype.kind not in "iu"
            or self.y.dtype.kind not in "iu"
        ):
            raise ValueError("event timestamps and coordinates must be integers")
        if self.on.size and not np.isin(self.on, (0, 1, False, True)).all():
            raise ValueError("event polarity must be 0 or 1")
        if self.t.size and (np.any(self.t < 0) or np.any(self.t[1:] < self.t[:-1])):
            raise ValueError("event timestamps must be nonnegative and nondecreasing")
        if self.x.size and (
            np.any(self.x < 0)
            or np.any(self.x > 65535)
            or np.any(self.y < 0)
            or np.any(self.y > 65535)
        ):
            raise ValueError("event coordinates exceed EVB1 range")

    @property
    def count(self) -> int:
        return len(self.t)

    def encode(self) -> bytes:
        if self.count == 0:
            return b"EVB1" + struct.pack("<IQ", 0, 0)
        start = int(self.t[0])
        span = int(self.t[-1]) - start
        if span > 0xFFFFFFFF:
            raise ValueError("event timestamp span exceeds EVB1 uint32 delta")
        records = np.empty(self.count, dtype=EVENT_DTYPE)
        records["dt_us"] = self.t.astype(np.uint64) - start
        records["x"] = self.x
        records["y"] = self.y
        records["polarity"] = self.on.astype(np.uint8)
        records["pad"] = 0
        return b"EVB1" + struct.pack("<IQ", self.count, start) + records.tobytes()


@dataclass(frozen=True)
class TriggerBatch:
    t: np.ndarray
    ids: np.ndarray
    rising: np.ndarray

    def __post_init__(self) -> None:
        if len({len(self.t), len(self.ids), len(self.rising)}) != 1:
            raise ValueError("trigger arrays have different lengths")
        if self.t.size and (np.any(self.t < 0) or np.any(self.t[1:] < self.t[:-1])):
            raise ValueError("trigger timestamps must be nonnegative and nondecreasing")
        if self.ids.size and (np.any(self.ids < 0) or np.any(self.ids > 255)):
            raise ValueError("trigger id exceeds uint8 range")
        if self.rising.size and not np.isin(self.rising, (0, 1, False, True)).all():
            raise ValueError("trigger edge values must be boolean")

    @property
    def count(self) -> int:
        return len(self.t)

    def encode(self) -> bytes | Iterator[bytes]:
        return _encode_structured_payload(
            b"TRG1", (self.t, self.ids, self.rising), TRIGGER_DTYPE, 8
        )


@dataclass(frozen=True)
class RateBatch:
    center_us: np.ndarray
    total_hz: np.ndarray
    on_hz: np.ndarray
    off_hz: np.ndarray
    trigger_hz: np.ndarray

    @property
    def count(self) -> int:
        return len(self.center_us)

    def encode(self) -> bytes | Iterator[bytes]:
        return _encode_structured_payload(
            b"RTE1",
            (self.center_us, self.total_hz, self.on_hz, self.off_hz, self.trigger_hz),
            RATE_DTYPE,
            8,
        )


class RateAccumulator:
    _UINT64_MAX = (1 << 64) - 1
    _UINT64_SPACE = 1 << 64

    def __init__(self, window_us: int = RATE_WINDOW_US):
        if isinstance(window_us, (bool, np.bool_)) or not isinstance(
            window_us, (int, np.integer)
        ):
            raise ValueError("rate window must be a positive uint64-range integer")
        window_us = int(window_us)
        if not 1 <= window_us <= self._UINT64_MAX:
            raise ValueError("rate window must be a positive uint64-range integer")
        self.window_us = window_us
        self._closed_through = -1
        self._pending_bin: int | None = None
        self._pending_on = 0
        self._pending_off = 0
        self._pending_rising = 0
        self._last_event_us: int | None = None
        self._last_trigger_us: int | None = None
        self.empty_windows_omitted = 0
        self.last_empty_windows_omitted = 0
        self._published_on_events = 0
        self._published_off_events = 0
        self._published_rising_triggers = 0
        self._finished = False

    def add_events(self, batch: EventBatch) -> RateBatch:
        self._ensure_open()
        if not batch.count:
            self.last_empty_windows_omitted = 0
            return self._empty()
        if batch.count > MAX_BATCH_EVENTS:
            raise ValueError("rate event batch exceeds 200000-event limit")
        first_time = int(batch.t[0])
        if self._last_event_us is not None and first_time < self._last_event_us:
            raise ValueError("event timestamps regressed across batches")
        bins = np.asarray(batch.t // self.window_us, dtype=np.uint64)
        unique_bins, starts = np.unique(bins, return_index=True)
        sizes = np.diff(np.append(starts, batch.count)).astype(np.uint64)
        on_counts = np.add.reduceat(batch.on.astype(np.uint64, copy=False), starts)
        off_counts = sizes - on_counts
        rising_counts = np.zeros(len(unique_bins), dtype=np.uint64)
        result = self._accumulate(unique_bins, on_counts, off_counts, rising_counts)
        self._last_event_us = int(batch.t[-1])
        return result

    def add_triggers(self, batch: TriggerBatch) -> RateBatch:
        self._ensure_open()
        if not batch.count:
            self.last_empty_windows_omitted = 0
            return self._empty()
        if batch.count > MAX_BATCH_EVENTS:
            raise ValueError("rate trigger batch exceeds 200000-trigger limit")
        first_time = int(batch.t[0])
        if self._last_trigger_us is not None and first_time < self._last_trigger_us:
            raise ValueError("trigger timestamps regressed across batches")
        bins = np.asarray(batch.t // self.window_us, dtype=np.uint64)
        unique_bins, starts = np.unique(bins, return_index=True)
        rising_counts = np.add.reduceat(
            batch.rising.astype(np.uint64, copy=False), starts
        )
        zero_counts = np.zeros(len(unique_bins), dtype=np.uint64)
        result = self._accumulate(unique_bins, zero_counts, zero_counts, rising_counts)
        self._last_trigger_us = int(batch.t[-1])
        return result

    def add_pair(self, events: EventBatch, triggers: TriggerBatch) -> RateBatch:
        self._ensure_open()
        if (
            events.count > MAX_BATCH_EVENTS
            or triggers.count > MAX_BATCH_EVENTS
            or events.count + triggers.count > MAX_BATCH_EVENTS
        ):
            raise ValueError("paired rate batch exceeds 200000-record limit")
        if events.count and self._last_event_us is not None:
            if int(events.t[0]) < self._last_event_us:
                raise ValueError("event timestamps regressed across batches")
        if triggers.count and self._last_trigger_us is not None:
            if int(triggers.t[0]) < self._last_trigger_us:
                raise ValueError("trigger timestamps regressed across batches")
        if events.count:
            event_bins = np.asarray(events.t // self.window_us, dtype=np.uint64)
            event_unique, event_starts = np.unique(event_bins, return_index=True)
            event_sizes = np.diff(np.append(event_starts, events.count)).astype(
                np.uint64
            )
            event_on = np.add.reduceat(
                events.on.astype(np.uint64, copy=False), event_starts
            )
            event_off = event_sizes - event_on
        else:
            event_unique = np.empty(0, dtype=np.uint64)
            event_on = np.empty(0, dtype=np.uint64)
            event_off = np.empty(0, dtype=np.uint64)
        if triggers.count:
            trigger_bins = np.asarray(triggers.t // self.window_us, dtype=np.uint64)
            trigger_unique, trigger_starts = np.unique(trigger_bins, return_index=True)
            trigger_rising = np.add.reduceat(
                triggers.rising.astype(np.uint64, copy=False), trigger_starts
            )
        else:
            trigger_unique = np.empty(0, dtype=np.uint64)
            trigger_rising = np.empty(0, dtype=np.uint64)
        if not events.count and not triggers.count:
            self.last_empty_windows_omitted = 0
            return self._empty()
        bins = np.union1d(event_unique, trigger_unique)
        on_counts = np.zeros(len(bins), dtype=np.uint64)
        off_counts = np.zeros(len(bins), dtype=np.uint64)
        rising_counts = np.zeros(len(bins), dtype=np.uint64)
        if event_unique.size:
            event_indices = np.searchsorted(bins, event_unique)
            on_counts[event_indices] = event_on
            off_counts[event_indices] = event_off
        if trigger_unique.size:
            trigger_indices = np.searchsorted(bins, trigger_unique)
            rising_counts[trigger_indices] = trigger_rising
        result = self._accumulate(bins, on_counts, off_counts, rising_counts)
        if events.count:
            self._last_event_us = int(events.t[-1])
        if triggers.count:
            self._last_trigger_us = int(triggers.t[-1])
        return result

    def finish(self) -> RateBatch:
        self._ensure_open()
        self._finished = True
        self.last_empty_windows_omitted = 0
        if self._pending_bin is None:
            return self._empty()
        bins = np.array([self._pending_bin], dtype=np.uint64)
        on_counts = np.array([self._pending_on], dtype=np.uint64)
        off_counts = np.array([self._pending_off], dtype=np.uint64)
        rising_counts = np.array([self._pending_rising], dtype=np.uint64)
        self._closed_through = self._pending_bin
        self._pending_bin = None
        return self._make_batch(bins, on_counts, off_counts, rising_counts)

    @property
    def pending_counts(self) -> tuple[int, int, int]:
        return self._pending_on, self._pending_off, self._pending_rising

    @property
    def published_counts(self) -> tuple[int, int, int]:
        return (
            self._published_on_events,
            self._published_off_events,
            self._published_rising_triggers,
        )

    def _ensure_open(self) -> None:
        if self._finished:
            raise RuntimeError("rate accumulator is already finished")

    def _empty(self) -> RateBatch:
        empty = np.empty(0, dtype=np.uint64)
        rates = np.empty(0, dtype=np.float32)
        return RateBatch(empty, rates, rates.copy(), rates.copy(), rates.copy())

    def _accumulate(
        self,
        bins: np.ndarray,
        on_counts: np.ndarray,
        off_counts: np.ndarray,
        rising_counts: np.ndarray,
    ) -> RateBatch:
        first_bin = int(bins[0])
        newest_bin = int(bins[-1])
        if first_bin <= self._closed_through:
            raise ValueError("rate sample arrived in an already finalized bin")
        omitted = int(np.sum(np.diff(bins) - np.uint64(1), dtype=np.uint64))
        if self._pending_bin is not None and first_bin > self._pending_bin:
            omitted += first_bin - self._pending_bin - 1
        output_bins = bins[:-1].copy()
        output_on = on_counts[:-1].copy()
        output_off = off_counts[:-1].copy()
        output_rising = rising_counts[:-1].copy()
        pending_bin = self._pending_bin
        pending_on = self._pending_on
        pending_off = self._pending_off
        pending_rising = self._pending_rising
        if pending_bin is not None and pending_bin < newest_bin:
            index = int(np.searchsorted(output_bins, np.uint64(pending_bin)))
            if index < len(output_bins) and int(output_bins[index]) == pending_bin:
                output_on[index] = self._merge_count(int(output_on[index]), pending_on)
                output_off[index] = self._merge_count(
                    int(output_off[index]), pending_off
                )
                output_rising[index] = self._merge_count(
                    int(output_rising[index]), pending_rising
                )
            else:
                output_bins = np.insert(output_bins, index, np.uint64(pending_bin))
                output_on = np.insert(output_on, index, np.uint64(pending_on))
                output_off = np.insert(output_off, index, np.uint64(pending_off))
                output_rising = np.insert(
                    output_rising, index, np.uint64(pending_rising)
                )
        elif pending_bin == newest_bin:
            pending_on = self._merge_count(pending_on, int(on_counts[-1]))
            pending_off = self._merge_count(pending_off, int(off_counts[-1]))
            pending_rising = self._merge_count(pending_rising, int(rising_counts[-1]))
        if len(output_bins) > MAX_BATCH_EVENTS:
            raise RuntimeError("rate output exceeds bounded batch limit")
        self._closed_through = newest_bin - 1
        self._pending_bin = newest_bin
        if pending_bin != newest_bin:
            pending_on = int(on_counts[-1])
            pending_off = int(off_counts[-1])
            pending_rising = int(rising_counts[-1])
        self._pending_on = pending_on
        self._pending_off = pending_off
        self._pending_rising = pending_rising
        self.last_empty_windows_omitted = omitted
        self.empty_windows_omitted += omitted
        return self._make_batch(output_bins, output_on, output_off, output_rising)

    def _merge_count(self, left: int, right: int) -> int:
        if left + right > self._UINT64_MAX:
            raise OverflowError("rate-bin count exceeds uint64 range")
        return left + right

    def _make_batch(
        self,
        bins: np.ndarray,
        on_counts: np.ndarray,
        off_counts: np.ndarray,
        rising_counts: np.ndarray,
    ) -> RateBatch:
        if not len(bins):
            return self._empty()
        if np.any(on_counts > self._UINT64_MAX - off_counts):
            raise OverflowError("total rate-bin count exceeds uint64 range")
        starts = bins * np.uint64(self.window_us)
        centers = starts + np.uint64(self.window_us // 2)
        widths = np.full(len(bins), self.window_us, dtype=np.float64)
        last_start = int(starts[-1])
        last_width = self._UINT64_SPACE - last_start
        if last_width < self.window_us:
            widths[-1] = last_width
            centers[-1] = np.uint64(last_start + last_width // 2)
        scale = 1_000_000.0 / widths
        on_hz = on_counts.astype(np.float64) * scale
        off_hz = off_counts.astype(np.float64) * scale
        trigger_hz = rising_counts.astype(np.float64) * scale
        total_hz = on_hz + off_hz
        result = RateBatch(
            centers,
            total_hz.astype(np.float32),
            on_hz.astype(np.float32),
            off_hz.astype(np.float32),
            trigger_hz.astype(np.float32),
        )
        self._published_on_events += sum(int(value) for value in on_counts)
        self._published_off_events += sum(int(value) for value in off_counts)
        self._published_rising_triggers += sum(int(value) for value in rising_counts)
        return result


CHANNELS = (
    (
        "/events",
        "speckle.events.v1",
        b"EVB1:dt_us:u32,x:u16,y:u16,polarity:u8,pad:u8;t_start_us:u64",
        "events",
    ),
    ("/triggers", "speckle.triggers.v1", b"TRG1:t_us:u64,id:u8,rising:u8", "triggers"),
    (
        "/dsp/rates",
        "speckle.rates.v1",
        b"RTE1:center_us:u64,total_hz:f32,on_hz:f32,off_hz:f32,trig_rising_hz:f32",
        "rates",
    ),
    (
        "/dsp/frames",
        "speckle.frames.v1",
        b"FRM1:frame_center_us:u64,width:u16,height:u16,rgb8",
        "frames",
    ),
)


@dataclass(frozen=True)
class BenchMetadata:
    schema_version: int
    capture_id: str
    started_at_utc: str
    source_kind: str
    sensor_width: int
    sensor_height: int
    sensor_time_unit: str = "microseconds"
    sensor_time_domain: str = "sensor_clock"
    research_trial: bool = False
    calibration: str = "unknown"
    skin_sample: str = "unknown"
    loading_mode: str = "unknown"
    drift_rate_setting: str = "unknown"
    contact_force_setting: str = "unknown"
    contact_timing_setting: str = "unknown"
    contrast_threshold_setting: str = "unknown"
    biases: str = "unknown"


@dataclass(frozen=True)
class RunStatistics:
    events_total: int
    triggers_total: int
    sensor_width: int
    sensor_height: int
    rate_window_us: int
    empty_rate_windows_omitted: int = 0
    derived_rate_error: str = ""
    derived_rate_skipped_events: int = 0
    derived_rate_skipped_on_events: int = 0
    derived_rate_skipped_off_events: int = 0
    derived_rate_skipped_rising_triggers: int = 0
    derived_rate_stranded_events: int = 0
    derived_rate_stranded_on_events: int = 0
    derived_rate_stranded_off_events: int = 0
    derived_rate_stranded_rising_triggers: int = 0
    derived_rate_seen_events: int = 0
    derived_rate_seen_on_events: int = 0
    derived_rate_seen_off_events: int = 0
    derived_rate_seen_rising_triggers: int = 0
    derived_rate_published_events: int = 0
    derived_rate_published_on_events: int = 0
    derived_rate_published_off_events: int = 0
    derived_rate_published_rising_triggers: int = 0


@dataclass(frozen=True)
class RateDiagnostics:
    empty_windows_omitted: int = 0
    error: str = ""
    skipped_events: int = 0
    skipped_on_events: int = 0
    skipped_off_events: int = 0
    skipped_rising_triggers: int = 0
    stranded_events: int = 0
    stranded_on_events: int = 0
    stranded_off_events: int = 0
    stranded_rising_triggers: int = 0
    seen_events: int = 0
    seen_on_events: int = 0
    seen_off_events: int = 0
    seen_rising_triggers: int = 0
    published_events: int = 0
    published_on_events: int = 0
    published_off_events: int = 0
    published_rising_triggers: int = 0

    @property
    def incomplete(self) -> bool:
        return bool(self.error)

    def message(self) -> str:
        status = "incomplete" if self.incomplete else "complete"
        reason = self.error or "none"
        return (
            f"derived_rates={status}; reason={reason}; "
            f"skipped_events={self.skipped_events}; "
            f"skipped_on_events={self.skipped_on_events}; "
            f"skipped_off_events={self.skipped_off_events}; "
            f"skipped_rising_triggers={self.skipped_rising_triggers}; "
            f"stranded_events={self.stranded_events}; "
            f"stranded_on_events={self.stranded_on_events}; "
            f"stranded_off_events={self.stranded_off_events}; "
            f"stranded_rising_triggers={self.stranded_rising_triggers}; "
            f"seen_events={self.seen_events}; "
            f"seen_on_events={self.seen_on_events}; "
            f"seen_off_events={self.seen_off_events}; "
            f"seen_rising_triggers={self.seen_rising_triggers}; "
            f"published_events={self.published_events}; "
            f"published_on_events={self.published_on_events}; "
            f"published_off_events={self.published_off_events}; "
            f"published_rising_triggers={self.published_rising_triggers}; "
            f"empty_windows_omitted={self.empty_windows_omitted}; "
            "empty_window_policy=unoccupied_bins_omitted_not_zero_filled"
        )

    def rrd_messages(self) -> tuple[str, ...]:
        status = "incomplete" if self.incomplete else "complete"
        reason = self.error.partition(":")[0] if self.error else "none"
        return (
            f"derived_rates={status}; reason={reason}",
            f"skipped_events={self.skipped_events}; "
            f"skipped_on_events={self.skipped_on_events}; "
            f"skipped_off_events={self.skipped_off_events}; "
            f"skipped_rising_triggers={self.skipped_rising_triggers}",
            f"stranded_events={self.stranded_events}; "
            f"stranded_on_events={self.stranded_on_events}; "
            f"stranded_off_events={self.stranded_off_events}; "
            f"stranded_rising_triggers={self.stranded_rising_triggers}",
            f"seen_events={self.seen_events}; seen_on_events={self.seen_on_events}; "
            f"seen_off_events={self.seen_off_events}",
            f"seen_rising_triggers={self.seen_rising_triggers}",
            f"published_events={self.published_events}; "
            f"published_on_events={self.published_on_events}; "
            f"published_off_events={self.published_off_events}",
            f"published_rising_triggers={self.published_rising_triggers}",
            f"empty_windows_omitted={self.empty_windows_omitted}; "
            "empty_window_policy=unoccupied_bins_omitted_not_zero_filled",
        )


def mcap_metadata(record) -> dict[str, str]:
    return {field.name: str(getattr(record, field.name)) for field in fields(record)}


class RecordingSink:
    def __init__(
        self,
        path: Path,
        source_name: str,
        serial: str,
        width: int,
        height: int,
        kind: str,
        configuration_snapshot: RecordingConfigurationSnapshot | None = None,
    ):
        self.path = path
        self.configuration_snapshot = (
            unavailable_recording_configuration()
            if configuration_snapshot is None
            else configuration_snapshot
        )
        self.source_name = source_name
        self.serial = serial
        self.width = width
        self.height = height
        self.kind = kind
        self.queue: queue.Queue[tuple[str, int, bytes] | None] = queue.Queue(maxsize=16)
        self.queued_bytes = 0
        self._bytes_lock = threading.Lock()
        self.events_written = 0
        self.triggers_written = 0
        self.bytes_written = 0
        self.error: BaseException | None = None
        self.rate_diagnostics = RateDiagnostics()
        self._thread = threading.Thread(
            target=self._run, name="mcap-writer", daemon=True
        )
        self.path.parent.mkdir(parents=True, exist_ok=True)
        self._thread.start()

    def submit(
        self, topic: str, sensor_time_us: int, payload: bytes | Iterator[bytes]
    ) -> None:
        payloads = (payload,) if isinstance(payload, bytes) else payload
        for message_payload in payloads:
            if not isinstance(message_payload, bytes):
                raise TypeError("MCAP payload chunks must be bytes")
            self._submit_payload(topic, sensor_time_us, message_payload)

    def _submit_payload(self, topic: str, sensor_time_us: int, payload: bytes) -> None:
        if len(payload) > MAX_PARTITIONED_MCAP_MESSAGE_PAYLOAD_BYTES:
            raise BufferError("MCAP writer message exceeds bounded fragment size")
        with self._bytes_lock:
            if not admission_budget_allows_payload(
                self.queued_bytes + self.configuration_snapshot.retained_bytes,
                len(payload),
            ):
                raise BufferError("MCAP writer retained payload budget exceeded 32 MiB")
            self.queued_bytes += len(payload)
        try:
            self.queue.put_nowait((topic, sensor_time_us, payload))
        except queue.Full as error:
            with self._bytes_lock:
                self.queued_bytes -= len(payload)
            raise BufferError("MCAP writer queue overflow") from error

    def finish(self, rate_diagnostics: RateDiagnostics | None = None) -> None:
        if rate_diagnostics is not None:
            self.rate_diagnostics = rate_diagnostics
        self.queue.put(None, timeout=5)
        self._thread.join(10)
        if self._thread.is_alive():
            raise TimeoutError("MCAP writer did not finish")
        if self.error:
            raise OSError(f"MCAP writer failed: {self.error}") from self.error

    def _run(self) -> None:
        try:
            with self.path.open("xb") as file:
                started_monotonic = time.monotonic()
                writer = Writer(
                    file,
                    chunk_size=1024 * 1024,
                    compression=CompressionType.ZSTD,
                )
                writer.start(profile="", library="Prophesee Capture")
                channels: dict[str, int] = {}
                for topic, schema_name, schema_data, _ in CHANNELS:
                    schema_id = writer.register_schema(
                        schema_name, "speckle-bin-v1", schema_data
                    )
                    channels[topic] = writer.register_channel(
                        topic, "speckle-bin-v1", schema_id
                    )
                started = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
                metadata = BenchMetadata(
                    1,
                    f"bench-{time.time_ns()}",
                    started,
                    self.kind,
                    self.width,
                    self.height,
                )
                writer.add_metadata("bench", mcap_metadata(metadata))
                source = Source.Synthetic if self.kind == "synthetic" else Source.Camera
                device = DeviceInfo(
                    self.source_name, self.serial, self.width, self.height
                )
                created = time.time_ns()
                writer.add_attachment(
                    created,
                    created,
                    "device.pcapmsg",
                    "application/x-flatbuffers",
                    encode_ready(source, device),
                )
                writer.add_metadata(
                    "recording_configuration",
                    dict(self.configuration_snapshot.metadata),
                )
                for (
                    name,
                    media_type,
                    payload,
                ) in self.configuration_snapshot.attachments:
                    writer.add_attachment(created, created, name, media_type, payload)
                seq = 0
                while True:
                    item = self.queue.get()
                    if item is None:
                        break
                    topic, sensor_time_us, payload = item
                    log_time = time.time_ns()
                    writer.add_message(
                        channels[topic], log_time, payload, log_time, sequence=seq
                    )
                    seq += 1
                    self.bytes_written = file.tell()
                    if topic == "/events":
                        self.events_written += struct.unpack_from("<I", payload, 4)[0]
                    elif topic == "/triggers":
                        self.triggers_written += struct.unpack_from("<I", payload, 4)[0]
                    with self._bytes_lock:
                        self.queued_bytes -= len(payload)
                stats = RunStatistics(
                    self.events_written,
                    self.triggers_written,
                    self.width,
                    self.height,
                    RATE_WINDOW_US,
                    self.rate_diagnostics.empty_windows_omitted,
                    self.rate_diagnostics.error,
                    self.rate_diagnostics.skipped_events,
                    self.rate_diagnostics.skipped_on_events,
                    self.rate_diagnostics.skipped_off_events,
                    self.rate_diagnostics.skipped_rising_triggers,
                    self.rate_diagnostics.stranded_events,
                    self.rate_diagnostics.stranded_on_events,
                    self.rate_diagnostics.stranded_off_events,
                    self.rate_diagnostics.stranded_rising_triggers,
                    self.rate_diagnostics.seen_events,
                    self.rate_diagnostics.seen_on_events,
                    self.rate_diagnostics.seen_off_events,
                    self.rate_diagnostics.seen_rising_triggers,
                    self.rate_diagnostics.published_events,
                    self.rate_diagnostics.published_on_events,
                    self.rate_diagnostics.published_off_events,
                    self.rate_diagnostics.published_rising_triggers,
                )
                writer.add_metadata("run_stats", mcap_metadata(stats))
                completed = time.time_ns()
                writer.add_attachment(
                    completed,
                    completed,
                    "completion.pcapmsg",
                    "application/x-flatbuffers",
                    encode_finished(
                        self.events_written, time.monotonic() - started_monotonic
                    ),
                )
                writer.finish()
                file.flush()
                self.bytes_written = file.tell()
                os.fsync(file.fileno())
            fd = os.open(self.path.parent, os.O_RDONLY)
            try:
                os.fsync(fd)
            finally:
                os.close(fd)
        except BaseException as error:
            self.error = error


def unpack_event_batch(
    payload: bytes,
) -> tuple[np.ndarray, np.ndarray, np.ndarray, np.ndarray]:
    if len(payload) < 16 or payload[:4] != b"EVB1":
        raise ValueError("invalid EVB1 event batch")
    count, start = struct.unpack_from("<IQ", payload, 4)
    expected = 16 + count * EVENT_DTYPE.itemsize
    if expected != len(payload):
        raise ValueError("EVB1 count or length mismatch")
    records = np.frombuffer(payload, dtype=EVENT_DTYPE, offset=16)
    if np.any(records["pad"] != 0) or np.any(records["polarity"] > 1):
        raise ValueError("invalid EVB1 reserved or polarity value")
    times = records["dt_us"].astype(np.uint64) + start
    if times.size and np.any(times[1:] < times[:-1]):
        raise ValueError("EVB1 timestamps are not ordered")
    return (
        times,
        records["x"].copy(),
        records["y"].copy(),
        records["polarity"].astype(bool),
    )


def unpack_trigger_batch(payload: bytes) -> tuple[np.ndarray, np.ndarray, np.ndarray]:
    if len(payload) < 8 or payload[:4] != b"TRG1":
        raise ValueError("invalid TRG1 trigger batch")
    count = struct.unpack_from("<I", payload, 4)[0]
    if len(payload) != 8 + count * TRIGGER_DTYPE.itemsize:
        raise ValueError("TRG1 count or length mismatch")
    records = np.frombuffer(payload, dtype=TRIGGER_DTYPE, offset=8)
    if np.any(records["rising"] > 1):
        raise ValueError("invalid TRG1 boolean")
    return records["t_us"].copy(), records["id"].copy(), records["rising"].astype(bool)
