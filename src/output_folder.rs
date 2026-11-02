use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const OPEN_EXECUTABLE: &str = "/usr/bin/open";

pub(crate) fn open(folder: PathBuf) -> Result<(), String> {
    validate_directory(&folder)?;
    let output = open_command(&folder).output().map_err(|error| {
        format!(
            "Could not launch {OPEN_EXECUTABLE} for {}: {error}",
            folder.display()
        )
    })?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    let detail = if stderr.is_empty() {
        output.status.to_string()
    } else {
        format!("{} ({})", stderr, output.status)
    };
    Err(format!(
        "Could not open output folder {}: {detail}",
        folder.display()
    ))
}

fn validate_directory(folder: &Path) -> Result<(), String> {
    if !folder.is_absolute() {
        return Err(format!(
            "Output folder path is not absolute: {}. Choose a folder in Settings.",
            folder.display()
        ));
    }
    let metadata = fs::metadata(folder).map_err(|error| {
        format!(
            "Could not access output folder {}: {error}",
            folder.display()
        )
    })?;
    if !metadata.is_dir() {
        return Err(format!(
            "Output folder is not a directory: {}",
            folder.display()
        ));
    }
    Ok(())
}

fn open_command(folder: &Path) -> Command {
    let mut command = Command::new(OPEN_EXECUTABLE);
    command.arg(folder.as_os_str());
    command
}

#[cfg(test)]
mod tests {
    use super::{open, open_command, validate_directory};
    use std::{
        ffi::OsStr,
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);

    struct FixtureDirectory(PathBuf);

    impl FixtureDirectory {
        fn create() -> Self {
            loop {
                let sequence = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
                let path = std::env::temp_dir().join(format!(
                    "prophesee-open-output-{}-{sequence}",
                    std::process::id()
                ));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("could not create test fixture: {error}"),
                }
            }
        }
    }

    impl Drop for FixtureDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn preserves_unicode_spaces_and_newlines_as_one_native_argument() {
        let fixture = FixtureDirectory::create();
        let folder = fixture.0.join("output with spaces – 事件\nsecond line");
        fs::create_dir(&folder).expect("create output folder fixture");
        validate_directory(&folder).expect("existing absolute directory is valid");
        let command = open_command(&folder);
        assert_eq!(command.get_program(), OsStr::new("/usr/bin/open"));
        let arguments = command.get_args().collect::<Vec<_>>();
        assert_eq!(arguments, vec![folder.as_os_str()]);
    }

    #[test]
    fn rejects_a_missing_directory_without_creating_it() {
        let fixture = FixtureDirectory::create();
        let missing = fixture.0.join("missing output");
        let error = open(missing.clone()).expect_err("missing path must fail visibly");
        assert!(error.contains("Could not access output folder"));
        assert!(!missing.exists());
    }

    #[test]
    fn rejects_a_file_as_an_output_directory() {
        let fixture = FixtureDirectory::create();
        let file = fixture.0.join("not a directory");
        fs::write(&file, b"fixture").expect("create regular file fixture");
        let error = validate_directory(&file).expect_err("file path must fail");
        assert!(error.contains("Output folder is not a directory"));
    }

    #[test]
    fn rejects_relative_paths_instead_of_guessing_a_working_directory() {
        let error = validate_directory(PathBuf::from("~/Movies/Prophesee Capture").as_path())
            .expect_err("relative and tilde-prefixed paths must fail");
        assert!(error.contains("not absolute"));
    }
}
