use std::error::Error;
use std::time::Instant;

use native_preview::{
    MAX_PREVIEW_MEMORY_BYTES, NativePreview, PreviewAccumulator, PreviewAccumulatorState,
    PreviewConfig, PreviewResolution,
};
use native_stream_types::{NativeBatch, NativeEvent};
use prophesee_capture::rune_app::preview::{
    PREVIEW_BACKGROUND_RGBA, PREVIEW_NEGATIVE_RGBA, PREVIEW_POSITIVE_RGBA,
    PREVIEW_RGBA_BYTES_PER_PIXEL, PreviewFrame,
};
use prophesee_capture::rune_app::state::AppState;

type TestResult<T> = Result<T, Box<dyn Error>>;

const SENSOR_WIDTH: u32 = 1280;
const SENSOR_HEIGHT: u32 = 720;
const ACCUMULATION_MS: u32 = 10;
const CLOCK_US: u64 = 10_000;

fn full_sensor_config(accumulator: PreviewAccumulator) -> PreviewConfig {
    PreviewConfig {
        resolution: PreviewResolution::Sensor,
        accumulator,
        memory_limit_bytes: MAX_PREVIEW_MEMORY_BYTES,
    }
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

fn event(t_us: u64, x: u16, y: u16, on: bool) -> NativeEvent {
    NativeEvent { t_us, x, y, on }
}

fn cell_index(x: u32, y: u32) -> usize {
    (y * SENSOR_WIDTH + x) as usize
}

fn fixture_events() -> Vec<NativeEvent> {
    vec![
        event(CLOCK_US, 0, 0, true),
        event(CLOCK_US, 1279, 0, false),
        event(CLOCK_US, 0, 719, false),
        event(CLOCK_US, 1279, 719, true),
        event(CLOCK_US, 640, 360, true),
        event(CLOCK_US, 640, 360, false),
        event(CLOCK_US, 1, 1, false),
        event(CLOCK_US, 1, 1, true),
        event(CLOCK_US, 1, 1, true),
        event(CLOCK_US, 2, 2, true),
        event(CLOCK_US, 2, 2, false),
        event(CLOCK_US, 2, 2, false),
    ]
}

fn expected_fixture_pixels() -> Vec<u8> {
    let mut expected = vec![0_u8; (SENSOR_WIDTH * SENSOR_HEIGHT) as usize];
    expected[cell_index(0, 0)] = 1;
    expected[cell_index(1279, 0)] = 2;
    expected[cell_index(0, 719)] = 2;
    expected[cell_index(1279, 719)] = 1;
    expected[cell_index(640, 360)] = 0;
    expected[cell_index(1, 1)] = 1;
    expected[cell_index(2, 2)] = 2;
    expected
}

fn preview_for(accumulator: PreviewAccumulator) -> Result<NativePreview, Box<dyn Error>> {
    let preview = NativePreview::new_with_config(
        SENSOR_WIDTH,
        SENSOR_HEIGHT,
        ACCUMULATION_MS,
        full_sensor_config(accumulator),
    )?;
    Ok(preview)
}

#[test]
fn evk4_events_preserve_coordinates_polarity_and_timestamps_through_rune_preview() -> TestResult<()>
{
    let events = fixture_events();
    let expected = expected_fixture_pixels();

    let mut cpu = preview_for(PreviewAccumulator::Cpu)?;
    let mut metal = preview_for(PreviewAccumulator::Metal)?;
    if metal.accumulator_state() != PreviewAccumulatorState::MetalActive {
        return Err(std::io::Error::other(format!(
            "Metal preview accumulator is not active: {:?}",
            metal.accumulator_state()
        ))
        .into());
    }

    let input = batch(events, CLOCK_US);
    cpu.update(&input)?;
    metal.update(&input)?;
    let cpu_frame = cpu.frame()?;
    let metal_frame = metal.frame()?;
    assert_eq!(cpu_frame.sequence, 1);
    assert_eq!(metal_frame.sequence, 1);
    assert_eq!(cpu_frame.sensor_clock_us, CLOCK_US);
    assert_eq!(metal_frame.sensor_clock_us, CLOCK_US);
    assert_eq!(cpu_frame.width, SENSOR_WIDTH);
    assert_eq!(cpu_frame.height, SENSOR_HEIGHT);
    assert_eq!(metal_frame.width, SENSOR_WIDTH);
    assert_eq!(metal_frame.height, SENSOR_HEIGHT);
    assert_eq!(cpu_frame.sensor_width, SENSOR_WIDTH);
    assert_eq!(cpu_frame.sensor_height, SENSOR_HEIGHT);
    assert_eq!(
        cpu_frame.pixels.len(),
        (SENSOR_WIDTH * SENSOR_HEIGHT) as usize
    );
    assert_eq!(cpu_frame.pixels, expected);
    assert_eq!(metal_frame.pixels, cpu_frame.pixels);
    assert_eq!(cpu.stats().events_processed, 12);
    assert_eq!(metal.stats().events_processed, 12);
    assert_eq!(cpu.stats().batches_processed, 1);
    assert_eq!(metal.stats().batches_processed, 1);
    assert_eq!(cpu.stats().frames_built, 1);
    assert_eq!(metal.stats().frames_built, 1);

    let rune_frame = PreviewFrame::from_compact(
        cpu_frame.sequence,
        cpu_frame.sensor_clock_us,
        cpu_frame.pixels.clone(),
        cpu_frame.width,
        cpu_frame.height,
        cpu_frame.sensor_width,
        cpu_frame.sensor_height,
    )?;
    assert_eq!(rune_frame.sequence, 1);
    assert_eq!(rune_frame.sensor_clock_us, CLOCK_US);
    assert_eq!(rune_frame.width, SENSOR_WIDTH);
    assert_eq!(rune_frame.height, SENSOR_HEIGHT);
    assert_eq!(rune_frame.positive_count, 3);
    assert_eq!(rune_frame.negative_count, 3);

    let rgba = rune_frame.rgba_pixels();
    assert_eq!(
        rgba.len(),
        rune_frame.pixels.len() * PREVIEW_RGBA_BYTES_PER_PIXEL
    );
    let pixel_at = |x: u32, y: u32| {
        let offset = cell_index(x, y) * PREVIEW_RGBA_BYTES_PER_PIXEL;
        let bytes = &rgba[offset..offset + PREVIEW_RGBA_BYTES_PER_PIXEL];
        [bytes[0], bytes[1], bytes[2], bytes[3]]
    };
    assert_eq!(pixel_at(0, 0), PREVIEW_POSITIVE_RGBA);
    assert_eq!(pixel_at(1279, 0), PREVIEW_NEGATIVE_RGBA);
    assert_eq!(pixel_at(0, 719), PREVIEW_NEGATIVE_RGBA);
    assert_eq!(pixel_at(1279, 719), PREVIEW_POSITIVE_RGBA);
    assert_eq!(pixel_at(640, 360), PREVIEW_BACKGROUND_RGBA);
    assert_eq!(pixel_at(1, 1), PREVIEW_POSITIVE_RGBA);
    assert_eq!(pixel_at(2, 2), PREVIEW_NEGATIVE_RGBA);
    assert_eq!(pixel_at(3, 3), PREVIEW_BACKGROUND_RGBA);

    let state = AppState::default();
    let sequence = state.preview.submit_frame(rune_frame)?;
    assert_eq!(sequence, 1);
    let counters = state.preview.counters();
    assert_eq!(counters.received_frames, 1);
    assert_eq!(counters.rejected_frames, 0);
    assert_eq!(counters.backlog_frames, 1);
    assert_eq!(
        counters.backlog_bytes,
        (SENSOR_WIDTH * SENSOR_HEIGHT) as usize
    );
    assert!(state.preview.last_error().is_none());
    Ok(())
}

#[test]
fn evk4_preview_window_ages_out_old_polarity_on_the_sensor_clock() -> TestResult<()> {
    let mut cpu = preview_for(PreviewAccumulator::Cpu)?;
    let mut metal = preview_for(PreviewAccumulator::Metal)?;
    if metal.accumulator_state() != PreviewAccumulatorState::MetalActive {
        return Err(std::io::Error::other("Metal preview accumulator is not active").into());
    }
    cpu.update(&batch(vec![event(10, 5, 7, true)], 10))?;
    metal.update(&batch(vec![event(10, 5, 7, true)], 10))?;
    let early = cpu.frame()?;
    assert_eq!(early.pixels[cell_index(5, 7)], 1);
    assert_eq!(early.sensor_clock_us, 10);
    assert_eq!(metal.frame()?.pixels[cell_index(5, 7)], 1);

    let late = batch(Vec::new(), 100_010);
    cpu.update(&late)?;
    metal.update(&late)?;
    let expired_cpu = cpu.frame()?;
    let expired_metal = metal.frame()?;
    assert_eq!(expired_cpu.pixels[cell_index(5, 7)], 0);
    assert_eq!(expired_metal.pixels, expired_cpu.pixels);
    assert_eq!(expired_cpu.sensor_clock_us, 100_010);
    assert_eq!(expired_cpu.sequence, 2);
    assert_eq!(expired_metal.sequence, 2);
    Ok(())
}
