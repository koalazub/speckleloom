use super::{BridgeCommand, BridgeCommandOutcome};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex, MutexGuard,
        mpsc::{self, Receiver, Sender},
    },
};

const MAX_QUEUED_BRIDGE_COMMANDS: usize = 64;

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
}

struct PendingBridgeCommand {
    command: BridgeCommand,
    responder: Sender<BridgeCommandOutcome>,
}

struct CommandQueueState {
    entries: BoundedQueue<PendingBridgeCommand>,
}

impl Default for CommandQueueState {
    fn default() -> Self {
        Self {
            entries: BoundedQueue::new(MAX_QUEUED_BRIDGE_COMMANDS),
        }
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
        let entry = PendingBridgeCommand { command, responder };
        let mut state = lock_command_queue(&self.inner);
        if let Err(rejected) = state.entries.push(entry) {
            drop(state);
            let _ = rejected.responder.send(BridgeCommandOutcome {
                command: rejected.command,
                accepted: false,
                message: "command queue full".to_owned(),
            });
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
}

fn lock_command_queue(state: &Mutex<CommandQueueState>) -> MutexGuard<'_, CommandQueueState> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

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
