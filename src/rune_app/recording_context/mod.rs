use rune::{Cx, El, col, text};

use crate::rune_app::state::AppState;

#[derive(Default)]
pub struct RecordingContextState {
    pub open: bool,
}

pub fn view(_app: &AppState, _cx: &mut Cx<AppState>) -> El {
    col()
        .key("recording-context-root")
        .role("group")
        .label("Recording Context")
        .child(text("Recording Context"))
}
