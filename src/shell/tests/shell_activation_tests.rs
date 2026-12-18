use super::{app_menu, replay_loop_presentation, replay_loop_toggle, source_choice, ui_design};
use crate::design_controls::control_button_listener;
use gpui::{
    Context, Entity, FocusHandle, Focusable, InteractiveElement, KeyDownEvent, KeyUpEvent,
    Keystroke, Modifiers, ParentElement, Render, Styled, TestAppContext, VisualTestContext, Window,
    WindowAppearance, div, px, size,
};
use std::cell::Cell;
use std::rc::Rc;

#[derive(Clone)]
struct ActivationCounts {
    primary: Rc<Cell<usize>>,
    source: Rc<Cell<usize>>,
    replay_loop: Rc<Cell<usize>>,
    disabled: Rc<Cell<usize>>,
    preview_toggles: Rc<Cell<usize>>,
}

impl ActivationCounts {
    fn new() -> Self {
        Self {
            primary: Rc::new(Cell::new(0)),
            source: Rc::new(Cell::new(0)),
            replay_loop: Rc::new(Cell::new(0)),
            disabled: Rc::new(Cell::new(0)),
            preview_toggles: Rc::new(Cell::new(0)),
        }
    }
}

struct ActivationFixture {
    focus_handle: FocusHandle,
    counts: ActivationCounts,
}

impl Focusable for ActivationFixture {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ActivationFixture {
    fn render(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> impl gpui::IntoElement {
        let palette = ui_design::Palette::for_appearance(WindowAppearance::Dark);
        let primary = self.counts.primary.clone();
        let source = self.counts.source.clone();
        let replay_loop = self.counts.replay_loop.clone();
        let disabled = self.counts.disabled.clone();
        div()
            .id("activation-fixture")
            .track_focus(&self.focus_handle)
            .size_full()
            .p_4()
            .flex()
            .flex_col()
            .gap_2()
            .child(control_button_listener(
                "primary-capture",
                "Start Camera Preview",
                palette,
                ui_design::ButtonTone::Primary,
                move |_, _, _| primary.set(primary.get() + 1),
                true,
            ))
            .child(source_choice(
                "source-camera",
                "Camera",
                "Preview a connected event camera. Recording stays separate.",
                palette,
                true,
                true,
                move |_, _, _| source.set(source.get() + 1),
            ))
            .child(replay_loop_toggle(false, true, palette, move |_, _, _| {
                replay_loop.set(replay_loop.get() + 1);
            }))
            .child(control_button_listener(
                "disabled-capture",
                "Stop Preview",
                palette,
                ui_design::ButtonTone::Secondary,
                move |_, _, _| disabled.set(disabled.get() + 1),
                false,
            ))
            .on_action(cx.listener(|this, _: &app_menu::TogglePreview, _, cx| {
                this.counts
                    .preview_toggles
                    .set(this.counts.preview_toggles.get() + 1);
                cx.notify();
            }))
    }
}

fn draw(window_cx: &mut VisualTestContext) {
    window_cx.update(|window, app| {
        window.draw(app).clear(app);
    });
}

fn mount(
    cx: &mut TestAppContext,
    counts: ActivationCounts,
) -> (Entity<ActivationFixture>, &mut VisualTestContext) {
    let (fixture, window_cx) = cx.add_window_view(move |window, cx| {
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        ActivationFixture {
            focus_handle,
            counts,
        }
    });
    let window_handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("activation fixture window");
    window_cx.simulate_window_resize(window_handle, size(px(720.), px(560.)));
    draw(window_cx);
    (fixture, window_cx)
}

fn click(window_cx: &mut VisualTestContext, selector: &'static str) {
    let bounds = window_cx
        .debug_bounds(selector)
        .expect("missing laid-out control");
    window_cx.simulate_click(bounds.center(), Modifiers::default());
    draw(window_cx);
}

fn press(window_cx: &mut VisualTestContext, key: &'static str) {
    let keystroke = Keystroke::parse(key).expect("valid keystroke fixture");
    window_cx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    window_cx.simulate_event(KeyUpEvent { keystroke });
    draw(window_cx);
}

#[gpui::test]
fn focused_shell_controls_activate_from_enter_and_space_like_clicks(cx: &mut TestAppContext) {
    let counts = ActivationCounts::new();
    let (fixture, window_cx) = mount(cx, counts.clone());

    click(window_cx, "primary-capture");
    assert_eq!(counts.primary.get(), 1);
    press(window_cx, "enter");
    assert_eq!(counts.primary.get(), 2);
    press(window_cx, "space");
    assert_eq!(counts.primary.get(), 3);

    click(window_cx, "source-camera");
    assert_eq!(counts.source.get(), 1);
    press(window_cx, "enter");
    assert_eq!(counts.source.get(), 2);
    press(window_cx, "space");
    assert_eq!(counts.source.get(), 3);

    click(window_cx, "replay-loop-toggle");
    assert_eq!(counts.replay_loop.get(), 1);
    press(window_cx, "enter");
    assert_eq!(counts.replay_loop.get(), 2);
    press(window_cx, "space");
    assert_eq!(counts.replay_loop.get(), 3);
    assert_eq!(counts.disabled.get(), 0);

    assert_eq!(
        fixture.read_with(window_cx, |fixture, _| fixture.counts.primary.get()),
        3
    );
}

#[gpui::test]
fn disabled_shell_control_ignores_click_and_keyboard_activation(cx: &mut TestAppContext) {
    let counts = ActivationCounts::new();
    let (_fixture, window_cx) = mount(cx, counts.clone());

    click(window_cx, "disabled-capture");
    assert_eq!(counts.disabled.get(), 0);
    press(window_cx, "enter");
    assert_eq!(counts.disabled.get(), 0);
    press(window_cx, "space");
    assert_eq!(counts.disabled.get(), 0);
}

#[gpui::test]
fn app_bindings_leave_space_to_focused_shell_controls(cx: &mut TestAppContext) {
    cx.update(|app| app.bind_keys(app_menu::key_bindings()));
    let counts = ActivationCounts::new();
    let (_fixture, window_cx) = mount(cx, counts.clone());

    click(window_cx, "primary-capture");
    counts.primary.set(0);
    press(window_cx, "space");
    assert_eq!(counts.primary.get(), 1);
    assert_eq!(counts.preview_toggles.get(), 0);

    click(window_cx, "source-camera");
    counts.source.set(0);
    press(window_cx, "space");
    assert_eq!(counts.source.get(), 1);
    assert_eq!(counts.preview_toggles.get(), 0);

    click(window_cx, "replay-loop-toggle");
    counts.replay_loop.set(0);
    press(window_cx, "space");
    assert_eq!(counts.replay_loop.get(), 1);
    assert_eq!(counts.preview_toggles.get(), 0);
}

#[test]
fn loop_toggle_uses_an_icon_with_text_and_keeps_checked_state_accessible() {
    let idle = replay_loop_presentation(false);
    let checked = replay_loop_presentation(true);
    assert_eq!(ui_design::LOOP_REPLAY_LABEL, "↻ Loop");
    assert!(idle.label.starts_with('↻'));
    assert_eq!(idle.label, checked.label);
    assert_ne!(idle.label, "Loop Replay");
    assert!(!idle.accessible_label.contains("Loop Replay"));
    assert_eq!(idle.toggled, gpui::Toggled::False);
    assert_eq!(checked.toggled, gpui::Toggled::True);
}
