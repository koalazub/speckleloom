use native_instruments::ScopeChannel;

use super::readback::ScopeReadback;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalibrationPointLabel {
    A,
    B,
}

impl CalibrationPointLabel {
    fn label(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum NeedleCalibrationError {
    SoftLimitsNotFinite,
    SoftLimitsMustBracketZero,
    SoftLimitsMinimumNotLessThanMaximum,
    SeparationNotFinite,
    SeparationNotNumber {
        source: std::num::ParseFloatError,
    },
    SeparationEmpty,
    CalibrationZeroNotFinite,
    CalibrationSlopeInvalid,
    CalibrationTimestampRequired,
    CalibrationProvenanceRequired,
    LvdtVoltageNotFinite,
    LvdtDisplacementNotFinite,
    LvdtPeakToPeakVoltageInvalid,
    PointVoltageNotFinite {
        point: CalibrationPointLabel,
    },
    PointPositionNotFinite {
        point: CalibrationPointLabel,
    },
    PointsNotDistinct,
    PointAMissing {
        channel: ScopeChannel,
    },
    PointBMissing {
        channel: ScopeChannel,
    },
}

impl std::fmt::Display for NeedleCalibrationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SoftLimitsNotFinite => {
                formatter.write_str("Needle soft limits must be finite numbers.")
            }
            Self::SoftLimitsMustBracketZero => {
                formatter.write_str("Needle soft limits must bracket zero displacement.")
            }
            Self::SoftLimitsMinimumNotLessThanMaximum => formatter
                .write_str("Needle soft limit minimum must be less than the maximum."),
            Self::SeparationNotFinite => formatter
                .write_str("Known separation must be a finite number greater than 0 mm."),
            Self::SeparationNotNumber { .. } => {
                formatter.write_str("Known separation must be a number in mm.")
            }
            Self::SeparationEmpty => formatter.write_str("Enter the known separation in mm."),
            Self::CalibrationZeroNotFinite => {
                formatter.write_str("Calibration zero voltage must be finite.")
            }
            Self::CalibrationSlopeInvalid => {
                formatter.write_str("Calibration slope must be finite and nonzero.")
            }
            Self::CalibrationTimestampRequired => {
                formatter.write_str("Calibration timestamp is required.")
            }
            Self::CalibrationProvenanceRequired => {
                formatter.write_str("Calibration provenance is required.")
            }
            Self::LvdtVoltageNotFinite => formatter.write_str("LVDT voltage must be finite."),
            Self::LvdtDisplacementNotFinite => {
                formatter.write_str("LVDT displacement is not finite.")
            }
            Self::LvdtPeakToPeakVoltageInvalid => formatter
                .write_str("LVDT peak-to-peak voltage must be finite and nonnegative."),
            Self::PointVoltageNotFinite { point } => {
                write!(formatter, "Point {} voltage must be finite.", point.label())
            }
            Self::PointPositionNotFinite { point } => {
                write!(formatter, "Point {} position must be finite.", point.label())
            }
            Self::PointsNotDistinct => {
                formatter.write_str("Calibration points need distinct positions.")
            }
            Self::PointAMissing { channel } => write!(
                formatter,
                "Set point A from live {} first.",
                channel.label()
            ),
            Self::PointBMissing { channel } => write!(
                formatter,
                "Set point B from live {} first.",
                channel.label()
            ),
        }
    }
}

impl std::error::Error for NeedleCalibrationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::SeparationNotNumber { source } => Some(source),
            _ => None,
        }
    }
}

pub const DEFAULT_NEEDLE_SOFT_LIMIT_MIN_MM: f64 = -2.0;
pub const DEFAULT_NEEDLE_SOFT_LIMIT_MAX_MM: f64 = 2.0;
pub const DEFAULT_CALIBRATION_SEPARATION_MM: f64 = 1.0;
pub const MIN_CALIBRATION_SEPARATION_MM: f64 = 0.05;
pub const TARGET_NUDGE_STEP_MM: f64 = 0.05;
pub const SCOPE_VERTICAL_DIVISIONS: f64 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NeedleSoftLimits {
    pub min_mm: f64,
    pub max_mm: f64,
}

impl Default for NeedleSoftLimits {
    fn default() -> Self {
        Self {
            min_mm: DEFAULT_NEEDLE_SOFT_LIMIT_MIN_MM,
            max_mm: DEFAULT_NEEDLE_SOFT_LIMIT_MAX_MM,
        }
    }
}

impl NeedleSoftLimits {
    pub fn validate(&self) -> Result<(), NeedleCalibrationError> {
        if !self.min_mm.is_finite() || !self.max_mm.is_finite() {
            return Err(NeedleCalibrationError::SoftLimitsNotFinite);
        }
        if self.min_mm >= 0.0 || self.max_mm <= 0.0 {
            return Err(NeedleCalibrationError::SoftLimitsMustBracketZero);
        }
        if self.min_mm >= self.max_mm {
            return Err(NeedleCalibrationError::SoftLimitsMinimumNotLessThanMaximum);
        }
        Ok(())
    }

    pub fn span_mm(&self) -> f64 {
        self.max_mm - self.min_mm
    }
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
        scope: &ScopeReadback,
        soft_limits: NeedleSoftLimits,
    ) -> Self {
        let soft = if soft_limits.validate().is_ok() {
            soft_limits
        } else {
            NeedleSoftLimits::default()
        };
        let Some(calibration) = calibration.filter(|calibration| calibration.validate().is_ok())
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
        let scope_half_travel_mm = scope.measurable_half_travel_mm(calibration);
        let (min_mm, max_mm, scope_limited) = match scope_half_travel_mm {
            Some(half) if half.is_finite() && half > 0.0 => {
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
            _ => (soft.min_mm, soft.max_mm, false),
        };
        Self {
            soft_limits: soft,
            min_mm,
            max_mm,
            calibrated: true,
            scope_limited,
            scope_half_travel_mm,
        }
    }

    pub fn clamp_mm(&self, mm: f64) -> f64 {
        if !mm.is_finite() {
            return 0.0;
        }
        mm.clamp(self.min_mm, self.max_mm)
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
        let clamped = fraction.clamp(-1.0, 1.0);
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CalibrationDirection {
    #[default]
    AToBExtends,
    AToBRetracts,
}

impl CalibrationDirection {
    pub fn label(self) -> &'static str {
        match self {
            Self::AToBExtends => "A→B extends (+)",
            Self::AToBRetracts => "A→B retracts (−)",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::AToBExtends => "Point A negative, point B positive.",
            Self::AToBRetracts => "Point A positive, point B negative.",
        }
    }

    pub fn positions_mm(self, separation_mm: f64) -> Result<(f64, f64), NeedleCalibrationError> {
        validate_separation_mm(separation_mm)?;
        let half = separation_mm / 2.0;
        Ok(match self {
            Self::AToBExtends => (-half, half),
            Self::AToBRetracts => (half, -half),
        })
    }
}

pub fn validate_separation_mm(separation_mm: f64) -> Result<(), NeedleCalibrationError> {
    if !separation_mm.is_finite() || separation_mm <= 0.0 {
        return Err(NeedleCalibrationError::SeparationNotFinite);
    }
    Ok(())
}

pub fn parse_calibration_separation_mm(text: &str) -> Result<f64, NeedleCalibrationError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(NeedleCalibrationError::SeparationEmpty);
    }
    let value: f64 = trimmed
        .parse()
        .map_err(|source| NeedleCalibrationError::SeparationNotNumber { source })?;
    validate_separation_mm(value)?;
    Ok(value)
}

#[derive(Clone, Debug, PartialEq)]
pub struct NeedleCalibration {
    pub zero_voltage_v: f64,
    pub volts_per_mm: f64,
    pub calibrated_unix_ms: u64,
    pub provenance: String,
}

impl NeedleCalibration {
    pub fn validate(&self) -> Result<(), NeedleCalibrationError> {
        if !self.zero_voltage_v.is_finite() {
            return Err(NeedleCalibrationError::CalibrationZeroNotFinite);
        }
        if !self.volts_per_mm.is_finite() || self.volts_per_mm == 0.0 {
            return Err(NeedleCalibrationError::CalibrationSlopeInvalid);
        }
        if self.calibrated_unix_ms == 0 {
            return Err(NeedleCalibrationError::CalibrationTimestampRequired);
        }
        if self.provenance.trim().is_empty() {
            return Err(NeedleCalibrationError::CalibrationProvenanceRequired);
        }
        Ok(())
    }

    pub fn displacement_mm(&self, mean_voltage_v: f64) -> Result<f64, NeedleCalibrationError> {
        self.validate()?;
        if !mean_voltage_v.is_finite() {
            return Err(NeedleCalibrationError::LvdtVoltageNotFinite);
        }
        let mm = (mean_voltage_v - self.zero_voltage_v) / self.volts_per_mm;
        if !mm.is_finite() {
            return Err(NeedleCalibrationError::LvdtDisplacementNotFinite);
        }
        Ok(mm)
    }

    pub fn peak_to_peak_mm(
        &self,
        peak_to_peak_voltage_v: f64,
    ) -> Result<f64, NeedleCalibrationError> {
        self.validate()?;
        if !peak_to_peak_voltage_v.is_finite() || peak_to_peak_voltage_v < 0.0 {
            return Err(NeedleCalibrationError::LvdtPeakToPeakVoltageInvalid);
        }
        Ok(peak_to_peak_voltage_v / self.volts_per_mm.abs())
    }

    pub fn voltage_for_mm(&self, position_mm: f64) -> f64 {
        self.zero_voltage_v + self.volts_per_mm * position_mm
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum CalibrationChange {
    Set(NeedleCalibration),
    Clear,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CalibrationPoint {
    pub position_mm: f64,
    pub voltage_v: f64,
    pub captured_unix_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CapturedVoltage {
    pub mean_voltage_v: f64,
    pub measured_unix_ms: u64,
}

pub fn fit_calibration_from_points(
    point_a: CalibrationPoint,
    point_b: CalibrationPoint,
    calibrated_unix_ms: u64,
    provenance: String,
) -> Result<NeedleCalibration, NeedleCalibrationError> {
    for (point_label, point) in [
        (CalibrationPointLabel::A, point_a),
        (CalibrationPointLabel::B, point_b),
    ] {
        if !point.voltage_v.is_finite() {
            return Err(NeedleCalibrationError::PointVoltageNotFinite {
                point: point_label,
            });
        }
        if !point.position_mm.is_finite() {
            return Err(NeedleCalibrationError::PointPositionNotFinite {
                point: point_label,
            });
        }
    }
    let delta_mm = point_b.position_mm - point_a.position_mm;
    if !delta_mm.is_finite() || delta_mm == 0.0 {
        return Err(NeedleCalibrationError::PointsNotDistinct);
    }
    let volts_per_mm = (point_b.voltage_v - point_a.voltage_v) / delta_mm;
    if !volts_per_mm.is_finite() || volts_per_mm == 0.0 {
        return Err(NeedleCalibrationError::CalibrationSlopeInvalid);
    }
    let zero_voltage_v = point_a.voltage_v - volts_per_mm * point_a.position_mm;
    if !zero_voltage_v.is_finite() {
        return Err(NeedleCalibrationError::CalibrationZeroNotFinite);
    }
    let calibration = NeedleCalibration {
        zero_voltage_v,
        volts_per_mm,
        calibrated_unix_ms,
        provenance,
    };
    calibration.validate()?;
    Ok(calibration)
}

pub fn calibration_provenance(
    channel: ScopeChannel,
    point_a: CalibrationPoint,
    point_b: CalibrationPoint,
    separation_mm: f64,
) -> String {
    let label = channel.label();
    format!(
        "Two-point {label} VAVerage calibration. Point A {:.6} V ({}) at {:+.3} mm. Point B {:.6} V ({}) at {:+.3} mm. Separation {:.3} mm. Solartron OD5 via DSO-X 2024A {label}.",
        point_a.voltage_v,
        format_unix_ms_utc(point_a.captured_unix_ms),
        point_a.position_mm,
        point_b.voltage_v,
        format_unix_ms_utc(point_b.captured_unix_ms),
        point_b.position_mm,
        separation_mm,
    )
}

pub fn build_calibration(
    channel: ScopeChannel,
    direction: CalibrationDirection,
    separation_mm: f64,
    point_a: CapturedVoltage,
    point_b: CapturedVoltage,
    calibrated_unix_ms: u64,
) -> Result<NeedleCalibration, NeedleCalibrationError> {
    let (a_position_mm, b_position_mm) = direction.positions_mm(separation_mm)?;
    build_calibration_from_points(
        channel,
        CalibrationPoint {
            position_mm: a_position_mm,
            voltage_v: point_a.mean_voltage_v,
            captured_unix_ms: point_a.measured_unix_ms,
        },
        CalibrationPoint {
            position_mm: b_position_mm,
            voltage_v: point_b.mean_voltage_v,
            captured_unix_ms: point_b.measured_unix_ms,
        },
        calibrated_unix_ms,
    )
}

pub fn build_calibration_from_points(
    channel: ScopeChannel,
    point_a: CalibrationPoint,
    point_b: CalibrationPoint,
    calibrated_unix_ms: u64,
) -> Result<NeedleCalibration, NeedleCalibrationError> {
    let separation_mm = (point_b.position_mm - point_a.position_mm).abs();
    let provenance = calibration_provenance(channel, point_a, point_b, separation_mm);
    fit_calibration_from_points(point_a, point_b, calibrated_unix_ms, provenance)
}

pub fn format_unix_ms_utc(unix_ms: u64) -> String {
    let total_seconds = unix_ms / 1000;
    let days = (total_seconds / 86_400) as i64;
    let seconds_of_day = total_seconds % 86_400;
    let hours = seconds_of_day / 3_600;
    let minutes = (seconds_of_day % 3_600) / 60;
    let seconds = seconds_of_day % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    format!("{year:04}-{month:02}-{day:02} {hours:02}:{minutes:02}:{seconds:02} UTC")
}
