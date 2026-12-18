use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

static NEXT_OUTPUT_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, thiserror::Error)]
pub enum RrdOutputError {
    #[error("Rerun output already exists; refusing to overwrite {destination}")]
    DestinationExists { destination: PathBuf },
    #[error("cannot inspect Rerun output: {source}")]
    InspectDestination {
        #[source]
        source: std::io::Error,
    },
    #[error("cannot allocate Rerun output: {source}")]
    Clock {
        #[source]
        source: std::time::SystemTimeError,
    },
    #[error("cannot reserve private Rerun staging directory: {source}")]
    CreateStaging {
        #[source]
        source: std::io::Error,
    },
    #[error("cannot inspect Rerun output: {source}")]
    InspectOutput {
        #[source]
        source: std::io::Error,
    },
    #[error("Rerun output exceeded the {limit_bytes}-byte analysis budget ({bytes} bytes)")]
    BudgetExceeded { limit_bytes: u64, bytes: u64 },
    #[error("cannot create Rerun recovery record: {source}")]
    CreateRecovery {
        #[source]
        source: std::io::Error,
    },
    #[error("cannot sync Rerun recovery record: {source}")]
    SyncRecovery {
        #[source]
        source: std::io::Error,
    },
    #[error("cannot reserve Rerun incomplete marker: {source}")]
    ReserveMarker {
        #[source]
        source: std::io::Error,
    },
    #[error("cannot inspect Rerun incomplete marker: {source}")]
    InspectMarker {
        #[source]
        source: std::io::Error,
    },
    #[error("Rerun incomplete marker was replaced; refusing to remove it")]
    MarkerReplaced,
    #[error("cannot inspect incomplete Rerun publication: {source}")]
    InspectPublication {
        #[source]
        source: std::io::Error,
    },
    #[error("Rerun publication changed; refusing to overwrite or remove any destination")]
    PublicationChanged,
    #[error("cannot sync finalized Rerun output: {source}")]
    SyncFinalized {
        #[source]
        source: std::io::Error,
    },
    #[error("cannot sync Rerun incomplete marker: {source}")]
    SyncMarker {
        #[source]
        source: std::io::Error,
    },
    #[error("cannot publish Rerun output without overwriting an existing path: {source}")]
    Publish {
        #[source]
        source: std::io::Error,
    },
    #[error("cannot sync finalized Rerun directory: {source}")]
    SyncDirectory {
        #[source]
        source: std::io::Error,
    },
    #[error("cannot remove Rerun incomplete marker: {source}")]
    RemoveMarker {
        #[source]
        source: std::io::Error,
    },
    #[error("cannot sync Rerun marker removal: {source}; {restore}")]
    SyncMarkerRemoval {
        #[source]
        source: std::io::Error,
        restore: String,
    },
    #[error(
        "{source}; incomplete Rerun publication at {destination}; recovery record {recovery}; retained recording {retained}; retry commit on this reservation or recover the retained recording to a new destination"
    )]
    PublicationIncomplete {
        #[source]
        source: Box<RrdOutputError>,
        destination: PathBuf,
        recovery: PathBuf,
        retained: PathBuf,
    },
}

#[derive(Clone, Copy)]
enum Publication {
    Staged,
    Linked { bytes: u64 },
    Committed { bytes: u64 },
}

pub struct RrdOutput {
    destination: PathBuf,
    staging: PathBuf,
    path: PathBuf,
    marker: PathBuf,
    recovery: PathBuf,
    marker_owned: bool,
    publication: Publication,
    limit_bytes: u64,
}

impl RrdOutput {
    pub fn create(destination: &Path, limit_bytes: u64) -> Result<Self, RrdOutputError> {
        match fs::symlink_metadata(destination) {
            Ok(_) => {
                return Err(RrdOutputError::DestinationExists {
                    destination: destination.to_path_buf(),
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => return Err(RrdOutputError::InspectDestination { source }),
        }
        let parent = destination
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|source| RrdOutputError::Clock { source })?
            .as_nanos();
        let id = NEXT_OUTPUT_ID.fetch_add(1, Ordering::Relaxed);
        let staging = parent.join(format!(
            ".prophesee-rrd-{}-{timestamp}-{id}",
            std::process::id()
        ));
        DirBuilder::new()
            .mode(0o700)
            .create(&staging)
            .map_err(|source| RrdOutputError::CreateStaging { source })?;
        let path = staging.join("recording.rrd");
        let recovery = staging.join("publication.INCOMPLETE.txt");
        let mut marker = destination.as_os_str().to_os_string();
        marker.push(".INCOMPLETE.txt");
        Ok(Self {
            destination: destination.to_path_buf(),
            staging,
            path,
            marker: marker.into(),
            recovery,
            marker_owned: false,
            publication: Publication::Staged,
            limit_bytes,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn destination(&self) -> &Path {
        &self.destination
    }

    pub fn check_budget(&self) -> Result<u64, RrdOutputError> {
        let bytes = fs::metadata(&self.path)
            .map_err(|source| RrdOutputError::InspectOutput { source })?
            .len();
        if bytes > self.limit_bytes {
            return Err(RrdOutputError::BudgetExceeded {
                limit_bytes: self.limit_bytes,
                bytes,
            });
        }
        Ok(bytes)
    }

    fn same_file(first: &Path, second: &Path) -> std::io::Result<bool> {
        let first = fs::symlink_metadata(first)?;
        let second = fs::symlink_metadata(second)?;
        Ok(first.is_file()
            && second.is_file()
            && first.dev() == second.dev()
            && first.ino() == second.ino())
    }

    fn prepare_marker(&mut self) -> Result<(), RrdOutputError> {
        {
            let mut file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&self.recovery)
                .map_err(|source| RrdOutputError::CreateRecovery { source })?;
            writeln!(
                file,
                "Rerun publication is incomplete.\nDestination: {}\nRetained recording: {}\nDo not treat the destination as committed while this marker exists.",
                self.destination.display(),
                self.path.display()
            )
            .and_then(|()| file.sync_all())
            .and_then(|()| File::open(&self.staging)?.sync_all())
            .map_err(|source| RrdOutputError::SyncRecovery { source })?;
        }
        if self.marker_owned {
            return self.require_owned_marker();
        }
        fs::hard_link(&self.recovery, &self.marker)
            .map_err(|source| RrdOutputError::ReserveMarker { source })?;
        self.marker_owned = true;
        Ok(())
    }

    fn require_owned_marker(&self) -> Result<(), RrdOutputError> {
        if Self::same_file(&self.recovery, &self.marker)
            .map_err(|source| RrdOutputError::InspectMarker { source })?
        {
            Ok(())
        } else {
            Err(RrdOutputError::MarkerReplaced)
        }
    }

    fn require_owned_publication(&self, bytes: u64) -> Result<(), RrdOutputError> {
        if Self::same_file(&self.path, &self.destination)
            .map_err(|source| RrdOutputError::InspectPublication { source })?
            && self.check_budget()? == bytes
        {
            Ok(())
        } else {
            Err(RrdOutputError::PublicationChanged)
        }
    }

    pub fn commit(&mut self) -> Result<u64, RrdOutputError> {
        self.commit_with_sync(|parent| File::open(parent)?.sync_all())
    }

    fn commit_with_sync(
        &mut self,
        mut sync_directory: impl FnMut(&Path) -> std::io::Result<()>,
    ) -> Result<u64, RrdOutputError> {
        if let Publication::Committed { bytes } = self.publication {
            self.require_owned_publication(bytes)?;
            return Ok(bytes);
        }
        let result = (|| {
            let bytes = self.check_budget()?;
            File::open(&self.path)
                .and_then(|file| file.sync_all())
                .map_err(|source| RrdOutputError::SyncFinalized { source })?;
            self.prepare_marker()?;
            let parent = self
                .staging
                .parent()
                .ok_or_else(|| RrdOutputError::InspectOutput {
                    source: io::Error::new(
                        io::ErrorKind::NotFound,
                        "Rerun staging directory has no parent",
                    ),
                })?;
            match self.publication {
                Publication::Staged => {
                    sync_directory(parent)
                        .map_err(|source| RrdOutputError::SyncMarker { source })?;
                    fs::hard_link(&self.path, &self.destination)
                        .map_err(|source| RrdOutputError::Publish { source })?;
                    self.publication = Publication::Linked { bytes };
                }
                Publication::Linked { bytes } => self.require_owned_publication(bytes)?,
                Publication::Committed { .. } => return Err(RrdOutputError::PublicationChanged),
            }
            sync_directory(parent).map_err(|source| RrdOutputError::SyncDirectory { source })?;
            self.require_owned_marker()?;
            fs::remove_file(&self.marker)
                .map_err(|source| RrdOutputError::RemoveMarker { source })?;
            self.marker_owned = false;
            if let Err(source) = sync_directory(parent) {
                let restored = fs::hard_link(&self.recovery, &self.marker);
                self.marker_owned = restored.is_ok();
                let restore = match restored {
                    Ok(()) => match File::open(parent).and_then(|directory| directory.sync_all()) {
                        Ok(()) => "incomplete marker restored".to_string(),
                        Err(error) => {
                            format!("incomplete marker restored but sync failed: {error}")
                        }
                    },
                    Err(error) => format!("cannot restore incomplete marker: {error}"),
                };
                return Err(RrdOutputError::SyncMarkerRemoval { source, restore });
            }
            self.publication = Publication::Committed { bytes };
            Ok(bytes)
        })();
        result.map_err(|error| {
            if matches!(self.publication, Publication::Linked { .. }) {
                RrdOutputError::PublicationIncomplete {
                    source: Box::new(error),
                    destination: self.destination.clone(),
                    recovery: self.recovery.clone(),
                    retained: self.path.clone(),
                }
            } else {
                error
            }
        })
    }
}

impl Drop for RrdOutput {
    fn drop(&mut self) {
        if matches!(self.publication, Publication::Linked { .. }) {
            return;
        }
        if self.marker_owned {
            match self.require_owned_marker() {
                Ok(()) => report_cleanup_error(
                    "remove incomplete marker",
                    fs::remove_file(&self.marker),
                ),
                Err(error) => eprintln!(
                    "prophesee-events: cannot verify incomplete marker {} before cleanup: {error}",
                    self.marker.display()
                ),
            }
        }
        report_cleanup_error("remove recovery record", fs::remove_file(&self.recovery));
        report_cleanup_error("remove staged Rerun output", fs::remove_file(&self.path));
        report_cleanup_error("remove staging directory", fs::remove_dir(&self.staging));
        if let Some(parent) = self.staging.parent() {
            report_cleanup_error(
                "sync staging directory",
                File::open(parent).and_then(|directory| directory.sync_all()),
            );
        }
    }
}

fn report_cleanup_error(action: &str, result: io::Result<()>) {
    if let Err(error) = result
        && error.kind() != io::ErrorKind::NotFound
    {
        eprintln!("prophesee-events: cannot {action}: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_is_invisible_until_synced_publication_and_cleanup_preserves_it() {
        let scratch = tempfile::tempdir().unwrap();
        let destination = scratch.path().join("final.rrd");
        let staging;
        {
            let mut output = RrdOutput::create(&destination, 1024).unwrap();
            staging = output.staging.clone();
            fs::write(output.path(), b"finalized").unwrap();
            assert!(!destination.exists());
            assert_eq!(output.commit().unwrap(), 9);
            assert!(!output.marker.exists());
            assert_eq!(output.commit().unwrap(), 9);
        }
        assert!(!staging.exists());
        assert_eq!(fs::read(destination).unwrap(), b"finalized");
    }

    #[test]
    fn publication_collision_and_dangling_symlinks_never_overwrite_targets() {
        let scratch = tempfile::tempdir().unwrap();
        let destination = scratch.path().join("final.rrd");
        let mut output = RrdOutput::create(&destination, 1024).unwrap();
        fs::write(output.path(), b"new").unwrap();
        fs::write(&destination, b"keep").unwrap();
        let error = output.commit().unwrap_err();
        let RrdOutputError::Publish { source } = &error else {
            panic!("expected output collision, got {error}");
        };
        assert_eq!(source.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&destination).unwrap(), b"keep");
        assert_eq!(fs::read(output.path()).unwrap(), b"new");
        drop(output);
        assert_eq!(fs::read(&destination).unwrap(), b"keep");
        let missing = scratch.path().join("missing");
        let link = scratch.path().join("dangling.rrd");
        std::os::unix::fs::symlink(&missing, &link).unwrap();
        assert!(matches!(
            RrdOutput::create(&link, 1024),
            Err(RrdOutputError::DestinationExists { .. })
        ));
        assert!(!missing.exists());
        assert_eq!(fs::read_link(link).unwrap(), missing);
    }

    #[test]
    fn failed_output_budget_removes_only_private_staging() {
        let scratch = tempfile::tempdir().unwrap();
        let destination = scratch.path().join("final.rrd");
        let staging;
        {
            let mut output = RrdOutput::create(&destination, 2).unwrap();
            staging = output.staging.clone();
            fs::write(output.path(), b"too large").unwrap();
            assert!(matches!(
                output.commit(),
                Err(RrdOutputError::BudgetExceeded {
                    limit_bytes: 2,
                    bytes: 9
                })
            ));
        }
        assert!(!destination.exists());
        assert!(!staging.exists());
    }

    fn fail_sync_at(call: usize) -> impl FnMut(&Path) -> std::io::Result<()> {
        let mut calls = 0;
        move |parent| {
            calls += 1;
            if calls == call {
                Err(std::io::Error::other("injected directory sync failure"))
            } else {
                File::open(parent)?.sync_all()
            }
        }
    }

    #[test]
    fn post_link_sync_failure_retains_explicit_incomplete_state_and_retries() {
        let scratch = tempfile::tempdir().unwrap();
        let source = scratch.path().join("source.mcap");
        fs::write(&source, b"unaltered primary recording").unwrap();
        let destination = scratch.path().join("final.rrd");
        let mut output = RrdOutput::create(&destination, 1024).unwrap();
        fs::write(output.path(), b"derived data").unwrap();
        let error = output.commit_with_sync(fail_sync_at(2)).unwrap_err();
        let RrdOutputError::PublicationIncomplete { source: cause, .. } = &error else {
            panic!("expected incomplete publication, got {error}");
        };
        assert!(matches!(
            cause.as_ref(),
            RrdOutputError::SyncDirectory { source }
                if source.to_string().contains("injected directory sync failure")
        ));
        assert!(output.marker.exists() && output.recovery.exists());
        assert_eq!(fs::read(&destination).unwrap(), b"derived data");
        assert!(RrdOutput::create(&destination, 1024).is_err());
        assert_eq!(output.commit().unwrap(), 12);
        assert!(!output.marker.exists());
        assert_eq!(fs::read(source).unwrap(), b"unaltered primary recording");
    }

    #[test]
    fn incomplete_publication_survives_drop_with_recoverable_source() {
        let scratch = tempfile::tempdir().unwrap();
        let destination = scratch.path().join("final.rrd");
        let mut output = RrdOutput::create(&destination, 1024).unwrap();
        fs::write(output.path(), b"derived data").unwrap();
        let staged = output.path.clone();
        let marker = output.marker.clone();
        let recovery = output.recovery.clone();
        output.commit_with_sync(fail_sync_at(2)).unwrap_err();
        drop(output);
        assert_eq!(fs::read(&staged).unwrap(), b"derived data");
        assert!(fs::read_to_string(&marker).unwrap().contains("incomplete"));
        assert!(recovery.exists());
        let recovered = scratch.path().join("recovered.rrd");
        let mut retry = RrdOutput::create(&recovered, 1024).unwrap();
        fs::copy(&staged, retry.path()).unwrap();
        retry.commit().unwrap();
        assert_eq!(fs::read(recovered).unwrap(), b"derived data");
        assert_eq!(fs::read(staged).unwrap(), b"derived data");
        assert_eq!(fs::read(destination).unwrap(), b"derived data");
    }

    #[test]
    fn marker_removal_sync_failure_restores_marker_and_allows_retry() {
        let scratch = tempfile::tempdir().unwrap();
        let destination = scratch.path().join("final.rrd");
        let mut output = RrdOutput::create(&destination, 1024).unwrap();
        fs::write(output.path(), b"derived data").unwrap();
        let error = output.commit_with_sync(fail_sync_at(3)).unwrap_err();
        let RrdOutputError::PublicationIncomplete { source, .. } = &error else {
            panic!("expected incomplete publication, got {error}");
        };
        assert!(matches!(
            source.as_ref(),
            RrdOutputError::SyncMarkerRemoval { .. }
        ));
        assert!(output.marker.exists() && output.recovery.exists());
        assert_eq!(output.commit().unwrap(), 12);
        assert!(!output.marker.exists());
        assert_eq!(fs::read(destination).unwrap(), b"derived data");
    }

    #[test]
    fn failed_marker_restore_never_overwrites_a_new_marker_and_retains_recovery() {
        let scratch = tempfile::tempdir().unwrap();
        let destination = scratch.path().join("final.rrd");
        let mut output = RrdOutput::create(&destination, 1024).unwrap();
        fs::write(output.path(), b"derived data").unwrap();
        let marker = output.marker.clone();
        let recovery = output.recovery.clone();
        let staged = output.path.clone();
        let mut calls = 0;
        let error = output
            .commit_with_sync(|parent| {
                calls += 1;
                if calls == 3 {
                    fs::write(&marker, b"other owner's marker")?;
                    Err(std::io::Error::other(
                        "injected marker removal sync failure",
                    ))
                } else {
                    File::open(parent)?.sync_all()
                }
            })
            .unwrap_err();
        let RrdOutputError::PublicationIncomplete {
            source,
            recovery: reported_recovery,
            ..
        } = &error
        else {
            panic!("expected incomplete publication, got {error}");
        };
        assert!(matches!(
            &**source,
            RrdOutputError::SyncMarkerRemoval { source, .. }
                if source.to_string().contains("injected marker removal sync failure")
        ));
        assert_eq!(reported_recovery, &recovery);
        assert!(output.commit().is_err());
        drop(output);
        assert_eq!(fs::read(marker).unwrap(), b"other owner's marker");
        assert!(fs::read_to_string(recovery).unwrap().contains("incomplete"));
        assert_eq!(fs::read(staged).unwrap(), b"derived data");
        assert_eq!(fs::read(destination).unwrap(), b"derived data");
    }

    #[test]
    fn replaced_destination_during_incomplete_publication_is_never_removed_or_overwritten() {
        let scratch = tempfile::tempdir().unwrap();
        let destination = scratch.path().join("final.rrd");
        let mut output = RrdOutput::create(&destination, 1024).unwrap();
        fs::write(output.path(), b"derived data").unwrap();
        output.commit_with_sync(fail_sync_at(2)).unwrap_err();
        fs::remove_file(&destination).unwrap();
        fs::write(&destination, b"other owner").unwrap();
        let staged = output.path.clone();
        let error = output.commit().unwrap_err();
        let RrdOutputError::PublicationIncomplete { source, .. } = &error else {
            panic!("expected incomplete publication, got {error}");
        };
        assert!(matches!(
            source.as_ref(),
            RrdOutputError::PublicationChanged
        ));
        drop(output);
        assert_eq!(fs::read(destination).unwrap(), b"other owner");
        assert_eq!(fs::read(staged).unwrap(), b"derived data");
    }

    #[test]
    fn marker_collision_and_prepublication_sync_failure_cannot_publish() {
        let scratch = tempfile::tempdir().unwrap();
        let destination = scratch.path().join("final.rrd");
        let mut output = RrdOutput::create(&destination, 1024).unwrap();
        fs::write(output.path(), b"derived data").unwrap();
        fs::write(&output.marker, b"other owner's marker").unwrap();
        assert!(output.commit().is_err());
        let marker = output.marker.clone();
        drop(output);
        assert!(!destination.exists());
        assert_eq!(fs::read(&marker).unwrap(), b"other owner's marker");
        fs::remove_file(marker).unwrap();
        let mut output = RrdOutput::create(&destination, 1024).unwrap();
        fs::write(output.path(), b"derived data").unwrap();
        assert!(output.commit_with_sync(fail_sync_at(1)).is_err());
        assert!(!destination.exists());
        assert_eq!(output.commit().unwrap(), 12);
    }

    #[test]
    fn real_rerun_writer_commits_through_reservation_and_refuses_overwrite() {
        let scratch = tempfile::tempdir().unwrap();
        let destination = scratch.path().join("native.rrd");
        let mut output = RrdOutput::create(&destination, 16 * 1024 * 1024).unwrap();
        let rec = rerun::RecordingStreamBuilder::new("rrd_output_parity")
            .save(output.path())
            .unwrap();
        rec.log_static("probe", &rerun::TextLog::new("durable marker parity"))
            .unwrap();
        rec.flush_with_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        drop(rec);
        let recovery = output.recovery.clone();
        let bytes = output.commit().unwrap();
        assert!(bytes > 0);
        assert!(destination.is_file());
        assert!(!output.marker.exists());
        drop(output);
        assert!(!recovery.exists());
        assert!(matches!(
            RrdOutput::create(&destination, 1024),
            Err(RrdOutputError::DestinationExists { .. })
        ));
        assert_eq!(fs::metadata(&destination).unwrap().len(), bytes);
    }
}
