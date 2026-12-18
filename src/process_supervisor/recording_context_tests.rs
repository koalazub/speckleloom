use super::*;
use crate::capture_protocol::{
    recording_context::{ContextValue, LoadingMode, RecordingIntent},
    wire,
};
use std::sync::Barrier;

fn diagnostics(phase: wire::RecordingPhase, path: Option<&str>, finalized: bool) -> Diagnostics {
    let mut builder = flatbuffers::FlatBufferBuilder::new();
    let path = path.map(|path| builder.create_string(path));
    let recording = wire::RecordingDiagnostics::create(
        &mut builder,
        &wire::RecordingDiagnosticsArgs {
            phase: phase.into(),
            path,
            finalized,
            ..Default::default()
        },
    );
    let diagnostics = wire::Diagnostics::create(
        &mut builder,
        &wire::DiagnosticsArgs {
            recording: Some(recording),
            ..Default::default()
        },
    );
    let envelope = wire::Envelope::create(
        &mut builder,
        &wire::EnvelopeArgs {
            version: 1,
            payload_type: wire::Payload::Diagnostics,
            payload: Some(diagnostics.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    let capture_protocol::Message::Diagnostics(diagnostics) =
        capture_protocol::decode_size_prefixed(builder.finished_data(), &mut 0)
            .expect("recording context test operation")
    else {
        panic!("expected diagnostics");
    };
    *diagnostics
}

fn ready() -> (Supervisor, Receiver<Control>) {
    let supervisor = Supervisor::new();
    let receiver = supervisor.install_test_control_channel(Snapshot {
        phase: Phase::Running,
        source: Some(capture_protocol::Source::Synthetic),
        diagnostics: Some(diagnostics(wire::RecordingPhase::Idle, None, false)),
        ..Default::default()
    });
    (supervisor, receiver)
}

fn context(sample: &str) -> RecordingContext {
    RecordingContext {
        intent: RecordingIntent::ResearchDeclared,
        loading_mode: LoadingMode::Shear,
        skin_sample: ContextValue::Known(sample.into()),
        ..Default::default()
    }
}

fn queued_context(receiver: &Receiver<Control>) -> RecordingContext {
    let Control::StartRecording(bytes) = receiver
        .try_recv()
        .expect("recording context test operation")
    else {
        panic!("expected typed recording admission");
    };
    let envelope =
        wire::size_prefixed_root_as_envelope(&bytes).expect("recording context test operation");
    let command = envelope
        .payload_as_command()
        .expect("recording context test operation");
    assert_eq!(command.kind(), wire::CommandKind::StartRecording);
    recording_context::command_context(command).expect("recording context test operation")
}

fn accept_diagnostics(supervisor: &Supervisor, diagnostics: Diagnostics) {
    let mut snapshot = supervisor
        .inner
        .lock()
        .expect("recording context test operation");
    reconcile_recording_context(&mut snapshot, &diagnostics.recording);
    snapshot.diagnostics = Some(diagnostics);
}

#[test]
fn recording_context_is_frozen_by_generic_start_until_matching_finalization() {
    let (supervisor, receiver) = ready();
    let first = context("sample α");
    supervisor
        .update_recording_context(first.clone())
        .expect("recording context test operation");
    supervisor
        .command(UiCommand::StartRecording, "first.mcap".into(), 50)
        .expect("recording context test operation");
    assert_eq!(queued_context(&receiver), first);
    assert!(supervisor.snapshot().recording_context_locked);
    assert!(
        supervisor
            .update_recording_context(context("second"))
            .is_err()
    );
    assert!(
        supervisor
            .start_recording("second.mcap".into(), 50)
            .is_err()
    );
    for diagnostics in [
        diagnostics(wire::RecordingPhase::Idle, None, false),
        diagnostics(wire::RecordingPhase::Completed, Some("old.mcap"), true),
        diagnostics(wire::RecordingPhase::Completed, Some("first.mcap"), false),
        diagnostics(wire::RecordingPhase::Flushing, Some("first.mcap"), false),
    ] {
        accept_diagnostics(&supervisor, diagnostics);
        assert!(supervisor.snapshot().recording_context_locked);
        assert!(recording_locked(&supervisor.snapshot()));
    }
    accept_diagnostics(
        &supervisor,
        diagnostics(wire::RecordingPhase::Completed, Some("first.mcap"), true),
    );
    assert!(!supervisor.snapshot().recording_context_locked);
    let second = context("sample β");
    supervisor
        .update_recording_context(second.clone())
        .expect("recording context test operation");
    assert_eq!(supervisor.snapshot().recorded_context, Some(first));
    assert!(supervisor.start_recording("first.mcap".into(), 50).is_err());
    supervisor
        .start_recording("second.mcap".into(), 50)
        .expect("recording context test operation");
    assert_eq!(queued_context(&receiver), second);
}

#[test]
fn recording_context_queue_failure_and_validation_leave_draft_editable() {
    let (supervisor, receiver) = ready();
    for _ in 0..8 {
        supervisor
            .command(UiCommand::PausePreview, String::new(), 0)
            .expect("recording context test operation");
    }
    assert!(supervisor.start_recording("full.mcap".into(), 50).is_err());
    assert!(!supervisor.snapshot().recording_context_locked);
    assert!(supervisor.snapshot().recorded_context.is_none());
    assert!(supervisor.update_recording_context(context("\0")).is_err());
    assert_eq!(
        supervisor.snapshot().recording_context,
        RecordingContext::default()
    );
    supervisor
        .update_recording_context(context("editable"))
        .expect("recording context test operation");
    receiver
        .try_recv()
        .expect("recording context test operation");
    for invalid in ["", "bad\npath", &"x".repeat(4097)] {
        assert!(supervisor.start_recording(invalid.into(), 50).is_err());
        assert!(!supervisor.snapshot().recording_context_locked);
    }
    supervisor
        .start_recording("valid.mcap".into(), 50)
        .expect("recording context test operation");
    assert!(supervisor.snapshot().recording_context_locked);
}

#[test]
fn recording_context_start_excludes_configuration_and_failed_or_replay_state() {
    for state in [
        "configuration",
        "reopen",
        "failed",
        "replay",
        "unknown",
        "unknown_source",
        "camera_not_ready",
    ] {
        let (supervisor, _receiver) = ready();
        {
            let mut snapshot = supervisor
                .inner
                .lock()
                .expect("recording context test operation");
            match state {
                "configuration" => snapshot.pending_configuration_request = Some((1, 2)),
                "reopen" => snapshot.pending_camera_reopen = true,
                "failed" => {
                    snapshot
                        .diagnostics
                        .as_mut()
                        .expect("recording context test operation")
                        .recording
                        .phase = Some(wire::RecordingPhase::Failed)
                }
                "replay" => snapshot.source = Some(capture_protocol::Source::Replay),
                "unknown" => snapshot.diagnostics = None,
                "unknown_source" => snapshot.source = None,
                "camera_not_ready" => snapshot.source = Some(capture_protocol::Source::Camera),
                _ => unreachable!(),
            }
        }
        assert!(
            supervisor
                .start_recording("blocked.mcap".into(), 50)
                .is_err(),
            "{state}"
        );
        assert!(supervisor.snapshot().recorded_context.is_none());
    }
}

#[test]
fn recording_context_disconnected_control_does_not_freeze_the_draft() {
    let (supervisor, receiver) = ready();
    drop(receiver);
    assert_eq!(
        supervisor
            .start_recording("disconnected.mcap".into(), 50)
            .unwrap_err(),
        "capture control is disconnected"
    );
    let snapshot = supervisor.snapshot();
    assert!(!snapshot.recording_context_locked);
    assert!(snapshot.recorded_context.is_none());
    assert!(snapshot.recorded_context_path.is_none());
    supervisor
        .update_recording_context(context("still editable"))
        .expect("recording context test operation");
}

#[test]
fn recording_context_update_racing_start_has_one_atomic_snapshot() {
    let (supervisor, receiver) = ready();
    let first = context("before");
    let second = context("racing edit");
    supervisor
        .update_recording_context(first.clone())
        .expect("recording context test operation");
    let barrier = Barrier::new(2);
    let updated = thread::scope(|scope| {
        let edit = scope.spawn(|| {
            barrier.wait();
            supervisor.update_recording_context(second.clone())
        });
        barrier.wait();
        supervisor
            .start_recording("atomic.mcap".into(), 50)
            .expect("recording context test operation");
        edit.join()
            .expect("recording context test operation")
            .is_ok()
    });
    let frozen = if updated { second } else { first };
    assert_eq!(queued_context(&receiver), frozen);
    let snapshot = supervisor.snapshot();
    assert_eq!(snapshot.recording_context, frozen);
    assert_eq!(snapshot.recorded_context, Some(frozen));
    assert!(snapshot.recording_context_locked);
}
