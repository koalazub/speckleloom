use std::{
    collections::VecDeque,
    fs::{File, OpenOptions},
    io,
    io::Write,
    path::Path,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread::{self, JoinHandle},
    time::{SystemTime, UNIX_EPOCH},
};

use crate::RawEvt3Error;
use crate::format::{
    BLOCK_RECORD_OVERHEAD_BYTES, CompletionMarker, ContainerHeader, Crc32,
    DEFAULT_BLOCK_CAPACITY_BYTES, DEFAULT_POOL_SLOTS, EvidenceManifest, MAX_BLOCK_PAYLOAD_BYTES,
    MAX_POOL_BYTES, MAX_POOL_SLOTS, RawEvt3Attachment, RawEvt3Spec, encode_attachment_record,
    encode_block_record, encode_completion_record, encode_header,
};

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
}

impl Default for RawEvt3PoolConfig {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl RawEvt3PoolConfig {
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

pub(crate) trait EvidenceSink: Send {
    fn write_record(&mut self, bytes: &[u8]) -> io::Result<()>;
    fn sync_all(&mut self) -> io::Result<()>;
}

struct FileSink {
    file: File,
}

impl EvidenceSink for FileSink {
    fn write_record(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.file.write_all(bytes)
    }

    fn sync_all(&mut self) -> io::Result<()> {
        self.file.sync_all()
    }
}

struct Slot {
    buffer: Vec<u8>,
    sequence: u64,
    receipt: HostReceipt,
}

enum Phase {
    Accepting,
    Finishing(Option<u64>),
    Finished,
}

struct State {
    phase: Phase,
    incomplete: Option<IncompleteReason>,
    slot_capacity_bytes: usize,
    free: VecDeque<usize>,
    ready: VecDeque<usize>,
    slots: Vec<Slot>,
    next_sequence: u64,
    accepted_blocks: u64,
    written_blocks: u64,
    in_flight_blocks: usize,
    payload_bytes_written: u64,
    preamble_bytes: u64,
    record_bytes: u64,
    completion_bytes: u64,
    payload_crc: Crc32,
    last_receipt_monotonic_ns: Option<u64>,
    completion_unix_ns: Option<u64>,
    completion_acknowledged: bool,
    queue_high_water_blocks: usize,
    receipt: Option<RawEvt3Receipt>,
}

struct WriterShared {
    state: Mutex<State>,
    wake: Condvar,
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
        let (header, manifest, slots) = prepare(&spec, &pool)?;
        let preamble = encode_preamble(&header, &manifest, &spec)?;
        let path = path.as_ref();
        let file = match OpenOptions::new().write(true).create_new(true).open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                return Err(RawEvt3Error::AlreadyExists(path.to_owned()));
            }
            Err(error) => return Err(error.into()),
        };
        let mut sink = FileSink { file };
        sink.write_record(&preamble)?;
        sink.sync_all()?;
        Self::start(pool, slots, preamble.len() as u64, Box::new(sink))
    }

    #[cfg(test)]
    pub(crate) fn create_with_sink(
        spec: RawEvt3Spec,
        pool: RawEvt3PoolConfig,
        mut sink: Box<dyn EvidenceSink>,
    ) -> Result<Self, RawEvt3Error> {
        let (header, manifest, slots) = prepare(&spec, &pool)?;
        let preamble = encode_preamble(&header, &manifest, &spec)?;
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
        let free = (0..slots.len()).collect();
        let shared = Arc::new(WriterShared {
            state: Mutex::new(State {
                phase: Phase::Accepting,
                incomplete: None,
                slot_capacity_bytes: pool.block_capacity_bytes,
                free,
                ready: VecDeque::new(),
                slots,
                next_sequence: 0,
                accepted_blocks: 0,
                written_blocks: 0,
                in_flight_blocks: 0,
                payload_bytes_written: 0,
                preamble_bytes,
                record_bytes: 0,
                completion_bytes: 0,
                payload_crc: Crc32::new(),
                last_receipt_monotonic_ns: None,
                completion_unix_ns: None,
                completion_acknowledged: false,
                queue_high_water_blocks: 0,
                receipt: None,
            }),
            wake: Condvar::new(),
        });
        let thread_shared = shared.clone();
        let scratch_capacity = BLOCK_RECORD_OVERHEAD_BYTES + pool.block_capacity_bytes;
        let thread = thread::Builder::new()
            .name("native-raw-evt3-writer".to_owned())
            .spawn(move || run_writer(sink, thread_shared, scratch_capacity))?;
        Ok(Self {
            shared,
            thread: Some(thread),
            pool,
        })
    }

    pub fn admit_block(&self, receipt: HostReceipt, bytes: &[u8]) -> Result<u64, AdmissionError> {
        let mut state = lock_state(&self.shared);
        if let Some(reason) = &state.incomplete {
            return Err(AdmissionError::Incomplete(reason.clone()));
        }
        if !matches!(state.phase, Phase::Accepting) {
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
            latch(&mut state, reason.clone());
            self.shared.wake.notify_all();
            return Err(AdmissionError::Incomplete(reason));
        }
        let Some(index) = state.free.pop_front() else {
            let reason = IncompleteReason::PoolExhausted {
                slots: self.pool.slots,
            };
            latch(&mut state, reason.clone());
            self.shared.wake.notify_all();
            return Err(AdmissionError::Incomplete(reason));
        };
        let sequence = state.next_sequence;
        let Some(next_sequence) = sequence.checked_add(1) else {
            state.free.push_front(index);
            let reason = IncompleteReason::SequenceExhausted;
            latch(&mut state, reason.clone());
            self.shared.wake.notify_all();
            return Err(AdmissionError::Incomplete(reason));
        };
        state.next_sequence = next_sequence;
        let slot = &mut state.slots[index];
        slot.buffer.clear();
        slot.buffer.extend_from_slice(bytes);
        slot.sequence = sequence;
        slot.receipt = receipt;
        state.ready.push_back(index);
        state.accepted_blocks = state.accepted_blocks.saturating_add(1);
        state.last_receipt_monotonic_ns = Some(receipt.monotonic_ns);
        state.queue_high_water_blocks = state
            .queue_high_water_blocks
            .max(state.ready.len().saturating_add(state.in_flight_blocks));
        self.shared.wake.notify_one();
        Ok(sequence)
    }

    pub fn cancel(&self) {
        let mut state = lock_state(&self.shared);
        if matches!(state.phase, Phase::Accepting) {
            latch(&mut state, IncompleteReason::Cancelled);
            self.shared.wake.notify_all();
        }
    }

    pub fn stats(&self) -> RawEvt3WriterStats {
        let state = lock_state(&self.shared);
        RawEvt3WriterStats {
            phase: match state.phase {
                Phase::Accepting => RawEvt3WriterPhase::Accepting,
                Phase::Finishing(_) => RawEvt3WriterPhase::Finishing,
                Phase::Finished => RawEvt3WriterPhase::Finished,
            },
            incomplete: state.incomplete.clone(),
            pool_slots: self.pool.slots,
            pool_slot_capacity_bytes: self.pool.block_capacity_bytes,
            free_slots: state.free.len(),
            ready_blocks: state.ready.len(),
            in_flight_blocks: state.in_flight_blocks,
            accepted_blocks: state.accepted_blocks,
            written_blocks: state.written_blocks,
            payload_bytes_written: state.payload_bytes_written,
            queue_high_water_blocks: state.queue_high_water_blocks,
        }
    }

    pub fn finish(mut self) -> RawEvt3Receipt {
        self.shutdown()
    }

    fn shutdown(&mut self) -> RawEvt3Receipt {
        let Some(thread) = self.thread.take() else {
            let mut state = lock_state(&self.shared);
            latch(&mut state, IncompleteReason::WriterPanicked);
            state.phase = Phase::Finished;
            return receipt_from_state(&state);
        };
        {
            let mut state = lock_state(&self.shared);
            if matches!(state.phase, Phase::Accepting) {
                let timestamp = unix_time_ns();
                if timestamp.is_none() {
                    latch(&mut state, IncompleteReason::InvalidCompletionTimestamp);
                }
                state.completion_unix_ns = timestamp;
                state.phase = Phase::Finishing(timestamp);
            }
        }
        self.shared.wake.notify_all();
        match thread.join() {
            Ok(()) => {
                let state = lock_state(&self.shared);
                state
                    .receipt
                    .clone()
                    .unwrap_or_else(|| receipt_from_state(&state))
            }
            Err(_) => {
                let mut state = lock_state(&self.shared);
                latch(&mut state, IncompleteReason::WriterPanicked);
                state.phase = Phase::Finished;
                receipt_from_state(&state)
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

fn encode_preamble(
    header: &ContainerHeader,
    manifest: &EvidenceManifest,
    spec: &RawEvt3Spec,
) -> Result<Vec<u8>, RawEvt3Error> {
    let mut preamble = encode_header(header, manifest)?;
    if spec.version.supports_attachments() {
        let ordered = ordered_attachments(&spec.attachments);
        let mut record = Vec::new();
        encode_attachment_record(&mut record, &ordered);
        preamble.extend_from_slice(&record);
    }
    Ok(preamble)
}

fn ordered_attachments(attachments: &[RawEvt3Attachment]) -> Vec<&RawEvt3Attachment> {
    let mut ordered: Vec<&RawEvt3Attachment> = attachments.iter().collect();
    ordered.sort_by_key(|attachment| attachment.kind.code());
    ordered
}

fn prepare(
    spec: &RawEvt3Spec,
    pool: &RawEvt3PoolConfig,
) -> Result<(ContainerHeader, EvidenceManifest, Vec<Slot>), RawEvt3Error> {
    spec.validate()?;
    pool.validate()?;
    let manifest = EvidenceManifest::assemble(spec)?;
    let header = spec.header();
    let slots = (0..pool.slots)
        .map(|_| {
            let mut buffer = vec![0u8; pool.block_capacity_bytes];
            buffer.clear();
            Slot {
                buffer,
                sequence: 0,
                receipt: HostReceipt {
                    unix_ns: 0,
                    monotonic_ns: 0,
                },
            }
        })
        .collect();
    Ok((header, manifest, slots))
}

fn run_writer(sink: Box<dyn EvidenceSink>, shared: Arc<WriterShared>, scratch_capacity: usize) {
    let mut sink = sink;
    let mut scratch = Vec::with_capacity(scratch_capacity);
    loop {
        let job = {
            let mut state = lock_state(&shared);
            while state.ready.is_empty() && matches!(state.phase, Phase::Accepting) {
                state = shared
                    .wake
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
            if let Some(index) = state.ready.pop_front() {
                state.in_flight_blocks = state.in_flight_blocks.saturating_add(1);
                let slot = &mut state.slots[index];
                let sequence = slot.sequence;
                let receipt = slot.receipt;
                let buffer = std::mem::take(&mut slot.buffer);
                Some((index, sequence, receipt, buffer))
            } else {
                None
            }
        };
        let Some((index, sequence, receipt, buffer)) = job else {
            break;
        };
        encode_block_record(
            &mut scratch,
            sequence,
            receipt.unix_ns,
            receipt.monotonic_ns,
            &buffer,
        );
        let record_bytes = scratch.len() as u64;
        let payload_length = buffer.len() as u64;
        let result = sink.write_record(&scratch);
        {
            let mut state = lock_state(&shared);
            match result {
                Ok(()) => {
                    state.payload_crc.update(&buffer);
                    state.payload_bytes_written =
                        state.payload_bytes_written.saturating_add(payload_length);
                    state.record_bytes = state.record_bytes.saturating_add(record_bytes);
                    state.written_blocks = state.written_blocks.saturating_add(1);
                }
                Err(error) => latch_sink_failure(&mut state, "write_block", &error),
            }
            state.slots[index].buffer = buffer;
            state.free.push_back(index);
            state.in_flight_blocks = state.in_flight_blocks.saturating_sub(1);
        }
    }
    finalize(sink.as_mut(), &shared, &mut scratch);
}

fn finalize(sink: &mut dyn EvidenceSink, shared: &Arc<WriterShared>, scratch: &mut Vec<u8>) {
    let (should_complete, completion_marker) = {
        let mut state = lock_state(shared);
        if !matches!(state.phase, Phase::Finishing(Some(_))) {
            latch(&mut state, IncompleteReason::InvalidCompletionTimestamp);
        }
        let should_complete = state.incomplete.is_none();
        let completion_marker = CompletionMarker {
            block_count: state.written_blocks,
            payload_bytes: state.payload_bytes_written,
            payload_crc32: state.payload_crc.finish(),
            completed_unix_ns: state.completion_unix_ns.unwrap_or_default(),
        };
        (should_complete, completion_marker)
    };
    let mut sink_failure = None;
    let mut completion_bytes = 0u64;
    if should_complete {
        if let Err(error) = sink.sync_all() {
            sink_failure = Some(("sync_container_data".to_owned(), error));
        }
        if sink_failure.is_none() {
            encode_completion_record(scratch, completion_marker);
            match sink.write_record(scratch) {
                Ok(()) => completion_bytes = scratch.len() as u64,
                Err(error) => sink_failure = Some(("write_completion".to_owned(), error)),
            }
        }
    }
    if sink_failure.is_none() {
        let operation = if should_complete && completion_bytes != 0 {
            "sync_completion"
        } else {
            "sync_container_data"
        };
        if let Err(error) = sink.sync_all() {
            sink_failure = Some((operation.to_owned(), error));
        }
    } else {
        let _ = sink.sync_all();
    }
    let mut state = lock_state(shared);
    if let Some((operation, error)) = sink_failure {
        latch_sink_failure(&mut state, &operation, &error);
    }
    state.completion_bytes = completion_bytes;
    if should_complete && completion_bytes != 0 && state.incomplete.is_none() {
        state.completion_acknowledged = true;
    }
    if state.incomplete.is_none() && !state.completion_acknowledged {
        latch(
            &mut state,
            IncompleteReason::SinkFailure {
                operation: "finalize".to_owned(),
                message: "completion marker was not acknowledged".to_owned(),
            },
        );
    }
    state.phase = Phase::Finished;
    state.receipt = Some(receipt_from_state(&state));
    shared.wake.notify_all();
}

fn latch(state: &mut State, reason: IncompleteReason) {
    if state.incomplete.is_none() {
        state.incomplete = Some(reason);
    }
}

fn latch_sink_failure(state: &mut State, operation: &str, error: &io::Error) {
    state.incomplete = Some(IncompleteReason::SinkFailure {
        operation: operation.to_owned(),
        message: error.to_string(),
    });
    while let Some(index) = state.ready.pop_front() {
        state.free.push_back(index);
    }
}

fn receipt_from_state(state: &State) -> RawEvt3Receipt {
    let outcome = match (state.completion_acknowledged, state.completion_unix_ns) {
        (true, Some(completed_unix_ns)) => RawEvt3Outcome::Complete(CompletionMarker {
            block_count: state.written_blocks,
            payload_bytes: state.payload_bytes_written,
            payload_crc32: state.payload_crc.finish(),
            completed_unix_ns,
        }),
        _ => RawEvt3Outcome::Incomplete(
            state
                .incomplete
                .clone()
                .unwrap_or(IncompleteReason::WriterPanicked),
        ),
    };
    RawEvt3Receipt {
        outcome,
        blocks_accepted: state.accepted_blocks,
        blocks_written: state.written_blocks,
        blocks_unwritten: state.accepted_blocks.saturating_sub(state.written_blocks),
        payload_bytes_written: state.payload_bytes_written,
        file_bytes_written: state
            .preamble_bytes
            .saturating_add(state.record_bytes)
            .saturating_add(state.completion_bytes),
        pool_slots: state.slots.len(),
        pool_slot_capacity_bytes: state.slot_capacity_bytes,
        queue_high_water_blocks: state.queue_high_water_blocks,
    }
}

fn lock_state(shared: &WriterShared) -> MutexGuard<'_, State> {
    shared.state.lock().unwrap_or_else(PoisonError::into_inner)
}

fn unix_time_ns() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_nanos()).ok())
        .filter(|timestamp| *timestamp != 0)
}
