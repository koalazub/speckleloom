use super::clip::ClipExportMode;
use super::filter::{ReplayFilterField, ReplayFilterKind, ReplayFilterSpec};
use super::model::{MAX_FILTER_COUNT, PlaybackIntent, ReplayRate};
use super::panel_state::{PanelAction, PanelOverlay, ReplayAnalysisPanel, ReplayTimeUnit};
use super::panel_view::{
    PanelSectionPlan, ReplayPanelView, ReplaySectionLayout, filter_count_lines,
};
use super::timeline::RangeDragMode;
use crate::native_event_job;
use crate::ui_design::{self, CountUnit};
use gpui::prelude::*;
use gpui::{
    Context, CursorStyle, ElementId, FontWeight, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Render, Role, ScrollEvent,
    StatefulInteractiveElement, Window, canvas, div, relative, rems, rgb,
};
use std::time::Instant;

pub struct ReplayPanelSections {
    pub time_display: Option<gpui::AnyElement>,
    pub transport: gpui::AnyElement,
    pub selection: Option<gpui::AnyElement>,
    pub timeline: gpui::AnyElement,
    pub filters: gpui::AnyElement,
    pub export: gpui::AnyElement,
    pub rerun: gpui::AnyElement,
}

impl ReplayAnalysisPanel {
    pub fn render_sections(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
        layout: ReplaySectionLayout,
    ) -> ReplayPanelSections {
        let now = Instant::now();
        let viewport_height = f32::from(window.viewport_size().height);
        self.prepare_render(now, window, cx);
        let view = ReplayPanelView::new(self, layout, viewport_height, now);
        let palette = ui_design::Palette::for_appearance(window.appearance());
        let standalone = view.plan.standalone;
        let preview = view.plan.preview;
        let compact_workspace = view.plan.compact_workspace;
        let filter_drawer_open = view.plan.filter_drawer_visible;
        let rerun_unavailable = view.rerun_unavailable.clone();
        let rerun_short_reason = view.rerun_short_reason;
        let rerun_hint = view.rerun_hint.clone();
        let can_request = view.can_request;
        let snapshot = view.snapshot;
        let timeline = view.timeline;
        let draft_filters = view.draft_filters;
        let filter_validation = view.filter_validation.clone();
        let filter_has_validation = filter_validation.is_some();
        let filters_can_apply = view.filters_can_apply;
        let filters_dirty = view.filters_dirty;
        let filter_count = view.filter_count;
        for index in 0..filter_count.min(MAX_FILTER_COUNT) {
            if self.filter_row_focus[index].is_focused(window) {
                self.filter_scroll.scroll_to_item(index);
            }
        }
        let mut filter_rows = Vec::new();
        if let Some(filters) = draft_filters {
            for (index, filter) in filters.filters.iter().enumerate() {
                let kind = filter.kind();
                let selected = self.selected_filter == Some(index);
                let stage_counts = if filters_dirty {
                    None
                } else {
                    snapshot
                        .and_then(|snapshot| snapshot.filter_counts.as_ref())
                        .and_then(|counts| counts.stages.get(index))
                        .filter(|stage| stage.filter == kind)
                };
                let mut row = div()
                    .id(ElementId::Name(format!("replay-filter-row-{index}").into()))
                    .debug_selector(move || format!("replay-filter-row-{index}"))
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .p_1()
                    .flex_shrink_0()
                    .border(rems(ui_design::HAIRLINE_REM))
                    .border_color(rgb(if selected {
                        palette.accent
                    } else {
                        palette.border
                    }))
                    .rounded_md()
                    .bg(rgb(if selected {
                        palette.inset
                    } else {
                        palette.surface
                    }))
                    .child(
                        div()
                            .id(ElementId::Name(
                                format!("replay-filter-select-{index}").into(),
                            ))
                            .debug_selector(move || format!("replay-filter-select-{index}"))
                            .accessibility_id(format!("replay-filter-select-{index}"))
                            .track_focus(&self.filter_row_focus[index])
                            .tab_index(0)
                            .tab_stop(can_request)
                            .role(Role::Button)
                            .aria_label(format!(
                                "{} · {}, {} — edit parameters, filter {} of {filter_count}",
                                index + 1,
                                kind.label(),
                                filter.summary(),
                                index + 1
                            ))
                            .aria_selected(selected)
                            .aria_description(if selected {
                                "Selected. Its parameters are shown beside the chain."
                            } else {
                                "Select to edit its parameters."
                            })
                            .focus_visible(|style| style.border_color(rgb(palette.accent)))
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .px_1()
                            .py(rems(ui_design::REPLAY_ROW_VERTICAL_PADDING_REM))
                            .rounded_sm()
                            .when(can_request, |button| {
                                button
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgb(palette.inset)))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.activate(PanelAction::SelectFilter(index), cx);
                                    }))
                                    .on_key_down(cx.listener(
                                        move |this, event: &KeyDownEvent, _, cx| {
                                            if !event.is_held
                                                && matches!(
                                                    event.keystroke.key.as_str(),
                                                    "enter" | "space"
                                                )
                                            {
                                                this.activate(PanelAction::SelectFilter(index), cx);
                                                cx.stop_propagation();
                                            }
                                        },
                                    ))
                            })
                            .child(div().font_weight(FontWeight::SEMIBOLD).child(format!(
                                "{} · {}",
                                index + 1,
                                kind.label()
                            )))
                            .child(
                                div()
                                    .font_family(ui_design::METRIC_FONT_FAMILY)
                                    .text_size(rems(ui_design::METRIC_FONT_SIZE_REM))
                                    .text_color(rgb(palette.secondary))
                                    .child(filter.summary()),
                            )
                            .when_some(stage_counts, |button, counts| {
                                button.child(
                                    div()
                                        .font_family(ui_design::METRIC_FONT_FAMILY)
                                        .text_size(rems(ui_design::METRIC_FONT_SIZE_REM))
                                        .text_color(rgb(palette.secondary))
                                        .child(format!(
                                            "Applied · kept {} · rejected {}",
                                            ui_design::format_count(
                                                Some(counts.retained_count),
                                                CountUnit::None
                                            ),
                                            ui_design::format_count(
                                                Some(counts.rejected_count),
                                                CountUnit::None
                                            )
                                        )),
                                )
                            }),
                    )
                    .child(compact_button(
                        format!("replay-filter-disable-{index}"),
                        "Turn Off",
                        format!("Turn off {}, filter {}", kind.label(), index + 1),
                        can_request,
                        false,
                        PanelAction::DisableFilter(index),
                        palette,
                        cx,
                    ))
                    .child(compact_button(
                        format!("replay-filter-move-up-{index}"),
                        "Up",
                        format!("Move up {}, filter {}", kind.label(), index + 1),
                        can_request && index > 0,
                        false,
                        PanelAction::MoveFilterUp(index),
                        palette,
                        cx,
                    ))
                    .child(compact_button(
                        format!("replay-filter-move-down-{index}"),
                        "Down",
                        format!("Move down {}, filter {}", kind.label(), index + 1),
                        can_request && index + 1 < filters.filters.len(),
                        false,
                        PanelAction::MoveFilterDown(index),
                        palette,
                        cx,
                    ))
                    .child(compact_button(
                        format!("replay-filter-remove-{index}"),
                        "Remove",
                        format!("Remove {} from the draft chain", kind.label()),
                        can_request,
                        false,
                        PanelAction::RemoveFilter(index),
                        palette,
                        cx,
                    ));
                if filters_dirty {
                    row = row.aria_description(
                        "Draft filter. Counts appear after this chain is applied.",
                    );
                }
                filter_rows.push(row);
            }
        }

        let mut disabled_rows = Vec::new();
        for (index, disabled) in self.disabled_filters.iter().enumerate() {
            let kind = disabled.spec.kind();
            let still_applied = snapshot.is_some_and(|snapshot| {
                snapshot
                    .filters
                    .filters
                    .iter()
                    .any(|filter| filter.kind() == kind)
            });
            disabled_rows.push(
                div()
                    .id(ElementId::Name(
                        format!("replay-filter-disabled-row-{index}").into(),
                    ))
                    .debug_selector(move || format!("replay-filter-disabled-row-{index}"))
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .p_1()
                    .flex_shrink_0()
                    .border(rems(ui_design::HAIRLINE_REM))
                    .border_color(rgb(palette.border))
                    .rounded_md()
                    .bg(rgb(palette.surface))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .px_1()
                            .py(rems(ui_design::REPLAY_ROW_VERTICAL_PADDING_REM))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(palette.secondary))
                                    .child(format!("Off · {}", kind.label())),
                            )
                            .child(
                                div()
                                    .font_family(ui_design::METRIC_FONT_FAMILY)
                                    .text_size(rems(ui_design::METRIC_FONT_SIZE_REM))
                                    .text_color(rgb(palette.secondary))
                                    .child(format!(
                                        "{} · {}",
                                        disabled.spec.summary(),
                                        if still_applied {
                                            "removed on Apply"
                                        } else {
                                            "not applied"
                                        }
                                    )),
                            ),
                    )
                    .child(compact_button(
                        format!("replay-filter-enable-{index}"),
                        "Turn On",
                        format!("Turn on {} in the draft chain", kind.label()),
                        can_request && filter_count < MAX_FILTER_COUNT,
                        false,
                        PanelAction::EnableFilter(index),
                        palette,
                        cx,
                    ))
                    .child(compact_button(
                        format!("replay-filter-forget-{index}"),
                        "Remove",
                        format!("Remove the turned-off {} filter", kind.label()),
                        can_request,
                        false,
                        PanelAction::RemoveDisabledFilter(index),
                        palette,
                        cx,
                    )),
            );
        }

        let filter_editor = view.selected_filter_index.and_then(|index| {
            let filters = draft_filters?;
            let filter = filters.filters.get(index)?;
            let kind = filter.kind();
            let mut editor = div()
                .id("replay-filter-editor")
                .debug_selector(|| "replay-filter-editor".to_owned())
                .role(Role::Group)
                .aria_label("Selected filter parameters")
                .flex_1()
                .min_w(rems(0.0))
                .min_h(rems(0.0))
                .flex()
                .flex_col()
                .gap_1()
                .p_1()
                .border(rems(ui_design::HAIRLINE_REM))
                .border_color(rgb(palette.border))
                .rounded_md()
                .bg(rgb(palette.surface))
                .track_focus(&self.edit_focus)
                .tab_stop(false)
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if !this.edit_focus.is_focused(window)
                        && !this
                            .filter_field_focus
                            .iter()
                            .any(|handle| handle.is_focused(window))
                    {
                        return;
                    }
                    if let Some(field) = this.editing_filter() {
                        this.filter_field_key(field, event, window, cx);
                    }
                }))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("Editing · {}", kind.label())),
                        )
                        .child(compact_button(
                            "replay-filter-editor-close",
                            "Close",
                            "Close the filter editor".into(),
                            true,
                            false,
                            PanelAction::CloseFilterEditor,
                            palette,
                            cx,
                        )),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_end()
                        .gap_1()
                        .children(
                            super::filter::filter_parameters(kind)
                                .iter()
                                .copied()
                                .map(|parameter| {
                                    let field = ReplayFilterField { index, parameter };
                                    let current = field.value(filters).unwrap_or_default();
                                    let editing = self.editing_filter() == Some(field);
                                    let displayed = if editing {
                                        self.filter_edit_buffer()
                                            .unwrap_or_default()
                                            .to_owned()
                                    } else {
                                        current.clone()
                                    };
                                    let field_id = format!(
                                        "replay-filter-parameter-{index}-{}",
                                        parameter.key()
                                    );
                                    let debug_id = field_id.clone();
                                    let edit_click = field;
                                    div()
                                        .id(ElementId::Name(field_id.clone().into()))
                                        .debug_selector(move || debug_id.clone())
                                        .accessibility_id(field_id)
                                        .track_focus(
                                            &self.filter_field_focus[parameter.index()],
                                        )
                                        .tab_index(0)
                                        .tab_stop(can_request)
                                        .role(if editing { Role::TextInput } else { Role::Button })
                                        .aria_label(format!("{}: {current}", parameter.label()))
                                        .aria_value(displayed.clone())
                                        .aria_description(if editing {
                                            "Type digits. Press Return to keep this draft value or Escape to cancel."
                                        } else {
                                            "Press Return or click to edit this draft parameter. Apply filters sends the typed configuration."
                                        })
                                        .focus_visible(|style| {
                                            style.border_color(rgb(palette.accent))
                                        })
                                        .min_w_0()
                                        .flex_1()
                                        .px_2()
                                        .py_1()
                                        .border(rems(ui_design::HAIRLINE_REM))
                                        .border_color(rgb(if editing {
                                            palette.accent
                                        } else {
                                            palette.border
                                        }))
                                        .rounded_md()
                                        .bg(rgb(palette.inset))
                                        .child(
                                            div()
                                                .w_full()
                                                .flex()
                                                .items_center()
                                                .gap_1()
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .text_color(rgb(palette.secondary))
                                                        .child(parameter.label()),
                                                )
                                                .child(div().child(displayed)),
                                        )
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.begin_filter_edit(edit_click, window, cx)
                                        }))
                                        .on_key_down(cx.listener(
                                            move |this, event: &KeyDownEvent, window, cx| {
                                                if this.editing_filter() != Some(edit_click)
                                                    && event.keystroke.key.as_str() == "enter"
                                                {
                                                    this.begin_filter_edit(
                                                        edit_click, window, cx,
                                                    );
                                                    cx.stop_propagation();
                                                }
                                            },
                                        ))
                                }),
                        ),
                );
            if let ReplayFilterSpec::Polarity(polarity) = filter {
                editor = editor.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .gap_1()
                        .child(
                            compact_button(
                                format!("replay-filter-{index}-include-on"),
                                if polarity.include_on {
                                    "Exclude ON"
                                } else {
                                    "Include ON"
                                },
                                if polarity.include_on {
                                    "Exclude ON from this draft filter".into()
                                } else {
                                    "Include ON in this draft filter".into()
                                },
                                can_request,
                                polarity.include_on,
                                PanelAction::TogglePolarityOn(index),
                                palette,
                                cx,
                            )
                            .aria_description(
                                "ON polarity. Edits affect the draft only.",
                            ),
                        )
                        .child(
                            compact_button(
                                format!("replay-filter-{index}-include-off"),
                                if polarity.include_off {
                                    "Exclude OFF"
                                } else {
                                    "Include OFF"
                                },
                                if polarity.include_off {
                                    "Exclude OFF from this draft filter".into()
                                } else {
                                    "Include OFF in this draft filter".into()
                                },
                                can_request,
                                polarity.include_off,
                                PanelAction::TogglePolarityOff(index),
                                palette,
                                cx,
                            )
                            .aria_description(
                                "OFF polarity. Edits affect the draft only.",
                            ),
                        ),
                );
            }
            Some(editor)
        });

        let cursor_us = view.cursor.cursor_us;
        let cursor_marker = view.cursor.cursor_marker;
        let selection_marker = view.cursor.selection_marker;
        let timeline_available = timeline.is_some();
        let current_time_label = view.current_time_label();
        let duration_label = view.duration_label();
        let cursor_label = view.cursor_label();
        let track_geometry = self.track_geometry.clone();
        let track_bounds = self.track_bounds.clone();
        let activity_bars = timeline.map_or_else(Vec::new, |timeline| {
            let bin_count = timeline.activity_on.len();
            if bin_count == 0 || bin_count != timeline.activity_off.len() {
                return Vec::new();
            }
            let maximum = timeline
                .activity_on
                .iter()
                .chain(timeline.activity_off.iter())
                .copied()
                .max()
                .unwrap_or(0);
            if maximum == 0 {
                return Vec::new();
            }
            let maximum_height_rem = f64::from(ui_design::REPLAY_ACTIVITY_BAR_MAX_HEIGHT_REM);
            let center_rem = ui_design::REPLAY_ACTIVITY_BAR_CENTER_REM;
            let scale = |value: u32| {
                (f64::from(value).ln_1p() / f64::from(maximum).ln_1p() * maximum_height_rem) as f32
            };
            let width = 1.0 / bin_count as f32;
            let mut bars = Vec::with_capacity(bin_count * 2);
            for index in 0..bin_count {
                let left = index as f32 * width;
                let on_height = scale(timeline.activity_on[index]);
                let off_height = scale(timeline.activity_off[index]);
                if on_height > 0.0 {
                    bars.push(
                        div()
                            .absolute()
                            .left(relative(left))
                            .w(relative(width))
                            .top(rems(center_rem - on_height))
                            .h(rems(on_height))
                            .bg(rgb(palette.event_on)),
                    );
                }
                if off_height > 0.0 {
                    bars.push(
                        div()
                            .absolute()
                            .left(relative(left))
                            .w(relative(width))
                            .top(rems(center_rem))
                            .h(rems(off_height))
                            .bg(rgb(palette.event_off)),
                    );
                }
            }
            bars
        });
        let scrubber = div()
            .id("replay-timeline-scrubber")
            .accessibility_id("replay-timeline-scrubber")
            .debug_selector(|| "replay-timeline-scrubber".to_owned())
            .track_focus(&self.focus_handle)
            .tab_index(0)
            .tab_stop(can_request && timeline_available)
            .role(Role::Slider)
            .aria_label("Replay scrubber")
            .aria_value(cursor_label)
            .aria_description(format!(
                "Drag or scroll to seek. {}",
                self.playback_shortcuts.describe()
            ))
            .when_some(timeline, |bar, timeline| {
                let bounds = timeline.sensor_time_range;
                let relative_cursor = bounds.elapsed_us(cursor_us.unwrap_or(timeline.cursor_us));
                bar.aria_numeric_value(relative_cursor as f64)
                    .aria_min_numeric_value(0.0)
                    .aria_max_numeric_value(bounds.span_us() as f64)
            })
            .focus_visible(|style| style.border_color(rgb(palette.accent)))
            .relative()
            .w_full()
            .h(rems(0.75))
            .flex_shrink_0()
            .cursor_pointer()
            .overflow_hidden()
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(rems(0.3125))
                    .h(rems(ui_design::CONTROL_BORDER_REM))
                    .bg(rgb(palette.border)),
            )
            .when_some(cursor_marker, |bar, x| {
                bar.child(
                    div()
                        .absolute()
                        .left(relative(x))
                        .ml(rems(-0.125))
                        .top_0()
                        .w(rems(0.25))
                        .h_full()
                        .rounded_sm()
                        .bg(rgb(palette.text)),
                )
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    if this.controller.begin_scrub().is_ok() {
                        this.scroll_seek.clear();
                        let result = this.scrub_at_x(event.position.x.into(), cx);
                        this.message = result.err().map(|error| error.to_string());
                        cx.notify();
                    }
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Left)
                    && this.controller.scrub_in_progress()
                {
                    if let Err(error) = this.scrub_at_x(event.position.x.into(), cx) {
                        this.message = Some(error.to_string());
                    }
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, window, cx| {
                    this.finish_scrub(event.position.x.into(), window, cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, window, cx| {
                    this.finish_scrub(event.position.x.into(), window, cx);
                }),
            )
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                if this.scrub_by_scroll(event, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_key_down(cx.listener(|this, event, _, cx| this.timeline_key(event, cx)));

        let track = div()
            .id("replay-timeline-track")
            .accessibility_id("replay-timeline-track")
            .debug_selector(|| "replay-timeline-track".to_owned())
            .role(Role::Group)
            .aria_label("Playback range")
            .aria_description(
                "ON orange above, OFF cyan below. Drag to select a playback range; drag an edge to adjust it or the middle to move it.",
            )
            .relative()
            .w_full()
            .h(rems(ui_design::TIMELINE_TRACK_HEIGHT_REM))
            .flex_shrink_0()
            .cursor_crosshair()
            .overflow_hidden()
            .child(
                canvas(
                    move |bounds, _, _| {
                        track_geometry.set(super::timeline::TimelineTrackGeometry {
                            left: bounds.origin.x.into(),
                            width: bounds.size.width.into(),
                        });
                        track_bounds.set(Some([
                            bounds.origin.x.into(),
                            bounds.origin.y.into(),
                            bounds.size.width.into(),
                            bounds.size.height.into(),
                        ]));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top_0()
                    .h_full()
                    .bg(rgb(palette.inset)),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(rems(1.0625))
                    .h(rems(ui_design::HAIRLINE_REM))
                    .bg(rgb(palette.border)),
            )
            .children(activity_bars)
            .when_some(selection_marker, |track, (start, end)| {
                track
                    .child(
                        div()
                            .absolute()
                            .left(relative(start))
                            .top_0()
                            .w(relative((end - start).max(0.0)))
                            .h_full()
                            .bg(rgb(palette.accent).opacity(0.16))
                            .cursor(CursorStyle::ResizeLeftRight)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.begin_range_drag(
                                        event.position.x.into(),
                                        RangeDragMode::Move,
                                        cx,
                                    );
                                }),
                            ),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(relative(start))
                            .ml(rems(-0.21875))
                            .top_0()
                            .w(rems(0.4375))
                            .h_full()
                            .rounded_sm()
                            .bg(rgb(palette.accent))
                            .cursor(CursorStyle::ResizeLeftRight)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.begin_range_drag(
                                        event.position.x.into(),
                                        RangeDragMode::MoveIn,
                                        cx,
                                    );
                                }),
                            ),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(relative(end))
                            .ml(rems(-0.21875))
                            .top_0()
                            .w(rems(0.4375))
                            .h_full()
                            .rounded_sm()
                            .bg(rgb(palette.accent))
                            .cursor(CursorStyle::ResizeLeftRight)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.begin_range_drag(
                                        event.position.x.into(),
                                        RangeDragMode::MoveOut,
                                        cx,
                                    );
                                }),
                            ),
                    )
                    .when(self.range_drag.is_none(), |track| {
                        track.child(
                            div()
                                .id("replay-range-clear")
                                .debug_selector(|| "replay-range-clear".to_owned())
                                .role(Role::Button)
                                .aria_label("Clear playback range")
                                .absolute()
                                .left(relative((start + end) / 2.0))
                                .ml(rems(-0.4375))
                                .top(rems(ui_design::HAIRLINE_REM))
                                .w(rems(0.875))
                                .h(rems(0.875))
                                .rounded_full()
                                .bg(rgb(palette.accent))
                                .text_color(rgb(palette.on_accent))
                                .text_size(rems(ui_design::REPLAY_RANGE_CLEAR_TEXT_REM))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .child("×")
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.activate(PanelAction::ClearRange, cx);
                                    }),
                                ),
                        )
                    })
            })
            .on_mouse_down(MouseButton::Left, cx.listener(|this, event: &MouseDownEvent, _, cx| {
                this.begin_range_drag(event.position.x.into(), RangeDragMode::New, cx);
            }))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Left) {
                    this.update_range_drag(event.position.x.into(), cx);
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _, cx| {
                this.finish_range_drag(cx);
            }))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _, cx| {
                this.finish_range_drag(cx);
            }));

        let current = snapshot;
        let applied_counts = current.and_then(|snapshot| snapshot.filter_counts.as_ref());
        let (counts_total, count_stages) = applied_counts.map_or_else(
            || (None, Vec::new()),
            |counts_value| {
                let (total, stages) = filter_count_lines(counts_value);
                (Some(total), stages)
            },
        );
        let counts_empty = view.counts_empty.clone();
        let applied_filters_label = view.applied_filters_label.clone();
        let draft_label = view.draft_label.clone();
        let bypass_label = view.bypass_label;
        let apply_reason = view.apply_reason.clone();
        let selected_range = view.selected_range;
        let export_enabled = view.export_enabled;
        let native_job_active = view.native_job_active;
        let native_job_enabled = view.native_job_enabled;
        let native_job_status = view.native_job_status.clone();
        let native_job_is_export = view.native_job_is_export;
        let rerun_error = view.rerun_error.clone();
        let (rerun_coverage_label, rerun_sampling_label, rerun_counts_label) = {
            let (coverage, sampling, counts) = &view.rerun_coverage;
            (*coverage, *sampling, counts.clone())
        };
        let rerun_coverage = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .child(detail_row("Coverage", rerun_coverage_label, palette))
            .child(detail_row("Sampling", rerun_sampling_label, palette))
            .child(detail_row("Counts", rerun_counts_label, palette));
        let rerun_details = view.rerun_details.clone();
        let export_pending = view.export_pending;
        let export_cancel_requested = view.export_cancel_requested;
        let export_progress_row = view.export_progress.map(|progress| {
            let mut row = div()
                .id("replay-export-progress")
                .role(Role::Status)
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .gap_2()
                .text_color(rgb(palette.secondary))
                .child(format!(
                    "Clip export · input {} / {} · selected {} / {} · {} decoded · {} payload",
                    ui_design::format_count(Some(progress.input_events), CountUnit::Events),
                    ui_design::format_count(Some(progress.input_triggers), CountUnit::Triggers),
                    ui_design::format_count(Some(progress.selected_events), CountUnit::Events),
                    ui_design::format_count(Some(progress.selected_triggers), CountUnit::Triggers),
                    ui_design::format_binary_bytes(Some(progress.decoded_sensor_bytes)),
                    ui_design::format_binary_bytes(Some(progress.output_payload_bytes))
                ));
            if export_pending {
                row = row.child(action_button(
                    "replay-export-cancel",
                    if export_cancel_requested {
                        "Cancelling…"
                    } else {
                        "Cancel Export"
                    },
                    self.controller.can_cancel_export(),
                    false,
                    PanelAction::CancelExport,
                    palette,
                    cx,
                ));
            }
            row
        });
        let export_mode_hint = view.export_mode_hint;
        let filter_kinds = [
            (
                ReplayFilterKind::TemporalRange,
                "Add Temporal Range",
                "Adds a sensor-time range to the draft.",
            ),
            (
                ReplayFilterKind::SpatialRoi,
                "Add Spatial ROI",
                "Adds a pixel rectangle to the draft.",
            ),
            (
                ReplayFilterKind::Polarity,
                "Add Polarity",
                "Adds ON and OFF selection to the draft.",
            ),
            (
                ReplayFilterKind::PerPixelRefractory,
                "Add Per-Pixel Refractory",
                "Adds a per-pixel refractory interval to the draft.",
            ),
            (
                ReplayFilterKind::SpatiotemporalNeighbor,
                "Add Spatiotemporal Neighbor",
                "Adds a neighbor time window and radius to the draft.",
            ),
        ];
        let filter_controls = filter_kinds
            .into_iter()
            .map(|(kind, label, description)| {
                let in_chain = !self.filter_kind_available(kind);
                let parked = self
                    .disabled_filters
                    .iter()
                    .any(|disabled| disabled.spec.kind() == kind);
                let enabled = can_request && !in_chain && self.has_filter_room();
                let hint = if in_chain {
                    "Already in the draft chain."
                } else if !self.has_filter_room() {
                    "The chain has five filters. Turn one off first."
                } else if parked {
                    "Turns this filter back on in the draft chain."
                } else {
                    description
                };
                action_button(
                    kind.add_element_id(),
                    label,
                    enabled,
                    false,
                    PanelAction::AddFilter(kind),
                    palette,
                    cx,
                )
                .aria_description(hint)
            })
            .collect::<Vec<_>>();
        let export_modes = vec![
            action_button(
                "replay-export-mode-original",
                "Original events",
                can_request,
                self.export_mode == ClipExportMode::OriginalEvents,
                PanelAction::SelectExportMode(ClipExportMode::OriginalEvents),
                palette,
                cx,
            )
            .aria_description("Exports the selected range as recorded."),
            action_button(
                "replay-export-mode-derived",
                "Filtered derived",
                can_request,
                self.export_mode == ClipExportMode::FilteredDerived,
                PanelAction::SelectExportMode(ClipExportMode::FilteredDerived),
                palette,
                cx,
            )
            .aria_description("Exports the selected range after the applied filters."),
        ];
        let timeline_summary = view.timeline_summary.clone();
        let cursor_summary = view.cursor_summary.clone();
        let applied_cursor_value = view.applied_cursor_value.clone();
        let range_summary = view.range_summary.clone();
        let in_point_summary = view.in_point_summary.clone();
        let out_point_summary = view.out_point_summary.clone();
        let applied_filters_summary = view.applied_filters_summary.clone();
        let scrub_latency = view.scrub_latency.clone();
        let clip_selection_value = view.clip_selection_value.clone();
        let technical_details = div()
            .id("replay-technical-details")
            .debug_selector(|| "replay-technical-details".to_owned())
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .text_size(rems(ui_design::METRIC_FONT_SIZE_REM))
            .child(detail_row("Sensor time range", timeline_summary, palette))
            .child(detail_row(
                "Applied filters",
                applied_filters_summary,
                palette,
            ))
            .child(detail_row("Cursor", cursor_summary, palette))
            .child(detail_row("Clip selection", clip_selection_value, palette))
            .child(detail_row(
                "Applied position",
                applied_cursor_value,
                palette,
            ))
            .when_some(scrub_latency, |details, latency| {
                details.child(detail_row("Seek-to-paint latency", latency, palette))
            })
            .child(detail_row("In point", in_point_summary, palette))
            .child(detail_row("Out point", out_point_summary, palette));
        let export_destination = view.export_destination.clone();
        let status = view.status_text.clone();
        let rerun_link_reason = view.rerun_link_reason;
        let rerun_link_enabled = view.rerun_link_enabled;
        let filter_drawer_toggle_label = view.filter_drawer_toggle_label.clone();
        let compact_rerun_label = rerun_short_reason.map_or_else(
            || "Open in Rerun".to_owned(),
            |reason| format!("Open in Rerun · {reason}"),
        );
        let compact_rerun_description = view.compact_rerun_description.clone();
        let filter_drawer_accessible = format!(
            "{filter_drawer_toggle_label}. Show or hide the filter chain and Apply Filters."
        );
        let compact_analysis_bar = div()
            .id("replay-compact-actions")
            .debug_selector(|| "replay-compact-actions".to_owned())
            .role(Role::Group)
            .aria_label("Replay actions")
            .w_full()
            .min_w_0()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(compact_button(
                "replay-native-analysis",
                compact_rerun_label.clone(),
                format!("{compact_rerun_label}. {compact_rerun_description}"),
                native_job_enabled,
                false,
                PanelAction::AnalyzeNativeReplay,
                palette,
                cx,
            ))
            .when(selected_range.is_some(), |bar| {
                bar.child(compact_button(
                    "replay-native-selected-observation",
                    "Open Selection",
                    "Open selection in Rerun for the selected interval".into(),
                    native_job_enabled,
                    false,
                    PanelAction::InspectSelectedReplay,
                    palette,
                    cx,
                ))
            })
            .when(self.rerun_link.enabled() || rerun_link_enabled, |bar| {
                bar.child(compact_button(
                    "replay-rerun-link",
                    if self.rerun_link.enabled() {
                        "Unlink Playback"
                    } else {
                        "Link Playback"
                    },
                    "Follow the replay cursor in Rerun".into(),
                    rerun_link_enabled,
                    self.rerun_link.enabled(),
                    PanelAction::ToggleRerunLink,
                    palette,
                    cx,
                ))
            })
            .child(compact_button(
                "replay-filter-drawer-toggle",
                filter_drawer_toggle_label,
                filter_drawer_accessible,
                true,
                filter_drawer_open,
                PanelAction::ToggleFilterDrawer,
                palette,
                cx,
            ))
            .child(compact_button(
                "replay-secondary-tools-toggle",
                "Export and Details",
                "Shows clip export, event arrays and technical details.".into(),
                true,
                self.secondary_tools.is_open(),
                PanelAction::ToggleSecondaryTools,
                palette,
                cx,
            ));
        let rerun_actions = div()
            .id("replay-native-event-tools")
            .debug_selector(|| "replay-native-event-tools".to_owned())
            .aria_description(
                rerun_hint
                    .clone()
                    .unwrap_or_else(|| "Open, link or inspect the recording in Rerun.".into()),
            )
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .border(rems(ui_design::HAIRLINE_REM))
            .border_color(rgb(palette.border))
            .rounded_md()
            .bg(rgb(palette.surface))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("replay-native-event-heading")
                            .role(Role::Heading)
                            .aria_level(3)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Rerun inspection"),
                    )
                    .child(
                        div()
                            .id("replay-rerun-clock-status")
                            .debug_selector(|| "replay-rerun-clock-status".to_owned())
                            .role(Role::Status)
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .text_color(rgb(if rerun_error.is_some() {
                                palette.danger
                            } else {
                                palette.secondary
                            }))
                            .child(self.rerun_status_label())
                            .when_some(rerun_unavailable.as_deref(), |status, reason| {
                                status.child(
                                    div()
                                        .id("replay-rerun-unavailable")
                                        .debug_selector(|| "replay-rerun-unavailable".to_owned())
                                        .aria_label("Open in Rerun unavailable")
                                        .child(format!(
                                            "· {}",
                                            rerun_short_reason.unwrap_or(reason)
                                        )),
                                )
                            }),
                    )
                    .child(
                        action_button(
                            "replay-native-analysis",
                            "Open in Rerun",
                            native_job_enabled,
                            false,
                            PanelAction::AnalyzeNativeReplay,
                            palette,
                            cx,
                        )
                        .aria_description(
                            rerun_unavailable
                                .as_deref()
                                .unwrap_or("Opens the selected MCAP in the packaged Rerun viewer."),
                        ),
                    )
                    .child(
                        action_button(
                            "replay-native-selected-observation",
                            "Open Selection",
                            native_job_enabled && selected_range.is_some(),
                            false,
                            PanelAction::InspectSelectedReplay,
                            palette,
                            cx,
                        )
                        .aria_description(if selected_range.is_some() {
                            "Opens the selected sensor-time interval with exact event rows."
                        } else {
                            "Set an in and out point first."
                        }),
                    )
                    .child(
                        action_button(
                            "replay-rerun-link",
                            if self.rerun_link.enabled() {
                                "Unlink Playback"
                            } else {
                                "Link Playback"
                            },
                            rerun_link_enabled,
                            self.rerun_link.enabled(),
                            PanelAction::ToggleRerunLink,
                            palette,
                            cx,
                        )
                        .aria_description(
                            rerun_link_reason
                                .unwrap_or("Follows the replay cursor in the open Rerun viewer."),
                        ),
                    )
                    .child(
                        action_button(
                            "replay-rerun-details-toggle",
                            if self.overlay_is(PanelOverlay::RerunDetails) {
                                "Hide Details"
                            } else {
                                "Show Details"
                            },
                            true,
                            self.overlay_is(PanelOverlay::RerunDetails),
                            PanelAction::ToggleRerunDetails,
                            palette,
                            cx,
                        )
                        .aria_expanded(self.overlay_is(PanelOverlay::RerunDetails)),
                    )
                    .when(native_job_active && !native_job_is_export, |row| {
                        row.child(action_button(
                            "replay-native-cancel",
                            if matches!(
                                &self.native_event_job_snapshot.status,
                                native_event_job::NativeEventJobStatus::CancelRequested
                            ) {
                                "Cancelling…"
                            } else {
                                "Cancel Rerun"
                            },
                            !matches!(
                                &self.native_event_job_snapshot.status,
                                native_event_job::NativeEventJobStatus::CancelRequested
                            ),
                            false,
                            PanelAction::CancelNativeJob,
                            palette,
                            cx,
                        ))
                    }),
            )
            .when_some(rerun_error, |actions, message| {
                actions.child(
                    div()
                        .id("replay-native-job-status")
                        .debug_selector(|| "replay-native-job-status".to_owned())
                        .role(Role::Status)
                        .aria_label("Rerun error")
                        .w_full()
                        .min_w_0()
                        .text_color(rgb(palette.danger))
                        .child(message),
                )
            })
            .when(self.overlay_is(PanelOverlay::RerunDetails), |actions| {
                actions.child(
                    div()
                        .id("replay-rerun-details")
                        .debug_selector(|| "replay-rerun-details".to_owned())
                        .w_full()
                        .min_w_0()
                        .max_h(rems(8.))
                        .overflow_y_scroll()
                        .font_family(ui_design::METRIC_FONT_FAMILY)
                        .text_size(rems(ui_design::METRIC_FONT_SIZE_REM))
                        .line_height(rems(ui_design::REPLAY_DETAILS_LINE_HEIGHT_REM))
                        .text_color(rgb(palette.secondary))
                        .child(rerun_details)
                        .when(
                            !self.native_event_job_snapshot.diagnostics.is_empty(),
                            |details| {
                                details.child(self.native_event_job_snapshot.diagnostics.clone())
                            },
                        ),
                )
            });

        let event_arrays_export = div()
            .id("replay-native-array-export")
            .debug_selector(|| "replay-native-array-export".to_owned())
            .w_full()
            .min_w_0()
            .border_t(rems(ui_design::HAIRLINE_REM))
            .border_color(rgb(palette.border))
            .pt_2()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Event arrays"),
                    )
                    .child(action_button(
                        "replay-native-export",
                        "Export Arrays",
                        self.native_export_enabled(),
                        false,
                        PanelAction::ExportNativeReplay,
                        palette,
                        cx,
                    ))
                    .when(native_job_active && native_job_is_export, |row| {
                        row.child(action_button(
                            "replay-native-cancel",
                            "Cancel Export",
                            !matches!(
                                &self.native_event_job_snapshot.status,
                                native_event_job::NativeEventJobStatus::CancelRequested
                            ),
                            false,
                            PanelAction::CancelNativeJob,
                            palette,
                            cx,
                        ))
                    }),
            )
            .when(native_job_is_export, |exports| {
                exports
                    .child(
                        div()
                            .id("replay-native-export-status")
                            .role(Role::Status)
                            .w_full()
                            .min_w_0()
                            .text_color(rgb(
                                if matches!(
                                    &self.native_event_job_snapshot.status,
                                    native_event_job::NativeEventJobStatus::Failed { .. }
                                ) {
                                    palette.danger
                                } else {
                                    palette.secondary
                                },
                            ))
                            .child(native_job_status),
                    )
                    .when_some(
                        self.native_event_job_snapshot.destination.as_ref(),
                        |exports, path| {
                            exports
                                .child(div().w_full().min_w_0().child(path.display().to_string()))
                        },
                    )
            });

        let time_unit_menu = action_button(
            "replay-time-unit-menu",
            format!("{} ▾", self.time_unit.label()),
            true,
            self.overlay_is(PanelOverlay::TimeUnitMenu),
            PanelAction::ToggleTimeUnitMenu,
            palette,
            cx,
        )
        .aria_label(format!(
            "Time display unit, {}",
            self.time_unit.accessible_label()
        ))
        .aria_description("Open the time display unit choices")
        .aria_expanded(self.overlay_is(PanelOverlay::TimeUnitMenu))
        .min_h(rems(ui_design::QUIET_CONTROL_MIN_HEIGHT_REM))
        .py(rems(0.0));
        let time_unit_controls = div()
            .id("replay-time-unit-controls")
            .aria_label("Replay time display units")
            .flex()
            .flex_shrink_0()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(time_unit_menu)
            .when(self.overlay_is(PanelOverlay::TimeUnitMenu), |controls| {
                controls.child(
                    div()
                        .id("replay-time-units")
                        .aria_label("Replay time display unit choices")
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1()
                        .children(ReplayTimeUnit::ALL.into_iter().enumerate().map(
                            |(index, unit)| {
                                action_button(
                                    unit.element_id(),
                                    unit.label(),
                                    true,
                                    self.time_unit == unit,
                                    PanelAction::SelectTimeUnit(unit),
                                    palette,
                                    cx,
                                )
                                .track_focus(&self.time_unit_focus[index])
                                .aria_label(unit.accessible_label())
                                .aria_description(if self.time_unit == unit {
                                    "Selected"
                                } else {
                                    "Not selected"
                                })
                                .min_h(rems(ui_design::QUIET_CONTROL_MIN_HEIGHT_REM))
                                .py(rems(0.0))
                            },
                        )),
                )
            });

        let selected_rate = view.selected_rate;
        let selected_rate_label = ReplayRate::ALL
            .iter()
            .find(|rate| (selected_rate - rate.value()).abs() <= f64::EPSILON)
            .map_or_else(
                || format!("{selected_rate}x"),
                |rate| rate.label().to_owned(),
            );
        let speed_button = action_button(
            "replay-speed-menu",
            speed_menu_label(&selected_rate_label),
            can_request && timeline_available,
            self.overlay_is(PanelOverlay::SpeedMenu),
            PanelAction::ToggleSpeedMenu,
            palette,
            cx,
        )
        .aria_label(format!("Playback speed, {selected_rate_label}"))
        .aria_description("Open playback speed choices")
        .min_h(rems(ui_design::CONTROL_MIN_HEIGHT_REM))
        .w(rems(4.5))
        .px_2()
        .py_2();
        let speed_choices = div()
            .id("replay-speed-choices")
            .aria_label("Playback speed choices")
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .children(ReplayRate::ALL.into_iter().map(|rate| {
                let selected = (selected_rate - rate.value()).abs() <= f64::EPSILON;
                action_button(
                    rate.element_id(),
                    rate.label(),
                    can_request && timeline_available,
                    selected,
                    PanelAction::SelectRate(rate),
                    palette,
                    cx,
                )
                .aria_label(rate.accessible_label())
                .aria_description(if selected {
                    "Selected playback speed"
                } else {
                    "Select playback speed"
                })
                .min_h(rems(ui_design::QUIET_CONTROL_MIN_HEIGHT_REM))
                .px_1()
                .py(rems(0.0))
            }));

        let counts_block = div()
            .id("replay-filter-counts")
            .debug_selector(|| "replay-filter-counts".to_owned())
            .role(Role::Status)
            .aria_label("Applied filter counts")
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .text_color(rgb(palette.secondary))
            .child(counts_total.unwrap_or_else(|| counts_empty.clone()))
            .children(count_stages.into_iter().map(|line| {
                div()
                    .font_family(ui_design::METRIC_FONT_FAMILY)
                    .text_size(rems(ui_design::METRIC_FONT_SIZE_REM))
                    .child(line)
            }));
        let editor_slot = filter_editor.unwrap_or_else(|| {
            div()
                .id("replay-filter-editor-hint")
                .flex_1()
                .min_w(rems(0.0))
        });
        let filter_section = div()
            .id("replay-filter-rail")
            .debug_selector(|| "replay-filter-rail".to_owned())
            .role(Role::Group)
            .aria_label("Analysis filters")
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .border(rems(ui_design::HAIRLINE_REM))
            .border_color(rgb(palette.border))
            .rounded_md()
            .bg(rgb(palette.inset))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("replay-filter-heading")
                            .role(Role::Heading)
                            .aria_level(3)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Filters"),
                    )
                    .child(
                        compact_button(
                            "replay-filter-add-toggle",
                            "Add",
                            "Add a filter to the draft.".into(),
                            can_request && draft_filters.is_some(),
                            self.overlay_is(PanelOverlay::FilterChoices),
                            PanelAction::ToggleFilterChoices,
                            palette,
                            cx,
                        )
                        .aria_expanded(self.overlay_is(PanelOverlay::FilterChoices)),
                    )
                    .when(standalone && !compact_workspace, |header| {
                        header.child(compact_button(
                            "replay-filter-drawer-hide",
                            "Hide",
                            "Hide the filter chain".into(),
                            true,
                            false,
                            PanelAction::ToggleFilterDrawer,
                            palette,
                            cx,
                        ))
                    }),
            )
            .child(
                div()
                    .id("replay-filter-state")
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .child(
                        div()
                            .text_color(rgb(palette.secondary))
                            .child(applied_filters_label),
                    )
                    .child(
                        div()
                            .text_color(rgb(if filters_dirty {
                                palette.accent
                            } else {
                                palette.secondary
                            }))
                            .child(draft_label),
                    )
                    .when_some(bypass_label, |state, label| {
                        state.child(div().text_color(rgb(palette.warning)).child(label))
                    }),
            )
            .when(self.overlay_is(PanelOverlay::FilterChoices), |section| {
                section.child(
                    div()
                        .id("replay-filter-choices")
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .gap_1()
                        .children(filter_controls),
                )
            })
            .child(
                div()
                    .id("replay-filter-action-bar")
                    .debug_selector(|| "replay-filter-action-bar".to_owned())
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        action_button(
                            "replay-filter-apply",
                            "Apply Filters",
                            filters_can_apply,
                            true,
                            PanelAction::ApplyFilters,
                            palette,
                            cx,
                        )
                        .w_full(),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .gap_1()
                            .child(
                                action_button(
                                    "replay-filter-reset",
                                    "Reset",
                                    can_request,
                                    false,
                                    PanelAction::ResetFilters,
                                    palette,
                                    cx,
                                )
                                .flex_1(),
                            )
                            .child(
                                action_button(
                                    "replay-filter-bypass",
                                    if current.is_some_and(|snapshot| snapshot.filters_bypassed) {
                                        "Resume"
                                    } else {
                                        "Bypass"
                                    },
                                    can_request && current.is_some(),
                                    current.is_some_and(|snapshot| snapshot.filters_bypassed),
                                    PanelAction::ToggleBypass,
                                    palette,
                                    cx,
                                )
                                .flex_1(),
                            ),
                    )
                    .when(!apply_reason.is_empty(), |bar| {
                        bar.child(
                            div()
                                .id("replay-filter-apply-reason")
                                .role(Role::Status)
                                .aria_label("Filter apply status")
                                .w_full()
                                .min_w(rems(0.0))
                                .text_color(rgb(if filter_has_validation {
                                    palette.danger
                                } else {
                                    palette.secondary
                                }))
                                .child(apply_reason),
                        )
                    }),
            )
            .child(counts_block)
            .when_some(filter_validation, |section, error| {
                section.child(
                    div()
                        .id("replay-filter-validation")
                        .role(Role::Alert)
                        .w_full()
                        .min_w_0()
                        .text_color(rgb(palette.danger))
                        .child(format!("Filter validation · {error}")),
                )
            })
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_wrap()
                    .items_start()
                    .gap_1()
                    .when(!standalone, |row| row.flex_col().items_stretch())
                    .child(
                        div()
                            .id("replay-filter-chain")
                            .debug_selector(|| "replay-filter-chain".to_owned())
                            .role(Role::Group)
                            .aria_label("Filter chain, ordered draft and turned-off filters")
                            .flex_1()
                            .min_w(rems(0.0))
                            .max_h(rems(ui_design::FILTER_CHAIN_MAX_HEIGHT_REM))
                            .overflow_y_scroll()
                            .track_scroll(&self.filter_scroll)
                            .flex()
                            .flex_col()
                            .gap_1()
                            .children(filter_rows)
                            .children(disabled_rows),
                    )
                    .child(editor_slot),
            );

        let secondary_tools = div()
            .id("replay-secondary-tools")
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .when(standalone && !compact_workspace, |tools| {
                tools.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(
                            action_button(
                                "replay-secondary-tools-toggle",
                                if self.secondary_tools.is_open() {
                                    "Hide Export and Details"
                                } else {
                                    "Export and Details"
                                },
                                true,
                                self.secondary_tools.is_open(),
                                PanelAction::ToggleSecondaryTools,
                                palette,
                                cx,
                            )
                            .aria_description(
                                "Clip export, event arrays, Rerun coverage and technical replay details.",
                            )
                            .aria_expanded(self.secondary_tools.is_open()),
                        ),
                )
            })
            .when(view.plan.secondary_tools_visible, |tools| {
                tools.child(
                    div()
                        .id("replay-secondary-tools-content")
                        .debug_selector(|| "replay-secondary-tools-content".to_owned())
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .p_2()
                        .border(rems(ui_design::HAIRLINE_REM))
                        .border_color(rgb(palette.border))
                        .rounded_md()
                        .bg(rgb(palette.surface))
                        .child(
                            div()
                                .id("replay-export-heading")
                                .role(Role::Heading)
                                .aria_level(3)
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Export selected clip"),
                        )
                        .child(detail_row(
                            "Destination",
                            export_destination,
                            palette,
                        ))
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .children(export_modes),
                        )
                        .child(action_button(
                            "replay-export-clip",
                            "Export Clip",
                            export_enabled,
                            true,
                            PanelAction::ExportClip,
                            palette,
                            cx,
                        ))
                        .when_some(export_progress_row, |tools, row| tools.child(row))
                        .when(
                            export_pending && view.export_progress.is_none(),
                            |tools| {
                                tools.child(
                                    div()
                                        .id("replay-export-preparing")
                                        .role(Role::Status)
                                        .text_color(rgb(palette.secondary))
                                        .child("Preparing clip export…"),
                                )
                            },
                        )
                        .when_some(export_mode_hint, |tools, message| {
                            tools.child(
                                div()
                                    .id("replay-export-mode-hint")
                                    .w_full()
                                    .min_w_0()
                                    .text_color(rgb(palette.secondary))
                                    .child(message),
                            )
                        })
                        .child(event_arrays_export)
                        .child(
                            div()
                                .id("replay-technical-heading")
                                .role(Role::Heading)
                                .aria_level(3)
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Technical details"),
                        )
                        .child(
                            div()
                                .id("replay-rerun-coverage")
                                .w_full()
                                .min_w_0()
                                .text_color(rgb(palette.secondary))
                                .child(rerun_coverage),
                        )
                        .child(technical_details),
                )
            });

        let time_edit_error = self
            .time_edit_session()
            .and_then(|session| session.error.clone());
        let time_edit_input = self
            .time_edit_session()
            .map(|session| session.input.clone());
        let time_editable = self.controller.can_interact() && timeline_available;
        let current_time_control = if let Some(input) = time_edit_input {
            div()
                .id("replay-time-edit")
                .debug_selector(|| "replay-time-edit".to_owned())
                .w(rems(10.5))
                .flex_shrink_0()
                .child(input)
        } else {
            let focus = self.time_display_focus.clone();
            let accessible_label =
                format!("Current replay time {current_time_label}. Edit the timecode to seek.");
            div()
                .id("replay-current-time")
                .debug_selector(|| "replay-current-time".to_owned())
                .accessibility_id("replay-current-time")
                .track_focus(&focus)
                .tab_index(0)
                .tab_stop(time_editable)
                .role(Role::Button)
                .aria_label(accessible_label)
                .aria_description(
                    "Click or press Enter to edit. Use 00:01.250 or 12.5. Return seeks; Escape cancels.",
                )
                .aria_keyshortcuts("Enter")
                .focus_visible(|style| style.border_color(rgb(palette.accent)))
                .w(rems(10.5))
                .min_h(rems(ui_design::QUIET_CONTROL_MIN_HEIGHT_REM))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_between()
                .gap_1()
                .px_1()
                .border(rems(ui_design::HAIRLINE_REM))
                .border_color(rgb(if time_editable {
                    palette.border
                } else {
                    palette.disabled
                }))
                .rounded_sm()
                .bg(rgb(palette.inset))
                .text_color(rgb(if time_editable {
                    palette.text
                } else {
                    palette.disabled_text
                }))
                .when(time_editable, |control| {
                    control
                        .cursor_pointer()
                        .hover(|style| style.border_color(rgb(palette.accent)))
                })
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .child(current_time_label),
                )
                .child(div().text_color(rgb(palette.secondary)).child("✎"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.begin_time_edit(window, cx);
                }))
                .on_key_down(cx.listener(
                    |this, event: &KeyDownEvent, window, cx| {
                        if event.keystroke.key.as_str() == "enter" && !event.is_held {
                            this.begin_time_edit(window, cx);
                            cx.stop_propagation();
                        }
                    },
                ))
        };
        let duration_display = div()
            .id("replay-duration")
            .debug_selector(|| "replay-duration".to_owned())
            .aria_label(format!("Replay duration {duration_label}"))
            .min_w(rems(0.0))
            .flex_shrink_0()
            .text_color(rgb(palette.secondary))
            .child(duration_label);
        let time_values = div()
            .min_w(rems(0.0))
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(current_time_control)
            .child(div().text_color(rgb(palette.secondary)).child("/"))
            .child(duration_display)
            .child(time_unit_controls);
        let time_edit_error_display = time_edit_error.map(|error| {
            div()
                .id("replay-time-edit-error")
                .debug_selector(|| "replay-time-edit-error".to_owned())
                .role(Role::Alert)
                .aria_label("Replay timecode error")
                .w_full()
                .min_w_0()
                .text_color(rgb(palette.danger))
                .child(error)
        });
        let time_range_block = if preview {
            div()
                .id("replay-time-range")
                .aria_label("Replay position and source duration")
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .min_w(rems(0.0))
                .flex_shrink_1()
                .font_family(ui_design::METRIC_FONT_FAMILY)
                .text_size(rems(ui_design::METRIC_FONT_SIZE_REM))
                .line_height(rems(ui_design::REPLAY_TIME_LINE_HEIGHT_REM))
                .font_weight(FontWeight::MEDIUM)
                .child(time_values)
                .when_some(time_edit_error_display, |block, error| block.child(error))
        } else {
            div()
                .id("replay-time-range")
                .aria_label("Replay position and source duration")
                .w(rems(16.25))
                .when(compact_workspace, |block| block.w(rems(14.25)))
                .min_h(rems(3.0))
                .flex()
                .flex_col()
                .flex_shrink_0()
                .font_family(ui_design::METRIC_FONT_FAMILY)
                .text_size(rems(ui_design::METRIC_FONT_SIZE_REM))
                .line_height(rems(ui_design::REPLAY_TIME_LINE_HEIGHT_REM))
                .font_weight(FontWeight::MEDIUM)
                .child(time_values)
                .when_some(time_edit_error_display, |block, error| block.child(error))
        };
        let step_back = action_button(
            "replay-step-back",
            STEP_BACK_LABEL,
            can_request
                && timeline
                    .and_then(|timeline| timeline.previous_step_target_us)
                    .is_some(),
            false,
            PanelAction::StepBackward,
            palette,
            cx,
        );
        let playback_intent = view.playback_intent();
        let playback_label = playback_intent.unwrap_or(PlaybackIntent::Play);
        let play_pause = action_button(
            "replay-play-pause",
            playback_label.text(),
            can_request && timeline_available,
            true,
            PanelAction::TogglePlayback,
            palette,
            cx,
        )
        .w(rems(ui_design::REPLAY_PLAY_CONTROL_WIDTH_REM))
        .justify_center();
        let step_forward = action_button(
            "replay-step-forward",
            STEP_FORWARD_LABEL,
            can_request
                && timeline
                    .and_then(|timeline| timeline.next_step_target_us)
                    .is_some(),
            false,
            PanelAction::StepForward,
            palette,
            cx,
        );
        let range_controls = div()
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(
                div()
                    .id("replay-selected-range")
                    .flex_1()
                    .min_w(rems(0.0))
                    .font_family(ui_design::METRIC_FONT_FAMILY)
                    .text_size(rems(ui_design::METRIC_FONT_SIZE_REM))
                    .text_color(rgb(palette.secondary))
                    .child(range_summary),
            );
        let transport_status = Some(
            div()
                .id("replay-transport-status")
                .debug_selector(|| "replay-status".to_owned())
                .role(Role::Status)
                .aria_label("Replay status")
                .w_full()
                .min_w_0()
                .h(rems(1.8))
                .when(compact_workspace, |status| status.h(rems(1.5)))
                .flex_shrink_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .line_height(rems(ui_design::REPLAY_TIME_LINE_HEIGHT_REM))
                .text_color(rgb(if self.controller.can_interact() {
                    palette.secondary
                } else {
                    palette.danger
                }))
                .child(status),
        );
        let transport_buttons = div()
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_center()
            .gap_2()
            .child(step_back)
            .child(play_pause)
            .child(speed_button)
            .child(step_forward);
        let mut transport = div()
            .id("replay-transport-section")
            .debug_selector(|| "replay-transport-section".to_owned())
            .role(Role::Group)
            .aria_label("Replay transport")
            .w_full()
            .min_w_0()
            .text_color(rgb(palette.text))
            .flex()
            .flex_col()
            .gap_1();
        let time_display = if preview {
            transport = transport.child(transport_buttons);
            Some(time_range_block.into_any_element())
        } else {
            transport = transport.child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(time_range_block)
                    .child(transport_buttons),
            );
            None
        };
        let mut transport = transport
            .when(self.overlay_is(PanelOverlay::SpeedMenu), |section| {
                section.child(speed_choices)
            })
            .when(view.plan.show_compact_actions, |section| {
                section.child(compact_analysis_bar)
            });
        let selection = if preview {
            transport =
                transport.when_some(transport_status, |section, status| section.child(status));
            Some(range_controls.into_any_element())
        } else {
            transport = transport
                .child(range_controls)
                .when_some(transport_status, |section, status| section.child(status));
            None
        };
        let transport = transport;
        let timeline_section = div()
            .id("replay-timeline-section")
            .debug_selector(|| "replay-timeline-section".to_owned())
            .role(Role::Group)
            .aria_label("Replay timeline")
            .w_full()
            .min_w_0()
            .text_color(rgb(palette.text))
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(scrubber)
                    .child(track),
            );
        ReplayPanelSections {
            time_display,
            transport: transport.into_any_element(),
            selection,
            timeline: timeline_section.into_any_element(),
            filters: filter_section.into_any_element(),
            export: div()
                .id("replay-export-section")
                .debug_selector(|| "replay-export-section".to_owned())
                .w_full()
                .min_w_0()
                .text_color(rgb(palette.text))
                .child(secondary_tools)
                .into_any_element(),
            rerun: rerun_actions.into_any_element(),
        }
    }
}

impl Render for ReplayAnalysisPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let viewport_height = f32::from(window.viewport_size().height);
        let palette = ui_design::Palette::for_appearance(window.appearance());
        let sections = self.render_sections(window, cx, ReplaySectionLayout::Standalone);
        let plan = PanelSectionPlan::new(
            ReplaySectionLayout::Standalone,
            viewport_height,
            self.filter_drawer,
            self.secondary_tools,
        );
        div()
            .id("replay-analysis-panel")
            .debug_selector(|| "replay-analysis-panel".to_owned())
            .aria_label("Replay timeline, filters and Rerun actions")
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .border(rems(ui_design::HAIRLINE_REM))
            .border_color(rgb(palette.border))
            .rounded_lg()
            .bg(rgb(palette.surface))
            .text_color(rgb(palette.text))
            .when(plan.compact_workspace, |panel| {
                panel
                    .gap(rems(ui_design::REPLAY_COMPACT_GAP_REM))
                    .p(rems(ui_design::REPLAY_COMPACT_PADDING_REM))
            })
            .child(sections.transport)
            .child(sections.timeline)
            .when(plan.show_filter_toggle, |panel| {
                panel.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(compact_button(
                            "replay-filter-drawer-toggle",
                            "Filters",
                            "Show the filter chain and Apply Filters.".into(),
                            true,
                            false,
                            PanelAction::ToggleFilterDrawer,
                            palette,
                            cx,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w(rems(12.5))
                                .text_color(rgb(palette.secondary))
                                .child("Filters hidden. Reopen to edit or apply."),
                        ),
                )
            })
            .when(plan.filter_drawer_visible, |panel| {
                panel.child(sections.filters)
            })
            .when(plan.show_rerun_actions, |panel| panel.child(sections.rerun))
            .child(sections.export)
    }
}

impl Drop for ReplayAnalysisPanel {
    fn drop(&mut self) {
        let _ = self.native_event_job.cancel();
    }
}

fn speed_menu_label(rate_label: &str) -> String {
    format!("{rate_label} ▾")
}

const STEP_BACK_LABEL: &str = "⏮ Back";
const STEP_FORWARD_LABEL: &str = "Forward ⏭";

fn action_button(
    id: impl Into<String>,
    label: impl Into<String>,
    enabled: bool,
    selected: bool,
    action: PanelAction,
    palette: ui_design::Palette,
    cx: &mut Context<'_, ReplayAnalysisPanel>,
) -> gpui::Stateful<gpui::Div> {
    let label = label.into();
    let id = id.into();
    let accessibility_id = id.clone();
    let debug_id = id.clone();
    let stable_min_width = match action {
        PanelAction::TogglePlayback => Some(ui_design::REPLAY_PLAY_CONTROL_WIDTH_REM),
        PanelAction::StepBackward => Some(ui_design::REPLAY_STEP_BACK_WIDTH_REM),
        PanelAction::StepForward => Some(ui_design::REPLAY_STEP_FORWARD_WIDTH_REM),
        PanelAction::ToggleSpeedMenu => Some(ui_design::REPLAY_SPEED_MENU_WIDTH_REM),
        PanelAction::ToggleTimeUnitMenu => Some(ui_design::REPLAY_TIME_UNIT_MENU_WIDTH_REM),
        PanelAction::SelectTimeUnit(ReplayTimeUnit::Clock) => {
            Some(ui_design::REPLAY_TIME_UNIT_CLOCK_WIDTH_REM)
        }
        PanelAction::SelectTimeUnit(_) => Some(ui_design::REPLAY_TIME_UNIT_WIDTH_REM),
        PanelAction::SelectRate(_) => Some(ui_design::REPLAY_RATE_WIDTH_REM),
        _ => None,
    };
    let background = if !enabled {
        palette.disabled
    } else if selected {
        palette.accent
    } else {
        palette.surface
    };
    let foreground = if !enabled {
        palette.disabled_text
    } else if selected {
        palette.on_accent
    } else {
        palette.text
    };
    div()
        .id(ElementId::Name(id.into()))
        .debug_selector(move || debug_id.clone())
        .accessibility_id(accessibility_id)
        .tab_index(0)
        .tab_stop(enabled)
        .role(Role::Button)
        .aria_label(label.clone())
        .aria_keyshortcuts("Enter, Space")
        .focus_visible(|style| {
            style.border_color(rgb(if selected {
                palette.on_accent
            } else {
                palette.accent
            }))
        })
        .min_h(rems(ui_design::CONTROL_MIN_HEIGHT_REM))
        .when_some(stable_min_width, |button, width| {
            button.min_w(rems(width)).flex_shrink_0()
        })
        .flex()
        .items_center()
        .justify_center()
        .px_3()
        .py_2()
        .rounded_md()
        .border(rems(ui_design::CONTROL_BORDER_REM))
        .border_color(rgb(if selected && enabled {
            palette.accent
        } else {
            palette.control_border
        }))
        .bg(rgb(background))
        .text_color(rgb(foreground))
        .font_weight(FontWeight::MEDIUM)
        .when(enabled, |button| {
            button
                .cursor_pointer()
                .hover(|style| style.border_color(rgb(palette.accent)))
        })
        .child(label)
        .on_click(cx.listener(move |this, _, _, cx| {
            if enabled {
                this.activate(action, cx);
            }
        }))
        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
            if enabled
                && !event.is_held
                && matches!(event.keystroke.key.as_str(), "enter" | "space")
            {
                this.activate(action, cx);
                cx.stop_propagation();
            }
        }))
}

#[allow(clippy::too_many_arguments)]
fn compact_button(
    id: impl Into<String>,
    label: impl Into<String>,
    accessible_name: String,
    enabled: bool,
    selected: bool,
    action: PanelAction,
    palette: ui_design::Palette,
    cx: &mut Context<'_, ReplayAnalysisPanel>,
) -> gpui::Stateful<gpui::Div> {
    let label = label.into();
    let id = id.into();
    let accessibility_id = id.clone();
    let debug_id = id.clone();
    div()
        .id(ElementId::Name(id.into()))
        .debug_selector(move || debug_id.clone())
        .accessibility_id(accessibility_id)
        .tab_index(0)
        .tab_stop(enabled)
        .role(Role::Button)
        .aria_label(accessible_name)
        .aria_keyshortcuts("Enter, Space")
        .focus_visible(|style| style.border_color(rgb(palette.accent)))
        .min_h(rems(ui_design::QUIET_CONTROL_MIN_HEIGHT_REM))
        .min_w(rems(0.0))
        .flex()
        .items_center()
        .justify_center()
        .px_2()
        .py_1()
        .rounded_sm()
        .border(rems(ui_design::HAIRLINE_REM))
        .border_color(rgb(if selected && enabled {
            palette.accent
        } else {
            palette.control_border
        }))
        .bg(rgb(if !enabled {
            palette.disabled
        } else if selected {
            palette.accent
        } else {
            palette.surface
        }))
        .text_color(rgb(if !enabled {
            palette.disabled_text
        } else if selected {
            palette.on_accent
        } else {
            palette.text
        }))
        .when(enabled, |button| {
            button
                .cursor_pointer()
                .hover(|style| style.border_color(rgb(palette.accent)))
        })
        .child(label)
        .on_click(cx.listener(move |this, _, _, cx| {
            if enabled {
                this.activate(action, cx);
            }
        }))
        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
            if enabled
                && !event.is_held
                && matches!(event.keystroke.key.as_str(), "enter" | "space")
            {
                this.activate(action, cx);
                cx.stop_propagation();
            }
        }))
}

fn detail_row(
    label: &'static str,
    value: impl IntoElement,
    palette: ui_design::Palette,
) -> gpui::Div {
    div()
        .w_full()
        .min_w_0()
        .flex()
        .items_start()
        .gap_3()
        .child(
            div()
                .flex_none()
                .w(rems(7.0))
                .text_color(rgb(palette.secondary))
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .font_family(ui_design::METRIC_FONT_FAMILY)
                .text_color(rgb(palette.text))
                .child(value),
        )
}
