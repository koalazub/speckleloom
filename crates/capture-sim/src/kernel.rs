use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::clock::{ClockError, SimClock, SimTime, WakeAt};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ActorId(u32);

impl ActorId {
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    pub const fn raw(self) -> u32 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WakeId(u64);

impl WakeId {
    pub const fn raw(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MessageId(u64);

impl MessageId {
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    pub const fn raw(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WakeReason {
    ClientSend,
    ClientTimeout,
    ServerRespond,
    ReplayClientStep,
    ReplayWorkerDeadline,
    ReplayOutputWrite,
    ReplayExportComplete,
    ReplayAck,
    ServiceStep,
    AcquisitionStep,
    PreviewCadence,
    SupervisorStep,
    SupervisorDeadline,
    StorageStep,
}

impl WakeReason {
    pub const fn name(self) -> &'static str {
        match self {
            Self::ClientSend => "client_send",
            Self::ClientTimeout => "client_timeout",
            Self::ServerRespond => "server_respond",
            Self::ReplayClientStep => "replay_client_step",
            Self::ReplayWorkerDeadline => "replay_worker_deadline",
            Self::ReplayOutputWrite => "replay_output_write",
            Self::ReplayExportComplete => "replay_export_complete",
            Self::ReplayAck => "replay_ack",
            Self::ServiceStep => "service_step",
            Self::AcquisitionStep => "acquisition_step",
            Self::PreviewCadence => "preview_cadence",
            Self::SupervisorStep => "supervisor_step",
            Self::SupervisorDeadline => "supervisor_deadline",
            Self::StorageStep => "storage_step",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct KernelCounters {
    pub scheduled: u64,
    pub fired: u64,
    pub canceled: u64,
    pub pending: u64,
    pub peak_pending: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KernelError {
    ZeroPendingLimit,
    PendingWakeLimit { limit: usize },
    DeadlineInPast { now: SimTime, deadline: SimTime },
    ClockRegression { now: SimTime, requested: SimTime },
    WakeIdExhausted,
}

impl fmt::Display for KernelError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroPendingLimit => write!(formatter, "pending wake limit must be nonzero"),
            Self::PendingWakeLimit { limit } => {
                write!(formatter, "pending wake limit of {limit} reached")
            }
            Self::DeadlineInPast { now, deadline } => write!(
                formatter,
                "deadline {} ns is before current time {} ns",
                deadline.nanoseconds(),
                now.nanoseconds()
            ),
            Self::ClockRegression { now, requested } => write!(
                formatter,
                "virtual clock regression from {} ns to {} ns",
                now.nanoseconds(),
                requested.nanoseconds()
            ),
            Self::WakeIdExhausted => write!(formatter, "wake identifier space exhausted"),
        }
    }
}

impl std::error::Error for KernelError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScheduledWake<E> {
    id: WakeId,
    actor: ActorId,
    deadline: SimTime,
    payload: E,
}

impl<E> ScheduledWake<E> {
    pub fn id(&self) -> WakeId {
        self.id
    }

    pub fn actor(&self) -> ActorId {
        self.actor
    }

    pub fn deadline(&self) -> SimTime {
        self.deadline
    }

    pub fn payload(&self) -> &E {
        &self.payload
    }

    pub fn into_payload(self) -> E {
        self.payload
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct WakeKey {
    deadline: SimTime,
    actor: ActorId,
    sequence: u64,
}

#[derive(Clone, Debug)]
pub struct SimKernel<E> {
    clock: SimClock,
    pending: BTreeMap<WakeKey, ScheduledWake<E>>,
    handles: BTreeMap<WakeId, WakeKey>,
    max_pending: usize,
    next_id: u64,
    counters: KernelCounters,
}

impl<E> SimKernel<E> {
    pub fn new(clock: SimClock, max_pending: usize) -> Result<Self, KernelError> {
        if max_pending == 0 {
            return Err(KernelError::ZeroPendingLimit);
        }
        Ok(Self {
            clock,
            pending: BTreeMap::new(),
            handles: BTreeMap::new(),
            max_pending,
            next_id: 1,
            counters: KernelCounters::default(),
        })
    }

    pub fn now(&self) -> SimTime {
        self.clock.now()
    }

    pub fn schedule(
        &mut self,
        actor: ActorId,
        wake_at: WakeAt,
        payload: E,
    ) -> Result<WakeId, KernelError> {
        let deadline = wake_at.deadline();
        if deadline < self.clock.now() {
            return Err(KernelError::DeadlineInPast {
                now: self.clock.now(),
                deadline,
            });
        }
        if self.pending.len() >= self.max_pending {
            return Err(KernelError::PendingWakeLimit {
                limit: self.max_pending,
            });
        }
        let sequence = self.next_id;
        let next_id = sequence
            .checked_add(1)
            .ok_or(KernelError::WakeIdExhausted)?;
        let id = WakeId(sequence);
        let key = WakeKey {
            deadline,
            actor,
            sequence,
        };
        let wake = ScheduledWake {
            id,
            actor,
            deadline,
            payload,
        };
        self.next_id = next_id;
        self.pending.insert(key, wake);
        self.handles.insert(id, key);
        self.counters.scheduled = self.counters.scheduled.saturating_add(1);
        self.counters.pending = self.pending.len() as u64;
        if self.counters.pending > self.counters.peak_pending {
            self.counters.peak_pending = self.counters.pending;
        }
        Ok(id)
    }

    pub fn cancel(&mut self, id: WakeId) -> Option<ScheduledWake<E>> {
        let key = self.handles.remove(&id)?;
        let wake = self.pending.remove(&key)?;
        self.counters.canceled = self.counters.canceled.saturating_add(1);
        self.counters.pending = self.pending.len() as u64;
        Some(wake)
    }

    pub fn next_deadline(&self) -> Option<SimTime> {
        self.pending.first_key_value().map(|(key, _)| key.deadline)
    }

    pub fn pop_next(&mut self) -> Result<Option<ScheduledWake<E>>, KernelError> {
        let Some((key, wake)) = self.pending.pop_first() else {
            return Ok(None);
        };
        self.handles.remove(&wake.id);
        if let Err(error) = self.clock.advance_to(key.deadline) {
            return match error {
                ClockError::Regression { now, requested } => {
                    Err(KernelError::ClockRegression { now, requested })
                }
            };
        }
        self.counters.fired = self.counters.fired.saturating_add(1);
        self.counters.pending = self.pending.len() as u64;
        Ok(Some(wake))
    }

    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    pub fn counters(&self) -> KernelCounters {
        KernelCounters {
            pending: self.pending.len() as u64,
            ..self.counters
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ActorId, KernelError, SimKernel};
    use crate::clock::{SimClock, SimTime, WakeAt};

    #[test]
    fn scheduler_orders_by_deadline_actor_then_sequence() {
        let clock = SimClock::new(SimTime::ZERO);
        let mut kernel = SimKernel::new(clock, 16).unwrap();
        let actor_one = ActorId::new(1);
        let actor_two = ActorId::new(2);
        let actor_three = ActorId::new(3);
        kernel
            .schedule(
                actor_two,
                WakeAt::new(SimTime::from_nanoseconds(100)),
                "actor2",
            )
            .unwrap();
        kernel
            .schedule(
                actor_one,
                WakeAt::new(SimTime::from_nanoseconds(100)),
                "actor1-first",
            )
            .unwrap();
        kernel
            .schedule(
                actor_one,
                WakeAt::new(SimTime::from_nanoseconds(100)),
                "actor1-second",
            )
            .unwrap();
        kernel
            .schedule(
                actor_three,
                WakeAt::new(SimTime::from_nanoseconds(50)),
                "actor3-earliest",
            )
            .unwrap();

        let first = kernel.pop_next().unwrap().unwrap();
        assert_eq!(*first.payload(), "actor3-earliest");
        assert_eq!(first.actor(), actor_three);
        assert_eq!(kernel.now(), SimTime::from_nanoseconds(50));

        let second = kernel.pop_next().unwrap().unwrap();
        assert_eq!(*second.payload(), "actor1-first");
        assert_eq!(second.actor(), actor_one);

        let third = kernel.pop_next().unwrap().unwrap();
        assert_eq!(*third.payload(), "actor1-second");
        assert_eq!(third.actor(), actor_one);

        let fourth = kernel.pop_next().unwrap().unwrap();
        assert_eq!(*fourth.payload(), "actor2");
        assert_eq!(fourth.actor(), actor_two);
        assert_eq!(kernel.now(), SimTime::from_nanoseconds(100));
        assert_eq!(kernel.pop_next().unwrap(), None);
        let counters = kernel.counters();
        assert_eq!(counters.scheduled, 4);
        assert_eq!(counters.fired, 4);
        assert_eq!(counters.canceled, 0);
        assert_eq!(counters.pending, 0);
        assert_eq!(counters.peak_pending, 4);
    }

    #[test]
    fn cancellation_removes_pending_wake_and_skips_deadline() {
        let clock = SimClock::new(SimTime::ZERO);
        let mut kernel = SimKernel::new(clock, 4).unwrap();
        let actor = ActorId::new(1);
        let first = kernel
            .schedule(actor, WakeAt::new(SimTime::from_nanoseconds(10)), 1)
            .unwrap();
        let second = kernel
            .schedule(actor, WakeAt::new(SimTime::from_nanoseconds(20)), 2)
            .unwrap();
        assert_eq!(kernel.next_deadline(), Some(SimTime::from_nanoseconds(10)));
        let canceled = kernel.cancel(first).unwrap();
        assert_eq!(canceled.deadline(), SimTime::from_nanoseconds(10));
        assert_eq!(kernel.next_deadline(), Some(SimTime::from_nanoseconds(20)));
        assert_eq!(kernel.cancel(first), None);
        let next = kernel.pop_next().unwrap().unwrap();
        assert_eq!(*next.payload(), 2);
        assert_eq!(next.id(), second);
        assert_eq!(kernel.now(), SimTime::from_nanoseconds(20));
        assert_eq!(kernel.pop_next().unwrap(), None);
        let counters = kernel.counters();
        assert_eq!(counters.scheduled, 2);
        assert_eq!(counters.fired, 1);
        assert_eq!(counters.canceled, 1);
        assert_eq!(counters.pending, 0);
    }

    #[test]
    fn scheduling_enforces_time_order_and_pending_bound() {
        let clock = SimClock::new(SimTime::from_nanoseconds(5));
        let mut kernel = SimKernel::new(clock, 1).unwrap();
        let actor = ActorId::new(1);
        assert_eq!(
            kernel.schedule(actor, WakeAt::new(SimTime::from_nanoseconds(4)), 1),
            Err(KernelError::DeadlineInPast {
                now: SimTime::from_nanoseconds(5),
                deadline: SimTime::from_nanoseconds(4),
            })
        );
        let handle = kernel
            .schedule(actor, WakeAt::new(SimTime::from_nanoseconds(8)), 2)
            .unwrap();
        assert_eq!(
            kernel.schedule(actor, WakeAt::new(SimTime::from_nanoseconds(9)), 3),
            Err(KernelError::PendingWakeLimit { limit: 1 })
        );
        kernel.cancel(handle);
        kernel
            .schedule(actor, WakeAt::new(SimTime::from_nanoseconds(9)), 3)
            .unwrap();
        let counters = kernel.counters();
        assert_eq!(counters.peak_pending, 1);
        assert_eq!(counters.scheduled, 2);
        assert_eq!(counters.canceled, 1);
    }

    #[test]
    fn zero_pending_limit_is_rejected() {
        let clock = SimClock::new(SimTime::ZERO);
        assert_eq!(
            SimKernel::<u64>::new(clock, 0).unwrap_err(),
            KernelError::ZeroPendingLimit
        );
    }

    #[test]
    fn idle_kernel_has_no_wake_and_does_not_advance_time() {
        let clock = SimClock::new(SimTime::from_nanoseconds(10));
        let mut kernel = SimKernel::<u64>::new(clock, 2).unwrap();
        assert_eq!(kernel.next_deadline(), None);
        assert_eq!(kernel.pop_next().unwrap(), None);
        assert_eq!(kernel.now(), SimTime::from_nanoseconds(10));
        let counters = kernel.counters();
        assert_eq!(counters.scheduled, 0);
        assert_eq!(counters.fired, 0);
        assert_eq!(counters.canceled, 0);
        assert_eq!(counters.pending, 0);
    }
}
