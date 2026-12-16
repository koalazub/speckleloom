use native_stream_types::{NativeEvent, NativeTrigger};

pub(crate) mod analysis;
pub mod calibration;
mod cancellation;
mod checked_mmap;
pub mod child_progress;
mod cli;
mod export;
mod files;
pub mod importer;
mod kymograph;
mod mcap;
mod observation_scan;
mod process;
pub mod provenance;
pub mod raw_evt3;
pub mod replay_index;
mod retry;
mod rrd_output;
pub mod signals;
pub mod signals_view;
pub mod viewer_control;
mod visuals;
pub use capture_protocol_core::wire;

pub use cli::{run_cli, run_cli_with_cancellation};

pub(crate) use cancellation::Cancellation;
pub(crate) use files::{
    FileIdentity, file_identity, hex_digest, verify_input_unchanged,
    verify_recording_completion_markers,
};
pub(crate) use mcap::{
    DeviceGeometry, LEGACY_RECORDING_PROVENANCE_KEYS, ProvenanceAttachment,
    RECORDING_PROVENANCE_KEYS, RecordingStats, ScanContext, ScanResult, SensorRecord, TimeStats,
    provenance_attachment, report_progress, scan_mcap_visiting, scan_mcap_with_context,
    scan_mcap_with_progress, validate_recording_provenance,
};

#[cfg(test)]
mod completion_alias_tests;
