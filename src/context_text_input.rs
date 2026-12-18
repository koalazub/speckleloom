mod text_input_model;

use crate::ui_design::{
    CONTEXT_INPUT_CARET_GUTTER_REM, CONTEXT_INPUT_CARET_WIDTH_REM, CONTEXT_INPUT_LINE_HEIGHT_REM,
    CONTEXT_INPUT_UNDERLINE_THICKNESS_REM, CONTROL_BORDER_REM, FONT_SIZE_REM,
    PRIMARY_CONTROL_MIN_HEIGHT_REM, Palette,
};
use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, ElementId, ElementInputHandler, Entity,
    EntityInputHandler, FocusHandle, Focusable, GlobalElementId, KeyBinding, LayoutId, MouseButton,
    Pixels, Point, ShapedLine, SharedString, Style, TextRun, UTF16Selection, UnderlineStyle,
    Window, actions, div, fill, point, prelude::*, px, relative, rems, rgb, size,
};
use std::ops::Range;
use text_input_model::TextBuffer;

actions!(
    context_text_input,
    [
        Backspace,
        Delete,
        DeleteWordBackward,
        DeleteWordForward,
        DeleteToStart,
        DeleteToEnd,
        Left,
        Right,
        WordLeft,
        WordRight,
        SelectLeft,
        SelectRight,
        SelectWordLeft,
        SelectWordRight,
        SelectHome,
        SelectEnd,
        SelectAll,
        Home,
        End,
        Paste,
        Cut,
        Copy,
        Submit,
        Cancel
    ]
);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContextTextInputEvent {
    Submit(String),
    Cancel,
}

impl gpui::EventEmitter<ContextTextInputEvent> for ContextTextInput {}

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, Some("ContextTextInput")),
        KeyBinding::new("delete", Delete, Some("ContextTextInput")),
        KeyBinding::new(
            "alt-backspace",
            DeleteWordBackward,
            Some("ContextTextInput"),
        ),
        KeyBinding::new("alt-delete", DeleteWordForward, Some("ContextTextInput")),
        KeyBinding::new("cmd-backspace", DeleteToStart, Some("ContextTextInput")),
        KeyBinding::new("cmd-delete", DeleteToEnd, Some("ContextTextInput")),
        KeyBinding::new("ctrl-backspace", DeleteToStart, Some("ContextTextInput")),
        KeyBinding::new("ctrl-delete", DeleteToEnd, Some("ContextTextInput")),
        KeyBinding::new("ctrl-k", DeleteToEnd, Some("ContextTextInput")),
        KeyBinding::new("ctrl-u", DeleteToStart, Some("ContextTextInput")),
        KeyBinding::new("left", Left, Some("ContextTextInput")),
        KeyBinding::new("right", Right, Some("ContextTextInput")),
        KeyBinding::new("alt-left", WordLeft, Some("ContextTextInput")),
        KeyBinding::new("alt-right", WordRight, Some("ContextTextInput")),
        KeyBinding::new("shift-left", SelectLeft, Some("ContextTextInput")),
        KeyBinding::new("shift-right", SelectRight, Some("ContextTextInput")),
        KeyBinding::new("alt-shift-left", SelectWordLeft, Some("ContextTextInput")),
        KeyBinding::new("alt-shift-right", SelectWordRight, Some("ContextTextInput")),
        KeyBinding::new("cmd-a", SelectAll, Some("ContextTextInput")),
        KeyBinding::new("cmd-v", Paste, Some("ContextTextInput")),
        KeyBinding::new("cmd-c", Copy, Some("ContextTextInput")),
        KeyBinding::new("cmd-x", Cut, Some("ContextTextInput")),
        KeyBinding::new("home", Home, Some("ContextTextInput")),
        KeyBinding::new("ctrl-a", Home, Some("ContextTextInput")),
        KeyBinding::new("cmd-left", Home, Some("ContextTextInput")),
        KeyBinding::new("shift-home", SelectHome, Some("ContextTextInput")),
        KeyBinding::new("cmd-shift-left", SelectHome, Some("ContextTextInput")),
        KeyBinding::new("end", End, Some("ContextTextInput")),
        KeyBinding::new("ctrl-e", End, Some("ContextTextInput")),
        KeyBinding::new("cmd-right", End, Some("ContextTextInput")),
        KeyBinding::new("shift-end", SelectEnd, Some("ContextTextInput")),
        KeyBinding::new("cmd-shift-right", SelectEnd, Some("ContextTextInput")),
        KeyBinding::new("enter", Submit, Some("ContextTextInput")),
        KeyBinding::new("escape", Cancel, Some("ContextTextInput")),
    ]);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PointerSelection {
    Idle,
    Extending,
}

impl PointerSelection {
    fn is_extending(self) -> bool {
        matches!(self, Self::Extending)
    }
}

struct InputGeometry {
    layout: Option<ShapedLine>,
    bounds: Option<Bounds<Pixels>>,
    horizontal_offset: Pixels,
}

impl InputGeometry {
    fn new() -> Self {
        Self {
            layout: None,
            bounds: None,
            horizontal_offset: px(0.),
        }
    }

    fn mouse_index(&self, buffer: &TextBuffer, position: Point<Pixels>) -> usize {
        let (Some(bounds), Some(layout)) = (self.bounds, &self.layout) else {
            return 0;
        };
        if buffer.byte_len() == 0 {
            return 0;
        }
        let index = layout.closest_index_for_x(position.x - bounds.left() + self.horizontal_offset);
        buffer.nearest_grapheme_boundary(index)
    }

    fn bounds_for_utf16_range(
        &self,
        buffer: &TextBuffer,
        range: Range<usize>,
    ) -> Option<Bounds<Pixels>> {
        let layout = self.layout.as_ref()?;
        let bounds = self.bounds?;
        let range = buffer.byte_range_from_utf16(range);
        Some(Bounds::from_corners(
            point(
                bounds.left() + layout.x_for_index(range.start) - self.horizontal_offset,
                bounds.top(),
            ),
            point(
                bounds.left() + layout.x_for_index(range.end) - self.horizontal_offset,
                bounds.bottom(),
            ),
        ))
    }
}

pub struct ContextTextInput {
    focus: FocusHandle,
    label: SharedString,
    buffer: TextBuffer,
    read_only: bool,
    error: Option<SharedString>,
    geometry: InputGeometry,
    pointer_selection: PointerSelection,
}

impl ContextTextInput {
    pub fn new(label: impl Into<SharedString>, text: String, cx: &mut Context<'_, Self>) -> Self {
        Self {
            focus: cx.focus_handle().tab_index(0).tab_stop(true),
            label: label.into(),
            buffer: TextBuffer::new(text),
            read_only: false,
            error: None,
            geometry: InputGeometry::new(),
            pointer_selection: PointerSelection::Idle,
        }
    }

    pub fn text(&self) -> &str {
        self.buffer.text()
    }

    pub fn has_error(&self) -> bool {
        self.error.is_some()
    }

    pub fn is_composing(&self) -> bool {
        self.buffer.is_composing()
    }

    pub fn set_read_only(&mut self, read_only: bool, cx: &mut Context<'_, Self>) {
        if self.read_only == read_only {
            return;
        }
        self.read_only = read_only;
        if read_only {
            self.buffer.unmark();
        }
        cx.notify();
    }

    pub fn set_error(&mut self, error: Option<String>, cx: &mut Context<'_, Self>) {
        self.error = error.map(Into::into);
        cx.notify();
    }

    #[cfg(test)]
    pub fn set_text(&mut self, text: impl Into<String>, cx: &mut Context<'_, Self>) {
        self.buffer.set_text(text.into());
        cx.notify();
    }

    pub fn select_range(&mut self, range: Range<usize>, cx: &mut Context<'_, Self>) {
        self.buffer.select_range(range);
        cx.notify();
    }

    fn submit(&mut self, _: &Submit, _: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.read_only {
            cx.emit(ContextTextInputEvent::Submit(self.buffer.text().to_owned()));
        }
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<'_, Self>) {
        cx.emit(ContextTextInputEvent::Cancel);
    }

    fn left(&mut self, _: &Left, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.buffer.move_left();
        cx.notify();
    }

    fn right(&mut self, _: &Right, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.buffer.move_right();
        cx.notify();
    }

    fn word_left(&mut self, _: &WordLeft, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.buffer.move_word_left();
        cx.notify();
    }

    fn word_right(&mut self, _: &WordRight, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.buffer.move_word_right();
        cx.notify();
    }

    fn select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.buffer.select_left();
        cx.notify();
    }

    fn select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.buffer.select_right();
        cx.notify();
    }

    fn select_word_left(&mut self, _: &SelectWordLeft, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.buffer.select_word_left();
        cx.notify();
    }

    fn select_word_right(
        &mut self,
        _: &SelectWordRight,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.buffer.select_word_right();
        cx.notify();
    }

    fn select_home(&mut self, _: &SelectHome, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.buffer.select_home();
        cx.notify();
    }

    fn select_end(&mut self, _: &SelectEnd, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.buffer.select_end();
        cx.notify();
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.buffer.select_all();
        cx.notify();
    }

    fn home(&mut self, _: &Home, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.buffer.home();
        cx.notify();
    }

    fn end(&mut self, _: &End, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.buffer.end();
        cx.notify();
    }

    fn backspace(&mut self, _: &Backspace, _: &mut Window, cx: &mut Context<'_, Self>) {
        if self.read_only {
            return;
        }
        self.buffer.backspace();
        self.error = None;
        cx.notify();
    }

    fn delete(&mut self, _: &Delete, _: &mut Window, cx: &mut Context<'_, Self>) {
        if self.read_only {
            return;
        }
        self.buffer.delete();
        self.error = None;
        cx.notify();
    }

    fn delete_word_backward(
        &mut self,
        _: &DeleteWordBackward,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.read_only {
            return;
        }
        self.buffer.delete_word_backward();
        self.error = None;
        cx.notify();
    }

    fn delete_word_forward(
        &mut self,
        _: &DeleteWordForward,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.read_only {
            return;
        }
        self.buffer.delete_word_forward();
        self.error = None;
        cx.notify();
    }

    fn delete_to_start(&mut self, _: &DeleteToStart, _: &mut Window, cx: &mut Context<'_, Self>) {
        if self.read_only {
            return;
        }
        self.buffer.delete_to_start();
        self.error = None;
        cx.notify();
    }

    fn delete_to_end(&mut self, _: &DeleteToEnd, _: &mut Window, cx: &mut Context<'_, Self>) {
        if self.read_only {
            return;
        }
        self.buffer.delete_to_end();
        self.error = None;
        cx.notify();
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.replace_text_in_range(None, &text, window, cx);
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<'_, Self>) {
        if let Some(text) = self.buffer.selected_text().map(str::to_owned) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.copy(&Copy, window, cx);
        if self.buffer.has_selection() {
            self.replace_text_in_range(None, "", window, cx);
        }
    }

    fn mouse_index(&self, position: Point<Pixels>) -> usize {
        self.geometry.mouse_index(&self.buffer, position)
    }
}

impl Focusable for ContextTextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl EntityInputHandler for ContextTextInput {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<'_, Self>,
    ) -> Option<String> {
        let range = self.buffer.byte_range_from_utf16(range);
        let text = self.buffer.text().get(range.clone())?.to_owned();
        *actual = Some(self.buffer.utf16_range_from_bytes(range));
        Some(text)
    }

    fn selected_text_range(
        &mut self,
        ignore_disabled: bool,
        _: &mut Window,
        _: &mut Context<'_, Self>,
    ) -> Option<UTF16Selection> {
        if self.read_only && !ignore_disabled {
            return None;
        }
        let selection = self.buffer.utf16_selection();
        Some(UTF16Selection {
            range: selection.range,
            reversed: selection.reversed,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<'_, Self>) -> Option<Range<usize>> {
        self.buffer.marked_utf16_range()
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.buffer.unmark();
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.read_only {
            return;
        }
        self.buffer.replace_text_utf16(range, text);
        self.error = None;
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.read_only {
            return;
        }
        self.buffer
            .replace_and_mark_text_utf16(range, text, selection);
        self.error = None;
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<'_, Self>,
    ) -> Option<Bounds<Pixels>> {
        self.geometry.bounds_for_utf16_range(&self.buffer, range)
    }

    fn character_index_for_point(
        &mut self,
        position: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<'_, Self>,
    ) -> Option<usize> {
        let index = self.mouse_index(position);
        Some(self.buffer.utf16_prefix_len(index))
    }
}

struct InputText {
    input: Entity<ContextTextInput>,
}

impl InputText {
    fn defer_geometry_update(
        &self,
        bounds: Bounds<Pixels>,
        line: ShapedLine,
        offset: Pixels,
        window: &mut Window,
        cx: &mut App,
    ) {
        let input = self.input.clone();
        window.defer(cx, move |_window, cx| {
            input.update(cx, |input, _| {
                input.geometry.layout = Some(line);
                input.geometry.bounds = Some(bounds);
                input.geometry.horizontal_offset = offset;
            });
        });
    }
}

struct InputPaint {
    line: ShapedLine,
    origin: Point<Pixels>,
    selection: Option<Bounds<Pixels>>,
    caret: Bounds<Pixels>,
    palette: Palette,
    offset: Pixels,
}

impl Element for InputText {
    type RequestLayoutState = ();
    type PrepaintState = InputPaint;
    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> InputPaint {
        let input = self.input.read(cx);
        let buffer = &input.buffer;
        let palette = Palette::for_appearance(window.appearance());
        let style = window.text_style();
        let run = TextRun {
            len: buffer.byte_len(),
            font: style.font(),
            color: rgb(palette.text).into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = if let Some(marked) = buffer.marked_range() {
            vec![
                TextRun {
                    len: marked.start,
                    ..run.clone()
                },
                TextRun {
                    len: marked.end - marked.start,
                    underline: Some(UnderlineStyle {
                        color: Some(run.color),
                        thickness: rems(CONTEXT_INPUT_UNDERLINE_THICKNESS_REM)
                            .to_pixels(window.rem_size()),
                        wavy: false,
                    }),
                    ..run.clone()
                },
                TextRun {
                    len: run.len - marked.end,
                    ..run
                },
            ]
            .into_iter()
            .filter(|run| run.len > 0)
            .collect::<Vec<_>>()
        } else {
            vec![run]
        };
        let line = window.text_system().shape_line(
            buffer.text().to_owned().into(),
            style.font_size.to_pixels(window.rem_size()),
            &runs,
            None,
        );
        let caret_x = line.x_for_index(buffer.cursor());
        let available = (bounds.size.width
            - rems(CONTEXT_INPUT_CARET_GUTTER_REM).to_pixels(window.rem_size()))
        .max(px(0.));
        let offset = input
            .geometry
            .horizontal_offset
            .max(caret_x - available)
            .min(caret_x)
            .max(px(0.));
        let origin = point(bounds.left() - offset, bounds.top());
        let selection_range = buffer.selection_range();
        let selection = buffer.has_selection().then(|| {
            Bounds::from_corners(
                point(
                    origin.x + line.x_for_index(selection_range.start),
                    bounds.top(),
                ),
                point(
                    origin.x + line.x_for_index(selection_range.end),
                    bounds.bottom(),
                ),
            )
        });
        InputPaint {
            line,
            origin,
            selection,
            caret: Bounds::new(
                point(origin.x + caret_x, bounds.top()),
                size(
                    rems(CONTEXT_INPUT_CARET_WIDTH_REM).to_pixels(window.rem_size()),
                    bounds.size.height,
                ),
            ),
            palette,
            offset,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        state: &mut InputPaint,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus = self.input.read(cx).focus.clone();
        window.handle_input(
            &focus,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );
        window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
            if let Some(selection) = state.selection {
                let mut color: gpui::Hsla = rgb(state.palette.accent).into();
                color.a = 0.18;
                window.paint_quad(fill(selection, color));
            }
            if let Err(error) = state.line.paint(
                state.origin,
                window.line_height(),
                gpui::TextAlign::Left,
                None,
                window,
                cx,
            ) {
                eprintln!("context text input paint failed: {error}");
            }
            if focus.is_focused(window) {
                window.paint_quad(fill(state.caret, rgb(state.palette.accent)));
            }
        });
        self.defer_geometry_update(bounds, state.line.clone(), state.offset, window, cx);
    }
}

impl Render for ContextTextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let palette = Palette::for_appearance(window.appearance());
        div()
            .id("context-text-input")
            .debug_selector(|| "context-text-input".into())
            .track_focus(&self.focus)
            .key_context("ContextTextInput")
            .role(gpui::Role::TextInput)
            .aria_label(self.label.clone())
            .aria_value(self.buffer.text().to_owned())
            .on_a11y_action(gpui::AccessibleAction::SetValue, {
                let input = cx.entity();
                move |data, window, cx| {
                    if let Some(gpui::accesskit::ActionData::Value(text)) = data {
                        input.update(cx, |input, cx| {
                            let end = input.buffer.utf16_len();
                            input.replace_text_in_range(Some(0..end), text, window, cx);
                        });
                    }
                }
            })
            .aria_description(self.error.clone().unwrap_or_else(|| {
                if self.read_only {
                    "Read-only".into()
                } else {
                    "Text entry. Command-A selects all. Command-V pastes. Option-Delete removes a word."
                        .into()
                }
            }))
            .w_full()
            .min_w_0()
            .min_h(rems(PRIMARY_CONTROL_MIN_HEIGHT_REM))
            .px_2()
            .py_0()
            .border(rems(CONTROL_BORDER_REM))
            .rounded_md()
            .border_color(rgb(if self.error.is_some() {
                palette.danger
            } else {
                palette.control_border
            }))
            .focus(|style| style.border_color(rgb(palette.accent)))
            .bg(rgb(if self.read_only {
                palette.disabled
            } else {
                palette.inset
            }))
            .text_color(rgb(palette.text))
            .text_size(rems(FONT_SIZE_REM))
            .line_height(rems(CONTEXT_INPUT_LINE_HEIGHT_REM))
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::word_left))
            .on_action(cx.listener(Self::word_right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_word_left))
            .on_action(cx.listener(Self::select_word_right))
            .on_action(cx.listener(Self::select_home))
            .on_action(cx.listener(Self::select_end))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::delete_word_backward))
            .on_action(cx.listener(Self::delete_word_forward))
            .on_action(cx.listener(Self::delete_to_start))
            .on_action(cx.listener(Self::delete_to_end))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::submit))
            .on_action(cx.listener(Self::cancel))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                    this.pointer_selection = PointerSelection::Extending;
                    let offset = this.mouse_index(event.position);
                    this.buffer.move_to(offset, event.modifiers.shift);
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &gpui::MouseMoveEvent, _, cx| {
                if this.pointer_selection.is_extending() {
                    let offset = this.mouse_index(event.position);
                    this.buffer.move_to(offset, true);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.pointer_selection = PointerSelection::Idle),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.pointer_selection = PointerSelection::Idle),
            )
            .child(InputText { input: cx.entity() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_text_and_focus_tokens_meet_contrast_in_both_themes() {
        let luminance = |color: u32| {
            let channel = |shift| {
                let value = f64::from((color >> shift) & 255u32) / 255.;
                if value <= 0.04045 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
        };
        let contrast = |a, b| {
            let a = luminance(a);
            let b = luminance(b);
            (a.max(b) + 0.05) / (a.min(b) + 0.05)
        };
        for appearance in [gpui::WindowAppearance::Light, gpui::WindowAppearance::Dark] {
            let palette = Palette::for_appearance(appearance);
            let blend = |shift| {
                let foreground = f64::from((palette.accent >> shift) & 255u32);
                let background = f64::from((palette.inset >> shift) & 255u32);
                ((foreground * 0.18 + background * 0.82).round() as u32) << shift
            };
            let selection = blend(16) | blend(8) | blend(0);
            assert!(contrast(palette.text, selection) >= 4.5);
            assert!(contrast(palette.accent, palette.inset) >= 3.);
            assert!(contrast(palette.accent, palette.surface) >= 3.);
            assert!(contrast(palette.control_border, palette.inset) >= 3.);
        }
    }

    #[gpui::test]
    async fn mounted_input_supports_macos_word_and_line_deletion(cx: &mut gpui::TestAppContext) {
        cx.update(init);
        let (view, window_cx) = cx.add_window_view(|window, cx| {
            let input = ContextTextInput::new("Trial name", "alpha beta gamma".into(), cx);
            window.focus(&input.focus, cx);
            input
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.simulate_keystrokes("alt-backspace");
        assert_eq!(
            view.read_with(window_cx, |view, _| view.text().to_string()),
            "alpha beta "
        );
        window_cx.simulate_keystrokes("alt-backspace");
        assert_eq!(
            view.read_with(window_cx, |view, _| view.text().to_string()),
            "alpha "
        );
        view.update(window_cx, |view, cx| {
            view.set_text("alpha beta gamma", cx);
            view.select_range(6..6, cx);
        });
        window_cx.simulate_keystrokes("alt-delete");
        assert_eq!(
            view.read_with(window_cx, |view, _| view.text().to_string()),
            "alpha  gamma"
        );
        view.update(window_cx, |view, cx| {
            view.set_text("alpha beta", cx);
        });
        window_cx.simulate_keystrokes("cmd-backspace");
        assert_eq!(
            view.read_with(window_cx, |view, _| view.text().to_string()),
            ""
        );
    }

    #[gpui::test]
    async fn mounted_input_pastes_composes_and_blocks_frozen_mutation(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(init);
        let (view, window_cx) = cx.add_window_view(|window, cx| {
            let input = ContextTextInput::new("Skin sample", "".into(), cx);
            window.focus(&input.focus, cx);
            input
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.update(|_, app| {
            app.write_to_clipboard(ClipboardItem::new_string("試料 e\u{301} 👩🏽‍🔬".into()))
        });
        window_cx.simulate_keystrokes("cmd-v");
        assert_eq!(
            view.read_with(window_cx, |view, _| view.text().to_string()),
            "試料 e\u{301} 👩🏽‍🔬"
        );
        window_cx.simulate_keystrokes("backspace");
        assert_eq!(
            view.read_with(window_cx, |view, _| view.text().to_string()),
            "試料 e\u{301} "
        );
        window_cx.update(|window, app| {
            view.update(app, |input, cx| {
                input.replace_and_mark_text_in_range(None, "に🧪", Some(1..3), window, cx);
                assert_eq!(input.marked_text_range(window, cx), Some(6..9));
                input.replace_text_in_range(None, "日本", window, cx);
                input.set_read_only(true, cx);
            })
        });
        let frozen = view.read_with(window_cx, |view, _| view.text().to_string());
        window_cx.simulate_keystrokes("cmd-a cmd-v backspace");
        assert_eq!(
            view.read_with(window_cx, |view, _| view.text().to_string()),
            frozen
        );
    }
}
