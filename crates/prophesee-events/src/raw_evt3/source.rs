use std::{
    fs::{self, File, Metadata},
    io::Read,
    path::{Path, PathBuf},
    time::SystemTime,
};

use native_raw_evt3::{
    AttachmentKind, CompletionMarker, ContainerHeader, EvidenceManifest, RawEvt3Attachment,
    RecoveredRecording, RecoveryIssue, RecoveryOutcome,
};
use sha2::{Digest, Sha256};

#[derive(Debug, thiserror::Error)]
pub enum RawEvt3ReadError {
    #[error("cannot inspect raw EVT3 container: {source}")]
    Inspect {
        #[source]
        source: std::io::Error,
    },
    #[error("raw EVT3 container must be a regular file")]
    NotRegularFile,
    #[error("cannot read raw EVT3 container: {source}")]
    Read {
        #[source]
        source: native_raw_evt3::RawEvt3Error,
    },
    #[error("raw EVT3 container changed while it was being recovered")]
    ChangedDuringRecovery,
    #[error("raw EVT3 recovered length disagrees with its file metadata")]
    LengthMismatch,
    #[error(
        "raw EVT3 container is incomplete and cannot be derived as a complete event MCAP: {source}"
    )]
    Incomplete {
        #[source]
        source: RecoveryIssue,
    },
    #[error("cannot open raw EVT3 container hash: {source}")]
    OpenHash {
        #[source]
        source: std::io::Error,
    },
    #[error("cannot hash raw EVT3 container: {source}")]
    Hash {
        #[source]
        source: std::io::Error,
    },
    #[error(
        "raw EVT3 container hash read returned {read} bytes for a {capacity}-byte buffer"
    )]
    HashReadOutOfRange { read: usize, capacity: usize },
    #[error("raw EVT3 container changed while it was being hashed")]
    ChangedDuringHash,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawBlock {
    pub sequence: u64,
    pub receipt_unix_ns: u64,
    pub receipt_monotonic_ns: u64,
    pub payload: Vec<u8>,
    pub next_offset: u64,
}

impl From<native_raw_evt3::RecoveredBlock> for RawBlock {
    fn from(block: native_raw_evt3::RecoveredBlock) -> Self {
        Self {
            sequence: block.sequence,
            receipt_unix_ns: block.host_receipt_unix_ns,
            receipt_monotonic_ns: block.host_receipt_monotonic_ns,
            payload: block.payload,
            next_offset: block.record_offset_bytes.saturating_add(block.record_bytes),
        }
    }
}

#[derive(Clone, Debug)]
pub struct RawEvt3Recording {
    pub path: PathBuf,
    pub header: ContainerHeader,
    pub manifest: EvidenceManifest,
    pub attachments: Vec<RawEvt3Attachment>,
    pub blocks: Vec<RawBlock>,
    pub completion: CompletionMarker,
    pub file_bytes: u64,
    pub source_sha256: [u8; 32],
}

impl RawEvt3Recording {
    pub fn read(path: &Path) -> Result<Self, RawEvt3ReadError> {
        let before = file_identity(path)?;
        if !before.is_file {
            return Err(RawEvt3ReadError::NotRegularFile);
        }
        let recovered =
            RecoveredRecording::read(path).map_err(|source| RawEvt3ReadError::Read { source })?;
        if file_identity(path)? != before {
            return Err(RawEvt3ReadError::ChangedDuringRecovery);
        }
        if recovered.file_bytes != before.length {
            return Err(RawEvt3ReadError::LengthMismatch);
        }
        let completion = match &recovered.outcome {
            RecoveryOutcome::Complete(marker) => *marker,
            RecoveryOutcome::Incomplete(issue) => {
                return Err(RawEvt3ReadError::Incomplete {
                    source: issue.clone(),
                });
            }
        };
        let blocks = recovered.blocks.into_iter().map(RawBlock::from).collect();
        let source_sha256 = hash_file(path)?;
        if file_identity(path)? != before {
            return Err(RawEvt3ReadError::ChangedDuringHash);
        }
        Ok(Self {
            path: path.to_path_buf(),
            header: recovered.header,
            manifest: recovered.manifest,
            attachments: recovered.attachments,
            blocks,
            completion,
            file_bytes: recovered.file_bytes,
            source_sha256,
        })
    }

    pub fn attachment(&self, kind: AttachmentKind) -> Option<&RawEvt3Attachment> {
        self.attachments
            .iter()
            .find(|attachment| attachment.kind == kind)
    }

    pub fn block_count(&self) -> u64 {
        self.blocks.len() as u64
    }

    pub fn evt3_payload_bytes(&self) -> u64 {
        self.blocks
            .iter()
            .map(|block| block.payload.len() as u64)
            .sum()
    }

    pub fn first_receipt_unix_ns(&self) -> Option<u64> {
        self.blocks.first().map(|block| block.receipt_unix_ns)
    }

    pub fn last_receipt_unix_ns(&self) -> Option<u64> {
        self.blocks.last().map(|block| block.receipt_unix_ns)
    }
}

pub(crate) fn hash_file(path: &Path) -> Result<[u8; 32], RawEvt3ReadError> {
    let mut file = File::open(path).map_err(|source| RawEvt3ReadError::OpenHash { source })?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 1024 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|source| RawEvt3ReadError::Hash { source })?;
        if read == 0 {
            break;
        }
        let capacity = buffer.len();
        let chunk = buffer
            .get(..read)
            .ok_or(RawEvt3ReadError::HashReadOutOfRange { read, capacity })?;
        hasher.update(chunk);
    }
    Ok(hasher.finalize().into())
}

pub fn source_sha256_hex(path: &Path) -> Result<String, RawEvt3ReadError> {
    let digest = hash_file(path)?;
    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileIdentity {
    is_file: bool,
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

fn file_identity(path: &Path) -> Result<FileIdentity, RawEvt3ReadError> {
    let metadata = fs::metadata(path).map_err(|source| RawEvt3ReadError::Inspect { source })?;
    Ok(identity_from_metadata(&metadata))
}

fn identity_from_metadata(metadata: &Metadata) -> FileIdentity {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        FileIdentity {
            is_file: metadata.is_file(),
            length: metadata.len(),
            modified: metadata.modified().ok(),
            device: metadata.dev(),
            inode: metadata.ino(),
            changed_seconds: metadata.ctime(),
            changed_nanoseconds: metadata.ctime_nsec(),
        }
    }
    #[cfg(not(unix))]
    {
        FileIdentity {
            is_file: metadata.is_file(),
            length: metadata.len(),
            modified: metadata.modified().ok(),
        }
    }
}
