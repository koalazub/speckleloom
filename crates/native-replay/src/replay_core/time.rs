use std::time::Duration;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ReplayTime(u64);

impl ReplayTime {
    pub const ZERO: Self = Self(0);
    pub const MAX: Self = Self(u64::MAX);

    pub const fn from_nanoseconds(nanoseconds: u64) -> Self {
        Self(nanoseconds)
    }

    pub const fn nanoseconds(self) -> u64 {
        self.0
    }

    pub fn from_duration_saturating(duration: Duration) -> Self {
        match u64::try_from(duration.as_nanos()) {
            Ok(nanoseconds) => Self(nanoseconds),
            Err(_) => Self(u64::MAX),
        }
    }

    pub fn checked_add(self, duration: Duration) -> Option<Self> {
        let nanos = match u64::try_from(duration.as_nanos()) {
            Ok(nanos) => nanos,
            Err(_) => return None,
        };
        self.0.checked_add(nanos).map(Self)
    }

    pub fn saturating_add(self, duration: Duration) -> Self {
        let nanos = match u64::try_from(duration.as_nanos()) {
            Ok(nanos) => nanos,
            Err(_) => u64::MAX,
        };
        Self(self.0.saturating_add(nanos))
    }

    pub fn saturating_duration_since(self, earlier: Self) -> Duration {
        Duration::from_nanos(self.0.saturating_sub(earlier.0))
    }
}

pub fn frame_interval(fps: f64) -> Duration {
    Duration::from_secs_f64(1.0 / fps.max(1.0))
}

pub fn pacing_delay(anchor_us: u64, endpoint_us: u64, rate: f64) -> Duration {
    let elapsed_us = endpoint_us.saturating_sub(anchor_us);
    Duration::from_secs_f64(elapsed_us as f64 / (1_000_000.0 * rate))
}
