use rune::{Cx, El, col, text};

use crate::rune_app::state::AppState;

pub fn view(_app: &AppState, _cx: &mut Cx<AppState>) -> El {
    col()
        .key("about-root")
        .role("group")
        .label("About Prophesee Capture")
        .child(text("Prophesee Capture"))
}
