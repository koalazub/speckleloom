use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use mcap::records::{Metadata, op};
use native_stream_types::recording_context::{
    CONTEXT_METADATA_NAME, MAX_CONTEXT_FIELDS, MAX_CONTEXT_TEXT_BYTES, RecordingContext,
};
use native_stream_types::recording_provenance::{
    BENCH_METADATA_NAME, RECORDING_CONFIGURATION_METADATA_NAME,
};

use crate::cancellation::Cancellation;
use crate::mcap::{
    MAX_MCAP_RECORD_BYTES, MAX_RECORDING_CONFIGURATION_BYTES, MAX_RECORDING_CONFIGURATION_FIELDS,
    MAX_RECORDING_CONFIGURATION_TEXT_BYTES, RecordingCompletion,
};
use crate::observation_scan::ScanVisitor;
use crate::{ScanContext, SensorRecord};

const MAX_BENCH_FIELDS: usize = 64;
const MAX_BENCH_TEXT_BYTES: usize = 4096;
const MAX_BENCH_METADATA_BYTES: usize = 128 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum ProvenanceError {
    #[error("Recording provenance inspection cancelled")]
    Cancelled,
    #[error("{message}")]
    CompletionMarkers { message: String },
    #[error("Cannot inspect recording provenance source: {source}")]
    InspectSource {
        #[source]
        source: std::io::Error,
    },
    #[error("Recording provenance source must be a regular file")]
    NotRegularFile,
    #[error("Cannot open recording provenance source: {source}")]
    OpenSource {
        #[source]
        source: std::io::Error,
    },
    #[error("Cannot resolve recording provenance source: {source}")]
    ResolveSource {
        #[source]
        source: std::io::Error,
    },
    #[error("Recording provenance input validation failed: {message}")]
    InputValidation { message: String },
    #[error("Recording provenance scan failed: {message}")]
    Scan { message: String },
    #[error("invalid recording context metadata: {source}")]
    RecordingContext {
        #[source]
        source: native_stream_types::recording_context::RecordingContextError,
    },
    #[error("MCAP {name} metadata exceeds its {limit}-byte limit ({bytes} bytes)")]
    MetadataTooLarge {
        name: &'static str,
        bytes: usize,
        limit: usize,
    },
    #[error("MCAP {name} metadata map length does not match its record")]
    MetadataLengthMismatch { name: &'static str },
    #[error("MCAP {name} metadata exceeds {limit} fields")]
    MetadataFieldLimit { name: &'static str, limit: usize },
    #[error("MCAP {name} metadata has duplicate field {key}")]
    MetadataDuplicateField { name: &'static str, key: String },
    #[error("truncated MCAP metadata length")]
    MetadataTruncatedLength,
    #[error("MCAP metadata text exceeds {limit} bytes")]
    MetadataTextTooLong { limit: usize },
    #[error("truncated MCAP metadata text")]
    MetadataTruncatedText,
    #[error("invalid MCAP metadata UTF-8: {source}")]
    MetadataInvalidUtf8 {
        #[source]
        source: std::str::Utf8Error,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct StoredProvenance {
    pub context_metadata: Option<BTreeMap<String, String>>,
    pub configuration_metadata: Option<BTreeMap<String, String>>,
    pub bench_metadata: Option<BTreeMap<String, String>>,
    pub configuration_state_packet: Option<Vec<u8>>,
    pub device_capabilities_packet: Option<Vec<u8>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompletionClassification {
    Verified,
    LegacyUnknown,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecordingInspection {
    pub path: PathBuf,
    pub recording_context: Option<RecordingContext>,
    pub configuration_metadata: Option<BTreeMap<String, String>>,
    pub bench_metadata: Option<BTreeMap<String, String>>,
    pub configuration_state_packet: Option<Vec<u8>>,
    pub device_capabilities_packet: Option<Vec<u8>>,
    pub completion: CompletionClassification,
    pub completion_description: String,
    pub event_count: u64,
    pub trigger_count: u64,
    pub source_sha256: String,
    pub notices: Vec<String>,
}

fn check_cancelled(cancelled: &AtomicBool) -> Result<(), ProvenanceError> {
    if cancelled.load(Ordering::Acquire) {
        Err(ProvenanceError::Cancelled)
    } else {
        Ok(())
    }
}

struct InspectionVisitor<'a, F> {
    path: &'a Path,
    cancelled: &'a AtomicBool,
    checkpoint_hook: F,
    failure: Option<ProvenanceError>,
}

impl<F: FnMut()> ScanVisitor for InspectionVisitor<'_, F> {
    fn record(&mut self, _: SensorRecord, _: ScanContext) -> Result<(), String> {
        match check_cancelled(self.cancelled) {
            Ok(()) => Ok(()),
            Err(error) => {
                let message = error.to_string();
                self.failure = Some(error);
                Err(message)
            }
        }
    }

    fn checkpoint(&mut self) -> Result<(), String> {
        (self.checkpoint_hook)();
        if let Err(error) = check_cancelled(self.cancelled) {
            let message = error.to_string();
            self.failure = Some(error);
            return Err(message);
        }
        if let Err(message) = super::verify_recording_completion_markers(self.path) {
            let error = ProvenanceError::CompletionMarkers { message };
            let message = error.to_string();
            self.failure = Some(error);
            return Err(message);
        }
        Ok(())
    }

    fn check_cancelled(&self) -> Result<(), String> {
        check_cancelled(self.cancelled).map_err(|error| error.to_string())
    }

    fn retain_configuration_packets(&self) -> bool {
        true
    }
}

pub fn inspect(
    path: &Path,
    cancelled: &AtomicBool,
) -> Result<RecordingInspection, ProvenanceError> {
    inspect_with_checkpoint(path, cancelled, || {})
}

fn inspect_with_checkpoint(
    path: &Path,
    cancelled: &AtomicBool,
    checkpoint_hook: impl FnMut(),
) -> Result<RecordingInspection, ProvenanceError> {
    check_cancelled(cancelled)?;
    super::verify_recording_completion_markers(path)
        .map_err(|message| ProvenanceError::CompletionMarkers { message })?;
    if !fs::metadata(path)
        .map_err(|source| ProvenanceError::InspectSource { source })?
        .is_file()
    {
        return Err(ProvenanceError::NotRegularFile);
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let mut file = options
        .open(path)
        .map_err(|source| ProvenanceError::OpenSource { source })?;
    let identity = super::file_identity(
        &file
            .metadata()
            .map_err(|source| ProvenanceError::InspectSource { source })?,
    );
    super::verify_input_unchanged(path, &file, &identity)
        .map_err(|message| ProvenanceError::InputValidation { message })?;
    let canonical = path
        .canonicalize()
        .map_err(|source| ProvenanceError::ResolveSource { source })?;
    let mut visitor = InspectionVisitor {
        path,
        cancelled,
        checkpoint_hook,
        failure: None,
    };
    let scan = match super::scan_mcap_visiting(
        &mut file,
        &mut visitor,
        "provenance",
        None,
        Cancellation::none(),
    ) {
        Ok(scan) => scan,
        Err(message) => {
            return Err(match visitor.failure.take() {
                Some(error) => error,
                None => ProvenanceError::Scan { message },
            });
        }
    };
    check_cancelled(cancelled)?;
    super::verify_input_unchanged(path, &file, &identity)
        .map_err(|message| ProvenanceError::InputValidation { message })?;
    let stored = scan.stats.stored_provenance;
    let recording_context = stored
        .context_metadata
        .as_ref()
        .map(RecordingContext::from_metadata_checked)
        .transpose()
        .map_err(|source| ProvenanceError::RecordingContext { source })?;
    let completion = match &scan.stats.recording_completion {
        RecordingCompletion::Verified(_) => CompletionClassification::Verified,
        RecordingCompletion::LegacyUnknown => CompletionClassification::LegacyUnknown,
    };
    let mut notices = Vec::new();
    if recording_context.is_none() {
        notices.push(
            "Authoritative recording context is absent; legacy context remains unknown.".into(),
        );
    } else {
        notices.push(
            "Recording context contains operator declarations, not validated research results."
                .into(),
        );
    }
    if stored.bench_metadata.is_some() {
        notices.push("Bench metadata contains legacy declarations and mirrors; the separate recording_context record is authoritative.".into());
    }
    if stored.configuration_state_packet.is_none() {
        notices.push("Recorded configuration-state packet is unavailable; bias and threshold readback remain unavailable.".into());
    }
    if stored.device_capabilities_packet.is_none() {
        notices.push("Recorded device-capabilities packet is unavailable.".into());
    }
    if completion == CompletionClassification::LegacyUnknown {
        notices.push(
            "Acquisition completion is legacy_unknown because completion.pcapmsg is absent.".into(),
        );
    }
    check_cancelled(cancelled)?;
    super::verify_input_unchanged(path, &file, &identity)
        .map_err(|message| ProvenanceError::InputValidation { message })?;
    Ok(RecordingInspection {
        path: canonical,
        recording_context,
        configuration_metadata: stored.configuration_metadata,
        bench_metadata: stored.bench_metadata,
        configuration_state_packet: stored.configuration_state_packet,
        device_capabilities_packet: stored.device_capabilities_packet,
        completion,
        completion_description: scan.stats.recording_completion.description(),
        event_count: scan.stats.events.count,
        trigger_count: scan.stats.triggers.count,
        source_sha256: super::hex_digest(&scan.source_sha256),
        notices,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BoundedMetadataKind {
    RecordingContext,
    RecordingConfiguration,
    Bench,
}

impl BoundedMetadataKind {
    fn parse(name: &str) -> Option<Self> {
        match name {
            CONTEXT_METADATA_NAME => Some(Self::RecordingContext),
            RECORDING_CONFIGURATION_METADATA_NAME => Some(Self::RecordingConfiguration),
            BENCH_METADATA_NAME => Some(Self::Bench),
            _ => None,
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::RecordingContext => CONTEXT_METADATA_NAME,
            Self::RecordingConfiguration => RECORDING_CONFIGURATION_METADATA_NAME,
            Self::Bench => BENCH_METADATA_NAME,
        }
    }

    const fn limits(self) -> (usize, usize, usize, usize) {
        match self {
            Self::RecordingContext => (MAX_CONTEXT_FIELDS, 64, MAX_CONTEXT_TEXT_BYTES, 16 * 1024),
            Self::RecordingConfiguration => (
                MAX_RECORDING_CONFIGURATION_FIELDS,
                MAX_RECORDING_CONFIGURATION_TEXT_BYTES,
                MAX_RECORDING_CONFIGURATION_TEXT_BYTES,
                MAX_RECORDING_CONFIGURATION_BYTES,
            ),
            Self::Bench => (
                MAX_BENCH_FIELDS,
                MAX_BENCH_TEXT_BYTES,
                MAX_BENCH_TEXT_BYTES,
                MAX_BENCH_METADATA_BYTES,
            ),
        }
    }
}

pub(crate) fn bounded_metadata(
    opcode: u8,
    data: &[u8],
) -> Result<Option<Metadata>, ProvenanceError> {
    if opcode != op::METADATA {
        return Ok(None);
    }
    let mut remaining = data;
    let raw_name = take_text(&mut remaining, MAX_MCAP_RECORD_BYTES)?;
    let Some(kind) = BoundedMetadataKind::parse(&raw_name) else {
        return Ok(None);
    };
    let name = kind.name();
    let (max_fields, max_key, max_value, max_bytes) = kind.limits();
    if data.len() > max_bytes {
        return Err(ProvenanceError::MetadataTooLarge {
            name,
            bytes: data.len(),
            limit: max_bytes,
        });
    }
    let length = take_u32(&mut remaining)? as usize;
    if length != remaining.len() {
        return Err(ProvenanceError::MetadataLengthMismatch { name });
    }
    let mut fields = BTreeMap::new();
    while !remaining.is_empty() {
        if fields.len() >= max_fields {
            return Err(ProvenanceError::MetadataFieldLimit {
                name,
                limit: max_fields,
            });
        }
        let key = take_text(&mut remaining, max_key)?;
        let value = take_text(&mut remaining, max_value)?;
        if fields.insert(key.clone(), value).is_some() {
            return Err(ProvenanceError::MetadataDuplicateField { name, key });
        }
    }
    Ok(Some(Metadata {
        name: name.to_owned(),
        metadata: fields,
    }))
}

fn take_u32(data: &mut &[u8]) -> Result<u32, ProvenanceError> {
    let bytes = data
        .get(..4)
        .ok_or(ProvenanceError::MetadataTruncatedLength)?;
    let array = *bytes
        .first_chunk::<4>()
        .ok_or(ProvenanceError::MetadataTruncatedLength)?;
    let value = u32::from_le_bytes(array);
    *data = data
        .get(4..)
        .ok_or(ProvenanceError::MetadataTruncatedLength)?;
    Ok(value)
}

fn take_text(data: &mut &[u8], limit: usize) -> Result<String, ProvenanceError> {
    let length = take_u32(data)? as usize;
    if length > limit {
        return Err(ProvenanceError::MetadataTextTooLong { limit });
    }
    let value = data
        .get(..length)
        .ok_or(ProvenanceError::MetadataTruncatedText)?;
    let value = std::str::from_utf8(value)
        .map_err(|source| ProvenanceError::MetadataInvalidUtf8 { source })?
        .to_owned();
    *data = data
        .get(length..)
        .ok_or(ProvenanceError::MetadataTruncatedText)?;
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use native_stream_types::{NativeBatch, NativeDeviceInfo, NativeEvent};
    use std::{
        fs::{self, File},
        sync::Arc,
        time::{Duration, Instant},
    };

    fn fixture(path: &Path) {
        let mut recorder = native_recording::NativeRecorder::start(
            path,
            &NativeDeviceInfo {
                name: "synthetic-provenance-fixture".into(),
                serial: "synthetic".into(),
                width: 1,
                height: 1,
            },
            None,
        )
        .unwrap();
        recorder
            .submit(Arc::new(NativeBatch {
                events: vec![NativeEvent {
                    t_us: 1,
                    x: 0,
                    y: 0,
                    on: true,
                }],
                triggers: Vec::new(),
                sensor_clock_us: 1,
                received_at: Instant::now(),
                health: None,
            }))
            .unwrap();
        recorder.finish().unwrap();
    }

    #[test]
    fn provenance_local_cancellation_stops_during_scan_and_at_record_callbacks() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cancel.mcap");
        fixture(&path);
        let original = fs::read(&path).unwrap();
        let cancelled = AtomicBool::new(false);
        let mut checkpoints = 0;
        let error = inspect_with_checkpoint(&path, &cancelled, || {
            checkpoints += 1;
            if checkpoints == 4 {
                cancelled.store(true, Ordering::Release);
            }
        })
        .unwrap_err();
        assert!(matches!(error, ProvenanceError::Cancelled));
        assert_eq!(checkpoints, 4);
        let mut visitor = InspectionVisitor {
            path: &path,
            cancelled: &cancelled,
            checkpoint_hook: || {},
            failure: None,
        };
        assert!(
            visitor
                .record(
                    SensorRecord::Event(NativeEvent {
                        t_us: 1,
                        x: 0,
                        y: 0,
                        on: true,
                    }),
                    ScanContext {
                        geometry: None,
                        event_channel_declared: true,
                        trigger_channel_declared: false
                    }
                )
                .is_err()
        );
        assert!(matches!(
            inspect(&path, &cancelled).unwrap_err(),
            ProvenanceError::Cancelled
        ));
        assert_eq!(
            inspect(&path, &AtomicBool::new(false)).unwrap().event_count,
            1
        );
        assert_eq!(fs::read(&path).unwrap(), original);
    }

    #[test]
    fn provenance_rejects_source_mutation_or_replacement_during_scan() {
        let directory = tempfile::tempdir().unwrap();
        for replacement in [false, true] {
            let path = directory.path().join(format!("changed-{replacement}.mcap"));
            fixture(&path);
            let original = fs::read(&path).unwrap();
            let modified = path.metadata().unwrap().modified().unwrap();
            let mut checkpoints = 0;
            let error = inspect_with_checkpoint(&path, &AtomicBool::new(false), || {
                checkpoints += 1;
                if checkpoints != 4 {
                    return;
                }
                if replacement {
                    let previous = path.with_extension("previous");
                    fs::rename(&path, &previous).unwrap();
                    fs::copy(previous, &path).unwrap();
                } else {
                    File::options()
                        .write(true)
                        .open(&path)
                        .unwrap()
                        .set_times(
                            fs::FileTimes::new().set_modified(modified + Duration::from_secs(1)),
                        )
                        .unwrap();
                }
            })
            .unwrap_err();
            assert!(
                matches!(error, ProvenanceError::InputValidation { .. }),
                "{error}"
            );
            assert_eq!(fs::read(&path).unwrap(), original);
        }
    }

    #[test]
    fn provenance_rechecks_markers_during_full_scan() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("marker.mcap");
        fixture(&path);
        let original = fs::read(&path).unwrap();
        for suffix in [".incomplete", ".incomplete.recovery"] {
            let marker = PathBuf::from(format!("{}{suffix}", path.display()));
            let mut checkpoints = 0;
            let error = inspect_with_checkpoint(&path, &AtomicBool::new(false), || {
                checkpoints += 1;
                if checkpoints == 4 {
                    fs::write(&marker, b"unconfirmed fixture").unwrap();
                }
            })
            .unwrap_err();
            assert!(
                matches!(error, ProvenanceError::CompletionMarkers { .. }),
                "{error}"
            );
            assert_eq!(checkpoints, 4);
            fs::remove_file(marker).unwrap();
        }
        assert_eq!(fs::read(&path).unwrap(), original);
    }

    fn metadata_record(name: &str, fields: &[(&str, &[u8])]) -> Vec<u8> {
        let mut payload = Vec::new();
        for (key, value) in fields {
            payload.extend_from_slice(&(key.len() as u32).to_le_bytes());
            payload.extend_from_slice((*key).as_bytes());
            payload.extend_from_slice(&(value.len() as u32).to_le_bytes());
            payload.extend_from_slice(*value);
        }
        let mut record = Vec::new();
        record.extend_from_slice(&(name.len() as u32).to_le_bytes());
        record.extend_from_slice(name.as_bytes());
        record.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        record.extend_from_slice(&payload);
        record
    }

    #[test]
    fn provenance_metadata_failures_are_typed_and_preserve_sources() -> anyhow::Result<()> {
        let error = bounded_metadata(
            mcap::records::op::METADATA,
            &metadata_record("bench", &[("k", &[0xff_u8][..])]),
        )
        .expect_err("invalid UTF-8 metadata must fail");
        assert!(matches!(
            &error,
            ProvenanceError::MetadataInvalidUtf8 { .. }
        ));
        assert!(std::error::Error::source(&error).is_some());

        let error = bounded_metadata(
            mcap::records::op::METADATA,
            &metadata_record("bench", &[("k", b"a".as_slice()), ("k", b"b".as_slice())]),
        )
        .expect_err("duplicate metadata field must fail");
        let ProvenanceError::MetadataDuplicateField { name, key } = &error else {
            return Err(anyhow::anyhow!("unexpected metadata error: {error}"));
        };
        assert_eq!(*name, "bench");
        assert_eq!(key.as_str(), "k");

        let mut truncated = Vec::new();
        truncated.extend_from_slice(&5_u32.to_le_bytes());
        truncated.extend_from_slice(b"bench");
        let error = bounded_metadata(mcap::records::op::METADATA, &truncated)
            .expect_err("truncated metadata must fail");
        assert!(matches!(
            error,
            ProvenanceError::MetadataTruncatedLength
        ));
        Ok(())
    }
}
