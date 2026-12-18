use native_instruments::{
    BenchPreset, MAX_SCOPE_CH4_SCALE_V_PER_DIV, MAX_SCOPE_TIMEBASE_S_PER_DIV,
    MAX_WAVEGEN_DC_OFFSET_V, MAX_WAVEGEN_FREQUENCY_HZ, MAX_WAVEGEN_VPP_INTO_50OHM,
    MIN_SCOPE_CH4_SCALE_V_PER_DIV, MIN_SCOPE_TIMEBASE_S_PER_DIV, MIN_WAVEGEN_FREQUENCY_HZ,
    MIN_WAVEGEN_VPP_INTO_50OHM, WaveformFunction,
};

use super::model::SettingsCommand;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BenchToggle {
    AutoSetupBench,
    AutoConnectCamera,
    AutoCalibrateHotPixels,
    AutoSetupWavegen,
    AutoSetupScope,
    DarkenBenchDisplays,
}

impl BenchToggle {
    pub fn command(self, enabled: bool) -> SettingsCommand {
        SettingsCommand::SetBenchToggle(self, enabled)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BenchNumericField {
    FrequencyHz,
    AmplitudeVpp,
    OffsetV,
    PhaseDeg,
    Ch4ScaleVPerDiv,
    TimebaseScaleSPerDiv,
}

impl BenchNumericField {
    pub const COUNT: usize = 6;
    pub const ALL: [Self; Self::COUNT] = [
        Self::FrequencyHz,
        Self::AmplitudeVpp,
        Self::OffsetV,
        Self::PhaseDeg,
        Self::Ch4ScaleVPerDiv,
        Self::TimebaseScaleSPerDiv,
    ];

    pub fn index(self) -> usize {
        match self {
            Self::FrequencyHz => 0,
            Self::AmplitudeVpp => 1,
            Self::OffsetV => 2,
            Self::PhaseDeg => 3,
            Self::Ch4ScaleVPerDiv => 4,
            Self::TimebaseScaleSPerDiv => 5,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::FrequencyHz => "bench-wavegen-frequency-input",
            Self::AmplitudeVpp => "bench-wavegen-amplitude-input",
            Self::OffsetV => "bench-wavegen-offset-input",
            Self::PhaseDeg => "bench-wavegen-phase-input",
            Self::Ch4ScaleVPerDiv => "bench-scope-ch4-scale-input",
            Self::TimebaseScaleSPerDiv => "bench-scope-timebase-input",
        }
    }

    pub fn input_label(self) -> &'static str {
        match self {
            Self::FrequencyHz => "Wavegen frequency Hz",
            Self::AmplitudeVpp => "Wavegen amplitude Vpp",
            Self::OffsetV => "Wavegen offset V",
            Self::PhaseDeg => "Wavegen phase deg",
            Self::Ch4ScaleVPerDiv => "Oscilloscope CH4 scale V/div",
            Self::TimebaseScaleSPerDiv => "Oscilloscope timebase s/div",
        }
    }

    pub fn row_label(self) -> &'static str {
        match self {
            Self::FrequencyHz => "Wavegen frequency (Hz)",
            Self::AmplitudeVpp => "Wavegen amplitude (Vpp)",
            Self::OffsetV => "Wavegen offset (V)",
            Self::PhaseDeg => "Wavegen phase (deg)",
            Self::Ch4ScaleVPerDiv => "Oscilloscope CH4 scale (V/div)",
            Self::TimebaseScaleSPerDiv => "Oscilloscope timebase (s/div)",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::FrequencyHz => "∿",
            Self::AmplitudeVpp => "↕",
            Self::OffsetV => "±",
            Self::PhaseDeg => "∠",
            Self::Ch4ScaleVPerDiv => "▥",
            Self::TimebaseScaleSPerDiv => "◷",
        }
    }

    pub fn detail(self, waveform: WaveformFunction) -> String {
        match self {
            Self::FrequencyHz => {
                if self.is_read_only(waveform) {
                    "Unused in DC mode".to_owned()
                } else {
                    "Hz (default 0.5)".to_owned()
                }
            }
            Self::AmplitudeVpp => {
                if self.is_read_only(waveform) {
                    "Unused in DC mode".to_owned()
                } else {
                    "0.001–10 Vpp into 50 Ω (default 0.36)".to_owned()
                }
            }
            Self::OffsetV => "±5 V into 50 Ω (default 0.18)".to_owned(),
            Self::PhaseDeg => {
                if self.is_read_only(waveform) {
                    "Unused in this mode".to_owned()
                } else {
                    "-360° to 360° (default 0)".to_owned()
                }
            }
            Self::Ch4ScaleVPerDiv => "V/div (default 0.2)".to_owned(),
            Self::TimebaseScaleSPerDiv => "s/div (default 0.5)".to_owned(),
        }
    }

    pub fn is_read_only(self, waveform: WaveformFunction) -> bool {
        match self {
            Self::FrequencyHz | Self::AmplitudeVpp => !waveform.uses_frequency_and_amplitude(),
            Self::PhaseDeg => !waveform.supports_phase(),
            Self::OffsetV | Self::Ch4ScaleVPerDiv | Self::TimebaseScaleSPerDiv => false,
        }
    }

    pub fn value_from(self, preset: &BenchPreset) -> f64 {
        match self {
            Self::FrequencyHz => preset.wavegen.frequency_hz,
            Self::AmplitudeVpp => preset.wavegen.amplitude_vpp,
            Self::OffsetV => preset.wavegen.offset_v,
            Self::PhaseDeg => preset.wavegen.phase_deg,
            Self::Ch4ScaleVPerDiv => preset.scope.ch4_scale_v_per_div,
            Self::TimebaseScaleSPerDiv => preset.scope.timebase_scale_s_per_div,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BenchPresetNotice {
    None,
    Info(String),
    Error(String),
}

impl BenchPresetNotice {
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::None => None,
            Self::Info(message) | Self::Error(message) => Some(message),
        }
    }

    pub fn is_error(&self) -> bool {
        matches!(self, Self::Error(_))
    }
}

pub fn parse_bench_input_f64(field: BenchNumericField, raw: &str) -> Result<f64, String> {
    let trimmed = raw.trim();
    let parsed = match trimmed.parse::<f64>() {
        Ok(value) => value,
        Err(error) => {
            return Err(format!(
                "{} must be a finite number: {error}",
                field.input_label()
            ));
        }
    };
    if !parsed.is_finite() {
        return Err(format!("{} must be a finite number.", field.input_label()));
    }
    Ok(parsed)
}

pub fn invalid_bench_fields(preset: &BenchPreset) -> Vec<BenchNumericField> {
    let mut fields = Vec::new();
    let wavegen = preset.wavegen;
    if !wavegen.phase_deg.is_finite() || !(-360.0..=360.0).contains(&wavegen.phase_deg) {
        fields.push(BenchNumericField::PhaseDeg);
    }
    if wavegen.waveform == WaveformFunction::Dc {
        if !wavegen.offset_v.is_finite() || wavegen.offset_v.abs() > MAX_WAVEGEN_DC_OFFSET_V + 1e-9
        {
            fields.push(BenchNumericField::OffsetV);
        }
    } else {
        if !wavegen.frequency_hz.is_finite()
            || wavegen.frequency_hz < MIN_WAVEGEN_FREQUENCY_HZ
            || wavegen.frequency_hz > MAX_WAVEGEN_FREQUENCY_HZ
        {
            fields.push(BenchNumericField::FrequencyHz);
        }
        if !wavegen.amplitude_vpp.is_finite() || wavegen.amplitude_vpp < MIN_WAVEGEN_VPP_INTO_50OHM
        {
            fields.push(BenchNumericField::AmplitudeVpp);
        }
        let limit = MAX_WAVEGEN_VPP_INTO_50OHM - 2.0 * wavegen.offset_v.abs();
        if !wavegen.offset_v.is_finite() || wavegen.amplitude_vpp > limit + 1e-9 {
            if !fields.contains(&BenchNumericField::AmplitudeVpp) {
                fields.push(BenchNumericField::AmplitudeVpp);
            }
            fields.push(BenchNumericField::OffsetV);
        }
    }
    if !preset.scope.ch4_scale_v_per_div.is_finite()
        || preset.scope.ch4_scale_v_per_div < MIN_SCOPE_CH4_SCALE_V_PER_DIV
        || preset.scope.ch4_scale_v_per_div > MAX_SCOPE_CH4_SCALE_V_PER_DIV
    {
        fields.push(BenchNumericField::Ch4ScaleVPerDiv);
    }
    if !preset.scope.timebase_scale_s_per_div.is_finite()
        || preset.scope.timebase_scale_s_per_div < MIN_SCOPE_TIMEBASE_S_PER_DIV
        || preset.scope.timebase_scale_s_per_div > MAX_SCOPE_TIMEBASE_S_PER_DIV
    {
        fields.push(BenchNumericField::TimebaseScaleSPerDiv);
    }
    fields
}

pub const WAVEFORM_FUNCTION_CHOICES: [(WaveformFunction, &str); 6] = [
    (WaveformFunction::Sine, "bench-wavegen-fn-sine"),
    (WaveformFunction::Square, "bench-wavegen-fn-square"),
    (WaveformFunction::Ramp, "bench-wavegen-fn-ramp"),
    (WaveformFunction::Pulse, "bench-wavegen-fn-pulse"),
    (WaveformFunction::Noise, "bench-wavegen-fn-noise"),
    (WaveformFunction::Dc, "bench-wavegen-fn-dc"),
];

pub fn waveform_function_description(waveform: WaveformFunction) -> &'static str {
    match waveform {
        WaveformFunction::Sine => "Smooth periodic waveform.",
        WaveformFunction::Square => "Two-level rectangular waveform.",
        WaveformFunction::Ramp => "Linearly rising waveform.",
        WaveformFunction::Pulse => "Narrow pulse waveform.",
        WaveformFunction::Noise => "Gaussian random noise.",
        WaveformFunction::Dc => "Constant DC offset.",
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BenchNumericValues {
    pub(crate) frequency_hz: f64,
    pub(crate) amplitude_vpp: f64,
    pub(crate) offset_v: f64,
    pub(crate) phase_deg: f64,
    pub(crate) ch4_scale_v_per_div: f64,
    pub(crate) timebase_scale_s_per_div: f64,
}

impl BenchNumericValues {
    pub(crate) fn from_preset(preset: &BenchPreset) -> Self {
        Self {
            frequency_hz: preset.wavegen.frequency_hz,
            amplitude_vpp: preset.wavegen.amplitude_vpp,
            offset_v: preset.wavegen.offset_v,
            phase_deg: preset.wavegen.phase_deg,
            ch4_scale_v_per_div: preset.scope.ch4_scale_v_per_div,
            timebase_scale_s_per_div: preset.scope.timebase_scale_s_per_div,
        }
    }

    pub(crate) fn set(&mut self, field: BenchNumericField, value: f64) {
        match field {
            BenchNumericField::FrequencyHz => self.frequency_hz = value,
            BenchNumericField::AmplitudeVpp => self.amplitude_vpp = value,
            BenchNumericField::OffsetV => self.offset_v = value,
            BenchNumericField::PhaseDeg => self.phase_deg = value,
            BenchNumericField::Ch4ScaleVPerDiv => self.ch4_scale_v_per_div = value,
            BenchNumericField::TimebaseScaleSPerDiv => self.timebase_scale_s_per_div = value,
        }
    }
}
