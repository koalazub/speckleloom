use std::fmt;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use capture_protocol_core::configuration::DeviceSensorConfiguration;
use native_stream_types::{
    NativeDriverHealth, NativeEvent, NativeTrigger, PiezoBatch, SensorGeometry,
};

use crate::category::FailureCategory;
use crate::time::HostTime;

pub const DEFAULT_CAMERA_READ_TIMEOUT: Duration = Duration::from_millis(100);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CameraModelId(String);

impl CameraModelId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CameraModelId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CameraSerial {
    Known(String),
    Unavailable,
}

impl CameraSerial {
    pub fn known(&self) -> Option<&str> {
        match self {
            Self::Known(serial) => Some(serial),
            Self::Unavailable => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CameraUsbSpeed {
    Unknown,
    Low,
    Full,
    High,
    Super,
    SuperPlus,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CameraSelector {
    Serial(String),
    UsbLocation { bus_number: u8, address: u8 },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CameraIdentity {
    pub provider: String,
    pub model: CameraModelId,
    pub selector: CameraSelector,
}

impl fmt::Display for CameraIdentity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.selector {
            CameraSelector::Serial(serial) => {
                write!(
                    formatter,
                    "{} {} serial {serial:?}",
                    self.provider, self.model
                )
            }
            CameraSelector::UsbLocation {
                bus_number,
                address,
            } => write!(
                formatter,
                "{} {} bus {bus_number} address {address}",
                self.provider, self.model
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnumeratedCamera {
    pub model: CameraModelId,
    pub display_name: String,
    pub serial: CameraSerial,
    pub bus_number: u8,
    pub address: u8,
    pub speed: CameraUsbSpeed,
}

impl EnumeratedCamera {
    pub fn identity(&self, provider: &str) -> CameraIdentity {
        CameraIdentity {
            provider: provider.to_owned(),
            model: self.model.clone(),
            selector: match &self.serial {
                CameraSerial::Known(serial) => CameraSelector::Serial(serial.clone()),
                CameraSerial::Unavailable => CameraSelector::UsbLocation {
                    bus_number: self.bus_number,
                    address: self.address,
                },
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CameraCapabilities {
    pub sensor_width: u32,
    pub sensor_height: u32,
    pub open_with_configuration: bool,
    pub live_update: bool,
    pub external_trigger: bool,
}

impl CameraCapabilities {
    pub fn sensor_geometry(
        self,
    ) -> Result<SensorGeometry, native_stream_types::SensorGeometryError> {
        SensorGeometry::new(self.sensor_width, self.sensor_height)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CameraSupport {
    Supported(CameraCapabilities),
    Unsupported(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredCamera {
    pub provider: String,
    pub model: CameraModelId,
    pub display_name: String,
    pub serial: CameraSerial,
    pub bus_number: u8,
    pub address: u8,
    pub speed: CameraUsbSpeed,
    pub support: CameraSupport,
}

impl DiscoveredCamera {
    pub fn identity(&self) -> CameraIdentity {
        CameraIdentity {
            provider: self.provider.clone(),
            model: self.model.clone(),
            selector: match &self.serial {
                CameraSerial::Known(serial) => CameraSelector::Serial(serial.clone()),
                CameraSerial::Unavailable => CameraSelector::UsbLocation {
                    bus_number: self.bus_number,
                    address: self.address,
                },
            },
        }
    }

    pub fn is_supported(&self) -> bool {
        matches!(self.support, CameraSupport::Supported(_))
    }

    pub fn capabilities(&self) -> Option<CameraCapabilities> {
        match self.support {
            CameraSupport::Supported(capabilities) => Some(capabilities),
            CameraSupport::Unsupported(_) => None,
        }
    }

    pub fn as_enumerated(&self) -> EnumeratedCamera {
        EnumeratedCamera {
            model: self.model.clone(),
            display_name: self.display_name.clone(),
            serial: self.serial.clone(),
            bus_number: self.bus_number,
            address: self.address,
            speed: self.speed,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CameraDiscoveryError {
    Usb(String),
    DuplicateIdentity(CameraIdentity),
}

impl fmt::Display for CameraDiscoveryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usb(message) => write!(formatter, "USB device enumeration failed: {message}"),
            Self::DuplicateIdentity(identity) => {
                write!(formatter, "duplicate camera identity {identity}")
            }
        }
    }
}

impl std::error::Error for CameraDiscoveryError {}

pub trait CameraDeviceEnumerator: Send + Sync {
    fn enumerate(&self) -> Result<Vec<EnumeratedCamera>, CameraDiscoveryError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraOpenErrorKind {
    Unavailable,
    Busy,
    PermissionDenied,
    Communication,
    Unsupported,
    OpenFailure,
}

impl CameraOpenErrorKind {
    pub const fn category(self) -> FailureCategory {
        match self {
            Self::Unavailable => FailureCategory::CameraUnavailable,
            Self::Busy => FailureCategory::CameraBusy,
            Self::PermissionDenied => FailureCategory::CameraPermission,
            Self::Communication => FailureCategory::CameraRead,
            Self::Unsupported => FailureCategory::CameraUnsupported,
            Self::OpenFailure => FailureCategory::CameraOpen,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraOpenFailure {
    pub kind: CameraOpenErrorKind,
    pub message: String,
}

impl CameraOpenFailure {
    pub fn new(kind: CameraOpenErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn category(&self) -> FailureCategory {
        self.kind.category()
    }
}

impl fmt::Display for CameraOpenFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CameraBlock {
    pub bytes: Vec<u8>,
    pub received: HostTime,
    pub first_after_overflow: bool,
    pub backlog_packets: u64,
    pub oldest_block_age_us: u64,
    pub dropped_packets: Option<u64>,
}

impl CameraBlock {
    pub fn health(&self) -> Option<NativeDriverHealth> {
        if self.backlog_packets == 0
            && self.dropped_packets.is_none()
            && self.oldest_block_age_us == 0
        {
            return None;
        }
        Some(NativeDriverHealth {
            backlog_packets: self.backlog_packets,
            dropped_packets: self.dropped_packets,
            delivery_latency_ms: self.oldest_block_age_us as f64 / 1_000.0,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum CameraRuntimeEvent {
    Block(CameraBlock),
    Idle,
    Overflow,
    Disconnected(CameraOpenFailure),
    DriverFailure(String),
}

pub trait CameraRuntime {
    fn poll_event(&mut self, now: HostTime) -> CameraRuntimeEvent;
    fn backlog(&self) -> usize;
    fn update_configuration(
        &mut self,
        configuration: &DeviceSensorConfiguration,
    ) -> Result<(), AcquisitionFailure>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Evt3StateSnapshot {
    pub sensor_time_us: u64,
    pub overflows: u32,
    pub previous_msb_t: u16,
    pub previous_lsb_t: u16,
    pub x: u16,
    pub y: u16,
    pub polarity_on: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CapturedBatch {
    pub events: Vec<NativeEvent>,
    pub triggers: Vec<NativeTrigger>,
    pub sensor_clock_us: u64,
    pub received_monotonic_ns: u64,
    pub health: Option<NativeDriverHealth>,
}

impl CapturedBatch {
    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(
                self.events
                    .capacity()
                    .saturating_mul(std::mem::size_of::<NativeEvent>()),
            )
            .saturating_add(
                self.triggers
                    .capacity()
                    .saturating_mul(std::mem::size_of::<NativeTrigger>()),
            )
    }
}

pub trait CameraDecoder {
    fn decode(&mut self, block: &CameraBlock) -> Result<Option<CapturedBatch>, AcquisitionFailure>;

    fn evt3_state(&self) -> Option<Evt3StateSnapshot> {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcquisitionFailureKind {
    Driver,
    TransportOverflow,
    PacketExceedsDriverBuffer,
    PacketUnaligned,
    ConversionExceededBatchLimit,
    DecodedQueueOverflow,
    Configuration,
    ClockRegression,
    SensorClockRegression,
    InvalidBatch,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcquisitionFailure {
    pub kind: AcquisitionFailureKind,
    pub message: String,
}

impl AcquisitionFailure {
    pub fn new(kind: AcquisitionFailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn category(&self) -> FailureCategory {
        match self.kind {
            AcquisitionFailureKind::Driver
            | AcquisitionFailureKind::TransportOverflow
            | AcquisitionFailureKind::SensorClockRegression
            | AcquisitionFailureKind::ClockRegression => FailureCategory::CameraRead,
            AcquisitionFailureKind::PacketExceedsDriverBuffer
            | AcquisitionFailureKind::PacketUnaligned
            | AcquisitionFailureKind::ConversionExceededBatchLimit
            | AcquisitionFailureKind::DecodedQueueOverflow
            | AcquisitionFailureKind::InvalidBatch => FailureCategory::CameraDecode,
            AcquisitionFailureKind::Configuration => FailureCategory::CameraConfiguration,
        }
    }
}

impl fmt::Display for AcquisitionFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for AcquisitionFailure {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawBlockReceipt {
    pub unix_ns: u64,
    pub monotonic_ns: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawStorageAbort {
    Failure,
    Operator,
    Cancelled,
}

pub type StorageAbort = RawStorageAbort;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawStorageReceipt {
    pub complete: bool,
    pub blocks_admitted: u64,
    pub blocks_written: u64,
    pub bytes_written: u64,
    pub failure: Option<RecordingStorageError>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct McapStorageReceipt {
    pub events_written: u64,
    pub triggers_written: u64,
    pub piezo_samples_written: u64,
    pub bytes_written: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RecordingStorageOperation {
    CreateRecording,
    AdmitRawBlock,
    FinishRaw,
    SubmitMcapBatch,
    SubmitMcapPiezo,
    MarkMcapIncomplete,
    AbandonMcap,
    FinishMcap,
    OpenPiezoSpool,
    AppendPiezoSpool,
    FinishPiezoSpool,
    PreservePiezoSpool,
    DiscardPiezoSpool,
    DeriveMcapFromRaw,
    RemovePiezoSpool,
    DiscardIncompleteOutput,
}

impl RecordingStorageOperation {
    pub const fn name(self) -> &'static str {
        match self {
            Self::CreateRecording => "create_recording",
            Self::AdmitRawBlock => "admit_raw_block",
            Self::FinishRaw => "finish_raw",
            Self::SubmitMcapBatch => "submit_mcap_batch",
            Self::SubmitMcapPiezo => "submit_mcap_piezo",
            Self::MarkMcapIncomplete => "mark_mcap_incomplete",
            Self::AbandonMcap => "abandon_mcap",
            Self::FinishMcap => "finish_mcap",
            Self::OpenPiezoSpool => "open_piezo_spool",
            Self::AppendPiezoSpool => "append_piezo_spool",
            Self::FinishPiezoSpool => "finish_piezo_spool",
            Self::PreservePiezoSpool => "preserve_piezo_spool",
            Self::DiscardPiezoSpool => "discard_piezo_spool",
            Self::DeriveMcapFromRaw => "derive_mcap_from_raw",
            Self::RemovePiezoSpool => "remove_piezo_spool",
            Self::DiscardIncompleteOutput => "discard_incomplete_output",
        }
    }
}

impl fmt::Display for RecordingStorageOperation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}

trait RecordingStorageSourceValue: std::error::Error + Send + Sync + 'static {
    fn as_error(&self) -> &(dyn std::error::Error + 'static);
    fn as_any(&self) -> &dyn std::any::Any;
    fn equals(&self, other: &dyn RecordingStorageSourceValue) -> bool;
}

impl<E> RecordingStorageSourceValue for E
where
    E: std::error::Error + Send + Sync + 'static,
{
    fn as_error(&self) -> &(dyn std::error::Error + 'static) {
        self
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn equals(&self, other: &dyn RecordingStorageSourceValue) -> bool {
        let Some(other) = other.as_any().downcast_ref::<E>() else {
            return false;
        };
        format!("{self:?}") == format!("{other:?}")
    }
}

#[derive(Clone)]
pub struct RecordingStorageSourceError {
    source: Arc<dyn RecordingStorageSourceValue>,
}

impl RecordingStorageSourceError {
    pub fn new<E>(source: E) -> Self
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        Self {
            source: Arc::new(source),
        }
    }

    pub fn downcast_ref<E>(&self) -> Option<&E>
    where
        E: std::error::Error + 'static,
    {
        self.source.as_ref().as_any().downcast_ref::<E>()
    }
}

impl fmt::Display for RecordingStorageSourceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self.source.as_ref().as_error(), formatter)
    }
}

impl fmt::Debug for RecordingStorageSourceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.source.as_ref().as_error(), formatter)
    }
}

impl PartialEq for RecordingStorageSourceError {
    fn eq(&self, other: &Self) -> bool {
        self.source
            .as_ref()
            .equals(other.source.as_ref())
    }
}

impl Eq for RecordingStorageSourceError {}

impl std::error::Error for RecordingStorageSourceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref().as_error())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RawEvidenceDerivationError {
    #[error("raw block payload header is truncated")]
    RawBlockHeaderTruncated,
    #[error("raw block payload magic mismatch")]
    RawBlockMagicMismatch,
    #[error("raw block payload sensor clock is missing")]
    RawBlockSensorClockMissing,
    #[error("raw block payload event count is missing")]
    RawBlockEventCountMissing,
    #[error("raw block payload trigger count is missing")]
    RawBlockTriggerCountMissing,
    #[error("raw block payload length does not match counts")]
    RawBlockLengthMismatch,
    #[error("raw event timestamp is truncated")]
    RawEventTimestampTruncated,
    #[error("raw event x coordinate is truncated")]
    RawEventXTruncated,
    #[error("raw event y coordinate is truncated")]
    RawEventYTruncated,
    #[error("raw event polarity is truncated")]
    RawEventPolarityTruncated,
    #[error("raw event padding is truncated")]
    RawEventPaddingTruncated,
    #[error("raw event record is invalid")]
    RawEventRecordInvalid,
    #[error("raw trigger timestamp is truncated")]
    RawTriggerTimestampTruncated,
    #[error("raw trigger id is truncated")]
    RawTriggerIdTruncated,
    #[error("raw trigger polarity is truncated")]
    RawTriggerPolarityTruncated,
    #[error("raw trigger record is invalid")]
    RawTriggerRecordInvalid,
    #[error("raw block payload has trailing bytes")]
    RawBlockTrailingBytes,
    #[error("raw evidence header is truncated")]
    RawEvidenceHeaderTruncated,
    #[error("raw evidence magic is missing")]
    RawEvidenceMagicMissing,
    #[error("raw evidence magic mismatch")]
    RawEvidenceMagicMismatch,
    #[error("raw evidence source name length is missing")]
    RawEvidenceSourceNameLengthMissing,
    #[error("raw evidence source serial length is missing")]
    RawEvidenceSourceSerialLengthMissing,
    #[error("raw evidence manifest length is missing")]
    RawEvidenceManifestLengthMissing,
    #[error("raw evidence header length overflows")]
    RawEvidenceHeaderLengthOverflow,
    #[error("raw evidence completion record is missing")]
    RawEvidenceCompletionMissing,
    #[error("raw evidence header exceeds block section")]
    RawEvidenceHeaderExceedsBlocks,
    #[error("raw evidence record offset overflows")]
    RawEvidenceRecordOffsetOverflow,
    #[error("raw evidence record header is truncated")]
    RawEvidenceRecordHeaderTruncated,
    #[error("raw evidence record header is missing")]
    RawEvidenceRecordHeaderMissing,
    #[error("raw evidence record flags are nonzero")]
    RawEvidenceRecordFlagsNonzero,
    #[error("raw evidence record body length overflows")]
    RawEvidenceBodyLengthOverflow,
    #[error("raw evidence record trailer length overflows")]
    RawEvidenceTrailerLengthOverflow,
    #[error("raw evidence record body is truncated")]
    RawEvidenceRecordBodyTruncated,
    #[error("raw evidence record body is missing")]
    RawEvidenceRecordBodyMissing,
    #[error("raw evidence record trailer is missing")]
    RawEvidenceRecordTrailerMissing,
    #[error("raw evidence record trailer mismatch")]
    RawEvidenceRecordTrailerMismatch,
    #[error("raw block body is truncated")]
    RawBlockBodyTruncated,
    #[error("raw block checksum mismatch")]
    RawBlockChecksumMismatch,
    #[error("raw block sequence is missing")]
    RawBlockSequenceMissing,
    #[error("raw block receipt time is missing")]
    RawBlockReceiptTimeMissing,
    #[error("raw block monotonic time is missing")]
    RawBlockMonotonicTimeMissing,
    #[error("raw block payload length is missing")]
    RawBlockPayloadLengthMissing,
    #[error("raw block reserved field is missing")]
    RawBlockReservedMissing,
    #[error("raw block metadata is invalid")]
    RawBlockMetadataInvalid,
    #[error("raw block sequence mismatch")]
    RawBlockSequenceMismatch,
    #[error("raw block receipt time is zero")]
    RawBlockReceiptTimeZero,
    #[error("raw block receipt time regressed")]
    RawBlockReceiptTimeRegressed,
    #[error("raw block payload is missing")]
    RawBlockPayloadMissing,
    #[error("raw block sensor clock regressed")]
    RawBlockSensorClockRegressed,
    #[error("raw attachment checksum mismatch")]
    RawAttachmentChecksumMismatch,
    #[error("raw evidence record kind is unsupported")]
    RawRecordKindUnsupported,
    #[error("raw evidence block section has trailing bytes")]
    RawEvidenceBlockTrailingBytes,
    #[error("piezo spool record header is truncated")]
    PiezoSpoolHeaderTruncated,
    #[error("piezo spool offset overflows")]
    PiezoSpoolOffsetOverflow,
    #[error("piezo spool payload length overflows")]
    PiezoSpoolPayloadLengthOverflow,
    #[error("piezo spool payload is truncated")]
    PiezoSpoolPayloadTruncated,
    #[error("piezo spool payload is invalid")]
    PiezoSpoolPayloadInvalid,
    #[error("derived MCAP event record could not be encoded")]
    DerivedMcapEventEncode,
    #[error("derived MCAP trigger record could not be encoded")]
    DerivedMcapTriggerEncode,
    #[error("derived MCAP piezo record could not be encoded")]
    DerivedMcapPiezoEncode,
    #[error("derived MCAP completion timestamp is zero")]
    CompletionTimestampZero,
    #[error("derived MCAP was still open before raw derivation")]
    McapStillOpen,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RecordingStorageFailure {
    #[error("unknown recording storage handle")]
    UnknownHandle { handle: RecordingStorageHandle },
    #[error("raw path does not match recording destination")]
    RawPathMismatch { expected: String, actual: String },
    #[error("raw recording was already finalized")]
    RawRecordingFinalized,
    #[error("raw recording aborted")]
    RawRecordingAborted { abort: RawStorageAbort },
    #[error("derived MCAP was not opened")]
    McapNotOpen,
    #[error("derived MCAP was marked incomplete")]
    McapMarkedIncomplete { reason: String },
    #[error("piezo spool was not opened")]
    PiezoSpoolNotOpen,
    #[error("{source}")]
    InvalidPath {
        path: String,
        #[source]
        source: RecordingStorageSourceError,
    },
    #[error("{source}")]
    RawDerivation {
        #[source]
        source: RawEvidenceDerivationError,
    },
    #[error("{source}")]
    PiezoEncoding {
        #[source]
        source: native_stream_types::PiezoCodecError,
    },
    #[error("{source}")]
    Finalization {
        #[source]
        source: RecordingStorageSourceError,
    },
    #[error("{source}")]
    Storage {
        #[source]
        source: RecordingStorageSourceError,
    },
    #[error("{primary}; cleanup failed: {cleanup}")]
    CleanupFailed {
        #[source]
        primary: Box<RecordingStorageFailure>,
        cleanup: Box<RecordingStorageFailure>,
        cleanup_operation: RecordingStorageOperation,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{operation} failed: {failure}")]
pub struct RecordingStorageError {
    pub operation: RecordingStorageOperation,
    #[source]
    pub failure: RecordingStorageFailure,
}

impl RecordingStorageError {
    pub const fn new(
        operation: RecordingStorageOperation,
        failure: RecordingStorageFailure,
    ) -> Self {
        Self { operation, failure }
    }

    pub const fn operation(&self) -> RecordingStorageOperation {
        self.operation
    }

    pub const fn failure(&self) -> &RecordingStorageFailure {
        &self.failure
    }

    pub fn cleanup_failed(primary: Self, cleanup: Self) -> Self {
        let operation = primary.operation;
        let cleanup_operation = cleanup.operation;
        Self {
            operation,
            failure: RecordingStorageFailure::CleanupFailed {
                primary: Box::new(primary.failure),
                cleanup: Box::new(cleanup.failure),
                cleanup_operation,
            },
        }
    }

    pub fn downcast_source<E>(&self) -> Option<&E>
    where
        E: std::error::Error + 'static,
    {
        let mut source = std::error::Error::source(self);
        while let Some(error) = source {
            if let Some(found) = error.downcast_ref::<E>() {
                return Some(found);
            }
            source = error.source();
        }
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingStorageRequest {
    pub recording_path: String,
    pub raw_path: String,
    pub info: native_stream_types::NativeDeviceInfo,
    pub model: CameraModelId,
    pub configuration: native_stream_types::NativeRecordingConfiguration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RecordingStorageHandle(u64);

impl RecordingStorageHandle {
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    pub const fn raw(self) -> u64 {
        self.0
    }
}

pub struct RecordedStorageBatch<'a> {
    pub batch: &'a CapturedBatch,
    pub log_time_unix_ns: u64,
}

pub trait RecordingStorage {
    fn create_recording(
        &mut self,
        request: &RecordingStorageRequest,
    ) -> Result<RecordingStorageHandle, RecordingStorageError>;

    fn admit_raw_block(
        &mut self,
        handle: RecordingStorageHandle,
        receipt: RawBlockReceipt,
        bytes: &[u8],
    ) -> Result<(), RecordingStorageError>;

    fn finish_raw(
        &mut self,
        handle: RecordingStorageHandle,
        abort: Option<RawStorageAbort>,
        completed_unix_ns: u64,
    ) -> RawStorageReceipt;

    fn submit_mcap_batch(
        &mut self,
        handle: RecordingStorageHandle,
        batch: &CapturedBatch,
        log_time_unix_ns: u64,
    ) -> Result<(), RecordingStorageError>;

    fn submit_mcap_piezo(
        &mut self,
        handle: RecordingStorageHandle,
        batch: &PiezoBatch,
        log_time_unix_ns: u64,
    ) -> Result<(), RecordingStorageError>;

    fn mark_mcap_incomplete(
        &mut self,
        handle: RecordingStorageHandle,
        reason: &str,
    ) -> Result<(), RecordingStorageError>;

    fn abandon_mcap(
        &mut self,
        handle: RecordingStorageHandle,
        reason: &str,
    ) -> Result<(), RecordingStorageError>;

    fn finish_mcap(
        &mut self,
        handle: RecordingStorageHandle,
        completed_unix_ns: u64,
    ) -> Result<McapStorageReceipt, RecordingStorageError>;

    fn open_piezo_spool(
        &mut self,
        handle: RecordingStorageHandle,
    ) -> Result<(), RecordingStorageError>;

    fn append_piezo_spool(
        &mut self,
        handle: RecordingStorageHandle,
        batch: &PiezoBatch,
    ) -> Result<(), RecordingStorageError>;

    fn finish_piezo_spool(
        &mut self,
        handle: RecordingStorageHandle,
    ) -> Result<(), RecordingStorageError>;

    fn preserve_piezo_spool(
        &mut self,
        handle: RecordingStorageHandle,
    ) -> Result<(), RecordingStorageError>;

    fn discard_piezo_spool(
        &mut self,
        handle: RecordingStorageHandle,
    ) -> Result<(), RecordingStorageError>;

    fn derive_mcap_from_raw(
        &mut self,
        handle: RecordingStorageHandle,
        completed_unix_ns: u64,
    ) -> Result<McapStorageReceipt, RecordingStorageError>;

    fn remove_piezo_spool(&mut self, recording_path: &str) -> Result<(), RecordingStorageError>;

    fn discard_incomplete_output(
        &mut self,
        recording_path: &str,
    ) -> Result<(), RecordingStorageError>;

    fn artifact_bytes(&self, handle: RecordingStorageHandle) -> Option<Vec<u8>>;
}

#[derive(Clone, Debug, PartialEq)]
pub struct CameraConfigurationResult {
    pub ticket: CameraConfigurationTicket,
    pub applied: bool,
    pub message: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CameraConfigurationTicket {
    pub session_generation: u64,
    pub request_id: u64,
}

impl CameraConfigurationTicket {
    pub const fn new(session_generation: u64, request_id: u64) -> Self {
        Self {
            session_generation,
            request_id,
        }
    }

    pub const fn is_valid(self) -> bool {
        self.session_generation != 0 && self.request_id != 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraConfigurationCallStatus {
    DriverCallReturned,
    NotificationLost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CameraConfigurationSubmission {
    pub ticket: CameraConfigurationTicket,
    pub status: CameraConfigurationCallStatus,
}

pub fn io_timeout(duration: Duration) -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        format!("operation timed out after {} ns", duration.as_nanos()),
    )
}

#[cfg(test)]
mod tests {
    use super::{
        RawStorageAbort, RawStorageReceipt, RecordingStorageError, RecordingStorageFailure,
        RecordingStorageOperation, RecordingStorageSourceError,
    };
    use std::fmt;

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct StorageLeaf {
        code: u32,
    }

    impl fmt::Display for StorageLeaf {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(formatter, "storage leaf {}", self.code)
        }
    }

    impl std::error::Error for StorageLeaf {}

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct CleanupLeaf {
        code: u32,
    }

    impl fmt::Display for CleanupLeaf {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(formatter, "cleanup leaf {}", self.code)
        }
    }

    impl std::error::Error for CleanupLeaf {}

    fn assert_send_sync_static<T: Send + Sync + 'static>() {}

    #[test]
    fn storage_errors_preserve_typed_failures_and_concrete_source_chains()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_send_sync_static::<RecordingStorageError>();
        assert_send_sync_static::<RecordingStorageFailure>();
        assert_send_sync_static::<RecordingStorageSourceError>();

        let leaf = StorageLeaf { code: 41 };
        let error = RecordingStorageError::new(
            RecordingStorageOperation::RemovePiezoSpool,
            RecordingStorageFailure::Finalization {
                source: RecordingStorageSourceError::new(leaf.clone()),
            },
        );
        assert_eq!(
            error.operation(),
            RecordingStorageOperation::RemovePiezoSpool
        );
        assert_eq!(error.operation().name(), "remove_piezo_spool");
        assert_eq!(
            error.to_string(),
            "remove_piezo_spool failed: storage leaf 41"
        );
        let failure = std::error::Error::source(&error)
            .and_then(|source| source.downcast_ref::<RecordingStorageFailure>())
            .ok_or_else(|| std::io::Error::other("missing failure source"))?;
        assert!(matches!(
            failure,
            RecordingStorageFailure::Finalization { .. }
        ));
        assert_eq!(error.downcast_source::<StorageLeaf>(), Some(&leaf));
        let wrapper = std::error::Error::source(failure)
            .and_then(|source| source.downcast_ref::<RecordingStorageSourceError>())
            .ok_or_else(|| std::io::Error::other("missing source wrapper"))?;
        assert_eq!(wrapper.downcast_ref::<StorageLeaf>(), Some(&leaf));
        let leaf_source = std::error::Error::source(wrapper)
            .and_then(|source| source.downcast_ref::<StorageLeaf>())
            .ok_or_else(|| std::io::Error::other("missing leaf source"))?;
        assert_eq!(leaf_source, &leaf);

        let receipt = RawStorageReceipt {
            complete: false,
            blocks_admitted: 3,
            blocks_written: 2,
            bytes_written: 64,
            failure: Some(RecordingStorageError::new(
                RecordingStorageOperation::FinishRaw,
                RecordingStorageFailure::RawRecordingAborted {
                    abort: RawStorageAbort::Operator,
                },
            )),
        };
        let receipt_failure = receipt
            .failure
            .as_ref()
            .ok_or_else(|| std::io::Error::other("missing receipt failure"))?;
        assert_eq!(
            receipt_failure.operation(),
            RecordingStorageOperation::FinishRaw
        );
        assert!(matches!(
            receipt_failure.failure(),
            RecordingStorageFailure::RawRecordingAborted {
                abort: RawStorageAbort::Operator
            }
        ));
        Ok(())
    }

    #[test]
    fn cleanup_failure_preserves_primary_and_cleanup_typed_errors()
    -> Result<(), Box<dyn std::error::Error>> {
        let primary_leaf = StorageLeaf { code: 7 };
        let cleanup_leaf = CleanupLeaf { code: 9 };
        let primary = RecordingStorageError::new(
            RecordingStorageOperation::DeriveMcapFromRaw,
            RecordingStorageFailure::Finalization {
                source: RecordingStorageSourceError::new(primary_leaf.clone()),
            },
        );
        let cleanup = RecordingStorageError::new(
            RecordingStorageOperation::DeriveMcapFromRaw,
            RecordingStorageFailure::Finalization {
                source: RecordingStorageSourceError::new(cleanup_leaf.clone()),
            },
        );
        let combined = RecordingStorageError::cleanup_failed(primary, cleanup);
        assert_eq!(
            combined.operation(),
            RecordingStorageOperation::DeriveMcapFromRaw
        );
        assert_eq!(
            combined.to_string(),
            "derive_mcap_from_raw failed: storage leaf 7; cleanup failed: cleanup leaf 9"
        );
        let RecordingStorageFailure::CleanupFailed {
            primary,
            cleanup,
            cleanup_operation,
        } = combined.failure()
        else {
            return Err(std::io::Error::other("expected cleanup failure").into());
        };
        assert_eq!(
            *cleanup_operation,
            RecordingStorageOperation::DeriveMcapFromRaw
        );
        assert!(matches!(
            primary.as_ref(),
            RecordingStorageFailure::Finalization { source }
                if source.downcast_ref::<StorageLeaf>() == Some(&primary_leaf)
        ));
        assert!(matches!(
            cleanup.as_ref(),
            RecordingStorageFailure::Finalization { source }
                if source.downcast_ref::<CleanupLeaf>() == Some(&cleanup_leaf)
        ));
        assert_eq!(
            combined.downcast_source::<StorageLeaf>(),
            Some(&primary_leaf)
        );
        Ok(())
    }
}
