use crate::scope::ScopePreset;
use crate::scpi::format::float_near;
use crate::wavegen::WavegenPreset;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BenchPreset {
    pub wavegen: WavegenPreset,
    pub scope: ScopePreset,
}

impl BenchPreset {
    pub fn validate(&self) -> Result<(), String> {
        self.wavegen.validate()?;
        self.scope.validate()?;
        Ok(())
    }

    pub fn approx_eq(&self, other: &Self) -> bool {
        self.wavegen.waveform == other.wavegen.waveform
            && self.wavegen.sync == other.wavegen.sync
            && float_near(self.wavegen.frequency_hz, other.wavegen.frequency_hz, 1e-9)
            && float_near(
                self.wavegen.amplitude_vpp,
                other.wavegen.amplitude_vpp,
                1e-9,
            )
            && float_near(self.wavegen.offset_v, other.wavegen.offset_v, 1e-9)
            && float_near(self.wavegen.phase_deg, other.wavegen.phase_deg, 1e-9)
            && float_near(
                self.scope.ch4_scale_v_per_div,
                other.scope.ch4_scale_v_per_div,
                1e-9,
            )
            && float_near(
                self.scope.timebase_scale_s_per_div,
                other.scope.timebase_scale_s_per_div,
                1e-9,
            )
    }
}

pub(crate) fn wavegen_preset_approx_eq(left: &WavegenPreset, right: &WavegenPreset) -> bool {
    left.waveform == right.waveform
        && left.sync == right.sync
        && float_near(left.frequency_hz, right.frequency_hz, 1e-9)
        && float_near(left.amplitude_vpp, right.amplitude_vpp, 1e-9)
        && float_near(left.offset_v, right.offset_v, 1e-9)
        && float_near(left.phase_deg, right.phase_deg, 1e-9)
}

pub(crate) fn scope_preset_approx_eq(left: &ScopePreset, right: &ScopePreset) -> bool {
    float_near(left.ch4_scale_v_per_div, right.ch4_scale_v_per_div, 1e-9)
        && float_near(
            left.timebase_scale_s_per_div,
            right.timebase_scale_s_per_div,
            1e-9,
        )
}
