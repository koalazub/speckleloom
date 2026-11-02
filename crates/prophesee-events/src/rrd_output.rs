use std::{
    fs::{self, DirBuilder, File},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

static NEXT_OUTPUT_ID: AtomicU64 = AtomicU64::new(0);

pub(crate) struct RrdOutput {
    destination: PathBuf,
    staging: PathBuf,
    path: PathBuf,
    limit_bytes: u64,
}

impl RrdOutput {
    pub(crate) fn create(destination: &Path, limit_bytes: u64) -> Result<Self, String> {
        match fs::symlink_metadata(destination) {
            Ok(_) => {
                return Err(format!(
                    "Rerun output already exists; refusing to overwrite {}",
                    destination.display()
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("cannot inspect Rerun output: {error}")),
        }
        let parent = destination
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| format!("cannot allocate Rerun output: {error}"))?
            .as_nanos();
        let id = NEXT_OUTPUT_ID.fetch_add(1, Ordering::Relaxed);
        let staging = parent.join(format!(
            ".prophesee-rrd-{}-{timestamp}-{id}",
            std::process::id()
        ));
        DirBuilder::new()
            .mode(0o700)
            .create(&staging)
            .map_err(|error| format!("cannot reserve private Rerun staging directory: {error}"))?;
        let path = staging.join("recording.rrd");
        Ok(Self {
            destination: destination.to_path_buf(),
            staging,
            path,
            limit_bytes,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn destination(&self) -> &Path {
        &self.destination
    }

    pub(crate) fn check_budget(&self) -> Result<u64, String> {
        let bytes = fs::metadata(&self.path)
            .map_err(|error| format!("cannot inspect Rerun output: {error}"))?
            .len();
        if bytes > self.limit_bytes {
            return Err(format!(
                "Rerun output exceeded the {}-byte analysis budget ({bytes} bytes)",
                self.limit_bytes
            ));
        }
        Ok(bytes)
    }

    pub(crate) fn commit(&mut self) -> Result<u64, String> {
        let bytes = self.check_budget()?;
        File::open(&self.path)
            .and_then(|file| file.sync_all())
            .map_err(|error| format!("cannot sync finalized Rerun output: {error}"))?;
        fs::hard_link(&self.path, &self.destination).map_err(|error| {
            format!("cannot publish Rerun output without overwriting an existing path: {error}")
        })?;
        let parent = self
            .staging
            .parent()
            .expect("staging directory has a parent");
        File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(|error| format!("cannot sync finalized Rerun directory: {error}"))?;
        Ok(bytes)
    }
}

impl Drop for RrdOutput {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_dir(&self.staging);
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
        assert!(output.commit().is_err());
        assert_eq!(fs::read(&destination).unwrap(), b"keep");
        let missing = scratch.path().join("missing");
        let link = scratch.path().join("dangling.rrd");
        std::os::unix::fs::symlink(&missing, &link).unwrap();
        assert!(RrdOutput::create(&link, 1024).is_err());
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
            assert!(output.commit().is_err());
        }
        assert!(!destination.exists());
        assert!(!staging.exists());
    }
}
