mod support;
pub use support::protocol;

#[path = "../src/replay_clip.rs"]
mod replay_clip;

use replay_clip::{ClipSourceMetadata, ClipStorage, ClipStorageFile, RealClipStorage};
use std::{
    cell::RefCell,
    error::Error as StdError,
    fs::{self, OpenOptions},
    io::{self, Seek, Write},
    path::Path,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use event_filters::FilterSpec;
use native_replay::{NativeReplayError, NativeReplayReader};
use protocol::{
    DecodedReplaySnapshot, DiagnosticCategory, ReplayOperation, VisualizationSettings,
    WorkerMessage,
    wire::{ClipExportMode, CommandKind},
};
use support::{
    TestResult, contracts,
    fixtures::{self, ClipSourceVariant},
    replay_worker::{ReplayReply, ReplayWorker, WorkerShutdown, decode_worker_packet},
};

fn expect_snapshot(reply: &ReplayReply, context: &str) -> TestResult<DecodedReplaySnapshot> {
    Ok(reply
        .snapshot
        .clone()
        .ok_or_else(|| format!("{context}: missing snapshot in reply {reply:?}"))?)
}

fn expect_receipt(
    reply: &ReplayReply,
    context: &str,
) -> TestResult<protocol::DecodedExportReceipt> {
    Ok(reply
        .receipt
        .clone()
        .ok_or_else(|| format!("{context}: missing receipt in reply {reply:?}"))?)
}

fn assert_clean_shutdown(shutdown: &WorkerShutdown) -> TestResult<()> {
    if shutdown.error.is_some() {
        return Err(format!(
            "expected clean replay shutdown, got error={:?} exit_code={} success={} clean_exit={} total_events={}",
            shutdown.error,
            shutdown.exit_code,
            shutdown.success,
            shutdown.clean_exit,
            shutdown.total_events
        )
        .into());
    }
    if !shutdown.success {
        return Err(format!(
            "expected successful replay shutdown, got exit_code={} clean_exit={} total_events={}",
            shutdown.exit_code, shutdown.clean_exit, shutdown.total_events
        )
        .into());
    }
    Ok(())
}

fn expect_clip_error(
    result: Result<replay_clip::ClipReceipt, replay_clip::ClipError>,
    context: &str,
) -> TestResult<replay_clip::ClipError> {
    match result {
        Ok(receipt) => Err(format!("{context}: unexpectedly exported {receipt:?}").into()),
        Err(error) => Ok(error),
    }
}

fn clip_source<'a>(
    error: &'a (dyn StdError + 'static),
) -> TestResult<&'a (dyn StdError + 'static)> {
    Ok(StdError::source(error)
        .ok_or_else(|| format!("clip error must expose a source: {error}"))?)
}

fn assert_no_clip_source(error: &replay_clip::ClipError) -> TestResult<()> {
    if let Some(source) = StdError::source(error) {
        return Err(format!("clip error must not expose a source: {error} -> {source}").into());
    }
    Ok(())
}

fn assert_cancelled(error: replay_clip::ClipError) -> TestResult<()> {
    match error {
        replay_clip::ClipError::Cancelled => Ok(()),
        other => Err(format!("expected ClipError::Cancelled, got {other:?}").into()),
    }
}

fn already_exists_message() -> String {
    io::Error::from_raw_os_error(libc::EEXIST).to_string()
}

fn assert_initial_messages(
    process: &mut ReplayWorker,
    expected_end_us: u64,
) -> TestResult<(u64, DecodedReplaySnapshot)> {
    let ready = process.next()?;
    let (source, device, sensor_clock_us) = match ready {
        WorkerMessage::Ready {
            source,
            device,
            sensor_clock_us,
        } => (source, device, sensor_clock_us),
        other => return Err(format!("expected Ready, got {other:?}").into()),
    };
    assert_eq!(source, protocol::wire::Source::Replay);
    assert!(
        device.is_none() || device.as_ref().is_some_and(|device| device.width == 320),
        "unexpected replay device geometry: {device:?}"
    );
    assert_eq!(sensor_clock_us, 0);
    let replay_ready = process.next()?;
    let (generation, snapshot) = match replay_ready {
        WorkerMessage::ReplayReady {
            generation,
            snapshot,
        } => (generation, snapshot),
        other => return Err(format!("expected ReplayReady, got {other:?}").into()),
    };
    let configuration = process.next()?;
    let (
        session_generation,
        apply_status,
        readback_mode,
        acknowledged_request_id,
        visualization,
        error,
    ) = match configuration {
        WorkerMessage::Configuration {
            session_generation,
            apply_status,
            readback_mode,
            acknowledged_request_id,
            visualization,
            error,
            ..
        } => (
            session_generation,
            apply_status,
            readback_mode,
            acknowledged_request_id,
            visualization,
            error,
        ),
        other => return Err(format!("expected Configuration, got {other:?}").into()),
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
    let diagnostics = process.next()?;
    let diagnostics = match diagnostics {
        WorkerMessage::Diagnostics(diagnostics) => diagnostics,
        other => return Err(format!("expected Diagnostics, got {other:?}").into()),
    };
    assert_eq!(diagnostics.total_events, Some(0));
    assert!(!diagnostics.preview_paused);
    Ok((generation, snapshot))
}

fn frame_from(process: &mut ReplayWorker) -> TestResult<WorkerMessage> {
    process.wait_for_message(|message| matches!(message, WorkerMessage::Frame { .. }))
}

fn frame_at_or_after(
    process: &mut ReplayWorker,
    minimum_sensor_clock_us: u64,
) -> TestResult<WorkerMessage> {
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

fn expect_export_failed(reply: &ReplayReply, expected_message: &str) -> TestResult<()> {
    assert_eq!(
        reply.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::ExportFailed,
        "unexpected export outcome in {reply:?}"
    );
    assert!(
        reply.receipt.is_none(),
        "failed export returned receipt: {reply:?}"
    );
    assert!(
        reply.snapshot.is_none(),
        "failed export returned snapshot: {reply:?}"
    );
    assert_eq!(
        reply.message.as_deref(),
        Some(expected_message),
        "unexpected export failure in {reply:?}"
    );
    Ok(())
}

fn assert_no_partial_entries(directory: &Path) -> TestResult<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().ends_with(".partial") {
            return Err(
                format!("clip export left partial entry {}", entry.path().display()).into(),
            );
        }
    }
    Ok(())
}

fn partial_entry_count(directory: &Path) -> TestResult<usize> {
    let mut count = 0_usize;
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().ends_with(".partial") {
            count += 1;
        }
    }
    Ok(count)
}

#[test]
fn indexed_fixture_ready_first_frame_and_exact_finished_count() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("indexed.mcap");
    let report = fixtures::fixture(&path, 20_000, true)?;
    let mut process = ReplayWorker::spawn_replay(&path, 120.0)?;
    let (generation, snapshot) = assert_initial_messages(&mut process, report.events - 1)?;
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
    let frame = frame_from(&mut process)?;
    let (sequence, width, height, sensor_width, sensor_height, sensor_clock_us, pixels) =
        match frame {
            WorkerMessage::Frame {
                sequence,
                width,
                height,
                sensor_width,
                sensor_height,
                sensor_clock_us,
                pixels,
            } => (
                sequence,
                width,
                height,
                sensor_width,
                sensor_height,
                sensor_clock_us,
                pixels,
            ),
            other => return Err(format!("expected Frame, got {other:?}").into()),
        };
    assert!(sequence >= 1);
    assert_eq!(sensor_width, 320);
    assert_eq!(sensor_height, 240);
    assert_eq!(pixels.len(), width as usize * height as usize);
    assert!(pixels.iter().all(|pixel| *pixel <= 2));
    assert!(sensor_clock_us > 0);
    let mut frames = 1_u64;
    let diagnostics = loop {
        let message = process.next()?;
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
    let shutdown = process.shutdown()?;
    assert_clean_shutdown(&shutdown)?;
    assert_eq!(shutdown.total_events, report.events);
    Ok(())
}

#[test]
fn replay_coalesces_frame_diagnostics_and_publishes_final_state() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("coalesced-diagnostics.mcap");
    let report = fixtures::fixture(&path, 400_000, true)?;
    let mut process = ReplayWorker::spawn_benchmark_replay(&path, 120.0, true)?;
    let (generation, _) = assert_initial_messages(&mut process, report.events - 1)?;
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
    })?;
    let final_diagnostics = match final_diagnostics {
        WorkerMessage::Diagnostics(diagnostics) => diagnostics,
        other => return Err(format!("expected final Diagnostics, got {other:?}").into()),
    };
    assert_eq!(final_diagnostics.total_events, Some(report.events));
    let shutdown = process.shutdown()?;
    assert_clean_shutdown(&shutdown)?;
    assert_eq!(shutdown.total_events, report.events);
    let metrics = shutdown.metrics.ok_or_else(|| {
        format!(
            "expected replay metrics, got error={:?} exit_code={} total_events={}",
            shutdown.error, shutdown.exit_code, shutdown.total_events
        )
    })?;
    let requested = metrics
        .diagnostics_requested
        .ok_or_else(|| format!("missing diagnostics_requested metric in {metrics:?}"))?;
    let published = metrics
        .diagnostics_published
        .ok_or_else(|| format!("missing diagnostics_published metric in {metrics:?}"))?;
    let coalesced = metrics
        .diagnostics_coalesced
        .ok_or_else(|| format!("missing diagnostics_coalesced metric in {metrics:?}"))?;
    let forced = metrics
        .diagnostics_forced
        .ok_or_else(|| format!("missing diagnostics_forced metric in {metrics:?}"))?;
    assert!(requested > 0);
    assert!(published > 0);
    assert!(forced >= 1);
    assert!(
        coalesced >= requested / 2,
        "diagnostics were not coalesced: requested={requested} published={published} coalesced={coalesced} forced={forced}"
    );
    Ok(())
}

#[test]
fn seek_step_pause_resume_and_typed_rejections() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("controls.mcap");
    let report = fixtures::fixture(&path, 10_000, true)?;
    let canonical = fs::canonicalize(&path)?;
    let mut process = ReplayWorker::spawn_replay(&path, 120.0)?;
    let (generation, snapshot) = assert_initial_messages(&mut process, report.events - 1)?;
    assert_eq!(snapshot.next_step_target_us, Some(999));
    let pause_playback = process.send_replay_command(
        generation,
        1,
        &canonical,
        ReplayOperation::SetPlayback { playing: false },
    )?;
    assert_eq!(
        pause_playback.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied
    );
    let paused_initial = expect_snapshot(&pause_playback, "paused playback")?;
    assert!(!paused_initial.playing);
    let seek = process.send_replay_command(
        generation,
        2,
        &canonical,
        ReplayOperation::Seek {
            sensor_time_us: 5_500,
        },
    )?;
    assert_eq!(seek.request_id, 2);
    assert_eq!(
        seek.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied
    );
    assert!(seek.temporal_state_reset);
    let snapshot = expect_snapshot(&seek, "seek")?;
    assert_eq!(snapshot.cursor_us, 5_500);
    let seek_frame = frame_at_or_after(&mut process, 5_500)?;
    let seek_clock = match seek_frame {
        WorkerMessage::Frame {
            sensor_clock_us: seek_clock,
            ..
        } => seek_clock,
        other => return Err(format!("expected seek Frame, got {other:?}").into()),
    };
    assert!(seek_clock >= 5_500);
    let next_target = snapshot
        .next_step_target_us
        .ok_or_else(|| format!("seek snapshot has no next step target: {snapshot:?}"))?;
    let step_forward = process.send_replay_command(
        generation,
        3,
        &canonical,
        ReplayOperation::StepForward {
            from_sensor_time_us: 5_500,
            to_sensor_time_us: next_target,
        },
    )?;
    assert_eq!(
        step_forward.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied,
        "{:?}",
        step_forward.message
    );
    let forward_snapshot = expect_snapshot(&step_forward, "forward step")?;
    assert_eq!(forward_snapshot.cursor_us, next_target);
    let previous_target = forward_snapshot.previous_step_target_us.ok_or_else(|| {
        format!("forward snapshot has no previous step target: {forward_snapshot:?}")
    })?;
    let step_backward = process.send_replay_command(
        generation,
        4,
        &canonical,
        ReplayOperation::StepBackward {
            from_sensor_time_us: next_target,
            to_sensor_time_us: previous_target,
        },
    )?;
    assert_eq!(
        step_backward.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied
    );
    let back_snapshot = expect_snapshot(&step_backward, "backward step")?;
    assert_eq!(back_snapshot.cursor_us, previous_target);
    assert!(!back_snapshot.playing);
    process.send_command(CommandKind::PausePreview)?;
    process.wait_for(|message| {
        matches!(
            message,
            WorkerMessage::Diagnostics(diagnostics) if diagnostics.preview_paused
        )
    })?;
    process.send_command(CommandKind::ResumePreview)?;
    process.wait_for(|message| {
        matches!(
            message,
            WorkerMessage::Diagnostics(diagnostics) if !diagnostics.preview_paused
        )
    })?;
    process.send(&protocol::encode_display_request(
        generation,
        2,
        VisualizationSettings {
            target_fps: 60,
            accumulation_ms: 100,
            ..VisualizationSettings::default()
        },
    )?)?;
    let display = process.wait_for(|message| {
        matches!(message, WorkerMessage::Configuration { request_id: 2, .. })
    })?;
    let display = display.message;
    let (request_id, apply_status, acknowledged_request_id, visualization, error) = match display {
        WorkerMessage::Configuration {
            request_id,
            apply_status,
            acknowledged_request_id,
            visualization,
            error,
            ..
        } => (
            request_id,
            apply_status,
            acknowledged_request_id,
            visualization,
            error,
        ),
        other => return Err(format!("expected Configuration, got {other:?}").into()),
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
    )?;
    assert_eq!(
        filters.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied
    );
    assert!(filters.message.is_none());
    let filtered_snapshot = expect_snapshot(&filters, "filtered playback")?;
    assert_eq!(filtered_snapshot.filters.len(), 1);
    let first_filter = filtered_snapshot
        .filters
        .first()
        .ok_or("filtered snapshot has no filters")?;
    assert_eq!(first_filter.kind(), event_filters::FilterKind::Polarity);
    let filter_counts = filtered_snapshot
        .filter_counts
        .clone()
        .ok_or_else(|| format!("filtered snapshot missing counts: {filtered_snapshot:?}"))?;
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
    )?;
    assert_eq!(
        bypass.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied
    );
    let bypassed_snapshot = expect_snapshot(&bypass, "bypassed playback")?;
    assert!(bypassed_snapshot.filters_bypassed);
    assert!(bypassed_snapshot.filter_counts.is_none());

    let reset = process.send_replay_command(
        generation,
        7,
        &canonical,
        ReplayOperation::ResetFilters {
            preserve_original_events: true,
        },
    )?;
    assert_eq!(
        reset.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied
    );
    let reset_snapshot = expect_snapshot(&reset, "reset filters")?;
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
    )?;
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
    )?;
    assert_eq!(
        stale.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Rejected
    );
    assert_eq!(
        stale.message.as_deref(),
        Some(contracts::REPLAY_SESSION_GENERATION_STALE)
    );
    process.send(&protocol::encode_command(CommandKind(250))?)?;
    let unknown = process.wait_for(|message| {
        matches!(
            message,
            WorkerMessage::Error { category, .. } if category.as_str() == "command"
        )
    })?;
    let unknown = unknown.message;
    let message = match unknown {
        WorkerMessage::Error { message, .. } => message,
        other => return Err(format!("expected Error message, got {other:?}").into()),
    };
    assert_eq!(message, contracts::UNKNOWN_COMMAND_KIND);
    let shutdown = process.shutdown()?;
    assert_clean_shutdown(&shutdown)?;
    Ok(())
}

#[test]
fn in_out_points_and_ranges_are_acknowledged_and_validated() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("range.mcap");
    let report = fixtures::fixture(&path, 10_000, true)?;
    let canonical = fs::canonicalize(&path)?;
    let mut process = ReplayWorker::spawn_replay(&path, 120.0)?;
    let (generation, snapshot) = assert_initial_messages(&mut process, report.events - 1)?;
    assert_eq!(snapshot.playback.in_point_us(), None);
    assert_eq!(snapshot.playback.out_point_us_exclusive(), None);

    let reply = process.send_replay_command(
        generation,
        1,
        &canonical,
        ReplayOperation::SetInPoint {
            sensor_time_us: 1_000,
        },
    )?;
    assert_eq!(
        reply.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied
    );
    assert!(reply.message.is_none());
    let snapshot = expect_snapshot(&reply, "in-point")?;
    assert_eq!(snapshot.playback.in_point_us(), Some(1_000));
    assert_eq!(snapshot.playback.out_point_us_exclusive(), None);

    let reply = process.send_replay_command(
        generation,
        2,
        &canonical,
        ReplayOperation::SetOutPoint {
            end_us_exclusive: 5_000,
        },
    )?;
    assert_eq!(
        reply.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied
    );
    let snapshot = expect_snapshot(&reply, "out-point")?;
    assert_eq!(snapshot.playback.in_point_us(), Some(1_000));
    assert_eq!(snapshot.playback.out_point_us_exclusive(), Some(5_000));

    let reply = process.send_replay_command(
        generation,
        3,
        &canonical,
        ReplayOperation::SetInPoint {
            sensor_time_us: 5_000,
        },
    )?;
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
    )?;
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
    )?;
    assert_eq!(
        reply.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied
    );
    let snapshot = expect_snapshot(&reply, "range")?;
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
    )?;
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
    )?;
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
    )?;
    assert_eq!(
        reply.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied
    );
    let snapshot = expect_snapshot(&reply, "exclusive-end")?;
    assert_eq!(snapshot.playback.in_point_us(), Some(250));
    assert_eq!(
        snapshot.playback.out_point_us_exclusive(),
        Some(u128::from(report.events))
    );

    let shutdown = process.shutdown()?;
    assert_clean_shutdown(&shutdown)?;
    Ok(())
}

#[test]
fn playback_loop_restarts_at_the_in_point_after_the_out_point() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("loop.mcap");
    let report = fixtures::fixture(&path, 200_000, true)?;
    let canonical = fs::canonicalize(&path)?;
    let mut process = ReplayWorker::spawn_replay(&path, 120.0)?;
    let (generation, _) = assert_initial_messages(&mut process, report.events - 1)?;

    let reply = process.send_replay_command(
        generation,
        1,
        &canonical,
        ReplayOperation::SetInPoint {
            sensor_time_us: 10_000,
        },
    )?;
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
    )?;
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
    )?;
    assert_eq!(
        enabled.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied
    );
    let snapshot = expect_snapshot(&enabled, "loop")?;
    assert_eq!(snapshot.playback.in_point_us(), Some(10_000));
    assert_eq!(snapshot.playback.out_point_us_exclusive(), Some(150_000));
    assert!(snapshot.playing);

    let mut furthest_clock_us = 0;
    let mut restarted = false;
    while !restarted {
        if let WorkerMessage::Diagnostics(diagnostics) = process.next()?
            && let Some(clock_us) = diagnostics.sensor_clock_us
        {
            restarted = furthest_clock_us >= 40_000 && clock_us + 20_000 < furthest_clock_us;
            furthest_clock_us = furthest_clock_us.max(clock_us);
        }
    }
    assert!(restarted);
    let shutdown = process.shutdown()?;
    assert_clean_shutdown(&shutdown)?;
    Ok(())
}

#[test]
fn clip_export_runs_off_the_playback_loop_and_returns_a_receipt() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("export.mcap");
    let output = directory.path().join("clip.mcap");
    let _fixture = fixtures::clip_fixture(&path, 10_000, 150)?;
    let canonical = fs::canonicalize(&path)?;
    let mut process = ReplayWorker::spawn_replay(&path, 120.0)?;
    let (generation, _) = assert_initial_messages(&mut process, 9_999)?;
    let output_path = output
        .to_str()
        .ok_or_else(|| format!("clip output path is not valid UTF-8: {}", output.display()))?
        .to_owned();
    let reply = process.send_replay_command(
        generation,
        1,
        &canonical,
        ReplayOperation::ExportClip {
            start_us: 1_000,
            end_us_exclusive: 5_000,
            clip_mode: ClipExportMode::OriginalEvents,
            output_path: Some(output_path),
            filters: Vec::new(),
        },
    )?;
    assert_eq!(
        reply.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Exported
    );
    let receipt = expect_receipt(&reply, "original clip export")?;
    assert!(reply.message.is_none());
    assert_eq!(receipt.events_written, 4_000);
    assert_eq!(receipt.triggers_written, 27);
    assert_eq!(receipt.output_path, output.to_string_lossy());
    assert_eq!(
        receipt.clip_type,
        protocol::wire::ClipExportMode::OriginalEvents
    );
    let mut reader = NativeReplayReader::open(&output)?;
    reader.index_now()?;
    assert_eq!(reader.info().indexed_event_count, 4_000);
    assert_eq!(reader.info().indexed_trigger_count, 27);
    assert!(reader.info().device_attachment.is_some());
    let applied_filters =
        serde_json::from_str::<Vec<serde_json::Value>>(&receipt.applied_filters_json)?;
    assert!(applied_filters.is_empty());
    let bytes = fs::read(&output)?;
    let summary = mcap::Summary::read(&bytes)?.ok_or("original clip MCAP summary is missing")?;
    let metadata = summary
        .metadata_indexes
        .iter()
        .map(|index| mcap::read::metadata(&bytes, index))
        .collect::<Result<Vec<_>, _>>()?;
    assert!(metadata.iter().any(|record| record.name == "bench"));
    let provenance = metadata
        .iter()
        .find(|record| record.name == "clip_provenance")
        .ok_or("original clip provenance metadata is missing")?;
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
        .ok_or("original clip run_stats metadata is missing")?;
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
        .map(|index| mcap::read::attachment(&bytes, index))
        .collect::<Result<Vec<_>, _>>()?;
    assert!(
        attachments
            .iter()
            .any(|attachment| attachment.name == "device.pcapmsg")
    );
    let completion = attachments
        .iter()
        .find(|attachment| attachment.name == "completion.pcapmsg")
        .ok_or("original clip completion attachment is missing")?;
    let decoded = decode_worker_packet(completion.data.as_ref())?;
    let (total_events, error) = match decoded {
        WorkerMessage::Finished {
            total_events,
            error,
            ..
        } => (total_events, error),
        other => return Err(format!("expected Finished completion packet, got {other:?}").into()),
    };
    assert_eq!(total_events, 4_000);
    assert!(error.is_none());
    let shutdown = process.shutdown()?;
    assert_clean_shutdown(&shutdown)?;
    Ok(())
}

#[test]
fn filtered_derived_clip_export_records_filter_provenance_and_filtered_counts() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("filtered-source.mcap");
    let output = directory.path().join("filtered-clip.mcap");
    let _fixture = fixtures::clip_fixture(&path, 10_000, 150)?;
    let canonical = fs::canonicalize(&path)?;
    let mut process = ReplayWorker::spawn_replay(&path, 120.0)?;
    let (generation, _) = assert_initial_messages(&mut process, 9_999)?;
    let output_path = output
        .to_str()
        .ok_or_else(|| {
            format!(
                "filtered clip output path is not valid UTF-8: {}",
                output.display()
            )
        })?
        .to_owned();
    let reply = process.send_replay_command(
        generation,
        1,
        &canonical,
        ReplayOperation::ExportClip {
            start_us: 1_000,
            end_us_exclusive: 5_000,
            clip_mode: ClipExportMode::FilteredDerived,
            output_path: Some(output_path),
            filters: vec![FilterSpec::Polarity {
                include_on: true,
                include_off: false,
            }],
        },
    )?;
    assert_eq!(
        reply.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Exported
    );
    let receipt = expect_receipt(&reply, "filtered clip export")?;
    assert!(reply.message.is_none());
    assert_eq!(receipt.clip_type, ClipExportMode::FilteredDerived);
    assert_eq!(receipt.events_written, 2_000);
    assert_eq!(receipt.triggers_written, 27);
    assert_eq!(receipt.input_path, canonical.to_string_lossy());
    assert_eq!(receipt.input_size_bytes, fs::metadata(&path)?.len());
    let filters: serde_json::Value = serde_json::from_str(&receipt.applied_filters_json)?;
    let descriptor = filters.get(0).ok_or("applied filters JSON is empty")?;
    assert_eq!(
        descriptor.get("name").and_then(serde_json::Value::as_str),
        Some("PolarityFilter")
    );
    let parameters = descriptor
        .get("parameters")
        .ok_or("PolarityFilter parameters are missing")?;
    assert_eq!(
        parameters
            .get("include_on")
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );
    assert_eq!(
        parameters
            .get("include_off")
            .and_then(serde_json::Value::as_bool),
        Some(false)
    );
    let mut reader = NativeReplayReader::open(&output)?;
    reader.index_now()?;
    assert_eq!(reader.info().indexed_event_count, 2_000);
    assert_eq!(reader.info().indexed_trigger_count, 27);
    assert!(reader.info().device_attachment.is_some());
    let bytes = fs::read(&output)?;
    let summary = mcap::Summary::read(&bytes)?.ok_or("filtered clip MCAP summary is missing")?;
    let metadata = summary
        .metadata_indexes
        .iter()
        .map(|index| mcap::read::metadata(&bytes, index))
        .collect::<Result<Vec<_>, _>>()?;
    let provenance = metadata
        .iter()
        .find(|record| record.name == "clip_provenance")
        .ok_or("filtered clip provenance metadata is missing")?;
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
        .ok_or("filtered clip run_stats metadata is missing")?;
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
        .map(|index| mcap::read::attachment(&bytes, index))
        .collect::<Result<Vec<_>, _>>()?;
    assert!(
        attachments
            .iter()
            .any(|attachment| attachment.name == "device.pcapmsg")
    );
    let completion = attachments
        .iter()
        .find(|attachment| attachment.name == "completion.pcapmsg")
        .ok_or("filtered clip completion attachment is missing")?;
    let decoded = decode_worker_packet(completion.data.as_ref())?;
    let (total_events, error) = match decoded {
        WorkerMessage::Finished {
            total_events,
            error,
            ..
        } => (total_events, error),
        other => return Err(format!("expected Finished completion packet, got {other:?}").into()),
    };
    assert_eq!(total_events, 2_000);
    assert!(error.is_none());
    let shutdown = process.shutdown()?;
    assert_clean_shutdown(&shutdown)?;
    Ok(())
}

#[test]
fn clip_export_failure_paths_are_reported_through_the_worker() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("export-failure.mcap");
    let output = directory.path().join("existing-clip.mcap");
    let _fixture = fixtures::clip_fixture(&path, 10_000, 150)?;
    fs::write(&output, b"existing clip bytes")?;
    let canonical = fs::canonicalize(&path)?;
    let mut process = ReplayWorker::spawn_replay(&path, 120.0)?;
    let (generation, _) = assert_initial_messages(&mut process, 9_999)?;
    let output_path = output
        .to_str()
        .ok_or_else(|| {
            format!(
                "existing clip output path is not valid UTF-8: {}",
                output.display()
            )
        })?
        .to_owned();
    let reply = process.send_replay_command(
        generation,
        1,
        &canonical,
        ReplayOperation::ExportClip {
            start_us: 1_000,
            end_us_exclusive: 5_000,
            clip_mode: ClipExportMode::OriginalEvents,
            output_path: Some(output_path),
            filters: Vec::new(),
        },
    )?;
    let expected_existing = already_exists_message();
    assert_eq!(
        reply.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::ExportFailed,
        "unexpected export outcome in {reply:?}"
    );
    assert!(reply.receipt.is_none());
    assert_eq!(
        reply.message.as_deref(),
        Some(expected_existing.as_str()),
        "unexpected export failure in {reply:?}"
    );
    assert_eq!(fs::read(&output)?, b"existing clip bytes");
    let unfiltered_output = directory
        .path()
        .join("unfiltered-derived.mcap")
        .to_str()
        .ok_or("unfiltered-derived clip path is not valid UTF-8")?
        .to_owned();
    let reply = process.send_replay_command(
        generation,
        2,
        &canonical,
        ReplayOperation::ExportClip {
            start_us: 1_000,
            end_us_exclusive: 5_000,
            clip_mode: ClipExportMode::FilteredDerived,
            output_path: Some(unfiltered_output),
            filters: Vec::new(),
        },
    )?;
    assert_eq!(
        reply.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Rejected
    );
    assert_eq!(
        reply.message.as_deref(),
        Some(contracts::FILTERED_DERIVED_REQUIRES_FILTER)
    );
    let retry_output = directory.path().join("retry-clip.mcap");
    let retry_path = retry_output
        .to_str()
        .ok_or("retry clip output path is not valid UTF-8")?
        .to_owned();
    let retry = process.send_replay_command(
        generation,
        3,
        &canonical,
        ReplayOperation::ExportClip {
            start_us: 1_000,
            end_us_exclusive: 5_000,
            clip_mode: ClipExportMode::OriginalEvents,
            output_path: Some(retry_path),
            filters: Vec::new(),
        },
    )?;
    assert_eq!(
        retry.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Exported,
        "retry export after failure must succeed: {retry:?}"
    );
    let receipt = expect_receipt(&retry, "retry clip export")?;
    assert_eq!(receipt.events_written, 4_000);
    assert!(retry_output.exists());
    let shutdown = process.shutdown()?;
    assert_clean_shutdown(&shutdown)?;

    let missing_attachment_path = directory.path().join("missing-attachment.mcap");
    let missing_attachment_output = directory.path().join("missing-attachment-clip.mcap");
    let _fixture = fixtures::fixture(&missing_attachment_path, 10_000, true)?;
    let missing_canonical = fs::canonicalize(&missing_attachment_path)?;
    let mut process = ReplayWorker::spawn_replay(&missing_attachment_path, 120.0)?;
    let (generation, _) = assert_initial_messages(&mut process, 9_999)?;
    let missing_output = missing_attachment_output
        .to_str()
        .ok_or("missing-attachment clip path is not valid UTF-8")?
        .to_owned();
    let reply = process.send_replay_command(
        generation,
        1,
        &missing_canonical,
        ReplayOperation::ExportClip {
            start_us: 1_000,
            end_us_exclusive: 5_000,
            clip_mode: ClipExportMode::OriginalEvents,
            output_path: Some(missing_output),
            filters: Vec::new(),
        },
    )?;
    expect_export_failed(&reply, contracts::CLIP_SOURCE_MISSING_DEVICE_ATTACHMENT)?;
    assert!(!missing_attachment_output.exists());
    let shutdown = process.shutdown()?;
    assert_clean_shutdown(&shutdown)?;

    let missing_bench_path = directory.path().join("missing-bench.mcap");
    let missing_bench_output = directory.path().join("missing-bench-clip.mcap");
    fixtures::write_clip_source_variant(
        &missing_bench_path,
        ClipSourceVariant::MissingBenchMetadata,
    )?;
    let missing_bench_canonical = fs::canonicalize(&missing_bench_path)?;
    let mut process = ReplayWorker::spawn_replay(&missing_bench_path, 120.0)?;
    let (generation, _) = assert_initial_messages(&mut process, 9_999)?;
    let missing_bench_output_path = missing_bench_output
        .to_str()
        .ok_or("missing-bench clip path is not valid UTF-8")?
        .to_owned();
    let reply = process.send_replay_command(
        generation,
        1,
        &missing_bench_canonical,
        ReplayOperation::ExportClip {
            start_us: 1_000,
            end_us_exclusive: 5_000,
            clip_mode: ClipExportMode::OriginalEvents,
            output_path: Some(missing_bench_output_path),
            filters: Vec::new(),
        },
    )?;
    expect_export_failed(&reply, contracts::CLIP_SOURCE_MISSING_BENCH_METADATA)?;
    assert!(!missing_bench_output.exists());
    let shutdown = process.shutdown()?;
    assert_clean_shutdown(&shutdown)?;
    Ok(())
}

#[test]
fn replay_filter_rejections_preserve_typed_messages_and_state() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("filter-rejections.mcap");
    let report = fixtures::fixture(&path, 10_000, true)?;
    let canonical = fs::canonicalize(&path)?;
    let mut process = ReplayWorker::spawn_replay(&path, 120.0)?;
    let (generation, _) = assert_initial_messages(&mut process, report.events - 1)?;
    let paused = process.send_replay_command(
        generation,
        1,
        &canonical,
        ReplayOperation::SetPlayback { playing: false },
    )?;
    assert_eq!(
        paused.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied
    );
    let polarity = FilterSpec::Polarity {
        include_on: true,
        include_off: false,
    };
    let duplicate = process.send_replay_command(
        generation,
        2,
        &canonical,
        ReplayOperation::SetFilters {
            filters: vec![polarity, polarity],
            preserve_original_events: true,
        },
    )?;
    assert_eq!(
        duplicate.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Rejected
    );
    assert!(duplicate.snapshot.is_none());
    assert_eq!(
        duplicate.message.as_deref(),
        Some(contracts::FILTER_DUPLICATE_KIND)
    );
    let zero_refractory = process.send_replay_command(
        generation,
        3,
        &canonical,
        ReplayOperation::SetFilters {
            filters: vec![FilterSpec::PerPixelRefractory { refractory_us: 0 }],
            preserve_original_events: true,
        },
    )?;
    assert_eq!(
        zero_refractory.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Rejected
    );
    assert!(zero_refractory.snapshot.is_none());
    assert_eq!(
        zero_refractory.message.as_deref(),
        Some(contracts::FILTER_ZERO_REFRACTORY)
    );
    let replace_set = process.send_replay_command(
        generation,
        4,
        &canonical,
        ReplayOperation::SetFilters {
            filters: vec![polarity],
            preserve_original_events: false,
        },
    )?;
    assert_eq!(
        replace_set.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Rejected
    );
    assert_eq!(
        replace_set.message.as_deref(),
        Some(contracts::FILTER_SET_REQUIRES_ORIGINAL)
    );
    let replace_bypass = process.send_replay_command(
        generation,
        5,
        &canonical,
        ReplayOperation::SetBypass {
            bypassed: true,
            preserve_original_events: false,
        },
    )?;
    assert_eq!(
        replace_bypass.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Rejected
    );
    assert_eq!(
        replace_bypass.message.as_deref(),
        Some(contracts::FILTER_BYPASS_REQUIRES_ORIGINAL)
    );
    let replace_reset = process.send_replay_command(
        generation,
        6,
        &canonical,
        ReplayOperation::ResetFilters {
            preserve_original_events: false,
        },
    )?;
    assert_eq!(
        replace_reset.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Rejected
    );
    assert_eq!(
        replace_reset.message.as_deref(),
        Some(contracts::FILTER_RESET_REQUIRES_ORIGINAL)
    );
    let applied = process.send_replay_command(
        generation,
        7,
        &canonical,
        ReplayOperation::SetFilters {
            filters: vec![polarity],
            preserve_original_events: true,
        },
    )?;
    assert_eq!(
        applied.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied,
        "{:?}",
        applied.message
    );
    let snapshot = expect_snapshot(&applied, "filters after rejected requests")?;
    assert_eq!(snapshot.filters.len(), 1);
    let first_filter = snapshot
        .filters
        .first()
        .ok_or("applied filter snapshot has no filters")?;
    assert_eq!(first_filter.kind(), event_filters::FilterKind::Polarity);
    let shutdown = process.shutdown()?;
    assert_clean_shutdown(&shutdown)?;
    Ok(())
}

#[test]
fn replay_worker_rejects_source_without_run_stats_metadata() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("missing-run-stats.mcap");
    fixtures::write_clip_source_variant(&path, ClipSourceVariant::MissingRunStatsMetadata)?;
    let mut process = ReplayWorker::spawn_replay(&path, 120.0)?;
    let error = process.wait_for(|message| matches!(message, WorkerMessage::Error { .. }))?;
    let error = error.message;
    let (category, message) = match error {
        WorkerMessage::Error { category, message } => (category, message),
        other => return Err(format!("expected Error message, got {other:?}").into()),
    };
    assert_eq!(category, DiagnosticCategory::Acquisition);
    assert_eq!(category.as_str(), "acquisition");
    let expected = format!(
        "{} {}",
        contracts::INVALID_REPLAY_SOURCE_PREFIX,
        contracts::REPLAY_SOURCE_MISSING_RUN_STATS
    );
    assert_eq!(message, expected, "unexpected source rejection");
    let shutdown = process.close_stdin_and_wait()?;
    assert_eq!(shutdown.error.as_deref(), Some(expected.as_str()));
    assert!(!shutdown.success);
    assert_eq!(shutdown.exit_code, 2);
    Ok(())
}

#[test]
fn relocate_source_rejects_mismatched_or_missing_recordings() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("relocate-source.mcap");
    let other_path = directory.path().join("relocate-other.mcap");
    let report = fixtures::fixture(&path, 10_000, true)?;
    let _other = fixtures::fixture(&other_path, 5_000, true)?;
    let canonical = fs::canonicalize(&path)?;
    let other_canonical = fs::canonicalize(&other_path)?;
    let missing_canonical = fs::canonicalize(directory.path())?.join("relocate-missing.mcap");
    let mut process = ReplayWorker::spawn_replay(&path, 120.0)?;
    let (generation, _) = assert_initial_messages(&mut process, report.events - 1)?;
    let mismatched = process.send_replay_command(
        generation,
        1,
        &other_canonical,
        ReplayOperation::RelocateSource,
    )?;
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
    )?;
    assert_eq!(
        missing.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Rejected
    );
    let missing_message = missing
        .message
        .as_deref()
        .ok_or_else(|| format!("missing relocation rejection message: {missing:?}"))?;
    assert!(
        missing_message.starts_with(contracts::RELOCATE_SOURCE_FAILED_PREFIX),
        "unexpected relocation failure message: {missing_message}"
    );
    let applied =
        process.send_replay_command(generation, 3, &canonical, ReplayOperation::RelocateSource)?;
    assert_eq!(
        applied.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied
    );
    let _snapshot = applied
        .snapshot
        .clone()
        .ok_or_else(|| format!("expected relocated snapshot, got {applied:?}"))?;
    let shutdown = process.shutdown()?;
    assert_clean_shutdown(&shutdown)?;
    Ok(())
}

#[test]
fn unindexed_fixture_ready_frame_and_seek() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("unindexed.mcap");
    let report = fixtures::fixture(&path, 4_000, false)?;
    let canonical = fs::canonicalize(&path)?;
    let mut process = ReplayWorker::spawn_replay(&path, 120.0)?;
    let (generation, snapshot) = assert_initial_messages(&mut process, report.events - 1)?;
    assert!(snapshot.next_step_target_us.is_some());
    let _first_frame = frame_from(&mut process)?;
    let reply = process.send_replay_command(
        generation,
        1,
        &canonical,
        ReplayOperation::Seek {
            sensor_time_us: 3_000,
        },
    )?;
    assert_eq!(
        reply.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied
    );
    let snapshot = expect_snapshot(&reply, "unindexed seek")?;
    assert_eq!(snapshot.cursor_us, 3_000);
    let seek_frame = frame_at_or_after(&mut process, 3_000)?;
    let sensor_clock_us = match seek_frame {
        WorkerMessage::Frame {
            sensor_clock_us, ..
        } => sensor_clock_us,
        other => return Err(format!("expected seek Frame, got {other:?}").into()),
    };
    assert!(
        sensor_clock_us >= 3_000,
        "seek frame clock {sensor_clock_us} cursor {}",
        snapshot.cursor_us
    );
    let shutdown = process.shutdown()?;
    assert_clean_shutdown(&shutdown)?;
    Ok(())
}

#[test]
fn synthetic_worker_releases_batches_and_writes_a_readable_recording() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let recording = directory.path().join("synthetic.mcap");
    let mut process = ReplayWorker::spawn_synthetic(120.0)?;
    let ready = process.next()?;
    let (source, device) = match ready {
        WorkerMessage::Ready { source, device, .. } => (source, device),
        other => return Err(format!("expected synthetic Ready, got {other:?}").into()),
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
        match process.next()? {
            WorkerMessage::Configuration { .. } => saw_configuration = true,
            WorkerMessage::Diagnostics(_) => saw_diagnostics = true,
            WorkerMessage::Frame { .. } => saw_frame = true,
            other => return Err(format!("unexpected synthetic startup message: {other:?}").into()),
        }
    }
    assert!(saw_configuration);
    assert!(saw_diagnostics);
    assert!(saw_frame);
    let recording_path = recording.to_str().ok_or_else(|| {
        format!(
            "synthetic recording path is not valid UTF-8: {}",
            recording.display()
        )
    })?;
    process.send_command_with_path(CommandKind::StartRecording, recording_path, 20)?;
    process.send_command(CommandKind::ResumePreview)?;
    process.send_command(CommandKind::StopRecording)?;
    let shutdown = process.shutdown()?;
    assert_clean_shutdown(&shutdown)?;
    assert!(shutdown.total_events > 0);
    let reader = NativeReplayReader::open(&recording)?;
    assert!(
        reader
            .info()
            .declared_event_count
            .is_some_and(|count| count > 0)
    );
    assert!(reader.info().device_attachment.is_some());
    Ok(())
}

#[test]
fn device_attachment_is_forwarded_in_ready() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("device.mcap");
    let (device, _report) = fixtures::device_fixture(&path, 1_000, "fixture-serial")?;
    let mut process = ReplayWorker::spawn_replay(&path, 120.0)?;
    let ready = process.next()?;
    let (source, ready_device) = match ready {
        WorkerMessage::Ready {
            source,
            device: Some(ready_device),
            ..
        } => (source, ready_device),
        other => return Err(format!("expected Ready with device, got {other:?}").into()),
    };
    assert_eq!(source, protocol::wire::Source::Replay);
    assert_eq!(ready_device, device);
    let shutdown = process.shutdown()?;
    assert_clean_shutdown(&shutdown)?;
    Ok(())
}

#[test]
fn stdin_eof_finishes_cleanly() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("eof.mcap");
    let report = fixtures::fixture(&path, 1_000, true)?;
    let mut process = ReplayWorker::spawn_replay(&path, 120.0)?;
    assert_initial_messages(&mut process, report.events - 1)?;
    let shutdown = process.close_stdin_and_wait()?;
    assert_clean_shutdown(&shutdown)?;
    assert!(shutdown.total_events <= report.events);
    Ok(())
}

#[test]
fn fatal_control_input_error_finishes_with_error_and_nonzero_exit() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("fatal-control.mcap");
    let report = fixtures::fixture(&path, 1_000, true)?;
    let mut process = ReplayWorker::spawn_replay(&path, 120.0)?;
    assert_initial_messages(&mut process, report.events - 1)?;
    process.send(&[0xff, 0xff, 0xff, 0xff])?;
    let error = process.wait_for(|message| matches!(message, WorkerMessage::Error { .. }))?;
    let error = error.message;
    let (category, message) = match error {
        WorkerMessage::Error { category, message } => (category, message),
        other => return Err(format!("expected fatal Error, got {other:?}").into()),
    };
    assert_eq!(category, DiagnosticCategory::Control);
    assert_eq!(message, contracts::CONTROL_INPUT_TOO_LARGE);
    let shutdown = process.close_stdin_and_wait()?;
    assert_eq!(
        shutdown.error.as_deref(),
        Some(contracts::CONTROL_INPUT_TOO_LARGE)
    );
    assert!(!shutdown.success);
    assert_eq!(shutdown.exit_code, 3);

    let mut synthetic = ReplayWorker::spawn_synthetic(120.0)?;
    synthetic.send(&[0xff, 0xff, 0xff, 0xff])?;
    let error = synthetic.wait_for(|message| matches!(message, WorkerMessage::Error { .. }))?;
    let error = error.message;
    let (category, message) = match error {
        WorkerMessage::Error { category, message } => (category, message),
        other => return Err(format!("expected synthetic fatal Error, got {other:?}").into()),
    };
    assert_eq!(category, DiagnosticCategory::Control);
    assert_eq!(message, contracts::CONTROL_INPUT_TOO_LARGE);
    let shutdown = synthetic.close_stdin_and_wait()?;
    assert_eq!(
        shutdown.error.as_deref(),
        Some(contracts::CONTROL_INPUT_TOO_LARGE)
    );
    assert!(!shutdown.success);
    assert_eq!(shutdown.exit_code, 3);
    Ok(())
}

#[test]
fn post_open_invalid_device_attachment_emits_error_and_finished() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("invalid-device.mcap");
    fixtures::write_clip_source_variant(&path, ClipSourceVariant::InvalidDeviceAttachment)?;
    let mut process = ReplayWorker::spawn_replay(&path, 120.0)?;
    let error = process.wait_for(|message| matches!(message, WorkerMessage::Error { .. }))?;
    let error = error.message;
    let (category, message) = match error {
        WorkerMessage::Error { category, message } => (category, message),
        other => return Err(format!("expected invalid-device Error, got {other:?}").into()),
    };
    assert_eq!(category, DiagnosticCategory::Acquisition);
    assert_eq!(
        message,
        format!(
            "device attachment decode: {}",
            contracts::PROTOCOL_TOO_LARGE
        )
    );
    let shutdown = process.close_stdin_and_wait()?;
    assert_eq!(shutdown.error.as_deref(), Some(message.as_str()));
    assert!(!shutdown.success);
    assert_eq!(shutdown.exit_code, 3);
    Ok(())
}

#[test]
fn filter_change_commits_first_batch_counts_and_paused_preview_state() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("filter-refresh.mcap");
    let report = fixtures::fixture(&path, 10_000, true)?;
    let canonical = fs::canonicalize(&path)?;
    let mut process = ReplayWorker::spawn_replay(&path, 120.0)?;
    let (generation, _) = assert_initial_messages(&mut process, report.events - 1)?;
    let paused = process.send_replay_command(
        generation,
        1,
        &canonical,
        ReplayOperation::SetPlayback { playing: false },
    )?;
    assert_eq!(
        paused.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied
    );
    process.send_command(CommandKind::PausePreview)?;
    let before = process.wait_for(|message| {
        matches!(
            message,
            WorkerMessage::Diagnostics(diagnostics) if diagnostics.preview_paused
        )
    })?;
    let before = before.message;
    let before = match before {
        WorkerMessage::Diagnostics(before) => before,
        other => return Err(format!("expected paused Diagnostics, got {other:?}").into()),
    };
    let before_events = before.total_events.ok_or_else(|| {
        format!("diagnostics before filters are missing total_events: {before:?}")
    })?;
    process.send_command(CommandKind::ResumePreview)?;
    process.wait_for(|message| {
        matches!(
            message,
            WorkerMessage::Diagnostics(diagnostics) if !diagnostics.preview_paused
        )
    })?;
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
    )?;
    assert_eq!(
        filters.outcome,
        protocol::wire::ReplayAnalysisOutcomeKind::Applied,
        "{:?}",
        filters.message
    );
    let snapshot = expect_snapshot(&filters, "filter refresh")?;
    let counts = snapshot
        .filter_counts
        .clone()
        .ok_or_else(|| format!("filter refresh snapshot has no counts: {snapshot:?}"))?;
    assert!(counts.retained_count > 0);
    let after_events = before_events + counts.retained_count;
    let after = process.wait_for(|message| {
        matches!(
            message,
            WorkerMessage::Diagnostics(diagnostics)
                if diagnostics.total_events == Some(after_events)
        )
    })?;
    let after = after.message;
    let after = match after {
        WorkerMessage::Diagnostics(after) => after,
        other => return Err(format!("expected refreshed Diagnostics, got {other:?}").into()),
    };
    assert_eq!(after.total_events, Some(after_events));
    let shutdown = process.shutdown()?;
    assert_clean_shutdown(&shutdown)?;
    Ok(())
}

#[test]
fn direct_clip_export_rejects_invalid_ranges_filters_and_missing_source_components()
-> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let input = directory.path().join("source.mcap");
    let _fixture = fixtures::clip_fixture(&input, 10_000, 150)?;
    let cancel = Arc::new(AtomicBool::new(false));
    let cases: [(
        &str,
        u64,
        u64,
        replay_clip::ClipMode,
        Vec<FilterSpec>,
        &str,
        fn(&replay_clip::ClipError) -> bool,
    ); 2] = [
        (
            "empty-range.mcap",
            5_000,
            5_000,
            replay_clip::ClipMode::OriginalEvents,
            Vec::new(),
            contracts::CLIP_RANGE_MUST_BE_ORDERED,
            |error| matches!(error, replay_clip::ClipError::InvalidWindow),
        ),
        (
            "empty-filter.mcap",
            1_000,
            5_000,
            replay_clip::ClipMode::FilteredDerived,
            Vec::new(),
            contracts::FILTERED_DERIVED_REQUIRES_FILTER,
            |error| matches!(error, replay_clip::ClipError::MissingFilter),
        ),
    ];
    for (name, start_us, end_us_exclusive, mode, filters, expected, variant_matches) in cases {
        let output = directory.path().join(name);
        let result = replay_clip::export_clip(
            &input,
            &output,
            start_us,
            end_us_exclusive,
            mode,
            &filters,
            1,
            &cancel,
            |_| {},
        );
        let error = expect_clip_error(result, "invalid clip request must be rejected")?;
        assert!(
            variant_matches(&error),
            "unexpected clip request error variant: {error:?}"
        );
        assert_eq!(error.to_string(), expected);
        assert_no_clip_source(&error)?;
        assert!(!output.exists());
    }
    let variants: [(ClipSourceVariant, &str, fn(&replay_clip::ClipError) -> bool); 4] = [
        (
            ClipSourceVariant::MissingSummary,
            contracts::CLIP_SOURCE_MISSING_SUMMARY,
            |error| matches!(error, replay_clip::ClipError::MissingSummary),
        ),
        (
            ClipSourceVariant::MissingBenchMetadata,
            contracts::CLIP_SOURCE_MISSING_BENCH_METADATA,
            |error| matches!(error, replay_clip::ClipError::MissingBenchMetadata),
        ),
        (
            ClipSourceVariant::MissingRunStatsMetadata,
            contracts::CLIP_SOURCE_MISSING_RUN_STATS,
            |error| matches!(error, replay_clip::ClipError::MissingRunStatsMetadata),
        ),
        (
            ClipSourceVariant::MissingDeviceAttachment,
            contracts::CLIP_SOURCE_MISSING_DEVICE_ATTACHMENT,
            |error| matches!(error, replay_clip::ClipError::MissingDeviceAttachment),
        ),
    ];
    for (variant, expected, variant_matches) in variants {
        let variant_input = directory.path().join(format!("{variant:?}.mcap"));
        let output = directory.path().join(format!("{variant:?}-clip.mcap"));
        fixtures::write_clip_source_variant(&variant_input, variant)?;
        let result = replay_clip::export_clip(
            &variant_input,
            &output,
            1_000,
            5_000,
            replay_clip::ClipMode::OriginalEvents,
            &[],
            1,
            &cancel,
            |_| {},
        );
        let error = expect_clip_error(result, "invalid clip source must be rejected")?;
        assert!(
            variant_matches(&error),
            "unexpected clip source error variant: {error:?}"
        );
        assert_eq!(error.to_string(), expected);
        assert_no_clip_source(&error)?;
        assert!(!output.exists());
    }
    let invalid_attachment_input = directory.path().join("invalid-attachment.mcap");
    let invalid_attachment_output = directory.path().join("invalid-attachment-clip.mcap");
    fixtures::write_clip_source_variant(
        &invalid_attachment_input,
        ClipSourceVariant::InvalidDeviceAttachment,
    )?;
    let result = replay_clip::export_clip(
        &invalid_attachment_input,
        &invalid_attachment_output,
        1_000,
        5_000,
        replay_clip::ClipMode::OriginalEvents,
        &[],
        1,
        &cancel,
        |_| {},
    );
    let error = expect_clip_error(result, "invalid device attachment must be rejected")?;
    match &error {
        replay_clip::ClipError::InvalidDeviceAttachment { source } => {
            assert!(matches!(
                source,
                native_replay::replay_protocol::ReplayProtocolError::Protocol { .. }
            ));
        }
        other => {
            return Err(format!(
                "expected ClipError::InvalidDeviceAttachment, got {other:?}"
            )
            .into());
        }
    }
    let protocol_source = clip_source(&error)?;
    let replay_protocol_error = protocol_source
        .downcast_ref::<native_replay::replay_protocol::ReplayProtocolError>()
        .ok_or_else(|| {
            format!("invalid attachment source must be ReplayProtocolError: {protocol_source}")
        })?;
    assert!(matches!(
        replay_protocol_error,
        native_replay::replay_protocol::ReplayProtocolError::Protocol { .. }
    ));
    let protocol_leaf = clip_source(protocol_source)?;
    assert!(
        protocol_leaf
            .downcast_ref::<capture_protocol_core::ProtocolError>()
            .is_some()
    );
    let message = error.to_string();
    assert!(
        message.starts_with(contracts::CLIP_SOURCE_INVALID_DEVICE_ATTACHMENT),
        "unexpected invalid attachment rejection: {message}"
    );
    assert!(!invalid_attachment_output.exists());
    assert_no_partial_entries(directory.path())?;
    Ok(())
}

#[test]
fn direct_clip_export_refuses_overwrite_without_touching_existing_output() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let input = directory.path().join("source.mcap");
    let output = directory.path().join("clip.mcap");
    let _fixture = fixtures::clip_fixture(&input, 10_000, 150)?;
    fs::write(&output, b"preexisting clip")?;
    let cancel = Arc::new(AtomicBool::new(false));
    let result = replay_clip::export_clip(
        &input,
        &output,
        1_000,
        5_000,
        replay_clip::ClipMode::OriginalEvents,
        &[],
        1,
        &cancel,
        |_| {},
    );
    let error = expect_clip_error(result, "overwrite must be rejected")?;
    match &error {
        replay_clip::ClipError::OutputExists { source } => {
            assert_eq!(source.kind(), io::ErrorKind::AlreadyExists);
        }
        other => {
            return Err(format!("expected ClipError::OutputExists, got {other:?}").into());
        }
    }
    assert_eq!(error.to_string(), already_exists_message());
    let source = clip_source(&error)?;
    let io_error = source
        .downcast_ref::<io::Error>()
        .ok_or_else(|| format!("overwrite source must be io::Error: {source}"))?;
    assert_eq!(io_error.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(&output)?, b"preexisting clip");
    assert_no_partial_entries(directory.path())?;
    Ok(())
}

#[test]
fn direct_clip_export_cancels_and_removes_partial_output() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let input = directory.path().join("source.mcap");
    let output = directory.path().join("clip.mcap");
    let _fixture = fixtures::clip_fixture(&input, 100_000, 150)?;
    let cancel = Arc::new(AtomicBool::new(false));
    let progress_flag = Arc::clone(&cancel);
    let result = replay_clip::export_clip(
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
    );
    let error = expect_clip_error(result, "cancelled export must fail")?;
    assert_eq!(error.to_string(), contracts::CLIP_EXPORT_CANCELLED);
    assert_no_clip_source(&error)?;
    assert_cancelled(error)?;
    assert!(!output.exists());
    assert_no_partial_entries(directory.path())?;
    let cancelled_before_start = Arc::new(AtomicBool::new(true));
    let result = replay_clip::export_clip(
        &input,
        &output,
        1_000,
        90_000,
        replay_clip::ClipMode::OriginalEvents,
        &[],
        1,
        &cancelled_before_start,
        |_| {},
    );
    let error = expect_clip_error(result, "pre-cancelled export must fail")?;
    assert_eq!(error.to_string(), contracts::CLIP_EXPORT_CANCELLED);
    assert_no_clip_source(&error)?;
    assert_cancelled(error)?;
    assert!(!output.exists());
    assert_no_partial_entries(directory.path())?;
    Ok(())
}

#[test]
fn direct_clip_export_rechecks_source_identity_during_export() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let input = directory.path().join("source.mcap");
    let output = directory.path().join("clip.mcap");
    let _fixture = fixtures::clip_fixture(&input, 100_000, 150)?;
    let cancel = Arc::new(AtomicBool::new(false));
    let mutation_path = input.clone();
    let mutation_flag = Arc::new(AtomicBool::new(false));
    let mut mutation_error: Option<io::Error> = None;
    let result = replay_clip::export_clip(
        &input,
        &output,
        1_000,
        90_000,
        replay_clip::ClipMode::OriginalEvents,
        &[],
        1,
        &cancel,
        |_| {
            if !mutation_flag.swap(true, Ordering::AcqRel) {
                let mutation = OpenOptions::new()
                    .append(true)
                    .open(&mutation_path)
                    .and_then(|mut file| {
                        file.write_all(b"x")?;
                        file.sync_all()
                    });
                if let Err(error) = mutation {
                    mutation_error = Some(error);
                }
            }
        },
    );
    if let Some(error) = mutation_error {
        let boxed: Box<dyn std::error::Error> = Box::new(error);
        return Err(boxed);
    }
    let error = expect_clip_error(result, "mutated source must be rejected")?;
    assert_eq!(
        error.to_string(),
        format!(
            "{} {}",
            contracts::REPLAY_READ_FAILED_PREFIX,
            NativeReplayError::SourceChanged
        )
    );
    match &error {
        replay_clip::ClipError::ReplayRead { source } => {
            assert!(matches!(source, NativeReplayError::SourceChanged));
        }
        other => {
            return Err(format!("expected ClipError::ReplayRead, got {other:?}").into());
        }
    }
    let replay_source = clip_source(&error)?;
    assert!(matches!(
        replay_source.downcast_ref::<NativeReplayError>(),
        Some(NativeReplayError::SourceChanged)
    ));
    assert!(!output.exists());
    assert_no_partial_entries(directory.path())?;

    let replace_input = directory.path().join("replace-source.mcap");
    let replace_output = directory.path().join("replace-clip.mcap");
    let replacement = directory.path().join("replacement-source.mcap");
    let _fixture = fixtures::clip_fixture(&replace_input, 10_000, 150)?;
    let replace_cancel = Arc::new(AtomicBool::new(false));
    let mut replaced = false;
    let mut replacement_error: Option<io::Error> = None;
    let result = replay_clip::export_clip(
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
                let replacement_result = fs::copy(&replace_input, &replacement)
                    .and_then(|_| fs::rename(&replacement, &replace_input));
                if let Err(error) = replacement_result {
                    replacement_error = Some(error);
                }
            }
        },
    );
    if let Some(error) = replacement_error {
        let boxed: Box<dyn std::error::Error> = Box::new(error);
        return Err(boxed);
    }
    assert!(replaced, "source replacement callback did not run");
    let error = expect_clip_error(result, "replaced source must not be published")?;
    assert_eq!(
        error.to_string(),
        format!(
            "{} {}",
            contracts::REPLAY_READ_FAILED_PREFIX,
            NativeReplayError::SourceChanged
        )
    );
    match &error {
        replay_clip::ClipError::ReplayRead { source } => {
            assert!(matches!(source, NativeReplayError::SourceChanged));
        }
        other => {
            return Err(format!("expected ClipError::ReplayRead, got {other:?}").into());
        }
    }
    let replay_source = clip_source(&error)?;
    assert!(matches!(
        replay_source.downcast_ref::<NativeReplayError>(),
        Some(NativeReplayError::SourceChanged)
    ));
    assert!(!replace_output.exists());
    assert_no_partial_entries(directory.path())?;
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StorageOperation {
    CreateTemporary,
    Write,
    Flush,
    SyncFile,
    HardLink,
    Rename,
    RemoveFile,
    SyncDirectory,
    InspectOutput,
    SourceMetadata,
}

impl StorageOperation {
    fn label(self) -> &'static str {
        match self {
            Self::CreateTemporary => "create_temporary",
            Self::Write => "write",
            Self::Flush => "flush",
            Self::SyncFile => "sync_file",
            Self::HardLink => "hard_link",
            Self::Rename => "rename",
            Self::RemoveFile => "remove_file",
            Self::SyncDirectory => "sync_directory",
            Self::InspectOutput => "inspect_output",
            Self::SourceMetadata => "source_metadata",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FaultAction {
    IoError(io::ErrorKind),
    CancelAfter,
    SourceChanged,
}

#[derive(Clone, Copy, Debug)]
struct FaultRule {
    operation: StorageOperation,
    occurrence: u32,
    action: FaultAction,
}

#[derive(Debug)]
struct FaultRuleState {
    operation: StorageOperation,
    occurrence: u32,
    seen: u32,
    consumed: bool,
    action: FaultAction,
}

#[derive(Debug)]
struct FaultState {
    rules: Vec<FaultRuleState>,
    cancel: Option<Arc<AtomicBool>>,
}

impl FaultState {
    fn take(&mut self, operation: StorageOperation) -> Option<FaultAction> {
        for rule in &mut self.rules {
            if rule.consumed || rule.operation != operation {
                continue;
            }
            rule.seen = rule.seen.saturating_add(1);
            if rule.seen == rule.occurrence {
                rule.consumed = true;
                return Some(rule.action);
            }
        }
        None
    }

    fn trigger_cancel(&self) -> io::Result<()> {
        match &self.cancel {
            Some(cancel) => {
                cancel.store(true, Ordering::Release);
                Ok(())
            }
            None => Err(io::Error::other(
                "clip storage cancel fault requires a cancel flag",
            )),
        }
    }
}

fn injected_error(operation: StorageOperation, kind: io::ErrorKind) -> io::Error {
    io::Error::new(
        kind,
        format!(
            "injected clip storage failure at {}",
            operation.label()
        ),
    )
}

fn unsupported_fault(operation: StorageOperation, action: FaultAction) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!(
            "unsupported clip storage fault {action:?} at {}",
            operation.label()
        ),
    )
}

#[derive(Clone)]
struct FaultStorage {
    inner: RealClipStorage,
    state: Rc<RefCell<FaultState>>,
}

impl FaultStorage {
    fn new(rules: Vec<FaultRule>, cancel: Option<Arc<AtomicBool>>) -> Self {
        Self {
            inner: RealClipStorage,
            state: Rc::new(RefCell::new(FaultState {
                rules: rules
                    .into_iter()
                    .map(|rule| FaultRuleState {
                        operation: rule.operation,
                        occurrence: rule.occurrence,
                        seen: 0,
                        consumed: false,
                        action: rule.action,
                    })
                    .collect(),
                cancel,
            })),
        }
    }

    fn take(&self, operation: StorageOperation) -> Option<FaultAction> {
        self.state.borrow_mut().take(operation)
    }
}

struct FaultFile {
    inner: fs::File,
    state: Rc<RefCell<FaultState>>,
}

impl Write for FaultFile {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let fault = self.state.borrow_mut().take(StorageOperation::Write);
        match fault {
            Some(FaultAction::IoError(kind)) => {
                Err(injected_error(StorageOperation::Write, kind))
            }
            Some(FaultAction::CancelAfter) => {
                let written = self.inner.write(buffer)?;
                self.state.borrow().trigger_cancel()?;
                Ok(written)
            }
            Some(action) => Err(unsupported_fault(StorageOperation::Write, action)),
            None => self.inner.write(buffer),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        let fault = self.state.borrow_mut().take(StorageOperation::Flush);
        match fault {
            Some(FaultAction::IoError(kind)) => {
                Err(injected_error(StorageOperation::Flush, kind))
            }
            Some(FaultAction::CancelAfter) => {
                self.inner.flush()?;
                self.state.borrow().trigger_cancel()?;
                Ok(())
            }
            Some(action) => Err(unsupported_fault(StorageOperation::Flush, action)),
            None => self.inner.flush(),
        }
    }
}

impl Seek for FaultFile {
    fn seek(&mut self, position: io::SeekFrom) -> io::Result<u64> {
        self.inner.seek(position)
    }
}

impl ClipStorageFile for FaultFile {
    fn sync_file(&mut self) -> io::Result<()> {
        let fault = self.state.borrow_mut().take(StorageOperation::SyncFile);
        match fault {
            Some(FaultAction::IoError(kind)) => {
                Err(injected_error(StorageOperation::SyncFile, kind))
            }
            Some(FaultAction::CancelAfter) => {
                self.inner.sync_all()?;
                self.state.borrow().trigger_cancel()?;
                Ok(())
            }
            Some(action) => Err(unsupported_fault(StorageOperation::SyncFile, action)),
            None => self.inner.sync_all(),
        }
    }
}

impl ClipStorage for FaultStorage {
    type File = FaultFile;

    fn create_new(&self, path: &Path) -> io::Result<Self::File> {
        match self.take(StorageOperation::CreateTemporary) {
            Some(FaultAction::IoError(kind)) => {
                Err(injected_error(StorageOperation::CreateTemporary, kind))
            }
            Some(action) => Err(unsupported_fault(StorageOperation::CreateTemporary, action)),
            None => self.inner.create_new(path).map(|inner| FaultFile {
                inner,
                state: Rc::clone(&self.state),
            }),
        }
    }

    fn hard_link(&self, source: &Path, destination: &Path) -> io::Result<()> {
        match self.take(StorageOperation::HardLink) {
            Some(FaultAction::IoError(kind)) => {
                Err(injected_error(StorageOperation::HardLink, kind))
            }
            Some(action) => Err(unsupported_fault(StorageOperation::HardLink, action)),
            None => self.inner.hard_link(source, destination),
        }
    }

    fn rename(&self, source: &Path, destination: &Path) -> io::Result<()> {
        match self.take(StorageOperation::Rename) {
            Some(FaultAction::IoError(kind)) => {
                Err(injected_error(StorageOperation::Rename, kind))
            }
            Some(action) => Err(unsupported_fault(StorageOperation::Rename, action)),
            None => self.inner.rename(source, destination),
        }
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        match self.take(StorageOperation::RemoveFile) {
            Some(FaultAction::IoError(kind)) => {
                Err(injected_error(StorageOperation::RemoveFile, kind))
            }
            Some(action) => Err(unsupported_fault(StorageOperation::RemoveFile, action)),
            None => self.inner.remove_file(path),
        }
    }

    fn sync_directory(&self, directory: &Path) -> io::Result<()> {
        match self.take(StorageOperation::SyncDirectory) {
            Some(FaultAction::IoError(kind)) => {
                Err(injected_error(StorageOperation::SyncDirectory, kind))
            }
            Some(action) => Err(unsupported_fault(StorageOperation::SyncDirectory, action)),
            None => self.inner.sync_directory(directory),
        }
    }

    fn output_len(&self, path: &Path) -> io::Result<u64> {
        match self.take(StorageOperation::InspectOutput) {
            Some(FaultAction::IoError(kind)) => {
                Err(injected_error(StorageOperation::InspectOutput, kind))
            }
            Some(action) => Err(unsupported_fault(StorageOperation::InspectOutput, action)),
            None => self.inner.output_len(path),
        }
    }

    fn source_metadata(&self, path: &Path) -> io::Result<ClipSourceMetadata> {
        match self.take(StorageOperation::SourceMetadata) {
            Some(FaultAction::IoError(kind)) => {
                Err(injected_error(StorageOperation::SourceMetadata, kind))
            }
            Some(FaultAction::SourceChanged) => {
                let mut metadata = self.inner.source_metadata(path)?;
                metadata.size_bytes = metadata.size_bytes.saturating_add(1);
                Ok(metadata)
            }
            Some(action) => Err(unsupported_fault(StorageOperation::SourceMetadata, action)),
            None => self.inner.source_metadata(path),
        }
    }
}

fn assert_io_source_kind(
    error: &replay_clip::ClipError,
    expected: io::ErrorKind,
) -> TestResult<()> {
    let source = clip_source(error)?;
    let io_error = source
        .downcast_ref::<io::Error>()
        .ok_or_else(|| format!("clip error source must be io::Error: {source}"))?;
    if io_error.kind() != expected {
        return Err(format!(
            "clip error io source kind mismatch: expected {expected:?}, got {:?}",
            io_error.kind()
        )
        .into());
    }
    Ok(())
}

#[test]
fn clip_storage_faults_cover_create_write_flush_sync_and_cancel() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let input = directory.path().join("source.mcap");
    let _fixture = fixtures::clip_fixture(&input, 10_000, 150)?;
    let cancel = Arc::new(AtomicBool::new(false));

    let create_output = directory.path().join("create-fault.mcap");
    let create_storage = FaultStorage::new(
        vec![FaultRule {
            operation: StorageOperation::CreateTemporary,
            occurrence: 1,
            action: FaultAction::IoError(io::ErrorKind::PermissionDenied),
        }],
        None,
    );
    let error = expect_clip_error(
        replay_clip::export_clip_with_storage(
            &create_storage,
            &input,
            &create_output,
            1_000,
            5_000,
            replay_clip::ClipMode::OriginalEvents,
            &[],
            1,
            &cancel,
            |_| {},
        ),
        "create fault must fail",
    )?;
    match &error {
        replay_clip::ClipError::CreateTemporary { .. } => {}
        other => {
            return Err(format!("expected ClipError::CreateTemporary, got {other:?}").into());
        }
    }
    assert_io_source_kind(&error, io::ErrorKind::PermissionDenied)?;
    assert!(!create_output.exists());
    assert_eq!(partial_entry_count(directory.path())?, 0);

    let write_output = directory.path().join("write-fault.mcap");
    let write_storage = FaultStorage::new(
        vec![FaultRule {
            operation: StorageOperation::Write,
            occurrence: 1,
            action: FaultAction::IoError(io::ErrorKind::WriteZero),
        }],
        None,
    );
    let error = expect_clip_error(
        replay_clip::export_clip_with_storage(
            &write_storage,
            &input,
            &write_output,
            1_000,
            5_000,
            replay_clip::ClipMode::OriginalEvents,
            &[],
            1,
            &cancel,
            |_| {},
        ),
        "write fault must fail",
    )?;
    match &error {
        replay_clip::ClipError::CreateMcapWriter { source }
        | replay_clip::ClipError::WriteMcapSchema { source }
        | replay_clip::ClipError::WriteMcapChannel { source }
        | replay_clip::ClipError::WriteMcapMetadata { source }
        | replay_clip::ClipError::WriteMcapAttachment { source }
        | replay_clip::ClipError::WriteMcapMessage { source }
        | replay_clip::ClipError::FinishMcap { source } => {
            assert!(matches!(source, mcap::McapError::Io(_)));
        }
        other => {
            return Err(format!("expected MCAP write clip error, got {other:?}").into());
        }
    }
    let mcap_source = clip_source(&error)?;
    assert!(mcap_source.downcast_ref::<mcap::McapError>().is_some());
    let io_leaf = clip_source(mcap_source)?;
    let io_error = io_leaf
        .downcast_ref::<io::Error>()
        .ok_or_else(|| format!("MCAP write fault source must be io::Error: {io_leaf}"))?;
    assert_eq!(io_error.kind(), io::ErrorKind::WriteZero);
    assert!(!write_output.exists());
    assert_eq!(partial_entry_count(directory.path())?, 0);

    let flush_output = directory.path().join("flush-fault.mcap");
    let flush_storage = FaultStorage::new(
        vec![FaultRule {
            operation: StorageOperation::Flush,
            occurrence: 2,
            action: FaultAction::IoError(io::ErrorKind::BrokenPipe),
        }],
        None,
    );
    let error = expect_clip_error(
        replay_clip::export_clip_with_storage(
            &flush_storage,
            &input,
            &flush_output,
            1_000,
            5_000,
            replay_clip::ClipMode::OriginalEvents,
            &[],
            1,
            &cancel,
            |_| {},
        ),
        "flush fault must fail",
    )?;
    match &error {
        replay_clip::ClipError::FlushOutput { .. } => {}
        other => {
            return Err(format!("expected ClipError::FlushOutput, got {other:?}").into());
        }
    }
    assert_io_source_kind(&error, io::ErrorKind::BrokenPipe)?;
    assert!(!flush_output.exists());
    assert_eq!(partial_entry_count(directory.path())?, 0);

    let sync_output = directory.path().join("sync-fault.mcap");
    let sync_storage = FaultStorage::new(
        vec![FaultRule {
            operation: StorageOperation::SyncFile,
            occurrence: 1,
            action: FaultAction::IoError(io::ErrorKind::PermissionDenied),
        }],
        None,
    );
    let error = expect_clip_error(
        replay_clip::export_clip_with_storage(
            &sync_storage,
            &input,
            &sync_output,
            1_000,
            5_000,
            replay_clip::ClipMode::OriginalEvents,
            &[],
            1,
            &cancel,
            |_| {},
        ),
        "sync fault must fail",
    )?;
    match &error {
        replay_clip::ClipError::SyncOutput { .. } => {}
        other => {
            return Err(format!("expected ClipError::SyncOutput, got {other:?}").into());
        }
    }
    assert_io_source_kind(&error, io::ErrorKind::PermissionDenied)?;
    assert!(!sync_output.exists());
    assert_eq!(partial_entry_count(directory.path())?, 0);

    let cancel_output = directory.path().join("cancel-fault.mcap");
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let cancel_storage = FaultStorage::new(
        vec![FaultRule {
            operation: StorageOperation::SyncFile,
            occurrence: 1,
            action: FaultAction::CancelAfter,
        }],
        Some(Arc::clone(&cancel_flag)),
    );
    let error = expect_clip_error(
        replay_clip::export_clip_with_storage(
            &cancel_storage,
            &input,
            &cancel_output,
            1_000,
            5_000,
            replay_clip::ClipMode::OriginalEvents,
            &[],
            1,
            &cancel_flag,
            |_| {},
        ),
        "cancel after sync must fail",
    )?;
    assert!(cancel_flag.load(Ordering::Acquire));
    assert_eq!(error.to_string(), contracts::CLIP_EXPORT_CANCELLED);
    assert_no_clip_source(&error)?;
    assert_cancelled(error)?;
    assert!(!cancel_output.exists());
    assert_eq!(partial_entry_count(directory.path())?, 0);
    Ok(())
}

#[test]
fn clip_storage_faults_cover_publication_and_cleanup() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let input = directory.path().join("source.mcap");
    let _fixture = fixtures::clip_fixture(&input, 10_000, 150)?;
    let cancel = Arc::new(AtomicBool::new(false));

    let hard_link_output = directory.path().join("hard-link-fault.mcap");
    let hard_link_storage = FaultStorage::new(
        vec![FaultRule {
            operation: StorageOperation::HardLink,
            occurrence: 1,
            action: FaultAction::IoError(io::ErrorKind::PermissionDenied),
        }],
        None,
    );
    let error = expect_clip_error(
        replay_clip::export_clip_with_storage(
            &hard_link_storage,
            &input,
            &hard_link_output,
            1_000,
            5_000,
            replay_clip::ClipMode::OriginalEvents,
            &[],
            1,
            &cancel,
            |_| {},
        ),
        "hard-link fault must fail",
    )?;
    match &error {
        replay_clip::ClipError::PublishOutput { .. } => {}
        other => {
            return Err(format!("expected ClipError::PublishOutput, got {other:?}").into());
        }
    }
    assert_io_source_kind(&error, io::ErrorKind::PermissionDenied)?;
    assert!(!hard_link_output.exists());
    assert_eq!(partial_entry_count(directory.path())?, 0);

    let existing_output = directory.path().join("existing.mcap");
    fs::write(&existing_output, b"known-good")?;
    let overwrite_storage = FaultStorage::new(Vec::new(), None);
    let error = expect_clip_error(
        replay_clip::export_clip_with_storage(
            &overwrite_storage,
            &input,
            &existing_output,
            1_000,
            5_000,
            replay_clip::ClipMode::OriginalEvents,
            &[],
            1,
            &cancel,
            |_| {},
        ),
        "existing output must be preserved",
    )?;
    match &error {
        replay_clip::ClipError::OutputExists { source } => {
            assert_eq!(source.kind(), io::ErrorKind::AlreadyExists);
        }
        other => {
            return Err(format!("expected ClipError::OutputExists, got {other:?}").into());
        }
    }
    assert_eq!(error.to_string(), already_exists_message());
    assert_io_source_kind(&error, io::ErrorKind::AlreadyExists)?;
    assert_eq!(fs::read(&existing_output)?, b"known-good");
    assert_eq!(partial_entry_count(directory.path())?, 0);

    let inspect_output = directory.path().join("inspect-fault.mcap");
    let inspect_storage = FaultStorage::new(
        vec![FaultRule {
            operation: StorageOperation::InspectOutput,
            occurrence: 1,
            action: FaultAction::IoError(io::ErrorKind::BrokenPipe),
        }],
        None,
    );
    let error = expect_clip_error(
        replay_clip::export_clip_with_storage(
            &inspect_storage,
            &input,
            &inspect_output,
            1_000,
            5_000,
            replay_clip::ClipMode::OriginalEvents,
            &[],
            1,
            &cancel,
            |_| {},
        ),
        "inspect output fault must fail",
    )?;
    match &error {
        replay_clip::ClipError::InspectOutput { .. } => {}
        other => {
            return Err(format!("expected ClipError::InspectOutput, got {other:?}").into());
        }
    }
    assert_io_source_kind(&error, io::ErrorKind::BrokenPipe)?;
    assert!(inspect_output.exists());
    assert_eq!(partial_entry_count(directory.path())?, 0);

    let publish_sync_output = directory.path().join("publish-sync-fault.mcap");
    let publish_sync_storage = FaultStorage::new(
        vec![FaultRule {
            operation: StorageOperation::SyncDirectory,
            occurrence: 1,
            action: FaultAction::IoError(io::ErrorKind::PermissionDenied),
        }],
        None,
    );
    let error = expect_clip_error(
        replay_clip::export_clip_with_storage(
            &publish_sync_storage,
            &input,
            &publish_sync_output,
            1_000,
            5_000,
            replay_clip::ClipMode::OriginalEvents,
            &[],
            1,
            &cancel,
            |_| {},
        ),
        "publish directory sync fault must fail",
    )?;
    match &error {
        replay_clip::ClipError::SyncOutputDirectory { .. } => {}
        other => {
            return Err(format!("expected ClipError::SyncOutputDirectory, got {other:?}").into());
        }
    }
    assert_io_source_kind(&error, io::ErrorKind::PermissionDenied)?;
    assert!(publish_sync_output.exists());
    assert_eq!(partial_entry_count(directory.path())?, 0);

    let remove_published_output = directory.path().join("remove-published-fault.mcap");
    let remove_published_storage = FaultStorage::new(
        vec![FaultRule {
            operation: StorageOperation::RemoveFile,
            occurrence: 1,
            action: FaultAction::IoError(io::ErrorKind::PermissionDenied),
        }],
        None,
    );
    let error = expect_clip_error(
        replay_clip::export_clip_with_storage(
            &remove_published_storage,
            &input,
            &remove_published_output,
            1_000,
            5_000,
            replay_clip::ClipMode::OriginalEvents,
            &[],
            1,
            &cancel,
            |_| {},
        ),
        "published temporary removal fault must fail",
    )?;
    match &error {
        replay_clip::ClipError::RemovePublishedTemporary { .. } => {}
        other => {
            return Err(
                format!("expected ClipError::RemovePublishedTemporary, got {other:?}").into(),
            );
        }
    }
    assert_io_source_kind(&error, io::ErrorKind::PermissionDenied)?;
    assert!(remove_published_output.exists());
    assert_eq!(partial_entry_count(directory.path())?, 0);

    let cleanup_directory = tempfile::tempdir()?;
    let cleanup_remove_output = cleanup_directory.path().join("cleanup-remove-fault.mcap");
    let cleanup_remove_storage = FaultStorage::new(
        vec![
            FaultRule {
                operation: StorageOperation::Flush,
                occurrence: 2,
                action: FaultAction::IoError(io::ErrorKind::BrokenPipe),
            },
            FaultRule {
                operation: StorageOperation::RemoveFile,
                occurrence: 1,
                action: FaultAction::IoError(io::ErrorKind::PermissionDenied),
            },
        ],
        None,
    );
    let error = expect_clip_error(
        replay_clip::export_clip_with_storage(
            &cleanup_remove_storage,
            &input,
            &cleanup_remove_output,
            1_000,
            5_000,
            replay_clip::ClipMode::OriginalEvents,
            &[],
            1,
            &cancel,
            |_| {},
        ),
        "cleanup removal fault must be preserved",
    )?;
    match &error {
        replay_clip::ClipError::CleanupFailed { primary, cleanup } => {
            assert!(matches!(primary.as_ref(), replay_clip::ClipError::FlushOutput { .. }));
            match cleanup.as_ref() {
                replay_clip::ClipError::RemoveCleanupTemporary { source } => {
                    assert_eq!(source.kind(), io::ErrorKind::PermissionDenied);
                }
                other => {
                    return Err(format!(
                        "expected ClipError::RemoveCleanupTemporary, got {other:?}"
                    )
                    .into());
                }
            }
            assert_eq!(error.to_string(), format!("{primary}; {cleanup}"));
        }
        other => {
            return Err(format!("expected ClipError::CleanupFailed, got {other:?}").into());
        }
    }
    let primary_source = clip_source(&error)?;
    match primary_source.downcast_ref::<replay_clip::ClipError>() {
        Some(replay_clip::ClipError::FlushOutput { source }) => {
            assert_eq!(source.kind(), io::ErrorKind::BrokenPipe);
        }
        other => {
            return Err(format!("unexpected cleanup primary source: {other:?}").into());
        }
    }
    let primary_leaf = clip_source(primary_source)?;
    assert_eq!(
        primary_leaf.downcast_ref::<io::Error>().map(io::Error::kind),
        Some(io::ErrorKind::BrokenPipe)
    );
    assert!(!cleanup_remove_output.exists());
    assert_eq!(partial_entry_count(cleanup_directory.path())?, 1);

    let cleanup_sync_output = directory.path().join("cleanup-sync-fault.mcap");
    let cleanup_sync_storage = FaultStorage::new(
        vec![
            FaultRule {
                operation: StorageOperation::Flush,
                occurrence: 2,
                action: FaultAction::IoError(io::ErrorKind::BrokenPipe),
            },
            FaultRule {
                operation: StorageOperation::SyncDirectory,
                occurrence: 1,
                action: FaultAction::IoError(io::ErrorKind::PermissionDenied),
            },
        ],
        None,
    );
    let error = expect_clip_error(
        replay_clip::export_clip_with_storage(
            &cleanup_sync_storage,
            &input,
            &cleanup_sync_output,
            1_000,
            5_000,
            replay_clip::ClipMode::OriginalEvents,
            &[],
            1,
            &cancel,
            |_| {},
        ),
        "cleanup directory sync fault must be preserved",
    )?;
    match &error {
        replay_clip::ClipError::CleanupFailed { primary, cleanup } => {
            assert!(matches!(primary.as_ref(), replay_clip::ClipError::FlushOutput { .. }));
            match cleanup.as_ref() {
                replay_clip::ClipError::SyncCleanupDirectory { source } => {
                    assert_eq!(source.kind(), io::ErrorKind::PermissionDenied);
                }
                other => {
                    return Err(format!(
                        "expected ClipError::SyncCleanupDirectory, got {other:?}"
                    )
                    .into());
                }
            }
            assert_eq!(error.to_string(), format!("{primary}; {cleanup}"));
        }
        other => {
            return Err(format!("expected ClipError::CleanupFailed, got {other:?}").into());
        }
    }
    assert!(!cleanup_sync_output.exists());
    assert_eq!(partial_entry_count(directory.path())?, 0);
    Ok(())
}

#[test]
fn clip_storage_faults_cover_source_identity_and_rename() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let input = directory.path().join("source.mcap");
    let _fixture = fixtures::clip_fixture(&input, 10_000, 150)?;
    let cancel = Arc::new(AtomicBool::new(false));

    let changed_output = directory.path().join("source-changed.mcap");
    let changed_storage = FaultStorage::new(
        vec![FaultRule {
            operation: StorageOperation::SourceMetadata,
            occurrence: 1,
            action: FaultAction::SourceChanged,
        }],
        None,
    );
    let error = expect_clip_error(
        replay_clip::export_clip_with_storage(
            &changed_storage,
            &input,
            &changed_output,
            1_000,
            5_000,
            replay_clip::ClipMode::OriginalEvents,
            &[],
            1,
            &cancel,
            |_| {},
        ),
        "source identity change must fail",
    )?;
    match &error {
        replay_clip::ClipError::SourceChanged => {}
        other => {
            return Err(format!("expected ClipError::SourceChanged, got {other:?}").into());
        }
    }
    assert_no_clip_source(&error)?;
    assert!(!changed_output.exists());
    assert_eq!(partial_entry_count(directory.path())?, 0);

    let metadata_output = directory.path().join("source-metadata-fault.mcap");
    let metadata_storage = FaultStorage::new(
        vec![FaultRule {
            operation: StorageOperation::SourceMetadata,
            occurrence: 1,
            action: FaultAction::IoError(io::ErrorKind::PermissionDenied),
        }],
        None,
    );
    let error = expect_clip_error(
        replay_clip::export_clip_with_storage(
            &metadata_storage,
            &input,
            &metadata_output,
            1_000,
            5_000,
            replay_clip::ClipMode::OriginalEvents,
            &[],
            1,
            &cancel,
            |_| {},
        ),
        "source metadata fault must fail",
    )?;
    match &error {
        replay_clip::ClipError::ReadSourceMetadata { .. } => {}
        other => {
            return Err(format!("expected ClipError::ReadSourceMetadata, got {other:?}").into());
        }
    }
    assert_io_source_kind(&error, io::ErrorKind::PermissionDenied)?;
    assert!(!metadata_output.exists());
    assert_eq!(partial_entry_count(directory.path())?, 0);

    let rename_source = directory.path().join("rename-source.tmp");
    let rename_target = directory.path().join("rename-target.tmp");
    fs::write(&rename_source, b"rename-content")?;
    let rename_storage = FaultStorage::new(
        vec![FaultRule {
            operation: StorageOperation::Rename,
            occurrence: 1,
            action: FaultAction::IoError(io::ErrorKind::AlreadyExists),
        }],
        None,
    );
    let rename_error = ClipStorage::rename(&rename_storage, &rename_source, &rename_target)
        .err()
        .ok_or_else(|| io::Error::other("rename fault must fail"))?;
    assert_eq!(rename_error.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(&rename_source)?, b"rename-content");
    assert!(!rename_target.exists());

    let real_storage = RealClipStorage;
    ClipStorage::rename(&real_storage, &rename_source, &rename_target)?;
    assert!(!rename_source.exists());
    assert_eq!(fs::read(&rename_target)?, b"rename-content");
    Ok(())
}

#[test]
fn real_clip_storage_adapter_preserves_exact_bytes_and_no_overwrite() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let storage = RealClipStorage;
    let temporary = directory.path().join("clip.partial");
    let output = directory.path().join("clip.mcap");
    let bytes = b"clip-storage-bytes";
    let mut file = ClipStorage::create_new(&storage, &temporary)?;
    file.write_all(bytes)?;
    file.flush()?;
    ClipStorageFile::sync_file(&mut file)?;
    drop(file);
    assert_eq!(
        ClipStorage::output_len(&storage, &temporary)?,
        bytes.len() as u64
    );
    ClipStorage::hard_link(&storage, &temporary, &output)?;
    let collision = ClipStorage::hard_link(&storage, &temporary, &output)
        .err()
        .ok_or_else(|| io::Error::other("existing hard link target must be rejected"))?;
    assert_eq!(collision.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(&output)?, bytes);
    assert_eq!(
        ClipStorage::output_len(&storage, &output)?,
        bytes.len() as u64
    );
    let metadata = ClipStorage::source_metadata(&storage, &output)?;
    assert_eq!(metadata.size_bytes, bytes.len() as u64);
    assert_ne!(metadata.inode, 0);
    ClipStorage::remove_file(&storage, &temporary)?;
    ClipStorage::sync_directory(&storage, directory.path())?;
    assert!(!temporary.exists());
    Ok(())
}

#[test]
#[ignore = "blocked: replay_clip does not reject incomplete source markers yet"]
fn direct_clip_export_rejects_incomplete_identity_markers() -> TestResult<()> {
    let directory = tempfile::tempdir()?;
    let input = directory.path().join("source.mcap");
    let _fixture = fixtures::clip_fixture(&input, 10_000, 150)?;
    let cancel = Arc::new(AtomicBool::new(false));
    for suffix in [".incomplete", ".incomplete.recovery"] {
        let mut marker_name = input.as_os_str().to_owned();
        marker_name.push(suffix);
        let marker = std::path::PathBuf::from(marker_name);
        fs::write(&marker, b"incomplete")?;
        let output = directory.path().join(format!("clip{suffix}.mcap"));
        let result = replay_clip::export_clip(
            &input,
            &output,
            1_000,
            5_000,
            replay_clip::ClipMode::OriginalEvents,
            &[],
            1,
            &cancel,
            |_| {},
        );
        let error = expect_clip_error(result, "incomplete source must be rejected")?;
        assert!(!matches!(&error, replay_clip::ClipError::Cancelled));
        let message = error.to_string();
        assert!(
            message.contains(contracts::CLIP_SOURCE_INCOMPLETE),
            "unexpected incomplete source rejection: {message}"
        );
        assert!(!output.exists());
        fs::remove_file(&marker)?;
    }
    let dangling = std::path::PathBuf::from(format!("{}.incomplete", input.display()));
    std::os::unix::fs::symlink(directory.path().join("absent"), &dangling)?;
    let output = directory.path().join("clip-dangling-marker.mcap");
    let result = replay_clip::export_clip(
        &input,
        &output,
        1_000,
        5_000,
        replay_clip::ClipMode::OriginalEvents,
        &[],
        1,
        &cancel,
        |_| {},
    );
    let error = expect_clip_error(result, "dangling incomplete marker must be rejected")?;
    assert!(!matches!(&error, replay_clip::ClipError::Cancelled));
    assert!(!output.exists());
    Ok(())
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
    use native_replay::replay_core::{ReplayError, ReplayPortCause, ReplayPortError};

    use super::{
        decode_worker_packet, fixtures,
        protocol::{
            self, DiagnosticCategory, ReplayOperation, VisualizationSettings, WorkerMessage,
        },
    };
    use crate::support::{TestResult, panic_payload_message, replay_worker::replay_command};

    const PREVIEW_FAULT_ENVIRONMENT: &str = "CAPTURE_REPLAY_TEST_PREVIEW_FAULT";
    const MESSAGE_TIMEOUT: Duration = Duration::from_secs(30);

    struct FaultWorker {
        child: Option<Child>,
        stdin: Option<BufWriter<ChildStdin>>,
        messages: Receiver<Result<WorkerMessage, String>>,
        reader: Option<thread::JoinHandle<()>>,
        stderr: Option<thread::JoinHandle<Vec<String>>>,
    }

    impl FaultWorker {
        fn spawn(path: &Path, fault: &str, extra_arguments: &[&str]) -> TestResult<Self> {
            let input = path.to_str().ok_or_else(|| {
                format!("fault input path is not valid UTF-8: {}", path.display())
            })?;
            let mut command = Command::new(env!("CARGO_BIN_EXE_capture_replay"));
            command
                .args([
                    "replay",
                    "--input",
                    input,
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
            let mut child = command.spawn()?;
            let stdin = child.stdin.take().map(BufWriter::new);
            let Some(stdout) = child.stdout.take() else {
                return Err("faulted replay worker has no piped stdout".into());
            };
            let Some(stderr) = child.stderr.take() else {
                return Err("faulted replay worker has no piped stderr".into());
            };
            let (sender, messages) = mpsc::channel();
            let reader = thread::spawn(move || {
                let mut stdout = BufReader::new(stdout);
                loop {
                    match protocol::read_packet(&mut stdout) {
                        Ok(Some(bytes)) => {
                            let message = match decode_worker_packet(&bytes) {
                                Ok(message) => Ok(message),
                                Err(error) => Err(error.to_string()),
                            };
                            if let Err(send_error) = sender.send(message) {
                                eprintln!("faulted worker message channel closed: {send_error}");
                                return;
                            }
                        }
                        Ok(None) => return,
                        Err(error) => {
                            if let Err(send_error) =
                                sender.send(Err(format!("worker output failed: {error}")))
                            {
                                eprintln!("faulted worker message channel closed: {send_error}");
                            }
                            return;
                        }
                    }
                }
            });
            let stderr = thread::spawn(move || {
                let mut lines = Vec::new();
                for line in BufReader::new(stderr).lines() {
                    match line {
                        Ok(line) => lines.push(line),
                        Err(error) => {
                            lines.push(format!("faulted worker stderr read failed: {error}"));
                            break;
                        }
                    }
                }
                lines
            });
            Ok(Self {
                child: Some(child),
                stdin,
                messages,
                reader: Some(reader),
                stderr: Some(stderr),
            })
        }

        fn send(&mut self, packet: &[u8]) -> TestResult<()> {
            let Some(stdin) = self.stdin.as_mut() else {
                return Err("faulted replay worker stdin pipe is unavailable".into());
            };
            stdin.write_all(packet)?;
            stdin.flush()?;
            Ok(())
        }

        fn next(&mut self) -> TestResult<WorkerMessage> {
            match self.messages.recv_timeout(MESSAGE_TIMEOUT) {
                Ok(Ok(message)) => Ok(message),
                Ok(Err(error)) => Err(error.into()),
                Err(RecvTimeoutError::Timeout) => Err(format!(
                    "faulted replay worker message timeout after {MESSAGE_TIMEOUT:?}"
                )
                .into()),
                Err(RecvTimeoutError::Disconnected) => {
                    Err("faulted replay worker output closed before message".into())
                }
            }
        }

        fn wait_ready_generation(&mut self) -> TestResult<u64> {
            loop {
                match self.next()? {
                    WorkerMessage::ReplayReady { generation, .. } => return Ok(generation),
                    WorkerMessage::Error { category, message } => {
                        return Err(format!(
                            "faulted replay worker failed before readiness: category={category:?} message={message}"
                        )
                        .into());
                    }
                    _ => {}
                }
            }
        }

        fn collect_until_finished(&mut self) -> TestResult<Vec<WorkerMessage>> {
            let mut messages = Vec::new();
            loop {
                let message = self.next()?;
                let finished = matches!(message, WorkerMessage::Finished { .. });
                messages.push(message);
                if finished {
                    return Ok(messages);
                }
            }
        }

        fn finish(&mut self) -> TestResult<(i32, Vec<String>)> {
            drop(self.stdin.take());
            let Some(mut child) = self.child.take() else {
                return Err("faulted replay worker child is missing".into());
            };
            let status = child.wait()?;
            let exit_code = status.code().ok_or_else(|| {
                format!("faulted replay worker terminated without an exit code: {status:?}")
            })?;
            if let Some(reader) = self.reader.take() {
                match reader.join() {
                    Ok(()) => {}
                    Err(payload) => {
                        return Err(format!(
                            "faulted worker reader thread panicked: {}",
                            panic_payload_message(payload.as_ref())
                        )
                        .into());
                    }
                }
            }
            let stderr = match self.stderr.take() {
                Some(handle) => match handle.join() {
                    Ok(lines) => lines,
                    Err(payload) => {
                        return Err(format!(
                            "faulted worker stderr thread panicked: {}",
                            panic_payload_message(payload.as_ref())
                        )
                        .into());
                    }
                },
                None => Vec::new(),
            };
            Ok((exit_code, stderr))
        }
    }

    impl Drop for FaultWorker {
        fn drop(&mut self) {
            drop(self.stdin.take());
            if let Some(mut child) = self.child.take() {
                if let Err(error) = child.kill()
                    && error.kind() != std::io::ErrorKind::InvalidInput
                {
                    eprintln!("faulted worker kill failed during cleanup: {error}");
                }
                if let Err(error) = child.wait() {
                    eprintln!("faulted worker wait failed during cleanup: {error}");
                }
            }
            if let Some(reader) = self.reader.take() {
                match reader.join() {
                    Ok(()) => {}
                    Err(payload) => eprintln!(
                        "faulted worker reader thread panicked during cleanup: {}",
                        panic_payload_message(payload.as_ref())
                    ),
                }
            }
            if let Some(stderr) = self.stderr.take() {
                match stderr.join() {
                    Ok(lines) => drop(lines),
                    Err(payload) => eprintln!(
                        "faulted worker stderr thread panicked during cleanup: {}",
                        panic_payload_message(payload.as_ref())
                    ),
                }
            }
        }
    }

    fn assert_terminal_preview_error(
        messages: &[WorkerMessage],
        exit_code: i32,
        expected: &ReplayError,
        stderr: &[String],
    ) -> TestResult<()> {
        let expected = expected.to_string();
        let mut protocol_error = None;
        let mut finished_error = None;
        let mut saw_finished = false;
        for message in messages {
            match message {
                WorkerMessage::Error { category, message } => {
                    assert_eq!(
                        category,
                        &DiagnosticCategory::Replay,
                        "unexpected protocol error category; stderr={stderr:?}"
                    );
                    assert_eq!(
                        message, &expected,
                        "unexpected protocol error; stderr={stderr:?}"
                    );
                    if protocol_error.is_some() {
                        return Err("duplicate protocol error".into());
                    }
                    protocol_error = Some(message.clone());
                }
                WorkerMessage::Finished { error, .. } => {
                    saw_finished = true;
                    finished_error = error.clone();
                }
                WorkerMessage::ReplayResult { .. } => {
                    return Err(format!(
                        "terminal preview failure must not return a replay result; stderr={stderr:?}"
                    )
                    .into());
                }
                _ => {}
            }
        }
        assert!(saw_finished, "expected Finished message; stderr={stderr:?}");
        let Some(protocol_error) = protocol_error else {
            return Err(format!(
                "expected protocol error; exit_code={exit_code}; stderr={stderr:?}"
            )
            .into());
        };
        assert_eq!(
            finished_error.as_deref(),
            Some(protocol_error.as_str()),
            "finished error disagrees with protocol error; stderr={stderr:?}"
        );
        assert_eq!(
            exit_code, 3,
            "unexpected faulted worker exit code; stderr={stderr:?}"
        );
        Ok(())
    }

    fn preview_reset_error() -> ReplayError {
        ReplayError::PreviewReset(ReplayPortError::ValidatePreviewReset(ReplayPortCause::new(
            PreviewError::Metal(MetalError::ClearFailed),
        )))
    }

    fn run_faulted_operation(
        path: &Path,
        canonical: &Path,
        operation: ReplayOperation,
    ) -> TestResult<()> {
        let mut worker = FaultWorker::spawn(path, "reset", &[])?;
        let generation = worker.wait_ready_generation()?;
        let command = replay_command(generation, 1, canonical, operation)?;
        let packet = protocol::encode_replay_command(&command)?;
        worker.send(&packet)?;
        let messages = worker.collect_until_finished()?;
        let (exit_code, stderr) = worker.finish()?;
        assert_terminal_preview_error(&messages, exit_code, &preview_reset_error(), &stderr)
    }

    #[test]
    fn preview_reset_failure_is_terminal_for_seek_filter_relocation_and_loop() -> TestResult<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("fault-reset.mcap");
        let _fixture = fixtures::fixture(&path, 10_000, true)?;
        let canonical = fs::canonicalize(&path)?;
        run_faulted_operation(
            &path,
            &canonical,
            ReplayOperation::Seek {
                sensor_time_us: 5_000,
            },
        )?;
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
        )?;
        run_faulted_operation(&path, &canonical, ReplayOperation::RelocateSource)?;

        let mut loop_worker = FaultWorker::spawn(&path, "reset", &["--playback-loop"])?;
        loop_worker.wait_ready_generation()?;
        let messages = loop_worker.collect_until_finished()?;
        let (exit_code, stderr) = loop_worker.finish()?;
        assert_terminal_preview_error(&messages, exit_code, &preview_reset_error(), &stderr)
    }

    #[test]
    fn preview_settings_failure_is_terminal_and_reported_over_the_protocol() -> TestResult<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("fault-settings.mcap");
        let _fixture = fixtures::fixture(&path, 10_000, true)?;
        let mut worker = FaultWorker::spawn(&path, "settings", &[])?;
        let generation = worker.wait_ready_generation()?;
        let request = protocol::encode_display_request(
            generation,
            2,
            VisualizationSettings {
                target_fps: 60,
                accumulation_ms: 80,
                ..VisualizationSettings::default()
            },
        )?;
        worker.send(&request)?;
        let messages = worker.collect_until_finished()?;
        let (exit_code, stderr) = worker.finish()?;
        for message in &messages {
            if let WorkerMessage::Configuration { request_id, .. } = message {
                assert_ne!(
                    *request_id, 2,
                    "failed settings must not be acknowledged; stderr={stderr:?}"
                );
            }
        }
        let expected = ReplayError::PreviewSettings(ReplayPortError::PreviewSettings(
            ReplayPortCause::new(PreviewError::AccumulationOutOfRange {
                accumulation_ms: 80,
            }),
        ));
        assert_terminal_preview_error(&messages, exit_code, &expected, &stderr)
    }
}
