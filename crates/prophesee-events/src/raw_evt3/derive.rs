use std::{
    borrow::Cow,
    collections::BTreeMap,
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};

use capture_protocol_core::configuration::NATIVE_DECODER_IDENTITY;
use flatbuffers::FlatBufferBuilder;
use mcap::{
    Attachment, Compression, WriteOptions, Writer as McapWriter,
    records::{MessageHeader, Metadata},
};
use native_raw_evt3::{
    AttachmentKind, CONTAINER_NAME, CompletionMarker, ContainerHeader, ContainerVersion,
    EMPTY_MANIFEST_VALUE, EvidenceManifest, HostClockContract, RawEvt3Attachment, RawEvt3Stream,
    RawEvt3StreamItem, RawEvt3StreamSummary, SourceKind,
};
use native_stream_types::clock::{
    ClockAnchor, ClockAnchorError, ClockAnchorMethod, ClockAnchorSampler, ClockAnchorSequenceError,
    ClockDomain,
};
use native_stream_types::recording_context::{
    CONTEXT_FIELD_SCHEMA, CONTEXT_METADATA_NAME, CONTEXT_METADATA_PREFIX, ContextFieldDescriptor,
    ContextMetadataPart, ContextUnit, ContextValue, ContextValueState, RecordingContext,
    RecordingIntent,
};
use native_stream_types::recording_provenance::{
    BENCH_METADATA_NAME, BENCH_METADATA_PREFIX, ProvenanceSnapshotKind, ProvenanceStatus,
    RECORDING_CONFIGURATION_METADATA_NAME, RECORDING_CONFIGURATION_METADATA_PREFIX,
    RecordingProvenanceKey, SnapshotMetadata,
};
use native_stream_types::{
    MAX_NATIVE_BATCH_EVENTS, NativeEvent, NativeTrigger, decode_lvdt_batch, decode_piezo_batch,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::wire;

use super::{
    checkpoint::{CheckpointBinding, CheckpointIndex},
    decode::{DEFAULT_CHECKPOINT_INTERVAL_BLOCKS, Evt3Decoder, SensorClockSeed},
    rates::{DerivedRates, RATE_PAYLOAD_MAX_BYTES},
    sidecar::{CheckpointSidecarError, checkpoint_sidecar_path, write_checkpoint_sidecar},
    source::hash_file,
};

use native_stream_types::mcap_contract::{
    CLOCK_ANCHOR_CHANNEL, EVENT_CHANNEL, EVENT_HEADER_BYTES, EVENT_RECORD_BYTES, FRAME_CHANNEL,
    LVDT_CHANNEL, MESSAGE_ENCODING, PIEZO_CHANNEL, RATE_CHANNEL, TRIGGER_CHANNEL,
};

const EVENT_SCHEMA_NAME: &str = EVENT_CHANNEL.schema_name;
const TRIGGER_SCHEMA_NAME: &str = TRIGGER_CHANNEL.schema_name;
const RATE_SCHEMA_NAME: &str = RATE_CHANNEL.schema_name;
const FRAME_SCHEMA_NAME: &str = FRAME_CHANNEL.schema_name;
const EVENT_SCHEMA_DATA: &[u8] = EVENT_CHANNEL.schema;
const TRIGGER_SCHEMA_DATA: &[u8] = TRIGGER_CHANNEL.schema;
const RATE_SCHEMA_DATA: &[u8] = RATE_CHANNEL.schema;
const FRAME_SCHEMA_DATA: &[u8] = FRAME_CHANNEL.schema;
const PIEZO_SCHEMA_NAME: &str = PIEZO_CHANNEL.schema_name;
const PIEZO_SCHEMA_DATA: &[u8] = PIEZO_CHANNEL.schema;
const LVDT_SCHEMA_NAME: &str = LVDT_CHANNEL.schema_name;
const LVDT_SCHEMA_DATA: &[u8] = LVDT_CHANNEL.schema;
const CLOCK_ANCHOR_SCHEMA_NAME: &str = CLOCK_ANCHOR_CHANNEL.schema_name;
const CLOCK_ANCHOR_SCHEMA_DATA: &[u8] = CLOCK_ANCHOR_CHANNEL.schema;
const MAX_PIEZO_SPOOL_RECORD_BYTES: usize = 1024 * 1024;
const MAX_LVDT_SPOOL_RECORD_BYTES: usize = 1024 * 1024;
const CHUNK_SIZE_BYTES: u64 = 1024 * 1024;
pub const DERIVATION_VERSION: &str = "raw-evt3-to-mcap-v1";
const INCOMPLETE_SUFFIX: &str = ".incomplete";
const RAW_MANIFEST_CHUNK_FIELDS: usize = 32;
const MAX_COMPLETION_PACKET_BYTES: usize = 64 * 1024;
const CONFIGURATION_STATE_ATTACHMENT_NAME: &str = "configuration-state.pcapmsg";
const DEVICE_CAPABILITIES_ATTACHMENT_NAME: &str = "device-capabilities.pcapmsg";
const ATTACHMENT_MEDIA_TYPE: &str = "application/x-flatbuffers";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RawDerivationAttachmentEvidence {
    Reproduced,
    Partial,
    Absent,
    LegacyUnavailable,
}

impl RawDerivationAttachmentEvidence {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Reproduced => "reproduced_from_raw_evt3_evidence_v2",
            Self::Partial => "partial_from_raw_evt3_evidence_v2",
            Self::Absent => "absent_from_raw_evt3_evidence_v2",
            Self::LegacyUnavailable => "unavailable_in_raw_evt3_evidence_v1",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RawDerivationDeclarationState {
    ReconciledFromContainerAttachments,
    StrippedLegacyV1,
}

impl RawDerivationDeclarationState {
    const fn as_str(self) -> &'static str {
        match self {
            Self::ReconciledFromContainerAttachments => "reconciled_from_container_attachments",
            Self::StrippedLegacyV1 => "stripped_legacy_v1",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DerivationError {
    #[error("raw EVT3 checkpoint interval must be positive")]
    ZeroCheckpointInterval,
    #[error("raw EVT3 container and derived output cannot be the same path")]
    SamePath,
    #[error("derived MCAP destination already exists: {path}")]
    OutputExists { path: PathBuf },
    #[error("derived MCAP incomplete marker already exists: {path}")]
    OutputMarkerExists { path: PathBuf },
    #[error(transparent)]
    Source(#[from] super::source::RawEvt3ReadError),
    #[error(transparent)]
    Raw(#[from] native_raw_evt3::RawEvt3Error),
    #[error(transparent)]
    Decode(#[from] super::decode::Evt3DecodeError),
    #[error(transparent)]
    CheckpointSidecar(#[from] CheckpointSidecarError),
    #[error("derived checkpoint sidecar already exists: {path}")]
    CheckpointSidecarExists { path: PathBuf },
    #[error("derived checkpoint sidecar path would replace the raw EVT3 container: {path}")]
    CheckpointSidecarIsContainer { path: PathBuf },
    #[error(transparent)]
    Publication(#[from] OutputReservationError),
    #[error("raw EVT3 replay-source containers cannot be derived as native capture MCAP")]
    ReplaySource,
    #[error(
        "raw EVT3 {kind} attachment is named {actual:?}; the established MCAP attachment name is {expected:?}"
    )]
    AttachmentNameMismatch {
        kind: &'static str,
        actual: String,
        expected: &'static str,
    },
    #[error(
        "raw EVT3 container block sequence {found} does not follow the expected {expected}; strict derivation requires a contiguous recovered recording"
    )]
    SequenceDiscontinuity { expected: u64, found: u64 },
    #[error("raw EVT3 block summary disagrees with decoded records")]
    BlockSummaryMismatch,
    #[error("raw EVT3 sensor width exceeds uint16")]
    SensorWidthOverflow,
    #[error("raw EVT3 sensor height exceeds uint16")]
    SensorHeightOverflow,
    #[error(
        "raw EVT3 completion timestamp {completed_unix_ns} precedes container creation {created_unix_ns}"
    )]
    CompletionPrecedesCreation {
        created_unix_ns: u64,
        completed_unix_ns: u64,
    },
    #[error("raw EVT3 creation timestamp is invalid: {source}")]
    InvalidCreationTimestamp {
        #[source]
        source: time::error::ComponentRange,
    },
    #[error("cannot format raw EVT3 creation timestamp: {source}")]
    FormatCreationTimestamp {
        #[source]
        source: time::error::Format,
    },
    #[error("cannot synchronize derived MCAP output: {source}")]
    SyncDerivedOutput {
        #[source]
        source: std::io::Error,
    },
    #[error("cannot inspect derived checkpoint sidecar: {source}")]
    InspectCheckpointSidecar {
        #[source]
        source: std::io::Error,
    },
    #[error("cannot inspect derived MCAP output: {source}")]
    InspectDerivedOutput {
        #[source]
        source: std::io::Error,
    },
    #[error("cannot remove derived checkpoint sidecar {path}: {source}")]
    RemoveCheckpointSidecar {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{primary}; checkpoint sidecar cleanup failed: {cleanup}")]
    PublicationCleanupFailed {
        #[source]
        primary: Box<DerivationError>,
        cleanup: Box<DerivationError>,
    },
    #[error(
        "manifest EVT3 initial state timestamp {initial_state_us} disagrees with manifest sensor clock start {manifest_clock_us}"
    )]
    ManifestInitialStateMismatch {
        manifest_clock_us: u64,
        initial_state_us: u64,
    },
    #[error("EVT3 initial state sensor time {sensor_time_us} is outside the valid clock range")]
    SensorClockInvalid { sensor_time_us: u64 },
    #[error("raw EVT3 block sequence exceeds uint64")]
    BlockSequenceOverflow,
    #[error("raw EVT3 stream ended without a completion record")]
    MissingCompletionRecord,
    #[error("derived MCAP writer initialization failed: {source}")]
    InitializeMcapWriter {
        #[source]
        source: mcap::McapError,
    },
    #[error("derived MCAP metadata write failed for {name}: {source}")]
    WriteMcapMetadata {
        name: String,
        #[source]
        source: mcap::McapError,
    },
    #[error("derived MCAP attachment write failed for {name}: {source}")]
    WriteMcapAttachment {
        name: String,
        #[source]
        source: mcap::McapError,
    },
    #[error("derived MCAP schema registration failed for {schema}: {source}")]
    RegisterMcapSchema {
        schema: &'static str,
        #[source]
        source: mcap::McapError,
    },
    #[error("derived MCAP channel registration failed for {topic}: {source}")]
    RegisterMcapChannel {
        topic: &'static str,
        #[source]
        source: mcap::McapError,
    },
    #[error("derived MCAP summary finalization failed: {source}")]
    FinalizeMcapSummary {
        #[source]
        source: mcap::McapError,
    },
    #[error("derived MCAP message write failed: {source}")]
    WriteMcapMessage {
        #[source]
        source: mcap::McapError,
    },
    #[error("cannot flush derived MCAP output: {source}")]
    FlushDerivedOutput {
        #[source]
        source: std::io::Error,
    },
    #[error("derived {channel} channel was not registered")]
    MissingDerivedChannel { channel: &'static str },
    #[error("derived piezo channel was not registered")]
    MissingPiezoChannel,
    #[error("derived lvdt channel was not registered")]
    MissingLvdtChannel,
    #[error("LVDT spool derivation requires the shared process host monotonic clock contract")]
    LvdtSpoolRequiresSharedHostClock,
    #[error("clock anchor sequence failed: {source}")]
    ClockAnchorSequence {
        #[source]
        source: ClockAnchorSequenceError,
    },
    #[error("clock anchor encoding failed: {source}")]
    ClockAnchorEncode {
        #[source]
        source: ClockAnchorError,
    },
    #[error("raw EVT3 bench metadata exceeds {limit} fields ({count} fields)")]
    BenchFieldLimit { count: usize, limit: usize },
    #[error("raw EVT3 recording configuration exceeds {limit} fields ({count} fields)")]
    ConfigurationFieldLimit { count: usize, limit: usize },
    #[error("raw EVT3 bench {key} value {value:?} is not an integer: {source}")]
    InvalidBenchInteger {
        key: &'static str,
        value: String,
        #[source]
        source: std::num::ParseIntError,
    },
    #[error("raw EVT3 bench {key} {value} disagrees with container geometry {expected}")]
    BenchGeometryMismatch {
        key: &'static str,
        value: u32,
        expected: u32,
    },
    #[error("raw EVT3 bench {key} value {value:?} is not {expected:?}")]
    BenchFieldMismatch {
        key: &'static str,
        value: String,
        expected: &'static str,
    },
    #[error("invalid raw EVT3 recording context metadata: {source}")]
    RecordingContext {
        #[source]
        source: native_stream_types::recording_context::RecordingContextError,
    },
    #[error("raw EVT3 recording provenance validation failed: {message}")]
    ProvenanceValidation { message: String },
    #[error("raw EVT3 provenance attachment is invalid: {message}")]
    ProvenanceAttachment { message: String },
    #[error("piezo spool {path} could not be opened: {source}")]
    PiezoSpoolOpen {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("piezo spool {path} ends inside a record header")]
    PiezoSpoolTruncatedHeader { path: PathBuf },
    #[error("cannot read piezo spool {path}: {source}")]
    PiezoSpoolRead {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("piezo spool {path} has invalid record length {length}")]
    PiezoSpoolRecordLength { path: PathBuf, length: usize },
    #[error("cannot read piezo spool {path} record: {source}")]
    PiezoSpoolReadRecord {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("piezo spool {path} payload is invalid: {source}")]
    PiezoSpoolPayload {
        path: PathBuf,
        #[source]
        source: native_stream_types::PiezoCodecError,
    },
    #[error("piezo spool {path} timestamps regress")]
    PiezoSpoolTimestampRegression { path: PathBuf },
    #[error("lvdt spool {path} could not be opened: {source}")]
    LvdtSpoolOpen {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("lvdt spool {path} ends inside a record header")]
    LvdtSpoolTruncatedHeader { path: PathBuf },
    #[error("cannot read lvdt spool {path}: {source}")]
    LvdtSpoolRead {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("lvdt spool {path} has invalid record length {length}")]
    LvdtSpoolRecordLength { path: PathBuf, length: usize },
    #[error("cannot read lvdt spool {path} record: {source}")]
    LvdtSpoolReadRecord {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("lvdt spool {path} payload is invalid: {source}")]
    LvdtSpoolPayload {
        path: PathBuf,
        #[source]
        source: native_stream_types::LvdtCodecError,
    },
    #[error("lvdt spool {path} host timestamps regress")]
    LvdtSpoolTimestampRegression { path: PathBuf },
    #[error("derived event fragment count is invalid: {source}")]
    EventFragmentCountInvalid {
        #[source]
        source: std::num::TryFromIntError,
    },
    #[error("derived event timestamp {timestamp_us} precedes fragment base {base_timestamp_us}")]
    EventDeltaRegression {
        base_timestamp_us: u64,
        timestamp_us: u64,
    },
    #[error("derived event delta for timestamp {timestamp_us} exceeds EVB1 uint32")]
    EventDeltaOverflow {
        timestamp_us: u64,
        #[source]
        source: std::num::TryFromIntError,
    },
    #[error("derived trigger fragment count is invalid: {source}")]
    TriggerFragmentCountInvalid {
        #[source]
        source: std::num::TryFromIntError,
    },
    #[error("derived MCAP message sequence exceeds uint32")]
    MessageSequenceOverflow,
    #[error("derived completion elapsed seconds {elapsed_seconds} must be finite and nonnegative")]
    InvalidCompletionElapsed { elapsed_seconds: f64 },
    #[error("derived completion attachment is {bytes} bytes; limit is {limit}")]
    CompletionAttachmentTooLarge { bytes: usize, limit: usize },
}

#[derive(Debug, thiserror::Error)]
pub enum OutputReservationError {
    #[error("derived MCAP destination already exists: {path}")]
    DestinationExists { path: PathBuf },
    #[error("cannot create derived-output incomplete marker {path}: {source}")]
    MarkerCreate {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot write incomplete marker: {source}")]
    MarkerWrite {
        #[source]
        source: std::io::Error,
    },
    #[error("cannot sync incomplete marker: {source}")]
    MarkerSync {
        #[source]
        source: std::io::Error,
    },
    #[error("cannot create derived MCAP output {path}: {source}")]
    OutputCreate {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot remove derived-output incomplete marker {path}: {source}")]
    MarkerRemove {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot sync derived-output directory: {source}")]
    DirectorySync {
        #[source]
        source: std::io::Error,
    },
    #[error("cannot prepare derived-output incomplete marker {path}: {source}{cleanup}")]
    MarkerPreparation {
        path: PathBuf,
        #[source]
        source: Box<OutputReservationError>,
        cleanup: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DerivationOptions {
    pub checkpoint_interval_blocks: u32,
}

impl DerivationOptions {
    pub const DEFAULT: Self = Self {
        checkpoint_interval_blocks: DEFAULT_CHECKPOINT_INTERVAL_BLOCKS,
    };
}

impl Default for DerivationOptions {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RawDerivationReport {
    pub output: PathBuf,
    pub container_name: String,
    pub container_version: u16,
    pub container_sha256: String,
    pub container_bytes: u64,
    pub session_id: String,
    pub source_kind: String,
    pub source_model: String,
    pub source_name: String,
    pub source_serial: String,
    pub created_unix_ns: u64,
    pub completed_unix_ns: u64,
    pub capture_elapsed_seconds: f64,
    pub block_count: u64,
    pub evt3_payload_bytes: u64,
    pub completion_payload_crc32: u32,
    pub manifest_entry_count: usize,
    pub attachment_count: usize,
    pub reproduced_attachments: Vec<String>,
    pub unavailable_attachments: Vec<String>,
    pub event_count: u64,
    pub trigger_count: u64,
    pub first_event_us: Option<u64>,
    pub last_event_us: Option<u64>,
    pub first_trigger_us: Option<u64>,
    pub last_trigger_us: Option<u64>,
    pub first_receipt_unix_ns: Option<u64>,
    pub last_receipt_unix_ns: Option<u64>,
    pub checkpoint_index: CheckpointIndex,
    pub checkpoint_sidecar: PathBuf,
    pub checkpoint_sidecar_bytes: u64,
    pub resynchronisations: u64,
    pub suppressed_events: u64,
    pub suppressed_triggers: u64,
    pub sensor_clock_seed_source: &'static str,
    pub sensor_clock_seed_us: Option<u64>,
    pub piezo_sample_count: u64,
    pub lvdt_sample_count: u64,
    pub clock_anchor_count: u64,
    pub host_clock_contract: &'static str,
    pub output_bytes: u64,
}

struct DerivedProvenance {
    bench: BTreeMap<String, String>,
    configuration: BTreeMap<String, String>,
    context: Option<BTreeMap<String, String>>,
    raw_manifest: BTreeMap<String, String>,
    device_attachment: Vec<u8>,
    attachments: Vec<DerivedAttachment>,
    unavailable_attachments: Vec<String>,
    attachment_evidence: RawDerivationAttachmentEvidence,
    provenance_declarations: RawDerivationDeclarationState,
    manifest_entry_count: usize,
}

struct DerivedAttachment {
    name: &'static str,
    data: Vec<u8>,
}

struct DeclaredAttachment {
    attachment: Option<DerivedAttachment>,
    evidence: Option<crate::ProvenanceAttachment>,
    declarations: Vec<(RecordingProvenanceKey, String)>,
}

struct ChannelIds {
    events: u16,
    triggers: u16,
    rates: u16,
    piezo: Option<u16>,
    lvdt: Option<u16>,
    clock_anchors: u16,
}

pub fn derive_raw_evt3_container(
    container: &Path,
    output: &Path,
    options: &DerivationOptions,
) -> Result<RawDerivationReport, DerivationError> {
    derive_raw_evt3_container_with_spools(container, output, options, None, None)
}

pub fn derive_raw_evt3_container_with_piezo(
    container: &Path,
    output: &Path,
    options: &DerivationOptions,
    piezo_spool: Option<&Path>,
) -> Result<RawDerivationReport, DerivationError> {
    derive_raw_evt3_container_with_spools(container, output, options, piezo_spool, None)
}

pub fn derive_raw_evt3_container_with_spools(
    container: &Path,
    output: &Path,
    options: &DerivationOptions,
    piezo_spool: Option<&Path>,
    lvdt_spool: Option<&Path>,
) -> Result<RawDerivationReport, DerivationError> {
    if options.checkpoint_interval_blocks == 0 {
        return Err(DerivationError::ZeroCheckpointInterval);
    }
    if container == output {
        return Err(DerivationError::SamePath);
    }
    if output.exists() {
        return Err(DerivationError::OutputExists {
            path: output.to_path_buf(),
        });
    }
    let marker = marker_path(output);
    if fs::symlink_metadata(&marker).is_ok() {
        return Err(DerivationError::OutputMarkerExists { path: marker });
    }
    let sidecar = checkpoint_sidecar_path(output);
    if sidecar == container {
        return Err(DerivationError::CheckpointSidecarIsContainer { path: sidecar });
    }
    if fs::symlink_metadata(&sidecar).is_ok() {
        return Err(DerivationError::CheckpointSidecarExists { path: sidecar });
    }
    let stream = RawEvt3Stream::open(container)?;
    let host_clock_contract = stream.manifest().host_clock_contract()?;
    if lvdt_spool.is_some()
        && host_clock_contract != HostClockContract::SharedProcessHostMonotonicV1
    {
        return Err(DerivationError::LvdtSpoolRequiresSharedHostClock);
    }
    let provenance = build_provenance(stream.header(), stream.manifest(), stream.attachments())?;
    let source_sha256 = hash_file(container)?;
    let header = stream.header().clone();
    let (mut guard, file) = OutputReservation::reserve(output)?;
    let (mut report, committed_file) = write_derivation(
        &header,
        stream,
        source_sha256,
        &provenance,
        options,
        file,
        DerivationSpools {
            piezo: piezo_spool,
            lvdt: lvdt_spool,
        },
    )?;
    committed_file
        .sync_all()
        .map_err(|source| DerivationError::SyncDerivedOutput { source })?;
    drop(committed_file);
    write_checkpoint_sidecar(&sidecar, &report.checkpoint_index)?;
    if let Err(error) = guard.commit() {
        let primary = DerivationError::Publication(error);
        return Err(match remove_sidecar(&sidecar) {
            Ok(()) => primary,
            Err(cleanup) => DerivationError::PublicationCleanupFailed {
                primary: Box::new(primary),
                cleanup: Box::new(cleanup),
            },
        });
    }
    report.output = output.to_path_buf();
    report.checkpoint_sidecar = sidecar.clone();
    report.checkpoint_sidecar_bytes = fs::metadata(&sidecar)
        .map_err(|source| DerivationError::InspectCheckpointSidecar { source })?
        .len();
    let output_bytes = fs::metadata(output)
        .map_err(|source| DerivationError::InspectDerivedOutput { source })?
        .len();
    Ok(RawDerivationReport {
        output_bytes,
        ..report
    })
}

fn remove_sidecar(path: &Path) -> Result<(), DerivationError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(DerivationError::RemoveCheckpointSidecar {
            path: path.to_path_buf(),
            source,
        }),
    }
}

struct DerivedBlockWriter<'a> {
    writer: &'a mut McapWriter<File>,
    channels: &'a ChannelIds,
    scratch: &'a mut Vec<u8>,
    rate_payload: &'a mut Vec<u8>,
    rates: &'a mut DerivedRates,
    clock_anchors: &'a mut ClockAnchorSampler,
    sequence: &'a mut u32,
}

impl DerivedBlockWriter<'_> {
    fn write_block(
        &mut self,
        events: &[NativeEvent],
        triggers: &[NativeTrigger],
        log_time: u64,
    ) -> Result<(), DerivationError> {
        let writer = &mut *self.writer;
        let channels = self.channels;
        let scratch = &mut *self.scratch;
        let rate_payload = &mut *self.rate_payload;
        let rates = &mut *self.rates;
        let sequence = &mut *self.sequence;
        write_events(writer, channels.events, events, scratch, sequence, log_time)?;
        write_triggers(
            writer,
            channels.triggers,
            triggers,
            scratch,
            sequence,
            log_time,
        )?;
        rates.add(events, triggers, rate_payload, |payload| {
            write_message(writer, channels.rates, payload, sequence, log_time)
        })?;
        Ok(())
    }

    fn observe_camera_anchor(
        &mut self,
        source_us: u64,
        host_monotonic_ns: u64,
        host_wall_unix_ns: u64,
        log_time: u64,
    ) -> Result<(), DerivationError> {
        let anchor = ClockAnchor {
            source_domain: ClockDomain::CameraSensorUs,
            method: ClockAnchorMethod::RawBlockReceipt,
            source_us,
            host_monotonic_ns,
            host_wall_unix_ns: Some(host_wall_unix_ns),
        };
        let Some(anchor) = self
            .clock_anchors
            .observe(anchor)
            .map_err(|source| DerivationError::ClockAnchorSequence { source })?
        else {
            return Ok(());
        };
        write_clock_anchor(self.writer, self.channels, anchor, self.sequence, log_time)
    }
}

fn write_clock_anchor(
    writer: &mut McapWriter<File>,
    channels: &ChannelIds,
    anchor: ClockAnchor,
    sequence: &mut u32,
    log_time: u64,
) -> Result<(), DerivationError> {
    let encoded = anchor
        .encode()
        .map_err(|source| DerivationError::ClockAnchorEncode { source })?;
    write_message(writer, channels.clock_anchors, &encoded, sequence, log_time)
}

#[derive(Clone, Copy)]
struct DerivationSpools<'a> {
    piezo: Option<&'a Path>,
    lvdt: Option<&'a Path>,
}

fn write_derivation(
    header: &ContainerHeader,
    mut stream: RawEvt3Stream,
    source_sha256: [u8; 32],
    provenance: &DerivedProvenance,
    options: &DerivationOptions,
    file: File,
    spools: DerivationSpools<'_>,
) -> Result<(RawDerivationReport, File), DerivationError> {
    let DerivationSpools {
        piezo: piezo_spool,
        lvdt: lvdt_spool,
    } = spools;
    let host_clock_contract = stream.manifest().host_clock_contract()?;
    if lvdt_spool.is_some()
        && host_clock_contract != HostClockContract::SharedProcessHostMonotonicV1
    {
        return Err(DerivationError::LvdtSpoolRequiresSharedHostClock);
    }
    let Ok(width) = u16::try_from(header.geometry.width_px()) else {
        return Err(DerivationError::SensorWidthOverflow);
    };
    let Ok(height) = u16::try_from(header.geometry.height_px()) else {
        return Err(DerivationError::SensorHeightOverflow);
    };
    let mut writer = McapWriter::with_options(file, writer_options())
        .map_err(|source| DerivationError::InitializeMcapWriter { source })?;
    let channels = write_initial_records(
        &mut writer,
        provenance,
        header.created_unix_ns,
        piezo_spool.is_some(),
        lvdt_spool.is_some(),
    )?;
    let manifest_sensor_clock = stream.manifest().sensor_clock_start()?;
    let manifest_initial_state = stream.manifest().evt3_initial_state()?;
    let (mut decoder, mut time_basis) = match manifest_initial_state {
        Some(state) => {
            if let Some(manifest_clock) = manifest_sensor_clock
                && manifest_clock.get() != state.sensor_time_us
            {
                return Err(DerivationError::ManifestInitialStateMismatch {
                    manifest_clock_us: manifest_clock.get(),
                    initial_state_us: state.sensor_time_us,
                });
            }
            let decoder = Evt3Decoder::with_initial_state(
                width,
                height,
                options.checkpoint_interval_blocks,
                state,
            )?;
            let seed = if state.sensor_time_us == 0 {
                TimeBasis::Seeded(SensorClockSeed::ManifestZero)
            } else {
                TimeBasis::Seeded(SensorClockSeed::Manifest(
                    native_raw_evt3::SensorClockStartMicros::new(state.sensor_time_us).ok_or(
                        DerivationError::SensorClockInvalid {
                            sensor_time_us: state.sensor_time_us,
                        },
                    )?,
                ))
            };
            (decoder, seed)
        }
        None => {
            let decoder = Evt3Decoder::with_sensor_clock(
                width,
                height,
                options.checkpoint_interval_blocks,
                manifest_sensor_clock,
            )?;
            let time_basis = match manifest_sensor_clock {
                Some(start) => TimeBasis::Seeded(SensorClockSeed::Manifest(start)),
                None => TimeBasis::AwaitingFirstBlock,
            };
            (decoder, time_basis)
        }
    };
    let mut events = Vec::new();
    let mut triggers = Vec::new();
    let mut scratch =
        Vec::with_capacity(EVENT_HEADER_BYTES + MAX_NATIVE_BATCH_EVENTS * EVENT_RECORD_BYTES);
    let mut rate_payload = Vec::with_capacity(RATE_PAYLOAD_MAX_BYTES);
    let mut rates = DerivedRates::default();
    let mut clock_anchors = ClockAnchorSampler::default();
    let mut sequence = 0_u32;
    let mut last_log_time = header.created_unix_ns;
    let mut expected_sequence = 0_u64;
    let stream_summary = {
        let mut block_writer = DerivedBlockWriter {
            writer: &mut writer,
            channels: &channels,
            scratch: &mut scratch,
            rate_payload: &mut rate_payload,
            rates: &mut rates,
            clock_anchors: &mut clock_anchors,
            sequence: &mut sequence,
        };
        loop {
            let item = stream.next_item()?;
            match item {
                Some(RawEvt3StreamItem::Block(block)) => {
                    let block: super::source::RawBlock = block.into();
                    if block.sequence != expected_sequence {
                        return Err(DerivationError::SequenceDiscontinuity {
                            expected: expected_sequence,
                            found: block.sequence,
                        });
                    }
                    if matches!(time_basis, TimeBasis::AwaitingFirstBlock) {
                        time_basis = TimeBasis::Seeded(
                            decoder
                                .seed_from_first_block(&block.payload)?
                                .map_or(SensorClockSeed::None, SensorClockSeed::FirstBlock),
                        );
                    }
                    expected_sequence = expected_sequence
                        .checked_add(1)
                        .ok_or(DerivationError::BlockSequenceOverflow)?;
                    let summary = decoder.decode_block(&block, &mut events, &mut triggers)?;
                    if summary.events != events.len() || summary.triggers != triggers.len() {
                        return Err(DerivationError::BlockSummaryMismatch);
                    }
                    last_log_time = block.receipt_unix_ns;
                    block_writer.write_block(&events, &triggers, last_log_time)?;
                    block_writer.observe_camera_anchor(
                        summary.sensor_clock_us,
                        block.receipt_monotonic_ns,
                        block.receipt_unix_ns,
                        last_log_time,
                    )?;
                }
                Some(RawEvt3StreamItem::Complete(_)) => break stream.finish()?,
                None => {
                    return Err(DerivationError::MissingCompletionRecord);
                }
            }
        }
    };
    decoder.capture_final_checkpoint()?;
    let completion = stream_summary.completion;
    let capture_elapsed_seconds = completion_elapsed_seconds(header, &completion)?;
    rates.finish(&mut rate_payload, |payload| {
        write_message(
            &mut writer,
            channels.rates,
            payload,
            &mut sequence,
            last_log_time,
        )
    })?;
    let piezo_sampler = if host_clock_contract == HostClockContract::SharedProcessHostMonotonicV1 {
        Some(&mut clock_anchors)
    } else {
        None
    };
    let piezo_sample_count = write_piezo_spool(
        &mut writer,
        &channels,
        piezo_spool,
        &mut sequence,
        last_log_time,
        piezo_sampler,
    )?;
    let lvdt_sample_count = write_lvdt_spool(
        &mut writer,
        &channels,
        lvdt_spool,
        &mut sequence,
        last_log_time,
    )?;
    let final_anchor_log_time = completion.completed_unix_ns.max(last_log_time);
    for anchor in clock_anchors.finish() {
        write_clock_anchor(
            &mut writer,
            &channels,
            anchor,
            &mut sequence,
            final_anchor_log_time,
        )?;
    }
    let clock_anchor_count = clock_anchors.emitted_count();
    let event_count = decoder.events_total();
    let trigger_count = decoder.triggers_total();
    let mut run_stats = BTreeMap::new();
    run_stats.insert("events_total".into(), event_count.to_string());
    run_stats.insert("triggers_total".into(), trigger_count.to_string());
    run_stats.insert(
        "sensor_width".into(),
        header.geometry.width_px().to_string(),
    );
    run_stats.insert(
        "sensor_height".into(),
        header.geometry.height_px().to_string(),
    );
    rates.append_metadata(&mut run_stats);
    writer
        .write_metadata(&Metadata {
            name: "run_stats".into(),
            metadata: run_stats,
        })
        .map_err(|source| DerivationError::WriteMcapMetadata {
            name: "run_stats".into(),
            source,
        })?;
    writer
        .write_metadata(&Metadata {
            name: "raw_derivation".into(),
            metadata: derivation_metadata(DerivationMetadata {
                summary: &stream_summary,
                source_sha256,
                provenance,
                decoder: &decoder,
                rates: &rates,
                options,
                capture_elapsed_seconds,
                host_clock_contract,
                clock_anchor_count,
                lvdt_sample_count,
            }),
        })
        .map_err(|source| DerivationError::WriteMcapMetadata {
            name: "raw_derivation".into(),
            source,
        })?;
    let completion_log_time = completion.completed_unix_ns.max(last_log_time);
    writer
        .attach(&Attachment {
            log_time: completion_log_time,
            create_time: completion_log_time,
            name: "completion.pcapmsg".into(),
            media_type: "application/x-flatbuffers".into(),
            data: Cow::Owned(encode_session_finished(
                event_count,
                capture_elapsed_seconds,
            )?),
        })
        .map_err(|source| DerivationError::WriteMcapAttachment {
            name: "completion.pcapmsg".into(),
            source,
        })?;
    writer
        .finish()
        .map_err(|source| DerivationError::FinalizeMcapSummary { source })?;
    let mut file = writer.into_inner();
    file.flush()
        .map_err(|source| DerivationError::FlushDerivedOutput { source })?;
    file.sync_all()
        .map_err(|source| DerivationError::SyncDerivedOutput { source })?;
    let report = RawDerivationReport {
        output: PathBuf::new(),
        sensor_clock_seed_source: match time_basis {
            TimeBasis::Seeded(seed) => seed.source(),
            TimeBasis::AwaitingFirstBlock => SensorClockSeed::None.source(),
        },
        sensor_clock_seed_us: match time_basis {
            TimeBasis::Seeded(seed) => seed.value_us(),
            TimeBasis::AwaitingFirstBlock => None,
        },
        container_name: ContainerVersion::from_code(header.version).map_or_else(
            || CONTAINER_NAME.to_owned(),
            |version| version.container_name().to_owned(),
        ),
        container_version: header.version,
        container_sha256: hex_bytes(&source_sha256),
        container_bytes: stream_summary.file_bytes,
        session_id: hex_bytes(&header.session_id),
        source_kind: header.source.kind.as_str().to_owned(),
        source_model: header.source.model.as_str().to_owned(),
        source_name: header.source.name.clone(),
        source_serial: header.source.serial.clone(),
        created_unix_ns: header.created_unix_ns,
        completed_unix_ns: completion.completed_unix_ns,
        capture_elapsed_seconds,
        block_count: stream_summary.block_count,
        evt3_payload_bytes: stream_summary.payload_bytes,
        completion_payload_crc32: completion.payload_crc32,
        manifest_entry_count: stream_summary.manifest.len(),
        attachment_count: stream_summary.attachments.len(),
        reproduced_attachments: provenance
            .attachments
            .iter()
            .map(|attachment| attachment.name.to_owned())
            .collect(),
        unavailable_attachments: provenance.unavailable_attachments.clone(),
        event_count,
        trigger_count,
        first_event_us: decoder.first_event_us(),
        last_event_us: decoder.last_event_us(),
        first_trigger_us: decoder.first_trigger_us(),
        last_trigger_us: decoder.last_trigger_us(),
        first_receipt_unix_ns: stream_summary.first_receipt_unix_ns,
        last_receipt_unix_ns: stream_summary.last_receipt_unix_ns,
        checkpoint_index: bound_checkpoint_index(&stream_summary, source_sha256, &decoder),
        checkpoint_sidecar: PathBuf::new(),
        checkpoint_sidecar_bytes: 0,
        resynchronisations: decoder.resynchronisations(),
        suppressed_events: decoder.suppressed_events(),
        suppressed_triggers: decoder.suppressed_triggers(),
        piezo_sample_count,
        lvdt_sample_count,
        clock_anchor_count,
        host_clock_contract: host_clock_contract.as_str(),
        output_bytes: 0,
    };
    Ok((report, file))
}

fn bound_checkpoint_index(
    summary: &RawEvt3StreamSummary,
    source_sha256: [u8; 32],
    decoder: &Evt3Decoder,
) -> CheckpointIndex {
    let mut index = decoder.checkpoint_index().clone();
    index.set_binding(CheckpointBinding {
        container_bytes: summary.file_bytes,
        container_sha256: source_sha256,
        session_id: summary.header.session_id,
    });
    index
}

fn complete_context_fields(mut fields: BTreeMap<String, String>) -> BTreeMap<String, String> {
    for descriptor in CONTEXT_FIELD_SCHEMA {
        let state_key = descriptor.metadata_key(ContextMetadataPart::State);
        let state = match fields.get(&state_key) {
            Some(value) => match ContextValueState::parse(value) {
                Ok(state) => state,
                Err(_) => continue,
            },
            None => continue,
        };
        if !state.is_absent() {
            continue;
        }
        let value_key = descriptor.metadata_key(ContextMetadataPart::Value);
        match descriptor {
            ContextFieldDescriptor::Text { .. } => {
                fields.entry(value_key).or_default();
            }
            ContextFieldDescriptor::Quantity { .. } => {
                fields.entry(value_key).or_default();
                fields
                    .entry(descriptor.metadata_key(ContextMetadataPart::Unit))
                    .or_insert_with(|| ContextUnit::Unspecified.as_str().to_owned());
            }
        }
    }
    fields
}

fn build_provenance(
    header: &ContainerHeader,
    manifest: &EvidenceManifest,
    raw_attachments: &[RawEvt3Attachment],
) -> Result<DerivedProvenance, DerivationError> {
    let mut bench = BTreeMap::new();
    let mut configuration = BTreeMap::new();
    let mut context_fields = BTreeMap::new();
    let mut raw_manifest = BTreeMap::new();
    for (key, value) in manifest.entries() {
        let value = decode_manifest_value(value);
        if let Some(key) = key.strip_prefix(BENCH_METADATA_PREFIX) {
            bench.insert(key.to_owned(), value.clone());
        } else if let Some(key) = key.strip_prefix(RECORDING_CONFIGURATION_METADATA_PREFIX) {
            configuration.insert(key.to_owned(), value.clone());
        } else if let Some(key) = key.strip_prefix(CONTEXT_METADATA_PREFIX) {
            context_fields.insert(key.to_owned(), value.clone());
        }
        raw_manifest.insert(key.to_owned(), value);
    }
    if bench.len() > 32 {
        return Err(DerivationError::BenchFieldLimit {
            count: bench.len(),
            limit: 32,
        });
    }
    if configuration.len() > 32 {
        return Err(DerivationError::ConfigurationFieldLimit {
            count: configuration.len(),
            limit: 32,
        });
    }
    for (key, expected) in [
        ("sensor_width", header.geometry.width_px()),
        ("sensor_height", header.geometry.height_px()),
    ] {
        if let Some(value) = bench.get(key) {
            let parsed =
                value
                    .parse::<u32>()
                    .map_err(|source| DerivationError::InvalidBenchInteger {
                        key,
                        value: value.clone(),
                        source,
                    })?;
            if parsed != expected {
                return Err(DerivationError::BenchGeometryMismatch {
                    key,
                    value: parsed,
                    expected,
                });
            }
        } else {
            bench.insert(key.to_owned(), expected.to_string());
        }
    }
    for (key, expected) in [
        ("schema_version", "1"),
        ("sensor_time_unit", "microseconds"),
        ("sensor_time_domain", "sensor_clock"),
        ("source_kind", header.source.kind.as_str()),
    ] {
        if let Some(value) = bench.get(key) {
            if value != expected {
                return Err(DerivationError::BenchFieldMismatch {
                    key,
                    value: value.clone(),
                    expected,
                });
            }
        } else {
            bench.insert(key.to_owned(), expected.to_owned());
        }
    }
    let session_id = hex_bytes(&header.session_id);
    bench
        .entry("capture_id".into())
        .or_insert_with(|| format!("raw-{session_id}"));
    bench
        .entry("started_at_utc".into())
        .or_insert(format_started_at_utc(header.created_unix_ns)?);
    let context_fields = complete_context_fields(context_fields);
    let context = if context_fields.is_empty() {
        None
    } else {
        let context = RecordingContext::from_metadata_checked(&context_fields)
            .map_err(|source| DerivationError::RecordingContext { source })?;
        context
            .validate_checked()
            .map_err(|source| DerivationError::RecordingContext { source })?;
        mirror_context(&mut bench, &context);
        Some(context_fields)
    };
    bench
        .entry("biases".into())
        .or_insert_with(|| "unknown".into());
    bench
        .entry("contrast_threshold_setting".into())
        .or_insert_with(|| "unknown".into());
    let acknowledged_declaration = configuration
        .get(RecordingProvenanceKey::ConfigurationAcknowledgedApplicationStatus.key())
        .and_then(|value| {
            let status = match ProvenanceStatus::parse_declared(value) {
                Ok(status) => status,
                Err(_) => return None,
            };
            Some(status)
        });
    let declares_attachments = ContainerVersion::from_code(header.version)
        .is_some_and(ContainerVersion::supports_attachments);
    let mut attachments = Vec::new();
    let mut unavailable_attachments = vec![
        CONFIGURATION_STATE_ATTACHMENT_NAME.to_owned(),
        DEVICE_CAPABILITIES_ATTACHMENT_NAME.to_owned(),
    ];
    let mut configuration_evidence = None;
    let mut capabilities_evidence = None;
    let mut attachment_evidence = RawDerivationAttachmentEvidence::LegacyUnavailable;
    let mut provenance_declarations = RawDerivationDeclarationState::StrippedLegacyV1;
    if declares_attachments {
        unavailable_attachments.clear();
        let configuration_state = declared_attachment(
            raw_attachments,
            AttachmentKind::ConfigurationState,
            CONFIGURATION_STATE_ATTACHMENT_NAME,
            ProvenanceSnapshotKind::ConfigurationState,
        )?;
        let device_capabilities = declared_attachment(
            raw_attachments,
            AttachmentKind::DeviceCapabilities,
            DEVICE_CAPABILITIES_ATTACHMENT_NAME,
            ProvenanceSnapshotKind::DeviceCapabilities,
        )?;
        let configuration_state_available = configuration_state.evidence.is_some();
        let acknowledged = if configuration_state_available {
            acknowledged_declaration.unwrap_or(ProvenanceStatus::Unavailable)
        } else {
            ProvenanceStatus::Unavailable
        };
        for key in RecordingProvenanceKey::ALL {
            configuration.remove(key.key());
        }
        for (key, value) in configuration_state
            .declarations
            .iter()
            .chain(device_capabilities.declarations.iter())
        {
            configuration.insert(key.key().to_owned(), value.clone());
        }
        configuration.insert(
            RecordingProvenanceKey::ConfigurationAcknowledgedApplicationStatus
                .key()
                .to_owned(),
            acknowledged.as_str().to_owned(),
        );
        if configuration.len() > 32 {
            return Err(DerivationError::ConfigurationFieldLimit {
                count: configuration.len(),
                limit: 32,
            });
        }
        for attachment in [
            configuration_state.attachment,
            device_capabilities.attachment,
        ]
        .into_iter()
        .flatten()
        {
            attachments.push(attachment);
        }
        if configuration_state.evidence.is_none() {
            unavailable_attachments.push(CONFIGURATION_STATE_ATTACHMENT_NAME.to_owned());
        }
        if device_capabilities.evidence.is_none() {
            unavailable_attachments.push(DEVICE_CAPABILITIES_ATTACHMENT_NAME.to_owned());
        }
        configuration_evidence = configuration_state.evidence;
        capabilities_evidence = device_capabilities.evidence;
        attachment_evidence = match (
            configuration_evidence.is_some(),
            capabilities_evidence.is_some(),
        ) {
            (true, true) => RawDerivationAttachmentEvidence::Reproduced,
            (false, false) => RawDerivationAttachmentEvidence::Absent,
            _ => RawDerivationAttachmentEvidence::Partial,
        };
        provenance_declarations = RawDerivationDeclarationState::ReconciledFromContainerAttachments;
    } else {
        for key in RecordingProvenanceKey::ALL {
            configuration.remove(key.key());
        }
    }
    crate::validate_recording_provenance(
        Some(&configuration),
        configuration_evidence.as_ref(),
        capabilities_evidence.as_ref(),
    )
    .map_err(|message| DerivationError::ProvenanceValidation { message })?;
    let device_attachment = encode_device_attachment(header)?;
    Ok(DerivedProvenance {
        bench,
        configuration,
        context,
        raw_manifest,
        device_attachment,
        attachments,
        unavailable_attachments,
        attachment_evidence,
        provenance_declarations,
        manifest_entry_count: manifest.len(),
    })
}

fn declared_attachment(
    attachments: &[RawEvt3Attachment],
    kind: AttachmentKind,
    mcap_name: &'static str,
    snapshot_kind: ProvenanceSnapshotKind,
) -> Result<DeclaredAttachment, DerivationError> {
    let Some(attachment) = attachments
        .iter()
        .find(|attachment| attachment.kind == kind)
    else {
        return Ok(DeclaredAttachment {
            attachment: None,
            evidence: None,
            declarations: SnapshotMetadata::from_sha256(None)
                .entries(snapshot_kind)
                .to_vec(),
        });
    };
    if attachment.name != mcap_name {
        return Err(DerivationError::AttachmentNameMismatch {
            kind: kind.as_str(),
            actual: attachment.name.clone(),
            expected: mcap_name,
        });
    }
    let evidence =
        crate::provenance_attachment(mcap_name, ATTACHMENT_MEDIA_TYPE, &attachment.payload)
            .map_err(|message| DerivationError::ProvenanceAttachment { message })?;
    let declarations = SnapshotMetadata::from_sha256(Some(evidence.sha256.clone()))
        .entries(snapshot_kind)
        .to_vec();
    Ok(DeclaredAttachment {
        attachment: Some(DerivedAttachment {
            name: mcap_name,
            data: attachment.payload.clone(),
        }),
        evidence: Some(evidence),
        declarations,
    })
}

fn mirror_context(bench: &mut BTreeMap<String, String>, context: &RecordingContext) {
    bench.entry("research_trial".into()).or_insert_with(|| {
        if context.intent == RecordingIntent::ResearchDeclared {
            "True".into()
        } else {
            "False".into()
        }
    });
    bench
        .entry("calibration".into())
        .or_insert_with(|| context.calibration_status.as_str().to_owned());
    bench
        .entry("skin_sample".into())
        .or_insert_with(|| match &context.skin_sample {
            ContextValue::Known(value) => value.clone(),
            value => value.state_name().to_owned(),
        });
    bench
        .entry("loading_mode".into())
        .or_insert_with(|| context.loading_mode.as_str().to_owned());
    bench
        .entry("drift_rate_setting".into())
        .or_insert_with(|| declared_quantity_setting(&context.drift_rate));
    bench
        .entry("contact_force_setting".into())
        .or_insert_with(|| declared_quantity_setting(&context.contact_force));
    bench
        .entry("contact_timing_setting".into())
        .or_insert_with(|| declared_quantity_setting(&context.contact_timing));
}

fn decode_manifest_value(value: &str) -> String {
    if value == EMPTY_MANIFEST_VALUE {
        String::new()
    } else {
        value.to_owned()
    }
}

enum TimeBasis {
    Seeded(SensorClockSeed),
    AwaitingFirstBlock,
}

fn declared_quantity_setting(
    quantity: &ContextValue<native_stream_types::recording_context::ContextQuantity>,
) -> String {
    let ContextValue::Known(quantity) = quantity else {
        return quantity.state_name().into();
    };
    let value = format!("{:?}", quantity.value);
    let value = match value.split_once('e') {
        Some((mantissa, exponent)) => exponent.parse::<i32>().map_or_else(
            |_| value.clone(),
            |exponent| format!("{mantissa}e{exponent:+03}"),
        ),
        None => value,
    };
    format!("{value} {}", quantity.unit.as_str())
}

fn format_started_at_utc(unix_ns: u64) -> Result<String, DerivationError> {
    let timestamp = i128::from(unix_ns);
    let timestamp = OffsetDateTime::from_unix_timestamp_nanos(timestamp)
        .map_err(|source| DerivationError::InvalidCreationTimestamp { source })?;
    timestamp
        .format(&Rfc3339)
        .map_err(|source| DerivationError::FormatCreationTimestamp { source })
}

fn completion_elapsed_seconds(
    header: &ContainerHeader,
    completion: &CompletionMarker,
) -> Result<f64, DerivationError> {
    let elapsed_ns = completion
        .completed_unix_ns
        .checked_sub(header.created_unix_ns)
        .ok_or(DerivationError::CompletionPrecedesCreation {
            created_unix_ns: header.created_unix_ns,
            completed_unix_ns: completion.completed_unix_ns,
        })?;
    Ok(elapsed_ns as f64 / 1_000_000_000.0)
}

fn writer_options() -> WriteOptions {
    WriteOptions::new()
        .profile("")
        .library("Prophesee Capture")
        .compression(Some(Compression::Zstd))
        .chunk_size(Some(CHUNK_SIZE_BYTES))
        .disable_seeking(false)
        .compression_level(1)
        .compression_threads(0)
        .use_chunks(true)
        .emit_summary_records(true)
        .emit_summary_offsets(true)
        .emit_statistics(true)
        .emit_message_indexes(true)
        .emit_chunk_indexes(true)
        .emit_attachment_indexes(true)
        .emit_metadata_indexes(true)
        .repeat_channels(true)
        .repeat_schemas(true)
        .calculate_chunk_crcs(true)
        .calculate_data_section_crc(true)
        .calculate_summary_section_crc(true)
        .calculate_attachment_crcs(true)
}

fn write_initial_records(
    writer: &mut McapWriter<File>,
    provenance: &DerivedProvenance,
    log_time: u64,
    include_piezo: bool,
    include_lvdt: bool,
) -> Result<ChannelIds, DerivationError> {
    let schemas = [
        ("/events", EVENT_SCHEMA_NAME, EVENT_SCHEMA_DATA),
        ("/triggers", TRIGGER_SCHEMA_NAME, TRIGGER_SCHEMA_DATA),
        ("/dsp/rates", RATE_SCHEMA_NAME, RATE_SCHEMA_DATA),
        ("/dsp/frames", FRAME_SCHEMA_NAME, FRAME_SCHEMA_DATA),
        ("/piezo/samples", PIEZO_SCHEMA_NAME, PIEZO_SCHEMA_DATA),
        ("/lvdt/samples", LVDT_SCHEMA_NAME, LVDT_SCHEMA_DATA),
        (
            "/clock/anchors",
            CLOCK_ANCHOR_SCHEMA_NAME,
            CLOCK_ANCHOR_SCHEMA_DATA,
        ),
    ];
    let mut events = None;
    let mut triggers = None;
    let mut rates = None;
    let mut piezo = None;
    let mut lvdt = None;
    let mut clock_anchors = None;
    for (topic, schema_name, schema_data) in schemas {
        if topic == "/piezo/samples" && !include_piezo {
            continue;
        }
        if topic == "/lvdt/samples" && !include_lvdt {
            continue;
        }
        let schema_id = writer
            .add_schema(schema_name, MESSAGE_ENCODING, schema_data)
            .map_err(|source| DerivationError::RegisterMcapSchema {
                schema: schema_name,
                source,
            })?;
        let channel_id = writer
            .add_channel(schema_id, topic, MESSAGE_ENCODING, &BTreeMap::new())
            .map_err(|source| DerivationError::RegisterMcapChannel { topic, source })?;
        match topic {
            "/events" => events = Some(channel_id),
            "/triggers" => triggers = Some(channel_id),
            "/dsp/rates" => rates = Some(channel_id),
            "/piezo/samples" => piezo = Some(channel_id),
            "/lvdt/samples" => lvdt = Some(channel_id),
            "/clock/anchors" => clock_anchors = Some(channel_id),
            _ => {}
        }
    }
    writer
        .write_metadata(&Metadata {
            name: BENCH_METADATA_NAME.into(),
            metadata: provenance.bench.clone(),
        })
        .map_err(|source| DerivationError::WriteMcapMetadata {
            name: BENCH_METADATA_NAME.to_owned(),
            source,
        })?;
    if let Some(context) = &provenance.context {
        writer
            .write_metadata(&Metadata {
                name: CONTEXT_METADATA_NAME.into(),
                metadata: context.clone(),
            })
            .map_err(|source| DerivationError::WriteMcapMetadata {
                name: CONTEXT_METADATA_NAME.to_owned(),
                source,
            })?;
    }
    writer
        .write_metadata(&Metadata {
            name: RECORDING_CONFIGURATION_METADATA_NAME.into(),
            metadata: provenance.configuration.clone(),
        })
        .map_err(|source| DerivationError::WriteMcapMetadata {
            name: RECORDING_CONFIGURATION_METADATA_NAME.to_owned(),
            source,
        })?;
    for (index, chunk) in raw_manifest_chunks(&provenance.raw_manifest).enumerate() {
        let name = format!("raw_manifest_{index}");
        writer
            .write_metadata(&Metadata {
                name: name.clone(),
                metadata: chunk,
            })
            .map_err(|source| DerivationError::WriteMcapMetadata { name, source })?;
    }
    writer
        .attach(&Attachment {
            log_time,
            create_time: log_time,
            name: "device.pcapmsg".into(),
            media_type: "application/x-flatbuffers".into(),
            data: Cow::Borrowed(provenance.device_attachment.as_slice()),
        })
        .map_err(|source| DerivationError::WriteMcapAttachment {
            name: "device.pcapmsg".to_owned(),
            source,
        })?;
    for attachment in &provenance.attachments {
        writer
            .attach(&Attachment {
                log_time,
                create_time: log_time,
                name: attachment.name.into(),
                media_type: ATTACHMENT_MEDIA_TYPE.into(),
                data: Cow::Borrowed(attachment.data.as_slice()),
            })
            .map_err(|source| DerivationError::WriteMcapAttachment {
                name: attachment.name.to_owned(),
                source,
            })?;
    }
    Ok(ChannelIds {
        events: events.ok_or(DerivationError::MissingDerivedChannel { channel: "/events" })?,
        triggers: triggers.ok_or(DerivationError::MissingDerivedChannel {
            channel: "/triggers",
        })?,
        rates: rates.ok_or(DerivationError::MissingDerivedChannel {
            channel: "/dsp/rates",
        })?,
        piezo,
        lvdt,
        clock_anchors: clock_anchors.ok_or(DerivationError::MissingDerivedChannel {
            channel: "/clock/anchors",
        })?,
    })
}

fn write_piezo_spool(
    writer: &mut McapWriter<File>,
    channels: &ChannelIds,
    spool_path: Option<&Path>,
    sequence: &mut u32,
    log_time: u64,
    mut anchor_sampler: Option<&mut ClockAnchorSampler>,
) -> Result<u64, DerivationError> {
    let Some(spool_path) = spool_path else {
        return Ok(0);
    };
    let Some(channel_id) = channels.piezo else {
        return Err(DerivationError::MissingPiezoChannel);
    };
    let spool_path = spool_path.to_path_buf();
    let mut file = File::open(&spool_path).map_err(|source| DerivationError::PiezoSpoolOpen {
        path: spool_path.clone(),
        source,
    })?;
    let mut header = [0_u8; 4];
    let mut last_device_us = None;
    let mut last_host_mono_ns = None;
    let mut total_samples = 0_u64;
    loop {
        let mut header_bytes = 0_usize;
        while header_bytes < header.len() {
            let remaining = header.get_mut(header_bytes..).ok_or_else(|| {
                DerivationError::PiezoSpoolTruncatedHeader {
                    path: spool_path.clone(),
                }
            })?;
            match file.read(remaining) {
                Ok(0) if header_bytes == 0 => break,
                Ok(0) => {
                    return Err(DerivationError::PiezoSpoolTruncatedHeader {
                        path: spool_path.clone(),
                    });
                }
                Ok(read) => header_bytes += read,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(source) => {
                    return Err(DerivationError::PiezoSpoolRead {
                        path: spool_path.clone(),
                        source,
                    });
                }
            }
        }
        if header_bytes == 0 {
            break;
        }
        let length = u32::from_le_bytes(header) as usize;
        if length == 0 || length > MAX_PIEZO_SPOOL_RECORD_BYTES {
            return Err(DerivationError::PiezoSpoolRecordLength {
                path: spool_path.clone(),
                length,
            });
        }
        let mut payload = vec![0_u8; length];
        file.read_exact(&mut payload)
            .map_err(|source| DerivationError::PiezoSpoolReadRecord {
                path: spool_path.clone(),
                source,
            })?;
        let batch =
            decode_piezo_batch(&payload).map_err(|source| DerivationError::PiezoSpoolPayload {
                path: spool_path.clone(),
                source,
            })?;
        for sample in &batch.samples {
            if last_device_us.is_some_and(|previous| sample.device_us < previous)
                || last_host_mono_ns.is_some_and(|previous| sample.host_mono_ns < previous)
            {
                return Err(DerivationError::PiezoSpoolTimestampRegression {
                    path: spool_path.clone(),
                });
            }
            last_device_us = Some(sample.device_us);
            last_host_mono_ns = Some(sample.host_mono_ns);
        }
        total_samples = total_samples.saturating_add(batch.samples.len() as u64);
        write_message(writer, channel_id, &payload, sequence, log_time)?;
        if let Some(sampler) = anchor_sampler.as_deref_mut() {
            for sample in &batch.samples {
                let anchor = ClockAnchor {
                    source_domain: ClockDomain::PiezoDeviceUs,
                    method: ClockAnchorMethod::PiezoSamplePair,
                    source_us: sample.device_us,
                    host_monotonic_ns: sample.host_mono_ns,
                    host_wall_unix_ns: None,
                };
                let Some(anchor) = sampler
                    .observe(anchor)
                    .map_err(|source| DerivationError::ClockAnchorSequence { source })?
                else {
                    continue;
                };
                write_clock_anchor(writer, channels, anchor, sequence, log_time)?;
            }
        }
    }
    Ok(total_samples)
}

fn write_lvdt_spool(
    writer: &mut McapWriter<File>,
    channels: &ChannelIds,
    spool_path: Option<&Path>,
    sequence: &mut u32,
    log_time: u64,
) -> Result<u64, DerivationError> {
    let Some(spool_path) = spool_path else {
        return Ok(0);
    };
    let Some(channel_id) = channels.lvdt else {
        return Err(DerivationError::MissingLvdtChannel);
    };
    let spool_path = spool_path.to_path_buf();
    let mut file = File::open(&spool_path).map_err(|source| DerivationError::LvdtSpoolOpen {
        path: spool_path.clone(),
        source,
    })?;
    let mut header = [0_u8; 4];
    let mut last_host_mono_ns = None;
    let mut total_samples = 0_u64;
    loop {
        let mut header_bytes = 0_usize;
        while header_bytes < header.len() {
            let remaining = header.get_mut(header_bytes..).ok_or_else(|| {
                DerivationError::LvdtSpoolTruncatedHeader {
                    path: spool_path.clone(),
                }
            })?;
            match file.read(remaining) {
                Ok(0) if header_bytes == 0 => break,
                Ok(0) => {
                    return Err(DerivationError::LvdtSpoolTruncatedHeader {
                        path: spool_path.clone(),
                    });
                }
                Ok(read) => header_bytes += read,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(source) => {
                    return Err(DerivationError::LvdtSpoolRead {
                        path: spool_path.clone(),
                        source,
                    });
                }
            }
        }
        if header_bytes == 0 {
            break;
        }
        let length = u32::from_le_bytes(header) as usize;
        if length == 0 || length > MAX_LVDT_SPOOL_RECORD_BYTES {
            return Err(DerivationError::LvdtSpoolRecordLength {
                path: spool_path.clone(),
                length,
            });
        }
        let mut payload = vec![0_u8; length];
        file.read_exact(&mut payload)
            .map_err(|source| DerivationError::LvdtSpoolReadRecord {
                path: spool_path.clone(),
                source,
            })?;
        let batch =
            decode_lvdt_batch(&payload).map_err(|source| DerivationError::LvdtSpoolPayload {
                path: spool_path.clone(),
                source,
            })?;
        for sample in &batch.samples {
            if last_host_mono_ns.is_some_and(|previous| sample.host_mono_ns < previous) {
                return Err(DerivationError::LvdtSpoolTimestampRegression {
                    path: spool_path.clone(),
                });
            }
            last_host_mono_ns = Some(sample.host_mono_ns);
        }
        total_samples = total_samples.saturating_add(batch.samples.len() as u64);
        write_message(writer, channel_id, &payload, sequence, log_time)?;
    }
    Ok(total_samples)
}

fn raw_manifest_chunks(
    entries: &BTreeMap<String, String>,
) -> impl Iterator<Item = BTreeMap<String, String>> + '_ {
    entries
        .iter()
        .fold(
            Vec::new(),
            |mut chunks: Vec<BTreeMap<String, String>>, (key, value)| {
                if chunks
                    .last()
                    .is_none_or(|chunk| chunk.len() == RAW_MANIFEST_CHUNK_FIELDS)
                {
                    chunks.push(BTreeMap::new());
                }
                if let Some(chunk) = chunks.last_mut() {
                    chunk.insert(key.clone(), value.clone());
                }
                chunks
            },
        )
        .into_iter()
}

fn write_events(
    writer: &mut McapWriter<File>,
    channel_id: u16,
    events: &[NativeEvent],
    scratch: &mut Vec<u8>,
    sequence: &mut u32,
    log_time: u64,
) -> Result<(), DerivationError> {
    let mut start = 0;
    while let Some(base) = events.get(start) {
        let base_timestamp = base.t_us;
        let end = event_fragment_end(events, start, base_timestamp);
        let count = u32::try_from(end.saturating_sub(start))
            .map_err(|source| DerivationError::EventFragmentCountInvalid { source })?;
        scratch.clear();
        scratch.extend_from_slice(b"EVB1");
        scratch.extend_from_slice(&count.to_le_bytes());
        scratch.extend_from_slice(&base_timestamp.to_le_bytes());
        for event in events.iter().skip(start).take(end.saturating_sub(start)) {
            let delta_us = event.t_us.checked_sub(base_timestamp).ok_or(
                DerivationError::EventDeltaRegression {
                    base_timestamp_us: base_timestamp,
                    timestamp_us: event.t_us,
                },
            )?;
            let delta =
                u32::try_from(delta_us).map_err(|source| DerivationError::EventDeltaOverflow {
                    timestamp_us: event.t_us,
                    source,
                })?;
            scratch.extend_from_slice(&delta.to_le_bytes());
            scratch.extend_from_slice(&event.x.to_le_bytes());
            scratch.extend_from_slice(&event.y.to_le_bytes());
            scratch.push(u8::from(event.on));
            scratch.push(0);
        }
        write_message(writer, channel_id, scratch, sequence, log_time)?;
        start = end;
    }
    Ok(())
}

fn write_triggers(
    writer: &mut McapWriter<File>,
    channel_id: u16,
    triggers: &[NativeTrigger],
    scratch: &mut Vec<u8>,
    sequence: &mut u32,
    log_time: u64,
) -> Result<(), DerivationError> {
    for fragment in triggers.chunks(MAX_NATIVE_BATCH_EVENTS) {
        let count = u32::try_from(fragment.len())
            .map_err(|source| DerivationError::TriggerFragmentCountInvalid { source })?;
        scratch.clear();
        scratch.extend_from_slice(b"TRG1");
        scratch.extend_from_slice(&count.to_le_bytes());
        for trigger in fragment {
            scratch.extend_from_slice(&trigger.t_us.to_le_bytes());
            scratch.push(trigger.id);
            scratch.push(u8::from(trigger.rising));
        }
        write_message(writer, channel_id, scratch, sequence, log_time)?;
    }
    Ok(())
}

fn event_fragment_end(events: &[NativeEvent], start: usize, base_timestamp: u64) -> usize {
    let max_end = start
        .saturating_add(MAX_NATIVE_BATCH_EVENTS)
        .min(events.len());
    let mut end = start.saturating_add(1);
    while end < max_end {
        let Some(event) = events.get(end) else {
            break;
        };
        if event.t_us.saturating_sub(base_timestamp) > u64::from(u32::MAX) {
            break;
        }
        end += 1;
    }
    end
}

fn write_message(
    writer: &mut McapWriter<File>,
    channel_id: u16,
    data: &[u8],
    sequence: &mut u32,
    log_time: u64,
) -> Result<(), DerivationError> {
    let next_sequence = sequence
        .checked_add(1)
        .ok_or(DerivationError::MessageSequenceOverflow)?;
    writer
        .write_to_known_channel(
            &MessageHeader {
                channel_id,
                sequence: *sequence,
                log_time,
                publish_time: log_time,
            },
            data,
        )
        .map_err(|source| DerivationError::WriteMcapMessage { source })?;
    *sequence = next_sequence;
    Ok(())
}

struct DerivationMetadata<'a> {
    summary: &'a RawEvt3StreamSummary,
    source_sha256: [u8; 32],
    provenance: &'a DerivedProvenance,
    decoder: &'a Evt3Decoder,
    rates: &'a DerivedRates,
    options: &'a DerivationOptions,
    capture_elapsed_seconds: f64,
    host_clock_contract: HostClockContract,
    clock_anchor_count: u64,
    lvdt_sample_count: u64,
}

fn derivation_metadata(input: DerivationMetadata<'_>) -> BTreeMap<String, String> {
    let DerivationMetadata {
        summary,
        source_sha256,
        provenance,
        decoder,
        rates,
        options,
        capture_elapsed_seconds,
        host_clock_contract,
        clock_anchor_count,
        lvdt_sample_count,
    } = input;
    let header = &summary.header;
    let mut metadata = BTreeMap::new();
    metadata.insert("derivation_version".into(), DERIVATION_VERSION.into());
    metadata.insert(
        "host_clock_contract".into(),
        host_clock_contract.as_str().into(),
    );
    metadata.insert(
        "clock_anchors_written".into(),
        clock_anchor_count.to_string(),
    );
    metadata.insert("lvdt_samples_written".into(), lvdt_sample_count.to_string());
    metadata.insert("decoder".into(), NATIVE_DECODER_IDENTITY.into());
    metadata.insert(
        "primary_artifact".into(),
        format!("raw_evt3_evidence_v{}", header.version),
    );
    metadata.insert("derived_output".into(), "event_trigger_mcap".into());
    metadata.insert(
        "container_name".into(),
        ContainerVersion::from_code(header.version).map_or_else(
            || CONTAINER_NAME.to_owned(),
            |version| version.container_name().to_owned(),
        ),
    );
    metadata.insert("container_version".into(), header.version.to_string());
    metadata.insert("container_bytes".into(), summary.file_bytes.to_string());
    metadata.insert("container_sha256".into(), hex_bytes(&source_sha256));
    metadata.insert("session_id".into(), hex_bytes(&header.session_id));
    metadata.insert("source_kind".into(), header.source.kind.as_str().to_owned());
    metadata.insert(
        "source_model".into(),
        header.source.model.as_str().to_owned(),
    );
    metadata.insert("source_name".into(), header.source.name.clone());
    metadata.insert("source_serial".into(), header.source.serial.clone());
    metadata.insert("created_unix_ns".into(), header.created_unix_ns.to_string());
    metadata.insert(
        "completed_unix_ns".into(),
        summary.completion.completed_unix_ns.to_string(),
    );
    metadata.insert(
        "capture_elapsed_seconds".into(),
        capture_elapsed_seconds.to_string(),
    );
    metadata.insert(
        "capture_elapsed_source".into(),
        "host_wall_clock_creation_to_completion".into(),
    );
    metadata.insert("block_count".into(), summary.block_count.to_string());
    metadata.insert(
        "evt3_payload_bytes".into(),
        summary.payload_bytes.to_string(),
    );
    metadata.insert(
        "completion_payload_crc32".into(),
        format!("{:08x}", summary.completion.payload_crc32),
    );
    metadata.insert(
        "manifest_entry_count".into(),
        provenance.manifest_entry_count.to_string(),
    );
    metadata.insert(
        "attachment_count".into(),
        summary.attachments.len().to_string(),
    );
    metadata.insert(
        "provenance_attachments".into(),
        provenance.attachment_evidence.as_str().into(),
    );
    metadata.insert(
        "reproduced_attachments".into(),
        provenance
            .attachments
            .iter()
            .map(|attachment| attachment.name)
            .collect::<Vec<_>>()
            .join(","),
    );
    metadata.insert(
        "unavailable_attachments".into(),
        provenance.unavailable_attachments.join(","),
    );
    metadata.insert(
        "provenance_declarations".into(),
        provenance.provenance_declarations.as_str().into(),
    );
    metadata.insert(
        "device_attachment".into(),
        "reconstructed_from_container_header".into(),
    );
    metadata.insert(
        "checkpoint_count".into(),
        decoder.checkpoint_index().len().to_string(),
    );
    metadata.insert(
        "checkpoint_interval_blocks".into(),
        options.checkpoint_interval_blocks.to_string(),
    );
    metadata.insert(
        "checkpoint_sidecar".into(),
        "container_bound_pcapckp1".into(),
    );
    metadata.insert(
        "resynchronisation_count".into(),
        decoder.resynchronisations().to_string(),
    );
    metadata.insert(
        "suppressed_events".into(),
        decoder.suppressed_events().to_string(),
    );
    metadata.insert(
        "suppressed_triggers".into(),
        decoder.suppressed_triggers().to_string(),
    );
    metadata.insert(
        "time_basis_carried".into(),
        decoder.time_basis_carried().to_string(),
    );
    metadata.insert(
        "derived_rate_error".into(),
        rates.error().unwrap_or("").into(),
    );
    metadata
}

fn encode_device_attachment(header: &ContainerHeader) -> Result<Vec<u8>, DerivationError> {
    let source = match header.source.kind {
        SourceKind::Camera => wire::Source::Camera,
        SourceKind::Synthetic => wire::Source::Synthetic,
        SourceKind::Replay => {
            return Err(DerivationError::ReplaySource);
        }
    };
    let mut builder = FlatBufferBuilder::new();
    let name = builder.create_string(&header.source.name);
    let serial = builder.create_string(&header.source.serial);
    let device = wire::Device::create(
        &mut builder,
        &wire::DeviceArgs {
            name: Some(name),
            serial: Some(serial),
            width: header.geometry.width_px(),
            height: header.geometry.height_px(),
            error: None,
        },
    );
    let ready = wire::SessionReady::create(
        &mut builder,
        &wire::SessionReadyArgs {
            source: source.into(),
            device: Some(device),
            sensor_clock_us: 0,
        },
    );
    let envelope = wire::Envelope::create(
        &mut builder,
        &wire::EnvelopeArgs {
            version: 1,
            payload_type: wire::Payload::SessionReady,
            payload: Some(ready.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    Ok(builder.finished_data().to_vec())
}

fn encode_session_finished(
    total_events: u64,
    elapsed_seconds: f64,
) -> Result<Vec<u8>, DerivationError> {
    if !elapsed_seconds.is_finite() || elapsed_seconds < 0.0 {
        return Err(DerivationError::InvalidCompletionElapsed { elapsed_seconds });
    }
    let mut builder = FlatBufferBuilder::new();
    let finished = wire::SessionFinished::create(
        &mut builder,
        &wire::SessionFinishedArgs {
            total_events,
            elapsed_seconds,
            error: None,
        },
    );
    let envelope = wire::Envelope::create(
        &mut builder,
        &wire::EnvelopeArgs {
            version: 1,
            payload_type: wire::Payload::SessionFinished,
            payload: Some(finished.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    let packet = builder.finished_data().to_vec();
    if packet.len() > MAX_COMPLETION_PACKET_BYTES {
        return Err(DerivationError::CompletionAttachmentTooLarge {
            bytes: packet.len(),
            limit: MAX_COMPLETION_PACKET_BYTES,
        });
    }
    Ok(packet)
}

fn hex_bytes(bytes: &[u8]) -> String {
    crate::files::hex_bytes(bytes)
}

struct OutputReservation {
    path: PathBuf,
    marker: PathBuf,
    committed: bool,
}

impl OutputReservation {
    fn reserve(path: &Path) -> Result<(Self, File), OutputReservationError> {
        if path.exists() {
            return Err(OutputReservationError::DestinationExists {
                path: path.to_path_buf(),
            });
        }
        let marker = marker_path(path);
        let mut marker_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&marker)
            .map_err(|source| OutputReservationError::MarkerCreate {
                path: marker.clone(),
                source,
            })?;
        let marker_result: Result<(), OutputReservationError> = (|| {
            marker_file
                .write_all(b"This derived MCAP is incomplete. Do not consume it.\n")
                .map_err(|source| OutputReservationError::MarkerWrite { source })?;
            marker_file
                .sync_all()
                .map_err(|source| OutputReservationError::MarkerSync { source })?;
            sync_parent(&marker)
        })();
        if let Err(error) = marker_result {
            let cleanup = cleanup_marker(&marker);
            return Err(OutputReservationError::MarkerPreparation {
                path: marker.clone(),
                source: Box::new(error),
                cleanup,
            });
        }
        drop(marker_file);
        let file = match OpenOptions::new().write(true).create_new(true).open(path) {
            Ok(file) => file,
            Err(source) => {
                let cleanup = cleanup_marker(&marker);
                let error = OutputReservationError::OutputCreate {
                    path: path.to_path_buf(),
                    source,
                };
                return Err(OutputReservationError::MarkerPreparation {
                    path: marker.clone(),
                    source: Box::new(error),
                    cleanup,
                });
            }
        };
        Ok((
            Self {
                path: path.to_path_buf(),
                marker,
                committed: false,
            },
            file,
        ))
    }

    fn commit(&mut self) -> Result<(), OutputReservationError> {
        fs::remove_file(&self.marker).map_err(|source| OutputReservationError::MarkerRemove {
            path: self.marker.clone(),
            source,
        })?;
        sync_parent(&self.marker)?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for OutputReservation {
    fn drop(&mut self) {
        if !self.committed {
            let cleanup = cleanup_files(&self.path, &self.marker);
            if !cleanup.is_empty() {
                eprintln!("prophesee-events: raw EVT3 derived-output cleanup{cleanup}");
            }
        }
    }
}

fn marker_path(path: &Path) -> PathBuf {
    let mut marker: OsString = path.as_os_str().to_owned();
    marker.push(INCOMPLETE_SUFFIX);
    PathBuf::from(marker)
}

pub fn incomplete_marker_path(path: &Path) -> PathBuf {
    marker_path(path)
}

pub fn derived_output_is_published(path: &Path) -> bool {
    path.is_file() && !incomplete_marker_path(path).exists()
}

pub fn derivation_cache_fingerprint(options: &DerivationOptions) -> String {
    format!(
        "{DERIVATION_VERSION}-{NATIVE_DECODER_IDENTITY}-checkpoint-{}",
        options.checkpoint_interval_blocks
    )
}

fn cleanup_marker(marker: &Path) -> String {
    match fs::remove_file(marker) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return String::new(),
        Err(error) => {
            return format!(
                "; cleanup failed: cannot remove {}: {error}",
                marker.display()
            );
        }
    }
    match sync_parent(marker) {
        Ok(()) => String::new(),
        Err(error) => format!("; cleanup failed: {error}"),
    }
}

fn cleanup_files(path: &Path, marker: &Path) -> String {
    let mut errors = Vec::new();
    for target in [path, marker] {
        match fs::remove_file(target) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => errors.push(format!("cannot remove {}: {error}", target.display())),
        }
    }
    if let Err(error) = sync_parent(path) {
        errors.push(error.to_string());
    }
    if errors.is_empty() {
        String::new()
    } else {
        format!("; cleanup failed: {}", errors.join("; "))
    }
}

fn sync_parent(path: &Path) -> Result<(), OutputReservationError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    File::open(parent)
        .and_then(|directory| directory.sync_all())
        .map_err(|source| OutputReservationError::DirectorySync { source })
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::{Context, Result, anyhow};
    use native_raw_evt3::{
        Evt3InitialState, HostReceipt, RawEvt3Outcome, RawEvt3PoolConfig, RawEvt3Spec,
        RawEvt3Writer, SensorClockStartMicros, SensorGeometry, SourceIdentity, SourceModel,
    };

    fn words(values: &[u16]) -> Vec<u8> {
        values.iter().flat_map(|word| word.to_le_bytes()).collect()
    }

    fn write_raw_container(
        path: &Path,
        initial_state: Option<Evt3InitialState>,
        sensor_clock_start: Option<SensorClockStartMicros>,
        payload: &[u8],
    ) -> Result<()> {
        let source = SourceIdentity::new(
            SourceKind::Synthetic,
            SourceModel::Unknown,
            "synthetic-zero-seed",
            "zero-seed-test",
        )
        .context("synthetic source identity")?;
        let geometry = SensorGeometry::new(32, 24).context("synthetic geometry")?;
        let spec = RawEvt3Spec::new(source, geometry, 1_700_000_000_000_000_000, [0xce; 16])
            .with_sensor_clock_start(sensor_clock_start)
            .with_evt3_initial_state(initial_state);
        let pool = RawEvt3PoolConfig::new(8, 64 * 1024).context("raw EVT3 pool config")?;
        let writer = RawEvt3Writer::create(path, spec, pool).context("raw EVT3 writer")?;
        writer
            .admit_block(
                HostReceipt {
                    unix_ns: 1_700_000_000_000_000_001,
                    monotonic_ns: 1_000,
                },
                payload,
            )
            .context("admit raw EVT3 block")?;
        if !matches!(writer.finish().outcome, RawEvt3Outcome::Complete(_)) {
            return Err(anyhow!("raw EVT3 fixture did not complete"));
        }
        Ok(())
    }

    #[test]
    fn zero_time_manifest_initial_state_preserves_manifest_seed_provenance() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let raw_path = directory.path().join("zero-seed.evt3");
        let output_path = directory.path().join("zero-seed.mcap");
        let state = Evt3InitialState {
            sensor_time_us: 0,
            overflows: 0,
            previous_msb_t: 0,
            previous_lsb_t: 0,
            x: 0,
            y: 0,
            polarity_on: false,
        };
        write_raw_container(&raw_path, Some(state), None, &words(&[0x0009, 0x2811]))?;
        let report =
            derive_raw_evt3_container(&raw_path, &output_path, &DerivationOptions::default())?;
        assert_eq!(report.sensor_clock_seed_source, "manifest");
        assert_eq!(report.sensor_clock_seed_us, Some(0));
        assert_eq!(report.event_count, 1);
        assert_eq!(report.first_event_us, Some(0));
        assert_eq!(report.last_event_us, Some(0));
        Ok(())
    }

    #[test]
    fn unseeded_container_without_timestamp_remains_distinct_from_zero_manifest_seed() -> Result<()>
    {
        let directory = tempfile::tempdir()?;
        let raw_path = directory.path().join("unseeded.evt3");
        let output_path = directory.path().join("unseeded.mcap");
        write_raw_container(&raw_path, None, None, &words(&[0x0009, 0x2811]))?;
        let report =
            derive_raw_evt3_container(&raw_path, &output_path, &DerivationOptions::default())?;
        assert_eq!(report.sensor_clock_seed_source, "none");
        assert_eq!(report.sensor_clock_seed_us, None);
        assert_eq!(report.event_count, 1);
        assert_eq!(report.first_event_us, Some(0));
        Ok(())
    }

    #[test]
    fn context_completion_uses_typed_schema_for_legacy_partial_manifest_fields() -> Result<()> {
        let expected = RecordingContext::default().metadata()?;
        let mut fields = expected.clone();
        for descriptor in CONTEXT_FIELD_SCHEMA {
            fields.remove(&descriptor.metadata_key(ContextMetadataPart::Value));
            if matches!(descriptor, ContextFieldDescriptor::Quantity { .. }) {
                fields.remove(&descriptor.metadata_key(ContextMetadataPart::Unit));
            }
        }
        assert_eq!(complete_context_fields(fields), expected);
        let mut invalid_state = expected.clone();
        invalid_state.insert(
            "skin_sample.state".into(),
            ContextValueState::Known.as_str().into(),
        );
        invalid_state.insert("skin_sample.value".into(), String::new());
        assert_eq!(
            complete_context_fields(invalid_state.clone()),
            invalid_state
        );
        let error = RecordingContext::from_metadata_checked(&invalid_state)
            .expect_err("invalid typed context state must fail");
        let error = DerivationError::RecordingContext { source: error };
        assert!(std::error::Error::source(&error).is_some());
        Ok(())
    }

    #[test]
    fn mirror_context_uses_typed_intent_and_emits_stable_labels() -> Result<()> {
        let mut bench = BTreeMap::new();
        mirror_context(&mut bench, &RecordingContext::default());
        assert_eq!(
            bench,
            BTreeMap::from([
                ("research_trial".into(), "False".into()),
                ("calibration".into(), "unknown".into()),
                ("skin_sample".into(), "unknown".into()),
                ("loading_mode".into(), "unknown".into()),
                ("drift_rate_setting".into(), "unknown".into()),
                ("contact_force_setting".into(), "unknown".into()),
                ("contact_timing_setting".into(), "unknown".into()),
            ])
        );
        let mut research = BTreeMap::new();
        mirror_context(
            &mut research,
            &RecordingContext {
                intent: RecordingIntent::ResearchDeclared,
                ..RecordingContext::default()
            },
        );
        assert_eq!(
            research.get("research_trial").map(String::as_str),
            Some("True")
        );
        Ok(())
    }

    #[test]
    fn raw_derivation_provenance_wire_names_are_stable() {
        assert_eq!(
            [
                RawDerivationAttachmentEvidence::Reproduced.as_str(),
                RawDerivationAttachmentEvidence::Partial.as_str(),
                RawDerivationAttachmentEvidence::Absent.as_str(),
                RawDerivationAttachmentEvidence::LegacyUnavailable.as_str(),
            ],
            [
                "reproduced_from_raw_evt3_evidence_v2",
                "partial_from_raw_evt3_evidence_v2",
                "absent_from_raw_evt3_evidence_v2",
                "unavailable_in_raw_evt3_evidence_v1",
            ]
        );
        assert_eq!(
            [
                RawDerivationDeclarationState::ReconciledFromContainerAttachments.as_str(),
                RawDerivationDeclarationState::StrippedLegacyV1.as_str(),
            ],
            [
                "reconciled_from_container_attachments",
                "stripped_legacy_v1",
            ]
        );
    }

    #[test]
    fn derivation_error_paths_are_typed_and_preserve_sources() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("writer.mcap");
        let file = File::create(&path)?;
        let mut writer = McapWriter::with_options(file, writer_options())
            .map_err(|source| DerivationError::InitializeMcapWriter { source })?;
        let schema_id = writer
            .add_schema(EVENT_SCHEMA_NAME, MESSAGE_ENCODING, EVENT_SCHEMA_DATA)
            .map_err(|source| DerivationError::RegisterMcapSchema {
                schema: EVENT_SCHEMA_NAME,
                source,
            })?;
        let channel_id = writer
            .add_channel(schema_id, "/events", MESSAGE_ENCODING, &BTreeMap::new())
            .map_err(|source| DerivationError::RegisterMcapChannel {
                topic: "/events",
                source,
            })?;
        let mut sequence = u32::MAX;
        let error = write_message(&mut writer, channel_id, b"x", &mut sequence, 0)
            .expect_err("sequence overflow must fail");
        assert!(matches!(error, DerivationError::MessageSequenceOverflow));

        let mut sequence = 0;
        let mut scratch = Vec::new();
        let events = [
            NativeEvent {
                t_us: 100,
                x: 0,
                y: 0,
                on: true,
            },
            NativeEvent {
                t_us: 50,
                x: 0,
                y: 0,
                on: false,
            },
        ];
        let error = write_events(
            &mut writer,
            channel_id,
            &events,
            &mut scratch,
            &mut sequence,
            0,
        )
        .expect_err("regressing event delta must fail");
        assert!(matches!(
            error,
            DerivationError::EventDeltaRegression {
                base_timestamp_us: 100,
                timestamp_us: 50
            }
        ));

        let error = encode_session_finished(0, f64::NAN).expect_err("nonfinite elapsed must fail");
        assert!(matches!(
            error,
            DerivationError::InvalidCompletionElapsed { .. }
        ));

        let missing = directory.path().join("missing.ckp");
        remove_sidecar(&missing)?;
        let error = remove_sidecar(directory.path()).expect_err("directory removal must fail");
        assert!(matches!(
            &error,
            DerivationError::RemoveCheckpointSidecar { path, .. }
                if path.as_path() == directory.path()
        ));
        assert!(std::error::Error::source(&error).is_some());
        Ok(())
    }
}
