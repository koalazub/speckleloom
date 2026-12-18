use std::sync::{Condvar, Mutex, MutexGuard};

use rune::Waker;

pub(super) fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

pub(super) fn wait_unpoisoned<'a, T>(
    condvar: &Condvar,
    guard: MutexGuard<'a, T>,
) -> MutexGuard<'a, T> {
    match condvar.wait(guard) {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

pub(super) fn wait_timeout_unpoisoned<'a, T>(
    condvar: &Condvar,
    guard: MutexGuard<'a, T>,
    timeout: std::time::Duration,
) -> MutexGuard<'a, T> {
    match condvar.wait_timeout(guard, timeout) {
        Ok((guard, _)) => guard,
        Err(poisoned) => poisoned.into_inner().0,
    }
}

#[derive(Default)]
pub struct WakeNotify {
    waker: Mutex<Option<Waker>>,
}

impl WakeNotify {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn install(&self, waker: Waker) {
        *lock_unpoisoned(&self.waker) = Some(waker);
    }

    pub fn is_installed(&self) -> bool {
        lock_unpoisoned(&self.waker).is_some()
    }

    pub fn wake(&self) {
        let waker = lock_unpoisoned(&self.waker).clone();
        if let Some(waker) = waker {
            waker();
        }
    }
}
