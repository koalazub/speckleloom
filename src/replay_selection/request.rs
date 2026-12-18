use std::{
    fmt, fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use prophesee_events::raw_evt3::{
    DerivationError, DerivationOptions, RawEvt3ReadError, checkpoint_sidecar_path,
    derivation_cache_fingerprint, derive_raw_evt3_container, derived_output_is_published,
    source_sha256_hex,
};

pub(super) const MCAP_MAGIC: &[u8; 8] = b"\x89MCAP0\r\n";
const DERIVED_CACHE_DIRECTORY: &str = "me.cokoala.prophesee-capture/derived";

#[derive(Debug)]
pub enum PickerOutcome {
    Selected(ReplayRequest),
    Cancelled,
    Rejected(ReplaySelectionError),
}

impl PartialEq for PickerOutcome {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Selected(left), Self::Selected(right)) => left == right,
            (Self::Cancelled, Self::Cancelled) => true,
            (Self::Rejected(left), Self::Rejected(right)) => left == right,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplaySourceKind {
    Mcap,
    RawEvt3,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ReplaySource {
    Mcap { path: PathBuf },
    RawEvt3 { evidence: PathBuf, derived: PathBuf },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayRequest {
    source: ReplaySource,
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
        let metadata = fs::metadata(&path).map_err(|source| {
            if source.kind() == io::ErrorKind::NotFound {
                ReplaySelectionError::MissingFile(path.clone())
            } else {
                ReplaySelectionError::Metadata {
                    path: path.clone(),
                    source,
                }
            }
        })?;
        if !metadata.is_file() {
            return Err(ReplaySelectionError::NotRegularFile(path));
        }
        let mut file = fs::File::open(&path).map_err(|source| ReplaySelectionError::Metadata {
            path: path.clone(),
            source,
        })?;
        let mut magic = [0; MCAP_MAGIC.len()];
        if let Err(source) = file.read_exact(&mut magic) {
            eprintln!(
                "replay source {} does not contain a complete MCAP header: {source}",
                path.display()
            );
            return Err(ReplaySelectionError::InvalidMcap(path));
        }
        if &magic != MCAP_MAGIC {
            return Err(ReplaySelectionError::InvalidMcap(path));
        }
        Ok(Self {
            source: ReplaySource::Mcap { path },
        })
    }

    pub fn from_derived(derived: PathBuf, evidence: PathBuf) -> Result<Self, ReplaySelectionError> {
        if !derived_output_is_published(&derived) {
            return Err(ReplaySelectionError::RawEvt3Derivation {
                path: evidence,
                source: ReplayDerivationError::IncompleteDerived,
            });
        }
        Self::validate(derived.clone())?;
        Ok(Self {
            source: ReplaySource::RawEvt3 { evidence, derived },
        })
    }

    pub fn from_external_paths(paths: &[PathBuf]) -> Result<Self, ReplaySelectionError> {
        match paths {
            [] => Err(ReplaySelectionError::NoFiles),
            [path] => replay_request(path.clone()),
            paths => Err(ReplaySelectionError::MultipleFiles(paths.len())),
        }
    }

    pub fn source_kind(&self) -> ReplaySourceKind {
        match self.source {
            ReplaySource::Mcap { .. } => ReplaySourceKind::Mcap,
            ReplaySource::RawEvt3 { .. } => ReplaySourceKind::RawEvt3,
        }
    }

    pub fn path(&self) -> &Path {
        match &self.source {
            ReplaySource::Mcap { path } => path,
            ReplaySource::RawEvt3 { derived, .. } => derived,
        }
    }

    pub fn display_path(&self) -> &Path {
        match &self.source {
            ReplaySource::Mcap { path } => path,
            ReplaySource::RawEvt3 { evidence, .. } => evidence,
        }
    }

    pub fn evidence_path(&self) -> Option<&Path> {
        match &self.source {
            ReplaySource::Mcap { .. } => None,
            ReplaySource::RawEvt3 { evidence, .. } => Some(evidence),
        }
    }

    pub fn relocate_evidence(&mut self, new_evidence: PathBuf) -> Result<(), ReplaySelectionError> {
        let ReplaySource::RawEvt3 { evidence, .. } = &mut self.source else {
            return Err(ReplaySelectionError::NotRawEvidence(
                self.display_path().to_path_buf(),
            ));
        };
        *evidence = new_evidence;
        Ok(())
    }
}

#[derive(Debug)]
pub enum ReplayDerivationError {
    IncompleteDerived,
    Io {
        operation: &'static str,
        source: io::Error,
    },
    Read {
        source: RawEvt3ReadError,
    },
    Derive {
        source: DerivationError,
    },
    ContainerChanged,
}

impl ReplayDerivationError {
    fn same_kind(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::IncompleteDerived, Self::IncompleteDerived)
            | (Self::ContainerChanged, Self::ContainerChanged) => true,
            (
                Self::Io {
                    operation: left,
                    source: left_source,
                },
                Self::Io {
                    operation: right,
                    source: right_source,
                },
            ) => {
                left == right
                    && left_source.kind() == right_source.kind()
                    && left_source.raw_os_error() == right_source.raw_os_error()
            }
            (Self::Read { .. }, Self::Read { .. }) | (Self::Derive { .. }, Self::Derive { .. }) => {
                true
            }
            _ => false,
        }
    }
}

impl fmt::Display for ReplayDerivationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IncompleteDerived => formatter.write_str("the derived MCAP is incomplete"),
            Self::Io { operation, source } => write!(formatter, "{operation}: {source}"),
            Self::Read { source } => write!(formatter, "{source}"),
            Self::Derive { source } => write!(formatter, "{source}"),
            Self::ContainerChanged => {
                formatter.write_str("raw EVT3 container changed while it was being read")
            }
        }
    }
}

impl std::error::Error for ReplayDerivationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Read { source } => Some(source),
            Self::Derive { source } => Some(source),
            Self::IncompleteDerived | Self::ContainerChanged => None,
        }
    }
}

#[derive(Debug)]
pub enum ReplaySelectionError {
    NoFiles,
    MultipleFiles(usize),
    UnsupportedFile(PathBuf),
    MissingFile(PathBuf),
    NotRegularFile(PathBuf),
    InvalidMcap(PathBuf),
    NoRecordingLoaded,
    NotRawEvidence(PathBuf),
    RawEvt3Derivation {
        path: PathBuf,
        source: ReplayDerivationError,
    },
    Metadata {
        path: PathBuf,
        source: io::Error,
    },
}

impl PartialEq for ReplaySelectionError {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::NoFiles, Self::NoFiles) | (Self::NoRecordingLoaded, Self::NoRecordingLoaded) => {
                true
            }
            (Self::MultipleFiles(left), Self::MultipleFiles(right)) => left == right,
            (Self::UnsupportedFile(left), Self::UnsupportedFile(right))
            | (Self::MissingFile(left), Self::MissingFile(right))
            | (Self::NotRegularFile(left), Self::NotRegularFile(right))
            | (Self::InvalidMcap(left), Self::InvalidMcap(right))
            | (Self::NotRawEvidence(left), Self::NotRawEvidence(right)) => left == right,
            (
                Self::RawEvt3Derivation {
                    path: left_path,
                    source: left_source,
                },
                Self::RawEvt3Derivation {
                    path: right_path,
                    source: right_source,
                },
            ) => left_path == right_path && left_source.same_kind(right_source),
            (
                Self::Metadata {
                    path: left_path,
                    source: left_source,
                },
                Self::Metadata {
                    path: right_path,
                    source: right_source,
                },
            ) => {
                left_path == right_path
                    && left_source.kind() == right_source.kind()
                    && left_source.raw_os_error() == right_source.raw_os_error()
            }
            _ => false,
        }
    }
}

impl Eq for ReplaySelectionError {}

impl fmt::Display for ReplaySelectionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoFiles => {
                formatter.write_str("Drop one MCAP or raw EVT3 recording to replay it.")
            }
            Self::MultipleFiles(count) => {
                write!(
                    formatter,
                    "Drop one recording at a time ({count} selected)."
                )
            }
            Self::UnsupportedFile(path) => write!(
                formatter,
                "Unsupported replay file: {}. Choose an MCAP or raw EVT3 recording.",
                path.display()
            ),
            Self::MissingFile(path) => write!(
                formatter,
                "Replay file no longer exists: {}. Choose another recording.",
                path.display()
            ),
            Self::NotRegularFile(path) => write!(
                formatter,
                "Choose a recording file, not a folder: {}.",
                path.display()
            ),
            Self::InvalidMcap(path) => write!(
                formatter,
                "Not a valid MCAP recording: {}. Choose another recording.",
                path.display()
            ),
            Self::NoRecordingLoaded => formatter.write_str("No recording is loaded."),
            Self::NotRawEvidence(path) => {
                write!(
                    formatter,
                    "{} is not raw EVT3 evidence. Reselect the source.",
                    path.display()
                )
            }
            Self::RawEvt3Derivation { path, source } => write!(
                formatter,
                "Could not derive an MCAP from raw EVT3 evidence {}: {source}. The raw file is unchanged.",
                path.display()
            ),
            Self::Metadata { path, source } => write!(
                formatter,
                "Could not read {}: {source}. Check that the file is readable.",
                path.display()
            ),
        }
    }
}

impl std::error::Error for ReplaySelectionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::RawEvt3Derivation { source, .. } => Some(source),
            Self::Metadata { source, .. } => Some(source),
            _ => None,
        }
    }
}

pub fn is_raw_evt3(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("evt3"))
}

fn replay_request(path: PathBuf) -> Result<ReplayRequest, ReplaySelectionError> {
    if is_raw_evt3(&path) {
        derive_raw_evt3(path)
    } else {
        ReplayRequest::validate(path)
    }
}

fn derived_cache_directory() -> PathBuf {
    match std::env::var_os("HOME").map(PathBuf::from) {
        Some(home) => home.join("Library/Caches").join(DERIVED_CACHE_DIRECTORY),
        None => std::env::temp_dir().join("prophesee-capture-derived"),
    }
}

fn unique_derived_path(directory: &Path) -> PathBuf {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    directory.join(format!(
        "derive-{}-{}.mcap",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ))
}

fn cached_mcap(directory: &Path) -> Option<PathBuf> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) => {
            eprintln!(
                "replay derivation cache {} could not be read: {error}",
                directory.display()
            );
            return None;
        }
    };
    entries
        .filter_map(|entry| match entry {
            Ok(entry) => Some(entry),
            Err(error) => {
                eprintln!(
                    "replay derivation cache {} entry could not be read: {error}",
                    directory.display()
                );
                None
            }
        })
        .map(|entry| entry.path())
        .find(|path| {
            path.extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("mcap"))
                && derived_output_is_published(path)
                && ReplayRequest::validate(path.clone()).is_ok()
        })
}

fn derivation_error(raw: &Path, source: ReplayDerivationError) -> ReplaySelectionError {
    ReplaySelectionError::RawEvt3Derivation {
        path: raw.to_path_buf(),
        source,
    }
}

fn remove_derivation_temporary(path: &Path) {
    if let Err(error) = fs::remove_file(path)
        && error.kind() != io::ErrorKind::NotFound
    {
        eprintln!(
            "derived replay temporary {} could not be removed: {error}",
            path.display()
        );
    }
}

fn derive_raw_evt3(raw: PathBuf) -> Result<ReplayRequest, ReplaySelectionError> {
    let metadata = fs::metadata(&raw).map_err(|source| {
        if source.kind() == io::ErrorKind::NotFound {
            ReplaySelectionError::MissingFile(raw.clone())
        } else {
            ReplaySelectionError::Metadata {
                path: raw.clone(),
                source,
            }
        }
    })?;
    if !metadata.is_file() {
        return Err(ReplaySelectionError::NotRegularFile(raw));
    }
    let directory = derived_cache_directory();
    fs::create_dir_all(&directory).map_err(|source| {
        derivation_error(
            &raw,
            ReplayDerivationError::Io {
                operation: "cannot create cache",
                source,
            },
        )
    })?;
    let sha256 = source_sha256_hex(&raw)
        .map_err(|source| derivation_error(&raw, ReplayDerivationError::Read { source }))?;
    let hash_directory = directory
        .join(&sha256)
        .join(derivation_cache_fingerprint(&DerivationOptions::default()));
    fs::create_dir_all(&hash_directory).map_err(|source| {
        derivation_error(
            &raw,
            ReplayDerivationError::Io {
                operation: "cannot create cache directory",
                source,
            },
        )
    })?;
    let stem = match raw
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.is_empty())
    {
        Some(stem) => stem,
        None => "recording",
    };
    let final_path = hash_directory.join(format!("{stem}.mcap"));
    if let Ok(request) = ReplayRequest::from_derived(final_path.clone(), raw.clone()) {
        return Ok(request);
    }
    if let Some(cached) = cached_mcap(&hash_directory)
        && cached != final_path
        && !final_path.exists()
    {
        match fs::rename(&cached, &final_path) {
            Ok(()) => {
                if let Ok(request) = ReplayRequest::from_derived(final_path.clone(), raw.clone()) {
                    return Ok(request);
                }
            }
            Err(error) => {
                eprintln!(
                    "cached derived replay {} could not be published: {error}",
                    cached.display()
                );
            }
        }
    }
    let temporary = unique_derived_path(&hash_directory);
    let report = derive_raw_evt3_container(&raw, &temporary, &DerivationOptions::default())
        .map_err(|source| derivation_error(&raw, ReplayDerivationError::Derive { source }))?;
    if report.container_sha256 != sha256 {
        remove_derivation_temporary(&temporary);
        return Err(derivation_error(
            &raw,
            ReplayDerivationError::ContainerChanged,
        ));
    }
    if let Ok(request) = ReplayRequest::from_derived(final_path.clone(), raw.clone()) {
        remove_derivation_temporary(&temporary);
        return Ok(request);
    }
    if let Err(error) = fs::rename(&temporary, &final_path) {
        if let Ok(request) = ReplayRequest::from_derived(final_path, raw.clone()) {
            remove_derivation_temporary(&temporary);
            return Ok(request);
        }
        eprintln!("derived replay publication rename was rejected: {error}");
        return ReplayRequest::from_derived(temporary, raw.clone());
    }
    let temporary_sidecar = checkpoint_sidecar_path(&temporary);
    if temporary_sidecar.is_file()
        && let Err(error) = fs::rename(&temporary_sidecar, checkpoint_sidecar_path(&final_path))
    {
        eprintln!(
            "derived replay checkpoint sidecar {} could not be moved: {error}",
            temporary_sidecar.display()
        );
    }
    ReplayRequest::from_derived(final_path, raw)
}

pub fn classify_prompt_selection(paths: Option<Vec<PathBuf>>) -> PickerOutcome {
    match paths {
        None => PickerOutcome::Cancelled,
        Some(paths) => match ReplayRequest::from_external_paths(&paths) {
            Ok(request) => PickerOutcome::Selected(request),
            Err(error) => PickerOutcome::Rejected(error),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_selection_errors_preserve_typed_sources_and_context() {
        let derivation = ReplaySelectionError::RawEvt3Derivation {
            path: PathBuf::from("trial.evt3"),
            source: ReplayDerivationError::Io {
                operation: "cannot create cache",
                source: io::Error::new(io::ErrorKind::PermissionDenied, "cache denied"),
            },
        };
        assert!(
            derivation
                .to_string()
                .contains("cannot create cache: cache denied")
        );
        assert!(std::error::Error::source(&derivation).is_some());
        let metadata = ReplaySelectionError::Metadata {
            path: PathBuf::from("trial.mcap"),
            source: io::Error::new(io::ErrorKind::PermissionDenied, "read denied"),
        };
        assert!(metadata.to_string().contains("Could not read trial.mcap"));
        assert!(std::error::Error::source(&metadata).is_some());
        assert_ne!(derivation, metadata);
    }

    #[test]
    fn missing_replay_source_reports_the_missing_file_variant() {
        let missing = std::env::temp_dir().join(format!(
            "prophesee-missing-replay-{}.mcap",
            std::process::id()
        ));
        let error =
            ReplayRequest::validate(missing.clone()).expect_err("missing replay file must fail");
        assert_eq!(error, ReplaySelectionError::MissingFile(missing));
    }
}
