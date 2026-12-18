use std::time::Duration;

use native_stream_types::PiezoSample;
use rerun::{RecordingStream, Scalars, TextLog};

pub(super) fn piezo_onset_device_us(samples: &[PiezoSample]) -> Vec<u64> {
    if samples.len() < 3 {
        return Vec::new();
    }
    let values: Vec<f64> = samples
        .iter()
        .map(|sample| f64::from(sample.raw) / 65_535.0 * 3_300.0)
        .collect();
    let median = |input: &[f64]| -> Option<f64> {
        let mut sorted = input.to_vec();
        sorted.sort_by(|left, right| left.total_cmp(right));
        let middle = sorted.len() / 2;
        if sorted.len().is_multiple_of(2) {
            let lower = *sorted.get(middle.checked_sub(1)?)?;
            let upper = *sorted.get(middle)?;
            Some((lower + upper) / 2.0)
        } else {
            sorted.get(middle).copied()
        }
    };
    let Some(center) = median(&values) else {
        return Vec::new();
    };
    let deviations: Vec<f64> = values.iter().map(|value| (value - center).abs()).collect();
    let Some(median_deviation) = median(&deviations) else {
        return Vec::new();
    };
    let threshold = 6.0 * 1.4826 * median_deviation;
    if threshold <= 0.0 {
        return Vec::new();
    }
    let rearm_threshold = 2.0 * 1.4826 * median_deviation;
    let first_us = samples.first().map_or(0, |sample| sample.device_us);
    let mut onsets = Vec::new();
    let mut run_start: Option<usize> = None;
    let mut armed = true;
    for (index, (sample, value)) in samples.iter().zip(values.iter().copied()).enumerate() {
        if sample.device_us.saturating_sub(first_us) < 200_000 {
            run_start = None;
            continue;
        }
        let deviation = (value - center).abs();
        if deviation > threshold {
            if armed {
                let start = *run_start.get_or_insert(index);
                if index - start + 1 >= 3 {
                    let Some(started) = samples.get(start) else {
                        return Vec::new();
                    };
                    onsets.push(started.device_us);
                    run_start = None;
                    armed = false;
                }
            }
        } else if deviation < rearm_threshold {
            armed = true;
            run_start = None;
        } else {
            run_start = None;
        }
    }
    onsets
}

pub(super) fn log_piezo_offline(
    rec: &RecordingStream,
    samples: &[PiezoSample],
) -> Result<(), String> {
    for sample in samples {
        let sequence = i64::try_from(sample.device_us).map_err(|error| {
            format!("piezo device time exceeds the pinned Rerun sequence range: {error}")
        })?;
        rec.set_time_sequence("piezo_device_time_us", sequence);
        rec.set_time("piezo_device_time", Duration::from_micros(sample.device_us));
        let pin_mv = f32::from(sample.raw) / 65_535.0 * 3_300.0;
        rec.log("piezo/voltage_mv", &Scalars::new([pin_mv]))
            .map_err(|error| format!("Cannot log piezo voltage: {error}"))?;
    }
    let onsets = piezo_onset_device_us(samples);
    let onset_text = if onsets.is_empty() {
        "No onset candidates (6 robust sigma, 3 consecutive samples, first 200 ms excluded)."
            .to_owned()
    } else {
        let shown: Vec<String> = onsets.iter().take(100).map(u64::to_string).collect();
        format!(
            "{} onset candidate(s) at piezo device_us: {}",
            onsets.len(),
            shown.join(", ")
        )
    };
    rec.log_static("piezo/onsets", &TextLog::new(onset_text))
        .map_err(|error| format!("Cannot log piezo onsets: {error}"))?;
    rec.log_static(
        "piezo/status",
        &TextLog::new(format!(
            "{} piezo samples; device_us {}..{}; host_mono_ns {}..{}; timeline piezo_device_time_us is the piezo device clock and is not aligned to sensor_time. Pin voltage assumes a 3300 mV ADC reference with no divider applied. MCAP /piezo/samples remains authoritative.",
            samples.len(),
            samples.first().map_or(0, |sample| sample.device_us),
            samples.last().map_or(0, |sample| sample.device_us),
            samples.first().map_or(0, |sample| sample.host_mono_ns),
            samples.last().map_or(0, |sample| sample.host_mono_ns),
        )),
    )
    .map_err(|error| format!("Cannot log piezo status: {error}"))?;
    Ok(())
}
