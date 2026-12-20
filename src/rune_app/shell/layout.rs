use crate::rune_ui::layout::{
    SHELL_MIN_CENTRE_WIDTH_REM, ShellLayoutDecision, ShellLayoutInput, resolve_shell_layout,
};

use super::style::{
    COLUMN_GUTTER_WIDTH_REM, RAIL_DEFAULT_WIDTH_REM, RAIL_MIN_WIDTH_REM, VIEWPORT_INSET_REM,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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

    pub fn resize_key(self) -> &'static str {
        match self {
            Self::Left => "left-rail-resize",
            Self::Right => "right-rail-resize",
        }
    }

    pub fn collapse_key(self) -> &'static str {
        match self {
            Self::Left => "left-rail-collapse",
            Self::Right => "right-rail-collapse",
        }
    }

    pub fn expand_key(self) -> &'static str {
        match self {
            Self::Left => "left-rail-expand",
            Self::Right => "right-rail-expand",
        }
    }

    pub fn collapsed_key(self) -> &'static str {
        match self {
            Self::Left => "left-rail-collapsed",
            Self::Right => "right-rail-collapsed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RailSlot {
    pub width_rem: f32,
    pub collapsed: bool,
}

impl Default for RailSlot {
    fn default() -> Self {
        Self {
            width_rem: RAIL_DEFAULT_WIDTH_REM,
            collapsed: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RailPresentation {
    Docked { width_pts: f32 },
    Stacked,
}

impl RailPresentation {
    pub fn is_docked(self) -> bool {
        matches!(self, Self::Docked { .. })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SplitDrag {
    pub side: RailSide,
    pub start_x: f32,
    pub start_width_rem: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ShellLayoutState {
    pub left: RailSlot,
    pub right: RailSlot,
    pub drag: Option<SplitDrag>,
}

impl Default for ShellLayoutState {
    fn default() -> Self {
        Self {
            left: RailSlot::default(),
            right: RailSlot::default(),
            drag: None,
        }
    }
}

impl ShellLayoutState {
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

    pub fn width_rem(&self, side: RailSide) -> f32 {
        self.slot(side).width_rem
    }

    pub fn width_pts(&self, side: RailSide, rem_size: f32) -> f32 {
        self.width_rem(side) * rem_size
    }

    pub fn is_collapsed(&self, side: RailSide) -> bool {
        self.slot(side).collapsed
    }

    pub fn plan(&self, viewport_width: f32, viewport_height: f32) -> ShellLayoutDecision {
        resolve_shell_layout(ShellLayoutInput {
            viewport_width,
            viewport_height,
            left_width_rem: self.left.width_rem,
            left_collapsed: self.left.collapsed,
            right_width_rem: self.right.width_rem,
            right_collapsed: self.right.collapsed,
        })
    }

    pub fn effective_width_rem(&self, side: RailSide) -> f32 {
        let slot = self.slot(side);
        if slot.collapsed {
            return crate::rune_ui::tokens::COLLAPSED_RAIL_WIDTH_REM;
        }
        if slot.width_rem.is_finite() {
            slot.width_rem.max(RAIL_MIN_WIDTH_REM)
        } else {
            RAIL_DEFAULT_WIDTH_REM
        }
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
        if self.is_collapsed(side) || !x.is_finite() {
            return;
        }
        self.drag = Some(SplitDrag {
            side,
            start_x: x,
            start_width_rem: self.width_rem(side),
        });
    }

    pub fn resize(&mut self, viewport_width: f32, rem_size: f32, x: f32) -> bool {
        let Some(drag) = self.drag else {
            return false;
        };
        if !viewport_width.is_finite() || !rem_size.is_finite() || rem_size <= 0.0 || !x.is_finite()
        {
            return false;
        }
        let gutter = rem_size * COLUMN_GUTTER_WIDTH_REM;
        let gutters = u16::from(!self.left.collapsed) + u16::from(!self.right.collapsed);
        let available_pts =
            viewport_width - f32::from(gutters) * gutter - 2.0 * rem_size * VIEWPORT_INSET_REM;
        let other = match drag.side {
            RailSide::Left => self.effective_width_rem(RailSide::Right),
            RailSide::Right => self.effective_width_rem(RailSide::Left),
        };
        let maximum_pts = available_pts - rem_size * (other + SHELL_MIN_CENTRE_WIDTH_REM);
        let minimum_pts = rem_size * RAIL_MIN_WIDTH_REM;
        if maximum_pts < minimum_pts {
            return false;
        }
        let candidate =
            drag.start_width_rem + ((x - drag.start_x) / rem_size) * drag.side.direction();
        let maximum_rem = maximum_pts / rem_size;
        let width_rem = candidate.clamp(RAIL_MIN_WIDTH_REM, maximum_rem);
        let slot = self.slot_mut(drag.side);
        if (slot.width_rem - width_rem).abs() <= f32::EPSILON {
            return false;
        }
        slot.width_rem = width_rem;
        true
    }

    pub fn finish_drag(&mut self) {
        self.drag = None;
    }

    pub fn reset_width(&mut self, side: RailSide) {
        self.slot_mut(side).width_rem = RAIL_DEFAULT_WIDTH_REM;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn viewport() -> f32 {
        1200.0
    }

    fn rem() -> f32 {
        16.0
    }

    #[test]
    fn rail_widths_are_rem_units_and_resize_with_pointer_delta() -> Result<(), String> {
        let mut layout = ShellLayoutState::default();
        if (layout.width_pts(RailSide::Left, rem()) - 280.0).abs() > 0.001 {
            return Err("default rail width should resolve to 280 pt at 16 pt rem".into());
        }
        layout.left.width_rem = 300.0 / 16.0;
        layout.right.width_rem = 260.0 / 16.0;
        let maximum = viewport()
            - 2.0 * rem() * VIEWPORT_INSET_REM
            - 2.0 * rem() * COLUMN_GUTTER_WIDTH_REM
            - 260.0
            - rem() * SHELL_MIN_CENTRE_WIDTH_REM;
        layout.begin_drag(RailSide::Left, 100.0);
        layout.resize(viewport(), rem(), 10_000.0);
        if (layout.width_pts(RailSide::Left, rem()) - maximum).abs() > 0.01 {
            return Err("left rail should clamp to the available width".into());
        }
        layout.begin_drag(RailSide::Left, 100.0);
        layout.resize(viewport(), rem(), -10_000.0);
        if (layout.width_pts(RailSide::Left, rem()) - 140.0).abs() > 0.01 {
            return Err("left rail should clamp to the minimum width".into());
        }
        layout.right.width_rem = 280.0 / 16.0;
        layout.begin_drag(RailSide::Right, 100.0);
        layout.resize(viewport(), rem(), 60.0);
        if (layout.width_pts(RailSide::Right, rem()) - 320.0).abs() > 0.01 {
            return Err("right rail drag should invert the pointer delta".into());
        }
        layout.finish_drag();
        if layout.drag.is_some() {
            return Err("finish_drag should clear the active drag".into());
        }
        Ok(())
    }

    #[test]
    fn collapse_cancels_only_the_same_side_drag_and_preserves_width() -> Result<(), String> {
        let mut layout = ShellLayoutState::default();
        layout.left.width_rem = 20.0;
        layout.begin_drag(RailSide::Left, 100.0);
        if !layout.toggle_collapsed(RailSide::Left, true) {
            return Err("collapse should transition once".into());
        }
        if layout.drag.is_some() {
            return Err("collapsing the dragged rail should cancel the drag".into());
        }
        if layout.toggle_collapsed(RailSide::Left, true) {
            return Err("repeated collapse must be a no-op".into());
        }
        if (layout.width_rem(RailSide::Left) - 20.0).abs() > f32::EPSILON {
            return Err("collapse must preserve the stored width".into());
        }
        layout.begin_drag(RailSide::Right, 100.0);
        layout.toggle_collapsed(RailSide::Left, false);
        if layout.drag.is_none() {
            return Err("uncollapsing the other rail must not cancel the drag".into());
        }
        layout.reset_width(RailSide::Left);
        if (layout.width_rem(RailSide::Left) - RAIL_DEFAULT_WIDTH_REM).abs() > f32::EPSILON {
            return Err("reset_width should restore the rem default".into());
        }
        Ok(())
    }

    #[test]
    fn tiny_viewports_and_non_finite_resize_inputs_are_rejected() -> Result<(), String> {
        let mut layout = ShellLayoutState::default();
        let original = layout.width_rem(RailSide::Left);
        layout.begin_drag(RailSide::Left, 100.0);
        if layout.resize(10.0, rem(), 1000.0) {
            return Err("tiny viewport must reject resize".into());
        }
        if layout.resize(viewport(), 0.0, 120.0) {
            return Err("zero rem size must reject resize".into());
        }
        if layout.resize(viewport(), rem(), f32::NAN) {
            return Err("non-finite pointer x must reject resize".into());
        }
        if (layout.width_rem(RailSide::Left) - original).abs() > f32::EPSILON {
            return Err("rejected resize must not mutate width".into());
        }
        if layout.resize(viewport(), rem(), 100.0) {
            return Err("same-position resize must report no change".into());
        }
        Ok(())
    }

    #[test]
    fn shell_plan_keeps_preview_room_and_never_mutates_stored_widths() -> Result<(), String> {
        let mut layout = ShellLayoutState::default();
        layout.left.width_rem = 21.0;
        layout.right.width_rem = 19.0;
        for (width, height, rails) in [
            (640.0, 480.0, false),
            (740.0, 900.0, false),
            (900.0, 700.0, false),
            (1100.0, 480.0, true),
            (1100.0, 800.0, true),
            (1440.0, 900.0, true),
        ] {
            let decision = layout.plan(width, height);
            if decision.docks_rails() != rails {
                return Err(format!(
                    "{width}x{height} expected rails={rails}, got {:?}",
                    decision.mode
                ));
            }
            if decision.docks_rails() {
                let minimum_centre = SHELL_MIN_CENTRE_WIDTH_REM * decision.rem_size;
                if decision.centre_width_pts + 0.001 < minimum_centre {
                    return Err(format!(
                        "{width}x{height} centre {} below {minimum_centre}",
                        decision.centre_width_pts
                    ));
                }
            }
        }
        if (layout.left.width_rem - 21.0).abs() > f32::EPSILON
            || (layout.right.width_rem - 19.0).abs() > f32::EPSILON
        {
            return Err("planning layouts must not rewrite stored rail widths".into());
        }
        Ok(())
    }

    #[test]
    fn drag_clamp_preserves_minimum_centre_and_other_rail() -> Result<(), String> {
        let mut layout = ShellLayoutState::default();
        layout.right.width_rem = 19.0;
        layout.begin_drag(RailSide::Left, 0.0);
        if !layout.resize(1440.0, rem(), 10_000.0) {
            return Err("drag should resize within the available room".into());
        }
        let decision = layout.plan(1440.0, 900.0);
        if !decision.docks_rails() {
            return Err("clamped drag must keep the shell in rails mode".into());
        }
        let minimum_centre = SHELL_MIN_CENTRE_WIDTH_REM * decision.rem_size;
        if decision.centre_width_pts + 0.001 < minimum_centre {
            return Err("clamped drag consumed the minimum centre width".into());
        }
        if (layout.right.width_rem - 19.0).abs() > f32::EPSILON {
            return Err("dragging the left rail must not rewrite the right rail".into());
        }
        Ok(())
    }
}
