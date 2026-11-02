use crate::capture_protocol::{
    configuration,
    configuration::{
        AttributeCapabilityDescriptor, CapabilityValue, DeviceSensorConfiguration,
        Evk4DeviceCapabilities, RateLimiter,
    },
    wire,
};
use crate::process_supervisor::{Phase, Snapshot, SnapshotSubscription, Supervisor};
use gpui::{
    Context, ElementId, FocusHandle, FontWeight, IntoElement, Render, Subscription, Window,
    WindowBounds, WindowOptions, div, prelude::*, px, rgb, size,
};

const BIAS_FIELDS: [(wire::AttributeId, &str); 12] = [
    (wire::AttributeId::BiasFo, "fo"),
    (wire::AttributeId::BiasHpf, "hpf"),
    (wire::AttributeId::BiasDiffOn, "ON threshold bias · diff_on"),
    (wire::AttributeId::BiasDiff, "diff"),
    (
        wire::AttributeId::BiasDiffOff,
        "OFF threshold bias · diff_off",
    ),
    (wire::AttributeId::BiasInv, "inv"),
    (wire::AttributeId::BiasRefr, "refr"),
    (wire::AttributeId::BiasReqpuy, "reqpuy"),
    (wire::AttributeId::BiasReqpux, "reqpux"),
    (wire::AttributeId::BiasSendreqpdy, "sendreqpdy"),
    (wire::AttributeId::BiasUnknown1, "unknown_1"),
    (wire::AttributeId::BiasUnknown2, "unknown_2"),
];

const TRANSPORT_FIELDS: [wire::AttributeId; 8] = [
    wire::AttributeId::RingBufferLength,
    wire::AttributeId::RingLength,
    wire::AttributeId::ParallelSubmissions,
    wire::AttributeId::IteratorMaximumRawPackets,
    wire::AttributeId::IteratorTimeout,
    wire::AttributeId::RawPackets,
    wire::AttributeId::SerialSelector,
    wire::AttributeId::AddressSelector,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditTarget {
    Bias(wire::AttributeId),
    XMask,
    YMask,
    PixelMask,
    RatePeriod,
    RateMaximum,
}

#[derive(Clone, Debug, Default)]
struct DeviceControlsController {
    session_generation: Option<u64>,
    draft: Option<DeviceSensorConfiguration>,
    last_acknowledged: Option<DeviceSensorConfiguration>,
    pending: Option<(u64, u64)>,
    pending_configuration: Option<DeviceSensorConfiguration>,
    submitted: Option<(u64, u64)>,
    submitted_configuration: Option<DeviceSensorConfiguration>,
    dirty: bool,
    error: Option<String>,
}

impl DeviceControlsController {
    fn sync(&mut self, snapshot: &Snapshot) {
        let Some(state) = snapshot
            .configuration_state
            .as_ref()
            .filter(|_| snapshot.source == Some(crate::capture_protocol::Source::Camera))
        else {
            self.sync_without_camera_configuration(snapshot);
            return;
        };
        let generation = state.session_generation;
        if self.session_generation != Some(generation) {
            self.rebase(
                generation,
                state.requested.clone(),
                snapshot.acknowledged_configuration.clone(),
            );
        }
        let identity = (generation, state.request_id);
        if let Some(request) = snapshot.pending_configuration_request
            && request.0 == generation
            && request.1 == state.request_id
            && self.pending != Some(request)
            && self.submitted != Some(request)
        {
            let previous_request = self
                .pending
                .or(self.submitted)
                .filter(|previous| *previous != request);
            if let Some(previous) = previous_request {
                let previous_configuration = self
                    .pending_configuration
                    .take()
                    .or_else(|| self.submitted_configuration.take());
                self.error = Some(format!(
                    "Configuration request {} was superseded by request {}; waiting for the newer request.",
                    previous.1, request.1
                ));
                if self.draft.as_ref() == previous_configuration.as_ref() {
                    self.draft = Some(state.requested.clone());
                }
            }
            self.pending = Some(request);
            self.pending_configuration = Some(state.requested.clone());
            self.submitted = None;
            self.submitted_configuration = None;
            if self.draft.is_none() {
                self.draft = Some(state.requested.clone());
            }
            self.dirty = self.draft.as_ref() != Some(&state.requested);
        }

        let newer_local_request = self.pending.is_some_and(|request| request != identity)
            || self.submitted.is_some_and(|request| request != identity);
        let newer_snapshot_request = snapshot
            .pending_configuration_request
            .is_some_and(|request| request != identity);
        if !newer_local_request && !newer_snapshot_request {
            match state.apply_status {
                wire::ApplyStatus::DriverCallReturned
                    if state.request_id != 0
                        && state.acknowledged_request_id <= state.request_id =>
                {
                    if self.pending == Some(identity)
                        || self.submitted == Some(identity)
                        || (self.pending.is_none() && self.submitted.is_none())
                    {
                        let submitted = if self.pending == Some(identity) {
                            self.pending_configuration
                                .take()
                                .unwrap_or_else(|| state.requested.clone())
                        } else if self.submitted == Some(identity) {
                            self.submitted_configuration
                                .clone()
                                .unwrap_or_else(|| state.requested.clone())
                        } else {
                            state.requested.clone()
                        };
                        if self.pending == Some(identity) {
                            self.pending = None;
                        }
                        self.submitted = Some(identity);
                        self.submitted_configuration = Some(submitted.clone());
                        if self.draft.is_none() {
                            self.draft = Some(submitted.clone());
                        }
                        self.dirty = self.draft.as_ref() != Some(&submitted);
                        self.error = None;
                    }
                }
                wire::ApplyStatus::AppliedUnverified | wire::ApplyStatus::VerifiedReadback
                    if state.request_id != 0
                        && state.acknowledged_request_id == state.request_id
                        && snapshot.acknowledged_configuration.is_some() =>
                {
                    let acknowledged = snapshot.acknowledged_configuration.clone().unwrap();
                    let requested = if self.pending == Some(identity) {
                        self.pending_configuration.take()
                    } else if self.submitted == Some(identity) {
                        self.submitted_configuration.take()
                    } else {
                        Some(state.requested.clone())
                    };
                    if self.pending == Some(identity) {
                        self.pending = None;
                    }
                    if self.submitted == Some(identity) {
                        self.submitted = None;
                        self.submitted_configuration = None;
                    }
                    self.last_acknowledged = Some(acknowledged.clone());
                    if requested
                        .as_ref()
                        .is_some_and(|requested| self.draft.as_ref() == Some(requested))
                        || !self.dirty
                    {
                        self.draft = Some(acknowledged);
                        self.dirty = false;
                    } else {
                        self.dirty = self.draft.as_ref() != self.last_acknowledged.as_ref();
                    }
                    self.error = None;
                }
                wire::ApplyStatus::Failed | wire::ApplyStatus::Rejected
                    if state.acknowledged_request_id <= state.request_id
                        && (self.pending == Some(identity)
                            || self.submitted == Some(identity)
                            || (self.pending.is_none() && self.submitted.is_none())) =>
                {
                    if self.pending == Some(identity) {
                        self.pending = None;
                        self.pending_configuration = None;
                    }
                    if self.submitted == Some(identity) {
                        self.submitted = None;
                        self.submitted_configuration = None;
                    }
                    self.dirty = self.draft.as_ref() != self.last_acknowledged.as_ref();
                    self.error = state
                        .error
                        .clone()
                        .or_else(|| snapshot.configuration_error.clone())
                        .or_else(|| {
                            Some(format!(
                                "Configuration request {:?} was rejected.",
                                identity
                            ))
                        });
                }
                wire::ApplyStatus::Pending
                    if self.pending == Some(identity)
                        && snapshot.pending_configuration_request != Some(identity)
                        && snapshot.configuration_error.is_some() =>
                {
                    self.pending = None;
                    self.pending_configuration = None;
                    self.dirty = self.draft.as_ref() != self.last_acknowledged.as_ref();
                    self.error = snapshot.configuration_error.clone();
                }
                _ => {}
            }
        }

        if self.pending.is_some() && (snapshot.phase != Phase::Running || !snapshot.camera_ready) {
            self.pending = None;
            self.pending_configuration = None;
            self.dirty = self.draft.as_ref() != self.last_acknowledged.as_ref();
            self.error = Some(
                snapshot.configuration_error.clone().unwrap_or_else(|| {
                    "Camera session ended before the configuration submission was confirmed; the last acknowledged configuration is retained.".into()
                }),
            );
        }
        if let Some(error) = snapshot.configuration_error.as_ref() {
            self.error = Some(error.clone());
        }
        if !self.dirty && self.pending.is_none() && self.submitted.is_none() {
            if let Some(acknowledged) = snapshot.acknowledged_configuration.as_ref() {
                self.last_acknowledged = Some(acknowledged.clone());
                self.draft = Some(acknowledged.clone());
            }
        }
    }

    fn sync_without_camera_configuration(&mut self, snapshot: &Snapshot) {
        if self.session_generation.is_none() {
            self.clear();
            return;
        }
        let was_pending = self.pending.take().is_some();
        self.pending_configuration = None;
        self.dirty = self.draft.as_ref() != self.last_acknowledged.as_ref();
        if was_pending {
            self.error = Some(
                snapshot.configuration_error.clone().unwrap_or_else(|| {
                    "Camera disconnected before the configuration submission was confirmed; the last acknowledged configuration is retained.".into()
                }),
            );
        } else if self.submitted.is_some() {
            self.error = Some(
                "Camera session ended while a submitted configuration remained unverified; the last acknowledged configuration is retained.".into(),
            );
        } else if let Some(error) = snapshot.configuration_error.as_ref() {
            self.error = Some(error.clone());
        }
    }

    fn clear(&mut self) {
        *self = Self::default();
    }

    fn rebase(
        &mut self,
        generation: u64,
        configuration: DeviceSensorConfiguration,
        acknowledged: Option<DeviceSensorConfiguration>,
    ) {
        self.session_generation = Some(generation);
        self.draft = Some(configuration);
        self.last_acknowledged = acknowledged;
        self.pending = None;
        self.pending_configuration = None;
        self.submitted = None;
        self.submitted_configuration = None;
        self.dirty = false;
        self.error = None;
    }

    fn pending_for_ui(&self, snapshot: &Snapshot) -> Option<(u64, u64)> {
        self.pending.or(snapshot.pending_configuration_request)
    }

    fn may_submit_after_result(&self, snapshot: &Snapshot) -> bool {
        let Some(request) = self.submitted else {
            return true;
        };
        snapshot.configuration_state.as_ref().is_some_and(|state| {
            (state.session_generation, state.request_id) == request
                && state.request_id != 0
                && state.acknowledged_request_id <= state.request_id
                && state.apply_status == wire::ApplyStatus::DriverCallReturned
        })
    }

    fn requested_live_configuration(
        &self,
        snapshot: &Snapshot,
    ) -> Option<DeviceSensorConfiguration> {
        let current = &snapshot.configuration_state.as_ref()?.requested;
        let mut requested = self.draft.clone()?;
        set_open_time_fields(&mut requested, current);
        Some(requested)
    }

    fn requested_reopen_configuration(
        &self,
        snapshot: &Snapshot,
    ) -> Option<DeviceSensorConfiguration> {
        let current = &snapshot.configuration_state.as_ref()?.requested;
        let mut requested = current.clone();
        set_open_time_fields(&mut requested, self.draft.as_ref()?);
        (requested != *current).then_some(requested)
    }

    fn may_apply_live(&self, snapshot: &Snapshot) -> bool {
        if !writes_allowed(snapshot)
            || snapshot.pending_camera_reopen
            || self.pending_for_ui(snapshot).is_some()
            || !self.may_submit_after_result(snapshot)
        {
            return false;
        }
        let Some(state) = snapshot.configuration_state.as_ref() else {
            return false;
        };
        self.session_generation == Some(state.session_generation)
            && self.dirty
            && self
                .requested_live_configuration(snapshot)
                .is_some_and(|requested| requested != state.requested)
    }

    fn may_apply_reopen(&self, snapshot: &Snapshot) -> bool {
        if !writes_allowed(snapshot)
            || snapshot.pending_camera_reopen
            || self.pending_for_ui(snapshot).is_some()
            || !self.may_submit_after_result(snapshot)
        {
            return false;
        }
        let (Some(state), Some(capabilities)) = (
            snapshot.configuration_state.as_ref(),
            snapshot.device_capabilities.as_ref(),
        ) else {
            return false;
        };
        if self.session_generation != Some(state.session_generation)
            || !native_reopen_profile_available(capabilities)
        {
            return false;
        }
        let Some(live_requested) = self.requested_live_configuration(snapshot) else {
            return false;
        };
        if live_requested != state.requested {
            return false;
        }
        let Some(requested) = self.requested_reopen_configuration(snapshot) else {
            return false;
        };
        configuration::validate_reopen_sensor_configuration(
            &state.requested,
            &requested,
            capabilities,
        )
        .is_ok_and(|changed| changed)
    }

    fn configuration(&self) -> Option<&DeviceSensorConfiguration> {
        self.draft.as_ref()
    }

    fn set_bias(
        &mut self,
        id: wire::AttributeId,
        value: i16,
        capabilities: &Evk4DeviceCapabilities,
    ) -> Result<(), String> {
        if id == wire::AttributeId::BiasPr {
            return Err(
                "BiasPr is omitted until its applicability to the detected sensor is verified."
                    .into(),
            );
        }
        if id == wire::AttributeId::BiasDiff {
            return Err("BiasDiff is a shared threshold reference and stays read-only in this control surface.".into());
        }
        if !(0..=i16::from(u8::MAX)).contains(&value) {
            return Err("Raw driver bias registers are unsigned 8-bit values; enter 0–255.".into());
        }
        let (minimum, maximum) = bias_bounds(capabilities, id).ok_or_else(|| {
            "This bias is read-only until matching native-driver documentation supplies safe bounds.".to_string()
        })?;
        if value < minimum || value > maximum {
            return Err(format!(
                "Value must be within the reported range {minimum}–{maximum}."
            ));
        }
        let mut candidate = self
            .draft
            .clone()
            .ok_or_else(|| "Camera configuration is not available.".to_string())?;
        set_bias_value(&mut candidate, id, value)?;
        configuration::validate_sensor_configuration(&candidate, None)
            .map_err(|error| format!("Invalid configuration: {error:?}"))?;
        self.draft = Some(candidate);
        self.dirty = true;
        self.error = None;
        Ok(())
    }

    fn set_expert_raw_threshold(
        &mut self,
        snapshot: &Snapshot,
        id: wire::AttributeId,
        value: i16,
    ) -> Result<(), String> {
        if !matches!(
            id,
            wire::AttributeId::BiasDiffOn | wire::AttributeId::BiasDiffOff
        ) {
            return Err(
                "Expert raw entry is limited to the ON and OFF threshold registers.".into(),
            );
        }
        if !(0..=i16::from(u8::MAX)).contains(&value) {
            return Err("Enter an unsigned 8-bit raw register code from 0 to 255.".into());
        }
        if !snapshot
            .configuration_state
            .as_ref()
            .is_some_and(|state| self.session_generation == Some(state.session_generation))
        {
            return Err(
                "Camera configuration generation is stale; wait for the fresh session state."
                    .into(),
            );
        }
        if snapshot.pending_camera_reopen || self.pending_for_ui(snapshot).is_some() {
            return Err(
                "Wait for the outstanding camera configuration operation before editing.".into(),
            );
        }
        if !self.may_submit_after_result(snapshot) {
            return Err(
                "A matching camera driver-call return is required before editing another request."
                    .into(),
            );
        }
        let descriptor_available = snapshot
            .device_capabilities
            .as_ref()
            .is_some_and(|capabilities| raw_threshold_descriptor(capabilities, id).is_some());
        if !descriptor_available {
            return Err("The exact native EVK4 driver has not published a separate raw-register representation bound for this threshold.".into());
        }
        self.update_when_writable(snapshot, |configuration| match id {
            wire::AttributeId::BiasDiffOn => configuration.biases.diff_on = value,
            wire::AttributeId::BiasDiffOff => configuration.biases.diff_off = value,
            _ => {}
        })
    }

    fn set_mask(&mut self, target: EditTarget, text: &str) -> Result<(), String> {
        let mut candidate = self
            .draft
            .clone()
            .ok_or_else(|| "Camera configuration is not available.".to_string())?;
        let (name, length) = match target {
            EditTarget::XMask => ("X mask", 20),
            EditTarget::YMask => ("Y mask", 12),
            EditTarget::PixelMask => ("Pixel mask", 21),
            _ => return Err("Not a mask field.".into()),
        };
        let words = parse_mask_words(text, length)?;
        match target {
            EditTarget::XMask => candidate.x_mask = words,
            EditTarget::YMask => candidate.y_mask = words,
            EditTarget::PixelMask => candidate.pixel_mask = words,
            _ => unreachable!(),
        }
        configuration::validate_sensor_configuration(&candidate, None)
            .map_err(|error| format!("Invalid {name}: {error:?}"))?;
        self.draft = Some(candidate);
        self.dirty = true;
        self.error = None;
        Ok(())
    }

    fn update(
        &mut self,
        update: impl FnOnce(&mut DeviceSensorConfiguration),
    ) -> Result<(), String> {
        let mut candidate = self
            .draft
            .clone()
            .ok_or_else(|| "Camera configuration is not available.".to_string())?;
        update(&mut candidate);
        configuration::validate_sensor_configuration(&candidate, None)
            .map_err(|error| format!("Invalid configuration: {error:?}"))?;
        self.draft = Some(candidate);
        self.dirty = true;
        self.error = None;
        Ok(())
    }

    fn update_when_writable(
        &mut self,
        snapshot: &Snapshot,
        update: impl FnOnce(&mut DeviceSensorConfiguration),
    ) -> Result<(), String> {
        if !writes_allowed(snapshot) {
            return Err(
                "Sensor writes are locked by the active source or live recording state.".into(),
            );
        }
        self.update(update)
    }

    fn revert(&mut self) -> Result<(), String> {
        let acknowledged = self.last_acknowledged.clone().ok_or_else(|| {
            "No backend-acknowledged configuration is available to revert to.".to_string()
        })?;
        self.draft = Some(acknowledged);
        self.dirty = false;
        self.error = None;
        Ok(())
    }

    fn stage_driver_defaults(&mut self, snapshot: &Snapshot) -> Result<(), String> {
        if !writes_allowed(snapshot) {
            return Err("Driver defaults can only be staged for a ready camera while recording is confirmed idle.".into());
        }
        if self.pending_for_ui(snapshot).is_some() {
            return Err(
                "Wait for the outstanding submission status before staging defaults.".into(),
            );
        }
        let capabilities = snapshot
            .device_capabilities
            .as_ref()
            .ok_or_else(|| "Camera attribute descriptors are unavailable.".to_string())?;
        let mut candidate = self
            .draft
            .clone()
            .ok_or_else(|| "Camera configuration is not available.".to_string())?;
        let previous = candidate.clone();
        let defaults = default_configuration_from_descriptors(capabilities);
        for (id, _) in BIAS_FIELDS {
            if !has_driver_default(capabilities, id) {
                continue;
            }
            let Some((minimum, maximum)) = bias_bounds(capabilities, id) else {
                continue;
            };
            if let Some(value) = bias_value(&defaults, id)
                && (minimum..=maximum).contains(&value)
            {
                set_bias_value(&mut candidate, id, value)?;
            }
        }
        for id in [
            wire::AttributeId::XMask,
            wire::AttributeId::YMask,
            wire::AttributeId::PixelMask,
        ] {
            if !has_driver_default(capabilities, id) {
                continue;
            }
            match id {
                wire::AttributeId::XMask => candidate.x_mask.clone_from(&defaults.x_mask),
                wire::AttributeId::YMask => candidate.y_mask.clone_from(&defaults.y_mask),
                wire::AttributeId::PixelMask => {
                    candidate.pixel_mask.clone_from(&defaults.pixel_mask)
                }
                _ => unreachable!(),
            }
        }
        for id in [
            wire::AttributeId::MaskIntersectionOnly,
            wire::AttributeId::EnableExternalTrigger,
            wire::AttributeId::EnableOutput,
        ] {
            if !has_driver_default(capabilities, id) {
                continue;
            }
            match id {
                wire::AttributeId::MaskIntersectionOnly => {
                    candidate.mask_intersection_only = defaults.mask_intersection_only
                }
                wire::AttributeId::EnableExternalTrigger => {
                    candidate.enable_external_trigger = defaults.enable_external_trigger
                }
                wire::AttributeId::EnableOutput => candidate.enable_output = defaults.enable_output,
                _ => unreachable!(),
            }
        }
        if has_driver_default(capabilities, wire::AttributeId::Clock) {
            candidate.clock = defaults.clock;
        }
        if let Some(rate_descriptor) = capabilities
            .attributes
            .iter()
            .find(|attribute| attribute.id == wire::AttributeId::RateLimiter)
            .filter(|attribute| {
                !requires_reopen(attribute.id)
                    && descriptor_live_writable(attribute)
                    && matches!(
                        attribute.default_provenance,
                        wire::DefaultProvenance::DriverFactory
                            | wire::DefaultProvenance::DriverCompiledConfiguration
                    )
            })
        {
            if rate_descriptor.default_is_absent {
                candidate.rate_limiter = None;
            } else if rate_descriptor.default_value.is_some() {
                candidate.rate_limiter = defaults.rate_limiter;
            }
        }
        configuration::validate_sensor_configuration(&candidate, None)
            .map_err(|error| format!("Driver defaults are invalid: {error:?}"))?;
        if candidate == previous {
            return Err(
                "No supported descriptor defaults are available; unqualified biases and open-time settings are excluded.".into(),
            );
        }
        self.draft = Some(candidate);
        self.dirty = true;
        self.error = None;
        Ok(())
    }

    fn apply(&mut self, supervisor: &Supervisor, snapshot: &Snapshot) -> Result<(), String> {
        if !writes_allowed(snapshot) {
            return Err("Camera sensor writes are unavailable for this source or while capture/recording is locked.".into());
        }
        if self.submitted.is_some() && !self.may_submit_after_result(snapshot) {
            return Err("A matching camera driver-call return is required before submitting another request.".into());
        }
        if self.pending_for_ui(snapshot).is_some() {
            return Err(
                "Waiting for the outstanding configuration submission before another apply.".into(),
            );
        }
        if snapshot.pending_camera_reopen || self.pending_for_ui(snapshot).is_some() {
            return Err(
                "Wait for the outstanding camera configuration operation before another apply."
                    .into(),
            );
        }
        if !self.dirty {
            return Err("There are no camera-control changes to apply.".into());
        }
        let mut state = snapshot
            .configuration_state
            .clone()
            .ok_or_else(|| "Camera configuration is not available.".to_string())?;
        if self.session_generation != Some(state.session_generation) {
            return Err(
                "Camera configuration generation changed; wait for the fresh session state.".into(),
            );
        }
        let requested = self
            .requested_live_configuration(snapshot)
            .ok_or_else(|| "Camera configuration is not available.".to_string())?;
        let mut retry_baseline = if state.request_id > state.acknowledged_request_id
            && matches!(
                state.apply_status,
                wire::ApplyStatus::Failed | wire::ApplyStatus::Rejected
            ) {
            snapshot.acknowledged_configuration.clone()
        } else {
            None
        };
        if let Some(baseline) = retry_baseline.as_mut() {
            set_open_time_fields(baseline, &state.requested);
        }
        let comparison = retry_baseline.as_ref().unwrap_or(&state.requested);
        if requested == *comparison {
            return Err("Open-time changes require Apply and reconnect; there are no live sensor changes to apply.".into());
        }
        state.requested = requested;
        configuration::validate_configuration_state(
            &state,
            Some(state.session_generation),
            None,
            None,
        )
        .map_err(|error| format!("Invalid configuration: {error:?}"))?;
        let expected = (
            state.session_generation,
            state.request_id.saturating_add(1).max(1),
        );
        let requested = state.requested.clone();
        supervisor.submit_configuration_state(state)?;
        self.pending = Some(expected);
        self.pending_configuration = Some(requested);
        self.submitted = None;
        self.submitted_configuration = None;
        self.error = None;
        Ok(())
    }

    fn apply_reopen(&mut self, supervisor: &Supervisor, snapshot: &Snapshot) -> Result<(), String> {
        if !writes_allowed(snapshot) {
            return Err(
                "Camera reopen requires a live EVK4 camera and recording confirmed idle.".into(),
            );
        }
        if snapshot.pending_camera_reopen || self.pending_for_ui(snapshot).is_some() {
            return Err(
                "Wait for the outstanding camera configuration operation before reconnecting."
                    .into(),
            );
        }
        if self.submitted.is_some() && !self.may_submit_after_result(snapshot) {
            return Err(
                "A matching camera driver-call return is required before another request.".into(),
            );
        }
        if !self.dirty {
            return Err("There are no camera-control changes to reconnect with.".into());
        }
        let mut state = snapshot
            .configuration_state
            .clone()
            .ok_or_else(|| "Camera configuration is not available.".to_string())?;
        if self.session_generation != Some(state.session_generation) {
            return Err(
                "Camera configuration generation is stale; wait for the fresh session state."
                    .into(),
            );
        }
        let live_requested = self
            .requested_live_configuration(snapshot)
            .ok_or_else(|| "Camera configuration is not available.".to_string())?;
        if live_requested != state.requested {
            return Err("Apply live sensor changes first; the open-time draft remains staged for reconnect.".into());
        }
        let capabilities = snapshot
            .device_capabilities
            .as_ref()
            .filter(|capabilities| native_reopen_profile_available(capabilities))
            .ok_or_else(|| {
                "Open-time controls require native EVK4 driver 0.17.0 descriptors.".to_string()
            })?;
        let requested = self
            .requested_reopen_configuration(snapshot)
            .ok_or_else(|| {
                "No clock, external-trigger, or ERC change is staged for reconnect.".to_string()
            })?;
        let changed = configuration::validate_reopen_sensor_configuration(
            &state.requested,
            &requested,
            capabilities,
        )
        .map_err(|error| format!("Invalid camera reopen configuration: {error:?}"))?;
        if !changed {
            return Err("Reopen requires a changed clock, external-trigger, or ERC value.".into());
        }
        state.requested = requested;
        configuration::validate_configuration_state(
            &state,
            Some(state.session_generation),
            None,
            None,
        )
        .map_err(|error| format!("Invalid configuration: {error:?}"))?;
        let expected = (
            state.session_generation,
            state.request_id.saturating_add(1).max(1),
        );
        let requested = state.requested.clone();
        supervisor.submit_camera_reopen_state(state)?;
        self.pending = Some(expected);
        self.pending_configuration = Some(requested);
        self.submitted = None;
        self.submitted_configuration = None;
        self.error = None;
        Ok(())
    }
}

#[derive(Clone, Debug, Default)]
struct DisplayControlsController {
    session_generation: Option<u64>,
    draft: Option<configuration::VisualizationSettings>,
    last_acknowledged: Option<configuration::VisualizationSettings>,
    pending: Option<(u64, u64)>,
    pending_settings: Option<configuration::VisualizationSettings>,
    submitted: Option<(u64, u64)>,
    submitted_settings: Option<configuration::VisualizationSettings>,
    dirty: bool,
    error: Option<String>,
}

impl DisplayControlsController {
    fn sync(&mut self, snapshot: &Snapshot) {
        let Some(state) = snapshot.configuration_state.as_ref() else {
            if self.pending.take().is_some() {
                self.pending_settings = None;
                self.dirty = self.draft != self.last_acknowledged;
                self.error = Some(snapshot.configuration_error.clone().unwrap_or_else(|| {
                    "Capture session ended before the display request status was confirmed.".into()
                }));
            } else if self.submitted.is_some() {
                self.error = Some(
                    snapshot.configuration_error.clone().unwrap_or_else(|| {
                        "Capture session ended while a submitted display request remained unverified; the last acknowledged settings are retained.".into()
                    }),
                );
            }
            return;
        };
        let generation = state.session_generation;
        if self.session_generation != Some(generation) {
            self.session_generation = Some(generation);
            self.draft = Some(state.visualization.clone());
            self.last_acknowledged = Some(state.visualization.clone());
            self.pending = None;
            self.pending_settings = None;
            self.submitted = None;
            self.submitted_settings = None;
            self.dirty = false;
            self.error = None;
        }
        let identity = (generation, state.request_id);
        if let Some(request) = snapshot.pending_configuration_request
            && request == identity
            && self.pending != Some(request)
            && self.submitted != Some(request)
        {
            let previous_request = self
                .pending
                .or(self.submitted)
                .filter(|previous| *previous != request);
            if let Some(previous) = previous_request {
                let previous_settings = self
                    .pending_settings
                    .take()
                    .or_else(|| self.submitted_settings.take());
                self.error = Some(format!(
                    "Display request {} was superseded by request {}; waiting for the newer request.",
                    previous.1, request.1
                ));
                if self.draft.as_ref() == previous_settings.as_ref() {
                    self.draft = Some(state.visualization.clone());
                }
            }
            self.pending = Some(request);
            self.pending_settings = Some(state.visualization.clone());
            self.submitted = None;
            self.submitted_settings = None;
            if self.draft.is_none() {
                self.draft = Some(state.visualization.clone());
            }
            self.dirty = self.draft.as_ref() != Some(&state.visualization);
        }
        let newer_local_request = self.pending.is_some_and(|request| request != identity)
            || self.submitted.is_some_and(|request| request != identity);
        let newer_snapshot_request = snapshot
            .pending_configuration_request
            .is_some_and(|request| request != identity);
        if !newer_local_request && !newer_snapshot_request {
            match state.apply_status {
                wire::ApplyStatus::DriverCallReturned
                    if state.request_id != 0
                        && state.acknowledged_request_id <= state.request_id
                        && self.pending == Some(identity) =>
                {
                    let submitted = self
                        .pending_settings
                        .take()
                        .unwrap_or_else(|| state.visualization.clone());
                    self.pending = None;
                    self.submitted = Some(identity);
                    self.submitted_settings = Some(submitted.clone());
                    if self.draft.is_none() {
                        self.draft = Some(submitted.clone());
                    }
                    self.dirty = self.draft.as_ref() != Some(&submitted);
                    self.error = None;
                }
                wire::ApplyStatus::AppliedUnverified
                | wire::ApplyStatus::VerifiedReadback
                | wire::ApplyStatus::NotRequested
                    if state.request_id != 0
                        && state.acknowledged_request_id == state.request_id =>
                {
                    let requested = if self.pending == Some(identity) {
                        self.pending_settings.take()
                    } else if self.submitted == Some(identity) {
                        self.submitted_settings.take()
                    } else {
                        Some(state.visualization.clone())
                    };
                    if self.pending == Some(identity) {
                        self.pending = None;
                    }
                    if self.submitted == Some(identity) {
                        self.submitted = None;
                        self.submitted_settings = None;
                    }
                    self.last_acknowledged = Some(state.visualization.clone());
                    if requested
                        .as_ref()
                        .is_some_and(|requested| self.draft.as_ref() == Some(requested))
                        || !self.dirty
                    {
                        self.draft = self.last_acknowledged.clone();
                        self.dirty = false;
                    } else {
                        self.dirty = self.draft != self.last_acknowledged;
                    }
                    self.error = None;
                }
                wire::ApplyStatus::Failed | wire::ApplyStatus::Rejected
                    if state.acknowledged_request_id <= state.request_id
                        && (self.pending == Some(identity)
                            || self.submitted == Some(identity)
                            || (self.pending.is_none() && self.submitted.is_none())) =>
                {
                    if self.pending == Some(identity) {
                        self.pending = None;
                        self.pending_settings = None;
                    }
                    if self.submitted == Some(identity) {
                        self.submitted = None;
                        self.submitted_settings = None;
                    }
                    self.dirty = self.draft != self.last_acknowledged;
                    self.error = state
                        .error
                        .clone()
                        .or_else(|| snapshot.configuration_error.clone())
                        .or_else(|| Some(format!("Display request {:?} was rejected.", identity)));
                }
                wire::ApplyStatus::Pending
                    if self.pending == Some(identity)
                        && snapshot.pending_configuration_request != Some(identity)
                        && snapshot.configuration_error.is_some() =>
                {
                    self.pending = None;
                    self.pending_settings = None;
                    self.dirty = self.draft != self.last_acknowledged;
                    self.error = snapshot.configuration_error.clone();
                }
                _ => {}
            }
        }
        if self.pending.is_some() && (snapshot.phase != Phase::Running || snapshot.source.is_none())
        {
            self.pending = None;
            self.pending_settings = None;
            self.dirty = self.draft != self.last_acknowledged;
            self.error = Some(
                snapshot.configuration_error.clone().unwrap_or_else(|| {
                    "Capture session ended before the display request status was confirmed; the last acknowledged settings are retained.".into()
                }),
            );
        }
        if let Some(error) = snapshot.configuration_error.as_ref() {
            self.error = Some(error.clone());
        }
        if !self.dirty && self.pending.is_none() && self.submitted.is_none() {
            self.draft = Some(state.visualization.clone());
            self.last_acknowledged = Some(state.visualization.clone());
        }
    }

    fn pending_for_ui(&self, snapshot: &Snapshot) -> Option<(u64, u64)> {
        self.pending.or(snapshot.pending_configuration_request)
    }

    fn may_submit_after_result(&self, snapshot: &Snapshot) -> bool {
        let Some(request) = self.submitted else {
            return true;
        };
        snapshot.configuration_state.as_ref().is_some_and(|state| {
            (state.session_generation, state.request_id) == request
                && state.request_id != 0
                && state.acknowledged_request_id <= state.request_id
                && state.apply_status == wire::ApplyStatus::DriverCallReturned
        })
    }

    fn stage(&mut self, update: impl FnOnce(&mut configuration::VisualizationSettings)) {
        if let Some(mut draft) = self.draft.clone() {
            update(&mut draft);
            self.dirty = self
                .pending_settings
                .as_ref()
                .or(self.submitted_settings.as_ref())
                .or(self.last_acknowledged.as_ref())
                != Some(&draft);
            self.draft = Some(draft);
            self.error = None;
        }
    }

    fn apply(&mut self, supervisor: &Supervisor, snapshot: &Snapshot) -> Result<(), String> {
        if snapshot.phase != Phase::Running || snapshot.source.is_none() {
            return Err("Display settings require an active capture source.".into());
        }
        if self.submitted.is_some() && !self.may_submit_after_result(snapshot) {
            return Err("A matching display driver-call return is required before submitting another request.".into());
        }
        if self.pending_for_ui(snapshot).is_some() {
            return Err(
                "Wait for the outstanding display submission status before another apply.".into(),
            );
        }
        if !self.dirty {
            return Err("There are no display changes to apply.".into());
        }
        let mut state = snapshot.configuration_state.clone().ok_or_else(|| {
            "Display settings are not available until the worker publishes its configuration."
                .to_string()
        })?;
        state.visualization = self
            .draft
            .clone()
            .ok_or_else(|| "Display settings are unavailable.".to_string())?;
        let expected = (
            state.session_generation,
            state.request_id.saturating_add(1).max(1),
        );
        let requested = state.visualization.clone();
        supervisor.submit_configuration_state(state)?;
        self.pending = Some(expected);
        self.pending_settings = Some(requested);
        self.submitted = None;
        self.submitted_settings = None;
        self.error = None;
        Ok(())
    }

    fn revert(&mut self) -> Result<(), String> {
        let acknowledged = self.last_acknowledged.clone().ok_or_else(|| {
            "No backend-acknowledged display settings are available to revert to.".to_string()
        })?;
        self.dirty = self
            .pending_settings
            .as_ref()
            .or(self.submitted_settings.as_ref())
            .is_some_and(|submitted| submitted != &acknowledged);
        self.draft = Some(acknowledged);
        self.error = None;
        Ok(())
    }
}

fn writes_allowed(snapshot: &Snapshot) -> bool {
    let diagnostics_phase = snapshot
        .diagnostics
        .as_ref()
        .map(|diagnostics| diagnostics.recording.phase);
    source_write_policy(
        snapshot.source,
        &snapshot.phase,
        snapshot.camera_ready,
        recording_phase_for_writes(diagnostics_phase),
    )
}

fn recording_phase_for_writes(
    diagnostics_phase: Option<Option<wire::RecordingPhase>>,
) -> Option<wire::RecordingPhase> {
    diagnostics_phase.flatten()
}

fn source_write_policy(
    source: Option<crate::capture_protocol::Source>,
    phase: &Phase,
    camera_ready: bool,
    recording: Option<wire::RecordingPhase>,
) -> bool {
    source == Some(crate::capture_protocol::Source::Camera)
        && camera_ready
        && *phase == Phase::Running
        && recording == Some(wire::RecordingPhase::Idle)
}

fn bias_bounds(capabilities: &Evk4DeviceCapabilities, id: wire::AttributeId) -> Option<(i16, i16)> {
    let descriptor = capabilities
        .attributes
        .iter()
        .find(|attribute| attribute.id == id)?;
    if !descriptor_live_writable(descriptor)
        || descriptor.bounds.knowledge != wire::ConstraintKnowledge::Known
        || descriptor.bounds.provenance != wire::ConstraintProvenance::DriverDocumentation
        || descriptor.bounds.minimum_provenance != wire::ConstraintProvenance::DriverDocumentation
        || descriptor.bounds.maximum_provenance != wire::ConstraintProvenance::DriverDocumentation
    {
        return None;
    }
    match (&descriptor.bounds.minimum, &descriptor.bounds.maximum) {
        (Some(CapabilityValue::Int16(minimum)), Some(CapabilityValue::Int16(maximum)))
            if minimum >= &0 && maximum <= &i16::from(u8::MAX) && minimum <= maximum =>
        {
            Some((*minimum, *maximum))
        }
        _ => None,
    }
}

fn raw_threshold_descriptor(
    capabilities: &Evk4DeviceCapabilities,
    id: wire::AttributeId,
) -> Option<&AttributeCapabilityDescriptor> {
    let expected_path = match id {
        wire::AttributeId::BiasDiffOn => "biases.diff_on",
        wire::AttributeId::BiasDiffOff => "biases.diff_off",
        _ => return None,
    };
    if capabilities.model != wire::DeviceModel::PropheseeEvk4
        || capabilities.driver_name != "neuromorphic_drivers"
        || capabilities.driver_version != "0.17.0"
    {
        return None;
    }
    let descriptor = capabilities
        .attributes
        .iter()
        .find(|attribute| attribute.id == id)?;
    let bounds = &descriptor.bounds;
    if descriptor.field_path != expected_path
        || descriptor.value_type != wire::AttributeValueType::Int16
        || descriptor.unit != wire::AttributeUnit::Unspecified
        || descriptor.readback_mode != wire::ReadbackMode::ApplicationShadow
        || !descriptor_live_writable(descriptor)
        || bounds.knowledge != wire::ConstraintKnowledge::Known
        || bounds.provenance != wire::ConstraintProvenance::WireType
        || bounds.minimum_provenance != wire::ConstraintProvenance::WireType
        || bounds.maximum_provenance != wire::ConstraintProvenance::WireType
        || bounds.tuple_length != 0
    {
        return None;
    }
    match (&bounds.minimum, &bounds.maximum) {
        (Some(CapabilityValue::Int16(minimum)), Some(CapabilityValue::Int16(maximum)))
            if *minimum == 0 && *maximum == i16::from(u8::MAX) =>
        {
            Some(descriptor)
        }
        _ => None,
    }
}

fn parse_raw_threshold_code(text: &str) -> Result<i16, String> {
    let value = text
        .trim()
        .parse::<i16>()
        .map_err(|_| "Enter an unsigned 8-bit raw register code from 0 to 255.".to_string())?;
    if !(0..=i16::from(u8::MAX)).contains(&value) {
        return Err("Enter an unsigned 8-bit raw register code from 0 to 255.".into());
    }
    Ok(value)
}

fn descriptor_live_writable(descriptor: &AttributeCapabilityDescriptor) -> bool {
    descriptor.writable && descriptor.change_mode == wire::ChangeMode::LiveUpdate
}

fn descriptor_control_status(
    descriptor: Option<&AttributeCapabilityDescriptor>,
    sensor_writes_allowed: bool,
) -> String {
    let Some(descriptor) = descriptor else {
        return "Unsupported: the device did not publish this attribute".into();
    };
    if descriptor.change_mode == wire::ChangeMode::ReopenRequired {
        return "Requires reopening the camera; read-only in this session".into();
    }
    if !descriptor.writable || descriptor.change_mode == wire::ChangeMode::ReadOnly {
        return "Read-only per device capability descriptor".into();
    }
    if descriptor.change_mode == wire::ChangeMode::Unknown {
        return "Change mode unknown; editing disabled".into();
    }
    if !sensor_writes_allowed {
        return "Locked until a live camera is active and recording is confirmed idle".into();
    }
    "Live update advertised; edits remain a draft until submitted.".into()
}

fn bias_control_status(
    id: wire::AttributeId,
    descriptor: Option<&AttributeCapabilityDescriptor>,
    bounds: Option<(i16, i16)>,
    sensor_writes_allowed: bool,
) -> String {
    if id == wire::AttributeId::BiasDiff {
        return "Shared threshold reference; not editable in this control surface".into();
    }
    let Some(descriptor) = descriptor else {
        return descriptor_control_status(None, sensor_writes_allowed);
    };
    let access = descriptor_control_status(Some(descriptor), sensor_writes_allowed);
    if access != "Live update advertised; edits remain a draft until submitted." {
        return access;
    }
    if descriptor.bounds.knowledge != wire::ConstraintKnowledge::Known {
        return "Device-reported safe bounds unknown; read-only".into();
    }
    if descriptor.bounds.provenance != wire::ConstraintProvenance::DriverDocumentation
        || descriptor.bounds.minimum_provenance != wire::ConstraintProvenance::DriverDocumentation
        || descriptor.bounds.maximum_provenance != wire::ConstraintProvenance::DriverDocumentation
    {
        return "No verified native-driver safe bounds; read-only".into();
    }
    let Some((minimum, maximum)) = bounds else {
        return "Reported bounds do not fit the raw unsigned 8-bit register; read-only".into();
    };
    format!(
        "Verified native-driver range {minimum}–{maximum} raw register codes; not calibrated contrast"
    )
}

fn is_bias_attribute(id: wire::AttributeId) -> bool {
    matches!(
        id,
        wire::AttributeId::BiasPr
            | wire::AttributeId::BiasFo
            | wire::AttributeId::BiasHpf
            | wire::AttributeId::BiasDiffOn
            | wire::AttributeId::BiasDiff
            | wire::AttributeId::BiasDiffOff
            | wire::AttributeId::BiasInv
            | wire::AttributeId::BiasRefr
            | wire::AttributeId::BiasReqpuy
            | wire::AttributeId::BiasReqpux
            | wire::AttributeId::BiasSendreqpdy
            | wire::AttributeId::BiasUnknown1
            | wire::AttributeId::BiasUnknown2
    )
}

fn requires_reopen(id: wire::AttributeId) -> bool {
    matches!(
        id,
        wire::AttributeId::RateLimiter
            | wire::AttributeId::EnableExternalTrigger
            | wire::AttributeId::Clock
    )
}

fn set_open_time_fields(
    target: &mut DeviceSensorConfiguration,
    source: &DeviceSensorConfiguration,
) {
    target.enable_external_trigger = source.enable_external_trigger;
    target.clock = source.clock;
    target.rate_limiter = source.rate_limiter.clone();
}

fn native_reopen_descriptor(
    capabilities: &Evk4DeviceCapabilities,
    id: wire::AttributeId,
) -> Option<&AttributeCapabilityDescriptor> {
    if capabilities.model != wire::DeviceModel::PropheseeEvk4
        || capabilities.driver_name != "neuromorphic_drivers"
        || capabilities.driver_version != "0.17.0"
    {
        return None;
    }
    let (field_path, value_type) = match id {
        wire::AttributeId::EnableExternalTrigger => {
            ("enable_external_trigger", wire::AttributeValueType::Boolean)
        }
        wire::AttributeId::Clock => ("clock", wire::AttributeValueType::Clock),
        wire::AttributeId::RateLimiter => ("rate_limiter", wire::AttributeValueType::RateLimiter),
        _ => return None,
    };
    capabilities.attributes.iter().find(|attribute| {
        attribute.id == id
            && attribute.field_path == field_path
            && attribute.value_type == value_type
            && attribute.writable
            && attribute.change_mode == wire::ChangeMode::ReopenRequired
            && attribute.readback_mode == wire::ReadbackMode::ApplicationShadow
    })
}

fn native_reopen_profile_available(capabilities: &Evk4DeviceCapabilities) -> bool {
    [
        wire::AttributeId::EnableExternalTrigger,
        wire::AttributeId::Clock,
        wire::AttributeId::RateLimiter,
    ]
    .into_iter()
    .all(|id| native_reopen_descriptor(capabilities, id).is_some())
}

fn has_driver_default(capabilities: &Evk4DeviceCapabilities, id: wire::AttributeId) -> bool {
    if is_bias_attribute(id) || requires_reopen(id) {
        return false;
    }
    capabilities.attributes.iter().any(|attribute| {
        attribute.id == id
            && descriptor_live_writable(attribute)
            && matches!(
                attribute.default_provenance,
                wire::DefaultProvenance::DriverFactory
                    | wire::DefaultProvenance::DriverCompiledConfiguration
            )
            && if attribute.default_is_absent {
                id == wire::AttributeId::RateLimiter
            } else {
                attribute.default_value.is_some()
            }
    })
}

fn set_bias_value(
    configuration: &mut DeviceSensorConfiguration,
    id: wire::AttributeId,
    value: i16,
) -> Result<(), String> {
    match id {
        wire::AttributeId::BiasPr => configuration.biases.pr = value,
        wire::AttributeId::BiasFo => configuration.biases.fo = value,
        wire::AttributeId::BiasHpf => configuration.biases.hpf = value,
        wire::AttributeId::BiasDiffOn => configuration.biases.diff_on = value,
        wire::AttributeId::BiasDiff => configuration.biases.diff = value,
        wire::AttributeId::BiasDiffOff => configuration.biases.diff_off = value,
        wire::AttributeId::BiasInv => configuration.biases.inv = value,
        wire::AttributeId::BiasRefr => configuration.biases.refr = value,
        wire::AttributeId::BiasReqpuy => configuration.biases.reqpuy = value,
        wire::AttributeId::BiasReqpux => configuration.biases.reqpux = value,
        wire::AttributeId::BiasSendreqpdy => configuration.biases.sendreqpdy = value,
        wire::AttributeId::BiasUnknown1 => configuration.biases.unknown_1 = value,
        wire::AttributeId::BiasUnknown2 => configuration.biases.unknown_2 = value,
        _ => return Err("Unsupported bias attribute.".into()),
    }
    Ok(())
}

fn bias_value(configuration: &DeviceSensorConfiguration, id: wire::AttributeId) -> Option<i16> {
    Some(match id {
        wire::AttributeId::BiasPr => configuration.biases.pr,
        wire::AttributeId::BiasFo => configuration.biases.fo,
        wire::AttributeId::BiasHpf => configuration.biases.hpf,
        wire::AttributeId::BiasDiffOn => configuration.biases.diff_on,
        wire::AttributeId::BiasDiff => configuration.biases.diff,
        wire::AttributeId::BiasDiffOff => configuration.biases.diff_off,
        wire::AttributeId::BiasInv => configuration.biases.inv,
        wire::AttributeId::BiasRefr => configuration.biases.refr,
        wire::AttributeId::BiasReqpuy => configuration.biases.reqpuy,
        wire::AttributeId::BiasReqpux => configuration.biases.reqpux,
        wire::AttributeId::BiasSendreqpdy => configuration.biases.sendreqpdy,
        wire::AttributeId::BiasUnknown1 => configuration.biases.unknown_1,
        wire::AttributeId::BiasUnknown2 => configuration.biases.unknown_2,
        _ => return None,
    })
}

fn format_bias_draft(value: Option<i16>) -> String {
    match value {
        Some(value) if (0..=i16::from(u8::MAX)).contains(&value) => {
            format!("{value} (raw 0x{value:02X})")
        }
        Some(value) => format!("{value} (not representable by the unsigned 8-bit driver field)"),
        None => "Unavailable".into(),
    }
}

fn bias_semantics(id: wire::AttributeId) -> &'static str {
    match id {
        wire::AttributeId::BiasDiffOn => {
            "ON contrast-threshold bias; raw code is not a contrast percentage."
        }
        wire::AttributeId::BiasDiffOff => {
            "OFF contrast-threshold bias; raw code is not a contrast percentage."
        }
        wire::AttributeId::BiasFo => "Low-pass bandwidth bias; direction depends on sensor model.",
        wire::AttributeId::BiasHpf => {
            "High-pass response bias; units and tuning direction are model-specific."
        }
        wire::AttributeId::BiasRefr => {
            "Refractory/dead-time register; the raw code is not microseconds."
        }
        wire::AttributeId::BiasDiff => {
            "Shared threshold reference; SDK guidance recommends leaving it unchanged."
        }
        _ if is_bias_attribute(id) => {
            "Raw driver register name; a user-facing meaning is not verified."
        }
        _ => "Unsupported bias attribute.",
    }
}

fn parse_mask_words(text: &str, expected_length: usize) -> Result<Vec<u64>, String> {
    if text.len() > 512 {
        return Err("Mask editor is limited to 512 characters.".into());
    }
    let words = text
        .split(',')
        .map(|part| {
            part.trim()
                .parse::<u64>()
                .map_err(|_| "Enter comma-separated unsigned 64-bit mask words.".to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    if words.len() != expected_length {
        return Err(format!(
            "Mask requires exactly {expected_length} words; received {}.",
            words.len()
        ));
    }
    Ok(words)
}

fn default_configuration_from_descriptors(
    capabilities: &Evk4DeviceCapabilities,
) -> DeviceSensorConfiguration {
    let mut configuration = DeviceSensorConfiguration::default();
    for descriptor in &capabilities.attributes {
        if descriptor.id == wire::AttributeId::RateLimiter && descriptor.default_is_absent {
            configuration.rate_limiter = None;
            continue;
        }
        if descriptor.default_is_absent {
            continue;
        }
        let Some(value) = descriptor.default_value.as_ref() else {
            continue;
        };
        match (descriptor.id, value) {
            (wire::AttributeId::BiasPr, CapabilityValue::Int16(value)) => {
                configuration.biases.pr = *value
            }
            (wire::AttributeId::BiasFo, CapabilityValue::Int16(value)) => {
                configuration.biases.fo = *value
            }
            (wire::AttributeId::BiasHpf, CapabilityValue::Int16(value)) => {
                configuration.biases.hpf = *value
            }
            (wire::AttributeId::BiasDiffOn, CapabilityValue::Int16(value)) => {
                configuration.biases.diff_on = *value
            }
            (wire::AttributeId::BiasDiff, CapabilityValue::Int16(value)) => {
                configuration.biases.diff = *value
            }
            (wire::AttributeId::BiasDiffOff, CapabilityValue::Int16(value)) => {
                configuration.biases.diff_off = *value
            }
            (wire::AttributeId::BiasInv, CapabilityValue::Int16(value)) => {
                configuration.biases.inv = *value
            }
            (wire::AttributeId::BiasRefr, CapabilityValue::Int16(value)) => {
                configuration.biases.refr = *value
            }
            (wire::AttributeId::BiasReqpuy, CapabilityValue::Int16(value)) => {
                configuration.biases.reqpuy = *value
            }
            (wire::AttributeId::BiasReqpux, CapabilityValue::Int16(value)) => {
                configuration.biases.reqpux = *value
            }
            (wire::AttributeId::BiasSendreqpdy, CapabilityValue::Int16(value)) => {
                configuration.biases.sendreqpdy = *value
            }
            (wire::AttributeId::BiasUnknown1, CapabilityValue::Int16(value)) => {
                configuration.biases.unknown_1 = *value
            }
            (wire::AttributeId::BiasUnknown2, CapabilityValue::Int16(value)) => {
                configuration.biases.unknown_2 = *value
            }
            (wire::AttributeId::XMask, CapabilityValue::UInt64Vector(value)) => {
                configuration.x_mask = value.clone()
            }
            (wire::AttributeId::YMask, CapabilityValue::UInt64Vector(value)) => {
                configuration.y_mask = value.clone()
            }
            (wire::AttributeId::PixelMask, CapabilityValue::UInt64Vector(value)) => {
                configuration.pixel_mask = value.clone()
            }
            (wire::AttributeId::MaskIntersectionOnly, CapabilityValue::Boolean(value)) => {
                configuration.mask_intersection_only = *value
            }
            (wire::AttributeId::EnableExternalTrigger, CapabilityValue::Boolean(value)) => {
                configuration.enable_external_trigger = *value
            }
            (wire::AttributeId::EnableOutput, CapabilityValue::Boolean(value)) => {
                configuration.enable_output = *value
            }
            (wire::AttributeId::Clock, CapabilityValue::Clock(value)) => {
                configuration.clock = *value
            }
            (wire::AttributeId::RateLimiter, CapabilityValue::RateLimiter(value)) => {
                configuration.rate_limiter = Some(value.clone())
            }
            _ => {}
        }
    }
    configuration
}

fn format_descriptor_default(descriptor: &AttributeCapabilityDescriptor) -> String {
    if descriptor.default_is_absent {
        "None (descriptor says default is absent)".into()
    } else if let Some(value) = descriptor.default_value.as_ref() {
        format!("{value:?} · {:?}", descriptor.default_provenance)
    } else {
        format!("No value supplied · {:?}", descriptor.default_provenance)
    }
}

fn transport_value(
    transport: &configuration::TransportOptions,
    id: wire::AttributeId,
) -> Option<String> {
    Some(match id {
        wire::AttributeId::RingBufferLength => transport.ring.buffer_length.to_string(),
        wire::AttributeId::RingLength => transport.ring.ring_length.to_string(),
        wire::AttributeId::ParallelSubmissions => transport.ring.parallel_submissions.to_string(),
        wire::AttributeId::IteratorMaximumRawPackets => {
            transport.iterator_maximum_raw_packets.to_string()
        }
        wire::AttributeId::IteratorTimeout => transport
            .iterator_timeout_seconds
            .map(|seconds| format!("{seconds} s"))
            .unwrap_or_else(|| "None".into()),
        wire::AttributeId::RawPackets => transport.raw.to_string(),
        wire::AttributeId::SerialSelector => transport
            .serial_selector
            .clone()
            .unwrap_or_else(|| "None".into()),
        wire::AttributeId::AddressSelector => transport
            .address_selector
            .clone()
            .unwrap_or_else(|| "None".into()),
        _ => return None,
    })
}

pub struct DeviceControlsWindow {
    supervisor: Supervisor,
    controller: DeviceControlsController,
    display_controller: DisplayControlsController,
    focus_handle: FocusHandle,
    edit_target: Option<EditTarget>,
    edit_buffer: String,
    edit_pristine: bool,
    message: String,
    show_expert_raw_thresholds: bool,
    edit_is_expert_raw_threshold: bool,
    show_advanced_biases: bool,
    _snapshot_subscription: SnapshotSubscription,
    _snapshot_task: gpui::Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl DeviceControlsWindow {
    pub fn new(supervisor: Supervisor, window: &mut Window, cx: &mut Context<Self>) -> Self {
        window.set_rem_size(px(16.));
        let appearance = cx.observe_window_appearance(window, |_, _, cx| cx.notify());
        let bounds = cx.observe_window_bounds(window, |_, _, cx| cx.notify());
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        let snapshot_subscription = supervisor.subscribe();
        let snapshot_task = crate::spawn_snapshot_updates(
            cx,
            supervisor.clone(),
            snapshot_subscription.clone(),
            |this, snapshot, cx| {
                this.controller.sync(snapshot);
                this.display_controller.sync(snapshot);
                cx.notify();
            },
        );
        Self {
            supervisor,
            controller: DeviceControlsController::default(),
            display_controller: DisplayControlsController::default(),
            focus_handle,
            edit_target: None,
            edit_buffer: String::new(),
            edit_pristine: false,
            message: "Camera settings require a live supported device and idle recording. Expert raw threshold entry is opt-in and does not establish a sensor-safe range.".into(),
            show_expert_raw_thresholds: false,
            edit_is_expert_raw_threshold: false,
            show_advanced_biases: false,
            _snapshot_subscription: snapshot_subscription,
            _snapshot_task: snapshot_task,
            _subscriptions: vec![appearance, bounds],
        }
    }

    fn begin_edit(&mut self, target: EditTarget, window: &mut Window, cx: &mut Context<Self>) {
        let Some(configuration) = self.controller.configuration() else {
            return;
        };
        self.edit_target = Some(target);
        self.edit_is_expert_raw_threshold = matches!(target, EditTarget::Bias(id)
            if self.show_expert_raw_thresholds
                && self.supervisor.snapshot().device_capabilities.as_ref()
                    .is_some_and(|capabilities| raw_threshold_descriptor(capabilities, id).is_some())
                && self.supervisor.snapshot().device_capabilities.as_ref()
                    .and_then(|capabilities| bias_bounds(capabilities, id))
                    .is_none());
        self.edit_buffer = match target {
            EditTarget::Bias(id) => bias_value(configuration, id)
                .map(|value| value.to_string())
                .unwrap_or_default(),
            EditTarget::XMask => configuration
                .x_mask
                .iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(", "),
            EditTarget::YMask => configuration
                .y_mask
                .iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(", "),
            EditTarget::PixelMask => configuration
                .pixel_mask
                .iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(", "),
            EditTarget::RatePeriod => configuration
                .rate_limiter
                .as_ref()
                .map(|value| value.reference_period_us.to_string())
                .unwrap_or_default(),
            EditTarget::RateMaximum => configuration
                .rate_limiter
                .as_ref()
                .map(|value| value.maximum_events_per_period.to_string())
                .unwrap_or_default(),
        };
        self.edit_pristine = true;
        self.focus_handle.focus(window, cx);
        self.message = "Type a value; press Return to validate and keep it in the draft. Paste is available beside the active editor.".into();
        cx.notify();
    }

    fn paste_edit(&mut self, cx: &mut Context<Self>) {
        if self.edit_target.is_none() {
            return;
        }
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            let text = text.replace(['\n', '\r'], " ");
            if self.edit_pristine {
                self.edit_buffer.clear();
                self.edit_pristine = false;
            }
            if self.edit_buffer.len().saturating_add(text.len()) <= 512 {
                self.edit_buffer.push_str(&text);
                self.message =
                    "Pasted into the active draft editor; press Return to validate.".into();
            } else {
                self.message = "Editor limit is 512 bytes.".into();
            }
            cx.notify();
        }
    }

    fn on_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        if key == "tab" {
            if event.keystroke.modifiers.shift {
                window.focus_prev(cx);
            } else {
                window.focus_next(cx);
            }
            return;
        }
        if !self.focus_handle.contains_focused(window, cx) || self.edit_target.is_none() {
            return;
        }
        match key {
            "enter" => self.commit_edit(cx),
            "backspace" => {
                if self.edit_pristine {
                    self.edit_buffer.clear();
                    self.edit_pristine = false;
                } else {
                    self.edit_buffer.pop();
                }
                cx.notify();
            }
            "escape" => {
                self.edit_target = None;
                self.edit_is_expert_raw_threshold = false;
                self.message = "Draft editor cancelled.".into();
                cx.notify();
            }
            _ if key.len() == 1
                && key.chars().all(|character| {
                    character.is_ascii_digit() || matches!(character, '-' | ',' | ' ')
                }) =>
            {
                if self.edit_pristine {
                    self.edit_buffer.clear();
                    self.edit_pristine = false;
                }
                if self.edit_buffer.len() < 512 {
                    self.edit_buffer.push_str(key);
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    fn commit_edit(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.edit_target else {
            return;
        };
        let snapshot = self.supervisor.snapshot();
        if !writes_allowed(&snapshot) {
            self.message =
                "Sensor writes are locked by the active source or live recording state.".into();
            cx.notify();
            return;
        }
        let result = match target {
            EditTarget::Bias(id) if self.edit_is_expert_raw_threshold => {
                parse_raw_threshold_code(&self.edit_buffer).and_then(|value| {
                    self.controller
                        .set_expert_raw_threshold(&snapshot, id, value)
                })
            }
            EditTarget::Bias(id) => self
                .edit_buffer
                .trim()
                .parse::<i16>()
                .map_err(|_| "Enter an integer bias value.".to_string())
                .and_then(|value| {
                    snapshot
                        .device_capabilities
                        .as_ref()
                        .ok_or_else(|| "Device descriptors are unavailable.".to_string())
                        .and_then(|caps| self.controller.set_bias(id, value, caps))
                }),
            EditTarget::XMask | EditTarget::YMask | EditTarget::PixelMask => {
                self.controller.set_mask(target, &self.edit_buffer)
            }
            EditTarget::RatePeriod => self
                .edit_buffer
                .trim()
                .parse::<u16>()
                .map_err(|_| "Enter a 1–200 microsecond reference period.".to_string())
                .and_then(|period| {
                    if !(1..=200).contains(&period) {
                        return Err("Reference period must be 1–200 microseconds.".into());
                    }
                    let maximum = self
                        .controller
                        .configuration()
                        .and_then(|configuration| configuration.rate_limiter.as_ref())
                        .map(|value| value.maximum_events_per_period)
                        .unwrap_or(1);
                    self.controller.update(|configuration| {
                        configuration.rate_limiter = Some(RateLimiter {
                            reference_period_us: period,
                            maximum_events_per_period: maximum,
                        })
                    })
                }),
            EditTarget::RateMaximum => self
                .edit_buffer
                .trim()
                .parse::<u32>()
                .map_err(|_| "Enter an ERC event limit from 0 to 4,194,303.".to_string())
                .and_then(|maximum| {
                    if maximum > ((1u32 << 22) - 1) {
                        return Err(
                            "ERC event limit must fit the native 22-bit register (0–4,194,303)."
                                .into(),
                        );
                    }
                    let period = self
                        .controller
                        .configuration()
                        .and_then(|configuration| configuration.rate_limiter.as_ref())
                        .map(|value| value.reference_period_us)
                        .unwrap_or(1);
                    self.controller.update(|configuration| {
                        configuration.rate_limiter = Some(RateLimiter {
                            reference_period_us: period,
                            maximum_events_per_period: maximum,
                        })
                    })
                }),
        };
        match result {
            Ok(()) => {
                self.message = "Draft updated. Apply submits the full typed configuration; a driver-call return is not evidence of hardware application or readback.".into();
                self.edit_target = None;
                self.edit_is_expert_raw_threshold = false;
            }
            Err(error) => self.message = error,
        }
        cx.notify();
    }

    fn change(
        &mut self,
        cx: &mut Context<Self>,
        update: impl FnOnce(&mut DeviceSensorConfiguration),
    ) {
        if let Err(error) = self
            .controller
            .update_when_writable(&self.supervisor.snapshot(), update)
        {
            self.message = error;
        } else {
            self.message = "Draft updated; not applied to the camera.".into();
        }
        cx.notify();
    }

    fn apply(&mut self, cx: &mut Context<Self>) {
        let snapshot = self.supervisor.snapshot();
        match self.controller.apply(&self.supervisor, &snapshot) {
            Ok(()) => {
                self.message = "Live sensor changes submitted; waiting for the matching driver-call return. Open-time settings remain staged. Application and device readback are not verified.".into()
            }
            Err(error) => self.message = error,
        }
        cx.notify();
    }

    fn apply_reopen(&mut self, cx: &mut Context<Self>) {
        let snapshot = self.supervisor.snapshot();
        match self.controller.apply_reopen(&self.supervisor, &snapshot) {
            Ok(()) => {
                self.message = "Open-time settings submitted through the camera-reopen route; waiting for a fresh ready state from the same camera. Application and readback remain unverified.".into()
            }
            Err(error) => self.message = error,
        }
        cx.notify();
    }

    fn revert(&mut self, cx: &mut Context<Self>) {
        match self.controller.revert() {
            Ok(()) => self.message = "Draft restored from the last backend-acknowledged configuration shadow; device readback is unavailable.".into(),
            Err(error) => self.message = error,
        }
        self.edit_target = None;
        self.edit_is_expert_raw_threshold = false;
        cx.notify();
    }
}

impl Render for DeviceControlsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let snapshot = self.supervisor.snapshot();
        self.controller.sync(&snapshot);
        self.display_controller.sync(&snapshot);
        let palette = crate::ui_design::Palette::for_appearance(window.appearance());
        let wide = crate::ui_design::is_wide(window.viewport_size().width.into());
        let capabilities = snapshot.device_capabilities.as_ref();
        let configuration = self.controller.configuration().cloned();
        let writable = writes_allowed(&snapshot);
        let pending = self.controller.pending_for_ui(&snapshot);
        let can_edit_open_time = writable
            && pending.is_none()
            && !snapshot.pending_camera_reopen
            && self.controller.may_submit_after_result(&snapshot)
            && capabilities.is_some_and(native_reopen_profile_available);
        let descriptor = |id| {
            capabilities
                .and_then(|caps| caps.attributes.iter().find(|attribute| attribute.id == id))
        };

        let mut threshold_bias_rows = Vec::new();
        let mut advanced_bias_rows = Vec::new();
        for (id, label) in BIAS_FIELDS {
            let current = configuration
                .as_ref()
                .and_then(|value| bias_value(value, id));
            let current = format_bias_draft(current);
            let bounds = capabilities.and_then(|caps| bias_bounds(caps, id));
            let raw_threshold_available =
                capabilities.is_some_and(|caps| raw_threshold_descriptor(caps, id).is_some());
            let raw_threshold_edit =
                self.show_expert_raw_thresholds && raw_threshold_available && bounds.is_none();
            let can_edit = id != wire::AttributeId::BiasDiff
                && writable
                && (bounds.is_some() || raw_threshold_edit)
                && configuration.is_some();
            let shown = if self.edit_target == Some(EditTarget::Bias(id)) {
                self.edit_buffer.clone()
            } else {
                current.clone()
            };
            let target = EditTarget::Bias(id);
            let mut row = div()
                .id(ElementId::Name(format!("dc-bias-{}", id.0).into()))
                .tab_index(0)
                .tab_stop(can_edit)
                .role(if self.edit_target == Some(target) {
                    gpui::Role::TextInput
                } else if can_edit {
                    gpui::Role::Button
                } else {
                    gpui::Role::Label
                })
                .aria_label(format!(
                    "{label} {}",
                    if raw_threshold_edit {
                        "expert raw register code editor"
                    } else if can_edit {
                        "editable raw bias register"
                    } else {
                        "read-only raw bias register"
                    }
                ))
                .aria_value(shown.clone())
                .when(can_edit && self.edit_target != Some(target), |row| {
                    row.aria_keyshortcuts("Enter Space")
                })
                .focus_visible(|style| style.border_color(rgb(palette.accent)))
                .w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .py_1()
                .child(div().w(px(150.)).child(label))
                .child(
                    div()
                        .min_w(px(120.))
                        .flex_1()
                        .px_2()
                        .py_1()
                        .border_1()
                        .border_color(rgb(if self.edit_target == Some(target) {
                            palette.accent
                        } else {
                            palette.border
                        }))
                        .bg(rgb(palette.inset))
                        .child(shown),
                )
                .child(
                    div()
                        .text_color(rgb(palette.secondary))
                        .child(if raw_threshold_edit {
                            "Expert raw code 0–255; representation only, not a sensor-qualified safe range."
                                .to_string()
                        } else {
                            bias_control_status(id, descriptor(id), bounds, writable)
                        }),
                )
                .child(
                    div()
                        .text_color(rgb(palette.secondary))
                        .child(bias_semantics(id)),
                );
            row = bind_control_activation(
                row,
                can_edit && self.edit_target != Some(target),
                cx.listener(move |this, _, window, cx| {
                    if can_edit && this.edit_target != Some(target) {
                        this.begin_edit(target, window, cx);
                    }
                }),
            );
            if self.edit_target == Some(target) {
                row = row.child(action_button(
                    format!("dc-paste-bias-{}", id.0),
                    "Paste",
                    palette,
                    cx.listener(|this, _, _, cx| this.paste_edit(cx)),
                    true,
                ));
            }
            if matches!(
                id,
                wire::AttributeId::BiasDiffOn | wire::AttributeId::BiasDiffOff
            ) {
                threshold_bias_rows.push(row);
            } else {
                advanced_bias_rows.push(row);
            }
        }

        let mask_row =
            |id: &'static str,
             label: &'static str,
             target: EditTarget,
             words: Option<&Vec<u64>>,
             this: &DeviceControlsWindow,
             cx: &mut Context<Self>,
             palette: crate::ui_design::Palette,
             writable: bool,
             attribute: Option<&AttributeCapabilityDescriptor>| {
                let text = if this.edit_target == Some(target) {
                    this.edit_buffer.clone()
                } else {
                    words
                        .map(|values| {
                            values
                                .iter()
                                .map(u64::to_string)
                                .collect::<Vec<_>>()
                                .join(", ")
                        })
                        .unwrap_or_else(|| "Unavailable".into())
                };
                let can_edit =
                    writable && attribute.is_some_and(descriptor_live_writable) && words.is_some();
                let control_status = if words.is_some() {
                    descriptor_control_status(attribute, writable)
                } else {
                    "Camera configuration is unavailable".into()
                };
                let mut row = div()
                .id(id)
                .tab_index(0)
                .tab_stop(can_edit)
                .role(if this.edit_target == Some(target) {
                    gpui::Role::TextInput
                } else {
                    gpui::Role::Button
                })
                .aria_label(format!("Edit {label}"))
                .when(can_edit && this.edit_target != Some(target), |row| {
                    row.aria_keyshortcuts("Enter Space")
                })
                .focus_visible(|style| style.border_color(rgb(palette.accent)))
                .w_full()
                .flex()
                .flex_col()
                .gap_1()
                .py_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().w(px(150.)).child(label))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .px_2()
                                .py_1()
                                .border_1()
                                .border_color(rgb(if this.edit_target == Some(target) {
                                    palette.accent
                                } else {
                                    palette.border
                                }))
                                .bg(rgb(palette.inset))
                                .overflow_hidden()
                                .child(text),
                        ),
                )
                .child(div().text_color(rgb(palette.secondary)).child(format!(
                    "Canonical vector length: {} unsigned 64-bit words; max editor size 512 bytes.",
                    match target {
                        EditTarget::XMask => 20,
                        EditTarget::YMask => 12,
                        _ => 21,
                    }
                )))
                .child(div().text_color(rgb(palette.secondary)).child(control_status))
                ;
                row = bind_control_activation(
                    row,
                    can_edit && self.edit_target != Some(target),
                    cx.listener(move |this, _, window, cx| {
                        if can_edit && this.edit_target != Some(target) {
                            this.begin_edit(target, window, cx);
                        }
                    }),
                );
                if this.edit_target == Some(target) {
                    row = row.child(action_button(
                        format!("{id}-paste"),
                        "Paste",
                        palette,
                        cx.listener(|this, _, _, cx| this.paste_edit(cx)),
                        true,
                    ));
                }
                row
            };

        let raw_thresholds_available = capabilities.is_some_and(|capabilities| {
            raw_threshold_descriptor(capabilities, wire::AttributeId::BiasDiffOn).is_some()
                || raw_threshold_descriptor(capabilities, wire::AttributeId::BiasDiffOff).is_some()
        });
        let mut bias_group = card("ON/OFF thresholds · EVK4", palette).child(
            div().text_color(rgb(palette.secondary)).child(
                "The main controls are diff_on and diff_off. The pinned native driver represents each as an unsigned raw register code; that representation is not a sensor-qualified safe range or a contrast percentage. Driver-documented safe bounds remain the normal edit path. Expert raw entry is separate, opt-in, numeric only, and still requires the camera live with recording confirmed idle. A returned driver call is submitted, not verified applied or read back.",
            ),
        );
        if raw_thresholds_available {
            let raw_threshold_label = if self.show_expert_raw_thresholds {
                "Disable expert raw threshold entry"
            } else {
                "Enable expert raw threshold entry"
            };
            bias_group = bias_group.child(action_button(
                "dc-expert-raw-thresholds",
                raw_threshold_label,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.show_expert_raw_thresholds = !this.show_expert_raw_thresholds;
                    if !this.show_expert_raw_thresholds && this.edit_is_expert_raw_threshold {
                        this.edit_target = None;
                        this.edit_is_expert_raw_threshold = false;
                        this.message = "Expert raw threshold editor closed; the uncommitted value was discarded.".into();
                    }
                    cx.notify();
                }),
                true,
            ));
            if self.show_expert_raw_thresholds {
                bias_group = bias_group.child(div().text_color(rgb(palette.secondary)).child(
                    "Enter 0–255 as a raw u8 code only. This is a wire-representation limit, not a sensor-safe operating range; no slider is provided.",
                ));
            }
        } else {
            bias_group = bias_group.child(div().text_color(rgb(palette.secondary)).child(
                "Expert raw entry is unavailable: this backend descriptor does not publish the native driver’s 0–255 storage representation separately from operating-safe bounds.",
            ));
        }
        for row in threshold_bias_rows {
            bias_group = bias_group.child(row);
        }
        let advanced_label = if self.show_advanced_biases {
            "Hide advanced bias registers"
        } else {
            "Show advanced bias registers"
        };
        let advanced_disclosure = bind_control_activation(
            div()
                .id("dc-advanced-biases-disclosure")
                .tab_index(0)
                .tab_stop(true)
                .role(gpui::Role::Button)
                .aria_label(advanced_label)
                .aria_expanded(self.show_advanced_biases)
                .aria_keyshortcuts("Enter Space")
                .focus_visible(|style| style.border_color(rgb(palette.accent)))
                .min_h(px(38.))
                .px_3()
                .py_2()
                .border_1()
                .border_color(rgb(palette.border))
                .rounded_md()
                .bg(rgb(palette.inset))
                .child(format!(
                    "{} {advanced_label}",
                    if self.show_advanced_biases {
                        "▾"
                    } else {
                        "▸"
                    }
                )),
            true,
            cx.listener(|this, _, _, cx| {
                this.show_advanced_biases = !this.show_advanced_biases;
                cx.notify();
            }),
        );
        bias_group = bias_group.child(advanced_disclosure);
        if self.show_advanced_biases {
            bias_group = bias_group.child(div().text_color(rgb(palette.secondary)).child(
                "Advanced/reserved raw register names have no verified user-facing meaning or safe range. They remain read-only; no EVK3 translation is inferred.",
            ));
            for row in advanced_bias_rows {
                bias_group = bias_group.child(row);
            }
        }

        let masks_group = card("Sensor masks", palette).child(div().text_color(rgb(palette.secondary)).child(
            "X/Y and EVK4 pixel masks use fixed bit-word vectors, not rectangle ROI. EVK3 hardware settings are read-only in this backend.",
        ));
        let masks_group = masks_group
            .child(mask_row(
                "dc-x-mask",
                "X mask",
                EditTarget::XMask,
                configuration.as_ref().map(|value| &value.x_mask),
                self,
                cx,
                palette,
                writable,
                descriptor(wire::AttributeId::XMask),
            ))
            .child(mask_row(
                "dc-y-mask",
                "Y mask",
                EditTarget::YMask,
                configuration.as_ref().map(|value| &value.y_mask),
                self,
                cx,
                palette,
                writable,
                descriptor(wire::AttributeId::YMask),
            ))
            .child(mask_row(
                "dc-pixel-mask",
                "Pixel mask",
                EditTarget::PixelMask,
                configuration.as_ref().map(|value| &value.pixel_mask),
                self,
                cx,
                palette,
                writable,
                descriptor(wire::AttributeId::PixelMask),
            ));

        let mut flags = card("Live sensor configuration", palette);
        let mut open_time = card("Apply and reconnect", palette).child(
            div().text_color(rgb(palette.secondary)).child(
                "Clock, external trigger and ERC are open-time only. Apply and reconnect stages these exact values, closes and reopens the same EVK4 serial, and accepts only the fresh session. A returned open is not sensor readback. A stuck SDK open is bounded by the parent stop/reap deadline; this is not a hardware-qualified open timeout.",
            ),
        );
        let reopen_availability = if !capabilities.is_some_and(native_reopen_profile_available) {
            Some("Open-time editors require the native EVK4 neuromorphic_drivers 0.17.0 profile.")
        } else if pending.is_some() || snapshot.pending_camera_reopen {
            Some("Wait for the pending camera configuration or reconnect operation.")
        } else if !writable {
            Some("Open-time edits require a running camera with recording confirmed idle.")
        } else {
            None
        };
        if let Some(message) = reopen_availability {
            open_time = open_time.child(div().text_color(rgb(palette.secondary)).child(message));
        }
        if let Some(value) = configuration.as_ref() {
            for (id, label, current) in [
                (
                    wire::AttributeId::MaskIntersectionOnly,
                    "Mask intersection only",
                    value.mask_intersection_only,
                ),
                (
                    wire::AttributeId::EnableOutput,
                    "Sensor event output enabled",
                    value.enable_output,
                ),
            ] {
                let enabled = writable && descriptor(id).is_some_and(descriptor_live_writable);
                let is_on = current;
                flags = flags
                    .child(boolean_control(
                        format!("dc-flag-{}", id.0),
                        label,
                        is_on,
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            if enabled {
                                this.change(cx, |configuration| match id {
                                    wire::AttributeId::MaskIntersectionOnly => {
                                        configuration.mask_intersection_only = !is_on
                                    }
                                    wire::AttributeId::EnableOutput => {
                                        configuration.enable_output = !is_on
                                    }
                                    _ => {}
                                });
                            }
                        }),
                        enabled,
                    ))
                    .child(
                        div()
                            .text_color(rgb(palette.secondary))
                            .child(descriptor_control_status(descriptor(id), writable)),
                    );
            }
            let trigger_enabled = can_edit_open_time
                && capabilities.is_some_and(|caps| {
                    native_reopen_descriptor(caps, wire::AttributeId::EnableExternalTrigger)
                        .is_some()
                });
            let trigger_target = !value.enable_external_trigger;
            open_time = open_time
                .child(div().child(format!(
                    "External trigger input · requested {} · open-time only",
                    value.enable_external_trigger
                )))
                .child(boolean_control(
                    "dc-open-trigger",
                    "Enable external trigger input",
                    value.enable_external_trigger,
                    palette,
                    cx.listener(move |this, _, _, cx| {
                        this.change(cx, |configuration| {
                            configuration.enable_external_trigger = trigger_target
                        });
                    }),
                    trigger_enabled,
                ));
            let mut clock_choices = div()
                .id("dc-open-clock-choices")
                .role(gpui::Role::Group)
                .aria_label("Camera clock source")
                .flex()
                .flex_wrap()
                .gap_2();
            for (clock, label, id) in [
                (
                    wire::ClockValue::Internal,
                    "Internal clock",
                    "dc-clock-internal",
                ),
                (
                    wire::ClockValue::InternalWithOutputEnabled,
                    "Internal + 1 MHz sync output",
                    "dc-clock-sync-output",
                ),
                (
                    wire::ClockValue::External,
                    "External clock",
                    "dc-clock-external",
                ),
            ] {
                let selected = value.clock == clock;
                clock_choices = clock_choices.child(action_button(
                    id,
                    format!("{} {label}", if selected { "✓" } else { "○" }),
                    palette,
                    cx.listener(move |this, _, _, cx| {
                        this.change(cx, |configuration| configuration.clock = clock);
                    }),
                    can_edit_open_time
                        && capabilities.is_some_and(|caps| {
                            native_reopen_descriptor(caps, wire::AttributeId::Clock).is_some()
                        }),
                ));
            }
            open_time = open_time
                .child(div().child(format!("Clock source · requested {:?}", value.clock)))
                .child(clock_choices)
                .child(div().text_color(rgb(palette.secondary)).child(
                    "Internal with output enabled is a 1 MHz sync output, not programmable Trigger Out.",
                ));
            let rate = value.rate_limiter.as_ref().map_or_else(
                || "None (ERC disabled)".to_owned(),
                |rate| {
                    format!(
                        "{} µs / {} events per period",
                        rate.reference_period_us, rate.maximum_events_per_period
                    )
                },
            );
            let erc_enabled = can_edit_open_time
                && capabilities.is_some_and(|caps| {
                    native_reopen_descriptor(caps, wire::AttributeId::RateLimiter).is_some()
                });
            let period_label = value.rate_limiter.as_ref().map_or_else(
                || "Not set".to_owned(),
                |rate| format!("{} µs", rate.reference_period_us),
            );
            let maximum_label = value.rate_limiter.as_ref().map_or_else(
                || "Not set".to_owned(),
                |rate| rate.maximum_events_per_period.to_string(),
            );
            open_time = open_time
                .child(div().child(format!("ERC · {rate}")))
                .child(action_button(
                    "dc-erc-period",
                    format!("Edit ERC reference period · {period_label}"),
                    palette,
                    cx.listener(|this, _, window, cx| {
                        this.begin_edit(EditTarget::RatePeriod, window, cx);
                    }),
                    erc_enabled,
                ))
                .child(action_button(
                    "dc-erc-maximum",
                    format!("Edit ERC event limit · {maximum_label}"),
                    palette,
                    cx.listener(|this, _, window, cx| {
                        this.begin_edit(EditTarget::RateMaximum, window, cx);
                    }),
                    erc_enabled,
                ))
                .child(action_button(
                    "dc-erc-disable",
                    "Disable ERC",
                    palette,
                    cx.listener(|this, _, _, cx| {
                        this.change(cx, |configuration| configuration.rate_limiter = None);
                    }),
                    erc_enabled && value.rate_limiter.is_some(),
                ))
                .child(div().text_color(rgb(palette.secondary)).child(
                    "Period: 1–200 µs. The native ERC count must fit a 22-bit register; no sensor-safety claim is made.",
                ));
            open_time = open_time.child(action_button(
                "dc-apply-and-reconnect",
                "Apply and reconnect",
                palette,
                cx.listener(|this, _, _, cx| this.apply_reopen(cx)),
                self.controller.may_apply_reopen(&snapshot),
            ));
        } else {
            flags = flags.child(div().text_color(rgb(palette.secondary)).child(
                "Connect and start a supported camera preview to load its typed configuration.",
            ));
            open_time = open_time.child(div().text_color(rgb(palette.secondary)).child(
                "Open-time settings are unavailable until this model's camera descriptors arrive.",
            ));
        }

        let mut metadata = card("Sensor and stream metadata", palette);
        if let Some(capabilities) = capabilities {
            metadata = metadata.child(div().child(format!(
                "{} · driver {} · {}×{} sensor · schema {} · readback {:?}",
                capabilities.driver_name,
                capabilities.driver_version,
                capabilities.width,
                capabilities.height,
                capabilities.configuration_schema_version,
                capabilities.readback_mode
            )));
            for id in [
                wire::AttributeId::DeviceSerial,
                wire::AttributeId::DeviceName,
                wire::AttributeId::Connection,
                wire::AttributeId::TemperatureCelsius,
                wire::AttributeId::Illuminance,
            ] {
                if let Some(attribute) = descriptor(id) {
                    metadata = metadata.child(div().text_color(rgb(palette.secondary)).child(format!("{} · descriptor says readable={} · live value unavailable in this descriptor", attribute.field_path, attribute.readable)));
                }
            }
        } else {
            metadata = metadata.child(
                div()
                    .text_color(rgb(palette.secondary))
                    .child("Sensor metadata unavailable until a live camera descriptor arrives."),
            );
        }
        metadata = metadata.child(div().text_color(rgb(palette.secondary)).child(
            "Live event-rate and render-cadence metrics are shown on the capture view; this control window does not relayout them on preview frames.",
        ));
        if let Some(diagnostics) = snapshot.diagnostics.as_ref() {
            metadata = metadata.child(div().child(format!(
                "Recording diagnostic phase · {:?}",
                diagnostics.recording.phase
            )));
        } else {
            metadata = metadata.child(
                div()
                    .text_color(rgb(palette.secondary))
                    .child("Recording diagnostics unavailable."),
            );
        }

        let active_transport = snapshot
            .configuration_state
            .as_ref()
            .map(|state| &state.transport);
        let mut transport = card("Transport attributes · IDs 22–29", palette).child(
            div().text_color(rgb(palette.secondary)).child(
                "Host transport shadow, not device readback. Read-only in this UI; descriptor change mode is shown per field, and no NativeCamera setter is inferred.",
            ),
        );
        for id in TRANSPORT_FIELDS {
            if let Some(attribute) = descriptor(id) {
                let active = active_transport
                    .and_then(|values| transport_value(values, id))
                    .unwrap_or_else(|| "Unavailable".into());
                transport = transport.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            div()
                                .w(px(230.))
                                .child(format!("ID {} · {}", attribute.id.0, attribute.field_path)),
                        )
                        .child(div().flex_1().child(format!(
                            "Host shadow: {active} · unit {:?} · read-only in this UI · descriptor mode {:?} · default {}",
                            attribute.unit,
                            attribute.change_mode,
                            format_descriptor_default(attribute)
                        ))),
                );
            }
        }

        let display = self.display_controller.draft.clone();
        let display_pending = self.display_controller.pending_for_ui(&snapshot);
        let display_available =
            snapshot.phase == Phase::Running && snapshot.configuration_state.is_some();
        let mut display_group = card("DISPLAY", palette).child(
            div().text_color(rgb(palette.secondary)).child(
                "Display-only controls apply to Synthetic, Replay, and Camera sources. They do not alter sensor settings or recorded payloads. Polarity filtering is derived host/replay behavior only; no native sensor polarity gate is available.",
            ),
        );
        if let Some(settings) = display.as_ref() {
            let mut mode_choices = div()
                .id("display-mode-choices")
                .role(gpui::Role::Group)
                .aria_label("Display mode")
                .flex()
                .flex_wrap()
                .gap_2();
            for (mode, label, id) in [
                (wire::DisplayMode::Manual, "Manual", "display-mode-manual"),
                (
                    wire::DisplayMode::Automatic,
                    "Automatic",
                    "display-mode-automatic",
                ),
            ] {
                let selected = settings.display_mode == mode;
                mode_choices = mode_choices.child(action_button(
                    id,
                    format!("{} {label}", if selected { "✓" } else { "○" }),
                    palette,
                    cx.listener(move |this, _, _, cx| {
                        this.display_controller.stage(|draft| draft.display_mode = mode);
                        this.message = format!("{label} display mode staged; use Apply display to request it from the worker.");
                        cx.notify();
                    }),
                    display_available && display_pending.is_none(),
                ));
            }
            display_group = display_group
                .child(
                    div()
                        .text_color(rgb(palette.secondary))
                        .child("Display mode"),
                )
                .child(mode_choices);
            let mut preset_choices = div()
                .id("display-preset-choices")
                .role(gpui::Role::Group)
                .aria_label("Display preset")
                .flex()
                .flex_wrap()
                .gap_2();
            for (preset, label, id, policy, window_ms) in [
                (
                    wire::DisplayPreset::Balanced,
                    "Balanced",
                    "display-preset-balanced",
                    "5–500 ms window · target 5,000 events",
                    50,
                ),
                (
                    wire::DisplayPreset::Detail,
                    "Detail",
                    "display-preset-detail",
                    "5–250 ms window · target 2,500 events",
                    25,
                ),
                (
                    wire::DisplayPreset::Context,
                    "Context",
                    "display-preset-context",
                    "10–1,000 ms window · target 7,500 events",
                    100,
                ),
            ] {
                let selected = settings.display_preset == preset;
                preset_choices = preset_choices.child(action_button(
                    id,
                    format!("{} {label} · {policy}", if selected { "✓" } else { "○" }),
                    palette,
                    cx.listener(move |this, _, _, cx| {
                        this.display_controller.stage(|draft| {
                            draft.display_preset = preset;
                            draft.accumulation_ms = window_ms;
                        });
                        this.message = format!("{label} display policy staged; use Apply display to request it from the worker.");
                        cx.notify();
                    }),
                    display_available && display_pending.is_none(),
                ));
            }
            display_group = display_group
                .child(
                    div()
                        .text_color(rgb(palette.secondary))
                        .child("Display policy"),
                )
                .child(preset_choices);
            display_group = display_group
                .child(action_button(
                    "display-apply",
                    "Apply display",
                    palette,
                    cx.listener(|this, _, _, cx| {
                        let snapshot = this.supervisor.snapshot();
                        match this.display_controller.apply(&this.supervisor, &snapshot) {
                            Ok(()) => this.message = "Display settings submitted; waiting for the matching driver-call return. Application and device readback remain unverified.".into(),
                            Err(error) => this.display_controller.error = Some(error),
                        }
                        cx.notify();
                    }),
                    display_available
                        && self.display_controller.dirty
                        && display_pending.is_none()
                        && self
                            .display_controller
                            .may_submit_after_result(&snapshot),
                ))
                .child(action_button(
                    "display-revert",
                    "Revert display draft",
                    palette,
                    cx.listener(|this, _, _, cx| {
                        if let Err(error) = this.display_controller.revert() {
                            this.display_controller.error = Some(error);
                        }
                        cx.notify();
                    }),
                    self.display_controller.dirty && display_pending.is_none(),
                ));
            let status = if let Some((generation, request)) = display_pending {
                format!(
                    "Pending generation {generation}, request {request}; waiting for submission status, not applied."
                )
            } else if let Some((generation, request)) = self.display_controller.submitted {
                format!(
                    "Submitted generation {generation}, request {request}; returned but application is unverified."
                )
            } else {
                format!(
                    "{} mode · {:?} policy · acknowledged request {}",
                    if settings.display_mode == wire::DisplayMode::Automatic {
                        "Automatic"
                    } else {
                        "Manual"
                    },
                    settings.display_preset,
                    snapshot
                        .configuration_state
                        .as_ref()
                        .map_or(0, |state| state.acknowledged_request_id)
                )
            };
            display_group =
                display_group.child(div().text_color(rgb(palette.secondary)).child(status));
            if let Some(error) = self.display_controller.error.as_ref() {
                display_group =
                    display_group.child(div().text_color(rgb(palette.danger)).child(error.clone()));
            }
        } else {
            display_group = display_group.child(div().text_color(rgb(palette.secondary)).child(
                "Display controls become available when a capture worker publishes typed configuration.",
            ));
        }

        let defaults = capabilities
            .map(|caps| {
                let configuration = default_configuration_from_descriptors(caps);
                format!(
                    "Schema-declared preview only: X/Y/pixel mask words {}/{}/{} · output enabled {}. Bias defaults are omitted because schema zeros conflict with the native driver profile; no default here is a hardware readback.",
                    configuration.x_mask.len(),
                    configuration.y_mask.len(),
                    configuration.pixel_mask.len(),
                    configuration.enable_output
                )
            })
            .unwrap_or_else(|| "No capability descriptors; defaults are not inferred.".into());
        let can_stage_defaults = writable && pending.is_none() && capabilities.is_some();
        let stage_defaults = action_button(
            "dc-stage-driver-defaults",
            "Stage supported descriptor defaults",
            palette,
            cx.listener(|this, _, _, cx| {
                let snapshot = this.supervisor.snapshot();
                match this.controller.stage_driver_defaults(&snapshot) {
                    Ok(()) => {
                        this.message = "Supported descriptor defaults staged in the editable draft; Apply is still required, and device readback is unavailable.".into()
                    }
                    Err(error) => this.message = error,
                }
                cx.notify();
            }),
            can_stage_defaults,
        );
        let action_state = if let Some((generation, request)) = pending {
            format!(
                "Pending generation {generation}, request {request}; waiting for a matching submission status. Not applied."
            )
        } else if let Some((generation, request)) = self.controller.submitted {
            format!(
                "Submitted generation {generation}, request {request}; driver call returned, but hardware application and readback are unverified. The last acknowledged configuration is retained."
            )
        } else if let Some(state) = snapshot.configuration_state.as_ref() {
            format!(
                "Session {} · {:?} · acknowledged request {} · {:?}; readback is not verified.",
                state.session_generation,
                state.apply_status,
                state.acknowledged_request_id,
                state.readback_mode
            )
        } else {
            format!(
                "Source {:?} · phase {:?} · camera ready {}",
                snapshot.source, snapshot.phase, snapshot.camera_ready
            )
        };
        let can_apply = self.controller.may_apply_live(&snapshot);
        let can_revert = writable
            && self.controller.dirty
            && self.controller.last_acknowledged.is_some()
            && pending.is_none();
        let actions = div()
            .id("dc-actions")
            .w_full()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(action_button(
                "dc-apply",
                "Apply",
                palette,
                cx.listener(|this, _, _, cx| this.apply(cx)),
                can_apply,
            ))
            .child(action_button(
                "dc-revert",
                "Revert to last acknowledgement",
                palette,
                cx.listener(|this, _, _, cx| this.revert(cx)),
                can_revert,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_color(rgb(palette.secondary))
                    .child(action_state),
            );

        let left = div()
            .flex()
            .flex_col()
            .gap_3()
            .min_w_0()
            .flex_1()
            .child(bias_group)
            .child(masks_group)
            .child(flags)
            .child(open_time);
        let right = div()
            .flex()
            .flex_col()
            .gap_3()
            .min_w_0()
            .flex_1()
            .child(metadata)
            .child(transport)
            .child(display_group)
            .child(
                card("Descriptor defaults", palette)
                    .child(stage_defaults)
                    .child(defaults),
            );
        let groups = if wide {
            div().flex().items_start().gap_3().child(left).child(right)
        } else {
            div().flex().flex_col().gap_3().child(left).child(right)
        };
        let status_message = if let Some((generation, request)) = pending {
            format!(
                "Request {request} in session {generation} is awaiting submission status; it is not shown as applied."
            )
        } else if let Some((generation, request)) = self.controller.submitted {
            format!(
                "Request {request} in session {generation} was submitted; hardware application and device readback remain unverified."
            )
        } else {
            self.message.clone()
        };
        let status = self
            .controller
            .error
            .as_ref()
            .or(snapshot.configuration_error.as_ref())
            .cloned()
            .unwrap_or(status_message);
        div()
            .id("device-controls-root")
            .track_focus(&self.focus_handle)
            .tab_group()
            .tab_index(0)
            .role(gpui::Role::Group)
            .aria_label("Camera controls")
            .focus_visible(|style| style.border_color(rgb(palette.accent)))
            .border_1()
            .border_color(rgb(palette.border))
            .w(window.viewport_size().width)
            .h(window.viewport_size().height)
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(palette.background))
            .text_color(rgb(palette.text))
            .font_family("Helvetica")
            .text_size(px(14.))
            .line_height(px(21.))
            .child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .p_4()
                    .pb_2()
                    .child(
                        div()
                            .text_size(px(22.))
                            .font_weight(FontWeight::BOLD)
                            .child("Camera controls"),
                    )
                    .child(div().text_color(rgb(palette.secondary)).child(if writable {
                        "Live EVK4 session · sensor writes unlocked"
                    } else {
                        "Sensor writes disabled · camera session or safe recording state required"
                    }))
                    .child(div().text_color(rgb(palette.secondary)).child(
                        "EVK4-only controls. EVK3 HD split fo_p/fo_n, blk, and missing pixel-mask/clock/trigger/output mappings are not inferred.",
                    )),
            )
            .child(
                div()
                    .id("device-controls-scroll")
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_4()
                    .pt_2()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(groups)
                    .child(
                        card("Apply status", palette).child(actions).child(
                            div()
                                .text_color(rgb(
                                    if status.contains("error") || status.contains("Invalid") {
                                        palette.danger
                                    } else {
                                        palette.secondary
                                    },
                                ))
                                .child(status),
                        ),
                    ),
            )
            .on_key_down(cx.listener(|this, event, window, cx| this.on_key_down(event, window, cx)))
    }
}

fn card(title: &'static str, palette: crate::ui_design::Palette) -> gpui::Div {
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .bg(rgb(palette.surface))
        .border_1()
        .border_color(rgb(palette.border))
        .rounded_lg()
        .child(
            div()
                .text_size(px(16.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
}

fn bind_control_activation(
    control: gpui::Stateful<gpui::Div>,
    enabled: bool,
    activate: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    control.on_click(move |event, window, cx| {
        if enabled {
            activate(event, window, cx);
        }
    })
}

fn boolean_control(
    id: impl Into<ElementId>,
    label: &'static str,
    checked: bool,
    palette: crate::ui_design::Palette,
    click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
    enabled: bool,
) -> impl IntoElement {
    let control = div()
        .id(id)
        .tab_index(0)
        .tab_stop(enabled)
        .role(if enabled {
            gpui::Role::CheckBox
        } else {
            gpui::Role::Label
        })
        .aria_label(format!(
            "{label}: {}, {}",
            if checked { "On" } else { "Off" },
            if enabled { "editable" } else { "unavailable" }
        ))
        .aria_toggled(checked.into())
        .when(enabled, |control| control.aria_keyshortcuts("Enter Space"))
        .focus_visible(|style| style.border_color(rgb(palette.accent)))
        .min_h(px(40.))
        .px_3()
        .py_2()
        .border_1()
        .border_color(rgb(palette.border))
        .rounded_md()
        .bg(rgb(if enabled {
            palette.inset
        } else {
            palette.disabled
        }))
        .text_color(rgb(if enabled {
            palette.text
        } else {
            palette.disabled_text
        }))
        .when(enabled, |control| control.cursor_pointer())
        .child(format!("{} {label}", if checked { "☑" } else { "□" }));
    bind_control_activation(control, enabled, click)
}

fn action_button(
    id: impl Into<ElementId>,
    label: impl Into<gpui::SharedString>,
    palette: crate::ui_design::Palette,
    click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
    enabled: bool,
) -> gpui::Stateful<gpui::Div> {
    let label = label.into();
    let button = div()
        .id(id)
        .tab_index(0)
        .tab_stop(enabled)
        .role(if enabled {
            gpui::Role::Button
        } else {
            gpui::Role::Label
        })
        .aria_label(label.clone())
        .when(enabled, |button| button.aria_keyshortcuts("Enter Space"))
        .when(!enabled, |button| {
            button.aria_description("Unavailable. See the control-group status for the reason.")
        })
        .focus_visible(|style| style.border_color(rgb(palette.accent)))
        .min_h(px(36.))
        .px_3()
        .py_2()
        .border_1()
        .border_color(rgb(palette.border))
        .rounded_md()
        .bg(rgb(if enabled {
            palette.inset
        } else {
            palette.disabled
        }))
        .text_color(rgb(if enabled {
            palette.text
        } else {
            palette.disabled_text
        }))
        .when(enabled, |button| button.cursor_pointer())
        .child(label);
    bind_control_activation(button, enabled, click)
}

pub fn open_window(
    supervisor: Supervisor,
    cx: &mut gpui::App,
) -> Result<gpui::WindowHandle<DeviceControlsWindow>, String> {
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(gpui::Bounds::centered(
                None,
                size(px(940.), px(780.)),
                cx,
            ))),
            window_min_size: Some(size(px(620.), px(520.))),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some("Camera controls".into()),
                ..Default::default()
            }),
            ..Default::default()
        },
        move |window, cx| cx.new(|cx| DeviceControlsWindow::new(supervisor, window, cx)),
    )
    .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture_protocol::Source;
    use gpui::TestAppContext;

    fn press_and_release_keys(window_cx: &mut gpui::VisualTestContext, keys: &str) {
        for key in keys.split_whitespace() {
            let keystroke = gpui::Keystroke::parse(key).unwrap();
            window_cx.simulate_event(gpui::KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            window_cx.simulate_event(gpui::KeyUpEvent { keystroke });
            window_cx.update(|window, app| window.draw(app).clear(app));
        }
    }

    struct ActivationHarness {
        focus_handle: FocusHandle,
        action_count: usize,
        toggle: bool,
        edit_launch_count: usize,
        disabled_count: usize,
    }

    impl ActivationHarness {
        fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
            let focus_handle = cx.focus_handle();
            focus_handle.focus(window, cx);
            Self {
                focus_handle,
                action_count: 0,
                toggle: false,
                edit_launch_count: 0,
                disabled_count: 0,
            }
        }
    }

    impl Render for ActivationHarness {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let palette = crate::ui_design::Palette::for_appearance(window.appearance());
            div()
                .id("device-controls-activation-test")
                .track_focus(&self.focus_handle)
                .tab_group()
                .tab_index(0)
                .flex()
                .flex_col()
                .child(
                    action_button(
                        "keyboard-action",
                        "Apply",
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.action_count += 1;
                            cx.notify();
                        }),
                        true,
                    )
                    .debug_selector(|| "keyboard-action".into()),
                )
                .child(boolean_control(
                    "keyboard-toggle",
                    "Enable output",
                    self.toggle,
                    palette,
                    cx.listener(|this, _, _, cx| {
                        this.toggle = !this.toggle;
                        cx.notify();
                    }),
                    true,
                ))
                .child(bind_control_activation(
                    div()
                        .id("keyboard-edit-launch")
                        .tab_index(0)
                        .tab_stop(true)
                        .role(gpui::Role::Button)
                        .aria_label("Edit X mask")
                        .min_h(px(36.))
                        .child("Edit X mask"),
                    true,
                    cx.listener(|this, _, _, cx| {
                        this.edit_launch_count += 1;
                        cx.notify();
                    }),
                ))
                .child(
                    action_button(
                        "keyboard-disabled",
                        "Unavailable",
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.disabled_count += 1;
                            cx.notify();
                        }),
                        false,
                    )
                    .debug_selector(|| "keyboard-disabled".into()),
                )
                .on_key_down(cx.listener(|_, event: &gpui::KeyDownEvent, window, cx| {
                    if event.keystroke.key == "tab" {
                        if event.keystroke.modifiers.shift {
                            window.focus_prev(cx);
                        } else {
                            window.focus_next(cx);
                        }
                        cx.stop_propagation();
                    }
                }))
        }
    }

    fn capabilities() -> Evk4DeviceCapabilities {
        configuration::evk4_device_capabilities("ui-test-descriptor", None).unwrap()
    }

    fn configuration_state(
        generation: u64,
        request_id: u64,
        acknowledged_request_id: u64,
        apply_status: wire::ApplyStatus,
    ) -> configuration::ConfigurationState {
        configuration::ConfigurationState {
            session_generation: generation,
            request_id,
            requested: DeviceSensorConfiguration::default(),
            current: None,
            current_origin: wire::ValueOrigin::Unknown,
            applied: None,
            applied_origin: wire::ValueOrigin::Unknown,
            apply_status,
            readback_mode: wire::ReadbackMode::Unavailable,
            acknowledged_request_id,
            transport: configuration::TransportOptions::default(),
            visualization: configuration::VisualizationSettings::default(),
            recording: configuration::RecordingState::default(),
            error: None,
        }
    }

    fn live_camera_snapshot(state: configuration::ConfigurationState) -> Snapshot {
        Snapshot {
            phase: Phase::Running,
            source: Some(Source::Camera),
            camera_ready: true,
            configuration_state: Some(state),
            ..Snapshot::default()
        }
    }

    fn camera_request_snapshot(
        state: configuration::ConfigurationState,
        acknowledged: DeviceSensorConfiguration,
        pending: Option<(u64, u64)>,
    ) -> Snapshot {
        let mut snapshot = live_camera_snapshot(state);
        snapshot.acknowledged_configuration = Some(acknowledged);
        snapshot.pending_configuration_request = pending;
        snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(
            wire::RecordingPhase::Idle,
        )));
        snapshot
    }

    fn diagnostics_with_recording_phase(
        phase: Option<wire::RecordingPhase>,
    ) -> crate::capture_protocol::Diagnostics {
        crate::capture_protocol::Diagnostics {
            acquisition: crate::capture_protocol::AcquisitionDiagnostics {
                sensor_clock_us: None,
                total_events: None,
                positive_events: None,
                negative_events: None,
                total_rate_hz: None,
                positive_rate_hz: None,
                negative_rate_hz: None,
                backlog: None,
                dropped_packets: None,
                dropped_packets_available: false,
                delivery_latency_ms: None,
                driver_status_available: false,
            },
            recording: crate::capture_protocol::RecordingDiagnostics {
                phase,
                path: None,
                bytes_written: None,
                events_written: None,
                triggers_written: None,
                queue_bytes: None,
                finalized: false,
                error: None,
            },
            preview: crate::capture_protocol::PreviewDiagnostics {
                sequence: None,
                fps: None,
                accumulation_ms: None,
                paused: false,
                skipped_batches: None,
                processing_ms: None,
            },
            visualization: crate::capture_protocol::VisualizationDiagnostics {
                phase: None,
                sampled_events: None,
                skipped_batches: None,
                queue_bytes: None,
                error: None,
            },
        }
    }

    #[gpui::test]
    async fn mounted_controls_activate_with_tab_enter_space_and_ignore_disabled_actions(
        cx: &mut TestAppContext,
    ) {
        let (view, window_cx) = cx.add_window_view(|window, cx| ActivationHarness::new(window, cx));
        window_cx.update(|window, app| window.draw(app).clear(app));

        press_and_release_keys(window_cx, "tab enter");
        assert_eq!(view.read_with(window_cx, |view, _| view.action_count), 1);
        press_and_release_keys(window_cx, "tab space");
        assert!(view.read_with(window_cx, |view, _| view.toggle));
        press_and_release_keys(window_cx, "tab enter");
        assert_eq!(
            view.read_with(window_cx, |view, _| view.edit_launch_count),
            1
        );
        press_and_release_keys(window_cx, "tab enter");
        assert_eq!(view.read_with(window_cx, |view, _| view.disabled_count), 0);

        let disabled_bounds = window_cx.debug_bounds("keyboard-disabled").unwrap();
        window_cx.simulate_click(disabled_bounds.center(), gpui::Modifiers::default());
        assert_eq!(view.read_with(window_cx, |view, _| view.disabled_count), 0);
        let action_count_before_pointer = view.read_with(window_cx, |view, _| view.action_count);
        let action_bounds = window_cx.debug_bounds("keyboard-action").unwrap();
        window_cx.simulate_click(action_bounds.center(), gpui::Modifiers::default());
        assert_eq!(
            view.read_with(window_cx, |view, _| view.action_count),
            action_count_before_pointer + 1
        );
    }

    #[gpui::test]
    async fn mounted_camera_editor_keeps_enter_locked_and_escape_cancels_the_draft(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let supervisor = Supervisor::new();
        let (view, window_cx) =
            cx.add_window_view(move |window, cx| DeviceControlsWindow::new(supervisor, window, cx));
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.controller
                    .rebase(8, DeviceSensorConfiguration::default(), None);
                view.begin_edit(EditTarget::XMask, window, cx);
            });
        });
        window_cx.update(|window, app| window.draw(app).clear(app));

        press_and_release_keys(window_cx, "5 enter");
        assert_eq!(
            view.read_with(window_cx, |view, _| {
                (
                    view.edit_target,
                    view.controller.configuration().unwrap().x_mask.clone(),
                    view.message.clone(),
                )
            }),
            (
                Some(EditTarget::XMask),
                vec![0; 20],
                "Sensor writes are locked by the active source or live recording state.".into(),
            )
        );

        press_and_release_keys(window_cx, "escape");
        assert_eq!(
            view.read_with(window_cx, |view, _| {
                (
                    view.edit_target,
                    view.controller.configuration().unwrap().x_mask.clone(),
                )
            }),
            (None, vec![0; 20])
        );
    }

    #[gpui::test]
    async fn mounted_raw_threshold_enter_commits_and_matching_return_releases_repeated_queue_submission(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let original = DeviceSensorConfiguration::default();
        let mut state = configuration_state(57, 1, 1, wire::ApplyStatus::AppliedUnverified);
        state.current = Some(original.clone());
        state.current_origin = wire::ValueOrigin::ApplicationShadow;
        state.applied = Some(original.clone());
        state.applied_origin = wire::ValueOrigin::ApplicationShadow;
        state.readback_mode = wire::ReadbackMode::ApplicationShadow;
        let mut snapshot = live_camera_snapshot(state.clone());
        snapshot.device_capabilities =
            Some(configuration::evk4_device_capabilities("0.17.0", None).unwrap());
        snapshot.acknowledged_configuration = Some(original.clone());
        snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(
            wire::RecordingPhase::Idle,
        )));
        let supervisor = Supervisor::new();
        let receiver = supervisor.install_test_control_channel(snapshot);
        let view_supervisor = supervisor.clone();
        let (view, window_cx) = cx.add_window_view(move |window, cx| {
            DeviceControlsWindow::new(view_supervisor, window, cx)
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.controller
                    .rebase(57, original.clone(), Some(original.clone()));
                view.show_expert_raw_thresholds = true;
                view.begin_edit(EditTarget::Bias(wire::AttributeId::BiasDiffOn), window, cx);
            });
        });
        window_cx.update(|window, app| window.draw(app).clear(app));

        press_and_release_keys(window_cx, "7 7 enter");

        assert_eq!(
            view.read_with(window_cx, |view, _| {
                (
                    view.edit_target,
                    view.controller.configuration().unwrap().biases.diff_on,
                    view.controller.dirty,
                )
            }),
            (None, 77, true)
        );
        window_cx.update(|_, cx| view.update(cx, |view, cx| view.apply(cx)));
        let crate::process_supervisor::Control::Configuration(
            first_packet,
            first_generation,
            first_request,
        ) = receiver.try_recv().unwrap()
        else {
            panic!("mounted camera controller did not enqueue a configuration request");
        };
        assert_eq!((first_generation, first_request), (57, 2));
        let first =
            configuration::decode_configuration_state(&first_packet, Some(57), Some(1), None)
                .unwrap();
        assert_eq!(first.requested.biases.diff_on, 77);
        assert_eq!(first.apply_status, wire::ApplyStatus::Pending);
        assert_eq!(first.applied, Some(original.clone()));
        assert_eq!(first.applied_origin, wire::ValueOrigin::ApplicationShadow);
        assert_eq!(first.readback_mode, wire::ReadbackMode::ApplicationShadow);

        let mut stale_return = supervisor.snapshot().configuration_state.unwrap();
        stale_return.request_id = 3;
        stale_return.apply_status = wire::ApplyStatus::DriverCallReturned;
        assert!(
            supervisor
                .accept_worker_configuration_state_for_test(stale_return)
                .is_err()
        );
        assert_eq!(
            supervisor.snapshot().pending_configuration_request,
            Some((57, 2))
        );
        assert!(!view.read_with(window_cx, |view, _| {
            view.controller.may_apply_live(&supervisor.snapshot())
        }));

        let mut returned = supervisor.snapshot().configuration_state.unwrap();
        returned.apply_status = wire::ApplyStatus::DriverCallReturned;
        supervisor
            .accept_worker_configuration_state_for_test(returned)
            .unwrap();
        let returned_snapshot = supervisor.snapshot();
        window_cx.update(|_, cx| {
            view.update(cx, |view, _| view.controller.sync(&returned_snapshot));
        });
        assert_eq!(
            returned_snapshot
                .configuration_state
                .as_ref()
                .unwrap()
                .apply_status,
            wire::ApplyStatus::DriverCallReturned
        );
        assert_eq!(
            returned_snapshot
                .configuration_state
                .as_ref()
                .unwrap()
                .applied,
            Some(original.clone())
        );
        assert_eq!(
            returned_snapshot.acknowledged_configuration,
            Some(original.clone())
        );
        assert_eq!(
            view.read_with(window_cx, |view, _| (
                view.controller.pending,
                view.controller.submitted,
                view.controller.last_acknowledged.clone(),
            )),
            (None, Some((57, 2)), Some(original.clone()))
        );

        window_cx.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.controller
                    .set_expert_raw_threshold(
                        &returned_snapshot,
                        wire::AttributeId::BiasDiffOff,
                        88,
                    )
                    .unwrap();
                view.apply(cx);
            });
        });
        let crate::process_supervisor::Control::Configuration(
            second_packet,
            second_generation,
            second_request,
        ) = receiver.try_recv().unwrap()
        else {
            panic!("matching driver-call return did not release the next submission");
        };
        assert_eq!((second_generation, second_request), (57, 3));
        let second =
            configuration::decode_configuration_state(&second_packet, Some(57), Some(2), None)
                .unwrap();
        assert_eq!(second.requested.biases.diff_on, 77);
        assert_eq!(second.requested.biases.diff_off, 88);
        assert_eq!(second.applied, Some(original));
        assert_eq!(second.readback_mode, wire::ReadbackMode::ApplicationShadow);
    }

    #[gpui::test]
    async fn mounted_camera_controls_disclosure_activates_with_enter_and_space(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let supervisor = Supervisor::new();
        let (view, window_cx) =
            cx.add_window_view(move |window, cx| DeviceControlsWindow::new(supervisor, window, cx));
        window_cx.update(|window, app| window.draw(app).clear(app));

        press_and_release_keys(window_cx, "tab enter");
        assert!(view.read_with(window_cx, |view, _| view.show_advanced_biases));
        press_and_release_keys(window_cx, "space");
        assert!(!view.read_with(window_cx, |view, _| view.show_advanced_biases));
    }

    #[test]
    fn expert_raw_threshold_descriptor_requires_native_evk4_wire_representation_bounds() {
        let capabilities = configuration::evk4_device_capabilities("0.17.0", None).unwrap();
        for (id, expected_path) in [
            (wire::AttributeId::BiasDiffOn, "biases.diff_on"),
            (wire::AttributeId::BiasDiffOff, "biases.diff_off"),
        ] {
            let descriptor = capabilities
                .attributes
                .iter()
                .find(|attribute| attribute.id == id)
                .unwrap();
            assert_eq!(descriptor.field_path, expected_path);
            assert_eq!(descriptor.value_type, wire::AttributeValueType::Int16);
            assert!(descriptor.writable);
            assert_eq!(descriptor.change_mode, wire::ChangeMode::LiveUpdate);
            assert_eq!(
                descriptor.readback_mode,
                wire::ReadbackMode::ApplicationShadow
            );
            assert_eq!(
                descriptor.bounds.knowledge,
                wire::ConstraintKnowledge::Known
            );
            assert_eq!(
                descriptor.bounds.provenance,
                wire::ConstraintProvenance::WireType
            );
            assert_eq!(descriptor.bounds.minimum, Some(CapabilityValue::Int16(0)));
            assert_eq!(
                descriptor.bounds.maximum,
                Some(CapabilityValue::Int16(i16::from(u8::MAX)))
            );
            assert_eq!(descriptor.bounds.tuple_length, 0);
            assert_eq!(
                descriptor.bounds.minimum_provenance,
                wire::ConstraintProvenance::WireType
            );
            assert_eq!(
                descriptor.bounds.maximum_provenance,
                wire::ConstraintProvenance::WireType
            );
            assert!(raw_threshold_descriptor(&capabilities, id).is_some());

            let mut wrong_bounds = capabilities.clone();
            wrong_bounds
                .attributes
                .iter_mut()
                .find(|attribute| attribute.id == id)
                .unwrap()
                .bounds
                .maximum = Some(CapabilityValue::Int16(254));
            assert!(raw_threshold_descriptor(&wrong_bounds, id).is_none());
        }
        let mut wrong_version = capabilities.clone();
        wrong_version.driver_version = "0.18.2".into();
        assert!(raw_threshold_descriptor(&wrong_version, wire::AttributeId::BiasDiffOn).is_none());
        let mut wrong_model = capabilities;
        wrong_model.model = wire::DeviceModel::PropheseeEvk3Hd;
        assert!(raw_threshold_descriptor(&wrong_model, wire::AttributeId::BiasDiffOff).is_none());
    }

    #[test]
    fn expert_raw_threshold_controller_commits_to_draft_without_claiming_application() {
        let capabilities = configuration::evk4_device_capabilities("0.17.0", None).unwrap();
        let original = DeviceSensorConfiguration::default();
        let mut controller = DeviceControlsController::default();
        controller.rebase(57, original.clone(), Some(original.clone()));
        let mut snapshot = live_camera_snapshot(configuration_state(
            57,
            0,
            0,
            wire::ApplyStatus::NotRequested,
        ));
        snapshot.device_capabilities = Some(capabilities);
        snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(
            wire::RecordingPhase::Idle,
        )));

        controller
            .set_expert_raw_threshold(&snapshot, wire::AttributeId::BiasDiffOn, 0)
            .unwrap();
        controller
            .set_expert_raw_threshold(&snapshot, wire::AttributeId::BiasDiffOff, 255)
            .unwrap();

        let draft = controller.configuration().unwrap();
        assert_eq!(draft.biases.diff_on, 0);
        assert_eq!(draft.biases.diff_off, i16::from(u8::MAX));
        assert!(controller.dirty);
        assert_eq!(controller.last_acknowledged, Some(original.clone()));
        assert!(controller.pending.is_none());
        assert!(controller.submitted.is_none());

        let committed = controller.configuration().unwrap().clone();
        assert!(
            controller
                .set_expert_raw_threshold(&snapshot, wire::AttributeId::BiasDiffOn, 256)
                .unwrap_err()
                .contains("0 to 255")
        );
        let mut wrong_profile = snapshot.clone();
        wrong_profile.device_capabilities =
            Some(configuration::evk4_device_capabilities("0.18.2", None).unwrap());
        assert!(
            controller
                .set_expert_raw_threshold(&wrong_profile, wire::AttributeId::BiasDiffOn, 42)
                .unwrap_err()
                .contains("exact native EVK4")
        );
        let mut recording = snapshot.clone();
        recording.diagnostics = Some(diagnostics_with_recording_phase(Some(
            wire::RecordingPhase::Recording,
        )));
        assert!(
            controller
                .set_expert_raw_threshold(&recording, wire::AttributeId::BiasDiffOff, 42)
                .unwrap_err()
                .contains("locked")
        );
        let mut pending = snapshot.clone();
        pending.pending_configuration_request = Some((57, 1));
        assert!(
            controller
                .set_expert_raw_threshold(&pending, wire::AttributeId::BiasDiffOff, 42)
                .unwrap_err()
                .contains("outstanding")
        );
        assert_eq!(controller.configuration(), Some(&committed));
    }

    #[test]
    fn expert_raw_threshold_code_accepts_only_unsigned_byte_values() {
        assert_eq!(parse_raw_threshold_code("0"), Ok(0));
        assert_eq!(parse_raw_threshold_code("255"), Ok(i16::from(u8::MAX)));
        assert!(parse_raw_threshold_code("-1").is_err());
        assert!(parse_raw_threshold_code("256").is_err());
        assert!(parse_raw_threshold_code("1.5").is_err());
    }

    #[test]
    fn raw_bias_editors_fail_closed_without_verified_native_safe_bounds() {
        let caps = capabilities();
        let mut controller = DeviceControlsController::default();
        let original = DeviceSensorConfiguration::default();
        controller.rebase(3, original.clone(), None);
        for (id, _) in BIAS_FIELDS {
            assert!(bias_bounds(&caps, id).is_none());
            let error = controller.set_bias(id, 7, &caps).unwrap_err();
            if id == wire::AttributeId::BiasDiff {
                assert!(error.contains("shared threshold"));
            } else {
                assert!(error.contains("safe bounds"));
            }
            assert_eq!(
                bias_value(controller.configuration().unwrap(), id),
                bias_value(&original, id)
            );
        }
        assert!(
            controller
                .set_bias(wire::AttributeId::BiasPr, 100, &caps)
                .unwrap_err()
                .contains("applicability")
        );
        assert!(
            controller
                .set_bias(wire::AttributeId::BiasDiff, 100, &caps)
                .unwrap_err()
                .contains("shared threshold")
        );
        assert!(
            controller
                .set_bias(wire::AttributeId::BiasFo, -1, &caps)
                .unwrap_err()
                .contains("0–255")
        );
        assert!(
            controller
                .set_bias(wire::AttributeId::BiasFo, 256, &caps)
                .unwrap_err()
                .contains("0–255")
        );
        assert_eq!(format_bias_draft(Some(255)), "255 (raw 0xFF)");
        assert!(format_bias_draft(Some(-1)).contains("not representable"));
        assert_eq!(format_bias_draft(None), "Unavailable");
    }

    #[test]
    fn mask_editing_enforces_canonical_lengths_and_unsigned_words() {
        assert_eq!(
            parse_mask_words(&vec!["0"; 20].join(","), 20)
                .unwrap()
                .len(),
            20
        );
        assert!(parse_mask_words("0, 1", 20).is_err());
        assert!(parse_mask_words(&vec!["0"; 20].join(","), 12).is_err());
        assert!(parse_mask_words(&vec!["-1"; 20].join(","), 20).is_err());
        assert!(parse_mask_words(&vec![u64::MAX.to_string(); 21].join(","), 21).is_ok());
        let mut controller = DeviceControlsController::default();
        controller.rebase(2, DeviceSensorConfiguration::default(), None);
        let valid = vec!["3"; 20].join(",");
        assert!(controller.set_mask(EditTarget::XMask, &valid).is_ok());
        assert_eq!(controller.configuration().unwrap().x_mask, vec![3; 20]);
        assert!(controller.set_mask(EditTarget::XMask, "0, 1").is_err());
    }

    #[test]
    fn optional_rate_limiter_descriptor_default_and_reset_are_none() {
        let caps = capabilities();
        let defaults = default_configuration_from_descriptors(&caps);
        assert_eq!(defaults.rate_limiter, None);
        let mut controller = DeviceControlsController::default();
        controller.rebase(1, defaults, None);
        controller
            .update(|configuration| {
                configuration.rate_limiter = Some(RateLimiter {
                    reference_period_us: 200,
                    maximum_events_per_period: u32::MAX,
                })
            })
            .unwrap();
        controller
            .update(|configuration| configuration.rate_limiter = None)
            .unwrap();
        assert_eq!(controller.configuration().unwrap().rate_limiter, None);
        assert!(
            controller
                .update(
                    |configuration| configuration.rate_limiter = Some(RateLimiter {
                        reference_period_us: 0,
                        maximum_events_per_period: 1
                    })
                )
                .is_err()
        );
    }

    #[test]
    fn descriptor_absence_is_checked_before_optional_default_value() {
        let caps = capabilities();
        let descriptor = caps
            .attributes
            .iter()
            .find(|item| item.id == wire::AttributeId::RateLimiter)
            .unwrap();
        assert!(descriptor.default_is_absent);
        assert!(descriptor.default_value.is_none());
        assert!(
            format_descriptor_default(descriptor)
                .starts_with("None (descriptor says default is absent)")
        );
        assert_eq!(
            default_configuration_from_descriptors(&caps).rate_limiter,
            None
        );
    }

    #[test]
    fn live_source_phase_and_recording_diagnostics_gate_sensor_writes() {
        assert!(source_write_policy(
            Some(Source::Camera),
            &Phase::Running,
            true,
            Some(wire::RecordingPhase::Idle)
        ));
        assert!(!source_write_policy(
            Some(Source::Synthetic),
            &Phase::Running,
            true,
            None
        ));
        assert!(!source_write_policy(
            Some(Source::Replay),
            &Phase::Running,
            true,
            None
        ));
        for phase in [
            Phase::Starting,
            Phase::Stopping,
            Phase::Completed,
            Phase::Error,
            Phase::Idle,
        ] {
            assert!(!source_write_policy(
                Some(Source::Camera),
                &phase,
                true,
                Some(wire::RecordingPhase::Idle)
            ));
        }
        for phase in [
            wire::RecordingPhase::Starting,
            wire::RecordingPhase::Recording,
            wire::RecordingPhase::Flushing,
            wire::RecordingPhase::Failed,
        ] {
            assert!(!source_write_policy(
                Some(Source::Camera),
                &Phase::Running,
                true,
                Some(phase)
            ));
        }
    }

    #[test]
    fn unknown_live_recording_phase_blocks_controller_edits_apply_and_default_staging() {
        let mut state = configuration_state(4, 1, 0, wire::ApplyStatus::Pending);
        state.recording.phase = wire::RecordingPhase::Idle;
        let mut snapshot = live_camera_snapshot(state.clone());
        snapshot.device_capabilities = Some(capabilities());
        snapshot.diagnostics = Some(diagnostics_with_recording_phase(None));
        snapshot.acknowledged_configuration = Some(state.requested.clone());
        let mut controller = DeviceControlsController::default();
        controller.rebase(
            state.session_generation,
            state.requested.clone(),
            Some(state.requested.clone()),
        );
        let original = controller.configuration().unwrap().clone();

        assert_eq!(snapshot.diagnostics.as_ref().unwrap().recording.phase, None);
        assert_eq!(
            snapshot
                .configuration_state
                .as_ref()
                .map(|state| state.recording.phase),
            Some(wire::RecordingPhase::Idle)
        );
        assert!(!writes_allowed(&snapshot));
        assert!(
            controller
                .update_when_writable(&snapshot, |configuration| {
                    configuration.enable_output = !configuration.enable_output
                })
                .unwrap_err()
                .contains("locked")
        );
        assert!(
            controller
                .apply(&Supervisor::new(), &snapshot)
                .unwrap_err()
                .contains("unavailable")
        );
        assert!(
            controller
                .stage_driver_defaults(&snapshot)
                .unwrap_err()
                .contains("confirmed idle")
        );
        assert_eq!(controller.configuration(), Some(&original));
        assert!(!controller.dirty);
        assert_eq!(controller.pending, None);
    }

    #[test]
    fn missing_live_recording_diagnostics_block_controller_edits_apply_and_default_staging() {
        let mut state = configuration_state(5, 1, 0, wire::ApplyStatus::NotRequested);
        state.recording.phase = wire::RecordingPhase::Idle;
        let mut snapshot = live_camera_snapshot(state.clone());
        snapshot.device_capabilities = Some(capabilities());
        let acknowledged = state.requested.clone();
        snapshot.acknowledged_configuration = Some(acknowledged.clone());
        let mut controller = DeviceControlsController::default();
        controller.rebase(
            state.session_generation,
            state.requested,
            Some(acknowledged),
        );
        let original = controller.configuration().unwrap().clone();

        assert_eq!(snapshot.diagnostics, None);
        assert_eq!(
            snapshot
                .configuration_state
                .as_ref()
                .map(|state| state.recording.phase),
            Some(wire::RecordingPhase::Idle)
        );
        assert!(!writes_allowed(&snapshot));
        assert!(
            controller
                .update_when_writable(&snapshot, |configuration| {
                    configuration.enable_output = !configuration.enable_output
                })
                .unwrap_err()
                .contains("locked")
        );
        assert_eq!(controller.configuration(), Some(&original));
        assert!(!controller.dirty);
        assert!(
            controller
                .apply(&Supervisor::new(), &snapshot)
                .unwrap_err()
                .contains("unavailable")
        );
        assert!(
            controller
                .stage_driver_defaults(&snapshot)
                .unwrap_err()
                .contains("confirmed idle")
        );
        assert_eq!(controller.configuration(), Some(&original));
        assert!(!controller.dirty);
        assert_eq!(controller.pending, None);
    }

    #[test]
    fn grouped_controls_keep_open_time_sensor_fields_read_only_and_display_host_scoped() {
        let caps = capabilities();
        for id in [
            wire::AttributeId::Clock,
            wire::AttributeId::EnableExternalTrigger,
            wire::AttributeId::RateLimiter,
        ] {
            let descriptor = caps
                .attributes
                .iter()
                .find(|attribute| attribute.id == id)
                .unwrap();
            assert!(requires_reopen(id));
            assert_eq!(descriptor.change_mode, wire::ChangeMode::ReopenRequired);
            assert!(!descriptor_live_writable(descriptor));
            assert!(
                descriptor_control_status(Some(descriptor), true).contains("Requires reopening")
            );
        }
        for id in [
            wire::AttributeId::XMask,
            wire::AttributeId::YMask,
            wire::AttributeId::PixelMask,
        ] {
            let descriptor = caps
                .attributes
                .iter()
                .find(|attribute| attribute.id == id)
                .unwrap();
            assert!(descriptor_live_writable(descriptor));
            assert!(descriptor_control_status(Some(descriptor), true).contains("draft"));
            assert!(descriptor_control_status(Some(descriptor), false).contains("Locked"));
        }
        let diff = caps
            .attributes
            .iter()
            .find(|attribute| attribute.id == wire::AttributeId::BiasDiffOn)
            .unwrap();
        assert!(
            bias_control_status(wire::AttributeId::BiasDiffOn, Some(diff), None, true)
                .contains("safe bounds unknown")
        );
        assert!(
            bias_control_status(wire::AttributeId::BiasDiff, None, None, true)
                .contains("Shared threshold reference")
        );

        let mut state = configuration_state(14, 1, 0, wire::ApplyStatus::NotRequested);
        state.recording.phase = wire::RecordingPhase::Idle;
        let mut snapshot = live_camera_snapshot(state);
        snapshot.source = Some(Source::Synthetic);
        snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(
            wire::RecordingPhase::Idle,
        )));
        let mut sensor = DeviceControlsController::default();
        sensor.rebase(14, DeviceSensorConfiguration::default(), None);
        assert!(!writes_allowed(&snapshot));
        assert!(
            sensor
                .update_when_writable(&snapshot, |configuration| {
                    configuration.enable_output = false
                })
                .unwrap_err()
                .contains("locked")
        );
        let mut display = DisplayControlsController::default();
        display.sync(&snapshot);
        display.stage(|settings| settings.display_mode = wire::DisplayMode::Automatic);
        assert!(display.dirty);
        assert_eq!(
            display.draft.as_ref().map(|settings| settings.display_mode),
            Some(wire::DisplayMode::Automatic)
        );
    }

    #[test]
    fn controller_separates_live_apply_from_open_time_reconnect_queue_requests() {
        let original = DeviceSensorConfiguration::default();
        let mut state = configuration_state(71, 1, 1, wire::ApplyStatus::AppliedUnverified);
        state.current = Some(original.clone());
        state.current_origin = wire::ValueOrigin::ApplicationShadow;
        state.applied = Some(original.clone());
        state.applied_origin = wire::ValueOrigin::ApplicationShadow;
        state.readback_mode = wire::ReadbackMode::ApplicationShadow;
        let mut snapshot = live_camera_snapshot(state.clone());
        snapshot.device_capabilities =
            Some(configuration::evk4_device_capabilities("0.17.0", None).unwrap());
        snapshot.acknowledged_configuration = Some(original.clone());
        snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(
            wire::RecordingPhase::Idle,
        )));
        let supervisor = Supervisor::new();
        let receiver = supervisor.install_test_control_channel(snapshot.clone());
        let mut controller = DeviceControlsController::default();
        controller.rebase(71, original.clone(), Some(original.clone()));
        controller
            .update(|configuration| {
                configuration.enable_output = false;
                configuration.clock = wire::ClockValue::External;
                configuration.enable_external_trigger = false;
                configuration.rate_limiter = Some(RateLimiter {
                    reference_period_us: 31,
                    maximum_events_per_period: 4_000_000,
                });
            })
            .unwrap();
        assert!(controller.may_apply_live(&snapshot));
        assert!(!controller.may_apply_reopen(&snapshot));

        controller.apply(&supervisor, &snapshot).unwrap();
        let crate::process_supervisor::Control::Configuration(
            live_packet,
            live_generation,
            live_request,
        ) = receiver.try_recv().unwrap()
        else {
            panic!("live sensor request was not sent through the supervisor queue");
        };
        assert_eq!((live_generation, live_request), (71, 2));
        let live = configuration::decode_configuration_state(&live_packet, Some(71), Some(1), None)
            .unwrap();
        assert!(!live.requested.enable_output);
        assert_eq!(live.requested.clock, wire::ClockValue::Internal);
        assert!(live.requested.enable_external_trigger);
        assert_eq!(live.requested.rate_limiter, None);

        let mut returned = supervisor.snapshot().configuration_state.unwrap();
        returned.apply_status = wire::ApplyStatus::DriverCallReturned;
        supervisor
            .accept_worker_configuration_state_for_test(returned)
            .unwrap();
        snapshot = supervisor.snapshot();
        controller.sync(&snapshot);
        assert_eq!(controller.last_acknowledged, Some(original.clone()));
        assert!(controller.dirty);
        assert!(controller.may_apply_reopen(&snapshot));

        controller.apply_reopen(&supervisor, &snapshot).unwrap();
        let crate::process_supervisor::Control::Configuration(
            reopen_packet,
            reopen_generation,
            reopen_request,
        ) = receiver.try_recv().unwrap()
        else {
            panic!("open-time settings did not use the camera-reopen queue route");
        };
        assert_eq!((reopen_generation, reopen_request), (71, 3));
        let reopened =
            configuration::decode_configuration_state(&reopen_packet, Some(71), Some(2), None)
                .unwrap();
        assert!(!reopened.requested.enable_output);
        assert_eq!(reopened.requested.clock, wire::ClockValue::External);
        assert!(!reopened.requested.enable_external_trigger);
        assert_eq!(
            reopened.requested.rate_limiter,
            Some(RateLimiter {
                reference_period_us: 31,
                maximum_events_per_period: 4_000_000,
            })
        );
        assert_eq!(
            reopened.applied,
            Some(DeviceSensorConfiguration {
                enable_output: true,
                ..original
            })
        );
        assert_eq!(
            reopened.readback_mode,
            wire::ReadbackMode::ApplicationShadow
        );
    }

    #[test]
    fn driver_call_return_finishes_submission_without_promoting_it_to_applied_state() {
        let acknowledged = DeviceSensorConfiguration::default();
        let mut requested = acknowledged.clone();
        requested.enable_output = false;
        let mut controller = DeviceControlsController::default();
        controller.rebase(21, acknowledged.clone(), Some(acknowledged.clone()));
        controller.draft = Some(requested.clone());
        controller.pending = Some((21, 2));
        controller.pending_configuration = Some(requested.clone());
        controller.dirty = true;

        let mut returned = configuration_state(21, 2, 1, wire::ApplyStatus::DriverCallReturned);
        returned.requested = requested.clone();
        returned.current = Some(acknowledged.clone());
        returned.current_origin = wire::ValueOrigin::ApplicationShadow;
        returned.applied = Some(acknowledged.clone());
        returned.applied_origin = wire::ValueOrigin::ApplicationShadow;
        returned.readback_mode = wire::ReadbackMode::ApplicationShadow;
        let mut snapshot = camera_request_snapshot(returned.clone(), acknowledged.clone(), None);

        controller.sync(&snapshot);

        assert_eq!(controller.pending, None);
        assert_eq!(controller.pending_for_ui(&snapshot), None);
        assert_eq!(controller.submitted, Some((21, 2)));
        assert_eq!(controller.submitted_configuration, Some(requested.clone()));
        assert_eq!(controller.last_acknowledged, Some(acknowledged.clone()));
        assert_eq!(controller.configuration(), Some(&requested));
        assert!(!controller.dirty);
        assert!(controller.may_submit_after_result(&snapshot));
        let mut pending_status = snapshot.clone();
        pending_status
            .configuration_state
            .as_mut()
            .unwrap()
            .apply_status = wire::ApplyStatus::Pending;
        assert!(!controller.may_submit_after_result(&pending_status));
        let mut stale_result = snapshot.clone();
        stale_result.configuration_state = Some(configuration_state(
            20,
            2,
            1,
            wire::ApplyStatus::DriverCallReturned,
        ));
        assert!(!controller.may_submit_after_result(&stale_result));
        assert_eq!(
            snapshot.configuration_state.as_ref().unwrap().applied,
            Some(acknowledged.clone())
        );
        assert_eq!(
            snapshot.acknowledged_configuration,
            Some(acknowledged.clone())
        );

        let matching_snapshot = snapshot.clone();
        snapshot.pending_configuration_request = Some((21, 2));
        controller.sync(&snapshot);
        assert_eq!(controller.pending, None);
        assert_eq!(controller.pending_for_ui(&snapshot), Some((21, 2)));
        assert_eq!(controller.submitted, Some((21, 2)));
        assert_eq!(controller.last_acknowledged, Some(acknowledged.clone()));
        assert_eq!(controller.configuration(), Some(&requested));
        let mut newer_pending_snapshot = snapshot.clone();
        newer_pending_snapshot.pending_configuration_request = Some((21, 3));
        assert_eq!(
            controller.pending_for_ui(&newer_pending_snapshot),
            Some((21, 3))
        );

        let mut edited_while_submitted = controller.clone();
        edited_while_submitted
            .update_when_writable(&matching_snapshot, |configuration| {
                configuration.mask_intersection_only = true;
            })
            .unwrap();
        assert!(edited_while_submitted.dirty);
        let admission_error = edited_while_submitted
            .apply(&Supervisor::new(), &matching_snapshot)
            .unwrap_err();
        assert!(
            admission_error.contains("physical camera controls require a ready, active camera")
        );
        let stale_error = edited_while_submitted
            .apply(&Supervisor::new(), &stale_result)
            .unwrap_err();
        assert!(stale_error.contains("matching camera driver-call return is required"));
        let pending_status_error = edited_while_submitted
            .apply(&Supervisor::new(), &pending_status)
            .unwrap_err();
        assert!(pending_status_error.contains("matching camera driver-call return is required"));
        assert_eq!(edited_while_submitted.pending, None);
        assert_eq!(edited_while_submitted.submitted, Some((21, 2)));
        let pending_error = edited_while_submitted
            .apply(&Supervisor::new(), &snapshot)
            .unwrap_err();
        assert!(pending_error.contains("Waiting for the outstanding configuration submission"));
        assert_eq!(edited_while_submitted.pending, None);
        assert_eq!(
            edited_while_submitted.last_acknowledged,
            Some(acknowledged.clone())
        );

        let mut recording_snapshot = matching_snapshot.clone();
        recording_snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(
            wire::RecordingPhase::Recording,
        )));
        let recording_error = edited_while_submitted
            .apply(&Supervisor::new(), &recording_snapshot)
            .unwrap_err();
        assert!(recording_error.contains("recording is locked"));
        assert_eq!(edited_while_submitted.pending, None);
        assert_eq!(edited_while_submitted.submitted, Some((21, 2)));
        assert_eq!(
            edited_while_submitted.last_acknowledged,
            Some(acknowledged.clone())
        );

        let mut unknown_recording = matching_snapshot.clone();
        unknown_recording.diagnostics = None;
        assert!(
            edited_while_submitted
                .apply(&Supervisor::new(), &unknown_recording)
                .unwrap_err()
                .contains("recording is locked")
        );
        let mut disconnected = matching_snapshot.clone();
        disconnected.phase = Phase::Error;
        assert!(
            edited_while_submitted
                .apply(&Supervisor::new(), &disconnected)
                .unwrap_err()
                .contains("recording is locked")
        );

        let mut applied = returned;
        applied.apply_status = wire::ApplyStatus::AppliedUnverified;
        applied.acknowledged_request_id = applied.request_id;
        applied.applied = Some(requested.clone());
        applied.applied_origin = wire::ValueOrigin::ApplicationShadow;
        let applied_snapshot = camera_request_snapshot(applied, requested.clone(), None);
        controller.sync(&applied_snapshot);
        assert_eq!(controller.pending, None);
        assert_eq!(controller.submitted, None);
        assert_eq!(controller.last_acknowledged, Some(requested.clone()));
        assert_eq!(controller.configuration(), Some(&requested));
        assert!(!controller.dirty);
        edited_while_submitted.sync(&applied_snapshot);
        assert_eq!(edited_while_submitted.submitted, None);
        assert_eq!(edited_while_submitted.last_acknowledged, Some(requested));
        assert!(edited_while_submitted.dirty);
        assert_ne!(
            edited_while_submitted.configuration(),
            edited_while_submitted.last_acknowledged.as_ref()
        );
    }

    #[test]
    fn display_driver_return_is_submitted_not_applied_until_terminal_state_arrives() {
        let acknowledged = configuration::VisualizationSettings::default();
        let mut requested = acknowledged.clone();
        requested.display_mode = wire::DisplayMode::Automatic;
        let mut controller = DisplayControlsController {
            session_generation: Some(41),
            draft: Some(requested.clone()),
            last_acknowledged: Some(acknowledged.clone()),
            pending: Some((41, 7)),
            pending_settings: Some(requested.clone()),
            dirty: true,
            ..DisplayControlsController::default()
        };
        let mut returned = configuration_state(41, 7, 1, wire::ApplyStatus::DriverCallReturned);
        returned.visualization = requested.clone();
        let mut snapshot = Snapshot {
            phase: Phase::Running,
            source: Some(Source::Replay),
            configuration_state: Some(returned.clone()),
            ..Snapshot::default()
        };

        controller.sync(&snapshot);

        assert_eq!(controller.pending, None);
        assert_eq!(controller.pending_for_ui(&snapshot), None);
        assert_eq!(controller.submitted, Some((41, 7)));
        assert_eq!(controller.submitted_settings, Some(requested.clone()));
        assert_eq!(controller.last_acknowledged, Some(acknowledged.clone()));
        assert_eq!(controller.draft, Some(requested.clone()));
        assert!(!controller.dirty);
        assert!(controller.may_submit_after_result(&snapshot));
        let mut pending_status = snapshot.clone();
        pending_status
            .configuration_state
            .as_mut()
            .unwrap()
            .apply_status = wire::ApplyStatus::Pending;
        assert!(!controller.may_submit_after_result(&pending_status));
        let mut stale_result = snapshot.clone();
        stale_result.configuration_state = Some(configuration_state(
            40,
            7,
            1,
            wire::ApplyStatus::DriverCallReturned,
        ));
        assert!(!controller.may_submit_after_result(&stale_result));

        let matching_snapshot = snapshot.clone();
        snapshot.pending_configuration_request = Some((41, 7));
        controller.sync(&snapshot);
        assert_eq!(controller.pending, None);
        assert_eq!(controller.pending_for_ui(&snapshot), Some((41, 7)));
        assert_eq!(controller.submitted, Some((41, 7)));
        assert_eq!(controller.last_acknowledged, Some(acknowledged.clone()));
        assert_eq!(controller.draft, Some(requested.clone()));

        let mut edited_while_submitted = controller.clone();
        edited_while_submitted.stage(|settings| {
            settings.display_mode = wire::DisplayMode::Manual;
        });
        assert!(edited_while_submitted.dirty);
        let admission_error = edited_while_submitted
            .apply(&Supervisor::new(), &matching_snapshot)
            .unwrap_err();
        assert!(
            admission_error.contains("physical camera controls require a ready, active camera")
        );
        assert!(
            edited_while_submitted
                .apply(&Supervisor::new(), &stale_result)
                .unwrap_err()
                .contains("matching display driver-call return is required")
        );
        assert!(
            edited_while_submitted
                .apply(&Supervisor::new(), &pending_status)
                .unwrap_err()
                .contains("matching display driver-call return is required")
        );
        assert_eq!(edited_while_submitted.pending, None);
        assert_eq!(edited_while_submitted.submitted, Some((41, 7)));
        let pending_error = edited_while_submitted
            .apply(&Supervisor::new(), &snapshot)
            .unwrap_err();
        assert!(pending_error.contains("Wait for the outstanding display submission status"));
        assert_eq!(
            edited_while_submitted.last_acknowledged,
            Some(acknowledged.clone())
        );

        let mut reverted_while_submitted = controller.clone();
        reverted_while_submitted.revert().unwrap();
        assert_eq!(reverted_while_submitted.draft, Some(acknowledged));
        assert!(reverted_while_submitted.dirty);

        returned.apply_status = wire::ApplyStatus::AppliedUnverified;
        returned.acknowledged_request_id = returned.request_id;
        snapshot.configuration_state = Some(returned);
        snapshot.pending_configuration_request = None;
        controller.sync(&snapshot);
        assert_eq!(controller.pending, None);
        assert_eq!(controller.submitted, None);
        assert_eq!(controller.last_acknowledged, Some(requested.clone()));
        assert_eq!(controller.draft, Some(requested.clone()));
        assert!(!controller.dirty);

        for mut edited in [edited_while_submitted, reverted_while_submitted] {
            edited.sync(&snapshot);
            assert_eq!(edited.pending, None);
            assert_eq!(edited.submitted, None);
            assert_eq!(edited.last_acknowledged, Some(requested.clone()));
            assert_eq!(
                edited.draft.as_ref().unwrap().display_mode,
                wire::DisplayMode::Manual
            );
            assert!(edited.dirty);
        }
    }

    #[test]
    fn display_supersession_and_disconnect_preserve_requested_and_acknowledged_state() {
        let acknowledged = configuration::VisualizationSettings::default();
        let mut submitted = acknowledged.clone();
        submitted.display_mode = wire::DisplayMode::Automatic;
        let controller = DisplayControlsController {
            session_generation: Some(42),
            draft: Some(submitted.clone()),
            last_acknowledged: Some(acknowledged.clone()),
            submitted: Some((42, 6)),
            submitted_settings: Some(submitted.clone()),
            ..DisplayControlsController::default()
        };
        let mut newer = configuration_state(42, 7, 6, wire::ApplyStatus::Pending);
        newer.visualization = acknowledged.clone();
        let mut snapshot = Snapshot {
            phase: Phase::Running,
            source: Some(Source::Replay),
            configuration_state: Some(newer),
            pending_configuration_request: Some((42, 7)),
            ..Snapshot::default()
        };
        let mut controller = controller;

        controller.sync(&snapshot);

        assert_eq!(controller.pending, Some((42, 7)));
        assert_eq!(controller.submitted, None);
        assert_eq!(controller.pending_for_ui(&snapshot), Some((42, 7)));
        assert_eq!(controller.draft, Some(acknowledged.clone()));
        assert_eq!(controller.last_acknowledged, Some(acknowledged.clone()));
        assert!(
            controller
                .error
                .as_deref()
                .unwrap()
                .contains("superseded by request 7")
        );

        let mut stale_return = configuration_state(42, 6, 6, wire::ApplyStatus::DriverCallReturned);
        stale_return.visualization = submitted;
        snapshot.configuration_state = Some(stale_return);
        controller.sync(&snapshot);
        assert_eq!(controller.pending, Some((42, 7)));
        assert_eq!(controller.last_acknowledged, Some(acknowledged.clone()));
        assert_eq!(controller.draft, Some(acknowledged.clone()));

        let disconnected = Snapshot {
            phase: Phase::Error,
            source: Some(Source::Replay),
            configuration_error: Some("replay closed".into()),
            ..Snapshot::default()
        };
        controller.sync(&disconnected);
        assert_eq!(controller.pending, None);
        assert_eq!(controller.draft, Some(acknowledged.clone()));
        assert_eq!(controller.last_acknowledged, Some(acknowledged));
        assert!(!controller.dirty);
        assert_eq!(controller.error.as_deref(), Some("replay closed"));
    }

    #[test]
    fn driver_return_followed_by_rejection_retains_acknowledged_values_and_failed_draft() {
        for status in [wire::ApplyStatus::Failed, wire::ApplyStatus::Rejected] {
            let acknowledged = DeviceSensorConfiguration::default();
            let mut requested = acknowledged.clone();
            requested.enable_output = false;
            let mut controller = DeviceControlsController::default();
            controller.rebase(22, acknowledged.clone(), Some(acknowledged.clone()));
            controller.draft = Some(requested.clone());
            controller.pending = Some((22, 2));
            controller.pending_configuration = Some(requested.clone());
            controller.dirty = true;

            let mut returned = configuration_state(22, 2, 1, wire::ApplyStatus::DriverCallReturned);
            returned.requested = requested.clone();
            let returned_snapshot = camera_request_snapshot(returned, acknowledged.clone(), None);
            controller.sync(&returned_snapshot);
            assert_eq!(controller.pending, None);
            assert_eq!(controller.submitted, Some((22, 2)));
            assert_eq!(controller.last_acknowledged, Some(acknowledged.clone()));

            let mut terminal = configuration_state(22, 2, 1, status);
            terminal.requested = requested.clone();
            terminal.error = Some(format!("{status:?} after driver return"));
            let error = terminal.error.clone();
            let mut terminal_snapshot =
                camera_request_snapshot(terminal, acknowledged.clone(), None);
            terminal_snapshot.configuration_error = error.clone();
            controller.sync(&terminal_snapshot);

            assert_eq!(controller.pending, None);
            assert_eq!(controller.submitted, None);
            assert_eq!(controller.last_acknowledged, Some(acknowledged));
            assert_eq!(controller.configuration(), Some(&requested));
            assert!(controller.dirty);
            assert_eq!(controller.error, error);
        }
    }

    #[test]
    fn stale_and_superseded_returns_never_clear_a_newer_busy_request() {
        let acknowledged = DeviceSensorConfiguration::default();
        let mut first_request = acknowledged.clone();
        first_request.enable_output = false;
        let mut second_request = acknowledged.clone();
        second_request.mask_intersection_only = true;
        let mut controller = DeviceControlsController::default();
        controller.rebase(32, acknowledged.clone(), Some(acknowledged.clone()));
        controller.draft = Some(first_request.clone());
        controller.pending = Some((32, 4));
        controller.pending_configuration = Some(first_request.clone());
        controller.dirty = true;

        let mut stale_return = configuration_state(32, 3, 3, wire::ApplyStatus::DriverCallReturned);
        stale_return.requested = first_request.clone();
        let stale_snapshot =
            camera_request_snapshot(stale_return, acknowledged.clone(), Some((32, 4)));
        controller.sync(&stale_snapshot);
        assert_eq!(controller.pending, Some((32, 4)));
        assert_eq!(controller.submitted, None);
        assert_eq!(controller.last_acknowledged, Some(acknowledged.clone()));
        assert_eq!(controller.configuration(), Some(&first_request));

        let mut newer_state = configuration_state(32, 5, 0, wire::ApplyStatus::Pending);
        newer_state.requested = second_request.clone();
        let newer_snapshot =
            camera_request_snapshot(newer_state, acknowledged.clone(), Some((32, 5)));
        controller.sync(&newer_snapshot);
        assert_eq!(controller.pending, Some((32, 5)));
        assert_eq!(controller.configuration(), Some(&second_request));
        assert!(
            controller
                .error
                .as_deref()
                .unwrap()
                .contains("superseded by request 5")
        );

        let mut superseded_return =
            configuration_state(32, 4, 4, wire::ApplyStatus::DriverCallReturned);
        superseded_return.requested = first_request;
        let superseded_snapshot =
            camera_request_snapshot(superseded_return, acknowledged.clone(), Some((32, 5)));
        controller.sync(&superseded_snapshot);
        assert_eq!(controller.pending, Some((32, 5)));
        assert_eq!(controller.submitted, None);
        assert_eq!(controller.last_acknowledged, Some(acknowledged));
        assert_eq!(controller.configuration(), Some(&second_request));
    }

    #[test]
    fn disconnect_clears_unconfirmed_busy_state_and_retains_last_acknowledged_draft() {
        let acknowledged = DeviceSensorConfiguration::default();
        let mut requested = acknowledged.clone();
        requested.enable_output = false;
        let mut controller = DeviceControlsController::default();
        controller.rebase(33, acknowledged.clone(), Some(acknowledged.clone()));
        controller.draft = Some(requested.clone());
        controller.pending = Some((33, 2));
        controller.pending_configuration = Some(requested.clone());
        controller.dirty = true;
        let snapshot = Snapshot {
            phase: Phase::Error,
            source: Some(Source::Camera),
            configuration_error: Some("camera disconnected".into()),
            ..Snapshot::default()
        };

        controller.sync(&snapshot);

        assert_eq!(controller.pending, None);
        assert_eq!(controller.pending_configuration, None);
        assert_eq!(controller.submitted, None);
        assert_eq!(controller.last_acknowledged, Some(acknowledged));
        assert_eq!(controller.configuration(), Some(&requested));
        assert!(controller.dirty);
        assert_eq!(controller.error.as_deref(), Some("camera disconnected"));
    }

    #[test]
    fn matching_failed_and_rejected_terminal_acks_clear_pending_and_allow_retry_or_revert() {
        for status in [wire::ApplyStatus::Failed, wire::ApplyStatus::Rejected] {
            let acknowledged = DeviceSensorConfiguration::default();
            let mut rejected_draft = acknowledged.clone();
            rejected_draft.enable_output = false;
            let mut controller = DeviceControlsController::default();
            controller.rebase(9, rejected_draft.clone(), Some(acknowledged.clone()));
            controller.dirty = true;
            controller.pending = Some((9, 2));
            let mut state = configuration_state(9, 2, 0, status);
            state.requested = rejected_draft.clone();
            state.error = Some(format!("{status:?} from the backend"));
            let mut snapshot = live_camera_snapshot(state);
            snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(
                wire::RecordingPhase::Idle,
            )));
            snapshot.acknowledged_configuration = Some(acknowledged.clone());
            snapshot.configuration_error = Some(format!("{status:?} from the backend"));

            controller.sync(&snapshot);

            assert_eq!(controller.pending, None);
            assert_eq!(controller.last_acknowledged, Some(acknowledged.clone()));
            assert_eq!(controller.configuration(), Some(&rejected_draft));
            assert!(controller.dirty);
            assert_eq!(controller.error, snapshot.configuration_error);
            let retry = controller.apply(&Supervisor::new(), &snapshot).unwrap_err();
            assert!(retry.contains("physical camera controls require"));
            assert_eq!(controller.pending, None);
            controller.revert().unwrap();
            assert_eq!(controller.configuration(), Some(&acknowledged));
            assert!(!controller.dirty);
        }
    }

    #[test]
    fn unmatched_stale_ack_does_not_clear_a_newer_local_request_or_replace_shadow() {
        let acknowledged = DeviceSensorConfiguration::default();
        let mut stale_shadow = acknowledged.clone();
        stale_shadow.enable_output = false;
        let mut draft = acknowledged.clone();
        draft.mask_intersection_only = true;
        let mut controller = DeviceControlsController::default();
        controller.rebase(12, draft.clone(), Some(acknowledged.clone()));
        controller.pending = Some((12, 5));
        controller.dirty = true;
        let mut stale = configuration_state(12, 4, 4, wire::ApplyStatus::AppliedUnverified);
        stale.applied = Some(stale_shadow.clone());
        let mut snapshot = live_camera_snapshot(stale);
        snapshot.acknowledged_configuration = Some(stale_shadow);

        controller.sync(&snapshot);

        assert_eq!(controller.pending, Some((12, 5)));
        assert_eq!(controller.last_acknowledged, Some(acknowledged));
        assert_eq!(controller.configuration(), Some(&draft));
        assert!(controller.dirty);
    }

    #[test]
    fn compiled_defaults_are_available_only_for_supported_live_controls() {
        let native = configuration::evk4_device_capabilities("0.17.0", None).unwrap();
        let unqualified = capabilities();
        for id in [
            wire::AttributeId::XMask,
            wire::AttributeId::YMask,
            wire::AttributeId::PixelMask,
            wire::AttributeId::MaskIntersectionOnly,
            wire::AttributeId::EnableOutput,
        ] {
            assert!(has_driver_default(&native, id), "{id:?}");
            assert!(!has_driver_default(&unqualified, id), "{id:?}");
        }
        for id in [
            wire::AttributeId::BiasDiffOn,
            wire::AttributeId::BiasDiffOff,
            wire::AttributeId::Clock,
            wire::AttributeId::EnableExternalTrigger,
            wire::AttributeId::RateLimiter,
            wire::AttributeId::RingLength,
        ] {
            assert!(!has_driver_default(&native, id), "{id:?}");
        }
    }

    #[test]
    fn staging_defaults_keeps_unqualified_biases_and_open_time_settings_unchanged() {
        let mut caps = configuration::evk4_device_capabilities("0.17.0", None).unwrap();
        let pr = caps
            .attributes
            .iter_mut()
            .find(|attribute| attribute.id == wire::AttributeId::BiasPr)
            .unwrap();
        pr.bounds.knowledge = wire::ConstraintKnowledge::Unknown;
        pr.bounds.minimum = None;
        pr.bounds.maximum = None;
        let output = caps
            .attributes
            .iter_mut()
            .find(|attribute| attribute.id == wire::AttributeId::EnableOutput)
            .unwrap();
        output.writable = false;
        let trigger = caps
            .attributes
            .iter_mut()
            .find(|attribute| attribute.id == wire::AttributeId::EnableExternalTrigger)
            .unwrap();
        trigger.default_value = None;
        let clock = caps
            .attributes
            .iter_mut()
            .find(|attribute| attribute.id == wire::AttributeId::Clock)
            .unwrap();
        clock.change_mode = wire::ChangeMode::ReopenRequired;

        let mut draft = DeviceSensorConfiguration::default();
        draft.biases.pr = 42;
        draft.biases.fo = 42;
        draft.x_mask = vec![1; 20];
        draft.y_mask = vec![1; 12];
        draft.pixel_mask = vec![0; 21];
        draft.pixel_mask[0] = 42;
        draft.enable_output = false;
        draft.enable_external_trigger = false;
        draft.clock = wire::ClockValue::External;
        draft.rate_limiter = Some(RateLimiter {
            reference_period_us: 1,
            maximum_events_per_period: 1,
        });
        let mut controller = DeviceControlsController::default();
        controller.rebase(3, draft, None);
        let mut snapshot =
            live_camera_snapshot(configuration_state(3, 1, 0, wire::ApplyStatus::Pending));
        snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(
            wire::RecordingPhase::Idle,
        )));
        snapshot.device_capabilities = Some(caps);

        controller.stage_driver_defaults(&snapshot).unwrap();

        let staged = controller.configuration().unwrap();
        assert_eq!(staged.biases.pr, 42);
        assert_eq!(staged.biases.fo, 42);
        assert_eq!(staged.x_mask, vec![0; 20]);
        assert_eq!(staged.y_mask, vec![0; 12]);
        assert_eq!(staged.pixel_mask, vec![0; 21]);
        assert!(!staged.enable_output);
        assert!(!staged.enable_external_trigger);
        assert_eq!(staged.clock, wire::ClockValue::External);
        assert_eq!(
            staged.rate_limiter,
            Some(RateLimiter {
                reference_period_us: 1,
                maximum_events_per_period: 1,
            })
        );
        assert!(!has_driver_default(
            &capabilities(),
            wire::AttributeId::BiasFo
        ));
        assert!(!has_driver_default(
            &capabilities(),
            wire::AttributeId::Clock
        ));
        assert!(!has_driver_default(
            &capabilities(),
            wire::AttributeId::EnableExternalTrigger
        ));
        assert!(!has_driver_default(
            &capabilities(),
            wire::AttributeId::RateLimiter
        ));
        assert!(controller.dirty);
    }

    #[test]
    fn transport_projection_uses_active_values_and_keeps_descriptor_defaults_separate() {
        let transport = configuration::TransportOptions {
            iterator_timeout_seconds: Some(0.5),
            raw: true,
            serial_selector: Some("camera-serial".into()),
            address_selector: Some("usb:3".into()),
            ring: configuration::RingConfiguration {
                buffer_length: 262144,
                ring_length: 8192,
                parallel_submissions: 64,
            },
            iterator_maximum_raw_packets: 128,
        };
        assert_eq!(
            transport_value(&transport, wire::AttributeId::RingBufferLength).as_deref(),
            Some("262144")
        );
        assert_eq!(
            transport_value(&transport, wire::AttributeId::RingLength).as_deref(),
            Some("8192")
        );
        assert_eq!(
            transport_value(&transport, wire::AttributeId::ParallelSubmissions).as_deref(),
            Some("64")
        );
        assert_eq!(
            transport_value(&transport, wire::AttributeId::IteratorMaximumRawPackets).as_deref(),
            Some("128")
        );
        assert_eq!(
            transport_value(&transport, wire::AttributeId::IteratorTimeout).as_deref(),
            Some("0.5 s")
        );
        assert_eq!(
            transport_value(&transport, wire::AttributeId::RawPackets).as_deref(),
            Some("true")
        );
        assert_eq!(
            transport_value(&transport, wire::AttributeId::SerialSelector).as_deref(),
            Some("camera-serial")
        );
        assert_eq!(
            transport_value(&transport, wire::AttributeId::AddressSelector).as_deref(),
            Some("usb:3")
        );
        let caps = capabilities();
        let default = caps
            .attributes
            .iter()
            .find(|attribute| attribute.id == wire::AttributeId::RingBufferLength)
            .unwrap();
        assert_eq!(
            format_descriptor_default(default),
            "UInt64(32768) · HostTransport"
        );
    }

    #[test]
    fn generation_rebase_discards_dirty_draft_and_revert_uses_acknowledged_shadow() {
        let acknowledged = DeviceSensorConfiguration::default();
        let mut changed = acknowledged.clone();
        changed.enable_output = false;
        let mut controller = DeviceControlsController::default();
        controller.rebase(10, changed, Some(acknowledged.clone()));
        controller.dirty = true;
        controller.rebase(
            11,
            DeviceSensorConfiguration::default(),
            Some(acknowledged.clone()),
        );
        assert_eq!(controller.session_generation, Some(11));
        assert!(!controller.dirty);
        let mut edited = controller.configuration().unwrap().clone();
        edited.enable_output = false;
        controller.draft = Some(edited);
        controller.dirty = true;
        controller.revert().unwrap();
        assert_eq!(controller.configuration(), Some(&acknowledged));
        assert!(!controller.dirty);
    }

    #[test]
    fn settings_camera_controls_apply_path_reaches_the_real_supervisor_method() {
        let supervisor = Supervisor::new();
        let mut snapshot = Snapshot::default();
        snapshot.source = Some(Source::Camera);
        snapshot.phase = Phase::Running;
        snapshot.camera_ready = true;
        snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(
            wire::RecordingPhase::Idle,
        )));
        snapshot.configuration_state = Some(configuration::ConfigurationState {
            session_generation: 1,
            request_id: 1,
            requested: DeviceSensorConfiguration::default(),
            current: None,
            current_origin: wire::ValueOrigin::Unknown,
            applied: None,
            applied_origin: wire::ValueOrigin::Unknown,
            apply_status: wire::ApplyStatus::Pending,
            readback_mode: wire::ReadbackMode::Unavailable,
            acknowledged_request_id: 0,
            transport: configuration::TransportOptions::default(),
            visualization: configuration::VisualizationSettings::default(),
            recording: configuration::RecordingState::default(),
            error: None,
        });
        let mut controller = DeviceControlsController::default();
        let mut requested = DeviceSensorConfiguration::default();
        requested.pixel_mask[0] = 1;
        controller.rebase(1, requested, None);
        controller.dirty = true;
        let result = controller.apply(&supervisor, &snapshot);
        assert!(
            result
                .unwrap_err()
                .contains("physical camera controls require a ready, active camera")
        );
        assert!(
            supervisor
                .snapshot()
                .pending_configuration_request
                .is_none()
        );
    }
}

#[cfg(test)]
mod event_subscription_tests {
    use super::{Snapshot, SnapshotSubscription, Supervisor, open_window};
    use crate::{backend_paths, process_supervisor::Launch};
    use gpui::TestAppContext;
    use std::{
        path::PathBuf,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    const READY_MARKER: &str = "device-controls-supervisor-ready";

    async fn wait_for_snapshot(
        supervisor: &Supervisor,
        subscription: &SnapshotSubscription,
        predicate: impl Fn(&Snapshot) -> bool,
    ) -> Snapshot {
        loop {
            let snapshot = supervisor.snapshot();
            if predicate(&snapshot) {
                return snapshot;
            }
            assert!(
                subscription.changed().await,
                "supervisor subscription closed"
            );
        }
    }

    #[gpui::test]
    async fn camera_controls_window_notifies_from_real_supervisor_events(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let supervisor = Supervisor::new();
        let window = cx.update(|app| open_window(supervisor.clone(), app).unwrap());
        let root = window.root(cx).unwrap();
        let ready_updates = Arc::new(AtomicUsize::new(0));
        let terminal_updates = Arc::new(AtomicUsize::new(0));
        let observed_supervisor = supervisor.clone();
        let ready_updates_in_observer = ready_updates.clone();
        let terminal_updates_in_observer = terminal_updates.clone();
        let observation = cx.update(|app| {
            app.observe(&root, move |_, _| {
                let snapshot = observed_supervisor.snapshot();
                if snapshot.stderr.contains(READY_MARKER) {
                    ready_updates_in_observer.fetch_add(1, Ordering::Relaxed);
                }
                if matches!(snapshot.phase, crate::process_supervisor::Phase::Completed) {
                    terminal_updates_in_observer.fetch_add(1, Ordering::Relaxed);
                }
            })
        });
        let ready_subscription = supervisor.subscribe();
        cx.run_until_parked();
        supervisor
            .start(Launch {
                program: backend_paths::python(),
                args: vec![
                    "-c".into(),
                    format!(
                        "import signal,sys; signal.signal(signal.SIGINT, lambda *_: sys.exit(0)); print('{READY_MARKER}', file=sys.stderr, flush=True); sys.stdin.buffer.read(1)"
                    ),
                ],
                output: PathBuf::new(),
                telemetry: false,
            })
            .unwrap();
        let ready = wait_for_snapshot(&supervisor, &ready_subscription, |snapshot| {
            snapshot.stderr.contains(READY_MARKER)
        })
        .await;
        assert_eq!(ready.phase, crate::process_supervisor::Phase::Running);
        cx.run_until_parked();
        assert!(ready_updates.load(Ordering::Relaxed) > 0);
        let close_subscription = supervisor.subscribe();
        supervisor.stop();
        assert!(crate::wait_for_supervisor_terminal(&supervisor, &close_subscription).await);
        cx.run_until_parked();
        assert!(terminal_updates.load(Ordering::Relaxed) > 0);
        window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        drop(observation);
        drop(root);
    }
}
