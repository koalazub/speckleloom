mod record;

use std::{
    fs::{self, File, Metadata},
    io::{BufReader, Cursor, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::SystemTime,
};

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

use crate::RawEvt3Error;
use crate::format::{
    COMPLETION_BODY_BYTES, CompletionMarker, ContainerHeader, ContainerVersion, Crc32,
    EvidenceManifest, RECORD_HEADER_BYTES, RECORD_TRAILER_BYTES, RawEvt3Attachment,
};

use record::{ParsedRecord, read_header, read_record};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveredBlock {
    pub sequence: u64,
    pub host_receipt_unix_ns: u64,
    pub host_receipt_monotonic_ns: u64,
    pub payload: Vec<u8>,
    pub record_offset_bytes: u64,
    pub record_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RecoveryIssue {
    #[error("completion marker is absent")]
    MissingCompletion,
    #[error("record at byte {offset_bytes} is truncated")]
    TruncatedRecord { offset_bytes: u64 },
    #[error("record at byte {offset_bytes} has an unknown magic")]
    UnexpectedRecordMagic { offset_bytes: u64 },
    #[error("record at byte {offset_bytes} has unsupported kind {kind}")]
    UnsupportedRecordKind { offset_bytes: u64, kind: u16 },
    #[error("record at byte {offset_bytes} has nonzero flags {flags:#x}")]
    InvalidRecordFlags { offset_bytes: u64, flags: u16 },
    #[error("record at byte {offset_bytes} declares an invalid {body_bytes}-byte body")]
    InvalidRecordLength { offset_bytes: u64, body_bytes: u32 },
    #[error("block at byte {offset_bytes} is invalid: {detail}")]
    InvalidBlockField { offset_bytes: u64, detail: String },
    #[error("block {sequence} at byte {offset_bytes} failed its body checksum")]
    BlockCrcMismatch { offset_bytes: u64, sequence: u64 },
    #[error("block {sequence} at byte {offset_bytes} has a missing or corrupt trailer")]
    BlockTrailerMismatch { offset_bytes: u64, sequence: u64 },
    #[error("block sequence {actual} does not follow the expected {expected}")]
    SequenceMismatch { expected: u64, actual: u64 },
    #[error("block {sequence} has a host receipt monotonic timestamp below its predecessor")]
    NonMonotonicReceipt { sequence: u64 },
    #[error("completion record at byte {offset_bytes} failed its checksum")]
    CompletionCrcMismatch { offset_bytes: u64 },
    #[error("completion record at byte {offset_bytes} has a missing or corrupt trailer")]
    CompletionTrailerMismatch { offset_bytes: u64 },
    #[error("completion record is inconsistent: {detail}")]
    CompletionMismatch { detail: String },
    #[error("attachment record is absent at byte {offset_bytes} of a version 2 container")]
    MissingAttachmentTable { offset_bytes: u64 },
    #[error(
        "attachment record at byte {offset_bytes} is not the first record of a version 2 container"
    )]
    DuplicateAttachmentTable { offset_bytes: u64 },
    #[error("attachment record at byte {offset_bytes} failed its checksum")]
    AttachmentRecordCrcMismatch { offset_bytes: u64 },
    #[error("attachment record at byte {offset_bytes} has a missing or corrupt trailer")]
    AttachmentRecordTrailerMismatch { offset_bytes: u64 },
    #[error("attachment record at byte {offset_bytes} is invalid: {detail}")]
    AttachmentField { offset_bytes: u64, detail: String },
    #[error("attachment {index} ({name:?}) at byte {offset_bytes} failed its payload checksum")]
    AttachmentCrcMismatch {
        offset_bytes: u64,
        index: usize,
        name: String,
    },
    #[error("attachment at byte {offset_bytes} has a name that is not UTF-8: {source}")]
    AttachmentUtf8 {
        offset_bytes: u64,
        #[source]
        source: std::str::Utf8Error,
    },
    #[error("{length_bytes} unexpected bytes follow the completion record at byte {offset_bytes}")]
    TrailingData {
        offset_bytes: u64,
        length_bytes: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecoveryOutcome {
    Complete(CompletionMarker),
    Incomplete(RecoveryIssue),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveredRecording {
    pub header: ContainerHeader,
    pub manifest: EvidenceManifest,
    pub attachments: Vec<RawEvt3Attachment>,
    pub blocks: Vec<RecoveredBlock>,
    pub outcome: RecoveryOutcome,
    pub file_bytes: u64,
}

impl RecoveredRecording {
    pub fn read(path: impl AsRef<Path>) -> Result<Self, RawEvt3Error> {
        let mut file = File::open(path.as_ref())?;
        let file_bytes = file.metadata()?.len();
        Self::read_from(&mut file, file_bytes)
    }

    pub fn read_bytes(bytes: &[u8]) -> Result<Self, RawEvt3Error> {
        let mut cursor = Cursor::new(bytes);
        Self::read_from(&mut cursor, bytes.len() as u64)
    }

    fn read_from(file: &mut impl Read, file_bytes: u64) -> Result<Self, RawEvt3Error> {
        let (header, manifest, header_bytes) = read_header(file)?;
        let version = ContainerVersion::from_code(header.version).ok_or_else(|| {
            RawEvt3Error::InvalidContainer(format!(
                "unsupported container version {}",
                header.version
            ))
        })?;
        let mut blocks = Vec::new();
        let mut attachments = Vec::new();
        let mut payload_crc = Crc32::new();
        let mut payload_bytes = 0u64;
        let mut last_monotonic_ns = None;
        let mut offset = header_bytes;
        let mut attachments_parsed = !version.supports_attachments();
        let outcome = loop {
            let allow_attachments = !attachments_parsed;
            match read_record(
                file,
                offset,
                blocks.len() as u64,
                last_monotonic_ns,
                version,
                allow_attachments,
            )? {
                ParsedRecord::EndOfFile => {
                    break RecoveryOutcome::Incomplete(if attachments_parsed {
                        RecoveryIssue::MissingCompletion
                    } else {
                        RecoveryIssue::MissingAttachmentTable {
                            offset_bytes: offset,
                        }
                    });
                }
                ParsedRecord::Issue(issue) => break RecoveryOutcome::Incomplete(issue),
                ParsedRecord::Attachments(parsed, record_bytes) => {
                    offset = offset.saturating_add(record_bytes);
                    attachments = parsed;
                    attachments_parsed = true;
                }
                ParsedRecord::Block(block) => {
                    if !attachments_parsed {
                        break RecoveryOutcome::Incomplete(RecoveryIssue::MissingAttachmentTable {
                            offset_bytes: offset,
                        });
                    }
                    offset = block.record_offset_bytes.saturating_add(block.record_bytes);
                    payload_crc.update(&block.payload);
                    payload_bytes = payload_bytes.saturating_add(block.payload.len() as u64);
                    last_monotonic_ns = Some(block.host_receipt_monotonic_ns);
                    blocks.push(block);
                }
                ParsedRecord::Completion(marker, record_bytes) => {
                    if !attachments_parsed {
                        break RecoveryOutcome::Incomplete(RecoveryIssue::MissingAttachmentTable {
                            offset_bytes: offset,
                        });
                    }
                    offset = offset.saturating_add(record_bytes);
                    let detail = if marker.block_count != blocks.len() as u64 {
                        Some(format!(
                            "marker reports {} blocks but {} were recovered",
                            marker.block_count,
                            blocks.len()
                        ))
                    } else if marker.payload_bytes != payload_bytes {
                        Some(format!(
                            "marker reports {payload_bytes} payload bytes but {} were recovered",
                            marker.payload_bytes
                        ))
                    } else if marker.payload_crc32 != payload_crc.finish() {
                        Some("payload checksum does not match the recovered blocks".to_owned())
                    } else {
                        None
                    };
                    if let Some(detail) = detail {
                        break RecoveryOutcome::Incomplete(RecoveryIssue::CompletionMismatch {
                            detail,
                        });
                    }
                    if file_bytes > offset {
                        break RecoveryOutcome::Incomplete(RecoveryIssue::TrailingData {
                            offset_bytes: offset,
                            length_bytes: file_bytes - offset,
                        });
                    }
                    break RecoveryOutcome::Complete(marker);
                }
            }
        };
        Ok(Self {
            header,
            manifest,
            attachments,
            blocks,
            outcome,
            file_bytes,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StreamIdentity {
    length: u64,
    modified: SystemTime,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
    #[cfg(unix)]
    changed_seconds: i64,
    #[cfg(unix)]
    changed_nanoseconds: i64,
}

fn stream_identity(metadata: &Metadata) -> Result<StreamIdentity, RawEvt3Error> {
    Ok(StreamIdentity {
        length: metadata.len(),
        modified: metadata.modified()?,
        #[cfg(unix)]
        device: metadata.dev(),
        #[cfg(unix)]
        inode: metadata.ino(),
        #[cfg(unix)]
        changed_seconds: metadata.ctime(),
        #[cfg(unix)]
        changed_nanoseconds: metadata.ctime_nsec(),
    })
}

#[derive(Debug)]
enum StreamState {
    Reading,
    Completed(CompletionMarker),
    Terminal(RecoveryIssue),
}

#[derive(Debug)]
pub struct RawEvt3Stream {
    path: PathBuf,
    identity: StreamIdentity,
    state: StreamState,
    reader: BufReader<File>,
    header: ContainerHeader,
    manifest: EvidenceManifest,
    attachments: Vec<RawEvt3Attachment>,
    version: ContainerVersion,
    file_bytes: u64,
    offset: u64,
    block_count: u64,
    payload_bytes: u64,
    payload_crc: Crc32,
    first_receipt_unix_ns: Option<u64>,
    last_receipt_unix_ns: Option<u64>,
    last_monotonic_ns: Option<u64>,
}

pub enum RawEvt3StreamItem {
    Block(RecoveredBlock),
    Complete(CompletionMarker),
}

pub struct RawEvt3StreamSummary {
    pub header: ContainerHeader,
    pub manifest: EvidenceManifest,
    pub attachments: Vec<RawEvt3Attachment>,
    pub completion: CompletionMarker,
    pub file_bytes: u64,
    pub block_count: u64,
    pub payload_bytes: u64,
    pub payload_crc32: u32,
    pub first_receipt_unix_ns: Option<u64>,
    pub last_receipt_unix_ns: Option<u64>,
}

impl RawEvt3Stream {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, RawEvt3Error> {
        let path = path.as_ref().to_path_buf();
        let file = File::open(&path)?;
        let metadata = file.metadata()?;
        let identity = stream_identity(&metadata)?;
        let file_bytes = metadata.len();
        let mut reader = BufReader::with_capacity(256 * 1024, file);
        let (header, manifest, mut offset) = read_header(&mut reader)?;
        let version = ContainerVersion::from_code(header.version).ok_or_else(|| {
            RawEvt3Error::InvalidContainer(format!(
                "unsupported container version {}",
                header.version
            ))
        })?;
        let mut attachments = Vec::new();
        if version.supports_attachments() {
            match read_record(&mut reader, offset, 0, None, version, true)? {
                ParsedRecord::Attachments(parsed, record_bytes) => {
                    offset = offset.saturating_add(record_bytes);
                    attachments = parsed;
                }
                ParsedRecord::EndOfFile => {
                    return Err(RawEvt3Error::Incomplete(
                        RecoveryIssue::MissingAttachmentTable {
                            offset_bytes: offset,
                        },
                    ));
                }
                ParsedRecord::Issue(issue) => return Err(RawEvt3Error::Incomplete(issue)),
                ParsedRecord::Block(_) | ParsedRecord::Completion(_, _) => {
                    return Err(RawEvt3Error::Incomplete(
                        RecoveryIssue::MissingAttachmentTable {
                            offset_bytes: offset,
                        },
                    ));
                }
            }
        }
        let completion_bytes =
            (RECORD_HEADER_BYTES + COMPLETION_BODY_BYTES + RECORD_TRAILER_BYTES) as u64;
        if file_bytes < completion_bytes {
            return Err(RawEvt3Error::Incomplete(RecoveryIssue::MissingCompletion));
        }
        let completion_offset = file_bytes - completion_bytes;
        let mut tail = File::open(&path)?;
        tail.seek(SeekFrom::Start(completion_offset))?;
        match read_record(&mut tail, completion_offset, 0, None, version, false)? {
            ParsedRecord::Completion(_, record_bytes) if record_bytes == completion_bytes => {}
            ParsedRecord::Issue(issue) => return Err(RawEvt3Error::Incomplete(issue)),
            ParsedRecord::EndOfFile
            | ParsedRecord::Attachments(_, _)
            | ParsedRecord::Block(_)
            | ParsedRecord::Completion(_, _) => {
                return Err(RawEvt3Error::Incomplete(RecoveryIssue::MissingCompletion));
            }
        }
        Ok(Self {
            path,
            identity,
            state: StreamState::Reading,
            reader,
            header,
            manifest,
            attachments,
            version,
            file_bytes,
            offset,
            block_count: 0,
            payload_bytes: 0,
            payload_crc: Crc32::new(),
            first_receipt_unix_ns: None,
            last_receipt_unix_ns: None,
            last_monotonic_ns: None,
        })
    }

    pub fn header(&self) -> &ContainerHeader {
        &self.header
    }

    pub fn manifest(&self) -> &EvidenceManifest {
        &self.manifest
    }

    pub fn attachments(&self) -> &[RawEvt3Attachment] {
        &self.attachments
    }

    pub fn next_item(&mut self) -> Result<Option<RawEvt3StreamItem>, RawEvt3Error> {
        match &self.state {
            StreamState::Terminal(issue) => return Err(RawEvt3Error::Incomplete(issue.clone())),
            StreamState::Completed(_) => return Ok(None),
            StreamState::Reading => {}
        }
        let result = self.next_item_inner();
        if let Err(RawEvt3Error::Incomplete(issue)) = &result {
            self.state = StreamState::Terminal(issue.clone());
        }
        result
    }

    fn next_item_inner(&mut self) -> Result<Option<RawEvt3StreamItem>, RawEvt3Error> {
        match read_record(
            &mut self.reader,
            self.offset,
            self.block_count,
            self.last_monotonic_ns,
            self.version,
            false,
        )? {
            ParsedRecord::EndOfFile => {
                Err(RawEvt3Error::Incomplete(RecoveryIssue::MissingCompletion))
            }
            ParsedRecord::Issue(issue) => Err(RawEvt3Error::Incomplete(issue)),
            ParsedRecord::Attachments(_, _) => Err(RawEvt3Error::Incomplete(
                RecoveryIssue::DuplicateAttachmentTable {
                    offset_bytes: self.offset,
                },
            )),
            ParsedRecord::Block(block) => {
                self.offset = block.record_offset_bytes.saturating_add(block.record_bytes);
                self.payload_crc.update(&block.payload);
                self.payload_bytes = self
                    .payload_bytes
                    .saturating_add(block.payload.len() as u64);
                self.block_count = self.block_count.saturating_add(1);
                self.first_receipt_unix_ns
                    .get_or_insert(block.host_receipt_unix_ns);
                self.last_receipt_unix_ns = Some(block.host_receipt_unix_ns);
                self.last_monotonic_ns = Some(block.host_receipt_monotonic_ns);
                Ok(Some(RawEvt3StreamItem::Block(block)))
            }
            ParsedRecord::Completion(marker, record_bytes) => {
                self.offset = self.offset.saturating_add(record_bytes);
                let detail = if marker.block_count != self.block_count {
                    Some(format!(
                        "marker reports {} blocks but {} were recovered",
                        marker.block_count, self.block_count
                    ))
                } else if marker.payload_bytes != self.payload_bytes {
                    Some(format!(
                        "marker reports {} payload bytes but {} were recovered",
                        marker.payload_bytes, self.payload_bytes
                    ))
                } else if marker.payload_crc32 != self.payload_crc.finish() {
                    Some("payload checksum does not match the recovered blocks".to_owned())
                } else {
                    None
                };
                if let Some(detail) = detail {
                    return Err(RawEvt3Error::Incomplete(
                        RecoveryIssue::CompletionMismatch { detail },
                    ));
                }
                if self.file_bytes > self.offset {
                    return Err(RawEvt3Error::Incomplete(RecoveryIssue::TrailingData {
                        offset_bytes: self.offset,
                        length_bytes: self.file_bytes - self.offset,
                    }));
                }
                self.state = StreamState::Completed(marker);
                Ok(Some(RawEvt3StreamItem::Complete(marker)))
            }
        }
    }

    pub fn finish(self) -> Result<RawEvt3StreamSummary, RawEvt3Error> {
        let after = fs::metadata(&self.path)?;
        if stream_identity(&after)? != self.identity {
            return Err(RawEvt3Error::ChangedDuringRead);
        }
        let StreamState::Completed(completion) = self.state else {
            return Err(RawEvt3Error::Incomplete(RecoveryIssue::MissingCompletion));
        };
        Ok(RawEvt3StreamSummary {
            header: self.header,
            manifest: self.manifest,
            attachments: self.attachments,
            completion,
            file_bytes: self.file_bytes,
            block_count: self.block_count,
            payload_bytes: self.payload_bytes,
            payload_crc32: self.payload_crc.finish(),
            first_receipt_unix_ns: self.first_receipt_unix_ns,
            last_receipt_unix_ns: self.last_receipt_unix_ns,
        })
    }
}
