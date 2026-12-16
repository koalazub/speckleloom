mod attachment;
mod completion;
mod decode;
mod model;
mod recording_provenance;
mod scan;
#[cfg(test)]
mod tests;

pub(crate) use completion::RecordingCompletion;
pub(crate) use model::{
    DeviceGeometry, RecordingStats, ScanContext, ScanResult, SensorRecord, TimeStats,
};
pub(crate) use recording_provenance::{
    ProvenanceAttachment, provenance_attachment, recording_provenance_json,
    validate_recording_provenance,
};
pub(crate) use scan::{
    report_progress, scan_mcap, scan_mcap_visiting, scan_mcap_with_context, scan_mcap_with_progress,
};

pub(crate) const MAX_MCAP_RECORD_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const MAX_MCAP_READ_REQUEST_BYTES: usize = MAX_MCAP_RECORD_BYTES + 64;
pub(crate) const PROGRESS_INTERVAL_BYTES: u64 = 1024 * 1024;
pub(crate) const MAX_DEFINITION_BYTES: usize = 256 * 1024;
pub(crate) const MAX_RECORDING_CONFIGURATION_FIELDS: usize = 32;
pub(crate) const MAX_RECORDING_CONFIGURATION_TEXT_BYTES: usize = 4096;
pub(crate) const MAX_RECORDING_CONFIGURATION_BYTES: usize = 256 * 1024;
pub(crate) const MAX_RECORDING_CONFIGURATION_ATTACHMENT_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const MAX_COMPLETION_ERROR_BYTES: usize = 32 * 1024;
pub(crate) const RECORDING_PROVENANCE_KEYS: [&str; 7] = [
    "configuration_state_status",
    "configuration_state_sha256",
    "configuration_state_missing_reason",
    "configuration_acknowledged_application_status",
    "device_capabilities_status",
    "device_capabilities_sha256",
    "device_capabilities_missing_reason",
];
pub(crate) const LEGACY_RECORDING_PROVENANCE_KEYS: [&str; 7] = [
    "configuration_state_status",
    "configuration_state_sha256",
    "configuration_acknowledged_application_status",
    "configuration_acknowledged_application_sha256",
    "configuration_acknowledged_application_request_id",
    "device_capabilities_status",
    "device_capabilities_sha256",
];
pub(crate) const LEGACY_RECORDING_PROVENANCE_BASE_KEYS: [&str; 5] = [
    "configuration_state_status",
    "configuration_state_sha256",
    "configuration_acknowledged_application_status",
    "device_capabilities_status",
    "device_capabilities_sha256",
];
pub(crate) const MAX_CHANNELS: usize = u16::MAX as usize;
pub(crate) const MAX_SCHEMAS: usize = u16::MAX as usize;
pub(crate) const MAX_ZSTD_WINDOW_BYTES: u64 = 1 << 27;
use native_stream_types::mcap_contract::{EVENT_CHANNEL, MESSAGE_ENCODING, TRIGGER_CHANNEL};
pub(crate) const EVENT_SCHEMA_NAME: &str = EVENT_CHANNEL.schema_name;
pub(crate) const TRIGGER_SCHEMA_NAME: &str = TRIGGER_CHANNEL.schema_name;
pub(crate) const EVENT_SCHEMA_DATA: &[u8] = EVENT_CHANNEL.schema;
pub(crate) const TRIGGER_SCHEMA_DATA: &[u8] = TRIGGER_CHANNEL.schema;
pub(crate) const INCOMPLETE_MARKER: &str = "INCOMPLETE.txt";
pub(crate) const EVENT_DTYPE: &str = "[('t', '<u8'), ('x', '<u2'), ('y', '<u2'), ('on', '|b1')]";
pub(crate) const TRIGGER_DTYPE: &str = "[('t', '<u8'), ('ids', '|u1'), ('rising', '|b1')]";
