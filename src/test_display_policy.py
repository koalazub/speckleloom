from __future__ import annotations

import unittest

import numpy as np

from binding_bootstrap import Source
from capture_data import EventBatch
from configuration import RecordingPhase, evk4_device_capabilities
from display_policy import (
    AutomaticDisplayController,
    DisplayAdjustmentPolicy,
    DisplayPolicyError,
    DisplayWindowBounds,
    PolicyProvenance,
    inspect_display_policy_presets,
    sensor_tuning_prerequisites_met,
)
from event_visualization import VisualizationConfig


def event_batch(count: int, span_us: int) -> EventBatch:
    timestamps = np.linspace(0, span_us, count, dtype=np.uint64)
    return EventBatch(
        t=timestamps,
        x=np.zeros(count, dtype=np.uint16),
        y=np.zeros(count, dtype=np.uint16),
        on=np.ones(count, dtype=np.uint8),
    )


class DisplayPolicyTests(unittest.TestCase):
    def test_default_policy_is_data_driven_and_sensor_tuning_is_opt_in(self) -> None:
        policy = DisplayAdjustmentPolicy()
        self.assertTrue(policy.enabled)
        self.assertFalse(policy.sensor_tuning_enabled)
        self.assertFalse(
            sensor_tuning_prerequisites_met(
                policy,
                RecordingPhase.IDLE,
                source=Source.Camera,
                capabilities=evk4_device_capabilities(),
                verified_bias_bounds=None,
            )
        )
        self.assertEqual(policy.bounds.provenance, PolicyProvenance.APPLICATION_POLICY)

    def test_inspectable_presets_are_validated_and_distinguish_provenance(self) -> None:
        presets = inspect_display_policy_presets()
        self.assertEqual(
            tuple(item.name for item in presets), ("balanced", "detail", "context")
        )
        for preset in presets:
            self.assertEqual(preset.provenance, PolicyProvenance.APPLICATION_POLICY)
            self.assertEqual(
                preset.policy.bounds.provenance, PolicyProvenance.APPLICATION_POLICY
            )
        self.assertIn("not calibration", presets[0].label)
        self.assertFalse(presets[0].policy.sensor_tuning_enabled)

    def test_display_policy_bounds_reject_unaligned_or_non_policy_sources(self) -> None:
        with self.assertRaises(DisplayPolicyError):
            DisplayWindowBounds(
                5_000, 12_000, 5_000, PolicyProvenance.APPLICATION_POLICY
            )
        with self.assertRaises(DisplayPolicyError):
            DisplayWindowBounds(5_000, 10_000, 5_000, PolicyProvenance.UNKNOWN)
        with self.assertRaises(DisplayPolicyError):
            DisplayAdjustmentPolicy(target_events=True)
        with self.assertRaises(DisplayPolicyError):
            DisplayAdjustmentPolicy(statistic_batch_limit=256)

    def test_dense_sensor_time_batches_reduce_window_with_real_visualization_model(
        self,
    ) -> None:
        current = VisualizationConfig(rate_bin_us=20_000, visible_history_us=2_000_000)
        result = AutomaticDisplayController().observe(
            event_batch(1_001, 1_000), current
        )
        self.assertIsNotNone(result)
        self.assertEqual(result.configuration.display_window_us, 5_000)
        self.assertEqual(result.configuration.rate_bin_us, 20_000)
        self.assertEqual(result.configuration.visible_history_us, 2_000_000)
        self.assertEqual(result.observed_batch_count, 1)
        self.assertAlmostEqual(result.median_event_rate_per_us, 1.001)
        self.assertEqual(result.provenance, PolicyProvenance.EVENT_BATCH_SENSOR_CLOCK)

    def test_sparse_sensor_time_batches_expand_window_to_policy_bound(self) -> None:
        result = AutomaticDisplayController().observe(
            event_batch(10, 1_000), VisualizationConfig()
        )
        self.assertEqual(result.configuration.display_window_us, 500_000)
        self.assertEqual(result.provenance, PolicyProvenance.EVENT_BATCH_SENSOR_CLOCK)

    def test_missing_event_statistics_fail_closed_without_fabricated_bounds(
        self,
    ) -> None:
        controller = AutomaticDisplayController()
        current = VisualizationConfig()
        self.assertIsNone(controller.observe(event_batch(0, 0), current))
        self.assertIsNone(controller.observe(event_batch(2, 0), current))
        self.assertEqual(controller.retained_batch_count, 0)

    def test_automatic_policy_rejects_noncanonical_event_representation(self) -> None:
        with self.assertRaisesRegex(DisplayPolicyError, "canonical EventBatch"):
            AutomaticDisplayController().observe(object(), VisualizationConfig())

    def test_batch_statistic_history_is_bounded(self) -> None:
        controller = AutomaticDisplayController(
            DisplayAdjustmentPolicy(statistic_batch_limit=3)
        )
        for count in (10, 20, 30, 40, 50):
            result = controller.observe(
                event_batch(count, 1_000), VisualizationConfig()
            )
            if result is not None:
                self.assertLessEqual(result.observed_batch_count, 3)
        self.assertEqual(controller.retained_batch_count, 3)

    def test_sensor_tuning_gate_fails_closed_without_real_readback_and_live_source(
        self,
    ) -> None:
        policy = DisplayAdjustmentPolicy(sensor_tuning_enabled=True)
        unknown_bounds = evk4_device_capabilities()
        for phase in (RecordingPhase.IDLE, RecordingPhase.COMPLETED):
            self.assertFalse(
                sensor_tuning_prerequisites_met(
                    policy,
                    phase,
                    source=Source.Camera,
                    capabilities=unknown_bounds,
                    verified_bias_bounds=None,
                )
            )
        for source in (None, Source.Replay, Source.Synthetic):
            self.assertFalse(
                sensor_tuning_prerequisites_met(
                    policy,
                    RecordingPhase.IDLE,
                    source=source,
                    capabilities=unknown_bounds,
                    verified_bias_bounds=None,
                )
            )
        self.assertFalse(
            sensor_tuning_prerequisites_met(
                policy,
                RecordingPhase.IDLE,
                source=Source.Camera,
                capabilities=None,
                verified_bias_bounds=None,
            )
        )
        for phase in (
            RecordingPhase.STARTING,
            RecordingPhase.RECORDING,
            RecordingPhase.FLUSHING,
            RecordingPhase.FAILED,
            None,
        ):
            self.assertFalse(
                sensor_tuning_prerequisites_met(
                    policy,
                    phase,
                    source=Source.Camera,
                    capabilities=unknown_bounds,
                    verified_bias_bounds=None,
                )
            )


if __name__ == "__main__":
    unittest.main()
