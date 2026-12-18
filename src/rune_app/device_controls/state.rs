use std::{collections::VecDeque, path::Path};

use capture_protocol_core::{
    configuration::{self, BiasField, ConfigurationState, DeviceSensorConfiguration},
    wire,
};
use rune::TextEdit;

use super::{
    configuration::{
        DisplayControlsController, PreparedConfigurationAction, SensorConfigurationController,
        apply_rate_maximum, apply_rate_period, parse_bias_value, parse_raw_threshold_code,
    },
    error::DeviceControlsError,
    hot_pixel::{
        CalibratedRecordingFlow, CalibratedRecordingPlan, CalibratedRecordingStage,
        HotPixelApplyBlocker, HotPixelMaskApplication, HotPixelMaskSelection, HotPixelStartBlocker,
        HotPixelWorkflow, hot_pixel_apply_blocker, hot_pixel_capability_profile,
        hot_pixel_profile_for_observation, hot_pixel_start_blocker,
    },
    observation::{
        ConfigurationRequest, DeviceObservation, EditMode, EditTarget, MaskKind, RunPhase,
        WriteAccess, bias_bounds, descriptor_live_writable, join_mask_words, mask_words,
        native_reopen_descriptor, native_reopen_profile_available, raw_threshold_descriptor,
        transport_value, writes_allowed,
    },
    presets::{self as preset_io, PresetDriver, SensorPreset},
};

#[derive(Clone, Debug, PartialEq)]
pub enum ConfigurationSubmissionKind {
    LiveSensor,
    HotPixelMask(HotPixelMaskApplication),
    ReopenCamera,
    Display,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ConfigurationSubmission {
    pub expected: ConfigurationRequest,
    pub state: Box<ConfigurationState>,
    pub kind: ConfigurationSubmissionKind,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DeviceControlsCommand {
    SubmitConfiguration(ConfigurationSubmission),
    StartHotPixelBaseline { generation: u64 },
    StopHotPixelBaseline { generation: u64 },
    StartCalibratedRecording { plan: CalibratedRecordingPlan },
    CancelCalibratedRecording,
    CopyText { label: String, text: String },
}

#[derive(Clone, Debug)]
pub struct DraftEditor {
    pub target: Option<EditTarget>,
    pub mode: EditMode,
    pub text: TextEdit,
}

impl Default for DraftEditor {
    fn default() -> Self {
        Self {
            target: None,
            mode: EditMode::Standard,
            text: TextEdit::default(),
        }
    }
}

impl DraftEditor {
    pub fn is_open(&self) -> bool {
        self.target.is_some()
    }

    pub fn editing(&self, target: EditTarget) -> bool {
        self.target == Some(target)
    }

    pub fn is_expert_raw_threshold(&self) -> bool {
        self.is_open() && self.mode == EditMode::ExpertRawThreshold
    }

    pub fn buffer(&self) -> Option<&str> {
        self.target.map(|_| self.text.text.as_str())
    }

    fn begin(&mut self, target: EditTarget, buffer: String, mode: EditMode) {
        self.target = Some(target);
        self.mode = mode;
        self.text = TextEdit::new(buffer);
    }

    fn close(&mut self) {
        self.target = None;
        self.mode = EditMode::Standard;
        self.text = TextEdit::default();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlAvailability {
    Ready,
    Blocked(String),
}

impl ControlAvailability {
    pub fn ready() -> Self {
        Self::Ready
    }

    pub fn blocked(reason: impl Into<String>) -> Self {
        Self::Blocked(reason.into())
    }

    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready)
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Ready => None,
            Self::Blocked(reason) => Some(reason),
        }
    }
}

#[derive(Default)]
pub struct DeviceControlsState {
    pub open: bool,
    pub observation: DeviceObservation,
    pub configuration: SensorConfigurationController,
    pub display: DisplayControlsController,
    pub hot_pixel: HotPixelWorkflow,
    pub calibrated_recording: CalibratedRecordingFlow,
    pub editor: DraftEditor,
    pub preset_path: TextEdit,
    pub calibration_destination: TextEdit,
    pub preset_status: String,
    pub message: String,
    pub last_copied: Option<String>,
    pub copy_label: Option<String>,
    pub expert_raw_thresholds: bool,
    pub show_advanced_biases: bool,
    pub show_diagnostics_details: bool,
    pub pending_commands: VecDeque<DeviceControlsCommand>,
}

impl DeviceControlsState {
    pub fn observe(&mut self, observation: DeviceObservation) {
        let incoming_generation = observation
            .configuration_state
            .as_ref()
            .map(|state| state.session_generation);
        let current_generation = self
            .observation
            .configuration_state
            .as_ref()
            .map(|state| state.session_generation)
            .or_else(|| self.configuration.generation())
            .or_else(|| self.display.generation());
        if let (Some(incoming), Some(current)) = (incoming_generation, current_generation)
            && incoming > 0
            && incoming < current
        {
            return;
        }
        if let (Some(previous), Some(incoming)) = (
            self.observation
                .configuration_state
                .as_ref()
                .map(|state| state.session_generation),
            incoming_generation,
        ) && previous != incoming
        {
            if self.editor.is_open() {
                self.editor.close();
                self.message =
                    "The camera session changed. The uncommitted editor value was discarded."
                        .into();
            }
        }
        self.observation = observation;
        let observation = self.observation.clone();
        self.configuration.sync(&observation);
        self.display.sync(&observation);
        self.hot_pixel.synchronize(&observation);
    }

    pub fn sync_from_observation(&mut self, observation: DeviceObservation) {
        self.observe(observation);
    }

    pub fn take_pending_commands(&mut self) -> Vec<DeviceControlsCommand> {
        self.pending_commands.drain(..).collect()
    }

    pub fn queued_commands(&self) -> &VecDeque<DeviceControlsCommand> {
        &self.pending_commands
    }

    pub fn write_access(&self) -> WriteAccess {
        self.observation.write_access()
    }

    pub fn hot_pixel_start_blocker(&self) -> Option<HotPixelStartBlocker> {
        hot_pixel_start_blocker(&self.observation, self.calibrated_recording.is_active())
    }

    pub fn hot_pixel_apply_blocker(&self) -> Option<HotPixelApplyBlocker> {
        hot_pixel_apply_blocker(
            &self.observation,
            &self.configuration,
            &self.hot_pixel,
            self.calibrated_recording.is_active(),
        )
    }

    pub fn status_copy(&self) -> String {
        if let Some(error) = self.configuration.error() {
            return error.to_owned();
        }
        if let Some(error) = self.observation.configuration_error.as_ref() {
            return error.clone();
        }
        if self
            .configuration
            .pending_for_ui(&self.observation)
            .is_some()
        {
            return "Waiting for the camera to confirm the last change.".into();
        }
        if self.configuration.submitted_request().is_some() {
            return "The last change was submitted. Device values are not verified.".into();
        }
        self.message.clone()
    }

    pub fn footer_state(&self) -> &'static str {
        if self
            .configuration
            .pending_for_ui(&self.observation)
            .is_some()
        {
            "Waiting for camera confirmation."
        } else if self.configuration.submitted_request().is_some() {
            "Submitted. Unverified."
        } else if self.configuration.failed_request().is_some() {
            "Request failed. Draft retained."
        } else if self.configuration.dirty() {
            "Draft changes. Not applied."
        } else if self.observation.configuration_state.is_some() {
            "Acknowledged. Readback unverified."
        } else {
            "No camera configuration."
        }
    }

    pub fn sensor_action_availability(&self) -> (ControlAvailability, ControlAvailability) {
        let observation = &self.observation;
        let lock_reason = observation.sensor_write_lock_reason();
        let pending = self.configuration.pending_for_ui(observation).is_some();
        let awaiting_result = self.configuration.submitted_request().is_some()
            && !self.configuration.may_submit_after_result(observation);
        let apply = if self.configuration.may_apply_live(observation) {
            ControlAvailability::ready()
        } else {
            let reason = if let Some(reason) = lock_reason {
                reason.to_string()
            } else if observation.pending_camera_reopen {
                "The camera is reconnecting. Wait for the new session.".into()
            } else if pending {
                "Waiting for the camera to confirm the last change.".into()
            } else if awaiting_result {
                "A matching driver-call return is required before another submission.".into()
            } else if !self.configuration.dirty() {
                "No draft changes to apply.".into()
            } else if self.configuration.configuration().is_none()
                || observation.configuration_state.is_none()
            {
                "Camera configuration is unavailable.".into()
            } else if self.configuration.generation()
                != observation
                    .configuration_state
                    .as_ref()
                    .map(|state| state.session_generation)
            {
                "Wait for the current camera session.".into()
            } else if self
                .configuration
                .requested_live_configuration(observation)
                .zip(observation.configuration_state.as_ref())
                .is_some_and(|(requested, state)| requested == state.requested)
            {
                "Only open-time settings changed. Use Reconnect Camera.".into()
            } else {
                "Live apply is unavailable for this draft.".into()
            };
            ControlAvailability::blocked(reason)
        };
        let revert_enabled = writes_allowed(observation)
            && self.configuration.dirty()
            && self.configuration.applied().is_some()
            && !pending;
        let revert = if revert_enabled {
            ControlAvailability::ready()
        } else {
            let reason = if let Some(reason) = lock_reason {
                reason.to_string()
            } else if pending {
                "Waiting for the camera to confirm the last change.".into()
            } else if observation.pending_camera_reopen {
                "The camera is reconnecting. Wait for the new session.".into()
            } else if self.configuration.applied().is_none() {
                "No confirmed settings to restore.".into()
            } else if !self.configuration.dirty() {
                "The draft already matches the last confirmed settings.".into()
            } else {
                "Revert is unavailable for this draft.".into()
            };
            ControlAvailability::blocked(reason)
        };
        (apply, revert)
    }

    pub fn reconnect_availability(&self) -> ControlAvailability {
        let observation = &self.observation;
        if self.configuration.may_apply_reopen(observation) {
            return ControlAvailability::ready();
        }
        let pending = self.configuration.pending_for_ui(observation).is_some();
        let reason = if let Some(reason) = observation.sensor_write_lock_reason() {
            reason.to_string()
        } else if observation.pending_camera_reopen {
            "The camera is already reconnecting.".into()
        } else if pending {
            "Waiting for the camera to confirm the last change.".into()
        } else if self.configuration.submitted_request().is_some()
            && !self.configuration.may_submit_after_result(observation)
        {
            "A matching driver-call return is required before another request.".into()
        } else if !observation
            .device_capabilities
            .as_ref()
            .is_some_and(native_reopen_profile_available)
        {
            format!(
                "Reconnect requires the native EVK4 driver {} descriptor set.",
                configuration::NATIVE_DRIVER_PROFILE.version
            )
        } else if self.configuration.generation()
            != observation
                .configuration_state
                .as_ref()
                .map(|state| state.session_generation)
        {
            "Wait for the current camera session.".into()
        } else if self
            .configuration
            .requested_live_configuration(observation)
            .zip(observation.configuration_state.as_ref())
            .is_some_and(|(requested, state)| requested != state.requested)
        {
            "Apply live sensor changes before reconnecting.".into()
        } else if self
            .configuration
            .requested_reopen_configuration(observation)
            .zip(observation.configuration_state.as_ref())
            .is_some_and(|(requested, state)| requested == state.requested)
        {
            "Open-time settings already match the camera request.".into()
        } else {
            "Reconnect is unavailable for this configuration.".into()
        };
        ControlAvailability::blocked(reason)
    }

    pub fn display_available(&self) -> bool {
        self.observation.phase == RunPhase::Running
            && self.observation.configuration_state.is_some()
    }

    pub fn display_apply_reason(&self) -> Option<String> {
        let pending = self.display.pending_for_ui(&self.observation);
        if self.display_available()
            && self.display.dirty()
            && pending.is_none()
            && self.display.may_submit_after_result(&self.observation)
        {
            None
        } else if !self.display_available() {
            Some("Start a camera preview to change display settings.".into())
        } else if pending.is_some() {
            Some("Waiting for the camera to confirm display settings.".into())
        } else if !self.display.may_submit_after_result(&self.observation) {
            Some("A matching driver-call return is required first.".into())
        } else {
            Some("No display changes to apply.".into())
        }
    }

    pub fn display_revert_reason(&self) -> Option<String> {
        let pending = self.display.pending_for_ui(&self.observation);
        if self.display.dirty() && pending.is_none() {
            None
        } else if pending.is_some() {
            Some("Waiting for the camera to confirm display settings.".into())
        } else {
            Some("No display changes to revert.".into())
        }
    }

    pub fn hot_pixel_start_reason(&self) -> Option<String> {
        if self.hot_pixel.is_awaiting(&self.observation) {
            return None;
        }
        self.hot_pixel_start_blocker()
            .map(|blocker| blocker.to_string())
    }

    pub fn hot_pixel_apply_reason(&self) -> Option<String> {
        self.hot_pixel_apply_blocker()
            .map(|blocker| blocker.to_string())
    }

    pub fn preset_availability(&self) -> Result<(), DeviceControlsError> {
        if self.editor.is_open() {
            return Err(DeviceControlsError::EditorOrPresetOperationActive);
        }
        self.configuration
            .preset_checkpoint_available(&self.observation)?;
        let capabilities = self
            .observation
            .device_capabilities
            .as_ref()
            .ok_or(DeviceControlsError::CameraDescriptorsUnavailable)?;
        PresetDriver::from_capabilities(capabilities)?;
        Ok(())
    }

    fn open_time_edit_gate(&self) -> Result<(), DeviceControlsError> {
        if let WriteAccess::Locked(reason) = self.observation.write_access() {
            return Err(DeviceControlsError::SensorWritesLocked { reason });
        }
        if self.observation.pending_camera_reopen
            || self
                .configuration
                .pending_for_ui(&self.observation)
                .is_some()
        {
            return Err(DeviceControlsError::OutstandingConfigurationOperationEditing);
        }
        if !self
            .configuration
            .may_submit_after_result(&self.observation)
        {
            return Err(DeviceControlsError::DriverCallReturnRequiredForEdit);
        }
        let supported = self
            .observation
            .device_capabilities
            .as_ref()
            .is_some_and(native_reopen_profile_available);
        if !supported {
            return Err(DeviceControlsError::NativeReopenDescriptorsUnavailable {
                driver_version: configuration::NATIVE_DRIVER_PROFILE.version,
            });
        }
        Ok(())
    }

    fn native_reopen_descriptor_present(&self, id: wire::AttributeId) -> bool {
        self.observation
            .device_capabilities
            .as_ref()
            .is_some_and(|capabilities| native_reopen_descriptor(capabilities, id).is_some())
    }

    fn descriptor_live_writable_present(&self, id: wire::AttributeId) -> bool {
        self.observation
            .device_capabilities
            .as_ref()
            .is_some_and(|capabilities| {
                capabilities
                    .attributes
                    .iter()
                    .any(|attribute| attribute.id == id && descriptor_live_writable(attribute))
            })
    }

    pub fn begin_edit(&mut self, target: EditTarget) -> Result<(), DeviceControlsError> {
        if let WriteAccess::Locked(reason) = self.observation.write_access() {
            return Err(DeviceControlsError::SensorWritesLocked { reason });
        }
        let configuration = self
            .configuration
            .configuration()
            .cloned()
            .ok_or(DeviceControlsError::CameraConfigurationNotAvailable)?;
        let capabilities = self
            .observation
            .device_capabilities
            .as_ref()
            .ok_or(DeviceControlsError::CameraDescriptorsUnavailable)?;
        let mode = match target {
            EditTarget::Bias(field) => {
                match field.writability() {
                    capture_protocol_core::configuration::BiasWritability::Writable => {}
                    capture_protocol_core::configuration::BiasWritability::Unqualified => {
                        return Err(DeviceControlsError::BiasUnqualified { field });
                    }
                    capture_protocol_core::configuration::BiasWritability::SharedReference => {
                        return Err(DeviceControlsError::BiasSharedReference { field });
                    }
                }
                let bounds = bias_bounds(capabilities, field);
                let raw_available = raw_threshold_descriptor(capabilities, field).is_some();
                let raw_edit = self.expert_raw_thresholds && raw_available && bounds.is_none();
                if bounds.is_none() && !raw_edit {
                    return Err(DeviceControlsError::BiasBoundsUnavailable { field });
                }
                if raw_edit {
                    EditMode::ExpertRawThreshold
                } else {
                    EditMode::Standard
                }
            }
            EditTarget::XMask | EditTarget::YMask | EditTarget::PixelMask => {
                let Some(mask) = target.mask_kind() else {
                    return Err(DeviceControlsError::NotMaskField);
                };
                if !self.descriptor_live_writable_present(mask.attribute_id()) {
                    return Err(DeviceControlsError::NotLiveWritable {
                        attribute: mask.attribute_id(),
                    });
                }
                EditMode::Standard
            }
            EditTarget::RatePeriod | EditTarget::RateMaximum => {
                self.open_time_edit_gate()?;
                if !self.native_reopen_descriptor_present(wire::AttributeId::RateLimiter) {
                    return Err(DeviceControlsError::NativeReopenDescriptorsUnavailable {
                        driver_version: configuration::NATIVE_DRIVER_PROFILE.version,
                    });
                }
                EditMode::Standard
            }
        };
        let buffer = match target {
            EditTarget::Bias(field) => field.value(&configuration.biases).to_string(),
            EditTarget::XMask | EditTarget::YMask | EditTarget::PixelMask => {
                mask_words(&configuration, target)
                    .map(|words| join_mask_words(words))
                    .ok_or(DeviceControlsError::MaskUnavailable)?
            }
            EditTarget::RatePeriod => configuration
                .rate_limiter
                .as_ref()
                .map(|rate| rate.reference_period_us.to_string())
                .unwrap_or_default(),
            EditTarget::RateMaximum => configuration
                .rate_limiter
                .as_ref()
                .map(|rate| rate.maximum_events_per_period.to_string())
                .unwrap_or_default(),
        };
        self.editor.begin(target, buffer, mode);
        self.message = "Type a value. Press Return to validate and keep it in the draft.".into();
        Ok(())
    }

    pub fn set_editor_text(&mut self, text: &str) -> Result<(), DeviceControlsError> {
        if !self.editor.is_open() {
            return Err(DeviceControlsError::NoActiveEditor);
        }
        self.editor.text = TextEdit::new(text);
        Ok(())
    }

    pub fn cancel_edit(&mut self) {
        if self.editor.is_open() {
            self.editor.close();
            self.message = "Draft editor cancelled.".into();
        }
    }

    pub fn commit_edit(&mut self) -> Result<(), DeviceControlsError> {
        let Some(target) = self.editor.target else {
            return Err(DeviceControlsError::NoActiveEditor);
        };
        let raw_threshold = self.editor.is_expert_raw_threshold();
        let buffer = self.editor.text.text.clone();
        let result = match target {
            EditTarget::Bias(field) if raw_threshold => self.edit_raw_threshold(field, &buffer),
            EditTarget::Bias(field) => self.edit_bias(field, &buffer),
            EditTarget::XMask => self.edit_mask(MaskKind::X, &buffer),
            EditTarget::YMask => self.edit_mask(MaskKind::Y, &buffer),
            EditTarget::PixelMask => self.edit_mask(MaskKind::Pixel, &buffer),
            EditTarget::RatePeriod => self.edit_rate_period(&buffer),
            EditTarget::RateMaximum => self.edit_rate_limit(&buffer),
        };
        match result {
            Ok(()) => {
                self.editor.close();
                self.message = "Draft updated. Apply submits the full configuration. A driver-call return does not prove application or readback.".into();
                Ok(())
            }
            Err(error) => {
                self.message = error.to_string();
                Err(error)
            }
        }
    }

    pub fn edit_bias(&mut self, field: BiasField, text: &str) -> Result<(), DeviceControlsError> {
        if let WriteAccess::Locked(reason) = self.observation.write_access() {
            return Err(DeviceControlsError::SensorWritesLocked { reason });
        }
        let value = parse_bias_value(field, text)?;
        let observation = self.observation.clone();
        let capabilities = observation
            .device_capabilities
            .as_ref()
            .ok_or(DeviceControlsError::CameraDescriptorsUnavailable)?;
        self.configuration.set_bias(field, value, capabilities)?;
        self.message = "Draft updated. Not applied to the camera.".into();
        Ok(())
    }

    pub fn edit_raw_threshold(
        &mut self,
        field: BiasField,
        text: &str,
    ) -> Result<(), DeviceControlsError> {
        if !self.expert_raw_thresholds {
            return Err(DeviceControlsError::ExpertRawEntryRequired);
        }
        if let WriteAccess::Locked(reason) = self.observation.write_access() {
            return Err(DeviceControlsError::SensorWritesLocked { reason });
        }
        let value = parse_raw_threshold_code(text)?;
        let observation = self.observation.clone();
        self.configuration
            .set_expert_raw_threshold(&observation, field, value)?;
        self.message = "Draft updated. Not applied to the camera.".into();
        Ok(())
    }

    pub fn edit_mask(&mut self, mask: MaskKind, text: &str) -> Result<(), DeviceControlsError> {
        if let WriteAccess::Locked(reason) = self.observation.write_access() {
            return Err(DeviceControlsError::SensorWritesLocked { reason });
        }
        if !self.descriptor_live_writable_present(mask.attribute_id()) {
            return Err(DeviceControlsError::NotLiveWritable {
                attribute: mask.attribute_id(),
            });
        }
        self.configuration.set_mask(mask.edit_target(), text)?;
        self.message = "Draft updated. Not applied to the camera.".into();
        Ok(())
    }

    pub fn edit_rate_period(&mut self, text: &str) -> Result<(), DeviceControlsError> {
        self.open_time_edit_gate()?;
        if !self.native_reopen_descriptor_present(wire::AttributeId::RateLimiter) {
            return Err(DeviceControlsError::NativeReopenDescriptorsUnavailable {
                driver_version: configuration::NATIVE_DRIVER_PROFILE.version,
            });
        }
        apply_rate_period(&mut self.configuration, text)?;
        self.message = "Draft updated. Open-time settings apply after Reconnect Camera.".into();
        Ok(())
    }

    pub fn edit_rate_limit(&mut self, text: &str) -> Result<(), DeviceControlsError> {
        self.open_time_edit_gate()?;
        if !self.native_reopen_descriptor_present(wire::AttributeId::RateLimiter) {
            return Err(DeviceControlsError::NativeReopenDescriptorsUnavailable {
                driver_version: configuration::NATIVE_DRIVER_PROFILE.version,
            });
        }
        apply_rate_maximum(&mut self.configuration, text)?;
        self.message = "Draft updated. Open-time settings apply after Reconnect Camera.".into();
        Ok(())
    }

    pub fn set_expert_raw_thresholds(&mut self, enabled: bool) {
        self.expert_raw_thresholds = enabled;
        if !enabled && self.editor.is_expert_raw_threshold() {
            self.editor.close();
            self.message =
                "Expert raw threshold editor closed. The uncommitted value was discarded.".into();
        }
    }

    pub fn toggle_mask_intersection_only(&mut self) -> Result<(), DeviceControlsError> {
        self.toggle_live_flag(wire::AttributeId::MaskIntersectionOnly, |configuration| {
            configuration.mask_intersection_only = !configuration.mask_intersection_only
        })
    }

    pub fn toggle_enable_output(&mut self) -> Result<(), DeviceControlsError> {
        self.toggle_live_flag(wire::AttributeId::EnableOutput, |configuration| {
            configuration.enable_output = !configuration.enable_output
        })
    }

    fn toggle_live_flag(
        &mut self,
        attribute: wire::AttributeId,
        update: impl FnOnce(&mut DeviceSensorConfiguration),
    ) -> Result<(), DeviceControlsError> {
        if let WriteAccess::Locked(reason) = self.observation.write_access() {
            return Err(DeviceControlsError::SensorWritesLocked { reason });
        }
        if !self.descriptor_live_writable_present(attribute) {
            return Err(DeviceControlsError::NotLiveWritable { attribute });
        }
        let observation = self.observation.clone();
        self.configuration
            .update_when_writable(&observation, update)?;
        self.message = "Draft updated. Not applied to the camera.".into();
        Ok(())
    }

    pub fn set_external_trigger(&mut self, enabled: bool) -> Result<(), DeviceControlsError> {
        self.open_time_edit_gate()?;
        if !self.native_reopen_descriptor_present(wire::AttributeId::EnableExternalTrigger) {
            return Err(DeviceControlsError::NativeReopenDescriptorsUnavailable {
                driver_version: configuration::NATIVE_DRIVER_PROFILE.version,
            });
        }
        self.configuration.update(|configuration| {
            configuration.enable_external_trigger = enabled;
        })?;
        self.message = "Draft updated. Open-time settings apply after Reconnect Camera.".into();
        Ok(())
    }

    pub fn toggle_external_trigger(&mut self) -> Result<(), DeviceControlsError> {
        let current = self
            .configuration
            .configuration()
            .map(|configuration| configuration.enable_external_trigger)
            .ok_or(DeviceControlsError::CameraConfigurationNotAvailable)?;
        self.set_external_trigger(!current)
    }

    pub fn set_clock(&mut self, clock: wire::ClockValue) -> Result<(), DeviceControlsError> {
        self.open_time_edit_gate()?;
        if !self.native_reopen_descriptor_present(wire::AttributeId::Clock) {
            return Err(DeviceControlsError::NativeReopenDescriptorsUnavailable {
                driver_version: configuration::NATIVE_DRIVER_PROFILE.version,
            });
        }
        self.configuration.update(|configuration| {
            configuration.clock = clock;
        })?;
        self.message = "Draft updated. Open-time settings apply after Reconnect Camera.".into();
        Ok(())
    }

    pub fn disable_rate_limiter(&mut self) -> Result<(), DeviceControlsError> {
        self.open_time_edit_gate()?;
        if !self.native_reopen_descriptor_present(wire::AttributeId::RateLimiter) {
            return Err(DeviceControlsError::NativeReopenDescriptorsUnavailable {
                driver_version: configuration::NATIVE_DRIVER_PROFILE.version,
            });
        }
        self.configuration.update(|configuration| {
            configuration.rate_limiter = None;
        })?;
        self.message = "Draft updated. Open-time settings apply after Reconnect Camera.".into();
        Ok(())
    }

    pub fn copy_mask(&mut self, mask: MaskKind) -> Result<(), DeviceControlsError> {
        let editing = self.editor.editing(mask.edit_target());
        let text = match self.editor.buffer() {
            Some(buffer) if editing => buffer.to_owned(),
            _ => self
                .configuration
                .configuration()
                .and_then(|configuration| mask_words(configuration, mask.edit_target()))
                .map(|words| join_mask_words(words))
                .ok_or(DeviceControlsError::MaskUnavailable)?,
        };
        self.record_copy(mask.label(), text, "Copied mask words to the clipboard.");
        Ok(())
    }

    pub fn copy_diagnostics(&mut self) -> Result<(), DeviceControlsError> {
        let capabilities = self
            .observation
            .device_capabilities
            .as_ref()
            .ok_or(DeviceControlsError::CameraDescriptorsUnavailable)?;
        let mut lines = vec![
            format!(
                "sensor={}x{} schema={} readback={:?}",
                capabilities.width,
                capabilities.height,
                capabilities.configuration_schema_version,
                capabilities.readback_mode
            ),
            format!(
                "driver={} {} model={:?}",
                capabilities.driver_name, capabilities.driver_version, capabilities.model
            ),
        ];
        for attribute in &capabilities.attributes {
            lines.push(format!(
                "attribute id={} path={} type={:?} unit={:?} readable={} writable={} change={:?} readback={:?} default={}",
                attribute.id.raw_value(),
                attribute.field_path,
                attribute.value_kind(),
                attribute.unit,
                attribute.readable,
                attribute.writable,
                attribute.change_mode,
                attribute.readback_mode,
                super::observation::format_descriptor_default(attribute)
            ));
        }
        if let Some(state) = self.observation.configuration_state.as_ref() {
            for id in super::observation::TRANSPORT_FIELDS {
                let value =
                    transport_value(&state.transport, id).unwrap_or_else(|| "Unavailable".into());
                lines.push(format!(
                    "transport id={} path={} host_shadow={}",
                    id.raw_value(),
                    id.name(),
                    value
                ));
            }
        }
        self.record_copy(
            "Diagnostics",
            lines.join("\n"),
            "Copied descriptor and transport details to the clipboard.",
        );
        Ok(())
    }

    fn record_copy(&mut self, label: &str, text: String, message: &str) {
        self.last_copied = Some(text.clone());
        self.copy_label = Some(label.to_owned());
        self.pending_commands
            .push_back(DeviceControlsCommand::CopyText {
                label: label.to_owned(),
                text,
            });
        self.message = message.into();
    }

    pub fn apply(&mut self) -> Result<ConfigurationRequest, DeviceControlsError> {
        let observation = self.observation.clone();
        let action = self.configuration.prepare_live_apply(&observation)?;
        let PreparedConfigurationAction::Sensor(request) = action else {
            return Err(DeviceControlsError::CameraReopenRequestRequired);
        };
        let expected = request.expected;
        let requested = request.requested.clone();
        self.configuration.begin_request(expected, requested);
        self.pending_commands
            .push_back(DeviceControlsCommand::SubmitConfiguration(
                ConfigurationSubmission {
                    expected,
                    state: request.state,
                    kind: ConfigurationSubmissionKind::LiveSensor,
                },
            ));
        self.message = format!(
            "Live sensor changes submitted as request {}. Waiting for the matching driver-call return. Open-time settings remain staged. Application and device readback are not verified.",
            expected.request_id
        );
        Ok(expected)
    }

    pub fn acknowledge_configuration_request(
        &mut self,
        request: ConfigurationRequest,
        acknowledged: DeviceSensorConfiguration,
    ) -> Result<(), DeviceControlsError> {
        self.configuration
            .acknowledge_request(request, acknowledged)?;
        self.message = "Configuration acknowledged. Device values remain unverified unless readback is published.".into();
        Ok(())
    }

    pub fn reject_configuration_request(
        &mut self,
        request: ConfigurationRequest,
        error: String,
    ) -> Result<(), DeviceControlsError> {
        let detail = if error.is_empty() {
            "The camera rejected the configuration request.".to_owned()
        } else {
            error
        };
        self.configuration.fail_request(request, detail.clone())?;
        self.message = detail;
        Ok(())
    }

    pub fn fail_configuration_request(
        &mut self,
        request: ConfigurationRequest,
        error: String,
    ) -> Result<(), DeviceControlsError> {
        let detail = if error.is_empty() {
            "The configuration request failed.".to_owned()
        } else {
            error
        };
        self.configuration.fail_request(request, detail.clone())?;
        self.message = detail;
        Ok(())
    }

    pub fn expire_configuration_request(
        &mut self,
        request: ConfigurationRequest,
        detail: String,
    ) -> Result<(), DeviceControlsError> {
        let message = if detail.is_empty() {
            "The configuration request timed out. Retry or reconnect explicitly.".to_owned()
        } else {
            format!("The configuration request timed out: {detail}")
        };
        self.configuration.fail_request(request, message.clone())?;
        self.message = message;
        Ok(())
    }

    pub fn revert(&mut self) -> Result<(), DeviceControlsError> {
        if let WriteAccess::Locked(reason) = self.observation.write_access() {
            return Err(DeviceControlsError::SensorWritesLocked { reason });
        }
        if self
            .configuration
            .pending_for_ui(&self.observation)
            .is_some()
        {
            return Err(DeviceControlsError::WaitingForOutstandingConfigurationSubmission);
        }
        self.configuration.revert()?;
        self.message =
            "Draft restored from the last confirmed settings. Device values stay unverified."
                .into();
        Ok(())
    }

    pub fn stage_driver_defaults(&mut self) -> Result<(), DeviceControlsError> {
        let observation = self.observation.clone();
        self.configuration.stage_driver_defaults(&observation)?;
        self.message = "Suggested defaults are in the draft. Apply is still required.".into();
        Ok(())
    }

    pub fn apply_reopen(&mut self) -> Result<ConfigurationRequest, DeviceControlsError> {
        let observation = self.observation.clone();
        let action = self.configuration.prepare_reopen(&observation)?;
        let PreparedConfigurationAction::Reopen(request) = action else {
            return Err(DeviceControlsError::CameraReopenRequestRequired);
        };
        let expected = request.expected;
        let requested = request.requested.clone();
        self.configuration.begin_request(expected, requested);
        self.pending_commands
            .push_back(DeviceControlsCommand::SubmitConfiguration(
                ConfigurationSubmission {
                    expected,
                    state: request.state,
                    kind: ConfigurationSubmissionKind::ReopenCamera,
                },
            ));
        self.message = "Reconnecting the same camera with the requested settings. Waiting for a fresh session. Sensor readback remains unavailable.".into();
        Ok(expected)
    }

    pub fn stage_display_mode(
        &mut self,
        mode: wire::DisplayMode,
    ) -> Result<(), DeviceControlsError> {
        if !self.display_available() {
            return Err(DeviceControlsError::DisplayRequiresActiveSource);
        }
        if self.display.pending_for_ui(&self.observation).is_some() {
            return Err(DeviceControlsError::DisplaySubmissionPending);
        }
        self.display.stage(|draft| draft.display_mode = mode)?;
        self.message = format!(
            "{} display mode staged. Use Apply Display to request it from the worker.",
            super::observation::display_mode_label(mode)
        );
        Ok(())
    }

    pub fn stage_display_preset(
        &mut self,
        preset: wire::DisplayPreset,
    ) -> Result<(), DeviceControlsError> {
        if !self.display_available() {
            return Err(DeviceControlsError::DisplayRequiresActiveSource);
        }
        if self.display.pending_for_ui(&self.observation).is_some() {
            return Err(DeviceControlsError::DisplaySubmissionPending);
        }
        let accumulation_ms = super::observation::display_preset_accumulation_ms(preset);
        self.display.stage(|draft| {
            draft.display_preset = preset;
            draft.accumulation_ms = accumulation_ms;
        })?;
        self.message = format!(
            "{} display policy staged. Use Apply Display to request it from the worker.",
            super::observation::display_preset_label(preset)
        );
        Ok(())
    }

    pub fn apply_display(&mut self) -> Result<ConfigurationRequest, DeviceControlsError> {
        let observation = self.observation.clone();
        let prepared = match self.display.prepare_apply(&observation) {
            Ok(prepared) => prepared,
            Err(error) => {
                self.display.set_error(error.to_string());
                return Err(error);
            }
        };
        let expected = prepared.expected;
        let requested = prepared.requested.clone();
        self.display.begin_request(expected, requested);
        self.pending_commands
            .push_back(DeviceControlsCommand::SubmitConfiguration(
                ConfigurationSubmission {
                    expected,
                    state: prepared.state,
                    kind: ConfigurationSubmissionKind::Display,
                },
            ));
        self.message = "Display settings submitted. Waiting for the matching driver-call return. Application and device readback remain unverified.".into();
        Ok(expected)
    }

    pub fn revert_display(&mut self) -> Result<(), DeviceControlsError> {
        if self.display.pending_for_ui(&self.observation).is_some() {
            return Err(DeviceControlsError::DisplaySubmissionPending);
        }
        self.display.revert()?;
        self.message = "Display draft restored from the last confirmed settings.".into();
        Ok(())
    }

    pub fn save_preset_from_path_text(&mut self) -> Result<SensorPreset, DeviceControlsError> {
        let path = self.preset_path.text.trim().to_owned();
        if path.is_empty() {
            return Err(DeviceControlsError::PresetPathEmpty);
        }
        self.save_preset(Path::new(&path))
    }

    pub fn load_preset_from_path_text(&mut self) -> Result<SensorPreset, DeviceControlsError> {
        let path = self.preset_path.text.trim().to_owned();
        if path.is_empty() {
            return Err(DeviceControlsError::PresetPathEmpty);
        }
        self.load_preset(Path::new(&path))
    }

    pub fn save_preset(&mut self, path: &Path) -> Result<SensorPreset, DeviceControlsError> {
        if self.editor.is_open() {
            return Err(DeviceControlsError::EditorOrPresetOperationActive);
        }
        let observation = self.observation.clone();
        let checkpoint = self.configuration.preset_checkpoint(&observation)?;
        let capabilities = observation
            .device_capabilities
            .as_ref()
            .ok_or(DeviceControlsError::CameraDescriptorsUnavailable)?;
        let driver = PresetDriver::from_capabilities(capabilities)?;
        let preset = preset_io::save_new(path, driver, checkpoint.draft.clone())?;
        let current = self.configuration.preset_checkpoint(&self.observation)?;
        if current.session_generation != checkpoint.session_generation
            || current.request_id != checkpoint.request_id
            || current.draft != checkpoint.draft
        {
            return Err(DeviceControlsError::PresetSessionChanged);
        }
        self.preset_status = format!("Saved preset {}.", preset.name());
        self.message = self.preset_status.clone();
        Ok(preset)
    }

    pub fn load_preset(&mut self, path: &Path) -> Result<SensorPreset, DeviceControlsError> {
        if self.editor.is_open() {
            return Err(DeviceControlsError::EditorOrPresetOperationActive);
        }
        let observation = self.observation.clone();
        let checkpoint = self.configuration.preset_checkpoint(&observation)?;
        let capabilities = observation
            .device_capabilities
            .as_ref()
            .ok_or(DeviceControlsError::CameraDescriptorsUnavailable)?;
        let driver = PresetDriver::from_capabilities(capabilities)?;
        let preset = preset_io::load(path, &driver)?;
        let current = self.configuration.preset_checkpoint(&self.observation)?;
        if current.session_generation != checkpoint.session_generation
            || current.request_id != checkpoint.request_id
            || current.draft != checkpoint.draft
        {
            return Err(DeviceControlsError::PresetSessionChanged);
        }
        let expert_raw_thresholds = self.expert_raw_thresholds;
        self.configuration.stage_preset(
            &preset,
            &checkpoint,
            &observation,
            expert_raw_thresholds,
        )?;
        self.preset_status = format!(
            "Loaded preset {}. Draft updated. Nothing reaches the camera until you apply.",
            preset.name()
        );
        self.message = self.preset_status.clone();
        Ok(preset)
    }

    pub fn apply_preset(&mut self, preset: &SensorPreset) -> Result<(), DeviceControlsError> {
        if self.editor.is_open() {
            return Err(DeviceControlsError::EditorOrPresetOperationActive);
        }
        let observation = self.observation.clone();
        let checkpoint = self.configuration.preset_checkpoint(&observation)?;
        let expert_raw_thresholds = self.expert_raw_thresholds;
        self.configuration.stage_preset(
            preset,
            &checkpoint,
            &observation,
            expert_raw_thresholds,
        )?;
        self.preset_status = format!("Staged preset {}. Draft updated.", preset.name());
        self.message = self.preset_status.clone();
        Ok(())
    }

    pub fn check_hot_pixels(&mut self) -> Result<u64, DeviceControlsError> {
        if self.hot_pixel.is_awaiting(&self.observation) {
            return Err(DeviceControlsError::HotPixelAlreadyRunning);
        }
        if let Some(blocker) = hot_pixel_start_blocker(&self.observation, false) {
            return Err(DeviceControlsError::HotPixelStartBlocked { blocker });
        }
        let profile = match hot_pixel_capability_profile(&self.observation) {
            Ok(profile) => profile,
            Err(blocker) => match self.hot_pixel.profile {
                Some(profile) => profile,
                None => return Err(blocker.into()),
            },
        };
        let generation = match self
            .hot_pixel
            .next_generation
            .max(self.hot_pixel.requested_generation.saturating_add(1))
            .checked_add(1)
        {
            Some(next) => next - 1,
            None => return Err(DeviceControlsError::HotPixelGenerationExhausted),
        };
        let next_generation = match generation.checked_add(1) {
            Some(next) => next,
            None => return Err(DeviceControlsError::HotPixelGenerationExhausted),
        };
        self.hot_pixel.next_generation = next_generation;
        self.hot_pixel.requested_generation = generation;
        self.hot_pixel.awaiting_generation = Some(generation);
        self.hot_pixel.stop_requested = false;
        self.hot_pixel.selection.clear();
        self.hot_pixel.review.reset();
        self.hot_pixel.message = format!(
            "Baseline generation {generation} started. Measuring for up to {} with preview live. No recording file is created. Cover the aperture for a dark defect run and keep biases fixed.",
            crate::rune_ui::format_duration(Some(crate::rune_ui::DurationInput::Time(
                profile.detection.baseline_window
            )))
        );
        self.message = self.hot_pixel.message.clone();
        self.pending_commands
            .push_back(DeviceControlsCommand::StartHotPixelBaseline { generation });
        Ok(generation)
    }

    pub fn stop_hot_pixel_check(&mut self) -> Result<u64, DeviceControlsError> {
        let generation = self
            .hot_pixel
            .awaiting_generation
            .or_else(|| self.observation.hot_pixel.awaiting_generation())
            .ok_or(DeviceControlsError::HotPixelNotRunning)?;
        if self.hot_pixel.stop_requested || self.observation.hot_pixel.stop_requested() {
            return Err(DeviceControlsError::HotPixelAlreadyStopping);
        }
        self.hot_pixel.awaiting_generation = Some(generation);
        self.hot_pixel.stop_requested = true;
        self.hot_pixel.message = format!(
            "Stop requested for baseline generation {generation}. Waiting for the final report. Preview and recording stay independent."
        );
        self.message = self.hot_pixel.message.clone();
        self.pending_commands
            .push_back(DeviceControlsCommand::StopHotPixelBaseline { generation });
        Ok(generation)
    }

    pub fn toggle_hot_pixel_candidate(
        &mut self,
        x: u16,
        y: u16,
    ) -> Result<bool, DeviceControlsError> {
        let observation = self.observation.clone();
        match self.hot_pixel.toggle_candidate(x, y, &observation) {
            Ok(selected) => Ok(selected),
            Err(error) => {
                self.message = error.to_string();
                Err(error)
            }
        }
    }

    pub fn clear_hot_pixel_selection(&mut self) {
        self.hot_pixel.clear_selection();
        self.message = self.hot_pixel.message.clone();
    }

    pub fn toggle_hot_pixel_review(&mut self) -> Result<(), DeviceControlsError> {
        let observation = self.observation.clone();
        match self.hot_pixel.toggle_review(&observation) {
            Ok(()) => Ok(()),
            Err(error) => {
                self.message = error.to_string();
                Err(error)
            }
        }
    }

    pub fn copy_hot_pixel_summary(&mut self) -> Result<(), DeviceControlsError> {
        let report = self
            .observation
            .hot_pixel
            .latest_report
            .as_ref()
            .ok_or(DeviceControlsError::HotPixelSummaryUnavailable)?;
        let requested = if self.hot_pixel.requested_generation > 0 {
            self.hot_pixel.requested_generation
        } else {
            self.observation.hot_pixel.requested_generation
        };
        let text =
            super::hot_pixel::hot_pixel_summary_text(report, requested, &self.hot_pixel.selection);
        self.record_copy(
            "Hot-pixel detection summary",
            text,
            "Copied the hot-pixel detection summary and selected slots to the clipboard.",
        );
        Ok(())
    }

    pub fn apply_hot_pixel_mask(&mut self) -> Result<ConfigurationRequest, DeviceControlsError> {
        let observation = self.observation.clone();
        let prepared = match self.hot_pixel.prepare_mask_application(
            &observation,
            &self.configuration,
            self.calibrated_recording.is_active(),
        ) {
            Ok(prepared) => prepared,
            Err(error) => {
                self.message = error.to_string();
                return Err(error);
            }
        };
        let original = prepared.original.clone();
        self.configuration.set_draft(prepared.draft);
        let action = match self
            .configuration
            .prepare_hot_pixel_mask_apply(&observation, prepared.application)
        {
            Ok(action) => action,
            Err(error) => {
                self.configuration.set_draft(original);
                self.message = error.to_string();
                return Err(error);
            }
        };
        let PreparedConfigurationAction::HotPixelMask {
            request,
            application,
        } = action
        else {
            self.configuration.set_draft(original);
            return Err(DeviceControlsError::CameraReopenRequestRequired);
        };
        let expected = request.expected;
        let requested = request.requested.clone();
        self.configuration.begin_request(expected, requested);
        self.hot_pixel.review.reset();
        self.pending_commands
            .push_back(DeviceControlsCommand::SubmitConfiguration(
                ConfigurationSubmission {
                    expected,
                    state: request.state,
                    kind: ConfigurationSubmissionKind::HotPixelMask(application),
                },
            ));
        self.message = format!(
            "Submitted request {} with {} selected hot-pixel slot(s) through the camera configuration request. The session calibration is awaiting a post-mask verification report. A driver-call return is not hardware verification.",
            expected.request_id, prepared.selected_count
        );
        Ok(expected)
    }

    pub fn calibrate_and_record(
        &mut self,
        destination: String,
        accumulation_ms: u32,
    ) -> Result<CalibratedRecordingPlan, DeviceControlsError> {
        if self.calibrated_recording.is_active() {
            return Err(DeviceControlsError::CalibratedRecordingAlreadyActive);
        }
        if destination.trim().is_empty() {
            return Err(DeviceControlsError::CalibratedDestinationEmpty);
        }
        if self.hot_pixel.is_awaiting(&self.observation) || self.observation.hot_pixel.is_running()
        {
            return Err(DeviceControlsError::HotPixelStartBlocked {
                blocker: HotPixelStartBlocker::ActiveBaseline,
            });
        }
        if let Some(blocker) = hot_pixel_start_blocker(&self.observation, false) {
            return Err(DeviceControlsError::HotPixelStartBlocked { blocker });
        }
        let profile = match hot_pixel_profile_for_observation(&self.observation) {
            Ok(profile) => profile,
            Err(blocker) => return Err(blocker.into()),
        };
        let selection = if self.hot_pixel.selection.is_empty() {
            HotPixelMaskSelection::Detected
        } else {
            HotPixelMaskSelection::Selected(self.hot_pixel.selection.clone())
        };
        let session_generation = self
            .configuration
            .generation()
            .or_else(|| {
                self.observation
                    .configuration_state
                    .as_ref()
                    .map(|state| state.session_generation)
            })
            .unwrap_or(0);
        let plan = CalibratedRecordingPlan {
            destination: destination.trim().to_owned(),
            accumulation_ms,
            selection,
            verify_post_mask: true,
            start_recording: true,
            session_generation,
            profile,
        };
        self.calibrated_recording.begin(plan.clone());
        self.message = self.calibrated_recording.message.clone();
        self.pending_commands
            .push_back(DeviceControlsCommand::StartCalibratedRecording { plan: plan.clone() });
        Ok(plan)
    }

    pub fn calibrate_and_record_from_editor(
        &mut self,
    ) -> Result<CalibratedRecordingPlan, DeviceControlsError> {
        let destination = self.calibration_destination.text.trim().to_owned();
        let accumulation_ms = self
            .display
            .configuration()
            .map(|settings| settings.accumulation_ms)
            .unwrap_or(50);
        self.calibrate_and_record(destination, accumulation_ms)
    }

    pub fn cancel_calibrated_recording(&mut self) -> Result<(), DeviceControlsError> {
        if !self.calibrated_recording.is_active() {
            return Err(DeviceControlsError::CalibratedRecordingNotRunning);
        }
        self.calibrated_recording
            .cancel("the operator cancelled the calibration flow");
        self.message = self.calibrated_recording.message.clone();
        self.pending_commands
            .push_back(DeviceControlsCommand::CancelCalibratedRecording);
        Ok(())
    }

    pub fn advance_calibrated_recording(
        &mut self,
        stage: CalibratedRecordingStage,
        detail: Option<String>,
    ) -> Result<(), DeviceControlsError> {
        if !self.calibrated_recording.is_active() {
            return Err(DeviceControlsError::CalibratedRecordingNotRunning);
        }
        self.calibrated_recording.update(stage, detail);
        self.message = self.calibrated_recording.message.clone();
        Ok(())
    }
}
