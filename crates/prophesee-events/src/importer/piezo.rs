use std::{num::TryFromIntError, time::Duration};

use native_replay::PiezoReplayTimeline;
use native_stream_types::PiezoSample;
use native_stream_types::clock::ClockAlignmentStatus;
use rerun::{RecordingStream, RecordingStreamError, Scalars, TextLog};

#[derive(Debug, thiserror::Error)]
pub(super) enum PiezoOfflineLogError {
    #[error("piezo device time {device_us} exceeds the pinned Rerun sequence range")]
    SequenceRange {
        device_us: u64,
        #[source]
        source: TryFromIntError,
    },
    #[error("Cannot log piezo voltage")]
    Voltage {
        #[source]
        source: RecordingStreamError,
    },
    #[error("Cannot log piezo onsets")]
    Onsets {
        #[source]
        source: RecordingStreamError,
    },
    #[error("Cannot log piezo clock alignment")]
    ClockAlignment {
        #[source]
        source: RecordingStreamError,
    },
    #[error("Cannot log piezo status")]
    Status {
        #[source]
        source: RecordingStreamError,
    },
}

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
    timeline: &PiezoReplayTimeline,
) -> Result<(), PiezoOfflineLogError> {
    let samples = timeline.samples.as_slice();
    for sample in samples {
        let sequence = i64::try_from(sample.device_us).map_err(|source| {
            PiezoOfflineLogError::SequenceRange {
                device_us: sample.device_us,
                source,
            }
        })?;
        rec.set_time_sequence("piezo_device_time_us", sequence);
        rec.set_time("piezo_device_time", Duration::from_micros(sample.device_us));
        let pin_mv = f32::from(sample.raw) / 65_535.0 * 3_300.0;
        rec.log("piezo/voltage_mv", &Scalars::new([pin_mv]))
            .map_err(|source| PiezoOfflineLogError::Voltage { source })?;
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
        .map_err(|source| PiezoOfflineLogError::Onsets { source })?;
    let anchors = timeline.clock_anchors();
    let alignment = anchors.alignment_status();
    let alignment_note = match alignment {
        ClockAlignmentStatus::CrossModal => format!(
            "explicit camera and piezo anchors share the host monotonic domain (camera_anchors={}, piezo_anchors={}, host_monotonic_ns={:?}..{:?}); piezo_device_time_us remains the authoritative device timeline and sensor-time conversion is bounded by anchor coverage",
            anchors.camera_count,
            anchors.piezo_count,
            anchors.host_monotonic_first_ns,
            anchors.host_monotonic_last_ns
        ),
        ClockAlignmentStatus::CameraOnly => format!(
            "camera-only anchors (camera_anchors={}), no piezo anchor; piezo_device_time_us is not aligned to sensor_time",
            anchors.camera_count
        ),
        ClockAlignmentStatus::PiezoOnly => format!(
            "piezo-only anchors (piezo_anchors={}), no camera anchor; piezo_device_time_us is not aligned to camera sensor_time",
            anchors.piezo_count
        ),
        ClockAlignmentStatus::Unanchored => {
            "unanchored: no /clock/anchors records; piezo_device_time_us is not aligned to sensor_time"
                .to_owned()
        }
    };
    rec.log_static(
        "piezo/clock_alignment",
        &TextLog::new(format!(
            "clock_alignment_status={} cross_modal_clock_alignment={} anchor_count={}. {alignment_note}. Anchor methods: camera_batch_receipt={} piezo_sample_pair={} raw_block_receipt={}. Host wall time range: {:?}..{:?} ns.",
            alignment.as_str(),
            alignment == ClockAlignmentStatus::CrossModal,
            anchors.count,
            anchors.camera_batch_receipt_count,
            anchors.piezo_sample_pair_count,
            anchors.raw_block_receipt_count,
            anchors.host_wall_first_ns,
            anchors.host_wall_last_ns,
        )),
    )
    .map_err(|source| PiezoOfflineLogError::ClockAlignment { source })?;
    rec.log_static(
        "piezo/status",
        &TextLog::new(format!(
            "{} piezo samples; device_us {}..{}; host_mono_ns {}..{}; clock_alignment_status={}; cross_modal_clock_alignment={}; timeline piezo_device_time_us is the piezo device clock. {alignment_note}. Pin voltage assumes a 3300 mV ADC reference with no divider applied. MCAP /piezo/samples remains authoritative.",
            samples.len(),
            samples.first().map_or(0, |sample| sample.device_us),
            samples.last().map_or(0, |sample| sample.device_us),
            samples.first().map_or(0, |sample| sample.host_mono_ns),
            samples.last().map_or(0, |sample| sample.host_mono_ns),
            alignment.as_str(),
            alignment == ClockAlignmentStatus::CrossModal,
        )),
    )
    .map_err(|source| PiezoOfflineLogError::Status { source })?;
    Ok(())
}
