use std::mem::size_of;
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::Instant;

use native_stream_types::{NativeBatch, NativeEvent, NativeTrigger};

use super::*;

fn event(t_us: u64, x: u16, y: u16, on: bool) -> NativeEvent {
    NativeEvent { t_us, x, y, on }
}

fn batch(events: Vec<NativeEvent>, sensor_clock_us: u64) -> NativeBatch {
    NativeBatch {
        events,
        triggers: Vec::new(),
        sensor_clock_us,
        received_at: Instant::now(),
        health: None,
    }
}

fn frame(sequence: u64, pixels: Vec<u8>) -> NativePreviewFrame {
    NativePreviewFrame {
        sequence,
        width: pixels.len() as u32,
        height: 1,
        sensor_width: pixels.len() as u32,
        sensor_height: 1,
        sensor_clock_us: sequence,
        received_at: Instant::now(),
        pixels,
    }
}

fn preview_with(
    accumulator: PreviewAccumulator,
    width: u32,
    height: u32,
    accumulation_ms: u32,
) -> NativePreview {
    NativePreview::new_with_config(
        width,
        height,
        accumulation_ms,
        PreviewConfig::wire(accumulator),
    )
    .unwrap()
}

fn full_preview_with(
    accumulator: PreviewAccumulator,
    width: u32,
    height: u32,
    accumulation_ms: u32,
) -> NativePreview {
    NativePreview::new_with_config(
        width,
        height,
        accumulation_ms,
        PreviewConfig::full_resolution(accumulator),
    )
    .unwrap()
}

fn assert_metal_active(preview: &NativePreview) {
    assert_eq!(
        preview.accumulator_state(),
        PreviewAccumulatorState::MetalActive,
        "Metal preview test requires an active Metal backend"
    );
    assert_eq!(preview.accumulator(), PreviewAccumulator::Metal);
    assert!(preview.metal_accumulator().is_some());
}

fn assert_accumulators_match(
    cpu: &mut NativePreview,
    metal: &mut NativePreview,
    events: Vec<NativeEvent>,
    sensor_clock_us: u64,
) {
    assert_metal_active(metal);
    let input = batch(events, sensor_clock_us);
    cpu.update(&input).unwrap();
    metal.update(&input).unwrap();
    let cpu_frame = cpu.frame().unwrap();
    let metal_frame = metal.frame().unwrap();
    assert_eq!(cpu_frame.sequence, metal_frame.sequence);
    assert_eq!(cpu_frame.width, metal_frame.width);
    assert_eq!(cpu_frame.height, metal_frame.height);
    assert_eq!(cpu_frame.sensor_width, metal_frame.sensor_width);
    assert_eq!(cpu_frame.sensor_height, metal_frame.sensor_height);
    assert_eq!(cpu_frame.sensor_clock_us, metal_frame.sensor_clock_us);
    assert_eq!(cpu_frame.pixels, metal_frame.pixels);
    let cpu_stats = cpu.stats();
    let metal_stats = metal.stats();
    assert_eq!(cpu_stats.batches_processed, metal_stats.batches_processed);
    assert_eq!(cpu_stats.events_processed, metal_stats.events_processed);
    assert_eq!(cpu_stats.frames_built, metal_stats.frames_built);
    assert_eq!(
        cpu_stats.frame_pixel_bytes_built,
        metal_stats.frame_pixel_bytes_built
    );
    assert!(
        metal_stats.retained_capacity_bytes <= cpu_stats.retained_capacity_bytes,
        "Metal preview must not retain more CPU histogram memory"
    );
    assert_eq!(
        cpu_stats.maximum_frame_bytes,
        metal_stats.maximum_frame_bytes
    );
    assert_eq!(cpu_stats.accumulation_ms, metal_stats.accumulation_ms);
    assert_eq!(cpu_stats.sensor_clock_us, metal_stats.sensor_clock_us);
    let accumulator = metal
        .metal_accumulator()
        .expect("Metal accumulator must remain active");
    let (positive, negative) = accumulator.read_counts().unwrap();
    let (cpu_positive, cpu_negative) = cpu.cpu_counts().unwrap();
    assert_eq!(cpu_positive, positive.as_slice());
    assert_eq!(cpu_negative, negative.as_slice());
}

#[test]
fn counts_on_off_and_ties_match_the_count_window_contract() {
    let mut preview = NativePreview::new(3, 1, 10).unwrap();
    let input = batch(
        vec![
            event(10, 0, 0, true),
            event(10, 0, 0, true),
            event(10, 0, 0, false),
            event(10, 1, 0, false),
            event(10, 1, 0, false),
            event(10, 1, 0, true),
            event(10, 2, 0, true),
            event(10, 2, 0, false),
        ],
        10,
    );
    preview.update(&input).unwrap();
    let output = preview.frame().unwrap();
    assert_eq!(output.pixels, vec![1, 2, 0]);
    assert_eq!(output.sensor_clock_us, 10);
    assert_eq!(output.received_at, input.received_at);
    assert_eq!(output.sequence, 1);
}

#[test]
fn bucket_edges_expire_only_the_oldest_ring_slot() {
    let mut preview = NativePreview::new(1, 1, 10).unwrap();
    let first = batch(vec![event(999, 0, 0, true)], 999);
    preview.update(&first).unwrap();
    assert_eq!(preview.frame().unwrap().pixels, vec![1]);
    let second = batch(vec![event(1_000, 0, 0, false)], 1_000);
    preview.update(&second).unwrap();
    assert_eq!(preview.frame().unwrap().pixels, vec![0]);
    let tenth = batch(vec![event(10_000, 0, 0, true)], 10_000);
    preview.update(&tenth).unwrap();
    assert_eq!(preview.frame().unwrap().pixels, vec![0]);
    let eleventh = batch(vec![event(11_000, 0, 0, true)], 11_000);
    preview.update(&eleventh).unwrap();
    assert_eq!(preview.frame().unwrap().pixels, vec![1]);
}

#[test]
fn empty_and_trigger_only_batches_expire_pixels_on_the_sensor_clock() {
    let mut preview = NativePreview::new(1, 1, 10).unwrap();
    preview
        .update(&batch(vec![event(999, 0, 0, true)], 999))
        .unwrap();
    preview.update(&batch(Vec::new(), 9_999)).unwrap();
    assert_eq!(preview.frame().unwrap().pixels, vec![1]);
    let mut trigger_only = batch(Vec::new(), 10_000);
    trigger_only.triggers.push(NativeTrigger {
        t_us: 10_000,
        id: 7,
        rising: true,
    });
    preview.update(&trigger_only).unwrap();
    assert_eq!(preview.frame().unwrap().pixels, vec![0]);
    assert_eq!(preview.stats().sensor_clock_us, Some(10_000));
    assert_eq!(trigger_only.triggers.len(), 1);
}

#[test]
fn late_split_batches_cannot_repopulate_expired_ring_slots() {
    let mut preview = NativePreview::new(1, 1, 10).unwrap();
    preview
        .update(&batch(vec![event(1, 0, 0, true)], 20_000))
        .unwrap();
    preview
        .update(&batch(vec![event(2, 0, 0, true)], 20_000))
        .unwrap();
    assert_eq!(preview.frame().unwrap().pixels, vec![0]);
    preview
        .update(&batch(vec![event(20_000, 0, 0, false)], 20_000))
        .unwrap();
    assert_eq!(preview.frame().unwrap().pixels, vec![2]);
}

#[test]
fn future_event_rejection_preserves_pixels_and_counters() {
    let mut preview = NativePreview::new(1, 1, 10).unwrap();
    preview
        .update(&batch(vec![event(1, 0, 0, true)], 1))
        .unwrap();
    let before = preview.stats();
    assert!(matches!(
        preview.update(&batch(
            vec![event(2, 0, 0, false), event(4, 0, 0, false)],
            3
        )),
        Err(PreviewError::EventTimestampExceedsBatchClock)
    ));
    let after = preview.stats();
    assert_eq!(after.events_processed, before.events_processed);
    assert_eq!(after.batches_processed, before.batches_processed);
    assert_eq!(after.sensor_clock_us, before.sensor_clock_us);
    assert_eq!(preview.frame().unwrap().pixels, vec![1]);
}

#[test]
fn preview_preserves_sensor_timestamps_at_the_uint64_boundary() {
    let mut preview = NativePreview::new(2, 1, 10).unwrap();
    preview
        .update(&batch(
            vec![
                event(u64::MAX - 1, 0, 0, true),
                event(u64::MAX, 1, 0, false),
            ],
            u64::MAX,
        ))
        .unwrap();
    let frame = preview.frame().unwrap();
    assert_eq!(frame.sensor_clock_us, u64::MAX);
    assert_eq!(frame.pixels, vec![1, 2]);
}

#[test]
fn optimized_histograms_match_a_direct_sensor_window_reference() {
    let mut preview = NativePreview::new(1_281, 721, 10).unwrap();
    let mut history = Vec::new();
    for round in 0..24_u64 {
        let clock = round * 2_500 + 2_499;
        let events = (0..1_000_u64)
            .map(|index| {
                event(
                    round * 2_500 + index * 2,
                    ((index * 71) % 1_281) as u16,
                    ((index * 103) % 721) as u16,
                    (index + round).is_multiple_of(3),
                )
            })
            .collect::<Vec<_>>();
        history.extend(events.iter().copied());
        preview.update(&batch(events, clock)).unwrap();
        let frame = preview.frame().unwrap();
        let oldest_bucket = (clock / 1_000).saturating_sub(9);
        let mut counts = vec![0_i64; frame.pixels.len()];
        for event in history
            .iter()
            .filter(|event| event.t_us / 1_000 >= oldest_bucket)
        {
            let x = u64::from(event.x) * u64::from(frame.width) / 1_281;
            let y = u64::from(event.y) * u64::from(frame.height) / 721;
            counts[(y * u64::from(frame.width) + x) as usize] += if event.on { 1 } else { -1 };
        }
        for (pixel, count) in frame.pixels.iter().zip(counts) {
            assert_eq!(
                *pixel,
                if count > 0 {
                    1
                } else if count < 0 {
                    2
                } else {
                    0
                }
            );
        }
    }
}

#[test]
fn cache_block_render_preserves_saturated_polarity_counts() {
    let mut preview =
        NativePreview::new_with_config(1, 1, 10, PreviewConfig::wire(PreviewAccumulator::Cpu))
            .unwrap();
    preview.update(&batch(Vec::new(), 0)).unwrap();
    {
        let (positive, negative) = preview.cpu_counts_mut().unwrap();
        positive.fill(u32::MAX);
        negative.fill(u32::MAX);
    }
    assert_eq!(preview.frame().unwrap().pixels, vec![0]);
    {
        let (_, negative) = preview.cpu_counts_mut().unwrap();
        negative[9] -= 1;
    }
    assert_eq!(preview.frame().unwrap().pixels, vec![1]);
}

#[test]
fn full_downscaled_frame_is_covered_by_sensor_coordinates() {
    let sensor_width = 1_281_u32;
    let sensor_height = 721_u32;
    let mut preview = NativePreview::new(sensor_width, sensor_height, 1).unwrap();
    let (width, height) = preview.dimensions();
    assert_eq!((width, height), (640, 360));
    let mut events = Vec::with_capacity((width * height) as usize);
    for output_y in 0..height {
        let sensor_y = (u64::from(output_y) * u64::from(sensor_height) + u64::from(height) - 1)
            / u64::from(height);
        for output_x in 0..width {
            let sensor_x = (u64::from(output_x) * u64::from(sensor_width) + u64::from(width) - 1)
                / u64::from(width);
            events.push(event(0, sensor_x as u16, sensor_y as u16, true));
        }
    }
    let split = native_stream_types::MAX_NATIVE_BATCH_EVENTS;
    let remaining = events.split_off(split);
    preview.update(&batch(events, 0)).unwrap();
    preview.update(&batch(remaining, 0)).unwrap();
    let output = preview.frame().unwrap();
    assert!(output.pixels.iter().all(|pixel| *pixel == 1));
    assert_eq!(output.pixels.len(), (width * height) as usize);
    assert!(width <= WIRE_PREVIEW_MAX_EDGE && height <= WIRE_PREVIEW_MAX_EDGE);
}

#[test]
fn full_resolution_frame_is_covered_by_sensor_coordinates() {
    let sensor_width = 1_280_u32;
    let sensor_height = 720_u32;
    let mut preview = NativePreview::new_full_resolution(sensor_width, sensor_height, 1).unwrap();
    let (width, height) = preview.dimensions();
    assert_eq!((width, height), (sensor_width, sensor_height));
    let mut events = Vec::with_capacity((width * height) as usize);
    for y in 0..height {
        for x in 0..width {
            events.push(event(0, x as u16, y as u16, true));
        }
    }
    let mut remaining = events.split_off(native_stream_types::MAX_NATIVE_BATCH_EVENTS);
    preview.update(&batch(events, 0)).unwrap();
    while !remaining.is_empty() {
        let split = remaining
            .len()
            .min(native_stream_types::MAX_NATIVE_BATCH_EVENTS);
        let next = remaining.split_off(split);
        preview.update(&batch(remaining, 0)).unwrap();
        remaining = next;
    }
    let output = preview.frame().unwrap();
    assert!(output.pixels.iter().all(|pixel| *pixel == 1));
    assert_eq!(output.pixels.len(), 1_280 * 720);
    assert_eq!(output.width, 1_280);
    assert_eq!(output.height, 720);
    assert_eq!(output.sensor_width, 1_280);
    assert_eq!(output.sensor_height, 720);
}

#[test]
fn full_resolution_preview_preserves_identity_pixel_mapping() {
    let mut preview = NativePreview::new_full_resolution(1_280, 720, 10).unwrap();
    let input = batch(
        vec![
            event(1, 0, 0, true),
            event(2, 1_279, 0, false),
            event(3, 0, 719, true),
            event(4, 1_279, 719, false),
            event(5, 640, 360, true),
        ],
        5,
    );
    preview.update(&input).unwrap();
    let output = preview.frame().unwrap();
    assert_eq!(output.pixels[0], 1);
    assert_eq!(output.pixels[1_279], 2);
    assert_eq!(output.pixels[719 * 1_280], 1);
    assert_eq!(output.pixels[719 * 1_280 + 1_279], 2);
    assert_eq!(output.pixels[360 * 1_280 + 640], 1);
}

#[test]
fn maximum_geometry_accepts_sparse_and_dense_batches_with_bounded_memory() {
    let mut preview = NativePreview::new(8_000, 8_000, 10_000).unwrap();
    assert_eq!(preview.dimensions(), (640, 640));
    let sparse = batch(
        vec![
            event(0, 0, 0, true),
            event(1, 7_999, 0, true),
            event(2, 0, 7_999, false),
            event(3, 7_999, 7_999, false),
        ],
        3,
    );
    preview.update(&sparse).unwrap();
    let sparse_frame = preview.frame().unwrap();
    assert_eq!(sparse_frame.pixels[0], 1);
    assert_eq!(sparse_frame.pixels[639], 1);
    assert_eq!(sparse_frame.pixels[639 * 640], 2);
    assert_eq!(sparse_frame.pixels[640 * 640 - 1], 2);
    let dense_events = (0..native_stream_types::MAX_NATIVE_BATCH_EVENTS)
        .map(|_| event(4, 7_999, 7_999, true))
        .collect();
    preview.update(&batch(dense_events, 4)).unwrap();
    let dense_frame = preview.frame().unwrap();
    assert_eq!(dense_frame.pixels[640 * 640 - 1], 1);
    assert_eq!(dense_frame.sensor_width, 8_000);
    assert_eq!(dense_frame.sensor_height, 8_000);
    assert_eq!(
        preview.stats().events_processed,
        4 + native_stream_types::MAX_NATIVE_BATCH_EVENTS as u64
    );
    assert!(preview.retained_bytes() + dense_frame.retained_bytes() <= MAX_PREVIEW_MEMORY_BYTES);
}

#[test]
fn retained_bytes_match_expected_histogram_mapping_and_frame_capacities() {
    let mut preview = NativePreview::new(8_000, 8_000, 10_000).unwrap();
    preview.update(&batch(Vec::new(), 0)).unwrap();
    let output = preview.frame().unwrap();
    let cells = 640 * 640;
    let expected_mapping_bytes = (8_000 + 8_000) * size_of::<u32>();
    let expected_histogram_bytes = cells * PREVIEW_TIME_BUCKETS * size_of::<u32>() * 2;
    let expected_preview_bytes =
        size_of::<NativePreview>() + expected_mapping_bytes + expected_histogram_bytes;
    let expected_frame_bytes = size_of::<NativePreviewFrame>() + cells;
    assert_eq!(output.width, 640);
    assert_eq!(output.height, 640);
    assert_eq!(output.pixels.capacity(), cells);
    assert_eq!(output.retained_bytes(), expected_frame_bytes);
    assert_eq!(preview.retained_bytes(), expected_preview_bytes);
    assert_eq!(
        preview.stats().retained_capacity_bytes,
        expected_preview_bytes
    );
    assert_eq!(preview.stats().maximum_frame_bytes, expected_frame_bytes);
    assert!(expected_preview_bytes + expected_frame_bytes <= MAX_PREVIEW_MEMORY_BYTES);
}

#[test]
fn invalid_batches_are_transactional_and_reset_accepts_a_new_sensor_clock() {
    let mut preview = NativePreview::new(4, 4, 10).unwrap();
    let valid = batch(vec![event(100, 1, 1, true)], 100);
    preview.update(&valid).unwrap();
    let before = preview.stats();
    let regressed_clock = batch(Vec::new(), 99);
    assert!(matches!(
        preview.update(&regressed_clock),
        Err(PreviewError::SensorClockRegressed)
    ));
    let regressed_event = batch(vec![event(99, 2, 2, false)], 101);
    assert!(matches!(
        preview.update(&regressed_event),
        Err(PreviewError::EventTimestampRegressed)
    ));
    let bad_coordinate = batch(vec![event(101, 4, 0, false)], 101);
    assert!(matches!(
        preview.update(&bad_coordinate),
        Err(PreviewError::EventCoordinateOutOfRange)
    ));
    let after = preview.stats();
    assert_eq!(after.batches_processed, before.batches_processed);
    assert_eq!(after.events_processed, before.events_processed);
    assert_eq!(after.sensor_clock_us, before.sensor_clock_us);
    assert_eq!(preview.frame().unwrap().pixels[5], 1);
    preview.reset().unwrap();
    assert!(matches!(preview.frame(), Err(PreviewError::NoBatch)));
    preview
        .update(&batch(vec![event(1, 2, 2, false)], 1))
        .unwrap();
    let after_reset = preview.frame().unwrap();
    assert_eq!(after_reset.sequence, 2);
    assert_eq!(after_reset.sensor_clock_us, 1);
    assert_eq!(after_reset.pixels[10], 2);
    assert_eq!(
        preview.stats().batches_processed,
        before.batches_processed + 1
    );
}

#[test]
fn rejected_batches_are_transactional_for_cpu_and_metal_backends() {
    for accumulator in [PreviewAccumulator::Cpu, PreviewAccumulator::Metal] {
        let mut preview = preview_with(accumulator, 4, 4, 10);
        if accumulator == PreviewAccumulator::Metal {
            assert_metal_active(&preview);
        }
        preview
            .update(&batch(vec![event(100, 1, 1, true)], 100))
            .unwrap();
        let baseline = preview.frame().unwrap().pixels;
        let before = preview.stats();
        assert!(matches!(
            preview.update(&batch(Vec::new(), 99)),
            Err(PreviewError::SensorClockRegressed)
        ));
        assert!(matches!(
            preview.update(&batch(vec![event(99, 2, 2, false)], 101)),
            Err(PreviewError::EventTimestampRegressed)
        ));
        assert!(matches!(
            preview.update(&batch(vec![event(101, 4, 0, false)], 101)),
            Err(PreviewError::EventCoordinateOutOfRange)
        ));
        assert!(matches!(
            preview.update(&batch(
                vec![event(102, 2, 2, false), event(104, 2, 2, true)],
                103
            )),
            Err(PreviewError::EventTimestampExceedsBatchClock)
        ));
        let after_rejections = preview.stats();
        assert_eq!(after_rejections.batches_processed, before.batches_processed);
        assert_eq!(after_rejections.events_processed, before.events_processed);
        assert_eq!(after_rejections.frames_built, before.frames_built);
        assert_eq!(after_rejections.sensor_clock_us, before.sensor_clock_us);
        assert_eq!(preview.frame().unwrap().pixels, baseline);
        preview
            .update(&batch(vec![event(103, 2, 2, true)], 103))
            .unwrap();
        let output = preview.frame().unwrap();
        assert_eq!(output.pixels[4 + 1], 1);
        assert_eq!(output.pixels[2 * 4 + 2], 1);
        assert_eq!(output.sequence, 3);
    }
}

#[test]
fn accumulation_changes_clear_counts_and_invalid_values_leave_state_untouched() {
    let mut preview = NativePreview::new(1, 1, 10).unwrap();
    preview
        .update(&batch(vec![event(5, 0, 0, true)], 5))
        .unwrap();
    assert!(matches!(
        preview.set_accumulation_ms(0),
        Err(PreviewError::AccumulationOutOfRange { .. })
    ));
    assert_eq!(preview.stats().accumulation_ms, 10);
    assert_eq!(preview.frame().unwrap().pixels, vec![1]);
    preview.set_accumulation_ms(20).unwrap();
    assert_eq!(preview.stats().accumulation_ms, 20);
    assert_eq!(preview.frame().unwrap().pixels, vec![0]);
    assert!(
        preview
            .set_accumulation_ms(MAX_ACCUMULATION_MS + 1)
            .is_err()
    );
}

#[test]
fn terminal_failed_backend_rejects_reset_accumulation_and_update() {
    let mut preview = NativePreview::new(2, 2, 10).unwrap();
    preview
        .update(&batch(vec![event(5, 1, 1, true)], 5))
        .unwrap();
    let failure = PreviewError::Metal(MetalError::ClearFailed);
    preview.backend = crate::backend::PreviewBackend::Failed(failure.clone());
    assert_eq!(
        preview.accumulator_state(),
        PreviewAccumulatorState::Failed(failure.clone())
    );
    assert_eq!(preview.reset(), Err(failure.clone()));
    assert_eq!(preview.set_accumulation_ms(10), Err(failure.clone()));
    assert_eq!(preview.set_accumulation_ms(20), Err(failure.clone()));
    assert_eq!(preview.stats().accumulation_ms, 10);
    assert_eq!(preview.stats().sensor_clock_us, Some(5));
    let next = batch(vec![event(10, 0, 0, false)], 10);
    assert_eq!(preview.update(&next), Err(failure.clone()));
    assert_eq!(preview.stats().batches_processed, 1);
    assert_eq!(preview.stats().sensor_clock_us, Some(5));
    assert!(matches!(preview.frame(), Err(error) if error == failure));
    assert_eq!(
        preview.accumulator_state(),
        PreviewAccumulatorState::Failed(failure)
    );
}

#[test]
fn constructor_rejects_invalid_geometry_and_accumulation() {
    assert!(matches!(
        NativePreview::new(0, 1, 1),
        Err(PreviewError::SensorDimensionsNotPositive)
    ));
    assert!(matches!(
        NativePreview::new(native_stream_types::MAX_SENSOR_EDGE_PX + 1, 1, 1),
        Err(PreviewError::SensorDimensionsOutOfRange)
    ));
    assert!(matches!(
        NativePreview::new(8_001, 8_000, 1),
        Err(PreviewError::SensorPixelLimitExceeded)
    ));
    assert!(matches!(
        NativePreview::try_with_config(
            1_280,
            720,
            10,
            PreviewConfig {
                resolution: PreviewResolution::LongestEdge(1_281),
                ..PreviewConfig::full_resolution(PreviewAccumulator::Cpu)
            }
        ),
        Err(PreviewError::PreviewEdgeOutOfRange {
            edge: 1_281,
            max_edge_px: 1_280
        })
    ));
    assert!(matches!(
        NativePreview::new(1, 1, 0),
        Err(PreviewError::AccumulationOutOfRange { .. })
    ));
    assert!(matches!(
        NativePreview::new(1, 1, MAX_ACCUMULATION_MS + 1),
        Err(PreviewError::AccumulationOutOfRange { .. })
    ));
}

#[test]
fn frame_requires_a_known_batch_clock() {
    let mut preview = NativePreview::new(1, 1, 10).unwrap();
    assert!(matches!(preview.frame(), Err(PreviewError::NoBatch)));
    assert_eq!(preview.stats().sensor_clock_us, None);
    preview
        .update(&batch(vec![event(0, 0, 0, true)], 0))
        .unwrap();
    assert_eq!(preview.frame().unwrap().sensor_clock_us, 0);
    preview.reset().unwrap();
    assert!(matches!(preview.frame(), Err(PreviewError::NoBatch)));
    assert_eq!(preview.stats().sensor_clock_us, None);
}

#[test]
fn full_resolution_memory_accounting_covers_histograms_frame_and_rgba() {
    let mut preview = full_preview_with(PreviewAccumulator::Cpu, 1_280, 720, 10);
    preview.update(&batch(Vec::new(), 0)).unwrap();
    let output = preview.frame().unwrap();
    let cells = 1_280 * 720;
    let histogram_bytes = cells * PREVIEW_TIME_BUCKETS * size_of::<u32>() * 2;
    let rgba_bytes = cells * 4;
    assert!(preview.retained_bytes() >= histogram_bytes);
    assert!(preview.retained_bytes() + output.retained_bytes() <= MAX_PREVIEW_MEMORY_BYTES);
    assert!(preview.retained_bytes() + rgba_bytes <= MAX_PREVIEW_MEMORY_BYTES);
    assert_eq!(output.pixels.len(), cells);
    assert_eq!(
        preview.stats().maximum_frame_bytes,
        cells + size_of::<NativePreviewFrame>()
    );
}

#[test]
fn full_hd_resolution_fits_the_explicit_preview_memory_bound() {
    let mut preview = NativePreview::new_full_resolution(1_920, 1_080, 10).unwrap();
    assert_eq!(preview.dimensions(), (1_920, 1_080));
    preview.update(&batch(Vec::new(), 0)).unwrap();
    let output = preview.frame().unwrap();
    assert_eq!(output.pixels.len(), 1_920 * 1_080);
    assert!(preview.retained_bytes() + output.retained_bytes() <= MAX_PREVIEW_MEMORY_BYTES);
    let rgba_bytes = 1_920 * 1_080 * 4;
    assert!(preview.retained_bytes() + rgba_bytes <= MAX_PREVIEW_MEMORY_BYTES);
    eprintln!(
        "NATIVE_PREVIEW_FULL_HD width=1920 height=1080 retained_bytes={} frame_bytes={} rgba_bytes={} limit_bytes={}",
        preview.retained_bytes(),
        output.retained_bytes(),
        rgba_bytes,
        MAX_PREVIEW_MEMORY_BYTES
    );
}

#[test]
fn memory_limit_downscales_full_resolution_without_losing_aspect() {
    let limit = 8 * 1024 * 1024;
    let config = PreviewConfig {
        resolution: PreviewResolution::Sensor,
        accumulator: PreviewAccumulator::Cpu,
        memory_limit_bytes: limit,
    };
    let mut preview = NativePreview::new_with_config(3_840, 2_160, 10, config).unwrap();
    let (width, height) = preview.dimensions();
    assert!(width < 3_840 && height < 2_160);
    let aspect = f64::from(width) / f64::from(height);
    assert!((aspect - 16.0 / 9.0).abs() < 0.02);
    preview.update(&batch(Vec::new(), 0)).unwrap();
    let output = preview.frame().unwrap();
    assert!(preview.retained_bytes() + output.retained_bytes() <= limit);
    assert!(preview.retained_bytes() <= limit);
    preview
        .update(&batch(
            vec![event(1, 0, 0, true), event(2, 3_839, 2_159, false)],
            2,
        ))
        .unwrap();
    let corners = preview.frame().unwrap();
    assert_eq!(corners.pixels[0], 1);
    assert_eq!(corners.pixels[corners.pixels.len() - 1], 2);
    assert!(preview.retained_bytes() + corners.retained_bytes() <= limit);
}

#[test]
fn tiny_memory_limit_rejects_even_the_smallest_preview() {
    let config = PreviewConfig {
        resolution: PreviewResolution::Sensor,
        accumulator: PreviewAccumulator::Cpu,
        memory_limit_bytes: 1024,
    };
    assert!(NativePreview::new_with_config(1_280, 720, 10, config).is_err());
    let too_large = PreviewConfig {
        memory_limit_bytes: MAX_PREVIEW_MEMORY_BYTES + 1,
        ..PreviewConfig::full_resolution(PreviewAccumulator::Cpu)
    };
    assert!(NativePreview::new_with_config(1_280, 720, 10, too_large).is_err());
    let zero_edge = PreviewConfig {
        resolution: PreviewResolution::LongestEdge(0),
        ..PreviewConfig::full_resolution(PreviewAccumulator::Cpu)
    };
    assert!(NativePreview::new_with_config(1_280, 720, 10, zero_edge).is_err());
}

#[test]
fn latest_slot_replaces_latest_tracks_capacity_and_rejects_after_close() {
    let slot = LatestSlot::new();
    let first = frame(1, vec![1, 2, 3]);
    assert!(slot.publish(first).unwrap().is_none());
    let second = frame(2, vec![4, 5, 6, 7]);
    let second_bytes = second.retained_bytes();
    assert_eq!(slot.publish(second).unwrap().unwrap().sequence, 1);
    let counters = slot.counters();
    assert_eq!(counters.publications, 2);
    assert_eq!(counters.replacements, 1);
    assert_eq!(counters.pending_items, 1);
    assert_eq!(counters.pending_bytes, second_bytes);
    assert_eq!(slot.wait_take().unwrap().sequence, 2);
    assert_eq!(slot.counters().pending_bytes, 0);
    slot.close();
    let rejected = slot.publish(frame(3, vec![8])).unwrap_err();
    assert_eq!(rejected.sequence, 3);
    assert!(slot.counters().closed);
}

#[test]
fn latest_slot_shares_the_original_arc_batch_and_accounts_backing_capacity() {
    let mut events = Vec::with_capacity(16);
    events.push(event(3, 1, 1, true));
    let shared = Arc::new(batch(events, 3));
    let original_address = Arc::as_ptr(&shared);
    let expected_bytes = shared.retained_bytes();
    let slot = LatestSlot::new();
    slot.publish(Arc::clone(&shared)).unwrap();
    assert_eq!(Arc::strong_count(&shared), 2);
    assert_eq!(slot.counters().pending_bytes, expected_bytes);
    let taken = slot.take().unwrap();
    assert!(Arc::ptr_eq(&shared, &taken));
    assert_eq!(Arc::as_ptr(&taken), original_address);
    assert_eq!(slot.counters().pending_bytes, 0);
}

#[test]
fn publish_before_wait_is_sticky_and_barrier_race_delivers_one_item() {
    let slot = LatestSlot::new();
    slot.publish(frame(1, vec![1])).unwrap();
    assert_eq!(slot.wait_take().unwrap().sequence, 1);

    let slot = Arc::new(LatestSlot::<NativePreviewFrame>::new());
    let barrier = Arc::new(Barrier::new(2));
    let waiter_slot = Arc::clone(&slot);
    let waiter_barrier = Arc::clone(&barrier);
    let waiter = thread::spawn(move || {
        waiter_barrier.wait();
        waiter_slot.wait_take().unwrap().sequence
    });
    barrier.wait();
    slot.publish(frame(2, vec![2])).unwrap();
    assert_eq!(waiter.join().unwrap(), 2);
    assert_eq!(slot.counters().takes, 1);
}

#[test]
fn close_wakes_a_consumer_waiting_on_the_sticky_predicate() {
    let slot = Arc::new(LatestSlot::<NativePreviewFrame>::new());
    let waiter_slot = Arc::clone(&slot);
    let barrier = Arc::new(Barrier::new(2));
    let waiter_barrier = Arc::clone(&barrier);
    let waiter = thread::spawn(move || {
        waiter_barrier.wait();
        waiter_slot.wait_take()
    });
    barrier.wait();
    slot.wait_until_consumer_waiting();
    slot.close();
    assert!(waiter.join().unwrap().is_none());
    assert!(slot.counters().closed);
    assert_eq!(slot.counters().waiting_consumers, 0);
}

#[test]
fn metal_accumulation_matches_cpu_for_empty_and_mixed_polarity_batches() {
    let mut cpu = preview_with(PreviewAccumulator::Cpu, 8, 4, 10);
    let mut metal = preview_with(PreviewAccumulator::Metal, 8, 4, 10);
    assert_metal_active(&metal);
    assert_accumulators_match(&mut cpu, &mut metal, Vec::new(), 0);
    let mixed = vec![
        event(100, 0, 0, true),
        event(100, 0, 0, true),
        event(100, 0, 0, false),
        event(400, 7, 3, false),
        event(500, 7, 3, true),
        event(800, 3, 2, true),
    ];
    assert_accumulators_match(&mut cpu, &mut metal, mixed, 800);
    assert_accumulators_match(&mut cpu, &mut metal, Vec::new(), 1_500);
    let later = vec![
        event(1_600, 0, 0, false),
        event(1_600, 0, 0, false),
        event(1_700, 7, 3, true),
    ];
    assert_accumulators_match(&mut cpu, &mut metal, later, 1_700);
}

#[test]
fn metal_accumulation_matches_cpu_at_full_1280x720_resolution() {
    let mut cpu = full_preview_with(PreviewAccumulator::Cpu, 1_280, 720, 10);
    let mut metal = full_preview_with(PreviewAccumulator::Metal, 1_280, 720, 10);
    assert_metal_active(&metal);
    let events = (0..60_000_u64)
        .map(|index| {
            event(
                index / 20,
                ((index * 7_919) % 1_280) as u16,
                ((index * 104_729) % 720) as u16,
                index % 3 == 0,
            )
        })
        .collect::<Vec<_>>();
    let sensor_clock_us = events.last().unwrap().t_us;
    assert_accumulators_match(&mut cpu, &mut metal, events, sensor_clock_us);
    assert!(metal.gpu_retained_bytes() <= MAX_PREVIEW_MEMORY_BYTES);
    assert!(metal.retained_bytes() + metal.gpu_retained_bytes() <= MAX_PREVIEW_MEMORY_BYTES);
}

#[test]
fn metal_full_resolution_preview_accounts_gpu_and_cpu_memory() {
    let mut preview = full_preview_with(PreviewAccumulator::Metal, 1_280, 720, 10);
    assert_metal_active(&preview);
    preview
        .update(&batch(
            vec![event(0, 0, 0, true), event(1, 1_279, 719, false)],
            1,
        ))
        .unwrap();
    let output = preview.frame().unwrap();
    assert!(preview.gpu_retained_bytes() > 0);
    assert!(preview.gpu_retained_bytes() <= MAX_PREVIEW_MEMORY_BYTES);
    assert!(
        preview.retained_bytes() + preview.gpu_retained_bytes() + output.retained_bytes()
            <= MAX_PREVIEW_MEMORY_BYTES
    );
    eprintln!(
        "NATIVE_PREVIEW_METAL_MEMORY width=1280 height=720 cpu_bytes={} gpu_bytes={} frame_bytes={} limit_bytes={}",
        preview.retained_bytes(),
        preview.gpu_retained_bytes(),
        output.retained_bytes(),
        MAX_PREVIEW_MEMORY_BYTES
    );
}

#[test]
fn metal_accumulation_matches_cpu_at_the_uint64_timestamp_boundary() {
    let mut cpu = preview_with(PreviewAccumulator::Cpu, 2, 1, 10);
    let mut metal = preview_with(PreviewAccumulator::Metal, 2, 1, 10);
    assert_metal_active(&metal);
    assert_accumulators_match(
        &mut cpu,
        &mut metal,
        vec![
            event(u64::MAX - 1, 0, 0, true),
            event(u64::MAX, 1, 0, false),
        ],
        u64::MAX,
    );
}

#[test]
fn metal_accumulation_matches_cpu_across_bucket_and_ring_advances() {
    let mut cpu = preview_with(PreviewAccumulator::Cpu, 4, 4, 10);
    let mut metal = preview_with(PreviewAccumulator::Metal, 4, 4, 10);
    assert_metal_active(&metal);
    assert_accumulators_match(&mut cpu, &mut metal, vec![event(999, 0, 0, true)], 999);
    assert_accumulators_match(&mut cpu, &mut metal, vec![event(1_000, 0, 0, false)], 1_000);
    assert_accumulators_match(
        &mut cpu,
        &mut metal,
        vec![
            event(4_999, 1, 1, true),
            event(5_000, 1, 1, false),
            event(5_001, 2, 2, true),
        ],
        5_001,
    );
    assert_accumulators_match(&mut cpu, &mut metal, Vec::new(), 10_000);
    assert_accumulators_match(
        &mut cpu,
        &mut metal,
        vec![event(10_500, 3, 3, false)],
        11_000,
    );
    assert_accumulators_match(
        &mut cpu,
        &mut metal,
        vec![event(15_999, 0, 0, true)],
        25_000,
    );
    assert_accumulators_match(&mut cpu, &mut metal, Vec::new(), 35_000);
}

#[test]
fn metal_accumulation_matches_cpu_when_accumulation_window_changes() {
    let mut cpu = preview_with(PreviewAccumulator::Cpu, 6, 4, 10);
    let mut metal = preview_with(PreviewAccumulator::Metal, 6, 4, 10);
    assert_metal_active(&metal);
    assert_accumulators_match(
        &mut cpu,
        &mut metal,
        vec![event(500, 1, 1, true), event(900, 2, 2, false)],
        900,
    );
    cpu.set_accumulation_ms(20).unwrap();
    metal.set_accumulation_ms(20).unwrap();
    assert_accumulators_match(&mut cpu, &mut metal, vec![event(1_000, 1, 1, true)], 1_000);
    assert_accumulators_match(
        &mut cpu,
        &mut metal,
        vec![event(15_000, 2, 2, true)],
        15_000,
    );
    cpu.set_accumulation_ms(1).unwrap();
    metal.set_accumulation_ms(1).unwrap();
    assert_accumulators_match(
        &mut cpu,
        &mut metal,
        vec![event(15_500, 0, 0, false)],
        15_500,
    );
    cpu.set_accumulation_ms(10).unwrap();
    metal.set_accumulation_ms(10).unwrap();
    assert_accumulators_match(&mut cpu, &mut metal, Vec::new(), 16_000);
    cpu.reset().unwrap();
    metal.reset().unwrap();
    assert!(cpu.frame().is_err());
    assert!(metal.frame().is_err());
    assert_accumulators_match(&mut cpu, &mut metal, vec![event(1, 0, 0, false)], 1);
}

#[test]
fn metal_update_failure_transitions_backend_to_failed_without_committing_model() {
    use crate::model::{AccumulationWindow, BucketAdvance, PreparedBatch};

    let mut preview = preview_with(PreviewAccumulator::Metal, 4, 4, 10);
    assert_metal_active(&preview);
    let input = batch(vec![event(100, 1, 1, true)], 100);
    let prepared = PreparedBatch {
        window: AccumulationWindow {
            bucket_us: 1_000,
            bucket_count: 10,
            window_start_us: 0,
        },
        advance: BucketAdvance {
            clear_count: 11,
            clear_all: false,
            clear_start_slot: 0,
        },
        next_last_bucket: 0,
        last_event_t_us: Some(100),
        sensor_clock_us: 100,
        received_at: input.received_at,
        event_count: 1,
    };
    let expected = PreviewError::Metal(MetalError::ParametersOutOfRange);
    let result = {
        let NativePreview { model, backend } = &mut preview;
        backend.update(model, &prepared, &input)
    };
    assert_eq!(result, Err(expected.clone()));
    assert_eq!(
        preview.accumulator_state(),
        PreviewAccumulatorState::Failed(expected.clone())
    );
    assert_eq!(preview.stats().batches_processed, 0);
    assert_eq!(preview.stats().sensor_clock_us, None);
    assert_eq!(preview.update(&input), Err(expected));
    assert_eq!(preview.stats().batches_processed, 0);
    assert_eq!(preview.stats().sensor_clock_us, None);
}

#[test]
fn metal_accumulation_matches_cpu_for_sensor_coordinate_downscaling() {
    let mut cpu = preview_with(PreviewAccumulator::Cpu, 1_281, 721, 10);
    let mut metal = preview_with(PreviewAccumulator::Metal, 1_281, 721, 10);
    assert_metal_active(&metal);
    for split in 0..3_u64 {
        let events = (0..50_000_u64)
            .map(|index| {
                let absolute = split * 50_000 + index;
                event(
                    absolute / 40,
                    ((absolute * 7_919) % 1_281) as u16,
                    ((absolute * 104_729) % 721) as u16,
                    absolute % 3 == 0,
                )
            })
            .collect::<Vec<_>>();
        let sensor_clock_us = events.last().unwrap().t_us;
        assert_accumulators_match(&mut cpu, &mut metal, events, sensor_clock_us);
    }
    assert_accumulators_match(
        &mut cpu,
        &mut metal,
        vec![event(4_000, 0, 0, true), event(4_001, 1_280, 720, false)],
        4_001,
    );
    assert_accumulators_match(&mut cpu, &mut metal, Vec::new(), 20_000);
}

#[test]
fn reusable_frame_buffer_preserves_sequence_pixels_and_allocation() {
    let mut preview = full_preview_with(PreviewAccumulator::Cpu, 1_280, 720, 10);
    let mut buffer = PreviewFrameBuffer::default();
    preview
        .update(&batch(
            vec![
                event(5, 0, 0, true),
                event(6, 1_279, 719, false),
                event(7, 640, 360, true),
            ],
            7,
        ))
        .unwrap();
    let (first_pointer, first_capacity, first_retained, first_pixel_bytes) = {
        let first = preview.render_into(&mut buffer).unwrap();
        assert_eq!(first.sequence, 1);
        assert_eq!(first.pixels.len(), 1_280 * 720);
        assert_eq!(first.pixels[0], 1);
        assert_eq!(first.pixels[719 * 1_280 + 1_279], 2);
        assert_eq!(first.pixels[360 * 1_280 + 640], 1);
        (
            first.pixels.as_ptr(),
            first.pixels.capacity(),
            first.retained_bytes(),
            preview.stats().frame_pixel_bytes_built,
        )
    };
    assert_eq!(buffer.retained_bytes(), first_retained);

    preview
        .update(&batch(vec![event(20_000, 0, 0, false)], 20_000))
        .unwrap();
    {
        let second = preview.render_into(&mut buffer).unwrap();
        assert_eq!(second.sequence, 2);
        assert_eq!(second.pixels.as_ptr(), first_pointer);
        assert_eq!(second.pixels.capacity(), first_capacity);
        assert_eq!(second.pixels[0], 2);
        assert_eq!(second.pixels[719 * 1_280 + 1_279], 0);
        assert_eq!(second.pixels[360 * 1_280 + 640], 0);
        assert_eq!(second.sensor_clock_us, 20_000);
    }
    assert_eq!(
        preview.stats().frame_pixel_bytes_built,
        first_pixel_bytes + (1_280 * 720) as u64
    );
    assert!(preview.retained_bytes() + buffer.retained_bytes() <= MAX_PREVIEW_MEMORY_BYTES);

    preview.reset().unwrap();
    assert!(matches!(
        preview.render_into(&mut buffer),
        Err(PreviewError::NoBatch)
    ));
    assert_eq!(buffer.frame().sequence, 2);
    preview
        .update(&batch(vec![event(40_000, 0, 0, true)], 40_000))
        .unwrap();
    {
        let third = preview.render_into(&mut buffer).unwrap();
        assert_eq!(third.sequence, 3);
        assert_eq!(third.pixels.as_ptr(), first_pointer);
        assert_eq!(third.pixels.capacity(), first_capacity);
        assert_eq!(third.pixels[0], 1);
    }
}

#[test]
fn reusable_frame_buffer_matches_one_shot_frames_for_cpu_and_metal() {
    for accumulator in [PreviewAccumulator::Cpu, PreviewAccumulator::Metal] {
        let mut one_shot = full_preview_with(accumulator, 32, 18, 10);
        let mut reused = full_preview_with(accumulator, 32, 18, 10);
        let mut buffer = PreviewFrameBuffer::new();
        if accumulator == PreviewAccumulator::Metal {
            assert_metal_active(&reused);
        }
        for round in 0..4_u64 {
            let input = batch(
                vec![
                    event(round * 2_000 + 10, (round * 7) as u16 % 32, 3, true),
                    event(round * 2_000 + 20, 31 - (round * 5) as u16 % 32, 17, false),
                ],
                round * 2_000 + 20,
            );
            one_shot.update(&input).unwrap();
            reused.update(&input).unwrap();
            let expected = one_shot.frame().unwrap();
            {
                let actual = reused.render_into(&mut buffer).unwrap();
                assert_eq!(actual.sequence, expected.sequence);
                assert_eq!(actual.width, expected.width);
                assert_eq!(actual.height, expected.height);
                assert_eq!(actual.sensor_width, expected.sensor_width);
                assert_eq!(actual.sensor_height, expected.sensor_height);
                assert_eq!(actual.sensor_clock_us, expected.sensor_clock_us);
                assert_eq!(actual.received_at, expected.received_at);
                assert_eq!(actual.pixels, expected.pixels);
            }
        }
        assert_eq!(reused.stats().frames_built, one_shot.stats().frames_built);
        assert_eq!(
            reused.stats().frame_pixel_bytes_built,
            one_shot.stats().frame_pixel_bytes_built
        );
    }
}

#[test]
fn reusable_frame_buffer_enforces_memory_bound_and_rejects_oversized_buffer() {
    let config = PreviewConfig {
        resolution: PreviewResolution::Sensor,
        accumulator: PreviewAccumulator::Cpu,
        memory_limit_bytes: 16 * 1024,
    };
    let mut preview = NativePreview::new_with_config(4, 4, 10, config).unwrap();
    preview.update(&batch(Vec::new(), 0)).unwrap();
    let mut oversized = PreviewFrameBuffer::with_pixels_for_test(Vec::with_capacity(32 * 1024));
    assert!(matches!(
        preview.render_into(&mut oversized),
        Err(PreviewError::FrameMemoryExceeded)
    ));
    assert_eq!(preview.stats().frames_built, 0);
    assert_eq!(preview.stats().frame_pixel_bytes_built, 0);
    assert_eq!(oversized.frame().sequence, 0);
    assert!(oversized.frame().pixels.is_empty());

    let mut bounded = PreviewFrameBuffer::new();
    {
        let frame = preview.render_into(&mut bounded).unwrap();
        assert_eq!(frame.sequence, 1);
    }
    assert_eq!(preview.stats().frames_built, 1);
    assert!(preview.retained_bytes() + bounded.retained_bytes() <= 16 * 1024);
}

#[test]
fn preview_errors_preserve_typed_sources_and_send_sync_static() {
    fn assert_send_sync_static<T: Send + Sync + 'static>() {}
    assert_send_sync_static::<PreviewError>();
    assert_send_sync_static::<MetalError>();

    let contract_failure =
        PreviewError::FrameContract(native_acquisition::PreviewFailure::FrameExceedsSensor);
    assert_eq!(
        std::error::Error::source(&contract_failure)
            .and_then(|source| source.downcast_ref::<native_acquisition::PreviewFailure>()),
        Some(&native_acquisition::PreviewFailure::FrameExceedsSensor)
    );
    let metal_failure = PreviewError::Metal(MetalError::ClearFailed);
    assert_eq!(
        std::error::Error::source(&metal_failure)
            .and_then(|source| source.downcast_ref::<MetalError>()),
        Some(&MetalError::ClearFailed)
    );

    let backend = native_acquisition::PreviewFailure::backend(
        native_acquisition::PreviewFailureKind::Update,
        PreviewError::SensorClockRegressed,
    );
    let wrapper = std::error::Error::source(&backend)
        .and_then(|source| source.downcast_ref::<native_acquisition::PreviewBackendError>())
        .expect("backend wrapper source");
    assert_eq!(
        wrapper.downcast_ref::<PreviewError>(),
        Some(&PreviewError::SensorClockRegressed)
    );
    assert_eq!(
        std::error::Error::source(wrapper)
            .and_then(|source| source.downcast_ref::<PreviewError>()),
        Some(&PreviewError::SensorClockRegressed)
    );

    let config = PreviewConfig {
        resolution: PreviewResolution::LongestEdge(WIRE_PREVIEW_MAX_EDGE),
        accumulator: PreviewAccumulator::Cpu,
        memory_limit_bytes: 0,
    };
    assert_eq!(
        NativePreview::new_with_config(2, 2, 10, config).err(),
        Some(PreviewError::MemoryLimitOutOfRange { limit_bytes: 0 })
    );
}

#[test]
fn reusable_frame_buffer_preserves_failed_backend_error_without_committing() {
    let mut preview = NativePreview::new(2, 2, 10).unwrap();
    let mut buffer = PreviewFrameBuffer::new();
    preview
        .update(&batch(vec![event(5, 1, 1, true)], 5))
        .unwrap();
    assert_eq!(preview.render_into(&mut buffer).unwrap().sequence, 1);
    let failure = PreviewError::Metal(MetalError::ClearFailed);
    preview.backend = crate::backend::PreviewBackend::Failed(failure.clone());
    assert!(matches!(
        preview.render_into(&mut buffer),
        Err(error) if error == failure
    ));
    assert!(matches!(preview.frame(), Err(error) if error == failure));
    assert_eq!(buffer.frame().sequence, 1);
    assert_eq!(preview.stats().frames_built, 1);
}

#[test]
fn gpu_buffer_budget_shortfall_selects_cpu_fallback() {
    let config = PreviewConfig {
        resolution: PreviewResolution::LongestEdge(WIRE_PREVIEW_MAX_EDGE),
        accumulator: PreviewAccumulator::Metal,
        memory_limit_bytes: 19 * 1024 * 1024,
    };
    let mut preview = NativePreview::new_with_config(1_280, 720, 10, config).unwrap();
    assert_eq!(preview.dimensions(), (640, 360));
    assert_eq!(preview.accumulator(), PreviewAccumulator::Cpu);
    assert_eq!(
        preview.accumulator_state(),
        PreviewAccumulatorState::CpuFallback(AccumulatorFallbackReason::MemoryBudget)
    );
    assert_eq!(preview.gpu_retained_bytes(), 0);
    assert!(preview.retained_bytes() <= 19 * 1024 * 1024);
    preview
        .update(&batch(vec![event(0, 1_279, 719, true)], 0))
        .unwrap();
    assert_eq!(preview.frame().unwrap().pixels[359 * 640 + 639], 1);
}
