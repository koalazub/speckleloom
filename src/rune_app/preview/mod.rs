use rune::{App, Cx, El, col, el};

use crate::rune_app::state::AppState;

#[derive(Default)]
pub struct PreviewState {
    pub paused: bool,
    pub visible: bool,
}

pub fn attach(app: App<AppState>) -> App<AppState> {
    app
}

pub fn view(_app: &AppState, _cx: &mut Cx<AppState>) -> El {
    col()
        .key("preview-root")
        .role("group")
        .label("Preview")
        .child(el().key("preview-viewport").w_full().h_full())
}
