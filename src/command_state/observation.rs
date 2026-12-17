use crate::capture_protocol::{Diagnostics, Source};
use app_service_core::SessionLifecycle as CoreSessionLifecycle;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SessionLifecycle {
    Idle,
    Starting,
    Running,
    Stopping,
    Completed,
    Error,
}

impl SessionLifecycle {
    pub(super) const fn to_core(self) -> CoreSessionLifecycle {
        match self {
            Self::Idle => CoreSessionLifecycle::Detached,
            Self::Starting => CoreSessionLifecycle::Starting,
            Self::Running => CoreSessionLifecycle::Running,
            Self::Stopping => CoreSessionLifecycle::Stopping,
            Self::Completed => CoreSessionLifecycle::Completed,
            Self::Error => CoreSessionLifecycle::Failed,
        }
    }

    pub(super) fn is_terminal(self) -> bool {
        self.to_core().is_terminal()
    }

    pub(super) fn is_running(self) -> bool {
        self.to_core().is_running()
    }
}

pub(super) struct SessionObservation<'a> {
    pub(super) source: Option<Source>,
    pub(super) phase: SessionLifecycle,
    pub(super) incoming_generation: Option<u64>,
    pub(super) message: &'a str,
    pub(super) session_errors_empty: bool,
    pub(super) diagnostics: Option<&'a Diagnostics>,
    pub(super) hot_pixel_calibration:
        &'a crate::process_supervisor::HotPixelCalibrationState,
}
