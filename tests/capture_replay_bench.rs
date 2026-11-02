#[allow(dead_code)]
#[path = "../src/replay_worker_protocol.rs"]
mod protocol;

use std::{
    collections::VecDeque,
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};

use native_replay::{
    NativeReplayInfo, NativeReplayReader,
    fixture::{FixtureConfig, FixtureReport, write_fixture},
};
use protocol::{
    DecodedDiagnostics, DecodedReplaySnapshot, ReplayCommand, ReplayOperation, WorkerMessage,
    wire::CommandKind,
};

const DEFAULT_EVENTS: u64 = 1_000_000;
const DEFAULT_SEEKS: usize = 64;
const DEFAULT_STEPS: usize = 25;
const DEFAULT_WINDOW_MS: u64 = 2_000;
const DEFAULT_FPS: f64 = 120.0;
const ACCUMULATION_MS: u32 = 50;

#[test]
#[ignore = "protocol benchmark harness; run with just replay-protocol-benchmark"]
fn capture_replay_protocol_benchmark() {
    let events = environment_u64("REPLAY_BENCH_EVENTS", DEFAULT_EVENTS);
    let seeks = environment_usize("REPLAY_BENCH_SEEKS", DEFAULT_SEEKS).max(50);
    let steps = environment_usize("REPLAY_BENCH_STEPS", DEFAULT_STEPS).max(1);
    let window_ms = environment_u64("REPLAY_BENCH_WINDOW_MS", DEFAULT_WINDOW_MS).max(250);
    let fps = environment_f64("REPLAY_BENCH_FPS", DEFAULT_FPS).clamp(1.0, 240.0);
    let path =
        std::path::PathBuf::from("target").join(format!("replay-protocol-bench-{events}.mcap"));
    std::fs::create_dir_all("target").expect("target directory");

    let fixture_started = Instant::now();
    let report = write_fixture(
        &path,
        &FixtureConfig {
            events,
            events_per_message: 8_192,
            trigger_interval_us: 100_000,
            start_us: 0,
            width: 640,
            height: 480,
            chunk_size_bytes: 1024 * 1024,
            indexed: true,
            message_indexes: true,
            device_attachment: None,
        },
    )
    .expect("fixture");
    let fixture_generation = fixture_started.elapsed();

    let setup_started = Instant::now();
    let info = NativeReplayReader::open(&path)
        .expect("fixture reader")
        .info()
        .clone();
    assert_eq!(info.declared_event_count, Some(report.events));
    let setup = setup_started.elapsed();

    warmup(&path, fps);

    let mut worker = HarnessWorker::spawn(&path, fps, true);
    let spawn_at = worker.spawn_at;
    let ready = worker.wait_for(|message| matches!(message, WorkerMessage::Ready { .. }));
    let spawn_to_ready = ready.at.duration_since(spawn_at);
    let replay_ready =
        worker.wait_for(|message| matches!(message, WorkerMessage::ReplayReady { .. }));
    let generation = match replay_ready.message {
        WorkerMessage::ReplayReady { generation, .. } => generation,
        _ => unreachable!(),
    };
    let _configuration =
        worker.wait_for(|message| matches!(message, WorkerMessage::Configuration { .. }));
    let _initial_diagnostics =
        worker.wait_for(|message| matches!(message, WorkerMessage::Diagnostics(_)));
    let first_frame = worker.wait_for(|message| matches!(message, WorkerMessage::Frame { .. }));
    let first_frame_latency = first_frame.at.duration_since(spawn_at);
    let ready_to_first_frame = first_frame.at.duration_since(ready.at);

    let (sequential_frames, sequential_intervals, sequential_window, sequential_fps) =
        collect_sequential(&mut worker, first_frame.at, window_ms, info.sensor_end_us);
    let sequential_events = worker
        .last_diagnostics
        .as_ref()
        .and_then(|diagnostics| diagnostics.total_events)
        .unwrap_or(0);

    let mut request_id = 1_u64;
    let pause_started = Instant::now();
    worker.send(&protocol::encode_replay_command(&command(
        generation,
        request_id,
        &path,
        ReplayOperation::SetPlayback { playing: false },
    )));
    let pause_result = worker.wait_for(|message| {
        matches!(
            message,
            WorkerMessage::ReplayResult {
                request_id: matched,
                ..
            } if *matched == request_id
        )
    });
    let initial_pause_ack = pause_started.elapsed();
    let _ = applied_snapshot(&pause_result);
    request_id += 1;
    worker.drain_quiet(Duration::from_millis(100), Duration::from_millis(10));

    let mut seek_latencies = Vec::with_capacity(seeks);
    for index in 0..seeks {
        let fraction = (index + 1) as f64 / (seeks + 1) as f64;
        let span = info.sensor_end_us.saturating_sub(info.sensor_start_us);
        let target = info
            .sensor_start_us
            .saturating_add((span as f64 * fraction) as u64);
        let baseline = worker.last_frame_sequence;
        let sent = Instant::now();
        worker.send(&protocol::encode_replay_command(&command(
            generation,
            request_id,
            &path,
            ReplayOperation::Seek {
                sensor_time_us: target,
            },
        )));
        let result = worker.wait_for(|message| {
            matches!(
                message,
                WorkerMessage::ReplayResult {
                    request_id: matched,
                    ..
                } if *matched == request_id
            )
        });
        let _ = applied_snapshot(&result);
        let frame = worker.wait_for(|message| {
            matches!(
                message,
                WorkerMessage::Frame { sequence, .. } if *sequence > baseline
            )
        });
        let frame_clock = frame_clock(&frame);
        assert!(
            frame_clock >= target,
            "seek target {target} produced frame clock {frame_clock}"
        );
        seek_latencies.push(sent.elapsed().as_secs_f64() * 1_000.0);
        request_id += 1;
        worker.drain_quiet(Duration::from_millis(10), Duration::from_millis(5));
    }

    let step_start = info
        .sensor_start_us
        .saturating_add((info.sensor_end_us - info.sensor_start_us) / 10);
    let baseline = worker.last_frame_sequence;
    worker.send(&protocol::encode_replay_command(&command(
        generation,
        request_id,
        &path,
        ReplayOperation::Seek {
            sensor_time_us: step_start,
        },
    )));
    let result = worker.wait_for(|message| {
        matches!(
            message,
            WorkerMessage::ReplayResult {
                request_id: matched,
                ..
            } if *matched == request_id
        )
    });
    let mut step_snapshot = applied_snapshot(&result);
    let _ = worker.wait_for(|message| {
        matches!(
            message,
            WorkerMessage::Frame { sequence, .. } if *sequence > baseline
        )
    });
    request_id += 1;
    worker.drain_quiet(Duration::from_millis(10), Duration::from_millis(5));

    let mut forward_steps = Vec::new();
    let mut backward_steps = Vec::new();
    for _ in 0..steps {
        let Some(target) = step_snapshot.next_step_target_us else {
            break;
        };
        let baseline = worker.last_frame_sequence;
        let sent = Instant::now();
        worker.send(&protocol::encode_replay_command(&command(
            generation,
            request_id,
            &path,
            ReplayOperation::StepForward {
                from_sensor_time_us: step_snapshot.cursor_us,
                to_sensor_time_us: target,
            },
        )));
        let result = worker.wait_for(|message| {
            matches!(
                message,
                WorkerMessage::ReplayResult {
                    request_id: matched,
                    ..
                } if *matched == request_id
            )
        });
        step_snapshot = applied_snapshot(&result);
        let frame = worker.wait_for(|message| {
            matches!(
                message,
                WorkerMessage::Frame { sequence, .. } if *sequence > baseline
            )
        });
        assert!(frame_clock(&frame) >= target);
        forward_steps.push(sent.elapsed().as_secs_f64() * 1_000.0);
        request_id += 1;
        worker.drain_quiet(Duration::from_millis(10), Duration::from_millis(5));
    }
    for _ in 0..steps {
        let Some(target) = step_snapshot.previous_step_target_us else {
            break;
        };
        let baseline = worker.last_frame_sequence;
        let sent = Instant::now();
        worker.send(&protocol::encode_replay_command(&command(
            generation,
            request_id,
            &path,
            ReplayOperation::StepBackward {
                from_sensor_time_us: step_snapshot.cursor_us,
                to_sensor_time_us: target,
            },
        )));
        let result = worker.wait_for(|message| {
            matches!(
                message,
                WorkerMessage::ReplayResult {
                    request_id: matched,
                    ..
                } if *matched == request_id
            )
        });
        step_snapshot = applied_snapshot(&result);
        let frame = worker.wait_for(|message| {
            matches!(
                message,
                WorkerMessage::Frame { sequence, .. } if *sequence > baseline
            )
        });
        assert!(frame_clock(&frame) >= target);
        backward_steps.push(sent.elapsed().as_secs_f64() * 1_000.0);
        request_id += 1;
        worker.drain_quiet(Duration::from_millis(10), Duration::from_millis(5));
    }

    let mut pause_acks = vec![initial_pause_ack.as_secs_f64() * 1_000.0];
    let mut resume_acks = Vec::new();
    for _ in 0..5 {
        let sent = Instant::now();
        worker.send(&protocol::encode_replay_command(&command(
            generation,
            request_id,
            &path,
            ReplayOperation::SetPlayback { playing: true },
        )));
        let result = worker.wait_for(|message| {
            matches!(
                message,
                WorkerMessage::ReplayResult {
                    request_id: matched,
                    ..
                } if *matched == request_id
            )
        });
        let _ = applied_snapshot(&result);
        resume_acks.push(sent.elapsed().as_secs_f64() * 1_000.0);
        request_id += 1;
        let sent = Instant::now();
        worker.send(&protocol::encode_replay_command(&command(
            generation,
            request_id,
            &path,
            ReplayOperation::SetPlayback { playing: false },
        )));
        let result = worker.wait_for(|message| {
            matches!(
                message,
                WorkerMessage::ReplayResult {
                    request_id: matched,
                    ..
                } if *matched == request_id
            )
        });
        let _ = applied_snapshot(&result);
        pause_acks.push(sent.elapsed().as_secs_f64() * 1_000.0);
        request_id += 1;
        worker.drain_quiet(Duration::from_millis(20), Duration::from_millis(5));
    }
    let frames_received = worker.frames_received;
    let shutdown_sent = Instant::now();
    let outcome = worker.shutdown();
    let shutdown_latency = outcome.finished_at.map_or(0.0, |finished| {
        finished.duration_since(shutdown_sent).as_secs_f64() * 1_000.0
    });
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
    });
}

fn warmup(path: &std::path::Path, fps: f64) {
    let mut worker = HarnessWorker::spawn(path, fps, false);
    let _ = worker.wait_for(|message| matches!(message, WorkerMessage::Ready { .. }));
    let _ = worker.wait_for(|message| matches!(message, WorkerMessage::Frame { .. }));
    let _ = worker.shutdown();
}

fn collect_sequential(
    worker: &mut HarnessWorker,
    first_frame_at: Instant,
    window_ms: u64,
    sensor_end_us: u64,
) -> (u64, Vec<f64>, Duration, f64) {
    let deadline = first_frame_at + Duration::from_millis(window_ms);
    let mut frame_times = vec![first_frame_at];
    let mut sensor_clock = worker
        .last_diagnostics
        .as_ref()
        .and_then(|diagnostics| diagnostics.sensor_clock_us)
        .unwrap_or(0);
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
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    let end = if done {
        *frame_times.last().expect("frame")
    } else {
        Instant::now().min(deadline)
    };
    let window = end.saturating_duration_since(first_frame_at);
    let intervals = frame_times
        .windows(2)
        .map(|pair| duration_ms(pair[1].duration_since(pair[0])))
        .collect::<Vec<_>>();
    let fps = if window.as_secs_f64() > 0.0 {
        frame_times.len() as f64 / window.as_secs_f64()
    } else {
        0.0
    };
    (frame_times.len() as u64, intervals, window, fps)
}

fn command(
    generation: u64,
    request_id: u64,
    path: &std::path::Path,
    operation: ReplayOperation,
) -> ReplayCommand {
    ReplayCommand {
        generation,
        request_id,
        source_generation: generation,
        input_path: Some(path.to_str().expect("utf8 path").to_owned()),
        operation,
    }
}

fn applied_snapshot(message: &TimedMessage) -> DecodedReplaySnapshot {
    let WorkerMessage::ReplayResult {
        outcome,
        snapshot: Some(snapshot),
        ..
    } = &message.message
    else {
        panic!("expected applied replay result, got {:?}", message.message)
    };
    assert_eq!(*outcome, protocol::wire::ReplayAnalysisOutcomeKind::Applied);
    snapshot.clone()
}

fn frame_clock(message: &TimedMessage) -> u64 {
    match &message.message {
        WorkerMessage::Frame {
            sensor_clock_us, ..
        } => *sensor_clock_us,
        other => panic!("expected frame, got {other:?}"),
    }
}

struct HarnessWorker {
    child: Child,
    stdin: Option<ChildStdin>,
    messages: Receiver<TimedMessage>,
    deferred: VecDeque<TimedMessage>,
    reader: thread::JoinHandle<()>,
    stderr: thread::JoinHandle<Vec<String>>,
    rss: RssSampler,
    spawn_at: Instant,
    frames_received: u64,
    last_frame_sequence: u64,
    last_diagnostics: Option<DecodedDiagnostics>,
}

impl HarnessWorker {
    fn spawn(path: &std::path::Path, fps: f64, metrics: bool) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_capture_replay"));
        command
            .arg("replay")
            .arg("--input")
            .arg(path)
            .arg("--accumulation-ms")
            .arg(ACCUMULATION_MS.to_string())
            .arg("--preview-fps")
            .arg(fps.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if metrics {
            command.env("CAPTURE_REPLAY_METRICS", "1");
        }
        let spawn_at = Instant::now();
        let mut child = command.spawn().expect("spawn capture_replay");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("stdout");
        let stderr = child.stderr.take().expect("stderr");
        let pid = child.id();
        let rss = RssSampler::start(pid);
        let (sender, messages) = mpsc::channel();
        let reader = thread::spawn(move || {
            let mut stdout = BufReader::new(stdout);
            loop {
                match protocol::read_packet(&mut stdout) {
                    Ok(Some(bytes)) => {
                        let at = Instant::now();
                        let message = match protocol::decode_worker_message(&bytes) {
                            Ok(message) => message,
                            Err(error) => panic!("worker packet decode failed: {error:?}"),
                        };
                        if sender.send(TimedMessage { message, at }).is_err() {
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
            child,
            stdin,
            messages,
            deferred: VecDeque::new(),
            reader,
            stderr,
            rss,
            spawn_at,
            frames_received: 0,
            last_frame_sequence: 0,
            last_diagnostics: None,
        }
    }

    fn send(&mut self, packet: &[u8]) {
        let stdin = self.stdin.as_mut().expect("worker stdin");
        stdin.write_all(packet).expect("write control packet");
        stdin.flush().expect("flush control packet");
    }

    fn next_timeout(&mut self, timeout: Duration) -> Result<TimedMessage, RecvTimeoutError> {
        if let Some(message) = self.deferred.pop_front() {
            return Ok(message);
        }
        self.receive_timeout(timeout)
    }

    fn receive_timeout(&mut self, timeout: Duration) -> Result<TimedMessage, RecvTimeoutError> {
        let timed = self.messages.recv_timeout(timeout)?;
        self.note_message(&timed);
        Ok(timed)
    }

    fn note_message(&mut self, timed: &TimedMessage) {
        match &timed.message {
            WorkerMessage::Frame { sequence, .. } => {
                self.frames_received = self.frames_received.saturating_add(1);
                self.last_frame_sequence = self.last_frame_sequence.max(*sequence);
            }
            WorkerMessage::Diagnostics(diagnostics) => {
                self.last_diagnostics = Some(diagnostics.clone());
            }
            _ => {}
        }
    }

    fn wait_for(&mut self, predicate: impl Fn(&WorkerMessage) -> bool) -> TimedMessage {
        let mut deferred = VecDeque::new();
        let mut found = None;
        while let Some(message) = self.deferred.pop_front() {
            if predicate(&message.message) {
                found = Some(message);
                break;
            }
            deferred.push_back(message);
        }
        if found.is_none() {
            loop {
                let message = self
                    .messages
                    .recv_timeout(Duration::from_secs(30))
                    .expect("worker message timeout");
                self.note_message(&message);
                if predicate(&message.message) {
                    found = Some(message);
                    break;
                }
                deferred.push_back(message);
            }
        }
        while let Some(message) = deferred.pop_back() {
            self.deferred.push_front(message);
        }
        found.expect("matching message")
    }

    fn drain_quiet(&mut self, quiet: Duration, poll: Duration) {
        let mut deadline = Instant::now() + quiet;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return;
            }
            let timeout = deadline.saturating_duration_since(now).min(poll);
            match self.next_timeout(timeout) {
                Ok(_) => deadline = Instant::now() + quiet,
                Err(RecvTimeoutError::Timeout) => return,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn shutdown(mut self) -> ShutdownOutcome {
        self.send(&protocol::encode_command(CommandKind::Shutdown));
        let finished = self.wait_for(|message| matches!(message, WorkerMessage::Finished { .. }));
        let finished_at = Some(finished.at);
        let (total_events, error) = match finished.message {
            WorkerMessage::Finished {
                total_events,
                error,
                ..
            } => (total_events, error),
            _ => unreachable!(),
        };
        drop(self.stdin.take());
        let status = self.child.wait().expect("wait for worker");
        let exit_at = Instant::now();
        let peak_rss_kib = self.rss.finish();
        self.reader.join().expect("reader thread");
        let stderr = self.stderr.join().expect("stderr thread");
        let metrics = parse_metrics(&stderr);
        let clean_exit = status.success() && error.is_none();
        ShutdownOutcome {
            total_events,
            finished_at,
            exit_at,
            exit_code: status.code().unwrap_or(-1),
            clean_exit,
            peak_rss_kib,
            metrics,
        }
    }
}

struct TimedMessage {
    message: WorkerMessage,
    at: Instant,
}

struct ShutdownOutcome {
    total_events: u64,
    finished_at: Option<Instant>,
    exit_at: Instant,
    exit_code: i32,
    clean_exit: bool,
    peak_rss_kib: u64,
    metrics: Option<WorkerMetrics>,
}

#[derive(Clone, Copy, Debug, Default)]
struct WorkerMetrics {
    dropped_frames: Option<u64>,
    reader_peak_retained_bytes: Option<u64>,
    preview_retained_bytes: Option<u64>,
}

fn parse_metrics(lines: &[String]) -> Option<WorkerMetrics> {
    let line = lines
        .iter()
        .find(|line| line.starts_with("CAPTURE_REPLAY_METRICS "))?;
    let mut metrics = WorkerMetrics::default();
    for field in line
        .trim_start_matches("CAPTURE_REPLAY_METRICS ")
        .split_ascii_whitespace()
    {
        let Some((key, value)) = field.split_once('=') else {
            continue;
        };
        let value = value.parse::<u64>().ok();
        match key {
            "dropped_frames" => metrics.dropped_frames = value,
            "reader_peak_retained_bytes" => metrics.reader_peak_retained_bytes = value,
            "preview_retained_bytes" => metrics.preview_retained_bytes = value,
            _ => {}
        }
    }
    Some(metrics)
}

struct RssSampler {
    stop: Arc<AtomicBool>,
    peak: Arc<AtomicU64>,
    thread: thread::JoinHandle<()>,
}

impl RssSampler {
    fn start(pid: u32) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let peak = Arc::new(AtomicU64::new(0));
        let thread_stop = Arc::clone(&stop);
        let thread_peak = Arc::clone(&peak);
        let thread = thread::spawn(move || {
            while !thread_stop.load(Ordering::Acquire) {
                if let Ok(output) = Command::new("ps")
                    .args(["-o", "rss=", "-p", &pid.to_string()])
                    .output()
                    && let Ok(text) = String::from_utf8(output.stdout)
                    && let Ok(rss) = text.trim().parse::<u64>()
                {
                    thread_peak.fetch_max(rss, Ordering::AcqRel);
                }
                thread::sleep(Duration::from_millis(50));
            }
        });
        Self { stop, peak, thread }
    }

    fn finish(self) -> u64 {
        self.stop.store(true, Ordering::Release);
        let _ = self.thread.join();
        self.peak.load(Ordering::Acquire)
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
    metrics: Option<WorkerMetrics>,
}

#[allow(clippy::too_many_lines)]
fn print_json(value: &Benchmark<'_>) {
    let intervals = stats(value.sequential_intervals);
    let seeks = stats(value.seek_latencies);
    let forward = stats(value.forward_step_latencies);
    let backward = stats(value.backward_step_latencies);
    let pause = stats(value.pause_acks);
    let resume = stats(value.resume_acks);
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
}

#[derive(Clone, Copy, Debug, Default)]
struct Stats {
    p50: f64,
    p95: f64,
    max: f64,
}

fn stats(values: &[f64]) -> Stats {
    if values.is_empty() {
        return Stats::default();
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    Stats {
        p50: percentile(&sorted, 50.0),
        p95: percentile(&sorted, 95.0),
        max: *sorted.last().expect("nonempty"),
    }
}

fn percentile(values: &[f64], percentile: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let rank = ((percentile / 100.0) * values.len() as f64).ceil() as usize;
    values[rank.saturating_sub(1).min(values.len() - 1)]
}

fn duration_ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1_000.0
}

fn json_optional(value: Option<u64>) -> String {
    value.map_or_else(|| "null".to_owned(), |value| value.to_string())
}

fn environment_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn environment_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn environment_f64(name: &str, default: f64) -> f64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}
