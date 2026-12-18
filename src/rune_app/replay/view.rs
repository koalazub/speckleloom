use rune::{
    Cx, Drag, El, Key, KeyEvent, MagnifyEvent, TextStyle, Tx, WheelEvent, col, el, row, text,
    text_input,
};

use crate::replay_analysis::{
    ClipExportMode, ReplayFilterField, ReplayFilterKind, ReplayFilterSpec, ReplayRate,
};
use crate::rune_app::replay::{
    COMPACT_VIEWPORT_HEIGHT, MAX_ACTIVITY_BINS, PanelOverlay, ReplayPanelAction, ReplayState,
    filter_add_element_id, filter_field_value, filter_kind_label, filter_parameter_key,
    filter_parameter_label, filter_parameters_for_kind, filter_spec_summary, rate_element_id,
};
use crate::rune_app::state::AppState;
use crate::rune_ui::Palette;

fn palette() -> Palette {
    Palette::for_dark(true)
}

fn button_node(
    key: impl Into<String>,
    label: &str,
    enabled: bool,
    active: bool,
    palette: Palette,
) -> El {
    let width = ((label.chars().count() as f32) * 7.5 + 22.0).clamp(48.0, 260.0);
    let border = if active {
        Palette::color(palette.accent)
    } else {
        Palette::color(palette.border)
    };
    let node = el()
        .key(key.into())
        .role("button")
        .label(label.to_owned())
        .checked(active)
        .size(width, 26.0)
        .px(6.0)
        .py(2.0)
        .center()
        .fill(Palette::color(palette.inset))
        .border(1.0, border)
        .radius(6.0)
        .child(text(label.to_owned()));
    if enabled {
        node.focusable(true)
    } else {
        node.disabled(true)
    }
}

fn action_button(
    key: impl Into<String>,
    label: &str,
    enabled: bool,
    active: bool,
    action: ReplayPanelAction,
    palette: Palette,
) -> El {
    let node = button_node(key, label, enabled, active, palette);
    if enabled {
        node.on_press(move |app: &mut AppState, _tx: &mut Tx| {
            app.replay.activate(action.clone());
        })
    } else {
        node
    }
}

fn press_button(
    key: impl Into<String>,
    label: &str,
    enabled: bool,
    active: bool,
    palette: Palette,
    press: impl Fn(&mut AppState, &mut Tx) + 'static,
) -> El {
    let node = button_node(key, label, enabled, active, palette);
    if enabled { node.on_press(press) } else { node }
}

fn status_text(key: impl Into<String>, label: &str, content: String, palette: Palette) -> El {
    el().key(key.into())
        .role("status")
        .label(label.to_owned())
        .w_full()
        .px(4.0)
        .py(2.0)
        .child(text(content).color(Palette::color(palette.secondary)))
}

fn detail_text(key: impl Into<String>, label: &str, content: String, palette: Palette) -> El {
    el().key(key.into())
        .role("text")
        .label(label.to_owned())
        .w_full()
        .px(2.0)
        .child(text(content).color(Palette::color(palette.secondary)))
}

fn rate_choices(app: &AppState, palette: Palette, can_request: bool) -> El {
    let rate = app
        .replay
        .snapshot()
        .map_or(crate::replay_analysis::DEFAULT_PLAYBACK_RATE, |snapshot| {
            snapshot.timeline.rate
        });
    row()
        .key("replay-speed-choices")
        .role("group")
        .label("Playback speed choices")
        .gap(4.0)
        .children(ReplayRate::ALL.into_iter().map(|candidate| {
            let selected = (rate - candidate.value()).abs() <= f64::EPSILON;
            action_button(
                rate_element_id(candidate),
                candidate.label(),
                can_request,
                selected,
                ReplayPanelAction::SelectRate(candidate),
                palette,
            )
        }))
}

fn time_unit_choices(app: &AppState, palette: Palette) -> El {
    row()
        .key("replay-time-units")
        .role("group")
        .label("Replay time display unit choices")
        .gap(4.0)
        .children(
            crate::rune_app::replay::ReplayTimeUnit::ALL
                .into_iter()
                .map(|unit| {
                    action_button(
                        unit.element_id(),
                        unit.label(),
                        true,
                        app.replay.time_unit == unit,
                        ReplayPanelAction::SelectTimeUnit(unit),
                        palette,
                    )
                }),
        )
}

fn time_controls(app: &AppState, palette: Palette) -> El {
    let time_label = app.replay.time_display_label();
    let duration_label = app.replay.duration_label();
    let time_control = if app.replay.editing_timecode() {
        col()
            .key("replay-time-edit")
            .role("group")
            .label("Replay timecode")
            .gap(2.0)
            .child(
                text_input(&app.replay.timecode_edit, TextStyle::new(14.0, 400.0))
                    .key("replay-timecode-input")
                    .label("Replay timecode")
                    .size(190.0, 26.0)
                    .single_line()
                    .on_edit(|app: &mut AppState| &mut app.replay.timecode_edit)
                    .on_submit(|app: &mut AppState, _tx: &mut Tx| {
                        app.replay.submit_time_edit();
                    })
                    .on_input_key(
                        |app: &mut AppState, event: &KeyEvent, _tx: &mut Tx| -> bool {
                            if event.key == Key::Escape {
                                app.replay.cancel_time_edit();
                                true
                            } else {
                                false
                            }
                        },
                    ),
            )
            .children(app.replay.time_edit_error().map(|error| {
                el().key("replay-time-edit-error")
                    .role("alert")
                    .label("Replay timecode error")
                    .w_full()
                    .child(text(error.to_owned()).color(Palette::color(palette.danger)))
            }))
    } else {
        press_button(
            "replay-current-time",
            &time_label,
            app.replay.can_interact() && app.replay.snapshot().is_some(),
            false,
            palette,
            |app: &mut AppState, _tx: &mut Tx| {
                app.replay.begin_time_edit();
            },
        )
        .label(format!("Replay timecode {time_label}"))
    };
    let time_unit_button = action_button(
        "replay-time-unit-menu",
        &format!("{} ▾", app.replay.time_unit.label()),
        true,
        app.replay.overlay == PanelOverlay::TimeUnitMenu,
        ReplayPanelAction::ToggleTimeUnitMenu,
        palette,
    );
    let units = if app.replay.overlay == PanelOverlay::TimeUnitMenu {
        time_unit_choices(app, palette)
    } else {
        row().gap(0.0)
    };
    row()
        .key("replay-time-range")
        .role("group")
        .label("Replay position and source duration")
        .gap(6.0)
        .child(time_control)
        .child(
            el().key("replay-duration")
                .role("text")
                .label(format!("Replay duration {duration_label}"))
                .px(4.0)
                .child(text(duration_label).color(Palette::color(palette.secondary))),
        )
        .child(time_unit_button)
        .child(units)
}

fn transport_section(app: &AppState, compact: bool, panel_width: f32, palette: Palette) -> El {
    let timeline_available = app.replay.snapshot().is_some();
    let can_request = app.replay.can_request() && timeline_available;
    let selected_rate = app.replay.selected_rate_label();
    let play_label = app.replay.playback_label();
    let playing = app
        .replay
        .snapshot()
        .is_some_and(|snapshot| snapshot.timeline.playing);
    let loop_enabled = app.replay.playback_loop_enabled();
    let mut buttons = row()
        .key("replay-transport-buttons")
        .role("group")
        .label("Transport controls")
        .gap(4.0)
        .child(action_button(
            "replay-seek-back",
            "Back",
            can_request,
            false,
            ReplayPanelAction::SeekBackward,
            palette,
        ))
        .child(action_button(
            "replay-step-back",
            "⏮ Back",
            can_request
                && app
                    .replay
                    .snapshot()
                    .and_then(|snapshot| snapshot.timeline.previous_step_target_us)
                    .is_some(),
            false,
            ReplayPanelAction::StepBackward,
            palette,
        ))
        .child(action_button(
            "replay-play-pause",
            play_label,
            can_request,
            playing,
            ReplayPanelAction::TogglePlayback,
            palette,
        ))
        .child(action_button(
            "replay-step-forward",
            "Forward ⏭",
            can_request
                && app
                    .replay
                    .snapshot()
                    .and_then(|snapshot| snapshot.timeline.next_step_target_us)
                    .is_some(),
            false,
            ReplayPanelAction::StepForward,
            palette,
        ))
        .child(action_button(
            "replay-seek-forward",
            "Forward",
            can_request,
            false,
            ReplayPanelAction::SeekForward,
            palette,
        ))
        .child(action_button(
            "replay-speed-menu",
            &format!("{selected_rate} ▾"),
            can_request,
            app.replay.overlay == PanelOverlay::SpeedMenu,
            ReplayPanelAction::ToggleSpeedMenu,
            palette,
        ));
    if compact {
        buttons = buttons.child(detail_text(
            "replay-compact-status",
            "Compact replay layout",
            "Compact".into(),
            palette,
        ));
    }
    let choices = if app.replay.overlay == PanelOverlay::SpeedMenu {
        rate_choices(app, palette, can_request)
    } else {
        row().gap(0.0)
    };
    let range_controls = row()
        .key("replay-range-controls")
        .role("group")
        .label("Playback range controls")
        .gap(4.0)
        .child(action_button(
            "replay-set-in",
            "Set In",
            can_request,
            false,
            ReplayPanelAction::SetInPoint,
            palette,
        ))
        .child(action_button(
            "replay-set-out",
            "Set Out",
            can_request,
            false,
            ReplayPanelAction::SetOutPoint,
            palette,
        ))
        .child(action_button(
            "replay-clear-range",
            "Clear Range",
            can_request,
            false,
            ReplayPanelAction::ClearRange,
            palette,
        ))
        .child(action_button(
            "replay-loop-toggle",
            if loop_enabled { "Loop On" } else { "Loop Off" },
            can_request,
            loop_enabled,
            ReplayPanelAction::ToggleLoop,
            palette,
        ))
        .child(
            el().key("replay-selected-range")
                .role("text")
                .label("Replay range summary")
                .child(
                    text(format!(
                        "Range · {} · In {} · Out {}",
                        app.replay.range_summary(),
                        app.replay.in_point_summary(),
                        app.replay.out_point_summary()
                    ))
                    .color(Palette::color(palette.secondary)),
                ),
        );
    col()
        .key("replay-transport-section")
        .role("group")
        .label("Replay transport")
        .w_full()
        .gap(4.0)
        .child(time_controls(app, palette))
        .child(buttons)
        .child(choices)
        .child(range_controls)
        .child(status_text(
            "replay-transport-status",
            "Replay status",
            app.replay.status_text(),
            palette,
        ))
        .size(panel_width, if compact { 152.0 } else { 168.0 })
}

fn activity_bars(app: &AppState, palette: Palette) -> Vec<El> {
    let Some(timeline) = app.replay.snapshot().map(|snapshot| &snapshot.timeline) else {
        return Vec::new();
    };
    let mut maximum = 0_u32;
    for value in timeline
        .activity_on
        .iter()
        .take(MAX_ACTIVITY_BINS)
        .chain(timeline.activity_off.iter().take(MAX_ACTIVITY_BINS))
    {
        maximum = maximum.max(*value);
    }
    if maximum == 0 {
        return Vec::new();
    }
    let scale = |value: u32| -> f32 {
        if value == 0 {
            0.0
        } else {
            ((f64::from(value).ln_1p() / f64::from(maximum).ln_1p()) * 12.0).max(1.0) as f32
        }
    };
    let mut bars = Vec::new();
    for (index, (on_value, off_value)) in timeline
        .activity_on
        .iter()
        .zip(timeline.activity_off.iter())
        .take(MAX_ACTIVITY_BINS)
        .enumerate()
    {
        let on_height = scale(*on_value);
        if on_height > 0.0 {
            bars.push(
                el().key(format!("replay-activity-on-{index}"))
                    .role("img")
                    .label(format!("ON activity bin {index}"))
                    .size(3.0, on_height)
                    .fill(Palette::color(palette.event_on)),
            );
        }
        let off_height = scale(*off_value);
        if off_height > 0.0 {
            bars.push(
                el().key(format!("replay-activity-off-{index}"))
                    .role("img")
                    .label(format!("OFF activity bin {index}"))
                    .size(3.0, off_height)
                    .fill(Palette::color(palette.event_off)),
            );
        }
    }
    bars
}

fn range_controls(app: &AppState, palette: Palette) -> Vec<El> {
    if app.replay.selected_range().is_none() {
        return Vec::new();
    }
    vec![
        el().key("replay-range-move-handle")
            .role("button")
            .label("Move playback range")
            .size(96.0, 20.0)
            .fill(Palette::color(palette.surface))
            .border(1.0, Palette::color(palette.accent))
            .radius(4.0)
            .on_drag(|app: &mut AppState, drag: &mut Drag, _tx: &mut Tx| {
                app.replay.handle_timeline_handle_drag(
                    crate::rune_app::replay::RangeDragMode::Move,
                    drag.phase,
                    drag.x,
                    drag.w,
                );
            }),
        el().key("replay-range-handle-in")
            .role("button")
            .label("Range in handle")
            .size(32.0, 20.0)
            .fill(Palette::color(palette.accent))
            .radius(4.0)
            .on_drag(|app: &mut AppState, drag: &mut Drag, _tx: &mut Tx| {
                app.replay.handle_timeline_handle_drag(
                    crate::rune_app::replay::RangeDragMode::MoveIn,
                    drag.phase,
                    drag.x,
                    drag.w,
                );
            }),
        el().key("replay-range-handle-out")
            .role("button")
            .label("Range out handle")
            .size(32.0, 20.0)
            .fill(Palette::color(palette.accent))
            .radius(4.0)
            .on_drag(|app: &mut AppState, drag: &mut Drag, _tx: &mut Tx| {
                app.replay.handle_timeline_handle_drag(
                    crate::rune_app::replay::RangeDragMode::MoveOut,
                    drag.phase,
                    drag.x,
                    drag.w,
                );
            }),
        action_button(
            "replay-range-clear",
            "×",
            app.replay.can_request(),
            false,
            ReplayPanelAction::ClearRange,
            palette,
        ),
    ]
}

fn timeline_section(app: &AppState, panel_width: f32, palette: Palette) -> El {
    let wheel_width = panel_width;
    let magnify_width = panel_width;
    let scrubber = el()
        .key("replay-timeline-scrubber")
        .role("slider")
        .label("Replay scrubber")
        .size(panel_width, 24.0)
        .px(4.0)
        .fill(Palette::color(palette.inset))
        .border(1.0, Palette::color(palette.border))
        .radius(6.0)
        .on_drag(|app: &mut AppState, drag: &mut Drag, _tx: &mut Tx| {
            app.replay
                .handle_timeline_scrub_drag(drag.phase, drag.x, drag.w);
        })
        .on_wheel(
            move |app: &mut AppState, event: WheelEvent, _tx: &mut Tx| -> bool {
                let use_ticks = event.dx == 0.0 && event.dy == 0.0;
                let dx = if use_ticks {
                    event.ticks_x.map_or(0.0, |ticks| ticks * 24.0)
                } else {
                    event.dx
                };
                let dy = if use_ticks {
                    event.ticks.map_or(0.0, |ticks| ticks * 24.0)
                } else {
                    event.dy
                };
                if dx == 0.0 && dy == 0.0 {
                    return false;
                }
                app.replay.scrub_by_scroll(dx, dy, wheel_width)
            },
        )
        .on_magnify(
            move |app: &mut AppState, event: MagnifyEvent, _tx: &mut Tx| -> bool {
                app.replay.scrub_by_pinch(event.delta, magnify_width)
            },
        )
        .on_key(
            |app: &mut AppState, event: &KeyEvent, _tx: &mut Tx| -> bool {
                app.replay.on_key(event)
            },
        )
        .child(
            el().key("replay-timeline-cursor")
                .role("img")
                .label("Replay cursor")
                .size(4.0, 16.0)
                .fill(Palette::color(palette.accent)),
        );
    let activity = row()
        .key("replay-activity-bars")
        .role("group")
        .label("Activity overview")
        .gap(1.0)
        .children(activity_bars(app, palette));
    let mut markers = Vec::new();
    if let Some(snapshot) = app.replay.snapshot() {
        if snapshot.timeline.previous_step_target_us.is_some() {
            markers.push(
                el().key("replay-prev-step-target")
                    .role("img")
                    .label("Previous event target")
                    .size(8.0, 8.0)
                    .fill(Palette::color(palette.secondary)),
            );
        }
        if snapshot.timeline.next_step_target_us.is_some() {
            markers.push(
                el().key("replay-next-step-target")
                    .role("img")
                    .label("Next event target")
                    .size(8.0, 8.0)
                    .fill(Palette::color(palette.secondary)),
            );
        }
    }
    let track = col()
        .key("replay-timeline-track")
        .role("group")
        .label("Playback range")
        .size(panel_width, 72.0)
        .gap(2.0)
        .px(4.0)
        .py(2.0)
        .fill(Palette::color(palette.surface))
        .border(1.0, Palette::color(palette.border))
        .radius(6.0)
        .on_drag(|app: &mut AppState, drag: &mut Drag, _tx: &mut Tx| {
            app.replay
                .handle_timeline_range_drag(drag.phase, drag.x, drag.w);
        })
        .child(activity)
        .children(markers)
        .child(
            row()
                .key("replay-range-selection")
                .role("group")
                .label("Selected playback range")
                .gap(4.0)
                .children(range_controls(app, palette)),
        );
    col()
        .key("replay-timeline-section")
        .role("group")
        .label("Replay timeline")
        .w_full()
        .gap(4.0)
        .child(scrubber)
        .child(track)
        .child(detail_text(
            "replay-timeline-summary",
            "Replay timeline summary",
            app.replay.timeline_summary(),
            palette,
        ))
        .size(panel_width, 128.0)
}

fn filter_editor(app: &AppState, index: usize, palette: Palette) -> El {
    let Some(filters) = app.replay.draft_filters() else {
        return row().gap(0.0);
    };
    let Some(filter) = filters.filters.get(index) else {
        return row().gap(0.0);
    };
    let kind = filter.kind();
    let can_request = app.replay.can_edit_filters();
    let editing = app.replay.editing_filter();
    let fields = filter_parameters_for_kind(kind)
        .iter()
        .copied()
        .filter_map(|parameter| {
            let field = ReplayFilterField { index, parameter };
            let current = filter_field_value(filters, field)?;
            let field_key = format!(
                "replay-filter-parameter-{index}-{}",
                filter_parameter_key(parameter)
            );
            let label = format!("{}: {current}", filter_parameter_label(parameter));
            if editing == Some(field) {
                Some(
                    text_input(&app.replay.filter_edit_text, TextStyle::new(14.0, 400.0))
                        .key(field_key)
                        .label(label)
                        .size(150.0, 26.0)
                        .single_line()
                        .on_edit(|app: &mut AppState| &mut app.replay.filter_edit_text)
                        .on_submit(|app: &mut AppState, _tx: &mut Tx| {
                            app.replay.submit_filter_edit();
                        })
                        .on_input_key(
                            |app: &mut AppState, event: &KeyEvent, _tx: &mut Tx| -> bool {
                                if event.key == Key::Escape {
                                    app.replay.cancel_filter_edit();
                                    true
                                } else {
                                    false
                                }
                            },
                        ),
                )
            } else {
                Some(press_button(
                    field_key,
                    &label,
                    can_request,
                    false,
                    palette,
                    move |app: &mut AppState, _tx: &mut Tx| {
                        app.replay.begin_filter_edit(field);
                    },
                ))
            }
        })
        .collect::<Vec<_>>();
    let mut editor = col()
        .key("replay-filter-editor")
        .role("group")
        .label("Selected filter parameters")
        .gap(4.0)
        .child(text(format!("Editing · {}", filter_kind_label(kind))))
        .child(action_button(
            "replay-filter-editor-close",
            "Close",
            true,
            false,
            ReplayPanelAction::CloseFilterEditor,
            palette,
        ))
        .children(fields);
    if let ReplayFilterSpec::Polarity(polarity) = filter {
        editor = editor.child(
            row()
                .gap(4.0)
                .child(action_button(
                    format!("replay-filter-{index}-include-on"),
                    if polarity.include_on {
                        "Exclude ON"
                    } else {
                        "Include ON"
                    },
                    can_request,
                    polarity.include_on,
                    ReplayPanelAction::TogglePolarityOn(index),
                    palette,
                ))
                .child(action_button(
                    format!("replay-filter-{index}-include-off"),
                    if polarity.include_off {
                        "Exclude OFF"
                    } else {
                        "Include OFF"
                    },
                    can_request,
                    polarity.include_off,
                    ReplayPanelAction::TogglePolarityOff(index),
                    palette,
                )),
        );
    }
    editor
}

fn filter_section(app: &AppState, palette: Palette) -> El {
    let open = app.replay.filter_drawer.is_open();
    let toggle = action_button(
        "replay-filter-drawer-toggle",
        "Filters",
        true,
        open,
        ReplayPanelAction::ToggleFilterDrawer,
        palette,
    );
    if !open {
        return col()
            .key("replay-filter-rail")
            .role("group")
            .label("Analysis filters")
            .w_full()
            .gap(4.0)
            .child(toggle)
            .child(detail_text(
                "replay-filter-drawer-hint",
                "Filter drawer hint",
                "Filters hidden. Reopen to edit or apply.".into(),
                palette,
            ))
            .size(680.0, 56.0);
    }
    let can_request = app.replay.can_request();
    let dirty = app.replay.filters_dirty();
    let selected_filter = app.replay.selected_filter_index();
    let applied_label = app.replay.snapshot().map_or_else(
        || "Applied · unavailable".to_owned(),
        |snapshot| {
            if snapshot.filters.filters.is_empty() {
                "Applied · none".into()
            } else {
                format!(
                    "Applied · {}",
                    snapshot
                        .filters
                        .filters
                        .iter()
                        .map(|filter| filter_kind_label(filter.kind()))
                        .collect::<Vec<_>>()
                        .join(" → ")
                )
            }
        },
    );
    let draft_label = app.replay.draft_filters().map_or_else(
        || "Draft · unavailable".to_owned(),
        |filters| {
            if filters.filters.is_empty() {
                "Draft · none".into()
            } else if dirty {
                format!(
                    "Draft · changed · {}",
                    filters
                        .filters
                        .iter()
                        .map(|filter| filter_kind_label(filter.kind()))
                        .collect::<Vec<_>>()
                        .join(" → ")
                )
            } else {
                "Draft · matches applied".into()
            }
        },
    );
    let mut choices = Vec::new();
    if app.replay.overlay == PanelOverlay::FilterChoices {
        for kind in ReplayState::all_filter_kinds() {
            let available = app.replay.filter_kind_available(kind) && app.replay.has_filter_room();
            let parked = app
                .replay
                .disabled_filters
                .iter()
                .any(|disabled| disabled.spec.kind() == kind);
            let label = match kind {
                ReplayFilterKind::TemporalRange => "Add Temporal Range",
                ReplayFilterKind::SpatialRoi => "Add Spatial ROI",
                ReplayFilterKind::Polarity => "Add Polarity",
                ReplayFilterKind::PerPixelRefractory => "Add Per-Pixel Refractory",
                ReplayFilterKind::SpatiotemporalNeighbor => "Add Spatiotemporal Neighbor",
            };
            choices.push(action_button(
                filter_add_element_id(kind),
                label,
                can_request && (available || parked),
                false,
                ReplayPanelAction::AddFilter(kind),
                palette,
            ));
        }
    }
    let mut rows = Vec::new();
    if let Some(filters) = app.replay.draft_filters() {
        for (index, filter) in filters.filters.iter().enumerate() {
            let kind = filter.kind();
            let selected = app.replay.selected_filter == Some(index);
            rows.push(
                row()
                    .key(format!("replay-filter-row-{index}"))
                    .role("group")
                    .label(format!("Draft filter {index} {}", filter_kind_label(kind)))
                    .gap(4.0)
                    .px(4.0)
                    .py(2.0)
                    .border(
                        1.0,
                        if selected {
                            Palette::color(palette.accent)
                        } else {
                            Palette::color(palette.border)
                        },
                    )
                    .radius(6.0)
                    .child(action_button(
                        format!("replay-filter-select-{index}"),
                        &format!("{index} · {}", filter_kind_label(kind)),
                        can_request,
                        selected,
                        ReplayPanelAction::SelectFilter(index),
                        palette,
                    ))
                    .child(detail_text(
                        format!("replay-filter-summary-{index}"),
                        "Filter summary",
                        filter_spec_summary(filter),
                        palette,
                    ))
                    .child(action_button(
                        format!("replay-filter-disable-{index}"),
                        "Turn Off",
                        can_request,
                        false,
                        ReplayPanelAction::DisableFilter(index),
                        palette,
                    ))
                    .child(action_button(
                        format!("replay-filter-move-up-{index}"),
                        "Up",
                        can_request && index > 0,
                        false,
                        ReplayPanelAction::MoveFilterUp(index),
                        palette,
                    ))
                    .child(action_button(
                        format!("replay-filter-move-down-{index}"),
                        "Down",
                        can_request && index + 1 < filters.filters.len(),
                        false,
                        ReplayPanelAction::MoveFilterDown(index),
                        palette,
                    ))
                    .child(action_button(
                        format!("replay-filter-remove-{index}"),
                        "Remove",
                        can_request,
                        false,
                        ReplayPanelAction::RemoveFilter(index),
                        palette,
                    )),
            );
        }
    }
    let disabled_rows = app
        .replay
        .disabled_filters
        .iter()
        .enumerate()
        .map(|(index, disabled)| {
            let kind = disabled.spec.kind();
            row()
                .key(format!("replay-filter-disabled-row-{index}"))
                .role("group")
                .label(format!("Turned-off filter {}", filter_kind_label(kind)))
                .gap(4.0)
                .child(detail_text(
                    format!("replay-filter-disabled-summary-{index}"),
                    "Turned-off filter summary",
                    format!(
                        "Off · {} · {}",
                        filter_kind_label(kind),
                        filter_spec_summary(&disabled.spec)
                    ),
                    palette,
                ))
                .child(action_button(
                    format!("replay-filter-enable-{index}"),
                    "Turn On",
                    can_request && app.replay.has_filter_room(),
                    false,
                    ReplayPanelAction::EnableFilter(index),
                    palette,
                ))
                .child(action_button(
                    format!("replay-filter-forget-{index}"),
                    "Remove",
                    can_request,
                    false,
                    ReplayPanelAction::RemoveDisabledFilter(index),
                    palette,
                ))
        })
        .collect::<Vec<_>>();
    let editor = selected_filter
        .map(|index| filter_editor(app, index, palette))
        .unwrap_or_else(|| row().gap(0.0));
    let bypassed = app
        .replay
        .snapshot()
        .is_some_and(|snapshot| snapshot.filters_bypassed);
    let validation = app.replay.filter_validation_error();
    let (counts_total, counts_stages) = app.replay.filter_count_lines();
    let mut chain = row()
        .key("replay-filter-chain")
        .role("group")
        .label("Filter chain, ordered draft and turned-off filters")
        .gap(4.0)
        .children(rows)
        .children(disabled_rows);
    if let Some(validation) = validation {
        chain = chain.child(
            el().key("replay-filter-validation")
                .role("alert")
                .label("Filter validation")
                .w_full()
                .child(
                    text(format!("Filter validation · {validation}"))
                        .color(Palette::color(palette.danger)),
                ),
        );
    }
    col()
        .key("replay-filter-rail")
        .role("group")
        .label("Analysis filters")
        .w_full()
        .gap(4.0)
        .child(toggle)
        .child(
            row()
                .key("replay-filter-heading-row")
                .gap(4.0)
                .child(text("Filters"))
                .child(action_button(
                    "replay-filter-add-toggle",
                    "Add",
                    can_request && app.replay.draft_filters().is_some(),
                    app.replay.overlay == PanelOverlay::FilterChoices,
                    ReplayPanelAction::ToggleFilterChoices,
                    palette,
                ))
                .child(action_button(
                    "replay-filter-drawer-hide",
                    "Hide",
                    true,
                    false,
                    ReplayPanelAction::ToggleFilterDrawer,
                    palette,
                )),
        )
        .child(
            row()
                .key("replay-filter-state")
                .gap(6.0)
                .child(
                    el().key("replay-filter-applied-label")
                        .child(text(applied_label).color(Palette::color(palette.secondary))),
                )
                .child(
                    el().key("replay-filter-draft-label")
                        .child(text(draft_label).color(Palette::color(palette.secondary))),
                ),
        )
        .children(choices)
        .child(chain)
        .child(
            row()
                .key("replay-filter-action-bar")
                .gap(4.0)
                .child(action_button(
                    "replay-filter-apply",
                    "Apply Filters",
                    app.replay.filters_can_apply(),
                    false,
                    ReplayPanelAction::ApplyFilters,
                    palette,
                ))
                .child(action_button(
                    "replay-filter-reset",
                    "Reset",
                    can_request,
                    false,
                    ReplayPanelAction::ResetFilters,
                    palette,
                ))
                .child(action_button(
                    "replay-filter-bypass",
                    if bypassed { "Resume" } else { "Bypass" },
                    can_request && app.replay.snapshot().is_some(),
                    bypassed,
                    ReplayPanelAction::ToggleBypass,
                    palette,
                )),
        )
        .child(status_text(
            "replay-filter-counts",
            "Applied filter counts",
            format!("{} {}", counts_total, counts_stages.join(" · ")),
            palette,
        ))
        .child(editor)
        .size(680.0, 420.0)
}

fn rerun_section(app: &AppState, palette: Palette) -> El {
    let details_open = app.replay.overlay == PanelOverlay::RerunDetails;
    let mut section = col()
        .key("replay-rerun-section")
        .role("group")
        .label("Rerun analysis")
        .w_full()
        .gap(4.0)
        .child(status_text(
            "replay-native-job-status",
            "Rerun status",
            app.replay.rerun_status_text().to_owned(),
            palette,
        ))
        .child(status_text(
            "replay-rerun-clock-status",
            "Replay clock status",
            app.replay.rerun_status_detail(),
            palette,
        ))
        .child(action_button(
            "replay-rerun-details-toggle",
            if details_open {
                "Hide Details"
            } else {
                "Show Details"
            },
            true,
            details_open,
            ReplayPanelAction::ToggleRerunDetails,
            palette,
        ));
    if details_open {
        section = section.child(
            el().key("replay-rerun-details")
                .role("group")
                .label("Rerun details")
                .w_full()
                .child(
                    text(app.replay.rerun_details_text()).color(Palette::color(palette.secondary)),
                ),
        );
    }
    section.size(680.0, if details_open { 150.0 } else { 96.0 })
}

fn export_section(app: &AppState, compact: bool, palette: Palette) -> El {
    let open = app.replay.secondary_tools.is_open()
        || compact
        || app.replay.export_progress().is_some()
        || app.replay.export_pending();
    let progress_text = app.replay.export_progress_text();
    let pending = app.replay.export_pending();
    let cancel_requested = app.replay.export_cancel_requested();
    let mut section = col()
        .key("replay-export-section")
        .role("group")
        .label("Clip export and details")
        .w_full()
        .gap(4.0)
        .child(action_button(
            "replay-secondary-tools-toggle",
            if app.replay.secondary_tools.is_open() {
                "Hide Export and Details"
            } else {
                "Export and Details"
            },
            true,
            app.replay.secondary_tools.is_open(),
            ReplayPanelAction::ToggleSecondaryTools,
            palette,
        ));
    if open {
        let can_request = app.replay.can_request();
        let mode = app.replay.export_mode;
        let mut content = col()
            .key("replay-secondary-tools-content")
            .gap(4.0)
            .child(text("Export selected clip").color(Palette::color(palette.text)))
            .child(detail_text(
                "replay-export-destination",
                "Export destination",
                app.replay.export_destination_text(),
                palette,
            ))
            .child(
                row()
                    .key("replay-export-modes")
                    .gap(4.0)
                    .child(action_button(
                        "replay-export-mode-original",
                        ClipExportMode::OriginalEvents.label(),
                        can_request,
                        mode == ClipExportMode::OriginalEvents,
                        ReplayPanelAction::SelectExportMode(ClipExportMode::OriginalEvents),
                        palette,
                    ))
                    .child(action_button(
                        "replay-export-mode-derived",
                        ClipExportMode::FilteredDerived.label(),
                        can_request,
                        mode == ClipExportMode::FilteredDerived,
                        ReplayPanelAction::SelectExportMode(ClipExportMode::FilteredDerived),
                        palette,
                    )),
            )
            .child(action_button(
                "replay-export-clip",
                "Export Clip",
                app.replay.export_enabled(),
                false,
                ReplayPanelAction::ExportClip,
                palette,
            ));
        if let Some(hint) = app.replay.export_mode_hint() {
            content = content.child(detail_text(
                "replay-export-mode-hint",
                "Export mode hint",
                hint.to_owned(),
                palette,
            ));
        }
        if let Some(progress) = progress_text {
            content = content.child(status_text(
                "replay-export-progress",
                "Clip export progress",
                progress,
                palette,
            ));
        }
        if pending && app.replay.export_progress().is_none() {
            content = content.child(status_text(
                "replay-export-preparing",
                "Clip export status",
                "Preparing clip export…".into(),
                palette,
            ));
        }
        if pending || app.replay.export_progress().is_some() {
            content = content.child(action_button(
                "replay-export-cancel",
                if cancel_requested {
                    "Cancelling…"
                } else {
                    "Cancel Export"
                },
                app.replay.can_cancel_export(),
                cancel_requested,
                ReplayPanelAction::CancelExport,
                palette,
            ));
        }
        content = content
            .child(text("Technical details").color(Palette::color(palette.text)))
            .child(
                col()
                    .key("replay-technical-details")
                    .role("group")
                    .label("Technical replay details")
                    .gap(2.0)
                    .child(detail_text(
                        "replay-technical-timeline",
                        "Sensor time range",
                        app.replay.timeline_summary(),
                        palette,
                    ))
                    .child(detail_text(
                        "replay-applied-filters-summary",
                        "Applied filters",
                        app.replay.applied_filters_summary(),
                        palette,
                    ))
                    .children(app.replay.scrub_latency_label().map(|latency| {
                        detail_text(
                            "replay-scrub-latency",
                            "Seek-to-paint latency",
                            latency,
                            palette,
                        )
                    })),
            );
        section = section.child(content);
    }
    section.size(680.0, 260.0)
}

pub fn view(app: &AppState, cx: &mut Cx<AppState>) -> El {
    let palette = palette();
    let viewport_height = cx.window_height();
    let viewport_width = cx.window_width();
    let compact = viewport_height < COMPACT_VIEWPORT_HEIGHT;
    let panel_width = (viewport_width - 32.0).max(160.0);
    let gap = if compact { 4.0 } else { 8.0 };
    let padding = if compact { 6.0 } else { 10.0 };
    let compact_actions = if compact {
        row()
            .key("replay-compact-actions")
            .role("group")
            .label("Replay actions")
            .gap(4.0)
            .child(detail_text(
                "replay-compact-layout",
                "Compact layout",
                format!("Compact layout · {:.0}px viewport", viewport_height),
                palette,
            ))
    } else {
        detail_text(
            "replay-wide-layout",
            "Wide layout",
            "Wide layout".into(),
            palette,
        )
    };
    col()
        .key("replay-analysis-root")
        .role("group")
        .label("Replay timeline, filters and Rerun actions")
        .size(viewport_width, viewport_height)
        .gap(0.0)
        .on_key(
            |app: &mut AppState, event: &KeyEvent, _tx: &mut Tx| -> bool {
                app.replay.on_key(event)
            },
        )
        .child(
            col()
                .key("replay-analysis-panel")
                .role("group")
                .label("Replay timeline, filters and Rerun actions")
                .w_full()
                .h_full()
                .gap(gap)
                .px(padding)
                .py(padding)
                .fill(Palette::color(palette.background))
                .child(transport_section(app, compact, panel_width, palette))
                .child(timeline_section(app, panel_width, palette))
                .child(compact_actions)
                .child(filter_section(app, palette))
                .child(rerun_section(app, palette))
                .child(export_section(app, compact, palette)),
        )
}
