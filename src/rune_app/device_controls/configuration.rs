use capture_protocol_core::{
    Source,
    configuration::{
        self, BiasField, BiasWritability, DeviceSensorConfiguration, Evk4DeviceCapabilities,
        RateLimiter, VisualizationSettings,
    },
    wire,
};

use super::{
    error::DeviceControlsError,
    hot_pixel::HotPixelMaskApplication,
    observation::{
        ConfigurationProvenanceView, ConfigurationRequest, DeviceObservation, MaskKind,
        WriteAccess, bias_bounds, descriptor_live_writable, has_driver_default,
        native_reopen_profile_available, raw_threshold_descriptor, set_open_time_fields,
        writes_allowed,
    },
    presets::SensorPreset,
};

#[derive(Clone, Debug, PartialEq)]
pub enum AppliedConfiguration<C> {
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

#[derive(Clone, Debug, PartialEq)]
pub enum ConfigurationRequestPhase<C> {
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

impl<C> Default for ConfigurationRequestPhase<C> {
    fn default() -> Self {
        Self::Idle
    }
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

#[derive(Clone, Debug)]
pub enum ConfigurationSession<C> {
    Unavailable,
    Ready {
        generation: u64,
        applied: AppliedConfiguration<C>,
        draft: C,
        request: ConfigurationRequestPhase<C>,
        notice: Option<String>,
    },
}

impl<C> Default for ConfigurationSession<C> {
    fn default() -> Self {
        Self::Unavailable
    }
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

    pub(crate) fn request(&self) -> Option<ConfigurationRequest> {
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

    pub(crate) fn expected(&self) -> Option<&C> {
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

    pub(crate) fn set_draft(&mut self, draft: C) {
        if let Self::Ready { draft: current, .. } = self {
            *current = draft;
        }
    }

    pub(crate) fn set_notice(&mut self, notice: Option<String>) {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CorrelationKind {
    Sensor,
    Display,
}

struct CorrelationSnapshot<'a, C> {
    kind: CorrelationKind,
    identity: ConfigurationRequest,
    requested: &'a C,
    pending_from_snapshot: Option<ConfigurationRequest>,
    acknowledged: Option<&'a C>,
    apply_status: wire::ApplyStatus,
    request_id: u64,
    acknowledged_request_id: u64,
    state_error: Option<&'a str>,
    configuration_error: Option<&'a str>,
    submission_returned: bool,
    accepted_terminal: bool,
    session_active: bool,
    superseded_message: &'static str,
    rejected_message: &'static str,
    pending_ended_message: &'static str,
}

fn correlate_configuration_snapshot<C: Clone + PartialEq>(
    session: &mut ConfigurationSession<C>,
    observation: CorrelationSnapshot<'_, C>,
) {
    let active_request = session.request();
    let incoming_request = observation.pending_from_snapshot.or_else(|| {
        active_request
            .filter(|previous| {
                previous.session_generation == observation.identity.session_generation
                    && previous.request_id < observation.request_id
            })
            .map(|_| observation.identity)
    });
    if let Some(request) = incoming_request
        && request == observation.identity
        && active_request != Some(request)
    {
        if active_request.is_some_and(|previous| previous != request) {
            let previous_configuration = session.expected().cloned();
            session.set_error(observation.superseded_message.to_owned());
            if session.draft() == previous_configuration.as_ref() {
                session.set_draft(observation.requested.clone());
            }
        }
        session.begin(request, observation.requested.clone());
    }
    let newer_local_request = session
        .request()
        .is_some_and(|request| request != observation.identity);
    let newer_snapshot_request = observation
        .pending_from_snapshot
        .is_some_and(|request| request != observation.identity);
    if !newer_local_request && !newer_snapshot_request {
        let submission_eligible = observation.submission_returned
            && observation.request_id != 0
            && observation.acknowledged_request_id <= observation.request_id
            && match observation.kind {
                CorrelationKind::Sensor => {
                    session.request() == Some(observation.identity) || session.request().is_none()
                }
                CorrelationKind::Display => session.pending() == Some(observation.identity),
            };
        if submission_eligible {
            let submitted = session
                .expected()
                .cloned()
                .unwrap_or_else(|| observation.requested.clone());
            session.submit(observation.identity, submitted);
            session.set_notice(None);
        } else if observation.accepted_terminal
            && observation.request_id != 0
            && observation.acknowledged_request_id == observation.request_id
            && observation.acknowledged.is_some()
        {
            let was_dirty = session.dirty();
            if let Some(acknowledged) = observation.acknowledged.cloned() {
                let requested = session
                    .acknowledge(acknowledged.clone())
                    .or_else(|| Some(observation.requested.clone()));
                if requested
                    .as_ref()
                    .is_some_and(|requested| session.draft() == Some(requested))
                    || !was_dirty
                {
                    session.set_draft(acknowledged);
                }
            }
        } else if matches!(
            observation.apply_status,
            wire::ApplyStatus::Failed | wire::ApplyStatus::Rejected
        ) && observation.acknowledged_request_id <= observation.request_id
            && (session.request() == Some(observation.identity) || session.request().is_none())
        {
            let error = observation
                .state_error
                .or(observation.configuration_error)
                .unwrap_or(observation.rejected_message)
                .to_owned();
            session.fail(observation.identity, error);
        } else if observation.apply_status == wire::ApplyStatus::Pending
            && session.pending() == Some(observation.identity)
            && observation.pending_from_snapshot != Some(observation.identity)
            && let Some(configuration_error) = observation.configuration_error
        {
            session.fail(observation.identity, configuration_error.to_owned());
        }
    }
    if session.pending().is_some()
        && !observation.session_active
        && let Some(pending) = session.pending()
    {
        session.fail(
            pending,
            observation
                .configuration_error
                .unwrap_or(observation.pending_ended_message)
                .to_owned(),
        );
    }
    if let Some(error) = observation.configuration_error {
        session.set_error(error.to_owned());
    }
    if !session.dirty()
        && session.request().is_none()
        && let Some(acknowledged) = observation.acknowledged
    {
        session.confirm_applied(acknowledged.clone());
        session.set_draft(acknowledged.clone());
    }
}

#[derive(Clone, Debug)]
pub struct ConfigurationControls<C> {
    pub(crate) session: ConfigurationSession<C>,
}

impl<C> Default for ConfigurationControls<C> {
    fn default() -> Self {
        Self {
            session: ConfigurationSession::Unavailable,
        }
    }
}

impl<C: Clone + PartialEq> ConfigurationControls<C> {
    pub fn dirty(&self) -> bool {
        self.session.dirty()
    }

    pub fn generation(&self) -> Option<u64> {
        self.session.generation()
    }

    pub fn applied(&self) -> Option<&C> {
        self.session.applied()
    }

    pub fn configuration(&self) -> Option<&C> {
        self.session.draft()
    }

    pub fn error(&self) -> Option<&str> {
        self.session.error()
    }

    pub fn set_error(&mut self, error: String) {
        self.session.set_error(error);
    }

    pub fn pending_request(&self) -> Option<ConfigurationRequest> {
        self.session.pending()
    }

    pub fn failed_request(&self) -> Option<ConfigurationRequest> {
        self.session.failed()
    }

    pub fn submitted_request(&self) -> Option<ConfigurationRequest> {
        self.session.submitted()
    }

    pub fn active_request(&self) -> Option<ConfigurationRequest> {
        self.session.request()
    }

    pub fn pending_for_ui(&self, observation: &DeviceObservation) -> Option<ConfigurationRequest> {
        self.session.pending().or_else(|| {
            observation.pending_configuration_request.map(|pending| {
                ConfigurationRequest::new(pending.session_generation, pending.request_id)
            })
        })
    }

    pub fn clear(&mut self) {
        self.session = ConfigurationSession::Unavailable;
    }

    pub fn rebase(&mut self, generation: u64, configuration: C, acknowledged: Option<C>) {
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

    pub fn begin_request(&mut self, request: ConfigurationRequest, configuration: C) {
        self.session.begin(request, configuration);
        self.session.set_notice(None);
    }

    fn submitted_result_matches(
        &self,
        observation: &DeviceObservation,
        result_returned: impl Fn(&configuration::ConfigurationState) -> bool,
    ) -> bool {
        let Some(request) = self.session.submitted() else {
            return true;
        };
        observation
            .configuration_state
            .as_ref()
            .is_some_and(|state| {
                state.session_generation == request.session_generation
                    && state.request_id == request.request_id
                    && state.request_id != 0
                    && state.acknowledged_request_id <= state.request_id
                    && result_returned(state)
            })
    }
}

pub fn sensor_submission_returned(state: &configuration::ConfigurationState) -> bool {
    state.apply_status == wire::ApplyStatus::DriverCallReturned
        || (state.apply_status == wire::ApplyStatus::AppliedUnverified
            && state.acknowledged_request_id == state.request_id
            && state.applied.as_ref() != Some(&state.requested))
}

#[derive(Clone, Debug, PartialEq)]
pub struct PresetDraftCheckpoint {
    pub session_generation: u64,
    pub request_id: u64,
    pub draft: DeviceSensorConfiguration,
}

#[derive(Clone, Debug)]
pub struct PreparedConfigurationRequest {
    pub state: Box<configuration::ConfigurationState>,
    pub expected: ConfigurationRequest,
    pub requested: DeviceSensorConfiguration,
}

#[derive(Clone, Debug)]
pub enum PreparedConfigurationAction {
    Sensor(PreparedConfigurationRequest),
    HotPixelMask {
        request: PreparedConfigurationRequest,
        application: HotPixelMaskApplication,
    },
    Reopen(PreparedConfigurationRequest),
}

#[derive(Clone, Debug, Default)]
pub struct SensorConfigurationController {
    controls: ConfigurationControls<DeviceSensorConfiguration>,
    provenance: ConfigurationProvenanceView,
    fenced_request: Option<ConfigurationRequest>,
}

impl SensorConfigurationController {
    pub fn generation(&self) -> Option<u64> {
        self.controls.generation()
    }

    pub fn dirty(&self) -> bool {
        self.controls.dirty()
    }

    pub fn configuration(&self) -> Option<&DeviceSensorConfiguration> {
        self.controls.configuration()
    }

    pub fn applied(&self) -> Option<&DeviceSensorConfiguration> {
        self.controls.applied()
    }

    pub fn error(&self) -> Option<&str> {
        self.controls.error()
    }

    pub fn set_error(&mut self, error: String) {
        self.controls.set_error(error);
    }

    pub fn pending_request(&self) -> Option<ConfigurationRequest> {
        self.controls.pending_request()
    }

    pub fn failed_request(&self) -> Option<ConfigurationRequest> {
        self.controls.failed_request()
    }

    pub fn submitted_request(&self) -> Option<ConfigurationRequest> {
        self.controls.submitted_request()
    }

    pub fn active_request(&self) -> Option<ConfigurationRequest> {
        self.controls.active_request()
    }

    pub fn pending_for_ui(&self, observation: &DeviceObservation) -> Option<ConfigurationRequest> {
        self.controls.pending_for_ui(observation)
    }

    pub fn provenance(&self) -> &ConfigurationProvenanceView {
        &self.provenance
    }

    pub fn rebase(
        &mut self,
        generation: u64,
        configuration: DeviceSensorConfiguration,
        acknowledged: Option<DeviceSensorConfiguration>,
    ) {
        self.controls
            .rebase(generation, configuration, acknowledged);
    }

    pub fn clear(&mut self) {
        self.controls.clear();
        self.provenance = ConfigurationProvenanceView::default();
        self.fenced_request = None;
    }

    fn active_request_matches(
        &self,
        request: ConfigurationRequest,
    ) -> Result<(), DeviceControlsError> {
        let Some(generation) = self.controls.generation() else {
            return Err(DeviceControlsError::CameraConfigurationUnavailable);
        };
        if generation != request.session_generation {
            return Err(DeviceControlsError::ConfigurationGenerationStale {
                controller_generation: Some(generation),
                observed_generation: Some(request.session_generation),
            });
        }
        match self.controls.session.request() {
            Some(active) if active == request => Ok(()),
            Some(active) => Err(DeviceControlsError::StaleConfigurationRequest {
                active_request_id: active.request_id,
                received_request_id: request.request_id,
            }),
            None => Err(DeviceControlsError::NoActiveConfigurationRequest),
        }
    }

    pub(crate) fn acknowledge_request(
        &mut self,
        request: ConfigurationRequest,
        acknowledged: DeviceSensorConfiguration,
    ) -> Result<(), DeviceControlsError> {
        self.active_request_matches(request)?;
        let was_dirty = self.controls.session.dirty();
        let expected = self.controls.session.acknowledge(acknowledged.clone());
        if expected
            .as_ref()
            .is_some_and(|expected| self.controls.session.draft() == Some(expected))
            || !was_dirty
        {
            self.controls.session.set_draft(acknowledged.clone());
        }
        self.controls.session.confirm_applied(acknowledged);
        self.fenced_request = None;
        Ok(())
    }

    pub(crate) fn fail_request(
        &mut self,
        request: ConfigurationRequest,
        error: String,
    ) -> Result<(), DeviceControlsError> {
        self.active_request_matches(request)?;
        self.controls.session.fail(request, error);
        self.fenced_request = Some(request);
        Ok(())
    }

    pub fn begin_request(
        &mut self,
        request: ConfigurationRequest,
        configuration: DeviceSensorConfiguration,
    ) {
        self.controls.begin_request(request, configuration);
    }

    pub(crate) fn set_draft(&mut self, configuration: DeviceSensorConfiguration) {
        self.controls.session.set_draft(configuration);
        self.controls.session.set_notice(None);
    }

    pub fn sync(&mut self, observation: &DeviceObservation) {
        let state = observation
            .configuration_state
            .as_ref()
            .filter(|_| observation.source == Some(Source::Camera));
        let Some(state) = state else {
            self.sync_without_camera_configuration(observation);
            self.provenance = ConfigurationProvenanceView::from_observation(observation);
            return;
        };
        let generation = state.session_generation;
        if generation == 0 {
            return;
        }
        if let Some(existing) = self.controls.generation()
            && generation < existing
        {
            return;
        }
        if self.controls.generation() != Some(generation) {
            if self
                .fenced_request
                .is_some_and(|fenced| generation <= fenced.session_generation)
                && self.controls.generation().is_some()
            {
                return;
            }
            self.fenced_request = None;
            self.controls.rebase(
                generation,
                state.requested.clone(),
                observation.acknowledged_configuration.clone(),
            );
        }
        if let Some(fenced) = self.fenced_request {
            if generation == fenced.session_generation && state.request_id <= fenced.request_id {
                return;
            }
            self.fenced_request = None;
        }
        self.provenance = ConfigurationProvenanceView::from_observation(observation);
        let acknowledged = observation.acknowledged_configuration.as_ref().or_else(|| {
            if matches!(
                state.apply_status,
                wire::ApplyStatus::AppliedUnverified | wire::ApplyStatus::VerifiedReadback
            ) && state.acknowledged_request_id == state.request_id
            {
                state.applied.as_ref()
            } else {
                None
            }
        });
        let correlation = CorrelationSnapshot {
            kind: CorrelationKind::Sensor,
            identity: ConfigurationRequest::new(generation, state.request_id),
            requested: &state.requested,
            pending_from_snapshot: observation.pending_configuration_request.map(|pending| {
                ConfigurationRequest::new(pending.session_generation, pending.request_id)
            }),
            acknowledged,
            apply_status: state.apply_status,
            request_id: state.request_id,
            acknowledged_request_id: state.acknowledged_request_id,
            state_error: state.error.as_deref(),
            configuration_error: observation.configuration_error.as_deref(),
            submission_returned: sensor_submission_returned(state),
            accepted_terminal: matches!(
                state.apply_status,
                wire::ApplyStatus::AppliedUnverified | wire::ApplyStatus::VerifiedReadback
            ),
            session_active: observation.phase == super::observation::RunPhase::Running
                && observation.camera_ready,
            superseded_message: "A newer configuration request replaced this one. Waiting for it to finish.",
            rejected_message: "The camera rejected the configuration request.",
            pending_ended_message: "Camera session ended before the configuration submission was confirmed. The last acknowledged configuration is retained.",
        };
        correlate_configuration_snapshot(&mut self.controls.session, correlation);
        if let Some(failed) = self.controls.failed_request()
            && self.fenced_request.is_none()
        {
            self.fenced_request = Some(failed);
        }
    }

    pub fn sync_without_camera_configuration(&mut self, observation: &DeviceObservation) {
        if self.controls.generation().is_none() {
            self.controls.clear();
            return;
        }
        let interrupted = self.controls.session.interrupt(
            observation
                .configuration_error
                .clone()
                .unwrap_or_else(|| "Camera disconnected before the configuration submission was confirmed. The last acknowledged configuration is retained.".into()),
            "Camera session ended while a submitted configuration remained unverified. The last acknowledged configuration is retained.".into(),
        );
        if !interrupted && let Some(error) = observation.configuration_error.as_ref() {
            self.controls.session.set_error(error.clone());
        }
    }

    pub fn may_submit_after_result(&self, observation: &DeviceObservation) -> bool {
        self.controls
            .submitted_result_matches(observation, sensor_submission_returned)
    }

    pub fn requested_live_configuration(
        &self,
        observation: &DeviceObservation,
    ) -> Option<DeviceSensorConfiguration> {
        let current = &observation.configuration_state.as_ref()?.requested;
        let mut requested = self.controls.configuration()?.clone();
        set_open_time_fields(&mut requested, current);
        Some(requested)
    }

    pub fn requested_reopen_configuration(
        &self,
        observation: &DeviceObservation,
    ) -> Option<DeviceSensorConfiguration> {
        let current = &observation.configuration_state.as_ref()?.requested;
        let mut requested = current.clone();
        set_open_time_fields(&mut requested, self.controls.configuration()?);
        Some(requested)
    }

    pub fn may_apply_live(&self, observation: &DeviceObservation) -> bool {
        if !writes_allowed(observation)
            || observation.pending_camera_reopen
            || self.pending_for_ui(observation).is_some()
            || !self.may_submit_after_result(observation)
        {
            return false;
        }
        let Some(state) = observation.configuration_state.as_ref() else {
            return false;
        };
        self.generation() == Some(state.session_generation)
            && self.dirty()
            && self
                .requested_live_configuration(observation)
                .is_some_and(|requested| requested != state.requested)
    }

    pub fn may_apply_reopen(&self, observation: &DeviceObservation) -> bool {
        if !writes_allowed(observation)
            || observation.pending_camera_reopen
            || self.pending_for_ui(observation).is_some()
            || !self.may_submit_after_result(observation)
        {
            return false;
        }
        let (Some(state), Some(capabilities)) = (
            observation.configuration_state.as_ref(),
            observation.device_capabilities.as_ref(),
        ) else {
            return false;
        };
        if self.generation() != Some(state.session_generation)
            || !native_reopen_profile_available(capabilities)
        {
            return false;
        }
        let Some(live_requested) = self.requested_live_configuration(observation) else {
            return false;
        };
        if live_requested != state.requested {
            return false;
        }
        let Some(requested) = self.requested_reopen_configuration(observation) else {
            return false;
        };
        configuration::validate_reopen_sensor_configuration(
            &state.requested,
            &requested,
            capabilities,
        )
        .is_ok()
    }

    pub fn preset_checkpoint_available(
        &self,
        observation: &DeviceObservation,
    ) -> Result<(), DeviceControlsError> {
        if let WriteAccess::Locked(reason) = observation.write_access() {
            return Err(DeviceControlsError::PresetWritesUnavailable { reason });
        }
        if observation.pending_camera_reopen
            || self.pending_for_ui(observation).is_some()
            || !self.may_submit_after_result(observation)
        {
            return Err(DeviceControlsError::PresetOperationPending);
        }
        observation
            .configuration_state
            .as_ref()
            .filter(|state| self.generation() == Some(state.session_generation))
            .ok_or(DeviceControlsError::CameraConfigurationUnavailable)?;
        self.controls
            .configuration()
            .ok_or(DeviceControlsError::CameraDraftUnavailable)?;
        Ok(())
    }

    pub fn preset_checkpoint(
        &self,
        observation: &DeviceObservation,
    ) -> Result<PresetDraftCheckpoint, DeviceControlsError> {
        self.preset_checkpoint_available(observation)?;
        let state = observation
            .configuration_state
            .as_ref()
            .filter(|state| self.generation() == Some(state.session_generation))
            .ok_or(DeviceControlsError::CameraConfigurationUnavailable)?;
        Ok(PresetDraftCheckpoint {
            session_generation: state.session_generation,
            request_id: state.request_id,
            draft: self
                .controls
                .configuration()
                .cloned()
                .ok_or(DeviceControlsError::CameraDraftUnavailable)?,
        })
    }

    pub fn stage_preset(
        &mut self,
        preset: &SensorPreset,
        checkpoint: &PresetDraftCheckpoint,
        observation: &DeviceObservation,
        expert_raw_thresholds: bool,
    ) -> Result<(), DeviceControlsError> {
        let current = self.preset_checkpoint(observation)?;
        if current.session_generation != checkpoint.session_generation
            || current.request_id != checkpoint.request_id
            || current.draft != checkpoint.draft
        {
            return Err(DeviceControlsError::PresetSessionChanged);
        }
        let capabilities = observation
            .device_capabilities
            .as_ref()
            .ok_or(DeviceControlsError::CameraDescriptorsUnavailable)?;
        let driver = super::presets::PresetDriver::from_capabilities(capabilities)?;
        if preset.driver() != &driver {
            return Err(DeviceControlsError::PresetDriverIdentityMismatch);
        }
        let candidate = preset.configuration();
        let state = observation
            .configuration_state
            .as_ref()
            .ok_or(DeviceControlsError::CameraConfigurationUnavailable)?;
        let baseline = &state.requested;
        for field in BiasField::ALL {
            if field.value(&candidate.biases) == field.value(&baseline.biases) {
                continue;
            }
            if !field.writability().is_writable() {
                return Err(DeviceControlsError::PresetReadOnlyBias { field });
            }
            let value = field.value(&candidate.biases);
            if let Some(bounds) = bias_bounds(capabilities, field) {
                if !bounds.contains(value) {
                    return Err(DeviceControlsError::PresetBiasOutOfRange {
                        field,
                        minimum: bounds.minimum(),
                        maximum: bounds.maximum(),
                    });
                }
            } else if !(expert_raw_thresholds
                && raw_threshold_descriptor(capabilities, field).is_some())
            {
                return Err(DeviceControlsError::PresetUndocumentedBias { field });
            }
        }
        for mask in MaskKind::ALL {
            let id = mask.attribute_id();
            let changed = match mask {
                MaskKind::X => candidate.x_mask != baseline.x_mask,
                MaskKind::Y => candidate.y_mask != baseline.y_mask,
                MaskKind::Pixel => candidate.pixel_mask != baseline.pixel_mask,
            };
            if changed
                && !capabilities
                    .attributes
                    .iter()
                    .any(|attribute| attribute.id == id && descriptor_live_writable(attribute))
            {
                let field = super::observation::attribute_label(id)
                    .ok_or(DeviceControlsError::UnrecognizedAttribute { id })?;
                return Err(DeviceControlsError::PresetUnavailableField { field });
            }
        }
        for (id, changed) in [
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
                let field = super::observation::attribute_label(id)
                    .ok_or(DeviceControlsError::UnrecognizedAttribute { id })?;
                return Err(DeviceControlsError::PresetUnavailableField { field });
            }
        }
        let mut reopen = baseline.clone();
        set_open_time_fields(&mut reopen, candidate);
        configuration::validate_reopen_sensor_configuration(baseline, &reopen, capabilities)
            .map_err(|source| DeviceControlsError::Configuration { source })?;
        SensorPreset::from_draft(
            preset.name().to_owned(),
            preset.driver().clone(),
            candidate.clone(),
        )?;
        self.controls.session.set_draft(candidate.clone());
        self.controls.session.set_notice(None);
        Ok(())
    }

    pub fn set_bias(
        &mut self,
        field: BiasField,
        value: i16,
        capabilities: &Evk4DeviceCapabilities,
    ) -> Result<(), DeviceControlsError> {
        match field.writability() {
            BiasWritability::Writable => {}
            BiasWritability::Unqualified => {
                return Err(DeviceControlsError::BiasUnqualified { field });
            }
            BiasWritability::SharedReference => {
                return Err(DeviceControlsError::BiasSharedReference { field });
            }
        }
        if !configuration::BiasBounds::unsigned_byte().contains(value) {
            return Err(DeviceControlsError::RawBiasRegisterOutOfBounds);
        }
        let bounds = bias_bounds(capabilities, field)
            .ok_or(DeviceControlsError::BiasBoundsUnavailable { field })?;
        if !bounds.contains(value) {
            return Err(DeviceControlsError::BiasValueOutOfRange {
                field,
                minimum: bounds.minimum(),
                maximum: bounds.maximum(),
                actual: value,
            });
        }
        let mut candidate = self
            .controls
            .configuration()
            .cloned()
            .ok_or(DeviceControlsError::CameraConfigurationNotAvailable)?;
        field.set(&mut candidate.biases, value);
        configuration::validate_sensor_configuration(&candidate, None)
            .map_err(|source| DeviceControlsError::Configuration { source })?;
        self.controls.session.set_draft(candidate);
        self.controls.session.set_notice(None);
        Ok(())
    }

    pub fn set_expert_raw_threshold(
        &mut self,
        observation: &DeviceObservation,
        field: BiasField,
        value: i16,
    ) -> Result<(), DeviceControlsError> {
        if field.bounds_policy() != configuration::BiasBoundsPolicy::NativeThresholdRepresentation {
            return Err(DeviceControlsError::ExpertRawThresholdFieldOnly);
        }
        if !configuration::BiasBounds::unsigned_byte().contains(value) {
            return Err(DeviceControlsError::RawThresholdRegisterOutOfRange);
        }
        if !observation
            .configuration_state
            .as_ref()
            .is_some_and(|state| self.generation() == Some(state.session_generation))
        {
            return Err(DeviceControlsError::ConfigurationGenerationStale {
                controller_generation: self.generation(),
                observed_generation: observation
                    .configuration_state
                    .as_ref()
                    .map(|state| state.session_generation),
            });
        }
        if observation.pending_camera_reopen || self.pending_for_ui(observation).is_some() {
            return Err(DeviceControlsError::OutstandingConfigurationOperationEditing);
        }
        if !self.may_submit_after_result(observation) {
            return Err(DeviceControlsError::DriverCallReturnRequiredForEdit);
        }
        let descriptor_available = observation
            .device_capabilities
            .as_ref()
            .is_some_and(|capabilities| raw_threshold_descriptor(capabilities, field).is_some());
        if !descriptor_available {
            return Err(DeviceControlsError::RawThresholdDescriptorUnavailable { field });
        }
        self.update_when_writable(observation, |configuration| {
            field.set(&mut configuration.biases, value);
        })
    }

    pub fn set_mask(
        &mut self,
        target: super::observation::EditTarget,
        text: &str,
    ) -> Result<(), DeviceControlsError> {
        let mask = target
            .mask_kind()
            .ok_or(DeviceControlsError::NotMaskField)?;
        let mut candidate = self
            .controls
            .configuration()
            .cloned()
            .ok_or(DeviceControlsError::CameraConfigurationNotAvailable)?;
        let words =
            super::observation::parse_mask_text(text, super::observation::mask_length(target))?;
        match mask {
            MaskKind::X => candidate.x_mask = words,
            MaskKind::Y => candidate.y_mask = words,
            MaskKind::Pixel => candidate.pixel_mask = words,
        }
        configuration::validate_sensor_configuration(&candidate, None)
            .map_err(|source| DeviceControlsError::Configuration { source })?;
        self.controls.session.set_draft(candidate);
        self.controls.session.set_notice(None);
        Ok(())
    }

    pub fn update(
        &mut self,
        update: impl FnOnce(&mut DeviceSensorConfiguration),
    ) -> Result<(), DeviceControlsError> {
        let mut candidate = self
            .controls
            .configuration()
            .cloned()
            .ok_or(DeviceControlsError::CameraConfigurationNotAvailable)?;
        update(&mut candidate);
        configuration::validate_sensor_configuration(&candidate, None)
            .map_err(|source| DeviceControlsError::Configuration { source })?;
        self.controls.session.set_draft(candidate);
        self.controls.session.set_notice(None);
        Ok(())
    }

    pub fn update_when_writable(
        &mut self,
        observation: &DeviceObservation,
        update: impl FnOnce(&mut DeviceSensorConfiguration),
    ) -> Result<(), DeviceControlsError> {
        if let WriteAccess::Locked(reason) = observation.write_access() {
            return Err(DeviceControlsError::SensorWritesLocked { reason });
        }
        self.update(update)
    }

    pub fn revert(&mut self) -> Result<(), DeviceControlsError> {
        let acknowledged = self
            .controls
            .applied()
            .cloned()
            .ok_or(DeviceControlsError::NoConfirmedConfigurationToRevert)?;
        self.controls.session.set_draft(acknowledged);
        self.controls.session.set_notice(None);
        Ok(())
    }

    pub fn stage_driver_defaults(
        &mut self,
        observation: &DeviceObservation,
    ) -> Result<(), DeviceControlsError> {
        if let WriteAccess::Locked(reason) = observation.write_access() {
            return Err(DeviceControlsError::DriverDefaultsRequireIdleCamera { reason });
        }
        if self.pending_for_ui(observation).is_some() {
            return Err(DeviceControlsError::OutstandingSubmissionBeforeDefaults);
        }
        let capabilities = observation
            .device_capabilities
            .as_ref()
            .ok_or(DeviceControlsError::CameraDescriptorsUnavailable)?;
        let mut candidate = self
            .controls
            .configuration()
            .cloned()
            .ok_or(DeviceControlsError::CameraConfigurationNotAvailable)?;
        let previous = candidate.clone();
        let defaults = super::observation::default_configuration_from_descriptors(capabilities);
        for field in BiasField::ALL {
            if !has_driver_default(capabilities, field.id()) {
                continue;
            }
            let Some(bounds) = bias_bounds(capabilities, field) else {
                continue;
            };
            let value = field.value(&defaults.biases);
            if bounds.contains(value) {
                field.set(&mut candidate.biases, value);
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
                _ => continue,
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
                _ => continue,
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
                !super::observation::requires_reopen(attribute.id)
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
            .map_err(|source| DeviceControlsError::Configuration { source })?;
        if candidate == previous {
            return Err(DeviceControlsError::NoSupportedDescriptorDefaults);
        }
        self.controls.session.set_draft(candidate);
        self.controls.session.set_notice(None);
        Ok(())
    }

    pub fn prepare_live_apply(
        &self,
        observation: &DeviceObservation,
    ) -> Result<PreparedConfigurationAction, DeviceControlsError> {
        self.prepare_apply(observation, None)
    }

    pub fn prepare_hot_pixel_mask_apply(
        &self,
        observation: &DeviceObservation,
        application: HotPixelMaskApplication,
    ) -> Result<PreparedConfigurationAction, DeviceControlsError> {
        self.prepare_apply(observation, Some(application))
    }

    fn prepare_apply(
        &self,
        observation: &DeviceObservation,
        calibration: Option<HotPixelMaskApplication>,
    ) -> Result<PreparedConfigurationAction, DeviceControlsError> {
        if let WriteAccess::Locked(reason) = observation.write_access() {
            return Err(DeviceControlsError::CameraSensorWritesUnavailable { reason });
        }
        if self.controls.submitted_request().is_some() && !self.may_submit_after_result(observation)
        {
            return Err(DeviceControlsError::DriverCallReturnRequiredBeforeSubmit);
        }
        if self.pending_for_ui(observation).is_some() {
            return Err(DeviceControlsError::WaitingForOutstandingConfigurationSubmission);
        }
        if observation.pending_camera_reopen {
            return Err(DeviceControlsError::OutstandingConfigurationOperationBeforeApply);
        }
        if !self.dirty() {
            return Err(DeviceControlsError::NoCameraControlChangesToApply);
        }
        let mut state = observation
            .configuration_state
            .clone()
            .ok_or(DeviceControlsError::CameraConfigurationNotAvailable)?;
        let controller_generation = self
            .generation()
            .ok_or(DeviceControlsError::CameraConfigurationNotAvailable)?;
        if controller_generation != state.session_generation {
            return Err(DeviceControlsError::ConfigurationGenerationChanged {
                controller_generation,
                observed_generation: state.session_generation,
            });
        }
        let requested = self
            .requested_live_configuration(observation)
            .ok_or(DeviceControlsError::CameraConfigurationNotAvailable)?;
        let mut retry_baseline = if state.request_id > state.acknowledged_request_id
            && matches!(
                state.apply_status,
                wire::ApplyStatus::Failed | wire::ApplyStatus::Rejected
            ) {
            observation.acknowledged_configuration.clone()
        } else {
            None
        };
        if let Some(baseline) = retry_baseline.as_mut() {
            set_open_time_fields(baseline, &state.requested);
        }
        let comparison = match retry_baseline.as_ref() {
            Some(baseline) => baseline,
            None => &state.requested,
        };
        if requested == *comparison {
            return Err(DeviceControlsError::OpenTimeChangesRequireReconnect);
        }
        state.requested = requested.clone();
        configuration::validate_configuration_state(
            &state,
            Some(state.session_generation),
            None,
            None,
        )
        .map_err(|source| DeviceControlsError::Configuration { source })?;
        let request_base = state
            .request_id
            .max(
                self.controls
                    .failed_request()
                    .map_or(0, |request| request.request_id),
            )
            .max(
                self.controls
                    .active_request()
                    .map_or(0, |request| request.request_id),
            );
        let expected = ConfigurationRequest::new(
            state.session_generation,
            request_base.saturating_add(1).max(1),
        );
        let request = PreparedConfigurationRequest {
            requested: state.requested.clone(),
            state: Box::new(state),
            expected,
        };
        Ok(match calibration {
            Some(application) => PreparedConfigurationAction::HotPixelMask {
                request,
                application,
            },
            None => PreparedConfigurationAction::Sensor(request),
        })
    }

    pub fn prepare_reopen(
        &self,
        observation: &DeviceObservation,
    ) -> Result<PreparedConfigurationAction, DeviceControlsError> {
        if let WriteAccess::Locked(reason) = observation.write_access() {
            return Err(DeviceControlsError::CameraReopenUnavailable { reason });
        }
        if observation.pending_camera_reopen || self.pending_for_ui(observation).is_some() {
            return Err(DeviceControlsError::OutstandingConfigurationOperationBeforeReconnect);
        }
        if self.controls.submitted_request().is_some() && !self.may_submit_after_result(observation)
        {
            return Err(DeviceControlsError::DriverCallReturnRequiredBeforeReconnect);
        }
        let mut state = observation
            .configuration_state
            .clone()
            .ok_or(DeviceControlsError::CameraConfigurationNotAvailable)?;
        let controller_generation = self.generation();
        if controller_generation != Some(state.session_generation) {
            return Err(DeviceControlsError::ConfigurationGenerationStale {
                controller_generation,
                observed_generation: Some(state.session_generation),
            });
        }
        let live_requested = self
            .requested_live_configuration(observation)
            .ok_or(DeviceControlsError::CameraConfigurationNotAvailable)?;
        if live_requested != state.requested {
            return Err(DeviceControlsError::ApplyLiveSensorChangesFirst);
        }
        let capabilities = observation
            .device_capabilities
            .as_ref()
            .filter(|capabilities| native_reopen_profile_available(capabilities))
            .ok_or(DeviceControlsError::NativeReopenDescriptorsUnavailable {
                driver_version: configuration::NATIVE_DRIVER_PROFILE.version,
            })?;
        let requested = self
            .requested_reopen_configuration(observation)
            .ok_or(DeviceControlsError::CameraConfigurationNotAvailable)?;
        configuration::validate_reopen_sensor_configuration(
            &state.requested,
            &requested,
            capabilities,
        )
        .map_err(|source| DeviceControlsError::Configuration { source })?;
        state.requested = requested.clone();
        configuration::validate_configuration_state(
            &state,
            Some(state.session_generation),
            None,
            None,
        )
        .map_err(|source| DeviceControlsError::Configuration { source })?;
        let request_base = state
            .request_id
            .max(
                self.controls
                    .failed_request()
                    .map_or(0, |request| request.request_id),
            )
            .max(
                self.controls
                    .active_request()
                    .map_or(0, |request| request.request_id),
            );
        let expected = ConfigurationRequest::new(
            state.session_generation,
            request_base.saturating_add(1).max(1),
        );
        let request = PreparedConfigurationRequest {
            requested: state.requested.clone(),
            state: Box::new(state),
            expected,
        };
        Ok(PreparedConfigurationAction::Reopen(request))
    }
}

#[derive(Clone, Debug, Default)]
pub struct DisplayControlsController {
    controls: ConfigurationControls<VisualizationSettings>,
}

#[derive(Clone, Debug)]
pub struct PreparedDisplayRequest {
    pub state: Box<configuration::ConfigurationState>,
    pub expected: ConfigurationRequest,
    pub requested: VisualizationSettings,
}

impl DisplayControlsController {
    pub fn generation(&self) -> Option<u64> {
        self.controls.generation()
    }

    pub fn dirty(&self) -> bool {
        self.controls.dirty()
    }

    pub fn configuration(&self) -> Option<&VisualizationSettings> {
        self.controls.configuration()
    }

    pub fn applied(&self) -> Option<&VisualizationSettings> {
        self.controls.applied()
    }

    pub fn error(&self) -> Option<&str> {
        self.controls.error()
    }

    pub fn set_error(&mut self, error: String) {
        self.controls.set_error(error);
    }

    pub fn pending_request(&self) -> Option<ConfigurationRequest> {
        self.controls.pending_request()
    }

    pub fn failed_request(&self) -> Option<ConfigurationRequest> {
        self.controls.failed_request()
    }

    pub fn submitted_request(&self) -> Option<ConfigurationRequest> {
        self.controls.submitted_request()
    }

    pub fn pending_for_ui(&self, observation: &DeviceObservation) -> Option<ConfigurationRequest> {
        self.controls.pending_for_ui(observation)
    }

    pub fn rebase(
        &mut self,
        generation: u64,
        configuration: VisualizationSettings,
        acknowledged: Option<VisualizationSettings>,
    ) {
        self.controls
            .rebase(generation, configuration, acknowledged);
    }

    pub fn begin_request(
        &mut self,
        request: ConfigurationRequest,
        configuration: VisualizationSettings,
    ) {
        self.controls.begin_request(request, configuration);
    }

    pub fn sync(&mut self, observation: &DeviceObservation) {
        let Some(state) = observation.configuration_state.as_ref() else {
            let interrupted = self.controls.session.interrupt(
                observation
                    .configuration_error
                    .clone()
                    .unwrap_or_else(|| "Capture session ended before the display request status was confirmed.".into()),
                "Capture session ended while a submitted display request remained unverified. The last acknowledged settings are retained.".into(),
            );
            if !interrupted && let Some(error) = observation.configuration_error.as_ref() {
                self.controls.session.set_error(error.clone());
            }
            return;
        };
        let generation = state.session_generation;
        if generation == 0 {
            return;
        }
        if let Some(existing) = self.controls.generation()
            && generation < existing
        {
            return;
        }
        if self.controls.generation() != Some(generation) {
            self.controls.rebase(
                generation,
                state.visualization.clone(),
                Some(state.visualization.clone()),
            );
        }
        let correlation = CorrelationSnapshot {
            kind: CorrelationKind::Display,
            identity: ConfigurationRequest::new(generation, state.request_id),
            requested: &state.visualization,
            pending_from_snapshot: observation.pending_configuration_request.map(|pending| {
                ConfigurationRequest::new(pending.session_generation, pending.request_id)
            }),
            acknowledged: Some(&state.visualization),
            apply_status: state.apply_status,
            request_id: state.request_id,
            acknowledged_request_id: state.acknowledged_request_id,
            state_error: state.error.as_deref(),
            configuration_error: observation.configuration_error.as_deref(),
            submission_returned: state.apply_status == wire::ApplyStatus::DriverCallReturned,
            accepted_terminal: matches!(
                state.apply_status,
                wire::ApplyStatus::AppliedUnverified
                    | wire::ApplyStatus::VerifiedReadback
                    | wire::ApplyStatus::NotRequested
            ),
            session_active: observation.phase == super::observation::RunPhase::Running
                && observation.source.is_some(),
            superseded_message: "A newer display request replaced this one. Waiting for it to finish.",
            rejected_message: "The camera rejected the display request.",
            pending_ended_message: "Capture session ended before the display request status was confirmed. The last acknowledged settings are retained.",
        };
        correlate_configuration_snapshot(&mut self.controls.session, correlation);
    }

    pub fn may_submit_after_result(&self, observation: &DeviceObservation) -> bool {
        self.controls
            .submitted_result_matches(observation, |state| {
                state.apply_status == wire::ApplyStatus::DriverCallReturned
            })
    }

    pub fn stage(
        &mut self,
        update: impl FnOnce(&mut VisualizationSettings),
    ) -> Result<(), DeviceControlsError> {
        let mut draft = self
            .controls
            .configuration()
            .cloned()
            .ok_or(DeviceControlsError::DisplaySettingsUnavailable)?;
        update(&mut draft);
        self.controls.session.set_draft(draft);
        self.controls.session.set_notice(None);
        Ok(())
    }

    pub fn prepare_apply(
        &self,
        observation: &DeviceObservation,
    ) -> Result<PreparedDisplayRequest, DeviceControlsError> {
        if observation.phase != super::observation::RunPhase::Running
            || observation.source.is_none()
        {
            return Err(DeviceControlsError::DisplayRequiresActiveSource);
        }
        if self.controls.submitted_request().is_some() && !self.may_submit_after_result(observation)
        {
            return Err(DeviceControlsError::DisplayDriverCallReturnRequired);
        }
        if self.pending_for_ui(observation).is_some() {
            return Err(DeviceControlsError::DisplaySubmissionPending);
        }
        if !self.dirty() {
            return Err(DeviceControlsError::NoDisplayChangesToApply);
        }
        let mut state = observation
            .configuration_state
            .clone()
            .ok_or(DeviceControlsError::DisplayConfigurationUnavailable)?;
        state.visualization = self
            .controls
            .configuration()
            .cloned()
            .ok_or(DeviceControlsError::DisplaySettingsUnavailable)?;
        let request_base = state
            .request_id
            .max(
                self.controls
                    .failed_request()
                    .map_or(0, |request| request.request_id),
            )
            .max(
                self.controls
                    .active_request()
                    .map_or(0, |request| request.request_id),
            );
        let expected = ConfigurationRequest::new(
            state.session_generation,
            request_base.saturating_add(1).max(1),
        );
        Ok(PreparedDisplayRequest {
            requested: state.visualization.clone(),
            state: Box::new(state),
            expected,
        })
    }

    pub fn revert(&mut self) -> Result<(), DeviceControlsError> {
        let acknowledged = self
            .controls
            .applied()
            .cloned()
            .ok_or(DeviceControlsError::NoConfirmedDisplaySettingsToRevert)?;
        self.controls.session.set_draft(acknowledged);
        self.controls.session.set_notice(None);
        Ok(())
    }
}

pub fn apply_rate_period(
    controller: &mut SensorConfigurationController,
    text: &str,
) -> Result<(), DeviceControlsError> {
    let period = text
        .trim()
        .parse::<u16>()
        .map_err(|source| DeviceControlsError::InvalidReferencePeriodText { source })?;
    if !configuration::EVK4_SENSOR_CONFIGURATION_PROFILE.reference_period_in_range(period) {
        return Err(DeviceControlsError::ReferencePeriodOutOfRange);
    }
    let maximum = controller
        .configuration()
        .and_then(|configuration| configuration.rate_limiter.as_ref())
        .map(|value| value.maximum_events_per_period)
        .unwrap_or(1);
    controller.update(|configuration| {
        configuration.rate_limiter = Some(RateLimiter {
            reference_period_us: period,
            maximum_events_per_period: maximum,
        })
    })
}

pub fn apply_rate_maximum(
    controller: &mut SensorConfigurationController,
    text: &str,
) -> Result<(), DeviceControlsError> {
    let maximum = text
        .trim()
        .parse::<u32>()
        .map_err(|source| DeviceControlsError::InvalidEventRateLimit { source })?;
    if !configuration::EVK4_SENSOR_CONFIGURATION_PROFILE.maximum_events_in_range(maximum) {
        return Err(DeviceControlsError::EventRateLimitOutOfRange);
    }
    let period = controller
        .configuration()
        .and_then(|configuration| configuration.rate_limiter.as_ref())
        .map(|value| value.reference_period_us)
        .unwrap_or(1);
    controller.update(|configuration| {
        configuration.rate_limiter = Some(RateLimiter {
            reference_period_us: period,
            maximum_events_per_period: maximum,
        })
    })
}

pub fn parse_bias_value(field: BiasField, text: &str) -> Result<i16, DeviceControlsError> {
    text.trim()
        .parse::<i16>()
        .map_err(|source| DeviceControlsError::InvalidBiasValue { field, source })
}

pub fn parse_raw_threshold_code(text: &str) -> Result<i16, DeviceControlsError> {
    let value = text
        .trim()
        .parse::<i16>()
        .map_err(|source| DeviceControlsError::RawThresholdParse { source })?;
    if !configuration::BiasBounds::unsigned_byte().contains(value) {
        return Err(DeviceControlsError::RawThresholdRegisterOutOfRange);
    }
    Ok(value)
}
