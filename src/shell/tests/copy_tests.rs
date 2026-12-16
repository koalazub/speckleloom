use super::{
    Snapshot, recording_context_summary, recording_file_size_bytes, session_details_label,
};
use crate::capture_protocol::wire::RecordingPhase;
use crate::recording_presentation::recording_summary;
use native_stream_types::recording_context::RecordingIntent;

#[test]
fn recording_and_details_copy_stay_short_and_actionable() {
    assert_eq!(
        recording_summary(Some(RecordingPhase::Idle)),
        "Not recording"
    );
    assert_eq!(
        recording_summary(Some(RecordingPhase::Recording)),
        "Recording"
    );
    assert_eq!(
        recording_summary(Some(RecordingPhase::Flushing)),
        "Saving recording…"
    );
    assert_eq!(
        recording_summary(Some(RecordingPhase::Completed)),
        "Recording saved"
    );
    assert_eq!(
        recording_summary(Some(RecordingPhase::Failed)),
        "Recording failed"
    );
    assert_eq!(session_details_label(false), "Show Details");
    assert_eq!(session_details_label(true), "Hide Details");
}

#[test]
fn recording_details_summary_names_the_next_context_once() {
    let mut snapshot = Snapshot::default();
    assert_eq!(
        recording_context_summary(&snapshot),
        "Next recording: bench capture."
    );
    snapshot.recording_context.intent = RecordingIntent::ResearchDeclared;
    assert_eq!(
        recording_context_summary(&snapshot),
        "Next recording: research (operator-declared)."
    );
    snapshot.recording_context_locked = true;
    assert_eq!(
        recording_context_summary(&snapshot),
        "Context frozen for this recording."
    );
}

#[test]
fn recording_file_size_stays_unknown_until_bytes_are_reported() {
    fn snapshot_with_bytes(bytes: Option<u64>, output_bytes: u64) -> Snapshot {
        Snapshot {
            output_bytes,
            diagnostics: Some(crate::capture_protocol::Diagnostics {
                acquisition: crate::capture_protocol::AcquisitionDiagnostics {
                    sensor_clock_us: None,
                    total_events: None,
                    positive_events: None,
                    negative_events: None,
                    total_rate_hz: None,
                    positive_rate_hz: None,
                    negative_rate_hz: None,
                    backlog: None,
                    dropped_packets: None,
                    dropped_packets_available: false,
                    delivery_latency_ms: None,
                    driver_status_available: false,
                    representative_window: None,
                },
                recording: crate::capture_protocol::RecordingDiagnostics {
                    phase: Some(RecordingPhase::Recording),
                    path: None,
                    bytes_written: bytes,
                    events_written: None,
                    triggers_written: None,
                    queue_bytes: None,
                    finalized: false,
                    error: None,
                    outcome: crate::capture_protocol::wire::RecordingOutcome::Unknown,
                    raw_evidence: Default::default(),
                    derived_mcap: Default::default(),
                },
                preview: crate::capture_protocol::PreviewDiagnostics {
                    sequence: None,
                    fps: None,
                    accumulation_ms: None,
                    paused: false,
                    skipped_batches: None,
                    processing_ms: None,
                    display_adjustment: None,
                },
                visualization: crate::capture_protocol::VisualizationDiagnostics {
                    phase: None,
                    sampled_events: None,
                    skipped_batches: None,
                    queue_bytes: None,
                    error: None,
                },
                session_generation: 1,
                diagnostic_sequence: 1,
                piezo: Default::default(),
            }),
            ..Snapshot::default()
        }
    }

    let unknown = Snapshot {
        output_bytes: 999,
        ..Snapshot::default()
    };
    assert_eq!(
        recording_file_size_bytes(&unknown, Some(RecordingPhase::Recording), true),
        None
    );
    assert_eq!(
        recording_file_size_bytes(&unknown, Some(RecordingPhase::Completed), false),
        None
    );
    assert_eq!(
        recording_file_size_bytes(&unknown, Some(RecordingPhase::Completed), true),
        Some(999)
    );
    assert_eq!(
        recording_file_size_bytes(
            &snapshot_with_bytes(Some(0), 999),
            Some(RecordingPhase::Recording),
            true
        ),
        Some(0)
    );
    assert_eq!(
        recording_file_size_bytes(
            &snapshot_with_bytes(Some(1_536), 999),
            Some(RecordingPhase::Recording),
            true
        ),
        Some(1_536)
    );
}
