use crate::instrument::{CapturedDisplaySettings, InstrumentDisplayState, InstrumentSetupState};
use crate::preset::BenchPreset;
use crate::scope::ScopeChannel;
use crate::scpi::attributes::InstrumentSnapshot;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BenchInstrumentTargets {
    #[default]
    None,
    WavegenOnly,
    ScopeOnly,
    Both,
}

impl BenchInstrumentTargets {
    pub fn from_sections(wavegen: bool, scope: bool) -> Self {
        match (wavegen, scope) {
            (false, false) => Self::None,
            (true, false) => Self::WavegenOnly,
            (false, true) => Self::ScopeOnly,
            (true, true) => Self::Both,
        }
    }

    pub fn includes_wavegen(self) -> bool {
        matches!(self, Self::WavegenOnly | Self::Both)
    }

    pub fn includes_scope(self) -> bool {
        matches!(self, Self::ScopeOnly | Self::Both)
    }

    pub fn is_empty(self) -> bool {
        matches!(self, Self::None)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BenchInstrumentCommand {
    SetDisplaysOff {
        generation: u64,
    },
    SetDisplaysOn {
        generation: u64,
    },
    QueryState,
    MeasureLvdt {
        channel: ScopeChannel,
    },
    SeedCaptures(CapturedDisplaySettings),
    StageSetup {
        generation: u64,
        targets: BenchInstrumentTargets,
        preset: BenchPreset,
    },
    ArmForRecording {
        generation: u64,
        targets: BenchInstrumentTargets,
        preset: BenchPreset,
    },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum LvdtReading {
    #[default]
    Unknown,
    Measured {
        mean_voltage_v: f64,
        peak_to_peak_voltage_v: Option<f64>,
        measured_unix_ms: u64,
    },
    Failed {
        message: String,
        measured_unix_ms: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct BenchInstrumentsUpdate {
    pub wavegen_display: InstrumentDisplayState,
    pub scope_display: InstrumentDisplayState,
    pub display_generation: u64,
    pub wavegen_setup: InstrumentSetupState,
    pub scope_setup: InstrumentSetupState,
    pub setup_generation: u64,
    pub applied_targets: BenchInstrumentTargets,
    pub applied_preset: Option<BenchPreset>,
    pub wavegen_snapshot: Option<InstrumentSnapshot>,
    pub scope_snapshot: Option<InstrumentSnapshot>,
    pub lvdt: LvdtReading,
    pub lvdt_channel: ScopeChannel,
    pub updated_unix_ms: u64,
    pub captured: CapturedDisplaySettings,
}
