use std::cell::Cell;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    Context, CursorStyle, Div, Entity, FontWeight, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Role, Stateful, canvas, div, rems, rgb,
};
use native_instruments::ScopeChannel;

use crate::CaptureWindow;
use crate::context_text_input::ContextTextInput;
use crate::design_controls::{self, ActionButtonSpec, ActionEmphasis};
use crate::needle_model::{
    CalibrationDirection, CalibrationPoint, CapturedVoltage, NeedleCalibration, NeedleTravelRange,
};
use crate::ui_design::{self, Palette};

use super::needle_paint::{local_plot_rect, paint_calibration_graph};
use super::needle_pane::NeedleViewState;
use super::needle_plot::{
    CalibrationDomain, CalibrationGeometry, CalibrationGraphState, CalibrationPanelModel,
    CalibrationTone,
};
use super::needle_state::{CaptureSlot, NeedleAction, NeedleNotice, NeedleNoticeTone};

pub(crate) struct CalibrationSectionState {
    pub(crate) channel: ScopeChannel,
    pub(crate) calibration: Option<NeedleCalibration>,
    pub(crate) candidate: Option<NeedleCalibration>,
    pub(crate) direction: CalibrationDirection,
    pub(crate) separation_mm: f64,
    pub(crate) separation_editing: bool,
    pub(crate) point_a: Option<CalibrationPoint>,
    pub(crate) point_b: Option<CalibrationPoint>,
    pub(crate) usable_range: NeedleTravelRange,
    pub(crate) live_voltage_v: Option<f64>,
    pub(crate) live_peak_to_peak_v: Option<f64>,
    pub(crate) live_capture: Option<CapturedVoltage>,
    pub(crate) notice: Option<NeedleNotice>,
    pub(crate) candidate_error: Option<String>,
    pub(crate) view_state: Rc<std::cell::RefCell<NeedleViewState>>,
    pub(crate) input: Option<Entity<ContextTextInput>>,
    pub(crate) dragging: Option<CaptureSlot>,
}

fn notice_color(tone: NeedleNoticeTone, p: Palette) -> u32 {
    match tone {
        NeedleNoticeTone::Info => p.secondary,
        NeedleNoticeTone::Warning => p.warning,
        NeedleNoticeTone::Danger => p.danger,
    }
}

pub(crate) fn render_calibration_section(
    state: &CalibrationSectionState,
    p: Palette,
    cx: &mut Context<'_, CaptureWindow>,
) -> Stateful<Div> {
    let channel_label = state.channel.label();
    let model = CalibrationPanelModel::derive(
        state.channel,
        state.calibration.as_ref(),
        state.candidate.as_ref(),
        state.direction,
        state.separation_mm,
        state.point_a,
        state.point_b,
        state.live_voltage_v,
        state.live_peak_to_peak_v,
    );
    let status_color = match model.status_tone {
        CalibrationTone::Success => p.success,
        CalibrationTone::Warning => p.warning,
    };
    let action_state = state.view_state.clone();
    let action_button = if model.candidate_dirty {
        Some(design_controls::action_button(
            ActionButtonSpec {
                id: "needle-calibration-apply",
                label: if model.has_calibration {
                    "Update calibration"
                } else {
                    "Save calibration"
                },
                description: "Save the two-point calibration and unlock calibrated needle travel.",
                emphasis: ActionEmphasis::Primary,
            },
            p,
            move |this, cx| {
                let result = action_state
                    .borrow()
                    .draft_calibration(native_instruments::now_unix_ms().max(1));
                match result {
                    Ok(calibration) => this.save_needle_calibration(calibration, cx),
                    Err(error) => {
                        action_state
                            .borrow_mut()
                            .set_notice(NeedleNotice::danger(error.to_string()));
                        cx.notify();
                    }
                }
            },
            &*cx,
        ))
    } else if model.has_calibration && (state.candidate.is_none() || model.saved_matches_candidate)
    {
        let clear_state = state.view_state.clone();
        Some(design_controls::action_button(
            ActionButtonSpec {
                id: "needle-calibration-clear",
                label: "Clear calibration",
                description: "Remove the saved calibration and lock mm conversion again.",
                emphasis: ActionEmphasis::Secondary,
            },
            p,
            move |this, cx| {
                clear_state.borrow_mut().apply(NeedleAction::ClearPoints);
                this.clear_needle_calibration(cx);
            },
            &*cx,
        ))
    } else {
        None
    };

    let separation_label_state = state.view_state.clone();
    let mut separation_control = div()
        .id("needle-calibration-separation")
        .debug_selector(|| "needle-calibration-separation".to_owned())
        .flex()
        .items_center()
        .gap_1()
        .px_2()
        .py_1()
        .rounded_md()
        .border(rems(ui_design::HAIRLINE_REM))
        .border_color(rgb(p.border))
        .bg(rgb(p.inset))
        .text_size(rems(ui_design::CAPTION_TEXT_REM))
        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
        .text_color(rgb(p.text))
        .aria_description(format!(
            "{} {}",
            state.direction.label(),
            state.direction.description()
        ));
    if state.separation_editing {
        separation_control = separation_control
            .child(div().text_color(rgb(p.secondary)).child("Sep"))
            .when_some(state.input.clone(), |row, input| {
                row.child(
                    div()
                        .id("needle-calibration-separation-input")
                        .debug_selector(|| "needle-calibration-separation-input".to_owned())
                        .w(rems(ui_design::NEEDLE_INPUT_WIDTH_REM))
                        .flex_none()
                        .child(input),
                )
            })
            .child(div().text_color(rgb(p.secondary)).child("mm"));
    } else {
        separation_control = separation_control
            .cursor_pointer()
            .on_click(cx.listener(move |_this, _: &gpui::ClickEvent, _, cx| {
                NeedleViewState::begin_separation_edit_with_input(&separation_label_state, cx);
                cx.notify();
            }))
            .child(format!("Sep {:.3} mm ✎", state.separation_mm));
    }

    let domain = CalibrationDomain::derive(
        state.usable_range.soft_limits,
        state.point_a,
        state.point_b,
        state.calibration.as_ref(),
        state.candidate.as_ref(),
        state.live_voltage_v,
    );
    let graph_state = CalibrationGraphState {
        calibration: state.calibration.clone(),
        candidate: state.candidate.clone(),
        point_a: state.point_a,
        point_b: state.point_b,
        limits: state.usable_range.soft_limits,
        usable_range: state.usable_range,
        live_voltage_v: state.live_voltage_v,
        domain,
    };
    let graph_for_paint = graph_state.clone();
    let geometry = Rc::new(Cell::new(CalibrationGeometry::default()));
    let geometry_for_prepaint = geometry.clone();
    let geometry_for_drag = geometry.clone();
    let drag_state = state.view_state.clone();
    let drag_live = state.live_capture;
    let drag_range = state.usable_range;
    let finish_state = state.view_state.clone();
    let finish_state_out = state.view_state.clone();
    let graph_inner = div()
        .relative()
        .w_full()
        .h_full()
        .min_w_0()
        .min_h_0()
        .child(
            canvas(
                move |bounds, _, _| {
                    let measured =
                        CalibrationGeometry::measure_local(local_plot_rect(bounds), domain);
                    geometry_for_prepaint.set(measured);
                    measured
                },
                move |bounds, geometry, window, _cx| {
                    let plot = geometry.plot.unwrap_or_else(|| local_plot_rect(bounds));
                    paint_calibration_graph(plot, window, &graph_for_paint, p);
                },
            )
            .absolute()
            .size_full(),
        )
        .child(calibration_handle(
            "needle-calibration-capture-a",
            CaptureSlot::A,
            "A",
            p.accent,
            state.point_a,
            model.point_a_position_mm,
            state.live_voltage_v,
            domain,
            geometry.clone(),
            state.view_state.clone(),
            state.live_capture,
            state.usable_range,
            state.dragging == Some(CaptureSlot::A),
            state.channel,
            p,
            cx,
        ))
        .child(calibration_handle(
            "needle-calibration-capture-b",
            CaptureSlot::B,
            "B",
            p.warning,
            state.point_b,
            model.point_b_position_mm,
            state.live_voltage_v,
            domain,
            geometry.clone(),
            state.view_state.clone(),
            state.live_capture,
            state.usable_range,
            state.dragging == Some(CaptureSlot::B),
            state.channel,
            p,
            cx,
        ));
    let graph_canvas = div()
        .id("needle-calibration-graph")
        .debug_selector(|| "needle-calibration-graph".to_owned())
        .relative()
        .w_full()
        .min_w_0()
        .h(rems(ui_design::NEEDLE_CALIBRATION_GRAPH_HEIGHT_REM))
        .rounded_md()
        .border(rems(ui_design::HAIRLINE_REM))
        .border_color(rgb(p.border).opacity(0.6))
        .bg(rgb(p.inset))
        .p(rems(ui_design::NEEDLE_PLOT_PAD_REM))
        .overflow_hidden()
        .on_mouse_move(cx.listener(move |_this, event: &MouseMoveEvent, _, cx| {
            if !event.dragging() {
                return;
            }
            let slot = { drag_state.borrow().calibration_drag_slot() };
            let Some(slot) = slot else {
                return;
            };
            let Some(mm) = geometry_for_drag.get().mm_at_x(f32::from(event.position.x)) else {
                return;
            };
            let changed = drag_state
                .borrow_mut()
                .apply(NeedleAction::UpdateCalibrationDrag {
                    slot,
                    position_mm: mm,
                    live: drag_live,
                    range: drag_range,
                });
            if changed {
                cx.notify();
            }
        }))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(move |_this, _: &MouseUpEvent, _, cx| {
                finish_state
                    .borrow_mut()
                    .apply(NeedleAction::FinishCalibrationDrag);
                cx.notify();
            }),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(move |_this, _: &MouseUpEvent, _, cx| {
                finish_state_out
                    .borrow_mut()
                    .apply(NeedleAction::FinishCalibrationDrag);
                cx.notify();
            }),
        )
        .child(graph_inner);

    let notice = state
        .notice
        .clone()
        .or_else(|| {
            state
                .candidate_error
                .clone()
                .map(NeedleNotice::warning)
        })
        .map(|notice| {
        let color = notice_color(notice.tone, p);
        div()
            .id("needle-calibration-notice")
            .debug_selector(|| "needle-calibration-notice".to_owned())
            .role(Role::Status)
            .w_full()
            .min_w_0()
            .whitespace_normal()
            .text_size(rems(ui_design::CAPTION_TEXT_REM))
            .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
            .text_color(rgb(color))
            .child(notice.message)
    });

    div()
        .id("needle-calibration-panel")
        .debug_selector(|| "needle-calibration-panel".to_owned())
        .role(Role::Group)
        .aria_label(format!("LVDT {channel_label} calibration"))
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(design_controls::status_badge(
                    "needle-calibration-status",
                    model.status_label,
                    status_color,
                ))
                .child(
                    div()
                        .id("needle-calibration-summary")
                        .debug_selector(|| "needle-calibration-summary".to_owned())
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(rems(ui_design::CAPTION_TEXT_REM))
                        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                        .text_color(rgb(p.secondary))
                        .child(model.summary_text),
                )
                .child(separation_control)
                .when_some(action_button, |row, button| row.child(button)),
        )
        .when(!model.candidate_text.is_empty(), |panel| {
            panel.child(
                div()
                    .id("needle-calibration-candidate")
                    .debug_selector(|| "needle-calibration-candidate".to_owned())
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(rems(ui_design::CAPTION_TEXT_REM))
                    .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                    .text_color(rgb(p.accent))
                    .child(model.candidate_text),
            )
        })
        .child(graph_canvas)
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(point_readout(
                    "needle-calibration-point-a",
                    "Point A",
                    model.point_a_text,
                    p.accent,
                    p,
                ))
                .child(point_readout(
                    "needle-calibration-point-b",
                    "Point B",
                    model.point_b_text,
                    p.warning,
                    p,
                ))
                .child(
                    div()
                        .id("needle-calibration-live")
                        .debug_selector(|| "needle-calibration-live".to_owned())
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(rems(ui_design::CAPTION_TEXT_REM))
                        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                        .text_color(rgb(p.secondary))
                        .child(model.live_text),
                ),
        )
        .when_some(notice, |panel, notice| panel.child(notice))
}

fn point_readout(
    id: &'static str,
    label: &'static str,
    value: String,
    color: u32,
    p: Palette,
) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .flex()
        .items_center()
        .gap_1()
        .px_2()
        .py_1()
        .rounded_md()
        .border(rems(ui_design::HAIRLINE_REM))
        .border_color(rgb(color).opacity(0.55))
        .bg(rgb(p.inset))
        .min_w_0()
        .text_size(rems(ui_design::CAPTION_TEXT_REM))
        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
        .child(
            div()
                .flex_none()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(color))
                .child(label),
        )
        .child(
            div()
                .min_w_0()
                .whitespace_normal()
                .font_family(ui_design::METRIC_FONT_FAMILY)
                .text_color(rgb(p.text))
                .child(value),
        )
}

#[allow(clippy::too_many_arguments)]
fn calibration_handle(
    id: &'static str,
    slot: CaptureSlot,
    label: &'static str,
    color: u32,
    point: Option<CalibrationPoint>,
    fallback_position_mm: f64,
    fallback_voltage_v: Option<f64>,
    domain: CalibrationDomain,
    geometry: Rc<Cell<CalibrationGeometry>>,
    view_state: Rc<std::cell::RefCell<NeedleViewState>>,
    live_capture: Option<CapturedVoltage>,
    range: NeedleTravelRange,
    dragging: bool,
    channel: ScopeChannel,
    p: Palette,
    cx: &mut Context<'_, CaptureWindow>,
) -> Stateful<Div> {
    let position_mm = point.map_or(fallback_position_mm, |point| point.position_mm);
    let voltage_v = point
        .map(|point| point.voltage_v)
        .or(fallback_voltage_v)
        .unwrap_or(0.0);
    let fraction_x = domain.fraction_x(position_mm);
    let fraction_y = domain.fraction_y(voltage_v);
    let filled = point.is_some();
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .role(Role::Button)
        .aria_label(format!("Calibration point {label} handle"))
        .aria_description(format!(
            "Drag onto the live {} value to place calibration point {label}.",
            channel.label()
        ))
        .tab_index(0)
        .tab_stop(true)
        .absolute()
        .left(gpui::relative(fraction_x))
        .top(gpui::relative(fraction_y))
        .ml(rems(-ui_design::NEEDLE_CALIBRATION_HANDLE_OFFSET_REM))
        .mt(rems(-ui_design::NEEDLE_CALIBRATION_HANDLE_OFFSET_REM))
        .size(rems(ui_design::NEEDLE_CALIBRATION_HANDLE_SIZE_REM))
        .rounded_full()
        .border(rems(ui_design::CONTROL_BORDER_REM))
        .border_color(rgb(if filled { p.surface } else { p.secondary }))
        .bg(rgb(color).opacity(if filled { 0.95 } else { 0.5 }))
        .cursor(if dragging {
            CursorStyle::ClosedHand
        } else {
            CursorStyle::OpenHand
        })
        .flex()
        .items_center()
        .justify_center()
        .text_size(rems(ui_design::CAPTION_TEXT_REM))
        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(p.on_accent))
        .child(label)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |_this, event: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                let Some(mm) = geometry.get().mm_at_x(f32::from(event.position.x)) else {
                    return;
                };
                view_state
                    .borrow_mut()
                    .apply(NeedleAction::BeginCalibrationDrag {
                        slot,
                        position_mm: mm,
                        live: live_capture,
                        range,
                    });
                cx.notify();
            }),
        )
}
