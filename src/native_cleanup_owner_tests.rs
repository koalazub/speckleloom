use super::*;
use crate::unix_lifecycle::CloseOnExec;
#[path = "native_cleanup_owner_mcap_tests.rs"]
mod mcap;
#[path = "../crates/native-recording/src/completion_marker.rs"]
mod recording_completion;
use std::{
    fs::{self, File},
    io::{BufRead, BufReader},
    os::fd::FromRawFd,
    path::PathBuf,
    sync::mpsc,
    thread,
};

const SHUTDOWN: [u8; 12] = [8, 0, 0, 0, 80, 67, 65, 80, 1, 0, 0, 0];
const EVENT_DEADLINE: Duration = Duration::from_secs(15);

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
    unsafe {
        command.pre_exec(move || set_cloexec(fd, CloseOnExec::Disabled));
    }
}

fn fixture_descriptor(name: &str) -> UnixStream {
    let fd = std::env::var(name).unwrap().parse::<RawFd>().unwrap();
    set_cloexec(fd, CloseOnExec::Enabled).unwrap();
    unsafe { UnixStream::from_raw_fd(fd) }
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
            if !matches!(scenario.as_str(), "graceful" | "mcap-graceful") {
                unsafe { libc::signal(libc::SIGINT, libc::SIG_IGN) };
            }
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
            if scenario == "control" {
                unsafe { libc::signal(libc::SIGINT, libc::SIG_IGN) };
            }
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
            unsafe { libc::kill(self.child.id() as i32, libc::SIGUSR1) };
            let _ = self.child.wait();
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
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
        assert_eq!(
            unsafe { libc::kill(fixture.child.id() as i32, libc::SIGUSR1) },
            0
        );
    }
    fixture.await_line("owned children reaped;", started + EVENT_DEADLINE, &mut log);
    let status = fixture.finish();
    let elapsed = started.elapsed();
    assert!(elapsed < EVENT_DEADLINE, "elapsed={elapsed:?}; log={log:?}");
    let marker = recording_completion::marker_path(&fixture.path);
    if scenario == "graceful" {
        assert!(status.success(), "{status}; log={log:?}");
        assert!(!marker.exists());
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
    let start = Instant::now();
    let mut phase = CleanupPhase::Running;
    assert_eq!(phase.started_at(), None);
    assert!(!phase.failed());
    phase.stop(start);
    assert_eq!(phase.started_at(), Some(start));
    phase.stop(start + Duration::from_secs(1));
    assert_eq!(phase.started_at(), Some(start));
    phase.fail();
    assert!(phase.failed());
    assert_eq!(phase.started_at(), Some(start));
    phase.stop(start + Duration::from_secs(2));
    assert!(phase.failed());
    assert_eq!(phase.started_at(), Some(start));
}

#[test]
fn forced_cleanup_without_shutdown_keeps_its_failure_when_a_stop_arrives() {
    let start = Instant::now();
    let mut phase = CleanupPhase::Running;
    phase.fail();
    assert!(phase.failed());
    assert_eq!(phase.started_at(), None);
    phase.stop(start);
    assert!(phase.failed());
    assert_eq!(phase.started_at(), Some(start));
}

#[test]
fn process_state_escalates_from_running_to_killed_to_forced_exit() {
    let mut state = ProcessState::Running;
    assert!(state.alive());
    assert!(!state.killed());
    assert_eq!(state.deadline(), None);
    assert!(state.exit_status().is_none());
    state = ProcessState::Signalled {
        deadline: Some(Instant::now()),
    };
    assert!(state.alive());
    assert!(state.deadline().is_some());
    state = ProcessState::Killed;
    assert!(!state.alive());
    assert!(state.killed());
    assert_eq!(state.deadline(), None);
    let status = Command::new("/usr/bin/true").status().unwrap();
    state = ProcessState::Exited {
        status,
        forced: true,
    };
    assert!(!state.alive());
    assert!(state.exited());
    assert!(state.killed());
    assert_eq!(state.deadline(), None);
    assert!(state.exit_status().is_some());
    state = ProcessState::Exited {
        status,
        forced: false,
    };
    assert!(state.exited());
    assert!(!state.killed());
}

#[test]
fn broker_request_and_reply_codecs_round_trip_exhaustively() {
    for request in [
        BrokerRequest::BeginCleanup,
        BrokerRequest::StartViewer,
        BrokerRequest::ViewerStatus { token: 42 },
        BrokerRequest::StopViewer { token: 99 },
    ] {
        let frame = request.encode();
        assert_eq!(BrokerRequest::decode(&frame), Ok(request));
    }
    let unknown = encode_frame(17, 3);
    assert_eq!(
        BrokerRequest::decode(&unknown),
        Err(BrokerCodecError::UnknownOperation(17))
    );
    for reply in [
        BrokerReply::Accepted {
            first: 7,
            second: 8,
        },
        BrokerReply::Rejected,
    ] {
        let frame = reply.encode();
        assert_eq!(BrokerReply::decode(&frame), reply);
    }
}

#[test]
fn pending_control_owns_its_bytes_offset_and_deadline_together() {
    let mut pending = PendingControl {
        bytes: b"packet".to_vec(),
        offset: 0,
        deadline: Instant::now(),
    };
    assert_eq!(pending.remaining(), b"packet");
    assert!(!pending.advance(3));
    assert_eq!(pending.remaining(), b"ket");
    assert!(pending.advance(3));
    assert!(pending.remaining().is_empty());
}
