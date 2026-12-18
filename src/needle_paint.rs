use gpui::{Animation, Bounds, Pixels, Window, point, px, rgb, size};

use crate::needle_model::{
    AppliedWaveform, LVDT_HISTORY_CAPACITY, LimitProximity, WaveformSource, needle_position_mm,
};
use crate::ui_design::{self, Palette};

use super::needle_plot::{
    CalibrationGraphState, CombinedPlotState, MechanicsGeometry, NeedlePaintState, PlotRect,
    ValueAxis, fill_waveform_trace, waveform_plot_bounds,
};

pub(crate) fn limit_color(proximity: LimitProximity, p: Palette) -> u32 {
    match proximity {
        LimitProximity::Safe => p.success,
        LimitProximity::Approaching => p.warning,
        LimitProximity::Exceeded => p.danger,
        LimitProximity::Unknown => p.secondary,
    }
}

pub(crate) fn animation_for(duration_ms: u64) -> Animation {
    Animation::new(std::time::Duration::from_millis(duration_ms.max(1)))
        .repeat_synced()
        .with_max_fps(60.0)
}

fn rem_scale(window: &Window) -> f32 {
    f32::from(window.rem_size())
}

fn paint_rect(
    window: &mut Window,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    color: gpui::Rgba,
    radius: f32,
) {
    if width <= 0.0 || height <= 0.0 {
        return;
    }
    window.paint_quad(gpui::quad(
        Bounds::new(point(px(x), px(y)), size(px(width), px(height))),
        gpui::Corners::all(px(radius)),
        color,
        gpui::Edges::all(px(0.)),
        gpui::transparent_black(),
        gpui::BorderStyle::Solid,
    ));
}

fn paint_disc(window: &mut Window, x: f32, y: f32, radius: f32, color: gpui::Rgba) {
    paint_rect(
        window,
        x - radius,
        y - radius,
        radius * 2.0,
        radius * 2.0,
        color,
        radius,
    );
}

fn paint_polyline(window: &mut Window, points: &[(f32, f32)], width: f32, color: gpui::Rgba) {
    if points.len() < 2 || width <= 0.0 {
        return;
    }
    let Some((&(first_x, first_y), rest)) = points.split_first() else {
        return;
    };
    let mut builder = gpui::PathBuilder::stroke(px(width));
    builder.move_to(point(px(first_x), px(first_y)));
    for &(x, y) in rest {
        builder.line_to(point(px(x), px(y)));
    }
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_dashed_vertical(
    window: &mut Window,
    x: f32,
    y_start: f32,
    y_end: f32,
    width: f32,
    dash: f32,
    gap: f32,
    color: gpui::Rgba,
) {
    let mut y = y_start;
    while y < y_end {
        let segment = dash.min(y_end - y);
        paint_rect(window, x - width / 2.0, y, width, segment, color, 0.0);
        y += dash + gap;
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_dashed_horizontal(
    window: &mut Window,
    x_start: f32,
    x_end: f32,
    y: f32,
    height: f32,
    dash: f32,
    gap: f32,
    color: gpui::Rgba,
) {
    let mut x = x_start;
    while x < x_end {
        let segment = dash.min(x_end - x);
        paint_rect(window, x, y - height / 2.0, segment, height, color, 0.0);
        x += dash + gap;
    }
}

fn paint_grid(window: &mut Window, plot: PlotRect, p: Palette, rem: f32) {
    let line_width = (rem * ui_design::NEEDLE_GRID_LINE_WIDTH_REM).max(1.0);
    for index in 0..=4 {
        let fraction = index as f32 / 4.0;
        paint_rect(
            window,
            plot.left,
            plot.y(fraction) - line_width / 2.0,
            plot.width,
            line_width,
            rgb(p.border).opacity(0.32),
            0.0,
        );
        paint_rect(
            window,
            plot.x(fraction) - line_width / 2.0,
            plot.top,
            line_width,
            plot.height,
            rgb(p.border).opacity(0.32),
            0.0,
        );
    }
}

pub(crate) fn plot_rect(bounds: Bounds<Pixels>, window: &Window) -> (PlotRect, f32, f32, f32) {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let origin_x = f32::from(bounds.origin.x);
    let origin_y = f32::from(bounds.origin.y);
    let rem = rem_scale(window);
    (
        PlotRect::from_canvas(origin_x, origin_y, width, height, rem),
        origin_x,
        origin_y,
        rem,
    )
}

pub(crate) fn local_plot_rect(bounds: Bounds<Pixels>) -> PlotRect {
    PlotRect::local(
        f32::from(bounds.origin.x),
        f32::from(bounds.origin.y),
        f32::from(bounds.size.width),
        f32::from(bounds.size.height),
    )
}

pub(crate) fn measure_mechanics_geometry(
    bounds: Bounds<Pixels>,
    window: &Window,
) -> MechanicsGeometry {
    let (plot, _, origin_y, rem) = plot_rect(bounds, window);
    let height = f32::from(bounds.size.height);
    MechanicsGeometry::from_frame(plot, origin_y, height, rem)
}

pub(crate) fn paint_needle_mechanism(
    geometry: MechanicsGeometry,
    window: &mut Window,
    state: &NeedlePaintState,
    phase: f32,
    p: Palette,
) {
    let origin_y = geometry.origin_y;
    let height = geometry.height;
    let rem = geometry.rem;
    let center_y = geometry.center_y;
    let half_height = geometry.half_height;
    let body_left = geometry.body_left;
    let body_width = geometry.body_width;
    let body_right = geometry.body_right;
    let zero_x = geometry.zero_x;
    let range = state.usable_range;
    let x_for_mm = |mm: f64| geometry.x_for_mm(mm, range);
    let rail_color = limit_color(state.proximity, p);
    let rail_width = (rem * ui_design::NEEDLE_STROKE_WIDTH_REM).max(1.0);
    let rail_top = origin_y + height * 0.14;
    let rail_bottom = origin_y + height * 0.9;
    for limit_mm in [range.min_mm, range.max_mm] {
        let x = x_for_mm(limit_mm);
        paint_dashed_vertical(
            window,
            x,
            rail_top,
            rail_bottom,
            rail_width,
            rem * ui_design::NEEDLE_RAIL_DASH_REM,
            rem * ui_design::NEEDLE_RAIL_DASH_GAP_REM,
            rgb(rail_color).opacity(0.85),
        );
    }
    paint_dashed_vertical(
        window,
        zero_x,
        rail_top,
        rail_bottom,
        (rem * ui_design::HAIRLINE_REM).max(1.0),
        rem * ui_design::NEEDLE_ZERO_LINE_DASH_REM,
        rem * ui_design::NEEDLE_ZERO_LINE_DASH_GAP_REM,
        rgb(p.secondary).opacity(0.75),
    );
    let mut membrane_points = [(0.0_f32, 0.0_f32); 25];
    for (index, slot) in membrane_points.iter_mut().enumerate() {
        let fraction = index as f32 / 24.0;
        let y = origin_y + height * 0.12 + fraction * height * 0.78;
        let wobble = (fraction * std::f32::consts::TAU * 2.4).sin()
            * rem
            * ui_design::NEEDLE_MEMBRANE_WOBBLE_REM;
        *slot = (zero_x + wobble, y);
    }
    paint_polyline(
        window,
        &membrane_points,
        (rem * ui_design::NEEDLE_MEMBRANE_STROKE_WIDTH_REM).max(2.0),
        rgb(p.success).opacity(0.55),
    );
    let body_height = half_height * 0.66;
    let body_top = center_y - body_height / 2.0;
    paint_rect(
        window,
        body_left,
        body_top,
        body_width,
        body_height,
        rgb(p.surface),
        rem * ui_design::NEEDLE_BODY_RADIUS_REM,
    );
    paint_rect(
        window,
        body_left,
        body_top,
        body_width,
        (rem * ui_design::NEEDLE_STROKE_WIDTH_REM).max(1.0),
        rgb(p.border).opacity(0.8),
        rem * ui_design::NEEDLE_BODY_CAP_RADIUS_REM,
    );
    for index in 0..5 {
        let band_fraction = (index as f32 + 0.7) / 6.0;
        let band_x = body_left + body_width * band_fraction;
        let band_width = body_width * 0.09;
        paint_rect(
            window,
            band_x - band_width / 2.0,
            body_top + rem * ui_design::NEEDLE_BAND_INSET_REM,
            band_width,
            body_height - rem * ui_design::NEEDLE_BAND_VERTICAL_INSET_REM,
            rgb(p.accent).opacity(0.32),
            rem * ui_design::NEEDLE_BAND_RADIUS_REM,
        );
    }
    let animated_mm = if state.motion.has_mm_travel() {
        let cycles = state.window_seconds * state.waveform.frequency_hz;
        needle_position_mm(&state.motion, &state.waveform, f64::from(phase) * cycles)
    } else {
        0.0
    };
    let tip_x = if state.motion.has_mm_travel() {
        x_for_mm(animated_mm)
    } else {
        zero_x
    };
    let ball_radius = (half_height * 0.07).max(rem * ui_design::NEEDLE_BALL_MIN_RADIUS_REM);
    let shaft_height = half_height * 0.16;
    let shaft_start = body_right - rem * ui_design::NEEDLE_SHAFT_OVERLAP_REM;
    let shaft_end = (tip_x - ball_radius * 0.8).max(body_right);
    paint_rect(
        window,
        shaft_start,
        center_y - shaft_height / 2.0,
        (shaft_end - shaft_start).max(1.0),
        shaft_height,
        rgb(p.text).opacity(0.72),
        shaft_height / 2.0,
    );
    let needle_height = shaft_height * 0.5;
    paint_rect(
        window,
        body_right,
        center_y - needle_height / 2.0,
        (tip_x - ball_radius - body_right).max(1.0),
        needle_height,
        rgb(p.text).opacity(0.88),
        needle_height / 2.0,
    );
    let tip_color = if state.motion.has_mm_travel() {
        limit_color(state.proximity, p)
    } else {
        p.secondary
    };
    paint_disc(
        window,
        tip_x,
        center_y,
        ball_radius,
        rgb(tip_color).opacity(0.95),
    );
    if state.motion.has_mm_travel() {
        if let Some(extension) = state.envelope.peak_extension_mm() {
            let x = x_for_mm(extension);
            paint_rect(
                window,
                x - rail_width / 2.0,
                center_y - half_height * 0.62,
                rail_width,
                half_height * 0.42,
                rgb(p.accent).opacity(0.65),
                0.0,
            );
        }
        if let Some(retraction) = state.envelope.peak_retraction_mm() {
            let x = x_for_mm(retraction);
            paint_rect(
                window,
                x - rail_width / 2.0,
                center_y - half_height * 0.62,
                rail_width,
                half_height * 0.42,
                rgb(p.accent).opacity(0.65),
                0.0,
            );
        }
        if let (Some(extension), Some(retraction)) = (
            state.envelope.peak_extension_mm(),
            state.envelope.peak_retraction_mm(),
        ) {
            let x_ext = x_for_mm(extension);
            let x_ret = x_for_mm(retraction);
            let marker_y = center_y - half_height * 0.62;
            let marker_width = (rem * ui_design::NEEDLE_FINE_STROKE_WIDTH_REM).max(1.0);
            paint_rect(
                window,
                x_ret.min(x_ext),
                marker_y - marker_width / 2.0,
                (x_ext - x_ret).abs().max(1.0),
                marker_width,
                rgb(p.accent).opacity(0.8),
                0.0,
            );
        }
    }
    if range.calibrated {
        let target_x = x_for_mm(state.target_mm);
        let target_alpha = if state.target_dragging { 1.0 } else { 0.78 };
        paint_rect(
            window,
            target_x - (rem * ui_design::HAIRLINE_REM).max(1.0) / 2.0,
            rail_top,
            (rem * ui_design::HAIRLINE_REM).max(1.0),
            rail_bottom - rail_top,
            rgb(p.accent).opacity(0.32),
            0.0,
        );
        let handle_width = (rem * ui_design::NEEDLE_HANDLE_WIDTH_REM).max(4.0);
        let handle_height = (half_height * 0.18).max(rem * ui_design::NEEDLE_HANDLE_MIN_HEIGHT_REM);
        let handle_y = center_y + half_height * 0.46;
        paint_rect(
            window,
            target_x - handle_width / 2.0,
            handle_y - handle_height / 2.0,
            handle_width,
            handle_height,
            rgb(p.accent).opacity(target_alpha),
            handle_height / 2.0,
        );
        paint_disc(
            window,
            target_x,
            handle_y,
            (rem * ui_design::NEEDLE_HANDLE_DOT_MIN_RADIUS_REM).max(2.0),
            rgb(p.on_accent).opacity(0.95),
        );
    }
    let marker_radius = (rem * ui_design::NEEDLE_MARKER_MIN_RADIUS_REM).max(1.5);
    let marker_x = if state.motion.has_mm_travel() {
        x_for_mm(animated_mm)
    } else {
        zero_x
    };
    paint_disc(
        window,
        marker_x,
        origin_y + height * 0.16,
        marker_radius,
        rgb(tip_color).opacity(0.9),
    );
}

pub(crate) fn paint_combined_plot(
    bounds: Bounds<Pixels>,
    window: &mut Window,
    state: &CombinedPlotState,
    phase: f32,
    p: Palette,
) {
    let (plot, _, _, rem) = plot_rect(bounds, window);
    paint_grid(window, plot, p, rem);
    let (drive_min, drive_max) = waveform_plot_bounds(&state.waveform);
    let drive_axis = ValueAxis::new(drive_min, drive_max);
    let mut drive_points = [(0.0_f32, 0.0_f32); 97];
    fill_waveform_trace(
        &state.waveform,
        state.window_seconds,
        plot,
        drive_axis,
        &mut drive_points,
    );
    let drive_color = match state.waveform.source {
        WaveformSource::ScpiReadback => rgb(p.accent),
        WaveformSource::SavedPreset => rgb(p.accent).opacity(0.6),
    };
    paint_polyline(
        window,
        &drive_points,
        (rem * ui_design::NEEDLE_STROKE_WIDTH_REM).max(1.5),
        drive_color,
    );
    let playhead_x = plot.x(phase);
    paint_dashed_vertical(
        window,
        playhead_x,
        plot.top,
        plot.top + plot.height,
        (rem * ui_design::HAIRLINE_REM).max(1.0),
        rem * ui_design::NEEDLE_PLAYHEAD_DASH_REM,
        rem * ui_design::NEEDLE_PLAYHEAD_DASH_GAP_REM,
        rgb(p.accent).opacity(0.55),
    );
    let playhead_voltage = state
        .waveform
        .value_at_time_v(f64::from(phase) * state.window_seconds);
    paint_disc(
        window,
        playhead_x,
        drive_axis.y(plot, playhead_voltage),
        rem * ui_design::NEEDLE_DOT_RADIUS_REM,
        rgb(p.accent),
    );
    let (lvdt_min, lvdt_max) = state
        .lvdt_trace
        .bounds(state.calibration.is_some(), state.limits);
    let lvdt_axis = ValueAxis::new(lvdt_min, lvdt_max);
    if state.calibration.is_some() {
        for (value, color) in [
            (0.0, rgb(p.secondary).opacity(0.45)),
            (state.limits.min_mm, rgb(p.warning).opacity(0.35)),
            (state.limits.max_mm, rgb(p.warning).opacity(0.35)),
        ] {
            paint_dashed_horizontal(
                window,
                plot.left,
                plot.left + plot.width,
                lvdt_axis.y(plot, value),
                (rem * ui_design::HAIRLINE_REM).max(1.0),
                rem * ui_design::NEEDLE_THRESHOLD_DASH_REM,
                rem * ui_design::NEEDLE_THRESHOLD_DASH_GAP_REM,
                color,
            );
        }
    }
    let trace = state.lvdt_trace.as_slice();
    let mut lvdt_points = [(0.0_f32, 0.0_f32); LVDT_HISTORY_CAPACITY];
    for (slot, &(fraction, value)) in lvdt_points.iter_mut().zip(trace.iter()) {
        *slot = (plot.x(fraction), lvdt_axis.y(plot, value));
    }
    if let Some(points) = lvdt_points.get(..trace.len()) {
        if points.len() >= 2 {
            paint_polyline(
                window,
                points,
                (rem * ui_design::NEEDLE_STROKE_WIDTH_REM).max(1.5),
                rgb(p.success),
            );
        }
        if let Some(&(x, y)) = points.last() {
            paint_disc(
                window,
                x,
                y,
                rem * ui_design::NEEDLE_TRACE_END_RADIUS_REM,
                rgb(p.success),
            );
        }
    }
    if let Some(voltage) = state.motion.raw_mean_voltage_v() {
        let current_value = match state.calibration.as_ref() {
            Some(calibration) => {
                let Ok(value) = calibration.displacement_mm(voltage) else {
                    return;
                };
                Some(value)
            }
            None => Some(voltage),
        };
        if let Some(value) = current_value
            && value.is_finite()
        {
            paint_dashed_horizontal(
                window,
                plot.left,
                plot.left + plot.width,
                lvdt_axis.y(plot, value),
                (rem * ui_design::HAIRLINE_REM).max(1.0),
                rem * ui_design::NEEDLE_CURRENT_VALUE_DASH_REM,
                rem * ui_design::NEEDLE_CURRENT_VALUE_DASH_GAP_REM,
                rgb(p.success).opacity(0.6),
            );
        }
    }
}

pub(crate) fn paint_drive_plot(
    bounds: Bounds<Pixels>,
    window: &mut Window,
    waveform: &AppliedWaveform,
    window_seconds: f64,
    phase: f32,
    p: Palette,
) {
    let (plot, _, _, rem) = plot_rect(bounds, window);
    paint_grid(window, plot, p, rem);
    let (min, max) = waveform_plot_bounds(waveform);
    let axis = ValueAxis::new(min, max);
    let mut points = [(0.0_f32, 0.0_f32); 97];
    fill_waveform_trace(waveform, window_seconds, plot, axis, &mut points);
    paint_polyline(
        window,
        &points,
        (rem * ui_design::NEEDLE_STROKE_WIDTH_REM).max(1.5),
        rgb(p.accent),
    );
    paint_dashed_horizontal(
        window,
        plot.left,
        plot.left + plot.width,
        axis.y(plot, waveform.offset_v),
        (rem * ui_design::HAIRLINE_REM).max(1.0),
        rem * ui_design::NEEDLE_THRESHOLD_DASH_REM,
        rem * ui_design::NEEDLE_THRESHOLD_DASH_GAP_REM,
        rgb(p.secondary).opacity(0.5),
    );
    let playhead_x = plot.x(phase);
    paint_dashed_vertical(
        window,
        playhead_x,
        plot.top,
        plot.top + plot.height,
        (rem * ui_design::HAIRLINE_REM).max(1.0),
        rem * ui_design::NEEDLE_PLAYHEAD_DASH_REM,
        rem * ui_design::NEEDLE_PLAYHEAD_DASH_GAP_REM,
        rgb(p.accent).opacity(0.55),
    );
    let value = waveform.value_at_time_v(f64::from(phase) * window_seconds);
    paint_disc(
        window,
        playhead_x,
        axis.y(plot, value),
        rem * ui_design::NEEDLE_DOT_RADIUS_REM,
        rgb(p.accent),
    );
}

pub(crate) fn paint_lvdt_plot(
    bounds: Bounds<Pixels>,
    window: &mut Window,
    state: &CombinedPlotState,
    phase: f32,
    p: Palette,
) {
    let (plot, _, _, rem) = plot_rect(bounds, window);
    paint_grid(window, plot, p, rem);
    let (min, max) = state
        .lvdt_trace
        .bounds(state.calibration.is_some(), state.limits);
    let axis = ValueAxis::new(min, max);
    if state.calibration.is_some() {
        for (value, color) in [
            (0.0, rgb(p.secondary).opacity(0.45)),
            (state.limits.min_mm, rgb(p.warning).opacity(0.4)),
            (state.limits.max_mm, rgb(p.warning).opacity(0.4)),
        ] {
            paint_dashed_horizontal(
                window,
                plot.left,
                plot.left + plot.width,
                axis.y(plot, value),
                (rem * ui_design::HAIRLINE_REM).max(1.0),
                rem * ui_design::NEEDLE_THRESHOLD_DASH_REM,
                rem * ui_design::NEEDLE_THRESHOLD_DASH_GAP_REM,
                color,
            );
        }
    }
    let trace = state.lvdt_trace.as_slice();
    let mut points = [(0.0_f32, 0.0_f32); LVDT_HISTORY_CAPACITY];
    for (slot, &(fraction, value)) in points.iter_mut().zip(trace.iter()) {
        *slot = (plot.x(fraction), axis.y(plot, value));
    }
    if let Some(painted) = points.get(..trace.len()) {
        if painted.len() >= 2 {
            paint_polyline(
                window,
                painted,
                (rem * ui_design::NEEDLE_STROKE_WIDTH_REM).max(1.5),
                rgb(p.success),
            );
        }
        if let Some(&(x, y)) = painted.last() {
            paint_disc(
                window,
                x,
                y,
                rem * ui_design::NEEDLE_TRACE_END_RADIUS_REM,
                rgb(p.success),
            );
        }
    }
    let playhead_x = plot.x(phase);
    paint_dashed_vertical(
        window,
        playhead_x,
        plot.top,
        plot.top + plot.height,
        (rem * ui_design::HAIRLINE_REM).max(1.0),
        rem * ui_design::NEEDLE_PLAYHEAD_DASH_REM,
        rem * ui_design::NEEDLE_PLAYHEAD_DASH_GAP_REM,
        rgb(p.success).opacity(0.45),
    );
}

pub(crate) fn paint_calibration_graph(
    plot: PlotRect,
    window: &mut Window,
    state: &CalibrationGraphState,
    p: Palette,
) {
    let rem = rem_scale(window);
    paint_grid(window, plot, p, rem);
    let domain = state.domain;
    let x_for = |mm: f64| domain.x_pixel(mm, plot);
    let y_for = |voltage: f64| domain.y_pixel(voltage, plot);
    if state.usable_range.calibrated {
        let left = x_for(state.usable_range.min_mm);
        let right = x_for(state.usable_range.max_mm);
        paint_rect(
            window,
            left,
            plot.top,
            (right - left).max(1.0),
            plot.height,
            rgb(p.accent).opacity(0.08),
            0.0,
        );
        for limit in [state.usable_range.min_mm, state.usable_range.max_mm] {
            paint_dashed_vertical(
                window,
                x_for(limit),
                plot.top,
                plot.top + plot.height,
                (rem * ui_design::NEEDLE_FINE_STROKE_WIDTH_REM).max(1.0),
                rem * ui_design::NEEDLE_CALIBRATION_DASH_REM,
                rem * ui_design::NEEDLE_CALIBRATION_DASH_GAP_REM,
                rgb(p.accent).opacity(0.6),
            );
        }
    }
    paint_dashed_vertical(
        window,
        x_for(0.0),
        plot.top,
        plot.top + plot.height,
        (rem * ui_design::HAIRLINE_REM).max(1.0),
        rem * ui_design::NEEDLE_CALIBRATION_DASH_REM,
        rem * ui_design::NEEDLE_CALIBRATION_DASH_GAP_REM,
        rgb(p.secondary).opacity(0.7),
    );
    for limit in [state.limits.min_mm, state.limits.max_mm] {
        paint_dashed_vertical(
            window,
            x_for(limit),
            plot.top,
            plot.top + plot.height,
            (rem * ui_design::NEEDLE_FINE_STROKE_WIDTH_REM).max(1.0),
            rem * ui_design::NEEDLE_CALIBRATION_LIMIT_DASH_REM,
            rem * ui_design::NEEDLE_CALIBRATION_LIMIT_DASH_GAP_REM,
            rgb(p.warning).opacity(0.4),
        );
    }
    if let (Some(point_a), Some(point_b)) = (state.point_a, state.point_b) {
        paint_polyline(
            window,
            &[
                (x_for(point_a.position_mm), y_for(point_a.voltage_v)),
                (x_for(point_b.position_mm), y_for(point_b.voltage_v)),
            ],
            (rem * ui_design::NEEDLE_FINE_STROKE_WIDTH_REM).max(1.0),
            rgb(p.accent).opacity(0.4),
        );
    }
    if let Some(candidate) = state.candidate.as_ref() {
        let start = (domain.min_mm, candidate.voltage_for_mm(domain.min_mm));
        let end = (domain.max_mm, candidate.voltage_for_mm(domain.max_mm));
        let points = [
            (x_for(start.0), y_for(start.1)),
            (x_for(end.0), y_for(end.1)),
        ];
        paint_polyline(
            window,
            &points,
            (rem * ui_design::NEEDLE_FINE_STROKE_WIDTH_REM).max(1.0),
            rgb(p.accent).opacity(if state.calibration.is_some() {
                0.55
            } else {
                0.95
            }),
        );
    }
    if let Some(calibration) = state.calibration.as_ref() {
        let start = (domain.min_mm, calibration.voltage_for_mm(domain.min_mm));
        let end = (domain.max_mm, calibration.voltage_for_mm(domain.max_mm));
        let points = [
            (x_for(start.0), y_for(start.1)),
            (x_for(end.0), y_for(end.1)),
        ];
        paint_polyline(
            window,
            &points,
            (rem * ui_design::NEEDLE_STROKE_WIDTH_REM).max(1.5),
            rgb(p.success),
        );
        paint_disc(
            window,
            x_for(0.0),
            y_for(calibration.zero_voltage_v),
            rem * ui_design::NEEDLE_DOT_RADIUS_REM,
            rgb(p.success),
        );
    }
    if let Some(voltage) = state.live_voltage_v {
        paint_dashed_horizontal(
            window,
            plot.left,
            plot.left + plot.width,
            y_for(voltage),
            (rem * ui_design::HAIRLINE_REM).max(1.0),
            rem * ui_design::NEEDLE_CALIBRATION_LIVE_DASH_REM,
            rem * ui_design::NEEDLE_CALIBRATION_LIVE_DASH_GAP_REM,
            rgb(p.accent).opacity(0.55),
        );
        paint_disc(
            window,
            plot.left + plot.width - rem * ui_design::NEEDLE_LIVE_MARKER_INSET_REM,
            y_for(voltage),
            rem * ui_design::NEEDLE_LIVE_DOT_RADIUS_REM,
            rgb(p.accent),
        );
    }
    for (point, color) in [(state.point_a, p.accent), (state.point_b, p.warning)] {
        if let Some(point) = point {
            paint_disc(
                window,
                x_for(point.position_mm),
                y_for(point.voltage_v),
                rem * ui_design::NEEDLE_CALIBRATION_POINT_RADIUS_REM,
                rgb(color),
            );
        }
    }
}
