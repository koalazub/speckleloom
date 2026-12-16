use std::{
    collections::VecDeque,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};

use super::{
    protocol::{
        self, DecodedDiagnostics, DecodedExportReceipt, DecodedReplaySnapshot, ReplayCommand,
        ReplayOperation, WorkerMessage,
        wire::{self, CommandKind},
    },
    workspace::TempWorkspace,
};

pub const DEFAULT_MESSAGE_TIMEOUT: Duration = Duration::from_secs(30);

pub struct TimedMessage {
    pub message: WorkerMessage,
    pub at: Instant,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReplayReply {
    pub generation: u64,
    pub request_id: u64,
    pub outcome: wire::ReplayAnalysisOutcomeKind,
    pub temporal_state_reset: bool,
    pub message: Option<String>,
    pub snapshot: Option<DecodedReplaySnapshot>,
    pub receipt: Option<DecodedExportReceipt>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ReplayMetrics {
    pub dropped_frames: Option<u64>,
    pub reader_peak_retained_bytes: Option<u64>,
    pub preview_retained_bytes: Option<u64>,
    pub diagnostics_requested: Option<u64>,
    pub diagnostics_published: Option<u64>,
    pub diagnostics_coalesced: Option<u64>,
    pub diagnostics_forced: Option<u64>,
}

pub struct WorkerShutdown {
    pub total_events: u64,
    pub error: Option<String>,
    pub success: bool,
    pub exit_code: i32,
    pub clean_exit: bool,
    pub finished_at: Option<Instant>,
    pub exit_at: Instant,
    pub peak_rss_kib: u64,
    pub metrics: Option<ReplayMetrics>,
}

pub struct ReplayWorker {
    child: Child,
    stdin: Option<ChildStdin>,
    messages: Receiver<TimedMessage>,
    deferred: VecDeque<TimedMessage>,
    reader: Option<thread::JoinHandle<()>>,
    stderr: Option<thread::JoinHandle<Vec<String>>>,
    rss: Option<RssSampler>,
    spawn_at: Instant,
    frames_received: u64,
    last_frame_sequence: u64,
    last_diagnostics: Option<DecodedDiagnostics>,
    _environment: TempWorkspace,
    message_timeout: Duration,
    reaped: bool,
}

impl ReplayWorker {
    pub fn spawn_replay(path: &Path, fps: f64) -> Self {
        let mut command = replay_command_line(path, fps);
        command.env_remove("CAPTURE_REPLAY_METRICS");
        Self::spawn_command(command, false)
    }

    pub fn spawn_synthetic(fps: f64) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_capture_replay"));
        command
            .args([
                "synthetic",
                "--accumulation-ms",
                "20",
                "--preview-fps",
                &fps.to_string(),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        Self::spawn_command(command, false)
    }

    pub fn spawn_benchmark_replay(path: &Path, fps: f64, metrics: bool) -> Self {
        let mut command = replay_command_line(path, fps);
        if metrics {
            command.env("CAPTURE_REPLAY_METRICS", "1");
        } else {
            command.env_remove("CAPTURE_REPLAY_METRICS");
        }
        Self::spawn_command(command, metrics)
    }

    fn spawn_command(mut command: Command, sample_rss: bool) -> Self {
        let environment = TempWorkspace::new();
        environment.apply_environment(&mut command);
        let spawn_at = Instant::now();
        let mut child = command.spawn().expect("spawn capture_replay");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("worker stdout");
        let stderr = child.stderr.take().expect("worker stderr");
        let pid = child.id();
        let rss = sample_rss.then(|| RssSampler::start(pid));
        let (sender, messages) = mpsc::channel();
        let reader = thread::spawn(move || {
            let mut stdout = BufReader::new(stdout);
            loop {
                match protocol::read_packet(&mut stdout) {
                    Ok(Some(bytes)) => {
                        let at = Instant::now();
                        let message =
                            protocol::decode_worker_message(&bytes).expect("worker packet");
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
            reader: Some(reader),
            stderr: Some(stderr),
            rss,
            spawn_at,
            frames_received: 0,
            last_frame_sequence: 0,
            last_diagnostics: None,
            _environment: environment,
            message_timeout: DEFAULT_MESSAGE_TIMEOUT,
            reaped: false,
        }
    }

    pub fn spawn_at(&self) -> Instant {
        self.spawn_at
    }

    pub fn frames_received(&self) -> u64 {
        self.frames_received
    }

    pub fn last_frame_sequence(&self) -> u64 {
        self.last_frame_sequence
    }

    pub fn last_diagnostics(&self) -> Option<&DecodedDiagnostics> {
        self.last_diagnostics.as_ref()
    }

    pub fn send(&mut self, packet: &[u8]) {
        let stdin = self.stdin.as_mut().expect("worker stdin");
        stdin.write_all(packet).expect("write control packet");
        stdin.flush().expect("flush control packet");
    }

    pub fn send_command(&mut self, kind: CommandKind) {
        self.send(&protocol::encode_command(kind).expect("command packet"));
    }

    pub fn send_command_with_path(&mut self, kind: CommandKind, path: &str, accumulation_ms: u32) {
        self.send(
            &protocol::encode_command_with_path(kind, path, accumulation_ms)
                .expect("command packet"),
        );
    }

    pub fn send_replay_command(
        &mut self,
        generation: u64,
        request_id: u64,
        canonical: &Path,
        operation: ReplayOperation,
    ) -> ReplayReply {
        let command = replay_command(generation, request_id, canonical, operation);
        self.send(&protocol::encode_replay_command(&command).expect("replay command packet"));
        let result = self.wait_for(|message| {
            matches!(
                message,
                WorkerMessage::ReplayResult { request_id: id, .. } if *id == request_id
            )
        });
        let WorkerMessage::ReplayResult {
            generation,
            request_id,
            outcome,
            temporal_state_reset,
            message,
            snapshot,
            receipt,
        } = result.message
        else {
            unreachable!()
        };
        ReplayReply {
            generation,
            request_id,
            outcome,
            temporal_state_reset,
            message,
            snapshot,
            receipt,
        }
    }

    pub fn next_timeout(&mut self, timeout: Duration) -> Result<TimedMessage, RecvTimeoutError> {
        if let Some(message) = self.deferred.pop_front() {
            return Ok(message);
        }
        let timed = self.messages.recv_timeout(timeout)?;
        self.note_message(&timed);
        Ok(timed)
    }

    pub fn next_message(&mut self) -> TimedMessage {
        match self.next_timeout(self.message_timeout) {
            Ok(message) => message,
            Err(RecvTimeoutError::Timeout) => {
                panic!("worker message timeout after {:?}", self.message_timeout)
            }
            Err(RecvTimeoutError::Disconnected) => panic!("worker output closed before message"),
        }
    }

    pub fn next(&mut self) -> WorkerMessage {
        self.next_message().message
    }

    pub fn wait_for(&mut self, predicate: impl Fn(&WorkerMessage) -> bool) -> TimedMessage {
        let started = Instant::now();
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
                let remaining = self
                    .message_timeout
                    .checked_sub(started.elapsed())
                    .unwrap_or_default();
                if remaining.is_zero() {
                    panic!("worker message timeout after {:?}", self.message_timeout);
                }
                let message = match self.messages.recv_timeout(remaining) {
                    Ok(message) => message,
                    Err(RecvTimeoutError::Timeout) => {
                        panic!("worker message timeout after {:?}", self.message_timeout)
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        panic!("worker output closed before matching message")
                    }
                };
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
        found.expect("matching worker message")
    }

    pub fn wait_for_message(
        &mut self,
        predicate: impl Fn(&WorkerMessage) -> bool,
    ) -> WorkerMessage {
        self.wait_for(predicate).message
    }

    pub fn drain_quiet(&mut self, quiet: Duration, poll: Duration) {
        let mut deadline = Instant::now() + quiet;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return;
            }
            let timeout = deadline.saturating_duration_since(now).min(poll);
            match self.next_timeout(timeout) {
                Ok(_) => deadline = Instant::now() + quiet,
                Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    pub fn shutdown(mut self) -> WorkerShutdown {
        let packet = protocol::encode_command(CommandKind::Shutdown).expect("command packet");
        self.send(&packet);
        self.finish_after_finished()
    }

    pub fn close_stdin_and_wait(mut self) -> WorkerShutdown {
        drop(self.stdin.take());
        self.finish_after_finished()
    }

    fn finish_after_finished(mut self) -> WorkerShutdown {
        let finished = self.wait_for(|message| matches!(message, WorkerMessage::Finished { .. }));
        let finished_at = finished.at;
        let WorkerMessage::Finished {
            total_events,
            error,
            ..
        } = finished.message
        else {
            unreachable!()
        };
        drop(self.stdin.take());
        let status = self.child.wait().expect("wait for replay worker");
        self.reaped = true;
        let exit_at = Instant::now();
        if let Some(reader) = self.reader.take() {
            reader.join().expect("worker reader thread");
        }
        let stderr = self
            .stderr
            .take()
            .map(|handle| handle.join().expect("worker stderr thread"))
            .unwrap_or_default();
        let metrics = parse_metrics(&stderr);
        let peak_rss_kib = self.rss.take().map_or(0, RssSampler::finish);
        let clean_exit = status.success() && error.is_none();
        WorkerShutdown {
            total_events,
            error,
            success: status.success(),
            exit_code: status.code().unwrap_or(-1),
            clean_exit,
            finished_at: Some(finished_at),
            exit_at,
            peak_rss_kib,
            metrics,
        }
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
}

impl Drop for ReplayWorker {
    fn drop(&mut self) {
        drop(self.stdin.take());
        if !self.reaped {
            if matches!(self.child.try_wait(), Ok(None)) {
                let _ = self.child.kill();
            }
            let _ = self.child.wait();
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        if let Some(stderr) = self.stderr.take() {
            let _ = stderr.join();
        }
        if let Some(rss) = self.rss.take() {
            let _ = rss.finish();
        }
    }
}

pub fn replay_command(
    generation: u64,
    request_id: u64,
    canonical: &Path,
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

pub fn encode_export_cancel(generation: u64, request_id: u64) -> Vec<u8> {
    let mut builder = flatbuffers::FlatBufferBuilder::new();
    let payload = wire::ReplayExportCancelRequest::create(
        &mut builder,
        &wire::ReplayExportCancelRequestArgs {
            generation,
            export_request_id: request_id,
        },
    );
    capture_protocol_core::encode_packet(
        &mut builder,
        wire::Payload::ReplayExportCancelRequest,
        payload.as_union_value(),
    )
    .expect("export cancel packet")
}

fn replay_command_line(path: &Path, fps: f64) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_capture_replay"));
    command
        .args([
            "replay",
            "--input",
            path.to_str().expect("utf8 path"),
            "--accumulation-ms",
            "50",
            "--preview-fps",
            &fps.to_string(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn parse_metrics(lines: &[String]) -> Option<ReplayMetrics> {
    let line = lines
        .iter()
        .find(|line| line.starts_with("CAPTURE_REPLAY_METRICS "))?;
    let mut metrics = ReplayMetrics::default();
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
            "diagnostics_requested" => metrics.diagnostics_requested = value,
            "diagnostics_published" => metrics.diagnostics_published = value,
            "diagnostics_coalesced" => metrics.diagnostics_coalesced = value,
            "diagnostics_forced" => metrics.diagnostics_forced = value,
            _ => {}
        }
    }
    Some(metrics)
}

struct RssSampler {
    stop: Arc<(Mutex<bool>, Condvar)>,
    peak: Arc<AtomicU64>,
    thread: Option<thread::JoinHandle<()>>,
}

impl RssSampler {
    fn start(pid: u32) -> Self {
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let peak = Arc::new(AtomicU64::new(0));
        let thread_stop = Arc::clone(&stop);
        let thread_peak = Arc::clone(&peak);
        let thread = thread::spawn(move || {
            loop {
                if let Ok(output) = Command::new("ps")
                    .args(["-o", "rss=", "-p", &pid.to_string()])
                    .output()
                    && let Ok(text) = String::from_utf8(output.stdout)
                    && let Ok(rss) = text.trim().parse::<u64>()
                {
                    thread_peak.fetch_max(rss, Ordering::AcqRel);
                }
                let (lock, condvar) = &*thread_stop;
                let guard = lock.lock().expect("rss sampler lock");
                let (guard, _) = condvar
                    .wait_timeout_while(guard, Duration::from_millis(50), |stop| !*stop)
                    .expect("rss sampler wait");
                if *guard {
                    break;
                }
            }
        });
        Self {
            stop,
            peak,
            thread: Some(thread),
        }
    }

    fn finish(mut self) -> u64 {
        let (lock, condvar) = &*self.stop;
        *lock.lock().expect("rss sampler lock") = true;
        condvar.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        self.peak.load(Ordering::Acquire)
    }
}
