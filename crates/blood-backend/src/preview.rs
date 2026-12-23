use std::{
    collections::BTreeMap,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

use native_preview::{
    MAX_PREVIEW_MEMORY_BYTES, NativePreview, PreviewAccumulator, PreviewAccumulatorState,
    PreviewConfig, PreviewResolution,
};
use native_stream_types::{MAX_NATIVE_BATCH_EVENTS, NativeBatch, NativeEvent};

use crate::{
    error::{BloodError, BloodResult, ffi_i64, ffi_status, ffi_u64},
    frame::{frame_pixel_count, rgba_byte_len, write_rgba_to_slice},
};

struct PreviewSession {
    preview: NativePreview,
    width: u32,
    height: u32,
}

fn sessions() -> &'static Mutex<BTreeMap<u64, PreviewSession>> {
    static SESSIONS: OnceLock<Mutex<BTreeMap<u64, PreviewSession>>> = OnceLock::new();
    SESSIONS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

static NEXT_HANDLE: AtomicU64 = AtomicU64::new(1);

fn allocate_handle() -> BloodResult<u64> {
    match NEXT_HANDLE.fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
        current.checked_add(1)
    }) {
        Ok(handle) => Ok(handle),
        Err(_) => Err(BloodError::SessionHandleExhausted),
    }
}

fn lock_sessions() -> BloodResult<std::sync::MutexGuard<'static, BTreeMap<u64, PreviewSession>>> {
    match sessions().lock() {
        Ok(guard) => Ok(guard),
        Err(_) => Err(BloodError::SessionRegistryPoisoned),
    }
}

fn requested_accumulator(use_metal: u32) -> PreviewAccumulator {
    if use_metal == 0 {
        PreviewAccumulator::Cpu
    } else {
        PreviewAccumulator::Metal
    }
}

fn preview_config(accumulator: PreviewAccumulator) -> PreviewConfig {
    PreviewConfig {
        resolution: PreviewResolution::Sensor,
        accumulator,
        memory_limit_bytes: MAX_PREVIEW_MEMORY_BYTES,
    }
}

fn preview_open_impl(
    width: u32,
    height: u32,
    accumulation_ms: u32,
    use_metal: u32,
) -> BloodResult<u64> {
    let accumulator = requested_accumulator(use_metal);
    let preview = NativePreview::new_with_config(
        width,
        height,
        accumulation_ms,
        preview_config(accumulator),
    )?;
    if accumulator == PreviewAccumulator::Metal {
        let state = preview.accumulator_state();
        if state != PreviewAccumulatorState::MetalActive {
            return Err(BloodError::MetalInactive { state });
        }
    }
    let mut registry = lock_sessions()?;
    let handle = allocate_handle()?;
    let previous = registry.insert(
        handle,
        PreviewSession {
            preview,
            width,
            height,
        },
    );
    if previous.is_some() {
        return Err(BloodError::SessionHandleCollision { handle });
    }
    Ok(handle)
}

fn preview_close_impl(handle: u64) -> BloodResult<()> {
    let mut registry = lock_sessions()?;
    match registry.remove(&handle) {
        Some(_) => Ok(()),
        None => Err(BloodError::SessionNotFound { handle }),
    }
}

fn preview_step_synthetic_impl(
    handle: u64,
    frame_index: u64,
    events_per_frame: u64,
    frame_interval_us: u64,
    out_rgba: *mut u8,
    out_rgba_len: usize,
) -> BloodResult<i64> {
    if out_rgba.is_null() {
        return Err(BloodError::NullOutputBuffer);
    }
    if events_per_frame == 0 {
        return Err(BloodError::EventsPerFrameZero);
    }
    if frame_interval_us == 0 {
        return Err(BloodError::FrameIntervalZero);
    }
    let events_count = match usize::try_from(events_per_frame) {
        Ok(value) => value,
        Err(source) => {
            return Err(BloodError::IntegerConversion {
                context: "synthetic events per frame",
                source,
            });
        }
    };
    if events_count > MAX_NATIVE_BATCH_EVENTS {
        return Err(BloodError::EventsPerFrameExceedsBatchLimit);
    }
    let mut registry = lock_sessions()?;
    let session = match registry.get_mut(&handle) {
        Some(session) => session,
        None => return Err(BloodError::SessionNotFound { handle }),
    };
    let width = session.width;
    let height = session.height;
    let required = rgba_byte_len(width, height)?;
    if out_rgba_len < required {
        return Err(BloodError::OutputBufferTooSmall {
            required,
            available: out_rgba_len,
        });
    }
    let frame_start =
        frame_index
            .checked_mul(frame_interval_us)
            .ok_or(BloodError::ArithmeticOverflow {
                context: "synthetic frame start",
            })?;
    let sensor_clock_us =
        frame_start
            .checked_add(frame_interval_us)
            .ok_or(BloodError::ArithmeticOverflow {
                context: "synthetic frame clock",
            })?;
    let base_sequence =
        frame_index
            .checked_mul(events_per_frame)
            .ok_or(BloodError::ArithmeticOverflow {
                context: "synthetic event sequence base",
            })?;
    let interval_span = frame_interval_us - 1;
    let width_divisor = u64::from(width);
    let height_divisor = u64::from(height);
    let mut events = Vec::new();
    if let Err(source) = events.try_reserve_exact(events_count) {
        return Err(BloodError::AllocationFailed { source });
    }
    for index in 0..events_count {
        let index_value = match u64::try_from(index) {
            Ok(value) => value,
            Err(source) => {
                return Err(BloodError::IntegerConversion {
                    context: "synthetic event index",
                    source,
                });
            }
        };
        let sequence =
            base_sequence
                .checked_add(index_value)
                .ok_or(BloodError::ArithmeticOverflow {
                    context: "synthetic event sequence",
                })?;
        let mixed = sequence
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let x_value = (mixed >> 16) % width_divisor;
        let y_value = (mixed >> 32) % height_divisor;
        let x = match u16::try_from(x_value) {
            Ok(value) => value,
            Err(source) => {
                return Err(BloodError::IntegerConversion {
                    context: "synthetic event x",
                    source,
                });
            }
        };
        let y = match u16::try_from(y_value) {
            Ok(value) => value,
            Err(source) => {
                return Err(BloodError::IntegerConversion {
                    context: "synthetic event y",
                    source,
                });
            }
        };
        let offset_us = index_value
            .checked_mul(interval_span)
            .and_then(|product| product.checked_div(events_per_frame))
            .ok_or(BloodError::ArithmeticOverflow {
                context: "synthetic event timestamp offset",
            })?;
        let t_us = frame_start
            .checked_add(offset_us)
            .ok_or(BloodError::ArithmeticOverflow {
                context: "synthetic event timestamp",
            })?;
        let on = ((mixed >> 48) & 1_u64) == 0_u64;
        events.push(NativeEvent { t_us, x, y, on });
    }
    let batch = NativeBatch {
        events,
        triggers: Vec::new(),
        sensor_clock_us,
        received_at: Instant::now(),
        health: None,
    };
    session.preview.update(&batch)?;
    let frame = session.preview.frame()?;
    if frame.width != width || frame.height != height {
        return Err(BloodError::PreviewDimensionsMismatch {
            expected_width: width,
            expected_height: height,
            actual_width: frame.width,
            actual_height: frame.height,
        });
    }
    let expected_pixels = frame_pixel_count(width, height)?;
    if frame.pixels.len() != expected_pixels {
        return Err(BloodError::PreviewFrameSizeMismatch {
            expected: expected_pixels,
            actual: frame.pixels.len(),
        });
    }
    let target = unsafe { std::slice::from_raw_parts_mut(out_rgba, required) };
    write_rgba_to_slice(&frame.pixels, target)?;
    let sequence = match i64::try_from(frame.sequence) {
        Ok(value) => value,
        Err(source) => {
            return Err(BloodError::IntegerConversion {
                context: "preview frame sequence",
                source,
            });
        }
    };
    if sequence <= 0 {
        return Err(BloodError::ArithmeticOverflow {
            context: "preview frame sequence positivity",
        });
    }
    Ok(sequence)
}

fn preview_stats_impl(handle: u64, out: *mut u64, out_len: usize) -> BloodResult<()> {
    if out.is_null() {
        return Err(BloodError::NullOutputBuffer);
    }
    if out_len < 3 {
        return Err(BloodError::StatBufferTooSmall {
            required: 3,
            available: out_len,
        });
    }
    let statistics = {
        let registry = lock_sessions()?;
        let session = match registry.get(&handle) {
            Some(session) => session,
            None => return Err(BloodError::SessionNotFound { handle }),
        };
        session.preview.stats()
    };
    let retained_capacity_bytes = match u64::try_from(statistics.retained_capacity_bytes) {
        Ok(value) => value,
        Err(source) => {
            return Err(BloodError::IntegerConversion {
                context: "preview retained capacity bytes",
                source,
            });
        }
    };
    let values = [
        statistics.events_processed,
        statistics.frames_built,
        retained_capacity_bytes,
    ];
    let target = unsafe { std::slice::from_raw_parts_mut(out, 3) };
    target.copy_from_slice(&values);
    Ok(())
}

#[unsafe(no_mangle)]
#[allow(clippy::missing_safety_doc)]
pub unsafe extern "C" fn prophesee_blood_preview_open(
    width: u32,
    height: u32,
    accumulation_ms: u32,
    use_metal: u32,
) -> u64 {
    ffi_u64(|| preview_open_impl(width, height, accumulation_ms, use_metal))
}

#[unsafe(no_mangle)]
#[allow(clippy::missing_safety_doc)]
pub unsafe extern "C" fn prophesee_blood_preview_close(handle: u64) -> i32 {
    ffi_status(|| preview_close_impl(handle))
}

#[unsafe(no_mangle)]
#[allow(clippy::missing_safety_doc)]
pub unsafe extern "C" fn prophesee_blood_preview_step_synthetic(
    handle: u64,
    frame_index: u64,
    events_per_frame: u64,
    frame_interval_us: u64,
    out_rgba: *mut u8,
    out_rgba_len: usize,
) -> i64 {
    ffi_i64(|| {
        preview_step_synthetic_impl(
            handle,
            frame_index,
            events_per_frame,
            frame_interval_us,
            out_rgba,
            out_rgba_len,
        )
    })
}

#[unsafe(no_mangle)]
#[allow(clippy::missing_safety_doc)]
pub unsafe extern "C" fn prophesee_blood_preview_stats(
    handle: u64,
    out: *mut u64,
    out_len: usize,
) -> i32 {
    ffi_status(|| preview_stats_impl(handle, out, out_len))
}
