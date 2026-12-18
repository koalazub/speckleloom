use crate::{
    native_event_job::{
        NativeEventJobManager, NativeEventJobSnapshot, NativeEventJobStatus,
        NativeEventJobSubscription,
    },
    process_supervisor::{Phase, Snapshot, SnapshotSubscription, Supervisor},
    wait_for_owned_jobs_with_subscription,
};

fn lock_diagnostics(
    diagnostics: &Mutex<Vec<ShutdownDiagnostic>>,
) -> MutexGuard<'_, Vec<ShutdownDiagnostic>> {
    match diagnostics.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            eprintln!("native shutdown diagnostics lock was poisoned: {poisoned}");
            poisoned.into_inner()
        }
    }
}
use gpui::{BackgroundExecutor, Task};
use std::{
    cell::RefCell,
    fmt::{Display, Formatter},
    rc::Rc,
    sync::{Arc, Mutex, MutexGuard, mpsc},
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

    fn terminal(self) -> bool {
        matches!(self, Self::Approved)
    }

    fn rejection(self) -> Option<ShutdownRejection> {
        match self {
            Self::Approved => None,
            Self::Rejected(reason) => Some(reason),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct ShutdownGeneration(u64);

impl ShutdownGeneration {
    const INITIAL: Self = Self(0);

    fn get(self) -> u64 {
        self.0
    }

    fn checked_next(self) -> Option<Self> {
        self.0.checked_add(1).map(Self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ShutdownDiagnostic {
    GenerationExhausted,
    JobCancellationFailed(String),
    CleanupIncomplete {
        intent: ShutdownIntent,
    },
    CaptureFailure {
        intent: ShutdownIntent,
        message: String,
        session_errors: Vec<String>,
        stderr: String,
    },
    JobFailure {
        intent: ShutdownIntent,
        status: String,
        diagnostics: String,
    },
    AppKitReplyFailed(i32),
    AppKitWakeFailed(i32),
}

impl Display for ShutdownDiagnostic {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::GenerationExhausted => {
                formatter.write_str("native shutdown generation space is exhausted")
            }
            Self::JobCancellationFailed(error) => {
                write!(
                    formatter,
                    "Native shutdown could not request job cancellation: {error}"
                )
            }
            Self::CleanupIncomplete { intent } => write!(
                formatter,
                "Native {} cancelled: owned cleanup did not finish within its deadline",
                intent.label()
            ),
            Self::CaptureFailure {
                intent,
                message,
                session_errors,
                stderr,
            } => {
                write!(
                    formatter,
                    "Native {} retained capture failure: {message}",
                    intent.label()
                )?;
                for diagnostic in session_errors {
                    write!(formatter, "\n{diagnostic}")?;
                }
                if !stderr.is_empty() {
                    write!(formatter, "\n{stderr}")?;
                }
                Ok(())
            }
            Self::JobFailure {
                intent,
                status,
                diagnostics,
            } => write!(
                formatter,
                "Native {} retained job failure: {status}\n{diagnostics}",
                intent.label()
            ),
            Self::AppKitReplyFailed(status) => {
                write!(
                    formatter,
                    "Native Quit could not reply to AppKit: status {status}"
                )
            }
            Self::AppKitWakeFailed(status) => write!(
                formatter,
                "Native Quit could not schedule its AppKit deadline: status {status}"
            ),
        }
    }
}

impl std::error::Error for ShutdownDiagnostic {}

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ShutdownRequest {
    intent: ShutdownIntent,
    generation: ShutdownGeneration,
    deadline: Instant,
}

impl ShutdownRequest {
    fn settlement(self, outcome: ShutdownOutcome) -> ShutdownSettlement {
        ShutdownSettlement {
            intent: self.intent,
            generation: self.generation.get(),
            outcome,
        }
    }

    fn escalate(&mut self, intent: ShutdownIntent) {
        if intent == ShutdownIntent::QuitApplication {
            self.intent = ShutdownIntent::QuitApplication;
        }
    }
}

enum ShutdownMachine {
    Idle,
    Requested {
        request: ShutdownRequest,
    },
    Waiting {
        request: ShutdownRequest,
        subscription: SnapshotSubscription,
        task: Option<Task<()>>,
    },
    AwaitingReply {
        request: ShutdownRequest,
        subscription: SnapshotSubscription,
        task: Option<Task<()>>,
    },
    ReplyPending {
        request: ShutdownRequest,
        outcome: ShutdownOutcome,
    },
    Approved {
        intent: ShutdownIntent,
        generation: ShutdownGeneration,
    },
    Rejected {
        intent: ShutdownIntent,
        generation: ShutdownGeneration,
        reason: ShutdownRejection,
    },
}

impl ShutdownMachine {
    fn last_generation(&self) -> ShutdownGeneration {
        match self {
            Self::Idle => ShutdownGeneration::INITIAL,
            Self::Requested { request }
            | Self::Waiting { request, .. }
            | Self::AwaitingReply { request, .. }
            | Self::ReplyPending { request, .. } => request.generation,
            Self::Approved { generation, .. } | Self::Rejected { generation, .. } => *generation,
        }
    }

    fn phase(&self) -> ShutdownPhase {
        match self {
            Self::Idle => ShutdownPhase::Idle,
            Self::Requested { request } => ShutdownPhase::Requested {
                intent: request.intent,
                generation: request.generation.get(),
                deadline: request.deadline,
            },
            Self::Waiting { request, .. } | Self::AwaitingReply { request, .. } => {
                ShutdownPhase::Waiting {
                    intent: request.intent,
                    generation: request.generation.get(),
                    deadline: request.deadline,
                }
            }
            Self::ReplyPending { request, outcome } => match outcome.rejection() {
                Some(reason) => ShutdownPhase::Rejected {
                    intent: request.intent,
                    generation: request.generation.get(),
                    reason,
                },
                None => ShutdownPhase::Approved {
                    intent: request.intent,
                    generation: request.generation.get(),
                },
            },
            Self::Approved { intent, generation } => ShutdownPhase::Approved {
                intent: *intent,
                generation: generation.get(),
            },
            Self::Rejected {
                intent,
                generation,
                reason,
            } => ShutdownPhase::Rejected {
                intent: *intent,
                generation: generation.get(),
                reason: *reason,
            },
        }
    }
}

struct RecordedCompletion {
    generation: ShutdownGeneration,
    result: CleanupResult,
}

struct CompletionSink {
    sender: mpsc::Sender<RecordedCompletion>,
}

impl CompletionSink {
    fn record(&self, generation: ShutdownGeneration, result: CleanupResult) {
        if self
            .sender
            .send(RecordedCompletion { generation, result })
            .is_err()
        {
            eprintln!("native shutdown completion receiver was dropped");
        }
    }
}

pub(crate) struct ShutdownCoordinator {
    machine: ShutdownMachine,
    completion_sender: mpsc::Sender<RecordedCompletion>,
    completion_receiver: mpsc::Receiver<RecordedCompletion>,
    local_completions: Vec<RecordedCompletion>,
    diagnostics: Arc<Mutex<Vec<ShutdownDiagnostic>>>,
}

impl Default for ShutdownCoordinator {
    fn default() -> Self {
        let (completion_sender, completion_receiver) = mpsc::channel();
        Self {
            machine: ShutdownMachine::Idle,
            completion_sender,
            completion_receiver,
            local_completions: Vec::new(),
            diagnostics: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl ShutdownCoordinator {
    pub(crate) fn phase(&self) -> ShutdownPhase {
        self.machine.phase()
    }

    pub(crate) fn blocks_actions(&self) -> bool {
        !matches!(
            self.phase(),
            ShutdownPhase::Idle | ShutdownPhase::Rejected { .. }
        )
    }

    pub(crate) fn appkit_reply_pending(&self) -> bool {
        matches!(
            &self.machine,
            ShutdownMachine::AwaitingReply { .. } | ShutdownMachine::ReplyPending { .. }
        )
    }

    pub(crate) fn action(&self) -> ShutdownAction {
        match &self.machine {
            ShutdownMachine::Idle | ShutdownMachine::Rejected { .. } => ShutdownAction::None,
            ShutdownMachine::Requested { .. } | ShutdownMachine::Waiting { .. } => {
                ShutdownAction::Wait
            }
            ShutdownMachine::AwaitingReply { .. } => ShutdownAction::Wait,
            ShutdownMachine::ReplyPending { outcome, .. } => {
                ShutdownAction::ReplyToAppKit(outcome.terminal())
            }
            ShutdownMachine::Approved { intent, .. } => match intent {
                ShutdownIntent::CloseWindow => ShutdownAction::RemoveWindow,
                ShutdownIntent::QuitApplication => ShutdownAction::QuitApplication,
            },
        }
    }

    #[cfg(test)]
    fn diagnostics(&self) -> Vec<ShutdownDiagnostic> {
        lock_diagnostics(&self.diagnostics).clone()
    }

    fn diagnostics_sink(&self) -> Arc<Mutex<Vec<ShutdownDiagnostic>>> {
        Arc::clone(&self.diagnostics)
    }

    fn record_diagnostic(&self, diagnostic: ShutdownDiagnostic) {
        lock_diagnostics(&self.diagnostics).push(diagnostic);
    }

    fn clear_diagnostics(&self) {
        lock_diagnostics(&self.diagnostics).clear();
    }

    #[cfg(test)]
    fn has_wait_resources(&self) -> bool {
        matches!(
            &self.machine,
            ShutdownMachine::Waiting { .. } | ShutdownMachine::AwaitingReply { .. }
        )
    }

    fn submit(
        &mut self,
        intent: ShutdownIntent,
        deadline: Instant,
    ) -> Result<ShutdownAdmission, ShutdownDiagnostic> {
        let state = std::mem::replace(&mut self.machine, ShutdownMachine::Idle);
        match state {
            state @ ShutdownMachine::Idle => {
                self.begin_new(state, ShutdownGeneration::INITIAL, intent, deadline)
            }
            state @ ShutdownMachine::Rejected { .. } => {
                let previous = state.last_generation();
                self.begin_new(state, previous, intent, deadline)
            }
            ShutdownMachine::Requested { mut request } => {
                request.escalate(intent);
                let generation = request.generation.get();
                self.machine = ShutdownMachine::Requested { request };
                Ok(ShutdownAdmission::Waiting { generation })
            }
            ShutdownMachine::Waiting {
                mut request,
                subscription,
                task,
            } => {
                request.escalate(intent);
                let generation = request.generation.get();
                self.machine = ShutdownMachine::Waiting {
                    request,
                    subscription,
                    task,
                };
                Ok(ShutdownAdmission::Waiting { generation })
            }
            ShutdownMachine::AwaitingReply {
                mut request,
                subscription,
                task,
            } => {
                request.escalate(intent);
                let generation = request.generation.get();
                self.machine = ShutdownMachine::AwaitingReply {
                    request,
                    subscription,
                    task,
                };
                Ok(ShutdownAdmission::Waiting { generation })
            }
            ShutdownMachine::ReplyPending { request, outcome } => match outcome {
                ShutdownOutcome::Approved => {
                    let mut request = request;
                    request.escalate(intent);
                    self.machine = ShutdownMachine::ReplyPending { request, outcome };
                    Ok(ShutdownAdmission::Approved)
                }
                ShutdownOutcome::Rejected(_) => {
                    let previous = request.generation;
                    self.begin_new(
                        ShutdownMachine::ReplyPending { request, outcome },
                        previous,
                        intent,
                        deadline,
                    )
                }
            },
            ShutdownMachine::Approved {
                intent: current_intent,
                generation,
            } => {
                let intent = if intent == ShutdownIntent::QuitApplication {
                    ShutdownIntent::QuitApplication
                } else {
                    current_intent
                };
                self.machine = ShutdownMachine::Approved { intent, generation };
                Ok(ShutdownAdmission::Approved)
            }
        }
    }

    fn begin_new(
        &mut self,
        restore: ShutdownMachine,
        previous: ShutdownGeneration,
        intent: ShutdownIntent,
        deadline: Instant,
    ) -> Result<ShutdownAdmission, ShutdownDiagnostic> {
        let Some(generation) = previous.checked_next() else {
            self.machine = restore;
            return Err(ShutdownDiagnostic::GenerationExhausted);
        };
        self.machine = ShutdownMachine::Requested {
            request: ShutdownRequest {
                intent,
                generation,
                deadline,
            },
        };
        self.local_completions
            .retain(|completion| completion.generation >= generation);
        self.clear_diagnostics();
        Ok(ShutdownAdmission::Begin {
            generation: generation.get(),
            deadline,
        })
    }

    fn begin_wait(&mut self, generation: u64, subscription: SnapshotSubscription) {
        let matches_generation = matches!(
            &self.machine,
            ShutdownMachine::Requested { request } if request.generation.get() == generation
        );
        let state = std::mem::replace(&mut self.machine, ShutdownMachine::Idle);
        match (state, matches_generation) {
            (ShutdownMachine::Requested { request }, true) => {
                self.machine = ShutdownMachine::Waiting {
                    request,
                    subscription,
                    task: None,
                };
            }
            (other, _) => self.machine = other,
        }
    }

    pub(crate) fn store_task(&mut self, task: Task<()>) {
        match &mut self.machine {
            ShutdownMachine::Waiting { task: slot, .. }
            | ShutdownMachine::AwaitingReply { task: slot, .. } => *slot = Some(task),
            ShutdownMachine::Idle
            | ShutdownMachine::Requested { .. }
            | ShutdownMachine::ReplyPending { .. }
            | ShutdownMachine::Approved { .. }
            | ShutdownMachine::Rejected { .. } => {}
        }
    }

    fn completion_sink(&self) -> CompletionSink {
        CompletionSink {
            sender: self.completion_sender.clone(),
        }
    }

    #[cfg(test)]
    fn record_completion(&self, generation: u64, result: CleanupResult) {
        self.completion_sink()
            .record(ShutdownGeneration(generation), result);
    }

    fn record_local_completion(&mut self, generation: ShutdownGeneration, result: CleanupResult) {
        self.local_completions
            .push(RecordedCompletion { generation, result });
    }

    fn drain_completions(&mut self) {
        while let Ok(completion) = self.completion_receiver.try_recv() {
            self.local_completions.push(completion);
        }
    }

    fn has_completion(&mut self, generation: u64) -> bool {
        self.drain_completions();
        let generation = ShutdownGeneration(generation);
        self.local_completions
            .iter()
            .any(|completion| completion.generation == generation)
    }

    fn settle_completion(&mut self, result: &CleanupResult) -> Option<ShutdownSettlement> {
        let outcome = if result.terminal {
            ShutdownOutcome::Approved
        } else {
            ShutdownOutcome::Rejected(ShutdownRejection::CleanupIncomplete)
        };
        let state = std::mem::replace(&mut self.machine, ShutdownMachine::Idle);
        match state {
            ShutdownMachine::Waiting { request, .. } => {
                let settlement = request.settlement(outcome);
                self.commit_settlement(request, outcome);
                Some(settlement)
            }
            ShutdownMachine::AwaitingReply { request, .. } => {
                let settlement = request.settlement(outcome);
                self.machine = ShutdownMachine::ReplyPending { request, outcome };
                Some(settlement)
            }
            other => {
                self.machine = other;
                None
            }
        }
    }

    fn commit_settlement(&mut self, request: ShutdownRequest, outcome: ShutdownOutcome) {
        self.machine = match outcome.rejection() {
            Some(reason) => ShutdownMachine::Rejected {
                intent: request.intent,
                generation: request.generation,
                reason,
            },
            None => ShutdownMachine::Approved {
                intent: request.intent,
                generation: request.generation,
            },
        };
    }

    fn settle_deadline(&mut self, now: Instant) -> Option<ShutdownSettlement> {
        let expired = match &self.machine {
            ShutdownMachine::Waiting { request, .. }
            | ShutdownMachine::AwaitingReply { request, .. } => now >= request.deadline,
            ShutdownMachine::Idle
            | ShutdownMachine::Requested { .. }
            | ShutdownMachine::ReplyPending { .. }
            | ShutdownMachine::Approved { .. }
            | ShutdownMachine::Rejected { .. } => false,
        };
        if !expired {
            return None;
        }
        let outcome = ShutdownOutcome::Rejected(ShutdownRejection::DeadlineExpired);
        let state = std::mem::replace(&mut self.machine, ShutdownMachine::Idle);
        match state {
            ShutdownMachine::Waiting { request, .. } => {
                let settlement = request.settlement(outcome);
                self.commit_settlement(request, outcome);
                Some(settlement)
            }
            ShutdownMachine::AwaitingReply { request, .. } => {
                let settlement = request.settlement(outcome);
                self.machine = ShutdownMachine::ReplyPending { request, outcome };
                Some(settlement)
            }
            other => {
                self.machine = other;
                None
            }
        }
    }

    fn poll(
        &mut self,
        generation: u64,
        now: Instant,
    ) -> Option<(ShutdownSettlement, Option<CleanupResult>)> {
        self.drain_completions();
        let generation = ShutdownGeneration(generation);
        let position = self
            .local_completions
            .iter()
            .position(|completion| completion.generation == generation);
        if let Some(index) = position {
            let completion = self.local_completions.remove(index);
            let active_generation = self.machine.last_generation();
            self.local_completions
                .retain(|completion| completion.generation >= active_generation);
            if let Some(settlement) = self.settle_completion(&completion.result) {
                return Some((settlement, Some(completion.result)));
            }
            return None;
        }
        self.settle_deadline(now)
            .map(|settlement| (settlement, None))
    }

    fn expire(&mut self, now: Instant) -> Option<ShutdownSettlement> {
        self.drain_completions();
        self.settle_deadline(now)
    }

    fn await_appkit_reply(&mut self, generation: u64) {
        let matches_generation = matches!(
            &self.machine,
            ShutdownMachine::Waiting { request, .. } if request.generation.get() == generation
        );
        let state = std::mem::replace(&mut self.machine, ShutdownMachine::Idle);
        self.machine = match (state, matches_generation) {
            (
                ShutdownMachine::Waiting {
                    request,
                    subscription,
                    task,
                },
                true,
            ) => ShutdownMachine::AwaitingReply {
                request,
                subscription,
                task,
            },
            (other, _) => other,
        };
    }

    fn appkit_reply_generation(&self) -> Option<u64> {
        match &self.machine {
            ShutdownMachine::AwaitingReply { request, .. }
            | ShutdownMachine::ReplyPending { request, .. } => Some(request.generation.get()),
            ShutdownMachine::Idle
            | ShutdownMachine::Requested { .. }
            | ShutdownMachine::Waiting { .. }
            | ShutdownMachine::Approved { .. }
            | ShutdownMachine::Rejected { .. } => None,
        }
    }

    fn take_appkit_terminal(&mut self, generation: u64) -> Option<bool> {
        let matches_generation = matches!(
            &self.machine,
            ShutdownMachine::ReplyPending { request, .. }
                if request.generation.get() == generation
        );
        let state = std::mem::replace(&mut self.machine, ShutdownMachine::Idle);
        match (state, matches_generation) {
            (ShutdownMachine::ReplyPending { request, outcome }, true) => {
                self.commit_settlement(request, outcome);
                Some(outcome.terminal())
            }
            (other, _) => {
                self.machine = other;
                None
            }
        }
    }

    fn clear_appkit_reply(&mut self, generation: u64) {
        let matches_generation = matches!(
            &self.machine,
            ShutdownMachine::AwaitingReply { request, .. }
                if request.generation.get() == generation
        );
        let state = std::mem::replace(&mut self.machine, ShutdownMachine::Idle);
        self.machine = match (state, matches_generation) {
            (
                ShutdownMachine::AwaitingReply {
                    request,
                    subscription,
                    task,
                },
                true,
            ) => ShutdownMachine::Waiting {
                request,
                subscription,
                task,
            },
            (other, _) => other,
        };
    }

    #[cfg(test)]
    fn force_waiting_deadline(&mut self, deadline: Instant) -> Option<u64> {
        match &mut self.machine {
            ShutdownMachine::Waiting { request, .. }
            | ShutdownMachine::AwaitingReply { request, .. } => {
                request.deadline = deadline;
                Some(request.generation.get())
            }
            ShutdownMachine::Idle
            | ShutdownMachine::Requested { .. }
            | ShutdownMachine::ReplyPending { .. }
            | ShutdownMachine::Approved { .. }
            | ShutdownMachine::Rejected { .. } => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn force_requested_for_test(&mut self, intent: ShutdownIntent) {
        let generation = match self.machine.last_generation().checked_next() {
            Some(generation) => generation,
            None => ShutdownGeneration(u64::MAX),
        };
        self.machine = ShutdownMachine::Requested {
            request: ShutdownRequest {
                intent,
                generation,
                deadline: Instant::now() + WINDOW_CLOSE_TIMEOUT,
            },
        };
    }

    #[cfg(test)]
    fn force_rejected_generation_for_test(&mut self, generation: u64) {
        self.machine = ShutdownMachine::Rejected {
            intent: ShutdownIntent::CloseWindow,
            generation: ShutdownGeneration(generation),
            reason: ShutdownRejection::DeadlineExpired,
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
    generation: ShutdownGeneration,
    timeout: Duration,
    supervisor: Supervisor,
    subscription: SnapshotSubscription,
    jobs: NativeEventJobManager,
    job_subscription: NativeEventJobSubscription,
    completion: CompletionSink,
}

impl ShutdownWait {
    pub(crate) fn generation(&self) -> u64 {
        self.generation.get()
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
        let submission = self.coordinator.borrow_mut().submit(intent, now + timeout);
        let admission = match submission {
            Ok(admission) => admission,
            Err(diagnostic) => {
                self.coordinator.borrow().record_diagnostic(diagnostic);
                return ShutdownStart::AlreadySettled;
            }
        };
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
                        .borrow_mut()
                        .record_local_completion(ShutdownGeneration(generation), result);
                    return ShutdownStart::Immediate { generation };
                }
                self.supervisor.stop();
                if let Err(error) = self.jobs.cancel() {
                    self.coordinator
                        .borrow()
                        .record_diagnostic(ShutdownDiagnostic::JobCancellationFailed(error));
                }
                let completion = self.coordinator.borrow().completion_sink();
                ShutdownStart::Wait(Box::new(ShutdownWait {
                    generation: ShutdownGeneration(generation),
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
        let result = match completion {
            Some(completion) => completion,
            None => CleanupResult::new(&self.supervisor, &self.jobs, false),
        };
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
        let mut diagnostics = Vec::new();
        if !result.terminal {
            self.jobs.set_admission_suspended(false);
            diagnostics.push(ShutdownDiagnostic::CleanupIncomplete { intent });
        }
        if result.capture.phase == Phase::Error {
            diagnostics.push(ShutdownDiagnostic::CaptureFailure {
                intent,
                message: result.capture.message.clone(),
                session_errors: result
                    .capture
                    .session_errors
                    .iter()
                    .map(|diagnostic| diagnostic.copy_text())
                    .collect(),
                stderr: result.capture.stderr.clone(),
            });
        }
        if matches!(result.job.status, NativeEventJobStatus::Failed { .. }) {
            diagnostics.push(ShutdownDiagnostic::JobFailure {
                intent,
                status: format!("{:?}", result.job.status),
                diagnostics: result.job.diagnostics.clone(),
            });
        }
        let coordinator = self.coordinator.borrow();
        for diagnostic in diagnostics {
            coordinator.record_diagnostic(diagnostic);
        }
    }
}

type ReplyFn = Arc<dyn Fn(bool) -> Result<(), ShutdownDiagnostic> + Send + Sync>;
type WakeFn = Arc<dyn Fn(Duration) -> Result<(), ShutdownDiagnostic> + Send + Sync>;

struct Hook {
    cleanup: ShutdownCleanup,
    executor: BackgroundExecutor,
    reply: ReplyFn,
    schedule_wake: WakeFn,
}

thread_local! {
    static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
}

fn reply_to_appkit(terminal: bool) -> Result<(), ShutdownDiagnostic> {
    let status = unsafe {
        prophesee_appkit_reply_termination(if terminal {
            appkit_contract::TERMINATION_APPROVE
        } else {
            appkit_contract::TERMINATION_CANCEL
        })
    };
    if status == appkit_contract::REPLY_REPLIED {
        Ok(())
    } else {
        Err(ShutdownDiagnostic::AppKitReplyFailed(status))
    }
}

fn schedule_appkit_wake(delay: Duration) -> Result<(), ShutdownDiagnostic> {
    let millis = match u64::try_from(delay.as_millis()) {
        Ok(millis) => millis,
        Err(_) => u64::MAX,
    };
    let status = unsafe { prophesee_appkit_schedule_termination_wake(millis) };
    if status == appkit_contract::WAKE_SCHEDULED {
        Ok(())
    } else {
        Err(ShutdownDiagnostic::AppKitWakeFailed(status))
    }
}

fn record_hook_diagnostic(
    sink: &Arc<Mutex<Vec<ShutdownDiagnostic>>>,
    result: Result<(), ShutdownDiagnostic>,
) {
    if let Err(diagnostic) = result {
        lock_diagnostics(sink).push(diagnostic);
    }
}

pub(crate) fn wake_termination_hook() {
    let pending = HOOK.with(|slot| {
        let Ok(slot) = slot.try_borrow() else {
            return None;
        };
        let hook = slot.as_ref()?;
        let Ok(coordinator) = hook.cleanup.coordinator().try_borrow() else {
            return None;
        };
        if !coordinator.appkit_reply_pending() {
            return None;
        }
        let sink = coordinator.diagnostics_sink();
        drop(coordinator);
        Some((sink, (hook.schedule_wake)(Duration::ZERO)))
    });
    if let Some((sink, result)) = pending {
        record_hook_diagnostic(&sink, result);
    }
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
                drop(self.cleanup.expire(now));
                let coordinator = self.cleanup.coordinator().borrow();
                let pending = coordinator.appkit_reply_pending();
                let sink = coordinator.diagnostics_sink();
                drop(coordinator);
                if pending {
                    record_hook_diagnostic(&sink, (self.schedule_wake)(Duration::ZERO));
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
                let sink = self.cleanup.coordinator().borrow().diagnostics_sink();
                record_hook_diagnostic(&sink, (self.schedule_wake)(TERMINATION_FALLBACK));
                let executor = self.executor.clone();
                let schedule_wake = self.schedule_wake.clone();
                let task_sink = Arc::clone(&sink);
                let task = self.executor.spawn(async move {
                    wait.wait(&executor).await;
                    record_hook_diagnostic(&task_sink, (schedule_wake)(Duration::ZERO));
                });
                self.cleanup.coordinator().borrow_mut().store_task(task);
                TerminationDecision::Defer
            }
            ShutdownStart::Deferred { generation } => {
                let (already_awaiting, already_completed) = {
                    let mut coordinator = self.cleanup.coordinator().borrow_mut();
                    (
                        coordinator.appkit_reply_generation() == Some(generation),
                        coordinator.has_completion(generation),
                    )
                };
                self.cleanup
                    .coordinator()
                    .borrow_mut()
                    .await_appkit_reply(generation);
                let sink = self.cleanup.coordinator().borrow().diagnostics_sink();
                if already_completed {
                    record_hook_diagnostic(&sink, (self.schedule_wake)(Duration::ZERO));
                } else if !already_awaiting {
                    record_hook_diagnostic(&sink, (self.schedule_wake)(TERMINATION_FALLBACK));
                }
                TerminationDecision::Defer
            }
            ShutdownStart::Immediate { generation } => {
                self.cleanup
                    .coordinator()
                    .borrow_mut()
                    .await_appkit_reply(generation);
                let sink = self.cleanup.coordinator().borrow().diagnostics_sink();
                record_hook_diagnostic(&sink, (self.schedule_wake)(Duration::ZERO));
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
        drop(self.cleanup.settle(generation, Instant::now()));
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
            let sink = coordinator.diagnostics_sink();
            drop(coordinator);
            record_hook_diagnostic(&sink, (self.schedule_wake)(remaining));
            return None;
        }
        coordinator.clear_appkit_reply(generation);
        Some(false)
    }
}

extern "C" fn termination_request() -> i32 {
    HOOK.with(|slot| {
        let Ok(mut slot) = slot.try_borrow_mut() else {
            return TerminationDecision::Cancel.code();
        };
        slot.as_mut()
            .map_or(TerminationDecision::Cancel, Hook::request)
            .code()
    })
}

extern "C" fn termination_wake() {
    let action = HOOK.with(|slot| {
        let Ok(mut slot) = slot.try_borrow_mut() else {
            return None;
        };
        slot.as_mut().and_then(|hook| {
            hook.wake().map(|terminal| {
                let sink = hook.cleanup.coordinator().borrow().diagnostics_sink();
                (hook.reply.clone(), terminal, sink)
            })
        })
    });
    if let Some((reply, terminal, sink)) = action {
        record_hook_diagnostic(&sink, reply(terminal));
    }
}

#[cfg(test)]
#[path = "native_termination_tests.rs"]
mod tests;
