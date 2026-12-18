use std::{
    collections::VecDeque,
    io,
    sync::{Condvar, Mutex, MutexGuard},
};

use crate::RawEvt3Error;
use crate::format::{CompletionMarker, Crc32};
use crate::writer::{
    HostReceipt, IncompleteReason, RawEvt3Outcome, RawEvt3PoolConfig as PoolConfig, RawEvt3Receipt,
    RawEvt3WriterPhase, RawEvt3WriterStats, SinkError,
};

pub(super) struct Slot {
    pub(super) buffer: Vec<u8>,
    pub(super) sequence: u64,
    pub(super) receipt: HostReceipt,
}

pub(super) enum CompletionOutcome {
    Undecided,
    Incomplete(IncompleteReason),
    Acknowledged { completed_unix_ns: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum StartupState {
    Pending,
    Ready,
    Failed {
        kind: io::ErrorKind,
        message: String,
    },
}

pub(super) struct State {
    pub(super) phase: RawEvt3WriterPhase,
    pub(super) startup: StartupState,
    pub(super) preamble: Option<Vec<u8>>,
    pub(super) outcome: CompletionOutcome,
    pub(super) slot_capacity_bytes: usize,
    pub(super) free: VecDeque<usize>,
    pub(super) ready: VecDeque<usize>,
    pub(super) slots: Vec<Slot>,
    pub(super) next_sequence: u64,
    pub(super) accepted_blocks: u64,
    pub(super) written_blocks: u64,
    pub(super) in_flight_blocks: usize,
    pub(super) payload_bytes_written: u64,
    pub(super) preamble_bytes: u64,
    pub(super) record_bytes: u64,
    pub(super) completion_bytes: u64,
    pub(super) payload_crc: Crc32,
    pub(super) last_receipt_monotonic_ns: Option<u64>,
    pub(super) completion_unix_ns: Option<u64>,
    pub(super) queue_high_water_blocks: usize,
    pub(super) receipt: Option<RawEvt3Receipt>,
}

pub(super) struct WriterShared {
    pub(super) state: Mutex<State>,
    pub(super) wake: Condvar,
}

impl State {
    pub(super) fn new_prepared(pool: &PoolConfig, slots: Vec<Slot>) -> Self {
        let free = (0..slots.len()).collect();
        Self {
            phase: RawEvt3WriterPhase::Preparing,
            startup: StartupState::Pending,
            preamble: None,
            outcome: CompletionOutcome::Undecided,
            slot_capacity_bytes: pool.block_capacity_bytes,
            free,
            ready: VecDeque::new(),
            slots,
            next_sequence: 0,
            accepted_blocks: 0,
            written_blocks: 0,
            in_flight_blocks: 0,
            payload_bytes_written: 0,
            preamble_bytes: 0,
            record_bytes: 0,
            completion_bytes: 0,
            payload_crc: Crc32::new(),
            last_receipt_monotonic_ns: None,
            completion_unix_ns: None,
            queue_high_water_blocks: 0,
            receipt: None,
        }
    }

    pub(super) fn fail_startup(&mut self, operation: &str, error: &io::Error) {
        self.startup = StartupState::Failed {
            kind: error.kind(),
            message: error.to_string(),
        };
        self.latch_sink_failure(operation, error);
        self.phase = RawEvt3WriterPhase::Finished;
        let receipt = self.receipt_from_state();
        self.receipt = Some(receipt);
    }

    pub(super) fn incomplete_reason(&self) -> Option<&IncompleteReason> {
        match &self.outcome {
            CompletionOutcome::Incomplete(reason) => Some(reason),
            CompletionOutcome::Undecided | CompletionOutcome::Acknowledged { .. } => None,
        }
    }

    pub(super) fn latch(&mut self, reason: IncompleteReason) {
        if matches!(self.outcome, CompletionOutcome::Undecided) {
            self.outcome = CompletionOutcome::Incomplete(reason);
        }
    }

    pub(super) fn latch_sink_failure(&mut self, operation: &str, error: &io::Error) {
        self.outcome = CompletionOutcome::Incomplete(IncompleteReason::SinkFailure {
            operation: operation.to_owned(),
            message: error.to_string(),
            source: SinkError::from_io(error),
        });
        while let Some(index) = self.ready.pop_front() {
            self.free.push_back(index);
        }
    }

    pub(super) fn admit_into_slot(
        &mut self,
        index: usize,
        sequence: u64,
        receipt: HostReceipt,
        bytes: &[u8],
    ) -> Result<(), IncompleteReason> {
        let Some(slot) = self.slots.get_mut(index) else {
            return Err(IncompleteReason::WriterPanicked);
        };
        slot.buffer.clear();
        slot.buffer.extend_from_slice(bytes);
        slot.sequence = sequence;
        slot.receipt = receipt;
        self.ready.push_back(index);
        self.accepted_blocks = self.accepted_blocks.saturating_add(1);
        self.last_receipt_monotonic_ns = Some(receipt.monotonic_ns);
        Ok(())
    }

    pub(super) fn completion_marker(&self) -> CompletionMarker {
        let completed_unix_ns = match self.completion_unix_ns {
            Some(completed_unix_ns) => completed_unix_ns,
            None => 0,
        };
        CompletionMarker {
            block_count: self.written_blocks,
            payload_bytes: self.payload_bytes_written,
            payload_crc32: self.payload_crc.finish(),
            completed_unix_ns,
        }
    }

    pub(super) fn stats(&self, pool: &PoolConfig) -> RawEvt3WriterStats {
        RawEvt3WriterStats {
            phase: self.phase,
            incomplete: self.incomplete_reason().cloned(),
            pool_slots: pool.slots,
            pool_slot_capacity_bytes: pool.block_capacity_bytes,
            free_slots: self.free.len(),
            ready_blocks: self.ready.len(),
            in_flight_blocks: self.in_flight_blocks,
            accepted_blocks: self.accepted_blocks,
            written_blocks: self.written_blocks,
            payload_bytes_written: self.payload_bytes_written,
            queue_high_water_blocks: self.queue_high_water_blocks,
        }
    }

    pub(super) fn receipt_from_state(&self) -> RawEvt3Receipt {
        let outcome = match &self.outcome {
            CompletionOutcome::Acknowledged { completed_unix_ns } => {
                RawEvt3Outcome::Complete(CompletionMarker {
                    block_count: self.written_blocks,
                    payload_bytes: self.payload_bytes_written,
                    payload_crc32: self.payload_crc.finish(),
                    completed_unix_ns: *completed_unix_ns,
                })
            }
            CompletionOutcome::Incomplete(reason) => RawEvt3Outcome::Incomplete(reason.clone()),
            CompletionOutcome::Undecided => {
                RawEvt3Outcome::Incomplete(IncompleteReason::WriterPanicked)
            }
        };
        RawEvt3Receipt {
            outcome,
            blocks_accepted: self.accepted_blocks,
            blocks_written: self.written_blocks,
            blocks_unwritten: self.accepted_blocks.saturating_sub(self.written_blocks),
            payload_bytes_written: self.payload_bytes_written,
            file_bytes_written: self
                .preamble_bytes
                .saturating_add(self.record_bytes)
                .saturating_add(self.completion_bytes),
            pool_slots: self.slots.len(),
            pool_slot_capacity_bytes: self.slot_capacity_bytes,
            queue_high_water_blocks: self.queue_high_water_blocks,
        }
    }
}

pub(super) fn lock_state(
    shared: &WriterShared,
) -> Result<MutexGuard<'_, State>, RawEvt3Error> {
    match shared.state.lock() {
        Ok(guard) => Ok(guard),
        Err(_) => Err(RawEvt3Error::WriterPoisoned),
    }
}

pub(super) fn wait_state<'a>(
    shared: &'a WriterShared,
    guard: MutexGuard<'a, State>,
) -> Result<MutexGuard<'a, State>, RawEvt3Error> {
    match shared.wake.wait(guard) {
        Ok(guard) => Ok(guard),
        Err(_) => Err(RawEvt3Error::WriterPoisoned),
    }
}
