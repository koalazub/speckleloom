use crate::{
    native_event_job::{
        NativeEventJobManager, NativeEventJobSnapshot, NativeEventJobStatus,
        NativeEventJobSubscription,
    },
    process_supervisor::{Phase, Snapshot, SnapshotSubscription, Supervisor},
};
use std::{
    fmt::{Display, Formatter},
    future::Future,
    sync::{Arc, Mutex, MutexGuard, mpsc},
    task::{Context, Poll, Wake, Waker},
    thread,
    time::{Duration, Instant},
};

pub(crate) const WINDOW_CLOSE_TIMEOUT: Duration = Duration::from_secs(8);
pub(crate) const WINDOW_SHOULD_CLOSE_TIMEOUT: Duration = Duration::from_secs(6);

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
    CompleteDeferredRequest(bool),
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
    },
    AwaitingDeferred {
        request: ShutdownRequest,
        subscription: SnapshotSubscription,
    },
    DeferredPending {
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
            | Self::AwaitingDeferred { request, .. }
            | Self::DeferredPending { request, .. } => request.generation,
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
            Self::Waiting { request, .. } | Self::AwaitingDeferred { request, .. } => {
                ShutdownPhase::Waiting {
                    intent: request.intent,
                    generation: request.generation.get(),
                    deadline: request.deadline,
                }
            }
            Self::DeferredPending { request, outcome } => match outcome.rejection() {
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

    pub(crate) fn deferred_pending(&self) -> bool {
        matches!(
            &self.machine,
            ShutdownMachine::AwaitingDeferred { .. } | ShutdownMachine::DeferredPending { .. }
        )
    }

    pub(crate) fn action(&self) -> ShutdownAction {
        match &self.machine {
            ShutdownMachine::Idle | ShutdownMachine::Rejected { .. } => ShutdownAction::None,
            ShutdownMachine::Requested { .. } | ShutdownMachine::Waiting { .. } => {
                ShutdownAction::Wait
            }
            ShutdownMachine::AwaitingDeferred { .. } => ShutdownAction::Wait,
            ShutdownMachine::DeferredPending { outcome, .. } => {
                ShutdownAction::CompleteDeferredRequest(outcome.terminal())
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
            ShutdownMachine::Waiting { .. } | ShutdownMachine::AwaitingDeferred { .. }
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
            } => {
                request.escalate(intent);
                let generation = request.generation.get();
                self.machine = ShutdownMachine::Waiting {
                    request,
                    subscription,
                };
                Ok(ShutdownAdmission::Waiting { generation })
            }
            ShutdownMachine::AwaitingDeferred {
                mut request,
                subscription,
            } => {
                request.escalate(intent);
                let generation = request.generation.get();
                self.machine = ShutdownMachine::AwaitingDeferred {
                    request,
                    subscription,
                };
                Ok(ShutdownAdmission::Waiting { generation })
            }
            ShutdownMachine::DeferredPending { request, outcome } => match outcome {
                ShutdownOutcome::Approved => {
                    let mut request = request;
                    request.escalate(intent);
                    self.machine = ShutdownMachine::DeferredPending { request, outcome };
                    Ok(ShutdownAdmission::Approved)
                }
                ShutdownOutcome::Rejected(_) => {
                    let previous = request.generation;
                    self.begin_new(
                        ShutdownMachine::DeferredPending { request, outcome },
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
                };
            }
            (other, _) => self.machine = other,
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
            ShutdownMachine::AwaitingDeferred { request, .. } => {
                let settlement = request.settlement(outcome);
                self.machine = ShutdownMachine::DeferredPending { request, outcome };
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
            | ShutdownMachine::AwaitingDeferred { request, .. } => now >= request.deadline,
            ShutdownMachine::Idle
            | ShutdownMachine::Requested { .. }
            | ShutdownMachine::DeferredPending { .. }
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
            ShutdownMachine::AwaitingDeferred { request, .. } => {
                let settlement = request.settlement(outcome);
                self.machine = ShutdownMachine::DeferredPending { request, outcome };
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

    pub(crate) fn await_deferred_request(&mut self, generation: u64) {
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
                },
                true,
            ) => ShutdownMachine::AwaitingDeferred {
                request,
                subscription,
            },
            (other, _) => other,
        };
    }

    pub(crate) fn deferred_generation(&self) -> Option<u64> {
        match &self.machine {
            ShutdownMachine::AwaitingDeferred { request, .. }
            | ShutdownMachine::DeferredPending { request, .. } => Some(request.generation.get()),
            ShutdownMachine::Idle
            | ShutdownMachine::Requested { .. }
            | ShutdownMachine::Waiting { .. }
            | ShutdownMachine::Approved { .. }
            | ShutdownMachine::Rejected { .. } => None,
        }
    }

    pub(crate) fn take_deferred_terminal(&mut self, generation: u64) -> Option<bool> {
        let matches_generation = matches!(
            &self.machine,
            ShutdownMachine::DeferredPending { request, .. }
                if request.generation.get() == generation
        );
        let state = std::mem::replace(&mut self.machine, ShutdownMachine::Idle);
        match (state, matches_generation) {
            (ShutdownMachine::DeferredPending { request, outcome }, true) => {
                self.commit_settlement(request, outcome);
                Some(outcome.terminal())
            }
            (other, _) => {
                self.machine = other;
                None
            }
        }
    }

    pub(crate) fn clear_deferred_request(&mut self, generation: u64) {
        let matches_generation = matches!(
            &self.machine,
            ShutdownMachine::AwaitingDeferred { request, .. }
                if request.generation.get() == generation
        );
        let state = std::mem::replace(&mut self.machine, ShutdownMachine::Idle);
        self.machine = match (state, matches_generation) {
            (
                ShutdownMachine::AwaitingDeferred {
                    request,
                    subscription,
                },
                true,
            ) => ShutdownMachine::Waiting {
                request,
                subscription,
            },
            (other, _) => other,
        };
    }

    #[cfg(test)]
    fn force_waiting_deadline(&mut self, deadline: Instant) -> Option<u64> {
        match &mut self.machine {
            ShutdownMachine::Waiting { request, .. }
            | ShutdownMachine::AwaitingDeferred { request, .. } => {
                request.deadline = deadline;
                Some(request.generation.get())
            }
            ShutdownMachine::Idle
            | ShutdownMachine::Requested { .. }
            | ShutdownMachine::DeferredPending { .. }
            | ShutdownMachine::Approved { .. }
            | ShutdownMachine::Rejected { .. } => None,
        }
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

struct ThreadWake(thread::Thread);

impl Wake for ThreadWake {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.unpark();
    }
}

fn wait_for_owned_jobs_blocking(
    supervisor: &Supervisor,
    subscription: &SnapshotSubscription,
    jobs: &NativeEventJobManager,
    job_subscription: &mut NativeEventJobSubscription,
    timeout: Duration,
) -> bool {
    let deadline = Instant::now() + timeout;
    let waker = Waker::from(Arc::new(ThreadWake(thread::current())));
    let mut context = Context::from_waker(&waker);
    let mut capture_open = true;
    let mut job_open = true;
    loop {
        let capture_active = supervisor.snapshot_shared().phase.is_active();
        let job_active = jobs.snapshot().status.is_active();
        if !capture_active && !job_active {
            return true;
        }
        if !capture_open && !job_open {
            return false;
        }
        if Instant::now() >= deadline {
            return !supervisor.snapshot_shared().phase.is_active()
                && !jobs.snapshot().status.is_active();
        }
        let mut capture_changed = capture_open.then(|| Box::pin(subscription.changed()));
        let mut job_changed = job_open.then(|| Box::pin(job_subscription.changed()));
        let mut progressed = false;
        if let Some(future) = capture_changed.as_mut()
            && let Poll::Ready(changed) = future.as_mut().poll(&mut context)
        {
            if !changed {
                capture_open = false;
            }
            progressed = true;
        }
        if let Some(future) = job_changed.as_mut()
            && let Poll::Ready(changed) = future.as_mut().poll(&mut context)
        {
            if !changed {
                job_open = false;
            }
            progressed = true;
        }
        if progressed {
            continue;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            continue;
        }
        thread::park_timeout(remaining);
    }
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

    pub(crate) fn wait_blocking(mut self) {
        let terminal = wait_for_owned_jobs_blocking(
            &self.supervisor,
            &self.subscription,
            &self.jobs,
            &mut self.job_subscription,
            self.timeout,
        );
        let result = CleanupResult::new(&self.supervisor, &self.jobs, terminal);
        self.completion.record(self.generation, result);
    }

    pub(crate) fn spawn<F>(self, wake: F) -> std::io::Result<thread::JoinHandle<()>>
    where
        F: Fn() + Send + Sync + 'static,
    {
        thread::Builder::new()
            .name("prophesee-shutdown-wait".to_string())
            .spawn(move || {
                self.wait_blocking();
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| wake())).is_err() {
                    eprintln!("native shutdown wake callback panicked");
                }
            })
    }
}

#[derive(Clone)]
pub(crate) struct ShutdownCleanup {
    supervisor: Supervisor,
    jobs: NativeEventJobManager,
    coordinator: Arc<Mutex<ShutdownCoordinator>>,
}

impl ShutdownCleanup {
    pub(crate) fn new(
        supervisor: Supervisor,
        jobs: NativeEventJobManager,
        coordinator: Arc<Mutex<ShutdownCoordinator>>,
    ) -> Self {
        Self {
            supervisor,
            jobs,
            coordinator,
        }
    }

    pub(crate) fn coordinator(&self) -> &Arc<Mutex<ShutdownCoordinator>> {
        &self.coordinator
    }

    pub(crate) fn begin(
        &self,
        intent: ShutdownIntent,
        timeout: Duration,
        now: Instant,
    ) -> ShutdownStart {
        let submission = self.lock_coordinator().submit(intent, now + timeout);
        let admission = match submission {
            Ok(admission) => admission,
            Err(diagnostic) => {
                self.lock_coordinator().record_diagnostic(diagnostic);
                return ShutdownStart::AlreadySettled;
            }
        };
        match admission {
            ShutdownAdmission::Begin { generation, .. } => {
                self.jobs.set_admission_suspended(true);
                let subscription = self.supervisor.subscribe();
                let job_subscription = self.jobs.subscribe();
                self.lock_coordinator()
                    .begin_wait(generation, subscription.clone());
                let snapshot = self.supervisor.snapshot();
                if !snapshot.phase.is_active() && !self.jobs.snapshot().status.is_active() {
                    let result = CleanupResult::new(&self.supervisor, &self.jobs, true);
                    self.lock_coordinator()
                        .record_local_completion(ShutdownGeneration(generation), result);
                    return ShutdownStart::Immediate { generation };
                }
                self.supervisor.stop();
                if let Err(error) = self.jobs.cancel() {
                    self.lock_coordinator()
                        .record_diagnostic(ShutdownDiagnostic::JobCancellationFailed(error));
                }
                let completion = self.lock_coordinator().completion_sink();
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
        let (settlement, completion) = self.lock_coordinator().poll(generation, now)?;
        let result = match completion {
            Some(completion) => completion,
            None => CleanupResult::new(&self.supervisor, &self.jobs, false),
        };
        self.finish(settlement.intent, &result);
        Some(settlement)
    }

    pub(crate) fn expire(&self, now: Instant) -> Option<ShutdownSettlement> {
        let settlement = self.lock_coordinator().expire(now)?;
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
        let coordinator = self.lock_coordinator();
        for diagnostic in diagnostics {
            coordinator.record_diagnostic(diagnostic);
        }
    }

    fn lock_coordinator(&self) -> MutexGuard<'_, ShutdownCoordinator> {
        match self.coordinator.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                eprintln!("native shutdown coordinator lock was poisoned: {poisoned}");
                poisoned.into_inner()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_result(terminal: bool) -> CleanupResult {
        CleanupResult {
            terminal,
            capture: Snapshot::default(),
            job: NativeEventJobSnapshot::default(),
        }
    }

    #[test]
    fn shutdown_submission_escalates_window_close_to_quit_in_one_generation() {
        let mut coordinator = ShutdownCoordinator::default();
        let deadline = Instant::now() + WINDOW_CLOSE_TIMEOUT;
        assert_eq!(
            coordinator
                .submit(ShutdownIntent::CloseWindow, deadline)
                .expect("shutdown admission"),
            ShutdownAdmission::Begin {
                generation: 1,
                deadline
            }
        );
        coordinator.begin_wait(1, Supervisor::new().subscribe());
        assert!(matches!(
            coordinator.phase(),
            ShutdownPhase::Waiting {
                intent: ShutdownIntent::CloseWindow,
                generation: 1,
                deadline: waiting_deadline,
            } if waiting_deadline == deadline
        ));
        assert!(coordinator.blocks_actions());
        assert_eq!(coordinator.action(), ShutdownAction::Wait);

        assert_eq!(
            coordinator
                .submit(ShutdownIntent::QuitApplication, deadline)
                .expect("shutdown escalation"),
            ShutdownAdmission::Waiting { generation: 1 }
        );
        assert!(matches!(
            coordinator.phase(),
            ShutdownPhase::Waiting {
                intent: ShutdownIntent::QuitApplication,
                generation: 1,
                deadline: waiting_deadline,
            } if waiting_deadline == deadline
        ));

        coordinator.record_completion(1, synthetic_result(true));
        let (settlement, completion) = coordinator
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
            coordinator.phase(),
            ShutdownPhase::Approved {
                intent: ShutdownIntent::QuitApplication,
                generation: 1,
            }
        ));
        assert_eq!(coordinator.action(), ShutdownAction::QuitApplication);
        assert!(coordinator.blocks_actions());
        assert!(!coordinator.has_wait_resources());
    }

    #[test]
    fn expired_shutdown_reopens_admission_and_rejects_late_completion() {
        let mut coordinator = ShutdownCoordinator::default();
        let expired_deadline = Instant::now() - Duration::from_millis(1);
        coordinator
            .submit(ShutdownIntent::CloseWindow, expired_deadline)
            .expect("expired shutdown admission");
        coordinator.begin_wait(1, Supervisor::new().subscribe());
        let settlement = coordinator
            .expire(Instant::now())
            .expect("expired wait rejects");
        assert_eq!(
            settlement.outcome,
            ShutdownOutcome::Rejected(ShutdownRejection::DeadlineExpired)
        );
        assert!(matches!(
            coordinator.phase(),
            ShutdownPhase::Rejected {
                intent: ShutdownIntent::CloseWindow,
                generation: 1,
                reason: ShutdownRejection::DeadlineExpired,
            }
        ));
        assert!(!coordinator.blocks_actions());
        assert_eq!(coordinator.action(), ShutdownAction::None);

        coordinator.record_completion(1, synthetic_result(true));
        let deadline = Instant::now() + WINDOW_CLOSE_TIMEOUT;
        assert_eq!(
            coordinator
                .submit(ShutdownIntent::QuitApplication, deadline)
                .expect("reopened admission"),
            ShutdownAdmission::Begin {
                generation: 2,
                deadline
            }
        );
        assert!(matches!(
            coordinator.phase(),
            ShutdownPhase::Requested {
                intent: ShutdownIntent::QuitApplication,
                generation: 2,
                ..
            }
        ));
        assert!(coordinator.poll(2, Instant::now()).is_none());
        assert!(matches!(
            coordinator.phase(),
            ShutdownPhase::Requested {
                intent: ShutdownIntent::QuitApplication,
                generation: 2,
                ..
            }
        ));

        coordinator.begin_wait(2, Supervisor::new().subscribe());
        coordinator.record_completion(2, synthetic_result(true));
        let (settlement, _) = coordinator
            .poll(2, Instant::now())
            .expect("the new generation approves");
        assert_eq!(settlement.outcome, ShutdownOutcome::Approved);
        assert!(matches!(
            coordinator.phase(),
            ShutdownPhase::Approved {
                intent: ShutdownIntent::QuitApplication,
                generation: 2,
            }
        ));
    }

    #[test]
    fn deferred_request_tracks_generation_through_approval_and_expiry() {
        let mut coordinator = ShutdownCoordinator::default();
        coordinator
            .submit(
                ShutdownIntent::QuitApplication,
                Instant::now() + WINDOW_CLOSE_TIMEOUT,
            )
            .expect("deferred shutdown admission");
        coordinator.begin_wait(1, Supervisor::new().subscribe());
        coordinator.await_deferred_request(1);
        coordinator.record_completion(1, synthetic_result(true));
        coordinator
            .poll(1, Instant::now())
            .expect("completion approves the deferred request");
        assert_eq!(
            coordinator.action(),
            ShutdownAction::CompleteDeferredRequest(true)
        );
        assert!(coordinator.deferred_pending());
        assert_eq!(coordinator.take_deferred_terminal(1), Some(true));
        assert_eq!(coordinator.take_deferred_terminal(1), None);
        assert_eq!(coordinator.action(), ShutdownAction::QuitApplication);

        let mut expiring = ShutdownCoordinator::default();
        expiring
            .submit(
                ShutdownIntent::QuitApplication,
                Instant::now() + WINDOW_CLOSE_TIMEOUT,
            )
            .expect("deferred expiry admission");
        expiring.begin_wait(1, Supervisor::new().subscribe());
        expiring.await_deferred_request(1);
        let settlement = expiring
            .expire(Instant::now() + WINDOW_CLOSE_TIMEOUT)
            .expect("the deferred request expires");
        assert_eq!(
            settlement.outcome,
            ShutdownOutcome::Rejected(ShutdownRejection::DeadlineExpired)
        );
        assert_eq!(
            expiring.action(),
            ShutdownAction::CompleteDeferredRequest(false)
        );
        assert_eq!(expiring.take_deferred_terminal(1), Some(false));
        assert!(!expiring.blocks_actions());
    }

    #[test]
    fn approved_close_removes_the_window_without_quitting_the_application() {
        let mut coordinator = ShutdownCoordinator::default();
        coordinator
            .submit(
                ShutdownIntent::CloseWindow,
                Instant::now() + WINDOW_CLOSE_TIMEOUT,
            )
            .expect("close admission");
        coordinator.begin_wait(1, Supervisor::new().subscribe());
        coordinator.record_completion(1, synthetic_result(true));
        coordinator
            .poll(1, Instant::now())
            .expect("completion approves the close");
        assert_eq!(coordinator.action(), ShutdownAction::RemoveWindow);
        assert_eq!(
            coordinator
                .submit(
                    ShutdownIntent::QuitApplication,
                    Instant::now() + WINDOW_CLOSE_TIMEOUT,
                )
                .expect("quit escalation"),
            ShutdownAdmission::Approved
        );
        assert_eq!(coordinator.action(), ShutdownAction::QuitApplication);
    }

    #[test]
    fn idle_blocking_wait_completes_without_blocking() {
        let supervisor = Supervisor::new();
        let jobs = NativeEventJobManager::default();
        let subscription = supervisor.subscribe();
        let mut job_subscription = jobs.subscribe();
        assert!(wait_for_owned_jobs_blocking(
            &supervisor,
            &subscription,
            &jobs,
            &mut job_subscription,
            Duration::from_millis(1),
        ));
    }

    #[test]
    fn shutdown_generation_exhaustion_is_typed_without_wrapping() {
        let mut coordinator = ShutdownCoordinator::default();
        coordinator.force_rejected_generation_for_test(u64::MAX);
        let error = coordinator
            .submit(
                ShutdownIntent::QuitApplication,
                Instant::now() + WINDOW_CLOSE_TIMEOUT,
            )
            .expect_err("exhausted generation must not wrap");
        assert_eq!(error, ShutdownDiagnostic::GenerationExhausted);
        assert!(matches!(
            coordinator.phase(),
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
            diagnostic.to_string().contains(
                "Native Quit cancelled: owned cleanup did not finish within its deadline"
            )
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
        let coordinator = Arc::new(Mutex::new(ShutdownCoordinator::default()));
        let cleanup = ShutdownCleanup::new(supervisor, jobs, Arc::clone(&coordinator));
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
        let diagnostics = cleanup.lock_coordinator().diagnostics();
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
    fn forced_waiting_deadline_expires_the_current_generation() {
        let mut coordinator = ShutdownCoordinator::default();
        coordinator
            .submit(
                ShutdownIntent::QuitApplication,
                Instant::now() + WINDOW_CLOSE_TIMEOUT,
            )
            .expect("forced deadline admission");
        coordinator.begin_wait(1, Supervisor::new().subscribe());
        let generation = coordinator
            .force_waiting_deadline(Instant::now() - Duration::from_millis(1))
            .expect("waiting generation");
        assert_eq!(generation, 1);
        let settlement = coordinator
            .expire(Instant::now())
            .expect("forced deadline expires");
        assert_eq!(
            settlement.outcome,
            ShutdownOutcome::Rejected(ShutdownRejection::DeadlineExpired)
        );
    }

    #[test]
    fn cleanup_begin_immediately_settles_when_idle() {
        let supervisor = Supervisor::new();
        let jobs = NativeEventJobManager::default();
        let coordinator = Arc::new(Mutex::new(ShutdownCoordinator::default()));
        let cleanup = ShutdownCleanup::new(supervisor, jobs, Arc::clone(&coordinator));
        let start = cleanup.begin(
            ShutdownIntent::CloseWindow,
            WINDOW_CLOSE_TIMEOUT,
            Instant::now(),
        );
        assert!(matches!(start, ShutdownStart::Immediate { .. }));
        let ShutdownStart::Immediate { generation } = start else {
            return;
        };
        let settlement = cleanup
            .settle(generation, Instant::now())
            .expect("immediate settlement");
        assert_eq!(settlement.outcome, ShutdownOutcome::Approved);
        assert_eq!(
            cleanup.lock_coordinator().action(),
            ShutdownAction::RemoveWindow
        );
    }
}
