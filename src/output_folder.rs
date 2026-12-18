use std::{
    fmt::{Display, Formatter},
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const OPEN_EXECUTABLE: &str = "/usr/bin/open";

#[derive(Debug)]
pub(crate) enum OutputFolderError {
    NotAbsolute(PathBuf),
    Inaccessible {
        path: PathBuf,
        error: std::io::Error,
    },
    NotDirectory(PathBuf),
    LaunchFailed {
        path: PathBuf,
        error: std::io::Error,
    },
    OpenFailed {
        path: PathBuf,
        detail: String,
    },
}

impl Display for OutputFolderError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotAbsolute(path) => write!(
                formatter,
                "Output folder path is not absolute: {}. Choose a folder in Settings.",
                path.display()
            ),
            Self::Inaccessible { path, error } => {
                write!(
                    formatter,
                    "Could not access output folder {}: {error}",
                    path.display()
                )
            }
            Self::NotDirectory(path) => {
                write!(
                    formatter,
                    "Output folder is not a directory: {}",
                    path.display()
                )
            }
            Self::LaunchFailed { path, error } => write!(
                formatter,
                "Could not launch {OPEN_EXECUTABLE} for {}: {error}",
                path.display()
            ),
            Self::OpenFailed { path, detail } => {
                write!(
                    formatter,
                    "Could not open output folder {}: {detail}",
                    path.display()
                )
            }
        }
    }
}

impl std::error::Error for OutputFolderError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Inaccessible { error, .. } | Self::LaunchFailed { error, .. } => Some(error),
            Self::NotAbsolute(_) | Self::NotDirectory(_) | Self::OpenFailed { .. } => None,
        }
    }
}

pub(crate) fn open(folder: PathBuf) -> Result<(), OutputFolderError> {
    validate_directory(&folder)?;
    let output =
        open_command(&folder)
            .output()
            .map_err(|error| OutputFolderError::LaunchFailed {
                path: folder.clone(),
                error,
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
    Err(OutputFolderError::OpenFailed {
        path: folder,
        detail,
    })
}

fn validate_path(folder: &Path) -> Result<(), OutputFolderError> {
    if folder.is_absolute() {
        Ok(())
    } else {
        Err(OutputFolderError::NotAbsolute(folder.to_path_buf()))
    }
}

fn validate_directory(folder: &Path) -> Result<(), OutputFolderError> {
    validate_path(folder)?;
    let metadata = fs::metadata(folder).map_err(|error| OutputFolderError::Inaccessible {
        path: folder.to_path_buf(),
        error,
    })?;
    if metadata.is_dir() {
        Ok(())
    } else {
        Err(OutputFolderError::NotDirectory(folder.to_path_buf()))
    }
}

fn open_command(folder: &Path) -> Command {
    let mut command = Command::new(OPEN_EXECUTABLE);
    command.arg(folder.as_os_str());
    command
}

#[cfg(test)]
mod tests {
    use super::{OutputFolderError, open, open_command, validate_directory, validate_path};
    use std::{
        ffi::OsStr,
        fs,
        path::{Path, PathBuf},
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
            if let Err(error) = fs::remove_dir_all(&self.0) {
                eprintln!("could not remove output folder fixture directory: {error}");
            }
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
        assert!(matches!(
            &error,
            OutputFolderError::Inaccessible { path, .. } if path == &missing
        ));
        let source =
            std::error::Error::source(&error).expect("inaccessible error keeps its source");
        assert_eq!(
            source
                .downcast_ref::<std::io::Error>()
                .map(std::io::Error::kind),
            Some(std::io::ErrorKind::NotFound)
        );
        assert!(!missing.exists());
    }

    #[test]
    fn rejects_a_file_as_an_output_directory() {
        let fixture = FixtureDirectory::create();
        let file = fixture.0.join("not a directory");
        fs::write(&file, b"fixture").expect("create regular file fixture");
        let error = validate_directory(&file).expect_err("file path must fail");
        assert!(matches!(&error, OutputFolderError::NotDirectory(_)));
    }

    #[test]
    fn rejects_relative_paths_instead_of_guessing_a_working_directory() {
        let relative = PathBuf::from("~/Movies/Prophesee Capture");
        let error = validate_path(Path::new(&relative)).expect_err("relative paths must fail");
        assert!(matches!(&error, OutputFolderError::NotAbsolute(_)));
        let error = validate_directory(&relative).expect_err("relative paths must fail");
        assert!(matches!(&error, OutputFolderError::NotAbsolute(_)));
    }
}
