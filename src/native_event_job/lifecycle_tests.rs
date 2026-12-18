use super::{
    JobDescriptor, NativeEventJobKind, NativeEventJobManager, NativeEventJobSnapshot,
    NativeEventJobStatus, NativeEventJobSubscription, accept_output_line,
    lifecycle::{OutputLine, OutputStream, Timeouts},
};
use std::{
    fs::{self, File},
    future::Future,
    os::fd::FromRawFd,
    path::PathBuf,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll, Wake, Waker},
    thread,
    time::{Duration, Instant},
};

fn fixture_program() -> PathBuf {
    let root = std::env::var_os("PROPHESEE_SOURCE_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    root.join("target").join("debug").join("supervisor_fixture")
}

struct Fixture {
    directory: tempfile::TempDir,
    cli: PathBuf,
    source: PathBuf,
}

impl Fixture {
    fn new(mode: &str) -> Self {
        let directory = tempfile::Builder::new()
            .prefix("native-event-job-lifecycle-")
            .tempdir()
            .expect("create lifecycle fixture directory");
        let cli = directory.path().join(format!("supervisor-fixture-{mode}"));
        std::os::unix::fs::symlink(fixture_program(), &cli)
            .expect("link lifecycle fixture executable");
        let source = directory.path().join("immutable-source.mcap");
        fs::write(&source, b"immutable lifecycle source").expect("write source fixture");
        Self {
            directory,
            cli,
            source,
        }
    }

    fn start(&self, manager: &NativeEventJobManager) -> JobDescriptor {
        manager
            .start(
                self.cli.clone(),
                NativeEventJobKind::ExportArrays,
                self.source.clone(),
                Some(self.directory.path().join("output")),
            )
            .expect("start lifecycle fixture")
    }
}

struct ThreadWake(thread::Thread);

impl Wake for ThreadWake {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.unpark();
    }
}

fn wait_for(
    manager: &NativeEventJobManager,
    subscription: &mut NativeEventJobSubscription,
    timeout: Duration,
    predicate: impl Fn(&NativeEventJobSnapshot) -> bool,
) -> Result<NativeEventJobSnapshot, String> {
    let deadline = Instant::now() + timeout;
    let waker = Waker::from(Arc::new(ThreadWake(thread::current())));
    let mut context = Context::from_waker(&waker);
    loop {
        let snapshot = manager.snapshot();
        if predicate(&snapshot) {
            return Ok(snapshot);
        }
        if Instant::now() >= deadline {
            return Err(format!("job notification deadline exceeded: {snapshot:?}"));
        }
        let mut changed = Box::pin(subscription.changed());
        loop {
            match Pin::as_mut(&mut changed).poll(&mut context) {
                Poll::Ready(true) => break,
                Poll::Ready(false) => return Err("job signal closed before expected state".into()),
                Poll::Pending => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(format!("job notification deadline exceeded: {snapshot:?}"));
                    }
                    thread::park_timeout(remaining);
                }
            }
        }
    }
}

struct JobCleanup(NativeEventJobManager);

impl Drop for JobCleanup {
    fn drop(&mut self) {
        let mut subscription = self.0.subscribe();
        if let Err(error) = self.0.cancel() {
            eprintln!("native event job cleanup cancellation failed: {error}");
        }
        if let Err(error) = wait_for(
            &self.0,
            &mut subscription,
            Duration::from_secs(4),
            |snapshot| !snapshot.status.is_active(),
        ) {
            eprintln!("native event job cleanup wait failed: {error}");
        }
    }
}

fn short_deadline_manager() -> NativeEventJobManager {
    NativeEventJobManager::with_timeouts(
        None,
        Timeouts {
            interrupt_grace: Duration::from_millis(120),
            pipe_drain_grace: Duration::from_millis(120),
        },
    )
}

fn reported_pid(snapshot: &NativeEventJobSnapshot, prefix: &str) -> libc::pid_t {
    snapshot
        .diagnostics
        .lines()
        .find_map(|line| line.strip_prefix(prefix))
        .expect("fixture published its owned process identity")
        .parse()
        .expect("fixture process identity is numeric")
}

fn assert_reaped(pid: libc::pid_t) {
    let mut status = 0;
    assert_eq!(
        unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) },
        -1
    );
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ECHILD)
    );
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
}

#[test]
fn suspended_admission_preserves_snapshot_and_allows_explicit_resume() {
    let fixture = Fixture::new("complete");
    let manager = short_deadline_manager();
    let _cleanup = JobCleanup(manager.clone());
    let initial = manager.snapshot();
    assert!(manager.can_start());
    manager.set_admission_suspended(true);
    assert!(!manager.can_start());
    let error = manager
        .clone()
        .start(
            fixture.cli.clone(),
            NativeEventJobKind::ExportArrays,
            fixture.source.clone(),
            Some(fixture.directory.path().join("output")),
        )
        .unwrap_err();
    assert!(error.contains("closing"));
    assert_eq!(manager.snapshot(), initial);
    assert!(!fixture.directory.path().join("output").exists());
    manager.set_admission_suspended(false);
    assert!(manager.can_start());
    let mut subscription = manager.subscribe();
    fixture.start(&manager);
    let terminal = wait_for(
        &manager,
        &mut subscription,
        Duration::from_secs(4),
        |snapshot| !snapshot.status.is_active(),
    )
    .expect("native event job lifecycle test operation");
    assert!(matches!(
        terminal.status,
        NativeEventJobStatus::Completed { .. }
    ));
    assert_reaped(reported_pid(&terminal, "COMPLETED_PID="));
    assert_eq!(
        fs::read(&fixture.source).expect("native event job lifecycle test operation"),
        b"immutable lifecycle source"
    );
}

#[test]
fn running_cli_ignoring_sigint_is_killed_and_reaped_before_terminal_notification() {
    let fixture = Fixture::new("stall");
    let manager = short_deadline_manager();
    let _cleanup = JobCleanup(manager.clone());
    let mut subscription = manager.subscribe();
    let id = fixture.start(&manager);
    let ready = wait_for(
        &manager,
        &mut subscription,
        Duration::from_secs(4),
        |snapshot| {
            matches!(snapshot.status, NativeEventJobStatus::Running { .. })
                && snapshot.diagnostics.contains("READY_PID=")
        },
    )
    .expect("actual running child installed SIGINT ignore handler");
    let pid = reported_pid(&ready, "READY_PID=");
    assert_eq!(unsafe { libc::kill(pid, 0) }, 0);
    let requested_at = Instant::now();
    assert!(
        manager
            .clone()
            .cancel()
            .expect("request worker-owned cancellation")
    );
    let terminal = wait_for(
        &manager,
        &mut subscription,
        Duration::from_secs(3),
        |snapshot| !snapshot.status.is_active(),
    )
    .expect("ignored interrupt escalated within deadline");
    assert_eq!(terminal.id, Some(id));
    assert!(matches!(
        terminal.status,
        NativeEventJobStatus::Cancelled { .. }
    ));
    assert!(requested_at.elapsed() >= Duration::from_millis(120));
    assert!(requested_at.elapsed() < Duration::from_secs(3));
    assert!(terminal.diagnostics.contains("SIGKILL"));
    assert_reaped(pid);
    assert!(!manager.cancel().expect("terminal cancellation is inert"));
    assert!(
        manager
            .inner
            .state
            .lock()
            .expect("native event job lifecycle test operation")
            .cancellation
            .is_none()
    );
    assert_eq!(
        fs::read(&fixture.source).expect("native event job lifecycle test operation"),
        b"immutable lifecycle source"
    );
}

#[test]
fn cancellation_deadline_is_serviced_while_both_pipes_continuously_emit_unterminated_lines() {
    let fixture = Fixture::new("flood");
    let manager = short_deadline_manager();
    let _cleanup = JobCleanup(manager.clone());
    let mut subscription = manager.subscribe();
    fixture.start(&manager);
    let ready = wait_for(
        &manager,
        &mut subscription,
        Duration::from_secs(30),
        |snapshot| {
            snapshot.diagnostics.contains("READY_PID=")
                && matches!(snapshot.status, NativeEventJobStatus::Running { .. })
        },
    )
    .expect("continuous-output fixture is actually running");
    let pid = reported_pid(&ready, "READY_PID=");
    let started_at = Instant::now();
    assert!(
        manager
            .cancel()
            .expect("native event job lifecycle test operation")
    );
    let terminal = wait_for(
        &manager,
        &mut subscription,
        Duration::from_secs(3),
        |snapshot| !snapshot.status.is_active(),
    )
    .expect("continuous pipe readiness did not starve the cancel deadline");
    assert!(matches!(
        terminal.status,
        NativeEventJobStatus::Cancelled { .. }
    ));
    assert!(terminal.diagnostics.len() <= super::MAX_DIAGNOSTIC_BYTES);
    assert!(started_at.elapsed() < Duration::from_secs(3));
    assert_reaped(pid);
}

struct InheritedPipeCleanup {
    pid: libc::pid_t,
    queue: File,
    exited: bool,
}

impl InheritedPipeCleanup {
    fn new(pid: libc::pid_t) -> Self {
        let descriptor = unsafe { libc::kqueue() };
        assert!(descriptor >= 0);
        let queue = unsafe { File::from_raw_fd(descriptor) };
        let change = libc::kevent {
            ident: pid as libc::uintptr_t,
            filter: libc::EVFILT_PROC,
            flags: libc::EV_ADD | libc::EV_ENABLE | libc::EV_ONESHOT,
            fflags: libc::NOTE_EXIT,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        assert_eq!(
            unsafe {
                libc::kevent(
                    descriptor,
                    &change,
                    1,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null(),
                )
            },
            0
        );
        Self {
            pid,
            queue,
            exited: false,
        }
    }

    fn finish(&mut self) -> bool {
        use std::os::fd::AsRawFd;

        if self.exited {
            return true;
        }
        unsafe { libc::kill(self.pid, libc::SIGKILL) };
        let timeout = libc::timespec {
            tv_sec: 3,
            tv_nsec: 0,
        };
        let mut event = std::mem::MaybeUninit::<libc::kevent>::uninit();
        let count = unsafe {
            libc::kevent(
                self.queue.as_raw_fd(),
                std::ptr::null(),
                0,
                event.as_mut_ptr(),
                1,
                &timeout,
            )
        };
        self.exited = count == 1;
        self.exited
    }
}

impl Drop for InheritedPipeCleanup {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

#[test]
fn inherited_pipes_are_interrupted_after_reap_without_killing_the_independent_holder() {
    let fixture = Fixture::new("fork-holder");
    let manager = short_deadline_manager();
    let _cleanup = JobCleanup(manager.clone());
    let mut subscription = manager.subscribe();
    let started_at = Instant::now();
    fixture.start(&manager);
    let announced = wait_for(
        &manager,
        &mut subscription,
        Duration::from_secs(4),
        |snapshot| {
            snapshot.diagnostics.contains("HOLDER_PID=")
                && snapshot.diagnostics.contains("CLI_PID=")
        },
    )
    .expect("inherited pipe holder published identity");
    let holder_pid = reported_pid(&announced, "HOLDER_PID=");
    let mut holder_cleanup = InheritedPipeCleanup::new(holder_pid);
    let cli_pid = reported_pid(&announced, "CLI_PID=");
    let terminal = wait_for(
        &manager,
        &mut subscription,
        Duration::from_secs(3),
        |snapshot| !snapshot.status.is_active(),
    )
    .expect("inherited pipe deadline closed both drains");
    assert!(matches!(
        terminal.status,
        NativeEventJobStatus::Failed { .. }
    ));
    assert!(terminal.diagnostics.contains("stdout stayed open"));
    assert!(terminal.diagnostics.contains("stderr stayed open"));
    assert!(started_at.elapsed() < Duration::from_secs(4));
    assert_reaped(cli_pid);
    assert_eq!(unsafe { libc::kill(holder_pid, 0) }, 0);
    assert!(
        holder_cleanup.finish(),
        "fixture descendant exit was observed"
    );
    assert_eq!(
        fs::read(&fixture.source).expect("native event job lifecycle test operation"),
        b"immutable lifecycle source"
    );
}

#[test]
fn huge_and_malformed_utf8_on_both_pipes_preserves_sentinels_progress_and_viewer_identity() {
    let fixture = Fixture::new("sentinels");
    let manager = short_deadline_manager();
    let _cleanup = JobCleanup(manager.clone());
    let mut subscription = manager.subscribe();
    fixture.start(&manager);
    let ready = wait_for(
        &manager,
        &mut subscription,
        Duration::from_secs(8),
        |snapshot| {
            snapshot.diagnostics.contains("STDOUT_SENTINEL_\u{fffd}_μ")
                && snapshot.diagnostics.contains("STDERR_SENTINEL_\u{fffd}")
                && snapshot.diagnostics.contains("READY_PID=")
                && snapshot.viewer_endpoint.as_deref() == Some("http://127.0.0.1:4321")
                && matches!(
                    snapshot.status,
                    NativeEventJobStatus::Running {
                        completed_bytes: 50,
                        total_bytes: 100,
                        percent: Some(56),
                        ..
                    }
                )
        },
    )
    .expect("both bounded drains survived huge and malformed output");
    assert!(ready.diagnostics.len() <= super::MAX_DIAGNOSTIC_BYTES);
    let pid = reported_pid(&ready, "READY_PID=");
    assert!(
        manager
            .cancel()
            .expect("native event job lifecycle test operation")
    );
    let terminal = wait_for(
        &manager,
        &mut subscription,
        Duration::from_secs(3),
        |snapshot| !snapshot.status.is_active(),
    )
    .expect("noisy job cancelled and reaped");
    assert!(matches!(
        terminal.status,
        NativeEventJobStatus::Cancelled { .. }
    ));
    assert!(terminal.diagnostics.contains("STDOUT_SENTINEL_\u{fffd}_μ"));
    assert!(terminal.diagnostics.contains("STDERR_SENTINEL_\u{fffd}"));
    assert!(terminal.diagnostics.len() <= super::MAX_DIAGNOSTIC_BYTES);
    assert_reaped(pid);
}

#[test]
fn truncated_protocol_shaped_lines_cannot_change_viewer_or_progress_state() {
    let manager = short_deadline_manager();
    let id = JobDescriptor::new(1).expect("test job descriptor");
    manager
        .inner
        .state
        .lock()
        .expect("native event job lifecycle test operation")
        .snapshot
        .id = Some(id);
    for (stream, text) in [
        (OutputStream::Stdout, "PCAP_EVENT_SOURCE_VIEWER\t1234"),
        (OutputStream::Stderr, "PCAP_EVENT_PROGRESS\texport\t50\t100"),
    ] {
        accept_output_line(
            stream,
            OutputLine {
                text: text.into(),
                truncated: true,
            },
            &manager.inner,
            id,
        );
    }
    let snapshot = manager.snapshot();
    assert_eq!(snapshot.viewer_endpoint, None);
    assert_eq!(snapshot.status, NativeEventJobStatus::Idle);
    assert!(
        snapshot
            .diagnostics
            .contains("truncated event tool output line")
    );
}

#[test]
fn production_deadlines_keep_the_full_interrupt_and_pipe_drain_grace() {
    let manager = NativeEventJobManager::default();
    assert_eq!(
        manager.inner.timeouts.interrupt_grace,
        Duration::from_secs(2)
    );
    assert_eq!(
        manager.inner.timeouts.pipe_drain_grace,
        Duration::from_millis(500)
    );
}

#[test]
fn terminal_jobs_keep_final_unterminated_output_and_restart_with_a_fresh_lifecycle() {
    let fixture = Fixture::new("final");
    let manager = short_deadline_manager();
    let _cleanup = JobCleanup(manager.clone());
    let mut subscription = manager.subscribe();
    let mut previous_id = 0;
    for _ in 0..4 {
        let id = fixture.start(&manager);
        assert!(id.get() > previous_id);
        let terminal = wait_for(
            &manager,
            &mut subscription,
            Duration::from_secs(4),
            |snapshot| snapshot.id == Some(id) && !snapshot.status.is_active(),
        )
        .expect("fast CLI exited, drained its final bytes, and was reaped");
        assert!(matches!(
            terminal.status,
            NativeEventJobStatus::Completed { .. }
        ));
        assert!(terminal.diagnostics.contains("FINAL_UNTERMINATED_SENTINEL"));
        assert_eq!(terminal.source.as_ref(), Some(&fixture.source));
        assert_eq!(terminal.kind, Some(NativeEventJobKind::ExportArrays));
        assert_reaped(reported_pid(&terminal, "CLI_PID="));
        assert!(
            !manager
                .cancel()
                .expect("native event job lifecycle test operation")
        );
        assert!(
            manager
                .inner
                .state
                .lock()
                .expect("native event job lifecycle test operation")
                .cancellation
                .is_none()
        );
        previous_id = id.get();
    }
}
