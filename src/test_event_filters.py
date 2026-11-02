from __future__ import annotations

import pathlib
import sys
import unittest

import numpy as np

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

from capture_data import EventBatch, TriggerBatch
from event_filters import (
    MAX_FILTER_STATE_BYTES,
    MAX_STATE_SENSOR_PIXELS,
    EventFilterPipeline,
    PerPixelRefractoryFilter,
    PolarityFilter,
    SensorGeometry,
    SpatialROIFilter,
    SpatiotemporalNeighborFilter,
    TemporalRangeFilter,
)


def _batch(
    timestamps: list[int],
    xs: list[int],
    ys: list[int],
    polarities: list[bool],
) -> EventBatch:
    return EventBatch(
        np.asarray(timestamps, dtype=np.uint64),
        np.asarray(xs, dtype=np.uint16),
        np.asarray(ys, dtype=np.uint16),
        np.asarray(polarities, dtype=np.bool_),
    )


class EventFilterPipelineTests(unittest.TestCase):
    def test_empty_configuration_is_passthrough_and_preserves_triggers(self) -> None:
        events = _batch([10, 20, 30], [0, 1, 2], [0, 1, 1], [True, False, True])
        triggers = TriggerBatch(
            np.asarray([15, 25], dtype=np.uint64),
            np.asarray([1, 2], dtype=np.uint8),
            np.asarray([True, False], dtype=np.bool_),
        )
        event_bytes = events.encode()
        trigger_bytes = triggers.encode()
        original_arrays = tuple(
            array.copy() for array in (events.t, events.x, events.y, events.on)
        )
        pipeline = EventFilterPipeline(SensorGeometry(3, 2))

        result = pipeline.apply(events, source_generation=1, triggers=triggers)

        self.assertEqual(pipeline.filters, ())
        self.assertIs(result.events, events)
        self.assertIs(result.triggers, triggers)
        self.assertEqual(
            (result.input_count, result.retained_count, result.rejected_count),
            (3, 3, 0),
        )
        self.assertEqual(result.stages, ())
        self.assertEqual(events.encode(), event_bytes)
        self.assertEqual(triggers.encode(), trigger_bytes)
        for actual, expected in zip(
            (events.t, events.x, events.y, events.on), original_arrays, strict=True
        ):
            np.testing.assert_array_equal(actual, expected)

    def test_temporal_range_is_half_open_and_excludes_exact_end(self) -> None:
        events = _batch(
            [9, 10, 15, 19, 20],
            [0, 1, 2, 3, 4],
            [0, 0, 0, 0, 0],
            [True, True, False, True, False],
        )
        pipeline = EventFilterPipeline(
            SensorGeometry(5, 1), (TemporalRangeFilter(10, 20),)
        )

        result = pipeline.apply(events, source_generation=1)

        np.testing.assert_array_equal(result.events.t, [10, 15, 19])
        self.assertNotIn(20, result.events.t)
        self.assertEqual(
            (result.input_count, result.retained_count, result.rejected_count),
            (5, 3, 2),
        )
        self.assertEqual(
            result.stages,
            (type(result.stages[0])("TemporalRangeFilter", 5, 3, 2),),
        )

    def test_temporal_range_can_include_uint64_max_with_exclusive_limit(self) -> None:
        uint64_max = (1 << 64) - 1
        events = _batch([uint64_max - 1, uint64_max], [0, 1], [0, 0], [True, False])
        pipeline = EventFilterPipeline(
            SensorGeometry(2, 1), (TemporalRangeFilter(0, 1 << 64),)
        )

        result = pipeline.apply(events, source_generation=1)

        np.testing.assert_array_equal(result.events.t, [uint64_max - 1, uint64_max])

    def test_roi_and_polarity_compose_in_declared_order(self) -> None:
        events = _batch(
            [10, 11, 12, 20, 21],
            [0, 1, 2, 1, 1],
            [0, 0, 0, 1, 1],
            [False, True, True, False, True],
        )
        pipeline = EventFilterPipeline(
            SensorGeometry(3, 2),
            (
                TemporalRangeFilter(10, 22),
                SpatialROIFilter(1, 0, 3, 2),
                PolarityFilter(include_on=True, include_off=False),
            ),
        )
        original_bytes = events.encode()
        original_arrays = tuple(
            array.copy() for array in (events.t, events.x, events.y, events.on)
        )

        result = pipeline.apply(events, source_generation=1)

        self.assertIsNot(result.events, events)
        np.testing.assert_array_equal(result.events.t, [11, 12, 21])
        np.testing.assert_array_equal(result.events.x, [1, 2, 1])
        self.assertEqual(events.encode(), original_bytes)
        for actual, expected in zip(
            (events.t, events.x, events.y, events.on), original_arrays, strict=True
        ):
            np.testing.assert_array_equal(actual, expected)
        self.assertEqual(
            [
                (
                    stage.filter_name,
                    stage.input_count,
                    stage.retained_count,
                    stage.rejected_count,
                )
                for stage in result.stages
            ],
            [
                ("TemporalRangeFilter", 5, 5, 0),
                ("SpatialROIFilter", 5, 4, 1),
                ("PolarityFilter", 4, 3, 1),
            ],
        )
        self.assertEqual(
            (result.input_count, result.retained_count, result.rejected_count),
            (5, 3, 2),
        )

    def test_filter_order_changes_stateful_composition_deterministically(self) -> None:
        events = _batch(
            [10, 11, 19, 20],
            [1, 2, 1, 1],
            [1, 1, 1, 1],
            [True, True, False, True],
        )
        geometry = SensorGeometry(3, 3)
        refractory_first = EventFilterPipeline(
            geometry,
            (PerPixelRefractoryFilter(10), PolarityFilter(True, False)),
        )
        polarity_first = EventFilterPipeline(
            geometry,
            (PolarityFilter(True, False), PerPixelRefractoryFilter(10)),
        )

        first_result = refractory_first.apply(events, source_generation=1)
        second_result = polarity_first.apply(events, source_generation=1)

        np.testing.assert_array_equal(first_result.events.t, [10, 11])
        np.testing.assert_array_equal(second_result.events.t, [10, 11, 20])
        self.assertEqual(
            tuple(stage.filter_name for stage in first_result.stages),
            ("PerPixelRefractoryFilter", "PolarityFilter"),
        )
        self.assertEqual(
            tuple(stage.filter_name for stage in second_result.stages),
            ("PolarityFilter", "PerPixelRefractoryFilter"),
        )

    def test_refractory_suppression_is_partition_invariant_and_keeps_exact_edge(
        self,
    ) -> None:
        events = _batch(
            [100, 109, 118, 130, 140],
            [0, 0, 0, 0, 0],
            [0, 0, 0, 0, 0],
            [True, False, True, False, True],
        )
        filter_spec = (PerPixelRefractoryFilter(10),)
        whole = EventFilterPipeline(SensorGeometry(1, 1), filter_spec)
        whole_result = whole.apply(events, source_generation=4)
        partitioned = EventFilterPipeline(SensorGeometry(1, 1), filter_spec)
        parts = (
            _batch([100, 109], [0, 0], [0, 0], [True, False]),
            _batch([118], [0], [0], [True]),
            _batch([130, 140], [0, 0], [0, 0], [False, True]),
        )
        results = [partitioned.apply(part, source_generation=4) for part in parts]
        joined = np.concatenate([result.events.t for result in results])

        np.testing.assert_array_equal(whole_result.events.t, [100, 130, 140])
        np.testing.assert_array_equal(joined, whole_result.events.t)

    def test_neighbor_filter_is_causal_bounded_and_partition_invariant(self) -> None:
        events = _batch(
            [100, 100, 101, 112],
            [1, 2, 3, 4],
            [1, 1, 1, 1],
            [True, False, True, False],
        )
        filter_spec = (SpatiotemporalNeighborFilter(10, 1, 1),)
        whole = EventFilterPipeline(SensorGeometry(6, 3), filter_spec)
        whole_result = whole.apply(events, source_generation=7)
        partitioned = EventFilterPipeline(SensorGeometry(6, 3), filter_spec)
        parts = (
            _batch([100], [1], [1], [True]),
            _batch([100], [2], [1], [False]),
            _batch([101], [3], [1], [True]),
            _batch([112], [4], [1], [False]),
        )
        results = [partitioned.apply(part, source_generation=7) for part in parts]
        joined = np.concatenate([result.events.t for result in results])

        np.testing.assert_array_equal(whole_result.events.t, [101])
        np.testing.assert_array_equal(joined, whole_result.events.t)

    def test_neighbor_time_window_includes_exact_age_boundary(self) -> None:
        events = _batch([100, 110], [1, 2], [1, 1], [True, False])
        pipeline = EventFilterPipeline(
            SensorGeometry(4, 3), (SpatiotemporalNeighborFilter(10, 1, 1),)
        )

        result = pipeline.apply(events, source_generation=1)

        np.testing.assert_array_equal(result.events.t, [110])

    def test_neighbor_equal_timestamp_groups_match_causal_oracle_for_every_partition(
        self,
    ) -> None:
        for origin in (0, (1 << 64) - 100):
            timestamps = [origin + value for value in (0, 0, 5, 10, 10, 10, 20, 20, 21)]
            xs = [0, 1, 0, 0, 1, 2, 0, 1, 2]
            ys = [0] * len(xs)
            polarities = [index % 2 == 0 for index in range(len(xs))]
            events = _batch(timestamps, xs, ys, polarities)
            keep = []
            for index, timestamp in enumerate(timestamps):
                neighboring_pixels = {
                    (xs[prior], ys[prior])
                    for prior in range(index)
                    if 0 < timestamp - timestamps[prior] <= 20
                    and max(abs(xs[index] - xs[prior]), abs(ys[index] - ys[prior])) <= 1
                    and (xs[index], ys[index]) != (xs[prior], ys[prior])
                }
                keep.append(bool(neighboring_pixels))
            for partition in range(1 << (events.count - 1)):
                pipeline = EventFilterPipeline(
                    SensorGeometry(3, 1), (SpatiotemporalNeighborFilter(20, 1, 1),)
                )
                boundaries = (
                    [0]
                    + [
                        index
                        for index in range(1, events.count)
                        if partition & (1 << (index - 1))
                    ]
                    + [events.count]
                )
                outputs = []
                for start, end in zip(boundaries, boundaries[1:]):
                    outputs.append(
                        pipeline.apply(
                            EventBatch(
                                *(
                                    field[start:end]
                                    for field in (
                                        events.t,
                                        events.x,
                                        events.y,
                                        events.on,
                                    )
                                )
                            ),
                            source_generation=1,
                        ).events
                    )
                for field in ("t", "x", "y", "on"):
                    actual = np.concatenate(
                        [getattr(output, field) for output in outputs]
                    )
                    np.testing.assert_array_equal(actual, getattr(events, field)[keep])

    def test_seek_backward_time_and_generation_change_reset_refractory_state(
        self,
    ) -> None:
        pipeline = EventFilterPipeline(
            SensorGeometry(1, 1), (PerPixelRefractoryFilter(10),)
        )

        first = pipeline.apply(_batch([100], [0], [0], [True]), source_generation=1)
        suppressed = pipeline.apply(
            _batch([105], [0], [0], [False]), source_generation=1
        )
        backward = pipeline.apply(_batch([10], [0], [0], [True]), source_generation=1)
        after_backward = pipeline.apply(
            _batch([11], [0], [0], [False]), source_generation=1
        )
        changed_generation = pipeline.apply(
            _batch([12], [0], [0], [True]), source_generation=2
        )
        sought = pipeline.apply(
            _batch([13], [0], [0], [False]), source_generation=2, seek=True
        )

        self.assertEqual(first.retained_count, 1)
        self.assertEqual(suppressed.retained_count, 0)
        self.assertEqual(backward.retained_count, 1)
        self.assertEqual(after_backward.retained_count, 0)
        self.assertEqual(changed_generation.retained_count, 1)
        self.assertEqual(sought.retained_count, 1)

    def test_manual_reset_and_reconfiguration_clear_temporal_state(self) -> None:
        pipeline = EventFilterPipeline(
            SensorGeometry(1, 1), (PerPixelRefractoryFilter(10),)
        )
        pipeline.apply(_batch([100], [0], [0], [True]), source_generation=3)
        self.assertEqual(
            pipeline.apply(
                _batch([101], [0], [0], [True]), source_generation=3
            ).retained_count,
            0,
        )

        pipeline.reset(source_generation=3)
        reset_result = pipeline.apply(
            _batch([102], [0], [0], [True]), source_generation=3
        )
        pipeline.configure((PolarityFilter(include_on=True, include_off=False),))
        configured_result = pipeline.apply(
            _batch([103], [0], [0], [True]), source_generation=3
        )

        self.assertEqual(reset_result.retained_count, 1)
        self.assertEqual(configured_result.retained_count, 1)
        self.assertEqual(pipeline.filters, (PolarityFilter(True, False),))
        self.assertEqual(pipeline.state_bytes, 0)

    def test_malformed_coordinates_and_bounds_are_rejected(self) -> None:
        pipeline = EventFilterPipeline(SensorGeometry(3, 2))
        outside = _batch([1, 2], [0, 1], [0, 1], [True, False])
        outside.x[1] = 3
        with self.assertRaisesRegex(ValueError, "sensor geometry"):
            pipeline.apply(outside, source_generation=1)

        negative = EventBatch(
            np.asarray([1], dtype=np.uint64),
            np.asarray([0], dtype=np.int64),
            np.asarray([0], dtype=np.int64),
            np.asarray([True], dtype=np.bool_),
        )
        negative.x[0] = -1
        with self.assertRaisesRegex(ValueError, "uint16 sensor range"):
            pipeline.apply(negative, source_generation=1)

        with self.assertRaisesRegex(ValueError, "ROI exceeds"):
            EventFilterPipeline(SensorGeometry(3, 2), (SpatialROIFilter(0, 0, 4, 2),))

    def test_invalid_parameters_and_unbounded_temporal_geometry_fail_closed(
        self,
    ) -> None:
        with self.assertRaises(ValueError):
            SensorGeometry(0, 1)
        with self.assertRaises(ValueError):
            TemporalRangeFilter(10, 9)
        with self.assertRaises(ValueError):
            TemporalRangeFilter(10, 10)
        with self.assertRaises(ValueError):
            SpatialROIFilter(0, 0, 0, 1)
        with self.assertRaises(ValueError):
            SpatiotemporalNeighborFilter(10, 1, 9)
        with self.assertRaisesRegex(ValueError, "bounded sensor-state"):
            EventFilterPipeline(
                SensorGeometry(2048, 2048), (PerPixelRefractoryFilter(10),)
            )
        with self.assertRaisesRegex(ValueError, "only once"):
            EventFilterPipeline(
                SensorGeometry(1, 1),
                (PolarityFilter(True, False), PolarityFilter(False, True)),
            )

    def test_temporal_state_memory_is_fixed_by_geometry_not_batch_count(self) -> None:
        geometry = SensorGeometry(256, 256)
        pipeline = EventFilterPipeline(
            geometry,
            (
                PerPixelRefractoryFilter(5),
                SpatiotemporalNeighborFilter(20, 1, 1),
            ),
        )
        expected_state_bytes = (
            3
            * geometry.pixel_count
            * (np.dtype(np.uint64).itemsize + np.dtype(np.bool_).itemsize)
        )
        self.assertEqual(pipeline.state_bytes, expected_state_bytes)
        self.assertLessEqual(pipeline.state_bytes, MAX_FILTER_STATE_BYTES)
        timestamps = np.arange(1024, dtype=np.uint64)
        xs = (np.arange(1024) % geometry.width).astype(np.uint16)
        ys = (np.arange(1024) // geometry.width).astype(np.uint16)
        polarities = (np.arange(1024) % 2).astype(np.bool_)

        for batch_index in range(24):
            offset = batch_index * 2048
            batch = EventBatch(timestamps + offset, xs, ys, polarities)
            pipeline.apply(batch, source_generation=9)
            self.assertEqual(pipeline.state_bytes, expected_state_bytes)

        self.assertLessEqual(pipeline.state_bytes, MAX_FILTER_STATE_BYTES)
        self.assertLessEqual(geometry.pixel_count, MAX_STATE_SENSOR_PIXELS)

    def test_combined_temporal_states_fail_before_exceeding_the_byte_budget(
        self,
    ) -> None:
        with self.assertRaisesRegex(ValueError, "byte budget"):
            EventFilterPipeline(
                SensorGeometry(2048, 1024),
                (PerPixelRefractoryFilter(5), SpatiotemporalNeighborFilter(20, 1, 1)),
            )


if __name__ == "__main__":
    unittest.main()
