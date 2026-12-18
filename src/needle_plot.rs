use crate::needle_model::{
    AppliedWaveform, CalibrationDirection, CalibrationPoint, LVDT_HISTORY_CAPACITY, LimitProximity,
    LvdtHistory, MotionResolution, MotionSource, NeedleCalibration, NeedleSoftLimits,
    NeedleTravelRange,
};
use crate::ui_design;
use native_instruments::ScopeChannel;

pub(crate) fn format_voltage(value: f64) -> String {
    format!("{value:.4} V")
}

pub(crate) fn format_mm(value: f64) -> String {
    format!("{value:+.3} mm")
}

pub(crate) fn format_rail_mm(value: f64) -> String {
    format!("{value:.3} mm")
}

pub(crate) fn format_hz(value: f64) -> String {
    if value >= 1_000.0 {
        format!("{:.3} kHz", value / 1_000.0)
    } else if value >= 1.0 {
        format!("{value:.3} Hz")
    } else {
        format!("{value:.4} Hz")
    }
}

pub(crate) fn target_range_summary(range: &NeedleTravelRange) -> String {
    if !range.calibrated {
        return "Uncalibrated · mm locked".to_owned();
    }
    let scope_channel = ScopeChannel::Four.label();
    match range.scope_half_travel_mm {
        Some(half) if range.scope_limited => {
            format!(
                "Scope {scope_channel} readback ±{:.3} mm ∩ soft limits",
                half
            )
        }
        Some(half) => format!(
            "Soft limits · scope {scope_channel} readback ±{:.3} mm",
            half
        ),
        None => "Soft limits only · scope scale/timebase unavailable".to_owned(),
    }
}

pub(crate) fn calibration_summary_for_pane(
    channel: ScopeChannel,
    calibration: Option<&NeedleCalibration>,
) -> String {
    match calibration {
        Some(calibration) => format!(
            "{} zero {:.6} V. Slope {:.6} V/mm.",
            channel.label(),
            calibration.zero_voltage_v,
            calibration.volts_per_mm
        ),
        None => format!("{} uncalibrated.", channel.label()),
    }
}

pub(crate) fn measured_channel_label(channel: ScopeChannel, raw: bool) -> &'static str {
    match (channel, raw) {
        (ScopeChannel::One, false) => "Measured CH1",
        (ScopeChannel::One, true) => "Measured CH1 raw",
        (ScopeChannel::Two, false) => "Measured CH2",
        (ScopeChannel::Two, true) => "Measured CH2 raw",
        (ScopeChannel::Three, false) => "Measured CH3",
        (ScopeChannel::Three, true) => "Measured CH3 raw",
        (ScopeChannel::Four, false) => "Measured CH4",
        (ScopeChannel::Four, true) => "Measured CH4 raw",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FreezeTone {
    Success,
    Warning,
    Danger,
    Secondary,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FreezeBadge {
    pub(crate) label: String,
    pub(crate) tone: FreezeTone,
}

pub(crate) fn freeze_indicator(
    reading_matches_channel: bool,
    motion: &MotionResolution,
    live_measurement_present: bool,
    channel_label: &str,
) -> FreezeBadge {
    let (label, tone) = if !reading_matches_channel {
        (
            format!("Paused. Waiting for {channel_label}"),
            FreezeTone::Warning,
        )
    } else if motion.live() {
        ("Live".to_owned(), FreezeTone::Success)
    } else {
        match motion.source() {
            MotionSource::Uncalibrated if live_measurement_present => {
                ("Calibration required".to_owned(), FreezeTone::Warning)
            }
            MotionSource::Uncalibrated => (
                format!("Paused. No live {channel_label}"),
                FreezeTone::Secondary,
            ),
            MotionSource::MeasuredLvdt if motion.stale() => (
                format!("Paused. {channel_label} reading stale"),
                FreezeTone::Warning,
            ),
            MotionSource::AppliedWaveformEstimate => (
                format!("No live {channel_label}. Waveform estimate"),
                FreezeTone::Warning,
            ),
            MotionSource::Failed => (
                format!("Paused. {channel_label} read failed"),
                FreezeTone::Danger,
            ),
            MotionSource::MeasuredLvdt => ("Live".to_owned(), FreezeTone::Success),
        }
    };
    FreezeBadge { label, tone }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CalibrationTone {
    Success,
    Warning,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CalibrationPanelModel {
    pub(crate) has_calibration: bool,
    pub(crate) saved_matches_candidate: bool,
    pub(crate) candidate_dirty: bool,
    pub(crate) status_label: &'static str,
    pub(crate) status_tone: CalibrationTone,
    pub(crate) summary_text: String,
    pub(crate) candidate_text: String,
    pub(crate) live_text: String,
    pub(crate) point_a_position_mm: f64,
    pub(crate) point_b_position_mm: f64,
    pub(crate) point_a_text: String,
    pub(crate) point_b_text: String,
}

impl CalibrationPanelModel {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn derive(
        channel: ScopeChannel,
        calibration: Option<&NeedleCalibration>,
        candidate: Option<&NeedleCalibration>,
        direction: CalibrationDirection,
        separation_mm: f64,
        point_a: Option<CalibrationPoint>,
        point_b: Option<CalibrationPoint>,
        live_voltage_v: Option<f64>,
        live_peak_to_peak_v: Option<f64>,
    ) -> Self {
        let channel_label = channel.label();
        let has_calibration = calibration.is_some();
        let (positions, separation_error) = match direction.positions_mm(separation_mm) {
            Ok(positions) => (positions, None),
            Err(error) => ((0.0, 0.0), Some(error)),
        };
        let status_label = if separation_error.is_some() {
            "Invalid separation"
        } else if has_calibration {
            "Calibrated"
        } else {
            "Uncalibrated"
        };
        let status_tone = if has_calibration && separation_error.is_none() {
            CalibrationTone::Success
        } else {
            CalibrationTone::Warning
        };
        let saved_matches_candidate = match (candidate, calibration) {
            (Some(candidate), Some(calibration)) => {
                (candidate.zero_voltage_v - calibration.zero_voltage_v).abs() < 1e-9
                    && (candidate.volts_per_mm - calibration.volts_per_mm).abs() < 1e-9
            }
            (None, None) => true,
            _ => false,
        };
        let candidate_dirty = candidate.is_some() && !saved_matches_candidate;
        let summary_text = match separation_error {
            Some(error) => error.to_string(),
            None => match calibration {
                Some(calibration) => format!(
                    "Zero {:.6} V · {:.6} V/mm",
                    calibration.zero_voltage_v, calibration.volts_per_mm
                ),
                None => format!("Locked · drag A and B onto live {channel_label}"),
            },
        };
        let candidate_text = match candidate {
            Some(candidate) if candidate_dirty => format!(
                "Draft zero {:.6} V · {:.6} V/mm",
                candidate.zero_voltage_v, candidate.volts_per_mm
            ),
            _ => String::new(),
        };
        let live_text = match (live_voltage_v, live_peak_to_peak_v) {
            (Some(mean), Some(peak_to_peak)) => format!(
                "Live {channel_label} {:.6} V · p-p {:.6} V",
                mean, peak_to_peak
            ),
            (Some(mean), None) => format!("Live {channel_label} {:.6} V", mean),
            (None, _) => format!("No live {channel_label} reading"),
        };
        let point_a_position_mm = point_a.map_or(positions.0, |point| point.position_mm);
        let point_b_position_mm = point_b.map_or(positions.1, |point| point.position_mm);
        let point_a_text = match point_a {
            Some(point) => format!("{:+.3} mm · {:.4} V", point.position_mm, point.voltage_v),
            None => format!("{:+.3} mm · not set", point_a_position_mm),
        };
        let point_b_text = match point_b {
            Some(point) => format!("{:+.3} mm · {:.4} V", point.position_mm, point.voltage_v),
            None => format!("{:+.3} mm · not set", point_b_position_mm),
        };
        Self {
            has_calibration,
            saved_matches_candidate,
            candidate_dirty,
            status_label,
            status_tone,
            summary_text,
            candidate_text,
            live_text,
            point_a_position_mm,
            point_b_position_mm,
            point_a_text,
            point_b_text,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PlotRect {
    pub(crate) left: f32,
    pub(crate) top: f32,
    pub(crate) width: f32,
    pub(crate) height: f32,
}

impl PlotRect {
    pub(crate) fn x(&self, fraction: f32) -> f32 {
        self.left + fraction.clamp(0.0, 1.0) * self.width
    }

    pub(crate) fn y(&self, fraction: f32) -> f32 {
        self.top + fraction.clamp(0.0, 1.0) * self.height
    }

    pub(crate) fn from_canvas(
        origin_x: f32,
        origin_y: f32,
        width: f32,
        height: f32,
        rem: f32,
    ) -> Self {
        let pad = rem * ui_design::NEEDLE_PLOT_PAD_REM;
        Self {
            left: origin_x + pad,
            top: origin_y + pad,
            width: (width - pad * 2.0).max(1.0),
            height: (height - pad * 2.0).max(1.0),
        }
    }

    pub(crate) fn local(origin_x: f32, origin_y: f32, width: f32, height: f32) -> Self {
        Self {
            left: origin_x,
            top: origin_y,
            width: width.max(1.0),
            height: height.max(1.0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ValueAxis {
    pub(crate) min: f64,
    pub(crate) max: f64,
}

impl ValueAxis {
    pub(crate) fn new(min: f64, max: f64) -> Self {
        Self { min, max }
    }

    pub(crate) fn fraction(&self, value: f64) -> f32 {
        ((self.max - value) / (self.max - self.min)).clamp(0.0, 1.0) as f32
    }

    pub(crate) fn y(&self, plot: PlotRect, value: f64) -> f32 {
        plot.y(self.fraction(value))
    }
}

pub(crate) fn waveform_plot_bounds(waveform: &AppliedWaveform) -> (f64, f64) {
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

pub(crate) fn fill_waveform_trace(
    waveform: &AppliedWaveform,
    window_seconds: f64,
    plot: PlotRect,
    axis: ValueAxis,
    points: &mut [(f32, f32); 97],
) {
    for (index, slot) in points.iter_mut().enumerate() {
        let fraction = index as f32 / 96.0;
        let time_s = f64::from(fraction) * window_seconds;
        let voltage = waveform.value_at_time_v(time_s);
        *slot = (plot.x(fraction), axis.y(plot, voltage));
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct LvdtTrace {
    points: [(f32, f64); LVDT_HISTORY_CAPACITY],
    count: usize,
}

impl LvdtTrace {
    pub(crate) fn empty() -> Self {
        Self {
            points: [(0.0, 0.0); LVDT_HISTORY_CAPACITY],
            count: 0,
        }
    }

    pub(crate) fn as_slice(&self) -> &[(f32, f64)] {
        match self.points.get(..self.count.min(self.points.len())) {
            Some(slice) => slice,
            None => &[],
        }
    }

    pub(crate) fn bounds(&self, calibrated: bool, limits: NeedleSoftLimits) -> (f64, f64) {
        let mut data_min = f64::INFINITY;
        let mut data_max = f64::NEG_INFINITY;
        for &(_, value) in self.as_slice() {
            data_min = data_min.min(value);
            data_max = data_max.max(value);
        }
        lvdt_plot_bounds(calibrated, limits, data_min, data_max, self.count)
    }
}

pub(crate) fn collect_lvdt_trace(
    history: &LvdtHistory,
    calibration: Option<&NeedleCalibration>,
    start_ms: f64,
    window_ms: f64,
) -> LvdtTrace {
    let mut trace = LvdtTrace::empty();
    for sample in history.samples() {
        if trace.count >= LVDT_HISTORY_CAPACITY {
            break;
        }
        if (sample.measured_unix_ms as f64) < start_ms {
            continue;
        }
        let value = match calibration {
            Some(calibration) => match calibration.displacement_mm(sample.mean_voltage_v) {
                Ok(value) => value,
                Err(_) => continue,
            },
            None => sample.mean_voltage_v,
        };
        if !value.is_finite() {
            continue;
        }
        let fraction =
            ((sample.measured_unix_ms as f64 - start_ms) / window_ms).clamp(0.0, 1.0) as f32;
        let Some(slot) = trace.points.get_mut(trace.count) else {
            break;
        };
        *slot = (fraction, value);
        trace.count += 1;
    }
    trace
}

pub(crate) fn lvdt_plot_bounds(
    calibrated: bool,
    limits: NeedleSoftLimits,
    data_min: f64,
    data_max: f64,
    count: usize,
) -> (f64, f64) {
    if calibrated {
        let mut min = limits.min_mm.min(-0.001);
        let mut max = limits.max_mm.max(0.001);
        if data_min.is_finite() {
            min = min.min(data_min);
            max = max.max(data_max);
        }
        let pad = (max - min).abs().max(1e-9) * 0.08;
        (min - pad, max + pad)
    } else if count == 0 {
        (-1.0, 1.0)
    } else {
        let span = (data_max - data_min).max(0.1);
        (data_min - span * 0.12, data_max + span * 0.12)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CalibrationDomain {
    pub(crate) min_mm: f64,
    pub(crate) max_mm: f64,
    pub(crate) min_v: f64,
    pub(crate) max_v: f64,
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
    pub(crate) fn derive(
        limits: NeedleSoftLimits,
        point_a: Option<CalibrationPoint>,
        point_b: Option<CalibrationPoint>,
        calibration: Option<&NeedleCalibration>,
        candidate: Option<&NeedleCalibration>,
        live_voltage_v: Option<f64>,
    ) -> Self {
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

    pub(crate) fn fraction_x(&self, mm: f64) -> f32 {
        if !mm.is_finite() || self.max_mm <= self.min_mm {
            return 0.5;
        }
        (((mm - self.min_mm) / (self.max_mm - self.min_mm)).clamp(0.0, 1.0)) as f32
    }

    pub(crate) fn fraction_y(&self, voltage: f64) -> f32 {
        if !voltage.is_finite() || self.max_v <= self.min_v {
            return 0.5;
        }
        (((self.max_v - voltage) / (self.max_v - self.min_v)).clamp(0.0, 1.0)) as f32
    }

    pub(crate) fn x_pixel(&self, mm: f64, plot: PlotRect) -> f32 {
        plot.left + self.fraction_x(mm) * plot.width
    }

    pub(crate) fn y_pixel(&self, voltage: f64, plot: PlotRect) -> f32 {
        plot.top + self.fraction_y(voltage) * plot.height
    }

    pub(crate) fn mm_at_pixel(&self, plot: PlotRect, window_x: f32) -> f64 {
        let fraction = ((window_x - plot.left) / plot.width.max(1.0)).clamp(0.0, 1.0) as f64;
        self.min_mm + fraction * (self.max_mm - self.min_mm)
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct CalibrationGeometry {
    pub(crate) plot: Option<PlotRect>,
    pub(crate) domain: CalibrationDomain,
}

impl CalibrationGeometry {
    pub(crate) fn measure_local(bounds: PlotRect, domain: CalibrationDomain) -> Self {
        Self {
            plot: Some(bounds),
            domain,
        }
    }

    pub(crate) fn mm_at_x(&self, window_x: f32) -> Option<f64> {
        self.plot
            .map(|plot| self.domain.mm_at_pixel(plot, window_x))
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct MechanicsGeometry {
    pub(crate) origin_y: f32,
    pub(crate) height: f32,
    pub(crate) center_y: f32,
    pub(crate) half_height: f32,
    pub(crate) body_left: f32,
    pub(crate) body_width: f32,
    pub(crate) body_right: f32,
    pub(crate) zero_x: f32,
    pub(crate) half_travel: f32,
    pub(crate) rem: f32,
}

impl MechanicsGeometry {
    pub(crate) fn from_frame(plot: PlotRect, origin_y: f32, height: f32, rem: f32) -> Self {
        let center_y = origin_y + height * 0.54;
        let half_height = height * 0.5;
        let body_left = plot.left;
        let body_width = plot.width * 0.28;
        let body_right = body_left + body_width;
        let zero_x = plot.left + plot.width * 0.66;
        let half_travel = ((zero_x - body_right).max(0.0) * 0.72)
            .min((plot.left + plot.width - zero_x).max(0.0) * 0.82);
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

    pub(crate) fn axis_fraction_at(&self, window_x: f32) -> f64 {
        if self.half_travel <= 1e-6 {
            return 0.0;
        }
        f64::from((window_x - self.zero_x) / self.half_travel)
    }

    pub(crate) fn x_for_mm(&self, mm: f64, range: NeedleTravelRange) -> f32 {
        self.zero_x + range.axis_fraction_for_mm(mm) as f32 * self.half_travel
    }
}

#[derive(Clone)]
pub(crate) struct NeedlePaintState {
    pub(crate) channel: ScopeChannel,
    pub(crate) motion: MotionResolution,
    pub(crate) waveform: AppliedWaveform,
    pub(crate) calibration: Option<NeedleCalibration>,
    pub(crate) limits: NeedleSoftLimits,
    pub(crate) usable_range: NeedleTravelRange,
    pub(crate) envelope: crate::needle_model::StrokeEnvelope,
    pub(crate) proximity: LimitProximity,
    pub(crate) window_seconds: f64,
    pub(crate) target_mm: f64,
    pub(crate) target_dragging: bool,
}

#[derive(Clone)]
pub(crate) struct CombinedPlotState {
    pub(crate) channel: ScopeChannel,
    pub(crate) waveform: AppliedWaveform,
    pub(crate) motion: MotionResolution,
    pub(crate) calibration: Option<NeedleCalibration>,
    pub(crate) limits: NeedleSoftLimits,
    pub(crate) window_seconds: f64,
    pub(crate) lvdt_trace: LvdtTrace,
}

#[derive(Clone)]
pub(crate) struct CalibrationGraphState {
    pub(crate) calibration: Option<NeedleCalibration>,
    pub(crate) candidate: Option<NeedleCalibration>,
    pub(crate) point_a: Option<CalibrationPoint>,
    pub(crate) point_b: Option<CalibrationPoint>,
    pub(crate) limits: NeedleSoftLimits,
    pub(crate) usable_range: NeedleTravelRange,
    pub(crate) live_voltage_v: Option<f64>,
    pub(crate) domain: CalibrationDomain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScopeZoomAxis {
    VerticalScale,
    Timebase,
}

fn scope_scale_steps() -> Vec<f64> {
    let mut steps = Vec::new();
    for exponent in -3..=1 {
        let decade = 10_f64.powi(exponent);
        for mantissa in [1.0, 2.0, 5.0] {
            let value = mantissa * decade;
            if (native_instruments::MIN_SCOPE_CH4_SCALE_V_PER_DIV
                ..=native_instruments::MAX_SCOPE_CH4_SCALE_V_PER_DIV)
                .contains(&value)
            {
                steps.push(value);
            }
        }
    }
    steps.sort_by(|left, right| left.total_cmp(right));
    steps
}

fn scope_timebase_steps() -> Vec<f64> {
    let mut steps = Vec::new();
    for exponent in -9..=1 {
        let decade = 10_f64.powi(exponent);
        for mantissa in [1.0, 2.0, 5.0] {
            let value = mantissa * decade;
            if (native_instruments::MIN_SCOPE_TIMEBASE_S_PER_DIV - 1e-12
                ..=native_instruments::MAX_SCOPE_TIMEBASE_S_PER_DIV + 1e-12)
                .contains(&value)
            {
                steps.push(value);
            }
        }
    }
    steps.sort_by(|left, right| left.total_cmp(right));
    steps
}

fn step_scope_value(steps: &[f64], current: f64, zoom_in: bool) -> f64 {
    let nearest = steps
        .iter()
        .copied()
        .min_by(|left, right| {
            (left - current)
                .abs()
                .partial_cmp(&(right - current).abs())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .unwrap_or(current);
    if zoom_in {
        steps
            .iter()
            .rev()
            .find(|value| **value < nearest - nearest.abs() * 0.02)
            .or_else(|| steps.first())
            .copied()
            .unwrap_or(nearest)
    } else {
        steps
            .iter()
            .find(|value| **value > nearest + nearest.abs() * 0.02)
            .or_else(|| steps.last())
            .copied()
            .unwrap_or(nearest)
    }
}

pub(crate) fn step_scope_ch4_scale(current: f64, zoom_in: bool) -> f64 {
    step_scope_value(&scope_scale_steps(), current, zoom_in)
}

pub(crate) fn step_scope_timebase(current: f64, zoom_in: bool) -> f64 {
    step_scope_value(&scope_timebase_steps(), current, zoom_in)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::needle_model::{ScopeReadback, WaveformSource, WavegenReadback, build_calibration};
    use native_instruments::WavegenPreset;

    fn calibration() -> NeedleCalibration {
        build_calibration(
            ScopeChannel::Four,
            CalibrationDirection::AToBExtends,
            1.0,
            crate::needle_model::CapturedVoltage {
                mean_voltage_v: -0.5,
                measured_unix_ms: 1_000,
            },
            crate::needle_model::CapturedVoltage {
                mean_voltage_v: 0.5,
                measured_unix_ms: 2_000,
            },
            3_000,
        )
        .expect("calibration")
    }

    #[test]
    fn plot_rect_insets_by_rem_padding_and_clamps_minimum_size() {
        let rect = PlotRect::from_canvas(10.0, 20.0, 400.0, 300.0, 16.0);
        assert_eq!(rect.left, 22.0);
        assert_eq!(rect.top, 32.0);
        assert_eq!(rect.width, 376.0);
        assert_eq!(rect.height, 276.0);
        let tiny = PlotRect::from_canvas(0.0, 0.0, 2.0, 2.0, 16.0);
        assert_eq!(tiny.width, 1.0);
        assert_eq!(tiny.height, 1.0);
        assert_eq!(PlotRect::local(4.0, 5.0, 0.5, 0.0).width, 1.0);
        assert_eq!(rect.x(-1.0), rect.left);
        assert_eq!(rect.y(2.0), rect.top + rect.height);
    }

    #[test]
    fn calibration_domain_maps_between_millimetres_volts_and_pixels() {
        let limits = NeedleSoftLimits::default();
        let calibration = calibration();
        let domain =
            CalibrationDomain::derive(limits, None, None, Some(&calibration), None, Some(0.2));
        assert!((domain.fraction_x(0.0) - 0.5).abs() < 1e-6);
        assert!((domain.fraction_y(0.0) - 0.5).abs() < 0.2);
        let plot = PlotRect {
            left: 10.0,
            top: 20.0,
            width: 200.0,
            height: 100.0,
        };
        let x = domain.x_pixel(0.0, plot);
        assert!((domain.mm_at_pixel(plot, x)).abs() < 1e-6);
        assert_eq!(domain.fraction_x(f64::NAN), 0.5);
        assert_eq!(domain.fraction_y(f64::INFINITY), 0.5);
        let geometry = CalibrationGeometry::measure_local(plot, domain);
        assert!((geometry.mm_at_x(x).expect("calibrated x mapping")).abs() < 1e-6);
        assert!(CalibrationGeometry::default().mm_at_x(0.0).is_none());
    }

    #[test]
    fn mechanics_geometry_derives_body_and_travel_from_plot_frame() {
        let plot = PlotRect {
            left: 100.0,
            top: 30.0,
            width: 500.0,
            height: 400.0,
        };
        let geometry = MechanicsGeometry::from_frame(plot, 40.0, 300.0, 16.0);
        assert_eq!(geometry.center_y, 40.0 + 162.0);
        assert_eq!(geometry.half_height, 150.0);
        assert_eq!(geometry.body_left, 100.0);
        assert_eq!(geometry.body_width, 140.0);
        assert_eq!(geometry.body_right, 240.0);
        assert_eq!(geometry.zero_x, 430.0);
        assert!(geometry.half_travel > 0.0);
        let zero_x = geometry.x_for_mm(
            0.0,
            NeedleTravelRange::derive(None, &ScopeReadback::default(), NeedleSoftLimits::default()),
        );
        assert_eq!(zero_x, geometry.zero_x);
        assert_eq!(geometry.axis_fraction_at(geometry.zero_x), 0.0);
        assert_eq!(MechanicsGeometry::default().axis_fraction_at(100.0), 0.0);
    }

    #[test]
    fn waveform_bounds_and_trace_are_derived_from_waveform_and_axis() {
        let waveform =
            AppliedWaveform::derive(&WavegenReadback::default(), &WavegenPreset::default());
        let (min, max) = waveform_plot_bounds(&waveform);
        assert!(min < waveform.offset_v - waveform.amplitude_vpp / 2.0);
        assert!(max > waveform.offset_v + waveform.amplitude_vpp / 2.0);
        let plot = PlotRect {
            left: 0.0,
            top: 0.0,
            width: 96.0,
            height: 100.0,
        };
        let axis = ValueAxis::new(min, max);
        let mut points = [(0.0_f32, 0.0_f32); 97];
        fill_waveform_trace(&waveform, 2.0, plot, axis, &mut points);
        assert_eq!(points.first().expect("first waveform point").0, 0.0);
        assert_eq!(points.get(96).expect("last waveform point").0, 96.0);
        assert!(points.iter().all(|(_, y)| (0.0..=100.0).contains(y)));
        assert_eq!(axis.fraction(max + 10.0), 0.0);
        assert_eq!(axis.fraction(min - 10.0), 1.0);
    }

    #[test]
    fn lvdt_trace_respects_window_bounds_capacity_and_calibration() {
        let mut history = LvdtHistory::default();
        for index in 0..300_u64 {
            history.push_reading(&native_instruments::LvdtReading::Measured {
                mean_voltage_v: index as f64 * 0.001 - 0.1,
                peak_to_peak_voltage_v: None,
                measured_unix_ms: 1_000 + index,
            });
        }
        let calibration = calibration();
        let trace = collect_lvdt_trace(&history, Some(&calibration), 1_000.0, 1_000.0);
        let slice = trace.as_slice();
        assert_eq!(slice.len(), LVDT_HISTORY_CAPACITY);
        assert!(
            slice
                .iter()
                .all(|&(fraction, value)| (0.0..=1.0).contains(&fraction) && value.is_finite())
        );
        let empty = collect_lvdt_trace(&history, None, 10_000.0, 100.0);
        assert!(empty.as_slice().is_empty());
        assert_eq!(
            empty.bounds(false, NeedleSoftLimits::default()),
            (-1.0, 1.0)
        );
        let limits = NeedleSoftLimits::default();
        let (min, max) = trace.bounds(true, limits);
        assert!(min < limits.min_mm);
        assert!(max > limits.max_mm);
        assert!(lvdt_plot_bounds(false, limits, -2.0, 2.0, 1).0 < -2.0);
    }

    #[test]
    fn calibration_panel_tracks_candidate_dirty_state_captured_points_and_freeze_tones() {
        let waveform =
            AppliedWaveform::derive(&WavegenReadback::default(), &WavegenPreset::default());
        let calibration = calibration();
        let limits = NeedleSoftLimits::default();
        let motion = crate::needle_model::resolve_motion(
            &native_instruments::LvdtReading::Measured {
                mean_voltage_v: 0.25,
                peak_to_peak_voltage_v: Some(0.5),
                measured_unix_ms: 2_000,
            },
            Some(&calibration),
            limits,
            &waveform,
            2_500,
        );
        assert_eq!(
            freeze_indicator(true, &motion, true, "CH4").tone,
            FreezeTone::Success
        );
        assert_eq!(
            freeze_indicator(false, &motion, true, "CH4").tone,
            FreezeTone::Warning
        );
        let uncalibrated_motion = crate::needle_model::resolve_motion(
            &native_instruments::LvdtReading::Unknown,
            None,
            limits,
            &waveform,
            2_500,
        );
        assert_eq!(
            freeze_indicator(true, &uncalibrated_motion, false, "CH4").tone,
            FreezeTone::Secondary
        );
        assert_eq!(
            freeze_indicator(
                true,
                &crate::needle_model::MotionResolution::Failed,
                true,
                "CH4"
            )
            .tone,
            FreezeTone::Danger
        );

        let point_a = CalibrationPoint {
            position_mm: -0.5,
            voltage_v: -0.5,
            captured_unix_ms: 1_000,
        };
        let point_b = CalibrationPoint {
            position_mm: 0.5,
            voltage_v: 0.5,
            captured_unix_ms: 2_000,
        };
        let clean = CalibrationPanelModel::derive(
            ScopeChannel::Four,
            Some(&calibration),
            Some(&calibration),
            CalibrationDirection::AToBExtends,
            1.0,
            Some(point_a),
            None,
            Some(0.2),
            Some(0.4),
        );
        assert!(clean.has_calibration);
        assert!(clean.saved_matches_candidate);
        assert!(!clean.candidate_dirty);
        assert_eq!(clean.status_tone, CalibrationTone::Success);
        assert_eq!(clean.point_a_position_mm, point_a.position_mm);
        assert_eq!(clean.point_b_position_mm, 0.5);
        assert!(clean.candidate_text.is_empty());
        assert!(!clean.live_text.is_empty());

        let mut candidate = calibration.clone();
        candidate.zero_voltage_v += 0.125;
        let dirty = CalibrationPanelModel::derive(
            ScopeChannel::Four,
            Some(&calibration),
            Some(&candidate),
            CalibrationDirection::AToBRetracts,
            2.0,
            Some(point_a),
            Some(point_b),
            None,
            None,
        );
        assert!(dirty.has_calibration);
        assert!(!dirty.saved_matches_candidate);
        assert!(dirty.candidate_dirty);
        assert!(!dirty.candidate_text.is_empty());
        assert_eq!(dirty.point_a_position_mm, point_a.position_mm);
        assert_eq!(dirty.point_b_position_mm, point_b.position_mm);
        assert!(!dirty.live_text.is_empty());

        let uncalibrated = CalibrationPanelModel::derive(
            ScopeChannel::Four,
            None,
            None,
            CalibrationDirection::AToBExtends,
            1.0,
            None,
            None,
            None,
            None,
        );
        assert!(!uncalibrated.has_calibration);
        assert!(uncalibrated.saved_matches_candidate);
        assert!(!uncalibrated.candidate_dirty);
        assert_eq!(uncalibrated.status_tone, CalibrationTone::Warning);
        assert_eq!(uncalibrated.point_a_position_mm, -0.5);
        assert_eq!(uncalibrated.point_b_position_mm, 0.5);
    }

    #[test]
    fn target_summaries_and_scope_zoom_steps_remain_bounded() {
        let uncalibrated =
            NeedleTravelRange::derive(None, &ScopeReadback::default(), NeedleSoftLimits::default());
        assert_eq!(
            target_range_summary(&uncalibrated),
            "Uncalibrated · mm locked"
        );
        assert_eq!(
            calibration_summary_for_pane(ScopeChannel::Four, None),
            "CH4 uncalibrated."
        );
        assert_eq!(format_voltage(1.25), "1.2500 V");
        assert_eq!(format_mm(-0.5), "-0.500 mm");
        assert_eq!(format_rail_mm(2.0), "2.000 mm");
        assert_eq!(format_hz(1_500.0), "1.500 kHz");
        let scale_in = step_scope_ch4_scale(1.0, true);
        assert!(scale_in < 1.0);
        let scale_out = step_scope_ch4_scale(scale_in, false);
        assert_eq!(scale_out, 1.0);
        let time_in = step_scope_timebase(1e-3, true);
        assert!(time_in < 1e-3);
        let min_time = step_scope_timebase(1e-12, true);
        assert!(min_time >= native_instruments::MIN_SCOPE_TIMEBASE_S_PER_DIV - 1e-15);
        assert!(
            step_scope_ch4_scale(5.0, false)
                <= native_instruments::MAX_SCOPE_CH4_SCALE_V_PER_DIV + 1e-12
        );
    }

    #[test]
    fn waveform_source_and_motion_source_helpers_are_pure() {
        let preset = WavegenPreset::default();
        let waveform = AppliedWaveform::derive(&WavegenReadback::default(), &preset);
        assert_eq!(waveform.source, WaveformSource::SavedPreset);
        let motion = crate::needle_model::resolve_motion(
            &native_instruments::LvdtReading::Unknown,
            Some(&calibration()),
            NeedleSoftLimits::default(),
            &waveform,
            10,
        );
        assert_eq!(motion.source(), MotionSource::AppliedWaveformEstimate);
    }
}
