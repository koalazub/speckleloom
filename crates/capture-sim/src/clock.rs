use std::fmt;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SimTime(u64);

impl SimTime {
    pub const ZERO: Self = Self(0);
    pub const MAX: Self = Self(u64::MAX);

    pub const fn from_nanoseconds(nanoseconds: u64) -> Self {
        Self(nanoseconds)
    }

    pub const fn nanoseconds(self) -> u64 {
        self.0
    }

    pub fn checked_add(self, duration: SimDuration) -> Option<Self> {
        self.0.checked_add(duration.nanoseconds()).map(Self)
    }

    pub fn checked_sub(self, duration: SimDuration) -> Option<Self> {
        self.0.checked_sub(duration.nanoseconds()).map(Self)
    }

    pub fn checked_duration_since(self, earlier: Self) -> Option<SimDuration> {
        self.0
            .checked_sub(earlier.0)
            .map(SimDuration::from_nanoseconds)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SimDuration(u64);

impl SimDuration {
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WakeAt(SimTime);

impl WakeAt {
    pub const fn new(deadline: SimTime) -> Self {
        Self(deadline)
    }

    pub const fn deadline(self) -> SimTime {
        self.0
    }

    pub fn after(now: SimTime, delay: SimDuration) -> Option<Self> {
        now.checked_add(delay).map(Self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockError {
    Regression { now: SimTime, requested: SimTime },
}

impl fmt::Display for ClockError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Regression { now, requested } => write!(
                formatter,
                "virtual clock cannot move backward from {} ns to {} ns",
                now.nanoseconds(),
                requested.nanoseconds()
            ),
        }
    }
}

impl std::error::Error for ClockError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SimClock {
    now: SimTime,
}

impl SimClock {
    pub const fn new(now: SimTime) -> Self {
        Self { now }
    }

    pub const fn now(&self) -> SimTime {
        self.now
    }

    pub fn advance_to(&mut self, deadline: SimTime) -> Result<(), ClockError> {
        if deadline < self.now {
            return Err(ClockError::Regression {
                now: self.now,
                requested: deadline,
            });
        }
        self.now = deadline;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{ClockError, SimClock, SimDuration, SimTime, WakeAt};

    #[test]
    fn time_arithmetic_is_checked() {
        let base = SimTime::from_nanoseconds(100);
        let delay = SimDuration::from_nanoseconds(25);
        assert_eq!(
            base.checked_add(delay),
            Some(SimTime::from_nanoseconds(125))
        );
        assert_eq!(
            base.checked_duration_since(SimTime::from_nanoseconds(40)),
            Some(SimDuration::from_nanoseconds(60))
        );
        assert_eq!(
            SimTime::MAX.checked_add(SimDuration::from_nanoseconds(1)),
            None
        );
        assert_eq!(
            SimTime::from_nanoseconds(1).checked_sub(SimDuration::from_nanoseconds(2)),
            None
        );
        assert_eq!(
            WakeAt::after(base, delay),
            Some(WakeAt::new(SimTime::from_nanoseconds(125)))
        );
        assert_eq!(
            SimDuration::from_nanoseconds(u64::MAX).checked_add(delay),
            None
        );
    }

    #[test]
    fn clock_only_advances_monotonically() {
        let mut clock = SimClock::new(SimTime::from_nanoseconds(10));
        clock.advance_to(SimTime::from_nanoseconds(10)).unwrap();
        clock.advance_to(SimTime::from_nanoseconds(20)).unwrap();
        assert_eq!(clock.now(), SimTime::from_nanoseconds(20));
        assert_eq!(
            clock.advance_to(SimTime::from_nanoseconds(19)),
            Err(ClockError::Regression {
                now: SimTime::from_nanoseconds(20),
                requested: SimTime::from_nanoseconds(19),
            })
        );
        assert_eq!(clock.now(), SimTime::from_nanoseconds(20));
    }
}
