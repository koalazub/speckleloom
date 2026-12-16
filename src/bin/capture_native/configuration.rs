use std::{collections::BTreeMap, sync::Mutex};

use capture_protocol_core::{configuration, recording_context, wire};

use native_camera::{
    NativeCamera, NativeConfigurationCallStatus, NativeConfigurationError,
    NativeConfigurationSubmission, NativeConfigurationTicket,
};
use native_stream_types::NativeRecordingConfiguration;

use super::{
    hot_pixel::{HotPixelRecordingEvidence, hot_pixel_baseline_metadata},
    native_configuration,
    output::{
        OutputBus, configuration_state_packet, enum_metadata_name, publish_configuration_state,
        publish_error, sha256_hex,
    },
    state::StreamStats,
};

pub(super) struct PendingSensorConfiguration {
    pub(super) ticket: NativeConfigurationTicket,
    pub(super) requested: configuration::ConfigurationState,
    pub(super) previous: configuration::ConfigurationState,
}

pub(super) struct PendingDisplayConfiguration {
    pub(super) generation: u64,
    pub(super) requested: configuration::ConfigurationState,
    pub(super) previous: configuration::ConfigurationState,
}

#[derive(Default)]
#[allow(clippy::large_enum_variant)]
pub(super) enum SensorCall {
    #[default]
    Idle,
    Pending(PendingSensorConfiguration),
}

impl SensorCall {
    pub(super) fn is_pending(&self) -> bool {
        matches!(self, Self::Pending(_))
    }

    pub(super) fn pending(&self) -> Option<&PendingSensorConfiguration> {
        match self {
            Self::Idle => None,
            Self::Pending(pending) => Some(pending),
        }
    }

    pub(super) fn take_pending(&mut self) -> Option<PendingSensorConfiguration> {
        match std::mem::replace(self, Self::Idle) {
            Self::Idle => None,
            Self::Pending(pending) => Some(pending),
        }
    }
}

#[derive(Default)]
#[allow(clippy::large_enum_variant)]
pub(super) enum DisplayCall {
    #[default]
    Idle,
    Pending(PendingDisplayConfiguration),
}

impl DisplayCall {
    pub(super) fn is_pending(&self) -> bool {
        matches!(self, Self::Pending(_))
    }

    pub(super) fn take_pending(&mut self) -> Option<PendingDisplayConfiguration> {
        match std::mem::replace(self, Self::Idle) {
            Self::Idle => None,
            Self::Pending(pending) => Some(pending),
        }
    }
}

#[derive(Clone, Default)]
#[allow(clippy::large_enum_variant)]
pub(super) enum CameraConfigurationState {
    #[default]
    Unavailable,
    Available(configuration::ConfigurationState),
}

impl CameraConfigurationState {
    pub(super) fn state(&self) -> Option<&configuration::ConfigurationState> {
        match self {
            Self::Unavailable => None,
            Self::Available(state) => Some(state),
        }
    }

    pub(super) fn replace(&mut self, state: configuration::ConfigurationState) {
        *self = Self::Available(state);
    }

    fn apply_response(&mut self, response: &configuration::ConfigurationState) {
        let response_is_current_or_newer = match self {
            Self::Unavailable => true,
            Self::Available(state) => {
                state.session_generation == response.session_generation
                    && state.request_id <= response.request_id
            }
        };
        if response_is_current_or_newer {
            *self = Self::Available(response.clone());
        }
    }
}

#[derive(Default)]
pub(super) struct ConfigurationRuntime {
    pub(super) current: CameraConfigurationState,
    pub(super) pending_sensor: SensorCall,
    pub(super) pending_display: DisplayCall,
}

impl ConfigurationRuntime {
    pub(super) fn state(&self) -> Option<&configuration::ConfigurationState> {
        self.current.state()
    }

    pub(super) fn reconcile_display(
        &mut self,
        stats: &Mutex<StreamStats>,
        bus: &OutputBus,
    ) -> Result<(), String> {
        reconcile_display_call(&mut self.pending_display, &mut self.current, stats, bus)
    }

    pub(super) fn reconcile_submission(
        &mut self,
        camera: &mut NativeCamera,
        bus: &OutputBus,
    ) -> Result<(), String> {
        reconcile_configuration_submission(camera, &mut self.pending_sensor, &mut self.current, bus)
    }

    pub(super) fn publish_pending_failures(&mut self, bus: &OutputBus) {
        if let Some(pending) = self.pending_sensor.take_pending() {
            let state = native_configuration::failed_state(pending.requested, &pending.previous, "capture stopped before the configuration submission was reconciled; hardware completion is unknown".into());
            let _ = publish_configuration_state(bus, &state);
        }
        if let Some(pending) = self.pending_display.take_pending() {
            let mut state = native_configuration::failed_state(
                pending.requested,
                &pending.previous,
                "capture stopped before display settings were applied".into(),
            );
            state.visualization = pending.previous.visualization;
            let _ = publish_configuration_state(bus, &state);
        }
    }
}

pub(super) fn reconcile_configuration_submission_result(
    result: Result<Option<NativeConfigurationSubmission>, NativeConfigurationError>,
    camera_closed: bool,
    pending: &mut SensorCall,
    current: &mut CameraConfigurationState,
    bus: &OutputBus,
) -> Result<(), String> {
    match result {
        Ok(Some(submission)) => {
            let Some(pending_request) = pending.pending() else {
                publish_error(
                    bus,
                    "configuration_orphan_completion",
                    "native camera returned a configuration ticket with no request owner",
                );
                return Ok(());
            };
            let ticket_matches = pending_request.ticket == submission.ticket
                && pending_request.requested.session_generation
                    == submission.ticket.session_generation
                && pending_request.requested.request_id == submission.ticket.request_id
                && pending_request.previous.session_generation
                    == submission.ticket.session_generation;
            if !ticket_matches {
                publish_error(
                    bus,
                    "configuration_stale_completion",
                    "native camera returned a stale configuration ticket",
                );
                return Ok(());
            }
            let Some(pending_request) = pending.take_pending() else {
                publish_error(
                    bus,
                    "configuration_orphan_completion",
                    "native camera returned a configuration ticket with no request owner",
                );
                return Ok(());
            };
            let response = match submission.status {
                NativeConfigurationCallStatus::DriverCallReturned => {
                    native_configuration::driver_call_returned_state(
                        pending_request.requested,
                        &pending_request.previous,
                    )
                }
                NativeConfigurationCallStatus::NotificationLost => {
                    native_configuration::failed_state(
                        pending_request.requested,
                        &pending_request.previous,
                        "camera SDK did not report configuration completion before the deadline"
                            .into(),
                    )
                }
            };
            current.apply_response(&response);
            publish_configuration_state(bus, &response)
        }
        Ok(None) => Ok(()),
        Err(error) if camera_closed => {
            if let Some(pending_request) = pending.take_pending() {
                let response = native_configuration::failed_state(
                    pending_request.requested,
                    &pending_request.previous,
                    format!("camera acquisition closed before the SDK setter returned: {error}"),
                );
                current.apply_response(&response);
                publish_configuration_state(bus, &response)?;
            }
            Ok(())
        }
        Err(error) => {
            publish_error(bus, "configuration_submission", &error.to_string());
            Ok(())
        }
    }
}

pub(super) fn reconcile_configuration_submission(
    camera: &mut NativeCamera,
    pending: &mut SensorCall,
    current: &mut CameraConfigurationState,
    bus: &OutputBus,
) -> Result<(), String> {
    let result = camera.try_next_configuration_submission();
    if matches!(result, Ok(None))
        && let Some(expired) = camera.expire_configuration_call(std::time::Instant::now())
    {
        reconcile_configuration_submission_result(Ok(Some(expired)), false, pending, current, bus)?;
    }
    let camera_closed = camera.is_closed();
    reconcile_configuration_submission_result(result, camera_closed, pending, current, bus)
}

pub(super) fn reconcile_display_call(
    pending: &mut DisplayCall,
    current: &mut CameraConfigurationState,
    stats: &Mutex<StreamStats>,
    bus: &OutputBus,
) -> Result<(), String> {
    let DisplayCall::Pending(request) = pending else {
        return Ok(());
    };
    let status = stats
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let error = status.preview.error.clone();
    let applied = status.preview.applied_generation >= request.generation
        && status.preview.applied_settings.as_ref() == Some(&request.requested.visualization);
    drop(status);
    if error.is_none() && !applied {
        return Ok(());
    }
    let Some(request) = pending.take_pending() else {
        return Ok(());
    };
    let response = match error {
        Some(error) => {
            let mut failed =
                native_configuration::failed_state(request.requested, &request.previous, error);
            failed.visualization = request.previous.visualization;
            failed
        }
        None => native_configuration::unchanged_sensor_state(request.requested, &request.previous),
    };
    publish_configuration_state(bus, &response)?;
    current.replace(response);
    Ok(())
}

#[cfg(test)]
pub(super) fn reconcile_display_configuration(
    pending: &mut Option<PendingDisplayConfiguration>,
    current: &mut Option<configuration::ConfigurationState>,
    stats: &Mutex<StreamStats>,
    bus: &OutputBus,
) -> Result<(), String> {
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
    *current = match state {
        CameraConfigurationState::Available(state) => Some(state),
        CameraConfigurationState::Unavailable => None,
    };
    result
}

pub(super) fn recording_configuration_snapshot(
    state: Option<&configuration::ConfigurationState>,
    capabilities_packet: Option<&[u8]>,
    hot_pixel: HotPixelRecordingEvidence<'_>,
) -> Result<NativeRecordingConfiguration, String> {
    let state_packet = state.map(configuration_state_packet).transpose()?;
    if state_packet
        .as_deref()
        .is_some_and(|packet| capture_protocol_core::validate_packet_size(packet).is_err())
        || capabilities_packet
            .is_some_and(|packet| capture_protocol_core::validate_packet_size(packet).is_err())
    {
        return Err("recording configuration packet exceeds the 4 MiB envelope limit".into());
    }
    let acknowledged_shadow = state.is_some_and(|state| {
        state.current.is_some()
            && state.current_origin == wire::ValueOrigin::ApplicationShadow
            && state.acknowledged_request_id > 0
    });
    let mut metadata = BTreeMap::from([
        (
            "configuration_state_status".to_owned(),
            if state_packet.is_some() {
                "available"
            } else {
                "unavailable"
            }
            .to_owned(),
        ),
        (
            "configuration_state_sha256".to_owned(),
            state_packet
                .as_deref()
                .map(sha256_hex)
                .unwrap_or_else(|| "unavailable".to_owned()),
        ),
        (
            "configuration_state_missing_reason".to_owned(),
            if state_packet.is_some() {
                "not_applicable"
            } else {
                "not_available_at_recording_start"
            }
            .to_owned(),
        ),
        (
            "configuration_acknowledged_application_status".to_owned(),
            if acknowledged_shadow {
                "available"
            } else {
                "unavailable"
            }
            .to_owned(),
        ),
        (
            "device_capabilities_status".to_owned(),
            if capabilities_packet.is_some() {
                "available"
            } else {
                "unavailable"
            }
            .to_owned(),
        ),
        (
            "device_capabilities_sha256".to_owned(),
            capabilities_packet
                .map(sha256_hex)
                .unwrap_or_else(|| "unavailable".to_owned()),
        ),
        (
            "device_capabilities_missing_reason".to_owned(),
            if capabilities_packet.is_some() {
                "not_applicable"
            } else {
                "not_available_at_recording_start"
            }
            .to_owned(),
        ),
    ]);
    metadata.extend(hot_pixel_baseline_metadata(hot_pixel));
    if let Some(state) = state {
        metadata.extend([
            (
                "configuration_session_generation".to_owned(),
                state.session_generation.to_string(),
            ),
            (
                "configuration_request_id".to_owned(),
                state.request_id.to_string(),
            ),
            (
                "configuration_apply_status".to_owned(),
                enum_metadata_name(state.apply_status),
            ),
            (
                "configuration_acknowledged_request_id".to_owned(),
                state.acknowledged_request_id.to_string(),
            ),
            (
                "configuration_readback_mode".to_owned(),
                enum_metadata_name(state.readback_mode),
            ),
            (
                "configuration_current_origin".to_owned(),
                enum_metadata_name(state.current_origin),
            ),
            (
                "configuration_applied_origin".to_owned(),
                enum_metadata_name(state.applied_origin),
            ),
            (
                "configuration_recording_phase".to_owned(),
                enum_metadata_name(state.recording.phase),
            ),
            (
                "configuration_sensor_policy".to_owned(),
                enum_metadata_name(state.recording.sensor_configuration_policy),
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
) -> Result<NativeRecordingConfiguration, String> {
    context.validate()?;
    if recording_requires_reopen {
        return Err(
            "Recording is blocked after an unverified live sensor update. Use Reconnect camera to re-establish the requested settings before recording."
                .into(),
        );
    }
    if let Some(request) = pending.pending() {
        return Err(format!(
            "camera configuration request {} has not returned",
            request.ticket.request_id
        ));
    }
    if let Some(state) = state
        && (state.apply_status == wire::ApplyStatus::DriverCallReturned
            || state.applied.as_ref() != Some(&state.requested))
    {
        return Err(
            "recording requires a completed configured camera reopen after a live SDK submission"
                .into(),
        );
    }
    let mut start_state = state.cloned();
    if let Some(start_state) = start_state.as_mut() {
        start_state.recording.phase = wire::RecordingPhase::Starting;
        start_state.recording.output_path = Some(
            path.to_str()
                .ok_or_else(|| "recording destination path is not valid UTF-8".to_owned())?
                .to_owned(),
        );
    }
    let mut snapshot =
        recording_configuration_snapshot(start_state.as_ref(), capabilities_packet, hot_pixel)?;
    snapshot.set_recording_context(context)?;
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
