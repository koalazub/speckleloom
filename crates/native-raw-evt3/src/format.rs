use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroU64,
};

use crate::RawEvt3Error;

pub const CONTAINER_VERSION: u16 = ContainerVersion::CURRENT.code();
pub const CONTAINER_NAME: &str = ContainerVersion::CURRENT.container_name();
pub const CONTAINER_VERSION_LEGACY: u16 = ContainerVersion::V1.code();
pub const CONTAINER_NAME_LEGACY: &str = ContainerVersion::V1.container_name();
pub const EVT3_ENCODING: u16 = 1;
pub const FILE_MAGIC: [u8; 8] = *b"PCAPEV3E";
pub const WRITER_NAME: &str = concat!("native-raw-evt3/", env!("CARGO_PKG_VERSION"));
pub const EMPTY_MANIFEST_VALUE: &str = "\0";
pub const MANIFEST_SENSOR_CLOCK_START: &str = "config.sensor.clock_start_us";
pub const MAX_ATTACHMENTS: usize = 8;
pub const MAX_ATTACHMENT_BYTES: usize = 4 * 1024 * 1024;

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

pub(crate) const BLOCK_MAGIC: u32 = u32::from_le_bytes(*b"EVB1");
pub(crate) const COMPLETION_MAGIC: u32 = u32::from_le_bytes(*b"EVC1");
pub(crate) const ATTACHMENT_MAGIC: u32 = u32::from_le_bytes(*b"EVA1");
pub(crate) const RECORD_TRAILER_MAGIC: u32 = u32::from_le_bytes(*b"ENDR");
pub(crate) const COMPLETION_MARKER: u64 = u64::from_le_bytes(*b"PCAPDONE");
pub(crate) const HEADER_FLAG_ATTACHMENTS: u16 = 1;

pub(crate) const FILE_HEADER_FIXED_BYTES: usize = 64;
pub(crate) const RECORD_HEADER_BYTES: usize = 16;
pub(crate) const BLOCK_BODY_BYTES: usize = 32;
pub(crate) const COMPLETION_BODY_BYTES: usize = 40;
pub(crate) const ATTACHMENT_ENTRY_HEADER_BYTES: usize = 16;
pub(crate) const RECORD_TRAILER_BYTES: usize = 4;
pub(crate) const BLOCK_RECORD_OVERHEAD_BYTES: usize =
    RECORD_HEADER_BYTES + BLOCK_BODY_BYTES + RECORD_TRAILER_BYTES;
#[cfg(test)]
pub(crate) const COMPLETION_RECORD_BYTES: usize =
    RECORD_HEADER_BYTES + COMPLETION_BODY_BYTES + RECORD_TRAILER_BYTES;

pub(crate) const RECORD_KIND_BLOCK: u16 = 1;
pub(crate) const RECORD_KIND_COMPLETION: u16 = 2;
pub(crate) const RECORD_KIND_ATTACHMENTS: u16 = 3;

pub const MAX_BLOCK_PAYLOAD_BYTES: usize = 1024 * 1024;
pub const MAX_POOL_SLOTS: usize = 4096;
pub const MAX_POOL_BYTES: usize = 64 * 1024 * 1024;
pub const DEFAULT_POOL_SLOTS: usize = 256;
pub const DEFAULT_BLOCK_CAPACITY_BYTES: usize = 64 * 1024;

pub(crate) const MAX_MANIFEST_BYTES: usize = 64 * 1024;
pub(crate) const MAX_MANIFEST_ENTRIES: usize = 128;
pub(crate) const MAX_MANIFEST_KEY_BYTES: usize = 128;
pub(crate) const MAX_MANIFEST_VALUE_BYTES: usize = 4096;
pub(crate) const MAX_SOURCE_TEXT_BYTES: usize = 256;
pub(crate) const MAX_ATTACHMENT_NAME_BYTES: usize = 128;
pub(crate) const MAX_ATTACHMENT_BODY_BYTES: usize = MAX_ATTACHMENTS
    * (ATTACHMENT_ENTRY_HEADER_BYTES + MAX_ATTACHMENT_NAME_BYTES + MAX_ATTACHMENT_BYTES)
    + 4;
pub(crate) const MAX_SENSOR_EDGE_PX: u32 = 65_535;
pub(crate) const MAX_SENSOR_PIXELS: u64 = 16_777_216;

pub(crate) const MANIFEST_SOURCE_KIND: &str = "source.kind";
pub(crate) const MANIFEST_SOURCE_MODEL: &str = "source.model";
pub(crate) const MANIFEST_SOURCE_NAME: &str = "source.name";
pub(crate) const MANIFEST_SOURCE_SERIAL: &str = "source.serial";
pub(crate) const MANIFEST_CONFIG_ENCODING: &str = "config.encoding";
pub(crate) const MANIFEST_SENSOR_WIDTH: &str = "config.sensor.width_px";
pub(crate) const MANIFEST_SENSOR_HEIGHT: &str = "config.sensor.height_px";
pub(crate) const MANIFEST_PROVENANCE_CONTAINER: &str = "provenance.container";
pub(crate) const MANIFEST_PROVENANCE_WRITER: &str = "provenance.writer";
pub(crate) const MANIFEST_PROVENANCE_CREATED: &str = "provenance.created_unix_ns";
pub(crate) const MANIFEST_PROVENANCE_SESSION: &str = "provenance.session_id";
pub(crate) const MANIFEST_PROVENANCE_HOST_TIME: &str = "provenance.host_receipt_time";
pub(crate) const MANIFEST_PROVENANCE_BLOCK_LAYOUT: &str = "provenance.block_layout";
pub(crate) const MANIFEST_PROVENANCE_COMPLETION: &str = "provenance.completion";
pub(crate) const MANIFEST_PROVENANCE_ATTACHMENTS: &str = "provenance.attachments";
pub(crate) const HOST_RECEIPT_TIME_PROVENANCE: &str = "unix_ns_and_monotonic_ns";
pub(crate) const BLOCK_LAYOUT_PROVENANCE: &str =
    "host_sequence,host_receipt_unix_ns,host_receipt_monotonic_ns,payload_length,payload";
pub(crate) const COMPLETION_PROVENANCE: &str = "in_file_record_kind_2";
pub(crate) const ATTACHMENT_LAYOUT_PROVENANCE: &str =
    "attachment_record_kind_3,kind,name,payload,payload_crc32";

const RESERVED_MANIFEST_KEYS: [&str; 16] = [
    MANIFEST_SOURCE_KIND,
    MANIFEST_SOURCE_MODEL,
    MANIFEST_SOURCE_NAME,
    MANIFEST_SOURCE_SERIAL,
    MANIFEST_CONFIG_ENCODING,
    MANIFEST_SENSOR_WIDTH,
    MANIFEST_SENSOR_HEIGHT,
    MANIFEST_SENSOR_CLOCK_START,
    MANIFEST_PROVENANCE_CONTAINER,
    MANIFEST_PROVENANCE_WRITER,
    MANIFEST_PROVENANCE_CREATED,
    MANIFEST_PROVENANCE_SESSION,
    MANIFEST_PROVENANCE_HOST_TIME,
    MANIFEST_PROVENANCE_BLOCK_LAYOUT,
    MANIFEST_PROVENANCE_COMPLETION,
    MANIFEST_PROVENANCE_ATTACHMENTS,
];

const CRC32_TABLE: [u32; 256] = build_crc32_table();

const fn build_crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut index = 0;
    while index < 256 {
        let mut value = index as u32;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 1 != 0 {
                0xEDB8_8320 ^ (value >> 1)
            } else {
                value >> 1
            };
            bit += 1;
        }
        table[index] = value;
        index += 1;
    }
    table
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Crc32 {
    state: u32,
}

impl Crc32 {
    pub(crate) fn new() -> Self {
        Self { state: u32::MAX }
    }

    pub(crate) fn update(&mut self, bytes: &[u8]) {
        let mut state = self.state;
        for byte in bytes {
            let index = ((state ^ u32::from(*byte)) & 0xFF) as usize;
            state = CRC32_TABLE[index] ^ (state >> 8);
        }
        self.state = state;
    }

    pub(crate) fn finish(self) -> u32 {
        !self.state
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
        let mut crc = Crc32::new();
        crc.update(&payload);
        Self {
            kind,
            name: name.into(),
            payload,
            crc32: crc.finish(),
        }
    }

    pub(crate) fn validate(&self) -> Result<(), RawEvt3Error> {
        if !is_valid_attachment_name(&self.name) {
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
        let mut crc = Crc32::new();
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
pub struct SensorGeometry {
    pub width_px: u32,
    pub height_px: u32,
}

impl SensorGeometry {
    pub fn new(width_px: u32, height_px: u32) -> Result<Self, RawEvt3Error> {
        let geometry = Self {
            width_px,
            height_px,
        };
        if geometry.is_valid() {
            Ok(geometry)
        } else {
            Err(RawEvt3Error::InvalidConfiguration(format!(
                "sensor geometry {width_px}x{height_px} is outside the supported bounds"
            )))
        }
    }

    pub(crate) fn is_valid(&self) -> bool {
        let width = u64::from(self.width_px);
        let height = u64::from(self.height_px);
        self.width_px != 0
            && self.height_px != 0
            && self.width_px <= MAX_SENSOR_EDGE_PX
            && self.height_px <= MAX_SENSOR_EDGE_PX
            && width
                .checked_mul(height)
                .is_some_and(|pixels| pixels <= MAX_SENSOR_PIXELS)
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

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct EvidenceManifest {
    entries: BTreeMap<String, String>,
}

impl EvidenceManifest {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries.get(key).map(String::as_str)
    }

    pub fn entries(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn sensor_clock_start(&self) -> Result<Option<SensorClockStartMicros>, RawEvt3Error> {
        let Some(value) = self.entries.get(MANIFEST_SENSOR_CLOCK_START) else {
            return Ok(None);
        };
        value
            .parse::<u64>()
            .ok()
            .and_then(SensorClockStartMicros::new)
            .map(Some)
            .ok_or_else(|| {
                RawEvt3Error::InvalidContainer(
                    "sensor clock start must be a positive decimal microsecond timestamp".into(),
                )
            })
    }

    pub(crate) fn assemble(spec: &RawEvt3Spec) -> Result<Self, RawEvt3Error> {
        let mut entries = BTreeMap::new();
        for entry in &spec.manifest_entries {
            validate_manifest_key(&entry.key)?;
            validate_manifest_value(&entry.value)?;
            if RESERVED_MANIFEST_KEYS.contains(&entry.key.as_str()) {
                return Err(RawEvt3Error::InvalidConfiguration(format!(
                    "manifest key {:?} is reserved by the container",
                    entry.key
                )));
            }
            if entries
                .insert(entry.key.clone(), entry.value.clone())
                .is_some()
            {
                return Err(RawEvt3Error::InvalidConfiguration(format!(
                    "duplicate manifest key {:?}",
                    entry.key
                )));
            }
        }
        for (key, value) in required_manifest_entries(&spec.header()) {
            entries.insert(key.to_owned(), value);
        }
        if let Some(start) = spec.sensor_clock_start {
            entries.insert(
                MANIFEST_SENSOR_CLOCK_START.to_owned(),
                start.get().to_string(),
            );
        }
        if entries.len() > MAX_MANIFEST_ENTRIES {
            return Err(RawEvt3Error::InvalidConfiguration(format!(
                "manifest has more than {MAX_MANIFEST_ENTRIES} entries"
            )));
        }
        let manifest = Self { entries };
        if manifest.encode().len() > MAX_MANIFEST_BYTES {
            return Err(RawEvt3Error::InvalidConfiguration(format!(
                "manifest exceeds {MAX_MANIFEST_BYTES} bytes"
            )));
        }
        Ok(manifest)
    }

    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&(self.entries.len() as u32).to_le_bytes());
        for (key, value) in &self.entries {
            bytes.extend_from_slice(&(key.len() as u16).to_le_bytes());
            bytes.extend_from_slice(&(value.len() as u16).to_le_bytes());
            bytes.extend_from_slice(key.as_bytes());
            bytes.extend_from_slice(value.as_bytes());
        }
        bytes
    }

    pub(crate) fn decode(bytes: &[u8]) -> Result<Self, RawEvt3Error> {
        let mut cursor = 0;
        let count = read_u32(bytes, &mut cursor)?;
        if count as usize > MAX_MANIFEST_ENTRIES {
            return Err(RawEvt3Error::InvalidContainer(format!(
                "manifest has {count} entries, above the supported {MAX_MANIFEST_ENTRIES}"
            )));
        }
        let mut entries = BTreeMap::new();
        let mut previous_key: Option<String> = None;
        for _ in 0..count {
            let key_length = read_u16(bytes, &mut cursor)? as usize;
            let value_length = read_u16(bytes, &mut cursor)? as usize;
            if key_length == 0 || key_length > MAX_MANIFEST_KEY_BYTES {
                return Err(RawEvt3Error::InvalidContainer(
                    "manifest key length is outside the supported bounds".into(),
                ));
            }
            if value_length == 0 || value_length > MAX_MANIFEST_VALUE_BYTES {
                return Err(RawEvt3Error::InvalidContainer(
                    "manifest value length is outside the supported bounds".into(),
                ));
            }
            let key = read_manifest_text(bytes, &mut cursor, key_length)?;
            let value = read_manifest_text(bytes, &mut cursor, value_length)?;
            validate_manifest_key(&key)
                .map_err(|error| RawEvt3Error::InvalidContainer(error.to_string()))?;
            validate_manifest_value(&value)
                .map_err(|error| RawEvt3Error::InvalidContainer(error.to_string()))?;
            if previous_key
                .as_deref()
                .is_some_and(|previous| previous >= key.as_str())
            {
                return Err(RawEvt3Error::InvalidContainer(
                    "manifest keys are not strictly ordered and unique".into(),
                ));
            }
            previous_key = Some(key.clone());
            entries.insert(key, value);
        }
        if cursor != bytes.len() {
            return Err(RawEvt3Error::InvalidContainer(
                "manifest has trailing bytes".into(),
            ));
        }
        Ok(Self { entries })
    }

    pub(crate) fn validate_header(&self, header: &ContainerHeader) -> Result<(), RawEvt3Error> {
        let version = ContainerVersion::from_code(header.version).ok_or_else(|| {
            RawEvt3Error::InvalidContainer(format!(
                "unsupported container version {}",
                header.version
            ))
        })?;
        let kind = self.required(MANIFEST_SOURCE_KIND)?;
        if SourceKind::from_manifest(kind) != Some(header.source.kind) {
            return Err(manifest_mismatch(MANIFEST_SOURCE_KIND));
        }
        let model = self.required(MANIFEST_SOURCE_MODEL)?;
        if SourceModel::from_manifest(model) != Some(header.source.model) {
            return Err(manifest_mismatch(MANIFEST_SOURCE_MODEL));
        }
        if self.required(MANIFEST_SOURCE_NAME)? != header.source.name {
            return Err(manifest_mismatch(MANIFEST_SOURCE_NAME));
        }
        if self.required(MANIFEST_SOURCE_SERIAL)? != header.source.serial {
            return Err(manifest_mismatch(MANIFEST_SOURCE_SERIAL));
        }
        if self.required(MANIFEST_CONFIG_ENCODING)? != header.encoding.as_str() {
            return Err(manifest_mismatch(MANIFEST_CONFIG_ENCODING));
        }
        if self.required(MANIFEST_SENSOR_WIDTH)? != header.geometry.width_px.to_string() {
            return Err(manifest_mismatch(MANIFEST_SENSOR_WIDTH));
        }
        if self.required(MANIFEST_SENSOR_HEIGHT)? != header.geometry.height_px.to_string() {
            return Err(manifest_mismatch(MANIFEST_SENSOR_HEIGHT));
        }
        if self.required(MANIFEST_PROVENANCE_CONTAINER)? != version.container_name() {
            return Err(manifest_mismatch(MANIFEST_PROVENANCE_CONTAINER));
        }
        if self.required(MANIFEST_PROVENANCE_WRITER)?.is_empty() {
            return Err(manifest_mismatch(MANIFEST_PROVENANCE_WRITER));
        }
        if self.required(MANIFEST_PROVENANCE_CREATED)? != header.created_unix_ns.to_string() {
            return Err(manifest_mismatch(MANIFEST_PROVENANCE_CREATED));
        }
        if self.required(MANIFEST_PROVENANCE_SESSION)? != session_id_hex(&header.session_id) {
            return Err(manifest_mismatch(MANIFEST_PROVENANCE_SESSION));
        }
        if self.required(MANIFEST_PROVENANCE_HOST_TIME)? != HOST_RECEIPT_TIME_PROVENANCE {
            return Err(manifest_mismatch(MANIFEST_PROVENANCE_HOST_TIME));
        }
        if self.required(MANIFEST_PROVENANCE_BLOCK_LAYOUT)? != BLOCK_LAYOUT_PROVENANCE {
            return Err(manifest_mismatch(MANIFEST_PROVENANCE_BLOCK_LAYOUT));
        }
        if self.required(MANIFEST_PROVENANCE_COMPLETION)? != COMPLETION_PROVENANCE {
            return Err(manifest_mismatch(MANIFEST_PROVENANCE_COMPLETION));
        }
        if version.supports_attachments()
            && self.required(MANIFEST_PROVENANCE_ATTACHMENTS)? != ATTACHMENT_LAYOUT_PROVENANCE
        {
            return Err(manifest_mismatch(MANIFEST_PROVENANCE_ATTACHMENTS));
        }
        Ok(())
    }

    fn required(&self, key: &str) -> Result<&str, RawEvt3Error> {
        self.get(key)
            .ok_or_else(|| RawEvt3Error::InvalidContainer(format!("manifest is missing {key:?}")))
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawEvt3Spec {
    pub source: SourceIdentity,
    pub geometry: SensorGeometry,
    pub created_unix_ns: u64,
    pub session_id: [u8; 16],
    pub sensor_clock_start: Option<SensorClockStartMicros>,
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
            manifest_entries: Vec::new(),
            attachments: Vec::new(),
            version: ContainerVersion::CURRENT,
        }
    }

    pub fn with_sensor_clock_start(mut self, start: Option<SensorClockStartMicros>) -> Self {
        self.sensor_clock_start = start;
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
        if !self.geometry.is_valid() {
            return Err(RawEvt3Error::InvalidConfiguration(format!(
                "sensor geometry {}x{} is outside the supported bounds",
                self.geometry.width_px, self.geometry.height_px
            )));
        }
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

pub(crate) fn encode_header(
    header: &ContainerHeader,
    manifest: &EvidenceManifest,
) -> Result<Vec<u8>, RawEvt3Error> {
    let name = header.source.name.as_bytes();
    let serial = header.source.serial.as_bytes();
    let manifest_bytes = manifest.encode();
    if name.is_empty() || name.len() > MAX_SOURCE_TEXT_BYTES {
        return Err(RawEvt3Error::InvalidConfiguration(
            "source name is outside the supported bounds".into(),
        ));
    }
    if serial.is_empty() || serial.len() > MAX_SOURCE_TEXT_BYTES {
        return Err(RawEvt3Error::InvalidConfiguration(
            "source serial is outside the supported bounds".into(),
        ));
    }
    if manifest_bytes.len() > MAX_MANIFEST_BYTES {
        return Err(RawEvt3Error::InvalidConfiguration(
            "manifest exceeds the supported bounds".into(),
        ));
    }
    let mut fixed = [0u8; FILE_HEADER_FIXED_BYTES];
    fixed[0..8].copy_from_slice(&FILE_MAGIC);
    fixed[8..10].copy_from_slice(&header.version.to_le_bytes());
    fixed[10..12].copy_from_slice(&header.encoding.code().to_le_bytes());
    let flags = if ContainerVersion::from_code(header.version)
        .is_some_and(ContainerVersion::supports_attachments)
    {
        HEADER_FLAG_ATTACHMENTS
    } else {
        0
    };
    fixed[12..14].copy_from_slice(&flags.to_le_bytes());
    fixed[14..16].copy_from_slice(&0u16.to_le_bytes());
    fixed[16..20].copy_from_slice(&header.geometry.width_px.to_le_bytes());
    fixed[20..24].copy_from_slice(&header.geometry.height_px.to_le_bytes());
    fixed[24..26].copy_from_slice(&header.source.kind.code().to_le_bytes());
    fixed[26..28].copy_from_slice(&header.source.model.code().to_le_bytes());
    fixed[28..36].copy_from_slice(&header.created_unix_ns.to_le_bytes());
    fixed[36..52].copy_from_slice(&header.session_id);
    fixed[52..54].copy_from_slice(&(name.len() as u16).to_le_bytes());
    fixed[54..56].copy_from_slice(&(serial.len() as u16).to_le_bytes());
    fixed[56..60].copy_from_slice(&(manifest_bytes.len() as u32).to_le_bytes());
    let mut crc = Crc32::new();
    crc.update(&fixed[..60]);
    crc.update(name);
    crc.update(serial);
    crc.update(&manifest_bytes);
    fixed[60..64].copy_from_slice(&crc.finish().to_le_bytes());
    let mut bytes = Vec::with_capacity(
        FILE_HEADER_FIXED_BYTES + name.len() + serial.len() + manifest_bytes.len(),
    );
    bytes.extend_from_slice(&fixed);
    bytes.extend_from_slice(name);
    bytes.extend_from_slice(serial);
    bytes.extend_from_slice(&manifest_bytes);
    Ok(bytes)
}

pub(crate) fn encode_block_record(
    scratch: &mut Vec<u8>,
    sequence: u64,
    host_receipt_unix_ns: u64,
    host_receipt_monotonic_ns: u64,
    payload: &[u8],
) {
    scratch.clear();
    let body_length = BLOCK_BODY_BYTES as u32 + payload.len() as u32;
    scratch.extend_from_slice(&BLOCK_MAGIC.to_le_bytes());
    scratch.extend_from_slice(&RECORD_KIND_BLOCK.to_le_bytes());
    scratch.extend_from_slice(&0u16.to_le_bytes());
    scratch.extend_from_slice(&body_length.to_le_bytes());
    scratch.extend_from_slice(&0u32.to_le_bytes());
    let body_start = scratch.len();
    scratch.extend_from_slice(&sequence.to_le_bytes());
    scratch.extend_from_slice(&host_receipt_unix_ns.to_le_bytes());
    scratch.extend_from_slice(&host_receipt_monotonic_ns.to_le_bytes());
    scratch.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    scratch.extend_from_slice(&0u32.to_le_bytes());
    scratch.extend_from_slice(payload);
    let mut crc = Crc32::new();
    crc.update(&scratch[body_start..]);
    scratch[12..16].copy_from_slice(&crc.finish().to_le_bytes());
    scratch.extend_from_slice(&RECORD_TRAILER_MAGIC.to_le_bytes());
}

pub(crate) fn encode_attachment_record(scratch: &mut Vec<u8>, attachments: &[&RawEvt3Attachment]) {
    scratch.clear();
    let body_length = attachments.iter().fold(4usize, |bytes, attachment| {
        bytes
            .saturating_add(ATTACHMENT_ENTRY_HEADER_BYTES)
            .saturating_add(attachment.name.len())
            .saturating_add(attachment.payload.len())
    });
    scratch.extend_from_slice(&ATTACHMENT_MAGIC.to_le_bytes());
    scratch.extend_from_slice(&RECORD_KIND_ATTACHMENTS.to_le_bytes());
    scratch.extend_from_slice(&0u16.to_le_bytes());
    scratch.extend_from_slice(&(body_length as u32).to_le_bytes());
    scratch.extend_from_slice(&0u32.to_le_bytes());
    let body_start = scratch.len();
    scratch.extend_from_slice(&(attachments.len() as u32).to_le_bytes());
    for attachment in attachments {
        scratch.extend_from_slice(&attachment.kind.code().to_le_bytes());
        scratch.extend_from_slice(&0u16.to_le_bytes());
        scratch.extend_from_slice(&(attachment.name.len() as u16).to_le_bytes());
        scratch.extend_from_slice(&0u16.to_le_bytes());
        scratch.extend_from_slice(&(attachment.payload.len() as u32).to_le_bytes());
        scratch.extend_from_slice(&attachment.crc32.to_le_bytes());
        scratch.extend_from_slice(attachment.name.as_bytes());
        scratch.extend_from_slice(&attachment.payload);
    }
    let mut crc = Crc32::new();
    crc.update(&scratch[body_start..]);
    scratch[12..16].copy_from_slice(&crc.finish().to_le_bytes());
    scratch.extend_from_slice(&RECORD_TRAILER_MAGIC.to_le_bytes());
}

pub(crate) fn encode_completion_record(scratch: &mut Vec<u8>, marker: CompletionMarker) {
    scratch.clear();
    scratch.extend_from_slice(&COMPLETION_MAGIC.to_le_bytes());
    scratch.extend_from_slice(&RECORD_KIND_COMPLETION.to_le_bytes());
    scratch.extend_from_slice(&0u16.to_le_bytes());
    scratch.extend_from_slice(&(COMPLETION_BODY_BYTES as u32).to_le_bytes());
    scratch.extend_from_slice(&0u32.to_le_bytes());
    let body_start = scratch.len();
    scratch.extend_from_slice(&marker.block_count.to_le_bytes());
    scratch.extend_from_slice(&marker.payload_bytes.to_le_bytes());
    scratch.extend_from_slice(&marker.completed_unix_ns.to_le_bytes());
    scratch.extend_from_slice(&marker.payload_crc32.to_le_bytes());
    scratch.extend_from_slice(&0u32.to_le_bytes());
    scratch.extend_from_slice(&COMPLETION_MARKER.to_le_bytes());
    let mut crc = Crc32::new();
    crc.update(&scratch[body_start..]);
    scratch[12..16].copy_from_slice(&crc.finish().to_le_bytes());
    scratch.extend_from_slice(&RECORD_TRAILER_MAGIC.to_le_bytes());
}

pub(crate) fn session_id_hex(session_id: &[u8; 16]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(32);
    for byte in session_id {
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 0x0F) as usize] as char);
    }
    encoded
}

pub(crate) fn read_u16(bytes: &[u8], cursor: &mut usize) -> Result<u16, RawEvt3Error> {
    let end = cursor
        .checked_add(2)
        .ok_or_else(|| RawEvt3Error::InvalidContainer("length cursor overflowed".into()))?;
    let slice = bytes
        .get(*cursor..end)
        .ok_or_else(|| RawEvt3Error::InvalidContainer("truncated integer field".into()))?;
    *cursor = end;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

pub(crate) fn read_u32(bytes: &[u8], cursor: &mut usize) -> Result<u32, RawEvt3Error> {
    let end = cursor
        .checked_add(4)
        .ok_or_else(|| RawEvt3Error::InvalidContainer("length cursor overflowed".into()))?;
    let slice = bytes
        .get(*cursor..end)
        .ok_or_else(|| RawEvt3Error::InvalidContainer("truncated integer field".into()))?;
    *cursor = end;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_manifest_text(
    bytes: &[u8],
    cursor: &mut usize,
    length: usize,
) -> Result<String, RawEvt3Error> {
    let end = cursor
        .checked_add(length)
        .ok_or_else(|| RawEvt3Error::InvalidContainer("manifest length overflowed".into()))?;
    let slice = bytes
        .get(*cursor..end)
        .ok_or_else(|| RawEvt3Error::InvalidContainer("truncated manifest field".into()))?;
    *cursor = end;
    std::str::from_utf8(slice)
        .map(str::to_owned)
        .map_err(|_| RawEvt3Error::InvalidContainer("manifest text is not UTF-8".into()))
}

fn validate_manifest_key(key: &str) -> Result<(), RawEvt3Error> {
    let valid = !key.is_empty()
        && key.len() <= MAX_MANIFEST_KEY_BYTES
        && key.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
        });
    if valid {
        Ok(())
    } else {
        Err(RawEvt3Error::InvalidConfiguration(format!(
            "manifest key {key:?} is not a bounded lowercase identifier"
        )))
    }
}

fn validate_manifest_value(value: &str) -> Result<(), RawEvt3Error> {
    if value.is_empty() || value.len() > MAX_MANIFEST_VALUE_BYTES {
        Err(RawEvt3Error::InvalidConfiguration(format!(
            "manifest value must contain 1 to {MAX_MANIFEST_VALUE_BYTES} bytes"
        )))
    } else {
        Ok(())
    }
}

fn required_manifest_entries(header: &ContainerHeader) -> Vec<(&'static str, String)> {
    let version = ContainerVersion::from_code(header.version).unwrap_or(ContainerVersion::CURRENT);
    let mut entries = vec![
        (MANIFEST_SOURCE_KIND, header.source.kind.as_str().to_owned()),
        (
            MANIFEST_SOURCE_MODEL,
            header.source.model.as_str().to_owned(),
        ),
        (MANIFEST_SOURCE_NAME, header.source.name.clone()),
        (MANIFEST_SOURCE_SERIAL, header.source.serial.clone()),
        (
            MANIFEST_CONFIG_ENCODING,
            header.encoding.as_str().to_owned(),
        ),
        (MANIFEST_SENSOR_WIDTH, header.geometry.width_px.to_string()),
        (
            MANIFEST_SENSOR_HEIGHT,
            header.geometry.height_px.to_string(),
        ),
        (
            MANIFEST_PROVENANCE_CONTAINER,
            version.container_name().to_owned(),
        ),
        (MANIFEST_PROVENANCE_WRITER, WRITER_NAME.to_owned()),
        (
            MANIFEST_PROVENANCE_CREATED,
            header.created_unix_ns.to_string(),
        ),
        (
            MANIFEST_PROVENANCE_SESSION,
            session_id_hex(&header.session_id),
        ),
        (
            MANIFEST_PROVENANCE_HOST_TIME,
            HOST_RECEIPT_TIME_PROVENANCE.to_owned(),
        ),
        (
            MANIFEST_PROVENANCE_BLOCK_LAYOUT,
            BLOCK_LAYOUT_PROVENANCE.to_owned(),
        ),
        (
            MANIFEST_PROVENANCE_COMPLETION,
            COMPLETION_PROVENANCE.to_owned(),
        ),
    ];
    if version.supports_attachments() {
        entries.push((
            MANIFEST_PROVENANCE_ATTACHMENTS,
            ATTACHMENT_LAYOUT_PROVENANCE.to_owned(),
        ));
    }
    entries
}

fn manifest_mismatch(key: &str) -> RawEvt3Error {
    RawEvt3Error::InvalidContainer(format!(
        "manifest field {key:?} disagrees with the file header"
    ))
}
