from __future__ import annotations

import importlib.metadata
import json
import os
import pathlib
import resource
import subprocess
import sys
import tempfile
import time
import unittest

import numpy as np
import psutil

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent / "fbgen"))

import capture_data
import capture_protocol
import capture_worker
import event_visualization

RERUN_CLI = pathlib.Path(sys.executable).with_name("rerun")
SCRATCH_ROOT = pathlib.Path.home() / ".hermes" / "cache" / "scratch"
WORK_TIMEOUT_SECONDS = 120.0
READY_TIMEOUT_SECONDS = 15.0
EVENTS_PER_BATCH = 200_000
MAX_TOTAL_INPUT_EVENTS = 240_000_000
SENSOR_WIDTH = 640
SENSOR_HEIGHT = 480
TRIGGER_OFFSETS = np.arange(2_000, EVENTS_PER_BATCH, 12_500, dtype=np.uint64)
EXPECTED_ENTITIES = (
    "events/activity",
    "events/age",
    "events/xy_time",
    "signals/rates/total_hz",
    "signals/rates/on_hz",
    "signals/rates/off_hz",
    "signals/rates/rising_trigger_hz",
    "triggers/edges/rising",
    "triggers/edges/falling",
    "triggers/markers",
    "health/packets/backlog",
    "health/packets/dropped",
    "health/latency/delivery_ms",
    "health/visualization/coalesced_events",
    "health/visualization/aggregated_events",
    "health/visualization/queue_bytes",
    "health/visualization/queue_high_water_bytes",
    "health/visualization/max_update_hz",
    "health/visualization/derived_recording_bytes",
    "health/visualization/xyt_slab_clipped",
)


def _peak_rss_bytes() -> int:
    value = int(resource.getrusage(resource.RUSAGE_SELF).ru_maxrss)
    return value if sys.platform == "darwin" else value * 1024


def _output_text(value: str | bytes | None) -> str:
    if value is None:
        return ""
    if isinstance(value, bytes):
        return value.decode(errors="replace")
    return value


def _last_submitted_sensor_time_us(
    events: capture_data.EventBatch,
    triggers: capture_data.TriggerBatch,
    diagnostics: capture_protocol.AcquisitionState,
) -> int:
    event_time_us = int(events.t[-1]) if events.count else 0
    trigger_time_us = int(triggers.t[-1]) if triggers.count else 0
    return max(
        event_time_us,
        trigger_time_us,
        int(diagnostics.sensor_clock_us),
    )


def _rerun_worker_state_locked(
    worker: capture_worker.RerunWorker,
) -> dict[str, int | bool]:
    return {
        "frame_updates": worker.frame_updates,
        "notification_count": worker.notification_count,
        "aggregated_events": worker._visualization.total_events_aggregated,
        "coalesced_events": worker.coalesced_events,
        "sensor_time_us": worker._last_sensor_time_us,
        "pending_work_empty": (
            worker._latest is None
            and not worker._pending_rates
            and not worker._pending_triggers
            and worker._processing_event_bytes == 0
        ),
    }


def _run_rrd_command(arguments: list[str], timeout: float) -> dict[str, object]:
    try:
        result = subprocess.run(
            [str(RERUN_CLI), *arguments],
            capture_output=True,
            text=True,
            timeout=timeout,
            check=False,
        )
        return {
            "returncode": result.returncode,
            "stdout": result.stdout,
            "stderr": result.stderr,
            "error": "",
        }
    except Exception as error:
        return {
            "returncode": None,
            "stdout": _output_text(getattr(error, "stdout", None)),
            "stderr": _output_text(getattr(error, "stderr", None)),
            "error": f"{type(error).__name__}: {error}",
        }


class RerunRecordingLimitTests(unittest.TestCase):
    def test_00_condition_idle_release_uses_sensor_clock(self):
        with tempfile.TemporaryDirectory(
            prefix="pcap-n51-rerun-idle-release-", dir=SCRATCH_ROOT
        ) as temporary_directory:
            output = pathlib.Path(temporary_directory) / "idle-release.rrd"
            worker = capture_worker.RerunWorker(
                output, SENSOR_WIDTH, SENSOR_HEIGHT, spawn=False
            )
            work_deadline = time.monotonic() + READY_TIMEOUT_SECONDS
            try:
                with worker._condition:
                    ready = worker._condition.wait_for(
                        lambda: worker._ready or worker.error,
                        timeout=max(0.0, work_deadline - time.monotonic()),
                    )
                self.assertTrue(ready and worker._ready, worker.error)

                initial_events = capture_data.EventBatch(
                    np.array([8_000], dtype=np.uint64),
                    np.array([10], dtype=np.uint16),
                    np.array([20], dtype=np.uint16),
                    np.array([1], dtype=np.uint8),
                )
                initial_triggers = capture_data.TriggerBatch(
                    np.array([8_500], dtype=np.uint64),
                    np.array([1], dtype=np.uint8),
                    np.array([1], dtype=np.uint8),
                )
                initial_diagnostics = capture_protocol.AcquisitionState(
                    sensor_clock_us=9_000,
                    total_events=initial_events.count,
                    driver_status_available=True,
                )
                last_submitted_sensor_time_us = _last_submitted_sensor_time_us(
                    initial_events, initial_triggers, initial_diagnostics
                )
                worker.submit(initial_events, initial_triggers, initial_diagnostics)
                with worker._condition:
                    initial_acknowledged = worker._condition.wait_for(
                        lambda: (
                            worker.error
                            or (
                                worker.frame_updates == 1
                                and worker._visualization.total_events_aggregated
                                == initial_events.count
                                and worker.coalesced_events == 0
                            )
                        ),
                        timeout=max(0.0, work_deadline - time.monotonic()),
                    )
                    initial_ack_state = _rerun_worker_state_locked(worker)
                self.assertTrue(initial_acknowledged, worker.error)
                self.assertFalse(worker.error, worker.error)

                with worker._condition:
                    parked_before_release = worker._condition.wait_for(
                        lambda: worker._waiting_for_work.is_set() or worker.error,
                        timeout=max(0.0, work_deadline - time.monotonic()),
                    )
                    idle_state = _rerun_worker_state_locked(worker)
                    idle_blocked = (
                        parked_before_release and worker._waiting_for_work.is_set()
                    )
                    idle_stable = (
                        idle_blocked
                        and not worker.error
                        and idle_state["frame_updates"]
                        == initial_ack_state["frame_updates"]
                        and idle_state["notification_count"]
                        == initial_ack_state["notification_count"]
                        and idle_state["aggregated_events"]
                        == initial_ack_state["aggregated_events"]
                        and idle_state["coalesced_events"]
                        == initial_ack_state["coalesced_events"]
                        and idle_state["pending_work_empty"]
                        and idle_state["sensor_time_us"]
                        == last_submitted_sensor_time_us
                    )
                self.assertTrue(idle_blocked, worker.error)
                self.assertTrue(idle_stable, "worker did not remain parked after ack")

                release_time_us = last_submitted_sensor_time_us + 1
                release_events = capture_data.EventBatch(
                    np.array([release_time_us], dtype=np.uint64),
                    np.array([11], dtype=np.uint16),
                    np.array([21], dtype=np.uint16),
                    np.array([0], dtype=np.uint8),
                )
                release_triggers = capture_data.TriggerBatch(
                    np.empty(0, dtype=np.uint64),
                    np.empty(0, dtype=np.uint8),
                    np.empty(0, dtype=np.uint8),
                )
                release_diagnostics = capture_protocol.AcquisitionState(
                    sensor_clock_us=release_time_us,
                    total_events=initial_events.count + release_events.count,
                    driver_status_available=True,
                )
                worker.submit(release_events, release_triggers, release_diagnostics)
                with worker._condition:
                    release_acknowledged = worker._condition.wait_for(
                        lambda: (
                            worker.error
                            or (
                                worker.frame_updates == idle_state["frame_updates"] + 1
                                and worker._visualization.total_events_aggregated
                                == idle_state["aggregated_events"]
                                + release_events.count
                                and worker.coalesced_events
                                == idle_state["coalesced_events"]
                                and worker._last_sensor_time_us == release_time_us
                            )
                        ),
                        timeout=max(0.0, work_deadline - time.monotonic()),
                    )
                    release_ack_state = _rerun_worker_state_locked(worker)
                    release_queues_drained = bool(
                        release_ack_state["pending_work_empty"]
                    )
                    release_condition_notified = (
                        release_ack_state["notification_count"]
                        > idle_state["notification_count"]
                    )
                    parked_after_release = worker._condition.wait_for(
                        lambda: worker._waiting_for_work.is_set() or worker.error,
                        timeout=max(0.0, work_deadline - time.monotonic()),
                    )
                    after_release_state = _rerun_worker_state_locked(worker)
                    release_idle_stable = (
                        parked_after_release
                        and worker._waiting_for_work.is_set()
                        and not worker.error
                        and after_release_state["frame_updates"]
                        == release_ack_state["frame_updates"]
                        and after_release_state["notification_count"]
                        == release_ack_state["notification_count"]
                        and after_release_state["aggregated_events"]
                        == release_ack_state["aggregated_events"]
                        and after_release_state["coalesced_events"]
                        == release_ack_state["coalesced_events"]
                        and after_release_state["pending_work_empty"]
                    )
                self.assertTrue(release_acknowledged, worker.error)
                self.assertEqual(
                    release_ack_state["frame_updates"],
                    idle_state["frame_updates"] + 1,
                )
                self.assertEqual(
                    release_ack_state["aggregated_events"],
                    idle_state["aggregated_events"] + release_events.count,
                )
                self.assertEqual(
                    release_ack_state["coalesced_events"],
                    idle_state["coalesced_events"],
                )
                self.assertEqual(release_ack_state["sensor_time_us"], release_time_us)
                self.assertTrue(release_queues_drained)
                self.assertTrue(release_condition_notified)
                self.assertTrue(release_idle_stable)
            finally:
                worker.close()

            self.assertFalse(worker.error, worker.error)
            self.assertFalse(worker._thread.is_alive())
            self.assertTrue(output.is_file(), str(output))
            self.assertGreater(output.stat().st_size, 0)
            verify_result = _run_rrd_command(
                ["rrd", "verify", str(output)], timeout=30.0
            )
            readback_result = _run_rrd_command(
                ["rrd", "print", "-v", str(output)], timeout=30.0
            )
            self.assertEqual(verify_result["returncode"], 0, verify_result)
            self.assertEqual(readback_result["returncode"], 0, readback_result)
            self.assertIn("Blueprint", str(readback_result["stdout"]))

    def test_byte_driven_64mib_file_sink_stop_is_bounded(self):
        self._run_byte_driven_recording_limit()

    def _run_byte_driven_recording_limit(self) -> dict[str, object]:
        artifact_root = SCRATCH_ROOT / "pcap-n51.13.5-rerun-recording-limit"
        artifact_root.mkdir(parents=True, exist_ok=True)
        evidence_directory = pathlib.Path(
            tempfile.mkdtemp(prefix="run-", dir=artifact_root)
        )
        output = evidence_directory / "byte-driven-derived.rrd"
        raw_log = evidence_directory / "run.log"
        cli_log = evidence_directory / "rrd-cli.log"
        process = psutil.Process()
        started_at = time.monotonic()
        work_deadline = started_at + WORK_TIMEOUT_SECONDS
        cpu_started = process.cpu_times()
        rss_before_worker = process.memory_info().rss
        worker = None
        worker_error = ""
        close_error = ""
        ready = False
        visualization_disabled_before_work = False
        deadline_exceeded = False
        input_limit_reached = False
        submitted_batches = 0
        submitted_events = 0
        submitted_trigger_events = 0
        frame_ack_times: list[float] = []
        point_counts_per_ack_group: list[int] = []
        rss_samples: list[int] = []
        rss_after_first_update: int | None = None
        work_finished_at = started_at
        shutdown_seconds = 0.0
        idle_updates_before = 0
        idle_notifications_before = 0
        idle_work_before = 0
        idle_blocked = False
        idle_notification_count_stable = False
        idle_release_acknowledged = False
        idle_release_frame_delta = 0
        idle_release_notification_delta = 0
        idle_release_aggregated_delta = 0
        idle_release_work_delta = 0
        idle_release_condition_notified = False
        idle_release_sensor_time_applied = False
        idle_release_queues_drained = False
        idle_release_parked = False
        idle_release_idle_stable = False
        idle_release_sensor_time_us: int | None = None
        last_submitted_sensor_time_us: int | None = None
        history_events_high_water = 0
        trigger_history_high_water = 0
        visualization_memory_high_water = 0

        try:
            worker = capture_worker.RerunWorker(
                output, SENSOR_WIDTH, SENSOR_HEIGHT, spawn=False
            )
            with worker._condition:
                ready = (
                    worker._condition.wait_for(
                        lambda: worker._ready or worker.error,
                        timeout=min(
                            READY_TIMEOUT_SECONDS,
                            max(0.0, work_deadline - time.monotonic()),
                        ),
                    )
                    and worker._ready
                )
            visualization_disabled_before_work = (
                ready
                and not worker.live_requested
                and worker.file_status == capture_worker.RerunFileStatus.READY
                and worker.snapshot().phase
                == capture_worker.VisualizationPhase.VisualizationPhase.Disabled
            )
            if not ready:
                worker_error = worker.error or "Rerun worker did not initialize"
            if ready:
                generator = np.random.default_rng(0x50434150)
                while (
                    submitted_events < MAX_TOTAL_INPUT_EVENTS
                    and not worker.derived_recording_stop_requested
                    and not worker.error
                    and time.monotonic() < work_deadline
                ):
                    frame_count_before = worker.frame_updates
                    sampled_points_before = worker.sampled_events
                    batches_remaining = min(
                        4,
                        (MAX_TOTAL_INPUT_EVENTS - submitted_events) // EVENTS_PER_BATCH,
                    )
                    for _ in range(batches_remaining):
                        if time.monotonic() >= work_deadline:
                            deadline_exceeded = True
                            break
                        batch_base = submitted_events
                        event_times = np.arange(EVENTS_PER_BATCH, dtype=np.uint64)
                        event_times += batch_base
                        events = capture_data.EventBatch(
                            event_times,
                            generator.integers(
                                0, SENSOR_WIDTH, EVENTS_PER_BATCH, dtype=np.uint16
                            ),
                            generator.integers(
                                0, SENSOR_HEIGHT, EVENTS_PER_BATCH, dtype=np.uint16
                            ),
                            generator.integers(0, 2, EVENTS_PER_BATCH, dtype=np.uint8),
                        )
                        triggers = capture_data.TriggerBatch(
                            batch_base + TRIGGER_OFFSETS,
                            generator.integers(
                                0, 8, len(TRIGGER_OFFSETS), dtype=np.uint8
                            ),
                            generator.integers(
                                0, 2, len(TRIGGER_OFFSETS), dtype=np.uint8
                            ),
                        )
                        target_submitted_events = submitted_events + events.count
                        diagnostics = capture_protocol.AcquisitionState(
                            sensor_clock_us=int(event_times[-1]),
                            total_events=target_submitted_events,
                            total_rate_hz=1_000_000.0,
                            positive_rate_hz=500_000.0,
                            negative_rate_hz=500_000.0,
                            backlog=0,
                            dropped_packets=0,
                            dropped_packets_available=True,
                            delivery_latency_ms=0.0,
                            driver_status_available=True,
                        )
                        worker.submit(events, triggers, diagnostics)
                        batch_sensor_time_us = _last_submitted_sensor_time_us(
                            events, triggers, diagnostics
                        )
                        last_submitted_sensor_time_us = (
                            batch_sensor_time_us
                            if last_submitted_sensor_time_us is None
                            else max(
                                last_submitted_sensor_time_us,
                                batch_sensor_time_us,
                            )
                        )
                        submitted_batches += 1
                        submitted_events = target_submitted_events
                        submitted_trigger_events += triggers.count
                        if worker.derived_recording_stop_requested or worker.error:
                            break
                    with worker._condition:
                        completed = worker._condition.wait_for(
                            lambda: (
                                (
                                    worker.frame_updates > frame_count_before
                                    and worker._visualization.total_events_aggregated
                                    + worker.coalesced_events
                                    >= submitted_events
                                )
                                or worker.error
                            ),
                            timeout=max(0.0, work_deadline - time.monotonic()),
                        )
                        frame_advanced = worker.frame_updates > frame_count_before
                        consumed_or_coalesced = (
                            worker._visualization.total_events_aggregated
                            + worker.coalesced_events
                        )
                        acknowledged = (
                            completed
                            and frame_advanced
                            and consumed_or_coalesced >= submitted_events
                        )
                        if acknowledged:
                            frame_ack_times.append(time.monotonic())
                            point_counts_per_ack_group.append(
                                worker.sampled_events - sampled_points_before
                            )
                            current_rss = process.memory_info().rss
                            if rss_after_first_update is None:
                                rss_after_first_update = current_rss
                            rss_samples.append(current_rss)
                            history_events_high_water = max(
                                history_events_high_water,
                                worker._visualization.history_events,
                            )
                            trigger_history_high_water = max(
                                trigger_history_high_water,
                                len(worker._visualization._triggers),
                            )
                            visualization_memory_high_water = max(
                                visualization_memory_high_water,
                                worker._visualization.memory_bytes,
                            )
                    if not acknowledged and not worker.error:
                        deadline_exceeded = True
                    if (
                        deadline_exceeded
                        or worker.derived_recording_stop_requested
                        or worker.error
                    ):
                        break
                with worker._condition:
                    parked_before_release = worker._condition.wait_for(
                        lambda: worker._waiting_for_work.is_set() or worker.error,
                        timeout=max(0.0, work_deadline - time.monotonic()),
                    )
                    idle_state = _rerun_worker_state_locked(worker)
                    idle_blocked = (
                        parked_before_release and worker._waiting_for_work.is_set()
                    )
                    idle_updates_before = int(idle_state["frame_updates"])
                    idle_notifications_before = int(idle_state["notification_count"])
                    idle_work_before = int(idle_state["aggregated_events"]) + int(
                        idle_state["coalesced_events"]
                    )
                if idle_blocked:
                    with worker._condition:
                        pre_release_state = _rerun_worker_state_locked(worker)
                        idle_notification_count_stable = (
                            worker._waiting_for_work.is_set()
                            and not worker.error
                            and pre_release_state["frame_updates"]
                            == idle_state["frame_updates"]
                            and pre_release_state["notification_count"]
                            == idle_state["notification_count"]
                            and pre_release_state["aggregated_events"]
                            == idle_state["aggregated_events"]
                            and pre_release_state["coalesced_events"]
                            == idle_state["coalesced_events"]
                            and idle_state["pending_work_empty"]
                            and pre_release_state["pending_work_empty"]
                            and idle_work_before == submitted_events
                        )
                if (
                    idle_blocked
                    and idle_notification_count_stable
                    and last_submitted_sensor_time_us is not None
                ):
                    release_time_us = last_submitted_sensor_time_us + 1
                    idle_release_sensor_time_us = release_time_us
                    release_events = capture_data.EventBatch(
                        np.array([release_time_us], dtype=np.uint64),
                        np.array([0], dtype=np.uint16),
                        np.array([0], dtype=np.uint16),
                        np.array([1], dtype=np.uint8),
                    )
                    release_triggers = capture_data.TriggerBatch(
                        np.empty(0, dtype=np.uint64),
                        np.empty(0, dtype=np.uint8),
                        np.empty(0, dtype=np.uint8),
                    )
                    submitted_events += release_events.count
                    submitted_batches += 1
                    release_diagnostics = capture_protocol.AcquisitionState(
                        sensor_clock_us=release_time_us,
                        total_events=submitted_events,
                        driver_status_available=True,
                    )
                    worker.submit(
                        release_events,
                        release_triggers,
                        release_diagnostics,
                    )
                    last_submitted_sensor_time_us = _last_submitted_sensor_time_us(
                        release_events,
                        release_triggers,
                        release_diagnostics,
                    )
                    with worker._condition:
                        release_completed = worker._condition.wait_for(
                            lambda: (
                                worker.error
                                or (
                                    worker.frame_updates == idle_updates_before + 1
                                    and worker._visualization.total_events_aggregated
                                    == int(idle_state["aggregated_events"])
                                    + release_events.count
                                    and worker.coalesced_events
                                    == idle_state["coalesced_events"]
                                    and worker._last_sensor_time_us == release_time_us
                                )
                            ),
                            timeout=max(0.0, work_deadline - time.monotonic()),
                        )
                        release_state = _rerun_worker_state_locked(worker)
                        idle_release_frame_delta = (
                            int(release_state["frame_updates"]) - idle_updates_before
                        )
                        idle_release_aggregated_delta = int(
                            release_state["aggregated_events"]
                        ) - int(idle_state["aggregated_events"])
                        idle_release_work_delta = (
                            int(release_state["aggregated_events"])
                            + int(release_state["coalesced_events"])
                            - idle_work_before
                        )
                        idle_release_notification_delta = (
                            int(release_state["notification_count"])
                            - idle_notifications_before
                        )
                        idle_release_condition_notified = (
                            idle_release_notification_delta > 0
                        )
                        idle_release_sensor_time_applied = (
                            release_state["sensor_time_us"] == release_time_us
                        )
                        idle_release_queues_drained = bool(
                            release_state["pending_work_empty"]
                        )
                        idle_release_acknowledged = (
                            release_completed
                            and not worker.error
                            and idle_release_frame_delta == 1
                            and idle_release_aggregated_delta == release_events.count
                            and release_state["coalesced_events"]
                            == idle_state["coalesced_events"]
                            and idle_release_work_delta == release_events.count
                            and idle_release_sensor_time_applied
                            and idle_release_queues_drained
                        )
                        if idle_release_acknowledged:
                            frame_ack_times.append(time.monotonic())
                        parked_after_release = worker._condition.wait_for(
                            lambda: worker._waiting_for_work.is_set() or worker.error,
                            timeout=max(0.0, work_deadline - time.monotonic()),
                        )
                        after_release_state = _rerun_worker_state_locked(worker)
                        idle_release_parked = (
                            parked_after_release and worker._waiting_for_work.is_set()
                        )
                        idle_release_idle_stable = (
                            idle_release_parked
                            and not worker.error
                            and after_release_state["frame_updates"]
                            == release_state["frame_updates"]
                            and after_release_state["notification_count"]
                            == release_state["notification_count"]
                            and after_release_state["aggregated_events"]
                            == release_state["aggregated_events"]
                            and after_release_state["coalesced_events"]
                            == release_state["coalesced_events"]
                            and after_release_state["pending_work_empty"]
                        )
                work_finished_at = time.monotonic()
                deadline_exceeded = (
                    deadline_exceeded or work_finished_at >= work_deadline
                )
                input_limit_reached = (
                    submitted_events >= MAX_TOTAL_INPUT_EVENTS
                    and not worker.derived_recording_stop_requested
                )
                worker_error = worker.error
        except Exception as error:
            worker_error = f"{type(error).__name__}: {error}"
            work_finished_at = time.monotonic()
        finally:
            if work_finished_at == started_at:
                work_finished_at = time.monotonic()
            if worker is not None:
                shutdown_started = time.monotonic()
                try:
                    worker.close()
                except Exception as error:
                    close_error = f"{type(error).__name__}: {error}"
                finally:
                    shutdown_seconds = time.monotonic() - shutdown_started

        worker_finished_at = time.monotonic()
        rss_after_close = process.memory_info().rss
        if rss_after_first_update is not None:
            rss_samples.append(rss_after_close)
        try:
            final_stat_bytes = output.stat().st_size
        except FileNotFoundError:
            final_stat_bytes = None

        verify_result: dict[str, object] = {
            "returncode": None,
            "stdout": "",
            "stderr": "",
            "error": "RRD file is missing or empty",
        }
        readback_result = dict(verify_result)
        if final_stat_bytes:
            verify_result = _run_rrd_command(
                ["rrd", "verify", str(output)], timeout=30.0
            )
            readback_result = _run_rrd_command(
                ["rrd", "print", "-v", str(output)], timeout=30.0
            )
        readback_text = str(readback_result["stdout"])
        entities_found = [
            entity for entity in EXPECTED_ENTITIES if entity in readback_text
        ]
        try:
            rerun_sdk_version = importlib.metadata.version("rerun-sdk")
        except importlib.metadata.PackageNotFoundError as error:
            rerun_sdk_version = f"unavailable: {error}"

        if worker is None:
            consumed_events = 0
            coalesced_events = 0
            coalesced_batches = 0
            frame_updates = 0
            max_update_hz = 0.0
            max_queue_bytes = 0
            max_representation_bytes = 0
            sampled_events = 0
            worker_cpu_seconds = 0.0
            stop_requested = False
            stop_reason = ""
            file_high_water_bytes = 0
            reported_final_bytes = None
            reported_overshoot_bytes = None
            worker_thread_alive = True
            history_events = 0
            retained_trigger_count = 0
            pending_trigger_count = 0
            trigger_markers_dropped = 0
            trigger_history_evicted = 0
            visualization_memory_bytes = 0
        else:
            consumed_events = worker._visualization.total_events_aggregated
            coalesced_events = worker.coalesced_events
            coalesced_batches = worker.skipped
            frame_updates = worker.frame_updates
            max_update_hz = worker.max_update_hz
            max_queue_bytes = worker.max_queue_bytes
            max_representation_bytes = worker.max_representation_bytes
            sampled_events = worker.sampled_events
            worker_cpu_seconds = worker.worker_cpu_seconds
            stop_requested = worker.derived_recording_stop_requested
            stop_reason = worker.derived_recording_stop_reason
            file_high_water_bytes = worker.rrd_bytes_high_water
            reported_final_bytes = worker.rrd_final_bytes
            reported_overshoot_bytes = worker.rrd_threshold_overshoot_bytes
            worker_thread_alive = worker._thread.is_alive()
            history_events = worker._visualization.history_events
            retained_trigger_count = len(worker._visualization._triggers)
            pending_trigger_count = worker._pending_trigger_count
            trigger_markers_dropped = worker.trigger_markers_dropped
            trigger_history_evicted = worker._visualization.trigger_history_evicted
            visualization_memory_bytes = worker._visualization.memory_bytes

        if len(frame_ack_times) > 1:
            observed_update_hz = (len(frame_ack_times) - 1) / (
                frame_ack_times[-1] - frame_ack_times[0]
            )
        else:
            observed_update_hz = 0.0
        rss_range_bytes = max(rss_samples) - min(rss_samples) if rss_samples else None
        rss_peak_growth_bytes = max(
            0, max(rss_samples, default=rss_before_worker) - rss_before_worker
        )
        cpu_finished = process.cpu_times()
        process_cpu_seconds = (
            cpu_finished.user
            + cpu_finished.system
            - cpu_started.user
            - cpu_started.system
        )
        threshold_bytes = capture_worker.DERIVED_RRD_STOP_THRESHOLD_BYTES
        if final_stat_bytes is None:
            observed_overshoot_bytes = None
        else:
            observed_overshoot_bytes = max(0, final_stat_bytes - threshold_bytes)
        metrics = {
            "test": "test_byte_driven_64mib_file_sink_stop_is_bounded",
            "measurement_pid": process.pid,
            "measurement_source": str(pathlib.Path(__file__).resolve()),
            "workspace_parent_revision": "ca4710ce124386cd39f74747514e29d4a7b83b90",
            "rerun_sdk_version": rerun_sdk_version,
            "rerun_cli_path": str(RERUN_CLI),
            "rerun_cli_exists": RERUN_CLI.is_file(),
            "artifact_directory": str(evidence_directory),
            "rrd_path": str(output),
            "raw_log_path": str(raw_log),
            "rrd_cli_log_path": str(cli_log),
            "threshold_bytes": threshold_bytes,
            "maximum_work_seconds": WORK_TIMEOUT_SECONDS,
            "deadline_exceeded": deadline_exceeded,
            "maximum_total_input_events": MAX_TOTAL_INPUT_EVENTS,
            "maximum_total_input_batches": (MAX_TOTAL_INPUT_EVENTS // EVENTS_PER_BATCH),
            "maximum_total_trigger_events": (
                MAX_TOTAL_INPUT_EVENTS // EVENTS_PER_BATCH * len(TRIGGER_OFFSETS)
            ),
            "input_limit_reached_before_stop": input_limit_reached,
            "submitted_batches": submitted_batches,
            "submitted_events": submitted_events,
            "consumed_events": consumed_events,
            "coalesced_events": coalesced_events,
            "coalesced_batches": coalesced_batches,
            "submitted_trigger_events": submitted_trigger_events,
            "retained_trigger_events": retained_trigger_count,
            "pending_trigger_events_after_close": pending_trigger_count,
            "trigger_markers_dropped": trigger_markers_dropped,
            "trigger_history_evicted": trigger_history_evicted,
            "frame_updates": frame_updates,
            "frame_updates_before_idle": idle_updates_before,
            "idle_updates_after_work": max(
                0, frame_updates - idle_updates_before - idle_release_frame_delta
            ),
            "idle_worker_blocked_on_condition": idle_blocked,
            "idle_notification_count_stable": idle_notification_count_stable,
            "idle_release_acknowledged": idle_release_acknowledged,
            "idle_release_frame_delta": idle_release_frame_delta,
            "idle_release_notification_delta": idle_release_notification_delta,
            "idle_release_aggregated_delta": idle_release_aggregated_delta,
            "idle_release_work_delta": idle_release_work_delta,
            "idle_release_condition_notified": idle_release_condition_notified,
            "idle_release_sensor_time_us": idle_release_sensor_time_us,
            "last_submitted_sensor_time_us": last_submitted_sensor_time_us,
            "idle_release_sensor_time_applied": idle_release_sensor_time_applied,
            "idle_release_queues_drained": idle_release_queues_drained,
            "idle_release_parked": idle_release_parked,
            "idle_release_idle_stable": idle_release_idle_stable,
            "visualization_disabled_before_work": visualization_disabled_before_work,
            "observed_update_hz_from_frame_acknowledgements": observed_update_hz,
            "production_max_update_hz": max_update_hz,
            "sampled_points_total": sampled_events,
            "sampled_points_max_per_ack_group": max(
                point_counts_per_ack_group, default=0
            ),
            "point_limit_per_update": event_visualization.DEFAULT_XYT_POINT_LIMIT,
            "max_queue_bytes": max_queue_bytes,
            "max_representation_bytes": max_representation_bytes,
            "representation_limit_bytes": event_visualization.MAX_REPRESENTATION_BYTES,
            "visualization_memory_bytes_after_close": visualization_memory_bytes,
            "visualization_memory_high_water_bytes": visualization_memory_high_water,
            "history_events_after_close": history_events,
            "history_events_high_water": history_events_high_water,
            "history_event_limit": event_visualization.MAX_HISTORY_EVENTS,
            "trigger_history_high_water": trigger_history_high_water,
            "stop_requested": stop_requested,
            "stop_reason": stop_reason,
            "file_bytes_high_water": file_high_water_bytes,
            "final_stat_bytes": final_stat_bytes,
            "worker_reported_final_bytes": reported_final_bytes,
            "worker_reported_threshold_overshoot_bytes": reported_overshoot_bytes,
            "observed_final_threshold_overshoot_bytes": observed_overshoot_bytes,
            "work_duration_seconds": work_finished_at - started_at,
            "total_duration_seconds": worker_finished_at - started_at,
            "shutdown_seconds": shutdown_seconds,
            "available_logical_cpu_count": os.cpu_count(),
            "process_cpu_seconds": process_cpu_seconds,
            "worker_cpu_seconds": worker_cpu_seconds,
            "rss_before_worker_bytes": rss_before_worker,
            "rss_after_first_update_bytes": rss_after_first_update,
            "rss_after_close_bytes": rss_after_close,
            "rss_samples_after_first_update_bytes": rss_samples,
            "rss_sample_range_bytes": rss_range_bytes,
            "rss_peak_growth_bytes": rss_peak_growth_bytes,
            "process_peak_rss_bytes": _peak_rss_bytes(),
            "worker_error": worker_error,
            "close_error": close_error,
            "worker_thread_alive_after_close": worker_thread_alive,
            "rrd_verify_returncode": verify_result["returncode"],
            "rrd_verify_error": verify_result["error"],
            "rrd_readback_returncode": readback_result["returncode"],
            "rrd_readback_error": readback_result["error"],
            "expected_dashboard_entities": list(EXPECTED_ENTITIES),
            "dashboard_entities_found": entities_found,
        }
        metrics_text = json.dumps(metrics, indent=2, sort_keys=True)
        cli_log_text = "\n".join(
            (
                "RERUN RRD VERIFY",
                f"returncode={verify_result['returncode']}",
                f"error={verify_result['error']}",
                str(verify_result["stdout"]),
                str(verify_result["stderr"]),
                "RERUN RRD PRINT -v",
                f"returncode={readback_result['returncode']}",
                f"error={readback_result['error']}",
                str(readback_result["stdout"]),
                str(readback_result["stderr"]),
            )
        )
        print(f"RERUN_RECORDING_LIMIT_METRICS\n{metrics_text}", flush=True)
        raw_log.write_text(
            f"RERUN_RECORDING_LIMIT_METRICS\n{metrics_text}\n",
            encoding="utf-8",
        )
        cli_log.write_text(cli_log_text, encoding="utf-8")

        self.assertEqual(rerun_sdk_version, "0.36.2")
        self.assertTrue(ready, worker_error or "Rerun worker did not initialize")
        self.assertTrue(visualization_disabled_before_work, metrics_text)
        self.assertFalse(worker_error, worker_error)
        self.assertFalse(close_error, close_error)
        self.assertFalse(deadline_exceeded, metrics_text)
        self.assertFalse(input_limit_reached, metrics_text)
        self.assertIsNotNone(worker)
        self.assertFalse(worker_thread_alive, metrics_text)
        self.assertLess(shutdown_seconds, 10.0, metrics_text)
        self.assertTrue(idle_blocked, metrics_text)
        self.assertTrue(idle_release_acknowledged, metrics_text)
        self.assertTrue(idle_notification_count_stable, metrics_text)
        self.assertEqual(idle_release_frame_delta, 1, metrics_text)
        self.assertEqual(idle_release_aggregated_delta, 1, metrics_text)
        self.assertEqual(idle_release_work_delta, 1, metrics_text)
        self.assertGreater(idle_release_notification_delta, 0, metrics_text)
        self.assertTrue(idle_release_condition_notified, metrics_text)
        self.assertTrue(idle_release_sensor_time_applied, metrics_text)
        self.assertEqual(
            idle_release_sensor_time_us,
            last_submitted_sensor_time_us,
            metrics_text,
        )
        self.assertTrue(idle_release_queues_drained, metrics_text)
        self.assertTrue(idle_release_parked, metrics_text)
        self.assertTrue(idle_release_idle_stable, metrics_text)
        self.assertEqual(
            capture_worker.DERIVED_RRD_STOP_THRESHOLD_BYTES,
            64 * 1024 * 1024,
        )
        self.assertEqual(consumed_events + coalesced_events, submitted_events)
        self.assertGreater(submitted_batches, 0)
        self.assertGreaterEqual(frame_updates, 100)
        self.assertGreater(coalesced_batches, 0)
        self.assertGreater(coalesced_events, 0)
        self.assertEqual(frame_updates - idle_updates_before, 1, metrics_text)
        self.assertGreater(submitted_trigger_events, 0)
        self.assertTrue(stop_requested, metrics_text)
        self.assertEqual(stop_reason, "size_threshold")
        self.assertGreaterEqual(file_high_water_bytes, threshold_bytes)
        self.assertTrue(output.is_file(), str(output))
        self.assertIsNotNone(final_stat_bytes)
        self.assertEqual(reported_final_bytes, final_stat_bytes)
        self.assertEqual(reported_overshoot_bytes, observed_overshoot_bytes)
        self.assertEqual(
            reported_overshoot_bytes, max(0, final_stat_bytes - threshold_bytes)
        )
        self.assertLessEqual(
            max_queue_bytes,
            max_representation_bytes
            + 2 * capture_worker.MAX_BATCH_EVENTS * 13
            + capture_worker.MAX_PENDING_RATE_SAMPLES * 28
            + capture_worker.MAX_PENDING_TRIGGER_EVENTS * 10,
        )
        self.assertLessEqual(
            max_representation_bytes, event_visualization.MAX_REPRESENTATION_BYTES
        )
        self.assertLessEqual(
            sampled_events,
            frame_updates * event_visualization.DEFAULT_XYT_POINT_LIMIT,
        )
        self.assertGreater(max_update_hz, 0.0)
        self.assertGreater(observed_update_hz, 0.0)
        self.assertLessEqual(history_events, event_visualization.MAX_HISTORY_EVENTS)
        self.assertLessEqual(
            history_events_high_water, event_visualization.MAX_HISTORY_EVENTS
        )
        self.assertLessEqual(
            retained_trigger_count, event_visualization.MAX_TRIGGER_HISTORY
        )
        self.assertLessEqual(
            trigger_history_high_water, event_visualization.MAX_TRIGGER_HISTORY
        )
        self.assertLessEqual(
            pending_trigger_count, capture_worker.MAX_PENDING_TRIGGER_EVENTS
        )
        self.assertIsNotNone(rss_range_bytes)
        self.assertLess(rss_peak_growth_bytes, 128 * 1024 * 1024)
        self.assertLess(_peak_rss_bytes(), 512 * 1024 * 1024)
        self.assertGreater(worker_cpu_seconds, 0.0)
        self.assertEqual(verify_result["returncode"], 0, cli_log_text)
        self.assertEqual(readback_result["returncode"], 0, cli_log_text)
        self.assertEqual(entities_found, list(EXPECTED_ENTITIES), cli_log_text)
        self.assertIn("Blueprint", readback_text)
        return metrics


def run_byte_driven_recording_limit(
    test_case: unittest.TestCase,
) -> dict[str, object]:
    source = pathlib.Path(__file__).resolve()
    result = subprocess.run(
        [
            sys.executable,
            "-B",
            "-m",
            "unittest",
            "test_rerun_recording_limit.RerunRecordingLimitTests.test_byte_driven_64mib_file_sink_stop_is_bounded",
        ],
        cwd=source.parent,
        capture_output=True,
        text=True,
        timeout=WORK_TIMEOUT_SECONDS + 120,
        check=False,
    )
    test_case.assertEqual(result.returncode, 0, result.stdout + result.stderr)
    _, marker, payload = result.stdout.partition("RERUN_RECORDING_LIMIT_METRICS\n")
    test_case.assertTrue(marker, result.stdout + result.stderr)
    metrics, _ = json.JSONDecoder().raw_decode(payload)
    test_case.assertIsInstance(metrics, dict)
    test_case.assertNotEqual(metrics["measurement_pid"], os.getpid())
    test_case.assertEqual(metrics["measurement_source"], str(source))
    print(result.stdout, end="", flush=True)
    return metrics
