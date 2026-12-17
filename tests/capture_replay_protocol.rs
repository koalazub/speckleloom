mod support;
pub use support::protocol;

#[path = "../src/replay_clip.rs"]
mod replay_clip;

use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use event_filters::FilterSpec;
use native_replay::NativeReplayReader;
use protocol::{
    DecodedReplaySnapshot, DiagnosticCategory, ReplayOperation, VisualizationSettings,
    WorkerMessage,
    wire::{ClipExportMode, CommandKind},
};
use support::{
    contracts,
    fixtures::{self, ClipSourceVariant},
    replay_worker::{ReplayReply, ReplayWorker},
};

fn assert_initial_messages(
    process: &mut ReplayWorker,
    expected_end_us: u64,
) -> (u64, DecodedReplaySnapshot) {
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

fn frame_from(process: &mut ReplayWorker) -> WorkerMessage {
    process
        .wait_for(|message| matches!(message, WorkerMessage::Frame { .. }))
        .message
}

fn frame_at_or_after(process: &mut ReplayWorker, minimum_sensor_clock_us: u64) -> WorkerMessage {
    process.wait_for_message(|message| {
        matches!(
            message,
            WorkerMessage::Frame {
                sensor_clock_us,
                ..
            } if *sensor_clock_us >= minimum_sensor_clock_us
        )
    })
}

fn expect_export_failed(reply: &ReplayReply, expected_message: &str) {
    assert_eq!(
        reply.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::ExportFailed
    );
    assert!(reply.receipt.is_none());
    assert!(reply.snapshot.is_none());
    assert_eq!(reply.message.as_deref(), Some(expected_message));
}

fn assert_no_partial_entries(directory: &Path) {
    assert!(fs::read_dir(directory).expect("directory").all(|entry| {
        !entry
            .expect("entry")
            .file_name()
            .to_string_lossy()
            .ends_with(".partial")
    }));
}

#[test]
fn indexed_fixture_ready_first_frame_and_exact_finished_count() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("indexed.mcap");
    let report = fixtures::fixture(&path, 20_000, true);
    let mut process = ReplayWorker::spawn_replay(&path, 120.0);
    let (generation, snapshot) = assert_initial_messages(&mut process, report.events - 1);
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
    let frame = frame_from(&mut process);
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
    let shutdown = process.shutdown();
    assert!(shutdown.error.is_none());
    assert_eq!(shutdown.total_events, report.events);
    assert!(shutdown.success);
}

#[test]
fn replay_coalesces_frame_diagnostics_and_publishes_final_state() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("coalesced-diagnostics.mcap");
    let report = fixtures::fixture(&path, 400_000, true);
    let mut process = ReplayWorker::spawn_benchmark_replay(&path, 120.0, true);
    let (generation, _) = assert_initial_messages(&mut process, report.events - 1);
    assert!(generation > 0);
    let final_diagnostics = process.wait_for_message(|message| {
        matches!(
            message,
            WorkerMessage::Diagnostics(diagnostics)
                if diagnostics.total_events == Some(report.events)
                    && diagnostics
                        .sensor_clock_us
                        .is_some_and(|clock| clock >= report.events - 1)
        )
    });
    let WorkerMessage::Diagnostics(final_diagnostics) = final_diagnostics else {
        unreachable!()
    };
    assert_eq!(final_diagnostics.total_events, Some(report.events));
    let shutdown = process.shutdown();
    assert!(shutdown.error.is_none());
    assert_eq!(shutdown.total_events, report.events);
    assert!(shutdown.success);
    let metrics = shutdown.metrics.expect("replay metrics");
    let requested = metrics
        .diagnostics_requested
        .expect("requested diagnostics");
    let published = metrics
        .diagnostics_published
        .expect("published diagnostics");
    let coalesced = metrics
        .diagnostics_coalesced
        .expect("coalesced diagnostics");
    let forced = metrics.diagnostics_forced.expect("forced diagnostics");
    assert!(requested > 0);
    assert!(published > 0);
    assert!(forced >= 1);
    assert!(
        coalesced >= requested / 2,
        "diagnostics were not coalesced: requested={requested} published={published} coalesced={coalesced} forced={forced}"
    );
}

#[test]
fn seek_step_pause_resume_and_typed_rejections() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("controls.mcap");
    let report = fixtures::fixture(&path, 10_000, true);
    let canonical = fs::canonicalize(&path).expect("canonical path");
    let mut process = ReplayWorker::spawn_replay(&path, 120.0);
    let (generation, snapshot) = assert_initial_messages(&mut process, report.events - 1);
    assert_eq!(snapshot.next_step_target_us, Some(999));
    let pause_playback = process.send_replay_command(
        generation,
        1,
        &canonical,
        ReplayOperation::SetPlayback { playing: false },
    );
    assert_eq!(
        pause_playback.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied
    );
    let paused_initial = pause_playback.snapshot.expect("paused snapshot");
    assert!(!paused_initial.playing);
    let seek = process.send_replay_command(
        generation,
        2,
        &canonical,
        ReplayOperation::Seek {
            sensor_time_us: 5_500,
        },
    );
    assert_eq!(seek.request_id, 2);
    assert_eq!(
        seek.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied
    );
    assert!(seek.temporal_state_reset);
    let snapshot = seek.snapshot.expect("seek snapshot");
    assert_eq!(snapshot.cursor_us, 5_500);
    let seek_frame = frame_at_or_after(&mut process, 5_500);
    let WorkerMessage::Frame {
        sensor_clock_us: seek_clock,
        ..
    } = seek_frame
    else {
        unreachable!()
    };
    assert!(seek_clock >= 5_500);
    let next_target = snapshot.next_step_target_us.expect("next step target");
    let step_forward = process.send_replay_command(
        generation,
        3,
        &canonical,
        ReplayOperation::StepForward {
            from_sensor_time_us: 5_500,
            to_sensor_time_us: next_target,
        },
    );
    assert_eq!(
        step_forward.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied,
        "{:?}",
        step_forward.message
    );
    let forward_snapshot = step_forward.snapshot.expect("forward snapshot");
    assert_eq!(forward_snapshot.cursor_us, next_target);
    let previous_target = forward_snapshot
        .previous_step_target_us
        .expect("previous step target");
    let step_backward = process.send_replay_command(
        generation,
        4,
        &canonical,
        ReplayOperation::StepBackward {
            from_sensor_time_us: next_target,
            to_sensor_time_us: previous_target,
        },
    );
    assert_eq!(
        step_backward.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied
    );
    let back_snapshot = step_backward.snapshot.expect("back snapshot");
    assert_eq!(back_snapshot.cursor_us, previous_target);
    assert!(!back_snapshot.playing);
    process.send_command(CommandKind::PausePreview);
    process.wait_for(|message| {
        matches!(
            message,
            WorkerMessage::Diagnostics(diagnostics) if diagnostics.preview_paused
        )
    });
    process.send_command(CommandKind::ResumePreview);
    process.wait_for(|message| {
        matches!(
            message,
            WorkerMessage::Diagnostics(diagnostics) if !diagnostics.preview_paused
        )
    });
    process.send(
        &protocol::encode_display_request(
            generation,
            2,
            VisualizationSettings {
                target_fps: 60,
                accumulation_ms: 100,
                ..VisualizationSettings::default()
            },
        )
        .expect("display request"),
    );
    let display = process
        .wait_for(|message| matches!(message, WorkerMessage::Configuration { request_id: 2, .. }))
        .message;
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
    let filters = process.send_replay_command(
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
    assert_eq!(
        filters.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied
    );
    assert!(filters.message.is_none());
    let filtered_snapshot = filters.snapshot.expect("filtered snapshot");
    assert_eq!(filtered_snapshot.filters.len(), 1);
    assert_eq!(
        filtered_snapshot.filters[0].kind(),
        event_filters::FilterKind::Polarity
    );
    let filter_counts = filtered_snapshot.filter_counts.expect("filter counts");
    assert!(filter_counts.retained_count > 0);
    assert!(filter_counts.retained_count < filter_counts.input_count);
    assert_eq!(filter_counts.stages.len(), 1);

    let bypass = process.send_replay_command(
        generation,
        6,
        &canonical,
        ReplayOperation::SetBypass {
            bypassed: true,
            preserve_original_events: true,
        },
    );
    assert_eq!(
        bypass.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied
    );
    let bypassed_snapshot = bypass.snapshot.expect("bypassed snapshot");
    assert!(bypassed_snapshot.filters_bypassed);
    assert!(bypassed_snapshot.filter_counts.is_none());

    let reset = process.send_replay_command(
        generation,
        7,
        &canonical,
        ReplayOperation::ResetFilters {
            preserve_original_events: true,
        },
    );
    assert_eq!(
        reset.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied
    );
    let reset_snapshot = reset.snapshot.expect("reset snapshot");
    assert!(reset_snapshot.filters.is_empty());
    assert!(!reset_snapshot.filters_bypassed);

    let export = process.send_replay_command(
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
    assert_eq!(
        export.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Rejected
    );
    assert_eq!(
        export.message.as_deref(),
        Some(contracts::CLIP_EXPORT_REQUIRES_OUTPUT_PATH)
    );
    let stale = process.send_replay_command(
        generation + 1,
        10,
        &canonical,
        ReplayOperation::Seek {
            sensor_time_us: 1_000,
        },
    );
    assert_eq!(
        stale.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Rejected
    );
    assert_eq!(
        stale.message.as_deref(),
        Some(contracts::REPLAY_SESSION_GENERATION_STALE)
    );
    process.send(&protocol::encode_command(CommandKind(250)).expect("unknown command packet"));
    let unknown = process
        .wait_for(|message| {
            matches!(
                message,
                WorkerMessage::Error { category, .. } if category.as_str() == "command"
            )
        })
        .message;
    let WorkerMessage::Error { message, .. } = unknown else {
        unreachable!()
    };
    assert_eq!(message, contracts::UNKNOWN_COMMAND_KIND);
    let shutdown = process.shutdown();
    assert!(shutdown.error.is_none());
    assert!(shutdown.success);
}

#[test]
fn in_out_points_and_ranges_are_acknowledged_and_validated() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("range.mcap");
    let report = fixtures::fixture(&path, 10_000, true);
    let canonical = fs::canonicalize(&path).expect("canonical path");
    let mut process = ReplayWorker::spawn_replay(&path, 120.0);
    let (generation, snapshot) = assert_initial_messages(&mut process, report.events - 1);
    assert_eq!(snapshot.playback.in_point_us(), None);
    assert_eq!(snapshot.playback.out_point_us_exclusive(), None);

    let reply = process.send_replay_command(
        generation,
        1,
        &canonical,
        ReplayOperation::SetInPoint {
            sensor_time_us: 1_000,
        },
    );
    assert_eq!(
        reply.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied
    );
    assert!(reply.message.is_none());
    let snapshot = reply.snapshot.expect("in-point snapshot");
    assert_eq!(snapshot.playback.in_point_us(), Some(1_000));
    assert_eq!(snapshot.playback.out_point_us_exclusive(), None);

    let reply = process.send_replay_command(
        generation,
        2,
        &canonical,
        ReplayOperation::SetOutPoint {
            end_us_exclusive: 5_000,
        },
    );
    assert_eq!(
        reply.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied
    );
    let snapshot = reply.snapshot.expect("out-point snapshot");
    assert_eq!(snapshot.playback.in_point_us(), Some(1_000));
    assert_eq!(snapshot.playback.out_point_us_exclusive(), Some(5_000));

    let reply = process.send_replay_command(
        generation,
        3,
        &canonical,
        ReplayOperation::SetInPoint {
            sensor_time_us: 5_000,
        },
    );
    assert_eq!(
        reply.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Rejected
    );
    assert!(reply.snapshot.is_none());
    assert_eq!(
        reply.message.as_deref(),
        Some(contracts::IN_POINT_PRECEDES_OUT_POINT)
    );

    let reply = process.send_replay_command(
        generation,
        4,
        &canonical,
        ReplayOperation::SetOutPoint {
            end_us_exclusive: 1_000,
        },
    );
    assert_eq!(
        reply.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Rejected
    );
    assert!(reply.snapshot.is_none());
    assert_eq!(
        reply.message.as_deref(),
        Some(contracts::OUT_POINT_FOLLOWS_IN_POINT)
    );

    let reply = process.send_replay_command(
        generation,
        5,
        &canonical,
        ReplayOperation::SetRange {
            start_us: 250,
            end_us_exclusive: 750,
        },
    );
    assert_eq!(
        reply.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied
    );
    let snapshot = reply.snapshot.expect("range snapshot");
    assert_eq!(snapshot.playback.in_point_us(), Some(250));
    assert_eq!(snapshot.playback.out_point_us_exclusive(), Some(750));

    let reply = process.send_replay_command(
        generation,
        6,
        &canonical,
        ReplayOperation::SetRange {
            start_us: 750,
            end_us_exclusive: 250,
        },
    );
    assert_eq!(
        reply.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Rejected
    );
    assert!(reply.snapshot.is_none());
    assert_eq!(
        reply.message.as_deref(),
        Some(contracts::HALF_OPEN_RANGE_INSIDE_INDEXED_RECORDING)
    );

    let reply = process.send_replay_command(
        generation,
        7,
        &canonical,
        ReplayOperation::SetRange {
            start_us: 0,
            end_us_exclusive: u128::from(report.events) + 1,
        },
    );
    assert_eq!(
        reply.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Rejected
    );
    assert_eq!(
        reply.message.as_deref(),
        Some(contracts::HALF_OPEN_RANGE_INSIDE_INDEXED_RECORDING)
    );

    let reply = process.send_replay_command(
        generation,
        8,
        &canonical,
        ReplayOperation::SetOutPoint {
            end_us_exclusive: u128::from(report.events),
        },
    );
    assert_eq!(
        reply.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied
    );
    let snapshot = reply.snapshot.expect("exclusive-end snapshot");
    assert_eq!(snapshot.playback.in_point_us(), Some(250));
    assert_eq!(
        snapshot.playback.out_point_us_exclusive(),
        Some(u128::from(report.events))
    );

    let shutdown = process.shutdown();
    assert!(shutdown.error.is_none());
    assert!(shutdown.success);
}

#[test]
fn playback_loop_restarts_at_the_in_point_after_the_out_point() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("loop.mcap");
    let report = fixtures::fixture(&path, 200_000, true);
    let canonical = fs::canonicalize(&path).expect("canonical path");
    let mut process = ReplayWorker::spawn_replay(&path, 120.0);
    let (generation, _) = assert_initial_messages(&mut process, report.events - 1);

    let reply = process.send_replay_command(
        generation,
        1,
        &canonical,
        ReplayOperation::SetInPoint {
            sensor_time_us: 10_000,
        },
    );
    assert_eq!(
        reply.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied,
        "{:?}",
        reply.message
    );
    let reply = process.send_replay_command(
        generation,
        2,
        &canonical,
        ReplayOperation::SetOutPoint {
            end_us_exclusive: 150_000,
        },
    );
    assert_eq!(
        reply.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied,
        "{:?}",
        reply.message
    );
    let enabled = process.send_replay_command(
        generation,
        3,
        &canonical,
        ReplayOperation::SetPlaybackLoop { enabled: true },
    );
    assert_eq!(
        enabled.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied
    );
    let snapshot = enabled.snapshot.expect("loop snapshot");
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
    let shutdown = process.shutdown();
    assert!(shutdown.error.is_none());
    assert!(shutdown.success);
}

#[test]
fn clip_export_runs_off_the_playback_loop_and_returns_a_receipt() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("export.mcap");
    let output = directory.path().join("clip.mcap");
    let _ = fixtures::clip_fixture(&path, 10_000, 150);
    let canonical = fs::canonicalize(&path).expect("canonical path");
    let mut process = ReplayWorker::spawn_replay(&path, 120.0);
    let (generation, _) = assert_initial_messages(&mut process, 9_999);
    let reply = process.send_replay_command(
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
    assert_eq!(
        reply.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Exported
    );
    let receipt = reply.receipt.expect("receipt");
    assert!(reply.message.is_none());
    assert_eq!(receipt.events_written, 4_000);
    assert_eq!(receipt.triggers_written, 27);
    assert_eq!(receipt.output_path, output.to_string_lossy());
    assert_eq!(
        receipt.clip_type,
        protocol::wire::ClipExportMode::OriginalEvents
    );
    let mut reader = NativeReplayReader::open(&output).expect("open clip");
    reader.index_now().expect("index clip");
    assert_eq!(reader.info().indexed_event_count, 4_000);
    assert_eq!(reader.info().indexed_trigger_count, 27);
    assert!(reader.info().device_attachment.is_some());
    assert!(
        serde_json::from_str::<Vec<serde_json::Value>>(&receipt.applied_filters_json)
            .expect("original filters json")
            .is_empty()
    );
    let bytes = fs::read(&output).expect("read original clip");
    let summary = mcap::Summary::read(&bytes)
        .expect("original summary")
        .expect("summary");
    let metadata = summary
        .metadata_indexes
        .iter()
        .map(|index| mcap::read::metadata(&bytes, index).expect("metadata"))
        .collect::<Vec<_>>();
    assert!(metadata.iter().any(|record| record.name == "bench"));
    let provenance = metadata
        .iter()
        .find(|record| record.name == "clip_provenance")
        .expect("original clip provenance");
    assert_eq!(
        provenance.metadata.get("clip_type").map(String::as_str),
        Some("original_unfiltered")
    );
    assert_eq!(
        provenance
            .metadata
            .get("applied_filters_json")
            .map(String::as_str),
        Some(receipt.applied_filters_json.as_str())
    );
    let run_stats = metadata
        .iter()
        .find(|record| record.name == "run_stats")
        .expect("original run stats");
    assert_eq!(
        run_stats.metadata.get("events_total").map(String::as_str),
        Some("4000")
    );
    assert_eq!(
        run_stats.metadata.get("triggers_total").map(String::as_str),
        Some("27")
    );
    let attachments = summary
        .attachment_indexes
        .iter()
        .map(|index| mcap::read::attachment(&bytes, index).expect("attachment"))
        .collect::<Vec<_>>();
    assert!(
        attachments
            .iter()
            .any(|attachment| attachment.name == "device.pcapmsg")
    );
    let completion = attachments
        .iter()
        .find(|attachment| attachment.name == "completion.pcapmsg")
        .expect("original completion attachment");
    let decoded =
        protocol::decode_worker_message(completion.data.as_ref()).expect("completion packet");
    let WorkerMessage::Finished {
        total_events,
        error,
        ..
    } = decoded
    else {
        panic!("expected finished completion packet, got {decoded:?}")
    };
    assert_eq!(total_events, 4_000);
    assert!(error.is_none());
    let shutdown = process.shutdown();
    assert!(shutdown.error.is_none());
    assert!(shutdown.success);
}

#[test]
fn filtered_derived_clip_export_records_filter_provenance_and_filtered_counts() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("filtered-source.mcap");
    let output = directory.path().join("filtered-clip.mcap");
    let _ = fixtures::clip_fixture(&path, 10_000, 150);
    let canonical = fs::canonicalize(&path).expect("canonical path");
    let mut process = ReplayWorker::spawn_replay(&path, 120.0);
    let (generation, _) = assert_initial_messages(&mut process, 9_999);
    let reply = process.send_replay_command(
        generation,
        1,
        &canonical,
        ReplayOperation::ExportClip {
            start_us: 1_000,
            end_us_exclusive: 5_000,
            clip_mode: ClipExportMode::FilteredDerived,
            output_path: Some(output.to_str().expect("utf8 path").to_owned()),
            filters: vec![FilterSpec::Polarity {
                include_on: true,
                include_off: false,
            }],
        },
    );
    assert_eq!(
        reply.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Exported
    );
    let receipt = reply.receipt.expect("receipt");
    assert!(reply.message.is_none());
    assert_eq!(receipt.clip_type, ClipExportMode::FilteredDerived);
    assert_eq!(receipt.events_written, 2_000);
    assert_eq!(receipt.triggers_written, 27);
    assert_eq!(receipt.input_path, canonical.to_string_lossy());
    assert_eq!(
        receipt.input_size_bytes,
        fs::metadata(&path).expect("source metadata").len()
    );
    let filters: serde_json::Value =
        serde_json::from_str(&receipt.applied_filters_json).expect("filter json");
    assert_eq!(filters[0]["name"], "PolarityFilter");
    assert_eq!(
        filters[0]["parameters"]["include_on"],
        serde_json::json!(true)
    );
    assert_eq!(
        filters[0]["parameters"]["include_off"],
        serde_json::json!(false)
    );
    let mut reader = NativeReplayReader::open(&output).expect("open filtered clip");
    reader.index_now().expect("index filtered clip");
    assert_eq!(reader.info().indexed_event_count, 2_000);
    assert_eq!(reader.info().indexed_trigger_count, 27);
    assert!(reader.info().device_attachment.is_some());
    let bytes = fs::read(&output).expect("read filtered clip");
    let summary = mcap::Summary::read(&bytes)
        .expect("filtered summary")
        .expect("summary");
    let metadata = summary
        .metadata_indexes
        .iter()
        .map(|index| mcap::read::metadata(&bytes, index).expect("metadata"))
        .collect::<Vec<_>>();
    let provenance = metadata
        .iter()
        .find(|record| record.name == "clip_provenance")
        .expect("clip provenance");
    assert_eq!(
        provenance.metadata.get("clip_type").map(String::as_str),
        Some("derived_filtered")
    );
    assert_eq!(
        provenance
            .metadata
            .get("applied_filters_json")
            .map(String::as_str),
        Some(receipt.applied_filters_json.as_str())
    );
    let run_stats = metadata
        .iter()
        .find(|record| record.name == "run_stats")
        .expect("run stats");
    assert_eq!(
        run_stats.metadata.get("events_total").map(String::as_str),
        Some("2000")
    );
    assert_eq!(
        run_stats.metadata.get("triggers_total").map(String::as_str),
        Some("27")
    );
    let attachments = summary
        .attachment_indexes
        .iter()
        .map(|index| mcap::read::attachment(&bytes, index).expect("attachment"))
        .collect::<Vec<_>>();
    let completion = attachments
        .iter()
        .find(|attachment| attachment.name == "completion.pcapmsg")
        .expect("completion attachment");
    let decoded =
        protocol::decode_worker_message(completion.data.as_ref()).expect("completion packet");
    let WorkerMessage::Finished {
        total_events,
        error,
        ..
    } = decoded
    else {
        panic!("expected finished completion packet, got {decoded:?}")
    };
    assert_eq!(total_events, 2_000);
    assert!(error.is_none());
    assert!(
        attachments
            .iter()
            .any(|attachment| attachment.name == "device.pcapmsg")
    );
    let shutdown = process.shutdown();
    assert!(shutdown.error.is_none());
    assert!(shutdown.success);
}

#[test]
fn clip_export_failure_paths_are_reported_through_the_worker() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("export-failure.mcap");
    let output = directory.path().join("existing-clip.mcap");
    let _ = fixtures::clip_fixture(&path, 10_000, 150);
    fs::write(&output, b"existing clip bytes").expect("existing output");
    let canonical = fs::canonicalize(&path).expect("canonical path");
    let mut process = ReplayWorker::spawn_replay(&path, 120.0);
    let (generation, _) = assert_initial_messages(&mut process, 9_999);
    let reply = process.send_replay_command(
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
    assert_eq!(
        reply.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::ExportFailed
    );
    assert!(reply.receipt.is_none());
    assert!(
        reply
            .message
            .as_deref()
            .is_some_and(|message| !message.is_empty())
    );
    assert_eq!(
        fs::read(&output).expect("existing output read"),
        b"existing clip bytes"
    );
    let reply = process.send_replay_command(
        generation,
        2,
        &canonical,
        ReplayOperation::ExportClip {
            start_us: 1_000,
            end_us_exclusive: 5_000,
            clip_mode: ClipExportMode::FilteredDerived,
            output_path: Some(
                directory
                    .path()
                    .join("unfiltered-derived.mcap")
                    .to_str()
                    .expect("utf8 path")
                    .to_owned(),
            ),
            filters: Vec::new(),
        },
    );
    assert_eq!(
        reply.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Rejected
    );
    assert_eq!(
        reply.message.as_deref(),
        Some(contracts::FILTERED_DERIVED_REQUIRES_FILTER)
    );
    let shutdown = process.shutdown();
    assert!(shutdown.error.is_none());
    assert!(shutdown.success);

    let missing_attachment_path = directory.path().join("missing-attachment.mcap");
    let missing_attachment_output = directory.path().join("missing-attachment-clip.mcap");
    let _ = fixtures::fixture(&missing_attachment_path, 10_000, true);
    let missing_canonical =
        fs::canonicalize(&missing_attachment_path).expect("canonical missing attachment");
    let mut process = ReplayWorker::spawn_replay(&missing_attachment_path, 120.0);
    let (generation, _) = assert_initial_messages(&mut process, 9_999);
    let reply = process.send_replay_command(
        generation,
        1,
        &missing_canonical,
        ReplayOperation::ExportClip {
            start_us: 1_000,
            end_us_exclusive: 5_000,
            clip_mode: ClipExportMode::OriginalEvents,
            output_path: Some(
                missing_attachment_output
                    .to_str()
                    .expect("utf8 path")
                    .to_owned(),
            ),
            filters: Vec::new(),
        },
    );
    expect_export_failed(&reply, contracts::CLIP_SOURCE_MISSING_DEVICE_ATTACHMENT);
    assert!(!missing_attachment_output.exists());
    let shutdown = process.shutdown();
    assert!(shutdown.error.is_none());
    assert!(shutdown.success);

    let missing_bench_path = directory.path().join("missing-bench.mcap");
    let missing_bench_output = directory.path().join("missing-bench-clip.mcap");
    fixtures::write_clip_source_variant(
        &missing_bench_path,
        ClipSourceVariant::MissingBenchMetadata,
    );
    let missing_bench_canonical =
        fs::canonicalize(&missing_bench_path).expect("canonical missing bench");
    let mut process = ReplayWorker::spawn_replay(&missing_bench_path, 120.0);
    let (generation, _) = assert_initial_messages(&mut process, 9_999);
    let reply = process.send_replay_command(
        generation,
        1,
        &missing_bench_canonical,
        ReplayOperation::ExportClip {
            start_us: 1_000,
            end_us_exclusive: 5_000,
            clip_mode: ClipExportMode::OriginalEvents,
            output_path: Some(missing_bench_output.to_str().expect("utf8 path").to_owned()),
            filters: Vec::new(),
        },
    );
    expect_export_failed(&reply, contracts::CLIP_SOURCE_MISSING_BENCH_METADATA);
    assert!(!missing_bench_output.exists());
    let shutdown = process.shutdown();
    assert!(shutdown.error.is_none());
    assert!(shutdown.success);
}

#[test]
fn replay_worker_rejects_source_without_run_stats_metadata() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("missing-run-stats.mcap");
    fixtures::write_clip_source_variant(&path, ClipSourceVariant::MissingRunStatsMetadata);
    let mut process = ReplayWorker::spawn_replay(&path, 120.0);
    let error = process
        .wait_for(|message| matches!(message, WorkerMessage::Error { .. }))
        .message;
    let WorkerMessage::Error { category, message } = error else {
        unreachable!()
    };
    assert_eq!(category, DiagnosticCategory::Acquisition);
    assert_eq!(category.as_str(), "acquisition");
    assert!(
        message.contains(contracts::REPLAY_SOURCE_MISSING_RUN_STATS),
        "unexpected source rejection: {message}"
    );
    let shutdown = process.close_stdin_and_wait();
    assert!(shutdown.error.is_some());
    assert!(!shutdown.success);
    assert_eq!(shutdown.exit_code, 2);
}

#[test]
fn relocate_source_rejects_mismatched_or_missing_recordings() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("relocate-source.mcap");
    let other_path = directory.path().join("relocate-other.mcap");
    let report = fixtures::fixture(&path, 10_000, true);
    let _ = fixtures::fixture(&other_path, 5_000, true);
    let canonical = fs::canonicalize(&path).expect("canonical path");
    let other_canonical = fs::canonicalize(&other_path).expect("canonical other");
    let missing_canonical = fs::canonicalize(directory.path())
        .expect("canonical directory")
        .join("relocate-missing.mcap");
    let mut process = ReplayWorker::spawn_replay(&path, 120.0);
    let (generation, _) = assert_initial_messages(&mut process, report.events - 1);
    let mismatched = process.send_replay_command(
        generation,
        1,
        &other_canonical,
        ReplayOperation::RelocateSource,
    );
    assert_eq!(
        mismatched.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Rejected
    );
    assert_eq!(
        mismatched.message.as_deref(),
        Some(contracts::RELOCATED_SOURCE_MISMATCH)
    );
    let missing = process.send_replay_command(
        generation,
        2,
        &missing_canonical,
        ReplayOperation::RelocateSource,
    );
    assert_eq!(
        missing.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Rejected
    );
    assert!(
        missing
            .message
            .as_deref()
            .is_some_and(|message| message.starts_with(contracts::RELOCATE_SOURCE_FAILED_PREFIX))
    );
    let applied =
        process.send_replay_command(generation, 3, &canonical, ReplayOperation::RelocateSource);
    assert_eq!(
        applied.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied
    );
    assert!(applied.snapshot.is_some());
    let shutdown = process.shutdown();
    assert!(shutdown.error.is_none());
    assert!(shutdown.success);
}

#[test]
fn unindexed_fixture_ready_frame_and_seek() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("unindexed.mcap");
    let report = fixtures::fixture(&path, 4_000, false);
    let canonical = fs::canonicalize(&path).expect("canonical path");
    let mut process = ReplayWorker::spawn_replay(&path, 120.0);
    let (generation, snapshot) = assert_initial_messages(&mut process, report.events - 1);
    assert!(snapshot.next_step_target_us.is_some());
    let _first_frame = frame_from(&mut process);
    let reply = process.send_replay_command(
        generation,
        1,
        &canonical,
        ReplayOperation::Seek {
            sensor_time_us: 3_000,
        },
    );
    assert_eq!(
        reply.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied
    );
    let snapshot = reply.snapshot.expect("seek snapshot");
    assert_eq!(snapshot.cursor_us, 3_000);
    let seek_frame = frame_at_or_after(&mut process, 3_000);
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
    let shutdown = process.shutdown();
    assert!(shutdown.error.is_none());
    assert!(shutdown.success);
}

#[test]
fn synthetic_worker_releases_batches_and_writes_a_readable_recording() {
    let directory = tempfile::tempdir().expect("tempdir");
    let recording = directory.path().join("synthetic.mcap");
    let mut process = ReplayWorker::spawn_synthetic(120.0);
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
    process.send_command_with_path(
        CommandKind::StartRecording,
        recording.to_str().expect("utf8 path"),
        20,
    );
    process.send_command(CommandKind::ResumePreview);
    process.send_command(CommandKind::StopRecording);
    let shutdown = process.shutdown();
    assert!(shutdown.error.is_none());
    assert!(shutdown.total_events > 0);
    assert!(shutdown.success);
    let reader = NativeReplayReader::open(&recording).expect("open recording");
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
    let (device, _) = fixtures::device_fixture(&path, 1_000, "fixture-serial");
    let mut process = ReplayWorker::spawn_replay(&path, 120.0);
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
    let shutdown = process.shutdown();
    assert!(shutdown.error.is_none());
    assert!(shutdown.success);
}

#[test]
fn stdin_eof_finishes_cleanly() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("eof.mcap");
    let report = fixtures::fixture(&path, 1_000, true);
    let mut process = ReplayWorker::spawn_replay(&path, 120.0);
    assert_initial_messages(&mut process, report.events - 1);
    let shutdown = process.close_stdin_and_wait();
    assert!(shutdown.error.is_none());
    assert!(shutdown.total_events <= report.events);
    assert!(shutdown.success);
}

#[test]
fn fatal_control_input_error_finishes_with_error_and_nonzero_exit() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("fatal-control.mcap");
    let report = fixtures::fixture(&path, 1_000, true);
    let mut process = ReplayWorker::spawn_replay(&path, 120.0);
    assert_initial_messages(&mut process, report.events - 1);
    process.send(&[0xff, 0xff, 0xff, 0xff]);
    let shutdown = process.close_stdin_and_wait();
    assert!(shutdown.error.is_some());
    assert!(!shutdown.success);
    assert_eq!(shutdown.exit_code, 3);

    let mut synthetic = ReplayWorker::spawn_synthetic(120.0);
    synthetic.send(&[0xff, 0xff, 0xff, 0xff]);
    let shutdown = synthetic.close_stdin_and_wait();
    assert!(shutdown.error.is_some());
    assert!(!shutdown.success);
    assert_eq!(shutdown.exit_code, 3);
}

#[test]
fn post_open_invalid_device_attachment_emits_error_and_finished() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("invalid-device.mcap");
    fixtures::write_clip_source_variant(&path, ClipSourceVariant::InvalidDeviceAttachment);
    let mut process = ReplayWorker::spawn_replay(&path, 120.0);
    let error = process
        .wait_for(|message| matches!(message, WorkerMessage::Error { .. }))
        .message;
    let WorkerMessage::Error { category, message } = error else {
        unreachable!()
    };
    assert_eq!(category, DiagnosticCategory::Acquisition);
    assert!(!message.is_empty());
    let shutdown = process.close_stdin_and_wait();
    assert!(shutdown.error.is_some());
    assert!(!shutdown.success);
    assert_eq!(shutdown.exit_code, 3);
}

#[test]
fn filter_change_commits_first_batch_counts_and_paused_preview_state() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("filter-refresh.mcap");
    let report = fixtures::fixture(&path, 10_000, true);
    let canonical = fs::canonicalize(&path).expect("canonical path");
    let mut process = ReplayWorker::spawn_replay(&path, 120.0);
    let (generation, _) = assert_initial_messages(&mut process, report.events - 1);
    let paused = process.send_replay_command(
        generation,
        1,
        &canonical,
        ReplayOperation::SetPlayback { playing: false },
    );
    assert_eq!(
        paused.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied
    );
    process.send_command(CommandKind::PausePreview);
    let before = process
        .wait_for(|message| {
            matches!(
                message,
                WorkerMessage::Diagnostics(diagnostics) if diagnostics.preview_paused
            )
        })
        .message;
    let WorkerMessage::Diagnostics(before) = before else {
        unreachable!()
    };
    let before_events = before.total_events.expect("events before filters");
    process.send_command(CommandKind::ResumePreview);
    let _ = process.wait_for(|message| {
        matches!(
            message,
            WorkerMessage::Diagnostics(diagnostics) if !diagnostics.preview_paused
        )
    });
    let filters = process.send_replay_command(
        generation,
        2,
        &canonical,
        ReplayOperation::SetFilters {
            filters: vec![FilterSpec::Polarity {
                include_on: true,
                include_off: false,
            }],
            preserve_original_events: true,
        },
    );
    assert_eq!(
        filters.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied,
        "{:?}",
        filters.message
    );
    let snapshot = filters.snapshot.expect("filtered snapshot");
    let counts = snapshot.filter_counts.expect("filter counts");
    assert!(counts.retained_count > 0);
    let after_events = before_events + counts.retained_count;
    let after = process
        .wait_for(|message| {
            matches!(
                message,
                WorkerMessage::Diagnostics(diagnostics)
                    if diagnostics.total_events == Some(after_events)
            )
        })
        .message;
    let WorkerMessage::Diagnostics(after) = after else {
        unreachable!()
    };
    assert_eq!(after.total_events, Some(after_events));
    let shutdown = process.shutdown();
    assert!(shutdown.error.is_none());
    assert!(shutdown.success);
}

#[test]
fn direct_clip_export_rejects_invalid_ranges_filters_and_missing_source_components() {
    let directory = tempfile::tempdir().expect("tempdir");
    let input = directory.path().join("source.mcap");
    let _ = fixtures::clip_fixture(&input, 10_000, 150);
    let cancel = Arc::new(AtomicBool::new(false));
    let cases = [
        (
            "empty-range.mcap",
            5_000_u64,
            5_000_u64,
            replay_clip::ClipMode::OriginalEvents,
            Vec::<FilterSpec>::new(),
            contracts::CLIP_RANGE_MUST_BE_ORDERED,
        ),
        (
            "empty-filter.mcap",
            1_000,
            5_000,
            replay_clip::ClipMode::FilteredDerived,
            Vec::<FilterSpec>::new(),
            contracts::FILTERED_DERIVED_REQUIRES_FILTER,
        ),
    ];
    for (name, start_us, end_us_exclusive, mode, filters, expected) in cases {
        let output = directory.path().join(name);
        let error = replay_clip::export_clip(
            &input,
            &output,
            start_us,
            end_us_exclusive,
            mode,
            &filters,
            1,
            &cancel,
            |_| {},
        )
        .expect_err("invalid clip request must be rejected");
        match error {
            replay_clip::ClipError::Rejected(message) => assert_eq!(message, expected),
            replay_clip::ClipError::Cancelled => panic!("unexpected cancellation"),
        }
        assert!(!output.exists());
    }
    let variants = [
        (
            ClipSourceVariant::MissingSummary,
            contracts::CLIP_SOURCE_MISSING_SUMMARY,
        ),
        (
            ClipSourceVariant::MissingBenchMetadata,
            contracts::CLIP_SOURCE_MISSING_BENCH_METADATA,
        ),
        (
            ClipSourceVariant::MissingRunStatsMetadata,
            contracts::CLIP_SOURCE_MISSING_RUN_STATS,
        ),
        (
            ClipSourceVariant::MissingDeviceAttachment,
            contracts::CLIP_SOURCE_MISSING_DEVICE_ATTACHMENT,
        ),
    ];
    for (variant, expected) in variants {
        let variant_input = directory.path().join(format!("{variant:?}.mcap"));
        let output = directory.path().join(format!("{variant:?}-clip.mcap"));
        fixtures::write_clip_source_variant(&variant_input, variant);
        let error = replay_clip::export_clip(
            &variant_input,
            &output,
            1_000,
            5_000,
            replay_clip::ClipMode::OriginalEvents,
            &[],
            1,
            &cancel,
            |_| {},
        )
        .expect_err("invalid clip source must be rejected");
        match error {
            replay_clip::ClipError::Rejected(message) => assert_eq!(message, expected),
            replay_clip::ClipError::Cancelled => panic!("unexpected cancellation"),
        }
        assert!(!output.exists());
    }
    let invalid_attachment_input = directory.path().join("invalid-attachment.mcap");
    let invalid_attachment_output = directory.path().join("invalid-attachment-clip.mcap");
    fixtures::write_clip_source_variant(
        &invalid_attachment_input,
        ClipSourceVariant::InvalidDeviceAttachment,
    );
    let error = replay_clip::export_clip(
        &invalid_attachment_input,
        &invalid_attachment_output,
        1_000,
        5_000,
        replay_clip::ClipMode::OriginalEvents,
        &[],
        1,
        &cancel,
        |_| {},
    )
    .expect_err("invalid device attachment must be rejected");
    match error {
        replay_clip::ClipError::Rejected(message) => {
            assert!(message.starts_with(contracts::CLIP_SOURCE_INVALID_DEVICE_ATTACHMENT))
        }
        replay_clip::ClipError::Cancelled => panic!("unexpected cancellation"),
    }
    assert!(!invalid_attachment_output.exists());
    assert_no_partial_entries(directory.path());
}

#[test]
fn direct_clip_export_refuses_overwrite_without_touching_existing_output() {
    let directory = tempfile::tempdir().expect("tempdir");
    let input = directory.path().join("source.mcap");
    let output = directory.path().join("clip.mcap");
    let _ = fixtures::clip_fixture(&input, 10_000, 150);
    fs::write(&output, b"preexisting clip").expect("existing output");
    let cancel = Arc::new(AtomicBool::new(false));
    let error = replay_clip::export_clip(
        &input,
        &output,
        1_000,
        5_000,
        replay_clip::ClipMode::OriginalEvents,
        &[],
        1,
        &cancel,
        |_| {},
    )
    .expect_err("overwrite must be rejected");
    assert!(matches!(error, replay_clip::ClipError::Rejected(_)));
    assert_eq!(
        fs::read(&output).expect("existing output"),
        b"preexisting clip"
    );
    assert_no_partial_entries(directory.path());
}

#[test]
fn direct_clip_export_cancels_and_removes_partial_output() {
    let directory = tempfile::tempdir().expect("tempdir");
    let input = directory.path().join("source.mcap");
    let output = directory.path().join("clip.mcap");
    let _ = fixtures::clip_fixture(&input, 100_000, 150);
    let cancel = Arc::new(AtomicBool::new(false));
    let progress_flag = Arc::clone(&cancel);
    let error = replay_clip::export_clip(
        &input,
        &output,
        1_000,
        90_000,
        replay_clip::ClipMode::OriginalEvents,
        &[],
        1,
        &cancel,
        move |_| {
            progress_flag.store(true, Ordering::Release);
        },
    )
    .expect_err("cancelled export must fail");
    assert!(matches!(&error, replay_clip::ClipError::Cancelled));
    assert_eq!(error.to_string(), contracts::CLIP_EXPORT_CANCELLED);
    assert!(!output.exists());
    assert_no_partial_entries(directory.path());
    let cancelled_before_start = Arc::new(AtomicBool::new(true));
    let error = replay_clip::export_clip(
        &input,
        &output,
        1_000,
        90_000,
        replay_clip::ClipMode::OriginalEvents,
        &[],
        1,
        &cancelled_before_start,
        |_| {},
    )
    .expect_err("pre-cancelled export must fail");
    assert!(matches!(error, replay_clip::ClipError::Cancelled));
    assert!(!output.exists());
    assert_no_partial_entries(directory.path());
}

#[test]
fn direct_clip_export_rechecks_source_identity_during_export() {
    let directory = tempfile::tempdir().expect("tempdir");
    let input = directory.path().join("source.mcap");
    let output = directory.path().join("clip.mcap");
    let _ = fixtures::clip_fixture(&input, 100_000, 150);
    let cancel = Arc::new(AtomicBool::new(false));
    let mutation_path = input.clone();
    let mutation_flag = Arc::new(AtomicBool::new(false));
    let error = replay_clip::export_clip(
        &input,
        &output,
        1_000,
        90_000,
        replay_clip::ClipMode::OriginalEvents,
        &[],
        1,
        &cancel,
        move |_| {
            if !mutation_flag.swap(true, Ordering::AcqRel) {
                let mut file = OpenOptions::new()
                    .append(true)
                    .open(&mutation_path)
                    .expect("open source for mutation");
                file.write_all(b"x").expect("mutate source");
                file.sync_all().expect("sync mutated source");
            }
        },
    )
    .expect_err("mutated source must be rejected");
    match error {
        replay_clip::ClipError::Rejected(message) => assert_eq!(
            message,
            format!(
                "{} {}",
                contracts::REPLAY_READ_FAILED_PREFIX,
                native_replay::NativeReplayError::SourceChanged
            )
        ),
        replay_clip::ClipError::Cancelled => panic!("unexpected cancellation"),
    }
    assert!(!output.exists());
    assert_no_partial_entries(directory.path());

    let replace_input = directory.path().join("replace-source.mcap");
    let replace_output = directory.path().join("replace-clip.mcap");
    let replacement = directory.path().join("replacement-source.mcap");
    let _ = fixtures::clip_fixture(&replace_input, 10_000, 150);
    let replace_cancel = Arc::new(AtomicBool::new(false));
    let mut replaced = false;
    let error = replay_clip::export_clip(
        &replace_input,
        &replace_output,
        0,
        2_000,
        replay_clip::ClipMode::OriginalEvents,
        &[],
        1,
        &replace_cancel,
        |progress| {
            if !replaced && progress.input_events > 0 {
                replaced = true;
                fs::copy(&replace_input, &replacement).expect("source copy");
                fs::rename(&replacement, &replace_input).expect("replace source inode");
            }
        },
    )
    .expect_err("replaced source must not be published");
    assert!(replaced);
    match error {
        replay_clip::ClipError::Rejected(message) => assert_eq!(
            message,
            format!(
                "{} {}",
                contracts::REPLAY_READ_FAILED_PREFIX,
                native_replay::NativeReplayError::SourceChanged
            )
        ),
        replay_clip::ClipError::Cancelled => panic!("unexpected cancellation"),
    }
    assert!(!replace_output.exists());
    assert_no_partial_entries(directory.path());
}

#[test]
#[ignore = "blocked: replay_clip does not reject incomplete source markers yet"]
fn direct_clip_export_rejects_incomplete_identity_markers() {
    let directory = tempfile::tempdir().expect("tempdir");
    let input = directory.path().join("source.mcap");
    let _ = fixtures::clip_fixture(&input, 10_000, 150);
    let cancel = Arc::new(AtomicBool::new(false));
    for suffix in [".incomplete", ".incomplete.recovery"] {
        let mut marker_name = input.as_os_str().to_owned();
        marker_name.push(suffix);
        let marker = std::path::PathBuf::from(marker_name);
        fs::write(&marker, b"incomplete").expect("marker");
        let output = directory.path().join(format!("clip{suffix}.mcap"));
        let error = replay_clip::export_clip(
            &input,
            &output,
            1_000,
            5_000,
            replay_clip::ClipMode::OriginalEvents,
            &[],
            1,
            &cancel,
            |_| {},
        )
        .expect_err("incomplete source must be rejected");
        match error {
            replay_clip::ClipError::Rejected(message) => {
                assert!(message.contains(contracts::CLIP_SOURCE_INCOMPLETE))
            }
            replay_clip::ClipError::Cancelled => panic!("unexpected cancellation"),
        }
        assert!(!output.exists());
        fs::remove_file(&marker).expect("remove marker");
    }
    let dangling = std::path::PathBuf::from(format!("{}.incomplete", input.display()));
    std::os::unix::fs::symlink(directory.path().join("absent"), &dangling)
        .expect("dangling marker symlink");
    let output = directory.path().join("clip-dangling-marker.mcap");
    let error = replay_clip::export_clip(
        &input,
        &output,
        1_000,
        5_000,
        replay_clip::ClipMode::OriginalEvents,
        &[],
        1,
        &cancel,
        |_| {},
    )
    .expect_err("dangling incomplete marker must be rejected");
    assert!(matches!(error, replay_clip::ClipError::Rejected(_)));
    assert!(!output.exists());
}

#[cfg(feature = "test-support")]
mod preview_fault_protocol {
    use std::{
        fs,
        io::{BufRead, BufReader, BufWriter, Write},
        path::Path,
        process::{Child, ChildStdin, Command, Stdio},
        sync::mpsc::{self, Receiver, RecvTimeoutError},
        thread,
        time::Duration,
    };

    use event_filters::FilterSpec;
    use native_preview::{MetalError, PreviewError};
    use native_replay::replay_core::ReplayError;

    use super::{
        fixtures,
        protocol::{
            self, DiagnosticCategory, ReplayOperation, VisualizationSettings, WorkerMessage,
        },
        support::replay_worker::replay_command,
    };

    const PREVIEW_FAULT_ENVIRONMENT: &str = "CAPTURE_REPLAY_TEST_PREVIEW_FAULT";
    const MESSAGE_TIMEOUT: Duration = Duration::from_secs(30);

    struct FaultWorker {
        child: Option<Child>,
        stdin: Option<BufWriter<ChildStdin>>,
        messages: Receiver<WorkerMessage>,
        reader: Option<thread::JoinHandle<()>>,
        stderr: Option<thread::JoinHandle<Vec<String>>>,
    }

    impl FaultWorker {
        fn spawn(path: &Path, fault: &str, extra_arguments: &[&str]) -> Self {
            let mut command = Command::new(env!("CARGO_BIN_EXE_capture_replay"));
            command
                .args([
                    "replay",
                    "--input",
                    path.to_str().expect("utf8 path"),
                    "--accumulation-ms",
                    "50",
                    "--preview-fps",
                    "120",
                ])
                .args(extra_arguments)
                .env(PREVIEW_FAULT_ENVIRONMENT, fault)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut child = command.spawn().expect("spawn faulted replay worker");
            let stdin = child.stdin.take().map(BufWriter::new);
            let stdout = child.stdout.take().expect("worker stdout");
            let stderr = child.stderr.take().expect("worker stderr");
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
            let stderr = thread::spawn(move || {
                BufReader::new(stderr)
                    .lines()
                    .map_while(Result::ok)
                    .collect::<Vec<_>>()
            });
            Self {
                child: Some(child),
                stdin,
                messages,
                reader: Some(reader),
                stderr: Some(stderr),
            }
        }

        fn send(&mut self, packet: &[u8]) {
            let stdin = self.stdin.as_mut().expect("worker stdin");
            stdin.write_all(packet).expect("write control packet");
            stdin.flush().expect("flush control packet");
        }

        fn next(&mut self) -> WorkerMessage {
            match self.messages.recv_timeout(MESSAGE_TIMEOUT) {
                Ok(message) => message,
                Err(RecvTimeoutError::Timeout) => panic!("worker message timeout"),
                Err(RecvTimeoutError::Disconnected) => {
                    panic!("worker output closed before message")
                }
            }
        }

        fn wait_ready_generation(&mut self) -> u64 {
            loop {
                if let WorkerMessage::ReplayReady { generation, .. } = self.next() {
                    return generation;
                }
            }
        }

        fn collect_until_finished(&mut self) -> Vec<WorkerMessage> {
            let mut messages = Vec::new();
            loop {
                let message = self.next();
                let finished = matches!(message, WorkerMessage::Finished { .. });
                messages.push(message);
                if finished {
                    return messages;
                }
            }
        }

        fn finish(&mut self) -> i32 {
            drop(self.stdin.take());
            let status = self
                .child
                .take()
                .expect("worker child")
                .wait()
                .expect("wait faulted worker");
            if let Some(reader) = self.reader.take() {
                reader.join().expect("worker reader thread");
            }
            if let Some(stderr) = self.stderr.take() {
                let _ = stderr.join();
            }
            status.code().unwrap_or(-1)
        }
    }

    impl Drop for FaultWorker {
        fn drop(&mut self) {
            drop(self.stdin.take());
            if let Some(mut child) = self.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
            if let Some(reader) = self.reader.take() {
                let _ = reader.join();
            }
            if let Some(stderr) = self.stderr.take() {
                let _ = stderr.join();
            }
        }
    }

    fn assert_terminal_preview_error(
        messages: &[WorkerMessage],
        exit_code: i32,
        expected: &ReplayError,
    ) {
        let expected = expected.to_string();
        let mut protocol_error = None;
        let mut finished_error = None;
        let mut saw_finished = false;
        for message in messages {
            match message {
                WorkerMessage::Error { category, message } => {
                    assert_eq!(category, &DiagnosticCategory::Replay);
                    assert_eq!(message, &expected, "unexpected protocol error");
                    assert!(protocol_error.is_none(), "duplicate protocol error");
                    protocol_error = Some(message.clone());
                }
                WorkerMessage::Finished { error, .. } => {
                    saw_finished = true;
                    finished_error = error.clone();
                }
                WorkerMessage::ReplayResult { .. } => {
                    panic!("terminal preview failure must not return a replay result")
                }
                _ => {}
            }
        }
        assert!(saw_finished, "expected Finished message");
        let protocol_error = protocol_error.expect("expected protocol error");
        assert_eq!(finished_error.as_deref(), Some(protocol_error.as_str()));
        assert_eq!(exit_code, 3);
    }

    fn preview_reset_error() -> ReplayError {
        ReplayError::PreviewReset(PreviewError::Metal(MetalError::ClearFailed).to_string())
    }

    fn run_faulted_operation(path: &Path, canonical: &Path, operation: ReplayOperation) {
        let mut worker = FaultWorker::spawn(path, "reset", &[]);
        let generation = worker.wait_ready_generation();
        let command = replay_command(generation, 1, canonical, operation);
        worker.send(&protocol::encode_replay_command(&command).expect("replay command"));
        let messages = worker.collect_until_finished();
        let exit_code = worker.finish();
        assert_terminal_preview_error(&messages, exit_code, &preview_reset_error());
    }

    #[test]
    fn preview_reset_failure_is_terminal_for_seek_filter_relocation_and_loop() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("fault-reset.mcap");
        let _ = fixtures::fixture(&path, 10_000, true);
        let canonical = fs::canonicalize(&path).expect("canonical path");
        run_faulted_operation(
            &path,
            &canonical,
            ReplayOperation::Seek {
                sensor_time_us: 5_000,
            },
        );
        run_faulted_operation(
            &path,
            &canonical,
            ReplayOperation::SetFilters {
                filters: vec![FilterSpec::Polarity {
                    include_on: true,
                    include_off: false,
                }],
                preserve_original_events: true,
            },
        );
        run_faulted_operation(&path, &canonical, ReplayOperation::RelocateSource);

        let mut loop_worker = FaultWorker::spawn(&path, "reset", &["--playback-loop"]);
        let _ = loop_worker.wait_ready_generation();
        let messages = loop_worker.collect_until_finished();
        let exit_code = loop_worker.finish();
        assert_terminal_preview_error(&messages, exit_code, &preview_reset_error());
    }

    #[test]
    fn preview_settings_failure_is_terminal_and_reported_over_the_protocol() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("fault-settings.mcap");
        let _ = fixtures::fixture(&path, 10_000, true);
        let mut worker = FaultWorker::spawn(&path, "settings", &[]);
        let generation = worker.wait_ready_generation();
        let request = protocol::encode_display_request(
            generation,
            2,
            VisualizationSettings {
                target_fps: 60,
                accumulation_ms: 80,
                ..VisualizationSettings::default()
            },
        )
        .expect("display request");
        worker.send(&request);
        let messages = worker.collect_until_finished();
        let exit_code = worker.finish();
        for message in &messages {
            if let WorkerMessage::Configuration { request_id, .. } = message {
                assert_ne!(*request_id, 2, "failed settings must not be acknowledged");
            }
        }
        assert_terminal_preview_error(
            &messages,
            exit_code,
            &ReplayError::PreviewSettings(
                PreviewError::AccumulationOutOfRange {
                    accumulation_ms: 80,
                }
                .to_string(),
            ),
        );
    }
}
