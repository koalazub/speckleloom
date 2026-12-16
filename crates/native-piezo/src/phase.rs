use std::sync::{Mutex, MutexGuard};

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
                | (Self::Connecting { .. }, Self::Failed { .. })
                | (Self::Streaming { .. }, Self::Failed { .. })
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
}

impl PiezoControl {
    pub(crate) fn active(phase: PiezoPhase) -> Self {
        Self {
            lifecycle: Mutex::new(PiezoLifecycle::Active(phase)),
            last_error: Mutex::new(None),
        }
    }

    fn lock(&self) -> MutexGuard<'_, PiezoLifecycle> {
        self.lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn phase(&self) -> PiezoPhase {
        self.lock().phase().clone()
    }

    pub(crate) fn transition(&self, next: PiezoPhase) -> Result<(), String> {
        let mut lifecycle = self.lock();
        lifecycle.phase_mut().transition(next)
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
