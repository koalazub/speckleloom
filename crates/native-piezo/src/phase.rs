use std::sync::{Mutex, MutexGuard};

use crate::PiezoWake;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PiezoPhase {
    Absent,
    Connecting { port: String },
    Streaming { port: String },
    Failed { port: String, message: String },
}

impl PiezoPhase {
    pub(crate) fn transition(&mut self, next: Self) -> Result<(), String> {
        let allowed = matches!(
            (&*self, &next),
            (Self::Absent, Self::Connecting { .. })
                | (Self::Connecting { .. }, Self::Streaming { .. })
                | (
                    Self::Absent | Self::Connecting { .. } | Self::Streaming { .. },
                    Self::Failed { .. }
                )
                | (_, Self::Absent)
        );
        if allowed {
            *self = next;
            Ok(())
        } else {
            Err(format!(
                "invalid piezo phase transition from {self:?} to {next:?}"
            ))
        }
    }

    pub(crate) fn port_label(&self) -> String {
        match self {
            Self::Connecting { port } | Self::Streaming { port } | Self::Failed { port, .. } => {
                port.clone()
            }
            Self::Absent => "auto".into(),
        }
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
        self.lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn notify_wake(&self) {
        if let Some(wake) = self.wake.as_ref() {
            wake();
        }
    }

    pub(crate) fn phase(&self) -> PiezoPhase {
        self.lock().phase().clone()
    }

    pub(crate) fn transition(&self, next: PiezoPhase) -> Result<(), String> {
        let mut lifecycle = self.lock();
        lifecycle.phase_mut().transition(next)?;
        drop(lifecycle);
        self.notify_wake();
        Ok(())
    }

    pub(crate) fn try_start_transition(&self, next: PiezoPhase) -> Result<(), String> {
        self.transition(next)
    }

    pub(crate) fn record_error(&self, message: String) {
        let mut last_error = self
            .last_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if last_error.is_none() {
            *last_error = Some(message);
        }
    }

    pub(crate) fn latch_failure(&self, port: &str, message: String) -> Result<(), String> {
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
        self.last_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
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
