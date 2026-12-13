use native_stream_types::PiezoSample;
use std::{collections::VecDeque, sync::Arc};

pub const BUCKET_US: u64 = 10_000;
pub const BUCKET_COUNT: usize = 1_000;
pub const MAX_BUCKET_SAMPLES: usize = 4_096;
pub const GRAPH_WINDOW_US: u64 = BUCKET_US * BUCKET_COUNT as u64;
pub const ONSET_SIGMA_MULTIPLE: f64 = 6.0;
pub const ONSET_REARM_SIGMA_MULTIPLE: f64 = 2.0;
pub const ONSET_CONFIRM_BUCKETS: usize = 3;
pub const ONSET_SETTLE_US: u64 = 200_000;
pub const ADC_REFERENCE_MV: f32 = 3300.0;
pub const ADC_RAW_MAX: f32 = 65_535.0;
const MAD_MULTIPLIER: f64 = 1.4826;

pub fn pin_mv(raw: u16) -> f32 {
    f32::from(raw) / ADC_RAW_MAX * ADC_REFERENCE_MV
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PiezoBucket {
    pub start_us: u64,
    pub min_mv: f32,
    pub q1_mv: f32,
    pub median_mv: f32,
    pub q3_mv: f32,
    pub max_mv: f32,
    pub samples: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PiezoSignalStats {
    pub median_mv: f32,
    pub min_mv: f32,
    pub max_mv: f32,
    pub samples: usize,
    pub duration_s: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PiezoSignalFrame {
    pub sequence: u64,
    pub window_start_us: u64,
    pub window_end_us: u64,
    pub buckets: Vec<PiezoBucket>,
    pub stats: PiezoSignalStats,
    pub onsets: Vec<usize>,
}

fn median_f32(values: &[f32]) -> f32 {
    let mut sorted = values.to_vec();
    sorted.sort_by(|left, right| left.total_cmp(right));
    let middle = sorted.len() / 2;
    if sorted.len().is_multiple_of(2) {
        (sorted[middle - 1] + sorted[middle]) / 2.0
    } else {
        sorted[middle]
    }
}

fn median_f64(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(|left, right| left.total_cmp(right));
    let middle = sorted.len() / 2;
    if sorted.len().is_multiple_of(2) {
        (sorted[middle - 1] + sorted[middle]) / 2.0
    } else {
        sorted[middle]
    }
}

fn quantile(sorted: &[f32], fraction: f32) -> f32 {
    let index = (fraction * (sorted.len() - 1) as f32).round() as usize;
    sorted[index.min(sorted.len() - 1)]
}

struct BucketAccum {
    start_us: u64,
    values_mv: Vec<f32>,
}

#[derive(Default)]
pub struct PiezoSignalBuilder {
    current: Option<BucketAccum>,
    ring: VecDeque<PiezoBucket>,
    sequence: u64,
    last_published_bucket_start: Option<u64>,
}

impl PiezoSignalBuilder {
    pub fn push(&mut self, sample: &PiezoSample) {
        let start_us = sample.device_us - sample.device_us % BUCKET_US;
        let fresh = BucketAccum {
            start_us,
            values_mv: vec![pin_mv(sample.raw)],
        };
        match self.current.take() {
            None => self.current = Some(fresh),
            Some(mut current) if start_us == current.start_us => {
                if current.values_mv.len() < MAX_BUCKET_SAMPLES {
                    current.values_mv.push(pin_mv(sample.raw));
                }
                self.current = Some(current);
            }
            Some(current) if start_us > current.start_us => {
                self.ring.push_back(Self::finalize(&current));
                while self.ring.len() >= BUCKET_COUNT {
                    self.ring.pop_front();
                }
                self.current = Some(fresh);
            }
            Some(_) => {
                self.ring.clear();
                self.current = Some(fresh);
            }
        }
    }

    fn finalize(accum: &BucketAccum) -> PiezoBucket {
        let mut sorted = accum.values_mv.clone();
        sorted.sort_by(|left, right| left.total_cmp(right));
        PiezoBucket {
            start_us: accum.start_us,
            min_mv: sorted[0],
            q1_mv: quantile(&sorted, 0.25),
            median_mv: median_f32(&sorted),
            q3_mv: quantile(&sorted, 0.75),
            max_mv: sorted[sorted.len() - 1],
            samples: sorted.len(),
        }
    }

    pub fn publish(&mut self) -> Option<Arc<PiezoSignalFrame>> {
        let last_finalized = self.ring.back()?.start_us;
        if self.last_published_bucket_start == Some(last_finalized) {
            return None;
        }
        let window_end = last_finalized + BUCKET_US;
        let window_start = window_end.saturating_sub(GRAPH_WINDOW_US);
        let buckets: Vec<PiezoBucket> = self
            .ring
            .iter()
            .copied()
            .filter(|bucket| bucket.start_us >= window_start)
            .collect();
        self.last_published_bucket_start = Some(last_finalized);
        self.sequence = self.sequence.wrapping_add(1);
        let stats = Self::stats(&buckets);
        let onsets = Self::bucket_onsets(&buckets);
        Some(Arc::new(PiezoSignalFrame {
            sequence: self.sequence,
            window_start_us: window_start,
            window_end_us: window_end,
            buckets,
            stats,
            onsets,
        }))
    }

    fn stats(buckets: &[PiezoBucket]) -> PiezoSignalStats {
        let medians: Vec<f32> = buckets.iter().map(|bucket| bucket.median_mv).collect();
        PiezoSignalStats {
            median_mv: median_f32(&medians),
            min_mv: buckets
                .iter()
                .map(|bucket| bucket.min_mv)
                .fold(f32::MAX, f32::min),
            max_mv: buckets
                .iter()
                .map(|bucket| bucket.max_mv)
                .fold(f32::MIN, f32::max),
            samples: buckets.iter().map(|bucket| bucket.samples).sum(),
            duration_s: match (buckets.first(), buckets.last()) {
                (Some(first), Some(last)) => {
                    (last.start_us + BUCKET_US - first.start_us) as f64 / 1_000_000.0
                }
                _ => 0.0,
            },
        }
    }

    fn bucket_onsets(buckets: &[PiezoBucket]) -> Vec<usize> {
        if buckets.len() < ONSET_CONFIRM_BUCKETS {
            return Vec::new();
        }
        let values: Vec<f64> = buckets
            .iter()
            .map(|bucket| f64::from(bucket.median_mv))
            .collect();
        let median = median_f64(&values);
        let deviations: Vec<f64> = values.iter().map(|value| (value - median).abs()).collect();
        let mad = median_f64(&deviations);
        let (threshold, rearm_threshold) = if mad > 0.0 {
            (
                ONSET_SIGMA_MULTIPLE * MAD_MULTIPLIER * mad,
                ONSET_REARM_SIGMA_MULTIPLE * MAD_MULTIPLIER * mad,
            )
        } else {
            let max_deviation = deviations.iter().copied().fold(0.0f64, f64::max);
            if max_deviation <= 0.0 {
                return Vec::new();
            }
            (max_deviation * 0.5, max_deviation * 0.25)
        };
        let first_us = buckets.first().map_or(0, |bucket| bucket.start_us);
        let mut onsets = Vec::new();
        let mut run_start: Option<usize> = None;
        let mut armed = true;
        for (index, bucket) in buckets.iter().enumerate() {
            if bucket.start_us.saturating_sub(first_us) < ONSET_SETTLE_US {
                run_start = None;
                continue;
            }
            let deviation = (values[index] - median).abs();
            if deviation > threshold {
                if armed {
                    if run_start.is_none() {
                        run_start = Some(index);
                    }
                    if index - run_start.unwrap() + 1 >= ONSET_CONFIRM_BUCKETS {
                        onsets.push(run_start.unwrap());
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
}

#[derive(Clone, Copy, Debug, PartialEq)]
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
    pub const MIN_SELECTION_US: u64 = 10 * BUCKET_US;

    pub fn zoom(&self) -> f32 {
        match self {
            Self::Live { zoom } | Self::Anchored { zoom, .. } => *zoom,
        }
    }

    fn anchored_end_us(&self) -> Option<u64> {
        match self {
            Self::Live { .. } => None,
            Self::Anchored { end_us, .. } => Some(*end_us),
        }
    }

    pub fn visible_span_us(&self) -> u64 {
        (((GRAPH_WINDOW_US as f32) / self.zoom().clamp(1.0, Self::MAX_ZOOM)).round() as u64)
            .max(BUCKET_US)
    }

    pub fn visible_window(&self, frame_start_us: u64, frame_end_us: u64) -> (u64, u64) {
        let frame_span = frame_end_us.saturating_sub(frame_start_us);
        let span = self.visible_span_us().min(frame_span.max(BUCKET_US));
        if frame_span <= span {
            return (frame_start_us, frame_end_us);
        }
        let end = self
            .anchored_end_us()
            .unwrap_or(frame_end_us)
            .clamp(frame_start_us + span, frame_end_us);
        (end - span, end)
    }

    pub fn zoom_at(&mut self, frame_start_us: u64, frame_end_us: u64, fraction: f32, factor: f32) {
        let (start, end) = self.visible_window(frame_start_us, frame_end_us);
        let fraction = fraction.clamp(0.0, 1.0);
        let anchor = start as f64 + f64::from(fraction) * (end - start) as f64;
        let zoom = (self.zoom() * factor).clamp(1.0, Self::MAX_ZOOM);
        if zoom <= 1.0 {
            *self = Self::Live { zoom: 1.0 };
            return;
        }
        let span = ((GRAPH_WINDOW_US as f32) / zoom).round() as f64;
        let new_end = anchor + (1.0 - f64::from(fraction)) * span;
        *self = Self::Anchored {
            zoom,
            end_us: new_end.round().clamp(0.0, u64::MAX as f64) as u64,
        };
    }

    pub fn pan_by(&mut self, frame_start_us: u64, frame_end_us: u64, delta_us: i64) {
        let (_, end) = self.visible_window(frame_start_us, frame_end_us);
        let frame_span = frame_end_us.saturating_sub(frame_start_us);
        let span = self.visible_span_us().min(frame_span.max(BUCKET_US));
        let next =
            (end as i64 + delta_us).clamp((frame_start_us + span) as i64, frame_end_us as i64);
        *self = Self::Anchored {
            zoom: self.zoom(),
            end_us: next.max(0) as u64,
        };
    }

    pub fn zoom_to_span(&mut self, span_us: u64) {
        let zoom = ((GRAPH_WINDOW_US as f32) / span_us.max(1) as f32).clamp(1.0, Self::MAX_ZOOM);
        *self = Self::Live { zoom };
    }

    pub fn show_range(&mut self, start_us: u64, end_us: u64) {
        let span = end_us.saturating_sub(start_us).max(1) as f32;
        let zoom = ((GRAPH_WINDOW_US as f32) / span).clamp(1.0, Self::MAX_ZOOM);
        *self = Self::Anchored { zoom, end_us };
    }

    pub fn reset(&mut self) {
        *self = Self::Live { zoom: 1.0 };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(device_us: u64, mv: f32) -> PiezoSample {
        PiezoSample {
            device_us,
            raw: (mv / ADC_REFERENCE_MV * ADC_RAW_MAX).round() as u16,
            host_mono_ns: device_us * 1_000,
        }
    }

    fn push_ms(builder: &mut PiezoSignalBuilder, start_ms: u64, count: u64, mv: f32) {
        for offset in 0..count {
            builder.push(&sample((start_ms + offset) * 1_000, mv));
        }
    }

    #[test]
    fn buckets_report_exact_quantiles_and_window_stats() {
        let mut builder = PiezoSignalBuilder::default();
        for (index, mv) in [10.0, 20.0, 30.0, 40.0].into_iter().enumerate() {
            builder.push(&sample(index as u64 * 1_000, mv));
        }
        builder.push(&sample(BUCKET_US, 100.0));
        let frame = builder.publish().expect("first publish");
        assert_eq!(frame.buckets.len(), 1);
        let first = frame.buckets[0];
        assert!((first.min_mv - 10.0).abs() < 1.0);
        assert!((first.q1_mv - 20.0).abs() < 1.0);
        assert!((first.median_mv - 25.0).abs() < 1.0);
        assert!((first.q3_mv - 30.0).abs() < 1.0);
        assert!((first.max_mv - 40.0).abs() < 1.0);
        assert_eq!(first.samples, 4);
        assert_eq!(frame.stats.samples, 4);
        assert!((frame.stats.max_mv - 40.0).abs() < 1.0);
        assert!((frame.stats.duration_s - 0.01).abs() < 1e-9);
        assert_eq!(frame.window_end_us, BUCKET_US);
    }

    #[test]
    fn publish_repeats_only_when_the_latest_bucket_advances() {
        let mut builder = PiezoSignalBuilder::default();
        builder.push(&sample(0, 20.0));
        assert!(builder.publish().is_none());
        builder.push(&sample(BUCKET_US, 22.0));
        let first = builder.publish().expect("first publish");
        assert_eq!(first.sequence, 1);
        assert_eq!(first.buckets.len(), 1);
        assert!(builder.publish().is_none());
        builder.push(&sample(2 * BUCKET_US, 23.0));
        let second = builder.publish().expect("publish after rollover");
        assert_eq!(second.sequence, 2);
        assert_eq!(second.buckets.len(), 2);
    }

    #[test]
    fn old_buckets_leave_the_ten_second_window() {
        let mut builder = PiezoSignalBuilder::default();
        builder.push(&sample(0, 10.0));
        builder.push(&sample(GRAPH_WINDOW_US + BUCKET_US, 30.0));
        builder.push(&sample(GRAPH_WINDOW_US + 2 * BUCKET_US, 30.0));
        let frame = builder.publish().expect("publish after gap");
        assert_eq!(frame.buckets.len(), 1);
        assert_eq!(frame.buckets[0].start_us, GRAPH_WINDOW_US + BUCKET_US);
        assert_eq!(frame.stats.samples, 1);
    }

    #[test]
    fn onset_requires_three_consecutive_excursions_after_settling() {
        let mut builder = PiezoSignalBuilder::default();
        for bucket in 0..50u64 {
            let mv = if bucket % 2 == 0 { 19.0 } else { 21.0 };
            push_ms(&mut builder, bucket * 10, 10, mv);
        }
        for bucket in 50..53u64 {
            push_ms(&mut builder, bucket * 10, 10, 300.0);
        }
        push_ms(&mut builder, 530, 10, 20.0);
        let frame = builder.publish().expect("publish with onset");
        assert_eq!(frame.onsets, vec![50]);
    }

    #[test]
    fn viewport_zoom_anchors_the_focused_fraction() {
        let mut viewport = PiezoViewport::default();
        viewport.zoom_at(0, GRAPH_WINDOW_US, 0.5, 2.0);
        assert_eq!(
            viewport.visible_window(0, GRAPH_WINDOW_US),
            (2_500_000, 7_500_000)
        );
        let mut edge = PiezoViewport::default();
        edge.zoom_at(0, GRAPH_WINDOW_US, 0.0, 2.0);
        assert_eq!(edge.visible_window(0, GRAPH_WINDOW_US), (0, 5_000_000));
    }

    #[test]
    fn viewport_pan_clamps_to_the_frame() {
        let mut viewport = PiezoViewport::default();
        viewport.zoom_at(0, GRAPH_WINDOW_US, 0.5, 2.0);
        viewport.pan_by(0, GRAPH_WINDOW_US, -10_000_000);
        assert_eq!(viewport.visible_window(0, GRAPH_WINDOW_US), (0, 5_000_000));
        viewport.pan_by(0, GRAPH_WINDOW_US, 10_000_000);
        assert_eq!(
            viewport.visible_window(0, GRAPH_WINDOW_US),
            (5_000_000, GRAPH_WINDOW_US)
        );
    }

    #[test]
    fn viewport_show_range_zooms_exactly_to_the_range() {
        let mut viewport = PiezoViewport::default();
        viewport.show_range(2_000_000, 4_000_000);
        assert_eq!(
            viewport.visible_window(0, GRAPH_WINDOW_US),
            (2_000_000, 4_000_000)
        );
        viewport.show_range(9_900_000, GRAPH_WINDOW_US);
        assert_eq!(viewport.zoom(), PiezoViewport::MAX_ZOOM);
        assert_eq!(
            viewport.visible_window(0, GRAPH_WINDOW_US).1,
            GRAPH_WINDOW_US
        );
    }

    #[test]
    fn viewport_pan_is_safe_on_a_partial_frame() {
        let mut viewport = PiezoViewport::default();
        viewport.zoom_at(0, 3_000_000, 0.5, 2.0);
        viewport.pan_by(0, 3_000_000, -1_000_000);
        assert_eq!(viewport.visible_window(0, 3_000_000), (0, 3_000_000));
    }

    #[test]
    fn bucket_samples_are_capped() {
        let mut builder = PiezoSignalBuilder::default();
        for index in 0..(MAX_BUCKET_SAMPLES as u64 + 100) {
            builder.push(&sample(index, 20.0));
        }
        builder.push(&sample(BUCKET_US, 20.0));
        let frame = builder.publish().expect("publish capped bucket");
        assert_eq!(frame.buckets[0].samples, MAX_BUCKET_SAMPLES);
        assert_eq!(frame.stats.samples, MAX_BUCKET_SAMPLES);
    }

    #[test]
    fn onset_detects_a_spike_from_a_flat_baseline() {
        let mut builder = PiezoSignalBuilder::default();
        for bucket in 0..50u64 {
            push_ms(&mut builder, bucket * 10, 10, 20.0);
        }
        for bucket in 50..53u64 {
            push_ms(&mut builder, bucket * 10, 10, 300.0);
        }
        push_ms(&mut builder, 530, 10, 20.0);
        let frame = builder.publish().expect("publish flat-baseline spike");
        assert_eq!(frame.onsets, vec![50]);
    }
}
