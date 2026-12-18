use std::{
    error::Error,
    fmt,
    sync::Mutex,
};

use crate::diagnostic_category::DiagnosticCategory;
use capture_protocol_core::{configuration, recording_context, wire};

use native_camera::{NativeCamera, NativeConfigurationError};
use native_stream_types::NativeRecordingConfiguration;
use native_stream_types::recording_provenance::{
    ConfigurationStateMetadataKey, RecordingProvenanceMetadata,
};

use super::{
    hot_pixel::{HotPixelRecordingEvidence, hot_pixel_baseline_metadata},
    mutex_poison::{MutexPoison, MutexScope},
    native_configuration,
    output::{
        OutputBus, OutputError, configuration_state_packet, publish_configuration_state,
        publish_configuration_state_or_report, publish_error, sha256_hex,
    },
    state::{StreamStats, lock_stream_stats_observable, publish_lock_poison},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ConfigurationReconcileError {
    StatsPoison { source: MutexPoison },
    Output { source: OutputError },
}

impl fmt::Display for ConfigurationReconcileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StatsPoison { source } => write!(
                formatter,
                "could not read camera configuration reconciliation state: {source}"
            ),
            Self::Output { source } => write!(
                formatter,
                "could not publish camera configuration state: {source}"
            ),
        }
    }
}

impl Error for ConfigurationReconcileError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::StatsPoison { source } => Some(source),
            Self::Output { source } => Some(source),
        }
    }
}

impl From<OutputError> for ConfigurationReconcileError {
    fn from(source: OutputError) -> Self {
        Self::Output { source }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RecordingConfigurationPacket {
    ConfigurationState,
    DeviceCapabilities,
}

impl RecordingConfigurationPacket {
    const fn label(self) -> &'static str {
        match self {
            Self::ConfigurationState => "configuration state",
            Self::DeviceCapabilities => "device capabilities",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RecordingContextStage {
    Validate,
    Embed,
}

impl RecordingContextStage {
    const fn label(self) -> &'static str {
        match self {
            Self::Validate => "validate",
            Self::Embed => "embed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RecordingConfigurationError {
    Encode {
        source: OutputError,
    },
    InvalidPacket {
        packet: RecordingConfigurationPacket,
        source: capture_protocol_core::ProtocolError,
    },
    Context {
        stage: RecordingContextStage,
        source: recording_context::RecordingContextError,
    },
    ReopenRequired,
    PendingSubmission {
        request_id: u64,
    },
    UnappliedConfiguration,
    InvalidDestinationPath,
}

impl fmt::Display for RecordingConfigurationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Encode { source } => write!(
                formatter,
                "could not encode recording configuration snapshot: {source}"
            ),
            Self::InvalidPacket { packet, source } => write!(
                formatter,
                "recording {} packet exceeds the envelope contract: {source}",
                packet.label()
            ),
            Self::Context { stage, source } => write!(
                formatter,
                "could not {} recording context: {source}",
                stage.label()
            ),
            Self::ReopenRequired => formatter.write_str(
                "Recording is blocked after an unverified live sensor update. Use Reconnect camera to re-establish the requested settings before recording.",
            ),
            Self::PendingSubmission { request_id } => write!(
                formatter,
                "camera configuration request {request_id} has not returned"
            ),
            Self::UnappliedConfiguration => formatter.write_str(
                "recording requires a completed configured camera reopen after a live SDK submission",
            ),
            Self::InvalidDestinationPath => {
                formatter.write_str("recording destination path is not valid UTF-8")
            }
        }
    }
}

impl Error for RecordingConfigurationError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Encode { source } => Some(source),
            Self::InvalidPacket { source, .. } => Some(source),
            Self::Context { source, .. } => Some(source),
            Self::ReopenRequired
            | Self::PendingSubmission { .. }
            | Self::UnappliedConfiguration
            | Self::InvalidDestinationPath => None,
        }
    }
}

impl From<OutputError> for RecordingConfigurationError {
    fn from(source: OutputError) -> Self {
        Self::Encode { source }
    }
}

pub(super) use native_acquisition::{
    CameraConfigurationDecision, CameraConfigurationRuntime as ConfigurationRuntime,
    CameraConfigurationState, SensorCall,
};
#[cfg(test)]
pub(super) use native_acquisition::{
    DisplayCall, PendingDisplayConfiguration, PendingSensorConfiguration,
};

pub(super) fn reconcile_display_configuration_runtime(
    runtime: &mut ConfigurationRuntime,
    stats: &Mutex<StreamStats>,
    bus: &OutputBus,
) -> Result<(), ConfigurationReconcileError> {
    if !runtime.pending_display.is_pending() {
        return Ok(());
    }
    let ((applied_generation, applied_settings, error), poison) = {
        let (status, poison) = lock_stream_stats_observable(stats, MutexScope::ConfigurationStats);
        (
            (
                status.preview.applied_generation,
                status.preview.applied_settings.clone(),
                status.preview.error.clone(),
            ),
            poison,
        )
    };
    if let Some(poison) = poison {
        publish_lock_poison(bus, &poison);
        return Err(ConfigurationReconcileError::StatsPoison { source: poison });
    }
    if let Some(response) = runtime.reconcile_display_response(
        applied_generation,
        applied_settings.as_ref(),
        error.as_deref(),
    ) {
        publish_configuration_state(bus, &response)?;
    }
    Ok(())
}

pub(super) fn reconcile_configuration_submission(
    camera: &mut NativeCamera,
    runtime: &mut ConfigurationRuntime,
    bus: &OutputBus,
) -> Result<(), ConfigurationReconcileError> {
    let mut result = camera.try_next_configuration_submission();
    if matches!(result, Ok(None))
        && let Some(expired) = camera.expire_configuration_call(std::time::Instant::now())
    {
        result = Ok(Some(expired));
    }
    let camera_closed = camera.is_closed();
    reconcile_runtime_submission_result(result, camera_closed, runtime, bus)
}

fn reconcile_runtime_submission_result(
    result: Result<
        Option<native_acquisition::CameraConfigurationSubmission>,
        NativeConfigurationError,
    >,
    camera_closed: bool,
    runtime: &mut ConfigurationRuntime,
    bus: &OutputBus,
) -> Result<(), ConfigurationReconcileError> {
    match result {
        Ok(Some(submission)) => match runtime.reconcile_submission(Ok(Some(submission))) {
            Ok(Some(CameraConfigurationDecision::Rejected { category, message })) => {
                publish_error(
                    bus,
                    DiagnosticCategory::from_wire(category.as_str()),
                    &message,
                );
                Ok(())
            }
            Ok(Some(_)) => {
                if let Some(response) = runtime.take_reconciled_response() {
                    publish_configuration_state(bus, &response)?;
                }
                Ok(())
            }
            Ok(None) => Ok(()),
            Err(error) => {
                publish_error(
                    bus,
                    DiagnosticCategory::ConfigurationSubmission,
                    &error.to_string(),
                );
                Ok(())
            }
        },
        Ok(None) => Ok(()),
        Err(error) if camera_closed => {
            let message =
                format!("camera acquisition closed before the SDK setter returned: {error}");
            if let Some(response) = runtime.fail_pending_submission(&message) {
                publish_configuration_state(bus, &response)?;
            }
            Ok(())
        }
        Err(error) => {
            publish_error(
                bus,
                DiagnosticCategory::ConfigurationSubmission,
                &error.to_string(),
            );
            Ok(())
        }
    }
}

pub(super) fn publish_pending_failures(runtime: &mut ConfigurationRuntime, bus: &OutputBus) {
    if let Some(pending) = runtime.pending_sensor.take_pending() {
        let state = native_configuration::failed_state(pending.requested, &pending.previous, "capture stopped before the configuration submission was reconciled; hardware completion is unknown".into());
        publish_configuration_state_or_report(bus, &state);
    }
    if let Some(pending) = runtime.pending_display.take_pending() {
        let mut state = native_configuration::failed_state(
            pending.requested,
            &pending.previous,
            "capture stopped before display settings were applied".into(),
        );
        state.visualization = pending.previous.visualization;
        publish_configuration_state_or_report(bus, &state);
    }
}

#[cfg(test)]
pub(super) fn reconcile_configuration_submission_result(
    result: Result<
        Option<native_acquisition::CameraConfigurationSubmission>,
        NativeConfigurationError,
    >,
    camera_closed: bool,
    pending: &mut SensorCall,
    current: &mut CameraConfigurationState,
    bus: &OutputBus,
) -> Result<(), ConfigurationReconcileError> {
    let mut runtime = ConfigurationRuntime::new();
    runtime.current = std::mem::take(current);
    runtime.pending_sensor = std::mem::take(pending);
    let result = reconcile_runtime_submission_result(result, camera_closed, &mut runtime, bus);
    *current = runtime.current;
    *pending = runtime.pending_sensor;
    result
}

#[cfg(test)]
pub(super) fn reconcile_display_call(
    pending: &mut DisplayCall,
    current: &mut CameraConfigurationState,
    stats: &Mutex<StreamStats>,
    bus: &OutputBus,
) -> Result<(), ConfigurationReconcileError> {
    let mut runtime = ConfigurationRuntime::new();
    runtime.current = std::mem::take(current);
    runtime.pending_display = std::mem::take(pending);
    let result = reconcile_display_configuration_runtime(&mut runtime, stats, bus);
    *current = runtime.current;
    *pending = runtime.pending_display;
    result
}

#[cfg(test)]
pub(super) fn reconcile_display_configuration(
    pending: &mut Option<PendingDisplayConfiguration>,
    current: &mut Option<configuration::ConfigurationState>,
    stats: &Mutex<StreamStats>,
    bus: &OutputBus,
) -> Result<(), ConfigurationReconcileError> {
    let mut display = match pending.take() {
        Some(pending) => DisplayCall::Pending(pending),
        None => DisplayCall::Idle,
    };
    let mut state = match current.take() {
        Some(state) => CameraConfigurationState::Available(state),
        None => CameraConfigurationState::Unavailable,
    };
    let result = reconcile_display_call(&mut display, &mut state, stats, bus);
    *pending = display.take_pending();
    *current = state.state().cloned();
    result
}

pub(super) fn recording_configuration_snapshot(
    state: Option<&configuration::ConfigurationState>,
    capabilities_packet: Option<&[u8]>,
    hot_pixel: HotPixelRecordingEvidence<'_>,
) -> Result<NativeRecordingConfiguration, RecordingConfigurationError> {
    let state_packet = state.map(configuration_state_packet).transpose()?;
    if let Some(packet) = state_packet.as_deref() {
        capture_protocol_core::validate_packet_size(packet).map_err(|source| {
            RecordingConfigurationError::InvalidPacket {
                packet: RecordingConfigurationPacket::ConfigurationState,
                source,
            }
        })?;
    }
    if let Some(packet) = capabilities_packet {
        capture_protocol_core::validate_packet_size(packet).map_err(|source| {
            RecordingConfigurationError::InvalidPacket {
                packet: RecordingConfigurationPacket::DeviceCapabilities,
                source,
            }
        })?;
    }
    let acknowledged_shadow = state.is_some_and(|state| {
        state.current.is_some()
            && state.current_origin == wire::ValueOrigin::ApplicationShadow
            && state.acknowledged_request_id > 0
    });
    let mut metadata = RecordingProvenanceMetadata::from_snapshot_hashes(
        state_packet.as_deref().map(sha256_hex),
        capabilities_packet.map(sha256_hex),
        acknowledged_shadow,
    )
    .to_metadata();
    metadata.extend(hot_pixel_baseline_metadata(hot_pixel));
    if let Some(state) = state {
        metadata.extend([
            (
                ConfigurationStateMetadataKey::SessionGeneration
                    .key()
                    .to_owned(),
                state.session_generation.to_string(),
            ),
            (
                ConfigurationStateMetadataKey::RequestId.key().to_owned(),
                state.request_id.to_string(),
            ),
            (
                ConfigurationStateMetadataKey::ApplyStatus.key().to_owned(),
                state.apply_status.metadata_name().to_owned(),
            ),
            (
                ConfigurationStateMetadataKey::AcknowledgedRequestId
                    .key()
                    .to_owned(),
                state.acknowledged_request_id.to_string(),
            ),
            (
                ConfigurationStateMetadataKey::ReadbackMode.key().to_owned(),
                state.readback_mode.metadata_name().to_owned(),
            ),
            (
                ConfigurationStateMetadataKey::CurrentOrigin
                    .key()
                    .to_owned(),
                state.current_origin.metadata_name().to_owned(),
            ),
            (
                ConfigurationStateMetadataKey::AppliedOrigin
                    .key()
                    .to_owned(),
                state.applied_origin.metadata_name().to_owned(),
            ),
            (
                ConfigurationStateMetadataKey::RecordingPhase
                    .key()
                    .to_owned(),
                state.recording.phase.metadata_name().to_owned(),
            ),
            (
                ConfigurationStateMetadataKey::SensorConfigurationPolicy
                    .key()
                    .to_owned(),
                state
                    .recording
                    .sensor_configuration_policy
                    .metadata_name()
                    .to_owned(),
            ),
        ]);
    }
    let mut attachments = Vec::with_capacity(2);
    if let Some(packet) = state_packet {
        attachments.push((
            "configuration-state.pcapmsg".to_owned(),
            "application/x-flatbuffers".to_owned(),
            packet,
        ));
    }
    if let Some(packet) = capabilities_packet {
        attachments.push((
            "device-capabilities.pcapmsg".to_owned(),
            "application/x-flatbuffers".to_owned(),
            packet.to_vec(),
        ));
    }
    Ok(NativeRecordingConfiguration {
        attachments,
        metadata: metadata.into_iter().collect(),
    })
}

pub(super) fn recording_start_configuration(
    path: &std::path::Path,
    pending: &SensorCall,
    state: Option<&configuration::ConfigurationState>,
    capabilities_packet: Option<&[u8]>,
    recording_requires_reopen: bool,
    context: &recording_context::RecordingContext,
    hot_pixel: HotPixelRecordingEvidence<'_>,
) -> Result<NativeRecordingConfiguration, RecordingConfigurationError> {
    context.validate().map_err(|source| {
        RecordingConfigurationError::Context {
            stage: RecordingContextStage::Validate,
            source,
        }
    })?;
    if recording_requires_reopen {
        return Err(RecordingConfigurationError::ReopenRequired);
    }
    if let Some(request) = pending.pending() {
        return Err(RecordingConfigurationError::PendingSubmission {
            request_id: request.ticket.request_id,
        });
    }
    if let Some(state) = state
        && (state.apply_status == wire::ApplyStatus::DriverCallReturned
            || state.applied.as_ref() != Some(&state.requested))
    {
        return Err(RecordingConfigurationError::UnappliedConfiguration);
    }
    let mut start_state = state.cloned();
    if let Some(start_state) = start_state.as_mut() {
        start_state.recording.phase = wire::RecordingPhase::Starting;
        start_state.recording.output_path = Some(
            path.to_str()
                .ok_or(RecordingConfigurationError::InvalidDestinationPath)?
                .to_owned(),
        );
    }
    let mut snapshot =
        recording_configuration_snapshot(start_state.as_ref(), capabilities_packet, hot_pixel)?;
    snapshot
        .set_recording_context(context)
        .map_err(|source| RecordingConfigurationError::Context {
            stage: RecordingContextStage::Embed,
            source,
        })?;
    Ok(snapshot)
}

pub(super) fn recording_freezes_sensor_configuration(
    recording_requested: bool,
    phase: wire::RecordingPhase,
) -> bool {
    recording_requested
        || matches!(
            phase,
            wire::RecordingPhase::Starting
                | wire::RecordingPhase::Recording
                | wire::RecordingPhase::Flushing
                | wire::RecordingPhase::Failed
        )
}

pub(super) fn camera_reopen_block_reason(
    pending_sensor_configuration: bool,
    recording_requested: bool,
    pending_recording_control: bool,
    recording_phase: wire::RecordingPhase,
) -> Option<&'static str> {
    if pending_sensor_configuration {
        Some("a camera configuration operation is still pending")
    } else if pending_recording_control
        || recording_freezes_sensor_configuration(recording_requested, recording_phase)
    {
        Some("camera reopen is locked while recording is starting, active, flushing or failed")
    } else {
        None
    }
}
