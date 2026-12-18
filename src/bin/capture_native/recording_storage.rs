use std::{
    collections::BTreeMap,
    fmt, fs, io,
    path::{Component, Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use native_acquisition::{
    McapStorageReceipt, RawBlockReceipt, RawEvidenceDerivationError, RawStorageAbort,
    RawStorageReceipt, RecordingStorage, RecordingStorageError, RecordingStorageFailure,
    RecordingStorageHandle, RecordingStorageOperation, RecordingStorageRequest,
    RecordingStorageSourceError,
};
use native_camera::NativeEvt3State;
use native_piezo::{PiezoSpoolError, PiezoSpoolWriter};
use native_raw_evt3::{
    AttachmentKind, Evt3InitialState, HostReceipt, ManifestEntry, RawEvt3Attachment,
    RawEvt3Outcome, RawEvt3PoolConfig, RawEvt3Spec, RawEvt3Writer, SensorClockStartMicros,
    SensorGeometry, SourceIdentity, SourceKind, SourceModel,
};
use native_recording::NativeRecorder;
use native_stream_types::{NativeBatch, NativeDeviceInfo, NativeRecordingConfiguration, PiezoBatch};
use prophesee_events::raw_evt3::{
    DerivationOptions, checkpoint_sidecar_path, derive_raw_evt3_container_with_piezo,
};
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RawEvidencePathError {
    DestinationUsesEvidenceExtension,
    PathCollision,
}

impl fmt::Display for RawEvidencePathError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DestinationUsesEvidenceExtension => formatter.write_str(
                "the recording destination already uses the raw EVT3 evidence extension; choose an MCAP destination",
            ),
            Self::PathCollision => formatter.write_str(
                "the raw EVT3 evidence path collides with the recording destination",
            ),
        }
    }
}

impl std::error::Error for RawEvidencePathError {}

pub(super) fn raw_evidence_path(recording_path: &Path) -> Result<PathBuf, RawEvidencePathError> {
    if recording_path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("evt3"))
    {
        return Err(RawEvidencePathError::DestinationUsesEvidenceExtension);
    }
    let raw_path = recording_path.with_extension("evt3");
    if raw_path == recording_path {
        return Err(RawEvidencePathError::PathCollision);
    }
    Ok(raw_path)
}

#[derive(Debug)]
pub(super) enum RecordingDestinationError {
    ExtensionNotMcap,
    AlreadyExists { path: PathBuf },
    Inspect { path: PathBuf, source: io::Error },
}

impl fmt::Display for RecordingDestinationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ExtensionNotMcap => {
                formatter.write_str("the recording destination must use the .mcap extension")
            }
            Self::AlreadyExists { path } => write!(
                formatter,
                "recording destination already exists and will not be overwritten: {}",
                path.display()
            ),
            Self::Inspect { path, source } => write!(
                formatter,
                "could not inspect the recording destination {}: {source}",
                path.display()
            ),
        }
    }
}

impl std::error::Error for RecordingDestinationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Inspect { source, .. } => Some(source),
            Self::ExtensionNotMcap | Self::AlreadyExists { .. } => None,
        }
    }
}

pub(super) fn validate_recording_destination(
    recording_path: &Path,
) -> Result<(), RecordingDestinationError> {
    if !recording_path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("mcap"))
    {
        return Err(RecordingDestinationError::ExtensionNotMcap);
    }
    match fs::symlink_metadata(recording_path) {
        Ok(_) => Err(RecordingDestinationError::AlreadyExists {
            path: recording_path.to_path_buf(),
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(RecordingDestinationError::Inspect {
            path: recording_path.to_path_buf(),
            source,
        }),
    }
}

#[derive(Debug)]
pub(super) enum RawDestinationError {
    AlreadyExists { path: PathBuf },
    Inspect { path: PathBuf, source: io::Error },
}

impl fmt::Display for RawDestinationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyExists { path } => write!(
                formatter,
                "raw EVT3 evidence already exists and will not be overwritten: {}",
                path.display()
            ),
            Self::Inspect { path, source } => write!(
                formatter,
                "could not inspect the raw EVT3 evidence destination {}: {source}",
                path.display()
            ),
        }
    }
}

impl std::error::Error for RawDestinationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Inspect { source, .. } => Some(source),
            Self::AlreadyExists { .. } => None,
        }
    }
}

pub(super) fn validate_raw_destination(raw_path: &Path) -> Result<(), RawDestinationError> {
    match fs::symlink_metadata(raw_path) {
        Ok(_) => Err(RawDestinationError::AlreadyExists {
            path: raw_path.to_path_buf(),
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(RawDestinationError::Inspect {
            path: raw_path.to_path_buf(),
            source,
        }),
    }
}

#[derive(Debug)]
pub(super) enum RawSpecError {
    Path(RawEvidencePathError),
    ClockBeforeUnix { source: std::time::SystemTimeError },
    ClockRange,
    ClockEpoch,
    Raw(native_raw_evt3::RawEvt3Error),
    ManifestValueTooLong { key: String },
    UnsupportedAttachment { name: String },
}

impl fmt::Display for RawSpecError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Path(source) => fmt::Display::fmt(source, formatter),
            Self::ClockBeforeUnix { source } => write!(
                formatter,
                "system clock is before the UNIX epoch; raw evidence timestamps are unavailable: {source}"
            ),
            Self::ClockRange => formatter.write_str(
                "system clock exceeds the raw evidence timestamp range; raw evidence timestamps are unavailable",
            ),
            Self::ClockEpoch => formatter.write_str(
                "system clock returned the UNIX epoch; raw evidence timestamps are unavailable",
            ),
            Self::Raw(source) => fmt::Display::fmt(source, formatter),
            Self::ManifestValueTooLong { key } => write!(
                formatter,
                "recording configuration metadata {key:?} exceeds the raw EVT3 manifest value bound"
            ),
            Self::UnsupportedAttachment { name } => write!(
                formatter,
                "recording configuration attachment {name:?} has no raw EVT3 evidence kind"
            ),
        }
    }
}

impl std::error::Error for RawSpecError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Path(source) => std::error::Error::source(source),
            Self::ClockBeforeUnix { source } => Some(source),
            Self::Raw(source) => std::error::Error::source(source),
            Self::ClockRange
            | Self::ClockEpoch
            | Self::ManifestValueTooLong { .. }
            | Self::UnsupportedAttachment { .. } => None,
        }
    }
}

impl From<RawEvidencePathError> for RawSpecError {
    fn from(source: RawEvidencePathError) -> Self {
        Self::Path(source)
    }
}

impl From<native_raw_evt3::RawEvt3Error> for RawSpecError {
    fn from(source: native_raw_evt3::RawEvt3Error) -> Self {
        Self::Raw(source)
    }
}

pub(super) struct RawSpecRequest<'a> {
    pub(super) recording_path: &'a Path,
    pub(super) info: &'a NativeDeviceInfo,
    pub(super) model: &'a str,
    pub(super) configuration: &'a NativeRecordingConfiguration,
    pub(super) evt3_state: Option<NativeEvt3State>,
}

fn unix_time_ns_for_spec() -> Result<u64, RawSpecError> {
    let duration = match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(duration) => duration,
        Err(source) => return Err(RawSpecError::ClockBeforeUnix { source }),
    };
    let timestamp = match u64::try_from(duration.as_nanos()) {
        Ok(timestamp) => timestamp,
        Err(_) => return Err(RawSpecError::ClockRange),
    };
    if timestamp == 0 {
        return Err(RawSpecError::ClockEpoch);
    }
    Ok(timestamp)
}

fn raw_session_id(raw_path: &Path, created_unix_ns: u64, info: &NativeDeviceInfo) -> [u8; 16] {
    static RAW_SESSION_SEQUENCE: AtomicU64 = AtomicU64::new(1);
    let sequence = RAW_SESSION_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let mut digest = Sha256::new();
    digest.update(b"prophesee-capture-raw-evt3-session-v1");
    digest.update(info.name.as_bytes());
    digest.update([0]);
    digest.update(info.serial.as_bytes());
    digest.update([0]);
    digest.update(raw_path.as_os_str().as_encoded_bytes());
    digest.update(created_unix_ns.to_le_bytes());
    digest.update(std::process::id().to_le_bytes());
    digest.update(sequence.to_le_bytes());
    let digest = digest.finalize();
    let mut session = [0_u8; 16];
    for (slot, byte) in session.iter_mut().zip(digest.as_slice().iter().take(16)) {
        *slot = *byte;
    }
    let all_zero = session.iter().all(|byte| *byte == 0);
    if all_zero && let Some(first) = session.first_mut() {
        *first = 1;
    }
    session
}

fn raw_source_model(model: &str) -> SourceModel {
    match model {
        "prophesee_evk4" => SourceModel::PropheseeEvk4,
        "prophesee_evk3_hd" => SourceModel::PropheseeEvk3Hd,
        _ => SourceModel::Unknown,
    }
}

fn raw_manifest_entries(
    configuration: &NativeRecordingConfiguration,
) -> Result<Vec<ManifestEntry>, RawSpecError> {
    let mut entries = Vec::with_capacity(configuration.metadata.len());
    for (key, value) in &configuration.metadata {
        let value = if value.is_empty() {
            if key.starts_with(native_stream_types::recording_context::CONTEXT_METADATA_PREFIX) {
                native_raw_evt3::EMPTY_MANIFEST_VALUE.to_owned()
            } else {
                continue;
            }
        } else {
            value.clone()
        };
        if value.len() > 4096 {
            return Err(RawSpecError::ManifestValueTooLong { key: key.clone() });
        }
        entries.push(ManifestEntry::new(key.clone(), value));
    }
    Ok(entries)
}

fn raw_attachments(
    configuration: &NativeRecordingConfiguration,
) -> Result<Vec<RawEvt3Attachment>, RawSpecError> {
    let mut attachments = Vec::with_capacity(configuration.attachments.len());
    for (name, _media_type, payload) in &configuration.attachments {
        let kind = match name.as_str() {
            "configuration-state.pcapmsg" => AttachmentKind::ConfigurationState,
            "device-capabilities.pcapmsg" => AttachmentKind::DeviceCapabilities,
            _ => {
                return Err(RawSpecError::UnsupportedAttachment { name: name.clone() });
            }
        };
        attachments.push(RawEvt3Attachment::new(kind, name.clone(), payload.clone()));
    }
    Ok(attachments)
}

pub(super) fn raw_evt3_initial_state(
    state: Option<NativeEvt3State>,
) -> (Option<SensorClockStartMicros>, Option<Evt3InitialState>) {
    let Some(state) = state else {
        return (None, None);
    };
    (
        SensorClockStartMicros::new(state.sensor_time_us),
        Some(Evt3InitialState {
            sensor_time_us: state.sensor_time_us,
            overflows: state.overflows,
            previous_msb_t: state.previous_msb_t,
            previous_lsb_t: state.previous_lsb_t,
            x: state.x,
            y: state.y,
            polarity_on: state.polarity_on,
        }),
    )
}

pub(super) fn build_raw_evt3_spec(
    request: RawSpecRequest<'_>,
) -> Result<(PathBuf, RawEvt3Spec), RawSpecError> {
    let raw_path = raw_evidence_path(request.recording_path)?;
    let created_unix_ns = unix_time_ns_for_spec()?;
    let source = SourceIdentity::new(
        SourceKind::Camera,
        raw_source_model(request.model),
        request.info.name.clone(),
        request.info.serial.clone(),
    )?;
    let geometry = SensorGeometry::new(request.info.width, request.info.height)?;
    let (sensor_clock_start, evt3_initial_state) = raw_evt3_initial_state(request.evt3_state);
    let spec = RawEvt3Spec::new(
        source,
        geometry,
        created_unix_ns,
        raw_session_id(&raw_path, created_unix_ns, request.info),
    )
    .with_sensor_clock_start(sensor_clock_start)
    .with_evt3_initial_state(evt3_initial_state)
    .with_manifest_entries(raw_manifest_entries(request.configuration)?)
    .with_attachments(raw_attachments(request.configuration)?);
    Ok((raw_path, spec))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StoragePathError {
    Empty,
    ParentComponent,
    RawEvidencePath(RawEvidencePathError),
}

impl fmt::Display for StoragePathError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => formatter.write_str("recording path is empty"),
            Self::ParentComponent => {
                formatter.write_str("recording path contains a parent-directory component")
            }
            Self::RawEvidencePath(source) => fmt::Display::fmt(source, formatter),
        }
    }
}

impl std::error::Error for StoragePathError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::RawEvidencePath(source) => Some(source),
            Self::Empty | Self::ParentComponent => None,
        }
    }
}

impl From<RawEvidencePathError> for StoragePathError {
    fn from(source: RawEvidencePathError) -> Self {
        Self::RawEvidencePath(source)
    }
}

fn parse_storage_path(
    value: &str,
    operation: RecordingStorageOperation,
) -> Result<PathBuf, RecordingStorageError> {
    if value.is_empty() {
        return Err(invalid_path_error(operation, value, StoragePathError::Empty));
    }
    let path = PathBuf::from(value);
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(invalid_path_error(
            operation,
            value,
            StoragePathError::ParentComponent,
        ));
    }
    Ok(path)
}

fn invalid_path_error(
    operation: RecordingStorageOperation,
    path: &str,
    source: StoragePathError,
) -> RecordingStorageError {
    RecordingStorageError::new(
        operation,
        RecordingStorageFailure::InvalidPath {
            path: path.to_owned(),
            source: RecordingStorageSourceError::new(source),
        },
    )
}

#[derive(Debug)]
pub(super) enum PiezoSpoolRemovalError {
    Inspect { path: PathBuf, source: io::Error },
    Spool(PiezoSpoolError),
}

impl fmt::Display for PiezoSpoolRemovalError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Inspect { path, source } => write!(
                formatter,
                "cannot inspect piezo spool {}: {source}",
                path.display()
            ),
            Self::Spool(source) => fmt::Display::fmt(source, formatter),
        }
    }
}

impl std::error::Error for PiezoSpoolRemovalError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Inspect { source, .. } => Some(source),
            Self::Spool(source) => std::error::Error::source(source),
        }
    }
}

impl From<PiezoSpoolError> for PiezoSpoolRemovalError {
    fn from(source: PiezoSpoolError) -> Self {
        Self::Spool(source)
    }
}

fn remove_piezo_spool_file(recording_path: &Path) -> Result<(), PiezoSpoolRemovalError> {
    let path = native_piezo::spool_path(recording_path);
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(PiezoSpoolRemovalError::Inspect { path, source }),
        Ok(_) => {
            let writer = PiezoSpoolWriter::open(recording_path)?;
            writer.discard()?;
            Ok(())
        }
    }
}

#[derive(Debug)]
pub(super) enum ProductionStorageStateError {
    RawRecordingStillOpen,
}

impl fmt::Display for ProductionStorageStateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RawRecordingStillOpen => formatter.write_str(
                "raw EVT3 evidence is still open and must be finalized before deriving the MCAP",
            ),
        }
    }
}

impl std::error::Error for ProductionStorageStateError {}

fn finalization_error<E>(
    operation: RecordingStorageOperation,
    source: E,
) -> RecordingStorageError
where
    E: std::error::Error + Send + Sync + 'static,
{
    RecordingStorageError::new(
        operation,
        RecordingStorageFailure::Finalization {
            source: RecordingStorageSourceError::new(source),
        },
    )
}

fn storage_error<E>(operation: RecordingStorageOperation, source: E) -> RecordingStorageError
where
    E: std::error::Error + Send + Sync + 'static,
{
    RecordingStorageError::new(
        operation,
        RecordingStorageFailure::Storage {
            source: RecordingStorageSourceError::new(source),
        },
    )
}

fn raw_derivation_error(source: RawEvidenceDerivationError) -> RecordingStorageError {
    RecordingStorageError::new(
        RecordingStorageOperation::DeriveMcapFromRaw,
        RecordingStorageFailure::RawDerivation { source },
    )
}

struct StoredRecording {
    recording_path: PathBuf,
    raw_path: PathBuf,
    raw: Option<RawEvt3Writer>,
    mcap: Option<NativeRecorder>,
    piezo_spool: Option<PiezoSpoolWriter>,
    raw_blocks_admitted: u64,
    raw_blocks_written: u64,
    raw_bytes_written: u64,
    marked_incomplete: Option<String>,
}

pub(super) struct ProductionRecordingStorage {
    next_handle: u64,
    recordings: BTreeMap<u64, StoredRecording>,
}

impl ProductionRecordingStorage {
    pub(super) const fn new() -> Self {
        Self {
            next_handle: 1,
            recordings: BTreeMap::new(),
        }
    }

    fn allocation_handle(&mut self) -> RecordingStorageHandle {
        let handle = RecordingStorageHandle::new(self.next_handle);
        self.next_handle = self.next_handle.saturating_add(1);
        handle
    }

    fn recording_mut(
        &mut self,
        handle: RecordingStorageHandle,
        operation: RecordingStorageOperation,
    ) -> Result<&mut StoredRecording, RecordingStorageError> {
        self.recordings.get_mut(&handle.raw()).ok_or_else(|| {
            RecordingStorageError::new(
                operation,
                RecordingStorageFailure::UnknownHandle { handle },
            )
        })
    }

    fn register_recovery_handle(
        &mut self,
        recording_path: &Path,
        raw_path: &Path,
    ) -> Result<RecordingStorageHandle, RecordingStorageError> {
        let recording_path_text = recording_path.to_string_lossy().into_owned();
        let expected_raw_path = raw_evidence_path(recording_path).map_err(|source| {
            RecordingStorageError::new(
                RecordingStorageOperation::DeriveMcapFromRaw,
                RecordingStorageFailure::InvalidPath {
                    path: recording_path_text.clone(),
                    source: RecordingStorageSourceError::new(source),
                },
            )
        })?;
        let expected_raw_text = expected_raw_path.to_string_lossy().into_owned();
        let raw_path_text = raw_path.to_string_lossy().into_owned();
        if raw_path_text != expected_raw_text {
            return Err(RecordingStorageError::new(
                RecordingStorageOperation::DeriveMcapFromRaw,
                RecordingStorageFailure::RawPathMismatch {
                    expected: expected_raw_text,
                    actual: raw_path_text,
                },
            ));
        }
        let handle = self.allocation_handle();
        self.recordings.insert(
            handle.raw(),
            StoredRecording {
                recording_path: recording_path.to_path_buf(),
                raw_path: raw_path.to_path_buf(),
                raw: None,
                mcap: None,
                piezo_spool: None,
                raw_blocks_admitted: 0,
                raw_blocks_written: 0,
                raw_bytes_written: 0,
                marked_incomplete: None,
            },
        );
        Ok(handle)
    }

    fn derive_record(
        record: &mut StoredRecording,
        completed_unix_ns: u64,
    ) -> Result<McapStorageReceipt, RecordingStorageError> {
        if completed_unix_ns == 0 {
            return Err(raw_derivation_error(
                RawEvidenceDerivationError::CompletionTimestampZero,
            ));
        }
        if record.mcap.is_some() {
            return Err(raw_derivation_error(
                RawEvidenceDerivationError::McapStillOpen,
            ));
        }
        if record.raw.is_some() {
            return Err(finalization_error(
                RecordingStorageOperation::DeriveMcapFromRaw,
                ProductionStorageStateError::RawRecordingStillOpen,
            ));
        }
        let recording_path_text = record.recording_path.to_string_lossy().into_owned();
        let expected_raw = match raw_evidence_path(&record.recording_path) {
            Ok(path) => path,
            Err(source) => {
                return Err(invalid_path_error(
                    RecordingStorageOperation::DeriveMcapFromRaw,
                    &recording_path_text,
                    StoragePathError::RawEvidencePath(source),
                ));
            }
        };
        if expected_raw != record.raw_path {
            return Err(RecordingStorageError::new(
                RecordingStorageOperation::DeriveMcapFromRaw,
                RecordingStorageFailure::RawPathMismatch {
                    expected: expected_raw.to_string_lossy().into_owned(),
                    actual: record.raw_path.to_string_lossy().into_owned(),
                },
            ));
        }
        let spool_path = native_piezo::spool_path(&record.recording_path);
        let spool_exists = match fs::symlink_metadata(&spool_path) {
            Ok(_) => true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(source) => {
                return Err(finalization_error(
                    RecordingStorageOperation::DeriveMcapFromRaw,
                    source,
                ));
            }
        };
        let spool_for_derivation = if spool_exists {
            Some(spool_path.as_path())
        } else {
            None
        };
        let report = derive_raw_evt3_container_with_piezo(
            &record.raw_path,
            &record.recording_path,
            &DerivationOptions::default(),
            spool_for_derivation,
        )
        .map_err(|source| finalization_error(RecordingStorageOperation::DeriveMcapFromRaw, source))?;
        let receipt = McapStorageReceipt {
            events_written: report.event_count,
            triggers_written: report.trigger_count,
            piezo_samples_written: report.piezo_sample_count,
            bytes_written: report.output_bytes,
        };
        record.marked_incomplete = None;
        Ok(receipt)
    }
}

impl Default for ProductionRecordingStorage {
    fn default() -> Self {
        Self::new()
    }
}

fn discard_incomplete_output_for_operation(
    operation: RecordingStorageOperation,
    path: &Path,
) -> Result<(), RecordingStorageError> {
    native_recording::discard_incomplete_output(path)
        .map_err(|source| finalization_error(operation, source))
}

fn discard_incomplete_output_for_path(path: &Path) -> Result<(), RecordingStorageError> {
    discard_incomplete_output_for_operation(
        RecordingStorageOperation::DiscardIncompleteOutput,
        path,
    )
}

fn remove_piezo_spool_for_path(path: &Path) -> Result<(), RecordingStorageError> {
    remove_piezo_spool_file(path).map_err(|source| {
        finalization_error(RecordingStorageOperation::RemovePiezoSpool, source)
    })
}

pub(super) fn recover_derived_mcap_paths(
    recording_path: &Path,
    raw_path: &Path,
) -> Result<McapStorageReceipt, RecordingStorageError> {
    let recording_path_text = recording_path.to_string_lossy().into_owned();
    if !recording_path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("mcap"))
    {
        return Err(RecordingStorageError::new(
            RecordingStorageOperation::DeriveMcapFromRaw,
            RecordingStorageFailure::InvalidPath {
                path: recording_path_text,
                source: RecordingStorageSourceError::new(
                    RecordingDestinationError::ExtensionNotMcap,
                ),
            },
        ));
    }
    let mut storage = ProductionRecordingStorage::new();
    let handle = storage.register_recovery_handle(recording_path, raw_path)?;
    discard_incomplete_output_for_path(recording_path)?;
    let sidecar = checkpoint_sidecar_path(recording_path);
    match fs::remove_file(&sidecar) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(source) => {
            return Err(finalization_error(
                RecordingStorageOperation::DeriveMcapFromRaw,
                source,
            ));
        }
    }
    let completed_unix_ns = unix_time_ns_for_spec().map_err(|source| {
        finalization_error(RecordingStorageOperation::DeriveMcapFromRaw, source)
    })?;
    let record = storage.recording_mut(handle, RecordingStorageOperation::DeriveMcapFromRaw)?;
    ProductionRecordingStorage::derive_record(record, completed_unix_ns)
}

impl RecordingStorage for ProductionRecordingStorage {
    fn create_recording(
        &mut self,
        request: &RecordingStorageRequest,
    ) -> Result<RecordingStorageHandle, RecordingStorageError> {
        let recording_path = parse_storage_path(
            &request.recording_path,
            RecordingStorageOperation::CreateRecording,
        )?;
        let raw_path = raw_evidence_path(&recording_path).map_err(|source| {
            RecordingStorageError::new(
                RecordingStorageOperation::CreateRecording,
                RecordingStorageFailure::InvalidPath {
                    path: request.recording_path.clone(),
                    source: RecordingStorageSourceError::new(source),
                },
            )
        })?;
        let expected_raw = raw_path.to_string_lossy().into_owned();
        if request.raw_path != expected_raw {
            return Err(RecordingStorageError::new(
                RecordingStorageOperation::CreateRecording,
                RecordingStorageFailure::RawPathMismatch {
                    expected: expected_raw,
                    actual: request.raw_path.clone(),
                },
            ));
        }
        validate_recording_destination(&recording_path).map_err(|source| {
            finalization_error(RecordingStorageOperation::CreateRecording, source)
        })?;
        validate_raw_destination(&raw_path).map_err(|source| {
            finalization_error(RecordingStorageOperation::CreateRecording, source)
        })?;
        let (spec_path, spec) = build_raw_evt3_spec(RawSpecRequest {
            recording_path: &recording_path,
            info: &request.info,
            model: request.model.as_str(),
            configuration: &request.configuration,
            evt3_state: None,
        })
        .map_err(|source| finalization_error(RecordingStorageOperation::CreateRecording, source))?;
        let raw = RawEvt3Writer::create(&spec_path, spec, RawEvt3PoolConfig::default())
            .map_err(|source| finalization_error(RecordingStorageOperation::CreateRecording, source))?;
        let status_changed: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let mcap = match NativeRecorder::start_with_notifications_classified(
            &recording_path,
            &request.info,
            Some(&request.configuration),
            0,
            status_changed,
        ) {
            Ok(mcap) => mcap,
            Err(source) => {
                raw.cancel();
                drop(raw.finish());
                let primary = storage_error(RecordingStorageOperation::CreateRecording, source);
                return match native_recording::discard_incomplete_output(&raw_path) {
                    Ok(()) => Err(primary),
                    Err(cleanup) => Err(RecordingStorageError::cleanup_failed(
                        primary,
                        finalization_error(RecordingStorageOperation::CreateRecording, cleanup),
                    )),
                };
            }
        };
        let handle = self.allocation_handle();
        self.recordings.insert(
            handle.raw(),
            StoredRecording {
                recording_path,
                raw_path,
                raw: Some(raw),
                mcap: Some(mcap),
                piezo_spool: None,
                raw_blocks_admitted: 0,
                raw_blocks_written: 0,
                raw_bytes_written: 0,
                marked_incomplete: None,
            },
        );
        Ok(handle)
    }

    fn admit_raw_block(
        &mut self,
        handle: RecordingStorageHandle,
        receipt: RawBlockReceipt,
        bytes: &[u8],
    ) -> Result<(), RecordingStorageError> {
        let record = self.recording_mut(handle, RecordingStorageOperation::AdmitRawBlock)?;
        let Some(writer) = record.raw.as_ref() else {
            return Err(RecordingStorageError::new(
                RecordingStorageOperation::AdmitRawBlock,
                RecordingStorageFailure::RawRecordingFinalized,
            ));
        };
        writer
            .admit_block(
                HostReceipt {
                    unix_ns: receipt.unix_ns,
                    monotonic_ns: receipt.monotonic_ns,
                },
                bytes,
            )
            .map_err(|source| {
                finalization_error(RecordingStorageOperation::AdmitRawBlock, source)
            })?;
        record.raw_blocks_admitted = record.raw_blocks_admitted.saturating_add(1);
        record.raw_blocks_written = record.raw_blocks_written.saturating_add(1);
        record.raw_bytes_written = record
            .raw_bytes_written
            .saturating_add(bytes.len() as u64);
        Ok(())
    }

    fn finish_raw(
        &mut self,
        handle: RecordingStorageHandle,
        abort: Option<RawStorageAbort>,
        _completed_unix_ns: u64,
    ) -> RawStorageReceipt {
        let record = match self.recording_mut(handle, RecordingStorageOperation::FinishRaw) {
            Ok(record) => record,
            Err(error) => {
                return RawStorageReceipt {
                    complete: false,
                    blocks_admitted: 0,
                    blocks_written: 0,
                    bytes_written: 0,
                    failure: Some(error),
                };
            }
        };
        let Some(writer) = record.raw.take() else {
            return RawStorageReceipt {
                complete: false,
                blocks_admitted: record.raw_blocks_admitted,
                blocks_written: record.raw_blocks_written,
                bytes_written: record.raw_bytes_written,
                failure: Some(RecordingStorageError::new(
                    RecordingStorageOperation::FinishRaw,
                    RecordingStorageFailure::RawRecordingFinalized,
                )),
            };
        };
        if abort.is_some() {
            writer.cancel();
        }
        let receipt = writer.finish();
        let outcome_failure = match &receipt.outcome {
            RawEvt3Outcome::Complete(_) => None,
            RawEvt3Outcome::Incomplete(reason) => Some(finalization_error(
                RecordingStorageOperation::FinishRaw,
                reason.clone(),
            )),
        };
        record.raw_blocks_admitted = record
            .raw_blocks_admitted
            .max(receipt.blocks_accepted);
        record.raw_blocks_written = receipt.blocks_written;
        record.raw_bytes_written = receipt.payload_bytes_written;
        let failure = match abort {
            Some(abort) => Some(RecordingStorageError::new(
                RecordingStorageOperation::FinishRaw,
                RecordingStorageFailure::RawRecordingAborted { abort },
            )),
            None => outcome_failure,
        };
        RawStorageReceipt {
            complete: failure.is_none(),
            blocks_admitted: record.raw_blocks_admitted,
            blocks_written: receipt.blocks_written,
            bytes_written: receipt.payload_bytes_written,
            failure,
        }
    }

    fn submit_mcap_batch(
        &mut self,
        handle: RecordingStorageHandle,
        batch: &native_acquisition::CapturedBatch,
        _log_time_unix_ns: u64,
    ) -> Result<(), RecordingStorageError> {
        let record = self.recording_mut(handle, RecordingStorageOperation::SubmitMcapBatch)?;
        if batch.events.is_empty() && batch.triggers.is_empty() {
            return Ok(());
        }
        let Some(recorder) = record.mcap.as_mut() else {
            return Err(RecordingStorageError::new(
                RecordingStorageOperation::SubmitMcapBatch,
                RecordingStorageFailure::McapNotOpen,
            ));
        };
        let native = NativeBatch {
            events: batch.events.clone(),
            triggers: batch.triggers.clone(),
            sensor_clock_us: batch.sensor_clock_us,
            received_at: Instant::now(),
            health: batch.health,
        };
        recorder
            .submit_classified(Arc::new(native))
            .map_err(|source| storage_error(RecordingStorageOperation::SubmitMcapBatch, source))
    }

    fn submit_mcap_piezo(
        &mut self,
        handle: RecordingStorageHandle,
        batch: &PiezoBatch,
        _log_time_unix_ns: u64,
    ) -> Result<(), RecordingStorageError> {
        if batch.samples.is_empty() {
            return Ok(());
        }
        let record = self.recording_mut(handle, RecordingStorageOperation::SubmitMcapPiezo)?;
        let Some(recorder) = record.mcap.as_mut() else {
            return Err(RecordingStorageError::new(
                RecordingStorageOperation::SubmitMcapPiezo,
                RecordingStorageFailure::McapNotOpen,
            ));
        };
        recorder
            .submit_piezo_classified(Arc::new(batch.clone()))
            .map_err(|source| storage_error(RecordingStorageOperation::SubmitMcapPiezo, source))
    }

    fn mark_mcap_incomplete(
        &mut self,
        handle: RecordingStorageHandle,
        reason: &str,
    ) -> Result<(), RecordingStorageError> {
        let record = self.recording_mut(
            handle,
            RecordingStorageOperation::MarkMcapIncomplete,
        )?;
        if let Some(recorder) = record.mcap.as_mut() {
            recorder.mark_incomplete(reason.to_owned());
        }
        record.marked_incomplete = Some(reason.to_owned());
        Ok(())
    }

    fn abandon_mcap(
        &mut self,
        handle: RecordingStorageHandle,
        _reason: &str,
    ) -> Result<(), RecordingStorageError> {
        let record = self.recording_mut(handle, RecordingStorageOperation::AbandonMcap)?;
        let recorder = record.mcap.take();
        drop(recorder);
        let path = record.recording_path.clone();
        discard_incomplete_output_for_operation(RecordingStorageOperation::AbandonMcap, &path)?;
        record.marked_incomplete = None;
        Ok(())
    }

    fn finish_mcap(
        &mut self,
        handle: RecordingStorageHandle,
        _completed_unix_ns: u64,
    ) -> Result<McapStorageReceipt, RecordingStorageError> {
        let record = self.recording_mut(handle, RecordingStorageOperation::FinishMcap)?;
        if let Some(reason) = record.marked_incomplete.clone() {
            return Err(RecordingStorageError::new(
                RecordingStorageOperation::FinishMcap,
                RecordingStorageFailure::McapMarkedIncomplete { reason },
            ));
        }
        let Some(recorder) = record.mcap.take() else {
            return Err(RecordingStorageError::new(
                RecordingStorageOperation::FinishMcap,
                RecordingStorageFailure::McapNotOpen,
            ));
        };
        let finalization = recorder.finalize();
        let receipt = finalization
            .result
            .map_err(|source| {
                finalization_error(RecordingStorageOperation::FinishMcap, source)
            })?;
        Ok(McapStorageReceipt {
            events_written: receipt.events_written,
            triggers_written: receipt.triggers_written,
            piezo_samples_written: receipt.piezo_samples_written,
            bytes_written: receipt.bytes_written,
        })
    }

    fn open_piezo_spool(
        &mut self,
        handle: RecordingStorageHandle,
    ) -> Result<(), RecordingStorageError> {
        let record = self.recording_mut(handle, RecordingStorageOperation::OpenPiezoSpool)?;
        if record.piezo_spool.is_some() {
            return Ok(());
        }
        let writer = match PiezoSpoolWriter::create_new(&record.recording_path) {
            Ok(writer) => writer,
            Err(PiezoSpoolError::DestinationExists { .. }) => {
                PiezoSpoolWriter::open(&record.recording_path).map_err(|source| {
                    finalization_error(RecordingStorageOperation::OpenPiezoSpool, source)
                })?
            }
            Err(source) => {
                return Err(finalization_error(
                    RecordingStorageOperation::OpenPiezoSpool,
                    source,
                ));
            }
        };
        record.piezo_spool = Some(writer);
        Ok(())
    }

    fn append_piezo_spool(
        &mut self,
        handle: RecordingStorageHandle,
        batch: &PiezoBatch,
    ) -> Result<(), RecordingStorageError> {
        let record = self.recording_mut(handle, RecordingStorageOperation::AppendPiezoSpool)?;
        let Some(writer) = record.piezo_spool.as_mut() else {
            return Err(RecordingStorageError::new(
                RecordingStorageOperation::AppendPiezoSpool,
                RecordingStorageFailure::PiezoSpoolNotOpen,
            ));
        };
        writer.append(batch).map_err(|source| {
            finalization_error(RecordingStorageOperation::AppendPiezoSpool, source)
        })
    }

    fn finish_piezo_spool(
        &mut self,
        handle: RecordingStorageHandle,
    ) -> Result<(), RecordingStorageError> {
        let record = self.recording_mut(handle, RecordingStorageOperation::FinishPiezoSpool)?;
        let Some(writer) = record.piezo_spool.take() else {
            return Err(RecordingStorageError::new(
                RecordingStorageOperation::FinishPiezoSpool,
                RecordingStorageFailure::PiezoSpoolNotOpen,
            ));
        };
        writer
            .finish()
            .map(|_| ())
            .map_err(|source| {
                finalization_error(RecordingStorageOperation::FinishPiezoSpool, source)
            })
    }

    fn preserve_piezo_spool(
        &mut self,
        handle: RecordingStorageHandle,
    ) -> Result<(), RecordingStorageError> {
        let record = self.recording_mut(handle, RecordingStorageOperation::PreservePiezoSpool)?;
        let Some(writer) = record.piezo_spool.take() else {
            return Ok(());
        };
        writer.preserve().map_err(|source| {
            finalization_error(RecordingStorageOperation::PreservePiezoSpool, source)
        })
    }

    fn discard_piezo_spool(
        &mut self,
        handle: RecordingStorageHandle,
    ) -> Result<(), RecordingStorageError> {
        let record = self.recording_mut(handle, RecordingStorageOperation::DiscardPiezoSpool)?;
        let Some(writer) = record.piezo_spool.take() else {
            return Ok(());
        };
        writer.discard().map_err(|source| {
            finalization_error(RecordingStorageOperation::DiscardPiezoSpool, source)
        })
    }

    fn derive_mcap_from_raw(
        &mut self,
        handle: RecordingStorageHandle,
        completed_unix_ns: u64,
    ) -> Result<McapStorageReceipt, RecordingStorageError> {
        let record = self.recording_mut(handle, RecordingStorageOperation::DeriveMcapFromRaw)?;
        ProductionRecordingStorage::derive_record(record, completed_unix_ns)
    }

    fn remove_piezo_spool(&mut self, recording_path: &str) -> Result<(), RecordingStorageError> {
        let path = parse_storage_path(
            recording_path,
            RecordingStorageOperation::RemovePiezoSpool,
        )?;
        remove_piezo_spool_for_path(&path)
    }

    fn discard_incomplete_output(
        &mut self,
        recording_path: &str,
    ) -> Result<(), RecordingStorageError> {
        let path = parse_storage_path(
            recording_path,
            RecordingStorageOperation::DiscardIncompleteOutput,
        )?;
        discard_incomplete_output_for_path(&path)
    }

    fn artifact_bytes(&self, handle: RecordingStorageHandle) -> Option<Vec<u8>> {
        let record = self.recordings.get(&handle.raw())?;
        match fs::read(&record.recording_path) {
            Ok(bytes) => Some(bytes),
            Err(_) => match fs::read(&record.raw_path) {
                Ok(bytes) => Some(bytes),
                Err(_) => None,
            },
        }
    }
}

pub(super) fn remove_piezo_spool_path(path: &Path) -> Result<(), RecordingStorageError> {
    remove_piezo_spool_for_path(path)
}
