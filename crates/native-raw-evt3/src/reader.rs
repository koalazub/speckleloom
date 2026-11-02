use std::{
    fs::{self, File, Metadata},
    io::{self, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::SystemTime,
};

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

use crate::RawEvt3Error;
use crate::format::{
    ATTACHMENT_ENTRY_HEADER_BYTES, ATTACHMENT_MAGIC, BLOCK_BODY_BYTES, COMPLETION_BODY_BYTES,
    COMPLETION_MAGIC, COMPLETION_MARKER, CompletionMarker, ContainerHeader, ContainerVersion,
    Crc32, EvidenceManifest, Evt3Encoding, FILE_HEADER_FIXED_BYTES, FILE_MAGIC,
    HEADER_FLAG_ATTACHMENTS, MAX_ATTACHMENT_BODY_BYTES, MAX_ATTACHMENT_BYTES,
    MAX_ATTACHMENT_NAME_BYTES, MAX_ATTACHMENTS, MAX_BLOCK_PAYLOAD_BYTES, MAX_MANIFEST_BYTES,
    MAX_SOURCE_TEXT_BYTES, RECORD_HEADER_BYTES, RECORD_KIND_ATTACHMENTS, RECORD_KIND_BLOCK,
    RECORD_KIND_COMPLETION, RECORD_TRAILER_BYTES, RECORD_TRAILER_MAGIC, RawEvt3Attachment,
    SensorGeometry, SourceIdentity, SourceKind, SourceModel,
};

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
        let (header, manifest, header_bytes) = read_header(&mut file)?;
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
                &mut file,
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
    modified: Option<SystemTime>,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
    #[cfg(unix)]
    changed_seconds: i64,
    #[cfg(unix)]
    changed_nanoseconds: i64,
}

fn stream_identity(metadata: &Metadata) -> StreamIdentity {
    StreamIdentity {
        length: metadata.len(),
        modified: metadata.modified().ok(),
        #[cfg(unix)]
        device: metadata.dev(),
        #[cfg(unix)]
        inode: metadata.ino(),
        #[cfg(unix)]
        changed_seconds: metadata.ctime(),
        #[cfg(unix)]
        changed_nanoseconds: metadata.ctime_nsec(),
    }
}

#[derive(Debug)]
pub struct RawEvt3Stream {
    path: PathBuf,
    identity: StreamIdentity,
    terminal: Option<RecoveryIssue>,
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
    completion: Option<CompletionMarker>,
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
        let identity = stream_identity(&metadata);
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
            terminal: None,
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
            completion: None,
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
        if let Some(issue) = &self.terminal {
            return Err(RawEvt3Error::Incomplete(issue.clone()));
        }
        let result = self.next_item_inner();
        if let Err(RawEvt3Error::Incomplete(issue)) = &result {
            self.terminal = Some(issue.clone());
        }
        result
    }

    fn next_item_inner(&mut self) -> Result<Option<RawEvt3StreamItem>, RawEvt3Error> {
        if self.completion.is_some() {
            return Ok(None);
        }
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
                self.completion = Some(marker);
                Ok(Some(RawEvt3StreamItem::Complete(marker)))
            }
        }
    }

    pub fn finish(self) -> Result<RawEvt3StreamSummary, RawEvt3Error> {
        let after = fs::metadata(&self.path)?;
        if stream_identity(&after) != self.identity {
            return Err(RawEvt3Error::ChangedDuringRead);
        }
        let completion = self
            .completion
            .ok_or(RawEvt3Error::Incomplete(RecoveryIssue::MissingCompletion))?;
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

enum ParsedRecord {
    EndOfFile,
    Issue(RecoveryIssue),
    Attachments(Vec<RawEvt3Attachment>, u64),
    Block(RecoveredBlock),
    Completion(CompletionMarker, u64),
}

enum Prefix {
    Full,
    EndOfFile,
    Partial,
}

fn read_header(
    file: &mut impl Read,
) -> Result<(ContainerHeader, EvidenceManifest, u64), RawEvt3Error> {
    let mut fixed = [0u8; FILE_HEADER_FIXED_BYTES];
    match read_prefix(file, &mut fixed)? {
        Prefix::Full => {}
        Prefix::EndOfFile | Prefix::Partial => {
            return Err(RawEvt3Error::InvalidContainer(
                "file header is truncated".into(),
            ));
        }
    }
    if fixed[0..8] != FILE_MAGIC {
        return Err(RawEvt3Error::InvalidContainer(
            "file header magic does not match PCAPEV3E".into(),
        ));
    }
    let version = u16::from_le_bytes([fixed[8], fixed[9]]);
    let container_version = ContainerVersion::from_code(version).ok_or_else(|| {
        RawEvt3Error::InvalidContainer(format!("unsupported container version {version}"))
    })?;
    let encoding_code = u16::from_le_bytes([fixed[10], fixed[11]]);
    let encoding = Evt3Encoding::from_code(encoding_code).ok_or_else(|| {
        RawEvt3Error::InvalidContainer(format!(
            "unsupported EVT3 encoding identifier {encoding_code}"
        ))
    })?;
    let flags = u16::from_le_bytes([fixed[12], fixed[13]]);
    let reserved = u16::from_le_bytes([fixed[14], fixed[15]]);
    let expected_flags = if container_version.supports_attachments() {
        HEADER_FLAG_ATTACHMENTS
    } else {
        0
    };
    if flags != expected_flags {
        return Err(RawEvt3Error::InvalidContainer(format!(
            "file header flags {flags:#x} do not match container version {version}"
        )));
    }
    if reserved != 0 {
        return Err(RawEvt3Error::InvalidContainer(
            "file header reserved field is nonzero".into(),
        ));
    }
    let width_px = u32::from_le_bytes([fixed[16], fixed[17], fixed[18], fixed[19]]);
    let height_px = u32::from_le_bytes([fixed[20], fixed[21], fixed[22], fixed[23]]);
    let geometry = SensorGeometry {
        width_px,
        height_px,
    };
    if !geometry.is_valid() {
        return Err(RawEvt3Error::InvalidContainer(format!(
            "sensor geometry {width_px}x{height_px} is outside the supported bounds"
        )));
    }
    let kind_code = u16::from_le_bytes([fixed[24], fixed[25]]);
    let kind = SourceKind::from_code(kind_code).ok_or_else(|| {
        RawEvt3Error::InvalidContainer(format!("unsupported source kind identifier {kind_code}"))
    })?;
    let model_code = u16::from_le_bytes([fixed[26], fixed[27]]);
    let model = SourceModel::from_code(model_code).ok_or_else(|| {
        RawEvt3Error::InvalidContainer(format!("unsupported source model identifier {model_code}"))
    })?;
    let created_unix_ns = u64::from_le_bytes([
        fixed[28], fixed[29], fixed[30], fixed[31], fixed[32], fixed[33], fixed[34], fixed[35],
    ]);
    if created_unix_ns == 0 {
        return Err(RawEvt3Error::InvalidContainer(
            "container creation timestamp is zero".into(),
        ));
    }
    let mut session_id = [0u8; 16];
    session_id.copy_from_slice(&fixed[36..52]);
    if session_id == [0u8; 16] {
        return Err(RawEvt3Error::InvalidContainer(
            "container session identity is zero".into(),
        ));
    }
    let name_length = u16::from_le_bytes([fixed[52], fixed[53]]) as usize;
    let serial_length = u16::from_le_bytes([fixed[54], fixed[55]]) as usize;
    let manifest_length = u32::from_le_bytes([fixed[56], fixed[57], fixed[58], fixed[59]]) as usize;
    if name_length == 0 || name_length > MAX_SOURCE_TEXT_BYTES {
        return Err(RawEvt3Error::InvalidContainer(
            "source name length is outside the supported bounds".into(),
        ));
    }
    if serial_length == 0 || serial_length > MAX_SOURCE_TEXT_BYTES {
        return Err(RawEvt3Error::InvalidContainer(
            "source serial length is outside the supported bounds".into(),
        ));
    }
    if manifest_length == 0 || manifest_length > MAX_MANIFEST_BYTES {
        return Err(RawEvt3Error::InvalidContainer(
            "manifest length is outside the supported bounds".into(),
        ));
    }
    let variable_length = name_length
        .checked_add(serial_length)
        .and_then(|length| length.checked_add(manifest_length))
        .ok_or_else(|| RawEvt3Error::InvalidContainer("file header length overflowed".into()))?;
    let header_bytes = FILE_HEADER_FIXED_BYTES
        .checked_add(variable_length)
        .ok_or_else(|| RawEvt3Error::InvalidContainer("file header length overflowed".into()))?;
    let mut variable = vec![0u8; variable_length];
    match file.read_exact(&mut variable) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
            return Err(RawEvt3Error::InvalidContainer(
                "file header is truncated".into(),
            ));
        }
        Err(error) => return Err(error.into()),
    }
    let name_bytes = &variable[..name_length];
    let serial_bytes = &variable[name_length..name_length + serial_length];
    let manifest_bytes = &variable[name_length + serial_length..];
    let name = std::str::from_utf8(name_bytes)
        .map_err(|_| RawEvt3Error::InvalidContainer("source name is not UTF-8".into()))?
        .to_owned();
    let serial = std::str::from_utf8(serial_bytes)
        .map_err(|_| RawEvt3Error::InvalidContainer("source serial is not UTF-8".into()))?
        .to_owned();
    let stored_crc = u32::from_le_bytes([fixed[60], fixed[61], fixed[62], fixed[63]]);
    let mut crc = Crc32::new();
    crc.update(&fixed[..60]);
    crc.update(name_bytes);
    crc.update(serial_bytes);
    crc.update(manifest_bytes);
    if crc.finish() != stored_crc {
        return Err(RawEvt3Error::InvalidContainer(
            "file header checksum does not match".into(),
        ));
    }
    let manifest = EvidenceManifest::decode(manifest_bytes)?;
    let source = SourceIdentity {
        kind,
        model,
        name,
        serial,
    };
    source
        .validate()
        .map_err(|error| RawEvt3Error::InvalidContainer(error.to_string()))?;
    let header = ContainerHeader {
        version,
        encoding,
        geometry,
        source,
        created_unix_ns,
        session_id,
    };
    manifest.validate_header(&header)?;
    Ok((header, manifest, header_bytes as u64))
}

fn read_record(
    file: &mut impl Read,
    offset: u64,
    expected_sequence: u64,
    last_monotonic_ns: Option<u64>,
    version: ContainerVersion,
    allow_attachments: bool,
) -> Result<ParsedRecord, RawEvt3Error> {
    let mut record_header = [0u8; RECORD_HEADER_BYTES];
    match read_prefix(file, &mut record_header)? {
        Prefix::EndOfFile => return Ok(ParsedRecord::EndOfFile),
        Prefix::Partial => {
            return Ok(ParsedRecord::Issue(RecoveryIssue::TruncatedRecord {
                offset_bytes: offset,
            }));
        }
        Prefix::Full => {}
    }
    let magic = u32::from_le_bytes([
        record_header[0],
        record_header[1],
        record_header[2],
        record_header[3],
    ]);
    let kind = u16::from_le_bytes([record_header[4], record_header[5]]);
    let flags = u16::from_le_bytes([record_header[6], record_header[7]]);
    let body_length = u32::from_le_bytes([
        record_header[8],
        record_header[9],
        record_header[10],
        record_header[11],
    ]);
    let stored_crc = u32::from_le_bytes([
        record_header[12],
        record_header[13],
        record_header[14],
        record_header[15],
    ]);
    if flags != 0 {
        return Ok(ParsedRecord::Issue(RecoveryIssue::InvalidRecordFlags {
            offset_bytes: offset,
            flags,
        }));
    }
    let known_magic = magic == crate::format::BLOCK_MAGIC
        || magic == COMPLETION_MAGIC
        || magic == ATTACHMENT_MAGIC;
    if !known_magic {
        return Ok(ParsedRecord::Issue(RecoveryIssue::UnexpectedRecordMagic {
            offset_bytes: offset,
        }));
    }
    match kind {
        RECORD_KIND_BLOCK if magic == crate::format::BLOCK_MAGIC => parse_block(
            file,
            offset,
            body_length,
            stored_crc,
            expected_sequence,
            last_monotonic_ns,
        ),
        RECORD_KIND_COMPLETION if magic == COMPLETION_MAGIC => {
            parse_completion(file, offset, body_length, stored_crc)
        }
        RECORD_KIND_ATTACHMENTS if magic == ATTACHMENT_MAGIC => {
            if allow_attachments {
                parse_attachments(file, offset, body_length, stored_crc)
            } else if version.supports_attachments() {
                Ok(ParsedRecord::Issue(
                    RecoveryIssue::DuplicateAttachmentTable {
                        offset_bytes: offset,
                    },
                ))
            } else {
                Ok(ParsedRecord::Issue(RecoveryIssue::UnsupportedRecordKind {
                    offset_bytes: offset,
                    kind,
                }))
            }
        }
        _ => Ok(ParsedRecord::Issue(RecoveryIssue::UnsupportedRecordKind {
            offset_bytes: offset,
            kind,
        })),
    }
}

fn parse_block(
    file: &mut impl Read,
    offset: u64,
    body_length: u32,
    stored_crc: u32,
    expected_sequence: u64,
    last_monotonic_ns: Option<u64>,
) -> Result<ParsedRecord, RawEvt3Error> {
    let body_bytes = match usize::try_from(body_length) {
        Ok(value) => value,
        Err(_) => {
            return Ok(ParsedRecord::Issue(RecoveryIssue::InvalidRecordLength {
                offset_bytes: offset,
                body_bytes: body_length,
            }));
        }
    };
    if body_bytes < BLOCK_BODY_BYTES {
        return Ok(ParsedRecord::Issue(RecoveryIssue::InvalidRecordLength {
            offset_bytes: offset,
            body_bytes: body_length,
        }));
    }
    let mut metadata = [0u8; BLOCK_BODY_BYTES];
    if !read_record_bytes(file, &mut metadata)? {
        return Ok(ParsedRecord::Issue(RecoveryIssue::TruncatedRecord {
            offset_bytes: offset,
        }));
    }
    let sequence = u64::from_le_bytes([
        metadata[0],
        metadata[1],
        metadata[2],
        metadata[3],
        metadata[4],
        metadata[5],
        metadata[6],
        metadata[7],
    ]);
    let host_receipt_unix_ns = u64::from_le_bytes([
        metadata[8],
        metadata[9],
        metadata[10],
        metadata[11],
        metadata[12],
        metadata[13],
        metadata[14],
        metadata[15],
    ]);
    let host_receipt_monotonic_ns = u64::from_le_bytes([
        metadata[16],
        metadata[17],
        metadata[18],
        metadata[19],
        metadata[20],
        metadata[21],
        metadata[22],
        metadata[23],
    ]);
    let payload_length =
        u32::from_le_bytes([metadata[24], metadata[25], metadata[26], metadata[27]]);
    let reserved = u32::from_le_bytes([metadata[28], metadata[29], metadata[30], metadata[31]]);
    if reserved != 0 {
        return Ok(ParsedRecord::Issue(RecoveryIssue::InvalidBlockField {
            offset_bytes: offset,
            detail: "reserved field is nonzero".into(),
        }));
    }
    if usize::try_from(payload_length).ok() != body_bytes.checked_sub(BLOCK_BODY_BYTES) {
        return Ok(ParsedRecord::Issue(RecoveryIssue::InvalidRecordLength {
            offset_bytes: offset,
            body_bytes: body_length,
        }));
    }
    let payload_bytes = payload_length as usize;
    if payload_bytes == 0 || payload_bytes > MAX_BLOCK_PAYLOAD_BYTES || payload_bytes % 2 != 0 {
        return Ok(ParsedRecord::Issue(RecoveryIssue::InvalidRecordLength {
            offset_bytes: offset,
            body_bytes: body_length,
        }));
    }
    if sequence != expected_sequence {
        return Ok(ParsedRecord::Issue(RecoveryIssue::SequenceMismatch {
            expected: expected_sequence,
            actual: sequence,
        }));
    }
    if host_receipt_unix_ns == 0 {
        return Ok(ParsedRecord::Issue(RecoveryIssue::InvalidBlockField {
            offset_bytes: offset,
            detail: "host receipt UNIX timestamp is zero".into(),
        }));
    }
    if last_monotonic_ns.is_some_and(|previous| host_receipt_monotonic_ns < previous) {
        return Ok(ParsedRecord::Issue(RecoveryIssue::NonMonotonicReceipt {
            sequence,
        }));
    }
    let mut payload = vec![0u8; payload_bytes];
    if !read_record_bytes(file, &mut payload)? {
        return Ok(ParsedRecord::Issue(RecoveryIssue::TruncatedRecord {
            offset_bytes: offset,
        }));
    }
    let mut trailer = [0u8; RECORD_TRAILER_BYTES];
    if !read_record_bytes(file, &mut trailer)? {
        return Ok(ParsedRecord::Issue(RecoveryIssue::TruncatedRecord {
            offset_bytes: offset,
        }));
    }
    let trailer_magic = u32::from_le_bytes(trailer);
    if trailer_magic != RECORD_TRAILER_MAGIC {
        return Ok(ParsedRecord::Issue(RecoveryIssue::BlockTrailerMismatch {
            offset_bytes: offset,
            sequence,
        }));
    }
    let mut crc = Crc32::new();
    crc.update(&metadata);
    crc.update(&payload);
    if crc.finish() != stored_crc {
        return Ok(ParsedRecord::Issue(RecoveryIssue::BlockCrcMismatch {
            offset_bytes: offset,
            sequence,
        }));
    }
    Ok(ParsedRecord::Block(RecoveredBlock {
        sequence,
        host_receipt_unix_ns,
        host_receipt_monotonic_ns,
        payload,
        record_offset_bytes: offset,
        record_bytes: (RECORD_HEADER_BYTES + body_bytes + RECORD_TRAILER_BYTES) as u64,
    }))
}

fn parse_completion(
    file: &mut impl Read,
    offset: u64,
    body_length: u32,
    stored_crc: u32,
) -> Result<ParsedRecord, RawEvt3Error> {
    if body_length != COMPLETION_BODY_BYTES as u32 {
        return Ok(ParsedRecord::Issue(RecoveryIssue::InvalidRecordLength {
            offset_bytes: offset,
            body_bytes: body_length,
        }));
    }
    let mut body = [0u8; COMPLETION_BODY_BYTES];
    if !read_record_bytes(file, &mut body)? {
        return Ok(ParsedRecord::Issue(RecoveryIssue::TruncatedRecord {
            offset_bytes: offset,
        }));
    }
    let mut trailer = [0u8; RECORD_TRAILER_BYTES];
    if !read_record_bytes(file, &mut trailer)? {
        return Ok(ParsedRecord::Issue(RecoveryIssue::TruncatedRecord {
            offset_bytes: offset,
        }));
    }
    if u32::from_le_bytes(trailer) != RECORD_TRAILER_MAGIC {
        return Ok(ParsedRecord::Issue(
            RecoveryIssue::CompletionTrailerMismatch {
                offset_bytes: offset,
            },
        ));
    }
    let mut crc = Crc32::new();
    crc.update(&body);
    if crc.finish() != stored_crc {
        return Ok(ParsedRecord::Issue(RecoveryIssue::CompletionCrcMismatch {
            offset_bytes: offset,
        }));
    }
    let block_count = u64::from_le_bytes([
        body[0], body[1], body[2], body[3], body[4], body[5], body[6], body[7],
    ]);
    let payload_bytes = u64::from_le_bytes([
        body[8], body[9], body[10], body[11], body[12], body[13], body[14], body[15],
    ]);
    let completed_unix_ns = u64::from_le_bytes([
        body[16], body[17], body[18], body[19], body[20], body[21], body[22], body[23],
    ]);
    let payload_crc32 = u32::from_le_bytes([body[24], body[25], body[26], body[27]]);
    let reserved = u32::from_le_bytes([body[28], body[29], body[30], body[31]]);
    let marker = u64::from_le_bytes([
        body[32], body[33], body[34], body[35], body[36], body[37], body[38], body[39],
    ]);
    if marker != COMPLETION_MARKER {
        return Ok(ParsedRecord::Issue(RecoveryIssue::CompletionMismatch {
            detail: "completion marker constant is absent".into(),
        }));
    }
    if reserved != 0 {
        return Ok(ParsedRecord::Issue(RecoveryIssue::CompletionMismatch {
            detail: "completion record reserved field is nonzero".into(),
        }));
    }
    if completed_unix_ns == 0 {
        return Ok(ParsedRecord::Issue(RecoveryIssue::CompletionMismatch {
            detail: "completion timestamp is zero".into(),
        }));
    }
    Ok(ParsedRecord::Completion(
        CompletionMarker {
            block_count,
            payload_bytes,
            payload_crc32,
            completed_unix_ns,
        },
        (RECORD_HEADER_BYTES + COMPLETION_BODY_BYTES + RECORD_TRAILER_BYTES) as u64,
    ))
}

fn parse_attachments(
    file: &mut impl Read,
    offset: u64,
    body_length: u32,
    stored_crc: u32,
) -> Result<ParsedRecord, RawEvt3Error> {
    let Some(body_bytes) = usize::try_from(body_length)
        .ok()
        .filter(|bytes| *bytes >= 4 && *bytes <= MAX_ATTACHMENT_BODY_BYTES)
    else {
        return Ok(ParsedRecord::Issue(RecoveryIssue::InvalidRecordLength {
            offset_bytes: offset,
            body_bytes: body_length,
        }));
    };
    let mut body = vec![0u8; body_bytes];
    if !read_record_bytes(file, &mut body)? {
        return Ok(ParsedRecord::Issue(RecoveryIssue::TruncatedRecord {
            offset_bytes: offset,
        }));
    }
    let mut trailer = [0u8; RECORD_TRAILER_BYTES];
    if !read_record_bytes(file, &mut trailer)? {
        return Ok(ParsedRecord::Issue(RecoveryIssue::TruncatedRecord {
            offset_bytes: offset,
        }));
    }
    if u32::from_le_bytes(trailer) != RECORD_TRAILER_MAGIC {
        return Ok(ParsedRecord::Issue(
            RecoveryIssue::AttachmentRecordTrailerMismatch {
                offset_bytes: offset,
            },
        ));
    }
    let mut crc = Crc32::new();
    crc.update(&body);
    if crc.finish() != stored_crc {
        return Ok(ParsedRecord::Issue(
            RecoveryIssue::AttachmentRecordCrcMismatch {
                offset_bytes: offset,
            },
        ));
    }
    match decode_attachments(&body, offset) {
        Ok(attachments) => Ok(ParsedRecord::Attachments(
            attachments,
            (RECORD_HEADER_BYTES + body_bytes + RECORD_TRAILER_BYTES) as u64,
        )),
        Err(issue) => Ok(ParsedRecord::Issue(issue)),
    }
}

fn decode_attachments(body: &[u8], offset: u64) -> Result<Vec<RawEvt3Attachment>, RecoveryIssue> {
    let field_issue = |detail: &str| RecoveryIssue::AttachmentField {
        offset_bytes: offset,
        detail: detail.to_owned(),
    };
    let count = u32::from_le_bytes(body[..4].try_into().expect("four-byte attachment count"));
    let count = usize::try_from(count).map_err(|_| field_issue("attachment count is invalid"))?;
    if count > MAX_ATTACHMENTS {
        return Err(field_issue(
            "attachment count exceeds the supported maximum",
        ));
    }
    let mut cursor: usize = 4;
    let mut attachments = Vec::with_capacity(count);
    for index in 0..count {
        let header_end = cursor
            .checked_add(ATTACHMENT_ENTRY_HEADER_BYTES)
            .ok_or_else(|| field_issue("attachment length cursor overflowed"))?;
        let header = body
            .get(cursor..header_end)
            .ok_or_else(|| field_issue("attachment entry header is truncated"))?;
        cursor = header_end;
        let kind_code = u16::from_le_bytes([header[0], header[1]]);
        let flags = u16::from_le_bytes([header[2], header[3]]);
        let name_length = u16::from_le_bytes([header[4], header[5]]) as usize;
        let reserved = u16::from_le_bytes([header[6], header[7]]);
        let payload_length = u32::from_le_bytes([header[8], header[9], header[10], header[11]]);
        let payload_crc32 = u32::from_le_bytes([header[12], header[13], header[14], header[15]]);
        if flags != 0 || reserved != 0 {
            return Err(field_issue("attachment entry flags are nonzero"));
        }
        let kind = crate::format::AttachmentKind::from_code(kind_code)
            .ok_or_else(|| field_issue("attachment kind identifier is unsupported"))?;
        if name_length == 0 || name_length > MAX_ATTACHMENT_NAME_BYTES {
            return Err(field_issue("attachment name length is outside the bounds"));
        }
        let payload_length = usize::try_from(payload_length)
            .map_err(|_| field_issue("attachment payload length is invalid"))?;
        if payload_length == 0 || payload_length > MAX_ATTACHMENT_BYTES {
            return Err(field_issue(
                "attachment payload length is outside the bounds",
            ));
        }
        let name_end = cursor
            .checked_add(name_length)
            .ok_or_else(|| field_issue("attachment name length overflowed"))?;
        let name = body
            .get(cursor..name_end)
            .ok_or_else(|| field_issue("attachment name is truncated"))?;
        cursor = name_end;
        let payload_end = cursor
            .checked_add(payload_length)
            .ok_or_else(|| field_issue("attachment payload length overflowed"))?;
        let payload = body
            .get(cursor..payload_end)
            .ok_or_else(|| field_issue("attachment payload is truncated"))?;
        cursor = payload_end;
        let name = std::str::from_utf8(name)
            .map_err(|_| field_issue("attachment name is not UTF-8"))?
            .to_owned();
        if !crate::format::is_valid_attachment_name(&name) {
            return Err(field_issue("attachment name is not a bounded identifier"));
        }
        let mut crc = Crc32::new();
        crc.update(payload);
        if crc.finish() != payload_crc32 {
            return Err(RecoveryIssue::AttachmentCrcMismatch {
                offset_bytes: offset,
                index,
                name,
            });
        }
        if attachments
            .iter()
            .any(|attachment: &RawEvt3Attachment| attachment.kind == kind)
        {
            return Err(field_issue("attachment kind is duplicated"));
        }
        if attachments.iter().any(|attachment| attachment.name == name) {
            return Err(field_issue("attachment name is duplicated"));
        }
        attachments.push(RawEvt3Attachment {
            kind,
            name,
            payload: payload.to_vec(),
            crc32: payload_crc32,
        });
    }
    if cursor != body.len() {
        return Err(field_issue("attachment record has trailing bytes"));
    }
    Ok(attachments)
}

fn read_record_bytes(file: &mut impl Read, buffer: &mut [u8]) -> Result<bool, RawEvt3Error> {
    match file.read_exact(buffer) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn read_prefix(file: &mut impl Read, buffer: &mut [u8]) -> Result<Prefix, RawEvt3Error> {
    let mut filled = 0;
    while filled < buffer.len() {
        match file.read(&mut buffer[filled..]) {
            Ok(0) => {
                return Ok(if filled == 0 {
                    Prefix::EndOfFile
                } else {
                    Prefix::Partial
                });
            }
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(Prefix::Full)
}
