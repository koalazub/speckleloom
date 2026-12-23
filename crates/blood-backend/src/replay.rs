use std::path::Path;

use native_replay::{
    ReplayOptions,
    bench::{ReplayBenchOptions, run_replay_bench},
};

use crate::error::{BloodError, BloodResult, ffi_status};

fn replay_bench_impl(
    input_path: *const u8,
    input_len: usize,
    seek_samples: u64,
    output_path: *const u8,
    output_len: usize,
) -> BloodResult<()> {
    if input_path.is_null() {
        return Err(BloodError::NullInputPath);
    }
    if output_path.is_null() {
        return Err(BloodError::NullOutputPath);
    }
    if input_len == 0 {
        return Err(BloodError::EmptyInputPath);
    }
    if output_len == 0 {
        return Err(BloodError::EmptyOutputPath);
    }
    let input_bytes = unsafe { std::slice::from_raw_parts(input_path, input_len) };
    let input_text = match std::str::from_utf8(input_bytes) {
        Ok(text) => text,
        Err(source) => return Err(BloodError::InvalidInputPathUtf8 { source }),
    };
    let output_bytes = unsafe { std::slice::from_raw_parts(output_path, output_len) };
    let output_text = match std::str::from_utf8(output_bytes) {
        Ok(text) => text,
        Err(source) => return Err(BloodError::InvalidOutputPathUtf8 { source }),
    };
    let input = Path::new(input_text);
    if !input.exists() {
        return Err(BloodError::InputPathMissing);
    }
    let output = Path::new(output_text);
    let seek_samples = match usize::try_from(seek_samples) {
        Ok(value) => value,
        Err(source) => {
            return Err(BloodError::IntegerConversion {
                context: "replay seek samples",
                source,
            });
        }
    };
    let max_events_per_batch = ReplayOptions::default().max_events_per_batch;
    let options = ReplayBenchOptions {
        seek_samples,
        max_events_per_batch,
        wait_index: false,
        fixture: false,
    };
    let report = run_replay_bench(input, options)?;
    let json = report.to_json()?;
    if let Err(source) = std::fs::write(output, json.as_bytes()) {
        return Err(BloodError::ReplayOutput { source });
    }
    Ok(())
}

#[unsafe(no_mangle)]
#[allow(clippy::missing_safety_doc)]
pub unsafe extern "C" fn prophesee_blood_replay_bench(
    input_path: *const u8,
    input_len: usize,
    seek_samples: u64,
    output_path: *const u8,
    output_len: usize,
) -> i32 {
    ffi_status(|| replay_bench_impl(input_path, input_len, seek_samples, output_path, output_len))
}
