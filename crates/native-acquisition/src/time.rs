use std::time::Duration;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MonoTime(u64);

impl MonoTime {
    pub const ZERO: Self = Self(0);

    pub const fn from_nanoseconds(nanoseconds: u64) -> Self {
        Self(nanoseconds)
    }

    pub const fn nanoseconds(self) -> u64 {
        self.0
    }

    pub fn checked_add_duration(self, duration: Duration) -> Option<Self> {
        let nanos = u64::try_from(duration.as_nanos()).ok()?;
        self.0.checked_add(nanos).map(Self)
    }

    pub fn saturating_add_duration(self, duration: Duration) -> Self {
        let nanos = match u64::try_from(duration.as_nanos()) {
            Ok(nanos) => nanos,
            Err(_overflow) => u64::MAX,
        };
        Self(self.0.saturating_add(nanos))
    }

    pub const fn saturating_add_nanoseconds(self, nanoseconds: u64) -> Self {
        Self(self.0.saturating_add(nanoseconds))
    }

    pub const fn saturating_sub_nanoseconds(self, nanoseconds: u64) -> Self {
        Self(self.0.saturating_sub(nanoseconds))
    }

    pub fn saturating_duration_since(self, earlier: Self) -> Duration {
        Duration::from_nanos(self.0.saturating_sub(earlier.0))
    }

    pub fn checked_duration_since(self, earlier: Self) -> Option<Duration> {
        self.0.checked_sub(earlier.0).map(Duration::from_nanos)
    }
}

impl std::ops::Add<Duration> for MonoTime {
    type Output = Self;

    fn add(self, duration: Duration) -> Self {
        self.saturating_add_duration(duration)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MonoDuration(u64);

impl MonoDuration {
    pub const ZERO: Self = Self(0);

    pub const fn from_nanoseconds(nanoseconds: u64) -> Self {
        Self(nanoseconds)
    }

    pub const fn nanoseconds(self) -> u64 {
        self.0
    }

    pub fn checked_add(self, other: Self) -> Option<Self> {
        self.0.checked_add(other.0).map(Self)
    }

    pub fn to_std_duration(self) -> Duration {
        Duration::from_nanos(self.0)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HostTime {
    pub monotonic: MonoTime,
    pub unix_ns: u64,
}

impl HostTime {
    pub const fn from_nanoseconds(monotonic_ns: u64, unix_ns: u64) -> Self {
        Self {
            monotonic: MonoTime::from_nanoseconds(monotonic_ns),
            unix_ns,
        }
    }
}

pub trait HostClock: Send + Sync {
    fn now(&self) -> HostTime;
}

#[cfg(test)]
mod tests {
    use super::{HostTime, MonoDuration, MonoTime};
    use std::time::Duration;

    #[test]
    fn monotonic_time_operations_are_checked_and_saturating() {
        let base = MonoTime::from_nanoseconds(100);
        assert_eq!(
            base.checked_add_duration(Duration::from_nanos(25)),
            Some(MonoTime::from_nanoseconds(125))
        );
        assert_eq!(
            MonoTime::from_nanoseconds(u64::MAX).checked_add_duration(Duration::from_nanos(1)),
            None
        );
        assert_eq!(
            MonoTime::from_nanoseconds(u64::MAX).saturating_add_duration(Duration::from_nanos(1)),
            MonoTime::from_nanoseconds(u64::MAX)
        );
        assert_eq!(
            MonoTime::from_nanoseconds(50).saturating_duration_since(base),
            Duration::ZERO
        );
        assert_eq!(
            MonoTime::from_nanoseconds(100)
                .saturating_duration_since(MonoTime::from_nanoseconds(40)),
            Duration::from_nanos(60)
        );
        assert_eq!(
            MonoDuration::from_nanoseconds(u64::MAX).checked_add(MonoDuration::from_nanoseconds(1)),
            None
        );
        assert_eq!(
            HostTime::from_nanoseconds(5, 9),
            HostTime {
                monotonic: MonoTime::from_nanoseconds(5),
                unix_ns: 9,
            }
        );
    }
}
