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

pub(super) fn sort_samples(values: &mut [f32]) {
    values.sort_by(|left, right| left.total_cmp(right));
}

fn sort_scalars(values: &mut [f64]) {
    values.sort_by(|left, right| left.total_cmp(right));
}

fn median_sorted_f32(sorted: &[f32]) -> f32 {
    let len = sorted.len();
    if len == 0 {
        return f32::NAN;
    }
    let middle = len / 2;
    if len.is_multiple_of(2) {
        let left = sorted.get(middle - 1).copied().unwrap_or(f32::NAN);
        let right = sorted.get(middle).copied().unwrap_or(f32::NAN);
        (left + right) / 2.0
    } else {
        sorted.get(middle).copied().unwrap_or(f32::NAN)
    }
}

fn median_sorted_f64(sorted: &[f64]) -> f64 {
    let len = sorted.len();
    if len == 0 {
        return f64::NAN;
    }
    let middle = len / 2;
    if len.is_multiple_of(2) {
        let left = sorted.get(middle - 1).copied().unwrap_or(f64::NAN);
        let right = sorted.get(middle).copied().unwrap_or(f64::NAN);
        (left + right) / 2.0
    } else {
        sorted.get(middle).copied().unwrap_or(f64::NAN)
    }
}

fn quantile_sorted(sorted: &[f32], fraction: f32) -> f32 {
    let last = sorted.len().saturating_sub(1);
    if sorted.is_empty() {
        return f32::NAN;
    }
    let index = (fraction * last as f32).round() as usize;
    sorted.get(index.min(last)).copied().unwrap_or(f32::NAN)
}

pub(super) fn bucket_from_sorted(start_us: u64, sorted: &[f32]) -> PiezoBucket {
    let min_mv = sorted.first().copied().unwrap_or(f32::NAN);
    let max_mv = sorted.last().copied().unwrap_or(min_mv);
    PiezoBucket {
        start_us,
        min_mv,
        q1_mv: quantile_sorted(sorted, 0.25),
        median_mv: median_sorted_f32(sorted),
        q3_mv: quantile_sorted(sorted, 0.75),
        max_mv,
        samples: sorted.len(),
    }
}

pub(super) fn signal_stats(buckets: &[PiezoBucket]) -> PiezoSignalStats {
    let mut medians: Vec<f32> = buckets.iter().map(|bucket| bucket.median_mv).collect();
    sort_samples(&mut medians);
    PiezoSignalStats {
        median_mv: median_sorted_f32(&medians),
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

pub(super) fn bucket_onsets(buckets: &[PiezoBucket]) -> Vec<usize> {
    if buckets.len() < ONSET_CONFIRM_BUCKETS {
        return Vec::new();
    }
    let values: Vec<f64> = buckets
        .iter()
        .map(|bucket| f64::from(bucket.median_mv))
        .collect();
    let mut sorted_values = values.clone();
    sort_scalars(&mut sorted_values);
    let median = median_sorted_f64(&sorted_values);
    let deviations: Vec<f64> = values.iter().map(|value| (value - median).abs()).collect();
    let mut sorted_deviations = deviations.clone();
    sort_scalars(&mut sorted_deviations);
    let mad = median_sorted_f64(&sorted_deviations);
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
    for (index, (bucket, value)) in buckets.iter().zip(values.iter()).enumerate() {
        if bucket.start_us.saturating_sub(first_us) < ONSET_SETTLE_US {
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
                if index - start + 1 >= ONSET_CONFIRM_BUCKETS {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorted_quantiles_match_linear_nearest_indices() {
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
        let odd_bucket = bucket_from_sorted(BUCKET_US, &odd);
        assert_eq!(odd_bucket.median_mv, 20.0);
        assert_eq!(odd_bucket.q1_mv, 20.0);
        assert_eq!(odd_bucket.q3_mv, 30.0);
        let empty = bucket_from_sorted(0, &[]);
        assert_eq!(empty.samples, 0);
        assert!(empty.min_mv.is_nan());
    }

    #[test]
    fn window_stats_use_bucket_medians_without_extra_clones() {
        let buckets = [
            bucket_from_sorted(0, &[10.0, 20.0]),
            bucket_from_sorted(BUCKET_US, &[30.0, 50.0]),
        ];
        let stats = signal_stats(&buckets);
        assert_eq!(stats.median_mv, 27.5);
        assert_eq!(stats.min_mv, 10.0);
        assert_eq!(stats.max_mv, 50.0);
        assert_eq!(stats.samples, 4);
        assert!((stats.duration_s - 0.02).abs() < 1e-9);
        let empty = signal_stats(&[]);
        assert_eq!(empty.samples, 0);
        assert_eq!(empty.duration_s, 0.0);
    }

    #[test]
    fn onset_detection_arms_rearms_and_requires_confirmation_without_unwrap() {
        let mut buckets = Vec::new();
        for index in 0..80usize {
            let median_mv = match index {
                30..=32 | 50..=52 => 80.0,
                _ => 20.0,
            };
            buckets.push(PiezoBucket {
                start_us: index as u64 * BUCKET_US,
                min_mv: median_mv,
                q1_mv: median_mv,
                median_mv,
                q3_mv: median_mv,
                max_mv: median_mv,
                samples: 1,
            });
        }
        assert_eq!(bucket_onsets(&buckets), vec![30, 50]);
        assert!(
            bucket_onsets(buckets.get(..2).expect("first two buckets")).is_empty()
        );
        let mut flat = buckets.clone();
        for bucket in &mut flat {
            bucket.median_mv = 20.0;
            bucket.min_mv = 20.0;
            bucket.q1_mv = 20.0;
            bucket.q3_mv = 20.0;
            bucket.max_mv = 20.0;
        }
        assert!(bucket_onsets(&flat).is_empty());
    }

    #[test]
    fn pin_mv_maps_full_scale_to_reference_voltage() {
        assert_eq!(pin_mv(0), 0.0);
        assert!((pin_mv(u16::MAX) - ADC_REFERENCE_MV).abs() < 1e-3);
    }
}
