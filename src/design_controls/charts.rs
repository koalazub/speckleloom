use gpui::prelude::*;
use gpui::{Div, Stateful, div, relative, rems, rgb};

use crate::ui_design::{
    HAIRLINE_REM, Palette, QUANTILE_MEDIAN_HEIGHT_REM, RAIL_CONTROL_GAP_REM,
    SPARKLINE_BAR_MIN_HEIGHT_REM, SPARKLINE_GAP_REM, SPARKLINE_HEIGHT_REM, SPARKLINE_PADDING_REM,
};

use super::chart_model::{
    QuantileBandBucket, QuantileBandScale, StackedSparklineBucket, StackedSparklineScale,
};
use super::surface::{helper_text, legend_entry};

pub(crate) fn stacked_sparkline(
    id: &'static str,
    buckets: &[StackedSparklineBucket],
    empty_label: &'static str,
    p: Palette,
) -> Stateful<Div> {
    let scale = StackedSparklineScale::measure(buckets);
    let container = chart_surface(id, p);
    if buckets.is_empty() || scale.is_empty() {
        return chart_empty(container, empty_label, p);
    }
    let mut row = div()
        .w_full()
        .h_full()
        .flex()
        .items_end()
        .gap(rems(SPARKLINE_GAP_REM));
    for &bucket in buckets {
        let (positive, negative) = scale.fractions(bucket);
        let mut column = div().relative().flex_1().min_w_0().h_full();
        if bucket.negative > 0 {
            column = column.child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .h(relative(negative))
                    .min_h(rems(SPARKLINE_BAR_MIN_HEIGHT_REM))
                    .bg(rgb(p.event_off)),
            );
        }
        if bucket.positive > 0 {
            column = column.child(
                div()
                    .absolute()
                    .bottom(relative(negative))
                    .left_0()
                    .right_0()
                    .h(relative(positive))
                    .min_h(rems(SPARKLINE_BAR_MIN_HEIGHT_REM))
                    .bg(rgb(p.event_on)),
            );
        }
        row = row.child(column);
    }
    container.child(row)
}

pub(crate) fn sparkline_legend(p: Palette) -> Div {
    div()
        .flex()
        .items_center()
        .gap(rems(RAIL_CONTROL_GAP_REM))
        .child(legend_entry("ON", p.event_on, p))
        .child(legend_entry("OFF", p.event_off, p))
}

pub(crate) fn quantile_band(
    id: &'static str,
    buckets: &[QuantileBandBucket],
    empty_label: &'static str,
    p: Palette,
) -> Stateful<Div> {
    let container = chart_surface(id, p);
    let Some(scale) = QuantileBandScale::measure(buckets) else {
        return chart_empty(container, empty_label, p);
    };
    let mut row = div()
        .w_full()
        .h_full()
        .flex()
        .items_stretch()
        .gap(rems(SPARKLINE_GAP_REM));
    for &bucket in buckets {
        let band = scale.fractions(bucket);
        let mut column = div().relative().flex_1().min_w_0().h_full();
        column = column
            .child(
                div()
                    .absolute()
                    .bottom(relative(band.min))
                    .left_0()
                    .right_0()
                    .h(relative((band.max - band.min).max(0.004)))
                    .bg(rgb(p.accent).opacity(0.18)),
            )
            .child(
                div()
                    .absolute()
                    .bottom(relative(band.q1))
                    .left_0()
                    .right_0()
                    .h(relative((band.q3 - band.q1).max(0.004)))
                    .bg(rgb(p.accent).opacity(0.38)),
            )
            .child(
                div()
                    .absolute()
                    .bottom(relative(band.median))
                    .left_0()
                    .right_0()
                    .h(rems(QUANTILE_MEDIAN_HEIGHT_REM))
                    .bg(rgb(p.accent)),
            );
        row = row.child(column);
    }
    container.child(row)
}

fn chart_surface(id: &'static str, p: Palette) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .w_full()
        .min_w_0()
        .h(rems(SPARKLINE_HEIGHT_REM))
        .p(rems(SPARKLINE_PADDING_REM))
        .rounded_sm()
        .border(rems(HAIRLINE_REM))
        .border_color(rgb(p.border).opacity(0.5))
        .bg(rgb(p.inset))
        .overflow_hidden()
}

fn chart_empty(container: Stateful<Div>, empty_label: &'static str, p: Palette) -> Stateful<Div> {
    container
        .flex()
        .items_center()
        .justify_center()
        .child(helper_text(empty_label, p))
}
