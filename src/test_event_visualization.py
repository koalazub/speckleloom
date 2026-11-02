from __future__ import annotations

import pathlib
import sys
import time
import unittest

import numpy as np

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

import capture_data
from event_visualization import (
    DEFAULT_DISPLAY_WINDOW_US,
    DEFAULT_RATE_BIN_US,
    DEFAULT_VISIBLE_HISTORY_US,
    DEFAULT_XYT_POINT_LIMIT,
    EVENT_DTYPE,
    EventVisualization,
    VisualizationConfig,
    activity_rgb,
    age_rgb,
)


def events(
    t: list[int] | np.ndarray,
    x: list[int] | np.ndarray,
    y: list[int] | np.ndarray,
    on: list[int] | np.ndarray,
) -> capture_data.EventBatch:
    return capture_data.EventBatch(
        np.asarray(t, dtype=np.uint64),
        np.asarray(x, dtype=np.uint16),
        np.asarray(y, dtype=np.uint16),
        np.asarray(on, dtype=np.uint8),
    )


def triggers(
    t: list[int] | np.ndarray,
    ids: list[int] | np.ndarray,
    rising: list[int] | np.ndarray,
) -> capture_data.TriggerBatch:
    return capture_data.TriggerBatch(
        np.asarray(t, dtype=np.uint64),
        np.asarray(ids, dtype=np.uint8),
        np.asarray(rising, dtype=np.uint8),
    )


class EventVisualizationTests(unittest.TestCase):
    def test_defaults_are_display_parameters_not_sensor_calibration(self):
        config = VisualizationConfig()
        self.assertEqual(config.display_window_us, 50_000)
        self.assertEqual(config.rate_bin_us, 10_000)
        self.assertEqual(config.visible_history_us, 1_000_000)
        self.assertEqual(DEFAULT_DISPLAY_WINDOW_US, 50_000)
        self.assertEqual(DEFAULT_RATE_BIN_US, 10_000)
        self.assertEqual(DEFAULT_VISIBLE_HISTORY_US, 1_000_000)
        self.assertEqual(DEFAULT_XYT_POINT_LIMIT, 4096)

    def test_fixed_geometry_polarity_counts_and_exclusive_window_boundary(self):
        state = EventVisualization(4, 3)
        state.add_events(
            events([100, 200, 49_999, 50_000], [0, 0, 0, 1], [0, 0, 0, 1], [1, 0, 1, 0])
        )
        frame = state.render(50_000, include_cloud=False)
        self.assertEqual((frame.width, frame.height), (4, 3))
        self.assertEqual(int(frame.count_on[0, 0]), 2)
        self.assertEqual(int(frame.count_off[0, 0]), 1)
        self.assertEqual(int(frame.count_off[1, 1]), 1)
        self.assertEqual(frame.window_events, 4)
        expired = state.render(100_000, include_cloud=False)
        self.assertEqual(int(expired.count_on.sum()), 0)
        self.assertEqual(int(expired.count_off.sum()), 0)
        self.assertTrue(np.all(expired.age_on_ms == -1.0))
        self.assertTrue(np.all(expired.age_off_ms == -1.0))

    def test_full_sensor_counts_are_aggregated_before_fixed_display_downscale(self):
        state = EventVisualization(1280, 720)
        state.add_events(
            events([1, 2, 3, 4, 5], [0, 1, 1, 2, 2], [0, 0, 0, 0, 0], [1, 1, 0, 0, 0])
        )
        frame = state.render(5, include_cloud=False)
        self.assertEqual((frame.width, frame.height), (640, 360))
        self.assertEqual(int(frame.count_on[0, 0]), 2)
        self.assertEqual(int(frame.count_off[0, 0]), 1)
        self.assertEqual(int(frame.count_off[0, 1]), 2)
        self.assertEqual(frame.window_events, 5)
        self.assertEqual(state.total_events_aggregated, 5)
        self.assertEqual(activity_rgb(frame).shape, (360, 640, 3))
        self.assertEqual(age_rgb(frame).shape, (360, 640, 3))

    def test_last_on_and_off_age_surfaces_use_latest_polarity_event_and_clear_at_window(
        self,
    ):
        state = EventVisualization(2, 1)
        state.add_events(events([100, 200, 1_000], [0, 0, 0], [0, 0, 0], [1, 0, 1]))
        frame = state.render(10_000, include_cloud=False)
        self.assertAlmostEqual(float(frame.age_on_ms[0, 0]), 9.0)
        self.assertAlmostEqual(float(frame.age_off_ms[0, 0]), 9.8, places=5)
        cleared = state.render(51_000, include_cloud=False)
        self.assertEqual(int(cleared.count_on.sum()), 0)
        self.assertEqual(int(cleared.count_off.sum()), 0)
        self.assertEqual(float(cleared.age_on_ms[0, 0]), -1.0)
        self.assertEqual(float(cleared.age_off_ms[0, 0]), -1.0)

    def test_relative_xyt_uses_trigger_anchor_and_strict_deterministic_sample_limit(
        self,
    ):
        timestamps = np.arange(5000, dtype=np.uint64) * 80
        state = EventVisualization(16, 16)
        state.add_events(
            events(
                timestamps,
                np.arange(5000) % 16,
                np.arange(5000) % 16,
                np.arange(5000) % 2,
            )
        )
        state.add_triggers(triggers([200_000], [3], [1]))
        frame = state.render(int(timestamps[-1]))
        self.assertEqual(frame.point_raw_events, 5000)
        self.assertEqual(frame.point_sampled_events, 4096)
        self.assertEqual(frame.point_anchor_us, 200_000)
        self.assertEqual(
            (frame.point_window_start_us, frame.point_window_end_us), (0, 400_000)
        )
        self.assertEqual(frame.points_xyz.shape, (4096, 3))
        self.assertLessEqual(float(frame.points_xyz[:, 2].max()), 200.0)
        self.assertGreaterEqual(float(frame.points_xyz[:, 2].min()), -200.0)
        self.assertFalse(frame.point_slab_clipped)
        np.testing.assert_array_equal(
            frame.points_xyz, state.render(int(timestamps[-1])).points_xyz
        )

    def test_late_trigger_retains_bounded_preroll_for_centered_slab(self):
        state = EventVisualization(8, 8)
        state.add_events(
            events(
                [0, 50_000, 100_000, 200_000, 300_000, 400_000, 1_100_000],
                [0, 1, 2, 3, 4, 5, 6],
                [0, 1, 2, 3, 4, 5, 6],
                [1, 0, 1, 0, 1, 0, 1],
            )
        )
        state.add_triggers(triggers([200_000], [3], [1]))
        frame = state.render(1_100_000)
        self.assertEqual(frame.point_anchor_us, 200_000)
        self.assertEqual(
            (frame.point_window_start_us, frame.point_window_end_us), (0, 400_000)
        )
        self.assertEqual(frame.point_raw_events, 6)
        self.assertFalse(frame.point_slab_clipped)

    def test_trigger_slab_reports_clipping_after_event_budget_eviction(self):
        state = EventVisualization(4, 4, VisualizationConfig(history_event_limit=2))
        state.add_events(events([10, 20, 30], [0, 1, 2], [0, 1, 2], [1, 0, 1]))
        state.add_triggers(triggers([30], [0], [1]))
        frame = state.render(30)
        self.assertTrue(frame.point_slab_clipped)
        self.assertEqual(frame.point_raw_events, 0)
        self.assertEqual(frame.history_evicted_events, 1)

    def test_trigger_timestamps_reject_regression_across_batches(self):
        state = EventVisualization(4, 4)
        state.add_triggers(triggers([200], [0], [1]))
        with self.assertRaisesRegex(
            ValueError, "regressed across visualization batches"
        ):
            state.add_triggers(triggers([100], [0], [1]))

    def test_trimmed_history_owns_only_its_bounded_numpy_storage(self):
        base = np.zeros(200_000, dtype=EVENT_DTYPE)
        base["t"] = np.arange(len(base), dtype=np.uint64)
        retained_source = base[50_000:]
        state = EventVisualization(4, 3, VisualizationConfig(history_event_limit=4096))
        state.add_events(
            capture_data.EventBatch(
                retained_source["t"],
                retained_source["x"],
                retained_source["y"],
                retained_source["on"],
            )
        )
        retained = state._history[0]
        planes = (
            state._last_on.nbytes
            + state._last_off.nbytes
            + state._seen_on.nbytes
            + state._seen_off.nbytes
            + state._x_targets.nbytes
            + state._y_targets.nbytes
        )
        self.assertGreater(base.nbytes, retained.nbytes)
        self.assertEqual(retained.nbytes, 4096 * EVENT_DTYPE.itemsize)
        self.assertIsNone(retained.base)
        self.assertFalse(np.shares_memory(retained, base))
        self.assertEqual(state.memory_bytes, planes + retained.nbytes)

    def test_latest_relative_xyt_slab_without_rising_trigger(self):
        state = EventVisualization(8, 8)
        state.add_events(
            events([100_000, 200_000, 500_000], [0, 1, 2], [0, 1, 2], [1, 0, 1])
        )
        frame = state.render(500_000)
        self.assertEqual(frame.point_anchor_us, 500_000)
        self.assertEqual(
            (frame.point_window_start_us, frame.point_window_end_us), (100_000, 500_000)
        )
        self.assertEqual(frame.points_xyz[:, 2].tolist(), [-400.0, -300.0, 0.0])

    def test_history_memory_cap_accounts_for_evicted_visualization_events(self):
        config = VisualizationConfig(history_event_limit=64)
        state = EventVisualization(16, 16, config)
        state.add_events(
            events(
                np.arange(100),
                np.arange(100) % 16,
                np.arange(100) % 16,
                np.arange(100) % 2,
            )
        )
        frame = state.render(99)
        self.assertEqual(frame.history_events, 64)
        self.assertEqual(frame.history_evicted_events, 36)
        self.assertEqual(frame.window_events, 64)
        self.assertEqual(state.total_events_aggregated, 100)
        self.assertLessEqual(frame.memory_bytes, 1_000_000)

    def test_fixed_geometry_rejects_out_of_sensor_coordinates_and_regressing_batches(
        self,
    ):
        state = EventVisualization(4, 4)
        with self.assertRaisesRegex(ValueError, "fixed sensor geometry"):
            state.add_events(events([1], [4], [0], [1]))
        state.add_events(events([10], [0], [0], [1]))
        with self.assertRaisesRegex(ValueError, "regressed"):
            state.add_events(events([9], [0], [0], [1]))

    def test_deterministic_burst_measures_actual_compute_and_representation_memory(
        self,
    ):
        count = 200_000
        sequence = np.arange(count, dtype=np.uint64)
        state = EventVisualization(640, 480)
        batch = events(
            sequence, (sequence * 17) % 640, (sequence * 29) % 480, sequence % 2
        )
        started = time.perf_counter()
        state.add_events(batch)
        frame = state.render(int(sequence[-1]))
        elapsed_ms = (time.perf_counter() - started) * 1000.0
        self.assertEqual(frame.history_events, count)
        self.assertEqual(frame.point_raw_events, count)
        self.assertEqual(frame.point_sampled_events, 4096)
        self.assertLessEqual(frame.memory_bytes, 192 * 1024 * 1024)
        print(
            f"deterministic_burst_events={count} compute_ms={elapsed_ms:.3f} representation_bytes={frame.memory_bytes}"
        )


if __name__ == "__main__":
    unittest.main()
