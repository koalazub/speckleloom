#[allow(dead_code)]
#[path = "../replay_worker_protocol.rs"]
mod protocol;
#[path = "shared/rate_window.rs"]
mod rate_window;
#[path = "../replay_clip.rs"]
mod replay_clip;
#[path = "../unix_lifecycle.rs"]
mod unix_lifecycle;

#[path = "capture_replay/arguments.rs"]
mod arguments;
#[path = "capture_replay/filter_state.rs"]
mod filter_state;
#[path = "capture_replay/output.rs"]
mod output;
#[path = "capture_replay/preview.rs"]
mod preview;
#[path = "capture_replay/session.rs"]
mod session;
#[path = "capture_replay/synthetic.rs"]
mod synthetic;
#[path = "capture_replay/timeline.rs"]
mod timeline;
#[path = "capture_replay/transport.rs"]
mod transport;
#[path = "capture_replay/waits.rs"]
mod waits;
#[path = "capture_replay/worker.rs"]
mod worker;

use std::process::ExitCode;

use anyhow::Context;

fn render_process_error(error: &anyhow::Error) -> String {
    format!("{error:#}")
}

fn run_process() -> anyhow::Result<ExitCode> {
    let code = session::run()
        .map_err(anyhow::Error::msg)
        .context("capture replay process failed")?;
    Ok(ExitCode::from(code))
}

fn main() -> ExitCode {
    match run_process() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("{}", render_process_error(&error));
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{self, Write},
        path::PathBuf,
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };

    use native_recording::NativeRecordingReceipt;

    use crate::{
        arguments::{WorkerMode, frame_interval, parse_argument_list},
        output::OutputBus,
        preview::PreviewRuntime,
        protocol::{self, PlaybackSelection},
        synthetic::SyntheticRecording,
        timeline::{ImmediateFrame, Playback, SourceState, TimelineState, pacing_deadline},
        transport::ControlEvent,
        waits::{
            WaitPlan, WaitWake, WakeCounters, frame_due, replay_wait_plan, synthetic_wait_plan,
            wait_for_control,
        },
    };

    #[test]
    fn synthetic_recording_projects_idle_finalized_and_failed_states() {
        let idle = SyntheticRecording::Idle.view();
        assert_eq!(idle.phase, protocol::wire::RecordingPhase::Idle);
        assert!(idle.path.is_none());
        assert_eq!(idle.outcome, protocol::wire::RecordingOutcome::Unknown);
        assert!(idle.error.is_none());

        let finalized = SyntheticRecording::Finalized {
            path: PathBuf::from("/recordings/trial.mcap"),
            receipt: NativeRecordingReceipt {
                events_written: 6,
                triggers_written: 4,
                piezo_samples_written: 0,
                bytes_written: 1_024,
            },
        }
        .view();
        assert_eq!(finalized.phase, protocol::wire::RecordingPhase::Completed);
        assert_eq!(finalized.path.as_deref(), Some("/recordings/trial.mcap"));
        assert_eq!(
            finalized.outcome,
            protocol::wire::RecordingOutcome::Completed
        );
        assert_eq!((finalized.events, finalized.triggers), (6, 4));
        assert!(finalized.error.is_none());

        let failed = SyntheticRecording::Failed {
            path: Some(PathBuf::from("/recordings/trial.mcap")),
            outcome: protocol::wire::RecordingOutcome::FailedIncomplete,
            error: "disk full".into(),
            events: 5,
            triggers: 3,
            bytes: 900,
        }
        .view();
        assert_eq!(failed.phase, protocol::wire::RecordingPhase::Failed);
        assert_eq!(
            failed.outcome,
            protocol::wire::RecordingOutcome::FailedIncomplete
        );
        assert_eq!(failed.error.as_deref(), Some("disk full"));
    }

    #[test]
    fn frame_interval_is_bounded_for_supported_fps() {
        assert!(frame_interval(240.0) < frame_interval(1.0));
        assert!(frame_interval(0.0) <= Duration::from_secs(1));
    }

    #[test]
    fn playback_range_keeps_the_final_timestamp_at_u64_max() {
        let exclusive_max = 1_u128 << 64;
        let mut timeline = TimelineState {
            playback_start_us: 0,
            playback_end_us: u64::MAX,
            playback_loop: true,
            cursor_us: 0,
            delivered_endpoint_us: None,
            playback: Playback::Playing,
            rate: 1.0,
            pacing_anchor_us: 0,
            pacing_anchor_at: native_replay::replay_core::ReplayTime::ZERO,
            source: SourceState::Active,
            navigation_generation: 0,
            selection: PlaybackSelection::Committed(
                protocol::SensorTimeRange::new(0, exclusive_max).unwrap(),
            ),
        };
        assert_eq!(timeline.playback_range(0, u64::MAX), (0, u64::MAX));
        timeline.selection = PlaybackSelection::OutPointExclusive {
            out_point_us_exclusive: exclusive_max,
        };
        assert_eq!(timeline.playback_range(0, u64::MAX), (0, u64::MAX));
        timeline.selection = PlaybackSelection::OutPointExclusive {
            out_point_us_exclusive: exclusive_max - 1,
        };
        assert_eq!(timeline.playback_range(0, u64::MAX), (0, u64::MAX - 1));
    }

    #[test]
    fn replay_arguments_default_to_120_and_accept_240() {
        let arguments = |values: &[&str]| {
            values
                .iter()
                .map(|value| (*value).to_owned())
                .collect::<Vec<_>>()
                .into_iter()
        };
        let defaults = parse_argument_list(arguments(&["replay", "--input", "fixture.mcap"]))
            .expect("default arguments");
        assert_eq!(defaults.preview_fps, 120.0);
        assert_eq!(defaults.accumulation_ms, 50);
        assert_eq!(defaults.mode, WorkerMode::Replay);
        let maximum = parse_argument_list(arguments(&[
            "replay",
            "--input",
            "fixture.mcap",
            "--preview-fps",
            "240",
        ]))
        .expect("maximum display rate");
        assert_eq!(maximum.preview_fps, 240.0);
        assert!(
            parse_argument_list(arguments(&[
                "replay",
                "--input",
                "fixture.mcap",
                "--preview-fps",
                "241",
            ]))
            .is_err()
        );
        assert!(
            parse_argument_list(arguments(&[
                "replay",
                "--input",
                "fixture.mcap",
                "--preview-fps",
                "0",
            ]))
            .is_err()
        );
    }

    #[test]
    fn replay_arguments_accept_playback_bounds() {
        let arguments = |values: &[&str]| {
            values
                .iter()
                .map(|value| (*value).to_owned())
                .collect::<Vec<_>>()
                .into_iter()
        };
        let bounded = parse_argument_list(arguments(&[
            "replay",
            "--input",
            "fixture.mcap",
            "--playback-start-us",
            "1000",
            "--playback-end-us-exclusive",
            "2000",
            "--playback-loop",
        ]))
        .expect("bounded playback");
        assert_eq!(
            bounded.playback,
            PlaybackSelection::Committed(protocol::SensorTimeRange::new(1_000, 2_000).unwrap())
        );
        assert!(bounded.playback_loop);
        assert!(
            parse_argument_list(arguments(&[
                "replay",
                "--input",
                "fixture.mcap",
                "--playback-start-us",
                "2000",
                "--playback-end-us-exclusive",
                "1000",
            ]))
            .is_err()
        );
        assert!(
            parse_argument_list(arguments(&[
                "synthetic",
                "--playback-start-us",
                "1000",
                "--playback-end-us-exclusive",
                "2000",
            ]))
            .is_err()
        );
        assert!(parse_argument_list(arguments(&["synthetic", "--playback-loop"])).is_err());
    }

    #[test]
    fn replay_wait_plan_idles_when_paused_exhausted_or_clean() {
        let now = Instant::now();
        let clean = PreviewRuntime::default();
        assert_eq!(
            replay_wait_plan(
                ImmediateFrame::NotRequested,
                Playback::Paused,
                false,
                SourceState::Active,
                &clean,
                now,
                now,
            ),
            WaitPlan::Idle
        );
        assert_eq!(
            replay_wait_plan(
                ImmediateFrame::NotRequested,
                Playback::Playing,
                false,
                SourceState::Exhausted,
                &clean,
                now,
                now,
            ),
            WaitPlan::Idle
        );
        assert_eq!(
            replay_wait_plan(
                ImmediateFrame::NotRequested,
                Playback::Paused,
                true,
                SourceState::Exhausted,
                &clean,
                now,
                now,
            ),
            WaitPlan::Idle
        );
        assert_eq!(
            replay_wait_plan(
                ImmediateFrame::Requested,
                Playback::Paused,
                false,
                SourceState::Exhausted,
                &clean,
                now,
                now,
            ),
            WaitPlan::Immediate
        );

        let mut paused = PreviewRuntime::default();
        paused.pause();
        paused.set_data(true);
        paused.mark_dirty();
        assert_eq!(
            replay_wait_plan(
                ImmediateFrame::NotRequested,
                Playback::Paused,
                false,
                SourceState::Active,
                &paused,
                now,
                now,
            ),
            WaitPlan::Idle
        );
    }

    #[test]
    fn replay_wait_plan_schedules_reads_frame_deadlines_and_loop_wraps() {
        let now = Instant::now();
        let clean = PreviewRuntime::default();
        assert_eq!(
            replay_wait_plan(
                ImmediateFrame::NotRequested,
                Playback::Playing,
                false,
                SourceState::Active,
                &clean,
                now,
                now,
            ),
            WaitPlan::Immediate
        );

        let deadline = now + Duration::from_millis(8);
        assert_eq!(
            replay_wait_plan(
                ImmediateFrame::NotRequested,
                Playback::Playing,
                true,
                SourceState::Exhausted,
                &clean,
                deadline,
                now,
            ),
            WaitPlan::Until(deadline)
        );
        assert_eq!(
            replay_wait_plan(
                ImmediateFrame::NotRequested,
                Playback::Playing,
                true,
                SourceState::Exhausted,
                &clean,
                deadline,
                deadline,
            ),
            WaitPlan::Immediate
        );

        let mut pending = PreviewRuntime::default();
        pending.set_data(true);
        pending.mark_dirty();
        assert_eq!(
            replay_wait_plan(
                ImmediateFrame::NotRequested,
                Playback::Paused,
                false,
                SourceState::Exhausted,
                &pending,
                deadline,
                now,
            ),
            WaitPlan::Until(deadline)
        );
        assert_eq!(
            replay_wait_plan(
                ImmediateFrame::NotRequested,
                Playback::Paused,
                false,
                SourceState::Exhausted,
                &pending,
                deadline,
                deadline,
            ),
            WaitPlan::Immediate
        );
    }

    #[test]
    fn frame_due_requires_a_running_pending_preview() {
        let now = Instant::now();
        let mut preview = PreviewRuntime::default();
        assert!(!frame_due(&preview, ImmediateFrame::Requested, now, now));
        preview.set_data(true);
        preview.mark_dirty();
        preview.pause();
        assert!(!frame_due(&preview, ImmediateFrame::NotRequested, now, now));
        assert!(frame_due(&preview, ImmediateFrame::Requested, now, now));
        preview.resume();
        assert!(!frame_due(
            &preview,
            ImmediateFrame::NotRequested,
            now + Duration::from_millis(1),
            now,
        ));
        assert!(frame_due(&preview, ImmediateFrame::NotRequested, now, now));
        preview.clear_dirty();
        assert!(!frame_due(&preview, ImmediateFrame::NotRequested, now, now));
    }

    #[test]
    fn synthetic_wait_plan_idles_without_pending_frames() {
        let now = Instant::now();
        let clean = PreviewRuntime::default();
        assert_eq!(synthetic_wait_plan(&clean, now, now), WaitPlan::Idle);

        let mut pending = PreviewRuntime::default();
        pending.set_data(true);
        pending.mark_dirty();
        let deadline = now + Duration::from_millis(4);
        assert_eq!(
            synthetic_wait_plan(&pending, deadline, now),
            WaitPlan::Until(deadline)
        );
        assert_eq!(
            synthetic_wait_plan(&pending, deadline, deadline),
            WaitPlan::Immediate
        );
        pending.pause();
        assert_eq!(
            synthetic_wait_plan(&pending, deadline, deadline),
            WaitPlan::Idle
        );
    }

    #[test]
    fn pacing_deadline_tracks_rate_and_sensor_span() {
        let anchor = Instant::now();
        let nominal =
            pacing_deadline(anchor, 1_000, 1_001_000, 1.0).saturating_duration_since(anchor);
        assert!(nominal.abs_diff(Duration::from_secs(1)) < Duration::from_millis(1));
        let fast = pacing_deadline(anchor, 1_000, 1_001_000, 2.0).saturating_duration_since(anchor);
        assert!(fast.abs_diff(Duration::from_millis(500)) < Duration::from_millis(1));
        let slow = pacing_deadline(anchor, 1_000, 1_001_000, 0.5).saturating_duration_since(anchor);
        assert!(slow.abs_diff(Duration::from_secs(2)) < Duration::from_millis(1));
    }

    #[test]
    fn idle_wait_blocks_until_a_control_event() {
        let (sender, receiver) = mpsc::sync_channel(4);
        let (result_sender, results) = mpsc::channel();
        let (started_sender, started) = mpsc::channel();
        let handle = thread::spawn(move || {
            let mut counters = WakeCounters::default();
            started_sender.send(()).expect("idle wait start signal");
            let wake = wait_for_control(&receiver, WaitPlan::Idle, &mut counters);
            result_sender
                .send((wake, counters))
                .expect("idle wait result");
        });
        started
            .recv_timeout(Duration::from_secs(5))
            .expect("idle wait started");
        assert!(matches!(
            results.recv_timeout(Duration::from_millis(50)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        sender.send(ControlEvent::Eof).expect("wake idle wait");
        let (wake, counters) = results
            .recv_timeout(Duration::from_secs(5))
            .expect("idle wait completion");
        assert!(matches!(
            wake,
            WaitWake::Control(event) if *event == ControlEvent::Eof
        ));
        assert_eq!(counters.idle_waits, 1);
        assert_eq!(counters.control_events, 1);
        assert_eq!(counters.immediate_rounds, 0);
        assert_eq!(counters.timed_waits, 0);
        assert_eq!(counters.deadline_wakes, 0);
        handle.join().expect("idle wait thread");
    }

    #[test]
    fn timed_wait_returns_deadline_when_no_control_arrives() {
        let (_sender, receiver) = mpsc::sync_channel(1);
        let mut counters = WakeCounters::default();
        let deadline = Instant::now() + Duration::from_millis(10);
        let wake = wait_for_control(&receiver, WaitPlan::Until(deadline), &mut counters);
        assert!(matches!(wake, WaitWake::Deadline));
        assert_eq!(counters.timed_waits, 1);
        assert_eq!(counters.deadline_wakes, 1);
        assert_eq!(counters.idle_waits, 0);
        assert_eq!(counters.control_events, 0);
    }

    #[test]
    fn immediate_wait_drains_without_blocking() {
        let (sender, receiver) = mpsc::sync_channel(1);
        let mut counters = WakeCounters::default();
        let mut wake = wait_for_control(&receiver, WaitPlan::Immediate, &mut counters);
        assert!(matches!(wake, WaitWake::Deadline));
        assert_eq!(counters.immediate_rounds, 1);
        assert_eq!(counters.timed_waits, 0);
        assert_eq!(counters.idle_waits, 0);
        sender
            .send(ControlEvent::Eof)
            .expect("queued control event");
        wake = wait_for_control(&receiver, WaitPlan::Immediate, &mut counters);
        assert!(matches!(
            wake,
            WaitWake::Control(event) if *event == ControlEvent::Eof
        ));
        assert_eq!(counters.immediate_rounds, 2);
        assert_eq!(counters.control_events, 1);
    }

    const SINK_FAILURE: &str = "sink failure";

    struct FailingWriter;

    impl Write for FailingWriter {
        fn write(&mut self, _buffer: &[u8]) -> io::Result<usize> {
            Err(io::Error::other(SINK_FAILURE))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn output_failure_wakes_an_idle_wait() {
        let (wake_sender, receiver) = mpsc::sync_channel(4);
        let (bus, writer) = OutputBus::start_with(wake_sender, FailingWriter).expect("output bus");
        let (result_sender, results) = mpsc::channel();
        let (started_sender, started) = mpsc::channel();
        let handle = thread::spawn(move || {
            let mut counters = WakeCounters::default();
            started_sender.send(()).expect("failure wait start signal");
            let wake = wait_for_control(&receiver, WaitPlan::Idle, &mut counters);
            result_sender
                .send((wake, counters))
                .expect("failure wake result");
        });
        started
            .recv_timeout(Duration::from_secs(5))
            .expect("failure wait started");
        assert!(matches!(
            results.recv_timeout(Duration::from_millis(50)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        bus.send_control(b"packet").expect("queued control packet");
        let (wake, counters) = results
            .recv_timeout(Duration::from_secs(5))
            .expect("output failure wake");
        let WaitWake::Control(event) = wake else {
            panic!("expected output failure wake, got {wake:?}");
        };
        let failure = match *event {
            ControlEvent::OutputFailed(message) => message,
            other => panic!("expected output failure wake, got {other:?}"),
        };
        assert!(failure.contains(SINK_FAILURE));
        assert_eq!(counters.idle_waits, 1);
        assert_eq!(counters.control_events, 1);
        assert!(bus.failed().is_some());
        bus.close();
        writer.join().expect("output writer");
        handle.join().expect("idle wait thread");
    }

    #[test]
    fn process_error_boundary_preserves_anyhow_context_and_leaf_cause() {
        let error =
            anyhow::Error::msg("leaf replay failure").context("capture replay process failed");
        let rendered = super::render_process_error(&error);
        assert!(rendered.contains("capture replay process failed"));
        assert!(rendered.contains("leaf replay failure"));
        assert_eq!(
            super::render_process_error(&anyhow::anyhow!("plain replay failure")),
            "plain replay failure"
        );
    }
}
