from __future__ import annotations

import pathlib
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent / "fbgen"))

import capture_protocol
import capture_worker
from Capture.Wire import (
    Diagnostics,
    Payload,
    RecordingPhase,
    SessionError,
    SessionFinished,
    VisualizationPhase,
)
from test_capture_worker import (
    RERUN_CLI,
    WorkerPacketReader,
    mcap_record_counts,
    run_worker,
    send_command,
    table,
    text,
)


class RerunLifecycleTests(unittest.TestCase):
    def test_real_file_sink_close_completes_and_verifies(self):
        with tempfile.TemporaryDirectory() as temporary_directory:
            output = pathlib.Path(temporary_directory) / "closed.rrd"
            worker = capture_worker.RerunWorker(output, 4, 4, spawn=False)
            with worker._condition:
                worker._condition.wait_for(
                    lambda: worker._ready or worker.error, timeout=15.0
                )
            self.assertTrue(worker._ready, worker.error)
            self.assertTrue(worker.close())
            self.assertFalse(worker._thread.is_alive())
            self.assertFalse(worker.error)
            self.assertTrue(output.is_file())
            self.assertGreater(output.stat().st_size, 0)
            verified = subprocess.run(
                [str(RERUN_CLI), "rrd", "verify", str(output)],
                capture_output=True,
                text=True,
                timeout=20,
                check=False,
            )
            self.assertEqual(verified.returncode, 0, verified.stdout + verified.stderr)

    def test_missing_real_file_sink_artifact_is_failed_finalization(self):
        with tempfile.TemporaryDirectory() as temporary_directory:
            output = pathlib.Path(temporary_directory) / "removed.rrd"
            worker = capture_worker.RerunWorker(output, 4, 4, spawn=False)
            with worker._condition:
                worker._condition.wait_for(
                    lambda: worker._ready or worker.error, timeout=15.0
                )
            self.assertTrue(worker._ready, worker.error)
            self.assertTrue(output.is_file())
            output.unlink()
            self.assertFalse(worker.close())
            self.assertFalse(worker._thread.is_alive())
            self.assertIn("missing at finalization", worker.error)
            self.assertEqual(
                worker.snapshot().phase,
                VisualizationPhase.VisualizationPhase.Failed,
            )

    def test_real_file_sink_filesystem_failure_fails_visualization_not_mcap(self):
        with tempfile.TemporaryDirectory() as temporary_directory:
            root = pathlib.Path(temporary_directory)
            blocked_directory = root / "read-only"
            blocked_directory.mkdir()
            blocked_directory.chmod(0o500)
            derived_path = blocked_directory / "derived.rrd"
            primary_path = root / "primary.mcap"
            child = run_worker(
                "synthetic",
                "--output",
                str(primary_path),
                "--rerun",
                "--rerun-output",
                str(derived_path),
                "--width",
                "8",
                "--height",
                "8",
                cwd=root,
            )
            reader = WorkerPacketReader(child)
            try:
                reader.wait_for(
                    lambda packet: packet.PayloadType() == Payload.Payload.Frame,
                    timeout=15.0,
                )
                send_command(child, capture_protocol.CommandKind.SHUTDOWN)
                child.wait(timeout=20.0)
                reader.finish()
                self.assertNotEqual(child.returncode, 0)
            finally:
                blocked_directory.chmod(0o700)
                if child.poll() is None:
                    child.kill()
                    child.wait(timeout=5.0)
                for stream in (child.stdin, child.stdout, child.stderr):
                    if stream is not None and not stream.closed:
                        stream.close()

            packets = reader.packets
            finished_packets = [
                table(packet, SessionFinished.SessionFinished)
                for packet in packets
                if packet.PayloadType() == Payload.Payload.SessionFinished
            ]
            self.assertEqual(len(finished_packets), 1)
            finished = finished_packets[0]
            self.assertIn("visualization:", text(finished.Error()))
            self.assertIn("Permission", text(finished.Error()))
            visualization_errors = [
                table(packet, SessionError.SessionError)
                for packet in packets
                if packet.PayloadType() == Payload.Payload.SessionError
                and text(table(packet, SessionError.SessionError).Category())
                == "visualization"
            ]
            self.assertTrue(visualization_errors)
            visualization_states = [
                table(packet, Diagnostics.Diagnostics).Visualization()
                for packet in packets
                if packet.PayloadType() == Payload.Payload.Diagnostics
            ]
            self.assertTrue(
                any(
                    state is not None
                    and state.Phase() == VisualizationPhase.VisualizationPhase.Failed
                    and "Permission" in text(state.Error())
                    for state in visualization_states
                )
            )
            recording_states = [
                table(packet, Diagnostics.Diagnostics).Recording()
                for packet in packets
                if packet.PayloadType() == Payload.Payload.Diagnostics
            ]
            self.assertTrue(
                any(
                    state is not None
                    and state.Phase() == RecordingPhase.RecordingPhase.Completed
                    and state.Finalized()
                    for state in recording_states
                )
            )
            self.assertTrue(primary_path.is_file())
            self.assertGreater(primary_path.stat().st_size, 0)
            self.assertGreater(mcap_record_counts(primary_path)[0], 0)
            self.assertFalse(derived_path.exists())
            self.assertTrue(
                any(packet.PayloadType() == Payload.Payload.Frame for packet in packets)
            )
            print(
                "rerun_filesystem_failure=PermissionError "
                f"mcap_bytes={primary_path.stat().st_size} "
                f"events={mcap_record_counts(primary_path)[0]} "
                f"worker_exit={child.returncode}"
            )


if __name__ == "__main__":
    unittest.main()
