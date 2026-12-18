use std::borrow::Cow;

use rune::{El, GrowthSpec, OverscrollBehavior, ScrollSpec, Tx, WheelEvent, col};

use crate::rune_ui::tokens::UiStyle;

fn contained_viewport(ui: &UiStyle, key: String, content: El, grow: bool) -> El {
    let inner_key = format!("{key}-content");
    let wheel_key = key.clone();
    let inner = col()
        .key(inner_key)
        .w_full()
        .min_w(ui.rem(0.0))
        .on_wheel_any(move |_event: WheelEvent, tx: &mut Tx| {
            tx.forward_wheel_to(wheel_key.clone());
            false
        })
        .child(content);
    let mut viewport = col()
        .key(key)
        .w_full()
        .min_w(ui.rem(0.0))
        .min_h(ui.rem(0.0))
        .scroll(ScrollSpec::default())
        .overscroll_behavior(OverscrollBehavior::Contain)
        .child(inner);
    if grow {
        viewport = viewport.grow(1.0);
    }
    viewport
}

pub fn contained_scroll(ui: &UiStyle, key: impl Into<String>, content: El) -> El {
    contained_viewport(ui, key.into(), content, true)
}

pub fn contained_scroll_sized(
    ui: &UiStyle,
    key: impl Into<String>,
    height_rem: f32,
    content: El,
) -> El {
    contained_viewport(ui, key.into(), content, false).h(ui.rem(height_rem))
}

pub fn contained_scroll_auto(ui: &UiStyle, key: impl Into<String>, content: El) -> El {
    contained_viewport(ui, key.into(), content, false)
}

pub fn scroll_container(ui: &UiStyle, key: impl Into<String>, content: El) -> El {
    contained_scroll(ui, key, content)
}

pub fn nested_y_scroll(ui: &UiStyle, key: impl Into<String>, content: El) -> El {
    contained_scroll(ui, key, content)
}

pub fn virtual_rows<S: 'static>(
    ui: &UiStyle,
    key: impl Into<String>,
    count: usize,
    estimated_row_height_rem: f32,
    row_key: impl for<'a> Fn(&'a S, usize) -> Cow<'a, str> + 'static,
    build: impl Fn(&S, usize) -> El + 'static,
) -> El {
    let key: String = key.into();
    col()
        .key(key)
        .w_full()
        .min_w(ui.rem(0.0))
        .growth(GrowthSpec::default())
        .virtual_rows(count, ui.rem(estimated_row_height_rem), row_key, build)
}

pub fn virtual_scroll_list<S: 'static>(
    ui: &UiStyle,
    key: impl Into<String>,
    count: usize,
    estimated_row_height_rem: f32,
    row_key: impl for<'a> Fn(&'a S, usize) -> Cow<'a, str> + 'static,
    build: impl Fn(&S, usize) -> El + 'static,
) -> El {
    let key: String = key.into();
    let rows_key = format!("{key}-rows");
    let rows = virtual_rows(
        ui,
        rows_key,
        count,
        estimated_row_height_rem,
        row_key,
        build,
    );
    contained_scroll(ui, key, rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rune_ui::tokens::{UiThemeMode, ui_style};
    use rune::rune_json::Value;
    use rune::{Cx, Env, Runtime, ScrollPos, ScrollSpec, WheelEvent, col, row, text};
    use std::borrow::Cow;
    use std::cell::Cell;
    use std::rc::Rc;

    #[derive(Default)]
    struct ScrollState {
        outer_wheel_calls: Rc<Cell<u32>>,
        inner_offset: Rc<Cell<f32>>,
        outer_offset: Rc<Cell<f32>>,
    }

    fn scroll_view(state: &ScrollState, _: &mut Cx<ScrollState>) -> El {
        let ui = ui_style(1100.0, true, UiThemeMode::System);
        let outer_wheel_calls = state.outer_wheel_calls.clone();
        let inner_offset = state.inner_offset.clone();
        let outer_offset = state.outer_offset.clone();
        let inner = contained_scroll(
            &ui,
            "inner-scroll",
            col().key("inner-content").w_full().h(1200.0),
        )
        .on_scroll_offset(move |pos: ScrollPos| {
            let [_, y] = pos.offset;
            inner_offset.set(y);
        });
        let inner_slot = col().key("inner-slot").w(300.0).h(200.0).child(inner);
        let outer_body = col().key("outer-body").w_full().h(2000.0).child(inner_slot);
        col()
            .key("scroll-root")
            .w_full()
            .h_full()
            .on_wheel(
                move |_: &mut ScrollState, _event: WheelEvent, _tx: &mut Tx| {
                    outer_wheel_calls.set(outer_wheel_calls.get() + 1);
                    false
                },
            )
            .child(
                col()
                    .key("outer-scroll")
                    .w_full()
                    .h_full()
                    .min_h(ui.rem(0.0))
                    .scroll(ScrollSpec::default())
                    .on_scroll_offset(move |pos: ScrollPos| {
                        let [_, y] = pos.offset;
                        outer_offset.set(y);
                    })
                    .child(outer_body),
            )
    }

    #[test]
    fn nested_scroll_consumes_wheel_without_chaining_to_outer_or_ancestors() {
        let mut rt = Runtime::new(
            ScrollState::default(),
            scroll_view,
            (300.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.set_wheel_glide(false);
        rt.frame(0.0);
        rt.wheel_event(WheelEvent::new(0.0, -60.0).at(50.0, 100.0));
        rt.frame(0.0);
        assert_eq!(rt.state.inner_offset.get(), 60.0);
        assert_eq!(rt.state.outer_offset.get(), 0.0);
        assert_eq!(rt.state.outer_wheel_calls.get(), 0);

        let mut boundary = Runtime::new(
            ScrollState::default(),
            scroll_view,
            (300.0, 200.0),
            Env::new(true, 1.0),
        );
        boundary.set_wheel_glide(false);
        boundary.frame(0.0);
        boundary.wheel_event(WheelEvent::new(0.0, -100000.0).at(50.0, 100.0));
        boundary.frame(0.0);
        assert_eq!(boundary.state.inner_offset.get(), 1000.0);
        assert_eq!(boundary.state.outer_offset.get(), 0.0);
        assert_eq!(boundary.state.outer_wheel_calls.get(), 0);
    }

    struct RowState;

    fn virtual_view(_: &RowState, _: &mut Cx<RowState>) -> El {
        let ui = ui_style(1100.0, false, UiThemeMode::System);
        let row_ui = ui;
        col()
            .key("virtual-root")
            .w_full()
            .h_full()
            .child(virtual_scroll_list(
                &ui,
                "rows-scroll",
                1000,
                1.5,
                |_: &RowState, index| Cow::Owned(format!("row-{index}")),
                move |_: &RowState, index| {
                    row()
                        .role("listitem")
                        .label(format!("Row {index}"))
                        .h(row_ui.rem(1.5))
                        .child(text(format!("Row {index}")))
                },
            ))
    }

    fn count_prefix(value: &Value, prefix: &str) -> usize {
        let own = usize::from(
            value
                .get("key")
                .and_then(Value::as_str)
                .is_some_and(|key| key.starts_with(prefix)),
        );
        let children = value
            .get("children")
            .and_then(Value::as_array)
            .map(|children| {
                children
                    .iter()
                    .map(|child| count_prefix(child, prefix))
                    .sum()
            })
            .unwrap_or(0);
        own + children
    }

    #[test]
    fn virtual_scroll_list_mounts_a_bounded_window_of_rows() {
        let mut rt = Runtime::new(
            RowState,
            virtual_view,
            (1100.0, 300.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        let tree = rt.accessibility_json();
        let mounted = count_prefix(&tree, "row-");
        assert!(mounted > 0, "visible rows must mount");
        assert!(
            mounted < 1000,
            "offscreen rows must stay unmounted, got {mounted}"
        );
    }
}
