use crate::ui_design;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RailSide {
    Left,
    Right,
}

impl RailSide {
    pub fn direction(self) -> f32 {
        match self {
            Self::Left => 1.0,
            Self::Right => -1.0,
        }
    }

    pub fn collapse_label(self) -> &'static str {
        match self {
            Self::Left => "Hide controls",
            Self::Right => "Hide inspection",
        }
    }

    pub fn expand_label(self) -> &'static str {
        match self {
            Self::Left => "Show controls",
            Self::Right => "Show inspection",
        }
    }

    pub fn collapse_glyph(self) -> &'static str {
        match self {
            Self::Left => "‹",
            Self::Right => "›",
        }
    }

    pub fn expand_glyph(self) -> &'static str {
        match self {
            Self::Left => "›",
            Self::Right => "‹",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RailSlot {
    pub width: f32,
    pub collapsed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SplitDrag {
    pub side: RailSide,
    pub start_x: f32,
    pub start_width: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LayoutState {
    pub left: RailSlot,
    pub right: RailSlot,
    pub drag: Option<SplitDrag>,
}

impl Default for LayoutState {
    fn default() -> Self {
        let slot = RailSlot {
            width: ui_design::RAIL_DEFAULT_WIDTH,
            collapsed: false,
        };
        Self {
            left: slot,
            right: slot,
            drag: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg(test)]
pub struct ShellGeometry {
    pub left_width: f32,
    pub right_width: f32,
    pub center_width: f32,
    pub left_gutter: bool,
    pub right_gutter: bool,
}

impl LayoutState {
    #[cfg(test)]
    pub fn geometry(&self, viewport_width: f32) -> Option<ShellGeometry> {
        let left_width = if self.left.collapsed {
            ui_design::COLLAPSED_RAIL_WIDTH
        } else {
            self.left.width
        };
        let right_width = if self.right.collapsed {
            ui_design::COLLAPSED_RAIL_WIDTH
        } else {
            self.right.width
        };
        let left_gutter = !self.left.collapsed;
        let right_gutter = !self.right.collapsed;
        let gutters = u16::from(left_gutter) + u16::from(right_gutter);
        let center_width = viewport_width
            - left_width
            - right_width
            - f32::from(gutters) * ui_design::COLUMN_GUTTER_WIDTH
            - 2.0 * ui_design::VIEWPORT_INSET;
        (center_width >= ui_design::CENTER_MIN_WIDTH).then_some(ShellGeometry {
            left_width,
            right_width,
            center_width,
            left_gutter,
            right_gutter,
        })
    }

    pub fn slot(&self, side: RailSide) -> &RailSlot {
        match side {
            RailSide::Left => &self.left,
            RailSide::Right => &self.right,
        }
    }

    fn slot_mut(&mut self, side: RailSide) -> &mut RailSlot {
        match side {
            RailSide::Left => &mut self.left,
            RailSide::Right => &mut self.right,
        }
    }

    pub fn width(&self, side: RailSide) -> f32 {
        self.slot(side).width
    }

    pub fn is_collapsed(&self, side: RailSide) -> bool {
        self.slot(side).collapsed
    }

    pub fn toggle_collapsed(&mut self, side: RailSide, collapsed: bool) -> bool {
        let slot = self.slot_mut(side);
        if slot.collapsed == collapsed {
            return false;
        }
        slot.collapsed = collapsed;
        if self.drag.is_some_and(|drag| drag.side == side) {
            self.drag = None;
        }
        true
    }

    pub fn begin_drag(&mut self, side: RailSide, x: f32) {
        if self.is_collapsed(side) {
            return;
        }
        self.drag = Some(SplitDrag {
            side,
            start_x: x,
            start_width: self.width(side),
        });
    }

    pub fn resize(&mut self, viewport_width: f32, x: f32) -> bool {
        let Some(drag) = self.drag else {
            return false;
        };
        let gutters = u16::from(!self.left.collapsed) + u16::from(!self.right.collapsed);
        let available = viewport_width
            - f32::from(gutters) * ui_design::COLUMN_GUTTER_WIDTH
            - 2.0 * ui_design::VIEWPORT_INSET;
        if available < ui_design::RAIL_MIN_WIDTH {
            return false;
        }
        let width = (drag.start_width + (x - drag.start_x) * drag.side.direction())
            .clamp(ui_design::RAIL_MIN_WIDTH, available);
        let slot = self.slot_mut(drag.side);
        if (slot.width - width).abs() <= f32::EPSILON {
            return false;
        }
        slot.width = width;
        true
    }

    pub fn finish_drag(&mut self) {
        self.drag = None;
    }

    pub fn reset_width(&mut self, side: RailSide) {
        self.slot_mut(side).width = ui_design::RAIL_DEFAULT_WIDTH;
    }
}

#[cfg(test)]
mod tests {
    use super::{LayoutState, RailSide};
    use crate::ui_design;

    fn viewport() -> f32 {
        1200.0
    }

    #[test]
    fn rail_widths_can_fill_the_viewport_independently() {
        let mut layout = LayoutState::default();
        layout.left.width = 300.0;
        layout.right.width = 260.0;
        let maximum =
            viewport() - 2.0 * ui_design::COLUMN_GUTTER_WIDTH - 2.0 * ui_design::VIEWPORT_INSET;
        layout.begin_drag(RailSide::Left, 100.0);
        layout.resize(viewport(), 10_000.0);
        assert_eq!(layout.left.width, maximum);
        layout.begin_drag(RailSide::Left, 100.0);
        layout.resize(viewport(), -10_000.0);
        assert_eq!(layout.left.width, ui_design::RAIL_MIN_WIDTH);
    }

    #[test]
    fn either_rail_reaches_ninety_percent_of_a_wide_viewport_independently() {
        let wide_viewport = 2400.0;
        let mut layout = LayoutState::default();
        layout.begin_drag(RailSide::Left, 100.0);
        layout.resize(wide_viewport, 10_000.0);
        assert!(layout.left.width >= 0.9 * wide_viewport);
        assert_eq!(layout.right.width, ui_design::RAIL_DEFAULT_WIDTH);
        layout.finish_drag();
        layout.begin_drag(RailSide::Right, 2300.0);
        layout.resize(wide_viewport, -10_000.0);
        assert!(layout.right.width >= 0.9 * wide_viewport);
        assert!(layout.left.width >= 0.9 * wide_viewport);
    }

    #[test]
    fn rail_maximum_ignores_the_other_rail_width_and_collapse_state() {
        let mut layout = LayoutState::default();
        layout.right.width = 900.0;
        layout.begin_drag(RailSide::Left, 0.0);
        layout.resize(viewport(), 10_000.0);
        assert_eq!(
            layout.left.width,
            viewport() - 2.0 * ui_design::COLUMN_GUTTER_WIDTH - 2.0 * ui_design::VIEWPORT_INSET
        );
        assert_eq!(layout.right.width, 900.0);
        layout.toggle_collapsed(RailSide::Right, true);
        layout.begin_drag(RailSide::Left, 0.0);
        layout.resize(viewport(), 10_000.0);
        assert_eq!(
            layout.left.width,
            viewport() - ui_design::COLUMN_GUTTER_WIDTH - 2.0 * ui_design::VIEWPORT_INSET
        );
        assert_eq!(layout.right.width, 900.0);
        assert!(layout.is_collapsed(RailSide::Right));
    }

    #[test]
    fn right_rail_drag_inverts_the_pointer_delta() {
        let mut layout = LayoutState::default();
        layout.right.width = 280.0;
        layout.begin_drag(RailSide::Right, 100.0);
        layout.resize(viewport(), 60.0);
        assert_eq!(layout.right.width, 320.0);
        layout.begin_drag(RailSide::Right, 100.0);
        layout.resize(viewport(), 160.0);
        assert_eq!(layout.right.width, 260.0);
    }

    #[test]
    fn collapsed_rails_use_their_real_width_and_one_gutter() {
        let mut layout = LayoutState::default();
        layout.toggle_collapsed(RailSide::Left, true);
        let geometry = layout.geometry(viewport()).expect("rail geometry");
        assert_eq!(geometry.left_width, ui_design::COLLAPSED_RAIL_WIDTH);
        assert_eq!(geometry.right_width, ui_design::RAIL_DEFAULT_WIDTH);
        assert!(!geometry.left_gutter);
        assert!(geometry.right_gutter);
    }

    #[test]
    fn geometry_refuses_a_center_below_the_minimum() {
        let mut layout = LayoutState::default();
        assert!(layout.geometry(640.0).is_none());
        layout.toggle_collapsed(RailSide::Left, true);
        layout.toggle_collapsed(RailSide::Right, true);
        assert!(layout.geometry(640.0).is_some());
    }

    #[test]
    fn collapse_cancels_a_drag_on_the_same_side() {
        let mut layout = LayoutState::default();
        layout.begin_drag(RailSide::Left, 100.0);
        assert!(layout.toggle_collapsed(RailSide::Left, true));
        assert!(layout.drag.is_none());
        assert!(!layout.toggle_collapsed(RailSide::Left, true));
    }

    #[test]
    fn resize_reports_only_real_width_changes() {
        let mut layout = LayoutState::default();
        layout.begin_drag(RailSide::Left, 100.0);
        assert!(!layout.resize(viewport(), 100.0));
        assert!(layout.resize(viewport(), 180.0));
        assert_eq!(layout.left.width, ui_design::RAIL_DEFAULT_WIDTH + 80.0);
    }

    #[test]
    fn double_click_reset_and_collapse_are_independent() {
        let mut layout = LayoutState::default();
        layout.left.width = 320.0;
        layout.toggle_collapsed(RailSide::Left, true);
        assert!(layout.is_collapsed(RailSide::Left));
        assert_eq!(layout.left.width, 320.0);
        layout.reset_width(RailSide::Left);
        assert_eq!(layout.left.width, ui_design::RAIL_DEFAULT_WIDTH);
        layout.toggle_collapsed(RailSide::Left, false);
        assert!(!layout.is_collapsed(RailSide::Left));
    }

    #[test]
    fn tiny_viewport_refuses_rail_resize() {
        let mut layout = LayoutState::default();
        layout.begin_drag(RailSide::Left, 100.0);
        let original = layout.left.width;
        assert!(!layout.resize(10.0, 1000.0));
        assert_eq!(layout.left.width, original);
    }
}
