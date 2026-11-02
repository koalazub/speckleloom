from __future__ import annotations

import argparse
import importlib.util
import os
import pathlib
import queue
import select
import signal
import struct
import sys
import threading
import time
import uuid
import warnings
from collections import deque
from dataclasses import replace
from enum import Enum
from typing import Callable, Iterator

import numpy as np

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent / "fbgen"))

from camera_event_owner import (
    CAMERA_READ_INTERRUPTED,
    CameraCapabilityError,
    CameraEventOwner,
)
from Capture.Wire import RecordingPhase, Source, VisualizationPhase
from capture_data import (
    MAX_BATCH_EVENTS,
    EventBatch,
    RateAccumulator,
    RateBatch,
    RateDiagnostics,
    RecordingSink,
    TriggerBatch,
)
from capture_protocol import (
    MAX_PACKET_BYTES,
    AcquisitionState,
    Command,
    CommandKind,
    DeviceInfo,
    PreviewState,
    RecordingState,
    VisualizationState,
    encode_devices,
    encode_diagnostics,
    encode_error,
    encode_finished,
    encode_frame,
    encode_ready,
)
from capture_replay import open_replay
from configuration import (
    ApplyStatus,
    ConfigurationError,
    ConfigurationState,
    DisplayMode,
    DisplayPreset,
    Evk4DeviceCapabilities,
    TransportOptions,
    VisualizationSettings,
    decode_device_capabilities,
    encode_configuration_state,
)
from configuration import RecordingPhase as ConfigurationRecordingPhase
from configuration import RecordingState as ConfigurationRecordingState
from control_transport import (
    INITIAL_CONFIGURATION_REQUEST_ID,
    ControlProtocolError,
    decode_control_message,
    initial_configuration_state,
    validate_control_request,
)
from device_controls import (
    ConfigurationStateDeliveryFailure,
    ConfigurationTicketResult,
    DeviceApplyFailure,
    DeviceControls,
    deliver_configuration_state,
    normalize_reported_bias_bounds,
)
from display_policy import AutomaticDisplayController, inspect_display_policy_presets
from event_visualization import (
    EventVisualization,
    VisualizationConfig,
    activity_rgb,
    age_rgb,
)
from recording_configuration import (
    RecordingConfigurationSnapshot,
    build_recording_configuration_snapshot,
)
from replay_analysis_protocol import (
    ReplayAnalysisRequest,
    ReplayAnalysisResult,
    ReplayExportCancelRequest,
    ReplayOperationKind,
    ReplayOutcomeKind,
    encode_replay_analysis_progress,
    encode_replay_analysis_ready,
    encode_replay_analysis_result,
)
from replay_analysis_runtime import ReplayAnalysisRuntime
from replay_navigation import ReplayCancelled

STOP = False
_CONTROL_WAKE_EVENT: CommandReader | None = None
_RERUN_GENERATION_LOCK = threading.Lock()
_RERUN_GENERATION = 0
_FAILED_CAMERA_OWNERSHIP: list[tuple[object, CameraEventOwner]] = []


class RerunFileStatus(Enum):
    DISABLED = "disabled"
    STARTING = "starting"
    READY = "ready"
    FINALIZED = "finalized"
    FAILED = "failed"


def request_stop(_signum: int, _frame: object) -> None:
    global STOP
    STOP = True
    if _CONTROL_WAKE_EVENT is not None:
        _CONTROL_WAKE_EVENT.wake_shutdown()


class OutputWriter:
    def __init__(self) -> None:
        self._condition = threading.Condition()
        self._messages: deque[bytes] = deque(maxlen=128)
        self._frame: bytes | None = None
        self._closed = False
        self.error: BaseException | None = None
        self.messages_written = 0
        self.frames_written = 0
        self.coalesced_frames = 0
        self._thread = threading.Thread(
            target=self._run, name="capture-stdout", daemon=True
        )
        self._thread.start()

    def send(self, packet: bytes) -> bool:
        with self._condition:
            if self._closed or self.error:
                return False
            if len(self._messages) == self._messages.maxlen:
                self.error = BufferError("stdout protocol queue overflow")
                self._condition.notify_all()
                return False
            self._messages.append(packet)
            self._condition.notify_all()
            return True

    def frame(self, packet: bytes) -> None:
        with self._condition:
            if not self._closed and not self.error:
                if self._frame is not None:
                    self.coalesced_frames += 1
                self._frame = packet
                self._condition.notify_all()

    def _run(self) -> None:
        try:
            while True:
                with self._condition:
                    self._condition.wait_for(
                        lambda: (
                            self._closed or self._messages or self._frame is not None
                        )
                    )
                    if self._messages:
                        packet = self._messages.popleft()
                        is_frame = False
                    elif self._frame is not None:
                        packet, self._frame = self._frame, None
                        is_frame = True
                    elif self._closed:
                        return
                    else:
                        continue
                    self._condition.notify_all()
                sys.stdout.buffer.write(packet)
                sys.stdout.buffer.flush()
                with self._condition:
                    if is_frame:
                        self.frames_written += 1
                    else:
                        self.messages_written += 1
                    self._condition.notify_all()
        except (BrokenPipeError, OSError, ValueError) as error:
            with self._condition:
                self.error = error
                self._condition.notify_all()
            print(f"capture worker stdout failed: {error}", file=sys.stderr, flush=True)

    def finish(self) -> bool:
        with self._condition:
            self._closed = True
            self._condition.notify_all()
        self._thread.join(5)
        return not self._thread.is_alive() and self.error is None


class PreviewWorker:
    def __init__(
        self,
        width: int,
        height: int,
        accumulation_ms: int,
        fps: float,
        output: OutputWriter,
    ):
        path = pathlib.Path(__file__).with_name("event_pipeline.py")
        spec = importlib.util.spec_from_file_location("event_pipeline", path)
        if spec is None or spec.loader is None:
            raise RuntimeError("cannot load preview pipeline")
        module = importlib.util.module_from_spec(spec)
        sys.modules[spec.name] = module
        spec.loader.exec_module(module)
        self.pipeline = module.EventPipeline(width, height, accumulation_ms)
        self.fps = fps
        self.display_settings = VisualizationSettings(
            target_fps=int(fps), accumulation_ms=accumulation_ms
        )
        self.output = output
        self._condition = threading.Condition()
        self._latest: EventBatch | None = None
        self._generation = 0
        self._waiting_for_batch = threading.Event()
        self._stopping = False
        self.paused = False
        self.skipped = 0
        self.coalesced_events = 0
        self.sequence = 0
        self.frame_updates = 0
        self.processing_ms = 0.0
        self.error = ""
        self._thread = threading.Thread(
            target=self._run, name="preview-render", daemon=True
        )
        self._thread.start()

    def submit(self, batch: EventBatch) -> None:
        queued = EventBatch(
            batch.t.copy(), batch.x.copy(), batch.y.copy(), batch.on.copy()
        )
        with self._condition:
            if self._stopping or self.paused:
                self.skipped += 1
                return
            if self._latest is not None:
                self.skipped += 1
                self.coalesced_events += self._latest.count
            self._latest = queued
            self._condition.notify_all()

    def reset(self) -> None:
        with self._condition:
            self._generation += 1
            self._latest = None
            self.pipeline.reset()
            self._condition.notify_all()

    def set_display_settings(self, settings: VisualizationSettings) -> None:
        if not isinstance(settings, VisualizationSettings):
            raise ConfigurationError("visualization must be VisualizationSettings")
        if not 1 <= settings.accumulation_ms <= 10_000:
            raise ConfigurationError(
                "visualization accumulation_ms must be in [1, 10000]"
            )
        if settings.sampling_policy.value != 0:
            raise ConfigurationError("preview supports replace-latest sampling only")
        with self._condition:
            self.display_settings = settings
            self.fps = settings.target_fps
            self.pipeline.configure_window(settings.accumulation_ms)
            self._condition.notify_all()

    def set_paused(self, paused: bool) -> None:
        with self._condition:
            self.paused = paused
            if paused:
                self._latest = None
            self._condition.notify_all()

    def snapshot(self) -> PreviewState:
        with self._condition:
            return PreviewState(
                self.sequence,
                self.fps,
                self.pipeline.window_us // 1000,
                self.paused,
                self.skipped,
                self.processing_ms,
            )

    def _run(self) -> None:
        while True:
            with self._condition:
                self._waiting_for_batch.set()
                self._condition.notify_all()
                self._condition.wait_for(
                    lambda: self._stopping or self._latest is not None
                )
                self._waiting_for_batch.clear()
                if self._stopping:
                    return
                batch, self._latest = self._latest, None
                generation = self._generation
                paused = self.paused
            if batch is None or paused:
                continue
            started = time.perf_counter()
            try:
                with self._condition:
                    if generation != self._generation:
                        continue
                    self.pipeline.update(batch.t, batch.x, batch.y, batch.on)
                    frame = self.pipeline.frame()
                    self.output.frame(encode_frame(frame))
                    self.sequence = frame.sequence
                    self.frame_updates += 1
                    self.processing_ms = (time.perf_counter() - started) * 1000
                    self._condition.notify_all()
            except Exception as error:
                with self._condition:
                    self.error = f"{type(error).__name__}: {error}"
                    self._condition.notify_all()
                print(
                    f"preview failed: {type(error).__name__}: {error}",
                    file=sys.stderr,
                    flush=True,
                )

    def close(self, flush: bool = False) -> None:
        with self._condition:
            self._stopping = True
            self._condition.notify_all()
        self._thread.join(5)
        if not flush or self.paused or self._thread.is_alive():
            return
        with self._condition:
            batch, self._latest = self._latest, None
        if batch is None:
            return
        self.pipeline.update(batch.t, batch.x, batch.y, batch.on)
        frame = self.pipeline.frame()
        self.output.frame(encode_frame(frame))
        with self._condition:
            self.sequence = frame.sequence
            self.frame_updates += 1
            self._condition.notify_all()


MAX_QUEUED_CONTROL_MESSAGES = 32


class CommandReader:
    def __init__(
        self,
        input_fd: int | None = None,
        wake_camera_read: Callable[[], None] | None = None,
    ) -> None:
        self.commands: queue.Queue[
            Command
            | ConfigurationState
            | ReplayAnalysisRequest
            | ReplayExportCancelRequest
            | ControlProtocolError
            | None
        ] = queue.Queue(maxsize=MAX_QUEUED_CONTROL_MESSAGES + 1)
        self.stopping = threading.Event()
        self.available = threading.Event()
        self.stop_requested = threading.Event()
        self.error: ControlProtocolError | None = None
        self._wake_camera_read = wake_camera_read
        self._wake_lock = threading.Lock()
        self._pending_camera_wake = False
        self._input_fd = sys.stdin.fileno() if input_fd is None else input_fd
        self._owns_input_fd = input_fd is not None
        self._shutdown_read, self._shutdown_write = os.pipe()
        os.set_blocking(self._shutdown_write, False)
        self._synthetic_condition = threading.Condition()
        self._synthetic_releases = 0
        self.waiting_for_input = threading.Event()
        self.waiting_for_synthetic_release = threading.Event()
        self.thread = threading.Thread(
            target=self._run, name="capture-control", daemon=True
        )
        self.thread.start()

    def _enqueue(
        self,
        message: Command
        | ConfigurationState
        | ReplayAnalysisRequest
        | ReplayExportCancelRequest
        | ControlProtocolError
        | None,
    ) -> bool:
        with self._wake_lock:
            if self.stopping.is_set():
                return False
            if (
                message is not None
                and self.commands.qsize() >= MAX_QUEUED_CONTROL_MESSAGES
            ):
                return False
            try:
                self.commands.put_nowait(message)
            except queue.Full:
                return False
            self.available.set()
            if message is None or isinstance(message, (Command, ConfigurationState)):
                self._pending_camera_wake = True
        return True

    def register_wake_camera_read(self, wake_camera_read: Callable[[], None]) -> None:
        with self._wake_lock:
            self._wake_camera_read = wake_camera_read
            if self._pending_camera_wake:
                self._pending_camera_wake = False
                wake_camera_read()

    def _wake_pending_camera_read(self) -> None:
        with self._wake_lock:
            if self._pending_camera_wake and self._wake_camera_read is not None:
                self._pending_camera_wake = False
                self._wake_camera_read()

    def next_if_controls_idle(self, iterator: Iterator[object]) -> object | None:
        if self.available.is_set() or not self.commands.empty():
            return None
        return next(iterator)

    def _release_synthetic(self) -> None:
        with self._synthetic_condition:
            self._synthetic_releases += 1
            self._synthetic_condition.notify_all()

    def _stop_synthetic(self) -> None:
        with self._synthetic_condition:
            self._synthetic_condition.notify_all()

    def wait_for_synthetic_release(self) -> bool:
        with self._synthetic_condition:
            self.waiting_for_synthetic_release.set()
            self._synthetic_condition.wait_for(
                lambda: (
                    self._synthetic_releases > 0
                    or self.stop_requested.is_set()
                    or self.stopping.is_set()
                )
            )
            self.waiting_for_synthetic_release.clear()
            if self.stop_requested.is_set() or self.stopping.is_set():
                return False
            self._synthetic_releases -= 1
            return True

    def wake_shutdown(self) -> None:
        self.stopping.set()
        self.stop_requested.set()
        self.available.set()
        self._stop_synthetic()
        try:
            os.write(self._shutdown_write, b"\x00")
        except OSError:
            pass

    def _read_exact(self, size: int, *, allow_eof: bool = False) -> bytes | None:
        data = bytearray()
        while len(data) < size and not self.stopping.is_set():
            self.waiting_for_input.set()
            try:
                ready, _, _ = select.select(
                    [self._input_fd, self._shutdown_read], [], []
                )
            finally:
                self.waiting_for_input.clear()
            if self._shutdown_read in ready or self.stopping.is_set():
                return None
            if self._input_fd not in ready:
                continue
            chunk = os.read(self._input_fd, size - len(data))
            if not chunk:
                if allow_eof and not data:
                    return None
                raise ControlProtocolError("truncated control packet", fatal=True)
            data.extend(chunk)
        if self.stopping.is_set():
            return None
        return bytes(data)

    def _read_packet(self) -> bytes | None:
        prefix = self._read_exact(4, allow_eof=True)
        if prefix is None:
            return None
        size = struct.unpack("<I", prefix)[0]
        if size < 8 or size > MAX_PACKET_BYTES - 4:
            raise ControlProtocolError("packet length outside bounds", fatal=True)
        body = self._read_exact(size)
        return prefix + body if body is not None else None

    def _run(self) -> None:
        while not self.stopping.is_set():
            try:
                packet = self._read_packet()
            except BaseException as error:
                self.stop_requested.set()
                self._stop_synthetic()
                self._enqueue(
                    ControlProtocolError(
                        f"invalid control stream: {type(error).__name__}: {error}",
                        fatal=True,
                    )
                )
                return
            if packet is None:
                if not self.stopping.is_set():
                    self.stop_requested.set()
                    self._stop_synthetic()
                    if self._enqueue(None):
                        self._wake_pending_camera_read()
                return
            try:
                message = decode_control_message(packet)
            except ControlProtocolError as error:
                if error.fatal:
                    self.stop_requested.set()
                    self._stop_synthetic()
                else:
                    self._release_synthetic()
                if not self._enqueue(error):
                    return
                continue
            shutdown = (
                isinstance(message, Command) and message.kind == CommandKind.SHUTDOWN
            )
            if shutdown:
                self.stop_requested.set()
            if not self._enqueue(message):
                return
            if shutdown:
                self._stop_synthetic()
            else:
                self._release_synthetic()
            try:
                self._wake_pending_camera_read()
            except Exception as error:
                self.error = ControlProtocolError(
                    f"camera read cancellation failed: {type(error).__name__}: {error}",
                    fatal=True,
                )
                self.stop_requested.set()
                self._stop_synthetic()
                self._enqueue(self.error)
                return

    def close(self) -> None:
        self.wake_shutdown()
        while True:
            try:
                self.commands.get_nowait()
            except queue.Empty:
                break
        self.thread.join(1)
        if not self.thread.is_alive():
            if self._owns_input_fd:
                os.close(self._input_fd)
            os.close(self._shutdown_read)
            os.close(self._shutdown_write)


MAX_PENDING_RATE_SAMPLES = 1200
MAX_PENDING_TRIGGER_EVENTS = 1024
DERIVED_RRD_STOP_THRESHOLD_BYTES = 64 * 1024 * 1024
DERIVED_RRD_DURATION_STOP_THRESHOLD_SECONDS = 600.0


def _rate_slice(batch: RateBatch, start: int) -> RateBatch:
    return RateBatch(
        batch.center_us[start:],
        batch.total_hz[start:],
        batch.on_hz[start:],
        batch.off_hz[start:],
        batch.trigger_hz[start:],
    )


def _trigger_slice(batch: TriggerBatch, start: int) -> TriggerBatch:
    return TriggerBatch(batch.t[start:], batch.ids[start:], batch.rising[start:])


class RerunWorker:
    def __init__(
        self,
        path: pathlib.Path | None,
        width: int = 640,
        height: int = 480,
        spawn: bool = False,
        include_cloud: bool = True,
    ):
        self.path = path
        self.width = width
        self.height = height
        self.spawn = spawn
        self.live_requested = spawn
        self.live_connection_confirmed = False
        global _RERUN_GENERATION
        with _RERUN_GENERATION_LOCK:
            _RERUN_GENERATION += 1
            self.generation = _RERUN_GENERATION
        self.recording_id = uuid.uuid4()
        self.file_status = (
            RerunFileStatus.STARTING if path is not None else RerunFileStatus.DISABLED
        )
        self.file_finalized = False
        self.include_cloud = include_cloud
        self.error = ""
        self.skipped = 0
        self.coalesced_events = 0
        self.sampled_events = 0
        self.rate_samples_dropped = 0
        self.trigger_markers_dropped = 0
        self.derived_recording_stop_requested = False
        self.derived_recording_stop_reason = ""
        self.rrd_final_bytes: int | None = None
        self.rrd_threshold_overshoot_bytes: int | None = None
        self.frame_updates = 0
        self.max_update_hz = 0.0
        self.worker_cpu_seconds = 0.0
        self.max_queue_bytes = 0
        self.max_representation_bytes = 0
        self.rrd_bytes_high_water = 0
        self._file_attached = False
        self._derived_started = 0.0
        self._condition = threading.Condition()
        self._latest: tuple[EventBatch, AcquisitionState] | None = None
        self._rate_diagnostics: RateDiagnostics | None = None
        self._logged_rate_diagnostics: RateDiagnostics | None = None
        self._pending_rates: deque[RateBatch] = deque()
        self._pending_rate_count = 0
        self._pending_triggers: deque[TriggerBatch] = deque()
        self._pending_trigger_count = 0
        self._representation_bytes = 0
        self._processing_event_bytes = 0
        self._last_frame_completion: float | None = None
        self._last_sensor_time_us = 0
        self._closed = False
        self._ready = False
        self._shutdown_deadline: float | None = None
        self._shutdown_timeout_reported = False
        self.notification_count = 0
        self._waiting_for_work = threading.Event()
        self._visualization = EventVisualization(width, height, VisualizationConfig())
        self._thread = threading.Thread(
            target=self._run, name="rerun-visualization", daemon=True
        )
        self._thread.start()

    def submit(
        self,
        events: EventBatch,
        triggers: TriggerBatch,
        diagnostics: AcquisitionState,
        rates: RateBatch | None = None,
    ) -> None:
        with self._condition:
            if self._closed:
                self.skipped += 1
                self.coalesced_events += events.count
                self._notify_observers_locked()
                return
            if self._latest is not None:
                previous_events, _previous_diagnostics = self._latest
                self.skipped += 1
                self.coalesced_events += previous_events.count
            queued_events = EventBatch(
                events.t.copy(), events.x.copy(), events.y.copy(), events.on.copy()
            )
            self._latest = (queued_events, diagnostics)
            if rates is not None:
                self._append_rates(rates)
            self._append_triggers(triggers)
            self._sample_queue_high_water_locked()
            self._notify_observers_locked()

    def submit_rates(self, rates: RateBatch) -> None:
        with self._condition:
            if not self._closed:
                self._append_rates(rates)
                self._sample_queue_high_water_locked()
                self._notify_observers_locked()

    def _notify_observers_locked(self) -> None:
        self.notification_count += 1
        self._condition.notify_all()

    def submit_rate_diagnostics(self, diagnostics: RateDiagnostics) -> None:
        if len(diagnostics.error.encode("utf-8")) > 512:
            raise ValueError("rate diagnostic reason exceeds 512-byte bound")
        with self._condition:
            if not self._closed:
                self._rate_diagnostics = diagnostics
                self._sample_queue_high_water_locked()
                self._notify_observers_locked()

    def _append_rates(self, rates: RateBatch) -> None:
        if rates.count == 0:
            return
        if rates.count > MAX_PENDING_RATE_SAMPLES:
            removed = rates.count - MAX_PENDING_RATE_SAMPLES
            self.rate_samples_dropped += removed
            rates = _rate_slice(rates, removed)
        rates = RateBatch(
            rates.center_us.copy(),
            rates.total_hz.copy(),
            rates.on_hz.copy(),
            rates.off_hz.copy(),
            rates.trigger_hz.copy(),
        )
        while self._pending_rate_count + rates.count > MAX_PENDING_RATE_SAMPLES:
            excess = self._pending_rate_count + rates.count - MAX_PENDING_RATE_SAMPLES
            oldest = self._pending_rates.popleft()
            removed = min(excess, oldest.count)
            self.rate_samples_dropped += removed
            self._pending_rate_count -= removed
            if removed < oldest.count:
                self._pending_rates.appendleft(_rate_slice(oldest, removed))
        self._pending_rates.append(rates)
        self._pending_rate_count += rates.count

    def _append_triggers(self, triggers: TriggerBatch) -> None:
        if triggers.count == 0:
            return
        if triggers.count > MAX_PENDING_TRIGGER_EVENTS:
            removed = triggers.count - MAX_PENDING_TRIGGER_EVENTS
            self.trigger_markers_dropped += removed
            triggers = _trigger_slice(triggers, removed)
        triggers = TriggerBatch(
            triggers.t.copy(), triggers.ids.copy(), triggers.rising.copy()
        )
        while self._pending_trigger_count + triggers.count > MAX_PENDING_TRIGGER_EVENTS:
            excess = (
                self._pending_trigger_count
                + triggers.count
                - MAX_PENDING_TRIGGER_EVENTS
            )
            oldest = self._pending_triggers.popleft()
            removed = min(excess, oldest.count)
            self.trigger_markers_dropped += removed
            self._pending_trigger_count -= removed
            if removed < oldest.count:
                self._pending_triggers.appendleft(_trigger_slice(oldest, removed))
        self._pending_triggers.append(triggers)
        self._pending_trigger_count += triggers.count

    def _queue_bytes_locked(self) -> int:
        pending = sum(
            batch.center_us.nbytes
            + batch.total_hz.nbytes
            + batch.on_hz.nbytes
            + batch.off_hz.nbytes
            + batch.trigger_hz.nbytes
            for batch in self._pending_rates
        )
        pending += sum(
            batch.t.nbytes + batch.ids.nbytes + batch.rising.nbytes
            for batch in self._pending_triggers
        )
        if self._latest is not None:
            events, _diagnostics = self._latest
            pending += (
                events.t.nbytes + events.x.nbytes + events.y.nbytes + events.on.nbytes
            )
        if self._rate_diagnostics is not None:
            pending += 128 + len(self._rate_diagnostics.error.encode("utf-8"))
        return pending + self._representation_bytes + self._processing_event_bytes

    def _sample_queue_high_water_locked(self) -> None:
        self.max_queue_bytes = max(self.max_queue_bytes, self._queue_bytes_locked())

    def _blueprint(self, rr):
        time_range = rr.blueprint.VisibleTimeRange(
            "sensor_time",
            start=rr.blueprint.TimeRangeBoundary.cursor_relative(seconds=-1.0),
            end=rr.blueprint.TimeRangeBoundary.cursor_relative(),
        )
        root = rr.blueprint.Vertical(
            rr.blueprint.Horizontal(
                rr.blueprint.Spatial2DView(
                    origin="events/activity",
                    name="ON/OFF counts per display cell / 50 ms",
                ),
                rr.blueprint.Spatial2DView(
                    origin="events/age", name="Last ON/OFF age (ms; stale at 50 ms)"
                ),
            ),
            rr.blueprint.Horizontal(
                rr.blueprint.TimeSeriesView(
                    origin="signals/rates",
                    name="Event and rising-trigger rate (Hz)",
                    time_ranges=time_range,
                ),
                rr.blueprint.Vertical(
                    rr.blueprint.TimeSeriesView(
                        origin="triggers/edges",
                        name="Trigger edges (count)",
                        time_ranges=time_range,
                    ),
                    rr.blueprint.TextLogView(
                        origin="triggers/markers",
                        name="Trigger markers (sensor-clock µs)",
                    ),
                ),
            ),
            rr.blueprint.Horizontal(
                rr.blueprint.TimeSeriesView(
                    origin="health/packets",
                    name="Acquisition packet counts",
                    time_ranges=time_range,
                ),
                rr.blueprint.TimeSeriesView(
                    origin="health/latency",
                    name="Delivery latency (ms)",
                    time_ranges=time_range,
                ),
                rr.blueprint.TimeSeriesView(
                    origin="health/visualization",
                    name="Visualization losses and bounds",
                    time_ranges=time_range,
                ),
            ),
            rr.blueprint.Spatial3DView(
                origin="events/xy_time", name="XY-time slab (x/y px, z relative ms)"
            ),
        )
        return rr.blueprint.Blueprint(root, collapse_panels=True)

    def _configure_series(self, rr) -> None:
        series = (
            ("signals/rates/total_hz", [235, 235, 235], "Total events (Hz)"),
            ("signals/rates/on_hz", [255, 165, 0], "ON events (Hz)"),
            ("signals/rates/off_hz", [0, 210, 255], "OFF events (Hz)"),
            (
                "signals/rates/rising_trigger_hz",
                [255, 220, 0],
                "Rising trigger edges (Hz)",
            ),
            ("triggers/edges/rising", [255, 165, 0], "Rising edge (count)"),
            ("triggers/edges/falling", [0, 210, 255], "Falling edge (count)"),
            ("health/packets/backlog", [255, 190, 70], "Backlog (packets)"),
            ("health/packets/dropped", [255, 80, 80], "Dropped packets (packets)"),
            ("health/latency/delivery_ms", [160, 210, 255], "Delivery latency (ms)"),
            (
                "health/visualization/coalesced_batches",
                [255, 165, 0],
                "Coalesced batches",
            ),
            (
                "health/visualization/coalesced_events",
                [255, 90, 90],
                "Coalesced events",
            ),
            (
                "health/visualization/aggregated_events",
                [110, 255, 160],
                "Events aggregated before sampling",
            ),
            (
                "health/visualization/history_evicted_events",
                [255, 220, 0],
                "Evicted history events",
            ),
            (
                "health/visualization/rate_bins_dropped",
                [120, 220, 255],
                "Dropped rate bins",
            ),
            (
                "health/visualization/trigger_markers_dropped",
                [255, 120, 200],
                "Dropped trigger markers",
            ),
            (
                "health/visualization/xyt_raw_retained",
                [160, 210, 255],
                "Retained XY-time source events",
            ),
            (
                "health/visualization/xyt_sampled",
                [110, 255, 160],
                "XY-time points displayed",
            ),
            (
                "health/visualization/xyt_slab_clipped",
                [255, 120, 200],
                "Clipped XY-time slabs",
            ),
            (
                "health/visualization/representation_bytes",
                [200, 180, 255],
                "Representation bytes",
            ),
            (
                "health/visualization/queue_bytes",
                [120, 220, 255],
                "Visualization queued bytes",
            ),
            (
                "health/visualization/queue_high_water_bytes",
                [255, 190, 70],
                "Visualization queue high-water bytes",
            ),
            (
                "health/visualization/max_update_hz",
                [160, 255, 190],
                "Maximum observed update rate (Hz)",
            ),
            (
                "health/visualization/derived_recording_bytes",
                [255, 140, 180],
                "Derived recording bytes",
            ),
        )
        for path, color, name in series:
            rr.log(path, rr.SeriesLines(colors=color, names=name), static=True)

    def _log_rate_batches(self, rr, batches: tuple[RateBatch, ...]) -> None:
        paths = (
            "signals/rates/total_hz",
            "signals/rates/on_hz",
            "signals/rates/off_hz",
            "signals/rates/rising_trigger_hz",
        )
        for batch in batches:
            for index in range(batch.count):
                timestamp = int(batch.center_us[index])
                rr.set_time("sensor_time", duration=np.timedelta64(timestamp, "us"))
                values = (
                    batch.total_hz[index],
                    batch.on_hz[index],
                    batch.off_hz[index],
                    batch.trigger_hz[index],
                )
                for path, value in zip(paths, values):
                    rr.log(path, rr.Scalars(float(value)))

    def _log_trigger_batches(self, rr, batches: tuple[TriggerBatch, ...]) -> None:
        for batch in batches:
            for timestamp_value, channel_value, rising_value in zip(
                batch.t, batch.ids, batch.rising
            ):
                timestamp = int(timestamp_value)
                rising = bool(rising_value)
                edge = "rising" if rising else "falling"
                rr.set_time("sensor_time", duration=np.timedelta64(timestamp, "us"))
                rr.log(f"triggers/edges/{edge}", rr.Scalars(1.0))
                rr.log(
                    "triggers/markers",
                    rr.TextLog(
                        f"{timestamp} µs · channel {int(channel_value)} · {edge}"
                    ),
                )

    def _log_health(self, rr, frame, diagnostics: AcquisitionState | None) -> None:
        if diagnostics is not None:
            if diagnostics.driver_status_available:
                rr.log("health/packets/backlog", rr.Scalars(float(diagnostics.backlog)))
                rr.log(
                    "health/latency/delivery_ms",
                    rr.Scalars(float(diagnostics.delivery_latency_ms)),
                )
            if diagnostics.dropped_packets_available:
                rr.log(
                    "health/packets/dropped",
                    rr.Scalars(float(diagnostics.dropped_packets)),
                )
        values = (
            ("coalesced_batches", self.skipped),
            ("coalesced_events", self.coalesced_events),
            ("aggregated_events", self._visualization.total_events_aggregated),
            ("history_evicted_events", frame.history_evicted_events),
            ("rate_bins_dropped", self.rate_samples_dropped),
            (
                "trigger_markers_dropped",
                self.trigger_markers_dropped
                + self._visualization.trigger_history_evicted,
            ),
            ("xyt_raw_retained", frame.point_raw_events),
            ("xyt_sampled", frame.point_sampled_events),
            ("xyt_slab_clipped", int(frame.point_slab_clipped)),
            ("representation_bytes", frame.memory_bytes),
            ("queue_bytes", self.snapshot().queue_bytes),
            ("queue_high_water_bytes", self.max_queue_bytes),
            ("max_update_hz", self.max_update_hz),
            ("derived_recording_bytes", self.rrd_bytes_high_water),
        )
        for name, value in values:
            rr.log(f"health/visualization/{name}", rr.Scalars(float(value)))

    def _log_rate_diagnostics(self, rr, diagnostics: RateDiagnostics) -> None:
        if diagnostics == self._logged_rate_diagnostics:
            return
        rr.set_time(
            "sensor_time", duration=np.timedelta64(self._last_sensor_time_us, "us")
        )
        for message in diagnostics.rrd_messages():
            rr.log("health/derived_rates/completeness", rr.TextLog(message))
        rr.get_global_data_recording().flush()
        self._logged_rate_diagnostics = diagnostics
        self._maybe_stop_derived_recording(rr)

    def _log_frame(self, rr, diagnostics: AcquisitionState | None) -> None:
        sensor_time_us = max(
            self._last_sensor_time_us,
            diagnostics.sensor_clock_us if diagnostics is not None else 0,
        )
        frame = self._visualization.render(
            sensor_time_us, include_cloud=self.include_cloud
        )
        rr.set_time("sensor_time", duration=np.timedelta64(frame.sensor_time_us, "us"))
        rr.log("events/activity", rr.Image(activity_rgb(frame)))
        rr.log("events/age", rr.Image(age_rgb(frame)))
        rr.log(
            "events/xy_time",
            rr.Points3D(frame.points_xyz, colors=frame.points_rgb, radii=0.8),
        )
        self.sampled_events += frame.point_sampled_events
        with self._condition:
            self._representation_bytes = frame.memory_bytes
            self.max_representation_bytes = max(
                self.max_representation_bytes, frame.memory_bytes
            )
            self._sample_queue_high_water_locked()
        self._log_health(rr, frame, diagnostics)
        rr.get_global_data_recording().flush()
        completed_at = time.monotonic()
        with self._condition:
            if self._last_frame_completion is not None:
                interval = completed_at - self._last_frame_completion
                if interval > 0:
                    self.max_update_hz = max(self.max_update_hz, 1.0 / interval)
            self._last_frame_completion = completed_at
            self.frame_updates += 1
            self._notify_observers_locked()
        self._maybe_stop_derived_recording(rr)

    def _maybe_stop_derived_recording(self, rr) -> None:
        if not self._file_attached or self.path is None:
            return
        try:
            size = self.path.stat().st_size
        except FileNotFoundError:
            return
        self.rrd_bytes_high_water = max(self.rrd_bytes_high_water, size)
        elapsed = time.monotonic() - self._derived_started
        size_threshold_reached = size >= DERIVED_RRD_STOP_THRESHOLD_BYTES
        duration_threshold_reached = (
            elapsed >= DERIVED_RRD_DURATION_STOP_THRESHOLD_SECONDS
        )
        if not size_threshold_reached and not duration_threshold_reached:
            return
        self.derived_recording_stop_requested = True
        self.derived_recording_stop_reason = (
            "size_threshold" if size_threshold_reached else "duration_threshold"
        )
        with self._condition:
            self._notify_observers_locked()
        sinks = (
            [rr.GrpcSink(url="rerun+http://127.0.0.1:9876/proxy")] if self.spawn else []
        )
        rr.set_sinks(*sinks)
        self._file_attached = False

    def _record_final_derived_size(self) -> None:
        if self.path is None or not (
            self._file_attached or self.derived_recording_stop_requested
        ):
            return
        try:
            self.rrd_final_bytes = self.path.stat().st_size
        except FileNotFoundError as error:
            raise OSError(
                f"Rerun derived recording missing at finalization: {self.path}"
            ) from error
        self.rrd_bytes_high_water = max(self.rrd_bytes_high_water, self.rrd_final_bytes)
        self.rrd_threshold_overshoot_bytes = max(
            0, self.rrd_final_bytes - DERIVED_RRD_STOP_THRESHOLD_BYTES
        )
        with self._condition:
            self.file_status = RerunFileStatus.FINALIZED
            self.file_finalized = True
            self._notify_observers_locked()
        reason = self.derived_recording_stop_reason or "finalized_before_stop_threshold"
        print(
            "Rerun derived recording finalized: "
            f"stop_reason={reason} stop_requested={self.derived_recording_stop_requested} "
            f"size_threshold_bytes={DERIVED_RRD_STOP_THRESHOLD_BYTES} "
            f"finalized_bytes={self.rrd_final_bytes} "
            f"size_threshold_overshoot_bytes={self.rrd_threshold_overshoot_bytes}",
            file=sys.stderr,
            flush=True,
        )

    def _record_error(self, error: Exception) -> None:
        message = f"{type(error).__name__}: {error}"
        with self._condition:
            self.error = f"{self.error}; {message}" if self.error else message
            if self.path is not None:
                self.file_status = RerunFileStatus.FAILED
            self._notify_observers_locked()

    def _run(self) -> None:
        rr = None
        try:
            import rerun as rr

            os.environ["RERUN_TELEMETRY"] = "off"
            blueprint = self._blueprint(rr)
            rr.init(
                "Prophesee Capture companion",
                recording_id=self.recording_id,
                spawn=False,
                default_enabled=True,
                default_blueprint=blueprint,
            )
            if self.path is not None:
                self.path.parent.mkdir(parents=True, exist_ok=True)
                if self.path.exists():
                    raise FileExistsError(
                        f"derived Rerun recording already exists: {self.path}"
                    )
            if self.spawn:
                viewer = (
                    pathlib.Path(rr.__file__).parents[1]
                    / "rerun_cli"
                    / "Rerun.app"
                    / "Contents"
                    / "MacOS"
                    / "Rerun"
                )
                if not viewer.is_file():
                    raise FileNotFoundError(f"bundled Rerun viewer not found: {viewer}")
                rr.spawn(
                    executable_path=str(viewer),
                    port=9876,
                    connect=False,
                    memory_limit="1GiB",
                    server_memory_limit="256MiB",
                    hide_welcome_screen=True,
                )
            sinks = []
            if self.path is not None:
                sinks.append(rr.FileSink(self.path, write_footer=True))
            if self.spawn:
                sinks.append(rr.GrpcSink(url="rerun+http://127.0.0.1:9876/proxy"))
            if sinks:
                rr.set_sinks(*sinks, default_blueprint=blueprint)
            self._file_attached = self.path is not None
            self._derived_started = time.monotonic()
            self._configure_series(rr)
            with self._condition:
                self._ready = True
                if self.path is not None:
                    self.file_status = RerunFileStatus.READY
                self._notify_observers_locked()
            worker_cpu_started = time.thread_time()
            spatial_dirty = False
            diagnostics: AcquisitionState | None = None
            while True:
                with self._condition:
                    self._waiting_for_work.set()
                    self._condition.notify_all()
                    self._condition.wait_for(
                        lambda: (
                            self._closed
                            or self._latest is not None
                            or self._rate_diagnostics is not None
                            or self._pending_rates
                            or self._pending_triggers
                        )
                    )
                    self._waiting_for_work.clear()
                    if (
                        self._closed
                        and self._latest is None
                        and self._rate_diagnostics is None
                        and not self._pending_rates
                        and not self._pending_triggers
                    ):
                        break
                    item, self._latest = self._latest, None
                    rate_diagnostics, self._rate_diagnostics = (
                        self._rate_diagnostics,
                        None,
                    )
                    if item is not None:
                        events_in_flight = item[0]
                        self._processing_event_bytes = (
                            events_in_flight.t.nbytes
                            + events_in_flight.x.nbytes
                            + events_in_flight.y.nbytes
                            + events_in_flight.on.nbytes
                        )
                        self._sample_queue_high_water_locked()
                    rate_batches = tuple(self._pending_rates)
                    trigger_batches = tuple(self._pending_triggers)
                    self._pending_rates.clear()
                    self._pending_rate_count = 0
                    self._pending_triggers.clear()
                    self._pending_trigger_count = 0
                    self._notify_observers_locked()
                if item is not None:
                    events, diagnostics = item
                    self._visualization.add_events(events)
                    with self._condition:
                        self._representation_bytes = self._visualization.memory_bytes
                        self._sample_queue_high_water_locked()
                    del events, events_in_flight, item
                    with self._condition:
                        self._processing_event_bytes = 0
                        self._sample_queue_high_water_locked()
                    self._last_sensor_time_us = max(
                        self._last_sensor_time_us, diagnostics.sensor_clock_us
                    )
                    spatial_dirty = True
                for batch in trigger_batches:
                    self._visualization.add_triggers(batch)
                    if batch.count:
                        self._last_sensor_time_us = max(
                            self._last_sensor_time_us, int(batch.t[-1])
                        )
                        spatial_dirty = True
                if rate_batches:
                    self._log_rate_batches(rr, rate_batches)
                    self._maybe_stop_derived_recording(rr)
                if trigger_batches:
                    self._log_trigger_batches(rr, trigger_batches)
                    self._maybe_stop_derived_recording(rr)
                if rate_diagnostics is not None:
                    self._log_rate_diagnostics(rr, rate_diagnostics)
                if spatial_dirty:
                    self._log_frame(rr, diagnostics)
                    spatial_dirty = False
                else:
                    rr.get_global_data_recording().flush()
                    with self._condition:
                        self._notify_observers_locked()
            rr.get_global_data_recording().flush()
            self._maybe_stop_derived_recording(rr)
        except Exception as error:
            self._record_error(error)
            print(
                f"Rerun visualization failed: {self.error}", file=sys.stderr, flush=True
            )
        finally:
            if rr is not None:
                try:
                    rr.disconnect()
                except Exception as error:
                    self._record_error(
                        RuntimeError(
                            f"Rerun disconnect failed: {type(error).__name__}: {error}"
                        )
                    )
            try:
                self._record_final_derived_size()
            except Exception as error:
                self._record_error(
                    RuntimeError(
                        f"Rerun derived recording finalization failed: {type(error).__name__}: {error}"
                    )
                )
            self.worker_cpu_seconds = time.thread_time() - locals().get(
                "worker_cpu_started", time.thread_time()
            )
            with self._condition:
                self._ready = False
                self._closed = True
                self._notify_observers_locked()

    def close(self) -> bool:
        with self._condition:
            self._closed = True
            self.live_requested = False
            if self._shutdown_deadline is None:
                self._shutdown_deadline = time.monotonic() + 10.0
            deadline = self._shutdown_deadline
            self._notify_observers_locked()
        self._thread.join(max(0.0, deadline - time.monotonic()))
        if self._thread.is_alive():
            with self._condition:
                report_timeout = not self._shutdown_timeout_reported
                self._shutdown_timeout_reported = True
            if report_timeout:
                self._record_error(
                    TimeoutError(
                        "Rerun worker did not stop within its 10 second shutdown deadline"
                    )
                )
        return not self._thread.is_alive() and not self.error

    @staticmethod
    def _reported_phase(
        error: str,
        live_sink_requested: bool,
        file_status: RerunFileStatus = RerunFileStatus.DISABLED,
    ) -> int:
        if error:
            return VisualizationPhase.VisualizationPhase.Failed
        if live_sink_requested:
            return VisualizationPhase.VisualizationPhase.Connecting
        return VisualizationPhase.VisualizationPhase.Disabled

    def snapshot(self) -> VisualizationState:
        with self._condition:
            phase = self._reported_phase(
                self.error, self.live_requested, self.file_status
            )
            queue_bytes = self._queue_bytes_locked()
            skipped = self.skipped
        return VisualizationState(
            phase, self.sampled_events, skipped, queue_bytes, self.error
        )


def _field(obj: object, name: str, default: object = None) -> object:
    if isinstance(obj, dict):
        return obj.get(name, default)
    return getattr(obj, name, default)


def _camera_batches(
    packet: object, status: object
) -> Iterator[tuple[EventBatch, TriggerBatch, object]]:
    event_array = _field(packet, "polarity_events") if packet is not None else None
    trigger_array = _field(packet, "trigger_events") if packet is not None else None
    if event_array is None:
        event_array = np.empty(
            0, dtype=[("t", "<u8"), ("x", "<u2"), ("y", "<u2"), ("on", "u1")]
        )
    if trigger_array is None:
        trigger_array = np.empty(
            0, dtype=[("t", "<u8"), ("id", "u1"), ("rising", "u1")]
        )
    if not {"t", "x", "y", "on"}.issubset(event_array.dtype.names or ()):
        raise ValueError(
            f"unsupported polarity_events fields: {event_array.dtype.names}"
        )
    if not {"t", "id", "rising"}.issubset(trigger_array.dtype.names or ()):
        raise ValueError(
            f"unsupported trigger_events fields: {trigger_array.dtype.names}"
        )
    event_times = np.asarray(event_array["t"])
    trigger_times = np.asarray(trigger_array["t"])
    if event_times.size > 1 and np.any(event_times[1:] < event_times[:-1]):
        raise ValueError("event timestamps must be nondecreasing across chunks")
    if trigger_times.size > 1 and np.any(trigger_times[1:] < trigger_times[:-1]):
        raise ValueError("trigger timestamps must be nondecreasing across chunks")
    if not len(event_array) and not len(trigger_array):
        yield (
            EventBatch(
                *(np.asarray(event_array[name][:0]) for name in ("t", "x", "y", "on"))
            ),
            TriggerBatch(
                *(np.asarray(trigger_array[name][:0]) for name in ("t", "id", "rising"))
            ),
            status,
        )
        return
    event_start = 0
    trigger_start = 0
    previous_event_timestamp = None
    previous_trigger_timestamp = None
    while event_start < len(event_array) or trigger_start < len(trigger_array):
        event_remaining = len(event_array) - event_start
        trigger_remaining = len(trigger_array) - trigger_start
        event_limit = min(
            MAX_BATCH_EVENTS // 2 if trigger_remaining else MAX_BATCH_EVENTS,
            event_remaining,
        )
        trigger_limit = min(
            MAX_BATCH_EVENTS // 2 if event_remaining else MAX_BATCH_EVENTS,
            trigger_remaining,
        )
        boundaries = []
        if event_limit:
            boundaries.append(int(event_times[event_start + event_limit - 1]))
        if trigger_limit:
            boundaries.append(int(trigger_times[trigger_start + trigger_limit - 1]))
        boundary = min(boundaries)
        event_stop = min(
            event_start + event_limit,
            int(np.searchsorted(event_times, boundary, side="right")),
        )
        trigger_stop = min(
            trigger_start + trigger_limit,
            int(np.searchsorted(trigger_times, boundary, side="right")),
        )
        events = EventBatch(
            *(
                np.asarray(event_array[name][event_start:event_stop])
                for name in ("t", "x", "y", "on")
            )
        )
        if events.count:
            if (
                previous_event_timestamp is not None
                and int(events.t[0]) < previous_event_timestamp
            ):
                raise ValueError("event timestamps must be nondecreasing across chunks")
            previous_event_timestamp = int(events.t[-1])
        triggers = TriggerBatch(
            *(
                np.asarray(trigger_array[name][trigger_start:trigger_stop])
                for name in ("t", "id", "rising")
            )
        )
        if triggers.count:
            if (
                previous_trigger_timestamp is not None
                and int(triggers.t[0]) < previous_trigger_timestamp
            ):
                raise ValueError(
                    "trigger timestamps must be nondecreasing across chunks"
                )
            previous_trigger_timestamp = int(triggers.t[-1])
        event_start = event_stop
        trigger_start = trigger_stop
        yield events, triggers, status


def _camera_device_close_allowed(
    camera_owner: CameraEventOwner | None, waiters_quiesced: bool
) -> bool:
    return camera_owner is None or waiters_quiesced


def _camera_packets(
    device: Iterator[object], camera_owner: CameraEventOwner | None
) -> Iterator[tuple[EventBatch, TriggerBatch, object]]:
    while True:
        if STOP:
            return
        try:
            result = (
                camera_owner.read_next(device)
                if camera_owner is not None
                else next(device)
            )
        except StopIteration:
            return
        if result is CAMERA_READ_INTERRUPTED:
            yield from _camera_batches(None, CAMERA_READ_INTERRUPTED)
            continue
        status, packet = result
        for batch in _camera_batches(packet, status):
            if STOP:
                return
            yield batch


def _source_camera(
    serial: str | None, accumulation_ms: int
) -> tuple[
    Iterator[tuple[EventBatch, TriggerBatch, object]],
    DeviceInfo,
    object,
    CameraEventOwner | None,
    str | None,
]:
    import neuromorphic_drivers as nd

    device = nd.open(serial=serial, raw=False, iterator_timeout=None)
    props = device.properties()
    width, height = int(props.width), int(props.height)
    info = DeviceInfo(
        str(_field(props, "name", "Prophesee camera")),
        str(_field(props, "serial", serial or "")),
        width,
        height,
    )

    camera_owner = None
    capability_error = None
    try:
        camera_owner = CameraEventOwner(device)
    except Exception as error:
        capability_error = (
            str(error)
            if isinstance(error, CameraCapabilityError)
            else f"camera read-cancellation capability unavailable: {type(error).__name__}: {error}"
        )
    if camera_owner is not None:
        missing_ticket_methods = tuple(
            name
            for name in (
                "update_configuration_ticket",
                "configuration_request_wait_handle",
            )
            if not callable(getattr(device, name, None))
        )
        if missing_ticket_methods:
            capability_error = (
                "camera SDK lacks "
                + "/".join(missing_ticket_methods)
                + "; configuration completion is unavailable"
            )
    return (
        _camera_packets(device, camera_owner),
        info,
        device,
        camera_owner,
        capability_error,
    )


_CONFIGURATION_RECORDING_PHASES = {
    RecordingPhase.RecordingPhase.Idle: ConfigurationRecordingPhase.IDLE,
    RecordingPhase.RecordingPhase.Starting: ConfigurationRecordingPhase.STARTING,
    RecordingPhase.RecordingPhase.Recording: ConfigurationRecordingPhase.RECORDING,
    RecordingPhase.RecordingPhase.Flushing: ConfigurationRecordingPhase.FLUSHING,
    RecordingPhase.RecordingPhase.Completed: ConfigurationRecordingPhase.COMPLETED,
    RecordingPhase.RecordingPhase.Failed: ConfigurationRecordingPhase.FAILED,
}


def _configuration_recording_state(
    recording: RecordingState, session_generation: int
) -> ConfigurationRecordingState:
    try:
        phase = _CONFIGURATION_RECORDING_PHASES[recording.phase]
    except KeyError as error:
        raise ConfigurationError("unsupported worker recording phase") from error
    return ConfigurationRecordingState(
        phase=phase,
        output_path=recording.path or None,
        session_generation=session_generation,
    )


def _display_configuration_result(
    request: ConfigurationState,
    current: ConfigurationState,
    preview: PreviewWorker,
) -> ConfigurationState:
    unchanged_runtime_state = (
        request.requested == current.requested
        and request.current == current.current
        and request.current_origin == current.current_origin
        and request.applied == current.applied
        and request.applied_origin == current.applied_origin
        and request.readback_mode == current.readback_mode
        and request.transport == current.transport
        and request.recording == current.recording
        and request.acknowledged_request_id == 0
        and request.error is None
    )
    if not unchanged_runtime_state:
        return replace(
            current,
            request_id=request.request_id,
            apply_status=ApplyStatus.REJECTED,
            acknowledged_request_id=0,
            error="display-only request cannot change sensor, transport, or recording state",
        )
    try:
        preview.set_display_settings(request.visualization)
    except (ConfigurationError, ValueError) as error:
        return replace(
            current,
            request_id=request.request_id,
            apply_status=ApplyStatus.REJECTED,
            acknowledged_request_id=0,
            error=str(error),
        )
    return replace(
        current,
        request_id=request.request_id,
        visualization=request.visualization,
        apply_status=ApplyStatus.NOT_REQUESTED,
        acknowledged_request_id=request.request_id,
        error=None,
    )


def _automatic_display_controller_for(
    visualization: VisualizationSettings,
) -> AutomaticDisplayController | None:
    if visualization.display_mode is not DisplayMode.AUTOMATIC:
        return None
    preset_names = {
        DisplayPreset.BALANCED: "balanced",
        DisplayPreset.DETAIL: "detail",
        DisplayPreset.CONTEXT: "context",
    }
    preset_name = preset_names[visualization.display_preset]
    preset = next(
        item for item in inspect_display_policy_presets() if item.name == preset_name
    )
    return AutomaticDisplayController(preset.policy)


def _camera_bias_bounds(device: object) -> dict[str, tuple[int, int]] | None:
    query = getattr(device, "biases_bounds", None)
    if not callable(query):
        return None
    try:
        return normalize_reported_bias_bounds(query())
    except Exception as error:
        print(
            f"camera bias bounds unavailable; keeping bounds unknown: {type(error).__name__}: {error}",
            file=sys.stderr,
            flush=True,
        )
        return None


def _publish_initial_configuration(
    output: OutputWriter,
    controls: DeviceControls,
    state: ConfigurationState,
) -> None:
    if not output.send(controls.capabilities_packet()):
        raise ConfigurationStateDeliveryFailure(state)
    deliver_configuration_state(
        lambda current: output.send(encode_configuration_state(current)), state
    )


def _handle_configuration_request(
    request: ConfigurationState,
    *,
    source_code: int,
    device: object | None,
    camera_owner: CameraEventOwner | None,
    capability_error: str | None,
    controls: DeviceControls | None,
    recording: RecordingState,
    session_generation: int,
    last_request_id: int,
    output: OutputWriter,
) -> tuple[int, bool]:
    try:
        validate_control_request(
            request,
            session_generation=session_generation,
            last_request_id=last_request_id,
        )
    except ControlProtocolError as error:
        return last_request_id, not output.send(
            encode_error(error.category, str(error))
        )
    if source_code != Source.Source.Camera or device is None or controls is None:
        return last_request_id, not output.send(
            encode_error(
                "configuration",
                "sensor configuration is unavailable for replay, synthetic, or disconnected sources",
            )
        )
    if camera_owner is None or capability_error is not None:
        message = (
            capability_error
            or "camera event-driven configuration service is unavailable"
        )
        return request.request_id, not output.send(
            encode_error("configuration", message)
        )
    config_recording = _configuration_recording_state(recording, session_generation)
    try:
        state = controls.submit_request(request, config_recording)
    except ConfigurationError as error:
        return last_request_id, not output.send(
            encode_error("configuration", str(error))
        )
    last_request_id = request.request_id

    def emit_state(current: ConfigurationState) -> bool:
        return output.send(encode_configuration_state(current))

    try:
        deliver_configuration_state(emit_state, state)
        if state.apply_status is ApplyStatus.PENDING:
            controls.submit_pending_ticket(
                camera_owner.update_configuration,
                config_recording,
                start_waiter=camera_owner.start_configuration_waiter,
                emit_state=emit_state,
            )
    except ConfigurationStateDeliveryFailure:
        return last_request_id, True
    except DeviceApplyFailure as error:
        try:
            deliver_configuration_state(emit_state, error.state)
        except ConfigurationStateDeliveryFailure:
            return last_request_id, True
    except Exception as error:
        return last_request_id, not output.send(
            encode_error("configuration", f"{type(error).__name__}: {error}")
        )
    return last_request_id, False


def _reconcile_camera_completions(
    owner: CameraEventOwner,
    controls: DeviceControls,
    recording: RecordingState,
    session_generation: int,
    output: OutputWriter,
) -> bool:
    def emit_state(current: ConfigurationState) -> bool:
        return output.send(encode_configuration_state(current))

    try:
        _reconcile_configuration_ticket_results(
            controls,
            owner.take_ticket_results(),
            recording,
            session_generation,
            emit_state,
        )
    except ConfigurationStateDeliveryFailure:
        return False
    return True


def _stop_camera_configuration_waiters(
    owner: CameraEventOwner,
    controls: DeviceControls,
    recording: RecordingState,
    session_generation: int,
    output: OutputWriter,
    timeout: float = 10.0,
) -> None:
    quiesced, terminal_results = owner.stop_waiters(timeout)
    if not quiesced:
        raise TimeoutError(
            f"configuration waiter did not exit before the {timeout:g} second shutdown deadline"
        )

    def emit_state(current: ConfigurationState) -> bool:
        return output.send(encode_configuration_state(current))

    _reconcile_configuration_ticket_results(
        controls,
        terminal_results,
        recording,
        session_generation,
        emit_state,
    )
    closed_configuration = controls.close_pending_ticket(
        _configuration_recording_state(recording, session_generation)
    )
    if closed_configuration is not None:
        deliver_configuration_state(emit_state, closed_configuration)


def _reconcile_configuration_ticket_results(
    controls: DeviceControls,
    results: tuple[ConfigurationTicketResult, ...],
    recording: RecordingState,
    session_generation: int,
    emit_state: Callable[[ConfigurationState], bool],
) -> None:
    config_recording = _configuration_recording_state(recording, session_generation)
    for result in results:
        controls.reconcile_ticket_completion(
            result,
            config_recording,
            emit_state=emit_state,
        )


def _source_synthetic(
    command_reader: CommandReader, width: int = 64, height: int = 48
) -> Iterator[tuple[EventBatch, TriggerBatch, object]]:
    for batch_no in range(128):
        if STOP:
            return
        if batch_no and not command_reader.wait_for_synthetic_release():
            return
        count = 1024
        base = batch_no * 20_000
        indices = np.arange(count, dtype=np.uint64)
        t = base + indices * 10
        x = ((indices * 7 + batch_no) % width).astype(np.uint16)
        y = ((indices * 13 + batch_no * 3) % height).astype(np.uint16)
        on = ((indices + batch_no) % 2).astype(np.uint8)
        events = EventBatch(t, x, y, on)
        triggers = TriggerBatch(
            np.empty(0, dtype=np.uint64),
            np.empty(0, dtype=np.uint8),
            np.empty(0, dtype=np.uint8),
        )
        yield events, triggers, None


def _list_devices(output: OutputWriter) -> int:
    try:
        import neuromorphic_drivers as nd

        devices = []
        for device in nd.list_devices():
            if _field(device, "error"):
                continue
            name = _field(device, "name", "")
            name = _field(name, "value", name)
            devices.append(DeviceInfo(str(name), str(_field(device, "serial", ""))))
        output.send(encode_devices(devices))
        return 0
    except Exception as error:
        output.send(encode_error("acquisition", f"{type(error).__name__}: {error}"))
        return 2


def _diag(
    output: OutputWriter,
    acquisition: AcquisitionState,
    recording: RecordingState,
    preview: PreviewState,
    visualization: VisualizationState,
) -> None:
    output.send(encode_diagnostics(acquisition, recording, preview, visualization))


def _recording_failure(
    output: OutputWriter,
    sink: RecordingSink,
    acquisition: AcquisitionState,
    preview: PreviewState,
    visualization: VisualizationState,
    error: BaseException,
) -> RecordingState:
    recording = RecordingState(
        RecordingPhase.RecordingPhase.Failed,
        str(sink.path),
        sink.bytes_written,
        sink.events_written,
        sink.triggers_written,
        sink.queued_bytes,
        False,
        f"{type(error).__name__}: {error}",
    )
    output.send(encode_error("recording", recording.error))
    _diag(output, acquisition, recording, preview, visualization)
    return recording


def _driver_health(status: object | None) -> tuple[int, int, float, bool, bool]:
    ring = getattr(status, "ring", None)
    delay = getattr(status, "delay", None)
    if ring is None:
        return 0, 0, 0.0, False, False
    raw_dropped_packets = getattr(ring, "dropped_packets", None)
    dropped_available = type(
        raw_dropped_packets
    ) is int and 0 <= raw_dropped_packets < (1 << 64)
    dropped_packets = raw_dropped_packets if dropped_available else 0
    if not callable(delay):
        return ring.backlog, dropped_packets, 0.0, False, dropped_available
    latency_seconds = delay()
    if latency_seconds is None:
        return ring.backlog, dropped_packets, 0.0, False, dropped_available
    return (
        ring.backlog,
        dropped_packets,
        latency_seconds * 1000.0,
        True,
        dropped_available,
    )


def _recording_configuration_snapshot(
    state: ConfigurationState | None,
    capabilities: Evk4DeviceCapabilities | None,
    recording: RecordingState,
    session_generation: int,
    source_code: int,
) -> RecordingConfigurationSnapshot:
    recordable_state = (
        replace(
            state,
            recording=_configuration_recording_state(recording, session_generation),
        )
        if state is not None
        else None
    )
    return build_recording_configuration_snapshot(
        recordable_state,
        capabilities if source_code == Source.Source.Camera else None,
    )


def _start_record(
    path: str,
    info: DeviceInfo,
    source_kind: str,
    configuration_snapshot: RecordingConfigurationSnapshot | None = None,
) -> RecordingSink:
    out = pathlib.Path(path).expanduser()
    if out.suffix.lower() != ".mcap":
        raise ValueError("recording output must use .mcap")
    return RecordingSink(
        out,
        info.name,
        info.serial,
        info.width,
        info.height,
        source_kind,
        configuration_snapshot=configuration_snapshot,
    )


def run_session(args: argparse.Namespace) -> int:
    global STOP, _CONTROL_WAKE_EVENT
    STOP = False
    signal.signal(signal.SIGINT, request_stop)
    signal.signal(signal.SIGTERM, request_stop)
    output = OutputWriter()
    command_reader = CommandReader()
    _CONTROL_WAKE_EVENT = command_reader
    started = time.monotonic()
    source_kind = args.mode
    rerun_output = getattr(args, "rerun_output", None)
    session_generation = 1
    analysis_runtime: ReplayAnalysisRuntime | None = None
    bias_bounds: dict[str, tuple[int, int]] | None = None
    device_controls: DeviceControls | None = None
    camera_owner: CameraEventOwner | None = None
    camera_capability_error: str | None = None
    control_transport_options: TransportOptions | None = None
    control_visualization_settings: VisualizationSettings | None = None
    try:
        if rerun_output is not None and not args.rerun:
            raise ValueError("--rerun-output requires --rerun")
        if args.mode == "camera":
            (
                packets,
                info,
                device,
                camera_owner,
                camera_capability_error,
            ) = _source_camera(args.serial, args.accumulation_ms)
            if camera_owner is not None:
                command_reader.register_wake_camera_read(camera_owner.wake_read)
            source_code = Source.Source.Camera
            session_generation = time.time_ns()
            bias_bounds = _camera_bias_bounds(device)
            control_transport_options = TransportOptions(
                iterator_timeout_seconds=None,
                raw=False,
                serial_selector=args.serial,
            )
            control_visualization_settings = VisualizationSettings(
                target_fps=int(args.preview_fps),
                accumulation_ms=args.accumulation_ms,
            )
            device_controls = DeviceControls(
                session_generation,
                active_transport=control_transport_options,
                visualization=control_visualization_settings,
                initial_application_shadow=None,
                bias_bounds=bias_bounds,
            )
        elif args.mode == "replay":
            if args.input is None:
                raise ValueError("replay requires --input")
            if args.output is not None:
                raise ValueError("replay does not support --output")
            device = None
            source_code = Source.Source.Replay
            if args.replay_analysis:
                session_generation = time.time_ns()
                analysis_runtime = ReplayAnalysisRuntime(
                    args.input,
                    session_generation,
                    stop_event=command_reader.stop_requested,
                    on_progress=lambda event: output.send(
                        encode_replay_analysis_progress(event)
                    ),
                    on_result=lambda result: output.send(
                        encode_replay_analysis_result(result)
                    ),
                )
                info = analysis_runtime.reader.device
                packets = ()
            else:
                packets, info = open_replay(
                    args.input,
                    stop_event=command_reader.stop_requested,
                )
        else:
            packets = _source_synthetic(command_reader, args.width, args.height)
            info = DeviceInfo("synthetic-labeled-fixture", "", args.width, args.height)
            device = None
            source_code = Source.Source.Synthetic
    except Exception as error:
        message = f"{type(error).__name__}: {error}"
        output.send(encode_error("acquisition", message))
        if args.mode == "replay":
            output.send(encode_finished(0, time.monotonic() - started, message))
        command_reader.close()
        _CONTROL_WAKE_EVENT = None
        output.finish()
        return 2

    preview = PreviewWorker(
        info.width, info.height, args.accumulation_ms, args.preview_fps, output
    )
    rerun: RerunWorker | None = None
    sink: RecordingSink | None = None
    rec_state = RecordingState()
    vis_state = VisualizationState()
    acq = AcquisitionState()
    error_text = ""
    reported_visualization_error = ""

    def report_visualization_failure() -> None:
        nonlocal error_text, reported_visualization_error
        if rerun is None or not rerun.error:
            return
        message = rerun.error
        if message != reported_visualization_error:
            output.send(encode_error("visualization", message))
            reported_visualization_error = message
        terminal_error = f"visualization: {message}"
        if terminal_error not in error_text:
            error_text = (
                terminal_error if not error_text else f"{error_text}; {terminal_error}"
            )

    rate = RateAccumulator()
    rate_error: str | None = None
    rate_skipped_events = 0
    rate_skipped_on_events = 0
    rate_skipped_off_events = 0
    rate_skipped_rising_triggers = 0
    rate_stranded_events = 0
    rate_stranded_on_events = 0
    rate_stranded_off_events = 0
    rate_stranded_rising_triggers = 0
    rate_seen_events = 0
    rate_seen_on_events = 0
    rate_seen_off_events = 0
    rate_seen_rising_triggers = 0

    def rate_metadata() -> RateDiagnostics:
        published_on_events, published_off_events, published_rising_triggers = (
            rate.published_counts
        )
        return RateDiagnostics(
            empty_windows_omitted=rate.empty_windows_omitted,
            error=rate_error or "",
            skipped_events=rate_skipped_events,
            skipped_on_events=rate_skipped_on_events,
            skipped_off_events=rate_skipped_off_events,
            skipped_rising_triggers=rate_skipped_rising_triggers,
            stranded_events=rate_stranded_events,
            stranded_on_events=rate_stranded_on_events,
            stranded_off_events=rate_stranded_off_events,
            stranded_rising_triggers=rate_stranded_rising_triggers,
            seen_events=rate_seen_events,
            seen_on_events=rate_seen_on_events,
            seen_off_events=rate_seen_off_events,
            seen_rising_triggers=rate_seen_rising_triggers,
            published_events=published_on_events + published_off_events,
            published_on_events=published_on_events,
            published_off_events=published_off_events,
            published_rising_triggers=published_rising_triggers,
        )

    total = positive = negative = 0
    last_rate = (0.0, 0.0, 0.0)
    if args.output:
        try:
            rec_state = RecordingState(
                RecordingPhase.RecordingPhase.Starting,
                str(pathlib.Path(args.output).expanduser()),
            )
            _diag(output, acq, rec_state, preview.snapshot(), vis_state)
            snapshot = _recording_configuration_snapshot(
                device_controls.state if device_controls is not None else None,
                decode_device_capabilities(device_controls.capabilities_packet())
                if device_controls is not None
                else None,
                rec_state,
                session_generation,
                source_code,
            )
            sink = _start_record(args.output, info, source_kind, snapshot)
            rec_state = replace(
                rec_state, phase=RecordingPhase.RecordingPhase.Recording
            )
        except Exception as error:
            rec_state = RecordingState(
                RecordingPhase.RecordingPhase.Failed,
                str(args.output),
                error=f"{type(error).__name__}: {error}",
            )
            output.send(encode_error("recording", rec_state.error))
    if args.rerun:
        try:
            rrd = (
                pathlib.Path(rerun_output).expanduser()
                if rerun_output is not None
                else pathlib.Path(args.output).with_suffix(".rrd")
                if args.output
                else None
            )
            rerun = RerunWorker(
                rrd, info.width, info.height, spawn=rerun_output is None
            )
            vis_state = rerun.snapshot()
        except Exception as error:
            vis_state = VisualizationState(
                VisualizationPhase.VisualizationPhase.Failed,
                error=f"{type(error).__name__}: {error}",
            )
            error_text = f"visualization: {vis_state.error}"
            output.send(encode_error("visualization", vis_state.error))
    output.send(encode_ready(source_code, info))
    if analysis_runtime is not None:
        output.send(
            encode_replay_analysis_ready(
                analysis_runtime.generation,
                analysis_runtime.snapshot(),
            )
        )
    if camera_capability_error is not None:
        output.send(encode_error("configuration", camera_capability_error))
    runtime_configuration = None
    automatic_display_controller: AutomaticDisplayController | None = None
    try:
        initial_state = initial_configuration_state(
            session_generation=session_generation,
            transport=control_transport_options or TransportOptions(),
            visualization=control_visualization_settings
            or VisualizationSettings(
                target_fps=int(args.preview_fps),
                accumulation_ms=args.accumulation_ms,
            ),
            recording=_configuration_recording_state(rec_state, session_generation),
            initial_application_shadow=None,
        )
        runtime_configuration = initial_state
        if device_controls is not None:
            _publish_initial_configuration(output, device_controls, initial_state)
        elif not output.send(encode_configuration_state(initial_state)):
            raise ConfigurationStateDeliveryFailure(initial_state)
        automatic_display_controller = _automatic_display_controller_for(
            initial_state.visualization
        )
    except ConfigurationStateDeliveryFailure:
        STOP = True
    except Exception as error:
        runtime_configuration = None
        device_controls = None
        output.send(encode_error("configuration", f"{type(error).__name__}: {error}"))
    _diag(output, acq, rec_state, preview.snapshot(), vis_state)
    iterator = iter(packets)
    exhausted = False
    last_request_id = INITIAL_CONFIGURATION_REQUEST_ID
    try:
        while not STOP and (not exhausted or analysis_runtime is not None):
            command_reader.available.clear()
            if (
                camera_owner is not None
                and device_controls is not None
                and not _reconcile_camera_completions(
                    camera_owner,
                    device_controls,
                    rec_state,
                    session_generation,
                    output,
                )
            ):
                STOP = True
            while True:
                try:
                    command = command_reader.commands.get_nowait()
                except queue.Empty:
                    break
                if command is None:
                    STOP = True
                    break
                if isinstance(command, ControlProtocolError):
                    if not output.send(encode_error(command.category, str(command))):
                        STOP = True
                    if command.fatal:
                        error_text = f"control input: {command}"
                        STOP = True
                    if STOP:
                        break
                    continue
                if isinstance(command, ConfigurationState):
                    try:
                        validate_control_request(
                            command,
                            session_generation=session_generation,
                            last_request_id=last_request_id,
                        )
                    except ControlProtocolError as error:
                        message = str(error)
                        if source_code != Source.Source.Camera:
                            message = (
                                f"{message}; sensor configuration is unavailable for "
                                "replay, synthetic, or disconnected sources"
                            )
                        delivery_failed = not output.send(
                            encode_error(error.category, message)
                        )
                    else:
                        if runtime_configuration is not None and (
                            command.visualization != runtime_configuration.visualization
                        ):
                            state = _display_configuration_result(
                                command, runtime_configuration, preview
                            )
                            delivery_failed = not output.send(
                                encode_configuration_state(state)
                            )
                            if not delivery_failed:
                                runtime_configuration = state
                                if (
                                    state.acknowledged_request_id == state.request_id
                                    and state.apply_status is ApplyStatus.NOT_REQUESTED
                                ):
                                    automatic_display_controller = (
                                        _automatic_display_controller_for(
                                            state.visualization
                                        )
                                    )
                                last_request_id = command.request_id
                                _diag(
                                    output,
                                    acq,
                                    rec_state,
                                    preview.snapshot(),
                                    vis_state,
                                )
                        else:
                            last_request_id, delivery_failed = (
                                _handle_configuration_request(
                                    command,
                                    source_code=source_code,
                                    device=device,
                                    camera_owner=camera_owner,
                                    capability_error=camera_capability_error,
                                    controls=device_controls,
                                    recording=rec_state,
                                    session_generation=session_generation,
                                    last_request_id=last_request_id,
                                    output=output,
                                )
                            )
                            if (
                                device_controls is not None
                                and device_controls.state is not None
                            ):
                                runtime_configuration = device_controls.state
                    if delivery_failed:
                        STOP = True
                        error_text = error_text or "configuration state delivery failed"
                        break
                    continue
                if isinstance(command, ReplayAnalysisRequest):
                    if (
                        analysis_runtime is None
                        or source_code != Source.Source.Replay
                        or sink is not None
                    ):
                        replay_result = ReplayAnalysisResult(
                            command.generation,
                            command.request_id,
                            ReplayOutcomeKind.REJECTED,
                            message="replay analysis is unavailable outside a non-recording replay session",
                        )
                    else:
                        try:
                            replay_result = analysis_runtime.handle_request(command)
                        except Exception as error:
                            replay_result = ReplayAnalysisResult(
                                command.generation,
                                command.request_id,
                                ReplayOutcomeKind.REJECTED,
                                message=f"{type(error).__name__}: {error}",
                            )
                        if (
                            replay_result is not None
                            and replay_result.outcome == ReplayOutcomeKind.APPLIED
                            and replay_result.temporal_state_reset
                        ):
                            rate = RateAccumulator()
                            last_rate = (0.0, 0.0, 0.0)
                            preview.reset()
                        if command.operation.kind in (
                            ReplayOperationKind.SEEK,
                            ReplayOperationKind.STEP_BACKWARD,
                            ReplayOperationKind.STEP_FORWARD,
                            ReplayOperationKind.SET_FILTERS,
                            ReplayOperationKind.SET_BYPASS,
                            ReplayOperationKind.RESET_FILTERS,
                            ReplayOperationKind.SET_PLAYBACK,
                        ):
                            exhausted = False
                    if replay_result is not None and not output.send(
                        encode_replay_analysis_result(replay_result)
                    ):
                        STOP = True
                        break
                    continue
                if isinstance(command, ReplayExportCancelRequest):
                    if (
                        analysis_runtime is not None
                        and source_code == Source.Source.Replay
                    ):
                        analysis_runtime.cancel_export(
                            command.generation,
                            command.export_request_id,
                        )
                    continue
                if not isinstance(command, Command):
                    if not output.send(
                        encode_error("control", "unexpected control message type")
                    ):
                        STOP = True
                    if STOP:
                        break
                    continue
                if command.kind == CommandKind.START_RECORDING:
                    if source_code == Source.Source.Replay:
                        output.send(
                            encode_error(
                                "recording", "recording is unavailable during replay"
                            )
                        )
                        continue
                    if sink is not None:
                        message = (
                            "recording is already active"
                            if rec_state.phase
                            == RecordingPhase.RecordingPhase.Recording
                            else "previous recording failed; this session cannot start another recording"
                        )
                        output.send(encode_error("recording", message))
                    else:
                        try:
                            rec_state = RecordingState(
                                RecordingPhase.RecordingPhase.Starting, command.path
                            )
                            _diag(output, acq, rec_state, preview.snapshot(), vis_state)
                            snapshot = _recording_configuration_snapshot(
                                device_controls.state
                                if device_controls is not None
                                else runtime_configuration,
                                decode_device_capabilities(
                                    device_controls.capabilities_packet()
                                )
                                if device_controls is not None
                                else None,
                                rec_state,
                                session_generation,
                                source_code,
                            )
                            sink = _start_record(
                                command.path, info, source_kind, snapshot
                            )
                            rec_state = replace(
                                rec_state, phase=RecordingPhase.RecordingPhase.Recording
                            )
                        except Exception as error:
                            sink = None
                            rec_state = RecordingState(
                                RecordingPhase.RecordingPhase.Failed,
                                command.path,
                                error=f"{type(error).__name__}: {error}",
                            )
                            output.send(encode_error("recording", rec_state.error))
                    _diag(output, acq, rec_state, preview.snapshot(), vis_state)
                elif command.kind == CommandKind.STOP_RECORDING:
                    if (
                        sink is not None
                        and rec_state.phase == RecordingPhase.RecordingPhase.Recording
                    ):
                        rec_state = replace(
                            rec_state,
                            phase=RecordingPhase.RecordingPhase.Flushing,
                            finalized=False,
                        )
                        _diag(output, acq, rec_state, preview.snapshot(), vis_state)
                        current = sink
                        try:
                            current.finish()
                        except Exception as error:
                            failure = error
                            if current._thread.is_alive():
                                try:
                                    current.finish()
                                except Exception as cleanup_error:
                                    failure = RuntimeError(
                                        f"{type(error).__name__}: {error}; bounded cleanup failed: "
                                        f"{type(cleanup_error).__name__}: {cleanup_error}"
                                    )
                                else:
                                    failure = RuntimeError(
                                        f"{type(error).__name__}: {error}; bounded cleanup completed"
                                    )
                            rec_state = _recording_failure(
                                output,
                                current,
                                acq,
                                preview.snapshot(),
                                vis_state,
                                failure,
                            )
                            error_text = (
                                rec_state.error
                                if not error_text
                                else f"{error_text}; recording: {rec_state.error}"
                            )
                        else:
                            rec_state = RecordingState(
                                RecordingPhase.RecordingPhase.Completed,
                                str(current.path),
                                current.bytes_written,
                                current.events_written,
                                current.triggers_written,
                                current.queued_bytes,
                                True,
                            )
                            sink = None
                            _diag(output, acq, rec_state, preview.snapshot(), vis_state)
                elif command.kind == CommandKind.PAUSE_PREVIEW:
                    preview.set_paused(True)
                    _diag(output, acq, rec_state, preview.snapshot(), vis_state)
                elif command.kind == CommandKind.RESUME_PREVIEW:
                    preview.set_paused(False)
                    _diag(output, acq, rec_state, preview.snapshot(), vis_state)
                elif command.kind == CommandKind.ENABLE_RERUN:
                    if rerun is None:
                        try:
                            path = (
                                pathlib.Path(args.output).with_suffix(".rrd")
                                if args.output
                                else None
                            )
                            rerun = RerunWorker(
                                path, info.width, info.height, spawn=True
                            )
                            vis_state = rerun.snapshot()
                        except Exception as error:
                            vis_state = VisualizationState(
                                VisualizationPhase.VisualizationPhase.Failed,
                                error=f"{type(error).__name__}: {error}",
                            )
                            terminal_error = f"visualization: {vis_state.error}"
                            error_text = (
                                terminal_error
                                if not error_text
                                else f"{error_text}; {terminal_error}"
                            )
                            output.send(encode_error("visualization", vis_state.error))
                    elif rerun._thread.is_alive() and rerun._closed:
                        vis_state = rerun.snapshot()
                        report_visualization_failure()
                    _diag(output, acq, rec_state, preview.snapshot(), vis_state)
                elif command.kind == CommandKind.DISABLE_RERUN:
                    if rerun is not None:
                        closed_cleanly = rerun.close()
                        vis_state = rerun.snapshot()
                        report_visualization_failure()
                        if not rerun._thread.is_alive():
                            rerun = None
                            if closed_cleanly:
                                vis_state = VisualizationState()
                    else:
                        vis_state = VisualizationState()
                    _diag(output, acq, rec_state, preview.snapshot(), vis_state)
                elif command.kind == CommandKind.SHUTDOWN:
                    STOP = True
                    break
            if command_reader.error is not None:
                error = command_reader.error
                command_reader.error = None
                if not output.send(encode_error(error.category, str(error))):
                    STOP = True
                error_text = f"control input: {error}"
                STOP = True
            if STOP:
                break
            if STOP:
                break
            if analysis_runtime is not None:
                replay_packet = analysis_runtime.take_pending_packet()
                if replay_packet is None:
                    if not analysis_runtime.playing or exhausted:
                        command_reader.available.wait()
                        continue
                    replay_packet = analysis_runtime.next_packet()
                    if replay_packet is None:
                        exhausted = True
                        continue
                events, triggers, driver_status = replay_packet
            else:
                try:
                    events, triggers, driver_status = next(iterator)
                except StopIteration:
                    exhausted = True
                    break
            if events.count:
                total += events.count
                positive += int(np.count_nonzero(events.on))
                negative += events.count - int(np.count_nonzero(events.on))
            if analysis_runtime is None:
                rate.add_triggers(triggers)
                event_rates = rate.add_events(events)
            else:
                event_rates = rate.add_pair(events, triggers)
            if event_rates.count:
                last_rate = (
                    float(event_rates.total_hz[-1]),
                    float(event_rates.on_hz[-1]),
                    float(event_rates.off_hz[-1]),
                )
            clock = max(
                int(events.t[-1]) if events.count else 0,
                int(triggers.t[-1]) if triggers.count else 0,
            )
            acq = AcquisitionState(
                clock,
                total,
                positive,
                negative,
                *last_rate,
                *_driver_health(driver_status),
            )
            recording_error = None
            if (
                sink is not None
                and rec_state.phase == RecordingPhase.RecordingPhase.Recording
            ):
                try:
                    if sink.error is not None:
                        recording_error = OSError(f"MCAP writer failed: {sink.error}")
                    else:
                        if events.count:
                            sink.submit("/events", clock, events.encode())
                        if triggers.count:
                            sink.submit("/triggers", clock, triggers.encode())
                        if event_rates.count:
                            sink.submit("/dsp/rates", clock, event_rates.encode())
                except Exception as error:
                    recording_error = error
                if recording_error is not None:
                    rec_state = _recording_failure(
                        output,
                        sink,
                        acq,
                        preview.snapshot(),
                        vis_state,
                        recording_error,
                    )
                    error_text = (
                        rec_state.error
                        if not error_text
                        else f"{error_text}; recording: {rec_state.error}"
                    )
            if (
                events.count
                and automatic_display_controller is not None
                and runtime_configuration is not None
                and runtime_configuration.visualization.display_mode
                == DisplayMode.AUTOMATIC
            ):
                current_preview = preview.snapshot()
                adjustment = automatic_display_controller.observe(
                    events,
                    VisualizationConfig(
                        display_window_us=current_preview.accumulation_ms * 1000
                    ),
                )
                if adjustment is not None:
                    adjusted_window_ms = (
                        adjustment.configuration.display_window_us // 1000
                    )
                    if adjusted_window_ms != current_preview.accumulation_ms:
                        preview.set_display_settings(
                            replace(
                                runtime_configuration.visualization,
                                accumulation_ms=adjusted_window_ms,
                            )
                        )
            if events.count and not preview.paused:
                preview.submit(events)
            if rerun is not None:
                rerun.submit(events, triggers, acq, event_rates)
                vis_state = rerun.snapshot()
            rec_state = RecordingState(
                rec_state.phase,
                rec_state.path,
                sink.bytes_written if sink else rec_state.bytes_written,
                sink.events_written if sink else rec_state.events_written,
                sink.triggers_written if sink else rec_state.triggers_written,
                sink.queued_bytes if sink else 0,
                rec_state.finalized,
                rec_state.error,
            )
            _diag(output, acq, rec_state, preview.snapshot(), vis_state)
    except Exception as error:
        replay_shutdown = (
            analysis_runtime is not None
            and command_reader.stop_requested.is_set()
            and isinstance(error, ReplayCancelled)
        )
        if not replay_shutdown:
            acquisition_error = f"{type(error).__name__}: {error}"
            error_text = (
                acquisition_error
                if not error_text
                else f"{error_text}; acquisition: {acquisition_error}"
            )
            output.send(encode_error("acquisition", acquisition_error))
            if sink is not None:
                if rec_state.phase == RecordingPhase.RecordingPhase.Failed:
                    rec_state = replace(
                        rec_state,
                        bytes_written=sink.bytes_written,
                        events_written=sink.events_written,
                        triggers_written=sink.triggers_written,
                        queue_bytes=sink.queued_bytes,
                    )
                else:
                    rec_state = RecordingState(
                        RecordingPhase.RecordingPhase.Failed,
                        str(sink.path),
                        sink.bytes_written,
                        sink.events_written,
                        sink.triggers_written,
                        sink.queued_bytes,
                        False,
                        acquisition_error,
                    )
            _diag(output, acq, rec_state, preview.snapshot(), vis_state)
    finally:
        STOP = True
        command_reader.close()
        _CONTROL_WAKE_EVENT = None
        if analysis_runtime is not None:
            try:
                analysis_runtime.close()
            except Exception as error:
                message = (
                    f"replay analysis cleanup failed: {type(error).__name__}: {error}"
                )
                error_text = message if not error_text else f"{error_text}; {message}"
                output.send(encode_error("replay_analysis", message))
        camera_waiters_quiesced = True
        if camera_owner is not None and device_controls is not None:
            try:
                _stop_camera_configuration_waiters(
                    camera_owner,
                    device_controls,
                    rec_state,
                    session_generation,
                    output,
                )
            except Exception as error:
                camera_waiters_quiesced = False
                message = (
                    "cleanupFailed: configuration shutdown failed: "
                    f"{type(error).__name__}: {error}"
                )
                error_text = message if not error_text else f"{error_text}; {message}"
                output.send(encode_error("configuration", message))
                _FAILED_CAMERA_OWNERSHIP.append((device, camera_owner))
        final_rates = rate.finish()
        if rerun is not None and final_rates.count:
            rerun.submit_rates(final_rates)
        if (
            sink is not None
            and rec_state.phase == RecordingPhase.RecordingPhase.Recording
            and final_rates.count
        ):
            try:
                sink.submit("/dsp/rates", acq.sensor_clock_us, final_rates.encode())
            except Exception as error:
                rec_state = _recording_failure(
                    output, sink, acq, preview.snapshot(), vis_state, error
                )
                error_text = (
                    rec_state.error
                    if not error_text
                    else f"{error_text}; recording: {rec_state.error}"
                )
        if sink is not None:
            try:
                if sink._thread.is_alive():
                    sink.finish(rate_metadata())
                if (
                    sink.error is not None
                    and rec_state.phase != RecordingPhase.RecordingPhase.Failed
                ):
                    raise OSError(f"MCAP writer failed: {sink.error}") from sink.error
                if rec_state.phase == RecordingPhase.RecordingPhase.Failed:
                    rec_state = replace(
                        rec_state,
                        bytes_written=sink.bytes_written,
                        events_written=sink.events_written,
                        triggers_written=sink.triggers_written,
                        queue_bytes=sink.queued_bytes,
                        finalized=False,
                    )
                else:
                    rec_state = RecordingState(
                        RecordingPhase.RecordingPhase.Completed,
                        str(sink.path),
                        sink.bytes_written,
                        sink.events_written,
                        sink.triggers_written,
                        sink.queued_bytes,
                        True,
                    )
            except Exception as error:
                cleanup_error = error
                if (
                    rec_state.phase == RecordingPhase.RecordingPhase.Failed
                    and rec_state.error
                ):
                    cleanup_error = RuntimeError(
                        f"{rec_state.error}; bounded cleanup: {type(error).__name__}: {error}"
                    )
                rec_state = _recording_failure(
                    output, sink, acq, preview.snapshot(), vis_state, cleanup_error
                )
                error_text = (
                    rec_state.error
                    if not error_text
                    else f"{error_text}; recording: {rec_state.error}"
                )
        if rerun is not None:
            rerun.close()
            vis_state = rerun.snapshot()
            report_visualization_failure()
        preview.close(flush=source_code == Source.Source.Replay)
        _diag(output, acq, rec_state, preview.snapshot(), vis_state)
        if device is not None and _camera_device_close_allowed(
            camera_owner, camera_waiters_quiesced
        ):
            close = getattr(device, "close", None)
            if callable(close):
                close()
        output.send(encode_finished(total, time.monotonic() - started, error_text))
        clean = output.finish()
    return 0 if clean and not error_text else 3


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("mode", choices=("devices", "camera", "synthetic", "replay"))
    parser.add_argument("--serial")
    parser.add_argument("--accumulation-ms", type=int, default=50)
    parser.add_argument("--preview-fps", type=float, default=30.0)
    parser.add_argument("--rerun", action="store_true")
    parser.add_argument("--rerun-output", type=pathlib.Path)
    parser.add_argument("--output", type=pathlib.Path)
    parser.add_argument(
        "--duration",
        type=float,
        help="Deprecated and ignored; synthetic input ends on EOF or shutdown",
    )
    parser.add_argument("--width", type=int, default=64)
    parser.add_argument("--height", type=int, default=48)
    parser.add_argument("--input", type=pathlib.Path)
    parser.add_argument("--replay-analysis", action="store_true")
    parser.add_argument("--speed", type=float)
    parser.add_argument("--max-delay-s", type=float)
    args = parser.parse_args()
    if args.replay_analysis and args.mode != "replay":
        parser.error("--replay-analysis requires replay mode")
    if args.duration is not None:
        warnings.warn(
            "--duration no longer paces synthetic input; use stdin EOF or shutdown",
            DeprecationWarning,
            stacklevel=2,
        )
    if args.speed is not None or args.max_delay_s is not None:
        warnings.warn(
            "Replay speed and delay options are deprecated and ignored; replay streams immediately",
            DeprecationWarning,
            stacklevel=2,
        )
    if not 1 <= args.accumulation_ms <= 10_000:
        parser.error("--accumulation-ms must be between 1 and 10000")
    if not 1 <= args.preview_fps <= 120:
        parser.error("--preview-fps must be between 1 and 120")
    if not 1 <= args.width <= 65535 or not 1 <= args.height <= 65535:
        parser.error("sensor dimensions must be within uint16 bounds")
    if args.mode == "devices":
        output = OutputWriter()
        result = _list_devices(output)
        return result if output.finish() else 3
    return run_session(args)


if __name__ == "__main__":
    sys.exit(main())
