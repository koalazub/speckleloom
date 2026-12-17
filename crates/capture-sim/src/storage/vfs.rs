use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::digest::OutputHash;

use super::faults::{FaultOutcome, FaultPlan, FaultRuntime, IoErrorClass, VfsOperation};

pub const MAX_PATH_BYTES: usize = 4096;
pub const MAX_SYMLINK_DEPTH: u8 = 16;
pub const MAX_STORAGE_OPERATION_HISTORY: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathError {
    AbsolutePath,
    EmptyComponent,
    ParentComponent,
    NulByte,
    InvalidExtension,
    TooLong { bytes: usize, limit: usize },
}

impl fmt::Display for PathError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AbsolutePath => formatter.write_str("virtual paths must be relative"),
            Self::EmptyComponent => formatter.write_str("virtual path has an empty component"),
            Self::ParentComponent => formatter.write_str("virtual path cannot contain . or .."),
            Self::NulByte => formatter.write_str("virtual path cannot contain a NUL byte"),
            Self::InvalidExtension => formatter.write_str("virtual path extension is invalid"),
            Self::TooLong { bytes, limit } => {
                write!(
                    formatter,
                    "virtual path of {bytes} bytes exceeds limit {limit}"
                )
            }
        }
    }
}

impl std::error::Error for PathError {}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct VfsPath(String);

impl VfsPath {
    pub fn parse(input: &str) -> Result<Self, PathError> {
        if input.len() > MAX_PATH_BYTES {
            return Err(PathError::TooLong {
                bytes: input.len(),
                limit: MAX_PATH_BYTES,
            });
        }
        if input.starts_with('/') {
            return Err(PathError::AbsolutePath);
        }
        if input.contains('\0') {
            return Err(PathError::NulByte);
        }
        if !input.is_empty() {
            for component in input.split('/') {
                if component.is_empty() {
                    return Err(PathError::EmptyComponent);
                }
                if component == "." || component == ".." {
                    return Err(PathError::ParentComponent);
                }
            }
        }
        Ok(Self(input.to_owned()))
    }

    pub fn root() -> Self {
        Self(String::new())
    }

    pub fn is_root(&self) -> bool {
        self.0.is_empty()
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn file_name(&self) -> Option<&str> {
        if self.0.is_empty() {
            None
        } else if let Some(index) = self.0.rfind('/') {
            Some(&self.0[index + 1..])
        } else {
            Some(&self.0)
        }
    }

    pub fn parent(&self) -> Option<Self> {
        if self.0.is_empty() {
            None
        } else if let Some(index) = self.0.rfind('/') {
            Some(Self(self.0[..index].to_owned()))
        } else {
            Some(Self::root())
        }
    }

    pub fn extension(&self) -> Option<&str> {
        let name = self.file_name()?;
        let index = name.rfind('.')?;
        if index == 0 {
            None
        } else {
            Some(&name[index + 1..])
        }
    }

    pub fn join(&self, child: &str) -> Result<Self, PathError> {
        if self.0.is_empty() {
            Self::parse(child)
        } else {
            let combined = format!("{}/{}", self.0, child);
            Self::parse(&combined)
        }
    }

    pub fn with_suffix(&self, suffix: &str) -> Result<Self, PathError> {
        let combined = format!("{}{}", self.0, suffix);
        Self::parse(&combined)
    }

    pub fn with_extension(&self, extension: &str) -> Result<Self, PathError> {
        if extension.contains('/') || extension.contains('\0') {
            return Err(PathError::InvalidExtension);
        }
        let name = self.file_name().ok_or(PathError::EmptyComponent)?;
        let (stem, has_extension) = match name.rfind('.') {
            Some(index) if index > 0 => (&name[..index], true),
            _ => (name, false),
        };
        let new_name = if extension.is_empty() {
            stem.to_owned()
        } else if has_extension {
            format!("{stem}.{extension}")
        } else {
            format!("{name}.{extension}")
        };
        let parent = self.parent().unwrap_or_else(Self::root);
        parent.join(&new_name)
    }

    fn split_parent_name(&self) -> Option<(&str, &str)> {
        if self.0.is_empty() {
            None
        } else if let Some(index) = self.0.rfind('/') {
            Some((&self.0[..index], &self.0[index + 1..]))
        } else {
            Some(("", &self.0))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(u64);

impl NodeId {
    pub const fn raw(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HandleId(u64);

impl HandleId {
    pub const fn raw(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StorageLimits {
    pub capacity_bytes: u64,
    pub max_file_bytes: u64,
    pub max_nodes: u32,
    pub max_open_handles: u32,
}

impl StorageLimits {
    pub const fn new(
        capacity_bytes: u64,
        max_file_bytes: u64,
        max_nodes: u32,
        max_open_handles: u32,
    ) -> Self {
        Self {
            capacity_bytes,
            max_file_bytes,
            max_nodes,
            max_open_handles,
        }
    }

    fn validate(self) -> Result<(), StorageLimitsError> {
        if self.capacity_bytes == 0 {
            return Err(StorageLimitsError::ZeroCapacity);
        }
        if self.max_file_bytes == 0 {
            return Err(StorageLimitsError::ZeroFileLimit);
        }
        if self.max_file_bytes > self.capacity_bytes {
            return Err(StorageLimitsError::FileLimitExceedsCapacity);
        }
        if self.max_nodes == 0 {
            return Err(StorageLimitsError::ZeroNodeLimit);
        }
        if self.max_open_handles == 0 {
            return Err(StorageLimitsError::ZeroHandleLimit);
        }
        Ok(())
    }
}

impl Default for StorageLimits {
    fn default() -> Self {
        Self {
            capacity_bytes: 8 * 1024 * 1024,
            max_file_bytes: 4 * 1024 * 1024,
            max_nodes: 1024,
            max_open_handles: 64,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageLimitsError {
    ZeroCapacity,
    ZeroFileLimit,
    FileLimitExceedsCapacity,
    ZeroNodeLimit,
    ZeroHandleLimit,
}

impl fmt::Display for StorageLimitsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroCapacity => formatter.write_str("storage capacity must be nonzero"),
            Self::ZeroFileLimit => formatter.write_str("file byte limit must be nonzero"),
            Self::FileLimitExceedsCapacity => {
                formatter.write_str("file byte limit cannot exceed storage capacity")
            }
            Self::ZeroNodeLimit => formatter.write_str("node limit must be nonzero"),
            Self::ZeroHandleLimit => formatter.write_str("open handle limit must be nonzero"),
        }
    }
}

impl std::error::Error for StorageLimitsError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageResource {
    DeviceBytes,
    FileBytes,
    Nodes,
    OpenHandles,
}

impl StorageResource {
    pub const fn name(self) -> &'static str {
        match self {
            Self::DeviceBytes => "device_bytes",
            Self::FileBytes => "file_bytes",
            Self::Nodes => "nodes",
            Self::OpenHandles => "open_handles",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StorageError {
    InvalidPath {
        path: String,
        reason: PathError,
    },
    NotFound {
        operation: VfsOperation,
        path: VfsPath,
    },
    AlreadyExists {
        operation: VfsOperation,
        path: VfsPath,
    },
    NotDirectory {
        operation: VfsOperation,
        path: VfsPath,
    },
    IsDirectory {
        operation: VfsOperation,
        path: VfsPath,
    },
    NotRegularFile {
        operation: VfsOperation,
        path: VfsPath,
    },
    DirectoryNotEmpty {
        operation: VfsOperation,
        path: VfsPath,
    },
    RootNotAllowed {
        operation: VfsOperation,
    },
    SymlinkLoop {
        operation: VfsOperation,
        path: VfsPath,
    },
    InvalidHandle {
        handle: HandleId,
    },
    IdentifierExhausted {
        operation: VfsOperation,
    },
    NoSpace {
        operation: VfsOperation,
        path: VfsPath,
        requested_bytes: u64,
        resource: StorageResource,
        limit_bytes: u64,
        used_bytes: u64,
    },
    LimitExceeded {
        operation: VfsOperation,
        path: VfsPath,
        resource: StorageResource,
        limit: u64,
        used: u64,
    },
    ShortWrite {
        operation: VfsOperation,
        path: VfsPath,
        requested_bytes: u64,
        written_bytes: u64,
    },
    Io {
        operation: VfsOperation,
        path: Option<VfsPath>,
        class: IoErrorClass,
    },
    Crashed {
        operation: VfsOperation,
        path: Option<VfsPath>,
    },
}

impl fmt::Display for StorageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPath { path, reason } => {
                write!(formatter, "invalid virtual path '{path}': {reason}")
            }
            Self::NotFound { operation, path } => {
                write!(
                    formatter,
                    "{}: '{}' was not found",
                    operation.name(),
                    path.as_str()
                )
            }
            Self::AlreadyExists { operation, path } => {
                write!(
                    formatter,
                    "{}: '{}' already exists",
                    operation.name(),
                    path.as_str()
                )
            }
            Self::NotDirectory { operation, path } => {
                write!(
                    formatter,
                    "{}: '{}' is not a directory",
                    operation.name(),
                    path.as_str()
                )
            }
            Self::IsDirectory { operation, path } => {
                write!(
                    formatter,
                    "{}: '{}' is a directory",
                    operation.name(),
                    path.as_str()
                )
            }
            Self::NotRegularFile { operation, path } => {
                write!(
                    formatter,
                    "{}: '{}' is not a regular file",
                    operation.name(),
                    path.as_str()
                )
            }
            Self::DirectoryNotEmpty { operation, path } => {
                write!(
                    formatter,
                    "{}: directory '{}' is not empty",
                    operation.name(),
                    path.as_str()
                )
            }
            Self::RootNotAllowed { operation } => {
                write!(
                    formatter,
                    "{} cannot target the virtual root",
                    operation.name()
                )
            }
            Self::SymlinkLoop { operation, path } => {
                write!(
                    formatter,
                    "{}: symlink loop at '{}'",
                    operation.name(),
                    path.as_str()
                )
            }
            Self::InvalidHandle { handle } => {
                write!(formatter, "handle {} is not open", handle.raw())
            }
            Self::IdentifierExhausted { operation } => {
                write!(
                    formatter,
                    "{} exhausted virtual identifiers",
                    operation.name()
                )
            }
            Self::NoSpace {
                operation,
                path,
                requested_bytes,
                resource,
                limit_bytes,
                used_bytes,
            } => write!(
                formatter,
                "{} on '{}' needs {requested_bytes} bytes; {} limit {limit_bytes} with {used_bytes} used",
                operation.name(),
                path.as_str(),
                resource.name()
            ),
            Self::LimitExceeded {
                operation,
                path,
                resource,
                limit,
                used,
            } => write!(
                formatter,
                "{} on '{}' exceeds {} limit {limit} at {used}",
                operation.name(),
                path.as_str(),
                resource.name()
            ),
            Self::ShortWrite {
                operation,
                path,
                requested_bytes,
                written_bytes,
            } => write!(
                formatter,
                "{} on '{}' wrote {written_bytes} of {requested_bytes} bytes",
                operation.name(),
                path.as_str()
            ),
            Self::Io {
                operation,
                path,
                class,
            } => match path {
                Some(path) => write!(
                    formatter,
                    "{} on '{}' failed with {} I/O error",
                    operation.name(),
                    path.as_str(),
                    class.name()
                ),
                None => write!(
                    formatter,
                    "{} failed with {} I/O error",
                    operation.name(),
                    class.name()
                ),
            },
            Self::Crashed { operation, path } => match path {
                Some(path) => write!(
                    formatter,
                    "{} on '{}' was interrupted by a crash",
                    operation.name(),
                    path.as_str()
                ),
                None => write!(formatter, "{} was interrupted by a crash", operation.name()),
            },
        }
    }
}

impl std::error::Error for StorageError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeKind {
    File,
    Directory,
    Symlink,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeMetadata {
    pub kind: NodeKind,
    pub size_bytes: u64,
    pub durable_bytes: u64,
    pub revision: u64,
    pub live_links: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppendOpen {
    Existing,
    CreateIfMissing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TruncateOpen {
    Existing,
    CreateIfMissing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageOperationResult {
    Succeeded,
    ShortWrite,
    InjectedIo,
    Crashed,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StorageOperationRecord {
    pub sequence: u64,
    pub operation: VfsOperation,
    pub path: VfsPath,
    pub result: StorageOperationResult,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CrashReport {
    pub discarded_handles: u64,
    pub discarded_files: u64,
    pub discarded_directories: u64,
    pub discarded_symlinks: u64,
    pub discarded_bytes: u64,
    pub truncated_files: u64,
    pub lost_volatile_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StorageAccounting {
    pub total_file_bytes: u64,
    pub live_file_bytes: u64,
    pub durable_file_bytes: u64,
    pub volatile_file_bytes: u64,
    pub peak_file_bytes: u64,
    pub file_inodes: u64,
    pub live_files: u64,
    pub retained_files: u64,
    pub directories: u64,
    pub symlinks: u64,
    pub live_links: u64,
    pub hardlinks: u64,
    pub open_handles: u64,
    pub operations: u64,
    pub bytes_written: u64,
    pub bytes_truncated: u64,
    pub file_syncs: u64,
    pub dir_syncs: u64,
    pub flushes: u64,
    pub closes: u64,
    pub short_writes: u64,
    pub injected_faults: u64,
    pub crashes: u64,
    pub crash_lost_bytes: u64,
    pub crash_truncated_files: u64,
    pub fault_rules_consumed: u64,
    pub history_records: u64,
    pub history_dropped: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageInvariantViolation {
    OwnedBytesMismatch {
        recorded: u64,
        observed: u64,
    },
    PeakBelowOwned {
        peak: u64,
        owned: u64,
    },
    CapacityExceeded {
        bytes: u64,
        capacity: u64,
    },
    FileLimitExceeded {
        bytes: u64,
        limit: u64,
    },
    NodeLimitExceeded {
        count: u64,
        limit: u64,
    },
    HandleLimitExceeded {
        count: u64,
        limit: u64,
    },
    MissingRoot,
    RootNotDirectory,
    DurableLengthExceedsContents {
        inode: NodeId,
        durable_bytes: u64,
        size_bytes: u64,
    },
    LinkCountMismatch {
        inode: NodeId,
        recorded: u32,
        observed: u32,
    },
    DurableLinkCountMismatch {
        inode: NodeId,
        recorded: u32,
        observed: u32,
    },
    OpenCountMismatch {
        inode: NodeId,
        recorded: u32,
        observed: u32,
    },
    OrphanInode {
        inode: NodeId,
    },
    MissingChildInode {
        parent: NodeId,
        child: NodeId,
    },
    HandleMissingInode {
        handle: HandleId,
    },
    HistoryLimitExceeded {
        records: u64,
        limit: u64,
    },
}

impl fmt::Display for StorageInvariantViolation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OwnedBytesMismatch { recorded, observed } => write!(
                formatter,
                "recorded owned bytes {recorded} disagree with observed {observed}"
            ),
            Self::PeakBelowOwned { peak, owned } => {
                write!(
                    formatter,
                    "peak owned bytes {peak} are below current {owned}"
                )
            }
            Self::CapacityExceeded { bytes, capacity } => {
                write!(formatter, "owned bytes {bytes} exceed capacity {capacity}")
            }
            Self::FileLimitExceeded { bytes, limit } => {
                write!(formatter, "file bytes {bytes} exceed limit {limit}")
            }
            Self::NodeLimitExceeded { count, limit } => {
                write!(formatter, "node count {count} exceeds limit {limit}")
            }
            Self::HandleLimitExceeded { count, limit } => {
                write!(formatter, "open handle count {count} exceeds limit {limit}")
            }
            Self::MissingRoot => formatter.write_str("virtual root inode is missing"),
            Self::RootNotDirectory => formatter.write_str("virtual root inode is not a directory"),
            Self::DurableLengthExceedsContents {
                inode,
                durable_bytes,
                size_bytes,
            } => write!(
                formatter,
                "inode {} durable length {durable_bytes} exceeds size {size_bytes}",
                inode.raw()
            ),
            Self::LinkCountMismatch {
                inode,
                recorded,
                observed,
            } => write!(
                formatter,
                "inode {} live link count {recorded} disagrees with observed {observed}",
                inode.raw()
            ),
            Self::DurableLinkCountMismatch {
                inode,
                recorded,
                observed,
            } => write!(
                formatter,
                "inode {} durable link count {recorded} disagrees with observed {observed}",
                inode.raw()
            ),
            Self::OpenCountMismatch {
                inode,
                recorded,
                observed,
            } => write!(
                formatter,
                "inode {} open count {recorded} disagrees with observed {observed}",
                inode.raw()
            ),
            Self::OrphanInode { inode } => {
                write!(
                    formatter,
                    "inode {} is unreferenced but retained",
                    inode.raw()
                )
            }
            Self::MissingChildInode { parent, child } => write!(
                formatter,
                "directory inode {} references missing inode {}",
                parent.raw(),
                child.raw()
            ),
            Self::HandleMissingInode { handle } => {
                write!(
                    formatter,
                    "handle {} references a missing inode",
                    handle.raw()
                )
            }
            Self::HistoryLimitExceeded { records, limit } => {
                write!(
                    formatter,
                    "operation history {records} exceeds limit {limit}"
                )
            }
        }
    }
}

impl std::error::Error for StorageInvariantViolation {}

#[derive(Clone, Debug)]
struct DirectoryData {
    children: BTreeMap<String, NodeId>,
    durable_children: BTreeMap<String, NodeId>,
}

#[derive(Clone, Debug)]
struct FileData {
    contents: Vec<u8>,
    durable_len: usize,
    revision: u64,
}

#[derive(Clone, Debug)]
struct SymlinkData {
    target: VfsPath,
}

#[derive(Clone, Debug)]
enum InodeKind {
    Directory(DirectoryData),
    File(FileData),
    Symlink(SymlinkData),
}

#[derive(Clone, Debug)]
struct Inode {
    kind: InodeKind,
    live_links: u32,
    durable_links: u32,
    open_count: u32,
}

#[derive(Clone, Debug)]
struct HandleState {
    inode: NodeId,
    path: VfsPath,
    unflushed_bytes: u64,
}

#[derive(Clone, Copy, Debug, Default)]
struct VfsCounters {
    operations: u64,
    bytes_written: u64,
    bytes_truncated: u64,
    file_syncs: u64,
    dir_syncs: u64,
    flushes: u64,
    closes: u64,
    short_writes: u64,
    injected_faults: u64,
    crashes: u64,
    crash_lost_bytes: u64,
    crash_truncated_files: u64,
    hard_links: u64,
    renames: u64,
    symlinks: u64,
    removes: u64,
}

#[derive(Clone, Copy)]
enum ResolveError {
    NotFound,
    NotDirectory,
    SymlinkLoop,
}

#[derive(Clone, Copy)]
enum OpenIntent {
    AppendExisting,
    AppendCreate,
    TruncateExisting,
    TruncateCreate,
}

#[derive(Clone, Debug)]
pub struct Vfs {
    limits: StorageLimits,
    root: NodeId,
    inodes: BTreeMap<NodeId, Inode>,
    next_inode: u64,
    handles: BTreeMap<HandleId, HandleState>,
    next_handle: u64,
    owned_bytes: u64,
    peak_owned_bytes: u64,
    counters: VfsCounters,
    faults: FaultRuntime,
    history: VecDeque<StorageOperationRecord>,
    history_dropped: u64,
}

impl Vfs {
    pub fn new(limits: StorageLimits) -> Result<Self, StorageLimitsError> {
        Self::with_faults(limits, FaultPlan::empty())
    }

    pub fn with_faults(limits: StorageLimits, plan: FaultPlan) -> Result<Self, StorageLimitsError> {
        limits.validate()?;
        let root = NodeId(0);
        let mut inodes = BTreeMap::new();
        inodes.insert(
            root,
            Inode {
                kind: InodeKind::Directory(DirectoryData {
                    children: BTreeMap::new(),
                    durable_children: BTreeMap::new(),
                }),
                live_links: 0,
                durable_links: 0,
                open_count: 0,
            },
        );
        Ok(Self {
            limits,
            root,
            inodes,
            next_inode: 1,
            handles: BTreeMap::new(),
            next_handle: 1,
            owned_bytes: 0,
            peak_owned_bytes: 0,
            counters: VfsCounters::default(),
            faults: FaultRuntime::new(&plan),
            history: VecDeque::new(),
            history_dropped: 0,
        })
    }

    pub fn set_fault_plan(&mut self, plan: FaultPlan) {
        self.faults = FaultRuntime::new(&plan);
    }

    pub fn limits(&self) -> StorageLimits {
        self.limits
    }

    pub fn operation_sequence(&self) -> u64 {
        self.counters.operations
    }

    pub fn operation_history(&self) -> &VecDeque<StorageOperationRecord> {
        &self.history
    }

    pub fn history_dropped(&self) -> u64 {
        self.history_dropped
    }

    fn record_operation(
        &mut self,
        sequence: u64,
        operation: VfsOperation,
        path: &VfsPath,
        result: StorageOperationResult,
    ) {
        if self.history.len() >= MAX_STORAGE_OPERATION_HISTORY {
            self.history.pop_front();
            self.history_dropped = self.history_dropped.saturating_add(1);
        }
        self.history.push_back(StorageOperationRecord {
            sequence,
            operation,
            path: path.clone(),
            result,
        });
    }

    fn run_faulted<T>(
        &mut self,
        operation: VfsOperation,
        path: &VfsPath,
        action: impl FnOnce(&mut Self, Option<usize>) -> Result<T, StorageError>,
    ) -> Result<T, StorageError> {
        self.counters.operations = self.counters.operations.saturating_add(1);
        let ordinal = self.counters.operations;
        let outcome = self.faults.take(operation, path, ordinal);
        if outcome.is_some() {
            self.counters.injected_faults = self.counters.injected_faults.saturating_add(1);
        }
        let result = match outcome {
            None => action(self, None),
            Some(FaultOutcome::IoError { class }) => Err(StorageError::Io {
                operation,
                path: Some(path.clone()),
                class,
            }),
            Some(FaultOutcome::CrashBefore) => {
                self.crash();
                Err(StorageError::Crashed {
                    operation,
                    path: Some(path.clone()),
                })
            }
            Some(FaultOutcome::CrashAfter) => {
                let result = action(self, None);
                self.crash();
                result
            }
            Some(FaultOutcome::ShortWrite { accepted_bytes }) => {
                action(self, Some(accepted_bytes as usize))
            }
        };
        let result_class = match outcome {
            Some(FaultOutcome::IoError { .. }) => StorageOperationResult::InjectedIo,
            Some(FaultOutcome::CrashBefore) | Some(FaultOutcome::CrashAfter) => {
                StorageOperationResult::Crashed
            }
            Some(FaultOutcome::ShortWrite { .. }) => StorageOperationResult::ShortWrite,
            None => match &result {
                Ok(_) => StorageOperationResult::Succeeded,
                Err(_) => StorageOperationResult::Failed,
            },
        };
        self.record_operation(ordinal, operation, path, result_class);
        result
    }

    fn storage_error(operation: VfsOperation, path: &VfsPath, error: ResolveError) -> StorageError {
        match error {
            ResolveError::NotFound => StorageError::NotFound {
                operation,
                path: path.clone(),
            },
            ResolveError::NotDirectory => StorageError::NotDirectory {
                operation,
                path: path.clone(),
            },
            ResolveError::SymlinkLoop => StorageError::SymlinkLoop {
                operation,
                path: path.clone(),
            },
        }
    }

    fn resolve_relative(
        &self,
        dir_id: NodeId,
        rest: &str,
        depth: u8,
    ) -> Result<NodeId, ResolveError> {
        if rest.is_empty() {
            return Ok(dir_id);
        }
        let (name, remainder) = match rest.split_once('/') {
            Some((name, remainder)) => (name, remainder),
            None => (rest, ""),
        };
        let dir_inode = self.inodes.get(&dir_id).ok_or(ResolveError::NotFound)?;
        let child_id = match &dir_inode.kind {
            InodeKind::Directory(directory) => {
                *directory.children.get(name).ok_or(ResolveError::NotFound)?
            }
            _ => return Err(ResolveError::NotDirectory),
        };
        let child = self.inodes.get(&child_id).ok_or(ResolveError::NotFound)?;
        match &child.kind {
            InodeKind::Symlink(symlink) => {
                if depth >= MAX_SYMLINK_DEPTH {
                    return Err(ResolveError::SymlinkLoop);
                }
                if remainder.is_empty() {
                    self.resolve_relative(self.root, symlink.target.as_str(), depth + 1)
                } else {
                    let mut combined = String::with_capacity(
                        symlink
                            .target
                            .as_str()
                            .len()
                            .saturating_add(1)
                            .saturating_add(remainder.len()),
                    );
                    combined.push_str(symlink.target.as_str());
                    combined.push('/');
                    combined.push_str(remainder);
                    self.resolve_relative(self.root, &combined, depth + 1)
                }
            }
            InodeKind::Directory(_) => {
                if remainder.is_empty() {
                    Ok(child_id)
                } else {
                    self.resolve_relative(child_id, remainder, depth)
                }
            }
            InodeKind::File(_) => {
                if remainder.is_empty() {
                    Ok(child_id)
                } else {
                    Err(ResolveError::NotDirectory)
                }
            }
        }
    }

    fn resolve_follow(&self, path: &VfsPath) -> Result<NodeId, ResolveError> {
        self.resolve_relative(self.root, path.as_str(), 0)
    }

    fn resolve_durable_relative(
        &self,
        dir_id: NodeId,
        rest: &str,
        depth: u8,
    ) -> Result<NodeId, ResolveError> {
        if rest.is_empty() {
            return Ok(dir_id);
        }
        let (name, remainder) = match rest.split_once('/') {
            Some((name, remainder)) => (name, remainder),
            None => (rest, ""),
        };
        let directory = match self.inodes.get(&dir_id) {
            Some(Inode {
                kind: InodeKind::Directory(directory),
                ..
            }) => directory,
            Some(_) => return Err(ResolveError::NotDirectory),
            None => return Err(ResolveError::NotFound),
        };
        let child_id = *directory
            .children
            .get(name)
            .ok_or(ResolveError::NotFound)?;
        if directory.durable_children.get(name) != Some(&child_id) {
            return Err(ResolveError::NotFound);
        }
        let child = self.inodes.get(&child_id).ok_or(ResolveError::NotFound)?;
        match &child.kind {
            InodeKind::Symlink(symlink) => {
                if depth >= MAX_SYMLINK_DEPTH {
                    return Err(ResolveError::SymlinkLoop);
                }
                if remainder.is_empty() {
                    self.resolve_durable_relative(self.root, symlink.target.as_str(), depth + 1)
                } else {
                    let mut combined = String::with_capacity(
                        symlink
                            .target
                            .as_str()
                            .len()
                            .saturating_add(1)
                            .saturating_add(remainder.len()),
                    );
                    combined.push_str(symlink.target.as_str());
                    combined.push('/');
                    combined.push_str(remainder);
                    self.resolve_durable_relative(self.root, &combined, depth + 1)
                }
            }
            InodeKind::Directory(_) => {
                if remainder.is_empty() {
                    Ok(child_id)
                } else {
                    self.resolve_durable_relative(child_id, remainder, depth)
                }
            }
            InodeKind::File(_) => {
                if remainder.is_empty() {
                    Ok(child_id)
                } else {
                    Err(ResolveError::NotDirectory)
                }
            }
        }
    }

    pub fn durable_path_reachable(&self, path: &VfsPath) -> bool {
        self.resolve_durable_relative(self.root, path.as_str(), 0)
            .is_ok()
    }

    fn lookup_parent_dir<'a>(
        &self,
        path: &'a VfsPath,
        operation: VfsOperation,
    ) -> Result<(NodeId, &'a str), StorageError> {
        let Some((parent, name)) = path.split_parent_name() else {
            return Err(StorageError::RootNotAllowed { operation });
        };
        let parent_id = if parent.is_empty() {
            self.root
        } else {
            self.resolve_relative(self.root, parent, 0)
                .map_err(|error| Self::storage_error(operation, path, error))?
        };
        match self.inodes.get(&parent_id) {
            Some(Inode {
                kind: InodeKind::Directory(_),
                ..
            }) => Ok((parent_id, name)),
            Some(_) => Err(StorageError::NotDirectory {
                operation,
                path: path.clone(),
            }),
            None => Err(StorageError::NotFound {
                operation,
                path: path.clone(),
            }),
        }
    }

    fn lookup_no_follow(
        &self,
        path: &VfsPath,
        operation: VfsOperation,
    ) -> Result<NodeId, StorageError> {
        if path.is_root() {
            return Ok(self.root);
        }
        let (parent_id, name) = self.lookup_parent_dir(path, operation)?;
        self.directory_child(parent_id, name)
            .ok_or_else(|| StorageError::NotFound {
                operation,
                path: path.clone(),
            })
    }

    fn directory_child(&self, parent_id: NodeId, name: &str) -> Option<NodeId> {
        match &self.inodes.get(&parent_id)?.kind {
            InodeKind::Directory(directory) => directory.children.get(name).copied(),
            _ => None,
        }
    }

    fn remove_child_raw(&mut self, parent_id: NodeId, name: &str) -> Option<NodeId> {
        match &mut self.inodes.get_mut(&parent_id)?.kind {
            InodeKind::Directory(directory) => directory.children.remove(name),
            _ => None,
        }
    }

    fn insert_child_raw(&mut self, parent_id: NodeId, name: &str, child: NodeId) -> bool {
        match &mut self.inodes.get_mut(&parent_id) {
            Some(Inode {
                kind: InodeKind::Directory(directory),
                ..
            }) => {
                if directory.children.contains_key(name) {
                    false
                } else {
                    directory.children.insert(name.to_owned(), child);
                    true
                }
            }
            _ => false,
        }
    }

    fn allocate_inode_id(&mut self, operation: VfsOperation) -> Result<NodeId, StorageError> {
        let raw = self.next_inode;
        let next = raw
            .checked_add(1)
            .ok_or(StorageError::IdentifierExhausted { operation })?;
        self.next_inode = next;
        Ok(NodeId(raw))
    }

    fn allocate_handle_id(&mut self, operation: VfsOperation) -> Result<HandleId, StorageError> {
        let raw = self.next_handle;
        let next = raw
            .checked_add(1)
            .ok_or(StorageError::IdentifierExhausted { operation })?;
        self.next_handle = next;
        Ok(HandleId(raw))
    }

    fn node_limit_reached(&self) -> bool {
        self.inodes.len().saturating_sub(1) as u64 >= u64::from(self.limits.max_nodes)
    }

    fn handle_limit_reached(&self) -> bool {
        self.handles.len() as u64 >= u64::from(self.limits.max_open_handles)
    }

    fn create_dir_core(&mut self, path: &VfsPath) -> Result<(), StorageError> {
        if path.is_root() {
            return Err(StorageError::AlreadyExists {
                operation: VfsOperation::CreateDir,
                path: path.clone(),
            });
        }
        let (parent_id, name) = self.lookup_parent_dir(path, VfsOperation::CreateDir)?;
        if self.directory_child(parent_id, name).is_some() {
            return Err(StorageError::AlreadyExists {
                operation: VfsOperation::CreateDir,
                path: path.clone(),
            });
        }
        if self.node_limit_reached() {
            return Err(StorageError::LimitExceeded {
                operation: VfsOperation::CreateDir,
                path: path.clone(),
                resource: StorageResource::Nodes,
                limit: u64::from(self.limits.max_nodes),
                used: self.inodes.len().saturating_sub(1) as u64,
            });
        }
        let id = self.allocate_inode_id(VfsOperation::CreateDir)?;
        let name = name.to_owned();
        self.inodes.insert(
            id,
            Inode {
                kind: InodeKind::Directory(DirectoryData {
                    children: BTreeMap::new(),
                    durable_children: BTreeMap::new(),
                }),
                live_links: 1,
                durable_links: 0,
                open_count: 0,
            },
        );
        self.insert_child_raw(parent_id, &name, id);
        Ok(())
    }

    pub fn create_dir(&mut self, path: &VfsPath) -> Result<(), StorageError> {
        self.run_faulted(VfsOperation::CreateDir, path, |vfs, _| {
            vfs.create_dir_core(path)
        })
    }

    pub fn create_dir_all(&mut self, path: &VfsPath) -> Result<(), StorageError> {
        if path.is_root() {
            return Ok(());
        }
        let mut current = VfsPath::root();
        for component in path.as_str().split('/') {
            current = current
                .join(component)
                .map_err(|reason| StorageError::InvalidPath {
                    path: path.as_str().to_owned(),
                    reason,
                })?;
            match self.symlink_metadata(&current) {
                Ok(metadata) if metadata.kind == NodeKind::Directory => {}
                Ok(_) => {
                    return Err(StorageError::NotDirectory {
                        operation: VfsOperation::CreateDir,
                        path: current,
                    });
                }
                Err(StorageError::NotFound { .. }) => self.create_dir(&current)?,
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn create_new_file_core(&mut self, path: &VfsPath) -> Result<HandleId, StorageError> {
        if path.is_root() {
            return Err(StorageError::AlreadyExists {
                operation: VfsOperation::CreateFile,
                path: path.clone(),
            });
        }
        let (parent_id, name) = self.lookup_parent_dir(path, VfsOperation::CreateFile)?;
        if self.directory_child(parent_id, name).is_some() {
            return Err(StorageError::AlreadyExists {
                operation: VfsOperation::CreateFile,
                path: path.clone(),
            });
        }
        if self.node_limit_reached() {
            return Err(StorageError::LimitExceeded {
                operation: VfsOperation::CreateFile,
                path: path.clone(),
                resource: StorageResource::Nodes,
                limit: u64::from(self.limits.max_nodes),
                used: self.inodes.len().saturating_sub(1) as u64,
            });
        }
        if self.handle_limit_reached() {
            return Err(StorageError::LimitExceeded {
                operation: VfsOperation::CreateFile,
                path: path.clone(),
                resource: StorageResource::OpenHandles,
                limit: u64::from(self.limits.max_open_handles),
                used: self.handles.len() as u64,
            });
        }
        let id = self.allocate_inode_id(VfsOperation::CreateFile)?;
        let handle = self.allocate_handle_id(VfsOperation::CreateFile)?;
        let name = name.to_owned();
        self.inodes.insert(
            id,
            Inode {
                kind: InodeKind::File(FileData {
                    contents: Vec::new(),
                    durable_len: 0,
                    revision: 0,
                }),
                live_links: 1,
                durable_links: 0,
                open_count: 1,
            },
        );
        self.insert_child_raw(parent_id, &name, id);
        self.handles.insert(
            handle,
            HandleState {
                inode: id,
                path: path.clone(),
                unflushed_bytes: 0,
            },
        );
        Ok(handle)
    }

    pub fn create_new_file(&mut self, path: &VfsPath) -> Result<HandleId, StorageError> {
        self.run_faulted(VfsOperation::CreateFile, path, |vfs, _| {
            vfs.create_new_file_core(path)
        })
    }

    fn open_file_core(
        &mut self,
        path: &VfsPath,
        intent: OpenIntent,
    ) -> Result<HandleId, StorageError> {
        let operation = VfsOperation::OpenFile;
        if path.is_root() {
            return Err(StorageError::IsDirectory {
                operation,
                path: path.clone(),
            });
        }
        if self.handle_limit_reached() {
            return Err(StorageError::LimitExceeded {
                operation,
                path: path.clone(),
                resource: StorageResource::OpenHandles,
                limit: u64::from(self.limits.max_open_handles),
                used: self.handles.len() as u64,
            });
        }
        let (parent_id, name) = self.lookup_parent_dir(path, operation)?;
        let create_if_missing = matches!(
            intent,
            OpenIntent::AppendCreate | OpenIntent::TruncateCreate
        );
        let inode_id = match self.directory_child(parent_id, name) {
            Some(_) => self
                .resolve_follow(path)
                .map_err(|error| Self::storage_error(operation, path, error))?,
            None => {
                if !create_if_missing {
                    return Err(StorageError::NotFound {
                        operation,
                        path: path.clone(),
                    });
                }
                if self.node_limit_reached() {
                    return Err(StorageError::LimitExceeded {
                        operation,
                        path: path.clone(),
                        resource: StorageResource::Nodes,
                        limit: u64::from(self.limits.max_nodes),
                        used: self.inodes.len().saturating_sub(1) as u64,
                    });
                }
                let id = self.allocate_inode_id(operation)?;
                let name = name.to_owned();
                self.inodes.insert(
                    id,
                    Inode {
                        kind: InodeKind::File(FileData {
                            contents: Vec::new(),
                            durable_len: 0,
                            revision: 0,
                        }),
                        live_links: 1,
                        durable_links: 0,
                        open_count: 0,
                    },
                );
                self.insert_child_raw(parent_id, &name, id);
                id
            }
        };
        let existing_len = match self.inodes.get(&inode_id) {
            Some(Inode {
                kind: InodeKind::File(file),
                ..
            }) => file.contents.len() as u64,
            Some(Inode {
                kind: InodeKind::Directory(_),
                ..
            }) => {
                return Err(StorageError::IsDirectory {
                    operation,
                    path: path.clone(),
                });
            }
            Some(_) => {
                return Err(StorageError::NotRegularFile {
                    operation,
                    path: path.clone(),
                });
            }
            None => {
                return Err(StorageError::NotFound {
                    operation,
                    path: path.clone(),
                });
            }
        };
        let truncate = matches!(
            intent,
            OpenIntent::TruncateExisting | OpenIntent::TruncateCreate
        );
        if truncate && existing_len > 0 {
            if let Some(Inode {
                kind: InodeKind::File(file),
                ..
            }) = self.inodes.get_mut(&inode_id)
            {
                file.contents.clear();
                file.durable_len = 0;
                file.revision = file.revision.saturating_add(1);
            }
            self.owned_bytes = self.owned_bytes.saturating_sub(existing_len);
            self.counters.bytes_truncated =
                self.counters.bytes_truncated.saturating_add(existing_len);
        }
        let handle = self.allocate_handle_id(operation)?;
        if let Some(Inode { open_count, .. }) = self.inodes.get_mut(&inode_id) {
            *open_count = open_count.saturating_add(1);
        }
        self.handles.insert(
            handle,
            HandleState {
                inode: inode_id,
                path: path.clone(),
                unflushed_bytes: 0,
            },
        );
        Ok(handle)
    }

    pub fn open_append_file(
        &mut self,
        path: &VfsPath,
        open: AppendOpen,
    ) -> Result<HandleId, StorageError> {
        let intent = match open {
            AppendOpen::Existing => OpenIntent::AppendExisting,
            AppendOpen::CreateIfMissing => OpenIntent::AppendCreate,
        };
        self.run_faulted(VfsOperation::OpenFile, path, |vfs, _| {
            vfs.open_file_core(path, intent)
        })
    }

    pub fn open_truncate_file(
        &mut self,
        path: &VfsPath,
        open: TruncateOpen,
    ) -> Result<HandleId, StorageError> {
        let intent = match open {
            TruncateOpen::Existing => OpenIntent::TruncateExisting,
            TruncateOpen::CreateIfMissing => OpenIntent::TruncateCreate,
        };
        self.run_faulted(VfsOperation::OpenFile, path, |vfs, _| {
            vfs.open_file_core(path, intent)
        })
    }

    fn handle_path_for_operation(&self, handle: HandleId) -> Result<VfsPath, StorageError> {
        self.handles
            .get(&handle)
            .map(|state| state.path.clone())
            .ok_or(StorageError::InvalidHandle { handle })
    }

    fn write_core(
        &mut self,
        handle: HandleId,
        bytes: &[u8],
        short: Option<usize>,
    ) -> Result<usize, StorageError> {
        let path = self.handle_path_for_operation(handle)?;
        let Some(state) = self.handles.get(&handle) else {
            return Err(StorageError::InvalidHandle { handle });
        };
        let inode_id = state.inode;
        let requested = bytes.len();
        let accepted = short.map_or(requested, |limit| requested.min(limit));
        let file_used = match self.inodes.get(&inode_id) {
            Some(Inode {
                kind: InodeKind::File(file),
                ..
            }) => file.contents.len() as u64,
            _ => return Err(StorageError::InvalidHandle { handle }),
        };
        let new_file_len = file_used.saturating_add(accepted as u64);
        if accepted > 0 && self.owned_bytes >= self.limits.capacity_bytes {
            return Err(StorageError::NoSpace {
                operation: VfsOperation::Write,
                path,
                requested_bytes: accepted as u64,
                resource: StorageResource::DeviceBytes,
                limit_bytes: self.limits.capacity_bytes,
                used_bytes: self.owned_bytes,
            });
        }
        if new_file_len > self.limits.max_file_bytes {
            return Err(StorageError::NoSpace {
                operation: VfsOperation::Write,
                path,
                requested_bytes: accepted as u64,
                resource: StorageResource::FileBytes,
                limit_bytes: self.limits.max_file_bytes,
                used_bytes: file_used,
            });
        }
        let new_total = self.owned_bytes.saturating_add(accepted as u64);
        if new_total > self.limits.capacity_bytes {
            return Err(StorageError::NoSpace {
                operation: VfsOperation::Write,
                path,
                requested_bytes: accepted as u64,
                resource: StorageResource::DeviceBytes,
                limit_bytes: self.limits.capacity_bytes,
                used_bytes: self.owned_bytes,
            });
        }
        if accepted > 0 {
            if let Some(Inode {
                kind: InodeKind::File(file),
                ..
            }) = self.inodes.get_mut(&inode_id)
            {
                file.contents.extend_from_slice(&bytes[..accepted]);
                file.revision = file.revision.saturating_add(1);
            }
            self.owned_bytes = new_total;
            if self.owned_bytes > self.peak_owned_bytes {
                self.peak_owned_bytes = self.owned_bytes;
            }
            self.counters.bytes_written =
                self.counters.bytes_written.saturating_add(accepted as u64);
            if let Some(state) = self.handles.get_mut(&handle) {
                state.unflushed_bytes = state.unflushed_bytes.saturating_add(accepted as u64);
            }
        }
        if short.is_some() && accepted < requested {
            self.counters.short_writes = self.counters.short_writes.saturating_add(1);
        }
        Ok(accepted)
    }

    pub fn write(&mut self, handle: HandleId, bytes: &[u8]) -> Result<usize, StorageError> {
        let path = self.handle_path_for_operation(handle)?;
        self.run_faulted(VfsOperation::Write, &path, |vfs, short| {
            vfs.write_core(handle, bytes, short)
        })
    }

    pub fn write_all(&mut self, handle: HandleId, bytes: &[u8]) -> Result<(), StorageError> {
        let path = self.handle_path_for_operation(handle)?;
        let written = self.run_faulted(VfsOperation::Write, &path, |vfs, short| {
            vfs.write_core(handle, bytes, short)
        })?;
        if written != bytes.len() {
            return Err(StorageError::ShortWrite {
                operation: VfsOperation::Write,
                path,
                requested_bytes: bytes.len() as u64,
                written_bytes: written as u64,
            });
        }
        Ok(())
    }

    fn flush_core(&mut self, handle: HandleId) -> Result<(), StorageError> {
        let Some(state) = self.handles.get_mut(&handle) else {
            return Err(StorageError::InvalidHandle { handle });
        };
        state.unflushed_bytes = 0;
        self.counters.flushes = self.counters.flushes.saturating_add(1);
        Ok(())
    }

    pub fn flush(&mut self, handle: HandleId) -> Result<(), StorageError> {
        let path = self.handle_path_for_operation(handle)?;
        self.run_faulted(VfsOperation::Flush, &path, |vfs, _| vfs.flush_core(handle))
    }

    fn sync_file_core(&mut self, handle: HandleId) -> Result<(), StorageError> {
        let Some(state) = self.handles.get(&handle) else {
            return Err(StorageError::InvalidHandle { handle });
        };
        let inode_id = state.inode;
        match self.inodes.get_mut(&inode_id) {
            Some(Inode {
                kind: InodeKind::File(file),
                ..
            }) => {
                file.durable_len = file.contents.len();
            }
            Some(_) => return Err(StorageError::InvalidHandle { handle }),
            None => return Err(StorageError::InvalidHandle { handle }),
        }
        self.counters.file_syncs = self.counters.file_syncs.saturating_add(1);
        Ok(())
    }

    pub fn sync_file(&mut self, handle: HandleId) -> Result<(), StorageError> {
        let path = self.handle_path_for_operation(handle)?;
        self.run_faulted(VfsOperation::SyncFile, &path, |vfs, _| {
            vfs.sync_file_core(handle)
        })
    }

    fn truncate_tail_core(&mut self, handle: HandleId, bytes: u64) -> Result<(), StorageError> {
        let Some(state) = self.handles.get(&handle) else {
            return Err(StorageError::InvalidHandle { handle });
        };
        let inode_id = state.inode;
        let len = match self.inodes.get(&inode_id) {
            Some(Inode {
                kind: InodeKind::File(file),
                ..
            }) => file.contents.len(),
            _ => return Err(StorageError::InvalidHandle { handle }),
        };
        let remove = usize::try_from(bytes.min(len as u64)).unwrap_or(len);
        let new_len = len.saturating_sub(remove);
        if let Some(Inode {
            kind: InodeKind::File(file),
            ..
        }) = self.inodes.get_mut(&inode_id)
        {
            file.contents.truncate(new_len);
            file.durable_len = file.durable_len.min(new_len);
            if remove > 0 {
                file.revision = file.revision.saturating_add(1);
            }
        }
        self.owned_bytes = self.owned_bytes.saturating_sub(remove as u64);
        self.counters.bytes_truncated = self.counters.bytes_truncated.saturating_add(remove as u64);
        if let Some(state) = self.handles.get_mut(&handle) {
            state.unflushed_bytes = state.unflushed_bytes.saturating_sub(remove as u64);
        }
        Ok(())
    }

    pub fn truncate_tail(&mut self, handle: HandleId, bytes: u64) -> Result<(), StorageError> {
        let path = self.handle_path_for_operation(handle)?;
        self.run_faulted(VfsOperation::Truncate, &path, |vfs, _| {
            vfs.truncate_tail_core(handle, bytes)
        })
    }

    fn close_core(&mut self, handle: HandleId) -> Result<(), StorageError> {
        let Some(state) = self.handles.remove(&handle) else {
            return Err(StorageError::InvalidHandle { handle });
        };
        if let Some(Inode { open_count, .. }) = self.inodes.get_mut(&state.inode) {
            *open_count = open_count.saturating_sub(1);
        }
        self.maybe_drop_inode(state.inode);
        self.counters.closes = self.counters.closes.saturating_add(1);
        Ok(())
    }

    pub fn close(&mut self, handle: HandleId) -> Result<(), StorageError> {
        let path = self.handle_path_for_operation(handle)?;
        self.run_faulted(VfsOperation::Close, &path, |vfs, _| vfs.close_core(handle))
    }

    fn sync_dir_core(&mut self, path: &VfsPath) -> Result<(), StorageError> {
        let dir_id = self
            .resolve_follow(path)
            .map_err(|error| Self::storage_error(VfsOperation::SyncDir, path, error))?;
        let is_directory = matches!(
            self.inodes.get(&dir_id),
            Some(Inode {
                kind: InodeKind::Directory(_),
                ..
            })
        );
        if !is_directory {
            return Err(StorageError::NotDirectory {
                operation: VfsOperation::SyncDir,
                path: path.clone(),
            });
        }
        let mut removed = Vec::new();
        let mut added = Vec::new();
        if let Some(Inode {
            kind: InodeKind::Directory(directory),
            ..
        }) = self.inodes.get_mut(&dir_id)
        {
            let previous =
                std::mem::replace(&mut directory.durable_children, directory.children.clone());
            for (name, old_id) in &previous {
                match directory.durable_children.get(name) {
                    Some(new_id) if new_id == old_id => {}
                    _ => removed.push(*old_id),
                }
            }
            for (name, new_id) in &directory.durable_children {
                match previous.get(name) {
                    Some(old_id) if old_id == new_id => {}
                    _ => added.push(*new_id),
                }
            }
        }
        for id in &removed {
            if let Some(Inode { durable_links, .. }) = self.inodes.get_mut(id) {
                *durable_links = durable_links.saturating_sub(1);
            }
        }
        for id in &added {
            if let Some(Inode { durable_links, .. }) = self.inodes.get_mut(id) {
                *durable_links = durable_links.saturating_add(1);
            }
        }
        for id in removed {
            self.maybe_drop_inode(id);
        }
        self.counters.dir_syncs = self.counters.dir_syncs.saturating_add(1);
        Ok(())
    }

    pub fn sync_dir(&mut self, path: &VfsPath) -> Result<(), StorageError> {
        self.run_faulted(VfsOperation::SyncDir, path, |vfs, _| {
            vfs.sync_dir_core(path)
        })
    }

    fn rename_core(
        &mut self,
        from: &VfsPath,
        to: &VfsPath,
        replace: bool,
    ) -> Result<(), StorageError> {
        let operation = VfsOperation::Rename;
        if from.is_root() || to.is_root() {
            return Err(StorageError::RootNotAllowed { operation });
        }
        let (from_parent, from_name) = self.lookup_parent_dir(from, operation)?;
        let Some(from_id) = self.directory_child(from_parent, from_name) else {
            return Err(StorageError::NotFound {
                operation,
                path: from.clone(),
            });
        };
        let (to_parent, to_name) = self.lookup_parent_dir(to, operation)?;
        if from == to {
            return Ok(());
        }
        if let Some(dest_id) = self.directory_child(to_parent, to_name) {
            if !replace {
                return Err(StorageError::AlreadyExists {
                    operation,
                    path: to.clone(),
                });
            }
            let source_is_directory = matches!(
                self.inodes.get(&from_id),
                Some(Inode {
                    kind: InodeKind::Directory(_),
                    ..
                })
            );
            let destination_is_directory = matches!(
                self.inodes.get(&dest_id),
                Some(Inode {
                    kind: InodeKind::Directory(_),
                    ..
                })
            );
            if source_is_directory || destination_is_directory {
                return Err(StorageError::AlreadyExists {
                    operation,
                    path: to.clone(),
                });
            }
            self.remove_child_raw(to_parent, to_name);
            self.release_live_reference(dest_id);
        }
        let from_name_owned = from_name.to_owned();
        let to_name_owned = to_name.to_owned();
        let removed = self.remove_child_raw(from_parent, &from_name_owned);
        if removed.is_none() {
            return Err(StorageError::NotFound {
                operation,
                path: from.clone(),
            });
        }
        if !self.insert_child_raw(to_parent, &to_name_owned, from_id) {
            return Err(StorageError::AlreadyExists {
                operation,
                path: to.clone(),
            });
        }
        self.counters.renames = self.counters.renames.saturating_add(1);
        Ok(())
    }

    pub fn rename(&mut self, from: &VfsPath, to: &VfsPath) -> Result<(), StorageError> {
        self.run_faulted(VfsOperation::Rename, to, |vfs, _| {
            vfs.rename_core(from, to, true)
        })
    }

    pub fn rename_no_replace(&mut self, from: &VfsPath, to: &VfsPath) -> Result<(), StorageError> {
        self.run_faulted(VfsOperation::Rename, to, |vfs, _| {
            vfs.rename_core(from, to, false)
        })
    }

    fn hard_link_core(
        &mut self,
        existing: &VfsPath,
        new_path: &VfsPath,
    ) -> Result<(), StorageError> {
        let operation = VfsOperation::HardLink;
        if new_path.is_root() {
            return Err(StorageError::RootNotAllowed { operation });
        }
        let source_id = self.lookup_no_follow(existing, operation)?;
        let source_is_file = matches!(
            self.inodes.get(&source_id),
            Some(Inode {
                kind: InodeKind::File(_),
                ..
            })
        );
        if !source_is_file {
            return Err(StorageError::NotRegularFile {
                operation,
                path: existing.clone(),
            });
        }
        let (parent_id, name) = self.lookup_parent_dir(new_path, operation)?;
        if self.directory_child(parent_id, name).is_some() {
            return Err(StorageError::AlreadyExists {
                operation,
                path: new_path.clone(),
            });
        }
        let name = name.to_owned();
        self.insert_child_raw(parent_id, &name, source_id);
        if let Some(Inode { live_links, .. }) = self.inodes.get_mut(&source_id) {
            *live_links = live_links.saturating_add(1);
        }
        self.counters.hard_links = self.counters.hard_links.saturating_add(1);
        Ok(())
    }

    pub fn hard_link(
        &mut self,
        existing: &VfsPath,
        new_path: &VfsPath,
    ) -> Result<(), StorageError> {
        self.run_faulted(VfsOperation::HardLink, new_path, |vfs, _| {
            vfs.hard_link_core(existing, new_path)
        })
    }

    fn symlink_core(&mut self, target: &VfsPath, link: &VfsPath) -> Result<(), StorageError> {
        let operation = VfsOperation::Symlink;
        if link.is_root() {
            return Err(StorageError::RootNotAllowed { operation });
        }
        let (parent_id, name) = self.lookup_parent_dir(link, operation)?;
        if self.directory_child(parent_id, name).is_some() {
            return Err(StorageError::AlreadyExists {
                operation,
                path: link.clone(),
            });
        }
        if self.node_limit_reached() {
            return Err(StorageError::LimitExceeded {
                operation,
                path: link.clone(),
                resource: StorageResource::Nodes,
                limit: u64::from(self.limits.max_nodes),
                used: self.inodes.len().saturating_sub(1) as u64,
            });
        }
        let id = self.allocate_inode_id(operation)?;
        let name = name.to_owned();
        self.inodes.insert(
            id,
            Inode {
                kind: InodeKind::Symlink(SymlinkData {
                    target: target.clone(),
                }),
                live_links: 1,
                durable_links: 0,
                open_count: 0,
            },
        );
        self.insert_child_raw(parent_id, &name, id);
        self.counters.symlinks = self.counters.symlinks.saturating_add(1);
        Ok(())
    }

    pub fn symlink(&mut self, target: &VfsPath, link: &VfsPath) -> Result<(), StorageError> {
        self.run_faulted(VfsOperation::Symlink, link, |vfs, _| {
            vfs.symlink_core(target, link)
        })
    }

    fn maybe_drop_inode(&mut self, id: NodeId) {
        if id == self.root {
            return;
        }
        let should_drop = match self.inodes.get(&id) {
            Some(inode) => {
                inode.live_links == 0 && inode.durable_links == 0 && inode.open_count == 0
            }
            None => false,
        };
        if should_drop {
            let Some(inode) = self.inodes.remove(&id) else {
                return;
            };
            let mut released = Vec::new();
            match inode.kind {
                InodeKind::File(file) => {
                    self.owned_bytes = self.owned_bytes.saturating_sub(file.contents.len() as u64);
                }
                InodeKind::Directory(directory) => {
                    for child_id in directory.children.values() {
                        if let Some(child) = self.inodes.get_mut(child_id) {
                            child.live_links = child.live_links.saturating_sub(1);
                        }
                        released.push(*child_id);
                    }
                    for child_id in directory.durable_children.values() {
                        if let Some(child) = self.inodes.get_mut(child_id) {
                            child.durable_links = child.durable_links.saturating_sub(1);
                        }
                        released.push(*child_id);
                    }
                }
                InodeKind::Symlink(_) => {}
            }
            released.sort_unstable();
            released.dedup();
            for child_id in released {
                self.maybe_drop_inode(child_id);
            }
        }
    }

    fn release_live_reference(&mut self, id: NodeId) {
        if let Some(Inode { live_links, .. }) = self.inodes.get_mut(&id) {
            *live_links = live_links.saturating_sub(1);
        }
        self.maybe_drop_inode(id);
    }

    fn release_subtree(&mut self, node_id: NodeId) {
        let is_directory = matches!(
            self.inodes.get(&node_id),
            Some(Inode {
                kind: InodeKind::Directory(_),
                ..
            })
        );
        if !is_directory {
            return;
        }
        let names: Vec<String> = match &self.inodes.get(&node_id) {
            Some(Inode {
                kind: InodeKind::Directory(directory),
                ..
            }) => directory.children.keys().cloned().collect(),
            _ => Vec::new(),
        };
        for name in names {
            if let Some(child_id) = self.remove_child_raw(node_id, &name) {
                self.release_subtree(child_id);
                self.release_live_reference(child_id);
            }
        }
    }

    fn remove_file_core(&mut self, path: &VfsPath) -> Result<(), StorageError> {
        let operation = VfsOperation::RemoveFile;
        if path.is_root() {
            return Err(StorageError::RootNotAllowed { operation });
        }
        let (parent_id, name) = self.lookup_parent_dir(path, operation)?;
        let name_owned = name.to_owned();
        let Some(child_id) = self.directory_child(parent_id, &name_owned) else {
            return Err(StorageError::NotFound {
                operation,
                path: path.clone(),
            });
        };
        let is_directory = matches!(
            self.inodes.get(&child_id),
            Some(Inode {
                kind: InodeKind::Directory(_),
                ..
            })
        );
        if is_directory {
            return Err(StorageError::IsDirectory {
                operation,
                path: path.clone(),
            });
        }
        self.remove_child_raw(parent_id, &name_owned);
        self.release_live_reference(child_id);
        self.counters.removes = self.counters.removes.saturating_add(1);
        Ok(())
    }

    pub fn remove_file(&mut self, path: &VfsPath) -> Result<(), StorageError> {
        self.run_faulted(VfsOperation::RemoveFile, path, |vfs, _| {
            vfs.remove_file_core(path)
        })
    }

    fn remove_dir_core(&mut self, path: &VfsPath) -> Result<(), StorageError> {
        let operation = VfsOperation::RemoveDir;
        if path.is_root() {
            return Err(StorageError::RootNotAllowed { operation });
        }
        let (parent_id, name) = self.lookup_parent_dir(path, operation)?;
        let name_owned = name.to_owned();
        let Some(child_id) = self.directory_child(parent_id, &name_owned) else {
            return Err(StorageError::NotFound {
                operation,
                path: path.clone(),
            });
        };
        let is_directory = match self.inodes.get(&child_id) {
            Some(Inode {
                kind: InodeKind::Directory(directory),
                ..
            }) => {
                if !directory.children.is_empty() {
                    return Err(StorageError::DirectoryNotEmpty {
                        operation,
                        path: path.clone(),
                    });
                }
                true
            }
            _ => false,
        };
        if !is_directory {
            return Err(StorageError::NotDirectory {
                operation,
                path: path.clone(),
            });
        }
        self.remove_child_raw(parent_id, &name_owned);
        self.release_live_reference(child_id);
        self.counters.removes = self.counters.removes.saturating_add(1);
        Ok(())
    }

    pub fn remove_dir(&mut self, path: &VfsPath) -> Result<(), StorageError> {
        self.run_faulted(VfsOperation::RemoveDir, path, |vfs, _| {
            vfs.remove_dir_core(path)
        })
    }

    fn remove_dir_all_core(&mut self, path: &VfsPath) -> Result<(), StorageError> {
        let operation = VfsOperation::RemoveDir;
        if path.is_root() {
            return Err(StorageError::RootNotAllowed { operation });
        }
        let (parent_id, name) = self.lookup_parent_dir(path, operation)?;
        let name_owned = name.to_owned();
        let Some(child_id) = self.directory_child(parent_id, &name_owned) else {
            return Err(StorageError::NotFound {
                operation,
                path: path.clone(),
            });
        };
        let is_directory = matches!(
            self.inodes.get(&child_id),
            Some(Inode {
                kind: InodeKind::Directory(_),
                ..
            })
        );
        if !is_directory {
            return Err(StorageError::NotDirectory {
                operation,
                path: path.clone(),
            });
        }
        self.remove_child_raw(parent_id, &name_owned);
        self.release_subtree(child_id);
        self.release_live_reference(child_id);
        self.counters.removes = self.counters.removes.saturating_add(1);
        Ok(())
    }

    pub fn remove_dir_all(&mut self, path: &VfsPath) -> Result<(), StorageError> {
        self.run_faulted(VfsOperation::RemoveDir, path, |vfs, _| {
            vfs.remove_dir_all_core(path)
        })
    }

    fn metadata_from_inode(
        &self,
        id: NodeId,
        path: &VfsPath,
    ) -> Result<NodeMetadata, StorageError> {
        let inode = self.inodes.get(&id).ok_or_else(|| StorageError::NotFound {
            operation: VfsOperation::Inspect,
            path: path.clone(),
        })?;
        match &inode.kind {
            InodeKind::File(file) => Ok(NodeMetadata {
                kind: NodeKind::File,
                size_bytes: file.contents.len() as u64,
                durable_bytes: file.durable_len.min(file.contents.len()) as u64,
                revision: file.revision,
                live_links: inode.live_links,
            }),
            InodeKind::Directory(_) => Ok(NodeMetadata {
                kind: NodeKind::Directory,
                size_bytes: 0,
                durable_bytes: 0,
                revision: 0,
                live_links: inode.live_links,
            }),
            InodeKind::Symlink(symlink) => {
                let size = symlink.target.as_str().len() as u64;
                Ok(NodeMetadata {
                    kind: NodeKind::Symlink,
                    size_bytes: size,
                    durable_bytes: size,
                    revision: 0,
                    live_links: inode.live_links,
                })
            }
        }
    }

    pub fn metadata(&self, path: &VfsPath) -> Result<NodeMetadata, StorageError> {
        let id = self
            .resolve_follow(path)
            .map_err(|error| Self::storage_error(VfsOperation::Inspect, path, error))?;
        self.metadata_from_inode(id, path)
    }

    pub fn symlink_metadata(&self, path: &VfsPath) -> Result<NodeMetadata, StorageError> {
        let id = self.lookup_no_follow(path, VfsOperation::Inspect)?;
        self.metadata_from_inode(id, path)
    }

    pub fn file_bytes(&self, path: &VfsPath) -> Result<&[u8], StorageError> {
        let id = self
            .resolve_follow(path)
            .map_err(|error| Self::storage_error(VfsOperation::Read, path, error))?;
        match self.inodes.get(&id) {
            Some(Inode {
                kind: InodeKind::File(file),
                ..
            }) => Ok(&file.contents),
            Some(Inode {
                kind: InodeKind::Directory(_),
                ..
            }) => Err(StorageError::IsDirectory {
                operation: VfsOperation::Read,
                path: path.clone(),
            }),
            Some(_) => Err(StorageError::NotRegularFile {
                operation: VfsOperation::Read,
                path: path.clone(),
            }),
            None => Err(StorageError::NotFound {
                operation: VfsOperation::Read,
                path: path.clone(),
            }),
        }
    }

    pub fn read_file(&mut self, path: &VfsPath) -> Result<Vec<u8>, StorageError> {
        self.run_faulted(VfsOperation::Read, path, |vfs, _| {
            vfs.file_bytes(path).map(|bytes| bytes.to_vec())
        })
    }

    pub fn same_file(&self, first: &VfsPath, second: &VfsPath) -> Result<bool, StorageError> {
        let first_id = self.lookup_no_follow(first, VfsOperation::Inspect)?;
        let second_id = self.lookup_no_follow(second, VfsOperation::Inspect)?;
        if first_id != second_id {
            return Ok(false);
        }
        Ok(matches!(
            self.inodes.get(&first_id),
            Some(Inode {
                kind: InodeKind::File(_),
                ..
            })
        ))
    }

    pub fn path_has_open_handle(&self, path: &VfsPath) -> bool {
        let resolved = self.resolve_follow(path).ok();
        self.handles
            .values()
            .any(|state| state.path == *path || resolved.is_some_and(|id| state.inode == id))
    }

    pub fn crash(&mut self) -> CrashReport {
        let mut report = CrashReport {
            discarded_handles: self.handles.len() as u64,
            ..CrashReport::default()
        };
        self.handles.clear();
        let mut dir_snapshots = Vec::new();
        let mut reachable = BTreeSet::new();
        let mut visited_dirs = BTreeSet::new();
        reachable.insert(self.root);
        let mut stack = vec![self.root];
        while let Some(dir_id) = stack.pop() {
            if !visited_dirs.insert(dir_id) {
                continue;
            }
            let durable_children = match self.inodes.get(&dir_id) {
                Some(Inode {
                    kind: InodeKind::Directory(directory),
                    ..
                }) => directory.durable_children.clone(),
                _ => continue,
            };
            for child_id in durable_children.values() {
                if reachable.insert(*child_id)
                    && matches!(
                        self.inodes.get(child_id),
                        Some(Inode {
                            kind: InodeKind::Directory(_),
                            ..
                        })
                    )
                {
                    stack.push(*child_id);
                }
            }
            dir_snapshots.push((dir_id, durable_children));
        }
        let mut references: BTreeMap<NodeId, u32> = BTreeMap::new();
        for (_, children) in &dir_snapshots {
            for child_id in children.values() {
                *references.entry(*child_id).or_insert(0) += 1;
            }
        }
        for (dir_id, durable_children) in &dir_snapshots {
            if let Some(Inode {
                kind: InodeKind::Directory(directory),
                ..
            }) = self.inodes.get_mut(dir_id)
            {
                directory.children = durable_children.clone();
            }
        }
        let all_ids: Vec<NodeId> = self.inodes.keys().copied().collect();
        for id in all_ids {
            if !reachable.contains(&id)
                && let Some(inode) = self.inodes.remove(&id)
            {
                match inode.kind {
                    InodeKind::File(file) => {
                        report.discarded_files = report.discarded_files.saturating_add(1);
                        report.discarded_bytes = report
                            .discarded_bytes
                            .saturating_add(file.contents.len() as u64);
                    }
                    InodeKind::Directory(_) => {
                        report.discarded_directories =
                            report.discarded_directories.saturating_add(1);
                    }
                    InodeKind::Symlink(_) => {
                        report.discarded_symlinks = report.discarded_symlinks.saturating_add(1);
                    }
                }
            }
        }
        for (id, inode) in self.inodes.iter_mut() {
            let links = if *id == self.root {
                0
            } else {
                *references.get(id).unwrap_or(&0)
            };
            inode.live_links = links;
            inode.durable_links = links;
            inode.open_count = 0;
            if let InodeKind::File(file) = &mut inode.kind {
                let durable = file.durable_len.min(file.contents.len());
                if file.contents.len() > durable {
                    let lost = (file.contents.len() - durable) as u64;
                    report.truncated_files = report.truncated_files.saturating_add(1);
                    report.lost_volatile_bytes = report.lost_volatile_bytes.saturating_add(lost);
                    file.contents.truncate(durable);
                }
                file.durable_len = durable;
            }
        }
        let mut total = 0_u64;
        for inode in self.inodes.values() {
            if let InodeKind::File(file) = &inode.kind {
                total = total.saturating_add(file.contents.len() as u64);
            }
        }
        self.owned_bytes = total;
        self.counters.crashes = self.counters.crashes.saturating_add(1);
        self.counters.crash_lost_bytes = self
            .counters
            .crash_lost_bytes
            .saturating_add(report.lost_volatile_bytes)
            .saturating_add(report.discarded_bytes);
        self.counters.crash_truncated_files = self
            .counters
            .crash_truncated_files
            .saturating_add(report.truncated_files);
        report
    }

    pub fn accounting(&self) -> StorageAccounting {
        let mut accounting = StorageAccounting {
            total_file_bytes: 0,
            live_file_bytes: 0,
            durable_file_bytes: 0,
            volatile_file_bytes: 0,
            peak_file_bytes: self.peak_owned_bytes,
            file_inodes: 0,
            live_files: 0,
            retained_files: 0,
            directories: 0,
            symlinks: 0,
            live_links: 0,
            hardlinks: 0,
            open_handles: self.handles.len() as u64,
            operations: self.counters.operations,
            bytes_written: self.counters.bytes_written,
            bytes_truncated: self.counters.bytes_truncated,
            file_syncs: self.counters.file_syncs,
            dir_syncs: self.counters.dir_syncs,
            flushes: self.counters.flushes,
            closes: self.counters.closes,
            short_writes: self.counters.short_writes,
            injected_faults: self.counters.injected_faults,
            crashes: self.counters.crashes,
            crash_lost_bytes: self.counters.crash_lost_bytes,
            crash_truncated_files: self.counters.crash_truncated_files,
            fault_rules_consumed: self.faults.consumed_count(),
            history_records: self.history.len() as u64,
            history_dropped: self.history_dropped,
        };
        for (id, inode) in &self.inodes {
            accounting.live_links = accounting
                .live_links
                .saturating_add(u64::from(inode.live_links));
            match &inode.kind {
                InodeKind::File(file) => {
                    let len = file.contents.len() as u64;
                    let durable = file.durable_len.min(file.contents.len()) as u64;
                    accounting.file_inodes = accounting.file_inodes.saturating_add(1);
                    accounting.total_file_bytes = accounting.total_file_bytes.saturating_add(len);
                    accounting.durable_file_bytes =
                        accounting.durable_file_bytes.saturating_add(durable);
                    if inode.live_links > 0 {
                        accounting.live_files = accounting.live_files.saturating_add(1);
                        accounting.live_file_bytes = accounting.live_file_bytes.saturating_add(len);
                    } else {
                        accounting.retained_files = accounting.retained_files.saturating_add(1);
                    }
                    accounting.hardlinks = accounting
                        .hardlinks
                        .saturating_add(u64::from(inode.live_links.saturating_sub(1)));
                }
                InodeKind::Directory(_) => {
                    if *id != self.root {
                        accounting.directories = accounting.directories.saturating_add(1);
                    }
                }
                InodeKind::Symlink(_) => {
                    accounting.symlinks = accounting.symlinks.saturating_add(1);
                }
            }
        }
        accounting.volatile_file_bytes = accounting
            .total_file_bytes
            .saturating_sub(accounting.durable_file_bytes);
        accounting
    }

    pub fn verify_invariants(&self) -> Result<StorageAccounting, StorageInvariantViolation> {
        let root_inode = self
            .inodes
            .get(&self.root)
            .ok_or(StorageInvariantViolation::MissingRoot)?;
        if !matches!(&root_inode.kind, InodeKind::Directory(_)) {
            return Err(StorageInvariantViolation::RootNotDirectory);
        }
        let mut live_references: BTreeMap<NodeId, u32> = BTreeMap::new();
        let mut durable_references: BTreeMap<NodeId, u32> = BTreeMap::new();
        for (parent_id, inode) in &self.inodes {
            if let InodeKind::Directory(directory) = &inode.kind {
                for child_id in directory.children.values() {
                    if !self.inodes.contains_key(child_id) {
                        return Err(StorageInvariantViolation::MissingChildInode {
                            parent: *parent_id,
                            child: *child_id,
                        });
                    }
                    *live_references.entry(*child_id).or_insert(0) += 1;
                }
                for child_id in directory.durable_children.values() {
                    if !self.inodes.contains_key(child_id) {
                        return Err(StorageInvariantViolation::MissingChildInode {
                            parent: *parent_id,
                            child: *child_id,
                        });
                    }
                    *durable_references.entry(*child_id).or_insert(0) += 1;
                }
            }
        }
        let mut open_counts: BTreeMap<NodeId, u32> = BTreeMap::new();
        if self.handles.len() as u64 > u64::from(self.limits.max_open_handles) {
            return Err(StorageInvariantViolation::HandleLimitExceeded {
                count: self.handles.len() as u64,
                limit: u64::from(self.limits.max_open_handles),
            });
        }
        for (handle_id, handle) in &self.handles {
            if !self.inodes.contains_key(&handle.inode) {
                return Err(StorageInvariantViolation::HandleMissingInode { handle: *handle_id });
            }
            *open_counts.entry(handle.inode).or_insert(0) += 1;
        }
        let mut observed_bytes = 0_u64;
        for (id, inode) in &self.inodes {
            if *id != self.root {
                let expected_live = *live_references.get(id).unwrap_or(&0);
                if inode.live_links != expected_live {
                    return Err(StorageInvariantViolation::LinkCountMismatch {
                        inode: *id,
                        recorded: inode.live_links,
                        observed: expected_live,
                    });
                }
                let expected_durable = *durable_references.get(id).unwrap_or(&0);
                if inode.durable_links != expected_durable {
                    return Err(StorageInvariantViolation::DurableLinkCountMismatch {
                        inode: *id,
                        recorded: inode.durable_links,
                        observed: expected_durable,
                    });
                }
                let expected_open = *open_counts.get(id).unwrap_or(&0);
                if inode.open_count != expected_open {
                    return Err(StorageInvariantViolation::OpenCountMismatch {
                        inode: *id,
                        recorded: inode.open_count,
                        observed: expected_open,
                    });
                }
                if inode.live_links == 0 && inode.durable_links == 0 && inode.open_count == 0 {
                    return Err(StorageInvariantViolation::OrphanInode { inode: *id });
                }
            } else {
                let expected_open = *open_counts.get(id).unwrap_or(&0);
                if inode.open_count != expected_open {
                    return Err(StorageInvariantViolation::OpenCountMismatch {
                        inode: *id,
                        recorded: inode.open_count,
                        observed: expected_open,
                    });
                }
            }
            if let InodeKind::File(file) = &inode.kind {
                if file.durable_len > file.contents.len() {
                    return Err(StorageInvariantViolation::DurableLengthExceedsContents {
                        inode: *id,
                        durable_bytes: file.durable_len as u64,
                        size_bytes: file.contents.len() as u64,
                    });
                }
                if file.contents.len() as u64 > self.limits.max_file_bytes {
                    return Err(StorageInvariantViolation::FileLimitExceeded {
                        bytes: file.contents.len() as u64,
                        limit: self.limits.max_file_bytes,
                    });
                }
                observed_bytes = observed_bytes.saturating_add(file.contents.len() as u64);
            }
        }
        if observed_bytes != self.owned_bytes {
            return Err(StorageInvariantViolation::OwnedBytesMismatch {
                recorded: self.owned_bytes,
                observed: observed_bytes,
            });
        }
        if self.peak_owned_bytes < self.owned_bytes {
            return Err(StorageInvariantViolation::PeakBelowOwned {
                peak: self.peak_owned_bytes,
                owned: self.owned_bytes,
            });
        }
        if self.owned_bytes > self.limits.capacity_bytes {
            return Err(StorageInvariantViolation::CapacityExceeded {
                bytes: self.owned_bytes,
                capacity: self.limits.capacity_bytes,
            });
        }
        let node_count = self.inodes.len().saturating_sub(1) as u64;
        if node_count > u64::from(self.limits.max_nodes) {
            return Err(StorageInvariantViolation::NodeLimitExceeded {
                count: node_count,
                limit: u64::from(self.limits.max_nodes),
            });
        }
        if self.history.len() > MAX_STORAGE_OPERATION_HISTORY {
            return Err(StorageInvariantViolation::HistoryLimitExceeded {
                records: self.history.len() as u64,
                limit: MAX_STORAGE_OPERATION_HISTORY as u64,
            });
        }
        Ok(self.accounting())
    }

    pub fn state_hash(&self) -> OutputHash {
        let mut hasher = Sha256::new();
        hasher.update(b"capture-sim/storage/v1");
        hasher.update(self.limits.capacity_bytes.to_le_bytes());
        hasher.update(self.limits.max_file_bytes.to_le_bytes());
        hasher.update(self.limits.max_nodes.to_le_bytes());
        hasher.update(self.limits.max_open_handles.to_le_bytes());
        hasher.update(self.owned_bytes.to_le_bytes());
        hasher.update(self.peak_owned_bytes.to_le_bytes());
        hasher.update(self.counters.operations.to_le_bytes());
        hasher.update(self.counters.bytes_written.to_le_bytes());
        hasher.update(self.counters.bytes_truncated.to_le_bytes());
        hasher.update(self.counters.file_syncs.to_le_bytes());
        hasher.update(self.counters.dir_syncs.to_le_bytes());
        hasher.update(self.counters.flushes.to_le_bytes());
        hasher.update(self.counters.closes.to_le_bytes());
        hasher.update(self.counters.short_writes.to_le_bytes());
        hasher.update(self.counters.injected_faults.to_le_bytes());
        hasher.update(self.counters.crashes.to_le_bytes());
        hasher.update(self.counters.crash_lost_bytes.to_le_bytes());
        hasher.update(self.counters.crash_truncated_files.to_le_bytes());
        hasher.update(self.counters.hard_links.to_le_bytes());
        hasher.update(self.counters.renames.to_le_bytes());
        hasher.update(self.counters.symlinks.to_le_bytes());
        hasher.update(self.counters.removes.to_le_bytes());
        self.faults.update_state_hash(&mut hasher);
        hasher.update((self.inodes.len() as u64).to_le_bytes());
        for (id, inode) in &self.inodes {
            hasher.update(id.raw().to_le_bytes());
            hasher.update(inode.live_links.to_le_bytes());
            hasher.update(inode.durable_links.to_le_bytes());
            hasher.update(inode.open_count.to_le_bytes());
            match &inode.kind {
                InodeKind::Directory(directory) => {
                    hasher.update([1_u8]);
                    hash_children(&mut hasher, &directory.children);
                    hash_children(&mut hasher, &directory.durable_children);
                }
                InodeKind::File(file) => {
                    hasher.update([2_u8]);
                    hasher.update((file.contents.len() as u64).to_le_bytes());
                    hasher.update((file.durable_len as u64).to_le_bytes());
                    hasher.update(file.revision.to_le_bytes());
                    hasher.update(&file.contents);
                }
                InodeKind::Symlink(symlink) => {
                    hasher.update([3_u8]);
                    hash_str(&mut hasher, symlink.target.as_str());
                }
            }
        }
        hasher.update((self.handles.len() as u64).to_le_bytes());
        for (id, handle) in &self.handles {
            hasher.update(id.raw().to_le_bytes());
            hasher.update(handle.inode.raw().to_le_bytes());
            hash_str(&mut hasher, handle.path.as_str());
            hasher.update(handle.unflushed_bytes.to_le_bytes());
        }
        hasher.update((self.history.len() as u64).to_le_bytes());
        hasher.update(self.history_dropped.to_le_bytes());
        let digest = hasher.finalize();
        let mut bytes = [0_u8; 32];
        bytes.copy_from_slice(&digest);
        OutputHash::from_bytes(bytes)
    }
}

fn hash_str<D: Digest>(hasher: &mut D, value: &str) {
    let bytes = value.as_bytes();
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn hash_children<D: Digest>(hasher: &mut D, children: &BTreeMap<String, NodeId>) {
    hasher.update((children.len() as u64).to_le_bytes());
    for (name, child) in children {
        hash_str(hasher, name);
        hasher.update(child.raw().to_le_bytes());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueError {
    ZeroCapacity,
    CapacityExceeded {
        capacity_bytes: usize,
        queued_bytes: usize,
        requested_bytes: usize,
    },
}

impl fmt::Display for QueueError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroCapacity => formatter.write_str("bounded queue capacity must be nonzero"),
            Self::CapacityExceeded {
                capacity_bytes,
                queued_bytes,
                requested_bytes,
            } => write!(
                formatter,
                "bounded queue holds {queued_bytes} of {capacity_bytes} bytes; cannot admit {requested_bytes}"
            ),
        }
    }
}

impl std::error::Error for QueueError {}

#[derive(Clone, Debug)]
pub struct BoundedByteQueue<T> {
    items: VecDeque<(T, usize)>,
    capacity_bytes: usize,
    queued_bytes: usize,
    high_water_bytes: usize,
    rejected_items: u64,
    rejected_bytes: u64,
}

impl<T> BoundedByteQueue<T> {
    pub fn new(capacity_bytes: usize) -> Result<Self, QueueError> {
        if capacity_bytes == 0 {
            return Err(QueueError::ZeroCapacity);
        }
        Ok(Self {
            items: VecDeque::new(),
            capacity_bytes,
            queued_bytes: 0,
            high_water_bytes: 0,
            rejected_items: 0,
            rejected_bytes: 0,
        })
    }

    pub fn push(&mut self, item: T, owned_bytes: usize) -> Result<(), QueueError> {
        let next = self.queued_bytes.saturating_add(owned_bytes);
        if owned_bytes > self.capacity_bytes || next > self.capacity_bytes {
            self.rejected_items = self.rejected_items.saturating_add(1);
            self.rejected_bytes = self.rejected_bytes.saturating_add(owned_bytes as u64);
            return Err(QueueError::CapacityExceeded {
                capacity_bytes: self.capacity_bytes,
                queued_bytes: self.queued_bytes,
                requested_bytes: owned_bytes,
            });
        }
        self.items.push_back((item, owned_bytes));
        self.queued_bytes = next;
        if self.queued_bytes > self.high_water_bytes {
            self.high_water_bytes = self.queued_bytes;
        }
        Ok(())
    }

    pub fn pop(&mut self) -> Option<T> {
        let (item, owned_bytes) = self.items.pop_front()?;
        self.queued_bytes = self.queued_bytes.saturating_sub(owned_bytes);
        Some(item)
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn capacity_bytes(&self) -> usize {
        self.capacity_bytes
    }

    pub fn queued_bytes(&self) -> usize {
        self.queued_bytes
    }

    pub fn high_water_bytes(&self) -> usize {
        self.high_water_bytes
    }

    pub fn rejected_items(&self) -> u64 {
        self.rejected_items
    }

    pub fn rejected_bytes(&self) -> u64 {
        self.rejected_bytes
    }

    pub fn invariants_hold(&self) -> bool {
        let observed: usize = self.items.iter().map(|(_, bytes)| *bytes).sum();
        observed == self.queued_bytes
            && self.queued_bytes <= self.capacity_bytes
            && self.high_water_bytes <= self.capacity_bytes
            && self.high_water_bytes >= self.queued_bytes
    }
}
