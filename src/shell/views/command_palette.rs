use crate::*;
use gpui::prelude::FluentBuilder;

impl CaptureWindow {
    pub(crate) fn command_palette_query_row(query: &str, p: ui_design::Palette) -> Stateful<Div> {
        let row = div()
            .id("command-palette-query")
            .debug_selector(|| "command-palette-query".to_owned())
            .role(Role::Label)
            .aria_label("Command palette search")
            .w_full()
            .min_w_0()
            .flex()
            .items_center()
            .gap_2()
            .px_4()
            .pt_3()
            .pb_2()
            .child(div().flex_none().text_color(rgb(p.secondary)).child("⌘K"));
        if query.is_empty() {
            row.child(
                div()
                    .id("command-palette-input")
                    .debug_selector(|| "command-palette-input".to_owned())
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .id("command-palette-placeholder")
                            .debug_selector(|| "command-palette-placeholder".to_owned())
                            .min_w_0()
                            .text_color(rgb(p.secondary))
                            .child("Search settings and actions"),
                    )
                    .child(
                        div()
                            .id("command-palette-caret")
                            .debug_selector(|| "command-palette-caret".to_owned())
                            .absolute()
                            .left_0()
                            .top_0()
                            .text_color(rgb(p.accent))
                            .child("▌"),
                    ),
            )
        } else {
            row.child(
                ui_design::single_line(query.to_owned())
                    .id("command-palette-text")
                    .debug_selector(|| "command-palette-text".to_owned()),
            )
            .child(
                div()
                    .id("command-palette-caret")
                    .debug_selector(|| "command-palette-caret".to_owned())
                    .flex_none()
                    .text_color(rgb(p.accent))
                    .child("▌"),
            )
        }
    }

    pub(crate) fn render_command_palette(
        &self,
        state: &command_palette::CommandPaletteState,
        palette_entries: &[command_palette::PaletteEntry],
        p: ui_design::Palette,
        cx: &Context<'_, Self>,
    ) -> Stateful<Div> {
        let rows: Vec<Stateful<Div>> = palette_entries
            .iter()
            .take(9)
            .enumerate()
            .map(|(index, entry)| {
                let selected = index == state.selected;
                let entry_title = entry.title;
                div()
                    .id(gpui::ElementId::Name(
                        format!("palette-entry-{index}").into(),
                    ))
                    .debug_selector(move || format!("palette-entry-{index}"))
                    .role(Role::Button)
                    .aria_label(entry_title.to_owned())
                    .aria_selected(selected)
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .cursor_pointer()
                    .when(selected, |row| {
                        row.bg(rgb(p.accent)).text_color(rgb(p.on_accent))
                    })
                    .when(!selected, |row| row.text_color(rgb(p.text)))
                    .child(
                        ui_design::single_line(entry_title.to_owned())
                            .font_weight(FontWeight::MEDIUM),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(rems(ui_design::CAPTION_TEXT_REM))
                            .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                            .text_color(rgb(if selected { p.on_accent } else { p.secondary }))
                            .child(entry.detail.clone()),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.activate_palette_entry_at(index, cx);
                        let focus_handle = this.focus_handle.clone();
                        window.focus(&focus_handle, cx);
                    }))
            })
            .collect();
        let pane = design_controls::pane("command-palette", "Command palette", p)
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(Self::command_palette_query_row(&state.query, p))
            .child(div().px_4().child(ui_design::hairline(p)))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_2()
                    .children(rows)
                    .when(palette_entries.is_empty(), |list| {
                        list.child(
                            div()
                                .px_3()
                                .py_2()
                                .text_size(rems(ui_design::CAPTION_TEXT_REM))
                                .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                                .text_color(rgb(p.secondary))
                                .child("No matching commands."),
                        )
                    }),
            )
            .child(div().px_4().pb_3().child(design_controls::helper_text(
                "Open with / or ⌘K. Use arrow keys, Enter and Esc.",
                p,
            )));
        div()
            .id("command-palette-backdrop")
            .debug_selector(|| "command-palette-backdrop".to_owned())
            .role(Role::Group)
            .aria_label("Command palette")
            .track_focus(&self.command_palette_focus)
            .absolute()
            .top_0()
            .right_0()
            .bottom_0()
            .left_0()
            .flex()
            .flex_col()
            .items_center()
            .p(rems(ui_design::VIEWPORT_INSET_REM))
            .bg(rgb(p.background).opacity(0.72))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.command_palette = None;
                let focus_handle = this.focus_handle.clone();
                window.focus(&focus_handle, cx);
                cx.notify();
            }))
            .child(
                div()
                    .w(rems(ui_design::COMMAND_PALETTE_WIDTH_REM))
                    .flex_none()
                    .child(pane),
            )
    }
}
