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

const MCAP_MAGIC: &[u8; 8] = b"\x89MCAP0\r\n";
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayCompletion {
    NaturalEnd,
    OperatorStop,
    Failure,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SensorTimeRange {
    pub start_us: u64,
    pub end_us_exclusive: u128,
}

impl SensorTimeRange {
    pub fn new(start_us: u64, end_us_exclusive: u128) -> Result<Self, PlaybackSelectionError> {
        if end_us_exclusive > SENSOR_TIME_END_EXCLUSIVE_MAX
            || end_us_exclusive <= u128::from(start_us)
        {
            return Err(PlaybackSelectionError::EmptyRange {
                start_us,
                end_us_exclusive,
            });
        }
        Ok(Self {
            start_us,
            end_us_exclusive,
        })
    }
}

const SENSOR_TIME_END_EXCLUSIVE_MAX: u128 = 1_u128 << 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlaybackSelection {
    #[default]
    Empty,
    InPoint {
        in_point_us: u64,
    },
    OutPointExclusive {
        out_point_us_exclusive: u128,
    },
    Committed(SensorTimeRange),
}

impl PlaybackSelection {
    pub fn from_endpoints(
        in_point_us: Option<u64>,
        out_point_us_exclusive: Option<u128>,
    ) -> Result<Self, PlaybackSelectionError> {
        match (in_point_us, out_point_us_exclusive) {
            (Some(in_point_us), Some(out_point_us_exclusive)) => Ok(Self::Committed(
                SensorTimeRange::new(in_point_us, out_point_us_exclusive)?,
            )),
            (Some(in_point_us), None) => Ok(Self::InPoint { in_point_us }),
            (None, Some(out_point_us_exclusive)) => Ok(Self::OutPointExclusive {
                out_point_us_exclusive,
            }),
            (None, None) => Ok(Self::Empty),
        }
    }

    pub fn committed(self) -> Option<SensorTimeRange> {
        match self {
            Self::Committed(range) => Some(range),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaybackSelectionError {
    EmptyRange {
        start_us: u64,
        end_us_exclusive: u128,
    },
}

impl fmt::Display for PlaybackSelectionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyRange { .. } => write!(
                formatter,
                "The playback in point must come before the exclusive out point."
            ),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ReplaySelection {
    #[default]
    Empty,
    Loaded {
        request: ReplayRequest,
        looping: bool,
        playback: PlaybackSelection,
    },
}

impl ReplaySelection {
    pub fn load(&mut self, request: ReplayRequest) {
        let looping = self.looping();
        let playback = match self {
            Self::Loaded {
                request: current,
                playback,
                ..
            } if *current == request => *playback,
            _ => PlaybackSelection::Empty,
        };
        *self = Self::Loaded {
            request,
            looping,
            playback,
        };
    }

    pub fn request(&self) -> Option<&ReplayRequest> {
        match self {
            Self::Empty => None,
            Self::Loaded { request, .. } => Some(request),
        }
    }

    pub fn path(&self) -> Option<&Path> {
        self.request().map(ReplayRequest::path)
    }

    pub fn display_path(&self) -> Option<&Path> {
        self.request().map(ReplayRequest::display_path)
    }

    pub fn source_kind(&self) -> Option<ReplaySourceKind> {
        self.request().map(ReplayRequest::source_kind)
    }

    pub fn evidence_path(&self) -> Option<&Path> {
        self.request().and_then(ReplayRequest::evidence_path)
    }

    pub fn relocate_source(&mut self, new_source: PathBuf) -> Result<(), ReplaySelectionError> {
        let Self::Loaded { request, .. } = self else {
            return Err(ReplaySelectionError::NoRecordingLoaded);
        };
        request.relocate_evidence(new_source)
    }

    pub fn is_loaded(&self) -> bool {
        matches!(self, Self::Loaded { .. })
    }

    pub fn looping(&self) -> bool {
        matches!(self, Self::Loaded { looping: true, .. })
    }

    pub fn set_looping(&mut self, looping: bool) {
        if let Self::Loaded {
            looping: current, ..
        } = self
        {
            *current = looping;
        }
    }

    pub fn toggle_looping(&mut self) -> bool {
        let looping = !self.looping();
        self.set_looping(looping);
        looping
    }

    pub fn playback_selection(&self) -> PlaybackSelection {
        match self {
            Self::Loaded { playback, .. } => *playback,
            Self::Empty => PlaybackSelection::Empty,
        }
    }

    pub fn set_playback_selection(&mut self, selection: PlaybackSelection) {
        if let Self::Loaded { playback, .. } = self {
            *playback = selection;
        }
    }

    pub fn restart_request(&self) -> Option<ReplayRequest> {
        self.request().cloned()
    }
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

#[cfg(test)]
mod tests {
    use super::{
        MCAP_MAGIC, PickerOutcome, ReplayRequest, ReplaySelection, ReplaySelectionError,
        ReplaySourceKind, classify_prompt_selection,
    };
    use native_raw_evt3::{
        HostReceipt, RawEvt3PoolConfig, RawEvt3Spec, RawEvt3Writer, SensorGeometry, SourceIdentity,
        SourceKind, SourceModel,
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

        fn raw_evt3(&self, name: &str, complete: bool) -> PathBuf {
            let path = self.0.join(name);
            let spec = RawEvt3Spec::new(
                SourceIdentity::new(
                    SourceKind::Camera,
                    SourceModel::PropheseeEvk4,
                    "Prophesee EVK4",
                    "00000001",
                )
                .unwrap(),
                SensorGeometry::new(1280, 720).unwrap(),
                1,
                [0x11; 16],
            );
            let writer = RawEvt3Writer::create(&path, spec, RawEvt3PoolConfig::default()).unwrap();
            let payload: Vec<u8> = [0x6005u16, 0x0009, 0x2811, 0x2012, 0xA301, 0xA500]
                .iter()
                .flat_map(|word| word.to_le_bytes())
                .collect();
            writer
                .admit_block(
                    HostReceipt {
                        unix_ns: 1_000,
                        monotonic_ns: 2_000,
                    },
                    &payload,
                )
                .unwrap();
            if !complete {
                writer.cancel();
            }
            let _ = writer.finish();
            path
        }
    }

    impl Drop for TemporaryDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn prompt_without_selection_is_cancelled() {
        assert_eq!(classify_prompt_selection(None), PickerOutcome::Cancelled);
        assert_eq!(
            classify_prompt_selection(Some(Vec::new())),
            PickerOutcome::Rejected(ReplaySelectionError::NoFiles)
        );
    }

    #[test]
    fn prompt_selection_preserves_unicode_spaces_in_full_path() {
        let root = TemporaryDirectory::new("配置 with spaces");
        let selected = root.mcap("事件 数据.MCAP");
        let PickerOutcome::Selected(request) =
            classify_prompt_selection(Some(vec![selected.clone()]))
        else {
            panic!("valid MCAP path was not admitted")
        };
        assert_eq!(request.path(), selected);
    }

    #[test]
    fn prompt_selection_rejects_multiple_paths() {
        let root = TemporaryDirectory::new("multiple");
        let first = root.mcap("first.mcap");
        let second = root.mcap("second.mcap");
        assert_eq!(
            classify_prompt_selection(Some(vec![first, second])),
            PickerOutcome::Rejected(ReplaySelectionError::MultipleFiles(2))
        );
    }

    #[test]
    fn prompt_selection_rejects_files_that_are_not_valid_mcap() {
        let root = TemporaryDirectory::new("prompt-admission");
        let unsupported = root.0.join("capture.mov");
        assert_eq!(
            classify_prompt_selection(Some(vec![unsupported.clone()])),
            PickerOutcome::Rejected(ReplaySelectionError::UnsupportedFile(unsupported))
        );
        let invalid = root.0.join("not-mcap.mcap");
        fs::write(&invalid, b"not an MCAP").unwrap();
        assert_eq!(
            classify_prompt_selection(Some(vec![invalid.clone()])),
            PickerOutcome::Rejected(ReplaySelectionError::InvalidMcap(invalid))
        );
    }

    #[test]
    fn completion_keeps_the_loaded_recording_and_restart_request() {
        let root = TemporaryDirectory::new("natural-eof");
        let path = root.mcap("trial.mcap");
        let request = ReplayRequest::validate(path.clone()).unwrap();
        let mut selection = ReplaySelection::Empty;
        selection.load(request.clone());
        assert!(selection.is_loaded());
        assert!(!selection.looping());
        assert_eq!(selection.path(), Some(path.as_path()));
        assert_eq!(selection.restart_request(), Some(request));
    }

    #[test]
    fn loop_selection_persists_with_the_recording_and_reports_its_range() {
        let root = TemporaryDirectory::new("loop");
        let path = root.mcap("looped.mcap");
        let request = ReplayRequest::validate(path.clone()).unwrap();
        let mut selection = ReplaySelection::Empty;
        selection.load(request.clone());
        assert!(selection.toggle_looping());
        let range = super::SensorTimeRange::new(250, 750).unwrap();
        selection.set_playback_selection(super::PlaybackSelection::Committed(range));
        selection.load(request);
        assert!(selection.looping());
        assert_eq!(selection.playback_selection().committed(), Some(range));
        assert_eq!(
            selection.playback_selection(),
            super::PlaybackSelection::Committed(range)
        );
        assert_eq!(selection.path(), Some(path.as_path()));
    }

    #[test]
    fn playback_selection_tracks_drafts_and_commits_only_complete_ranges() {
        use super::{PlaybackSelection, PlaybackSelectionError, SensorTimeRange};

        let in_only = PlaybackSelection::from_endpoints(Some(250), None).unwrap();
        assert_eq!(in_only, PlaybackSelection::InPoint { in_point_us: 250 });
        assert_eq!(in_only.committed(), None);

        let out_only = PlaybackSelection::from_endpoints(None, Some(750)).unwrap();
        assert_eq!(
            out_only,
            PlaybackSelection::OutPointExclusive {
                out_point_us_exclusive: 750
            }
        );
        assert_eq!(out_only.committed(), None);

        let committed = PlaybackSelection::from_endpoints(Some(250), Some(750)).unwrap();
        assert_eq!(
            committed.committed(),
            Some(SensorTimeRange::new(250, 750).unwrap())
        );
        assert_eq!(
            PlaybackSelection::from_endpoints(Some(250), None),
            Ok(in_only)
        );
        assert_eq!(
            PlaybackSelection::from_endpoints(None, Some(750)),
            Ok(out_only)
        );
        assert_eq!(
            PlaybackSelection::from_endpoints(None, None),
            Ok(PlaybackSelection::Empty)
        );
        assert_eq!(
            PlaybackSelection::from_endpoints(Some(750), Some(250)),
            Err(PlaybackSelectionError::EmptyRange {
                start_us: 750,
                end_us_exclusive: 250,
            })
        );
        assert_eq!(
            PlaybackSelection::from_endpoints(Some(250), Some(250)),
            Err(PlaybackSelectionError::EmptyRange {
                start_us: 250,
                end_us_exclusive: 250,
            })
        );
        assert!(SensorTimeRange::new(250, (1_u128 << 64) + 1).is_err());
        assert_eq!(
            SensorTimeRange::new(250, 1_u128 << 64)
                .unwrap()
                .end_us_exclusive,
            1_u128 << 64
        );
    }

    #[test]
    fn restart_preserves_the_loaded_path_and_loop_preference() {
        let root = TemporaryDirectory::new("restart");
        let path = root.mcap("restart.mcap");
        let request = ReplayRequest::validate(path.clone()).unwrap();
        let mut selection = ReplaySelection::Empty;
        selection.load(request.clone());
        selection.set_looping(true);
        selection.load(request.clone());
        assert!(selection.looping());
        assert_eq!(selection.restart_request().unwrap().path(), path);
        selection.set_looping(false);
        assert!(selection.is_loaded());
    }

    #[test]
    fn only_single_regular_mcap_files_with_mcap_signature_are_admitted() {
        let root = TemporaryDirectory::new("admission");
        let valid = root.mcap("capture.MCAP");
        let request = ReplayRequest::from_external_paths(std::slice::from_ref(&valid)).unwrap();
        assert_eq!(request.path(), valid);
        assert_eq!(request.source_kind(), ReplaySourceKind::Mcap);
        assert_eq!(request.evidence_path(), None);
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
    }

    #[test]
    fn opening_a_complete_raw_evt3_recording_derives_a_replayable_mcap() {
        let root = TemporaryDirectory::new("raw-evt3");
        let raw = root.raw_evt3("trial.evt3", true);
        let sibling = root.0.join("trial.mcap");
        fs::write(&sibling, MCAP_MAGIC).unwrap();
        let PickerOutcome::Selected(request) = classify_prompt_selection(Some(vec![raw.clone()]))
        else {
            panic!("complete raw EVT3 was not admitted")
        };
        let derived = request.path().to_path_buf();
        assert_ne!(derived, sibling, "unrelated sibling MCAP was reused");
        assert!(derived.is_file());
        assert_eq!(request.source_kind(), ReplaySourceKind::RawEvt3);
        assert_eq!(request.evidence_path(), Some(raw.as_path()));
        assert_eq!(request.display_path(), raw.as_path());
        assert_ne!(request.path(), raw.as_path());
        assert_eq!(
            &fs::read(request.path()).unwrap()[..MCAP_MAGIC.len()],
            MCAP_MAGIC
        );
        assert!(raw.is_file());

        let PickerOutcome::Selected(again) = classify_prompt_selection(Some(vec![raw.clone()]))
        else {
            panic!("existing derived MCAP was not reused")
        };
        assert_eq!(again.path(), request.path());
        assert_eq!(again.evidence_path(), Some(raw.as_path()));

        let sidecar = prophesee_events::raw_evt3::checkpoint_sidecar_path(&derived);
        let marker = prophesee_events::raw_evt3::incomplete_marker_path(&derived);
        fs::write(&marker, b"incomplete").unwrap();
        assert!(ReplayRequest::from_derived(derived.clone(), raw.clone()).is_err());
        fs::remove_file(&marker).unwrap();
        let _ = fs::remove_file(&derived);
        let _ = fs::remove_file(sidecar);
    }

    #[test]
    fn raw_evidence_relocation_preserves_the_replay_cache_path() {
        let root = TemporaryDirectory::new("relocate-evidence");
        let derived = root.mcap("cache.mcap");
        let evidence = root.0.join("trial.evt3");
        let renamed = root.0.join("renamed.evt3");
        let mut request = ReplayRequest::from_derived(derived.clone(), evidence).unwrap();
        request.relocate_evidence(renamed.clone()).unwrap();
        assert_eq!(request.path(), derived);
        assert_eq!(request.display_path(), renamed);
        assert_eq!(request.evidence_path(), Some(renamed.as_path()));

        let normal = root.mcap("normal.mcap");
        let mut normal = ReplayRequest::validate(normal).unwrap();
        let normal_path = normal.display_path().to_path_buf();
        assert_eq!(
            normal.relocate_evidence(renamed.clone()),
            Err(ReplaySelectionError::NotRawEvidence(normal_path))
        );
    }

    #[test]
    fn opening_an_incomplete_raw_evt3_recording_is_rejected() {
        let root = TemporaryDirectory::new("raw-evt3-incomplete");
        let raw = root.raw_evt3("incomplete.evt3", false);
        let PickerOutcome::Rejected(ReplaySelectionError::RawEvt3Derivation { path, message }) =
            classify_prompt_selection(Some(vec![raw.clone()]))
        else {
            panic!("incomplete raw EVT3 was not rejected")
        };
        assert_eq!(path, raw);
        assert!(message.contains("incomplete"));
        assert!(!root.0.join("incomplete.mcap").exists());
    }
}
