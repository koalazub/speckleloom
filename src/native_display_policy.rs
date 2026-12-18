use std::time::{Duration, Instant};

use capture_protocol_core::configuration::VisualizationSettings;
use native_stream_types::NativeBatch;

use native_acquisition::{
    AutomaticDisplayController as CoreAutomaticDisplayController, DisplayPolicyError, MonoTime,
};

pub(super) use native_acquisition::AppliedDisplay;

fn monotonic_nanoseconds(duration: Duration) -> Option<u64> {
    match u64::try_from(duration.as_nanos()) {
        Ok(nanoseconds) => Some(nanoseconds),
        Err(_overflow) => None,
    }
}

pub struct AutomaticDisplayController {
    core: CoreAutomaticDisplayController,
    origin: Option<Instant>,
}

impl AutomaticDisplayController {
    pub fn new(settings: VisualizationSettings) -> Result<Self, DisplayPolicyError> {
        Self::try_new(settings)
    }

    pub fn try_new(settings: VisualizationSettings) -> Result<Self, DisplayPolicyError> {
        let core = CoreAutomaticDisplayController::try_new(settings)?;
        Ok(Self { core, origin: None })
    }

    pub fn applied(&self) -> AppliedDisplay {
        self.core.applied()
    }

    fn monotonic_at(&mut self, now: Instant) -> Option<MonoTime> {
        let origin = *self.origin.get_or_insert(now);
        let elapsed = now.checked_duration_since(origin)?;
        let nanos = monotonic_nanoseconds(elapsed)?;
        Some(MonoTime::from_nanoseconds(nanos))
    }

    pub fn observe(&mut self, batch: &NativeBatch, now: Instant) -> Option<AppliedDisplay> {
        let now = self.monotonic_at(now)?;
        self.core.observe(batch, now)
    }
}

#[cfg(test)]
#[path = "native_display_policy_tests.rs"]
mod tests;
