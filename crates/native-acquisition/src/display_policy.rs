use std::collections::VecDeque;
use std::fmt;
use std::ops::Deref;

use capture_protocol_core::configuration::VisualizationSettings;
use capture_protocol_core::wire;

use crate::config::{ConfigurationError, validate_visualization_settings};
use crate::preview::DisplayCadenceCore;
use crate::time::MonoTime;

pub trait SensorBatch {
    fn event_count(&self) -> usize;
    fn first_event_time_us(&self) -> Option<u64>;
    fn last_event_time_us(&self) -> Option<u64>;
    fn sensor_clock_us(&self) -> u64;
}

impl SensorBatch for crate::ports::CapturedBatch {
    fn event_count(&self) -> usize {
        self.events.len()
    }

    fn first_event_time_us(&self) -> Option<u64> {
        self.events.first().map(|event| event.t_us)
    }

    fn last_event_time_us(&self) -> Option<u64> {
        self.events.last().map(|event| event.t_us)
    }

    fn sensor_clock_us(&self) -> u64 {
        self.sensor_clock_us
    }
}

impl SensorBatch for native_stream_types::NativeBatch {
    fn event_count(&self) -> usize {
        self.events.len()
    }

    fn first_event_time_us(&self) -> Option<u64> {
        self.events.first().map(|event| event.t_us)
    }

    fn last_event_time_us(&self) -> Option<u64> {
        self.events.last().map(|event| event.t_us)
    }

    fn sensor_clock_us(&self) -> u64 {
        self.sensor_clock_us
    }
}

const HISTORY_LIMIT: usize = 9;
const UPDATE_LIMIT: usize = 4;
const UPDATE_SPAN_US: u64 = 100_000;
const UPDATE_SPAN_NS: u64 = 100_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolicyProvenance {
    ApplicationPolicy,
    EventBatchSensorClock,
    ManualRequest,
}

pub type DisplayProvenance = PolicyProvenance;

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DisplayPolicyError {
    InvalidSettings(Box<ConfigurationError>),
    InvalidBounds,
    InvalidObjective,
    InvalidRate,
    AccumulationOverflow,
}

impl fmt::Display for DisplayPolicyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSettings(error) => {
                write!(formatter, "native display settings are invalid: {error}")
            }
            Self::InvalidBounds => formatter.write_str("native display window bounds are invalid"),
            Self::InvalidObjective => formatter.write_str("native display objective is invalid"),
            Self::InvalidRate => formatter.write_str("native display event rate is invalid"),
            Self::AccumulationOverflow => {
                formatter.write_str("native display accumulation window overflowed")
            }
        }
    }
}

impl std::error::Error for DisplayPolicyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidSettings(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

impl From<DisplayPolicyError> for String {
    fn from(error: DisplayPolicyError) -> Self {
        error.to_string()
    }
}

impl DisplayPolicy {
    pub fn for_preset(preset: wire::DisplayPreset) -> Result<Self, DisplayPolicyError> {
        Self::try_for_preset(preset)
    }

    pub fn try_for_preset(preset: wire::DisplayPreset) -> Result<Self, DisplayPolicyError> {
        let (minimum_ms, maximum_ms, step_ms, target_events) = match preset {
            wire::DisplayPreset::Balanced => (5, 500, 5, 5_000),
            wire::DisplayPreset::Detail => (5, 250, 5, 2_500),
            wire::DisplayPreset::Context => (10, 1_000, 10, 7_500),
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdjustmentReason {
    TargetEventCount,
    MinimumWindow,
    MaximumWindow,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AppliedWindow {
    pub accumulation_ms: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ManualDisplay {
    pub window: AppliedWindow,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AutomaticDisplayState {
    AwaitingStatistics,
    Adjusted {
        reason: AdjustmentReason,
        observed_batches: usize,
        median_events_per_us: f64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AutomaticDisplay {
    pub window: AppliedWindow,
    pub state: AutomaticDisplayState,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AppliedDisplay {
    Manual(ManualDisplay),
    Automatic(AutomaticDisplay),
}

impl AppliedDisplay {
    fn manual(accumulation_ms: u32) -> Self {
        Self::Manual(ManualDisplay {
            window: AppliedWindow { accumulation_ms },
        })
    }

    fn awaiting(accumulation_ms: u32) -> Self {
        Self::Automatic(AutomaticDisplay {
            window: AppliedWindow { accumulation_ms },
            state: AutomaticDisplayState::AwaitingStatistics,
        })
    }

    fn adjusted(
        accumulation_ms: u32,
        reason: AdjustmentReason,
        observed_batches: usize,
        median_events_per_us: f64,
    ) -> Self {
        Self::Automatic(AutomaticDisplay {
            window: AppliedWindow { accumulation_ms },
            state: AutomaticDisplayState::Adjusted {
                reason,
                observed_batches,
                median_events_per_us,
            },
        })
    }

    pub fn reason(self) -> DisplayReason {
        match self {
            Self::Manual(_) => DisplayReason::Manual,
            Self::Automatic(AutomaticDisplay {
                state: AutomaticDisplayState::AwaitingStatistics,
                ..
            }) => DisplayReason::AwaitingStatistics,
            Self::Automatic(AutomaticDisplay {
                state: AutomaticDisplayState::Adjusted { reason, .. },
                ..
            }) => match reason {
                AdjustmentReason::TargetEventCount => DisplayReason::TargetEventCount,
                AdjustmentReason::MinimumWindow => DisplayReason::MinimumWindow,
                AdjustmentReason::MaximumWindow => DisplayReason::MaximumWindow,
            },
        }
    }

    pub fn provenance(self) -> PolicyProvenance {
        match self {
            Self::Manual(_) => PolicyProvenance::ManualRequest,
            Self::Automatic(AutomaticDisplay {
                state: AutomaticDisplayState::AwaitingStatistics,
                ..
            }) => PolicyProvenance::ApplicationPolicy,
            Self::Automatic(AutomaticDisplay {
                state: AutomaticDisplayState::Adjusted { .. },
                ..
            }) => PolicyProvenance::EventBatchSensorClock,
        }
    }

    pub fn observed_batches(self) -> usize {
        match self {
            Self::Automatic(AutomaticDisplay {
                state:
                    AutomaticDisplayState::Adjusted {
                        observed_batches, ..
                    },
                ..
            }) => observed_batches,
            Self::Manual(_)
            | Self::Automatic(AutomaticDisplay {
                state: AutomaticDisplayState::AwaitingStatistics,
                ..
            }) => 0,
        }
    }

    pub fn median_events_per_us(self) -> Option<f64> {
        match self {
            Self::Automatic(AutomaticDisplay {
                state:
                    AutomaticDisplayState::Adjusted {
                        median_events_per_us,
                        ..
                    },
                ..
            }) => Some(median_events_per_us),
            Self::Manual(_)
            | Self::Automatic(AutomaticDisplay {
                state: AutomaticDisplayState::AwaitingStatistics,
                ..
            }) => None,
        }
    }

    pub fn diagnostic_report(
        self,
        settings: &VisualizationSettings,
    ) -> capture_protocol_core::DisplayAdjustmentReport {
        capture_protocol_core::DisplayAdjustmentReport {
            applied_accumulation_ms: self.accumulation_ms,
            mode: settings.display_mode,
            preset: settings.display_preset,
            reason: match self.reason() {
                DisplayReason::Manual => wire::DisplayAdjustmentReason::Manual,
                DisplayReason::AwaitingStatistics => {
                    wire::DisplayAdjustmentReason::AwaitingStatistics
                }
                DisplayReason::TargetEventCount => wire::DisplayAdjustmentReason::TargetEventCount,
                DisplayReason::MinimumWindow => wire::DisplayAdjustmentReason::MinimumWindow,
                DisplayReason::MaximumWindow => wire::DisplayAdjustmentReason::MaximumWindow,
            },
            provenance: match self.provenance() {
                PolicyProvenance::ApplicationPolicy => {
                    wire::DisplayAdjustmentProvenance::ApplicationPolicy
                }
                PolicyProvenance::EventBatchSensorClock => {
                    wire::DisplayAdjustmentProvenance::EventBatchSensorClock
                }
                PolicyProvenance::ManualRequest => wire::DisplayAdjustmentProvenance::ManualRequest,
            },
            observed_batches: observed_batches_option(self.observed_batches()),
            median_events_per_us: self.median_events_per_us(),
        }
    }
}

impl Deref for AppliedDisplay {
    type Target = AppliedWindow;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Manual(display) => &display.window,
            Self::Automatic(display) => &display.window,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DesiredWindow {
    accumulation_ms: u32,
    reason: AdjustmentReason,
}

fn observed_batches_option(observed_batches: usize) -> Option<u32> {
    let batches = match u32::try_from(observed_batches) {
        Ok(batches) => batches,
        Err(_) => return None,
    };
    Some(batches)
}

fn median_rate(rates: &mut [f64]) -> Option<f64> {
    if rates.is_empty() {
        return None;
    }
    rates.sort_unstable_by(f64::total_cmp);
    let middle = rates.len() / 2;
    let upper = *rates.get(middle)?;
    Some(if rates.len().is_multiple_of(2) {
        let lower = *rates.get(middle.checked_sub(1)?)?;
        (lower + upper) / 2.0
    } else {
        upper
    })
}

fn desired_accumulation(
    rate: f64,
    objective: DisplayObjective,
    bounds: DisplayWindowBounds,
) -> Result<DesiredWindow, DisplayPolicyError> {
    if !rate.is_finite() || rate <= 0.0 {
        return Err(DisplayPolicyError::InvalidRate);
    }
    if bounds.minimum_ms > bounds.maximum_ms || bounds.step_ms == 0 {
        return Err(DisplayPolicyError::InvalidBounds);
    }
    let target_events = match objective {
        DisplayObjective::TargetEventsPerWindow(target_events) if target_events > 0 => {
            target_events
        }
        DisplayObjective::TargetEventsPerWindow(_) => {
            return Err(DisplayPolicyError::InvalidObjective);
        }
    };
    let raw_ms = f64::from(target_events) / rate / 1_000.0;
    let bounded_ms = raw_ms.clamp(f64::from(bounds.minimum_ms), f64::from(bounds.maximum_ms));
    let steps =
        ((bounded_ms - f64::from(bounds.minimum_ms)) / f64::from(bounds.step_ms)).round_ties_even();
    if !steps.is_finite() || steps < 0.0 || steps > f64::from(u32::MAX) {
        return Err(DisplayPolicyError::AccumulationOverflow);
    }
    let scaled = (steps as u32)
        .checked_mul(bounds.step_ms)
        .and_then(|value| bounds.minimum_ms.checked_add(value))
        .ok_or(DisplayPolicyError::AccumulationOverflow)?;
    let accumulation_ms = scaled.clamp(bounds.minimum_ms, bounds.maximum_ms);
    let reason = if raw_ms <= f64::from(bounds.minimum_ms) {
        AdjustmentReason::MinimumWindow
    } else if raw_ms >= f64::from(bounds.maximum_ms) {
        AdjustmentReason::MaximumWindow
    } else {
        AdjustmentReason::TargetEventCount
    };
    Ok(DesiredWindow {
        accumulation_ms,
        reason,
    })
}

fn within_deadband(current_ms: u32, desired_ms: u32, bounds: DisplayWindowBounds) -> bool {
    let deadband_us = (u64::from(bounds.step_ms) * 1_000).max(u64::from(current_ms) * 1_000 / 5);
    (bounds.minimum_ms..=bounds.maximum_ms).contains(&current_ms)
        && u64::from(desired_ms.abs_diff(current_ms)) * 1_000 < deadband_us
}

pub struct AutomaticDisplayController {
    settings: VisualizationSettings,
    policy: DisplayPolicy,
    rates: VecDeque<f64>,
    sensor_updates: VecDeque<u64>,
    host_updates: VecDeque<MonoTime>,
    last_sensor_time_us: Option<u64>,
    applied: AppliedDisplay,
}

impl AutomaticDisplayController {
    pub fn new(settings: VisualizationSettings) -> Result<Self, DisplayPolicyError> {
        Self::try_new(settings)
    }

    pub fn try_new(settings: VisualizationSettings) -> Result<Self, DisplayPolicyError> {
        validate_visualization_settings(&settings)
            .map_err(|error| DisplayPolicyError::InvalidSettings(Box::new(error)))?;
        let policy = DisplayPolicy::try_for_preset(settings.display_preset)?;
        let applied = if settings.display_mode == wire::DisplayMode::Automatic {
            AppliedDisplay::awaiting(settings.accumulation_ms)
        } else {
            AppliedDisplay::manual(settings.accumulation_ms)
        };
        Ok(Self {
            settings,
            policy,
            rates: VecDeque::with_capacity(HISTORY_LIMIT),
            sensor_updates: VecDeque::with_capacity(UPDATE_LIMIT),
            host_updates: VecDeque::with_capacity(UPDATE_LIMIT),
            last_sensor_time_us: None,
            applied,
        })
    }

    pub fn applied(&self) -> AppliedDisplay {
        self.applied
    }

    fn track_sensor_clock(&mut self, sensor_clock_us: u64) {
        if self
            .last_sensor_time_us
            .is_some_and(|last| sensor_clock_us < last)
        {
            self.rates.clear();
            self.sensor_updates.clear();
        }
        self.last_sensor_time_us = Some(sensor_clock_us);
    }

    fn observe_rate<B: SensorBatch + ?Sized>(&mut self, batch: &B) -> Option<(u64, f64)> {
        if !(2..=native_stream_types::MAX_NATIVE_BATCH_EVENTS).contains(&batch.event_count()) {
            return None;
        }
        let first = batch.first_event_time_us()?;
        let last = batch.last_event_time_us()?;
        let span_us = last.checked_sub(first)?;
        if span_us == 0 || last > batch.sensor_clock_us() {
            return None;
        }
        if self.rates.len() == HISTORY_LIMIT {
            self.rates.pop_front();
        }
        self.rates
            .push_back(batch.event_count() as f64 / span_us as f64);
        let mut sorted = [0.0_f64; HISTORY_LIMIT];
        for (target, rate) in sorted.iter_mut().zip(&self.rates) {
            *target = *rate;
        }
        let rate = median_rate(sorted.get_mut(..self.rates.len())?)?;
        Some((batch.sensor_clock_us(), rate))
    }

    fn admit_update(&mut self, sensor_clock_us: u64, now: MonoTime) -> bool {
        while self
            .sensor_updates
            .front()
            .is_some_and(|previous| sensor_clock_us.saturating_sub(*previous) >= UPDATE_SPAN_US)
        {
            self.sensor_updates.pop_front();
        }
        while self.host_updates.front().is_some_and(|previous| {
            now.checked_duration_since(*previous)
                .is_some_and(|elapsed| elapsed.as_nanos() >= u128::from(UPDATE_SPAN_NS))
        }) {
            self.host_updates.pop_front();
        }
        if self.sensor_updates.len() == UPDATE_LIMIT || self.host_updates.len() == UPDATE_LIMIT {
            return false;
        }
        self.sensor_updates.push_back(sensor_clock_us);
        self.host_updates.push_back(now);
        true
    }

    pub fn observe<B: SensorBatch + ?Sized>(
        &mut self,
        batch: &B,
        now: MonoTime,
    ) -> Option<AppliedDisplay> {
        if self.settings.display_mode != wire::DisplayMode::Automatic {
            return None;
        }
        self.track_sensor_clock(batch.sensor_clock_us());
        let (sensor_clock_us, rate) = self.observe_rate(batch)?;
        let desired = match desired_accumulation(rate, self.policy.objective, self.policy.bounds) {
            Ok(desired) => desired,
            Err(_display_policy_error) => return None,
        };
        let current_ms = self.applied.accumulation_ms;
        if within_deadband(current_ms, desired.accumulation_ms, self.policy.bounds) {
            return None;
        }
        if !self.admit_update(sensor_clock_us, now) {
            return None;
        }
        self.applied = AppliedDisplay::adjusted(
            desired.accumulation_ms,
            desired.reason,
            self.rates.len(),
            rate,
        );
        Some(self.applied)
    }
}

pub fn display_cadence_for(target_fps: u16, now: MonoTime) -> DisplayCadenceCore {
    DisplayCadenceCore::new(target_fps, now)
}
