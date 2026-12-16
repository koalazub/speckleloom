use std::{
    fmt, fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use prophesee_events::raw_evt3::{
    DerivationOptions, checkpoint_sidecar_path, derivation_cache_fingerprint,
    derive_raw_evt3_container, derived_output_is_published, source_sha256_hex,
};

pub(super) const MCAP_MAGIC: &[u8; 8] = b"\x89MCAP0\r\n";
const DERIVED_CACHE_DIRECTORY: &str = "me.cokoala.prophesee-capture/derived";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PickerOutcome {
    Selected(ReplayRequest),
    Cancelled,
    Rejected(ReplaySelectionError),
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
        Ok(Self {
            source: ReplaySource::Mcap { path },
        })
    }

    pub fn from_derived(derived: PathBuf, evidence: PathBuf) -> Result<Self, ReplaySelectionError> {
        if !derived_output_is_published(&derived) {
            return Err(ReplaySelectionError::RawEvt3Derivation {
                path: evidence,
                message: "the derived MCAP is incomplete".into(),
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplaySelectionError {
    NoFiles,
    MultipleFiles(usize),
    UnsupportedFile(PathBuf),
    MissingFile(PathBuf),
    NotRegularFile(PathBuf),
    InvalidMcap(PathBuf),
    NoRecordingLoaded,
    NotRawEvidence(PathBuf),
    RawEvt3Derivation { path: PathBuf, message: String },
    Metadata { path: PathBuf, message: String },
}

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
            Self::RawEvt3Derivation { path, message } => write!(
                formatter,
                "Could not derive an MCAP from raw EVT3 evidence {}: {message}. The raw file is unchanged.",
                path.display()
            ),
            Self::Metadata { path, message } => write!(
                formatter,
                "Could not read {}: {message}. Check that the file is readable.",
                path.display()
            ),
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
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .map(|home| home.join("Library/Caches").join(DERIVED_CACHE_DIRECTORY))
        .unwrap_or_else(|| std::env::temp_dir().join("prophesee-capture-derived"))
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
    fs::read_dir(directory)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("mcap"))
                && derived_output_is_published(path)
                && ReplayRequest::validate(path.clone()).is_ok()
        })
}

fn derivation_error(raw: &Path, message: impl Into<String>) -> ReplaySelectionError {
    ReplaySelectionError::RawEvt3Derivation {
        path: raw.to_path_buf(),
        message: message.into(),
    }
}

fn derive_raw_evt3(raw: PathBuf) -> Result<ReplayRequest, ReplaySelectionError> {
    let metadata = fs::metadata(&raw).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            ReplaySelectionError::MissingFile(raw.clone())
        } else {
            ReplaySelectionError::Metadata {
                path: raw.clone(),
                message: error.to_string(),
            }
        }
    })?;
    if !metadata.is_file() {
        return Err(ReplaySelectionError::NotRegularFile(raw));
    }
    let directory = derived_cache_directory();
    fs::create_dir_all(&directory)
        .map_err(|error| derivation_error(&raw, format!("cannot create cache: {error}")))?;
    let sha256 = source_sha256_hex(&raw)
        .map_err(|error| derivation_error(&raw, format!("cannot hash container: {error}")))?;
    let hash_directory = directory
        .join(&sha256)
        .join(derivation_cache_fingerprint(&DerivationOptions::default()));
    fs::create_dir_all(&hash_directory).map_err(|error| {
        derivation_error(&raw, format!("cannot create cache directory: {error}"))
    })?;
    let stem = raw
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.is_empty())
        .unwrap_or("recording");
    let final_path = hash_directory.join(format!("{stem}.mcap"));
    if let Ok(request) = ReplayRequest::from_derived(final_path.clone(), raw.clone()) {
        return Ok(request);
    }
    if let Some(cached) = cached_mcap(&hash_directory)
        && cached != final_path
        && !final_path.exists()
        && fs::rename(&cached, &final_path).is_ok()
        && let Ok(request) = ReplayRequest::from_derived(final_path.clone(), raw.clone())
    {
        return Ok(request);
    }
    let temporary = unique_derived_path(&hash_directory);
    let report = derive_raw_evt3_container(&raw, &temporary, &DerivationOptions::default())
        .map_err(|error| derivation_error(&raw, error.to_string()))?;
    if report.container_sha256 != sha256 {
        let _ = fs::remove_file(&temporary);
        return Err(derivation_error(
            &raw,
            "raw EVT3 container changed while it was being read",
        ));
    }
    if let Ok(request) = ReplayRequest::from_derived(final_path.clone(), raw.clone()) {
        let _ = fs::remove_file(&temporary);
        return Ok(request);
    }
    if fs::rename(&temporary, &final_path).is_err() {
        if let Ok(request) = ReplayRequest::from_derived(final_path, raw.clone()) {
            let _ = fs::remove_file(&temporary);
            return Ok(request);
        }
        return ReplayRequest::from_derived(temporary, raw.clone());
    }
    let temporary_sidecar = checkpoint_sidecar_path(&temporary);
    if temporary_sidecar.is_file() {
        let _ = fs::rename(&temporary_sidecar, checkpoint_sidecar_path(&final_path));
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
