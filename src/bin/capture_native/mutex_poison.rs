use std::{
    error::Error,
    fmt,
    sync::{Condvar, Mutex, MutexGuard, WaitTimeoutResult},
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MutexScope {
    PreviewSlot,
    PreviewStats,
    AcquisitionStats,
    RecordingStats,
    VisualizationStats,
    RecorderQueue,
    OutputBus,
    OutputWake,
    InterruptWake,
    CameraCancel,
    RawEvt3Writer,
    EntryStats,
    ConfigurationStats,
    SessionStats,
}

impl MutexScope {
    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::PreviewSlot => "preview input slot",
            Self::PreviewStats => "preview stats",
            Self::AcquisitionStats => "acquisition stats",
            Self::RecordingStats => "recording stats",
            Self::VisualizationStats => "visualization stats",
            Self::RecorderQueue => "recorder queue",
            Self::OutputBus => "output bus",
            Self::OutputWake => "output wake",
            Self::InterruptWake => "interrupt wake",
            Self::CameraCancel => "camera cancellation",
            Self::RawEvt3Writer => "raw EVT3 writer",
            Self::EntryStats => "entry stats",
            Self::ConfigurationStats => "configuration stats",
            Self::SessionStats => "session stats",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MutexPoison {
    scope: MutexScope,
}

impl MutexPoison {
    pub(super) fn new(scope: MutexScope) -> Self {
        Self { scope }
    }

    pub(super) fn scope(&self) -> MutexScope {
        self.scope
    }
}

impl fmt::Display for MutexPoison {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "native capture {} lock was poisoned by a panicking thread",
            self.scope.label()
        )
    }
}

impl Error for MutexPoison {}

pub(super) fn lock_recovering<'a, T>(
    mutex: &'a Mutex<T>,
    scope: MutexScope,
) -> (MutexGuard<'a, T>, Option<MutexPoison>) {
    match mutex.lock() {
        Ok(guard) => (guard, None),
        Err(poisoned) => {
            let guard = poisoned.into_inner();
            mutex.clear_poison();
            (guard, Some(MutexPoison::new(scope)))
        }
    }
}

pub(super) fn wait_recovering<'a, T>(
    mutex: &'a Mutex<T>,
    condvar: &Condvar,
    guard: MutexGuard<'a, T>,
    scope: MutexScope,
) -> (MutexGuard<'a, T>, Option<MutexPoison>) {
    match condvar.wait(guard) {
        Ok(guard) => (guard, None),
        Err(poisoned) => {
            let guard = poisoned.into_inner();
            mutex.clear_poison();
            (guard, Some(MutexPoison::new(scope)))
        }
    }
}

pub(super) fn wait_timeout_recovering<'a, T>(
    mutex: &'a Mutex<T>,
    condvar: &Condvar,
    guard: MutexGuard<'a, T>,
    timeout: Duration,
    scope: MutexScope,
) -> (MutexGuard<'a, T>, WaitTimeoutResult, Option<MutexPoison>) {
    match condvar.wait_timeout(guard, timeout) {
        Ok((guard, timeout_result)) => (guard, timeout_result, None),
        Err(poisoned) => {
            let (guard, timeout_result) = poisoned.into_inner();
            mutex.clear_poison();
            (
                guard,
                timeout_result,
                Some(MutexPoison::new(scope)),
            )
        }
    }
}

pub(super) fn wait_timeout_while_recovering<'a, T>(
    mutex: &'a Mutex<T>,
    condvar: &Condvar,
    guard: MutexGuard<'a, T>,
    timeout: Duration,
    condition: impl FnMut(&mut T) -> bool,
    scope: MutexScope,
) -> (MutexGuard<'a, T>, WaitTimeoutResult, Option<MutexPoison>) {
    match condvar.wait_timeout_while(guard, timeout, condition) {
        Ok((guard, timeout_result)) => (guard, timeout_result, None),
        Err(poisoned) => {
            let (guard, timeout_result) = poisoned.into_inner();
            mutex.clear_poison();
            (
                guard,
                timeout_result,
                Some(MutexPoison::new(scope)),
            )
        }
    }
}
