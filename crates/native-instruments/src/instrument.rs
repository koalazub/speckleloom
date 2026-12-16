use std::time::{SystemTime, UNIX_EPOCH};

use crate::scpi::attributes::{
    AttributeId, InstrumentSnapshot, InstrumentValue, ScopeAttribute, WavegenAttribute,
};

pub const KEYSIGHT_USB_VID: u16 = 0x0957;
pub const WAVEFORM_GENERATOR_MODEL: &str = "33521A";
pub const WAVEFORM_GENERATOR_SERIAL: &str = "MY50002254";
pub const OSCILLOSCOPE_MODEL: &str = "DSO-X 2024A";
pub const OSCILLOSCOPE_SERIAL: &str = "MY51290250";

pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstrumentKind {
    WaveformGenerator,
    Oscilloscope,
}

impl InstrumentKind {
    pub fn model(self) -> &'static str {
        match self {
            InstrumentKind::WaveformGenerator => WAVEFORM_GENERATOR_MODEL,
            InstrumentKind::Oscilloscope => OSCILLOSCOPE_MODEL,
        }
    }

    pub fn serial(self) -> &'static str {
        match self {
            InstrumentKind::WaveformGenerator => WAVEFORM_GENERATOR_SERIAL,
            InstrumentKind::Oscilloscope => OSCILLOSCOPE_SERIAL,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            InstrumentKind::WaveformGenerator => "waveform generator",
            InstrumentKind::Oscilloscope => "oscilloscope",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            InstrumentKind::WaveformGenerator => "Waveform generator",
            InstrumentKind::Oscilloscope => "Oscilloscope",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum InstrumentDisplayState {
    #[default]
    Unknown,
    Unreachable,
    Failed {
        message: String,
    },
    DarkConfirmed,
    BlankedConfirmed,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum InstrumentSetupState {
    #[default]
    Idle,
    Staged {
        applied_unix_ms: u64,
    },
    Armed {
        applied_unix_ms: u64,
    },
    Unreachable,
    Failed {
        message: String,
        technical_detail: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct CapturedDisplaySettings {
    pub wavegen_display_on: Option<bool>,
    pub scope_waveform_intensity: Option<u64>,
    pub scope_labels_on: Option<bool>,
    pub scope_ch4_display_on: Option<bool>,
}

impl CapturedDisplaySettings {
    pub fn any(self) -> bool {
        self.wavegen_display_on.is_some()
            || self.scope_waveform_intensity.is_some()
            || self.scope_labels_on.is_some()
            || self.scope_ch4_display_on.is_some()
    }

    pub(crate) fn combined(wavegen: Self, scope: Self) -> Self {
        Self {
            wavegen_display_on: wavegen.wavegen_display_on,
            scope_waveform_intensity: scope.scope_waveform_intensity,
            scope_labels_on: scope.scope_labels_on,
            scope_ch4_display_on: scope.scope_ch4_display_on,
        }
    }

    pub(crate) fn seed_missing(&mut self, seeded: Self) {
        if self.wavegen_display_on.is_none() {
            self.wavegen_display_on = seeded.wavegen_display_on;
        }
        if self.scope_waveform_intensity.is_none() {
            self.scope_waveform_intensity = seeded.scope_waveform_intensity;
        }
        if self.scope_labels_on.is_none() {
            self.scope_labels_on = seeded.scope_labels_on;
        }
        if self.scope_ch4_display_on.is_none() {
            self.scope_ch4_display_on = seeded.scope_ch4_display_on;
        }
    }

    pub(crate) fn capture_wavegen_display(&mut self, before: &InstrumentSnapshot) {
        if self.wavegen_display_on.is_none()
            && let Some(InstrumentValue::Bool(display_on)) =
                before.get(&AttributeId::WaveformGenerator(WavegenAttribute::DisplayOn))
        {
            self.wavegen_display_on = Some(*display_on);
        }
    }

    pub(crate) fn capture_scope_display_values(&mut self, before: &InstrumentSnapshot) {
        if self.scope_waveform_intensity.is_none()
            && let Some(InstrumentValue::U64(intensity)) = before.get(&AttributeId::Oscilloscope(
                ScopeAttribute::WaveformIntensity,
            ))
        {
            self.scope_waveform_intensity = Some(*intensity);
        }
        if self.scope_labels_on.is_none()
            && let Some(InstrumentValue::Bool(labels_on)) =
                before.get(&AttributeId::Oscilloscope(ScopeAttribute::LabelsOn))
        {
            self.scope_labels_on = Some(*labels_on);
        }
        if self.scope_ch4_display_on.is_none()
            && let Some(InstrumentValue::Bool(ch4_display_on)) =
                before.get(&AttributeId::Oscilloscope(ScopeAttribute::Ch4DisplayOn))
        {
            self.scope_ch4_display_on = Some(*ch4_display_on);
        }
    }
}
