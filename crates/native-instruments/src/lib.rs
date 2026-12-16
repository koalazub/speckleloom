mod bench;
#[cfg(feature = "bench-probe")]
pub mod bench_probe;
mod discovery;
mod instrument;
mod preset;
mod scope;
mod scpi;
mod transport;
mod wavegen;

#[cfg(test)]
mod tests;

pub use crate::bench::recording_gate::{
    recording_display_gate, recording_display_gate_for_generation, recording_setup_gate,
};
pub use crate::bench::service::BenchInstruments;
pub use crate::bench::status::{BenchInstrumentTargets, BenchInstrumentsUpdate, LvdtReading};
pub use crate::instrument::{
    CapturedDisplaySettings, InstrumentDisplayState, InstrumentKind, InstrumentSetupState,
    now_unix_ms,
};
pub use crate::preset::BenchPreset;
pub use crate::scope::{
    MAX_SCOPE_CH4_SCALE_V_PER_DIV, MAX_SCOPE_TIMEBASE_S_PER_DIV, MIN_SCOPE_CH4_SCALE_V_PER_DIV,
    MIN_SCOPE_TIMEBASE_S_PER_DIV, ScopeChannel, ScopePreset,
};
pub use crate::scpi::attributes::{
    AttributeDefinition, AttributeId, AttributeValueKind, InstrumentSnapshot, InstrumentValue,
    ScopeAttribute, WavegenAttribute, format_attribute_value, registry_for,
};
pub use crate::scpi::error::{DiscoveryFailure, DiscoverySource, InstrumentError};
pub use crate::scpi::format::format_scpi_number;
pub use crate::scpi::link::InstrumentLink;
pub use crate::wavegen::{
    DEFAULT_WAVEGEN_AMPLITUDE_VPP, DEFAULT_WAVEGEN_FREQUENCY_HZ, MAX_WAVEGEN_DC_OFFSET_V,
    MAX_WAVEGEN_FREQUENCY_HZ, MAX_WAVEGEN_VPP_INTO_50OHM, MIN_WAVEGEN_FREQUENCY_HZ,
    MIN_WAVEGEN_VPP_INTO_50OHM, WaveformFunction, WavegenPreset,
};
