use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

use crate::unix_lifecycle::signals::{self, BlockedSignalMask, Signal, SignalSet};

use super::mutex_poison::{MutexPoison, MutexScope, lock_recovering};

pub(super) struct InterruptNotifications {
    stopping: Arc<AtomicBool>,
    interrupted: Arc<AtomicBool>,
    wake: Arc<Mutex<Option<super::SessionWake>>>,
    failure: Arc<Mutex<Option<MutexPoison>>>,
    worker: Option<thread::JoinHandle<()>>,
    previous_mask: Option<BlockedSignalMask>,
}

impl InterruptNotifications {
    pub(super) fn new() -> Result<Self, String> {
        let mut blocked_set = SignalSet::empty();
        blocked_set.add(Signal::Interrupt).map_err(|error| {
            format!("cannot configure SIGINT for the notification worker: {error}")
        })?;
        let previous_mask = signals::block(&blocked_set)
            .map_err(|error| format!("cannot block SIGINT for the notification worker: {error}"))?;
        let stopping = Arc::new(AtomicBool::new(false));
        let interrupted = Arc::new(AtomicBool::new(false));
        let wake = Arc::new(Mutex::new(None::<super::SessionWake>));
        let failure = Arc::new(Mutex::new(None::<MutexPoison>));
        let worker_stopping = Arc::clone(&stopping);
        let worker_interrupted = Arc::clone(&interrupted);
        let worker_wake = Arc::clone(&wake);
        let worker_failure = Arc::clone(&failure);
        let worker = match thread::Builder::new()
            .name("native-interrupt-notifications".into())
            .spawn(move || {
                loop {
                    let result = signals::wait_for_signal(&blocked_set);
                    if worker_stopping.load(Ordering::Acquire) {
                        break;
                    }
                    let (interrupted, failed) = match result {
                        Ok(Signal::Interrupt) => (true, false),
                        Ok(_) => (false, false),
                        Err(error) => {
                            eprintln!("native interrupt notification wait failed: {error}");
                            (true, true)
                        }
                    };
                    if interrupted {
                        worker_interrupted.store(true, Ordering::Release);
                    }
                    let (notify_guard, poison) =
                        lock_recovering(&worker_wake, MutexScope::InterruptWake);
                    let notify = notify_guard.clone();
                    drop(notify_guard);
                    if let Some(poison) = poison {
                        let (mut slot, store_poison) =
                            lock_recovering(&worker_failure, MutexScope::InterruptWake);
                        if slot.is_none() {
                            *slot = Some(poison);
                        }
                        drop(slot);
                        if let Some(store_poison) = store_poison {
                            eprintln!("{store_poison}");
                        }
                    }
                    if let Some(notify) = notify {
                        notify();
                    }
                    if failed {
                        break;
                    }
                }
            }) {
            Ok(worker) => worker,
            Err(error) => {
                let mut message = format!("cannot start interrupt notifications: {error}");
                if let Err(cleanup_error) = previous_mask.restore() {
                    message = format!("{message}; cannot restore SIGINT mask: {cleanup_error}");
                }
                return Err(message);
            }
        };
        Ok(Self {
            stopping,
            interrupted,
            wake,
            failure,
            worker: Some(worker),
            previous_mask: Some(previous_mask),
        })
    }

    fn record_poison(&self, poison: MutexPoison) {
        let (mut slot, store_poison) =
            lock_recovering(&self.failure, MutexScope::InterruptWake);
        if slot.is_none() {
            *slot = Some(poison);
        }
        drop(slot);
        if let Some(store_poison) = store_poison {
            eprintln!("{store_poison}");
        }
    }

    pub(super) fn set_wake(&self, wake: super::SessionWake) {
        let (mut slot, poison) =
            lock_recovering(&self.wake, MutexScope::InterruptWake);
        *slot = Some(wake);
        drop(slot);
        if let Some(poison) = poison {
            self.record_poison(poison);
        }
        if self.interrupted.load(Ordering::Acquire) {
            let (slot, poison) =
                lock_recovering(&self.wake, MutexScope::InterruptWake);
            let notify = slot.clone();
            drop(slot);
            if let Some(poison) = poison {
                self.record_poison(poison);
            }
            if let Some(notify) = notify {
                notify();
            }
        }
    }

    pub(super) fn take_interrupted(&self) -> bool {
        self.interrupted.swap(false, Ordering::AcqRel)
    }

    pub(super) fn take_poison(&self) -> Option<MutexPoison> {
        let (mut slot, poison) =
            lock_recovering(&self.failure, MutexScope::InterruptWake);
        let stored = slot.take();
        drop(slot);
        if let Some(poison) = poison {
            eprintln!("{poison}");
            if stored.is_none() {
                return Some(poison);
            }
        }
        stored
    }

    #[cfg(test)]
    pub(super) fn worker_handle(&self) -> Option<&thread::JoinHandle<()>> {
        self.worker.as_ref()
    }
}

impl Drop for InterruptNotifications {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            if let Err(error) = signals::signal_thread(&worker, Signal::Interrupt) {
                eprintln!("native interrupt notification signal failed: {error}");
            }
            if let Err(payload) = worker.join() {
                let detail = payload
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                    .unwrap_or("unknown panic payload");
                eprintln!("native interrupt notification worker panicked: {detail}");
            }
        }
        if let Some(previous) = self.previous_mask.take() {
            if let Err(error) = previous.restore() {
                eprintln!("native interrupt signal mask restore failed: {error}");
            }
        }
    }
}
