use std::{
    fmt::{self, Display, Formatter},
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

pub const INCOMPLETE_MARKER_CONTENT: &[u8] = b"speckle-native-completion-v1\nstate=incomplete-or-unconfirmed\nreason=successful-file-finalization-sync-and-close-not-acknowledged\n";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompletionMarkerOperation {
    RemoveMarker,
    RemoveRecovery,
    SyncDirectory,
    InspectRecovery,
    ReserveMarker,
    WriteMarker,
    SyncMarker,
    HardLinkMarker,
    RemoveCompletionMarker,
    RestoreMarkers,
}

impl Display for CompletionMarkerOperation {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::RemoveMarker => "remove marker",
            Self::RemoveRecovery => "remove recovery marker",
            Self::SyncDirectory => "sync directory",
            Self::InspectRecovery => "inspect recovery marker",
            Self::ReserveMarker => "reserve marker",
            Self::WriteMarker => "write marker",
            Self::SyncMarker => "sync marker",
            Self::HardLinkMarker => "hard-link marker",
            Self::RemoveCompletionMarker => "remove completion marker",
            Self::RestoreMarkers => "restore markers",
        })
    }
}

#[derive(Debug)]
pub struct MarkerIoError {
    operation: CompletionMarkerOperation,
    path: PathBuf,
    source: io::Error,
}

impl MarkerIoError {
    pub fn new(operation: CompletionMarkerOperation, path: &Path, source: io::Error) -> Self {
        Self {
            operation,
            path: path.to_path_buf(),
            source,
        }
    }

    pub fn operation(&self) -> CompletionMarkerOperation {
        self.operation
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Display for MarkerIoError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "cannot {} {}: {}",
            self.operation,
            self.path.display(),
            self.source
        )
    }
}

impl std::error::Error for MarkerIoError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

#[derive(Debug)]
pub enum CompletionMarkerError {
    RecoveryMarkerExists,
    Io(MarkerIoError),
    Multiple {
        first: MarkerIoError,
        additional: Vec<MarkerIoError>,
    },
    Persist {
        marker: PathBuf,
        source: MarkerIoError,
        cleanup: Option<Box<CompletionMarkerError>>,
    },
    Acknowledge {
        marker: PathBuf,
        recovery: PathBuf,
        source: Box<CompletionMarkerError>,
        restore_error: Option<Box<CompletionMarkerError>>,
        recovery_owned: bool,
    },
}

impl CompletionMarkerError {
    fn io(operation: CompletionMarkerOperation, path: &Path, source: io::Error) -> Self {
        Self::Io(MarkerIoError::new(operation, path, source))
    }
}

impl Display for CompletionMarkerError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::RecoveryMarkerExists => {
                formatter.write_str("an incomplete recording recovery marker already exists")
            }
            Self::Io(error) => error.fmt(formatter),
            Self::Multiple { first, additional } => {
                write!(formatter, "{first}")?;
                for error in additional {
                    write!(formatter, "; {error}")?;
                }
                Ok(())
            }
            Self::Persist {
                marker,
                source,
                cleanup,
            } => {
                write!(
                    formatter,
                    "cannot persist incomplete-recording marker {}: {source}",
                    marker.display()
                )?;
                if let Some(cleanup) = cleanup {
                    write!(formatter, "; cleanup failed: {cleanup}")?;
                }
                Ok(())
            }
            Self::Acknowledge {
                marker,
                recovery,
                source,
                restore_error,
                recovery_owned,
            } => {
                write!(
                    formatter,
                    "cannot acknowledge recording completion {}: {source}",
                    marker.display()
                )?;
                if let Some(restore_error) = restore_error {
                    write!(formatter, "; marker restore failed: {restore_error}")?;
                }
                if *recovery_owned {
                    write!(
                        formatter,
                        "; retained recovery marker {}",
                        recovery.display()
                    )?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for CompletionMarkerError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::RecoveryMarkerExists => None,
            Self::Io(error) => Some(error),
            Self::Multiple { first, .. } => Some(first),
            Self::Persist { source, .. } => Some(source),
            Self::Acknowledge { source, .. } => Some(source.as_ref()),
        }
    }
}

pub fn marker_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".incomplete");
    PathBuf::from(name)
}

fn recovery_path(marker: &Path) -> PathBuf {
    let mut name = marker.as_os_str().to_owned();
    name.push(".recovery");
    PathBuf::from(name)
}

pub fn recovery_marker_path(path: &Path) -> PathBuf {
    recovery_path(&marker_path(path))
}

fn sync_directory(path: &Path) -> io::Result<()> {
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    File::open(parent)?.sync_all()
}

fn same_file(first: &Path, second: &Path) -> io::Result<bool> {
    let first = fs::symlink_metadata(first)?;
    let second = fs::symlink_metadata(second)?;
    Ok(first.is_file()
        && second.is_file()
        && first.dev() == second.dev()
        && first.ino() == second.ino())
}

pub fn abort_failed_start(path: &Path) -> Result<(), CompletionMarkerError> {
    let marker = marker_path(path);
    let recovery = recovery_path(&marker);
    let mut failures = Vec::new();
    for (candidate, operation) in [
        (&marker, CompletionMarkerOperation::RemoveMarker),
        (&recovery, CompletionMarkerOperation::RemoveRecovery),
    ] {
        match fs::remove_file(candidate) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => failures.push(MarkerIoError::new(operation, candidate, error)),
        }
    }
    if let Err(error) = sync_directory(path) {
        failures.push(MarkerIoError::new(
            CompletionMarkerOperation::SyncDirectory,
            path,
            error,
        ));
    }
    let mut failures = failures.into_iter();
    let Some(first) = failures.next() else {
        return Ok(());
    };
    let additional: Vec<MarkerIoError> = failures.collect();
    if additional.is_empty() {
        Err(CompletionMarkerError::Io(first))
    } else {
        Err(CompletionMarkerError::Multiple { first, additional })
    }
}

pub fn begin_after_exclusive_create(path: &Path) -> Result<(), CompletionMarkerError> {
    let marker = marker_path(path);
    let recovery = recovery_path(&marker);
    match fs::symlink_metadata(&recovery) {
        Ok(_) => return Err(CompletionMarkerError::RecoveryMarkerExists),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(CompletionMarkerError::io(
                CompletionMarkerOperation::InspectRecovery,
                &recovery,
                error,
            ));
        }
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&marker)
        .map_err(|error| {
            CompletionMarkerError::io(CompletionMarkerOperation::ReserveMarker, &marker, error)
        })?;
    let persist = file
        .write_all(INCOMPLETE_MARKER_CONTENT)
        .map_err(|error| MarkerIoError::new(CompletionMarkerOperation::WriteMarker, &marker, error))
        .and_then(|()| {
            file.sync_all().map_err(|error| {
                MarkerIoError::new(CompletionMarkerOperation::SyncMarker, &marker, error)
            })
        })
        .and_then(|()| {
            sync_directory(path).map_err(|error| {
                MarkerIoError::new(CompletionMarkerOperation::SyncDirectory, path, error)
            })
        });
    if let Err(source) = persist {
        drop(file);
        let cleanup = match abort_failed_start(path) {
            Ok(()) => None,
            Err(cleanup) => Some(Box::new(cleanup)),
        };
        return Err(CompletionMarkerError::Persist {
            marker,
            source,
            cleanup,
        });
    }
    Ok(())
}

fn restore_incomplete_markers(marker: &Path, recovery: &Path) -> io::Result<()> {
    let recovery_missing = match fs::symlink_metadata(recovery) {
        Ok(_) => false,
        Err(error) if error.kind() == io::ErrorKind::NotFound => true,
        Err(error) => return Err(error),
    };
    if recovery_missing {
        let marker_exists = match fs::symlink_metadata(marker) {
            Ok(_) => true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(error),
        };
        if marker_exists {
            fs::hard_link(marker, recovery)?;
        } else {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(recovery)?;
            file.write_all(INCOMPLETE_MARKER_CONTENT)?;
            file.sync_all()?;
        }
    }
    match fs::hard_link(recovery, marker) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            if !same_file(marker, recovery)? {
                return Err(io::Error::other("recording recovery marker collision"));
            }
        }
        Err(error) => return Err(error),
    }
    Ok(())
}

pub fn finish_after_file_and_directory_sync(path: &Path) -> Result<(), CompletionMarkerError> {
    finish_with_sync(path, sync_directory)
}

fn finish_with_sync(
    path: &Path,
    mut sync: impl FnMut(&Path) -> io::Result<()>,
) -> Result<(), CompletionMarkerError> {
    let marker = marker_path(path);
    let recovery = recovery_path(&marker);
    let mut recovery_owned = false;
    let result = (|| -> Result<(), CompletionMarkerError> {
        match fs::hard_link(&marker, &recovery) {
            Ok(()) => recovery_owned = true,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                match same_file(&marker, &recovery) {
                    Ok(true) => recovery_owned = true,
                    Ok(false) => {
                        return Err(CompletionMarkerError::io(
                            CompletionMarkerOperation::HardLinkMarker,
                            &marker,
                            io::Error::other("recording recovery marker collision"),
                        ));
                    }
                    Err(error) => {
                        return Err(CompletionMarkerError::io(
                            CompletionMarkerOperation::InspectRecovery,
                            &recovery,
                            error,
                        ));
                    }
                }
            }
            Err(error) => {
                return Err(CompletionMarkerError::io(
                    CompletionMarkerOperation::HardLinkMarker,
                    &marker,
                    error,
                ));
            }
        }
        sync(path).map_err(|error| {
            CompletionMarkerError::io(CompletionMarkerOperation::SyncDirectory, path, error)
        })?;
        fs::remove_file(&marker).map_err(|error| {
            CompletionMarkerError::io(
                CompletionMarkerOperation::RemoveCompletionMarker,
                &marker,
                error,
            )
        })?;
        sync(path).map_err(|error| {
            CompletionMarkerError::io(CompletionMarkerOperation::SyncDirectory, path, error)
        })?;
        fs::remove_file(&recovery).map_err(|error| {
            CompletionMarkerError::io(CompletionMarkerOperation::RemoveRecovery, &recovery, error)
        })?;
        sync(path).map_err(|error| {
            CompletionMarkerError::io(CompletionMarkerOperation::SyncDirectory, path, error)
        })?;
        Ok(())
    })();
    if let Err(source) = result {
        let mut restore_error = None;
        if recovery_owned {
            match restore_incomplete_markers(&marker, &recovery) {
                Ok(()) => {
                    if let Err(error) = sync_directory(path) {
                        restore_error = Some(Box::new(CompletionMarkerError::io(
                            CompletionMarkerOperation::SyncDirectory,
                            path,
                            error,
                        )));
                    }
                }
                Err(error) => {
                    restore_error = Some(Box::new(CompletionMarkerError::io(
                        CompletionMarkerOperation::RestoreMarkers,
                        &marker,
                        error,
                    )));
                }
            }
        }
        return Err(CompletionMarkerError::Acknowledge {
            marker,
            recovery,
            source: Box::new(source),
            restore_error,
            recovery_owned,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_removal_sync_failures_remain_incomplete_and_can_retry()
    -> Result<(), Box<dyn std::error::Error>> {
        for fail_at in [1, 2, 3] {
            let directory = tempfile::tempdir()?;
            let path = directory.path().join("synthetic.mcap");
            fs::write(&path, b"synthetic already-synced primary fixture")?;
            begin_after_exclusive_create(&path)?;
            let mut calls = 0;
            let error = match finish_with_sync(&path, |path| {
                calls += 1;
                if calls == fail_at {
                    Err(io::Error::other("injected directory sync failure"))
                } else {
                    sync_directory(path)
                }
            }) {
                Ok(()) => {
                    return Err(io::Error::other("expected sync failure").into());
                }
                Err(error) => error,
            };
            assert!(
                error
                    .to_string()
                    .contains("injected directory sync failure")
            );
            assert!(marker_path(&path).exists());
            assert!(recovery_path(&marker_path(&path)).exists());
            finish_after_file_and_directory_sync(&path)?;
            assert!(!marker_path(&path).exists());
            assert!(!recovery_path(&marker_path(&path)).exists());
            assert_eq!(
                fs::read(&path)?,
                b"synthetic already-synced primary fixture"
            );
        }
        Ok(())
    }

    #[test]
    fn marker_restore_collision_preserves_owned_recovery_and_other_path()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("synthetic.mcap");
        fs::write(&path, b"synthetic")?;
        begin_after_exclusive_create(&path)?;
        let marker = marker_path(&path);
        let mut calls = 0;
        let error = match finish_with_sync(&path, |path| {
            calls += 1;
            if calls == 2 {
                std::os::unix::fs::symlink("absent", &marker)?;
                Err(io::Error::other("injected final sync failure"))
            } else {
                sync_directory(path)
            }
        }) {
            Ok(()) => return Err(io::Error::other("expected final sync failure").into()),
            Err(error) => error,
        };
        assert!(error.to_string().contains("retained recovery marker"));
        assert!(fs::symlink_metadata(&marker)?.file_type().is_symlink());
        assert!(recovery_path(&marker).exists());
        assert!(begin_after_exclusive_create(&path).is_err());
        assert_eq!(fs::read(&path)?, b"synthetic");
        Ok(())
    }

    #[test]
    fn begin_rejects_existing_recovery_marker_with_typed_failure()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("synthetic.mcap");
        fs::write(&path, b"synthetic")?;
        begin_after_exclusive_create(&path)?;
        let marker = marker_path(&path);
        fs::hard_link(&marker, recovery_path(&marker))?;
        let error = match begin_after_exclusive_create(&path) {
            Ok(()) => return Err(io::Error::other("expected recovery marker rejection").into()),
            Err(error) => error,
        };
        assert!(matches!(error, CompletionMarkerError::RecoveryMarkerExists));
        Ok(())
    }
}
