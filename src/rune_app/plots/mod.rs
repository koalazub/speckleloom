use rune::{Cx, El, col, text};

use crate::rune_app::state::AppState;

#[derive(Default)]
pub struct PlotsState {
    pub needle_exploded: bool,
    pub selected_channel: u8,
}

pub fn piezo_view(_app: &AppState, _cx: &mut Cx<AppState>) -> El {
    col()
        .key("piezo-contact-pane")
        .role("group")
        .label("Piezo contact")
        .child(text("Piezo contact"))
}

pub fn needle_view(_app: &AppState, _cx: &mut Cx<AppState>) -> El {
    col()
        .key("needle-pane")
        .role("group")
        .label("Needle")
        .child(text("Needle"))
}

pub fn timeline_view(_app: &AppState, _cx: &mut Cx<AppState>) -> El {
    col()
        .key("timeline-pane")
        .role("group")
        .label("Timeline")
        .child(text("Timeline"))
}
