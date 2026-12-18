use std::f64::consts::TAU;

use native_instruments::{
    AttributeId, InstrumentSnapshot, InstrumentValue, ScopeAttribute, WaveformFunction,
    WavegenAttribute, WavegenPreset,
};

use super::calibration::{NeedleCalibration, SCOPE_VERTICAL_DIVISIONS};

pub const MIN_PREVIEW_WINDOW_S: f64 = 0.5;
pub const MAX_PREVIEW_WINDOW_S: f64 = 8.0;
pub const ESTIMATE_AMPLITUDE_MIN_FRACTION: f64 = 0.25;
pub const ESTIMATE_AMPLITUDE_MAX_FRACTION: f64 = 0.8;
pub const ESTIMATE_REFERENCE_VPP: f64 = 1.0;
pub const DEFAULT_PREVIEW_WINDOW_S: f64 = 4.0;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct WavegenReadback {
    pub function: Option<WaveformFunction>,
    pub function_text: Option<String>,
    pub frequency_hz: Option<f64>,
    pub amplitude_vpp: Option<f64>,
    pub offset_v: Option<f64>,
    pub phase_deg: Option<f64>,
    pub output_on: Option<bool>,
    pub sync_on: Option<bool>,
    pub error_queue: Option<String>,
}

fn snapshot_bool(snapshot: &InstrumentSnapshot, id: AttributeId) -> Option<bool> {
    match snapshot.get(&id) {
        Some(InstrumentValue::Bool(value)) => Some(*value),
        _ => None,
    }
}

fn snapshot_f64(snapshot: &InstrumentSnapshot, id: AttributeId) -> Option<f64> {
    match snapshot.get(&id) {
        Some(InstrumentValue::F64(value)) if value.is_finite() => Some(*value),
        Some(InstrumentValue::I64(value)) => Some(*value as f64),
        Some(InstrumentValue::U64(value)) => Some(*value as f64),
        _ => None,
    }
}

fn snapshot_u64(snapshot: &InstrumentSnapshot, id: AttributeId) -> Option<u64> {
    match snapshot.get(&id) {
        Some(InstrumentValue::U64(value)) => Some(*value),
        Some(InstrumentValue::I64(value)) if *value >= 0 => Some(*value as u64),
        _ => None,
    }
}

fn snapshot_text(snapshot: &InstrumentSnapshot, id: AttributeId) -> Option<String> {
    match snapshot.get(&id) {
        Some(InstrumentValue::Text(value)) => Some(value.trim().to_owned()),
        _ => None,
    }
}

impl WavegenReadback {
    pub fn from_snapshot(snapshot: &InstrumentSnapshot) -> Self {
        let function_text = snapshot_text(
            snapshot,
            AttributeId::WaveformGenerator(WavegenAttribute::Function),
        );
        let function = function_text.as_deref().and_then(WaveformFunction::parse);
        Self {
            function,
            function_text,
            frequency_hz: snapshot_f64(
                snapshot,
                AttributeId::WaveformGenerator(WavegenAttribute::FrequencyHz),
            )
            .filter(|value| *value > 0.0),
            amplitude_vpp: snapshot_f64(
                snapshot,
                AttributeId::WaveformGenerator(WavegenAttribute::VoltageVpp),
            )
            .filter(|value| *value >= 0.0),
            offset_v: snapshot_f64(
                snapshot,
                AttributeId::WaveformGenerator(WavegenAttribute::OffsetV),
            ),
            phase_deg: snapshot_f64(
                snapshot,
                AttributeId::WaveformGenerator(WavegenAttribute::PhaseDeg),
            ),
            output_on: snapshot_bool(
                snapshot,
                AttributeId::WaveformGenerator(WavegenAttribute::OutputOn),
            ),
            sync_on: snapshot_bool(
                snapshot,
                AttributeId::WaveformGenerator(WavegenAttribute::SyncOn),
            ),
            error_queue: snapshot_text(
                snapshot,
                AttributeId::WaveformGenerator(WavegenAttribute::ErrorQueue),
            ),
        }
    }

    pub fn has_any_readback(&self) -> bool {
        self.function.is_some()
            || self.function_text.is_some()
            || self.frequency_hz.is_some()
            || self.amplitude_vpp.is_some()
            || self.offset_v.is_some()
            || self.phase_deg.is_some()
            || self.output_on.is_some()
            || self.sync_on.is_some()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScopeReadback {
    pub ch4_display_on: Option<bool>,
    pub ch4_scale_v_per_div: Option<f64>,
    pub ch4_coupling: Option<String>,
    pub timebase_s_per_div: Option<f64>,
    pub waveform_intensity: Option<u64>,
    pub labels_on: Option<bool>,
}

impl ScopeReadback {
    pub fn from_snapshot(snapshot: &InstrumentSnapshot) -> Self {
        Self {
            ch4_display_on: snapshot_bool(
                snapshot,
                AttributeId::Oscilloscope(ScopeAttribute::Ch4DisplayOn),
            ),
            ch4_scale_v_per_div: snapshot_f64(
                snapshot,
                AttributeId::Oscilloscope(ScopeAttribute::Ch4ScaleVPerDiv),
            )
            .filter(|value| *value > 0.0),
            ch4_coupling: snapshot_text(
                snapshot,
                AttributeId::Oscilloscope(ScopeAttribute::Ch4Coupling),
            ),
            timebase_s_per_div: snapshot_f64(
                snapshot,
                AttributeId::Oscilloscope(ScopeAttribute::TimebaseSPerDiv),
            )
            .filter(|value| *value > 0.0),
            waveform_intensity: snapshot_u64(
                snapshot,
                AttributeId::Oscilloscope(ScopeAttribute::WaveformIntensity),
            ),
            labels_on: snapshot_bool(
                snapshot,
                AttributeId::Oscilloscope(ScopeAttribute::LabelsOn),
            ),
        }
    }

    pub fn has_ch4_readback(&self) -> bool {
        self.ch4_display_on.is_some()
            || self.ch4_scale_v_per_div.is_some()
            || self.ch4_coupling.is_some()
    }

    pub fn has_scale_and_timebase(&self) -> bool {
        self.ch4_scale_v_per_div
            .is_some_and(|value| value.is_finite() && value > 0.0)
            && self
                .timebase_s_per_div
                .is_some_and(|value| value.is_finite() && value > 0.0)
    }

    pub fn measurable_half_travel_mm(&self, calibration: &NeedleCalibration) -> Option<f64> {
        match calibration.validate() {
            Ok(()) => {}
            Err(_) => return None,
        }
        if !self.has_scale_and_timebase() {
            return None;
        }
        let scale = self.ch4_scale_v_per_div?;
        let half_voltage_v = scale * SCOPE_VERTICAL_DIVISIONS / 2.0;
        let half_mm = half_voltage_v / calibration.volts_per_mm.abs();
        (half_mm.is_finite() && half_mm > 0.0).then_some(half_mm)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaveformSource {
    ScpiReadback,
    SavedPreset,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AppliedWaveform {
    pub function: WaveformFunction,
    pub frequency_hz: f64,
    pub amplitude_vpp: f64,
    pub offset_v: f64,
    pub phase_deg: f64,
    pub output_on: Option<bool>,
    pub sync_on: Option<bool>,
    pub source: WaveformSource,
    pub readback_present: bool,
    pub readback_complete: bool,
}

fn fallback_frequency(value: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        WavegenPreset::default().frequency_hz
    }
}

impl AppliedWaveform {
    pub fn derive(readback: &WavegenReadback, preset: &WavegenPreset) -> Self {
        let readback_present = readback.has_any_readback();
        let function = readback.function.unwrap_or(preset.waveform);
        let frequency_hz = fallback_frequency(
            readback
                .frequency_hz
                .filter(|value| value.is_finite() && *value > 0.0)
                .unwrap_or(preset.frequency_hz),
        );
        let amplitude_vpp = readback
            .amplitude_vpp
            .filter(|value| value.is_finite() && *value >= 0.0)
            .unwrap_or(preset.amplitude_vpp);
        let offset_v = readback
            .offset_v
            .filter(|value| value.is_finite())
            .unwrap_or(preset.offset_v);
        let phase_deg = readback
            .phase_deg
            .filter(|value| value.is_finite())
            .unwrap_or(preset.phase_deg);
        let readback_complete = readback.function.is_some()
            && readback.frequency_hz.is_some()
            && readback.amplitude_vpp.is_some()
            && readback.offset_v.is_some()
            && readback.phase_deg.is_some();
        Self {
            function,
            frequency_hz,
            amplitude_vpp,
            offset_v,
            phase_deg,
            output_on: readback.output_on,
            sync_on: readback.sync_on,
            source: if readback_present {
                WaveformSource::ScpiReadback
            } else {
                WaveformSource::SavedPreset
            },
            readback_present,
            readback_complete,
        }
    }

    pub fn phase_fraction(&self) -> f64 {
        self.phase_deg / 360.0
    }

    pub fn unit_at_progress(&self, progress_cycles: f64) -> f64 {
        normalized_waveform(self.function, progress_cycles + self.phase_fraction())
    }

    pub fn value_at_progress(&self, progress_cycles: f64) -> f64 {
        self.offset_v + 0.5 * self.amplitude_vpp * self.unit_at_progress(progress_cycles)
    }

    pub fn value_at_time_v(&self, time_s: f64) -> f64 {
        self.value_at_progress(time_s * self.frequency_hz)
    }
}

pub fn normalized_waveform(function: WaveformFunction, cycle_fraction: f64) -> f64 {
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
        WaveformFunction::Noise => {
            let index = (fraction * 64.0).floor() as u64;
            let mixed = index
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let normalized = ((mixed >> 11) as f64) / ((1_u64 << 53) as f64);
            normalized * 2.0 - 1.0
        }
        WaveformFunction::Dc => 0.0,
    }
}

pub fn plot_window_seconds(waveform: &AppliedWaveform, scope: &ScopeReadback) -> f64 {
    if let Some(timebase) = scope.timebase_s_per_div
        && timebase.is_finite()
        && timebase > 0.0
    {
        return (timebase * 10.0).clamp(MIN_PREVIEW_WINDOW_S, MAX_PREVIEW_WINDOW_S);
    }
    if waveform.frequency_hz.is_finite() && waveform.frequency_hz > 0.0 {
        (2.0 / waveform.frequency_hz).clamp(MIN_PREVIEW_WINDOW_S, MAX_PREVIEW_WINDOW_S)
    } else {
        DEFAULT_PREVIEW_WINDOW_S
    }
}
