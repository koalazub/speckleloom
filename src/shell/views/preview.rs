use crate::*;
use gpui::prelude::FluentBuilder;

#[cfg(test)]
std::thread_local! {
    static FAIL_NEXT_PREVIEW_IMAGE_DROP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) fn fail_next_preview_image_drop() {
    FAIL_NEXT_PREVIEW_IMAGE_DROP.with(|fail| fail.set(true));
}

fn drop_preview_image(
    window: &mut Window,
    image: std::sync::Arc<gpui::RenderImage>,
) -> gpui::Result<()> {
    #[cfg(test)]
    if FAIL_NEXT_PREVIEW_IMAGE_DROP.with(|fail| fail.replace(false)) {
        return Err(std::io::Error::other("preview image drop failure fixture").into());
    }
    window.drop_image(image)
}

pub(crate) fn schedule_preview_retirement(
    window: &mut Window,
    view_id: EntityId,
    textures: std::rc::Rc<std::cell::RefCell<preview_texture::PreviewTextureKeeper>>,
    errors: std::rc::Rc<std::cell::RefCell<PreviewRendererErrors>>,
) {
    let Some(retired) = textures.borrow_mut().schedule_retirement() else {
        return;
    };
    let callback_textures = std::rc::Rc::clone(&textures);
    let callback_errors = std::rc::Rc::clone(&errors);
    window.on_next_frame(move |window, cx| {
        let Some(image) = preview_texture::legacy_render_image(&retired) else {
            callback_textures
                .borrow_mut()
                .complete_retirement(&retired, true);
            callback_errors
                .borrow_mut()
                .set_release("preview frame image conversion failed".to_owned());
            cx.notify(view_id);
            schedule_preview_retirement(window, view_id, callback_textures, callback_errors);
            return;
        };
        let result = drop_preview_image(window, image);
        let dropped = result.is_ok();
        callback_textures
            .borrow_mut()
            .complete_retirement(&retired, dropped);
        match result {
            Ok(()) => {
                preview_texture::forget_legacy_render_image(&retired);
                let had_release = callback_errors.borrow().release_message().is_some();
                callback_errors.borrow_mut().clear_release();
                if had_release {
                    cx.notify(view_id);
                }
            }
            Err(error) => {
                callback_errors.borrow_mut().set_release(error.to_string());
                cx.notify(view_id);
                schedule_preview_retirement(window, view_id, callback_textures, callback_errors);
            }
        }
    });
}

impl CaptureWindow {
    pub(crate) fn render_preview_header(
        &self,
        preview_caption: String,
        active_centre_panes: CentrePaneList,
        centre_view_strip: Option<Stateful<Div>>,
        p: ui_design::Palette,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let header_row = div()
            .w_full()
            .min_w(rems(0.0))
            .flex()
            .items_start()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(card_title(centre_preview_title(
                        active_centre_panes.as_slice(),
                    )))
                    .when(!preview_caption.is_empty(), |column| {
                        column.child(
                            ui_design::single_line(preview_caption)
                                .text_size(rems(ui_design::CAPTION_TEXT_REM))
                                .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                                .text_color(rgb(p.secondary)),
                        )
                    }),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        design_controls::control_button_listener(
                            "centre-view-events",
                            "Events",
                            p,
                            if self.centre_view == CentreView::Events {
                                ui_design::ButtonTone::Primary
                            } else {
                                ui_design::ButtonTone::Secondary
                            },
                            cx.listener(|this, _, _, cx| {
                                this.set_centre_view(CentreView::Events);
                                cx.notify();
                            }),
                            true,
                        )
                        .aria_label("Show event preview")
                        .min_h(rems(ui_design::QUIET_CONTROL_MIN_HEIGHT_REM))
                        .on_drag(
                            CentrePaneDrag {
                                kind: CentrePaneKind::Events,
                            },
                            |_, _, _, cx| cx.new(|_| gpui::Empty),
                        ),
                    )
                    .child(
                        design_controls::control_button_listener(
                            "centre-view-split",
                            "Split",
                            p,
                            if self.centre_view == CentreView::Split {
                                ui_design::ButtonTone::Primary
                            } else {
                                ui_design::ButtonTone::Secondary
                            },
                            cx.listener(|this, _, _, cx| {
                                this.set_centre_view(CentreView::Split);
                                cx.notify();
                            }),
                            true,
                        )
                        .aria_label("Show split pane layout")
                        .min_h(rems(ui_design::QUIET_CONTROL_MIN_HEIGHT_REM)),
                    )
                    .child(
                        design_controls::control_button_listener(
                            "centre-view-piezo",
                            "Contact",
                            p,
                            if self.centre_view == CentreView::Piezo {
                                ui_design::ButtonTone::Primary
                            } else {
                                ui_design::ButtonTone::Secondary
                            },
                            cx.listener(|this, _, _, cx| {
                                this.set_centre_view(CentreView::Piezo);
                                cx.notify();
                            }),
                            true,
                        )
                        .aria_label("Show piezo contact timing graph full pane")
                        .min_h(rems(ui_design::QUIET_CONTROL_MIN_HEIGHT_REM))
                        .on_drag(
                            CentrePaneDrag {
                                kind: CentrePaneKind::Contact,
                            },
                            |_, _, _, cx| cx.new(|_| gpui::Empty),
                        ),
                    )
                    .child(
                        design_controls::control_button_listener(
                            "centre-view-needle",
                            "Needle",
                            p,
                            if self.centre_view == CentreView::Needle {
                                ui_design::ButtonTone::Primary
                            } else {
                                ui_design::ButtonTone::Secondary
                            },
                            cx.listener(|this, _, _, cx| {
                                this.set_centre_view(CentreView::Needle);
                                cx.notify();
                            }),
                            true,
                        )
                        .aria_label("Show animated shaker and LVDT bench view")
                        .min_h(rems(ui_design::QUIET_CONTROL_MIN_HEIGHT_REM))
                        .on_drag(
                            CentrePaneDrag {
                                kind: CentrePaneKind::Needle,
                            },
                            |_, _, _, cx| cx.new(|_| gpui::Empty),
                        ),
                    ),
            );
        div()
            .w_full()
            .min_w(rems(0.0))
            .flex()
            .flex_col()
            .gap_2()
            .child(header_row)
            .when_some(centre_view_strip, |title, strip| title.child(strip))
    }

    pub(crate) fn render_preview_footer(
        &self,
        s: &Snapshot,
        p: ui_design::Palette,
        cx: &mut Context<'_, Self>,
    ) -> Stateful<Div> {
        design_controls::pane("preview-footer", "Preview actions", p)
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .px_3()
            .py_2()
            .when(
                self.source_mode.session_source() != Source::Replay,
                |footer| {
                    footer.child(design_controls::control_button_listener(
                        "toggle-preview",
                        self.command_state.preview_label(),
                        p,
                        ui_design::ButtonTone::Secondary,
                        cx.listener(|this, _, _, cx| this.toggle_preview(cx)),
                        matches!(s.phase, Phase::Running)
                            && self.command_state.preview_action_available(),
                    ))
                },
            )
    }
}
