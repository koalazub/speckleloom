use std::{
    collections::VecDeque,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};

use super::{
    TestResult, panic_payload_message,
    protocol::{
        self, DecodedDiagnostics, DecodedExportReceipt, DecodedReplaySnapshot, ReplayCommand,
        ReplayOperation, WorkerMessage,
        wire::{self, CommandKind},
    },
    with_context,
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
    pub finished_at: Instant,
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
    reader_failure: Arc<Mutex<Option<String>>>,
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

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

pub fn decode_worker_packet(bytes: &[u8]) -> TestResult<WorkerMessage> {
    match protocol::decode_worker_message(bytes) {
        Ok(message) => Ok(message),
        Err(error) => Err(format!(
            "decode worker packet ({} bytes) failed: category={:?} fatal={} message={}",
            bytes.len(),
            error.category,
            error.fatal,
            error.message
        )
        .into()),
    }
}

impl ReplayWorker {
    pub fn spawn_replay(path: &Path, fps: f64) -> TestResult<Self> {
        let mut command = replay_command_line(path, fps)?;
        command.env_remove("CAPTURE_REPLAY_METRICS");
        Self::spawn_command(command, false)
    }

    pub fn spawn_synthetic(fps: f64) -> TestResult<Self> {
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

    pub fn spawn_benchmark_replay(path: &Path, fps: f64, metrics: bool) -> TestResult<Self> {
        let mut command = replay_command_line(path, fps)?;
        if metrics {
            command.env("CAPTURE_REPLAY_METRICS", "1");
        } else {
            command.env_remove("CAPTURE_REPLAY_METRICS");
        }
        Self::spawn_command(command, metrics)
    }

    fn spawn_command(mut command: Command, sample_rss: bool) -> TestResult<Self> {
        let environment = TempWorkspace::new()?;
        environment.apply_environment(&mut command);
        let spawn_at = Instant::now();
        let mut child = command.spawn()?;
        let stdin = child.stdin.take();
        let Some(stdout) = child.stdout.take() else {
            return Err("spawned replay worker has no piped stdout".into());
        };
        let Some(stderr) = child.stderr.take() else {
            return Err("spawned replay worker has no piped stderr".into());
        };
        let pid = child.id();
        let rss = sample_rss.then(|| RssSampler::start(pid));
        let (sender, messages) = mpsc::channel();
        let reader_failure = Arc::new(Mutex::new(None));
        let reader_failure_thread = Arc::clone(&reader_failure);
        let reader = thread::spawn(move || {
            let mut stdout = BufReader::new(stdout);
            loop {
                match protocol::read_packet(&mut stdout) {
                    Ok(Some(bytes)) => {
                        let at = Instant::now();
                        match protocol::decode_worker_message(&bytes) {
                            Ok(message) => {
                                if let Err(send_error) = sender.send(TimedMessage { message, at }) {
                                    eprintln!("replay worker message channel closed: {send_error}");
                                    return;
                                }
                            }
                            Err(error) => {
                                let failure = format!(
                                    "decode replay packet ({} bytes) failed: category={:?} fatal={} message={}",
                                    bytes.len(),
                                    error.category,
                                    error.fatal,
                                    error.message
                                );
                                *lock_unpoisoned(&reader_failure_thread) = Some(failure);
                                return;
                            }
                        }
                    }
                    Ok(None) => return,
                    Err(error) => {
                        *lock_unpoisoned(&reader_failure_thread) =
                            Some(format!("replay worker output read failed: {error}"));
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
                        lines.push(format!("replay worker stderr read failed: {error}"));
                        break;
                    }
                }
            }
            lines
        });
        Ok(Self {
            child,
            stdin,
            messages,
            deferred: VecDeque::new(),
            reader: Some(reader),
            reader_failure,
            stderr: Some(stderr),
            rss,
            spawn_at,
            frames_received: 0,
            last_frame_sequence: 0,
            last_diagnostics: None,
            _environment: environment,
            message_timeout: DEFAULT_MESSAGE_TIMEOUT,
            reaped: false,
        })
    }

    fn state_summary(&self) -> String {
        let reader_failure = lock_unpoisoned(&self.reader_failure).clone();
        format!(
            "frames_received={} last_frame_sequence={} last_diagnostics={:?} reader_failure={reader_failure:?}",
            self.frames_received, self.last_frame_sequence, self.last_diagnostics
        )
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

    pub fn send(&mut self, packet: &[u8]) -> TestResult<()> {
        let Some(stdin) = self.stdin.as_mut() else {
            return Err("replay worker stdin is closed".into());
        };
        stdin.write_all(packet)?;
        stdin.flush()?;
        Ok(())
    }

    pub fn send_command(&mut self, kind: CommandKind) -> TestResult<()> {
        let packet = protocol::encode_command(kind)?;
        self.send(&packet)
    }

    pub fn send_command_with_path(
        &mut self,
        kind: CommandKind,
        path: &str,
        accumulation_ms: u32,
    ) -> TestResult<()> {
        let packet = protocol::encode_command_with_path(kind, path, accumulation_ms)?;
        self.send(&packet)
    }

    pub fn send_replay_command(
        &mut self,
        generation: u64,
        request_id: u64,
        canonical: &Path,
        operation: ReplayOperation,
    ) -> TestResult<ReplayReply> {
        let command = replay_command(generation, request_id, canonical, operation)?;
        let packet = protocol::encode_replay_command(&command)?;
        self.send(&packet)?;
        let result = self.wait_for(|message| {
            matches!(
                message,
                WorkerMessage::ReplayResult { request_id: id, .. } if *id == request_id
            )
        })?;
        match result.message {
            WorkerMessage::ReplayResult {
                generation,
                request_id,
                outcome,
                temporal_state_reset,
                message,
                snapshot,
                receipt,
            } => Ok(ReplayReply {
                generation,
                request_id,
                outcome,
                temporal_state_reset,
                message,
                snapshot,
                receipt,
            }),
            other => {
                Err(format!("expected ReplayResult for request {request_id}, got {other:?}").into())
            }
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

    pub fn next_message(&mut self) -> TestResult<TimedMessage> {
        match self.next_timeout(self.message_timeout) {
            Ok(message) => Ok(message),
            Err(RecvTimeoutError::Timeout) => Err(format!(
                "worker message timeout after {:?}; {}",
                self.message_timeout,
                self.state_summary()
            )
            .into()),
            Err(RecvTimeoutError::Disconnected) => Err(format!(
                "worker output closed before message; {}",
                self.state_summary()
            )
            .into()),
        }
    }

    pub fn next(&mut self) -> TestResult<WorkerMessage> {
        let message = self.next_message()?;
        Ok(message.message)
    }

    pub fn wait_for(
        &mut self,
        predicate: impl Fn(&WorkerMessage) -> bool,
    ) -> TestResult<TimedMessage> {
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
                let remaining = match self.message_timeout.checked_sub(started.elapsed()) {
                    Some(remaining) => remaining,
                    None => Duration::ZERO,
                };
                if remaining.is_zero() {
                    return Err(format!(
                        "worker message timeout after {:?}; {}",
                        self.message_timeout,
                        self.state_summary()
                    )
                    .into());
                }
                let message = match self.messages.recv_timeout(remaining) {
                    Ok(message) => message,
                    Err(RecvTimeoutError::Timeout) => {
                        return Err(format!(
                            "worker message timeout after {:?}; {}",
                            self.message_timeout,
                            self.state_summary()
                        )
                        .into());
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        return Err(format!(
                            "worker output closed before matching message; {}",
                            self.state_summary()
                        )
                        .into());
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
        match found {
            Some(message) => Ok(message),
            None => Err(format!(
                "matching worker message was not found; {}",
                self.state_summary()
            )
            .into()),
        }
    }

    pub fn wait_for_message(
        &mut self,
        predicate: impl Fn(&WorkerMessage) -> bool,
    ) -> TestResult<WorkerMessage> {
        let message = self.wait_for(predicate)?;
        Ok(message.message)
    }

    pub fn drain_quiet(&mut self, quiet: Duration, poll: Duration) -> TestResult<()> {
        let mut deadline = Instant::now() + quiet;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Ok(());
            }
            let timeout = deadline.saturating_duration_since(now).min(poll);
            match self.next_timeout(timeout) {
                Ok(_) => deadline = Instant::now() + quiet,
                Err(RecvTimeoutError::Timeout) => return Ok(()),
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(format!(
                        "worker output closed during quiet drain; {}",
                        self.state_summary()
                    )
                    .into());
                }
            }
        }
    }

    pub fn shutdown(mut self) -> TestResult<WorkerShutdown> {
        let packet = protocol::encode_command(CommandKind::Shutdown)?;
        self.send(&packet)?;
        self.finish_after_finished()
    }

    pub fn close_stdin_and_wait(mut self) -> TestResult<WorkerShutdown> {
        drop(self.stdin.take());
        self.finish_after_finished()
    }

    fn finish_after_finished(mut self) -> TestResult<WorkerShutdown> {
        let finished =
            self.wait_for(|message| matches!(message, WorkerMessage::Finished { .. }))?;
        let finished_at = finished.at;
        let (total_events, error) = match finished.message {
            WorkerMessage::Finished {
                total_events,
                error,
                ..
            } => (total_events, error),
            other => return Err(format!("expected Finished message, got {other:?}").into()),
        };
        drop(self.stdin.take());
        let status = self.child.wait()?;
        self.reaped = true;
        let exit_at = Instant::now();
        if let Some(reader) = self.reader.take() {
            match reader.join() {
                Ok(()) => {}
                Err(payload) => {
                    return Err(format!(
                        "worker reader thread panicked: {}",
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
                        "worker stderr thread panicked: {}",
                        panic_payload_message(payload.as_ref())
                    )
                    .into());
                }
            },
            None => Vec::new(),
        };
        let metrics = parse_metrics(&stderr)?;
        let peak_rss_kib = match self.rss.take() {
            Some(sampler) => sampler.finish(),
            None => 0,
        };
        let exit_code = status
            .code()
            .ok_or_else(|| format!("replay worker terminated without an exit code: {status:?}"))?;
        let clean_exit = status.success() && error.is_none();
        Ok(WorkerShutdown {
            total_events,
            error,
            success: status.success(),
            exit_code,
            clean_exit,
            finished_at,
            exit_at,
            peak_rss_kib,
            metrics,
        })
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
            match self.child.try_wait() {
                Ok(None) => {
                    if let Err(error) = self.child.kill()
                        && error.kind() != std::io::ErrorKind::InvalidInput
                    {
                        eprintln!("replay worker kill failed during cleanup: {error}");
                    }
                }
                Ok(Some(_)) => {}
                Err(error) => eprintln!("replay worker try_wait failed during cleanup: {error}"),
            }
            if let Err(error) = self.child.wait() {
                eprintln!("replay worker wait failed during cleanup: {error}");
            }
        }
        if let Some(reader) = self.reader.take() {
            match reader.join() {
                Ok(()) => {}
                Err(payload) => eprintln!(
                    "replay worker reader thread panicked during cleanup: {}",
                    panic_payload_message(payload.as_ref())
                ),
            }
        }
        if let Some(stderr) = self.stderr.take() {
            match stderr.join() {
                Ok(lines) => drop(lines),
                Err(payload) => eprintln!(
                    "replay worker stderr thread panicked during cleanup: {}",
                    panic_payload_message(payload.as_ref())
                ),
            }
        }
        if let Some(rss) = self.rss.take() {
            rss.finish();
        }
    }
}

pub fn replay_command(
    generation: u64,
    request_id: u64,
    canonical: &Path,
    operation: ReplayOperation,
) -> TestResult<ReplayCommand> {
    let input_path = canonical
        .to_str()
        .ok_or_else(|| {
            format!(
                "replay input path is not valid UTF-8: {}",
                canonical.display()
            )
        })?
        .to_owned();
    Ok(ReplayCommand {
        generation,
        request_id,
        source_generation: generation,
        input_path: Some(input_path),
        operation,
    })
}

fn replay_command_line(path: &Path, fps: f64) -> TestResult<Command> {
    let input = path
        .to_str()
        .ok_or_else(|| format!("replay input path is not valid UTF-8: {}", path.display()))?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_capture_replay"));
    command
        .args([
            "replay",
            "--input",
            input,
            "--accumulation-ms",
            "50",
            "--preview-fps",
            &fps.to_string(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Ok(command)
}

fn parse_metrics(lines: &[String]) -> TestResult<Option<ReplayMetrics>> {
    let Some(line) = lines
        .iter()
        .find(|line| line.starts_with("CAPTURE_REPLAY_METRICS "))
    else {
        return Ok(None);
    };
    let mut metrics = ReplayMetrics::default();
    for field in line
        .trim_start_matches("CAPTURE_REPLAY_METRICS ")
        .split_ascii_whitespace()
    {
        let Some((key, value)) = field.split_once('=') else {
            return Err(format!("malformed replay metrics field {field:?}").into());
        };
        let parsed = with_context(value.parse::<u64>(), || {
            format!("parse replay metric {key}={value:?}")
        })?;
        match key {
            "dropped_frames" => metrics.dropped_frames = Some(parsed),
            "reader_peak_retained_bytes" => metrics.reader_peak_retained_bytes = Some(parsed),
            "preview_retained_bytes" => metrics.preview_retained_bytes = Some(parsed),
            "diagnostics_requested" => metrics.diagnostics_requested = Some(parsed),
            "diagnostics_published" => metrics.diagnostics_published = Some(parsed),
            "diagnostics_coalesced" => metrics.diagnostics_coalesced = Some(parsed),
            "diagnostics_forced" => metrics.diagnostics_forced = Some(parsed),
            _ => {}
        }
    }
    Ok(Some(metrics))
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
                let guard = lock_unpoisoned(lock);
                let (guard, _) =
                    match condvar
                        .wait_timeout_while(guard, Duration::from_millis(50), |stop| !*stop)
                    {
                        Ok(result) => result,
                        Err(poisoned) => poisoned.into_inner(),
                    };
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
        {
            let mut stop = lock_unpoisoned(lock);
            *stop = true;
        }
        condvar.notify_all();
        if let Some(thread) = self.thread.take() {
            match thread.join() {
                Ok(()) => {}
                Err(payload) => eprintln!(
                    "rss sampler thread panicked: {}",
                    panic_payload_message(payload.as_ref())
                ),
            }
        }
        self.peak.load(Ordering::Acquire)
    }
}
