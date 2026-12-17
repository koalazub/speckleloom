use super::observation::{SessionLifecycle, SessionObservation};
use super::{CommandState, ControlDeliveryFailure};
use crate::process_supervisor::{Phase, Snapshot};

fn session_lifecycle(phase: &Phase) -> SessionLifecycle {
    match phase {
        Phase::Idle => SessionLifecycle::Idle,
        Phase::Starting => SessionLifecycle::Starting,
        Phase::Running => SessionLifecycle::Running,
        Phase::Stopping => SessionLifecycle::Stopping,
        Phase::Completed => SessionLifecycle::Completed,
        Phase::Error => SessionLifecycle::Error,
    }
}

fn observe_snapshot(snapshot: &Snapshot) -> SessionObservation<'_> {
    SessionObservation {
        source: snapshot.source,
        phase: session_lifecycle(&snapshot.phase),
        incoming_generation: snapshot
            .configuration_state
            .as_ref()
            .map(|state| state.session_generation),
        message: &snapshot.message,
        session_errors_empty: snapshot.session_errors.is_empty(),
        diagnostics: snapshot.diagnostics.as_ref(),
        hot_pixel_calibration: &snapshot.hot_pixel_calibration,
    }
}

impl CommandState {
    #[cfg(test)]
    pub fn reconcile(&mut self, snapshot: &Snapshot) {
        self.reconcile_with_delivery(snapshot, None);
    }

    pub fn reconcile_with_delivery(
        &mut self,
        snapshot: &Snapshot,
        failure: Option<&ControlDeliveryFailure>,
    ) {
        self.observe_session(observe_snapshot(snapshot), failure);
    }
}
