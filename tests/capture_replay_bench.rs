mod support;
pub use support::protocol;

use std::{
    path::Path,
    sync::mpsc::RecvTimeoutError,
    time::{Duration, Instant},
};

use native_replay::{NativeReplayInfo, NativeReplayReader, fixture::FixtureReport};
use protocol::{DecodedReplaySnapshot, ReplayOperation, WorkerMessage};
use support::{
    TestResult, fixtures,
    replay_worker::{ReplayMetrics, ReplayWorker, TimedMessage, replay_command},
    with_context,
    workspace::TempWorkspace,
};

const DEFAULT_EVENTS: u64 = 1_000_000;
const DEFAULT_SEEKS: usize = 64;
const DEFAULT_STEPS: usize = 25;
const DEFAULT_WINDOW_MS: u64 = 2_000;
const DEFAULT_FPS: f64 = 120.0;

#[test]
#[ignore = "protocol benchmark harness; run with just replay-protocol-benchmark"]
fn capture_replay_protocol_benchmark() -> TestResult<()> {
    let events = environment_u64("REPLAY_BENCH_EVENTS", DEFAULT_EVENTS)?;
    let seeks = environment_usize("REPLAY_BENCH_SEEKS", DEFAULT_SEEKS)?.max(50);
    let steps = environment_usize("REPLAY_BENCH_STEPS", DEFAULT_STEPS)?.max(1);
    let window_ms = environment_u64("REPLAY_BENCH_WINDOW_MS", DEFAULT_WINDOW_MS)?.max(250);
    let fps = environment_f64("REPLAY_BENCH_FPS", DEFAULT_FPS)?.clamp(1.0, 240.0);
    let workspace = TempWorkspace::new()?;
    let path = workspace.path(&format!("replay-protocol-bench-{events}.mcap"));

    let fixture_started = Instant::now();
    let report = fixtures::benchmark_fixture(&path, events)?;
    let fixture_generation = fixture_started.elapsed();

    let setup_started = Instant::now();
    let info = NativeReplayReader::open(&path)?.info().clone();
    assert_eq!(info.declared_event_count, Some(report.events));
    let setup = setup_started.elapsed();

    warmup(&path, fps)?;

    let mut worker = ReplayWorker::spawn_benchmark_replay(&path, fps, true)?;
    let spawn_at = worker.spawn_at();
    let ready = worker.wait_for(|message| matches!(message, WorkerMessage::Ready { .. }))?;
    let spawn_to_ready = ready.at.duration_since(spawn_at);
    let replay_ready =
        worker.wait_for(|message| matches!(message, WorkerMessage::ReplayReady { .. }))?;
    let generation = match replay_ready.message {
        WorkerMessage::ReplayReady { generation, .. } => generation,
        other => return Err(format!("expected ReplayReady, got {other:?}").into()),
    };
    let _configuration =
        worker.wait_for(|message| matches!(message, WorkerMessage::Configuration { .. }))?;
    let _initial_diagnostics =
        worker.wait_for(|message| matches!(message, WorkerMessage::Diagnostics(_)))?;
    let first_frame = worker.wait_for(|message| matches!(message, WorkerMessage::Frame { .. }))?;
    let first_frame_latency = first_frame.at.duration_since(spawn_at);
    let ready_to_first_frame = first_frame.at.duration_since(ready.at);

    let (sequential_frames, sequential_intervals, sequential_window, sequential_fps) =
        collect_sequential(&mut worker, first_frame.at, window_ms, info.sensor_end_us)?;
    let sequential_events = worker
        .last_diagnostics()
        .and_then(|diagnostics| diagnostics.total_events)
        .ok_or("missing sequential diagnostics total_events")?;

    let mut request_id = 1_u64;
    let pause_started = Instant::now();
    worker.send(&command_packet(
        generation,
        request_id,
        &path,
        ReplayOperation::SetPlayback { playing: false },
    )?)?;
    let pause_result = worker.wait_for(|message| {
        matches!(
            message,
            WorkerMessage::ReplayResult {
                request_id: matched,
                ..
            } if *matched == request_id
        )
    })?;
    let initial_pause_ack = pause_started.elapsed();
    let _pause_snapshot = applied_snapshot(&pause_result)?;
    request_id += 1;
    worker.drain_quiet(Duration::from_millis(100), Duration::from_millis(10))?;

    let mut seek_latencies = Vec::with_capacity(seeks);
    for index in 0..seeks {
        let fraction = (index + 1) as f64 / (seeks + 1) as f64;
        let span = info.sensor_end_us.saturating_sub(info.sensor_start_us);
        let target = info
            .sensor_start_us
            .saturating_add((span as f64 * fraction) as u64);
        let baseline = worker.last_frame_sequence();
        let sent = Instant::now();
        worker.send(&command_packet(
            generation,
            request_id,
            &path,
            ReplayOperation::Seek {
                sensor_time_us: target,
            },
        )?)?;
        let result = worker.wait_for(|message| {
            matches!(
                message,
                WorkerMessage::ReplayResult {
                    request_id: matched,
                    ..
                } if *matched == request_id
            )
        })?;
        let _seek_snapshot = applied_snapshot(&result)?;
        let frame = worker.wait_for(|message| {
            matches!(
                message,
                WorkerMessage::Frame { sequence, .. } if *sequence > baseline
            )
        })?;
        let frame_clock = frame_clock(&frame)?;
        assert!(
            frame_clock >= target,
            "seek target {target} produced frame clock {frame_clock}"
        );
        seek_latencies.push(sent.elapsed().as_secs_f64() * 1_000.0);
        request_id += 1;
        worker.drain_quiet(Duration::from_millis(10), Duration::from_millis(5))?;
    }

    let step_start = info
        .sensor_start_us
        .saturating_add((info.sensor_end_us - info.sensor_start_us) / 10);
    let baseline = worker.last_frame_sequence();
    worker.send(&command_packet(
        generation,
        request_id,
        &path,
        ReplayOperation::Seek {
            sensor_time_us: step_start,
        },
    )?)?;
    let result = worker.wait_for(|message| {
        matches!(
            message,
            WorkerMessage::ReplayResult {
                request_id: matched,
                ..
            } if *matched == request_id
        )
    })?;
    let mut step_snapshot = applied_snapshot(&result)?;
    worker.wait_for(|message| {
        matches!(
            message,
            WorkerMessage::Frame { sequence, .. } if *sequence > baseline
        )
    })?;
    request_id += 1;
    worker.drain_quiet(Duration::from_millis(10), Duration::from_millis(5))?;

    let mut forward_steps = Vec::new();
    let mut backward_steps = Vec::new();
    for _ in 0..steps {
        let Some(target) = step_snapshot.next_step_target_us else {
            break;
        };
        let baseline = worker.last_frame_sequence();
        let sent = Instant::now();
        worker.send(&command_packet(
            generation,
            request_id,
            &path,
            ReplayOperation::StepForward {
                from_sensor_time_us: step_snapshot.cursor_us,
                to_sensor_time_us: target,
            },
        )?)?;
        let result = worker.wait_for(|message| {
            matches!(
                message,
                WorkerMessage::ReplayResult {
                    request_id: matched,
                    ..
                } if *matched == request_id
            )
        })?;
        step_snapshot = applied_snapshot(&result)?;
        let frame = worker.wait_for(|message| {
            matches!(
                message,
                WorkerMessage::Frame { sequence, .. } if *sequence > baseline
            )
        })?;
        assert!(
            frame_clock(&frame)? >= target,
            "forward step produced frame clock below target {target}"
        );
        forward_steps.push(sent.elapsed().as_secs_f64() * 1_000.0);
        request_id += 1;
        worker.drain_quiet(Duration::from_millis(10), Duration::from_millis(5))?;
    }
    for _ in 0..steps {
        let Some(target) = step_snapshot.previous_step_target_us else {
            break;
        };
        let baseline = worker.last_frame_sequence();
        let sent = Instant::now();
        worker.send(&command_packet(
            generation,
            request_id,
            &path,
            ReplayOperation::StepBackward {
                from_sensor_time_us: step_snapshot.cursor_us,
                to_sensor_time_us: target,
            },
        )?)?;
        let result = worker.wait_for(|message| {
            matches!(
                message,
                WorkerMessage::ReplayResult {
                    request_id: matched,
                    ..
                } if *matched == request_id
            )
        })?;
        step_snapshot = applied_snapshot(&result)?;
        let frame = worker.wait_for(|message| {
            matches!(
                message,
                WorkerMessage::Frame { sequence, .. } if *sequence > baseline
            )
        })?;
        assert!(
            frame_clock(&frame)? >= target,
            "backward step produced frame clock below target {target}"
        );
        backward_steps.push(sent.elapsed().as_secs_f64() * 1_000.0);
        request_id += 1;
        worker.drain_quiet(Duration::from_millis(10), Duration::from_millis(5))?;
    }

    let mut pause_acks = vec![initial_pause_ack.as_secs_f64() * 1_000.0];
    let mut resume_acks = Vec::new();
    for _ in 0..5 {
        let sent = Instant::now();
        worker.send(&command_packet(
            generation,
            request_id,
            &path,
            ReplayOperation::SetPlayback { playing: true },
        )?)?;
        let result = worker.wait_for(|message| {
            matches!(
                message,
                WorkerMessage::ReplayResult {
                    request_id: matched,
                    ..
                } if *matched == request_id
            )
        })?;
        let _resume_snapshot = applied_snapshot(&result)?;
        resume_acks.push(sent.elapsed().as_secs_f64() * 1_000.0);
        request_id += 1;
        let sent = Instant::now();
        worker.send(&command_packet(
            generation,
            request_id,
            &path,
            ReplayOperation::SetPlayback { playing: false },
        )?)?;
        let result = worker.wait_for(|message| {
            matches!(
                message,
                WorkerMessage::ReplayResult {
                    request_id: matched,
                    ..
                } if *matched == request_id
            )
        })?;
        let _pause_snapshot = applied_snapshot(&result)?;
        pause_acks.push(sent.elapsed().as_secs_f64() * 1_000.0);
        request_id += 1;
        worker.drain_quiet(Duration::from_millis(20), Duration::from_millis(5))?;
    }
    let frames_received = worker.frames_received();
    let shutdown_sent = Instant::now();
    let outcome = worker.shutdown()?;
    let shutdown_latency = outcome
        .finished_at
        .duration_since(shutdown_sent)
        .as_secs_f64()
        * 1_000.0;
    let total_elapsed = outcome.exit_at.duration_since(spawn_at);

    print_json(&Benchmark {
        report: &report,
        info: &info,
        fixture_generation_ms: duration_ms(fixture_generation),
        setup_ms: duration_ms(setup),
        spawn_to_ready_ms: duration_ms(spawn_to_ready),
        first_frame_latency_ms: duration_ms(first_frame_latency),
        ready_to_first_frame_ms: duration_ms(ready_to_first_frame),
        sequential_frames,
        sequential_intervals: &sequential_intervals,
        sequential_window_ms: duration_ms(sequential_window),
        sequential_effective_fps: sequential_fps,
        sequential_events,
        seek_latencies: &seek_latencies,
        forward_step_latencies: &forward_steps,
        backward_step_latencies: &backward_steps,
        pause_acks: &pause_acks,
        resume_acks: &resume_acks,
        frames_received,
        events_delivered: outcome.total_events,
        shutdown_to_finished_ms: shutdown_latency,
        total_elapsed_ms: duration_ms(total_elapsed),
        exit_code: outcome.exit_code,
        clean_exit: outcome.clean_exit,
        peak_rss_kib: outcome.peak_rss_kib,
        metrics: outcome.metrics,
    })?;
    Ok(())
}

fn warmup(path: &Path, fps: f64) -> TestResult<()> {
    let mut worker = ReplayWorker::spawn_replay(path, fps)?;
    worker.wait_for(|message| matches!(message, WorkerMessage::Ready { .. }))?;
    worker.wait_for(|message| matches!(message, WorkerMessage::Frame { .. }))?;
    let outcome = worker.shutdown()?;
    if let Some(error) = &outcome.error {
        return Err(format!("warmup replay shutdown error: {error}").into());
    }
    assert!(
        outcome.success,
        "warmup replay worker exited with code {}",
        outcome.exit_code
    );
    Ok(())
}

fn collect_sequential(
    worker: &mut ReplayWorker,
    first_frame_at: Instant,
    window_ms: u64,
    sensor_end_us: u64,
) -> TestResult<(u64, Vec<f64>, Duration, f64)> {
    let deadline = first_frame_at + Duration::from_millis(window_ms);
    let mut frame_times = vec![first_frame_at];
    let mut sensor_clock = worker
        .last_diagnostics()
        .and_then(|diagnostics| diagnostics.sensor_clock_us)
        .ok_or("missing sensor clock diagnostics before sequential frame sampling")?;
    let mut done = sensor_clock >= sensor_end_us;
    while !done {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let timeout = deadline
            .saturating_duration_since(now)
            .min(Duration::from_millis(200));
        match worker.next_timeout(timeout) {
            Ok(timed) => match timed.message {
                WorkerMessage::Frame {
                    sensor_clock_us, ..
                } => {
                    if timed.at > deadline {
                        break;
                    }
                    frame_times.push(timed.at);
                    sensor_clock = sensor_clock_us;
                    if sensor_clock >= sensor_end_us {
                        done = true;
                    }
                }
                WorkerMessage::Diagnostics(diagnostics) => {
                    if let Some(clock) = diagnostics.sensor_clock_us {
                        sensor_clock = clock;
                    }
                    if sensor_clock >= sensor_end_us {
                        done = true;
                    }
                }
                _ => {}
            },
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                return Err("worker output closed during sequential frame sampling".into());
            }
        }
    }
    let end = if done {
        *frame_times
            .last()
            .ok_or("sequential frame timestamps are empty")?
    } else {
        Instant::now().min(deadline)
    };
    let window = end.saturating_duration_since(first_frame_at);
    let intervals = frame_times
        .iter()
        .copied()
        .zip(frame_times.iter().copied().skip(1))
        .map(|(first, second)| duration_ms(second.duration_since(first)))
        .collect::<Vec<_>>();
    let fps = if window.as_secs_f64() > 0.0 {
        frame_times.len() as f64 / window.as_secs_f64()
    } else {
        0.0
    };
    Ok((frame_times.len() as u64, intervals, window, fps))
}

fn command_packet(
    generation: u64,
    request_id: u64,
    path: &Path,
    operation: ReplayOperation,
) -> TestResult<Vec<u8>> {
    let command = replay_command(generation, request_id, path, operation)?;
    let packet = protocol::encode_replay_command(&command)?;
    Ok(packet)
}

fn applied_snapshot(message: &TimedMessage) -> TestResult<DecodedReplaySnapshot> {
    match &message.message {
        WorkerMessage::ReplayResult {
            outcome,
            snapshot: Some(snapshot),
            ..
        } => {
            assert_eq!(
                *outcome,
                protocol::wire::ReplayAnalysisOutcomeKind::Applied,
                "unexpected replay result outcome at {:?}",
                message.at
            );
            Ok(snapshot.clone())
        }
        other => Err(format!("expected applied replay result, got {other:?}").into()),
    }
}

fn frame_clock(message: &TimedMessage) -> TestResult<u64> {
    match &message.message {
        WorkerMessage::Frame {
            sensor_clock_us, ..
        } => Ok(*sensor_clock_us),
        other => Err(format!("expected frame, got {other:?}").into()),
    }
}

struct Benchmark<'a> {
    report: &'a FixtureReport,
    info: &'a NativeReplayInfo,
    fixture_generation_ms: f64,
    setup_ms: f64,
    spawn_to_ready_ms: f64,
    first_frame_latency_ms: f64,
    ready_to_first_frame_ms: f64,
    sequential_frames: u64,
    sequential_intervals: &'a [f64],
    sequential_window_ms: f64,
    sequential_effective_fps: f64,
    sequential_events: u64,
    seek_latencies: &'a [f64],
    forward_step_latencies: &'a [f64],
    backward_step_latencies: &'a [f64],
    pause_acks: &'a [f64],
    resume_acks: &'a [f64],
    frames_received: u64,
    events_delivered: u64,
    shutdown_to_finished_ms: f64,
    total_elapsed_ms: f64,
    exit_code: i32,
    clean_exit: bool,
    peak_rss_kib: u64,
    metrics: Option<ReplayMetrics>,
}

#[allow(clippy::too_many_lines)]
fn print_json(value: &Benchmark<'_>) -> TestResult<()> {
    let intervals = stats(value.sequential_intervals)?;
    let seeks = stats(value.seek_latencies)?;
    let forward = stats(value.forward_step_latencies)?;
    let backward = stats(value.backward_step_latencies)?;
    let pause = stats(value.pause_acks)?;
    let resume = stats(value.resume_acks)?;
    println!("{{");
    println!("  \"fixture_path\": \"{}\",", value.info.path.display());
    println!("  \"fixture_bytes\": {},", value.report.bytes);
    println!("  \"event_count\": {},", value.report.events);
    println!("  \"trigger_count\": {},", value.report.triggers);
    println!("  \"chunk_count\": {},", value.info.chunk_count);
    println!(
        "  \"fixture_generation_ms\": {:.3},",
        value.fixture_generation_ms
    );
    println!("  \"setup_ms\": {:.3},", value.setup_ms);
    println!("  \"spawn_to_ready_ms\": {:.3},", value.spawn_to_ready_ms);
    println!(
        "  \"first_frame_latency_ms\": {:.3},",
        value.first_frame_latency_ms
    );
    println!(
        "  \"ready_to_first_frame_ms\": {:.3},",
        value.ready_to_first_frame_ms
    );
    println!("  \"sequential_frames\": {},", value.sequential_frames);
    println!(
        "  \"sequential_window_ms\": {:.3},",
        value.sequential_window_ms
    );
    println!(
        "  \"sequential_frame_interval_p50_ms\": {:.3},",
        intervals.p50
    );
    println!(
        "  \"sequential_frame_interval_p95_ms\": {:.3},",
        intervals.p95
    );
    println!(
        "  \"sequential_frame_interval_max_ms\": {:.3},",
        intervals.max
    );
    println!(
        "  \"sequential_effective_fps\": {:.3},",
        value.sequential_effective_fps
    );
    println!("  \"sequential_events\": {},", value.sequential_events);
    println!("  \"seek_count\": {},", value.seek_latencies.len());
    println!("  \"seek_p50_ms\": {:.3},", seeks.p50);
    println!("  \"seek_p95_ms\": {:.3},", seeks.p95);
    println!("  \"seek_max_ms\": {:.3},", seeks.max);
    println!(
        "  \"step_forward_count\": {},",
        value.forward_step_latencies.len()
    );
    println!("  \"step_forward_p50_ms\": {:.3},", forward.p50);
    println!("  \"step_forward_p95_ms\": {:.3},", forward.p95);
    println!("  \"step_forward_max_ms\": {:.3},", forward.max);
    println!(
        "  \"step_backward_count\": {},",
        value.backward_step_latencies.len()
    );
    println!("  \"step_backward_p50_ms\": {:.3},", backward.p50);
    println!("  \"step_backward_p95_ms\": {:.3},", backward.p95);
    println!("  \"step_backward_max_ms\": {:.3},", backward.max);
    println!("  \"pause_ack_count\": {},", value.pause_acks.len());
    println!("  \"pause_ack_p50_ms\": {:.3},", pause.p50);
    println!("  \"pause_ack_p95_ms\": {:.3},", pause.p95);
    println!("  \"pause_ack_max_ms\": {:.3},", pause.max);
    println!("  \"resume_ack_count\": {},", value.resume_acks.len());
    println!("  \"resume_ack_p50_ms\": {:.3},", resume.p50);
    println!("  \"resume_ack_p95_ms\": {:.3},", resume.p95);
    println!("  \"resume_ack_max_ms\": {:.3},", resume.max);
    println!("  \"events_delivered\": {},", value.events_delivered);
    println!("  \"frames_received\": {},", value.frames_received);
    println!(
        "  \"dropped_pending_frames\": {},",
        json_optional(value.metrics.and_then(|metrics| metrics.dropped_frames))
    );
    println!(
        "  \"reader_peak_retained_bytes\": {},",
        json_optional(
            value
                .metrics
                .and_then(|metrics| metrics.reader_peak_retained_bytes)
        )
    );
    println!(
        "  \"preview_retained_bytes\": {},",
        json_optional(
            value
                .metrics
                .and_then(|metrics| metrics.preview_retained_bytes)
        )
    );
    println!("  \"peak_rss_kib\": {},", value.peak_rss_kib);
    println!(
        "  \"shutdown_to_finished_ms\": {:.3},",
        value.shutdown_to_finished_ms
    );
    println!("  \"total_elapsed_ms\": {:.3},", value.total_elapsed_ms);
    println!("  \"exit_code\": {},", value.exit_code);
    println!("  \"clean_exit\": {}", value.clean_exit);
    println!("}}");
    Ok(())
}

#[derive(Clone, Copy, Debug, Default)]
struct Stats {
    p50: f64,
    p95: f64,
    max: f64,
}

fn stats(values: &[f64]) -> TestResult<Stats> {
    if values.is_empty() {
        return Ok(Stats::default());
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let max = sorted
        .last()
        .copied()
        .ok_or("statistics sample set became empty")?;
    Ok(Stats {
        p50: percentile(&sorted, 50.0)?,
        p95: percentile(&sorted, 95.0)?,
        max,
    })
}

fn percentile(values: &[f64], percentile: f64) -> TestResult<f64> {
    if values.is_empty() {
        return Ok(0.0);
    }
    let rank = ((percentile / 100.0) * values.len() as f64).ceil() as usize;
    let index = rank.saturating_sub(1).min(values.len() - 1);
    let value = values
        .iter()
        .copied()
        .nth(index)
        .ok_or_else(|| format!("percentile index {index} outside {} samples", values.len()))?;
    Ok(value)
}

fn duration_ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1_000.0
}

fn json_optional(value: Option<u64>) -> String {
    match value {
        Some(value) => value.to_string(),
        None => "null".to_owned(),
    }
}

fn environment_value(name: &str) -> TestResult<Option<String>> {
    match std::env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(value)) => {
            Err(format!("environment variable {name} is not valid UTF-8: {value:?}").into())
        }
    }
}

fn environment_u64(name: &str, default: u64) -> TestResult<u64> {
    match environment_value(name)? {
        Some(value) => with_context(value.parse::<u64>(), || {
            format!("parse environment variable {name}={value:?}")
        }),
        None => Ok(default),
    }
}

fn environment_usize(name: &str, default: usize) -> TestResult<usize> {
    match environment_value(name)? {
        Some(value) => with_context(value.parse::<usize>(), || {
            format!("parse environment variable {name}={value:?}")
        }),
        None => Ok(default),
    }
}

fn environment_f64(name: &str, default: f64) -> TestResult<f64> {
    match environment_value(name)? {
        Some(value) => with_context(value.parse::<f64>(), || {
            format!("parse environment variable {name}={value:?}")
        }),
        None => Ok(default),
    }
}
