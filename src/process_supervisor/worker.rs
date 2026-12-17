use super::*;

pub const STDERR_LIMIT: usize = 4096;
pub const STOP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
pub enum WakeReason {
    StdoutState = 1,
    StdoutEof = 2,
    Stderr = 4,
    StderrEof = 8,
    Control = 16,
    ChildExit = 32,
    Shutdown = 64,
    StopWatchdog = 128,
}

#[derive(Default)]
pub struct WakeState {
    pending: u16,
}

#[derive(Default)]
pub struct EventLatch {
    state: Mutex<WakeState>,
    changed: Condvar,
}

impl EventLatch {
    pub(super) fn signal(&self, reason: WakeReason) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.pending |= reason as u16;
        self.changed.notify_one();
    }

    pub(super) fn wait(&self, timeout: Option<Duration>) -> Option<u16> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.pending == 0 {
            state = match timeout {
                Some(timeout) => {
                    let (state, result) = self
                        .changed
                        .wait_timeout_while(state, timeout, |state| state.pending == 0)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if result.timed_out() && state.pending == 0 {
                        return None;
                    }
                    state
                }
                None => self
                    .changed
                    .wait_while(state, |state| state.pending == 0)
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
            };
        }
        let reasons = std::mem::take(&mut state.pending);
        Some(reasons)
    }
}

impl WakeReason {
    pub(super) fn present(self, reasons: u16) -> bool {
        reasons & self as u16 != 0
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        let send_result = {
            let mut lifecycle = self
                .bench
                .lifecycle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match &mut *lifecycle {
                BenchLifecycle::Active {
                    handle,
                    desired,
                    recording,
                    watermark,
                    ..
                } if *desired == BenchDesired::On
                    || *recording == BenchRecordingPhase::DarkenedForRecording =>
                {
                    let outcome = handle.set_displays_on();
                    if outcome.is_ok() {
                        watermark.note_displays_on();
                    }
                    outcome.map(|_| ())
                }
                _ => Ok(()),
            }
        };
        match send_result {
            Ok(()) => {}
            Err(error) => {
                self.bench_shared().record_bench_event(
                    BenchEvent::CommandFailed(error.to_string()),
                    &self.notifications,
                );
            }
        }
        let active = matches!(
            self.inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .phase,
            Phase::Starting | Phase::Running | Phase::Stopping
        );
        if Arc::strong_count(&self.control) != 1 || !active {
            return;
        }
        self.signal_worker(WakeReason::Shutdown);
        if let Some(sender) = self
            .control
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
        {
            let _ = sender.try_send(Control::Stop);
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MessageReceived {
    #[default]
    Pending,
    Received,
}

impl MessageReceived {
    fn from_received(received: bool) -> Self {
        if received {
            Self::Received
        } else {
            Self::Pending
        }
    }

    pub(super) fn is_received(self) -> bool {
        matches!(self, Self::Received)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PipeState {
    #[default]
    Open,
    Closed,
}

impl PipeState {
    pub(super) fn is_closed(self) -> bool {
        matches!(self, Self::Closed)
    }
}

#[derive(Default)]
pub struct ReaderState {
    finished: MessageReceived,
    frame: Option<PreviewFrame>,
    total_events: u64,
    pub(super) session_errors: VecDeque<SessionDiagnostic>,
    error: Option<String>,
    pub(super) diagnostics: Option<Diagnostics>,
    diagnostics_tag: Option<(u64, u64)>,
    terminal_recording_failure_generation: Option<u64>,
    device_capabilities: Option<Evk4DeviceCapabilities>,
    configuration_state: Option<ConfigurationState>,
    replay_analysis_ready: Option<ReplayAnalysisReady>,
    hot_pixel_reports: VecDeque<capture_protocol::HotPixelBaselineReport>,
    piezo_builder: crate::piezo_graph::PiezoSignalBuilder,
    piezo_dirty: bool,
    camera: MessageReceived,
    stdout: PipeState,
    stderr: String,
    stderr_pipe: PipeState,
}

impl ReaderState {
    pub(super) fn push_session_error(
        &mut self,
        category: crate::session_diagnostics::DiagnosticCategory,
        message: &str,
    ) {
        let diagnostic = SessionDiagnostic::from_category(category, message);
        if self
            .session_errors
            .iter()
            .any(|existing| existing.is_duplicate_of(&diagnostic))
        {
            return;
        }
        if self.session_errors.len() == MAX_SESSION_DIAGNOSTICS {
            self.session_errors.pop_front();
        }
        self.session_errors.push_back(diagnostic);
    }

    pub(super) fn push_stderr(&mut self, message: &str) {
        for character in message.chars().chain(std::iter::once('\n')) {
            if self.stderr.len() + character.len_utf8() > STDERR_LIMIT {
                break;
            }
            self.stderr.push(character);
        }
    }
}

pub fn accept_worker_diagnostics(state: &mut ReaderState, diagnostics: Diagnostics) -> bool {
    let generation = diagnostics.session_generation;
    let sequence = diagnostics.diagnostic_sequence;
    if generation == 0 || sequence == 0 {
        if state.diagnostics_tag.is_some() {
            return false;
        }
    } else {
        if let Some((accepted_generation, accepted_sequence)) = state.diagnostics_tag
            && (generation < accepted_generation
                || (generation == accepted_generation && sequence <= accepted_sequence))
        {
            return false;
        }
        state.diagnostics_tag = Some((generation, sequence));
    }
    let reports_failure =
        diagnostics.recording.phase == Some(capture_protocol::wire::RecordingPhase::Failed);
    let terminal_failure = reports_failure && !diagnostics.recording.retry_allowed();
    if let Some(failure_generation) = state.terminal_recording_failure_generation
        && generation <= failure_generation
        && !reports_failure
    {
        return false;
    }
    if terminal_failure {
        state.terminal_recording_failure_generation = Some(generation);
    } else if state
        .terminal_recording_failure_generation
        .is_some_and(|failure_generation| generation > failure_generation)
    {
        state.terminal_recording_failure_generation = None;
    }
    state.diagnostics = Some(diagnostics);
    true
}

pub fn append_limited(target: &mut String, value: &str) {
    for character in value.chars() {
        if target.len() + character.len_utf8() > STDERR_LIMIT {
            break;
        }
        target.push(character);
    }
}

fn send_shutdown_command(
    child_stdin: &mut ControlPipe<std::process::ChildStdin>,
    stderr_text: &mut String,
) -> bool {
    let bytes = match capture_protocol::encode_command(UiCommand::Shutdown, "", 0) {
        Ok(bytes) => bytes,
        Err(error) => {
            append_limited(
                stderr_text,
                &format!("Graceful shutdown command could not be encoded: {error}\n"),
            );
            return false;
        }
    };
    if let Err(error) = child_stdin.send(&bytes) {
        append_limited(
            stderr_text,
            &format!(
                "Graceful shutdown was not requested because the capture control pipe closed. Capture will be interrupted.\n{error}\n"
            ),
        );
        return false;
    }
    true
}

pub struct StopRequest<'a> {
    child_pid: &'a str,
    shutdown_input: Option<&'a mut ControlPipe<std::process::ChildStdin>>,
    inner: &'a Arc<SnapshotStore>,
    notifications: &'a Arc<NotificationRegistry>,
    latch: &'a Arc<EventLatch>,
    watchdog_cancel: &'a mut Option<mpsc::Receiver<()>>,
    stop_watchdog: &'a mut Option<thread::JoinHandle<()>>,
    stopping: &'a mut bool,
    stderr_text: &'a mut String,
    message: &'a str,
}

pub fn request_stop(request: StopRequest<'_>) {
    let StopRequest {
        child_pid,
        shutdown_input,
        inner,
        notifications,
        latch,
        watchdog_cancel,
        stop_watchdog,
        stopping,
        stderr_text,
        message,
    } = request;
    if *stopping {
        return;
    }
    *stopping = true;
    set(inner, notifications, |snapshot| {
        snapshot.phase = Phase::Stopping;
        snapshot.message = message.to_owned();
    });
    if let Some(cancelled) = watchdog_cancel.take() {
        let watchdog_latch = Arc::clone(latch);
        *stop_watchdog = Some(thread::spawn(move || {
            if matches!(
                cancelled.recv_timeout(STOP_TIMEOUT),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                watchdog_latch.signal(WakeReason::StopWatchdog);
            }
        }));
    }
    if !shutdown_input.is_some_and(|input| send_shutdown_command(input, stderr_text)) {
        let process_group = format!("-{child_pid}");
        if let Err(error) = Command::new("/bin/kill")
            .args(["-s", "INT", &process_group])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
        {
            stderr_text.push_str(&format!("interrupt signal failed: {error}\n"));
        }
    }
}

pub fn run_worker(
    launch: Launch,
    inner: Arc<SnapshotStore>,
    control: Receiver<Control>,
    notifications: Arc<NotificationRegistry>,
    latch: Arc<EventLatch>,
    replay: Arc<ReplaySubsystem>,
    bench: BenchSharedArcs,
) {
    use std::os::unix::process::CommandExt;

    let native_shutdown = launch
        .program
        .file_name()
        .is_some_and(|name| name == "capture_native" || name == "capture_replay");
    let mut command = Command::new(&launch.program);
    command
        .args(&launch.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            set(&inner, &notifications, |snapshot| {
                snapshot.phase = Phase::Error;
                snapshot.message = format!("Could not start {}: {error}", launch.program.display());
                snapshot
                    .session_errors
                    .push(SessionDiagnostic::from_terminal(
                        snapshot.source,
                        &snapshot.message,
                    ));
            });
            return;
        }
    };
    let process_id = child.id();
    let process_id_text = process_id.to_string();
    let mut child_stdin = match child.stdin.take() {
        Some(stdin) => match ControlPipe::new(stdin) {
            Ok(input) => input,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                set(&inner, &notifications, |snapshot| {
                    snapshot.phase = Phase::Error;
                    snapshot.message = format!("Could not configure capture control pipe: {error}");
                });
                return;
            }
        },
        None => {
            let _ = child.kill();
            let _ = child.wait();
            set(&inner, &notifications, |snapshot| {
                snapshot.phase = Phase::Error;
                snapshot.message = "Capture control pipe was not created".into();
            });
            return;
        }
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        set(&inner, &notifications, |snapshot| {
            snapshot.phase = Phase::Error;
            snapshot.message = "Capture stdout pipe was not created".into();
        });
        return;
    };
    let Some(stderr) = child.stderr.take() else {
        let _ = child.kill();
        let _ = child.wait();
        set(&inner, &notifications, |snapshot| {
            snapshot.phase = Phase::Error;
            snapshot.message = "Capture stderr pipe was not created".into();
        });
        return;
    };
    let output_state = Arc::new(Mutex::new(ReaderState::default()));
    let stdout_state = Arc::clone(&output_state);
    let stdout_latch = Arc::clone(&latch);
    let stdout_replay = Arc::clone(&replay);
    let stdout_thread = thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut sequence = 0;
        loop {
            match capture_protocol::read_message(&mut reader, &mut sequence) {
                Ok(Some(Ok(capture_protocol::Message::Frame(frame)))) => {
                    match PreviewFrame::make_image(&frame.pixels, frame.width, frame.height) {
                        Some((image, positive_count, negative_count)) => {
                            let mut state = stdout_state
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            state.frame = Some(PreviewFrame {
                                sequence: frame.sequence,
                                sensor_clock_us: frame.sensor_clock_us,
                                positive_count,
                                negative_count,
                                image,
                                sensor_width: frame.sensor_width,
                                sensor_height: frame.sensor_height,
                            });
                        }
                        None => {
                            let mut state = stdout_state
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            state.error = Some(format!(
                                "preview frame {} pixels do not match {}x{}",
                                frame.sequence, frame.width, frame.height
                            ));
                        }
                    }
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::Ready {
                    source: ready_source,
                    device,
                    ..
                }))) => {
                    {
                        let mut state = stdout_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        state.camera = MessageReceived::from_received(
                            ready_source == capture_protocol::Source::Camera && device.is_some(),
                        );
                    }
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::DeviceCapabilities(capabilities)))) => {
                    {
                        let mut state = stdout_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        state.device_capabilities = Some(capabilities);
                    }
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::ConfigurationState(configuration)))) => {
                    {
                        let mut state = stdout_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        state.configuration_state = Some(*configuration);
                    }
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::ReplayAnalysisReady(ready)))) => {
                    {
                        let mut state = stdout_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        state.replay_analysis_ready = Some(ready);
                    }
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::ReplayAnalysisProgressEvent(progress)))) => {
                    stdout_replay.queue_event(ReplayAnalysisEvent::Progress(progress));
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::ReplayAnalysisResult(result)))) => {
                    if let crate::replay_analysis_ui::ReplayAnalysisOutcome::Applied {
                        snapshot,
                        ..
                    } = &result.outcome
                    {
                        let mut state = stdout_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        match state.replay_analysis_ready.as_mut() {
                            Some(ready) if ready.generation == result.generation => {
                                ready.snapshot = snapshot.clone();
                            }
                            Some(_) => {}
                            None => {
                                state.replay_analysis_ready = Some(ReplayAnalysisReady {
                                    generation: result.generation,
                                    snapshot: snapshot.clone(),
                                });
                            }
                        }
                    }
                    stdout_replay.queue_event(ReplayAnalysisEvent::Result(Box::new(result)));
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::HotPixelBaselineReport(report)))) => {
                    {
                        let mut state = stdout_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        if state.hot_pixel_reports.len() >= 8 {
                            state.hot_pixel_reports.pop_front();
                        }
                        state.hot_pixel_reports.push_back(report);
                    }
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::Piezo(batch)))) => {
                    {
                        let mut state = stdout_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        for sample in &batch.samples {
                            state.piezo_builder.push(sample);
                        }
                        state.piezo_dirty = true;
                    }
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::Diagnostics(diagnostics)))) => {
                    {
                        let mut state = stdout_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        if let Some(total) = diagnostics.acquisition.total_events {
                            state.total_events = state.total_events.max(total);
                        }
                        accept_worker_diagnostics(&mut state, *diagnostics);
                    }
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::Error { category, message }))) => {
                    let category =
                        crate::session_diagnostics::DiagnosticCategory::from_wire(&category);
                    {
                        let mut state = stdout_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        state.push_session_error(category, &message);
                    }
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::Finished {
                    total_events,
                    error,
                    ..
                }))) => {
                    {
                        let mut state = stdout_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        state.finished = MessageReceived::Received;
                        state.total_events = state.total_events.max(total_events);
                        if let Some(error) = error {
                            state.push_session_error(
                                crate::session_diagnostics::DiagnosticCategory::WorkerExit,
                                &error,
                            );
                        }
                    }
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(_))) => stdout_latch.signal(WakeReason::StdoutState),
                Ok(Some(Err(error))) => {
                    let message = error.to_string();
                    {
                        let mut state = stdout_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        state.error = Some(message.clone());
                        state.push_session_error(
                            crate::session_diagnostics::DiagnosticCategory::Protocol,
                            &message,
                        );
                        state.stdout = PipeState::Closed;
                    }
                    stdout_latch.signal(WakeReason::StdoutEof);
                    break;
                }
                Ok(None) => {
                    {
                        let mut state = stdout_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        state.stdout = PipeState::Closed;
                    }
                    stdout_latch.signal(WakeReason::StdoutEof);
                    break;
                }
                Err(error) => {
                    let message = format!("capture protocol read failed: {error}");
                    {
                        let mut state = stdout_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        state.error = Some(message.clone());
                        state.push_session_error(
                            crate::session_diagnostics::DiagnosticCategory::Protocol,
                            &message,
                        );
                        state.stdout = PipeState::Closed;
                    }
                    stdout_latch.signal(WakeReason::StdoutEof);
                    break;
                }
            }
        }
    });
    let stderr_state = Arc::clone(&output_state);
    let stderr_latch = Arc::clone(&latch);
    let stderr_thread = thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut line = Vec::with_capacity(513);
        loop {
            use std::io::Read;
            line.clear();
            match (&mut reader).take(513).read_until(b'\n', &mut line) {
                Ok(0) => break,
                Ok(_) => {
                    {
                        let mut state = stderr_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        state.push_stderr(String::from_utf8_lossy(&line).trim_end());
                    }
                    stderr_latch.signal(WakeReason::Stderr);
                }
                Err(error) => {
                    {
                        let mut state = stderr_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        state.push_stderr(&format!("stderr read failed: {error}"));
                    }
                    stderr_latch.signal(WakeReason::Stderr);
                    break;
                }
            }
        }
        {
            let mut state = stderr_state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.stderr_pipe = PipeState::Closed;
        }
        stderr_latch.signal(WakeReason::StderrEof);
    });
    let child_status = Arc::new(Mutex::new(None));
    let waiter_status = Arc::clone(&child_status);
    let waiter_latch = Arc::clone(&latch);
    let child_thread = thread::spawn(move || {
        let status = child.wait().map_err(|error| error.to_string());
        let mut slot = waiter_status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *slot = Some(status);
        waiter_latch.signal(WakeReason::ChildExit);
    });
    let (watchdog_cancel, watchdog_cancel_rx) = mpsc::channel();
    let mut watchdog_cancel_rx = Some(watchdog_cancel_rx);
    let mut stop_watchdog = None;
    let start = Instant::now();
    let mut stopping = false;
    let mut operator_stop_requested = false;
    let mut stop_timed_out = false;
    let mut exit = None;
    let mut stdout_eof = false;
    let mut stderr_eof = false;
    let mut total_events = 0u64;
    let mut last_rate_events = 0u64;
    let mut last_rate_at = start;
    let mut stderr_text = String::new();
    let mut protocol_error = None;
    let mut finished_received = false;
    let mut hot_pixel_stop_sent = None;
    set(&inner, &notifications, |snapshot| {
        snapshot.phase = Phase::Running;
        snapshot.message = "Running".into();
    });

    loop {
        let Some(reasons) = latch.wait(None) else {
            set(&inner, &notifications, |snapshot| {
                snapshot.phase = Phase::Error;
                snapshot.message = "capture event wait returned without a pending event".into();
            });
            break;
        };
        if WakeReason::Control.present(reasons) {
            loop {
                match control.try_recv() {
                    Ok(Control::Stop) => {
                        operator_stop_requested = true;
                        request_stop(StopRequest {
                            child_pid: &process_id_text,
                            shutdown_input: (native_shutdown && exit.is_none())
                                .then_some(&mut child_stdin),
                            inner: &inner,
                            notifications: &notifications,
                            latch: &latch,
                            watchdog_cancel: &mut watchdog_cancel_rx,
                            stop_watchdog: &mut stop_watchdog,
                            stopping: &mut stopping,
                            stderr_text: &mut stderr_text,
                            message: "Stopping and flushing…",
                        });
                    }
                    Ok(Control::Command(kind, path, accumulation_ms)) => {
                        let bytes = match capture_protocol::encode_command(
                            kind,
                            &path,
                            accumulation_ms,
                        ) {
                            Ok(bytes) => bytes,
                            Err(error) => {
                                append_limited(
                                    &mut stderr_text,
                                    &format!("{} command encoding failed: {error}\n", kind.label()),
                                );
                                set(&inner, &notifications, |snapshot| {
                                    snapshot.message = format!(
                                        "The {} command could not be encoded. Restart capture, then retry.",
                                        kind.label()
                                    );
                                });
                                continue;
                            }
                        };
                        if let Err(error) = child_stdin.send(&bytes) {
                            append_limited(
                                &mut stderr_text,
                                &format!("{} command delivery failed: {error}\n", kind.label()),
                            );
                            set(&inner, &notifications, |snapshot| {
                                snapshot.message = format!(
                                    "The {} command could not be delivered. Restart capture, then retry.",
                                    kind.label()
                                );
                                snapshot.control_delivery_failure =
                                    Some(ControlDeliveryFailure::new(kind, &error));
                            });
                        } else {
                            set(&inner, &notifications, |snapshot| {
                                snapshot.control_delivery_failure = None;
                            });
                        }
                    }
                    Ok(Control::Configuration(bytes, generation, request_id)) => {
                        if let Err(error) = child_stdin.send(&bytes) {
                            let message = "Capture is not accepting commands. Restart capture, then apply the configuration again."
                                .to_owned();
                            append_limited(
                                &mut stderr_text,
                                &format!("configuration request delivery failed: {error}\n"),
                            );
                            set(&inner, &notifications, |snapshot| {
                                fail_pending_configuration(
                                    snapshot,
                                    (generation, request_id),
                                    &message,
                                );
                                snapshot.message = message.clone();
                            });
                        }
                    }
                    Ok(Control::StartRecording(bytes)) => {
                        if let Err(error) = child_stdin.send(&bytes) {
                            let message = "Capture is not accepting commands. Restart capture, then start recording again."
                                .to_owned();
                            append_limited(
                                &mut stderr_text,
                                &format!("recording start delivery failed: {error}\n"),
                            );
                            set(&inner, &notifications, |snapshot| {
                                snapshot.message = message.clone();
                                snapshot.session_errors.push(SessionDiagnostic::from_category(
                                    crate::session_diagnostics::DiagnosticCategory::RecordingStartDelivery,
                                    &message,
                                ));
                                if snapshot.session_errors.len() > MAX_SESSION_DIAGNOSTICS {
                                    snapshot.session_errors.remove(0);
                                }
                            });
                        }
                    }
                    Ok(Control::HotPixelBaseline(bytes, generation)) => {
                        if let Err(error) = child_stdin.send(&bytes) {
                            let message = "Capture is not accepting commands. Restart capture, then retry the hot-pixel baseline."
                                .to_owned();
                            append_limited(
                                &mut stderr_text,
                                &format!("hot-pixel baseline delivery failed: {error}\n"),
                            );
                            set(&inner, &notifications, |snapshot| {
                                fail_hot_pixel_request(snapshot, generation, &message);
                                snapshot.message = message.clone();
                            });
                        }
                    }
                    Ok(Control::ReplayAnalysis(bytes, generation, request_id)) => {
                        if let Err(error) = child_stdin.send(&bytes) {
                            let message = "The replay worker is not accepting requests. Restart the replay, then retry the analysis."
                                .to_owned();
                            replay.queue_event(ReplayAnalysisEvent::Result(Box::new(
                                ReplayAnalysisResult {
                                    generation: crate::replay_analysis_ui::ReplaySessionGeneration(
                                        generation,
                                    ),
                                    request_id: crate::replay_analysis_ui::ReplayRequestId(
                                        request_id,
                                    ),
                                    outcome:
                                        crate::replay_analysis_ui::ReplayAnalysisOutcome::Rejected(
                                            message.clone(),
                                        ),
                                },
                            )));
                            append_limited(
                                &mut stderr_text,
                                &format!("replay analysis request delivery failed: {error}\n"),
                            );
                            set(&inner, &notifications, |snapshot| {
                                snapshot.message = message;
                            });
                        }
                    }
                    Ok(Control::ReplayExportCancel(bytes, generation, request_id)) => {
                        if let Err(error) = child_stdin.send(&bytes) {
                            let message = "The replay worker is not accepting requests. Restart the replay before exporting again."
                                .to_owned();
                            replay.queue_event(ReplayAnalysisEvent::Result(Box::new(
                                ReplayAnalysisResult {
                                    generation: crate::replay_analysis_ui::ReplaySessionGeneration(
                                        generation,
                                    ),
                                    request_id: crate::replay_analysis_ui::ReplayRequestId(
                                        request_id,
                                    ),
                                    outcome:
                                        crate::replay_analysis_ui::ReplayAnalysisOutcome::Rejected(
                                            message.clone(),
                                        ),
                                },
                            )));
                            append_limited(
                                &mut stderr_text,
                                &format!("replay export cancel delivery failed: {error}\n"),
                            );
                            set(&inner, &notifications, |snapshot| {
                                snapshot.message = message;
                            });
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        operator_stop_requested = true;
                        if !stopping {
                            request_stop(StopRequest {
                                child_pid: &process_id_text,
                                shutdown_input: (native_shutdown && exit.is_none())
                                    .then_some(&mut child_stdin),
                                inner: &inner,
                                notifications: &notifications,
                                latch: &latch,
                                watchdog_cancel: &mut watchdog_cancel_rx,
                                stop_watchdog: &mut stop_watchdog,
                                stopping: &mut stopping,
                                stderr_text: &mut stderr_text,
                                message: "Closing session…",
                            });
                        }
                        break;
                    }
                }
            }
        }
        if WakeReason::Shutdown.present(reasons) && !stopping {
            operator_stop_requested = true;
            request_stop(StopRequest {
                child_pid: &process_id_text,
                shutdown_input: (native_shutdown && exit.is_none()).then_some(&mut child_stdin),
                inner: &inner,
                notifications: &notifications,
                latch: &latch,
                watchdog_cancel: &mut watchdog_cancel_rx,
                stop_watchdog: &mut stop_watchdog,
                stopping: &mut stopping,
                stderr_text: &mut stderr_text,
                message: "Closing session…",
            });
        }
        if WakeReason::StopWatchdog.present(reasons) && stopping && !stop_timed_out {
            let group = if native_shutdown {
                process_id.to_string()
            } else {
                format!("-{process_id}")
            };
            let signal = if native_shutdown { "USR1" } else { "KILL" };
            match Command::new("/bin/kill")
                .args(["-s", signal, &group])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
            {
                Ok(status) if status.success() => {}
                Ok(status) => set(&inner, &notifications, |snapshot| {
                    snapshot.stderr = format!(
                        "{}\ncapture stop watchdog signal {signal} exited with {status}",
                        snapshot.stderr
                    );
                }),
                Err(error) => set(&inner, &notifications, |snapshot| {
                    snapshot.stderr = format!(
                        "{}\ncapture stop watchdog signal {signal} failed: {error}",
                        snapshot.stderr
                    );
                }),
            }
            stop_timed_out = true;
        }
        if WakeReason::ChildExit.present(reasons)
            && let Some(status) = child_status
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
        {
            exit = Some(status);
            if !stopping {
                request_stop(StopRequest {
                    child_pid: &process_id_text,
                    shutdown_input: (native_shutdown && exit.is_none()).then_some(&mut child_stdin),
                    inner: &inner,
                    notifications: &notifications,
                    latch: &latch,
                    watchdog_cancel: &mut watchdog_cancel_rx,
                    stop_watchdog: &mut stop_watchdog,
                    stopping: &mut stopping,
                    stderr_text: &mut stderr_text,
                    message: "Closing child processes…",
                });
            }
        }

        let mut protocol_failure = None;
        {
            let mut state = output_state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            finished_received |= state.finished.is_received();
            if let Some(frame) = state.frame.take() {
                set(&inner, &notifications, |snapshot| {
                    snapshot.frame = Some(Arc::new(frame));
                });
            }
            if state.piezo_dirty {
                state.piezo_dirty = false;
                if let Some(frame) = state.piezo_builder.publish() {
                    set(&inner, &notifications, |snapshot| {
                        snapshot.piezo_frame = Some(frame);
                    });
                }
            }
            if let Some(diagnostics) = state.diagnostics.take() {
                let rate = diagnostics.acquisition.total_rate_hz;
                let output_bytes = diagnostics.recording.bytes_written;
                let new_recording_phase = diagnostics.recording.phase;
                let recording_path = diagnostics.recording.path.clone();
                let (prior_recording_phase, recorded_context_path) = {
                    let snapshot = inner
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    (
                        snapshot
                            .diagnostics
                            .as_ref()
                            .and_then(|current| current.recording.phase),
                        snapshot.recorded_context_path.clone(),
                    )
                };
                set(&inner, &notifications, |snapshot| {
                    reconcile_recording_context(snapshot, &diagnostics.recording);
                    snapshot.diagnostics = Some(diagnostics);
                    if launch.telemetry && rate.is_some() {
                        snapshot.event_rate = rate;
                    }
                    if let Some(bytes) = output_bytes {
                        snapshot.output_bytes = bytes;
                    }
                });
                let was_recording_active = matches!(
                    prior_recording_phase,
                    Some(
                        capture_protocol::wire::RecordingPhase::Starting
                            | capture_protocol::wire::RecordingPhase::Recording
                            | capture_protocol::wire::RecordingPhase::Flushing
                    )
                );
                let recording_finished = matches!(
                    new_recording_phase,
                    Some(
                        capture_protocol::wire::RecordingPhase::Completed
                            | capture_protocol::wire::RecordingPhase::Idle
                            | capture_protocol::wire::RecordingPhase::Failed
                    )
                );
                let finished_requested_recording = recording_finished
                    && recording_destination_matches(
                        recording_path.as_deref(),
                        recorded_context_path.as_deref(),
                    );
                if (was_recording_active && recording_finished)
                    || (bench.darkened_for_recording() && finished_requested_recording)
                {
                    restore_bench_displays(&bench, &notifications);
                }
            }
            if let Some(configuration) = state.configuration_state.take() {
                set(&inner, &notifications, |snapshot| {
                    if let Err(error) = accept_configuration_state(snapshot, configuration) {
                        snapshot.configuration_error = Some(error);
                    }
                });
            }
            if !state.hot_pixel_reports.is_empty() {
                let reports = std::mem::take(&mut state.hot_pixel_reports);
                set(&inner, &notifications, |snapshot| {
                    for report in reports {
                        accept_hot_pixel_baseline_report(snapshot, report);
                    }
                });
            }
            if let Some(ready) = state.replay_analysis_ready.take() {
                set(&inner, &notifications, |snapshot| {
                    if snapshot.source == Some(capture_protocol::Source::Replay) {
                        snapshot.replay_analysis_ready = Some(ready);
                    }
                });
            }
            if let Some(capabilities) = state.device_capabilities.take() {
                set(&inner, &notifications, |snapshot| {
                    snapshot.device_capabilities = Some(capabilities);
                });
            }
            if state.camera.is_received() {
                set(&inner, &notifications, |snapshot| {
                    snapshot.camera_ready = true
                });
            }
            total_events = total_events.max(state.total_events);
            if !state.session_errors.is_empty() {
                let mut session_errors = inner
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .session_errors
                    .clone();
                while let Some(diagnostic) = state.session_errors.pop_front() {
                    if !session_errors
                        .iter()
                        .any(|existing| existing.is_duplicate_of(&diagnostic))
                    {
                        if session_errors.len() == MAX_SESSION_DIAGNOSTICS {
                            session_errors.remove(0);
                        }
                        session_errors.push(diagnostic);
                    }
                }
                set(&inner, &notifications, |snapshot| {
                    snapshot.session_errors = session_errors;
                });
            }
            let stderr = std::mem::take(&mut state.stderr);
            append_limited(&mut stderr_text, &stderr);
            stdout_eof |= state.stdout.is_closed();
            stderr_eof |= state.stderr_pipe.is_closed();
            if let Some(error) = state.error.take() {
                protocol_error = Some(error.clone());
                protocol_failure = Some(error);
            }
        }
        if let Some(error) = protocol_failure
            && !stopping
        {
            request_stop(StopRequest {
                child_pid: &process_id_text,
                shutdown_input: (native_shutdown && exit.is_none()).then_some(&mut child_stdin),
                inner: &inner,
                notifications: &notifications,
                latch: &latch,
                watchdog_cancel: &mut watchdog_cancel_rx,
                stop_watchdog: &mut stop_watchdog,
                stopping: &mut stopping,
                stderr_text: &mut stderr_text,
                message: &format!("stdout protocol error: {error}"),
            });
        }
        if launch.telemetry && total_events > last_rate_events {
            let elapsed = last_rate_at.elapsed().as_secs_f64();
            if elapsed > 0.0 {
                let rate = total_events.saturating_sub(last_rate_events) as f64 / elapsed;
                set(&inner, &notifications, |snapshot| {
                    snapshot.event_rate = Some(rate);
                });
            }
            last_rate_events = total_events;
            last_rate_at = Instant::now();
        }
        let current_stderr = stderr_text.clone();
        set(&inner, &notifications, |snapshot| {
            snapshot.elapsed = start.elapsed();
            snapshot.total_events = total_events;
            if !current_stderr.is_empty() {
                snapshot.stderr = current_stderr;
            }
            if snapshot.phase == Phase::Starting {
                snapshot.phase = Phase::Running;
                snapshot.message = "Running".into();
            }
        });
        let pending_hot_pixel_stop = if stopping {
            None
        } else {
            inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .hot_pixel
                .cancellation()
                .map(|cancellation| cancellation.generation)
        };
        if let Some(generation) = pending_hot_pixel_stop
            && hot_pixel_stop_sent != Some(generation)
        {
            hot_pixel_stop_sent = Some(generation);
            match encode_hot_pixel_stop(generation) {
                Ok(bytes) => {
                    if let Err(error) = child_stdin.send(&bytes) {
                        append_limited(
                            &mut stderr_text,
                            &format!("hot-pixel stop delivery failed: {error}\n"),
                        );
                    }
                }
                Err(error) => append_limited(&mut stderr_text, &format!("{error}\n")),
            }
        }
        if exit.is_some() && stdout_eof && stderr_eof {
            let _ = watchdog_cancel.send(());
            break;
        }
    }

    let _ = stdout_thread.join();
    let _ = stderr_thread.join();
    let _ = child_thread.join();
    if let Some(watchdog) = stop_watchdog {
        let _ = watchdog.join();
    }
    let bytes = if native_shutdown || launch.output.as_os_str().is_empty() {
        0
    } else {
        match std::fs::metadata(&launch.output) {
            Ok(metadata) => metadata.len(),
            Err(error) => {
                set(&inner, &notifications, |snapshot| {
                    snapshot.stderr = format!(
                        "{}\ncapture output metadata is unavailable: {error}",
                        snapshot.stderr
                    );
                });
                0
            }
        }
    };
    let final_status = match exit {
        Some(status) => status,
        None => {
            set(&inner, &notifications, |snapshot| {
                snapshot.phase = Phase::Error;
                snapshot.completion_reason = Some(CompletionReason::Failed);
                snapshot.message = "capture child exited without an observable status".into();
            });
            return;
        }
    };
    let bytes = if native_shutdown || launch.output.as_os_str().is_empty() {
        let snapshot = inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        snapshot
            .diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.recording.bytes_written)
            .unwrap_or(snapshot.output_bytes)
    } else {
        bytes
    };
    let final_stderr = stderr_text;
    let final_events = total_events;
    let has_session_errors = !inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .session_errors
        .is_empty();
    let completion_missing = !finished_received;
    match final_status {
        Ok(status) => {
            let phase = if protocol_error.is_some()
                || completion_missing
                || has_session_errors
                || !status.success()
                || stop_timed_out
            {
                Phase::Error
            } else {
                Phase::Completed
            };
            let message = if let Some(error) = protocol_error {
                format!("stdout protocol error: {error}")
            } else if stop_timed_out && native_shutdown {
                "Cleanup timed out; child processes stopped; pending recording completion is unconfirmed".into()
            } else if stop_timed_out {
                "Stop timed out; child processes were killed; pending recording completion is unconfirmed".into()
            } else if completion_missing && status.success() && native_shutdown {
                "Capture exited without a cleanup acknowledgement; pending recording is incomplete or unconfirmed".into()
            } else if completion_missing && status.success() {
                "Capture exited without a session completion acknowledgement; pending recording is incomplete or unconfirmed".into()
            } else if has_session_errors {
                format!(
                    "Capture ended with reported errors; process exited with {status}; child processes stopped"
                )
            } else if stopping && status.success() {
                "Completed; output flushed and process stopped".into()
            } else if status.success() {
                "Completed".into()
            } else {
                format!("Process exited with {status}")
            };
            let phase_is_error = phase == Phase::Error;
            let completion_reason = completion_reason_for(&phase, operator_stop_requested);
            set(&inner, &notifications, |snapshot| {
                if let Some(request) = snapshot.pending_configuration_request {
                    let configuration_error = format!(
                        "camera worker exited before configuration request {} returned: {}",
                        request.1, message
                    );
                    fail_pending_configuration(snapshot, request, &configuration_error);
                }
                snapshot.output_bytes = bytes;
                snapshot.total_events = final_events;
                snapshot.replay_analysis_ready = None;
                snapshot.phase = phase;
                snapshot.completion_reason = completion_reason;
                snapshot.recording_context_locked = false;
                snapshot.message = message;
                if phase_is_error {
                    fail_unconfirmed_recording(snapshot);
                }
                snapshot.stderr = final_stderr.chars().take(STDERR_LIMIT).collect();
                if phase_is_error && snapshot.session_errors.is_empty() {
                    snapshot
                        .session_errors
                        .push(SessionDiagnostic::from_terminal(
                            snapshot.source,
                            &snapshot.message,
                        ));
                }
            });
        }
        Err(error) => {
            set(&inner, &notifications, |snapshot| {
                if let Some(request) = snapshot.pending_configuration_request {
                    let configuration_error = format!(
                        "camera worker could not be reaped before configuration request {} returned: {error}",
                        request.1
                    );
                    fail_pending_configuration(snapshot, request, &configuration_error);
                }
                snapshot.output_bytes = bytes;
                snapshot.total_events = final_events;
                snapshot.replay_analysis_ready = None;
                snapshot.phase = Phase::Error;
                snapshot.completion_reason = Some(CompletionReason::Failed);
                snapshot.recording_context_locked = false;
                snapshot.message = format!("Could not reap child: {error}");
                fail_unconfirmed_recording(snapshot);
                snapshot.stderr = final_stderr.chars().take(STDERR_LIMIT).collect();
                if snapshot.session_errors.is_empty() {
                    snapshot
                        .session_errors
                        .push(SessionDiagnostic::from_terminal(
                            snapshot.source,
                            &snapshot.message,
                        ));
                }
            });
        }
    }
}

pub fn fail_unconfirmed_recording(snapshot: &mut Snapshot) {
    let Some(recording) = snapshot
        .diagnostics
        .as_mut()
        .map(|value| &mut value.recording)
    else {
        return;
    };
    fail_unconfirmed_recording_state(recording);
}

pub fn fail_unconfirmed_recording_state(recording: &mut capture_protocol::RecordingDiagnostics) {
    if recording.phase == Some(capture_protocol::wire::RecordingPhase::Completed)
        && recording.finalized
    {
        return;
    }
    if recording.path.is_some()
        || matches!(
            recording.phase,
            Some(
                capture_protocol::wire::RecordingPhase::Starting
                    | capture_protocol::wire::RecordingPhase::Recording
                    | capture_protocol::wire::RecordingPhase::Flushing
            )
        )
    {
        recording.phase = Some(capture_protocol::wire::RecordingPhase::Failed);
        recording.outcome = capture_protocol::wire::RecordingOutcome::AbortedIncomplete;
        recording.finalized = false;
        recording.error.get_or_insert_with(|| "capture cleanup ended before recording finalization, sync and close were acknowledged; retained data is incomplete or unconfirmed".into());
    }
}
