use std::{
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

use native_stream_types::{PiezoBatch, PiezoCodecError, decode_piezo_batch, encode_piezo_batch};

pub const PIEZO_SPOOL_SUFFIX: &str = ".piezo.partial";
pub const MAX_PIEZO_SPOOL_RECORD_BYTES: usize = 1024 * 1024;

#[derive(Debug)]
pub enum PiezoSpoolError {
    Io {
        operation: &'static str,
        source: io::Error,
    },
    DestinationExists {
        path: PathBuf,
    },
    Encode {
        source: PiezoCodecError,
    },
    InvalidRecordSize {
        bytes: usize,
        limit: usize,
    },
    RecordLengthOverflow {
        bytes: usize,
        limit: usize,
        source: std::num::TryFromIntError,
    },
    Closed,
    TruncatedHeader {
        offset: usize,
    },
    TruncatedPayload {
        offset: usize,
        declared: u32,
        remaining: usize,
    },
    InvalidRecordLength {
        offset: usize,
        length: u32,
    },
    InvalidPayload {
        offset: usize,
        source: PiezoCodecError,
    },
}

impl fmt::Display for PiezoSpoolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { operation, source } => write!(formatter, "cannot {operation}: {source}"),
            Self::DestinationExists { path } => write!(
                formatter,
                "piezo spool already exists and will not be overwritten: {}",
                path.display()
            ),
            Self::Encode { source } => {
                write!(formatter, "cannot encode piezo spool batch: {source}")
            }
            Self::InvalidRecordSize { bytes, limit } => write!(
                formatter,
                "piezo spool record of {bytes} bytes exceeds the {limit}-byte limit"
            ),
            Self::RecordLengthOverflow {
                bytes,
                limit,
                source,
            } => write!(
                formatter,
                "piezo spool record of {bytes} bytes with limit {limit} cannot be encoded: {source}"
            ),
            Self::Closed => formatter.write_str("piezo spool writer is closed"),
            Self::TruncatedHeader { offset } => {
                write!(
                    formatter,
                    "piezo spool record header at byte {offset} is truncated"
                )
            }
            Self::TruncatedPayload {
                offset,
                declared,
                remaining,
            } => write!(
                formatter,
                "piezo spool payload at byte {offset} declares {declared} bytes but only {remaining} remain"
            ),
            Self::InvalidRecordLength { offset, length } => write!(
                formatter,
                "piezo spool record header at byte {offset} has invalid length {length}"
            ),
            Self::InvalidPayload { offset, source } => write!(
                formatter,
                "piezo spool payload at byte {offset} is invalid: {source}"
            ),
        }
    }
}

impl std::error::Error for PiezoSpoolError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Encode { source } => Some(source),
            Self::InvalidPayload { source, .. } => Some(source),
            Self::RecordLengthOverflow { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<PiezoCodecError> for PiezoSpoolError {
    fn from(source: PiezoCodecError) -> Self {
        Self::Encode { source }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PiezoSpoolReceipt {
    pub path: PathBuf,
    pub records: u64,
    pub payload_bytes: u64,
    pub file_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PiezoSpoolSummary {
    pub path: PathBuf,
    pub records: u64,
    pub payload_bytes: u64,
    pub file_bytes: u64,
}

pub fn spool_path(recording_path: &Path) -> PathBuf {
    let mut path = recording_path.as_os_str().to_os_string();
    path.push(PIEZO_SPOOL_SUFFIX);
    PathBuf::from(path)
}

fn parent_directory(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn sync_directory(path: &Path) -> Result<(), PiezoSpoolError> {
    File::open(parent_directory(path))
        .and_then(|directory| directory.sync_all())
        .map_err(|source| PiezoSpoolError::Io {
            operation: "sync piezo spool directory",
            source,
        })
}

pub fn encode_spool_record(batch: &PiezoBatch) -> Result<Vec<u8>, PiezoSpoolError> {
    if batch.samples.is_empty() {
        return Ok(Vec::new());
    }
    let total = 28usize.saturating_add(batch.samples.len().saturating_mul(12));
    if total > MAX_PIEZO_SPOOL_RECORD_BYTES {
        return Err(PiezoSpoolError::InvalidRecordSize {
            bytes: total,
            limit: MAX_PIEZO_SPOOL_RECORD_BYTES,
        });
    }
    let payload = encode_piezo_batch(batch)?;
    if payload.len() > MAX_PIEZO_SPOOL_RECORD_BYTES {
        return Err(PiezoSpoolError::InvalidRecordSize {
            bytes: payload.len(),
            limit: MAX_PIEZO_SPOOL_RECORD_BYTES,
        });
    }
    let length = u32::try_from(payload.len()).map_err(|source| {
        PiezoSpoolError::RecordLengthOverflow {
            bytes: payload.len(),
            limit: MAX_PIEZO_SPOOL_RECORD_BYTES,
            source,
        }
    })?;
    let mut record = Vec::with_capacity(4 + payload.len());
    record.extend_from_slice(&length.to_le_bytes());
    record.extend_from_slice(&payload);
    Ok(record)
}

pub struct PiezoSpoolWriter {
    path: PathBuf,
    file: Option<File>,
    records: u64,
    payload_bytes: u64,
    file_bytes: u64,
}

impl PiezoSpoolWriter {
    pub fn create_new(recording_path: &Path) -> Result<Self, PiezoSpoolError> {
        let path = spool_path(recording_path);
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|source| {
                if source.kind() == io::ErrorKind::AlreadyExists {
                    PiezoSpoolError::DestinationExists { path: path.clone() }
                } else {
                    PiezoSpoolError::Io {
                        operation: "create piezo spool",
                        source,
                    }
                }
            })?;
        Ok(Self {
            path,
            file: Some(file),
            records: 0,
            payload_bytes: 0,
            file_bytes: 0,
        })
    }

    pub fn open(recording_path: &Path) -> Result<Self, PiezoSpoolError> {
        let path = spool_path(recording_path);
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|source| PiezoSpoolError::Io {
                operation: "open piezo spool",
                source,
            })?;
        let file_bytes = file
            .metadata()
            .map_err(|source| PiezoSpoolError::Io {
                operation: "inspect piezo spool",
                source,
            })?
            .len();
        Ok(Self {
            path,
            file: Some(file),
            records: 0,
            payload_bytes: 0,
            file_bytes,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn append(&mut self, batch: &PiezoBatch) -> Result<(), PiezoSpoolError> {
        let record = encode_spool_record(batch)?;
        if record.is_empty() {
            return Ok(());
        }
        let file = self.file.as_mut().ok_or(PiezoSpoolError::Closed)?;
        file.write_all(&record)
            .map_err(|source| PiezoSpoolError::Io {
                operation: "write piezo spool",
                source,
            })?;
        self.records = self.records.saturating_add(1);
        self.payload_bytes = self.payload_bytes.saturating_add((record.len() - 4) as u64);
        self.file_bytes = self.file_bytes.saturating_add(record.len() as u64);
        Ok(())
    }

    pub fn finish(mut self) -> Result<PiezoSpoolReceipt, PiezoSpoolError> {
        let file = self.file.take().ok_or(PiezoSpoolError::Closed)?;
        file.sync_all().map_err(|source| PiezoSpoolError::Io {
            operation: "sync piezo spool",
            source,
        })?;
        drop(file);
        sync_directory(&self.path)?;
        Ok(PiezoSpoolReceipt {
            path: self.path.clone(),
            records: self.records,
            payload_bytes: self.payload_bytes,
            file_bytes: self.file_bytes,
        })
    }

    pub fn preserve(mut self) -> Result<(), PiezoSpoolError> {
        let Some(file) = self.file.take() else {
            return Ok(());
        };
        file.sync_all().map_err(|source| PiezoSpoolError::Io {
            operation: "sync preserved piezo spool",
            source,
        })?;
        drop(file);
        sync_directory(&self.path)
    }

    pub fn discard(mut self) -> Result<(), PiezoSpoolError> {
        let Some(file) = self.file.take() else {
            return Ok(());
        };
        drop(file);
        match fs::remove_file(&self.path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(PiezoSpoolError::Io {
                    operation: "remove piezo spool",
                    source,
                });
            }
        }
        sync_directory(&self.path)
    }
}

pub fn read_spool(path: &Path) -> Result<PiezoSpoolSummary, PiezoSpoolError> {
    let bytes = fs::read(path).map_err(|source| PiezoSpoolError::Io {
        operation: "read piezo spool",
        source,
    })?;
    let mut offset = 0usize;
    let mut records = 0u64;
    let mut payload_bytes = 0u64;
    while offset < bytes.len() {
        if bytes.len().saturating_sub(offset) < 4 {
            return Err(PiezoSpoolError::TruncatedHeader { offset });
        }
        let Some(header) = bytes.get(offset..offset.saturating_add(4)) else {
            return Err(PiezoSpoolError::TruncatedHeader { offset });
        };
        let Ok(length_bytes) = <[u8; 4]>::try_from(header) else {
            return Err(PiezoSpoolError::TruncatedHeader { offset });
        };
        let length = u32::from_le_bytes(length_bytes);
        let length_usize = length as usize;
        if length_usize == 0 || length_usize > MAX_PIEZO_SPOOL_RECORD_BYTES {
            return Err(PiezoSpoolError::InvalidRecordLength { offset, length });
        }
        let payload_start = offset.saturating_add(4);
        let remaining = bytes.len().saturating_sub(payload_start);
        if remaining < length_usize {
            return Err(PiezoSpoolError::TruncatedPayload {
                offset: payload_start,
                declared: length,
                remaining,
            });
        }
        let payload_end = payload_start.saturating_add(length_usize);
        let Some(payload) = bytes.get(payload_start..payload_end) else {
            return Err(PiezoSpoolError::TruncatedPayload {
                offset: payload_start,
                declared: length,
                remaining,
            });
        };
        decode_piezo_batch(payload).map_err(|source| PiezoSpoolError::InvalidPayload {
            offset: payload_start,
            source,
        })?;
        records = records.saturating_add(1);
        payload_bytes = payload_bytes.saturating_add(length_usize as u64);
        offset = payload_end;
    }
    Ok(PiezoSpoolSummary {
        path: path.to_path_buf(),
        records,
        payload_bytes,
        file_bytes: bytes.len() as u64,
    })
}
