use super::{BridgeCommand, BridgeCommandOutcome};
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

const MAX_QUEUED_BRIDGE_COMMANDS: usize =
    app_service_core::bridge::MAX_BRIDGE_QUEUE_COMMANDS;

struct BoundedQueue<T> {
    entries: VecDeque<T>,
    capacity: usize,
}

impl<T> BoundedQueue<T> {
    fn new(capacity: usize) -> Self {
        Self {
            entries: VecDeque::with_capacity(capacity),
            capacity,
        }
    }

    fn push(&mut self, entry: T) -> Result<(), T> {
        if self.entries.len() >= self.capacity {
            return Err(entry);
        }
        self.entries.push_back(entry);
        Ok(())
    }

    fn pop(&mut self) -> Option<T> {
        self.entries.pop_front()
    }

    fn len(&self) -> usize {
        self.entries.len()
    }
}

struct PendingBridgeCommand {
    command: BridgeCommand,
    responder: Sender<BridgeCommandOutcome>,
}

struct CommandQueueState {
    entries: BoundedQueue<PendingBridgeCommand>,
    generation: u64,
    next_waiter: u64,
    wakers: HashMap<u64, Waker>,
    closed: bool,
}

impl Default for CommandQueueState {
    fn default() -> Self {
        Self {
            entries: BoundedQueue::new(MAX_QUEUED_BRIDGE_COMMANDS),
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
        let policy = BridgeQueuePolicy::new(MAX_QUEUED_BRIDGE_COMMANDS);
        let (rejected, message, wakers) = {
            let mut state = lock_command_queue(&self.inner);
            match policy.admission(state.entries.len(), state.closed) {
                QueueDecision::Reject(rejection) => (
                    Some(PendingBridgeCommand { command, responder }),
                    rejection.message(),
                    Vec::new(),
                ),
                QueueDecision::Accept => {
                    let entry = PendingBridgeCommand { command, responder };
                    match state.entries.push(entry) {
                        Ok(()) => (None, "command queue full", state.signal_waiters()),
                        Err(rejected) => (Some(rejected), "command queue full", Vec::new()),
                    }
                }
            }
        };
        if let Some(rejected) = rejected {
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
        state.entries.pop().map(|entry| BridgeQueuedCommand {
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
        let (drained, wakers) = {
            let mut state = lock_command_queue(&self.inner);
            if state.closed {
                (Vec::new(), Vec::new())
            } else {
                state.closed = true;
                let mut drained = Vec::new();
                while let Some(entry) = state.entries.pop() {
                    drained.push(entry);
                }
                (drained, state.signal_waiters())
            }
        };
        for entry in drained {
            let _ = entry.responder.send(BridgeCommandOutcome {
                command: entry.command,
                accepted: false,
                message: "bridge stopped".to_owned(),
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
    fn bounded_queue_reports_full_without_dropping_existing_entries() {
        let mut queue = BoundedQueue::new(2);
        assert!(queue.push(1).is_ok());
        assert!(queue.push(2).is_ok());
        assert_eq!(queue.push(3), Err(3));
        assert_eq!(queue.pop(), Some(1));
        assert_eq!(queue.pop(), Some(2));
        assert_eq!(queue.pop(), None);
    }

    #[test]
    fn command_queue_rejects_entries_over_capacity() {
        let queue = BridgeCommandQueue::new();
        let mut receivers = Vec::new();
        for _ in 0..MAX_QUEUED_BRIDGE_COMMANDS {
            receivers.push(queue.enqueue(BridgeCommand::PausePreview));
        }
        let rejected = queue.enqueue(BridgeCommand::StopRecording);
        let outcome = rejected.recv().expect("rejected outcome");
        assert_eq!(outcome.command, BridgeCommand::StopRecording);
        assert!(!outcome.accepted);
        assert_eq!(outcome.message, "command queue full");
        assert!(queue.take_next().is_some());
    }
}
