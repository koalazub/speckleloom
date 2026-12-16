use crate::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreviewKeyAction {
    ExitFocusMode,
    TogglePreview,
    ZoomIn,
    ZoomOut,
    FitView,
    CycleCentreView,
    PanLeft,
    PanRight,
    PanUp,
    PanDown,
}

impl PreviewKeyAction {
    pub(crate) fn from_keystroke(keystroke: &Keystroke) -> Option<Self> {
        match keystroke.key.as_str() {
            "escape" => Some(Self::ExitFocusMode),
            "space" => Some(Self::TogglePreview),
            "+" | "=" => Some(Self::ZoomIn),
            "-" | "_" => Some(Self::ZoomOut),
            "0" => Some(Self::FitView),
            "c" | "C" => Some(Self::CycleCentreView),
            "left" => Some(Self::PanLeft),
            "right" => Some(Self::PanRight),
            "up" => Some(Self::PanUp),
            "down" => Some(Self::PanDown),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PreviewPointerState {
    Idle,
    Panning {
        origin: (f32, f32),
    },
    RoiDraft {
        start: (f32, f32),
        end: (f32, f32),
    },
    MagnifyDraft {
        start: (f32, f32),
        end: (f32, f32),
        freeze_on_commit: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PreviewPointerRelease {
    Idle,
    Panning,
    RoiDraft(Option<replay_analysis_ui::SpatialROIFilter>),
    MagnifyCommitted,
    MagnifyDraftCancelled,
}

#[derive(Clone, Debug)]
pub(crate) struct PreviewView {
    pub(crate) zoom: f32,
    pub(crate) pan: (f32, f32),
    pub(crate) viewport_before_magnify: Option<(f32, (f32, f32))>,
    pub(crate) pointer: PreviewPointerState,
    pub(crate) selection:
        selection::SelectionState<(f32, f32), replay_analysis_ui::SpatialROIFilter>,
    pub(crate) frozen_frame: Option<std::sync::Arc<process_supervisor::PreviewFrame>>,
    pub(crate) bounds: Option<Bounds<Pixels>>,
    pub(crate) frame_size: Option<(u32, u32)>,
    pub(crate) fit_to_window: bool,
    pub(crate) hovered_apparatus: Option<ui_design::ApparatusKind>,
    pub(crate) apparatus_droplet_bounds: [Option<Bounds<Pixels>>; 4],
}

impl Default for PreviewView {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            pan: (0.0, 0.0),
            viewport_before_magnify: None,
            pointer: PreviewPointerState::Idle,
            selection: selection::SelectionState::Empty,
            frozen_frame: None,
            bounds: None,
            frame_size: None,
            fit_to_window: true,
            hovered_apparatus: None,
            apparatus_droplet_bounds: [None; 4],
        }
    }
}

impl PreviewView {
    pub(crate) fn reset(&mut self) {
        self.zoom = 1.0;
        self.pan = (0.0, 0.0);
        self.viewport_before_magnify = None;
        self.pointer = PreviewPointerState::Idle;
        self.selection.clear();
        self.frozen_frame = None;
    }

    pub(crate) fn clamp(&mut self) {
        self.zoom = self.zoom.clamp(event_view::MIN_ZOOM, event_view::MAX_ZOOM);
        if let Some(bounds) = self.bounds
            && let Some(base) = self.base_rect(bounds)
        {
            self.pan = event_view::clamp_pan(
                base,
                bounds.size.width.into(),
                bounds.size.height.into(),
                self.zoom,
                self.pan.0,
                self.pan.1,
            );
        }
    }

    pub(crate) fn base_rect(&self, bounds: Bounds<Pixels>) -> Option<event_view::FitRect> {
        let frame = self.frame_size?;
        event_view::base_rect(
            frame.0,
            frame.1,
            bounds.size.width.into(),
            bounds.size.height.into(),
            self.fit_to_window,
        )
    }

    pub(crate) fn screen_box_to_roi(
        &self,
        start: (f32, f32),
        end: (f32, f32),
    ) -> Option<replay_analysis_ui::SpatialROIFilter> {
        let bounds = self.bounds?;
        let (sensor_w, sensor_h) = self.frame_size?;
        if sensor_w == 0 || sensor_h == 0 {
            return None;
        }
        let base = self.base_rect(bounds)?;
        let rect = event_view::navigated_rect(
            base,
            bounds.size.width.into(),
            bounds.size.height.into(),
            self.zoom,
            self.pan.0,
            self.pan.1,
        );
        if rect.width <= 0.0 || rect.height <= 0.0 {
            return None;
        }
        let origin_x: f32 = bounds.origin.x.into();
        let origin_y: f32 = bounds.origin.y.into();
        let img_x = origin_x + rect.x;
        let img_y = origin_y + rect.y;
        let to_sensor = |pos: (f32, f32)| -> (u32, u32) {
            let nx = ((pos.0 - img_x) / rect.width).clamp(0.0, 1.0);
            let ny = ((pos.1 - img_y) / rect.height).clamp(0.0, 1.0);
            (
                (nx * sensor_w as f32).round().clamp(0.0, sensor_w as f32) as u32,
                (ny * sensor_h as f32).round().clamp(0.0, sensor_h as f32) as u32,
            )
        };
        let drag_dx = (end.0 - start.0).abs();
        let drag_dy = (end.1 - start.1).abs();
        let (x_min, y_min, x_max, y_max) = if drag_dx < 4.0 && drag_dy < 4.0 {
            let (cx, cy) = to_sensor(end);
            let side = 64_u32.min(sensor_w).min(sensor_h).max(1);
            let half = side / 2;
            let x0 = cx.saturating_sub(half).min(sensor_w.saturating_sub(side));
            let y0 = cy.saturating_sub(half).min(sensor_h.saturating_sub(side));
            (x0, y0, x0 + side, y0 + side)
        } else {
            let (ax, ay) = to_sensor(start);
            let (bx, by) = to_sensor(end);
            let mut x0 = ax.min(bx);
            let mut y0 = ay.min(by);
            let mut x1 = ax.max(bx);
            let mut y1 = ay.max(by);
            let min_side = 8_u32.min(sensor_w).min(sensor_h).max(1);
            if x1.saturating_sub(x0) < min_side {
                x1 = (x0 + min_side).min(sensor_w);
                x0 = x1.saturating_sub(min_side);
            }
            if y1.saturating_sub(y0) < min_side {
                y1 = (y0 + min_side).min(sensor_h);
                y0 = y1.saturating_sub(min_side);
            }
            (x0, y0, x1, y1)
        };
        if x_min >= x_max || y_min >= y_max {
            return None;
        }
        Some(replay_analysis_ui::SpatialROIFilter {
            x_min,
            y_min,
            x_max_exclusive: x_max,
            y_max_exclusive: y_max,
        })
    }

    pub(crate) fn has_selection_freeze(&self) -> bool {
        self.selection.committed().is_some() || self.frozen_frame.is_some()
    }

    pub(crate) fn clear_selection(&mut self) {
        self.selection.clear();
        self.frozen_frame = None;
    }

    pub(crate) fn cancel_draft_or_clear_selection(&mut self) -> bool {
        if self.selection.is_drafting() {
            self.selection.cancel_draft();
            self.pointer = PreviewPointerState::Idle;
            true
        } else if self.has_selection_freeze() {
            self.clear_selection();
            self.restore_viewport_before_magnify();
            self.pointer = PreviewPointerState::Idle;
            true
        } else if self.restore_viewport_before_magnify() {
            self.pointer = PreviewPointerState::Idle;
            true
        } else {
            false
        }
    }

    pub(crate) fn restore_viewport_before_magnify(&mut self) -> bool {
        match self.viewport_before_magnify.take() {
            Some((zoom, pan)) => {
                self.zoom = zoom;
                self.pan = pan;
                self.clamp();
                true
            }
            None => false,
        }
    }

    pub(crate) fn begin_pointer(&mut self, pos: (f32, f32), shift: bool, is_replay: bool) -> bool {
        if is_replay && shift {
            self.selection.begin(pos);
            self.pointer = PreviewPointerState::RoiDraft {
                start: pos,
                end: pos,
            };
            true
        } else if shift || self.zoom <= event_view::MIN_ZOOM {
            self.selection.begin(pos);
            self.pointer = PreviewPointerState::MagnifyDraft {
                start: pos,
                end: pos,
                freeze_on_commit: shift,
            };
            true
        } else {
            self.pointer = PreviewPointerState::Panning { origin: pos };
            false
        }
    }

    pub(crate) fn drag_to(&mut self, pos: (f32, f32)) -> bool {
        match self.pointer {
            PreviewPointerState::Idle => false,
            PreviewPointerState::Panning { origin } => {
                self.pan.0 += pos.0 - origin.0;
                self.pan.1 += pos.1 - origin.1;
                self.clamp();
                self.pointer = PreviewPointerState::Panning { origin: pos };
                true
            }
            PreviewPointerState::RoiDraft { start, .. } => {
                self.pointer = PreviewPointerState::RoiDraft { start, end: pos };
                self.selection.update(pos);
                true
            }
            PreviewPointerState::MagnifyDraft {
                start,
                freeze_on_commit,
                ..
            } => {
                self.pointer = PreviewPointerState::MagnifyDraft {
                    start,
                    end: pos,
                    freeze_on_commit,
                };
                self.selection.update(pos);
                true
            }
        }
    }

    pub(crate) fn end_pointer(
        &mut self,
        pos: (f32, f32),
        frame: Option<std::sync::Arc<process_supervisor::PreviewFrame>>,
    ) -> PreviewPointerRelease {
        match self.pointer {
            PreviewPointerState::Idle => PreviewPointerRelease::Idle,
            PreviewPointerState::Panning { origin } => {
                self.pointer = PreviewPointerState::Idle;
                if (pos.0 - origin.0).abs() < 4.0
                    && (pos.1 - origin.1).abs() < 4.0
                    && self.has_selection_freeze()
                {
                    self.clear_selection();
                }
                PreviewPointerRelease::Panning
            }
            PreviewPointerState::RoiDraft { start, .. } => {
                self.selection.update(pos);
                let roi = self.screen_box_to_roi(start, pos);
                self.selection.cancel_draft();
                self.pointer = PreviewPointerState::Idle;
                PreviewPointerRelease::RoiDraft(roi)
            }
            PreviewPointerState::MagnifyDraft {
                start,
                freeze_on_commit,
                ..
            } => {
                self.selection.update(pos);
                self.pointer = PreviewPointerState::Idle;
                if (pos.0 - start.0).abs() < 4.0 && (pos.1 - start.1).abs() < 4.0 {
                    self.selection.cancel_draft();
                    return PreviewPointerRelease::MagnifyDraftCancelled;
                }
                let Some(rect) = self.screen_box_to_roi(start, pos) else {
                    self.selection.cancel_draft();
                    return PreviewPointerRelease::MagnifyDraftCancelled;
                };
                if !self.magnify_sensor_rect(rect) {
                    self.selection.cancel_draft();
                    return PreviewPointerRelease::MagnifyDraftCancelled;
                }
                self.frozen_frame = if freeze_on_commit { frame } else { None };
                self.selection.commit(Some(rect));
                PreviewPointerRelease::MagnifyCommitted
            }
        }
    }

    pub(crate) fn magnify_sensor_rect(
        &mut self,
        rect: replay_analysis_ui::SpatialROIFilter,
    ) -> bool {
        let Some(bounds) = self.bounds else {
            return false;
        };
        let Some((sensor_width, sensor_height)) = self.frame_size else {
            return false;
        };
        if sensor_width == 0 || sensor_height == 0 {
            return false;
        }
        let x_min = rect.x_min.min(sensor_width);
        let y_min = rect.y_min.min(sensor_height);
        let x_max = rect.x_max_exclusive.min(sensor_width);
        let y_max = rect.y_max_exclusive.min(sensor_height);
        if x_max <= x_min || y_max <= y_min {
            return false;
        }
        let Some(base) = self.base_rect(bounds) else {
            return false;
        };
        let bounds_width: f32 = bounds.size.width.into();
        let bounds_height: f32 = bounds.size.height.into();
        if bounds_width <= 0.0 || bounds_height <= 0.0 || base.width <= 0.0 || base.height <= 0.0 {
            return false;
        }
        let current = event_view::navigated_rect(
            base,
            bounds_width,
            bounds_height,
            self.zoom,
            self.pan.0,
            self.pan.1,
        );
        if current.width <= 0.0 || current.height <= 0.0 {
            return false;
        }
        let rect_width = (x_max - x_min) as f32;
        let rect_height = (y_max - y_min) as f32;
        let scale_factor = ((bounds_width / rect_width) / (current.width / sensor_width as f32))
            .min((bounds_height / rect_height) / (current.height / sensor_height as f32));
        if !scale_factor.is_finite() || scale_factor <= 0.0 {
            return false;
        }
        let zoom = (self.zoom * scale_factor).clamp(event_view::MIN_ZOOM, event_view::MAX_ZOOM);
        let u_center = ((x_min as f32 + x_max as f32) / 2.0) / sensor_width as f32;
        let v_center = ((y_min as f32 + y_max as f32) / 2.0) / sensor_height as f32;
        let pan = event_view::clamp_pan(
            base,
            bounds_width,
            bounds_height,
            zoom,
            base.width * zoom * (0.5 - u_center),
            base.height * zoom * (0.5 - v_center),
        );
        if self.viewport_before_magnify.is_none() {
            self.viewport_before_magnify = Some((self.zoom, self.pan));
        }
        self.zoom = zoom;
        self.pan = pan;
        true
    }
}

pub(crate) enum PreviewRenderFailure {
    Paint(String),
    Release(String),
    Both { paint: String, release: String },
}

#[derive(Default)]
pub(crate) struct PreviewRendererErrors {
    pub(crate) failure: Option<PreviewRenderFailure>,
}

impl PreviewRendererErrors {
    pub(crate) fn paint_message(&self) -> Option<&str> {
        match self.failure.as_ref()? {
            PreviewRenderFailure::Paint(paint) | PreviewRenderFailure::Both { paint, .. } => {
                Some(paint)
            }
            PreviewRenderFailure::Release(_) => None,
        }
    }

    pub(crate) fn release_message(&self) -> Option<&str> {
        match self.failure.as_ref()? {
            PreviewRenderFailure::Release(release) | PreviewRenderFailure::Both { release, .. } => {
                Some(release)
            }
            PreviewRenderFailure::Paint(_) => None,
        }
    }

    pub(crate) fn set_paint(&mut self, message: String) {
        self.failure = Some(match self.failure.take() {
            Some(PreviewRenderFailure::Release(release)) => PreviewRenderFailure::Both {
                paint: message,
                release,
            },
            Some(PreviewRenderFailure::Both { release, .. }) => PreviewRenderFailure::Both {
                paint: message,
                release,
            },
            Some(PreviewRenderFailure::Paint(_)) | None => PreviewRenderFailure::Paint(message),
        });
    }

    pub(crate) fn clear_paint(&mut self) -> bool {
        match self.failure.take() {
            Some(PreviewRenderFailure::Paint(_)) => {
                self.failure = None;
                true
            }
            Some(PreviewRenderFailure::Both { release, .. }) => {
                self.failure = Some(PreviewRenderFailure::Release(release));
                true
            }
            other => {
                self.failure = other;
                false
            }
        }
    }

    pub(crate) fn set_release(&mut self, message: String) {
        self.failure = Some(match self.failure.take() {
            Some(PreviewRenderFailure::Paint(paint)) => PreviewRenderFailure::Both {
                paint,
                release: message,
            },
            Some(PreviewRenderFailure::Both { paint, .. }) => PreviewRenderFailure::Both {
                paint,
                release: message,
            },
            Some(PreviewRenderFailure::Release(_)) | None => PreviewRenderFailure::Release(message),
        });
    }

    pub(crate) fn clear_release(&mut self) {
        self.failure = match self.failure.take() {
            Some(PreviewRenderFailure::Release(_)) => None,
            Some(PreviewRenderFailure::Both { paint, .. }) => {
                Some(PreviewRenderFailure::Paint(paint))
            }
            other => other,
        };
    }
}

impl PreviewRendererErrors {
    pub(crate) fn message(&self) -> Option<String> {
        match (&self.paint_message(), &self.release_message()) {
            (Some(_), Some(_)) => {
                Some("Preview couldn't draw or clean up. Restart the preview to recover.".into())
            }
            (Some(_), None) => {
                Some("Preview couldn't draw. Restart the preview to recover.".into())
            }
            (None, Some(_)) => {
                Some("Preview cleanup failed. Restart the preview to recover.".into())
            }
            (None, None) => None,
        }
    }

    pub(crate) fn detail(&self) -> Option<String> {
        match (self.paint_message(), self.release_message()) {
            (Some(paint), Some(release)) => Some(format!(
                "Preview paint: {paint}\nPreview cleanup: {release}"
            )),
            (Some(paint), None) => Some(format!("Preview paint: {paint}")),
            (None, Some(release)) => Some(format!("Preview cleanup: {release}")),
            (None, None) => None,
        }
    }
}
