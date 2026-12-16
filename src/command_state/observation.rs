use crate::capture_protocol::{Diagnostics, Source};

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
    pub(super) fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Error)
    }
}

pub(super) struct SessionObservation<'a> {
    pub(super) source: Option<Source>,
    pub(super) phase: SessionLifecycle,
    pub(super) incoming_generation: Option<u64>,
    pub(super) message: &'a str,
    pub(super) session_errors_empty: bool,
    pub(super) diagnostics: Option<&'a Diagnostics>,
}
