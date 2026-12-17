use capture_protocol_core::configuration::{self, ConfigurationState, VisualizationSettings};
use capture_protocol_core::wire;

use crate::category::FailureCategory;
use crate::config::{
    ConfigurationError, next_session_generation, pending_state, rejected_state,
    validate_visualization_settings,
};
use crate::ports::CameraOpenErrorKind;

pub use crate::ports::{
    CameraCapabilities, CameraConfigurationCallStatus, CameraConfigurationSubmission,
    CameraConfigurationTicket, CameraDeviceEnumerator, CameraDiscoveryError, CameraIdentity,
    CameraModelId, CameraOpenFailure, CameraSelector, CameraSerial, CameraSupport, CameraUsbSpeed,
    DiscoveredCamera, EnumeratedCamera,
};

pub const CONFIGURATION_COMPLETION_TIMEOUT_NS: u64 = 5_000_000_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraCatalog {
    provider: String,
    supported: Vec<(CameraModelId, CameraCapabilities)>,
}

impl CameraCatalog {
    pub fn new(
        provider: impl Into<String>,
        supported: Vec<(CameraModelId, CameraCapabilities)>,
    ) -> Self {
        Self {
            provider: provider.into(),
            supported,
        }
    }

    pub fn discover_with(
        &self,
        enumerated: &[EnumeratedCamera],
    ) -> Result<Vec<DiscoveredCamera>, CameraDiscoveryError> {
        let mut discovered: Vec<DiscoveredCamera> = Vec::with_capacity(enumerated.len());
        for device in enumerated {
            let support = match self
                .supported
                .iter()
                .find(|(model, _)| *model == device.model)
            {
                Some((_, capabilities)) => CameraSupport::Supported(*capabilities),
                None => CameraSupport::Unsupported("provider adapter missing".into()),
            };
            let camera = DiscoveredCamera {
                provider: self.provider.clone(),
                model: device.model.clone(),
                display_name: device.display_name.clone(),
                serial: device.serial.clone(),
                bus_number: device.bus_number,
                address: device.address,
                speed: device.speed,
                support,
            };
            if discovered
                .iter()
                .any(|existing| existing.identity() == camera.identity())
            {
                return Err(CameraDiscoveryError::DuplicateIdentity(camera.identity()));
            }
            discovered.push(camera);
        }
        Ok(discovered)
    }

    pub fn discover(
        &self,
        enumerator: &dyn CameraDeviceEnumerator,
    ) -> Result<Vec<DiscoveredCamera>, CameraDiscoveryError> {
        let enumerated = enumerator.enumerate()?;
        self.discover_with(&enumerated)
    }

    pub fn unique_supported<'a>(
        &self,
        discovered: &'a [DiscoveredCamera],
    ) -> Result<&'a DiscoveredCamera, CameraOpenFailure> {
        let supported: Vec<&DiscoveredCamera> = discovered
            .iter()
            .filter(|camera| camera.is_supported())
            .collect();
        match supported.len() {
            0 => Err(CameraOpenFailure::new(
                CameraOpenErrorKind::Unavailable,
                "no supported camera was found",
            )),
            1 => Ok(supported[0]),
            count => Err(CameraOpenFailure::new(
                CameraOpenErrorKind::OpenFailure,
                format!("multiple cameras matched the requested identity: {count}"),
            )),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraTopology {
    pub enumerated: Vec<EnumeratedCamera>,
    pub revision: u64,
}

impl CameraTopology {
    pub fn empty() -> Self {
        Self {
            enumerated: Vec::new(),
            revision: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ReconcileGeneration(u64);

impl ReconcileGeneration {
    pub const fn from_sequence(sequence: u64) -> Self {
        Self(sequence)
    }

    pub const fn sequence(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraReconcileTrigger {
    Startup,
    HotplugAttach,
    HotplugDetach,
    ManualReconnectAll,
    RetryDeadline,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CameraProbeOutcome {
    Enumerated(Vec<EnumeratedCamera>),
    EnumerationFailed(CameraDiscoveryError),
    OpenSucceeded {
        identity: CameraIdentity,
    },
    OpenFailed {
        identity: CameraIdentity,
        failure: CameraOpenFailure,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraFailureClass {
    Transient,
    Permanent,
    Busy,
    Permission,
    Communication,
    Unsupported,
    Ambiguous,
    OpenFailure,
}

impl CameraFailureClass {
    pub fn from_open_kind(kind: CameraOpenErrorKind) -> Self {
        match kind {
            CameraOpenErrorKind::Unavailable => Self::Permanent,
            CameraOpenErrorKind::Busy => Self::Busy,
            CameraOpenErrorKind::PermissionDenied => Self::Permission,
            CameraOpenErrorKind::Communication => Self::Communication,
            CameraOpenErrorKind::Unsupported => Self::Unsupported,
            CameraOpenErrorKind::OpenFailure => Self::OpenFailure,
        }
    }

    pub fn is_retryable(self) -> bool {
        matches!(self, Self::Transient | Self::Busy | Self::Communication)
    }

    pub fn category(self) -> FailureCategory {
        match self {
            Self::Busy => FailureCategory::CameraBusy,
            Self::Permission => FailureCategory::CameraPermission,
            Self::Communication => FailureCategory::CameraRead,
            Self::Unsupported => FailureCategory::CameraUnsupported,
            Self::Transient | Self::Permanent | Self::Ambiguous | Self::OpenFailure => {
                FailureCategory::CameraOpen
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CameraConnection {
    Disabled,
    Discovering {
        generation: ReconcileGeneration,
    },
    WaitingForDevice {
        generation: ReconcileGeneration,
    },
    Ambiguous {
        generation: ReconcileGeneration,
        candidates: Vec<CameraIdentity>,
    },
    Opening {
        generation: ReconcileGeneration,
        identity: CameraIdentity,
        attempt: u32,
    },
    Open {
        generation: ReconcileGeneration,
        identity: CameraIdentity,
    },
    RetryWait {
        generation: ReconcileGeneration,
        identity: CameraIdentity,
        attempt: u32,
        class: CameraFailureClass,
        retry_at: crate::time::MonoTime,
    },
    Failed {
        generation: ReconcileGeneration,
        identity: Option<CameraIdentity>,
        class: CameraFailureClass,
        message: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CameraReconcileAction {
    Noop,
    Enumerate {
        generation: ReconcileGeneration,
    },
    Open {
        generation: ReconcileGeneration,
        identity: CameraIdentity,
    },
    CloseCurrent {
        reason: String,
    },
    ResolveAmbiguity {
        generation: ReconcileGeneration,
        candidates: Vec<CameraIdentity>,
    },
    RetryScheduled {
        generation: ReconcileGeneration,
        identity: CameraIdentity,
        attempt: u32,
        class: CameraFailureClass,
        retry_at: crate::time::MonoTime,
    },
    FailClosed {
        generation: ReconcileGeneration,
        class: CameraFailureClass,
        category: FailureCategory,
        message: String,
    },
}

pub struct CameraReconciler {
    connection: CameraConnection,
    next_generation: u64,
    pending_probe: Option<ReconcileGeneration>,
    topology_revision: u64,
    retry_backoff_ns: u64,
    enabled: bool,
}

impl Default for CameraReconciler {
    fn default() -> Self {
        Self::new()
    }
}

impl CameraReconciler {
    pub fn new() -> Self {
        Self {
            connection: CameraConnection::Disabled,
            next_generation: 0,
            pending_probe: None,
            topology_revision: 0,
            retry_backoff_ns: 100_000_000,
            enabled: true,
        }
    }

    pub fn connection(&self) -> &CameraConnection {
        &self.connection
    }

    pub fn pending_probe(&self) -> Option<ReconcileGeneration> {
        self.pending_probe
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.connection = CameraConnection::Disabled;
            self.pending_probe = None;
        }
    }

    pub fn trigger(
        &mut self,
        trigger: CameraReconcileTrigger,
        now: crate::time::MonoTime,
    ) -> CameraReconcileAction {
        if !self.enabled {
            return CameraReconcileAction::Noop;
        }
        match trigger {
            CameraReconcileTrigger::RetryDeadline => match &self.connection {
                CameraConnection::RetryWait { retry_at, .. } if *retry_at > now => {
                    CameraReconcileAction::Noop
                }
                _ => self.begin_enumeration(),
            },
            CameraReconcileTrigger::ManualReconnectAll => {
                self.retry_backoff_ns = 100_000_000;
                self.begin_enumeration()
            }
            CameraReconcileTrigger::HotplugAttach | CameraReconcileTrigger::HotplugDetach => {
                self.topology_revision = self.topology_revision.saturating_add(1);
                if matches!(
                    self.connection,
                    CameraConnection::Opening { .. } | CameraConnection::Discovering { .. }
                ) {
                    if self.pending_probe.is_none() {
                        self.begin_enumeration()
                    } else {
                        CameraReconcileAction::Noop
                    }
                } else {
                    self.begin_enumeration()
                }
            }
            CameraReconcileTrigger::Startup => self.begin_enumeration(),
        }
    }

    fn begin_enumeration(&mut self) -> CameraReconcileAction {
        self.next_generation = self.next_generation.saturating_add(1);
        let generation = ReconcileGeneration::from_sequence(self.next_generation);
        if self.pending_probe.is_some()
            && let CameraConnection::Open { identity, .. } = self.connection.clone()
        {
            self.connection = CameraConnection::Discovering { generation };
            return CameraReconcileAction::CloseCurrent {
                reason: format!("topology changed for {identity}"),
            };
        }
        self.pending_probe = Some(generation);
        self.connection = CameraConnection::Discovering { generation };
        CameraReconcileAction::Enumerate { generation }
    }

    pub fn complete_probe(
        &mut self,
        generation: ReconcileGeneration,
        outcome: CameraProbeOutcome,
        now: crate::time::MonoTime,
        provider: &str,
    ) -> CameraReconcileAction {
        if self.pending_probe != Some(generation) {
            return CameraReconcileAction::Noop;
        }
        self.pending_probe = None;
        match outcome {
            CameraProbeOutcome::EnumerationFailed(error) => {
                let class = CameraFailureClass::Transient;
                self.connection = CameraConnection::Failed {
                    generation,
                    identity: None,
                    class,
                    message: error.to_string(),
                };
                CameraReconcileAction::FailClosed {
                    generation,
                    class,
                    category: FailureCategory::CameraUnavailable,
                    message: error.to_string(),
                }
            }
            CameraProbeOutcome::Enumerated(devices) => {
                let supported: Vec<EnumeratedCamera> = devices
                    .into_iter()
                    .filter(|device| device.model.as_str() == "prophesee_evk4")
                    .collect();
                match supported.len() {
                    0 => {
                        self.connection = CameraConnection::WaitingForDevice { generation };
                        CameraReconcileAction::Noop
                    }
                    1 => {
                        let identity = supported[0].identity(provider);
                        self.connection = CameraConnection::Opening {
                            generation,
                            identity: identity.clone(),
                            attempt: 1,
                        };
                        CameraReconcileAction::Open {
                            generation,
                            identity,
                        }
                    }
                    _ => {
                        let candidates: Vec<CameraIdentity> = supported
                            .iter()
                            .map(|device| device.identity(provider))
                            .collect();
                        self.connection = CameraConnection::Ambiguous {
                            generation,
                            candidates: candidates.clone(),
                        };
                        CameraReconcileAction::ResolveAmbiguity {
                            generation,
                            candidates,
                        }
                    }
                }
            }
            CameraProbeOutcome::OpenSucceeded { identity } => {
                let generation = self.pending_probe.unwrap_or(generation);
                let _ = generation;
                let current = match &self.connection {
                    CameraConnection::Opening { generation, .. } => *generation,
                    CameraConnection::RetryWait { generation, .. } => *generation,
                    _ => generation,
                };
                self.connection = CameraConnection::Open {
                    generation: current,
                    identity,
                };
                CameraReconcileAction::Noop
            }
            CameraProbeOutcome::OpenFailed { identity, failure } => {
                let generation = match &self.connection {
                    CameraConnection::Opening { generation, .. } => *generation,
                    CameraConnection::RetryWait { generation, .. } => *generation,
                    _ => generation,
                };
                let attempt = match &self.connection {
                    CameraConnection::Opening { attempt, .. } => *attempt,
                    CameraConnection::RetryWait { attempt, .. } => *attempt,
                    _ => 1,
                };
                let class = CameraFailureClass::from_open_kind(failure.kind);
                if class.is_retryable() {
                    let retry_at = now.saturating_add_duration(std::time::Duration::from_nanos(
                        self.retry_backoff_ns,
                    ));
                    self.retry_backoff_ns =
                        self.retry_backoff_ns.saturating_mul(2).min(8_000_000_000);
                    self.connection = CameraConnection::RetryWait {
                        generation,
                        identity: identity.clone(),
                        attempt: attempt.saturating_add(1),
                        class,
                        retry_at,
                    };
                    CameraReconcileAction::RetryScheduled {
                        generation,
                        identity,
                        attempt: attempt.saturating_add(1),
                        class,
                        retry_at,
                    }
                } else {
                    let message = failure.message.clone();
                    self.connection = CameraConnection::Failed {
                        generation,
                        identity: Some(identity),
                        class,
                        message: message.clone(),
                    };
                    CameraReconcileAction::FailClosed {
                        generation,
                        class,
                        category: failure.category(),
                        message,
                    }
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CameraSessionState {
    Closed,
    Opening {
        serial: Option<String>,
    },
    Open {
        info: native_stream_types::NativeDeviceInfo,
        model: CameraModelId,
        serial: String,
        generation: u64,
    },
    Reopening {
        serial: String,
        model: CameraModelId,
        generation: u64,
    },
    Failed {
        category: FailureCategory,
        message: String,
    },
}

pub struct CameraSessionCore {
    state: CameraSessionState,
}

impl Default for CameraSessionCore {
    fn default() -> Self {
        Self::new()
    }
}

impl CameraSessionCore {
    pub fn new() -> Self {
        Self {
            state: CameraSessionState::Closed,
        }
    }

    pub fn state(&self) -> &CameraSessionState {
        &self.state
    }

    pub fn begin_open(&mut self, serial: Option<String>) {
        self.state = CameraSessionState::Opening { serial };
    }

    pub fn open_succeeded(
        &mut self,
        info: native_stream_types::NativeDeviceInfo,
        model: CameraModelId,
        generation: u64,
    ) {
        let serial = info.serial.clone();
        self.state = CameraSessionState::Open {
            info,
            model,
            serial,
            generation,
        };
    }

    pub fn open_failed(&mut self, failure: &CameraOpenFailure) {
        self.state = CameraSessionState::Failed {
            category: failure.category(),
            message: failure.message.clone(),
        };
    }

    pub fn info(&self) -> Option<&native_stream_types::NativeDeviceInfo> {
        match &self.state {
            CameraSessionState::Open { info, .. } => Some(info),
            _ => None,
        }
    }

    pub fn model(&self) -> Option<&CameraModelId> {
        match &self.state {
            CameraSessionState::Open { model, .. }
            | CameraSessionState::Reopening { model, .. } => Some(model),
            _ => None,
        }
    }

    pub fn begin_reopen(&mut self) -> Result<(String, CameraModelId), FailureCategory> {
        match &self.state {
            CameraSessionState::Open {
                model,
                serial,
                generation,
                ..
            } => {
                if serial.is_empty() {
                    return Err(FailureCategory::CameraReopen);
                }
                let next_generation = generation.saturating_add(1);
                let owned = (serial.clone(), model.clone());
                self.state = CameraSessionState::Reopening {
                    serial: serial.clone(),
                    model: model.clone(),
                    generation: next_generation,
                };
                Ok(owned)
            }
            _ => Err(FailureCategory::CameraReopen),
        }
    }

    pub fn reopen_succeeded(
        &mut self,
        info: native_stream_types::NativeDeviceInfo,
        model: CameraModelId,
    ) -> Result<(), FailureCategory> {
        let CameraSessionState::Reopening {
            serial: expected_serial,
            model: expected_model,
            generation,
        } = self.state.clone()
        else {
            return Err(FailureCategory::CameraReopen);
        };
        if info.serial != expected_serial || model != expected_model {
            self.state = CameraSessionState::Failed {
                category: FailureCategory::CameraReopen,
                message: "reopened camera identity does not match the prior device".into(),
            };
            return Err(FailureCategory::CameraReopen);
        }
        self.state = CameraSessionState::Open {
            info,
            model,
            serial: expected_serial,
            generation,
        };
        Ok(())
    }

    pub fn close(&mut self) {
        self.state = CameraSessionState::Closed;
    }
}

#[derive(Default)]
pub enum SensorCall {
    #[default]
    Idle,
    Pending(Box<PendingSensorConfiguration>),
}

pub struct PendingSensorConfiguration {
    pub ticket: CameraConfigurationTicket,
    pub requested: ConfigurationState,
    pub previous: ConfigurationState,
}

impl SensorCall {
    pub fn is_pending(&self) -> bool {
        matches!(self, Self::Pending(_))
    }

    pub fn pending(&self) -> Option<&PendingSensorConfiguration> {
        match self {
            Self::Idle => None,
            Self::Pending(pending) => Some(pending.as_ref()),
        }
    }

    pub fn take_pending(&mut self) -> Option<PendingSensorConfiguration> {
        match std::mem::replace(self, Self::Idle) {
            Self::Idle => None,
            Self::Pending(pending) => Some(*pending),
        }
    }
}

#[derive(Default)]
pub enum DisplayCall {
    #[default]
    Idle,
    Pending(Box<PendingDisplayConfiguration>),
}

pub struct PendingDisplayConfiguration {
    pub generation: u64,
    pub requested: ConfigurationState,
    pub previous: ConfigurationState,
}

impl DisplayCall {
    pub fn is_pending(&self) -> bool {
        matches!(self, Self::Pending(_))
    }

    pub fn take_pending(&mut self) -> Option<PendingDisplayConfiguration> {
        match std::mem::replace(self, Self::Idle) {
            Self::Idle => None,
            Self::Pending(pending) => Some(*pending),
        }
    }
}

#[derive(Default)]
pub enum CameraConfigurationState {
    #[default]
    Unavailable,
    Available(Box<ConfigurationState>),
}

impl CameraConfigurationState {
    pub fn state(&self) -> Option<&ConfigurationState> {
        match self {
            Self::Unavailable => None,
            Self::Available(state) => Some(state.as_ref()),
        }
    }

    pub fn replace(&mut self, state: ConfigurationState) {
        *self = Self::Available(Box::new(state));
    }

    pub fn apply_response(&mut self, response: &ConfigurationState) {
        let allowed = match self {
            Self::Unavailable => true,
            Self::Available(state) => {
                state.session_generation == response.session_generation
                    && state.request_id <= response.request_id
            }
        };
        if allowed {
            *self = Self::Available(Box::new(response.clone()));
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CameraConfigurationSubmissionError {
    Worker(String),
}

impl std::fmt::Display for CameraConfigurationSubmissionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Worker(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for CameraConfigurationSubmissionError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CameraConfigurationDecision {
    Unavailable,
    StaleGeneration,
    StaleRequestId,
    PendingCallOutstanding,
    TransportRequiresReopen,
    InvalidVisualization(String),
    Rejected {
        category: FailureCategory,
        message: String,
    },
    Unchanged,
    BeginReopen,
    BeginSensorApply,
}

pub struct CameraConfigurationRuntime {
    pub current: CameraConfigurationState,
    pub pending_sensor: SensorCall,
    pub pending_display: DisplayCall,
    quarantined: bool,
}

impl Default for CameraConfigurationRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl CameraConfigurationRuntime {
    pub fn new() -> Self {
        Self {
            current: CameraConfigurationState::Unavailable,
            pending_sensor: SensorCall::Idle,
            pending_display: DisplayCall::Idle,
            quarantined: false,
        }
    }

    pub fn state(&self) -> Option<&ConfigurationState> {
        self.current.state()
    }

    pub fn is_quarantined(&self) -> bool {
        self.quarantined
    }

    pub fn recording_requires_reopen(&self) -> bool {
        self.pending_sensor.is_pending()
            || self.quarantined
            || self.state().is_some_and(|state| {
                state.apply_status == wire::ApplyStatus::DriverCallReturned
                    || state.applied.as_ref() != Some(&state.requested)
            })
    }

    pub fn apply_request(
        &mut self,
        request: ConfigurationState,
        reconnect: bool,
        recording_requested: bool,
        recording_phase: wire::RecordingPhase,
        pending_recording_control: bool,
    ) -> CameraConfigurationDecision {
        let Some(previous) = self.state().cloned() else {
            return CameraConfigurationDecision::Unavailable;
        };
        if request.session_generation != previous.session_generation {
            return CameraConfigurationDecision::StaleGeneration;
        }
        if request.request_id <= previous.request_id {
            return CameraConfigurationDecision::StaleRequestId;
        }
        let sensor_changed = request.requested != previous.requested;
        let display_changed = request.visualization != previous.visualization;
        if self.pending_sensor.is_pending() || self.pending_display.is_pending() {
            return CameraConfigurationDecision::PendingCallOutstanding;
        }
        if request.transport != previous.transport {
            return CameraConfigurationDecision::TransportRequiresReopen;
        }
        if let Err(error) = validate_visualization_settings(&request.visualization) {
            let rejected = rejected_state(request, &previous, error.to_string());
            self.current.replace(rejected);
            return CameraConfigurationDecision::Rejected {
                category: FailureCategory::CameraConfiguration,
                message: error.to_string(),
            };
        }
        if (sensor_changed || reconnect) && display_changed {
            let rejected = rejected_state(
                request,
                &previous,
                "apply sensor and display changes in separate requests".into(),
            );
            self.current.replace(rejected);
            return CameraConfigurationDecision::Rejected {
                category: FailureCategory::CameraConfiguration,
                message: "apply sensor and display changes in separate requests".into(),
            };
        }
        if sensor_changed || reconnect {
            let reason =
                record_start_block_reason(recording_requested, recording_phase)
                    .or(pending_recording_control
                        .then_some("recording control operations are pending"));
            if let Some(reason) = reason {
                let rejected = rejected_state(request, &previous, reason.to_owned());
                self.current.replace(rejected);
                return CameraConfigurationDecision::Rejected {
                    category: FailureCategory::CameraConfiguration,
                    message: reason.to_owned(),
                };
            }
            if reconnect {
                let capabilities = match crate::config::evk4_capabilities() {
                    Ok(capabilities) => capabilities,
                    Err(error) => {
                        let message = error.to_string();
                        self.current
                            .replace(rejected_state(request, &previous, message.clone()));
                        return CameraConfigurationDecision::Rejected {
                            category: FailureCategory::CameraConfiguration,
                            message,
                        };
                    }
                };
                if let Err(error) = configuration::validate_reopen_sensor_configuration(
                    &previous.requested,
                    &request.requested,
                    &capabilities,
                ) {
                    let message = error.to_string();
                    let rejected = rejected_state(request, &previous, message.clone());
                    self.current.replace(rejected);
                    return CameraConfigurationDecision::Rejected {
                        category: FailureCategory::CameraConfiguration,
                        message,
                    };
                }
                return CameraConfigurationDecision::BeginReopen;
            }
            let pending = pending_state(request, &previous);
            self.current.replace(pending);
            return CameraConfigurationDecision::BeginSensorApply;
        }
        if display_changed {
            self.pending_display = DisplayCall::Pending(Box::new(PendingDisplayConfiguration {
                generation: request.request_id,
                requested: request,
                previous,
            }));
            return CameraConfigurationDecision::Unchanged;
        }
        let unchanged = crate::config::unchanged_sensor_state(request, &previous);
        self.current.replace(unchanged);
        CameraConfigurationDecision::Unchanged
    }

    pub fn begin_sensor_call(&mut self, ticket: CameraConfigurationTicket) -> bool {
        let Some(previous) = self.state().cloned() else {
            return false;
        };
        if !ticket.is_valid() {
            return false;
        }
        let mut pending = previous.clone();
        pending.session_generation = ticket.session_generation;
        pending.request_id = ticket.request_id;
        let pending = pending_state(pending, &previous);
        self.current.replace(pending.clone());
        self.pending_sensor = SensorCall::Pending(Box::new(PendingSensorConfiguration {
            ticket,
            requested: pending,
            previous,
        }));
        true
    }

    pub fn reconcile_submission(
        &mut self,
        submission: Result<Option<CameraConfigurationSubmission>, String>,
    ) -> Result<Option<CameraConfigurationDecision>, CameraConfigurationSubmissionError> {
        match submission {
            Ok(Some(submission)) => {
                let Some(pending) = self.pending_sensor.pending() else {
                    return Ok(Some(CameraConfigurationDecision::Rejected {
                        category: FailureCategory::ConfigurationOrphanCompletion,
                        message:
                            "native camera returned a configuration ticket with no request owner"
                                .into(),
                    }));
                };
                let matches = pending.ticket == submission.ticket
                    && pending.requested.session_generation == submission.ticket.session_generation
                    && pending.requested.request_id == submission.ticket.request_id
                    && pending.previous.session_generation == submission.ticket.session_generation;
                if !matches {
                    return Ok(Some(CameraConfigurationDecision::Rejected {
                        category: FailureCategory::ConfigurationStaleCompletion,
                        message: "native camera returned a stale configuration ticket".into(),
                    }));
                }
                let Some(pending) = self.pending_sensor.take_pending() else {
                    return Ok(Some(CameraConfigurationDecision::Rejected {
                        category: FailureCategory::ConfigurationOrphanCompletion,
                        message:
                            "native camera returned a configuration ticket with no request owner"
                                .into(),
                    }));
                };
                let response = match submission.status {
                    CameraConfigurationCallStatus::DriverCallReturned => {
                        crate::config::driver_call_returned_state(
                            pending.requested,
                            &pending.previous,
                        )
                    }
                    CameraConfigurationCallStatus::NotificationLost => {
                        self.quarantined = true;
                        crate::config::failed_state(
                            pending.requested,
                            &pending.previous,
                            "camera SDK did not report configuration completion before the deadline".into(),
                        )
                    }
                };
                self.current.apply_response(&response);
                Ok(Some(CameraConfigurationDecision::Unchanged))
            }
            Ok(None) => Ok(None),
            Err(error) => Err(CameraConfigurationSubmissionError::Worker(error)),
        }
    }

    pub fn reconcile_display(
        &mut self,
        applied_generation: u64,
        applied: Option<&VisualizationSettings>,
        error: Option<&str>,
    ) -> bool {
        let DisplayCall::Pending(pending) = &self.pending_display else {
            return false;
        };
        let is_applied = applied_generation >= pending.generation
            && applied == Some(&pending.requested.visualization);
        if error.is_none() && !is_applied {
            return false;
        }
        let Some(pending) = self.pending_display.take_pending() else {
            return false;
        };
        let response = match error {
            Some(error) => {
                let mut failed = crate::config::failed_state(
                    pending.requested,
                    &pending.previous,
                    error.to_owned(),
                );
                failed.visualization = pending.previous.visualization;
                failed
            }
            None => crate::config::unchanged_sensor_state(pending.requested, &pending.previous),
        };
        self.current.replace(response);
        true
    }

    pub fn next_generation(&self, now_unix_ns: u64) -> Result<u64, ConfigurationError> {
        let previous = self.state().map_or(0, |state| state.session_generation);
        next_session_generation(previous, now_unix_ns)
    }

    pub fn replace(&mut self, state: ConfigurationState) {
        self.current.replace(state);
    }
}

pub fn record_start_block_reason(
    recording_requested: bool,
    phase: wire::RecordingPhase,
) -> Option<&'static str> {
    if recording_freezes_sensor_configuration(recording_requested, phase) {
        Some(
            "trial-sensitive camera controls are locked while recording is starting, active, flushing or failed",
        )
    } else {
        None
    }
}

pub fn recording_freezes_sensor_configuration(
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

pub fn camera_reopen_block_reason(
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

pub fn device_provider() -> &'static str {
    "prophesee"
}

pub fn default_evk4_capabilities() -> CameraCapabilities {
    CameraCapabilities {
        sensor_width: 1280,
        sensor_height: 720,
        open_with_configuration: true,
        live_update: true,
        external_trigger: true,
    }
}

pub fn match_serial(camera: &DiscoveredCamera, serial: &str) -> bool {
    camera.serial == CameraSerial::Known(serial.to_owned())
}

pub fn selector_for(camera: &DiscoveredCamera) -> CameraSelector {
    camera.identity().selector
}

pub fn speed_label(speed: CameraUsbSpeed) -> &'static str {
    match speed {
        CameraUsbSpeed::Unknown => "unknown",
        CameraUsbSpeed::Low => "low",
        CameraUsbSpeed::Full => "full",
        CameraUsbSpeed::High => "high",
        CameraUsbSpeed::Super => "super",
        CameraUsbSpeed::SuperPlus => "super_plus",
    }
}

pub fn serial_known(serial: &CameraSerial) -> Option<&str> {
    serial.known()
}

#[cfg(test)]
mod tests {
    use super::{
        CameraConfigurationDecision, CameraConfigurationRuntime, CameraConfigurationTicket,
        CameraFailureClass, CameraProbeOutcome, CameraReconcileAction, CameraReconcileTrigger,
        CameraReconciler,
    };
    use crate::config::{DeviceSensorConfiguration, initial_state_from_sensor};
    use crate::ports::{CameraModelId, CameraSerial, CameraUsbSpeed, EnumeratedCamera};
    use crate::time::MonoTime;

    fn camera(serial: &str) -> EnumeratedCamera {
        EnumeratedCamera {
            model: CameraModelId::new("prophesee_evk4"),
            display_name: "EVK4".into(),
            serial: CameraSerial::Known(serial.into()),
            bus_number: 1,
            address: 2,
            speed: CameraUsbSpeed::Super,
        }
    }

    #[test]
    fn reconciler_coalesces_enumeration_retries_transient_and_fails_closed_permanent() {
        let mut reconciler = CameraReconciler::new();
        let action = reconciler.trigger(CameraReconcileTrigger::Startup, MonoTime::ZERO);
        let generation = match action {
            CameraReconcileAction::Enumerate { generation } => generation,
            other => panic!("unexpected action {other:?}"),
        };
        assert_eq!(
            reconciler.trigger(CameraReconcileTrigger::HotplugAttach, MonoTime::ZERO),
            CameraReconcileAction::Noop
        );
        let action = reconciler.complete_probe(
            generation,
            CameraProbeOutcome::OpenFailed {
                identity: camera("EVK-1").identity("prophesee"),
                failure: crate::ports::CameraOpenFailure::new(
                    crate::ports::CameraOpenErrorKind::Busy,
                    "busy",
                ),
            },
            MonoTime::from_nanoseconds(1),
            "prophesee",
        );
        let CameraReconcileAction::RetryScheduled { retry_at, .. } = action else {
            panic!("expected retry scheduling, got {action:?}");
        };
        assert_eq!(
            reconciler.trigger(
                CameraReconcileTrigger::RetryDeadline,
                MonoTime::from_nanoseconds(1),
            ),
            CameraReconcileAction::Noop
        );
        let action = reconciler.trigger(CameraReconcileTrigger::RetryDeadline, retry_at);
        let generation = match action {
            CameraReconcileAction::Enumerate { generation } => generation,
            other => panic!("unexpected retry action {other:?}"),
        };
        let action = reconciler.complete_probe(
            generation,
            CameraProbeOutcome::Enumerated(vec![camera("EVK-1")]),
            retry_at,
            "prophesee",
        );
        assert!(matches!(action, CameraReconcileAction::Open { .. }));
        assert!(CameraFailureClass::Busy.is_retryable());

        let mut permanent = CameraReconciler::new();
        let action = permanent.trigger(CameraReconcileTrigger::Startup, MonoTime::ZERO);
        let generation = match action {
            CameraReconcileAction::Enumerate { generation } => generation,
            other => panic!("unexpected action {other:?}"),
        };
        let action = permanent.complete_probe(
            generation,
            CameraProbeOutcome::OpenFailed {
                identity: camera("EVK-2").identity("prophesee"),
                failure: crate::ports::CameraOpenFailure::new(
                    crate::ports::CameraOpenErrorKind::PermissionDenied,
                    "permission denied",
                ),
            },
            MonoTime::from_nanoseconds(1),
            "prophesee",
        );
        assert!(matches!(
            action,
            CameraReconcileAction::FailClosed {
                class: CameraFailureClass::Permission,
                category: crate::FailureCategory::CameraPermission,
                ..
            }
        ));
    }

    #[test]
    fn configuration_runtime_rejects_stale_generation_and_fences_tickets() {
        let mut runtime = CameraConfigurationRuntime::new();
        let state =
            initial_state_from_sensor(&DeviceSensorConfiguration::default(), 7, 50, 120).unwrap();
        runtime.replace(state.clone());
        let mut stale = state.clone();
        stale.request_id = 2;
        stale.session_generation = 6;
        assert_eq!(
            runtime.apply_request(
                stale,
                false,
                false,
                capture_protocol_core::wire::RecordingPhase::Idle,
                false
            ),
            CameraConfigurationDecision::StaleGeneration
        );
        assert!(runtime.begin_sensor_call(CameraConfigurationTicket::new(7, 2)));
        let stale_completion = runtime
            .reconcile_submission(Ok(Some(crate::ports::CameraConfigurationSubmission {
                ticket: CameraConfigurationTicket::new(7, 1),
                status: crate::ports::CameraConfigurationCallStatus::DriverCallReturned,
            })))
            .unwrap()
            .unwrap();
        assert!(matches!(
            stale_completion,
            CameraConfigurationDecision::Rejected {
                category: crate::FailureCategory::ConfigurationStaleCompletion,
                ..
            }
        ));
        assert!(runtime.pending_sensor.is_pending());
        assert!(runtime.recording_requires_reopen());
    }
}
