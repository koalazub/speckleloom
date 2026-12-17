use std::{
    fs::File,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, PoisonError},
};

use crate::RawEvt3Error;
use crate::format::{
    EvidenceManifest, RawEvt3Attachment, RawEvt3Spec, encode_attachment_record,
    encode_block_record, encode_completion_record, encode_header,
};
use crate::writer::state::{CompletionOutcome, Slot, StartupState, WriterShared, lock_state};
use crate::writer::{HostReceipt, IncompleteReason, RawEvt3PoolConfig, RawEvt3WriterPhase};

pub trait EvidenceSink: Send {
    fn write_record(&mut self, bytes: &[u8]) -> io::Result<()>;
    fn sync_all(&mut self) -> io::Result<()>;
    fn sync_directory(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn truncate_tail(&mut self, bytes: u64) -> io::Result<()>;
}

pub(super) struct FileSink {
    file: File,
    directory: PathBuf,
}

impl FileSink {
    pub(super) fn new(file: File, path: &Path) -> Self {
        let directory = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        Self { file, directory }
    }
}

impl EvidenceSink for FileSink {
    fn write_record(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.file.write_all(bytes)
    }

    fn sync_all(&mut self) -> io::Result<()> {
        self.file.sync_all()
    }

    fn sync_directory(&mut self) -> io::Result<()> {
        File::open(&self.directory)?.sync_all()
    }

    fn truncate_tail(&mut self, bytes: u64) -> io::Result<()> {
        let length = self.file.metadata()?.len().saturating_sub(bytes);
        self.file.set_len(length)
    }
}

pub(super) fn prepare_container(
    spec: &RawEvt3Spec,
    pool: &RawEvt3PoolConfig,
) -> Result<(Vec<u8>, Vec<Slot>), RawEvt3Error> {
    spec.validate()?;
    pool.validate()?;
    let _ = EvidenceManifest::assemble(spec)?;
    let attachment_record = encode_attachment_record_bytes(spec);
    let slots = (0..pool.slots)
        .map(|_| Slot {
            buffer: Vec::with_capacity(pool.block_capacity_bytes),
            sequence: 0,
            receipt: HostReceipt {
                unix_ns: 0,
                monotonic_ns: 0,
            },
        })
        .collect();
    Ok((attachment_record, slots))
}

fn encode_attachment_record_bytes(spec: &RawEvt3Spec) -> Vec<u8> {
    let mut record = Vec::new();
    if spec.version.supports_attachments() {
        let mut ordered: Vec<&RawEvt3Attachment> = spec.attachments.iter().collect();
        ordered.sort_by_key(|attachment| attachment.kind.code());
        encode_attachment_record(&mut record, &ordered);
    }
    record
}

pub(super) fn encode_preamble(
    spec: &RawEvt3Spec,
    attachment_record: &[u8],
) -> Result<Vec<u8>, RawEvt3Error> {
    let manifest = EvidenceManifest::assemble(spec)?;
    let header = spec.header();
    let mut preamble = encode_header(&header, &manifest)?;
    preamble.extend_from_slice(attachment_record);
    Ok(preamble)
}

pub(super) fn run_writer(
    mut sink: Box<dyn EvidenceSink>,
    shared: Arc<WriterShared>,
    scratch_capacity: usize,
) {
    let mut scratch = Vec::with_capacity(scratch_capacity);
    let preamble = {
        let mut state = lock_state(&shared);
        while state.phase == RawEvt3WriterPhase::Preparing && state.preamble.is_none() {
            state = shared
                .wake
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        if state.phase == RawEvt3WriterPhase::Preparing || state.preamble.is_none() {
            return;
        }
        state.preamble.take()
    };
    let Some(preamble) = preamble else {
        return;
    };
    let preamble_bytes = preamble.len() as u64;
    let startup_result = match sink.write_record(&preamble) {
        Ok(()) => match sink.sync_all() {
            Ok(()) => sink.sync_directory().map_err(|error| ("sync_directory", error)),
            Err(error) => Err(("sync_preamble", error)),
        },
        Err(error) => Err(("write_preamble", error)),
    };
    if let Err((operation, error)) = startup_result {
        let mut state = lock_state(&shared);
        state.fail_startup(operation, &error);
        drop(state);
        shared.wake.notify_all();
        return;
    }
    {
        let mut state = lock_state(&shared);
        state.preamble_bytes = preamble_bytes;
        state.startup = StartupState::Ready;
    }
    shared.wake.notify_all();
    loop {
        let job = {
            let mut state = lock_state(&shared);
            while state.ready.is_empty() && state.phase == RawEvt3WriterPhase::Accepting {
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
                Err(error) => state.latch_sink_failure("write_block", &error),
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
        if state.phase != RawEvt3WriterPhase::Finishing || state.completion_unix_ns.is_none() {
            state.latch(IncompleteReason::InvalidCompletionTimestamp);
        }
        let should_complete = state.incomplete_reason().is_none();
        let completion_marker = state.completion_marker();
        (should_complete, completion_marker)
    };
    let mut sink_failure = None;
    let mut completion_bytes = 0u64;
    let mut directory_sync_needed = false;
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
        match sink.sync_all() {
            Ok(()) => directory_sync_needed = should_complete && completion_bytes != 0,
            Err(error) => {
                if completion_bytes != 0 {
                    match sink.truncate_tail(completion_bytes) {
                        Ok(()) => {
                            completion_bytes = 0;
                            let _ = sink.sync_all();
                        }
                        Err(truncate_error) => {
                            sink_failure = Some((
                                "truncate_completion".to_owned(),
                                io::Error::new(
                                    truncate_error.kind(),
                                    format!(
                                        "{error}; cannot remove unacknowledged completion marker: {truncate_error}"
                                    ),
                                ),
                            ));
                        }
                    }
                }
                if sink_failure.is_none() {
                    sink_failure = Some((operation.to_owned(), error));
                }
            }
        }
    } else {
        let _ = sink.sync_all();
    }
    if sink_failure.is_none() && directory_sync_needed {
        if let Err(error) = sink.sync_directory() {
            if completion_bytes != 0 {
                match sink.truncate_tail(completion_bytes) {
                    Ok(()) => {
                        completion_bytes = 0;
                        let _ = sink.sync_all();
                    }
                    Err(truncate_error) => {
                        sink_failure = Some((
                            "truncate_completion".to_owned(),
                            io::Error::new(
                                truncate_error.kind(),
                                format!(
                                    "{error}; cannot remove unacknowledged completion marker: {truncate_error}"
                                ),
                            ),
                        ));
                    }
                }
            }
            if sink_failure.is_none() {
                sink_failure = Some(("sync_directory".to_owned(), error));
            }
        }
    }
    let mut state = lock_state(shared);
    if let Some((operation, error)) = sink_failure {
        state.latch_sink_failure(&operation, &error);
    }
    state.completion_bytes = completion_bytes;
    if should_complete
        && completion_bytes != 0
        && state.incomplete_reason().is_none()
        && let Some(completed_unix_ns) = state.completion_unix_ns
    {
        state.outcome = CompletionOutcome::Acknowledged { completed_unix_ns };
    }
    if state.incomplete_reason().is_none()
        && !matches!(state.outcome, CompletionOutcome::Acknowledged { .. })
    {
        state.latch(IncompleteReason::SinkFailure {
            operation: "finalize".to_owned(),
            message: "completion marker was not acknowledged".to_owned(),
        });
    }
    state.phase = RawEvt3WriterPhase::Finished;
    state.receipt = Some(state.receipt_from_state());
    drop(state);
    shared.wake.notify_all();
}
