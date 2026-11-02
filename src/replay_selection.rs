use std::{
    fmt, fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::Command,
};

const PICKER_SCRIPT: &str = r#"on run argv
    activate
    set destination to POSIX file (item 1 of argv) as alias
    set selectedFile to choose file with prompt "Choose an MCAP event-camera recording" default location destination
    return POSIX path of selectedFile
end run"#;

const MCAP_MAGIC: &[u8; 8] = b"\x89MCAP0\r\n";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PickerOutcome {
    Selected(ReplayRequest),
    Cancelled,
    Rejected(ReplaySelectionError),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayRequest {
    path: PathBuf,
}

impl ReplayRequest {
    pub fn validate(path: PathBuf) -> Result<Self, ReplaySelectionError> {
        if !path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("mcap"))
        {
            return Err(ReplaySelectionError::UnsupportedFile(path));
        }
        let metadata = fs::metadata(&path).map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                ReplaySelectionError::MissingFile(path.clone())
            } else {
                ReplaySelectionError::Metadata {
                    path: path.clone(),
                    message: error.to_string(),
                }
            }
        })?;
        if !metadata.is_file() {
            return Err(ReplaySelectionError::NotRegularFile(path));
        }
        let mut file = fs::File::open(&path).map_err(|error| ReplaySelectionError::Metadata {
            path: path.clone(),
            message: error.to_string(),
        })?;
        let mut magic = [0; MCAP_MAGIC.len()];
        file.read_exact(&mut magic)
            .map_err(|_| ReplaySelectionError::InvalidMcap(path.clone()))?;
        if &magic != MCAP_MAGIC {
            return Err(ReplaySelectionError::InvalidMcap(path));
        }
        Ok(Self { path })
    }

    pub fn from_external_paths(paths: &[PathBuf]) -> Result<Self, ReplaySelectionError> {
        match paths {
            [] => Err(ReplaySelectionError::NoFiles),
            [path] => Self::validate(path.clone()),
            paths => Err(ReplaySelectionError::MultipleFiles(paths.len())),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplaySelectionError {
    NoFiles,
    MultipleFiles(usize),
    UnsupportedFile(PathBuf),
    MissingFile(PathBuf),
    NotRegularFile(PathBuf),
    InvalidMcap(PathBuf),
    Metadata { path: PathBuf, message: String },
}

impl fmt::Display for ReplaySelectionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoFiles => formatter.write_str("Drop one MCAP recording to replay it."),
            Self::MultipleFiles(count) => write!(
                formatter,
                "Drop one MCAP recording at a time; {count} paths were provided."
            ),
            Self::UnsupportedFile(path) => write!(
                formatter,
                "Unsupported replay file: {}. Choose an MCAP recording.",
                path.display()
            ),
            Self::MissingFile(path) => write!(
                formatter,
                "Replay file no longer exists: {}",
                path.display()
            ),
            Self::NotRegularFile(path) => write!(
                formatter,
                "Replay selection is not a regular file: {}",
                path.display()
            ),
            Self::InvalidMcap(path) => write!(
                formatter,
                "File does not start with a valid MCAP signature: {}",
                path.display()
            ),
            Self::Metadata { path, message } => {
                write!(formatter, "Cannot inspect {}: {message}", path.display())
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum PickerSetupError {
    RelativeDestination(PathBuf),
    NotDirectory(PathBuf),
    NoExistingAncestor(PathBuf),
    Metadata { path: PathBuf, message: String },
}

impl fmt::Display for PickerSetupError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RelativeDestination(path) => write!(
                formatter,
                "replay destination must be an absolute path: {}",
                path.display()
            ),
            Self::NotDirectory(path) => {
                write!(
                    formatter,
                    "replay destination is not a directory: {}",
                    path.display()
                )
            }
            Self::NoExistingAncestor(path) => write!(
                formatter,
                "no existing directory can be used for replay destination: {}",
                path.display()
            ),
            Self::Metadata { path, message } => {
                write!(formatter, "cannot inspect {}: {message}", path.display())
            }
        }
    }
}

#[derive(Debug)]
pub struct ReplayPicker {
    start_directory: PathBuf,
}

impl ReplayPicker {
    pub fn new(output_directory: PathBuf) -> Result<Self, PickerSetupError> {
        resolve_start_directory(&output_directory).map(|start_directory| Self { start_directory })
    }

    #[cfg(test)]
    pub fn start_directory(&self) -> &Path {
        &self.start_directory
    }

    pub fn command(&self) -> Command {
        let mut command = Command::new("/usr/bin/osascript");
        command
            .arg("-e")
            .arg(PICKER_SCRIPT)
            .arg(&self.start_directory);
        command
    }

    pub fn choose(&self) -> io::Result<PickerOutcome> {
        let output = self.command().output()?;
        Ok(classify_picker_output(
            output.status.success(),
            &output.stdout,
            &output.stderr,
        ))
    }
}

fn resolve_start_directory(output_directory: &Path) -> Result<PathBuf, PickerSetupError> {
    if !output_directory.is_absolute() {
        return Err(PickerSetupError::RelativeDestination(
            output_directory.to_path_buf(),
        ));
    }
    match fs::metadata(output_directory) {
        Ok(metadata) if metadata.is_dir() => return Ok(output_directory.to_path_buf()),
        Ok(_) => {
            return Err(PickerSetupError::NotDirectory(
                output_directory.to_path_buf(),
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(PickerSetupError::Metadata {
                path: output_directory.to_path_buf(),
                message: error.to_string(),
            });
        }
    }
    let mut ancestor = output_directory.parent();
    while let Some(path) = ancestor {
        match fs::metadata(path) {
            Ok(metadata) if metadata.is_dir() => return Ok(path.to_path_buf()),
            Ok(_) => return Err(PickerSetupError::NotDirectory(path.to_path_buf())),
            Err(error) if error.kind() == io::ErrorKind::NotFound => ancestor = path.parent(),
            Err(error) => {
                return Err(PickerSetupError::Metadata {
                    path: path.to_path_buf(),
                    message: error.to_string(),
                });
            }
        }
    }
    Err(PickerSetupError::NoExistingAncestor(
        output_directory.to_path_buf(),
    ))
}

pub fn classify_picker_output(success: bool, stdout: &[u8], stderr: &[u8]) -> PickerOutcome {
    if !success {
        let message = String::from_utf8_lossy(stderr);
        if message.contains("(-128)")
            || message.contains("error number -128")
            || message.contains("User canceled.")
            || message.contains("User cancelled.")
        {
            return PickerOutcome::Cancelled;
        }
        let message = message.trim();
        return PickerOutcome::Failed(if message.is_empty() {
            "The native file picker failed.".into()
        } else {
            message.into()
        });
    }

    let path_bytes = stdout.strip_suffix(b"\n").unwrap_or(stdout);
    let Ok(path_text) = std::str::from_utf8(path_bytes) else {
        return PickerOutcome::Failed("The selected path was not valid UTF-8.".into());
    };
    if path_text.is_empty() {
        return PickerOutcome::Failed("The native file picker returned an empty path.".into());
    }

    let path = PathBuf::from(path_text);
    match ReplayRequest::validate(path) {
        Ok(request) => PickerOutcome::Selected(request),
        Err(error) => PickerOutcome::Rejected(error),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        MCAP_MAGIC, PICKER_SCRIPT, PickerOutcome, PickerSetupError, ReplayPicker, ReplayRequest,
        ReplaySelectionError, classify_picker_output,
    };
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };

    static NEXT_DIRECTORY: AtomicUsize = AtomicUsize::new(0);

    struct TemporaryDirectory(PathBuf);

    impl TemporaryDirectory {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "replay-picker-{}-{}-{label}",
                std::process::id(),
                NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn mcap(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, MCAP_MAGIC).unwrap();
            path
        }
    }

    impl Drop for TemporaryDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn picker_uses_configured_directory_as_a_separate_argument() {
        let root = TemporaryDirectory::new("配置 with spaces\nand newline ' ");
        let picker = ReplayPicker::new(root.0.clone()).unwrap();
        let command = picker.command();
        let arguments = command.get_args().collect::<Vec<_>>();

        assert_eq!(arguments[0], "-e");
        assert_eq!(arguments[1], PICKER_SCRIPT);
        assert_eq!(arguments[2], root.0.as_os_str());
        assert_eq!(picker.start_directory(), root.0);
        assert!(!PICKER_SCRIPT.contains(root.0.to_str().unwrap()));
    }

    #[test]
    fn missing_destination_uses_nearest_existing_configured_ancestor() {
        let root = TemporaryDirectory::new("existing");
        let missing = root.0.join("not-created").join("nested");
        let picker = ReplayPicker::new(missing.clone()).unwrap();

        assert_eq!(picker.start_directory(), root.0);
        assert!(!missing.exists());
    }

    #[test]
    fn relative_and_file_destinations_are_rejected() {
        assert!(matches!(
            ReplayPicker::new(PathBuf::from("relative/output")),
            Err(PickerSetupError::RelativeDestination(_))
        ));
        let root = TemporaryDirectory::new("file-destination");
        let file = root.0.join("capture.mcap");
        fs::write(&file, b"").unwrap();
        assert_eq!(
            ReplayPicker::new(file.clone()).unwrap_err(),
            PickerSetupError::NotDirectory(file)
        );
    }

    #[test]
    fn selection_parser_preserves_unicode_spaces_and_newlines_in_full_path() {
        let root = TemporaryDirectory::new("配置 with spaces");
        let selected = root.mcap("事件 数据.MCAP");
        let mut stdout = selected.to_str().unwrap().as_bytes().to_vec();
        stdout.push(b'\n');

        let PickerOutcome::Selected(request) = classify_picker_output(true, &stdout, b"") else {
            panic!("valid MCAP path was not admitted")
        };
        assert_eq!(request.path(), selected);
    }

    #[test]
    fn cancellation_and_picker_errors_are_distinct() {
        assert_eq!(
            classify_picker_output(false, b"", b"execution error: User canceled. (-128)\n"),
            PickerOutcome::Cancelled
        );
        assert_eq!(
            classify_picker_output(false, b"", b"execution error: permissions denied\n"),
            PickerOutcome::Failed("execution error: permissions denied".into())
        );
        assert_eq!(
            classify_picker_output(true, b"", b""),
            PickerOutcome::Failed("The native file picker returned an empty path.".into())
        );
    }

    #[test]
    fn only_single_regular_mcap_files_with_mcap_signature_are_admitted() {
        let root = TemporaryDirectory::new("admission");
        let valid = root.mcap("capture.MCAP");
        let request = ReplayRequest::from_external_paths(std::slice::from_ref(&valid)).unwrap();
        assert_eq!(request.path(), valid);
        assert_eq!(
            ReplayRequest::from_external_paths(&[]),
            Err(ReplaySelectionError::NoFiles)
        );
        assert_eq!(
            ReplayRequest::from_external_paths(&[valid.clone(), valid.clone()]),
            Err(ReplaySelectionError::MultipleFiles(2))
        );
        assert_eq!(
            ReplayRequest::validate(root.0.clone()),
            Err(ReplaySelectionError::UnsupportedFile(root.0.clone()))
        );
        assert_eq!(
            ReplayRequest::validate(root.0.join("capture.csv")),
            Err(ReplaySelectionError::UnsupportedFile(
                root.0.join("capture.csv")
            ))
        );
        assert_eq!(
            ReplayRequest::validate(root.0.join("missing.mcap")),
            Err(ReplaySelectionError::MissingFile(
                root.0.join("missing.mcap")
            ))
        );
        let directory = root.0.join("folder.mcap");
        fs::create_dir(&directory).unwrap();
        assert_eq!(
            ReplayRequest::validate(directory.clone()),
            Err(ReplaySelectionError::NotRegularFile(directory))
        );
        let invalid = root.0.join("not-mcap.mcap");
        fs::write(&invalid, b"not an MCAP").unwrap();
        assert_eq!(
            ReplayRequest::validate(invalid.clone()),
            Err(ReplaySelectionError::InvalidMcap(invalid))
        );
        assert_eq!(
            classify_picker_output(true, b"/tmp/capture.mov\n", b""),
            PickerOutcome::Rejected(ReplaySelectionError::UnsupportedFile(PathBuf::from(
                "/tmp/capture.mov"
            )))
        );
    }
}
