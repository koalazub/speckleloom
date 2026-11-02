#[allow(dead_code)]
#[path = "../src/replay_worker_protocol.rs"]
mod protocol;

use std::{
    io::{BufReader, Write},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

use event_filters::FilterSpec;
use native_replay::fixture::{FixtureConfig, write_fixture};
use protocol::{
    ReplayCommand, ReplayOperation, VisualizationSettings, WorkerMessage,
    wire::{ClipExportMode, CommandKind},
};

const TEST_TIMEOUT: Duration = Duration::from_secs(10);

struct WorkerProcess {
    child: Child,
    stdin: Option<ChildStdin>,
    messages: Receiver<WorkerMessage>,
    reader: thread::JoinHandle<()>,
}

impl WorkerProcess {
    fn spawn(path: &std::path::Path, fps: f64) -> Self {
        Self::spawn_with_args([
            "replay",
            "--input",
            path.to_str().expect("utf8 path"),
            "--accumulation-ms",
            "50",
            "--preview-fps",
            &fps.to_string(),
        ])
    }

    fn spawn_synthetic(fps: f64) -> Self {
        Self::spawn_with_args([
            "synthetic",
            "--accumulation-ms",
            "20",
            "--preview-fps",
            &fps.to_string(),
        ])
    }

    fn spawn_with_args<'a>(arguments: impl IntoIterator<Item = &'a str>) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_capture_replay"))
            .args(arguments)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn capture_replay");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("stdout");
        let (sender, messages) = mpsc::channel();
        let reader = thread::spawn(move || {
            let mut stdout = BufReader::new(stdout);
            loop {
                match protocol::read_packet(&mut stdout) {
                    Ok(Some(bytes)) => {
                        let message =
                            protocol::decode_worker_message(&bytes).expect("worker packet");
                        if sender.send(message).is_err() {
                            return;
                        }
                    }
                    Ok(None) => return,
                    Err(error) => panic!("worker output failed: {error}"),
                }
            }
        });
        Self {
            child,
            stdin,
            messages,
            reader,
        }
    }

    fn send(&mut self, packet: &[u8]) {
        let stdin = self.stdin.as_mut().expect("stdin open");
        stdin.write_all(packet).expect("write packet");
        stdin.flush().expect("flush packet");
    }

    fn next(&self) -> WorkerMessage {
        self.messages
            .recv_timeout(TEST_TIMEOUT)
            .expect("worker message")
    }

    fn wait_for(&self, predicate: impl Fn(&WorkerMessage) -> bool) -> WorkerMessage {
        let started = Instant::now();
        loop {
            let message = self
                .messages
                .recv_timeout(TEST_TIMEOUT)
                .unwrap_or_else(|error| panic!("worker message timeout: {error}"));
            if predicate(&message) {
                return message;
            }
            assert!(
                started.elapsed() < TEST_TIMEOUT,
                "wait_for exceeded test timeout"
            );
        }
    }

    fn shutdown(mut self) -> (Option<String>, u64, bool) {
        self.send(&protocol::encode_command(CommandKind::Shutdown));
        let finished = self.wait_for(|message| matches!(message, WorkerMessage::Finished { .. }));
        let WorkerMessage::Finished {
            total_events,
            error,
            ..
        } = finished
        else {
            unreachable!()
        };
        drop(self.stdin.take());
        let status = self.child.wait().expect("wait for worker");
        self.reader.join().expect("reader thread");
        (error, total_events, status.success())
    }
}

fn fixture(
    path: &std::path::Path,
    events: u64,
    indexed: bool,
) -> native_replay::fixture::FixtureReport {
    write_fixture(
        path,
        &FixtureConfig {
            events,
            events_per_message: 1_000,
            trigger_interval_us: 5_000,
            start_us: 0,
            width: 320,
            height: 240,
            chunk_size_bytes: 64 * 1024,
            indexed,
            message_indexes: indexed,
            device_attachment: None,
        },
    )
    .expect("fixture")
}

fn assert_initial_messages(
    process: &WorkerProcess,
    expected_end_us: u64,
) -> (u64, protocol::DecodedReplaySnapshot) {
    let ready = process.next();
    let WorkerMessage::Ready {
        source,
        device,
        sensor_clock_us,
    } = ready
    else {
        panic!("expected Ready, got {ready:?}")
    };
    assert_eq!(source, protocol::wire::Source::Replay);
    assert!(device.is_none() || device.as_ref().is_some_and(|device| device.width == 320));
    assert_eq!(sensor_clock_us, 0);
    let replay_ready = process.next();
    let WorkerMessage::ReplayReady {
        generation,
        snapshot,
    } = replay_ready
    else {
        panic!("expected ReplayReady, got {replay_ready:?}")
    };
    let configuration = process.next();
    let WorkerMessage::Configuration {
        session_generation,
        apply_status,
        readback_mode,
        acknowledged_request_id,
        visualization,
        error,
        ..
    } = configuration
    else {
        panic!("expected Configuration, got {configuration:?}")
    };
    assert!(session_generation > 0);
    assert_eq!(apply_status, protocol::wire::ApplyStatus::NotRequested);
    assert_eq!(readback_mode, protocol::wire::ReadbackMode::Unavailable);
    assert_eq!(acknowledged_request_id, 0);
    assert_eq!(visualization.target_fps, 120);
    assert_eq!(visualization.accumulation_ms, 50);
    assert!(error.is_none());
    assert_eq!(generation, session_generation);
    assert_eq!(snapshot.start_us, 0);
    assert_eq!(snapshot.end_us_inclusive, expected_end_us);
    assert_eq!(snapshot.cursor_us, 0);
    assert!(snapshot.playing);
    assert_eq!(snapshot.width, 320);
    assert_eq!(snapshot.height, 240);
    assert!(snapshot.activity_bins == 0 || snapshot.activity_bins == 256);
    assert_eq!(snapshot.activity_on.len(), snapshot.activity_bins);
    assert_eq!(snapshot.activity_off.len(), snapshot.activity_bins);
    let diagnostics = process.next();
    let WorkerMessage::Diagnostics(diagnostics) = diagnostics else {
        panic!("expected Diagnostics, got {diagnostics:?}")
    };
    assert_eq!(diagnostics.total_events, Some(0));
    assert!(!diagnostics.preview_paused);
    (generation, snapshot)
}

fn frame_from(process: &WorkerProcess) -> protocol::WorkerMessage {
    process.wait_for(|message| matches!(message, WorkerMessage::Frame { .. }))
}

fn replay_command(
    generation: u64,
    request_id: u64,
    canonical: &std::path::Path,
    operation: ReplayOperation,
) -> ReplayCommand {
    ReplayCommand {
        generation,
        request_id,
        source_generation: generation,
        input_path: Some(canonical.to_str().expect("utf8 path").to_owned()),
        operation,
    }
}

fn send_command(
    process: &mut WorkerProcess,
    generation: u64,
    request_id: u64,
    canonical: &std::path::Path,
    operation: ReplayOperation,
) {
    process.send(&protocol::encode_replay_command(&replay_command(
        generation, request_id, canonical, operation,
    )));
}

fn send_replay(
    process: &mut WorkerProcess,
    generation: u64,
    request_id: u64,
    canonical: &std::path::Path,
    operation: ReplayOperation,
) -> (
    protocol::wire::ReplayAnalysisOutcomeKind,
    Option<protocol::DecodedReplaySnapshot>,
    Option<String>,
) {
    process.send(&protocol::encode_replay_command(&replay_command(
        generation, request_id, canonical, operation,
    )));
    let result = process.wait_for(|message| {
        matches!(
            message,
            WorkerMessage::ReplayResult { request_id: id, .. } if *id == request_id
        )
    });
    let WorkerMessage::ReplayResult {
        outcome,
        snapshot,
        message,
        ..
    } = result
    else {
        unreachable!()
    };
    (outcome, snapshot, message)
}

#[test]
fn indexed_fixture_ready_first_frame_and_exact_finished_count() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("indexed.mcap");
    let report = fixture(&path, 20_000, true);
    let process = WorkerProcess::spawn(&path, 120.0);
    let (generation, snapshot) = assert_initial_messages(&process, report.events - 1);
    assert!(generation > 0);
    assert_eq!(snapshot.next_step_target_us, Some(999));
    if snapshot.activity_bins == 256 {
        assert_eq!(
            snapshot
                .activity_on
                .iter()
                .map(|value| u64::from(*value))
                .sum::<u64>(),
            report.events / 2
        );
        assert_eq!(
            snapshot
                .activity_off
                .iter()
                .map(|value| u64::from(*value))
                .sum::<u64>(),
            report.events / 2
        );
    }
    let frame = frame_from(&process);
    let WorkerMessage::Frame {
        sequence,
        width,
        height,
        sensor_width,
        sensor_height,
        sensor_clock_us,
        pixels,
    } = frame
    else {
        unreachable!()
    };
    assert!(sequence >= 1);
    assert_eq!(sensor_width, 320);
    assert_eq!(sensor_height, 240);
    assert_eq!(pixels.len(), width as usize * height as usize);
    assert!(pixels.iter().all(|pixel| *pixel <= 2));
    assert!(sensor_clock_us > 0);
    let mut frames = 1_u64;
    let diagnostics = loop {
        let message = process.next();
        match message {
            WorkerMessage::Frame { .. } => {
                frames += 1;
            }
            WorkerMessage::Diagnostics(diagnostics)
                if diagnostics
                    .sensor_clock_us
                    .is_some_and(|clock| clock >= report.events - 1) =>
            {
                break diagnostics;
            }
            _ => {}
        }
    };
    assert_eq!(diagnostics.total_events, Some(report.events));
    assert!(
        frames <= 20,
        "expected at most 20 frames for a 20 ms replay at 120 fps, got {frames}"
    );
    let (error, total_events, success) = process.shutdown();
    assert!(error.is_none());
    assert_eq!(total_events, report.events);
    assert!(success);
}

#[test]
fn seek_step_pause_resume_and_typed_rejections() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("controls.mcap");
    let report = fixture(&path, 10_000, true);
    let canonical = std::fs::canonicalize(&path).expect("canonical path");
    let mut process = WorkerProcess::spawn(&path, 120.0);
    let (generation, snapshot) = assert_initial_messages(&process, report.events - 1);
    assert_eq!(snapshot.next_step_target_us, Some(999));
    send_command(
        &mut process,
        generation,
        1,
        &canonical,
        ReplayOperation::SetPlayback { playing: false },
    );
    let pause_playback = process
        .wait_for(|message| matches!(message, WorkerMessage::ReplayResult { request_id: 1, .. }));
    let WorkerMessage::ReplayResult {
        outcome,
        snapshot: Some(paused_initial),
        ..
    } = pause_playback
    else {
        panic!("expected applied pause result, got {pause_playback:?}")
    };
    assert_eq!(outcome, protocol::wire::ReplayAnalysisOutcomeKind::Applied);
    assert!(!paused_initial.playing);
    send_command(
        &mut process,
        generation,
        2,
        &canonical,
        ReplayOperation::Seek {
            sensor_time_us: 5_500,
        },
    );
    let seek = process
        .wait_for(|message| matches!(message, WorkerMessage::ReplayResult { request_id: 2, .. }));
    let WorkerMessage::ReplayResult {
        request_id,
        outcome,
        temporal_state_reset,
        snapshot: Some(snapshot),
        ..
    } = seek
    else {
        panic!("expected applied seek result, got {seek:?}")
    };
    assert_eq!(request_id, 2);
    assert_eq!(outcome, protocol::wire::ReplayAnalysisOutcomeKind::Applied);
    assert!(temporal_state_reset);
    assert_eq!(snapshot.cursor_us, 5_500);
    let seek_frame = frame_from(&process);
    let WorkerMessage::Frame {
        sensor_clock_us: seek_clock,
        ..
    } = seek_frame
    else {
        unreachable!()
    };
    assert!(seek_clock >= 5_500);
    let next_target = snapshot.next_step_target_us.expect("next step target");
    send_command(
        &mut process,
        generation,
        3,
        &canonical,
        ReplayOperation::StepForward {
            from_sensor_time_us: 5_500,
            to_sensor_time_us: next_target,
        },
    );
    let step_forward = process
        .wait_for(|message| matches!(message, WorkerMessage::ReplayResult { request_id: 3, .. }));
    let WorkerMessage::ReplayResult {
        outcome,
        snapshot: Some(forward_snapshot),
        message,
        ..
    } = step_forward
    else {
        panic!("step forward rejected: {step_forward:?}")
    };
    assert_eq!(
        outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied,
        "{message:?}"
    );
    assert_eq!(forward_snapshot.cursor_us, next_target);
    let previous_target = forward_snapshot
        .previous_step_target_us
        .expect("previous step target");
    send_command(
        &mut process,
        generation,
        4,
        &canonical,
        ReplayOperation::StepBackward {
            from_sensor_time_us: next_target,
            to_sensor_time_us: previous_target,
        },
    );
    let step_backward = process
        .wait_for(|message| matches!(message, WorkerMessage::ReplayResult { request_id: 4, .. }));
    let WorkerMessage::ReplayResult {
        outcome,
        snapshot: Some(back_snapshot),
        ..
    } = step_backward
    else {
        unreachable!()
    };
    assert_eq!(outcome, protocol::wire::ReplayAnalysisOutcomeKind::Applied);
    assert_eq!(back_snapshot.cursor_us, previous_target);
    assert!(!back_snapshot.playing);
    process.send(&protocol::encode_command(CommandKind::PausePreview));
    process.wait_for(|message| {
        matches!(
            message,
            WorkerMessage::Diagnostics(diagnostics) if diagnostics.preview_paused
        )
    });
    process.send(&protocol::encode_command(CommandKind::ResumePreview));
    process.wait_for(|message| {
        matches!(
            message,
            WorkerMessage::Diagnostics(diagnostics) if !diagnostics.preview_paused
        )
    });
    process.send(&protocol::encode_display_request(
        generation,
        2,
        VisualizationSettings {
            target_fps: 60,
            accumulation_ms: 100,
            ..VisualizationSettings::default()
        },
    ));
    let display = process
        .wait_for(|message| matches!(message, WorkerMessage::Configuration { request_id: 2, .. }));
    let WorkerMessage::Configuration {
        request_id,
        apply_status,
        acknowledged_request_id,
        visualization,
        error,
        ..
    } = display
    else {
        unreachable!()
    };
    assert_eq!(request_id, 2);
    assert_eq!(apply_status, protocol::wire::ApplyStatus::NotRequested);
    assert_eq!(acknowledged_request_id, 2);
    assert_eq!(visualization.target_fps, 60);
    assert_eq!(visualization.accumulation_ms, 100);
    assert!(error.is_none());
    send_command(
        &mut process,
        generation,
        5,
        &canonical,
        ReplayOperation::SetFilters {
            filters: vec![FilterSpec::Polarity {
                include_on: true,
                include_off: false,
            }],
            preserve_original_events: true,
        },
    );
    let filters = process
        .wait_for(|message| matches!(message, WorkerMessage::ReplayResult { request_id: 5, .. }));
    let WorkerMessage::ReplayResult {
        outcome,
        snapshot: Some(filtered_snapshot),
        message,
        ..
    } = filters
    else {
        unreachable!()
    };
    assert_eq!(outcome, protocol::wire::ReplayAnalysisOutcomeKind::Applied);
    assert!(message.is_none());
    assert_eq!(filtered_snapshot.filters.len(), 1);
    assert_eq!(
        filtered_snapshot.filters[0].kind(),
        event_filters::FilterKind::Polarity
    );
    let filter_counts = filtered_snapshot.filter_counts.expect("filter counts");
    assert!(filter_counts.retained_count > 0);
    assert!(filter_counts.retained_count < filter_counts.input_count);
    assert_eq!(filter_counts.stages.len(), 1);

    send_command(
        &mut process,
        generation,
        6,
        &canonical,
        ReplayOperation::SetBypass {
            bypassed: true,
            preserve_original_events: true,
        },
    );
    let bypass = process
        .wait_for(|message| matches!(message, WorkerMessage::ReplayResult { request_id: 6, .. }));
    let WorkerMessage::ReplayResult {
        outcome,
        snapshot: Some(bypassed_snapshot),
        ..
    } = bypass
    else {
        unreachable!()
    };
    assert_eq!(outcome, protocol::wire::ReplayAnalysisOutcomeKind::Applied);
    assert!(bypassed_snapshot.filters_bypassed);
    assert!(bypassed_snapshot.filter_counts.is_none());

    send_command(
        &mut process,
        generation,
        7,
        &canonical,
        ReplayOperation::ResetFilters {
            preserve_original_events: true,
        },
    );
    let reset = process
        .wait_for(|message| matches!(message, WorkerMessage::ReplayResult { request_id: 7, .. }));
    let WorkerMessage::ReplayResult {
        outcome,
        snapshot: Some(reset_snapshot),
        ..
    } = reset
    else {
        unreachable!()
    };
    assert_eq!(outcome, protocol::wire::ReplayAnalysisOutcomeKind::Applied);
    assert!(reset_snapshot.filters.is_empty());
    assert!(!reset_snapshot.filters_bypassed);

    send_command(
        &mut process,
        generation,
        8,
        &canonical,
        ReplayOperation::ExportClip {
            start_us: 0,
            end_us_exclusive: 0,
            clip_mode: ClipExportMode::OriginalEvents,
            output_path: None,
            filters: Vec::new(),
        },
    );
    let export = process
        .wait_for(|message| matches!(message, WorkerMessage::ReplayResult { request_id: 8, .. }));
    let WorkerMessage::ReplayResult {
        outcome, message, ..
    } = export
    else {
        unreachable!()
    };
    assert_eq!(outcome, protocol::wire::ReplayAnalysisOutcomeKind::Rejected);
    assert!(message.unwrap_or_default().contains("clip export"));
    send_command(
        &mut process,
        generation + 1,
        10,
        &canonical,
        ReplayOperation::Seek {
            sensor_time_us: 1_000,
        },
    );
    let stale = process
        .wait_for(|message| matches!(message, WorkerMessage::ReplayResult { request_id: 10, .. }));
    let WorkerMessage::ReplayResult {
        outcome, message, ..
    } = stale
    else {
        unreachable!()
    };
    assert_eq!(outcome, protocol::wire::ReplayAnalysisOutcomeKind::Rejected);
    assert!(message.unwrap_or_default().contains("stale"));
    process.send(&protocol::encode_command(CommandKind(250)));
    let unknown = process.wait_for(|message| {
        matches!(
            message,
            WorkerMessage::Error { category, .. } if category == "command"
        )
    });
    let WorkerMessage::Error { message, .. } = unknown else {
        unreachable!()
    };
    assert!(message.contains("unknown command kind"));
    let (error, _total_events, success) = process.shutdown();
    assert!(error.is_none());
    assert!(success);
}

#[test]
fn in_out_points_and_ranges_are_acknowledged_and_validated() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("range.mcap");
    let report = fixture(&path, 10_000, true);
    let canonical = std::fs::canonicalize(&path).expect("canonical path");
    let mut process = WorkerProcess::spawn(&path, 120.0);
    let (generation, snapshot) = assert_initial_messages(&process, report.events - 1);
    assert_eq!(snapshot.playback.in_point_us(), None);
    assert_eq!(snapshot.playback.out_point_us_exclusive(), None);

    let (outcome, snapshot, message) = send_replay(
        &mut process,
        generation,
        1,
        &canonical,
        ReplayOperation::SetInPoint {
            sensor_time_us: 1_000,
        },
    );
    assert_eq!(outcome, protocol::wire::ReplayAnalysisOutcomeKind::Applied);
    assert!(message.is_none());
    let snapshot = snapshot.expect("in-point snapshot");
    assert_eq!(snapshot.playback.in_point_us(), Some(1_000));
    assert_eq!(snapshot.playback.out_point_us_exclusive(), None);

    let (outcome, snapshot, _) = send_replay(
        &mut process,
        generation,
        2,
        &canonical,
        ReplayOperation::SetOutPoint {
            end_us_exclusive: 5_000,
        },
    );
    assert_eq!(outcome, protocol::wire::ReplayAnalysisOutcomeKind::Applied);
    let snapshot = snapshot.expect("out-point snapshot");
    assert_eq!(snapshot.playback.in_point_us(), Some(1_000));
    assert_eq!(snapshot.playback.out_point_us_exclusive(), Some(5_000));

    let (outcome, snapshot, message) = send_replay(
        &mut process,
        generation,
        3,
        &canonical,
        ReplayOperation::SetInPoint {
            sensor_time_us: 5_000,
        },
    );
    assert_eq!(outcome, protocol::wire::ReplayAnalysisOutcomeKind::Rejected);
    assert!(snapshot.is_none());
    assert!(
        message
            .unwrap_or_default()
            .contains("in point must precede the exclusive out point")
    );

    let (outcome, snapshot, message) = send_replay(
        &mut process,
        generation,
        4,
        &canonical,
        ReplayOperation::SetOutPoint {
            end_us_exclusive: 1_000,
        },
    );
    assert_eq!(outcome, protocol::wire::ReplayAnalysisOutcomeKind::Rejected);
    assert!(snapshot.is_none());
    assert!(
        message
            .unwrap_or_default()
            .contains("exclusive out point must follow the in point")
    );

    let (outcome, snapshot, _) = send_replay(
        &mut process,
        generation,
        5,
        &canonical,
        ReplayOperation::SetRange {
            start_us: 250,
            end_us_exclusive: 750,
        },
    );
    assert_eq!(outcome, protocol::wire::ReplayAnalysisOutcomeKind::Applied);
    let snapshot = snapshot.expect("range snapshot");
    assert_eq!(snapshot.playback.in_point_us(), Some(250));
    assert_eq!(snapshot.playback.out_point_us_exclusive(), Some(750));

    let (outcome, snapshot, message) = send_replay(
        &mut process,
        generation,
        6,
        &canonical,
        ReplayOperation::SetRange {
            start_us: 750,
            end_us_exclusive: 250,
        },
    );
    assert_eq!(outcome, protocol::wire::ReplayAnalysisOutcomeKind::Rejected);
    assert!(snapshot.is_none());
    assert!(
        message
            .unwrap_or_default()
            .contains("half-open range must be nonempty")
    );

    let (outcome, _, message) = send_replay(
        &mut process,
        generation,
        7,
        &canonical,
        ReplayOperation::SetRange {
            start_us: 0,
            end_us_exclusive: report.events + 1,
        },
    );
    assert_eq!(outcome, protocol::wire::ReplayAnalysisOutcomeKind::Rejected);
    assert!(
        message
            .unwrap_or_default()
            .contains("inside the indexed recording")
    );

    let (outcome, snapshot, _) = send_replay(
        &mut process,
        generation,
        8,
        &canonical,
        ReplayOperation::SetOutPoint {
            end_us_exclusive: report.events,
        },
    );
    assert_eq!(outcome, protocol::wire::ReplayAnalysisOutcomeKind::Applied);
    let snapshot = snapshot.expect("exclusive-end snapshot");
    assert_eq!(snapshot.playback.in_point_us(), Some(250));
    assert_eq!(
        snapshot.playback.out_point_us_exclusive(),
        Some(report.events)
    );

    process.shutdown();
}

#[test]
fn playback_loop_restarts_at_the_in_point_after_the_out_point() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("loop.mcap");
    let report = fixture(&path, 200_000, true);
    let canonical = std::fs::canonicalize(&path).expect("canonical path");
    let mut process = WorkerProcess::spawn(&path, 120.0);
    let (generation, _) = assert_initial_messages(&process, report.events - 1);

    let (outcome, _, message) = send_replay(
        &mut process,
        generation,
        1,
        &canonical,
        ReplayOperation::SetInPoint {
            sensor_time_us: 10_000,
        },
    );
    assert_eq!(
        outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied,
        "{message:?}"
    );
    let (outcome, _, message) = send_replay(
        &mut process,
        generation,
        2,
        &canonical,
        ReplayOperation::SetOutPoint {
            end_us_exclusive: 150_000,
        },
    );
    assert_eq!(
        outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied,
        "{message:?}"
    );
    send_command(
        &mut process,
        generation,
        3,
        &canonical,
        ReplayOperation::SetPlaybackLoop { enabled: true },
    );
    let enabled = process
        .wait_for(|message| matches!(message, WorkerMessage::ReplayResult { request_id: 3, .. }));
    let WorkerMessage::ReplayResult {
        outcome,
        snapshot: Some(snapshot),
        ..
    } = enabled
    else {
        panic!("expected applied loop result, got {enabled:?}")
    };
    assert_eq!(outcome, protocol::wire::ReplayAnalysisOutcomeKind::Applied);
    assert_eq!(snapshot.playback.in_point_us(), Some(10_000));
    assert_eq!(snapshot.playback.out_point_us_exclusive(), Some(150_000));
    assert!(snapshot.playing);

    let mut furthest_clock_us = 0;
    let mut restarted = false;
    while !restarted {
        if let WorkerMessage::Diagnostics(diagnostics) = process.next()
            && let Some(clock_us) = diagnostics.sensor_clock_us
        {
            restarted = furthest_clock_us >= 40_000 && clock_us + 20_000 < furthest_clock_us;
            furthest_clock_us = furthest_clock_us.max(clock_us);
        }
    }
    assert!(restarted);
    let (error, _total_events, success) = process.shutdown();
    assert!(error.is_none());
    assert!(success);
}

#[test]
fn clip_export_runs_off_the_playback_loop_and_returns_a_receipt() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("export.mcap");
    let output = directory.path().join("clip.mcap");
    let device = protocol::DeviceInfo {
        name: "Prophesee EVK4".into(),
        serial: "export-fixture".into(),
        width: 320,
        height: 240,
    };
    let attachment = protocol::session_ready(Some(&device), 0).expect("device attachment");
    write_fixture(
        &path,
        &FixtureConfig {
            events: 10_000,
            events_per_message: 1_000,
            trigger_interval_us: 150,
            start_us: 0,
            width: 320,
            height: 240,
            chunk_size_bytes: 64 * 1024,
            indexed: true,
            message_indexes: true,
            device_attachment: Some(attachment),
        },
    )
    .expect("fixture");
    let canonical = std::fs::canonicalize(&path).expect("canonical path");
    let mut process = WorkerProcess::spawn(&path, 120.0);
    let (generation, _) = assert_initial_messages(&process, 9_999);
    send_command(
        &mut process,
        generation,
        1,
        &canonical,
        ReplayOperation::ExportClip {
            start_us: 1_000,
            end_us_exclusive: 5_000,
            clip_mode: ClipExportMode::OriginalEvents,
            output_path: Some(output.to_str().expect("utf8 path").to_owned()),
            filters: Vec::new(),
        },
    );
    let result = process.wait_for(|message| {
        matches!(
            message,
            WorkerMessage::ReplayResult {
                request_id: 1,
                outcome: protocol::wire::ReplayAnalysisOutcomeKind::Exported,
                ..
            }
        )
    });
    let WorkerMessage::ReplayResult {
        receipt: Some(receipt),
        message,
        ..
    } = result
    else {
        unreachable!()
    };
    assert!(message.is_none());
    assert_eq!(receipt.events_written, 4_000);
    assert_eq!(receipt.triggers_written, 27);
    assert_eq!(receipt.output_path, output.to_string_lossy());
    assert_eq!(
        receipt.clip_type,
        protocol::wire::ClipExportMode::OriginalEvents
    );
    let mut reader = native_replay::NativeReplayReader::open(&output).expect("open clip");
    reader.index_now().expect("index clip");
    assert_eq!(reader.info().indexed_event_count, 4_000);
    assert_eq!(reader.info().indexed_trigger_count, 27);
    process.shutdown();
}

#[test]
fn unindexed_fixture_ready_frame_and_seek() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("unindexed.mcap");
    let report = fixture(&path, 4_000, false);
    let canonical = std::fs::canonicalize(&path).expect("canonical path");
    let mut process = WorkerProcess::spawn(&path, 120.0);
    let (generation, snapshot) = assert_initial_messages(&process, report.events - 1);
    assert!(snapshot.next_step_target_us.is_some());
    let _first_frame = frame_from(&process);
    send_command(
        &mut process,
        generation,
        1,
        &canonical,
        ReplayOperation::Seek {
            sensor_time_us: 3_000,
        },
    );
    let seek = process.wait_for(|message| matches!(message, WorkerMessage::ReplayResult { .. }));
    let WorkerMessage::ReplayResult {
        outcome,
        snapshot: Some(snapshot),
        ..
    } = seek
    else {
        unreachable!()
    };
    assert_eq!(outcome, protocol::wire::ReplayAnalysisOutcomeKind::Applied);
    assert_eq!(snapshot.cursor_us, 3_000);
    let seek_frame = frame_from(&process);
    let WorkerMessage::Frame {
        sensor_clock_us, ..
    } = seek_frame
    else {
        unreachable!()
    };
    assert!(
        sensor_clock_us >= 3_000,
        "seek frame clock {sensor_clock_us} cursor {}",
        snapshot.cursor_us
    );
    let (error, _total_events, success) = process.shutdown();
    assert!(error.is_none());
    assert!(success);
}

#[test]
fn synthetic_worker_releases_batches_and_writes_a_readable_recording() {
    let directory = tempfile::tempdir().expect("tempdir");
    let recording = directory.path().join("synthetic.mcap");
    let mut process = WorkerProcess::spawn_synthetic(120.0);
    let ready = process.next();
    let WorkerMessage::Ready { source, device, .. } = ready else {
        panic!("expected synthetic Ready, got {ready:?}")
    };
    assert_eq!(source, protocol::wire::Source::Synthetic);
    assert_eq!(
        device.as_ref().map(|device| (device.width, device.height)),
        Some((64, 48))
    );
    let mut saw_configuration = false;
    let mut saw_diagnostics = false;
    let mut saw_frame = false;
    for _ in 0..4 {
        match process.next() {
            WorkerMessage::Configuration { .. } => saw_configuration = true,
            WorkerMessage::Diagnostics(_) => saw_diagnostics = true,
            WorkerMessage::Frame { .. } => saw_frame = true,
            other => panic!("unexpected synthetic startup message: {other:?}"),
        }
    }
    assert!(saw_configuration);
    assert!(saw_diagnostics);
    assert!(saw_frame);
    process.send(&protocol::encode_command_with_path(
        CommandKind::StartRecording,
        recording.to_str().expect("utf8 path"),
        20,
    ));
    process.send(&protocol::encode_command(CommandKind::ResumePreview));
    process.send(&protocol::encode_command(CommandKind::StopRecording));
    let (error, total_events, success) = process.shutdown();
    assert!(error.is_none());
    assert!(total_events > 0);
    assert!(success);
    let reader = native_replay::NativeReplayReader::open(&recording).expect("open recording");
    assert!(
        reader
            .info()
            .declared_event_count
            .is_some_and(|count| count > 0)
    );
    assert!(reader.info().device_attachment.is_some());
}

#[test]
fn device_attachment_is_forwarded_in_ready() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("device.mcap");
    let device = protocol::DeviceInfo {
        name: "Prophesee EVK4".to_owned(),
        serial: "fixture-serial".to_owned(),
        width: 320,
        height: 240,
    };
    let attachment = protocol::session_ready(Some(&device), 0).expect("device attachment");
    write_fixture(
        &path,
        &FixtureConfig {
            events: 1_000,
            events_per_message: 1_000,
            trigger_interval_us: 5_000,
            start_us: 0,
            width: 320,
            height: 240,
            chunk_size_bytes: 64 * 1024,
            indexed: true,
            message_indexes: true,
            device_attachment: Some(attachment),
        },
    )
    .expect("fixture");
    let process = WorkerProcess::spawn(&path, 120.0);
    let ready = process.next();
    let WorkerMessage::Ready {
        source,
        device: Some(ready_device),
        ..
    } = ready
    else {
        panic!("expected Ready with device, got {ready:?}")
    };
    assert_eq!(source, protocol::wire::Source::Replay);
    assert_eq!(ready_device, device);
    let _ = process.shutdown();
}

#[test]
fn stdin_eof_finishes_cleanly() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("eof.mcap");
    let report = fixture(&path, 1_000, true);
    let mut process = WorkerProcess::spawn(&path, 120.0);
    assert_initial_messages(&process, report.events - 1);
    drop(process.stdin.take());
    let finished = process.wait_for(|message| matches!(message, WorkerMessage::Finished { .. }));
    let WorkerMessage::Finished {
        total_events,
        error,
        ..
    } = finished
    else {
        unreachable!()
    };
    assert!(error.is_none());
    assert!(total_events <= report.events);
    let status = process.child.wait().expect("wait for worker");
    process.reader.join().expect("reader thread");
    assert!(status.success());
}
