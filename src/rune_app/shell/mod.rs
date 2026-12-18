use rune::{Cx, El, col, el, text};

use crate::rune_app::state::AppState;

#[derive(Default)]
pub struct ShellState {
    pub status_line: String,
}

pub fn view(_app: &AppState, _cx: &mut Cx<AppState>) -> El {
    col()
        .key("capture-shell-root")
        .role("application")
        .label("Prophesee Capture")
        .child(
            el().key("capture-toolbar")
                .role("toolbar")
                .label("Capture session")
                .child(text("Prophesee Capture")),
        )
        .child(
            el().key("capture-centre")
                .role("main")
                .label("Capture centre")
                .grow(1.0),
        )
}
