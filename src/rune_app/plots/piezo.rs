use std::sync::Arc;

use rune::{
    Cx, Drag, El, Key, KeyEvent, LineCap, MagnifyEvent, Path, Phase, Shape, Tx, WheelEvent,
    canvas_with, col, row, text,
};

use crate::rune_app::state::AppState;
use crate::rune_ui::tokens::{SPACE_SM_REM, SPACE_XS_REM};
use crate::rune_ui::{Palette, rem_size_for_width};

use super::math::{
    PIEZO_BUCKET_COUNT, PIEZO_BUCKET_US, PIEZO_GRAPH_WINDOW_US, PiezoBucket, PiezoSignalStats,
    PiezoViewport, PlotGeometry, PlotRect, TimeSpan, ValueAxis, bucket_onsets, clamp_f32,
    fraction_between, sanitize_dimension, sanitize_rem, signal_stats, value_at_fraction,
};
use super::style::{
    HAIRLINE_REM, PIEZO_CANVAS_HEIGHT_REM, PIEZO_CLICK_SLOP_REM, PIEZO_ONSET_TICK_HEIGHT_REM,
    PIEZO_ONSET_TICK_WIDTH_REM, PIEZO_PLOT_PAD_REM, PIEZO_SELECTION_HANDLE_WIDTH_REM,
    PIEZO_SELECTION_RADIUS_REM, PIEZO_STROKE_WIDTH_REM, push_rect, push_rounded_rect,
    surface_shape,
};

#[derive(Clone, Debug, PartialEq)]
pub struct PiezoPlotSnapshot {
    pub sequence: u64,
    pub window_start_us: u64,
    pub window_end_us: u64,
    pub buckets: Vec<PiezoBucket>,
    pub stats: PiezoSignalStats,
    pub onsets: Vec<usize>,
}

impl PiezoPlotSnapshot {
    pub fn from_buckets(
        sequence: u64,
        window_start_us: u64,
        window_end_us: u64,
        buckets: &[PiezoBucket],
    ) -> Self {
        let mut clean: Vec<PiezoBucket> = buckets
            .iter()
            .copied()
            .filter(|bucket| bucket.is_finite())
            .collect();
        if clean.len() > PIEZO_BUCKET_COUNT {
            let skip = clean.len().saturating_sub(PIEZO_BUCKET_COUNT);
            clean = clean.into_iter().skip(skip).collect();
        }
        clean.sort_by_key(|bucket| bucket.start_us);
        let mut start_us = window_start_us;
        let mut end_us = window_end_us;
        if let (Some(first), Some(last)) = (clean.first(), clean.last())
            && end_us <= start_us
        {
            start_us = first.start_us;
            end_us = last.start_us.saturating_add(PIEZO_BUCKET_US);
        }
        if end_us <= start_us {
            end_us = start_us.saturating_add(PIEZO_GRAPH_WINDOW_US);
        }
        let stats = signal_stats(&clean);
        let onsets = bucket_onsets(&clean);
        Self {
            sequence,
            window_start_us: start_us,
            window_end_us: end_us,
            buckets: clean,
            stats,
            onsets,
        }
    }

    pub fn bucket_count(&self) -> usize {
        self.buckets.len()
    }

    pub fn onset_count(&self) -> usize {
        self.onsets.len()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PiezoSelection {
    Empty,
    Committed { range: TimeSpan, frozen: bool },
}

impl Default for PiezoSelection {
    fn default() -> Self {
        Self::Empty
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PiezoPointerGesture {
    Idle {
        hover_us: Option<u64>,
    },
    Panning {
        origin_x: f32,
        last_x: f32,
        start_viewport: PiezoViewport,
    },
    Selecting {
        anchor_us: u64,
        current_us: u64,
        freeze_on_commit: bool,
    },
}

impl Default for PiezoPointerGesture {
    fn default() -> Self {
        Self::Idle { hover_us: None }
    }
}

impl PiezoPointerGesture {
    pub fn hover_us(&self) -> Option<u64> {
        match self {
            Self::Idle { hover_us } => *hover_us,
            Self::Panning { .. } | Self::Selecting { .. } => None,
        }
    }

    pub fn is_idle(&self) -> bool {
        matches!(self, Self::Idle { .. })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PiezoKeyAction {
    CycleCentreView,
    ExitFocusMode,
    ZoomIn,
    ZoomOut,
    ResetView,
    PanLeft,
    PanRight,
}

impl PiezoKeyAction {
    pub fn from_key_event(event: &KeyEvent) -> Option<Self> {
        match &event.key {
            Key::Text(value) if value == "c" || value == "C" => Some(Self::CycleCentreView),
            Key::Escape => Some(Self::ExitFocusMode),
            Key::Text(value) if value == "+" || value == "=" => Some(Self::ZoomIn),
            Key::Text(value) if value == "-" || value == "_" => Some(Self::ZoomOut),
            Key::Text(value) if value == "0" => Some(Self::ResetView),
            Key::Left => Some(Self::PanLeft),
            Key::Right => Some(Self::PanRight),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PiezoAction {
    PointerDown { x: f32, shift: bool },
    PointerMove { x: f32 },
    PointerUp { x: f32, cancelled: bool },
    ZoomBy { fraction: f32, factor: f32 },
    Key(PiezoKeyAction),
}

#[derive(Clone, Debug, PartialEq)]
pub struct PiezoPlotState {
    pub viewport: PiezoViewport,
    pub viewport_before_magnify: Option<PiezoViewport>,
    pub frame_start_us: u64,
    pub frame_end_us: u64,
    pub pointer: PiezoPointerGesture,
    pub selection: PiezoSelection,
    snapshot: Option<Arc<PiezoPlotSnapshot>>,
}

impl Default for PiezoPlotState {
    fn default() -> Self {
        Self {
            viewport: PiezoViewport::default(),
            viewport_before_magnify: None,
            frame_start_us: 0,
            frame_end_us: PIEZO_GRAPH_WINDOW_US,
            pointer: PiezoPointerGesture::default(),
            selection: PiezoSelection::Empty,
            snapshot: None,
        }
    }
}

impl PiezoPlotState {
    pub fn snapshot(&self) -> Option<&PiezoPlotSnapshot> {
        self.snapshot.as_deref()
    }

    pub fn snapshot_arc(&self) -> Option<Arc<PiezoPlotSnapshot>> {
        self.snapshot.clone()
    }

    pub fn visible_window(&self) -> (u64, u64) {
        self.viewport
            .visible_window(self.frame_start_us, self.frame_end_us)
    }

    pub fn ingest_buckets(
        &mut self,
        sequence: u64,
        window_start_us: u64,
        window_end_us: u64,
        buckets: &[PiezoBucket],
    ) -> bool {
        let snapshot =
            PiezoPlotSnapshot::from_buckets(sequence, window_start_us, window_end_us, buckets);
        if let Some(current) = self.snapshot.as_deref()
            && current.sequence == snapshot.sequence
            && current.window_start_us == snapshot.window_start_us
            && current.window_end_us == snapshot.window_end_us
            && current.buckets == snapshot.buckets
        {
            return false;
        }
        self.frame_start_us = snapshot.window_start_us;
        self.frame_end_us = snapshot.window_end_us;
        self.snapshot = Some(Arc::new(snapshot));
        true
    }

    pub fn ingest_snapshot(&mut self, snapshot: PiezoPlotSnapshot) -> bool {
        let bounded = PiezoPlotSnapshot::from_buckets(
            snapshot.sequence,
            snapshot.window_start_us,
            snapshot.window_end_us,
            &snapshot.buckets,
        );
        if let Some(current) = self.snapshot.as_deref()
            && current.sequence == bounded.sequence
            && current.window_start_us == bounded.window_start_us
            && current.window_end_us == bounded.window_end_us
            && current.buckets == bounded.buckets
        {
            return false;
        }
        self.frame_start_us = bounded.window_start_us;
        self.frame_end_us = bounded.window_end_us;
        self.snapshot = Some(Arc::new(bounded));
        true
    }

    pub fn frame_range(&self) -> (u64, u64) {
        (self.frame_start_us, self.frame_end_us)
    }

    pub fn overlay_range(&self) -> Option<TimeSpan> {
        match self.pointer {
            PiezoPointerGesture::Selecting {
                anchor_us,
                current_us,
                ..
            } => Some(TimeSpan::normalized(anchor_us, current_us)),
            PiezoPointerGesture::Idle { .. } | PiezoPointerGesture::Panning { .. } => {
                match self.selection {
                    PiezoSelection::Empty => None,
                    PiezoSelection::Committed { range, .. } => Some(range),
                }
            }
        }
    }

    pub fn committed_selection(&self) -> Option<TimeSpan> {
        match self.selection {
            PiezoSelection::Committed { range, .. } => Some(range),
            PiezoSelection::Empty => None,
        }
    }

    pub fn has_selection_freeze(&self) -> bool {
        match self.selection {
            PiezoSelection::Committed { frozen, .. } => frozen,
            PiezoSelection::Empty => false,
        }
    }

    pub fn time_at_x(&self, x: f32, geometry: PlotGeometry) -> Option<u64> {
        self.snapshot.as_ref()?;
        let plot = geometry.plot_rect(PIEZO_PLOT_PAD_REM);
        let fraction = plot.fraction_x(x)?;
        let (start, end) = self.visible_window();
        if end <= start {
            return None;
        }
        Some(value_at_fraction(start, end, fraction))
    }

    pub fn zoom_at_fraction(&mut self, fraction: f32, factor: f32) -> bool {
        let before = self.viewport;
        self.viewport
            .zoom_at(self.frame_start_us, self.frame_end_us, fraction, factor);
        self.viewport != before
    }

    pub fn pan_pixels(&mut self, dx_px: f32, geometry: PlotGeometry) -> bool {
        if !dx_px.is_finite() {
            return false;
        }
        let plot = geometry.plot_rect(PIEZO_PLOT_PAD_REM);
        if plot.width <= 0.0 {
            return false;
        }
        let (start, end) = self.visible_window();
        if end <= start {
            return false;
        }
        let delta_us = -(f64::from(dx_px) / f64::from(plot.width)) * (end - start) as f64;
        if !delta_us.is_finite() {
            return false;
        }
        let delta = delta_us.round();
        let delta = if delta > i64::MAX as f64 {
            i64::MAX
        } else if delta < i64::MIN as f64 {
            i64::MIN
        } else {
            delta as i64
        };
        let before = self.viewport;
        self.viewport
            .pan_by(self.frame_start_us, self.frame_end_us, delta);
        self.viewport != before
    }

    pub fn reset_view(&mut self) {
        self.viewport.reset();
        self.viewport_before_magnify = None;
        self.selection = PiezoSelection::Empty;
        self.pointer = PiezoPointerGesture::Idle { hover_us: None };
    }

    pub fn clear_selection(&mut self) {
        self.selection = PiezoSelection::Empty;
        let zoom = self.viewport.zoom();
        self.viewport = PiezoViewport::Live { zoom };
    }

    pub fn restore_viewport_before_magnify(&mut self) -> bool {
        match self.viewport_before_magnify.take() {
            Some(viewport) => {
                self.viewport = viewport;
                true
            }
            None => false,
        }
    }

    pub fn apply(&mut self, action: PiezoAction, geometry: PlotGeometry) -> bool {
        match action {
            PiezoAction::PointerDown { x, shift } => {
                let Some(time_us) = self.time_at_x(x, geometry) else {
                    return false;
                };
                if shift || self.viewport.zoom() <= 1.0 {
                    self.pointer = PiezoPointerGesture::Selecting {
                        anchor_us: time_us,
                        current_us: time_us,
                        freeze_on_commit: shift,
                    };
                } else {
                    self.pointer = PiezoPointerGesture::Panning {
                        origin_x: x,
                        last_x: x,
                        start_viewport: self.viewport,
                    };
                }
                true
            }
            PiezoAction::PointerMove { x } => match self.pointer {
                PiezoPointerGesture::Panning {
                    origin_x,
                    last_x,
                    start_viewport,
                } => {
                    if self.pan_pixels(x - last_x, geometry) {
                        self.pointer = PiezoPointerGesture::Panning {
                            origin_x,
                            last_x: x,
                            start_viewport,
                        };
                        true
                    } else if x.is_finite() && x != last_x {
                        self.pointer = PiezoPointerGesture::Panning {
                            origin_x,
                            last_x: x,
                            start_viewport,
                        };
                        true
                    } else {
                        false
                    }
                }
                PiezoPointerGesture::Selecting {
                    anchor_us,
                    current_us,
                    freeze_on_commit,
                } => {
                    let Some(time_us) = self.time_at_x(x, geometry) else {
                        return false;
                    };
                    if time_us == current_us {
                        return false;
                    }
                    self.pointer = PiezoPointerGesture::Selecting {
                        anchor_us,
                        current_us: time_us,
                        freeze_on_commit,
                    };
                    true
                }
                PiezoPointerGesture::Idle { .. } => false,
            },
            PiezoAction::PointerUp { x, cancelled } => match self.pointer {
                PiezoPointerGesture::Selecting {
                    anchor_us,
                    current_us,
                    freeze_on_commit,
                } => {
                    if cancelled {
                        self.pointer = PiezoPointerGesture::Idle {
                            hover_us: self.time_at_x(x, geometry),
                        };
                        return true;
                    }
                    let final_current = self.time_at_x(x, geometry).unwrap_or(current_us);
                    let range = TimeSpan::normalized(anchor_us, final_current);
                    if range.span_us() >= PiezoViewport::MIN_SELECTION_US {
                        if self.viewport_before_magnify.is_none() {
                            self.viewport_before_magnify = Some(self.viewport);
                        }
                        if freeze_on_commit {
                            self.viewport.show_range(range.start_us, range.end_us);
                        } else {
                            self.viewport.zoom_to_span(range.span_us());
                        }
                        self.selection = PiezoSelection::Committed {
                            range,
                            frozen: freeze_on_commit,
                        };
                    }
                    self.pointer = PiezoPointerGesture::Idle {
                        hover_us: self.time_at_x(x, geometry),
                    };
                    true
                }
                PiezoPointerGesture::Panning {
                    origin_x,
                    start_viewport,
                    ..
                } => {
                    let slop = sanitize_rem(geometry.rem) * PIEZO_CLICK_SLOP_REM;
                    if cancelled {
                        self.viewport = start_viewport;
                    } else if x.is_finite()
                        && (x - origin_x).abs() < slop
                        && !matches!(self.selection, PiezoSelection::Empty)
                    {
                        self.clear_selection();
                    }
                    self.pointer = PiezoPointerGesture::Idle {
                        hover_us: self.time_at_x(x, geometry),
                    };
                    true
                }
                PiezoPointerGesture::Idle { hover_us } => {
                    let next = self.time_at_x(x, geometry);
                    if next == hover_us {
                        return false;
                    }
                    self.pointer = PiezoPointerGesture::Idle { hover_us: next };
                    true
                }
            },
            PiezoAction::ZoomBy { fraction, factor } => self.zoom_at_fraction(fraction, factor),
            PiezoAction::Key(action) => self.apply_key(action),
        }
    }

    fn apply_key(&mut self, action: PiezoKeyAction) -> bool {
        match action {
            PiezoKeyAction::CycleCentreView => false,
            PiezoKeyAction::ExitFocusMode => match self.pointer {
                PiezoPointerGesture::Selecting { .. } => {
                    self.pointer = PiezoPointerGesture::Idle { hover_us: None };
                    true
                }
                PiezoPointerGesture::Panning { .. } => {
                    self.pointer = PiezoPointerGesture::Idle { hover_us: None };
                    true
                }
                PiezoPointerGesture::Idle { .. } => {
                    if matches!(self.selection, PiezoSelection::Committed { .. }) {
                        self.clear_selection();
                        self.restore_viewport_before_magnify();
                        self.pointer = PiezoPointerGesture::Idle { hover_us: None };
                        true
                    } else if self.restore_viewport_before_magnify() {
                        self.pointer = PiezoPointerGesture::Idle { hover_us: None };
                        true
                    } else {
                        false
                    }
                }
            },
            PiezoKeyAction::ZoomIn => self.zoom_at_fraction(0.5, 1.25),
            PiezoKeyAction::ZoomOut => self.zoom_at_fraction(0.5, 0.8),
            PiezoKeyAction::ResetView => {
                self.reset_view();
                true
            }
            PiezoKeyAction::PanLeft | PiezoKeyAction::PanRight => {
                let (start, end) = self.visible_window();
                if end <= start {
                    return false;
                }
                let step = ((end - start) / 10).max(1) as i64;
                let signed = if matches!(action, PiezoKeyAction::PanLeft) {
                    -step
                } else {
                    step
                };
                let before = self.viewport;
                self.viewport
                    .pan_by(self.frame_start_us, self.frame_end_us, signed);
                self.viewport != before
            }
        }
    }
}

pub fn piezo_shape(
    state: &PiezoPlotState,
    width: f32,
    height: f32,
    rem: f32,
    palette: Palette,
) -> Shape {
    let rem = sanitize_rem(rem);
    let width = sanitize_dimension(width, rem);
    let height = sanitize_dimension(height, rem);
    let mut shape = surface_shape(width, height, rem, palette);
    let plot = PlotRect::from_canvas(0.0, 0.0, width, height, rem, PIEZO_PLOT_PAD_REM);
    let grid_width = rem * HAIRLINE_REM;
    let border = Palette::color(palette.border);
    for fraction in [0.25_f32, 0.5, 0.75] {
        let y = plot.y(fraction);
        shape = push_rect(
            shape,
            plot.left,
            y - grid_width * 0.5,
            plot.width,
            grid_width,
            border.alpha(0.45),
        );
    }
    let Some(snapshot) = state.snapshot() else {
        return shape;
    };
    let (visible_start, visible_end) = state.visible_window();
    if visible_end <= visible_start {
        return shape;
    }
    let mut data_min = f32::INFINITY;
    let mut data_max = f32::NEG_INFINITY;
    let mut visible_count = 0usize;
    for bucket in &snapshot.buckets {
        if !bucket.is_finite() {
            continue;
        }
        if bucket.start_us.saturating_add(PIEZO_BUCKET_US) <= visible_start
            || bucket.start_us >= visible_end
        {
            continue;
        }
        data_min = data_min.min(bucket.min_mv);
        data_max = data_max.max(bucket.max_mv);
        visible_count += 1;
    }
    if visible_count == 0 || !data_min.is_finite() || !data_max.is_finite() {
        return shape;
    }
    let range_pad = (data_max - data_min).max(1.0) * 0.12;
    let axis = ValueAxis::new(
        f64::from(data_min - range_pad),
        f64::from(data_max + range_pad),
    );
    let visible_span = visible_end.saturating_sub(visible_start) as f32;
    let bucket_width = plot.width * PIEZO_BUCKET_US as f32 / visible_span;
    if !bucket_width.is_finite() || bucket_width <= 0.0 {
        return shape;
    }
    let handle_width = rem * PIEZO_SELECTION_HANDLE_WIDTH_REM;
    let stride = if bucket_width >= handle_width {
        1
    } else {
        ((handle_width / bucket_width).ceil() as usize).max(1)
    };
    let quad_width = (bucket_width * stride as f32)
        .max(handle_width)
        .min(plot.width);
    let accent = Palette::color(palette.accent);
    let stroke_width = rem * PIEZO_STROKE_WIDTH_REM;
    let min_height = rem * HAIRLINE_REM;
    let mut median_path = Path::new();
    let mut has_median = false;
    for (index, bucket) in snapshot.buckets.iter().enumerate() {
        if stride > 1 && index % stride != 0 {
            continue;
        }
        if !bucket.is_finite() {
            continue;
        }
        if bucket.start_us.saturating_add(PIEZO_BUCKET_US) <= visible_start
            || bucket.start_us >= visible_end
        {
            continue;
        }
        let fraction = fraction_between(visible_start, visible_end, bucket.start_us);
        let x = plot.x(fraction);
        let max_x = (plot.right() - quad_width).max(plot.left);
        let rect_x = clamp_f32(x, plot.left, max_x);
        let q3_y = axis.y(plot, f64::from(bucket.q3_mv));
        let q1_y = axis.y(plot, f64::from(bucket.q1_mv));
        let band_top = q3_y.min(q1_y);
        let band_height = (q1_y - q3_y).abs().max(min_height).min(plot.height);
        let band_top = clamp_f32(
            band_top,
            plot.top,
            (plot.bottom() - band_height).max(plot.top),
        );
        shape = push_rect(
            shape,
            rect_x,
            band_top,
            quad_width,
            band_height,
            accent.alpha(0.3),
        );
        let center_x = rect_x + quad_width * 0.5;
        let min_y = axis.y(plot, f64::from(bucket.min_mv));
        let max_y = axis.y(plot, f64::from(bucket.max_mv));
        let wick_top = min_y.min(max_y);
        let wick_height = (max_y - min_y).abs().max(min_height).min(plot.height);
        let wick_top = clamp_f32(
            wick_top,
            plot.top,
            (plot.bottom() - wick_height).max(plot.top),
        );
        let wick_x = clamp_f32(
            center_x - handle_width * 0.5,
            plot.left,
            (plot.right() - handle_width).max(plot.left),
        );
        shape = push_rect(
            shape,
            wick_x,
            wick_top,
            handle_width,
            wick_height,
            accent.alpha(0.45),
        );
        let median_y = axis.y(plot, f64::from(bucket.median_mv));
        if has_median {
            median_path = median_path.line_to([center_x, median_y]);
        } else {
            median_path = median_path.move_to([center_x, median_y]);
            has_median = true;
        }
    }
    if has_median {
        shape = shape.stroke_path(&median_path, stroke_width, LineCap::Round, accent);
    }
    if let Some(range) = state.overlay_range() {
        let start_fraction = fraction_between(visible_start, visible_end, range.start_us);
        let end_fraction = fraction_between(visible_start, visible_end, range.end_us);
        let x0 = plot.x(start_fraction);
        let x1 = plot.x(end_fraction);
        let width_px = (x1 - x0).abs().max(handle_width).min(plot.width);
        let left = clamp_f32(
            x0.min(x1),
            plot.left,
            (plot.right() - width_px).max(plot.left),
        );
        shape = push_rounded_rect(
            shape,
            left,
            plot.top,
            width_px,
            plot.height,
            rem * PIEZO_SELECTION_RADIUS_REM,
            accent.alpha(0.12),
        );
        for edge_x in [x0, x1] {
            let edge_left = clamp_f32(
                edge_x - handle_width * 0.5,
                plot.left,
                (plot.right() - handle_width).max(plot.left),
            );
            shape = push_rect(
                shape,
                edge_left,
                plot.top,
                handle_width,
                plot.height,
                accent.alpha(0.8),
            );
        }
    }
    let danger = Palette::color(palette.danger);
    let tick_width = rem * PIEZO_ONSET_TICK_WIDTH_REM;
    let tick_height = (rem * PIEZO_ONSET_TICK_HEIGHT_REM).min(plot.height);
    for &index in &snapshot.onsets {
        let Some(bucket) = snapshot.buckets.get(index) else {
            continue;
        };
        if bucket.start_us.saturating_add(PIEZO_BUCKET_US) <= visible_start
            || bucket.start_us >= visible_end
        {
            continue;
        }
        let fraction = fraction_between(visible_start, visible_end, bucket.start_us);
        let x = plot.x(fraction);
        let left = clamp_f32(x, plot.left, (plot.right() - tick_width).max(plot.left));
        shape = push_rect(shape, left, plot.top, tick_width, tick_height, danger);
    }
    shape
}

pub fn piezo_view(app: &AppState, cx: &mut Cx<AppState>) -> El {
    let rem = rem_size_for_width(cx.window_width());
    let palette = Palette::for_dark(cx.system_dark());
    let paint_state = app.plots.piezo.clone();
    let has_snapshot = paint_state.snapshot().is_some();
    let status_text = if has_snapshot {
        "Quantiles, onsets and selection"
    } else {
        "Waiting for piezo samples"
    };
    let canvas = canvas_with(move |size, _| {
        let width = size.first().copied().unwrap_or(0.0);
        let height = size.get(1).copied().unwrap_or(0.0);
        piezo_shape(&paint_state, width, height, rem, palette)
    })
    .key("piezo-contact-plot")
    .role("img")
    .label("Piezo contact quantiles and onsets")
    .w_full()
    .h(rem * PIEZO_CANVAS_HEIGHT_REM)
    .focusable(true)
    .on_drag(move |app: &mut AppState, drag: &mut Drag, _tx: &mut Tx| {
        let geometry = PlotGeometry::new(drag.w, drag.h, rem);
        let action = match drag.phase {
            Phase::Down => PiezoAction::PointerDown {
                x: drag.x,
                shift: drag.press_mods().shift,
            },
            Phase::Move => PiezoAction::PointerMove { x: drag.x },
            Phase::Up => PiezoAction::PointerUp {
                x: drag.x,
                cancelled: drag.cancelled(),
            },
        };
        app.plots.piezo.apply(action, geometry);
    })
    .on_wheel(
        move |app: &mut AppState, event: WheelEvent, _tx: &mut Tx| -> bool {
            let factor = (-event.dy * 0.01).exp2();
            app.plots.piezo.apply(
                PiezoAction::ZoomBy {
                    fraction: 0.5,
                    factor,
                },
                PlotGeometry::default(),
            )
        },
    )
    .on_magnify(
        move |app: &mut AppState, event: MagnifyEvent, _tx: &mut Tx| -> bool {
            let factor = (1.0 + event.delta).max(0.1);
            app.plots.piezo.apply(
                PiezoAction::ZoomBy {
                    fraction: 0.5,
                    factor,
                },
                PlotGeometry::default(),
            )
        },
    )
    .on_key(
        move |app: &mut AppState, event: &KeyEvent, _tx: &mut Tx| -> bool {
            let Some(action) = PiezoKeyAction::from_key_event(event) else {
                return false;
            };
            app.plots
                .piezo
                .apply(PiezoAction::Key(action), PlotGeometry::default())
        },
    );
    col()
        .key("piezo-contact-pane")
        .role("group")
        .label("Piezo contact")
        .w_full()
        .gap(rem * SPACE_XS_REM)
        .child(
            row()
                .key("piezo-contact-header")
                .items_center()
                .gap(rem * SPACE_SM_REM)
                .child(text("Piezo contact").color(Palette::color(palette.text)))
                .child(text(status_text).color(Palette::color(palette.secondary))),
        )
        .child(canvas)
}

#[cfg(test)]
mod tests {
    use super::super::style::assert_shape_finite_bounded;
    use super::*;

    fn buckets(count: usize) -> Vec<PiezoBucket> {
        (0..count)
            .map(|index| {
                let mv = 20.0 + (index % 5) as f32;
                PiezoBucket {
                    start_us: index as u64 * PIEZO_BUCKET_US,
                    min_mv: mv - 2.0,
                    q1_mv: mv - 1.0,
                    median_mv: mv,
                    q3_mv: mv + 1.0,
                    max_mv: mv + 2.0,
                    samples: 10,
                }
            })
            .collect()
    }

    fn populated_state() -> PiezoPlotState {
        let mut state = PiezoPlotState::default();
        assert!(state.ingest_buckets(1, 0, PIEZO_GRAPH_WINDOW_US, &buckets(100),));
        state
    }

    #[test]
    fn snapshot_caps_buckets_and_ingests_idempotently() {
        let mut large = buckets(1_200);
        large[1_199].start_us = PIEZO_GRAPH_WINDOW_US;
        let snapshot = PiezoPlotSnapshot::from_buckets(7, 0, PIEZO_GRAPH_WINDOW_US, &large);
        assert_eq!(snapshot.bucket_count(), PIEZO_BUCKET_COUNT);
        assert_eq!(
            snapshot.buckets.first().expect("first").start_us,
            200 * PIEZO_BUCKET_US
        );
        assert!(snapshot.onset_count() <= snapshot.bucket_count());
        assert_eq!(snapshot.stats.samples, PIEZO_BUCKET_COUNT * 10);
        let mut state = PiezoPlotState::default();
        assert!(state.ingest_buckets(5, 0, PIEZO_GRAPH_WINDOW_US, &buckets(100)));
        assert!(!state.ingest_buckets(5, 0, PIEZO_GRAPH_WINDOW_US, &buckets(100)));
        assert!(state.ingest_buckets(6, 0, PIEZO_GRAPH_WINDOW_US, &buckets(100)));
        assert_eq!(state.snapshot().expect("snapshot").sequence, 6);
        assert_eq!(state.frame_range(), (0, PIEZO_GRAPH_WINDOW_US));
    }

    #[test]
    fn pointer_selection_commits_freezes_and_escape_restores_viewport() {
        let mut state = populated_state();
        let geometry = PlotGeometry::new(800.0, 240.0, 16.0);
        assert_eq!(state.time_at_x(10.0, geometry), Some(0));
        assert_eq!(
            state.time_at_x(790.0, geometry),
            Some(PIEZO_GRAPH_WINDOW_US)
        );
        assert_eq!(state.time_at_x(f32::NAN, geometry), None);
        assert!(state.apply(
            PiezoAction::PointerDown {
                x: 100.0,
                shift: true
            },
            geometry
        ));
        assert!(state.apply(PiezoAction::PointerMove { x: 500.0 }, geometry));
        let draft = state.overlay_range().expect("draft selection");
        assert!(draft.span_us() >= PiezoViewport::MIN_SELECTION_US);
        assert!(state.apply(
            PiezoAction::PointerUp {
                x: 500.0,
                cancelled: false
            },
            geometry
        ));
        let committed = state.committed_selection().expect("committed selection");
        assert_eq!(committed, draft);
        assert!(state.has_selection_freeze());
        assert!(state.viewport.zoom() > 1.0);
        let visible = state.visible_window();
        assert!(visible.0 <= committed.start_us && visible.1 >= committed.end_us);
        assert!(state.apply(
            PiezoAction::Key(PiezoKeyAction::ExitFocusMode),
            PlotGeometry::default()
        ));
        assert_eq!(state.selection, PiezoSelection::Empty);
        assert_eq!(state.viewport, PiezoViewport::default());
        assert!(!state.has_selection_freeze());
    }

    #[test]
    fn short_selection_is_ignored_and_live_selection_zooms_span() {
        let mut state = populated_state();
        let geometry = PlotGeometry::new(800.0, 240.0, 16.0);
        assert!(state.apply(
            PiezoAction::PointerDown {
                x: 200.0,
                shift: false
            },
            geometry
        ));
        assert!(state.apply(
            PiezoAction::PointerUp {
                x: 200.0,
                cancelled: false
            },
            geometry
        ));
        assert_eq!(state.selection, PiezoSelection::Empty);
        assert!(state.apply(
            PiezoAction::PointerDown {
                x: 100.0,
                shift: false
            },
            geometry
        ));
        assert!(state.apply(PiezoAction::PointerMove { x: 600.0 }, geometry));
        assert!(state.apply(
            PiezoAction::PointerUp {
                x: 600.0,
                cancelled: false
            },
            geometry
        ));
        assert!(matches!(
            state.selection,
            PiezoSelection::Committed { frozen: false, .. }
        ));
        assert!(state.viewport.zoom() > 1.0);
        assert!(!state.has_selection_freeze());
    }

    #[test]
    fn panning_restores_on_cancel_and_short_pan_clears_selection() {
        let mut state = populated_state();
        let geometry = PlotGeometry::new(800.0, 240.0, 16.0);
        state.zoom_at_fraction(0.5, 2.0);
        let start_viewport = state.viewport;
        assert!(state.apply(
            PiezoAction::PointerDown {
                x: 400.0,
                shift: false
            },
            geometry
        ));
        assert!(matches!(state.pointer, PiezoPointerGesture::Panning { .. }));
        assert!(state.apply(PiezoAction::PointerMove { x: 480.0 }, geometry));
        let moved_viewport = state.viewport;
        assert_ne!(moved_viewport, start_viewport);
        assert!(state.apply(
            PiezoAction::PointerUp {
                x: 480.0,
                cancelled: true
            },
            geometry
        ));
        assert_eq!(state.viewport, start_viewport);
        assert!(state.apply(
            PiezoAction::PointerDown {
                x: 100.0,
                shift: true
            },
            geometry
        ));
        assert!(state.apply(PiezoAction::PointerMove { x: 500.0 }, geometry));
        assert!(state.apply(
            PiezoAction::PointerUp {
                x: 500.0,
                cancelled: false
            },
            geometry
        ));
        assert!(matches!(state.selection, PiezoSelection::Committed { .. }));
        assert!(state.apply(
            PiezoAction::PointerDown {
                x: 400.0,
                shift: false
            },
            geometry
        ));
        assert!(state.apply(
            PiezoAction::PointerUp {
                x: 401.0,
                cancelled: false
            },
            geometry
        ));
        assert_eq!(state.selection, PiezoSelection::Empty);
    }

    #[test]
    fn cancelled_draft_clears_overlay_and_keys_drive_viewport() {
        let mut state = populated_state();
        let geometry = PlotGeometry::new(800.0, 240.0, 16.0);
        assert!(state.apply(
            PiezoAction::PointerDown {
                x: 100.0,
                shift: true
            },
            geometry
        ));
        assert!(state.apply(PiezoAction::PointerMove { x: 400.0 }, geometry));
        assert!(state.overlay_range().is_some());
        assert!(state.apply(
            PiezoAction::PointerUp {
                x: 400.0,
                cancelled: true
            },
            geometry
        ));
        assert!(state.overlay_range().is_none());
        assert!(state.apply(
            PiezoAction::Key(PiezoKeyAction::ZoomIn),
            PlotGeometry::default()
        ));
        assert!((state.viewport.zoom() - 1.25).abs() < 1e-6);
        let before = state.visible_window();
        assert!(state.apply(
            PiezoAction::Key(PiezoKeyAction::PanRight),
            PlotGeometry::default()
        ));
        assert_ne!(state.visible_window(), before);
        assert!(state.apply(
            PiezoAction::Key(PiezoKeyAction::ResetView),
            PlotGeometry::default()
        ));
        assert_eq!(state.viewport, PiezoViewport::default());
        assert!(!state.apply(
            PiezoAction::Key(PiezoKeyAction::ZoomOut),
            PlotGeometry::default()
        ));
        assert!(!state.apply(
            PiezoAction::Key(PiezoKeyAction::CycleCentreView),
            PlotGeometry::default()
        ));
        assert_eq!(
            PiezoKeyAction::from_key_event(&KeyEvent::from(Key::Text("+".into()))),
            Some(PiezoKeyAction::ZoomIn)
        );
        assert_eq!(
            PiezoKeyAction::from_key_event(&KeyEvent::from(Key::Escape)),
            Some(PiezoKeyAction::ExitFocusMode)
        );
        assert_eq!(
            PiezoKeyAction::from_key_event(&KeyEvent::from(Key::Left)),
            Some(PiezoKeyAction::PanLeft)
        );
        assert_eq!(
            PiezoKeyAction::from_key_event(&KeyEvent::from(Key::Text("?".into()))),
            None
        );
    }

    #[test]
    fn piezo_shapes_are_finite_and_bounded() {
        let mut state = populated_state();
        let palette = Palette::DARK;
        let empty_shape = piezo_shape(&PiezoPlotState::default(), 320.0, 120.0, 16.0, palette);
        assert_shape_finite_bounded(&empty_shape, 320.0, 120.0);
        let geometry = PlotGeometry::new(640.0, 240.0, 16.0);
        assert!(state.apply(
            PiezoAction::PointerDown {
                x: 70.0,
                shift: true
            },
            geometry
        ));
        assert!(state.apply(PiezoAction::PointerMove { x: 100.0 }, geometry));
        assert!(state.apply(
            PiezoAction::PointerUp {
                x: 100.0,
                cancelled: false
            },
            geometry
        ));
        let shape = piezo_shape(&state, 640.0, 240.0, 16.0, palette);
        assert!(!shape.is_empty());
        assert_shape_finite_bounded(&shape, 640.0, 240.0);
        let tiny = piezo_shape(&state, 4.0, 4.0, 16.0, palette);
        assert_shape_finite_bounded(&tiny, 4.0, 4.0);
        assert!(shape.retained_bytes() < 512 * 1024);
    }
}
