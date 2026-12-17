use std::fmt;
use std::io;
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
    pub failure: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct McapStorageReceipt {
    pub events_written: u64,
    pub triggers_written: u64,
    pub piezo_samples_written: u64,
    pub bytes_written: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingStorageError {
    pub operation: &'static str,
    pub message: String,
}

impl RecordingStorageError {
    pub fn new(operation: &'static str, message: impl Into<String>) -> Self {
        Self {
            operation,
            message: message.into(),
        }
    }
}

impl fmt::Display for RecordingStorageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} failed: {}", self.operation, self.message)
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

    fn mark_mcap_incomplete(&mut self, handle: RecordingStorageHandle, reason: &str);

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

    fn preserve_piezo_spool(&mut self, handle: RecordingStorageHandle);

    fn discard_piezo_spool(&mut self, handle: RecordingStorageHandle);

    fn derive_mcap_from_raw(
        &mut self,
        handle: RecordingStorageHandle,
        completed_unix_ns: u64,
    ) -> Result<McapStorageReceipt, RecordingStorageError>;

    fn remove_piezo_spool(&mut self, recording_path: &str);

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
