use crate::rune_ui::tokens::{
    COLLAPSED_RAIL_WIDTH_REM, COLUMN_GUTTER_WIDTH_REM, MIN_SHELL_VIEWPORT_HEIGHT,
    RAIL_DEFAULT_WIDTH_REM, RAIL_MIN_WIDTH_REM, VIEWPORT_INSET_REM, rem_size_for_width,
};

pub const SHELL_MIN_CENTRE_WIDTH_REM: f32 = 32.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellMode {
    Rails,
    Stacked,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShellLayoutInput {
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub left_width_rem: f32,
    pub left_collapsed: bool,
    pub right_width_rem: f32,
    pub right_collapsed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShellLayoutDecision {
    pub mode: ShellMode,
    pub rem_size: f32,
    pub left_width_pts: f32,
    pub right_width_pts: f32,
    pub centre_width_pts: f32,
}

impl ShellLayoutDecision {
    pub fn docks_rails(self) -> bool {
        self.mode == ShellMode::Rails
    }
}

fn finite_nonnegative(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        0.0
    }
}

fn effective_rail_width_rem(stored_width_rem: f32, collapsed: bool) -> f32 {
    if collapsed {
        return COLLAPSED_RAIL_WIDTH_REM;
    }
    if stored_width_rem.is_finite() {
        stored_width_rem.max(RAIL_MIN_WIDTH_REM)
    } else {
        RAIL_DEFAULT_WIDTH_REM
    }
}

pub fn resolve_shell_layout(input: ShellLayoutInput) -> ShellLayoutDecision {
    let viewport_width = finite_nonnegative(input.viewport_width);
    let viewport_height = finite_nonnegative(input.viewport_height);
    let rem_size = rem_size_for_width(viewport_width);
    let content_width_pts = (viewport_width - 2.0 * VIEWPORT_INSET_REM * rem_size).max(0.0);
    let stacked = ShellLayoutDecision {
        mode: ShellMode::Stacked,
        rem_size,
        left_width_pts: content_width_pts,
        right_width_pts: content_width_pts,
        centre_width_pts: content_width_pts,
    };
    if viewport_height <= MIN_SHELL_VIEWPORT_HEIGHT || viewport_width <= 0.0 {
        return stacked;
    }
    let left_rem = effective_rail_width_rem(input.left_width_rem, input.left_collapsed);
    let right_rem = effective_rail_width_rem(input.right_width_rem, input.right_collapsed);
    let expanded_rails = u8::from(!input.left_collapsed) + u8::from(!input.right_collapsed);
    let gutter_rem = f32::from(expanded_rails) * COLUMN_GUTTER_WIDTH_REM;
    let available_rem = viewport_width / rem_size - 2.0 * VIEWPORT_INSET_REM - gutter_rem;
    let centre_rem = available_rem - left_rem - right_rem;
    if centre_rem + f32::EPSILON < SHELL_MIN_CENTRE_WIDTH_REM {
        return stacked;
    }
    ShellLayoutDecision {
        mode: ShellMode::Rails,
        rem_size,
        left_width_pts: left_rem * rem_size,
        right_width_pts: right_rem * rem_size,
        centre_width_pts: centre_rem * rem_size,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rune_ui::tokens::{
        COLLAPSED_RAIL_WIDTH_REM, MIN_SHELL_VIEWPORT_HEIGHT, RAIL_DEFAULT_WIDTH_REM,
        RAIL_MIN_WIDTH_REM,
    };

    fn input(
        viewport_width: f32,
        viewport_height: f32,
        left_width_rem: f32,
        left_collapsed: bool,
        right_width_rem: f32,
        right_collapsed: bool,
    ) -> ShellLayoutInput {
        ShellLayoutInput {
            viewport_width,
            viewport_height,
            left_width_rem,
            left_collapsed,
            right_width_rem,
            right_collapsed,
        }
    }

    fn default_input(viewport_width: f32, viewport_height: f32) -> ShellLayoutInput {
        input(
            viewport_width,
            viewport_height,
            RAIL_DEFAULT_WIDTH_REM,
            false,
            RAIL_DEFAULT_WIDTH_REM,
            false,
        )
    }

    #[test]
    fn supported_viewport_table_matches_the_shell_contract() {
        for (width, height) in [
            (640.0, 480.0),
            (740.0, 480.0),
            (740.0, 900.0),
            (900.0, 700.0),
        ] {
            let decision = resolve_shell_layout(default_input(width, height));
            assert_eq!(
                decision.mode,
                ShellMode::Stacked,
                "{width}x{height} must stack"
            );
            assert!(!decision.docks_rails());
        }
        for (width, height) in [(1100.0, 480.0), (1100.0, 800.0), (1440.0, 900.0)] {
            let decision = resolve_shell_layout(default_input(width, height));
            assert_eq!(
                decision.mode,
                ShellMode::Rails,
                "{width}x{height} must dock rails"
            );
            assert!(decision.docks_rails());
            let minimum_centre = SHELL_MIN_CENTRE_WIDTH_REM * decision.rem_size;
            assert!(
                decision.centre_width_pts + 0.001 >= minimum_centre,
                "{width}x{height} centre {} < {minimum_centre}",
                decision.centre_width_pts
            );
        }
    }

    #[test]
    fn short_viewports_stack_even_when_wide_enough() {
        let at_limit = resolve_shell_layout(default_input(1400.0, MIN_SHELL_VIEWPORT_HEIGHT));
        assert_eq!(at_limit.mode, ShellMode::Stacked);
        let above_limit =
            resolve_shell_layout(default_input(1400.0, MIN_SHELL_VIEWPORT_HEIGHT + 1.0));
        assert_eq!(above_limit.mode, ShellMode::Rails);
    }

    #[test]
    fn collapsing_one_rail_frees_enough_centre_width_to_dock() {
        let stacked = resolve_shell_layout(default_input(900.0, 700.0));
        assert_eq!(stacked.mode, ShellMode::Stacked);
        let collapsed_left = resolve_shell_layout(input(
            900.0,
            700.0,
            RAIL_DEFAULT_WIDTH_REM,
            true,
            RAIL_DEFAULT_WIDTH_REM,
            false,
        ));
        assert_eq!(collapsed_left.mode, ShellMode::Rails);
        assert_eq!(
            collapsed_left.left_width_pts,
            COLLAPSED_RAIL_WIDTH_REM * collapsed_left.rem_size
        );
        assert_eq!(
            collapsed_left.right_width_pts,
            RAIL_DEFAULT_WIDTH_REM * collapsed_left.rem_size
        );
    }

    #[test]
    fn stored_widths_below_minimum_resolve_to_minimum_without_mutation() {
        let stored = RAIL_MIN_WIDTH_REM * 0.25;
        let decision = resolve_shell_layout(input(1440.0, 900.0, stored, false, stored, false));
        assert_eq!(decision.mode, ShellMode::Rails);
        assert_eq!(
            decision.left_width_pts,
            RAIL_MIN_WIDTH_REM * decision.rem_size
        );
        assert_eq!(
            decision.right_width_pts,
            RAIL_MIN_WIDTH_REM * decision.rem_size
        );
    }

    #[test]
    fn oversized_or_non_finite_inputs_never_panic_or_dock() {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.0, 0.0] {
            let decision =
                resolve_shell_layout(input(bad, bad, f32::NAN, false, f32::INFINITY, false));
            assert_eq!(decision.mode, ShellMode::Stacked);
            assert!(decision.centre_width_pts.is_finite());
        }
        let wide_stored = resolve_shell_layout(input(1440.0, 900.0, 1000.0, false, 1000.0, false));
        assert_eq!(wide_stored.mode, ShellMode::Stacked);
        let nan_stored =
            resolve_shell_layout(input(1440.0, 900.0, f32::NAN, false, f32::NAN, false));
        assert_eq!(nan_stored.mode, ShellMode::Rails);
        assert_eq!(
            nan_stored.left_width_pts,
            RAIL_DEFAULT_WIDTH_REM * nan_stored.rem_size
        );
    }
}
