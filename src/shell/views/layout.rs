use crate::*;
use gpui::prelude::FluentBuilder;

pub(crate) struct CaptureBodyArgs {
    pub(crate) focus_mode: bool,
    pub(crate) layout: ui_design::ShellLayout,
    pub(crate) left_rail: Stateful<Div>,
    pub(crate) right_rail: Stateful<Div>,
    pub(crate) center: Stateful<Div>,
    pub(crate) palette: ui_design::Palette,
}

impl CaptureWindow {
    pub(crate) fn render_capture_body(
        &self,
        args: CaptureBodyArgs,
        cx: &mut Context<'_, Self>,
    ) -> Stateful<Div> {
        let CaptureBodyArgs {
            focus_mode,
            layout,
            left_rail,
            right_rail,
            center,
            palette: p,
        } = args;
        if focus_mode {
            div()
                .id("capture-body")
                .role(Role::Main)
                .aria_label("Event preview")
                .w_full()
                .flex_1()
                .min_h_0()
                .p_2()
                .child(center)
                .when_some(self.layout_observations.clone(), |body, observations| {
                    body.child(layout_marker("capture-body", observations))
                })
        } else if layout.rails {
            let mut row = div()
                .id("capture-body")
                .role(Role::Main)
                .aria_label("Capture workspace")
                .w_full()
                .flex_1()
                .min_h_0()
                .flex()
                .items_stretch()
                .overflow_hidden()
                .overflow_x_scroll()
                .gap(rems(0.0))
                .p(rems(ui_design::VIEWPORT_INSET_REM));
            if self.layout_state.is_collapsed(RailSide::Left) {
                row = row.child(collapsed_rail(
                    RailSide::Left,
                    p,
                    cx.listener(|this, _, _, cx| {
                        this.layout_state.toggle_collapsed(RailSide::Left, false);
                        cx.notify();
                    }),
                ));
            } else {
                row = row
                    .child(left_rail)
                    .child(split_handle(RailSide::Left, p, cx));
            }
            row = row.child(center);
            if self.layout_state.is_collapsed(RailSide::Right) {
                row = row.child(collapsed_rail(
                    RailSide::Right,
                    p,
                    cx.listener(|this, _, _, cx| {
                        this.layout_state.toggle_collapsed(RailSide::Right, false);
                        cx.notify();
                    }),
                ));
            } else {
                row = row
                    .child(split_handle(RailSide::Right, p, cx))
                    .child(right_rail);
            }
            row.when_some(self.layout_observations.clone(), |body, observations| {
                body.child(layout_marker("capture-body", observations))
            })
        } else {
            div()
                .id("capture-body")
                .role(Role::Main)
                .aria_label("Capture workspace")
                .w_full()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p(rems(ui_design::VIEWPORT_INSET_REM))
                .child(
                    div()
                        .id("capture-scroll")
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(rems(ui_design::RAIL_SECTION_GAP_REM))
                        .child(center)
                        .child(left_rail)
                        .child(right_rail)
                        .when_some(self.layout_observations.clone(), |scroll, observations| {
                            scroll.child(layout_marker("capture-scroll", observations))
                        }),
                )
                .when_some(self.layout_observations.clone(), |body, observations| {
                    body.child(layout_marker("capture-body", observations))
                })
        }
    }
}
