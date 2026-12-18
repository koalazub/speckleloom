use std::{
    fs::{self, File, Metadata},
    path::{Path, PathBuf},
    time::SystemTime,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileIdentity {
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

pub(crate) fn file_identity(metadata: &Metadata) -> FileIdentity {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        FileIdentity {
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
            length: metadata.len(),
            modified: metadata.modified().ok(),
        }
    }
}

pub(crate) fn verify_path_completion_markers(path: &Path) -> Result<(), String> {
    for suffix in [".incomplete", ".incomplete.recovery"] {
        let mut marker = path.as_os_str().to_owned();
        marker.push(suffix);
        let marker = PathBuf::from(marker);
        match fs::symlink_metadata(&marker) {
            Ok(_) => {
                return Err(format!(
                    "MCAP recording is incomplete or finalization is unconfirmed: {}",
                    marker.display()
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "cannot inspect MCAP completion marker {}: {error}",
                    marker.display()
                ));
            }
        }
    }
    Ok(())
}

pub(crate) fn verify_recording_completion_markers(path: &Path) -> Result<(), String> {
    verify_path_completion_markers(path)?;
    let resolved = path
        .canonicalize()
        .map_err(|error| format!("cannot resolve MCAP input path {}: {error}", path.display()))?;
    if resolved != path {
        verify_path_completion_markers(&resolved)?;
    }
    if !fs::metadata(&resolved)
        .map_err(|error| format!("cannot inspect MCAP input {}: {error}", resolved.display()))?
        .is_file()
    {
        return Err("MCAP input must be a regular file".into());
    }
    Ok(())
}

pub(crate) fn verify_input_unchanged(
    path: &Path,
    file: &File,
    expected: &FileIdentity,
) -> Result<(), String> {
    verify_recording_completion_markers(path)?;
    let open_identity = file
        .metadata()
        .map_err(|error| format!("cannot inspect MCAP input: {error}"))?;
    let path_identity =
        fs::metadata(path).map_err(|error| format!("cannot recheck MCAP input path: {error}"))?;
    if !open_identity.is_file()
        || !path_identity.is_file()
        || file_identity(&open_identity) != *expected
        || file_identity(&path_identity) != *expected
    {
        return Err("MCAP input changed while it was being inspected or exported".into());
    }
    Ok(())
}

pub(crate) fn hex_digest(digest: &[u8; 32]) -> String {
    hex_bytes(digest)
}

pub(crate) fn hex_bytes(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len().saturating_mul(2));
    for &byte in bytes {
        output.push(hex_nibble(byte >> 4));
        output.push(hex_nibble(byte & 0x0f));
    }
    output
}

fn hex_nibble(nibble: u8) -> char {
    let normalized = nibble & 0x0f;
    char::from(if normalized < 10 {
        b'0' + normalized
    } else {
        b'a' + normalized - 10
    })
}
