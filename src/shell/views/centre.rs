use crate::*;

impl CaptureWindow {
    pub(crate) fn render_centre_view_strip(
        &self,
        p: ui_design::Palette,
        cx: &mut Context<'_, Self>,
    ) -> Option<Stateful<Div>> {
        (self.centre_view == CentreView::Split).then(|| {
            let split_panes = CentrePaneList::from_split(&self.centre_panes);
            let split_slice = split_panes.as_slice();
            let mut strip = div()
                .id("centre-pane-view-strip")
                .debug_selector(|| "centre-pane-view-strip".to_owned())
                .role(Role::TabList)
                .aria_label("Split views")
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2();
            for kind in split_slice.iter().copied() {
                let tab = design_controls::view_tab(
                    kind.tab_debug_id(),
                    kind.label(),
                    kind.description(),
                    p,
                    true,
                    |_this, _cx| {},
                    &*cx,
                )
                .on_drag(CentrePaneDrag { kind }, |_, _, _, cx| {
                    cx.new(|_| gpui::Empty)
                });
                strip = strip.child(tab);
                strip = strip.child(design_controls::view_tab_remove_button(
                    kind.remove_debug_id(),
                    kind.remove_label(),
                    kind.remove_description(),
                    p,
                    move |this, cx| {
                        this.remove_centre_pane(kind);
                        cx.notify();
                    },
                    &*cx,
                ));
            }
            for kind in CentrePaneKind::ALL {
                if split_slice.contains(&kind) {
                    continue;
                }
                strip = strip.child(
                    design_controls::action_button(
                        design_controls::ActionButtonSpec {
                            id: kind.add_debug_id(),
                            label: kind.add_label(),
                            description: kind.add_description(),
                            emphasis: design_controls::ActionEmphasis::Secondary,
                        },
                        p,
                        move |this, cx| {
                            this.add_centre_pane(kind);
                            cx.notify();
                        },
                        &*cx,
                    )
                    .min_h(rems(ui_design::QUIET_CONTROL_MIN_HEIGHT_REM)),
                );
            }
            strip
        })
    }
}
