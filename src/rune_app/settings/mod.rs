use rune::{Cx, El, col, text};

use crate::rune_app::state::AppState;

#[derive(Default)]
pub struct SettingsState {
    pub open: bool,
    pub status: String,
}

pub fn view(_app: &AppState, _cx: &mut Cx<AppState>) -> El {
    col()
        .key("settings-root")
        .role("group")
        .label("Settings")
        .child(text("Settings"))
}
