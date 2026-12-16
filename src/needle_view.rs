#[path = "needle_calibration_pane.rs"]
mod needle_calibration_pane;
#[path = "needle_paint.rs"]
mod needle_paint;
#[path = "needle_pane.rs"]
mod needle_pane;
#[path = "needle_plot.rs"]
mod needle_plot;
#[path = "needle_state.rs"]
mod needle_state;

pub(crate) use needle_pane::{NeedleViewState, render_needle_pane};
pub(crate) use needle_plot::{ScopeZoomAxis, step_scope_ch4_scale, step_scope_timebase};
pub(crate) use needle_state::NeedleNotice;
#[allow(unused_imports)]
pub(crate) use needle_state::{
    CaptureSlot, NeedleAction, NeedleGesture, NeedleNoticeTone, NeedleState,
};
