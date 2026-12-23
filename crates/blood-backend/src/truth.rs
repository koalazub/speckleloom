use std::time::Instant;

use native_preview::{
    MAX_PREVIEW_MEMORY_BYTES, NativePreview, NativePreviewFrame, PREVIEW_BACKGROUND_RGBA,
    PREVIEW_NEGATIVE_RGBA, PREVIEW_PALETTE, PREVIEW_POSITIVE_RGBA, PreviewAccumulator,
    PreviewAccumulatorState, PreviewConfig, PreviewResolution, preview_palette_rgba,
};
use native_stream_types::{NativeBatch, NativeEvent};

use crate::{
    error::{BloodError, BloodResult, ffi_status},
    frame::{cell_index, frame_pixel_count, rgba_byte_len, write_rgba_to_slice},
};

const TRUTH_WIDTH: u32 = 1_280;
const TRUTH_HEIGHT: u32 = 720;
const TRUTH_ACCUMULATION_MS: u32 = 10;
const TRUTH_CLOCK_US: u64 = 10_000;

const TRUTH_PIXELS: [(u32, u32, u8); 6] = [
    (0, 0, 1),
    (1_279, 0, 2),
    (0, 719, 2),
    (1_279, 719, 1),
    (1, 1, 1),
    (2, 2, 2),
];

const PALETTE_CHECKS: [(u32, u32, [u8; 4]); 8] = [
    (0, 0, PREVIEW_POSITIVE_RGBA),
    (1_279, 0, PREVIEW_NEGATIVE_RGBA),
    (0, 719, PREVIEW_NEGATIVE_RGBA),
    (1_279, 719, PREVIEW_POSITIVE_RGBA),
    (640, 360, PREVIEW_BACKGROUND_RGBA),
    (1, 1, PREVIEW_POSITIVE_RGBA),
    (2, 2, PREVIEW_NEGATIVE_RGBA),
    (3, 3, PREVIEW_BACKGROUND_RGBA),
];

fn truth_events() -> [NativeEvent; 12] {
    [
        NativeEvent {
            t_us: TRUTH_CLOCK_US,
            x: 0,
            y: 0,
            on: true,
        },
        NativeEvent {
            t_us: TRUTH_CLOCK_US,
            x: 1_279,
            y: 0,
            on: false,
        },
        NativeEvent {
            t_us: TRUTH_CLOCK_US,
            x: 0,
            y: 719,
            on: false,
        },
        NativeEvent {
            t_us: TRUTH_CLOCK_US,
            x: 1_279,
            y: 719,
            on: true,
        },
        NativeEvent {
            t_us: TRUTH_CLOCK_US,
            x: 640,
            y: 360,
            on: true,
        },
        NativeEvent {
            t_us: TRUTH_CLOCK_US,
            x: 640,
            y: 360,
            on: false,
        },
        NativeEvent {
            t_us: TRUTH_CLOCK_US,
            x: 1,
            y: 1,
            on: false,
        },
        NativeEvent {
            t_us: TRUTH_CLOCK_US,
            x: 1,
            y: 1,
            on: true,
        },
        NativeEvent {
            t_us: TRUTH_CLOCK_US,
            x: 1,
            y: 1,
            on: true,
        },
        NativeEvent {
            t_us: TRUTH_CLOCK_US,
            x: 2,
            y: 2,
            on: true,
        },
        NativeEvent {
            t_us: TRUTH_CLOCK_US,
            x: 2,
            y: 2,
            on: false,
        },
        NativeEvent {
            t_us: TRUTH_CLOCK_US,
            x: 2,
            y: 2,
            on: false,
        },
    ]
}

fn truth_config(accumulator: PreviewAccumulator) -> PreviewConfig {
    PreviewConfig {
        resolution: PreviewResolution::Sensor,
        accumulator,
        memory_limit_bytes: MAX_PREVIEW_MEMORY_BYTES,
    }
}

fn expected_truth_pixels() -> BloodResult<Vec<u8>> {
    let count = frame_pixel_count(TRUTH_WIDTH, TRUTH_HEIGHT)?;
    let mut pixels = Vec::new();
    if let Err(source) = pixels.try_reserve_exact(count) {
        return Err(BloodError::AllocationFailed { source });
    }
    pixels.resize(count, 0);
    for (x, y, value) in TRUTH_PIXELS {
        let index = cell_index(TRUTH_WIDTH, x, y)?;
        let Some(slot) = pixels.get_mut(index) else {
            return Err(BloodError::PixelIndexOutOfRange { index });
        };
        *slot = value;
    }
    Ok(pixels)
}

fn run_truth_preview(accumulator: PreviewAccumulator) -> BloodResult<NativePreviewFrame> {
    let mut preview = NativePreview::new_with_config(
        TRUTH_WIDTH,
        TRUTH_HEIGHT,
        TRUTH_ACCUMULATION_MS,
        truth_config(accumulator),
    )?;
    if accumulator == PreviewAccumulator::Metal {
        let state = preview.accumulator_state();
        if state != PreviewAccumulatorState::MetalActive {
            return Err(BloodError::MetalInactive { state });
        }
    }
    let fixture_events = truth_events();
    let mut events = Vec::new();
    if let Err(source) = events.try_reserve_exact(fixture_events.len()) {
        return Err(BloodError::AllocationFailed { source });
    }
    events.extend_from_slice(&fixture_events);
    let batch = NativeBatch {
        events,
        triggers: Vec::new(),
        sensor_clock_us: TRUTH_CLOCK_US,
        received_at: Instant::now(),
        health: None,
    };
    preview.update(&batch)?;
    let frame = preview.frame()?;
    if frame.width != TRUTH_WIDTH || frame.height != TRUTH_HEIGHT {
        return Err(BloodError::PreviewDimensionsMismatch {
            expected_width: TRUTH_WIDTH,
            expected_height: TRUTH_HEIGHT,
            actual_width: frame.width,
            actual_height: frame.height,
        });
    }
    let expected_count = frame_pixel_count(TRUTH_WIDTH, TRUTH_HEIGHT)?;
    if frame.pixels.len() != expected_count {
        return Err(BloodError::PreviewFrameSizeMismatch {
            expected: expected_count,
            actual: frame.pixels.len(),
        });
    }
    Ok(frame)
}

fn verify_truth_frame(frame: &NativePreviewFrame, expected: &[u8]) -> BloodResult<()> {
    if frame.pixels.len() != expected.len() {
        return Err(BloodError::TruthPixelCountMismatch {
            expected: expected.len(),
            actual: frame.pixels.len(),
        });
    }
    if frame.pixels.as_slice() != expected {
        return Err(BloodError::TruthPixelMismatch);
    }
    if PREVIEW_PALETTE
        != [
            PREVIEW_BACKGROUND_RGBA,
            PREVIEW_POSITIVE_RGBA,
            PREVIEW_NEGATIVE_RGBA,
        ]
    {
        return Err(BloodError::TruthPaletteMismatch);
    }
    for (x, y, expected_rgba) in PALETTE_CHECKS {
        let index = cell_index(TRUTH_WIDTH, x, y)?;
        let Some(code) = frame.pixels.get(index).copied() else {
            return Err(BloodError::PixelIndexOutOfRange { index });
        };
        if preview_palette_rgba(code) != expected_rgba {
            return Err(BloodError::TruthPaletteMismatch);
        }
    }
    Ok(())
}

fn truth_check_impl(use_metal: u32) -> BloodResult<()> {
    let accumulator = if use_metal == 0 {
        PreviewAccumulator::Cpu
    } else {
        PreviewAccumulator::Metal
    };
    let frame = run_truth_preview(accumulator)?;
    let expected = expected_truth_pixels()?;
    verify_truth_frame(&frame, &expected)
}

fn truth_frame_impl(
    width: u32,
    height: u32,
    out_rgba: *mut u8,
    out_rgba_len: usize,
) -> BloodResult<()> {
    if width != TRUTH_WIDTH || height != TRUTH_HEIGHT {
        return Err(BloodError::UnsupportedTruthDimensions { width, height });
    }
    if out_rgba.is_null() {
        return Err(BloodError::NullOutputBuffer);
    }
    let required = rgba_byte_len(width, height)?;
    if out_rgba_len < required {
        return Err(BloodError::OutputBufferTooSmall {
            required,
            available: out_rgba_len,
        });
    }
    let frame = run_truth_preview(PreviewAccumulator::Cpu)?;
    let expected = expected_truth_pixels()?;
    verify_truth_frame(&frame, &expected)?;
    let target = unsafe { std::slice::from_raw_parts_mut(out_rgba, required) };
    write_rgba_to_slice(&frame.pixels, target)
}

#[unsafe(no_mangle)]
#[allow(clippy::missing_safety_doc)]
pub unsafe extern "C" fn prophesee_blood_preview_truth_check(use_metal: u32) -> i32 {
    ffi_status(|| truth_check_impl(use_metal))
}

#[unsafe(no_mangle)]
#[allow(clippy::missing_safety_doc)]
pub unsafe extern "C" fn prophesee_blood_truth_frame(
    width: u32,
    height: u32,
    out_rgba: *mut u8,
    out_rgba_len: usize,
) -> i32 {
    ffi_status(|| truth_frame_impl(width, height, out_rgba, out_rgba_len))
}
