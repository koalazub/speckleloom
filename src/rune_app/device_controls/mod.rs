use rune::{Cx, El, col, text};

use crate::rune_app::state::AppState;

#[derive(Default)]
pub struct DeviceControlsState {
    pub open: bool,
}

pub fn view(_app: &AppState, _cx: &mut Cx<AppState>) -> El {
    col()
        .key("device-controls-root")
        .role("group")
        .label("Camera Controls")
        .child(text("Camera Controls"))
}
