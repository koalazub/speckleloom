use crate::{
    native_event_job::{
        NativeEventJobManager, NativeEventJobSnapshot, NativeEventJobStatus,
        NativeEventJobSubscription,
    },
    process_supervisor::{Phase, Snapshot, SnapshotSubscription, Supervisor},
    wait_for_owned_jobs_with_subscription,
};
use gpui::{BackgroundExecutor, Task};
use std::{
    cell::RefCell,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[path = "../tools/appkit-bridge/rust/appkit_contract.rs"]
pub(crate) mod appkit_contract;

const CLEANUP_TIMEOUT: Duration = Duration::from_secs(8);
const TERMINATION_FALLBACK: Duration = Duration::from_secs(9);
pub(crate) const WINDOW_CLOSE_TIMEOUT: Duration = Duration::from_secs(8);
pub(crate) const WINDOW_SHOULD_CLOSE_TIMEOUT: Duration = Duration::from_secs(6);

#[repr(i32)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum TerminationDecision {
    Cancel = appkit_contract::TERMINATION_CANCEL,
    Approve = appkit_contract::TERMINATION_APPROVE,
    Defer = appkit_contract::TERMINATION_DEFER,
}

impl TerminationDecision {
    fn code(self) -> i32 {
        self as i32
    }
}

unsafe extern "C" {
    fn prophesee_appkit_install_termination_bridge(
        start: extern "C" fn() -> i32,
        wake: extern "C" fn(),
    ) -> i32;
    fn prophesee_appkit_reply_termination(terminal: i32) -> i32;
    fn prophesee_appkit_schedule_termination_wake(delay_millis: u64) -> i32;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShutdownIntent {
    CloseWindow,
    QuitApplication,
}

impl ShutdownIntent {
    fn label(self) -> &'static str {
        match self {
            Self::CloseWindow => "window close",
            Self::QuitApplication => "Quit",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShutdownRejection {
    CleanupIncomplete,
    DeadlineExpired,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShutdownOutcome {
    Approved,
    Rejected(ShutdownRejection),
}

impl ShutdownOutcome {
    pub(crate) fn rejected(self) -> bool {
        matches!(self, Self::Rejected(_))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShutdownPhase {
    Idle,
    Requested {
        intent: ShutdownIntent,
        generation: u64,
        deadline: Instant,
    },
    Waiting {
        intent: ShutdownIntent,
        generation: u64,
        deadline: Instant,
    },
    Approved {
        intent: ShutdownIntent,
        generation: u64,
    },
    Rejected {
        intent: ShutdownIntent,
        generation: u64,
        reason: ShutdownRejection,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShutdownAction {
    None,
    Wait,
    RemoveWindow,
    QuitApplication,
    ReplyToAppKit(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ShutdownSettlement {
    pub(crate) intent: ShutdownIntent,
    pub(crate) generation: u64,
    pub(crate) outcome: ShutdownOutcome,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShutdownAdmission {
    Begin { generation: u64, deadline: Instant },
    Waiting { generation: u64 },
    Approved,
}

#[derive(Clone)]
struct CompletionSink {
    completions: Arc<Mutex<Vec<(u64, CleanupResult)>>>,
}

impl CompletionSink {
    fn record(&self, generation: u64, result: CleanupResult) {
        self.completions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push((generation, result));
    }
}

pub(crate) struct ShutdownCoordinator {
    phase: ShutdownPhase,
    task: Option<Task<()>>,
    subscription: Option<SnapshotSubscription>,
    generation: u64,
    completions: Arc<Mutex<Vec<(u64, CleanupResult)>>>,
    appkit_reply: Option<u64>,
}

impl Default for ShutdownCoordinator {
    fn default() -> Self {
        Self {
            phase: ShutdownPhase::Idle,
            task: None,
            subscription: None,
            generation: 0,
            completions: Arc::new(Mutex::new(Vec::new())),
            appkit_reply: None,
        }
    }
}

impl ShutdownCoordinator {
    pub(crate) fn phase(&self) -> ShutdownPhase {
        self.phase
    }

    pub(crate) fn blocks_actions(&self) -> bool {
        !matches!(
            self.phase,
            ShutdownPhase::Idle | ShutdownPhase::Rejected { .. }
        )
    }

    pub(crate) fn appkit_reply_pending(&self) -> bool {
        self.appkit_reply.is_some()
    }

    pub(crate) fn action(&self) -> ShutdownAction {
        match self.phase {
            ShutdownPhase::Idle => ShutdownAction::None,
            ShutdownPhase::Requested { .. } | ShutdownPhase::Waiting { .. } => ShutdownAction::Wait,
            ShutdownPhase::Approved { intent, generation } => {
                if self.appkit_reply == Some(generation) {
                    ShutdownAction::ReplyToAppKit(true)
                } else {
                    match intent {
                        ShutdownIntent::CloseWindow => ShutdownAction::RemoveWindow,
                        ShutdownIntent::QuitApplication => ShutdownAction::QuitApplication,
                    }
                }
            }
            ShutdownPhase::Rejected { generation, .. } => {
                if self.appkit_reply == Some(generation) {
                    ShutdownAction::ReplyToAppKit(false)
                } else {
                    ShutdownAction::None
                }
            }
        }
    }

    fn submit(&mut self, intent: ShutdownIntent, deadline: Instant) -> ShutdownAdmission {
        match self.phase {
            ShutdownPhase::Idle | ShutdownPhase::Rejected { .. } => {
                self.generation = self.generation.wrapping_add(1);
                self.phase = ShutdownPhase::Requested {
                    intent,
                    generation: self.generation,
                    deadline,
                };
                self.task = None;
                self.subscription = None;
                self.completions
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .retain(|(generation, _)| *generation >= self.generation);
                ShutdownAdmission::Begin {
                    generation: self.generation,
                    deadline,
                }
            }
            ShutdownPhase::Requested {
                intent: current_intent,
                generation,
                deadline: current_deadline,
            } => {
                let next_intent = if intent == ShutdownIntent::QuitApplication {
                    ShutdownIntent::QuitApplication
                } else {
                    current_intent
                };
                self.phase = ShutdownPhase::Requested {
                    intent: next_intent,
                    generation,
                    deadline: current_deadline,
                };
                ShutdownAdmission::Waiting { generation }
            }
            ShutdownPhase::Waiting {
                intent: current_intent,
                generation,
                deadline: current_deadline,
            } => {
                let next_intent = if intent == ShutdownIntent::QuitApplication {
                    ShutdownIntent::QuitApplication
                } else {
                    current_intent
                };
                self.phase = ShutdownPhase::Waiting {
                    intent: next_intent,
                    generation,
                    deadline: current_deadline,
                };
                ShutdownAdmission::Waiting { generation }
            }
            ShutdownPhase::Approved {
                intent: current_intent,
                generation,
            } => {
                if intent == ShutdownIntent::QuitApplication
                    && current_intent == ShutdownIntent::CloseWindow
                {
                    self.phase = ShutdownPhase::Approved {
                        intent: ShutdownIntent::QuitApplication,
                        generation,
                    };
                }
                ShutdownAdmission::Approved
            }
        }
    }

    fn begin_wait(&mut self, generation: u64, subscription: SnapshotSubscription) {
        if let ShutdownPhase::Requested {
            intent,
            generation: requested_generation,
            deadline,
        } = self.phase
            && requested_generation == generation
        {
            self.phase = ShutdownPhase::Waiting {
                intent,
                generation,
                deadline,
            };
            self.subscription = Some(subscription);
        }
    }

    pub(crate) fn store_task(&mut self, task: Task<()>) {
        self.task = Some(task);
    }

    fn completion_sink(&self) -> CompletionSink {
        CompletionSink {
            completions: Arc::clone(&self.completions),
        }
    }

    fn record_completion(&self, generation: u64, result: CleanupResult) {
        self.completion_sink().record(generation, result);
    }

    fn has_completion(&self, generation: u64) -> bool {
        self.completions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .any(|(completed_generation, _)| *completed_generation == generation)
    }

    fn poll(
        &mut self,
        generation: u64,
        now: Instant,
    ) -> Option<(ShutdownSettlement, Option<CleanupResult>)> {
        let mut completions = self
            .completions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(index) = completions
            .iter()
            .position(|(completed_generation, _)| *completed_generation == generation)
        {
            let (_, result) = completions.remove(index);
            completions
                .retain(|(completed_generation, _)| *completed_generation >= self.generation);
            drop(completions);
            if let ShutdownPhase::Waiting {
                intent,
                generation: waiting_generation,
                ..
            } = self.phase
                && waiting_generation == generation
            {
                let outcome = if result.terminal {
                    ShutdownOutcome::Approved
                } else {
                    ShutdownOutcome::Rejected(ShutdownRejection::CleanupIncomplete)
                };
                self.phase = if result.terminal {
                    ShutdownPhase::Approved { intent, generation }
                } else {
                    ShutdownPhase::Rejected {
                        intent,
                        generation,
                        reason: ShutdownRejection::CleanupIncomplete,
                    }
                };
                self.task = None;
                self.subscription = None;
                return Some((
                    ShutdownSettlement {
                        intent,
                        generation,
                        outcome,
                    },
                    Some(result),
                ));
            }
            return None;
        }
        drop(completions);
        if let ShutdownPhase::Waiting {
            intent,
            generation: waiting_generation,
            deadline,
        } = self.phase
            && waiting_generation == generation
            && now >= deadline
        {
            self.phase = ShutdownPhase::Rejected {
                intent,
                generation,
                reason: ShutdownRejection::DeadlineExpired,
            };
            self.task = None;
            self.subscription = None;
            return Some((
                ShutdownSettlement {
                    intent,
                    generation,
                    outcome: ShutdownOutcome::Rejected(ShutdownRejection::DeadlineExpired),
                },
                None,
            ));
        }
        None
    }

    fn expire(&mut self, now: Instant) -> Option<ShutdownSettlement> {
        let ShutdownPhase::Waiting {
            intent,
            generation,
            deadline,
        } = self.phase
        else {
            return None;
        };
        if now < deadline {
            return None;
        }
        self.phase = ShutdownPhase::Rejected {
            intent,
            generation,
            reason: ShutdownRejection::DeadlineExpired,
        };
        self.task = None;
        self.subscription = None;
        Some(ShutdownSettlement {
            intent,
            generation,
            outcome: ShutdownOutcome::Rejected(ShutdownRejection::DeadlineExpired),
        })
    }

    fn await_appkit_reply(&mut self, generation: u64) {
        self.appkit_reply = Some(generation);
    }

    fn appkit_reply_generation(&self) -> Option<u64> {
        self.appkit_reply
    }

    fn take_appkit_terminal(&mut self, generation: u64) -> Option<bool> {
        if self.appkit_reply != Some(generation) {
            return None;
        }
        let terminal = match self.phase {
            ShutdownPhase::Approved {
                generation: approved_generation,
                ..
            } if approved_generation == generation => Some(true),
            ShutdownPhase::Rejected {
                generation: rejected_generation,
                ..
            } if rejected_generation == generation => Some(false),
            _ => None,
        };
        if terminal.is_some() {
            self.appkit_reply = None;
        }
        terminal
    }

    fn clear_appkit_reply(&mut self, generation: u64) {
        if self.appkit_reply == Some(generation) {
            self.appkit_reply = None;
        }
    }

    #[cfg(test)]
    fn force_waiting_deadline(&mut self, deadline: Instant) -> Option<u64> {
        if let ShutdownPhase::Waiting {
            intent, generation, ..
        } = self.phase
        {
            self.phase = ShutdownPhase::Waiting {
                intent,
                generation,
                deadline,
            };
            Some(generation)
        } else {
            None
        }
    }

    #[cfg(test)]
    pub(crate) fn force_requested_for_test(&mut self, intent: ShutdownIntent) {
        self.generation = self.generation.wrapping_add(1);
        self.phase = ShutdownPhase::Requested {
            intent,
            generation: self.generation,
            deadline: Instant::now() + WINDOW_CLOSE_TIMEOUT,
        };
    }
}

pub(crate) struct CleanupResult {
    terminal: bool,
    capture: Snapshot,
    job: NativeEventJobSnapshot,
}

impl CleanupResult {
    fn new(supervisor: &Supervisor, jobs: &NativeEventJobManager, terminal: bool) -> Self {
        Self {
            terminal,
            capture: supervisor.snapshot(),
            job: jobs.snapshot(),
        }
    }
}

pub(crate) enum ShutdownStart {
    Wait(Box<ShutdownWait>),
    Deferred { generation: u64 },
    Immediate { generation: u64 },
    AlreadySettled,
}

pub(crate) struct ShutdownWait {
    generation: u64,
    timeout: Duration,
    supervisor: Supervisor,
    subscription: SnapshotSubscription,
    jobs: NativeEventJobManager,
    job_subscription: NativeEventJobSubscription,
    completion: CompletionSink,
}

impl ShutdownWait {
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) async fn wait(mut self, executor: &BackgroundExecutor) {
        let terminal = wait_for_owned_jobs_with_subscription(
            &self.supervisor,
            &self.subscription,
            &self.jobs,
            &mut self.job_subscription,
            executor,
            self.timeout,
        )
        .await;
        let result = CleanupResult::new(&self.supervisor, &self.jobs, terminal);
        self.completion.record(self.generation, result);
    }
}

#[derive(Clone)]
pub(crate) struct ShutdownCleanup {
    supervisor: Supervisor,
    jobs: NativeEventJobManager,
    coordinator: Rc<RefCell<ShutdownCoordinator>>,
}

impl ShutdownCleanup {
    pub(crate) fn new(
        supervisor: Supervisor,
        jobs: NativeEventJobManager,
        coordinator: Rc<RefCell<ShutdownCoordinator>>,
    ) -> Self {
        Self {
            supervisor,
            jobs,
            coordinator,
        }
    }

    pub(crate) fn coordinator(&self) -> &Rc<RefCell<ShutdownCoordinator>> {
        &self.coordinator
    }

    pub(crate) fn begin(
        &self,
        intent: ShutdownIntent,
        timeout: Duration,
        now: Instant,
    ) -> ShutdownStart {
        let admission = self.coordinator.borrow_mut().submit(intent, now + timeout);
        match admission {
            ShutdownAdmission::Begin { generation, .. } => {
                self.jobs.set_admission_suspended(true);
                let subscription = self.supervisor.subscribe();
                let job_subscription = self.jobs.subscribe();
                self.coordinator
                    .borrow_mut()
                    .begin_wait(generation, subscription.clone());
                let snapshot = self.supervisor.snapshot();
                if !snapshot.phase.is_active() && !self.jobs.snapshot().status.is_active() {
                    let result = CleanupResult::new(&self.supervisor, &self.jobs, true);
                    self.coordinator
                        .borrow()
                        .record_completion(generation, result);
                    return ShutdownStart::Immediate { generation };
                }
                self.supervisor.stop();
                if let Err(error) = self.jobs.cancel() {
                    eprintln!("Native shutdown could not request job cancellation: {error}");
                }
                let completion = self.coordinator.borrow().completion_sink();
                ShutdownStart::Wait(Box::new(ShutdownWait {
                    generation,
                    timeout,
                    supervisor: self.supervisor.clone(),
                    subscription,
                    jobs: self.jobs.clone(),
                    job_subscription,
                    completion,
                }))
            }
            ShutdownAdmission::Waiting { generation } => ShutdownStart::Deferred { generation },
            ShutdownAdmission::Approved => ShutdownStart::AlreadySettled,
        }
    }

    pub(crate) fn settle(&self, generation: u64, now: Instant) -> Option<ShutdownSettlement> {
        let (settlement, completion) = self.coordinator.borrow_mut().poll(generation, now)?;
        let result =
            completion.unwrap_or_else(|| CleanupResult::new(&self.supervisor, &self.jobs, false));
        self.finish(settlement.intent, &result);
        Some(settlement)
    }

    pub(crate) fn expire(&self, now: Instant) -> Option<ShutdownSettlement> {
        let settlement = self.coordinator.borrow_mut().expire(now)?;
        let result = CleanupResult::new(&self.supervisor, &self.jobs, false);
        self.finish(settlement.intent, &result);
        Some(settlement)
    }

    fn finish(&self, intent: ShutdownIntent, result: &CleanupResult) {
        if !result.terminal {
            self.jobs.set_admission_suspended(false);
            eprintln!(
                "Native {} cancelled: owned cleanup did not finish within its deadline",
                intent.label()
            );
        }
        if result.capture.phase == Phase::Error {
            eprintln!(
                "Native {} retained capture failure: {}",
                intent.label(),
                result.capture.message
            );
            for diagnostic in &result.capture.session_errors {
                eprintln!("{}", diagnostic.copy_text());
            }
            if !result.capture.stderr.is_empty() {
                eprintln!("{}", result.capture.stderr);
            }
        }
        if matches!(result.job.status, NativeEventJobStatus::Failed { .. }) {
            eprintln!(
                "Native {} retained job failure: {:?}",
                intent.label(),
                result.job.status
            );
            eprintln!("{}", result.job.diagnostics);
        }
    }
}

struct Hook {
    cleanup: ShutdownCleanup,
    executor: BackgroundExecutor,
    reply: Arc<dyn Fn(bool) + Send + Sync>,
    schedule_wake: Arc<dyn Fn(Duration) + Send + Sync>,
}

thread_local! {
    static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
}

fn reply_to_appkit(terminal: bool) {
    let status = unsafe {
        prophesee_appkit_reply_termination(if terminal {
            appkit_contract::TERMINATION_APPROVE
        } else {
            appkit_contract::TERMINATION_CANCEL
        })
    };
    if status != appkit_contract::REPLY_REPLIED {
        eprintln!("Native Quit could not reply to AppKit: status {status}");
    }
}

fn schedule_appkit_wake(delay: Duration) {
    let millis = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX);
    let status = unsafe { prophesee_appkit_schedule_termination_wake(millis) };
    if status != appkit_contract::WAKE_SCHEDULED {
        eprintln!("Native Quit could not schedule its AppKit deadline: status {status}");
    }
}

pub(crate) fn wake_termination_hook() {
    HOOK.with(|slot| {
        let slot = slot.borrow();
        let Some(hook) = slot.as_ref() else {
            return;
        };
        if hook.cleanup.coordinator().borrow().appkit_reply_pending() {
            (hook.schedule_wake)(Duration::ZERO);
        }
    });
}

pub(super) fn install(
    supervisor: Supervisor,
    jobs: NativeEventJobManager,
    coordinator: Rc<RefCell<ShutdownCoordinator>>,
    executor: BackgroundExecutor,
) -> Result<(), String> {
    if unsafe { libc::pthread_main_np() } != 1 {
        return Err("native termination hook requires the main thread".into());
    }
    HOOK.with(|slot| -> Result<(), String> {
        if slot.borrow().is_some() {
            return Err("native termination hook is already installed".into());
        }
        *slot.borrow_mut() = Some(Hook {
            cleanup: ShutdownCleanup::new(supervisor, jobs, coordinator),
            executor,
            reply: Arc::new(reply_to_appkit),
            schedule_wake: Arc::new(schedule_appkit_wake),
        });
        Ok(())
    })?;
    let status = unsafe {
        prophesee_appkit_install_termination_bridge(termination_request, termination_wake)
    };
    if status == appkit_contract::INSTALL_INSTALLED {
        return Ok(());
    }
    HOOK.with(|slot| {
        slot.borrow_mut().take();
    });
    Err(match status {
        appkit_contract::INSTALL_ALREADY_INSTALLED => {
            "native termination hook is already installed".into()
        }
        appkit_contract::INSTALL_NOT_MAIN_THREAD => {
            "native termination hook requires the main thread".into()
        }
        appkit_contract::INSTALL_MISSING_DELEGATE => {
            "GPUI has no native application delegate".into()
        }
        appkit_contract::INSTALL_DELEGATE_CONFLICT => {
            "GPUI application delegate already owns termination".into()
        }
        other => format!("native termination bridge could not install: status {other}"),
    })
}

impl Hook {
    fn request(&mut self) -> TerminationDecision {
        let now = Instant::now();
        let phase = self.cleanup.coordinator().borrow().phase();
        match phase {
            ShutdownPhase::Approved { .. } => return TerminationDecision::Approve,
            ShutdownPhase::Waiting { deadline, .. } if now >= deadline => {
                let _ = self.cleanup.expire(now);
                if self.cleanup.coordinator().borrow().appkit_reply_pending() {
                    (self.schedule_wake)(Duration::ZERO);
                }
                return TerminationDecision::Cancel;
            }
            ShutdownPhase::Idle
            | ShutdownPhase::Requested { .. }
            | ShutdownPhase::Waiting { .. }
            | ShutdownPhase::Rejected { .. } => {}
        }
        match self
            .cleanup
            .begin(ShutdownIntent::QuitApplication, CLEANUP_TIMEOUT, now)
        {
            ShutdownStart::Wait(wait) => {
                let generation = wait.generation();
                self.cleanup
                    .coordinator()
                    .borrow_mut()
                    .await_appkit_reply(generation);
                (self.schedule_wake)(TERMINATION_FALLBACK);
                let executor = self.executor.clone();
                let schedule_wake = self.schedule_wake.clone();
                let task = self.executor.spawn(async move {
                    wait.wait(&executor).await;
                    (schedule_wake)(Duration::ZERO);
                });
                self.cleanup.coordinator().borrow_mut().store_task(task);
                TerminationDecision::Defer
            }
            ShutdownStart::Deferred { generation } => {
                let (already_awaiting, already_completed) = {
                    let coordinator = self.cleanup.coordinator().borrow();
                    (
                        coordinator.appkit_reply_generation() == Some(generation),
                        coordinator.has_completion(generation),
                    )
                };
                self.cleanup
                    .coordinator()
                    .borrow_mut()
                    .await_appkit_reply(generation);
                if already_completed {
                    (self.schedule_wake)(Duration::ZERO);
                } else if !already_awaiting {
                    (self.schedule_wake)(TERMINATION_FALLBACK);
                }
                TerminationDecision::Defer
            }
            ShutdownStart::Immediate { generation } => {
                self.cleanup
                    .coordinator()
                    .borrow_mut()
                    .await_appkit_reply(generation);
                (self.schedule_wake)(Duration::ZERO);
                TerminationDecision::Defer
            }
            ShutdownStart::AlreadySettled => TerminationDecision::Approve,
        }
    }

    fn wake(&mut self) -> Option<bool> {
        let generation = self
            .cleanup
            .coordinator()
            .borrow()
            .appkit_reply_generation()?;
        let _ = self.cleanup.settle(generation, Instant::now());
        let mut coordinator = self.cleanup.coordinator().borrow_mut();
        if let Some(terminal) = coordinator.take_appkit_terminal(generation) {
            return Some(terminal);
        }
        if let ShutdownPhase::Waiting {
            generation: waiting_generation,
            deadline,
            ..
        } = coordinator.phase()
            && waiting_generation == generation
        {
            let remaining = deadline
                .saturating_duration_since(Instant::now())
                .max(Duration::from_millis(1));
            drop(coordinator);
            (self.schedule_wake)(remaining);
            return None;
        }
        coordinator.clear_appkit_reply(generation);
        Some(false)
    }
}

extern "C" fn termination_request() -> i32 {
    HOOK.with(|slot| {
        slot.borrow_mut()
            .as_mut()
            .map_or(TerminationDecision::Cancel, Hook::request)
            .code()
    })
}

extern "C" fn termination_wake() {
    let action = HOOK.with(|slot| {
        slot.borrow_mut()
            .as_mut()
            .and_then(|hook| hook.wake().map(|terminal| (hook.reply.clone(), terminal)))
    });
    if let Some((reply, terminal)) = action {
        reply(terminal);
    }
}

#[cfg(test)]
#[path = "native_termination_tests.rs"]
mod tests;
