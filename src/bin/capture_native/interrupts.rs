use std::{
    io,
    os::unix::thread::JoinHandleExt,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

pub(super) struct InterruptNotifications {
    stopping: Arc<AtomicBool>,
    interrupted: Arc<AtomicBool>,
    wake: Arc<Mutex<Option<super::SessionWake>>>,
    worker: Option<thread::JoinHandle<()>>,
    previous_mask: libc::sigset_t,
}

impl InterruptNotifications {
    pub(super) fn new() -> Result<Self, String> {
        let mut signals = unsafe { std::mem::zeroed::<libc::sigset_t>() };
        let mut previous_mask = unsafe { std::mem::zeroed::<libc::sigset_t>() };
        unsafe {
            libc::sigemptyset(&mut signals);
            libc::sigaddset(&mut signals, libc::SIGINT);
        }
        let result =
            unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &signals, &mut previous_mask) };
        if result != 0 {
            return Err(format!(
                "cannot block SIGINT for the notification worker: {}",
                io::Error::from_raw_os_error(result)
            ));
        }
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
                    let mut signal = 0;
                    let result = unsafe { libc::sigwait(&signals, &mut signal) };
                    if worker_stopping.load(Ordering::Acquire) {
                        break;
                    }
                    if result != 0 || signal == libc::SIGINT {
                        worker_interrupted.store(true, Ordering::Release);
                    }
                    let notify = worker_wake
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .clone();
                    if let Some(notify) = notify {
                        notify();
                    }
                    if result != 0 {
                        break;
                    }
                }
            }) {
            Ok(worker) => worker,
            Err(error) => {
                unsafe {
                    libc::pthread_sigmask(libc::SIG_SETMASK, &previous_mask, std::ptr::null_mut());
                }
                return Err(format!("cannot start interrupt notifications: {error}"));
            }
        };
        Ok(Self {
            stopping,
            interrupted,
            wake,
            worker: Some(worker),
            previous_mask,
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
            unsafe {
                libc::pthread_kill(worker.as_pthread_t(), libc::SIGINT);
            }
            let _ = worker.join();
        }
        unsafe {
            libc::pthread_sigmask(libc::SIG_SETMASK, &self.previous_mask, std::ptr::null_mut());
        }
    }
}
