use native_instruments::{BenchInstrumentTargets, BenchPreset};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BenchRequirements {
    pub(crate) targets: BenchInstrumentTargets,
    pub(crate) preset: BenchPreset,
    pub(crate) darken_displays: bool,
}

impl BenchRequirements {
    pub(crate) const fn new(
        targets: BenchInstrumentTargets,
        preset: BenchPreset,
        darken_displays: bool,
    ) -> Self {
        Self {
            targets,
            preset,
            darken_displays,
        }
    }

    pub(crate) fn active(self) -> bool {
        app_service_core::HardwareRequirements::new(
            false,
            false,
            self.darken_displays,
            true,
            self.targets.includes_wavegen(),
            self.targets.includes_scope(),
        )
        .recording_preparation_enabled()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct HardwareRequirements {
    pub(crate) auto_connect_camera: bool,
    pub(crate) calibrate_hot_pixels: bool,
    pub(crate) bench: BenchRequirements,
}

impl HardwareRequirements {
    pub(crate) const fn new(
        auto_connect_camera: bool,
        calibrate_hot_pixels: bool,
        bench: BenchRequirements,
    ) -> Self {
        Self {
            auto_connect_camera,
            calibrate_hot_pixels,
            bench,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bench_requirements_activity_includes_display_darkening_and_optional_sections() {
        let preset = BenchPreset::default();
        assert!(
            !BenchRequirements::new(BenchInstrumentTargets::None, preset, false).active(),
            "disabled requirements are inactive"
        );
        assert!(
            BenchRequirements::new(BenchInstrumentTargets::None, preset, true).active(),
            "display darkening alone is an active bench requirement"
        );
        assert!(
            BenchRequirements::new(BenchInstrumentTargets::WavegenOnly, preset, false).active(),
            "wavegen alone is an active bench requirement"
        );
    }
}
