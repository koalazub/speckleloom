use super::*;
#[path = "native_cleanup_owner_mcap_tests.rs"]
mod mcap;
#[path = "../crates/native-recording/src/completion_marker.rs"]
mod recording_completion;
use crate::unix_lifecycle::signals::{self, Signal};
use std::{
    collections::VecDeque,
    fs::{self, File},
    io::{BufRead, BufReader},
    os::unix::process::ExitStatusExt,
    path::PathBuf,
    process::ExitStatus,
    sync::mpsc,
    thread,
};
use supervisor_core::{
    BrokerCodecError, BrokerCompletion, BrokerOwnerEffect, BrokerOwnerError, BrokerOwnerEvent,
    BrokerReplyError, BrokerWire, CleanupPhase, ControlReadPlan, PendingControl, ViewerToken,
};

const SHUTDOWN: [u8; 12] = [8, 0, 0, 0, 80, 67, 65, 80, 1, 0, 0, 0];
const EVENT_DEADLINE: Duration = Duration::from_secs(15);
const NO_SIGNALS: &[Signal] = &[];

fn fixture_command(role: &str) -> Command {
    let test_name = module_path!().split_once("::").unwrap().1;
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            &format!("{test_name}::fixture_process"),
            "--nocapture",
        ])
        .env("NATIVE_CLEANUP_FIXTURE_ROLE", role);
    command
}

fn inherit_descriptor(command: &mut Command, fd: RawFd, name: &str) {
    command.env(name, fd.to_string());
    crate::unix_lifecycle::prepare_child_command(command, NO_SIGNALS, Some(fd));
}

fn fixture_descriptor(name: &str) -> UnixStream {
    let fd = std::env::var(name).unwrap().parse::<RawFd>().unwrap();
    crate::unix_lifecycle::take_inherited_unix_stream(fd).unwrap()
}

fn stall() {
    let (sender, receiver) = mpsc::sync_channel::<()>(0);
    let _sender = sender;
    receiver.recv().unwrap();
}

struct StalledWriter(File);

impl Write for StalledWriter {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        stall();
        unreachable!()
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

#[test]
fn fixture_process() {
    let Ok(role) = std::env::var("NATIVE_CLEANUP_FIXTURE_ROLE") else {
        return;
    };
    match role.as_str() {
        "owner" => {
            let (ready_reader, ready_writer) = UnixStream::pair().unwrap();
            let mut worker = fixture_command("worker");
            inherit_descriptor(
                &mut worker,
                ready_reader.as_raw_fd(),
                "FIXTURE_VIEWER_READY",
            );
            let result = run(
                worker,
                |_| {
                    let mut viewer = fixture_command("viewer");
                    inherit_descriptor(
                        &mut viewer,
                        ready_writer.as_raw_fd(),
                        "FIXTURE_VIEWER_READY",
                    );
                    viewer
                },
                |packet| packet == SHUTDOWN,
            );
            std::process::exit(if result == ExitCode::SUCCESS {
                0
            } else if result == ExitCode::from(124) {
                124
            } else {
                1
            });
        }
        "viewer" => {
            let scenario = std::env::var("NATIVE_CLEANUP_FIXTURE_STAGE").unwrap();
            let _ignored = if !matches!(scenario.as_str(), "graceful" | "mcap-graceful") {
                Some(signals::ignore(Signal::Interrupt).unwrap())
            } else {
                None
            };
            let mut ready = fixture_descriptor("FIXTURE_VIEWER_READY");
            ready.write_all(&[1]).unwrap();
            stall();
        }
        "worker" => {
            require_owner().unwrap();
            let mut viewer = ViewerLease::start().unwrap();
            let mut ready = fixture_descriptor("FIXTURE_VIEWER_READY");
            let mut byte = [0];
            ready.read_exact(&mut byte).unwrap();
            assert_eq!(byte, [1]);
            let path = PathBuf::from(std::env::var_os("NATIVE_CLEANUP_FIXTURE_PATH").unwrap());
            let scenario = std::env::var("NATIVE_CLEANUP_FIXTURE_STAGE").unwrap();
            if scenario.starts_with("mcap-") {
                mcap::run_worker(&scenario, &path, viewer);
                std::process::exit(0);
            }
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .unwrap();
            recording_completion::begin_after_exclusive_create(&path).unwrap();
            file.write_all(b"admitted-primary-data\n").unwrap();
            file.sync_all().unwrap();
            let scenario = std::env::var("NATIVE_CLEANUP_FIXTURE_STAGE").unwrap();
            let _ignored = if scenario == "control" {
                Some(signals::ignore(Signal::Interrupt).unwrap())
            } else {
                None
            };
            diagnostic("fixture-ready; viewer acknowledged its signal disposition");
            if scenario == "control" {
                stall();
            }
            let mut command = [0; SHUTDOWN.len()];
            io::stdin().read_exact(&mut command).unwrap();
            assert_eq!(command, SHUTDOWN);
            begin_cleanup().unwrap();
            let scenario = std::env::var("NATIVE_CLEANUP_FIXTURE_STAGE").unwrap();
            diagnostic(&format!("fixture-cleanup-stage={scenario}"));
            match scenario.as_str() {
                "writer" => {
                    StalledWriter(file)
                        .write_all(b"uncommitted-tail\n")
                        .unwrap();
                }
                "sync" => {
                    file.write_all(b"pending-sync-tail\n").unwrap();
                    stall();
                    file.sync_all().unwrap();
                }
                "camera" | "rerun" => {
                    file.sync_all().unwrap();
                    drop(file);
                    recording_completion::finish_after_file_and_directory_sync(&path).unwrap();
                    diagnostic("fixture-recording-finalized-before-sdk-teardown");
                    stall();
                }
                "graceful" => {
                    file.sync_all().unwrap();
                    drop(file);
                    recording_completion::finish_after_file_and_directory_sync(&path).unwrap();
                    viewer.stop().unwrap();
                    diagnostic("fixture-finalization-receipt");
                }
                "rearm" => {
                    io::stdin().read_exact(&mut command).unwrap();
                    begin_cleanup().unwrap();
                    diagnostic("fixture-second-cleanup-request");
                    stall();
                }
                "escalate" => stall(),
                _ => panic!("unknown fixture scenario"),
            }
            std::process::exit(0);
        }
        _ => panic!("unknown owned fixture role"),
    }
}

struct Fixture {
    child: Child,
    path: PathBuf,
    lines: mpsc::Receiver<String>,
    reader: Option<thread::JoinHandle<()>>,
    reaped: bool,
    _directory: tempfile::TempDir,
}

impl Fixture {
    fn start(scenario: &str) -> Self {
        let directory = tempfile::Builder::new()
            .prefix("native-cleanup-fixture-")
            .tempdir()
            .unwrap();
        let extension = if scenario.starts_with("mcap-") {
            "mcap"
        } else {
            "bin"
        };
        let path = directory.path().join(format!("{scenario}.{extension}"));
        let mut command = fixture_command("owner");
        let mut child = command
            .env("NATIVE_CLEANUP_FIXTURE_STAGE", scenario)
            .env("NATIVE_CLEANUP_FIXTURE_PATH", &path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stderr = child.stderr.take().unwrap();
        let (sender, lines) = mpsc::channel();
        let reader = thread::spawn(move || {
            for line in BufReader::new(stderr).lines() {
                if sender.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            path,
            lines,
            reader: Some(reader),
            reaped: false,
            _directory: directory,
        }
    }

    fn await_line(&self, wanted: &str, deadline: Instant, log: &mut Vec<String>) {
        loop {
            let line = self
                .lines
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|error| panic!("waiting for {wanted}: {error}; log={log:?}"));
            let matched = line.contains(wanted);
            log.push(line);
            if matched {
                return;
            }
        }
    }

    fn finish(&mut self) -> ExitStatus {
        let status = self.child.wait().unwrap();
        self.reaped = true;
        self.reader.take().unwrap().join().unwrap();
        status
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if !self.reaped {
            if let Err(error) =
                crate::unix_lifecycle::signal_process(self.child.id(), Signal::User1)
            {
                eprintln!("cleanup fixture interrupt signal failed: {error}");
            }
            if let Err(error) = self.child.wait() {
                eprintln!("cleanup fixture child wait failed: {error}");
            }
        }
        if let Some(reader) = self.reader.take()
            && reader.join().is_err()
        {
            eprintln!("cleanup fixture stderr reader panicked");
        }
    }
}

fn exercise(scenario: &str) {
    let mut fixture = Fixture::start(scenario);
    let mut log = Vec::new();
    fixture.await_line("fixture-ready", Instant::now() + EVENT_DEADLINE, &mut log);
    let started = Instant::now();
    fixture
        .child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(&SHUTDOWN)
        .unwrap();
    fixture.await_line("fixture-cleanup-stage=", started + EVENT_DEADLINE, &mut log);
    if scenario == "rearm" {
        fixture.await_line("owned viewer reaped;", started + EVENT_DEADLINE, &mut log);
        fixture
            .child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(&SHUTDOWN)
            .unwrap();
        fixture.await_line(
            "fixture-second-cleanup-request",
            started + EVENT_DEADLINE,
            &mut log,
        );
    }
    if scenario == "escalate" {
        assert!(crate::unix_lifecycle::signal_process(fixture.child.id(), Signal::User1).is_ok());
    }
    fixture.await_line("owned children reaped;", started + EVENT_DEADLINE, &mut log);
    let status = fixture.finish();
    let elapsed = started.elapsed();
    let viewer_reaped = log
        .iter()
        .find(|line| line.contains("owned viewer reaped;"))
        .expect("owned viewer reaped diagnostic");
    if scenario == "graceful" {
        assert!(viewer_reaped.contains("forced=false"), "{viewer_reaped}");
    } else {
        assert!(viewer_reaped.contains("forced=true"), "{viewer_reaped}");
    }
    assert!(elapsed < EVENT_DEADLINE, "elapsed={elapsed:?}; log={log:?}");
    let marker = recording_completion::marker_path(&fixture.path);
    if scenario == "graceful" {
        assert!(status.success(), "{status}; log={log:?}");
        assert!(!marker.exists());
        assert!(!recording_completion::recovery_marker_path(&fixture.path).exists());
        assert!(
            log.iter()
                .any(|line| line.contains("fixture-finalization-receipt"))
        );
        assert!(!log.iter().any(|line| {
            line.contains("cleanup deadline exceeded;")
                || line.contains("watchdog requested cleanup escalation;")
        }));
    } else {
        assert_eq!(status.code(), Some(124), "log={log:?}");
        if scenario == "escalate" {
            assert!(
                log.iter()
                    .any(|line| line.contains("watchdog requested cleanup escalation;")),
                "log={log:?}"
            );
            assert!(
                !log.iter()
                    .any(|line| line.contains("cleanup deadline exceeded;")),
                "log={log:?}"
            );
        } else {
            assert!(
                elapsed >= CLEANUP_BUDGET,
                "deadline started before the shutdown event"
            );
            let viewer_reaped = log
                .iter()
                .position(|line| line.contains("owned viewer reaped;"))
                .unwrap();
            let capture_killed = log
                .iter()
                .position(|line| line.contains("cleanup deadline exceeded;"))
                .unwrap();
            assert!(
                viewer_reaped < capture_killed,
                "viewer must be reaped before capture escalation"
            );
        }
        assert!(
            !log.iter()
                .any(|line| line.contains("fixture-finalization-receipt"))
        );
        assert_eq!(
            marker.exists(),
            matches!(scenario, "writer" | "sync" | "rearm" | "escalate")
        );
    }
    let retained = fs::read(&fixture.path).unwrap();
    assert!(retained.starts_with(b"admitted-primary-data\n"));
    eprintln!(
        "scenario={scenario} elapsed_ms={} status={status} log={log:?}",
        elapsed.as_millis()
    );
    let directory = fixture._directory.path().to_path_buf();
    drop(fixture);
    assert!(!directory.exists());
}

#[test]
fn stalled_writer_and_viewer_are_reaped_with_incomplete_primary() {
    exercise("writer");
}

#[test]
fn stalled_sync_and_viewer_are_reaped_with_incomplete_primary() {
    exercise("sync");
}

#[test]
fn stalled_camera_teardown_keeps_existing_primary_receipt_truthful() {
    exercise("camera");
}

#[test]
fn idle_shutdown_is_event_driven_and_reaps_both_children() {
    exercise("graceful");
}

#[test]
fn repeated_shutdown_does_not_extend_the_aggregate_deadline() {
    exercise("rearm");
}

#[test]
fn watchdog_requests_escalation_without_killing_the_reaping_owner() {
    exercise("escalate");
}

#[test]
fn stalled_control_delivery_starts_cleanup_without_the_ui_watchdog() {
    let mut fixture = Fixture::start("control");
    let mut log = Vec::new();
    fixture.await_line("fixture-ready", Instant::now() + EVENT_DEADLINE, &mut log);
    let mut command = vec![0; 1024 * 1024];
    let payload_bytes = (command.len() - 4) as u32;
    command[..4].copy_from_slice(&payload_bytes.to_le_bytes());
    let started = Instant::now();
    fixture
        .child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(&command)
        .unwrap();
    fixture.await_line(
        "capture control delivery stalled",
        started + EVENT_DEADLINE,
        &mut log,
    );
    fixture.await_line("owned children reaped;", started + EVENT_DEADLINE, &mut log);
    assert_eq!(fixture.finish().code(), Some(124));
    assert!(recording_completion::marker_path(&fixture.path).exists());
    assert!(
        fs::read(&fixture.path)
            .unwrap()
            .starts_with(b"admitted-primary-data\n")
    );
    eprintln!(
        "scenario=control elapsed_ms={} log={log:?}",
        started.elapsed().as_millis()
    );
    let directory = fixture._directory.path().to_path_buf();
    drop(fixture);
    assert!(!directory.exists());
}

#[test]
fn cleanup_deadline_starts_once_and_failure_preserves_it() {
    let mut phase = CleanupPhase::Running;
    assert_eq!(phase.started_at(), None);
    assert!(!phase.failed());
    phase.stop(0);
    assert_eq!(phase.started_at(), Some(0));
    phase.stop(1_000_000_000);
    assert_eq!(phase.started_at(), Some(0));
    phase.fail();
    assert!(phase.failed());
    assert_eq!(phase.started_at(), Some(0));
    phase.stop(2_000_000_000);
    assert!(phase.failed());
    assert_eq!(phase.started_at(), Some(0));
}

#[test]
fn forced_cleanup_without_shutdown_keeps_its_failure_when_a_stop_arrives() {
    let mut phase = CleanupPhase::Running;
    phase.fail();
    assert!(phase.failed());
    assert_eq!(phase.started_at(), None);
    phase.stop(0);
    assert!(phase.failed());
    assert_eq!(phase.started_at(), Some(0));
}

#[test]
fn broker_request_and_reply_codecs_round_trip_exhaustively() {
    let status_token = ViewerToken::new(42).unwrap();
    let stop_token = ViewerToken::new(99).unwrap();
    for request in [
        BrokerRequest::BeginCleanup,
        BrokerRequest::StartViewer,
        BrokerRequest::ViewerStatus {
            token: status_token,
        },
        BrokerRequest::StopViewer { token: stop_token },
    ] {
        let frame = request.encode();
        assert_eq!(BrokerRequest::decode(&frame), Ok(request));
    }
    let mut unknown = BrokerRequest::BeginCleanup.encode();
    unknown[..8].copy_from_slice(&17_u64.to_le_bytes());
    assert_eq!(
        BrokerRequest::decode(&unknown),
        Err(BrokerCodecError::UnknownOperation(17))
    );
    for reply in [BeginCleanupReply::Accepted, BeginCleanupReply::Rejected] {
        assert_eq!(BeginCleanupReply::decode(&reply.encode()), reply);
    }
    let started = StartViewerReply::Started {
        token: ViewerToken::new(7).unwrap(),
        port: 4242,
    };
    assert_eq!(StartViewerReply::decode(&started.encode()), Ok(started));
    assert_eq!(
        StartViewerReply::decode(&StartViewerReply::Rejected.encode()),
        Ok(StartViewerReply::Rejected)
    );
    let invalid_port = BrokerWire::accepted(5, u64::from(u16::MAX) + 1).encode();
    assert!(matches!(
        StartViewerReply::decode(&invalid_port),
        Err(BrokerReplyError::InvalidPort { .. })
    ));
    for reply in [
        ViewerStatusReply::Running,
        ViewerStatusReply::Exited,
        ViewerStatusReply::Rejected,
    ] {
        assert_eq!(ViewerStatusReply::decode(&reply.encode()), reply);
    }
    for reply in [StopViewerReply::Stopped, StopViewerReply::Rejected] {
        assert_eq!(StopViewerReply::decode(&reply.encode()), reply);
    }
}

#[test]
fn pending_control_owns_its_bytes_offset_and_deadline_together() {
    let mut pending = PendingControl::new(b"packet".to_vec(), 100, 25);
    assert_eq!(pending.deadline_ns(), 125);
    assert_eq!(pending.remaining(), b"packet");
    assert!(!pending.advance(3));
    assert_eq!(pending.remaining(), b"ket");
    assert!(pending.advance(3));
    assert!(pending.remaining().is_empty());
}

enum WriteStep {
    Accept,
    Partial(usize),
    WouldBlock,
    Error(io::ErrorKind),
    Zero,
}

struct ScriptedWriter {
    steps: VecDeque<WriteStep>,
    written: Vec<u8>,
}

impl ScriptedWriter {
    fn new(steps: impl IntoIterator<Item = WriteStep>) -> Self {
        Self {
            steps: steps.into_iter().collect(),
            written: Vec::new(),
        }
    }
}

impl Write for ScriptedWriter {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        match self.steps.pop_front() {
            Some(WriteStep::WouldBlock) => Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "scripted would block",
            )),
            Some(WriteStep::Error(kind)) => {
                Err(io::Error::new(kind, "scripted diagnostic failure"))
            }
            Some(WriteStep::Zero) => Ok(0),
            Some(WriteStep::Partial(count)) => {
                let count = count.min(buffer.len());
                self.written.extend(buffer.iter().copied().take(count));
                Ok(count)
            }
            Some(WriteStep::Accept) | None => {
                self.written.extend_from_slice(buffer);
                Ok(buffer.len())
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct AlwaysWouldBlock;

impl Write for AlwaysWouldBlock {
    fn write(&mut self, _buffer: &[u8]) -> io::Result<usize> {
        Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "scripted would block",
        ))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn diagnostic_sink_retries_partial_and_would_block_writes_without_loss()
-> Result<(), Box<dyn std::error::Error>> {
    let mut sink = DiagnosticSink::new(ScriptedWriter::new([
        WriteStep::WouldBlock,
        WriteStep::Partial(5),
        WriteStep::WouldBlock,
        WriteStep::Accept,
    ]));
    assert_eq!(sink.emit("retry diagnostic")?, DiagnosticFlush::Pending);
    assert!(!sink.pending.is_empty());
    assert_eq!(sink.flush()?, DiagnosticFlush::Pending);
    assert_eq!(sink.flush()?, DiagnosticFlush::Complete);
    assert!(sink.pending.is_empty());
    assert_eq!(
        std::str::from_utf8(&sink.writer.written)?,
        "native_cleanup: retry diagnostic\n"
    );
    Ok(())
}

#[test]
fn diagnostic_sink_latches_bounded_overflow_and_permanent_write_errors()
-> Result<(), Box<dyn std::error::Error>> {
    let mut overflowing = DiagnosticSink::new(AlwaysWouldBlock);
    let message = "z".repeat(128);
    let mut overflow = None;
    for _ in 0..(DIAGNOSTIC_PENDING_BYTES / 100 + 4) {
        match overflowing.emit(&message) {
            Ok(DiagnosticFlush::Pending) => {}
            Ok(DiagnosticFlush::Complete) => {
                return Err(io::Error::other("unexpected complete diagnostic").into());
            }
            Err(error) => {
                overflow = Some(error);
                break;
            }
        }
    }
    let overflow = overflow.ok_or_else(|| io::Error::other("expected overflow"))?;
    assert!(matches!(
        overflow,
        DiagnosticError::Overflow { capacity, .. } if capacity == DIAGNOSTIC_PENDING_BYTES
    ));
    let latched = overflowing
        .emit("after overflow")
        .err()
        .ok_or_else(|| io::Error::other("expected latched overflow"))?;
    assert!(matches!(latched, DiagnosticError::Overflow { .. }));

    let mut failing = DiagnosticSink::new(ScriptedWriter::new([WriteStep::Error(
        io::ErrorKind::BrokenPipe,
    )]));
    let failure = failing
        .emit("broken pipe")
        .err()
        .ok_or_else(|| io::Error::other("expected write error"))?;
    assert!(matches!(
        &failure,
        DiagnosticError::Write { source } if source.kind() == io::ErrorKind::BrokenPipe
    ));
    assert!(std::error::Error::source(&failure).is_some());
    let repeated = failing
        .emit("after write error")
        .err()
        .ok_or_else(|| io::Error::other("expected latched write error"))?;
    assert!(matches!(repeated, DiagnosticError::Write { .. }));

    let mut zero = DiagnosticSink::new(ScriptedWriter::new([WriteStep::Zero]));
    let zero_failure = zero
        .emit("zero write")
        .err()
        .ok_or_else(|| io::Error::other("expected zero write error"))?;
    assert!(matches!(zero_failure, DiagnosticError::WriteZero));

    let mut stalled = DiagnosticSink::new(AlwaysWouldBlock);
    assert_eq!(
        stalled.emit("stalled diagnostic")?,
        DiagnosticFlush::Pending
    );
    let stalled_failure = stalled
        .flush_until(Instant::now(), |_remaining| Ok(()))
        .err()
        .ok_or_else(|| io::Error::other("expected stalled flush"))?;
    assert!(matches!(stalled_failure, DiagnosticError::Stalled { pending } if pending > 0));
    Ok(())
}

#[test]
fn unknown_exit_status_is_explicit_instead_of_fabricated_signal_zero()
-> Result<(), Box<dyn std::error::Error>> {
    let raw = 0x7f;
    let status = ExitStatus::from_raw(raw);
    assert_eq!(status.code(), None);
    assert_eq!(status.signal(), None);
    assert_eq!(
        process_exit(status),
        ProcessExitObservation::Unknown { raw }
    );
    let failure = process_exit(status)
        .into_core()
        .err()
        .ok_or_else(|| io::Error::other("expected unknown exit error"))?;
    assert!(matches!(
        failure,
        OwnerError::UnknownProcessExit { raw: observed } if observed == raw
    ));
    assert_eq!(
        process_exit(ExitStatus::from_raw(0)),
        ProcessExitObservation::Code(0)
    );
    Ok(())
}

struct FakeTermination {
    kill: Option<Result<SignalDelivery, OwnerError>>,
    wait: Option<io::Result<ExitStatus>>,
}

impl TerminationOps for FakeTermination {
    fn kill(&mut self) -> Result<SignalDelivery, OwnerError> {
        match self.kill.take() {
            Some(result) => result,
            None => Err(OwnerError::ViewerSpawnRequiresContext),
        }
    }

    fn wait(&mut self) -> io::Result<ExitStatus> {
        self.wait
            .take()
            .ok_or_else(|| io::Error::other("missing scripted wait"))?
    }
}

#[test]
fn cleanup_wait_failure_preserves_unreaped_state_latches_error_and_retries()
-> Result<(), Box<dyn std::error::Error>> {
    let mut state = ReapState::new();
    let mut first = FakeTermination {
        kill: Some(Ok(SignalDelivery::Sent)),
        wait: Some(Err(io::Error::other("scripted wait failure"))),
    };
    let failure = state
        .terminate(ProcessRole::Worker, 42, &mut first)
        .err()
        .ok_or_else(|| io::Error::other("expected wait failure"))?;
    assert!(matches!(
        &failure,
        OwnerError::Process {
            operation: ProcessOperation::Wait {
                role: ProcessRole::Worker,
                pid: 42,
            },
            source,
        } if source.kind() == io::ErrorKind::Other
    ));
    assert!(std::error::Error::source(&failure).is_some());
    assert!(!state.reaped());
    assert!(matches!(
        state.latched_error(),
        Some(OwnerError::Process {
            operation: ProcessOperation::Wait { .. },
            ..
        })
    ));
    let mut retry = FakeTermination {
        kill: Some(Ok(SignalDelivery::Sent)),
        wait: Some(Ok(ExitStatus::from_raw(0))),
    };
    state.terminate(ProcessRole::Worker, 42, &mut retry)?;
    assert!(state.reaped());
    assert!(state.latched_error().is_some());
    Ok(())
}

#[test]
fn cleanup_kill_failure_latches_error_while_wait_preserves_actual_reap_state()
-> Result<(), Box<dyn std::error::Error>> {
    let mut state = ReapState::new();
    let kill_failure = OwnerError::process(
        ProcessOperation::Kill {
            role: ProcessRole::Worker,
            pid: 77,
            signal: Signal::Kill,
        },
        io::Error::from_raw_os_error(libc::EPERM),
    );
    let mut operations = FakeTermination {
        kill: Some(Err(kill_failure)),
        wait: Some(Ok(ExitStatus::from_raw(0))),
    };
    let failure = state
        .terminate(ProcessRole::Worker, 77, &mut operations)
        .err()
        .ok_or_else(|| io::Error::other("expected kill failure"))?;
    assert!(matches!(
        &failure,
        OwnerError::Process {
            operation: ProcessOperation::Kill {
                role: ProcessRole::Worker,
                pid: 77,
                signal: Signal::Kill,
            },
            source,
        } if source.raw_os_error() == Some(libc::EPERM)
    ));
    assert!(state.reaped());
    assert!(state.latched_error().is_some());
    Ok(())
}

struct FailingCore {
    error: BrokerOwnerError,
}

impl CleanupCore for FailingCore {
    fn stdin_closed(&self) -> bool {
        false
    }

    fn worker_is_exited(&self) -> bool {
        false
    }

    fn viewer_is_exited(&self) -> bool {
        true
    }

    fn apply<F: Fn(&[u8]) -> bool>(
        &mut self,
        _event: BrokerOwnerEvent<'_>,
        _now_ns: u64,
        _is_shutdown: F,
    ) -> Result<Vec<BrokerOwnerEffect>, BrokerOwnerError> {
        Err(self.error.clone())
    }

    fn viewer_request_requires_probe(&self, _request: BrokerRequest) -> bool {
        false
    }

    fn control_read_plan(&self) -> Result<Option<ControlReadPlan>, BrokerOwnerError> {
        Ok(None)
    }

    fn pending_control_remaining(&self) -> Option<&[u8]> {
        None
    }

    fn has_pending_control(&self) -> bool {
        false
    }

    fn next_deadline_ns(&self) -> Option<u64> {
        None
    }

    fn completion(&self) -> Option<BrokerCompletion> {
        None
    }
}

fn never_shutdown(_packet: &[u8]) -> bool {
    false
}

fn test_owner<C: CleanupCore>(core: C) -> Result<Owner<C>, Box<dyn std::error::Error>> {
    let queue = Queue::new()?;
    let (broker, _peer) = UnixStream::pair()?;
    let mut command = Command::new("/bin/sh");
    command.arg("-c").arg("exit 0");
    let (worker, _observed_exit) = OwnedProcess::spawn(&mut command, &queue, ProcessRole::Worker)?;
    Ok(Owner {
        queue,
        broker,
        broker_frame: BrokerFrameReader::new(),
        core,
        worker,
        viewer: None,
        worker_input: None,
        origin: Instant::now(),
        is_shutdown: never_shutdown,
    })
}

#[test]
fn abandon_on_error_propagates_core_apply_failure() -> Result<(), Box<dyn std::error::Error>> {
    let mut owner = test_owner(FailingCore {
        error: BrokerOwnerError::InvalidViewerToken,
    })?;
    let failure = owner
        .abandon_on_error()
        .err()
        .ok_or_else(|| io::Error::other("expected core apply failure"))?;
    assert!(matches!(
        &failure,
        OwnerError::Broker { operation: BrokerOperation::Apply, source }
            if matches!(source.as_ref(), BrokerOwnerError::InvalidViewerToken)
    ));
    assert!(std::error::Error::source(&failure).is_some());
    Ok(())
}

#[test]
fn initial_worker_exit_propagates_core_apply_failure() -> Result<(), Box<dyn std::error::Error>> {
    let mut owner = test_owner(FailingCore {
        error: BrokerOwnerError::InvalidViewerToken,
    })?;
    let failure = owner
        .observe_initial_worker_exit(Some(ExitStatus::from_raw(0)))
        .err()
        .ok_or_else(|| io::Error::other("expected core apply failure"))?;
    assert!(matches!(
        &failure,
        OwnerError::Broker { operation: BrokerOperation::Apply, source }
            if matches!(source.as_ref(), BrokerOwnerError::InvalidViewerToken)
    ));
    assert!(std::error::Error::source(&failure).is_some());
    owner.observe_initial_worker_exit(None)?;
    Ok(())
}

fn started_lease(token: u64, port: u16) -> Result<ViewerLeaseCore, Box<dyn std::error::Error>> {
    let token =
        ViewerToken::new(token).ok_or_else(|| io::Error::other("viewer token must be nonzero"))?;
    let core = ViewerLeaseCore::from_reply(StartViewerReply::Started { token, port })?;
    Ok(core)
}

#[test]
fn stale_viewer_token_rejection_preserves_typed_lease_source()
-> Result<(), Box<dyn std::error::Error>> {
    let core = started_lease(7, 4242)?;
    let error = match viewer_presence_reply(&core, ViewerStatusReply::Rejected) {
        ViewerPresence::Unknown(error) => error,
        ViewerPresence::Running | ViewerPresence::Exited => {
            return Err(io::Error::other("stale token must report unknown presence").into());
        }
    };
    assert!(matches!(
        &error,
        CleanupClientError::ViewerLease { source }
            if matches!(source.as_ref(), ViewerLeaseError::Rejected)
    ));
    let source = std::error::Error::source(&error)
        .ok_or_else(|| io::Error::other("missing lease source"))?;
    assert!(source.to_string().contains("rejected"));
    assert!(error.to_string().contains("viewer lease"));
    assert_eq!(
        viewer_presence_reply(&core, ViewerStatusReply::Running),
        ViewerPresence::Running
    );
    assert_eq!(
        viewer_presence_reply(&core, ViewerStatusReply::Exited),
        ViewerPresence::Exited
    );
    Ok(())
}

#[test]
fn rejected_stop_reply_remains_typed_and_retryable() -> Result<(), Box<dyn std::error::Error>> {
    let mut core = started_lease(9, 4300)?;
    let failure = apply_stop_reply(&mut core, StopViewerReply::Rejected)
        .err()
        .ok_or_else(|| io::Error::other("expected stop rejection"))?;
    assert!(matches!(
        &failure,
        CleanupClientError::ViewerLease { source }
            if matches!(source.as_ref(), ViewerLeaseError::Rejected)
    ));
    assert!(std::error::Error::source(&failure).is_some());
    let token = ViewerToken::new(9).ok_or_else(|| io::Error::other("invalid token"))?;
    assert_eq!(
        core.stop_request(),
        Some(BrokerRequest::StopViewer { token })
    );
    apply_stop_reply(&mut core, StopViewerReply::Stopped)?;
    assert_eq!(core.stop_request(), None);
    assert_eq!(
        core.presence_request(),
        Err(ViewerLeaseError::AlreadyStopped)
    );
    let stopped = CleanupClientError::from(ViewerLeaseError::AlreadyStopped);
    assert!(matches!(
        &stopped,
        CleanupClientError::ViewerLease { source }
            if matches!(source.as_ref(), ViewerLeaseError::AlreadyStopped)
    ));
    Ok(())
}

#[test]
fn cleanup_error_and_presence_types_are_send_sync_static() {
    fn assert_send_sync_static<T: Send + Sync + 'static>() {}
    assert_send_sync_static::<CleanupClientError>();
    assert_send_sync_static::<ViewerPresence>();
    assert_send_sync_static::<DiagnosticError>();
    assert_send_sync_static::<OwnerError>();
}
