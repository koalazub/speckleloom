use super::*;

#[derive(Default)]
pub struct SignalState {
    generation: u64,
    closed: bool,
    wakers: HashMap<u64, Waker>,
}

#[derive(Default)]
pub struct SnapshotSignal {
    state: Mutex<SignalState>,
    #[cfg(test)]
    changed: Condvar,
    next_waiter: AtomicU64,
}

impl SnapshotSignal {
    fn notify(&self) {
        let wakers = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.closed {
                return;
            }
            state.generation = state.generation.wrapping_add(1);
            std::mem::take(&mut state.wakers)
                .into_values()
                .collect::<Vec<_>>()
        };
        #[cfg(test)]
        self.changed.notify_all();
        for waker in wakers {
            waker.wake();
        }
    }

    #[cfg(test)]
    fn wait_timeout(&self, cursor: &AtomicU64, timeout: Duration) -> bool {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let generation = cursor.load(Ordering::Relaxed);
        if state.generation == generation && !state.closed {
            let (next, _) = self
                .changed
                .wait_timeout_while(state, timeout, |state| {
                    state.generation == generation && !state.closed
                })
                .expect("snapshot signal poisoned");
            state = next;
        }
        if state.closed || state.generation == generation {
            return false;
        }
        cursor.store(state.generation, Ordering::Relaxed);
        true
    }

    fn cancel(&self) {
        let wakers = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.closed = true;
            std::mem::take(&mut state.wakers)
                .into_values()
                .collect::<Vec<_>>()
        };
        #[cfg(test)]
        self.changed.notify_all();
        for waker in wakers {
            waker.wake();
        }
    }

    fn remove_waiter(&self, waiter: u64) {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .wakers
            .remove(&waiter);
    }
}

#[derive(Default)]
pub struct NotificationRegistry {
    signals: Mutex<Vec<Weak<SnapshotSignal>>>,
}

impl NotificationRegistry {
    fn prune(&self) {
        self.signals
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|signal| signal.strong_count() > 0);
    }

    fn remove(&self, signal: &Arc<SnapshotSignal>) {
        let signal_pointer = Arc::as_ptr(signal);
        self.signals
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|candidate| {
                candidate.as_ptr() != signal_pointer && candidate.strong_count() > 0
            });
    }

    pub(crate) fn subscribe(self: &Arc<Self>) -> SnapshotSubscription {
        self.prune();
        let signal = Arc::new(SnapshotSignal::default());
        let cursor = Arc::new(AtomicU64::new(0));
        self.signals
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(Arc::downgrade(&signal));
        signal.notify();
        SnapshotSubscription {
            signal,
            cursor,
            registry: Arc::downgrade(self),
        }
    }

    pub(crate) fn notify(&self) {
        let signals = {
            let mut signals = self
                .signals
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            signals.retain(|signal| signal.strong_count() > 0);
            signals.iter().filter_map(Weak::upgrade).collect::<Vec<_>>()
        };
        for signal in signals {
            signal.notify();
        }
    }
}

pub struct SnapshotSubscription {
    signal: Arc<SnapshotSignal>,
    cursor: Arc<AtomicU64>,
    registry: Weak<NotificationRegistry>,
}

impl SnapshotSubscription {
    pub fn changed(&self) -> impl Future<Output = bool> + '_ {
        SnapshotChanged {
            subscription: self,
            observed: self.cursor.load(Ordering::Relaxed),
            waiter: self.signal.next_waiter.fetch_add(1, Ordering::Relaxed),
            complete: false,
        }
    }

    #[cfg(test)]
    pub fn wait_timeout(&self, timeout: Duration) -> bool {
        self.signal.wait_timeout(&self.cursor, timeout)
    }
}

impl Clone for SnapshotSubscription {
    fn clone(&self) -> Self {
        let cursor = Arc::new(AtomicU64::new(self.cursor.load(Ordering::Relaxed)));
        Self {
            signal: Arc::clone(&self.signal),
            cursor,
            registry: self.registry.clone(),
        }
    }
}

impl Drop for SnapshotSubscription {
    fn drop(&mut self) {
        if Arc::strong_count(&self.signal) == 1 {
            self.signal.cancel();
            if let Some(registry) = self.registry.upgrade() {
                registry.remove(&self.signal);
            }
        }
    }
}

pub struct SnapshotChanged<'a> {
    subscription: &'a SnapshotSubscription,
    observed: u64,
    waiter: u64,
    complete: bool,
}

impl Future for SnapshotChanged<'_> {
    type Output = bool;

    fn poll(self: Pin<&mut Self>, context: &mut TaskContext<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let signal = &this.subscription.signal;
        let mut state = signal
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.closed {
            state.wakers.remove(&this.waiter);
            this.complete = true;
            return Poll::Ready(false);
        }
        let generation = state.generation;
        if generation != this.observed {
            this.observed = generation;
            this.subscription
                .cursor
                .store(generation, Ordering::Relaxed);
            state.wakers.remove(&this.waiter);
            this.complete = true;
            return Poll::Ready(true);
        }
        match state.wakers.get_mut(&this.waiter) {
            Some(waker) if waker.will_wake(context.waker()) => {}
            Some(waker) => *waker = context.waker().clone(),
            None => {
                state.wakers.insert(this.waiter, context.waker().clone());
            }
        }
        Poll::Pending
    }
}

impl Drop for SnapshotChanged<'_> {
    fn drop(&mut self) {
        if !self.complete {
            self.subscription.signal.remove_waiter(self.waiter);
        }
    }
}
