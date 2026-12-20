use std::collections::VecDeque;
use std::f64::consts::TAU;

use native_stream_types::LvdtReplaySample;

use crate::rune_ui::Palette;
use crate::rune_ui::tokens::MIN_REM;

use super::error::{PlotError, validate_separation_mm};
use super::math::{PlotRect, ValueAxis, clamp_f64, clamp_unit, finite_f64};

pub const MIN_CALIBRATION_SEPARATION_MM: f64 = 0.05;
pub const DEFAULT_CALIBRATION_SEPARATION_MM: f64 = 1.0;
pub const TARGET_NUDGE_STEP_MM: f64 = 0.05;
pub const LVDT_HISTORY_CAPACITY: usize = 256;
pub const STALE_READING_MS: u64 = 5_000;
pub const LIMIT_APPROACH_MARGIN_FRACTION: f64 = 0.2;
pub const DEFAULT_PREVIEW_WINDOW_S: f64 = 4.0;
pub const MIN_PREVIEW_WINDOW_S: f64 = 0.5;
pub const MAX_PREVIEW_WINDOW_S: f64 = 8.0;
pub const ESTIMATE_AMPLITUDE_MIN_FRACTION: f64 = 0.25;
pub const ESTIMATE_AMPLITUDE_MAX_FRACTION: f64 = 0.8;
pub const ESTIMATE_REFERENCE_VPP: f64 = 1.0;
pub const WAVEFORM_TRACE_SEGMENTS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NeedleSoftLimits {
    pub min_mm: f64,
    pub max_mm: f64,
}

impl Default for NeedleSoftLimits {
    fn default() -> Self {
        Self {
            min_mm: -2.0,
            max_mm: 2.0,
        }
    }
}

impl NeedleSoftLimits {
    pub fn validate(&self) -> Result<(), PlotError> {
        if !self.min_mm.is_finite() || !self.max_mm.is_finite() {
            return Err(PlotError::InvalidSoftLimits);
        }
        if self.min_mm >= 0.0 || self.max_mm <= 0.0 || self.min_mm >= self.max_mm {
            return Err(PlotError::InvalidSoftLimits);
        }
        Ok(())
    }

    pub fn span_mm(&self) -> f64 {
        self.max_mm - self.min_mm
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CalibrationDirection {
    #[default]
    AToBExtends,
    AToBRetracts,
}

impl CalibrationDirection {
    pub fn label(self) -> &'static str {
        match self {
            Self::AToBExtends => "A to B extends",
            Self::AToBRetracts => "A to B retracts",
        }
    }

    pub fn positions_mm(self, separation_mm: f64) -> Result<(f64, f64), PlotError> {
        validate_separation_mm(separation_mm)?;
        let half = separation_mm / 2.0;
        Ok(match self {
            Self::AToBExtends => (-half, half),
            Self::AToBRetracts => (half, -half),
        })
    }
}

pub fn calibration_direction_for_positions(
    point_a_mm: f64,
    point_b_mm: f64,
) -> CalibrationDirection {
    if point_b_mm >= point_a_mm {
        CalibrationDirection::AToBExtends
    } else {
        CalibrationDirection::AToBRetracts
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CalibrationPoint {
    pub position_mm: f64,
    pub voltage_v: f64,
    pub captured_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NeedleCalibration {
    pub zero_voltage_v: f64,
    pub volts_per_mm: f64,
    pub calibrated_unix_ms: u64,
}

impl NeedleCalibration {
    pub fn validate(&self) -> Result<(), PlotError> {
        if !self.zero_voltage_v.is_finite() {
            return Err(PlotError::NonFiniteField {
                field: "calibration zero voltage",
            });
        }
        if !self.volts_per_mm.is_finite() || self.volts_per_mm == 0.0 {
            return Err(PlotError::CalibrationSlopeInvalid);
        }
        Ok(())
    }

    pub fn displacement_mm(&self, mean_voltage_v: f64) -> Result<f64, PlotError> {
        self.validate()?;
        let voltage = finite_f64(mean_voltage_v).ok_or(PlotError::NonFiniteField {
            field: "LVDT voltage",
        })?;
        let mm = (voltage - self.zero_voltage_v) / self.volts_per_mm;
        finite_f64(mm).ok_or(PlotError::NonFiniteField {
            field: "LVDT displacement",
        })
    }

    pub fn peak_to_peak_mm(&self, peak_to_peak_voltage_v: f64) -> Result<f64, PlotError> {
        self.validate()?;
        let voltage = finite_f64(peak_to_peak_voltage_v)
            .filter(|value| *value >= 0.0)
            .ok_or(PlotError::NonFiniteField {
                field: "LVDT peak-to-peak voltage",
            })?;
        let mm = voltage / self.volts_per_mm.abs();
        finite_f64(mm).ok_or(PlotError::NonFiniteField {
            field: "LVDT peak-to-peak displacement",
        })
    }

    pub fn voltage_for_mm(&self, position_mm: f64) -> f64 {
        if !position_mm.is_finite() || self.validate().is_err() {
            return self.zero_voltage_v;
        }
        self.zero_voltage_v + self.volts_per_mm * position_mm
    }
}

pub fn calibration_from_points(
    point_a: CalibrationPoint,
    point_b: CalibrationPoint,
    calibrated_unix_ms: u64,
) -> Result<NeedleCalibration, PlotError> {
    if !point_a.voltage_v.is_finite() || !point_b.voltage_v.is_finite() {
        return Err(PlotError::NonFiniteField {
            field: "calibration point voltage",
        });
    }
    if !point_a.position_mm.is_finite() || !point_b.position_mm.is_finite() {
        return Err(PlotError::NonFiniteField {
            field: "calibration point position",
        });
    }
    let delta_mm = point_b.position_mm - point_a.position_mm;
    if !delta_mm.is_finite() || delta_mm == 0.0 {
        return Err(PlotError::CalibrationPointsOverlap);
    }
    let volts_per_mm = (point_b.voltage_v - point_a.voltage_v) / delta_mm;
    if !volts_per_mm.is_finite() || volts_per_mm == 0.0 {
        return Err(PlotError::CalibrationSlopeInvalid);
    }
    let zero_voltage_v = point_a.voltage_v - volts_per_mm * point_a.position_mm;
    if !zero_voltage_v.is_finite() {
        return Err(PlotError::NonFiniteField {
            field: "calibration zero voltage",
        });
    }
    Ok(NeedleCalibration {
        zero_voltage_v,
        volts_per_mm,
        calibrated_unix_ms,
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NeedleTravelRange {
    pub soft_limits: NeedleSoftLimits,
    pub min_mm: f64,
    pub max_mm: f64,
    pub calibrated: bool,
    pub scope_limited: bool,
    pub scope_half_travel_mm: Option<f64>,
}

impl NeedleTravelRange {
    pub fn derive(
        calibration: Option<&NeedleCalibration>,
        scope_half_travel_mm: Option<f64>,
        soft_limits: NeedleSoftLimits,
    ) -> Self {
        let soft = if soft_limits.validate().is_ok() {
            soft_limits
        } else {
            NeedleSoftLimits::default()
        };
        let Some(_validated_calibration) =
            calibration.filter(|calibration| calibration.validate().is_ok())
        else {
            return Self {
                soft_limits: soft,
                min_mm: soft.min_mm,
                max_mm: soft.max_mm,
                calibrated: false,
                scope_limited: false,
                scope_half_travel_mm: None,
            };
        };
        let scope_half = scope_half_travel_mm.filter(|half| half.is_finite() && *half > 0.0);
        let (min_mm, max_mm, scope_limited) = match scope_half {
            Some(half) => {
                let low = soft.min_mm.max(-half);
                let high = soft.max_mm.min(half);
                if low < high {
                    (
                        low,
                        high,
                        low > soft.min_mm + 1e-9 || high < soft.max_mm - 1e-9,
                    )
                } else {
                    (soft.min_mm, soft.max_mm, false)
                }
            }
            None => (soft.min_mm, soft.max_mm, false),
        };
        Self {
            soft_limits: soft,
            min_mm,
            max_mm,
            calibrated: true,
            scope_limited,
            scope_half_travel_mm: scope_half,
        }
    }

    pub fn clamp_mm(&self, mm: f64) -> f64 {
        if !mm.is_finite() {
            return 0.0;
        }
        clamp_f64(mm, self.min_mm, self.max_mm)
    }

    pub fn axis_fraction_for_mm(&self, mm: f64) -> f64 {
        let clamped = self.clamp_mm(mm);
        if clamped >= 0.0 {
            clamped / self.max_mm.max(1e-9)
        } else {
            clamped / (-self.min_mm).max(1e-9)
        }
    }

    pub fn target_from_axis_fraction(&self, fraction: f64) -> Option<f64> {
        if !self.calibrated || !fraction.is_finite() {
            return None;
        }
        let clamped = clamp_f64(fraction, -1.0, 1.0);
        let raw = if clamped >= 0.0 {
            clamped * self.max_mm
        } else {
            clamped * (-self.min_mm)
        };
        Some(self.clamp_mm(raw))
    }

    pub fn clamp_point_mm(&self, mm: f64, other_mm: Option<f64>) -> f64 {
        let clamped = self.clamp_mm(mm);
        let Some(other) = other_mm.filter(|other| other.is_finite()) else {
            return clamped;
        };
        let delta = clamped - other;
        if delta.abs() >= MIN_CALIBRATION_SEPARATION_MM {
            return clamped;
        }
        let direction = if delta >= 0.0 { 1.0 } else { -1.0 };
        let candidate = self.clamp_mm(other + direction * MIN_CALIBRATION_SEPARATION_MM);
        if (candidate - other).abs() >= MIN_CALIBRATION_SEPARATION_MM - 1e-12 {
            candidate
        } else {
            self.clamp_mm(other - direction * MIN_CALIBRATION_SEPARATION_MM)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CalibrationDomain {
    pub min_mm: f64,
    pub max_mm: f64,
    pub min_v: f64,
    pub max_v: f64,
}

impl Default for CalibrationDomain {
    fn default() -> Self {
        Self {
            min_mm: -1.0,
            max_mm: 1.0,
            min_v: -1.0,
            max_v: 1.0,
        }
    }
}

impl CalibrationDomain {
    pub fn derive(
        limits: NeedleSoftLimits,
        point_a: Option<CalibrationPoint>,
        point_b: Option<CalibrationPoint>,
        calibration: Option<&NeedleCalibration>,
        candidate: Option<&NeedleCalibration>,
        live_voltage_v: Option<f64>,
    ) -> Self {
        let limits = if limits.validate().is_ok() {
            limits
        } else {
            NeedleSoftLimits::default()
        };
        let mut min_mm = limits.min_mm.min(-1.0);
        let mut max_mm = limits.max_mm.max(1.0);
        for point in [point_a, point_b].into_iter().flatten() {
            if point.position_mm.is_finite() {
                min_mm = min_mm.min(point.position_mm);
                max_mm = max_mm.max(point.position_mm);
            }
        }
        let span_mm = (max_mm - min_mm).max(0.1);
        let min_mm = min_mm - span_mm * 0.08;
        let max_mm = max_mm + span_mm * 0.08;
        let mut min_v = -1.0_f64;
        let mut max_v = 1.0_f64;
        let mut include_voltage = |value: f64| {
            if value.is_finite() {
                min_v = min_v.min(value);
                max_v = max_v.max(value);
            }
        };
        for point in [point_a, point_b].into_iter().flatten() {
            include_voltage(point.voltage_v);
        }
        if let Some(voltage) = live_voltage_v {
            include_voltage(voltage);
        }
        for line in [calibration, candidate].into_iter().flatten() {
            include_voltage(line.voltage_for_mm(min_mm));
            include_voltage(line.voltage_for_mm(max_mm));
        }
        let voltage_span = (max_v - min_v).max(0.1);
        Self {
            min_mm,
            max_mm,
            min_v: min_v - voltage_span * 0.1,
            max_v: max_v + voltage_span * 0.1,
        }
    }

    pub fn fraction_x(&self, mm: f64) -> f32 {
        if !mm.is_finite() || self.max_mm <= self.min_mm {
            return 0.5;
        }
        clamp_unit(((mm - self.min_mm) / (self.max_mm - self.min_mm)) as f32)
    }

    pub fn fraction_y(&self, voltage: f64) -> f32 {
        if !voltage.is_finite() || self.max_v <= self.min_v {
            return 0.5;
        }
        clamp_unit(((self.max_v - voltage) / (self.max_v - self.min_v)) as f32)
    }

    pub fn x_pixel(&self, mm: f64, plot: PlotRect) -> f32 {
        plot.left + self.fraction_x(mm) * plot.width
    }

    pub fn y_pixel(&self, voltage: f64, plot: PlotRect) -> f32 {
        plot.top + self.fraction_y(voltage) * plot.height
    }

    pub fn mm_at_pixel(&self, plot: PlotRect, window_x: f32) -> f64 {
        let fraction = plot.fraction_x(window_x).unwrap_or(0.5);
        self.min_mm + f64::from(fraction) * (self.max_mm - self.min_mm)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MechanicsGeometry {
    pub origin_y: f32,
    pub height: f32,
    pub center_y: f32,
    pub half_height: f32,
    pub body_left: f32,
    pub body_width: f32,
    pub body_right: f32,
    pub zero_x: f32,
    pub half_travel: f32,
    pub rem: f32,
}

impl MechanicsGeometry {
    pub fn from_frame(plot: PlotRect, origin_y: f32, height: f32, rem: f32) -> Self {
        let origin_y = if origin_y.is_finite() { origin_y } else { 0.0 };
        let height = if height.is_finite() && height > 0.0 {
            height
        } else {
            plot.height
        };
        let rem = if rem.is_finite() && rem > 0.0 {
            rem
        } else {
            MIN_REM
        };
        let center_y = origin_y + height * 0.54;
        let half_height = height * 0.5;
        let body_left = plot.left;
        let body_width = plot.width * 0.28;
        let body_right = body_left + body_width;
        let zero_x = plot.left + plot.width * 0.66;
        let half_travel =
            ((zero_x - body_right).max(0.0) * 0.72).min((plot.right() - zero_x).max(0.0) * 0.82);
        Self {
            origin_y,
            height,
            center_y,
            half_height,
            body_left,
            body_width,
            body_right,
            zero_x,
            half_travel,
            rem,
        }
    }

    pub fn axis_fraction_at(&self, x: f32) -> f64 {
        if !x.is_finite() || self.half_travel <= 1e-6 {
            return 0.0;
        }
        let raw = f64::from((x - self.zero_x) / self.half_travel);
        if raw.is_finite() {
            clamp_f64(raw, -1.0, 1.0)
        } else {
            0.0
        }
    }

    pub fn window_x(&self, axis_fraction: f64) -> f32 {
        if !axis_fraction.is_finite() || self.half_travel <= 1e-6 {
            return self.zero_x;
        }
        let fraction = clamp_f64(axis_fraction, -1.0, 1.0);
        self.zero_x + (fraction * f64::from(self.half_travel)) as f32
    }

    pub fn x_for_mm(&self, mm: f64, range: NeedleTravelRange) -> f32 {
        let fraction = range.axis_fraction_for_mm(mm);
        let x = self.zero_x + fraction as f32 * self.half_travel;
        if x.is_finite() { x } else { self.zero_x }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimitProximity {
    Unknown,
    Safe,
    Approaching,
    Exceeded,
}

impl LimitProximity {
    pub fn more_severe(self, other: Self) -> Self {
        match (self, other) {
            (Self::Exceeded, _) | (_, Self::Exceeded) => Self::Exceeded,
            (Self::Approaching, _) | (_, Self::Approaching) => Self::Approaching,
            (Self::Unknown, Self::Safe) | (Self::Safe, Self::Unknown) => Self::Unknown,
            (Self::Unknown, Self::Unknown) => Self::Unknown,
            _ => Self::Safe,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "Uncalibrated",
            Self::Safe => "Within soft limits",
            Self::Approaching => "Approaching soft limit",
            Self::Exceeded => "Soft limit exceeded",
        }
    }
}

pub fn limit_proximity(position_mm: f64, limits: NeedleSoftLimits) -> LimitProximity {
    if limits.validate().is_err() || !position_mm.is_finite() {
        return LimitProximity::Unknown;
    }
    let span = limits.span_mm();
    let margin = (position_mm - limits.min_mm).min(limits.max_mm - position_mm);
    if margin <= 0.0 {
        LimitProximity::Exceeded
    } else if margin <= span * LIMIT_APPROACH_MARGIN_FRACTION {
        LimitProximity::Approaching
    } else {
        LimitProximity::Safe
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StrokeRange {
    extension_mm: f64,
    retraction_mm: f64,
}

impl StrokeRange {
    pub fn new(extension_mm: f64, retraction_mm: f64) -> Option<Self> {
        (extension_mm.is_finite() && retraction_mm.is_finite() && extension_mm >= retraction_mm)
            .then_some(Self {
                extension_mm,
                retraction_mm,
            })
    }

    pub fn peak_extension_mm(&self) -> f64 {
        self.extension_mm
    }

    pub fn peak_retraction_mm(&self) -> f64 {
        self.retraction_mm
    }

    pub fn span_mm(&self) -> f64 {
        self.extension_mm - self.retraction_mm
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StrokeEnvelope {
    range: Option<StrokeRange>,
}

impl StrokeEnvelope {
    pub fn observe(&mut self, center_mm: f64, peak_to_peak_mm: Option<f64>) {
        if !center_mm.is_finite() {
            return;
        }
        let half = peak_to_peak_mm
            .filter(|value| value.is_finite())
            .map(|value| value.abs() / 2.0)
            .unwrap_or(0.0);
        let extension = center_mm + half;
        let retraction = center_mm - half;
        let next_extension = self
            .range
            .map_or(extension, |range| range.peak_extension_mm().max(extension));
        let next_retraction = self.range.map_or(retraction, |range| {
            range.peak_retraction_mm().min(retraction)
        });
        if let Some(range) = StrokeRange::new(next_extension, next_retraction) {
            self.range = Some(range);
        }
    }

    pub fn reset(&mut self) {
        self.range = None;
    }

    pub fn peak_extension_mm(&self) -> Option<f64> {
        self.range.map(|range| range.peak_extension_mm())
    }

    pub fn peak_retraction_mm(&self) -> Option<f64> {
        self.range.map(|range| range.peak_retraction_mm())
    }

    pub fn peak_to_peak_mm(&self) -> Option<f64> {
        self.range.map(|range| range.span_mm())
    }

    pub fn proximity(&self, limits: NeedleSoftLimits) -> LimitProximity {
        let Some(range) = self.range else {
            return LimitProximity::Unknown;
        };
        let extension = limit_proximity(range.peak_extension_mm(), limits);
        let retraction = limit_proximity(range.peak_retraction_mm(), limits);
        extension.more_severe(retraction)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadingFreshness {
    Live,
    Stale,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NeedleMotion {
    Uncalibrated {
        raw_mean_voltage_v: Option<f64>,
    },
    MeasuredLvdt {
        center_mm: f64,
        amplitude_mm: f64,
        freshness: ReadingFreshness,
        raw_mean_voltage_v: f64,
    },
    ReplayMeasuredLvdt {
        position_mm: f64,
        raw_mean_voltage_v: f64,
        freshness: ReadingFreshness,
    },
    AppliedWaveformEstimate {
        amplitude_mm: f64,
    },
    Failed,
    Unavailable,
}

impl Default for NeedleMotion {
    fn default() -> Self {
        Self::Uncalibrated {
            raw_mean_voltage_v: None,
        }
    }
}

impl NeedleMotion {
    pub fn has_mm_travel(&self) -> bool {
        matches!(
            self,
            Self::MeasuredLvdt { .. }
                | Self::ReplayMeasuredLvdt { .. }
                | Self::AppliedWaveformEstimate { .. }
        )
    }

    pub fn center_mm(&self) -> f64 {
        match self {
            Self::MeasuredLvdt { center_mm, .. } => *center_mm,
            Self::ReplayMeasuredLvdt { position_mm, .. } => *position_mm,
            Self::Uncalibrated { .. }
            | Self::AppliedWaveformEstimate { .. }
            | Self::Failed
            | Self::Unavailable => 0.0,
        }
    }

    pub fn amplitude_mm(&self) -> f64 {
        match self {
            Self::MeasuredLvdt { amplitude_mm, .. }
            | Self::AppliedWaveformEstimate { amplitude_mm } => *amplitude_mm,
            Self::ReplayMeasuredLvdt { .. }
            | Self::Uncalibrated { .. }
            | Self::Failed
            | Self::Unavailable => 0.0,
        }
    }

    pub fn raw_mean_voltage_v(&self) -> Option<f64> {
        match self {
            Self::Uncalibrated { raw_mean_voltage_v } => *raw_mean_voltage_v,
            Self::MeasuredLvdt {
                raw_mean_voltage_v, ..
            }
            | Self::ReplayMeasuredLvdt {
                raw_mean_voltage_v, ..
            } => Some(*raw_mean_voltage_v),
            Self::AppliedWaveformEstimate { .. } | Self::Failed | Self::Unavailable => None,
        }
    }

    pub fn live(&self) -> bool {
        match self {
            Self::MeasuredLvdt { freshness, .. } | Self::ReplayMeasuredLvdt { freshness, .. } => {
                *freshness == ReadingFreshness::Live
            }
            Self::Uncalibrated {
                raw_mean_voltage_v: Some(_),
            } => true,
            Self::Uncalibrated {
                raw_mean_voltage_v: None,
            }
            | Self::AppliedWaveformEstimate { .. }
            | Self::Failed
            | Self::Unavailable => false,
        }
    }
}

pub fn resolve_motion(
    calibration: Option<&NeedleCalibration>,
    live_voltage_v: Option<f64>,
    live_peak_to_peak_v: Option<f64>,
    limits: NeedleSoftLimits,
    waveform: &AppliedWaveform,
    now_unix_ms: u64,
    measured_unix_ms: u64,
) -> NeedleMotion {
    let calibration = calibration.filter(|calibration| calibration.validate().is_ok());
    let live_voltage_v = live_voltage_v.filter(|value| value.is_finite());
    let Some(calibration) = calibration else {
        return NeedleMotion::Uncalibrated {
            raw_mean_voltage_v: live_voltage_v,
        };
    };
    let Some(voltage) = live_voltage_v else {
        let half_span = if limits.validate().is_ok() {
            limits.span_mm().abs() / 2.0
        } else {
            0.0
        };
        let drive_fraction = clamp_f64(
            waveform.amplitude_vpp / ESTIMATE_REFERENCE_VPP,
            ESTIMATE_AMPLITUDE_MIN_FRACTION,
            ESTIMATE_AMPLITUDE_MAX_FRACTION,
        );
        return NeedleMotion::AppliedWaveformEstimate {
            amplitude_mm: half_span * drive_fraction,
        };
    };
    let Ok(center_mm) = calibration.displacement_mm(voltage) else {
        return NeedleMotion::Failed;
    };
    let stale = now_unix_ms.saturating_sub(measured_unix_ms) > STALE_READING_MS;
    let amplitude_mm = if stale {
        0.0
    } else {
        match live_peak_to_peak_v {
            Some(value) => match calibration.peak_to_peak_mm(value) {
                Ok(mm) => mm / 2.0,
                Err(_) => return NeedleMotion::Failed,
            },
            None => 0.0,
        }
    };
    NeedleMotion::MeasuredLvdt {
        center_mm,
        amplitude_mm,
        freshness: if stale {
            ReadingFreshness::Stale
        } else {
            ReadingFreshness::Live
        },
        raw_mean_voltage_v: voltage,
    }
}

pub fn needle_position_mm(
    motion: &NeedleMotion,
    waveform: &AppliedWaveform,
    progress_cycles: f64,
) -> f64 {
    if let NeedleMotion::ReplayMeasuredLvdt { position_mm, .. } = motion {
        return *position_mm;
    }
    if !progress_cycles.is_finite() || !motion.has_mm_travel() || motion.amplitude_mm() <= 0.0 {
        return motion.center_mm();
    }
    let shape = waveform.unit_at_progress(progress_cycles);
    motion.center_mm() + motion.amplitude_mm() * shape
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WaveformFunction {
    #[default]
    Sine,
    Square,
    Ramp,
    Pulse,
    Noise,
    Dc,
}

impl WaveformFunction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Sine => "Sine",
            Self::Square => "Square",
            Self::Ramp => "Ramp",
            Self::Pulse => "Pulse",
            Self::Noise => "Noise",
            Self::Dc => "DC",
        }
    }
}

fn replay_noise_unit(fraction: f64) -> f64 {
    let quantized = (fraction * 1_000_000.0).floor();
    let index = if quantized.is_finite() && quantized >= 0.0 {
        quantized.min((u64::MAX - 1) as f64) as u64
    } else {
        0
    };
    let mixed = index
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    let mantissa = (mixed >> 11) as f64 / ((1_u64 << 53) as f64);
    mantissa * 2.0 - 1.0
}

pub fn normalized_waveform(function: WaveformFunction, cycle_fraction: f64) -> f64 {
    if !cycle_fraction.is_finite() {
        return 0.0;
    }
    let fraction = cycle_fraction.rem_euclid(1.0);
    match function {
        WaveformFunction::Sine => (TAU * fraction).sin(),
        WaveformFunction::Square => {
            if fraction < 0.5 {
                1.0
            } else {
                -1.0
            }
        }
        WaveformFunction::Ramp => 2.0 * fraction - 1.0,
        WaveformFunction::Pulse => {
            if fraction < 0.25 {
                1.0
            } else {
                -1.0
            }
        }
        WaveformFunction::Noise => replay_noise_unit(fraction),
        WaveformFunction::Dc => 0.0,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AppliedWaveform {
    pub function: WaveformFunction,
    pub frequency_hz: f64,
    pub amplitude_vpp: f64,
    pub offset_v: f64,
    pub phase_deg: f64,
}

impl Default for AppliedWaveform {
    fn default() -> Self {
        Self {
            function: WaveformFunction::Sine,
            frequency_hz: 1_000.0,
            amplitude_vpp: 1.0,
            offset_v: 0.0,
            phase_deg: 0.0,
        }
    }
}

impl AppliedWaveform {
    pub fn sanitized(&self) -> Self {
        let function = self.function;
        let frequency_hz = if self.frequency_hz.is_finite() && self.frequency_hz > 0.0 {
            self.frequency_hz
        } else {
            1_000.0
        };
        let amplitude_vpp = if self.amplitude_vpp.is_finite() && self.amplitude_vpp >= 0.0 {
            self.amplitude_vpp
        } else {
            0.0
        };
        let offset_v = if self.offset_v.is_finite() {
            self.offset_v
        } else {
            0.0
        };
        let phase_deg = if self.phase_deg.is_finite() {
            self.phase_deg
        } else {
            0.0
        };
        Self {
            function,
            frequency_hz,
            amplitude_vpp,
            offset_v,
            phase_deg,
        }
    }

    pub fn phase_fraction(&self) -> f64 {
        if self.phase_deg.is_finite() {
            self.phase_deg / 360.0
        } else {
            0.0
        }
    }

    pub fn unit_at_progress(&self, progress_cycles: f64) -> f64 {
        normalized_waveform(self.function, progress_cycles + self.phase_fraction())
    }

    pub fn value_at_progress(&self, progress_cycles: f64) -> f64 {
        if !progress_cycles.is_finite() {
            return self.offset_v;
        }
        let waveform = self.sanitized();
        waveform.offset_v
            + 0.5 * waveform.amplitude_vpp * waveform.unit_at_progress(progress_cycles)
    }

    pub fn value_at_time_v(&self, time_s: f64) -> f64 {
        let waveform = self.sanitized();
        if !time_s.is_finite() {
            return waveform.offset_v;
        }
        waveform.value_at_progress(time_s * waveform.frequency_hz)
    }

    pub fn plot_bounds(&self) -> (f64, f64) {
        let waveform = self.sanitized();
        let half_amplitude = waveform.amplitude_vpp.abs() / 2.0;
        let mut min = waveform.offset_v - half_amplitude;
        let mut max = waveform.offset_v + half_amplitude;
        if (max - min).abs() < 1e-9 {
            min -= 0.5;
            max += 0.5;
        }
        let pad = (max - min) * 0.12;
        (min - pad, max + pad)
    }

    pub fn trace_points(&self, window_seconds: f64, plot: PlotRect) -> Vec<[f32; 2]> {
        let (min, max) = self.plot_bounds();
        let axis = ValueAxis::new(min, max);
        let window_seconds = if window_seconds.is_finite() && window_seconds > 0.0 {
            window_seconds
        } else {
            DEFAULT_PREVIEW_WINDOW_S
        };
        let mut points = Vec::with_capacity(WAVEFORM_TRACE_SEGMENTS.saturating_add(1));
        for index in 0..=WAVEFORM_TRACE_SEGMENTS {
            let fraction = index as f32 / WAVEFORM_TRACE_SEGMENTS as f32;
            let time_s = f64::from(fraction) * window_seconds;
            let voltage = self.value_at_time_v(time_s);
            points.push([plot.x(fraction), axis.y(plot, voltage)]);
        }
        points
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LvdtObservation {
    pub measured_unix_ms: u64,
    pub mean_voltage_v: f64,
    pub peak_to_peak_voltage_v: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LvdtTrace {
    points: [(f32, f64); LVDT_HISTORY_CAPACITY],
    count: usize,
}

impl Default for LvdtTrace {
    fn default() -> Self {
        Self::empty()
    }
}

impl LvdtTrace {
    pub fn empty() -> Self {
        Self {
            points: [(0.0, 0.0); LVDT_HISTORY_CAPACITY],
            count: 0,
        }
    }

    pub fn as_slice(&self) -> &[(f32, f64)] {
        let count = self.count.min(self.points.len());
        self.points.get(..count).unwrap_or(&[])
    }

    pub fn len(&self) -> usize {
        self.count.min(self.points.len())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn from_observations(
        observations: &[LvdtObservation],
        calibration: Option<&NeedleCalibration>,
        start_ms: u64,
        window_ms: f64,
    ) -> Self {
        let window_ms = if window_ms.is_finite() && window_ms > 0.0 {
            window_ms
        } else {
            DEFAULT_PREVIEW_WINDOW_S * 1_000.0
        };
        let skip = observations.len().saturating_sub(LVDT_HISTORY_CAPACITY);
        let mut trace = Self::empty();
        for observation in observations.iter().skip(skip) {
            if trace.count >= LVDT_HISTORY_CAPACITY {
                break;
            }
            if observation.measured_unix_ms < start_ms {
                continue;
            }
            let value = match calibration {
                Some(calibration) => {
                    match calibration.displacement_mm(observation.mean_voltage_v) {
                        Ok(value) => value,
                        Err(_) => continue,
                    }
                }
                None => observation.mean_voltage_v,
            };
            if !value.is_finite() {
                continue;
            }
            let fraction = clamp_unit(
                ((observation.measured_unix_ms.saturating_sub(start_ms)) as f64 / window_ms) as f32,
            );
            if let Some(slot) = trace.points.get_mut(trace.count) {
                *slot = (fraction, value);
                trace.count += 1;
            }
        }
        trace
    }

    pub fn from_replay_window(
        samples: &VecDeque<LvdtReplaySample>,
        calibration: Option<&NeedleCalibration>,
        cursor_us: u64,
        window_us: u64,
    ) -> Self {
        let window_us = window_us.max(1);
        let start_us = cursor_us.saturating_sub(window_us);
        let first = samples.partition_point(|sample| sample.sensor_time_us < start_us);
        let end = samples.partition_point(|sample| sample.sensor_time_us <= cursor_us);
        let count = end.saturating_sub(first);
        if count == 0 {
            return Self::empty();
        }
        let mut trace = Self::empty();
        let capacity = LVDT_HISTORY_CAPACITY.min(trace.points.len());
        let mut append = |sample: &LvdtReplaySample| {
            let value = match calibration {
                Some(calibration) => match calibration.displacement_mm(sample.voltage_v) {
                    Ok(value) => value,
                    Err(_) => return,
                },
                None => sample.voltage_v,
            };
            if !value.is_finite() {
                return;
            }
            let elapsed = sample.sensor_time_us.saturating_sub(start_us) as f64;
            let fraction = clamp_unit((elapsed / window_us as f64) as f32);
            if let Some(slot) = trace.points.get_mut(trace.count) {
                *slot = (fraction, value);
                trace.count += 1;
            }
        };
        if count <= capacity {
            for index in first..end {
                if let Some(sample) = samples.get(index) {
                    append(sample);
                }
            }
            return trace;
        }
        if capacity <= 1 {
            if let Some(sample) = samples.get(first) {
                append(sample);
            }
            return trace;
        }
        let Some(last_index) = end.checked_sub(1) else {
            return Self::empty();
        };
        let mut previous_index = None;
        for step in 0..capacity {
            let offset = step.saturating_mul(count - 1) / (capacity - 1);
            let index = first.saturating_add(offset).min(last_index);
            if previous_index == Some(index) {
                continue;
            }
            previous_index = Some(index);
            if let Some(sample) = samples.get(index) {
                append(sample);
            }
        }
        trace
    }

    pub fn bounds(&self, calibrated: bool, limits: NeedleSoftLimits) -> (f64, f64) {
        let mut data_min = f64::INFINITY;
        let mut data_max = f64::NEG_INFINITY;
        let mut count = 0usize;
        for &(_, value) in self.as_slice() {
            if value.is_finite() {
                data_min = data_min.min(value);
                data_max = data_max.max(value);
                count += 1;
            }
        }
        lvdt_plot_bounds(calibrated, limits, data_min, data_max, count)
    }
}

pub fn lvdt_plot_bounds(
    calibrated: bool,
    limits: NeedleSoftLimits,
    data_min: f64,
    data_max: f64,
    count: usize,
) -> (f64, f64) {
    if calibrated {
        let limits = if limits.validate().is_ok() {
            limits
        } else {
            NeedleSoftLimits::default()
        };
        let mut min = limits.min_mm.min(-0.001);
        let mut max = limits.max_mm.max(0.001);
        if data_min.is_finite() && data_max.is_finite() {
            min = min.min(data_min);
            max = max.max(data_max);
        }
        let pad = (max - min).abs().max(1e-9) * 0.08;
        (min - pad, max + pad)
    } else if count == 0 || !data_min.is_finite() || !data_max.is_finite() {
        (-1.0, 1.0)
    } else {
        let span = (data_max - data_min).max(0.1);
        (data_min - span * 0.12, data_max + span * 0.12)
    }
}

pub fn plot_window_seconds(waveform: &AppliedWaveform, timebase_s_per_div: Option<f64>) -> f64 {
    let waveform = waveform.sanitized();
    if let Some(timebase) = timebase_s_per_div.filter(|value| value.is_finite() && *value > 0.0) {
        return clamp_f64(timebase * 10.0, MIN_PREVIEW_WINDOW_S, MAX_PREVIEW_WINDOW_S);
    }
    if waveform.frequency_hz > 0.0 {
        clamp_f64(
            2.0 / waveform.frequency_hz,
            MIN_PREVIEW_WINDOW_S,
            MAX_PREVIEW_WINDOW_S,
        )
    } else {
        DEFAULT_PREVIEW_WINDOW_S
    }
}

pub fn limit_color(proximity: LimitProximity, palette: Palette) -> rune::Color {
    match proximity {
        LimitProximity::Safe => Palette::color(palette.success),
        LimitProximity::Approaching => Palette::color(palette.warning),
        LimitProximity::Exceeded => Palette::color(palette.danger),
        LimitProximity::Unknown => Palette::color(palette.secondary),
    }
}

#[cfg(test)]
mod tests {
    use super::super::math::ValueAxis;
    use super::*;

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
    fn calibration_from_points_maps_voltage_and_displacement() {
        let calibration = calibration();
        assert!(calibration.zero_voltage_v.abs() < 1e-12);
        assert!((calibration.volts_per_mm - 1.0).abs() < 1e-12);
        assert!((calibration.displacement_mm(0.25).expect("displacement") - 0.25).abs() < 1e-12);
        assert!((calibration.peak_to_peak_mm(0.5).expect("peak") - 0.5).abs() < 1e-12);
        assert!((calibration.voltage_for_mm(0.25) - 0.25).abs() < 1e-12);
        assert!(matches!(
            calibration
                .displacement_mm(f64::NAN)
                .expect_err("nan voltage"),
            PlotError::NonFiniteField { .. }
        ));
        assert!(matches!(
            calibration
                .peak_to_peak_mm(-1.0)
                .expect_err("negative peak"),
            PlotError::NonFiniteField { .. }
        ));
        let overlap = calibration_from_points(
            CalibrationPoint {
                position_mm: 0.0,
                voltage_v: 0.0,
                captured_unix_ms: 1,
            },
            CalibrationPoint {
                position_mm: 0.0,
                voltage_v: 1.0,
                captured_unix_ms: 2,
            },
            3,
        )
        .expect_err("overlapping points");
        assert!(matches!(overlap, PlotError::CalibrationPointsOverlap));
        let flat = calibration_from_points(
            CalibrationPoint {
                position_mm: -1.0,
                voltage_v: 0.5,
                captured_unix_ms: 1,
            },
            CalibrationPoint {
                position_mm: 1.0,
                voltage_v: 0.5,
                captured_unix_ms: 2,
            },
            3,
        )
        .expect_err("flat slope");
        assert!(matches!(flat, PlotError::CalibrationSlopeInvalid));
        let invalid = NeedleCalibration {
            zero_voltage_v: 0.0,
            volts_per_mm: 0.0,
            calibrated_unix_ms: 1,
        };
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn limits_directions_and_travel_ranges_clamp_predictably() {
        assert!(NeedleSoftLimits::default().validate().is_ok());
        assert!(matches!(
            NeedleSoftLimits {
                min_mm: 1.0,
                max_mm: 2.0
            }
            .validate()
            .expect_err("bracket"),
            PlotError::InvalidSoftLimits
        ));
        assert_eq!(
            CalibrationDirection::AToBExtends
                .positions_mm(1.0)
                .expect("positions"),
            (-0.5, 0.5)
        );
        assert_eq!(
            CalibrationDirection::AToBRetracts
                .positions_mm(1.0)
                .expect("positions"),
            (0.5, -0.5)
        );
        assert!(CalibrationDirection::AToBExtends.positions_mm(0.0).is_err());
        let calibration = calibration();
        let soft = NeedleSoftLimits::default();
        let locked = NeedleTravelRange::derive(None, None, soft);
        assert!(!locked.calibrated);
        assert_eq!(locked.clamp_mm(5.0), 2.0);
        assert_eq!(locked.clamp_mm(f64::NAN), 0.0);
        assert_eq!(locked.target_from_axis_fraction(0.5), None);
        let calibrated = NeedleTravelRange::derive(Some(&calibration), Some(0.8), soft);
        assert!(calibrated.calibrated);
        assert!(calibrated.scope_limited);
        assert_eq!(calibrated.min_mm, -0.8);
        assert_eq!(calibrated.max_mm, 0.8);
        assert_eq!(calibrated.target_from_axis_fraction(0.5), Some(0.4));
        assert_eq!(calibrated.target_from_axis_fraction(-0.5), Some(-0.4));
        assert_eq!(calibrated.target_from_axis_fraction(9.0), Some(0.8));
        assert!((calibrated.axis_fraction_for_mm(0.4) - 0.5).abs() < 1e-12);
        assert!((calibrated.axis_fraction_for_mm(-0.4) + 0.5).abs() < 1e-12);
        let separated = calibrated.clamp_point_mm(-0.5, Some(-0.5));
        assert!((separated + 0.45).abs() < 1e-9);
        assert_eq!(calibrated.clamp_point_mm(0.0, Some(-0.5)), 0.0);
        assert_eq!(calibrated.clamp_point_mm(0.2, Some(f64::NAN)), 0.2);
    }

    #[test]
    fn calibration_domain_and_geometry_transforms_are_finite_and_clamped() {
        let limits = NeedleSoftLimits::default();
        let calibration = calibration();
        let domain =
            CalibrationDomain::derive(limits, None, None, Some(&calibration), None, Some(0.2));
        assert!((domain.fraction_x(0.0) - 0.5).abs() < 1e-6);
        assert!(domain.fraction_y(0.0) < 0.6 && domain.fraction_y(0.0) > 0.4);
        assert_eq!(domain.fraction_x(f64::NAN), 0.5);
        assert_eq!(domain.fraction_y(f64::INFINITY), 0.5);
        let plot = PlotRect::from_canvas(10.0, 20.0, 200.0, 100.0, 16.0, 0.0);
        let x = domain.x_pixel(0.0, plot);
        assert!((domain.mm_at_pixel(plot, x)).abs() < 1e-6);
        assert!((domain.x_pixel(-100.0, plot) - plot.left).abs() < 1e-6);
        assert!((domain.x_pixel(100.0, plot) - plot.right()).abs() < 1e-6);
        let flat = CalibrationDomain::default();
        assert_eq!(flat.fraction_x(0.0), 0.5);
        let geometry = MechanicsGeometry::from_frame(
            PlotRect::from_canvas(100.0, 30.0, 500.0, 400.0, 16.0, 0.0),
            40.0,
            300.0,
            16.0,
        );
        assert!((geometry.center_y - 202.0).abs() < 1e-6);
        assert!((geometry.half_height - 150.0).abs() < 1e-6);
        assert!((geometry.body_left - 100.0).abs() < 1e-6);
        assert!((geometry.body_width - 140.0).abs() < 1e-6);
        assert!((geometry.body_right - 240.0).abs() < 1e-6);
        assert!((geometry.zero_x - 430.0).abs() < 1e-6);
        assert!(geometry.half_travel >= 0.0);
        let range = NeedleTravelRange::derive(Some(&calibration), None, limits);
        assert!((geometry.x_for_mm(0.0, range) - geometry.zero_x).abs() < 1e-6);
        let max_x = geometry.x_for_mm(range.max_mm, range);
        assert_ne!(max_x, geometry.zero_x);
        let axis_fraction = geometry.axis_fraction_at(max_x);
        assert!(axis_fraction.is_finite());
        assert_eq!(geometry.axis_fraction_at(f32::NAN), 0.0);
        assert_eq!(MechanicsGeometry::default().axis_fraction_at(100.0), 0.0);
    }

    #[test]
    fn waveform_and_lvdt_traces_are_bounded_and_clamped() {
        let waveform = AppliedWaveform::default();
        let (min, max) = waveform.plot_bounds();
        assert!(min < waveform.offset_v - waveform.amplitude_vpp / 2.0);
        assert!(max > waveform.offset_v + waveform.amplitude_vpp / 2.0);
        let plot = PlotRect::from_canvas(0.0, 0.0, 320.0, 180.0, 16.0, 0.5);
        let points = waveform.trace_points(2.0, plot);
        assert_eq!(points.len(), WAVEFORM_TRACE_SEGMENTS + 1);
        assert!(points.iter().all(|point| {
            point[0].is_finite()
                && point[1].is_finite()
                && point[0] >= plot.left
                && point[0] <= plot.right() + 1e-3
                && point[1] >= plot.top
                && point[1] <= plot.bottom() + 1e-3
        }));
        let axis = ValueAxis::new(min, max);
        assert_eq!(axis.fraction(max + 10.0), 0.0);
        assert_eq!(axis.fraction(min - 10.0), 1.0);
        let _window = plot_window_seconds(&waveform, Some(0.001));
        assert_eq!(plot_window_seconds(&waveform, Some(0.001)), 0.5);
        assert_eq!(plot_window_seconds(&waveform, None), 0.5);
        let calibration = calibration();
        let mut observations = Vec::new();
        for index in 0..300u64 {
            observations.push(LvdtObservation {
                measured_unix_ms: 1_000 + index,
                mean_voltage_v: index as f64 * 0.001 - 0.1,
                peak_to_peak_voltage_v: None,
            });
        }
        let trace = LvdtTrace::from_observations(&observations, Some(&calibration), 1_000, 1_000.0);
        assert_eq!(trace.len(), LVDT_HISTORY_CAPACITY);
        assert!(
            trace
                .as_slice()
                .iter()
                .all(|&(fraction, value)| (0.0..=1.0).contains(&fraction) && value.is_finite())
        );
        let empty = LvdtTrace::from_observations(&observations, None, 10_000, 100.0);
        assert!(empty.is_empty());
        let limits = NeedleSoftLimits::default();
        assert_eq!(empty.bounds(false, limits), (-1.0, 1.0));
        let (min, max) = trace.bounds(true, limits);
        assert!(min < limits.min_mm);
        assert!(max > limits.max_mm);
        assert!(lvdt_plot_bounds(false, limits, -2.0, 2.0, 1).0 < -2.0);
        let stale =
            LvdtTrace::from_observations(&observations[..2], Some(&calibration), 1_000, 100.0);
        assert_eq!(stale.len(), 2);
    }

    #[test]
    fn proximity_and_motion_resolution_follow_readings() {
        let limits = NeedleSoftLimits::default();
        assert_eq!(limit_proximity(0.0, limits), LimitProximity::Safe);
        assert_eq!(limit_proximity(1.9, limits), LimitProximity::Approaching);
        assert_eq!(limit_proximity(2.5, limits), LimitProximity::Exceeded);
        assert_eq!(limit_proximity(f64::NAN, limits), LimitProximity::Unknown);
        assert_eq!(
            LimitProximity::Approaching.more_severe(LimitProximity::Safe),
            LimitProximity::Approaching
        );
        let mut envelope = StrokeEnvelope::default();
        envelope.observe(0.5, Some(0.4));
        envelope.observe(-0.2, Some(0.2));
        assert!((envelope.peak_extension_mm().expect("extension") - 0.7).abs() < 1e-12);
        assert!((envelope.peak_retraction_mm().expect("retraction") + 0.3).abs() < 1e-12);
        assert!((envelope.peak_to_peak_mm().expect("span") - 1.0).abs() < 1e-12);
        assert_eq!(envelope.proximity(limits), LimitProximity::Safe);
        envelope.reset();
        assert_eq!(envelope.proximity(limits), LimitProximity::Unknown);
        let calibration = calibration();
        let waveform = AppliedWaveform::default();
        let measured = resolve_motion(
            Some(&calibration),
            Some(0.25),
            Some(0.5),
            limits,
            &waveform,
            2_000,
            2_000,
        );
        assert!(measured.live());
        assert!((measured.center_mm() - 0.25).abs() < 1e-12);
        assert!((measured.amplitude_mm() - 0.25).abs() < 1e-12);
        let stale = resolve_motion(
            Some(&calibration),
            Some(0.25),
            Some(0.5),
            limits,
            &waveform,
            9_000,
            2_000,
        );
        assert!(!stale.live());
        assert_eq!(stale.amplitude_mm(), 0.0);
        let estimate = resolve_motion(
            Some(&calibration),
            None,
            None,
            limits,
            &waveform,
            2_000,
            2_000,
        );
        assert!(matches!(
            estimate,
            NeedleMotion::AppliedWaveformEstimate { .. }
        ));
        let uncalibrated = resolve_motion(None, Some(0.3), None, limits, &waveform, 1, 1);
        assert!(matches!(uncalibrated, NeedleMotion::Uncalibrated { .. }));
        assert_eq!(uncalibrated.raw_mean_voltage_v(), Some(0.3));
        let bad = resolve_motion(
            Some(&calibration),
            Some(0.25),
            Some(-1.0),
            limits,
            &waveform,
            2_000,
            2_000,
        );
        assert_eq!(bad, NeedleMotion::Failed);
        let position = needle_position_mm(&measured, &waveform, 0.0);
        assert!(position.is_finite());
        assert!((position - 0.25).abs() < 0.25 + 1e-9);
    }
}
