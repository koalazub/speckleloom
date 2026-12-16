use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

use crate::unix_lifecycle::signals::{self, BlockedSignalMask, Signal, SignalSet};

pub(super) struct InterruptNotifications {
    stopping: Arc<AtomicBool>,
    interrupted: Arc<AtomicBool>,
    wake: Arc<Mutex<Option<super::SessionWake>>>,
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
        let worker_stopping = Arc::clone(&stopping);
        let worker_interrupted = Arc::clone(&interrupted);
        let worker_wake = Arc::clone(&wake);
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
                        Err(_) => (true, true),
                    };
                    if interrupted {
                        worker_interrupted.store(true, Ordering::Release);
                    }
                    let notify = worker_wake
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .clone();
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
                let _ = previous_mask.restore();
                return Err(format!("cannot start interrupt notifications: {error}"));
            }
        };
        Ok(Self {
            stopping,
            interrupted,
            wake,
            worker: Some(worker),
            previous_mask: Some(previous_mask),
        })
    }

    pub(super) fn set_wake(&self, wake: super::SessionWake) {
        *self
            .wake
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(wake);
        if self.interrupted.load(Ordering::Acquire) {
            let notify = self
                .wake
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            if let Some(notify) = notify {
                notify();
            }
        }
    }

    pub(super) fn take_interrupted(&self) -> bool {
        self.interrupted.swap(false, Ordering::AcqRel)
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
            let _ = signals::signal_thread(&worker, Signal::Interrupt);
            let _ = worker.join();
        }
        if let Some(previous) = self.previous_mask.take() {
            let _ = previous.restore();
        }
    }
}
