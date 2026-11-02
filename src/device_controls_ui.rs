use crate::capture_protocol::{
    HotPixelBaselineReport, HotPixelCandidateReport, HotPixelProfileState, configuration,
    configuration::{
        AttributeCapabilityDescriptor, CapabilityValue, DeviceSensorConfiguration,
        Evk4DeviceCapabilities, RateLimiter,
    },
    wire,
};
use crate::process_supervisor::{
    CalibratedRecordingAdvance, CalibratedRecordingCancellationReason, CalibratedRecordingStage,
    CalibratedRecordingState, HotPixelBaselineCancellation, HotPixelBaselineCancellationReason,
    HotPixelCalibrationInvalidationReason, HotPixelCalibrationSlot, HotPixelCalibrationStatus,
    HotPixelCalibrationUnavailableReason, HotPixelMaskApplication, HotPixelMaskSelection, Phase,
    Snapshot, SnapshotSubscription, Supervisor,
};
use crate::ui_design;
use gpui::{
    ClipboardItem, Context, ElementId, FocusHandle, FontWeight, IntoElement, Render, SharedString,
    Subscription, Window, WindowBounds, WindowOptions, div, prelude::*, px, rgb, size,
};
use native_stream_types::{HotPixelProfile, PixelMaskEncoding, PixelMaskProfile};
use std::collections::BTreeSet;
use std::time::Duration;

#[path = "sensor_presets.rs"]
mod sensor_presets;

use sensor_presets::{PresetDriver, SensorPreset};

#[derive(Clone, Debug)]
struct PresetDraftCheckpoint {
    session_generation: u64,
    request_id: u64,
    draft: DeviceSensorConfiguration,
}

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

fn bias_field_label(id: wire::AttributeId) -> &'static str {
    BIAS_FIELDS
        .iter()
        .find(|(field, _)| *field == id)
        .map_or("unknown bias", |(_, label)| *label)
}

fn device_model_label(model: wire::DeviceModel) -> &'static str {
    match model {
        wire::DeviceModel::PropheseeEvk4 => "Prophesee EVK4",
        wire::DeviceModel::PropheseeEvk3Hd => "Prophesee EVK3 HD",
        wire::DeviceModel::Unknown => "Unknown",
        _ => "Unknown",
    }
}

fn readback_mode_label(mode: wire::ReadbackMode) -> &'static str {
    match mode {
        wire::ReadbackMode::Unknown => "Unknown",
        wire::ReadbackMode::DeviceReadback => "Device readback",
        wire::ReadbackMode::ApplicationShadow => "Application shadow",
        wire::ReadbackMode::Unavailable => "Unavailable",
        _ => "Unknown",
    }
}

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ConfigurationRequest {
    session_generation: u64,
    request_id: u64,
}

impl ConfigurationRequest {
    fn new(session_generation: u64, request_id: u64) -> Self {
        Self {
            session_generation,
            request_id,
        }
    }
}

#[derive(Clone, Debug)]
enum AppliedConfiguration<C> {
    Unconfirmed(C),
    Confirmed(C),
}

impl<C> AppliedConfiguration<C> {
    fn configuration(&self) -> &C {
        match self {
            Self::Unconfirmed(configuration) | Self::Confirmed(configuration) => configuration,
        }
    }

    fn confirmed(&self) -> Option<&C> {
        match self {
            Self::Confirmed(configuration) => Some(configuration),
            Self::Unconfirmed(_) => None,
        }
    }
}

#[derive(Clone, Debug, Default)]
enum ConfigurationRequestPhase<C> {
    #[default]
    Idle,
    Pending {
        request: ConfigurationRequest,
        expected: C,
    },
    Submitted {
        request: ConfigurationRequest,
        expected: C,
    },
    Failed {
        request: ConfigurationRequest,
        error: String,
    },
}

impl<C: Clone> ConfigurationRequestPhase<C> {
    fn active(&self) -> Option<ConfigurationRequest> {
        match self {
            Self::Pending { request, .. } | Self::Submitted { request, .. } => Some(*request),
            Self::Idle | Self::Failed { .. } => None,
        }
    }

    fn pending(&self) -> Option<ConfigurationRequest> {
        match self {
            Self::Pending { request, .. } => Some(*request),
            Self::Idle | Self::Submitted { .. } | Self::Failed { .. } => None,
        }
    }

    fn submitted(&self) -> Option<ConfigurationRequest> {
        match self {
            Self::Submitted { request, .. } => Some(*request),
            Self::Idle | Self::Pending { .. } | Self::Failed { .. } => None,
        }
    }

    fn failed(&self) -> Option<ConfigurationRequest> {
        match self {
            Self::Failed { request, .. } => Some(*request),
            Self::Idle | Self::Pending { .. } | Self::Submitted { .. } => None,
        }
    }

    fn expected(&self) -> Option<&C> {
        match self {
            Self::Pending { expected, .. } | Self::Submitted { expected, .. } => Some(expected),
            Self::Idle | Self::Failed { .. } => None,
        }
    }

    fn error(&self) -> Option<&str> {
        match self {
            Self::Failed { error, .. } => Some(error),
            Self::Idle | Self::Pending { .. } | Self::Submitted { .. } => None,
        }
    }

    fn begin(&mut self, request: ConfigurationRequest, expected: C) -> Option<C> {
        let previous = self.expected().cloned();
        *self = Self::Pending { request, expected };
        previous
    }

    fn submit(&mut self, request: ConfigurationRequest, expected: C) {
        if self.active().is_some_and(|active| active != request) {
            return;
        }
        *self = Self::Submitted { request, expected };
    }

    fn acknowledge(&mut self) -> Option<C> {
        let expected = self.expected().cloned();
        *self = Self::Idle;
        expected
    }

    fn fail(&mut self, request: ConfigurationRequest, error: String) {
        if self.active().is_some_and(|active| active != request) {
            return;
        }
        *self = Self::Failed { request, error };
    }

    fn interrupt(&mut self, pending_error: String, submitted_error: String) -> bool {
        match self {
            Self::Pending { request, .. } => {
                let request = *request;
                *self = Self::Failed {
                    request,
                    error: pending_error,
                };
                true
            }
            Self::Submitted { request, .. } => {
                let request = *request;
                *self = Self::Failed {
                    request,
                    error: submitted_error,
                };
                true
            }
            Self::Idle | Self::Failed { .. } => false,
        }
    }
}

#[derive(Clone, Debug, Default)]
enum ConfigurationSession<C> {
    #[default]
    Unavailable,
    Ready {
        generation: u64,
        applied: AppliedConfiguration<C>,
        draft: C,
        request: ConfigurationRequestPhase<C>,
        notice: Option<String>,
    },
}

impl<C: Clone + PartialEq> ConfigurationSession<C> {
    fn generation(&self) -> Option<u64> {
        match self {
            Self::Unavailable => None,
            Self::Ready { generation, .. } => Some(*generation),
        }
    }

    fn draft(&self) -> Option<&C> {
        match self {
            Self::Unavailable => None,
            Self::Ready { draft, .. } => Some(draft),
        }
    }

    fn applied(&self) -> Option<&C> {
        match self {
            Self::Unavailable => None,
            Self::Ready { applied, .. } => applied.confirmed(),
        }
    }

    fn baseline(&self) -> Option<&C> {
        match self {
            Self::Unavailable => None,
            Self::Ready {
                applied, request, ..
            } => Some(
                request
                    .expected()
                    .unwrap_or_else(|| applied.configuration()),
            ),
        }
    }

    fn request(&self) -> Option<ConfigurationRequest> {
        match self {
            Self::Unavailable => None,
            Self::Ready { request, .. } => request.active(),
        }
    }

    fn pending(&self) -> Option<ConfigurationRequest> {
        match self {
            Self::Unavailable => None,
            Self::Ready { request, .. } => request.pending(),
        }
    }

    fn submitted(&self) -> Option<ConfigurationRequest> {
        match self {
            Self::Unavailable => None,
            Self::Ready { request, .. } => request.submitted(),
        }
    }

    fn failed(&self) -> Option<ConfigurationRequest> {
        match self {
            Self::Unavailable => None,
            Self::Ready { request, .. } => request.failed(),
        }
    }

    fn expected(&self) -> Option<&C> {
        match self {
            Self::Unavailable => None,
            Self::Ready { request, .. } => request.expected(),
        }
    }

    fn error(&self) -> Option<&str> {
        match self {
            Self::Unavailable => None,
            Self::Ready {
                request, notice, ..
            } => request.error().or(notice.as_deref()),
        }
    }

    fn dirty(&self) -> bool {
        match self {
            Self::Unavailable => false,
            Self::Ready { draft, .. } => self.baseline().is_some_and(|baseline| draft != baseline),
        }
    }

    fn set_draft(&mut self, draft: C) {
        if let Self::Ready { draft: current, .. } = self {
            *current = draft;
        }
    }

    fn set_notice(&mut self, notice: Option<String>) {
        if let Self::Ready {
            notice: current, ..
        } = self
        {
            *current = notice;
        }
    }

    fn set_error(&mut self, error: String) {
        if let Self::Ready {
            request, notice, ..
        } = self
        {
            match request {
                ConfigurationRequestPhase::Failed { error: current, .. } => *current = error,
                _ => *notice = Some(error),
            }
        }
    }

    fn confirm_applied(&mut self, configuration: C) {
        if let Self::Ready { applied, .. } = self {
            *applied = AppliedConfiguration::Confirmed(configuration);
        }
    }

    fn begin(&mut self, request: ConfigurationRequest, expected: C) -> Option<C> {
        match self {
            Self::Unavailable => None,
            Self::Ready {
                request: current, ..
            } => current.begin(request, expected),
        }
    }

    fn submit(&mut self, request: ConfigurationRequest, expected: C) {
        if let Self::Ready {
            request: current, ..
        } = self
        {
            current.submit(request, expected);
        }
    }

    fn acknowledge(&mut self, acknowledged: C) -> Option<C> {
        match self {
            Self::Unavailable => None,
            Self::Ready {
                applied,
                request,
                notice,
                ..
            } => {
                let expected = request.acknowledge();
                *applied = AppliedConfiguration::Confirmed(acknowledged);
                *notice = None;
                expected
            }
        }
    }

    fn fail(&mut self, request: ConfigurationRequest, error: String) {
        if let Self::Ready {
            request: current,
            notice,
            ..
        } = self
        {
            current.fail(request, error);
            *notice = None;
        }
    }

    fn interrupt(&mut self, pending_error: String, submitted_error: String) -> bool {
        match self {
            Self::Unavailable => false,
            Self::Ready {
                request, notice, ..
            } => {
                let interrupted = request.interrupt(pending_error, submitted_error);
                if interrupted {
                    *notice = None;
                }
                interrupted
            }
        }
    }
}

#[derive(Clone, Debug)]
struct ConfigurationControls<C> {
    session: ConfigurationSession<C>,
}

impl<C> Default for ConfigurationControls<C> {
    fn default() -> Self {
        Self {
            session: ConfigurationSession::Unavailable,
        }
    }
}

impl<C: Clone + PartialEq> ConfigurationControls<C> {
    fn dirty(&self) -> bool {
        self.session.dirty()
    }

    fn generation(&self) -> Option<u64> {
        self.session.generation()
    }

    fn applied(&self) -> Option<&C> {
        self.session.applied()
    }

    fn configuration(&self) -> Option<&C> {
        self.session.draft()
    }

    fn error(&self) -> Option<&str> {
        self.session.error()
    }

    fn set_error(&mut self, error: String) {
        self.session.set_error(error);
    }

    #[cfg(test)]
    fn pending_request(&self) -> Option<ConfigurationRequest> {
        self.session.pending()
    }

    fn failed_request(&self) -> Option<ConfigurationRequest> {
        self.session.failed()
    }

    fn submitted_request(&self) -> Option<ConfigurationRequest> {
        self.session.submitted()
    }

    fn pending_for_ui(&self, snapshot: &Snapshot) -> Option<ConfigurationRequest> {
        self.session.pending().or_else(|| {
            snapshot
                .pending_configuration_request
                .map(|(generation, request_id)| ConfigurationRequest::new(generation, request_id))
        })
    }

    fn clear(&mut self) {
        self.session = ConfigurationSession::Unavailable;
    }

    fn rebase(&mut self, generation: u64, configuration: C, acknowledged: Option<C>) {
        self.session = ConfigurationSession::Ready {
            generation,
            applied: acknowledged.map_or_else(
                || AppliedConfiguration::Unconfirmed(configuration.clone()),
                AppliedConfiguration::Confirmed,
            ),
            draft: configuration,
            request: ConfigurationRequestPhase::Idle,
            notice: None,
        };
    }

    fn begin_request(&mut self, request: ConfigurationRequest, configuration: C) {
        self.session.begin(request, configuration);
        self.session.set_notice(None);
    }

    fn submitted_result_matches(
        &self,
        snapshot: &Snapshot,
        result_returned: impl Fn(&configuration::ConfigurationState) -> bool,
    ) -> bool {
        let Some(request) = self.session.submitted() else {
            return true;
        };
        snapshot.configuration_state.as_ref().is_some_and(|state| {
            state.session_generation == request.session_generation
                && state.request_id == request.request_id
                && state.request_id != 0
                && state.acknowledged_request_id <= state.request_id
                && result_returned(state)
        })
    }
}

type DeviceControlsController = ConfigurationControls<DeviceSensorConfiguration>;
type DisplayControlsController = ConfigurationControls<configuration::VisualizationSettings>;

#[cfg(test)]
impl<C: Clone + PartialEq> ConfigurationControls<C> {
    fn set_draft_for_test(&mut self, draft: C) {
        self.session.set_draft(draft);
    }

    fn stage_pending_for_test(&mut self, request: ConfigurationRequest, configuration: C) {
        self.session.begin(request, configuration);
    }

    fn stage_submitted_for_test(&mut self, request: ConfigurationRequest, configuration: C) {
        self.session.submit(request, configuration);
    }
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
        if self.generation() != Some(generation) {
            self.rebase(
                generation,
                state.requested.clone(),
                snapshot.acknowledged_configuration.clone(),
            );
        }
        let identity = ConfigurationRequest::new(generation, state.request_id);
        let active_request = self.session.request();
        let incoming_request = snapshot
            .pending_configuration_request
            .map(|(generation, request_id)| ConfigurationRequest::new(generation, request_id))
            .or_else(|| {
                active_request
                    .filter(|previous| {
                        previous.session_generation == generation
                            && previous.request_id < state.request_id
                    })
                    .map(|_| identity)
            });
        if let Some(request) = incoming_request
            && request == identity
            && active_request != Some(request)
        {
            if active_request.is_some_and(|previous| previous != request) {
                let previous_configuration = self.session.expected().cloned();
                self.session.set_error(
                    "A newer configuration request replaced this one. Waiting for it to finish."
                        .into(),
                );
                if self.session.draft() == previous_configuration.as_ref() {
                    self.session.set_draft(state.requested.clone());
                }
            }
            self.session.begin(request, state.requested.clone());
        }

        let newer_local_request = self
            .session
            .request()
            .is_some_and(|request| request != identity);
        let newer_snapshot_request =
            snapshot
                .pending_configuration_request
                .is_some_and(|(generation, request_id)| {
                    ConfigurationRequest::new(generation, request_id) != identity
                });
        if !newer_local_request && !newer_snapshot_request {
            match state.apply_status {
                _ if sensor_submission_returned(state)
                    && state.request_id != 0
                    && state.acknowledged_request_id <= state.request_id
                    && (self.session.request() == Some(identity)
                        || self.session.request().is_none()) =>
                {
                    let submitted = self
                        .session
                        .expected()
                        .cloned()
                        .unwrap_or_else(|| state.requested.clone());
                    self.session.submit(identity, submitted);
                    self.session.set_notice(None);
                }
                wire::ApplyStatus::AppliedUnverified | wire::ApplyStatus::VerifiedReadback
                    if state.request_id != 0
                        && state.acknowledged_request_id == state.request_id
                        && snapshot.acknowledged_configuration.is_some() =>
                {
                    let was_dirty = self.dirty();
                    let Some(acknowledged) = snapshot.acknowledged_configuration.clone() else {
                        return;
                    };
                    let requested = self
                        .session
                        .acknowledge(acknowledged.clone())
                        .or_else(|| Some(state.requested.clone()));
                    if requested
                        .as_ref()
                        .is_some_and(|requested| self.session.draft() == Some(requested))
                        || !was_dirty
                    {
                        self.session.set_draft(acknowledged);
                    }
                }
                wire::ApplyStatus::Failed | wire::ApplyStatus::Rejected
                    if state.acknowledged_request_id <= state.request_id
                        && (self.session.request() == Some(identity)
                            || self.session.request().is_none()) =>
                {
                    let error = state
                        .error
                        .clone()
                        .or_else(|| snapshot.configuration_error.clone())
                        .or_else(|| Some("The camera rejected the configuration request.".into()));
                    self.session.fail(identity, error.unwrap_or_default());
                }
                wire::ApplyStatus::Pending
                    if self.session.pending() == Some(identity)
                        && snapshot.pending_configuration_request
                            != Some((generation, identity.request_id))
                        && snapshot.configuration_error.is_some() =>
                {
                    self.session.fail(
                        identity,
                        snapshot.configuration_error.clone().unwrap_or_default(),
                    );
                }
                _ => {}
            }
        }

        if self.session.pending().is_some()
            && (snapshot.phase != Phase::Running || !snapshot.camera_ready)
            && let Some(pending) = self.session.pending()
        {
            self.session.fail(
                pending,
                snapshot.configuration_error.clone().unwrap_or_else(|| {
                    "Camera session ended before the configuration submission was confirmed; the last acknowledged configuration is retained.".into()
                }),
            );
        }
        if let Some(error) = snapshot.configuration_error.as_ref() {
            self.session.set_error(error.clone());
        }
        if !self.dirty()
            && self.session.request().is_none()
            && let Some(acknowledged) = snapshot.acknowledged_configuration.as_ref()
        {
            self.session.confirm_applied(acknowledged.clone());
            self.session.set_draft(acknowledged.clone());
        }
    }

    fn sync_without_camera_configuration(&mut self, snapshot: &Snapshot) {
        if self.session.generation().is_none() {
            self.clear();
            return;
        }
        let interrupted = self.session.interrupt(
            snapshot.configuration_error.clone().unwrap_or_else(|| {
                "Camera disconnected before the configuration submission was confirmed; the last acknowledged configuration is retained.".into()
            }),
            "Camera session ended while a submitted configuration remained unverified; the last acknowledged configuration is retained.".into(),
        );
        if !interrupted && let Some(error) = snapshot.configuration_error.as_ref() {
            self.session.set_error(error.clone());
        }
    }

    fn may_submit_after_result(&self, snapshot: &Snapshot) -> bool {
        self.submitted_result_matches(snapshot, sensor_submission_returned)
    }

    fn requested_live_configuration(
        &self,
        snapshot: &Snapshot,
    ) -> Option<DeviceSensorConfiguration> {
        let current = &snapshot.configuration_state.as_ref()?.requested;
        let mut requested = self.session.draft().cloned()?;
        set_open_time_fields(&mut requested, current);
        Some(requested)
    }

    fn requested_reopen_configuration(
        &self,
        snapshot: &Snapshot,
    ) -> Option<DeviceSensorConfiguration> {
        let current = &snapshot.configuration_state.as_ref()?.requested;
        let mut requested = current.clone();
        set_open_time_fields(&mut requested, self.session.draft()?);
        Some(requested)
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
        self.generation() == Some(state.session_generation)
            && self.dirty()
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
        if self.generation() != Some(state.session_generation)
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
        .is_ok()
    }

    fn preset_checkpoint(&self, snapshot: &Snapshot) -> Result<PresetDraftCheckpoint, String> {
        if !writes_allowed(snapshot) {
            return Err(
                "Preset save/load requires a ready camera with recording confirmed idle.".into(),
            );
        }
        if snapshot.pending_camera_reopen
            || self.pending_for_ui(snapshot).is_some()
            || !self.may_submit_after_result(snapshot)
        {
            return Err(
                "Wait for the pending camera operation before saving or loading a preset.".into(),
            );
        }
        let state = snapshot
            .configuration_state
            .as_ref()
            .filter(|state| self.generation() == Some(state.session_generation))
            .ok_or_else(|| "Wait for the current camera configuration.".to_string())?;
        Ok(PresetDraftCheckpoint {
            session_generation: state.session_generation,
            request_id: state.request_id,
            draft: self
                .session
                .draft()
                .cloned()
                .ok_or_else(|| "Camera draft is unavailable.".to_string())?,
        })
    }

    fn stage_preset(
        &mut self,
        preset: &SensorPreset,
        checkpoint: &PresetDraftCheckpoint,
        snapshot: &Snapshot,
        expert_raw_thresholds: bool,
    ) -> Result<(), String> {
        let current = self.preset_checkpoint(snapshot)?;
        if current.session_generation != checkpoint.session_generation
            || current.request_id != checkpoint.request_id
            || current.draft != checkpoint.draft
        {
            return Err("The camera session or draft changed while loading. Load the preset again to review it against the current draft.".into());
        }
        let capabilities = snapshot
            .device_capabilities
            .as_ref()
            .ok_or_else(|| "Camera descriptors are unavailable.".to_string())?;
        if preset.driver != PresetDriver::from_capabilities(capabilities)? {
            return Err("Preset driver identity does not match the current camera.".into());
        }
        let candidate = &preset.configuration;
        let baseline = &snapshot
            .configuration_state
            .as_ref()
            .ok_or_else(|| "Camera configuration is unavailable.".to_string())?
            .requested;
        for id in
            std::iter::once(wire::AttributeId::BiasPr).chain(BIAS_FIELDS.iter().map(|(id, _)| *id))
        {
            if bias_value(candidate, id) == bias_value(baseline, id) {
                continue;
            }
            if matches!(id, wire::AttributeId::BiasPr | wire::AttributeId::BiasDiff) {
                return Err(format!(
                    "Preset changes read-only bias {}.",
                    bias_field_label(id)
                ));
            }
            let Some(value) = bias_value(candidate, id) else {
                return Err(format!(
                    "Preset bias {} is not a camera bias field.",
                    bias_field_label(id)
                ));
            };
            if let Some((minimum, maximum)) = bias_bounds(capabilities, id) {
                if !(minimum..=maximum).contains(&value) {
                    return Err(format!(
                        "Preset {} is outside the documented range {minimum}–{maximum}.",
                        bias_field_label(id)
                    ));
                }
            } else if !(expert_raw_thresholds
                && raw_threshold_descriptor(capabilities, id).is_some())
            {
                return Err(format!(
                    "Preset changes {} without documented safe bounds. ON/OFF raw codes require explicit expert entry opt-in before loading.",
                    bias_field_label(id)
                ));
            }
        }
        for (id, changed) in [
            (
                wire::AttributeId::XMask,
                candidate.x_mask != baseline.x_mask,
            ),
            (
                wire::AttributeId::YMask,
                candidate.y_mask != baseline.y_mask,
            ),
            (
                wire::AttributeId::PixelMask,
                candidate.pixel_mask != baseline.pixel_mask,
            ),
            (
                wire::AttributeId::MaskIntersectionOnly,
                candidate.mask_intersection_only != baseline.mask_intersection_only,
            ),
            (
                wire::AttributeId::EnableOutput,
                candidate.enable_output != baseline.enable_output,
            ),
        ] {
            if changed
                && !capabilities
                    .attributes
                    .iter()
                    .any(|attribute| attribute.id == id && descriptor_live_writable(attribute))
            {
                return Err(format!(
                    "Preset changes unavailable or read-only field {}.",
                    bias_field_label(id)
                ));
            }
        }
        let mut reopen = baseline.clone();
        set_open_time_fields(&mut reopen, candidate);
        configuration::validate_reopen_sensor_configuration(baseline, &reopen, capabilities)
            .map_err(|error| format!("Invalid preset reconnect settings: {error:?}"))?;
        SensorPreset::from_draft(
            preset.name.clone(),
            preset.driver.clone(),
            candidate.clone(),
        )?;
        self.session.set_draft(candidate.clone());
        self.session.set_notice(None);
        Ok(())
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
            .session
            .draft()
            .cloned()
            .ok_or_else(|| "Camera configuration is not available.".to_string())?;
        set_bias_value(&mut candidate, id, value)?;
        configuration::validate_sensor_configuration(&candidate, None)
            .map_err(|error| format!("Invalid configuration: {error:?}"))?;
        self.session.set_draft(candidate);
        self.session.set_notice(None);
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
            .is_some_and(|state| self.generation() == Some(state.session_generation))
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
            return Err("The native driver has not published a separate raw-register representation bound for this threshold.".into());
        }
        self.update_when_writable(snapshot, |configuration| match id {
            wire::AttributeId::BiasDiffOn => configuration.biases.diff_on = value,
            wire::AttributeId::BiasDiffOff => configuration.biases.diff_off = value,
            _ => {}
        })
    }

    fn set_mask(&mut self, target: EditTarget, text: &str) -> Result<(), String> {
        let mut candidate = self
            .session
            .draft()
            .cloned()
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
        self.session.set_draft(candidate);
        self.session.set_notice(None);
        Ok(())
    }

    fn update(
        &mut self,
        update: impl FnOnce(&mut DeviceSensorConfiguration),
    ) -> Result<(), String> {
        let mut candidate = self
            .session
            .draft()
            .cloned()
            .ok_or_else(|| "Camera configuration is not available.".to_string())?;
        update(&mut candidate);
        configuration::validate_sensor_configuration(&candidate, None)
            .map_err(|error| format!("Invalid configuration: {error:?}"))?;
        self.session.set_draft(candidate);
        self.session.set_notice(None);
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
        let acknowledged = self
            .applied()
            .cloned()
            .ok_or_else(|| "No confirmed configuration is available to revert to.".to_string())?;
        self.session.set_draft(acknowledged);
        self.session.set_notice(None);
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
            .session
            .draft()
            .cloned()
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
        self.session.set_draft(candidate);
        self.session.set_notice(None);
        Ok(())
    }

    fn apply(
        &mut self,
        supervisor: &Supervisor,
        snapshot: &Snapshot,
    ) -> Result<ConfigurationRequest, String> {
        self.apply_with_calibration(supervisor, snapshot, None)
    }

    fn apply_hot_pixel_mask(
        &mut self,
        supervisor: &Supervisor,
        snapshot: &Snapshot,
        application: HotPixelMaskApplication,
    ) -> Result<ConfigurationRequest, String> {
        self.apply_with_calibration(supervisor, snapshot, Some(application))
    }

    fn apply_with_calibration(
        &mut self,
        supervisor: &Supervisor,
        snapshot: &Snapshot,
        calibration: Option<HotPixelMaskApplication>,
    ) -> Result<ConfigurationRequest, String> {
        if !writes_allowed(snapshot) {
            return Err("Camera sensor writes are unavailable for this source or while capture/recording is locked.".into());
        }
        if self.submitted_request().is_some() && !self.may_submit_after_result(snapshot) {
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
        if !self.dirty() {
            return Err("There are no camera-control changes to apply.".into());
        }
        let mut state = snapshot
            .configuration_state
            .clone()
            .ok_or_else(|| "Camera configuration is not available.".to_string())?;
        if self.generation() != Some(state.session_generation) {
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
            return Err("Open-time changes require Reconnect Camera; there are no live sensor changes to apply.".into());
        }
        state.requested = requested;
        configuration::validate_configuration_state(
            &state,
            Some(state.session_generation),
            None,
            None,
        )
        .map_err(|error| format!("Invalid configuration: {error:?}"))?;
        let expected = ConfigurationRequest::new(
            state.session_generation,
            state.request_id.saturating_add(1).max(1),
        );
        let requested = state.requested.clone();
        let request_id = match calibration {
            Some(application) => {
                supervisor.submit_hot_pixel_mask_application(state, application)?
            }
            None => {
                supervisor.submit_configuration_state(state)?;
                expected.request_id
            }
        };
        let submitted = ConfigurationRequest::new(expected.session_generation, request_id);
        self.begin_request(submitted, requested);
        Ok(submitted)
    }

    fn apply_reopen(&mut self, supervisor: &Supervisor, snapshot: &Snapshot) -> Result<(), String> {
        if !writes_allowed(snapshot) {
            return Err(
                "Camera reopen requires a live camera with reopen support and recording confirmed idle.".into(),
            );
        }
        if snapshot.pending_camera_reopen || self.pending_for_ui(snapshot).is_some() {
            return Err(
                "Wait for the outstanding camera configuration operation before reconnecting."
                    .into(),
            );
        }
        if self.submitted_request().is_some() && !self.may_submit_after_result(snapshot) {
            return Err(
                "A matching camera driver-call return is required before another request.".into(),
            );
        }
        let mut state = snapshot
            .configuration_state
            .clone()
            .ok_or_else(|| "Camera configuration is not available.".to_string())?;
        if self.generation() != Some(state.session_generation) {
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
            .ok_or_else(|| "Camera configuration is not available for reconnect.".to_string())?;
        configuration::validate_reopen_sensor_configuration(
            &state.requested,
            &requested,
            capabilities,
        )
        .map_err(|error| format!("Invalid camera reopen configuration: {error:?}"))?;
        state.requested = requested;
        configuration::validate_configuration_state(
            &state,
            Some(state.session_generation),
            None,
            None,
        )
        .map_err(|error| format!("Invalid configuration: {error:?}"))?;
        let expected = ConfigurationRequest::new(
            state.session_generation,
            state.request_id.saturating_add(1).max(1),
        );
        let requested = state.requested.clone();
        supervisor.submit_camera_reopen_state(state)?;
        self.begin_request(expected, requested);
        Ok(())
    }
}

fn sensor_submission_returned(state: &configuration::ConfigurationState) -> bool {
    state.apply_status == wire::ApplyStatus::DriverCallReturned
        || (state.apply_status == wire::ApplyStatus::AppliedUnverified
            && state.acknowledged_request_id == state.request_id
            && state.applied.as_ref() != Some(&state.requested))
}

impl ConfigurationControls<configuration::VisualizationSettings> {
    fn sync(&mut self, snapshot: &Snapshot) {
        let Some(state) = snapshot.configuration_state.as_ref() else {
            let interrupted = self.session.interrupt(
                snapshot.configuration_error.clone().unwrap_or_else(|| {
                    "Capture session ended before the display request status was confirmed.".into()
                }),
                "Capture session ended while a submitted display request remained unverified; the last acknowledged settings are retained.".into(),
            );
            if !interrupted && let Some(error) = snapshot.configuration_error.as_ref() {
                self.session.set_error(error.clone());
            }
            return;
        };
        let generation = state.session_generation;
        if self.generation() != Some(generation) {
            self.rebase(
                generation,
                state.visualization.clone(),
                Some(state.visualization.clone()),
            );
        }
        let identity = ConfigurationRequest::new(generation, state.request_id);
        let active_request = self.session.request();
        let incoming_request = snapshot
            .pending_configuration_request
            .map(|(generation, request_id)| ConfigurationRequest::new(generation, request_id))
            .or_else(|| {
                active_request
                    .filter(|previous| {
                        previous.session_generation == generation
                            && previous.request_id < state.request_id
                    })
                    .map(|_| identity)
            });
        if let Some(request) = incoming_request
            && request == identity
            && active_request != Some(request)
        {
            if active_request.is_some_and(|previous| previous != request) {
                let previous_configuration = self.session.expected().cloned();
                self.session.set_error(
                    "A newer display request replaced this one. Waiting for it to finish.".into(),
                );
                if self.session.draft() == previous_configuration.as_ref() {
                    self.session.set_draft(state.visualization.clone());
                }
            }
            self.session.begin(request, state.visualization.clone());
        }

        let newer_local_request = self
            .session
            .request()
            .is_some_and(|request| request != identity);
        let newer_snapshot_request =
            snapshot
                .pending_configuration_request
                .is_some_and(|(generation, request_id)| {
                    ConfigurationRequest::new(generation, request_id) != identity
                });
        if !newer_local_request && !newer_snapshot_request {
            match state.apply_status {
                wire::ApplyStatus::DriverCallReturned
                    if state.request_id != 0
                        && state.acknowledged_request_id <= state.request_id
                        && self.session.pending() == Some(identity) =>
                {
                    let submitted = self
                        .session
                        .expected()
                        .cloned()
                        .unwrap_or_else(|| state.visualization.clone());
                    self.session.submit(identity, submitted);
                    self.session.set_notice(None);
                }
                wire::ApplyStatus::AppliedUnverified
                | wire::ApplyStatus::VerifiedReadback
                | wire::ApplyStatus::NotRequested
                    if state.request_id != 0
                        && state.acknowledged_request_id == state.request_id =>
                {
                    let was_dirty = self.dirty();
                    let acknowledged = state.visualization.clone();
                    let requested = self
                        .session
                        .acknowledge(acknowledged.clone())
                        .or_else(|| Some(state.visualization.clone()));
                    if requested
                        .as_ref()
                        .is_some_and(|requested| self.session.draft() == Some(requested))
                        || !was_dirty
                    {
                        self.session.set_draft(acknowledged);
                    }
                }
                wire::ApplyStatus::Failed | wire::ApplyStatus::Rejected
                    if state.acknowledged_request_id <= state.request_id
                        && (self.session.request() == Some(identity)
                            || self.session.request().is_none()) =>
                {
                    let error = state
                        .error
                        .clone()
                        .or_else(|| snapshot.configuration_error.clone())
                        .or_else(|| Some("The camera rejected the display request.".into()));
                    self.session.fail(identity, error.unwrap_or_default());
                }
                wire::ApplyStatus::Pending
                    if self.session.pending() == Some(identity)
                        && snapshot.pending_configuration_request
                            != Some((generation, identity.request_id))
                        && snapshot.configuration_error.is_some() =>
                {
                    self.session.fail(
                        identity,
                        snapshot.configuration_error.clone().unwrap_or_default(),
                    );
                }
                _ => {}
            }
        }

        if self.session.pending().is_some()
            && (snapshot.phase != Phase::Running || snapshot.source.is_none())
            && let Some(pending) = self.session.pending()
        {
            self.session.fail(
                pending,
                snapshot.configuration_error.clone().unwrap_or_else(|| {
                    "Capture session ended before the display request status was confirmed; the last acknowledged settings are retained.".into()
                }),
            );
        }
        if let Some(error) = snapshot.configuration_error.as_ref() {
            self.session.set_error(error.clone());
        }
        if !self.dirty() && self.session.request().is_none() {
            self.session.confirm_applied(state.visualization.clone());
            self.session.set_draft(state.visualization.clone());
        }
    }

    fn may_submit_after_result(&self, snapshot: &Snapshot) -> bool {
        self.submitted_result_matches(snapshot, |state| {
            state.apply_status == wire::ApplyStatus::DriverCallReturned
        })
    }

    fn stage(&mut self, update: impl FnOnce(&mut configuration::VisualizationSettings)) {
        if let Some(mut draft) = self.session.draft().cloned() {
            update(&mut draft);
            self.session.set_draft(draft);
            self.session.set_notice(None);
        }
    }

    fn apply(&mut self, supervisor: &Supervisor, snapshot: &Snapshot) -> Result<(), String> {
        if snapshot.phase != Phase::Running || snapshot.source.is_none() {
            return Err("Display settings require an active capture source.".into());
        }
        if self.submitted_request().is_some() && !self.may_submit_after_result(snapshot) {
            return Err("A matching display driver-call return is required before submitting another request.".into());
        }
        if self.pending_for_ui(snapshot).is_some() {
            return Err(
                "Wait for the outstanding display submission status before another apply.".into(),
            );
        }
        if !self.dirty() {
            return Err("There are no display changes to apply.".into());
        }
        let mut state = snapshot.configuration_state.clone().ok_or_else(|| {
            "Display settings are not available until the worker publishes its configuration."
                .to_string()
        })?;
        state.visualization = self
            .session
            .draft()
            .cloned()
            .ok_or_else(|| "Display settings are unavailable.".to_string())?;
        let expected = ConfigurationRequest::new(
            state.session_generation,
            state.request_id.saturating_add(1).max(1),
        );
        let requested = state.visualization.clone();
        supervisor.submit_configuration_state(state)?;
        self.begin_request(expected, requested);
        Ok(())
    }

    fn revert(&mut self) -> Result<(), String> {
        let acknowledged = self.applied().cloned().ok_or_else(|| {
            "No confirmed display settings are available to revert to.".to_string()
        })?;
        self.session.set_draft(acknowledged);
        self.session.set_notice(None);
        Ok(())
    }
}

fn writes_allowed(snapshot: &Snapshot) -> bool {
    if snapshot.hot_pixel.is_running() {
        return false;
    }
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
        return Err("Mask editor is limited to 512 bytes.".into());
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

fn default_provenance_label(provenance: wire::DefaultProvenance) -> &'static str {
    match provenance {
        wire::DefaultProvenance::DriverCompiledConfiguration => "driver compiled default",
        wire::DefaultProvenance::DriverFactory => "driver factory default",
        wire::DefaultProvenance::HostTransport => "host transport default",
        wire::DefaultProvenance::NoDefault => "no default",
        wire::DefaultProvenance::Unknown => "unknown",
        _ => "unknown",
    }
}

fn format_descriptor_default(descriptor: &AttributeCapabilityDescriptor) -> String {
    if descriptor.default_is_absent {
        "None (descriptor says default is absent)".into()
    } else if let Some(value) = descriptor.default_value.as_ref() {
        format!(
            "{value:?} · {}",
            default_provenance_label(descriptor.default_provenance)
        )
    } else {
        format!(
            "No value supplied · {}",
            default_provenance_label(descriptor.default_provenance)
        )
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

#[derive(Clone, Debug, PartialEq, Eq)]
enum HotPixelReportAssessment {
    NoBaseline,
    Measuring,
    Stale {
        report_generation: u64,
        requested_generation: u64,
    },
    Cancelled {
        generation: u64,
    },
    Rejected {
        status: &'static str,
        detail: String,
        recovery: &'static str,
    },
    Blocked {
        reason: String,
        recovery: &'static str,
    },
    NoCandidates,
    Selectable,
}

impl HotPixelReportAssessment {
    fn is_selectable(&self) -> bool {
        matches!(self, Self::Selectable)
    }
}

fn hot_pixel_profile_for_report(
    report: &HotPixelBaselineReport,
) -> Result<HotPixelProfile, String> {
    match report.profile {
        HotPixelProfileState::Active(profile) => {
            profile
                .mask
                .validate()
                .map_err(|error| format!("hot-pixel mask profile is invalid: {error}"))?;
            profile
                .detection
                .validate()
                .map_err(|error| format!("hot-pixel detection profile is invalid: {error}"))?;
            if profile.mask.sensor_width != report.sensor_width
                || profile.mask.sensor_height != report.sensor_height
            {
                return Err(format!(
                    "the report geometry {} × {} does not match its mask profile {} × {}",
                    report.sensor_width,
                    report.sensor_height,
                    profile.mask.sensor_width,
                    profile.mask.sensor_height
                ));
            }
            if report.pixel_mask.len() != profile.mask.word_count {
                return Err(format!(
                    "the report carries {} mask words; the active profile requires {}",
                    report.pixel_mask.len(),
                    profile.mask.word_count
                ));
            }
            Ok(profile)
        }
        HotPixelProfileState::Legacy => Err(
            "the report carries legacy profile data without a pixel-mask profile; this build will not infer sensor geometry".into(),
        ),
        HotPixelProfileState::Unsupported { mask, .. } => Err(format!(
            "this camera reports that pixel masks are unsupported ({} × {} geometry reported)",
            mask.sensor_width, mask.sensor_height
        )),
    }
}

fn hot_pixel_profile_for_snapshot(snapshot: &Snapshot) -> Result<HotPixelProfile, String> {
    if let Some(report) = snapshot.hot_pixel.latest_report.as_ref() {
        return hot_pixel_profile_for_report(report);
    }
    hot_pixel_capability_profile(snapshot)
}

fn hot_pixel_capability_profile(snapshot: &Snapshot) -> Result<HotPixelProfile, String> {
    let Some(capabilities) = snapshot.device_capabilities.as_ref() else {
        return Err(
            "camera descriptors with a hot-pixel profile are unavailable; geometry cannot be inferred"
                .into(),
        );
    };
    match capabilities.hot_pixel_profile {
        HotPixelProfileState::Active(profile) => {
            profile
                .mask
                .validate()
                .map_err(|error| format!("hot-pixel mask profile is invalid: {error}"))?;
            profile
                .detection
                .validate()
                .map_err(|error| format!("hot-pixel detection profile is invalid: {error}"))?;
            Ok(profile)
        }
        HotPixelProfileState::Legacy => Err(
            "the camera did not report a hot-pixel mask profile; legacy descriptors cannot be used to infer a sensor".into(),
        ),
        HotPixelProfileState::Unsupported { mask, .. } => Err(format!(
            "this camera reports that pixel masks are unsupported ({} × {} geometry reported)",
            mask.sensor_width, mask.sensor_height
        )),
    }
}

fn hot_pixel_selection_limit(profile: HotPixelProfile) -> usize {
    profile.mask.maximum_entries
}

fn hot_pixel_encoding_copy(profile: PixelMaskProfile) -> String {
    match profile.encoding {
        PixelMaskEncoding::RowMajorCode { index_offset } => format!(
            "row-major code (x + y × {} + {index_offset})",
            profile.sensor_width
        ),
        PixelMaskEncoding::PackedCoordinateList => "packed coordinate list".into(),
        PixelMaskEncoding::Bitmap => "bitmap".into(),
        PixelMaskEncoding::Unsupported => "unsupported".into(),
    }
}

fn hot_pixel_profile_summary(profile: HotPixelProfile) -> String {
    format!(
        "{} × {} sensor · {}-entry {}-word mask · {} bits per code · {} · {} × median threshold · {:.0} s baseline window",
        profile.mask.sensor_width,
        profile.mask.sensor_height,
        profile.mask.maximum_entries,
        profile.mask.word_count,
        profile.mask.code_bits,
        hot_pixel_encoding_copy(profile.mask),
        profile.detection.median_multiplier,
        profile.detection.baseline_window.as_secs_f64()
    )
}

fn hot_pixel_assessment_copy(
    assessment: &HotPixelReportAssessment,
    profile: Option<HotPixelProfile>,
) -> String {
    let median_multiplier = profile.map_or_else(
        || "the configured".to_owned(),
        |profile| profile.detection.median_multiplier.to_string(),
    );
    let slot_count = profile.map_or_else(
        || "configured".to_owned(),
        |profile| profile.mask.maximum_entries.to_string(),
    );
    match assessment {
        HotPixelReportAssessment::NoBaseline => {
            "No baseline has run. Check Hot Pixels uses a bounded idle window with preview live and no recording. No mask slots are selected by default.".into()
        }
        HotPixelReportAssessment::Measuring => {
            "Measuring the idle window. The detector never applies its proposal. The report is final after the window closes or Stop Check.".into()
        }
        HotPixelReportAssessment::Stale {
            report_generation,
            requested_generation,
        } => format!(
            "Stale report: generation {report_generation} does not belong to request {requested_generation}. Nothing can be applied. Run Check Hot Pixels again."
        ),
        HotPixelReportAssessment::Cancelled { generation } => format!(
            "Baseline generation {generation} was cancelled. There is no completed window. Run Check Hot Pixels again."
        ),
        HotPixelReportAssessment::Rejected {
            status,
            detail,
            recovery,
        } => format!("{status}: {detail} {recovery}"),
        HotPixelReportAssessment::Blocked { reason, recovery } => {
            format!("Not usable for a mask: {reason} {recovery}")
        }
        HotPixelReportAssessment::NoCandidates => {
            format!(
                "Completed, but no pixel exceeded {median_multiplier} × the median in this window. There are no slots to select or apply."
            )
        }
        HotPixelReportAssessment::Selectable => {
            format!(
                "Completed. Select only pixels you accept for this camera and session. The {slot_count}-slot proposal is not applied automatically."
            )
        }
    }
}

fn hot_pixel_assessment_color(
    assessment: &HotPixelReportAssessment,
    palette: crate::ui_design::Palette,
) -> u32 {
    match assessment {
        HotPixelReportAssessment::Selectable => palette.success,
        HotPixelReportAssessment::Measuring => palette.accent,
        HotPixelReportAssessment::NoBaseline | HotPixelReportAssessment::NoCandidates => {
            palette.secondary
        }
        HotPixelReportAssessment::Stale { .. } | HotPixelReportAssessment::Cancelled { .. } => {
            palette.warning
        }
        HotPixelReportAssessment::Rejected { .. } | HotPixelReportAssessment::Blocked { .. } => {
            palette.danger
        }
    }
}

fn hot_pixel_report_assessment(
    report: Option<&HotPixelBaselineReport>,
    requested_generation: u64,
) -> HotPixelReportAssessment {
    let Some(report) = report else {
        return HotPixelReportAssessment::NoBaseline;
    };
    if report.generation != requested_generation || requested_generation == 0 {
        return HotPixelReportAssessment::Stale {
            report_generation: report.generation,
            requested_generation,
        };
    }
    let profile = match hot_pixel_profile_for_report(report) {
        Ok(profile) => profile,
        Err(reason) => {
            return HotPixelReportAssessment::Blocked {
                reason,
                recovery: "Use a camera and worker that publish a supported hot-pixel mask profile, then run Check Hot Pixels again.",
            };
        }
    };
    match report.status {
        wire::HotPixelBaselineStatus::Idle => HotPixelReportAssessment::NoBaseline,
        wire::HotPixelBaselineStatus::Running => HotPixelReportAssessment::Measuring,
        wire::HotPixelBaselineStatus::Cancelled => HotPixelReportAssessment::Cancelled {
            generation: report.generation,
        },
        wire::HotPixelBaselineStatus::RejectedStaleGeneration => {
            HotPixelReportAssessment::Rejected {
                status: "Stale baseline request",
                detail: format!(
                    "The camera rejected generation {} as stale or already superseded.",
                    report.generation
                ),
                recovery: "Run Check Hot Pixels again so the camera receives a new generation.",
            }
        }
        wire::HotPixelBaselineStatus::RejectedAlreadyRunning => {
            HotPixelReportAssessment::Rejected {
                status: "Baseline already running",
                detail: "The camera is already measuring a hot-pixel baseline.".into(),
                recovery: "Stop the running check, then start another when recording is idle.",
            }
        }
        wire::HotPixelBaselineStatus::RejectedUnknownGeneration => {
            HotPixelReportAssessment::Rejected {
                status: "Unknown baseline generation",
                detail: format!(
                    "The camera has no active baseline for generation {}.",
                    report.generation
                ),
                recovery: "Run Check Hot Pixels again; a stale window cannot be finished.",
            }
        }
        wire::HotPixelBaselineStatus::RejectedNotIdle => HotPixelReportAssessment::Rejected {
            status: "Recording was not idle",
            detail: "The camera rejected the baseline because a recording was requested or active."
                .into(),
            recovery: "Stop recording, wait for it to flush and close, then run Check Hot Pixels again.",
        },
        wire::HotPixelBaselineStatus::RejectedGeometry => HotPixelReportAssessment::Rejected {
            status: "Baseline geometry rejected",
            detail: "The camera rejected the report geometry for its pixel-count buffer.".into(),
            recovery: "Restart the camera preview with a supported camera, then run the check again.",
        },
        wire::HotPixelBaselineStatus::Completed => {
            let Some(reason) = hot_pixel_degenerate_baseline_reason(report, profile) else {
                if report.candidate_count == 0 {
                    return HotPixelReportAssessment::NoCandidates;
                }
                return HotPixelReportAssessment::Selectable;
            };
            HotPixelReportAssessment::Blocked {
                reason,
                recovery: "Use a longer baseline with a stable, nonzero median. Cover the aperture for a dark defect run, then check again. Do not apply a mask from this report.",
            }
        }
        _ => HotPixelReportAssessment::Rejected {
            status: "Unsupported baseline status",
            detail: "The report status is not recognised by this build.".into(),
            recovery: "Update the application or start a new preview.",
        },
    }
}

fn hot_pixel_degenerate_baseline_reason(
    report: &HotPixelBaselineReport,
    profile: HotPixelProfile,
) -> Option<String> {
    if report.window_duration_us == 0 {
        return Some(
            "The baseline window has zero sensor duration, so its rates cannot be interpreted."
                .into(),
        );
    }
    if report.sampled_event_count == 0 {
        return Some(
            "The baseline saw no sensor events, so the median is absent rather than low.".into(),
        );
    }
    if !report.median_rate_hz.is_finite() || report.median_rate_hz <= 0.0 {
        return Some(format!(
            "The median pixel rate is {} over {} sampled events. A zero median makes the {} × median threshold flag ordinary dark pixels instead of defects.",
            format_hot_pixel_rate(report.median_rate_hz),
            format_hot_pixel_count(report.sampled_event_count),
            profile.detection.median_multiplier
        ));
    }
    if !report.threshold_rate_hz.is_finite() || report.threshold_rate_hz <= 0.0 {
        return Some(
            "The candidate threshold is zero, so ordinary pixels would be presented as defects."
                .into(),
        );
    }
    if report.sensor_width != profile.mask.sensor_width
        || report.sensor_height != profile.mask.sensor_height
    {
        return Some(format!(
            "The mask is defined for the {} × {} sensor profile; this report is {} × {}.",
            profile.mask.sensor_width,
            profile.mask.sensor_height,
            report.sensor_width,
            report.sensor_height
        ));
    }
    if report.overflow_count > u32::try_from(profile.detection.candidate_limit).unwrap_or(u32::MAX)
    {
        let qualifying = u64::from(report.candidate_count) + u64::from(report.overflow_count);
        return Some(format!(
            "The baseline flagged {} pixels, with {} beyond the {} candidate slots in the detection profile. That candidate flood is consistent with scene activity or a degenerate median, not a reviewable defect list.",
            format_hot_pixel_count(qualifying),
            format_hot_pixel_count(u64::from(report.overflow_count)),
            profile.detection.candidate_limit
        ));
    }
    None
}

fn hot_pixel_start_reason(snapshot: &Snapshot) -> Option<String> {
    if snapshot.hot_pixel.is_running() {
        return None;
    }
    if snapshot.source != Some(crate::capture_protocol::Source::Camera) {
        return Some(match snapshot.source {
            Some(crate::capture_protocol::Source::Replay) => {
                "Hot-pixel checks need a live camera, not a replay.".into()
            }
            Some(crate::capture_protocol::Source::Synthetic) => {
                "Hot-pixel checks need a live camera, not a synthetic preview.".into()
            }
            _ => "Start a camera preview before checking hot pixels.".into(),
        });
    }
    if snapshot.phase == Phase::Error {
        return Some("The camera session failed; start a new preview.".into());
    }
    if !snapshot.camera_ready || snapshot.phase == Phase::Starting {
        return Some("Waiting for the camera to finish connecting.".into());
    }
    if snapshot.phase != Phase::Running {
        return Some("Start a camera preview before checking hot pixels.".into());
    }
    if let Err(reason) = hot_pixel_capability_profile(snapshot) {
        return Some(reason);
    }
    if snapshot.pending_camera_reopen {
        return Some("Wait for the camera reconnect before starting a baseline.".into());
    }
    if snapshot.pending_configuration_request.is_some() {
        return Some(
            "Wait for the pending camera configuration request before starting a baseline; the sensor must stay fixed while measuring."
                .into(),
        );
    }
    match recording_phase_for_writes(
        snapshot
            .diagnostics
            .as_ref()
            .map(|diagnostics| diagnostics.recording.phase),
    ) {
        Some(wire::RecordingPhase::Idle) => None,
        Some(wire::RecordingPhase::Starting) => {
            Some("Wait for recording to start or be rejected before checking hot pixels.".into())
        }
        Some(wire::RecordingPhase::Recording) => {
            Some("Stop recording before checking hot pixels; a baseline must run while recording is idle.".into())
        }
        Some(wire::RecordingPhase::Flushing) => {
            Some("Wait for the recording to finish saving before checking hot pixels.".into())
        }
        Some(wire::RecordingPhase::Completed) => {
            Some("Start a new preview before checking hot pixels.".into())
        }
        Some(wire::RecordingPhase::Failed) => {
            Some("Start a new preview after the recording error before checking hot pixels.".into())
        }
        Some(_) => Some(
            "Recording state is unknown; wait until it is confirmed idle before checking hot pixels."
                .into(),
        ),
        None => Some("Wait for recording to be confirmed idle before checking hot pixels.".into()),
    }
}

fn hot_pixel_cancellation_copy(cancellation: HotPixelBaselineCancellation) -> String {
    let reason = match cancellation.reason {
        HotPixelBaselineCancellationReason::CameraReopen => "the camera reopened",
        HotPixelBaselineCancellationReason::SessionGenerationChanged => {
            "the camera session generation changed"
        }
        HotPixelBaselineCancellationReason::SourceNotReady => {
            "the camera source stopped being ready"
        }
        HotPixelBaselineCancellationReason::CalibratedRecordingStopped => {
            "Calibrate and Record stopped"
        }
        HotPixelBaselineCancellationReason::WorkerReported => {
            "the camera worker cancelled the baseline"
        }
    };
    format!(
        "Baseline generation {} was cancelled because {reason}. No sensor setting changed; run Check Hot Pixels again once the camera is ready.",
        cancellation.generation
    )
}

fn hot_pixel_apply_reason(
    snapshot: &Snapshot,
    controller: &DeviceControlsController,
    review: HotPixelReview,
    selection: &BTreeSet<(u16, u16)>,
    assessment: &HotPixelReportAssessment,
) -> Option<String> {
    if !assessment.is_selectable() {
        return Some(match assessment {
            HotPixelReportAssessment::NoBaseline => {
                "Run Check Hot Pixels to produce a completed baseline report.".into()
            }
            HotPixelReportAssessment::Measuring => {
                "Wait for the bounded baseline window to finish before applying a mask.".into()
            }
            HotPixelReportAssessment::Stale {
                report_generation,
                requested_generation,
            } => format!(
                "The report is stale (generation {report_generation}, requested {requested_generation}); run Check Hot Pixels again."
            ),
            HotPixelReportAssessment::Cancelled { .. } => {
                "A cancelled baseline has no completed candidate window; run Check Hot Pixels again."
                    .into()
            }
            HotPixelReportAssessment::Rejected { status, .. } => {
                format!("The camera rejected this baseline ({status}); no mask can be applied from it.")
            }
            HotPixelReportAssessment::Blocked { reason, .. } => {
                format!("The completed baseline is not usable for a mask: {reason}")
            }
            HotPixelReportAssessment::NoCandidates => {
                let median_multiplier = snapshot
                    .hot_pixel
                    .latest_report
                    .as_ref()
                    .and_then(|report| hot_pixel_profile_for_report(report).ok())
                    .map_or_else(
                        || "the active".to_owned(),
                        |profile| profile.detection.median_multiplier.to_string(),
                    );
                format!(
                    "No pixel exceeded {median_multiplier} × the median in this window; there are no slots to apply."
                )
            }
            HotPixelReportAssessment::Selectable => unreachable!(),
        });
    }
    if selection.is_empty() {
        return Some(
            "Select at least one candidate pixel; no slots are selected by default.".into(),
        );
    }
    if !review.is_confirmed() {
        return Some(
            "Confirm that you reviewed the selected slots and verified the active slot convention with a known pixel."
                .into(),
        );
    }
    if !writes_allowed(snapshot) {
        return Some(sensor_write_lock_reason(snapshot).unwrap_or_else(|| {
            "Sensor writes require a ready camera with recording confirmed idle.".into()
        }));
    }
    if snapshot.pending_camera_reopen {
        return Some("Wait for the pending camera reconnect before applying a mask.".into());
    }
    if controller.pending_for_ui(snapshot).is_some() {
        return Some("Wait for the outstanding camera configuration request to finish.".into());
    }
    if controller.submitted_request().is_some() && !controller.may_submit_after_result(snapshot) {
        return Some(
            "A matching camera driver-call return is required before submitting another request."
                .into(),
        );
    }
    let Some(draft) = controller.configuration() else {
        return Some("Wait for the camera's current configuration before applying a mask.".into());
    };
    let Some(acknowledged) = controller
        .applied()
        .or(snapshot.acknowledged_configuration.as_ref())
    else {
        return Some("Wait for the camera's current configuration to be acknowledged.".into());
    };
    let mut comparison = draft.clone();
    comparison.pixel_mask = acknowledged.pixel_mask.clone();
    if comparison != *acknowledged {
        return Some(
            "Apply or revert other staged sensor changes before applying a hot-pixel mask; this apply submits the complete configuration."
                .into(),
        );
    }
    let Some(capabilities) = snapshot.device_capabilities.as_ref() else {
        return Some("Camera descriptors are unavailable for a pixel-mask update.".into());
    };
    let Some(descriptor) = capabilities
        .attributes
        .iter()
        .find(|attribute| attribute.id == wire::AttributeId::PixelMask)
    else {
        return Some("This camera does not describe a writable pixel mask.".into());
    };
    if !descriptor_live_writable(descriptor) {
        return Some("The pixel mask is not live-writable for this camera.".into());
    }
    None
}

fn hot_pixel_mask_words(
    candidates: &[&HotPixelCandidateReport],
    profile: HotPixelProfile,
) -> Result<Vec<u64>, String> {
    profile
        .mask
        .validate()
        .map_err(|error| format!("hot-pixel mask profile is invalid: {error}"))?;
    if candidates.is_empty() {
        return Err("Select at least one candidate pixel.".into());
    }
    let limit = hot_pixel_selection_limit(profile);
    if candidates.len() > limit {
        return Err(format!(
            "The {}-slot mask cannot hold {} selected pixels.",
            limit,
            candidates.len()
        ));
    }
    let mut words = vec![0_u64; profile.mask.word_count];
    let mut seen = BTreeSet::new();
    for (slot, candidate) in candidates.iter().enumerate() {
        if !seen.insert((candidate.x, candidate.y)) {
            return Err(format!(
                "Candidate ({}, {}) is selected more than once.",
                candidate.x, candidate.y
            ));
        }
        profile
            .mask
            .place_pixel(&mut words, slot, candidate.x, candidate.y)
            .map_err(|error| {
                format!(
                    "Candidate ({}, {}) cannot be packed into the {} × {} mask profile: {error}",
                    candidate.x, candidate.y, profile.mask.sensor_width, profile.mask.sensor_height
                )
            })?;
    }
    Ok(words)
}

fn hot_pixel_dominant_share(report: &HotPixelBaselineReport) -> Option<f64> {
    let dominant = report.candidates.first()?;
    if report.sampled_event_count == 0 {
        return None;
    }
    Some(dominant.event_count as f64 / report.sampled_event_count as f64)
}

fn format_hot_pixel_count(value: u64) -> String {
    let digits = value.to_string();
    let mut formatted = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, character) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            formatted.push(',');
        }
        formatted.push(character);
    }
    formatted
}

fn format_hot_pixel_rate(rate_hz: f64) -> String {
    if !rate_hz.is_finite() {
        return "Unknown".into();
    }
    if rate_hz >= 1.0e6 {
        format!("{:.3} MHz", rate_hz / 1.0e6)
    } else if rate_hz >= 1.0e3 {
        format!("{:.3} kHz", rate_hz / 1.0e3)
    } else {
        format!("{rate_hz:.3} Hz")
    }
}

fn hot_pixel_summary_text(
    report: &HotPixelBaselineReport,
    requested_generation: u64,
    selection: &BTreeSet<(u16, u16)>,
) -> String {
    let assessment = hot_pixel_report_assessment(Some(report), requested_generation);
    let profile = report.profile.active();
    let median_multiplier = profile.map_or_else(
        || "profile unavailable".to_owned(),
        |profile| format!("{} ×", profile.detection.median_multiplier),
    );
    let candidate_limit = profile.map_or_else(
        || "reported".to_owned(),
        |profile| profile.detection.candidate_limit.to_string(),
    );
    let profile_copy = match report.profile {
        HotPixelProfileState::Active(profile) => hot_pixel_profile_summary(profile),
        HotPixelProfileState::Legacy => {
            "legacy report without a pixel-mask profile; selection and apply are unavailable".into()
        }
        HotPixelProfileState::Unsupported { mask, .. } => format!(
            "unsupported pixel masks for the reported {} × {} geometry; selection and apply are unavailable",
            mask.sensor_width, mask.sensor_height
        ),
    };
    let mut lines = vec![
        format!("Hot-pixel baseline generation {}", report.generation),
        format!("Status: {:?}; assessment: {:?}", report.status, assessment),
        format!("Mask profile: {profile_copy}"),
        format!(
            "Window: {:.6} s ({} µs, sensor clock); sampled events: {}",
            report.window_duration_us as f64 / 1.0e6,
            format_hot_pixel_count(report.window_duration_us),
            format_hot_pixel_count(report.sampled_event_count)
        ),
        format!(
            "Median pixel rate: {}; threshold ({median_multiplier} median): {}",
            format_hot_pixel_rate(report.median_rate_hz),
            format_hot_pixel_rate(report.threshold_rate_hz)
        ),
        format!(
            "Candidates captured: {}; beyond {candidate_limit} candidate slots: {}",
            format_hot_pixel_count(u64::from(report.candidate_count)),
            format_hot_pixel_count(u64::from(report.overflow_count))
        ),
    ];
    if let Some(dominant) = report.candidates.first() {
        let share = hot_pixel_dominant_share(report).unwrap_or(0.0) * 100.0;
        let multiple = if report.median_rate_hz > 0.0 {
            dominant.rate_hz / report.median_rate_hz
        } else {
            0.0
        };
        lines.push(format!(
            "Dominant pixel: ({}, {}) · {} events · {} · {:.1} × median · {:.3}% of sampled events",
            dominant.x,
            dominant.y,
            format_hot_pixel_count(dominant.event_count),
            format_hot_pixel_rate(dominant.rate_hz),
            multiple,
            share
        ));
    }
    lines.push(format!(
        "Selected slots: {} (none selected by default)",
        if selection.is_empty() {
            "0".to_owned()
        } else {
            selection
                .iter()
                .map(|(x, y)| format!("({x}, {y})"))
                .collect::<Vec<_>>()
                .join(", ")
        }
    ));
    let convention = match profile {
        Some(profile) => match profile.mask.encoding {
            PixelMaskEncoding::RowMajorCode { index_offset } => format!(
                "Slot convention: {} × {}, {} entries across {} × {}-bit words, code = x + y × {} + {index_offset}. The native updater flips the sensor row when decoding, so orientation must be verified with a known pixel before applying.",
                profile.mask.sensor_width,
                profile.mask.sensor_height,
                profile.mask.maximum_entries,
                profile.mask.word_count,
                profile.mask.word_bits,
                profile.mask.sensor_width
            ),
            PixelMaskEncoding::PackedCoordinateList => format!(
                "Slot convention: {} × {}, {} entries across {} × {}-bit words, packed coordinate codes. Verify the coordinate fields and orientation with a known pixel before applying.",
                profile.mask.sensor_width,
                profile.mask.sensor_height,
                profile.mask.maximum_entries,
                profile.mask.word_count,
                profile.mask.word_bits
            ),
            PixelMaskEncoding::Bitmap => format!(
                "Slot convention: {} × {} bitmap mask across {} × {}-bit words. Verify the bitmap orientation with a known pixel before applying.",
                profile.mask.sensor_width,
                profile.mask.sensor_height,
                profile.mask.word_count,
                profile.mask.word_bits
            ),
            PixelMaskEncoding::Unsupported => {
                "Slot convention: unsupported by the active mask profile.".to_owned()
            }
        },
        None => "Slot convention: unavailable because the report has no supported mask profile."
            .to_owned(),
    };
    lines.push(convention);
    lines.join("\n")
}

fn hot_pixel_calibration_status_copy(status: HotPixelCalibrationStatus) -> String {
    match status {
        HotPixelCalibrationStatus::Unavailable(reason) => {
            let detail = match reason {
                HotPixelCalibrationUnavailableReason::NoBaseline => {
                    "no baseline has run in this camera session"
                }
            };
            format!("Unavailable: {detail}.")
        }
        HotPixelCalibrationStatus::AwaitingVerification => {
            "Awaiting post-mask verification for the applied mask.".into()
        }
        HotPixelCalibrationStatus::Current => {
            "Current: post-mask verification matches the active camera session and applied mask."
                .into()
        }
        HotPixelCalibrationStatus::Invalidated(reason) => {
            let detail = match reason {
                HotPixelCalibrationInvalidationReason::ConfigurationApplySubmitted => {
                    "a camera configuration apply was submitted"
                }
                HotPixelCalibrationInvalidationReason::CameraReopenSubmitted => {
                    "a camera reopen was submitted"
                }
                HotPixelCalibrationInvalidationReason::CameraReopened => {
                    "the camera session reopened"
                }
                HotPixelCalibrationInvalidationReason::MaskChanged => "the pixel mask changed",
                HotPixelCalibrationInvalidationReason::SessionGenerationChanged => {
                    "the camera session generation changed"
                }
                HotPixelCalibrationInvalidationReason::ConfigurationRejected => {
                    "the configuration request was rejected"
                }
            };
            format!(
                "Invalidated: {detail}. Run a baseline, apply the reviewed mask and verify it again."
            )
        }
    }
}

fn hot_pixel_calibration_status_color(
    status: HotPixelCalibrationStatus,
    palette: crate::ui_design::Palette,
) -> u32 {
    match status {
        HotPixelCalibrationStatus::Current => palette.success,
        HotPixelCalibrationStatus::AwaitingVerification => palette.warning,
        HotPixelCalibrationStatus::Invalidated(_) => palette.danger,
        HotPixelCalibrationStatus::Unavailable(_) => palette.secondary,
    }
}

fn calibrated_recording_selection_copy(selection: &HotPixelMaskSelection) -> String {
    match selection {
        HotPixelMaskSelection::Dominant => "dominant ranked pixel".into(),
        HotPixelMaskSelection::Detected => "all detected candidates".into(),
        HotPixelMaskSelection::Selected(selection) => {
            let coordinates = selection
                .iter()
                .take(8)
                .map(|(x, y)| format!("({x}, {y})"))
                .collect::<Vec<_>>()
                .join(", ");
            let suffix = if selection.len() > 8 {
                format!(" … +{} more", selection.len() - 8)
            } else {
                String::new()
            };
            format!(
                "{} selected slot(s): {coordinates}{suffix}",
                selection.len()
            )
        }
    }
}

fn calibrated_recording_copy(state: &CalibratedRecordingState) -> String {
    match state.stage() {
        CalibratedRecordingStage::Idle => {
            "Calibrate and Record is not running. The manual Check Hot Pixels and Apply Selected Mask controls stay independent.".into()
        }
        CalibratedRecordingStage::Baseline
        | CalibratedRecordingStage::Apply
        | CalibratedRecordingStage::Reopen
        | CalibratedRecordingStage::Verification
        | CalibratedRecordingStage::RecordingStart => state.plan().map_or_else(
            || format!("Calibrate and Record: {} in progress.", state.stage().label()),
            |plan| {
                format!(
                    "Calibrate and Record: {} in progress. Destination: {}. Selection: {}. Recording starts only after post-mask verification for the reopened session and applied mask.",
                    state.stage().label(),
                    plan.destination,
                    calibrated_recording_selection_copy(&plan.selection)
                )
            },
        ),
        CalibratedRecordingStage::Completed => state.plan().map_or_else(
            || "Calibrate and Record completed without a preserved plan.".into(),
            |plan| {
                if plan.start_recording {
                    format!(
                        "Recording start submitted for {} with the preserved context and applied mask. Post-mask verification is current for the reopened camera session.",
                        plan.destination
                    )
                } else {
                    "Hot-pixel calibration completed: mask applied, camera reopened and verified. Recording was not started.".into()
                }
            },
        ),
        CalibratedRecordingStage::Failed => state
            .failure()
            .map_or_else(
                || "Calibrate and Record stopped without a failure reason.".into(),
                |failure| failure.copy(),
            ),
        CalibratedRecordingStage::Cancelled => state
            .cancellation()
            .map_or_else(
                || "Calibrate and Record was cancelled before recording started.".into(),
                |cancellation| cancellation.copy(),
            ),
    }
}

fn calibrated_recording_color(
    state: &CalibratedRecordingState,
    palette: crate::ui_design::Palette,
) -> u32 {
    match state.stage() {
        CalibratedRecordingStage::Completed => palette.success,
        CalibratedRecordingStage::Failed => palette.danger,
        CalibratedRecordingStage::Cancelled => palette.warning,
        CalibratedRecordingStage::Idle => palette.secondary,
        CalibratedRecordingStage::Baseline
        | CalibratedRecordingStage::Apply
        | CalibratedRecordingStage::Reopen
        | CalibratedRecordingStage::Verification
        | CalibratedRecordingStage::RecordingStart => palette.accent,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum HotPixelReview {
    #[default]
    Pending,
    Confirmed,
}

impl HotPixelReview {
    fn is_confirmed(self) -> bool {
        matches!(self, Self::Confirmed)
    }

    fn reset(&mut self) {
        *self = Self::Pending;
    }

    fn toggle(&mut self) {
        *self = if self.is_confirmed() {
            Self::Pending
        } else {
            Self::Confirmed
        };
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HotPixelDeadlinePurpose {
    ManualBaseline,
    CalibratedVerification,
}

#[derive(Default)]
enum HotPixelDeadline {
    #[default]
    Idle,
    Armed {
        generation: u64,
        purpose: HotPixelDeadlinePurpose,
        _task: gpui::Task<()>,
    },
}

impl HotPixelDeadline {
    fn arm(&mut self, generation: u64, purpose: HotPixelDeadlinePurpose, task: gpui::Task<()>) {
        *self = Self::Armed {
            generation,
            purpose,
            _task: task,
        };
    }

    fn disarm_purpose(&mut self, purpose: HotPixelDeadlinePurpose) {
        if matches!(self, Self::Armed { purpose: armed, .. } if *armed == purpose) {
            *self = Self::Idle;
        }
    }

    fn is_armed_for(&self, generation: u64, purpose: HotPixelDeadlinePurpose) -> bool {
        matches!(
            self,
            Self::Armed {
                generation: armed_generation,
                purpose: armed_purpose,
                ..
            } if *armed_generation == generation && *armed_purpose == purpose
        )
    }
}

struct HotPixelBaselineWorkflow {
    selection: BTreeSet<(u16, u16)>,
    selection_generation: u64,
    review: HotPixelReview,
    deadline: HotPixelDeadline,
    observed_cancellation_generation: Option<u64>,
    profile: Option<HotPixelProfile>,
    calibrated_message: String,
    message: String,
}

impl Default for HotPixelBaselineWorkflow {
    fn default() -> Self {
        Self {
            selection: BTreeSet::new(),
            selection_generation: 0,
            review: HotPixelReview::Pending,
            deadline: HotPixelDeadline::Idle,
            observed_cancellation_generation: None,
            profile: None,
            calibrated_message: calibrated_recording_copy(
                &CalibratedRecordingState::default(),
            ),
            message: "No hot-pixel baseline has run in this session. No mask slots are selected by default.".into(),
        }
    }
}

impl HotPixelBaselineWorkflow {
    fn selected_candidates<'a>(
        &self,
        report: &'a HotPixelBaselineReport,
    ) -> Vec<&'a HotPixelCandidateReport> {
        report
            .candidates
            .iter()
            .filter(|candidate| self.selection.contains(&(candidate.x, candidate.y)))
            .collect()
    }

    fn toggle_candidate(&mut self, x: u16, y: u16) {
        let limit = self.profile.map_or(0, hot_pixel_selection_limit);
        if !self.selection.remove(&(x, y)) && self.selection.len() < limit {
            self.selection.insert((x, y));
        }
        self.review.reset();
    }

    fn clear_selection(&mut self) {
        self.selection.clear();
        self.review.reset();
        self.message = "Cleared all hot-pixel slot selections.".into();
    }

    fn observe_calibrated_recording(&mut self, state: &CalibratedRecordingState) {
        let copy = calibrated_recording_copy(state);
        if self.calibrated_message != copy {
            self.calibrated_message = copy;
        }
    }

    fn sync(&mut self, snapshot: &Snapshot, supervisor: &Supervisor) {
        self.profile = hot_pixel_capability_profile(snapshot).ok().or_else(|| {
            snapshot
                .hot_pixel
                .latest_report
                .as_ref()
                .and_then(|report| hot_pixel_profile_for_report(report).ok())
        });
        let report_generation = snapshot
            .hot_pixel
            .latest_report
            .as_ref()
            .map(|report| report.generation)
            .unwrap_or(0);
        if report_generation != self.selection_generation {
            self.selection_generation = report_generation;
            self.selection.clear();
            self.review.reset();
        }
        if let Some(cancellation) = snapshot.hot_pixel.cancellation()
            && self.observed_cancellation_generation != Some(cancellation.generation)
        {
            self.observed_cancellation_generation = Some(cancellation.generation);
            self.message = hot_pixel_cancellation_copy(cancellation);
            self.deadline
                .disarm_purpose(HotPixelDeadlinePurpose::ManualBaseline);
        }
        if !snapshot.hot_pixel.is_running() {
            self.deadline
                .disarm_purpose(HotPixelDeadlinePurpose::ManualBaseline);
        }
        if snapshot.hot_pixel.awaiting_generation().is_none() {
            return;
        }
        if snapshot.source != Some(crate::capture_protocol::Source::Camera)
            || snapshot.phase != Phase::Running
            || !snapshot.camera_ready
        {
            match supervisor
                .cancel_hot_pixel_baseline(HotPixelBaselineCancellationReason::SourceNotReady)
            {
                Some(generation) => {
                    self.observed_cancellation_generation = Some(generation);
                    self.message = hot_pixel_cancellation_copy(HotPixelBaselineCancellation {
                        generation,
                        reason: HotPixelBaselineCancellationReason::SourceNotReady,
                    });
                }
                None => {
                    self.message = "The camera session ended while the hot-pixel baseline was running; no report can be applied. Start preview and run Check Hot Pixels again.".into();
                }
            }
            self.deadline
                .disarm_purpose(HotPixelDeadlinePurpose::ManualBaseline);
            return;
        }
        if !hot_pixel_idle(snapshot) && !snapshot.hot_pixel.stop_requested() {
            match supervisor.stop_hot_pixel_baseline() {
                Ok(_) => {
                    self.message = "Recording is no longer idle, so the hot-pixel baseline was stopped. No sensor setting changed; run the check again once recording is idle.".into();
                }
                Err(error) => self.message = error,
            }
            self.deadline
                .disarm_purpose(HotPixelDeadlinePurpose::ManualBaseline);
        }
    }

    fn start(&mut self, supervisor: &Supervisor, cx: &mut Context<'_, DeviceControlsWindow>) {
        let profile = match hot_pixel_capability_profile(&supervisor.snapshot())
            .or_else(|reason| self.profile.ok_or(reason))
        {
            Ok(profile) => profile,
            Err(error) => {
                self.message = error;
                cx.notify();
                return;
            }
        };
        let window = profile.detection.baseline_window;
        match supervisor.start_hot_pixel_baseline() {
            Ok(generation) => {
                self.profile = Some(profile);
                self.selection.clear();
                self.review.reset();
                self.message = format!(
                    "Baseline generation {generation} started. Measuring for up to {:.0} s with preview live; no recording file is created. Cover the aperture for a dark defect run and keep biases fixed.",
                    window.as_secs_f64()
                );
                self.arm_deadline(generation, window, cx);
            }
            Err(error) => self.message = error,
        }
        cx.notify();
    }

    fn stop(&mut self, supervisor: &Supervisor, cx: &mut Context<'_, DeviceControlsWindow>) {
        match supervisor.stop_hot_pixel_baseline() {
            Ok(generation) => {
                self.message = format!(
                    "Stop requested for baseline generation {generation}; waiting for the final report. Preview and recording stay independent."
                );
                self.deadline
                    .disarm_purpose(HotPixelDeadlinePurpose::ManualBaseline);
            }
            Err(error) => self.message = error,
        }
        cx.notify();
    }

    fn arm_deadline(
        &mut self,
        generation: u64,
        window: Duration,
        cx: &mut Context<'_, DeviceControlsWindow>,
    ) {
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(window).await;
            let _ = this.update(cx, |view, cx| view.finish_hot_pixel_window(generation, cx));
        });
        self.deadline
            .arm(generation, HotPixelDeadlinePurpose::ManualBaseline, task);
    }

    fn finish_hot_pixel_window(
        &mut self,
        generation: u64,
        supervisor: &Supervisor,
        cx: &mut Context<'_, DeviceControlsWindow>,
    ) {
        if !self
            .deadline
            .is_armed_for(generation, HotPixelDeadlinePurpose::ManualBaseline)
        {
            return;
        }
        self.deadline
            .disarm_purpose(HotPixelDeadlinePurpose::ManualBaseline);
        if supervisor.snapshot().hot_pixel.awaiting_generation() != Some(generation) {
            cx.notify();
            return;
        }
        match supervisor.stop_hot_pixel_baseline() {
            Ok(_) => {
                let window_copy = self.profile.map_or_else(
                    || "The bounded baseline window closed".to_owned(),
                    |profile| {
                        format!(
                            "The bounded {:.0} s baseline window closed",
                            profile.detection.baseline_window.as_secs_f64()
                        )
                    },
                );
                self.message = format!(
                    "{window_copy}; finalizing the report. Preview and recording stay independent."
                );
            }
            Err(error) => self.message = error,
        }
        cx.notify();
    }

    fn apply_mask(
        &mut self,
        controller: &mut DeviceControlsController,
        supervisor: &Supervisor,
        snapshot: &Snapshot,
    ) -> Result<String, String> {
        let report = snapshot
            .hot_pixel
            .latest_report
            .as_ref()
            .ok_or_else(|| "Run Check Hot Pixels before applying a mask.".to_string())?;
        let assessment =
            hot_pixel_report_assessment(Some(report), snapshot.hot_pixel.requested_generation());
        if let Some(reason) = hot_pixel_apply_reason(
            snapshot,
            controller,
            self.review,
            &self.selection,
            &assessment,
        ) {
            return Err(reason);
        }
        let profile = hot_pixel_profile_for_report(report)?;
        let selected = self.selected_candidates(report);
        let words = hot_pixel_mask_words(&selected, profile)?;
        if words.len() != profile.mask.word_count {
            return Err(format!(
                "The hot-pixel mask must contain exactly {} words; packed {}.",
                profile.mask.word_count,
                words.len()
            ));
        }
        let selected_slots = selected
            .iter()
            .enumerate()
            .map(|(slot, candidate)| HotPixelCalibrationSlot {
                slot,
                x: candidate.x,
                y: candidate.y,
            })
            .collect();
        let application = HotPixelMaskApplication {
            pre_mask_report: report.clone(),
            selected_slots,
            applied_mask_words: words.clone(),
        };
        let original = controller
            .configuration()
            .cloned()
            .ok_or_else(|| "Camera configuration is not available.".to_string())?;
        let mut draft = original.clone();
        draft.pixel_mask = words;
        configuration::validate_sensor_configuration(&draft, None)
            .map_err(|error| format!("Invalid hot-pixel mask: {error:?}"))?;
        controller.session.set_draft(draft);
        match controller.apply_hot_pixel_mask(supervisor, snapshot, application) {
            Ok(request) => {
                self.review.reset();
                Ok(format!(
                    "Submitted request {} with {} selected hot-pixel slot(s) through the camera configuration request. The session calibration is awaiting a post-mask verification report; a driver-call return is not hardware verification.",
                    request.request_id,
                    selected.len()
                ))
            }
            Err(error) => {
                controller.session.set_draft(original);
                Err(error)
            }
        }
    }
}

fn hot_pixel_idle(snapshot: &Snapshot) -> bool {
    source_write_policy(
        snapshot.source,
        &snapshot.phase,
        snapshot.camera_ready,
        recording_phase_for_writes(
            snapshot
                .diagnostics
                .as_ref()
                .map(|diagnostics| diagnostics.recording.phase),
        ),
    )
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
    show_sensor_rationale: bool,
    show_diagnostics_details: bool,
    preset_busy: bool,
    preset_message: String,
    hot_pixel: HotPixelBaselineWorkflow,
    _snapshot_subscription: SnapshotSubscription,
    _snapshot_task: gpui::Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl DeviceControlsWindow {
    pub fn new(supervisor: Supervisor, window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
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
                this.hot_pixel.sync(snapshot, &this.supervisor);
                this.advance_calibrated_recording(cx);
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
            message: "No draft changes. Camera values stay unavailable until a supported camera connects.".into(),
            show_expert_raw_thresholds: false,
            edit_is_expert_raw_threshold: false,
            show_advanced_biases: false,
            show_sensor_rationale: false,
            show_diagnostics_details: false,
            preset_busy: false,
            preset_message: "No preset file selected.".into(),
            hot_pixel: HotPixelBaselineWorkflow::default(),
            _snapshot_subscription: snapshot_subscription,
            _snapshot_task: snapshot_task,
            _subscriptions: vec![appearance, bounds],
        }
    }

    fn begin_edit(&mut self, target: EditTarget, window: &mut Window, cx: &mut Context<'_, Self>) {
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

    fn preset_input(&self) -> Result<(PresetDraftCheckpoint, PresetDriver), String> {
        if self.preset_busy || self.edit_target.is_some() {
            return Err(
                "Finish the active editor or file operation before saving or loading a preset."
                    .into(),
            );
        }
        let snapshot = self.supervisor.snapshot();
        let checkpoint = self.controller.preset_checkpoint(&snapshot)?;
        let driver = snapshot
            .device_capabilities
            .as_ref()
            .ok_or_else(|| "Camera descriptors are unavailable.".to_string())
            .and_then(PresetDriver::from_capabilities)?;
        Ok((checkpoint, driver))
    }

    fn save_preset(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let (checkpoint, driver) = match self.preset_input() {
            Ok(input) => input,
            Err(error) => {
                self.preset_message = error;
                cx.notify();
                return;
            }
        };
        self.preset_busy = true;
        self.preset_message =
            "Choose a new preset filename. Existing files cannot be replaced.".into();
        let focus = window.focused(cx);
        let directory = std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("/"));
        let selection = cx.prompt_for_new_path(&directory, Some("Camera draft.sensor-preset"));
        cx.spawn_in(window, async move |this, cx| {
            let result = match selection.await {
                Ok(Ok(Some(path))) => cx.background_executor().spawn(async move {
                    sensor_presets::save_new(&path, driver, checkpoint.draft)
                        .map(|preset| format!("Saved '{}' as an unverified operator draft at {}. {}. Existing files were not replaced.", preset.name, path.display(), preset.driver.label()))
                }).await,
                Ok(Ok(None)) => Ok("Preset save cancelled.".into()),
                Ok(Err(error)) => Err(format!("Cannot open preset save panel: {error}")),
                Err(error) => Err(format!("Preset save panel closed: {error}")),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.preset_busy = false;
                this.preset_message = result.unwrap_or_else(|error| error);
                if let Some(focus) = focus { focus.focus(window, cx); }
                cx.notify();
            });
        }).detach();
        cx.notify();
    }

    fn load_preset(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let (checkpoint, driver) = match self.preset_input() {
            Ok(input) => input,
            Err(error) => {
                self.preset_message = error;
                cx.notify();
                return;
            }
        };
        self.preset_busy = true;
        self.preset_message =
            "Choose a .sensor-preset file to validate and load into the draft.".into();
        let focus = window.focused(cx);
        let selection = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Load sensor preset into draft".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = match selection.await {
                Ok(Ok(Some(paths))) if paths.len() == 1 => {
                    let path = paths.into_iter().next().unwrap();
                    cx.background_executor().spawn(async move {
                        sensor_presets::load(&path, &driver).map(|preset| Some((path, preset)))
                    }).await
                }
                Ok(Ok(None)) => Ok(None),
                Ok(Ok(Some(_))) => Err("Select exactly one preset file.".into()),
                Ok(Err(error)) => Err(format!("Cannot open preset file panel: {error}")),
                Err(error) => Err(format!("Preset file panel closed: {error}")),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.preset_busy = false;
                this.preset_message = match result {
                    Ok(Some((path, preset))) if this.edit_target.is_none() => {
                        let snapshot = this.supervisor.snapshot();
                        this.controller.sync(&snapshot);
                        match this.controller.stage_preset(&preset, &checkpoint, &snapshot, this.show_expert_raw_thresholds) {
                            Ok(()) => format!("Loaded '{}' from {} into session {} draft. {}. Review the values, then use Apply for live changes and Reconnect Camera for open-time settings. Hardware state is unverified.", preset.name, path.display(), checkpoint.session_generation, preset.driver.label()),
                            Err(error) => error,
                        }
                    }
                    Ok(Some(_)) => "An editor was opened while loading. Finish the edit, then load the preset again.".into(),
                    Ok(None) => "Preset load cancelled.".into(),
                    Err(error) => error,
                };
                if let Some(focus) = focus { focus.focus(window, cx); }
                cx.notify();
            });
        }).detach();
        cx.notify();
    }

    fn paste_edit(&mut self, cx: &mut Context<'_, Self>) {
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
        cx: &mut Context<'_, Self>,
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

    fn commit_edit(&mut self, cx: &mut Context<'_, Self>) {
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
                self.message = "Draft updated. Apply submits the full configuration; a driver-call return does not prove application or readback.".into();
                self.edit_target = None;
                self.edit_is_expert_raw_threshold = false;
            }
            Err(error) => self.message = error,
        }
        cx.notify();
    }

    fn change(
        &mut self,
        cx: &mut Context<'_, Self>,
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

    fn apply(&mut self, cx: &mut Context<'_, Self>) {
        let snapshot = self.supervisor.snapshot();
        match self.controller.apply(&self.supervisor, &snapshot) {
            Ok(request) => {
                self.message = format!(
                    "Live sensor changes submitted as request {}; waiting for the matching driver-call return. Open-time settings remain staged. Application and device readback are not verified.",
                    request.request_id
                )
            }
            Err(error) => self.message = error,
        }
        cx.notify();
    }

    fn apply_reopen(&mut self, cx: &mut Context<'_, Self>) {
        let snapshot = self.supervisor.snapshot();
        match self.controller.apply_reopen(&self.supervisor, &snapshot) {
            Ok(()) => {
                self.message = "Reconnecting the same camera with the requested settings. Waiting for a fresh session; sensor readback remains unavailable.".into()
            }
            Err(error) => self.message = error,
        }
        cx.notify();
    }

    fn revert(&mut self, cx: &mut Context<'_, Self>) {
        match self.controller.revert() {
            Ok(()) => self.message =
                "Draft restored from the last confirmed settings. Device values stay unverified."
                    .into(),
            Err(error) => self.message = error,
        }
        self.edit_target = None;
        self.edit_is_expert_raw_threshold = false;
        cx.notify();
    }

    fn start_hot_pixel_baseline(&mut self, cx: &mut Context<'_, Self>) {
        self.hot_pixel.start(&self.supervisor, cx);
        self.message = self.hot_pixel.message.clone();
    }

    fn stop_hot_pixel_baseline(&mut self, cx: &mut Context<'_, Self>) {
        self.hot_pixel.stop(&self.supervisor, cx);
        self.message = self.hot_pixel.message.clone();
    }

    fn finish_hot_pixel_window(&mut self, generation: u64, cx: &mut Context<'_, Self>) {
        self.hot_pixel
            .finish_hot_pixel_window(generation, &self.supervisor, cx);
        self.message = self.hot_pixel.message.clone();
    }

    fn apply_hot_pixel_mask(&mut self, cx: &mut Context<'_, Self>) {
        let snapshot = self.supervisor.snapshot();
        match self
            .hot_pixel
            .apply_mask(&mut self.controller, &self.supervisor, &snapshot)
        {
            Ok(message) => self.message = message,
            Err(error) => self.message = error,
        }
        cx.notify();
    }

    fn start_calibrated_recording(&mut self, cx: &mut Context<'_, Self>) {
        let snapshot = self.supervisor.snapshot();
        let selection = if self.hot_pixel.selection.is_empty() {
            HotPixelMaskSelection::Detected
        } else {
            HotPixelMaskSelection::Selected(self.hot_pixel.selection.clone())
        };
        let settings =
            crate::settings::Settings::load_outcome_from(&crate::settings::Settings::file_path())
                .ok()
                .flatten()
                .unwrap_or_default();
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let destination = crate::recording_policy::session_stem(&settings.output_dir, timestamp)
            .with_extension("mcap")
            .to_string_lossy()
            .into_owned();
        let accumulation_ms = snapshot
            .diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.preview.accumulation_ms)
            .unwrap_or(settings.accumulation_ms);
        match self.supervisor.start_calibrated_recording(
            destination,
            accumulation_ms,
            selection,
            true,
            true,
        ) {
            Ok(()) => {
                let state = self.supervisor.calibrated_recording();
                self.hot_pixel.observe_calibrated_recording(&state);
                self.arm_calibrated_deadline(&state, cx);
                self.message = self.hot_pixel.calibrated_message.clone();
            }
            Err(error) => self.message = error,
        }
        cx.notify();
    }

    fn advance_calibrated_recording(&mut self, cx: &mut Context<'_, Self>) {
        let before = self.supervisor.calibrated_recording();
        if before.is_active() {
            let advance = self.supervisor.advance_calibrated_recording();
            let after = self.supervisor.calibrated_recording();
            self.hot_pixel.observe_calibrated_recording(&after);
            self.arm_calibrated_deadline(&after, cx);
            if before.stage() != after.stage() {
                cx.notify();
            }
            if let CalibratedRecordingAdvance::Failed(failure) = advance {
                self.message = failure.copy();
            }
        } else {
            self.hot_pixel.observe_calibrated_recording(&before);
            self.arm_calibrated_deadline(&before, cx);
        }
    }

    fn arm_calibrated_deadline(
        &mut self,
        state: &CalibratedRecordingState,
        cx: &mut Context<'_, Self>,
    ) {
        let Some((generation, remaining)) = state.baseline_deadline() else {
            self.hot_pixel
                .deadline
                .disarm_purpose(HotPixelDeadlinePurpose::CalibratedVerification);
            return;
        };
        if self
            .hot_pixel
            .deadline
            .is_armed_for(generation, HotPixelDeadlinePurpose::CalibratedVerification)
        {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(remaining.max(Duration::from_millis(10)))
                .await;
            let _ = this.update(cx, |view, cx| view.advance_calibrated_recording(cx));
        });
        self.hot_pixel.deadline.arm(
            generation,
            HotPixelDeadlinePurpose::CalibratedVerification,
            task,
        );
    }

    fn cancel_calibrated_recording(&mut self, cx: &mut Context<'_, Self>) {
        match self
            .supervisor
            .cancel_calibrated_recording(CalibratedRecordingCancellationReason::OperatorRequested)
        {
            Some(cancellation) => {
                let state = self.supervisor.calibrated_recording();
                self.hot_pixel.observe_calibrated_recording(&state);
                self.hot_pixel
                    .deadline
                    .disarm_purpose(HotPixelDeadlinePurpose::CalibratedVerification);
                self.message = cancellation.copy();
            }
            None => self.message = "Calibrate and Record is not running.".into(),
        }
        cx.notify();
    }

    fn copy_hot_pixel_summary(&mut self, cx: &mut Context<'_, Self>) {
        let snapshot = self.supervisor.snapshot();
        match snapshot.hot_pixel.latest_report.as_ref() {
            Some(report) => {
                let text = hot_pixel_summary_text(
                    report,
                    snapshot.hot_pixel.requested_generation(),
                    &self.hot_pixel.selection,
                );
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                self.message =
                    "Copied the hot-pixel detection summary and selected slots to the clipboard."
                        .into();
            }
            None => {
                self.message = "Run Check Hot Pixels before copying a detection summary.".into()
            }
        }
        cx.notify();
    }

    fn copy_mask(&mut self, target: EditTarget, cx: &mut Context<'_, Self>) {
        let text = if self.edit_target == Some(target) {
            self.edit_buffer.clone()
        } else {
            self.controller
                .configuration()
                .and_then(|configuration| mask_words(configuration, target))
                .map(|words| join_mask_words(words))
                .unwrap_or_default()
        };
        if text.is_empty() {
            self.message = "No mask words are available to copy.".into();
        } else {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.message = format!("Copied {} words to the clipboard.", mask_label(target));
        }
        cx.notify();
    }

    fn copy_diagnostics(&mut self, cx: &mut Context<'_, Self>) {
        match diagnostics_text(&self.supervisor.snapshot()) {
            Some(text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                self.message = "Copied descriptor and transport details to the clipboard.".into();
            }
            None => {
                self.message =
                    "Diagnostics are unavailable until a camera descriptor set connects.".into()
            }
        }
        cx.notify();
    }
}

impl Drop for DeviceControlsWindow {
    fn drop(&mut self) {
        if self
            .supervisor
            .snapshot()
            .hot_pixel
            .awaiting_generation()
            .is_some()
        {
            let _ = self.supervisor.stop_hot_pixel_baseline();
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ControlAvailability {
    enabled: bool,
    reason: Option<String>,
}

impl ControlAvailability {
    fn ready() -> Self {
        Self {
            enabled: true,
            reason: None,
        }
    }

    fn blocked(reason: impl Into<String>) -> Self {
        Self {
            enabled: false,
            reason: Some(reason.into()),
        }
    }
}

fn sensor_write_lock_reason(snapshot: &Snapshot) -> Option<String> {
    if writes_allowed(snapshot) {
        return None;
    }
    if snapshot.hot_pixel.is_running() {
        return Some(
            "A hot-pixel baseline is measuring; wait for its report before changing sensor settings."
                .into(),
        );
    }
    if snapshot.pending_camera_reopen {
        return Some("The camera is reconnecting; wait for the new session.".into());
    }
    match snapshot.source {
        Some(crate::capture_protocol::Source::Replay) => {
            return Some("Sensor settings need a live camera, not a replay.".into());
        }
        Some(crate::capture_protocol::Source::Synthetic) => {
            return Some("Sensor settings need a live camera, not a synthetic preview.".into());
        }
        Some(crate::capture_protocol::Source::Camera) => {}
        None => return Some("Start a camera preview to change sensor settings.".into()),
    }
    if snapshot.phase == Phase::Error {
        return Some("The camera session failed; start a new preview.".into());
    }
    if !snapshot.camera_ready || snapshot.phase == Phase::Starting {
        return Some("Waiting for the camera to finish connecting.".into());
    }
    if snapshot.phase != Phase::Running {
        return Some("Start a camera preview to change sensor settings.".into());
    }
    match recording_phase_for_writes(
        snapshot
            .diagnostics
            .as_ref()
            .map(|diagnostics| diagnostics.recording.phase),
    ) {
        Some(wire::RecordingPhase::Starting) => Some("Wait for recording to stop.".into()),
        Some(wire::RecordingPhase::Recording) => {
            Some("Stop recording to change sensor settings.".into())
        }
        Some(wire::RecordingPhase::Flushing) => {
            Some("Wait for the recording to finish saving.".into())
        }
        Some(wire::RecordingPhase::Completed) => {
            Some("Start a new preview to change settings.".into())
        }
        Some(wire::RecordingPhase::Failed) => {
            Some("Start a new preview after the recording error.".into())
        }
        _ => Some("Wait for recording to be confirmed idle.".into()),
    }
}

fn sensor_action_availability(
    snapshot: &Snapshot,
    controller: &DeviceControlsController,
) -> (ControlAvailability, ControlAvailability) {
    let lock_reason = sensor_write_lock_reason(snapshot);
    let pending = controller.pending_for_ui(snapshot).is_some();
    let awaiting_result =
        controller.submitted_request().is_some() && !controller.may_submit_after_result(snapshot);
    let apply = if controller.may_apply_live(snapshot) {
        ControlAvailability::ready()
    } else {
        let reason = if let Some(reason) = lock_reason.as_ref() {
            reason.clone()
        } else if snapshot.pending_camera_reopen {
            "The camera is reconnecting; wait for the new session.".into()
        } else if pending {
            "Waiting for the camera to confirm the last change.".into()
        } else if awaiting_result {
            "A matching driver-call return is required before another submission.".into()
        } else if !controller.dirty() {
            "No draft changes to apply.".into()
        } else if controller.configuration().is_none() || snapshot.configuration_state.is_none() {
            "Camera configuration is unavailable.".into()
        } else if controller.generation()
            != snapshot
                .configuration_state
                .as_ref()
                .map(|state| state.session_generation)
        {
            "Wait for the current camera session.".into()
        } else if controller
            .requested_live_configuration(snapshot)
            .zip(snapshot.configuration_state.as_ref())
            .is_some_and(|(requested, state)| requested == state.requested)
        {
            "Only open-time settings changed; use Reconnect Camera.".into()
        } else {
            "Live apply is unavailable for this draft.".into()
        };
        ControlAvailability::blocked(reason)
    };
    let revert_enabled = writes_allowed(snapshot)
        && controller.dirty()
        && controller.applied().is_some()
        && !pending;
    let revert = if revert_enabled {
        ControlAvailability::ready()
    } else {
        let reason = if let Some(reason) = lock_reason.as_ref() {
            reason.clone()
        } else if pending {
            "Waiting for the camera to confirm the last change.".into()
        } else if snapshot.pending_camera_reopen {
            "The camera is reconnecting; wait for the new session.".into()
        } else if controller.applied().is_none() {
            "No confirmed settings to restore.".into()
        } else if !controller.dirty() {
            "The draft already matches the last confirmed settings.".into()
        } else {
            "Revert is unavailable for this draft.".into()
        };
        ControlAvailability::blocked(reason)
    };
    (apply, revert)
}

fn reconnect_availability(
    snapshot: &Snapshot,
    controller: &DeviceControlsController,
) -> ControlAvailability {
    if controller.may_apply_reopen(snapshot) {
        return ControlAvailability::ready();
    }
    let pending = controller.pending_for_ui(snapshot).is_some();
    let reason = if let Some(reason) = sensor_write_lock_reason(snapshot) {
        reason
    } else if snapshot.pending_camera_reopen {
        "The camera is already reconnecting.".into()
    } else if pending {
        "Waiting for the camera to confirm the last change.".into()
    } else if controller.submitted_request().is_some()
        && !controller.may_submit_after_result(snapshot)
    {
        "A matching driver-call return is required before another request.".into()
    } else if !snapshot
        .device_capabilities
        .as_ref()
        .is_some_and(native_reopen_profile_available)
    {
        "Reconnect requires the native EVK4 driver 0.17.0 descriptor set.".into()
    } else if controller.generation()
        != snapshot
            .configuration_state
            .as_ref()
            .map(|state| state.session_generation)
    {
        "Wait for the current camera session.".into()
    } else if controller
        .requested_live_configuration(snapshot)
        .zip(snapshot.configuration_state.as_ref())
        .is_some_and(|(requested, state)| requested != state.requested)
    {
        "Apply live sensor changes before reconnecting.".into()
    } else if controller
        .requested_reopen_configuration(snapshot)
        .zip(snapshot.configuration_state.as_ref())
        .is_some_and(|(requested, state)| requested == state.requested)
    {
        "Open-time settings already match the camera request.".into()
    } else {
        "Reconnect is unavailable for this configuration.".into()
    };
    ControlAvailability::blocked(reason)
}

fn controls_scope_copy() -> &'static str {
    "Sensor, display and hot-pixel controls."
}

fn sensor_footer_state(snapshot: &Snapshot, controller: &DeviceControlsController) -> &'static str {
    if controller.pending_for_ui(snapshot).is_some() {
        "Waiting for camera confirmation."
    } else if controller.submitted_request().is_some() {
        "Submitted; unverified."
    } else if controller.failed_request().is_some() {
        "Request failed; draft retained."
    } else if controller.dirty() {
        "Draft changes; not applied."
    } else if snapshot.configuration_state.is_some() {
        "Acknowledged; readback unverified."
    } else {
        "No camera configuration."
    }
}

fn mask_length(target: EditTarget) -> usize {
    match target {
        EditTarget::XMask => 20,
        EditTarget::YMask => 12,
        EditTarget::PixelMask => 21,
        _ => 0,
    }
}

fn mask_label(target: EditTarget) -> &'static str {
    match target {
        EditTarget::XMask => "X mask",
        EditTarget::YMask => "Y mask",
        EditTarget::PixelMask => "Pixel mask",
        _ => "Mask",
    }
}

fn mask_words(configuration: &DeviceSensorConfiguration, target: EditTarget) -> Option<&Vec<u64>> {
    match target {
        EditTarget::XMask => Some(&configuration.x_mask),
        EditTarget::YMask => Some(&configuration.y_mask),
        EditTarget::PixelMask => Some(&configuration.pixel_mask),
        _ => None,
    }
}

fn join_mask_words(words: &[u64]) -> String {
    words
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

fn diagnostics_text(snapshot: &Snapshot) -> Option<String> {
    let capabilities = snapshot.device_capabilities.as_ref()?;
    let mut lines = vec![
        format!(
            "driver={} version={} model={:?}",
            capabilities.driver_name, capabilities.driver_version, capabilities.model
        ),
        format!(
            "sensor={}x{} schema={} readback={:?}",
            capabilities.width,
            capabilities.height,
            capabilities.configuration_schema_version,
            capabilities.readback_mode
        ),
    ];
    if let Some(diagnostics) = snapshot.diagnostics.as_ref() {
        lines.push(format!("recording_phase={:?}", diagnostics.recording.phase));
    }
    for id in [
        wire::AttributeId::DeviceSerial,
        wire::AttributeId::DeviceName,
        wire::AttributeId::Connection,
        wire::AttributeId::TemperatureCelsius,
        wire::AttributeId::Illuminance,
    ] {
        if let Some(attribute) = capabilities
            .attributes
            .iter()
            .find(|attribute| attribute.id == id)
        {
            lines.push(format!(
                "attribute path={} readable={} live_value=unavailable",
                attribute.field_path, attribute.readable
            ));
        }
    }
    let active_transport = snapshot
        .configuration_state
        .as_ref()
        .map(|state| &state.transport);
    for id in TRANSPORT_FIELDS {
        if let Some(attribute) = capabilities
            .attributes
            .iter()
            .find(|attribute| attribute.id == id)
        {
            let active = active_transport
                .and_then(|values| transport_value(values, id))
                .unwrap_or_else(|| "Unavailable".into());
            lines.push(format!(
                "transport id={} path={} host_shadow={} unit={:?} change_mode={:?} default={}",
                attribute.id.0,
                attribute.field_path,
                active,
                attribute.unit,
                attribute.change_mode,
                format_descriptor_default(attribute)
            ));
        }
    }
    Some(lines.join("\n"))
}

fn caption_with_color(text: impl Into<SharedString>, color: u32) -> gpui::Div {
    let text = text.into();
    div()
        .min_w_0()
        .max_w(gpui::rems(41.))
        .text_size(gpui::rems(ui_design::CAPTION_TEXT_REM))
        .line_height(gpui::rems(ui_design::CAPTION_LINE_HEIGHT_REM))
        .text_color(rgb(color))
        .child(text)
}

fn caption_text(text: impl Into<SharedString>, palette: crate::ui_design::Palette) -> gpui::Div {
    caption_with_color(text, palette.secondary)
}

fn section_label(text: &'static str, palette: crate::ui_design::Palette) -> gpui::Div {
    div()
        .min_w_0()
        .pt_1()
        .text_size(gpui::rems(ui_design::CAPTION_TEXT_REM))
        .line_height(gpui::rems(ui_design::CAPTION_LINE_HEIGHT_REM))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(palette.text))
        .child(text)
}

fn responsive_row(
    label: &'static str,
    selector: &'static str,
    value: impl IntoElement,
    palette: crate::ui_design::Palette,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(ElementId::Name(format!("{selector}-row").into()))
        .debug_selector(move || format!("{selector}-row"))
        .w_full()
        .min_w_0()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x_3()
        .gap_y_1()
        .py_1()
        .child(
            div()
                .min_w_0()
                .flex_basis(gpui::rems(10.))
                .flex_shrink(1.)
                .child(label),
        )
        .child(
            div()
                .min_w_0()
                .flex_grow(1.)
                .flex_shrink(1.)
                .flex_basis(gpui::rems(12.))
                .text_color(rgb(palette.text))
                .child(value),
        )
}

fn readable_value_box(
    id: String,
    text: String,
    palette: crate::ui_design::Palette,
    accented: bool,
) -> gpui::Stateful<gpui::Div> {
    let debug_id = id.clone();
    let aria_value = text.clone();
    div()
        .id(ElementId::Name(id.into()))
        .debug_selector(move || format!("{debug_id}-value"))
        .role(gpui::Role::Label)
        .aria_label(aria_value.clone())
        .aria_value(aria_value)
        .w_full()
        .min_w_0()
        .px_2()
        .py_1()
        .border_1()
        .border_color(rgb(if accented {
            palette.accent
        } else {
            palette.border
        }))
        .rounded_md()
        .bg(rgb(palette.inset))
        .overflow_x_scroll()
        .child(
            div()
                .whitespace_nowrap()
                .font_family(ui_design::METRIC_FONT_FAMILY)
                .text_size(gpui::rems(ui_design::CAPTION_TEXT_REM))
                .line_height(gpui::rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                .child(text),
        )
}

fn disclosure(
    id: &'static str,
    label: String,
    expanded: bool,
    palette: crate::ui_design::Palette,
    toggle: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    bind_control_activation(
        div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .tab_index(0)
            .tab_stop(true)
            .role(gpui::Role::Button)
            .aria_label(label.clone())
            .aria_expanded(expanded)
            .aria_keyshortcuts("Enter Space")
            .focus_visible(|style| style.border_color(rgb(palette.accent)))
            .min_h(px(ui_design::CONTROL_MIN_HEIGHT))
            .w_full()
            .min_w_0()
            .px(px(12.))
            .py(px(6.))
            .border_1()
            .border_color(rgb(palette.control_border))
            .rounded_md()
            .bg(rgb(palette.inset))
            .text_color(rgb(palette.text))
            .cursor_pointer()
            .child(format!("{} {label}", if expanded { "▾" } else { "▸" })),
        true,
        toggle,
    )
}

impl DeviceControlsWindow {
    fn hot_pixel_card(
        &mut self,
        snapshot: &Snapshot,
        palette: crate::ui_design::Palette,
        cx: &mut Context<'_, Self>,
    ) -> gpui::Div {
        self.hot_pixel.sync(snapshot, &self.supervisor);
        let report = snapshot.hot_pixel.latest_report.as_ref();
        let profile = hot_pixel_profile_for_snapshot(snapshot).ok();
        let assessment =
            hot_pixel_report_assessment(report, snapshot.hot_pixel.requested_generation());
        let awaiting = snapshot.hot_pixel.is_running();
        let calibrated = self.supervisor.calibrated_recording();
        let calibrated_active = calibrated.is_active();
        let start_reason = if calibrated_active {
            Some(
                "Calibrate and Record is active. Use Cancel Calibration Flow to stop it."
                    .to_string(),
            )
        } else {
            hot_pixel_start_reason(snapshot)
        };
        let calibrate_reason = if calibrated_active {
            Some("Calibrate and Record is already running.".to_string())
        } else if awaiting {
            Some(
                "Stop the active hot-pixel baseline before starting Calibrate and Record."
                    .to_string(),
            )
        } else {
            start_reason.clone()
        };
        let calibrated_copy = calibrated_recording_copy(&calibrated);
        let calibrated_color = calibrated_recording_color(&calibrated, palette);
        let selectable = assessment.is_selectable();
        let selected_count = self.hot_pixel.selection.len();
        let apply_reason = if calibrated_active {
            Some(
                "Calibrate and Record owns the camera configuration request; Apply Selected Mask stays unavailable."
                    .to_string(),
            )
        } else {
            hot_pixel_apply_reason(
                snapshot,
                &self.controller,
                self.hot_pixel.review,
                &self.hot_pixel.selection,
                &assessment,
            )
        };
        let assessment_copy = hot_pixel_assessment_copy(&assessment, profile);
        let assessment_color = hot_pixel_assessment_color(&assessment, palette);
        let calibration = &snapshot.hot_pixel_calibration;
        let calibration_copy = hot_pixel_calibration_status_copy(calibration.status());
        let calibration_color = hot_pixel_calibration_status_color(calibration.status(), palette);
        let title = profile.map_or_else(
            || "Hot-pixel check · mask profile unavailable".to_owned(),
            |profile| {
                format!(
                    "Hot-pixel check · {} × {} · {}-slot {}-word mask",
                    profile.mask.sensor_width,
                    profile.mask.sensor_height,
                    profile.mask.maximum_entries,
                    profile.mask.word_count
                )
            },
        );
        let mut card = card(title, palette)
            .debug_selector(|| "dc-hot-pixel-card".into())
            .child(caption_text(
                "Counts events per pixel over a bounded idle window and ranks candidates. It never changes the sensor or auto-fills the mask; preview, recording and Rerun stay independent.",
                palette,
            ));
        if let Some(profile) = profile {
            card = card.child(responsive_row(
                "Mask profile",
                "dc-hot-pixel-profile",
                hot_pixel_profile_summary(profile),
                palette,
            ));
        }
        let mut actions = crate::ui_design::action_row();
        let pause_note = calibrated_active.then_some(
            "Manual baseline actions pause while Calibrate and Record owns the camera session.",
        );
        if !calibrated_active {
            if awaiting {
                actions = actions.child(
                    action_button(
                        "dc-hot-pixel-stop",
                        "Stop Check",
                        palette,
                        cx.listener(|this, _, _, cx| this.stop_hot_pixel_baseline(cx)),
                        true,
                    )
                    .debug_selector(|| "dc-hot-pixel-stop".into()),
                );
            } else {
                actions = actions.child(
                    primary_action_button_with_reason(
                        "dc-hot-pixel-start",
                        "Check Hot Pixels",
                        "Check Hot Pixels over a bounded idle baseline",
                        palette,
                        cx.listener(|this, _, _, cx| this.start_hot_pixel_baseline(cx)),
                        start_reason.is_none(),
                        start_reason.clone(),
                    )
                    .debug_selector(|| "dc-hot-pixel-start".into()),
                );
            }
        }
        actions = actions
            .child(
                action_button(
                    "dc-hot-pixel-clear",
                    "Clear Selection",
                    palette,
                    cx.listener(|this, _, _, cx| {
                        this.hot_pixel.clear_selection();
                        this.message = this.hot_pixel.message.clone();
                        cx.notify();
                    }),
                    !self.hot_pixel.selection.is_empty(),
                )
                .debug_selector(|| "dc-hot-pixel-clear".into()),
            )
            .child(
                action_button(
                    "dc-hot-pixel-copy",
                    "Copy Detection Summary",
                    palette,
                    cx.listener(|this, _, _, cx| this.copy_hot_pixel_summary(cx)),
                    report.is_some(),
                )
                .debug_selector(|| "dc-hot-pixel-copy".into()),
            );
        card = card
            .when_some(pause_note, |card, note| {
                card.child(caption_text(note, palette))
            })
            .child(actions);
        if let Some(reason) = start_reason.as_ref()
            && !awaiting
        {
            card = card.child(caption_with_color(
                format!("Check Hot Pixels unavailable: {reason}"),
                palette.warning,
            ));
        }
        if let Some(error) = snapshot.hot_pixel.failure_message()
            && snapshot
                .hot_pixel
                .latest_report
                .as_ref()
                .is_none_or(|report| report.generation != snapshot.hot_pixel.requested_generation())
        {
            card = card.child(caption_with_color(
                format!("Baseline command error: {error}"),
                palette.danger,
            ));
        }
        card = card.child(
            div()
                .id("dc-hot-pixel-status")
                .debug_selector(|| "dc-hot-pixel-status".into())
                .role(gpui::Role::Status)
                .aria_label(assessment_copy.clone())
                .child(caption_with_color(assessment_copy, assessment_color)),
        );
        if !self.hot_pixel.message.is_empty() {
            card = card.child(
                div()
                    .id("dc-hot-pixel-workflow-message")
                    .debug_selector(|| "dc-hot-pixel-workflow-message".into())
                    .role(gpui::Role::Status)
                    .aria_label(self.hot_pixel.message.clone())
                    .child(caption_text(self.hot_pixel.message.clone(), palette)),
            );
        }

        card = card
            .child(section_label("Session calibration", palette))
            .child(
                div()
                    .id("dc-hot-pixel-calibration-status")
                    .debug_selector(|| "dc-hot-pixel-calibration-status".into())
                    .role(gpui::Role::Status)
                    .aria_label(calibration_copy.clone())
                    .child(caption_with_color(calibration_copy, calibration_color)),
            );
        if let Some(record) = calibration.record() {
            let slot_list = record
                .selected_slots
                .iter()
                .take(8)
                .map(|slot| format!("slot {} ({}, {})", slot.slot, slot.x, slot.y))
                .collect::<Vec<_>>()
                .join(", ");
            let slot_suffix = if record.selected_slots.len() > 8 {
                format!(" … +{} more", record.selected_slots.len() - 8)
            } else {
                String::new()
            };
            let session_copy = match record.reopened_session_generation {
                Some(reopened) => format!(
                    "applied in session {}, reopened as session {reopened}",
                    record.applied_session_generation
                ),
                None => format!("applied in session {}", record.applied_session_generation),
            };
            let verification_copy = match calibration.current_post_mask_report() {
                Some(report) => format!("generation {} · current", report.generation),
                None => "Unavailable: no post-mask report".to_owned(),
            };
            card = card
                .child(responsive_row(
                    "Calibration request",
                    "dc-hot-pixel-calibration-request",
                    format!(
                        "request #{} · {} selected slot(s)",
                        record.configuration_request_id,
                        record.selected_slots.len()
                    ),
                    palette,
                ))
                .child(responsive_row(
                    "Camera session",
                    "dc-hot-pixel-calibration-session",
                    session_copy,
                    palette,
                ))
                .child(responsive_row(
                    "Applied mask words",
                    "dc-hot-pixel-calibration-mask",
                    format!("{} exact word(s) retained", record.applied_mask_words.len()),
                    palette,
                ))
                .child(responsive_row(
                    "Post-mask verification",
                    "dc-hot-pixel-calibration-verification",
                    verification_copy,
                    palette,
                ));
            if !slot_list.is_empty() {
                card = card.child(responsive_row(
                    "Selected slots",
                    "dc-hot-pixel-calibration-slots",
                    format!("{slot_list}{slot_suffix}"),
                    palette,
                ));
            }
        }

        if let Some(report) = report {
            if report.status == wire::HotPixelBaselineStatus::Completed {
                let window_label = if matches!(assessment, HotPixelReportAssessment::Stale { .. }) {
                    "Previous completed window (stale)"
                } else {
                    "Bounded window"
                };
                card = card
                    .child(section_label(window_label, palette))
                    .child(responsive_row(
                        "Window",
                        "dc-hot-pixel-window",
                        format!(
                            "{:.3} s · {} µs (sensor clock)",
                            report.window_duration_us as f64 / 1.0e6,
                            format_hot_pixel_count(report.window_duration_us)
                        ),
                        palette,
                    ))
                    .child(responsive_row(
                        "Sampled events",
                        "dc-hot-pixel-sampled",
                        format_hot_pixel_count(report.sampled_event_count),
                        palette,
                    ))
                    .child(responsive_row(
                        "Median pixel rate",
                        "dc-hot-pixel-median",
                        format_hot_pixel_rate(report.median_rate_hz),
                        palette,
                    ))
                    .child(responsive_row(
                        "Threshold rate",
                        "dc-hot-pixel-threshold",
                        format!(
                            "{} ({} × median)",
                            format_hot_pixel_rate(report.threshold_rate_hz),
                            report.profile.active().map_or_else(
                                || "profile-unavailable".to_owned(),
                                |profile| profile.detection.median_multiplier.to_string()
                            )
                        ),
                        palette,
                    ))
                    .child(responsive_row(
                        "Candidates captured",
                        "dc-hot-pixel-candidate-count",
                        format!(
                            "{} of {} qualifying",
                            format_hot_pixel_count(u64::from(report.candidate_count)),
                            format_hot_pixel_count(
                                u64::from(report.candidate_count)
                                    + u64::from(report.overflow_count)
                            )
                        ),
                        palette,
                    ))
                    .child(responsive_row(
                        "Beyond candidate slots",
                        "dc-hot-pixel-overflow",
                        format!(
                            "{} beyond {}",
                            format_hot_pixel_count(u64::from(report.overflow_count)),
                            report.profile.active().map_or_else(
                                || "the detection profile".to_owned(),
                                |profile| profile.detection.candidate_limit.to_string()
                            )
                        ),
                        palette,
                    ));
                if let Some(dominant) = report.candidates.first() {
                    let share = hot_pixel_dominant_share(report).unwrap_or(0.0) * 100.0;
                    let multiple = if report.median_rate_hz > 0.0 {
                        dominant.rate_hz / report.median_rate_hz
                    } else {
                        0.0
                    };
                    card = card
                        .child(responsive_row(
                            "Dominant pixel",
                            "dc-hot-pixel-dominant",
                            format!(
                                "({}, {}) · {} events · {} · {:.1} × median",
                                dominant.x,
                                dominant.y,
                                format_hot_pixel_count(dominant.event_count),
                                format_hot_pixel_rate(dominant.rate_hz),
                                multiple
                            ),
                            palette,
                        ))
                        .child(responsive_row(
                            "Dominant pixel share",
                            "dc-hot-pixel-dominant-share",
                            format!("{share:.3}% of sampled events"),
                            palette,
                        ));
                }
                if report.overflow_count > 0 {
                    let candidate_limit = report.profile.active().map_or_else(
                        || "the detection profile".to_owned(),
                        |profile| profile.detection.candidate_limit.to_string(),
                    );
                    card = card.child(caption_with_color(
                        format!(
                            "{} qualifying pixels were beyond the {} captured candidate slots. A mask cannot cover them; the report is not a complete defect list.",
                            format_hot_pixel_count(u64::from(report.overflow_count)),
                            candidate_limit
                        ),
                        palette.warning,
                    ));
                }
            }

            if !report.candidates.is_empty() {
                card = card
                    .child(section_label("Ranked candidates", palette))
                    .child(caption_text(
                        "Select individual pixels only after review. Ordering is by descending event count; unused mask slots stay zero.",
                        palette,
                    ));
                let mut candidates = div()
                    .id("dc-hot-pixel-candidates")
                    .w_full()
                    .min_w_0()
                    .max_h(px(320.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_1();
                for (index, candidate) in report.candidates.iter().enumerate() {
                    let selected = self
                        .hot_pixel
                        .selection
                        .contains(&(candidate.x, candidate.y));
                    let multiple = if report.median_rate_hz > 0.0 {
                        candidate.rate_hz / report.median_rate_hz
                    } else {
                        0.0
                    };
                    let share = if report.sampled_event_count == 0 {
                        0.0
                    } else {
                        candidate.event_count as f64 / report.sampled_event_count as f64 * 100.0
                    };
                    let label = format!(
                        "#{} · ({}, {}) · {} events · {} · {:.1} × median · {:.3}% share",
                        index + 1,
                        candidate.x,
                        candidate.y,
                        format_hot_pixel_count(candidate.event_count),
                        format_hot_pixel_rate(candidate.rate_hz),
                        multiple,
                        share
                    );
                    let x = candidate.x;
                    let y = candidate.y;
                    candidates = candidates.child(
                        boolean_control(
                            format!("dc-hot-pixel-candidate-{index}"),
                            label,
                            selected,
                            palette,
                            cx.listener(move |this, _, _, cx| {
                                this.hot_pixel.toggle_candidate(x, y);
                                cx.notify();
                            }),
                            selectable,
                        )
                        .debug_selector(move || format!("dc-hot-pixel-candidate-{index}")),
                    );
                }
                card = card.child(candidates);
            }
        }

        card = card
            .child(section_label("Operator apply", palette))
            .child(boolean_control(
                "dc-hot-pixel-review",
                format!(
                    "I verified the active slot convention with a known pixel and reviewed the {selected_count} selected slot(s)."
                ),
                self.hot_pixel.review.is_confirmed(),
                palette,
                cx.listener(|this, _, _, cx| {
                    this.hot_pixel.review.toggle();
                    cx.notify();
                }),
                selectable && selected_count > 0,
            ))
            .child(
                primary_action_button_with_reason(
                    "dc-hot-pixel-apply",
                    "Apply Selected Mask",
                    "Apply the reviewed selected hot-pixel slots",
                    palette,
                    cx.listener(|this, _, _, cx| this.apply_hot_pixel_mask(cx)),
                    apply_reason.is_none(),
                    apply_reason.clone(),
                )
                .debug_selector(|| "dc-hot-pixel-apply".into()),
            )
            .when_some(apply_reason, |card, reason| {
                card.child(caption_with_color(
                    format!("Apply Selected Mask unavailable: {reason}"),
                    palette.warning,
                ))
            })
            .child(caption_text(
                format!(
                    "Submits the complete {}-word mask while recording is idle. {} A driver-call return is not hardware verification.",
                    profile.map_or_else(
                        || "profile-defined".to_owned(),
                        |profile| profile.mask.word_count.to_string()
                    ),
                    match profile.map(|profile| profile.mask.encoding) {
                        Some(PixelMaskEncoding::RowMajorCode { .. }) => {
                            "The native updater decodes row-major slot codes with a row flip;"
                        }
                        Some(PixelMaskEncoding::PackedCoordinateList) => {
                            "The active profile uses packed coordinate codes; verify their orientation with a known pixel;"
                        }
                        Some(PixelMaskEncoding::Bitmap) => {
                            "The active profile uses a bitmap mask; verify its orientation with a known pixel;"
                        }
                        Some(PixelMaskEncoding::Unsupported) | None => {
                            "No supported slot encoding is available;"
                        }
                    }
                ),
                palette,
            ));
        card = card
            .child(section_label("Calibrate before recording", palette))
            .child(caption_text(
                "Runs a bounded baseline, applies the reviewed or full ranked mask, reopens the camera, verifies the fresh session, then starts recording. Destination and context survive the reopen. Any failure stops before recording.",
                palette,
            ))
            .child(
                primary_action_button_with_reason(
                    "dc-hot-pixel-calibrate-record",
                    "Calibrate and Record",
                    "Calibrate the active mask, reopen, verify and start recording",
                    palette,
                    cx.listener(|this, _, _, cx| this.start_calibrated_recording(cx)),
                    calibrate_reason.is_none(),
                    calibrate_reason.clone(),
                )
                .debug_selector(|| "dc-hot-pixel-calibrate-record".into()),
            )
            .when(calibrated_active, |card| {
                card.child(
                    action_button(
                        "dc-hot-pixel-calibrate-cancel",
                        "Cancel Calibration Flow",
                        palette,
                        cx.listener(|this, _, _, cx| this.cancel_calibrated_recording(cx)),
                        true,
                    )
                    .debug_selector(|| "dc-hot-pixel-calibrate-cancel".into()),
                )
            })
            .when_some(calibrate_reason, |card, reason| {
                card.child(caption_with_color(
                    format!("Calibrate and Record unavailable: {reason}"),
                    palette.warning,
                ))
            })
            .child(
                div()
                    .id("dc-hot-pixel-calibrate-status")
                    .debug_selector(|| "dc-hot-pixel-calibrate-status".into())
                    .role(gpui::Role::Status)
                    .aria_label(calibrated_copy.clone())
                    .child(caption_with_color(calibrated_copy, calibrated_color)),
            );
        card
    }
}

impl Render for DeviceControlsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let snapshot = self.supervisor.snapshot();
        self.controller.sync(&snapshot);
        self.display_controller.sync(&snapshot);
        let palette = crate::ui_design::Palette::for_appearance(window.appearance());
        let viewport = window.viewport_size();
        let wide = crate::ui_design::is_wide(viewport.width.into());
        let capabilities = snapshot.device_capabilities.as_ref();
        let configuration = self.controller.configuration().cloned();
        let writable = writes_allowed(&snapshot);
        let lock_reason = sensor_write_lock_reason(&snapshot);
        let pending = self.controller.pending_for_ui(&snapshot);
        let can_edit_open_time = writable
            && pending.is_none()
            && !snapshot.pending_camera_reopen
            && self.controller.may_submit_after_result(&snapshot)
            && capabilities.is_some_and(native_reopen_profile_available);
        let preset_availability = self.preset_input();
        let (apply_availability, revert_availability) =
            sensor_action_availability(&snapshot, &self.controller);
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
            let editing = self.edit_target == Some(target);
            let status = if raw_threshold_edit {
                "Expert raw code 0–255; not a sensor-safe range.".to_string()
            } else {
                bias_control_status(id, descriptor(id), bounds, writable)
            };
            let row = div()
                .id(ElementId::Name(format!("dc-bias-{}", id.0).into()))
                .debug_selector(move || format!("dc-bias-row-{}", id.0))
                .tab_index(0)
                .tab_stop(can_edit)
                .role(if editing {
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
                .when(can_edit && !editing, |row| {
                    row.aria_keyshortcuts("Enter Space")
                })
                .focus_visible(|style| style.border_color(rgb(palette.accent)))
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_x_3()
                .gap_y_1()
                .py_1()
                .child(
                    div()
                        .debug_selector(move || format!("dc-bias-label-{}", id.0))
                        .min_w_0()
                        .flex_basis(gpui::rems(10.5))
                        .flex_shrink(1.)
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(label)
                        .child(caption_text(bias_semantics(id), palette)),
                )
                .child(
                    div()
                        .debug_selector(move || format!("dc-bias-value-{}", id.0))
                        .min_w(px(120.))
                        .flex_grow(1.)
                        .flex_shrink(1.)
                        .flex_basis(gpui::rems(10.))
                        .px_2()
                        .py_1()
                        .border_1()
                        .border_color(rgb(if editing {
                            palette.accent
                        } else {
                            palette.border
                        }))
                        .rounded_md()
                        .bg(rgb(palette.inset))
                        .child(shown),
                )
                .child(
                    div()
                        .min_w_0()
                        .flex_grow(1.)
                        .flex_shrink(1.)
                        .flex_basis(gpui::rems(14.))
                        .text_size(gpui::rems(ui_design::CAPTION_TEXT_REM))
                        .line_height(gpui::rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                        .text_color(rgb(palette.secondary))
                        .child(status),
                );
            let row = bind_control_activation(
                row,
                can_edit && !editing,
                cx.listener(move |this, _, window, cx| {
                    if can_edit && this.edit_target != Some(target) {
                        this.begin_edit(target, window, cx);
                    }
                }),
            );
            let shell = div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(row);
            let shell = if editing {
                shell.child(action_button(
                    format!("dc-paste-bias-{}", id.0),
                    "Paste Value",
                    palette,
                    cx.listener(|this, _, _, cx| this.paste_edit(cx)),
                    true,
                ))
            } else {
                shell
            };
            if matches!(
                id,
                wire::AttributeId::BiasDiffOn | wire::AttributeId::BiasDiffOff
            ) {
                threshold_bias_rows.push(shell);
            } else {
                advanced_bias_rows.push(shell);
            }
        }

        let mask_row = |id: &'static str,
                        label: &'static str,
                        target: EditTarget,
                        words: Option<&Vec<u64>>,
                        this: &DeviceControlsWindow,
                        cx: &mut Context<'_, Self>,
                        palette: crate::ui_design::Palette,
                        writable: bool,
                        attribute: Option<&AttributeCapabilityDescriptor>| {
            let editing = this.edit_target == Some(target);
            let text = if editing {
                this.edit_buffer.clone()
            } else {
                words
                    .map(|values| join_mask_words(values))
                    .unwrap_or_else(|| "Unavailable".into())
            };
            let can_edit =
                writable && attribute.is_some_and(descriptor_live_writable) && words.is_some();
            let control_status = if words.is_some() {
                descriptor_control_status(attribute, writable)
            } else {
                "Camera configuration is unavailable".into()
            };
            let editor = div()
                .id(id)
                .tab_index(0)
                .tab_stop(can_edit)
                .role(if editing {
                    gpui::Role::TextInput
                } else {
                    gpui::Role::Button
                })
                .aria_label(format!("Edit {label}"))
                .aria_value(text.clone())
                .when(can_edit && !editing, |row| {
                    row.aria_keyshortcuts("Enter Space")
                })
                .focus_visible(|style| style.border_color(rgb(palette.accent)))
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_wrap()
                        .items_baseline()
                        .gap_x_3()
                        .gap_y_1()
                        .child(
                            div()
                                .min_w_0()
                                .flex_basis(gpui::rems(11.))
                                .flex_shrink(1.)
                                .font_weight(FontWeight::MEDIUM)
                                .child(format!("{label} · {} words", mask_length(target))),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex_grow(1.)
                                .flex_shrink(1.)
                                .flex_basis(gpui::rems(16.))
                                .child(caption_text(control_status, palette)),
                        ),
                )
                .child(readable_value_box(
                    format!("{id}-raw"),
                    text.clone(),
                    palette,
                    editing,
                ));
            let editor = bind_control_activation(
                editor,
                can_edit && !editing,
                cx.listener(move |this, _, window, cx| {
                    if can_edit && this.edit_target != Some(target) {
                        this.begin_edit(target, window, cx);
                    }
                }),
            );
            let actions = div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    action_button(
                        format!("{id}-copy"),
                        "Copy Words",
                        palette,
                        cx.listener(move |this, _, _, cx| this.copy_mask(target, cx)),
                        words.is_some() || editing,
                    )
                    .debug_selector(move || format!("{id}-copy")),
                )
                .when(editing, |row| {
                    row.child(
                        action_button(
                            format!("{id}-paste"),
                            "Paste Words",
                            palette,
                            cx.listener(|this, _, _, cx| this.paste_edit(cx)),
                            true,
                        )
                        .debug_selector(move || format!("{id}-paste")),
                    )
                });
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .py_1()
                .child(editor)
                .child(actions)
                .when(editing, |row| {
                    row.child(caption_text(
                        "Type comma-separated u64 words; Enter validates, Esc cancels.",
                        palette,
                    ))
                })
        };

        let raw_thresholds_available = capabilities.is_some_and(|capabilities| {
            raw_threshold_descriptor(capabilities, wire::AttributeId::BiasDiffOn).is_some()
                || raw_threshold_descriptor(capabilities, wire::AttributeId::BiasDiffOff).is_some()
        });
        let mut switches = div().w_full().min_w_0().flex().flex_col().gap_2();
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
                let status = descriptor_control_status(descriptor(id), writable);
                switches = switches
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
                    .child(caption_text(status, palette));
            }
        } else {
            switches = switches.child(caption_text(
                "Camera values load when a supported camera preview connects.",
                palette,
            ));
        }

        let mut bias_group = card("Live sensor settings", palette)
            .debug_selector(|| "dc-group-live".into())
            .child(caption_text(
                "Raw register codes; diff_on and diff_off are the normal edit path.",
                palette,
            ))
            .child(section_label("Thresholds", palette));
        if raw_thresholds_available {
            let raw_threshold_label = if self.show_expert_raw_thresholds {
                "Disable Expert Raw Entry"
            } else {
                "Enable Expert Raw Entry"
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
                bias_group = bias_group.child(caption_text(
                    "Raw code 0–255; not a sensor-safe range.",
                    palette,
                ));
            }
        } else {
            bias_group = bias_group.child(caption_text(
                "Expert raw entry is unavailable for this descriptor set.",
                palette,
            ));
        }
        for row in threshold_bias_rows {
            bias_group = bias_group.child(row);
        }
        let advanced_label = if self.show_advanced_biases {
            "Hide Advanced Biases"
        } else {
            "Show Advanced Biases"
        };
        bias_group = bias_group.child(disclosure(
            "dc-advanced-biases-disclosure",
            advanced_label.into(),
            self.show_advanced_biases,
            palette,
            cx.listener(|this, _, _, cx| {
                this.show_advanced_biases = !this.show_advanced_biases;
                cx.notify();
            }),
        ));
        if self.show_advanced_biases {
            bias_group = bias_group.child(caption_text(
                "Advanced registers stay read-only; no verified meaning or safe range.",
                palette,
            ));
            for row in advanced_bias_rows {
                bias_group = bias_group.child(row);
            }
        }
        let rationale_label = if self.show_sensor_rationale {
            "Hide Register Notes"
        } else {
            "About Raw Registers"
        };
        bias_group = bias_group
            .child(disclosure(
                "dc-rationale-disclosure",
                rationale_label.into(),
                self.show_sensor_rationale,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.show_sensor_rationale = !this.show_sensor_rationale;
                    cx.notify();
                }),
            ))
            .child(section_label("Live switches", palette))
            .child(switches);
        if self.show_sensor_rationale {
            bias_group = bias_group.child(caption_text(
                "The pinned native driver stores thresholds as unsigned raw register codes, not calibrated contrast. Driver-documented bounds are the normal edit path; expert raw entry is opt-in and numeric only. A driver-call return is submitted, not verified applied or read back.",
                palette,
            ));
        }

        let masks_group = card("Sensor masks", palette)
            .debug_selector(|| "dc-group-masks".into())
            .child(caption_text(
                "Bit-word vectors, not a rectangle ROI; scroll, copy, or edit comma-separated u64 words.",
                palette,
            ))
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

        let hot_pixels = self.hot_pixel_card(&snapshot, palette, cx);

        let reopen_availability =
            if !capabilities.is_some_and(native_reopen_profile_available) {
                Some(
                    "Open-time editors require the native EVK4 driver 0.17.0 descriptor set."
                        .to_string(),
                )
            } else if pending.is_some() || snapshot.pending_camera_reopen {
                Some("Wait for the pending camera configuration or reconnect.".to_string())
            } else if !writable {
                Some(lock_reason.clone().unwrap_or_else(|| {
                    "Open-time edits need a live camera and idle recording.".into()
                }))
            } else {
                None
            };
        let mut open_time = card("Open-time settings and reconnect", palette)
            .debug_selector(|| "dc-group-open-time".into())
            .child(caption_text(
                "Reconnect applies these settings to the same camera; recording must be stopped.",
                palette,
            ));
        if let Some(message) = reopen_availability.as_ref() {
            open_time = open_time.child(caption_with_color(
                format!("Open-time edits unavailable: {message}"),
                palette.warning,
            ));
        }
        if let Some(value) = configuration.as_ref() {
            let trigger_supported = capabilities.is_some_and(|caps| {
                native_reopen_descriptor(caps, wire::AttributeId::EnableExternalTrigger).is_some()
            });
            let trigger_enabled = can_edit_open_time && trigger_supported;
            let trigger_target = !value.enable_external_trigger;
            let trigger_status = if trigger_enabled {
                "Open-time only; applies after Reconnect Camera.".to_string()
            } else if !trigger_supported {
                "External trigger input is unavailable for this descriptor set.".to_string()
            } else {
                reopen_availability
                    .clone()
                    .unwrap_or_else(|| "External trigger input is unavailable.".into())
            };
            open_time = open_time
                .child(section_label("External trigger input", palette))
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
                ))
                .child(caption_text(trigger_status, palette));
            let clock_supported = capabilities.is_some_and(|caps| {
                native_reopen_descriptor(caps, wire::AttributeId::Clock).is_some()
            });
            let clock_enabled = can_edit_open_time && clock_supported;
            let mut clock_choices = div()
                .id("dc-open-clock-choices")
                .role(gpui::Role::Group)
                .aria_label("Camera clock source")
                .w_full()
                .min_w_0()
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
                clock_choices = clock_choices.child(
                    action_button(
                        id,
                        format!("{} {label}", if selected { "✓" } else { "○" }),
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            this.change(cx, |configuration| configuration.clock = clock);
                        }),
                        clock_enabled,
                    )
                    .debug_selector(move || id.to_owned()),
                );
            }
            let clock_status = if clock_enabled {
                "Requested clock source; applies after Reconnect Camera.".to_string()
            } else if !clock_supported {
                "Clock source is unavailable for this descriptor set.".to_string()
            } else {
                reopen_availability
                    .clone()
                    .unwrap_or_else(|| "Clock source is unavailable.".into())
            };
            open_time = open_time
                .child(section_label("Clock source", palette))
                .child(clock_choices)
                .child(caption_text(clock_status, palette))
                .child(caption_text(
                    "The 1 MHz sync output is not a programmable Trigger Out.",
                    palette,
                ));
            let rate_supported = capabilities.is_some_and(|caps| {
                native_reopen_descriptor(caps, wire::AttributeId::RateLimiter).is_some()
            });
            let erc_enabled = can_edit_open_time && rate_supported;
            let editing_period = self.edit_target == Some(EditTarget::RatePeriod);
            let editing_maximum = self.edit_target == Some(EditTarget::RateMaximum);
            let period_text = if editing_period {
                self.edit_buffer.clone()
            } else {
                value.rate_limiter.as_ref().map_or_else(
                    || "Not set".to_owned(),
                    |rate| format!("{} µs", rate.reference_period_us),
                )
            };
            let maximum_text = if editing_maximum {
                self.edit_buffer.clone()
            } else {
                value.rate_limiter.as_ref().map_or_else(
                    || "Not set".to_owned(),
                    |rate| rate.maximum_events_per_period.to_string(),
                )
            };
            open_time =
                open_time
                    .child(section_label("Event rate control", palette))
                    .child(responsive_row(
                        "Reference period",
                        "dc-erc-period",
                        readable_value_box(
                            "dc-erc-period".into(),
                            period_text,
                            palette,
                            editing_period,
                        ),
                        palette,
                    ))
                    .child(action_button(
                        "dc-erc-period-edit",
                        "Edit Period",
                        palette,
                        cx.listener(|this, _, window, cx| {
                            this.begin_edit(EditTarget::RatePeriod, window, cx);
                        }),
                        erc_enabled && !editing_period,
                    ))
                    .child(responsive_row(
                        "Event limit",
                        "dc-erc-maximum",
                        readable_value_box(
                            "dc-erc-maximum".into(),
                            maximum_text,
                            palette,
                            editing_maximum,
                        ),
                        palette,
                    ))
                    .child(action_button(
                        "dc-erc-maximum-edit",
                        "Edit Limit",
                        palette,
                        cx.listener(|this, _, window, cx| {
                            this.begin_edit(EditTarget::RateMaximum, window, cx);
                        }),
                        erc_enabled && !editing_maximum,
                    ))
                    .child(div().w_full().min_w_0().flex().flex_wrap().gap_2().child(
                        action_button(
                            "dc-erc-disable",
                            "Disable ERC",
                            palette,
                            cx.listener(|this, _, _, cx| {
                                this.change(cx, |configuration| configuration.rate_limiter = None);
                            }),
                            erc_enabled && value.rate_limiter.is_some(),
                        ),
                    ));
            let rate_note = if !rate_supported {
                "Event rate control is unavailable for this descriptor set.".to_string()
            } else if !can_edit_open_time {
                reopen_availability
                    .clone()
                    .unwrap_or_else(|| "Event rate control is unavailable.".into())
            } else if value.rate_limiter.is_none() {
                "No event rate limit is set; edit a period or limit to enable it.".to_string()
            } else {
                "Period 1–200 µs; the event limit fits a 22-bit register.".to_string()
            };
            open_time = open_time.child(caption_text(rate_note, palette));
            if editing_period || editing_maximum {
                open_time = open_time.child(caption_text(
                    "Type digits; Enter validates, Esc cancels.",
                    palette,
                ));
            }
            let reconnect = reconnect_availability(&snapshot, &self.controller);
            open_time = open_time.child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .pt_2()
                    .child(
                        primary_action_button_with_reason(
                            "dc-apply-and-reconnect",
                            "Reconnect Camera",
                            "Reconnect Camera",
                            palette,
                            cx.listener(|this, _, _, cx| this.apply_reopen(cx)),
                            reconnect.enabled,
                            reconnect.reason.clone(),
                        )
                        .debug_selector(|| "dc-apply-and-reconnect".into()),
                    )
                    .when_some(reconnect.reason.clone(), |bar, reason| {
                        bar.child(caption_text(
                            format!("Reconnect unavailable: {reason}"),
                            palette,
                        ))
                    }),
            );
        } else {
            open_time = open_time.child(caption_text(
                "Open-time settings load with a live camera descriptor set.",
                palette,
            ));
        }

        let mut diagnostics = card("Diagnostics", palette)
            .debug_selector(|| "dc-group-diagnostics".into())
            .child(caption_text(
                "Descriptor and host-shadow values, not device readback.",
                palette,
            ));
        if let Some(capabilities) = capabilities {
            diagnostics = diagnostics
                .child(responsive_row(
                    "Driver",
                    "dc-diagnostic-driver",
                    format!(
                        "{} {}",
                        capabilities.driver_name, capabilities.driver_version
                    ),
                    palette,
                ))
                .child(responsive_row(
                    "Model",
                    "dc-diagnostic-model",
                    device_model_label(capabilities.model),
                    palette,
                ))
                .child(responsive_row(
                    "Sensor",
                    "dc-diagnostic-sensor",
                    format!(
                        "{}×{} · schema {}",
                        capabilities.width,
                        capabilities.height,
                        capabilities.configuration_schema_version
                    ),
                    palette,
                ))
                .child(responsive_row(
                    "Readback",
                    "dc-diagnostic-readback",
                    readback_mode_label(capabilities.readback_mode),
                    palette,
                ));
            let details_label = if self.show_diagnostics_details {
                "Hide Device Details"
            } else {
                "Show Device Details"
            };
            diagnostics = diagnostics.child(disclosure(
                "dc-diagnostics-disclosure",
                details_label.into(),
                self.show_diagnostics_details,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.show_diagnostics_details = !this.show_diagnostics_details;
                    cx.notify();
                }),
            ));
            if self.show_diagnostics_details {
                diagnostics = diagnostics.child(section_label("Sensor attributes", palette));
                for id in [
                    wire::AttributeId::DeviceSerial,
                    wire::AttributeId::DeviceName,
                    wire::AttributeId::Connection,
                    wire::AttributeId::TemperatureCelsius,
                    wire::AttributeId::Illuminance,
                ] {
                    if let Some(attribute) = descriptor(id) {
                        diagnostics = diagnostics.child(readable_value_box(
                            format!("dc-descriptor-{}", id.0),
                            format!(
                                "{} · readable={} · live value unavailable",
                                attribute.field_path, attribute.readable
                            ),
                            palette,
                            false,
                        ));
                    }
                }
                diagnostics = diagnostics.child(section_label("Transport attributes", palette));
                let active_transport = snapshot
                    .configuration_state
                    .as_ref()
                    .map(|state| &state.transport);
                for id in TRANSPORT_FIELDS {
                    if let Some(attribute) = descriptor(id) {
                        let active = active_transport
                            .and_then(|values| transport_value(values, id))
                            .unwrap_or_else(|| "Unavailable".into());
                        diagnostics = diagnostics
                            .child(readable_value_box(
                                format!("dc-transport-{}", id.0),
                                format!(
                                    "ID {} · {} · host shadow {}",
                                    attribute.id.0, attribute.field_path, active
                                ),
                                palette,
                                false,
                            ))
                            .child(caption_text(
                                format!(
                                    "Unit {:?} · {:?} · default {}",
                                    attribute.unit,
                                    attribute.change_mode,
                                    format_descriptor_default(attribute)
                                ),
                                palette,
                            ));
                    }
                }
                diagnostics = diagnostics.child(
                    action_button(
                        "dc-diagnostics-copy",
                        "Copy Diagnostics",
                        palette,
                        cx.listener(|this, _, _, cx| this.copy_diagnostics(cx)),
                        diagnostics_text(&snapshot).is_some(),
                    )
                    .debug_selector(|| "dc-diagnostics-copy".into()),
                );
            }
        } else {
            diagnostics = diagnostics.child(caption_text(
                "Diagnostics load with a live camera descriptor set.",
                palette,
            ));
        }

        let display = self.display_controller.configuration().cloned();
        let display_pending = self.display_controller.pending_for_ui(&snapshot);
        let display_available =
            snapshot.phase == Phase::Running && snapshot.configuration_state.is_some();
        let display_can_apply = display_available
            && self.display_controller.dirty()
            && display_pending.is_none()
            && self.display_controller.may_submit_after_result(&snapshot);
        let display_can_revert = self.display_controller.dirty() && display_pending.is_none();
        let display_apply_reason = if display_can_apply {
            None
        } else if !display_available {
            Some("Start a camera preview to change display settings.".to_string())
        } else if display_pending.is_some() {
            Some("Waiting for the camera to confirm display settings.".to_string())
        } else if !self.display_controller.may_submit_after_result(&snapshot) {
            Some("A matching driver-call return is required first.".to_string())
        } else {
            Some("No display changes to apply.".to_string())
        };
        let display_revert_reason = if display_can_revert {
            None
        } else if display_pending.is_some() {
            Some("Waiting for the camera to confirm display settings.".to_string())
        } else {
            Some("No display changes to revert.".to_string())
        };
        let mut display_group = card("Preview display", palette)
            .debug_selector(|| "dc-group-display".into())
            .child(caption_text(
                "Preview display settings; sensor readings and recordings stay unchanged.",
                palette,
            ));
        if let Some(settings) = display.as_ref() {
            if let Some(reason) = display_apply_reason.as_ref() {
                display_group = display_group.child(caption_with_color(
                    format!("Apply Display unavailable: {reason}"),
                    palette.warning,
                ));
            }
            if let Some(reason) = display_revert_reason.as_ref() {
                display_group = display_group.child(caption_with_color(
                    format!("Revert Display unavailable: {reason}"),
                    palette.warning,
                ));
            }
            let mut mode_choices = div()
                .id("display-mode-choices")
                .role(gpui::Role::Group)
                .aria_label("Display mode")
                .w_full()
                .min_w_0()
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
                        this.message = format!("{label} display mode staged; use Apply Display to request it from the worker.");
                        cx.notify();
                    }),
                    display_available && display_pending.is_none(),
                ));
            }
            display_group = display_group
                .child(section_label("Display mode", palette))
                .child(mode_choices);
            let mut preset_choices = div()
                .id("display-preset-choices")
                .role(gpui::Role::Group)
                .aria_label("Display preset")
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .gap_2();
            for (preset, label, id, policy, window_ms) in [
                (
                    wire::DisplayPreset::Balanced,
                    "Balanced",
                    "display-preset-balanced",
                    "5–500 ms · 5k events",
                    50,
                ),
                (
                    wire::DisplayPreset::Detail,
                    "Detail",
                    "display-preset-detail",
                    "5–250 ms · 2.5k events",
                    25,
                ),
                (
                    wire::DisplayPreset::Context,
                    "Context",
                    "display-preset-context",
                    "10–1,000 ms · 7.5k events",
                    100,
                ),
            ] {
                let selected = settings.display_preset == preset;
                preset_choices = preset_choices.child(
                    action_button(
                        id,
                        format!("{} {label} · {policy}", if selected { "✓" } else { "○" }),
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            this.display_controller.stage(|draft| {
                                draft.display_preset = preset;
                                draft.accumulation_ms = window_ms;
                            });
                            this.message = format!("{label} display policy staged; use Apply Display to request it from the worker.");
                            cx.notify();
                        }),
                        display_available && display_pending.is_none(),
                    )
                    .debug_selector(move || id.to_owned()),
                );
            }
            display_group = display_group
                .child(section_label("Display policy", palette))
                .child(preset_choices)
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(primary_action_button_with_reason(
                            "display-apply",
                            "Apply Display",
                            "Apply Display Settings",
                            palette,
                            cx.listener(|this, _, _, cx| {
                                let snapshot = this.supervisor.snapshot();
                                match this.display_controller.apply(&this.supervisor, &snapshot) {
                                    Ok(()) => this.message = "Display settings submitted; waiting for the matching driver-call return. Application and device readback remain unverified.".into(),
                                    Err(error) => this.display_controller.set_error(error),
                                }
                                cx.notify();
                            }),
                            display_can_apply,
                            display_apply_reason.clone(),
                        ))
                        .child(action_button_with_reason(
                            "display-revert",
                            "Revert Display Changes",
                            "Revert Display Changes",
                            palette,
                            cx.listener(|this, _, _, cx| {
                                if let Err(error) = this.display_controller.revert() {
                                    this.display_controller.set_error(error);
                                }
                                cx.notify();
                            }),
                            display_can_revert,
                            display_revert_reason.clone(),
                        )),
                );
            let status = if display_pending.is_some() {
                "Waiting for the camera to confirm display settings…".to_owned()
            } else if self.display_controller.submitted_request().is_some() {
                "Display settings submitted. Device values are not verified.".to_owned()
            } else {
                "Display settings are confirmed for this session. Device values are not verified."
                    .to_owned()
            };
            display_group = display_group.child(
                div()
                    .id("display-status")
                    .debug_selector(|| "display-status".into())
                    .role(gpui::Role::Status)
                    .aria_label(status.clone())
                    .child(caption_text(status, palette)),
            );
            if let Some(error) = self.display_controller.error() {
                display_group =
                    display_group.child(caption_with_color(error.to_owned(), palette.danger));
            }
        } else {
            display_group = display_group.child(caption_text(
                "Start a camera preview to change display settings.",
                palette,
            ));
        }

        let defaults_summary = capabilities
            .map(|caps| {
                let configuration = default_configuration_from_descriptors(caps);
                format!(
                    "Masks X/Y/pixel {} / {} / {} words; output {}; biases unchanged.",
                    configuration.x_mask.len(),
                    configuration.y_mask.len(),
                    configuration.pixel_mask.len(),
                    configuration.enable_output
                )
            })
            .unwrap_or_else(|| "No suggested defaults are available for this camera.".into());
        let defaults_reason = if !writable {
            lock_reason
                .clone()
                .or_else(|| Some("Start a camera preview with recording stopped.".into()))
        } else if pending.is_some() {
            Some("Wait for the pending camera operation.".into())
        } else if capabilities.is_none() {
            Some("Camera descriptors are unavailable.".into())
        } else {
            None
        };
        let preset_available = preset_availability.is_ok();
        let preset_error = preset_availability.err();
        let presets =
            card("Presets and defaults", palette)
                .debug_selector(|| "dc-group-presets".into())
                .child(caption_text(
                    "Save, load, or stage a draft; nothing reaches the camera until you apply.",
                    palette,
                ))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            action_button(
                                "dc-preset-save",
                                "Save Preset…",
                                palette,
                                cx.listener(|this, _, window, cx| this.save_preset(window, cx)),
                                preset_available,
                            )
                            .debug_selector(|| "dc-preset-save".into()),
                        )
                        .child(
                            action_button(
                                "dc-preset-load",
                                "Load Preset…",
                                palette,
                                cx.listener(|this, _, window, cx| this.load_preset(window, cx)),
                                preset_available,
                            )
                            .debug_selector(|| "dc-preset-load".into()),
                        ),
                )
                .when_some(preset_error, |card, error| {
                    card.child(caption_with_color(
                        format!("Preset actions unavailable: {error}"),
                        palette.warning,
                    ))
                })
                .child(
                    div()
                        .id("dc-preset-status")
                        .debug_selector(|| "dc-preset-status".into())
                        .role(gpui::Role::Status)
                        .aria_label(self.preset_message.clone())
                        .w_full()
                        .min_w_0()
                        .overflow_x_scroll()
                        .child(caption_text(self.preset_message.clone(), palette)),
                )
                .child(section_label("Suggested defaults", palette))
                .child(caption_text(defaults_summary, palette))
                .child(
                    action_button(
                        "dc-stage-driver-defaults",
                        "Load Suggested Defaults",
                        palette,
                        cx.listener(|this, _, _, cx| {
                            let snapshot = this.supervisor.snapshot();
                            match this.controller.stage_driver_defaults(&snapshot) {
                                Ok(()) => this.message =
                                    "Suggested defaults are in the draft. Apply is still required."
                                        .into(),
                                Err(error) => this.message = error,
                            }
                            cx.notify();
                        }),
                        defaults_reason.is_none(),
                    )
                    .debug_selector(|| "dc-stage-driver-defaults".into()),
                )
                .when_some(defaults_reason, |card, reason| {
                    card.child(caption_with_color(
                        format!("Suggested defaults unavailable: {reason}"),
                        palette.warning,
                    ))
                });

        let left = div()
            .flex()
            .flex_col()
            .gap_3()
            .min_w_0()
            .flex_1()
            .child(bias_group)
            .child(masks_group)
            .child(hot_pixels);
        let right = div()
            .flex()
            .flex_col()
            .gap_3()
            .min_w_0()
            .flex_1()
            .child(open_time)
            .child(presets)
            .child(display_group)
            .child(diagnostics);
        let groups = if wide {
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_start()
                .gap_3()
                .child(left)
                .child(right)
        } else {
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_3()
                .child(left)
                .child(right)
        };
        let status_message = if pending.is_some() {
            "Waiting for the camera to confirm the last change.".to_owned()
        } else if self.controller.submitted_request().is_some() {
            "The last change was submitted. Device values are not verified.".to_owned()
        } else {
            self.message.clone()
        };
        let status_has_error =
            self.controller.error().is_some() || snapshot.configuration_error.is_some();
        let status = self
            .controller
            .error()
            .or(snapshot.configuration_error.as_deref())
            .map(str::to_owned)
            .unwrap_or(status_message);
        let status_card = card("Apply status", palette)
            .debug_selector(|| "dc-status-card".into())
            .child(
                div()
                    .id("dc-status")
                    .debug_selector(|| "dc-status".into())
                    .role(gpui::Role::Status)
                    .aria_label(status.clone())
                    .w_full()
                    .min_w_0()
                    .overflow_x_scroll()
                    .child(caption_with_color(
                        status,
                        if status_has_error {
                            palette.danger
                        } else {
                            palette.secondary
                        },
                    )),
            );
        let header = div()
            .id("dc-header")
            .debug_selector(|| "dc-header".into())
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .px(px(16.))
            .pt(px(16.))
            .pb(px(8.))
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .text_size(gpui::rems(ui_design::TITLE_TEXT_REM))
                    .line_height(gpui::rems(ui_design::TITLE_LINE_HEIGHT_REM))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Camera controls"),
            )
            .child(caption_text(controls_scope_copy(), palette))
            .child(
                div()
                    .id("dc-write-state")
                    .debug_selector(|| "dc-write-state".into())
                    .text_size(gpui::rems(ui_design::CAPTION_TEXT_REM))
                    .line_height(gpui::rems(ui_design::CAPTION_LINE_HEIGHT_REM))
                    .text_color(rgb(if lock_reason.is_some() {
                        palette.warning
                    } else {
                        palette.secondary
                    }))
                    .child(lock_reason.as_ref().map_or_else(
                        || {
                            "Sensor writes available; recording must be stopped to change them."
                                .to_string()
                        },
                        |reason| format!("Sensor writes locked: {reason}"),
                    )),
            );
        let footer_state = sensor_footer_state(&snapshot, &self.controller);
        let mut footer_reasons = div().w_full().min_w_0().flex().flex_col().gap(px(2.));
        if apply_availability.reason.is_some()
            && apply_availability.reason == revert_availability.reason
        {
            footer_reasons = footer_reasons.child(
                caption_with_color(
                    format!(
                        "Apply and Revert unavailable: {}",
                        apply_availability.reason.as_deref().unwrap_or_default()
                    ),
                    palette.warning,
                )
                .debug_selector(|| "dc-actions-reason".into()),
            );
        } else {
            if let Some(reason) = apply_availability.reason.as_ref() {
                footer_reasons = footer_reasons.child(
                    caption_with_color(format!("Apply unavailable: {reason}"), palette.warning)
                        .debug_selector(|| "dc-apply-reason".into()),
                );
            }
            if let Some(reason) = revert_availability.reason.as_ref() {
                footer_reasons = footer_reasons.child(
                    caption_with_color(format!("Revert unavailable: {reason}"), palette.warning)
                        .debug_selector(|| "dc-revert-reason".into()),
                );
            }
        }
        let footer = div()
            .id("dc-footer")
            .debug_selector(|| "dc-footer".into())
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(4.))
            .px(px(16.))
            .py(px(10.))
            .bg(rgb(palette.surface))
            .border_t_1()
            .border_color(rgb(palette.border))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        primary_action_button_with_reason(
                            "dc-apply",
                            "Apply",
                            "Apply sensor changes",
                            palette,
                            cx.listener(|this, _, _, cx| this.apply(cx)),
                            apply_availability.enabled,
                            apply_availability.reason.clone(),
                        )
                        .debug_selector(|| "dc-apply".into()),
                    )
                    .child(
                        action_button_with_reason(
                            "dc-revert",
                            "Revert",
                            "Revert to Last Acknowledgement",
                            palette,
                            cx.listener(|this, _, _, cx| this.revert(cx)),
                            revert_availability.enabled,
                            revert_availability.reason.clone(),
                        )
                        .debug_selector(|| "dc-revert".into()),
                    ),
            )
            .child(
                div()
                    .id("dc-footer-state")
                    .debug_selector(|| "dc-footer-state".into())
                    .child(caption_text(footer_state, palette)),
            )
            .child(footer_reasons);
        div()
            .id("device-controls-root")
            .debug_selector(|| "dc-root".into())
            .track_focus(&self.focus_handle)
            .tab_group()
            .tab_index(0)
            .role(gpui::Role::Group)
            .aria_label("Camera controls")
            .focus_visible(|style| style.border_color(rgb(palette.accent)))
            .border_1()
            .border_color(rgb(palette.border))
            .w(viewport.width)
            .h(viewport.height)
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(palette.background))
            .text_color(rgb(palette.text))
            .font_family("Helvetica")
            .text_size(gpui::rems(ui_design::BODY_TEXT_REM))
            .line_height(gpui::rems(ui_design::BODY_LINE_HEIGHT_REM))
            .child(header)
            .child(
                div()
                    .id("device-controls-scroll")
                    .debug_selector(|| "dc-scroll".into())
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(16.))
                    .py(px(8.))
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .child(status_card)
                    .child(groups),
            )
            .child(footer)
            .on_key_down(cx.listener(|this, event, window, cx| this.on_key_down(event, window, cx)))
    }
}

fn card(title: impl Into<SharedString>, palette: crate::ui_design::Palette) -> gpui::Div {
    let title: SharedString = title.into();
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(8.))
        .p(px(12.))
        .bg(rgb(palette.surface))
        .border_1()
        .border_color(rgb(palette.border))
        .rounded_lg()
        .child(
            div()
                .text_size(gpui::rems(ui_design::SECTION_TEXT_REM))
                .line_height(gpui::rems(ui_design::SECTION_LINE_HEIGHT_REM))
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
    label: impl Into<SharedString>,
    checked: bool,
    palette: crate::ui_design::Palette,
    click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
    enabled: bool,
) -> gpui::Stateful<gpui::Div> {
    let label = label.into();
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
        .px(px(12.))
        .py(px(6.))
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
    action_button_with(
        id,
        label.clone(),
        label,
        palette,
        click,
        enabled,
        ui_design::CONTROL_MIN_HEIGHT,
        None,
    )
}

fn action_button_with_reason(
    id: impl Into<ElementId>,
    label: impl Into<gpui::SharedString>,
    aria_label: impl Into<gpui::SharedString>,
    palette: crate::ui_design::Palette,
    click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
    enabled: bool,
    disabled_reason: Option<String>,
) -> gpui::Stateful<gpui::Div> {
    action_button_with(
        id,
        label.into(),
        aria_label.into(),
        palette,
        click,
        enabled,
        ui_design::CONTROL_MIN_HEIGHT,
        disabled_reason,
    )
}

fn primary_action_button_with_reason(
    id: impl Into<ElementId>,
    label: impl Into<gpui::SharedString>,
    aria_label: impl Into<gpui::SharedString>,
    palette: crate::ui_design::Palette,
    click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
    enabled: bool,
    disabled_reason: Option<String>,
) -> gpui::Stateful<gpui::Div> {
    action_button_with(
        id,
        label.into(),
        aria_label.into(),
        palette,
        click,
        enabled,
        ui_design::PRIMARY_CONTROL_MIN_HEIGHT,
        disabled_reason,
    )
}

#[allow(clippy::too_many_arguments)]
fn action_button_with(
    id: impl Into<ElementId>,
    label: gpui::SharedString,
    aria_label: gpui::SharedString,
    palette: crate::ui_design::Palette,
    click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
    enabled: bool,
    min_height: f32,
    disabled_reason: Option<String>,
) -> gpui::Stateful<gpui::Div> {
    let description = disabled_reason
        .unwrap_or_else(|| "Unavailable. See the control-group status for the reason.".into());
    let button = div()
        .id(id)
        .tab_index(0)
        .tab_stop(enabled)
        .role(if enabled {
            gpui::Role::Button
        } else {
            gpui::Role::Label
        })
        .aria_label(aria_label)
        .when(enabled, |button| button.aria_keyshortcuts("Enter Space"))
        .when(!enabled, |button| button.aria_description(description))
        .focus_visible(|style| style.border_color(rgb(palette.accent)))
        .min_h(px(min_height))
        .min_w_0()
        .flex_shrink(1.)
        .px(px(12.))
        .py(px(6.))
        .border_1()
        .border_color(rgb(if enabled {
            palette.control_border
        } else {
            palette.border
        }))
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

pub fn open_window_task(
    supervisor: Supervisor,
    cx: &mut gpui::App,
) -> gpui::Task<gpui::Result<gpui::WindowHandle<DeviceControlsWindow>>> {
    crate::gpui_task::open_window_task(
        cx,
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
}

pub fn open_window(
    supervisor: Supervisor,
    cx: &mut gpui::App,
) -> Result<gpui::WindowHandle<DeviceControlsWindow>, String> {
    let task = open_window_task(supervisor, cx);
    cx.foreground_executor()
        .block_on(task)
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture_protocol::Source;
    use crate::process_supervisor::HotPixelBaselineLifecycle;
    use gpui::TestAppContext;

    include!("sensor_preset_ui_tests.rs");

    fn press_and_release_keys(window_cx: &mut gpui::VisualTestContext, keys: &'static str) {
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
        fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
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
        fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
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
                outcome: wire::RecordingOutcome::Unknown,
                raw_evidence: Default::default(),
                derived_mcap: Default::default(),
            },
            preview: crate::capture_protocol::PreviewDiagnostics {
                sequence: None,
                fps: None,
                accumulation_ms: None,
                paused: false,
                skipped_batches: None,
                processing_ms: None,
                display_adjustment: None,
            },
            visualization: crate::capture_protocol::VisualizationDiagnostics {
                phase: None,
                sampled_events: None,
                skipped_batches: None,
                queue_bytes: None,
                error: None,
            },
            session_generation: 0,
            diagnostic_sequence: 0,
        }
    }

    #[gpui::test]
    async fn mounted_controls_activate_with_tab_enter_space_and_ignore_disabled_actions(
        cx: &mut TestAppContext,
    ) {
        let (view, window_cx) = cx.add_window_view(ActivationHarness::new);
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
                    view.controller.dirty(),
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
                view.controller.pending_request(),
                view.controller.submitted_request(),
                view.controller.applied().cloned(),
            )),
            (
                None,
                Some(ConfigurationRequest::new(57, 2)),
                Some(original.clone())
            )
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
        assert!(controller.dirty());
        assert_eq!(controller.applied().cloned(), Some(original.clone()));
        assert!(controller.pending_request().is_none());
        assert!(controller.submitted_request().is_none());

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
                .contains("native driver has not published")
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
        assert!(!controller.dirty());
        assert_eq!(controller.pending_request(), None);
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
        assert!(!controller.dirty());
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
        assert!(!controller.dirty());
        assert_eq!(controller.pending_request(), None);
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
        assert!(display.dirty());
        assert_eq!(
            display
                .configuration()
                .map(|settings| settings.display_mode),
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
        assert_eq!(controller.applied().cloned(), Some(original.clone()));
        assert!(controller.dirty());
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
        let reopened = configuration::decode_camera_reconnect_request(&reopen_packet).unwrap();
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
    fn reconnect_reestablishes_unchanged_live_requested_settings_with_typed_intent() {
        let original = DeviceSensorConfiguration::default();
        let mut state = configuration_state(71, 1, 1, wire::ApplyStatus::AppliedUnverified);
        state.current = Some(original.clone());
        state.current_origin = wire::ValueOrigin::ApplicationShadow;
        state.applied = Some(original.clone());
        state.applied_origin = wire::ValueOrigin::ApplicationShadow;
        let mut snapshot = camera_request_snapshot(state, original.clone(), None);
        snapshot.device_capabilities =
            Some(configuration::evk4_device_capabilities("0.17.0", None).unwrap());
        let supervisor = Supervisor::new();
        let receiver = supervisor.install_test_control_channel(snapshot.clone());
        let mut controller = DeviceControlsController::default();
        controller.sync(&snapshot);
        assert!(controller.may_apply_reopen(&snapshot));
        controller
            .update(|value| value.enable_output = false)
            .unwrap();
        assert!(!controller.may_apply_reopen(&snapshot));
        controller.apply(&supervisor, &snapshot).unwrap();
        assert!(receiver.try_recv().is_ok());
        let mut returned = supervisor.snapshot().configuration_state.unwrap();
        returned.apply_status = wire::ApplyStatus::DriverCallReturned;
        supervisor
            .accept_worker_configuration_state_for_test(returned.clone())
            .unwrap();
        snapshot = supervisor.snapshot();
        controller.sync(&snapshot);
        assert!(!snapshot.pending_camera_reopen);
        assert!(controller.may_apply_reopen(&snapshot));
        controller.apply_reopen(&supervisor, &snapshot).unwrap();
        let crate::process_supervisor::Control::Configuration(packet, generation, request_id) =
            receiver.try_recv().unwrap()
        else {
            panic!("explicit reconnect was not queued");
        };
        assert_eq!((generation, request_id), (71, 3));
        let requested = configuration::decode_camera_reconnect_request(&packet).unwrap();
        assert_eq!(requested.requested, returned.requested);
        assert_eq!(requested.requested.clock, original.clock);
        assert_eq!(
            requested.requested.enable_external_trigger,
            original.enable_external_trigger
        );
        assert_eq!(requested.requested.rate_limiter, original.rate_limiter);
        assert_eq!(requested.applied, Some(original));
        assert!(supervisor.snapshot().pending_camera_reopen);
        assert!(configuration::decode_configuration_state(&packet, None, None, None).is_err());
        let mut fresh = requested;
        fresh.session_generation = 72;
        fresh.request_id = 1;
        fresh.acknowledged_request_id = 1;
        fresh.recording.session_generation = 72;
        fresh.current = Some(fresh.requested.clone());
        fresh.applied = Some(fresh.requested.clone());
        fresh.apply_status = wire::ApplyStatus::AppliedUnverified;
        fresh.readback_mode = wire::ReadbackMode::Unavailable;
        supervisor
            .accept_worker_configuration_state_for_test(fresh.clone())
            .unwrap();
        let snapshot = supervisor.snapshot();
        controller.sync(&snapshot);
        assert!(!snapshot.pending_camera_reopen);
        assert_eq!(controller.configuration(), Some(&fresh.requested));
        assert_eq!(controller.applied().cloned(), Some(fresh.requested));
        assert_eq!(
            snapshot.configuration_state.unwrap().readback_mode,
            wire::ReadbackMode::Unavailable
        );
    }

    #[test]
    fn driver_call_return_finishes_submission_without_promoting_it_to_applied_state() {
        let acknowledged = DeviceSensorConfiguration::default();
        let mut requested = acknowledged.clone();
        requested.enable_output = false;
        let mut controller = DeviceControlsController::default();
        controller.rebase(21, acknowledged.clone(), Some(acknowledged.clone()));
        controller.set_draft_for_test(requested.clone());
        controller.stage_pending_for_test(ConfigurationRequest::new(21, 2), requested.clone());

        let mut returned = configuration_state(21, 2, 1, wire::ApplyStatus::DriverCallReturned);
        returned.requested = requested.clone();
        returned.current = Some(acknowledged.clone());
        returned.current_origin = wire::ValueOrigin::ApplicationShadow;
        returned.applied = Some(acknowledged.clone());
        returned.applied_origin = wire::ValueOrigin::ApplicationShadow;
        returned.readback_mode = wire::ReadbackMode::ApplicationShadow;
        let mut snapshot = camera_request_snapshot(returned.clone(), acknowledged.clone(), None);

        controller.sync(&snapshot);

        assert_eq!(controller.pending_request(), None);
        assert_eq!(controller.pending_for_ui(&snapshot), None);
        assert_eq!(
            controller.submitted_request(),
            Some(ConfigurationRequest::new(21, 2))
        );
        assert_eq!(controller.session.expected(), Some(&requested));
        assert_eq!(controller.applied().cloned(), Some(acknowledged.clone()));
        assert_eq!(controller.configuration(), Some(&requested));
        assert!(!controller.dirty());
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
        assert_eq!(controller.pending_request(), None);
        assert_eq!(
            controller.pending_for_ui(&snapshot),
            Some(ConfigurationRequest::new(21, 2))
        );
        assert_eq!(
            controller.submitted_request(),
            Some(ConfigurationRequest::new(21, 2))
        );
        assert_eq!(controller.applied().cloned(), Some(acknowledged.clone()));
        assert_eq!(controller.configuration(), Some(&requested));
        let mut newer_pending_snapshot = snapshot.clone();
        newer_pending_snapshot.pending_configuration_request = Some((21, 3));
        assert_eq!(
            controller.pending_for_ui(&newer_pending_snapshot),
            Some(ConfigurationRequest::new(21, 3))
        );

        let mut edited_while_submitted = controller.clone();
        edited_while_submitted
            .update_when_writable(&matching_snapshot, |configuration| {
                configuration.mask_intersection_only = true;
            })
            .unwrap();
        assert!(edited_while_submitted.dirty());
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
        assert_eq!(edited_while_submitted.pending_request(), None);
        assert_eq!(
            edited_while_submitted.submitted_request(),
            Some(ConfigurationRequest::new(21, 2))
        );
        let pending_error = edited_while_submitted
            .apply(&Supervisor::new(), &snapshot)
            .unwrap_err();
        assert!(pending_error.contains("Waiting for the outstanding configuration submission"));
        assert_eq!(edited_while_submitted.pending_request(), None);
        assert_eq!(
            edited_while_submitted.applied().cloned(),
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
        assert_eq!(edited_while_submitted.pending_request(), None);
        assert_eq!(
            edited_while_submitted.submitted_request(),
            Some(ConfigurationRequest::new(21, 2))
        );
        assert_eq!(
            edited_while_submitted.applied().cloned(),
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
        assert_eq!(controller.pending_request(), None);
        assert_eq!(controller.submitted_request(), None);
        assert_eq!(controller.applied().cloned(), Some(requested.clone()));
        assert_eq!(controller.configuration(), Some(&requested));
        assert!(!controller.dirty());
        edited_while_submitted.sync(&applied_snapshot);
        assert_eq!(edited_while_submitted.submitted_request(), None);
        assert_eq!(edited_while_submitted.applied().cloned(), Some(requested));
        assert!(edited_while_submitted.dirty());
        assert_ne!(
            edited_while_submitted.configuration(),
            edited_while_submitted.applied()
        );
    }

    fn live_sensor_then_display_ack(observe_pending: bool) {
        let original = DeviceSensorConfiguration::default();
        let mut initial = configuration_state(71, 1, 1, wire::ApplyStatus::AppliedUnverified);
        initial.current = Some(original.clone());
        initial.current_origin = wire::ValueOrigin::ApplicationShadow;
        initial.applied = Some(original.clone());
        initial.applied_origin = wire::ValueOrigin::ApplicationShadow;
        let mut snapshot = camera_request_snapshot(initial, original.clone(), None);
        snapshot.device_capabilities =
            Some(configuration::evk4_device_capabilities("0.17.0", None).unwrap());
        let supervisor = Supervisor::new();
        let receiver = supervisor.install_test_control_channel(snapshot.clone());
        let mut sensor = DeviceControlsController::default();
        let mut display = DisplayControlsController::default();
        sensor.sync(&snapshot);
        display.sync(&snapshot);
        sensor.update(|value| value.enable_output = false).unwrap();
        sensor.apply(&supervisor, &snapshot).unwrap();
        assert!(receiver.try_recv().is_ok());
        let mut returned = supervisor.snapshot().configuration_state.unwrap();
        returned.apply_status = wire::ApplyStatus::DriverCallReturned;
        supervisor
            .accept_worker_configuration_state_for_test(returned.clone())
            .unwrap();
        snapshot = supervisor.snapshot();
        sensor.sync(&snapshot);
        display.sync(&snapshot);
        let requested_sensor = snapshot
            .configuration_state
            .as_ref()
            .unwrap()
            .requested
            .clone();
        assert_eq!(sensor.configuration(), Some(&requested_sensor));
        assert!(sensor.may_submit_after_result(&snapshot));
        display.stage(|settings| settings.target_fps = 20);
        display.apply(&supervisor, &snapshot).unwrap();
        assert!(receiver.try_recv().is_ok());
        snapshot = supervisor.snapshot();
        if observe_pending {
            sensor.sync(&snapshot);
        }
        let mut completed = snapshot.configuration_state.clone().unwrap();
        completed.apply_status = wire::ApplyStatus::AppliedUnverified;
        completed.acknowledged_request_id = completed.request_id;
        let packet = configuration::encode_configuration_state(&completed).unwrap();
        let completed =
            configuration::decode_configuration_state(&packet, Some(71), Some(2), None).unwrap();
        supervisor
            .accept_worker_configuration_state_for_test(completed)
            .unwrap();
        snapshot = supervisor.snapshot();
        sensor.sync(&snapshot);
        display.sync(&snapshot);
        assert_eq!(display.applied().unwrap().target_fps, 20);
        assert_eq!(
            snapshot.acknowledged_configuration.as_ref(),
            Some(&original)
        );
        assert_eq!(
            snapshot.configuration_state.as_ref().unwrap().requested,
            requested_sensor
        );
        assert_eq!(
            snapshot.configuration_state.as_ref().unwrap().readback_mode,
            wire::ReadbackMode::Unavailable
        );
        assert_eq!(sensor.applied().cloned(), Some(original.clone()));
        assert_eq!(sensor.configuration(), Some(&requested_sensor));
        assert_eq!(
            sensor.submitted_request(),
            Some(ConfigurationRequest::new(71, 3))
        );
        assert!(sensor.may_submit_after_result(&snapshot));

        let mut stale = snapshot.clone();
        stale.configuration_state = Some(returned);
        sensor.sync(&stale);
        assert_eq!(
            sensor.submitted_request(),
            Some(ConfigurationRequest::new(71, 3))
        );
        assert_eq!(sensor.configuration(), Some(&requested_sensor));

        sensor
            .update(|value| value.mask_intersection_only = true)
            .unwrap();
        assert!(sensor.may_apply_live(&snapshot));
        sensor.apply(&supervisor, &snapshot).unwrap();
        let crate::process_supervisor::Control::Configuration(packet, generation, request_id) =
            receiver.try_recv().unwrap()
        else {
            panic!("subsequent sensor request was not queued");
        };
        assert_eq!((generation, request_id), (71, 4));
        let request =
            configuration::decode_configuration_state(&packet, Some(71), Some(3), None).unwrap();
        assert!(!request.requested.enable_output);
        assert!(request.requested.mask_intersection_only);
        assert_eq!(request.applied, Some(original));
    }

    #[test]
    fn display_ack_preserves_live_sensor_draft_with_pending_observed() {
        live_sensor_then_display_ack(true);
    }

    #[test]
    fn display_ack_preserves_live_sensor_draft_with_pending_coalesced() {
        live_sensor_then_display_ack(false);
    }

    #[test]
    fn display_controller_accepts_newer_terminal_state_without_pending_snapshot() {
        let original = configuration::VisualizationSettings::default();
        let requested = configuration::VisualizationSettings {
            target_fps: 20,
            ..original.clone()
        };
        let mut controller = DisplayControlsController::default();
        controller.rebase(41, requested.clone(), Some(original));
        controller.stage_submitted_for_test(ConfigurationRequest::new(41, 2), requested.clone());
        let mut state = configuration_state(41, 3, 3, wire::ApplyStatus::AppliedUnverified);
        state.visualization = requested.clone();
        let snapshot = live_camera_snapshot(state);
        controller.sync(&snapshot);
        assert_eq!(controller.submitted_request(), None);
        assert_eq!(controller.pending_request(), None);
        assert_eq!(controller.configuration(), Some(&requested));
        assert_eq!(controller.applied().cloned(), Some(requested.clone()));
        assert!(controller.may_submit_after_result(&snapshot));
    }

    #[test]
    fn display_driver_return_is_submitted_not_applied_until_terminal_state_arrives() {
        let acknowledged = configuration::VisualizationSettings::default();
        let mut requested = acknowledged.clone();
        requested.display_mode = wire::DisplayMode::Automatic;
        let mut controller = DisplayControlsController::default();
        controller.rebase(41, requested.clone(), Some(acknowledged.clone()));
        controller.stage_pending_for_test(ConfigurationRequest::new(41, 7), requested.clone());
        let mut returned = configuration_state(41, 7, 1, wire::ApplyStatus::DriverCallReturned);
        returned.visualization = requested.clone();
        let mut snapshot = Snapshot {
            phase: Phase::Running,
            source: Some(Source::Replay),
            configuration_state: Some(returned.clone()),
            ..Snapshot::default()
        };

        controller.sync(&snapshot);

        assert_eq!(controller.pending_request(), None);
        assert_eq!(controller.pending_for_ui(&snapshot), None);
        assert_eq!(
            controller.submitted_request(),
            Some(ConfigurationRequest::new(41, 7))
        );
        assert_eq!(controller.session.expected(), Some(&requested));
        assert_eq!(controller.applied().cloned(), Some(acknowledged.clone()));
        assert_eq!(controller.configuration(), Some(&requested));
        assert!(!controller.dirty());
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
        assert_eq!(controller.pending_request(), None);
        assert_eq!(
            controller.pending_for_ui(&snapshot),
            Some(ConfigurationRequest::new(41, 7))
        );
        assert_eq!(
            controller.submitted_request(),
            Some(ConfigurationRequest::new(41, 7))
        );
        assert_eq!(controller.applied().cloned(), Some(acknowledged.clone()));
        assert_eq!(controller.configuration(), Some(&requested));

        let mut edited_while_submitted = controller.clone();
        edited_while_submitted.stage(|settings| {
            settings.display_mode = wire::DisplayMode::Manual;
        });
        assert!(edited_while_submitted.dirty());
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
        assert_eq!(edited_while_submitted.pending_request(), None);
        assert_eq!(
            edited_while_submitted.submitted_request(),
            Some(ConfigurationRequest::new(41, 7))
        );
        let pending_error = edited_while_submitted
            .apply(&Supervisor::new(), &snapshot)
            .unwrap_err();
        assert!(pending_error.contains("Wait for the outstanding display submission status"));
        assert_eq!(
            edited_while_submitted.applied().cloned(),
            Some(acknowledged.clone())
        );

        let mut reverted_while_submitted = controller.clone();
        reverted_while_submitted.revert().unwrap();
        assert_eq!(
            reverted_while_submitted.configuration(),
            Some(&acknowledged)
        );
        assert!(reverted_while_submitted.dirty());

        returned.apply_status = wire::ApplyStatus::AppliedUnverified;
        returned.acknowledged_request_id = returned.request_id;
        snapshot.configuration_state = Some(returned);
        snapshot.pending_configuration_request = None;
        controller.sync(&snapshot);
        assert_eq!(controller.pending_request(), None);
        assert_eq!(controller.submitted_request(), None);
        assert_eq!(controller.applied().cloned(), Some(requested.clone()));
        assert_eq!(controller.configuration(), Some(&requested));
        assert!(!controller.dirty());

        for mut edited in [edited_while_submitted, reverted_while_submitted] {
            edited.sync(&snapshot);
            assert_eq!(edited.pending_request(), None);
            assert_eq!(edited.submitted_request(), None);
            assert_eq!(edited.applied().cloned(), Some(requested.clone()));
            assert_eq!(
                edited.configuration().unwrap().display_mode,
                wire::DisplayMode::Manual
            );
            assert!(edited.dirty());
        }
    }

    #[test]
    fn display_supersession_and_disconnect_preserve_requested_and_acknowledged_state() {
        let acknowledged = configuration::VisualizationSettings::default();
        let mut submitted = acknowledged.clone();
        submitted.display_mode = wire::DisplayMode::Automatic;
        let mut controller = DisplayControlsController::default();
        controller.rebase(42, submitted.clone(), Some(acknowledged.clone()));
        controller.stage_submitted_for_test(ConfigurationRequest::new(42, 6), submitted.clone());
        let mut newer = configuration_state(42, 7, 6, wire::ApplyStatus::Pending);
        newer.visualization = acknowledged.clone();
        let mut snapshot = Snapshot {
            phase: Phase::Running,
            source: Some(Source::Replay),
            configuration_state: Some(newer),
            pending_configuration_request: Some((42, 7)),
            ..Snapshot::default()
        };

        controller.sync(&snapshot);

        assert_eq!(
            controller.pending_request(),
            Some(ConfigurationRequest::new(42, 7))
        );
        assert_eq!(controller.submitted_request(), None);
        assert_eq!(
            controller.pending_for_ui(&snapshot),
            Some(ConfigurationRequest::new(42, 7))
        );
        assert_eq!(controller.configuration(), Some(&acknowledged));
        assert_eq!(controller.applied().cloned(), Some(acknowledged.clone()));
        assert!(
            controller
                .error()
                .unwrap()
                .contains("newer display request replaced")
        );

        let mut stale_return = configuration_state(42, 6, 6, wire::ApplyStatus::DriverCallReturned);
        stale_return.visualization = submitted;
        snapshot.configuration_state = Some(stale_return);
        controller.sync(&snapshot);
        assert_eq!(
            controller.pending_request(),
            Some(ConfigurationRequest::new(42, 7))
        );
        assert_eq!(controller.applied().cloned(), Some(acknowledged.clone()));
        assert_eq!(controller.configuration(), Some(&acknowledged));

        let disconnected = Snapshot {
            phase: Phase::Error,
            source: Some(Source::Replay),
            configuration_error: Some("replay closed".into()),
            ..Snapshot::default()
        };
        controller.sync(&disconnected);
        assert_eq!(controller.pending_request(), None);
        assert_eq!(controller.configuration(), Some(&acknowledged));
        assert_eq!(controller.applied().cloned(), Some(acknowledged));
        assert!(!controller.dirty());
        assert_eq!(controller.error(), Some("replay closed"));
    }

    #[test]
    fn driver_return_followed_by_rejection_retains_acknowledged_values_and_failed_draft() {
        for status in [wire::ApplyStatus::Failed, wire::ApplyStatus::Rejected] {
            let acknowledged = DeviceSensorConfiguration::default();
            let mut requested = acknowledged.clone();
            requested.enable_output = false;
            let mut controller = DeviceControlsController::default();
            controller.rebase(22, acknowledged.clone(), Some(acknowledged.clone()));
            controller.set_draft_for_test(requested.clone());
            controller.stage_pending_for_test(ConfigurationRequest::new(22, 2), requested.clone());

            let mut returned = configuration_state(22, 2, 1, wire::ApplyStatus::DriverCallReturned);
            returned.requested = requested.clone();
            let returned_snapshot = camera_request_snapshot(returned, acknowledged.clone(), None);
            controller.sync(&returned_snapshot);
            assert_eq!(controller.pending_request(), None);
            assert_eq!(
                controller.submitted_request(),
                Some(ConfigurationRequest::new(22, 2))
            );
            assert_eq!(controller.applied().cloned(), Some(acknowledged.clone()));

            let mut terminal = configuration_state(22, 2, 1, status);
            terminal.requested = requested.clone();
            terminal.error = Some(format!("{status:?} after driver return"));
            let error = terminal.error.clone();
            let mut terminal_snapshot =
                camera_request_snapshot(terminal, acknowledged.clone(), None);
            terminal_snapshot.configuration_error = error.clone();
            controller.sync(&terminal_snapshot);

            assert_eq!(controller.pending_request(), None);
            assert_eq!(controller.submitted_request(), None);
            assert_eq!(controller.applied().cloned(), Some(acknowledged));
            assert_eq!(controller.configuration(), Some(&requested));
            assert!(controller.dirty());
            assert_eq!(controller.error().map(str::to_owned), error);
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
        controller.set_draft_for_test(first_request.clone());
        controller.stage_pending_for_test(ConfigurationRequest::new(32, 4), first_request.clone());

        let mut stale_return = configuration_state(32, 3, 3, wire::ApplyStatus::DriverCallReturned);
        stale_return.requested = first_request.clone();
        let stale_snapshot =
            camera_request_snapshot(stale_return, acknowledged.clone(), Some((32, 4)));
        controller.sync(&stale_snapshot);
        assert_eq!(
            controller.pending_request(),
            Some(ConfigurationRequest::new(32, 4))
        );
        assert_eq!(controller.submitted_request(), None);
        assert_eq!(controller.applied().cloned(), Some(acknowledged.clone()));
        assert_eq!(controller.configuration(), Some(&first_request));

        let mut newer_state = configuration_state(32, 5, 0, wire::ApplyStatus::Pending);
        newer_state.requested = second_request.clone();
        let newer_snapshot =
            camera_request_snapshot(newer_state, acknowledged.clone(), Some((32, 5)));
        controller.sync(&newer_snapshot);
        assert_eq!(
            controller.pending_request(),
            Some(ConfigurationRequest::new(32, 5))
        );
        assert_eq!(controller.configuration(), Some(&second_request));
        assert!(
            controller
                .error()
                .unwrap()
                .contains("newer configuration request replaced")
        );

        let mut superseded_return =
            configuration_state(32, 4, 4, wire::ApplyStatus::DriverCallReturned);
        superseded_return.requested = first_request;
        let superseded_snapshot =
            camera_request_snapshot(superseded_return, acknowledged.clone(), Some((32, 5)));
        controller.sync(&superseded_snapshot);
        assert_eq!(
            controller.pending_request(),
            Some(ConfigurationRequest::new(32, 5))
        );
        assert_eq!(controller.submitted_request(), None);
        assert_eq!(controller.applied().cloned(), Some(acknowledged));
        assert_eq!(controller.configuration(), Some(&second_request));
    }

    #[test]
    fn disconnect_clears_unconfirmed_busy_state_and_retains_the_applied_baseline() {
        let acknowledged = DeviceSensorConfiguration::default();
        let mut requested = acknowledged.clone();
        requested.enable_output = false;
        let mut controller = DeviceControlsController::default();
        controller.rebase(33, acknowledged.clone(), Some(acknowledged.clone()));
        controller.set_draft_for_test(requested.clone());
        controller.stage_pending_for_test(ConfigurationRequest::new(33, 2), requested.clone());
        let snapshot = Snapshot {
            phase: Phase::Error,
            source: Some(Source::Camera),
            configuration_error: Some("camera disconnected".into()),
            ..Snapshot::default()
        };

        controller.sync(&snapshot);

        assert_eq!(controller.pending_request(), None);
        assert_eq!(controller.submitted_request(), None);
        assert_eq!(controller.applied().cloned(), Some(acknowledged));
        assert_eq!(controller.configuration(), Some(&requested));
        assert!(controller.dirty());
        assert_eq!(controller.error(), Some("camera disconnected"));
    }

    #[test]
    fn matching_failed_and_rejected_terminal_acks_clear_pending_and_allow_retry_or_revert() {
        for status in [wire::ApplyStatus::Failed, wire::ApplyStatus::Rejected] {
            let acknowledged = DeviceSensorConfiguration::default();
            let mut rejected_draft = acknowledged.clone();
            rejected_draft.enable_output = false;
            let mut controller = DeviceControlsController::default();
            controller.rebase(9, rejected_draft.clone(), Some(acknowledged.clone()));
            controller
                .stage_pending_for_test(ConfigurationRequest::new(9, 2), rejected_draft.clone());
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

            assert_eq!(controller.pending_request(), None);
            assert_eq!(controller.applied().cloned(), Some(acknowledged.clone()));
            assert_eq!(controller.configuration(), Some(&rejected_draft));
            assert!(controller.dirty());
            assert_eq!(
                controller.error().map(str::to_owned),
                snapshot.configuration_error
            );
            let retry = controller.apply(&Supervisor::new(), &snapshot).unwrap_err();
            assert!(retry.contains("physical camera controls require"));
            assert_eq!(controller.pending_request(), None);
            controller.revert().unwrap();
            assert_eq!(controller.configuration(), Some(&acknowledged));
            assert!(!controller.dirty());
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
        controller.stage_pending_for_test(ConfigurationRequest::new(12, 5), acknowledged.clone());
        let mut stale = configuration_state(12, 4, 4, wire::ApplyStatus::AppliedUnverified);
        stale.applied = Some(stale_shadow.clone());
        let mut snapshot = live_camera_snapshot(stale);
        snapshot.acknowledged_configuration = Some(stale_shadow);

        controller.sync(&snapshot);

        assert_eq!(
            controller.pending_request(),
            Some(ConfigurationRequest::new(12, 5))
        );
        assert_eq!(controller.applied().cloned(), Some(acknowledged));
        assert_eq!(controller.configuration(), Some(&draft));
        assert!(controller.dirty());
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
        assert!(controller.dirty());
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
            "UInt64(32768) · host transport default"
        );
    }

    #[test]
    fn generation_rebase_discards_dirty_draft_and_revert_uses_acknowledged_shadow() {
        let acknowledged = DeviceSensorConfiguration::default();
        let mut changed = acknowledged.clone();
        changed.enable_output = false;
        let mut controller = DeviceControlsController::default();
        controller.rebase(10, changed, Some(acknowledged.clone()));
        controller.rebase(
            11,
            DeviceSensorConfiguration::default(),
            Some(acknowledged.clone()),
        );
        assert_eq!(controller.generation(), Some(11));
        assert!(!controller.dirty());
        let mut edited = controller.configuration().unwrap().clone();
        edited.enable_output = false;
        controller.set_draft_for_test(edited);
        controller.revert().unwrap();
        assert_eq!(controller.configuration(), Some(&acknowledged));
        assert!(!controller.dirty());
    }

    #[test]
    fn settings_camera_controls_apply_path_reaches_the_real_supervisor_method() {
        let supervisor = Supervisor::new();
        let mut snapshot = Snapshot {
            source: Some(Source::Camera),
            phase: Phase::Running,
            camera_ready: true,
            diagnostics: Some(diagnostics_with_recording_phase(Some(
                wire::RecordingPhase::Idle,
            ))),
            ..Default::default()
        };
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
        controller.rebase(1, DeviceSensorConfiguration::default(), None);
        controller
            .update(|configuration| configuration.pixel_mask[0] = 1)
            .unwrap();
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

    fn hot_pixel_report(
        generation: u64,
        status: wire::HotPixelBaselineStatus,
        sampled_event_count: u64,
        median_rate_hz: f64,
        threshold_rate_hz: f64,
        candidates: Vec<HotPixelCandidateReport>,
        overflow_count: u32,
    ) -> HotPixelBaselineReport {
        hot_pixel_report_with_profile(
            native_stream_types::EVK4_HOT_PIXEL_PROFILE,
            generation,
            status,
            sampled_event_count,
            median_rate_hz,
            threshold_rate_hz,
            candidates,
            overflow_count,
        )
    }

    fn hot_pixel_report_with_profile(
        profile: HotPixelProfile,
        generation: u64,
        status: wire::HotPixelBaselineStatus,
        sampled_event_count: u64,
        median_rate_hz: f64,
        threshold_rate_hz: f64,
        candidates: Vec<HotPixelCandidateReport>,
        overflow_count: u32,
    ) -> HotPixelBaselineReport {
        HotPixelBaselineReport {
            status,
            generation,
            sensor_width: profile.mask.sensor_width,
            sensor_height: profile.mask.sensor_height,
            start_sensor_time_us: 1_000,
            end_sensor_time_us: 10_001_000,
            window_duration_us: 10_000_000,
            sampled_event_count,
            median_rate_hz,
            threshold_rate_hz,
            candidate_count: candidates.len() as u32,
            overflow_count,
            candidates,
            profile: HotPixelProfileState::Active(profile),
            pixel_mask: vec![0; profile.mask.word_count],
        }
    }

    fn hot_pixel_candidate(
        x: u16,
        y: u16,
        event_count: u64,
        rate_hz: f64,
    ) -> HotPixelCandidateReport {
        HotPixelCandidateReport {
            x,
            y,
            event_count,
            rate_hz,
        }
    }

    fn hot_pixel_ready_snapshot(report: HotPixelBaselineReport) -> Snapshot {
        let configuration = DeviceSensorConfiguration::default();
        let mut state = configuration_state(51, 2, 2, wire::ApplyStatus::AppliedUnverified);
        state.requested = configuration.clone();
        state.current = Some(configuration.clone());
        state.current_origin = wire::ValueOrigin::ApplicationShadow;
        state.applied = Some(configuration.clone());
        state.applied_origin = wire::ValueOrigin::ApplicationShadow;
        state.readback_mode = wire::ReadbackMode::ApplicationShadow;
        let mut snapshot = live_camera_snapshot(state);
        snapshot.device_capabilities =
            Some(configuration::evk4_device_capabilities("0.17.0", None).unwrap());
        snapshot.acknowledged_configuration = Some(configuration);
        snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(
            wire::RecordingPhase::Idle,
        )));
        snapshot.hot_pixel.lifecycle = HotPixelBaselineLifecycle::Completed {
            report: report.clone(),
        };
        snapshot.hot_pixel.next_generation = report.generation.saturating_add(1);
        snapshot.hot_pixel.latest_report = Some(report);
        snapshot
    }

    fn decode_hot_pixel_slot(words: &[u64], slot: usize, profile: PixelMaskProfile) -> u64 {
        profile.read_entry(words, slot).unwrap_or(0)
    }

    fn alternate_hot_pixel_profile() -> HotPixelProfile {
        HotPixelProfile {
            mask: PixelMaskProfile {
                sensor_width: 320,
                sensor_height: 240,
                maximum_entries: 32,
                code_bits: 17,
                word_count: 9,
                word_bits: 64,
                encoding: PixelMaskEncoding::RowMajorCode { index_offset: 1 },
            },
            detection: native_stream_types::HotPixelDetectionProfile {
                median_multiplier: 25,
                minimum_events: 2,
                candidate_limit: 5,
                baseline_window: Duration::from_secs(2),
            },
        }
    }

    #[test]
    fn hot_pixel_profile_labels_report_evk4_and_alternate_geometry_and_limits() {
        let evk4 = native_stream_types::EVK4_HOT_PIXEL_PROFILE;
        let evk4_copy = hot_pixel_profile_summary(evk4);
        assert!(evk4_copy.contains("1280 × 720"), "{evk4_copy}");
        assert!(evk4_copy.contains("64-entry"), "{evk4_copy}");
        assert!(evk4_copy.contains("21-word"), "{evk4_copy}");
        assert!(evk4_copy.contains("100 × median"), "{evk4_copy}");
        assert!(evk4_copy.contains("10 s baseline"), "{evk4_copy}");
        assert_eq!(hot_pixel_selection_limit(evk4), 64);

        let alternate = alternate_hot_pixel_profile();
        let alternate_copy = hot_pixel_profile_summary(alternate);
        assert!(alternate_copy.contains("320 × 240"), "{alternate_copy}");
        assert!(alternate_copy.contains("32-entry"), "{alternate_copy}");
        assert!(alternate_copy.contains("9-word"), "{alternate_copy}");
        assert!(alternate_copy.contains("25 × median"), "{alternate_copy}");
        assert!(alternate_copy.contains("2 s baseline"), "{alternate_copy}");
        assert_eq!(hot_pixel_selection_limit(alternate), 32);
    }

    #[test]
    fn hot_pixel_legacy_and_unsupported_profiles_are_refused_explicitly() {
        let mut legacy = hot_pixel_report(
            7,
            wire::HotPixelBaselineStatus::Completed,
            1_000,
            1.0,
            100.0,
            Vec::new(),
            0,
        );
        legacy.profile = HotPixelProfileState::Legacy;
        legacy.pixel_mask.clear();
        let HotPixelReportAssessment::Blocked { reason, .. } =
            hot_pixel_report_assessment(Some(&legacy), 7)
        else {
            panic!("legacy profile must be refused");
        };
        assert!(reason.contains("legacy"), "{reason}");

        let alternate = alternate_hot_pixel_profile();
        let mut unsupported = hot_pixel_report(
            7,
            wire::HotPixelBaselineStatus::Completed,
            1_000,
            1.0,
            100.0,
            Vec::new(),
            0,
        );
        unsupported.profile = HotPixelProfileState::Unsupported {
            mask: native_stream_types::PixelMaskProfile {
                encoding: PixelMaskEncoding::Unsupported,
                maximum_entries: 0,
                code_bits: 0,
                word_count: 0,
                word_bits: 0,
                ..alternate.mask
            },
            detection: alternate.detection,
        };
        unsupported.pixel_mask.clear();
        let HotPixelReportAssessment::Blocked { reason, .. } =
            hot_pixel_report_assessment(Some(&unsupported), 7)
        else {
            panic!("unsupported profile must be refused");
        };
        assert!(reason.contains("unsupported"), "{reason}");

        let mut snapshot = hot_pixel_ready_snapshot(hot_pixel_report(
            7,
            wire::HotPixelBaselineStatus::Completed,
            1_000,
            1.0,
            100.0,
            Vec::new(),
            0,
        ));
        snapshot.hot_pixel.latest_report = None;
        snapshot
            .device_capabilities
            .as_mut()
            .unwrap()
            .hot_pixel_profile = HotPixelProfileState::Legacy;
        assert!(
            hot_pixel_start_reason(&snapshot)
                .unwrap()
                .contains("legacy")
        );
        snapshot
            .device_capabilities
            .as_mut()
            .unwrap()
            .hot_pixel_profile = unsupported.profile;
        assert!(
            hot_pixel_start_reason(&snapshot)
                .unwrap()
                .contains("unsupported")
        );
    }

    #[test]
    fn hot_pixel_assessment_rejects_degenerate_and_flooded_baselines() {
        let candidate = hot_pixel_candidate(1167, 601, 900_000, 90_000.0);
        let healthy = hot_pixel_report(
            7,
            wire::HotPixelBaselineStatus::Completed,
            1_000_000,
            2.5,
            250.0,
            vec![candidate],
            0,
        );
        assert_eq!(
            hot_pixel_report_assessment(Some(&healthy), 7),
            HotPixelReportAssessment::Selectable
        );

        let empty = hot_pixel_report(
            7,
            wire::HotPixelBaselineStatus::Completed,
            0,
            0.0,
            0.0,
            Vec::new(),
            0,
        );
        let HotPixelReportAssessment::Blocked { reason, .. } =
            hot_pixel_report_assessment(Some(&empty), 7)
        else {
            panic!("empty baseline must be blocked");
        };
        assert!(reason.contains("no sensor events"));

        let zero_median = hot_pixel_report(
            7,
            wire::HotPixelBaselineStatus::Completed,
            12_000,
            0.0,
            0.0,
            vec![candidate],
            0,
        );
        let HotPixelReportAssessment::Blocked { reason, .. } =
            hot_pixel_report_assessment(Some(&zero_median), 7)
        else {
            panic!("zero median must be blocked");
        };
        assert!(reason.contains("median"));

        let flood = hot_pixel_report(
            7,
            wire::HotPixelBaselineStatus::Completed,
            1_000_000,
            2.5,
            250.0,
            vec![candidate],
            12_043,
        );
        let HotPixelReportAssessment::Blocked { reason, .. } =
            hot_pixel_report_assessment(Some(&flood), 7)
        else {
            panic!("candidate flood must be blocked");
        };
        assert!(reason.contains("beyond the 64 candidate slots"));
    }

    #[test]
    fn hot_pixel_assessment_shows_stale_cancelled_rejected_and_no_candidate_states() {
        let completed = hot_pixel_report(
            6,
            wire::HotPixelBaselineStatus::Completed,
            1_000,
            1.0,
            100.0,
            vec![hot_pixel_candidate(1, 1, 500, 50.0)],
            0,
        );
        assert_eq!(
            hot_pixel_report_assessment(Some(&completed), 7),
            HotPixelReportAssessment::Stale {
                report_generation: 6,
                requested_generation: 7
            }
        );
        let cancelled = hot_pixel_report(
            7,
            wire::HotPixelBaselineStatus::Cancelled,
            0,
            0.0,
            0.0,
            Vec::new(),
            0,
        );
        assert_eq!(
            hot_pixel_report_assessment(Some(&cancelled), 7),
            HotPixelReportAssessment::Cancelled { generation: 7 }
        );
        let rejected = hot_pixel_report(
            7,
            wire::HotPixelBaselineStatus::RejectedNotIdle,
            0,
            0.0,
            0.0,
            Vec::new(),
            0,
        );
        assert!(matches!(
            hot_pixel_report_assessment(Some(&rejected), 7),
            HotPixelReportAssessment::Rejected { .. }
        ));
        let no_candidates = hot_pixel_report(
            7,
            wire::HotPixelBaselineStatus::Completed,
            1_000,
            1.0,
            100.0,
            Vec::new(),
            0,
        );
        assert_eq!(
            hot_pixel_report_assessment(Some(&no_candidates), 7),
            HotPixelReportAssessment::NoCandidates
        );
    }

    #[test]
    fn hot_pixel_workflow_cancels_and_reports_when_the_source_is_no_longer_ready() {
        let report = hot_pixel_report(
            7,
            wire::HotPixelBaselineStatus::Running,
            0,
            0.0,
            0.0,
            Vec::new(),
            0,
        );
        let mut snapshot = hot_pixel_ready_snapshot(report);
        snapshot.phase = Phase::Stopping;
        snapshot.hot_pixel.lifecycle = HotPixelBaselineLifecycle::Running {
            generation: 7,
            stop_requested: false,
        };
        let supervisor = Supervisor::new();
        let receiver = supervisor.install_test_control_channel(snapshot.clone());
        let mut workflow = HotPixelBaselineWorkflow::default();

        workflow.sync(&snapshot, &supervisor);

        assert!(
            workflow.message.contains("generation 7 was cancelled"),
            "unexpected message: {}",
            workflow.message
        );
        assert!(
            workflow.message.contains("source stopped being ready"),
            "unexpected message: {}",
            workflow.message
        );
        let cancellation = supervisor.snapshot().hot_pixel.cancellation().unwrap();
        assert_eq!(cancellation.generation, 7);
        assert_eq!(
            cancellation.reason,
            HotPixelBaselineCancellationReason::SourceNotReady
        );
        let crate::process_supervisor::Control::HotPixelBaseline(packet, generation) =
            receiver.try_recv().unwrap()
        else {
            panic!("source loss did not issue a hot-pixel stop");
        };
        assert_eq!(generation, 7);
        let envelope = capture_protocol_core::decode_envelope(&packet).unwrap();
        assert_eq!(
            envelope.payload_as_command().unwrap().kind(),
            wire::CommandKind::StopHotPixelBaseline
        );
        let cancelled = supervisor.snapshot();
        assert_eq!(cancelled.hot_pixel.awaiting_generation(), None);
        assert_eq!(
            cancelled.hot_pixel.latest_report.as_ref().unwrap().status,
            wire::HotPixelBaselineStatus::Cancelled
        );
        assert_eq!(
            hot_pixel_report_assessment(
                cancelled.hot_pixel.latest_report.as_ref(),
                cancelled.hot_pixel.requested_generation()
            ),
            HotPixelReportAssessment::Cancelled { generation: 7 }
        );
    }

    #[test]
    fn hot_pixel_mask_words_pack_evk4_codes_and_tail_slot_from_the_profile() {
        let profile = native_stream_types::EVK4_HOT_PIXEL_PROFILE;
        let first = hot_pixel_candidate(1167, 601, 10, 1.0);
        let second = hot_pixel_candidate(0, 0, 9, 1.0);
        let third = hot_pixel_candidate(1279, 719, 8, 1.0);
        let words = hot_pixel_mask_words(&[&first, &second, &third], profile).unwrap();
        assert_eq!(words.len(), profile.mask.word_count);
        assert_eq!(decode_hot_pixel_slot(&words, 0, profile.mask), 770_448);
        assert_eq!(decode_hot_pixel_slot(&words, 1, profile.mask), 1);
        assert_eq!(
            decode_hot_pixel_slot(&words, 2, profile.mask),
            719 * 1280 + 1279 + 1
        );
        for slot in 3..profile.mask.maximum_entries {
            assert_eq!(
                decode_hot_pixel_slot(&words, slot, profile.mask),
                0,
                "slot {slot}"
            );
        }

        let candidates = (0_u16..64)
            .map(|index| hot_pixel_candidate(index, 0, 1, 1.0))
            .collect::<Vec<_>>();
        let selected = candidates.iter().collect::<Vec<_>>();
        let words = hot_pixel_mask_words(&selected, profile).unwrap();
        assert_eq!(decode_hot_pixel_slot(&words, 63, profile.mask), 64);

        let duplicate = hot_pixel_candidate(1167, 601, 10, 1.0);
        assert!(hot_pixel_mask_words(&[&first, &duplicate], profile).is_err());
        let outside = hot_pixel_candidate(1280, 0, 10, 1.0);
        assert!(hot_pixel_mask_words(&[&outside], profile).is_err());
        assert!(hot_pixel_mask_words(&[], profile).is_err());
    }

    #[test]
    fn hot_pixel_mask_words_follow_the_alternate_profile_and_reject_a_profile_sized_overflow() {
        let profile = alternate_hot_pixel_profile();
        let corner = hot_pixel_candidate(319, 239, 10, 1.0);
        let words = hot_pixel_mask_words(&[&corner], profile).unwrap();
        assert_eq!(words.len(), profile.mask.word_count);
        assert_eq!(decode_hot_pixel_slot(&words, 0, profile.mask), 76_800);

        let candidates = (0_u16..=32)
            .map(|index| hot_pixel_candidate(index, 0, 1, 1.0))
            .collect::<Vec<_>>();
        let selected = candidates.iter().collect::<Vec<_>>();
        let overflow = hot_pixel_mask_words(&selected, profile).unwrap_err();
        assert!(
            overflow.contains("32-slot mask"),
            "unexpected overflow error: {overflow}"
        );
        assert_eq!(hot_pixel_selection_limit(profile), 32);

        let mut workflow = HotPixelBaselineWorkflow {
            profile: Some(profile),
            ..HotPixelBaselineWorkflow::default()
        };
        for index in 0_u16..=32 {
            workflow.toggle_candidate(index, 0);
        }
        assert_eq!(workflow.selection.len(), 32);
    }

    #[test]
    fn hot_pixel_apply_requires_selection_review_and_an_idle_camera() {
        let candidate = hot_pixel_candidate(1167, 601, 900_000, 90_000.0);
        let report = hot_pixel_report(
            7,
            wire::HotPixelBaselineStatus::Completed,
            1_000_000,
            2.5,
            250.0,
            vec![candidate],
            0,
        );
        let snapshot = hot_pixel_ready_snapshot(report.clone());
        let configuration = DeviceSensorConfiguration::default();
        let mut controller = DeviceControlsController::default();
        controller.rebase(51, configuration.clone(), Some(configuration));
        let assessment = hot_pixel_report_assessment(Some(&report), 7);
        let mut selection = BTreeSet::new();
        assert!(
            hot_pixel_apply_reason(
                &snapshot,
                &controller,
                HotPixelReview::Confirmed,
                &selection,
                &assessment
            )
            .unwrap()
            .contains("Select at least one")
        );
        selection.insert((1167, 601));
        assert!(
            hot_pixel_apply_reason(
                &snapshot,
                &controller,
                HotPixelReview::Pending,
                &selection,
                &assessment
            )
            .unwrap()
            .contains("Confirm")
        );
        assert_eq!(
            hot_pixel_apply_reason(
                &snapshot,
                &controller,
                HotPixelReview::Confirmed,
                &selection,
                &assessment
            ),
            None
        );

        let mut recording = snapshot.clone();
        recording.diagnostics = Some(diagnostics_with_recording_phase(Some(
            wire::RecordingPhase::Recording,
        )));
        assert!(
            hot_pixel_apply_reason(
                &recording,
                &controller,
                HotPixelReview::Confirmed,
                &selection,
                &assessment
            )
            .unwrap()
            .contains("Stop recording")
        );

        controller.update(|draft| draft.biases.diff_on = 9).unwrap();
        assert!(
            hot_pixel_apply_reason(
                &snapshot,
                &controller,
                HotPixelReview::Confirmed,
                &selection,
                &assessment
            )
            .unwrap()
            .contains("other staged")
        );

        let stale = hot_pixel_report_assessment(Some(&report), 8);
        assert!(
            hot_pixel_apply_reason(
                &snapshot,
                &controller,
                HotPixelReview::Confirmed,
                &selection,
                &stale
            )
            .unwrap()
            .contains("stale")
        );

        let mut measuring = snapshot.clone();
        measuring.hot_pixel.lifecycle = HotPixelBaselineLifecycle::Running {
            generation: 7,
            stop_requested: false,
        };
        assert!(!writes_allowed(&measuring));
        assert!(
            sensor_write_lock_reason(&measuring)
                .unwrap()
                .contains("hot-pixel baseline")
        );
        assert!(hot_pixel_start_reason(&measuring).is_none());

        let mut pending = snapshot.clone();
        pending.pending_configuration_request = Some((51, 3));
        assert!(
            hot_pixel_start_reason(&pending)
                .unwrap()
                .contains("pending camera configuration")
        );
    }

    #[test]
    fn hot_pixel_review_resets_whenever_the_selection_or_report_changes() {
        let mut workflow = HotPixelBaselineWorkflow {
            profile: Some(native_stream_types::EVK4_HOT_PIXEL_PROFILE),
            ..HotPixelBaselineWorkflow::default()
        };
        assert_eq!(workflow.review, HotPixelReview::Pending);
        workflow.review.toggle();
        assert_eq!(workflow.review, HotPixelReview::Confirmed);
        workflow.toggle_candidate(1167, 601);
        assert_eq!(workflow.review, HotPixelReview::Pending);
        workflow.review.toggle();
        workflow.clear_selection();
        assert_eq!(workflow.review, HotPixelReview::Pending);
        assert!(workflow.selection.is_empty());
    }

    #[gpui::test]
    async fn mounted_hot_pixel_check_starts_and_stops_a_bounded_idle_baseline(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let supervisor = Supervisor::new();
        let receiver = supervisor.install_test_control_channel(Snapshot {
            phase: Phase::Running,
            source: Some(Source::Camera),
            camera_ready: true,
            device_capabilities: Some(
                configuration::evk4_device_capabilities("0.17.0", None).unwrap(),
            ),
            diagnostics: Some(diagnostics_with_recording_phase(Some(
                wire::RecordingPhase::Idle,
            ))),
            ..Snapshot::default()
        });
        let (view, window_cx) =
            cx.add_window_view(move |window, cx| DeviceControlsWindow::new(supervisor, window, cx));
        window_cx.update(|window, app| window.draw(app).clear(app));
        view.update(window_cx, |view, cx| {
            view.start_hot_pixel_baseline(cx);
        });
        let crate::process_supervisor::Control::HotPixelBaseline(packet, generation) =
            receiver.try_recv().unwrap()
        else {
            panic!("camera controls did not route the hot-pixel start command");
        };
        assert_eq!(generation, 1);
        let envelope = capture_protocol_core::decode_envelope(&packet).unwrap();
        assert_eq!(
            envelope.payload_as_command().unwrap().kind(),
            wire::CommandKind::StartHotPixelBaseline
        );
        let snapshot = view.read_with(window_cx, |view, _| view.supervisor.snapshot());
        assert_eq!(snapshot.hot_pixel.awaiting_generation(), Some(1));
        let message = view.read_with(window_cx, |view, _| view.message.clone());
        assert!(
            message.contains("Measuring for up to 10 s"),
            "unexpected message: {message}"
        );

        view.update(window_cx, |view, cx| {
            view.stop_hot_pixel_baseline(cx);
        });
        let crate::process_supervisor::Control::HotPixelBaseline(packet, generation) =
            receiver.try_recv().unwrap()
        else {
            panic!("camera controls did not route the hot-pixel stop command");
        };
        assert_eq!(generation, 1);
        let envelope = capture_protocol_core::decode_envelope(&packet).unwrap();
        assert_eq!(
            envelope.payload_as_command().unwrap().kind(),
            wire::CommandKind::StopHotPixelBaseline
        );
    }

    #[gpui::test]
    async fn mounted_hot_pixel_apply_submits_only_selected_slots_through_the_configuration_request(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let supervisor = Supervisor::new();
        let report = hot_pixel_report(
            9,
            wire::HotPixelBaselineStatus::Completed,
            10_000,
            1.0,
            100.0,
            vec![
                hot_pixel_candidate(1167, 601, 9_000, 900.0),
                hot_pixel_candidate(10, 20, 500, 50.0),
            ],
            0,
        );
        let receiver = supervisor.install_test_control_channel(hot_pixel_ready_snapshot(report));
        let (view, window_cx) =
            cx.add_window_view(move |window, cx| DeviceControlsWindow::new(supervisor, window, cx));
        window_cx.update(|window, app| window.draw(app).clear(app));
        view.update(window_cx, |view, cx| {
            view.hot_pixel.selection.insert((1167, 601));
            view.hot_pixel.review = HotPixelReview::Confirmed;
            view.apply_hot_pixel_mask(cx);
        });
        let crate::process_supervisor::Control::Configuration(packet, generation, request_id) =
            receiver.try_recv().unwrap()
        else {
            panic!("hot-pixel apply did not use the camera configuration request route");
        };
        assert_eq!((generation, request_id), (51, 3));
        let decoded =
            configuration::decode_configuration_state(&packet, Some(51), Some(2), None).unwrap();
        let profile = native_stream_types::EVK4_HOT_PIXEL_PROFILE;
        let mut expected = vec![0_u64; profile.mask.word_count];
        profile
            .mask
            .place_pixel(&mut expected, 0, 1167, 601)
            .unwrap();
        assert_eq!(decoded.requested.pixel_mask, expected);
        let message = view.read_with(window_cx, |view, _| view.message.clone());
        assert!(
            message.contains("Submitted request 3 with 1 selected hot-pixel slot(s)"),
            "unexpected message: {message}"
        );
    }

    fn layout_snapshot(recording: wire::RecordingPhase) -> Snapshot {
        let configuration = DeviceSensorConfiguration {
            x_mask: vec![u64::MAX; 20],
            y_mask: {
                let mut mask = vec![u64::MAX; 12];
                mask[11] = 0xFFFF;
                mask
            },
            pixel_mask: vec![0; 21],
            ..DeviceSensorConfiguration::default()
        };
        let mut state = configuration_state(91, 2, 1, wire::ApplyStatus::AppliedUnverified);
        state.requested = configuration.clone();
        state.current = Some(configuration.clone());
        state.current_origin = wire::ValueOrigin::ApplicationShadow;
        state.applied = Some(configuration.clone());
        state.applied_origin = wire::ValueOrigin::ApplicationShadow;
        state.readback_mode = wire::ReadbackMode::ApplicationShadow;
        let mut snapshot = live_camera_snapshot(state);
        snapshot.device_capabilities =
            Some(configuration::evk4_device_capabilities("0.17.0", None).unwrap());
        snapshot.acknowledged_configuration = Some(configuration);
        snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(recording)));
        snapshot
    }

    #[gpui::test]
    async fn mounted_long_mask_vectors_copy_exactly(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let snapshot = layout_snapshot(wire::RecordingPhase::Idle);
        let supervisor = Supervisor::new();
        let _receiver = supervisor.install_test_control_channel(snapshot);
        let (view, window_cx) =
            cx.add_window_view(move |window, cx| DeviceControlsWindow::new(supervisor, window, cx));
        window_cx.run_until_parked();
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.update(|_, cx| {
            view.update(cx, |view, cx| view.copy_mask(EditTarget::XMask, cx));
        });
        let copied = window_cx.update(|_, app| app.read_from_clipboard().unwrap().text().unwrap());
        assert_eq!(copied, join_mask_words(&[u64::MAX; 20]));
        assert_eq!(copied.matches(',').count(), 19);
    }

    #[test]
    fn footer_availability_reports_actionable_reasons_and_matches_controller_gates() {
        let configuration = DeviceSensorConfiguration::default();
        let mut state = configuration_state(12, 2, 1, wire::ApplyStatus::AppliedUnverified);
        state.requested = configuration.clone();
        state.current = Some(configuration.clone());
        state.current_origin = wire::ValueOrigin::ApplicationShadow;
        state.applied = Some(configuration.clone());
        state.applied_origin = wire::ValueOrigin::ApplicationShadow;
        let mut snapshot = live_camera_snapshot(state);
        snapshot.device_capabilities =
            Some(configuration::evk4_device_capabilities("0.17.0", None).unwrap());
        snapshot.acknowledged_configuration = Some(configuration.clone());
        snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(
            wire::RecordingPhase::Idle,
        )));
        let mut controller = DeviceControlsController::default();
        controller.rebase(12, configuration.clone(), Some(configuration.clone()));
        let (apply, revert) = sensor_action_availability(&snapshot, &controller);
        assert!(!apply.enabled);
        assert!(
            apply
                .reason
                .as_deref()
                .unwrap()
                .contains("No draft changes")
        );
        assert!(!revert.enabled);
        assert!(
            revert
                .reason
                .as_deref()
                .unwrap()
                .contains("already matches")
        );

        controller.update(|draft| draft.biases.diff_on = 9).unwrap();
        let (apply, revert) = sensor_action_availability(&snapshot, &controller);
        assert!(apply.enabled && apply.reason.is_none());
        assert!(revert.enabled && revert.reason.is_none());

        snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(
            wire::RecordingPhase::Recording,
        )));
        let (apply, revert) = sensor_action_availability(&snapshot, &controller);
        assert!(!apply.enabled && !revert.enabled);
        assert!(apply.reason.as_deref().unwrap().contains("Stop recording"));
        assert_eq!(apply.reason, revert.reason);
        assert!(
            sensor_write_lock_reason(&snapshot)
                .unwrap()
                .contains("Stop recording")
        );

        snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(
            wire::RecordingPhase::Idle,
        )));
        snapshot.source = Some(Source::Replay);
        assert!(
            sensor_write_lock_reason(&snapshot)
                .unwrap()
                .contains("replay")
        );
        snapshot.source = Some(Source::Synthetic);
        assert!(
            sensor_write_lock_reason(&snapshot)
                .unwrap()
                .contains("synthetic")
        );
        snapshot.source = Some(Source::Camera);
        snapshot.phase = Phase::Starting;
        assert!(
            sensor_write_lock_reason(&snapshot)
                .unwrap()
                .contains("finish connecting")
        );
        snapshot.phase = Phase::Running;
        snapshot.diagnostics = None;
        assert!(
            sensor_write_lock_reason(&snapshot)
                .unwrap()
                .contains("confirmed idle")
        );
    }

    #[test]
    fn controls_header_names_sensor_display_and_hot_pixel_scope_without_a_model_claim() {
        let copy = controls_scope_copy();
        assert!(copy.contains("Sensor"));
        assert!(copy.contains("display"));
        assert!(copy.contains("hot-pixel"));
        assert!(!copy.contains("EVK4"));
        assert!(!copy.contains("settings only"));
    }

    #[test]
    fn configuration_session_owns_the_applied_baseline_and_error_precedence() {
        let acknowledged = DeviceSensorConfiguration::default();
        let mut requested = acknowledged.clone();
        requested.enable_output = false;
        let mut controller = DeviceControlsController::default();
        assert_eq!(controller.generation(), None);
        assert!(controller.applied().is_none());
        assert!(controller.configuration().is_none());
        assert!(!controller.dirty());

        controller.rebase(7, acknowledged.clone(), None);
        assert_eq!(controller.generation(), Some(7));
        assert_eq!(controller.configuration(), Some(&acknowledged));
        assert!(controller.applied().is_none());
        assert!(!controller.dirty());
        assert!(
            controller
                .revert()
                .unwrap_err()
                .contains("No confirmed configuration")
        );

        controller.set_draft_for_test(requested.clone());
        assert!(controller.dirty());
        controller.rebase(7, acknowledged.clone(), Some(acknowledged.clone()));
        assert_eq!(controller.applied(), Some(&acknowledged));
        assert!(!controller.dirty());
        controller.set_draft_for_test(requested.clone());
        assert!(controller.dirty());
        controller.revert().unwrap();
        assert_eq!(controller.configuration(), Some(&acknowledged));
        assert!(!controller.dirty());

        let request = ConfigurationRequest::new(7, 2);
        controller.set_draft_for_test(requested.clone());
        controller.stage_pending_for_test(request, requested.clone());
        assert_eq!(controller.pending_request(), Some(request));
        assert_eq!(controller.submitted_request(), None);
        assert_eq!(controller.session.expected(), Some(&requested));
        assert_eq!(controller.session.request(), Some(request));
        controller.stage_submitted_for_test(request, requested.clone());
        assert_eq!(controller.pending_request(), None);
        assert_eq!(controller.submitted_request(), Some(request));

        controller.sync_without_camera_configuration(&Snapshot {
            configuration_error: Some("camera disconnected".into()),
            ..Snapshot::default()
        });
        assert_eq!(controller.pending_request(), None);
        assert_eq!(controller.submitted_request(), None);
        assert_eq!(controller.failed_request(), Some(request));
        assert_eq!(
            controller.error(),
            Some(
                "Camera session ended while a submitted configuration remained unverified; the last acknowledged configuration is retained."
            )
        );
        assert_eq!(controller.applied(), Some(&acknowledged));
        assert_eq!(controller.configuration(), Some(&requested));
        assert!(controller.dirty());

        controller.session.set_notice(Some("newer notice".into()));
        assert_eq!(
            controller.error(),
            Some(
                "Camera session ended while a submitted configuration remained unverified; the last acknowledged configuration is retained."
            )
        );
    }

    #[test]
    fn configuration_request_phase_switches_from_pending_to_submitted_without_overlap() {
        let acknowledged = DeviceSensorConfiguration::default();
        let mut controller = DeviceControlsController::default();
        controller.rebase(60, acknowledged.clone(), Some(acknowledged.clone()));
        controller.stage_pending_for_test(ConfigurationRequest::new(60, 2), acknowledged.clone());
        assert_eq!(
            controller.pending_request(),
            Some(ConfigurationRequest::new(60, 2))
        );
        assert_eq!(controller.submitted_request(), None);

        controller.stage_submitted_for_test(ConfigurationRequest::new(60, 2), acknowledged.clone());
        assert_eq!(controller.pending_request(), None);
        assert_eq!(
            controller.submitted_request(),
            Some(ConfigurationRequest::new(60, 2))
        );

        let mut requested = acknowledged.clone();
        requested.enable_output = false;
        let mut newer = configuration_state(60, 3, 2, wire::ApplyStatus::Pending);
        newer.requested = requested.clone();
        let snapshot = camera_request_snapshot(newer, acknowledged, Some((60, 3)));
        controller.sync(&snapshot);

        assert_eq!(
            controller.pending_request(),
            Some(ConfigurationRequest::new(60, 3))
        );
        assert_eq!(controller.submitted_request(), None);
        assert!(
            !(controller.pending_request().is_some() && controller.submitted_request().is_some())
        );
        assert_eq!(controller.configuration(), Some(&requested));
    }

    #[test]
    fn camera_disconnect_then_reconnect_rebases_the_failed_request_and_preserves_recovery() {
        let acknowledged = DeviceSensorConfiguration::default();
        let mut requested = acknowledged.clone();
        requested.enable_output = false;
        let mut controller = DeviceControlsController::default();
        controller.rebase(63, acknowledged.clone(), Some(acknowledged.clone()));
        controller.set_draft_for_test(requested.clone());
        controller.stage_pending_for_test(ConfigurationRequest::new(63, 2), requested.clone());

        let disconnected = Snapshot {
            phase: Phase::Error,
            source: Some(Source::Camera),
            configuration_error: Some("camera disconnected".into()),
            ..Snapshot::default()
        };
        controller.sync(&disconnected);

        assert_eq!(controller.pending_request(), None);
        assert_eq!(controller.submitted_request(), None);
        assert!(matches!(
            controller.session,
            ConfigurationSession::Ready {
                request: ConfigurationRequestPhase::Failed { .. },
                ..
            }
        ));
        assert_eq!(
            controller.failed_request(),
            Some(ConfigurationRequest::new(63, 2))
        );
        assert_eq!(controller.error(), Some("camera disconnected"));
        assert!(controller.dirty());

        let mut fresh_state = configuration_state(64, 1, 1, wire::ApplyStatus::AppliedUnverified);
        fresh_state.current = Some(acknowledged.clone());
        fresh_state.current_origin = wire::ValueOrigin::ApplicationShadow;
        fresh_state.applied = Some(acknowledged.clone());
        fresh_state.applied_origin = wire::ValueOrigin::ApplicationShadow;
        let fresh = camera_request_snapshot(fresh_state, acknowledged.clone(), None);
        controller.sync(&fresh);

        assert_eq!(controller.generation(), Some(64));
        assert_eq!(controller.pending_request(), None);
        assert_eq!(controller.submitted_request(), None);
        assert_eq!(controller.configuration(), Some(&acknowledged));
        assert_eq!(controller.error(), None);
        assert!(!controller.dirty());
        controller
            .update(|configuration| configuration.enable_output = false)
            .unwrap();
        assert!(controller.may_apply_live(&fresh));
    }
}

#[cfg(test)]
mod event_subscription_tests {
    use super::{Snapshot, SnapshotSubscription, Supervisor, open_window_task};
    use crate::process_supervisor::Launch;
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
        let window = cx
            .update(|app| open_window_task(supervisor.clone(), app))
            .await
            .unwrap();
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
        let fixture = std::env::var_os("PROPHESEE_SOURCE_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")))
            .join("target")
            .join("debug")
            .join("supervisor_fixture");
        supervisor
            .start(Launch {
                program: fixture,
                args: vec![
                    "--completed-worker".into(),
                    "--ready".into(),
                    READY_MARKER.into(),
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
