use rune::{El, Shape, col, row};

use crate::rune_ui::palette::Palette;
use crate::rune_ui::surfaces::{helper_text, legend_entry};
use crate::rune_ui::tokens::{
    HAIRLINE_REM, QUANTILE_MEDIAN_HEIGHT_REM, RADIUS_SM_REM, RAIL_CONTROL_GAP_REM,
    SPARKLINE_BAR_MIN_HEIGHT_REM, SPARKLINE_GAP_REM, SPARKLINE_HEIGHT_REM, SPARKLINE_MAX_BUCKETS,
    SPARKLINE_PADDING_REM, UiStyle,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StackedSparklineBucket {
    pub positive: u64,
    pub negative: u64,
}

impl StackedSparklineBucket {
    pub const fn new(positive: u64, negative: u64) -> Self {
        Self { positive, negative }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StackedSparklineScale {
    maximum: u64,
}

impl StackedSparklineScale {
    pub fn measure(buckets: &[StackedSparklineBucket]) -> Self {
        Self {
            maximum: buckets
                .iter()
                .take(SPARKLINE_MAX_BUCKETS)
                .map(|bucket| bucket.positive.saturating_add(bucket.negative))
                .max()
                .unwrap_or(0),
        }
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
        let positive = bucket.positive.min(self.maximum) as f32 / self.maximum as f32;
        let negative = bucket.negative.min(self.maximum) as f32 / self.maximum as f32;
        (positive, negative)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StackedSparklineData {
    pub fractions: Vec<(f32, f32)>,
}

impl StackedSparklineData {
    pub fn from_buckets(buckets: &[StackedSparklineBucket]) -> Self {
        let scale = StackedSparklineScale::measure(buckets);
        if scale.is_empty() {
            return Self::default();
        }
        let fractions = buckets
            .iter()
            .take(SPARKLINE_MAX_BUCKETS)
            .map(|bucket| scale.fractions(*bucket))
            .collect();
        Self { fractions }
    }

    pub fn is_empty(&self) -> bool {
        self.fractions.is_empty()
    }

    pub fn len(&self) -> usize {
        self.fractions.len()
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
        for bucket in buckets.iter().take(SPARKLINE_MAX_BUCKETS) {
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
                ((value - self.min) / span).clamp(0.0, 1.0)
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
pub struct QuantileBandData {
    pub fractions: Vec<QuantileBandFractions>,
}

impl QuantileBandData {
    pub fn from_buckets(buckets: &[QuantileBandBucket]) -> Self {
        let Some(scale) = QuantileBandScale::measure(buckets) else {
            return Self::default();
        };
        let fractions = buckets
            .iter()
            .take(SPARKLINE_MAX_BUCKETS)
            .map(|bucket| scale.fractions(*bucket))
            .collect();
        Self { fractions }
    }

    pub fn is_empty(&self) -> bool {
        self.fractions.is_empty()
    }

    pub fn len(&self) -> usize {
        self.fractions.len()
    }
}

fn chart_surface(ui: &UiStyle, id: &'static str, label: impl Into<String>, palette: Palette) -> El {
    let radius = ui.rem(RADIUS_SM_REM);
    col()
        .key(id)
        .role("img")
        .label(label)
        .w_full()
        .min_w(ui.rem(0.0))
        .h(ui.rem(SPARKLINE_HEIGHT_REM))
        .padding(ui.rem(SPARKLINE_PADDING_REM))
        .radius(radius)
        .border(ui.rem(HAIRLINE_REM), ui.alpha(palette.border, 0.5))
        .fill(ui.color(palette.inset))
        .clip_rounded(radius)
}

pub fn stacked_sparkline(
    ui: &UiStyle,
    id: &'static str,
    label: impl Into<String>,
    buckets: &[StackedSparklineBucket],
    empty_label: &str,
) -> El {
    let palette = ui.palette;
    let data = StackedSparklineData::from_buckets(buckets);
    let container = chart_surface(ui, id, label, palette);
    if data.is_empty() {
        return container
            .items_center()
            .justify_center()
            .child(helper_text(ui, empty_label));
    }
    let pad_pts = ui.rem(SPARKLINE_PADDING_REM);
    let gap_pts = ui.rem(SPARKLINE_GAP_REM);
    let min_bar_pts = ui.rem(SPARKLINE_BAR_MIN_HEIGHT_REM);
    let event_on = ui.color(palette.event_on);
    let event_off = ui.color(palette.event_off);
    let fractions = data.fractions;
    container.shape_with(move |size, _scale| {
        let [width, height] = size;
        let inner_width = (width - pad_pts * 2.0).max(0.0);
        let inner_height = (height - pad_pts * 2.0).max(0.0);
        let count = fractions.len();
        if count == 0 || inner_width <= 0.0 || inner_height <= 0.0 {
            return Shape::new();
        }
        let total_gap = gap_pts * (count.saturating_sub(1) as f32);
        let bar_width = ((inner_width - total_gap) / count as f32).max(0.0);
        if bar_width <= 0.0 {
            return Shape::new();
        }
        let mut shape = Shape::new();
        let base_y = pad_pts + inner_height;
        for (index, &(positive, negative)) in fractions.iter().enumerate() {
            let x = pad_pts + index as f32 * (bar_width + gap_pts);
            let negative_height = if negative > 0.0 {
                (negative * inner_height).max(min_bar_pts).min(inner_height)
            } else {
                0.0
            };
            let positive_height = if positive > 0.0 {
                (positive * inner_height)
                    .max(min_bar_pts)
                    .min((inner_height - negative_height).max(0.0))
            } else {
                0.0
            };
            if negative_height > 0.0 {
                shape = shape.rect(
                    [x, base_y - negative_height, bar_width, negative_height],
                    event_off,
                );
            }
            if positive_height > 0.0 {
                shape = shape.rect(
                    [
                        x,
                        base_y - negative_height - positive_height,
                        bar_width,
                        positive_height,
                    ],
                    event_on,
                );
            }
        }
        shape
    })
}

pub fn sparkline_legend(ui: &UiStyle) -> El {
    let palette = ui.palette;
    row()
        .items_center()
        .gap(ui.rem(RAIL_CONTROL_GAP_REM))
        .child(legend_entry(ui, "ON", palette.event_on))
        .child(legend_entry(ui, "OFF", palette.event_off))
}

pub fn quantile_band(
    ui: &UiStyle,
    id: &'static str,
    label: impl Into<String>,
    buckets: &[QuantileBandBucket],
    empty_label: &str,
) -> El {
    let palette = ui.palette;
    let data = QuantileBandData::from_buckets(buckets);
    let container = chart_surface(ui, id, label, palette);
    if data.is_empty() {
        return container
            .items_center()
            .justify_center()
            .child(helper_text(ui, empty_label));
    }
    let pad_pts = ui.rem(SPARKLINE_PADDING_REM);
    let gap_pts = ui.rem(SPARKLINE_GAP_REM);
    let median_pts = ui.rem(QUANTILE_MEDIAN_HEIGHT_REM);
    let band_color = ui.alpha(palette.accent, 0.18);
    let iqr_color = ui.alpha(palette.accent, 0.38);
    let median_color = ui.color(palette.accent);
    let fractions = data.fractions;
    container.shape_with(move |size, _scale| {
        let [width, height] = size;
        let inner_width = (width - pad_pts * 2.0).max(0.0);
        let inner_height = (height - pad_pts * 2.0).max(0.0);
        let count = fractions.len();
        if count == 0 || inner_width <= 0.0 || inner_height <= 0.0 {
            return Shape::new();
        }
        let total_gap = gap_pts * (count.saturating_sub(1) as f32);
        let bar_width = ((inner_width - total_gap) / count as f32).max(0.0);
        if bar_width <= 0.0 {
            return Shape::new();
        }
        let mut shape = Shape::new();
        let base_y = pad_pts + inner_height;
        let top_y = pad_pts;
        for (index, band) in fractions.iter().enumerate() {
            let x = pad_pts + index as f32 * (bar_width + gap_pts);
            let band_height =
                (((band.max - band.min).max(0.004)) * inner_height).min(inner_height);
            let band_bottom = base_y - band.min * inner_height;
            let band_y = (band_bottom - band_height).clamp(top_y, base_y);
            shape = shape.rect([x, band_y, bar_width, band_height], band_color);
            let iqr_height = (((band.q3 - band.q1).max(0.004)) * inner_height).min(inner_height);
            let iqr_bottom = base_y - band.q1 * inner_height;
            let iqr_y = (iqr_bottom - iqr_height).clamp(top_y, base_y);
            shape = shape.rect([x, iqr_y, bar_width, iqr_height], iqr_color);
            let median_height = median_pts.min(inner_height);
            let median_bottom = base_y - band.median * inner_height;
            let median_y = (median_bottom - median_height).clamp(top_y, base_y);
            shape = shape.rect([x, median_y, bar_width, median_height], median_color);
        }
        shape
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rune_ui::tokens::{UiThemeMode, ui_style};
    use rune::{Cx, Env, Runtime, col};
    use rune::rune_json::Value;

    fn find<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
        if value.get("key").and_then(Value::as_str) == Some(key) {
            return Some(value);
        }
        value
            .get("children")?
            .as_array()?
            .iter()
            .find_map(|child| find(child, key))
    }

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
        assert_eq!(scale.maximum(), 10);
        let first = buckets.first().map(|bucket| scale.fractions(*bucket));
        assert_eq!(first, Some((0.6, 0.4)));
        let second = buckets.get(1).map(|bucket| scale.fractions(*bucket));
        assert_eq!(second, Some((0.2, 0.1)));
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
    fn precomputed_buckets_are_bounded() {
        let buckets: Vec<StackedSparklineBucket> = (0..SPARKLINE_MAX_BUCKETS + 100)
            .map(|index| StackedSparklineBucket::new(index as u64, 1))
            .collect();
        let data = StackedSparklineData::from_buckets(&buckets);
        assert_eq!(data.len(), SPARKLINE_MAX_BUCKETS);
        assert!(!data.is_empty());
        let quantiles: Vec<QuantileBandBucket> = (0..SPARKLINE_MAX_BUCKETS + 25)
            .map(|index| QuantileBandBucket {
                min: index as f32,
                q1: index as f32 + 1.0,
                median: index as f32 + 2.0,
                q3: index as f32 + 3.0,
                max: index as f32 + 4.0,
            })
            .collect();
        let band = QuantileBandData::from_buckets(&quantiles);
        assert_eq!(band.len(), SPARKLINE_MAX_BUCKETS);
        assert!(StackedSparklineData::from_buckets(&[]).is_empty());
        assert!(QuantileBandData::from_buckets(&[]).is_empty());
    }

    #[test]
    fn quantile_band_scale_uses_finite_bounds_and_clamps_fractions() -> Result<(), String> {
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
        let scale = QuantileBandScale::measure(&buckets)
            .ok_or_else(|| "finite scale expected".to_owned())?;
        let first_bucket = buckets
            .first()
            .ok_or_else(|| "first bucket expected".to_owned())?;
        let first = scale.fractions(*first_bucket);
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
        Ok(())
    }

    fn chart_view(_: &(), _: &mut Cx<()>) -> El {
        let ui = ui_style(1100.0, true, UiThemeMode::System);
        col()
            .key("chart-root")
            .w_full()
            .h_full()
            .child(stacked_sparkline(
                &ui,
                "event-sparkline",
                "Event polarity",
                &[
                    StackedSparklineBucket::new(6, 4),
                    StackedSparklineBucket::new(2, 1),
                ],
                "No activity",
            ))
            .child(quantile_band(
                &ui,
                "latency-quantiles",
                "Latency quantiles",
                &[QuantileBandBucket {
                    min: 10.0,
                    q1: 20.0,
                    median: 30.0,
                    q3: 40.0,
                    max: 50.0,
                }],
                "No samples",
            ))
            .child(stacked_sparkline(
                &ui,
                "empty-sparkline",
                "Empty polarity",
                &[],
                "No activity",
            ))
    }

    #[test]
    fn charts_render_keyed_roles_and_labels() -> Result<(), String> {
        let mut rt = Runtime::new((), chart_view, (1100.0, 400.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let tree = rt.accessibility_json();
        for (key, expected_label) in [
            ("event-sparkline", "Event polarity"),
            ("latency-quantiles", "Latency quantiles"),
            ("empty-sparkline", "Empty polarity"),
        ] {
            let node = find(&tree, key).ok_or_else(|| format!("missing {key}"))?;
            assert_eq!(node.get("role").and_then(Value::as_str), Some("image"));
            assert_eq!(
                node.get("name").and_then(Value::as_str),
                Some(expected_label)
            );
        }
        Ok(())
    }
}
