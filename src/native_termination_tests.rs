use super::appkit_contract;
use super::*;
use crate::{
    capture_protocol::Source,
    native_event_job::NativeEventJobKind,
    process_supervisor::{Launch, NotificationRegistry},
};
use gpui::TestAppContext;
use std::{path::PathBuf, sync::Mutex};

struct HookFixture {
    replies: Arc<Mutex<Vec<bool>>>,
    scheduled: Arc<Mutex<Vec<Duration>>>,
    delivered: SnapshotSubscription,
    coordinator: Rc<RefCell<ShutdownCoordinator>>,
}

impl HookFixture {
    fn new(cleanup: ShutdownCleanup, executor: BackgroundExecutor) -> Self {
        let coordinator = cleanup.coordinator().clone();
        let replies = Arc::new(Mutex::new(Vec::new()));
        let scheduled = Arc::new(Mutex::new(Vec::new()));
        let notifications = Arc::new(NotificationRegistry::default());
        let delivered = notifications.subscribe();
        let reply_log = replies.clone();
        let schedule_log = scheduled.clone();
        HOOK.with(|slot| {
            assert!(slot.borrow().is_none());
            *slot.borrow_mut() = Some(Hook {
                cleanup,
                executor,
                reply: Arc::new(move |terminal| {
                    reply_log.lock().unwrap().push(terminal);
                    Ok(())
                }),
                schedule_wake: Arc::new(move |delay| {
                    schedule_log.lock().unwrap().push(delay);
                    notifications.notify();
                    Ok(())
                }),
            });
        });
        Self {
            replies,
            scheduled,
            delivered,
            coordinator,
        }
    }

    fn request(&self) -> i32 {
        termination_request()
    }

    fn wake(&self) {
        termination_wake();
    }

    fn replies(&self) -> Vec<bool> {
        self.replies.lock().unwrap().clone()
    }

    fn scheduled(&self) -> Vec<Duration> {
        self.scheduled.lock().unwrap().clone()
    }

    async fn wait_for_schedules(&self, count: usize) {
        loop {
            if self.scheduled.lock().unwrap().len() >= count {
                return;
            }
            assert!(self.delivered.changed().await);
        }
    }

    fn phase(&self) -> ShutdownPhase {
        self.coordinator.borrow().phase()
    }

    fn expire_now(&self) -> u64 {
        self.coordinator
            .borrow_mut()
            .force_waiting_deadline(Instant::now())
            .expect("termination coordinator is waiting")
    }

    fn stash_completion(&self, generation: u64, terminal: bool) {
        self.coordinator.borrow().record_completion(
            generation,
            CleanupResult {
                terminal,
                capture: Snapshot::default(),
                job: NativeEventJobSnapshot::default(),
            },
        );
    }
}

impl Drop for HookFixture {
    fn drop(&mut self) {
        HOOK.with(|slot| {
            slot.borrow_mut().take();
        });
    }
}

fn fixture_program() -> PathBuf {
    let root = std::env::var_os("PROPHESEE_SOURCE_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    root.join("target").join("debug").join("supervisor_fixture")
}

fn assert_reaped(pid: i32) {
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

fn pid(text: &str, prefix: &str) -> Option<i32> {
    text.lines()
        .find_map(|line| line.strip_prefix(prefix))
        .map(|value| value.parse().unwrap())
}

fn synthetic_result(terminal: bool) -> CleanupResult {
    CleanupResult {
        terminal,
        capture: Snapshot::default(),
        job: NativeEventJobSnapshot::default(),
    }
}

#[test]
fn shutdown_submission_escalates_window_close_to_quit_in_one_generation() {
    let coordinator = Rc::new(RefCell::new(ShutdownCoordinator::default()));
    let deadline = Instant::now() + WINDOW_CLOSE_TIMEOUT;
    assert_eq!(
        coordinator
            .borrow_mut()
            .submit(ShutdownIntent::CloseWindow, deadline)
            .unwrap(),
        ShutdownAdmission::Begin {
            generation: 1,
            deadline
        }
    );
    coordinator
        .borrow_mut()
        .begin_wait(1, Supervisor::new().subscribe());
    assert!(matches!(
        coordinator.borrow().phase(),
        ShutdownPhase::Waiting {
            intent: ShutdownIntent::CloseWindow,
            generation: 1,
            deadline: waiting_deadline,
        } if waiting_deadline == deadline
    ));
    assert!(coordinator.borrow().blocks_actions());
    assert_eq!(coordinator.borrow().action(), ShutdownAction::Wait);

    assert_eq!(
        coordinator
            .borrow_mut()
            .submit(ShutdownIntent::QuitApplication, deadline)
            .unwrap(),
        ShutdownAdmission::Waiting { generation: 1 }
    );
    assert!(matches!(
        coordinator.borrow().phase(),
        ShutdownPhase::Waiting {
            intent: ShutdownIntent::QuitApplication,
            generation: 1,
            deadline: waiting_deadline,
        } if waiting_deadline == deadline
    ));

    coordinator
        .borrow()
        .record_completion(1, synthetic_result(true));
    let (settlement, completion) = coordinator
        .borrow_mut()
        .poll(1, Instant::now())
        .expect("completion settles the waiting generation");
    assert_eq!(
        settlement,
        ShutdownSettlement {
            intent: ShutdownIntent::QuitApplication,
            generation: 1,
            outcome: ShutdownOutcome::Approved,
        }
    );
    assert!(completion.expect("completion result").terminal);
    assert!(matches!(
        coordinator.borrow().phase(),
        ShutdownPhase::Approved {
            intent: ShutdownIntent::QuitApplication,
            generation: 1,
        }
    ));
    assert_eq!(
        coordinator.borrow().action(),
        ShutdownAction::QuitApplication
    );
    assert!(coordinator.borrow().blocks_actions());
    assert!(!coordinator.borrow().has_wait_resources());
}

#[test]
fn expired_shutdown_reopens_admission_and_rejects_late_completion() {
    let coordinator = Rc::new(RefCell::new(ShutdownCoordinator::default()));
    let expired_deadline = Instant::now() - Duration::from_millis(1);
    coordinator
        .borrow_mut()
        .submit(ShutdownIntent::CloseWindow, expired_deadline)
        .unwrap();
    coordinator
        .borrow_mut()
        .begin_wait(1, Supervisor::new().subscribe());
    let settlement = coordinator
        .borrow_mut()
        .expire(Instant::now())
        .expect("expired wait rejects");
    assert_eq!(
        settlement.outcome,
        ShutdownOutcome::Rejected(ShutdownRejection::DeadlineExpired)
    );
    assert!(matches!(
        coordinator.borrow().phase(),
        ShutdownPhase::Rejected {
            intent: ShutdownIntent::CloseWindow,
            generation: 1,
            reason: ShutdownRejection::DeadlineExpired,
        }
    ));
    assert!(!coordinator.borrow().blocks_actions());
    assert_eq!(coordinator.borrow().action(), ShutdownAction::None);

    coordinator
        .borrow()
        .record_completion(1, synthetic_result(true));
    let deadline = Instant::now() + WINDOW_CLOSE_TIMEOUT;
    assert_eq!(
        coordinator
            .borrow_mut()
            .submit(ShutdownIntent::QuitApplication, deadline)
            .unwrap(),
        ShutdownAdmission::Begin {
            generation: 2,
            deadline
        }
    );
    assert!(matches!(
        coordinator.borrow().phase(),
        ShutdownPhase::Requested {
            intent: ShutdownIntent::QuitApplication,
            generation: 2,
            ..
        }
    ));
    assert!(coordinator.borrow_mut().poll(2, Instant::now()).is_none());
    assert!(matches!(
        coordinator.borrow().phase(),
        ShutdownPhase::Requested {
            intent: ShutdownIntent::QuitApplication,
            generation: 2,
            ..
        }
    ));

    coordinator
        .borrow_mut()
        .begin_wait(2, Supervisor::new().subscribe());
    coordinator
        .borrow()
        .record_completion(2, synthetic_result(true));
    let (settlement, _) = coordinator
        .borrow_mut()
        .poll(2, Instant::now())
        .expect("the new generation approves");
    assert_eq!(settlement.outcome, ShutdownOutcome::Approved);
    assert!(matches!(
        coordinator.borrow().phase(),
        ShutdownPhase::Approved {
            intent: ShutdownIntent::QuitApplication,
            generation: 2,
        }
    ));
}

#[test]
fn appkit_reply_tracks_the_deferred_generation_through_approval_and_expiry() {
    let coordinator = Rc::new(RefCell::new(ShutdownCoordinator::default()));
    coordinator
        .borrow_mut()
        .submit(
            ShutdownIntent::QuitApplication,
            Instant::now() + CLEANUP_TIMEOUT,
        )
        .unwrap();
    coordinator
        .borrow_mut()
        .begin_wait(1, Supervisor::new().subscribe());
    coordinator.borrow_mut().await_appkit_reply(1);
    coordinator
        .borrow()
        .record_completion(1, synthetic_result(true));
    coordinator
        .borrow_mut()
        .poll(1, Instant::now())
        .expect("completion approves the deferred quit");
    assert_eq!(
        coordinator.borrow().action(),
        ShutdownAction::ReplyToAppKit(true)
    );
    assert_eq!(coordinator.borrow_mut().take_appkit_terminal(1), Some(true));
    assert_eq!(coordinator.borrow_mut().take_appkit_terminal(1), None);
    assert_eq!(
        coordinator.borrow().action(),
        ShutdownAction::QuitApplication
    );

    let expiring = Rc::new(RefCell::new(ShutdownCoordinator::default()));
    expiring
        .borrow_mut()
        .submit(
            ShutdownIntent::QuitApplication,
            Instant::now() + CLEANUP_TIMEOUT,
        )
        .unwrap();
    expiring
        .borrow_mut()
        .begin_wait(1, Supervisor::new().subscribe());
    expiring.borrow_mut().await_appkit_reply(1);
    let settlement = expiring
        .borrow_mut()
        .expire(Instant::now() + CLEANUP_TIMEOUT)
        .expect("the deferred quit expires");
    assert_eq!(
        settlement.outcome,
        ShutdownOutcome::Rejected(ShutdownRejection::DeadlineExpired)
    );
    assert_eq!(
        expiring.borrow().action(),
        ShutdownAction::ReplyToAppKit(false)
    );
    assert_eq!(expiring.borrow_mut().take_appkit_terminal(1), Some(false));
    assert!(!expiring.borrow().blocks_actions());
}

#[test]
fn approved_close_removes_the_window_without_quitting_the_application() {
    let coordinator = Rc::new(RefCell::new(ShutdownCoordinator::default()));
    coordinator
        .borrow_mut()
        .submit(
            ShutdownIntent::CloseWindow,
            Instant::now() + WINDOW_CLOSE_TIMEOUT,
        )
        .unwrap();
    coordinator
        .borrow_mut()
        .begin_wait(1, Supervisor::new().subscribe());
    coordinator
        .borrow()
        .record_completion(1, synthetic_result(true));
    coordinator
        .borrow_mut()
        .poll(1, Instant::now())
        .expect("completion approves the close");
    assert_eq!(coordinator.borrow().action(), ShutdownAction::RemoveWindow);

    assert_eq!(
        coordinator
            .borrow_mut()
            .submit(
                ShutdownIntent::QuitApplication,
                Instant::now() + CLEANUP_TIMEOUT,
            )
            .unwrap(),
        ShutdownAdmission::Approved
    );
    assert_eq!(
        coordinator.borrow().action(),
        ShutdownAction::QuitApplication
    );
}

#[gpui::test]
async fn deferred_appkit_request_wakes_immediately_when_completion_is_already_recorded(
    cx: &mut TestAppContext,
) {
    let supervisor = Supervisor::new();
    let controls = supervisor.install_test_control_channel(Snapshot {
        phase: Phase::Running,
        ..Default::default()
    });
    let jobs = NativeEventJobManager::default();
    let coordinator = Rc::new(RefCell::new(ShutdownCoordinator::default()));
    let cleanup = ShutdownCleanup::new(supervisor.clone(), jobs.clone(), coordinator.clone());
    let start = cleanup.begin(
        ShutdownIntent::CloseWindow,
        WINDOW_CLOSE_TIMEOUT,
        Instant::now(),
    );
    let ShutdownStart::Wait(wait) = start else {
        panic!("expected active wait");
    };
    let generation = wait.generation();
    coordinator
        .borrow()
        .record_completion(generation, synthetic_result(true));
    let hook = HookFixture::new(cleanup, cx.background_executor.clone());
    assert_eq!(hook.request(), TerminationDecision::Defer.code());
    assert_eq!(hook.scheduled(), vec![Duration::ZERO]);
    hook.wake();
    assert_eq!(hook.replies(), vec![true]);
    assert!(matches!(
        hook.phase(),
        ShutdownPhase::Approved {
            intent: ShutdownIntent::QuitApplication,
            ..
        }
    ));
    drop(controls);
}

async fn slow_flush(cx: &mut TestAppContext, failed: bool) {
    cx.executor().allow_parking();
    let scratch = tempfile::tempdir().unwrap();
    let recording = scratch.path().join("synthetic.mcap");
    let supervisor = Supervisor::new();
    let capture_changed = supervisor.subscribe();
    supervisor
        .start_source(
            Launch {
                program: fixture_program(),
                args: vec![
                    "--termination".into(),
                    recording.display().to_string(),
                    "--slow-ms".into(),
                    "650".into(),
                    if failed { "--failed" } else { "--completed" }.into(),
                ],
                output: recording.clone(),
                telemetry: false,
            },
            Some(Source::Synthetic),
        )
        .unwrap();
    let capture_pid = loop {
        let snapshot = supervisor.snapshot();
        if let Some(pid) = pid(&snapshot.stderr, "CAPTURE_PID=") {
            break pid;
        }
        assert!(snapshot.phase.is_active(), "{snapshot:?}");
        assert!(capture_changed.changed().await);
    };
    let jobs = NativeEventJobManager::default();
    let mut jobs_changed = jobs.subscribe();
    let job_cli = scratch.path().join("supervisor-fixture-job");
    std::os::unix::fs::symlink(fixture_program(), &job_cli).unwrap();
    jobs.start(
        job_cli,
        NativeEventJobKind::ExportArrays,
        recording.clone(),
        Some(scratch.path().join("export")),
    )
    .unwrap();
    let job_pid = loop {
        let snapshot = jobs.snapshot();
        if let Some(pid) = pid(&snapshot.diagnostics, "JOB_PID=") {
            break pid;
        }
        assert!(snapshot.status.is_active(), "{snapshot:?}");
        assert!(jobs_changed.changed().await);
    };
    let coordinator = Rc::new(RefCell::new(ShutdownCoordinator::default()));
    let hook = HookFixture::new(
        ShutdownCleanup::new(supervisor.clone(), jobs.clone(), coordinator),
        cx.background_executor.clone(),
    );
    let start = Instant::now();
    assert_eq!(hook.request(), TerminationDecision::Defer.code());
    assert_eq!(hook.request(), TerminationDecision::Defer.code());
    assert!(hook.coordinator.borrow().blocks_actions());
    assert!(!jobs.can_start());
    assert_eq!(hook.scheduled(), vec![TERMINATION_FALLBACK]);
    loop {
        let snapshot = supervisor.snapshot();
        if snapshot.stderr.contains("FLUSH_STARTED") {
            break;
        }
        assert!(snapshot.phase.is_active());
        assert!(capture_changed.changed().await);
    }
    hook.wait_for_schedules(2).await;
    assert!(hook.replies().is_empty());
    hook.wake();
    assert_eq!(hook.replies(), vec![true]);
    assert!(start.elapsed() >= Duration::from_millis(650));
    assert!(start.elapsed() < CLEANUP_TIMEOUT);
    assert_reaped(capture_pid);
    assert_reaped(job_pid);
    let snapshot = supervisor.snapshot();
    assert_eq!(
        snapshot.phase,
        if failed {
            Phase::Error
        } else {
            Phase::Completed
        }
    );
    assert!(snapshot.stderr.contains("FLUSH_FINISHED"));
    if failed {
        assert!(
            snapshot
                .session_errors
                .iter()
                .any(|error| error.copy_text().contains("synthetic finalization failure"))
        );
    }
    assert!(matches!(
        jobs.snapshot().status,
        NativeEventJobStatus::Cancelled { .. }
    ));
    assert!(matches!(
        hook.phase(),
        ShutdownPhase::Approved {
            intent: ShutdownIntent::QuitApplication,
            ..
        }
    ));
    hook.wake();
    assert_eq!(hook.replies(), vec![true]);
    assert_eq!(hook.request(), TerminationDecision::Approve.code());
    assert_eq!(
        supervisor.snapshot().session_errors,
        snapshot.session_errors
    );
}

#[gpui::test]
async fn native_termination_defers_until_slow_mcap_flush_and_cli_reap(cx: &mut TestAppContext) {
    slow_flush(cx, false).await;
}

#[gpui::test]
async fn native_termination_retains_finalization_failure_before_reply(cx: &mut TestAppContext) {
    slow_flush(cx, true).await;
}

#[gpui::test]
async fn native_termination_deadline_cancels_quit_and_reopens_admission(cx: &mut TestAppContext) {
    let supervisor = Supervisor::new();
    let controls = supervisor.install_test_control_channel(Snapshot {
        phase: Phase::Running,
        ..Default::default()
    });
    let jobs = NativeEventJobManager::default();
    let coordinator = Rc::new(RefCell::new(ShutdownCoordinator::default()));
    let hook = HookFixture::new(
        ShutdownCleanup::new(supervisor.clone(), jobs.clone(), coordinator),
        cx.background_executor.clone(),
    );
    assert_eq!(hook.request(), TerminationDecision::Defer.code());
    cx.run_until_parked();
    cx.executor().advance_clock(CLEANUP_TIMEOUT);
    hook.wait_for_schedules(2).await;
    hook.wake();
    assert_eq!(hook.replies(), vec![false]);
    assert!(!hook.coordinator.borrow().blocks_actions());
    assert!(jobs.can_start());
    assert_eq!(supervisor.snapshot().phase, Phase::Running);
    assert!(matches!(
        hook.phase(),
        ShutdownPhase::Rejected {
            reason: ShutdownRejection::CleanupIncomplete,
            ..
        }
    ));
    drop(controls);
    let _ = supervisor.install_test_control_channel(Snapshot::default());
    assert_eq!(hook.request(), TerminationDecision::Defer.code());
    hook.wait_for_schedules(3).await;
    hook.wake();
    assert_eq!(hook.replies(), vec![false, true]);
    assert!(matches!(
        hook.phase(),
        ShutdownPhase::Approved {
            intent: ShutdownIntent::QuitApplication,
            ..
        }
    ));
}

#[gpui::test]
async fn native_termination_fallback_replies_cancel_and_rejects_late_completion(
    cx: &mut TestAppContext,
) {
    let supervisor = Supervisor::new();
    let controls = supervisor.install_test_control_channel(Snapshot {
        phase: Phase::Running,
        ..Default::default()
    });
    let jobs = NativeEventJobManager::default();
    let coordinator = Rc::new(RefCell::new(ShutdownCoordinator::default()));
    let hook = HookFixture::new(
        ShutdownCleanup::new(supervisor.clone(), jobs.clone(), coordinator),
        cx.background_executor.clone(),
    );
    assert_eq!(hook.request(), TerminationDecision::Defer.code());
    let generation = hook.expire_now();
    hook.wake();
    assert_eq!(hook.replies(), vec![false]);
    assert!(!hook.coordinator.borrow().blocks_actions());
    assert!(jobs.can_start());
    assert!(matches!(
        hook.phase(),
        ShutdownPhase::Rejected {
            reason: ShutdownRejection::DeadlineExpired,
            ..
        }
    ));
    hook.stash_completion(generation, true);
    hook.wake();
    assert_eq!(hook.replies(), vec![false]);
    assert_eq!(hook.request(), TerminationDecision::Defer.code());
    hook.stash_completion(generation, true);
    hook.expire_now();
    hook.wake();
    assert_eq!(hook.replies(), vec![false, false]);
    assert!(matches!(
        hook.phase(),
        ShutdownPhase::Rejected {
            reason: ShutdownRejection::DeadlineExpired,
            ..
        }
    ));
    drop(controls);
}

#[test]
fn native_termination_without_a_hook_cancels() {
    assert_eq!(termination_request(), TerminationDecision::Cancel.code());
}

#[gpui::test]
async fn native_termination_early_wake_reschedules_the_fallback(cx: &mut TestAppContext) {
    let supervisor = Supervisor::new();
    let controls = supervisor.install_test_control_channel(Snapshot {
        phase: Phase::Running,
        ..Default::default()
    });
    let coordinator = Rc::new(RefCell::new(ShutdownCoordinator::default()));
    let hook = HookFixture::new(
        ShutdownCleanup::new(
            supervisor.clone(),
            NativeEventJobManager::default(),
            coordinator,
        ),
        cx.background_executor.clone(),
    );
    assert_eq!(hook.request(), TerminationDecision::Defer.code());
    hook.wake();
    assert!(hook.replies().is_empty());
    assert_eq!(hook.scheduled().len(), 2);
    assert!(hook.scheduled()[1] > Duration::ZERO);
    hook.expire_now();
    hook.wake();
    assert_eq!(hook.replies(), vec![false]);
    drop(controls);
}

#[gpui::test]
fn native_termination_install_requires_the_main_thread(cx: &mut TestAppContext) {
    let result = install(
        Supervisor::new(),
        NativeEventJobManager::default(),
        Rc::new(RefCell::new(ShutdownCoordinator::default())),
        cx.background_executor.clone(),
    );
    assert_eq!(
        result,
        Err("native termination hook requires the main thread".into())
    );
    assert!(HOOK.with(|slot| slot.borrow().is_none()));
}

#[test]
fn shutdown_generation_exhaustion_is_typed_without_wrapping() {
    let coordinator = Rc::new(RefCell::new(ShutdownCoordinator::default()));
    coordinator
        .borrow_mut()
        .force_rejected_generation_for_test(u64::MAX);
    let error = coordinator
        .borrow_mut()
        .submit(
            ShutdownIntent::QuitApplication,
            Instant::now() + WINDOW_CLOSE_TIMEOUT,
        )
        .expect_err("exhausted generation must not wrap");
    assert_eq!(error, ShutdownDiagnostic::GenerationExhausted);
    assert!(matches!(
        coordinator.borrow().phase(),
        ShutdownPhase::Rejected {
            generation: u64::MAX,
            reason: ShutdownRejection::DeadlineExpired,
            ..
        }
    ));
}

#[test]
fn shutdown_diagnostics_are_typed_and_name_the_retained_failure() {
    let diagnostic = ShutdownDiagnostic::CleanupIncomplete {
        intent: ShutdownIntent::QuitApplication,
    };
    assert!(
        diagnostic
            .to_string()
            .contains("Native Quit cancelled: owned cleanup did not finish within its deadline")
    );
    let capture = ShutdownDiagnostic::CaptureFailure {
        intent: ShutdownIntent::CloseWindow,
        message: "capture failure".into(),
        session_errors: vec!["session detail".into()],
        stderr: "stderr detail".into(),
    };
    let text = capture.to_string();
    assert!(text.contains("capture failure"));
    assert!(text.contains("session detail"));
    assert!(text.contains("stderr detail"));
}

#[test]
fn shutdown_finish_records_typed_capture_and_job_diagnostics() {
    let supervisor = Supervisor::new();
    let jobs = NativeEventJobManager::default();
    let coordinator = Rc::new(RefCell::new(ShutdownCoordinator::default()));
    let cleanup = ShutdownCleanup::new(supervisor, jobs, coordinator.clone());
    let snapshot = Snapshot {
        phase: Phase::Error,
        message: "capture failed".into(),
        stderr: "capture stderr".into(),
        ..Default::default()
    };
    let job = NativeEventJobSnapshot {
        status: NativeEventJobStatus::Failed {
            message: "job failed".into(),
        },
        diagnostics: "job diagnostics".into(),
        ..Default::default()
    };
    cleanup.finish(
        ShutdownIntent::QuitApplication,
        &CleanupResult {
            terminal: false,
            capture: snapshot,
            job,
        },
    );
    let diagnostics = coordinator.borrow().diagnostics();
    assert!(
        diagnostics.contains(&ShutdownDiagnostic::CleanupIncomplete {
            intent: ShutdownIntent::QuitApplication,
        })
    );
    assert!(diagnostics.iter().any(|diagnostic| matches!(
        diagnostic,
        ShutdownDiagnostic::CaptureFailure { message, stderr, .. }
            if message == "capture failed" && stderr == "capture stderr"
    )));
    assert!(diagnostics.iter().any(|diagnostic| matches!(
        diagnostic,
        ShutdownDiagnostic::JobFailure { diagnostics, .. }
            if diagnostics == "job diagnostics"
    )));
}

#[test]
fn termination_contract_matches_the_swift_bridge() {
    assert_eq!(appkit_contract::TERMINATION_CANCEL, 0);
    assert_eq!(appkit_contract::TERMINATION_APPROVE, 1);
    assert_eq!(appkit_contract::TERMINATION_DEFER, 2);
    assert_eq!(
        TerminationDecision::Cancel.code(),
        appkit_contract::TERMINATION_CANCEL
    );
    assert_eq!(
        TerminationDecision::Approve.code(),
        appkit_contract::TERMINATION_APPROVE
    );
    assert_eq!(
        TerminationDecision::Defer.code(),
        appkit_contract::TERMINATION_DEFER
    );

    assert_eq!(appkit_contract::INSTALL_INSTALLED, 0);
    assert_eq!(appkit_contract::INSTALL_ALREADY_INSTALLED, 1);
    assert_eq!(appkit_contract::INSTALL_NOT_MAIN_THREAD, 2);
    assert_eq!(appkit_contract::INSTALL_MISSING_DELEGATE, 3);
    assert_eq!(appkit_contract::INSTALL_DELEGATE_CONFLICT, 5);

    assert_eq!(appkit_contract::REPLY_REPLIED, 0);
    assert_eq!(appkit_contract::WAKE_SCHEDULED, 0);
}
