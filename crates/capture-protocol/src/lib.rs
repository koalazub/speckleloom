mod bindings;
mod closed;
mod codec;
mod commands;
mod diagnostics;
mod envelope;
mod hot_pixel;
mod lvdt;
mod message;
mod packets;
mod piezo;
mod pixel_profile;
mod reports;

pub mod configuration;
pub mod recording_context;

#[cfg(feature = "raw-wire")]
pub mod wire {
    pub use crate::bindings::*;
    pub use crate::closed::{
        ApplyStatus, AttributeId, AttributeUnit, AttributeValueType, ChangeMode, ClockValue,
        ConnectionKind, ConstraintKnowledge, ConstraintProvenance, ContextValueState,
        DefaultProvenance, DerivedMcapPhase, DeviceModel, DisplayAdjustmentProvenance,
        DisplayAdjustmentReason, DisplayMode, DisplayPreset, FeatureId, FeatureSupport,
        HotPixelBaselineStatus, PiezoPhase, PixelMaskEncodingKind, PixelMaskSupport,
        RawEvidencePhase, ReadbackMode, RecordingOutcome, RecordingPhase,
        SensorConfigurationPolicy, Source, UnknownMetadataName, UnknownWireEnum, ValueOrigin,
        VisualizationPhase, VisualizationSamplingPolicy,
    };
    pub mod raw {
        pub use crate::bindings::*;
    }
}

#[cfg(not(feature = "raw-wire"))]
pub(crate) mod wire {
    pub use crate::bindings::*;
    pub use crate::closed::{
        ApplyStatus, AttributeId, AttributeUnit, AttributeValueType, ChangeMode, ClockValue,
        ConnectionKind, ConstraintKnowledge, ConstraintProvenance, ContextValueState,
        DefaultProvenance, DerivedMcapPhase, DeviceModel, DisplayAdjustmentProvenance,
        DisplayAdjustmentReason, DisplayMode, DisplayPreset, FeatureId, FeatureSupport,
        HotPixelBaselineStatus, PiezoPhase, PixelMaskEncodingKind, PixelMaskSupport,
        RawEvidencePhase, ReadbackMode, RecordingOutcome, RecordingPhase,
        SensorConfigurationPolicy, Source, UnknownMetadataName, UnknownWireEnum, ValueOrigin,
        VisualizationPhase, VisualizationSamplingPolicy,
    };
    pub(crate) mod raw {
        pub use crate::bindings::*;
    }
}

pub use closed::{UnknownMetadataName, UnknownWireEnum};

#[cfg(test)]
#[allow(dead_code)]
#[path = "../../../build_support/flatbuffers_codegen.rs"]
mod flatbuffers_codegen_contract;

pub use codec::{
    decode_message_ext, decode_size_prefixed, decode_size_prefixed_ext, read_message,
    read_message_ext,
};
pub use commands::{
    Command, CommandKind, CommandSpec, StartRecordingCommand, decode_command, encode_command,
};
pub use diagnostics::{
    AcquisitionDiagnostics, Availability, DerivedMcapDiagnostics, Diagnostics,
    DisplayAdjustmentDiagnostics, MAX_REPRESENTATIVE_WINDOW_BUCKETS, PiezoDiagnostics,
    PreviewDiagnostics, RawEvidenceDiagnostics, RecordingDiagnostics,
    RepresentativeEventWindowBucketDiagnostics, RepresentativeEventWindowDiagnostics,
    VisualizationDiagnostics, decode_diagnostics, decode_display_adjustment,
};
pub use envelope::{
    ENVELOPE_IDENTIFIER, ENVELOPE_PREFIX_BYTES, MAX_ENVELOPE_BYTES, MAX_ENVELOPE_PACKET_BYTES,
    MIN_ENVELOPE_BYTES, MIN_ENVELOPE_PACKET_BYTES, PROTOCOL_VERSION, ProtocolError,
    declared_packet_length, decode_envelope, decode_envelope_with_options, encode_packet,
    encode_packet_bounded, read_packet, validate_packet_size,
};
pub use hot_pixel::{
    HotPixelBaselineReport, HotPixelCandidateReport, decode_hot_pixel_baseline_report,
    encode_hot_pixel_baseline_command, encode_hot_pixel_baseline_report,
};
pub use lvdt::{
    MAX_LVDT_BATCH_SAMPLES, MAX_REPLAY_LVDT_BATCH_SAMPLES, ReplayLvdtBatch, ReplayLvdtStatus,
    decode_lvdt_batch, decode_replay_lvdt_batch, encode_lvdt_batch, encode_replay_lvdt_batch,
};
pub use message::{
    CommonMessage, DeviceIdentity, DeviceStatus, FrameData, Source, decode_device_descriptor,
    decode_device_identity, decode_device_list, decode_frame, source_from_wire,
    validate_frame_pixels,
};
pub use packets::{
    FramePacket, bounded_text, encode_device_list, encode_diagnostics, encode_frame_packet,
    encode_session_error, encode_session_finished, encode_session_ready,
};
pub use piezo::{MAX_PIEZO_BATCH_SAMPLES, decode_piezo_batch, encode_piezo_batch};
pub use pixel_profile::{HotPixelProfileState, PixelProfileError};
pub use reports::{
    AcquisitionReport, DerivedMcapReport, DeviceDescriptor, DiagnosticsReport,
    DisplayAdjustmentReport, PiezoReport, PreviewReport, RawEvidenceReport, RecordingReport,
    RepresentativeEventWindowBucketReport, RepresentativeEventWindowReport, VisualizationReport,
};
