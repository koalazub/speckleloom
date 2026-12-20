use std::sync::Arc;

use rune::{
    Color, Cx, Drag, El, Key, KeyEvent, LineCap, Phase, Shape, Tx, canvas_with, col, row, text,
};

use crate::rune_app::state::AppState;
use crate::rune_ui::tokens::{SPACE_SM_REM, SPACE_XS_REM};
use crate::rune_ui::{Palette, rem_size_for_width};

use super::error::PlotError;
use super::math::{
    PlotGeometry, PlotRect, ValueAxis, clamp_f64, clamp_unit, sanitize_dimension, sanitize_rem,
};
use super::needle_math::{
    AppliedWaveform, CalibrationDirection, CalibrationDomain, CalibrationPoint,
    DEFAULT_PREVIEW_WINDOW_S, LVDT_HISTORY_CAPACITY, LimitProximity, LvdtObservation, LvdtTrace,
    MAX_PREVIEW_WINDOW_S, MIN_CALIBRATION_SEPARATION_MM, MIN_PREVIEW_WINDOW_S, MechanicsGeometry,
    NeedleCalibration, NeedleMotion, NeedleSoftLimits, NeedleTravelRange, ReadingFreshness,
    StrokeEnvelope, TARGET_NUDGE_STEP_MM, calibration_direction_for_positions,
    calibration_from_points, limit_color, limit_proximity, needle_position_mm, resolve_motion,
};
use super::replay_lvdt::{ReplayLvdtObservation, ReplayLvdtStatus};
use super::style::{
    HAIRLINE_REM, NEEDLE_BALL_MIN_RADIUS_REM, NEEDLE_BAND_INSET_REM, NEEDLE_BAND_RADIUS_REM,
    NEEDLE_BAND_VERTICAL_INSET_REM, NEEDLE_BODY_CAP_RADIUS_REM, NEEDLE_BODY_RADIUS_REM,
    NEEDLE_CALIBRATION_DASH_GAP_REM, NEEDLE_CALIBRATION_DASH_REM,
    NEEDLE_CALIBRATION_GRAPH_HEIGHT_REM, NEEDLE_CALIBRATION_HANDLE_SIZE_REM,
    NEEDLE_CALIBRATION_LIMIT_DASH_GAP_REM, NEEDLE_CALIBRATION_LIMIT_DASH_REM,
    NEEDLE_CALIBRATION_LIVE_DASH_GAP_REM, NEEDLE_CALIBRATION_LIVE_DASH_REM,
    NEEDLE_CALIBRATION_POINT_RADIUS_REM, NEEDLE_CANVAS_HEIGHT_REM,
    NEEDLE_CURRENT_VALUE_DASH_GAP_REM, NEEDLE_CURRENT_VALUE_DASH_REM, NEEDLE_DOT_RADIUS_REM,
    NEEDLE_FINE_STROKE_WIDTH_REM, NEEDLE_GRID_LINE_WIDTH_REM, NEEDLE_HANDLE_DOT_MIN_RADIUS_REM,
    NEEDLE_HANDLE_MIN_HEIGHT_REM, NEEDLE_HANDLE_WIDTH_REM, NEEDLE_LIVE_DOT_RADIUS_REM,
    NEEDLE_LIVE_MARKER_INSET_REM, NEEDLE_MARKER_MIN_RADIUS_REM, NEEDLE_MEMBRANE_STROKE_WIDTH_REM,
    NEEDLE_MEMBRANE_WOBBLE_REM, NEEDLE_PLAYHEAD_DASH_GAP_REM, NEEDLE_PLAYHEAD_DASH_REM,
    NEEDLE_PLOT_PAD_REM, NEEDLE_RAIL_DASH_GAP_REM, NEEDLE_RAIL_DASH_REM, NEEDLE_SHAFT_OVERLAP_REM,
    NEEDLE_STROKE_WIDTH_REM, NEEDLE_THRESHOLD_DASH_GAP_REM, NEEDLE_THRESHOLD_DASH_REM,
    NEEDLE_TRACE_END_RADIUS_REM, NEEDLE_WAVEFORM_HEIGHT_REM, NEEDLE_ZERO_LINE_DASH_GAP_REM,
    NEEDLE_ZERO_LINE_DASH_REM, push_dashed_horizontal, push_dashed_vertical, push_disc, push_line,
    push_rect, push_rounded_rect, surface_shape, trace_path,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureSlot {
    A,
    B,
}

impl CaptureSlot {
    pub fn label(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum NeedleGesture {
    #[default]
    Idle,
    TargetDrag,
    CalibrationDrag(CaptureSlot),
}

impl NeedleGesture {
    pub fn calibration_slot(&self) -> Option<CaptureSlot> {
        match self {
            Self::CalibrationDrag(slot) => Some(*slot),
            Self::Idle | Self::TargetDrag => None,
        }
    }

    pub fn is_target_dragging(&self) -> bool {
        matches!(self, Self::TargetDrag)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum NeedleAction {
    SyncRange(NeedleTravelRange),
    SetTargetMm {
        mm: f64,
    },
    BeginTargetDrag {
        axis_fraction: f64,
    },
    UpdateTargetDrag {
        axis_fraction: f64,
    },
    FinishTargetDrag,
    CancelGesture,
    NudgeTarget {
        delta_mm: f64,
    },
    BeginCalibrationDrag {
        slot: CaptureSlot,
        x: f32,
        width: f32,
        height: f32,
        rem: f32,
    },
    UpdateCalibrationDrag {
        x: f32,
        width: f32,
        height: f32,
        rem: f32,
    },
    FinishCalibrationDrag,
    SetCalibration(Option<NeedleCalibration>),
    SetCandidate(Option<NeedleCalibration>),
    SetSeparationMm(f64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NeedleKeyAction {
    NudgeLeft,
    NudgeRight,
    Home,
    Escape,
}

impl NeedleKeyAction {
    pub fn from_key_event(event: &KeyEvent) -> Option<Self> {
        match &event.key {
            Key::Left => Some(Self::NudgeLeft),
            Key::Right => Some(Self::NudgeRight),
            Key::Home => Some(Self::Home),
            Key::Escape => Some(Self::Escape),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LvdtLiveStatus {
    #[default]
    Unknown,
    Measured,
    Failed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NeedleObservation {
    pub live_voltage_v: Option<f64>,
    pub live_peak_to_peak_v: Option<f64>,
    pub live_captured_unix_ms: u64,
    pub live_status: LvdtLiveStatus,
    pub scope_half_travel_mm: Option<f64>,
    pub samples: Vec<LvdtObservation>,
    pub now_unix_ms: u64,
    pub window_ms: f64,
    pub phase: f32,
}

impl Default for NeedleObservation {
    fn default() -> Self {
        Self {
            live_voltage_v: None,
            live_peak_to_peak_v: None,
            live_captured_unix_ms: 0,
            live_status: LvdtLiveStatus::Unknown,
            scope_half_travel_mm: None,
            samples: Vec::new(),
            now_unix_ms: 0,
            window_ms: DEFAULT_PREVIEW_WINDOW_S * 1_000.0,
            phase: 0.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct NeedlePlotState {
    pub calibration: Option<NeedleCalibration>,
    pub candidate: Option<NeedleCalibration>,
    pub limits: NeedleSoftLimits,
    pub range: NeedleTravelRange,
    pub direction: CalibrationDirection,
    pub separation_mm: f64,
    pub point_a: Option<CalibrationPoint>,
    pub point_b: Option<CalibrationPoint>,
    pub live_voltage_v: Option<f64>,
    pub live_peak_to_peak_v: Option<f64>,
    pub live_captured_unix_ms: u64,
    pub live_status: LvdtLiveStatus,
    pub scope_half_travel_mm: Option<f64>,
    pub target_mm: f64,
    pub gesture: NeedleGesture,
    pub motion: NeedleMotion,
    pub envelope: StrokeEnvelope,
    pub waveform: AppliedWaveform,
    pub trace: Arc<LvdtTrace>,
    pub window_seconds: f64,
    pub phase: f32,
    pub replay_lvdt_status: ReplayLvdtStatus,
    pub replay_lvdt_channel: Option<native_stream_types::LvdtChannel>,
    pub replay_cursor_us: Option<u64>,
    pub revision: u64,
}

impl Default for NeedlePlotState {
    fn default() -> Self {
        let limits = NeedleSoftLimits::default();
        Self {
            calibration: None,
            candidate: None,
            limits,
            range: NeedleTravelRange::derive(None, None, limits),
            direction: CalibrationDirection::AToBExtends,
            separation_mm: super::needle_math::DEFAULT_CALIBRATION_SEPARATION_MM,
            point_a: None,
            point_b: None,
            live_voltage_v: None,
            live_peak_to_peak_v: None,
            live_captured_unix_ms: 0,
            live_status: LvdtLiveStatus::Unknown,
            scope_half_travel_mm: None,
            target_mm: 0.0,
            gesture: NeedleGesture::Idle,
            motion: NeedleMotion::default(),
            envelope: StrokeEnvelope::default(),
            waveform: AppliedWaveform::default(),
            trace: Arc::new(LvdtTrace::empty()),
            window_seconds: DEFAULT_PREVIEW_WINDOW_S,
            phase: 0.0,
            replay_lvdt_status: ReplayLvdtStatus::Inactive,
            replay_lvdt_channel: None,
            replay_cursor_us: None,
            revision: 0,
        }
    }
}

impl NeedlePlotState {
    pub fn observe(&mut self, observation: &NeedleObservation) -> bool {
        let live_voltage_v = observation.live_voltage_v.filter(|value| value.is_finite());
        let live_peak = observation
            .live_peak_to_peak_v
            .filter(|value| value.is_finite() && *value >= 0.0);
        let new_range = NeedleTravelRange::derive(
            self.calibration.as_ref(),
            observation.scope_half_travel_mm,
            self.limits,
        );
        let new_motion = if observation.live_status == LvdtLiveStatus::Failed {
            NeedleMotion::Failed
        } else {
            resolve_motion(
                self.calibration.as_ref(),
                live_voltage_v,
                live_peak,
                self.limits,
                &self.waveform,
                observation.now_unix_ms,
                observation.live_captured_unix_ms,
            )
        };
        let mut new_envelope = self.envelope;
        if let Some(calibration) = self.calibration.as_ref()
            && let Some(voltage) = live_voltage_v
            && let Ok(center_mm) = calibration.displacement_mm(voltage)
        {
            let peak_to_peak_mm = match live_peak {
                Some(value) => match calibration.peak_to_peak_mm(value) {
                    Ok(mm) => Some(mm),
                    Err(_) => None,
                },
                None => None,
            };
            new_envelope.observe(center_mm, peak_to_peak_mm);
        }
        let window_ms = if observation.window_ms.is_finite() && observation.window_ms > 0.0 {
            observation.window_ms
        } else {
            self.window_seconds * 1_000.0
        };
        let window_seconds = clamp_f64(
            window_ms / 1_000.0,
            MIN_PREVIEW_WINDOW_S,
            MAX_PREVIEW_WINDOW_S,
        );
        let window_ms = window_seconds * 1_000.0;
        let start_ms = observation
            .now_unix_ms
            .saturating_sub(window_ms.round().max(0.0) as u64);
        let new_trace = LvdtTrace::from_observations(
            &observation.samples,
            self.calibration.as_ref(),
            start_ms,
            window_ms,
        );
        let new_target_mm = if new_range.calibrated {
            new_range.clamp_mm(self.target_mm)
        } else {
            0.0
        };
        let new_gesture =
            if !new_range.calibrated && matches!(self.gesture, NeedleGesture::TargetDrag) {
                NeedleGesture::Idle
            } else {
                self.gesture
            };
        let new_phase = if observation.phase.is_finite() {
            observation.phase
        } else {
            self.phase
        };
        let changed = self.range != new_range
            || self.live_voltage_v != live_voltage_v
            || self.live_peak_to_peak_v != live_peak
            || self.live_captured_unix_ms != observation.live_captured_unix_ms
            || self.live_status != observation.live_status
            || self.scope_half_travel_mm.filter(|value| value.is_finite())
                != observation
                    .scope_half_travel_mm
                    .filter(|value| value.is_finite() && *value > 0.0)
            || self.target_mm.to_bits() != new_target_mm.to_bits()
            || self.gesture != new_gesture
            || self.motion != new_motion
            || self.envelope != new_envelope
            || *self.trace != new_trace
            || self.window_seconds.to_bits() != window_seconds.to_bits()
            || self.phase.to_bits() != new_phase.to_bits();
        if changed {
            self.range = new_range;
            self.live_voltage_v = live_voltage_v;
            self.live_peak_to_peak_v = live_peak;
            self.live_captured_unix_ms = observation.live_captured_unix_ms;
            self.live_status = observation.live_status;
            self.scope_half_travel_mm = observation
                .scope_half_travel_mm
                .filter(|value| value.is_finite() && *value > 0.0);
            self.target_mm = new_target_mm;
            self.gesture = new_gesture;
            self.motion = new_motion;
            self.envelope = new_envelope;
            self.trace = Arc::new(new_trace);
            self.window_seconds = window_seconds;
            self.phase = new_phase;
            self.revision = self.revision.wrapping_add(1);
        }
        changed
    }

    pub fn set_waveform(&mut self, waveform: AppliedWaveform) -> bool {
        let waveform = waveform.sanitized();
        if self.waveform == waveform {
            return false;
        }
        self.waveform = waveform;
        self.revision = self.revision.wrapping_add(1);
        true
    }

    pub fn set_window_seconds(&mut self, seconds: f64) -> bool {
        if !seconds.is_finite() || seconds <= 0.0 {
            return false;
        }
        let seconds = clamp_f64(seconds, MIN_PREVIEW_WINDOW_S, MAX_PREVIEW_WINDOW_S);
        if self.window_seconds.to_bits() == seconds.to_bits() {
            return false;
        }
        self.window_seconds = seconds;
        self.revision = self.revision.wrapping_add(1);
        true
    }

    pub fn apply_replay_lvdt(&mut self, observation: &ReplayLvdtObservation) -> bool {
        let current_voltage_v = observation
            .current_sample
            .map(|sample| sample.voltage_v)
            .filter(|value| value.is_finite());
        let new_range = NeedleTravelRange::derive(
            self.calibration.as_ref(),
            self.scope_half_travel_mm,
            self.limits,
        );
        let new_target_mm = if new_range.calibrated {
            new_range.clamp_mm(self.target_mm)
        } else {
            0.0
        };
        let new_gesture =
            if !new_range.calibrated && matches!(self.gesture, NeedleGesture::TargetDrag) {
                NeedleGesture::Idle
            } else {
                self.gesture
            };
        let new_motion = match observation.status {
            ReplayLvdtStatus::Aligned => match observation.current_sample {
                Some(sample) if sample.voltage_v.is_finite() => match self.calibration.as_ref() {
                    Some(calibration) => match calibration.displacement_mm(sample.voltage_v) {
                        Ok(position_mm) => NeedleMotion::ReplayMeasuredLvdt {
                            position_mm,
                            raw_mean_voltage_v: sample.voltage_v,
                            freshness: ReadingFreshness::Live,
                        },
                        Err(_) => NeedleMotion::Failed,
                    },
                    None => NeedleMotion::Uncalibrated {
                        raw_mean_voltage_v: Some(sample.voltage_v),
                    },
                },
                _ => NeedleMotion::Unavailable,
            },
            _ => NeedleMotion::Unavailable,
        };
        let mut new_envelope = StrokeEnvelope::default();
        if self.calibration.is_some() && observation.status == ReplayLvdtStatus::Aligned {
            for &(_, value) in observation.trace.as_slice() {
                if value.is_finite() {
                    new_envelope.observe(value, None);
                }
            }
        }
        let new_trace = observation.trace;
        let window_seconds =
            if observation.window_seconds.is_finite() && observation.window_seconds > 0.0 {
                clamp_f64(
                    observation.window_seconds,
                    MIN_PREVIEW_WINDOW_S,
                    MAX_PREVIEW_WINDOW_S,
                )
            } else {
                self.window_seconds
            };
        let new_phase = if observation.phase.is_finite() {
            observation.phase
        } else {
            self.phase
        };
        let changed = self.range != new_range
            || self.live_voltage_v != current_voltage_v
            || self.live_peak_to_peak_v.is_some()
            || self.target_mm.to_bits() != new_target_mm.to_bits()
            || self.gesture != new_gesture
            || self.motion != new_motion
            || self.envelope != new_envelope
            || *self.trace != new_trace
            || self.window_seconds.to_bits() != window_seconds.to_bits()
            || self.phase.to_bits() != new_phase.to_bits()
            || self.replay_lvdt_status != observation.status
            || self.replay_lvdt_channel != observation.channel
            || self.replay_cursor_us != observation.cursor_us;
        if changed {
            self.range = new_range;
            self.live_voltage_v = current_voltage_v;
            self.live_peak_to_peak_v = None;
            self.target_mm = new_target_mm;
            self.gesture = new_gesture;
            self.motion = new_motion;
            self.envelope = new_envelope;
            self.trace = Arc::new(new_trace);
            self.window_seconds = window_seconds;
            self.phase = new_phase;
            self.replay_lvdt_status = observation.status;
            self.replay_lvdt_channel = observation.channel;
            self.replay_cursor_us = observation.cursor_us;
            self.revision = self.revision.wrapping_add(1);
        }
        changed
    }

    pub fn set_phase(&mut self, phase: f32) -> bool {
        if !phase.is_finite() || self.phase.to_bits() == phase.to_bits() {
            return false;
        }
        self.phase = phase;
        true
    }

    pub fn set_soft_limits(&mut self, limits: NeedleSoftLimits) -> bool {
        if limits.validate().is_err() || self.limits == limits {
            return false;
        }
        self.limits = limits;
        let range =
            NeedleTravelRange::derive(self.calibration.as_ref(), self.scope_half_travel_mm, limits);
        let changed = self.apply(NeedleAction::SyncRange(range));
        if !changed {
            self.revision = self.revision.wrapping_add(1);
        }
        true
    }

    pub fn target_mm(&self) -> f64 {
        self.target_mm
    }

    pub fn calibration_domain(&self) -> CalibrationDomain {
        CalibrationDomain::derive(
            self.limits,
            self.point_a,
            self.point_b,
            self.calibration.as_ref(),
            self.candidate.as_ref(),
            self.live_voltage_v,
        )
    }

    pub fn proximity(&self) -> LimitProximity {
        let anchor = if self.range.calibrated {
            self.target_mm
        } else {
            self.motion.center_mm()
        };
        let target = limit_proximity(anchor, self.limits);
        let center = if self.motion.has_mm_travel() {
            limit_proximity(self.motion.center_mm(), self.limits)
        } else {
            LimitProximity::Unknown
        };
        target
            .more_severe(center)
            .more_severe(self.envelope.proximity(self.limits))
    }

    pub fn target_axis_fraction_at(
        &self,
        x: f32,
        width: f32,
        height: f32,
        rem: f32,
    ) -> Option<f64> {
        let geometry = PlotGeometry::new(width, height, rem);
        if !geometry.is_usable() || !x.is_finite() {
            return None;
        }
        let plot = geometry.plot_rect(NEEDLE_PLOT_PAD_REM);
        let mechanics = MechanicsGeometry::from_frame(plot, 0.0, geometry.height, geometry.rem);
        Some(mechanics.axis_fraction_at(x))
    }

    pub fn calibration_position_at(
        &self,
        x: f32,
        width: f32,
        height: f32,
        rem: f32,
    ) -> Option<f64> {
        let geometry = PlotGeometry::new(width, height, rem);
        if !geometry.is_usable() || !x.is_finite() {
            return None;
        }
        let plot = geometry.plot_rect(NEEDLE_PLOT_PAD_REM);
        plot.fraction_x(x)?;
        Some(self.calibration_domain().mm_at_pixel(plot, x))
    }

    pub fn calibration_handle_center(
        &self,
        slot: CaptureSlot,
        width: f32,
        height: f32,
        rem: f32,
    ) -> Option<[f32; 2]> {
        let geometry = PlotGeometry::new(width, height, rem);
        if !geometry.is_usable() {
            return None;
        }
        let plot = geometry.plot_rect(NEEDLE_PLOT_PAD_REM);
        let domain = self.calibration_domain();
        let positions = match self.direction.positions_mm(self.separation_mm) {
            Ok(pair) => Some(pair),
            Err(_) => None,
        };
        let (point, default_position) = match slot {
            CaptureSlot::A => (self.point_a, positions.map(|pair| pair.0).unwrap_or(-0.5)),
            CaptureSlot::B => (self.point_b, positions.map(|pair| pair.1).unwrap_or(0.5)),
        };
        let position_mm = point
            .map(|point| point.position_mm)
            .filter(|value| value.is_finite())
            .unwrap_or(default_position);
        let voltage_v = point
            .map(|point| point.voltage_v)
            .filter(|value| value.is_finite())
            .or(self.live_voltage_v)
            .unwrap_or(0.0);
        let x = domain.x_pixel(position_mm, plot);
        let y = domain.y_pixel(voltage_v, plot);
        (x.is_finite() && y.is_finite()).then_some([x, y])
    }

    pub fn calibration_handle_at(
        &self,
        x: f32,
        width: f32,
        height: f32,
        rem: f32,
    ) -> Option<CaptureSlot> {
        if !x.is_finite() {
            return None;
        }
        let rem = sanitize_rem(rem);
        let radius = rem * NEEDLE_CALIBRATION_HANDLE_SIZE_REM;
        let mut best: Option<(CaptureSlot, f32)> = None;
        for slot in [CaptureSlot::A, CaptureSlot::B] {
            let Some([center_x, _]) = self.calibration_handle_center(slot, width, height, rem)
            else {
                continue;
            };
            let dx = (x - center_x).abs();
            if dx <= radius && best.is_none_or(|(_, best_dx)| dx < best_dx) {
                best = Some((slot, dx));
            }
        }
        best.map(|(slot, _)| slot)
    }

    pub fn apply(&mut self, action: NeedleAction) -> bool {
        match action {
            NeedleAction::SyncRange(range) => {
                let mut changed = self.range != range;
                self.range = range;
                if !range.calibrated {
                    if self.target_mm != 0.0 {
                        self.target_mm = 0.0;
                        changed = true;
                    }
                    if matches!(self.gesture, NeedleGesture::TargetDrag) {
                        self.gesture = NeedleGesture::Idle;
                        changed = true;
                    }
                } else {
                    let clamped = range.clamp_mm(self.target_mm);
                    if clamped.to_bits() != self.target_mm.to_bits() {
                        self.target_mm = clamped;
                        changed = true;
                    }
                }
                if changed {
                    self.revision = self.revision.wrapping_add(1);
                }
                changed
            }
            NeedleAction::SetTargetMm { mm } => {
                if !self.range.calibrated {
                    let mut changed = false;
                    if self.target_mm != 0.0 {
                        self.target_mm = 0.0;
                        changed = true;
                    }
                    if matches!(self.gesture, NeedleGesture::TargetDrag) {
                        self.gesture = NeedleGesture::Idle;
                        changed = true;
                    }
                    return changed;
                }
                let next = self.range.clamp_mm(mm);
                if next.to_bits() == self.target_mm.to_bits() {
                    return false;
                }
                self.target_mm = next;
                self.revision = self.revision.wrapping_add(1);
                true
            }
            NeedleAction::BeginTargetDrag { axis_fraction } => {
                let Some(mm) = self.range.target_from_axis_fraction(axis_fraction) else {
                    return self.cancel_gesture();
                };
                let changed = self.target_mm.to_bits() != mm.to_bits()
                    || !matches!(self.gesture, NeedleGesture::TargetDrag);
                self.target_mm = mm;
                self.gesture = NeedleGesture::TargetDrag;
                if changed {
                    self.revision = self.revision.wrapping_add(1);
                }
                changed
            }
            NeedleAction::UpdateTargetDrag { axis_fraction } => {
                if !matches!(self.gesture, NeedleGesture::TargetDrag) {
                    return false;
                }
                let Some(mm) = self.range.target_from_axis_fraction(axis_fraction) else {
                    return false;
                };
                if mm.to_bits() == self.target_mm.to_bits() {
                    return false;
                }
                self.target_mm = mm;
                self.revision = self.revision.wrapping_add(1);
                true
            }
            NeedleAction::FinishTargetDrag => {
                if matches!(self.gesture, NeedleGesture::TargetDrag) {
                    self.gesture = NeedleGesture::Idle;
                    true
                } else {
                    false
                }
            }
            NeedleAction::CancelGesture => self.cancel_gesture(),
            NeedleAction::NudgeTarget { delta_mm } => {
                if !self.range.calibrated || !delta_mm.is_finite() {
                    return false;
                }
                let next = self.range.clamp_mm(self.target_mm + delta_mm);
                if next.to_bits() == self.target_mm.to_bits() {
                    return false;
                }
                self.target_mm = next;
                self.revision = self.revision.wrapping_add(1);
                true
            }
            NeedleAction::BeginCalibrationDrag {
                slot,
                x,
                width,
                height,
                rem,
            } => self.begin_calibration_drag(slot, x, width, height, rem),
            NeedleAction::UpdateCalibrationDrag {
                x,
                width,
                height,
                rem,
            } => self.update_calibration_drag(x, width, height, rem),
            NeedleAction::FinishCalibrationDrag => {
                if matches!(self.gesture, NeedleGesture::CalibrationDrag(_)) {
                    self.gesture = NeedleGesture::Idle;
                    true
                } else {
                    false
                }
            }
            NeedleAction::SetCalibration(calibration) => {
                if let Some(calibration) = calibration.as_ref()
                    && calibration.validate().is_err()
                {
                    return false;
                }
                if self.calibration == calibration {
                    return false;
                }
                self.calibration = calibration;
                self.envelope.reset();
                self.candidate = None;
                self.point_a = None;
                self.point_b = None;
                let range = NeedleTravelRange::derive(
                    self.calibration.as_ref(),
                    self.scope_half_travel_mm,
                    self.limits,
                );
                self.range = range;
                if !range.calibrated {
                    self.target_mm = 0.0;
                    if matches!(self.gesture, NeedleGesture::TargetDrag) {
                        self.gesture = NeedleGesture::Idle;
                    }
                } else {
                    self.target_mm = range.clamp_mm(self.target_mm);
                }
                self.revision = self.revision.wrapping_add(1);
                true
            }
            NeedleAction::SetCandidate(candidate) => {
                let candidate = candidate.filter(|value| value.validate().is_ok());
                if self.candidate == candidate {
                    return false;
                }
                self.candidate = candidate;
                self.revision = self.revision.wrapping_add(1);
                true
            }
            NeedleAction::SetSeparationMm(separation_mm) => {
                let Ok((a_mm, b_mm)) = self.direction.positions_mm(separation_mm) else {
                    return false;
                };
                if self.separation_mm.to_bits() == separation_mm.to_bits()
                    && self
                        .point_a
                        .is_none_or(|point| point.position_mm.to_bits() == a_mm.to_bits())
                    && self
                        .point_b
                        .is_none_or(|point| point.position_mm.to_bits() == b_mm.to_bits())
                {
                    return false;
                }
                self.separation_mm = separation_mm;
                if let Some(point) = self.point_a.as_mut() {
                    point.position_mm = a_mm;
                }
                if let Some(point) = self.point_b.as_mut() {
                    point.position_mm = b_mm;
                }
                self.revision = self.revision.wrapping_add(1);
                true
            }
        }
    }

    fn cancel_gesture(&mut self) -> bool {
        if matches!(self.gesture, NeedleGesture::Idle) {
            false
        } else {
            self.gesture = NeedleGesture::Idle;
            true
        }
    }

    fn begin_calibration_drag(
        &mut self,
        slot: CaptureSlot,
        x: f32,
        width: f32,
        height: f32,
        rem: f32,
    ) -> bool {
        let Some(position_mm) = self.calibration_position_at(x, width, height, rem) else {
            return false;
        };
        let Some(live_voltage) = self.live_voltage_v.filter(|value| value.is_finite()) else {
            return false;
        };
        let other = match slot {
            CaptureSlot::A => self.point_b.map(|point| point.position_mm),
            CaptureSlot::B => self.point_a.map(|point| point.position_mm),
        };
        let position_mm = self.range.clamp_point_mm(position_mm, other);
        let point = CalibrationPoint {
            position_mm,
            voltage_v: live_voltage,
            captured_unix_ms: self.live_captured_unix_ms,
        };
        match slot {
            CaptureSlot::A => self.point_a = Some(point),
            CaptureSlot::B => self.point_b = Some(point),
        }
        self.update_direction_from_points();
        self.gesture = NeedleGesture::CalibrationDrag(slot);
        self.revision = self.revision.wrapping_add(1);
        true
    }

    fn update_calibration_drag(&mut self, x: f32, width: f32, height: f32, rem: f32) -> bool {
        let Some(slot) = self.gesture.calibration_slot() else {
            return false;
        };
        let Some(position_mm) = self.calibration_position_at(x, width, height, rem) else {
            return false;
        };
        let Some(live_voltage) = self.live_voltage_v.filter(|value| value.is_finite()) else {
            return false;
        };
        let other = match slot {
            CaptureSlot::A => self.point_b.map(|point| point.position_mm),
            CaptureSlot::B => self.point_a.map(|point| point.position_mm),
        };
        let position_mm = self.range.clamp_point_mm(position_mm, other);
        let point = CalibrationPoint {
            position_mm,
            voltage_v: live_voltage,
            captured_unix_ms: self.live_captured_unix_ms,
        };
        let previous = match slot {
            CaptureSlot::A => self.point_a,
            CaptureSlot::B => self.point_b,
        };
        let changed = previous != Some(point);
        match slot {
            CaptureSlot::A => self.point_a = Some(point),
            CaptureSlot::B => self.point_b = Some(point),
        }
        self.update_direction_from_points();
        if changed {
            self.revision = self.revision.wrapping_add(1);
        }
        changed
    }

    fn update_direction_from_points(&mut self) {
        if let (Some(a), Some(b)) = (self.point_a, self.point_b) {
            let delta = b.position_mm - a.position_mm;
            if delta.is_finite() && delta.abs() >= MIN_CALIBRATION_SEPARATION_MM {
                self.separation_mm = delta.abs();
                self.direction = calibration_direction_for_positions(a.position_mm, b.position_mm);
            }
        }
    }

    pub fn draft_calibration(
        &self,
        calibrated_unix_ms: u64,
    ) -> Result<NeedleCalibration, PlotError> {
        let point_a = self.point_a.ok_or(PlotError::MissingPointA)?;
        let point_b = self.point_b.ok_or(PlotError::MissingPointB)?;
        calibration_from_points(point_a, point_b, calibrated_unix_ms)
    }
}

fn push_needle_grid(mut shape: Shape, plot: PlotRect, rem: f32, color: Color) -> Shape {
    let line_width = (rem * NEEDLE_GRID_LINE_WIDTH_REM).max(rem * HAIRLINE_REM * 0.5);
    for index in 0..=4 {
        let fraction = index as f32 / 4.0;
        shape = push_rect(
            shape,
            plot.left,
            plot.y(fraction) - line_width * 0.5,
            plot.width,
            line_width,
            color,
        );
        shape = push_rect(
            shape,
            plot.x(fraction) - line_width * 0.5,
            plot.top,
            line_width,
            plot.height,
            color,
        );
    }
    shape
}

pub fn needle_mechanism_shape(
    state: &NeedlePlotState,
    width: f32,
    height: f32,
    rem: f32,
    palette: Palette,
) -> Shape {
    let rem = sanitize_rem(rem);
    let width = sanitize_dimension(width, rem);
    let height = sanitize_dimension(height, rem);
    let mut shape = surface_shape(width, height, rem, palette);
    let plot = PlotRect::from_canvas(0.0, 0.0, width, height, rem, NEEDLE_PLOT_PAD_REM);
    let geometry = MechanicsGeometry::from_frame(plot, 0.0, height, rem);
    let range = state.range;
    let zero_x = geometry.zero_x;
    let center_y = geometry.center_y;
    let half_height = geometry.half_height;
    let rail_color = limit_color(state.proximity(), palette);
    let rail_width = rem * NEEDLE_STROKE_WIDTH_REM;
    let rail_top = height * 0.14;
    let rail_bottom = height * 0.9;
    for limit_mm in [range.min_mm, range.max_mm] {
        let x = geometry.x_for_mm(limit_mm, range);
        shape = push_dashed_vertical(
            shape,
            x,
            rail_top,
            rail_bottom,
            rail_width,
            rem * NEEDLE_RAIL_DASH_REM,
            rem * NEEDLE_RAIL_DASH_GAP_REM,
            rail_color.alpha(0.85),
        );
    }
    shape = push_dashed_vertical(
        shape,
        zero_x,
        rail_top,
        rail_bottom,
        rem * HAIRLINE_REM,
        rem * NEEDLE_ZERO_LINE_DASH_REM,
        rem * NEEDLE_ZERO_LINE_DASH_GAP_REM,
        Palette::color(palette.secondary).alpha(0.75),
    );
    let mut membrane_points = Vec::with_capacity(25);
    for index in 0..25 {
        let fraction = index as f32 / 24.0;
        let y = height * 0.12 + fraction * height * 0.78;
        let wobble =
            (fraction * std::f32::consts::TAU * 2.4).sin() * rem * NEEDLE_MEMBRANE_WOBBLE_REM;
        membrane_points.push([zero_x + wobble, y]);
    }
    shape = shape.stroke(
        membrane_points,
        rem * NEEDLE_MEMBRANE_STROKE_WIDTH_REM,
        Palette::color(palette.success).alpha(0.55),
    );
    let body_height = half_height * 0.66;
    let body_top = center_y - body_height * 0.5;
    let body_inset = rem * NEEDLE_STROKE_WIDTH_REM;
    shape = push_rounded_rect(
        shape,
        geometry.body_left,
        body_top,
        geometry.body_width,
        body_height,
        rem * NEEDLE_BODY_RADIUS_REM,
        Palette::color(palette.surface),
    );
    if geometry.body_width > 2.0 * body_inset && body_height > 2.0 * body_inset {
        shape = push_rounded_rect(
            shape,
            geometry.body_left + body_inset,
            body_top + body_inset,
            geometry.body_width - 2.0 * body_inset,
            body_height - 2.0 * body_inset,
            rem * NEEDLE_BODY_CAP_RADIUS_REM,
            Palette::color(palette.border).alpha(0.8),
        );
        shape = push_rounded_rect(
            shape,
            geometry.body_left + body_inset * 1.4,
            body_top + body_inset * 1.4,
            (geometry.body_width - 2.8 * body_inset).max(0.0),
            (body_height - 2.8 * body_inset).max(0.0),
            rem * NEEDLE_BODY_RADIUS_REM,
            Palette::color(palette.surface),
        );
    } else {
        shape = push_rounded_rect(
            shape,
            geometry.body_left,
            body_top,
            geometry.body_width,
            body_height,
            rem * NEEDLE_BODY_CAP_RADIUS_REM,
            Palette::color(palette.border).alpha(0.8),
        );
    }
    for index in 0..5 {
        let band_fraction = (index as f32 + 0.7) / 6.0;
        let band_x = geometry.body_left + geometry.body_width * band_fraction;
        let band_width = geometry.body_width * 0.09;
        let band_y = body_top + rem * NEEDLE_BAND_INSET_REM;
        let band_height = (body_height - rem * NEEDLE_BAND_VERTICAL_INSET_REM)
            .min(height - band_y)
            .max(rem * HAIRLINE_REM);
        shape = push_rounded_rect(
            shape,
            band_x - band_width * 0.5,
            band_y,
            band_width,
            band_height,
            rem * NEEDLE_BAND_RADIUS_REM,
            Palette::color(palette.accent).alpha(0.32),
        );
    }
    let has_travel = state.motion.has_mm_travel();
    let window_seconds = if state.window_seconds.is_finite() && state.window_seconds > 0.0 {
        state.window_seconds
    } else {
        DEFAULT_PREVIEW_WINDOW_S
    };
    let phase = clamp_unit(state.phase);
    let waveform = state.waveform.sanitized();
    let animated_mm = if has_travel {
        let cycles = window_seconds * waveform.frequency_hz;
        needle_position_mm(&state.motion, &waveform, f64::from(phase) * cycles)
    } else {
        0.0
    };
    let tip_x = if has_travel {
        geometry.x_for_mm(animated_mm, range)
    } else {
        zero_x
    };
    let ball_radius = (half_height * 0.07).max(rem * NEEDLE_BALL_MIN_RADIUS_REM);
    let shaft_height = half_height * 0.16;
    let shaft_start = geometry.body_right - rem * NEEDLE_SHAFT_OVERLAP_REM;
    let shaft_end = (tip_x - ball_radius * 0.8).max(geometry.body_right);
    shape = push_rounded_rect(
        shape,
        shaft_start,
        center_y - shaft_height * 0.5,
        (shaft_end - shaft_start).max(rem * HAIRLINE_REM),
        shaft_height,
        shaft_height * 0.5,
        Palette::color(palette.text).alpha(0.72),
    );
    let needle_height = shaft_height * 0.5;
    shape = push_rounded_rect(
        shape,
        geometry.body_right,
        center_y - needle_height * 0.5,
        (tip_x - ball_radius - geometry.body_right).max(rem * HAIRLINE_REM),
        needle_height,
        needle_height * 0.5,
        Palette::color(palette.text).alpha(0.88),
    );
    let tip_color = if has_travel {
        limit_color(state.proximity(), palette)
    } else {
        Palette::color(palette.secondary)
    };
    shape = push_disc(shape, tip_x, center_y, ball_radius, tip_color.alpha(0.95));
    if has_travel {
        if let Some(extension) = state.envelope.peak_extension_mm() {
            let x = geometry.x_for_mm(extension, range);
            shape = push_rect(
                shape,
                x - rail_width * 0.5,
                center_y - half_height * 0.62,
                rail_width,
                half_height * 0.42,
                Palette::color(palette.accent).alpha(0.65),
            );
        }
        if let Some(retraction) = state.envelope.peak_retraction_mm() {
            let x = geometry.x_for_mm(retraction, range);
            shape = push_rect(
                shape,
                x - rail_width * 0.5,
                center_y - half_height * 0.62,
                rail_width,
                half_height * 0.42,
                Palette::color(palette.accent).alpha(0.65),
            );
        }
        if let (Some(extension), Some(retraction)) = (
            state.envelope.peak_extension_mm(),
            state.envelope.peak_retraction_mm(),
        ) {
            let x_ext = geometry.x_for_mm(extension, range);
            let x_ret = geometry.x_for_mm(retraction, range);
            let marker_y = center_y - half_height * 0.62;
            let marker_width = rem * NEEDLE_FINE_STROKE_WIDTH_REM;
            shape = push_rect(
                shape,
                x_ret.min(x_ext),
                marker_y - marker_width * 0.5,
                (x_ext - x_ret).abs().max(marker_width),
                marker_width,
                Palette::color(palette.accent).alpha(0.8),
            );
        }
    }
    if range.calibrated {
        let target_x = geometry.x_for_mm(state.target_mm, range);
        let target_alpha = if matches!(state.gesture, NeedleGesture::TargetDrag) {
            1.0
        } else {
            0.78
        };
        shape = push_dashed_vertical(
            shape,
            target_x,
            rail_top,
            rail_bottom,
            rem * HAIRLINE_REM,
            rem * NEEDLE_RAIL_DASH_REM,
            rem * NEEDLE_RAIL_DASH_GAP_REM,
            Palette::color(palette.accent).alpha(0.32),
        );
        let handle_width = rem * NEEDLE_HANDLE_WIDTH_REM;
        let handle_height = (half_height * 0.18).max(rem * NEEDLE_HANDLE_MIN_HEIGHT_REM);
        let handle_y = center_y + half_height * 0.46;
        shape = push_rounded_rect(
            shape,
            target_x - handle_width * 0.5,
            handle_y - handle_height * 0.5,
            handle_width,
            handle_height,
            handle_height * 0.5,
            Palette::color(palette.accent).alpha(target_alpha),
        );
        let dot_radius = (rem * NEEDLE_HANDLE_DOT_MIN_RADIUS_REM).max(rem * HAIRLINE_REM);
        shape = push_disc(
            shape,
            target_x,
            handle_y,
            dot_radius,
            Palette::color(palette.on_accent).alpha(0.95),
        );
    }
    let marker_radius = (rem * NEEDLE_MARKER_MIN_RADIUS_REM).max(rem * HAIRLINE_REM);
    let marker_x = if has_travel {
        geometry.x_for_mm(animated_mm, range)
    } else {
        zero_x
    };
    shape = push_disc(
        shape,
        marker_x,
        height * 0.16,
        marker_radius,
        tip_color.alpha(0.9),
    );
    shape
}

pub fn needle_waveform_shape(
    state: &NeedlePlotState,
    width: f32,
    height: f32,
    rem: f32,
    palette: Palette,
) -> Shape {
    let rem = sanitize_rem(rem);
    let width = sanitize_dimension(width, rem);
    let height = sanitize_dimension(height, rem);
    let mut shape = surface_shape(width, height, rem, palette);
    let plot = PlotRect::from_canvas(0.0, 0.0, width, height, rem, NEEDLE_PLOT_PAD_REM);
    shape = push_needle_grid(shape, plot, rem, Palette::color(palette.border).alpha(0.32));
    let waveform = state.waveform.sanitized();
    let window_seconds = if state.window_seconds.is_finite() && state.window_seconds > 0.0 {
        state.window_seconds
    } else {
        DEFAULT_PREVIEW_WINDOW_S
    };
    let stroke_width = rem * NEEDLE_STROKE_WIDTH_REM;
    let hairline = rem * HAIRLINE_REM;
    let (drive_min, drive_max) = waveform.plot_bounds();
    let drive_axis = ValueAxis::new(drive_min, drive_max);
    let drive_points = waveform.trace_points(window_seconds, plot);
    if let Some(path) = trace_path(&drive_points) {
        shape = shape.stroke_path(
            &path,
            stroke_width,
            LineCap::Round,
            Palette::color(palette.accent).alpha(0.8),
        );
    }
    let offset_y = drive_axis.y(plot, waveform.offset_v);
    shape = push_dashed_horizontal(
        shape,
        plot.left,
        plot.right(),
        offset_y,
        hairline,
        rem * NEEDLE_THRESHOLD_DASH_REM,
        rem * NEEDLE_THRESHOLD_DASH_GAP_REM,
        Palette::color(palette.secondary).alpha(0.5),
    );
    let phase = clamp_unit(state.phase);
    let playhead_x = plot.x(phase);
    shape = push_dashed_vertical(
        shape,
        playhead_x,
        plot.top,
        plot.bottom(),
        hairline,
        rem * NEEDLE_PLAYHEAD_DASH_REM,
        rem * NEEDLE_PLAYHEAD_DASH_GAP_REM,
        Palette::color(palette.accent).alpha(0.55),
    );
    let playhead_voltage = waveform.value_at_time_v(f64::from(phase) * window_seconds);
    shape = push_disc(
        shape,
        playhead_x,
        drive_axis.y(plot, playhead_voltage),
        rem * NEEDLE_DOT_RADIUS_REM,
        Palette::color(palette.accent),
    );
    let lvdt_bounds = state
        .trace
        .bounds(state.calibration.is_some(), state.limits);
    let lvdt_axis = ValueAxis::new(lvdt_bounds.0, lvdt_bounds.1);
    if state.calibration.is_some() {
        for (value, color) in [
            (0.0_f64, Palette::color(palette.secondary).alpha(0.45)),
            (
                state.limits.min_mm,
                Palette::color(palette.warning).alpha(0.35),
            ),
            (
                state.limits.max_mm,
                Palette::color(palette.warning).alpha(0.35),
            ),
        ] {
            shape = push_dashed_horizontal(
                shape,
                plot.left,
                plot.right(),
                lvdt_axis.y(plot, value),
                hairline,
                rem * NEEDLE_THRESHOLD_DASH_REM,
                rem * NEEDLE_THRESHOLD_DASH_GAP_REM,
                color,
            );
        }
    }
    let mut lvdt_points = Vec::with_capacity(LVDT_HISTORY_CAPACITY);
    for &(fraction, value) in state.trace.as_slice() {
        if fraction.is_finite() && value.is_finite() {
            lvdt_points.push([plot.x(fraction), lvdt_axis.y(plot, value)]);
        }
    }
    if let Some(path) = trace_path(&lvdt_points) {
        shape = shape.stroke_path(
            &path,
            stroke_width,
            LineCap::Round,
            Palette::color(palette.success),
        );
    }
    if let Some(&[last_x, last_y]) = lvdt_points.last() {
        shape = push_disc(
            shape,
            last_x,
            last_y,
            rem * NEEDLE_TRACE_END_RADIUS_REM,
            Palette::color(palette.success),
        );
    }
    if let Some(voltage) = state.motion.raw_mean_voltage_v() {
        let value = match state.calibration.as_ref() {
            Some(calibration) => match calibration.displacement_mm(voltage) {
                Ok(value) => Some(value),
                Err(_) => None,
            },
            None => Some(voltage),
        };
        if let Some(value) = value.filter(|value| value.is_finite()) {
            shape = push_dashed_horizontal(
                shape,
                plot.left,
                plot.right(),
                lvdt_axis.y(plot, value),
                hairline,
                rem * NEEDLE_CURRENT_VALUE_DASH_REM,
                rem * NEEDLE_CURRENT_VALUE_DASH_GAP_REM,
                Palette::color(palette.success).alpha(0.6),
            );
        }
    }
    shape
}

pub fn needle_calibration_shape(
    state: &NeedlePlotState,
    width: f32,
    height: f32,
    rem: f32,
    palette: Palette,
) -> Shape {
    let rem = sanitize_rem(rem);
    let width = sanitize_dimension(width, rem);
    let height = sanitize_dimension(height, rem);
    let mut shape = surface_shape(width, height, rem, palette);
    let plot = PlotRect::from_canvas(0.0, 0.0, width, height, rem, NEEDLE_PLOT_PAD_REM);
    shape = push_needle_grid(shape, plot, rem, Palette::color(palette.border).alpha(0.32));
    let domain = state.calibration_domain();
    let hairline = rem * HAIRLINE_REM;
    let fine = rem * NEEDLE_FINE_STROKE_WIDTH_REM;
    let stroke = rem * NEEDLE_STROKE_WIDTH_REM;
    let x_for = |mm: f64| domain.x_pixel(mm, plot);
    let y_for = |voltage: f64| domain.y_pixel(voltage, plot);
    if state.range.calibrated {
        let left = x_for(state.range.min_mm);
        let right = x_for(state.range.max_mm);
        let band_left = left.min(right);
        let band_width = (right - left).abs().max(rem * HAIRLINE_REM);
        shape = push_rect(
            shape,
            band_left,
            plot.top,
            band_width,
            plot.height,
            Palette::color(palette.accent).alpha(0.08),
        );
        for limit in [state.range.min_mm, state.range.max_mm] {
            shape = push_dashed_vertical(
                shape,
                x_for(limit),
                plot.top,
                plot.bottom(),
                fine,
                rem * NEEDLE_CALIBRATION_DASH_REM,
                rem * NEEDLE_CALIBRATION_DASH_GAP_REM,
                Palette::color(palette.accent).alpha(0.6),
            );
        }
    }
    shape = push_dashed_vertical(
        shape,
        x_for(0.0),
        plot.top,
        plot.bottom(),
        hairline,
        rem * NEEDLE_CALIBRATION_DASH_REM,
        rem * NEEDLE_CALIBRATION_DASH_GAP_REM,
        Palette::color(palette.secondary).alpha(0.7),
    );
    for limit in [state.limits.min_mm, state.limits.max_mm] {
        shape = push_dashed_vertical(
            shape,
            x_for(limit),
            plot.top,
            plot.bottom(),
            fine,
            rem * NEEDLE_CALIBRATION_LIMIT_DASH_REM,
            rem * NEEDLE_CALIBRATION_LIMIT_DASH_GAP_REM,
            Palette::color(palette.warning).alpha(0.4),
        );
    }
    if let (Some(point_a), Some(point_b)) = (state.point_a, state.point_b) {
        shape = push_line(
            shape,
            x_for(point_a.position_mm),
            y_for(point_a.voltage_v),
            x_for(point_b.position_mm),
            y_for(point_b.voltage_v),
            fine,
            Palette::color(palette.accent).alpha(0.4),
        );
    }
    if let Some(candidate) = state.candidate.as_ref() {
        let start_v = candidate.voltage_for_mm(domain.min_mm);
        let end_v = candidate.voltage_for_mm(domain.max_mm);
        let alpha = if state.calibration.is_some() {
            0.55
        } else {
            0.95
        };
        shape = push_line(
            shape,
            x_for(domain.min_mm),
            y_for(start_v),
            x_for(domain.max_mm),
            y_for(end_v),
            fine,
            Palette::color(palette.accent).alpha(alpha),
        );
    }
    if let Some(calibration) = state.calibration.as_ref() {
        let start_v = calibration.voltage_for_mm(domain.min_mm);
        let end_v = calibration.voltage_for_mm(domain.max_mm);
        shape = push_line(
            shape,
            x_for(domain.min_mm),
            y_for(start_v),
            x_for(domain.max_mm),
            y_for(end_v),
            stroke,
            Palette::color(palette.success),
        );
        shape = push_disc(
            shape,
            x_for(0.0),
            y_for(calibration.zero_voltage_v),
            rem * NEEDLE_DOT_RADIUS_REM,
            Palette::color(palette.success),
        );
    }
    if let Some(voltage) = state.live_voltage_v.filter(|value| value.is_finite()) {
        let y = y_for(voltage);
        shape = push_dashed_horizontal(
            shape,
            plot.left,
            plot.right(),
            y,
            hairline,
            rem * NEEDLE_CALIBRATION_LIVE_DASH_REM,
            rem * NEEDLE_CALIBRATION_LIVE_DASH_GAP_REM,
            Palette::color(palette.accent).alpha(0.55),
        );
        shape = push_disc(
            shape,
            plot.right() - rem * NEEDLE_LIVE_MARKER_INSET_REM,
            y,
            rem * NEEDLE_LIVE_DOT_RADIUS_REM,
            Palette::color(palette.accent),
        );
    }
    let point_radius = rem * NEEDLE_CALIBRATION_POINT_RADIUS_REM;
    for (point, color) in [
        (state.point_a, Palette::color(palette.accent)),
        (state.point_b, Palette::color(palette.warning)),
    ] {
        if let Some(point) = point {
            shape = push_disc(
                shape,
                x_for(point.position_mm),
                y_for(point.voltage_v),
                point_radius,
                color,
            );
        }
    }
    let handle_size = rem * NEEDLE_CALIBRATION_HANDLE_SIZE_REM;
    for (slot, color) in [
        (CaptureSlot::A, Palette::color(palette.accent)),
        (CaptureSlot::B, Palette::color(palette.warning)),
    ] {
        if let Some([center_x, center_y]) =
            state.calibration_handle_center(slot, width, height, rem)
        {
            shape = push_rounded_rect(
                shape,
                center_x - handle_size * 0.5,
                center_y - handle_size * 0.5,
                handle_size,
                handle_size,
                handle_size * 0.25,
                color.alpha(0.9),
            );
            shape = push_disc(
                shape,
                center_x,
                center_y,
                handle_size * 0.14,
                Palette::color(palette.on_accent).alpha(0.95),
            );
        }
    }
    shape
}

pub fn scope_channel_label(selected_channel: u8) -> &'static str {
    match selected_channel {
        0 => "CH1",
        1 => "CH2",
        2 => "CH3",
        _ => "CH4",
    }
}

fn configured_lvdt_channel(index: u8) -> native_stream_types::LvdtChannel {
    match index {
        0 => native_stream_types::LvdtChannel::One,
        1 => native_stream_types::LvdtChannel::Two,
        2 => native_stream_types::LvdtChannel::Three,
        _ => native_stream_types::LvdtChannel::Four,
    }
}

fn needle_replay_status_text(
    state: &NeedlePlotState,
    configured_channel: native_stream_types::LvdtChannel,
) -> Option<String> {
    match state.replay_lvdt_status {
        ReplayLvdtStatus::Inactive => None,
        ReplayLvdtStatus::Waiting => Some("LVDT: waiting for replay data".to_owned()),
        ReplayLvdtStatus::Absent => Some("LVDT: absent in recording".to_owned()),
        ReplayLvdtStatus::Unanchored => {
            Some("LVDT: unanchored (no camera clock coverage)".to_owned())
        }
        ReplayLvdtStatus::Overflowed => {
            Some("LVDT: replay buffer overflow; seek to resync".to_owned())
        }
        ReplayLvdtStatus::Invalid => Some("LVDT: invalid replay samples".to_owned()),
        ReplayLvdtStatus::Aligned => {
            if let Some(recording_channel) = state.replay_lvdt_channel
                && recording_channel != configured_channel
            {
                return Some(format!(
                    "LVDT replay on {} · calibration saved for {} is not applied (showing volts)",
                    recording_channel.label(),
                    configured_channel.label()
                ));
            }
            let has_sample = state.motion.raw_mean_voltage_v().is_some();
            if state.calibration.is_some() {
                if has_sample {
                    Some("LVDT replay · measured displacement".to_owned())
                } else {
                    Some("LVDT replay · waiting for sample at cursor".to_owned())
                }
            } else if has_sample {
                Some("LVDT replay · uncalibrated (showing volts)".to_owned())
            } else {
                Some("LVDT replay · waiting for sample at cursor".to_owned())
            }
        }
    }
}

pub fn needle_view(app: &AppState, cx: &mut Cx<AppState>) -> El {
    let rem = rem_size_for_width(cx.window_width());
    let palette = Palette::for_dark(cx.system_dark());
    let mechanism_state = app.plots.needle.clone();
    let waveform_state = app.plots.needle.clone();
    let calibration_state = app.plots.needle.clone();
    let target = app.plots.needle.range.clamp_mm(app.plots.needle.target_mm);
    let min_mm = app.plots.needle.range.min_mm;
    let max_mm = app.plots.needle.range.max_mm;
    let calibrated = app.plots.needle.range.calibrated;
    let configured_channel = configured_lvdt_channel(app.plots.selected_channel);
    let channel_label = app
        .plots
        .needle
        .replay_lvdt_channel
        .map(native_stream_types::LvdtChannel::label)
        .unwrap_or_else(|| scope_channel_label(app.plots.selected_channel));
    let replay_status_text = needle_replay_status_text(&app.plots.needle, configured_channel);
    let mode_label = if app.plots.needle_exploded {
        "Exploded"
    } else {
        "Compact"
    };
    let target_label = if calibrated {
        "Target position in millimetres"
    } else {
        "Uncalibrated, target locked"
    };
    let mechanics_canvas = canvas_with(move |size, _| {
        let width = size.first().copied().unwrap_or(0.0);
        let height = size.get(1).copied().unwrap_or(0.0);
        needle_mechanism_shape(&mechanism_state, width, height, rem, palette)
    })
    .key("needle-mechanism-plot")
    .role("slider")
    .label("Needle displacement and target")
    .a11y_value(target_label)
    .range_value(target, min_mm, max_mm)
    .w_full()
    .h(rem * NEEDLE_CANVAS_HEIGHT_REM)
    .focusable(true)
    .on_drag(move |app: &mut AppState, drag: &mut Drag, _tx: &mut Tx| {
        let action = match drag.phase {
            Phase::Down => {
                let Some(axis_fraction) = app
                    .plots
                    .needle
                    .target_axis_fraction_at(drag.x, drag.w, drag.h, rem)
                else {
                    return;
                };
                NeedleAction::BeginTargetDrag { axis_fraction }
            }
            Phase::Move => {
                let Some(axis_fraction) = app
                    .plots
                    .needle
                    .target_axis_fraction_at(drag.x, drag.w, drag.h, rem)
                else {
                    return;
                };
                NeedleAction::UpdateTargetDrag { axis_fraction }
            }
            Phase::Up => {
                if drag.cancelled() {
                    NeedleAction::CancelGesture
                } else {
                    NeedleAction::FinishTargetDrag
                }
            }
        };
        app.plots.needle.apply(action);
    })
    .on_key(
        move |app: &mut AppState, event: &KeyEvent, _tx: &mut Tx| -> bool {
            let Some(action) = NeedleKeyAction::from_key_event(event) else {
                return false;
            };
            match action {
                NeedleKeyAction::NudgeLeft => app.plots.needle.apply(NeedleAction::NudgeTarget {
                    delta_mm: -TARGET_NUDGE_STEP_MM,
                }),
                NeedleKeyAction::NudgeRight => app.plots.needle.apply(NeedleAction::NudgeTarget {
                    delta_mm: TARGET_NUDGE_STEP_MM,
                }),
                NeedleKeyAction::Home => app
                    .plots
                    .needle
                    .apply(NeedleAction::SetTargetMm { mm: 0.0 }),
                NeedleKeyAction::Escape => app.plots.needle.apply(NeedleAction::CancelGesture),
            };
            true
        },
    );
    let waveform_canvas = canvas_with(move |size, _| {
        let width = size.first().copied().unwrap_or(0.0);
        let height = size.get(1).copied().unwrap_or(0.0);
        needle_waveform_shape(&waveform_state, width, height, rem, palette)
    })
    .key("needle-waveform-plot")
    .role("img")
    .label("Drive waveform and LVDT signal")
    .w_full()
    .h(rem * NEEDLE_WAVEFORM_HEIGHT_REM);
    let calibration_canvas = canvas_with(move |size, _| {
        let width = size.first().copied().unwrap_or(0.0);
        let height = size.get(1).copied().unwrap_or(0.0);
        needle_calibration_shape(&calibration_state, width, height, rem, palette)
    })
    .key("needle-calibration-graph")
    .role("group")
    .label("LVDT calibration graph and handles")
    .w_full()
    .h(rem * NEEDLE_CALIBRATION_GRAPH_HEIGHT_REM)
    .focusable(true)
    .on_drag(
        move |app: &mut AppState, drag: &mut Drag, _tx: &mut Tx| match drag.phase {
            Phase::Down => {
                if let Some(slot) = app
                    .plots
                    .needle
                    .calibration_handle_at(drag.x, drag.w, drag.h, rem)
                {
                    app.plots.needle.apply(NeedleAction::BeginCalibrationDrag {
                        slot,
                        x: drag.x,
                        width: drag.w,
                        height: drag.h,
                        rem,
                    });
                }
            }
            Phase::Move => {
                app.plots.needle.apply(NeedleAction::UpdateCalibrationDrag {
                    x: drag.x,
                    width: drag.w,
                    height: drag.h,
                    rem,
                });
            }
            Phase::Up => {
                if drag.cancelled() {
                    app.plots.needle.apply(NeedleAction::CancelGesture);
                } else {
                    app.plots.needle.apply(NeedleAction::FinishCalibrationDrag);
                }
            }
        },
    );
    col()
        .key("needle-pane")
        .role("group")
        .label("Needle")
        .w_full()
        .gap(rem * SPACE_XS_REM)
        .child(
            row()
                .key("needle-header")
                .items_center()
                .gap(rem * SPACE_SM_REM)
                .child(text("Needle").color(Palette::color(palette.text)))
                .child(text(channel_label).color(Palette::color(palette.secondary)))
                .child(text(mode_label).color(Palette::color(palette.secondary)))
                .children(replay_status_text.map(|status| {
                    text(status)
                        .key("needle-lvdt-status")
                        .color(Palette::color(palette.secondary))
                })),
        )
        .child(mechanics_canvas)
        .child(waveform_canvas)
        .child(calibration_canvas)
}

#[cfg(test)]
mod tests {
    use super::super::needle_math::WaveformFunction;
    use super::super::replay_lvdt::ReplayLvdtModel;
    use super::super::style::assert_shape_finite_bounded;
    use super::*;
    use capture_protocol_core::{ReplayLvdtBatch, ReplayLvdtStatus as WireReplayLvdtStatus};
    use native_stream_types::{LvdtChannel, LvdtReplaySample};

    fn replay_batch(
        generation: u64,
        sequence: u64,
        reset: bool,
        status: WireReplayLvdtStatus,
        channel: Option<LvdtChannel>,
        samples: &[(u64, f64)],
    ) -> ReplayLvdtBatch {
        ReplayLvdtBatch {
            generation,
            sequence,
            reset,
            status,
            channel,
            samples: samples
                .iter()
                .map(|&(sensor_time_us, voltage_v)| LvdtReplaySample {
                    sensor_time_us,
                    voltage_v,
                })
                .collect(),
        }
    }

    fn calibration() -> NeedleCalibration {
        calibration_from_points(
            CalibrationPoint {
                position_mm: -0.5,
                voltage_v: -0.5,
                captured_unix_ms: 1_000,
            },
            CalibrationPoint {
                position_mm: 0.5,
                voltage_v: 0.5,
                captured_unix_ms: 2_000,
            },
            3_000,
        )
        .expect("calibration")
    }

    #[test]
    fn target_drag_clamps_and_locks_without_calibration() {
        let mut state = NeedlePlotState::default();
        assert!(!state.apply(NeedleAction::SetTargetMm { mm: 1.0 }));
        assert!(!state.apply(NeedleAction::BeginTargetDrag { axis_fraction: 0.5 }));
        assert_eq!(state.target_mm(), 0.0);
        assert!(state.apply(NeedleAction::SetCalibration(Some(calibration()))));
        assert!(state.range.calibrated);
        assert!(state.apply(NeedleAction::BeginTargetDrag { axis_fraction: 0.5 }));
        assert!((state.target_mm() - 1.0).abs() < 1e-12);
        assert!(state.gesture.is_target_dragging());
        assert!(state.apply(NeedleAction::UpdateTargetDrag { axis_fraction: 3.0 }));
        assert!((state.target_mm() - 2.0).abs() < 1e-12);
        assert!(state.apply(NeedleAction::UpdateTargetDrag {
            axis_fraction: -3.0
        }));
        assert!((state.target_mm() + 2.0).abs() < 1e-12);
        assert!(state.apply(NeedleAction::FinishTargetDrag));
        assert!(!state.gesture.is_target_dragging());
        assert!(state.apply(NeedleAction::NudgeTarget { delta_mm: 0.05 }));
        assert!((state.target_mm() + 1.95).abs() < 1e-12);
        assert!(state.apply(NeedleAction::SetTargetMm { mm: 0.25 }));
        let tighter =
            NeedleTravelRange::derive(Some(&calibration()), Some(0.8), NeedleSoftLimits::default());
        assert!(state.apply(NeedleAction::SyncRange(tighter)));
        assert!((state.target_mm() - 0.25).abs() < 1e-12);
        assert!(state.apply(NeedleAction::SetTargetMm { mm: 1.2 }));
        assert!((state.target_mm() - 0.8).abs() < 1e-12);
        let locked = NeedleTravelRange::derive(None, None, NeedleSoftLimits::default());
        assert!(state.apply(NeedleAction::SyncRange(locked)));
        assert_eq!(state.target_mm(), 0.0);
        assert!(!state.apply(NeedleAction::BeginTargetDrag { axis_fraction: 0.0 }));
        assert!(state.apply(NeedleAction::SetCalibration(None)));
        assert!(!state.apply(NeedleAction::SetCalibration(None)));
    }

    #[test]
    fn calibration_drag_places_points_clamps_handles_and_separation() {
        let mut state = NeedlePlotState::default();
        let width = 600.0;
        let height = 200.0;
        let rem = 16.0;
        assert!(state.apply(NeedleAction::SetCalibration(Some(calibration()))));
        state.live_voltage_v = Some(-0.5);
        state.live_captured_unix_ms = 1_000;
        let center_a = state
            .calibration_handle_center(CaptureSlot::A, width, height, rem)
            .expect("handle A");
        assert_eq!(
            state.calibration_handle_at(center_a[0], width, height, rem),
            Some(CaptureSlot::A)
        );
        assert!(state.apply(NeedleAction::BeginCalibrationDrag {
            slot: CaptureSlot::A,
            x: center_a[0],
            width,
            height,
            rem,
        }));
        assert_eq!(state.gesture.calibration_slot(), Some(CaptureSlot::A));
        let point_a = state.point_a.expect("point A");
        assert!((point_a.voltage_v + 0.5).abs() < 1e-12);
        assert!((point_a.position_mm + 0.5).abs() < 1e-4);
        state.live_voltage_v = Some(0.5);
        state.live_captured_unix_ms = 2_000;
        let center_b = state
            .calibration_handle_center(CaptureSlot::B, width, height, rem)
            .expect("handle B");
        assert!(state.apply(NeedleAction::BeginCalibrationDrag {
            slot: CaptureSlot::B,
            x: center_b[0],
            width,
            height,
            rem,
        }));
        let point_b = state.point_b.expect("point B");
        assert!((point_b.voltage_v - 0.5).abs() < 1e-12);
        assert!((point_b.position_mm - 0.5).abs() < 1e-4);
        assert!((state.separation_mm - 1.0).abs() < 1e-4);
        let draft = state.draft_calibration(3_000).expect("draft calibration");
        assert!((draft.volts_per_mm - 1.0).abs() < 1e-4);
        assert!(state.apply(NeedleAction::UpdateCalibrationDrag {
            x: center_b[0] + 10.0,
            width,
            height,
            rem,
        }));
        assert!(state.apply(NeedleAction::FinishCalibrationDrag));
        assert_eq!(state.gesture, NeedleGesture::Idle);
        assert!(!state.apply(NeedleAction::UpdateCalibrationDrag {
            x: center_b[0] + 20.0,
            width,
            height,
            rem,
        }));
        assert!(state.apply(NeedleAction::SetSeparationMm(2.0)));
        assert!((state.separation_mm - 2.0).abs() < 1e-12);
        assert!((state.point_a.expect("A").position_mm + 1.0).abs() < 1e-12);
        assert!((state.point_b.expect("B").position_mm - 1.0).abs() < 1e-12);
        assert!(!state.apply(NeedleAction::SetSeparationMm(0.0)));
        assert!(state.apply(NeedleAction::BeginTargetDrag { axis_fraction: 0.1 }));
        assert_eq!(state.gesture, NeedleGesture::TargetDrag);
        assert!(state.apply(NeedleAction::CancelGesture));
        assert_eq!(state.gesture, NeedleGesture::Idle);
        assert!(!state.apply(NeedleAction::CancelGesture));
    }

    #[test]
    fn calibration_handle_hit_clamps_port_position_to_minimum_separation() {
        let mut state = NeedlePlotState::default();
        let width = 600.0;
        let height = 200.0;
        let rem = 16.0;
        state.live_voltage_v = Some(0.2);
        state.live_captured_unix_ms = 10;
        let center_a = state
            .calibration_handle_center(CaptureSlot::A, width, height, rem)
            .expect("handle A");
        assert!(state.apply(NeedleAction::BeginCalibrationDrag {
            slot: CaptureSlot::A,
            x: center_a[0],
            width,
            height,
            rem,
        }));
        let first = state.point_a.expect("point A");
        let handle_a = state
            .calibration_handle_center(CaptureSlot::A, width, height, rem)
            .expect("updated handle A");
        assert!(state.apply(NeedleAction::BeginCalibrationDrag {
            slot: CaptureSlot::B,
            x: handle_a[0],
            width,
            height,
            rem,
        }));
        let second = state.point_b.expect("point B");
        assert!(
            (second.position_mm - first.position_mm).abs() >= MIN_CALIBRATION_SEPARATION_MM - 1e-9
        );
    }

    #[test]
    fn observation_rebuilds_bounded_trace_motion_and_envelope() {
        let mut state = NeedlePlotState::default();
        assert!(state.apply(NeedleAction::SetCalibration(Some(calibration()))));
        let mut samples = Vec::new();
        for index in 0..300u64 {
            samples.push(LvdtObservation {
                measured_unix_ms: 1_000 + index,
                mean_voltage_v: index as f64 * 0.001 - 0.1,
                peak_to_peak_voltage_v: None,
            });
        }
        let observation = NeedleObservation {
            live_voltage_v: Some(0.25),
            live_peak_to_peak_v: Some(0.5),
            live_captured_unix_ms: 1_300,
            live_status: LvdtLiveStatus::Measured,
            scope_half_travel_mm: Some(0.8),
            samples,
            now_unix_ms: 2_000,
            window_ms: 2_000.0,
            phase: 0.25,
        };
        assert!(state.observe(&observation));
        assert_eq!(state.trace.len(), LVDT_HISTORY_CAPACITY);
        assert!((state.range.min_mm + 0.8).abs() < 1e-12);
        assert!((state.range.max_mm - 0.8).abs() < 1e-12);
        assert!(state.range.scope_limited);
        assert!(matches!(state.motion, NeedleMotion::MeasuredLvdt { .. }));
        assert!(state.motion.live());
        assert!((state.motion.center_mm() - 0.25).abs() < 1e-12);
        assert!((state.motion.amplitude_mm() - 0.25).abs() < 1e-12);
        assert!((state.envelope.peak_extension_mm().expect("ext") - 0.5).abs() < 1e-12);
        assert_eq!(state.phase, 0.25);
        assert!(!state.observe(&observation));
        let mut stale = observation.clone();
        stale.now_unix_ms = 7_300;
        stale.window_ms = 8_000.0;
        assert!(state.observe(&stale));
        assert!(!state.motion.live());
        assert_eq!(state.motion.amplitude_mm(), 0.0);
        assert!(state.set_phase(0.5));
        assert!(!state.set_phase(0.5));
        assert!(!state.set_phase(f32::NAN));
        let mut waveform = AppliedWaveform::default();
        waveform.function = WaveformFunction::Ramp;
        assert!(state.set_waveform(waveform));
        assert!(!state.set_waveform(waveform));
        assert!(state.set_soft_limits(NeedleSoftLimits {
            min_mm: -1.0,
            max_mm: 1.0
        }));
        assert!((state.range.max_mm - 0.8).abs() < 1e-12);
        let draft = state
            .draft_calibration(3_000)
            .expect_err("no calibration points");
        assert!(matches!(draft, PlotError::MissingPointA));
    }

    #[test]
    fn needle_shapes_are_finite_and_bounded() {
        let palette = Palette::DARK;
        let mut state = NeedlePlotState::default();
        let mechanism = needle_mechanism_shape(&state, 640.0, 260.0, 16.0, palette);
        assert!(!mechanism.is_empty());
        assert_shape_finite_bounded(&mechanism, 640.0, 260.0);
        let waveform = needle_waveform_shape(&state, 640.0, 220.0, 16.0, palette);
        assert!(!waveform.is_empty());
        assert_shape_finite_bounded(&waveform, 640.0, 220.0);
        let calibration_shape = needle_calibration_shape(&state, 640.0, 220.0, 16.0, palette);
        assert!(!calibration_shape.is_empty());
        assert_shape_finite_bounded(&calibration_shape, 640.0, 220.0);
        assert!(state.apply(NeedleAction::SetCalibration(Some(calibration()))));
        state.live_voltage_v = Some(-0.5);
        state.live_captured_unix_ms = 1_000;
        let center_a = state
            .calibration_handle_center(CaptureSlot::A, 640.0, 220.0, 16.0)
            .expect("handle A");
        assert!(state.apply(NeedleAction::BeginCalibrationDrag {
            slot: CaptureSlot::A,
            x: center_a[0],
            width: 640.0,
            height: 220.0,
            rem: 16.0,
        }));
        let observation = NeedleObservation {
            live_voltage_v: Some(0.25),
            live_peak_to_peak_v: Some(0.5),
            live_captured_unix_ms: 1_300,
            live_status: LvdtLiveStatus::Measured,
            scope_half_travel_mm: Some(0.8),
            samples: (0..64u64)
                .map(|index| LvdtObservation {
                    measured_unix_ms: 1_000 + index,
                    mean_voltage_v: index as f64 * 0.005 - 0.15,
                    peak_to_peak_voltage_v: None,
                })
                .collect(),
            now_unix_ms: 2_000,
            window_ms: 2_000.0,
            phase: 0.6,
        };
        assert!(state.observe(&observation));
        assert!(state.apply(NeedleAction::SetTargetMm { mm: 0.6 }));
        assert!(state.apply(NeedleAction::BeginTargetDrag {
            axis_fraction: 0.25
        }));
        let mechanism = needle_mechanism_shape(&state, 640.0, 260.0, 16.0, palette);
        assert_shape_finite_bounded(&mechanism, 640.0, 260.0);
        let waveform = needle_waveform_shape(&state, 640.0, 220.0, 16.0, palette);
        assert_shape_finite_bounded(&waveform, 640.0, 220.0);
        let calibration_shape = needle_calibration_shape(&state, 640.0, 220.0, 16.0, palette);
        assert_shape_finite_bounded(&calibration_shape, 640.0, 220.0);
        assert!(mechanism.retained_bytes() < 512 * 1024);
        assert!(waveform.retained_bytes() < 512 * 1024);
        assert!(calibration_shape.retained_bytes() < 512 * 1024);
    }

    #[test]
    fn replay_lvdt_drives_needle_position_from_measured_samples() {
        let mut state = NeedlePlotState::default();
        assert!(state.apply(NeedleAction::SetCalibration(Some(calibration()))));
        let mut model = ReplayLvdtModel::default();
        assert!(model.mark_waiting());
        assert!(model.ingest_batch(replay_batch(
            11,
            1,
            true,
            WireReplayLvdtStatus::Aligned,
            Some(LvdtChannel::Three),
            &[(1_000_000, -0.5), (1_500_000, 0.25), (2_000_000, 0.5)],
        )));
        assert!(model.set_cursor(Some(1_500_000)));
        let observation = model.observation(state.calibration.as_ref(), state.window_seconds);
        assert!(state.apply_replay_lvdt(&observation));
        assert_eq!(state.replay_lvdt_status, ReplayLvdtStatus::Aligned);
        assert_eq!(state.replay_lvdt_channel, Some(LvdtChannel::Three));
        assert_eq!(state.replay_cursor_us, Some(1_500_000));
        assert!(matches!(
            state.motion,
            NeedleMotion::ReplayMeasuredLvdt { .. }
        ));
        let position = needle_position_mm(&state.motion, &AppliedWaveform::default(), 0.0);
        assert!((position - 0.25).abs() < 1e-9);
        let later = needle_position_mm(&state.motion, &AppliedWaveform::default(), 0.5);
        assert!((later - position).abs() < 1e-12);
        assert!(!state.trace.is_empty());
        assert!(!state.apply_replay_lvdt(&observation));
        let palette = Palette::DARK;
        let mechanism = needle_mechanism_shape(&state, 640.0, 260.0, 16.0, palette);
        assert_shape_finite_bounded(&mechanism, 640.0, 260.0);
        let waveform = needle_waveform_shape(&state, 640.0, 220.0, 16.0, palette);
        assert_shape_finite_bounded(&waveform, 640.0, 220.0);

        let mut unavailable_model = ReplayLvdtModel::default();
        assert!(unavailable_model.mark_waiting());
        assert!(unavailable_model.ingest_batch(replay_batch(
            12,
            1,
            true,
            WireReplayLvdtStatus::Absent,
            None,
            &[],
        )));
        let absent =
            unavailable_model.observation(state.calibration.as_ref(), state.window_seconds);
        assert!(state.apply_replay_lvdt(&absent));
        assert_eq!(state.replay_lvdt_status, ReplayLvdtStatus::Absent);
        assert_eq!(state.motion, NeedleMotion::Unavailable);
        assert!(state.trace.is_empty());
        assert_eq!(state.replay_lvdt_channel, None);
    }

    #[test]
    fn replay_lvdt_uncalibrated_keeps_measurements_in_volts_and_reports_status() {
        let mut state = NeedlePlotState::default();
        let mut model = ReplayLvdtModel::default();
        assert!(model.mark_waiting());
        assert!(model.ingest_batch(replay_batch(
            21,
            1,
            true,
            WireReplayLvdtStatus::Aligned,
            Some(LvdtChannel::Two),
            &[(1_000_000, 0.4)],
        )));
        assert!(model.set_cursor(Some(1_000_000)));
        let observation = model.observation(state.calibration.as_ref(), state.window_seconds);
        assert!(state.apply_replay_lvdt(&observation));
        assert!(matches!(
            state.motion,
            NeedleMotion::Uncalibrated {
                raw_mean_voltage_v: Some(value)
            } if (value - 0.4).abs() < 1e-12
        ));
        assert_eq!(
            needle_position_mm(&state.motion, &AppliedWaveform::default(), 0.0),
            0.0
        );
        assert_eq!(
            needle_replay_status_text(&state, LvdtChannel::Two).as_deref(),
            Some("LVDT replay · uncalibrated (showing volts)")
        );
        assert_eq!(
            needle_replay_status_text(&state, LvdtChannel::Four).as_deref(),
            Some("LVDT replay on CH2 · calibration saved for CH4 is not applied (showing volts)")
        );
        assert!(state.apply(NeedleAction::SetCalibration(Some(calibration()))));
        let calibrated = model.observation(state.calibration.as_ref(), state.window_seconds);
        assert!(state.apply_replay_lvdt(&calibrated));
        assert_eq!(
            needle_replay_status_text(&state, LvdtChannel::Two).as_deref(),
            Some("LVDT replay · measured displacement")
        );
        assert!(state.set_window_seconds(12.0));
        assert!((state.window_seconds - MAX_PREVIEW_WINDOW_S).abs() < 1e-12);
        assert!(!state.set_window_seconds(f64::NAN));
    }

    #[test]
    fn target_geometry_and_key_mapping_are_pure() {
        let mut state = NeedlePlotState::default();
        assert!(state.apply(NeedleAction::SetCalibration(Some(calibration()))));
        let fraction = state
            .target_axis_fraction_at(320.0, 640.0, 260.0, 16.0)
            .expect("axis fraction");
        assert!(fraction.is_finite());
        assert!((-1.0..=1.0).contains(&fraction));
        assert_eq!(
            state.target_axis_fraction_at(f32::NAN, 640.0, 260.0, 16.0),
            None
        );
        assert_eq!(state.target_axis_fraction_at(320.0, 0.0, 260.0, 16.0), None);
        assert_eq!(
            NeedleKeyAction::from_key_event(&KeyEvent::from(Key::Left)),
            Some(NeedleKeyAction::NudgeLeft)
        );
        assert_eq!(
            NeedleKeyAction::from_key_event(&KeyEvent::from(Key::Home)),
            Some(NeedleKeyAction::Home)
        );
        assert_eq!(
            NeedleKeyAction::from_key_event(&KeyEvent::from(Key::Escape)),
            Some(NeedleKeyAction::Escape)
        );
        assert_eq!(
            NeedleKeyAction::from_key_event(&KeyEvent::from(Key::Text("x".into()))),
            None
        );
        assert_eq!(scope_channel_label(0), "CH1");
        assert_eq!(scope_channel_label(8), "CH4");
    }
}
