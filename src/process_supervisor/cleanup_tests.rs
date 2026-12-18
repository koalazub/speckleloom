use super::*;

fn recording(
    phase: capture_protocol::wire::RecordingPhase,
    finalized: bool,
) -> capture_protocol::RecordingDiagnostics {
    capture_protocol::RecordingDiagnostics {
        phase: Some(phase),
        path: Some("owned-synthetic-fixture.mcap".into()),
        bytes_written: Some(4096),
        events_written: Some(23),
        triggers_written: Some(2),
        queue_bytes: Some(128),
        finalized,
        error: None,
        error_category: None,
        outcome: capture_protocol::wire::RecordingOutcome::Unknown,
        raw_evidence: Default::default(),
        derived_mcap: Default::default(),
    }
}

#[test]
fn forced_cleanup_retains_counts_without_promoting_flushing_to_success() {
    let mut state = recording(capture_protocol::wire::RecordingPhase::Flushing, false);
    fail_unconfirmed_recording_state(&mut state);
    assert_eq!(
        state.phase,
        Some(capture_protocol::wire::RecordingPhase::Failed)
    );
    assert_eq!(
        state.outcome,
        capture_protocol::wire::RecordingOutcome::AbortedIncomplete
    );
    assert!(!state.finalized);
    assert_eq!(state.events_written, Some(23));
    assert_eq!(state.triggers_written, Some(2));
    assert_eq!(state.queue_bytes, Some(128));
    assert!(
        state
            .error
            .as_deref()
            .expect("cleanup test operation")
            .contains("incomplete or unconfirmed")
    );
}

#[test]
fn camera_cleanup_failure_preserves_an_already_acknowledged_recording() {
    let mut state = recording(capture_protocol::wire::RecordingPhase::Completed, true);
    let acknowledged = state.clone();
    fail_unconfirmed_recording_state(&mut state);
    assert_eq!(state, acknowledged);
}

#[test]
fn phase_without_a_finalization_receipt_is_not_success() {
    let mut state = recording(capture_protocol::wire::RecordingPhase::Completed, false);
    fail_unconfirmed_recording_state(&mut state);
    assert_eq!(
        state.phase,
        Some(capture_protocol::wire::RecordingPhase::Failed)
    );
    assert_eq!(
        state.outcome,
        capture_protocol::wire::RecordingOutcome::AbortedIncomplete
    );
    assert!(!state.finalized);
}
