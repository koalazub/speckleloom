use std::collections::VecDeque;

use native_instruments::LvdtReading;

use super::calibration::{NeedleCalibration, NeedleSoftLimits};
use super::readback::{
    AppliedWaveform, ESTIMATE_AMPLITUDE_MAX_FRACTION, ESTIMATE_AMPLITUDE_MIN_FRACTION,
    ESTIMATE_REFERENCE_VPP,
};

pub const LVDT_HISTORY_CAPACITY: usize = 256;
pub const STALE_READING_MS: u64 = 5_000;
pub const LIMIT_APPROACH_MARGIN_FRACTION: f64 = 0.2;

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
    if limits.validate().is_err() {
        return LimitProximity::Unknown;
    }
    if !position_mm.is_finite() {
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

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LvdtSample {
    pub measured_unix_ms: u64,
    pub mean_voltage_v: f64,
    pub peak_to_peak_voltage_v: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct LvdtHistory {
    samples: VecDeque<LvdtSample>,
    last_measured_unix_ms: Option<u64>,
}

impl Default for LvdtHistory {
    fn default() -> Self {
        Self {
            samples: VecDeque::with_capacity(LVDT_HISTORY_CAPACITY),
            last_measured_unix_ms: None,
        }
    }
}

impl LvdtHistory {
    pub fn push_reading(&mut self, reading: &LvdtReading) -> bool {
        let LvdtReading::Measured {
            mean_voltage_v,
            peak_to_peak_voltage_v,
            measured_unix_ms,
        } = reading
        else {
            return false;
        };
        if !mean_voltage_v.is_finite() {
            return false;
        }
        if self.last_measured_unix_ms == Some(*measured_unix_ms) {
            return false;
        }
        let peak_to_peak_voltage_v =
            peak_to_peak_voltage_v.filter(|value| value.is_finite() && *value >= 0.0);
        if self.samples.len() == LVDT_HISTORY_CAPACITY {
            self.samples.pop_front();
        }
        self.samples.push_back(LvdtSample {
            measured_unix_ms: *measured_unix_ms,
            mean_voltage_v: *mean_voltage_v,
            peak_to_peak_voltage_v,
        });
        self.last_measured_unix_ms = Some(*measured_unix_ms);
        true
    }

    pub fn samples(&self) -> &VecDeque<LvdtSample> {
        &self.samples
    }

    pub fn clear(&mut self) {
        self.samples.clear();
        self.last_measured_unix_ms = None;
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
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
pub enum MotionSource {
    Uncalibrated,
    MeasuredLvdt,
    AppliedWaveformEstimate,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadingFreshness {
    Live,
    Stale,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RawReading {
    Unavailable,
    Measured {
        freshness: ReadingFreshness,
        mean_voltage_v: f64,
        peak_to_peak_voltage_v: Option<f64>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum MotionResolution {
    Uncalibrated {
        reading: RawReading,
    },
    MeasuredLvdt {
        center_mm: f64,
        amplitude_mm: f64,
        freshness: ReadingFreshness,
        raw_mean_voltage_v: f64,
    },
    AppliedWaveformEstimate {
        amplitude_mm: f64,
    },
    Failed,
}

impl MotionResolution {
    pub fn source(&self) -> MotionSource {
        match self {
            Self::Uncalibrated { .. } => MotionSource::Uncalibrated,
            Self::MeasuredLvdt { .. } => MotionSource::MeasuredLvdt,
            Self::AppliedWaveformEstimate { .. } => MotionSource::AppliedWaveformEstimate,
            Self::Failed => MotionSource::Failed,
        }
    }

    pub fn has_mm_travel(&self) -> bool {
        matches!(
            self,
            Self::MeasuredLvdt { .. } | Self::AppliedWaveformEstimate { .. }
        )
    }

    pub fn center_mm(&self) -> f64 {
        match self {
            Self::MeasuredLvdt { center_mm, .. } => *center_mm,
            Self::Uncalibrated { .. } | Self::AppliedWaveformEstimate { .. } | Self::Failed => 0.0,
        }
    }

    pub fn amplitude_mm(&self) -> f64 {
        match self {
            Self::MeasuredLvdt { amplitude_mm, .. }
            | Self::AppliedWaveformEstimate { amplitude_mm } => *amplitude_mm,
            Self::Uncalibrated { .. } | Self::Failed => 0.0,
        }
    }

    pub fn live(&self) -> bool {
        match self {
            Self::MeasuredLvdt { freshness, .. } => *freshness == ReadingFreshness::Live,
            Self::Uncalibrated {
                reading:
                    RawReading::Measured {
                        freshness: ReadingFreshness::Live,
                        ..
                    },
            } => true,
            _ => false,
        }
    }

    pub fn stale(&self) -> bool {
        match self {
            Self::MeasuredLvdt { freshness, .. } => *freshness == ReadingFreshness::Stale,
            Self::Uncalibrated {
                reading:
                    RawReading::Measured {
                        freshness: ReadingFreshness::Stale,
                        ..
                    },
            } => true,
            _ => false,
        }
    }

    pub fn measured(&self) -> bool {
        matches!(self, Self::MeasuredLvdt { .. })
    }

    pub fn raw_mean_voltage_v(&self) -> Option<f64> {
        match self {
            Self::Uncalibrated {
                reading: RawReading::Measured { mean_voltage_v, .. },
            } => Some(*mean_voltage_v),
            Self::MeasuredLvdt {
                raw_mean_voltage_v, ..
            } => Some(*raw_mean_voltage_v),
            Self::Uncalibrated { .. } | Self::AppliedWaveformEstimate { .. } | Self::Failed => None,
        }
    }
}

pub fn resolve_motion(
    reading: &LvdtReading,
    calibration: Option<&NeedleCalibration>,
    limits: NeedleSoftLimits,
    waveform: &AppliedWaveform,
    now_unix_ms: u64,
) -> MotionResolution {
    let Some(calibration) = calibration.filter(|calibration| calibration.validate().is_ok()) else {
        let raw_reading = match reading {
            LvdtReading::Measured {
                mean_voltage_v,
                peak_to_peak_voltage_v,
                measured_unix_ms,
            } => {
                let stale = now_unix_ms.saturating_sub(*measured_unix_ms) > STALE_READING_MS;
                RawReading::Measured {
                    freshness: if stale {
                        ReadingFreshness::Stale
                    } else {
                        ReadingFreshness::Live
                    },
                    mean_voltage_v: *mean_voltage_v,
                    peak_to_peak_voltage_v: *peak_to_peak_voltage_v,
                }
            }
            LvdtReading::Unknown | LvdtReading::Failed { .. } => RawReading::Unavailable,
        };
        return MotionResolution::Uncalibrated {
            reading: raw_reading,
        };
    };
    match reading {
        LvdtReading::Measured {
            mean_voltage_v,
            peak_to_peak_voltage_v,
            measured_unix_ms,
        } => {
            let center_mm = match calibration.displacement_mm(*mean_voltage_v) {
                Ok(center_mm) => center_mm,
                Err(_) => return MotionResolution::Failed,
            };
            let stale = now_unix_ms.saturating_sub(*measured_unix_ms) > STALE_READING_MS;
            let peak_to_peak_mm = match peak_to_peak_voltage_v {
                Some(value) => match calibration.peak_to_peak_mm(*value) {
                    Ok(peak_to_peak_mm) => Some(peak_to_peak_mm),
                    Err(_) => None,
                },
                None => None,
            };
            let amplitude_mm = if stale {
                0.0
            } else {
                match peak_to_peak_mm {
                    Some(value) => value / 2.0,
                    None => 0.0,
                }
            };
            MotionResolution::MeasuredLvdt {
                center_mm,
                amplitude_mm,
                freshness: if stale {
                    ReadingFreshness::Stale
                } else {
                    ReadingFreshness::Live
                },
                raw_mean_voltage_v: *mean_voltage_v,
            }
        }
        LvdtReading::Failed { .. } => MotionResolution::Failed,
        LvdtReading::Unknown => {
            let half_span = if limits.validate().is_ok() {
                limits.span_mm().abs() / 2.0
            } else {
                0.0
            };
            let drive_fraction = (waveform.amplitude_vpp / ESTIMATE_REFERENCE_VPP).clamp(
                ESTIMATE_AMPLITUDE_MIN_FRACTION,
                ESTIMATE_AMPLITUDE_MAX_FRACTION,
            );
            let amplitude_mm = half_span * drive_fraction;
            MotionResolution::AppliedWaveformEstimate { amplitude_mm }
        }
    }
}

pub fn needle_position_mm(
    motion: &MotionResolution,
    waveform: &AppliedWaveform,
    progress_cycles: f64,
) -> f64 {
    if !motion.has_mm_travel() || motion.amplitude_mm() <= 0.0 {
        return motion.center_mm();
    }
    let shape = waveform.unit_at_progress(progress_cycles);
    motion.center_mm() + motion.amplitude_mm() * shape
}

pub fn motion_limit_proximity(
    motion: &MotionResolution,
    envelope: &StrokeEnvelope,
    limits: NeedleSoftLimits,
    current_mm: f64,
) -> LimitProximity {
    if !motion.has_mm_travel() {
        return LimitProximity::Unknown;
    }
    let current = limit_proximity(current_mm, limits);
    let center = if motion.measured() {
        limit_proximity(motion.center_mm(), limits)
    } else {
        LimitProximity::Unknown
    };
    current
        .more_severe(center)
        .more_severe(envelope.proximity(limits))
}
