use std::sync::{
    Arc, Condvar, Mutex, MutexGuard,
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc::{Receiver, SyncSender, TrySendError, sync_channel},
};

use crate::bench::status::BenchInstrumentsUpdate;
use crate::instrument::now_unix_ms;

pub const UPDATE_CHANNEL_CAPACITY: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UpdateDeliveryError {
    Dropped,
    Closed,
}

struct VersionedBenchUpdate {
    version: u64,
    update: BenchInstrumentsUpdate,
}

pub(crate) struct BenchStateOwner {
    current: Mutex<VersionedBenchUpdate>,
    updates: SyncSender<BenchInstrumentsUpdate>,
    dropped: AtomicU64,
    closed: AtomicU64,
}

impl BenchStateOwner {
    pub(crate) fn new(
        initial: BenchInstrumentsUpdate,
    ) -> (Arc<Self>, Receiver<BenchInstrumentsUpdate>) {
        let (updates, receiver) = sync_channel(UPDATE_CHANNEL_CAPACITY);
        (
            Arc::new(Self {
                current: Mutex::new(VersionedBenchUpdate {
                    version: 0,
                    update: initial,
                }),
                updates,
                dropped: AtomicU64::new(0),
                closed: AtomicU64::new(0),
            }),
            receiver,
        )
    }

    fn lock_current(&self) -> MutexGuard<'_, VersionedBenchUpdate> {
        self.current
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn snapshot(&self) -> BenchInstrumentsUpdate {
        self.lock_current().update.clone()
    }

    pub(crate) fn publish(
        &self,
        mut update: BenchInstrumentsUpdate,
    ) -> Result<u64, UpdateDeliveryError> {
        update.updated_unix_ms = now_unix_ms();
        let (version, snapshot) = {
            let mut current = self.lock_current();
            current.version = current.version.saturating_add(1);
            current.update = update;
            (current.version, current.update.clone())
        };
        match self.updates.try_send(snapshot) {
            Ok(()) => Ok(version),
            Err(TrySendError::Full(_)) => {
                self.dropped.fetch_add(1, Ordering::SeqCst);
                Err(UpdateDeliveryError::Dropped)
            }
            Err(TrySendError::Disconnected(_)) => {
                self.closed.fetch_add(1, Ordering::SeqCst);
                Err(UpdateDeliveryError::Closed)
            }
        }
    }

    pub(crate) fn update_current(
        &self,
        update: impl FnOnce(&mut BenchInstrumentsUpdate),
    ) -> BenchInstrumentsUpdate {
        let mut current = self.lock_current();
        current.version = current.version.saturating_add(1);
        update(&mut current.update);
        current.update.updated_unix_ms = now_unix_ms();
        current.update.clone()
    }

    #[cfg(test)]
    pub(crate) fn version(&self) -> u64 {
        self.lock_current().version
    }

    #[cfg(test)]
    pub(crate) fn delivery_error_counts(&self) -> (u64, u64) {
        (
            self.dropped.load(Ordering::SeqCst),
            self.closed.load(Ordering::SeqCst),
        )
    }
}

pub(crate) struct BenchControl {
    stop: AtomicBool,
    cancelled_arm_generation: AtomicU64,
    start_gate: Option<Arc<WorkerStartGate>>,
}

impl BenchControl {
    pub(crate) fn new(start_gate: Option<Arc<WorkerStartGate>>) -> Self {
        Self {
            stop: AtomicBool::new(false),
            cancelled_arm_generation: AtomicU64::new(0),
            start_gate,
        }
    }

    pub(crate) fn request_stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(gate) = &self.start_gate {
            gate.cancel();
        }
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    pub(crate) fn cancel_arm_through(&self, generation: u64) {
        self.cancelled_arm_generation
            .fetch_max(generation, Ordering::SeqCst);
    }

    pub(crate) fn arm_is_cancelled(&self, generation: u64) -> bool {
        generation <= self.cancelled_arm_generation.load(Ordering::SeqCst)
    }

    pub(crate) fn wait_for_start(&self) {
        if let Some(gate) = &self.start_gate {
            gate.wait();
        }
    }
}

pub(crate) struct WorkerStartGate {
    released: Mutex<bool>,
    ready: Condvar,
}

impl WorkerStartGate {
    #[cfg(test)]
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            released: Mutex::new(false),
            ready: Condvar::new(),
        })
    }

    pub(crate) fn release(&self) {
        *self
            .released
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
        self.ready.notify_all();
    }

    pub(crate) fn cancel(&self) {
        self.release();
    }

    fn wait(&self) {
        let mut released = self
            .released
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while !*released {
            released = self
                .ready
                .wait(released)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }
}
