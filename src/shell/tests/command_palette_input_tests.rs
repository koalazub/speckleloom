use super::{CaptureWindow, ui_design};
use gpui::{
    Context, IntoElement, ParentElement, Render, Styled, TestAppContext, Window, div, px, size,
};

struct QueryFixture {
    query: String,
}

impl Render for QueryFixture {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<'_, Self>) -> impl IntoElement {
        let palette = ui_design::Palette::for_appearance(window.appearance());
        div()
            .size_full()
            .p_4()
            .child(CaptureWindow::command_palette_query_row(
                &self.query,
                palette,
            ))
    }
}

fn draw(window_cx: &mut gpui::VisualTestContext) {
    window_cx.update(|window, app| {
        window.draw(app).clear(app);
    });
}

#[gpui::test]
async fn empty_query_overlays_caret_on_placeholder_and_typed_query_keeps_caret_after_text(
    cx: &mut TestAppContext,
) {
    let (fixture, window_cx) = cx.add_window_view(|_, _| QueryFixture {
        query: String::new(),
    });
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("palette window");
    window_cx.simulate_window_resize(handle, size(px(480.), px(200.)));
    draw(window_cx);
    let query = window_cx
        .debug_bounds("command-palette-query")
        .expect("query row");
    let input = window_cx
        .debug_bounds("command-palette-input")
        .expect("empty query input container");
    let placeholder = window_cx
        .debug_bounds("command-palette-placeholder")
        .expect("placeholder text");
    let caret = window_cx
        .debug_bounds("command-palette-caret")
        .expect("empty query caret");
    assert!(
        (f32::from(caret.origin.x) - f32::from(placeholder.origin.x)).abs() <= 1.0,
        "caret {caret:?} placeholder {placeholder:?}"
    );
    assert!(
        (f32::from(caret.origin.y) - f32::from(placeholder.origin.y)).abs() <= 1.0,
        "caret {caret:?} placeholder {placeholder:?}"
    );
    assert!(f32::from(input.origin.x) >= f32::from(query.origin.x));
    assert!(f32::from(input.right()) <= f32::from(query.right()) + 1.0);
    assert!(f32::from(placeholder.origin.x) >= f32::from(input.origin.x));
    assert!(f32::from(caret.origin.x) >= f32::from(input.origin.x));
    assert!(f32::from(caret.right()) <= f32::from(input.right()) + 1.0);

    fixture.update(window_cx, |fixture, cx| {
        fixture.query = "bench".to_owned();
        cx.notify();
    });
    draw(window_cx);
    assert!(window_cx.debug_bounds("command-palette-input").is_none());
    let text = window_cx
        .debug_bounds("command-palette-text")
        .expect("typed query text");
    let caret = window_cx
        .debug_bounds("command-palette-caret")
        .expect("typed query caret");
    assert!(
        f32::from(caret.origin.x) >= f32::from(text.right()) - 1.0,
        "caret {caret:?} text {text:?}"
    );
    assert!((f32::from(caret.origin.y) - f32::from(text.origin.y)).abs() <= 1.0);
}
