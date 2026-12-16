mod state;
#[cfg(test)]
mod tests;
mod worker;

use std::{
    fs::OpenOptions,
    io,
    path::Path,
    sync::Arc,
    thread::{self, JoinHandle},
    time::{SystemTime, UNIX_EPOCH},
};

use crate::RawEvt3Error;
use crate::format::{
    BLOCK_RECORD_OVERHEAD_BYTES, CompletionMarker, DEFAULT_BLOCK_CAPACITY_BYTES,
    DEFAULT_POOL_SLOTS, MAX_BLOCK_PAYLOAD_BYTES, MAX_POOL_BYTES, MAX_POOL_SLOTS, RawEvt3Spec,
};

use state::{Slot, State, WriterShared, lock_state};
pub(crate) use worker::EvidenceSink;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawEvt3PoolConfig {
    pub slots: usize,
    pub block_capacity_bytes: usize,
}

impl RawEvt3PoolConfig {
    pub const DEFAULT: Self = Self {
        slots: DEFAULT_POOL_SLOTS,
        block_capacity_bytes: DEFAULT_BLOCK_CAPACITY_BYTES,
    };

    pub fn new(slots: usize, block_capacity_bytes: usize) -> Result<Self, RawEvt3Error> {
        let config = Self {
            slots,
            block_capacity_bytes,
        };
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<(), RawEvt3Error> {
        if self.slots == 0 || self.slots > MAX_POOL_SLOTS {
            return Err(RawEvt3Error::InvalidConfiguration(format!(
                "pool slot count must be between 1 and {MAX_POOL_SLOTS}"
            )));
        }
        if self.block_capacity_bytes < 2
            || self.block_capacity_bytes > MAX_BLOCK_PAYLOAD_BYTES
            || self.block_capacity_bytes % 2 != 0
        {
            return Err(RawEvt3Error::InvalidConfiguration(format!(
                "pool block capacity must be an even number of bytes between 2 and {MAX_BLOCK_PAYLOAD_BYTES}"
            )));
        }
        let pool_bytes = self
            .slots
            .checked_mul(self.block_capacity_bytes)
            .ok_or_else(|| {
                RawEvt3Error::InvalidConfiguration("pool byte budget overflowed".into())
            })?;
        if pool_bytes > MAX_POOL_BYTES {
            return Err(RawEvt3Error::InvalidConfiguration(format!(
                "pool requests {pool_bytes} bytes, above the {MAX_POOL_BYTES}-byte budget"
            )));
        }
        Ok(())
    }
}

impl Default for RawEvt3PoolConfig {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostReceipt {
    pub unix_ns: u64,
    pub monotonic_ns: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum IncompleteReason {
    #[error("raw block pool with {slots} slots was exhausted")]
    PoolExhausted { slots: usize },
    #[error("raw block of {length_bytes} bytes exceeds the {capacity_bytes}-byte slot capacity")]
    BlockTooLarge {
        length_bytes: usize,
        capacity_bytes: usize,
    },
    #[error("raw block was empty")]
    EmptyBlock,
    #[error("raw block length {length_bytes} is not aligned to 16-bit EVT3 words")]
    UnalignedBlock { length_bytes: usize },
    #[error("host receipt UNIX timestamp is zero or unknown")]
    InvalidReceiptTimestamp,
    #[error(
        "host receipt monotonic timestamp regressed from {previous_monotonic_ns} to {monotonic_ns}"
    )]
    NonMonotonicReceipt {
        previous_monotonic_ns: u64,
        monotonic_ns: u64,
    },
    #[error("host block sequence exhausted")]
    SequenceExhausted,
    #[error("raw recording was cancelled")]
    Cancelled,
    #[error("raw container {operation} failed: {message}")]
    SinkFailure { operation: String, message: String },
    #[error("completion timestamp is unavailable")]
    InvalidCompletionTimestamp,
    #[error("raw writer thread panicked")]
    WriterPanicked,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AdmissionError {
    #[error("raw writer is no longer accepting blocks")]
    Closed,
    #[error("raw writer is incomplete: {0}")]
    Incomplete(#[source] IncompleteReason),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawEvt3WriterPhase {
    Accepting,
    Finishing,
    Finished,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawEvt3WriterStats {
    pub phase: RawEvt3WriterPhase,
    pub incomplete: Option<IncompleteReason>,
    pub pool_slots: usize,
    pub pool_slot_capacity_bytes: usize,
    pub free_slots: usize,
    pub ready_blocks: usize,
    pub in_flight_blocks: usize,
    pub accepted_blocks: u64,
    pub written_blocks: u64,
    pub payload_bytes_written: u64,
    pub queue_high_water_blocks: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawEvt3Receipt {
    pub outcome: RawEvt3Outcome,
    pub blocks_accepted: u64,
    pub blocks_written: u64,
    pub blocks_unwritten: u64,
    pub payload_bytes_written: u64,
    pub file_bytes_written: u64,
    pub pool_slots: usize,
    pub pool_slot_capacity_bytes: usize,
    pub queue_high_water_blocks: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RawEvt3Outcome {
    Complete(CompletionMarker),
    Incomplete(IncompleteReason),
}

pub struct RawEvt3Writer {
    shared: Arc<WriterShared>,
    thread: Option<JoinHandle<()>>,
    pool: RawEvt3PoolConfig,
}

impl RawEvt3Writer {
    pub fn create(
        path: impl AsRef<Path>,
        spec: RawEvt3Spec,
        pool: RawEvt3PoolConfig,
    ) -> Result<Self, RawEvt3Error> {
        create_with_sink_factory(path.as_ref(), &spec, pool, |file| {
            Box::new(worker::FileSink::new(file))
        })
    }

    #[cfg(test)]
    pub(crate) fn create_with_sink(
        spec: RawEvt3Spec,
        pool: RawEvt3PoolConfig,
        mut sink: Box<dyn EvidenceSink>,
    ) -> Result<Self, RawEvt3Error> {
        let (header, manifest, slots) = worker::prepare(&spec, &pool)?;
        let preamble = worker::encode_preamble(&header, &manifest, &spec)?;
        sink.write_record(&preamble)?;
        sink.sync_all()?;
        Self::start(pool, slots, preamble.len() as u64, sink)
    }

    fn start(
        pool: RawEvt3PoolConfig,
        slots: Vec<Slot>,
        preamble_bytes: u64,
        sink: Box<dyn EvidenceSink>,
    ) -> Result<Self, RawEvt3Error> {
        let shared = Arc::new(WriterShared {
            state: std::sync::Mutex::new(State::new(&pool, slots, preamble_bytes)),
            wake: std::sync::Condvar::new(),
        });
        let thread_shared = Arc::clone(&shared);
        let scratch_capacity = BLOCK_RECORD_OVERHEAD_BYTES + pool.block_capacity_bytes;
        let thread = thread::Builder::new()
            .name("native-raw-evt3-writer".to_owned())
            .spawn(move || worker::run_writer(sink, thread_shared, scratch_capacity))?;
        Ok(Self {
            shared,
            thread: Some(thread),
            pool,
        })
    }

    pub fn admit_block(&self, receipt: HostReceipt, bytes: &[u8]) -> Result<u64, AdmissionError> {
        let mut state = lock_state(&self.shared);
        if let Some(reason) = state.incomplete_reason() {
            return Err(AdmissionError::Incomplete(reason.clone()));
        }
        if state.phase != RawEvt3WriterPhase::Accepting {
            return Err(AdmissionError::Closed);
        }
        let rejection = if bytes.is_empty() {
            Some(IncompleteReason::EmptyBlock)
        } else if bytes.len() % 2 != 0 {
            Some(IncompleteReason::UnalignedBlock {
                length_bytes: bytes.len(),
            })
        } else if bytes.len() > self.pool.block_capacity_bytes {
            Some(IncompleteReason::BlockTooLarge {
                length_bytes: bytes.len(),
                capacity_bytes: self.pool.block_capacity_bytes,
            })
        } else if receipt.unix_ns == 0 {
            Some(IncompleteReason::InvalidReceiptTimestamp)
        } else if state
            .last_receipt_monotonic_ns
            .is_some_and(|previous| receipt.monotonic_ns < previous)
        {
            Some(IncompleteReason::NonMonotonicReceipt {
                previous_monotonic_ns: state.last_receipt_monotonic_ns.unwrap_or_default(),
                monotonic_ns: receipt.monotonic_ns,
            })
        } else {
            None
        };
        if let Some(reason) = rejection {
            state.latch(reason.clone());
            drop(state);
            self.shared.wake.notify_all();
            return Err(AdmissionError::Incomplete(reason));
        }
        let Some(index) = state.free.pop_front() else {
            let reason = IncompleteReason::PoolExhausted {
                slots: self.pool.slots,
            };
            state.latch(reason.clone());
            drop(state);
            self.shared.wake.notify_all();
            return Err(AdmissionError::Incomplete(reason));
        };
        let sequence = state.next_sequence;
        let Some(next_sequence) = sequence.checked_add(1) else {
            state.free.push_front(index);
            let reason = IncompleteReason::SequenceExhausted;
            state.latch(reason.clone());
            drop(state);
            self.shared.wake.notify_all();
            return Err(AdmissionError::Incomplete(reason));
        };
        state.next_sequence = next_sequence;
        state.admit_into_slot(index, sequence, receipt, bytes);
        state.queue_high_water_blocks = state
            .queue_high_water_blocks
            .max(state.ready.len().saturating_add(state.in_flight_blocks));
        drop(state);
        self.shared.wake.notify_one();
        Ok(sequence)
    }

    pub fn cancel(&self) {
        let mut state = lock_state(&self.shared);
        if state.phase == RawEvt3WriterPhase::Accepting {
            state.latch(IncompleteReason::Cancelled);
            drop(state);
            self.shared.wake.notify_all();
        }
    }

    pub fn stats(&self) -> RawEvt3WriterStats {
        let state = lock_state(&self.shared);
        state.stats(&self.pool)
    }

    pub fn finish(mut self) -> RawEvt3Receipt {
        self.shutdown()
    }

    fn shutdown(&mut self) -> RawEvt3Receipt {
        let Some(thread) = self.thread.take() else {
            let mut state = lock_state(&self.shared);
            state.latch(IncompleteReason::WriterPanicked);
            state.phase = RawEvt3WriterPhase::Finished;
            return state.receipt_from_state();
        };
        {
            let mut state = lock_state(&self.shared);
            if state.phase == RawEvt3WriterPhase::Accepting {
                let timestamp = unix_time_ns();
                if timestamp.is_none() {
                    state.latch(IncompleteReason::InvalidCompletionTimestamp);
                }
                state.completion_unix_ns = timestamp;
                state.phase = RawEvt3WriterPhase::Finishing;
            }
        }
        self.shared.wake.notify_all();
        match thread.join() {
            Ok(()) => {
                let state = lock_state(&self.shared);
                state
                    .receipt
                    .clone()
                    .unwrap_or_else(|| state.receipt_from_state())
            }
            Err(_) => {
                let mut state = lock_state(&self.shared);
                state.latch(IncompleteReason::WriterPanicked);
                state.phase = RawEvt3WriterPhase::Finished;
                state.receipt_from_state()
            }
        }
    }
}

impl Drop for RawEvt3Writer {
    fn drop(&mut self) {
        if self.thread.is_some() {
            self.cancel();
            let _ = self.shutdown();
        }
    }
}

fn create_with_sink_factory(
    path: &Path,
    spec: &RawEvt3Spec,
    pool: RawEvt3PoolConfig,
    make_sink: impl FnOnce(std::fs::File) -> Box<dyn EvidenceSink>,
) -> Result<RawEvt3Writer, RawEvt3Error> {
    let (header, manifest, slots) = worker::prepare(spec, &pool)?;
    let preamble = worker::encode_preamble(&header, &manifest, spec)?;
    let file = match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            return Err(RawEvt3Error::AlreadyExists(path.to_owned()));
        }
        Err(error) => return Err(error.into()),
    };
    let mut sink = make_sink(file);
    if let Err(error) = sink.write_record(&preamble).and_then(|()| sink.sync_all()) {
        drop(sink);
        return Err(cleanup_created_container(path, RawEvt3Error::Io(error)));
    }
    let preamble_bytes = preamble.len() as u64;
    match RawEvt3Writer::start(pool, slots, preamble_bytes, sink) {
        Ok(writer) => Ok(writer),
        Err(error) => Err(cleanup_created_container(path, error)),
    }
}

fn cleanup_created_container(path: &Path, error: RawEvt3Error) -> RawEvt3Error {
    match std::fs::remove_file(path) {
        Ok(()) => error,
        Err(cleanup) if cleanup.kind() == io::ErrorKind::NotFound => error,
        Err(cleanup) => RawEvt3Error::Io(io::Error::new(
            cleanup.kind(),
            format!(
                "{error}; cannot remove newly created raw container {}: {cleanup}",
                path.display()
            ),
        )),
    }
}

fn unix_time_ns() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_nanos()).ok())
        .filter(|timestamp| *timestamp != 0)
}
