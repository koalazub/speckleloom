from __future__ import annotations

import pathlib
import sys
import tempfile
import unittest
from dataclasses import replace
from importlib import import_module

import numpy as np

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

import capture_protocol
import configuration
from capture_data import EventBatch
from capture_worker import (
    OutputWriter,
    PreviewWorker,
    _automatic_display_controller_for,
    _display_configuration_result,
)
from control_transport import initial_configuration_state
from display_policy import AutomaticDisplayController, DisplayAdjustmentPolicy
from event_pipeline import EventPipeline
from event_visualization import VisualizationConfig
from test_capture_worker import (
    WorkerPacketReader,
    finish_worker,
    run_worker,
    send_command,
    stop_worker,
    table,
)

ApplyStatus, ConfigurationState, Diagnostics, Frame, Payload = (
    import_module(f"Capture.Wire.{name}")
    for name in ("ApplyStatus", "ConfigurationState", "Diagnostics", "Frame", "Payload")
)


def event_batch(count: int, span_us: int, base_us: int = 0) -> EventBatch:
    return EventBatch(
        t=np.linspace(base_us, base_us + span_us, count, dtype=np.uint64),
        x=np.zeros(count, dtype=np.uint16),
        y=np.zeros(count, dtype=np.uint16),
        on=np.ones(count, dtype=np.uint8),
    )


def validate_supervisor_display_packet(packet: bytes) -> None:
    request = configuration.decode_configuration_state(
        packet, expected_generation=77, last_request_id=1
    )
    current = replace(
        request,
        request_id=1,
        apply_status=configuration.ApplyStatus.APPLIED_UNVERIFIED,
        readback_mode=configuration.ReadbackMode.APPLICATION_SHADOW,
        acknowledged_request_id=1,
        visualization=configuration.VisualizationSettings(),
        error=None,
    )
    output = OutputWriter()
    preview = PreviewWorker(64, 48, 50, 30, output)
    try:
        result = _display_configuration_result(request, current, preview)
        assert result.apply_status is configuration.ApplyStatus.NOT_REQUESTED
        assert result.acknowledged_request_id == request.request_id
        assert result.current == current.current
        assert result.current_origin is configuration.ValueOrigin.APPLICATION_SHADOW
        assert result.applied == current.applied
        assert result.applied_origin is configuration.ValueOrigin.APPLICATION_SHADOW
        assert result.readback_mode is configuration.ReadbackMode.APPLICATION_SHADOW
        assert result.visualization.display_mode is configuration.DisplayMode.AUTOMATIC
        assert result.visualization.display_preset is configuration.DisplayPreset.DETAIL
        assert result.visualization.accumulation_ms == 25
        assert preview.display_settings == result.visualization
    finally:
        preview.close()
        assert output.finish()


class DisplayRuntimeTests(unittest.TestCase):
    def test_replay_reset_discards_previous_time_and_pixels_but_preserves_sequence(
        self,
    ):
        pipeline = EventPipeline(4, 4, 50)
        pipeline.update([1_000_000], [3], [3], [True])
        before = pipeline.frame()
        self.assertEqual(before.pixels[15], 1)
        pipeline.reset()
        pipeline.update([100], [0], [0], [False])
        after = pipeline.frame()
        self.assertGreater(after.sequence, before.sequence)
        self.assertEqual(after.sensor_clock_us, 100)
        self.assertEqual(after.pixels[0], 2)
        self.assertEqual(after.pixels[15], 0)

    def test_manual_mode_has_no_automatic_controller(self):
        self.assertIsNone(
            _automatic_display_controller_for(configuration.VisualizationSettings())
        )
        automatic = replace(
            configuration.VisualizationSettings(),
            display_mode=configuration.DisplayMode.AUTOMATIC,
            display_preset=configuration.DisplayPreset.DETAIL,
        )
        self.assertEqual(
            _automatic_display_controller_for(automatic).policy.target_events, 2_500
        )

    def test_policy_deadband_and_sensor_time_update_budget_bound_adjustments(self):
        oscillating = AutomaticDisplayController()
        current = VisualizationConfig(display_window_us=50_000)
        results = [
            oscillating.observe(event_batch(count, 1_000, index * 20_000), current)
            for index, count in enumerate((111, 91, 111, 91, 111, 91))
        ]
        self.assertEqual(results, [None] * len(results))
        self.assertEqual(oscillating.retained_update_count, 0)

        budgeted = AutomaticDisplayController(
            DisplayAdjustmentPolicy(
                statistic_batch_limit=1,
                maximum_updates_per_sensor_span=2,
                update_budget_span_us=100_000,
            )
        )
        current = VisualizationConfig(display_window_us=50_000)
        updates = 0
        for index, count in enumerate((1_001, 2, 1_001, 2, 1_001, 2, 1_001, 2)):
            adjustment = budgeted.observe(
                event_batch(count, 1_000, index * 10_000), current
            )
            if adjustment is not None:
                current = adjustment.configuration
                updates += 1
        self.assertEqual(updates, 2)
        self.assertEqual(budgeted.retained_update_count, 2)

    def test_event_pipeline_reconfigures_the_bounded_sensor_time_window(self):
        pipeline = EventPipeline(64, 48, 50)
        pipeline.add([1_000], [5], [6], [1])
        pipeline.configure_window(25)
        self.assertEqual(pipeline.window_us, 25_000)
        self.assertEqual(pipeline.bucket_count, 10)
        self.assertIsNone(pipeline._last_bucket)
        frame = pipeline.add([26_000], [5], [6], [0])
        self.assertEqual(frame.sensor_clock_us, 26_000)
        self.assertEqual(frame.pixels[6 * frame.width + 5], 2)
        with self.assertRaises(ValueError):
            pipeline.configure_window(10_001)

    def test_display_admission_preserves_worker_shadow_and_rejects_tampering(self):
        generation = 77
        sensor = configuration.DeviceSensorConfiguration()
        current = initial_configuration_state(
            session_generation=generation,
            transport=configuration.TransportOptions(),
            visualization=configuration.VisualizationSettings(),
            recording=configuration.RecordingState(),
            initial_application_shadow=sensor,
        )
        current = replace(
            current,
            applied=sensor,
            applied_origin=configuration.ValueOrigin.APPLICATION_SHADOW,
            apply_status=configuration.ApplyStatus.APPLIED_UNVERIFIED,
            readback_mode=configuration.ReadbackMode.APPLICATION_SHADOW,
            acknowledged_request_id=current.request_id,
        )
        visualization = replace(
            current.visualization,
            display_mode=configuration.DisplayMode.AUTOMATIC,
            display_preset=configuration.DisplayPreset.DETAIL,
            accumulation_ms=25,
        )
        request = replace(
            current,
            request_id=current.request_id + 1,
            acknowledged_request_id=0,
            apply_status=configuration.ApplyStatus.PENDING,
            visualization=visualization,
        )
        output = OutputWriter()
        preview = PreviewWorker(64, 48, 50, 30, output)
        try:
            accepted = _display_configuration_result(request, current, preview)
            self.assertEqual(
                accepted.apply_status, ApplyStatus.ApplyStatus.NotRequested
            )
            self.assertEqual(accepted.acknowledged_request_id, request.request_id)
            self.assertEqual(accepted.current, sensor)
            self.assertEqual(accepted.applied, sensor)
            self.assertEqual(accepted.visualization, visualization)
            self.assertEqual(preview.display_settings, visualization)
            altered = replace(
                request,
                request_id=request.request_id + 1,
                requested=replace(sensor, enable_output=False),
            )
            rejected = _display_configuration_result(altered, accepted, preview)
            self.assertEqual(rejected.apply_status, ApplyStatus.ApplyStatus.Rejected)
            self.assertEqual(rejected.acknowledged_request_id, 0)
            self.assertEqual(rejected.current, sensor)
            self.assertEqual(rejected.applied, sensor)
            self.assertEqual(rejected.visualization, visualization)
        finally:
            preview.close()
            self.assertTrue(output.finish())

    def test_synthetic_worker_applies_display_and_adjusts_from_event_batches(self):
        with tempfile.TemporaryDirectory() as temporary:
            child = run_worker(
                "synthetic", "--accumulation-ms", "50", cwd=pathlib.Path(temporary)
            )
            self.addCleanup(stop_worker, child)
            reader = WorkerPacketReader(child)
            reader.wait_for(
                lambda packet: packet.PayloadType() == Payload.Payload.SessionReady
            )
            initial_packet = reader.wait_for(
                lambda packet: (
                    packet.PayloadType() == Payload.Payload.ConfigurationState
                )
            )
            initial = table(initial_packet, ConfigurationState.ConfigurationState)
            self.assertEqual(initial.SessionGeneration(), 1)
            self.assertEqual(initial.RequestId(), 1)
            self.assertEqual(initial.Visualization().DisplayMode(), 0)

            baseline = initial_configuration_state(
                session_generation=initial.SessionGeneration(),
                transport=configuration.TransportOptions(),
                visualization=configuration.VisualizationSettings(),
                recording=configuration.RecordingState(),
            )
            settings = replace(
                baseline.visualization,
                display_mode=configuration.DisplayMode.AUTOMATIC,
                display_preset=configuration.DisplayPreset.CONTEXT,
            )
            request = replace(
                baseline,
                request_id=2,
                visualization=settings,
                apply_status=configuration.ApplyStatus.PENDING,
            )
            assert child.stdin is not None
            child.stdin.write(configuration.encode_configuration_state(request))
            child.stdin.flush()
            send_command(child, capture_protocol.CommandKind.RESUME_PREVIEW)

            acknowledged_packet = reader.wait_for(
                lambda packet: (
                    packet.PayloadType() == Payload.Payload.ConfigurationState
                    and table(packet, ConfigurationState.ConfigurationState).RequestId()
                    == 2
                )
            )
            acknowledged = table(
                acknowledged_packet, ConfigurationState.ConfigurationState
            )
            self.assertEqual(
                acknowledged.ApplyStatus(), ApplyStatus.ApplyStatus.NotRequested
            )
            self.assertEqual(acknowledged.AcknowledgedRequestId(), 2)
            self.assertEqual(acknowledged.Visualization().DisplayMode(), 1)
            self.assertEqual(acknowledged.Visualization().DisplayPreset(), 2)
            diagnostics_packet = reader.wait_for(
                lambda packet: (
                    packet.PayloadType() == Payload.Payload.Diagnostics
                    and table(packet, Diagnostics.Diagnostics)
                    .Preview()
                    .AccumulationMs()
                    > 50
                )
            )
            diagnostics = table(diagnostics_packet, Diagnostics.Diagnostics)
            self.assertLessEqual(diagnostics.Preview().AccumulationMs(), 1_000)
            frame_packet = reader.wait_for(
                lambda packet: (
                    packet.PayloadType() == Payload.Payload.Frame
                    and table(packet, Frame.Frame).Sequence() > 0
                )
            )
            frame = table(frame_packet, Frame.Frame)
            self.assertTrue(
                any(frame.Pixels(index) for index in range(frame.PixelsLength()))
            )
            send_command(child, capture_protocol.CommandKind.SHUTDOWN)
            child.stdin.close()
            _, stderr = finish_worker(child, reader=reader)
            self.assertEqual(child.returncode, 0, stderr.decode("utf-8", "replace"))
            self.assertEqual(list(pathlib.Path(temporary).iterdir()), [])


if __name__ == "__main__":
    unittest.main()
