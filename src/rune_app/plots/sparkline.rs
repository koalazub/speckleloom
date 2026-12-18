use std::sync::Arc;

use rune::{El, Shape, canvas_with, col, el, text};

use crate::rune_ui::Palette;

use super::math::{
    MAX_PLOT_BUCKETS, PlotRect, clamp_f32, clamp_unit, sanitize_dimension, sanitize_rem,
};
use super::style::{
    PLOT_SURFACE_RADIUS_REM, QUANTILE_MEDIAN_HEIGHT_REM, SPARKLINE_BAR_MIN_HEIGHT_REM,
    SPARKLINE_BAR_RADIUS_REM, SPARKLINE_GAP_REM, SPARKLINE_HEIGHT_REM, SPARKLINE_PADDING_REM,
    chart_surface_shape, push_rect, push_rounded_rect,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StackedSparklineBucket {
    pub positive: u64,
    pub negative: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StackedSparklineScale {
    maximum: u64,
}

impl StackedSparklineScale {
    pub fn measure(buckets: &[StackedSparklineBucket]) -> Self {
        let maximum = buckets
            .iter()
            .take(MAX_PLOT_BUCKETS)
            .map(|bucket| bucket.positive.saturating_add(bucket.negative))
            .max()
            .unwrap_or(0);
        Self { maximum }
    }

    pub fn is_empty(self) -> bool {
        self.maximum == 0
    }

    pub fn maximum(self) -> u64 {
        self.maximum
    }

    pub fn fractions(self, bucket: StackedSparklineBucket) -> (f32, f32) {
        if self.maximum == 0 {
            return (0.0, 0.0);
        }
        let maximum = self.maximum as f64;
        let positive = (bucket.positive.min(self.maximum) as f64 / maximum) as f32;
        let negative = (bucket.negative.min(self.maximum) as f64 / maximum) as f32;
        (clamp_unit(positive), clamp_unit(negative))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct QuantileBandBucket {
    pub min: f32,
    pub q1: f32,
    pub median: f32,
    pub q3: f32,
    pub max: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct QuantileBandFractions {
    pub min: f32,
    pub max: f32,
    pub q1: f32,
    pub q3: f32,
    pub median: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct QuantileBandScale {
    min: f32,
    max: f32,
}

impl QuantileBandScale {
    pub fn measure(buckets: &[QuantileBandBucket]) -> Option<Self> {
        if buckets.is_empty() {
            return None;
        }
        let mut y_min = f32::INFINITY;
        let mut y_max = f32::NEG_INFINITY;
        for bucket in buckets.iter().take(MAX_PLOT_BUCKETS) {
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

    pub fn fractions(self, bucket: QuantileBandBucket) -> QuantileBandFractions {
        let span = (self.max - self.min).max(0.001);
        let fraction = |value: f32| {
            if value.is_finite() {
                clamp_unit((value - self.min) / span)
            } else {
                0.0
            }
        };
        QuantileBandFractions {
            min: fraction(bucket.min),
            max: fraction(bucket.max),
            q1: fraction(bucket.q1),
            q3: fraction(bucket.q3),
            median: fraction(bucket.median),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SparklineData {
    pub stacked: Vec<StackedSparklineBucket>,
    pub quantile: Vec<QuantileBandBucket>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SparklineState {
    data: Arc<SparklineData>,
}

impl SparklineState {
    pub fn data(&self) -> &SparklineData {
        &self.data
    }

    pub fn data_arc(&self) -> Arc<SparklineData> {
        Arc::clone(&self.data)
    }

    pub fn set_stacked(&mut self, buckets: &[StackedSparklineBucket]) -> bool {
        let bounded = bound_stacked(buckets);
        if self.data.stacked == bounded {
            return false;
        }
        let mut next = (*self.data).clone();
        next.stacked = bounded;
        self.data = Arc::new(next);
        true
    }

    pub fn set_quantile(&mut self, buckets: &[QuantileBandBucket]) -> bool {
        let bounded = bound_quantile(buckets);
        if self.data.quantile == bounded {
            return false;
        }
        let mut next = (*self.data).clone();
        next.quantile = bounded;
        self.data = Arc::new(next);
        true
    }
}

fn bound_stacked(buckets: &[StackedSparklineBucket]) -> Vec<StackedSparklineBucket> {
    let skip = buckets.len().saturating_sub(MAX_PLOT_BUCKETS);
    buckets.iter().skip(skip).copied().collect()
}

fn bound_quantile(buckets: &[QuantileBandBucket]) -> Vec<QuantileBandBucket> {
    let skip = buckets.len().saturating_sub(MAX_PLOT_BUCKETS);
    buckets.iter().skip(skip).copied().collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SparklineKind {
    Stacked,
    Quantile,
}

pub fn sparkline_shape(
    data: &SparklineData,
    kind: SparklineKind,
    width: f32,
    height: f32,
    rem: f32,
    palette: Palette,
) -> Shape {
    let rem = sanitize_rem(rem);
    let width = sanitize_dimension(width, rem);
    let height = sanitize_dimension(height, rem);
    let shape = chart_surface_shape(width, height, rem, palette);
    let plot = PlotRect::from_canvas(0.0, 0.0, width, height, rem, SPARKLINE_PADDING_REM);
    match kind {
        SparklineKind::Stacked => {
            paint_stacked_sparkline(data.stacked.as_slice(), shape, plot, rem, palette)
        }
        SparklineKind::Quantile => {
            paint_quantile_band(data.quantile.as_slice(), shape, plot, rem, palette)
        }
    }
}

pub fn stacked_sparkline_shape(
    buckets: &[StackedSparklineBucket],
    width: f32,
    height: f32,
    rem: f32,
    palette: Palette,
) -> Shape {
    let rem = sanitize_rem(rem);
    let width = sanitize_dimension(width, rem);
    let height = sanitize_dimension(height, rem);
    let shape = chart_surface_shape(width, height, rem, palette);
    let plot = PlotRect::from_canvas(0.0, 0.0, width, height, rem, SPARKLINE_PADDING_REM);
    paint_stacked_sparkline(buckets, shape, plot, rem, palette)
}

pub fn quantile_band_shape(
    buckets: &[QuantileBandBucket],
    width: f32,
    height: f32,
    rem: f32,
    palette: Palette,
) -> Shape {
    let rem = sanitize_rem(rem);
    let width = sanitize_dimension(width, rem);
    let height = sanitize_dimension(height, rem);
    let shape = chart_surface_shape(width, height, rem, palette);
    let plot = PlotRect::from_canvas(0.0, 0.0, width, height, rem, SPARKLINE_PADDING_REM);
    paint_quantile_band(buckets, shape, plot, rem, palette)
}

fn paint_stacked_sparkline(
    buckets: &[StackedSparklineBucket],
    mut shape: Shape,
    plot: PlotRect,
    rem: f32,
    palette: Palette,
) -> Shape {
    let scale = StackedSparklineScale::measure(buckets);
    if buckets.is_empty() || scale.is_empty() {
        return shape;
    }
    let count = buckets.len().min(MAX_PLOT_BUCKETS).max(1);
    let slot_width = plot.width / count as f32;
    let gap = (rem * SPARKLINE_GAP_REM).min(slot_width * 0.25);
    let available = (plot.width - gap * (count.saturating_sub(1)) as f32).max(0.0);
    let column_width = available / count as f32;
    let min_height = rem * SPARKLINE_BAR_MIN_HEIGHT_REM;
    let radius = rem * SPARKLINE_BAR_RADIUS_REM;
    let on_color = Palette::color(palette.event_on);
    let off_color = Palette::color(palette.event_off);
    for (index, bucket) in buckets.iter().take(count).enumerate() {
        let (positive, negative) = scale.fractions(*bucket);
        let mut negative_height = if bucket.negative > 0 {
            negative * plot.height
        } else {
            0.0
        };
        let mut positive_height = if bucket.positive > 0 {
            positive * plot.height
        } else {
            0.0
        };
        if negative_height > 0.0 {
            negative_height = negative_height.max(min_height).min(plot.height);
        }
        if positive_height > 0.0 {
            positive_height = positive_height.max(min_height).min(plot.height);
        }
        let total = negative_height + positive_height;
        if total > plot.height && total > 0.0 {
            let scale_down = plot.height / total;
            negative_height *= scale_down;
            positive_height *= scale_down;
        }
        if column_width <= 0.0 {
            continue;
        }
        let x = plot.left + index as f32 * (column_width + gap);
        let bottom = plot.bottom();
        if negative_height > 0.0 {
            shape = push_rounded_rect(
                shape,
                x,
                bottom - negative_height,
                column_width,
                negative_height,
                radius,
                off_color,
            );
        }
        if positive_height > 0.0 {
            shape = push_rounded_rect(
                shape,
                x,
                bottom - negative_height - positive_height,
                column_width,
                positive_height,
                radius,
                on_color,
            );
        }
    }
    shape
}

fn paint_quantile_band(
    buckets: &[QuantileBandBucket],
    mut shape: Shape,
    plot: PlotRect,
    rem: f32,
    palette: Palette,
) -> Shape {
    let Some(scale) = QuantileBandScale::measure(buckets) else {
        return shape;
    };
    let count = buckets.len().min(MAX_PLOT_BUCKETS).max(1);
    let slot_width = plot.width / count as f32;
    let gap = (rem * SPARKLINE_GAP_REM).min(slot_width * 0.25);
    let available = (plot.width - gap * (count.saturating_sub(1)) as f32).max(0.0);
    let column_width = available / count as f32;
    if column_width <= 0.0 {
        return shape;
    }
    let min_height = rem * super::style::HAIRLINE_REM;
    let accent = Palette::color(palette.accent);
    let median_height = rem * QUANTILE_MEDIAN_HEIGHT_REM;
    for (index, bucket) in buckets.iter().take(count).enumerate() {
        let band = scale.fractions(*bucket);
        let x = plot.left + index as f32 * (column_width + gap);
        let min_fraction = clamp_unit(band.min.min(band.max));
        let max_fraction = clamp_unit(band.max.max(band.min));
        let band_bottom = plot.bottom() - min_fraction * plot.height;
        let band_top = plot.bottom() - max_fraction * plot.height;
        let band_height = (band_bottom - band_top).max(min_height);
        shape = push_rect(
            shape,
            x,
            clamp_f32(
                band_top,
                plot.top,
                (plot.bottom() - band_height).max(plot.top),
            ),
            column_width,
            band_height.min(plot.height),
            accent.alpha(0.18),
        );
        let q1_fraction = clamp_unit(band.q1);
        let q3_fraction = clamp_unit(band.q3);
        let q_bottom = plot.bottom() - q1_fraction.min(q3_fraction) * plot.height;
        let q_top = plot.bottom() - q1_fraction.max(q3_fraction) * plot.height;
        let q_height = (q_bottom - q_top).max(min_height);
        shape = push_rect(
            shape,
            x,
            clamp_f32(q_top, plot.top, (plot.bottom() - q_height).max(plot.top)),
            column_width,
            q_height.min(plot.height),
            accent.alpha(0.38),
        );
        let median_y = plot.bottom() - clamp_unit(band.median) * plot.height;
        let median_height = median_height.min(plot.height);
        let median_top = clamp_f32(
            median_y - median_height * 0.5,
            plot.top,
            (plot.bottom() - median_height).max(plot.top),
        );
        shape = push_rect(shape, x, median_top, column_width, median_height, accent);
    }
    shape
}

pub fn sparkline_view(
    kind: SparklineKind,
    key: impl Into<String>,
    label: impl Into<String>,
    empty_label: &'static str,
    data: Arc<SparklineData>,
    palette: Palette,
    rem: f32,
) -> El {
    let rem = sanitize_rem(rem);
    let key = key.into();
    let label = label.into();
    let height = rem * SPARKLINE_HEIGHT_REM;
    let has_data = match kind {
        SparklineKind::Stacked => !StackedSparklineScale::measure(&data.stacked).is_empty(),
        SparklineKind::Quantile => QuantileBandScale::measure(&data.quantile).is_some(),
    };
    let surface = col()
        .key(key.clone())
        .role("group")
        .label(label.clone())
        .w_full()
        .min_h(height)
        .radius(rem * PLOT_SURFACE_RADIUS_REM)
        .fill(Palette::color(palette.inset));
    if has_data {
        let paint_data = Arc::clone(&data);
        let chart_key = format!("{key}-chart");
        surface.child(
            canvas_with(move |size, _| {
                let width = size.first().copied().unwrap_or(0.0);
                let height = size.get(1).copied().unwrap_or(0.0);
                sparkline_shape(&paint_data, kind, width, height, rem, palette)
            })
            .key(chart_key)
            .role("img")
            .label(label)
            .w_full()
            .h(height),
        )
    } else {
        let empty_key = format!("{key}-empty");
        surface.child(
            el().key(empty_key)
                .w_full()
                .h(height)
                .center()
                .child(text(empty_label).color(Palette::color(palette.secondary))),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::style::assert_shape_finite_bounded;
    use super::*;

    #[test]
    fn stacked_and_quantile_scales_normalize_and_handle_empty_inputs() {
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
        assert_eq!(scale.maximum(), 10);
        assert_eq!(scale.fractions(buckets[0]), (0.6, 0.4));
        assert_eq!(scale.fractions(buckets[1]), (0.2, 0.1));
        assert!(StackedSparklineScale::measure(&[]).is_empty());
        assert!(
            StackedSparklineScale::measure(&[StackedSparklineBucket {
                positive: 0,
                negative: 0,
            }])
            .is_empty()
        );
        let quantile = [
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
        let scale = QuantileBandScale::measure(&quantile).expect("finite scale");
        let first = scale.fractions(quantile[0]);
        assert_eq!(first.min, 0.0);
        assert_eq!(first.max, 1.0);
        assert!((first.median - 0.5).abs() < 1e-6);
        let nan = QuantileBandScale::measure(&[QuantileBandBucket {
            min: f32::NAN,
            q1: f32::NAN,
            median: f32::NAN,
            q3: f32::NAN,
            max: f32::NAN,
        }]);
        assert!(nan.is_none());
        assert!(QuantileBandScale::measure(&[]).is_none());
        let partial = QuantileBandScale::measure(&[QuantileBandBucket {
            min: 0.0,
            q1: f32::NAN,
            median: 1.0,
            q3: 2.0,
            max: f32::NAN,
        }])
        .expect("partial finite scale");
        let fractions = partial.fractions(quantile[0]);
        assert!(fractions.min.is_finite() && fractions.max.is_finite());
    }

    #[test]
    fn sparkline_state_keeps_bounded_latest_buckets() {
        let mut state = SparklineState::default();
        let buckets: Vec<StackedSparklineBucket> = (0..300u64)
            .map(|index| StackedSparklineBucket {
                positive: index,
                negative: index + 1,
            })
            .collect();
        assert!(state.set_stacked(&buckets));
        assert_eq!(state.data().stacked.len(), MAX_PLOT_BUCKETS);
        assert_eq!(
            state
                .data()
                .stacked
                .first()
                .expect("first retained")
                .positive,
            44
        );
        assert_eq!(
            state.data().stacked.last().expect("last retained").positive,
            299
        );
        assert!(!state.set_stacked(&buckets));
        let quantile: Vec<QuantileBandBucket> = (0..300)
            .map(|index| QuantileBandBucket {
                min: index as f32,
                q1: index as f32 + 1.0,
                median: index as f32 + 2.0,
                q3: index as f32 + 3.0,
                max: index as f32 + 4.0,
            })
            .collect();
        assert!(state.set_quantile(&quantile));
        assert_eq!(state.data().quantile.len(), MAX_PLOT_BUCKETS);
        assert_eq!(
            state.data().quantile.last().expect("last quantile").max,
            303.0
        );
        let cloned = state.data_arc();
        assert_eq!(*cloned, *state.data());
    }

    #[test]
    fn sparkline_shapes_are_finite_and_bounded() {
        let palette = Palette::DARK;
        let data = SparklineData {
            stacked: vec![
                StackedSparklineBucket {
                    positive: 5,
                    negative: 2,
                },
                StackedSparklineBucket {
                    positive: 1,
                    negative: 4,
                },
            ],
            quantile: vec![
                QuantileBandBucket {
                    min: 10.0,
                    q1: 20.0,
                    median: 30.0,
                    q3: 40.0,
                    max: 50.0,
                },
                QuantileBandBucket {
                    min: 15.0,
                    q1: 25.0,
                    median: 35.0,
                    q3: 45.0,
                    max: 55.0,
                },
            ],
        };
        let stacked = sparkline_shape(&data, SparklineKind::Stacked, 320.0, 80.0, 16.0, palette);
        assert!(!stacked.is_empty());
        assert_shape_finite_bounded(&stacked, 320.0, 80.0);
        let quantile = sparkline_shape(&data, SparklineKind::Quantile, 320.0, 80.0, 16.0, palette);
        assert!(!quantile.is_empty());
        assert_shape_finite_bounded(&quantile, 320.0, 80.0);
        let empty = stacked_sparkline_shape(&[], 320.0, 80.0, 16.0, palette);
        assert!(!empty.is_empty());
        assert_shape_finite_bounded(&empty, 320.0, 80.0);
        let empty_quantile = quantile_band_shape(&[], 320.0, 80.0, 16.0, palette);
        assert_shape_finite_bounded(&empty_quantile, 320.0, 80.0);
        let full = stacked_sparkline_shape(
            &(0..MAX_PLOT_BUCKETS)
                .map(|index| StackedSparklineBucket {
                    positive: index as u64 + 1,
                    negative: index as u64,
                })
                .collect::<Vec<_>>(),
            480.0,
            96.0,
            16.0,
            palette,
        );
        assert_shape_finite_bounded(&full, 480.0, 96.0);
        assert!(full.retained_bytes() < 512 * 1024);
        let tiny = quantile_band_shape(&data.quantile, 6.0, 6.0, 16.0, palette);
        assert_shape_finite_bounded(&tiny, 6.0, 6.0);
    }

    #[test]
    fn sparkline_view_exposes_stable_key_role_and_label() {
        let data = Arc::new(SparklineData {
            stacked: vec![StackedSparklineBucket {
                positive: 1,
                negative: 0,
            }],
            quantile: Vec::new(),
        });
        let el = sparkline_view(
            SparklineKind::Stacked,
            "event-window-sparkline",
            "Events in window",
            "No events in window",
            data,
            Palette::DARK,
            16.0,
        );
        assert_eq!(el.key_ref(), Some("event-window-sparkline"));
        assert_eq!(el.role_name(), "group");
        assert_eq!(el.label_ref(), Some("Events in window"));
        let empty = sparkline_view(
            SparklineKind::Quantile,
            "quantile-band",
            "Quantile band",
            "No readings",
            Arc::new(SparklineData::default()),
            Palette::DARK,
            16.0,
        );
        assert_eq!(empty.key_ref(), Some("quantile-band"));
        assert_eq!(empty.role_name(), "group");
        assert_eq!(empty.label_ref(), Some("Quantile band"));
    }
}
