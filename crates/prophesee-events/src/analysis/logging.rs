use rerun::{RecordingStream, Scalars, TextLog};

use super::config::{ANALYSIS_FLUSH_TIMEOUT, TIMELINE};

pub(super) fn status_text(
    rec: &RecordingStream,
    path: &str,
    time_us: i64,
    text: String,
) -> Result<(), String> {
    rec.set_time_sequence(TIMELINE, time_us);
    rec.log(path, &TextLog::new(text))
        .map_err(|error| format!("cannot log Rerun status {path}: {error}"))
}

pub(super) fn mark_incomplete_status(rec: &RecordingStream, text: String) -> Result<(), String> {
    status_text(rec, "analysis/integrity/status", 0, text)?;
    rec.flush_with_timeout(ANALYSIS_FLUSH_TIMEOUT)
        .map_err(|error| {
            format!(
                "incomplete analysis status did not flush within {} seconds: {error}",
                ANALYSIS_FLUSH_TIMEOUT.as_secs()
            )
        })
}

pub(super) fn log_scalar(
    rec: &RecordingStream,
    path: &str,
    time_us: i64,
    value: f64,
) -> Result<(), String> {
    rec.set_time_sequence(TIMELINE, time_us);
    rec.log(path, &Scalars::new([value]))
        .map_err(|error| format!("cannot log Rerun scalar {path}: {error}"))
}

pub(super) fn clear_scalar(rec: &RecordingStream, path: &str, time_us: i64) -> Result<(), String> {
    rec.set_time_sequence(TIMELINE, time_us);
    rec.log(path, &Scalars::clear_fields())
        .map_err(|error| format!("cannot clear Rerun scalar {path}: {error}"))
}

pub(super) fn relative_time(origin_us: u64, sensor_time_us: u64) -> Result<i64, String> {
    let relative = sensor_time_us
        .checked_sub(origin_us)
        .ok_or_else(|| "sensor timestamp precedes the exact recording origin".to_string())?;
    match i64::try_from(relative) {
        Ok(value) => Ok(value),
        Err(error) => Err(format!(
            "relative viewer time {relative} µs exceeds the pinned Rerun sequence range: {error}"
        )),
    }
}

pub(super) fn boundary_at_or_after(origin_us: u64, window_us: u64) -> Result<u64, String> {
    let remainder = origin_us % window_us;
    if remainder == 0 {
        Ok(origin_us)
    } else {
        origin_us
            .checked_add(window_us - remainder)
            .ok_or_else(|| "next analysis window exceeds uint64 sensor time".into())
    }
}

#[cfg(test)]
mod tests {
    use super::{boundary_at_or_after, relative_time};

    #[test]
    fn relative_times_and_window_boundaries_handle_exact_edges() {
        assert_eq!(relative_time(100, 100), Ok(0));
        assert_eq!(relative_time(100, 250), Ok(150));
        assert!(relative_time(100, 99).unwrap_err().contains("precedes"));
        assert_eq!(boundary_at_or_after(0, 10_000), Ok(0));
        assert_eq!(boundary_at_or_after(10, 10_000), Ok(10_000));
        assert!(boundary_at_or_after(u64::MAX, 10_000).is_err());
    }
}
