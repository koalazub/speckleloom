use std::fmt;

use crate::digest::OutputHash;

use super::codecs::{
    Crc32, McapArtifactSummary, McapChannel, PIEZO_MAX_RECORD_BYTES, PiezoSample,
    RAW_MAX_BLOCK_PAYLOAD_BYTES, RRD_FOOTER_TAG, RRD_HEADER_TAG, RawEvidenceSummary,
    ReplayIndexSummary, RrdArtifactSummary, content_digest, encode_mcap_footer, encode_mcap_header,
    encode_mcap_record, encode_piezo_batch, encode_raw_block_record, encode_raw_completion_record,
    encode_raw_header, encode_replay_index, read_u32_le, validate_mcap_artifact,
    validate_piezo_payload, validate_raw_evidence, validate_replay_index, validate_rrd_artifact,
    validate_settings_bytes,
};
use super::finalization::{
    ArtifactViolation, FinalizationError, FinalizationErrorKind, FinalizationStage,
    RecordingMarker, RecordingMarkerState,
};
use super::vfs::{AppendOpen, HandleId, NodeKind, StorageError, StorageLimits, Vfs, VfsPath};

pub const PIEZO_SPOOL_SUFFIX: &str = ".piezo.partial";
pub const CHECKPOINT_SIDECAR_SUFFIX: &str = ".pcapckp";
pub const RAW_EVT3_EXTENSION: &str = "evt3";
pub const MAX_CLIP_DECODED_SENSOR_BYTES: u64 = 256 * 1024 * 1024 * 1024;
pub const MAX_CLIP_OUTPUT_PAYLOAD_BYTES: u64 = 64 * 1024 * 1024 * 1024;

fn parent_directory(path: &VfsPath) -> VfsPath {
    path.parent().unwrap_or_else(VfsPath::root)
}

fn path_error(
    stage: FinalizationStage,
    path: String,
    reason: super::vfs::PathError,
) -> FinalizationError {
    FinalizationError::storage(stage, StorageError::InvalidPath { path, reason })
}

fn remove_file_if_exists(vfs: &mut Vfs, path: &VfsPath) -> Result<(), StorageError> {
    match vfs.remove_file(path) {
        Ok(()) => Ok(()),
        Err(StorageError::NotFound { .. }) => Ok(()),
        Err(error) => Err(error),
    }
}

fn cleanup_file_with_parent_sync(
    vfs: &mut Vfs,
    path: &VfsPath,
    mut primary: FinalizationError,
) -> FinalizationError {
    if let Err(cleanup_error) = remove_file_if_exists(vfs, path) {
        primary.record_cleanup(cleanup_error);
    }
    let parent = parent_directory(path);
    if let Err(cleanup_error) = vfs.sync_dir(&parent) {
        primary.record_cleanup(cleanup_error);
    }
    primary
}

fn destination_error(
    stage: FinalizationStage,
    source: StorageError,
    destination: &VfsPath,
    retained: Option<&VfsPath>,
) -> FinalizationError {
    let kind = if matches!(&source, StorageError::AlreadyExists { .. }) {
        FinalizationErrorKind::DestinationExists
    } else {
        FinalizationErrorKind::StorageFailure
    };
    let mut error = FinalizationError::failure(stage, kind).with_destination(destination);
    error.cause = Some(source);
    if let Some(retained) = retained {
        error = error.with_retained(retained);
    }
    error
}

fn violation_error(
    stage: FinalizationStage,
    violation: ArtifactViolation,
    path: &VfsPath,
) -> FinalizationError {
    FinalizationError::validation(stage, violation).with_destination(path)
}

fn write_new_file_durable(
    vfs: &mut Vfs,
    path: &VfsPath,
    bytes: &[u8],
) -> Result<(), FinalizationError> {
    let handle = vfs.create_new_file(path).map_err(|error| {
        FinalizationError::storage(FinalizationStage::CreateTemporary, error)
            .with_destination(path)
            .with_retained(path)
    })?;
    let write_result = vfs.write_all(handle, bytes);
    let flush_result = if write_result.is_ok() {
        vfs.flush(handle)
    } else {
        Ok(())
    };
    let sync_result = if write_result.is_ok() && flush_result.is_ok() {
        vfs.sync_file(handle)
    } else {
        Ok(())
    };
    let close_error = vfs.close(handle).err();
    let mut error = if let Err(error) = write_result {
        Some(
            FinalizationError::storage(FinalizationStage::WriteArtifact, error)
                .with_destination(path)
                .with_retained(path),
        )
    } else if let Err(error) = flush_result {
        Some(
            FinalizationError::storage(FinalizationStage::FlushArtifact, error)
                .with_destination(path)
                .with_retained(path),
        )
    } else if let Err(error) = sync_result {
        Some(
            FinalizationError::storage(FinalizationStage::SyncArtifact, error)
                .with_destination(path)
                .with_retained(path),
        )
    } else {
        None
    };
    if let Some(mut primary) = error.take() {
        if let Some(close_error) = close_error {
            primary.record_cleanup(close_error);
        }
        if let Err(cleanup_error) = remove_file_if_exists(vfs, path) {
            primary.record_cleanup(cleanup_error);
        }
        let parent = parent_directory(path);
        if let Err(cleanup_error) = vfs.sync_dir(&parent) {
            primary.record_cleanup(cleanup_error);
        }
        return Err(primary);
    }
    if let Some(error) = close_error {
        let mut primary = FinalizationError::storage(FinalizationStage::CloseArtifact, error)
            .with_destination(path)
            .with_retained(path);
        if let Err(cleanup_error) = remove_file_if_exists(vfs, path) {
            primary.record_cleanup(cleanup_error);
        }
        let parent = parent_directory(path);
        if let Err(cleanup_error) = vfs.sync_dir(&parent) {
            primary.record_cleanup(cleanup_error);
        }
        return Err(primary);
    }
    Ok(())
}

pub trait EvidenceSink {
    fn write_record(&mut self, bytes: &[u8]) -> Result<(), StorageError>;
    fn sync_all(&mut self) -> Result<(), StorageError>;
    fn truncate_tail(&mut self, bytes: u64) -> Result<(), StorageError>;
}

pub struct VirtualEvidenceSink<'a> {
    vfs: &'a mut Vfs,
    handle: HandleId,
}

impl<'a> VirtualEvidenceSink<'a> {
    pub fn new(vfs: &'a mut Vfs, handle: HandleId) -> Self {
        Self { vfs, handle }
    }

    pub fn close(self) -> Result<(), StorageError> {
        self.vfs.close(self.handle)
    }
}

impl EvidenceSink for VirtualEvidenceSink<'_> {
    fn write_record(&mut self, bytes: &[u8]) -> Result<(), StorageError> {
        self.vfs.write_all(self.handle, bytes)
    }

    fn sync_all(&mut self) -> Result<(), StorageError> {
        self.vfs.sync_file(self.handle)
    }

    fn truncate_tail(&mut self, bytes: u64) -> Result<(), StorageError> {
        self.vfs.truncate_tail(self.handle, bytes)
    }
}

pub fn raw_evidence_path(recording_path: &VfsPath) -> Result<VfsPath, FinalizationError> {
    if recording_path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case(RAW_EVT3_EXTENSION))
    {
        return Err(FinalizationError::failure(
            FinalizationStage::ReserveDestination,
            FinalizationErrorKind::PreconditionFailed,
        )
        .with_destination(recording_path));
    }
    let raw_path = recording_path
        .with_extension(RAW_EVT3_EXTENSION)
        .map_err(|reason| {
            path_error(
                FinalizationStage::ReserveDestination,
                format!("{}.{}", recording_path.as_str(), RAW_EVT3_EXTENSION),
                reason,
            )
            .with_destination(recording_path)
        })?;
    if raw_path == *recording_path {
        return Err(FinalizationError::failure(
            FinalizationStage::ReserveDestination,
            FinalizationErrorKind::PreconditionFailed,
        )
        .with_destination(recording_path));
    }
    Ok(raw_path)
}

pub fn piezo_spool_path(recording_path: &VfsPath) -> Result<VfsPath, FinalizationError> {
    recording_path
        .with_suffix(PIEZO_SPOOL_SUFFIX)
        .map_err(|reason| {
            path_error(
                FinalizationStage::ReserveDestination,
                format!("{}{}", recording_path.as_str(), PIEZO_SPOOL_SUFFIX),
                reason,
            )
            .with_destination(recording_path)
        })
}

pub fn checkpoint_sidecar_path(output: &VfsPath) -> Result<VfsPath, FinalizationError> {
    output
        .with_suffix(CHECKPOINT_SIDECAR_SUFFIX)
        .map_err(|reason| {
            path_error(
                FinalizationStage::ReserveDestination,
                format!("{}{}", output.as_str(), CHECKPOINT_SIDECAR_SUFFIX),
                reason,
            )
            .with_destination(output)
        })
}

pub fn clip_temporary_path(
    output: &VfsPath,
    process_id: u32,
    unique: u64,
) -> Result<VfsPath, FinalizationError> {
    let name = output.file_name().unwrap_or("clip");
    let temporary_name = format!(".{name}.{process_id}.{unique}.partial");
    let parent = parent_directory(output);
    if parent.is_root() {
        VfsPath::parse(&temporary_name)
    } else {
        parent.join(&temporary_name)
    }
    .map_err(|reason| {
        path_error(
            FinalizationStage::ReserveDestination,
            temporary_name.to_string(),
            reason,
        )
        .with_destination(output)
    })
}

pub fn settings_temp_path(
    path: &VfsPath,
    process_id: u32,
    sequence: u64,
) -> Result<VfsPath, FinalizationError> {
    path.with_extension(&format!("{process_id}.{sequence}.tmp"))
        .map_err(|reason| {
            path_error(
                FinalizationStage::CreateTemporary,
                format!("{}.{process_id}.{sequence}.tmp", path.as_str()),
                reason,
            )
            .with_destination(path)
        })
}

pub fn settings_corrupt_backup_path(
    path: &VfsPath,
    process_id: u32,
    sequence: u64,
) -> Result<VfsPath, FinalizationError> {
    path.with_extension(&format!("{process_id}.{sequence}.corrupt"))
        .map_err(|reason| {
            path_error(
                FinalizationStage::ReserveDestination,
                format!("{}.{process_id}.{sequence}.corrupt", path.as_str()),
                reason,
            )
            .with_destination(path)
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawCompletionMarker {
    pub block_count: u64,
    pub payload_bytes: u64,
    pub completed_unix_ns: u64,
    pub payload_crc32: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawEvidenceReceipt {
    pub path: VfsPath,
    pub marker: RawCompletionMarker,
    pub blocks_written: u64,
    pub payload_bytes: u64,
    pub file_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawEvidencePhase {
    Accepting,
    Incomplete,
    Complete,
}

pub enum RawEvidenceState {
    Accepting {
        handle: HandleId,
        next_sequence: u64,
        blocks: u64,
        payload_bytes: u64,
        payload_crc: Crc32,
        file_bytes: u64,
        last_receipt_monotonic_ns: Option<u64>,
    },
    Incomplete {
        handle: HandleId,
        failure: Box<FinalizationError>,
        blocks: u64,
        payload_bytes: u64,
        file_bytes: u64,
    },
    Complete {
        receipt: RawEvidenceReceipt,
    },
}

pub struct RawEvt3Recording {
    path: VfsPath,
    state: RawEvidenceState,
}

fn raw_session_id(raw_path: &VfsPath, created_unix_ns: u64) -> [u8; 16] {
    let mut material = Vec::with_capacity(raw_path.as_str().len() + 8);
    material.extend_from_slice(raw_path.as_str().as_bytes());
    material.extend_from_slice(&created_unix_ns.to_le_bytes());
    let digest = content_digest(&material);
    let mut session = [0_u8; 16];
    for (slot, byte) in session.iter_mut().zip(digest.as_bytes().iter()) {
        *slot = *byte;
    }
    if session == [0_u8; 16]
        && let Some(first) = session.first_mut()
    {
        *first = 1;
    }
    session
}

impl RawEvt3Recording {
    pub fn create(
        vfs: &mut Vfs,
        recording_path: &VfsPath,
        created_unix_ns: u64,
        width: u32,
        height: u32,
    ) -> Result<Self, FinalizationError> {
        let raw_path = raw_evidence_path(recording_path)?;
        let header = encode_raw_header(
            created_unix_ns,
            raw_session_id(&raw_path, created_unix_ns),
            width,
            height,
        )
        .map_err(|violation| {
            violation_error(FinalizationStage::ReserveDestination, violation, &raw_path)
        })?;
        let handle = vfs.create_new_file(&raw_path).map_err(|error| {
            destination_error(
                FinalizationStage::ReserveDestination,
                error,
                &raw_path,
                None,
            )
        })?;
        let startup_result = {
            let mut sink = VirtualEvidenceSink::new(vfs, handle);
            match sink.write_record(&header) {
                Ok(()) => sink.sync_all().map_err(|error| {
                    FinalizationError::storage(FinalizationStage::SyncArtifact, error)
                        .with_destination(&raw_path)
                }),
                Err(error) => Err(FinalizationError::storage(
                    FinalizationStage::WriteArtifact,
                    error,
                )
                .with_destination(&raw_path)),
            }
        };
        let startup_result = startup_result.and_then(|()| {
            let parent = parent_directory(&raw_path);
            vfs.sync_dir(&parent).map_err(|error| {
                FinalizationError::storage(FinalizationStage::SyncDirectory, error)
                    .with_destination(&raw_path)
            })
        });
        if let Err(mut error) = startup_result {
            if let Err(close_error) = vfs.close(handle) {
                error.record_cleanup(close_error);
            }
            return Err(cleanup_file_with_parent_sync(vfs, &raw_path, error));
        }
        Ok(Self {
            path: raw_path,
            state: RawEvidenceState::Accepting {
                handle,
                next_sequence: 0,
                blocks: 0,
                payload_bytes: 0,
                payload_crc: Crc32::new(),
                file_bytes: header.len() as u64,
                last_receipt_monotonic_ns: None,
            },
        })
    }

    pub fn path(&self) -> &VfsPath {
        &self.path
    }

    pub fn phase(&self) -> RawEvidencePhase {
        match self.state {
            RawEvidenceState::Accepting { .. } => RawEvidencePhase::Accepting,
            RawEvidenceState::Incomplete { .. } => RawEvidencePhase::Incomplete,
            RawEvidenceState::Complete { .. } => RawEvidencePhase::Complete,
        }
    }

    pub fn admit_block(
        &mut self,
        vfs: &mut Vfs,
        receipt_unix_ns: u64,
        receipt_monotonic_ns: u64,
        payload: &[u8],
    ) -> Result<u64, FinalizationError> {
        let (handle, sequence, blocks, payload_bytes, payload_crc, file_bytes, last_monotonic) =
            match &self.state {
                RawEvidenceState::Accepting {
                    handle,
                    next_sequence,
                    blocks,
                    payload_bytes,
                    payload_crc,
                    file_bytes,
                    last_receipt_monotonic_ns,
                } => (
                    *handle,
                    *next_sequence,
                    *blocks,
                    *payload_bytes,
                    *payload_crc,
                    *file_bytes,
                    *last_receipt_monotonic_ns,
                ),
                RawEvidenceState::Incomplete { failure, .. } => return Err((**failure).clone()),
                RawEvidenceState::Complete { .. } => {
                    return Err(FinalizationError::failure(
                        FinalizationStage::WriteArtifact,
                        FinalizationErrorKind::InvalidState,
                    )
                    .with_destination(&self.path));
                }
            };
        let violation = if payload.is_empty() {
            Some(ArtifactViolation::RawBlockEmpty)
        } else if payload.len() % 2 != 0 {
            Some(ArtifactViolation::RawBlockUnaligned {
                length_bytes: payload.len(),
            })
        } else if payload.len() > RAW_MAX_BLOCK_PAYLOAD_BYTES {
            Some(ArtifactViolation::RawBlockTooLarge {
                length_bytes: payload.len(),
                limit: RAW_MAX_BLOCK_PAYLOAD_BYTES,
            })
        } else if receipt_unix_ns == 0 {
            Some(ArtifactViolation::RawReceiptTimestampInvalid)
        } else if let Some(previous) = last_monotonic
            && receipt_monotonic_ns < previous
        {
            Some(ArtifactViolation::RawReceiptMonotonicRegression {
                previous,
                current: receipt_monotonic_ns,
            })
        } else {
            None
        };
        if let Some(violation) = violation {
            let error = violation_error(FinalizationStage::WriteArtifact, violation, &self.path);
            self.state = RawEvidenceState::Incomplete {
                handle,
                failure: Box::new(error.clone()),
                blocks,
                payload_bytes,
                file_bytes,
            };
            return Err(error);
        }
        let record =
            match encode_raw_block_record(sequence, receipt_unix_ns, receipt_monotonic_ns, payload)
            {
                Ok(record) => record,
                Err(violation) => {
                    let error =
                        violation_error(FinalizationStage::WriteArtifact, violation, &self.path);
                    self.state = RawEvidenceState::Incomplete {
                        handle,
                        failure: Box::new(error.clone()),
                        blocks,
                        payload_bytes,
                        file_bytes,
                    };
                    return Err(error);
                }
            };
        let write_result = {
            let mut sink = VirtualEvidenceSink::new(vfs, handle);
            sink.write_record(&record)
        };
        if let Err(storage_error) = write_result {
            let error = FinalizationError::storage(FinalizationStage::WriteArtifact, storage_error)
                .with_destination(&self.path);
            self.state = RawEvidenceState::Incomplete {
                handle,
                failure: Box::new(error.clone()),
                blocks,
                payload_bytes,
                file_bytes,
            };
            return Err(error);
        }
        let mut next_crc = payload_crc;
        next_crc.update(payload);
        let next_file_bytes = file_bytes.saturating_add(record.len() as u64);
        self.state = RawEvidenceState::Accepting {
            handle,
            next_sequence: sequence.saturating_add(1),
            blocks: blocks.saturating_add(1),
            payload_bytes: payload_bytes.saturating_add(payload.len() as u64),
            payload_crc: next_crc,
            file_bytes: next_file_bytes,
            last_receipt_monotonic_ns: Some(receipt_monotonic_ns),
        };
        Ok(sequence)
    }

    pub fn finish(
        mut self,
        vfs: &mut Vfs,
        completed_unix_ns: u64,
    ) -> Result<RawEvidenceReceipt, FinalizationError> {
        let state = std::mem::replace(
            &mut self.state,
            RawEvidenceState::Complete {
                receipt: RawEvidenceReceipt {
                    path: self.path.clone(),
                    marker: RawCompletionMarker {
                        block_count: 0,
                        payload_bytes: 0,
                        completed_unix_ns: 0,
                        payload_crc32: 0,
                    },
                    blocks_written: 0,
                    payload_bytes: 0,
                    file_bytes: 0,
                },
            },
        );
        match state {
            RawEvidenceState::Incomplete {
                handle, failure, ..
            } => {
                let mut error = *failure;
                if let Err(close_error) = vfs.close(handle) {
                    error.record_cleanup(close_error);
                }
                Err(error)
            }
            RawEvidenceState::Complete { receipt } => Ok(receipt),
            RawEvidenceState::Accepting {
                handle,
                blocks,
                payload_bytes,
                payload_crc,
                file_bytes,
                ..
            } => {
                if completed_unix_ns == 0 {
                    let mut error = FinalizationError::failure(
                        FinalizationStage::WriteArtifact,
                        FinalizationErrorKind::PreconditionFailed,
                    )
                    .with_destination(&self.path);
                    if let Err(close_error) = vfs.close(handle) {
                        error.record_cleanup(close_error);
                    }
                    return Err(error);
                }
                let marker = RawCompletionMarker {
                    block_count: blocks,
                    payload_bytes,
                    completed_unix_ns,
                    payload_crc32: payload_crc.finish(),
                };
                let completion_record = encode_raw_completion_record(
                    marker.block_count,
                    marker.payload_bytes,
                    marker.completed_unix_ns,
                    marker.payload_crc32,
                );
                let mut outcome: Result<(), FinalizationError> = Ok(());
                {
                    let mut sink = VirtualEvidenceSink::new(vfs, handle);
                    if let Err(error) = sink.sync_all() {
                        outcome = Err(FinalizationError::storage(
                            FinalizationStage::SyncArtifact,
                            error,
                        )
                        .with_destination(&self.path));
                    }
                    if outcome.is_ok()
                        && let Err(error) = sink.write_record(&completion_record)
                    {
                        outcome = Err(FinalizationError::storage(
                            FinalizationStage::WriteArtifact,
                            error,
                        )
                        .with_destination(&self.path));
                    }
                    if outcome.is_ok()
                        && let Err(error) = sink.sync_all()
                    {
                        let mut final_error =
                            FinalizationError::storage(FinalizationStage::SyncArtifact, error)
                                .with_destination(&self.path);
                        if let Err(truncate_error) =
                            sink.truncate_tail(completion_record.len() as u64)
                        {
                            final_error.record_cleanup(truncate_error);
                        }
                        outcome = Err(final_error);
                    }
                }
                if let Err(mut error) = outcome {
                    if let Err(close_error) = vfs.close(handle) {
                        error.record_cleanup(close_error);
                    }
                    return Err(error);
                }
                let parent = parent_directory(&self.path);
                if let Err(storage_error) = vfs.sync_dir(&parent) {
                    let mut error =
                        FinalizationError::storage(FinalizationStage::SyncDirectory, storage_error)
                            .with_destination(&self.path);
                    let cleanup_result = {
                        let mut sink = VirtualEvidenceSink::new(vfs, handle);
                        sink.truncate_tail(completion_record.len() as u64)
                            .and_then(|()| sink.sync_all())
                    };
                    if let Err(cleanup_error) = cleanup_result {
                        error.record_cleanup(cleanup_error);
                    }
                    if let Err(close_error) = vfs.close(handle) {
                        error.record_cleanup(close_error);
                    }
                    return Err(error);
                }
                if let Err(close_error) = vfs.close(handle) {
                    return Err(FinalizationError::storage(
                        FinalizationStage::CloseArtifact,
                        close_error,
                    )
                    .with_destination(&self.path));
                }
                let receipt = RawEvidenceReceipt {
                    path: self.path.clone(),
                    marker,
                    blocks_written: blocks,
                    payload_bytes,
                    file_bytes: file_bytes.saturating_add(completion_record.len() as u64),
                };
                self.state = RawEvidenceState::Complete {
                    receipt: receipt.clone(),
                };
                Ok(receipt)
            }
        }
    }
}

pub fn validate_raw_path(
    vfs: &Vfs,
    path: &VfsPath,
) -> Result<RawEvidenceSummary, FinalizationError> {
    let bytes = vfs.file_bytes(path).map_err(|error| {
        FinalizationError::storage(FinalizationStage::ValidateArtifact, error)
            .with_destination(path)
    })?;
    validate_raw_evidence(bytes)
        .map_err(|violation| violation_error(FinalizationStage::ValidateArtifact, violation, path))
}

pub fn validate_mcap_destination(path: &VfsPath) -> Result<(), FinalizationError> {
    if path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("mcap"))
    {
        Ok(())
    } else {
        Err(FinalizationError::failure(
            FinalizationStage::ReserveDestination,
            FinalizationErrorKind::PreconditionFailed,
        )
        .with_destination(path))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McapReceipt {
    pub path: VfsPath,
    pub marker_state: RecordingMarkerState,
    pub records: u64,
    pub payload_bytes: u64,
    pub bytes_written: u64,
}

pub enum McapRecordingState {
    Recording {
        handle: HandleId,
        marker: RecordingMarker,
        records: u64,
        payload_bytes: u64,
        bytes_written: u64,
    },
    Failed {
        handle: HandleId,
        marker: RecordingMarker,
        failure: Box<FinalizationError>,
        records: u64,
        payload_bytes: u64,
        bytes_written: u64,
    },
    Committed {
        receipt: McapReceipt,
    },
    Incomplete {
        failure: Box<FinalizationError>,
        bytes_written: u64,
    },
    Discarded,
}

pub struct McapRecording {
    path: VfsPath,
    state: McapRecordingState,
}

impl McapRecording {
    pub fn create(vfs: &mut Vfs, path: &VfsPath) -> Result<Self, FinalizationError> {
        validate_mcap_destination(path)?;
        let handle = vfs.create_new_file(path).map_err(|error| {
            destination_error(FinalizationStage::ReserveDestination, error, path, None)
        })?;
        let marker = match RecordingMarker::begin(vfs, path) {
            Ok(marker) => marker,
            Err(mut error) => {
                if let Err(close_error) = vfs.close(handle) {
                    error.record_cleanup(close_error);
                }
                if let Err(cleanup_error) = remove_file_if_exists(vfs, path) {
                    error.record_cleanup(cleanup_error);
                }
                let parent = parent_directory(path);
                if let Err(cleanup_error) = vfs.sync_dir(&parent) {
                    error.record_cleanup(cleanup_error);
                }
                return Err(error);
            }
        };
        let header = encode_mcap_header();
        if let Err(storage_error) = vfs.write_all(handle, &header) {
            let mut error =
                FinalizationError::storage(FinalizationStage::WriteArtifact, storage_error)
                    .with_destination(path)
                    .with_marker(&marker.paths.marker)
                    .with_recovery(&marker.paths.recovery);
            if let Err(close_error) = vfs.close(handle) {
                error.record_cleanup(close_error);
            }
            if let Err(cleanup) = RecordingMarker::discard_incomplete_output(vfs, path)
                && let Some(cleanup_error) = cleanup.cause.as_ref()
            {
                error.record_cleanup(cleanup_error.clone());
            }
            return Err(error);
        }
        Ok(Self {
            path: path.clone(),
            state: McapRecordingState::Recording {
                handle,
                marker,
                records: 0,
                payload_bytes: 0,
                bytes_written: header.len() as u64,
            },
        })
    }

    pub fn path(&self) -> &VfsPath {
        &self.path
    }

    pub fn state(&self) -> &McapRecordingState {
        &self.state
    }

    pub fn append_record(
        &mut self,
        vfs: &mut Vfs,
        channel: McapChannel,
        log_time_ns: u64,
        payload: &[u8],
    ) -> Result<(), FinalizationError> {
        let previous = std::mem::replace(&mut self.state, McapRecordingState::Discarded);
        match previous {
            McapRecordingState::Recording {
                handle,
                marker,
                records,
                payload_bytes,
                bytes_written,
            } => {
                let record = match encode_mcap_record(channel, log_time_ns, payload) {
                    Ok(record) => record,
                    Err(violation) => {
                        self.state = McapRecordingState::Recording {
                            handle,
                            marker,
                            records,
                            payload_bytes,
                            bytes_written,
                        };
                        return Err(violation_error(
                            FinalizationStage::WriteArtifact,
                            violation,
                            &self.path,
                        ));
                    }
                };
                match vfs.write_all(handle, &record) {
                    Ok(()) => {
                        self.state = McapRecordingState::Recording {
                            handle,
                            marker,
                            records: records.saturating_add(1),
                            payload_bytes: payload_bytes.saturating_add(payload.len() as u64),
                            bytes_written: bytes_written.saturating_add(record.len() as u64),
                        };
                        Ok(())
                    }
                    Err(storage_error) => {
                        let error = FinalizationError::storage(
                            FinalizationStage::WriteArtifact,
                            storage_error,
                        )
                        .with_destination(&self.path)
                        .with_marker(&marker.paths.marker)
                        .with_recovery(&marker.paths.recovery);
                        self.state = McapRecordingState::Failed {
                            handle,
                            marker,
                            failure: Box::new(error.clone()),
                            records,
                            payload_bytes,
                            bytes_written,
                        };
                        Err(error)
                    }
                }
            }
            other => {
                self.state = other;
                Err(FinalizationError::failure(
                    FinalizationStage::WriteArtifact,
                    FinalizationErrorKind::InvalidState,
                )
                .with_destination(&self.path))
            }
        }
    }

    pub fn finalize(
        &mut self,
        vfs: &mut Vfs,
        _completed_unix_ns: u64,
    ) -> Result<McapReceipt, FinalizationError> {
        let previous = std::mem::replace(&mut self.state, McapRecordingState::Discarded);
        match previous {
            McapRecordingState::Committed { receipt } => {
                self.state = McapRecordingState::Committed {
                    receipt: receipt.clone(),
                };
                Ok(receipt)
            }
            McapRecordingState::Incomplete {
                failure,
                bytes_written,
            } => {
                self.state = McapRecordingState::Incomplete {
                    failure: failure.clone(),
                    bytes_written,
                };
                Err(*failure)
            }
            McapRecordingState::Discarded => Err(FinalizationError::failure(
                FinalizationStage::CommitMarker,
                FinalizationErrorKind::InvalidState,
            )
            .with_destination(&self.path)),
            McapRecordingState::Failed {
                handle,
                marker,
                failure,
                bytes_written,
                ..
            } => {
                let mut error = *failure;
                error = error
                    .with_destination(&self.path)
                    .with_marker(&marker.paths.marker)
                    .with_recovery(&marker.paths.recovery);
                if let Err(close_error) = vfs.close(handle) {
                    error.record_cleanup(close_error);
                }
                self.state = McapRecordingState::Incomplete {
                    failure: Box::new(error.clone()),
                    bytes_written,
                };
                Err(error)
            }
            McapRecordingState::Recording {
                handle,
                mut marker,
                records,
                payload_bytes,
                bytes_written,
            } => {
                let paths = marker.paths.clone();
                let footer = encode_mcap_footer();
                let write_result = vfs.write_all(handle, &footer);
                let flush_result = if write_result.is_ok() {
                    vfs.flush(handle)
                } else {
                    Ok(())
                };
                let sync_result = if write_result.is_ok() && flush_result.is_ok() {
                    vfs.sync_file(handle)
                } else {
                    Ok(())
                };
                let close_error = vfs.close(handle).err();
                let mut step_error = if let Err(error) = write_result {
                    Some(
                        FinalizationError::storage(FinalizationStage::WriteArtifact, error)
                            .with_destination(&self.path)
                            .with_marker(&paths.marker)
                            .with_recovery(&paths.recovery),
                    )
                } else if let Err(error) = flush_result {
                    Some(
                        FinalizationError::storage(FinalizationStage::FlushArtifact, error)
                            .with_destination(&self.path)
                            .with_marker(&paths.marker)
                            .with_recovery(&paths.recovery),
                    )
                } else if let Err(error) = sync_result {
                    Some(
                        FinalizationError::storage(FinalizationStage::SyncArtifact, error)
                            .with_destination(&self.path)
                            .with_marker(&paths.marker)
                            .with_recovery(&paths.recovery),
                    )
                } else {
                    None
                };
                if let Some(mut error) = step_error.take() {
                    if let Some(close_error) = close_error {
                        error.record_cleanup(close_error);
                    }
                    self.state = McapRecordingState::Incomplete {
                        failure: Box::new(error.clone()),
                        bytes_written,
                    };
                    return Err(error);
                }
                if let Some(close_error) = close_error {
                    let error =
                        FinalizationError::storage(FinalizationStage::CloseArtifact, close_error)
                            .with_destination(&self.path)
                            .with_marker(&paths.marker)
                            .with_recovery(&paths.recovery);
                    self.state = McapRecordingState::Incomplete {
                        failure: Box::new(error.clone()),
                        bytes_written,
                    };
                    return Err(error);
                }
                let parent = parent_directory(&self.path);
                if let Err(storage_error) = vfs.sync_dir(&parent) {
                    let error =
                        FinalizationError::storage(FinalizationStage::SyncDirectory, storage_error)
                            .with_destination(&self.path)
                            .with_marker(&paths.marker)
                            .with_recovery(&paths.recovery);
                    self.state = McapRecordingState::Incomplete {
                        failure: Box::new(error.clone()),
                        bytes_written,
                    };
                    return Err(error);
                }
                if let Err(mut error) = marker.finish(vfs) {
                    error = error.with_destination(&self.path);
                    self.state = McapRecordingState::Incomplete {
                        failure: Box::new(error.clone()),
                        bytes_written,
                    };
                    return Err(error);
                }
                let receipt = McapReceipt {
                    path: self.path.clone(),
                    marker_state: marker.state(),
                    records,
                    payload_bytes,
                    bytes_written: bytes_written.saturating_add(footer.len() as u64),
                };
                self.state = McapRecordingState::Committed {
                    receipt: receipt.clone(),
                };
                Ok(receipt)
            }
        }
    }

    pub fn discard(mut self, vfs: &mut Vfs) -> Result<(), FinalizationError> {
        let previous = std::mem::replace(&mut self.state, McapRecordingState::Discarded);
        let mut first_error = None;
        match previous {
            McapRecordingState::Recording { handle, .. }
            | McapRecordingState::Failed { handle, .. } => {
                if let Err(error) = vfs.close(handle) {
                    first_error = Some(error);
                }
            }
            _ => {}
        }
        if let Err(error) = RecordingMarker::discard_incomplete_output(vfs, &self.path)
            && let Some(cleanup_error) = error.cause.as_ref()
            && first_error.is_none()
        {
            first_error = Some(cleanup_error.clone());
        }
        self.state = McapRecordingState::Discarded;
        match first_error {
            Some(error) => Err(
                FinalizationError::storage(FinalizationStage::Cleanup, error)
                    .with_destination(&self.path),
            ),
            None => Ok(()),
        }
    }
}

pub fn encode_mcap_artifact(records: &[(McapChannel, u64, &[u8])]) -> Vec<u8> {
    let mut bytes = encode_mcap_header();
    for (channel, log_time_ns, payload) in records {
        if let Ok(record) = encode_mcap_record(*channel, *log_time_ns, payload) {
            bytes.extend_from_slice(&record);
        }
    }
    bytes.extend_from_slice(&encode_mcap_footer());
    bytes
}

pub fn validate_mcap_path(
    vfs: &Vfs,
    path: &VfsPath,
) -> Result<McapArtifactSummary, FinalizationError> {
    let bytes = vfs.file_bytes(path).map_err(|error| {
        FinalizationError::storage(FinalizationStage::ValidateArtifact, error)
            .with_destination(path)
    })?;
    validate_mcap_artifact(bytes)
        .map_err(|violation| violation_error(FinalizationStage::ValidateArtifact, violation, path))
}

pub fn validate_rrd_path(
    vfs: &Vfs,
    path: &VfsPath,
    budget_bytes: u64,
) -> Result<RrdArtifactSummary, FinalizationError> {
    let bytes = vfs.file_bytes(path).map_err(|error| {
        FinalizationError::storage(FinalizationStage::ValidateArtifact, error)
            .with_destination(path)
    })?;
    validate_rrd_artifact(bytes, budget_bytes)
        .map_err(|violation| violation_error(FinalizationStage::ValidateArtifact, violation, path))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RrdArtifactReceipt {
    pub path: VfsPath,
    pub payload_bytes: u64,
    pub file_bytes: u64,
    pub payload_crc32: u32,
}

pub enum RrdWriterState {
    Writing {
        handle: HandleId,
        payload_bytes: u64,
        payload_crc: Crc32,
        file_bytes: u64,
    },
    Failed {
        handle: HandleId,
        failure: Box<FinalizationError>,
    },
    Closed,
}

pub struct RrdArtifactWriter {
    path: VfsPath,
    state: RrdWriterState,
}

impl RrdArtifactWriter {
    pub fn create_new(vfs: &mut Vfs, path: &VfsPath) -> Result<Self, FinalizationError> {
        let handle = vfs.create_new_file(path).map_err(|error| {
            destination_error(FinalizationStage::ReserveDestination, error, path, None)
        })?;
        Self::start_with_handle(vfs, path, handle)
    }

    pub fn open_existing(vfs: &mut Vfs, path: &VfsPath) -> Result<Self, FinalizationError> {
        let handle = vfs
            .open_append_file(path, AppendOpen::Existing)
            .map_err(|error| {
                FinalizationError::storage(FinalizationStage::OpenFile, error)
                    .with_destination(path)
            })?;
        Self::start_with_handle(vfs, path, handle)
    }

    fn start_with_handle(
        vfs: &mut Vfs,
        path: &VfsPath,
        handle: HandleId,
    ) -> Result<Self, FinalizationError> {
        if let Err(storage_error) = vfs.write_all(handle, &RRD_HEADER_TAG) {
            let mut error =
                FinalizationError::storage(FinalizationStage::WriteArtifact, storage_error)
                    .with_destination(path);
            if let Err(close_error) = vfs.close(handle) {
                error.record_cleanup(close_error);
            }
            return Err(error);
        }
        Ok(Self {
            path: path.clone(),
            state: RrdWriterState::Writing {
                handle,
                payload_bytes: 0,
                payload_crc: Crc32::new(),
                file_bytes: RRD_HEADER_TAG.len() as u64,
            },
        })
    }

    pub fn path(&self) -> &VfsPath {
        &self.path
    }

    pub fn append_payload(
        &mut self,
        vfs: &mut Vfs,
        payload: &[u8],
    ) -> Result<(), FinalizationError> {
        let (handle, payload_bytes, mut payload_crc, file_bytes) = match &self.state {
            RrdWriterState::Writing {
                handle,
                payload_bytes,
                payload_crc,
                file_bytes,
            } => (*handle, *payload_bytes, *payload_crc, *file_bytes),
            RrdWriterState::Failed { failure, .. } => return Err((**failure).clone()),
            RrdWriterState::Closed => {
                return Err(FinalizationError::failure(
                    FinalizationStage::WriteArtifact,
                    FinalizationErrorKind::InvalidState,
                )
                .with_destination(&self.path));
            }
        };
        if let Err(storage_error) = vfs.write_all(handle, payload) {
            let error = FinalizationError::storage(FinalizationStage::WriteArtifact, storage_error)
                .with_destination(&self.path);
            self.state = RrdWriterState::Failed {
                handle,
                failure: Box::new(error.clone()),
            };
            return Err(error);
        }
        payload_crc.update(payload);
        self.state = RrdWriterState::Writing {
            handle,
            payload_bytes: payload_bytes.saturating_add(payload.len() as u64),
            payload_crc,
            file_bytes: file_bytes.saturating_add(payload.len() as u64),
        };
        Ok(())
    }

    pub fn finish(mut self, vfs: &mut Vfs) -> Result<RrdArtifactReceipt, FinalizationError> {
        let state = std::mem::replace(&mut self.state, RrdWriterState::Closed);
        match state {
            RrdWriterState::Failed { handle, failure } => {
                let mut error = *failure;
                if let Err(close_error) = vfs.close(handle) {
                    error.record_cleanup(close_error);
                }
                Err(error)
            }
            RrdWriterState::Closed => Err(FinalizationError::failure(
                FinalizationStage::CloseArtifact,
                FinalizationErrorKind::InvalidState,
            )
            .with_destination(&self.path)),
            RrdWriterState::Writing {
                handle,
                payload_bytes,
                payload_crc,
                file_bytes,
            } => {
                let crc = payload_crc.finish();
                let mut footer = Vec::with_capacity(RRD_FOOTER_TAG.len() + 4);
                footer.extend_from_slice(&RRD_FOOTER_TAG);
                footer.extend_from_slice(&crc.to_le_bytes());
                let write_result = vfs.write_all(handle, &footer);
                let flush_result = if write_result.is_ok() {
                    vfs.flush(handle)
                } else {
                    Ok(())
                };
                let sync_result = if write_result.is_ok() && flush_result.is_ok() {
                    vfs.sync_file(handle)
                } else {
                    Ok(())
                };
                let close_error = vfs.close(handle).err();
                let mut error = if let Err(storage_error) = write_result {
                    Some(
                        FinalizationError::storage(FinalizationStage::WriteArtifact, storage_error)
                            .with_destination(&self.path),
                    )
                } else if let Err(storage_error) = flush_result {
                    Some(
                        FinalizationError::storage(FinalizationStage::FlushArtifact, storage_error)
                            .with_destination(&self.path),
                    )
                } else if let Err(storage_error) = sync_result {
                    Some(
                        FinalizationError::storage(FinalizationStage::SyncArtifact, storage_error)
                            .with_destination(&self.path),
                    )
                } else {
                    None
                };
                if let Some(mut primary) = error.take() {
                    if let Some(close_error) = close_error {
                        primary.record_cleanup(close_error);
                    }
                    return Err(primary);
                }
                if let Some(storage_error) = close_error {
                    return Err(FinalizationError::storage(
                        FinalizationStage::CloseArtifact,
                        storage_error,
                    )
                    .with_destination(&self.path));
                }
                let parent = parent_directory(&self.path);
                if let Err(storage_error) = vfs.sync_dir(&parent) {
                    return Err(FinalizationError::storage(
                        FinalizationStage::SyncDirectory,
                        storage_error,
                    )
                    .with_destination(&self.path));
                }
                let receipt = RrdArtifactReceipt {
                    path: self.path.clone(),
                    payload_bytes,
                    file_bytes: file_bytes.saturating_add(footer.len() as u64),
                    payload_crc32: crc,
                };
                Ok(receipt)
            }
        }
    }

    pub fn abort(mut self, vfs: &mut Vfs) -> Result<(), FinalizationError> {
        let state = std::mem::replace(&mut self.state, RrdWriterState::Closed);
        let mut first_error = None;
        match state {
            RrdWriterState::Writing { handle, .. } | RrdWriterState::Failed { handle, .. } => {
                if let Err(error) = vfs.close(handle) {
                    first_error = Some(error);
                }
            }
            RrdWriterState::Closed => {}
        }
        if let Err(error) = remove_file_if_exists(vfs, &self.path)
            && first_error.is_none()
        {
            first_error = Some(error);
        }
        let parent = parent_directory(&self.path);
        if let Err(error) = vfs.sync_dir(&parent)
            && first_error.is_none()
        {
            first_error = Some(error);
        }
        match first_error {
            Some(error) => Err(
                FinalizationError::storage(FinalizationStage::Cleanup, error)
                    .with_destination(&self.path),
            ),
            None => Ok(()),
        }
    }
}

pub fn write_rrd_artifact(
    vfs: &mut Vfs,
    path: &VfsPath,
    payload: &[u8],
    open: RrdOpen,
) -> Result<RrdArtifactReceipt, FinalizationError> {
    let mut writer = match open {
        RrdOpen::CreateNew => RrdArtifactWriter::create_new(vfs, path)?,
        RrdOpen::Existing => RrdArtifactWriter::open_existing(vfs, path)?,
    };
    writer.append_payload(vfs, payload)?;
    writer.finish(vfs)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RrdOpen {
    CreateNew,
    Existing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PiezoSpoolReceipt {
    pub path: VfsPath,
    pub records: u64,
    pub payload_bytes: u64,
    pub file_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PiezoSpoolSummary {
    pub path: VfsPath,
    pub records: u64,
    pub payload_bytes: u64,
    pub file_bytes: u64,
}

pub enum PiezoSpoolState {
    Open {
        handle: HandleId,
        records: u64,
        payload_bytes: u64,
        file_bytes: u64,
    },
    Failed {
        handle: HandleId,
        failure: Box<FinalizationError>,
        records: u64,
        payload_bytes: u64,
        file_bytes: u64,
    },
    Preserved,
    Discarded,
}

pub struct PiezoSpoolWriter {
    path: VfsPath,
    state: PiezoSpoolState,
}

impl PiezoSpoolWriter {
    pub fn create_new(vfs: &mut Vfs, recording_path: &VfsPath) -> Result<Self, FinalizationError> {
        let path = piezo_spool_path(recording_path)?;
        let handle = vfs.create_new_file(&path).map_err(|error| {
            destination_error(FinalizationStage::ReserveDestination, error, &path, None)
        })?;
        Ok(Self {
            path,
            state: PiezoSpoolState::Open {
                handle,
                records: 0,
                payload_bytes: 0,
                file_bytes: 0,
            },
        })
    }

    pub fn open(vfs: &mut Vfs, recording_path: &VfsPath) -> Result<Self, FinalizationError> {
        let path = piezo_spool_path(recording_path)?;
        let existing_bytes = match vfs.symlink_metadata(&path) {
            Ok(metadata) => metadata.size_bytes,
            Err(StorageError::NotFound { .. }) => 0,
            Err(error) => {
                return Err(FinalizationError::storage(
                    FinalizationStage::InspectDestination,
                    error,
                )
                .with_destination(&path));
            }
        };
        let handle = vfs
            .open_append_file(&path, AppendOpen::CreateIfMissing)
            .map_err(|error| {
                FinalizationError::storage(FinalizationStage::ReserveDestination, error)
                    .with_destination(&path)
            })?;
        Ok(Self {
            path,
            state: PiezoSpoolState::Open {
                handle,
                records: 0,
                payload_bytes: 0,
                file_bytes: existing_bytes,
            },
        })
    }

    pub fn path(&self) -> &VfsPath {
        &self.path
    }

    pub fn append_batch(
        &mut self,
        vfs: &mut Vfs,
        samples: &[PiezoSample],
    ) -> Result<(), FinalizationError> {
        let (handle, records, payload_bytes, file_bytes) = match &self.state {
            PiezoSpoolState::Open {
                handle,
                records,
                payload_bytes,
                file_bytes,
            } => (*handle, *records, *payload_bytes, *file_bytes),
            PiezoSpoolState::Failed { failure, .. } => return Err((**failure).clone()),
            PiezoSpoolState::Preserved | PiezoSpoolState::Discarded => {
                return Err(FinalizationError::failure(
                    FinalizationStage::WriteArtifact,
                    FinalizationErrorKind::InvalidState,
                )
                .with_destination(&self.path));
            }
        };
        if samples.is_empty() {
            return Ok(());
        }
        let payload = match encode_piezo_batch(samples) {
            Ok(payload) => payload,
            Err(violation) => {
                let error =
                    violation_error(FinalizationStage::WriteArtifact, violation, &self.path);
                self.state = PiezoSpoolState::Failed {
                    handle,
                    failure: Box::new(error.clone()),
                    records,
                    payload_bytes,
                    file_bytes,
                };
                return Err(error);
            }
        };
        let length = match u32::try_from(payload.len()) {
            Ok(length) => length,
            Err(source) => {
                let error = FinalizationError::validation(
                    FinalizationStage::WriteArtifact,
                    ArtifactViolation::PiezoSpoolLengthConversion { source },
                )
                .with_destination(&self.path);
                self.state = PiezoSpoolState::Failed {
                    handle,
                    failure: Box::new(error.clone()),
                    records,
                    payload_bytes,
                    file_bytes,
                };
                return Err(error);
            }
        };
        if payload.len() > PIEZO_MAX_RECORD_BYTES {
            let error = violation_error(
                FinalizationStage::WriteArtifact,
                ArtifactViolation::PiezoSpoolRecordTooLarge {
                    length_bytes: length,
                    limit: PIEZO_MAX_RECORD_BYTES,
                },
                &self.path,
            );
            self.state = PiezoSpoolState::Failed {
                handle,
                failure: Box::new(error.clone()),
                records,
                payload_bytes,
                file_bytes,
            };
            return Err(error);
        }
        let prefix = length.to_le_bytes();
        let result = vfs
            .write_all(handle, &prefix)
            .and_then(|()| vfs.write_all(handle, &payload));
        if let Err(storage_error) = result {
            let error = FinalizationError::storage(FinalizationStage::WriteArtifact, storage_error)
                .with_destination(&self.path);
            self.state = PiezoSpoolState::Failed {
                handle,
                failure: Box::new(error.clone()),
                records,
                payload_bytes,
                file_bytes,
            };
            return Err(error);
        }
        self.state = PiezoSpoolState::Open {
            handle,
            records: records.saturating_add(1),
            payload_bytes: payload_bytes.saturating_add(payload.len() as u64),
            file_bytes: file_bytes
                .saturating_add(prefix.len() as u64)
                .saturating_add(payload.len() as u64),
        };
        Ok(())
    }

    pub fn finish(mut self, vfs: &mut Vfs) -> Result<PiezoSpoolReceipt, FinalizationError> {
        let state = std::mem::replace(&mut self.state, PiezoSpoolState::Preserved);
        match state {
            PiezoSpoolState::Failed {
                handle, failure, ..
            } => {
                let mut error = *failure;
                if let Err(close_error) = vfs.close(handle) {
                    error.record_cleanup(close_error);
                }
                Err(error)
            }
            PiezoSpoolState::Preserved | PiezoSpoolState::Discarded => {
                Err(FinalizationError::failure(
                    FinalizationStage::FlushArtifact,
                    FinalizationErrorKind::InvalidState,
                )
                .with_destination(&self.path))
            }
            PiezoSpoolState::Open {
                handle,
                records,
                payload_bytes,
                file_bytes,
            } => {
                let flush_result = vfs.flush(handle);
                let sync_result = if flush_result.is_ok() {
                    vfs.sync_file(handle)
                } else {
                    Ok(())
                };
                let close_error = vfs.close(handle).err();
                let mut error = if let Err(storage_error) = flush_result {
                    Some(
                        FinalizationError::storage(FinalizationStage::FlushArtifact, storage_error)
                            .with_destination(&self.path),
                    )
                } else if let Err(storage_error) = sync_result {
                    Some(
                        FinalizationError::storage(FinalizationStage::SyncArtifact, storage_error)
                            .with_destination(&self.path),
                    )
                } else {
                    None
                };
                if let Some(mut primary) = error.take() {
                    if let Some(close_error) = close_error {
                        primary.record_cleanup(close_error);
                    }
                    return Err(primary);
                }
                if let Some(storage_error) = close_error {
                    return Err(FinalizationError::storage(
                        FinalizationStage::CloseArtifact,
                        storage_error,
                    )
                    .with_destination(&self.path));
                }
                let parent = parent_directory(&self.path);
                if let Err(storage_error) = vfs.sync_dir(&parent) {
                    return Err(FinalizationError::storage(
                        FinalizationStage::SyncDirectory,
                        storage_error,
                    )
                    .with_destination(&self.path));
                }
                Ok(PiezoSpoolReceipt {
                    path: self.path.clone(),
                    records,
                    payload_bytes,
                    file_bytes,
                })
            }
        }
    }

    pub fn preserve(mut self, vfs: &mut Vfs) -> Result<(), FinalizationError> {
        let state = std::mem::replace(&mut self.state, PiezoSpoolState::Preserved);
        match state {
            PiezoSpoolState::Open { handle, .. } | PiezoSpoolState::Failed { handle, .. } => {
                let flush_result = vfs.flush(handle);
                let sync_result = if flush_result.is_ok() {
                    vfs.sync_file(handle)
                } else {
                    Ok(())
                };
                let close_error = vfs.close(handle).err();
                let mut error = if let Err(storage_error) = flush_result {
                    Some(
                        FinalizationError::storage(FinalizationStage::FlushArtifact, storage_error)
                            .with_destination(&self.path),
                    )
                } else if let Err(storage_error) = sync_result {
                    Some(
                        FinalizationError::storage(FinalizationStage::SyncArtifact, storage_error)
                            .with_destination(&self.path),
                    )
                } else {
                    None
                };
                if let Some(mut primary) = error.take() {
                    if let Some(close_error) = close_error {
                        primary.record_cleanup(close_error);
                    }
                    return Err(primary);
                }
                if let Some(close_error) = close_error {
                    return Err(FinalizationError::storage(
                        FinalizationStage::CloseArtifact,
                        close_error,
                    )
                    .with_destination(&self.path));
                }
                let parent = parent_directory(&self.path);
                if let Err(storage_error) = vfs.sync_dir(&parent) {
                    return Err(FinalizationError::storage(
                        FinalizationStage::SyncDirectory,
                        storage_error,
                    )
                    .with_destination(&self.path));
                }
            }
            PiezoSpoolState::Preserved | PiezoSpoolState::Discarded => {}
        }
        self.state = PiezoSpoolState::Preserved;
        Ok(())
    }

    pub fn discard(mut self, vfs: &mut Vfs) -> Result<(), FinalizationError> {
        let state = std::mem::replace(&mut self.state, PiezoSpoolState::Discarded);
        let mut first_error = None;
        match state {
            PiezoSpoolState::Open { handle, .. } | PiezoSpoolState::Failed { handle, .. } => {
                if let Err(error) = vfs.close(handle) {
                    first_error = Some(error);
                }
            }
            PiezoSpoolState::Preserved | PiezoSpoolState::Discarded => {}
        }
        if let Err(error) = remove_file_if_exists(vfs, &self.path)
            && first_error.is_none()
        {
            first_error = Some(error);
        }
        let parent = parent_directory(&self.path);
        if let Err(error) = vfs.sync_dir(&parent)
            && first_error.is_none()
        {
            first_error = Some(error);
        }
        self.state = PiezoSpoolState::Discarded;
        match first_error {
            Some(error) => Err(
                FinalizationError::storage(FinalizationStage::Cleanup, error)
                    .with_destination(&self.path),
            ),
            None => Ok(()),
        }
    }
}

pub fn read_piezo_spool(vfs: &Vfs, path: &VfsPath) -> Result<PiezoSpoolSummary, FinalizationError> {
    let bytes = vfs.file_bytes(path).map_err(|error| {
        FinalizationError::storage(FinalizationStage::ValidateArtifact, error)
            .with_destination(path)
    })?;
    let mut offset = 0_usize;
    let mut records = 0_u64;
    let mut payload_bytes = 0_u64;
    while offset < bytes.len() {
        let length = read_u32_le(&bytes, offset).ok_or_else(|| {
            violation_error(
                FinalizationStage::ValidateArtifact,
                ArtifactViolation::PiezoSpoolTruncatedHeader { offset },
                path,
            )
        })?;
        let length_usize = length as usize;
        if length_usize > PIEZO_MAX_RECORD_BYTES {
            return Err(violation_error(
                FinalizationStage::ValidateArtifact,
                ArtifactViolation::PiezoSpoolRecordTooLarge {
                    length_bytes: length,
                    limit: PIEZO_MAX_RECORD_BYTES,
                },
                path,
            ));
        }
        let payload_start = offset + 4;
        let remaining = bytes.len() - payload_start;
        let payload = bytes
            .get(payload_start..payload_start.saturating_add(length_usize))
            .ok_or_else(|| {
                violation_error(
                    FinalizationStage::ValidateArtifact,
                    ArtifactViolation::PiezoSpoolTruncatedPayload {
                        offset: payload_start,
                        declared: length,
                        remaining,
                    },
                    path,
                )
            })?;
        validate_piezo_payload(payload).map_err(|violation| {
            violation_error(FinalizationStage::ValidateArtifact, violation, path)
        })?;
        records = records.saturating_add(1);
        payload_bytes = payload_bytes.saturating_add(payload.len() as u64);
        offset = payload_start + length_usize;
    }
    Ok(PiezoSpoolSummary {
        path: path.clone(),
        records,
        payload_bytes,
        file_bytes: bytes.len() as u64,
    })
}

pub fn remove_piezo_spool(
    vfs: &mut Vfs,
    recording_path: &VfsPath,
) -> Result<(), FinalizationError> {
    let path = piezo_spool_path(recording_path)?;
    let mut first_error = None;
    if let Err(error) = remove_file_if_exists(vfs, &path) {
        first_error = Some(error);
    }
    let parent = parent_directory(&path);
    if let Err(error) = vfs.sync_dir(&parent)
        && first_error.is_none()
    {
        first_error = Some(error);
    }
    match first_error {
        Some(error) => Err(
            FinalizationError::storage(FinalizationStage::Cleanup, error).with_destination(&path),
        ),
        None => Ok(()),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsDocument(Vec<u8>);

impl SettingsDocument {
    pub fn parse(bytes: &[u8]) -> Result<Self, FinalizationError> {
        validate_settings_bytes(bytes).map_err(|violation| {
            FinalizationError::validation(FinalizationStage::ValidateArtifact, violation)
        })?;
        Ok(Self(bytes.to_vec()))
    }

    pub fn bytes(&self) -> &[u8] {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsSaveReceipt {
    pub path: VfsPath,
    pub temporary: VfsPath,
    pub bytes_written: u64,
    pub backup: Option<VfsPath>,
}

pub struct SettingsStore {
    path: VfsPath,
    process_id: u32,
    next_sequence: u64,
}

impl SettingsStore {
    pub fn new(path: &VfsPath, process_id: u32) -> Self {
        Self {
            path: path.clone(),
            process_id,
            next_sequence: 0,
        }
    }

    pub fn path(&self) -> &VfsPath {
        &self.path
    }

    fn take_sequence(&mut self) -> u64 {
        let sequence = self.next_sequence;
        self.next_sequence = self.next_sequence.saturating_add(1);
        sequence
    }

    fn existing_bytes(vfs: &Vfs, path: &VfsPath) -> Result<Option<Vec<u8>>, FinalizationError> {
        match vfs.symlink_metadata(path) {
            Err(StorageError::NotFound { .. }) => Ok(None),
            Err(error) => Err(FinalizationError::storage(
                FinalizationStage::ValidateArtifact,
                error,
            )
            .with_destination(path)),
            Ok(metadata) if metadata.kind != NodeKind::File => Err(violation_error(
                FinalizationStage::ValidateArtifact,
                ArtifactViolation::SettingsNotRegularFile,
                path,
            )),
            Ok(_) => {
                let bytes = vfs.file_bytes(path).map_err(|error| {
                    FinalizationError::storage(FinalizationStage::ValidateArtifact, error)
                        .with_destination(path)
                })?;
                Ok(Some(bytes.to_vec()))
            }
        }
    }

    pub fn load(&self, vfs: &Vfs) -> Result<Option<SettingsDocument>, FinalizationError> {
        match Self::existing_bytes(vfs, &self.path)? {
            None => Ok(None),
            Some(bytes) => {
                validate_settings_bytes(&bytes).map_err(|violation| {
                    violation_error(FinalizationStage::ValidateArtifact, violation, &self.path)
                })?;
                Ok(Some(SettingsDocument(bytes)))
            }
        }
    }

    fn write_to_unlocked(
        &mut self,
        vfs: &mut Vfs,
        bytes: &[u8],
        backup: Option<VfsPath>,
    ) -> Result<SettingsSaveReceipt, FinalizationError> {
        let parent = parent_directory(&self.path);
        if !parent.is_root() {
            vfs.create_dir_all(&parent).map_err(|error| {
                FinalizationError::storage(FinalizationStage::ReserveDestination, error)
                    .with_destination(&self.path)
            })?;
        }
        let sequence = self.take_sequence();
        let temporary = settings_temp_path(&self.path, self.process_id, sequence)?;
        write_new_file_durable(vfs, &temporary, bytes)
            .map_err(|error| error.with_destination(&self.path).with_retained(&temporary))?;
        if let Err(error) = vfs.rename(&temporary, &self.path) {
            let primary = destination_error(
                FinalizationStage::Publish,
                error,
                &self.path,
                Some(&temporary),
            );
            return Err(cleanup_file_with_parent_sync(vfs, &temporary, primary));
        }
        if let Err(storage_error) = vfs.sync_dir(&parent) {
            let mut error =
                FinalizationError::storage(FinalizationStage::SyncDirectory, storage_error)
                    .with_destination(&self.path)
                    .with_retained(&temporary);
            if let Err(cleanup_error) = vfs.sync_dir(&parent) {
                error.record_cleanup(cleanup_error);
            }
            return Err(error);
        }
        Ok(SettingsSaveReceipt {
            path: self.path.clone(),
            temporary,
            bytes_written: bytes.len() as u64,
            backup,
        })
    }

    pub fn save(
        &mut self,
        vfs: &mut Vfs,
        document: &SettingsDocument,
    ) -> Result<SettingsSaveReceipt, FinalizationError> {
        if let Some(bytes) = Self::existing_bytes(vfs, &self.path)?
            && validate_settings_bytes(&bytes).is_err()
        {
            return Err(FinalizationError::failure(
                FinalizationStage::ValidateArtifact,
                FinalizationErrorKind::RecoveryRequired,
            )
            .with_destination(&self.path));
        }
        self.write_to_unlocked(vfs, document.bytes(), None)
    }

    pub fn recover(
        &mut self,
        vfs: &mut Vfs,
        document: &SettingsDocument,
    ) -> Result<SettingsSaveReceipt, FinalizationError> {
        let Some(bytes) = Self::existing_bytes(vfs, &self.path)? else {
            return Err(FinalizationError::failure(
                FinalizationStage::ValidateArtifact,
                FinalizationErrorKind::RecoveryNotRequired,
            )
            .with_destination(&self.path));
        };
        if validate_settings_bytes(&bytes).is_ok() {
            return Err(FinalizationError::failure(
                FinalizationStage::ValidateArtifact,
                FinalizationErrorKind::RecoveryNotRequired,
            )
            .with_destination(&self.path));
        }
        let sequence = self.take_sequence();
        let backup = settings_corrupt_backup_path(&self.path, self.process_id, sequence)?;
        write_new_file_durable(vfs, &backup, &bytes)
            .map_err(|error| error.with_destination(&self.path).with_retained(&backup))?;
        self.write_to_unlocked(vfs, document.bytes(), Some(backup))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceIdentity {
    pub size_bytes: u64,
    pub revision: u64,
    pub digest: OutputHash,
}

pub fn source_identity(vfs: &Vfs, path: &VfsPath) -> Result<SourceIdentity, FinalizationError> {
    let metadata = vfs.metadata(path).map_err(|error| {
        FinalizationError::storage(FinalizationStage::ValidatePublication, error)
            .with_destination(path)
    })?;
    if metadata.kind != NodeKind::File {
        return Err(violation_error(
            FinalizationStage::ValidatePublication,
            ArtifactViolation::ReplaySourceNotRegularFile,
            path,
        ));
    }
    let bytes = vfs.file_bytes(path).map_err(|error| {
        FinalizationError::storage(FinalizationStage::ValidatePublication, error)
            .with_destination(path)
    })?;
    Ok(SourceIdentity {
        size_bytes: metadata.size_bytes,
        revision: metadata.revision,
        digest: content_digest(bytes),
    })
}

pub fn validate_source_identity(
    vfs: &Vfs,
    path: &VfsPath,
    expected: &SourceIdentity,
) -> Result<(), FinalizationError> {
    let actual = source_identity(vfs, path)?;
    if actual != *expected {
        return Err(FinalizationError::failure(
            FinalizationStage::ValidatePublication,
            FinalizationErrorKind::SourceChanged {
                path: path.clone(),
                expected: expected.digest,
                actual: actual.digest,
            },
        )
        .with_destination(path));
    }
    Ok(())
}

pub fn read_mcap_source(
    vfs: &Vfs,
    path: &VfsPath,
) -> Result<(SourceIdentity, McapArtifactSummary), FinalizationError> {
    let identity = source_identity(vfs, path)?;
    let bytes = vfs.file_bytes(path).map_err(|error| {
        FinalizationError::storage(FinalizationStage::ValidatePublication, error)
            .with_destination(path)
    })?;
    let summary = validate_mcap_artifact(bytes).map_err(|violation| {
        if violation == ArtifactViolation::McapHeaderMagicMismatch {
            violation_error(
                FinalizationStage::ValidatePublication,
                ArtifactViolation::ClipInputNotCompleteMcap,
                path,
            )
        } else {
            violation_error(FinalizationStage::ValidatePublication, violation, path)
        }
    })?;
    Ok((identity, summary))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayIndexReceipt {
    pub source: VfsPath,
    pub output: VfsPath,
    pub identity: SourceIdentity,
    pub summary: ReplayIndexSummary,
}

pub fn write_replay_index(
    vfs: &mut Vfs,
    source: &VfsPath,
    output: &VfsPath,
    payload: &[u8],
    after_validation: impl FnOnce(&mut Vfs) -> Result<(), FinalizationError>,
) -> Result<ReplayIndexReceipt, FinalizationError> {
    if output.is_root() {
        return Err(FinalizationError::failure(
            FinalizationStage::ReserveOutput,
            FinalizationErrorKind::PreconditionFailed,
        )
        .with_destination(output));
    }
    let (identity, _) = read_mcap_source(vfs, source)?;
    let bytes = encode_replay_index(
        identity.size_bytes,
        &identity.digest,
        identity.revision,
        payload,
    );
    let summary = validate_replay_index(&bytes).map_err(|violation| {
        violation_error(FinalizationStage::ValidateArtifact, violation, output)
    })?;
    let handle = vfs.create_new_file(output).map_err(|error| {
        destination_error(FinalizationStage::ReserveOutput, error, output, None)
    })?;
    let write_result = vfs.write_all(handle, &bytes);
    let flush_result = if write_result.is_ok() {
        vfs.flush(handle)
    } else {
        Ok(())
    };
    let sync_result = if write_result.is_ok() && flush_result.is_ok() {
        vfs.sync_file(handle)
    } else {
        Ok(())
    };
    let close_error = vfs.close(handle).err();
    let mut error = if let Err(error) = write_result {
        Some(
            FinalizationError::storage(FinalizationStage::WriteArtifact, error)
                .with_destination(output),
        )
    } else if let Err(error) = flush_result {
        Some(
            FinalizationError::storage(FinalizationStage::FlushArtifact, error)
                .with_destination(output),
        )
    } else if let Err(error) = sync_result {
        Some(
            FinalizationError::storage(FinalizationStage::SyncArtifact, error)
                .with_destination(output),
        )
    } else {
        None
    };
    if let Some(mut primary) = error.take() {
        if let Some(close_error) = close_error {
            primary.record_cleanup(close_error);
        }
        return Err(cleanup_file_with_parent_sync(vfs, output, primary));
    }
    if let Some(error) = close_error {
        let primary = FinalizationError::storage(FinalizationStage::CloseArtifact, error)
            .with_destination(output);
        return Err(cleanup_file_with_parent_sync(vfs, output, primary));
    }
    if let Err(error) = after_validation(vfs) {
        return Err(cleanup_file_with_parent_sync(vfs, output, error));
    }
    if let Err(error) = validate_source_identity(vfs, source, &identity) {
        return Err(cleanup_file_with_parent_sync(vfs, output, error));
    }
    let parent = parent_directory(output);
    if let Err(storage_error) = vfs.sync_dir(&parent) {
        let error = FinalizationError::storage(FinalizationStage::SyncDirectory, storage_error)
            .with_destination(output);
        return Err(cleanup_file_with_parent_sync(vfs, output, error));
    }
    Ok(ReplayIndexReceipt {
        source: source.clone(),
        output: output.clone(),
        identity,
        summary,
    })
}

pub fn validate_replay_index_path(
    vfs: &Vfs,
    path: &VfsPath,
) -> Result<ReplayIndexSummary, FinalizationError> {
    let bytes = vfs.file_bytes(path).map_err(|error| {
        FinalizationError::storage(FinalizationStage::ValidateArtifact, error)
            .with_destination(path)
    })?;
    validate_replay_index(bytes)
        .map_err(|violation| violation_error(FinalizationStage::ValidateArtifact, violation, path))
}

pub fn quarantine_artifact(
    vfs: &mut Vfs,
    source: &VfsPath,
    quarantine: &VfsPath,
) -> Result<(), FinalizationError> {
    if source.is_root() || quarantine.is_root() || source == quarantine {
        return Err(FinalizationError::failure(
            FinalizationStage::ReserveDestination,
            FinalizationErrorKind::PreconditionFailed,
        )
        .with_destination(quarantine));
    }
    match vfs.symlink_metadata(source) {
        Ok(_) => {}
        Err(error) => {
            return Err(
                FinalizationError::storage(FinalizationStage::InspectDestination, error)
                    .with_destination(source)
                    .with_retained(quarantine),
            );
        }
    }
    match vfs.symlink_metadata(quarantine) {
        Ok(_) => {
            return Err(FinalizationError::failure(
                FinalizationStage::ReserveDestination,
                FinalizationErrorKind::DestinationExists,
            )
            .with_destination(quarantine)
            .with_retained(source));
        }
        Err(StorageError::NotFound { .. }) => {}
        Err(error) => {
            return Err(
                FinalizationError::storage(FinalizationStage::InspectDestination, error)
                    .with_destination(quarantine)
                    .with_retained(source),
            );
        }
    }
    vfs.rename_no_replace(source, quarantine).map_err(|error| {
        destination_error(FinalizationStage::Publish, error, quarantine, Some(source))
    })?;
    let source_parent = parent_directory(source);
    vfs.sync_dir(&source_parent).map_err(|error| {
        FinalizationError::storage(FinalizationStage::SyncDirectory, error)
            .with_destination(quarantine)
            .with_retained(source)
    })?;
    let quarantine_parent = parent_directory(quarantine);
    if quarantine_parent != source_parent {
        vfs.sync_dir(&quarantine_parent).map_err(|error| {
            FinalizationError::storage(FinalizationStage::SyncDirectory, error)
                .with_destination(quarantine)
                .with_retained(source)
        })?;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipMode {
    OriginalEvents,
    FilteredDerived,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClipLimits {
    pub max_decoded_sensor_bytes: u64,
    pub max_output_payload_bytes: u64,
}

impl Default for ClipLimits {
    fn default() -> Self {
        Self {
            max_decoded_sensor_bytes: MAX_CLIP_DECODED_SENSOR_BYTES,
            max_output_payload_bytes: MAX_CLIP_OUTPUT_PAYLOAD_BYTES,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClipRequest {
    pub start_us: u64,
    pub end_us_exclusive: u64,
    pub mode: ClipMode,
    pub filter_count: u32,
    pub decoded_sensor_bytes: u64,
    pub output_payload_bytes: u64,
    pub limits: ClipLimits,
}

impl ClipRequest {
    fn validate(&self) -> Result<(), FinalizationError> {
        if self.end_us_exclusive <= self.start_us {
            return Err(FinalizationError::validation(
                FinalizationStage::ValidatePublication,
                ArtifactViolation::ClipWindowInvalid,
            ));
        }
        if self.mode == ClipMode::FilteredDerived && self.filter_count == 0 {
            return Err(FinalizationError::validation(
                FinalizationStage::ValidatePublication,
                ArtifactViolation::ClipFilteredWithoutFilters,
            ));
        }
        if self.decoded_sensor_bytes > self.limits.max_decoded_sensor_bytes {
            return Err(FinalizationError::validation(
                FinalizationStage::ValidatePublication,
                ArtifactViolation::ClipDecodedBudgetExceeded {
                    bytes: self.decoded_sensor_bytes,
                    limit: self.limits.max_decoded_sensor_bytes,
                },
            ));
        }
        if self.output_payload_bytes > self.limits.max_output_payload_bytes {
            return Err(FinalizationError::validation(
                FinalizationStage::ValidatePublication,
                ArtifactViolation::ClipOutputBudgetExceeded {
                    bytes: self.output_payload_bytes,
                    limit: self.limits.max_output_payload_bytes,
                },
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipExportReceipt {
    pub input: VfsPath,
    pub output: VfsPath,
    pub temporary: VfsPath,
    pub identity: SourceIdentity,
    pub bytes_written: u64,
}

pub fn export_clip(
    vfs: &mut Vfs,
    input: &VfsPath,
    output: &VfsPath,
    temporary: &VfsPath,
    request: &ClipRequest,
    clip_payload_bytes: &[u8],
    after_validation: impl FnOnce(&mut Vfs) -> Result<(), FinalizationError>,
) -> Result<ClipExportReceipt, FinalizationError> {
    request.validate()?;
    if output.is_root() || temporary.is_root() || output == temporary {
        return Err(FinalizationError::failure(
            FinalizationStage::ReserveDestination,
            FinalizationErrorKind::PreconditionFailed,
        )
        .with_destination(output));
    }
    if clip_payload_bytes.is_empty() {
        return Err(violation_error(
            FinalizationStage::ValidatePublication,
            ArtifactViolation::ClipPayloadEmpty,
            output,
        ));
    }
    let (identity, _) = read_mcap_source(vfs, input)?;
    if let Err(error) = write_new_file_durable(vfs, temporary, clip_payload_bytes) {
        return Err(error.with_destination(output).with_retained(temporary));
    }
    if let Err(error) = after_validation(vfs) {
        let final_error = error.with_destination(output).with_retained(temporary);
        return Err(cleanup_file_with_parent_sync(vfs, temporary, final_error));
    }
    if let Err(error) = validate_source_identity(vfs, input, &identity) {
        let final_error = error.with_destination(output).with_retained(temporary);
        return Err(cleanup_file_with_parent_sync(vfs, temporary, final_error));
    }
    if let Err(storage_error) = vfs.hard_link(temporary, output) {
        let primary = if matches!(&storage_error, StorageError::AlreadyExists { .. }) {
            destination_error(
                FinalizationStage::Publish,
                storage_error,
                output,
                Some(temporary),
            )
        } else {
            FinalizationError::storage(FinalizationStage::Publish, storage_error)
                .with_destination(output)
                .with_retained(temporary)
        };
        return Err(cleanup_file_with_parent_sync(vfs, temporary, primary));
    }
    let parent = parent_directory(output);
    if let Err(storage_error) = vfs.sync_dir(&parent) {
        let mut error = FinalizationError::storage(FinalizationStage::SyncDirectory, storage_error)
            .with_destination(output)
            .with_retained(temporary);
        error.recovery_retained = true;
        error.publication_incomplete = true;
        return Err(error);
    }
    if let Err(storage_error) = vfs.remove_file(temporary) {
        return Err(
            FinalizationError::storage(FinalizationStage::RemoveTemporary, storage_error)
                .with_destination(output)
                .with_retained(temporary),
        );
    }
    if let Err(storage_error) = vfs.sync_dir(&parent) {
        let mut error = FinalizationError::storage(FinalizationStage::SyncDirectory, storage_error)
            .with_destination(output)
            .with_retained(temporary);
        error.publication_incomplete = true;
        return Err(error);
    }
    Ok(ClipExportReceipt {
        input: input.clone(),
        output: output.clone(),
        temporary: temporary.clone(),
        identity,
        bytes_written: clip_payload_bytes.len() as u64,
    })
}

pub fn virtual_storage_with_defaults() -> Result<Vfs, super::vfs::StorageLimitsError> {
    Vfs::new(StorageLimits::default())
}

impl fmt::Display for ClipMode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OriginalEvents => formatter.write_str("original_unfiltered"),
            Self::FilteredDerived => formatter.write_str("derived_filtered"),
        }
    }
}
