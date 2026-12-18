use rune::{Cx, El, Tx, col, el, text};

use crate::rune_ui::palette::Palette;
use crate::rune_ui::tokens::rem_size_for_width;

pub fn pane(key: impl Into<String>, label: impl Into<String>, dark: bool) -> El {
    let palette = Palette::for_dark(dark);
    col()
        .key(key.into())
        .role("group")
        .label(label)
        .fill(Palette::color(palette.surface))
        .border(1.0, Palette::color(palette.border))
        .radius(8.0)
}

pub fn placeholder_view<S: 'static>(title: &'static str, key: &'static str, cx: &mut Cx<S>) -> El {
    let _ = rem_size_for_width(cx.window_width());
    col().key(key).px(32.0).child(text(title))
}

pub fn action_button<S: 'static>(
    key: impl Into<String>,
    label: impl Into<String>,
    enabled: bool,
    on_press: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let label = label.into();
    let mut button = el()
        .key(key.into())
        .role("button")
        .label(label.clone())
        .disabled(!enabled)
        .on_press(move |state: &mut S, tx: &mut Tx| {
            if enabled {
                on_press(state, tx);
            }
        })
        .child(text(label));
    if enabled {
        button = button.focusable(true);
    }
    button
}
