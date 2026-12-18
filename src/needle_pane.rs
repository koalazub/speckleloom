use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnimationExt, AnyElement, Context, CursorStyle, Div, Entity, FocusHandle, FontWeight,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Role, Stateful, Subscription,
    canvas, div, rems, rgb,
};
use native_instruments::{
    BenchInstrumentTargets, BenchInstrumentsUpdate, LvdtReading, ScopeChannel,
};

use crate::CaptureWindow;
use crate::ShakerAmplifierPower;
use crate::context_text_input::{ContextTextInput, ContextTextInputEvent};
use crate::design_controls::{
    self, ActionButtonSpec, ActionEmphasis, AlertState, ControlButtonSpec, metric_tile,
};
use crate::needle_model::{
    AppliedWaveform, CalibrationDirection, CalibrationPoint, CapturedVoltage, LimitProximity,
    LvdtHistory, LvdtRequestError, NeedleCalibration, NeedleCalibrationError, NeedleSoftLimits,
    NeedleTravelRange, ScopeReadback, StrokeEnvelope, TARGET_NUDGE_STEP_MM, WaveformSource,
    WavegenReadback, format_unix_ms_utc, motion_limit_proximity, parse_calibration_separation_mm,
    plot_window_seconds, resolve_motion,
};
use crate::settings::Settings;
use crate::ui_design::{self, ButtonTone, Palette};

use super::needle_calibration_pane::{CalibrationSectionState, render_calibration_section};
use super::needle_paint::{
    animation_for, limit_color, measure_mechanics_geometry, paint_combined_plot, paint_drive_plot,
    paint_lvdt_plot, paint_needle_mechanism,
};
use super::needle_plot::{
    CombinedPlotState, FreezeTone, NeedlePaintState, ScopeZoomAxis, calibration_summary_for_pane,
    collect_lvdt_trace, format_hz, format_mm, format_rail_mm, format_voltage, freeze_indicator,
    measured_channel_label, target_range_summary,
};
use super::needle_state::{CaptureSlot, NeedleAction, NeedleNotice, NeedleState};

enum SeparationEditor {
    Closed,
    Open {
        input: Option<Entity<ContextTextInput>>,
        subscription: Option<Subscription>,
    },
}

pub(crate) struct NeedleViewState {
    state: NeedleState,
    separation_editor: SeparationEditor,
    mechanics_focus: Option<FocusHandle>,
    soft_limits: NeedleSoftLimits,
}

impl Default for NeedleViewState {
    fn default() -> Self {
        Self {
            state: NeedleState::default(),
            separation_editor: SeparationEditor::Closed,
            mechanics_focus: None,
            soft_limits: NeedleSoftLimits::default(),
        }
    }
}

impl NeedleViewState {
    pub(crate) fn pure_state(&self) -> &NeedleState {
        &self.state
    }

    pub(crate) fn apply(&mut self, action: NeedleAction) -> bool {
        match action {
            NeedleAction::BeginSeparationEdit => {
                self.begin_separation_edit();
                true
            }
            NeedleAction::EndSeparationEdit => {
                self.end_separation_edit();
                true
            }
            NeedleAction::SelectChannel(channel) => {
                let changed = self.state.apply(NeedleAction::SelectChannel(channel));
                if changed {
                    self.separation_editor = SeparationEditor::Closed;
                }
                changed
            }
            other => self.state.apply(other),
        }
    }

    #[cfg(test)]
    pub(crate) fn toggle_exploded(&mut self) {
        self.state.toggle_exploded();
    }

    pub(crate) fn is_exploded(&self) -> bool {
        self.state.is_exploded()
    }

    pub(crate) fn adopt_selected_channel(&mut self, channel: ScopeChannel) {
        if self.state.adopt_selected_channel(channel) {
            self.separation_editor = SeparationEditor::Closed;
        }
    }

    pub(crate) fn observe_bench(
        &mut self,
        bench: &BenchInstrumentsUpdate,
        calibration: Option<&NeedleCalibration>,
        active: bool,
    ) {
        self.state.observe_bench(bench, calibration, active);
        self.sync_target_range_from_bench(bench, calibration);
    }

    pub(crate) fn set_soft_limits(&mut self, limits: NeedleSoftLimits) {
        self.soft_limits = limits;
    }

    fn sync_target_range_from_bench(
        &mut self,
        bench: &BenchInstrumentsUpdate,
        calibration: Option<&NeedleCalibration>,
    ) {
        let scope_readback = bench
            .scope_snapshot
            .as_ref()
            .map(ScopeReadback::from_snapshot)
            .unwrap_or_default();
        let range = NeedleTravelRange::derive(calibration, &scope_readback, self.soft_limits);
        self.state.apply(NeedleAction::SyncTargetRange(range));
    }

    pub(crate) fn should_request_lvdt(
        &self,
        bench_updated_unix_ms: u64,
        signature: &crate::needle_model::BenchRequestSignature,
    ) -> bool {
        self.state
            .should_request_lvdt(bench_updated_unix_ms, signature)
    }

    pub(crate) fn record_lvdt_request(
        &mut self,
        bench_updated_unix_ms: u64,
        signature: crate::needle_model::BenchRequestSignature,
        result: Result<(), LvdtRequestError>,
    ) {
        self.state
            .record_lvdt_request(bench_updated_unix_ms, signature, result);
    }

    pub(crate) fn request_error(&self) -> Option<&str> {
        self.state.request_error()
    }

    pub(crate) fn draft_calibration(
        &self,
        calibrated_unix_ms: u64,
    ) -> Result<NeedleCalibration, NeedleCalibrationError> {
        self.state.draft_calibration(calibrated_unix_ms)
    }

    pub(crate) fn calibration_drag_slot(&self) -> Option<CaptureSlot> {
        self.state.calibration_drag_slot()
    }

    pub(crate) fn begin_separation_edit(&mut self) {
        self.separation_editor = SeparationEditor::Open {
            input: None,
            subscription: None,
        };
    }

    pub(crate) fn end_separation_edit(&mut self) {
        self.separation_editor = SeparationEditor::Closed;
    }

    pub(crate) fn separation_editing(&self) -> bool {
        matches!(self.separation_editor, SeparationEditor::Open { .. })
    }

    pub(crate) fn separation_input(&self) -> Option<Entity<ContextTextInput>> {
        match &self.separation_editor {
            SeparationEditor::Closed => None,
            SeparationEditor::Open { input, .. } => input.clone(),
        }
    }

    pub(crate) fn set_separation_input(
        &mut self,
        input: Entity<ContextTextInput>,
        subscription: Subscription,
    ) {
        if let SeparationEditor::Open {
            input: slot,
            subscription: subscription_slot,
        } = &mut self.separation_editor
        {
            *slot = Some(input);
            *subscription_slot = Some(subscription);
        }
    }

    pub(crate) fn prepare_ui(
        needle_state: &Rc<RefCell<NeedleViewState>>,
        cx: &mut Context<'_, CaptureWindow>,
    ) -> bool {
        let mut changed = false;
        if needle_state.borrow().mechanics_focus.is_none() {
            let focus = cx.focus_handle();
            let mut state = needle_state.borrow_mut();
            if state.mechanics_focus.is_none() {
                state.mechanics_focus = Some(focus);
                changed = true;
            }
        }
        let initial_separation = {
            let state = needle_state.borrow();
            if state.separation_editing() && state.separation_input().is_none() {
                Some(format!("{:.3}", state.separation_mm()))
            } else {
                None
            }
        };
        if let Some(initial) = initial_separation {
            let input = cx.new(|cx| ContextTextInput::new("Separation in mm", initial, cx));
            let subscription = subscribe_separation_input(&input, Rc::clone(needle_state), cx);
            let mut state = needle_state.borrow_mut();
            if state.separation_editing() && state.separation_input().is_none() {
                state.set_separation_input(input, subscription);
                changed = true;
            }
        }
        changed
    }

    pub(crate) fn begin_separation_edit_with_input(
        needle_state: &Rc<RefCell<NeedleViewState>>,
        cx: &mut Context<'_, CaptureWindow>,
    ) {
        needle_state
            .borrow_mut()
            .apply(NeedleAction::BeginSeparationEdit);
        Self::prepare_ui(needle_state, cx);
    }

    pub(crate) fn mechanics_focus(&self) -> Option<FocusHandle> {
        self.mechanics_focus.clone()
    }

    pub(crate) fn target_mm(&self) -> f64 {
        self.state.target_mm()
    }

    pub(crate) fn target_dragging(&self) -> bool {
        self.state.target_dragging()
    }

    pub(crate) fn set_notice(&mut self, notice: NeedleNotice) {
        self.state.set_notice(notice);
    }

    pub(crate) fn history(&self) -> &LvdtHistory {
        self.state.history()
    }

    pub(crate) fn envelope(&self) -> StrokeEnvelope {
        self.state.envelope()
    }

    pub(crate) fn capture_a(&self) -> Option<CalibrationPoint> {
        self.state.capture_a()
    }

    pub(crate) fn capture_b(&self) -> Option<CalibrationPoint> {
        self.state.capture_b()
    }

    pub(crate) fn direction(&self) -> CalibrationDirection {
        self.state.direction()
    }

    pub(crate) fn separation_mm(&self) -> f64 {
        self.state.separation_mm()
    }
}

fn subscribe_separation_input(
    input: &Entity<ContextTextInput>,
    needle_state: Rc<RefCell<NeedleViewState>>,
    cx: &mut Context<'_, CaptureWindow>,
) -> Subscription {
    let input_for_submit = input.clone();
    cx.subscribe(
        input,
        move |_this, _, event: &ContextTextInputEvent, cx: &mut Context<'_, CaptureWindow>| {
            match event {
                ContextTextInputEvent::Submit(text) => {
                    match parse_calibration_separation_mm(text) {
                        Ok(mm) => {
                            let mut state = needle_state.borrow_mut();
                            state.apply(NeedleAction::SetSeparationMm(mm));
                            state.apply(NeedleAction::EndSeparationEdit);
                            state.apply(NeedleAction::SetNotice(NeedleNotice::info(format!(
                                "Separation set to {mm:.3} mm."
                            ))));
                            input_for_submit.update(cx, |input, cx| {
                                input.set_error(None, cx);
                            });
                        }
                        Err(error) => {
                            let message = error.to_string();
                            needle_state.borrow_mut().apply(NeedleAction::SetNotice(
                                NeedleNotice::danger(message.clone()),
                            ));
                            input_for_submit.update(cx, |input, cx| {
                                input.set_error(Some(message), cx);
                            });
                        }
                    }
                }
                ContextTextInputEvent::Cancel => {
                    input_for_submit.update(cx, |input, cx| {
                        input.set_error(None, cx);
                    });
                    let mut state = needle_state.borrow_mut();
                    state.apply(NeedleAction::EndSeparationEdit);
                    state.apply(NeedleAction::SetNotice(NeedleNotice::info(
                        "Separation edit cancelled.",
                    )));
                }
            }
            cx.notify();
        },
    )
}

fn channel_segment_id(channel: ScopeChannel) -> &'static str {
    match channel {
        ScopeChannel::One => "needle-channel-ch1",
        ScopeChannel::Two => "needle-channel-ch2",
        ScopeChannel::Three => "needle-channel-ch3",
        ScopeChannel::Four => "needle-channel-ch4",
    }
}

fn read_button_spec(channel: ScopeChannel) -> ActionButtonSpec {
    match channel {
        ScopeChannel::One => ActionButtonSpec {
            id: "needle-read-ch3",
            label: "Read CH1",
            description: "Request a fresh CH1 LVDT measurement from the oscilloscope.",
            emphasis: ActionEmphasis::Secondary,
        },
        ScopeChannel::Two => ActionButtonSpec {
            id: "needle-read-ch3",
            label: "Read CH2",
            description: "Request a fresh CH2 LVDT measurement from the oscilloscope.",
            emphasis: ActionEmphasis::Secondary,
        },
        ScopeChannel::Three => ActionButtonSpec {
            id: "needle-read-ch3",
            label: "Read CH3",
            description: "Request a fresh CH3 LVDT measurement from the oscilloscope.",
            emphasis: ActionEmphasis::Secondary,
        },
        ScopeChannel::Four => ActionButtonSpec {
            id: "needle-read-ch3",
            label: "Read CH4",
            description: "Request a fresh CH4 LVDT measurement from the oscilloscope.",
            emphasis: ActionEmphasis::Secondary,
        },
    }
}

fn freeze_tone_color(tone: FreezeTone, p: Palette) -> u32 {
    match tone {
        FreezeTone::Success => p.success,
        FreezeTone::Warning => p.warning,
        FreezeTone::Danger => p.danger,
        FreezeTone::Secondary => p.secondary,
    }
}

pub(crate) fn render_needle_pane(
    needle_state: Rc<RefCell<NeedleViewState>>,
    bench: &BenchInstrumentsUpdate,
    preferences: &Settings,
    amplifier_power: ShakerAmplifierPower,
    p: Palette,
    cx: &mut Context<'_, CaptureWindow>,
) -> Stateful<Div> {
    let calibration = preferences.needle_calibration().cloned();
    let limits = preferences.needle_soft_limits();
    let selected_channel = preferences.needle_scope_channel();
    let preset = preferences.bench_preset();
    let wavegen_readback = bench
        .wavegen_snapshot
        .as_ref()
        .map(WavegenReadback::from_snapshot)
        .unwrap_or_default();
    let scope_readback = bench
        .scope_snapshot
        .as_ref()
        .map(ScopeReadback::from_snapshot)
        .unwrap_or_default();
    let waveform = AppliedWaveform::derive(&wavegen_readback, &preset.wavegen);
    let window_seconds = plot_window_seconds(&waveform, &scope_readback);
    let duration_ms = (window_seconds * 1_000.0).round().clamp(1.0, 60_000.0) as u64;
    let now_unix_ms = native_instruments::now_unix_ms();
    let usable_range = NeedleTravelRange::derive(calibration.as_ref(), &scope_readback, limits);
    let mechanics_focus = needle_state.borrow().mechanics_focus();
    let reading_matches_channel = bench.lvdt_channel == selected_channel;
    let effective_reading = if reading_matches_channel {
        bench.lvdt.clone()
    } else {
        LvdtReading::Failed {
            message: format!("Waiting for {} reading.", selected_channel.label()),
            measured_unix_ms: 0,
        }
    };
    let motion = resolve_motion(
        &effective_reading,
        calibration.as_ref(),
        limits,
        &waveform,
        now_unix_ms,
    );
    let (
        envelope,
        exploded,
        direction,
        separation_mm,
        separation_editing,
        capture_a,
        capture_b,
        target_mm,
        target_dragging,
        notice,
        request_error,
    ) = {
        let state = needle_state.borrow();
        let separation_editing = state.separation_editing();
        (
            state.envelope(),
            state.is_exploded(),
            state.direction(),
            state.separation_mm(),
            separation_editing,
            state.capture_a(),
            state.capture_b(),
            state.target_mm(),
            state.target_dragging(),
            state.pure_state().notice(),
            state.request_error().map(str::to_owned),
        )
    };
    let live_measurement = match &effective_reading {
        LvdtReading::Measured {
            mean_voltage_v,
            peak_to_peak_voltage_v,
            ..
        } => Some((*mean_voltage_v, *peak_to_peak_voltage_v)),
        LvdtReading::Unknown | LvdtReading::Failed { .. } => None,
    };
    let live_capture = match &effective_reading {
        LvdtReading::Measured {
            mean_voltage_v,
            measured_unix_ms,
            ..
        } if mean_voltage_v.is_finite() => Some(CapturedVoltage {
            mean_voltage_v: *mean_voltage_v,
            measured_unix_ms: *measured_unix_ms,
        }),
        _ => None,
    };
    let live_voltage_v = live_measurement.map(|(mean, _)| mean);
    let live_peak_to_peak_v = live_measurement.and_then(|(_, peak_to_peak)| peak_to_peak);
    let proximity = motion_limit_proximity(&motion, &envelope, limits, motion.center_mm());
    let point_a = capture_a;
    let point_b = capture_b;
    let (candidate, candidate_error) =
        match needle_state.borrow().draft_calibration(now_unix_ms.max(1)) {
            Ok(calibration) => (Some(calibration), None),
            Err(NeedleCalibrationError::PointAMissing { .. })
            | Err(NeedleCalibrationError::PointBMissing { .. }) => (None, None),
            Err(error) => (None, Some(error.to_string())),
        };
    let separation_input = if separation_editing {
        needle_state.borrow().separation_input()
    } else {
        None
    };

    let channel_label = selected_channel.label();
    let read_click_state = needle_state.clone();
    let read_button = design_controls::action_button(
        read_button_spec(selected_channel),
        p,
        move |this, cx| {
            let result = this
                .supervisor
                .request_lvdt_measurement(selected_channel)
                .map_err(LvdtRequestError::rejected);
            read_click_state
                .borrow_mut()
                .apply(NeedleAction::ManualRequest(result));
            cx.notify();
        },
        &*cx,
    );

    let mut channel_choices = Vec::new();
    for channel in ScopeChannel::ALL {
        let channel_click_state = needle_state.clone();
        channel_choices.push(design_controls::segmented_choice(
            channel_segment_id(channel),
            channel.label().to_owned(),
            format!("Select {} for the LVDT reading.", channel.label()),
            p,
            channel == selected_channel,
            move |this, cx| {
                channel_click_state
                    .borrow_mut()
                    .apply(NeedleAction::SelectChannel(channel));
                this.set_needle_scope_channel(channel, cx);
                cx.notify();
            },
            &*cx,
        ));
    }
    let channel_selector = div()
        .flex()
        .items_center()
        .gap_1()
        .child(
            div()
                .text_size(rems(ui_design::CAPTION_TEXT_REM))
                .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                .text_color(rgb(p.secondary))
                .child("LVDT"),
        )
        .child(design_controls::segmented_control(
            "needle-channel-selector",
            "LVDT oscilloscope channel",
            p,
            channel_choices,
        ));

    let toggle_click_state = needle_state.clone();
    let exploded_toggle = div()
        .flex_none()
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .text_size(rems(ui_design::CAPTION_TEXT_REM))
                .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                .text_color(rgb(p.secondary))
                .child("Exploded View"),
        )
        .child(design_controls::toggle_switch(
            "needle-view-exploded-toggle",
            "Exploded View",
            "Show drive, amplifier, mechanics and LVDT panes separately",
            p,
            exploded,
            move |_this, cx| {
                toggle_click_state
                    .borrow_mut()
                    .apply(NeedleAction::ToggleExploded);
                cx.notify();
            },
            &*cx,
        ));

    let freeze_badge = freeze_indicator(
        reading_matches_channel,
        &motion,
        live_measurement.is_some(),
        channel_label,
    );

    let calibration_summary = match calibration.as_ref() {
        Some(calibration) => format!(
            "{channel_label} calibrated {}. Zero {:.6} V. Slope {:.6} V/mm.",
            format_unix_ms_utc(calibration.calibrated_unix_ms),
            calibration.zero_voltage_v,
            calibration.volts_per_mm
        ),
        None => format!("{channel_label} uncalibrated. Travel and mm locked."),
    };

    let controls_pane = design_controls::pane("needle-controls-pane", "Needle controls", p)
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_2()
        .px_3()
        .py_3()
        .child(
            div()
                .min_w_0()
                .flex_1()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(rems(ui_design::BODY_TEXT_REM))
                        .line_height(rems(ui_design::BODY_LINE_HEIGHT_REM))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.text))
                        .child("Shaker drive and needle travel"),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(design_controls::status_badge(
                            "needle-freeze-indicator",
                            freeze_badge.label,
                            freeze_tone_color(freeze_badge.tone, p),
                        ))
                        .child(
                            div()
                                .min_w_0()
                                .whitespace_normal()
                                .text_size(rems(ui_design::CAPTION_TEXT_REM))
                                .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                                .text_color(rgb(p.secondary))
                                .child(calibration_summary),
                        ),
                ),
        )
        .child(
            div()
                .flex_none()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_3()
                .child(channel_selector)
                .child(read_button)
                .child(exploded_toggle),
        )
        .child({
            let scope = preset.scope;
            let scope_readout = div()
                .min_w_0()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_size(rems(ui_design::CAPTION_TEXT_REM))
                        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                        .text_color(rgb(p.secondary))
                        .child(format!(
                            "Scope CH4 {:.3} V/div · {:.3} s/div",
                            scope.ch4_scale_v_per_div, scope.timebase_scale_s_per_div
                        )),
                )
                .child(
                    design_controls::control_button(
                        ControlButtonSpec {
                            id: "needle-scope-scale-out",
                            label: "CH4 −",
                            description: Some(
                                "Zoom out on scope CH4 by increasing volts per division.",
                            ),
                            tone: ButtonTone::Secondary,
                        },
                        p,
                        |this, cx| {
                            this.adjust_needle_scope_zoom(ScopeZoomAxis::VerticalScale, false, cx)
                        },
                        &*cx,
                    ),
                )
                .child(
                    design_controls::control_button(
                        ControlButtonSpec {
                            id: "needle-scope-scale-in",
                            label: "CH4 +",
                            description: Some(
                                "Zoom in on scope CH4 by decreasing volts per division.",
                            ),
                            tone: ButtonTone::Secondary,
                        },
                        p,
                        |this, cx| {
                            this.adjust_needle_scope_zoom(ScopeZoomAxis::VerticalScale, true, cx)
                        },
                        &*cx,
                    ),
                )
                .child(
                    design_controls::control_button(
                        ControlButtonSpec {
                            id: "needle-scope-time-out",
                            label: "Time −",
                            description: Some(
                                "Zoom out on the scope timebase by increasing seconds per division.",
                            ),
                            tone: ButtonTone::Secondary,
                        },
                        p,
                        |this, cx| {
                            this.adjust_needle_scope_zoom(ScopeZoomAxis::Timebase, false, cx)
                        },
                        &*cx,
                    ),
                )
                .child(
                    design_controls::control_button(
                        ControlButtonSpec {
                            id: "needle-scope-time-in",
                            label: "Time +",
                            description: Some(
                                "Zoom in on the scope timebase by decreasing seconds per division.",
                            ),
                            tone: ButtonTone::Secondary,
                        },
                        p,
                        |this, cx| {
                            this.adjust_needle_scope_zoom(ScopeZoomAxis::Timebase, true, cx)
                        },
                        &*cx,
                    ),
                );
            let amplifier_on = amplifier_power.is_on();
            let amplifier_badge_color = if amplifier_on { p.success } else { p.warning };
            let amplifier_control = div()
                .min_w_0()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_size(rems(ui_design::CAPTION_TEXT_REM))
                        .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                        .text_color(rgb(p.secondary))
                        .child("Power amp"),
                )
                .child(design_controls::status_badge(
                    "needle-shaker-amplifier-status",
                    amplifier_power.label(),
                    amplifier_badge_color,
                ))
                .child(design_controls::toggle_switch(
                    "needle-shaker-amplifier-toggle",
                    "Shaker power amplifier",
                    "Mark the external power amplifier ON after confirming it is switched on",
                    p,
                    amplifier_on,
                    move |this, cx| this.toggle_shaker_amplifier_power(cx),
                    &*cx,
                ));
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_3()
                .child(scope_readout)
                .child(amplifier_control)
        })
        .child({
            let amplifier_on = amplifier_power.is_on();
            let armed = waveform.output_on == Some(true);
            let (color, text) = if !amplifier_on {
                (
                    p.warning,
                    "Power amplifier OFF: no drive current reaches the shaker needle. Switch the external amplifier ON and confirm live travel before calibration or recording.".to_owned(),
                )
            } else if armed
                && live_peak_to_peak_v.is_some_and(|peak_to_peak| peak_to_peak.abs() < 0.002)
            {
                (
                    p.warning,
                    format!(
                        "Power amplifier marked ON, but {channel_label} shows no drive response while the 33521A output is armed. Check amplifier gain, mains power and cables."
                    ),
                )
            } else {
                (
                    p.success,
                    format!(
                        "Power amplifier marked ON (operator check). Confirm live {channel_label} travel and smooth needle motion."
                    ),
                )
            };
            div()
                .id("needle-shaker-amplifier-detail")
                .debug_selector(|| "needle-shaker-amplifier-detail".to_owned())
                .w_full()
                .min_w_0()
                .whitespace_normal()
                .text_size(rems(ui_design::CAPTION_TEXT_REM))
                .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                .text_color(rgb(color))
                .child(text)
        });

    let mut request_actions = Vec::new();
    if request_error.is_some() {
        request_actions.push(
            design_controls::action_button(
                ActionButtonSpec {
                    id: "needle-request-scope",
                    label: "Apply Scope Settings",
                    description: "Connect and configure the oscilloscope for LVDT measurements.",
                    emphasis: ActionEmphasis::Secondary,
                },
                p,
                |this, cx| {
                    this.apply_bench_instrument(BenchInstrumentTargets::ScopeOnly, cx);
                },
                &*cx,
            )
            .into_any_element(),
        );
    }
    let request_alert = request_error.map(|error| {
        design_controls::alert(
            "needle-request-alert",
            AlertState::warning(format!("{channel_label} measurement unavailable"), error)
                .with_detail("Apply Scope Settings to connect the oscilloscope, then retry."),
            p,
            Vec::new(),
            request_actions,
        )
    });

    let paint_state = NeedlePaintState {
        channel: selected_channel,
        motion: motion.clone(),
        waveform: waveform.clone(),
        calibration: calibration.clone(),
        limits,
        usable_range,
        envelope,
        proximity,
        window_seconds,
        target_mm,
        target_dragging,
    };

    let mechanics_pane = render_mechanics_pane(
        &paint_state,
        needle_state.clone(),
        mechanics_focus,
        duration_ms,
        p,
        cx,
    );

    let calibration_section = render_calibration_section(
        &CalibrationSectionState {
            channel: selected_channel,
            calibration: calibration.clone(),
            candidate: candidate.clone(),
            direction,
            separation_mm,
            separation_editing,
            point_a,
            point_b,
            usable_range,
            live_voltage_v,
            live_peak_to_peak_v,
            live_capture,
            notice,
            candidate_error,
            view_state: needle_state.clone(),
            input: separation_input,
            dragging: needle_state.borrow().calibration_drag_slot(),
        },
        p,
        cx,
    );

    let mut scroll = div()
        .id("needle-scroll")
        .debug_selector(|| "needle-scroll".to_owned())
        .w_full()
        .min_w_0()
        .min_h_0()
        .flex_1()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(rems(ui_design::RAIL_SECTION_GAP_REM))
        .child(controls_pane)
        .when_some(request_alert, |column, alert| column.child(alert));

    if exploded {
        scroll = scroll
            .child(render_drive_pane(
                &wavegen_readback,
                &waveform,
                &preset.wavegen,
                paint_state.window_seconds,
                duration_ms,
                p,
            ))
            .child(render_amplifier_pane(&scope_readback, &waveform, p))
            .child(mechanics_pane)
            .child(render_lvdt_pane(
                &paint_state,
                needle_state.clone(),
                calibration_summary_for_pane(selected_channel, calibration.as_ref()),
                duration_ms,
                calibration_section,
                p,
            ));
    } else {
        scroll = scroll
            .child(mechanics_pane)
            .child(render_combined_waveform_pane(
                &paint_state,
                &scope_readback,
                needle_state.clone(),
                duration_ms,
                p,
            ))
            .child(
                design_controls::titled_pane(
                    "needle-calibration-pane",
                    "LVDT signal and calibration",
                    design_controls::card_title(format!(
                        "LVDT {} signal and calibration",
                        selected_channel.label()
                    )),
                    p,
                )
                .child(calibration_section),
            );
    }

    div()
        .id("needle-view")
        .debug_selector(|| "needle-view".to_owned())
        .role(Role::Group)
        .aria_label("Needle and LVDT view")
        .w_full()
        .min_w_0()
        .min_h_0()
        .flex_1()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(scroll)
}

fn render_mechanics_pane(
    paint_state: &NeedlePaintState,
    needle_state: Rc<RefCell<NeedleViewState>>,
    focus_handle: Option<FocusHandle>,
    duration_ms: u64,
    p: Palette,
    cx: &mut Context<'_, CaptureWindow>,
) -> Stateful<Div> {
    let motion = &paint_state.motion;
    let limits = paint_state.limits;
    let range = paint_state.usable_range;
    let envelope = paint_state.envelope;
    let proximity = paint_state.proximity;
    let channel_label = paint_state.channel.label();
    let current_travel = if !motion.has_mm_travel() {
        match motion.raw_mean_voltage_v() {
            Some(voltage) => format!("Raw {channel_label} {}", format_voltage(voltage)),
            None => "Unavailable".to_owned(),
        }
    } else if motion.measured() {
        format_mm(motion.center_mm())
    } else {
        format!("Estimate {:.3} mm", motion.amplitude_mm())
    };
    let target_text = if range.calibrated {
        format_mm(paint_state.target_mm)
    } else {
        "Locked · uncalibrated".to_owned()
    };
    let peak_extension = envelope
        .peak_extension_mm()
        .map(format_mm)
        .unwrap_or_else(|| "Unavailable".to_owned());
    let peak_retraction = envelope
        .peak_retraction_mm()
        .map(format_mm)
        .unwrap_or_else(|| "Unavailable".to_owned());
    let peak_to_peak = envelope
        .peak_to_peak_mm()
        .map(|value| format!("{value:.3} mm"))
        .unwrap_or_else(|| "Unavailable".to_owned());
    let rail_color = limit_color(proximity, p);
    let range_summary = target_range_summary(&range);
    let target_hint = if range.calibrated {
        format!(
            "Drag needle ball or shaft, or use ←/→ to move target. Range {} to {}.",
            format_rail_mm(range.min_mm),
            format_rail_mm(range.max_mm)
        )
    } else {
        format!(
            "{} target locked until calibrated. Drag A and B in the LVDT graph.",
            channel_label
        )
    };
    let limit_alert = match proximity {
        LimitProximity::Exceeded => Some(design_controls::alert(
            "needle-limit-alert",
            AlertState::danger(
                "Soft limit exceeded",
                "Needle travel exceeded the soft limits. Reduce drive amplitude or reposition the needle.",
            ),
            p,
            Vec::new(),
            Vec::new(),
        )),
        LimitProximity::Approaching => Some(
            div()
                .id("needle-limit-warning")
                .debug_selector(|| "needle-limit-warning".to_owned())
                .role(Role::Status)
                .w_full()
                .min_w_0()
                .px_3()
                .py_2()
                .rounded_md()
                .bg(rgb(p.warning).opacity(0.12))
                .text_size(rems(ui_design::CAPTION_TEXT_REM))
                .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                .text_color(rgb(p.warning))
                .child("Travel is approaching the soft limit. Reduce drive amplitude or reposition the needle."),
        ),
        LimitProximity::Safe | LimitProximity::Unknown => None,
    };

    design_controls::titled_pane(
        "needle-mechanics-pane",
        "Shaker and needle mechanics",
        design_controls::card_title("Shaker and needle mechanics"),
        p,
    )
    .child(
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_wrap()
            .items_stretch()
            .gap(rems(ui_design::NEEDLE_METRIC_ROW_GAP_REM))
            .child(metric_tile(
                "needle-current-travel",
                "Current travel",
                current_travel,
                p,
            ))
            .child(metric_tile(
                "needle-target-displacement",
                "Target displacement",
                target_text,
                p,
            ))
            .child(metric_tile(
                "needle-peak-extension",
                "Peak extension",
                peak_extension,
                p,
            ))
            .child(metric_tile(
                "needle-peak-retraction",
                "Peak retraction",
                peak_retraction,
                p,
            ))
            .child(metric_tile(
                "needle-peak-to-peak",
                "Peak-to-peak stroke",
                peak_to_peak,
                p,
            )),
    )
    .child(
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .px_1()
            .child(
                div()
                    .id("needle-soft-limit-min")
                    .debug_selector(|| "needle-soft-limit-min".to_owned())
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_size(rems(ui_design::CAPTION_TEXT_REM))
                    .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                    .text_color(rgb(p.secondary))
                    .child("Soft min")
                    .child(
                        div()
                            .font_family(ui_design::METRIC_FONT_FAMILY)
                            .text_color(rgb(rail_color))
                            .child(format_rail_mm(limits.min_mm)),
                    ),
            )
            .child(
                div()
                    .text_size(rems(ui_design::CAPTION_TEXT_REM))
                    .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                    .text_color(rgb(limit_color(proximity, p)))
                    .child(proximity.label()),
            )
            .child(
                div()
                    .id("needle-soft-limit-max")
                    .debug_selector(|| "needle-soft-limit-max".to_owned())
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_size(rems(ui_design::CAPTION_TEXT_REM))
                    .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                    .text_color(rgb(p.secondary))
                    .child("Soft max")
                    .child(
                        div()
                            .font_family(ui_design::METRIC_FONT_FAMILY)
                            .text_color(rgb(rail_color))
                            .child(format_rail_mm(limits.max_mm)),
                    ),
            ),
    )
    .child(
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .px_1()
            .child(
                div()
                    .id("needle-usable-range-min")
                    .debug_selector(|| "needle-usable-range-min".to_owned())
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_size(rems(ui_design::CAPTION_TEXT_REM))
                    .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                    .text_color(rgb(p.secondary))
                    .child("Target min")
                    .child(
                        div()
                            .font_family(ui_design::METRIC_FONT_FAMILY)
                            .text_color(rgb(p.accent))
                            .child(if range.calibrated {
                                format_rail_mm(range.min_mm)
                            } else {
                                "locked".to_owned()
                            }),
                    ),
            )
            .child(
                div()
                    .id("needle-range-source")
                    .debug_selector(|| "needle-range-source".to_owned())
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(rems(ui_design::CAPTION_TEXT_REM))
                    .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                    .text_color(rgb(p.secondary))
                    .child(range_summary),
            )
            .child(
                div()
                    .id("needle-usable-range-max")
                    .debug_selector(|| "needle-usable-range-max".to_owned())
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_size(rems(ui_design::CAPTION_TEXT_REM))
                    .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                    .text_color(rgb(p.secondary))
                    .child("Target max")
                    .child(
                        div()
                            .font_family(ui_design::METRIC_FONT_FAMILY)
                            .text_color(rgb(p.accent))
                            .child(if range.calibrated {
                                format_rail_mm(range.max_mm)
                            } else {
                                "locked".to_owned()
                            }),
                    ),
            ),
    )
    .when_some(limit_alert, |pane, alert| pane.child(alert))
    .child(interactive_needle_canvas(
        "needle-canvas",
        "needle-mechanics-animation",
        duration_ms,
        paint_state.clone(),
        needle_state,
        focus_handle,
        p,
        cx,
    ))
    .child(
        div()
            .id("needle-target-hint")
            .debug_selector(|| "needle-target-hint".to_owned())
            .w_full()
            .min_w_0()
            .whitespace_normal()
            .px_1()
            .text_size(rems(ui_design::CAPTION_TEXT_REM))
            .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
            .text_color(rgb(p.secondary))
            .child(target_hint),
    )
}

#[allow(clippy::too_many_arguments)]
fn interactive_needle_canvas(
    debug_id: &'static str,
    animation_id: &'static str,
    duration_ms: u64,
    paint_state: NeedlePaintState,
    needle_state: Rc<RefCell<NeedleViewState>>,
    focus_handle: Option<FocusHandle>,
    p: Palette,
    cx: &mut Context<'_, CaptureWindow>,
) -> AnyElement {
    let phase = Rc::new(Cell::new(0.0_f32));
    let phase_for_paint = phase.clone();
    let state_for_paint = paint_state.clone();
    let geometry = Rc::new(Cell::new(super::needle_plot::MechanicsGeometry::default()));
    let range = paint_state.usable_range;
    let channel = paint_state.channel;
    let cursor = if !range.calibrated {
        CursorStyle::OperationNotAllowed
    } else if paint_state.target_dragging {
        CursorStyle::ClosedHand
    } else {
        CursorStyle::OpenHand
    };
    let aria_value = if range.calibrated {
        format_mm(paint_state.target_mm)
    } else {
        "Locked until calibrated".to_owned()
    };
    let geometry_for_prepaint = geometry.clone();
    let geometry_for_down = geometry.clone();
    let geometry_for_move = geometry.clone();
    let state_for_down = needle_state.clone();
    let state_for_move = needle_state.clone();
    let state_for_up = needle_state.clone();
    let state_for_up_out = needle_state.clone();
    let state_for_key = needle_state.clone();
    let focus_for_down = focus_handle.clone();
    let mut canvas_element = div()
        .id(gpui::ElementId::Name(debug_id.into()))
        .debug_selector(move || debug_id.to_owned())
        .role(Role::Group)
        .aria_label(format!("Shaker and needle target for {}", channel.label()))
        .aria_value(aria_value)
        .aria_description(
            "Drag the needle assembly or use the left and right arrow keys to move the target displacement handle within the calibrated range.",
        );
    if let Some(focus_handle) = focus_handle.as_ref() {
        canvas_element = canvas_element.track_focus(focus_handle);
    }
    let canvas_element = canvas_element
        .tab_index(0)
        .tab_stop(true)
        .focus_visible(|style| style.border_color(rgb(p.accent)))
        .relative()
        .w_full()
        .min_w_0()
        .h(rems(ui_design::NEEDLE_CANVAS_HEIGHT_REM))
        .rounded_md()
        .border(rems(ui_design::HAIRLINE_REM))
        .border_color(rgb(p.border).opacity(0.6))
        .bg(rgb(p.inset))
        .overflow_hidden()
        .cursor(cursor)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |_this, event: &MouseDownEvent, window, cx| {
                if let Some(focus) = focus_for_down.as_ref() {
                    window.focus(focus, cx);
                }
                let fraction = geometry_for_down
                    .get()
                    .axis_fraction_at(f32::from(event.position.x));
                let changed = {
                    let mut state = state_for_down.borrow_mut();
                    if range.calibrated {
                        state.apply(NeedleAction::BeginTargetDrag {
                            axis_fraction: fraction,
                            range,
                        })
                    } else {
                        state.apply(NeedleAction::SetNotice(NeedleNotice::warning(format!(
                            "Calibrate LVDT {} before setting a target in mm.",
                            channel.label()
                        ))));
                        false
                    }
                };
                if changed || !range.calibrated {
                    cx.notify();
                }
            }),
        )
        .on_mouse_move(cx.listener(move |_this, event: &MouseMoveEvent, _, cx| {
            if !event.dragging() {
                return;
            }
            let fraction = geometry_for_move
                .get()
                .axis_fraction_at(f32::from(event.position.x));
            let changed = {
                let mut state = state_for_move.borrow_mut();
                state.apply(NeedleAction::UpdateTargetDrag {
                    axis_fraction: fraction,
                    range,
                })
            };
            if changed {
                cx.notify();
            }
        }))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(move |_this, _: &MouseUpEvent, _, cx| {
                let changed = {
                    let mut state = state_for_up.borrow_mut();
                    state.apply(NeedleAction::FinishTargetDrag)
                };
                if changed {
                    cx.notify();
                }
            }),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(move |_this, _: &MouseUpEvent, _, cx| {
                let changed = {
                    let mut state = state_for_up_out.borrow_mut();
                    state.apply(NeedleAction::FinishTargetDrag)
                };
                if changed {
                    cx.notify();
                }
            }),
        )
        .on_key_down(
            cx.listener(move |_this, event: &gpui::KeyDownEvent, _, cx| {
                if event.is_held {
                    return;
                }
                let (changed, locked) = {
                    let mut state = state_for_key.borrow_mut();
                    let action = match event.keystroke.key.as_str() {
                        "left" => NeedleAction::NudgeTarget {
                            delta_mm: -TARGET_NUDGE_STEP_MM,
                            range,
                        },
                        "right" => NeedleAction::NudgeTarget {
                            delta_mm: TARGET_NUDGE_STEP_MM,
                            range,
                        },
                        "home" => NeedleAction::SetTargetMm { mm: 0.0, range },
                        _ => return,
                    };
                    let changed = state.apply(action);
                    let locked = !changed && !range.calibrated;
                    if locked {
                        state.apply(NeedleAction::SetNotice(NeedleNotice::warning(format!(
                            "Calibrate LVDT {} before setting a target in mm.",
                            channel.label()
                        ))));
                    }
                    (changed, locked)
                };
                if changed || locked {
                    cx.notify();
                }
            }),
        )
        .child(
            canvas(
                move |bounds, window, _| {
                    let measured = measure_mechanics_geometry(bounds, window);
                    geometry_for_prepaint.set(measured);
                    measured
                },
                move |_bounds, geometry, window, _cx| {
                    paint_needle_mechanism(
                        geometry,
                        window,
                        &state_for_paint,
                        phase_for_paint.get(),
                        p,
                    );
                },
            )
            .absolute()
            .size_full(),
        );
    canvas_element
        .with_animation(
            animation_id,
            animation_for(duration_ms),
            move |element, delta| {
                phase.set(delta);
                element
            },
        )
        .into_any_element()
}

fn render_combined_waveform_pane(
    paint_state: &NeedlePaintState,
    scope_readback: &ScopeReadback,
    needle_state: Rc<RefCell<NeedleViewState>>,
    duration_ms: u64,
    p: Palette,
) -> Stateful<Div> {
    let now_unix_ms = native_instruments::now_unix_ms();
    let window_ms = (paint_state.window_seconds * 1_000.0).max(1.0);
    let start_ms = now_unix_ms as f64 - window_ms;
    let lvdt_trace = {
        let needle = needle_state.borrow();
        collect_lvdt_trace(
            needle.history(),
            paint_state.calibration.as_ref(),
            start_ms,
            window_ms,
        )
    };
    let plot_state = CombinedPlotState {
        channel: paint_state.channel,
        waveform: paint_state.waveform.clone(),
        motion: paint_state.motion.clone(),
        calibration: paint_state.calibration.clone(),
        limits: paint_state.limits,
        window_seconds: paint_state.window_seconds,
        lvdt_trace,
    };
    let channel_label = plot_state.channel.label();
    let scope_channel_label = ScopeChannel::Four.label();
    let drive_label = match plot_state.waveform.source {
        WaveformSource::ScpiReadback if plot_state.waveform.readback_complete => {
            "Derived drive waveform from 33521A SCPI readback."
        }
        WaveformSource::ScpiReadback => {
            "Derived drive waveform from partial SCPI readback with saved preset fallback."
        }
        WaveformSource::SavedPreset => {
            "Derived drive waveform from saved preset. No SCPI readback."
        }
    };
    let lvdt_label = if let Some(calibration) = plot_state.calibration.as_ref() {
        format!(
            "Measured {channel_label} LVDT converted to mm with saved calibration. Zero {:.6} V. Slope {:.6} V/mm.",
            calibration.zero_voltage_v, calibration.volts_per_mm
        )
    } else {
        format!(
            "Measured {channel_label} LVDT raw mean voltage. Calibration required for mm conversion."
        )
    };
    let ch4_label = if scope_readback.has_ch4_readback() {
        format!(
            "Scope {scope_channel_label} preset readback. Scale {}. Coupling {}. Display {}. Timebase {}.",
            scope_readback
                .ch4_scale_v_per_div
                .map(|value| format!("{value:.3} V/div"))
                .unwrap_or_else(|| "not read".to_owned()),
            scope_readback
                .ch4_coupling
                .clone()
                .unwrap_or_else(|| "not read".to_owned()),
            match scope_readback.ch4_display_on {
                Some(true) => "on",
                Some(false) => "off",
                None => "not read",
            },
            scope_readback
                .timebase_s_per_div
                .map(|value| format!("{value:.4} s/div"))
                .unwrap_or_else(|| "not read".to_owned())
        )
    } else {
        format!(
            "Scope {scope_channel_label} preset readback unavailable. No measured scope trace is drawn."
        )
    };
    let motion = &plot_state.motion;
    let current_measured = if let Some(calibration) = plot_state.calibration.as_ref() {
        match motion.raw_mean_voltage_v() {
            Some(voltage) => match calibration.displacement_mm(voltage) {
                Ok(mm) => format_mm(mm),
                Err(_) => "Unavailable".to_owned(),
            },
            None => "Unavailable".to_owned(),
        }
    } else {
        motion
            .raw_mean_voltage_v()
            .map(format_voltage)
            .unwrap_or_else(|| "Unavailable".to_owned())
    };
    let current_drive = format_voltage(plot_state.waveform.value_at_time_v(0.0));
    let window_caption = format!(
        "Time axis {:.2} s. Playhead and needle animation share one clock.",
        plot_state.window_seconds
    );
    design_controls::titled_pane(
        "needle-waveform-pane",
        "Drive and LVDT waveform",
        design_controls::card_title("Drive and LVDT waveform"),
        p,
    )
    .child(
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_wrap()
            .items_stretch()
            .gap(rems(ui_design::NEEDLE_METRIC_ROW_GAP_REM))
            .child(metric_tile(
                "needle-drive-now",
                "Derived drive",
                current_drive,
                p,
            ))
            .child(metric_tile(
                "needle-lvdt-now",
                measured_channel_label(plot_state.channel, plot_state.calibration.is_none()),
                current_measured,
                p,
            ))
            .child(metric_tile(
                "needle-window-span",
                "Time axis",
                format!("{:.2} s", plot_state.window_seconds),
                p,
            )),
    )
    .child(
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .child(design_controls::legend_entry(drive_label, p.accent, p))
            .child(design_controls::legend_entry(lvdt_label, p.success, p))
            .child(design_controls::legend_entry(ch4_label, p.warning, p)),
    )
    .child(animated_combined_plot_canvas(&plot_state, duration_ms, p))
    .child(
        div()
            .w_full()
            .min_w_0()
            .whitespace_normal()
            .text_size(rems(ui_design::CAPTION_TEXT_REM))
            .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
            .text_color(rgb(p.secondary))
            .child(format!(
                "Applied trace is derived from SCPI readback. {channel_label} trace is measured. Scope CH4 preset settings are readback only."
            ))
            .child(div().child(window_caption)),
    )
}

fn animated_combined_plot_canvas(
    state: &CombinedPlotState,
    duration_ms: u64,
    p: Palette,
) -> AnyElement {
    let phase = Rc::new(Cell::new(0.0_f32));
    let phase_for_paint = phase.clone();
    let state_for_paint = state.clone();
    let canvas_element = div()
        .id("needle-waveform-canvas")
        .debug_selector(|| "needle-waveform-canvas".to_owned())
        .relative()
        .w_full()
        .min_w_0()
        .h(rems(ui_design::NEEDLE_WAVEFORM_HEIGHT_REM))
        .rounded_md()
        .bg(rgb(p.inset))
        .overflow_hidden()
        .child(
            canvas(
                move |_, _, _| {},
                move |bounds, _, window, _cx| {
                    paint_combined_plot(bounds, window, &state_for_paint, phase_for_paint.get(), p);
                },
            )
            .absolute()
            .size_full(),
        );
    canvas_element
        .with_animation(
            "needle-waveform-animation",
            animation_for(duration_ms),
            move |element, delta| {
                phase.set(delta);
                element
            },
        )
        .into_any_element()
}

fn render_drive_pane(
    readback: &WavegenReadback,
    waveform: &AppliedWaveform,
    preset: &native_instruments::WavegenPreset,
    window_seconds: f64,
    duration_ms: u64,
    p: Palette,
) -> Stateful<Div> {
    let function_text = readback
        .function
        .map(|function| function.label().to_owned())
        .unwrap_or_else(|| "Not read back".to_owned());
    let error_queue_text = match readback.error_queue.as_deref() {
        Some(raw) if raw.starts_with("0") || raw.to_ascii_lowercase().contains("no error") => {
            "No reported errors".to_owned()
        }
        Some(_) => "Instrument reported an error".to_owned(),
        None => "Not read back".to_owned(),
    };
    let source_line = match waveform.source {
        WaveformSource::ScpiReadback if waveform.readback_complete => "Live 33521A SCPI readback.",
        WaveformSource::ScpiReadback => "Partial SCPI readback with saved preset fallback.",
        WaveformSource::SavedPreset => "Saved preset only. No SCPI readback.",
    };
    let phase = Rc::new(Cell::new(0.0_f32));
    let phase_for_paint = phase.clone();
    let waveform_for_paint = waveform.clone();
    let canvas_element = div()
        .id("drive-waveform-canvas")
        .debug_selector(|| "drive-waveform-canvas".to_owned())
        .relative()
        .w_full()
        .min_w_0()
        .h(rems(ui_design::NEEDLE_WAVEFORM_HEIGHT_REM))
        .rounded_md()
        .bg(rgb(p.inset))
        .overflow_hidden()
        .child(
            canvas(
                move |_, _, _| {},
                move |bounds, _, window, _cx| {
                    paint_drive_plot(
                        bounds,
                        window,
                        &waveform_for_paint,
                        window_seconds,
                        phase_for_paint.get(),
                        p,
                    );
                },
            )
            .absolute()
            .size_full(),
        );
    let animated_canvas = canvas_element
        .with_animation(
            "drive-waveform-animation",
            animation_for(duration_ms),
            move |element, delta| {
                phase.set(delta);
                element
            },
        )
        .into_any_element();

    design_controls::titled_pane(
        "needle-drive-pane",
        "33521A drive waveform and settings",
        design_controls::card_title("33521A drive waveform and settings"),
        p,
    )
    .child(
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_wrap()
            .items_stretch()
            .gap(rems(ui_design::NEEDLE_METRIC_ROW_GAP_REM))
            .child(metric_tile(
                "needle-drive-function",
                "Function",
                function_text,
                p,
            ))
            .child(metric_tile(
                "needle-drive-frequency",
                "Frequency",
                format_hz(waveform.frequency_hz),
                p,
            ))
            .child(metric_tile(
                "needle-drive-amplitude",
                "Amplitude",
                format!("{:.4} Vpp", waveform.amplitude_vpp),
                p,
            )),
    )
    .child(
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .child(ui_design::label_value_row(
                "Offset",
                format!("{:.4} V", waveform.offset_v),
                p,
            ))
            .child(ui_design::label_value_row(
                "Phase",
                format!("{:.1} deg", waveform.phase_deg),
                p,
            ))
            .child(ui_design::label_value_row(
                "Output",
                match readback.output_on {
                    Some(true) => "On",
                    Some(false) => "Off",
                    None => "Not read back",
                }
                .to_owned(),
                p,
            ))
            .child(ui_design::label_value_row(
                "Sync",
                match readback.sync_on {
                    Some(true) => "On",
                    Some(false) => "Off",
                    None => "Not read back",
                }
                .to_owned(),
                p,
            ))
            .child(ui_design::label_value_row(
                "Error queue",
                error_queue_text,
                p,
            ))
            .child(ui_design::label_value_row(
                "Saved preset",
                preset.summary(),
                p,
            ))
            .child(
                div()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(rems(ui_design::CAPTION_TEXT_REM))
                    .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                    .text_color(rgb(p.secondary))
                    .child(source_line),
            ),
    )
    .child(animated_canvas)
}

fn render_amplifier_pane(
    readback: &ScopeReadback,
    waveform: &AppliedWaveform,
    p: Palette,
) -> Stateful<Div> {
    let value_or_unread =
        |value: Option<String>| value.unwrap_or_else(|| "Not read back".to_owned());
    design_controls::titled_pane(
        "needle-amplifier-pane",
        "Amplifier and scope CH4",
        design_controls::card_title("Amplifier and scope CH4"),
        p,
    )
    .child(
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(p.text))
                    .child("Measured scope CH4 readback"),
            )
            .child(ui_design::label_value_row(
                "Display",
                value_or_unread(readback.ch4_display_on.map(|value| {
                    if value { "On" } else { "Off" }.to_owned()
                })),
                p,
            ))
            .child(ui_design::label_value_row(
                "Scale",
                value_or_unread(readback.ch4_scale_v_per_div.map(|value| {
                    format!("{value:.4} V/div")
                })),
                p,
            ))
            .child(ui_design::label_value_row(
                "Coupling",
                value_or_unread(readback.ch4_coupling.clone()),
                p,
            ))
            .child(ui_design::label_value_row(
                "Timebase",
                value_or_unread(readback.timebase_s_per_div.map(|value| {
                    format!("{value:.4} s/div")
                })),
                p,
            ))
            .child(ui_design::label_value_row(
                "Intensity",
                value_or_unread(readback.waveform_intensity.map(|value| format!("{value}%"))),
                p,
            ))
            .child(ui_design::label_value_row(
                "Labels",
                value_or_unread(readback.labels_on.map(|value| {
                    if value { "On" } else { "Off" }.to_owned()
                })),
                p,
            ))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.text))
                            .child("Commanded drive"),
                    )
                    .child(ui_design::label_value_row(
                        "33521A",
                        format!(
                            "{} {} {:.4} Vpp offset {:.4} V",
                            waveform.function.label(),
                            format_hz(waveform.frequency_hz),
                            waveform.amplitude_vpp,
                            waveform.offset_v
                        ),
                        p,
                    ))
                    .child(
                        div()
                            .min_w_0()
                            .whitespace_normal()
                            .text_size(rems(ui_design::CAPTION_TEXT_REM))
                            .line_height(rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                            .text_color(rgb(p.secondary))
                            .child(format!(
                                "Scope {} waveform samples are not in the bench snapshot. No measured amplifier trace is drawn.",
                                ScopeChannel::Four.label()
                            )),
                    ),
            ),
    )
}

fn render_lvdt_pane(
    paint_state: &NeedlePaintState,
    needle_state: Rc<RefCell<NeedleViewState>>,
    summary: String,
    duration_ms: u64,
    calibration_section: Stateful<Div>,
    p: Palette,
) -> Stateful<Div> {
    let now_unix_ms = native_instruments::now_unix_ms();
    let window_ms = (paint_state.window_seconds * 1_000.0).max(1.0);
    let start_ms = now_unix_ms as f64 - window_ms;
    let lvdt_trace = {
        let needle = needle_state.borrow();
        collect_lvdt_trace(
            needle.history(),
            paint_state.calibration.as_ref(),
            start_ms,
            window_ms,
        )
    };
    let plot_state = CombinedPlotState {
        channel: paint_state.channel,
        waveform: paint_state.waveform.clone(),
        motion: paint_state.motion.clone(),
        calibration: paint_state.calibration.clone(),
        limits: paint_state.limits,
        window_seconds: paint_state.window_seconds,
        lvdt_trace,
    };
    let channel_label = plot_state.channel.label();
    let live_caption = match (
        &plot_state.calibration,
        plot_state.motion.raw_mean_voltage_v(),
    ) {
        (Some(calibration), Some(voltage)) => match calibration.displacement_mm(voltage) {
            Ok(mm) => format_mm(mm),
            Err(_) => format_voltage(voltage),
        },
        (None, Some(voltage)) => format_voltage(voltage),
        (_, None) => format!("No live {channel_label} reading"),
    };
    let phase = Rc::new(Cell::new(0.0_f32));
    let phase_for_paint = phase.clone();
    let state_for_paint = plot_state.clone();
    let canvas_element = div()
        .id("lvdt-waveform-canvas")
        .debug_selector(|| "lvdt-waveform-canvas".to_owned())
        .relative()
        .w_full()
        .min_w_0()
        .h(rems(ui_design::NEEDLE_WAVEFORM_HEIGHT_REM))
        .rounded_md()
        .bg(rgb(p.inset))
        .overflow_hidden()
        .child(
            canvas(
                move |_, _, _| {},
                move |bounds, _, window, _cx| {
                    paint_lvdt_plot(bounds, window, &state_for_paint, phase_for_paint.get(), p);
                },
            )
            .absolute()
            .size_full(),
        );
    let animated_canvas = canvas_element
        .with_animation(
            "lvdt-waveform-animation",
            animation_for(duration_ms),
            move |element, delta| {
                phase.set(delta);
                element
            },
        )
        .into_any_element();
    design_controls::titled_pane(
        "needle-lvdt-pane",
        "LVDT signal and calibration",
        design_controls::card_title(format!("LVDT {channel_label} signal and calibration")),
        p,
    )
    .child(
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .child(design_controls::legend_entry(
                format!("Measured {channel_label} LVDT. Current {live_caption}."),
                p.success,
                p,
            ))
            .child(design_controls::legend_entry(summary, p.secondary, p)),
    )
    .child(animated_canvas)
    .child(calibration_section)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn calibration() -> NeedleCalibration {
        NeedleCalibration {
            zero_voltage_v: 0.0,
            volts_per_mm: 1.0,
            calibrated_unix_ms: 1_000,
            provenance: "fixture".into(),
        }
    }

    #[test]
    fn observe_bench_reconciles_target_range_without_render() {
        let calibration = calibration();
        let mut view = NeedleViewState::default();
        let range = NeedleTravelRange::derive(
            Some(&calibration),
            &ScopeReadback::default(),
            NeedleSoftLimits::default(),
        );
        assert!(view.apply(NeedleAction::SetTargetMm { mm: 1.5, range }));
        assert!((view.target_mm() - 1.5).abs() < 1e-12);
        view.set_soft_limits(NeedleSoftLimits {
            min_mm: -0.5,
            max_mm: 0.5,
        });
        view.observe_bench(&BenchInstrumentsUpdate::default(), Some(&calibration), true);
        assert!((view.target_mm() - 0.5).abs() < 1e-12);
        view.observe_bench(&BenchInstrumentsUpdate::default(), None, true);
        assert_eq!(view.target_mm(), 0.0);
    }

    #[test]
    fn channel_selection_closes_open_separation_editor() {
        let mut view = NeedleViewState::default();
        assert!(view.apply(NeedleAction::BeginSeparationEdit));
        assert!(view.separation_editing());
        assert!(view.apply(NeedleAction::SelectChannel(ScopeChannel::Two)));
        assert!(!view.separation_editing());
    }
}
