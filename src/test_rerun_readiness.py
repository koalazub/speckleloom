from __future__ import annotations

import pathlib
import subprocess
import sys
import tempfile
import unittest

import numpy as np

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

import capture_worker
from test_capture_worker import RERUN_CLI


class RerunReadinessTests(unittest.TestCase):
    def _start_file_sink(self, path: pathlib.Path) -> capture_worker.RerunWorker:
        worker = capture_worker.RerunWorker(path, 8, 8, spawn=False)
        with worker._condition:
            ready = worker._condition.wait_for(
                lambda: worker._ready or worker.error, timeout=15.0
            )
        self.assertTrue(ready, "FileSink readiness wait timed out")
        self.assertTrue(worker._ready, worker.error)
        self.assertTrue(path.is_file())
        return worker

    def _submit_events(self, worker: capture_worker.RerunWorker) -> None:
        count = 32
        timestamps = np.arange(1, count + 1, dtype=np.uint64)
        events = capture_worker.EventBatch(
            timestamps,
            np.arange(count, dtype=np.uint16) % 8,
            np.arange(count, dtype=np.uint16) % 8,
            np.arange(count, dtype=np.uint8) % 2,
        )
        triggers = capture_worker.TriggerBatch(
            np.empty(0, dtype=np.uint64),
            np.empty(0, dtype=np.uint8),
            np.empty(0, dtype=np.uint8),
        )
        worker.submit(
            events,
            triggers,
            capture_worker.AcquisitionState(
                sensor_clock_us=count,
                total_events=count,
                positive_events=count // 2,
                negative_events=count // 2,
            ),
        )
        with worker._condition:
            progressed = worker._condition.wait_for(
                lambda: worker.frame_updates > 0 or worker.error, timeout=15.0
            )
        self.assertTrue(progressed, "visualization progress wait timed out")
        self.assertGreater(worker.frame_updates, 0, worker.error)

    def _verify_rrd(self, path: pathlib.Path) -> None:
        self.assertTrue(path.is_file())
        self.assertGreater(path.stat().st_size, 0)
        verified = subprocess.run(
            [str(RERUN_CLI), "rrd", "verify", str(path)],
            capture_output=True,
            text=True,
            timeout=20,
            check=False,
        )
        self.assertEqual(verified.returncode, 0, verified.stdout + verified.stderr)

    def test_file_ready_finalized_counts_and_errors_are_observable(self):
        with tempfile.TemporaryDirectory() as temporary_directory:
            output = pathlib.Path(temporary_directory) / "ready.rrd"
            worker = self._start_file_sink(output)
            self.assertEqual(worker.file_status, capture_worker.RerunFileStatus.READY)
            self.assertEqual(
                worker.snapshot().phase,
                capture_worker.VisualizationPhase.VisualizationPhase.Disabled,
            )
            self._submit_events(worker)
            self.assertGreater(worker.sampled_events, 0)
            self.assertTrue(worker.close(), worker.error)
            self.assertTrue(worker.file_finalized)
            self.assertEqual(
                worker.file_status, capture_worker.RerunFileStatus.FINALIZED
            )
            self.assertEqual(worker.rrd_final_bytes, output.stat().st_size)
            self.assertGreater(worker.rrd_final_bytes, 0)
            self.assertEqual(
                worker.snapshot().phase,
                capture_worker.VisualizationPhase.VisualizationPhase.Disabled,
            )
            self._verify_rrd(output)

            removed = pathlib.Path(temporary_directory) / "removed.rrd"
            failed_worker = self._start_file_sink(removed)
            removed.unlink()
            self.assertFalse(failed_worker.close())
            self.assertFalse(failed_worker.file_finalized)
            self.assertEqual(
                failed_worker.file_status, capture_worker.RerunFileStatus.FAILED
            )
            self.assertIn("missing at finalization", failed_worker.error)
            failed_snapshot = failed_worker.snapshot()
            self.assertEqual(
                failed_snapshot.phase,
                capture_worker.VisualizationPhase.VisualizationPhase.Failed,
            )
            self.assertIn("missing at finalization", failed_snapshot.error)

    def test_off_on_off_on_uses_fresh_file_sink_generation_and_recording_identity(self):
        with tempfile.TemporaryDirectory() as temporary_directory:
            first_path = pathlib.Path(temporary_directory) / "first.rrd"
            first = self._start_file_sink(first_path)
            first_generation = first.generation
            first_recording_id = first.recording_id
            self._submit_events(first)
            self.assertTrue(first.close(), first.error)
            self._verify_rrd(first_path)
            first = None
            self.assertIsNone(first)

            second_path = pathlib.Path(temporary_directory) / "second.rrd"
            second = self._start_file_sink(second_path)
            self._submit_events(second)
            self.assertGreater(second.generation, first_generation)
            self.assertNotEqual(second.recording_id, first_recording_id)
            self.assertEqual(
                second.snapshot().phase,
                capture_worker.VisualizationPhase.VisualizationPhase.Disabled,
            )
            self.assertTrue(second.close(), second.error)
            self._verify_rrd(second_path)

    def test_live_request_stays_unconfirmed_without_connection_acknowledgement(self):
        self.assertEqual(
            capture_worker.RerunWorker._reported_phase("", True),
            capture_worker.VisualizationPhase.VisualizationPhase.Connecting,
        )
        for file_status in (
            capture_worker.RerunFileStatus.STARTING,
            capture_worker.RerunFileStatus.READY,
            capture_worker.RerunFileStatus.FINALIZED,
        ):
            with self.subTest(file_status=file_status):
                self.assertEqual(
                    capture_worker.RerunWorker._reported_phase("", False, file_status),
                    capture_worker.VisualizationPhase.VisualizationPhase.Disabled,
                )
                self.assertEqual(
                    capture_worker.RerunWorker._reported_phase("", True, file_status),
                    capture_worker.VisualizationPhase.VisualizationPhase.Connecting,
                )
        self.assertEqual(
            capture_worker.RerunWorker._reported_phase(
                "connection failed", False, capture_worker.RerunFileStatus.FAILED
            ),
            capture_worker.VisualizationPhase.VisualizationPhase.Failed,
        )
        self.assertEqual(
            capture_worker.RerunWorker._reported_phase(
                "connection failed", True, capture_worker.RerunFileStatus.READY
            ),
            capture_worker.VisualizationPhase.VisualizationPhase.Failed,
        )


if __name__ == "__main__":
    unittest.main()
