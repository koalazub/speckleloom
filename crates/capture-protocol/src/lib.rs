pub mod wire {
    #![allow(
        clippy::derivable_impls,
        clippy::extra_unused_lifetimes,
        clippy::missing_safety_doc,
        clippy::struct_excessive_bools,
        clippy::wrong_self_convention,
        elided_lifetimes_in_paths
    )]
    include!(concat!(env!("OUT_DIR"), "/capture_generated.rs"));
    pub use capture::wire::*;
}

pub mod configuration;
pub mod recording_context;

mod commands;
mod diagnostics;
mod envelope;
mod hot_pixel;
mod message;
mod packets;
mod pixel_profile;

pub use commands::{Command, CommandKind, decode_command};
pub use diagnostics::{
    AcquisitionDiagnostics, DerivedMcapDiagnostics, Diagnostics, DisplayAdjustmentDiagnostics,
    PiezoDiagnostics, PreviewDiagnostics, RawEvidenceDiagnostics, RecordingDiagnostics,
    VisualizationDiagnostics, decode_diagnostics, decode_display_adjustment,
};
pub use envelope::{
    ENVELOPE_IDENTIFIER, MAX_ENVELOPE_BYTES, MAX_ENVELOPE_PACKET_BYTES, PROTOCOL_VERSION,
    ProtocolError, decode_envelope, decode_message_ext, decode_size_prefixed,
    decode_size_prefixed_ext, encode_packet, encode_packet_bounded, read_message, read_message_ext,
    read_packet, validate_packet_size,
};
pub use hot_pixel::{
    HotPixelBaselineReport, HotPixelCandidateReport, decode_hot_pixel_baseline_report,
    encode_hot_pixel_baseline_command, encode_hot_pixel_baseline_report,
};
pub use message::{
    CommonMessage, DeviceIdentity, DeviceStatus, FrameData, MAX_PIEZO_BATCH_SAMPLES, Source,
    decode_device_descriptor, decode_device_identity, decode_device_list, decode_frame,
    decode_piezo_batch, source_from_wire, validate_frame_geometry, validate_frame_pixels,
};
pub use packets::{
    AcquisitionReport, DerivedMcapReport, DeviceDescriptor, DiagnosticsReport,
    DisplayAdjustmentReport, FramePacket, PiezoReport, PreviewReport, RawEvidenceReport,
    RecordingReport, VisualizationReport, bounded_text, encode_command, encode_device_list,
    encode_diagnostics, encode_frame_packet, encode_piezo_batch, encode_session_error,
    encode_session_finished, encode_session_ready,
};
pub use pixel_profile::HotPixelProfileState;
