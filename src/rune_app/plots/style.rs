use rune::{Color, LineCap, Path, Shape};

use crate::rune_ui::Palette;

use super::math::{clamp_f32, sanitize_dimension, sanitize_rem};

pub const HAIRLINE_REM: f32 = 0.0625;
pub const PLOT_SURFACE_RADIUS_REM: f32 = 0.375;
pub const PIEZO_PLOT_PAD_REM: f32 = 0.625;
pub const PIEZO_CANVAS_HEIGHT_REM: f32 = 7.0;
pub const PIEZO_STROKE_WIDTH_REM: f32 = 0.125;
pub const PIEZO_SELECTION_HANDLE_WIDTH_REM: f32 = 0.0625;
pub const PIEZO_SELECTION_RADIUS_REM: f32 = 0.05;
pub const PIEZO_ONSET_TICK_WIDTH_REM: f32 = 0.125;
pub const PIEZO_ONSET_TICK_HEIGHT_REM: f32 = 1.125;
pub const PIEZO_CLICK_SLOP_REM: f32 = 0.25;

pub const NEEDLE_CANVAS_HEIGHT_REM: f32 = 13.5;
pub const NEEDLE_WAVEFORM_HEIGHT_REM: f32 = 11.5;
pub const NEEDLE_CALIBRATION_GRAPH_HEIGHT_REM: f32 = 11.0;
pub const NEEDLE_PLOT_PAD_REM: f32 = 0.75;
pub const NEEDLE_GRID_LINE_WIDTH_REM: f32 = 0.04;
pub const NEEDLE_FINE_STROKE_WIDTH_REM: f32 = 0.09;
pub const NEEDLE_STROKE_WIDTH_REM: f32 = 0.125;
pub const NEEDLE_MEMBRANE_STROKE_WIDTH_REM: f32 = 0.25;
pub const NEEDLE_MEMBRANE_WOBBLE_REM: f32 = 0.14;
pub const NEEDLE_RAIL_DASH_REM: f32 = 0.5;
pub const NEEDLE_RAIL_DASH_GAP_REM: f32 = 0.25;
pub const NEEDLE_ZERO_LINE_DASH_REM: f32 = 0.25;
pub const NEEDLE_ZERO_LINE_DASH_GAP_REM: f32 = 0.2;
pub const NEEDLE_BODY_RADIUS_REM: f32 = 0.25;
pub const NEEDLE_BODY_CAP_RADIUS_REM: f32 = 0.05;
pub const NEEDLE_BAND_INSET_REM: f32 = 0.25;
pub const NEEDLE_BAND_VERTICAL_INSET_REM: f32 = 0.5;
pub const NEEDLE_BAND_RADIUS_REM: f32 = 0.1;
pub const NEEDLE_SHAFT_OVERLAP_REM: f32 = 0.25;
pub const NEEDLE_BALL_MIN_RADIUS_REM: f32 = 0.3;
pub const NEEDLE_HANDLE_WIDTH_REM: f32 = 0.28;
pub const NEEDLE_HANDLE_MIN_HEIGHT_REM: f32 = 0.45;
pub const NEEDLE_HANDLE_DOT_MIN_RADIUS_REM: f32 = 0.13;
pub const NEEDLE_MARKER_MIN_RADIUS_REM: f32 = 0.16;
pub const NEEDLE_PLAYHEAD_DASH_REM: f32 = 0.35;
pub const NEEDLE_PLAYHEAD_DASH_GAP_REM: f32 = 0.2;
pub const NEEDLE_DOT_RADIUS_REM: f32 = 0.18;
pub const NEEDLE_TRACE_END_RADIUS_REM: f32 = 0.2;
pub const NEEDLE_THRESHOLD_DASH_REM: f32 = 0.3;
pub const NEEDLE_THRESHOLD_DASH_GAP_REM: f32 = 0.25;
pub const NEEDLE_CURRENT_VALUE_DASH_REM: f32 = 0.2;
pub const NEEDLE_CURRENT_VALUE_DASH_GAP_REM: f32 = 0.2;
pub const NEEDLE_CALIBRATION_DASH_REM: f32 = 0.3;
pub const NEEDLE_CALIBRATION_DASH_GAP_REM: f32 = 0.2;
pub const NEEDLE_CALIBRATION_LIMIT_DASH_REM: f32 = 0.4;
pub const NEEDLE_CALIBRATION_LIMIT_DASH_GAP_REM: f32 = 0.2;
pub const NEEDLE_CALIBRATION_LIVE_DASH_REM: f32 = 0.25;
pub const NEEDLE_CALIBRATION_LIVE_DASH_GAP_REM: f32 = 0.2;
pub const NEEDLE_LIVE_MARKER_INSET_REM: f32 = 0.25;
pub const NEEDLE_LIVE_DOT_RADIUS_REM: f32 = 0.16;
pub const NEEDLE_CALIBRATION_POINT_RADIUS_REM: f32 = 0.22;
pub const NEEDLE_CALIBRATION_HANDLE_SIZE_REM: f32 = 0.9;

pub const SPARKLINE_HEIGHT_REM: f32 = 2.75;
pub const SPARKLINE_PADDING_REM: f32 = 0.125;
pub const SPARKLINE_GAP_REM: f32 = 0.125;
pub const SPARKLINE_BAR_MIN_HEIGHT_REM: f32 = 0.125;
pub const SPARKLINE_BAR_RADIUS_REM: f32 = 0.0625;
pub const QUANTILE_MEDIAN_HEIGHT_REM: f32 = 0.09375;

pub const TIMELINE_TRACK_HEIGHT_REM: f32 = 2.25;
pub const TIMELINE_PLOT_PAD_REM: f32 = 0.125;
pub const TIMELINE_CURSOR_WIDTH_REM: f32 = 0.25;
pub const TIMELINE_RANGE_HANDLE_WIDTH_REM: f32 = 0.125;
pub const REPLAY_ACTIVITY_BAR_MAX_HEIGHT_REM: f32 = 0.9375;
pub const REPLAY_ACTIVITY_BAR_CENTER_REM: f32 = 1.125;
pub const MAX_DASH_SEGMENTS: usize = 512;
pub const DISC_SEGMENTS: usize = 24;

pub fn rem_units(rem: f32, units: f32) -> f32 {
    let rem = sanitize_rem(rem);
    let units = if units.is_finite() && units > 0.0 {
        units
    } else {
        HAIRLINE_REM
    };
    rem * units
}

pub fn surface_shape(width: f32, height: f32, rem: f32, palette: Palette) -> Shape {
    let rem = sanitize_rem(rem);
    let width = sanitize_dimension(width, rem);
    let height = sanitize_dimension(height, rem);
    let radius = rem_units(rem, PLOT_SURFACE_RADIUS_REM)
        .min(width * 0.5)
        .min(height * 0.5);
    Shape::new().view_box(width, height).rounded_rect(
        [0.0, 0.0, width, height],
        radius,
        Palette::color(palette.inset),
    )
}

pub fn chart_surface_shape(width: f32, height: f32, rem: f32, palette: Palette) -> Shape {
    let rem = sanitize_rem(rem);
    let width = sanitize_dimension(width, rem);
    let height = sanitize_dimension(height, rem);
    let radius = rem_units(rem, PLOT_SURFACE_RADIUS_REM)
        .min(width * 0.5)
        .min(height * 0.5);
    let hairline = rem_units(rem, HAIRLINE_REM)
        .min(width * 0.5)
        .min(height * 0.5);
    let inner_w = (width - 2.0 * hairline).max(0.0);
    let inner_h = (height - 2.0 * hairline).max(0.0);
    let inner_radius = (radius - hairline).max(0.0);
    let mut shape = Shape::new().view_box(width, height).rounded_rect(
        [0.0, 0.0, width, height],
        radius,
        Palette::color(palette.border).alpha(0.5),
    );
    if inner_w > 0.0 && inner_h > 0.0 {
        shape = shape.rounded_rect(
            [hairline, hairline, inner_w, inner_h],
            inner_radius,
            Palette::color(palette.inset),
        );
    }
    shape
}

pub fn push_rect(shape: Shape, x: f32, y: f32, width: f32, height: f32, color: Color) -> Shape {
    if x.is_finite()
        && y.is_finite()
        && width.is_finite()
        && height.is_finite()
        && width > 0.0
        && height > 0.0
    {
        shape.rect([x, y, width, height], color)
    } else {
        shape
    }
}

pub fn push_rounded_rect(
    shape: Shape,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    radius: f32,
    color: Color,
) -> Shape {
    if x.is_finite()
        && y.is_finite()
        && width.is_finite()
        && height.is_finite()
        && width > 0.0
        && height > 0.0
    {
        let radius = clamp_f32(radius, 0.0, width.min(height) * 0.5);
        shape.rounded_rect([x, y, width, height], radius, color)
    } else {
        shape
    }
}

pub fn push_line(
    mut shape: Shape,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    width: f32,
    color: Color,
) -> Shape {
    if x0.is_finite()
        && y0.is_finite()
        && x1.is_finite()
        && y1.is_finite()
        && width.is_finite()
        && width > 0.0
    {
        shape = shape.line([x0, y0], [x1, y1], width, LineCap::Butt, color);
    }
    shape
}

pub fn push_dashed_vertical(
    mut shape: Shape,
    x: f32,
    y_start: f32,
    y_end: f32,
    width: f32,
    dash: f32,
    gap: f32,
    color: Color,
) -> Shape {
    if !x.is_finite()
        || !y_start.is_finite()
        || !y_end.is_finite()
        || !width.is_finite()
        || width <= 0.0
    {
        return shape;
    }
    let dash = if dash.is_finite() && dash > 0.0 {
        dash
    } else {
        return shape;
    };
    let gap = if gap.is_finite() && gap >= 0.0 {
        gap
    } else {
        0.0
    };
    let (start, end) = if y_start <= y_end {
        (y_start, y_end)
    } else {
        (y_end, y_start)
    };
    let mut y = start;
    let mut segments = 0usize;
    while y < end && segments < MAX_DASH_SEGMENTS {
        let segment_end = (y + dash).min(end);
        shape = push_rect(shape, x - width * 0.5, y, width, segment_end - y, color);
        let step = dash + gap;
        if step <= 0.0 {
            break;
        }
        y += step;
        segments += 1;
    }
    shape
}

pub fn push_dashed_horizontal(
    mut shape: Shape,
    x_start: f32,
    x_end: f32,
    y: f32,
    height: f32,
    dash: f32,
    gap: f32,
    color: Color,
) -> Shape {
    if !y.is_finite()
        || !x_start.is_finite()
        || !x_end.is_finite()
        || !height.is_finite()
        || height <= 0.0
    {
        return shape;
    }
    let dash = if dash.is_finite() && dash > 0.0 {
        dash
    } else {
        return shape;
    };
    let gap = if gap.is_finite() && gap >= 0.0 {
        gap
    } else {
        0.0
    };
    let (start, end) = if x_start <= x_end {
        (x_start, x_end)
    } else {
        (x_end, x_start)
    };
    let mut x = start;
    let mut segments = 0usize;
    while x < end && segments < MAX_DASH_SEGMENTS {
        let segment_end = (x + dash).min(end);
        shape = push_rect(shape, x, y - height * 0.5, segment_end - x, height, color);
        let step = dash + gap;
        if step <= 0.0 {
            break;
        }
        x += step;
        segments += 1;
    }
    shape
}

pub fn push_disc(shape: Shape, center_x: f32, center_y: f32, radius: f32, color: Color) -> Shape {
    if !center_x.is_finite() || !center_y.is_finite() || !radius.is_finite() || radius <= 0.0 {
        return shape;
    }
    let mut points = Vec::with_capacity(DISC_SEGMENTS);
    for index in 0..DISC_SEGMENTS {
        let angle = index as f32 * std::f32::consts::TAU / DISC_SEGMENTS as f32;
        let (sin, cos) = angle.sin_cos();
        points.push([center_x + cos * radius, center_y + sin * radius]);
    }
    let path = Path::new().polygon(points);
    shape.fill_path(&path, color)
}

pub fn trace_path(points: &[[f32; 2]]) -> Option<Path> {
    let mut path = Path::new();
    let mut any = false;
    for point in points {
        let x = point.first().copied().unwrap_or(f32::NAN);
        let y = point.get(1).copied().unwrap_or(f32::NAN);
        if !x.is_finite() || !y.is_finite() {
            continue;
        }
        if any {
            path = path.line_to([x, y]);
        } else {
            path = path.move_to([x, y]);
            any = true;
        }
    }
    any.then_some(path)
}

#[cfg(test)]
pub fn assert_shape_finite_bounded(shape: &Shape, width: f32, height: f32) {
    use rune::shape::Op;

    let [view_w, view_h] = shape.view_box.unwrap_or([f32::NAN, f32::NAN]);
    assert!(view_w.is_finite() && view_h.is_finite(), "shape view box");
    assert!(view_w > 0.0 && view_h > 0.0);
    assert!((view_w - width).abs() < 0.5 || view_w <= width);
    assert!((view_h - height).abs() < 0.5 || view_h <= height);
    let margin = 0.05f32;
    let check_point = |point: &[f32; 2]| {
        let [x, y] = *point;
        assert!(x.is_finite() && y.is_finite(), "non-finite point {point:?}");
        assert!(
            x >= -margin && x <= view_w + margin,
            "x {x} outside 0..={view_w}"
        );
        assert!(
            y >= -margin && y <= view_h + margin,
            "y {y} outside 0..={view_h}"
        );
    };
    let check_rect = |rect: &[f32; 4]| {
        let [x, y, w, h] = *rect;
        assert!(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite());
        assert!(w >= 0.0 && h >= 0.0);
        assert!(
            x >= -margin && y >= -margin && x + w <= view_w + margin && y + h <= view_h + margin,
            "rect {rect:?} outside 0..={view_w}x{view_h}"
        );
    };
    for op in &shape.ops {
        match op {
            Op::Stroke { points, width, .. } => {
                assert!(width.is_finite() && *width > 0.0);
                for point in points {
                    check_point(point);
                }
            }
            Op::Segment { a, b, width, .. } => {
                assert!(width.is_finite() && *width > 0.0);
                check_point(a);
                check_point(b);
            }
            Op::Fill { points, .. } => {
                for point in points {
                    check_point(point);
                }
            }
            Op::FillCompound { contours, .. } => {
                for contour in contours {
                    for point in contour {
                        check_point(point);
                    }
                }
            }
            Op::Rect { rect, radius, .. } => {
                assert!(radius.is_finite() && *radius >= 0.0);
                check_rect(rect);
            }
            Op::RectCorners(op) => {
                check_rect(&op.rect);
                for radius in op.radii {
                    assert!(radius.is_finite() && radius >= 0.0);
                }
            }
            Op::Hidden => {}
            _ => {}
        }
    }
}
