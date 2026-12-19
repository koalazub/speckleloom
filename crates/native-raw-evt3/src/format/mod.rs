mod codec;
mod crc;
mod manifest;
mod types;

pub(crate) use codec::{
    encode_attachment_record, encode_block_record, encode_completion_record, encode_header,
    session_id_hex,
};
pub(crate) use crc::Crc32;
pub use manifest::EvidenceManifest;
pub use manifest::ManifestFieldError;
pub(crate) use types::is_valid_attachment_name;
pub use types::{
    AttachmentKind, CompletionMarker, ContainerHeader, ContainerVersion, Evt3Encoding,
    Evt3InitialState, Evt3TimestampStateError, GeometryErrorContext, HostClockContract,
    InitialStateError, ManifestEntry, RawEvt3Attachment, RawEvt3Spec, SensorClockStartMicros,
    SensorGeometry, SourceIdentity, SourceKind, SourceModel, TextContext,
    validate_evt3_timestamp_state,
};

pub const CONTAINER_VERSION: u16 = ContainerVersion::CURRENT.code();
pub const CONTAINER_NAME: &str = ContainerVersion::CURRENT.container_name();
pub const CONTAINER_VERSION_LEGACY: u16 = ContainerVersion::V1.code();
pub const CONTAINER_NAME_LEGACY: &str = ContainerVersion::V1.container_name();
pub const EVT3_ENCODING: u16 = 1;
pub const MAX_EVT3_SENSOR_TIME_US: u64 = (1_u64 << 56) - 1;
pub const FILE_MAGIC: [u8; 8] = *b"PCAPEV3E";
pub const WRITER_NAME: &str = concat!("native-raw-evt3/", env!("CARGO_PKG_VERSION"));
pub const EMPTY_MANIFEST_VALUE: &str = "\0";
pub const MANIFEST_SENSOR_CLOCK_START: &str = "config.sensor.clock_start_us";
pub const MANIFEST_EVT3_INITIAL_STATE: &str = "config.evt3.initial_state";
pub const MAX_ATTACHMENTS: usize = 8;
pub const MAX_ATTACHMENT_BYTES: usize = 4 * 1024 * 1024;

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
pub(crate) const MANIFEST_PROVENANCE_HOST_CLOCK: &str = "provenance.host_clock_contract";
pub(crate) const MANIFEST_PROVENANCE_BLOCK_LAYOUT: &str = "provenance.block_layout";
pub(crate) const MANIFEST_PROVENANCE_COMPLETION: &str = "provenance.completion";
pub(crate) const MANIFEST_PROVENANCE_ATTACHMENTS: &str = "provenance.attachments";
pub(crate) const HOST_RECEIPT_TIME_PROVENANCE: &str = "unix_ns_and_monotonic_ns";
pub(crate) const BLOCK_LAYOUT_PROVENANCE: &str =
    "host_sequence,host_receipt_unix_ns,host_receipt_monotonic_ns,payload_length,payload";
pub(crate) const COMPLETION_PROVENANCE: &str = "in_file_record_kind_2";
pub(crate) const ATTACHMENT_LAYOUT_PROVENANCE: &str =
    "attachment_record_kind_3,kind,name,payload,payload_crc32";
