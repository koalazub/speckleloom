use thiserror::Error;

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum DiscoverySource {
    #[error(transparent)]
    Usb(#[from] rusb::Error),
    #[error("{0}")]
    Detail(String),
    #[error(transparent)]
    Instrument(Box<InstrumentError>),
}

impl From<String> for DiscoverySource {
    fn from(detail: String) -> Self {
        Self::Detail(detail)
    }
}

impl From<&str> for DiscoverySource {
    fn from(detail: &str) -> Self {
        Self::Detail(detail.to_owned())
    }
}

impl From<InstrumentError> for DiscoverySource {
    fn from(error: InstrumentError) -> Self {
        Self::Instrument(Box::new(error))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum DiscoveryFailure {
    #[error("USB device enumeration failed: {error}")]
    EnumerateFailed {
        #[source]
        error: DiscoverySource,
    },
    #[error("Opening USB device on bus {bus} address {address} failed: {error}")]
    OpenFailed {
        bus: u8,
        address: u8,
        #[source]
        error: DiscoverySource,
    },
    #[error("No USBTMC endpoints on bus {bus} address {address}")]
    NoUsbtmcEndpoints { bus: u8, address: u8 },
    #[error("Claiming interface {interface} on bus {bus} address {address} failed: {error}")]
    ClaimFailed {
        bus: u8,
        address: u8,
        interface: u8,
        #[source]
        error: DiscoverySource,
    },
    #[error("Identifying USBTMC device on bus {bus} address {address} failed: {error}")]
    IdentifyQueryFailed {
        bus: u8,
        address: u8,
        #[source]
        error: DiscoverySource,
    },
    #[error("Identity mismatch on bus {bus} address {address}: expected {expected}, got {got}")]
    IdentityMismatch {
        bus: u8,
        address: u8,
        expected: String,
        got: String,
    },
    #[error("Reading USB descriptor on bus {bus} address {address} failed: {error}")]
    DescriptorFailed {
        bus: u8,
        address: u8,
        #[source]
        error: DiscoverySource,
    },
    #[error(
        "USBTMC USB488 setup on bus {bus} address {address} interface {interface} failed: {error}"
    )]
    Usb488ControlFailed {
        bus: u8,
        address: u8,
        interface: u8,
        #[source]
        error: DiscoverySource,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstrumentError {
    EmptyCommand,
    BulkOut {
        context: String,
        source: String,
    },
    BulkIn {
        context: String,
        source: String,
    },
    UsbBulkOut {
        context: String,
        source: rusb::Error,
    },
    UsbBulkIn {
        context: String,
        source: rusb::Error,
    },
    MessageIdMismatch {
        got: u8,
        expected: u8,
    },
    HeaderTooShort {
        got: usize,
    },
    ResponseTooLarge {
        declared: usize,
        max: usize,
    },
    AccumulatedResponseTooLarge {
        declared: usize,
        max: usize,
    },
    SegmentExceedsRequest {
        declared: usize,
        requested: usize,
    },
    ZeroProgressOut,
    ZeroProgressIn,
    ZeroProgressInSegment,
    ZeroProgressNoEom,
    InvalidResponse {
        context: String,
        source: String,
    },
    InvalidPreset {
        message: String,
    },
    WorkerUnavailable {
        message: String,
    },
    Discovery(DiscoveryFailure),
    InvalidBufferRange {
        context: &'static str,
        range_start: usize,
        range_end: usize,
        len: usize,
    },
}

impl From<DiscoveryFailure> for InstrumentError {
    fn from(failure: DiscoveryFailure) -> Self {
        Self::Discovery(failure)
    }
}

impl std::fmt::Display for InstrumentError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyCommand => write!(formatter, "empty SCPI command"),
            Self::BulkOut { context, source } | Self::BulkIn { context, source } => {
                write!(formatter, "{context}: {source}")
            }
            Self::UsbBulkOut { context, source } | Self::UsbBulkIn { context, source } => {
                write!(formatter, "{context}: {source}")
            }
            Self::MessageIdMismatch { got, expected } => write!(
                formatter,
                "USBTMC bulk-in message id mismatch: got {got}, expected {expected}"
            ),
            Self::HeaderTooShort { got } => write!(
                formatter,
                "USBTMC bulk-in transfer too short for header: {got} bytes"
            ),
            Self::ResponseTooLarge { declared, max } => write!(
                formatter,
                "USBTMC bulk-in response exceeds bound: {declared} > {max}"
            ),
            Self::AccumulatedResponseTooLarge { declared, max } => write!(
                formatter,
                "USBTMC bulk-in response exceeds bound: {declared} >= {max}"
            ),
            Self::SegmentExceedsRequest {
                declared,
                requested,
            } => write!(
                formatter,
                "USBTMC bulk-in segment exceeds requested size: {declared} > {requested}"
            ),
            Self::ZeroProgressOut => {
                write!(formatter, "USBTMC bulk-out transfer wrote no bytes")
            }
            Self::ZeroProgressIn => {
                write!(formatter, "USBTMC bulk-in transfer returned no bytes")
            }
            Self::ZeroProgressInSegment => {
                write!(
                    formatter,
                    "USBTMC bulk-in transfer returned no bytes during segment"
                )
            }
            Self::ZeroProgressNoEom => write!(
                formatter,
                "USBTMC bulk-in segment made no progress without end-of-message"
            ),
            Self::InvalidResponse { context, source } => {
                write!(formatter, "{context}: {source}")
            }
            Self::InvalidPreset { message } | Self::WorkerUnavailable { message } => {
                write!(formatter, "{message}")
            }
            Self::Discovery(failure) => write!(formatter, "{failure}"),
            Self::InvalidBufferRange {
                context,
                range_start,
                range_end,
                len,
            } => write!(
                formatter,
                "invalid {context} buffer range {range_start}..{range_end} for {len} bytes"
            ),
        }
    }
}

impl std::error::Error for InstrumentError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::UsbBulkOut { source, .. } | Self::UsbBulkIn { source, .. } => Some(source),
            Self::Discovery(failure) => Some(failure),
            _ => None,
        }
    }
}
