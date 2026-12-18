#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct StackedSparklineBucket {
    pub positive: u64,
    pub negative: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct StackedSparklineScale {
    maximum: u64,
}

impl StackedSparklineScale {
    pub(crate) fn measure(buckets: &[StackedSparklineBucket]) -> Self {
        Self {
            maximum: buckets
                .iter()
                .map(|bucket| bucket.positive.saturating_add(bucket.negative))
                .max()
                .unwrap_or(0),
        }
    }

    pub(crate) fn is_empty(self) -> bool {
        self.maximum == 0
    }

    pub(crate) fn fractions(self, bucket: StackedSparklineBucket) -> (f32, f32) {
        if self.maximum == 0 {
            return (0.0, 0.0);
        }
        let positive = bucket.positive.min(self.maximum) as f32 / self.maximum as f32;
        let negative = bucket.negative.min(self.maximum) as f32 / self.maximum as f32;
        (positive, negative)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct QuantileBandBucket {
    pub min: f32,
    pub q1: f32,
    pub median: f32,
    pub q3: f32,
    pub max: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct QuantileBandFractions {
    pub min: f32,
    pub max: f32,
    pub q1: f32,
    pub q3: f32,
    pub median: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct QuantileBandScale {
    min: f32,
    max: f32,
}

impl QuantileBandScale {
    pub(crate) fn measure(buckets: &[QuantileBandBucket]) -> Option<Self> {
        if buckets.is_empty() {
            return None;
        }
        let mut y_min = f32::INFINITY;
        let mut y_max = f32::NEG_INFINITY;
        for bucket in buckets {
            for value in [bucket.min, bucket.q1, bucket.median, bucket.q3, bucket.max] {
                if value.is_finite() {
                    y_min = y_min.min(value);
                    y_max = y_max.max(value);
                }
            }
        }
        (y_min.is_finite() && y_max.is_finite()).then_some(Self {
            min: y_min,
            max: y_max,
        })
    }

    pub(crate) fn fractions(self, bucket: QuantileBandBucket) -> QuantileBandFractions {
        let span = (self.max - self.min).max(0.001);
        let fraction = |value: f32| ((value - self.min) / span).clamp(0.0, 1.0);
        QuantileBandFractions {
            min: fraction(bucket.min),
            max: fraction(bucket.max),
            q1: fraction(bucket.q1),
            q3: fraction(bucket.q3),
            median: fraction(bucket.median),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stacked_sparkline_scale_normalizes_by_largest_bucket() {
        let buckets = [
            StackedSparklineBucket {
                positive: 6,
                negative: 4,
            },
            StackedSparklineBucket {
                positive: 2,
                negative: 1,
            },
        ];
        let scale = StackedSparklineScale::measure(&buckets);
        assert!(!scale.is_empty());
        assert_eq!(
            scale.fractions(*buckets.first().expect("first bucket")),
            (0.6, 0.4)
        );
        assert_eq!(
            scale.fractions(*buckets.get(1).expect("second bucket")),
            (0.2, 0.1)
        );
        assert!(StackedSparklineScale::measure(&[]).is_empty());
        assert!(
            StackedSparklineScale::measure(&[StackedSparklineBucket {
                positive: 0,
                negative: 0
            }])
            .is_empty()
        );
    }

    #[test]
    fn quantile_band_scale_uses_finite_bounds_and_clamps_fractions() {
        let buckets = [
            QuantileBandBucket {
                min: 10.0,
                q1: 20.0,
                median: 30.0,
                q3: 40.0,
                max: 50.0,
            },
            QuantileBandBucket {
                min: 20.0,
                q1: 20.0,
                median: 30.0,
                q3: 30.0,
                max: 40.0,
            },
        ];
        let scale = QuantileBandScale::measure(&buckets).expect("finite scale");
        let first = scale.fractions(*buckets.first().expect("first quantile bucket"));
        assert_eq!(first.min, 0.0);
        assert_eq!(first.max, 1.0);
        assert_eq!(first.median, 0.5);
        let flat = QuantileBandScale::measure(&[QuantileBandBucket {
            min: f32::NAN,
            q1: f32::NAN,
            median: f32::NAN,
            q3: f32::NAN,
            max: f32::NAN,
        }]);
        assert!(flat.is_none());
        assert!(QuantileBandScale::measure(&[]).is_none());
    }
}
