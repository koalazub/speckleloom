use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

use crate::diagnostic_category::DiagnosticCategory;
use capture_protocol_core::wire;
use native_camera::{
    CameraModelId, NativeEvt3State, NativeRawAdmissionFailure, NativeRawAdmissionFailureKind,
    NativeRawBlockReceipt, NativeRawBlockSink, NativeRawSinkTelemetry,
};
use native_raw_evt3::{
    AdmissionError, AttachmentKind, Evt3InitialState, HostReceipt, IncompleteReason, ManifestEntry,
    RawEvt3Attachment, RawEvt3Outcome, RawEvt3PoolConfig, RawEvt3Receipt, RawEvt3Spec,
    RawEvt3Writer, SensorClockStartMicros, SensorGeometry, SinkError, SourceIdentity, SourceKind,
    SourceModel,
};
use native_recording::NativeRecordingConfiguration;
use native_stream_types::{NativeDeviceInfo, PiezoBatch};
use prophesee_events::raw_evt3::{checkpoint_sidecar_path, derive_raw_evt3_container_with_piezo};
use sha2::{Digest, Sha256};

use super::{
    mutex_poison::{MutexScope, lock_recovering},
    output::{OutputBus, publish_error},
    recorder_queue::{RecorderInput, RecorderQueue},
    recording_error::{
        DerivedOutputFailure, RawFinalizeFailure, RawFinalizeFailureKind, RecordingLifecycleError,
    },
    state::{RawTrialState, StreamStats, lock_stream_stats_observable, publish_lock_poison},
};

pub(super) fn raw_evidence_path(recording_path: &Path) -> Result<PathBuf, String> {
    if recording_path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("evt3"))
    {
        return Err(
            "the recording destination already uses the raw EVT3 evidence extension; choose an MCAP destination"
                .into(),
        );
    }
    let raw_path = recording_path.with_extension("evt3");
    if raw_path == recording_path {
        return Err("the raw EVT3 evidence path collides with the recording destination".into());
    }
    Ok(raw_path)
}

pub(super) fn piezo_spool_path(recording_path: &Path) -> PathBuf {
    native_piezo::spool_path(recording_path)
}

fn try_remove_piezo_spool(recording_path: &Path) -> Result<(), String> {
    let path = piezo_spool_path(recording_path);
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "cannot inspect piezo spool {}: {error}",
            path.display()
        )),
        Ok(_) => native_piezo::PiezoSpoolWriter::open(recording_path)
            .and_then(|writer| writer.discard())
            .map_err(|error| error.to_string()),
    }
}

pub(super) fn remove_piezo_spool(recording_path: &Path) -> Result<(), String> {
    try_remove_piezo_spool(recording_path)
}

pub(super) struct PiezoSpoolWriter {
    inner: native_piezo::PiezoSpoolWriter,
    #[cfg(test)]
    sync_failure: Option<String>,
}

impl PiezoSpoolWriter {
    fn from_inner(inner: native_piezo::PiezoSpoolWriter) -> Self {
        Self {
            inner,
            #[cfg(test)]
            sync_failure: None,
        }
    }

    pub(super) fn open(recording_path: &Path) -> Result<Self, String> {
        let path = piezo_spool_path(recording_path);
        native_piezo::PiezoSpoolWriter::open(recording_path)
            .map(Self::from_inner)
            .map_err(|error| match error {
                native_piezo::PiezoSpoolError::Io { source, .. } => {
                    format!("cannot open piezo spool {}: {source}", path.display())
                }
                other => format!("cannot open piezo spool {}: {other}", path.display()),
            })
    }

    fn create_new(recording_path: &Path) -> Result<Self, String> {
        let path = piezo_spool_path(recording_path);
        native_piezo::PiezoSpoolWriter::create_new(recording_path)
            .map(Self::from_inner)
            .map_err(|error| match error {
                native_piezo::PiezoSpoolError::Io { source, .. } => {
                    format!("cannot create piezo spool {}: {source}", path.display())
                }
                other => format!("cannot create piezo spool {}: {other}", path.display()),
            })
    }

    #[cfg(test)]
    pub(super) fn inject_sync_failure(&mut self, message: &str) {
        self.sync_failure = Some(message.to_owned());
    }

    pub(super) fn append(&mut self, batch: &PiezoBatch) -> Result<(), String> {
        self.inner.append(batch).map_err(|error| error.to_string())
    }

    pub(super) fn finish(self) -> Result<(), String> {
        #[cfg(test)]
        if let Some(message) = self.sync_failure.as_deref() {
            return Err(format!("cannot finalize piezo spool: {message}"));
        }
        self.inner
            .finish()
            .map(|_| ())
            .map_err(|error| match error {
                native_piezo::PiezoSpoolError::Io { source, .. } => {
                    format!("cannot finalize piezo spool: {source}")
                }
                other => format!("cannot finalize piezo spool: {other}"),
            })
    }

    pub(super) fn preserve(self) -> Result<(), String> {
        self.inner.preserve().map_err(|error| error.to_string())
    }

    pub(super) fn discard(self) -> Result<(), String> {
        self.inner.discard().map_err(|error| error.to_string())
    }
}

pub(super) fn raw_destination_available(raw_path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(raw_path) {
        Ok(_) => Err(format!(
            "raw EVT3 evidence already exists and will not be overwritten: {}",
            raw_path.display()
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "could not inspect the raw EVT3 evidence destination {}: {error}",
            raw_path.display()
        )),
    }
}

pub(super) fn recording_destination_available(recording_path: &Path) -> Result<(), String> {
    if !recording_path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("mcap"))
    {
        return Err("the recording destination must use the .mcap extension".into());
    }
    match std::fs::symlink_metadata(recording_path) {
        Ok(_) => Err(format!(
            "recording destination already exists and will not be overwritten: {}",
            recording_path.display()
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "could not inspect the recording destination {}: {error}",
            recording_path.display()
        )),
    }
}

fn unix_time_ns() -> Result<u64, String> {
    let duration = match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(duration) => duration,
        Err(error) => {
            return Err(format!(
                "system clock is before the UNIX epoch; raw evidence timestamps are unavailable: {error}"
            ));
        }
    };
    let timestamp = match u64::try_from(duration.as_nanos()) {
        Ok(timestamp) => timestamp,
        Err(_) => {
            return Err(
                "system clock exceeds the raw evidence timestamp range; raw evidence timestamps are unavailable"
                    .to_owned(),
            );
        }
    };
    if timestamp == 0 {
        return Err(
            "system clock returned the UNIX epoch; raw evidence timestamps are unavailable"
                .to_owned(),
        );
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
    if session.iter().all(|byte| *byte == 0) {
        if let Some(first) = session.first_mut() {
            *first = 1;
        }
    }
    session
}

fn raw_source_model(model: &CameraModelId) -> SourceModel {
    match model.as_str() {
        "prophesee_evk4" => SourceModel::PropheseeEvk4,
        "prophesee_evk3_hd" => SourceModel::PropheseeEvk3Hd,
        _ => SourceModel::Unknown,
    }
}

fn raw_manifest_entries(
    configuration: &NativeRecordingConfiguration,
) -> Result<Vec<ManifestEntry>, String> {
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
            return Err(format!(
                "recording configuration metadata {key:?} exceeds the raw EVT3 manifest value bound"
            ));
        }
        entries.push(ManifestEntry::new(key.clone(), value));
    }
    Ok(entries)
}

fn raw_attachments(
    configuration: &NativeRecordingConfiguration,
) -> Result<Vec<RawEvt3Attachment>, String> {
    let mut attachments = Vec::with_capacity(configuration.attachments.len());
    for (name, _media_type, payload) in &configuration.attachments {
        let kind = match name.as_str() {
            "configuration-state.pcapmsg" => AttachmentKind::ConfigurationState,
            "device-capabilities.pcapmsg" => AttachmentKind::DeviceCapabilities,
            other => {
                return Err(format!(
                    "recording configuration attachment {other:?} has no raw EVT3 evidence kind"
                ));
            }
        };
        attachments.push(RawEvt3Attachment::new(kind, name.clone(), payload.clone()));
    }
    Ok(attachments)
}

fn raw_evt3_initial_state(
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

#[derive(Clone, Copy)]
pub(super) struct RawRecordingRequest<'a> {
    pub(super) recording_path: &'a Path,
    pub(super) info: &'a NativeDeviceInfo,
    pub(super) model: &'a CameraModelId,
    pub(super) configuration: &'a NativeRecordingConfiguration,
}

#[cfg(test)]
pub(super) struct RawEvidenceInput<'a> {
    pub(super) recording_path: &'a Path,
    pub(super) info: &'a NativeDeviceInfo,
    pub(super) model: &'a CameraModelId,
    pub(super) configuration: &'a NativeRecordingConfiguration,
    pub(super) evt3_state: Option<NativeEvt3State>,
}

fn raw_evt3_spec_for(
    request: RawRecordingRequest<'_>,
    evt3_state: Option<NativeEvt3State>,
) -> Result<(PathBuf, RawEvt3Spec), String> {
    let raw_path = raw_evidence_path(request.recording_path)?;
    let created_unix_ns = unix_time_ns()?;
    let source = SourceIdentity::new(
        SourceKind::Camera,
        raw_source_model(request.model),
        request.info.name.clone(),
        request.info.serial.clone(),
    )
    .map_err(|error| error.to_string())?;
    let geometry = SensorGeometry::new(request.info.width, request.info.height)
        .map_err(|error| error.to_string())?;
    let (sensor_clock_start, evt3_initial_state) = raw_evt3_initial_state(evt3_state);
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

#[cfg(test)]
pub(super) fn raw_evt3_spec(input: RawEvidenceInput<'_>) -> Result<(PathBuf, RawEvt3Spec), String> {
    let RawEvidenceInput {
        recording_path,
        info,
        model,
        configuration,
        evt3_state,
    } = input;
    raw_evt3_spec_for(
        RawRecordingRequest {
            recording_path,
            info,
            model,
            configuration,
        },
        evt3_state,
    )
}

pub(super) fn native_raw_admission_failure(error: AdmissionError) -> NativeRawAdmissionFailure {
    match error {
        AdmissionError::Closed => NativeRawAdmissionFailure::failure(
            "raw EVT3 writer is no longer accepting driver blocks",
        ),
        AdmissionError::Incomplete(reason) => match reason {
            IncompleteReason::PoolExhausted { slots } => NativeRawAdmissionFailure::overflow(
                format!("raw EVT3 block pool with {slots} slots was exhausted"),
            ),
            reason => NativeRawAdmissionFailure::failure(format!(
                "raw EVT3 driver block admission failed: {reason}"
            )),
        },
    }
}

pub(super) fn native_raw_admission_message(failure: &NativeRawAdmissionFailure) -> String {
    match failure.kind() {
        NativeRawAdmissionFailureKind::Overflow => {
            format!("raw EVT3 admission overflow: {}", failure.message())
        }
        NativeRawAdmissionFailureKind::Failure => {
            format!("raw EVT3 admission failure: {}", failure.message())
        }
    }
}

struct RawEvt3BlockSink {
    writer: Arc<Mutex<Option<RawEvt3Writer>>>,
}

impl NativeRawBlockSink for RawEvt3BlockSink {
    fn try_admit_block(
        &self,
        receipt: NativeRawBlockReceipt,
        bytes: &[u8],
    ) -> Result<(), NativeRawAdmissionFailure> {
        let (writer, poison) = lock_recovering(&self.writer, MutexScope::RawEvt3Writer);
        if let Some(poison) = poison {
            return Err(NativeRawAdmissionFailure::failure(poison.to_string()));
        }
        let Some(writer) = writer.as_ref() else {
            return Err(NativeRawAdmissionFailure::failure(
                "raw EVT3 writer is closed",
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
            .map(|_| ())
            .map_err(native_raw_admission_failure)
    }
}

pub(super) struct RawRecordingPreparation {
    raw_path: PathBuf,
    spool: Option<PiezoSpoolWriter>,
    writer: Option<RawEvt3Writer>,
}

impl RawRecordingPreparation {
    pub(super) fn prepare(request: RawRecordingRequest<'_>) -> Result<Self, String> {
        Self::prepare_with_pool(request, RawEvt3PoolConfig::default())
    }

    #[cfg(test)]
    pub(super) fn prepare_with_pool_for_test(
        request: RawRecordingRequest<'_>,
        pool: RawEvt3PoolConfig,
    ) -> Result<Self, String> {
        Self::prepare_with_pool(request, pool)
    }

    fn prepare_with_pool(
        request: RawRecordingRequest<'_>,
        pool: RawEvt3PoolConfig,
    ) -> Result<Self, String> {
        let (raw_path, base_spec) = raw_evt3_spec_for(request, None)?;
        raw_destination_available(&raw_path)?;
        let spool = PiezoSpoolWriter::create_new(request.recording_path)?;
        let writer = match RawEvt3Writer::prepare(&raw_path, base_spec, pool) {
            Ok(writer) => writer,
            Err(error) => {
                let mut message = error.to_string();
                if let Err(cleanup) = spool.discard() {
                    message = format!("{message}; {cleanup}");
                }
                return Err(message);
            }
        };
        Ok(Self {
            raw_path,
            spool: Some(spool),
            writer: Some(writer),
        })
    }

    pub(super) fn start(
        mut self,
        evt3_state: Option<NativeEvt3State>,
    ) -> Result<RawRecordingSession, String> {
        let (sensor_clock_start, evt3_initial_state) = raw_evt3_initial_state(evt3_state);
        let writer = self
            .writer
            .take()
            .ok_or_else(|| "raw EVT3 writer preparation was already consumed".to_owned())?;
        let writer = writer
            .start(sensor_clock_start, evt3_initial_state)
            .map_err(|error| error.to_string())?;
        self.spool = None;
        Ok(RawRecordingSession {
            path: self.raw_path.clone(),
            writer: Arc::new(Mutex::new(Some(writer))),
        })
    }
}

impl Drop for RawRecordingPreparation {
    fn drop(&mut self) {
        if let Some(spool) = self.spool.take() {
            if let Err(error) = spool.discard() {
                eprintln!("raw EVT3 preparation spool cleanup failed: {error}");
            }
        }
    }
}

pub(super) struct RawRecordingSession {
    path: PathBuf,
    pub(super) writer: Arc<Mutex<Option<RawEvt3Writer>>>,
}

impl RawRecordingSession {
    #[cfg(test)]
    pub(super) fn create(input: RawEvidenceInput<'_>) -> Result<Self, String> {
        let recording_path = input.recording_path;
        let (raw_path, spec) = raw_evt3_spec(input)?;
        raw_destination_available(&raw_path)?;
        let spool = PiezoSpoolWriter::create_new(recording_path)?;
        let writer = match RawEvt3Writer::create(&raw_path, spec, RawEvt3PoolConfig::default()) {
            Ok(writer) => writer,
            Err(error) => {
                let mut message = error.to_string();
                if let Err(cleanup) = spool.discard() {
                    message = format!("{message}; {cleanup}");
                }
                return Err(message);
            }
        };
        drop(spool);
        Ok(Self {
            path: raw_path,
            writer: Arc::new(Mutex::new(Some(writer))),
        })
    }

    pub(super) fn wait_ready(&self) -> Result<(), String> {
        let waiter = {
            let (writer, poison) = lock_recovering(&self.writer, MutexScope::RawEvt3Writer);
            if let Some(poison) = poison {
                return Err(poison.to_string());
            }
            let writer = writer
                .as_ref()
                .ok_or_else(|| "raw EVT3 writer handle is unavailable".to_owned())?;
            writer.ready_waiter()
        };
        waiter().map_err(|error| error.to_string())
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn sink(&self) -> Arc<dyn NativeRawBlockSink> {
        Arc::new(RawEvt3BlockSink {
            writer: Arc::clone(&self.writer),
        })
    }

    pub(super) fn stop(
        self,
        detach_sink: impl FnOnce() -> bool,
        evidence: impl FnOnce() -> (NativeRawSinkTelemetry, Option<NativeRawAdmissionFailure>),
        abort: Option<RawAbort>,
    ) -> RawRecordingStop {
        let sink_detached = detach_sink();
        let (telemetry, admission_failure) = evidence();
        let (mut writer, poison) = lock_recovering(&self.writer, MutexScope::RawEvt3Writer);
        let writer = writer.take();
        let admission_failure = if let Some(poison) = poison {
            admission_failure
                .or_else(|| Some(NativeRawAdmissionFailure::failure(poison.to_string())))
        } else {
            admission_failure
        };
        RawRecordingStop {
            path: self.path,
            sink_detached,
            telemetry,
            admission_failure,
            abort,
            writer,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RawAbort {
    Operator(String),
    Failure(String),
}

impl RawAbort {
    pub(super) fn message(&self) -> &str {
        match self {
            Self::Operator(message) | Self::Failure(message) => message,
        }
    }
}

pub(super) struct RawRecordingStop {
    path: PathBuf,
    sink_detached: bool,
    telemetry: NativeRawSinkTelemetry,
    admission_failure: Option<NativeRawAdmissionFailure>,
    abort: Option<RawAbort>,
    writer: Option<RawEvt3Writer>,
}

pub(super) struct RawStopReport {
    pub(super) path: PathBuf,
    pub(super) sink_detached: bool,
    pub(super) telemetry: NativeRawSinkTelemetry,
    pub(super) admission_failure: Option<NativeRawAdmissionFailure>,
    pub(super) abort: Option<RawAbort>,
    pub(super) receipt: Option<RawEvt3Receipt>,
}

impl RawRecordingStop {
    pub(super) fn finish(self) -> RawStopReport {
        let admission_failure = self.admission_failure;
        let abort = self.abort;
        let cancel = admission_failure.is_some() || abort.is_some();
        let receipt = self.writer.map(|writer| {
            if cancel {
                writer.cancel();
            }
            writer.finish()
        });
        RawStopReport {
            path: self.path,
            sink_detached: self.sink_detached,
            telemetry: self.telemetry,
            admission_failure,
            abort,
            receipt,
        }
    }
}

fn raw_incomplete_message(
    abort_message: Option<&str>,
    reason: Option<&IncompleteReason>,
    failure: Option<&NativeRawAdmissionFailure>,
) -> String {
    let mut message = abort_message
        .map(str::to_owned)
        .unwrap_or_else(|| "raw EVT3 evidence is incomplete".to_owned());
    if let Some(reason) = reason {
        message.push_str(&format!("; {reason}"));
    }
    if let Some(failure) = failure {
        message.push_str("; ");
        message.push_str(&native_raw_admission_message(failure));
    }
    message
}

pub(super) fn apply_raw_stop(
    report: &RawStopReport,
    stats: &Arc<Mutex<StreamStats>>,
    bus: &OutputBus,
) -> Option<RawFinalizeFailure> {
    let (failure, poison) = {
        let (mut stats, poison) = lock_stream_stats_observable(stats, MutexScope::RecordingStats);
        let mut failure = None;
        let recording = &mut stats.recording;
        let path = report.path.to_string_lossy().into_owned();
        let previous_bytes = recording.raw.bytes_written();
        let previous_blocks_written = recording.raw.blocks_written();
        let blocks_admitted = report.telemetry.raw_blocks_admitted;
        let (bytes_written, blocks_written, reason) = match &report.receipt {
            Some(receipt) => {
                let reason = match &receipt.outcome {
                    RawEvt3Outcome::Complete(_) => None,
                    RawEvt3Outcome::Incomplete(reason) => Some(reason.clone()),
                };
                (receipt.file_bytes_written, receipt.blocks_written, reason)
            }
            None => (
                previous_bytes,
                previous_blocks_written,
                Some(IncompleteReason::SinkFailure {
                    operation: "finalize".to_owned(),
                    message: "raw EVT3 writer handle was unavailable".to_owned(),
                    source: SinkError::new(
                        io::ErrorKind::Other,
                        "raw EVT3 writer handle was unavailable",
                    ),
                }),
            ),
        };
        let sink_lost = !report.sink_detached;
        if reason.is_none()
            && report.admission_failure.is_none()
            && report.abort.is_none()
            && !sink_lost
        {
            recording.raw = RawTrialState::Complete {
                path,
                bytes_written,
                blocks_admitted,
                blocks_written,
            };
        } else {
            let sink_reason = IncompleteReason::SinkFailure {
                operation: "detach_sink".to_owned(),
                message: "raw EVT3 block sink was not installed when recording stopped".to_owned(),
                source: SinkError::new(
                    io::ErrorKind::Other,
                    "raw EVT3 block sink was not installed when recording stopped",
                ),
            };
            let operator_abort = matches!(&report.abort, Some(RawAbort::Operator(_)));
            let execution_failure = matches!(&report.abort, Some(RawAbort::Failure(_)));
            let failed = report.admission_failure.is_some() || execution_failure;
            let cancelled = matches!(&reason, Some(IncompleteReason::Cancelled));
            let reported_reason =
                if execution_failure && report.admission_failure.is_none() && cancelled {
                    None
                } else {
                    reason
                };
            let message = raw_incomplete_message(
                report.abort.as_ref().map(RawAbort::message),
                reported_reason
                    .as_ref()
                    .or(sink_lost.then_some(&sink_reason)),
                report.admission_failure.as_ref(),
            );
            let outcome = if !failed && operator_abort && cancelled && !sink_lost {
                wire::RecordingOutcome::AbortedIncomplete
            } else {
                wire::RecordingOutcome::FailedIncomplete
            };
            let kind = if report.admission_failure.is_some() {
                RawFinalizeFailureKind::AdmissionFailure
            } else if execution_failure {
                RawFinalizeFailureKind::ExecutionAbort
            } else if operator_abort && !sink_lost {
                RawFinalizeFailureKind::OperatorAbort
            } else if sink_lost {
                RawFinalizeFailureKind::SinkDetached
            } else if report.receipt.is_none() {
                RawFinalizeFailureKind::WriterUnavailable
            } else {
                RawFinalizeFailureKind::IncompleteEvidence
            };
            let typed_failure = RawFinalizeFailure::new(kind, outcome, message);
            recording.raw = RawTrialState::Incomplete {
                path,
                bytes_written,
                blocks_admitted,
                blocks_written,
                outcome,
                failure: typed_failure.clone(),
            };
            failure = Some(typed_failure);
        }
        (failure, poison)
    };
    if let Some(poison) = poison {
        publish_lock_poison(bus, &poison);
    }
    bus.force_diagnostics();
    failure
}

pub(super) fn request_derived_recording_stop(
    raw_failure: Option<&RawFinalizeFailure>,
    queue: &RecorderQueue,
    bus: &OutputBus,
) {
    let request = match raw_failure {
        Some(failure) => RecorderInput::Abort(failure.message().to_owned()),
        None => RecorderInput::Stop,
    };
    if let Err(error) = queue.push_control(request) {
        publish_error(
            bus,
            DiagnosticCategory::RecordingDerivedStop,
            &format!(
                "could not stop the derived event MCAP after raw evidence finalization: {error}"
            ),
        );
    }
}

pub(super) fn finish_raw_recording(
    stop: RawRecordingStop,
    stats: &Arc<Mutex<StreamStats>>,
    queue: &Arc<RecorderQueue>,
    bus: &Arc<OutputBus>,
) {
    let report = stop.finish();
    let failure = apply_raw_stop(&report, stats, bus);
    request_derived_recording_stop(failure.as_ref(), queue, bus);
}

pub(super) fn stop_raw_recording(
    camera: &native_camera::NativeCamera,
    session: RawRecordingSession,
    abort: Option<RawAbort>,
) -> RawRecordingStop {
    session.stop(
        || camera.remove_raw_block_sink().is_some(),
        || (camera.raw_sink_telemetry(), camera.raw_admission_failure()),
        abort,
    )
}

pub(super) fn spawn_raw_finalization(
    stop: RawRecordingStop,
    stats: Arc<Mutex<StreamStats>>,
    queue: Arc<RecorderQueue>,
    bus: Arc<OutputBus>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || finish_raw_recording(stop, &stats, &queue, &bus))
}

pub(super) fn fail_raw_finalization_panic(
    stats: &Arc<Mutex<StreamStats>>,
    queue: &RecorderQueue,
    bus: &OutputBus,
) -> Option<RawFinalizeFailure> {
    let (failure, poison) = {
        let (mut stats, poison) = lock_stream_stats_observable(stats, MutexScope::RecordingStats);
        let failure = RawFinalizeFailure::new(
            RawFinalizeFailureKind::FinalizationPanic,
            wire::RecordingOutcome::FailedIncomplete,
            "raw EVT3 evidence finalization worker panicked; the completion marker is unconfirmed",
        );
        let result = if stats.recording.raw.fail_finalization(failure.clone()) {
            Some(failure)
        } else {
            None
        };
        (result, poison)
    };
    if let Some(poison) = poison {
        publish_lock_poison(bus, &poison);
    }
    bus.force_diagnostics();
    let Some(failure) = failure else {
        return None;
    };
    if let Err(error) = queue.push_control(RecorderInput::Abort(failure.message().to_owned())) {
        publish_error(
            bus,
            DiagnosticCategory::RecordingRawFinalize,
            &error.to_string(),
        );
    }
    Some(failure)
}

pub(super) fn recover_derived_mcap(
    stats: &Arc<Mutex<StreamStats>>,
    bus: &Arc<OutputBus>,
) -> Result<prophesee_events::raw_evt3::RawDerivationReport, DerivedOutputFailure> {
    let (paths, poison) = {
        let (stats, poison) = lock_stream_stats_observable(stats, MutexScope::RecordingStats);
        let recording = &stats.recording;
        let paths = (|| -> Result<(PathBuf, PathBuf), DerivedOutputFailure> {
            if recording.raw.phase() != super::state::RawTrialPhase::Complete {
                return Err(DerivedOutputFailure::recovery(
                    "derived event MCAP recovery requires complete raw EVT3 evidence",
                ));
            }
            let mcap_path = recording.path.clone().ok_or_else(|| {
                DerivedOutputFailure::recovery("the recording destination is unavailable")
            })?;
            let raw_path = recording.raw.path().map(str::to_owned).ok_or_else(|| {
                DerivedOutputFailure::recovery("the raw EVT3 evidence path is unavailable")
            })?;
            Ok((PathBuf::from(mcap_path), PathBuf::from(raw_path)))
        })();
        (paths, poison)
    };
    if let Some(poison) = poison {
        publish_lock_poison(bus, &poison);
        return Err(DerivedOutputFailure::recovery(poison.to_string()));
    }
    let (mcap_path, raw_path) = paths?;
    super::state::update_recording_stats(stats, bus, |recording| {
        recording.clear_failure();
        recording.derived.begin_derivation();
    });
    if !mcap_path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("mcap"))
    {
        return Err(DerivedOutputFailure::recovery(
            "derived event MCAP recovery requires an .mcap destination",
        ));
    }
    match raw_evidence_path(&mcap_path) {
        Ok(expected) if expected == raw_path => {}
        Ok(_) => {
            return Err(DerivedOutputFailure::recovery(
                "the raw EVT3 evidence path does not match the recording destination",
            ));
        }
        Err(error) => {
            return Err(DerivedOutputFailure::recovery(format!(
                "the raw EVT3 evidence path is invalid: {error}"
            )));
        }
    }
    native_recording::discard_incomplete_output(&mcap_path).map_err(|error| {
        DerivedOutputFailure::recovery(format!(
            "cannot discard the incomplete derived MCAP: {error}"
        ))
    })?;
    let sidecar = checkpoint_sidecar_path(&mcap_path);
    match std::fs::remove_file(&sidecar) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(DerivedOutputFailure::recovery(format!(
                "cannot discard the derived MCAP checkpoint sidecar {}: {error}",
                sidecar.display()
            )));
        }
    }
    let derivation_started = std::time::Instant::now();
    let spool_path = piezo_spool_path(&mcap_path);
    let report = derive_raw_evt3_container_with_piezo(
        &raw_path,
        &mcap_path,
        &prophesee_events::raw_evt3::DerivationOptions::default(),
        Some(&spool_path),
    )
    .map_err(|error| {
        DerivedOutputFailure::recovery(format!(
            "cannot derive the event MCAP from raw EVT3 evidence: {error}"
        ))
    })?;
    let elapsed_ms = match u64::try_from(derivation_started.elapsed().as_millis()) {
        Ok(elapsed_ms) => elapsed_ms,
        Err(_) => u64::MAX,
    };
    super::state::update_recording_stats(stats, bus, |recording| {
        recording.derived.derivation_elapsed_ms = elapsed_ms;
    });
    Ok(report)
}

pub(super) fn complete_derived_recovery(stats: &Arc<Mutex<StreamStats>>, bus: &Arc<OutputBus>) {
    let (already_complete, poison) = {
        let (stats, poison) = lock_stream_stats_observable(stats, MutexScope::RecordingStats);
        (stats.recording.derived.is_complete(), poison)
    };
    if let Some(poison) = poison {
        publish_lock_poison(bus, &poison);
        bus.force_diagnostics();
        return;
    }
    if already_complete {
        return;
    }
    match recover_derived_mcap(stats, bus) {
        Ok(report) => {
            let (mcap_path, poison) = {
                let (stats, poison) =
                    lock_stream_stats_observable(stats, MutexScope::RecordingStats);
                (stats.recording.path.clone(), poison)
            };
            if let Some(poison) = poison {
                publish_lock_poison(bus, &poison);
                bus.force_diagnostics();
                return;
            }
            super::state::update_recording_stats(stats, bus, |recording| {
                recording.derived.derivation_complete(&report);
                recording.clear_failure();
            });
            if let Some(mcap_path) = mcap_path {
                if let Err(error) = remove_piezo_spool(Path::new(&mcap_path)) {
                    publish_error(bus, DiagnosticCategory::PiezoSpool, &error);
                }
            }
        }
        Err(failure) => {
            let (raw_path, poison) = {
                let (stats, poison) =
                    lock_stream_stats_observable(stats, MutexScope::RecordingStats);
                let raw_path = stats
                    .recording
                    .raw
                    .path()
                    .map(str::to_owned)
                    .unwrap_or_else(|| "the raw EVT3 evidence path".into());
                (raw_path, poison)
            };
            if let Some(poison) = poison {
                publish_lock_poison(bus, &poison);
                bus.force_diagnostics();
                return;
            }
            let warning = format!(
                "Raw EVT3 evidence is complete at {raw_path}. Derived event MCAP unavailable: {}",
                failure.message()
            );
            let failure = failure.with_message(warning);
            super::state::update_recording_stats(stats, bus, |recording| {
                recording.derived.derivation_failed(failure.clone());
                recording.failure = Some(RecordingLifecycleError::DerivedOutput(failure));
            });
        }
    }
    bus.force_diagnostics();
}
