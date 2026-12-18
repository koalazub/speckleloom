pub use crate::rune_ui::charts::*;
pub use crate::rune_ui::controls::*;
pub use crate::rune_ui::feedback::*;
pub use crate::rune_ui::scroll::*;
pub use crate::rune_ui::shapes::*;
pub use crate::rune_ui::surfaces::*;

use rune::{Cx, El, Tx, col};

use crate::rune_ui::palette::ButtonTone;
use crate::rune_ui::style::body_text;
use crate::rune_ui::tokens::{
    DEFAULT_WIDTH, PLACEHOLDER_PADDING_REM, SPACE_3_REM, UiThemeMode, ui_style,
};

pub fn pane(key: impl Into<String>, label: impl Into<String>, dark: bool) -> El {
    let ui = ui_style(DEFAULT_WIDTH, dark, UiThemeMode::System);
    pane_styled(&ui, key, "group", label)
}

pub fn placeholder_view<S: 'static>(
    title: &'static str,
    key: &'static str,
    cx: &mut Cx<S>,
) -> El {
    let ui = ui_style(cx.window_width(), cx.system_dark(), UiThemeMode::System);
    let palette = ui.palette;
    col()
        .key(key)
        .role("group")
        .label(title)
        .px(ui.rem(PLACEHOLDER_PADDING_REM))
        .py(ui.rem(SPACE_3_REM))
        .child(body_text(&ui, title, ui.color(palette.text)))
}

pub fn action_button<S: 'static>(
    key: impl Into<String>,
    label: impl Into<String>,
    enabled: bool,
    on_press: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let ui = ui_style(DEFAULT_WIDTH, true, UiThemeMode::System);
    button_with_action(&ui, key, label, ButtonTone::Secondary, enabled, on_press)
}
