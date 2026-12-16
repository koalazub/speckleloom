use std::time::{Duration, Instant};

pub(crate) trait RetryClock {
    fn now(&self) -> Instant;
    fn sleep(&mut self, duration: Duration);
}

pub(crate) struct SystemRetryClock;

impl RetryClock for SystemRetryClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn sleep(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RetryPolicy {
    pub(crate) budget: Duration,
    pub(crate) initial_delay: Duration,
    pub(crate) maximum_delay: Duration,
}

impl RetryPolicy {
    pub(crate) const fn new(
        budget: Duration,
        initial_delay: Duration,
        maximum_delay: Duration,
    ) -> Self {
        Self {
            budget,
            initial_delay,
            maximum_delay,
        }
    }
}

pub(crate) struct RetrySchedule {
    deadline: Instant,
    next_delay: Duration,
    maximum_delay: Duration,
}

impl RetrySchedule {
    pub(crate) fn new(policy: RetryPolicy, now: Instant) -> Self {
        Self {
            deadline: now + policy.budget,
            next_delay: policy.initial_delay.min(policy.maximum_delay),
            maximum_delay: policy.maximum_delay,
        }
    }

    pub(crate) fn next_delay(&mut self, now: Instant) -> Option<Duration> {
        if now >= self.deadline {
            return None;
        }
        let remaining = self.deadline.saturating_duration_since(now);
        let delay = self.next_delay.min(remaining);
        self.next_delay = self.next_delay.saturating_mul(2).min(self.maximum_delay);
        Some(delay)
    }
}
