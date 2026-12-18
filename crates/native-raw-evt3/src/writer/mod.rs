mod state;
#[cfg(test)]
mod tests;
mod worker;

use std::{
    fs::{File, OpenOptions},
    io,
    path::{Path, PathBuf},
    sync::Arc,
    thread::{self, JoinHandle},
    time::{SystemTime, UNIX_EPOCH},
};

use crate::RawEvt3Error;
use crate::format::{
    BLOCK_RECORD_OVERHEAD_BYTES, CompletionMarker, DEFAULT_BLOCK_CAPACITY_BYTES,
    DEFAULT_POOL_SLOTS, Evt3InitialState, MAX_BLOCK_PAYLOAD_BYTES, MAX_POOL_BYTES, MAX_POOL_SLOTS,
    RawEvt3Spec, SensorClockStartMicros,
};

use state::{Slot, StartupState, State, WriterShared, lock_state, wait_state};
pub use worker::EvidenceSink;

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SinkError {
    kind: io::ErrorKind,
    message: String,
}

impl SinkError {
    pub fn new(kind: io::ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub(crate) fn from_io(error: &io::Error) -> Self {
        Self::new(error.kind(), error.to_string())
    }

    pub fn kind(&self) -> io::ErrorKind {
        self.kind
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for SinkError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for SinkError {}

#[derive(Clone, Debug)]
pub enum CompletionTimestampError {
    BeforeUnixEpoch(std::time::SystemTimeError),
    NanosecondsOverflow(std::num::TryFromIntError),
    Unavailable,
    Zero,
}

impl PartialEq for CompletionTimestampError {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::BeforeUnixEpoch(left), Self::BeforeUnixEpoch(right)) => {
                left.duration() == right.duration()
            }
            (Self::NanosecondsOverflow(_), Self::NanosecondsOverflow(_)) => true,
            (Self::Unavailable, Self::Unavailable) => true,
            (Self::Zero, Self::Zero) => true,
            _ => false,
        }
    }
}

impl Eq for CompletionTimestampError {}

impl std::fmt::Display for CompletionTimestampError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BeforeUnixEpoch(error) => {
                write!(formatter, "system clock predates the Unix epoch: {error}")
            }
            Self::NanosecondsOverflow(error) => {
                write!(
                    formatter,
                    "system clock duration exceeds uint64 nanoseconds: {error}"
                )
            }
            Self::Unavailable => formatter.write_str("completion timestamp is unavailable"),
            Self::Zero => formatter.write_str("completion timestamp is zero"),
        }
    }
}

impl std::error::Error for CompletionTimestampError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::BeforeUnixEpoch(error) => Some(error),
            Self::NanosecondsOverflow(error) => Some(error),
            Self::Unavailable | Self::Zero => None,
        }
    }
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
    SinkFailure {
        operation: String,
        message: String,
        #[source]
        source: SinkError,
    },
    #[error("completion timestamp is unavailable: {0}")]
    InvalidCompletionTimestamp(#[source] CompletionTimestampError),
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
    Preparing,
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
    prepared: Option<Box<PreparedWriter>>,
    cleanup_path: Option<PathBuf>,
    pool: RawEvt3PoolConfig,
}

struct PreparedWriter {
    spec: RawEvt3Spec,
    attachment_record: Vec<u8>,
}

struct CleanupGuard {
    path: Option<PathBuf>,
    shared: Arc<WriterShared>,
}

impl CleanupGuard {
    fn disarm(mut self) -> Option<PathBuf> {
        self.path.take()
    }
}

impl Drop for CleanupGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take()
            && let Err(error) = remove_and_sync_container(&path)
        {
            match lock_state(&self.shared) {
                Ok(mut state) => {
                    state.latch_sink_failure("cleanup", &error);
                    let receipt = state.receipt_from_state();
                    state.receipt = Some(receipt);
                }
                Err(_) => self.shared.wake.notify_all(),
            }
            self.shared.wake.notify_all();
        }
    }
}

fn parent_directory(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

fn sync_directory(path: &Path) -> io::Result<()> {
    File::open(parent_directory(path))?.sync_all()
}

fn remove_and_sync_container(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    sync_directory(path)
}

impl RawEvt3Writer {
    pub fn prepare(
        path: impl AsRef<Path>,
        spec: RawEvt3Spec,
        pool: RawEvt3PoolConfig,
    ) -> Result<Self, RawEvt3Error> {
        let path = path.as_ref();
        let (attachment_record, slots) = worker::prepare_container(&spec, &pool)?;
        let file = match OpenOptions::new().write(true).create_new(true).open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                return Err(RawEvt3Error::AlreadyExists(path.to_owned()));
            }
            Err(error) => return Err(error.into()),
        };
        let mut sink = worker::FileSink::new(file, path);
        if let Err(error) = worker::EvidenceSink::sync_directory(&mut sink) {
            drop(sink);
            return Err(cleanup_created_container(path, RawEvt3Error::Io(error)));
        }
        let sink: Box<dyn EvidenceSink> = Box::new(sink);
        Self::prepare_with_sink(
            spec,
            attachment_record,
            slots,
            pool,
            sink,
            Some(path.to_path_buf()),
        )
    }

    pub fn create(
        path: impl AsRef<Path>,
        spec: RawEvt3Spec,
        pool: RawEvt3PoolConfig,
    ) -> Result<Self, RawEvt3Error> {
        let path = path.as_ref();
        create_with_sink_factory(path, spec, pool, |file| {
            Box::new(worker::FileSink::new(file, path))
        })
    }

    #[cfg(test)]
    pub(crate) fn prepare_with_sink_for_test(
        spec: RawEvt3Spec,
        pool: RawEvt3PoolConfig,
        sink: Box<dyn EvidenceSink>,
    ) -> Result<Self, RawEvt3Error> {
        let (attachment_record, slots) = worker::prepare_container(&spec, &pool)?;
        Self::prepare_with_sink(spec, attachment_record, slots, pool, sink, None)
    }

    pub fn create_with_sink(
        spec: RawEvt3Spec,
        pool: RawEvt3PoolConfig,
        sink: Box<dyn EvidenceSink>,
    ) -> Result<Self, RawEvt3Error> {
        let sensor_clock_start = spec.sensor_clock_start;
        let evt3_initial_state = spec.evt3_initial_state;
        let (attachment_record, slots) = worker::prepare_container(&spec, &pool)?;
        let writer = Self::prepare_with_sink(spec, attachment_record, slots, pool, sink, None)?;
        let writer = writer.start(sensor_clock_start, evt3_initial_state)?;
        writer.wait_ready()?;
        Ok(writer)
    }

    fn prepare_with_sink(
        spec: RawEvt3Spec,
        attachment_record: Vec<u8>,
        slots: Vec<Slot>,
        pool: RawEvt3PoolConfig,
        sink: Box<dyn EvidenceSink>,
        cleanup_path: Option<PathBuf>,
    ) -> Result<Self, RawEvt3Error> {
        let shared = Arc::new(WriterShared {
            state: std::sync::Mutex::new(State::new_prepared(&pool, slots)),
            wake: std::sync::Condvar::new(),
        });
        let thread_shared = Arc::clone(&shared);
        let scratch_capacity = BLOCK_RECORD_OVERHEAD_BYTES + pool.block_capacity_bytes;
        let cleanup = CleanupGuard {
            path: cleanup_path,
            shared: Arc::clone(&shared),
        };
        let thread = thread::Builder::new()
            .name("native-raw-evt3-writer".to_owned())
            .spawn(move || worker::run_writer(sink, thread_shared, scratch_capacity))?;
        let cleanup_path = cleanup.disarm();
        Ok(Self {
            shared,
            thread: Some(thread),
            prepared: Some(Box::new(PreparedWriter {
                spec,
                attachment_record,
            })),
            cleanup_path,
            pool,
        })
    }

    pub fn start(
        mut self,
        sensor_clock_start: Option<SensorClockStartMicros>,
        evt3_initial_state: Option<Evt3InitialState>,
    ) -> Result<Self, RawEvt3Error> {
        let Some(prepared) = self.prepared.as_mut() else {
            return Err(RawEvt3Error::InvalidConfiguration(
                "raw EVT3 writer is already started".into(),
            ));
        };
        validate_evt3_start(sensor_clock_start, evt3_initial_state)?;
        prepared.spec.sensor_clock_start = sensor_clock_start;
        prepared.spec.evt3_initial_state = evt3_initial_state;
        let preamble = worker::encode_preamble(&prepared.spec, &prepared.attachment_record)?;
        {
            let mut state = match lock_state(&self.shared) {
                Ok(state) => state,
                Err(error) => return Err(error),
            };
            state.preamble = Some(preamble);
            state.phase = RawEvt3WriterPhase::Accepting;
        }
        self.prepared = None;
        self.cleanup_path = None;
        self.shared.wake.notify_all();
        Ok(self)
    }

    pub fn ready_waiter(&self) -> Box<dyn FnOnce() -> Result<(), RawEvt3Error> + Send + 'static> {
        let shared = Arc::clone(&self.shared);
        Box::new(move || {
            let mut state = match lock_state(&shared) {
                Ok(state) => state,
                Err(error) => return Err(error),
            };
            if state.phase == RawEvt3WriterPhase::Preparing {
                return Err(RawEvt3Error::InvalidConfiguration(
                    "raw EVT3 writer has not been started".into(),
                ));
            }
            loop {
                match &state.startup {
                    StartupState::Ready => return Ok(()),
                    StartupState::Failed { kind, message } => {
                        return Err(RawEvt3Error::Io(io::Error::new(*kind, message.clone())));
                    }
                    StartupState::Pending => {
                        state = match wait_state(&shared, state) {
                            Ok(state) => state,
                            Err(error) => return Err(error),
                        };
                    }
                }
            }
        })
    }

    pub fn wait_ready(&self) -> Result<(), RawEvt3Error> {
        self.ready_waiter()()
    }

    pub fn admit_block(&self, receipt: HostReceipt, bytes: &[u8]) -> Result<u64, AdmissionError> {
        let mut state = match lock_state(&self.shared) {
            Ok(state) => state,
            Err(_) => {
                return Err(AdmissionError::Incomplete(IncompleteReason::WriterPanicked));
            }
        };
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
        } else if let Some(previous) = state
            .last_receipt_monotonic_ns
            .filter(|previous| receipt.monotonic_ns < *previous)
        {
            Some(IncompleteReason::NonMonotonicReceipt {
                previous_monotonic_ns: previous,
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
        if let Err(reason) = state.admit_into_slot(index, sequence, receipt, bytes) {
            state.free.push_front(index);
            state.latch(reason.clone());
            drop(state);
            self.shared.wake.notify_all();
            return Err(AdmissionError::Incomplete(reason));
        }
        state.queue_high_water_blocks = state
            .queue_high_water_blocks
            .max(state.ready.len().saturating_add(state.in_flight_blocks));
        drop(state);
        self.shared.wake.notify_one();
        Ok(sequence)
    }

    pub fn cancel(&self) {
        match lock_state(&self.shared) {
            Ok(mut state) => {
                if state.phase == RawEvt3WriterPhase::Accepting {
                    state.latch(IncompleteReason::Cancelled);
                    drop(state);
                    self.shared.wake.notify_all();
                }
            }
            Err(_) => self.shared.wake.notify_all(),
        }
    }

    pub fn stats(&self) -> Result<RawEvt3WriterStats, RawEvt3Error> {
        let state = match lock_state(&self.shared) {
            Ok(state) => state,
            Err(error) => return Err(error),
        };
        Ok(state.stats(&self.pool))
    }

    pub fn finish(mut self) -> RawEvt3Receipt {
        self.shutdown()
    }

    fn shutdown(&mut self) -> RawEvt3Receipt {
        if self.prepared.is_some() {
            match lock_state(&self.shared) {
                Ok(mut state) => {
                    if state.phase == RawEvt3WriterPhase::Preparing {
                        state.phase = RawEvt3WriterPhase::Finished;
                        state.latch(IncompleteReason::Cancelled);
                        let receipt = state.receipt_from_state();
                        state.receipt = Some(receipt);
                    }
                }
                Err(_) => self.shared.wake.notify_all(),
            }
            self.shared.wake.notify_all();
            if let Some(thread) = self.thread.take()
                && thread.join().is_err()
                && let Ok(mut state) = lock_state(&self.shared)
            {
                state.latch(IncompleteReason::WriterPanicked);
                state.phase = RawEvt3WriterPhase::Finished;
                let receipt = state.receipt_from_state();
                state.receipt = Some(receipt);
            }
            if let Some(path) = self.cleanup_path.take()
                && let Err(error) = remove_and_sync_container(&path)
                && let Ok(mut state) = lock_state(&self.shared)
            {
                let mut receipt = receipt_or_from_state(&state);
                receipt.outcome = RawEvt3Outcome::Incomplete(IncompleteReason::SinkFailure {
                    operation: "cleanup".to_owned(),
                    message: error.to_string(),
                    source: SinkError::from_io(&error),
                });
                state.receipt = Some(receipt);
            }
            self.prepared = None;
            return match lock_state(&self.shared) {
                Ok(state) => receipt_or_from_state(&state),
                Err(_) => poisoned_receipt(self.pool),
            };
        }
        let Some(thread) = self.thread.take() else {
            return match lock_state(&self.shared) {
                Ok(mut state) => {
                    state.latch(IncompleteReason::WriterPanicked);
                    state.phase = RawEvt3WriterPhase::Finished;
                    state.receipt_from_state()
                }
                Err(_) => poisoned_receipt(self.pool),
            };
        };
        match lock_state(&self.shared) {
            Ok(mut state) => {
                if state.phase == RawEvt3WriterPhase::Accepting {
                    match unix_time_ns() {
                        Ok(timestamp) => state.completion_unix_ns = Some(timestamp),
                        Err(source) => {
                            state.latch(IncompleteReason::InvalidCompletionTimestamp(source));
                            state.completion_unix_ns = None;
                        }
                    }
                    state.phase = RawEvt3WriterPhase::Finishing;
                }
            }
            Err(_) => {
                self.shared.wake.notify_all();
                std::mem::drop(thread.join());
                return poisoned_receipt(self.pool);
            }
        }
        self.shared.wake.notify_all();
        match thread.join() {
            Ok(()) => match lock_state(&self.shared) {
                Ok(state) => receipt_or_from_state(&state),
                Err(_) => poisoned_receipt(self.pool),
            },
            Err(_) => match lock_state(&self.shared) {
                Ok(mut state) => {
                    state.latch(IncompleteReason::WriterPanicked);
                    state.phase = RawEvt3WriterPhase::Finished;
                    state.receipt_from_state()
                }
                Err(_) => poisoned_receipt(self.pool),
            },
        }
    }
}

impl Drop for RawEvt3Writer {
    fn drop(&mut self) {
        if self.prepared.is_some() {
            self.shutdown();
            return;
        }
        if self.thread.is_some() {
            self.cancel();
            self.shutdown();
        }
    }
}

fn receipt_or_from_state(state: &State) -> RawEvt3Receipt {
    match &state.receipt {
        Some(receipt) => receipt.clone(),
        None => state.receipt_from_state(),
    }
}

fn poisoned_receipt(pool: RawEvt3PoolConfig) -> RawEvt3Receipt {
    RawEvt3Receipt {
        outcome: RawEvt3Outcome::Incomplete(IncompleteReason::WriterPanicked),
        blocks_accepted: 0,
        blocks_written: 0,
        blocks_unwritten: 0,
        payload_bytes_written: 0,
        file_bytes_written: 0,
        pool_slots: pool.slots,
        pool_slot_capacity_bytes: pool.block_capacity_bytes,
        queue_high_water_blocks: 0,
    }
}

fn create_with_sink_factory(
    path: &Path,
    spec: RawEvt3Spec,
    pool: RawEvt3PoolConfig,
    make_sink: impl FnOnce(std::fs::File) -> Box<dyn EvidenceSink>,
) -> Result<RawEvt3Writer, RawEvt3Error> {
    let sensor_clock_start = spec.sensor_clock_start;
    let evt3_initial_state = spec.evt3_initial_state;
    let (attachment_record, slots) = worker::prepare_container(&spec, &pool)?;
    let file = match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            return Err(RawEvt3Error::AlreadyExists(path.to_owned()));
        }
        Err(error) => return Err(error.into()),
    };
    let sink = make_sink(file);
    let writer = RawEvt3Writer::prepare_with_sink(
        spec,
        attachment_record,
        slots,
        pool,
        sink,
        Some(path.to_path_buf()),
    )?;
    let writer = match writer.start(sensor_clock_start, evt3_initial_state) {
        Ok(writer) => writer,
        Err(error) => return Err(cleanup_created_container(path, error)),
    };
    match writer.wait_ready() {
        Ok(()) => Ok(writer),
        Err(error) => {
            drop(writer);
            Err(cleanup_created_container(path, error))
        }
    }
}

fn validate_evt3_start(
    sensor_clock_start: Option<SensorClockStartMicros>,
    evt3_initial_state: Option<Evt3InitialState>,
) -> Result<(), RawEvt3Error> {
    if let Some(start) = sensor_clock_start
        && start.get() > crate::format::MAX_EVT3_SENSOR_TIME_US
    {
        return Err(RawEvt3Error::InvalidConfiguration(format!(
            "sensor clock start {} exceeds the 56-bit EVT3 timestamp domain",
            start.get()
        )));
    }
    if let Some(state) = evt3_initial_state {
        state.validate()?;
        if let Some(start) = sensor_clock_start
            && state.sensor_time_us != start.get()
        {
            return Err(RawEvt3Error::InvalidConfiguration(
                "EVT3 initial state sensor time disagrees with the configured sensor clock start"
                    .into(),
            ));
        }
    }
    Ok(())
}

fn cleanup_created_container(path: &Path, error: RawEvt3Error) -> RawEvt3Error {
    match remove_and_sync_container(path) {
        Ok(()) => error,
        Err(source) => RawEvt3Error::CleanupFailed {
            primary: Box::new(error),
            source,
        },
    }
}

pub fn encode_evidence_preamble(spec: &RawEvt3Spec) -> Result<Vec<u8>, RawEvt3Error> {
    let pool = RawEvt3PoolConfig {
        slots: 1,
        block_capacity_bytes: 2,
    };
    let (attachment_record, _) = worker::prepare_container(spec, &pool)?;
    worker::encode_preamble(spec, &attachment_record)
}

pub fn encode_evidence_block_record(
    sequence: u64,
    host_receipt_unix_ns: u64,
    host_receipt_monotonic_ns: u64,
    payload: &[u8],
) -> Vec<u8> {
    let mut record = Vec::with_capacity(BLOCK_RECORD_OVERHEAD_BYTES.saturating_add(payload.len()));
    crate::format::encode_block_record(
        &mut record,
        sequence,
        host_receipt_unix_ns,
        host_receipt_monotonic_ns,
        payload,
    );
    record
}

pub fn encode_evidence_completion_record(marker: CompletionMarker) -> Vec<u8> {
    let mut record = Vec::with_capacity(
        crate::format::RECORD_HEADER_BYTES
            + crate::format::COMPLETION_BODY_BYTES
            + crate::format::RECORD_TRAILER_BYTES,
    );
    crate::format::encode_completion_record(&mut record, marker);
    record
}

fn unix_time_ns() -> Result<u64, CompletionTimestampError> {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(CompletionTimestampError::BeforeUnixEpoch)?;
    let nanoseconds =
        u64::try_from(elapsed.as_nanos()).map_err(CompletionTimestampError::NanosecondsOverflow)?;
    if nanoseconds == 0 {
        Err(CompletionTimestampError::Zero)
    } else {
        Ok(nanoseconds)
    }
}
