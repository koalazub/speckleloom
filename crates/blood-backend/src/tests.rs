use std::{
    error::Error,
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use native_preview::{PREVIEW_BACKGROUND_RGBA, PREVIEW_NEGATIVE_RGBA, PREVIEW_POSITIVE_RGBA};
use native_replay::fixture::{FixtureConfig, write_fixture};
use native_stream_types::MAX_NATIVE_BATCH_EVENTS;

use crate::{
    prophesee_blood_preview_close, prophesee_blood_preview_open, prophesee_blood_preview_stats,
    prophesee_blood_preview_step_synthetic, prophesee_blood_preview_truth_check,
    prophesee_blood_replay_bench, prophesee_blood_truth_frame,
};

type TestResult<T> = Result<T, Box<dyn Error>>;

const REPLAY_BENCH_FIELDS: [&str; 31] = [
    "source",
    "fixture",
    "source_bytes",
    "event_count",
    "trigger_count",
    "declared_event_count",
    "declared_trigger_count",
    "declared_message_count",
    "chunk_count",
    "index_bytes",
    "open_ms",
    "summary_load_ms",
    "open_chunks_decoded",
    "open_bytes_decompressed",
    "index_phase_at_first_batch",
    "index_wait_ms",
    "indexed_event_count",
    "indexed_trigger_count",
    "activity_bins",
    "first_batch_latency_ms",
    "batches",
    "sequential_elapsed_ms",
    "sequential_events_per_s",
    "seek_count",
    "seek_first_batch_p50_ms",
    "seek_first_batch_p95_ms",
    "peak_retained_bytes",
    "peak_reader_retained_bytes",
    "peak_batch_retained_bytes",
    "seek_strategy",
    "max_events_per_batch",
];

fn temp_path(label: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    std::env::temp_dir().join(format!(
        "blood-backend-{label}-{}-{nanos}-{counter}.mcap",
        std::process::id()
    ))
}

fn fixture_config(events: u64) -> FixtureConfig {
    FixtureConfig {
        events,
        events_per_message: 64,
        trigger_interval_us: 100_000,
        start_us: 0,
        width: 1_280,
        height: 720,
        chunk_size_bytes: 64 * 1024,
        indexed: true,
        message_indexes: true,
        device_attachment: None,
    }
}

#[test]
fn replay_bench_writes_all_fields_with_finite_values() -> TestResult<()> {
    let input_path = temp_path("replay-input");
    let output_path = temp_path("replay-output");
    write_fixture(&input_path, &fixture_config(256))?;
    let input = input_path.to_string_lossy().into_owned().into_bytes();
    let output = output_path.to_string_lossy().into_owned().into_bytes();
    let status = unsafe {
        prophesee_blood_replay_bench(
            input.as_ptr(),
            input.len(),
            3,
            output.as_ptr(),
            output.len(),
        )
    };
    let rendered = fs::read_to_string(&output_path)?;
    fs::remove_file(&input_path)?;
    fs::remove_file(&output_path)?;
    assert_eq!(status, 0);
    for field in REPLAY_BENCH_FIELDS {
        let marker = format!("\"{field}\":");
        assert!(rendered.contains(&marker), "missing replay field {field}");
    }
    assert!(rendered.contains("\"fixture\": false"));
    assert!(rendered.contains("\"event_count\": 256,"));
    assert!(rendered.contains("\"seek_count\": 3,"));
    assert!(rendered.contains("\"max_events_per_batch\": 65536"));
    assert!(rendered.ends_with("}\n"));
    let lowercase = rendered.to_ascii_lowercase();
    assert!(!lowercase.contains("nan"));
    assert!(!lowercase.contains("inf"));
    Ok(())
}

#[test]
fn replay_bench_rejects_invalid_inputs_without_creating_output() -> TestResult<()> {
    let missing = temp_path("missing-input")
        .to_string_lossy()
        .into_owned()
        .into_bytes();
    let output_path = temp_path("unused-output");
    let output = output_path.to_string_lossy().into_owned().into_bytes();
    let missing_status = unsafe {
        prophesee_blood_replay_bench(
            missing.as_ptr(),
            missing.len(),
            1,
            output.as_ptr(),
            output.len(),
        )
    };
    assert!(missing_status < 0);
    assert!(!output_path.exists());
    let null_input = unsafe {
        prophesee_blood_replay_bench(std::ptr::null(), 0, 1, output.as_ptr(), output.len())
    };
    assert!(null_input < 0);
    let null_output = unsafe {
        prophesee_blood_replay_bench(missing.as_ptr(), missing.len(), 1, std::ptr::null(), 0)
    };
    assert!(null_output < 0);
    let empty_input = unsafe {
        prophesee_blood_replay_bench(missing.as_ptr(), 0, 1, output.as_ptr(), output.len())
    };
    assert!(empty_input < 0);
    let empty_output = unsafe {
        prophesee_blood_replay_bench(missing.as_ptr(), missing.len(), 1, output.as_ptr(), 0)
    };
    assert!(empty_output < 0);
    let invalid_utf8 = [0xff_u8, 0xfe_u8];
    let invalid_status = unsafe {
        prophesee_blood_replay_bench(
            invalid_utf8.as_ptr(),
            invalid_utf8.len(),
            1,
            output.as_ptr(),
            output.len(),
        )
    };
    assert!(invalid_status < 0);
    assert!(!output_path.exists());
    Ok(())
}

#[test]
fn truth_check_accepts_cpu_and_metal_mapping() -> TestResult<()> {
    let cpu_status = unsafe { prophesee_blood_preview_truth_check(0) };
    assert_eq!(cpu_status, 0);
    let metal_status = unsafe { prophesee_blood_preview_truth_check(1) };
    assert_eq!(metal_status, 0);
    Ok(())
}

#[test]
fn truth_frame_writes_palette_mapped_pixels_and_rejects_invalid_arguments() -> TestResult<()> {
    let width = 1_280_u32;
    let height = 720_u32;
    let required = usize::try_from(width)?
        .checked_mul(usize::try_from(height)?)
        .and_then(|count| count.checked_mul(4))
        .ok_or_else(|| std::io::Error::other("truth frame size overflow"))?;
    let mut buffer = vec![0_u8; required];
    let status =
        unsafe { prophesee_blood_truth_frame(width, height, buffer.as_mut_ptr(), buffer.len()) };
    assert_eq!(status, 0);
    let pixel_at = |x: u32, y: u32| -> TestResult<[u8; 4]> {
        let x = usize::try_from(x)?;
        let index = usize::try_from(y)?
            .checked_mul(usize::try_from(width)?)
            .and_then(|row| row.checked_add(x))
            .ok_or_else(|| std::io::Error::other("truth pixel index overflow"))?;
        let offset = index
            .checked_mul(4)
            .ok_or_else(|| std::io::Error::other("truth pixel offset overflow"))?;
        let slice = buffer
            .get(offset..offset + 4)
            .ok_or_else(|| std::io::Error::other("truth pixel out of range"))?;
        let pixel: [u8; 4] = slice.try_into()?;
        Ok(pixel)
    };
    assert_eq!(pixel_at(0, 0)?, PREVIEW_POSITIVE_RGBA);
    assert_eq!(pixel_at(1_279, 0)?, PREVIEW_NEGATIVE_RGBA);
    assert_eq!(pixel_at(0, 719)?, PREVIEW_NEGATIVE_RGBA);
    assert_eq!(pixel_at(1_279, 719)?, PREVIEW_POSITIVE_RGBA);
    assert_eq!(pixel_at(640, 360)?, PREVIEW_BACKGROUND_RGBA);
    assert_eq!(pixel_at(1, 1)?, PREVIEW_POSITIVE_RGBA);
    assert_eq!(pixel_at(2, 2)?, PREVIEW_NEGATIVE_RGBA);
    assert_eq!(pixel_at(3, 3)?, PREVIEW_BACKGROUND_RGBA);
    let unsupported =
        unsafe { prophesee_blood_truth_frame(640, 360, buffer.as_mut_ptr(), buffer.len()) };
    assert!(unsupported < 0);
    let null_pointer =
        unsafe { prophesee_blood_truth_frame(width, height, std::ptr::null_mut(), required) };
    assert!(null_pointer < 0);
    let small_buffer =
        unsafe { prophesee_blood_truth_frame(width, height, buffer.as_mut_ptr(), required - 1) };
    assert!(small_buffer < 0);
    Ok(())
}

#[test]
fn preview_synthetic_step_tracks_palette_pixels_and_stats() -> TestResult<()> {
    let handle = unsafe { prophesee_blood_preview_open(64, 32, 10, 0) };
    assert_ne!(handle, 0);
    let mut stats = [0_u64; 3];
    let initial_status =
        unsafe { prophesee_blood_preview_stats(handle, stats.as_mut_ptr(), stats.len()) };
    assert_eq!(initial_status, 0);
    assert_eq!(stats.first().copied(), Some(0));
    assert_eq!(stats.get(1).copied(), Some(0));
    let initial_retained = stats
        .get(2)
        .copied()
        .ok_or_else(|| std::io::Error::other("missing retained bytes stat"))?;
    assert!(initial_retained > 0);
    let required = 64_usize * 32 * 4;
    let mut rgba = vec![0_u8; required];
    let first_sequence = unsafe {
        prophesee_blood_preview_step_synthetic(
            handle,
            0,
            128,
            16_666,
            rgba.as_mut_ptr(),
            rgba.len(),
        )
    };
    assert!(first_sequence > 0);
    for chunk in rgba.chunks_exact(4) {
        let pixel: [u8; 4] = chunk.try_into()?;
        assert!(
            pixel == PREVIEW_BACKGROUND_RGBA
                || pixel == PREVIEW_POSITIVE_RGBA
                || pixel == PREVIEW_NEGATIVE_RGBA
        );
    }
    let second_sequence = unsafe {
        prophesee_blood_preview_step_synthetic(
            handle,
            1,
            128,
            16_666,
            rgba.as_mut_ptr(),
            rgba.len(),
        )
    };
    assert!(second_sequence > first_sequence);
    let status = unsafe { prophesee_blood_preview_stats(handle, stats.as_mut_ptr(), 3) };
    assert_eq!(status, 0);
    assert_eq!(stats.first().copied(), Some(256));
    assert_eq!(stats.get(1).copied(), Some(2));
    let retained = stats
        .get(2)
        .copied()
        .ok_or_else(|| std::io::Error::other("missing retained bytes stat"))?;
    assert_eq!(retained, initial_retained);
    let too_small = unsafe {
        prophesee_blood_preview_step_synthetic(
            handle,
            2,
            128,
            16_666,
            rgba.as_mut_ptr(),
            rgba.len() - 1,
        )
    };
    assert!(too_small < 0);
    let status_after_error =
        unsafe { prophesee_blood_preview_stats(handle, stats.as_mut_ptr(), 3) };
    assert_eq!(status_after_error, 0);
    assert_eq!(stats.first().copied(), Some(256));
    assert_eq!(stats.get(1).copied(), Some(2));
    assert_eq!(unsafe { prophesee_blood_preview_close(handle) }, 0);
    assert!(unsafe { prophesee_blood_preview_close(handle) } < 0);
    Ok(())
}

#[test]
fn preview_metal_session_and_invalid_arguments_are_safe() -> TestResult<()> {
    assert_eq!(unsafe { prophesee_blood_preview_open(0, 32, 10, 0) }, 0);
    assert_eq!(unsafe { prophesee_blood_preview_open(64, 32, 0, 0) }, 0);
    assert!(unsafe { prophesee_blood_preview_close(0) } < 0);
    let mut stats = [0_u64; 3];
    assert!(unsafe { prophesee_blood_preview_stats(0, stats.as_mut_ptr(), 3) } < 0);
    let handle = unsafe { prophesee_blood_preview_open(64, 32, 10, 0) };
    assert_ne!(handle, 0);
    assert!(unsafe { prophesee_blood_preview_stats(handle, std::ptr::null_mut(), 3) } < 0);
    assert!(unsafe { prophesee_blood_preview_stats(handle, stats.as_mut_ptr(), 2) } < 0);
    let mut rgba = vec![0_u8; 64_usize * 32 * 4];
    let null_output = unsafe {
        prophesee_blood_preview_step_synthetic(
            handle,
            0,
            128,
            16_666,
            std::ptr::null_mut(),
            rgba.len(),
        )
    };
    assert!(null_output < 0);
    let zero_events = unsafe {
        prophesee_blood_preview_step_synthetic(handle, 0, 0, 16_666, rgba.as_mut_ptr(), rgba.len())
    };
    assert!(zero_events < 0);
    let zero_interval = unsafe {
        prophesee_blood_preview_step_synthetic(handle, 0, 128, 0, rgba.as_mut_ptr(), rgba.len())
    };
    assert!(zero_interval < 0);
    let too_many_events = u64::try_from(MAX_NATIVE_BATCH_EVENTS)?
        .checked_add(1)
        .ok_or_else(|| std::io::Error::other("batch limit overflow"))?;
    let oversize_batch = unsafe {
        prophesee_blood_preview_step_synthetic(
            handle,
            0,
            too_many_events,
            16_666,
            rgba.as_mut_ptr(),
            rgba.len(),
        )
    };
    assert!(oversize_batch < 0);
    let overflow_frame = unsafe {
        prophesee_blood_preview_step_synthetic(
            handle,
            u64::MAX,
            128,
            2,
            rgba.as_mut_ptr(),
            rgba.len(),
        )
    };
    assert!(overflow_frame < 0);
    let unknown_handle = unsafe {
        prophesee_blood_preview_step_synthetic(
            handle + 10_000,
            0,
            128,
            16_666,
            rgba.as_mut_ptr(),
            rgba.len(),
        )
    };
    assert!(unknown_handle < 0);
    let metal_handle = unsafe { prophesee_blood_preview_open(64, 32, 10, 1) };
    assert_ne!(metal_handle, 0);
    let metal_sequence = unsafe {
        prophesee_blood_preview_step_synthetic(
            metal_handle,
            0,
            128,
            16_666,
            rgba.as_mut_ptr(),
            rgba.len(),
        )
    };
    assert!(metal_sequence > 0);
    assert_eq!(unsafe { prophesee_blood_preview_close(metal_handle) }, 0);
    assert_eq!(unsafe { prophesee_blood_preview_close(handle) }, 0);
    Ok(())
}
