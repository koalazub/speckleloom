use crate::rune_ui::tokens::MIN_REM;

pub const PIEZO_BUCKET_US: u64 = 10_000;
pub const PIEZO_BUCKET_COUNT: usize = 1_000;
pub const PIEZO_MAX_BUCKET_SAMPLES: usize = 4_096;
pub const PIEZO_GRAPH_WINDOW_US: u64 = PIEZO_BUCKET_US * PIEZO_BUCKET_COUNT as u64;
pub const PIEZO_ONSET_SIGMA_MULTIPLE: f64 = 6.0;
pub const PIEZO_ONSET_REARM_SIGMA_MULTIPLE: f64 = 2.0;
pub const PIEZO_ONSET_CONFIRM_BUCKETS: usize = 3;
pub const PIEZO_ONSET_SETTLE_US: u64 = 200_000;
pub const PIEZO_ADC_REFERENCE_MV: f32 = 3_300.0;
pub const PIEZO_ADC_RAW_MAX: f32 = 65_535.0;
pub const MAX_TRACE_POINTS: usize = 4_096;
pub const MAX_PLOT_BUCKETS: usize = 256;
pub const MIN_PLOT_DIMENSION_REM: f32 = 0.0625;
const MAD_MULTIPLIER: f64 = 1.4826;

pub fn finite_f32(value: f32) -> Option<f32> {
    value.is_finite().then_some(value)
}

pub fn finite_f64(value: f64) -> Option<f64> {
    value.is_finite().then_some(value)
}

pub fn sanitize_rem(rem: f32) -> f32 {
    if rem.is_finite() && rem > 0.0 {
        rem
    } else {
        MIN_REM
    }
}

pub fn sanitize_dimension(value: f32, rem: f32) -> f32 {
    let rem = sanitize_rem(rem);
    if value.is_finite() && value > 0.0 {
        value.max(rem * MIN_PLOT_DIMENSION_REM)
    } else {
        rem
    }
}

pub fn clamp_f32(value: f32, min: f32, max: f32) -> f32 {
    if !value.is_finite() {
        return if min.is_finite() { min } else { 0.0 };
    }
    if !min.is_finite() || !max.is_finite() || min > max {
        return value;
    }
    if value < min {
        min
    } else if value > max {
        max
    } else {
        value
    }
}

pub fn clamp_f64(value: f64, min: f64, max: f64) -> f64 {
    if !value.is_finite() {
        return if min.is_finite() { min } else { 0.0 };
    }
    if !min.is_finite() || !max.is_finite() || min > max {
        return value;
    }
    if value < min {
        min
    } else if value > max {
        max
    } else {
        value
    }
}

pub fn clamp_unit(value: f32) -> f32 {
    if !value.is_finite() {
        0.0
    } else if value < 0.0 {
        0.0
    } else if value > 1.0 {
        1.0
    } else {
        value
    }
}

pub fn clamp_unit_f64(value: f64) -> f64 {
    if !value.is_finite() {
        0.0
    } else if value < 0.0 {
        0.0
    } else if value > 1.0 {
        1.0
    } else {
        value
    }
}

pub fn clamp_u64(value: u64, min: u64, max: u64) -> u64 {
    if min > max {
        min
    } else if value < min {
        min
    } else if value > max {
        max
    } else {
        value
    }
}

pub fn pin_mv(raw: u16) -> f32 {
    f32::from(raw) / PIEZO_ADC_RAW_MAX * PIEZO_ADC_REFERENCE_MV
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PiezoBucket {
    pub start_us: u64,
    pub min_mv: f32,
    pub q1_mv: f32,
    pub median_mv: f32,
    pub q3_mv: f32,
    pub max_mv: f32,
    pub samples: usize,
}

impl PiezoBucket {
    pub fn is_finite(&self) -> bool {
        self.min_mv.is_finite()
            && self.q1_mv.is_finite()
            && self.median_mv.is_finite()
            && self.q3_mv.is_finite()
            && self.max_mv.is_finite()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PiezoSignalStats {
    pub median_mv: Option<f32>,
    pub min_mv: Option<f32>,
    pub max_mv: Option<f32>,
    pub samples: usize,
    pub duration_s: f64,
}

pub fn sort_samples(values: &mut [f32]) {
    values.sort_by(|left, right| left.total_cmp(right));
}

fn sort_scalars(values: &mut [f64]) {
    values.sort_by(|left, right| left.total_cmp(right));
}

pub fn median_sorted_f32(sorted: &[f32]) -> Option<f32> {
    let len = sorted.len();
    if len == 0 {
        return None;
    }
    let middle = len / 2;
    if len.is_multiple_of(2) {
        let left = sorted.get(middle.saturating_sub(1)).copied()?;
        let right = sorted.get(middle).copied()?;
        Some((left + right) / 2.0)
    } else {
        sorted.get(middle).copied()
    }
}

fn median_sorted_f64(sorted: &[f64]) -> Option<f64> {
    let len = sorted.len();
    if len == 0 {
        return None;
    }
    let middle = len / 2;
    if len.is_multiple_of(2) {
        let left = sorted.get(middle.saturating_sub(1)).copied()?;
        let right = sorted.get(middle).copied()?;
        Some((left + right) / 2.0)
    } else {
        sorted.get(middle).copied()
    }
}

pub fn quantile_sorted(sorted: &[f32], fraction: f32) -> Option<f32> {
    let last = sorted.len().checked_sub(1)?;
    if !fraction.is_finite() {
        return None;
    }
    let index = (fraction * last as f32).round() as usize;
    sorted.get(index.min(last)).copied()
}

pub fn bucket_from_sorted(start_us: u64, sorted: &[f32]) -> PiezoBucket {
    let min_mv = sorted.first().copied().unwrap_or(f32::NAN);
    let max_mv = sorted.last().copied().unwrap_or(min_mv);
    PiezoBucket {
        start_us,
        min_mv,
        q1_mv: quantile_sorted(sorted, 0.25).unwrap_or(f32::NAN),
        median_mv: median_sorted_f32(sorted).unwrap_or(f32::NAN),
        q3_mv: quantile_sorted(sorted, 0.75).unwrap_or(f32::NAN),
        max_mv,
        samples: sorted.len(),
    }
}

pub fn signal_stats(buckets: &[PiezoBucket]) -> PiezoSignalStats {
    let mut medians: Vec<f32> = Vec::with_capacity(buckets.len().min(PIEZO_BUCKET_COUNT));
    for bucket in buckets {
        if bucket.median_mv.is_finite() {
            medians.push(bucket.median_mv);
        }
    }
    sort_samples(&mut medians);
    let min_mv = buckets
        .iter()
        .filter(|bucket| bucket.min_mv.is_finite())
        .map(|bucket| bucket.min_mv)
        .reduce(f32::min);
    let max_mv = buckets
        .iter()
        .filter(|bucket| bucket.max_mv.is_finite())
        .map(|bucket| bucket.max_mv)
        .reduce(f32::max);
    let samples = buckets
        .iter()
        .fold(0usize, |total, bucket| total.saturating_add(bucket.samples));
    let duration_s = match (buckets.first(), buckets.last()) {
        (Some(first), Some(last)) => {
            let end = last.start_us.saturating_add(PIEZO_BUCKET_US);
            end.saturating_sub(first.start_us) as f64 / 1_000_000.0
        }
        _ => 0.0,
    };
    PiezoSignalStats {
        median_mv: median_sorted_f32(&medians),
        min_mv,
        max_mv,
        samples,
        duration_s,
    }
}

pub fn bucket_onsets(buckets: &[PiezoBucket]) -> Vec<usize> {
    if buckets.len() < PIEZO_ONSET_CONFIRM_BUCKETS {
        return Vec::new();
    }
    if buckets.iter().any(|bucket| !bucket.median_mv.is_finite()) {
        return Vec::new();
    }
    let values: Vec<f64> = buckets
        .iter()
        .map(|bucket| f64::from(bucket.median_mv))
        .collect();
    let mut sorted_values = values.clone();
    sort_scalars(&mut sorted_values);
    let Some(median) = median_sorted_f64(&sorted_values) else {
        return Vec::new();
    };
    let deviations: Vec<f64> = values.iter().map(|value| (value - median).abs()).collect();
    let mut sorted_deviations = deviations.clone();
    sort_scalars(&mut sorted_deviations);
    let Some(mad) = median_sorted_f64(&sorted_deviations) else {
        return Vec::new();
    };
    let (threshold, rearm_threshold) = if mad > 0.0 {
        (
            PIEZO_ONSET_SIGMA_MULTIPLE * MAD_MULTIPLIER * mad,
            PIEZO_ONSET_REARM_SIGMA_MULTIPLE * MAD_MULTIPLIER * mad,
        )
    } else {
        let max_deviation = deviations
            .iter()
            .copied()
            .filter(|value| value.is_finite())
            .reduce(f64::max)
            .unwrap_or(0.0);
        if max_deviation <= 0.0 {
            return Vec::new();
        }
        (max_deviation * 0.5, max_deviation * 0.25)
    };
    let first_us = buckets.first().map_or(0, |bucket| bucket.start_us);
    let mut onsets = Vec::new();
    let mut run_start: Option<usize> = None;
    let mut armed = true;
    for (index, (bucket, value)) in buckets.iter().zip(values.iter()).enumerate() {
        if bucket.start_us.saturating_sub(first_us) < PIEZO_ONSET_SETTLE_US {
            run_start = None;
            continue;
        }
        let deviation = (*value - median).abs();
        if deviation > threshold {
            if armed {
                let start = match run_start {
                    Some(start) => start,
                    None => {
                        run_start = Some(index);
                        index
                    }
                };
                if index.saturating_sub(start).saturating_add(1) >= PIEZO_ONSET_CONFIRM_BUCKETS {
                    onsets.push(start);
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PiezoViewport {
    Live { zoom: f32 },
    Anchored { zoom: f32, end_us: u64 },
}

impl Default for PiezoViewport {
    fn default() -> Self {
        Self::Live { zoom: 1.0 }
    }
}

impl PiezoViewport {
    pub const MAX_ZOOM: f32 = 100.0;
    pub const MIN_SELECTION_US: u64 = 10 * PIEZO_BUCKET_US;

    pub fn zoom(&self) -> f32 {
        match self {
            Self::Live { zoom } | Self::Anchored { zoom, .. } => {
                if zoom.is_finite() {
                    clamp_f32(*zoom, 1.0, Self::MAX_ZOOM)
                } else {
                    1.0
                }
            }
        }
    }

    fn anchored_end_us(&self) -> Option<u64> {
        match self {
            Self::Live { .. } => None,
            Self::Anchored { end_us, .. } => Some(*end_us),
        }
    }

    pub fn visible_span_us(&self) -> u64 {
        let zoom = f64::from(self.zoom());
        let span = (PIEZO_GRAPH_WINDOW_US as f64 / zoom).round();
        let span = if span.is_finite() && span > 0.0 {
            span as u64
        } else {
            PIEZO_BUCKET_US
        };
        span.max(PIEZO_BUCKET_US)
    }

    pub fn visible_window(&self, frame_start_us: u64, frame_end_us: u64) -> (u64, u64) {
        if frame_end_us <= frame_start_us {
            return (frame_start_us, frame_end_us);
        }
        let frame_span = frame_end_us.saturating_sub(frame_start_us);
        let span = self.visible_span_us().min(frame_span.max(PIEZO_BUCKET_US));
        if frame_span <= span {
            return (frame_start_us, frame_end_us);
        }
        let minimum_end = frame_start_us.saturating_add(span);
        let end = self
            .anchored_end_us()
            .unwrap_or(frame_end_us)
            .clamp(minimum_end, frame_end_us);
        (end.saturating_sub(span), end)
    }

    pub fn zoom_at(&mut self, frame_start_us: u64, frame_end_us: u64, fraction: f32, factor: f32) {
        if !factor.is_finite() || factor <= 0.0 || frame_end_us <= frame_start_us {
            return;
        }
        let (start, end) = self.visible_window(frame_start_us, frame_end_us);
        let fraction = f64::from(clamp_unit(fraction));
        let anchor = start as f64 + fraction * end.saturating_sub(start) as f64;
        let zoom = clamp_f32(self.zoom() * factor, 1.0, Self::MAX_ZOOM);
        if zoom <= 1.0 {
            *self = Self::Live { zoom: 1.0 };
            return;
        }
        let span = (PIEZO_GRAPH_WINDOW_US as f64 / f64::from(zoom)).round();
        let new_end = anchor + (1.0 - fraction) * span.max(1.0);
        let end_us = if new_end.is_finite() && new_end > 0.0 {
            new_end.round().min(u64::MAX as f64) as u64
        } else {
            0
        };
        *self = Self::Anchored { zoom, end_us };
    }

    pub fn pan_by(&mut self, frame_start_us: u64, frame_end_us: u64, delta_us: i64) {
        if frame_end_us <= frame_start_us {
            return;
        }
        let (_, end) = self.visible_window(frame_start_us, frame_end_us);
        let frame_span = frame_end_us.saturating_sub(frame_start_us);
        let span = self.visible_span_us().min(frame_span.max(PIEZO_BUCKET_US));
        let minimum_end = frame_start_us.saturating_add(span);
        let (low, high) = if minimum_end <= frame_end_us {
            (minimum_end, frame_end_us)
        } else {
            (frame_end_us, frame_end_us)
        };
        let next = (end as i128 + i128::from(delta_us)).clamp(low as i128, high as i128);
        let end_us = if next > 0 { next.min(u64::MAX as i128) as u64 } else { 0 };
        if self.zoom() <= 1.0 {
            *self = Self::Live { zoom: 1.0 };
        } else {
            *self = Self::Anchored {
                zoom: self.zoom(),
                end_us,
            };
        }
    }

    pub fn zoom_to_span(&mut self, span_us: u64) {
        let zoom = clamp_f32(
            PIEZO_GRAPH_WINDOW_US as f32 / span_us.max(1) as f32,
            1.0,
            Self::MAX_ZOOM,
        );
        *self = Self::Live { zoom };
    }

    pub fn show_range(&mut self, start_us: u64, end_us: u64) {
        let span = end_us.saturating_sub(start_us).max(1) as f32;
        let zoom = clamp_f32(
            PIEZO_GRAPH_WINDOW_US as f32 / span,
            1.0,
            Self::MAX_ZOOM,
        );
        *self = Self::Anchored {
            zoom,
            end_us,
        };
    }

    pub fn reset(&mut self) {
        *self = Self::Live { zoom: 1.0 };
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlotGeometry {
    pub width: f32,
    pub height: f32,
    pub rem: f32,
}

impl Default for PlotGeometry {
    fn default() -> Self {
        Self {
            width: 0.0,
            height: 0.0,
            rem: MIN_REM,
        }
    }
}

impl PlotGeometry {
    pub fn new(width: f32, height: f32, rem: f32) -> Self {
        Self {
            width: if width.is_finite() && width > 0.0 {
                width
            } else {
                0.0
            },
            height: if height.is_finite() && height > 0.0 {
                height
            } else {
                0.0
            },
            rem: sanitize_rem(rem),
        }
    }

    pub fn is_usable(&self) -> bool {
        self.width > 0.0 && self.height > 0.0
    }

    pub fn plot_rect(&self, pad_rem: f32) -> PlotRect {
        PlotRect::from_canvas(
            0.0,
            0.0,
            self.width,
            self.height,
            self.rem,
            pad_rem,
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlotRect {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
}

impl PlotRect {
    pub fn from_canvas(
        origin_x: f32,
        origin_y: f32,
        width: f32,
        height: f32,
        rem: f32,
        pad_rem: f32,
    ) -> Self {
        let rem = sanitize_rem(rem);
        let pad_units = if pad_rem.is_finite() && pad_rem > 0.0 {
            pad_rem
        } else {
            0.0
        };
        let pad = rem * pad_units;
        let origin_x = if origin_x.is_finite() { origin_x } else { 0.0 };
        let origin_y = if origin_y.is_finite() { origin_y } else { 0.0 };
        let raw_width = if width.is_finite() && width > 0.0 {
            width
        } else {
            0.0
        };
        let raw_height = if height.is_finite() && height > 0.0 {
            height
        } else {
            0.0
        };
        let min_dimension = rem * MIN_PLOT_DIMENSION_REM;
        let pad_x = pad.min(raw_width * 0.5);
        let pad_y = pad.min(raw_height * 0.5);
        Self {
            left: origin_x + pad_x,
            top: origin_y + pad_y,
            width: (raw_width - 2.0 * pad_x).max(min_dimension),
            height: (raw_height - 2.0 * pad_y).max(min_dimension),
        }
    }

    pub fn local(origin_x: f32, origin_y: f32, width: f32, height: f32, rem: f32) -> Self {
        let rem = sanitize_rem(rem);
        let min_dimension = rem * MIN_PLOT_DIMENSION_REM;
        Self {
            left: if origin_x.is_finite() { origin_x } else { 0.0 },
            top: if origin_y.is_finite() { origin_y } else { 0.0 },
            width: if width.is_finite() && width > 0.0 {
                width.max(min_dimension)
            } else {
                min_dimension
            },
            height: if height.is_finite() && height > 0.0 {
                height.max(min_dimension)
            } else {
                min_dimension
            },
        }
    }

    pub fn right(&self) -> f32 {
        self.left + self.width
    }

    pub fn bottom(&self) -> f32 {
        self.top + self.height
    }

    pub fn x(&self, fraction: f32) -> f32 {
        self.left + clamp_unit(fraction) * self.width
    }

    pub fn y(&self, fraction: f32) -> f32 {
        self.top + clamp_unit(fraction) * self.height
    }

    pub fn fraction_x(&self, x: f32) -> Option<f32> {
        if self.width <= 0.0 || !x.is_finite() {
            return None;
        }
        Some(clamp_unit((x - self.left) / self.width))
    }

    pub fn fraction_y(&self, y: f32) -> Option<f32> {
        if self.height <= 0.0 || !y.is_finite() {
            return None;
        }
        Some(clamp_unit((y - self.top) / self.height))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ValueAxis {
    pub min: f64,
    pub max: f64,
}

impl ValueAxis {
    pub fn new(min: f64, max: f64) -> Self {
        if !min.is_finite() || !max.is_finite() {
            return Self {
                min: -1.0,
                max: 1.0,
            };
        }
        let (mut min, mut max) = if min <= max { (min, max) } else { (max, min) };
        if (max - min).abs() < 1e-12 {
            let pad = if min == 0.0 { 1.0 } else { min.abs() * 0.1 };
            min -= pad;
            max += pad;
        }
        Self { min, max }
    }

    pub fn fraction(&self, value: f64) -> f32 {
        if !value.is_finite() {
            return 0.5;
        }
        let span = self.max - self.min;
        if span <= 0.0 || !span.is_finite() {
            return 0.5;
        }
        clamp_unit(((self.max - value) / span) as f32)
    }

    pub fn y(&self, plot: PlotRect, value: f64) -> f32 {
        plot.y(self.fraction(value))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimeSpan {
    pub start_us: u64,
    pub end_us: u64,
}

impl TimeSpan {
    pub fn normalized(first_us: u64, second_us: u64) -> Self {
        if first_us <= second_us {
            Self {
                start_us: first_us,
                end_us: second_us,
            }
        } else {
            Self {
                start_us: second_us,
                end_us: first_us,
            }
        }
    }

    pub fn span_us(&self) -> u64 {
        self.end_us.saturating_sub(self.start_us)
    }

    pub fn contains(&self, time_us: u64) -> bool {
        time_us >= self.start_us && time_us <= self.end_us
    }

    pub fn overlaps(&self, other: &Self) -> bool {
        self.start_us <= other.end_us && other.start_us <= self.end_us
    }
}

pub fn fraction_between(start_us: u64, end_us: u64, value_us: u64) -> f32 {
    if end_us <= start_us {
        return 0.0;
    }
    let elapsed = value_us.saturating_sub(start_us) as f64;
    let span = end_us.saturating_sub(start_us) as f64;
    clamp_unit((elapsed / span) as f32)
}

pub fn value_at_fraction(start_us: u64, end_us: u64, fraction: f32) -> u64 {
    if end_us <= start_us {
        return start_us;
    }
    let fraction = f64::from(clamp_unit(fraction));
    let span = end_us.saturating_sub(start_us) as f64;
    let offset = (fraction * span).round();
    let offset = if offset.is_finite() && offset > 0.0 {
        offset.min(span) as u64
    } else {
        0
    };
    start_us.saturating_add(offset).min(end_us)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorted_quantiles_match_nearest_indices_and_pin_scaling() {
        let mut values = [40.0, 10.0, 30.0, 20.0];
        sort_samples(&mut values);
        let bucket = bucket_from_sorted(0, &values);
        assert_eq!(bucket.min_mv, 10.0);
        assert_eq!(bucket.q1_mv, 20.0);
        assert_eq!(bucket.median_mv, 25.0);
        assert_eq!(bucket.q3_mv, 30.0);
        assert_eq!(bucket.max_mv, 40.0);
        assert_eq!(bucket.samples, 4);
        let mut odd = [30.0, 10.0, 20.0];
        sort_samples(&mut odd);
        let odd_bucket = bucket_from_sorted(PIEZO_BUCKET_US, &odd);
        assert_eq!(odd_bucket.median_mv, 20.0);
        assert_eq!(odd_bucket.q1_mv, 20.0);
        assert_eq!(odd_bucket.q3_mv, 30.0);
        let empty = bucket_from_sorted(0, &[]);
        assert_eq!(empty.samples, 0);
        assert!(empty.min_mv.is_nan());
        assert!((pin_mv(u16::MAX) - PIEZO_ADC_REFERENCE_MV).abs() < 1e-3);
    }

    #[test]
    fn stats_use_bucket_medians_and_report_unknown_min_max_when_empty() {
        let buckets = [
            bucket_from_sorted(0, &[10.0, 20.0]),
            bucket_from_sorted(PIEZO_BUCKET_US, &[30.0, 50.0]),
        ];
        let stats = signal_stats(&buckets);
        assert_eq!(stats.median_mv, Some(27.5));
        assert_eq!(stats.min_mv, Some(10.0));
        assert_eq!(stats.max_mv, Some(50.0));
        assert_eq!(stats.samples, 4);
        assert!((stats.duration_s - 0.02).abs() < 1e-9);
        let empty = signal_stats(&[]);
        assert_eq!(empty.samples, 0);
        assert_eq!(empty.duration_s, 0.0);
        assert_eq!(empty.median_mv, None);
        assert_eq!(empty.min_mv, None);
        assert_eq!(empty.max_mv, None);
    }

    #[test]
    fn onset_detection_arms_rearms_and_requires_confirmation() {
        let mut buckets = Vec::new();
        for index in 0..80usize {
            let median_mv = match index {
                30..=32 | 50..=52 => 80.0,
                _ => 20.0,
            };
            buckets.push(PiezoBucket {
                start_us: index as u64 * PIEZO_BUCKET_US,
                min_mv: median_mv,
                q1_mv: median_mv,
                median_mv,
                q3_mv: median_mv,
                max_mv: median_mv,
                samples: 1,
            });
        }
        assert_eq!(bucket_onsets(&buckets), vec![30, 50]);
        assert!(bucket_onsets(&buckets[..2]).is_empty());
        let mut flat = buckets.clone();
        for bucket in &mut flat {
            bucket.median_mv = 20.0;
            bucket.min_mv = 20.0;
            bucket.q1_mv = 20.0;
            bucket.q3_mv = 20.0;
            bucket.max_mv = 20.0;
        }
        assert!(bucket_onsets(&flat).is_empty());
        let mut early = vec![
            PiezoBucket {
                start_us: 0,
                min_mv: 20.0,
                q1_mv: 20.0,
                median_mv: 20.0,
                q3_mv: 20.0,
                max_mv: 20.0,
                samples: 1,
            };
            2
        ];
        for index in 0..6usize {
            early.push(PiezoBucket {
                start_us: index as u64 * PIEZO_BUCKET_US,
                min_mv: 20.0,
                q1_mv: 20.0,
                median_mv: 200.0,
                q3_mv: 200.0,
                max_mv: 200.0,
                samples: 1,
            });
        }
        assert!(bucket_onsets(&early).is_empty());
    }

    #[test]
    fn viewport_zoom_anchors_and_clamps_the_window() {
        let mut viewport = PiezoViewport::default();
        viewport.zoom_at(0, PIEZO_GRAPH_WINDOW_US, 0.5, 2.0);
        assert_eq!(viewport.zoom(), 2.0);
        assert_eq!(
            viewport.visible_window(0, PIEZO_GRAPH_WINDOW_US),
            (2_500_000, 7_500_000)
        );
        let mut edge = PiezoViewport::default();
        edge.zoom_at(0, PIEZO_GRAPH_WINDOW_US, 0.0, 2.0);
        assert_eq!(
            edge.visible_window(0, PIEZO_GRAPH_WINDOW_US),
            (0, 5_000_000)
        );
        let mut huge = PiezoViewport::default();
        huge.zoom_at(0, PIEZO_GRAPH_WINDOW_US, 0.5, 1e9);
        assert_eq!(huge.zoom(), PiezoViewport::MAX_ZOOM);
        let mut invalid = PiezoViewport::default();
        invalid.zoom_at(0, PIEZO_GRAPH_WINDOW_US, 0.5, f32::NAN);
        assert_eq!(invalid, PiezoViewport::default());
    }

    #[test]
    fn viewport_pan_clamps_and_show_range_sets_exact_span() {
        let mut viewport = PiezoViewport::default();
        viewport.zoom_at(0, PIEZO_GRAPH_WINDOW_US, 0.5, 2.0);
        viewport.pan_by(0, PIEZO_GRAPH_WINDOW_US, -10_000_000);
        assert_eq!(
            viewport.visible_window(0, PIEZO_GRAPH_WINDOW_US),
            (0, 5_000_000)
        );
        viewport.pan_by(0, PIEZO_GRAPH_WINDOW_US, 10_000_000);
        assert_eq!(
            viewport.visible_window(0, PIEZO_GRAPH_WINDOW_US),
            (5_000_000, PIEZO_GRAPH_WINDOW_US)
        );
        viewport.show_range(2_000_000, 4_000_000);
        assert_eq!(
            viewport.visible_window(0, PIEZO_GRAPH_WINDOW_US),
            (2_000_000, 4_000_000)
        );
        viewport.show_range(9_900_000, PIEZO_GRAPH_WINDOW_US);
        assert_eq!(viewport.zoom(), PiezoViewport::MAX_ZOOM);
        assert_eq!(
            viewport.visible_window(0, PIEZO_GRAPH_WINDOW_US).1,
            PIEZO_GRAPH_WINDOW_US
        );
        viewport.zoom_to_span(PIEZO_GRAPH_WINDOW_US);
        assert_eq!(viewport.zoom(), 1.0);
        assert_eq!(
            viewport.visible_window(0, PIEZO_GRAPH_WINDOW_US),
            (0, PIEZO_GRAPH_WINDOW_US)
        );
        viewport.reset();
        assert_eq!(viewport, PiezoViewport::default());
    }

    #[test]
    fn viewport_pan_is_safe_on_partial_and_degenerate_frames() {
        let mut viewport = PiezoViewport::default();
        viewport.zoom_at(0, 3_000_000, 0.5, 2.0);
        viewport.pan_by(0, 3_000_000, -1_000_000);
        assert_eq!(viewport.visible_window(0, 3_000_000), (0, 3_000_000));
        let mut degenerate = PiezoViewport::default();
        degenerate.pan_by(100, 100, 500);
        assert_eq!(degenerate.visible_window(100, 100), (100, 100));
        degenerate.zoom_at(100, 100, 0.5, 2.0);
        assert_eq!(degenerate, PiezoViewport::default());
    }

    #[test]
    fn plot_rect_pads_clamps_and_maps_fractions() {
        let rect = PlotRect::from_canvas(10.0, 20.0, 400.0, 300.0, 16.0, 0.75);
        assert_eq!(rect.left, 22.0);
        assert_eq!(rect.top, 32.0);
        assert_eq!(rect.width, 376.0);
        assert_eq!(rect.height, 276.0);
        assert_eq!(rect.x(-1.0), rect.left);
        assert_eq!(rect.y(2.0), rect.bottom());
        assert_eq!(rect.fraction_x(rect.left), Some(0.0));
        assert_eq!(rect.fraction_x(rect.right()), Some(1.0));
        assert_eq!(rect.fraction_x(f32::NAN), None);
        assert_eq!(rect.fraction_y(f32::NAN), None);
        let tiny = PlotRect::from_canvas(0.0, 0.0, 2.0, 2.0, 16.0, 0.75);
        assert_eq!(tiny.left, 1.0);
        assert_eq!(tiny.top, 1.0);
        assert_eq!(tiny.width, 1.0);
        assert_eq!(tiny.height, 1.0);
        let local = PlotRect::local(4.0, 5.0, 0.5, 0.0, 16.0);
        assert_eq!(local.width, 1.0);
        assert_eq!(local.height, 1.0);
    }

    #[test]
    fn value_axis_maps_clamps_and_survives_invalid_input() {
        let axis = ValueAxis::new(0.0, 100.0);
        assert_eq!(axis.fraction(100.0), 0.0);
        assert_eq!(axis.fraction(0.0), 1.0);
        assert_eq!(axis.fraction(50.0), 0.5);
        assert_eq!(axis.fraction(200.0), 0.0);
        assert_eq!(axis.fraction(-50.0), 1.0);
        assert_eq!(axis.fraction(f64::NAN), 0.5);
        let flat = ValueAxis::new(2.0, 2.0);
        assert!(flat.min < 2.0 && flat.max > 2.0);
        let invalid = ValueAxis::new(f64::NAN, f64::INFINITY);
        assert_eq!(invalid.min, -1.0);
        assert_eq!(invalid.max, 1.0);
        let plot = PlotRect::from_canvas(0.0, 0.0, 100.0, 80.0, 16.0, 0.6);
        assert_eq!(axis.y(plot, 100.0), plot.top);
        assert_eq!(axis.y(plot, 0.0), plot.bottom());
    }

    #[test]
    fn time_span_and_fraction_helpers_are_normalized_and_clamped() {
        let span = TimeSpan::normalized(50, 10);
        assert_eq!(span.start_us, 10);
        assert_eq!(span.end_us, 50);
        assert_eq!(span.span_us(), 40);
        assert!(span.contains(30));
        assert!(span.overlaps(&TimeSpan::normalized(40, 60)));
        assert!(!span.overlaps(&TimeSpan::normalized(51, 60)));
        assert_eq!(fraction_between(100, 200, 150), 0.5);
        assert_eq!(fraction_between(100, 200, 50), 0.0);
        assert_eq!(fraction_between(100, 200, 250), 1.0);
        assert_eq!(fraction_between(100, 100, 150), 0.0);
        assert_eq!(value_at_fraction(100, 200, 0.25), 125);
        assert_eq!(value_at_fraction(100, 200, f32::NAN), 100);
        assert_eq!(value_at_fraction(100, 200, 2.0), 200);
    }
}
