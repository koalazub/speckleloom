use rune::{Color, El, LineCap, Shape, el};

use crate::rune_ui::tokens::{
    CONTROL_BORDER_REM, DASH_MAX_SEGMENTS, NEEDLE_GRID_LINE_WIDTH_REM, PLOT_GRID_MAX_LINES,
    PLOT_MAX_POINTS, UiStyle,
};

pub fn shape_layer(key: impl Into<String>, shape: Shape) -> El {
    let key: String = key.into();
    el().key(key).shape(shape)
}

pub fn vector_plot_layer(
    key: impl Into<String>,
    build: impl Fn([f32; 2], f32) -> Shape + 'static,
) -> El {
    let key: String = key.into();
    el().key(key).shape_with(build)
}

pub fn rect_shape(rect: [f32; 4], color: Color) -> Shape {
    let [x, y, width, height] = rect;
    if !(x.is_finite() && y.is_finite() && width.is_finite() && height.is_finite())
        || width <= 0.0
        || height <= 0.0
    {
        return Shape::new();
    }
    Shape::new().rect(rect, color)
}

pub fn rounded_rect_shape(rect: [f32; 4], radius: f32, color: Color) -> Shape {
    let [x, y, width, height] = rect;
    if !(x.is_finite() && y.is_finite() && width.is_finite() && height.is_finite())
        || width <= 0.0
        || height <= 0.0
    {
        return Shape::new();
    }
    let radius = if radius.is_finite() && radius > 0.0 {
        radius.min(width.min(height) / 2.0)
    } else {
        0.0
    };
    Shape::new().rounded_rect(rect, radius, color)
}

pub fn line_shape(a: [f32; 2], b: [f32; 2], width: f32, color: Color) -> Shape {
    let [ax, ay] = a;
    let [bx, by] = b;
    if !(ax.is_finite() && ay.is_finite() && bx.is_finite() && by.is_finite())
        || !width.is_finite()
        || width <= 0.0
    {
        return Shape::new();
    }
    Shape::new().line(a, b, width, LineCap::Round, color)
}

pub fn polyline_shape(points: &[[f32; 2]], width: f32, color: Color) -> Shape {
    if !width.is_finite() || width <= 0.0 {
        return Shape::new();
    }
    let valid: Vec<[f32; 2]> = points
        .iter()
        .copied()
        .take(PLOT_MAX_POINTS)
        .filter(|point| {
            let [x, y] = *point;
            x.is_finite() && y.is_finite()
        })
        .collect();
    if valid.len() < 2 {
        return Shape::new();
    }
    Shape::new().stroke(valid, width, color)
}

pub fn waveform_shape(points: &[[f32; 2]], width: f32, color: Color) -> Shape {
    polyline_shape(points, width, color)
}

pub fn dashed_line_shape(
    a: [f32; 2],
    b: [f32; 2],
    dash: f32,
    gap: f32,
    width: f32,
    color: Color,
) -> Shape {
    let [ax, ay] = a;
    let [bx, by] = b;
    if !(ax.is_finite() && ay.is_finite() && bx.is_finite() && by.is_finite())
        || !dash.is_finite()
        || !gap.is_finite()
        || dash <= 0.0
        || gap < 0.0
        || !width.is_finite()
        || width <= 0.0
    {
        return Shape::new();
    }
    let dx = bx - ax;
    let dy = by - ay;
    let length = (dx * dx + dy * dy).sqrt();
    if !length.is_finite() || length <= 0.0 {
        return Shape::new();
    }
    if gap == 0.0 {
        return line_shape(a, b, width, color);
    }
    let ux = dx / length;
    let uy = dy / length;
    let step = dash + gap;
    let mut shape = Shape::new();
    let mut index = 0usize;
    while index < DASH_MAX_SEGMENTS {
        let start = index as f32 * step;
        if start >= length {
            break;
        }
        let end = (start + dash).min(length);
        if end > start {
            let from = [ax + ux * start, ay + uy * start];
            let to = [ax + ux * end, ay + uy * end];
            shape = shape.line(from, to, width, LineCap::Butt, color);
        }
        index += 1;
    }
    shape
}

fn circle_points(center: [f32; 2], radius: f32, segments: usize) -> Vec<[f32; 2]> {
    let [cx, cy] = center;
    let segments = segments.clamp(8, 128);
    let mut points = Vec::with_capacity(segments);
    for index in 0..segments {
        let angle = std::f32::consts::TAU * index as f32 / segments as f32;
        points.push([cx + radius * angle.cos(), cy + radius * angle.sin()]);
    }
    points
}

pub fn circle_shape(center: [f32; 2], radius: f32, segments: usize, color: Color) -> Shape {
    let [cx, cy] = center;
    if !(cx.is_finite() && cy.is_finite() && radius.is_finite()) || radius <= 0.0 {
        return Shape::new();
    }
    Shape::new().fill(circle_points(center, radius, segments), color)
}

pub fn scatter_shape(points: &[[f32; 2]], radius: f32, segments: usize, color: Color) -> Shape {
    if !radius.is_finite() || radius <= 0.0 {
        return Shape::new();
    }
    let mut shape = Shape::new();
    for point in points.iter().copied().take(PLOT_MAX_POINTS) {
        let [x, y] = point;
        if x.is_finite() && y.is_finite() {
            shape = shape.fill(circle_points(point, radius, segments), color);
        }
    }
    shape
}

pub fn clipped_segment(a: [f32; 2], b: [f32; 2], rect: [f32; 4]) -> Option<([f32; 2], [f32; 2])> {
    let [x, y, width, height] = rect;
    let [ax, ay] = a;
    let [bx, by] = b;
    if !(x.is_finite()
        && y.is_finite()
        && width.is_finite()
        && height.is_finite()
        && ax.is_finite()
        && ay.is_finite()
        && bx.is_finite()
        && by.is_finite())
        || width <= 0.0
        || height <= 0.0
    {
        return None;
    }
    let dx = bx - ax;
    let dy = by - ay;
    let mut t0 = 0.0_f32;
    let mut t1 = 1.0_f32;
    let checks = [
        (-dx, ax - x),
        (dx, x + width - ax),
        (-dy, ay - y),
        (dy, y + height - ay),
    ];
    for (p, q) in checks {
        if p == 0.0 {
            if q < 0.0 {
                return None;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                if r > t1 {
                    return None;
                }
                if r > t0 {
                    t0 = r;
                }
            } else {
                if r < t0 {
                    return None;
                }
                if r < t1 {
                    t1 = r;
                }
            }
        }
    }
    Some(([ax + t0 * dx, ay + t0 * dy], [ax + t1 * dx, ay + t1 * dy]))
}

pub fn plot_grid_shape(
    ui: &UiStyle,
    size: [f32; 2],
    padding_rem: f32,
    rows: usize,
    columns: usize,
    grid_color: Color,
    border_color: Color,
) -> Shape {
    let [width, height] = size;
    let padding = ui.rem(padding_rem);
    let inner_width = width - padding * 2.0;
    let inner_height = height - padding * 2.0;
    if !(width.is_finite() && height.is_finite() && padding.is_finite())
        || inner_width <= 0.0
        || inner_height <= 0.0
    {
        return Shape::new();
    }
    let grid_width = ui.rem(NEEDLE_GRID_LINE_WIDTH_REM);
    let border_width = ui.rem(CONTROL_BORDER_REM);
    let left = padding;
    let right = padding + inner_width;
    let top = padding;
    let bottom = padding + inner_height;
    let mut shape = Shape::new();
    let horizontal_lines = rows.min(PLOT_GRID_MAX_LINES);
    if horizontal_lines > 1 {
        for index in 1..horizontal_lines {
            let fraction = index as f32 / horizontal_lines as f32;
            let y = top + inner_height * fraction;
            shape = shape.line([left, y], [right, y], grid_width, LineCap::Butt, grid_color);
        }
    }
    let vertical_lines = columns.min(PLOT_GRID_MAX_LINES);
    if vertical_lines > 1 {
        for index in 1..vertical_lines {
            let fraction = index as f32 / vertical_lines as f32;
            let x = left + inner_width * fraction;
            shape = shape.line([x, top], [x, bottom], grid_width, LineCap::Butt, grid_color);
        }
    }
    shape
        .line(
            [left, top],
            [right, top],
            border_width,
            LineCap::Butt,
            border_color,
        )
        .line(
            [right, top],
            [right, bottom],
            border_width,
            LineCap::Butt,
            border_color,
        )
        .line(
            [right, bottom],
            [left, bottom],
            border_width,
            LineCap::Butt,
            border_color,
        )
        .line(
            [left, bottom],
            [left, top],
            border_width,
            LineCap::Butt,
            border_color,
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rune_ui::tokens::{UiThemeMode, ui_style};
    use rune::Color;

    fn sample_color() -> Color {
        Color::srgb(0x9bc3ff)
    }

    #[test]
    fn empty_and_invalid_geometry_stays_empty() {
        assert!(rect_shape([0.0, 0.0, 0.0, 10.0], sample_color()).is_empty());
        assert!(rounded_rect_shape([0.0, 0.0, f32::NAN, 10.0], 2.0, sample_color()).is_empty());
        assert!(line_shape([0.0, 0.0], [10.0, 10.0], 0.0, sample_color()).is_empty());
        assert!(polyline_shape(&[[0.0, 0.0]], 1.0, sample_color()).is_empty());
        assert!(circle_shape([0.0, 0.0], -1.0, 16, sample_color()).is_empty());
        assert!(
            dashed_line_shape([0.0, 0.0], [100.0, 0.0], 0.0, 4.0, 1.0, sample_color()).is_empty()
        );
    }

    #[test]
    fn geometry_helpers_build_bounded_shapes() {
        assert!(!rect_shape([0.0, 0.0, 12.0, 8.0], sample_color()).is_empty());
        assert!(!rounded_rect_shape([0.0, 0.0, 12.0, 8.0], 4.0, sample_color()).is_empty());
        assert!(!line_shape([0.0, 0.0], [10.0, 10.0], 1.5, sample_color()).is_empty());
        assert!(
            !polyline_shape(&[[0.0, 0.0], [5.0, 5.0], [10.0, 0.0]], 1.5, sample_color()).is_empty()
        );
        assert!(
            !dashed_line_shape([0.0, 0.0], [100.0, 0.0], 4.0, 2.0, 1.0, sample_color()).is_empty()
        );
        assert!(!circle_shape([20.0, 20.0], 4.0, 32, sample_color()).is_empty());
        assert!(!scatter_shape(&[[4.0, 4.0], [10.0, 12.0]], 2.0, 16, sample_color()).is_empty());
        let ui = ui_style(1100.0, true, UiThemeMode::System);
        let grid = plot_grid_shape(
            &ui,
            [240.0, 120.0],
            0.75,
            4,
            6,
            sample_color(),
            sample_color(),
        );
        assert!(!grid.is_empty());
    }

    #[test]
    fn segment_clipping_matches_the_bounds() -> Result<(), String> {
        let rect = [0.0, 0.0, 10.0, 10.0];
        let clipped = clipped_segment([-5.0, 5.0], [15.0, 5.0], rect)
            .ok_or_else(|| "crossing segment clips".to_owned())?;
        let ([x0, y0], [x1, y1]) = clipped;
        assert!((x0 - 0.0).abs() < 0.001);
        assert!((y0 - 5.0).abs() < 0.001);
        assert!((x1 - 10.0).abs() < 0.001);
        assert!((y1 - 5.0).abs() < 0.001);
        assert!(clipped_segment([-5.0, -5.0], [-1.0, -1.0], rect).is_none());
        assert!(clipped_segment([0.0, 0.0], [1.0, 1.0], [0.0, 0.0, 0.0, 10.0]).is_none());
        Ok(())
    }
}
