use super::{BridgeCommand, BridgeCommandOutcome};
use app_service_core::ServiceCommand;
use app_service_core::bridge::{BridgeQueuePolicy, QueueDecision};
use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex, MutexGuard,
        mpsc::{self, Receiver, Sender},
    },
    task::{Context, Poll, Waker},
};

impl From<BridgeCommand> for ServiceCommand {
    fn from(command: BridgeCommand) -> Self {
        match command {
            BridgeCommand::PausePreview => Self::PausePreview,
            BridgeCommand::ResumePreview => Self::ResumePreview,
            BridgeCommand::StartRerunStream => Self::StartRerunStream,
            BridgeCommand::StopRerunStream => Self::StopRerunStream,
            BridgeCommand::StartRecording => Self::StartRecording,
            BridgeCommand::StopRecording => Self::StopRecording,
        }
    }
}

impl BridgeCommand {
    pub(crate) fn from_core(command: ServiceCommand) -> Self {
        match command {
            ServiceCommand::PausePreview => Self::PausePreview,
            ServiceCommand::ResumePreview => Self::ResumePreview,
            ServiceCommand::StartRerunStream => Self::StartRerunStream,
            ServiceCommand::StopRerunStream => Self::StopRerunStream,
            ServiceCommand::StartRecording => Self::StartRecording,
            ServiceCommand::StopRecording => Self::StopRecording,
        }
    }
}

struct PendingBridgeCommand {
    command: BridgeCommand,
    responder: Sender<BridgeCommandOutcome>,
}

struct CommandQueueState {
    entries: VecDeque<PendingBridgeCommand>,
    policy: BridgeQueuePolicy,
    generation: u64,
    next_waiter: u64,
    wakers: HashMap<u64, Waker>,
    closed: bool,
}

impl Default for CommandQueueState {
    fn default() -> Self {
        let policy = BridgeQueuePolicy::default();
        Self {
            entries: VecDeque::with_capacity(policy.capacity()),
            policy,
            generation: 0,
            next_waiter: 0,
            wakers: HashMap::new(),
            closed: false,
        }
    }
}

impl CommandQueueState {
    fn signal_waiters(&mut self) -> Vec<Waker> {
        self.generation = self.generation.wrapping_add(1);
        std::mem::take(&mut self.wakers).into_values().collect()
    }
}

pub(crate) struct BridgeQueuedCommand {
    pub command: BridgeCommand,
    responder: Sender<BridgeCommandOutcome>,
}

impl BridgeQueuedCommand {
    pub(crate) fn complete(self, accepted: bool, message: String) {
        let command = self.command;
        self.reply(BridgeCommandOutcome {
            command,
            accepted,
            message,
        });
    }

    pub(crate) fn reply(self, outcome: BridgeCommandOutcome) {
        let _ = self.responder.send(outcome);
    }
}

#[derive(Clone, Default)]
pub(crate) struct BridgeCommandQueue {
    inner: Arc<Mutex<CommandQueueState>>,
}

impl BridgeCommandQueue {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn enqueue(&self, command: BridgeCommand) -> Receiver<BridgeCommandOutcome> {
        let (responder, receiver) = mpsc::channel();
        let (rejected, wakers) = {
            let mut state = lock_command_queue(&self.inner);
            match state.policy.admission(state.entries.len(), state.closed) {
                QueueDecision::Reject(rejection) => (
                    Some((
                        PendingBridgeCommand { command, responder },
                        rejection.message(),
                    )),
                    Vec::new(),
                ),
                QueueDecision::Accept => {
                    state
                        .entries
                        .push_back(PendingBridgeCommand { command, responder });
                    (None, state.signal_waiters())
                }
            }
        };
        if let Some((rejected, message)) = rejected {
            let _ = rejected.responder.send(BridgeCommandOutcome {
                command: rejected.command,
                accepted: false,
                message: message.to_owned(),
            });
        }
        for waker in wakers {
            waker.wake();
        }
        receiver
    }

    pub(crate) fn take_next(&self) -> Option<BridgeQueuedCommand> {
        let mut state = lock_command_queue(&self.inner);
        state.entries.pop_front().map(|entry| BridgeQueuedCommand {
            command: entry.command,
            responder: entry.responder,
        })
    }

    pub(crate) fn notify(&self) {
        let wakers = {
            let mut state = lock_command_queue(&self.inner);
            state.signal_waiters()
        };
        for waker in wakers {
            waker.wake();
        }
    }

    pub(crate) fn close(&self) {
        let (drained, wakers, message) = {
            let mut state = lock_command_queue(&self.inner);
            if state.closed {
                (Vec::new(), Vec::new(), "")
            } else {
                state.closed = true;
                let mut drained = Vec::new();
                while let Some(entry) = state.entries.pop_front() {
                    drained.push(entry);
                }
                let message = state.policy.close_message();
                (drained, state.signal_waiters(), message)
            }
        };
        for entry in drained {
            let _ = entry.responder.send(BridgeCommandOutcome {
                command: entry.command,
                accepted: false,
                message: message.to_owned(),
            });
        }
        for waker in wakers {
            waker.wake();
        }
    }

    pub(crate) fn is_closed(&self) -> bool {
        lock_command_queue(&self.inner).closed
    }

    pub(crate) fn generation(&self) -> u64 {
        lock_command_queue(&self.inner).generation
    }

    pub(crate) fn wait_since(&self, observed: u64) -> BridgeQueueWait {
        let waiter = {
            let mut state = lock_command_queue(&self.inner);
            state.next_waiter = state.next_waiter.wrapping_add(1);
            state.next_waiter
        };
        BridgeQueueWait {
            queue: self.clone(),
            observed,
            waiter,
            complete: false,
        }
    }
}

pub(crate) struct BridgeQueueWait {
    queue: BridgeCommandQueue,
    observed: u64,
    waiter: u64,
    complete: bool,
}

impl Future for BridgeQueueWait {
    type Output = ();

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let mut state = lock_command_queue(&this.queue.inner);
        if state.closed || state.generation != this.observed {
            state.wakers.remove(&this.waiter);
            this.complete = true;
            return Poll::Ready(());
        }
        match state.wakers.get_mut(&this.waiter) {
            Some(waker) if waker.will_wake(context.waker()) => {}
            Some(waker) => *waker = context.waker().clone(),
            None => {
                state.wakers.insert(this.waiter, context.waker().clone());
            }
        }
        Poll::Pending
    }
}

impl Drop for BridgeQueueWait {
    fn drop(&mut self) {
        if !self.complete {
            lock_command_queue(&self.queue.inner)
                .wakers
                .remove(&self.waiter);
        }
    }
}

fn lock_command_queue(state: &Mutex<CommandQueueState>) -> MutexGuard<'_, CommandQueueState> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Context, Wake};

    struct FlagWake(AtomicBool);

    impl Wake for FlagWake {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::SeqCst);
        }

        fn wake_by_ref(self: &Arc<Self>) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    fn poll_wait(wait: &mut Pin<Box<BridgeQueueWait>>, wake: &Arc<FlagWake>) -> Poll<()> {
        let waker = Waker::from(Arc::clone(wake));
        let mut context = Context::from_waker(&waker);
        wait.as_mut().poll(&mut context)
    }

    #[test]
    fn queue_waiter_is_latch_driven_for_enqueue_notify_and_close() {
        let queue = BridgeCommandQueue::new();
        let generation = queue.generation();
        let mut wait = Box::pin(queue.wait_since(generation));
        let wake = Arc::new(FlagWake(AtomicBool::new(false)));
        assert_eq!(poll_wait(&mut wait, &wake), Poll::Pending);
        assert!(!wake.0.load(Ordering::SeqCst));
        let receiver = queue.enqueue(BridgeCommand::PausePreview);
        assert!(wake.0.load(Ordering::SeqCst));
        assert_eq!(poll_wait(&mut wait, &wake), Poll::Ready(()));
        let queued = queue.take_next().expect("queued command");
        queued.complete(true, "executed".to_owned());
        assert!(receiver.recv().expect("completed").accepted);

        let generation = queue.generation();
        let mut wait = Box::pin(queue.wait_since(generation));
        let wake = Arc::new(FlagWake(AtomicBool::new(false)));
        assert_eq!(poll_wait(&mut wait, &wake), Poll::Pending);
        queue.notify();
        assert!(wake.0.load(Ordering::SeqCst));
        assert_eq!(poll_wait(&mut wait, &wake), Poll::Ready(()));

        let pending = queue.enqueue(BridgeCommand::StopRecording);
        let generation = queue.generation();
        let mut wait = Box::pin(queue.wait_since(generation));
        let wake = Arc::new(FlagWake(AtomicBool::new(false)));
        assert_eq!(poll_wait(&mut wait, &wake), Poll::Pending);
        queue.close();
        assert!(wake.0.load(Ordering::SeqCst));
        assert_eq!(poll_wait(&mut wait, &wake), Poll::Ready(()));
        assert!(queue.is_closed());
        let outcome = pending
            .recv()
            .expect("closed queue rejects pending command");
        assert!(!outcome.accepted);
        assert_eq!(outcome.message, "bridge stopped");
        let rejected = queue.enqueue(BridgeCommand::PausePreview);
        let outcome = rejected.recv().expect("closed queue rejects new command");
        assert!(!outcome.accepted);
        assert_eq!(outcome.message, "bridge unavailable");
    }

    #[test]
    fn command_queue_parity_with_shared_bounded_command_queue() {
        use app_service_core::bridge::{BoundedCommandQueue, BridgeQueuePolicy, QueueRejection};
        use app_service_core::{CommandSource, ServiceCommand};
        let policy = BridgeQueuePolicy::default();
        assert_eq!(
            policy.capacity(),
            app_service_core::bridge::MAX_BRIDGE_QUEUE_COMMANDS
        );
        let mut core_queue = BoundedCommandQueue::new(policy);
        let production = BridgeCommandQueue::new();
        let order = [
            ServiceCommand::PausePreview,
            ServiceCommand::ResumePreview,
            ServiceCommand::StartRerunStream,
            ServiceCommand::StopRerunStream,
            ServiceCommand::StartRecording,
            ServiceCommand::StopRecording,
        ];
        for command in order {
            core_queue
                .enqueue(command, CommandSource::Mcp, None)
                .unwrap();
        }
        let mut receivers = Vec::new();
        for command in order {
            let parsed = app_service_core::ServiceCommand::from_tool_name(command.tool_name())
                .expect("tool name round trip");
            assert_eq!(parsed, command);
            assert_eq!(
                app_service_core::BridgeIntent::parse_tool_call(command.tool_name(), None),
                Ok(app_service_core::BridgeIntent::Command {
                    command,
                    destination: None,
                })
            );
            receivers.push(production.enqueue(match command {
                ServiceCommand::PausePreview => BridgeCommand::PausePreview,
                ServiceCommand::ResumePreview => BridgeCommand::ResumePreview,
                ServiceCommand::StartRerunStream => BridgeCommand::StartRerunStream,
                ServiceCommand::StopRerunStream => BridgeCommand::StopRerunStream,
                ServiceCommand::StartRecording => BridgeCommand::StartRecording,
                ServiceCommand::StopRecording => BridgeCommand::StopRecording,
            }));
        }
        for _ in 0..(policy.capacity() - order.len()) {
            core_queue
                .enqueue(ServiceCommand::PausePreview, CommandSource::Mcp, None)
                .unwrap();
            receivers.push(production.enqueue(BridgeCommand::PausePreview));
        }
        assert_eq!(
            core_queue
                .enqueue(ServiceCommand::StopRecording, CommandSource::Mcp, None)
                .unwrap_err(),
            QueueRejection::Full
        );
        let rejected = production.enqueue(BridgeCommand::StopRecording);
        let outcome = rejected.recv().expect("rejected outcome");
        assert!(!outcome.accepted);
        assert_eq!(outcome.message, QueueRejection::Full.message());
        assert_ne!(outcome.message, QueueRejection::Closed.message());
        for _command in order {
            let core_next = core_queue.pop().expect("core queued command");
            let next = production.take_next().expect("production queued command");
            assert_eq!(ServiceCommand::from(next.command), core_next.command);
            assert_eq!(BridgeCommand::from_core(core_next.command), next.command);
        }
        let core_drained = core_queue.close();
        let expected_close = BridgeQueuePolicy::default().close_message();
        let pending = production.enqueue(BridgeCommand::PausePreview);
        production.close();
        assert_eq!(core_drained.len(), policy.capacity() - order.len());
        let outcome = pending
            .recv()
            .expect("closed queue rejects pending command");
        assert!(!outcome.accepted);
        assert_eq!(outcome.message, expected_close);
        let closed_rejected = production.enqueue(BridgeCommand::PausePreview);
        let outcome = closed_rejected.recv().expect("closed queue reject");
        assert_eq!(outcome.message, QueueRejection::Closed.message());
    }
}
