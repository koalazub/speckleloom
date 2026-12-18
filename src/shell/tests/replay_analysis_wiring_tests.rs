use super::{
    replay_analysis_failure, replay_completion, replay_completion_status, replay_worker_arguments,
};
use crate::{
    capture_protocol::Source,
    process_supervisor::{Phase, Snapshot},
    session_diagnostics::{DiagnosticCategory, SessionDiagnostic},
};
use gpui::TestAppContext;
use std::path::Path;

#[gpui::test]
fn replay_launch_arguments_and_terminal_errors_follow_the_analysis_contract(
    _cx: &mut TestAppContext,
) {
    assert_eq!(
        replay_worker_arguments(
            Path::new("/captures/replay with spaces 事件.mcap"),
            25,
            120,
            crate::replay_selection::PlaybackSelection::Empty,
            false,
        ),
        vec![
            "replay".to_owned(),
            "--input".to_owned(),
            "/captures/replay with spaces 事件.mcap".to_owned(),
            "--accumulation-ms".to_owned(),
            "25".to_owned(),
            "--preview-fps".to_owned(),
            "120".to_owned(),
        ]
    );
    assert_eq!(
        replay_worker_arguments(
            Path::new("/captures/selection.mcap"),
            25,
            120,
            crate::replay_selection::PlaybackSelection::Committed(
                crate::replay_selection::SensorTimeRange::new(1_000, 2_000)
                    .expect("valid replay sensor range"),
            ),
            true,
        ),
        vec![
            "replay".to_owned(),
            "--input".to_owned(),
            "/captures/selection.mcap".to_owned(),
            "--accumulation-ms".to_owned(),
            "25".to_owned(),
            "--preview-fps".to_owned(),
            "120".to_owned(),
            "--playback-start-us".to_owned(),
            "1000".to_owned(),
            "--playback-end-us-exclusive".to_owned(),
            "2000".to_owned(),
            "--playback-loop".to_owned(),
        ]
    );

    let failed = Snapshot {
        phase: Phase::Error,
        message: "worker failure".into(),
        stderr: "  traceback details  ".into(),
        ..Snapshot::default()
    };
    assert_eq!(
        replay_analysis_failure(Source::Replay, &failed),
        Some("worker failure".into())
    );
    assert_eq!(replay_analysis_failure(Source::Camera, &failed), None);

    let diagnostic = SessionDiagnostic::from_category(
        DiagnosticCategory::ReplayWorker,
        "MCAP decoder rejected the recording",
    );
    let typed_failure = Snapshot {
        phase: Phase::Error,
        message: "MCAP decoder rejected the recording".into(),
        stderr: "MCAP decoder rejected the recording".into(),
        session_errors: vec![diagnostic.clone()],
        ..Snapshot::default()
    };
    let presentation = replay_analysis_failure(Source::Replay, &typed_failure)
        .expect("replay analysis failure presentation");
    assert_eq!(presentation, diagnostic.copy_text());
    assert_eq!(
        presentation
            .matches("MCAP decoder rejected the recording")
            .count(),
        1
    );

    let natural_exit = Snapshot {
        phase: Phase::Completed,
        completion_reason: Some(crate::process_supervisor::CompletionReason::NaturalEnd),
        message: "Completed".into(),
        ..Snapshot::default()
    };
    assert_eq!(replay_analysis_failure(Source::Replay, &natural_exit), None);
    let intentional_exit = Snapshot {
        phase: Phase::Completed,
        completion_reason: Some(crate::process_supervisor::CompletionReason::OperatorStop),
        message: "Completed. Output flushed and process reaped.".into(),
        stderr: "normal shutdown".into(),
        ..Snapshot::default()
    };
    assert_eq!(
        replay_analysis_failure(Source::Replay, &intentional_exit),
        None
    );
}

#[test]
fn replay_completion_reasons_keep_natural_eof_out_of_the_failure_path() {
    use crate::process_supervisor::CompletionReason;
    use crate::replay_selection::ReplayCompletion;

    assert_eq!(
        replay_completion(Some(CompletionReason::NaturalEnd)),
        ReplayCompletion::NaturalEnd
    );
    assert_eq!(
        replay_completion(Some(CompletionReason::OperatorStop)),
        ReplayCompletion::OperatorStop
    );
    assert_eq!(
        replay_completion(Some(CompletionReason::Failed)),
        ReplayCompletion::Failure
    );
    assert_eq!(replay_completion(None), ReplayCompletion::Failure);
    assert_eq!(
        replay_completion_status(ReplayCompletion::NaturalEnd),
        "Replay finished. Replay from Start to watch it again."
    );
    assert_eq!(
        replay_completion_status(ReplayCompletion::OperatorStop),
        "Replay stopped. Replay from Start to watch it again."
    );
    assert_ne!(
        replay_completion_status(ReplayCompletion::NaturalEnd),
        replay_completion_status(ReplayCompletion::OperatorStop)
    );
}
