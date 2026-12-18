use rune::{Cx, El, col, text};

use crate::rune_app::state::AppState;

#[derive(Default)]
pub struct ReplayState {
    pub ready: bool,
}

pub fn view(_app: &AppState, _cx: &mut Cx<AppState>) -> El {
    col()
        .key("replay-analysis-root")
        .role("group")
        .label("Replay analysis")
        .child(text("Replay analysis"))
}
