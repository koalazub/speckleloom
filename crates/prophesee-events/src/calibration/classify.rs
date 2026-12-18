use std::{cmp::Reverse, collections::BinaryHeap, time::Duration};

use native_stream_types::{HotPixelProfile, PixelMaskEncoding, PixelMaskProfile};

use crate::raw_evt3::RawEvt3Recording;

use super::CalibrationAnalysisError;
use super::accumulate::{
    CountAccumulation, PhaseCounts, accumulate_intervals, pixel_coordinate_error, pixel_count,
};
use super::markers::{CalibrationPhase, CalibrationPhaseKind, CalibrationSchedule};

pub(crate) const MAX_CALIBRATION_CANDIDATES: usize = 4096;
const MINIMUM_PHASE_INVARIANCE: f64 = 0.5;
const MINIMUM_ISOLATION_RATIO: f64 = 2.0;
const LIGHT_RESPONSE_RATIO: f64 = 4.0;

#[derive(Clone, Debug, PartialEq)]
pub struct CalibrationPhaseSummary {
    pub index: usize,
    pub kind: CalibrationPhaseKind,
    pub start_sensor_us: u64,
    pub end_sensor_us: u64,
    pub settle_us: u64,
    pub count_start_sensor_us: u64,
    pub duration_us: u64,
    pub illumination_lux: u64,
    pub led_current_ma: u64,
    pub events: u64,
    pub on_events: u64,
    pub off_events: u64,
    pub observed_pixels: u64,
    pub event_rate_hz: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CalibrationThresholds {
    pub median_multiplier: u32,
    pub minimum_events: u64,
    pub candidate_limit: usize,
    pub baseline_window: Duration,
    pub dark_duration_us: u64,
    pub baseline_window_satisfied: bool,
    pub dark_active_pixels: u64,
    pub dark_active_median_events: u64,
    pub dark_threshold_events: u64,
    pub dark_threshold_rate_hz: f64,
    pub minimum_phase_invariance: f64,
    pub minimum_isolation_ratio: f64,
    pub light_response_ratio: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CalibrationClassification {
    pub hot_pixels: u64,
    pub stuck_at_pixels: u64,
    pub light_responsive_pixels: u64,
    pub dead_pixels: u64,
    pub quiet_pixels: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CalibrationCandidatePhase {
    pub index: usize,
    pub kind: CalibrationPhaseKind,
    pub events: u64,
    pub on_events: u64,
    pub off_events: u64,
    pub rate_hz: f64,
    pub neighbour_rate_hz: f64,
    pub interval_count: u64,
    pub mean_interval_us: Option<f64>,
    pub minimum_interval_us: Option<u64>,
    pub maximum_interval_us: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CalibrationPixelCandidate {
    pub rank: usize,
    pub x: u16,
    pub y: u16,
    pub mask_code: u64,
    pub confidence: f64,
    pub dark_events: u64,
    pub dark_on_events: u64,
    pub dark_off_events: u64,
    pub dark_excess_events: u64,
    pub dark_rate_hz: f64,
    pub illuminated_events: u64,
    pub illuminated_rate_hz: f64,
    pub stuck_events: u64,
    pub dead_check_events: u64,
    pub phase_modulation: f64,
    pub phase_invariance: f64,
    pub neighbour_dark_rate_hz: f64,
    pub isolation_ratio: f64,
    pub phases: Vec<CalibrationCandidatePhase>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelMaskEntry {
    pub slot: usize,
    pub x: u16,
    pub y: u16,
    pub code: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PixelMaskRecommendation {
    pub encoding: PixelMaskEncoding,
    pub word_count: usize,
    pub maximum_entries: usize,
    pub words: Vec<u64>,
    pub entries: Vec<PixelMaskEntry>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct HotSelection {
    pub pixel: usize,
    pub dark_events: u64,
    pub confidence: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CountClassification {
    pub summaries: Vec<CalibrationPhaseSummary>,
    pub thresholds: CalibrationThresholds,
    pub classification: CalibrationClassification,
    pub hot: Vec<HotSelection>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PhaseRole {
    dark: bool,
    illuminated: bool,
    stuck_hpf_max: bool,
}

pub(crate) fn classify(
    schedule: &CalibrationSchedule,
    counts: &CountAccumulation,
    profile: &HotPixelProfile,
    width: u16,
    height: u16,
) -> Result<CountClassification, CalibrationAnalysisError> {
    let pixels = pixel_count(width, height);
    let roles: Vec<PhaseRole> = schedule
        .phases()
        .iter()
        .map(|phase| PhaseRole {
            dark: phase.kind == CalibrationPhaseKind::Dark,
            illuminated: phase.kind != CalibrationPhaseKind::StuckHpfMax
                && phase.illumination_lux > 0,
            stuck_hpf_max: phase.kind == CalibrationPhaseKind::StuckHpfMax,
        })
        .collect();
    let phase_seconds: Vec<f64> = schedule
        .phases()
        .iter()
        .map(|phase| seconds(phase.count_duration_us()))
        .collect();
    let dark_duration_us = role_duration_us(schedule.phases(), &roles, |role| role.dark)?;
    let illuminated_duration_us =
        role_duration_us(schedule.phases(), &roles, |role| role.illuminated)?;
    let stuck_duration_us = role_duration_us(schedule.phases(), &roles, |role| role.stuck_hpf_max)?;
    let dark_seconds = seconds(dark_duration_us);
    let illuminated_seconds = seconds(illuminated_duration_us);
    let stuck_seconds = seconds(stuck_duration_us);
    if dark_seconds <= 0.0 {
        return Err(CalibrationAnalysisError::Markers(
            super::markers::CalibrationMarkerError::MissingDarkPhase,
        ));
    }
    let mut dark_events_by_pixel = vec![0_u64; pixels];
    for (role, phase) in roles.iter().zip(counts.phases.iter()) {
        if !role.dark {
            continue;
        }
        for (total, (&on, &off)) in dark_events_by_pixel
            .iter_mut()
            .zip(phase.on.iter().zip(phase.off.iter()))
        {
            *total = total.saturating_add(u64::from(on) + u64::from(off));
        }
    }
    let mut active_dark_counts: Vec<u64> = dark_events_by_pixel
        .iter()
        .copied()
        .filter(|events| *events > 0)
        .collect();
    let dark_active_pixels = active_dark_counts.len() as u64;
    active_dark_counts.sort_unstable();
    let dark_active_median_events = active_dark_counts
        .get(active_dark_counts.len() / 2)
        .copied()
        .unwrap_or(0);
    let dark_threshold_events = dark_active_median_events
        .saturating_mul(u64::from(profile.detection.median_multiplier))
        .max(profile.detection.minimum_events);
    let dark_threshold_rate_hz = dark_threshold_events as f64 / dark_seconds;
    let baseline_window_us =
        u64::try_from(profile.detection.baseline_window.as_micros()).unwrap_or(u64::MAX);
    let mut classification = CalibrationClassification::default();
    let mut hot_heap: BinaryHeap<Reverse<(u64, u64, u32)>> = BinaryHeap::new();
    let candidate_limit = profile.detection.candidate_limit;
    for pixel in 0..pixels {
        let mut total_events = 0_u64;
        let mut dark_events = 0_u64;
        let mut illuminated_events = 0_u64;
        let mut stuck_events = 0_u64;
        let mut persistence = 1.0_f64;
        for ((role, phase_counts), &phase_seconds) in roles
            .iter()
            .zip(counts.phases.iter())
            .zip(phase_seconds.iter())
        {
            let (on_events, off_events) = phase_counts_at(phase_counts, pixel, width, height)?;
            let events = on_events + off_events;
            total_events = total_events.saturating_add(events);
            if role.dark {
                dark_events = dark_events.saturating_add(events);
                let phase_rate_hz = events as f64 / phase_seconds;
                persistence = persistence.min((phase_rate_hz / dark_threshold_rate_hz).min(1.0));
            }
            if role.illuminated {
                illuminated_events = illuminated_events.saturating_add(events);
            }
            if role.stuck_hpf_max {
                stuck_events = stuck_events.saturating_add(events);
            }
        }
        if total_events == 0 {
            classification.dead_pixels = classification.dead_pixels.saturating_add(1);
            continue;
        }
        let stuck_rate_hz = if stuck_seconds > 0.0 {
            stuck_events as f64 / stuck_seconds
        } else {
            0.0
        };
        if stuck_events > 0 && stuck_rate_hz >= dark_threshold_rate_hz {
            classification.stuck_at_pixels = classification.stuck_at_pixels.saturating_add(1);
            continue;
        }
        let dark_rate_hz = dark_events as f64 / dark_seconds;
        let illuminated_rate_hz = if illuminated_seconds > 0.0 {
            illuminated_events as f64 / illuminated_seconds
        } else {
            0.0
        };
        let invariance = phase_invariance(dark_rate_hz, illuminated_rate_hz);
        if dark_events >= dark_threshold_events
            && persistence >= 1.0
            && invariance >= MINIMUM_PHASE_INVARIANCE
            && spatially_isolated(
                &dark_events_by_pixel,
                width,
                height,
                pixel,
                MINIMUM_ISOLATION_RATIO,
            )?
        {
            classification.hot_pixels = classification.hot_pixels.saturating_add(1);
            let margin = ((dark_events - dark_threshold_events) as f64
                / dark_threshold_events as f64)
                .min(1.0);
            let confidence = (margin + invariance.min(1.0) + persistence) / 3.0;
            let key = (
                dark_events - dark_threshold_events,
                confidence.to_bits(),
                u32::MAX - u32::try_from(pixel).unwrap_or(u32::MAX),
            );
            if hot_heap.len() < candidate_limit {
                hot_heap.push(Reverse(key));
            } else if hot_heap
                .peek()
                .is_some_and(|Reverse(smallest)| key > *smallest)
            {
                hot_heap.pop();
                hot_heap.push(Reverse(key));
            }
            continue;
        }
        if illuminated_seconds > 0.0
            && illuminated_rate_hz >= dark_threshold_rate_hz
            && illuminated_rate_hz >= LIGHT_RESPONSE_RATIO * dark_rate_hz
        {
            classification.light_responsive_pixels =
                classification.light_responsive_pixels.saturating_add(1);
        } else {
            classification.quiet_pixels = classification.quiet_pixels.saturating_add(1);
        }
    }
    let mut hot: Vec<HotSelection> = hot_heap
        .into_iter()
        .map(|Reverse((excess, confidence_bits, tie))| HotSelection {
            pixel: usize::try_from(u32::MAX - tie).unwrap_or(usize::MAX),
            dark_events: excess.saturating_add(dark_threshold_events),
            confidence: f64::from_bits(confidence_bits),
        })
        .collect();
    hot.sort_by(|left, right| {
        right
            .dark_events
            .cmp(&left.dark_events)
            .then_with(|| right.confidence.total_cmp(&left.confidence))
            .then_with(|| left.pixel.cmp(&right.pixel))
    });
    let summaries = schedule
        .phases()
        .iter()
        .zip(counts.totals.iter())
        .zip(counts.phases.iter())
        .enumerate()
        .map(
            |(index, ((phase, totals), phase_counts))| CalibrationPhaseSummary {
                index,
                kind: phase.kind,
                start_sensor_us: phase.start_sensor_us,
                end_sensor_us: phase.end_sensor_us,
                settle_us: phase.settle_us,
                count_start_sensor_us: phase.count_start_sensor_us(),
                duration_us: phase.count_duration_us(),
                illumination_lux: phase.illumination_lux,
                led_current_ma: phase.led_current_ma,
                events: totals.events,
                on_events: totals.on_events,
                off_events: totals.off_events,
                observed_pixels: phase_counts.observed_pixels(),
                event_rate_hz: event_rate(totals.events, phase.count_duration_us()),
            },
        )
        .collect();
    Ok(CountClassification {
        summaries,
        thresholds: CalibrationThresholds {
            median_multiplier: profile.detection.median_multiplier,
            minimum_events: profile.detection.minimum_events,
            candidate_limit,
            baseline_window: profile.detection.baseline_window,
            dark_duration_us,
            baseline_window_satisfied: dark_duration_us >= baseline_window_us,
            dark_active_pixels,
            dark_active_median_events,
            dark_threshold_events,
            dark_threshold_rate_hz,
            minimum_phase_invariance: MINIMUM_PHASE_INVARIANCE,
            minimum_isolation_ratio: MINIMUM_ISOLATION_RATIO,
            light_response_ratio: LIGHT_RESPONSE_RATIO,
        },
        classification,
        hot,
    })
}

pub(crate) fn build_candidates(
    recording: &RawEvt3Recording,
    schedule: &CalibrationSchedule,
    counts: &CountAccumulation,
    classified: &CountClassification,
    profile: &HotPixelProfile,
    width: u16,
    height: u16,
) -> Result<Vec<CalibrationPixelCandidate>, CalibrationAnalysisError> {
    if classified.hot.is_empty() {
        return Ok(Vec::new());
    }
    let hot_pixels: Vec<usize> = classified
        .hot
        .iter()
        .map(|selection| selection.pixel)
        .collect();
    let intervals = accumulate_intervals(recording, schedule, width, height, &hot_pixels)?;
    let phase_count = schedule.phases().len();
    let dark_seconds = seconds(classified.thresholds.dark_duration_us);
    let illuminated_duration_us = schedule
        .phases()
        .iter()
        .filter(|phase| {
            phase.kind != CalibrationPhaseKind::StuckHpfMax && phase.illumination_lux > 0
        })
        .try_fold(0_u64, |total, phase| {
            total
                .checked_add(phase.count_duration_us())
                .ok_or(CalibrationAnalysisError::DurationOverflow)
        })?;
    let illuminated_seconds = seconds(illuminated_duration_us);
    let rate_floor_hz = 1.0 / dark_seconds;
    let mut candidates = Vec::with_capacity(classified.hot.len());
    for (slot, selection) in classified.hot.iter().enumerate() {
        let pixel = selection.pixel;
        let x = (pixel % usize::from(width)) as u16;
        let y = (pixel / usize::from(width)) as u16;
        let mask_code = profile
            .mask
            .pixel_code(x, y)
            .ok_or(CalibrationAnalysisError::MaskCodeUnavailable { x, y })?;
        let start = slot
            .checked_mul(phase_count)
            .ok_or(CalibrationAnalysisError::IntervalOverflow)?;
        let end = start
            .checked_add(phase_count)
            .ok_or(CalibrationAnalysisError::IntervalOverflow)?;
        let slot_intervals = intervals
            .get(start..end)
            .ok_or(CalibrationAnalysisError::IntervalOverflow)?;
        let mut phases = Vec::with_capacity(phase_count);
        let mut dark_events = 0_u64;
        let mut dark_on_events = 0_u64;
        let mut dark_off_events = 0_u64;
        let mut illuminated_events = 0_u64;
        let mut stuck_events = 0_u64;
        let mut dead_check_events = 0_u64;
        let mut neighbour_dark_sum = 0_u64;
        let mut neighbour_dark_count = 0_u64;
        for (index, ((phase, counts), interval)) in schedule
            .phases()
            .iter()
            .zip(counts.phases.iter())
            .zip(slot_intervals.iter().copied())
            .enumerate()
        {
            let (on_events, off_events) = phase_counts_at(counts, pixel, width, height)?;
            let events = on_events + off_events;
            let (neighbour_sum, neighbour_count) =
                neighbour_phase_sum(counts, width, height, pixel)?;
            let neighbour_rate_hz = if neighbour_count > 0 {
                (neighbour_sum as f64 / neighbour_count as f64) / seconds(phase.count_duration_us())
            } else {
                0.0
            };
            phases.push(CalibrationCandidatePhase {
                index,
                kind: phase.kind,
                events,
                on_events,
                off_events,
                rate_hz: event_rate(events, phase.count_duration_us()),
                neighbour_rate_hz,
                interval_count: interval.count,
                mean_interval_us: interval.mean_us(),
                minimum_interval_us: (interval.count > 0).then_some(interval.minimum_us),
                maximum_interval_us: (interval.count > 0).then_some(interval.maximum_us),
            });
            if phase.kind == CalibrationPhaseKind::Dark {
                dark_events = dark_events.saturating_add(events);
                dark_on_events = dark_on_events.saturating_add(on_events);
                dark_off_events = dark_off_events.saturating_add(off_events);
                neighbour_dark_sum = neighbour_dark_sum.saturating_add(neighbour_sum);
                neighbour_dark_count = neighbour_dark_count.saturating_add(neighbour_count);
            }
            if phase.kind != CalibrationPhaseKind::StuckHpfMax && phase.illumination_lux > 0 {
                illuminated_events = illuminated_events.saturating_add(events);
            }
            if phase.kind == CalibrationPhaseKind::StuckHpfMax {
                stuck_events = stuck_events.saturating_add(events);
            }
            if phase.kind == CalibrationPhaseKind::DeadCheck {
                dead_check_events = dead_check_events.saturating_add(events);
            }
        }
        let dark_rate_hz = dark_events as f64 / dark_seconds;
        let illuminated_rate_hz = if illuminated_seconds > 0.0 {
            illuminated_events as f64 / illuminated_seconds
        } else {
            0.0
        };
        let neighbour_dark_rate_hz = if neighbour_dark_count > 0 {
            (neighbour_dark_sum as f64 / neighbour_dark_count as f64) / dark_seconds
        } else {
            0.0
        };
        let isolation_ratio = dark_rate_hz / neighbour_dark_rate_hz.max(rate_floor_hz);
        candidates.push(CalibrationPixelCandidate {
            rank: slot,
            x,
            y,
            mask_code,
            confidence: selection.confidence,
            dark_events,
            dark_on_events,
            dark_off_events,
            dark_excess_events: dark_events
                .saturating_sub(classified.thresholds.dark_threshold_events),
            dark_rate_hz,
            illuminated_events,
            illuminated_rate_hz,
            stuck_events,
            dead_check_events,
            phase_modulation: phase_modulation(dark_rate_hz, illuminated_rate_hz),
            phase_invariance: phase_invariance(dark_rate_hz, illuminated_rate_hz),
            neighbour_dark_rate_hz,
            isolation_ratio,
            phases,
        });
    }
    Ok(candidates)
}

pub(crate) fn recommend_mask(
    mask: PixelMaskProfile,
    candidates: &[CalibrationPixelCandidate],
) -> Result<PixelMaskRecommendation, CalibrationAnalysisError> {
    let limit = candidates.len().min(mask.maximum_entries);
    let mut words = vec![0_u64; mask.word_count];
    let mut entries = Vec::with_capacity(limit);
    for (slot, candidate) in candidates.iter().take(limit).enumerate() {
        mask.place_pixel(&mut words, slot, candidate.x, candidate.y)
            .map_err(|source| CalibrationAnalysisError::MaskPlacement { source })?;
        entries.push(PixelMaskEntry {
            slot,
            x: candidate.x,
            y: candidate.y,
            code: candidate.mask_code,
        });
    }
    Ok(PixelMaskRecommendation {
        encoding: mask.encoding,
        word_count: mask.word_count,
        maximum_entries: mask.maximum_entries,
        words,
        entries,
    })
}

fn role_duration_us<F>(
    phases: &[CalibrationPhase],
    roles: &[PhaseRole],
    selected: F,
) -> Result<u64, CalibrationAnalysisError>
where
    F: Fn(PhaseRole) -> bool,
{
    phases
        .iter()
        .zip(roles.iter())
        .filter(|(_, role)| selected(**role))
        .try_fold(0_u64, |total, (phase, _)| {
            total
                .checked_add(phase.count_duration_us())
                .ok_or(CalibrationAnalysisError::DurationOverflow)
        })
}

fn seconds(duration_us: u64) -> f64 {
    duration_us as f64 / 1_000_000.0
}

fn event_rate(events: u64, duration_us: u64) -> f64 {
    events as f64 / seconds(duration_us)
}

fn phase_invariance(dark_rate_hz: f64, illuminated_rate_hz: f64) -> f64 {
    let maximum = dark_rate_hz.max(illuminated_rate_hz);
    if maximum <= 0.0 {
        0.0
    } else {
        dark_rate_hz.min(illuminated_rate_hz) / maximum
    }
}

fn phase_modulation(dark_rate_hz: f64, illuminated_rate_hz: f64) -> f64 {
    let maximum = dark_rate_hz.max(illuminated_rate_hz);
    if maximum <= 0.0 {
        0.0
    } else {
        (illuminated_rate_hz - dark_rate_hz) / maximum
    }
}

fn phase_counts_at(
    counts: &PhaseCounts,
    pixel: usize,
    width: u16,
    height: u16,
) -> Result<(u64, u64), CalibrationAnalysisError> {
    let Some(&on) = counts.on.get(pixel) else {
        return Err(pixel_coordinate_error(pixel, width, height));
    };
    let Some(&off) = counts.off.get(pixel) else {
        return Err(pixel_coordinate_error(pixel, width, height));
    };
    Ok((u64::from(on), u64::from(off)))
}

fn neighbour_phase_sum(
    counts: &PhaseCounts,
    width: u16,
    height: u16,
    pixel: usize,
) -> Result<(u64, u64), CalibrationAnalysisError> {
    let width_usize = usize::from(width);
    let height_usize = usize::from(height);
    let x = pixel % width_usize;
    let y = pixel / width_usize;
    let mut sum = 0_u64;
    let mut neighbours = 0_u64;
    for dy in -1_i32..=1 {
        for dx in -1_i32..=1 {
            if dx == 0 && dy == 0 {
                continue;
            }
            let neighbour_x = x as i32 + dx;
            let neighbour_y = y as i32 + dy;
            if neighbour_x < 0
                || neighbour_y < 0
                || neighbour_x >= width_usize as i32
                || neighbour_y >= height_usize as i32
            {
                continue;
            }
            let neighbour = neighbour_y as usize * width_usize + neighbour_x as usize;
            let (on_events, off_events) = phase_counts_at(counts, neighbour, width, height)?;
            sum = sum.saturating_add(on_events + off_events);
            neighbours += 1;
        }
    }
    Ok((sum, neighbours))
}

fn spatially_isolated(
    dark_events_by_pixel: &[u64],
    width: u16,
    height: u16,
    pixel: usize,
    minimum_ratio: f64,
) -> Result<bool, CalibrationAnalysisError> {
    let width_usize = usize::from(width);
    let height_usize = usize::from(height);
    let x = pixel % width_usize;
    let y = pixel / width_usize;
    let mut neighbour_sum = 0_u64;
    let mut neighbour_count = 0_u64;
    for dy in -1_i32..=1 {
        for dx in -1_i32..=1 {
            if dx == 0 && dy == 0 {
                continue;
            }
            let neighbour_x = x as i32 + dx;
            let neighbour_y = y as i32 + dy;
            if neighbour_x < 0
                || neighbour_y < 0
                || neighbour_x >= width_usize as i32
                || neighbour_y >= height_usize as i32
            {
                continue;
            }
            let neighbour = neighbour_y as usize * width_usize + neighbour_x as usize;
            let Some(&neighbour_events) = dark_events_by_pixel.get(neighbour) else {
                return Err(pixel_coordinate_error(neighbour, width, height));
            };
            neighbour_sum = neighbour_sum.saturating_add(neighbour_events);
            neighbour_count += 1;
        }
    }
    if neighbour_count == 0 || neighbour_sum == 0 {
        return Ok(true);
    }
    let Some(&dark_events) = dark_events_by_pixel.get(pixel) else {
        return Err(pixel_coordinate_error(pixel, width, height));
    };
    let dark_events = dark_events as f64;
    Ok(dark_events * neighbour_count as f64 >= minimum_ratio * neighbour_sum as f64)
}
