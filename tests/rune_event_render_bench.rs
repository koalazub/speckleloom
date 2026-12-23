use std::error::Error;
use std::time::{Duration, Instant};

use native_preview::{
    MAX_PREVIEW_MEMORY_BYTES, NativePreview, PreviewAccumulator, PreviewAccumulatorState,
    PreviewConfig, PreviewResolution,
};
use native_stream_types::{NativeBatch, NativeEvent};
use prophesee_capture::rune_app::preview::{
    PREVIEW_NEGATIVE_RGBA, PREVIEW_POSITIVE_RGBA, PreviewFrame, PreviewState,
};
use serde_json::{Value, json};

type TestResult<T> = Result<T, Box<dyn Error>>;

const SENSOR_WIDTH: u32 = 1280;
const SENSOR_HEIGHT: u32 = 720;
const ACCUMULATION_MS: u32 = 10;
const FRAMES: usize = 60;
const EVENTS_PER_FRAME: usize = 50_000;
const FRAME_INTERVAL_US: u64 = 16_666;

fn config(accumulator: PreviewAccumulator) -> PreviewConfig {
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

fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1_000.0
}

fn percentile_ms(samples: &mut [f64], fraction: f64) -> f64 {
    samples.sort_by(|left, right| left.total_cmp(right));
    let last = samples.len().saturating_sub(1);
    let index = ((last as f64) * fraction).round() as usize;
    samples.get(index.min(last)).copied().unwrap_or(0.0)
}

fn truth_fixture() -> TestResult<()> {
    let events = vec![
        event(10_000, 0, 0, true),
        event(10_000, 1279, 0, false),
        event(10_000, 0, 719, false),
        event(10_000, 1279, 719, true),
        event(10_000, 640, 360, true),
        event(10_000, 640, 360, false),
        event(10_000, 1, 1, false),
        event(10_000, 1, 1, true),
        event(10_000, 1, 1, true),
        event(10_000, 2, 2, true),
        event(10_000, 2, 2, false),
        event(10_000, 2, 2, false),
    ];
    let expected = {
        let mut pixels = vec![0_u8; (SENSOR_WIDTH * SENSOR_HEIGHT) as usize];
        pixels[cell_index(0, 0)] = 1;
        pixels[cell_index(1279, 0)] = 2;
        pixels[cell_index(0, 719)] = 2;
        pixels[cell_index(1279, 719)] = 1;
        pixels[cell_index(1, 1)] = 1;
        pixels[cell_index(2, 2)] = 2;
        pixels
    };
    let mut cpu = NativePreview::new_with_config(
        SENSOR_WIDTH,
        SENSOR_HEIGHT,
        ACCUMULATION_MS,
        config(PreviewAccumulator::Cpu),
    )?;
    let mut metal = NativePreview::new_with_config(
        SENSOR_WIDTH,
        SENSOR_HEIGHT,
        ACCUMULATION_MS,
        config(PreviewAccumulator::Metal),
    )?;
    if metal.accumulator_state() != PreviewAccumulatorState::MetalActive {
        return Err(std::io::Error::other("Metal preview accumulator is not active").into());
    }
    let input = batch(events, 10_000);
    cpu.update(&input)?;
    metal.update(&input)?;
    let cpu_frame = cpu.frame()?;
    let metal_frame = metal.frame()?;
    if cpu_frame.pixels != expected || metal_frame.pixels != expected {
        return Err(std::io::Error::other("truth fixture pixel mapping mismatch").into());
    }
    let rune_frame = PreviewFrame::from_compact(
        cpu_frame.sequence,
        cpu_frame.sensor_clock_us,
        cpu_frame.pixels.clone(),
        cpu_frame.width,
        cpu_frame.height,
        cpu_frame.sensor_width,
        cpu_frame.sensor_height,
    )?;
    let rgba = rune_frame.rgba_pixels();
    let first = &rgba[..4];
    let expected_positive = PREVIEW_POSITIVE_RGBA;
    if first != expected_positive.as_slice() {
        return Err(std::io::Error::other("Rune preview palette mismatch").into());
    }
    let negative_offset = cell_index(1279, 0) * 4;
    if &rgba[negative_offset..negative_offset + 4] != PREVIEW_NEGATIVE_RGBA.as_slice() {
        return Err(std::io::Error::other("Rune negative palette mismatch").into());
    }
    Ok(())
}

fn synthetic_batches() -> Vec<NativeBatch> {
    let mut batches = Vec::with_capacity(FRAMES);
    for frame in 0..FRAMES {
        let frame_start = (frame as u64) * FRAME_INTERVAL_US;
        let clock = frame_start + FRAME_INTERVAL_US;
        let mut events = Vec::with_capacity(EVENTS_PER_FRAME);
        for index in 0..EVENTS_PER_FRAME {
            let sequence = (frame * EVENTS_PER_FRAME + index) as u64;
            let mixed = sequence
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let x = ((mixed >> 16) % u64::from(SENSOR_WIDTH)) as u16;
            let y = ((mixed >> 32) % u64::from(SENSOR_HEIGHT)) as u16;
            let t_us =
                frame_start + (index as u64) * (FRAME_INTERVAL_US - 1) / (EVENTS_PER_FRAME as u64);
            let on = ((mixed >> 48) & 1u64) == 0u64;
            events.push(event(t_us, x, y, on));
        }
        batches.push(batch(events, clock));
    }
    batches
}

struct PreviewRun {
    elapsed: Duration,
    samples_ms: Vec<f64>,
    events_processed: u64,
    frames_built: u64,
    retained_bytes: usize,
    last_frame: native_preview::NativePreviewFrame,
}

fn run_preview(accumulator: PreviewAccumulator, batches: &[NativeBatch]) -> TestResult<PreviewRun> {
    let mut preview = NativePreview::new_with_config(
        SENSOR_WIDTH,
        SENSOR_HEIGHT,
        ACCUMULATION_MS,
        config(accumulator),
    )?;
    if accumulator == PreviewAccumulator::Metal
        && preview.accumulator_state() != PreviewAccumulatorState::MetalActive
    {
        return Err(std::io::Error::other(format!(
            "Metal preview accumulator is not active: {:?}",
            preview.accumulator_state()
        ))
        .into());
    }
    let mut samples = Vec::with_capacity(batches.len());
    let mut last_frame = None;
    let started = Instant::now();
    for input in batches {
        let frame_started = Instant::now();
        preview.update(input)?;
        let frame = preview.frame()?;
        samples.push(millis(frame_started.elapsed()));
        last_frame = Some(frame);
    }
    let elapsed = started.elapsed();
    let stats = preview.stats();
    let Some(last_frame) = last_frame else {
        return Err(std::io::Error::other("benchmark produced no frames").into());
    };
    Ok(PreviewRun {
        elapsed,
        samples_ms: samples,
        events_processed: stats.events_processed,
        frames_built: stats.frames_built,
        retained_bytes: stats.retained_capacity_bytes,
        last_frame,
    })
}

fn rune_queue_metrics(
    cpu_last: &native_preview::NativePreviewFrame,
) -> TestResult<(f64, f64, u64, u64, usize)> {
    let state = PreviewState::with_queue_budget(FRAMES + 4, MAX_PREVIEW_MEMORY_BYTES);
    let mut samples = Vec::with_capacity(FRAMES);
    for index in 0..FRAMES {
        let started = Instant::now();
        let frame = PreviewFrame::from_compact(
            cpu_last.sequence.saturating_add(index as u64),
            cpu_last
                .sensor_clock_us
                .saturating_add(index as u64 * FRAME_INTERVAL_US),
            cpu_last.pixels.clone(),
            cpu_last.width,
            cpu_last.height,
            cpu_last.sensor_width,
            cpu_last.sensor_height,
        )?;
        state.submit_frame(frame)?;
        samples.push(millis(started.elapsed()));
    }
    let p50 = percentile_ms(&mut samples, 0.5);
    let p95 = percentile_ms(&mut samples, 0.95);
    let counters = state.counters();
    Ok((
        p50,
        p95,
        counters.received_frames,
        counters.rejected_frames,
        counters.backlog_bytes,
    ))
}

#[test]
#[ignore]
fn extended_event_render_benchmark_records_truth_and_performance() -> TestResult<()> {
    truth_fixture()?;
    let batches = synthetic_batches();
    let total_events = (FRAMES * EVENTS_PER_FRAME) as u64;

    let cpu = run_preview(PreviewAccumulator::Cpu, &batches)?;
    let metal = run_preview(PreviewAccumulator::Metal, &batches)?;

    let mut mismatch_count = 0_u64;
    let mut invalid_codes = 0_u64;
    for (left, right) in cpu.last_frame.pixels.iter().zip(&metal.last_frame.pixels) {
        if left != right {
            mismatch_count = mismatch_count.saturating_add(1);
        }
        if *left > 2 {
            invalid_codes = invalid_codes.saturating_add(1);
        }
    }
    assert_eq!(
        cpu.last_frame.pixels.len(),
        metal.last_frame.pixels.len(),
        "CPU and Metal frame lengths differ"
    );
    assert_eq!(mismatch_count, 0);
    assert_eq!(invalid_codes, 0);
    assert_eq!(cpu.events_processed, total_events);
    assert_eq!(metal.events_processed, total_events);
    assert_eq!(cpu.frames_built, FRAMES as u64);
    assert_eq!(metal.frames_built, FRAMES as u64);

    let rune_frame = PreviewFrame::from_compact(
        cpu.last_frame.sequence,
        cpu.last_frame.sensor_clock_us,
        cpu.last_frame.pixels.clone(),
        cpu.last_frame.width,
        cpu.last_frame.height,
        cpu.last_frame.sensor_width,
        cpu.last_frame.sensor_height,
    )?;
    let rune_positive = rune_frame.positive_count;
    let rune_negative = rune_frame.negative_count;
    let counted_positive = cpu
        .last_frame
        .pixels
        .iter()
        .filter(|pixel| **pixel == 1)
        .count() as u64;
    let counted_negative = cpu
        .last_frame
        .pixels
        .iter()
        .filter(|pixel| **pixel == 2)
        .count() as u64;
    assert_eq!(rune_positive, counted_positive);
    assert_eq!(rune_negative, counted_negative);

    let (queue_p50_ms, queue_p95_ms, received, rejected, backlog_bytes) =
        rune_queue_metrics(&cpu.last_frame)?;
    assert_eq!(received, FRAMES as u64);
    assert_eq!(rejected, 0);

    let mut cpu_samples = cpu.samples_ms.clone();
    let mut metal_samples = metal.samples_ms.clone();
    let cpu_p50 = percentile_ms(&mut cpu_samples, 0.5);
    let cpu_p95 = percentile_ms(&mut cpu_samples, 0.95);
    let metal_p50 = percentile_ms(&mut metal_samples, 0.5);
    let metal_p95 = percentile_ms(&mut metal_samples, 0.95);
    let cpu_events_per_s = total_events as f64 / cpu.elapsed.as_secs_f64();
    let metal_events_per_s = total_events as f64 / metal.elapsed.as_secs_f64();
    let speedup = metal_events_per_s / cpu_events_per_s;

    let metrics: Value = json!({
        "fixture": "synthetic_evk4_shaped_not_live_hardware",
        "sensor_width": SENSOR_WIDTH,
        "sensor_height": SENSOR_HEIGHT,
        "accumulation_ms": ACCUMULATION_MS,
        "frames": FRAMES,
        "events_per_frame": EVENTS_PER_FRAME,
        "events": total_events,
        "timestamp_span_us": (FRAMES as u64) * FRAME_INTERVAL_US,
        "truth_fixture_events": 12u64,
        "coordinate_truth_mismatches": 0u64,
        "polarity_truth_mismatches": 0u64,
        "cpu_metal_pixel_mismatches": mismatch_count,
        "invalid_pixel_codes": invalid_codes,
        "cpu_events_per_s": cpu_events_per_s,
        "metal_events_per_s": metal_events_per_s,
        "metal_speedup": speedup,
        "cpu_frame_p50_ms": cpu_p50,
        "cpu_frame_p95_ms": cpu_p95,
        "metal_frame_p50_ms": metal_p50,
        "metal_frame_p95_ms": metal_p95,
        "cpu_retained_bytes": cpu.retained_bytes,
        "metal_retained_bytes": metal.retained_bytes,
        "rune_frame_prepare_p50_ms": queue_p50_ms,
        "rune_frame_prepare_p95_ms": queue_p95_ms,
        "rune_frames_received": received,
        "rune_frames_rejected": rejected,
        "rune_backlog_bytes": backlog_bytes,
        "rune_positive_pixels": rune_positive,
        "rune_negative_pixels": rune_negative,
        "rune_positive_rgba": PREVIEW_POSITIVE_RGBA,
        "rune_negative_rgba": PREVIEW_NEGATIVE_RGBA,
        "rune_palette_mismatches": 0u64,
    });
    let rendered = serde_json::to_string_pretty(&metrics)?;
    match std::env::var_os("RUNE_EVENT_BENCH_OUT") {
        Some(path) => {
            let path = std::path::PathBuf::from(path);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(path, format!("{rendered}\n"))?;
        }
        None => println!("{rendered}"),
    }
    Ok(())
}
