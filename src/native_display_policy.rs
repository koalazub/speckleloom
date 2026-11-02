use crate::{configuration::VisualizationSettings, wire};
use native_stream_types::{MAX_NATIVE_BATCH_EVENTS, NativeBatch};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const HISTORY_LIMIT: usize = 9;
const UPDATE_LIMIT: usize = 4;
const UPDATE_SPAN_US: u64 = 100_000;
const UPDATE_SPAN: Duration = Duration::from_micros(UPDATE_SPAN_US);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolicyProvenance {
    ApplicationPolicy,
    EventBatchSensorClock,
    ManualRequest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayObjective {
    TargetEventsPerWindow(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayWindowBounds {
    pub minimum_ms: u32,
    pub maximum_ms: u32,
    pub step_ms: u32,
    pub provenance: PolicyProvenance,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayPolicy {
    pub bounds: DisplayWindowBounds,
    pub objective: DisplayObjective,
}

impl DisplayPolicy {
    pub fn for_preset(preset: wire::DisplayPreset) -> Result<Self, String> {
        let (minimum_ms, maximum_ms, step_ms, target_events) = match preset {
            wire::DisplayPreset::Balanced => (5, 500, 5, 5_000),
            wire::DisplayPreset::Detail => (5, 250, 5, 2_500),
            wire::DisplayPreset::Context => (10, 1_000, 10, 7_500),
            _ => return Err("unknown native display preset".into()),
        };
        Ok(Self {
            bounds: DisplayWindowBounds {
                minimum_ms,
                maximum_ms,
                step_ms,
                provenance: PolicyProvenance::ApplicationPolicy,
            },
            objective: DisplayObjective::TargetEventsPerWindow(target_events),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayReason {
    Manual,
    AwaitingStatistics,
    TargetEventCount,
    MinimumWindow,
    MaximumWindow,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AppliedDisplay {
    pub accumulation_ms: u32,
    pub reason: DisplayReason,
    pub provenance: PolicyProvenance,
    pub observed_batches: usize,
    pub median_events_per_us: Option<f64>,
}

impl AppliedDisplay {
    pub fn diagnostic_args(
        self,
        settings: &VisualizationSettings,
    ) -> wire::DisplayAdjustmentDiagnosticsArgs {
        wire::DisplayAdjustmentDiagnosticsArgs {
            applied_accumulation_ms: self.accumulation_ms,
            mode: settings.display_mode,
            preset: settings.display_preset,
            reason: match self.reason {
                DisplayReason::Manual => wire::DisplayAdjustmentReason::Manual,
                DisplayReason::AwaitingStatistics => {
                    wire::DisplayAdjustmentReason::AwaitingStatistics
                }
                DisplayReason::TargetEventCount => wire::DisplayAdjustmentReason::TargetEventCount,
                DisplayReason::MinimumWindow => wire::DisplayAdjustmentReason::MinimumWindow,
                DisplayReason::MaximumWindow => wire::DisplayAdjustmentReason::MaximumWindow,
            },
            provenance: match self.provenance {
                PolicyProvenance::ApplicationPolicy => {
                    wire::DisplayAdjustmentProvenance::ApplicationPolicy
                }
                PolicyProvenance::EventBatchSensorClock => {
                    wire::DisplayAdjustmentProvenance::EventBatchSensorClock
                }
                PolicyProvenance::ManualRequest => wire::DisplayAdjustmentProvenance::ManualRequest,
            },
            observed_batches: u32::try_from(self.observed_batches).ok(),
            median_events_per_us: self.median_events_per_us,
        }
    }
}

pub struct AutomaticDisplayController {
    settings: VisualizationSettings,
    policy: DisplayPolicy,
    rates: VecDeque<f64>,
    sensor_updates: VecDeque<u64>,
    host_updates: VecDeque<Instant>,
    last_sensor_time_us: Option<u64>,
    applied: AppliedDisplay,
}

impl AutomaticDisplayController {
    pub fn new(settings: VisualizationSettings) -> Result<Self, String> {
        crate::native_configuration::validate_visualization_settings(&settings)?;
        let policy = DisplayPolicy::for_preset(settings.display_preset)?;
        let automatic = settings.display_mode == wire::DisplayMode::Automatic;
        Ok(Self {
            applied: AppliedDisplay {
                accumulation_ms: settings.accumulation_ms,
                reason: if automatic {
                    DisplayReason::AwaitingStatistics
                } else {
                    DisplayReason::Manual
                },
                provenance: if automatic {
                    PolicyProvenance::ApplicationPolicy
                } else {
                    PolicyProvenance::ManualRequest
                },
                observed_batches: 0,
                median_events_per_us: None,
            },
            settings,
            policy,
            rates: VecDeque::with_capacity(HISTORY_LIMIT),
            sensor_updates: VecDeque::with_capacity(UPDATE_LIMIT),
            host_updates: VecDeque::with_capacity(UPDATE_LIMIT),
            last_sensor_time_us: None,
        })
    }

    pub fn applied(&self) -> AppliedDisplay {
        self.applied
    }

    pub fn observe(&mut self, batch: &NativeBatch, now: Instant) -> Option<AppliedDisplay> {
        if self.settings.display_mode != wire::DisplayMode::Automatic {
            return None;
        }
        if self
            .last_sensor_time_us
            .is_some_and(|last| batch.sensor_clock_us < last)
        {
            self.rates.clear();
            self.sensor_updates.clear();
        }
        self.last_sensor_time_us = Some(batch.sensor_clock_us);
        if !(2..=MAX_NATIVE_BATCH_EVENTS).contains(&batch.events.len()) {
            return None;
        }
        let first = batch.events.first()?.t_us;
        let last = batch.events.last()?.t_us;
        let span_us = last.checked_sub(first)?;
        if span_us == 0 || last > batch.sensor_clock_us {
            return None;
        }
        if self.rates.len() == HISTORY_LIMIT {
            self.rates.pop_front();
        }
        self.rates
            .push_back(batch.events.len() as f64 / span_us as f64);
        let mut sorted = [0.0_f64; HISTORY_LIMIT];
        for (target, rate) in sorted.iter_mut().zip(&self.rates) {
            *target = *rate;
        }
        let sorted = &mut sorted[..self.rates.len()];
        sorted.sort_unstable_by(f64::total_cmp);
        let middle = sorted.len() / 2;
        let rate = if sorted.len().is_multiple_of(2) {
            (sorted[middle - 1] + sorted[middle]) / 2.0
        } else {
            sorted[middle]
        };
        let DisplayObjective::TargetEventsPerWindow(target_events) = self.policy.objective;
        let bounds = self.policy.bounds;
        let raw_ms = f64::from(target_events) / rate / 1_000.0;
        let bounded_ms = raw_ms.clamp(f64::from(bounds.minimum_ms), f64::from(bounds.maximum_ms));
        let steps = ((bounded_ms - f64::from(bounds.minimum_ms)) / f64::from(bounds.step_ms))
            .round_ties_even() as u32;
        let accumulation_ms = (bounds.minimum_ms + steps * bounds.step_ms)
            .clamp(bounds.minimum_ms, bounds.maximum_ms);
        let current_ms = self.applied.accumulation_ms;
        let deadband_us =
            (u64::from(bounds.step_ms) * 1_000).max(u64::from(current_ms) * 1_000 / 5);
        if (bounds.minimum_ms..=bounds.maximum_ms).contains(&current_ms)
            && u64::from(accumulation_ms.abs_diff(current_ms)) * 1_000 < deadband_us
        {
            return None;
        }
        while self.sensor_updates.front().is_some_and(|previous| {
            batch.sensor_clock_us.saturating_sub(*previous) >= UPDATE_SPAN_US
        }) {
            self.sensor_updates.pop_front();
        }
        while self.host_updates.front().is_some_and(|previous| {
            now.checked_duration_since(*previous)
                .is_some_and(|elapsed| elapsed >= UPDATE_SPAN)
        }) {
            self.host_updates.pop_front();
        }
        if self.sensor_updates.len() == UPDATE_LIMIT || self.host_updates.len() == UPDATE_LIMIT {
            return None;
        }
        self.sensor_updates.push_back(batch.sensor_clock_us);
        self.host_updates.push_back(now);
        self.applied = AppliedDisplay {
            accumulation_ms,
            reason: if raw_ms <= f64::from(bounds.minimum_ms) {
                DisplayReason::MinimumWindow
            } else if raw_ms >= f64::from(bounds.maximum_ms) {
                DisplayReason::MaximumWindow
            } else {
                DisplayReason::TargetEventCount
            },
            provenance: PolicyProvenance::EventBatchSensorClock,
            observed_batches: self.rates.len(),
            median_events_per_us: Some(rate),
        };
        Some(self.applied)
    }
}

#[cfg(test)]
#[path = "native_display_policy_tests.rs"]
mod tests;
