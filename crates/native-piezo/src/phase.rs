use std::sync::{Mutex, MutexGuard};

pub use native_acquisition::{PiezoPhase, PiezoTransitionError};

use crate::PiezoWake;

pub(crate) fn port_label(phase: &PiezoPhase) -> String {
    match phase {
        PiezoPhase::Connecting { port }
        | PiezoPhase::Streaming { port }
        | PiezoPhase::Failed { port, .. } => port.clone(),
        PiezoPhase::Absent => "auto".into(),
    }
}

enum PiezoLifecycle {
    Active(PiezoPhase),
    Stopping(PiezoPhase),
}

impl PiezoLifecycle {
    fn phase(&self) -> &PiezoPhase {
        match self {
            Self::Active(phase) | Self::Stopping(phase) => phase,
        }
    }

    fn phase_mut(&mut self) -> &mut PiezoPhase {
        match self {
            Self::Active(phase) | Self::Stopping(phase) => phase,
        }
    }
}

pub(crate) struct PiezoControl {
    lifecycle: Mutex<PiezoLifecycle>,
    last_error: Mutex<Option<String>>,
    wake: Option<PiezoWake>,
}

impl PiezoControl {
    #[cfg(test)]
    pub(crate) fn active(phase: PiezoPhase) -> Self {
        Self::active_with_wake(phase, None)
    }

    pub(crate) fn active_with_wake(phase: PiezoPhase, wake: Option<PiezoWake>) -> Self {
        Self {
            lifecycle: Mutex::new(PiezoLifecycle::Active(phase)),
            last_error: Mutex::new(None),
            wake,
        }
    }

    fn lock(&self) -> MutexGuard<'_, PiezoLifecycle> {
        match self.lifecycle.lock() {
            Ok(lifecycle) => lifecycle,
            Err(poisoned) => {
                let mut lifecycle = poisoned.into_inner();
                *lifecycle = PiezoLifecycle::Active(PiezoPhase::Failed {
                    port: "auto".to_owned(),
                    message: "piezo lifecycle lock was poisoned".to_owned(),
                });
                lifecycle
            }
        }
    }

    pub(crate) fn notify_wake(&self) {
        if let Some(wake) = self.wake.as_ref() {
            wake();
        }
    }

    pub(crate) fn phase(&self) -> PiezoPhase {
        self.lock().phase().clone()
    }

    pub(crate) fn transition(&self, next: PiezoPhase) -> Result<(), PiezoTransitionError> {
        let mut lifecycle = self.lock();
        lifecycle.phase_mut().transition(next)?;
        drop(lifecycle);
        self.notify_wake();
        Ok(())
    }

    pub(crate) fn try_start_transition(
        &self,
        next: PiezoPhase,
    ) -> Result<(), PiezoTransitionError> {
        self.transition(next)
    }

    pub(crate) fn record_error(&self, message: String) {
        let mut last_error = match self.last_error.lock() {
            Ok(last_error) => last_error,
            Err(poisoned) => poisoned.into_inner(),
        };
        if last_error.is_none() {
            *last_error = Some(message);
        }
    }

    pub(crate) fn latch_failure(
        &self,
        port: &str,
        message: String,
    ) -> Result<(), PiezoTransitionError> {
        self.record_error(message.clone());
        if matches!(self.phase(), PiezoPhase::Failed { .. }) {
            return Ok(());
        }
        self.transition(PiezoPhase::Failed {
            port: port.to_owned(),
            message,
        })
    }

    pub(crate) fn last_error(&self) -> Option<String> {
        match self.last_error.lock() {
            Ok(last_error) => last_error.clone(),
            Err(poisoned) => {
                let mut last_error = poisoned.into_inner();
                if last_error.is_none() {
                    *last_error = Some("piezo error lock was poisoned".to_owned());
                }
                last_error.clone()
            }
        }
    }

    pub(crate) fn request_stop(&self) {
        let mut lifecycle = self.lock();
        if let PiezoLifecycle::Active(_) = &*lifecycle {
            let phase = lifecycle.phase().clone();
            *lifecycle = PiezoLifecycle::Stopping(phase);
        }
    }

    pub(crate) fn is_stop_requested(&self) -> bool {
        matches!(&*self.lock(), PiezoLifecycle::Stopping(_))
    }
}
