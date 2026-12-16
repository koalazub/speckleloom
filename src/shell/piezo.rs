use crate::*;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PiezoPointerState {
    Idle { hover_us: Option<u64> },
    Panning { origin_x_px: f32, last_x_px: f32 },
    Selecting { freeze_on_commit: bool },
}

impl PiezoPointerState {
    pub(crate) fn hover_us(&self) -> Option<u64> {
        match self {
            Self::Idle { hover_us } => *hover_us,
            Self::Panning { .. } | Self::Selecting { .. } => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PiezoKeyAction {
    CycleCentreView,
    ExitFocusMode,
    ZoomIn,
    ZoomOut,
    ResetView,
    PanLeft,
    PanRight,
}

impl PiezoKeyAction {
    pub(crate) fn from_keystroke(keystroke: &Keystroke) -> Option<Self> {
        match keystroke.key.as_str() {
            "c" | "C" => Some(Self::CycleCentreView),
            "escape" => Some(Self::ExitFocusMode),
            "+" | "=" => Some(Self::ZoomIn),
            "-" | "_" => Some(Self::ZoomOut),
            "0" => Some(Self::ResetView),
            "left" => Some(Self::PanLeft),
            "right" => Some(Self::PanRight),
            _ => None,
        }
    }
}

pub(crate) struct PiezoViewState {
    pub(crate) viewport: piezo_graph::PiezoViewport,
    pub(crate) viewport_before_magnify: Option<piezo_graph::PiezoViewport>,
    pub(crate) bounds: Option<Bounds<Pixels>>,
    pub(crate) plot_pad_px: f32,
    pub(crate) frame_start_us: u64,
    pub(crate) frame_end_us: u64,
    pub(crate) pointer: PiezoPointerState,
    pub(crate) selection: selection::SelectionState<u64, (u64, u64)>,
    pub(crate) frozen_frame: Option<std::sync::Arc<piezo_graph::PiezoSignalFrame>>,
    pub(crate) paused_frame: Option<std::sync::Arc<piezo_graph::PiezoSignalFrame>>,
    pub(crate) last_frame: Option<std::sync::Arc<piezo_graph::PiezoSignalFrame>>,
    pub(crate) cached_frame_sequence: u64,
    pub(crate) cached_visible_start_us: u64,
    pub(crate) cached_visible_end_us: u64,
    pub(crate) cached_buckets: Vec<piezo_graph::PiezoBucket>,
    pub(crate) cached_data_min_mv: f32,
    pub(crate) cached_data_max_mv: f32,
    pub(crate) needle: std::rc::Rc<std::cell::RefCell<needle_view::NeedleViewState>>,
}

impl Default for PiezoViewState {
    fn default() -> Self {
        Self {
            viewport: piezo_graph::PiezoViewport::default(),
            viewport_before_magnify: None,
            bounds: None,
            plot_pad_px: ui_design::PIEZO_PLOT_PAD_REM * 16.0,
            frame_start_us: 0,
            frame_end_us: 0,
            pointer: PiezoPointerState::Idle { hover_us: None },
            selection: selection::SelectionState::Empty,
            frozen_frame: None,
            paused_frame: None,
            last_frame: None,
            cached_frame_sequence: 0,
            cached_visible_start_us: 0,
            cached_visible_end_us: 0,
            cached_buckets: Vec::new(),
            cached_data_min_mv: 0.0,
            cached_data_max_mv: 0.0,
            needle: std::rc::Rc::new(std::cell::RefCell::new(
                needle_view::NeedleViewState::default(),
            )),
        }
    }
}

impl PiezoViewState {
    pub(crate) fn visible_window(&self) -> (u64, u64) {
        self.viewport
            .visible_window(self.frame_start_us, self.frame_end_us)
    }

    pub(crate) fn time_at_x(&self, x: f32) -> Option<u64> {
        let bounds = self.bounds?;
        let width: f32 = bounds.size.width.into();
        let plot_width = width - 2.0 * self.plot_pad_px;
        if plot_width <= 0.0 {
            return None;
        }
        let fraction =
            ((x - f32::from(bounds.origin.x) - self.plot_pad_px) / plot_width).clamp(0.0, 1.0);
        let (start, end) = self.visible_window();
        Some(start + (fraction * (end - start) as f32) as u64)
    }

    pub(crate) fn zoom_at_fraction(&mut self, fraction: f32, factor: f32) {
        self.viewport
            .zoom_at(self.frame_start_us, self.frame_end_us, fraction, factor);
    }

    pub(crate) fn pan_pixels(&mut self, dx_px: f32) {
        let Some(bounds) = self.bounds else {
            return;
        };
        let plot_width = f32::from(bounds.size.width) - 2.0 * self.plot_pad_px;
        if plot_width <= 0.0 {
            return;
        }
        let (start, end) = self.visible_window();
        let delta_us = -(dx_px / plot_width) * (end - start) as f32;
        self.viewport.pan_by(
            self.frame_start_us,
            self.frame_end_us,
            delta_us.round() as i64,
        );
    }

    pub(crate) fn display_frame(&self) -> Option<std::sync::Arc<piezo_graph::PiezoSignalFrame>> {
        self.frozen_frame
            .clone()
            .or_else(|| self.paused_frame.clone())
            .or_else(|| self.last_frame.clone())
    }

    pub(crate) fn overlay_range(&self) -> Option<(u64, u64)> {
        match self.selection.draft() {
            Some((anchor, current)) => Some(selection::normalized_pair(anchor, current)),
            None => self.selection.committed(),
        }
    }

    pub(crate) fn has_selection_freeze(&self) -> bool {
        self.selection.committed().is_some() || self.frozen_frame.is_some()
    }

    pub(crate) fn begin_pointer(&mut self, x_px: f32, shift: bool) {
        if shift || self.viewport.zoom() <= 1.0 {
            if let Some(time_us) = self.time_at_x(x_px) {
                self.selection.begin(time_us);
                self.pointer = PiezoPointerState::Selecting {
                    freeze_on_commit: shift,
                };
            }
        } else {
            self.pointer = PiezoPointerState::Panning {
                origin_x_px: x_px,
                last_x_px: x_px,
            };
        }
    }

    pub(crate) fn drag_to(&mut self, x_px: f32) {
        match self.pointer {
            PiezoPointerState::Panning {
                origin_x_px,
                last_x_px,
            } => {
                self.pan_pixels(x_px - last_x_px);
                self.pointer = PiezoPointerState::Panning {
                    origin_x_px,
                    last_x_px: x_px,
                };
            }
            PiezoPointerState::Selecting { .. } => {
                if let Some(time_us) = self.time_at_x(x_px) {
                    self.selection.update(time_us);
                }
            }
            PiezoPointerState::Idle { .. } => {}
        }
    }

    pub(crate) fn end_pointer(&mut self, x_px: f32) {
        match self.pointer {
            PiezoPointerState::Selecting { freeze_on_commit } => {
                if let Some(time_us) = self.time_at_x(x_px) {
                    self.selection.update(time_us);
                }
                let was_frozen = self.frozen_frame.is_some()
                    || matches!(
                        self.selection,
                        selection::SelectionState::Draft {
                            previous: Some(_),
                            ..
                        }
                    );
                let committed = self.selection.draft().and_then(|(anchor, current)| {
                    let range = selection::normalized_pair(anchor, current);
                    (range.1.saturating_sub(range.0)
                        >= piezo_graph::PiezoViewport::MIN_SELECTION_US)
                        .then_some(range)
                });
                if let Some(range) = committed {
                    if self.viewport_before_magnify.is_none() {
                        self.viewport_before_magnify = Some(self.viewport);
                    }
                    if freeze_on_commit {
                        self.frozen_frame = self.display_frame();
                        self.viewport.show_range(range.0, range.1);
                    } else {
                        self.frozen_frame = None;
                        self.viewport.zoom_to_span(range.1 - range.0);
                    }
                    self.selection.commit(Some(range));
                } else if was_frozen {
                    self.clear_selection();
                } else {
                    self.selection.commit(None);
                }
                self.pointer = PiezoPointerState::Idle {
                    hover_us: self.time_at_x(x_px),
                };
            }
            PiezoPointerState::Panning { origin_x_px, .. } => {
                if (x_px - origin_x_px).abs() < 4.0 && self.has_selection_freeze() {
                    self.clear_selection();
                }
                self.pointer = PiezoPointerState::Idle {
                    hover_us: self.time_at_x(x_px),
                };
            }
            PiezoPointerState::Idle { .. } => {}
        }
    }

    pub(crate) fn clear_selection(&mut self) {
        self.selection.clear();
        self.frozen_frame = None;
        self.viewport = piezo_graph::PiezoViewport::Live {
            zoom: self.viewport.zoom(),
        };
    }

    pub(crate) fn reset_view(&mut self) {
        self.viewport.reset();
        self.viewport_before_magnify = None;
        self.selection.clear();
        self.frozen_frame = None;
        self.pointer = PiezoPointerState::Idle { hover_us: None };
    }

    pub(crate) fn restore_viewport_before_magnify(&mut self) -> bool {
        match self.viewport_before_magnify.take() {
            Some(viewport) => {
                self.viewport = viewport;
                true
            }
            None => false,
        }
    }
}
