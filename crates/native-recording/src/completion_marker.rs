use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

pub const INCOMPLETE_MARKER_CONTENT: &[u8] = b"speckle-native-completion-v1\nstate=incomplete-or-unconfirmed\nreason=successful-file-finalization-sync-and-close-not-acknowledged\n";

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
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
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

pub fn abort_failed_start(path: &Path) -> Result<(), String> {
    let marker = marker_path(path);
    let recovery = recovery_path(&marker);
    let mut errors = Vec::new();
    for candidate in [&marker, &recovery] {
        match fs::remove_file(candidate) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => errors.push(format!("cannot remove {}: {error}", candidate.display())),
        }
    }
    if let Err(error) = sync_directory(path) {
        errors.push(format!("cannot sync recording directory: {error}"));
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

pub fn begin_after_exclusive_create(path: &Path) -> Result<(), String> {
    let marker = marker_path(path);
    match fs::symlink_metadata(recovery_path(&marker)) {
        Ok(_) => return Err("an incomplete recording recovery marker already exists".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("cannot inspect recording recovery marker: {error}")),
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&marker)
        .map_err(|error| {
            format!(
                "cannot reserve incomplete-recording marker {}: {error}",
                marker.display()
            )
        })?;
    if let Err(error) = file
        .write_all(INCOMPLETE_MARKER_CONTENT)
        .and_then(|()| file.sync_all())
        .and_then(|()| sync_directory(path))
    {
        drop(file);
        let cleanup = abort_failed_start(path);
        let message = format!(
            "cannot persist incomplete-recording marker {}: {error}",
            marker.display()
        );
        return Err(match cleanup {
            Ok(()) => message,
            Err(cleanup) => format!("{message}; cleanup failed: {cleanup}"),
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

pub fn finish_after_file_and_directory_sync(path: &Path) -> Result<(), String> {
    finish_with_sync(path, sync_directory)
}

fn finish_with_sync(
    path: &Path,
    mut sync: impl FnMut(&Path) -> io::Result<()>,
) -> Result<(), String> {
    let marker = marker_path(path);
    let recovery = recovery_path(&marker);
    let mut recovery_owned = false;
    let result = (|| {
        match fs::hard_link(&marker, &recovery) {
            Ok(()) => recovery_owned = true,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if !same_file(&marker, &recovery)? {
                    return Err(io::Error::other("recording recovery marker collision"));
                }
                recovery_owned = true;
            }
            Err(error) => return Err(error),
        }
        sync(path)?;
        fs::remove_file(&marker)?;
        sync(path)?;
        fs::remove_file(&recovery)?;
        sync(path)
    })();
    if let Err(error) = result {
        let mut message = format!(
            "cannot acknowledge recording completion {}: {error}",
            marker.display()
        );
        if recovery_owned {
            match restore_incomplete_markers(&marker, &recovery) {
                Ok(()) => {
                    if let Err(error) = sync_directory(path) {
                        message.push_str(&format!("; restored marker sync failed: {error}"));
                    }
                }
                Err(error) => message.push_str(&format!("; marker restore failed: {error}")),
            }
            message.push_str(&format!(
                "; retained recovery marker {}",
                recovery.display()
            ));
        }
        return Err(message);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_removal_sync_failures_remain_incomplete_and_can_retry() {
        for fail_at in [1, 2, 3] {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("synthetic.mcap");
            fs::write(&path, b"synthetic already-synced primary fixture").unwrap();
            begin_after_exclusive_create(&path).unwrap();
            let mut calls = 0;
            assert!(
                finish_with_sync(&path, |path| {
                    calls += 1;
                    if calls == fail_at {
                        Err(io::Error::other("injected directory sync failure"))
                    } else {
                        sync_directory(path)
                    }
                })
                .unwrap_err()
                .contains("injected directory sync failure")
            );
            assert!(marker_path(&path).exists());
            assert!(recovery_path(&marker_path(&path)).exists());
            finish_after_file_and_directory_sync(&path).unwrap();
            assert!(!marker_path(&path).exists());
            assert!(!recovery_path(&marker_path(&path)).exists());
            assert_eq!(
                fs::read(&path).unwrap(),
                b"synthetic already-synced primary fixture"
            );
        }
    }

    #[test]
    fn marker_restore_collision_preserves_owned_recovery_and_other_path() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("synthetic.mcap");
        fs::write(&path, b"synthetic").unwrap();
        begin_after_exclusive_create(&path).unwrap();
        let marker = marker_path(&path);
        let mut calls = 0;
        let error = finish_with_sync(&path, |path| {
            calls += 1;
            if calls == 2 {
                std::os::unix::fs::symlink("absent", &marker)?;
                Err(io::Error::other("injected final sync failure"))
            } else {
                sync_directory(path)
            }
        })
        .unwrap_err();
        assert!(error.contains("retained recovery marker"));
        assert!(
            fs::symlink_metadata(&marker)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(recovery_path(&marker).exists());
        assert!(begin_after_exclusive_create(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"synthetic");
    }
}
