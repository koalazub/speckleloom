use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use super::checkpoint::{CheckpointError, CheckpointIndex};

pub const CHECKPOINT_SIDECAR_SUFFIX: &str = ".pcapckp";
const MAX_CHECKPOINT_SIDECAR_BYTES: u64 = 64 * 1024 * 1024;
static STAGING_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, thiserror::Error)]
pub enum CheckpointSidecarError {
    #[error(transparent)]
    Checkpoint(#[from] CheckpointError),
    #[error("cannot inspect raw EVT3 checkpoint sidecar {path}: {source}")]
    Inspect {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("raw EVT3 checkpoint sidecar must be a regular file: {path}")]
    NotRegularFile { path: PathBuf },
    #[error("raw EVT3 checkpoint sidecar {path} exceeds {limit} bytes")]
    TooLarge { path: PathBuf, limit: u64 },
    #[error("cannot read raw EVT3 checkpoint sidecar {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("raw EVT3 checkpoint sidecar already exists: {path}")]
    AlreadyExists { path: PathBuf },
    #[error("raw EVT3 checkpoint sidecar path has no file name: {path}")]
    InvalidPath { path: PathBuf },
    #[error("cannot create raw EVT3 checkpoint sidecar staging file {path}: {source}")]
    CreateStaging {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot write raw EVT3 checkpoint sidecar staging file {path}: {source}{cleanup}")]
    WriteStaging {
        path: PathBuf,
        #[source]
        source: std::io::Error,
        cleanup: String,
    },
    #[error("cannot sync raw EVT3 checkpoint sidecar staging file {path}: {source}{cleanup}")]
    SyncStaging {
        path: PathBuf,
        #[source]
        source: std::io::Error,
        cleanup: String,
    },
    #[error("cannot publish raw EVT3 checkpoint sidecar {path}: {source}{cleanup}")]
    Publish {
        path: PathBuf,
        #[source]
        source: std::io::Error,
        cleanup: String,
    },
    #[error("cannot remove raw EVT3 checkpoint sidecar staging file {path}: {source}{cleanup}")]
    RemoveStaging {
        path: PathBuf,
        #[source]
        source: std::io::Error,
        cleanup: String,
    },
    #[error("cannot sync raw EVT3 checkpoint sidecar directory: {source}")]
    DirectorySync {
        #[source]
        source: std::io::Error,
    },
}

pub fn checkpoint_sidecar_path(output: &Path) -> PathBuf {
    let mut path: OsString = output.as_os_str().to_owned();
    path.push(CHECKPOINT_SIDECAR_SUFFIX);
    PathBuf::from(path)
}

pub fn read_checkpoint_sidecar(path: &Path) -> Result<CheckpointIndex, CheckpointSidecarError> {
    let mut file = File::open(path).map_err(|source| CheckpointSidecarError::Inspect {
        path: path.to_path_buf(),
        source,
    })?;
    let metadata = file
        .metadata()
        .map_err(|source| CheckpointSidecarError::Inspect {
            path: path.to_path_buf(),
            source,
        })?;
    if !metadata.is_file() {
        return Err(CheckpointSidecarError::NotRegularFile {
            path: path.to_path_buf(),
        });
    }
    if metadata.len() > MAX_CHECKPOINT_SIDECAR_BYTES {
        return Err(CheckpointSidecarError::TooLarge {
            path: path.to_path_buf(),
            limit: MAX_CHECKPOINT_SIDECAR_BYTES,
        });
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    std::io::Read::by_ref(&mut file)
        .take(MAX_CHECKPOINT_SIDECAR_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|source| CheckpointSidecarError::Read {
            path: path.to_path_buf(),
            source,
        })?;
    if bytes.len() as u64 > MAX_CHECKPOINT_SIDECAR_BYTES {
        return Err(CheckpointSidecarError::TooLarge {
            path: path.to_path_buf(),
            limit: MAX_CHECKPOINT_SIDECAR_BYTES,
        });
    }
    Ok(CheckpointIndex::decode(&bytes)?)
}

pub fn write_checkpoint_sidecar(
    path: &Path,
    index: &CheckpointIndex,
) -> Result<(), CheckpointSidecarError> {
    let bytes = index.encode()?;
    if fs::symlink_metadata(path).is_ok() {
        return Err(CheckpointSidecarError::AlreadyExists {
            path: path.to_path_buf(),
        });
    }
    let staging = staging_path(path)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staging)
        .map_err(|source| CheckpointSidecarError::CreateStaging {
            path: staging.clone(),
            source,
        })?;
    if let Err(source) = file.write_all(&bytes) {
        drop(file);
        return Err(CheckpointSidecarError::WriteStaging {
            path: staging.clone(),
            source,
            cleanup: remove_staging(&staging, None),
        });
    }
    if let Err(source) = file.sync_all() {
        drop(file);
        return Err(CheckpointSidecarError::SyncStaging {
            path: staging.clone(),
            source,
            cleanup: remove_staging(&staging, None),
        });
    }
    drop(file);
    if let Err(source) = fs::hard_link(&staging, path) {
        let cleanup = remove_staging(&staging, None);
        return if source.kind() == std::io::ErrorKind::AlreadyExists {
            Err(CheckpointSidecarError::AlreadyExists {
                path: path.to_path_buf(),
            })
        } else {
            Err(CheckpointSidecarError::Publish {
                path: path.to_path_buf(),
                source,
                cleanup,
            })
        };
    }
    if let Err(source) = fs::remove_file(&staging) {
        let cleanup = remove_staging(&staging, Some(path));
        return Err(CheckpointSidecarError::RemoveStaging {
            path: staging,
            source,
            cleanup,
        });
    }
    if let Err(source) = sync_parent(path) {
        let cleanup = remove_published(path);
        return Err(CheckpointSidecarError::Publish {
            path: path.to_path_buf(),
            source,
            cleanup,
        });
    }
    Ok(())
}

fn staging_path(path: &Path) -> Result<PathBuf, CheckpointSidecarError> {
    let name = path
        .file_name()
        .ok_or_else(|| CheckpointSidecarError::InvalidPath {
            path: path.to_path_buf(),
        })?;
    let mut staging = OsString::from(".");
    staging.push(name);
    staging.push(format!(
        ".{}.{}.staging",
        std::process::id(),
        STAGING_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    Ok(path.with_file_name(staging))
}

fn remove_staging(staging: &Path, published: Option<&Path>) -> String {
    let mut errors = Vec::new();
    match fs::remove_file(staging) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => errors.push(format!(
            "cannot remove staging file {}: {error}",
            staging.display()
        )),
    }
    if let Some(published) = published {
        match fs::remove_file(published) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => errors.push(format!(
                "cannot remove sidecar {}: {error}",
                published.display()
            )),
        }
    }
    if errors.is_empty() {
        String::new()
    } else {
        format!("; cleanup failed: {}", errors.join("; "))
    }
}

fn remove_published(path: &Path) -> String {
    match fs::remove_file(path) {
        Ok(()) => String::new(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => format!("; cannot remove sidecar {}: {error}", path.display()),
    }
}

fn sync_parent(path: &Path) -> Result<(), std::io::Error> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    File::open(parent)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raw_evt3::checkpoint::{CheckpointBinding, Evt3Checkpoint, Evt3State};

    fn index() -> CheckpointIndex {
        let mut index = CheckpointIndex::new(32, 24, 1).unwrap();
        index.set_binding(CheckpointBinding {
            container_bytes: 1_024,
            container_sha256: [0x11; 32],
            session_id: [0x22; 16],
        });
        index
            .push(Evt3Checkpoint {
                next_block_sequence: 1,
                next_block_offset: 512,
                sensor_time_us: 10,
                events_total: 2,
                triggers_total: 1,
                state: Evt3State {
                    t_us: 10,
                    ..Evt3State::default()
                },
                locked: true,
                resynchronising: false,
                time_basis_carried: false,
                follows_discontinuity: false,
            })
            .unwrap();
        index
    }

    #[test]
    fn sidecar_write_publishes_without_staging_residue() {
        let directory = tempfile::tempdir().unwrap();
        let path = checkout_sidecar(&directory);
        write_checkpoint_sidecar(&path, &index()).unwrap();
        assert_eq!(read_checkpoint_sidecar(&path).unwrap(), index());
        let names: Vec<String> = fs::read_dir(directory.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["derived.mcap.pcapckp".to_owned()]);
    }

    #[test]
    fn sidecar_write_refuses_to_overwrite_and_preserves_the_existing_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = checkout_sidecar(&directory);
        fs::write(&path, b"preserve-existing-sidecar").unwrap();
        let error = write_checkpoint_sidecar(&path, &index()).unwrap_err();
        assert!(matches!(
            &error,
            CheckpointSidecarError::AlreadyExists { path: existing } if existing == &path
        ));
        assert_eq!(fs::read(&path).unwrap(), b"preserve-existing-sidecar");
    }

    #[test]
    fn sidecar_read_refuses_corruption_and_non_files() {
        let directory = tempfile::tempdir().unwrap();
        let path = checkout_sidecar(&directory);
        write_checkpoint_sidecar(&path, &index()).unwrap();
        let mut bytes = fs::read(&path).unwrap();
        bytes[28] ^= 0xff;
        fs::write(&path, &bytes).unwrap();
        assert!(matches!(
            read_checkpoint_sidecar(&path).unwrap_err(),
            CheckpointSidecarError::Checkpoint(CheckpointError::InvalidHeaderCrc)
        ));
        let truncated = directory.path().join("truncated.pcapckp");
        fs::write(&truncated, &bytes[..16]).unwrap();
        assert!(matches!(
            read_checkpoint_sidecar(&truncated).unwrap_err(),
            CheckpointSidecarError::Checkpoint(CheckpointError::Truncated)
        ));
        assert!(matches!(
            read_checkpoint_sidecar(directory.path()).unwrap_err(),
            CheckpointSidecarError::NotRegularFile { .. }
        ));
    }

    fn checkout_sidecar(directory: &tempfile::TempDir) -> PathBuf {
        checkpoint_sidecar_path(&directory.path().join("derived.mcap"))
    }
}
