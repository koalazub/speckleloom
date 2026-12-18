use std::{
    fs::File,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::RawEvt3Error;
use crate::format::{
    EvidenceManifest, RawEvt3Attachment, RawEvt3Spec, encode_attachment_record,
    encode_block_record, encode_completion_record, encode_header,
};
use crate::writer::state::{
    CompletionOutcome, Slot, StartupState, WriterShared, lock_state, wait_state,
};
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
        let directory = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        }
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
    EvidenceManifest::assemble(spec).map(drop)?;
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
    let preamble = match lock_state(&shared) {
        Ok(mut state) => {
            while state.phase == RawEvt3WriterPhase::Preparing && state.preamble.is_none() {
                state = match wait_state(&shared, state) {
                    Ok(state) => state,
                    Err(_) => return,
                };
            }
            if state.phase == RawEvt3WriterPhase::Preparing || state.preamble.is_none() {
                return;
            }
            state.preamble.take()
        }
        Err(_) => return,
    };
    let Some(preamble) = preamble else {
        return;
    };
    let preamble_bytes = preamble.len() as u64;
    let startup_result = match sink.write_record(&preamble) {
        Ok(()) => match sink.sync_all() {
            Ok(()) => sink
                .sync_directory()
                .map_err(|error| ("sync_directory", error)),
            Err(error) => Err(("sync_preamble", error)),
        },
        Err(error) => Err(("write_preamble", error)),
    };
    if let Err((operation, error)) = startup_result {
        match lock_state(&shared) {
            Ok(mut state) => {
                state.fail_startup(operation, &error);
            }
            Err(_) => {}
        }
        shared.wake.notify_all();
        return;
    }
    match lock_state(&shared) {
        Ok(mut state) => {
            state.preamble_bytes = preamble_bytes;
            state.startup = StartupState::Ready;
        }
        Err(_) => {
            shared.wake.notify_all();
            return;
        }
    }
    shared.wake.notify_all();
    loop {
        let job = match lock_state(&shared) {
            Ok(mut state) => {
                while state.ready.is_empty() && state.phase == RawEvt3WriterPhase::Accepting {
                    state = match wait_state(&shared, state) {
                        Ok(state) => state,
                        Err(_) => {
                            shared.wake.notify_all();
                            return;
                        }
                    };
                }
                if let Some(index) = state.ready.pop_front() {
                    state.in_flight_blocks = state.in_flight_blocks.saturating_add(1);
                    let extracted = state.slots.get_mut(index).map(|slot| {
                        let sequence = slot.sequence;
                        let receipt = slot.receipt;
                        let buffer = std::mem::take(&mut slot.buffer);
                        (sequence, receipt, buffer)
                    });
                    match extracted {
                        Some((sequence, receipt, buffer)) => {
                            Some((index, sequence, receipt, buffer))
                        }
                        None => {
                            state.in_flight_blocks =
                                state.in_flight_blocks.saturating_sub(1);
                            state.latch(IncompleteReason::WriterPanicked);
                            None
                        }
                    }
                } else {
                    None
                }
            }
            Err(_) => {
                shared.wake.notify_all();
                return;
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
        match lock_state(&shared) {
            Ok(mut state) => {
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
                match state.slots.get_mut(index) {
                    Some(slot) => slot.buffer = buffer,
                    None => state.latch(IncompleteReason::WriterPanicked),
                }
                state.free.push_back(index);
                state.in_flight_blocks = state.in_flight_blocks.saturating_sub(1);
            }
            Err(_) => return,
        }
    }
    finalize(sink.as_mut(), &shared, &mut scratch);
}

fn record_sink_failure(
    failure: &mut Option<(String, io::Error)>,
    operation: &str,
    error: io::Error,
) {
    match failure {
        Some((_, existing)) => {
            let kind = error.kind();
            *existing = io::Error::new(kind, format!("{existing}; {operation} failed: {error}"));
        }
        None => *failure = Some((operation.to_owned(), error)),
    }
}

fn finalize(sink: &mut dyn EvidenceSink, shared: &Arc<WriterShared>, scratch: &mut Vec<u8>) {
    let (should_complete, completion_marker) = match lock_state(shared) {
        Ok(mut state) => {
            if state.phase != RawEvt3WriterPhase::Finishing || state.completion_unix_ns.is_none() {
                state.latch(IncompleteReason::InvalidCompletionTimestamp(
                    crate::writer::CompletionTimestampError::Unavailable,
                ));
            }
            let should_complete = state.incomplete_reason().is_none();
            let completion_marker = state.completion_marker();
            (should_complete, completion_marker)
        }
        Err(_) => return,
    };
    let mut sink_failure = None;
    let mut completion_bytes = 0u64;
    let mut directory_sync_needed = false;
    if should_complete {
        if let Err(error) = sink.sync_all() {
            record_sink_failure(&mut sink_failure, "sync_container_data", error);
        }
        if sink_failure.is_none() {
            encode_completion_record(scratch, completion_marker);
            match sink.write_record(scratch) {
                Ok(()) => completion_bytes = scratch.len() as u64,
                Err(error) => record_sink_failure(&mut sink_failure, "write_completion", error),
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
                            if let Err(sync_error) = sink.sync_all() {
                                record_sink_failure(
                                    &mut sink_failure,
                                    "sync_truncated_completion",
                                    sync_error,
                                );
                            }
                        }
                        Err(truncate_error) => {
                            record_sink_failure(
                                &mut sink_failure,
                                "truncate_completion",
                                io::Error::new(
                                    truncate_error.kind(),
                                    format!(
                                        "{error}; cannot remove unacknowledged completion marker: {truncate_error}"
                                    ),
                                ),
                            );
                        }
                    }
                }
                if sink_failure.is_none() {
                    record_sink_failure(&mut sink_failure, operation, error);
                }
            }
        }
    } else if let Err(error) = sink.sync_all() {
        record_sink_failure(&mut sink_failure, "sync_after_failure", error);
    }
    if sink_failure.is_none()
        && directory_sync_needed
        && let Err(error) = sink.sync_directory()
    {
        if completion_bytes != 0 {
            match sink.truncate_tail(completion_bytes) {
                Ok(()) => {
                    completion_bytes = 0;
                    if let Err(sync_error) = sink.sync_all() {
                        record_sink_failure(
                            &mut sink_failure,
                            "sync_truncated_completion",
                            sync_error,
                        );
                    }
                }
                Err(truncate_error) => {
                    record_sink_failure(
                        &mut sink_failure,
                        "truncate_completion",
                        io::Error::new(
                            truncate_error.kind(),
                            format!(
                                "{error}; cannot remove unacknowledged completion marker: {truncate_error}"
                            ),
                        ),
                    );
                }
            }
        }
        if sink_failure.is_none() {
            record_sink_failure(&mut sink_failure, "sync_directory", error);
        }
    }
    let Ok(mut state) = lock_state(shared) else {
        shared.wake.notify_all();
        return;
    };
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
        state.latch_sink_failure(
            "finalize",
            &io::Error::other("completion marker was not acknowledged"),
        );
    }
    state.phase = RawEvt3WriterPhase::Finished;
    state.receipt = Some(state.receipt_from_state());
    drop(state);
    shared.wake.notify_all();
}
