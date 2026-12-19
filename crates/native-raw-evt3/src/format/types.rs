use std::{
    collections::BTreeSet,
    fmt::{Display, Formatter},
    num::{NonZeroU64, ParseIntError, TryFromIntError},
};

use crate::RawEvt3Error;
use crate::format::{
    EVT3_ENCODING, MAX_ATTACHMENT_BYTES, MAX_ATTACHMENT_NAME_BYTES, MAX_ATTACHMENTS,
    MAX_EVT3_SENSOR_TIME_US, MAX_SOURCE_TEXT_BYTES,
};
use native_stream_types::{RAW_EVT3_SENSOR_BOUNDS, SensorGeometryError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextContext {
    Manifest,
    SourceName,
    SourceSerial,
    AttachmentName,
}

impl Display for TextContext {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Manifest => "manifest",
            Self::SourceName => "source name",
            Self::SourceSerial => "source serial",
            Self::AttachmentName => "attachment name",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GeometryErrorContext {
    Configuration,
    Container,
}

impl Display for GeometryErrorContext {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Configuration => "configuration",
            Self::Container => "container",
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum InitialStateError {
    #[error("EVT3 initial state has an unsupported encoding version")]
    UnsupportedVersion,
    #[error("EVT3 initial state is missing {name}")]
    MissingField { name: &'static str },
    #[error("EVT3 initial state {name} is not an unsigned integer")]
    InvalidInteger {
        name: &'static str,
        #[source]
        source: ParseIntError,
    },
    #[error("EVT3 initial state {name} exceeds {maximum}")]
    Overflow {
        name: &'static str,
        maximum: &'static str,
        #[source]
        source: TryFromIntError,
    },
    #[error("EVT3 initial state has trailing fields")]
    TrailingFields,
    #[error("EVT3 initial state polarity must be 0 or 1")]
    InvalidPolarity,
    #[error("EVT3 initial state coordinates exceed 11 bits")]
    CoordinatesOutOfRange,
    #[error(transparent)]
    Timestamp(#[from] Evt3TimestampStateError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Evt3TimestampStateError {
    #[error("EVT3 timestamp fields exceed 12 bits")]
    TimestampFieldsOutOfRange,
    #[error("EVT3 sensor time {sensor_time_us} exceeds the 56-bit timestamp domain")]
    SensorTimeOutOfRange { sensor_time_us: u64 },
    #[error(
        "EVT3 sensor time {sensor_time_us} precedes the {minimum_us}-microsecond minimum implied by its overflow and timestamp fields"
    )]
    SensorTimeBelowMinimum {
        sensor_time_us: u64,
        minimum_us: u64,
    },
    #[error("EVT3 sensor time {sensor_time_us} disagrees with overflow count {overflows}")]
    SensorTimeOverflowMismatch { sensor_time_us: u64, overflows: u32 },
}

pub fn validate_evt3_timestamp_state(
    sensor_time_us: u64,
    overflows: u32,
    previous_msb_t: u16,
    previous_lsb_t: u16,
) -> Result<(), Evt3TimestampStateError> {
    if previous_msb_t >= 1 << 12 || previous_lsb_t >= 1 << 12 {
        return Err(Evt3TimestampStateError::TimestampFieldsOutOfRange);
    }
    if sensor_time_us > MAX_EVT3_SENSOR_TIME_US {
        return Err(Evt3TimestampStateError::SensorTimeOutOfRange { sensor_time_us });
    }
    if sensor_time_us >> 24 != u64::from(overflows) {
        return Err(Evt3TimestampStateError::SensorTimeOverflowMismatch {
            sensor_time_us,
            overflows,
        });
    }
    let minimum_us = (u64::from(overflows) << 24)
        | (u64::from(previous_msb_t) << 12)
        | u64::from(previous_lsb_t);
    if sensor_time_us < minimum_us {
        return Err(Evt3TimestampStateError::SensorTimeBelowMinimum {
            sensor_time_us,
            minimum_us,
        });
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SensorClockStartMicros(NonZeroU64);

impl SensorClockStartMicros {
    pub fn new(value: u64) -> Option<Self> {
        NonZeroU64::new(value).map(Self)
    }

    pub fn get(self) -> u64 {
        self.0.get()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Evt3InitialState {
    pub sensor_time_us: u64,
    pub overflows: u32,
    pub previous_msb_t: u16,
    pub previous_lsb_t: u16,
    pub x: u16,
    pub y: u16,
    pub polarity_on: bool,
}

impl Evt3InitialState {
    pub fn encode(self) -> String {
        format!(
            "v1,{},{},{},{},{},{},{}",
            self.sensor_time_us,
            self.overflows,
            self.previous_msb_t,
            self.previous_lsb_t,
            self.x,
            self.y,
            if self.polarity_on { 1 } else { 0 }
        )
    }

    pub fn decode(value: &str) -> Result<Self, RawEvt3Error> {
        let mut fields = value.split(',');
        if fields.next() != Some("v1") {
            return Err(InitialStateError::UnsupportedVersion.into());
        }
        let parse = |name: &'static str, text: Option<&str>| -> Result<u64, InitialStateError> {
            let text = text.ok_or(InitialStateError::MissingField { name })?;
            text.parse::<u64>()
                .map_err(|source| InitialStateError::InvalidInteger { name, source })
        };
        let sensor_time_us = parse("sensor time", fields.next())?;
        let overflows = match u32::try_from(parse("overflow count", fields.next())?) {
            Ok(value) => value,
            Err(source) => {
                return Err(InitialStateError::Overflow {
                    name: "overflow count",
                    maximum: "uint32",
                    source,
                }
                .into());
            }
        };
        let previous_msb_t = match u16::try_from(parse("previous MSB time", fields.next())?) {
            Ok(value) => value,
            Err(source) => {
                return Err(InitialStateError::Overflow {
                    name: "previous MSB time",
                    maximum: "uint16",
                    source,
                }
                .into());
            }
        };
        let previous_lsb_t = match u16::try_from(parse("previous LSB time", fields.next())?) {
            Ok(value) => value,
            Err(source) => {
                return Err(InitialStateError::Overflow {
                    name: "previous LSB time",
                    maximum: "uint16",
                    source,
                }
                .into());
            }
        };
        let x = match u16::try_from(parse("x coordinate", fields.next())?) {
            Ok(value) => value,
            Err(source) => {
                return Err(InitialStateError::Overflow {
                    name: "x coordinate",
                    maximum: "uint16",
                    source,
                }
                .into());
            }
        };
        let y = match u16::try_from(parse("y coordinate", fields.next())?) {
            Ok(value) => value,
            Err(source) => {
                return Err(InitialStateError::Overflow {
                    name: "y coordinate",
                    maximum: "uint16",
                    source,
                }
                .into());
            }
        };
        let polarity = parse("polarity", fields.next())?;
        if fields.next().is_some() {
            return Err(InitialStateError::TrailingFields.into());
        }
        let polarity_on = match polarity {
            0 => false,
            1 => true,
            _ => return Err(InitialStateError::InvalidPolarity.into()),
        };
        if x >= 1 << 11 || y >= 1 << 11 {
            return Err(InitialStateError::CoordinatesOutOfRange.into());
        }
        validate_evt3_timestamp_state(sensor_time_us, overflows, previous_msb_t, previous_lsb_t)
            .map_err(InitialStateError::Timestamp)?;
        Ok(Self {
            sensor_time_us,
            overflows,
            previous_msb_t,
            previous_lsb_t,
            x,
            y,
            polarity_on,
        })
    }

    pub fn validate(&self) -> Result<(), RawEvt3Error> {
        validate_evt3_timestamp_state(
            self.sensor_time_us,
            self.overflows,
            self.previous_msb_t,
            self.previous_lsb_t,
        )
        .map_err(RawEvt3Error::InvalidTimestampState)?;
        if self.x >= 1 << 11 || self.y >= 1 << 11 {
            return Err(InitialStateError::CoordinatesOutOfRange.into());
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerVersion {
    V1,
    V2,
}

impl ContainerVersion {
    pub const CURRENT: Self = Self::V2;

    pub const fn code(self) -> u16 {
        match self {
            Self::V1 => 1,
            Self::V2 => 2,
        }
    }

    pub fn from_code(code: u16) -> Option<Self> {
        match code {
            1 => Some(Self::V1),
            2 => Some(Self::V2),
            _ => None,
        }
    }

    pub const fn container_name(self) -> &'static str {
        match self {
            Self::V1 => "raw-evt3-evidence-v1",
            Self::V2 => "raw-evt3-evidence-v2",
        }
    }

    pub const fn supports_attachments(self) -> bool {
        matches!(self, Self::V2)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AttachmentKind {
    ConfigurationState,
    DeviceCapabilities,
}

impl AttachmentKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ConfigurationState => "configuration_state",
            Self::DeviceCapabilities => "device_capabilities",
        }
    }

    pub const fn code(self) -> u16 {
        match self {
            Self::ConfigurationState => 1,
            Self::DeviceCapabilities => 2,
        }
    }

    pub fn from_code(code: u16) -> Option<Self> {
        match code {
            1 => Some(Self::ConfigurationState),
            2 => Some(Self::DeviceCapabilities),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawEvt3Attachment {
    pub kind: AttachmentKind,
    pub name: String,
    pub payload: Vec<u8>,
    pub crc32: u32,
}

impl RawEvt3Attachment {
    pub fn new(kind: AttachmentKind, name: impl Into<String>, payload: impl Into<Vec<u8>>) -> Self {
        let payload = payload.into();
        let mut crc = crate::format::Crc32::new();
        crc.update(&payload);
        Self {
            kind,
            name: name.into(),
            payload,
            crc32: crc.finish(),
        }
    }

    pub(crate) fn validate(&self) -> Result<(), RawEvt3Error> {
        if !crate::format::is_valid_attachment_name(&self.name) {
            return Err(RawEvt3Error::InvalidConfiguration(format!(
                "attachment name {:?} is not a bounded lowercase identifier",
                self.name
            )));
        }
        if self.payload.is_empty() || self.payload.len() > MAX_ATTACHMENT_BYTES {
            return Err(RawEvt3Error::InvalidConfiguration(format!(
                "{} attachment payload must contain 1 to {MAX_ATTACHMENT_BYTES} bytes",
                self.kind.as_str()
            )));
        }
        let mut crc = crate::format::Crc32::new();
        crc.update(&self.payload);
        if crc.finish() != self.crc32 {
            return Err(RawEvt3Error::InvalidConfiguration(format!(
                "{} attachment CRC-32 does not match its payload",
                self.kind.as_str()
            )));
        }
        Ok(())
    }
}

pub(crate) fn is_valid_attachment_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_ATTACHMENT_NAME_BYTES
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Evt3Encoding {
    Evt3,
}

impl Evt3Encoding {
    pub const fn as_str(self) -> &'static str {
        "evt3"
    }

    pub(crate) const fn code(self) -> u16 {
        EVT3_ENCODING
    }

    pub(crate) fn from_code(code: u16) -> Option<Self> {
        (code == EVT3_ENCODING).then_some(Self::Evt3)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    Camera,
    Synthetic,
    Replay,
}

impl SourceKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Camera => "camera",
            Self::Synthetic => "synthetic",
            Self::Replay => "replay",
        }
    }

    pub(crate) const fn code(self) -> u16 {
        match self {
            Self::Camera => 1,
            Self::Synthetic => 2,
            Self::Replay => 3,
        }
    }

    pub(crate) fn from_code(code: u16) -> Option<Self> {
        match code {
            1 => Some(Self::Camera),
            2 => Some(Self::Synthetic),
            3 => Some(Self::Replay),
            _ => None,
        }
    }

    pub(crate) fn from_manifest(value: &str) -> Option<Self> {
        match value {
            "camera" => Some(Self::Camera),
            "synthetic" => Some(Self::Synthetic),
            "replay" => Some(Self::Replay),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceModel {
    Unknown,
    PropheseeEvk4,
    PropheseeEvk3Hd,
}

impl SourceModel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::PropheseeEvk4 => "prophesee_evk4",
            Self::PropheseeEvk3Hd => "prophesee_evk3_hd",
        }
    }

    pub(crate) const fn code(self) -> u16 {
        match self {
            Self::Unknown => 0,
            Self::PropheseeEvk4 => 1,
            Self::PropheseeEvk3Hd => 2,
        }
    }

    pub(crate) fn from_code(code: u16) -> Option<Self> {
        match code {
            0 => Some(Self::Unknown),
            1 => Some(Self::PropheseeEvk4),
            2 => Some(Self::PropheseeEvk3Hd),
            _ => None,
        }
    }

    pub(crate) fn from_manifest(value: &str) -> Option<Self> {
        match value {
            "unknown" => Some(Self::Unknown),
            "prophesee_evk4" => Some(Self::PropheseeEvk4),
            "prophesee_evk3_hd" => Some(Self::PropheseeEvk3Hd),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SensorGeometry(native_stream_types::SensorGeometry);

impl SensorGeometry {
    pub fn new(width_px: u32, height_px: u32) -> Result<Self, RawEvt3Error> {
        native_stream_types::SensorGeometry::new_bounded(
            width_px,
            height_px,
            RAW_EVT3_SENSOR_BOUNDS,
        )
        .map(Self)
        .map_err(|error| invalid_configuration_geometry(width_px, height_px, error))
    }

    pub(crate) fn from_header(width_px: u32, height_px: u32) -> Result<Self, RawEvt3Error> {
        native_stream_types::SensorGeometry::new_bounded(
            width_px,
            height_px,
            RAW_EVT3_SENSOR_BOUNDS,
        )
        .map(Self)
        .map_err(|error| invalid_container_geometry(width_px, height_px, error))
    }

    pub const fn width_px(self) -> u32 {
        self.0.width()
    }

    pub const fn height_px(self) -> u32 {
        self.0.height()
    }

    pub const fn pixel_count(self) -> u64 {
        self.0.pixel_count()
    }
}

impl From<SensorGeometry> for native_stream_types::SensorGeometry {
    fn from(geometry: SensorGeometry) -> Self {
        geometry.0
    }
}

fn invalid_configuration_geometry(
    width_px: u32,
    height_px: u32,
    source: SensorGeometryError,
) -> RawEvt3Error {
    RawEvt3Error::InvalidGeometry {
        context: GeometryErrorContext::Configuration,
        width_px,
        height_px,
        source,
    }
}

fn invalid_container_geometry(
    width_px: u32,
    height_px: u32,
    source: SensorGeometryError,
) -> RawEvt3Error {
    RawEvt3Error::InvalidGeometry {
        context: GeometryErrorContext::Container,
        width_px,
        height_px,
        source,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceIdentity {
    pub kind: SourceKind,
    pub model: SourceModel,
    pub name: String,
    pub serial: String,
}

impl SourceIdentity {
    pub fn new(
        kind: SourceKind,
        model: SourceModel,
        name: impl Into<String>,
        serial: impl Into<String>,
    ) -> Result<Self, RawEvt3Error> {
        let identity = Self {
            kind,
            model,
            name: name.into(),
            serial: serial.into(),
        };
        identity.validate()?;
        Ok(identity)
    }

    pub(crate) fn validate(&self) -> Result<(), RawEvt3Error> {
        if self.name.is_empty() || self.name.len() > MAX_SOURCE_TEXT_BYTES {
            return Err(RawEvt3Error::InvalidConfiguration(format!(
                "source name must contain 1 to {MAX_SOURCE_TEXT_BYTES} bytes"
            )));
        }
        if self.serial.is_empty() || self.serial.len() > MAX_SOURCE_TEXT_BYTES {
            return Err(RawEvt3Error::InvalidConfiguration(format!(
                "source serial must contain 1 to {MAX_SOURCE_TEXT_BYTES} bytes"
            )));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestEntry {
    pub key: String,
    pub value: String,
}

impl ManifestEntry {
    pub fn new(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value: value.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerHeader {
    pub version: u16,
    pub encoding: Evt3Encoding,
    pub geometry: SensorGeometry,
    pub source: SourceIdentity,
    pub created_unix_ns: u64,
    pub session_id: [u8; 16],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostClockContract {
    SharedProcessHostMonotonicV1,
    LegacyProcessLocalOrigins,
}

impl HostClockContract {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SharedProcessHostMonotonicV1 => "shared_process_host_monotonic_ns_v1",
            Self::LegacyProcessLocalOrigins => "legacy_process_local_origins",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "shared_process_host_monotonic_ns_v1" => Some(Self::SharedProcessHostMonotonicV1),
            "legacy_process_local_origins" => Some(Self::LegacyProcessLocalOrigins),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawEvt3Spec {
    pub source: SourceIdentity,
    pub geometry: SensorGeometry,
    pub created_unix_ns: u64,
    pub session_id: [u8; 16],
    pub sensor_clock_start: Option<SensorClockStartMicros>,
    pub evt3_initial_state: Option<Evt3InitialState>,
    pub host_clock_contract: Option<HostClockContract>,
    pub manifest_entries: Vec<ManifestEntry>,
    pub attachments: Vec<RawEvt3Attachment>,
    pub version: ContainerVersion,
}

impl RawEvt3Spec {
    pub fn new(
        source: SourceIdentity,
        geometry: SensorGeometry,
        created_unix_ns: u64,
        session_id: [u8; 16],
    ) -> Self {
        Self {
            source,
            geometry,
            created_unix_ns,
            session_id,
            sensor_clock_start: None,
            evt3_initial_state: None,
            host_clock_contract: None,
            manifest_entries: Vec::new(),
            attachments: Vec::new(),
            version: ContainerVersion::CURRENT,
        }
    }

    pub fn with_sensor_clock_start(mut self, start: Option<SensorClockStartMicros>) -> Self {
        self.sensor_clock_start = start;
        self
    }

    pub fn with_host_clock_contract(mut self, contract: Option<HostClockContract>) -> Self {
        self.host_clock_contract = contract;
        self
    }

    pub fn with_evt3_initial_state(mut self, state: Option<Evt3InitialState>) -> Self {
        self.evt3_initial_state = state;
        self
    }

    pub fn with_manifest_entries(mut self, entries: Vec<ManifestEntry>) -> Self {
        self.manifest_entries = entries;
        self
    }

    pub fn with_attachments(mut self, attachments: Vec<RawEvt3Attachment>) -> Self {
        self.attachments = attachments;
        self
    }

    pub fn with_container_version(mut self, version: ContainerVersion) -> Self {
        self.version = version;
        self
    }

    pub(crate) fn validate(&self) -> Result<(), RawEvt3Error> {
        self.source.validate()?;
        if self.created_unix_ns == 0 {
            return Err(RawEvt3Error::InvalidConfiguration(
                "container creation timestamp must be a known nonzero UNIX time".into(),
            ));
        }
        if self.session_id == [0u8; 16] {
            return Err(RawEvt3Error::InvalidConfiguration(
                "container session identity must be nonzero".into(),
            ));
        }
        if !self.version.supports_attachments() && !self.attachments.is_empty() {
            return Err(RawEvt3Error::InvalidConfiguration(format!(
                "container version {} cannot carry attachments",
                self.version.code()
            )));
        }
        if let Some(start) = self.sensor_clock_start
            && start.get() > MAX_EVT3_SENSOR_TIME_US
        {
            return Err(RawEvt3Error::InvalidConfiguration(format!(
                "sensor clock start {} exceeds the 56-bit EVT3 timestamp domain",
                start.get()
            )));
        }
        if let Some(state) = self.evt3_initial_state {
            state.validate()?;
            if let Some(start) = self.sensor_clock_start
                && state.sensor_time_us != start.get()
            {
                return Err(RawEvt3Error::InvalidConfiguration(
                    "EVT3 initial state sensor time disagrees with the configured sensor clock start"
                        .into(),
                ));
            }
        }
        if self.attachments.len() > MAX_ATTACHMENTS {
            return Err(RawEvt3Error::InvalidConfiguration(format!(
                "container carries more than {MAX_ATTACHMENTS} attachments"
            )));
        }
        let mut kinds = BTreeSet::new();
        let mut names = BTreeSet::new();
        for attachment in &self.attachments {
            attachment.validate()?;
            if !kinds.insert(attachment.kind.code()) {
                return Err(RawEvt3Error::InvalidConfiguration(format!(
                    "duplicate {} attachment",
                    attachment.kind.as_str()
                )));
            }
            if !names.insert(attachment.name.as_str()) {
                return Err(RawEvt3Error::InvalidConfiguration(format!(
                    "duplicate attachment name {:?}",
                    attachment.name
                )));
            }
        }
        Ok(())
    }

    pub(crate) fn header(&self) -> ContainerHeader {
        ContainerHeader {
            version: self.version.code(),
            encoding: Evt3Encoding::Evt3,
            geometry: self.geometry,
            source: self.source.clone(),
            created_unix_ns: self.created_unix_ns,
            session_id: self.session_id,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompletionMarker {
    pub block_count: u64,
    pub payload_bytes: u64,
    pub payload_crc32: u32,
    pub completed_unix_ns: u64,
}
