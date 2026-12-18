use std::mem::size_of;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use native_stream_types::{NativeBatch, NativePreviewFrame};

pub trait RetainedBytes {
    fn retained_bytes(&self) -> usize;
}

impl RetainedBytes for NativeBatch {
    fn retained_bytes(&self) -> usize {
        NativeBatch::retained_bytes(self)
    }
}

impl<T: RetainedBytes + ?Sized> RetainedBytes for Arc<T> {
    fn retained_bytes(&self) -> usize {
        self.as_ref().retained_bytes()
    }
}

impl RetainedBytes for NativePreviewFrame {
    fn retained_bytes(&self) -> usize {
        size_of::<Self>().saturating_add(self.pixels.capacity())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LatestSlotCounters {
    pub publications: u64,
    pub replacements: u64,
    pub takes: u64,
    pub pending_items: usize,
    pub pending_bytes: usize,
    pub waiting_consumers: usize,
    pub closed: bool,
}

struct LatestSlotState<T> {
    pending: Option<T>,
    pending_bytes: usize,
    publications: u64,
    replacements: u64,
    takes: u64,
    waiting_consumers: usize,
    closed: bool,
}

struct LatestSlotShared<T> {
    state: Mutex<LatestSlotState<T>>,
    changed: Condvar,
}

pub struct LatestSlot<T: RetainedBytes> {
    shared: Arc<LatestSlotShared<T>>,
}

impl<T: RetainedBytes> Clone for LatestSlot<T> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl<T: RetainedBytes> Default for LatestSlot<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: RetainedBytes> LatestSlot<T> {
    pub fn new() -> Self {
        Self {
            shared: Arc::new(LatestSlotShared {
                state: Mutex::new(LatestSlotState {
                    pending: None,
                    pending_bytes: 0,
                    publications: 0,
                    replacements: 0,
                    takes: 0,
                    waiting_consumers: 0,
                    closed: false,
                }),
                changed: Condvar::new(),
            }),
        }
    }

    pub fn publish(&self, item: T) -> Result<Option<T>, T> {
        let item_bytes = item.retained_bytes();
        let mut state = self.lock_state();
        if state.closed {
            return Err(item);
        }
        let replaced = state.pending.replace(item);
        state.pending_bytes = item_bytes;
        state.publications = state.publications.saturating_add(1);
        if replaced.is_some() {
            state.replacements = state.replacements.saturating_add(1);
        }
        self.shared.changed.notify_one();
        Ok(replaced)
    }

    pub fn take(&self) -> Option<T> {
        let mut state = self.lock_state();
        let item = state.pending.take();
        if item.is_some() {
            state.pending_bytes = 0;
            state.takes = state.takes.saturating_add(1);
            self.shared.changed.notify_all();
        }
        item
    }

    pub fn wait_take(&self) -> Option<T> {
        let mut state = self.lock_state();
        state.waiting_consumers = state.waiting_consumers.saturating_add(1);
        self.shared.changed.notify_all();
        loop {
            if let Some(item) = state.pending.take() {
                state.pending_bytes = 0;
                state.takes = state.takes.saturating_add(1);
                state.waiting_consumers = state.waiting_consumers.saturating_sub(1);
                self.shared.changed.notify_all();
                return Some(item);
            }
            if state.closed {
                state.waiting_consumers = state.waiting_consumers.saturating_sub(1);
                self.shared.changed.notify_all();
                return None;
            }
            state = match self.shared.changed.wait(state) {
                Ok(state) => state,
                Err(poisoned) => self.recover_poisoned_wait(poisoned),
            };
        }
    }

    pub fn wait_take_timeout(&self, timeout: Duration) -> Option<T> {
        let mut state = self.lock_state();
        state.waiting_consumers = state.waiting_consumers.saturating_add(1);
        self.shared.changed.notify_all();
        let (mut state, _) = match self
            .shared
            .changed
            .wait_timeout_while(state, timeout, |state| {
                state.pending.is_none() && !state.closed
            }) {
            Ok(result) => result,
            Err(poisoned) => {
                let (mut state, timeout) = poisoned.into_inner();
                state.closed = true;
                state.pending = None;
                state.pending_bytes = 0;
                self.shared.changed.notify_all();
                (state, timeout)
            }
        };
        state.waiting_consumers = state.waiting_consumers.saturating_sub(1);
        let item = state.pending.take();
        if item.is_some() {
            state.pending_bytes = 0;
            state.takes = state.takes.saturating_add(1);
        }
        self.shared.changed.notify_all();
        item
    }

    pub fn close(&self) {
        let mut state = self.lock_state();
        state.closed = true;
        self.shared.changed.notify_all();
    }

    pub fn counters(&self) -> LatestSlotCounters {
        let state = self.lock_state();
        LatestSlotCounters {
            publications: state.publications,
            replacements: state.replacements,
            takes: state.takes,
            pending_items: usize::from(state.pending.is_some()),
            pending_bytes: state.pending_bytes,
            waiting_consumers: state.waiting_consumers,
            closed: state.closed,
        }
    }

    fn recover_poisoned_wait<'a>(
        &self,
        poisoned: std::sync::PoisonError<MutexGuard<'a, LatestSlotState<T>>>,
    ) -> MutexGuard<'a, LatestSlotState<T>> {
        let mut state = poisoned.into_inner();
        state.closed = true;
        state.pending = None;
        state.pending_bytes = 0;
        self.shared.changed.notify_all();
        state
    }

    fn lock_state(&self) -> MutexGuard<'_, LatestSlotState<T>> {
        match self.shared.state.lock() {
            Ok(state) => state,
            Err(poisoned) => {
                let mut state = poisoned.into_inner();
                state.closed = true;
                state.pending = None;
                state.pending_bytes = 0;
                self.shared.changed.notify_all();
                state
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn wait_until_consumer_waiting(&self) {
        let mut state = self.lock_state();
        while state.waiting_consumers == 0 {
            state = match self.shared.changed.wait(state) {
                Ok(state) => state,
                Err(poisoned) => self.recover_poisoned_wait(poisoned),
            };
        }
    }
}
