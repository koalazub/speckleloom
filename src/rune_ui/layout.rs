use crate::rune_ui::tokens::{
    COLLAPSED_RAIL_WIDTH, COLUMN_GUTTER_WIDTH, MIN_SHELL_VIEWPORT_HEIGHT,
    MIN_SHELL_VIEWPORT_WIDTH, RAIL_DEFAULT_WIDTH, RAIL_MIN_WIDTH, VIEWPORT_INSET,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShellLayout {
    pub rails: bool,
}

pub fn shell_layout(viewport_width: f32, viewport_height: f32) -> ShellLayout {
    ShellLayout {
        rails: viewport_width >= MIN_SHELL_VIEWPORT_WIDTH
            && viewport_height > MIN_SHELL_VIEWPORT_HEIGHT,
    }
}

pub fn is_wide(width: f32) -> bool {
    width >= MIN_SHELL_VIEWPORT_WIDTH
}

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

impl RailSlot {
    pub fn effective_width(self) -> f32 {
        if self.collapsed {
            COLLAPSED_RAIL_WIDTH
        } else {
            self.width
        }
    }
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
            width: RAIL_DEFAULT_WIDTH,
            collapsed: false,
        };
        Self {
            left: slot,
            right: slot,
            drag: None,
        }
    }
}

impl LayoutState {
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
            - f32::from(gutters) * COLUMN_GUTTER_WIDTH
            - 2.0 * VIEWPORT_INSET;
        if available < RAIL_MIN_WIDTH {
            return false;
        }
        let width = (drag.start_width + (x - drag.start_x) * drag.side.direction())
            .clamp(RAIL_MIN_WIDTH, available);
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
        self.slot_mut(side).width = RAIL_DEFAULT_WIDTH;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rune_ui::tokens::{
        COLLAPSED_RAIL_WIDTH, COLUMN_GUTTER_WIDTH, MIN_SHELL_VIEWPORT_HEIGHT,
        RAIL_DEFAULT_WIDTH, RAIL_MIN_WIDTH, VIEWPORT_INSET,
    };

    fn viewport() -> f32 {
        1200.0
    }

    #[test]
    fn shell_layout_stacks_below_the_supported_rail_width() {
        assert!(!shell_layout(640.0, 480.0).rails);
        assert!(!shell_layout(739.0, 900.0).rails);
        assert!(shell_layout(740.0, 900.0).rails);
        assert!(shell_layout(1200.0, 600.0).rails);
        assert!(!shell_layout(1200.0, MIN_SHELL_VIEWPORT_HEIGHT).rails);
        assert!(is_wide(740.0));
        assert!(!is_wide(739.0));
    }

    #[test]
    fn rail_sides_have_directional_labels_and_glyphs() {
        assert_eq!(RailSide::Left.direction(), 1.0);
        assert_eq!(RailSide::Right.direction(), -1.0);
        assert_eq!(RailSide::Left.collapse_label(), "Hide controls");
        assert_eq!(RailSide::Right.expand_label(), "Show inspection");
        assert_eq!(RailSide::Left.collapse_glyph(), "‹");
        assert_eq!(RailSide::Right.expand_glyph(), "‹");
    }

    #[test]
    fn rail_widths_can_fill_the_viewport_independently() {
        let mut layout = LayoutState::default();
        layout.left.width = 300.0;
        layout.right.width = 260.0;
        let maximum =
            viewport() - 2.0 * COLUMN_GUTTER_WIDTH - 2.0 * VIEWPORT_INSET;
        layout.begin_drag(RailSide::Left, 100.0);
        layout.resize(viewport(), 10_000.0);
        assert_eq!(layout.left.width, maximum);
        layout.begin_drag(RailSide::Left, 100.0);
        layout.resize(viewport(), -10_000.0);
        assert_eq!(layout.left.width, RAIL_MIN_WIDTH);
    }

    #[test]
    fn rail_maximum_ignores_the_other_rail_width_and_collapse_state() {
        let mut layout = LayoutState::default();
        layout.right.width = 900.0;
        layout.begin_drag(RailSide::Left, 0.0);
        layout.resize(viewport(), 10_000.0);
        assert_eq!(
            layout.left.width,
            viewport() - 2.0 * COLUMN_GUTTER_WIDTH - 2.0 * VIEWPORT_INSET
        );
        assert_eq!(layout.right.width, 900.0);
        layout.toggle_collapsed(RailSide::Right, true);
        layout.begin_drag(RailSide::Left, 0.0);
        layout.resize(viewport(), 10_000.0);
        assert_eq!(
            layout.left.width,
            viewport() - COLUMN_GUTTER_WIDTH - 2.0 * VIEWPORT_INSET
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
    fn collapse_cancels_a_drag_on_the_same_side() {
        let mut layout = LayoutState::default();
        layout.begin_drag(RailSide::Left, 100.0);
        assert!(layout.toggle_collapsed(RailSide::Left, true));
        assert!(layout.drag.is_none());
        assert!(!layout.toggle_collapsed(RailSide::Left, true));
        layout.begin_drag(RailSide::Left, 100.0);
        assert!(layout.drag.is_none());
    }

    #[test]
    fn resize_reports_only_real_width_changes() {
        let mut layout = LayoutState::default();
        layout.begin_drag(RailSide::Left, 100.0);
        assert!(!layout.resize(viewport(), 100.0));
        assert!(layout.resize(viewport(), 180.0));
        assert_eq!(layout.left.width, RAIL_DEFAULT_WIDTH + 80.0);
    }

    #[test]
    fn double_click_reset_and_collapse_are_independent() {
        let mut layout = LayoutState::default();
        layout.left.width = 320.0;
        layout.toggle_collapsed(RailSide::Left, true);
        assert!(layout.is_collapsed(RailSide::Left));
        assert_eq!(layout.left.width, 320.0);
        assert_eq!(layout.left.effective_width(), COLLAPSED_RAIL_WIDTH);
        layout.reset_width(RailSide::Left);
        assert_eq!(layout.left.width, RAIL_DEFAULT_WIDTH);
        layout.toggle_collapsed(RailSide::Left, false);
        assert!(!layout.is_collapsed(RailSide::Left));
        assert_eq!(layout.width(RailSide::Left), RAIL_DEFAULT_WIDTH);
        layout.begin_drag(RailSide::Left, 100.0);
        layout.finish_drag();
        assert!(layout.drag.is_none());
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
