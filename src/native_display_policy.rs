use std::time::{Duration, Instant};

use capture_protocol_core::configuration::VisualizationSettings;
use capture_protocol_core::wire;
use native_stream_types::NativeBatch;

use native_acquisition::{
    AppliedDisplay, AutomaticDisplayController as CoreAutomaticDisplayController, DisplayPolicyError,
    MonoTime,
};

pub use native_acquisition::{
    AdjustmentReason, AppliedWindow, AutomaticDisplayState, DisplayObjective, DisplayPolicy,
    DisplayProvenance, DisplayReason, DisplayWindowBounds, ManualDisplay, PolicyProvenance,
    display_cadence_for,
};

pub struct AutomaticDisplayController {
    core: CoreAutomaticDisplayController,
    origin: Instant,
}

impl AutomaticDisplayController {
    pub fn new(settings: VisualizationSettings) -> Result<Self, String> {
        Self::try_new(settings).map_err(String::from)
    }

    pub fn try_new(settings: VisualizationSettings) -> Result<Self, DisplayPolicyError> {
        let core = CoreAutomaticDisplayController::try_new(settings)?;
        Ok(Self {
            core,
            origin: Instant::now(),
        })
    }

    pub fn applied(&self) -> AppliedDisplay {
        self.core.applied()
    }

    fn monotonic_at(&self, now: Instant) -> MonoTime {
        let nanos = now
            .checked_duration_since(self.origin)
            .map(|duration| u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX))
            .unwrap_or(0);
        MonoTime::from_nanoseconds(nanos)
    }

    pub fn observe(&mut self, batch: &NativeBatch, now: Instant) -> Option<AppliedDisplay> {
        let now = self.monotonic_at(now);
        self.core.observe(batch, now)
    }
}

#[cfg(test)]
#[path = "native_display_policy_tests.rs"]
mod tests;
